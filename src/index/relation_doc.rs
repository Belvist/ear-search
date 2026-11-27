//! Обратный индекс явных предметных связей по EntityId/имени цели.

use crate::compiler::ast::RelationType;
use crate::document::{AttributeValue, Document};
use crate::knowledge::entity::fold_name;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub struct RelationDocIndex {
    by_target: BTreeMap<(String, String), Vec<u32>>,
}

fn attribute_for(relation: RelationType) -> &'static str {
    match relation {
        RelationType::Alternative => "alternative_to",
        RelationType::Compatible => "compatible_with",
        RelationType::Component => "component_of",
        RelationType::Hosts => "hosts",
    }
}

impl RelationDocIndex {
    pub fn build(documents: &[Document]) -> Self {
        let mut by_target = BTreeMap::new();
        for (doc_index, document) in documents.iter().enumerate() {
            for (key, value) in &document.attributes {
                if let AttributeValue::Text(target) = value {
                    by_target
                        .entry((fold_name(key), fold_name(target)))
                        .or_insert_with(Vec::new)
                        .push(doc_index as u32);
                }
            }
        }
        Self { by_target }
    }

    /// Все документы, явно объявившие связь данного типа.
    pub fn all_with_relation(&self, relation: RelationType) -> Vec<u32> {
        let key = fold_name(attribute_for(relation));
        let mut result = Vec::new();
        for ((stored_key, _), docs) in &self.by_target {
            if stored_key == &key {
                result.extend(docs.iter().copied());
            }
        }
        result.sort_unstable();
        result.dedup();
        result
    }

    /// Документы, явно объявившие связь с одной из целей.
    pub fn lookup(&self, relation: RelationType, targets: &[String]) -> Vec<u32> {
        let key = fold_name(attribute_for(relation));
        let mut result = Vec::new();
        let folded_targets: Vec<String> = targets.iter().map(|target| fold_name(target)).collect();
        for ((stored_key, stored_target), docs) in &self.by_target {
            if stored_key != &key {
                continue;
            }
            if folded_targets.iter().any(|target| {
                if target == stored_target {
                    return true;
                }
                // Токенное сравнение: `HPE` не должен соответствовать `HP`.
                let target_tokens = crate::document::tokenize(target);
                let stored_tokens = crate::document::tokenize(stored_target);
                target_tokens
                    .iter()
                    .any(|token| token.chars().count() >= 3 && stored_tokens.contains(token))
            }) {
                result.extend(docs.iter().copied());
            }
        }
        result.sort_unstable();
        result.dedup();
        result
    }
}
