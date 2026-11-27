//! События поиска и их локальное хранилище.
//!
//! Идентификаторы события и сессии считаются непрозрачными строками: модуль
//! не генерирует, не разбирает и не проверяет их. Никаких сетевых атрибутов
//! (IP, user-agent, cookie) в событии нет по построению.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use super::metrics::{Metrics, QueryLogAggregate};

/// Одно событие поиска: запрос, показанные результаты и последующие действия.
///
/// `event_id` и `session_id` — непрозрачные строки, предоставленные вызывающим
/// кодом. `shown` и `clicked` содержат непрозрачные числовые идентификаторы
/// документов. Персональные данные в событие не добавляются.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchEvent {
    pub event_id: String,
    pub session_id: String,
    pub query: String,
    pub intent: String,
    pub shown: Vec<u64>,
    pub result_count: usize,
    pub clicked: Option<u64>,
    pub product_view: bool,
    pub cart: bool,
    pub purchase: bool,
    pub repeated: bool,
    pub latency_ms: u32,
}

impl SearchEvent {
    /// Записывает событие как один валидный JSON-объект.
    fn write_json(&self, out: &mut String) {
        out.push('{');
        push_string(out, "event_id", &self.event_id);
        out.push(',');
        push_string(out, "session_id", &self.session_id);
        out.push(',');
        push_string(out, "query", &self.query);
        out.push(',');
        push_string(out, "intent", &self.intent);

        out.push_str(",\"shown\":[");
        for (index, doc_id) in self.shown.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&doc_id.to_string());
        }
        out.push(']');

        out.push_str(",\"result_count\":");
        out.push_str(&self.result_count.to_string());

        out.push_str(",\"clicked\":");
        match self.clicked {
            Some(doc_id) => out.push_str(&doc_id.to_string()),
            None => out.push_str("null"),
        }

        out.push_str(",\"product_view\":");
        out.push_str(bool_literal(self.product_view));
        out.push_str(",\"cart\":");
        out.push_str(bool_literal(self.cart));
        out.push_str(",\"purchase\":");
        out.push_str(bool_literal(self.purchase));
        out.push_str(",\"repeated\":");
        out.push_str(bool_literal(self.repeated));

        out.push_str(",\"latency_ms\":");
        out.push_str(&self.latency_ms.to_string());
        out.push('}');
    }
}

/// Хранилище событий в памяти. Единственный источник истины для метрик,
/// агрегатов и экспорта — события в порядке добавления.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnalyticsStore {
    events: Vec<SearchEvent>,
}

impl AnalyticsStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Добавляет одно событие. Идентификаторы не проверяются и не меняются.
    pub fn record(&mut self, event: SearchEvent) {
        self.events.push(event);
    }

    pub fn events(&self) -> &[SearchEvent] {
        &self.events
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Метрики качества поиска по всем записанным событиям.
    pub fn metrics(&self) -> Metrics {
        Metrics::from_events(&self.events)
    }

    /// Агрегат запросов без результатов.
    pub fn unmet(&self) -> QueryLogAggregate {
        QueryLogAggregate::from_events(&self.events)
    }

    /// Псевдоним [`AnalyticsStore::unmet`], подчёркивающий работу
    /// с журналом запросов.
    pub fn query_log(&self) -> QueryLogAggregate {
        self.unmet()
    }

    /// Экспортирует события в формате JSON Lines: один JSON-объект на строку.
    pub fn write_jsonl(&self, path: &Path) -> std::io::Result<()> {
        let file = File::create(path)?;
        let mut writer = BufWriter::new(file);
        for event in &self.events {
            let mut line = String::new();
            event.write_json(&mut line);
            line.push('\n');
            writer.write_all(line.as_bytes())?;
        }
        writer.flush()
    }
}

fn bool_literal(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

fn push_string(out: &mut String, name: &str, value: &str) {
    out.push('"');
    out.push_str(name);
    out.push_str("\":");
    escape_json_string(value, out);
}

/// Экранирует строку по правилам JSON, включая все управляющие символы
/// `U+0000..U+001F`. Символы вне этой области остаются в UTF-8 как есть.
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

#[cfg(test)]
mod tests {
    use super::escape_json_string;

    #[test]
    fn every_json_control_character_is_escaped() {
        let mut escaped = String::new();
        let value: String = (0..0x20u32)
            .map(|code| char::from_u32(code).unwrap())
            .collect();
        escape_json_string(&value, &mut escaped);
        assert!(!escaped.chars().any(|ch| ch < '\u{20}'));
        assert!(escaped.starts_with("\"\\u0000\\u0001"));
        for literal in ["\\b", "\\t", "\\n", "\\f", "\\r"] {
            assert!(escaped.contains(literal), "missing escape {literal}");
        }
        assert!(escaped.ends_with("\\u001f\""));
    }
}
