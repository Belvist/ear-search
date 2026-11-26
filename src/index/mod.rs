//! Инвертированный, позиционный и префиксный индексы.
//!
//! Индекс детерминирован: одинаковые документы дают байт-в-байт одинаковый
//! файл. Формат описан в `docs/ADR/ADR-0002-index-format.md`.

use crate::compression::{
    decode_delta_sorted, decode_uvarint, encode_delta_sorted, encode_uvarint, DecodeError,
};
use crate::document::{tokenize, Document};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::fmt;

pub mod reference;

const MAGIC: &[u8; 8] = b"EARIDX02";
const MAX_DOCS: usize = 1_000_000_000;
const MAX_TERMS: usize = 50_000_000;
const MAX_TERM_BYTES: usize = 4096;
const MAX_POSITIONS: usize = 1_000_000;

/// Позиция термина в документе (сквозной счётчик по всем текстовым полям).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Posting {
    pub doc_index: u32,
    pub positions: Vec<u32>,
}

/// Инвертированный индекс с позициями.
#[derive(Clone, Debug, Default)]
pub struct Index {
    postings: BTreeMap<String, Vec<Posting>>,
    doc_ids: Vec<u64>,
    doc_len: Vec<u32>,
    fingerprint: Option<u64>,
}

/// Результат поиска с оценкой по базовой функции (tf-idf на блоке 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub doc_id: u64,
    pub score: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexError {
    BadMagic,
    Truncated,
    LimitExceeded,
    InvalidUtf8,
    DuplicateTerm,
    NonMonotonic(DecodeError),
    TrailingBytes,
    TooManyDocuments,
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IndexError::BadMagic => f.write_str("invalid index magic"),
            IndexError::Truncated => f.write_str("truncated index"),
            IndexError::LimitExceeded => f.write_str("index exceeds format limits"),
            IndexError::InvalidUtf8 => f.write_str("term is not valid UTF-8"),
            IndexError::DuplicateTerm => f.write_str("duplicate term in index"),
            IndexError::NonMonotonic(error) => write!(f, "invalid delta stream: {error}"),
            IndexError::TrailingBytes => f.write_str("unexpected trailing bytes"),
            IndexError::TooManyDocuments => f.write_str("document index does not fit u32"),
        }
    }
}

impl std::error::Error for IndexError {}

impl From<DecodeError> for IndexError {
    fn from(error: DecodeError) -> Self {
        IndexError::NonMonotonic(error)
    }
}

fn write_u64_le(value: u64, out: &mut Vec<u8>) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn read_u64_le(data: &[u8], cursor: &mut usize) -> Result<u64, IndexError> {
    let end = cursor.checked_add(8).ok_or(IndexError::Truncated)?;
    let bytes = data.get(*cursor..end).ok_or(IndexError::Truncated)?;
    *cursor += 8;
    let mut array = [0u8; 8];
    array.copy_from_slice(bytes);
    Ok(u64::from_le_bytes(array))
}

fn score_idf(document_count: usize, document_frequency: usize) -> f32 {
    let n = document_count as f64;
    let df = document_frequency as f64;
    ((1.0 + (n - df + 0.5) / (df + 0.5)).ln()) as f32
}

fn score_tf(term_frequency: usize) -> f32 {
    (1.0 + (term_frequency as f64).ln()) as f32
}

fn sort_hits(scores: BTreeMap<usize, f32>, doc_ids: &[u64]) -> Vec<Hit> {
    let mut hits: Vec<Hit> = scores
        .into_iter()
        .map(|(index, score)| Hit {
            doc_id: doc_ids[index],
            score,
        })
        .collect();
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.doc_id.cmp(&b.doc_id))
    });
    hits
}

