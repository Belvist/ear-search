//! Минимальный std-only HTTP-сервер поиска по реальному каталогу Softline.
//!
//! Запуск:
//!   cargo run --release --example softline_server -- <snapshot_dir> [feed_path]
//!
//! Окружение:
//!   EAR_UI_PORT — порт (по умолчанию 8080); EAR_UI_HOST — адрес слушателя
//!   (по умолчанию 127.0.0.1, в контейнере — 0.0.0.0);
//!   EAR_CATALOG — путь к фиду, если второй аргумент не передан.
//!
//! `feed_path` — реальный фид Softline (YML/XML, в том числе сжатый через
//! `gzip -dc`) или, для отладки, JSONL (одна строка = один товар)/JSON-массив.
//! XML-фид разбирается тем же адаптером, что и `softline_import`. Сервер не
//! генерирует товары: в UI попадают только хиты движка.

// Адаптер принадлежит другой части блока 5; его lint-правки не входят в этот файл.
#[allow(
    dead_code,
    clippy::byte_char_slices,
    clippy::collapsible_match,
    clippy::unnecessary_lazy_evaluations
)]
#[path = "../adapters/softline/mod.rs"]
mod softline;

// Агент подключается через #[path], как и адаптер фида: ядро не меняется и не
// требует правки src/lib.rs до центральной интеграции владельца.
#[path = "../src/agent/mod.rs"]
mod agent;

use ear_search::analytics::dashboard::{build as build_dashboard, DashboardData};
use ear_search::analytics::{AnalyticsStore, Metrics, SearchEvent};
use ear_search::api::SearchEngine;
use ear_search::compiler::ast::Constraint;
use ear_search::document::{AttributeValue, Document};
use ear_search::knowledge::relation::Relation;
use ear_search::language::Context;
use ear_search::recommend::source::{self as recommend_source};
use ear_search::recommend::{recommend, RecommendationKind};
use ear_search::suggest::{ProductSuggestion, SuggestionKind};
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use agent::{AgentConfig, AgentRuntime, CurlTransport};

const USAGE: &str = "usage: softline_server <snapshot_dir> [feed_path]\nenv: EAR_UI_PORT=8080, EAR_CATALOG=/path/to/feed.xml (or catalog.jsonl)";

// ---------------------------------------------------------------- JSON (std only)

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => entries.iter().find(|(name, _)| name == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn text(&self) -> Option<String> {
        match self {
            Json::Null => None,
            Json::Bool(value) => Some(value.to_string()),
            Json::Number(value) => Some(value.to_string()),
            Json::String(value) => Some(value.clone()),
            Json::Array(items) => {
                let parts: Vec<String> = items.iter().filter_map(Json::text).collect();
                (!parts.is_empty()).then(|| parts.join(" / "))
            }
            Json::Object(_) => None,
        }
    }

    fn number(&self) -> Option<f64> {
        match self {
            Json::Number(value) => Some(*value),
            Json::String(value) => parse_number_text(value),
            _ => None,
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn parse(mut self) -> Result<Json, String> {
        self.whitespace();
        let value = self.value()?;
        self.whitespace();
        if self.pos != self.bytes.len() {
            return Err("лишние символы после JSON".to_string());
        }
        Ok(value)
    }

    fn whitespace(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            self.pos += 1;
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.whitespace();
        match self.bytes.get(self.pos).copied() {
            Some(b'"') => Ok(Json::String(self.string()?)),
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(format!("неожидаемый байт в позиции {}", self.pos)),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(())
        } else {
            Err(format!("неверный литерал в позиции {}", self.pos))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err("ожидалась строка".to_string());
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(&byte) = self.bytes.get(self.pos) {
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escape = *self.bytes.get(self.pos).ok_or("незавершённый escape")?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            let code = if (0xD800..=0xDBFF).contains(&first) {
                                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                    return Err("неверная пара суррогатов".to_string());
                                }
                                self.pos += 2;
                                let second = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&second) {
                                    return Err("неверный младший суррогат".to_string());
                                }
                                0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
                            } else {
                                first
                            };
                            out.push(char::from_u32(code).ok_or("неверный Unicode")?);
                        }
                        _ => return Err("неизвестный escape".to_string()),
                    }
                }
                0..=0x1f => return Err("управляющий символ в строке".to_string()),
                _ => {
                    let start = self.pos - 1;
                    let length = utf8_length(byte);
                    let end = start + length;
                    let slice = self
                        .bytes
                        .get(start..end)
                        .ok_or("оборванная UTF-8 последовательность")?;
                    out.push_str(std::str::from_utf8(slice).map_err(|_| "неверная UTF-8")?);
                    self.pos = end;
                }
            }
        }
        Err("незакрытая строка".to_string())
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or("неверное \\u")?;
        self.pos += 4;
        let text = std::str::from_utf8(slice).map_err(|_| "неверное \\u")?;
        u32::from_str_radix(text, 16).map_err(|_| "неверное \\u".to_string())
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        while self.bytes.get(self.pos).is_some_and(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E')
        }) {
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "число")?;
        text.parse::<f64>()
            .map(Json::Number)
            .map_err(|_| "неверное число".to_string())
    }

    fn array(&mut self) -> Result<Json, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.whitespace();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.whitespace();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err("ожидалась запятая или ]".to_string()),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.pos += 1;
        let mut entries = Vec::new();
        self.whitespace();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(Json::Object(entries));
        }
        loop {
            self.whitespace();
            let key = self.string()?;
            self.whitespace();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err("ожидалось двоеточие".to_string());
            }
            self.pos += 1;
            let value = self.value()?;
            entries.push((key, value));
            self.whitespace();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(entries));
                }
                _ => return Err("ожидалась запятая или }".to_string()),
            }
        }
    }
}

