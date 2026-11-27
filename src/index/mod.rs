//! Инвертированный, позиционный, префиксный и field-aware индексы.
//!
//! Индекс детерминирован: одинаковые документы дают байт-в-байт одинаковый
//! файл. Формат `EARIDX03` описан в `docs/ADR/ADR-0002-index-format.md`.

use crate::compression::{
    decode_delta_sorted, decode_uvarint, encode_delta_sorted, encode_uvarint, DecodeError,
};
use crate::document::{tokenize, Document};
use crate::execution::topk::{select_top_k, HeapItem};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashSet};
use std::fmt;

pub mod attribute;
pub mod bm25f;
pub mod numeric;
pub mod ranges;
pub mod reference;
pub mod relation_doc;

use bm25f::{contribution, idf, normalized_tf, Bm25fParams, FIELD_COUNT};

const MAGIC: &[u8; 8] = b"EARIDX03";
const MAX_DOCS: usize = 1_000_000_000;
const MAX_TERMS: usize = 50_000_000;
const MAX_TERM_BYTES: usize = 4096;
const MAX_POSITIONS: usize = 1_000_000;
pub const BLOCK_SIZE: usize = 64;

/// Постнг термина с вкладом в BM25F (верхняя оценка для Block-Max WAND).
#[derive(Clone, Debug, PartialEq)]
pub struct Posting {
    pub doc_index: u32,
    pub positions: Vec<u32>,
    pub field_tf: [u32; FIELD_COUNT],
    pub contribution: f32,
}

/// Горячее SoA-представление posting list: только doc_id и вклад BM25F.
/// Позиции и field_tf остаются в холодных `Posting` и в дисковом формате.
#[derive(Clone, Debug, Default)]
pub struct HotPostings {
    pub doc_ids: Vec<u32>,
    pub contributions: Vec<f32>,
}

/// Инвертированный индекс с позициями и раздельной статистикой полей.
#[derive(Clone, Debug)]
pub struct Index {
    postings: BTreeMap<String, Vec<Posting>>,
    doc_ids: Vec<u64>,
    doc_len: Vec<[u32; FIELD_COUNT]>,
    avg_field_len: [f64; FIELD_COUNT],
    params: Bm25fParams,
    fingerprint: Option<u64>,
    hot: BTreeMap<String, HotPostings>,
}

/// Результат поиска с оценкой BM25F.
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

fn write_f32_le(value: f32, out: &mut Vec<u8>) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn read_f32_le(data: &[u8], cursor: &mut usize) -> Result<f32, IndexError> {
    let end = cursor.checked_add(4).ok_or(IndexError::Truncated)?;
    let bytes = data.get(*cursor..end).ok_or(IndexError::Truncated)?;
    *cursor += 4;
    let mut array = [0u8; 4];
    array.copy_from_slice(bytes);
    Ok(f32::from_le_bytes(array))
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
            .total_cmp(&a.score)
            .then_with(|| a.doc_id.cmp(&b.doc_id))
    });
    hits
}

impl Default for Index {
    fn default() -> Self {
        Self {
            postings: BTreeMap::new(),
            doc_ids: Vec::new(),
            doc_len: Vec::new(),
            avg_field_len: [1.0; FIELD_COUNT],
            params: Bm25fParams::default(),
            fingerprint: None,
            hot: BTreeMap::new(),
        }
    }
}

impl Index {
    /// Строит индекс из канонических документов.
    pub fn build(documents: &[Document]) -> Self {
        assert!(
            documents.len() <= MAX_DOCS && documents.len() <= u32::MAX as usize,
            "document count exceeds index format limits"
        );
        let params = Bm25fParams::default();
        let mut postings: BTreeMap<String, Vec<Posting>> = BTreeMap::new();
        let mut doc_ids = Vec::with_capacity(documents.len());
        let mut doc_len: Vec<[u32; FIELD_COUNT]> = Vec::with_capacity(documents.len());
        let mut field_totals = [0u64; FIELD_COUNT];

        for (doc_index, document) in documents.iter().enumerate() {
            let mut positions: BTreeMap<String, Vec<u32>> = BTreeMap::new();
            let mut term_fields: BTreeMap<String, [u32; FIELD_COUNT]> = BTreeMap::new();
            let mut lengths = [0u32; FIELD_COUNT];
            let mut position = 0u32;

            for (field, text) in document.text_fields().iter().enumerate() {
                for token in tokenize(text) {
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
                    positions.entry(token.clone()).or_default().push(position);
                    term_fields.entry(token).or_default()[field] += 1;
                    lengths[field] += 1;
                    position += 1;
                }
            }
            for field in 0..FIELD_COUNT {
                field_totals[field] += lengths[field] as u64;
            }
            for (term, term_positions) in positions {
                let field_tf = term_fields[&term];
                postings.entry(term).or_default().push(Posting {
                    doc_index: doc_index as u32,
                    positions: term_positions,
                    field_tf,
                    contribution: 0.0,
                });
            }
            doc_ids.push(document.id);
            doc_len.push(lengths);
        }

        assert!(
            postings.len() <= MAX_TERMS,
            "term count exceeds index format limits"
        );
        let count = documents.len().max(1) as f64;
        let avg_field_len = field_totals.map(|total| (total as f64 / count).max(1e-9));
        let mut index = Self {
            postings,
            doc_ids,
            doc_len,
            avg_field_len,
            params,
            fingerprint: Some(crate::document::documents_fingerprint(documents)),
            hot: BTreeMap::new(),
        };
        index.recompute_contributions();
        index.rebuild_hot();
        index
    }

