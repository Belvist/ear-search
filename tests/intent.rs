//! Тесты разрешения намерения и признаков Evidence V2.
//!
//! Модули подключаются через `include!`, чтобы тесты не требовали правки
//! `src/compiler/mod.rs` и `src/ranking/mod.rs` (регистрация — за интегратором).
//! `crate::*` внутри исходников разрешается в эти локальные модули-заглушки.

pub mod document {
    pub use ::ear_search::document::*;
}

pub mod language {
    pub use ::ear_search::language::*;
}

pub mod compiler {
    pub mod intent {
        include!("../src/compiler/intent.rs");
    }
}

pub mod ranking {
    pub use ::ear_search::ranking::*;

    pub mod evidence_v2 {
        include!("../src/ranking/evidence_v2.rs");
    }
}

use crate::compiler::intent::{intent_accepts, resolve_intent, IntentResolution, ProductIntent};
use crate::document::{AttributeValue, Document};
use crate::ranking::evidence_v2::evidence_features;
use crate::ranking::EvidenceFeatures;

fn text(key: &str, value: &str) -> (String, AttributeValue) {
    (key.to_string(), AttributeValue::Text(value.to_string()))
}

fn document_with(
    id: u64,
    title: &str,
    sku: &str,
    category: &str,
    product_type: &str,
    extra: Vec<(String, AttributeValue)>,
) -> Document {
    let mut attributes = vec![
        text("product_type", product_type),
        text("category_path", category),
        text("available", "true"),
    ];
    attributes.extend(extra);
    Document {
        id,
        title: title.to_string(),
        sku: sku.to_string(),
        description: String::new(),
        category: category.to_string(),
        attributes,
    }
}

fn server_doc() -> Document {
    document_with(
        1,
        "Сервер Dell PowerEdge R760",
        "R760",
        "Серверное оборудование / Серверы",
        "Hardware",
        vec![text("vendor", "Dell"), text("DDR5", "32 GB")],
    )
}

fn software_doc() -> Document {
    document_with(
        2,
        "Windows Server 2022 Std",
        "WIN-SRV-2022",
        "Программное обеспечение / Серверное ПО",
        "Software",
        vec![],
    )
}

fn rack_doc() -> Document {
    document_with(
        3,
        "Стойка серверная 42U",
        "RACK-42",
        "Серверное оборудование / Стойки",
        "Component",
        vec![],
    )
}

fn router_doc() -> Document {
    document_with(
        4,
        "Маршрутизатор Cisco",
        "ISR-4321",
        "Сетевое оборудование / Маршрутизаторы",
        "Network",
        vec![],
    )
}

fn memory_doc() -> Document {
    document_with(
        5,
        "Модуль памяти DDR5 32 ГБ",
        "KVR32",
        "Комплектующие / Память",
        "Component",
        vec![text("DDR5", "32 GB")],
    )
}

fn nas_doc() -> Document {
    document_with(
        6,
        "Сетевое хранилище Synology RS1221",
        "RS1221",
        "Сетевое оборудование / Хранилища NAS",
        "Hardware",
        vec![],
    )
}

#[test]
fn server_ddr5_is_physical_server_with_modifier() {
    let intent = resolve_intent("сервер DDR5");
    assert_eq!(intent.primary, ProductIntent::PhysicalServer);
    assert!(intent.modifiers.iter().any(|item| item == "ddr5"));
    assert!(intent
        .alternative_intents
        .contains(&ProductIntent::Component));
}

#[test]
fn lowercase_and_mixed_case_are_equivalent() {
    let lower = resolve_intent("сервер ddr5");
    let upper = resolve_intent("SERVER DDR5");
    assert_eq!(lower.primary, ProductIntent::PhysicalServer);
    assert_eq!(upper.primary, ProductIntent::PhysicalServer);
    assert_eq!(lower.modifiers, upper.modifiers);
}

#[test]
fn memory_for_server_is_memory_with_server_alternative() {
    let intent = resolve_intent("память для сервера");
    assert_eq!(intent.primary, ProductIntent::Memory);
    assert!(intent
        .alternative_intents
        .contains(&ProductIntent::PhysicalServer));
}

#[test]
fn server_software_stays_server_software() {
    let intent = resolve_intent("серверное ПО");
    assert_eq!(intent.primary, ProductIntent::ServerSoftware);
    assert!(!intent
        .alternative_intents
        .contains(&ProductIntent::PhysicalServer));
}

#[test]
fn os_for_server_is_server_software() {
    assert_eq!(
        resolve_intent("операционная система для сервера").primary,
        ProductIntent::ServerSoftware
    );
}

#[test]
fn slang_servak_is_physical_server() {
    assert_eq!(
        resolve_intent("сервак").primary,
        ProductIntent::PhysicalServer
    );
}

