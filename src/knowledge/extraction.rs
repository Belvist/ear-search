//! Автоматическое построение графа знаний из канонического каталога.
//!
//! ВАЖНО: связи `Compatible` / `Alternative` / `Component` / `Hosts` строятся
//! **только** из явных атрибутов документа с ключами `compatible_with`,
//! `alternative_to`, `component_of`, `hosts`. Совпадение слов в title/SKU/
//! description или общая категория никогда не порождают связь — такого
//! вывода нет ни в одной ветке этого модуля. `provenance` связи — `id документа:ключ`.
//!
//! Всё детерминировано: идентификаторы выводятся из типа и имени, порядок
//! сущностей и связей не зависит от HashMap (здесь используются только
//! BTree-контейнеры), внешние сервисы не вызываются.

use crate::compiler::ast::{AttributeId, EntityId, EntityType, RelationType, Value};
use crate::document::{AttributeValue, Document};
use crate::knowledge::entity::{
    entity_type_from_tag, entity_type_tag, fold_name, stable_id_with_salt, Entity,
};
use crate::knowledge::relation::{Relation, RelationIndex};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Небольшой курируемый список брендов (без внешних словарей и сервисов).
const BRANDS: &[&str] = &[
    "Kingston",
    "Samsung",
    "Seagate",
    "Western Digital",
    "WD",
    "Dell",
    "HPE",
    "HP",
    "Lenovo",
    "Cisco",
    "Microsoft",
    "VMware",
    "Intel",
    "AMD",
    "ASUS",
    "Gigabyte",
    "Supermicro",
    "APC",
    "Crucial",
    "SanDisk",
    "Acer",
    "IBM",
    "Fujitsu",
    "Toshiba",
];

/// Явные ключи атрибутов, которые единственные порождают связи.
const RELATION_KEYS: &[(&str, RelationType)] = &[
    ("compatible_with", RelationType::Compatible),
    ("alternative_to", RelationType::Alternative),
    ("component_of", RelationType::Component),
    ("hosts", RelationType::Hosts),
];

/// Нормализованные имена числовых атрибутов товара.
const NUMERIC_KEYS: &[(&str, &str)] = &[
    ("price", "price"),
    ("цена", "price"),
    ("стоимость", "price"),
    ("watt", "watt"),
    ("watts", "watt"),
    ("w", "watt"),
    ("мощность", "watt"),
    ("gb", "gb"),
    ("гб", "gb"),
    ("capacity", "gb"),
    ("объем", "gb"),
];

#[derive(Default)]
struct EntitySeed {
    aliases: BTreeSet<String>,
    attributes: Vec<(AttributeId, Value)>,
}

type EntityKey = (u8, String);

fn entity_key(entity_type: EntityType, canonical_name: &str) -> EntityKey {
    (entity_type_tag(entity_type), canonical_name.to_string())
}

fn add_seed(
    seeds: &mut BTreeMap<EntityKey, EntitySeed>,
    entity_type: EntityType,
    canonical_name: &str,
    aliases: &[String],
    attributes: Vec<(AttributeId, Value)>,
) {
    if canonical_name.trim().is_empty() {
        return;
    }
    let seed = seeds
        .entry(entity_key(entity_type, canonical_name.trim()))
        .or_default();
    for alias in aliases {
        let alias = alias.trim();
        if !alias.is_empty() {
            seed.aliases.insert(alias.to_string());
        }
    }
    seed.attributes.extend(attributes);
}

/// Разбивает исходный текст на токены, сохраняя регистр и цифры.
fn surface_tokens(text: &str) -> Vec<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

