//! Document-at-a-Time executor: одна оценка на документ, куча O(k).
//!
//! Горячие массивы `doc_ids`/`contributions` заимствуются из индекса (SoA):
//! позиции и field_tf не читаются. Никакого накопителя оценок на каталог.

use crate::execution::topk::{HeapItem, TopKHeap};
use crate::index::{Hit, Index};
use crate::knowledge::entity::fold_name;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaatMode {
    And,
    Or,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DaatStats {
    pub postings_visited: u64,
    pub scores_computed: u64,
    pub ranges_total: u64,
    pub ranges_skipped: u64,
    pub postings_skipped: u64,
    pub seek_comparisons: u64,
    pub heap_updates: u64,
}

struct Cursor<'a> {
    doc_ids: &'a [u32],
    contributions: &'a [f32],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn doc(&self) -> Option<u32> {
        self.doc_ids.get(self.position).copied()
    }

    fn score(&self) -> f32 {
        self.contributions[self.position]
    }

    fn len(&self) -> usize {
        self.doc_ids.len()
    }

    fn advance(&mut self) {
        self.position += 1;
    }

    /// Galloping seek: монотонно вперёд к первому doc >= target.
    fn seek(&mut self, target: u32) {
        if self.position >= self.len() || self.doc_ids[self.position] >= target {
            return;
        }
        let mut low = self.position;
        let mut step = 1usize;
        let mut high = (low + step).min(self.len());
        while high < self.len() && self.doc_ids[high] < target {
            low = high;
            step = step.saturating_mul(2);
            high = low.saturating_add(step).min(self.len());
        }
        let mut lo = low + 1;
        let mut hi = high;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.doc_ids[mid] < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        self.position = lo.min(self.len());
    }
}

pub fn search_daat(
    index: &Index,
    terms: &[String],
    k: usize,
    mode: DaatMode,
    allowed: Option<&[u32]>,
    excluded: Option<&[u32]>,
) -> Vec<Hit> {
    search_daat_with_stats(index, terms, k, mode, allowed, excluded).0
}

pub fn search_daat_with_stats(
    index: &Index,
    terms: &[String],
    k: usize,
    mode: DaatMode,
    allowed: Option<&[u32]>,
    excluded: Option<&[u32]>,
) -> (Vec<Hit>, DaatStats) {
    let mut stats = DaatStats::default();
    if k == 0 {
        return (Vec::new(), stats);
    }
    let mut seen = HashSet::new();
    let unique_terms: Vec<&String> = terms
        .iter()
        .filter(|term| seen.insert(fold_name(term)))
        .collect();
    // Отсутствующий обязательный термин делает AND пустым; для OR его
    // достаточно просто пропустить.
    if mode == DaatMode::And
        && unique_terms
            .iter()
            .any(|term| index.hot_slice(&fold_name(term)).is_none())
    {
        return (Vec::new(), stats);
    }
    let mut cursors: Vec<Cursor<'_>> = unique_terms
        .iter()
        .filter_map(|term| {
            index
                .hot_slice(&fold_name(term))
                .map(|(doc_ids, contributions)| Cursor {
                    doc_ids,
                    contributions,
                    position: 0,
                })
        })
        .collect();
    if cursors.is_empty() {
        return (Vec::new(), stats);
    }

    let total_len: usize = cursors.iter().map(Cursor::len).sum();
    let passes = |doc: u32| -> bool {
        if allowed.is_some_and(|list| list.binary_search(&doc).is_err()) {
            return false;
        }
        !excluded.is_some_and(|list| list.binary_search(&doc).is_ok())
    };
    let mut top = TopKHeap::new(k);

    // Селективный фильтр: обход малого множества ID вместо всех postings.
    if allowed.is_some_and(|list| list.len().saturating_mul(4) < total_len) {
        for &doc in allowed.unwrap() {
            if excluded.is_some_and(|list| list.binary_search(&doc).is_ok()) {
                continue;
            }
            let mut score = 0.0f32;
            let mut matches = 0usize;
            for cursor in &mut cursors {
                cursor.seek(doc);
                stats.postings_visited += 1;
                if cursor.doc() == Some(doc) {
                    score += cursor.score();
                    matches += 1;
                }
            }
            let matched = match mode {
                DaatMode::And => matches == cursors.len(),
                DaatMode::Or => matches > 0,
            };
            if matched {
                stats.scores_computed += 1;
                top.push(HeapItem {
                    doc_index: doc as usize,
                    doc_id: index.doc_ids()[doc as usize],
                    score,
                });
            }
        }
        return (finish(top), stats);
    }

    match mode {
        DaatMode::And => {
            while let Some(pivot) = cursors.iter().filter_map(Cursor::doc).max() {
                for cursor in &mut cursors {
                    cursor.seek(pivot);
                    stats.postings_visited += 1;
                }
                if cursors.iter().any(|cursor| cursor.doc().is_none()) {
                    break;
                }
                if !cursors.iter().all(|cursor| cursor.doc() == Some(pivot)) {
                    continue;
                }
                let score: f32 = cursors.iter().map(Cursor::score).sum();
                for cursor in &mut cursors {
                    cursor.advance();
                }
                if passes(pivot) {
                    stats.scores_computed += 1;
                    top.push(HeapItem {
                        doc_index: pivot as usize,
                        doc_id: index.doc_ids()[pivot as usize],
                        score,
                    });
                }
            }
        }
        DaatMode::Or => {
            while let Some(min_doc) = cursors.iter().filter_map(Cursor::doc).min() {
                let mut score = 0.0f32;
                for cursor in &mut cursors {
                    stats.postings_visited += 1;
                    if cursor.doc() == Some(min_doc) {
                        score += cursor.score();
                        cursor.advance();
                    }
                }
                if passes(min_doc) {
                    stats.scores_computed += 1;
                    top.push(HeapItem {
                        doc_index: min_doc as usize,
                        doc_id: index.doc_ids()[min_doc as usize],
                        score,
                    });
                }
            }
        }
    }
    (finish(top), stats)
}

