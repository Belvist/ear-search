//! Отдельный замер Evidence Ranking V1 на синтетическом каталоге.
//! Запуск: cargo run --release --example bench_evidence -- 10000

use ear_search::api::SearchEngine;
use ear_search::document::{AttributeValue, Document};
use ear_search::language::Context;
use std::hint::black_box;
use std::time::Instant;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }
}

fn main() {
    let count: usize = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_000);
    let mut rng = Rng(0xE7D4_2026_1127);
    let vocabulary: Vec<String> = (0..200).map(|index| format!("term{index}")).collect();
    let documents: Vec<Document> = (0..count)
        .map(|id| Document {
            id: id as u64,
            title: (0..4)
                .map(|_| vocabulary[(rng.next() as usize) % vocabulary.len()].clone())
                .collect::<Vec<_>>()
                .join(" "),
            sku: format!("SKU-{id}"),
            description: "сервер память модуль".to_string(),
            category: format!("cat{}", id % 16),
            attributes: vec![(
                "price".to_string(),
                AttributeValue::Number {
                    value: (id % 1000) as f64,
                    unit: "RUB".to_string(),
                },
            )],
        })
        .collect();
    let path = std::env::temp_dir().join(format!("ear-search-evidence-{}.idx", std::process::id()));
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    let queries: Vec<String> = (0..50)
        .map(|_| vocabulary[(rng.next() as usize) % vocabulary.len()].clone())
        .collect();
    let mut timings = Vec::new();
    for query in &queries {
        let started = Instant::now();
        let hits = engine.search_evidence(query, Context::default(), 20);
        timings.push(started.elapsed().as_nanos());
        black_box(hits);
    }
    timings.sort_unstable();
    let at = |p: usize| timings[((timings.len() - 1) * p / 100).min(timings.len() - 1)];
    println!("DATASET=synthetic NOT softline-feed");
    println!(
        "documents={count} queries={} threads=1 layer=in-process",
        queries.len()
    );
    println!(
        "api=search_evidence p50_ns={} p95_ns={} p99_ns={} explanation_features=11",
        at(50),
        at(95),
        at(99)
    );
    let _ = std::fs::remove_file(&path);
}
