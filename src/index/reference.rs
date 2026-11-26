//! Эталонные реализации полного перебора для проверки оптимизаций.

use super::bm25f::{contribution, idf, normalized_tf, Bm25fParams, FIELD_COUNT};
use super::{sort_hits, Hit, Index};
use crate::document::{tokenize, Document};
use std::collections::{BTreeMap, HashSet};

/// Полный BM25F перебор по тем же документам и параметрам, что и индекс.
pub fn bm25f_brute_force(index: &Index, documents: &[Document], terms: &[String]) -> Vec<Hit> {
    let params: &Bm25fParams = index.params();
    let averages = index.avg_field_len();
    let mut scores: BTreeMap<usize, f32> = BTreeMap::new();
    let mut seen = HashSet::new();

    for term in terms {
        if !seen.insert(term.as_str()) {
            continue;
        }
        let mut per_document: Vec<(usize, [u32; FIELD_COUNT])> = Vec::new();
        let mut document_frequency = 0usize;
        for (doc_index, document) in documents.iter().enumerate() {
            let mut field_tf = [0u32; FIELD_COUNT];
            for (field, text) in document.text_fields().iter().enumerate() {
                field_tf[field] = tokenize(text)
                    .iter()
                    .filter(|token| token.as_str() == term.as_str())
                    .count() as u32;
            }
            if field_tf.iter().sum::<u32>() > 0 {
                document_frequency += 1;
                per_document.push((doc_index, field_tf));
            }
        }
        if document_frequency == 0 {
            continue;
        }
        let term_idf = idf(documents.len(), document_frequency);
        for (doc_index, field_tf) in per_document {
            let lengths = index
                .doc_len(doc_index)
                .expect("reference uses the same documents as the index");
            let normalized = normalized_tf(field_tf, lengths, averages, params);
            *scores.entry(doc_index).or_insert(0.0) += contribution(normalized, term_idf, params);
        }
    }

    let doc_ids: Vec<u64> = documents.iter().map(|document| document.id).collect();
    sort_hits(scores, &doc_ids)
}
