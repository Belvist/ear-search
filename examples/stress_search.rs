//! Blind/independent stress harness for EAR Search (std only).
//!
//! Запуск:
//!   cargo run --release --example stress_search -- \
//!       <feed.xml> [index_dir] [out.txt]
//!
//! Что делает:
//!   1. импортирует реальный фид через существующий адаптер `adapters/softline`;
//!   2. строит/открывает snapshot через `SearchEngine::open_or_build`;
//!   3. прогоняет >=1000 различных запросов (два набора + детерминированные
//!      комбинации) через реальный `search_diverse_ranked` в фазах с 1/2/4/8
//!      потоками, замеряя P50/P95/P99, ZRR, нарушения и паники;
//!   4. отдельно measurement реального локального HTTP API: поднимает
//!      существующий `examples/softline_server` на 127.0.0.1 и шлёт настоящие
//!      GET /search?q=... запросы. Если сервер недоступен — HTTP NOT RUN.
//!
//! Никакие числа не синтезируются: всё пишется из фактических замеров.
//! Фидя never copies or commits the feed.

#[path = "../adapters/softline/mod.rs"]
mod softline;

use ear_search::api::SearchEngine;
use ear_search::compiler::constraints::{document_satisfies, extract_constraints};
use ear_search::document::Document;
use ear_search::language::Context;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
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

// ---------------------------------------------------------------- tiny JSON query reader

