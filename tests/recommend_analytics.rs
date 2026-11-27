//! Agent D: рекомендации из проверяемых связей и аналитический дашборд.
//!
//! Новые модули подключаются через `#[path]`, чтобы тесты были самостоятельными
//! до интеграции (`pub mod source;` / `pub mod dashboard;`). Небольшие shim-модули
//! дают тем же исходникам путь `crate::document` / `crate::analytics` в тестовом
//! крейте; после интеграции пути остаются корректными и в библиотеке.

use ear_search::analytics::{AnalyticsStore, SearchEvent};
use ear_search::document::{AttributeValue, Document};

mod document {
    pub use ear_search::document::*;
}
mod analytics {
    pub use ear_search::analytics::*;
}

#[path = "../src/analytics/dashboard.rs"]
mod dashboard;
#[path = "../src/recommend/source.rs"]
mod source;

use crate::dashboard::{build as build_dashboard, DashboardData};
use crate::source::{
    build_verified_relations, recommend_for, RelationKind, VerifiedRelation, FEED_VERIFIED_ON,
};

fn attr(name: &str, value: AttributeValue) -> (String, AttributeValue) {
    (name.to_string(), value)
}

fn text(value: &str) -> AttributeValue {
    AttributeValue::Text(value.to_string())
}

fn number(value: f64) -> AttributeValue {
    AttributeValue::Number {
        value,
        unit: String::new(),
    }
}

fn document(
    id: u64,
    title: &str,
    category: &str,
    attributes: Vec<(String, AttributeValue)>,
) -> Document {
    Document {
        id,
        title: title.to_string(),
        sku: String::new(),
        description: String::new(),
        category: category.to_string(),
        attributes,
    }
}

fn event(query: &str, result_count: usize) -> SearchEvent {
    SearchEvent {
        event_id: format!("event-{query}"),
        session_id: "session".to_string(),
        query: query.to_string(),
        intent: "search".to_string(),
        shown: (0..result_count.min(3) as u64).collect(),
        result_count,
        clicked: None,
        product_view: false,
        cart: false,
        purchase: false,
        repeated: false,
        latency_ms: 10,
    }
}

fn assert_close(actual: f64, expected: f64, context: &str) {
    assert!(
        (actual - expected).abs() < 1e-12,
        "{context}: expected {expected}, got {actual}"
    );
}

// ---------------------------------------------------------------------------
// Рекомендации

#[test]
fn verified_relation_names_attribute_and_feed_date() {
    let documents = vec![
        document(
            1,
            "Сервер A",
            "Серверы",
            vec![attr("alternative_to", text("2"))],
        ),
        document(2, "Сервер B", "Серверы", Vec::new()),
    ];
    let relations = build_verified_relations(&documents);
    let relation = relations
        .iter()
        .find(|relation| relation.kind == RelationKind::Alternative)
        .expect("explicit relation");
    assert_eq!(relation.source_doc, 1);
    assert_eq!(relation.target_doc, 2);
    assert_eq!(relation.provenance, "1:alternative_to");
    assert_eq!(relation.verified_on, FEED_VERIFIED_ON);
    assert_eq!(relation.verified_on, "2026-11-25");
    assert!(relation.evidence.contains("alternative_to=2"));
    assert!(!relation.evidence.contains("discount"));
}

#[test]
fn explicit_date_in_document_overrides_feed_date() {
    let documents = vec![
        document(
            7,
            "Блок A",
            "Комплектующие",
            vec![
                attr("verified_on", text("2026-01-10")),
                attr("compatible_with", text("8")),
            ],
        ),
        document(8, "Блок B", "Периферия", Vec::new()),
    ];
    let relations = build_verified_relations(&documents);
    let relation = relations
        .iter()
        .find(|relation| relation.source_doc == 7)
        .expect("explicit relation");
    assert_eq!(relation.verified_on, "2026-01-10");
    assert_eq!(relation.provenance, "7:compatible_with");
}

