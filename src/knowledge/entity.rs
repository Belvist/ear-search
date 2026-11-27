//! Сущности графа знаний и детерминированные идентификаторы.
//!
//! Идентификатор выводится из контента (тип + каноническое имя), а не из
//! порядка обхода каталога: одинаковая сущность получает одинаковый `EntityId`
//! при любом порядке документов. Коллизии разрешаются в `extraction.rs`
//! детерминированно — по отсортированному множеству ключей.

use crate::compiler::ast::{AttributeId, EntityId, EntityType, Value};
use std::collections::BTreeSet;

/// Сущность каталога: категория, бренд, модель, товар или атрибут.
#[derive(Clone, Debug, PartialEq)]
pub struct Entity {
    pub id: EntityId,
    pub entity_type: EntityType,
    pub canonical_name: String,
    pub aliases: Vec<String>,
    pub attributes: Vec<(AttributeId, Value)>,
}

/// Приводит имя к стабильной форме для сравнения без учёта регистра.
///
/// Сохраняет пробелы как разделители (схлопывает последовательности) и
/// приравнивает `ё` к `е`, как и остальные правила нормализации проекта.
pub fn fold_name(name: &str) -> String {
    let lowered = name.to_lowercase();
    let folded: String = lowered
        .chars()
        .map(|ch| if ch == 'ё' { 'е' } else { ch })
        .collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Стабильная метка типа: используется как часть ключа и идентификатора.
pub fn entity_type_tag(entity_type: EntityType) -> u8 {
    match entity_type {
        EntityType::Category => 0,
        EntityType::Brand => 1,
        EntityType::Model => 2,
        EntityType::Product => 3,
        EntityType::Attribute => 4,
    }
}

/// Обратное преобразование метки типа.
pub fn entity_type_from_tag(tag: u8) -> Option<EntityType> {
    match tag {
        0 => Some(EntityType::Category),
        1 => Some(EntityType::Brand),
        2 => Some(EntityType::Model),
        3 => Some(EntityType::Product),
        4 => Some(EntityType::Attribute),
        _ => None,
    }
}

fn hash_bytes(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash ^= byte as u64;
        *hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(0x1000_0000_01b3);
}

/// Идентификаторы укладываются в 53 бита: `AttributeValue::Number` хранит f64,
/// и только целые до 2^53 переводятся в u64 без потери точности. Именно такие
/// значения атрибутов могут ссылаться на сущность по id.
const ID_MASK: u64 = (1u64 << 53) - 1;

/// Детерминированный идентификатор сущности (FNV-1a, как отпечаток документов).
pub fn stable_id(entity_type: EntityType, canonical_name: &str) -> EntityId {
    stable_id_with_salt(entity_type, canonical_name, 0)
}

/// Вариант с солью — для редкого разрешения коллизий в индексе знаний.
pub fn stable_id_with_salt(entity_type: EntityType, canonical_name: &str, salt: u32) -> EntityId {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    hash_bytes(&mut hash, &[entity_type_tag(entity_type)]);
    hash_bytes(&mut hash, fold_name(canonical_name).as_bytes());
    hash_bytes(&mut hash, &salt.to_le_bytes());
    hash & ID_MASK
}

impl Entity {
    /// Создаёт сущность; псевдонимы сортируются и дедуплицируются.
    pub fn new(
        id: EntityId,
        entity_type: EntityType,
        canonical_name: String,
        aliases: Vec<String>,
        attributes: Vec<(AttributeId, Value)>,
    ) -> Self {
        let canonical_folded = fold_name(&canonical_name);
        let unique: BTreeSet<String> = aliases
            .into_iter()
            .map(|alias| alias.trim().to_string())
            .filter(|alias| !alias.is_empty() && fold_name(alias) != canonical_folded)
            .collect();
        Self {
            id,
            entity_type,
            canonical_name,
            aliases: unique.into_iter().collect(),
            attributes,
        }
    }

    /// Сравнивает имя с каноническим и всеми псевдонимами без учёта регистра.
    pub fn matches_name(&self, name: &str) -> bool {
        let wanted = fold_name(name);
        fold_name(&self.canonical_name) == wanted
            || self.aliases.iter().any(|alias| fold_name(alias) == wanted)
    }

    /// Добавляет псевдоним, сохраняя детерминированный (отсортированный) порядок.
    pub fn add_alias(&mut self, alias: impl Into<String>) {
        let alias = alias.into();
        let alias = alias.trim().to_string();
        if alias.is_empty() {
            return;
        }
        match self.aliases.binary_search(&alias) {
            Ok(_) => {}
            Err(position) => self.aliases.insert(position, alias),
        }
    }

    /// Ищет атрибут по ключу без учёта регистра.
    pub fn attribute(&self, key: &str) -> Option<&Value> {
        let wanted = fold_name(key);
        self.attributes
            .iter()
            .find(|(name, _)| fold_name(name) == wanted)
            .map(|(_, value)| value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_id_depends_on_type_and_name_not_on_order() {
        let category = stable_id(EntityType::Category, "Серверное оборудование");
        let brand = stable_id(EntityType::Brand, "Kingston");
        assert_eq!(
            stable_id(EntityType::Category, "серверное оборудование"),
            category
        );
        assert_ne!(category, brand);
        assert_ne!(brand, stable_id_with_salt(EntityType::Brand, "Kingston", 1));
        assert!(entity_type_from_tag(entity_type_tag(EntityType::Attribute))
            .is_some_and(|kind| kind == EntityType::Attribute));
    }

    #[test]
    fn aliases_are_sorted_unique_and_case_insensitive() {
        let mut entity = Entity::new(
            7,
            EntityType::Brand,
            "Kingston".to_string(),
            vec![
                "kingston".to_string(),
                "KINGSTON".to_string(),
                "Кингстон".to_string(),
            ],
            Vec::new(),
        );
        assert_eq!(entity.aliases, vec!["Кингстон".to_string()]);
        assert!(entity.matches_name("kingston"));
        assert!(entity.matches_name("Кингстон"));
        entity.add_alias("Кингстон");
        entity.add_alias("Кингстон 2");
        assert_eq!(
            entity.aliases,
            vec!["Кингстон".to_string(), "Кингстон 2".to_string()]
        );
    }
}