fn utf8_length(byte: u8) -> usize {
    match byte {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

fn parse_number_text(text: &str) -> Option<f64> {
    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    let compact = compact.replace(',', ".");
    let mut digits = String::new();
    for ch in compact.chars() {
        if ch.is_ascii_digit() || ch == '.' || ch == '-' {
            digits.push(ch);
        } else {
            break;
        }
    }
    digits.parse().ok()
}

// ---------------------------------------------------------- feed -> Document

fn stable_id(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

fn field(root: &Json, keys: &[&str]) -> String {
    for key in keys {
        if let Some(text) = root.get(key).and_then(Json::text) {
            if !text.trim().is_empty() {
                return text;
            }
        }
    }
    String::new()
}

fn price_attribute(root: &Json, value: &Json) -> Option<AttributeValue> {
    let default_unit = root
        .get("currency")
        .and_then(Json::text)
        .unwrap_or_default();
    let (number, unit) = match value {
        Json::Object(_) => (
            value
                .get("value")
                .and_then(Json::number)
                .or_else(|| value.get("amount").and_then(Json::number)),
            value
                .get("currency")
                .and_then(Json::text)
                .unwrap_or(default_unit),
        ),
        _ => (value.number(), default_unit),
    };
    match number {
        Some(value) => Some(AttributeValue::Number { value, unit }),
        None => value.text().map(AttributeValue::Text),
    }
}

fn to_document(root: &Json, fallback_id: u64) -> Document {
    let id = match root.get("id").or_else(|| root.get("product_id")) {
        Some(Json::Number(value)) if *value >= 0.0 && value.fract() == 0.0 => *value as u64,
        Some(value) => value
            .text()
            .and_then(|text| text.parse().ok())
            .unwrap_or(fallback_id),
        None => fallback_id,
    };

    let mut attributes: Vec<(String, AttributeValue)> = Vec::new();
    if let Some(Json::Object(entries)) = root.get("attributes") {
        for (key, value) in entries {
            let converted = if key == "price" {
                price_attribute(root, value)
            } else {
                match value {
                    Json::Null | Json::Object(_) => None,
                    _ => value.text().map(AttributeValue::Text),
                }
            };
            if let Some(converted) = converted {
                attributes.push((key.clone(), converted));
            }
        }
    }
    for key in [
        "vendor",
        "vendor_code",
        "price",
        "url",
        "picture",
        "category_path",
        "product_type",
        "group_id",
        "availability",
        "brand",
    ] {
        let Some(value) = root.get(key) else { continue };
        if attributes.iter().any(|(name, _)| name == key) {
            continue;
        }
        let converted = if key == "price" {
            price_attribute(root, value)
        } else {
            match value {
                Json::Null | Json::Object(_) => None,
                _ => value.text().map(AttributeValue::Text),
            }
        };
        if let Some(converted) = converted {
            attributes.push((key.to_string(), converted));
        }
    }

    Document {
        id,
        title: field(root, &["title", "name", "product_name", "model"]),
        sku: field(root, &["vendor_code", "sku", "article", "code"]),
        description: field(root, &["description", "description_short", "summary"]),
        category: field(root, &["category_path", "category", "category_name"]),
        attributes,
    }
}

fn looks_like_feed(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if [".xml", ".yml", ".yaml", ".gz"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        return true;
    }
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut probe = [0u8; 512];
    let read = file.read(&mut probe).unwrap_or(0);
    String::from_utf8_lossy(&probe[..read])
        .trim_start()
        .starts_with('<')
}

fn load_documents(path: &str) -> Result<Vec<Document>, String> {
    if looks_like_feed(path) {
        let imported = softline::import_feed(std::path::Path::new(path))
            .map_err(|error| format!("{path}: {error}"))?;
        return Ok(imported.documents);
    }
    let content = fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    let content = content.trim_start_matches('\u{feff}');
    let mut documents = Vec::new();

    if content.trim_start().starts_with('[') {
        let parsed = Parser::new(content).parse()?;
        let Json::Array(items) = parsed else {
            return Err("ожидался JSON-массив товаров".to_string());
        };
        for item in items {
            let fallback = stable_id(format!("{item:?}").as_bytes());
            documents.push(to_document(&item, fallback));
        }
        return Ok(documents);
    }

    for (line_number, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parsed = Parser::new(line)
            .parse()
            .map_err(|error| format!("{path}:{}: {error}", line_number + 1))?;
        documents.push(to_document(&parsed, stable_id(line.as_bytes())));
    }
    Ok(documents)
}

// -------------------------------------------------------------- JSON response

fn push_json_string(out: &mut String, value: &str) {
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
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_field(key: &str, value: &str) -> String {
    let mut out = String::new();
    push_json_string(&mut out, key);
    out.push(':');
    push_json_string(&mut out, value);
    out
}

fn json_bool_field(key: &str, value: bool) -> String {
    let mut out = String::new();
    push_json_string(&mut out, key);
    out.push(':');
    out.push_str(if value { "true" } else { "false" });
    out
}

fn json_number_field(key: &str, value: f64) -> String {
    let mut out = String::new();
    push_json_string(&mut out, key);
    out.push(':');
    out.push_str(&value.to_string());
    out
}

fn attribute<'a>(document: &'a Document, key: &str) -> Option<&'a AttributeValue> {
    document
        .attributes
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn attribute_text(document: &Document, key: &str) -> String {
    match attribute(document, key) {
        Some(AttributeValue::Text(text)) => text.clone(),
        Some(AttributeValue::Number { value, unit }) => {
            let number = if value.fract() == 0.0 {
                format!("{value:.0}")
            } else {
                value.to_string()
            };
            if unit.is_empty() {
                number
            } else {
                format!("{number} {unit}")
            }
        }
        None => String::new(),
    }
}

/// Facets are read from the real catalogue at startup, never hardcoded.
struct Facets {
    brands: Vec<String>,
    types: Vec<String>,
}

struct App {
    engine: SearchEngine,
    by_id: HashMap<u64, usize>,
    /// Bridge: when `SearchEngine::analytics_store()` is integrated, switch
    /// these reads/writes to that store. Until then the events below are the
    /// single source of truth, built from the very requests the UI sent.
    events: Mutex<Vec<SearchEvent>>,
    last_query: Mutex<HashMap<String, String>>,
    event_counter: AtomicU64,
    facets: Facets,
    relations: Vec<Relation>,
}

fn normalize_key(value: &str) -> String {
    value
        .trim()
        .to_lowercase()
        .chars()
        .map(|ch| if ch == 'ё' { 'е' } else { ch })
        .collect()
}

fn query_tokens(query: &str) -> Vec<String> {
    let mut tokens: Vec<String> = query
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| token.chars().count() >= 2)
        .map(normalize_key)
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens
}

fn price_number(document: &Document) -> Option<f64> {
    match attribute(document, "price") {
        Some(AttributeValue::Number { value, .. }) if value.is_finite() && *value > 0.0 => {
            Some(*value)
        }
        Some(AttributeValue::Text(text)) => parse_number_text(text).filter(|value| *value > 0.0),
        _ => None,
    }
}

fn compare_price(left: &Document, right: &Document) -> Ordering {
    match (price_number(left), price_number(right)) {
        (Some(left), Some(right)) => left.total_cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn availability_text(document: &Document) -> String {
    let value = attribute_text(document, "availability");
    if !value.is_empty() {
        return value;
    }
    match attribute_text(document, "available").as_str() {
        "true" => "В наличии".to_string(),
        "false" => "Нет в наличии".to_string(),
        _ => String::new(),
    }
}

/// Attributes that actually contain query tokens: the UI highlights only
/// those, so no match is invented by the presentation layer.
fn matched_json(document: &Document, tokens: &[String]) -> String {
    let mut entries = Vec::new();
    for key in [
        "vendor",
        "brand",
        "product_type",
        "category_path",
        "vendor_code",
        "available",
    ] {
        let value = attribute_text(document, key);
        if value.is_empty() || value == "price_missing" {
            continue;
        }
        let folded = normalize_key(&value);
        if tokens.iter().any(|token| folded.contains(token.as_str())) {
            let mut entry = String::from("{");
            entry.push_str(&json_field("key", key));
            entry.push(',');
            entry.push_str(&json_field("value", &value));
            entry.push('}');
            entries.push(entry);
        }
        if entries.len() == 4 {
            break;
        }
    }
    format!("[{}]", entries.join(","))
}

fn card_json(document: &Document, doc_id: u64, tokens: &[String]) -> String {
    let mut fields = vec![format!("\"doc_id\":{doc_id}")];
    fields.push(json_field("title", &document.title));
    let sku = attribute_text(document, "vendor_code");
    fields.push(json_field(
        "sku",
        if sku.is_empty() { &document.sku } else { &sku },
    ));
    let vendor = attribute_text(document, "vendor");
    let brand = attribute_text(document, "brand");
    fields.push(json_field(
        "vendor",
        if vendor.is_empty() { &brand } else { &vendor },
    ));
    let price = attribute_text(document, "price");
    fields.push(json_field(
        "price",
        if price == "price_missing" { "" } else { &price },
    ));
    fields.push(json_field("url", &attribute_text(document, "url")));
    fields.push(json_field("picture", &attribute_text(document, "picture")));
    let category = attribute_text(document, "category_path");
    fields.push(json_field(
        "category",
        if category.is_empty() {
            &document.category
        } else {
            &category
        },
    ));
    let availability = availability_text(document);
    if !availability.is_empty() {
        fields.push(json_field("availability", &availability));
    }
    fields.push(format!("\"matched\":{}", matched_json(document, tokens)));
    format!("{{{}}}", fields.join(","))
}

#[derive(Default)]
struct Filters {
    brand: String,
    product_type: String,
    available: bool,
    min: Option<f64>,
    max: Option<f64>,
    sort: String,
}

impl Filters {
    fn active(&self) -> bool {
        !self.brand.is_empty()
            || !self.product_type.is_empty()
            || self.available
            || self.min.is_some()
            || self.max.is_some()
    }
}

fn parse_filters(query: &str) -> Filters {
    let number = |key: &str| -> Option<f64> {
        let value = query_value(query, key).parse::<f64>().ok()?;
        (value.is_finite() && value >= 0.0).then_some(value)
    };
    Filters {
        brand: query_value(query, "brand"),
        product_type: query_value(query, "type"),
        available: matches!(
            query_value(query, "available").as_str(),
            "1" | "true" | "yes"
        ),
        min: number("min"),
        max: number("max"),
        sort: query_value(query, "sort"),
    }
}

fn matches_filters(document: &Document, filters: &Filters) -> bool {
    if !filters.brand.is_empty() {
        let wanted = normalize_key(&filters.brand);
        let vendor = normalize_key(&attribute_text(document, "vendor"));
        let brand = normalize_key(&attribute_text(document, "brand"));
        if vendor != wanted && brand != wanted {
            return false;
        }
    }
    if !filters.product_type.is_empty()
        && normalize_key(&attribute_text(document, "product_type"))
            != normalize_key(&filters.product_type)
    {
        return false;
    }
    if filters.available {
        let available = normalize_key(&attribute_text(document, "available")) == "true";
        let label = normalize_key(&availability_text(document));
        let in_stock = label.contains("в наличии") && !label.contains("нет в наличии");
        if !available && !in_stock {
            return false;
        }
    }
    if filters.min.is_some() || filters.max.is_some() {
        let Some(price) = price_number(document) else {
            return false;
        };
        if filters.min.is_some_and(|min| price < min) || filters.max.is_some_and(|max| price > max)
        {
            return false;
        }
    }
    true
}

fn facets_json(facets: &Facets) -> String {
    fn array(values: &[String]) -> String {
        let mut out = String::from("[");
        for (index, value) in values.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            push_json_string(&mut out, value);
        }
        out.push(']');
        out
    }
    format!(
        "{{\"brands\":{},\"types\":{}}}",
        array(&facets.brands),
        array(&facets.types)
    )
}

fn constraint_text(constraint: &Constraint) -> String {
    match constraint {
        Constraint::Available => "только в наличии".to_string(),
        Constraint::Brand(brand) => format!("бренд: {brand}"),
        Constraint::Category(category) => format!("категория: {category}"),
        Constraint::ExcludeBrand(brand) => format!("исключая бренд: {brand}"),
        Constraint::AttributeEquals(key, _) => format!("атрибут: {key}"),
        Constraint::AttributeRange(key, range) => {
            format!("{key}: {}–{}", range.min, range.max)
        }
    }
}

fn explanation_item(title: &str, detail: &str) -> String {
    let mut out = String::from("{");
    out.push_str(&json_field("title", title));
    out.push(',');
    out.push_str(&json_field("detail", detail));
    out.push('}');
    out
}

/// Correction/intent comes from the engine compiler and language processor;
/// no explanation is emitted when the engine has nothing to say.
fn explanation_json(engine: &SearchEngine, query: &str) -> String {
    let mut items = Vec::new();
    if !query.trim().is_empty() {
        let normalized =
            ear_search::language::normalize_with(query, Context::default(), engine.dictionary());
        if normalize_key(&normalized.canonical) != normalize_key(&normalized.original) {
            let detail = format!("{} → {}", normalized.original, normalized.canonical);
            items.push(explanation_item("Исправление запроса", &detail));
        }
        for alternative in normalized.alternatives.iter().take(2) {
            if alternative.confidence >= 0.35
                && normalize_key(&alternative.text) != normalize_key(&normalized.canonical)
            {
                let detail = format!(
                    "{} (уверенность {:.2})",
                    alternative.text, alternative.confidence
                );
                items.push(explanation_item("Возможный смысл", &detail));
            }
        }
        let compiled = engine.compile(query, Context::default());
        let mut seen = HashSet::new();
        for interpretation in compiled.interpretations.iter().take(3) {
            for constraint in &interpretation.constraints {
                let text = constraint_text(constraint);
                if seen.insert(text.clone()) {
                    items.push(explanation_item("Ограничение запроса", &text));
                }
            }
        }
    }
    format!("{{\"items\":[{}]}}", items.join(","))
}

/// Returns the response body, shown count and shown document ids (for analytics).
fn search_response(
    app: &App,
    query: &str,
    filters: &Filters,
    partial: bool,
) -> (String, usize, Vec<u64>) {
    let documents = app.engine.documents();
    // Незавершённое слово: один поиск по уточнённой подсказке вместо двух
    // полноценных проходов (исходный текст + категория).
    let mut effective_query = query.to_string();
    if partial && query.trim().chars().count() >= 2 {
        let suggestions = app.engine.suggest_products(query, 8);
        if let Some(top) = suggestions.iter().find(|suggestion| {
            suggestion.priority >= 85
                && matches!(
                    suggestion.kind,
                    SuggestionKind::Category | SuggestionKind::Query | SuggestionKind::Brand
                )
        }) {
            effective_query = top.text.clone();
        }
    }
    // Фильтры и сортировка применяются до Top-K: иначе подходящие товары
    // теряются, не попав в первые 80 кандидатов.
    let pool = if filters.active() || filters.sort != "relevance" {
        240
    } else {
        20
    };
    let hits = if effective_query.trim().is_empty() {
        Vec::new()
    } else {
        app.engine
            .search_diverse_ranked(&effective_query, Context::default(), pool, 1)
    };
    let tokens = query_tokens(query);
    let mut picked: Vec<(u64, usize)> = hits
        .into_iter()
        .filter_map(|hit| {
            let index = *app.by_id.get(&hit.doc_id)?;
            let document = documents.get(index)?;
            matches_filters(document, filters).then_some((hit.doc_id, index))
        })
        .collect();
    let candidates = picked.len();
    match filters.sort.as_str() {
        "price_asc" => {
            picked.sort_by(|left, right| compare_price(&documents[left.1], &documents[right.1]))
        }
        "price_desc" => {
            picked.sort_by(|left, right| compare_price(&documents[right.1], &documents[left.1]))
        }
        "title" => picked.sort_by(|left, right| {
            normalize_key(&documents[left.1].title).cmp(&normalize_key(&documents[right.1].title))
        }),
        _ => {}
    }
    picked.truncate(20);

    let mut items = Vec::with_capacity(picked.len());
    let mut shown = Vec::with_capacity(picked.len());
    for (doc_id, index) in picked {
        shown.push(doc_id);
        items.push(card_json(&documents[index], doc_id, &tokens));
    }

    let mut out = String::from("{\"query\":");
    push_json_string(&mut out, query);
    out.push_str(",\"hits\":[");
    out.push_str(&items.join(","));
    out.push_str("],\"count\":");
    out.push_str(&shown.len().to_string());
    out.push_str(",\"candidates\":");
    out.push_str(&candidates.to_string());
    out.push_str(",\"partial\":");
    out.push_str(if partial { "true" } else { "false" });
    out.push_str(",\"facets\":");
    out.push_str(&facets_json(&app.facets));
    out.push_str(",\"explanation\":");
    out.push_str(&explanation_json(&app.engine, query));
    // Отдельный канал альтернатив: считается только при нехватке точных
    // совпадений и никогда не смешивается с основной выдачей.
    if !partial && shown.len() < 4 && !query.trim().is_empty() {
        let channel = app
            .engine
            .search_with_alternatives(query, Context::default(), 20, 1);
        // В канале точных совпадений показываем только то, что реально
        // прошло фильтры интерфейса и видно пользователю.
        let visible_exact: Vec<u64> = channel
            .exact_matches
            .iter()
            .copied()
            .filter(|id| shown.contains(id))
            .collect();
        out.push_str(",\"exact_matches\":[");
        out.push_str(
            &visible_exact
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push_str("],\"alternatives\":[");
        let mut alt_items = Vec::new();
        for alternative in &channel.alternatives {
            if let Some(&index) = app.by_id.get(&alternative.doc_id) {
                let reasons = alternative
                    .reasons
                    .iter()
                    .map(|reason| {
                        let mut value = String::new();
                        push_json_string(&mut value, &reason.describe());
                        value
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                alt_items.push(format!(
                    "{{\"doc_id\":{},\"reasons\":[{}],\"card\":{}}}",
                    alternative.doc_id,
                    reasons,
                    card_json(&documents[index], alternative.doc_id, &tokens)
                ));
            }
        }
        out.push_str(&alt_items.join(","));
        out.push_str("],\"total_matches\":");
        out.push_str(&channel.total_matches.to_string());
        out.push_str(",\"shortfall\":true");
    }
    out.push('}');
    (out, shown.len(), shown)
}

// ------------------------------------------------- analytics bridge (std only)

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

fn clean_id(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .take(64)
        .collect()
}

fn session_id(head: &str, query: &str, app: &App) -> String {
    let from_query = clean_id(&query_value(query, "session_id"));
    let from_cookie = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if !name.eq_ignore_ascii_case("cookie") {
                return None;
            }
            value.split(';').find_map(|part| {
                let (key, val) = part.trim().split_once('=')?;
                (key == "ear_sid").then(|| clean_id(val))
            })
        })
        .unwrap_or_default();
    let chosen = if !from_query.is_empty() {
        from_query
    } else {
        from_cookie
    };
    if chosen.is_empty() {
        format!(
            "s-{}-{}",
            now_nanos(),
            app.event_counter.load(AtomicOrdering::Relaxed)
        )
    } else {
        chosen
    }
}

fn next_event_id(app: &App) -> String {
    format!(
        "e-{}-{}",
        now_nanos(),
        app.event_counter.fetch_add(1, AtomicOrdering::Relaxed)
    )
}

fn record_search(
    app: &App,
    session: &str,
    query: &str,
    partial: bool,
    shown: Vec<u64>,
    result_count: usize,
    latency_ms: u32,
) {
    let repeated = if partial {
        false
    } else {
        let mut last = app
            .last_query
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let repeated = last.get(session).is_some_and(|previous| previous == query);
        last.insert(session.to_string(), query.to_string());
        repeated
    };
    // `partial` is encoded in `intent`: a keystroke is recorded for query-log
    // analysis but excluded from business metrics below. No sale is created.
    let event = SearchEvent {
        event_id: next_event_id(app),
        session_id: session.to_string(),
        query: query.to_string(),
        intent: if partial { "partial" } else { "search" }.to_string(),
        shown,
        result_count,
        clicked: None,
        product_view: false,
        cart: false,
        purchase: false,
        repeated,
        latency_ms,
    };
    app.events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(event);
}

fn completed_events(app: &App) -> Vec<SearchEvent> {
    app.events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|event| event.intent != "partial")
        .cloned()
        .collect()
}

fn mark_product_view(app: &App, session: &str) {
    let mut events = app.events.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(event) = events.iter_mut().rev().find(|event| {
        event.session_id == session && event.intent != "partial" && !event.query.is_empty()
    }) {
        event.product_view = true;
    }
}

fn event_json(event: &SearchEvent) -> String {
    let mut out = String::from("{");
    out.push_str(&json_field("event_id", &event.event_id));
    out.push(',');
    out.push_str(&json_field("session_id", &event.session_id));
    out.push(',');
    out.push_str(&json_field("query", &event.query));
    out.push(',');
    out.push_str(&json_field("intent", &event.intent));
    out.push_str(",\"shown\":[");
    for (index, doc_id) in event.shown.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&doc_id.to_string());
    }
    out.push(']');
    let _ = write!(out, ",\"result_count\":{},\"clicked\":", event.result_count);
    match event.clicked {
        Some(doc_id) => {
            let _ = write!(out, "{doc_id}");
        }
        None => out.push_str("null"),
    }
    for (name, value) in [
        ("product_view", event.product_view),
        ("cart", event.cart),
        ("purchase", event.purchase),
        ("repeated", event.repeated),
    ] {
        out.push(',');
        out.push_str(&json_bool_field(name, value));
    }
    let _ = write!(out, ",\"latency_ms\":{}}}", event.latency_ms);
    out
}

/// Дашборд строится из всех событий приложения; `dashboard::build` сам
/// отделяет partial-ввод и не превращает отсутствие данных в нули-данные.
fn dashboard_from_app(app: &App) -> DashboardData {
    let events = app.events.lock().unwrap_or_else(|error| error.into_inner());
    let mut store = AnalyticsStore::new();
    for event in events.iter() {
        store.record(event.clone());
    }
    build_dashboard(&store)
}

fn analytics_json(app: &App) -> String {
    let events = app
        .events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let completed = completed_events(app);
    let metrics: Metrics = Metrics::from_events(&completed);
    let dashboard = dashboard_from_app(app);
    let mut store = AnalyticsStore::new();
    for event in &completed {
        store.record(event.clone());
    }
    let unmet = store.unmet().top_unmet(10);
    let partial_events = events.len() - completed.len();

    let mut out = String::from("{\"metrics\":{\"searches\":");
    out.push_str(&metrics.searches.to_string());
    for (name, value) in [
        ("zero_results_rate", metrics.zero_results_rate),
        ("search_ctr", metrics.search_ctr),
        ("reformulation_rate", metrics.reformulation_rate),
        ("search_conversion", metrics.search_conversion),
        ("product_view_rate", metrics.product_view_rate),
        ("cart_rate", metrics.cart_rate),
        ("avg_latency_ms", metrics.avg_latency_ms),
        ("p50_latency_ms", dashboard.p50_ms),
        ("p95_latency_ms", metrics.p95_latency_ms),
    ] {
        out.push(',');
        out.push_str(&json_number_field(name, value));
    }
    let _ = write!(
        out,
        "}},\"total_events\":{},\"completed_events\":{},\"partial_events\":{},",
        events.len(),
        completed.len(),
        partial_events
    );
    out.push_str("\"unmet\":[");
    for (index, (query, count)) in unmet.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('[');
        push_json_string(&mut out, query);
        let _ = write!(out, ",{count}]");
    }
    out.push_str("],\"events\":[");
    let recent: Vec<&SearchEvent> = events.iter().rev().take(50).collect();
    for (index, event) in recent.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&event_json(event));
    }
    out.push_str("],\"dashboard\":");
    out.push_str(&dashboard.to_json());
    out.push_str(",\"note\":");
    push_json_string(
        &mut out,
        "Metrics count completed searches only; partial keystroke events are logged with intent=partial and excluded.",
    );
    out.push('}');
    out
}

