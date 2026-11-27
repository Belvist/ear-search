//! Реальный CPU-профиль блока 4 на синтетическом каталоге (НЕ реальный фид).
//!
//! Запуск:
//!   cargo run --release --example profile_block4
//!   EAR_PROFILE_ALLOC=1 EAR_PROFILE_QUERIES=200000 cargo run --release --example profile_block4
//!
//! Маркер PROFILE_READY печатается и сбрасывается сразу перед циклом запросов:
//! после него можно снять `sample <pid> 10 -file research/results/profile-sample.txt`.
//! Счётчик аллокаций включается отдельным прогоном, чтобы не искажать CPU-профиль
//! атомарными приращениями на каждой аллокации.

use ear_search::api::{SearchEngine, SearchFilters};
use ear_search::document::{AttributeValue, Document};
use ear_search::index::numeric::NumericRange;
use ear_search::language::Context;
use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write as _;
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

const SEED: u64 = 0xB10C_4EFA_2026_1127;
const DOCUMENTS: usize = 100_000;
const QUERIES_DEFAULT: usize = 1_000_000;
const QUERY_CAP: usize = 5_000_000;
const MIN_QUERY_WALL_SECS: f64 = 25.0;
const TOP_K: usize = 20;
const CATEGORIES: usize = 8;
const COMMON: &[&str] = &[
    "сервер",
    "память",
    "модуль",
    "система",
    "process",
    "memory",
    "device",
    "board",
];
const RARE_TERMS: usize = 120;
const BRANDS: &[&str] = &["Kingston", "Dell", "VMware", "Samsung", "HPE"];

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOC_CALLS: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

/// Оборачивает системный аллокатор; внешний флаг позволяет снимать CPU-профиль
/// без накладных расходов счётчика и отдельно считать аллокации.
struct CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = System.alloc(layout);
        if !pointer.is_null() && COUNTING.load(Ordering::Relaxed) {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_pointer = System.realloc(pointer, layout, new_size);
        if !new_pointer.is_null() && COUNTING.load(Ordering::Relaxed) {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        }
        new_pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        System.dealloc(pointer, layout);
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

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

    /// Скошенная частота: первые 8 терминов встречаются в 70% случаев.
    fn term(&mut self) -> String {
        if self.below(100) < 70 {
            COMMON[self.below(COMMON.len())].to_string()
        } else {
            format!("term{:03}", self.below(RARE_TERMS))
        }
    }
}

fn number(name: &str, value: f64, unit: &str) -> (String, AttributeValue) {
    (
        name.to_string(),
        AttributeValue::Number {
            value,
            unit: unit.to_string(),
        },
    )
}

fn text(name: &str, value: &str) -> (String, AttributeValue) {
    (name.to_string(), AttributeValue::Text(value.to_string()))
}

fn build_documents(count: usize) -> Vec<Document> {
    let mut rng = Rng(SEED);
    (0..count)
        .map(|id| {
            let brand = BRANDS[id % BRANDS.len()];
            let title = format!("{} {} {}", brand, rng.term(), rng.term());
            let sku = format!("{}-{}", brand, id % 64);
            let mut description = (0..8).map(|_| rng.term()).collect::<Vec<_>>().join(" ");
            if id % 50 == 0 {
                description.push_str(" сервак");
            }
            let mut attributes = vec![
                number("price", 1_000.0 + (id % 10_000) as f64, "RUB"),
                number("memory", [8.0, 16.0, 32.0, 64.0, 128.0][(id / 8) % 5], "ГБ"),
                number("power", 300.0 + ((id / 16) % 10) as f64 * 200.0, "Вт"),
                text("brand", brand),
            ];
            if id % 101 == 0 {
                attributes.push(text("alternative_to", "VMware"));
            }
            if id % 97 == 0 {
                attributes.push(text("compatible_with", "Dell"));
            }
            Document {
                id: id as u64,
                title,
                sku,
                description,
                category: format!("cat{}", id % CATEGORIES),
                attributes,
            }
        })
        .collect()
}