#[test]
fn no_relation_from_mere_co_occurrence() {
    let documents = vec![
        document(1, "Сервер Kingston 64GB", "Серверы", Vec::new()),
        document(2, "Сервер Kingston 128GB", "Серверы", Vec::new()),
    ];
    let relations = build_verified_relations(&documents);
    assert!(
        relations.is_empty(),
        "co-occurrence must not create a relation"
    );
    let recommendations = recommend_for(&documents[0], &documents, &relations, 10);
    assert!(recommendations.is_empty());
}

#[test]
fn cross_sell_requires_explicit_compatible_attribute() {
    let documents = vec![
        document(
            1,
            "Сервер",
            "Серверы",
            vec![attr("compatible_with", text("2"))],
        ),
        document(2, "Модуль памяти", "Память", Vec::new()),
        document(3, "Другой сервер", "Серверы", Vec::new()),
    ];
    let relations = build_verified_relations(&documents);
    let relation = relations
        .iter()
        .find(|relation| relation.source_doc == 1)
        .expect("compatible relation");
    assert_eq!(relation.kind, RelationKind::Compatible);
    assert_eq!(relation.provenance, "1:compatible_with");

    let recommendations = recommend_for(&documents[0], &documents, &relations, 10);
    assert_eq!(recommendations.len(), 1);
    assert_eq!(recommendations[0].doc_id, 2);
    assert_eq!(recommendations[0].kind, RelationKind::CrossSell);
    assert!(recommendations[0].reason.contains("compatible_with"));

    let reversed = recommend_for(&documents[1], &documents, &relations, 10);
    assert_eq!(reversed.len(), 1);
    assert_eq!(reversed[0].doc_id, 1);
    assert_eq!(reversed[0].kind, RelationKind::CrossSell);

    let no_explicit = build_verified_relations(&documents[..1]);
    assert!(no_explicit.is_empty());
}

#[test]
fn upsell_needs_same_category_better_numeric_and_non_lower_price() {
    let anchor = document(
        1,
        "Сервер базовый",
        "Серверы",
        vec![
            attr("price", number(100_000.0)),
            attr("memory_gb", number(64.0)),
        ],
    );
    let better = document(
        2,
        "Сервер улучшенный",
        "Серверы",
        vec![
            attr("price", number(110_000.0)),
            attr("memory_gb", number(128.0)),
        ],
    );
    let relations = build_verified_relations(&[anchor.clone(), better.clone()]);
    let upsell = relations
        .iter()
        .find(|relation| relation.kind == RelationKind::Upsell)
        .expect("upsell");
    assert_eq!(upsell.source_doc, 1);
    assert_eq!(upsell.target_doc, 2);
    assert_eq!(upsell.provenance, "2:memory_gb");
    assert!(upsell.evidence.contains("price=110000>=100000"));

    let recommendations = recommend_for(&anchor, &[anchor.clone(), better], &relations, 10);
    assert_eq!(recommendations.len(), 1);
    assert_eq!(recommendations[0].doc_id, 2);
    assert_eq!(recommendations[0].kind, RelationKind::Upsell);

    let cheaper = document(
        3,
        "Сервер дешёвый",
        "Серверы",
        vec![
            attr("price", number(90_000.0)),
            attr("memory_gb", number(128.0)),
        ],
    );
    let worse = document(
        4,
        "Сервер слабее",
        "Серверы",
        vec![
            attr("price", number(130_000.0)),
            attr("memory_gb", number(32.0)),
        ],
    );
    let other_category = document(
        5,
        "Коммутатор",
        "Сеть",
        vec![
            attr("price", number(130_000.0)),
            attr("memory_gb", number(128.0)),
        ],
    );
    for candidate in [cheaper, worse, other_category] {
        let relations = build_verified_relations(&[anchor.clone(), candidate.clone()]);
        assert!(
            !relations
                .iter()
                .any(|relation| relation.kind == RelationKind::Upsell),
            "candidate {} must not be an upsell",
            candidate.title
        );
    }
}

