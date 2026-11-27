//! Типизированные связи между сущностями и компактный индекс связей.
//!
//! Индекс хранит одну запись на тройку `(источник, тип, цель)` в `BTreeMap`:
//! обход детерминирован, дубликаты сходятся к максимальной уверенности,
//! а при равенстве — к лексикографически меньшему `provenance`.

use crate::compiler::ast::{EntityId, RelationType};
use std::collections::BTreeMap;

/// Связь между сущностями. `provenance` — документ и атрибут, её породивший.
#[derive(Clone, Debug, PartialEq)]
pub struct Relation {
    pub source_id: EntityId,
    pub target_id: EntityId,
    pub relation_type: RelationType,
    pub confidence: f32,
    pub provenance: String,
}

/// Стабильная метка типа связи (порядок объявления в замороженном контракте).
pub fn relation_type_tag(relation_type: RelationType) -> u8 {
    match relation_type {
        RelationType::Alternative => 0,
        RelationType::Compatible => 1,
        RelationType::Component => 2,
        RelationType::Hosts => 3,
    }
}

/// Обратное преобразование метки типа связи.
pub fn relation_type_from_tag(tag: u8) -> Option<RelationType> {
    match tag {
        0 => Some(RelationType::Alternative),
        1 => Some(RelationType::Compatible),
        2 => Some(RelationType::Component),
        3 => Some(RelationType::Hosts),
        _ => None,
    }
}

type RelationKey = (EntityId, u8, EntityId);

fn key_of(relation: &Relation) -> RelationKey {
    (
        relation.source_id,
        relation_type_tag(relation.relation_type),
        relation.target_id,
    )
}

/// Компактный in-memory индекс с детерминированным порядком обхода.
#[derive(Clone, Debug, Default)]
pub struct RelationIndex {
    by_key: BTreeMap<RelationKey, Relation>,
}

impl RelationIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Вставляет связь. Возвращает `true`, если запись появилась или обновилась.
    pub fn insert(&mut self, relation: Relation) -> bool {
        let key = key_of(&relation);
        match self.by_key.get_mut(&key) {
            Some(existing) => {
                // Новый результат побеждает при большей уверенности; при равенстве
                // побеждает лексикографически меньший provenance.
                let better = existing
                    .confidence
                    .total_cmp(&relation.confidence)
                    .then_with(|| relation.provenance.cmp(&existing.provenance))
                    == std::cmp::Ordering::Less;
                if better {
                    *existing = relation;
                }
                better
            }
            None => {
                self.by_key.insert(key, relation);
                true
            }
        }
    }

    /// Исходящие связи заданного типа: уверенность по убыванию, затем id цели.
    pub fn relations(&self, source: EntityId, relation: RelationType) -> Vec<(EntityId, f32)> {
        let tag = relation_type_tag(relation);
        let mut found: Vec<(EntityId, f32)> = self
            .by_key
            .range((source, tag, 0)..=(source, tag, EntityId::MAX))
            .map(|(_, relation)| (relation.target_id, relation.confidence))
            .collect();
        found.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        found
    }

    /// Все связи в детерминированном порядке ключей.
    pub fn iter(&self) -> impl Iterator<Item = &Relation> {
        self.by_key.values()
    }

    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relation(source: EntityId, target: EntityId, provenance: &str, confidence: f32) -> Relation {
        Relation {
            source_id: source,
            target_id: target,
            relation_type: RelationType::Compatible,
            confidence,
            provenance: provenance.to_string(),
        }
    }

    #[test]
    fn keeps_max_confidence_and_smallest_provenance() {
        let mut index = RelationIndex::new();
        assert!(index.insert(relation(1, 2, "10:compatible_with", 0.6)));
        assert!(index.insert(relation(1, 2, "11:compatible_with", 0.9)));
        assert!(index.insert(relation(1, 2, "00:compatible_with", 0.9)));
        assert!(!index.insert(relation(1, 2, "zz:compatible_with", 0.1)));
        assert_eq!(index.len(), 1);
        let stored = index.iter().next().expect("relation");
        assert_eq!(stored.confidence, 0.9);
        assert_eq!(stored.provenance, "00:compatible_with");
    }

    #[test]
    fn outgoing_relations_are_sorted_and_typed() {
        let mut index = RelationIndex::new();
        index.insert(relation(1, 9, "a", 0.4));
        index.insert(relation(1, 8, "b", 0.8));
        index.insert(relation(1, 7, "c", 0.8));
        index.insert(Relation {
            relation_type: RelationType::Hosts,
            target_id: 5,
            ..relation(1, 5, "d", 1.0)
        });
        assert_eq!(
            index.relations(1, RelationType::Compatible),
            vec![(7, 0.8), (8, 0.8), (9, 0.4)]
        );
        assert_eq!(index.relations(1, RelationType::Hosts), vec![(5, 1.0)]);
        assert!(index.relations(2, RelationType::Compatible).is_empty());
    }
}
