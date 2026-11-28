use ear_search::api::{interpretation_weight, SearchEngine};
use ear_search::compiler::ast::{Constraint, QueryExpr, QueryInterpretation, RelationType};
use ear_search::document::{AttributeValue, Document};
use ear_search::language::Context;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ear-search-qi-{name}-{}-{sequence}.idx",
        std::process::id()
    ))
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

fn sample() -> Vec<Document> {
    vec![
        Document {
            id: 1,
            title: "Сервер DDR5 64 GB".to_string(),
            sku: "SRV-R760".to_string(),
            description: "серверное оборудование для 1с".to_string(),
            category: "Серверы".to_string(),
            attributes: vec![number("price", 250000.0, "RUB")],
        },
        Document {
            id: 2,
            title: "Оперативная память DDR5 64 ГБ".to_string(),
            sku: "RAM-64".to_string(),
            description: "модуль Kingston".to_string(),
            category: "Память".to_string(),
            attributes: vec![
                number("price", 30000.0, "RUB"),
                number("memory", 64.0, "ГБ"),
                text("compatible_with", "dell r760"),
            ],
        },
        Document {
            id: 3,
            title: "Windows Server".to_string(),
            sku: "WIN-PRO".to_string(),
            description: "лицензия без подписки".to_string(),
            category: "ПО".to_string(),
            attributes: vec![number("price", 100000.0, "RUB")],
        },
        Document {
            id: 4,
            title: "VMware vSphere".to_string(),
            sku: "VMW-VS".to_string(),
            description: "виртуализация".to_string(),
            category: "ПО".to_string(),
            attributes: vec![number("price", 200000.0, "RUB")],
        },
        Document {
            id: 5,
            title: "Совместимый аналог VMware".to_string(),
            sku: "ALT-VMW".to_string(),
            description: "альтернатива vmware".to_string(),
            category: "ПО".to_string(),
            attributes: vec![
                number("price", 150000.0, "RUB"),
                text("alternative_to", "vmware"),
            ],
        },
        Document {
            id: 6,
            title: "ИБП 1500 Вт".to_string(),
            sku: "UPS-1500".to_string(),
            description: "источник бесперебойного питания".to_string(),
            category: "Серверы".to_string(),
            attributes: vec![
                number("price", 50000.0, "RUB"),
                number("power", 1500.0, "Вт"),
            ],
        },
        Document {
            id: 7,
            title: "Альтернативная система".to_string(),
            sku: "ALT-2".to_string(),
            description: "проверенная замена".to_string(),
            category: "ПО".to_string(),
            attributes: vec![
                number("price", 120000.0, "RUB"),
                text("alternative_to", "VMware vSphere"),
            ],
        },
        Document {
            id: 8,
            title: "Ноут HPE".to_string(),
            sku: "HPE-1".to_string(),
            description: "ноутбук r760".to_string(),
            category: "Ноутбуки".to_string(),
            attributes: vec![number("price", 90000.0, "RUB")],
        },
        Document {
            id: 9,
            title: "Ноут Acer".to_string(),
            sku: "ACER-1".to_string(),
            description: "ноутбук acer".to_string(),
            category: "Ноутбуки".to_string(),
            attributes: vec![number("price", 80000.0, "RUB")],
        },
        Document {
            id: 10,
            title: "Модуль 32 ГБ".to_string(),
            sku: "MEM-32".to_string(),
            description: "память".to_string(),
            category: "Память".to_string(),
            attributes: vec![
                number("price", 1500.0, "RUB"),
                number("capacity", 32.0, "ГБ"),
            ],
        },
    ]
}