fn html_escape(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn analytics_html(app: &App) -> String {
    let events = app
        .events
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let completed = completed_events(app);
    let dashboard = dashboard_from_app(app);
    let product_views = completed.iter().filter(|event| event.product_view).count();
    let reformulations = completed.iter().filter(|event| event.repeated).count();
    let zero_results: usize = dashboard
        .zero_result_queries
        .iter()
        .map(|(_, count)| *count)
        .sum();
    let unmet_total: usize = dashboard.unmet_demand.iter().map(|(_, count)| *count).sum();

    let mut out = String::from(
        "<!doctype html><html lang=\"ru\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"dark\">\
         <title>EAR Search — аналитика</title><link rel=\"icon\" href=\"data:,\">\
         <link rel=\"stylesheet\" href=\"/style.css\"><style>\
         .analytics h1{font-size:18px;font-weight:500;margin:0 0 12px}\
         .stats{display:grid;grid-template-columns:repeat(auto-fit,minmax(112px,1fr));gap:8px;margin-top:14px}\
         .stat{background:var(--surface);border-radius:12px;padding:10px 12px}\
         .stat b{display:block;font-size:18px;font-weight:500;color:var(--ink)}\
         .stat span{color:var(--secondary);font-size:11px}\
         .analytics h2{margin:22px 0 8px;font-size:12px;font-weight:500;color:var(--secondary)}\
         .analytics table{width:100%;border-collapse:collapse;background:var(--surface);border-radius:12px;overflow:hidden;font-size:12px}\
         .analytics td,.analytics th{padding:8px 12px;border-bottom:1px solid #3f3f3f;text-align:left;color:var(--ink)}\
         .analytics th{color:var(--secondary);font-weight:500}\
         .analytics td:last-child,.analytics th:last-child{text-align:right;width:64px}\
         .analytics .note,.analytics .empty p{margin:0;color:var(--secondary);font-size:11px}\
         .analytics a{color:var(--secondary);font-size:12px;text-decoration:none}\
         .analytics a:hover{color:var(--ink)}\
         </style></head><body><main class=\"shell analytics\">\
         <h1>Аналитика поиска</h1>",
    );

    if events.is_empty() {
        out.push_str(
            "<div class=\"empty\"><p>Событий пока нет. Дашборд заполнится после первого поиска \
             — числа не выдумываются.</p></div>",
        );
    } else if dashboard.searches == 0 {
        let _ = write!(
            out,
            "<div class=\"empty\"><p>Завершённых поисков пока нет. Частичный ввод: {} \
             (в бизнес-метрики не входит).</p></div>",
            dashboard.partial_inputs
        );
    } else {
        let tiles = [
            ("Завершённых поисков", dashboard.searches.to_string()),
            ("Частичный ввод", dashboard.partial_inputs.to_string()),
            ("Пустые выдачи", zero_results.to_string()),
            ("Просмотры карточки", product_views.to_string()),
            ("Переформулировки", reformulations.to_string()),
            ("P50, мс", format!("{:.0}", dashboard.p50_ms)),
            ("P95, мс", format!("{:.0}", dashboard.p95_ms)),
            ("CTR, %", format!("{:.0}", dashboard.ctr * 100.0)),
        ];
        out.push_str("<div class=\"stats\">");
        for (label, value) in tiles {
            let _ = write!(
                out,
                "<div class=\"stat\"><b>{}</b><span>{}</span></div>",
                html_escape(&value),
                html_escape(label)
            );
        }
        out.push_str("</div>");

        out.push_str(
            "<h2>Запросы без результатов</h2><table><tr><th>Запрос</th><th>Число</th></tr>",
        );
        if dashboard.zero_result_queries.is_empty() {
            out.push_str("<tr><td>Нет</td><td>0</td></tr>");
        } else {
            for (query, count) in &dashboard.zero_result_queries {
                let _ = write!(
                    out,
                    "<tr><td>{}</td><td>{}</td></tr>",
                    html_escape(query),
                    count
                );
            }
        }
        out.push_str("</table>");

        out.push_str(
            "<h2>Неудовлетворённый спрос</h2><table><tr><th>Запрос</th><th>Число</th></tr>",
        );
        if dashboard.unmet_demand.is_empty() {
            out.push_str("<tr><td>Нет</td><td>0</td></tr>");
        } else {
            for (query, count) in &dashboard.unmet_demand {
                let _ = write!(
                    out,
                    "<tr><td>{}</td><td>{}</td></tr>",
                    html_escape(query),
                    count
                );
            }
        }
        out.push_str("</table>");
        let _ = write!(
            out,
            "<p class=\"note\">Всего запросов без результатов: {unmet_total}. \
             Посимвольный ввод (partial) пишется в журнал, но исключён из всех показателей \
             и рейтингов. Покупки и корзина не фиксируются.</p>",
        );
    }
    out.push_str(
        "<p><a href=\"/\">← К поиску</a> · <a href=\"/api/analytics\">JSON</a></p>\
                 </main></body></html>",
    );
    out
}

// ----------------------------------------------------------- engine bridges

fn suggestion_kind(kind: SuggestionKind) -> &'static str {
    match kind {
        SuggestionKind::Query => "query",
        SuggestionKind::Category => "category",
        SuggestionKind::Brand => "brand",
        SuggestionKind::Product => "product",
    }
}

