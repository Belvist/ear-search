//! Воспроизводимый синтетический нагрузочный замер блока 4.
//!
//! Запуск: cargo run --release --example bench_block4 -- 10000
//! Это проверка скорости реального API на синтетических данных, а не измерение
//! качества и не замена реальному фиду Softline.

use ear_search::api::{SearchEngine, SearchFilters};
use ear_search::document::{AttributeValue, Document};
use ear_search::index::numeric::NumericRange;
use ear_search::language::Context;
use std::fmt::Write as _;
use std::hint::black_box;
use std::time::Instant;

const SEED: u64 = 0xB10C_4EFA_2026_1127;
/// Ограниченное число повторов: 1M документов должны уложиться в ~10 минут.
/// Старый сценарий сохраняется по умолчанию (9 повторов, без разогрева),
/// чтобы результаты "до/после" были прямо сравнимы. Расширенный сценарий
/// включается переменными EAR_BENCH_REPEATS / EAR_BENCH_WARMUP.
fn bench_repeats() -> usize {
    std::env::var("EAR_BENCH_REPEATS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(9)
}

fn bench_warmup() -> usize {
    std::env::var("EAR_BENCH_WARMUP")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}
const TOP_K: usize = 20;
const CATEGORIES: usize = 8;
const BRANDS: &[&str] = &["Kingston", "Dell", "VMware", "Samsung", "HPE"];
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

fn percentile(sorted: &[u128], p: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((sorted.len() - 1) * p / 100).min(sorted.len() - 1);
    sorted[index] as f64
}

/// Пиковая резидентная память процесса. Возвращает None, если источник
/// недоступен: в этом случае в отчёте честно пишется `peak_rss=NOT_RUN`.
#[cfg(target_os = "linux")]
fn peak_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(value) = line.strip_prefix("VmHWM:") {
            return value
                .split_whitespace()
                .next()
                .and_then(|kilobytes| kilobytes.parse::<u64>().ok())
                .map(|kilobytes| kilobytes * 1024);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn peak_rss_bytes() -> Option<u64> {
    #[repr(C)]
    struct MachTimeValue {
        seconds: i32,
        microseconds: i32,
    }
    #[repr(C)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: MachTimeValue,
        system_time: MachTimeValue,
        policy: i32,
        suspend_count: i32,
    }
    extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(
            task_name: u32,
            flavor: i32,
            info: *mut MachTaskBasicInfo,
            count: *mut u32,
        ) -> i32;
    }
    const MACH_TASK_BASIC_INFO: i32 = 20;
    let mut info: MachTaskBasicInfo = unsafe { std::mem::zeroed() };
    let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / 4) as u32;
    let task = unsafe { mach_task_self() };
    let result = unsafe { task_info(task, MACH_TASK_BASIC_INFO, &mut info, &mut count) };
    if result == 0 {
        Some(info.resident_size_max)
    } else {
        None
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn peak_rss_bytes() -> Option<u64> {
    None
}

#[derive(Clone, Copy)]
enum Selectivity {
    Broad,
    Medium,
    Narrow,
}

impl Selectivity {
    fn as_str(self) -> &'static str {
        match self {
            Self::Broad => "broad",
            Self::Medium => "medium",
            Self::Narrow => "narrow",
        }
    }

    fn filters(self) -> Option<SearchFilters> {
        match self {
            Self::Broad => None,
            Self::Medium => Some(SearchFilters {
                price: Some(NumericRange {
                    min: 1_000.0,
                    max: 3_000.0,
                }),
                categories: Vec::new(),
            }),
            Self::Narrow => Some(SearchFilters {
                price: Some(NumericRange {
                    min: 1_000.0,
                    max: 1_100.0,
                }),
                categories: vec!["cat0".to_string()],
            }),
        }
    }
}