    fn rebuild_hot(&mut self) {
        self.hot = self
            .postings
            .iter()
            .map(|(term, postings)| {
                (
                    term.clone(),
                    HotPostings {
                        doc_ids: postings.iter().map(|p| p.doc_index).collect(),
                        contributions: postings.iter().map(|p| p.contribution).collect(),
                    },
                )
            })
            .collect();
    }

    /// Горячие массивы для DAAT: doc_id и вклад без позиций и field_tf.
    pub fn hot_slice(&self, term: &str) -> Option<(&[u32], &[f32])> {
        self.hot
            .get(term)
            .map(|hot| (hot.doc_ids.as_slice(), hot.contributions.as_slice()))
    }

    fn recompute_contributions(&mut self) {
        let n = self.doc_ids.len();
        for list in self.postings.values_mut() {
            let term_idf = idf(n, list.len());
            for posting in list.iter_mut() {
                let normalized = normalized_tf(
                    posting.field_tf,
                    self.doc_len[posting.doc_index as usize],
                    self.avg_field_len,
                    &self.params,
                );
                posting.contribution = contribution(normalized, term_idf, &self.params);
            }
        }
    }

    pub fn params(&self) -> &Bm25fParams {
        &self.params
    }

    pub fn avg_field_len(&self) -> [f64; FIELD_COUNT] {
        self.avg_field_len
    }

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

    pub fn doc_len(&self, doc_index: usize) -> Option<[u32; FIELD_COUNT]> {
        self.doc_len.get(doc_index).copied()
    }

    pub fn term_df(&self, term: &str) -> usize {
        self.postings.get(term).map(Vec::len).unwrap_or(0)
    }

    /// Полный BM25F поиск (эталон для оптимизированных путей).
    pub fn search(&self, terms: &[String]) -> Vec<Hit> {
        self.search_bm25f(terms)
    }

    pub fn search_bm25f(&self, terms: &[String]) -> Vec<Hit> {
        self.search_bm25f_allowed(terms, None)
    }

    /// Полный BM25F с фильтрацией внутри обхода постнг-списков.
    pub fn search_bm25f_allowed(
        &self,
        terms: &[String],
        allowed: Option<&HashSet<u32>>,
    ) -> Vec<Hit> {
        let scores = self.scores_for_terms(terms, allowed);
        sort_hits(scores, &self.doc_ids)
    }

    /// Top-K через бинарную кучу: без полной сортировки кандидатов.
    pub fn search_top_k(&self, terms: &[String], k: usize) -> Vec<Hit> {
        self.search_top_k_allowed(terms, k, None)
    }

    pub fn search_top_k_allowed(
        &self,
        terms: &[String],
        k: usize,
        allowed: Option<&HashSet<u32>>,
    ) -> Vec<Hit> {
        let scores = self.scores_for_terms(terms, allowed);
        select_top_k(
            scores.into_iter().map(|(doc_index, score)| HeapItem {
                doc_index,
                doc_id: self.doc_ids[doc_index],
                score,
            }),
            k,
        )
        .into_iter()
        .map(|item| Hit {
            doc_id: item.doc_id,
            score: item.score,
        })
        .collect()
    }