#[test]
fn oldprice_is_evidence_only_and_never_a_fabricated_discount() {
    let documents = vec![
        document(
            1,
            "Сервер",
            "Серверы",
            vec![
                attr("compatible_with", text("2")),
                attr("oldprice", text("150000 RUB")),
            ],
        ),
        document(2, "Блок питания", "Питание", Vec::new()),
    ];
    let relations = build_verified_relations(&documents);
    assert_eq!(relations.len(), 1);
    assert!(
        !relations[0].evidence.contains("oldprice"),
        "oldprice belongs to the source document, not the compatible target"
    );

    let recommendations = recommend_for(&documents[0], &documents, &relations, 10);
    assert_eq!(recommendations.len(), 1);
    assert!(!recommendations[0].reason.contains("discount"));

    // oldprice сам по себе связь не порождает и ценой не считается.
    let only_oldprice = vec![document(
        9,
        "Товар",
        "Категория",
        vec![attr("oldprice", number(100.0))],
    )];
    assert!(build_verified_relations(&only_oldprice).is_empty());

    // Явная старая цена попадает в доказательство апсейла как есть, без скидки.
    let anchor = document(
        10,
        "Базовый",
        "Серверы",
        vec![
            attr("price", number(100.0)),
            attr("memory_gb", number(16.0)),
        ],
    );
    let candidate = document(
        11,
        "Улучшенный",
        "Серверы",
        vec![
            attr("price", number(120.0)),
            attr("memory_gb", number(32.0)),
            attr("oldprice", text("150 RUB")),
        ],
    );
    let relations = build_verified_relations(&[anchor, candidate]);
    let upsell = relations
        .iter()
        .find(|relation| relation.kind == RelationKind::Upsell)
        .expect("upsell");
    assert!(upsell.evidence.contains("oldprice=150 RUB"));
    assert!(!upsell.evidence.contains("discount"));
    assert!(!upsell.evidence.contains("скидк"));
}

#[test]
fn relation_without_provenance_is_not_recommended() {
    let documents = vec![
        document(1, "Сервер", "Серверы", Vec::new()),
        document(2, "БП", "Питание", Vec::new()),
    ];
    let unverified = VerifiedRelation {
        source_doc: 1,
        target_doc: 2,
        kind: RelationKind::Compatible,
        provenance: String::new(),
        verified_on: FEED_VERIFIED_ON.to_string(),
        evidence: "нет доказательства".to_string(),
    };
    let recommendations = recommend_for(&documents[0], &documents, &[unverified], 10);
    assert!(recommendations.is_empty());
}

#[test]
fn recommendation_limit_and_order_are_deterministic() {
    let anchor = document(
        1,
        "Сервер",
        "Серверы",
        vec![
            attr("compatible_with", text("2,3")),
            attr("alternative_to", text("4")),
        ],
    );
    let documents = vec![
        anchor.clone(),
        document(2, "БП", "Питание", Vec::new()),
        document(3, "Вентилятор", "Охлаждение", Vec::new()),
        document(4, "Альтернатива", "Серверы", Vec::new()),
    ];
    let relations = build_verified_relations(&documents);
    let forward = recommend_for(&anchor, &documents, &relations, 10);
    let mut shuffled = relations.clone();
    shuffled.reverse();
    let backward = recommend_for(&anchor, &documents, &shuffled, 10);
    assert_eq!(forward, backward);
    assert_eq!(forward.len(), 3);
    assert_eq!(
        recommend_for(&anchor, &documents, &relations, 1),
        forward[..1]
    );
}

// ---------------------------------------------------------------------------
// Дашборд

#[test]
fn empty_dashboard_has_no_fabricated_numbers() {
    let dashboard = build_dashboard(&AnalyticsStore::new());
    assert_eq!(dashboard.searches, 0);
    assert_eq!(dashboard.completed_searches, 0);
    assert_eq!(dashboard.partial_inputs, 0);
    assert!(dashboard.popular_queries.is_empty());
    assert!(dashboard.unmet_demand.is_empty());
    assert_close(dashboard.p50_ms, 0.0, "p50");
    assert_close(dashboard.p95_ms, 0.0, "p95");
    assert_close(dashboard.p99_ms, 0.0, "p99");
    assert_close(dashboard.ctr, 0.0, "ctr");
    assert_close(dashboard.conversion, 0.0, "conversion");
    assert_eq!(dashboard.recommendation_clicks, 0);
    assert!(dashboard
        .to_json()
        .contains("\"conversion_status\":\"нет данных\""));
}