/// Жёсткие ограничения, которые можно проверить по самому документу.
#[derive(Clone, Copy)]
enum Check {
    None,
    PriceUpTo(f64),
    MemoryFrom(f64),
    NotBrand(&'static str),
}

impl Check {
    fn holds(self, document: &Document) -> bool {
        match self {
            Self::None => true,
            Self::PriceUpTo(limit) => document.attributes.iter().any(|(key, value)| {
                key == "price"
                    && matches!(value, AttributeValue::Number { value, .. } if *value <= limit)
            }),
            Self::MemoryFrom(limit) => document.attributes.iter().any(|(key, value)| {
                key == "memory"
                    && matches!(value, AttributeValue::Number { value, .. } if *value >= limit)
            }),
            Self::NotBrand(brand) => {
                let needle = brand.to_lowercase();
                !document.title.to_lowercase().contains(&needle)
                    && !document.sku.to_lowercase().contains(&needle)
            }
        }
    }
}

fn api_filters_hold(filters: &SearchFilters, document: &Document) -> bool {
    let price_ok = match filters.price {
        None => true,
        Some(range) => document.attributes.iter().any(|(key, value)| {
            key == "price"
                && matches!(value, AttributeValue::Number { value, .. } if range.contains(*value))
        }),
    };
    let category_ok =
        filters.categories.is_empty() || filters.categories.contains(&document.category);
    price_ok && category_ok
}

fn build_documents(count: usize) -> (Vec<Document>, u128) {
    let started = Instant::now();
    let mut rng = Rng(SEED);
    let documents = (0..count)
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
        .collect();
    (documents, started.elapsed().as_millis())
}

fn cases() -> Vec<(&'static str, String, Check)> {
    vec![
        ("single_term", "сервер".to_string(), Check::None),
        ("multiword", "сервер память модуль".to_string(), Check::None),
        (
            "negation",
            "сервер не Dell".to_string(),
            Check::NotBrand("Dell"),
        ),
        ("or_words", "сервер или память".to_string(), Check::None),
        (
            "price_filter",
            "сервер до 3000".to_string(),
            Check::PriceUpTo(3_000.0),
        ),
        (
            "attribute_filter",
            "модуль от 64 гб".to_string(),
            Check::MemoryFrom(64.0),
        ),
        ("typo_first_letter", "аервер".to_string(), Check::None),
        ("ambiguous_slang", "сервак".to_string(), Check::None),
        (
            "filter_only",
            "до 3000".to_string(),
            Check::PriceUpTo(3_000.0),
        ),
        (
            "relation_alternative",
            "аналог vmware".to_string(),
            Check::None,
        ),
        (
            "relation_compatible",
            "модуль для dell".to_string(),
            Check::None,
        ),
        ("or_numeric", "32 гб или 64 гб".to_string(), Check::None),
    ]
}

fn main() {
    let documents_count: usize = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(10_000);
    assert!(documents_count > 0, "N must be positive");

    let (documents, generation_ms) = build_documents(documents_count);
    let index_path = std::env::temp_dir().join(format!(
        "ear-search-bench-block4-{documents_count}-{}.idx",
        std::process::id()
    ));
    let build_started = Instant::now();
    let engine = SearchEngine::open_or_build(&index_path, documents).unwrap();
    let build_ms = build_started.elapsed().as_millis();
    let index_bytes = std::fs::metadata(&index_path)
        .expect("index snapshot must exist")
        .len();

    let context = Context { price: true };
    let levels = [Selectivity::Broad, Selectivity::Medium, Selectivity::Narrow];
    let cases = cases();
    let repeats = bench_repeats();
    let warmup = bench_warmup();
    let queries_total = cases.len() * levels.len() * repeats;
    let mut all_timings = Vec::with_capacity(queries_total);
    let mut global_ok = true;

    let mut report = String::new();
    writeln!(&mut report, "DATASET=synthetic NOT softline-feed").unwrap();
    writeln!(
        &mut report,
        "documents={documents_count} seed={SEED} threads=1 layer=in-process"
    )
    .unwrap();
    writeln!(
        &mut report,
        "generation_ms={generation_ms} build_ms={build_ms} build_includes_snapshot_io=true index_bytes={index_bytes}"
    )
    .unwrap();
    writeln!(
        &mut report,
        "queries_total={queries_total} queries_per_case={repeats} warmup_per_case={warmup} top_k={TOP_K} context.price=true levels=broad,medium,narrow percentile=nearest-rank repeats=identical-query p95_p99_identical_by_design=true cache=disabled"
    )
    .unwrap();
    writeln!(
        &mut report,
        "filters_checked=api_price_and_category+query_price_memory_negation qps_includes_filter_validation=true"
    )
    .unwrap();

    let queries_started = Instant::now();
    for (name, query, check) in &cases {
        for level in levels {
            let filters = level.filters();
            let api = if filters.is_some() {
                "search_intelligent_with"
            } else {
                "search_intelligent"
            };
            for _ in 0..warmup {
                let warmed = match &filters {
                    Some(filters) => engine.search_intelligent_with(query, context, filters, TOP_K),
                    None => engine.search_intelligent(query, context),
                };
                black_box(warmed);
            }
            let mut timings = Vec::with_capacity(repeats);
            let mut nonempty = 0usize;
            let mut filters_ok = true;
            for _ in 0..repeats {
                let started = Instant::now();
                let hits = match &filters {
                    Some(filters) => engine.search_intelligent_with(query, context, filters, TOP_K),
                    None => engine.search_intelligent(query, context),
                };
                let elapsed = started.elapsed().as_nanos();
                for hit in &hits {
                    let document = &engine.documents()[hit.doc_id as usize];
                    if let Some(filters) = &filters {
                        filters_ok &= api_filters_hold(filters, document);
                    }
                    filters_ok &= check.holds(document);
                }
                if !hits.is_empty() {
                    nonempty += 1;
                }
                timings.push(elapsed);
                black_box(hits);
            }
            all_timings.extend_from_slice(&timings);
            global_ok &= filters_ok;
            timings.sort_unstable();
            writeln!(
                &mut report,
                "workload={name} selectivity={} api={api} queries={} p50_ns={:.0} p95_ns={:.0} p99_ns={:.0} nonempty_queries={nonempty} checks_evaluated={} filters_never_violated={filters_ok}",
                level.as_str(),
                repeats,
                percentile(&timings, 50),
                percentile(&timings, 95),
                percentile(&timings, 99),
                filters.is_some() || !matches!(check, Check::None),
            )
            .unwrap();
        }
    }
    let query_wall = queries_started.elapsed();
    all_timings.sort_unstable();
    let qps = queries_total as f64 / query_wall.as_secs_f64().max(1e-9);
    writeln!(
        &mut report,
        "total_query_wall_ms={} qps={qps:.2} p50_ns={:.0} p95_ns={:.0} p99_ns={:.0} filters_never_violated={global_ok}",
        query_wall.as_millis(),
        percentile(&all_timings, 50),
        percentile(&all_timings, 95),
        percentile(&all_timings, 99),
    )
    .unwrap();
    match peak_rss_bytes() {
        Some(bytes) => writeln!(&mut report, "peak_rss_bytes={bytes}").unwrap(),
        None => writeln!(&mut report, "peak_rss=NOT_RUN").unwrap(),
    }
    print!("{report}");
    assert!(global_ok, "explicit filters must never be violated");
    let _ = std::fs::remove_file(&index_path);
}