    /// Потоковый Top-K: отсортированные списки ID вместо HashSet.
    /// `allowed`/`excluded` — отсортированные уникальные списки; проверка
    /// через бинарный поиск без выделения множеств на документы.
    pub fn search_top_k_sorted(
        &self,
        terms: &[String],
        k: usize,
        allowed: Option<&[u32]>,
        excluded: Option<&[u32]>,
    ) -> Vec<Hit> {
        if k == 0 {
            return Vec::new();
        }
        let mut scores: BTreeMap<usize, f32> = BTreeMap::new();
        let mut seen = HashSet::new();
        let passes = |doc_index: u32| -> bool {
            if allowed.is_some_and(|list| list.binary_search(&doc_index).is_err()) {
                return false;
            }
            !excluded.is_some_and(|list| list.binary_search(&doc_index).is_ok())
        };
        for term in terms {
            if !seen.insert(term.as_str()) {
                continue;
            }
            let Some(list) = self.postings.get(term) else {
                continue;
            };
            for posting in list {
                if !passes(posting.doc_index) {
                    continue;
                }
                *scores.entry(posting.doc_index as usize).or_insert(0.0) += posting.contribution;
            }
        }
        select_top_k(
            scores.into_iter().map(|(doc_index, score)| HeapItem {
                doc_index,
                doc_id: self.doc_ids[doc_index],
                score,
            }),
            k,
        )
        .into_iter()
        .map(|item| Hit {
            doc_id: item.doc_id,
            score: item.score,
        })
        .collect()
    }

    fn scores_for_terms(
        &self,
        terms: &[String],
        allowed: Option<&HashSet<u32>>,
    ) -> BTreeMap<usize, f32> {
        let mut scores: BTreeMap<usize, f32> = BTreeMap::new();
        let mut seen = HashSet::new();
        for term in terms {
            if !seen.insert(term.as_str()) {
                continue;
            }
            let Some(list) = self.postings.get(term) else {
                continue;
            };
            for posting in list {
                if allowed.is_some_and(|set| !set.contains(&posting.doc_index)) {
                    continue;
                }
                *scores.entry(posting.doc_index as usize).or_insert(0.0) += posting.contribution;
            }
        }
        scores
    }

    /// Верхняя оценка блока для Block-Max WAND.
    pub fn block_max(&self, term: &str, block_index: usize) -> Option<f32> {
        self.block_max_allowed(term, block_index, None)
    }

    pub fn block_max_allowed(
        &self,
        term: &str,
        block_index: usize,
        allowed: Option<&HashSet<u32>>,
    ) -> Option<f32> {
        let list = self.postings.get(term)?;
        let start = block_index * BLOCK_SIZE;
        if start >= list.len() {
            return None;
        }
        let end = (start + BLOCK_SIZE).min(list.len());
        Some(
            list[start..end]
                .iter()
                .filter(|posting| allowed.is_none_or(|set| set.contains(&posting.doc_index)))
                .map(|posting| posting.contribution)
                .fold(f32::NEG_INFINITY, f32::max),
        )
    }

    /// Все термины с заданным префиксом (лексикографический обход B-дерева).
    pub fn terms_with_prefix(&self, prefix: &str) -> Vec<&str> {
        self.postings
            .range(prefix.to_string()..)
            .take_while(|(term, _)| term.starts_with(prefix))
            .map(|(term, _)| term.as_str())
            .collect()
    }

    /// Идентификаторы документов posting list в порядке документа.
    pub fn posting_doc_ids(&self, term: &str) -> Option<Vec<u32>> {
        self.postings
            .get(term)
            .map(|list| list.iter().map(|posting| posting.doc_index).collect())
    }

    /// Пересечение posting lists без HashSet: smallest list + binary search.
    pub fn intersect_term_lists(&self, terms: &[String]) -> Vec<u32> {
        let mut lists: Vec<Vec<u32>> = Vec::with_capacity(terms.len());
        for term in terms {
            let Some(list) = self.postings.get(term) else {
                return Vec::new();
            };
            lists.push(list.iter().map(|posting| posting.doc_index).collect());
        }
        if lists.is_empty() {
            return Vec::new();
        }
        lists.sort_by_key(Vec::len);
        let shortest = lists[0].len();
        let longest = lists[lists.len() - 1].len();
        let mut result = lists[0].clone();
        if longest <= shortest.saturating_mul(4) {
            // Сравнимые длины: линейное двух указателей дешевле бинарных поисков.
            for other in lists.iter().skip(1) {
                let mut merged = Vec::new();
                let (mut i, mut j) = (0usize, 0usize);
                while i < result.len() && j < other.len() {
                    match result[i].cmp(&other[j]) {
                        std::cmp::Ordering::Less => {
                            // result[i] отсутствует в other — отбрасываем.
                            i += 1;
                        }
                        std::cmp::Ordering::Greater => j += 1,
                        std::cmp::Ordering::Equal => {
                            merged.push(result[i]);
                            i += 1;
                            j += 1;
                        }
                    }
                }
                result = merged;
                if result.is_empty() {
                    break;
                }
            }
        } else {
            // Сильно различающиеся списки: galloping/binary search по короткому.
            for other in lists.iter().skip(1) {
                result.retain(|doc| other.binary_search(doc).is_ok());
                if result.is_empty() {
                    break;
                }
            }
        }
        result
    }