#[test]
fn ast_is_deterministic_and_supports_ambiguity() {
    let path = scratch("ast");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    let first = engine.compile("сервак под 1с до 300к без винды", Context::default());
    let second = engine.compile("сервак под 1с до 300к без винды", Context::default());
    assert_eq!(first, second);
    assert!(first.interpretations.len() >= 2);
    assert!(first
        .interpretations
        .iter()
        .any(|item| item.constraints.iter().any(
            |constraint| matches!(constraint, Constraint::AttributeRange(key, _) if key == "price")
        )));
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn explicit_price_constraint_is_never_violated() {
    let path = scratch("price");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    let hits = engine.search_intelligent("сервер до 300к", Context::default());
    assert!(!hits.is_empty());
    for hit in &hits {
        let document = &engine.documents()[hit.doc_id as usize];
        let price = document
            .attributes
            .iter()
            .find(|(key, _)| key == "price")
            .unwrap();
        assert!(
            matches!(price.1, AttributeValue::Number { value, .. } if value <= 300000.0),
            "hard constraint violated: {hit:?}"
        );
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn typo_in_first_letter_is_corrected() {
    let path = scratch("typo");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    let compiled = engine.compile("аервер", Context::default());
    assert!(compiled.interpretations.iter().any(|item| matches!(
        &item.expr,
        QueryExpr::Term(term) if term == "сервер"
    )));
    let hits = engine.search_intelligent("аервер", Context::default());
    assert_eq!(hits.first().map(|hit| hit.doc_id), Some(1));
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn technical_skus_are_not_destroyed() {
    let path = scratch("sku");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    let compiled = engine.compile("dell R760", Context::default());
    let debug = format!("{:?}", compiled);
    assert!(debug.to_lowercase().contains("r760"));
    assert_eq!(compiled.original, "dell R760");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn filter_only_query_is_supported() {
    let path = scratch("filter-only");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    let hits = engine.search_intelligent("от 1500 вт", Context::default());
    assert!(hits.iter().any(|hit| hit.doc_id == 6), "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn or_branches_are_not_intersected() {
    let path = scratch("or");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    let hits = engine.search_intelligent("ddr5 32 или 64 гб", Context::default());
    assert!(hits.iter().any(|hit| hit.doc_id == 2), "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn relation_queries_use_explicit_catalog_attributes() {
    let path = scratch("relation");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    let compiled = engine.compile("аналог vmware", Context::default());
    assert!(compiled.interpretations.iter().any(|item| matches!(
        &item.expr,
        QueryExpr::Relation(query) if query.relation == RelationType::Alternative
    )));
    let hits = engine.search_intelligent("аналог vmware", Context::default());
    assert!(hits.iter().any(|hit| hit.doc_id == 5), "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn capitalized_entity_names_are_searchable() {
    let path = scratch("capitalized");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    for query in ["Kingston", "KINGSTON", "DDR5", "HPE"] {
        let hits = engine.search_intelligent(query, Context::default());
        assert!(!hits.is_empty(), "query {query} returned no hits");
    }
    assert_eq!(
        engine.search_intelligent("Kingston", Context::default())[0].doc_id,
        2
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn explicit_negation_is_enforced() {
    let path = scratch("negation");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    let hits = engine.search_intelligent("ноут не r760", Context::default());
    assert!(hits.iter().all(|hit| hit.doc_id != 8), "hits: {hits:?}");
    let hits = engine.search_intelligent("ноут не acer", Context::default());
    assert!(hits.iter().all(|hit| hit.doc_id != 9), "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn relation_edges_find_documents_without_text_mentions() {
    let path = scratch("relation-edge");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    let hits = engine.search_intelligent("аналог vmware", Context::default());
    assert!(hits.iter().any(|hit| hit.doc_id == 7), "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn attribute_key_variants_and_currency_units_are_understood() {
    let path = scratch("units");
    let engine = SearchEngine::open_or_build(&path, sample()).unwrap();
    let memory = engine.search_intelligent("от 32 гб", Context::default());
    assert!(
        memory.iter().any(|hit| hit.doc_id == 10),
        "hits: {memory:?}"
    );
    let price = engine.search_intelligent("до 2000 руб", Context::default());
    assert!(price.iter().any(|hit| hit.doc_id == 10), "hits: {price:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn or_with_text_and_filter_keeps_filter_only_documents() {
    let path = scratch("or-filter");
    let mut documents = sample();
    documents.push(Document {
        id: 99,
        title: "Без текстового совпадения".to_string(),
        sku: "CHEAP-99".to_string(),
        description: String::new(),
        category: "Память".to_string(),
        attributes: vec![number("price", 1500.0, "RUB")],
    });
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    use ear_search::compiler::ast::{
        CompiledQuery, Constraint, QueryExpr, QueryInterpretation, Range,
    };
    let compiled = CompiledQuery {
        original: "ddr5 OR price<=2000".to_string(),
        interpretations: vec![QueryInterpretation {
            expr: QueryExpr::Or(vec![
                QueryExpr::Term("ddr5".to_string()),
                QueryExpr::Filter(Constraint::AttributeRange(
                    "price".to_string(),
                    Range {
                        min: 0.0,
                        max: 2000.0,
                    },
                )),
            ]),
            confidence: 1.0,
            cost: 0.0,
            constraints: Vec::new(),
        }],
    };
    let hits = engine.search_compiled(&compiled, 20);
    assert!(hits.iter().any(|hit| hit.doc_id == 99), "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn capitalized_exclusion_term_is_folded() {
    let path = scratch("not-case");
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            Document {
                id: 1,
                title: "ноутбук superfast".to_string(),
                sku: "N-1".to_string(),
                description: String::new(),
                category: "Прочее".to_string(),
                attributes: vec![number("price", 10.0, "RUB")],
            },
            Document {
                id: 2,
                title: "ноутбук slow".to_string(),
                sku: "N-2".to_string(),
                description: String::new(),
                category: "Прочее".to_string(),
                attributes: vec![number("price", 10.0, "RUB")],
            },
        ],
    )
    .unwrap();
    let hits = engine.search_intelligent("ноутбук не Superfast", Context::default());
    assert!(hits.iter().all(|hit| hit.doc_id != 1), "hits: {hits:?}");
    let hits = engine.search_intelligent("ноутбук не superFast", Context::default());
    assert!(hits.iter().all(|hit| hit.doc_id != 1), "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn entity_short_designator_is_findable() {
    let path = scratch("alias");
    let engine = SearchEngine::open_or_build(
        &path,
        vec![Document {
            id: 1,
            title: "SRV-1".to_string(),
            sku: "SRV-1".to_string(),
            description: String::new(),
            category: "Серверы".to_string(),
            attributes: vec![number("price", 10.0, "RUB")],
        }],
    )
    .unwrap();
    let hits = engine.search_intelligent("srv", Context::default());
    assert!(hits.iter().any(|hit| hit.doc_id == 1), "hits: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn diverse_search_limits_group_repetition() {
    let path = scratch("diversity");
    let mut documents = Vec::new();
    for index in 0..10 {
        let group = if index < 6 { "G1" } else { "G2" };
        documents.push(Document {
            id: index as u64 + 1,
            title: "Сервер".to_string(),
            sku: format!("SKU-{index}"),
            description: String::new(),
            category: "Серверы".to_string(),
            attributes: vec![
                number("price", 100.0, "RUB"),
                (
                    "group_id".to_string(),
                    AttributeValue::Text(group.to_string()),
                ),
            ],
        });
    }
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    let hits = engine.search_diverse("сервер", Context::default(), 4, 2);
    assert_eq!(hits.len(), 4);
    let mut groups = std::collections::HashMap::new();
    for hit in &hits {
        let document = &engine.documents()[hit.doc_id as usize - 1];
        let group = document
            .attributes
            .iter()
            .find(|(key, _)| key == "group_id")
            .map(|(_, value)| match value {
                AttributeValue::Text(text) => text.clone(),
                _ => String::new(),
            })
            .unwrap();
        *groups.entry(group).or_insert(0usize) += 1;
    }
    assert_eq!(groups.get("G1"), Some(&2));
    assert_eq!(groups.get("G2"), Some(&2));
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn diversity_groups_offers_without_group_id_by_title_and_vendor() {
    let path = scratch("diversity-nogroup");
    let documents: Vec<Document> = (0..4)
        .map(|index| Document {
            id: index as u64 + 1,
            title: "Сервер DEPO 3470S2A".to_string(),
            sku: format!("3470S2A_{index}"),
            description: String::new(),
            category: "Rack-серверы".to_string(),
            attributes: vec![
                number("price", 100.0, "RUB"),
                (
                    "vendor".to_string(),
                    AttributeValue::Text("DEPO".to_string()),
                ),
            ],
        })
        .collect();
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    let hits = engine.search_diverse("сервер", Context::default(), 4, 1);
    assert_eq!(hits.len(), 1, "identical offers must collapse: {hits:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn server_with_memory_modifier_remains_a_server() {
    let path = scratch("intent-modifier");
    let make = |id: u64, title: &str, kind: &str, category: &str| Document {
        id,
        title: title.to_string(),
        sku: format!("SKU-{id}"),
        description: String::new(),
        category: category.to_string(),
        attributes: vec![
            number("price", 1000.0, "RUB"),
            (
                "product_type".to_string(),
                AttributeValue::Text(kind.to_string()),
            ),
        ],
    };
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            make(1, "Сервер DDR5", "Hardware", "Rack-серверы"),
            make(2, "Сервер DDR5 память", "Component", "Память"),
            make(3, "Серверное ПО", "Software", "Серверное ПО"),
        ],
    )
    .unwrap();
    let hits = engine.search_diverse_ranked("сервер ddr5", Context::default(), 3, 1);
    assert_eq!(hits.len(), 1, "hits: {hits:?}");
    assert_eq!(hits[0].doc_id, 1);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn interpretation_cost_affects_its_weight() {
    let cheap = QueryInterpretation {
        expr: QueryExpr::Term("сервер".to_string()),
        confidence: 0.8,
        cost: 0.0,
        constraints: Vec::new(),
    };
    let expensive = QueryInterpretation {
        expr: QueryExpr::Term("сервер".to_string()),
        confidence: 0.8,
        cost: 0.5,
        constraints: Vec::new(),
    };
    assert!(interpretation_weight(&cheap) > interpretation_weight(&expensive));
}

#[test]
fn explicit_brand_is_a_hard_filter() {
    let path = scratch("brand-pref");
    let make = |id: u64, title: &str, vendor: &str| Document {
        id,
        title: title.to_string(),
        sku: format!("SKU-{id}"),
        description: String::new(),
        category: "Rack-серверы".to_string(),
        attributes: vec![
            number("price", 1000.0, "RUB"),
            (
                "vendor".to_string(),
                AttributeValue::Text(vendor.to_string()),
            ),
            (
                "product_type".to_string(),
                AttributeValue::Text("Hardware".to_string()),
            ),
        ],
    };
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            make(1, "Rack-сервер HPE", "HPE"),
            make(2, "Rack-сервер Dell", "Dell"),
        ],
    )
    .unwrap();
    let hits = engine.search_diverse_ranked("сервер Dell", Context::default(), 2, 10);
    assert_eq!(hits.first().map(|hit| hit.doc_id), Some(2));
    assert_eq!(
        hits.len(),
        1,
        "explicit brand must be enforced as a hard constraint"
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn fallback_candidates_obey_price_and_exclusion() {
    let path = scratch("fallback-constraints");
    let make = |id: u64, title: &str, price: f64, vendor: &str| Document {
        id,
        title: title.to_string(),
        sku: format!("SKU-{id}"),
        description: String::new(),
        category: "Rack-серверы".to_string(),
        attributes: vec![
            number("price", price, "RUB"),
            (
                "vendor".to_string(),
                AttributeValue::Text(vendor.to_string()),
            ),
            (
                "product_type".to_string(),
                AttributeValue::Text("Hardware".to_string()),
            ),
        ],
    };
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            make(1, "Rack-сервер Dell", 40000.0, "Dell"),
            make(2, "Rack-сервер HPE", 50000.0, "HPE"),
        ],
    )
    .unwrap();
    let cheap = engine.search_diverse_ranked("сервер до 40к", Context::default(), 10, 10);
    assert_eq!(
        cheap.iter().map(|hit| hit.doc_id).collect::<Vec<_>>(),
        vec![1]
    );
    let no_dell = engine.search_diverse_ranked("сервер не Dell", Context::default(), 10, 10);
    assert!(no_dell.iter().all(|hit| hit.doc_id != 1));
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn explicit_memory_type_rejects_ddr4_servers() {
    let path = scratch("ddr5-hard");
    let make = |id: u64, memory: &str| Document {
        id,
        title: format!("Rack-сервер DEPO {memory}"),
        sku: format!("SKU-{id}"),
        description: String::new(),
        category: "Rack-серверы".to_string(),
        attributes: vec![
            number("price", 1000.0, "RUB"),
            (
                "vendor".to_string(),
                AttributeValue::Text("DEPO".to_string()),
            ),
            (
                "product_type".to_string(),
                AttributeValue::Text("Hardware".to_string()),
            ),
            (
                "Тип памяти".to_string(),
                AttributeValue::Text(memory.to_string()),
            ),
        ],
    };
    let engine =
        SearchEngine::open_or_build(&path, vec![make(1, "DDR4"), make(2, "DDR5")]).unwrap();
    let hits = engine.search_diverse_ranked("сервер DDR5", Context::default(), 4, 10);
    assert_eq!(
        hits.iter().map(|hit| hit.doc_id).collect::<Vec<_>>(),
        vec![2]
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn all_violating_candidates_never_become_results() {
    let make = |id: u64, title: &str, price: f64, vendor: &str, memory: &str| Document {
        id,
        title: title.to_string(),
        sku: format!("SKU-{id}"),
        description: String::new(),
        category: "Rack-серверы".to_string(),
        attributes: vec![
            number("price", price, "RUB"),
            text("vendor", vendor),
            text("product_type", "Hardware"),
            text("Тип памяти", memory),
        ],
    };
    // Все серверы дороже 300к: жёсткая цена не должна «открывать» выдачу.
    let expensive = scratch("all-price-violations");
    let engine = SearchEngine::open_or_build(
        &expensive,
        vec![
            make(1, "Rack-сервер DEPO DDR4", 1_700_000.0, "DEPO", "DDR4"),
            make(2, "Rack-сервер HPE DDR4", 4_000_000.0, "HPE", "DDR4"),
        ],
    )
    .unwrap();
    assert!(
        engine
            .search_diverse_ranked("сервер до 300к", Context::default(), 4, 10)
            .is_empty(),
        "price violations leaked into primary results"
    );
    std::fs::remove_file(&expensive).unwrap();

    // Только DDR4-серверы на запрос DDR5.
    let ddr4 = scratch("all-memory-violations");
    let engine = SearchEngine::open_or_build(
        &ddr4,
        vec![make(3, "Rack-сервер DDR4", 1000.0, "DEPO", "DDR4")],
    )
    .unwrap();
    assert!(
        engine
            .search_diverse_ranked("сервер DDR5", Context::default(), 4, 10)
            .is_empty(),
        "DDR4 server leaked into DDR5 results"
    );
    std::fs::remove_file(&ddr4).unwrap();

    // Только исключённый бренд.
    let excluded = scratch("all-exclusion-violations");
    let engine = SearchEngine::open_or_build(
        &excluded,
        vec![make(4, "Rack-сервер DEPO DDR5", 1000.0, "DEPO", "DDR5")],
    )
    .unwrap();
    assert!(
        engine
            .search_diverse_ranked("сервер не depo", Context::default(), 4, 10)
            .is_empty(),
        "excluded brand leaked into results"
    );
    std::fs::remove_file(&excluded).unwrap();
}

/// Каталог в форме реального фида: путь категории и `product_type` важнее
/// точной фразы в заголовке.
fn recall_catalogue() -> Vec<Document> {
    vec![
        Document {
            id: 1,
            title: "Модуль памяти SODIMM DDR4 8 ГБ".to_string(),
            sku: "CT8G4SFD824A".to_string(),
            description: "память для ноутбука".to_string(),
            category: "Комплектующие / Оперативная память".to_string(),
            attributes: vec![
                text("product_type", "Component"),
                text(
                    "category_path",
                    "Комплектующие / Оперативная память / Для ноутбуков",
                ),
                text("Тип памяти", "DDR4"),
                text("Форм-фактор", "SODIMM"),
                text("vendor", "Crucial"),
                text("compatible_with", "ноутбук"),
                number("price", 5000.0, "RUB"),
            ],
        },
        Document {
            id: 2,
            title: "Плашка DDR4 16 ГБ DIMM".to_string(),
            sku: "KVR16-2".to_string(),
            description: String::new(),
            category: "Комплектующие / Оперативная память".to_string(),
            attributes: vec![
                text("product_type", "Component"),
                text("category_path", "Комплектующие / Оперативная память / DIMM"),
                text("Тип памяти", "DDR4"),
                text("vendor", "Kingston"),
                number("price", 7000.0, "RUB"),
            ],
        },
        Document {
            id: 3,
            title: "Модуль памяти DDR5 32 ГБ".to_string(),
            sku: "KVR32-5".to_string(),
            description: String::new(),
            category: "Комплектующие / Оперативная память".to_string(),
            attributes: vec![
                text("product_type", "Component"),
                text("category_path", "Комплектующие / Оперативная память / DDR5"),
                text("Тип памяти", "DDR5"),
                text("vendor", "Kingston"),
                number("price", 12000.0, "RUB"),
            ],
        },
        Document {
            id: 4,
            title: "FQC-10572 Windows Server".to_string(),
            sku: "FQC-10572".to_string(),
            description: String::new(),
            category: "Операционные системы".to_string(),
            attributes: vec![
                text("product_type", "Software"),
                text("category_path", "ПО / Операционные системы"),
                text("vendor", "Microsoft"),
                number("price", 30000.0, "RUB"),
            ],
        },
        Document {
            id: 5,
            title: "Антивирус Kaspersky".to_string(),
            sku: "KL1962RDAFS".to_string(),
            description: "защита дома".to_string(),
            category: "Антивирусы".to_string(),
            attributes: vec![
                text("product_type", "Software"),
                text("category_path", "Программное обеспечение / Антивирусы"),
                text("vendor", "Kaspersky"),
                number("price", 2000.0, "RUB"),
            ],
        },
        Document {
            id: 6,
            title: "ThinkPad T14".to_string(),
            sku: "LNV-T14".to_string(),
            description: String::new(),
            category: "Компьютеры".to_string(),
            attributes: vec![
                text("product_type", "Hardware"),
                text("category_path", "Ноутбуки / Бизнес"),
                text("vendor", "Lenovo"),
                number("price", 90000.0, "RUB"),
            ],
        },
        Document {
            id: 7,
            title: "Точка доступа Wi-Fi TP-LINK".to_string(),
            sku: "CPE510".to_string(),
            description: "беспроводная сеть".to_string(),
            category: "Сетевое оборудование / Точки доступа".to_string(),
            attributes: vec![
                text("product_type", "Network"),
                text("category_path", "Сетевое оборудование / Точки доступа"),
                text("vendor", "TP-LINK"),
                number("price", 6000.0, "RUB"),
            ],
        },
        Document {
            id: 8,
            title: "M.2 1 ТБ".to_string(),
            sku: "SA400S37".to_string(),
            description: String::new(),
            category: "SSD-накопители".to_string(),
            attributes: vec![
                text("product_type", "Component"),
                text("category_path", "Накопители / М.2"),
                text("vendor", "Kingston"),
                number("price", 9000.0, "RUB"),
            ],
        },
        Document {
            id: 10,
            title: "Память DDR4 32 ГБ".to_string(),
            sku: "PSD432-10".to_string(),
            description: String::new(),
            category: "Оперативная память".to_string(),
            attributes: vec![
                text("product_type", "Component"),
                text("category_path", "Комплектующие / Оперативная память"),
                text("Тип памяти", "DDR4"),
                text("vendor", "Patriot"),
                number("price", 11000.0, "RUB"),
            ],
        },
        Document {
            id: 9,
            title: "ИБП 1500 VA".to_string(),
            sku: "SMX1500RMI2U".to_string(),
            description: "источник бесперебойного питания".to_string(),
            category: "Серверы и опции / Источники бесперебойного питания".to_string(),
            attributes: vec![
                text("product_type", "Hardware"),
                text(
                    "category_path",
                    "Серверы и опции / Источники бесперебойного питания",
                ),
                text("vendor", "APC"),
                text("Мощность", "1500VA"),
                number("price", 25000.0, "RUB"),
            ],
        },
    ]
}

fn recall_engine(name: &str) -> (PathBuf, SearchEngine) {
    let path = scratch(name);
    let engine = SearchEngine::open_or_build(&path, recall_catalogue()).unwrap();
    (path, engine)
}

#[test]
fn laptop_memory_query_recovers_ddr4_sodimm_without_literal_phrase() {
    let (path, engine) = recall_engine("recall-memory");
    let hits =
        engine.search_diverse_ranked("оперативка для ноутбука ddr4", Context::default(), 4, 10);
    let ids: Vec<u64> = hits.iter().map(|hit| hit.doc_id).collect();
    assert_eq!(hits.first().map(|hit| hit.doc_id), Some(1), "hits: {ids:?}");
    assert!(
        ids.contains(&1),
        "laptop DDR4 memory must be found: {ids:?}"
    );
    assert!(!ids.contains(&3), "DDR5 must stay hard: {ids:?}");
    assert!(
        !ids.contains(&6),
        "purpose must not become the product: {ids:?}"
    );
    assert!(
        !ids.contains(&4),
        "unrelated software must not be added: {ids:?}"
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn os_query_recovers_operating_system_by_category() {
    let (path, engine) = recall_engine("recall-os");
    let hits = engine.search_diverse_ranked("ОС для сервера", Context::default(), 4, 10);
    let ids: Vec<u64> = hits.iter().map(|hit| hit.doc_id).collect();
    assert_eq!(hits.first().map(|hit| hit.doc_id), Some(4), "hits: {ids:?}");
    assert!(!ids.contains(&1), "memory is not an OS: {ids:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn antivirus_query_recovers_software_by_category() {
    let (path, engine) = recall_engine("recall-antivirus");
    for query in ["антивирус для дома", "антивирусная защита для сервера"]
    {
        let hits = engine.search_diverse_ranked(query, Context::default(), 4, 10);
        let ids: Vec<u64> = hits.iter().map(|hit| hit.doc_id).collect();
        assert_eq!(
            hits.first().map(|hit| hit.doc_id),
            Some(5),
            "{query}: {ids:?}"
        );
        assert!(!ids.contains(&1), "memory is not antivirus: {ids:?}");
        assert!(!ids.contains(&9), "UPS is not antivirus: {ids:?}");
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn laptop_query_recovers_laptop_by_category_path() {
    let (path, engine) = recall_engine("recall-laptop");
    let hits = engine.search_diverse_ranked("лаптоп lenovo", Context::default(), 4, 10);
    let ids: Vec<u64> = hits.iter().map(|hit| hit.doc_id).collect();
    assert_eq!(hits.first().map(|hit| hit.doc_id), Some(6), "hits: {ids:?}");
    assert!(!ids.contains(&2), "desktop memory is not a laptop: {ids:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn network_query_recovers_access_point_without_wifi_word() {
    let (path, engine) = recall_engine("recall-network");
    let hits = engine.search_diverse_ranked("точки доступа вайфай", Context::default(), 4, 10);
    let ids: Vec<u64> = hits.iter().map(|hit| hit.doc_id).collect();
    assert_eq!(hits.first().map(|hit| hit.doc_id), Some(7), "hits: {ids:?}");
    assert!(!ids.contains(&9), "UPS is not a network device: {ids:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn storage_query_recovers_ssd_by_component_class() {
    let (path, engine) = recall_engine("recall-storage");
    let hits = engine.search_diverse_ranked("накопитель nvme m.2", Context::default(), 4, 10);
    let ids: Vec<u64> = hits.iter().map(|hit| hit.doc_id).collect();
    assert_eq!(hits.first().map(|hit| hit.doc_id), Some(8), "hits: {ids:?}");
    assert!(!ids.contains(&1), "memory is not a storage device: {ids:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn ups_query_recovers_power_device_without_literal_ups() {
    let (path, engine) = recall_engine("recall-ups");
    let hits = engine.search_diverse_ranked("ups 1500va", Context::default(), 4, 10);
    let ids: Vec<u64> = hits.iter().map(|hit| hit.doc_id).collect();
    assert_eq!(hits.first().map(|hit| hit.doc_id), Some(9), "hits: {ids:?}");
    assert!(!ids.contains(&1), "memory is not a UPS: {ids:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn confirmed_class_match_keeps_all_hard_constraints() {
    let (path, engine) = recall_engine("recall-constraints");
    let ddr4 =
        engine.search_diverse_ranked("оперативка для ноутбука ddr4", Context::default(), 10, 10);
    assert!(
        ddr4.iter()
            .all(|hit| hit.doc_id == 1 || hit.doc_id == 2 || hit.doc_id == 10),
        "unexpected DDR4 results: {ddr4:?}"
    );
    let laptop =
        engine.search_diverse_ranked("лаптоп lenovo не thinkpad", Context::default(), 10, 10);
    assert!(laptop.is_empty(), "exclusion leaked: {laptop:?}");
    let price = engine.search_diverse_ranked(
        "оперативка для ноутбука до 6000 руб",
        Context::default(),
        10,
        10,
    );
    assert!(
        price.iter().all(|hit| hit.doc_id == 1),
        "price constraint leaked: {price:?}"
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn cyrillic_ddr_query_recovers_memory_by_attribute() {
    let (path, engine) = recall_engine("recall-cyrillic-ddr");
    let hits = engine.search_diverse_ranked("патриот ддр4 32", Context::default(), 4, 10);
    let ids: Vec<u64> = hits.iter().map(|hit| hit.doc_id).collect();
    assert!(ids.contains(&10), "DDR4 memory must be found: {ids:?}");
    assert!(!ids.contains(&3), "DDR5 must stay hard: {ids:?}");
    assert!(!ids.contains(&5), "software is not memory: {ids:?}");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn all_public_search_apis_enforce_hard_constraints() {
    let path = scratch("constraint-parity");
    let make = |id: u64, memory: &str| Document {
        id,
        title: format!("Rack-сервер DEPO {memory}"),
        sku: format!("SKU-{id}"),
        description: String::new(),
        category: "Rack-серверы".to_string(),
        attributes: vec![
            number("price", 1000.0, "RUB"),
            text("vendor", "DEPO"),
            text("product_type", "Hardware"),
            text("Тип памяти", memory),
        ],
    };
    let engine =
        SearchEngine::open_or_build(&path, vec![make(1, "DDR4"), make(2, "DDR5")]).unwrap();
    let query = "сервер DDR5";
    let sets: Vec<Vec<u64>> = vec![
        engine
            .search(query, Context::default())
            .into_iter()
            .map(|h| h.doc_id)
            .collect(),
        engine
            .search_diverse_ranked(query, Context::default(), 4, 1)
            .into_iter()
            .map(|h| h.doc_id)
            .collect(),
        engine
            .search_intelligent(query, Context::default())
            .into_iter()
            .map(|h| h.doc_id)
            .collect(),
        engine
            .search_evidence(query, Context::default(), 4)
            .into_iter()
            .map(|h| h.doc_id)
            .collect(),
    ];
    for (index, ids) in sets.into_iter().enumerate() {
        assert_eq!(
            ids,
            vec![2],
            "api #{index} violated DDR5 constraint: {ids:?}"
        );
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn alternatives_explain_budget_and_memory_without_relaxing_negations() {
    let path = scratch("alternatives-reasons");
    let make = |id: u64, title: &str, memory: &str, price: f64| Document {
        id,
        title: title.to_string(),
        sku: format!("SKU-{id}"),
        description: String::new(),
        category: "Rack-серверы".to_string(),
        attributes: vec![
            number("price", price, "RUB"),
            text("vendor", "DEPO"),
            text("product_type", "Hardware"),
            text("Тип памяти", memory),
        ],
    };
    let engine = SearchEngine::open_or_build(
        &path,
        vec![
            make(1, "Rack-сервер DEPO DDR5", "DDR5", 100_000.0),
            make(2, "Rack-сервер DEPO DDR4", "DDR4", 120_000.0),
            make(3, "Rack-сервер DEPO DDR5 дорогой", "DDR5", 500_000.0),
            make(4, "Rack-сервер DEPO DDR5 без подписки", "DDR5", 110_000.0),
        ],
    )
    .unwrap();
    let memory = engine.search_with_alternatives("сервер DDR5", Context::default(), 4, 1);
    assert_eq!(memory.exact_matches, vec![1, 3]);
    assert!(
        memory
            .alternatives
            .iter()
            .any(|item| item.doc_id == 2 && !item.reasons.is_empty()),
        "DDR4 alternative missing: {:?}",
        memory.alternatives
    );
    let budget = engine.search_with_alternatives("сервер до 300000", Context::default(), 4, 1);
    assert!(
        budget
            .alternatives
            .iter()
            .any(|item| item.doc_id == 3 && !item.reasons.is_empty()),
        "over-budget alternative missing: {:?}",
        budget.alternatives
    );
    let excluded = engine.search_with_alternatives("сервер не depo", Context::default(), 4, 1);
    assert!(
        excluded.alternatives.iter().all(|item| item.doc_id != 1),
        "negation was relaxed: {:?}",
        excluded.alternatives
    );
    std::fs::remove_file(&path).unwrap();
}
