//! EAR Recommendation Engine: рекомендации из проверяемых связей.
//!
//! Рекомендации — отдельный результат и никогда не смешиваются с основной
//! выдачей. Источники доказательств жёстко разделены:
//!
//! * `Alternative`, `Component`, `CheaperVariant` — только из явных связей с
//!   непустым `provenance` и положительной уверенностью; простого совместного
//!   присутствия в каталоге недостаточно;
//! * `CrossSell` — только из явной связи `Compatible` с товаром другой категории;
//! * `Upsell` — только из численного сравнения атрибутов внутри одной категории.
//!
//! Порядок результата детерминирован: вид, уверенность по убыванию, id документа
//! по возрастанию.

use crate::compiler::ast::{EntityId, EntityType, RelationType};
use crate::document::{AttributeValue, Document};
use crate::knowledge::relation::Relation;
use crate::knowledge::KnowledgeIndex;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Вид рекомендации. Порядок объявления фиксирует детерминированный вывод.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecommendationKind {
    Alternative,
    Component,
    Upsell,
    CrossSell,
    CheaperVariant,
}

/// Отдельный результат рекомендательной подсистемы.
#[derive(Clone, Debug, PartialEq)]
pub struct Recommendation {
    pub doc_id: u64,
    pub kind: RecommendationKind,
    pub confidence: f32,
    /// Текст с указанием использованного доказательства.
    pub reason: String,
}

/// Стабильный ранг вида для сортировки (enum не требует `Ord` в публичном API).
fn kind_rank(kind: RecommendationKind) -> u8 {
    match kind {
        RecommendationKind::Alternative => 0,
        RecommendationKind::Component => 1,
        RecommendationKind::Upsell => 2,
        RecommendationKind::CrossSell => 3,
        RecommendationKind::CheaperVariant => 4,
    }
}

/// Нормализация имени атрибута: только алфавитно-цифровые символы в нижнем
/// регистре, `ё` приравнивается к `е`.
fn attr_key(name: &str) -> String {
    name.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| match ch {
            'ё' | 'Ё' => "е".chars().collect::<Vec<_>>(),
            other => other.to_lowercase().collect::<Vec<_>>(),
        })
        .collect()
}

fn unit_eq(left: &str, right: &str) -> bool {
    attr_key(left) == attr_key(right)
}

fn is_price_key(name: &str) -> bool {
    let key = attr_key(name);
    matches!(key.as_str(), "price" | "цена" | "cost" | "rub")
        || key.starts_with("price")
        || key.ends_with("price")
}

/// Цена документа с указанием единицы измерения.
fn price_of(document: &Document) -> Option<(f64, String)> {
    document.attributes.iter().find_map(|(key, value)| {
        if !is_price_key(key) {
            return None;
        }
        match value {
            AttributeValue::Number { value, unit } if value.is_finite() => {
                Some((*value, unit.clone()))
            }
            _ => None,
        }
    })
}

/// Сравнение цен: `None`, если цена отсутствует или единицы несовместимы.
fn price_cmp(candidate: &Document, anchor: &Document) -> Option<Ordering> {
    let (candidate_price, candidate_unit) = price_of(candidate)?;
    let (anchor_price, anchor_unit) = price_of(anchor)?;
    if !unit_eq(&candidate_unit, &anchor_unit) {
        return None;
    }
    Some(candidate_price.total_cmp(&anchor_price))
}

/// Численные атрибуты документа без цены. Ключ — нормализованное имя атрибута.
fn numeric_map(document: &Document) -> BTreeMap<String, (f64, String)> {
    let mut out = BTreeMap::new();
    for (key, value) in &document.attributes {
        if is_price_key(key) {
            continue;
        }
        let AttributeValue::Number { value, unit } = value else {
            continue;
        };
        if !value.is_finite() {
            continue;
        }
        out.entry(attr_key(key))
            .or_insert_with(|| (*value, unit.clone()));
    }
    out
}