/// Suggestions come from the engine's real prefix index. Photos, titles and
/// prices are attached from the first real document of each suggestion.
fn suggest_json(app: &App, query: &str) -> String {
    let suggestions: Vec<ProductSuggestion> = if query.trim().is_empty() {
        Vec::new()
    } else {
        app.engine.suggest_products(query, 8)
    };
    let documents = app.engine.documents();
    let tokens = query_tokens(query);
    let mut items = Vec::new();
    for suggestion in suggestions {
        let mut item = String::from("{");
        item.push_str(&json_field("text", &suggestion.text));
        item.push(',');
        item.push_str(&json_field("kind", suggestion_kind(suggestion.kind)));
        item.push_str(",\"popularity\":");
        item.push_str(&suggestion.popularity.to_string());
        item.push_str(",\"priority\":");
        item.push_str(&suggestion.priority.to_string());
        item.push_str(",\"doc_ids\":[");
        for (index, doc_id) in suggestion.doc_ids.iter().enumerate() {
            if index > 0 {
                item.push(',');
            }
            let _ = write!(item, "{doc_id}");
        }
        item.push(']');
        if let Some(&doc_id) = suggestion.doc_ids.first() {
            if let Some(&index) = app.by_id.get(&doc_id) {
                if let Some(document) = documents.get(index) {
                    item.push_str(",\"card\":");
                    item.push_str(&card_json(document, doc_id, &tokens));
                }
            }
        }
        item.push('}');
        items.push(item);
    }
    let mut out = String::from("{\"query\":");
    push_json_string(&mut out, query);
    out.push_str(",\"suggestions\":[");
    out.push_str(&items.join(","));
    out.push_str("],\"source\":\"engine\"}");
    out
}

