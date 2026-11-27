//! Индекс структурированных атрибутов: без обхода каталога в запросе.

use crate::compiler::ast::{Range, Value};
use crate::document::{tokenize, AttributeValue, Document};
use crate::knowledge::entity::fold_name;
use std::collections::{BTreeMap, HashSet};

fn canonical_key(key: &str) -> String {
    match fold_name(key).as_str() {
        "gb" | "capacity" | "объем" | "объём" | "memory_gb" => "memory".to_string(),
        "watt" | "вт" | "power_w" => "power".to_string(),
        "цена" | "cost" | "rub" => "price".to_string(),
        other => other.to_string(),
    }
}

#[derive(Clone, Debug, Default)]
pub struct AttributeIndex {
    text: BTreeMap<(String, String), Vec<u32>>,
    numbers: BTreeMap<String, Vec<(f64, u32)>>,
    present: BTreeMap<String, Vec<u32>>,
}

impl AttributeIndex {
    pub fn key_matches(name: &str, key: &str) -> bool {
        canonical_key(name) == canonical_key(key)
    }

    pub fn build(documents: &[Document]) -> Self {
        let mut index = Self::default();
        for (doc_index, document) in documents.iter().enumerate() {
            index
                .text
                .entry(("category".to_string(), fold_name(&document.category)))
                .or_default()
                .push(doc_index as u32);
            let mut brand_tokens: Vec<String> = tokenize(&document.sku)
                .into_iter()
                .chain(tokenize(&document.title))
                .filter(|token| {
                    token.chars().count() >= 2 && token.chars().any(|ch| ch.is_alphabetic())
                })
                .collect();
            brand_tokens.sort();
            brand_tokens.dedup();
            for token in brand_tokens {
                index
                    .text
                    .entry(("brand".to_string(), token))
                    .or_default()
                    .push(doc_index as u32);
            }
            for (key, value) in &document.attributes {
                let key = canonical_key(key);
                index
                    .present
                    .entry(key.clone())
                    .or_default()
                    .push(doc_index as u32);
                match value {
                    AttributeValue::Text(text) => {
                        index
                            .text
                            .entry((key, fold_name(text)))
                            .or_default()
                            .push(doc_index as u32);
                    }
                    AttributeValue::Number { value, .. } => {
                        index
                            .numbers
                            .entry(key)
                            .or_default()
                            .push((*value, doc_index as u32));
                    }
                }
            }
        }
        for values in index.numbers.values_mut() {
            values.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        }
        index
    }

    pub fn equals(&self, key: &str, value: &Value) -> Vec<u32> {
        let key = canonical_key(key);
        match value {
            Value::Text(text) => self
                .text
                .get(&(key, fold_name(text)))
                .cloned()
                .unwrap_or_default(),
            Value::Number(number, _) => self
                .numbers
                .get(&key)
                .map(|values| {
                    values
                        .iter()
                        .filter(|(actual, _)| (actual - number).abs() < 1e-9)
                        .map(|(_, doc)| *doc)
                        .collect()
                })
                .unwrap_or_default(),
            Value::Bool(_) => Vec::new(),
        }
    }

    pub fn in_range(&self, key: &str, range: &Range) -> Vec<u32> {
        self.numbers
            .get(&canonical_key(key))
            .map(|values| {
                // values отсортированы по (value, doc): бинарные границы вместо
                // линейного перебора всего диапазона.
                let start = values.partition_point(|(value, _)| *value < range.min);
                let end = values.partition_point(|(value, _)| *value <= range.max);
                values[start..end].iter().map(|(_, doc)| *doc).collect()
            })
            .unwrap_or_default()
    }

    pub fn present(&self, key: &str) -> Vec<u32> {
        self.present
            .get(&canonical_key(key))
            .cloned()
            .unwrap_or_default()
    }

    pub fn all_distinct(&self) -> HashSet<u32> {
        self.present.values().flatten().copied().collect()
    }
}
