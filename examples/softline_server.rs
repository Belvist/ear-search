//! Минимальный std-only HTTP-сервер поиска по реальному каталогу Softline.
//!
//! Запуск:
//!   cargo run --release --example softline_server -- <snapshot_dir> [feed_path]
//!
//! Окружение:
//!   EAR_UI_PORT — порт (по умолчанию 8080), слушается только 127.0.0.1;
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

use ear_search::api::SearchEngine;
use ear_search::document::{AttributeValue, Document};
use ear_search::language::Context;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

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

struct App {
    engine: SearchEngine,
    by_id: HashMap<u64, usize>,
}

fn search_json(app: &App, query: &str) -> String {
    let hits = app
        .engine
        .search_diverse_ranked(query, Context::default(), 20, 1);
    let documents = app.engine.documents();

    let mut items = Vec::with_capacity(hits.len());
    for hit in hits {
        let Some(&index) = app.by_id.get(&hit.doc_id) else {
            continue;
        };
        let Some(document) = documents.get(index) else {
            continue;
        };
        let mut fields = vec![format!("\"doc_id\":{}", hit.doc_id)];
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
        let availability = attribute_text(document, "availability");
        let availability = if availability.is_empty() {
            match attribute_text(document, "available").as_str() {
                "true" => "В наличии".to_string(),
                "false" => "Нет в наличии".to_string(),
                _ => String::new(),
            }
        } else {
            availability
        };
        if !availability.is_empty() {
            fields.push(json_field("availability", &availability));
        }
        items.push(format!("{{{}}}", fields.join(",")));
    }

    let mut out = String::from("{\"query\":");
    push_json_string(&mut out, query);
    out.push_str(",\"hits\":[");
    out.push_str(&items.join(","));
    out.push_str("]}");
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

fn read_request(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    return Some(buffer);
                }
                if buffer.len() > 64 * 1024 {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

fn handle(mut stream: TcpStream, app: Arc<App>) {
    let Some(buffer) = read_request(&mut stream) else {
        return;
    };
    let header_end = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or(buffer.len());
    let head = String::from_utf8_lossy(&buffer[..header_end]);
    let request_line = head.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");

    if method != "GET" {
        respond(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain; charset=utf-8",
            b"method not allowed",
        );
        return;
    }

    let (path, query) = target.split_once('?').unwrap_or((target, ""));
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
            let query = query_value(query, "q");
            let body = search_json(&app, &query);
            respond(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                body.as_bytes(),
            );
        }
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
    let app = Arc::new(App { engine, by_id });

    let port: u16 = std::env::var("EAR_UI_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(8080);
    let listener = TcpListener::bind(("127.0.0.1", port))
        .unwrap_or_else(|error| fail(&format!("bind 127.0.0.1:{port}: {error}")));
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
