//! EAR Suggest Engine: компактный префиксный индекс подсказок.
//!
//! Идея: дерево по нормализованным ключам (нижний регистр, `ё` → `е`).
//! В каждом узле хранится уже отсортированный по ранжированию список
//! индексов подсказок из его поддерева. Поэтому `suggest` стоит
//! `O(длина_префикса + limit)` и никогда не сканирует весь каталог,
//! даже для пустого префикса (используется список корня).

use std::cmp::Ordering;
use std::collections::BTreeMap;

/// Одна подсказка: отображаемый текст и два сигнала популярности.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub text: String,
    pub popularity: u32,
    pub matching_docs: usize,
}

/// Узел префиксного дерева.
#[derive(Clone, Debug, Default)]
struct Node {
    /// Дети по следующему символу нормализованного ключа.
    children: BTreeMap<char, Node>,
    /// Индексы подсказок, заканчивающихся в этом узле.
    ///
    /// Несколько отображаемых фраз могут иметь один нормализованный
    /// ключ (`Ёжик` и `ежик`), поэтому хранить один индекс нельзя.
    terminals: Vec<usize>,
    /// Все индексы подсказок поддерева, отсортированные по ранжированию.
    ranked: Vec<usize>,
}

/// Детерминированный порядок: популярность ↓, documents ↓, текст ↑.
fn compare_suggestions(a: &Suggestion, b: &Suggestion) -> Ordering {
    b.popularity
        .cmp(&a.popularity)
        .then_with(|| b.matching_docs.cmp(&a.matching_docs))
        .then_with(|| a.text.cmp(&b.text))
}

/// Приводит ключ к нижнему регистру и складывает `ё` в `е`.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        for lower in ch.to_lowercase() {
            out.push(if lower == 'ё' { 'е' } else { lower });
        }
    }
    out
}

/// Префиксный индекс подсказок, построенный из каталога фраз.
#[derive(Clone, Debug, Default)]
pub struct SuggestIndex {
    suggestions: Vec<Suggestion>,
    root: Node,
}

impl SuggestIndex {
    /// Строит индекс из `(.display_text, popularity, matching_docs)`.
    pub fn from_phrases(phrases: impl IntoIterator<Item = (String, u32, usize)>) -> Self {
        let mut index = Self::default();
        for (text, popularity, matching_docs) in phrases {
            let id = index.suggestions.len();
            index.suggestions.push(Suggestion {
                text,
                popularity,
                matching_docs,
            });

            let mut node = &mut index.root;
            for ch in normalize(&index.suggestions[id].text).chars() {
                node = node.children.entry(ch).or_default();
            }
            node.terminals.push(id);
        }
        index.build_rankings();
        index
    }

    /// Возвращает до `limit` лучших подсказок с заданным префиксом.
    ///
    /// Сопоставление регистронезависимо и складывает `ё`/`е`. Исходный
    /// текст подсказки сохраняется без изменений.
    pub fn suggest(&self, prefix: &str, limit: usize) -> Vec<Suggestion> {
        if limit == 0 {
            return Vec::new();
        }

        let mut node = &self.root;
        for ch in normalize(prefix).chars() {
            match node.children.get(&ch) {
                Some(next) => node = next,
                None => return Vec::new(),
            }
        }

        node.ranked
            .iter()
            .take(limit)
            .map(|&id| self.suggestions[id].clone())
            .collect()
    }

    /// Число подсказок в индексе.
    pub fn len(&self) -> usize {
        self.suggestions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.suggestions.is_empty()
    }

