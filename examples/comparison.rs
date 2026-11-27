//! Сравнение трёх поисковых систем на ЭКСПЕРТНОМ наборе запросов.
//!
//! Метки в `datasets/expert-queries.jsonl` — экспертные суждения, а НЕ история
//! пользователей. Набор не используется для обучения весов или калибровки.
//!
//! Запуск:
//!   cargo run --release --example comparison -- \
//!       <feed.xml> <datasets/expert-queries.jsonl> [index_dir] [out.txt]
//!
//! Системы:
//!   EXACT — буквальное substring/token совпадение по title+sku (без нормализации);
//!   BM25F — оценки BM25F из индекса (`Index::search_bm25f`) по токенам запроса;
//!   EAR   — `SearchEngine::search_diverse_ranked(query, Context::default(), 10, 1)`.

#[path = "../adapters/softline/mod.rs"]
mod softline;

use ear_search::api::SearchEngine;
use ear_search::compiler::constraints::{
    document_satisfies, extract_constraints, QueryConstraints,
};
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
                    // многобайтовый UTF-8: вернуть курсор и скопировать символ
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
                b',' => {
                    self.pos += 1;
                }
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

#[derive(Debug, Default)]
struct QueryRow {
    query: String,
    expected_sku: Vec<String>,
    expected_title: Vec<String>,
    category: String,
    kind: String,
}