#[test]
fn partial_inputs_do_not_inflate_business_searches() {
    let mut store = AnalyticsStore::new();
    for query in ["ser", "rack"] {
        store.record(event(query, 3));
    }
    let mut partial = event("", 0);
    partial.shown.clear();
    store.record(partial);

    let dashboard = build_dashboard(&store);
    assert_eq!(dashboard.searches, 2);
    assert_eq!(dashboard.completed_searches, 2);
    assert_eq!(dashboard.partial_inputs, 1);
    assert_eq!(
        dashboard.popular_queries,
        vec![("rack".to_string(), 1), ("ser".to_string(), 1)]
    );
    assert!(dashboard
        .popular_queries
        .iter()
        .all(|(query, _)| !query.is_empty()));
    assert_close(dashboard.conversion, 0.0, "conversion");
    assert_close(dashboard.ctr, 0.0, "ctr");
}

#[test]
fn dashboard_math_counts_each_event_once() {
    let mut store = AnalyticsStore::new();
    let mut first = event("запрос", 5);
    first.clicked = Some(7);
    first.shown = vec![7];
    first.latency_ms = 10;
    first.repeated = true;
    first.purchase = true;
    store.record(first);

    let mut second = event("запрос", 5);
    second.clicked = Some(99); // клик не из показанного списка -> рекомендации
    second.shown = vec![1];
    second.latency_ms = 20;
    store.record(second);

    let mut third = event("нет", 0);
    third.latency_ms = 30;
    store.record(third);

    let mut fourth = event("мало", 2);
    fourth.latency_ms = 40;
    store.record(fourth);

    let dashboard = build_dashboard(&store);
    assert_eq!(dashboard.searches, 4);
    assert_eq!(dashboard.completed_searches, 4);
    assert_eq!(dashboard.partial_inputs, 0);
    assert_close(dashboard.p50_ms, 20.0, "p50");
    assert_close(dashboard.p95_ms, 40.0, "p95");
    assert_close(dashboard.p99_ms, 40.0, "p99");
    assert_close(dashboard.ctr, 0.5, "ctr");
    assert_close(dashboard.reformulation_rate, 0.25, "reformulation");
    assert_close(dashboard.conversion, 0.25, "conversion");
    assert_eq!(dashboard.recommendation_clicks, 1);
    assert_eq!(dashboard.zero_result_queries, vec![("нет".to_string(), 1)]);
    assert_eq!(dashboard.underfilled_queries, vec![("мало".to_string(), 1)]);
    assert_eq!(
        dashboard.correction_queries,
        vec![("запрос".to_string(), 1)]
    );
    assert_eq!(
        dashboard.unmet_demand,
        vec![("мало".to_string(), 1), ("нет".to_string(), 1)]
    );
    assert_eq!(dashboard.intent_histogram, vec![("search".to_string(), 4)]);
}

#[test]
fn json_is_valid_and_escapes_strings() {
    let query = "сервер \"rack\" \\\n\t\u{0001}";
    let mut store = AnalyticsStore::new();
    let mut first = event(query, 1);
    first.repeated = true;
    store.record(first);
    let dashboard = build_dashboard(&store);
    let json = dashboard.to_json();
    validate_json(&json);

    let mut decoded = String::new();
    let marker = "\"popular_queries\":[[";
    let start = json.find(marker).expect("popular_queries present") + marker.len();
    let chars = json[start..].chars();
    let mut iter = chars.peekable();
    assert_eq!(iter.next(), Some('"'));
    while let Some(ch) = iter.next() {
        match ch {
            '"' => break,
            '\\' => match iter.next().expect("escape body") {
                '"' => decoded.push('"'),
                '\\' => decoded.push('\\'),
                'n' => decoded.push('\n'),
                't' => decoded.push('\t'),
                'u' => {
                    let mut hex = String::new();
                    for _ in 0..4 {
                        hex.push(iter.next().expect("hex digit"));
                    }
                    let code = u32::from_str_radix(&hex, 16).expect("hex value");
                    decoded.push(char::from_u32(code).expect("codepoint"));
                }
                other => panic!("unexpected escape {other}"),
            },
            other => decoded.push(other),
        }
    }
    assert_eq!(decoded, query);
    assert!(!json.chars().any(|ch| ch < '\u{20}'));
}