impl Index {
    /// Строит индекс из канонических документов.
    pub fn build(documents: &[Document]) -> Self {
        assert!(
            documents.len() <= MAX_DOCS && documents.len() <= u32::MAX as usize,
            "document count exceeds index format limits"
        );
        let mut postings: BTreeMap<String, Vec<Posting>> = BTreeMap::new();
        let mut doc_ids = Vec::with_capacity(documents.len());
        let mut doc_len = Vec::with_capacity(documents.len());

        for (doc_index, document) in documents.iter().enumerate() {
            let mut per_term: BTreeMap<String, Vec<u32>> = BTreeMap::new();
            let mut position = 0u32;
            for field in document.text_fields() {
                for token in tokenize(field) {
                    assert!(
                        token.len() <= MAX_TERM_BYTES,
                        "term exceeds {} bytes",
                        MAX_TERM_BYTES
                    );
                    assert!(
                        (position as usize) < MAX_POSITIONS,
                        "document exceeds {} indexed tokens",
                        MAX_POSITIONS
                    );
                    per_term.entry(token).or_default().push(position);
                    position += 1;
                }
            }
            for (term, positions) in per_term {
                postings.entry(term).or_default().push(Posting {
                    doc_index: doc_index as u32,
                    positions,
                });
            }
            doc_ids.push(document.id);
            doc_len.push(position);
        }

        assert!(
            postings.len() <= MAX_TERMS,
            "term count exceeds index format limits"
        );
        Self {
            postings,
            doc_ids,
            doc_len,
            fingerprint: Some(crate::document::documents_fingerprint(documents)),
        }
    }

    /// Отпечаток набора документов, сохранённый в snapshot.
    pub fn fingerprint(&self) -> Option<u64> {
        self.fingerprint
    }

    pub fn postings(&self) -> &BTreeMap<String, Vec<Posting>> {
        &self.postings
    }

    pub fn doc_ids(&self) -> &[u64] {
        &self.doc_ids
    }

    pub fn doc_count(&self) -> usize {
        self.doc_ids.len()
    }

    pub fn doc_len(&self, doc_index: usize) -> Option<u32> {
        self.doc_len.get(doc_index).copied()
    }

    /// Ищет по уже токенизированным терминам. Повторы в запросе игнорируются.
    pub fn search(&self, terms: &[String]) -> Vec<Hit> {
        let mut scores: BTreeMap<usize, f32> = BTreeMap::new();
        let mut seen = HashSet::new();
        for term in terms {
            if !seen.insert(term.as_str()) {
                continue;
            }
            let Some(list) = self.postings.get(term) else {
                continue;
            };
            let idf = score_idf(self.doc_ids.len(), list.len());
            for posting in list {
                let tf = score_tf(posting.positions.len());
                *scores.entry(posting.doc_index as usize).or_insert(0.0) += tf * idf;
            }
        }
        sort_hits(scores, &self.doc_ids)
    }

    /// Все термины с заданным префиксом (лексикографический обход B-дерева).
    pub fn terms_with_prefix(&self, prefix: &str) -> Vec<&str> {
        self.postings
            .range(prefix.to_string()..)
            .take_while(|(term, _)| term.starts_with(prefix))
            .map(|(term, _)| term.as_str())
            .collect()
    }

    /// Сериализует индекс в собственный бинарный формат.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        write_u64_le(self.doc_ids.len() as u64, &mut out);
        write_u64_le(self.postings.len() as u64, &mut out);
        write_u64_le(self.fingerprint.unwrap_or(0), &mut out);

        for id in &self.doc_ids {
            encode_uvarint(*id, &mut out);
        }
        for len in &self.doc_len {
            encode_uvarint(*len as u64, &mut out);
        }

