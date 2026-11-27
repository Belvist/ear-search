use ear_search::api::{SearchEngine, SearchFilters};
use ear_search::document::{AttributeValue, Document};
use ear_search::execution::wand::{search_wand, search_wand_allowed};
use ear_search::index::numeric::{CategoryIndex, NumericIndex, NumericRange};
use ear_search::index::reference::bm25f_brute_force;
use ear_search::index::Index;
use ear_search::language::Context;
use ear_search::optimizer::{choose_plan, SearchMethod};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ear-search-core-{name}-{}-{sequence}.idx",
        std::process::id()
    ))
}

fn document(id: u64, title: &str, description: &str, category: &str, price: f64) -> Document {
    Document {
        id,
        title: title.to_string(),
        sku: "sku-1".to_string(),
        description: description.to_string(),
        category: category.to_string(),
        attributes: vec![(
            "price".to_string(),
            AttributeValue::Number {
                value: price,
                unit: "RUB".to_string(),
            },
        )],
    }
}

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

#[test]
fn bm25f_optimized_matches_brute_force_and_snapshot() {
    let vocabulary = ["сервер", "ram", "windows", "ddr5", "gb", "64", "память"];
    let mut rng = Rng(0x1234_5678_9abc_def0);
    for _ in 0..120 {
        let documents: Vec<Document> = (0..1 + rng.below(10))
            .map(|index| {
                let title = (0..rng.below(5))
                    .map(|_| vocabulary[rng.below(vocabulary.len())])
                    .collect::<Vec<_>>()
                    .join(" ");
                let description = (0..rng.below(6))
                    .map(|_| vocabulary[rng.below(vocabulary.len())])
                    .collect::<Vec<_>>()
                    .join(" ");
                document(100 + index as u64, &title, &description, "Серверы", 100.0)
            })
            .collect();
        let terms: Vec<String> = (0..1 + rng.below(3))
            .map(|_| vocabulary[rng.below(vocabulary.len())].to_string())
            .collect();
        let index = Index::build(&documents);
        let expected = bm25f_brute_force(&index, &documents, &terms);
        assert_eq!(index.search_bm25f(&terms), expected, "terms: {terms:?}");
        let restored = Index::from_bytes(&index.to_bytes()).unwrap();
        assert_eq!(restored.search_bm25f(&terms), expected);
    }
}

#[test]
fn top_k_equals_full_search_truncated() {
    let documents: Vec<Document> = (0..40)
        .map(|index| {
            document(
                index,
                &format!("сервер ram {}", index % 7),
                "ddr5 gb память",
                "Серверы",
                100.0,
            )
        })
        .collect();
    let index = Index::build(&documents);
    let terms = vec!["сервер".to_string(), "ram".to_string(), "ddr5".to_string()];
    for k in [1, 3, 10, 100] {
        assert_eq!(
            index.search_top_k(&terms, k),
            index.search_bm25f(&terms)[..k.min(40)].to_vec()
        );
    }
}

#[test]
fn wand_matches_full_bm25f_on_random_documents() {
    let vocabulary = ["сервер", "ram", "windows", "ddr5", "gb", "64", "память"];
    let mut rng = Rng(0xfeed_face_cafe_babe);
    for _ in 0..80 {
        let documents: Vec<Document> = (0..1 + rng.below(130))
            .map(|index| {
                let title = (0..1 + rng.below(6))
                    .map(|_| vocabulary[rng.below(vocabulary.len())])
                    .collect::<Vec<_>>()
                    .join(" ");
                let description = (0..rng.below(8))
                    .map(|_| vocabulary[rng.below(vocabulary.len())])
                    .collect::<Vec<_>>()
                    .join(" ");
                document(1000 + index as u64, &title, &description, "Серверы", 100.0)
            })
            .collect();
        let terms: Vec<String> = (0..1 + rng.below(4))
            .map(|_| vocabulary[rng.below(vocabulary.len())].to_string())
            .collect();
        let index = Index::build(&documents);
        let k = 1 + rng.below(5);
        let expected: Vec<_> = bm25f_brute_force(&index, &documents, &terms)
            .into_iter()
            .take(k)
            .collect();
        assert_eq!(search_wand(&index, &terms, k), expected, "terms: {terms:?}");
    }
}