/// Число с необязательной единицей: `64gb`, `300к`, `1.5` — не модели.
fn is_numeric_like(token: &str) -> bool {
    let mut end = 0usize;
    for (index, ch) in token.char_indices() {
        if ch.is_ascii_digit() || ch == '.' || ch == ',' {
            end = index + ch.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 || token[..end].replace(',', ".").parse::<f64>().is_err() {
        return false;
    }
    let unit = &token[end..];
    unit.is_empty()
        || matches!(
            unit,
            "gb" | "mb"
                | "tb"
                | "pb"
                | "w"
                | "вт"
                | "к"
                | "k"
                | "kg"
                | "г"
                | "шт"
                | "pcs"
                | "rub"
                | "usd"
                | "₽"
        )
}

/// Кандидат в модель: цифросодержащий токен с буквами или латинское слово
/// с заглавной буквы. Кириллические слова-предложения моделями не считаем.
fn is_model_candidate(surface: &str, folded: &str) -> bool {
    if folded.is_empty() || is_numeric_like(folded) {
        return false;
    }
    let has_letter = surface.chars().any(char::is_alphabetic);
    let has_digit = surface.chars().any(|ch| ch.is_ascii_digit());
    if !has_letter {
        return false;
    }
    if has_digit {
        return true;
    }
    surface.chars().count() >= 3
        && surface.chars().next().is_some_and(char::is_uppercase)
        && surface.chars().all(|ch| ch.is_ascii_alphabetic())
}

fn brand_lookup() -> BTreeMap<String, &'static str> {
    BRANDS
        .iter()
        .map(|brand| (fold_name(brand), *brand))
        .collect()
}

/// Извлекает бренды и модели из title/SKU по курируемому списку и
/// Capitalized/digit-bearing эвристике.
fn extract_title_entities(seeds: &mut BTreeMap<EntityKey, EntitySeed>, title: &str, sku: &str) {
    let brands = brand_lookup();
    for text in [title, sku] {
        let surfaces = surface_tokens(text);
        let folded: Vec<String> = surfaces.iter().map(|token| fold_name(token)).collect();
        let mut index = 0usize;
        while index < folded.len() {
            if index + 1 < folded.len() {
                let pair = format!("{} {}", folded[index], folded[index + 1]);
                if let Some(display) = brands.get(&pair) {
                    add_seed(
                        seeds,
                        EntityType::Brand,
                        display,
                        &[pair, surfaces[index].clone(), surfaces[index + 1].clone()],
                        Vec::new(),
                    );
                    index += 2;
                    continue;
                }
            }
            if let Some(display) = brands.get(&folded[index]) {
                add_seed(
                    seeds,
                    EntityType::Brand,
                    display,
                    &[folded[index].clone(), surfaces[index].clone()],
                    Vec::new(),
                );
            } else if is_model_candidate(&surfaces[index], &folded[index]) {
                add_seed(
                    seeds,
                    EntityType::Model,
                    &surfaces[index],
                    &[folded[index].clone()],
                    Vec::new(),
                );
            }
            index += 1;
        }
    }
}

fn split_number(text: &str) -> Option<(f64, String)> {
    let text = text.trim();
    let mut end = 0usize;
    for (index, ch) in text.char_indices() {
        if ch.is_ascii_digit() || ch == '.' || ch == ',' {
            end = index + ch.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        return None;
    }
    let value = text[..end].replace(',', ".").parse::<f64>().ok()?;
    Some((value, text[end..].trim().to_string()))
}

fn numeric_attribute(key: &str, value: &AttributeValue) -> Option<(AttributeId, Value)> {
    let folded = fold_name(key);
    let canonical = NUMERIC_KEYS
        .iter()
        .find(|(candidate, _)| fold_name(candidate) == folded)
        .map(|(_, canonical)| *canonical)?;
    let converted = match value {
        AttributeValue::Number { value, unit } => Value::Number(*value, fold_name(unit)),
        AttributeValue::Text(text) => {
            let (value, unit) = split_number(text)?;
            Value::Number(value, fold_name(&unit))
        }
    };
    Some((canonical.to_string(), converted))
}

fn numeric_attributes(document: &Document) -> Vec<(AttributeId, Value)> {
    document
        .attributes
        .iter()
        .filter_map(|(key, value)| numeric_attribute(key, value))
        .collect()
}

fn relation_attributes(document: &Document) -> Vec<(RelationType, &str, &AttributeValue)> {
    document
        .attributes
        .iter()
        .filter_map(|(key, value)| {
            let folded = fold_name(key);
            RELATION_KEYS
                .iter()
                .find(|(candidate, _)| fold_name(candidate) == folded)
                .map(|(_, relation_type)| (*relation_type, key.as_str(), value))
        })
        .collect()
}

/// Явное значение атрибута связи: одно или несколько имён/идентификаторов.
fn relation_targets(value: &AttributeValue) -> Vec<String> {
    match value {
        AttributeValue::Text(text) => text
            .split([',', ';', '|'])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect(),
        AttributeValue::Number { value, .. } if value.fract() == 0.0 && *value >= 0.0 => {
            vec![format!("{}", *value as u64)]
        }
        _ => Vec::new(),
    }
}

/// Выделяет идентификатор, разрешая редкие коллизии хеша по отсортированным ключам.
fn allocate_id(used: &mut BTreeMap<EntityId, EntityKey>, key: &EntityKey) -> EntityId {
    let entity_type = entity_type_from_tag(key.0).expect("entity type tag is valid");
    let mut salt = 0u32;
    loop {
        let id = stable_id_with_salt(entity_type, &key.1, salt);
        match used.get(&id) {
            None => {
                used.insert(id, key.clone());
                return id;
            }
            Some(existing) if existing == key => return id,
            Some(_) => {
                salt = salt
                    .checked_add(1)
                    .expect("entity id collision salt exhausted")
            }
        }
    }
}

/// Граф знаний каталога: сущности и явные связи между ними.
#[derive(Clone, Debug)]
pub struct KnowledgeIndex {
    entities: Vec<Entity>,
    relations: RelationIndex,
    by_name: BTreeMap<String, EntityId>,
    by_id: HashMap<EntityId, usize>,
}

impl KnowledgeIndex {
    /// Строит граф из канонических документов. Вывод детерминирован.
    pub fn from_documents(documents: &[Document]) -> Self {
        let mut seeds: BTreeMap<EntityKey, EntitySeed> = BTreeMap::new();
        let mut product_keys: BTreeMap<usize, EntityKey> = BTreeMap::new();

        for (doc_index, document) in documents.iter().enumerate() {
            if !document.category.trim().is_empty() {
                let category = document.category.trim();
                let mut aliases = vec![fold_name(category)];
                aliases.extend(
                    surface_tokens(category)
                        .iter()
                        .map(|token| fold_name(token)),
                );
                add_seed(
                    &mut seeds,
                    EntityType::Category,
                    category,
                    &aliases,
                    Vec::new(),
                );
            }

            extract_title_entities(&mut seeds, &document.title, &document.sku);

            let product_name = if !document.title.trim().is_empty() {
                document.title.trim().to_string()
            } else if !document.sku.trim().is_empty() {
                document.sku.trim().to_string()
            } else {
                format!("document-{}", document.id)
            };
            let aliases = if document.sku.trim().is_empty()
                || fold_name(&document.sku) == fold_name(&product_name)
            {
                Vec::new()
            } else {
                vec![document.sku.trim().to_string()]
            };
            let product_key = entity_key(EntityType::Product, &product_name);
            add_seed(
                &mut seeds,
                EntityType::Product,
                &product_name,
                &aliases,
                numeric_attributes(document),
            );
            product_keys.insert(doc_index, product_key);
        }

        let mut entities = Vec::with_capacity(seeds.len());
        let mut ids: BTreeMap<EntityKey, EntityId> = BTreeMap::new();
        let mut used: BTreeMap<EntityId, EntityKey> = BTreeMap::new();
        for (key, seed) in &seeds {
            let id = allocate_id(&mut used, key);
            ids.insert(key.clone(), id);
            let mut attributes = seed.attributes.clone();
            attributes.sort_by(|left, right| {
                left.0
                    .cmp(&right.0)
                    .then_with(|| format!("{:?}", left.1).cmp(&format!("{:?}", right.1)))
            });
            entities.push(Entity::new(
                id,
                entity_type_from_tag(key.0).expect("entity type tag is valid"),
                key.1.clone(),
                seed.aliases.iter().cloned().collect(),
                attributes,
            ));
        }
        entities.sort_by_key(|entity| entity.id);

        let mut by_name: BTreeMap<String, EntityId> = BTreeMap::new();
        for entity in &entities {
            by_name
                .entry(fold_name(&entity.canonical_name))
                .or_insert(entity.id);
            for alias in &entity.aliases {
                by_name.entry(fold_name(alias)).or_insert(entity.id);
            }
        }

        // Единственный источник связей — явные атрибуты. Совпадения слов,
        // общие категории и близость в каталоге здесь не рассматриваются.
        let mut relations = RelationIndex::new();
        for (doc_index, document) in documents.iter().enumerate() {
            let Some(product_key) = product_keys.get(&doc_index) else {
                continue;
            };
            let Some(&source_id) = ids.get(product_key) else {
                continue;
            };
            for (relation_type, key, value) in relation_attributes(document) {
                for target in relation_targets(value) {
                    let target_id = if let Ok(id) = target.parse::<u64>() {
                        if used.contains_key(&id) {
                            id
                        } else {
                            continue;
                        }
                    } else if let Some(&id) = by_name.get(&fold_name(&target)) {
                        id
                    } else {
                        // Цель названа явно, но отсутствует в каталоге: создаём
                        // минимальную сущность-заглушку, связь остаётся явной.
                        let target_key = entity_key(EntityType::Product, &target);
                        let id = allocate_id(&mut used, &target_key);
                        ids.insert(target_key, id);
                        entities.push(Entity::new(
                            id,
                            EntityType::Product,
                            target.clone(),
                            vec![fold_name(&target)],
                            Vec::new(),
                        ));
                        by_name.insert(fold_name(&target), id);
                        id
                    };
                    relations.insert(Relation {
                        source_id,
                        target_id,
                        relation_type,
                        confidence: 1.0,
                        provenance: format!("{}:{}", document.id, key),
                    });
                }
            }
        }
        entities.sort_by_key(|entity| entity.id);

        let by_id = entities
            .iter()
            .enumerate()
            .map(|(index, entity)| (entity.id, index))
            .collect();
        Self {
            entities,
            relations,
            by_name,
            by_id,
        }
    }

    /// Прямой доступ к сущности по ID без линейного поиска.
    pub fn entity_by_id(&self, id: EntityId) -> Option<&Entity> {
        self.by_id.get(&id).map(|index| &self.entities[*index])
    }

    /// Поиск сущности по каноническому имени или псевдониму без учёта регистра.
    pub fn entity(&self, name: &str) -> Option<&Entity> {
        self.by_name
            .get(&fold_name(name))
            .and_then(|id| {
                self.entities
                    .binary_search_by_key(id, |entity| entity.id)
                    .ok()
            })
            .map(|position| &self.entities[position])
    }

    /// Исходящие связи заданного типа: `(id цели, уверенность)`.
    pub fn relations(&self, source: EntityId, relation: RelationType) -> Vec<(EntityId, f32)> {
        self.relations.relations(source, relation)
    }

    /// Все сущности в детерминированном порядке id.
    pub fn entities(&self) -> &[Entity] {
        &self.entities
    }

    /// Доступ к индексу связей (включая `provenance`) для проверки и отладки.
    pub fn relation_index(&self) -> &RelationIndex {
        &self.relations
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(
        id: u64,
        title: &str,
        sku: &str,
        category: &str,
        attributes: Vec<(String, AttributeValue)>,
    ) -> Document {
        Document {
            id,
            title: title.to_string(),
            sku: sku.to_string(),
            description: String::new(),
            category: category.to_string(),
            attributes,
        }
    }

    fn number(value: f64, unit: &str) -> AttributeValue {
        AttributeValue::Number {
            value,
            unit: unit.to_string(),
        }
    }

    fn catalogue() -> Vec<Document> {
        vec![
            document(
                10,
                "Сервер Kingston DDR5 64GB",
                "SRV-KING-64",
                "Серверное оборудование",
                vec![
                    ("price".to_string(), number(299_990.0, "RUB")),
                    ("watt".to_string(), number(800.0, "W")),
                    ("gb".to_string(), number(64.0, "GB")),
                ],
            ),
            document(
                11,
                "Видеокарта ASUS RTX4060",
                "ASU-4060",
                "Видеокарты",
                vec![(
                    "цена".to_string(),
                    AttributeValue::Text("79990 ₽".to_string()),
                )],
            ),
        ]
    }

    #[test]
    fn extracts_categories_brands_models_and_numeric_attributes() {
        let index = KnowledgeIndex::from_documents(&catalogue());
        assert_eq!(
            index
                .entity("СЕРВЕРНОЕ ОБОРУДОВАНИЕ")
                .map(|e| e.entity_type),
            Some(EntityType::Category)
        );
        assert_eq!(
            index.entity("kingston").map(|e| e.entity_type),
            Some(EntityType::Brand)
        );
        assert_eq!(
            index.entity("AsUs").map(|e| e.entity_type),
            Some(EntityType::Brand)
        );
        assert_eq!(
            index.entity("ddr5").map(|e| e.entity_type),
            Some(EntityType::Model)
        );
        assert_eq!(
            index.entity("RTX4060").map(|e| e.entity_type),
            Some(EntityType::Model)
        );
        assert!(index.entity("64gb").is_none(), "число с единицей не модель");

        let product = index.entity("Сервер Kingston DDR5 64GB").expect("product");
        assert_eq!(product.entity_type, EntityType::Product);
        assert_eq!(
            product.attribute("price"),
            Some(&Value::Number(299_990.0, "rub".to_string()))
        );
        assert_eq!(
            product.attribute("watt"),
            Some(&Value::Number(800.0, "w".to_string()))
        );
        assert_eq!(
            product.attribute("gb"),
            Some(&Value::Number(64.0, "gb".to_string()))
        );
        assert!(
            index.entity("SRV-KING-64").is_some(),
            "SKU — псевдоним товара"
        );

        let gpu = index.entity("Видеокарта ASUS RTX4060").expect("gpu");
        assert_eq!(
            gpu.attribute("price"),
            Some(&Value::Number(79_990.0, "₽".to_string()))
        );
    }

    #[test]
    fn alias_lookup_is_case_insensitive_and_stable() {
        let index = KnowledgeIndex::from_documents(&catalogue());
        let kingston = index.entity("kingston").expect("brand");
        assert!(kingston.matches_name("KINGSTON"));
        assert_eq!(index.entity("KINGSTON").map(|e| e.id), Some(kingston.id));
        let again = KnowledgeIndex::from_documents(&catalogue());
        assert_eq!(
            index.entity("kingston").map(|e| e.id),
            again.entity("kingston").map(|e| e.id)
        );
    }

    #[test]
    fn relations_come_only_from_explicit_attributes_and_keep_provenance() {
        let documents = vec![document(
            42,
            "Сервер Dell",
            "DL-1",
            "Серверное оборудование",
            vec![
                (
                    "compatible_with".to_string(),
                    AttributeValue::Text("Kingston".to_string()),
                ),
                (
                    "alternative_to".to_string(),
                    AttributeValue::Text("HPE".to_string()),
                ),
                (
                    "component_of".to_string(),
                    AttributeValue::Text("Серверное оборудование".to_string()),
                ),
                (
                    "hosts".to_string(),
                    AttributeValue::Text("VM-1".to_string()),
                ),
            ],
        )];
        let mut documents = documents;
        // Бренд присутствует в каталоге — ссылка по id ниже должна найти его.
        documents.push(document(
            44,
            "Модуль Kingston DDR4",
            "K-44",
            "Память",
            Vec::new(),
        ));
        let index = KnowledgeIndex::from_documents(&documents);
        let source = index.entity("Сервер Dell").expect("source").id;
        let kingston = index.entity("Kingston").expect("target").id;
        let category = index.entity("Серверное оборудование").expect("category").id;

        assert_eq!(
            index.relations(source, RelationType::Compatible),
            vec![(kingston, 1.0)]
        );
        assert_eq!(
            index.relations(source, RelationType::Component),
            vec![(category, 1.0)]
        );
        let alternative = index.entity("HPE").expect("alternative target").id;
        let hosted = index.entity("VM-1").expect("hosts target").id;
        assert_eq!(
            index.relations(source, RelationType::Alternative),
            vec![(alternative, 1.0)]
        );
        assert_eq!(
            index.relations(source, RelationType::Hosts),
            vec![(hosted, 1.0)]
        );

        let provenance: BTreeSet<&str> = index
            .relation_index()
            .iter()
            .map(|relation| relation.provenance.as_str())
            .collect();
        assert_eq!(
            provenance,
            BTreeSet::from([
                "42:compatible_with",
                "42:alternative_to",
                "42:component_of",
                "42:hosts",
            ])
        );
        // Идентификатор в значении атрибута тоже допустим.
        let docs = vec![document(
            43,
            "Сервер Dell Kingston",
            "DL-1",
            "",
            vec![(
                "hosts".to_string(),
                AttributeValue::Number {
                    value: kingston as f64,
                    unit: String::new(),
                },
            )],
        )];
        let by_id = KnowledgeIndex::from_documents(&docs);
        let source = by_id.entity("Сервер Dell Kingston").expect("source").id;
        assert_eq!(
            by_id.relations(source, RelationType::Hosts),
            vec![(kingston, 1.0)]
        );

        // Неизвестный id не порождает фантомную сущность и связь.
        let unknown = vec![document(
            45,
            "Сервер Dell",
            "DL-1",
            "",
            vec![(
                "hosts".to_string(),
                AttributeValue::Number {
                    value: 9_007_199_254_740_993.0,
                    unit: String::new(),
                },
            )],
        )];
        let ignored = KnowledgeIndex::from_documents(&unknown);
        let source = ignored.entity("Сервер Dell").expect("source").id;
        assert!(ignored.relations(source, RelationType::Hosts).is_empty());
        assert_eq!(ignored.entities().len(), 2);
    }

    #[test]
    fn no_relations_from_word_co_occurrence() {
        let documents = vec![
            document(
                1,
                "Сервер Kingston Dell",
                "KD-1",
                "Серверное оборудование",
                Vec::new(),
            ),
            document(
                2,
                "Сервер HPE Kingston",
                "HK-1",
                "Серверное оборудование",
                Vec::new(),
            ),
        ];
        let index = KnowledgeIndex::from_documents(&documents);
        assert!(index.relation_index().is_empty());
        for entity in index.entities() {
            for relation in [
                RelationType::Compatible,
                RelationType::Alternative,
                RelationType::Component,
                RelationType::Hosts,
            ] {
                assert!(index.relations(entity.id, relation).is_empty());
            }
        }
    }

    #[test]
    fn output_is_invariant_to_document_order() {
        let mut forward = catalogue();
        let mut reverse = forward.clone();
        reverse.reverse();
        let left = KnowledgeIndex::from_documents(&forward);
        let right = KnowledgeIndex::from_documents(&reverse);
        let signature = |index: &KnowledgeIndex| -> Vec<(EntityId, String, Vec<String>)> {
            index
                .entities()
                .iter()
                .map(|entity| {
                    (
                        entity.id,
                        entity.canonical_name.clone(),
                        entity.aliases.clone(),
                    )
                })
                .collect()
        };
        assert_eq!(signature(&left), signature(&right));
        forward.push(document(
            12,
            "Сервер Dell",
            "DL-1",
            "Серверное оборудование",
            vec![(
                "compatible_with".to_string(),
                AttributeValue::Text("Kingston".to_string()),
            )],
        ));
        reverse.insert(0, forward.last().expect("added").clone());
        let left = KnowledgeIndex::from_documents(&forward);
        let right = KnowledgeIndex::from_documents(&reverse);
        assert_eq!(signature(&left), signature(&right));
        assert_eq!(left.relation_index().len(), right.relation_index().len());
        for relation in left.relation_index().iter() {
            assert!(right.relation_index().iter().any(|other| other == relation));
        }
    }
}