fn same_category(left: &Document, right: &Document) -> bool {
    let left = left.category.trim();
    let right = right.category.trim();
    !left.is_empty() && !right.is_empty() && attr_key(left) == attr_key(right)
}

/// Идентификаторы сущностей, соответствующие документу: его id и товарные
/// сущности графа знаний по названию и артикулу.
fn entity_ids_for_document(document: &Document, knowledge: &KnowledgeIndex) -> BTreeSet<EntityId> {
    let mut ids = BTreeSet::new();
    ids.insert(document.id);
    for name in [document.title.trim(), document.sku.trim()] {
        if name.is_empty() {
            continue;
        }
        if let Some(entity) = knowledge.entity(name) {
            if entity.entity_type == EntityType::Product {
                ids.insert(entity.id);
            }
        }
    }
    ids
}

/// Документы каталога, соответствующие концу связи.
fn documents_for_entity(
    id: EntityId,
    catalogue: &[Document],
    entity_to_docs: &BTreeMap<EntityId, Vec<u64>>,
) -> Vec<u64> {
    let mut ids = BTreeSet::new();
    if let Some(docs) = entity_to_docs.get(&id) {
        for &doc_id in docs {
            ids.insert(doc_id);
        }
    }
    // Явные связи могут использовать id документа напрямую.
    for document in catalogue {
        if document.id == id {
            ids.insert(document.id);
        }
    }
    ids.into_iter().collect()
}

/// Имя атрибута, породившего связь; используется в тексте доказательства.
fn relation_name(relation_type: RelationType) -> &'static str {
    match relation_type {
        RelationType::Alternative => "alternative_to",
        RelationType::Compatible => "compatible_with",
        RelationType::Component => "component_of",
        RelationType::Hosts => "hosts",
    }
}

/// Явное доказательство: непустой источник и положительная конечная уверенность.
fn has_evidence(relation: &Relation) -> bool {
    !relation.provenance.trim().is_empty()
        && relation.confidence.is_finite()
        && relation.confidence > 0.0
}

fn push(
    out: &mut Vec<Recommendation>,
    doc_id: u64,
    kind: RecommendationKind,
    confidence: f32,
    reason: String,
) {
    if !confidence.is_finite() || confidence <= 0.0 {
        return;
    }
    out.push(Recommendation {
        doc_id,
        kind,
        confidence,
        reason,
    });
}

/// Численное превосходство внутри категории: нет ухудшений по общим
/// атрибутам, хотя бы одно улучшение и цена не ниже цены якоря.
fn upsell_evidence(anchor: &Document, candidate: &Document) -> Option<(f32, Vec<String>)> {
    if !same_category(anchor, candidate) {
        return None;
    }
    if price_cmp(candidate, anchor)? == Ordering::Less {
        return None;
    }

    let anchor_attrs = numeric_map(anchor);
    let candidate_attrs = numeric_map(candidate);
    let mut better = Vec::new();
    for (key, (anchor_value, anchor_unit)) in &anchor_attrs {
        let Some((candidate_value, candidate_unit)) = candidate_attrs.get(key) else {
            continue;
        };
        if !unit_eq(anchor_unit, candidate_unit) {
            continue;
        }
        match candidate_value.total_cmp(anchor_value) {
            Ordering::Less => return None,
            Ordering::Greater => better.push(key.clone()),
            Ordering::Equal => {}
        }
    }
    if better.is_empty() {
        return None;
    }
    better.sort();
    let confidence = (0.5 + 0.05 * better.len() as f32).min(0.95);
    Some((confidence, better))
}

