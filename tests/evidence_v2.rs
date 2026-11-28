//! GREEN-тесты Evidence Ranking V2 и RED-доказательства для абляционного отчёта.
//!
//! Каждый тест проверяет отдельный дефект старого способа скоринга:
//! неполный coverage, константный bm25f, константная цена правок,
//! равная цена description и title, и «доказательство» через relation-атрибут.

use ear_search::compiler::intent::{resolve_intent, IntentResolution};
use ear_search::document::{AttributeValue, Document};
use ear_search::language::{normalize, Context};
use ear_search::ranking::evidence_v2::{
    correction_cost_from_normalized, evidence_features, evidence_features_v2, interpretation_cost,
    EvidenceFeaturesV2, EvidenceInputs, QueryForms,
};
use ear_search::ranking::RankingWeights;

fn text(key: &str, value: &str) -> (String, AttributeValue) {
    (key.to_string(), AttributeValue::Text(value.to_string()))
}

fn document(
    id: u64,
    title: &str,
    sku: &str,
    category: &str,
    description: &str,
    extra: Vec<(String, AttributeValue)>,
) -> Document {
    let mut attributes = vec![
        text("product_type", "Hardware"),
        text("category_path", category),
        text("available", "true"),
    ];
    attributes.extend(extra);
    Document {
        id,
        title: title.to_string(),
        sku: sku.to_string(),
        description: description.to_string(),
        category: category.to_string(),
        attributes,
    }
}

fn forms(raw: &str) -> QueryForms {
    let normalized = normalize(raw, Context { price: true });
    QueryForms::from_normalized(&normalized)
}

fn features(raw: &str, doc: &Document, inputs: &EvidenceInputs) -> EvidenceFeaturesV2 {
    let intent = resolve_intent(raw);
    evidence_features_v2(&intent, &forms(raw), doc, inputs)
}

#[test]
fn all_significant_query_words_are_counted() {
    let raw = "сервер HPE DL380 с процессором Xeon";
    let intent = resolve_intent(raw);
    assert_eq!(intent.brand.as_deref(), Some("hpe"));
    assert_eq!(intent.model.as_deref(), Some("DL380"));
    assert!(
        !intent.modifiers.iter().any(|item| item == "xeon"),
        "тест бессмыслен, если Xeon уже попал в modifiers"
    );

    // В документе нет ни HPE, ни DL380 — есть только слово Xeon из исходной формы.
    let doc = document(
        1,
        "Сервер Xeon Gold",
        "XEON-G",
        "Комплектующие / Процессоры",
        "",
        vec![text("processor", "Intel Xeon Gold")],
    );
    let actual = features(raw, &doc, &EvidenceInputs::default());
    let legacy = evidence_features(&intent, &doc);

    assert!(
        actual.term_count >= 5,
        "должны считаться все слова: сервер, HPE, DL380, процессором, Xeon; got {}",
        actual.term_count
    );
    assert!(actual.attribute_coverage > 0.0, "Xeon найден в атрибуте");
    assert!(actual.core_coverage > 0.0, "Xeon — значимое совпадение");
    assert!(actual.query_coverage > 0.0);
    assert_eq!(
        legacy.query_coverage, 0.0,
        "legacy-путь видит только brand/model и теряет Xeon"
    );
}

#[test]
fn bm25f_score_from_retrieval_is_used() {
    let doc = document(2, "Сервер Dell R760", "R760", "Серверы", "", vec![]);
    let raw = "сервер Dell R760";
    let without = features(raw, &doc, &EvidenceInputs::default());
    let with = features(
        raw,
        &doc,
        &EvidenceInputs {
            bm25f: Some(4.0),
            ..EvidenceInputs::default()
        },
    );

    assert_eq!(without.bm25f, 0.0);
    assert!(with.bm25f > 0.7 && with.bm25f < 1.0, "raw 4 → 4/5");
    assert!(with.as_slice()[2] > without.as_slice()[2]);
    assert!(
        with.score(&RankingWeights::default()) > without.score(&RankingWeights::default()),
        "BM25F должен влиять на итоговую оценку"
    );
}

