use ear_search::api::{SearchEngine, SearchFilters};
use ear_search::compiler::ast::QueryExpr;
use ear_search::document::{AttributeValue, Document};
use ear_search::execution::eval::{ast_to_plan, evaluate_ast, evaluate_plan, ExecutionContext};
use ear_search::index::numeric::NumericRange;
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
fn or_inside_and_with_filter_keeps_all_branches() {
    let path = scratch("or-and-filter");
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            doc(1, "Сервер ddr5", "Серверы"),
            doc(2, "Память ddr5", "Память"),
            doc(3, "Сервер память ddr5", "Серверы"),
        ],
    )
    .unwrap();
    let hits = engine.search_intelligent("сервер или память до 300к", Context::default());
    let ids: Vec<u64> = hits.iter().map(|hit| hit.doc_id).collect();
    assert!(ids.contains(&1) && ids.contains(&2), "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn or_of_two_complements_intersects_exclusions() {
    use ear_search::execution::plan::PhysicalPlan;
    let path = scratch("or-two-not");
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            doc(1, "alpha", "cat"),
            doc(2, "beta", "cat"),
            doc(3, "gamma", "cat"),
        ],
    )
    .unwrap();
    let ctx = ExecutionContext {
        index: engine.index(),
        attributes: engine.attribute_index(),
        relations: engine.relation_doc_index(),
        knowledge: engine.knowledge(),
    };
    let plan = PhysicalPlan::Union(vec![
        PhysicalPlan::Exclude(Box::new(PhysicalPlan::PostingScan("alpha".to_string()))),
        PhysicalPlan::Exclude(Box::new(PhysicalPlan::PostingScan("beta".to_string()))),
    ]);
    let candidate = evaluate_plan(&plan, &ctx);
    assert!(candidate.excluded);
    assert!(
        candidate.docs.is_empty(),
        "¬alpha ∪ ¬beta must be all docs: {:?}",
        candidate.docs
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn difference_of_complements_uses_full_truth_table() {
    use ear_search::execution::plan::PhysicalPlan;
    let path = scratch("diff-complements");
    let engine =
        SearchEngine::open_or_build(&path, vec![doc(1, "alpha", "cat"), doc(2, "beta", "cat")])
            .unwrap();
    let ctx = ExecutionContext {
        index: engine.index(),
        attributes: engine.attribute_index(),
        relations: engine.relation_doc_index(),
        knowledge: engine.knowledge(),
    };
    let alpha = || PhysicalPlan::PostingScan("alpha".to_string());
    let beta = || PhysicalPlan::PostingScan("beta".to_string());
    let cases = vec![
        // (false,false): {alpha} \ {beta} = {alpha}
        (
            PhysicalPlan::Difference(Box::new(alpha()), Box::new(beta())),
            vec![0],
            false,
        ),
        // (true,false): (All\{alpha}) \ {beta} = All \ ({alpha} ∪ {beta})
        (
            PhysicalPlan::Difference(
                Box::new(PhysicalPlan::Exclude(Box::new(alpha()))),
                Box::new(beta()),
            ),
            vec![0, 1],
            true,
        ),
        // (false,true): {alpha} \ (All\{beta}) = {alpha} ∩ {beta} = ∅
        (
            PhysicalPlan::Difference(
                Box::new(alpha()),
                Box::new(PhysicalPlan::Exclude(Box::new(beta()))),
            ),
            vec![],
            false,
        ),
        // (true,true): (All\{alpha}) \ (All\{beta}) = {beta}
        (
            PhysicalPlan::Difference(
                Box::new(PhysicalPlan::Exclude(Box::new(alpha()))),
                Box::new(PhysicalPlan::Exclude(Box::new(beta()))),
            ),
            vec![1],
            false,
        ),
    ];
    for (plan, expected_docs, expected_excluded) in cases {
        let candidate = evaluate_plan(&plan, &ctx);
        assert_eq!(candidate.excluded, expected_excluded, "plan: {plan:?}");
        assert_eq!(candidate.docs, expected_docs, "plan: {plan:?}");
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn or_with_not_uses_lazy_complement() {
    let path = scratch("or-not");
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            doc(1, "alpha", "cat"),
            doc(2, "beta", "cat"),
            doc(3, "gamma", "cat"),
        ],
    )
    .unwrap();
    let ctx = ExecutionContext {
        index: engine.index(),
        attributes: engine.attribute_index(),
        relations: engine.relation_doc_index(),
        knowledge: engine.knowledge(),
    };
    let expr = QueryExpr::Or(vec![
        QueryExpr::Term("alpha".into()),
        QueryExpr::Not(Box::new(QueryExpr::Term("beta".into()))),
    ]);
    let candidate = evaluate_plan(&ast_to_plan(&expr), &ctx);
    assert!(candidate.excluded, "OR with NOT must stay a complement");
    assert_eq!(candidate.docs, vec![1]); // beta (index 1) minus alpha (index 0)
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn double_exclude_is_not_inverted() {
    use ear_search::execution::plan::PhysicalPlan;
    let path = scratch("double-exclude");
    let engine = SearchEngine::open_or_build(&path, vec![doc(1, "alpha", "cat")]).unwrap();
    let ctx = ExecutionContext {
        index: engine.index(),
        attributes: engine.attribute_index(),
        relations: engine.relation_doc_index(),
        knowledge: engine.knowledge(),
    };
    let plan = PhysicalPlan::Exclude(Box::new(PhysicalPlan::Exclude(Box::new(
        PhysicalPlan::PostingScan("alpha".to_string()),
    ))));
    let candidate = evaluate_plan(&plan, &ctx);
    assert!(!candidate.excluded);
    assert_eq!(candidate.docs, vec![0]);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn negation_only_with_impossible_filter_returns_nothing() {
    let path = scratch("not-filter");
    let engine =
        SearchEngine::open_or_build(&path, vec![doc(1, "alpha", "cat"), doc(2, "beta", "cat")])
            .unwrap();
    let filters = SearchFilters {
        price: Some(NumericRange {
            min: 1000.0,
            max: 2000.0,
        }),
        categories: Vec::new(),
    };
    let hits = engine.search_intelligent_with("не qqqq", Context::default(), &filters, 10);
    assert!(hits.is_empty(), "hard filter bypassed: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn multiple_negations_only_keep_all_remaining_docs() {
    let path = scratch("not-only");
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            doc(1, "alpha", "cat"),
            doc(2, "beta", "cat"),
            doc(3, "gamma", "cat"),
        ],
    )
    .unwrap();
    let hits = engine.search_intelligent("не qqqq не wwww", Context::default());
    assert_eq!(hits.len(), 3, "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn not_compiles_to_lazy_exclude() {
    use ear_search::execution::plan::PhysicalPlan;
    let plan = ast_to_plan(&QueryExpr::Not(Box::new(QueryExpr::Term("память".into()))));
    assert!(matches!(plan, PhysicalPlan::Exclude(_)));
}

#[test]
fn independent_reference_matches_physical_plan() {
    use ear_search::compiler::ast::{Constraint, Range};
    use ear_search::execution::reference::evaluate_reference;
    let path = scratch("reference");
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            doc(1, "Сервер DDR5", "Серверы"),
            doc(2, "Модуль памяти DDR5", "Память"),
            doc(3, "Сервер или память", "Серверы"),
        ],
    )
    .unwrap();
    let ctx = ExecutionContext {
        index: engine.index(),
        attributes: engine.attribute_index(),
        relations: engine.relation_doc_index(),
        knowledge: engine.knowledge(),
    };
    let expressions = vec![
        QueryExpr::Term("сервер".into()),
        QueryExpr::And(vec![
            QueryExpr::Term("сервер".into()),
            QueryExpr::Term("ddr5".into()),
        ]),
        QueryExpr::Or(vec![
            QueryExpr::Term("сервер".into()),
            QueryExpr::Term("память".into()),
        ]),
        QueryExpr::Not(Box::new(QueryExpr::Term("память".into()))),
        QueryExpr::Phrase(vec!["сервер".into(), "или".into(), "память".into()]),
        QueryExpr::Filter(Constraint::Category("Серверы".into())),
        QueryExpr::Filter(Constraint::AttributeRange(
            "price".into(),
            Range {
                min: 0.0,
                max: 300000.0,
            },
        )),
    ];
    for expr in expressions {
        let candidate = evaluate_plan(&ast_to_plan(&expr), &ctx);
        let doc_indices: Vec<u32> = if candidate.excluded {
            (0..engine.index().doc_count() as u32)
                .filter(|index| candidate.docs.binary_search(index).is_err())
                .collect()
        } else {
            candidate.docs
        };
        let physical: Vec<u64> = doc_indices
            .iter()
            .map(|&index| engine.index().doc_ids()[index as usize])
            .collect();
        let reference = evaluate_reference(&expr, engine.documents(), &[]);
        let mut physical = physical;
        physical.sort_unstable();
        assert_eq!(physical, reference, "expr: {expr:?}");
    }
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