#[test]
fn typo_servre_is_physical_server() {
    assert_eq!(
        resolve_intent("сервре").primary,
        ProductIntent::PhysicalServer
    );
}

#[test]
fn keyboard_layout_cthdth_is_physical_server() {
    assert_eq!(
        resolve_intent("cthdth").primary,
        ProductIntent::PhysicalServer
    );
}

#[test]
fn price_modifier_is_parsed_from_abbreviated_thousands() {
    let intent = resolve_intent("сервер до 300к");
    assert_eq!(intent.primary, ProductIntent::PhysicalServer);
    assert_eq!(intent.price_max, Some(300_000.0));
    assert!(!intent.modifiers.iter().any(|item| item == "300000"));
}

#[test]
fn explicit_exclusion_is_recorded() {
    let intent = resolve_intent("сервер не DEPO");
    assert_eq!(intent.primary, ProductIntent::PhysicalServer);
    assert_eq!(intent.exclusions, vec!["depo".to_string()]);
    assert_eq!(intent.brand, None);
}

#[test]
fn license_query_keeps_brand_and_model() {
    let intent = resolve_intent("лицензия Windows Server");
    assert_eq!(intent.primary, ProductIntent::License);
    assert_eq!(intent.brand.as_deref(), Some("windows"));
    assert_eq!(intent.model.as_deref(), Some("Server"));
}

#[test]
fn rack_server_keeps_physical_server_primary_and_rack_alternative() {
    let intent = resolve_intent("rack сервер");
    assert_eq!(intent.primary, ProductIntent::PhysicalServer);
    assert!(intent
        .alternative_intents
        .contains(&ProductIntent::ServerRack));
}

#[test]
fn bare_rack_is_server_rack() {
    assert_eq!(
        resolve_intent("стойка 42U").primary,
        ProductIntent::ServerRack
    );
}

#[test]
fn router_is_network() {
    assert_eq!(
        resolve_intent("маршрутизатор").primary,
        ProductIntent::Network
    );
}

#[test]
fn workstation_is_not_physical_server() {
    assert_eq!(
        resolve_intent("рабочая станция").primary,
        ProductIntent::Workstation
    );
}

#[test]
fn nas_is_not_claimed_as_physical_server() {
    let intent = resolve_intent("NAS Synology");
    assert_eq!(intent.primary, ProductIntent::Unknown);
    assert!(!intent
        .alternative_intents
        .contains(&ProductIntent::PhysicalServer));
}

#[test]
fn sku_is_extracted_as_model() {
    let intent = resolve_intent("SYS-621P-TRT");
    assert_eq!(intent.model.as_deref(), Some("SYS-621P-TRT"));
}

#[test]
fn bare_ddr5_is_component() {
    assert_eq!(resolve_intent("ddr5").primary, ProductIntent::Component);
}

#[test]
fn gb_modifier_is_canonicalized() {
    let intent = resolve_intent("сервер DDR5 32 ГБ");
    assert_eq!(intent.primary, ProductIntent::PhysicalServer);
    assert!(intent.modifiers.contains(&"32gb".to_string()));
}

#[test]
fn windows_in_server_query_is_not_software_intent() {
    let intent = resolve_intent("сервер Windows");
    assert_eq!(intent.primary, ProductIntent::PhysicalServer);
    assert_eq!(intent.brand.as_deref(), Some("windows"));
}

#[test]
fn service_query_is_service() {
    assert_eq!(
        resolve_intent("услуга поддержка сервера").primary,
        ProductIntent::Service
    );
}

#[test]
fn resolution_is_deterministic() {
    for raw in [
        "сервер DDR5",
        "сервак под 1с до 300к без винды",
        "лицензия Windows Server",
        "rack сервер",
        "cthdth",
    ] {
        assert_eq!(
            resolve_intent(raw),
            resolve_intent(raw),
            "non-deterministic: {raw}"
        );
    }
}

#[test]
fn physical_server_accepts_real_server_document() {
    let doc = server_doc();
    assert!(intent_accepts(
        ProductIntent::PhysicalServer,
        "Hardware",
        &doc.category,
        &doc.title,
        &doc.attributes
    ));
}

#[test]
fn server_configuration_words_in_title_do_not_override_hardware_type() {
    let configured = document_with(
        16,
        "Rack сервер Dell DDR5 SSD с Windows Server",
        "R760",
        "Серверное оборудование / Серверы",
        "Hardware",
        vec![],
    );
    assert!(intent_accepts(
        ProductIntent::PhysicalServer,
        "Hardware",
        &configured.category,
        &configured.title,
        &configured.attributes,
    ));
}