fn recommendation_kind(kind: RecommendationKind) -> &'static str {
    match kind {
        RecommendationKind::Alternative => "alternative",
        RecommendationKind::Component => "component",
        RecommendationKind::Upsell => "upsell",
        RecommendationKind::CrossSell => "cross_sell",
        RecommendationKind::CheaperVariant => "cheaper_variant",
    }
}

/// Related products come from explicit relations and numeric evidence in the
/// engine, never from co-occurrence or invented "similar items".
fn shown_in_related(related: &[String], doc_id: u64) -> bool {
    let marker = format!("\"doc_id\":{doc_id},");
    related.iter().any(|item| item.contains(&marker))
}

fn product_json(app: &App, id: u64, session: &str) -> String {
    let mut out = String::from("{\"product\":");
    let found = app
        .by_id
        .get(&id)
        .and_then(|index| app.engine.documents().get(*index));
    match found {
        Some(document) => {
            out.push_str(&card_json(document, id, &[]));
            let recommendations = recommend(
                document,
                app.engine.documents(),
                &app.relations,
                app.engine.knowledge(),
                8,
            );
            let documents = app.engine.documents();
            let mut related = Vec::new();
            for recommendation in recommendations {
                let Some(&index) = app.by_id.get(&recommendation.doc_id) else {
                    continue;
                };
                let Some(candidate) = documents.get(index) else {
                    continue;
                };
                let mut item = String::from("{");
                let _ = write!(item, "\"doc_id\":{},", recommendation.doc_id);
                item.push_str(&json_field(
                    "kind",
                    recommendation_kind(recommendation.kind),
                ));
                let _ = write!(item, ",\"confidence\":{},", recommendation.confidence);
                item.push_str(&json_field("reason", &recommendation.reason));
                item.push_str(",\"card\":");
                item.push_str(&card_json(candidate, recommendation.doc_id, &[]));
                item.push('}');
                related.push(item);
            }
            // Проверенные демонстрационные связи из реального фида: каждая
            // строка содержит источник доказательства и дату проверки.
            let demo = recommend_source::embedded_demo_relations().unwrap_or_default();
            for relation in recommend_source::demo_relations_for(&demo, &id.to_string()) {
                // Непроверенные строки остаются в датасете, но не показываются
                // как подтверждённые рекомендации в карточке товара.
                if !relation.verified {
                    continue;
                }
                let Ok(target_id) = relation.recommended_offer_id.parse::<u64>() else {
                    continue;
                };
                if shown_in_related(&related, target_id) {
                    continue;
                }
                let Some(&index) = app.by_id.get(&target_id) else {
                    continue;
                };
                let Some(candidate) = documents.get(index) else {
                    continue;
                };
                let kind = match relation.kind.engine_kind() {
                    recommend_source::RelationKind::Alternative => RecommendationKind::Alternative,
                    recommend_source::RelationKind::Compatible => RecommendationKind::Component,
                    recommend_source::RelationKind::Component => RecommendationKind::Component,
                    recommend_source::RelationKind::Upsell => RecommendationKind::Upsell,
                    recommend_source::RelationKind::CrossSell => RecommendationKind::CrossSell,
                };
                let mut item = String::from("{");
                let _ = write!(item, "\"doc_id\":{target_id},");
                item.push_str(&json_field("kind", recommendation_kind(kind)));
                let _ = write!(
                    item,
                    ",\"confidence\":{},",
                    if relation.verified { 1.0 } else { 0.5 }
                );
                item.push_str(&json_field(
                    "reason",
                    &format!(
                        "{} Источник: {} (проверено {})",
                        relation.explanation, relation.source_url, relation.verified_on
                    ),
                ));
                item.push_str(",\"card\":");
                item.push_str(&card_json(candidate, target_id, &[]));
                item.push('}');
                related.push(item);
            }
            out.push_str(",\"related\":[");
            out.push_str(&related.join(","));
            out.push(']');
            out.push_str(",\"related_note\":");
            push_json_string(
                &mut out,
                if related.is_empty() {
                    "Подтверждённых связей для этого товара нет."
                } else {
                    "Связи подтверждены атрибутами фида и источниками производителей."
                },
            );
        }
        None => {
            out.push_str("null,\"related\":[],\"related_note\":");
            push_json_string(&mut out, "Товар не найден в каталоге.");
        }
    }
    out.push('}');
    if found.is_some() {
        mark_product_view(app, session);
    }
    out
}

