//! Дашборд поиска: агрегаты по событиям локального хранилища.
//!
//! Бизнес-поиск — это событие с непустым текстом запроса. Неполный ввод не
//! попадает ни в `searches`, ни в остальные бизнес-метрики
//! (`popular_queries`, перцентили, CTR),
//! но явно виден в `partial_inputs`. Conversion — доля completed-поисков с
//! покупкой; без событий покупки она равна `0.0` («нет данных»), а не 1.0.

use crate::analytics::{AnalyticsStore, SearchEvent};
use std::collections::BTreeMap;

/// Граница «недозаполненной» выдачи: `0 < result_count < 4`.
pub const UNDERFILLED_BELOW: usize = 4;

/// Число строк в каждом рейтинге дашборда.
pub const TOP_ROWS: usize = 10;

/// Срез данных дашборда, вычисленный из событий в порядке добавления.
#[derive(Clone, Debug, PartialEq)]
pub struct DashboardData {
    pub searches: usize,
    pub completed_searches: usize,
    pub partial_inputs: usize,
    pub popular_queries: Vec<(String, usize)>,
    pub zero_result_queries: Vec<(String, usize)>,
    pub underfilled_queries: Vec<(String, usize)>,
    pub correction_queries: Vec<(String, usize)>,
    pub unmet_demand: Vec<(String, usize)>,
    pub intent_histogram: Vec<(String, usize)>,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub ctr: f64,
    pub reformulation_rate: f64,
    pub conversion: f64,
    pub recommendation_clicks: usize,
}

/// Неполный ввод распознаётся только по пустому запросу. Нулевая выдача —
/// полноценный поиск и остаётся в `zero_result_queries`/`unmet_demand`.
fn is_partial_input(event: &SearchEvent) -> bool {
    event.intent.eq_ignore_ascii_case("partial") || event.query.trim().is_empty()
}

fn ratio(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64
    }
}

/// Nearest-rank перцентиль: `ceil(percent * n)`-е значение сортированного
/// массива. Формула без плавающей арифметики и без переполнения.
fn percentile(sorted: &[u32], percent: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let n = sorted.len();
    let rank = (n - n * (100 - percent) / 100).clamp(1, n);
    sorted[rank - 1] as f64
}

fn top_rows(counts: &BTreeMap<String, usize>) -> Vec<(String, usize)> {
    let mut rows: Vec<(String, usize)> = counts
        .iter()
        .map(|(query, &count)| (query.clone(), count))
        .collect();
    rows.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    rows.truncate(TOP_ROWS);
    rows
}

/// Строит дашборд из всех записанных событий.
pub fn build(store: &AnalyticsStore) -> DashboardData {
    let mut popular = BTreeMap::new();
    let mut zero_result = BTreeMap::new();
    let mut underfilled = BTreeMap::new();
    let mut corrections = BTreeMap::new();
    let mut unmet = BTreeMap::new();
    let mut intents = BTreeMap::new();

    let mut completed = 0usize;
    let mut partial = 0usize;
    let mut clicked = 0usize;
    let mut repeated = 0usize;
    let mut purchased = 0usize;
    let mut recommendation_clicks = 0usize;
    let mut latencies = Vec::new();

    for event in store.events() {
        if is_partial_input(event) {
            partial += 1;
            continue;
        }
        completed += 1;
        *popular.entry(event.query.clone()).or_insert(0) += 1;
        *intents.entry(event.intent.clone()).or_insert(0) += 1;

        let poor = event.result_count < UNDERFILLED_BELOW;
        if event.result_count == 0 {
            *zero_result.entry(event.query.clone()).or_insert(0) += 1;
        } else if poor {
            *underfilled.entry(event.query.clone()).or_insert(0) += 1;
        }
        if poor {
            *unmet.entry(event.query.clone()).or_insert(0) += 1;
        }
        if event.repeated {
            *corrections.entry(event.query.clone()).or_insert(0) += 1;
            repeated += 1;
        }
        if event.clicked.is_some() {
            clicked += 1;
        }
        // Клик по документу, которого не было в показанном списке, может
        // прийти только из отдельного результата рекомендаций. Иного явного
        // поля в SearchEvent нет, поэтому других источников не выдумываем.
        if let Some(doc_id) = event.clicked {
            if !event.shown.contains(&doc_id) {
                recommendation_clicks += 1;
            }
        }
        if event.purchase {
            purchased += 1;
        }
        latencies.push(event.latency_ms);
    }
    latencies.sort_unstable();

    DashboardData {
        searches: completed,
        completed_searches: completed,
        partial_inputs: partial,
        popular_queries: top_rows(&popular),
        zero_result_queries: top_rows(&zero_result),
        underfilled_queries: top_rows(&underfilled),
        correction_queries: top_rows(&corrections),
        unmet_demand: top_rows(&unmet),
        intent_histogram: top_rows(&intents),
        p50_ms: percentile(&latencies, 50),
        p95_ms: percentile(&latencies, 95),
        p99_ms: percentile(&latencies, 99),
        ctr: ratio(clicked, completed),
        reformulation_rate: ratio(repeated, completed),
        conversion: ratio(purchased, completed),
        recommendation_clicks,
    }
}

