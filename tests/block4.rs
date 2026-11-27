use ear_search::api::SearchEngine;
use ear_search::compiler::ast::QueryExpr;
use ear_search::document::{AttributeValue, Document};
use ear_search::execution::eval::{ast_to_plan, evaluate_ast, evaluate_plan, ExecutionContext};
use ear_search::language::Context;
use ear_search::ranking::{evidence_score, explain, EvidenceFeatures, RankingWeights};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ear-search-b4-{name}-{}-{sequence}.idx",
        std::process::id()
    ))
}

fn doc(id: u64, title: &str, category: &str) -> Document {
    Document {
        id,
        title: title.to_string(),
        sku: format!("SKU-{id}"),
        description: String::new(),
        category: category.to_string(),
        attributes: vec![(
            "price".to_string(),
            AttributeValue::Number {
                value: 100.0,
                unit: "RUB".to_string(),
            },
        )],
    }
}

#[test]
fn nested_and_or_executes_recursively_not_as_flat_terms() {
    let path = scratch("ast");
    let documents = vec![
        doc(1, "A", " cat"),
        doc(2, "B", "cat"),
        doc(3, "C", "cat"),
        doc(4, "A B C", "cat"),
    ];
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    let ctx = ExecutionContext {
        index: engine.index(),
        attributes: engine.attribute_index(),
        relations: engine.relation_doc_index(),
        knowledge: engine.knowledge(),
    };
    let expr = QueryExpr::Or(vec![
        QueryExpr::And(vec![
            QueryExpr::Term("a".into()),
            QueryExpr::Term("b".into()),
        ]),
        QueryExpr::Term("c".into()),
    ]);
    let logical = evaluate_ast(&expr, &ctx).docs;
    let physical = evaluate_plan(&ast_to_plan(&expr), &ctx).docs;
    assert_eq!(logical, physical);
    assert!(
        logical.contains(&3),
        "A AND B must match doc id 4 (index 3)"
    );
    assert!(logical.contains(&2), "OR C must match doc id 3 (index 2)");
    assert!(!logical.contains(&0), "A alone must not match");
    assert!(!logical.contains(&1), "B alone must not match");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn and_with_absent_term_returns_nothing() {
    let path = scratch("absent");
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            doc(1, "Сервер HPE", "Серверы"),
            doc(2, "Сервер Dell", "Серверы"),
        ],
    )
    .unwrap();
    let hits = engine.search_intelligent("сервер zzzzunknown", Context::default());
    assert!(hits.is_empty(), "AND must not fall back to union: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn excluded_brand_present_only_in_title_is_removed() {
    let path = scratch("brand-title");
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            doc(1, "Dell PowerEdge сервер", "Серверы"),
            doc(2, "Сервер HPE", "Серверы"),
        ],
    )
    .unwrap();
    let hits = engine.search_intelligent("сервер не Dell", Context::default());
    assert!(hits.iter().all(|hit| hit.doc_id != 1), "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn relation_lookup_does_not_match_short_brand_substrings() {
    use ear_search::compiler::ast::RelationType;
    use ear_search::index::relation_doc::RelationDocIndex;
    let mut hpe = doc(1, "Модуль", "Память");
    hpe.attributes.push((
        "compatible_with".to_string(),
        AttributeValue::Text("HPE".to_string()),
    ));
    let index = RelationDocIndex::build(&[hpe]);
    assert!(!index
        .lookup(RelationType::Compatible, &["hp".to_string()])
        .contains(&0));
    assert!(index
        .lookup(RelationType::Compatible, &["hpe".to_string()])
        .contains(&0));
}

#[test]
fn evidence_ranking_is_explainable_and_integrated() {
    let path = scratch("evidence");
    let engine =
        SearchEngine::open_or_build(&path, vec![doc(1, "Сервер DDR5", "Серверы")]).unwrap();
    let hits = engine.search_evidence("сервер", Context::default(), 5);
    assert_eq!(hits.len(), 1);
    assert!(hits[0].score > 0.0);
    assert_eq!(hits[0].explanation.len(), 11);
    let sum: f32 = hits[0].explanation.iter().map(|(_, value)| *value).sum();
    let raw: f32 = RankingWeights::default()
        .as_slice()
        .iter()
        .zip(hits[0].features.as_slice().iter())
        .map(|(weight, feature)| weight * feature)
        .sum();
    assert!((sum - raw).abs() < 1e-5);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn ineligibility_forces_zero_final_score() {
    let features = EvidenceFeatures {
        bm25f: 100.0,
        ..Default::default()
    };
    assert_eq!(
        evidence_score(&features, &RankingWeights::default(), 0.0, 1.0),
        0.0
    );
    let explanation = explain(&features, &RankingWeights::default());
    assert_eq!(explanation.len(), 11);
}