// ------------------------------------------------------------------- HTTP (std)

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut position = 0;
    while position < bytes.len() {
        match bytes[position] {
            b'%' if position + 2 < bytes.len() => {
                match (
                    hex_digit(bytes[position + 1]),
                    hex_digit(bytes[position + 2]),
                ) {
                    (Some(high), Some(low)) => {
                        out.push((high << 4) | low);
                        position += 3;
                    }
                    _ => {
                        out.push(bytes[position]);
                        position += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                position += 1;
            }
            byte => {
                out.push(byte);
                position += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_value(query: &str, wanted: &str) -> String {
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if url_decode(key) == wanted {
            return url_decode(value);
        }
    }
    String::new()
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

/// Читает запрос целиком: заголовки и тело (для POST /agent).
fn read_request(stream: &mut TcpStream) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                    break position + 4;
                }
                if buffer.len() > 64 * 1024 {
                    return None;
                }
            }
            Err(_) => return None,
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]);
    let content_length: usize = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse().ok()
            } else {
                None
            }
        })
        .unwrap_or(0)
        .min(64 * 1024);
    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => body.extend_from_slice(&chunk[..read]),
            Err(_) => break,
        }
    }
    body.truncate(content_length);
    Some((buffer[..header_end].to_vec(), body))
}