/// Пять запросов из research/results/block4-1m.txt: одиночный термин,
/// многословный, OR, отрицание и селективный фильтр через `search_intelligent_with`.
fn cases() -> Vec<(&'static str, &'static str, Option<SearchFilters>)> {
    vec![
        ("single_term", "сервер", None),
        ("multiword", "сервер память модуль", None),
        ("or_words", "сервер или память", None),
        ("negation", "сервер не Dell", None),
        (
            "filter_only",
            "до 3000",
            Some(SearchFilters {
                price: Some(NumericRange {
                    min: 1_000.0,
                    max: 1_100.0,
                }),
                categories: vec!["cat0".to_string()],
            }),
        ),
    ]
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn main() {
    let documents_count = env_usize("EAR_PROFILE_N", DOCUMENTS);
    assert!(documents_count > 0, "N must be positive");
    let queries = env_usize("EAR_PROFILE_QUERIES", QUERIES_DEFAULT);
    assert!(queries > 0, "query count must be positive");
    let count_allocations = std::env::var("EAR_PROFILE_ALLOC").as_deref() == Ok("1");

    let generation_start = Instant::now();
    let documents = build_documents(documents_count);
    let generation_ms = generation_start.elapsed().as_millis();

    let index_path = std::env::temp_dir().join(format!(
        "ear-search-profile-block4-{documents_count}-{}.idx",
        std::process::id()
    ));
    let build_start = Instant::now();
    let engine = SearchEngine::open_or_build(&index_path, documents).unwrap();
    let build_ms = build_start.elapsed().as_millis();

    let context = Context { price: true };
    let cases = cases();
    let mut header = String::new();
    writeln!(&mut header, "DATASET=synthetic NOT softline-feed").unwrap();
    writeln!(
        &mut header,
        "N={documents_count} seed={SEED} queries={queries} top_k={TOP_K} threads=1 layer=in-process"
    )
    .unwrap();
    writeln!(
        &mut header,
        "generation_ms={generation_ms} build_ms={build_ms} build_includes_snapshot_io=true"
    )
    .unwrap();
    writeln!(
        &mut header,
        "query_cases={} query_wall_min_secs={MIN_QUERY_WALL_SECS} query_cap={QUERY_CAP} count_allocations={count_allocations}",
        cases.len()
    )
    .unwrap();
    print!("{header}");
    use std::io::Write as _;
    std::io::stdout().flush().unwrap();
    println!("PROFILE_READY pid={}", std::process::id());
    std::io::stdout().flush().unwrap();

    if count_allocations {
        COUNTING.store(true, Ordering::Relaxed);
    }
    let calls_before = ALLOC_CALLS.load(Ordering::Relaxed);
    let bytes_before = ALLOC_BYTES.load(Ordering::Relaxed);

    let queries_start = Instant::now();
    let mut executed = 0usize;
    let per_case = queries / cases.len();
    for _ in 0..per_case {
        for (name, query, filters) in &cases {
            let hits = match filters {
                Some(filters) => engine.search_intelligent_with(query, context, filters, TOP_K),
                None => engine.search_intelligent(query, context),
            };
            black_box((*name, hits));
            executed += 1;
        }
    }
    // Страховка: если машина быстрее эталонной, цикл всё равно длится
    // не меньше MIN_QUERY_WALL_SECS, но не длиннее QUERY_CAP запросов.
    while queries_start.elapsed().as_secs_f64() < MIN_QUERY_WALL_SECS && executed < QUERY_CAP {
        for (name, query, filters) in &cases {
            let hits = match filters {
                Some(filters) => engine.search_intelligent_with(query, context, filters, TOP_K),
                None => engine.search_intelligent(query, context),
            };
            black_box((*name, hits));
            executed += 1;
            if executed >= QUERY_CAP {
                break;
            }
        }
    }
    let query_wall = queries_start.elapsed();
    let calls_after = ALLOC_CALLS.load(Ordering::Relaxed);
    let bytes_after = ALLOC_BYTES.load(Ordering::Relaxed);
    COUNTING.store(false, Ordering::Relaxed);

    let alloc_calls = calls_after.wrapping_sub(calls_before);
    let alloc_bytes = bytes_after.wrapping_sub(bytes_before);
    println!("query_wall_ms={}", query_wall.as_millis());
    println!("queries={executed}");
    println!(
        "qps={:.2}",
        executed as f64 / query_wall.as_secs_f64().max(1e-9)
    );
    if count_allocations {
        println!("alloc_enabled=1");
        println!("alloc_calls={alloc_calls}");
        println!("alloc_bytes={alloc_bytes}");
        println!(
            "allocs_per_query={:.2}",
            alloc_calls as f64 / executed as f64
        );
        println!(
            "bytes_per_query={:.2}",
            alloc_bytes as f64 / executed as f64
        );
        let mut report = String::new();
        writeln!(
            &mut report,
            "N={documents_count} seed={SEED} queries={executed}"
        )
        .unwrap();
        writeln!(&mut report, "alloc_calls={alloc_calls}").unwrap();
        writeln!(&mut report, "alloc_bytes={alloc_bytes}").unwrap();
        writeln!(
            &mut report,
            "allocs_per_query={:.2}",
            alloc_calls as f64 / executed as f64
        )
        .unwrap();
        writeln!(
            &mut report,
            "bytes_per_query={:.2}",
            alloc_bytes as f64 / executed as f64
        )
        .unwrap();
        let path = std::env::var("EAR_PROFILE_ALLOC_OUT")
            .unwrap_or_else(|_| "research/results/profile-alloc.txt".to_string());
        std::fs::write(&path, report).expect("allocation report must be written");
    } else {
        println!("alloc_enabled=0 (set EAR_PROFILE_ALLOC=1 for allocation counts)");
    }
    let _ = std::fs::remove_file(&index_path);
}