fn finish(top: TopKHeap) -> Vec<Hit> {
    top.finish()
        .into_iter()
        .map(|item| Hit {
            doc_id: item.doc_id,
            score: item.score,
        })
        .collect()
}

/// Range-Bounded DAAT: пропускает целый диапазон internal doc_id, если
/// безопасная суммарная верхняя оценка строго ниже текущего порога Top-K.
#[allow(clippy::too_many_arguments)]
pub fn search_bounded_with_stats(
    index: &Index,
    ranges: &crate::index::ranges::RangeIndex,
    terms: &[String],
    k: usize,
    mode: DaatMode,
    allowed: Option<&[u32]>,
    excluded: Option<&[u32]>,
    weight: f32,
) -> (Vec<Hit>, DaatStats) {
    // Невалидный/отрицательный вес делает upper bound неприменимым.
    if k == 0 || !weight.is_finite() || weight <= 0.0 {
        let (mut hits, stats) = search_daat_with_stats(index, terms, k, mode, allowed, excluded);
        for hit in &mut hits {
            hit.score *= weight;
        }
        return (hits, stats);
    }
    let mut seen = HashSet::new();
    let unique_terms: Vec<String> = terms
        .iter()
        .filter(|term| seen.insert(fold_name(term)))
        .map(|term| fold_name(term))
        .collect();
    if unique_terms.is_empty()
        || (mode == DaatMode::And
            && unique_terms
                .iter()
                .any(|term| index.hot_slice(term).is_none()))
    {
        return (Vec::new(), DaatStats::default());
    }

    // Селективные фильтры дешевле обработать candidate-driven без отсечения.
    let total_len: usize = unique_terms
        .iter()
        .filter_map(|term| index.hot_slice(term))
        .map(|(docs, _)| docs.len())
        .sum();
    if allowed.is_some_and(|list| list.len().saturating_mul(4) < total_len) {
        let (mut hits, stats) = search_daat_with_stats(index, terms, k, mode, allowed, excluded);
        for hit in &mut hits {
            hit.score *= weight;
        }
        return (hits, stats);
    }

    let mut cursors: Vec<Cursor<'_>> = unique_terms
        .iter()
        .filter_map(|term| {
            index
                .hot_slice(term)
                .map(|(doc_ids, contributions)| Cursor {
                    doc_ids,
                    contributions,
                    position: 0,
                })
        })
        .collect();
    let passes = |doc: u32| -> bool {
        if allowed.is_some_and(|list| list.binary_search(&doc).is_err()) {
            return false;
        }
        !excluded.is_some_and(|list| list.binary_search(&doc).is_ok())
    };
    let mut stats = DaatStats {
        ranges_total: ranges.range_count() as u64,
        ..Default::default()
    };
    let mut top = TopKHeap::new(k);
    let mut last_skipped = usize::MAX;

    loop {
        let focus = match mode {
            DaatMode::And => cursors.iter().filter_map(Cursor::doc).max(),
            DaatMode::Or => cursors.iter().filter_map(Cursor::doc).min(),
        };
        let Some(focus_doc) = focus else {
            break;
        };
        let range = crate::index::ranges::range_of(focus_doc, ranges.size());
        if top.len() == k && range != last_skipped {
            // Сравнение идёт в невзвешенном пространстве: вес >0 применяется
            // одинаково к оценке и порогу, поэтому неравенство сохраняется.
            let bound = ranges.upper_bound(&unique_terms, range);
            // Строгое неравенство: равные оценки и FP-погрешность не отсекаются.
            if bound < top.worst_score().unwrap_or(f32::INFINITY) {
                let end = ranges.range_end_doc(range);
                let start = (range * ranges.size()) as u32;
                for term in &unique_terms {
                    if let Some((docs, _)) = index.hot_slice(term) {
                        let lo = docs.partition_point(|&doc| doc < start);
                        let hi = docs.partition_point(|&doc| doc < end);
                        stats.postings_skipped += hi.saturating_sub(lo) as u64;
                    }
                }
                for cursor in &mut cursors {
                    cursor.seek(end);
                    stats.seek_comparisons += 1;
                }
                stats.ranges_skipped += 1;
                last_skipped = range;
                continue;
            }
        }

        match mode {
            DaatMode::And => {
                let pivot = focus_doc;
                for cursor in &mut cursors {
                    cursor.seek(pivot);
                    stats.postings_visited += 1;
                }
                if cursors.iter().any(|cursor| cursor.doc().is_none()) {
                    break;
                }
                if !cursors.iter().all(|cursor| cursor.doc() == Some(pivot)) {
                    continue;
                }
                let score: f32 = cursors.iter().map(Cursor::score).sum();
                for cursor in &mut cursors {
                    cursor.advance();
                }
                if passes(pivot) {
                    stats.scores_computed += 1;
                    stats.heap_updates += 1;
                    top.push(HeapItem {
                        doc_index: pivot as usize,
                        doc_id: index.doc_ids()[pivot as usize],
                        score,
                    });
                }
            }
            DaatMode::Or => {
                let mut score = 0.0f32;
                for cursor in &mut cursors {
                    stats.postings_visited += 1;
                    if cursor.doc() == Some(focus_doc) {
                        score += cursor.score();
                        cursor.advance();
                    }
                }
                if passes(focus_doc) {
                    stats.scores_computed += 1;
                    stats.heap_updates += 1;
                    top.push(HeapItem {
                        doc_index: focus_doc as usize,
                        doc_id: index.doc_ids()[focus_doc as usize],
                        score,
                    });
                }
            }
        }
    }
    let mut hits = finish(top);
    for hit in &mut hits {
        hit.score *= weight;
    }
    (hits, stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_seek_is_monotonic() {
        let doc_ids = [1u32, 5];
        let contributions = [0.1f32, 0.2];
        let mut cursor = Cursor {
            doc_ids: &doc_ids,
            contributions: &contributions,
            position: 0,
        };
        cursor.seek(4);
        assert_eq!(cursor.doc(), Some(5));
        cursor.seek(100);
        assert_eq!(cursor.doc(), None);
    }
}