/// Reads only `query` from each JSONL line; skips all other fields.
fn query_from_line(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    let key = b"query";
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
                                other => {
                                    if other < 0x80 {
                                        value.push(other as char)
                                    } else {
                                        let rest = std::str::from_utf8(&bytes[pos - 1..]).ok()?;
                                        let ch = rest.chars().next()?;
                                        value.push(ch);
                                        pos += ch.len_utf8() - 1;
                                    }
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
                    if name == std::str::from_utf8(key).unwrap_or("query") && !value.is_empty() {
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

fn load_queries(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap_or_else(|error| panic!("{path:?}: {error}"));
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .filter_map(query_from_line)
        .collect()
}

// ---------------------------------------------------------------- generated workload

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn generate_queries(documents: &[Document], count: usize) -> Vec<String> {
    let nouns = [
        "сканер штрихкодов",
        "ip камера",
        "наушники",
        "кресло офисное",
        "принтер",
        "дрель",
        "моноблок",
        "сетевое хранилище",
        " usb концентратор",
        "радиотелефон",
        "видеокарта",
        "блок питания",
        "картридж",
        "пластик для 3d принтера",
        "удаленный доступ",
        "спire xls",
        "нейросеть лика",
        "навигатор",
        "звуковая гарнитура",
        "чековый принтер",
        "вебкамера",
        "внешний диск",
        "панель видеодомофона",
        "гис конструктор",
        "фрезерный станок",
    ];
    let brands = [
        "canon",
        "hp",
        "makita",
        "logitech",
        "synology",
        "picaso",
        "asus",
        "paragon",
        "navitel",
        "tapo",
        "zebra",
        "digma",
        "buro",
        "adata",
        "apc",
        "qnap",
        "sennheiser",
        "tektonit",
        "altova",
        "redhelper",
        "msi",
        "samsung",
        "panasonic",
        "lenovo",
        "hikvision",
    ];
    let features = [
        "2d",
        "usb",
        "ip",
        "1tb",
        "500w",
        "wifi",
        "m2",
        "7.1",
        "c210",
        "2026",
        "a4",
        "2u",
        "32gb",
        "16gb",
        "ddr5",
        "hdmi",
        "1 год",
        "3 месяца",
        "до 10000",
        "до 50000",
        "до 2000",
        "до 150000",
        "без hp",
        "без asus",
        "без tp-link",
        "для дома",
        "для офиса",
        "с подпиской",
    ];
    // Real SKUs from the feed, sampled deterministically: keeps part of the
    // generated load answerable instead of making it all synthetic noise.
    let mut real_skus = Vec::new();
    if !documents.is_empty() {
        let step = (documents.len() / 400).max(1);
        for index in (0..documents.len()).step_by(step) {
            let sku = documents[index].sku.trim();
            if !sku.is_empty() {
                real_skus.push(sku.to_string());
            }
        }
    }
    let mut rng = Rng(0x424C_494E_4432_3000);
    let mut out = Vec::with_capacity(count);
    while out.len() < count {
        let pick = rng.next() % 11;
        let noun = nouns[(rng.next() as usize) % nouns.len()];
        let brand = brands[(rng.next() as usize) % brands.len()];
        let feature = features[(rng.next() as usize) % features.len()];
        let text = match pick {
            0 => format!("{noun} {brand}"),
            1 => format!("{noun} {feature}"),
            2 => format!("{brand} {noun} {feature}"),
            3 => format!("{noun} {feature} {brand}"),
            4 => format!("{noun} {brand} {feature}"),
            5 => format!("{noun} {feature} {feature}"),
            6 if !real_skus.is_empty() => {
                real_skus[(rng.next() as usize) % real_skus.len()].clone()
            }
            7 => format!("{} {}", noun, brand.to_uppercase()),
            8 => format!("{noun}{noun}"),
            9 => format!("{noun} {}", &brand[..brand.len().min(3)]),
            _ => format!("{noun} {feature} {}", brand.to_uppercase()),
        };
        if !text.trim().is_empty() {
            out.push(text);
        }
    }
    out
}

// ---------------------------------------------------------------- measurement

const TOP_K: usize = 10;
const MAX_PER_GROUP: usize = 1;
const WARMUP: usize = 64;

#[derive(Clone)]
struct Sample {
    query: String,
    ms: f64,
    hits: usize,
    violations: u64,
    checked: u64,
    panicked: bool,
}

struct Batch {
    phase: String,
    threads: usize,
    samples: Vec<Sample>,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((p * sorted.len() as f64).ceil() as usize).saturating_sub(1);
    sorted[index.min(sorted.len() - 1)]
}

fn run_phase(
    engine: &SearchEngine,
    documents: &[Document],
    id_to_index: &std::collections::HashMap<u64, usize>,
    queries: &[String],
    threads: usize,
    label: &str,
) -> Batch {
    let samples: Mutex<Vec<Sample>> = Mutex::new(Vec::with_capacity(queries.len()));
    let panics = AtomicU64::new(0);
    let chunk_size = queries.len().div_ceil(threads);
    std::thread::scope(|scope| {
        for chunk in queries.chunks(chunk_size.max(1)) {
            let samples = &samples;
            let panics = &panics;
            scope.spawn(move || {
                for query in chunk {
                    let started = Instant::now();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        engine.search_diverse_ranked(
                            query,
                            Context::default(),
                            TOP_K,
                            MAX_PER_GROUP,
                        )
                    }));
                    let ms = started.elapsed().as_secs_f64() * 1000.0;
                    match result {
                        Ok(hits) => {
                            let checks = extract_constraints(query);
                            let mut violations = 0u64;
                            let mut checked = 0u64;
                            for hit in hits.iter().take(TOP_K) {
                                if let Some(&index) = id_to_index.get(&hit.doc_id) {
                                    checked += 1;
                                    if !document_satisfies(&checks, &documents[index]) {
                                        violations += 1;
                                    }
                                }
                            }
                            samples.lock().expect("samples lock").push(Sample {
                                query: query.clone(),
                                ms,
                                hits: hits.len(),
                                violations,
                                checked,
                                panicked: false,
                            });
                        }
                        Err(_) => {
                            panics.fetch_add(1, Ordering::Relaxed);
                            samples.lock().expect("samples lock").push(Sample {
                                query: query.clone(),
                                ms,
                                hits: 0,
                                violations: 0,
                                checked: 0,
                                panicked: true,
                            });
                        }
                    }
                }
            });
        }
    });
    Batch {
        phase: label.to_string(),
        threads,
        samples: samples.into_inner().expect("samples inner"),
    }
}

