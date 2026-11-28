//! Профилирование стадий и HTTP-эндпоинтов EAR Search на реальном фиде.
//!
//! Запуск (только после последовательной сборки):
//!   cargo build --release --example softline_server --example profile_stages
//!   cargo run --release --example profile_stages -- \
//!       <feed.xml> [index_dir] [out.txt]
//!
//! Все фазы выполняются ПОСЛЕДОВАТЕЛЬНО. Индекс строится один раз. Один и тот
//! же фиксированный набор запросов используется для всех стадий и для всех
//! режимов 1/2/4/8 потоков. Числа берутся только из фактических замеров;
//! недоступные измерения помечаются NOT RUN.
//!
//! Стадии измеряются через публичные API как явно помеченные proxy-операции,
//! а не как внутренняя инструментация ядра: суммы стадий НЕ складываются
//! в время полного поиска.

#[path = "../adapters/softline/mod.rs"]
mod softline;

use ear_search::api::SearchEngine;
use ear_search::compiler::constraints::{document_satisfies, extract_constraints};
use ear_search::compiler::intent::IntentResolution;
use ear_search::document::tokenize;
use ear_search::language::{self, Context};
use ear_search::ranking::evidence_v2::evidence_features;
use ear_search::ranking::{evidence_score, RankingWeights};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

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

// ---------------------------------------------------------------- workload

/// Читает только поле `query`; остальные поля наборов не изменяются.
fn query_from_line(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    while pos + 2 < bytes.len() {
        if bytes[pos] == b'"' {
            pos += 1;
            let mut name = String::new();
            while pos < bytes.len() && bytes[pos] != b'"' {
                name.push(bytes[pos] as char);
                pos += 1;
            }
            if pos < bytes.len() {
                pos += 1;
            }
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < bytes.len() && bytes[pos] == b':' {
                pos += 1;
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if bytes.get(pos) == Some(&b'"') {
                    pos += 1;
                    let mut value = String::new();
                    while pos < bytes.len() {
                        let byte = bytes[pos];
                        pos += 1;
                        if byte == b'"' {
                            break;
                        }
                        if byte == b'\\' && pos < bytes.len() {
                            let escaped = bytes[pos];
                            pos += 1;
                            match escaped {
                                b'n' => value.push('\n'),
                                b't' => value.push('\t'),
                                b'r' => value.push('\r'),
                                other if other < 0x80 => value.push(other as char),
                                _ => {
                                    let rest = std::str::from_utf8(&bytes[pos - 1..]).ok()?;
                                    let ch = rest.chars().next()?;
                                    value.push(ch);
                                    pos += ch.len_utf8() - 1;
                                }
                            }
                        } else if byte < 0x80 {
                            value.push(byte as char);
                        } else {
                            let rest = std::str::from_utf8(&bytes[pos - 1..]).ok()?;
                            let ch = rest.chars().next()?;
                            value.push(ch);
                            pos += ch.len_utf8() - 1;
                        }
                    }
                    if name == "query" && !value.is_empty() {
                        return Some(value);
                    }
                }
            }
        } else {
            pos += 1;
        }
    }
    None
}

fn load_fixed_queries() -> (Vec<String>, Vec<String>) {
    let mut shas = Vec::new();
    let mut all = Vec::new();
    for path in [
        "datasets/expert-queries.jsonl",
        "datasets/blind-queries.jsonl",
    ] {
        let bytes = fs::read(path).expect("read dataset");
        shas.push(format!("{path}={}", sha256_bytes(&bytes)));
        let text = String::from_utf8(bytes).expect("dataset UTF-8");
        for line in text.lines() {
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            if let Some(query) = query_from_line(line) {
                all.push(query);
            }
        }
    }
    assert_eq!(all.len(), 286, "expected 115 + 171 queries");
    // Один фиксированный набор: каждый третий запрос объединённого списка.
    let fixed: Vec<String> = all
        .iter()
        .enumerate()
        .filter(|(index, _)| index % 3 == 0)
        .map(|(_, query)| query.clone())
        .collect();
    (fixed, shas)
}

// ---------------------------------------------------------------- statistics

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((p * sorted.len() as f64).ceil() as usize).saturating_sub(1);
    sorted[index.min(sorted.len() - 1)]
}

#[derive(Default)]
struct Samples {
    values: Vec<f64>,
}

impl Samples {
    fn push_ms(&mut self, started: Instant) -> f64 {
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        self.values.push(ms);
        ms
    }