impl DashboardData {
    /// Сериализация вручную: без serde и внешних зависимостей. Все строки
    /// экранируются по правилам JSON, включая управляющие символы.
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(1024);
        out.push('{');
        push_usize(&mut out, "searches", self.searches);
        out.push(',');
        push_usize(&mut out, "completed_searches", self.completed_searches);
        out.push(',');
        push_usize(&mut out, "partial_inputs", self.partial_inputs);
        out.push(',');
        push_pairs(&mut out, "popular_queries", &self.popular_queries);
        out.push(',');
        push_pairs(&mut out, "zero_result_queries", &self.zero_result_queries);
        out.push(',');
        push_pairs(&mut out, "underfilled_queries", &self.underfilled_queries);
        out.push(',');
        push_pairs(&mut out, "correction_queries", &self.correction_queries);
        out.push(',');
        push_pairs(&mut out, "unmet_demand", &self.unmet_demand);
        out.push(',');
        push_pairs(&mut out, "intent_histogram", &self.intent_histogram);
        out.push(',');
        push_f64(&mut out, "p50_ms", self.p50_ms);
        out.push(',');
        push_f64(&mut out, "p95_ms", self.p95_ms);
        out.push(',');
        push_f64(&mut out, "p99_ms", self.p99_ms);
        out.push(',');
        push_f64(&mut out, "ctr", self.ctr);
        out.push(',');
        push_f64(&mut out, "reformulation_rate", self.reformulation_rate);
        out.push(',');
        push_f64(&mut out, "conversion", self.conversion);
        out.push(',');
        push_usize(
            &mut out,
            "recommendation_clicks",
            self.recommendation_clicks,
        );
        out.push(',');
        // Явная пометка «нет данных» вместо выдуманной конверсии.
        push_string(
            &mut out,
            "conversion_status",
            if self.searches == 0 {
                "нет данных"
            } else if self.conversion == 0.0 {
                "0 покупок"
            } else {
                "ok"
            },
        );
        out.push('}');
        out
    }
}

fn push_usize(out: &mut String, name: &str, value: usize) {
    out.push('"');
    out.push_str(name);
    out.push_str("\":");
    out.push_str(&value.to_string());
}

fn push_f64(out: &mut String, name: &str, value: f64) {
    out.push('"');
    out.push_str(name);
    out.push_str("\":");
    if value.is_finite() {
        out.push_str(&value.to_string());
    } else {
        out.push('0');
    }
}

fn push_pairs(out: &mut String, name: &str, pairs: &[(String, usize)]) {
    out.push('"');
    out.push_str(name);
    out.push_str("\":[");
    for (index, (query, count)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('[');
        escape_json_string(query, out);
        out.push(',');
        out.push_str(&count.to_string());
        out.push(']');
    }
    out.push(']');
}

fn push_string(out: &mut String, name: &str, value: &str) {
    out.push('"');
    out.push_str(name);
    out.push_str("\":");
    escape_json_string(value, out);
}

fn escape_json_string(value: &str, out: &mut String) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if c < '\u{20}' => {
                out.push_str("\\u00");
                out.push(hex_digit((c as u32 >> 4) as u8));
                out.push(hex_digit((c as u32 & 0x0f) as u8));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        _ => (b'a' + nibble - 10) as char,
    }
}