#[test]
fn field_weights_prefer_title_over_description() {
    let documents = vec![
        document(1, "Сервер", "sec", "Серверы", 10.0),
        document(2, "sec", "сервер в описании", "Прочее", 10.0),
    ];
    let path = scratch("fields");
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    assert_eq!(engine.search("сервер", Context::default())[0].doc_id, 1);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn numeric_and_category_filters_are_hard_constraints() {
    let documents = vec![
        document(1, "Сервер", "", "Серверы", 100.0),
        document(2, "Сервер", "", "Серверы", 900.0),
        document(3, "Сервер", "", "Память", 200.0),
    ];
    let price = NumericIndex::build(&documents, "price");
    let categories = CategoryIndex::build(&documents);
    assert_eq!(
        price.matches(&NumericRange {
            min: 0.0,
            max: 250.0
        }),
        vec![0, 2]
    );
    assert_eq!(categories.matches(&["Серверы".to_string()]), vec![0, 1]);

    let path = scratch("filters");
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    let filters = SearchFilters {
        price: Some(NumericRange {
            min: 0.0,
            max: 250.0,
        }),
        categories: vec!["Серверы".to_string()],
    };
    let hits = engine
        .search_with("сервер", Context::default(), &filters, 10)
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].doc_id, 1);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn filtered_wand_matches_filtered_brute_force() {
    let vocabulary = ["сервер", "ram", "windows", "ddr5", "gb", "64"];
    let mut rng = Rng(0xABCD_EF01_2345_6789);
    for _ in 0..60 {
        let documents: Vec<Document> = (0..1 + rng.below(90))
            .map(|index| {
                let title = (0..4)
                    .map(|_| vocabulary[rng.below(vocabulary.len())])
                    .collect::<Vec<_>>()
                    .join(" ");
                document(500 + index as u64, &title, "", "Серверы", 100.0)
            })
            .collect();
        let terms: Vec<String> = (0..1 + rng.below(3))
            .map(|_| vocabulary[rng.below(vocabulary.len())].to_string())
            .collect();
        let allowed: std::collections::HashSet<u32> = (0..documents.len() as u32)
            .filter(|_| rng.below(2) == 0)
            .collect();
        let index = Index::build(&documents);
        let expected: Vec<_> = index
            .search_bm25f_allowed(&terms, Some(&allowed))
            .into_iter()
            .take(5)
            .collect();
        assert_eq!(
            search_wand_allowed(&index, &terms, 5, Some(&allowed)),
            expected
        );
    }
}

#[test]
fn planner_chooses_method_explainably() {
    let documents: Vec<Document> = (0..1200)
        .map(|index| document(index, "сервер ram", "ddr5 gb", "Серверы", 100.0))
        .collect();
    let index = Index::build(&documents);
    let terms = vec!["сервер".to_string(), "ram".to_string()];
    assert_eq!(choose_plan(&index, &terms, 5).method, SearchMethod::Wand);
    assert_eq!(
        choose_plan(&index, &terms, 200).method,
        SearchMethod::Inverted
    );
    assert_eq!(
        choose_plan(&index, &["сервер".to_string()], 5).method,
        SearchMethod::TopK
    );
}

#[test]
fn dictionary_is_built_from_catalog_terms() {
    let documents = vec![document(1, "Монитор 27", "", "Мониторы", 10.0)];
    let path = scratch("dictionary");
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    assert!(engine.dictionary().contains("монитор"));
    assert!(engine.dictionary().len() > 4);
    let normalized =
        ear_search::language::normalize_with("мониторр", Context::default(), engine.dictionary());
    assert_eq!(normalized.canonical, "монитор");
    assert_eq!(engine.search("мониторр", Context::default())[0].doc_id, 1);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn wand_skips_to_later_blocks_with_higher_scores() {
    let mut documents: Vec<Document> = (0..130)
        .map(|index| {
            if index < 128 {
                document(100 + index, "общий", "α", "Серверы", 10.0)
            } else {
                document(100 + index, "α", "", "Серверы", 10.0)
            }
        })
        .collect();
    documents.sort_by_key(|item| item.id);
    let index = Index::build(&documents);
    let terms = vec!["α".to_string()];
    let wand = search_wand(&index, &terms, 1);
    let full = index.search_bm25f(&terms);
    assert_eq!(wand.len(), 1);
    assert_eq!(wand[0].doc_id, full[0].doc_id);
    assert!(wand[0].doc_id >= 228, "later block winner: {wand:?}");
}

#[test]
fn filters_are_applied_before_top_k_truncation() {
    let documents: Vec<Document> = (0..30)
        .map(|index| {
            let price = if index < 20 { 1000.0 } else { 100.0 };
            document(index, "Сервер", "", "Серверы", price)
        })
        .collect();
    let path = scratch("filters-topk");
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    let filters = SearchFilters {
        price: Some(NumericRange {
            min: 0.0,
            max: 500.0,
        }),
        categories: Vec::new(),
    };
    let hits = engine
        .search_with("сервер", Context::default(), &filters, 20)
        .hits;
    assert_eq!(hits.len(), 10, "allowed docs must not be lost: {hits:?}");
    assert!(hits.iter().all(|hit| hit.doc_id >= 20));
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn prefix_expansion_is_disabled_when_exact_term_exists() {
    let mut documents: Vec<Document> = (0..100)
        .map(|index| document(index, "люб общий", "", "Прочее", 10.0))
        .collect();
    let rare = (0..16)
        .map(|index| format!("люб{index}"))
        .collect::<Vec<_>>()
        .join(" ");
    documents.push(document(100, &rare, "", "Прочее", 10.0));
    let path = scratch("prefix-idf");
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    let hits = engine.search("люб", Context::default());
    assert!(hits[0].doc_id < 100, "exact term must win: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn dictionary_prefers_exact_length_bucket_over_neighbours() {
    let mut documents: Vec<Document> = (0..70)
        .map(|index| document(index, &format!("м{index:05}"), "", "Прочее", 10.0))
        .collect();
    documents.push(document(70, "монитор", "", "Мониторы", 10.0));
    let path = scratch("dictionary-buckets");
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    let normalized =
        ear_search::language::normalize_with("мониторр", Context::default(), engine.dictionary());
    assert_eq!(normalized.canonical, "монитор");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn exact_match_beats_prefix_only_document_with_adversarial_ids() {
    let documents = vec![
        document(1, "Любовь любить любимый люблю", "", "Прочее", 10.0),
        document(2, "Люб", "", "Прочее", 10.0),
    ];
    let path = scratch("exact-prefix");
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    let hits = engine.search("люб", Context::default());
    assert_eq!(hits[0].doc_id, 2, "exact term must win: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}