    fn line(&self, name: &str) -> String {
        let mut sorted = self.values.clone();
        sorted.sort_by(f64::total_cmp);
        let mean = if sorted.is_empty() {
            0.0
        } else {
            sorted.iter().sum::<f64>() / sorted.len() as f64
        };
        format!(
            "{name}\tn={}\tp50_ms={:.4}\tp95_ms={:.4}\tp99_ms={:.4}\tmean_ms={:.4}\tmax_ms={:.4}\n",
            sorted.len(),
            percentile(&sorted, 0.50),
            percentile(&sorted, 0.95),
            percentile(&sorted, 0.99),
            mean,
            sorted.last().copied().unwrap_or(0.0),
        )
    }
}

// ---------------------------------------------------------------- in-process stages

fn serialize_top(
    top: &[(f32, u64)],
    documents: &[ear_search::document::Document],
    id_to_index: &HashMap<u64, usize>,
) -> String {
    let mut out = String::from("{\"hits\":[");
    for (position, (score, doc_id)) in top.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        let Some(document) = id_to_index.get(doc_id).map(|&index| &documents[index]) else {
            continue;
        };
        out.push_str(&format!(
            "{{\"id\":{},\"sku\":\"{}\",\"score\":{score:.4}}}",
            doc_id,
            document.sku.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    out.push_str("]}");
    out
}

fn stage_measurement(engine: &SearchEngine, queries: &[String], report: &mut String) -> Vec<u64> {
    let documents = engine.documents();
    let id_to_index: HashMap<u64, usize> = engine
        .index()
        .doc_ids()
        .iter()
        .enumerate()
        .map(|(index, id)| (*id, index))
        .collect();
    let weights = RankingWeights::default();
    let mut normalize = Samples::default();
    let mut compile = Samples::default();
    let mut retrieval = Samples::default();
    let mut constraints = Samples::default();
    let mut ranking = Samples::default();
    let mut serialization = Samples::default();
    let mut full_search = Samples::default();
    let mut cold = Samples::default();
    let mut raw_lines = Vec::new();
    let mut product_ids = Vec::new();
    let mut zero_results = 0usize;
    let mut violations = 0u64;
    let mut checked = 0u64;

    // Холодный замер: первые 4 запроса после открытия snapshot, без warmup.
    for query in queries.iter().take(4) {
        let started = Instant::now();
        let _ = engine.search_diverse_ranked(query, Context::default(), 10, 1);
        cold.push_ms(started);
    }
    for query in queries.iter().take(16) {
        let _ = engine.search_diverse_ranked(query, Context::default(), 10, 1);
    }

    for (number, query) in queries.iter().enumerate() {
        let started = Instant::now();
        let normalized = language::normalize_with(query, Context::default(), engine.dictionary());
        let normalize_ms = normalize.push_ms(started);
        let canonical_tokens = tokenize(&normalized.canonical).len();

        let started = Instant::now();
        let compiled = engine.compile(query, Context::default());
        let compile_ms = compile.push_ms(started);

        let started = Instant::now();
        let retrieved = engine.search_compiled(&compiled, 80);
        let retrieval_ms = retrieval.push_ms(started);

        let started = Instant::now();
        let query_constraints = extract_constraints(query);
        let mut stage_violations = 0u64;
        for hit in &retrieved {
            if let Some(&index) = id_to_index.get(&hit.doc_id) {
                if !document_satisfies(&query_constraints, &documents[index]) {
                    stage_violations += 1;
                }
            }
        }
        let constraints_ms = constraints.push_ms(started);

        let started = Instant::now();
        let mut scored: Vec<(f32, u64)> = retrieved
            .iter()
            .filter_map(|hit| {
                let index = *id_to_index.get(&hit.doc_id)?;
                let features = evidence_features(&IntentResolution::default(), &documents[index]);
                Some((evidence_score(&features, &weights, 1.0, 1.0), hit.doc_id))
            })
            .collect();
        scored.sort_by(|left, right| {
            right
                .0
                .total_cmp(&left.0)
                .then_with(|| left.1.cmp(&right.1))
        });
        scored.truncate(10);
        let ranking_ms = ranking.push_ms(started);

        let started = Instant::now();
        let body = serialize_top(&scored, documents, &id_to_index);
        let serialization_ms = serialization.push_ms(started);

        let started = Instant::now();
        let hits = engine.search_diverse_ranked(query, Context::default(), 10, 1);
        let full_ms = full_search.push_ms(started);
        zero_results += usize::from(hits.is_empty());
        for hit in &hits {
            if let Some(&index) = id_to_index.get(&hit.doc_id) {
                checked += 1;
                if !document_satisfies(&query_constraints, &documents[index]) {
                    violations += 1;
                }
            }
        }
        if number < 8 {
            product_ids.push(
                hits.first()
                    .map(|hit| hit.doc_id)
                    .unwrap_or_else(|| engine.index().doc_ids()[0]),
            );
        }
        raw_lines.push(format!(
            "STAGE\tQ{:03}\tnormalize={normalize_ms:.4}\tcompile={compile_ms:.4}\tretrieval={retrieval_ms:.4}\tconstraints={constraints_ms:.4}\tranking={ranking_ms:.4}\tserialize={serialization_ms:.4}\tfull={full_ms:.4}\tcons_viol={stage_violations}\tserialized_bytes={}\tcanon_tokens={canonical_tokens}",
            number + 1,
            body.len()
        ));
    }

    report.push_str("\nIN-PROCESS STAGE PROXIES (one thread, identical fixed query set)\n");
    report.push_str("stage\tmeaning\n");
    report.push_str("normalize=language::normalize_with(query, Context, catalogue dictionary); baseline correction, no interpretation\n");
    report.push_str("compile=SearchEngine::compile(query, Context): normalization + interpretation + constraints\n");
    report.push_str("retrieval=SearchEngine::search_compiled(precompiled, k=80): execution only, compile excluded\n");
    report.push_str("constraints=extract_constraints(query) + document_satisfies on the 80 retrieved candidates\n");
    report.push_str("ranking=evidence_features(IntentResolution::default(), doc) + evidence_score on retrieved candidates, sort top-10 (proxy intent, not production ranking)\n");
    report.push_str("serialize=example-local JSON serialization of the top-10 proxy results (not the server's card_json)\n");
    report.push_str("full=production SearchEngine::search_diverse_ranked(query, Context::default(), k=10, max_per_group=1)\n");
    report.push_str("cold_full=first 4 full searches after opening snapshot, before warmup\n");
    report.push_str("NOTE=the five stage proxies are independent measurements; their sum is NOT an additive breakdown of `full`\n");
    report.push_str(&normalize.line("normalize"));
    report.push_str(&compile.line("compile"));
    report.push_str(&retrieval.line("retrieval"));
    report.push_str(&constraints.line("constraints"));
    report.push_str(&ranking.line("ranking"));
    report.push_str(&serialization.line("serialize"));
    report.push_str(&full_search.line("full"));
    report.push_str(&cold.line("cold_full_first4"));
    report.push_str(&format!(
        "full_zero_results={zero_results}/{}\tfull_constraint_violations={violations}/{checked}\n",
        queries.len()
    ));
    report.push_str("\nRAW STAGE ROWS\n");
    for line in &raw_lines {
        report.push_str(line);
        report.push('\n');
    }
    product_ids
}

// ---------------------------------------------------------------- in-process concurrency

fn concurrency_phase(
    engine: &SearchEngine,
    queries: &[String],
    threads: usize,
    label: &str,
    report: &mut String,
) -> f64 {
    let results: Mutex<Vec<f64>> = Mutex::new(Vec::with_capacity(queries.len()));
    let panics = AtomicUsize::new(0);
    let chunk_size = queries.len().div_ceil(threads);
    std::thread::scope(|scope| {
        for chunk in queries.chunks(chunk_size.max(1)) {
            let results = &results;
            let panics = &panics;
            scope.spawn(move || {
                for query in chunk {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let started = Instant::now();
                        let _hits = engine.search_diverse_ranked(query, Context::default(), 10, 1);
                        started.elapsed().as_secs_f64() * 1000.0
                    }));
                    match result {
                        Ok(ms) => results.lock().expect("results lock").push(ms),
                        Err(_) => {
                            panics.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            });
        }
    });
    let mut latencies = results.into_inner().expect("results inner");
    latencies.sort_by(f64::total_cmp);
    report.push_str(&format!(
        "inproc_phase={label}\tthreads={threads}\tn={}\tp50_ms={:.4}\tp95_ms={:.4}\tp99_ms={:.4}\tmax_ms={:.4}\tp95_target_ms=100.0\tp95_pass={}\tpanics={}\n",
        latencies.len(),
        percentile(&latencies, 0.50),
        percentile(&latencies, 0.95),
        percentile(&latencies, 0.99),
        latencies.last().copied().unwrap_or(0.0),
        percentile(&latencies, 0.95) <= 100.0,
        panics.load(Ordering::Relaxed),
    ));
    percentile(&latencies, 0.95)
}

// ---------------------------------------------------------------- HTTP

fn url_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[derive(Clone, Copy)]
struct HttpSample {
    ms: f64,
    ok: bool,
    answered: bool,
}

fn http_get(port: u16, path: &str) -> Option<HttpSample> {
    let started = Instant::now();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(15)))
        .ok()?;
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).ok()?;
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    let head = String::from_utf8_lossy(&response[..response.len().min(64)]);
    let text = String::from_utf8_lossy(&response);
    let count = text
        .split_once("\"count\":")
        .and_then(|(_, tail)| {
            tail.trim_start()
                .split(|ch: char| !ch.is_ascii_digit())
                .next()
        })
        .and_then(|digits| digits.parse::<usize>().ok())
        .unwrap_or(0);
    let answered =
        count > 0 || text.contains("\"suggestions\":[") || text.contains("\"related\":[");
    Some(HttpSample {
        ms,
        ok: head.starts_with("HTTP/1.1 200"),
        answered,
    })
}

