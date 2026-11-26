//! Эталонная реализация полного перебора.
//!
//! Используется только для проверки оптимизированного индекса: любая будущая
//! оптимизация обязана давать те же результаты на случайных наборах документов.

use super::{score_idf, score_tf, sort_hits, Hit};
use crate::document::{tokenize, Document};
use std::collections::{BTreeMap, HashSet};

/// Полный перебор всех документов с той же функцией ранжирования, что и индекс.
pub fn brute_force_search(documents: &[Document], terms: &[String]) -> Vec<Hit> {
    let mut scores: BTreeMap<usize, f32> = BTreeMap::new();
    let mut seen = HashSet::new();

    for term in terms {
        if !seen.insert(term.as_str()) {
            continue;
        }
        let mut document_frequency = 0usize;
        let mut per_document: Vec<(usize, usize)> = Vec::new();
        for (doc_index, document) in documents.iter().enumerate() {
            let count = document
                .text_fields()
                .iter()
                .flat_map(|field| tokenize(field))
                .filter(|token| token.as_str() == term.as_str())
                .count();
            if count > 0 {
                document_frequency += 1;
                per_document.push((doc_index, count));
            }
        }
        if document_frequency == 0 {
            continue;
        }
        let idf = score_idf(documents.len(), document_frequency);
        for (doc_index, count) in per_document {
            let tf = score_tf(count);
            *scores.entry(doc_index).or_insert(0.0) += tf * idf;
        }
    }

    let doc_ids: Vec<u64> = documents.iter().map(|document| document.id).collect();
    sort_hits(scores, &doc_ids)
}