        for (term, postings) in &self.postings {
            let bytes = term.as_bytes();
            encode_uvarint(bytes.len() as u64, &mut out);
            out.extend_from_slice(bytes);
            encode_uvarint(postings.len() as u64, &mut out);

            let doc_indices: Vec<u64> = postings.iter().map(|p| p.doc_index as u64).collect();
            encode_delta_sorted(&doc_indices, &mut out);
            for posting in postings {
                encode_uvarint(posting.positions.len() as u64, &mut out);
                let positions: Vec<u64> = posting.positions.iter().map(|p| *p as u64).collect();
                encode_delta_sorted(&positions, &mut out);
            }
        }
        out
    }

    /// Восстанавливает индекс и строго проверяет целостность формата.
    pub fn from_bytes(data: &[u8]) -> Result<Self, IndexError> {
        let mut cursor = 0usize;
        if data.get(0..MAGIC.len()) != Some(&MAGIC[..]) {
            return Err(IndexError::BadMagic);
        }
        cursor += MAGIC.len();

        let doc_count_u64 = read_u64_le(data, &mut cursor)?;
        let term_count_u64 = read_u64_le(data, &mut cursor)?;
        let fingerprint = read_u64_le(data, &mut cursor)?;
        if doc_count_u64 > MAX_DOCS as u64
            || term_count_u64 > MAX_TERMS as u64
            || doc_count_u64 > usize::MAX as u64
            || term_count_u64 > usize::MAX as u64
        {
            return Err(IndexError::LimitExceeded);
        }
        let doc_count = doc_count_u64 as usize;
        let term_count = term_count_u64 as usize;
        // Каждый документ и термин занимают как минимум один байт. Отсекаем
        // нереалистичные счётчики до выделения памяти, иначе 24-байтовый файл
        // резервировал бы гигабайты адресного пространства.
        if doc_count > data.len() || term_count > data.len() {
            return Err(IndexError::LimitExceeded);
        }

        let mut doc_ids = Vec::new();
        for _ in 0..doc_count {
            let id = decode_uvarint(data, &mut cursor)?;
            doc_ids.push(id);
        }
        let mut doc_len = Vec::new();
        for _ in 0..doc_count {
            let len = decode_uvarint(data, &mut cursor)?;
            if len > u32::MAX as u64 || len > MAX_POSITIONS as u64 {
                return Err(IndexError::LimitExceeded);
            }
            doc_len.push(len as u32);
        }

        let mut postings: BTreeMap<String, Vec<Posting>> = BTreeMap::new();
        for _ in 0..term_count {
            let term_len_u64 = decode_uvarint(data, &mut cursor)?;
            if term_len_u64 > MAX_TERM_BYTES as u64 || term_len_u64 > usize::MAX as u64 {
                return Err(IndexError::LimitExceeded);
            }
            let term_len = term_len_u64 as usize;
            let term_bytes = data
                .get(cursor..cursor + term_len)
                .ok_or(IndexError::Truncated)?;
            cursor += term_len;
            let term = std::str::from_utf8(term_bytes).map_err(|_| IndexError::InvalidUtf8)?;
            if postings.contains_key(term) {
                return Err(IndexError::DuplicateTerm);
            }

            let posting_count_u64 = decode_uvarint(data, &mut cursor)?;
            if posting_count_u64 > usize::MAX as u64 {
                return Err(IndexError::LimitExceeded);
            }
            let posting_count = posting_count_u64 as usize;
            let remaining = data.len().saturating_sub(cursor);
            if posting_count > doc_count || posting_count > remaining {
                return Err(IndexError::LimitExceeded);
            }
            let doc_indices = decode_delta_sorted(data, &mut cursor, posting_count)?;
            let mut list = Vec::new();
            for doc_index in doc_indices {
                if doc_index >= doc_count as u64 || doc_index > u32::MAX as u64 {
                    return Err(IndexError::LimitExceeded);
                }
                let position_count_u64 = decode_uvarint(data, &mut cursor)?;
                if position_count_u64 > MAX_POSITIONS as u64
                    || position_count_u64 > usize::MAX as u64
                {
                    return Err(IndexError::LimitExceeded);
                }
                let position_count = position_count_u64 as usize;
                let remaining = data.len().saturating_sub(cursor);
                if position_count > remaining {
                    return Err(IndexError::LimitExceeded);
                }
                let positions = decode_delta_sorted(data, &mut cursor, position_count)?
                    .into_iter()
                    .map(|position| {
                        if position > u32::MAX as u64 {
                            Err(IndexError::LimitExceeded)
                        } else {
                            Ok(position as u32)
                        }
                    })
                    .collect::<Result<Vec<u32>, IndexError>>()?;
                list.push(Posting {
                    doc_index: doc_index as u32,
                    positions,
                });
            }
            postings.insert(term.to_string(), list);
        }

        if cursor != data.len() {
            return Err(IndexError::TrailingBytes);
        }
        Ok(Self {
            postings,
            doc_ids,
            doc_len,
            fingerprint: Some(fingerprint),
        })
    }
}