#[test]
fn real_language_correction_cost_varies() {
    let normalized = normalize("сервре", Context { price: true });
    assert!(
        correction_cost_from_normalized(&normalized) > 0.0,
        "опечатка должна иметь ненулевую цену правок"
    );
    assert_eq!(interpretation_cost(&[0.4, 0.1, f32::NAN]), 0.1);
    assert_eq!(interpretation_cost(&[f32::NAN]), 0.0);

    let doc = document(3, "Сервер Dell", "D1", "Серверы", "", vec![]);
    let raw = "сервер Dell";
    let original = features(
        raw,
        &doc,
        &EvidenceInputs {
            correction_cost: Some(0.0),
            ..EvidenceInputs::default()
        },
    );
    let corrected = features(
        raw,
        &doc,
        &EvidenceInputs {
            correction_cost: Some(0.4),
            ..EvidenceInputs::default()
        },
    );
    assert_eq!(original.correction_cost, 0.0);
    assert!(corrected.correction_cost > 0.4 && corrected.correction_cost < 1.0);
    assert!(corrected.correction_cost > original.correction_cost);
    assert!(
        corrected.score(&RankingWeights::default()) < original.score(&RankingWeights::default()),
        "реальные правки должны штрафоваться"
    );

    // Legacy-обёртка обязана остаться константной ради совместимости.
    let intent = resolve_intent(raw);
    assert_eq!(evidence_features(&intent, &doc).correction_cost, 0.05);
}

#[test]
fn description_matches_weigh_less_than_title_and_sku() {
    let raw = "сервер Dell R760";
    let title_doc = document(4, "Сервер Dell R760", "R760", "Серверы", "", vec![]);
    let description_doc = document(
        5,
        "Коробка",
        "BOX",
        "Расходники",
        "Сервер Dell R760",
        vec![text("category_path", "Серверы")],
    );
    let in_title = features(raw, &title_doc, &EvidenceInputs::default());
    let in_description = features(raw, &description_doc, &EvidenceInputs::default());
    assert_eq!(in_title.title_coverage, 1.0);
    assert_eq!(in_description.description_coverage, 1.0);
    assert!(
        in_title.query_coverage > 0.4,
        "title даёт 0.45 вклада, got {}",
        in_title.query_coverage
    );
    assert!(
        in_description.query_coverage <= 0.05 + 1e-6,
        "description даёт не более 0.05 вклада, got {}",
        in_description.query_coverage
    );
    assert!(in_title.query_coverage > in_description.query_coverage * 5.0);
    assert!(
        in_title.score(&RankingWeights::default())
            > in_description.score(&RankingWeights::default()),
        "совпадение в заголовке должно выигрывать у совпадения в описании"
    );
}

#[test]
fn arbitrary_relation_attributes_do_not_prove_relevance() {
    let raw = "сервер Dell R760";
    let related_only = document(
        6,
        "Коробка",
        "BOX",
        "Расходники",
        "",
        vec![text("compatible_with", "Сервер Dell R760")],
    );
    let genuine = document(7, "Сервер Dell R760", "R760", "Серверы", "", vec![]);

    let related = features(raw, &related_only, &EvidenceInputs::default());
    let real = features(raw, &genuine, &EvidenceInputs::default());

    assert_eq!(related.core_coverage, 0.0);
    assert_eq!(related.to_v1().query_coverage, 0.0);
    assert_eq!(
        related.title_coverage
            + related.sku_coverage
            + related.category_coverage
            + related.attribute_coverage,
        0.0
    );
    assert!(
        related.relation_evidence <= 0.2,
        "связь — слабый сигнал, а не доказательство"
    );

    // Характеристика из relation-атрибута тоже не считается подтверждённой.
    let modifier_intent = resolve_intent("сервер DDR5");
    let only_relation = document(
        11,
        "Коробка",
        "BOX",
        "Расходники",
        "",
        vec![text("compatible_with", "Dell DDR5")],
    );
    let relation_modifier = evidence_features_v2(
        &modifier_intent,
        &forms("сервер DDR5"),
        &only_relation,
        &EvidenceInputs::default(),
    );
    assert_eq!(relation_modifier.confirmed_characteristics, 0.0);
    assert_eq!(relation_modifier.attribute_match, 0.0);
    assert!(real.core_coverage > 0.0);
    assert!(
        real.score(&RankingWeights::default()) > related.score(&RankingWeights::default()),
        "реальное совпадение должно выигрывать у relation-атрибута"
    );
}

