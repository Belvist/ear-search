//! Quality gate на реальном каталоге Softline.
//!
//! Запуск: cargo run --release --example softline_quality -- <feed.xml> <index_dir>

#[path = "../adapters/softline/mod.rs"]
mod softline;

use ear_search::api::SearchEngine;
use ear_search::document::AttributeValue;
use ear_search::language::Context;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::Instant;

fn attr_text<'a>(doc: &'a ear_search::document::Document, key: &str) -> &'a str {
    doc.attributes
        .iter()
        .find(|(name, _)| name == key)
        .and_then(|(_, value)| match value {
            AttributeValue::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or("")
}

fn attr_price(doc: &ear_search::document::Document) -> String {
    doc.attributes
        .iter()
        .find(|(key, _)| key == "price")
        .map(|(_, value)| match value {
            AttributeValue::Number { value, .. } => format!("{value}"),
            AttributeValue::Text(text) => text.clone(),
        })
        .unwrap_or_else(|| "—".to_string())
}

fn main() {
    let feed = std::env::args()
        .nth(1)
        .expect("usage: softline_quality <feed> <index_dir>");
    let index_dir = PathBuf::from(std::env::args().nth(2).unwrap_or_else(|| {
        std::env::temp_dir()
            .join("ear-softline-index")
            .to_string_lossy()
            .to_string()
    }));
    let imported = softline::import_feed(std::path::Path::new(&feed)).expect("feed import failed");
    let snapshot = index_dir.join("ear.idx");
    let engine = SearchEngine::open_or_build(&snapshot, imported.documents).expect("engine");
    let id_to_index: HashMap<u64, usize> = engine
        .index()
        .doc_ids()
        .iter()
        .enumerate()
        .map(|(index, id)| (*id, index))
        .collect();

    let queries = [
        "сервер",
        "сервак",
        "сервре",
        "cthdth",
        "rack сервер",
        "сервер ddr5",
        "серверное по",
        "операционная система для сервера",
        "оперативка",
        "память для сервера",
        "сервер не depo",
        "сервер до 300к",
        "сервер без подписки",
        "SYS-621P-TRT",
        "антивирус для бизнеса",
        "замена vmware",
    ];
    let verified = imported.stats.offers == 136_040
        && imported.stats.available == 44_601
        && imported.stats.zero_price == 80_269;
    println!("DATASET=softline-local MANIFEST_MATCH={verified}");
    println!("queries={} top_k=4 max_per_group=1", queries.len());
    for query in queries {
        let started = Instant::now();
        let hits = engine.search_diverse_ranked(query, Context::default(), 4, 1);
        let latency_ms = started.elapsed().as_millis();
        let mut types = BTreeMap::new();
        println!("QUERY={query} hits={} latency_ms={latency_ms}", hits.len());
        for hit in &hits {
            let doc = &engine.documents()[id_to_index[&hit.doc_id]];
            let product_type = attr_text(doc, "product_type");
            *types.entry(product_type.to_string()).or_insert(0usize) += 1;
            println!(
                "  id={} title={} vendor={} sku={} price={} type={} score={:.4}",
                hit.doc_id,
                doc.title,
                attr_text(doc, "vendor"),
                attr_text(doc, "vendor_code"),
                attr_price(doc),
                product_type,
                hit.score
            );
        }
        println!("  TYPES={types:?}");
    }
}
