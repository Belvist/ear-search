//! Выбор Top-K через бинарную кучу без полной сортировки кандидатов.

use std::cmp::Ordering;

/// Элемент кучи. Порядок обратный: «больше» = хуже кандидат.
/// Это позволяет держать на вершине кандидата на вытеснение.
#[derive(Clone, Debug, PartialEq)]
pub struct HeapItem {
    pub doc_index: usize,
    pub doc_id: u64,
    pub score: f32,
}

impl Eq for HeapItem {}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| self.doc_id.cmp(&other.doc_id))
    }
}

/// Возвращает индексы k лучших элементов в порядке убывания оценки.
pub fn select_top_k(items: impl Iterator<Item = HeapItem>, k: usize) -> Vec<HeapItem> {
    if k == 0 {
        return Vec::new();
    }
    let mut heap = std::collections::BinaryHeap::new();
    for item in items {
        if heap.len() < k {
            heap.push(item);
        } else if let Some(worst) = heap.peek() {
            if item < *worst {
                heap.pop();
                heap.push(item);
            }
        }
    }
    let mut result: Vec<HeapItem> = heap.into_iter().collect();
    result.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.doc_id.cmp(&b.doc_id))
    });
    result
}