/// POST /agent: сервер исполняет инструменты, модель только выбирает шаг.
fn agent_response(app: &App, body_bytes: &[u8], head: &str, started: Instant) -> String {
    let body = String::from_utf8_lossy(body_bytes);
    let parsed = agent::parse_json(&body).ok();
    let query = parsed
        .as_ref()
        .and_then(|root| root.get("query"))
        .and_then(agent::Json::text)
        .unwrap_or_default();
    let from_body = parsed
        .as_ref()
        .and_then(|root| root.get("session_id"))
        .and_then(agent::Json::text)
        .unwrap_or_default();
    let session = if from_body.is_empty() {
        session_id(head, "", app)
    } else {
        clean_id(&from_body)
    };
    let config = AgentConfig::from_env();
    let runtime = AgentRuntime::new(&app.engine, &app.by_id, &app.relations);
    let result = runtime.run(&query, &session, &CurlTransport, &config);
    let tokens = query_tokens(&query);
    let rendered = result.to_json(|id| {
        let index = app.by_id.get(&id)?;
        let document = app.engine.documents().get(*index)?;
        Some(card_json(document, id, &tokens))
    });
    if !query.trim().is_empty() {
        record_search(
            app,
            &session,
            &query,
            false,
            result.products.clone(),
            result.products.len(),
            started.elapsed().as_millis().min(u32::MAX as u128) as u32,
        );
    }
    rendered
}