    /// Заполняет `ranked` для всех узлов снизу вверх.
    fn build_rankings(&mut self) {
        fn visit(node: &mut Node, suggestions: &[Suggestion]) {
            let mut ranked = node.terminals.clone();
            for child in node.children.values_mut() {
                visit(child, suggestions);
                ranked.extend_from_slice(&child.ranked);
            }
            ranked.sort_by(|&a, &b| compare_suggestions(&suggestions[a], &suggestions[b]));
            node.ranked = ranked;
        }

        visit(&mut self.root, &self.suggestions);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SuggestIndex {
        SuggestIndex::from_phrases(vec![
            ("alpha one".to_string(), 10, 1),
            ("alpha two".to_string(), 20, 1),
            ("alpha three".to_string(), 20, 2),
            ("beta server".to_string(), 5, 9),
            ("ёжик".to_string(), 30, 0),
        ])
    }

    fn texts(index: &SuggestIndex, prefix: &str, limit: usize) -> Vec<String> {
        index
            .suggest(prefix, limit)
            .into_iter()
            .map(|s| s.text)
            .collect()
    }

    #[test]
    fn exact_prefix_suggestions() {
        let index = sample();
        assert_eq!(
            texts(&index, "alpha", 10),
            vec!["alpha three", "alpha two", "alpha one"]
        );
    }

    #[test]
    fn case_insensitive_and_yo_folding() {
        let index = sample();
        assert_eq!(
            texts(&index, "ALPHA T", 10),
            vec!["alpha three", "alpha two"]
        );
        // `ЁЖ` → `еж`, совпадает с `ёжик`; отображаемый текст сохранён.
        assert_eq!(texts(&index, "ЁЖ", 10), vec!["ёжик"]);
        assert_eq!(texts(&index, "еж", 10), vec!["ёжик"]);
    }

    #[test]
    fn normalized_collisions_are_not_dropped() {
        let index = SuggestIndex::from_phrases(vec![
            ("Ёжик".to_string(), 10, 1),
            ("ежик".to_string(), 20, 2),
            ("Cat".to_string(), 5, 1),
            ("cat".to_string(), 6, 1),
        ]);
        assert_eq!(index.len(), 4);
        assert_eq!(texts(&index, "еж", 10), vec!["ежик", "Ёжик"]);
        assert_eq!(texts(&index, "cat", 10), vec!["cat", "Cat"]);
    }

    #[test]
    fn limit_is_respected() {
        let index = sample();
        assert_eq!(texts(&index, "alpha", 2), vec!["alpha three", "alpha two"]);
        assert_eq!(texts(&index, "alpha", 0), Vec::<String>::new());
    }

    #[test]
    fn deterministic_order_regardless_of_insertion_order() {
        let forward = sample();
        let backward = SuggestIndex::from_phrases(vec![
            ("ёжик".to_string(), 30, 0),
            ("beta server".to_string(), 5, 9),
            ("alpha three".to_string(), 20, 2),
            ("alpha two".to_string(), 20, 1),
            ("alpha one".to_string(), 10, 1),
        ]);
        for prefix in ["", "alpha", "a", "beta", "zzz"] {
            assert_eq!(
                texts(&forward, prefix, 10),
                texts(&backward, prefix, 10),
                "prefix: {prefix}"
            );
        }
    }

    #[test]
    fn text_asc_breaks_ties() {
        let index = SuggestIndex::from_phrases(vec![
            ("delta c".to_string(), 5, 1),
            ("delta a".to_string(), 5, 1),
            ("delta b".to_string(), 5, 1),
        ]);
        assert_eq!(
            texts(&index, "delta", 10),
            vec!["delta a", "delta b", "delta c"]
        );
    }

    #[test]
    fn empty_prefix_is_bounded() {
        let index = sample();
        let result = texts(&index, "", 2);
        assert_eq!(result, vec!["ёжик", "alpha three"]);
        assert_eq!(result.len(), 2);
        assert_eq!(index.len(), 5);
        assert!(!index.is_empty());
    }

    #[test]
    fn multiword_phrase() {
        let index = sample();
        assert_eq!(texts(&index, "beta serv", 10), vec!["beta server"]);
        assert_eq!(texts(&index, "beta server", 10), vec!["beta server"]);
    }

    #[test]
    fn missing_prefix_returns_empty() {
        let index = sample();
        assert!(index.suggest("zzz", 10).is_empty());
        assert!(SuggestIndex::from_phrases(Vec::new()).is_empty());
    }
}
