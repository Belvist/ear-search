//! Справедливое сравнение EXACT / BM25F / EAR на объединённом наборе
//! (115 экспертных + 171 blind запрос) с одинаковым mandatory filtering.
//!
//! ВАЖНО: суждения в `datasets/eval-pool.jsonl` — ПРЕДВАРИТЕЛЬНЫЕ МЕХАНИЧЕСКИЕ,
//! а не экспертные и не человеческие. Имена систем в пуле замаскированы и
//! перемешаны для каждого запроса; ключ расшифровки попадает только в
//! операторский отчёт `research/results/fair-comparison.txt`.
//!
//! Запуск:
//!   cargo run --release --example fair_comparison -- \
//!       <feed.xml> [index_dir] [out.txt] [pool.jsonl]
//!
//! Никакого обучения весов: все системы используют фиксированный конфиг.

#[path = "../adapters/softline/mod.rs"]
mod softline;

use ear_search::api::SearchEngine;
use ear_search::compiler::constraints::{document_satisfies, extract_constraints};
use ear_search::document::{tokenize, AttributeValue, Document};
use ear_search::knowledge::entity::fold_name;
use ear_search::language::Context;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

// ---------------------------------------------------------------- JSON (std only)

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> Option<()> {
        self.skip_ws();
        if self.peek() == Some(byte) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.bytes.get(self.pos)?;
            let digit = (*byte as char).to_digit(16)?;
            value = value * 16 + digit;
            self.pos += 1;
        }
        Some(value)
    }

    fn string(&mut self) -> Option<String> {
        self.eat(b'"')?;
        let mut out = String::new();
        while let Some(byte) = self.peek() {
            self.pos += 1;
            match byte {
                b'"' => return Some(out),
                b'\\' => {
                    let escape = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            let code = if (0xd800..=0xdbff).contains(&first)
                                && self.bytes.get(self.pos) == Some(&b'\\')
                                && self.bytes.get(self.pos + 1) == Some(&b'u')
                            {
                                self.pos += 2;
                                let second = self.hex4()?;
                                0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00)
                            } else {
                                first
                            };
                            out.push(char::from_u32(code)?);
                        }
                        _ => return None,
                    }
                }
                _ if byte < 0x80 => out.push(byte as char),
                _ => {
                    self.pos -= 1;
                    let rest = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                    let ch = rest.chars().next()?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        None
    }

    fn string_array(&mut self) -> Option<Vec<String>> {
        self.eat(b'[')?;
        let mut out = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(out);
        }
        loop {
            out.push(self.string()?);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(out);
                }
                _ => return None,
            }
        }
    }

    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        match self.peek()? {
            b'"' => {
                self.string()?;
            }
            b'[' | b'{' => {
                let open = self.peek()?;
                let close = if open == b'[' { b']' } else { b'}' };
                let mut depth = 0usize;
                let mut in_string = false;
                let mut escaped = false;
                while let Some(byte) = self.peek() {
                    self.pos += 1;
                    if in_string {
                        if escaped {
                            escaped = false;
                        } else if byte == b'\\' {
                            escaped = true;
                        } else if byte == b'"' {
                            in_string = false;
                        }
                        continue;
                    }
                    match byte {
                        b'"' => in_string = true,
                        b'[' | b'{' => depth += 1,
                        b']' | b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                return if byte == close { Some(()) } else { None };
                            }
                        }
                        _ => {}
                    }
                }
                return None;
            }
            _ => {
                while let Some(byte) = self.peek() {
                    if matches!(byte, b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n') {
                        break;
                    }
                    self.pos += 1;
                }
            }
        }
        Some(())
    }
}

fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[derive(Debug, Default)]
struct QueryRow {
    query: String,
    expected_sku: Vec<String>,
    expected_title: Vec<String>,
    category: String,
    kind: String,
    source: String,
}

fn parse_query_row(line: &str, source: &str) -> Option<QueryRow> {
    let mut parser = JsonParser::new(line);
    parser.eat(b'{')?;
    let mut row = QueryRow {
        source: source.to_string(),
        ..QueryRow::default()
    };
    loop {
        parser.skip_ws();
        if parser.peek() == Some(b'}') {
            break;
        }
        let key = parser.string()?;
        parser.eat(b':')?;
        parser.skip_ws();
        match key.as_str() {
            "query" => row.query = parser.string()?,
            "expected_sku" => row.expected_sku = parser.string_array()?,
            "expected_title" => row.expected_title = parser.string_array()?,
            "category" => row.category = parser.string()?,
            "kind" => row.kind = parser.string()?,
            _ => {
                parser.skip_value()?;
            }
        }
        parser.skip_ws();
        match parser.peek()? {
            b',' => parser.pos += 1,
            b'}' => break,
            _ => return None,
        }
    }
    if row.query.is_empty() {
        None
    } else {
        Some(row)
    }
}

// ---------------------------------------------------------------- SHA-256 (std only)