/// Строит рекомендации для документа-якоря.
///
/// Результат детерминирован и не зависит от порядка `relations` и `catalogue`.
pub fn recommend(
    anchor: &Document,
    catalogue: &[Document],
    relations: &[Relation],
    knowledge: &KnowledgeIndex,
    limit: usize,
) -> Vec<Recommendation> {
    let mut entity_to_docs: BTreeMap<EntityId, Vec<u64>> = BTreeMap::new();
    for document in catalogue {
        for id in entity_ids_for_document(document, knowledge) {
            let docs = entity_to_docs.entry(id).or_default();
            if !docs.contains(&document.id) {
                docs.push(document.id);
            }
        }
    }
    let anchor_ids = entity_ids_for_document(anchor, knowledge);
    let anchor_provenance_prefix = format!("{}:", anchor.id);

    let mut out: Vec<Recommendation> = Vec::new();

    for relation in relations {
        if !has_evidence(relation) {
            continue;
        }
        let outgoing = anchor_ids.contains(&relation.source_id)
            || relation.provenance.starts_with(&anchor_provenance_prefix);
        if !outgoing {
            continue;
        }
        let reason = format!(
            "relation:{} provenance={}",
            relation_name(relation.relation_type),
            relation.provenance
        );
        for doc_id in documents_for_entity(relation.target_id, catalogue, &entity_to_docs) {
            if doc_id == anchor.id {
                continue;
            }
            let Some(candidate) = catalogue.iter().find(|doc| doc.id == doc_id) else {
                continue;
            };
            match relation.relation_type {
                RelationType::Alternative => {
                    let kind = if price_cmp(candidate, anchor) == Some(Ordering::Less) {
                        RecommendationKind::CheaperVariant
                    } else {
                        RecommendationKind::Alternative
                    };
                    push(
                        &mut out,
                        doc_id,
                        kind,
                        relation.confidence,
                        format!("{reason} price_compared"),
                    );
                }
                RelationType::Component => push(
                    &mut out,
                    doc_id,
                    RecommendationKind::Component,
                    relation.confidence,
                    reason.clone(),
                ),
                RelationType::Compatible => {
                    // Дополняющая категория: товары той же категории не кросс-селл.
                    if same_category(anchor, candidate) {
                        continue;
                    }
                    push(
                        &mut out,
                        doc_id,
                        RecommendationKind::CrossSell,
                        relation.confidence,
                        reason.clone(),
                    );
                }
                RelationType::Hosts => {}
            }
        }
    }

    for candidate in catalogue {
        if candidate.id == anchor.id {
            continue;
        }
        let Some((confidence, better)) = upsell_evidence(anchor, candidate) else {
            continue;
        };
        let reason = format!(
            "numeric:better={} category={} price>=anchor",
            better.join(","),
            candidate.category.trim()
        );
        push(
            &mut out,
            candidate.id,
            RecommendationKind::Upsell,
            confidence,
            reason,
        );
    }

    // Оставляем одно доказательство на пару (вид, документ). Сортировка по
    // уверенности разносит повторы, поэтому `dedup_by` здесь недостаточен:
    // нужен явный выбор сильнейшего доказательства по ключу.
    let mut best: BTreeMap<(u8, u64), Recommendation> = BTreeMap::new();
    for recommendation in out {
        let key = (kind_rank(recommendation.kind), recommendation.doc_id);
        let replace = match best.get(&key) {
            Some(existing) => {
                recommendation.confidence.total_cmp(&existing.confidence) == Ordering::Greater
                    || (recommendation.confidence.total_cmp(&existing.confidence)
                        == Ordering::Equal
                        && recommendation.reason < existing.reason)
            }
            None => true,
        };
        if replace {
            best.insert(key, recommendation);
        }
    }
    let mut out: Vec<Recommendation> = best.into_values().collect();
    out.sort_by(|left, right| {
        kind_rank(left.kind)
            .cmp(&kind_rank(right.kind))
            .then_with(|| right.confidence.total_cmp(&left.confidence))
            .then_with(|| left.doc_id.cmp(&right.doc_id))
            .then_with(|| left.reason.cmp(&right.reason))
    });
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::AttributeValue;

    fn number(value: f64) -> AttributeValue {
        AttributeValue::Number {
            value,
            unit: String::new(),
        }
    }

    fn document(
        id: u64,
        title: &str,
        category: &str,
        attributes: Vec<(String, AttributeValue)>,
    ) -> Document {
        Document {
            id,
            title: title.to_string(),
            sku: String::new(),
            description: String::new(),
            category: category.to_string(),
            attributes,
        }
    }

    fn relation(
        source: EntityId,
        target: EntityId,
        relation_type: RelationType,
        provenance: &str,
        confidence: f32,
    ) -> Relation {
        Relation {
            source_id: source,
            target_id: target,
            relation_type,
            confidence,
            provenance: provenance.to_string(),
        }
    }

    fn product_entity_id(knowledge: &KnowledgeIndex, title: &str) -> EntityId {
        knowledge.entity(title).expect("product entity").id
    }

    #[test]
    fn no_recommendation_from_mere_co_occurrence() {
        let anchor = document(
            1,
            "Сервер Базовый",
            "Серверы",
            vec![
                ("memory".into(), number(16.0)),
                ("price".into(), number(100.0)),
            ],
        );
        // Худший товар в той же категории: совместное присутствие в каталоге
        // не является доказательством и не даёт ни апсейла, ни альтернативы.
        let worse = document(
            2,
            "Сервер Прошлый",
            "Серверы",
            vec![
                ("memory".into(), number(8.0)),
                ("price".into(), number(50.0)),
            ],
        );
        let catalogue = vec![anchor.clone(), worse];
        let knowledge = KnowledgeIndex::from_documents(&catalogue);
        assert!(
            recommend(&anchor, &catalogue, &[], &knowledge, 10).is_empty(),
            "co-occurrence must never produce a recommendation"
        );
    }

    #[test]
    fn explicit_relation_produces_alternative() {
        let anchor = document(
            1,
            "Сервер Dell",
            "Серверы",
            vec![("price".into(), number(100.0))],
        );
        let alternative = document(
            2,
            "Сервер HPE",
            "Серверы",
            vec![("price".into(), number(100.0))],
        );
        let catalogue = vec![anchor.clone(), alternative];
        let knowledge = KnowledgeIndex::from_documents(&catalogue);
        let source = product_entity_id(&knowledge, "Сервер Dell");
        let target = product_entity_id(&knowledge, "Сервер HPE");
        let relations = vec![relation(
            source,
            target,
            RelationType::Alternative,
            "1:alternative_to",
            0.9,
        )];

        let recommendations = recommend(&anchor, &catalogue, &relations, &knowledge, 10);
        assert_eq!(recommendations.len(), 1, "{recommendations:?}");
        assert_eq!(recommendations[0].doc_id, 2);
        assert_eq!(recommendations[0].kind, RecommendationKind::Alternative);
        assert_eq!(recommendations[0].confidence, 0.9);
        assert!(
            recommendations[0]
                .reason
                .contains("relation:alternative_to provenance=1:alternative_to"),
            "{}",
            recommendations[0].reason
        );
    }

    #[test]
    fn cheaper_relation_becomes_cheaper_variant() {
        let anchor = document(
            1,
            "Сервер Dell",
            "Серверы",
            vec![("price".into(), number(100.0))],
        );
        let cheaper = document(
            2,
            "Сервер HPE",
            "Серверы",
            vec![("price".into(), number(80.0))],
        );
        let catalogue = vec![anchor.clone(), cheaper];
        let knowledge = KnowledgeIndex::from_documents(&catalogue);
        let relations = vec![relation(
            product_entity_id(&knowledge, "Сервер Dell"),
            product_entity_id(&knowledge, "Сервер HPE"),
            RelationType::Alternative,
            "1:alternative_to",
            0.8,
        )];
        let recommendations = recommend(&anchor, &catalogue, &relations, &knowledge, 10);
        assert_eq!(recommendations.len(), 1);
        assert_eq!(recommendations[0].kind, RecommendationKind::CheaperVariant);
    }

    #[test]
    fn incompatible_and_undocumented_relations_are_excluded() {
        let anchor = document(1, "Сервер Dell", "Серверы", Vec::new());
        let same_category = document(2, "Сервер HPE", "Серверы", Vec::new());
        let complementary = document(3, "Модуль Kingston", "Память", Vec::new());
        let catalogue = vec![anchor.clone(), same_category, complementary.clone()];
        let knowledge = KnowledgeIndex::from_documents(&catalogue);
        let source = product_entity_id(&knowledge, "Сервер Dell");
        let relations = vec![
            // Та же категория — не дополнение, кросс-селл запрещён.
            relation(
                source,
                product_entity_id(&knowledge, "Сервер HPE"),
                RelationType::Compatible,
                "1:compatible_with",
                0.9,
            ),
            // Нет provenance — нет доказательства.
            relation(
                source,
                product_entity_id(&knowledge, "Модуль Kingston"),
                RelationType::Compatible,
                "",
                0.9,
            ),
            // Нулевая уверенность — нет доказательства.
            relation(
                source,
                product_entity_id(&knowledge, "Модуль Kingston"),
                RelationType::Component,
                "1:component_of",
                0.0,
            ),
        ];
        let recommendations = recommend(&anchor, &catalogue, &relations, &knowledge, 10);
        assert!(
            recommendations.is_empty(),
            "incompatible and unevidenced relations must be excluded: {recommendations:?}"
        );

        // Явно совместимая другая категория даёт CrossSell.
        let valid = vec![relation(
            source,
            product_entity_id(&knowledge, "Модуль Kingston"),
            RelationType::Compatible,
            "1:compatible_with",
            0.7,
        )];
        let recommendations = recommend(&anchor, &catalogue, &valid, &knowledge, 10);
        assert_eq!(recommendations.len(), 1);
        assert_eq!(recommendations[0].kind, RecommendationKind::CrossSell);
        assert_eq!(recommendations[0].doc_id, 3);
    }

    #[test]
    fn component_relation_and_numeric_upsell() {
        let anchor = document(
            1,
            "Сервер Базовый",
            "Серверы",
            vec![
                ("memory".into(), number(16.0)),
                ("power".into(), number(400.0)),
                ("price".into(), number(100.0)),
            ],
        );
        let component = document(2, "Модуль DDR5", "Память", Vec::new());
        let better = document(
            3,
            "Сервер Улучшенный",
            "Серверы",
            vec![
                ("memory".into(), number(64.0)),
                ("power".into(), number(400.0)),
                ("price".into(), number(120.0)),
            ],
        );
        let catalogue = vec![anchor.clone(), component.clone(), better];
        let knowledge = KnowledgeIndex::from_documents(&catalogue);
        let relations = vec![relation(
            product_entity_id(&knowledge, "Сервер Базовый"),
            product_entity_id(&knowledge, "Модуль DDR5"),
            RelationType::Component,
            "1:component_of",
            0.6,
        )];
        let recommendations = recommend(&anchor, &catalogue, &relations, &knowledge, 10);
        assert_eq!(recommendations.len(), 2, "{recommendations:?}");
        assert_eq!(recommendations[0].kind, RecommendationKind::Component);
        assert_eq!(recommendations[0].doc_id, 2);
        assert_eq!(recommendations[1].kind, RecommendationKind::Upsell);
        assert_eq!(recommendations[1].doc_id, 3);
        assert!(
            recommendations[1].reason.contains("memory"),
            "{}",
            recommendations[1].reason
        );
    }

    #[test]
    fn duplicate_relations_keep_strongest_evidence() {
        let anchor = document(
            1,
            "Сервер Dell",
            "Серверы",
            vec![("price".into(), number(100.0))],
        );
        let alternative = document(
            2,
            "Сервер HPE",
            "Серверы",
            vec![("price".into(), number(100.0))],
        );
        let intervening = document(
            3,
            "Сервер Lenovo",
            "Серверы",
            vec![("price".into(), number(100.0))],
        );
        let catalogue = vec![anchor.clone(), alternative, intervening];
        let knowledge = KnowledgeIndex::from_documents(&catalogue);
        let source = product_entity_id(&knowledge, "Сервер Dell");
        let target = product_entity_id(&knowledge, "Сервер HPE");
        // Два доказательства одного документа с разной уверенностью; между ними
        // по уверенности оказывается третий документ, поэтому повторы после
        // сортировки не соседствуют.
        let relations = vec![
            relation(source, target, RelationType::Alternative, "1:weak", 0.2),
            relation(
                source,
                product_entity_id(&knowledge, "Сервер Lenovo"),
                RelationType::Alternative,
                "1:middle",
                0.5,
            ),
            relation(source, target, RelationType::Alternative, "1:strong", 0.9),
        ];
        let recommendations = recommend(&anchor, &catalogue, &relations, &knowledge, 10);
        assert_eq!(recommendations.len(), 2, "{recommendations:?}");
        assert_eq!(recommendations[0].doc_id, 2);
        assert_eq!(recommendations[0].confidence, 0.9);
        assert!(recommendations[0].reason.contains("1:strong"));
        assert_eq!(recommendations[1].doc_id, 3);
    }

    #[test]
    fn order_is_deterministic_and_limit_respected() {
        let anchor = document(
            1,
            "Сервер Dell",
            "Серверы",
            vec![
                ("memory".into(), number(16.0)),
                ("price".into(), number(100.0)),
            ],
        );
        let a = document(
            2,
            "Сервер A",
            "Серверы",
            vec![
                ("memory".into(), number(32.0)),
                ("price".into(), number(110.0)),
            ],
        );
        let b = document(
            3,
            "Сервер B",
            "Серверы",
            vec![
                ("memory".into(), number(64.0)),
                ("price".into(), number(120.0)),
            ],
        );
        let c = document(4, "Модуль C", "Память", Vec::new());
        let catalogue = vec![anchor.clone(), a, b, c];
        let knowledge = KnowledgeIndex::from_documents(&catalogue);
        let source = product_entity_id(&knowledge, "Сервер Dell");
        let relations = vec![
            relation(
                source,
                product_entity_id(&knowledge, "Модуль C"),
                RelationType::Compatible,
                "1:compatible_with",
                0.5,
            ),
            relation(
                source,
                product_entity_id(&knowledge, "Сервер B"),
                RelationType::Alternative,
                "1:alternative_to",
                0.9,
            ),
            relation(
                source,
                product_entity_id(&knowledge, "Сервер A"),
                RelationType::Alternative,
                "1:alternative_to",
                0.7,
            ),
        ];

        let forward = recommend(&anchor, &catalogue, &relations, &knowledge, 10);
        let mut shuffled_catalogue = catalogue.clone();
        shuffled_catalogue.reverse();
        let mut shuffled_relations = relations.clone();
        shuffled_relations.reverse();
        let shuffled = recommend(
            &anchor,
            &shuffled_catalogue,
            &shuffled_relations,
            &knowledge,
            10,
        );
        assert_eq!(forward, shuffled, "output must not depend on input order");

        // Вид → уверенность по убыванию → id по возрастанию.
        let mut expected = forward.clone();
        expected.sort_by(|left, right| {
            kind_rank(left.kind)
                .cmp(&kind_rank(right.kind))
                .then_with(|| right.confidence.total_cmp(&left.confidence))
                .then_with(|| left.doc_id.cmp(&right.doc_id))
        });
        assert_eq!(forward, expected);

        assert_eq!(
            recommend(&anchor, &catalogue, &relations, &knowledge, 0).len(),
            0
        );
        assert_eq!(
            recommend(&anchor, &catalogue, &relations, &knowledge, 2).len(),
            2
        );
    }
}
