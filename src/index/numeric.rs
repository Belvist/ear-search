//! Числовой и категорийный индексы для жёстких фильтров.

use crate::document::{AttributeValue, Document};
use std::collections::BTreeMap;

/// Замкнутый диапазон числового атрибута.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumericRange {
    pub min: f64,
    pub max: f64,
}

impl NumericRange {
    pub fn contains(&self, value: f64) -> bool {
        value >= self.min && value <= self.max
    }
}

/// Отсортированные пары (значение, индекс документа).
#[derive(Clone, Debug, Default)]
pub struct NumericIndex {
    values: Vec<(f64, u32)>,
}

impl NumericIndex {
    pub fn build(documents: &[Document], attribute: &str) -> Self {
        let mut values = Vec::new();
        for (doc_index, document) in documents.iter().enumerate() {
            for (key, value) in &document.attributes {
                if key == attribute {
                    if let AttributeValue::Number { value, .. } = value {
                        values.push((*value, doc_index as u32));
                    }
                }
            }
        }
        values.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        Self { values }
    }

    /// Индексы документов со значением в диапазоне, в порядке документа.
    pub fn matches(&self, range: &NumericRange) -> Vec<u32> {
        let mut result: Vec<u32> = self
            .values
            .iter()
            .filter(|(value, _)| range.contains(*value))
            .map(|(_, doc_index)| *doc_index)
            .collect();
        result.sort_unstable();
        result.dedup();
        result
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// Простой bitmap по категориям; заменяет Roaring до измеренной необходимости.
#[derive(Clone, Debug, Default)]
pub struct CategoryIndex {
    bitmaps: BTreeMap<String, Vec<u64>>,
}

impl CategoryIndex {
    pub fn build(documents: &[Document]) -> Self {
        let mut bitmaps: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        for (doc_index, document) in documents.iter().enumerate() {
            let bitmap = bitmaps.entry(document.category.clone()).or_default();
            let word = doc_index / 64;
            let bit = doc_index % 64;
            if bitmap.len() <= word {
                bitmap.resize(word + 1, 0);
            }
            bitmap[word] |= 1u64 << bit;
        }
        Self { bitmaps }
    }

    /// Объединение категорий (OR), в порядке документа.
    pub fn matches(&self, categories: &[String]) -> Vec<u32> {
        let mut result = Vec::new();
        for category in categories {
            let Some(bitmap) = self.bitmaps.get(category) else {
                continue;
            };
            for (word, bits) in bitmap.iter().enumerate() {
                let mut remaining = *bits;
                while remaining != 0 {
                    let bit = remaining.trailing_zeros() as usize;
                    let doc_index = word * 64 + bit;
                    if doc_index < u32::MAX as usize {
                        result.push(doc_index as u32);
                    }
                    remaining &= remaining - 1;
                }
            }
        }
        result.sort_unstable();
        result.dedup();
        result
    }

    pub fn categories(&self) -> impl Iterator<Item = &str> {
        self.bitmaps.keys().map(String::as_str)
    }
}