struct ServerGuard(Child);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn http_phase(
    feed_path: &Path,
    index_dir: &Path,
    snapshot: &Path,
    queries: &[String],
    product_ids: &[u64],
    report: &mut String,
) {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf));
    let server = exe_dir.as_ref().and_then(|dir| {
        let mut candidates = vec![dir.join("softline_server")];
        if let Some(parent) = dir.parent() {
            candidates.push(parent.join("softline_server"));
        }
        candidates.into_iter().find(|path| path.exists())
    });
    let Some(server) = server else {
        report.push_str("HTTP_STATUS=NOT RUN reason=server_binary_missing (run: cargo build --release --example softline_server)\n");
        return;
    };
    let server_index = index_dir.join("server-index");
    fs::create_dir_all(&server_index).expect("create server index dir");
    let server_snapshot = server_index.join("index.earidx");
    fs::copy(snapshot, &server_snapshot).expect("copy snapshot for server");
    let snapshot_modified = fs::metadata(&server_snapshot)
        .and_then(|m| m.modified())
        .ok();

    let listener = match TcpListener::bind(("127.0.0.1", 0)) {
        Ok(listener) => listener,
        Err(error) => {
            report.push_str(&format!(
                "HTTP_STATUS=NOT RUN reason=bind_failed error={error}\n"
            ));
            return;
        }
    };
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    let child = Command::new(&server)
        .arg(&server_index)
        .arg(feed_path)
        .env("EAR_UI_PORT", port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(child) = child else {
        report.push_str("HTTP_STATUS=NOT RUN reason=spawn_failed\n");
        return;
    };
    let mut guard = ServerGuard(child);
    let mut ready = false;
    for _ in 0..600 {
        if let Some(sample) = http_get(port, "/health") {
            if sample.ok {
                ready = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if !ready {
        report.push_str("HTTP_STATUS=NOT RUN reason=health_timeout\n");
        return;
    }
    let rebuilt = fs::metadata(&server_snapshot)
        .and_then(|m| m.modified())
        .ok()
        .zip(snapshot_modified)
        .map(|(after, before)| after != before)
        .unwrap_or(true);
    report.push_str(&format!(
        "HTTP_STATUS=RUN server={} server_path=target/release/examples/softline_server port={port} snapshot_rebuilt_by_server={rebuilt}\n",
        server.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
    ));

    let make_urls = |kind: &str| -> Vec<String> {
        queries
            .iter()
            .enumerate()
            .map(|(number, query)| {
                let encoded = url_encode(query);
                match kind {
                    "suggest" => format!("/suggest?q={encoded}"),
                    "partial" => format!("/search?q={encoded}&partial=1"),
                    "full" => format!("/search?q={encoded}"),
                    "filtering" => {
                        format!("/search?q={encoded}&available=1&max=100000&sort=price_asc")
                    }
                    "recommendations" => {
                        let id = product_ids
                            .get(number % product_ids.len().max(1))
                            .copied()
                            .unwrap_or(0);
                        format!("/product?id={id}")
                    }
                    _ => unreachable!(),
                }
            })
            .collect()
    };
    let kinds = ["suggest", "partial", "full", "filtering", "recommendations"];
    let mut urls_by_kind: HashMap<&str, Vec<String>> = HashMap::new();
    for kind in kinds {
        urls_by_kind.insert(kind, make_urls(kind));
    }

    // Холодные одиночные запросы до прогрева.
    report.push_str("\nHTTP COLD (single first request per endpoint, before warmup)\n");
    for kind in kinds {
        let path = &urls_by_kind[kind][0];
        match http_get(port, path) {
            Some(sample) => report.push_str(&format!(
                "http_cold\tendpoint={kind}\tstatus200={}\tms={:.4}\n",
                u8::from(sample.ok),
                sample.ms
            )),
            None => report.push_str(&format!("http_cold\tendpoint={kind}\tNOT RUN\n")),
        }
    }

    for query in queries.iter().take(16) {
        let encoded = url_encode(query);
        let _ = http_get(port, &format!("/suggest?q={encoded}"));
        let _ = http_get(port, &format!("/search?q={encoded}&partial=1"));
        let _ = http_get(port, &format!("/search?q={encoded}"));
    }
    report.push_str("http_warmup_requests=48 (16 queries x suggest/partial/full)\n");

    report.push_str("\nHTTP WARM PHASES (identical fixed query set in every phase)\n");
    report.push_str("endpoint\tthreads\trequests\tanswered\tstatus200\tp50_ms\tp95_ms\tp99_ms\tmax_ms\tp95_target_ms\tp95_pass\n");
    let mut http_p95: Vec<(&str, f64)> = Vec::new();
    for kind in kinds {
        let urls = &urls_by_kind[kind];
        // Рекомендации зависят от фиксированного id товара, поэтому запрос
        // один и тот же; повторяем его столько раз, сколько запросов в наборе.
        for threads in [1usize, 2, 4, 8] {
            let results: Mutex<Vec<HttpSample>> = Mutex::new(Vec::with_capacity(urls.len()));
            let chunk_size = urls.len().div_ceil(threads);
            std::thread::scope(|scope| {
                for chunk in urls.chunks(chunk_size.max(1)) {
                    let results = &results;
                    scope.spawn(move || {
                        for path in chunk {
                            if let Some(sample) = http_get(port, path) {
                                results.lock().expect("http lock").push(sample);
                            }
                        }
                    });
                }
            });
            let samples = results.into_inner().expect("http inner");
            let mut latencies: Vec<f64> = samples.iter().map(|sample| sample.ms).collect();
            latencies.sort_by(f64::total_cmp);
            let answered = samples.iter().filter(|sample| sample.answered).count();
            let ok = samples.iter().filter(|sample| sample.ok).count();
            let p95 = percentile(&latencies, 0.95);
            let target = if kind == "suggest" { 30.0 } else { 100.0 };
            report.push_str(&format!(
                "{kind}\t{threads}\t{}\t{answered}\t{ok}\t{:.4}\t{p95:.4}\t{:.4}\t{:.4}\t{target:.1}\t{}\n",
                urls.len(),
                percentile(&latencies, 0.50),
                percentile(&latencies, 0.99),
                latencies.last().copied().unwrap_or(0.0),
                p95 <= target,
            ));
            http_p95.push((kind, p95));
        }
    }
    report.push_str("\nHTTP TARGETS (worst p95 across 1/2/4/8 threads)\n");
    for (kind, target) in [("suggest", 30.0f64), ("full", 100.0), ("partial", 100.0)] {
        let worst = http_p95
            .iter()
            .filter(|(name, _)| *name == kind)
            .map(|(_, value)| *value)
            .fold(0.0f64, f64::max);
        report.push_str(&format!(
            "HTTP_TARGET\t{kind}_p95<={target:.0}ms\tworst_ms={worst:.4}\tpass={}\n",
            worst <= target
        ));
    }
    let exit = guard.0.try_wait().ok().flatten();
    report.push_str(&format!(
        "http_server_exit={}\n",
        exit.map(|status| status.to_string())
            .unwrap_or_else(|| "still-running(killed-by-guard)".to_string())
    ));
}

// ---------------------------------------------------------------- main

fn main() {
    let feed_path = std::env::args()
        .nth(1)
        .expect("usage: profile_stages <feed> [index_dir] [out.txt]");
    let index_dir = PathBuf::from(std::env::args().nth(2).unwrap_or_else(|| {
        std::env::temp_dir()
            .join("ear-profile-stages-index")
            .to_string_lossy()
            .into_owned()
    }));
    let output_path = PathBuf::from(
        std::env::args()
            .nth(3)
            .unwrap_or_else(|| "research/results/profile-stages.txt".to_string()),
    );
    let feed = Path::new(&feed_path);
    let total_started = Instant::now();
    let feed_sha = sha256_file(feed);
    let (queries, dataset_shas) = load_fixed_queries();

    let import_started = Instant::now();
    let imported = softline::import_feed(feed).expect("feed import failed");
    let import_ms = import_started.elapsed().as_millis();
    fs::create_dir_all(&index_dir).expect("create index dir");
    let snapshot = index_dir.join("ear.idx");
    let build_started = Instant::now();
    let engine = SearchEngine::open_or_build(&snapshot, imported.documents).expect("engine");
    let build_ms = build_started.elapsed().as_millis();

    let mut report = String::new();
    report.push_str("EAR SEARCH — STAGE AND HTTP PROFILING (real measurements only)\n");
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
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    for sha in &dataset_shas {
        report.push_str(&format!("dataset_sha256={sha}\n"));
    }
    report.push_str(&format!(
        "workload=fixed identical query set: every 3rd query of the merged 286-query list (expert 115 then blind 171), n={}; thread_phases=1,2,4,8; no generated queries; no weight training\n",
        queries.len()
    ));
    report.push_str(&format!(
        "manifest_match={} docs={} offers={} available={} zero_price={} groups={}\n",
        imported.stats.offers == 136_040
            && imported.stats.available == 44_601
            && imported.stats.zero_price == 80_269
            && imported.stats.groups == 4_413,
        engine.index().doc_count(),
        imported.stats.offers,
        imported.stats.available,
        imported.stats.zero_price,
        imported.stats.groups,
    ));
    report.push_str(&format!(
        "timing_ms: import={import_ms} build_or_load={build_ms}\n"
    ));
    report.push_str("commands=cargo build --release --example softline_server --example profile_stages; cargo run --release --example profile_stages -- <feed> <index_dir> <out.txt>\n");
    report.push_str("execution=all phases sequential; index built once; HTTP phases run after in-process phases\n");

    let product_ids = stage_measurement(&engine, &queries, &mut report);
    let mut inproc_p95 = Vec::new();
    for threads in [1usize, 2, 4, 8] {
        inproc_p95.push(concurrency_phase(
            &engine,
            &queries,
            threads,
            "full_search",
            &mut report,
        ));
    }
    report.push_str(&format!(
        "INPROC_TARGET\tfull_search_p95<=100ms\tworst_ms={:.4}\tpass={}\n",
        inproc_p95.iter().copied().fold(0.0f64, f64::max),
        inproc_p95.iter().all(|value| *value <= 100.0),
    ));

    // Сервер должен быть остановлен до удаления временного индекса.
    drop(engine);
    http_phase(
        feed,
        &index_dir,
        &snapshot,
        &queries,
        &product_ids,
        &mut report,
    );

    report.push_str("\nLIMITATIONS\n");
    report.push_str("1. Stage timings are public-API proxies; they are not internal `src/` instrumentation and do not sum to the full-search latency.\n");
    report.push_str("2. Ranking proxy uses an empty IntentResolution::default(); production ranking uses intent-aware features. Treat it as an upper-bound proxy for feature computation only.\n");
    report.push_str("3. Serialization proxy is example-local JSON, not the server's card_json/facets/explanation serializer.\n");
    report.push_str("4. HTTP latency includes connection setup, server-side search/filter/explanation/analytics, response serialization and loopback transfer.\n");
    report.push_str("5. Queries are authored/derived from the catalogue, not real Softline user traffic; targets apply only to this fixed workload and concurrency.\n");
    report.push_str("6. Cold values are single first-request samples, not percentiles; warm percentiles come from the measured phases above.\n");
    report.push_str(&format!(
        "total_wall_ms={} output={}\n",
        total_started.elapsed().as_millis(),
        output_path.display()
    ));
    fs::write(&output_path, report).expect("write report");
    let _ = fs::remove_dir_all(&index_dir);
    println!("queries={} report={}", queries.len(), output_path.display());
    println!(
        "{}",
        fs::read_to_string(&output_path)
            .expect("rereport")
            .lines()
            .filter(|line| line.starts_with("full\t")
                || line.starts_with("http\t")
                || line.starts_with("http_phase")
                || line.starts_with("inproc_phase")
                || line.starts_with("normalize\t")
                || line.starts_with("retrieval\t"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}
