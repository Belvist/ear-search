//! Воспроизводимый нагрузочный замер на СИНТЕТИЧЕСКОМ наборе.
//!
//! Запуск: cargo run --release --example bench_search_core
//! Это не измерение качества и не замена реальному фиду Softline.

use ear_search::api::SearchEngine;
use ear_search::document::{AttributeValue, Document};
use ear_search::execution::wand::search_wand;
use ear_search::index::Index;
use ear_search::language::Context;
use ear_search::optimizer::SearchMethod;
use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Instant;

const DOCUMENTS: usize = 10_000;
const QUERIES: usize = 500;
const TOP_K: usize = 10;
const SEED: u64 = 0x5EED_2026_1127;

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

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

fn percentile(sorted: &[u128], p: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((sorted.len() - 1) * p / 100).min(sorted.len() - 1);
    sorted[index] as f64
}

fn main() {
    let mut rng = Rng(SEED);
    let vocabulary: Vec<String> = (0..200).map(|index| format!("term{index}")).collect();
    let documents: Vec<Document> = (0..DOCUMENTS)
        .map(|id| {
            let title = (0..4)
                .map(|_| vocabulary[rng.below(vocabulary.len())].clone())
                .collect::<Vec<_>>()
                .join(" ");
            let description = (0..8)
                .map(|_| vocabulary[rng.below(vocabulary.len())].clone())
                .collect::<Vec<_>>()
                .join(" ");
            Document {
                id: id as u64,
                title,
                sku: format!("sku-{id}"),
                description,
                category: format!("cat{}", id % 16),
                attributes: vec![(
                    "price".to_string(),
                    AttributeValue::Number {
                        value: (id % 1000) as f64,
                        unit: "RUB".to_string(),
                    },
                )],
            }
        })
        .collect();

    let build_start = Instant::now();
    let index = Index::build(&documents);
    let build_micros = build_start.elapsed().as_micros();
    let bytes = index.to_bytes();
    let load_start = Instant::now();
    let restored = Index::from_bytes(&bytes).unwrap();
    let load_micros = load_start.elapsed().as_micros();
    assert_eq!(restored.doc_count(), DOCUMENTS);

    let queries: Vec<Vec<String>> = (0..QUERIES)
        .map(|_| {
            (0..1 + rng.below(3))
                .map(|_| vocabulary[rng.below(vocabulary.len())].clone())
                .collect()
        })
        .collect();

    let mut report = String::new();
    writeln!(
        &mut report,
        "# EAR Search Core — синтетический нагрузочный замер"
    )
    .unwrap();
    writeln!(&mut report, "DATASET=synthetic NOT softline-feed").unwrap();
    writeln!(
        &mut report,
        "seed={SEED} documents={DOCUMENTS} queries={QUERIES} top_k={TOP_K}"
    )
    .unwrap();
    writeln!(
        &mut report,
        "vocabulary={} threads=1 layer=in-process",
        vocabulary.len()
    )
    .unwrap();
    writeln!(
        &mut report,
        "build_us={build_micros} index_bytes={} load_us={load_micros}",
        bytes.len()
    )
    .unwrap();

    let engine = SearchEngine::open_or_build(
        &std::env::temp_dir().join(format!("ear-search-bench-{}.idx", std::process::id())),
        documents,
    )
    .unwrap();

    for method in [
        SearchMethod::Inverted,
        SearchMethod::TopK,
        SearchMethod::Wand,
    ] {
        let mut timings = Vec::with_capacity(QUERIES);
        let started = Instant::now();
        for terms in &queries {
            let query_start = Instant::now();
            let hits = match method {
                SearchMethod::Inverted => index.search_bm25f(terms),
                SearchMethod::TopK => index.search_top_k(terms, TOP_K),
                SearchMethod::Wand => search_wand(&index, terms, TOP_K),
            };
            black_box(hits);
            timings.push(query_start.elapsed().as_nanos());
        }
        let duration_ms = started.elapsed().as_millis();
        timings.sort_unstable();
        writeln!(
            &mut report,
            "method={method:?} p50_ns={:.0} p95_ns={:.0} p99_ns={:.0} total_ms={duration_ms}",
            percentile(&timings, 50),
            percentile(&timings, 95),
            percentile(&timings, 99)
        )
        .unwrap();
    }

    let api_started = Instant::now();
    for terms in &queries {
        black_box(engine.search(&terms.join(" "), Context::default()));
    }
    writeln!(
        &mut report,
        "method=AdaptiveAPI total_ms={}",
        api_started.elapsed().as_millis()
    )
    .unwrap();
    print!("{report}");
}