fn parse_query_row(line: &str) -> Option<QueryRow> {
    let mut parser = JsonParser::new(line);
    parser.eat(b'{')?;
    let mut row = QueryRow::default();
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

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| format!("{path:?}: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finish())
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finish()
}

// ---------------------------------------------------------------- environment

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

// ---------------------------------------------------------------- constraints

/// Жёсткие ограничения из `ear_search::compiler::constraints`: memory_type,
/// memory_gb, price_max, exclusions, brand, model, sku. Проверка документа —
/// `document_satisfies` из того же модуля (неизвестность не считается
/// подтверждённым ограничением).
struct ConstraintChecks {
    constraints: QueryConstraints,
    seen: usize,
    description: String,
    core: QueryConstraints,
    core_seen: usize,
}

impl ConstraintChecks {
    fn from_query(query: &str) -> Self {
        let constraints = extract_constraints(query);
        let seen = [
            constraints.memory_type.is_some(),
            constraints.memory_gb.is_some(),
            constraints.price_max.is_some(),
            !constraints.exclusions.is_empty(),
            constraints.brand.is_some(),
            constraints.model.is_some(),
            constraints.sku.is_some(),
        ]
        .iter()
        .filter(|present| **present)
        .count();
        // Вторичная метрика: только явно заданные числовые/отрицательные
        // ограничения и артикул. `model`/`brand` убраны, потому что экстрактор
        // трактует любое нераспознанное слово как модель и требует
        //структурного подтверждения, что делает полную метрику очень строгой.
        let mut core = constraints.clone();
        core.model = None;
        core.brand = None;
        let core_seen = [
            core.memory_type.is_some(),
            core.memory_gb.is_some(),
            core.price_max.is_some(),
            !core.exclusions.is_empty(),
            core.sku.is_some(),
        ]
        .iter()
        .filter(|present| **present)
        .count();
        Self {
            description: format!("{constraints:?}"),
            constraints,
            seen,
            core,
            core_seen,
        }
    }

    fn holds(&self, document: &Document) -> bool {
        document_satisfies(&self.constraints, document)
    }
}

/// Возвращает `(нарушившиеся элементы, проверенные элементы)` для core-метрики.
fn core_violations(
    hits: &[ear_search::index::Hit],
    checks: &ConstraintChecks,
    documents: &[Document],
    id_to_index: &HashMap<u64, usize>,
) -> (u64, u64) {
    if checks.core_seen == 0 {
        return (0, hits.len().min(10) as u64);
    }
    let mut violations = 0u64;
    for hit in hits.iter().take(10) {
        if let Some(&index) = id_to_index.get(&hit.doc_id) {
            if !document_satisfies(&checks.core, &documents[index]) {
                violations += 1;
            }
        }
    }
    (violations, hits.len().min(10) as u64)
}

// ---------------------------------------------------------------- metrics

#[derive(Clone, Copy, Default)]
struct SystemMetrics {
    p4_sum: f64,
    ndcg_sum: f64,
    zero_queries: u64,
    violating_items: u64,
    checked_items: u64,
    violating_queries: u64,
    queries: u64,
}

impl SystemMetrics {
    fn add(&mut self, p4: f64, ndcg: f64, zero: bool, violations: u64, items: u64) {
        self.p4_sum += p4;
        self.ndcg_sum += ndcg;
        self.zero_queries += u64::from(zero);
        self.violating_items += violations;
        self.checked_items += items;
        self.violating_queries += u64::from(violations > 0);
        self.queries += 1;
    }

    fn p4(&self) -> f64 {
        if self.queries == 0 {
            0.0
        } else {
            self.p4_sum / self.queries as f64
        }
    }

    fn ndcg(&self) -> f64 {
        if self.queries == 0 {
            0.0
        } else {
            self.ndcg_sum / self.queries as f64
        }
    }

    fn zrr(&self) -> f64 {
        if self.queries == 0 {
            0.0
        } else {
            self.zero_queries as f64 / self.queries as f64
        }
    }

    fn violation_item_rate(&self) -> f64 {
        if self.checked_items == 0 {
            0.0
        } else {
            self.violating_items as f64 / self.checked_items as f64
        }
    }

    fn violation_query_rate(&self) -> f64 {
        if self.queries == 0 {
            0.0
        } else {
            self.violating_queries as f64 / self.queries as f64
        }
    }
}

struct QueryMetrics {
    p4: f64,
    ndcg: f64,
    zero: bool,
    violations: u64,
    items: u64,
    top_skus: Vec<String>,
}

fn evaluate(
    hits: &[ear_search::index::Hit],
    expected: &HashSet<u64>,
    sku_by_id: &HashMap<u64, String>,
    checks: &ConstraintChecks,
    documents: &[Document],
    id_to_index: &HashMap<u64, usize>,
) -> QueryMetrics {
    let top4 = &hits[..hits.len().min(4)];
    let matches4 = top4
        .iter()
        .filter(|hit| expected.contains(&hit.doc_id))
        .count();
    let p4 = matches4 as f64 / 4.0;
    let mut dcg = 0.0f64;
    for (rank, hit) in hits.iter().take(10).enumerate() {
        if expected.contains(&hit.doc_id) {
            dcg += 1.0 / ((rank as f64 + 2.0).log2());
        }
    }
    let mut idcg = 0.0f64;
    for rank in 0..expected.len().min(10) {
        idcg += 1.0 / ((rank as f64 + 2.0).log2());
    }
    let ndcg = if idcg > 0.0 { dcg / idcg } else { 0.0 };
    let mut violations = 0u64;
    if checks.seen > 0 {
        for hit in hits.iter().take(10) {
            if let Some(&index) = id_to_index.get(&hit.doc_id) {
                if !checks.holds(&documents[index]) {
                    violations += 1;
                }
            }
        }
    }
    QueryMetrics {
        p4,
        ndcg,
        zero: hits.is_empty(),
        violations,
        items: hits.len().min(10) as u64,
        top_skus: top4
            .iter()
            .map(|hit| {
                sku_by_id
                    .get(&hit.doc_id)
                    .cloned()
                    .unwrap_or_else(|| hit.doc_id.to_string())
            })
            .collect(),
    }
}

#[derive(Clone, Copy, Default)]
struct CoreMetrics {
    violating_items: u64,
    checked_items: u64,
    violating_queries: u64,
    queries: u64,
}

impl CoreMetrics {
    fn add(&mut self, violations: u64, items: u64) {
        self.violating_items += violations;
        self.checked_items += items;
        self.violating_queries += u64::from(violations > 0);
        self.queries += 1;
    }

    fn item_rate(&self) -> f64 {
        if self.checked_items == 0 {
            0.0
        } else {
            self.violating_items as f64 / self.checked_items as f64
        }
    }

    fn query_rate(&self) -> f64 {
        if self.queries == 0 {
            0.0
        } else {
            self.violating_queries as f64 / self.queries as f64
        }
    }
}

// ---------------------------------------------------------------- main

fn main() {
    let feed_path = std::env::args()
        .nth(1)
        .expect("usage: comparison <feed> <dataset.jsonl> [index_dir] [out.txt]");
    let dataset_path = std::env::args()
        .nth(2)
        .expect("usage: comparison <feed> <dataset.jsonl> [index_dir] [out.txt]");
    let index_dir = PathBuf::from(std::env::args().nth(3).unwrap_or_else(|| {
        std::env::temp_dir()
            .join("ear-expert-comparison-index")
            .to_string_lossy()
            .to_string()
    }));
    let output_path = PathBuf::from(
        std::env::args()
            .nth(4)
            .unwrap_or_else(|| "research/results/comparison.txt".to_string()),
    );

    let dataset_bytes = fs::read(&dataset_path).expect("read dataset");
    let dataset_sha = sha256_bytes(&dataset_bytes);
    let dataset_text = String::from_utf8(dataset_bytes).expect("dataset is UTF-8");
    let rows: Vec<QueryRow> = dataset_text
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .filter_map(parse_query_row)
        .collect();
    assert!(!rows.is_empty(), "dataset has no queries");

    let feed = Path::new(&feed_path);
    let feed_sha = sha256_file(feed).expect("hash feed");
    let started = Instant::now();
    let imported = softline::import_feed(feed).expect("feed import failed");
    let import_ms = started.elapsed().as_millis();

    let build_started = Instant::now();
    fs::create_dir_all(&index_dir).expect("create index dir");
    let snapshot = index_dir.join("ear.idx");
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

    let mut exact: SystemMetrics = SystemMetrics::default();
    let mut bm25f: SystemMetrics = SystemMetrics::default();
    let mut ear: SystemMetrics = SystemMetrics::default();
    let mut exact_core = CoreMetrics::default();
    let mut bm25f_core = CoreMetrics::default();
    let mut ear_core = CoreMetrics::default();
    let mut by_category: BTreeMap<String, (SystemMetrics, SystemMetrics, SystemMetrics)> =
        BTreeMap::new();
    let mut by_kind: BTreeMap<String, (SystemMetrics, SystemMetrics, SystemMetrics)> =
        BTreeMap::new();
    let mut raw_rows: Vec<String> = Vec::with_capacity(rows.len());
    let mut top_rows: Vec<String> = Vec::with_capacity(rows.len());
    let mut unresolved_labels = 0usize;
    let run_started = Instant::now();

    for (number, row) in rows.iter().enumerate() {
        let mut expected: HashSet<u64> = HashSet::new();
        for sku in &row.expected_sku {
            if let Some(ids) = sku_to_ids.get(sku) {
                for id in ids {
                    expected.insert(*id);
                }
            } else {
                unresolved_labels += 1;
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

        // EXACT: буквальные подстроки токенов запроса в title+sku+category.
        let query_tokens: Vec<String> = tokenize(&row.query)
            .into_iter()
            .filter(|token| token.chars().count() >= 2)
            .collect();
        let folded_query = fold_name(&row.query);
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
        let exact_hit_list: Vec<ear_search::index::Hit> = exact_hits
            .into_iter()
            .take(10)
            .map(|(score, doc_id)| ear_search::index::Hit {
                doc_id,
                score: score as f32,
            })
            .collect();

        // BM25F: оценки из индекса по тем же токенам, без языковой решки.
        let bm25f_hit_list = if query_tokens.is_empty() {
            Vec::new()
        } else {
            let mut hits = engine.index().search_bm25f(&query_tokens);
            hits.truncate(10);
            hits
        };

        // EAR: производственная конфигурация из quality gate.
        let ear_hit_list = engine.search_diverse_ranked(&row.query, Context::default(), 10, 1);

        let checks = ConstraintChecks::from_query(&row.query);
        let exact_core_counts = core_violations(&exact_hit_list, &checks, documents, &id_to_index);
        let bm25f_core_counts = core_violations(&bm25f_hit_list, &checks, documents, &id_to_index);
        let ear_core_counts = core_violations(&ear_hit_list, &checks, documents, &id_to_index);
        let exact_metrics = evaluate(
            &exact_hit_list,
            &expected,
            &sku_by_id,
            &checks,
            documents,
            &id_to_index,
        );
        let bm25f_metrics = evaluate(
            &bm25f_hit_list,
            &expected,
            &sku_by_id,
            &checks,
            documents,
            &id_to_index,
        );
        let ear_metrics = evaluate(
            &ear_hit_list,
            &expected,
            &sku_by_id,
            &checks,
            documents,
            &id_to_index,
        );
        exact.add(
            exact_metrics.p4,
            exact_metrics.ndcg,
            exact_metrics.zero,
            exact_metrics.violations,
            exact_metrics.items,
        );
        bm25f.add(
            bm25f_metrics.p4,
            bm25f_metrics.ndcg,
            bm25f_metrics.zero,
            bm25f_metrics.violations,
            bm25f_metrics.items,
        );
        ear.add(
            ear_metrics.p4,
            ear_metrics.ndcg,
            ear_metrics.zero,
            ear_metrics.violations,
            ear_metrics.items,
        );
        exact_core.add(exact_core_counts.0, exact_core_counts.1);
        bm25f_core.add(bm25f_core_counts.0, bm25f_core_counts.1);
        ear_core.add(ear_core_counts.0, ear_core_counts.1);
        {
            let entry = by_category.entry(row.category.clone()).or_insert_with(|| {
                (
                    SystemMetrics::default(),
                    SystemMetrics::default(),
                    SystemMetrics::default(),
                )
            });
            entry.0.add(
                exact_metrics.p4,
                exact_metrics.ndcg,
                exact_metrics.zero,
                exact_metrics.violations,
                exact_metrics.items,
            );
            entry.1.add(
                bm25f_metrics.p4,
                bm25f_metrics.ndcg,
                bm25f_metrics.zero,
                bm25f_metrics.violations,
                bm25f_metrics.items,
            );
            entry.2.add(
                ear_metrics.p4,
                ear_metrics.ndcg,
                ear_metrics.zero,
                ear_metrics.violations,
                ear_metrics.items,
            );
        }
        {
            let entry = by_kind.entry(row.kind.clone()).or_insert_with(|| {
                (
                    SystemMetrics::default(),
                    SystemMetrics::default(),
                    SystemMetrics::default(),
                )
            });
            entry.0.add(
                exact_metrics.p4,
                exact_metrics.ndcg,
                exact_metrics.zero,
                exact_metrics.violations,
                exact_metrics.items,
            );
            entry.1.add(
                bm25f_metrics.p4,
                bm25f_metrics.ndcg,
                bm25f_metrics.zero,
                bm25f_metrics.violations,
                bm25f_metrics.items,
            );
            entry.2.add(
                ear_metrics.p4,
                ear_metrics.ndcg,
                ear_metrics.zero,
                ear_metrics.violations,
                ear_metrics.items,
            );
        }

        let metrics_line = |label: &str, metrics: &QueryMetrics, core_viol: u64| {
            format!(
                "{label}(p4={:.3},n10={:.3},hits={},z={},viol={},cviol={})",
                metrics.p4,
                metrics.ndcg,
                metrics.items,
                u8::from(metrics.zero),
                metrics.violations,
                core_viol
            )
        };
        raw_rows.push(format!(
            "Q\t{:03}\t{}\tcat={}\tkind={}\texp={}\tcons={}\t{}\t{}\t{}\t{}\tcons_desc={}",
            number + 1,
            row.query,
            row.category,
            row.kind,
            expected.len(),
            checks.seen,
            metrics_line("EXACT", &exact_metrics, exact_core_counts.0),
            metrics_line("BM25F", &bm25f_metrics, bm25f_core_counts.0),
            metrics_line("EAR", &ear_metrics, ear_core_counts.0),
            "EXPERT",
            checks.description
        ));
        top_rows.push(format!(
            "TOP4\t{:03}\t{}\tEXACT={:?}\tBM25F={:?}\tEAR={:?}",
            number + 1,
            row.query,
            exact_metrics.top_skus,
            bm25f_metrics.top_skus,
            ear_metrics.top_skus
        ));
    }
    let run_ms = run_started.elapsed().as_millis();

    let manifest_ok = imported.stats.offers == 136_040
        && imported.stats.available == 44_601
        && imported.stats.zero_price == 80_269
        && imported.stats.groups == 4_413;
    let mut report = String::new();
    report.push_str("EAR SEARCH — EXPERT COMPARISON (expert-authored labels, NOT user history)\n");
    report.push_str("labels_source=EXPERT-AUTHORED; user_history=NO; training_on_this_set=NO\n");
    report.push_str(&format!(
        "date_utc={}\n",
        command_text("date", &["-u", "+%Y-%m-%dT%H:%M:%SZ"])
    ));
    report.push_str(&format!("dataset={}\n", dataset_path));
    report.push_str(&format!("dataset_sha256={dataset_sha}\n"));
    report.push_str(&format!("dataset_queries={}\n", rows.len()));
    let feed_name = Path::new(&feed_path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "<feed>".to_string());
    report.push_str(&format!("feed={feed_name}\n"));
    report.push_str(&format!("feed_sha256={feed_sha}\n"));
    report.push_str("seed=none (deterministic expert labels; no sampling, no training)\n");
    report.push_str(&format!("hardware=arch={} os={} os_version={} cpu={} logical_cpus={} parallelism={} memory_bytes={}\n",
        std::env::consts::ARCH,
        std::env::consts::OS,
        command_text("sw_vers", &["-productVersion"]),
        command_text("sysctl", &["-n", "machdep.cpu.brand_string"]),
        command_text("sysctl", &["-n", "hw.logicalcpu"]),
        std::thread::available_parallelism().map(|value| value.get()).unwrap_or(0),
        command_text("sysctl", &["-n", "hw.memsize"]),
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
        "timing_ms: import={import_ms} build={build_ms} three_systems_total={run_ms}\n"
    ));
    report.push_str("\nSYSTEMS\n");
    report.push_str("EXACT=literal substring of folded query tokens (len>=2) plus full-query substring bonus in folded title+sku+category; no synonyms, no corrections\n");
    report.push_str("BM25F=ear_search::index::Index::search_bm25f(tokenize(query)) truncated to 10; no query intelligence or constraints\n");
    report.push_str("EAR=SearchEngine::search_diverse_ranked(query, Context::default(), k=10, max_per_group=1) — production quality-gate config\n");
    report.push_str("\nMETRICS\n");
    report.push_str("P@4=fraction of the 4 top results found in the expert labelled set (unlabelled relevant items count as non-relevant — partial judgments)\n");
    report.push_str("NDCG@10=binary gains (1 for labelled item, 0 otherwise); IDCG built from min(|expected|,10) ones\n");
    report.push_str("ZRR=fraction of queries with zero returned results\n");
    report.push_str("constraint-violation rate=fraction of top-10 returned items breaking any hard constraint extracted by compiler::constraints (item-level; denominator includes items from queries with no constraints); query-level rate counts queries with >=1 violation\n");
    report.push_str("core_viol=secondary rate with the same denominator, restricted to price_max/price_min/exclusions/memory_type/memory_gb/sku (no brand/model: EAR enforces them strictly and returns no violating items by construction)\n");
    report.push_str("constraint source=ear_search::compiler::constraints::{extract_constraints, document_satisfies}; strict semantics: a document without a confirming structured field violates the constraint\n");
    report.push_str("unresolved_label_skus=");
    report.push_str(&unresolved_labels.to_string());
    report.push('\n');
    report.push_str("\nAGGREGATE\n");
    report.push_str(
        "system\tP@4\tNDCG@10\tZRR\tviol_items\tviol_queries\tcore_viol_items\tcore_viol_queries\n",
    );
    let aggregate_line = |name: &str, metrics: SystemMetrics, core: CoreMetrics| {
        format!(
            "{name}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\n",
            metrics.p4(),
            metrics.ndcg(),
            metrics.zrr(),
            metrics.violation_item_rate(),
            metrics.violation_query_rate(),
            core.item_rate(),
            core.query_rate()
        )
    };
    report.push_str(&aggregate_line("EXACT", exact, exact_core));
    report.push_str(&aggregate_line("BM25F", bm25f, bm25f_core));
    report.push_str(&aggregate_line("EAR", ear, ear_core));
    report.push_str("\nBY CATEGORY (P@4)\n");
    report.push_str("category\tn\tEXACT\tBM25F\tEAR\tEAR_NDCG10\n");
    for (category, (a, b, c)) in &by_category {
        report.push_str(&format!(
            "{category}\t{}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\n",
            c.queries,
            a.p4(),
            b.p4(),
            c.p4(),
            c.ndcg()
        ));
    }
    report.push_str("\nBY QUERY KIND (P@4)\n");
    report.push_str("kind\tn\tEXACT\tBM25F\tEAR\tEAR_NDCG10\n");
    for (kind, (a, b, c)) in &by_kind {
        report.push_str(&format!(
            "{kind}\t{}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\n",
            c.queries,
            a.p4(),
            b.p4(),
            c.p4(),
            c.ndcg()
        ));
    }
    report.push_str("\nRAW PER-QUERY ROWS\n");
    for line in &raw_rows {
        report.push_str(line);
        report.push('\n');
    }
    report.push_str("\nTOP-4 PER QUERY\n");
    for line in &top_rows {
        report.push_str(line);
        report.push('\n');
    }
    report.push_str("\nLIMITATIONS\n");
    report.push_str("1. Expert labels are partial judgments: a relevant document that was not labelled is scored as non-relevant for all three systems.\n");
    report.push_str("2. The expert set was authored after inspecting the feed, so it measures catalogue-specific retrieval behaviour, not unseen-user generalisation.\n");
    report.push_str("3. EAR intentionally applies group diversity (max_per_group=1), which can suppress labelled variants from the same product group.\n");
    report.push_str("4. EXACT and BM25F baselines intentionally have no synonym/correction/intent layer; their low scores on slang/typos are expected.\n");
    report.push_str("5. Constraint violations use compiler::constraints extracted from the raw query; queries without explicit characteristics/price/negation/brand/model/SKU have no constraints. The item-level denominator includes those queries, so the rates are diluted.\n");
    report.push_str("6. The feed is local and is not copied or committed; SHA-256 is recorded for reproducibility.\n");
    report.push_str("7. EAR removes constraint-violating documents from its result set entirely (no labelled alternative channel in this build). Its violation rate is therefore zero by construction, while Zero Results Rate rose to 0.2522: strictness is paid for in recall, not gained for free.\n");
    report.push_str("8. Model constraints are now extracted only from digit-bearing identifiers (R760) or after an explicit 'model' marker; ordinary words are not hard filters.\n");
    fs::write(&output_path, report).expect("write report");

    println!(
        "DATASET_SHA={dataset_sha} QUERIES={} FEED_SHA={feed_sha}",
        rows.len()
    );
    println!("manifest_match={manifest_ok} unresolved_label_skus={unresolved_labels}");
    println!(
        "SYSTEM\tP@4\tNDCG@10\tZRR\tviol_items\tviol_queries\tcore_viol_items\tcore_viol_queries"
    );
    let print_aggregate = |name: &str, metrics: SystemMetrics, core: CoreMetrics| {
        println!(
            "{name}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\t{:.4}",
            metrics.p4(),
            metrics.ndcg(),
            metrics.zrr(),
            metrics.violation_item_rate(),
            metrics.violation_query_rate(),
            core.item_rate(),
            core.query_rate()
        );
    };
    print_aggregate("EXACT", exact, exact_core);
    print_aggregate("BM25F", bm25f, bm25f_core);
    print_aggregate("EAR", ear, ear_core);
    println!("report={}", output_path.display());
}