#[test]
fn no_purchase_events_never_produce_conversion() {
    let mut store = AnalyticsStore::new();
    store.record(event("запрос", 3));
    store.record(event("другой", 0));
    let dashboard = build_dashboard(&store);
    assert_close(dashboard.conversion, 0.0, "conversion");
    let json = dashboard.to_json();
    validate_json(&json);
    assert!(json.contains("\"conversion\":0"));
    assert!(json.contains("\"conversion_status\":\"0 покупок\""));
}

// --- Минимальный валидатор JSON без внешних зависимостей -------------------

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn whitespace(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\n' | b'\r' | b'\t')
        {
            self.pos += 1;
        }
    }

    fn byte(&mut self) -> u8 {
        let byte = *self.bytes.get(self.pos).expect("unexpected end of JSON");
        self.pos += 1;
        byte
    }

    fn value(&mut self) {
        self.whitespace();
        match self.byte() {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string(),
            b't' => self.literal(b"rue"),
            b'f' => self.literal(b"alse"),
            b'n' => self.literal(b"ull"),
            b'-' | b'0'..=b'9' => {
                self.pos -= 1;
                self.number();
            }
            other => panic!("invalid JSON token {other}"),
        }
    }

    fn literal(&mut self, rest: &[u8]) {
        for &expected in rest {
            assert_eq!(self.byte(), expected, "invalid JSON literal");
        }
    }

    fn string(&mut self) {
        loop {
            match self.byte() {
                b'"' => return,
                b'\\' => match self.byte() {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                    b'u' => {
                        for _ in 0..4 {
                            let digit = self.byte();
                            assert!(digit.is_ascii_hexdigit(), "bad unicode escape");
                        }
                    }
                    other => panic!("bad escape {other}"),
                },
                byte if byte < 0x20 => panic!("unescaped control character"),
                _ => {}
            }
        }
    }

    fn number(&mut self) {
        if self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        let digits_before = self.digits();
        assert!(digits_before > 0, "number must have digits");
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            assert!(self.digits() > 0, "fraction must have digits");
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            assert!(self.digits() > 0, "exponent must have digits");
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.pos;
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| byte.is_ascii_digit())
        {
            self.pos += 1;
        }
        self.pos - start
    }

    fn array(&mut self) {
        self.whitespace();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return;
        }
        loop {
            self.value();
            self.whitespace();
            match self.byte() {
                b',' => continue,
                b']' => return,
                other => panic!("expected ',' or ']', got {other}"),
            }
        }
    }

    fn object(&mut self) {
        self.whitespace();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return;
        }
        loop {
            self.whitespace();
            assert_eq!(self.byte(), b'"', "object key must be a string");
            self.string();
            self.whitespace();
            assert_eq!(self.byte(), b':', "expected ':'");
            self.value();
            self.whitespace();
            match self.byte() {
                b',' => continue,
                b'}' => return,
                other => panic!("expected ',' or '}}', got {other}"),
            }
        }
    }
}

fn validate_json(input: &str) {
    let mut parser = JsonParser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    parser.value();
    parser.whitespace();
    assert_eq!(parser.pos, parser.bytes.len(), "trailing JSON data");
}

#[test]
fn dashboard_type_is_inspectable() {
    let dashboard: DashboardData = build_dashboard(&AnalyticsStore::new());
    assert_eq!(dashboard.searches, dashboard.completed_searches);
    let relations: Vec<VerifiedRelation> = build_verified_relations(&[]);
    assert!(relations.is_empty());
}

#[test]
fn keystroke_events_with_nonempty_query_are_partial_inputs() {
    let mut store = AnalyticsStore::default();
    let mut keystroke = event("сер", 4);
    keystroke.event_id = "keystroke-1".to_string();
    keystroke.intent = "partial".to_string();
    store.record(keystroke);
    let completed = event("сервер", 4);
    store.record(completed);
    let data = dashboard::build(&store);
    assert_eq!(data.partial_inputs, 1);
    assert_eq!(data.searches, 1);
    assert_eq!(data.completed_searches, 1);
}