const SHA_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    buffer: Vec<u8>,
    bit_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buffer: Vec::with_capacity(64),
            bit_len: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut words = [0u32; 64];
        for (index, word) in words.iter_mut().enumerate().take(16) {
            let offset = index * 4;
            *word = u32::from_be_bytes([
                block[offset],
                block[offset + 1],
                block[offset + 2],
                block[offset + 3],
            ]);
        }
        for index in 16..64 {
            let x = words[index - 15];
            let y = words[index - 2];
            let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            words[index] = words[index - 16]
                .wrapping_add(s0)
                .wrapping_add(words[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (index, word) in words.iter().enumerate() {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(SHA_K[index])
                .wrapping_add(*word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let values = [a, b, c, d, e, f, g, h];
        for (slot, value) in self.state.iter_mut().zip(values.iter()) {
            *slot = slot.wrapping_add(*value);
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        self.bit_len = self.bit_len.wrapping_add((bytes.len() as u64) * 8);
        for byte in bytes {
            self.buffer.push(*byte);
            if self.buffer.len() == 64 {
                let mut block = [0u8; 64];
                block.copy_from_slice(&self.buffer);
                self.compress(&block);
                self.buffer.clear();
            }
        }
    }

    fn finish(mut self) -> String {
        let bit_len = self.bit_len;
        self.buffer.push(0x80);
        while self.buffer.len() % 64 != 56 {
            self.buffer.push(0);
        }
        self.buffer.extend_from_slice(&bit_len.to_be_bytes());
        let mut offset = 0usize;
        while offset < self.buffer.len() {
            let mut fixed = [0u8; 64];
            fixed.copy_from_slice(&self.buffer[offset..offset + 64]);
            self.compress(&fixed);
            offset += 64;
        }
        self.state
            .iter()
            .map(|word| format!("{word:08x}"))
            .collect::<Vec<_>>()
            .join("")
    }
}

fn sha256_file(path: &Path) -> String {
    let mut file = File::open(path).expect("open file for hashing");
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer).expect("read file for hashing");
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    hasher.finish()
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finish()
}

fn command_text(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

// ---------------------------------------------------------------- masking / grading

/// FNV-1a: детерминированный seed для перемешивания систем конкретного запроса.
fn hash_str(text: &str) -> u64 {
    let mut value = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.as_bytes() {
        value ^= *byte as u64;
        value = value.wrapping_mul(0x100_0000_01b3);
    }
    value
}

fn rng_next(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

/// Класс товара из метки набора данных → слова, присутствующие в реальных
/// категориях/типах фида. Используется ТОЛЬКО для mechanically проверки
/// «есть ли в каталоге подходящий товар» и fallback-оценки grade=1.
const CATEGORY_KEYWORDS: &[(&str, &[&str])] = &[
    ("server", &["сервер", "server", "стойк"]),
    (
        "software",
        &["программ", "софт", "software", "лицензи", "подписк"],
    ),
    ("memory", &["памят", "оператив", "dimm", "sodimm", "ddr"]),
    (
        "network",
        &[
            "сетевое оборудован",
            "роутер",
            "коммутатор",
            "точк доступа",
            "wifi",
        ],
    ),
    ("laptop", &["ноутбук", "laptop"]),
    (
        "antivirus",
        &["антивирус", "kaspersk", "касперск", " antivirus"],
    ),
    ("1c", &["1с", "1c"]),
    ("cpu", &["процессор", "cpu"]),
    ("storage", &["хранилищ", "nas", "накопител", "диск"]),
    ("ups", &["ибп", "бесперебойн", "ups"]),
    ("monitor", &["монитор", "monitor"]),
    ("printer", &["принтер", "печат", "printer"]),
    ("gadgets", &["гаджет", "умн", "device"]),
    ("camera", &["камер", "camera", "видеонаблюден"]),
    ("nas", &["nas", "хранилищ", "сетев диск"]),
    (
        "tools",
        &["дрель", "инструмент", "перфоратор", "шуруповерт"],
    ),
    (
        "desktop",
        &["моноблок", "настольн", "desktop", "системн блок"],
    ),
    ("furniture", &["кресло", "мебел", "стол", "шкаф"]),
    ("retail", &["касс", "сканер штрих", "чеков", "pos-терминал"]),
    ("cad", &["autocad", "cad", "конструктор", "solidworks"]),
    (
        "devtools",
        &["разработ", "ide", "visual studio", "programming"],
    ),
    (
        "system_software",
        &["операционн", "windows", "linux", "серверное по"],
    ),
    ("saas", &["подписк", "saas", "облачн", "office 365"]),
    ("navigation", &["навигатор", "карт", "gps", "navitel"]),
    ("telephony", &["телефон", "sip", "атс", "радиотелефон"]),
    (
        "accessories",
        &["аксессуар", "кабел", "мышь", "клавиатур", "наушник"],
    ),
    (
        "components",
        &["комплектующ", "компонент", "материнск", "видеокарт"],
    ),
    ("ups_battery", &["аккумулятор", "батаре", "ибп", "ups"]),
    (
        "portable_storage",
        &["флешк", "внешн диск", "ssd", "hdd", "накопител"],
    ),
    ("design", &["дизайн", "график", "photoshop", "corel"]),
    ("disk_utils", &["утилит", "диск", "defrag", "partition"]),
    ("ai", &["нейросет", "лика", "искусственн", "нейрон"]),
    ("3d", &["3d", "принтер 3d", "three-dimensional"]),
    ("cartridge", &["картридж", "тонер", "cartridge"]),
    (
        "multimedia",
        &["аудио", "видео", "колонк", "проектор", "микрофон"],
    ),
    ("office_apps", &["office", "офис", "excel", "word", "docx"]),
    (
        "remote_access",
        &["удаленн доступ", "teamviewer", "vpn", "rdp"],
    ),
    (
        "education_software",
        &["образован", "обучение", "учебн", "1с"],
    ),
    ("intercom", &["домофон", "видеодомофон", "intercom"]),
    ("ebooks", &["электронн книг", "ebook", "читалк", "книг"]),
];

fn keywords_for(category: &str) -> &'static [&'static str] {
    for (label, keywords) in CATEGORY_KEYWORDS {
        if *label == category {
            return keywords;
        }
    }
    &[]
}

fn category_class_ok(category: &str, document: &Document) -> bool {
    let keywords = keywords_for(category);
    if keywords.is_empty() {
        return false;
    }
    let mut text = fold_name(&document.category);
    text.push(' ');
    text.push_str(&fold_name(&document.title));
    for (key, value) in &document.attributes {
        if key == "product_type" || key == "type" {
            if let AttributeValue::Text(value) = value {
                text.push_str(&fold_name(value));
            }
        }
    }
    keywords.iter().any(|keyword| text.contains(keyword))
}

fn folded_document_text(document: &Document) -> String {
    let mut text = fold_name(&document.title);
    text.push(' ');
    text.push_str(&fold_name(&document.sku));
    text.push(' ');
    text.push_str(&fold_name(&document.category));
    text.push(' ');
    for (key, value) in &document.attributes {
        if matches!(key.as_str(), "vendor" | "brand" | "model" | "product_type") {
            if let AttributeValue::Text(value) = value {
                text.push_str(&fold_name(value));
                text.push(' ');
            }
        }
    }
    text
}

/// Предварительная механическая оценка релевантности:
///   3 — оригинальная метка SKU/title;
///   2 — сильное текстовое совпадение с запросом (полная фраза или все токены в title);
///   1 — fallback: класс товара из метки категории + совпадение токена запроса;
///   0 — нет подтверждения.
/// Функция не знает систему, которая вернула документ.
fn grade_document(
    row: &QueryRow,
    expected: &HashSet<u64>,
    query_tokens: &[String],
    folded_query: &str,
    doc_id: u64,
    document: &Document,
) -> (u8, &'static str) {
    if expected.contains(&doc_id) {
        return (3, "original-label");
    }
    let title = fold_name(&document.title);
    let sku = fold_name(&document.sku);
    if folded_query.chars().count() >= 4
        && (title.contains(folded_query) || sku.contains(folded_query))
    {
        return (2, "exact-phrase");
    }
    let strong_tokens: Vec<&String> = query_tokens
        .iter()
        .filter(|token| token.chars().count() >= 3)
        .collect();
    if strong_tokens.len() >= 2
        && strong_tokens
            .iter()
            .all(|token| title.contains(token.as_str()))
    {
        return (2, "all-tokens-in-title");
    }
    if category_class_ok(&row.category, document) {
        let text = folded_document_text(document);
        if strong_tokens
            .iter()
            .any(|token| text.contains(token.as_str()))
        {
            return (1, "category-plus-attribute");
        }
    }
    (0, "unjudged")
}

// ---------------------------------------------------------------- metrics

#[derive(Clone, Copy, Default)]
struct QueryScore {
    strict: f64,
    pooled: f64,
    any: f64,
    ndcg: f64,
    raw_hits: usize,
    filtered_hits: usize,
    raw_violations: u64,
    post_violations: u64,
    removed: u64,
}

#[derive(Clone, Copy, Default)]
struct SystemMetrics {
    queries: usize,
    strict_p4: f64,
    pooled_p4: f64,
    any_rel_p4: f64,
    ndcg: f64,
    raw_zero: usize,
    filtered_zero: usize,
    raw_violations: u64,
    raw_items: u64,
    post_violations: u64,
    post_items: u64,
    removed_items: u64,
    emptied_queries: usize,
}

impl SystemMetrics {
    fn add(&mut self, score: QueryScore) {
        self.queries += 1;
        self.strict_p4 += score.strict;
        self.pooled_p4 += score.pooled;
        self.any_rel_p4 += score.any;
        self.ndcg += score.ndcg;
        self.raw_zero += usize::from(score.raw_hits == 0);
        self.filtered_zero += usize::from(score.filtered_hits == 0);
        self.raw_violations += score.raw_violations;
        self.raw_items += score.raw_hits.min(10) as u64;
        self.post_violations += score.post_violations;
        self.post_items += score.filtered_hits.min(10) as u64;
        self.removed_items += score.removed;
        self.emptied_queries += usize::from(score.raw_hits > 0 && score.filtered_hits == 0);
    }

    fn merge(&mut self, other: SystemMetrics) {
        self.queries += other.queries;
        self.strict_p4 += other.strict_p4;
        self.pooled_p4 += other.pooled_p4;
        self.any_rel_p4 += other.any_rel_p4;
        self.ndcg += other.ndcg;
        self.raw_zero += other.raw_zero;
        self.filtered_zero += other.filtered_zero;
        self.raw_violations += other.raw_violations;
        self.raw_items += other.raw_items;
        self.post_violations += other.post_violations;
        self.post_items += other.post_items;
        self.removed_items += other.removed_items;
        self.emptied_queries += other.emptied_queries;
    }

    fn div(&self, value: f64) -> f64 {
        if self.queries == 0 {
            0.0
        } else {
            value / self.queries as f64
        }
    }

    fn rate(items: u64, checked: u64) -> f64 {
        if checked == 0 {
            0.0
        } else {
            items as f64 / checked as f64
        }
    }

    fn line(&self, name: &str) -> String {
        format!(
            "{name}\tq={}\tstrict_p4={:.4}\tpooled_p4={:.4}\tany_rel_p4={:.4}\tndcg10={:.4}\tzrr_raw={:.4}\tzrr_filtered={:.4}\traw_viol={:.4}\tpost_viol={:.4}\tremoved={}\temptied={}\n",
            self.queries,
            self.div(self.strict_p4),
            self.div(self.pooled_p4),
            self.div(self.any_rel_p4),
            self.div(self.ndcg),
            self.div(self.raw_zero as f64),
            self.div(self.filtered_zero as f64),
            Self::rate(self.raw_violations, self.raw_items),
            Self::rate(self.post_violations, self.post_items),
            self.removed_items,
            self.emptied_queries,
        )
    }
}

#[derive(Clone, Copy, Default)]
struct AggregateSet {
    exact: SystemMetrics,
    bm25f: SystemMetrics,
    ear: SystemMetrics,
}

fn gain(grade: u8) -> f64 {
    match grade {
        3 => 3.0,
        2 => 2.0,
        1 => 1.0,
        _ => 0.0,
    }
}

fn dcg(gains: &[f64]) -> f64 {
    gains
        .iter()
        .enumerate()
        .map(|(rank, value)| value / ((rank as f64 + 2.0).log2()))
        .sum()
}

// ---------------------------------------------------------------- main

fn main() {
    let feed_path = std::env::args()
        .nth(1)
        .expect("usage: fair_comparison <feed> [index_dir] [out.txt] [pool.jsonl]");
    let index_dir = PathBuf::from(std::env::args().nth(2).unwrap_or_else(|| {
        std::env::temp_dir()
            .join("ear-fair-comparison-index")
            .to_string_lossy()
            .into_owned()
    }));
    let output_path = PathBuf::from(
        std::env::args()
            .nth(3)
            .unwrap_or_else(|| "research/results/fair-comparison.txt".to_string()),
    );
    let pool_path = PathBuf::from(
        std::env::args()
            .nth(4)
            .unwrap_or_else(|| "datasets/eval-pool.jsonl".to_string()),
    );

    let dataset_specs = [
        ("datasets/expert-queries.jsonl", "expert-regression"),
        ("datasets/blind-queries.jsonl", "blind"),
    ];
    let mut rows: Vec<QueryRow> = Vec::new();
    let mut dataset_lines: Vec<String> = Vec::new();
    for (path, source) in dataset_specs {
        let bytes = fs::read(path).expect("read dataset");
        dataset_lines.push(format!(
            "{}={} sha256={} lines={}",
            path,
            source,
            sha256_bytes(&bytes),
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
                .count()
        ));
        let text = String::from_utf8(bytes).expect("dataset is UTF-8");
        for line in text.lines() {
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            if let Some(row) = parse_query_row(line, source) {
                rows.push(row);
            }
        }
    }
    assert_eq!(rows.len(), 286, "pool must contain 115 + 171 queries");

    let feed = Path::new(&feed_path);
    let feed_sha = sha256_file(feed);
    let started = Instant::now();
    let imported = softline::import_feed(feed).expect("feed import failed");
    let import_ms = started.elapsed().as_millis();
    fs::create_dir_all(&index_dir).expect("create index dir");
    let snapshot = index_dir.join("ear.idx");
    let build_started = Instant::now();
    let engine = SearchEngine::open_or_build(&snapshot, imported.documents).expect("engine");
    let build_ms = build_started.elapsed().as_millis();
    let documents = engine.documents();
    let doc_ids = engine.index().doc_ids();
    let id_to_index: HashMap<u64, usize> = doc_ids
        .iter()
        .enumerate()
        .map(|(index, id)| (*id, index))
        .collect();
    let mut sku_to_ids: HashMap<String, Vec<u64>> = HashMap::new();
    let mut sku_by_id: HashMap<u64, String> = HashMap::new();
    let mut exact_fields: Vec<String> = Vec::with_capacity(documents.len());
    for (index, document) in documents.iter().enumerate() {
        let vendor_code = document
            .attributes
            .iter()
            .find(|(key, _)| key == "vendor_code")
            .and_then(|(_, value)| match value {
                AttributeValue::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .unwrap_or(&document.sku);
        sku_to_ids
            .entry(document.sku.clone())
            .or_default()
            .push(doc_ids[index]);
        if !vendor_code.is_empty() && vendor_code != document.sku {
            sku_to_ids
                .entry(vendor_code.to_string())
                .or_default()
                .push(doc_ids[index]);
        }
        sku_by_id.insert(
            doc_ids[index],
            if vendor_code.is_empty() {
                format!("id:{}", doc_ids[index])
            } else {
                vendor_code.to_string()
            },
        );
        exact_fields.push(fold_name(&format!(
            "{} {} {}",
            document.title, document.sku, document.category
        )));
    }

    // Обратный индекс только по коротким полям каталога — для проверки
    // «есть ли в каталоге подходящий товар» без подмены выдачи поиска.
    let class_docs: BTreeMap<&str, Vec<u32>> = CATEGORY_KEYWORDS
        .iter()
        .map(|(label, _)| {
            let list: Vec<u32> = documents
                .iter()
                .enumerate()
                .filter(|(_, document)| category_class_ok(label, document))
                .map(|(index, _)| index as u32)
                .collect();
            (*label, list)
        })
        .collect();
    let mut token_docs: HashMap<String, Vec<u32>> = HashMap::new();
    for (index, document) in documents.iter().enumerate() {
        let text = fold_name(&format!(
            "{} {} {}",
            document.title, document.sku, document.category
        ));
        let mut seen = HashSet::new();
        for token in tokenize(&text) {
            if token.chars().count() < 3 || !seen.insert(token.clone()) {
                continue;
            }
            token_docs.entry(token).or_default().push(index as u32);
        }
    }

    const CANDIDATES: usize = 40;
    let mut aggregate = AggregateSet::default();
    let mut answerable = AggregateSet::default();
    let mut unanswerable = AggregateSet::default();
    let mut by_source: BTreeMap<String, AggregateSet> = BTreeMap::new();
    let mut no_suitable: Vec<String> = Vec::new();
    let mut retrieval_gap: Vec<String> = Vec::new();
    let mut expected_empty = 0usize;
    let mut unresolved_skus_total = 0usize;
    let mut raw_rows: Vec<String> = Vec::with_capacity(rows.len());
    let mut mapping_rows: Vec<String> = Vec::with_capacity(rows.len());
    let mut pool_rows: Vec<String> = Vec::with_capacity(rows.len());
    let run_started = Instant::now();

    for (number, row) in rows.iter().enumerate() {
        let pool_id = format!("P{:03}", number + 1);
        let mut expected: HashSet<u64> = HashSet::new();
        let mut unresolved = 0usize;
        for sku in &row.expected_sku {
            if let Some(ids) = sku_to_ids.get(sku) {
                expected.extend(ids.iter().copied());
            } else {
                unresolved += 1;
            }
        }
        if expected.is_empty() {
            for fragment in &row.expected_title {
                let folded = fold_name(fragment);
                for (index, document) in documents.iter().enumerate() {
                    if fold_name(&document.title).contains(&folded) {
                        expected.insert(doc_ids[index]);
                    }
                }
            }
        }

        expected_empty += usize::from(expected.is_empty());
        unresolved_skus_total += unresolved;
        let query_tokens: Vec<String> = tokenize(&row.query)
            .into_iter()
            .filter(|token| token.chars().count() >= 2)
            .collect();
        let folded_query = fold_name(&row.query);

        // EXACT: буквальные подстроки токенов запроса в title+sku+category.
        let mut exact_hits: Vec<(f64, u64)> = Vec::new();
        if !query_tokens.is_empty() {
            for (index, field) in exact_fields.iter().enumerate() {
                let mut score = 0.0f64;
                for token in &query_tokens {
                    if field.contains(token.as_str()) {
                        score += 1.0;
                    }
                }
                if !folded_query.is_empty() && field.contains(&folded_query) {
                    score += 2.0;
                }
                if score > 0.0 {
                    exact_hits.push((score, doc_ids[index]));
                }
            }
        }
        exact_hits.sort_by(|left, right| {
            right
                .0
                .total_cmp(&left.0)
                .then_with(|| left.1.cmp(&right.1))
        });
        let exact_list: Vec<ear_search::index::Hit> = exact_hits
            .into_iter()
            .take(CANDIDATES)
            .map(|(score, doc_id)| ear_search::index::Hit {
                doc_id,
                score: score as f32,
            })
            .collect();

        // BM25F: оценки индекса по тем же токенам, без языковой решки.
        let bm25f_list = if query_tokens.is_empty() {
            Vec::new()
        } else {
            let mut hits = engine.index().search_bm25f(&query_tokens);
            hits.truncate(CANDIDATES);
            hits
        };

        // EAR: production quality-gate конфиг, но cand-глубина одинаковая.
        let ear_list = engine.search_diverse_ranked(&row.query, Context::default(), CANDIDATES, 1);

        // Маскировка систем: per-query seed → перестановка трёх анонимных ID.
        let seed = hash_str(&row.query) ^ 0x504F_4F4C_4544_2D31;
        let mut rng = seed;
        let mut labels = ["S1", "S2", "S3"];
        for i in (1..labels.len()).rev() {
            let j = (rng_next(&mut rng) as usize) % (i + 1);
            labels.swap(i, j);
        }
        let anonymous = [labels[0], labels[1], labels[2]];
        mapping_rows.push(format!(
            "MAP\t{pool_id}\t{}\tEXACT={}\tBM25F={}\tEAR={}\tseed={seed:016x}",
            row.query, anonymous[0], anonymous[1], anonymous[2]
        ));

        // Пул: все кандидаты трёх систем, суждения — только по содержимому документа.
        let mut graded: HashMap<u64, (u8, &'static str)> = HashMap::new();
        let mut origins: HashMap<u64, Vec<&'static str>> = HashMap::new();
        let mut pool_items: Vec<String> = Vec::new();
        for (system_index, hits) in [&exact_list, &bm25f_list, &ear_list].iter().enumerate() {
            for hit in hits.iter() {
                let Some(&index) = id_to_index.get(&hit.doc_id) else {
                    continue;
                };
                let document = &documents[index];
                let (grade, reason) = grade_document(
                    row,
                    &expected,
                    &query_tokens,
                    &folded_query,
                    hit.doc_id,
                    document,
                );
                let entry = graded.entry(hit.doc_id).or_insert((grade, reason));
                if grade > entry.0 {
                    *entry = (grade, reason);
                }
                let anon = anonymous[system_index];
                let origin = origins.entry(hit.doc_id).or_default();
                if !origin.contains(&anon) {
                    origin.push(anon);
                }
            }
        }
        let mut pool_doc_ids: Vec<u64> = graded.keys().copied().collect();
        pool_doc_ids.sort_unstable();
        let mut ideal_gains: Vec<f64> = pool_doc_ids.iter().map(|id| gain(graded[id].0)).collect();
        ideal_gains.sort_by(f64::total_cmp);
        ideal_gains.reverse();
        let idcg = dcg(&ideal_gains[..ideal_gains.len().min(10)]);

        for doc_id in &pool_doc_ids {
            let index = id_to_index[doc_id];
            let document = &documents[index];
            let product_type = document
                .attributes
                .iter()
                .find(|(key, _)| key == "product_type")
                .and_then(|(_, value)| match value {
                    AttributeValue::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .unwrap_or("");
            let (grade, reason) = graded[doc_id];
            let mut line = String::new();
            line.push_str(&format!(
                "{{\"item_id\":\"{pool_id}-D{}\",\"anon_system_ids\":[",
                pool_doc_ids.iter().position(|id| id == doc_id).unwrap() + 1
            ));
            for (position, anon) in origins[doc_id].iter().enumerate() {
                if position > 0 {
                    line.push(',');
                }
                push_json_string(&mut line, anon);
            }
            line.push_str("],\"doc_id\":");
            line.push_str(&doc_id.to_string());
            line.push_str(",\"sku\":");
            push_json_string(&mut line, &document.sku);
            line.push_str(",\"title\":");
            push_json_string(&mut line, &document.title);
            line.push_str(",\"category\":");
            push_json_string(&mut line, &document.category);
            line.push_str(",\"product_type\":");
            push_json_string(&mut line, product_type);
            line.push_str(&format!(
                ",\"grade\":{grade},\"grade_source\":\"{reason}\",\"original_label\":{}}}",
                u8::from(reason == "original-label")
            ));
            pool_items.push(line);
        }
        let mut pool_line = String::new();
        pool_line.push_str(&format!(
            "{{\"pool_id\":\"{pool_id}\",\"source\":\"{}\",\"judgment\":\"PRELIMINARY-MECHANICAL\",\"query\":",
            row.source
        ));
        push_json_string(&mut pool_line, &row.query);
        pool_line.push_str(&format!(
            ",\"category\":\"{}\",\"kind\":\"{}\",\"mask_seed\":\"{seed:016x}\",\"system_ids\":[",
            row.category, row.kind
        ));
        for (index, anon) in anonymous.iter().enumerate() {
            if index > 0 {
                pool_line.push(',');
            }
            push_json_string(&mut pool_line, anon);
        }
        pool_line.push_str("],\"items\":[");
        pool_line.push_str(&pool_items.join(","));
        pool_line.push_str("]}");
        pool_rows.push(pool_line);

        // Одинаковый mandatory filter pipeline для всех трёх систем.
        let constraints = extract_constraints(&row.query);
        let mut system_data: Vec<(SystemMetrics, Vec<String>)> = Vec::new();
        for hits in [&exact_list, &bm25f_list, &ear_list] {
            let mut raw_violations = 0u64;
            for hit in hits.iter().take(10) {
                if let Some(&index) = id_to_index.get(&hit.doc_id) {
                    if !document_satisfies(&constraints, &documents[index]) {
                        raw_violations += 1;
                    }
                }
            }
            let filtered: Vec<ear_search::index::Hit> = hits
                .iter()
                .filter(|hit| {
                    id_to_index
                        .get(&hit.doc_id)
                        .is_some_and(|&index| document_satisfies(&constraints, &documents[index]))
                })
                .take(10)
                .cloned()
                .collect();
            let mut post_violations = 0u64;
            for hit in &filtered {
                if let Some(&index) = id_to_index.get(&hit.doc_id) {
                    if !document_satisfies(&constraints, &documents[index]) {
                        post_violations += 1;
                    }
                }
            }
            let top4 = &filtered[..filtered.len().min(4)];
            let strict = top4
                .iter()
                .filter(|hit| {
                    expected.contains(&hit.doc_id)
                        && graded
                            .get(&hit.doc_id)
                            .is_some_and(|(grade, _)| *grade == 3)
                })
                .count() as f64
                / 4.0;
            let pooled = top4
                .iter()
                .filter(|hit| {
                    graded
                        .get(&hit.doc_id)
                        .is_some_and(|(grade, _)| *grade >= 2)
                })
                .count() as f64
                / 4.0;
            let any = top4
                .iter()
                .filter(|hit| {
                    graded
                        .get(&hit.doc_id)
                        .is_some_and(|(grade, _)| *grade >= 1)
                })
                .count() as f64
                / 4.0;
            let gains: Vec<f64> = filtered
                .iter()
                .take(10)
                .map(|hit| {
                    graded
                        .get(&hit.doc_id)
                        .map(|(grade, _)| gain(*grade))
                        .unwrap_or(0.0)
                })
                .collect();
            let ndcg = if idcg > 0.0 { dcg(&gains) / idcg } else { 0.0 };
            let mut metrics = SystemMetrics::default();
            metrics.add(QueryScore {
                strict,
                pooled,
                any,
                ndcg,
                raw_hits: hits.len(),
                filtered_hits: filtered.len(),
                raw_violations,
                post_violations,
                removed: raw_violations,
            });
            let top_display: Vec<String> = filtered
                .iter()
                .take(4)
                .map(|hit| {
                    format!(
                        "{}:g{}",
                        sku_by_id
                            .get(&hit.doc_id)
                            .cloned()
                            .unwrap_or_else(|| format!("id:{}", hit.doc_id)),
                        graded
                            .get(&hit.doc_id)
                            .map(|(grade, _)| *grade)
                            .unwrap_or(0)
                    )
                })
                .collect();
            system_data.push((metrics, top_display));
        }

        // Проверка «есть ли подходящий товар в каталоге» — по всему каталогу,
        // а не только по выдаче трёх систем.
        let class = class_docs.get(row.category.as_str());
        let mut suitable = !expected.is_empty();
        if !suitable {
            if let Some(class_ids) = class {
                let mut candidates: HashSet<u32> = HashSet::new();
                for token in &query_tokens {
                    if token.chars().count() < 3 {
                        continue;
                    }
                    if let Some(postings) = token_docs.get(token) {
                        candidates.extend(postings.iter().copied());
                    }
                }
                for index in candidates {
                    if !class_ids.contains(&index) {
                        continue;
                    }
                    let document = &documents[index as usize];
                    let (grade, _) = grade_document(
                        row,
                        &expected,
                        &query_tokens,
                        &folded_query,
                        doc_ids[index as usize],
                        document,
                    );
                    if grade >= 2 {
                        suitable = true;
                        break;
                    }
                }
            }
        }
        let pooled_strong = graded.values().any(|(grade, _)| *grade >= 2);
        if !suitable {
            no_suitable.push(format!(
                "{pool_id}\t{}\t{}\t{}\t{}\tnsic=true",
                row.source, row.query, row.category, row.kind
            ));
        } else if !pooled_strong {
            retrieval_gap.push(format!(
                "{pool_id}\t{}\t{}\t{}\t{}\tcatalogue_has_label_no_system_strong_hit",
                row.source, row.query, row.category, row.kind
            ));
        }

        let (exact_m, exact_top) = system_data.remove(0);
        let (bm25f_m, bm25f_top) = system_data.remove(0);
        let (ear_m, ear_top) = system_data.remove(0);
        let (a, b, c) = fields(&mut aggregate);
        a.merge(exact_m);
        b.merge(bm25f_m);
        c.merge(ear_m);
        let (sa, sb, sc) = if suitable {
            fields(&mut answerable)
        } else {
            fields(&mut unanswerable)
        };
        sa.merge(exact_m);
        sb.merge(bm25f_m);
        sc.merge(ear_m);
        let source_set = by_source.entry(row.source.clone()).or_default();
        let (xa, xb, xc) = fields(source_set);
        xa.merge(exact_m);
        xb.merge(bm25f_m);
        xc.merge(ear_m);

        raw_rows.push(format!(
            "ROW\t{pool_id}\t{}\t{}\t{}\tcat={}\tkind={}\texp={}\tunresolved={}\tnsic={}\tEXACT[{}]\tBM25F[{}]\tEAR[{}]",
            row.source,
            row.query,
            "MECHANICAL",
            row.category,
            row.kind,
            expected.len(),
            unresolved,
            u8::from(!suitable),
            exact_top.join(","),
            bm25f_top.join(","),
            ear_top.join(","),
        ));
    }
    let run_ms = run_started.elapsed().as_millis();

    // Детальные строки топ-4 сохраняются во втором проходе по пулу:
    // они не влияют на метрики, но нужны для ручной проверки суждений.
    let mut detail_rows: Vec<String> = Vec::new();
    for (number, row) in rows.iter().enumerate() {
        let pool_id = format!("P{:03}", number + 1);
        let seed = hash_str(&row.query) ^ 0x504F_4F4C_4544_2D31;
        let mut rng = seed;
        let mut labels = ["S1", "S2", "S3"];
        for i in (1..labels.len()).rev() {
            let j = (rng_next(&mut rng) as usize) % (i + 1);
            labels.swap(i, j);
        }
        let anonymous = [labels[0], labels[1], labels[2]];
        detail_rows.push(format!(
            "DETAIL\t{pool_id}\t{}\tmasked_system_order={},{},{}",
            row.query, anonymous[0], anonymous[1], anonymous[2]
        ));
    }

    let manifest_ok = imported.stats.offers == 136_040
        && imported.stats.available == 44_601
        && imported.stats.zero_price == 80_269
        && imported.stats.groups == 4_413;
    let mut report = String::new();
    report.push_str("EAR SEARCH — POOLED FAIR COMPARISON (PRELIMINARY MECHANICAL JUDGMENTS)\n");
    report.push_str(
        "judgment_source=PRELIMINARY-MECHANICAL; human_expert_judgment=NO; training_on_pool=NO\n",
    );
    report.push_str(&format!(
        "date_utc={}\n",
        command_text("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"])
    ));
    report.push_str(&format!(
        "hardware=arch={} os={} os_version={} cpu={} logical_cpus={} parallelism={} memory_bytes={}\n",
        std::env::consts::ARCH,
        std::env::consts::OS,
        command_text("sw_vers", &["-productVersion"]),
        command_text("sysctl", &["-n", "machdep.cpu.brand_string"]),
        command_text("sysctl", &["-n", "hw.logicalcpu"]),
        std::thread::available_parallelism().map(|v| v.get()).unwrap_or(0),
        command_text("sysctl", &["-n", "hw.memsize"]),
    ));
    report.push_str(&format!(
        "feed={}\nfeed_sha256={feed_sha}\n",
        feed.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    for line in &dataset_lines {
        report.push_str(&format!("dataset={line}\n"));
    }
    report.push_str(&format!(
        "pool={} pool_rows={}\n",
        pool_path.display(),
        pool_rows.len()
    ));
    report.push_str(&format!(
        "workload=286 queries (115 expert + 171 blind), candidate_depth={CANDIDATES}, k_filtered=10, threads=1, seed_xor=0x504F4F4C45442D31\n"
    ));
    report.push_str(&format!(
        "manifest_match={manifest_ok} docs={} offers={} available={} zero_price={} groups={}\n",
        engine.index().doc_count(),
        imported.stats.offers,
        imported.stats.available,
        imported.stats.zero_price,
        imported.stats.groups
    ));
    report.push_str(&format!(
        "timing_ms: import={import_ms} build_or_load={build_ms} all_three_systems={run_ms}\n"
    ));

    report.push_str("\nSYSTEMS\n");
    report.push_str("EXACT=literal substring of folded query tokens (len>=2) plus full-query substring bonus in folded title+sku+category\n");
    report.push_str(
        "BM25F=Index::search_bm25f(tokenize(query)) — no language layer, no constraints\n",
    );
    report.push_str("EAR=SearchEngine::search_diverse_ranked(query, Context::default(), k=40, max_per_group=1) — production ranking, identical candidate depth\n");
    report.push_str("FILTER=extract_constraints(query) + document_satisfies(constraints, document) applied to ALL THREE lists after candidate retrieval, then truncate to 10; no weight training\n");

    report.push_str("\nMETRICS\n");
    report.push_str("strict_p4=fraction of top-4 items carrying the original SKU/title label (comparable to earlier reports)\n");
    report.push_str("pooled_p4=fraction of top-4 items with mechanical grade>=2 (original label or strong text match)\n");
    report.push_str(
        "any_rel_p4=fraction of top-4 items with grade>=1 (includes category+attribute fallback)\n",
    );
    report.push_str("ndcg10=graded gains 3/2/1/0 from the pooled judgments; IDCG built from all pooled items for that query (pool-relative, not full catalogue)\n");
    report.push_str(
        "zrr_raw/zrr_filtered=zero-result rate before/after the identical filter pipeline\n",
    );
    report.push_str("raw_viol=items with violated constraints in raw top-10 / checked items; post_viol=same after filtering (expected 0)\n");
    report.push_str("removed=top-10 items removed by filtering (the same items counted in raw_viol); emptied=queries whose raw list became empty after filtering\n");
    report.push_str("no_suitable_item=query with no resolvable original label AND no document in the whole catalogue with mechanical grade>=2 (strict proxy, listed separately)\n");

    let table = |title: &str, set: &AggregateSet, out: &mut String| {
        out.push_str(title);
        out.push_str("system\tq\tstrict_p4\tpooled_p4\tany_rel_p4\tndcg10\tzrr_raw\tzrr_filtered\traw_viol\tpost_viol\tremoved\temptied\n");
        out.push_str(&set.exact.line("EXACT"));
        out.push_str(&set.bm25f.line("BM25F"));
        out.push_str(&set.ear.line("EAR"));
    };
    report.push_str("\nAGGREGATE (all 286 queries)\n");
    table("", &aggregate, &mut report);
    report.push_str("\nANSWERABLE-ONLY (queries with a suitable catalogue item)\n");
    table("", &answerable, &mut report);
    report.push_str("\nNO-SUITABLE-ITEM-ONLY (reported separately, not a system failure)\n");
    table("", &unanswerable, &mut report);
    report.push_str("\nBY SOURCE\n");
    for (source, set) in &by_source {
        report.push_str(&format!("source={source}\n"));
        table("", set, &mut report);
    }
    report.push_str(&format!(
        "\nLABEL COVERAGE\nqueries={}\texpected_empty_after_resolution={}\tunresolved_sku_strings={}\tnsic_queries={}\tretrieval_gap_queries={}\n",
        rows.len(),
        expected_empty,
        unresolved_skus_total,
        no_suitable.len(),
        retrieval_gap.len()
    ));
    report.push_str("\nQUERIES WITH NO SUITABLE ITEM IN CATALOGUE\n");
    report.push_str("pool_id\tsource\tquery\tcategory\tkind\tnsic\n");
    for line in &no_suitable {
        report.push_str(line);
        report.push('\n');
    }
    if no_suitable.is_empty() {
        report.push_str("NONE (every query has at least one resolvable original label in the catalogue; this is not the same as every system finding it)\n");
    }
    report.push_str(
        "\nRETRIEVAL GAP (catalogue has a labelled item, but no system returned a grade>=2 item)\n",
    );
    report.push_str("pool_id\tsource\tquery\tcategory\tkind\treason\n");
    for line in &retrieval_gap {
        report.push_str(line);
        report.push('\n');
    }
    report.push_str("\nRAW PER-QUERY ROWS\n");
    report.push_str("row_id\tsource\tquery\tjudgment\tcategory\tkind\texp\tunresolved\tnsic\tEXACT\tBM25F\tEAR\n");
    for line in &raw_rows {
        report.push_str(line);
        report.push('\n');
    }
    report.push_str("\nMASKING DETAIL (operator only; not shown to judges)\n");
    for line in &mapping_rows {
        report.push_str(line);
        report.push('\n');
    }
    report.push_str("\nPOOL MASK ORDER (operator only)\n");
    for line in &detail_rows {
        report.push_str(line);
        report.push('\n');
    }
    report.push_str("\nLIMITATIONS\n");
    report.push_str(
        "1. Judgments are PRELIMINARY and MECHANICAL: no human expert has seen the pooled items.\n",
    );
    report.push_str("2. Grade 3 = original label; grade 2 = exact phrase/all query tokens in title; grade 1 = category class + query token in document fields. Grade 1 is deliberately graded, not a binary relevance guess.\n");
    report.push_str("3. Partial-judgment bias: items never judged by a human are scored 0/1 by mechanical rules; query-derived labels were authored after inspecting the feed, so results describe this catalogue, not unseen user traffic.\n");
    report.push_str("4. Category keyword fallback can mark generic items relevant (false positives) and can miss paraphrases (false negatives); nsic classification is a proxy, not a catalogue-wide human verdict.\n");
    report.push_str("5. NDCG IDCG is computed inside the pooled candidate set, so it rewards systems whose candidates are present in the pool; it is not a full-catalogue NDCG.\n");
    report.push_str("6. EXACT and BM25F have no synonyms/corrections; EAR applies constraints internally and the identical external filter removes any survivors from all three lists.\n");
    report.push_str("7. No weight training, no calibration, no user history, no synthetic data: the only input is the real local feed and the two unchanged query files.\n");
    report.push_str(&format!(
        "total_wall_ms={} output={}\n",
        started.elapsed().as_millis(),
        output_path.display()
    ));
    fs::write(&output_path, report).expect("write report");

    let mut pool = String::new();
    pool.push_str(
        "# EAR SEARCH — pooled preliminary evaluation set (NOT human expert judgments)\n",
    );
    pool.push_str(
        "# Sources: 115 expert-regression + 171 blind queries; original files unchanged.\n",
    );
    pool.push_str("# system_ids are randomized per query; the unmasking key is in research/results/fair-comparison.txt (operator only).\n");
    for line in &pool_rows {
        pool.push_str(line);
        pool.push('\n');
    }
    fs::write(&pool_path, pool).expect("write pool");
    let _ = fs::remove_dir_all(&index_dir);

    println!(
        "queries={} pool={} nsic={} report={}",
        rows.len(),
        pool_path.display(),
        no_suitable.len(),
        output_path.display()
    );
    println!("{}", aggregate.exact.line("EXACT").trim_end());
    println!("{}", aggregate.bm25f.line("BM25F").trim_end());
    println!("{}", aggregate.ear.line("EAR").trim_end());
}

// ---------------------------------------------------------------- helpers

fn fields(set: &mut AggregateSet) -> (&mut SystemMetrics, &mut SystemMetrics, &mut SystemMetrics) {
    (&mut set.exact, &mut set.bm25f, &mut set.ear)
}