    /// K-way merge отсортированных posting lists без сортировки результата.
    pub fn union_term_lists(&self, terms: &[String]) -> Vec<u32> {
        let lists: Vec<Vec<u32>> = terms
            .iter()
            .filter_map(|term| self.postings.get(term))
            .map(|list| list.iter().map(|posting| posting.doc_index).collect())
            .collect();
        let mut heap: BinaryHeap<Reverse<(u32, usize, usize)>> = BinaryHeap::new();
        for (index, list) in lists.iter().enumerate() {
            if let Some(&doc) = list.first() {
                heap.push(Reverse((doc, index, 0usize)));
            }
        }
        let mut result: Vec<u32> = Vec::new();
        while let Some(Reverse((doc, list_index, position))) = heap.pop() {
            if result.last() != Some(&doc) {
                result.push(doc);
            }
            let next = position + 1;
            if let Some(&next_doc) = lists[list_index].get(next) {
                heap.push(Reverse((next_doc, list_index, next)));
            }
        }
        result
    }

    /// Префиксы с жёстким лимитом: не материализует весь список терминов.
    pub fn terms_with_prefix_limited(&self, prefix: &str, limit: usize) -> Vec<&str> {
        self.postings
            .range(prefix.to_string()..)
            .take_while(|(term, _)| term.starts_with(prefix))
            .take(limit)
            .map(|(term, _)| term.as_str())
            .collect()
    }

    /// Сериализует индекс в собственный бинарный формат `EARIDX03`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        write_u64_le(self.doc_ids.len() as u64, &mut out);
        write_u64_le(self.postings.len() as u64, &mut out);
        write_u64_le(self.fingerprint.unwrap_or(0), &mut out);

        for id in &self.doc_ids {
            encode_uvarint(*id, &mut out);
        }
        for lengths in &self.doc_len {
            for len in lengths {
                encode_uvarint(*len as u64, &mut out);
            }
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
                for tf in posting.field_tf {
                    encode_uvarint(tf as u64, &mut out);
                }
                write_f32_le(posting.contribution, &mut out);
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
        if doc_count > data.len() || term_count > data.len() {
            return Err(IndexError::LimitExceeded);
        }

        let mut doc_ids = Vec::new();
        for _ in 0..doc_count {
            doc_ids.push(decode_uvarint(data, &mut cursor)?);
        }
        let mut doc_len = Vec::new();
        for _ in 0..doc_count {
            let mut lengths = [0u32; FIELD_COUNT];
            for length in &mut lengths {
                let len = decode_uvarint(data, &mut cursor)?;
                if len > u32::MAX as u64 || len > MAX_POSITIONS as u64 {
                    return Err(IndexError::LimitExceeded);
                }
                *length = len as u32;
            }
            doc_len.push(lengths);
        }
        let params = Bm25fParams::default();
        let count = doc_count.max(1) as f64;
        let mut totals = [0u64; FIELD_COUNT];
        for lengths in &doc_len {
            for field in 0..FIELD_COUNT {
                totals[field] += lengths[field] as u64;
            }
        }
        let avg_field_len = totals.map(|total| (total as f64 / count).max(1e-9));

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
                let mut field_tf = [0u32; FIELD_COUNT];
                for tf in &mut field_tf {
                    let value = decode_uvarint(data, &mut cursor)?;
                    if value > u32::MAX as u64 {
                        return Err(IndexError::LimitExceeded);
                    }
                    *tf = value as u32;
                }
                let contribution = read_f32_le(data, &mut cursor)?;
                if !contribution.is_finite()
                    || contribution < 0.0
                    || field_tf.iter().map(|tf| *tf as u64).sum::<u64>() != positions.len() as u64
                {
                    return Err(IndexError::LimitExceeded);
                }
                list.push(Posting {
                    doc_index: doc_index as u32,
                    positions,
                    field_tf,
                    contribution,
                });
            }
            postings.insert(term.to_string(), list);
        }

        if cursor != data.len() {
            return Err(IndexError::TrailingBytes);
        }
        let mut index = Self {
            postings,
            doc_ids,
            doc_len,
            avg_field_len,
            params,
            fingerprint: Some(fingerprint),
            hot: BTreeMap::new(),
        };
        index.rebuild_hot();
        Ok(index)
    }
}
