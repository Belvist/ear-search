//! Минимальный поисковый API блока 1: индекс на диске, поиск по всем
//! интерпретациям запроса.

use crate::document::{self, documents_fingerprint, Document};
use crate::index::{Hit, Index, IndexError};
use crate::language::{self, Context, MIN_ALTERNATIVE_CONFIDENCE};
use crate::storage::{self, StorageError};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::Path;

#[derive(Debug)]
pub enum EngineError {
    Storage(StorageError),
    Index(IndexError),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Storage(error) => write!(f, "{error}"),
            EngineError::Index(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<StorageError> for EngineError {
    fn from(error: StorageError) -> Self {
        EngineError::Storage(error)
    }
}

impl From<IndexError> for EngineError {
    fn from(error: IndexError) -> Self {
        EngineError::Index(error)
    }
}

/// Движок с одним источником истины: документы и индекс из одного набора.
pub struct SearchEngine {
    documents: Vec<Document>,
    index: Index,
}

impl SearchEngine {
    /// Загружает подходящий snapshot или строит и сохраняет новый.
    /// Snapshot считается устаревшим при изменении id **или содержимого**.
    pub fn open_or_build(index_path: &Path, documents: Vec<Document>) -> Result<Self, EngineError> {
        let ids: Vec<u64> = documents.iter().map(|document| document.id).collect();
        let fingerprint = documents_fingerprint(&documents);
        let index = match storage::read_snapshot(index_path)? {
            Some(bytes) => match Index::from_bytes(&bytes) {
                Ok(index)
                    if index.doc_ids() == ids.as_slice()
                        && index.fingerprint() == Some(fingerprint) =>
                {
                    index
                }
                _ => rebuild(&documents, index_path)?,
            },
            None => rebuild(&documents, index_path)?,
        };
        Ok(Self { documents, index })
    }

    /// Возвращает документы в порядке убывания оценки.
    ///
    /// Каждая интерпретация запроса даёт свой список кандидатов; для документа
    /// берётся максимальная оценка, чтобы варианты не складывали доказательства.
    pub fn search(&self, raw_query: &str, context: Context) -> Vec<Hit> {
        let normalized = language::normalize(raw_query, context);
        let mut variants: Vec<Vec<String>> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        let mut add_variant = |text: &str| {
            let terms = document::tokenize(text);
            if terms.is_empty() {
                return;
            }
            let key = terms.join("\u{1f}");
            if seen.insert(key) {
                variants.push(terms);
            }
        };
        add_variant(&normalized.original);
        add_variant(&normalized.canonical);
        for interpretation in &normalized.alternatives {
            if interpretation.confidence >= MIN_ALTERNATIVE_CONFIDENCE {
                add_variant(&interpretation.text);
            }
        }

        let mut best: BTreeMap<u64, f32> = BTreeMap::new();
        for terms in variants {
            for hit in self.index.search(&terms) {
                let entry = best.entry(hit.doc_id).or_insert(f32::NEG_INFINITY);
                if hit.score > *entry {
                    *entry = hit.score;
                }
            }
        }

        let mut hits: Vec<Hit> = best
            .into_iter()
            .map(|(doc_id, score)| Hit { doc_id, score })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        hits
    }

    pub fn documents(&self) -> &[Document] {
        &self.documents
    }

    pub fn index(&self) -> &Index {
        &self.index
    }
}

fn rebuild(documents: &[Document], index_path: &Path) -> Result<Index, EngineError> {
    let index = Index::build(documents);
    storage::write_snapshot(index_path, &index.to_bytes())?;
    Ok(index)
}