#[test]
fn all_v2_features_are_bounded_and_v1_contract_is_preserved() {
    let doc = document(8, "Сервер Dell R760", "R760", "Серверы", "", vec![]);
    let features = features(
        "сервер до 300к DDR5",
        &doc,
        &EvidenceInputs {
            bm25f: Some(f32::MAX),
            correction_cost: Some(-1.0),
            diversity: Some(2.0),
        },
    );
    let values = [
        features.exact_sku,
        features.exact_entity,
        features.exact_title,
        features.bm25f,
        features.query_coverage,
        features.core_coverage,
        features.title_coverage,
        features.sku_coverage,
        features.category_coverage,
        features.attribute_coverage,
        features.description_coverage,
        features.phrase_proximity,
        features.type_match,
        features.attribute_match,
        features.confirmed_characteristics,
        features.relation_evidence,
        features.purpose,
        features.correction_cost,
        features.behavioral,
        features.availability,
        features.diversity,
    ];
    for value in values {
        assert!(
            value.is_finite() && (0.0..=1.0).contains(&value),
            "признак вне [0,1]: {value}"
        );
    }
    assert_eq!(features.diversity, 1.0);
    assert_eq!(features.correction_cost, 0.0);
    assert!(features.bm25f > 0.99 && features.bm25f <= 1.0);

    let v1 = features.to_v1();
    assert_eq!(features.as_slice(), v1.as_slice());
    assert_eq!(v1.as_slice().len(), 11);
    assert_eq!(v1.as_slice()[2], features.bm25f);
    assert_eq!(v1.as_slice()[8], features.correction_cost);
}

#[test]
fn purpose_is_a_soft_bonus_and_hard_ineligibility_still_zeroes_score() {
    let raw = "сервер для дата-центра";
    let doc = document(
        9,
        "Сервер Dell",
        "D1",
        "Центр обработки данных / Серверы",
        "",
        vec![],
    );
    let with_purpose = features(raw, &doc, &EvidenceInputs::default());
    assert!(with_purpose.purpose > 0.0);

    let ineligible = Document {
        attributes: vec![
            text("product_type", "Software"),
            text("category_path", "ПО / Серверное ПО"),
        ],
        ..doc.clone()
    };
    let rejected = features(raw, &ineligible, &EvidenceInputs::default());
    assert_eq!(rejected.type_match, 0.0);
    assert_eq!(rejected.score(&RankingWeights::default()), 0.0);
}

#[test]
fn v2_is_deterministic() {
    let doc = document(10, "Сервер Dell R760", "R760", "Серверы", "", vec![]);
    let intent: IntentResolution = resolve_intent("сервер Dell DDR5");
    let inputs = EvidenceInputs {
        bm25f: Some(1.5),
        correction_cost: Some(0.08),
        diversity: Some(0.5),
    };
    assert_eq!(
        evidence_features_v2(&intent, &forms("сервер Dell DDR5"), &doc, &inputs),
        evidence_features_v2(&intent, &forms("сервер Dell DDR5"), &doc, &inputs)
    );
}
