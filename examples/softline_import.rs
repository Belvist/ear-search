//! Импорт реального фида Softline в EAR Search.
//!
//! Запуск: cargo run --release --example softline_import -- <feed.xml> <index_dir>

#[path = "../adapters/softline/mod.rs"]
mod softline;

use ear_search::api::SearchEngine;
use ear_search::index::Index;
use std::path::PathBuf;
use std::time::Instant;

fn main() {
    let feed = std::env::args()
        .nth(1)
        .expect("usage: softline_import <feed> <index_dir>");
    let index_dir = PathBuf::from(std::env::args().nth(2).unwrap_or_else(|| {
        std::env::temp_dir()
            .join("ear-softline-index")
            .to_string_lossy()
            .to_string()
    }));
    std::fs::create_dir_all(&index_dir).expect("cannot create index dir");

    let started = Instant::now();
    let imported = softline::import_feed(std::path::Path::new(&feed)).expect("feed import failed");
    let import_ms = started.elapsed().as_millis();

    let build_started = Instant::now();
    let snapshot = index_dir.join("ear.idx");
    let engine =
        SearchEngine::open_or_build(&snapshot, imported.documents).expect("index build failed");
    let build_ms = build_started.elapsed().as_millis();

    let load_started = Instant::now();
    let bytes = std::fs::read(&snapshot).expect("read snapshot");
    let _reloaded = Index::from_bytes(&bytes).expect("load snapshot");
    let load_ms = load_started.elapsed().as_millis();

    let verified = imported.stats.offers == 136_040
        && imported.stats.available == 44_601
        && imported.stats.zero_price == 80_269
        && imported.stats.groups == 4_413;
    println!("DATASET=softline-local MANIFEST_MATCH={verified}");
    println!("feed={feed}");
    println!("import_ms={import_ms} build_ms={build_ms} load_attempt_ms={load_ms}");
    println!(
        "offers={} vendors={} categories={} available={} zero_price={} groups={} params={}",
        imported.stats.offers,
        imported.stats.vendors,
        imported.stats.categories,
        imported.stats.available,
        imported.stats.zero_price,
        imported.stats.groups,
        imported.stats.params
    );
    println!(
        "documents={} index_bytes={}",
        engine.index().doc_count(),
        std::fs::metadata(&snapshot).map(|m| m.len()).unwrap_or(0)
    );
}
