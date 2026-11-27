use ear_search::analytics::{AnalyticsStore, QueryLogAggregate, SearchEvent};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ear-search-analytics-{name}-{}-{sequence}.jsonl",
        std::process::id()
    ))
}

fn event(event_id: &str, query: &str, result_count: usize) -> SearchEvent {
    SearchEvent {
        event_id: event_id.to_string(),
        session_id: format!("session-{event_id}"),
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

/// Минимальный декодер JSON-строки для проверки экспорта без serde.
fn json_string_field(line: &str, key: &str) -> String {
    let marker = format!("\"{key}\":");
    let start = line.find(&marker).expect("field is present") + marker.len();
    let mut chars = line[start..].chars();
    assert_eq!(
        chars.next(),
        Some('"'),
        "field {key} must start with a quote"
    );

    let mut decoded = String::new();
    let iter = chars.by_ref();
    while let Some(ch) = iter.next() {
        match ch {
            '"' => return decoded,
            '\\' => match iter.next().expect("escape body") {
                '"' => decoded.push('"'),
                '\\' => decoded.push('\\'),
                '/' => decoded.push('/'),
                'n' => decoded.push('\n'),
                'r' => decoded.push('\r'),
                't' => decoded.push('\t'),
                'b' => decoded.push('\u{08}'),
                'f' => decoded.push('\u{0c}'),
                'u' => {
                    let mut hex = String::new();
                    for _ in 0..4 {
                        hex.push(iter.next().expect("unicode escape digit"));
                    }
                    let code = u32::from_str_radix(&hex, 16).expect("hex codepoint");
                    decoded.push(char::from_u32(code).expect("valid codepoint"));
                }
                other => panic!("unexpected escape: {other}"),
            },
            other => decoded.push(other),
        }
    }
    panic!("unterminated JSON string for {key}");
}

#[test]
fn empty_store_has_zero_metrics() {
    let store = AnalyticsStore::new();
    let metrics = store.metrics();

    assert_eq!(metrics.searches, 0);
    assert_eq!(metrics.zero_results_rate, 0.0);
    assert_eq!(metrics.search_ctr, 0.0);
    assert_eq!(metrics.reformulation_rate, 0.0);
    assert_eq!(metrics.search_conversion, 0.0);
    assert_eq!(metrics.product_view_rate, 0.0);
    assert_eq!(metrics.cart_rate, 0.0);
    assert_eq!(metrics.avg_latency_ms, 0.0);
    assert_eq!(metrics.p95_latency_ms, 0.0);
    assert!(store.events().is_empty());
    assert_eq!(store.unmet().top_unmet(5), Vec::<(String, usize)>::new());

    let path = scratch("empty");
    store.write_jsonl(&path).unwrap();
    assert!(
        fs::read(&path).unwrap().is_empty(),
        "empty JSONL must be empty"
    );
    fs::remove_file(&path).unwrap();
}

#[test]
fn engagement_metrics_are_ratios_over_all_searches() {
    let mut store = AnalyticsStore::new();
    for index in 0..10 {
        let mut current = event(&format!("e-{index}"), "запрос", 5);
        if index < 2 {
            current.result_count = 0;
        }
        if (2..5).contains(&index) {
            current.clicked = Some(7);
        }
        if index == 5 {
            current.repeated = true;
        }
        if (6..8).contains(&index) {
            current.purchase = true;
        }
        if [2, 6, 8, 9].contains(&index) {
            current.product_view = true;
        }
        if [6, 8].contains(&index) {
            current.cart = true;
        }
        store.record(current);
    }

    let metrics = store.metrics();
    assert_eq!(metrics.searches, 10);
    assert_close(metrics.zero_results_rate, 0.2, "zero_results_rate");
    assert_close(metrics.search_ctr, 0.3, "search_ctr");
    assert_close(metrics.reformulation_rate, 0.1, "reformulation_rate");
    assert_close(metrics.search_conversion, 0.2, "search_conversion");
    assert_close(metrics.product_view_rate, 0.4, "product_view_rate");
    assert_close(metrics.cart_rate, 0.2, "cart_rate");
    assert_eq!(store.events().len(), 10);
}

#[test]
fn p95_is_nearest_rank_and_average_is_honest() {
    let mut store = AnalyticsStore::new();
    for latency in 1..=20u32 {
        let mut current = event(&format!("e-{latency}"), "запрос", 1);
        current.latency_ms = latency;
        store.record(current);
    }

    let metrics = store.metrics();
    assert_close(metrics.avg_latency_ms, 10.5, "avg_latency_ms");
    // ceil(0.95 * 20) = 19-й элемент выборки из 1..=20.
    assert_close(metrics.p95_latency_ms, 19.0, "p95_latency_ms");

    let mut small = AnalyticsStore::new();
    for latency in [30u32, 10, 20] {
        let mut current = event(&format!("s-{latency}"), "запрос", 1);
        current.latency_ms = latency;
        small.record(current);
    }
    // ceil(0.95 * 3) = 3-й элемент, то есть максимум.
    assert_close(small.metrics().p95_latency_ms, 30.0, "small p95");
}

#[test]
fn jsonl_escapes_quotes_backslashes_newlines_and_controls() {
    let query = "сервер \"DDR5\"\\reason\nnext\ttab\rcarriage\u{01}end";
    let mut record = event("e\"1\\", query, 2);
    record.clicked = Some(42);
    record.event_id = "e\"1\\".to_string();

    let mut store = AnalyticsStore::new();
    store.record(record);
    let path = scratch("escaping");
    store.write_jsonl(&path).unwrap();
    let raw = fs::read_to_string(&path).unwrap();

    assert_eq!(
        raw.lines().count(),
        1,
        "escaped newline must not split a record"
    );
    assert!(raw.contains("\\\""), "quotes must be escaped");
    assert!(raw.contains("\\\\"), "backslashes must be escaped");
    assert!(raw.contains("\\n"), "newlines must be escaped");
    assert!(raw.contains("\\t"), "tabs must be escaped");
    assert!(raw.contains("\\r"), "carriage returns must be escaped");
    assert!(
        raw.contains("\\u0001"),
        "control characters must be escaped"
    );
    assert!(!raw.chars().any(|ch| ch < '\u{20}' && ch != '\n'));

    assert_eq!(json_string_field(&raw, "query"), query);
    assert_eq!(json_string_field(&raw, "event_id"), "e\"1\\");
    assert_eq!(json_string_field(&raw, "session_id"), "session-e\"1\\");
    assert_eq!(json_string_field(&raw, "intent"), "search");
    assert!(raw.contains("\"shown\":[0,1]"));
    assert!(raw.contains("\"result_count\":2"));
    assert!(raw.contains("\"clicked\":42"));
    assert!(raw.contains("\"product_view\":false"));
    assert!(raw.contains("\"cart\":false"));
    assert!(raw.contains("\"purchase\":false"));
    assert!(raw.contains("\"repeated\":false"));
    assert!(raw.contains("\"latency_ms\":10"));
    fs::remove_file(&path).unwrap();
}

#[test]
fn jsonl_writes_one_object_per_event_in_insertion_order() {
    let mut store = AnalyticsStore::new();
    store.record(event("first", "alpha", 1));
    store.record(event("second", "beta", 0));

    let path = scratch("lines");
    store.write_jsonl(&path).unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = raw.lines().collect();

    assert_eq!(lines.len(), 2);
    assert_eq!(json_string_field(lines[0], "event_id"), "first");
    assert_eq!(json_string_field(lines[1], "event_id"), "second");
    assert!(lines[0].contains("\"clicked\":null"));
    assert!(lines[0].starts_with('{') && lines[0].ends_with('}'));
    assert!(lines[1].starts_with('{') && lines[1].ends_with('}'));
    fs::remove_file(&path).unwrap();
}

#[test]
fn jsonl_export_truncates_and_keeps_large_ids() {
    let path = scratch("overwrite");
    let mut stale = AnalyticsStore::new();
    stale.record(event("stale", "старый запрос", 1));
    stale.write_jsonl(&path).unwrap();

    let mut store = AnalyticsStore::new();
    let mut record = event("fresh", "новый запрос", 0);
    record.shown = Vec::new();
    record.clicked = Some(u64::MAX);
    store.record(record);
    store.write_jsonl(&path).unwrap();

    let raw = fs::read_to_string(&path).unwrap();
    assert_eq!(raw.lines().count(), 1, "previous export must be truncated");
    assert_eq!(json_string_field(raw.trim_end(), "event_id"), "fresh");
    assert!(raw.contains("\"shown\":[]"));
    assert!(raw.contains(&format!("\"clicked\":{}", u64::MAX)));
    assert!(!raw.contains("\"clicked\":null"));
    fs::remove_file(&path).unwrap();
}

#[test]
fn unmet_demand_ranks_zero_result_queries() {
    let mut store = AnalyticsStore::new();
    for query in ["alpha", "beta", "alpha", "gamma", "gamma", "gamma"] {
        store.record(event("unmet", query, 0));
    }
    store.record(event("met", "alpha", 1));
    store.record(event("other", "delta", 3));

    let aggregate = QueryLogAggregate::from_events(store.events());
    assert_eq!(aggregate.total_unmet(), 6);
    assert_eq!(
        aggregate.top_unmet(10),
        vec![
            ("gamma".to_string(), 3),
            ("alpha".to_string(), 2),
            ("beta".to_string(), 1),
        ]
    );
    assert_eq!(aggregate.top_unmet(2).len(), 2);
    assert!(aggregate.top_unmet(0).is_empty());
    assert_eq!(store.unmet(), aggregate);
    assert_eq!(store.query_log(), aggregate);

    let mut tied = AnalyticsStore::new();
    for query in ["zebra", "apple", "middle"] {
        tied.record(event("tie", query, 0));
    }
    assert_eq!(
        tied.unmet().top_unmet(3),
        vec![
            ("apple".to_string(), 1),
            ("middle".to_string(), 1),
            ("zebra".to_string(), 1),
        ]
    );
}