#[test]
fn physical_server_rejects_software_rack_network_workstation_nas_and_memory() {
    for doc in [
        software_doc(),
        rack_doc(),
        router_doc(),
        nas_doc(),
        document_with(
            7,
            "Ноутбук Lenovo",
            "T14",
            "Компьютеры / Ноутбуки",
            "Hardware",
            vec![],
        ),
        memory_doc(),
    ] {
        assert!(
            !intent_accepts(
                ProductIntent::PhysicalServer,
                doc.attributes
                    .iter()
                    .find_map(|(key, value)| match (key.as_str(), value) {
                        ("product_type", AttributeValue::Text(value)) => Some(value.as_str()),
                        _ => None,
                    })
                    .unwrap_or(""),
                &doc.category,
                &doc.title,
                &doc.attributes,
            ),
            "PhysicalServer accepted {}",
            doc.title
        );
    }
}

#[test]
fn product_specific_intents_accept_their_own_documents() {
    let workstation = document_with(
        8,
        "Ноутбук Lenovo",
        "T14",
        "Компьютеры / Ноутбуки",
        "Hardware",
        vec![],
    );
    let cases = [
        (ProductIntent::ServerSoftware, software_doc()),
        (ProductIntent::Memory, memory_doc()),
        (ProductIntent::ServerRack, rack_doc()),
        (ProductIntent::Network, router_doc()),
        (ProductIntent::Component, memory_doc()),
        (ProductIntent::License, software_doc()),
        (ProductIntent::Software, software_doc()),
        (ProductIntent::Workstation, workstation),
    ];
    for (intent, doc) in cases {
        let product_type = doc
            .attributes
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("product_type", AttributeValue::Text(value)) => Some(value.as_str()),
                _ => None,
            })
            .unwrap_or("");
        assert!(
            intent_accepts(
                intent,
                product_type,
                &doc.category,
                &doc.title,
                &doc.attributes
            ),
            "{intent:?} rejected {}",
            doc.title
        );
    }
}

#[test]
fn network_intent_rejects_nas_document() {
    assert!(!intent_accepts(
        ProductIntent::Network,
        "Hardware",
        &nas_doc().category,
        &nas_doc().title,
        &nas_doc().attributes,
    ));
}

#[test]
fn unknown_intent_accepts_nothing() {
    let doc = server_doc();
    assert!(!intent_accepts(
        ProductIntent::Unknown,
        "Hardware",
        &doc.category,
        &doc.title,
        &doc.attributes
    ));
}

#[test]
fn exact_sku_uses_token_equality() {
    let intent = resolve_intent("SYS-621P-TRT");
    let doc = document_with(
        9,
        "Сервер Supermicro",
        "SYS-621P-TRT",
        "Серверы",
        "Hardware",
        vec![],
    );
    let features = evidence_features(&intent, &doc);
    assert_eq!(features.exact_sku, 1.0);
    assert_eq!(features.as_slice().len(), 11);

    let other = document_with(10, "Сервер", "SYS-620P-TRT", "Серверы", "Hardware", vec![]);
    assert_eq!(evidence_features(&intent, &other).exact_sku, 0.0);
}

#[test]
fn brand_in_title_gives_exact_entity_and_entity_is_not_sku_substring() {
    let intent = resolve_intent("сервер Dell R760");
    let features = evidence_features(&intent, &server_doc());
    assert_eq!(features.exact_entity, 1.0);
    assert_eq!(features.exact_sku, 1.0);
}

#[test]
fn availability_comes_from_attribute() {
    let intent = resolve_intent("сервер");
    let available = server_doc();
    let unavailable = Document {
        attributes: vec![
            text("product_type", "Hardware"),
            text("category_path", "Серверы"),
            text("available", "false"),
        ],
        ..available.clone()
    };
    assert_eq!(evidence_features(&intent, &available).availability, 1.0);
    assert_eq!(evidence_features(&intent, &unavailable).availability, 0.0);
}

#[test]
fn attribute_match_uses_ddr5_modifier() {
    let intent = resolve_intent("сервер DDR5");
    assert_eq!(
        evidence_features(&intent, &server_doc()).attribute_match,
        1.0
    );
    let no_attributes = document_with(11, "Сервер", "R760", "Серверы", "Hardware", vec![]);
    // category_path/product_type/available — служебные, DDR5 в них нет.
    assert_eq!(
        evidence_features(&intent, &no_attributes).attribute_match,
        0.0
    );
}

#[test]
fn relation_evidence_requires_explicit_attribute() {
    let intent = resolve_intent("сервер Dell");
    let related = document_with(
        12,
        "Сервер",
        "R760",
        "Серверы",
        "Hardware",
        vec![text("compatible_with", "Dell R760")],
    );
    assert_eq!(evidence_features(&intent, &related).relation_evidence, 1.0);
    assert_eq!(
        evidence_features(&intent, &server_doc()).relation_evidence,
        0.0
    );
}

