//! Проверка масштаба на СИНТЕТИЧЕСКОМ наборе с разной частотой терминов.
//!
//! Запуск: cargo run --release --example scale_check -- 10000
//! Это проверка корректности и скорости алгоритмов, а не качества поиска.

use ear_search::api::{SearchEngine, SearchFilters};
use ear_search::document::{AttributeValue, Document};
use ear_search::index::numeric::NumericRange;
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

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    /// Редкие и частые термины: первые 10 слов встречаются чаще остальных.
    fn term(&mut self, vocabulary: &[String]) -> String {
        if self.below(100) < 70 {
            vocabulary[self.below(10)].clone()
        } else {
            vocabulary[10 + self.below(vocabulary.len() - 10)].clone()
        }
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
    let documents_count: usize = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_000);
    let mut rng = Rng(0x0005_CA1E_2026_1127);
    let vocabulary: Vec<String> = (0..200).map(|index| format!("term{index}")).collect();

    let started = Instant::now();
    let documents: Vec<Document> = (0..documents_count)
        .map(|id| {
            let title = (0..4)
                .map(|_| rng.term(&vocabulary))
                .collect::<Vec<_>>()
                .join(" ");
            let description = (0..5)
                .map(|_| rng.term(&vocabulary))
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
    let generation_ms = started.elapsed().as_millis();

    let build_started = Instant::now();
    let path = std::env::temp_dir().join(format!(
        "ear-search-scale-{documents_count}-{}.idx",
        std::process::id()
    ));
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    let build_ms = build_started.elapsed().as_millis();
    let index_bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);

    let queries: Vec<String> = (0..100).map(|_| rng.term(&vocabulary)).collect();
    let filters = SearchFilters {
        price: Some(NumericRange {
            min: 100.0,
            max: 120.0,
        }),
        categories: vec!["cat0".to_string()],
    };

    let mut timings = Vec::with_capacity(queries.len());
    let mut nonempty = 0usize;
    let mut filters_ok = true;
    for query in &queries {
        let query_started = Instant::now();
        let hits = engine.search_intelligent_with(query, Context::default(), &filters, 10);
        // Фильтры проверяются по документам: intel-путь обязан их соблюдать.
        let allowed = hits.iter().all(|hit| {
            let document = &engine.documents()[hit.doc_id as usize];
            document.category == "cat0"
                && document.attributes.iter().any(|(key, value)| {
                    key == "price"
                        && match value {
                            AttributeValue::Number { value, .. } => (100.0..=120.0).contains(value),
                            _ => false,
                        }
                })
        });
        if !allowed {
            let sample: Vec<_> = hits
                .iter()
                .take(3)
                .map(|hit| {
                    let document = &engine.documents()[hit.doc_id as usize];
                    format!("{} {:?}", document.category, document.attributes)
                })
                .collect();
            panic!("intelligent path violated explicit filters: {sample:?}");
        }
        timings.push(query_started.elapsed().as_nanos());
        if !hits.is_empty() {
            nonempty += 1;
        }
        filters_ok &= allowed;
        black_box(hits);
    }
    timings.sort_unstable();

    println!("DATASET=synthetic NOT softline-feed");
    println!("documents={documents_count} generation_ms={generation_ms} build_ms={build_ms} index_bytes={index_bytes}");
    println!(
        "queries={} filter=price[100,120] AND cat0 threads=1 layer=in-process",
        queries.len()
    );
    println!(
        "p50_ns={:.0} p95_ns={:.0} p99_ns={:.0} nonempty_queries={nonempty} filters_never_violated={filters_ok}",
        percentile(&timings, 50),
        percentile(&timings, 95),
        percentile(&timings, 99)
    );
    assert!(filters_ok, "explicit filters must never be violated");
    let _ = std::fs::remove_file(&path);
}