fn format_batch(batch: &Batch, report: &mut String) {
    let mut latencies: Vec<f64> = batch
        .samples
        .iter()
        .filter(|sample| !sample.panicked)
        .map(|sample| sample.ms)
        .collect();
    latencies.sort_by(f64::total_cmp);
    let zero = batch
        .samples
        .iter()
        .filter(|sample| sample.hits == 0)
        .count();
    let panics = batch
        .samples
        .iter()
        .filter(|sample| sample.panicked)
        .count();
    let violations: u64 = batch.samples.iter().map(|sample| sample.violations).sum();
    let checked: u64 = batch.samples.iter().map(|sample| sample.checked).sum();
    let mean = if latencies.is_empty() {
        0.0
    } else {
        latencies.iter().sum::<f64>() / latencies.len() as f64
    };
    report.push_str(&format!(
        "phase={} threads={} queries={} p50_ms={:.4} p90_ms={:.4} p95_ms={:.4} p99_ms={:.4} max_ms={:.4} mean_ms={:.4} zrr={:.4} zero={} viol_items={} checked_items={} viol_rate={:.4} panics={}\n",
        batch.phase,
        batch.threads,
        batch.samples.len(),
        percentile(&latencies, 0.50),
        percentile(&latencies, 0.90),
        percentile(&latencies, 0.95),
        percentile(&latencies, 0.99),
        latencies.last().copied().unwrap_or(0.0),
        mean,
        if batch.samples.is_empty() { 0.0 } else { zero as f64 / batch.samples.len() as f64 },
        zero,
        violations,
        checked,
        if checked == 0 { 0.0 } else { violations as f64 / checked as f64 },
        panics,
    ));
    let mut slowest: Vec<&Sample> = batch.samples.iter().filter(|s| !s.panicked).collect();
    slowest.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    for sample in slowest.into_iter().take(5) {
        report.push_str(&format!(
            "slow\t{}\t{:.4}ms\thits={}\tviol={}\tquery={}\n",
            batch.phase, sample.ms, sample.hits, sample.violations, sample.query
        ));
    }
}

// ---------------------------------------------------------------- HTTP client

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

