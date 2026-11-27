//! Block-Max WAND с проверяемыми верхними оценками и фильтрацией ID.

use crate::execution::topk::{select_top_k, HeapItem};
use crate::index::{Hit, Index, Posting, BLOCK_SIZE};
use std::collections::HashSet;

struct Cursor<'a> {
    term: &'a str,
    list: &'a [Posting],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn current_doc(&self) -> Option<u32> {
        self.list
            .get(self.position)
            .map(|posting| posting.doc_index)
    }

    fn is_disallowed(&self, allowed: Option<&HashSet<u32>>) -> bool {
        allowed.is_some_and(|set| {
            self.list
                .get(self.position)
                .is_some_and(|posting| !set.contains(&posting.doc_index))
        })
    }

    fn skip_disallowed(&mut self, allowed: Option<&HashSet<u32>>) {
        while self.position < self.list.len() && self.is_disallowed(allowed) {
            self.position += 1;
        }
    }

    fn block_max(&self, index: &Index, allowed: Option<&HashSet<u32>>) -> f32 {
        index
            .block_max_allowed(self.term, self.position / BLOCK_SIZE, allowed)
            .unwrap_or(f32::NEG_INFINITY)
    }

    fn advance_to(&mut self, doc_index: u32, allowed: Option<&HashSet<u32>>) {
        while self.position < self.list.len()
            && (self.list[self.position].doc_index < doc_index || self.is_disallowed(allowed))
        {
            self.position += 1;
        }
    }

    fn advance_past(&mut self, doc_index: u32, allowed: Option<&HashSet<u32>>) {
        while self.position < self.list.len()
            && (self.list[self.position].doc_index <= doc_index || self.is_disallowed(allowed))
        {
            self.position += 1;
        }
    }

    /// Пропускает весь текущий блок, когда его верхней оценки недостаточно.
    fn skip_current_block(&mut self) {
        let next_block = (self.position / BLOCK_SIZE + 1) * BLOCK_SIZE;
        self.position = next_block.min(self.list.len());
    }
}

pub fn search_wand(index: &Index, terms: &[String], k: usize) -> Vec<Hit> {
    search_wand_allowed(index, terms, k, None)
}

/// Возвращает k лучших документов среди допустимых ID.
pub fn search_wand_allowed(
    index: &Index,
    terms: &[String],
    k: usize,
    allowed: Option<&HashSet<u32>>,
) -> Vec<Hit> {
    if k == 0 {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut cursors: Vec<Cursor<'_>> = terms
        .iter()
        .filter(|term| seen.insert(term.as_str()))
        .filter_map(|term| {
            index
                .postings()
                .get_key_value(term)
                .map(|(key, list)| Cursor {
                    term: key.as_str(),
                    list,
                    position: 0,
                })
        })
        .collect();
    if cursors.is_empty() {
        return Vec::new();
    }

    let mut top: Vec<HeapItem> = Vec::new();
    loop {
        for cursor in &mut cursors {
            cursor.skip_disallowed(allowed);
        }
        cursors.retain(|cursor| cursor.position < cursor.list.len());
        if cursors.is_empty() {
            break;
        }
        let mut order: Vec<usize> = (0..cursors.len()).collect();
        order.sort_by_key(|&cursor_index| cursors[cursor_index].current_doc().unwrap_or(u32::MAX));

        let threshold = if top.len() < k {
            f32::NEG_INFINITY
        } else {
            top.iter()
                .map(|item| item.score)
                .fold(f32::INFINITY, f32::min)
        };

        let mut sum = 0.0f32;
        let mut pivot = None;
        for &cursor_index in &order {
            sum += cursors[cursor_index].block_max(index, allowed);
            if sum > threshold {
                pivot = Some(cursor_index);
                break;
            }
        }
        let Some(pivot_index) = pivot else {
            // Сумма верхних оценок текущих блоков не дотягивает до порога.
            // Безопасно пропустить весь блок у термина с минимальной оценкой.
            let smallest = cursors
                .iter()
                .enumerate()
                .min_by(|(_, left), (_, right)| {
                    left.block_max(index, allowed)
                        .total_cmp(&right.block_max(index, allowed))
                })
                .map(|(cursor_index, _)| cursor_index);
            if let Some(cursor_index) = smallest {
                cursors[cursor_index].skip_current_block();
            }
            continue;
        };
        let pivot_doc = cursors[pivot_index].current_doc().unwrap();

        let mut score = 0.0f32;
        for cursor in &mut cursors {
            cursor.advance_to(pivot_doc, allowed);
            if cursor.current_doc() == Some(pivot_doc) {
                score += cursor.list[cursor.position].contribution;
            }
        }
        top.push(HeapItem {
            doc_index: pivot_doc as usize,
            doc_id: index.doc_ids()[pivot_doc as usize],
            score,
        });
        if top.len() > k * 4 {
            top = select_top_k(top.into_iter(), k);
        }
        for cursor in &mut cursors {
            cursor.advance_past(pivot_doc, allowed);
        }
    }

    select_top_k(top.into_iter(), k)
        .into_iter()
        .map(|item| Hit {
            doc_id: item.doc_id,
            score: item.score,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_terms_return_no_hits() {
        let index = Index::default();
        assert!(search_wand(&index, &[], 5).is_empty());
    }
}
