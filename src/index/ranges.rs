//! Разреженные метаданные общих диапазонов внутренних doc_id.
//!
//! Для каждого термина и диапазона хранится максимальный вклад BM25F.
//! Сумма таких максимумов — безопасная верхняя оценка любого документа
//! диапазона: отдельный term contribution не зависит от других терминов.

use crate::index::Index;
use crate::knowledge::entity::fold_name;
use std::collections::BTreeMap;

pub const DEFAULT_RANGE_SIZE: usize = 256;

pub fn range_size_from_env() -> usize {
    std::env::var("EAR_RANGE_SIZE")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_RANGE_SIZE)
}

pub fn range_of(doc_index: u32, size: usize) -> usize {
    doc_index as usize / size
}

#[derive(Clone, Debug)]
pub struct RangeIndex {
    size: usize,
    maxima: BTreeMap<String, Vec<f32>>,
    doc_count: usize,
}

impl RangeIndex {
    pub fn build(index: &Index, size: usize) -> Self {
        assert!(size > 0, "range size must be positive");
        let doc_count = index.doc_count();
        let range_count = doc_count.div_ceil(size);
        let mut maxima = BTreeMap::new();
        for (term, postings) in index.postings() {
            let mut values = vec![0.0f32; range_count];
            for posting in postings {
                let range = range_of(posting.doc_index, size);
                if range < values.len() {
                    values[range] = values[range].max(posting.contribution);
                }
            }
            maxima.insert(term.clone(), values);
        }
        Self {
            size,
            maxima,
            doc_count,
        }
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn range_count(&self) -> usize {
        self.doc_count.div_ceil(self.size)
    }

    /// Безопасная верхняя оценка суммы вкладов терминов в диапазоне.
    pub fn upper_bound(&self, terms: &[String], range: usize) -> f32 {
        let mut sum = 0.0f32;
        let mut seen = std::collections::HashSet::new();
        for term in terms {
            let key = fold_name(term);
            if !seen.insert(key.clone()) {
                continue;
            }
            if let Some(values) = self.maxima.get(&key) {
                if let Some(value) = values.get(range) {
                    sum += *value;
                }
            }
        }
        sum
    }

    pub fn range_end_doc(&self, range: usize) -> u32 {
        ((range + 1) * self.size).min(self.doc_count) as u32
    }

    pub fn metadata_entries(&self) -> usize {
        self.maxima.values().map(Vec::len).sum()
    }
}