fn url_encode(query: &str) -> String {
    let mut out = String::new();
    for byte in query.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

struct ServerGuard(Child);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct HttpSample {
    ms: f64,
    ok: bool,
    zero: bool,
}

fn http_get(port: u16, query: &str, partial: bool) -> Option<HttpSample> {
    let started = Instant::now();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let request = format!(
        "GET /search?q={}&partial={} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
        url_encode(query),
        u8::from(partial)
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).ok()?;
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    let head = String::from_utf8_lossy(&response[..response.len().min(64)]);
    Some(HttpSample {
        ms,
        ok: head.starts_with("HTTP/1.1 200"),
        zero: response.windows(9).any(|window| window == b"\"count\":0"),
    })
}

fn http_run_phase(
    port: u16,
    chunk: &[String],
    threads: usize,
    partial: bool,
    label: &str,
    report: &mut String,
) {
    let results: Mutex<Vec<HttpSample>> = Mutex::new(Vec::with_capacity(chunk.len()));
    let part_size = chunk.len().div_ceil(threads);
    std::thread::scope(|scope| {
        for part in chunk.chunks(part_size.max(1)) {
            let results = &results;
            scope.spawn(move || {
                for query in part {
                    if let Some(sample) = http_get(port, query, partial) {
                        results.lock().expect("http lock").push(sample);
                    }
                }
            });
        }
    });
    let samples = results.into_inner().expect("http inner");
    let mut latencies: Vec<f64> = samples.iter().map(|sample| sample.ms).collect();
    latencies.sort_by(f64::total_cmp);
    let ok = samples.iter().filter(|sample| sample.ok).count();
    let zero = samples.iter().filter(|sample| sample.zero).count();
    report.push_str(&format!(
            "http_phase={label} requests={n} answered={a} status200={ok} p50_ms={p50:.4} p90_ms={p90:.4} p95_ms={p95:.4} p99_ms={p99:.4} max_ms={mx:.4} zero_results={zero} p95_target_ms=100.0 p95_pass={pass}\n",
            n = chunk.len(),
            pass = percentile(&latencies, 0.95) <= 100.0,
            a = samples.len(),
            ok = ok,
            p50 = percentile(&latencies, 0.50),
            p90 = percentile(&latencies, 0.90),
            p95 = percentile(&latencies, 0.95),
            p99 = percentile(&latencies, 0.99),
            mx = latencies.last().copied().unwrap_or(0.0),
            zero = zero,
        ));
}

fn http_phase(queries: &[String], dataset_total: usize, report: &mut String) {
    let server = std::env::current_exe()
        .expect("current exe")
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new("."))
        .join("examples/softline_server");
    // current_exe is .../target/release/examples/stress_search, so the
    // sibling is exactly examples/softline_server in the same directory.
    let server = if server.exists() {
        server
    } else {
        let sibling = std::env::current_exe()
            .expect("current exe")
            .parent()
            .expect("exe parent")
            .join("softline_server");
        sibling
    };
    if !server.exists() {
        report.push_str(&format!(
            "HTTP_STATUS=NOT RUN reason=server_binary_missing path={}\n",
            server.display()
        ));
        return;
    }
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
    report.push_str(&format!(
        "http_server_binary={}\nhttp_port={}\n",
        server.display(),
        port
    ));

    let feed = std::env::args().nth(1).expect("feed path");
    let index_dir = std::env::args().nth(2).unwrap_or_default();
    let child = Command::new(&server)
        .arg(&index_dir)
        .arg(&feed)
        .env("EAR_UI_PORT", port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let child = match child {
        Ok(child) => child,
        Err(error) => {
            report.push_str(&format!(
                "HTTP_STATUS=NOT RUN reason=spawn_failed error={error}\n"
            ));
            return;
        }
    };
    let mut guard = ServerGuard(child);
    let mut ready = false;
    for _ in 0..600 {
        if let Some(sample) = http_get(port, "ready", true) {
            if sample.ok {
                ready = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !ready {
        report.push_str("HTTP_STATUS=NOT RUN reason=health_timeout (server did not answer /search within 60s)\n");
        return;
    }
    report.push_str("HTTP_STATUS=RUN endpoint=/search?q=<query>&partial={0,1} protocol=HTTP/1.1 loopback=127.0.0.1\n");

    // Warm the server once, then measure mixed concurrency phases.
    for query in queries.iter().take(WARMUP) {
        let _ = http_get(port, query, true);
    }
    let phases = [(1usize, 0.25), (4usize, 0.25), (8usize, 0.50)];
    let mut http_offset = 0usize;
    for (index, (threads, share)) in phases.into_iter().enumerate() {
        let count = if index == phases.len() - 1 {
            queries.len() - http_offset
        } else {
            ((queries.len() as f64 * share) as usize).max(threads)
        };
        let chunk = &queries[http_offset..(http_offset + count).min(queries.len())];
        http_offset += count;
        http_run_phase(
            port,
            chunk,
            threads,
            true,
            &format!("threads-{threads}"),
            report,
        );
    }
    // Realistic subset: only the two authored datasets, no repeated-feature
    // generated combinations. This is a separate, comparable HTTP workload.
    http_run_phase(
        port,
        &queries[..dataset_total.min(queries.len())],
        4,
        true,
        "dataset-only-partial-t4",
        report,
    );
    http_run_phase(
        port,
        &queries[..dataset_total.min(queries.len())],
        4,
        false,
        "dataset-only-completed-t4",
        report,
    );
    report.push_str("http_p95_target_ms=100.0 note=see per-phase p95_pass flags above; verdict is computed from measured latencies\n");
    let exit = guard.0.try_wait().ok().flatten();
    report.push_str(&format!(
        "http_server_exit={} killed_after_measurement={}\n",
        exit.map(|status| status.to_string())
            .unwrap_or_else(|| "still-running(killed)".to_string()),
        guard.0.try_wait().ok().flatten().is_none()
    ));
}

// ---------------------------------------------------------------- main

fn main() {
    let feed_path = std::env::args()
        .nth(1)
        .expect("usage: stress_search <feed> [index_dir] [out.txt]");
    let index_dir = PathBuf::from(std::env::args().nth(2).unwrap_or_else(|| {
        std::env::temp_dir()
            .join("ear-stress-index")
            .to_string_lossy()
            .into_owned()
    }));
    let output_path = PathBuf::from(
        std::env::args()
            .nth(3)
            .unwrap_or_else(|| "research/results/stress-search.txt".to_string()),
    );
    let feed = Path::new(&feed_path);
    let total_started = Instant::now();

    let feed_sha = sha256_file(feed);
    let dataset_paths = [
        PathBuf::from("datasets/expert-queries.jsonl"),
        PathBuf::from("datasets/blind-queries.jsonl"),
    ];
    let mut dataset_shas = Vec::new();
    for path in &dataset_paths {
        dataset_shas.push(format!("{}={}", path.display(), sha256_file(path)));
    }

    let import_started = Instant::now();
    let imported = softline::import_feed(feed).expect("feed import failed");
    let import_ms = import_started.elapsed().as_millis();
    fs::create_dir_all(&index_dir).expect("create index dir");
    let snapshot = index_dir.join("ear.idx");
    let build_started = Instant::now();
    let engine = SearchEngine::open_or_build(&snapshot, imported.documents).expect("engine");
    let build_ms = build_started.elapsed().as_millis();
    let documents = engine.documents();
    let id_to_index: std::collections::HashMap<u64, usize> = engine
        .index()
        .doc_ids()
        .iter()
        .enumerate()
        .map(|(index, id)| (*id, index))
        .collect();

    let mut queries: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    let mut dataset_counts = Vec::new();
    for path in &dataset_paths {
        let loaded = load_queries(path);
        let mut added = 0usize;
        for query in loaded {
            if seen.insert(query.clone()) {
                queries.push(query);
                added += 1;
            }
        }
        dataset_counts.push(format!("{}={}", path.display(), added));
    }
    let dataset_total = queries.len();
    let generated = generate_queries(documents, 1200);
    let mut generated_added = 0usize;
    for query in generated {
        if seen.insert(query.clone()) {
            queries.push(query);
            generated_added += 1;
        }
    }
    assert!(
        queries.len() >= 1000,
        "workload too small: {} queries",
        queries.len()
    );

    let mut report = String::new();
    report.push_str("EAR SEARCH — INDEPENDENT STRESS / BLIND EVALUATION (raw measurements)\n");
    report.push_str("labels_source=feed-derived; user_history=NO; training_on_blind_set=NO\n");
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
        feed.display()
    ));
    for sha in &dataset_shas {
        report.push_str(&format!("dataset_sha256={sha}\n"));
    }
    for count in &dataset_counts {
        report.push_str(&format!("dataset_loaded={count}\n"));
    }
    report.push_str(&format!(
        "workload: dataset_queries={dataset_total} generated_queries={generated_added} unique_total={} k={TOP_K} max_per_group={MAX_PER_GROUP} seed=0x424C494E44323000\n",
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
        "timing_ms: feed_sha={} dataset_sha=included_total import={import_ms} build_or_load={build_ms}\n",
        total_started.elapsed().as_millis()
    ));

    report.push_str("\nBLIND DATASET CHECKS\n");
    let expert = load_queries(&dataset_paths[0]);
    let blind = load_queries(&dataset_paths[1]);
    let normalize = |value: &str| -> String {
        value
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || ch.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let mut overlap = 0usize;
    for left in &expert {
        for right in &blind {
            if normalize(left) == normalize(right) {
                overlap += 1;
            }
        }
    }
    report.push_str(&format!(
        "expert_queries={} blind_queries={} exact_string_overlap={} normalized_overlap={}\n",
        expert.len(),
        blind.len(),
        expert.iter().filter(|q| blind.contains(q)).count(),
        overlap,
    ));

    report.push_str("\nIN-PROCESS SEARCH (SearchEngine::search_diverse_ranked)\n");
    report.push_str("workload_partition=the four in-process phases partition the unique query list into consecutive 1/2/4/8-thread blocks; per-phase ZRR reflects that block only\n");
    for query in queries.iter().take(WARMUP) {
        let _ = engine.search_diverse_ranked(query, Context::default(), TOP_K, MAX_PER_GROUP);
    }
    report.push_str(&format!("warmup_queries={WARMUP}\n"));
    let mut batches = Vec::new();
    let mut offset = 0usize;
    for (index, (threads, share)) in [
        (1usize, 0.25),
        (2usize, 0.25),
        (4usize, 0.25),
        (8usize, 0.25),
    ]
    .into_iter()
    .enumerate()
    {
        let count = if index == 3 {
            queries.len() - offset
        } else {
            ((queries.len() as f64 * share) as usize).max(threads)
        };
        let end = (offset + count).min(queries.len());
        if offset >= end {
            break;
        }
        let label = format!("search-t{threads}");
        batches.push(run_phase(
            &engine,
            documents,
            &id_to_index,
            &queries[offset..end],
            threads,
            &label,
        ));
        offset = end;
    }
    let mut all_latencies: Vec<f64> = Vec::new();
    let mut all_zero = 0usize;
    let mut all_violations = 0u64;
    let mut all_checked = 0u64;
    let mut all_panics = 0usize;
    let mut all_samples = 0usize;
    for batch in &batches {
        format_batch(batch, &mut report);
        for sample in &batch.samples {
            all_samples += 1;
            if sample.panicked {
                all_panics += 1;
                continue;
            }
            all_latencies.push(sample.ms);
            all_zero += usize::from(sample.hits == 0);
            all_violations += sample.violations;
            all_checked += sample.checked;
        }
    }
    all_latencies.sort_by(f64::total_cmp);
    report.push_str(&format!(
        "search_total: measured={} panics={} p50_ms={:.4} p90_ms={:.4} p95_ms={:.4} p99_ms={:.4} max_ms={:.4} zrr={:.4} viol_items={} checked_items={} viol_rate={:.4}\n",
        all_latencies.len(),
        all_panics,
        percentile(&all_latencies, 0.50),
        percentile(&all_latencies, 0.90),
        percentile(&all_latencies, 0.95),
        percentile(&all_latencies, 0.99),
        all_latencies.last().copied().unwrap_or(0.0),
        if all_samples == 0 { 0.0 } else { all_zero as f64 / all_samples as f64 },
        all_violations,
        all_checked,
        if all_checked == 0 { 0.0 } else { all_violations as f64 / all_checked as f64 },
    ));
    report.push_str(&format!(
        "search_p95_target_ms=100.0 search_p95_pass={}\n",
        percentile(&all_latencies, 0.95) <= 100.0
    ));

    report.push_str("\nHTTP API (real local HTTP requests)\n");
    drop(engine);
    http_phase(&queries, dataset_total, &mut report);

    report.push_str("\nLIMITATIONS\n");
    report.push_str("1. In-process latency excludes JSON/HTTP/network layers; HTTP latency includes the server's search_response work (facets, explanation, suggestion for partial queries, analytics recording).\n");
    report.push_str("2. Queries are authored/derived from the catalogue plus deterministic combinations; they are NOT real Softline user traffic (none exists locally).\n");
    report.push_str("3. ZRR includes intentionally unanswerable generated combinations; it is a load characteristic, not a quality score.\n");
    report.push_str("4. Violations use compiler::constraints extracted from the raw query, checked on the top-10 of each system; EAR removes violating documents at retrieval, baselines in comparison.rs do not.\n");
    report.push_str("5. P95 targets are reported for the measured workload and concurrency only; no cross-workload speedup arithmetic is applied.\n");
    report.push_str(&format!(
        "total_wall_ms={} output={}\n",
        total_started.elapsed().as_millis(),
        output_path.display()
    ));

    fs::write(&output_path, report).expect("write report");
    // No leftover temporary index: everything here lives in the caller-supplied
    // temp directory, which is removed only after the HTTP server is gone.
    let _ = fs::remove_dir_all(&index_dir);
    println!(
        "queries={} dataset={} generated={} report={}",
        queries.len(),
        dataset_total,
        generated_added,
        output_path.display()
    );
}