fn agent_status_json() -> String {
    let config = AgentConfig::from_env();
    let mut out = String::from("{");
    out.push_str(&json_bool_field("available", CurlTransport::availability()));
    out.push(',');
    out.push_str("\"model\":");
    push_json_string(&mut out, &config.model);
    out.push_str(",\"max_calls\":");
    out.push_str(&config.max_calls.to_string());
    out.push('}');
    out
}

fn handle(mut stream: TcpStream, app: Arc<App>) {
    let Some((head_bytes, body_bytes)) = read_request(&mut stream) else {
        return;
    };
    let head = String::from_utf8_lossy(&head_bytes);
    let request_line = head.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    if method != "GET" && !(method == "POST" && path == "/agent") {
        respond(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain; charset=utf-8",
            b"method not allowed",
        );
        return;
    }

    match path {
        "/" => respond(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            include_str!("../web/index.html").as_bytes(),
        ),
        "/app.js" => respond(
            &mut stream,
            "200 OK",
            "text/javascript; charset=utf-8",
            include_str!("../web/app.js").as_bytes(),
        ),
        "/style.css" => respond(
            &mut stream,
            "200 OK",
            "text/css; charset=utf-8",
            include_str!("../web/style.css").as_bytes(),
        ),
        "/health" => {
            let body = format!(
                "{{\"ok\":true,\"documents\":{}}}",
                app.engine.documents().len()
            );
            respond(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/search" => {
            let started = Instant::now();
            let raw_query = query_value(query, "q");
            let partial = matches!(query_value(query, "partial").as_str(), "1" | "true" | "yes");
            let session = session_id(&head, query, &app);
            let filters = parse_filters(query);
            let (body, count, shown) = search_response(&app, &raw_query, &filters, partial);
            // An empty initial page load is not a search: it only populates facets.
            if !raw_query.trim().is_empty() {
                record_search(
                    &app,
                    &session,
                    &raw_query,
                    partial,
                    shown,
                    count,
                    started.elapsed().as_millis().min(u32::MAX as u128) as u32,
                );
            }
            respond(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/suggest" => {
            let query = query_value(query, "q");
            let body = suggest_json(&app, &query);
            respond(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/product" => {
            let session = session_id(&head, query, &app);
            let id = query_value(query, "id").parse::<u64>().unwrap_or(0);
            let body = product_json(&app, id, &session);
            respond(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/agent" => {
            let started = Instant::now();
            let body = agent_response(&app, &body_bytes, &head, started);
            respond(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/agent/status" => {
            let body = agent_status_json();
            respond(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/api/analytics" => {
            let body = analytics_json(&app);
            respond(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
        "/analytics" => respond(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            analytics_html(&app).as_bytes(),
        ),
        _ => respond(
            &mut stream,
            "404 Not Found",
            "text/plain; charset=utf-8",
            b"not found",
        ),
    }
}

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(2);
}

fn main() {
    let mut args = std::env::args().skip(1);
    let snapshot_dir = PathBuf::from(args.next().unwrap_or_else(|| fail(USAGE)));
    let catalog_path = args
        .next()
        .or_else(|| std::env::var("EAR_CATALOG").ok())
        .unwrap_or_else(|| {
            snapshot_dir
                .join("catalog.jsonl")
                .to_string_lossy()
                .into_owned()
        });

    let documents =
        load_documents(&catalog_path).unwrap_or_else(|error| fail(&format!("catalog: {error}")));
    if documents.is_empty() {
        fail("каталог пуст: сервер отказывается строить пустой индекс");
    }

    fs::create_dir_all(&snapshot_dir)
        .unwrap_or_else(|error| fail(&format!("snapshot dir: {error}")));
    let index_path = snapshot_dir.join("index.earidx");
    let engine = SearchEngine::open_or_build(&index_path, documents)
        .unwrap_or_else(|error| fail(&format!("index: {error}")));
    let by_id = engine
        .documents()
        .iter()
        .enumerate()
        .map(|(index, document)| (document.id, index))
        .collect();
    let mut brands = BTreeSet::new();
    let mut types = BTreeSet::new();
    for document in engine.documents() {
        for value in [
            attribute_text(document, "vendor"),
            attribute_text(document, "brand"),
        ] {
            if !value.is_empty() {
                brands.insert(value);
            }
        }
        let product_type = attribute_text(document, "product_type");
        if !product_type.is_empty() {
            types.insert(product_type);
        }
    }
    let facets = Facets {
        brands: brands.into_iter().collect(),
        types: types.into_iter().collect(),
    };
    let relations: Vec<Relation> = engine
        .knowledge()
        .relation_index()
        .iter()
        .cloned()
        .collect();
    let app = Arc::new(App {
        engine,
        by_id,
        events: Mutex::new(Vec::new()),
        last_query: Mutex::new(HashMap::new()),
        event_counter: AtomicU64::new(0),
        facets,
        relations,
    });

    let port: u16 = std::env::var("EAR_UI_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8080);
    let host = std::env::var("EAR_UI_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let listener = TcpListener::bind((host.as_str(), port))
        .unwrap_or_else(|error| fail(&format!("bind {host}:{port}: {error}")));
    println!(
        "EAR Search UI: http://127.0.0.1:{port}/ ({} документов из {catalog_path})",
        app.engine.documents().len()
    );

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let app = Arc::clone(&app);
                thread::spawn(move || handle(stream, app));
            }
            Err(error) => eprintln!("accept: {error}"),
        }
    }
}