#[test]
fn type_match_rejects_software_for_physical_server() {
    let intent = resolve_intent("сервер");
    assert_eq!(evidence_features(&intent, &server_doc()).type_match, 1.0);
    assert_eq!(evidence_features(&intent, &software_doc()).type_match, 0.0);
    assert_eq!(evidence_features(&intent, &rack_doc()).type_match, 0.0);
    assert_eq!(evidence_features(&intent, &router_doc()).type_match, 0.0);
}

#[test]
fn price_and_exclusion_are_hard_gates_in_features() {
    let priced = resolve_intent("сервер до 300к");
    let expensive = document_with(
        13,
        "Сервер",
        "R760",
        "Серверы",
        "Hardware",
        vec![(
            "price".to_string(),
            AttributeValue::Number {
                value: 900_000.0,
                unit: "RUR".to_string(),
            },
        )],
    );
    assert_eq!(evidence_features(&priced, &expensive).type_match, 0.0);

    let excluded = resolve_intent("сервер не DEPO");
    let depo = document_with(14, "DEPO Server", "DEPO", "Серверы", "Hardware", vec![]);
    assert_eq!(evidence_features(&excluded, &depo).type_match, 0.0);
    assert_eq!(evidence_features(&excluded, &server_doc()).type_match, 1.0);
}

#[test]
fn missing_price_is_not_a_gate_without_price_constraint() {
    let intent = resolve_intent("сервер");
    assert_eq!(intent.price_max, None);
    let no_price = document_with(
        15,
        "Сервер Dell",
        "R760",
        "Серверы",
        "Hardware",
        vec![text("price", "price_missing")],
    );
    assert_eq!(evidence_features(&intent, &no_price).type_match, 1.0);
    let priced = resolve_intent("сервер до 300к");
    assert_eq!(evidence_features(&priced, &no_price).type_match, 0.0);
}

#[test]
fn features_are_deterministic_and_correction_cost_is_small() {
    let intent = resolve_intent("сервер DDR5");
    let first: EvidenceFeatures = evidence_features(&intent, &server_doc());
    assert_eq!(first, evidence_features(&intent, &server_doc()));
    assert!(first.correction_cost >= 0.0 && first.correction_cost <= 0.1);
    assert_eq!(first.behavioral, 0.0);
    assert_eq!(first.bm25f, 0.0);
    assert!(first.query_coverage > 0.0);
}

#[test]
fn default_resolution_never_marks_a_document_as_matching() {
    let resolution = IntentResolution::default();
    assert_eq!(resolution.primary, ProductIntent::Unknown);
    assert_eq!(
        evidence_features(&resolution, &server_doc()).type_match,
        0.0
    );
}

#[test]
fn without_subscription_is_an_exclusion_not_a_license_intent() {
    let intent = resolve_intent("сервер без подписки");
    assert_eq!(intent.primary, ProductIntent::PhysicalServer);
    assert!(intent
        .exclusions
        .iter()
        .any(|item| item.contains("подписк")));
}

#[test]
fn arbitrary_negated_objects_are_filters_not_intents() {
    for query in [
        "сервер без лицензии",
        "сервер без VMware",
        "сервер без антивируса",
    ] {
        let intent = resolve_intent(query);
        assert_eq!(
            intent.primary,
            ProductIntent::PhysicalServer,
            "query={query}"
        );
        assert!(!intent.exclusions.is_empty(), "query={query}");
    }
}

#[test]
fn server_software_phrases_survive_normalization() {
    for query in ["ос для сервера", "серверные программы", "server software"]
    {
        let intent = resolve_intent(query);
        assert_eq!(
            intent.primary,
            ProductIntent::ServerSoftware,
            "query={query}"
        );
    }
}

#[test]
fn negated_alias_is_enforced_for_all_public_intents() {
    let docs = vec![Document {
        id: 1,
        title: "Ноутбук Acer Aspire".to_string(),
        sku: String::new(),
        description: String::new(),
        category: "Ноутбуки".to_string(),
        attributes: vec![],
    }];
    let index = ::ear_search::index::Index::build(&docs);
    let dictionary = ::ear_search::language::dictionary::TermDictionary::from_index(&index);
    let correction = ::ear_search::language::correction::CorrectionIndex::from_terms(
        dictionary.all_terms().map(str::to_string),
    );
    let intent = ::ear_search::compiler::intent::resolve_intent_indexed(
        "ноутбук без асер",
        &dictionary,
        &correction,
    );
    assert!(
        intent.exclusions.iter().any(|item| item == "acer"),
        "exclusions={:?}",
        intent.exclusions
    );
}
