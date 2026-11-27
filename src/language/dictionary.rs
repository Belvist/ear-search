//! Словарь терминов, автоматически строящийся из каталога.

use crate::index::Index;
use std::collections::BTreeMap;

/// Словарь с частотой документов и быстрым отбором кандидатов по длине.
#[derive(Clone, Debug, Default)]
pub struct TermDictionary {
    terms: BTreeMap<String, usize>,
    by_length: BTreeMap<usize, Vec<String>>,
}

impl TermDictionary {
    /// Базовый словарь из спецификации — используется вне поискового движка.
    pub fn baseline() -> Self {
        let mut dictionary = Self::default();
        for term in super::KNOWN_TERMS {
            dictionary.insert((*term).to_string(), 0);
        }
        dictionary
    }

    /// Словарь = базовые термины + все термины индекса с их document frequency.
    pub fn from_index(index: &Index) -> Self {
        let mut dictionary = Self::baseline();
        for (term, postings) in index.postings() {
            dictionary.insert(term.clone(), postings.len());
        }
        dictionary
    }

    fn insert(&mut self, term: String, document_frequency: usize) {
        if !self.terms.contains_key(&term) {
            self.by_length
                .entry(term.chars().count())
                .or_default()
                .push(term.clone());
        }
        self.terms
            .entry(term)
            .and_modify(|value| *value = (*value).max(document_frequency))
            .or_insert(document_frequency);
    }

    pub fn contains(&self, term: &str) -> bool {
        self.terms.contains_key(term)
    }

    pub fn len(&self) -> usize {
        self.terms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub fn document_frequency(&self, term: &str) -> usize {
        self.terms.get(term).copied().unwrap_or(0)
    }

    /// Все термины словаря в детерминированном порядке.
    ///
    /// Используется построителем индекса опечаток, которому нельзя ограничивать
    /// кандидатов первой буквой. Существующий `candidates()` сохраняется.
    pub fn all_terms(&self) -> impl Iterator<Item = &str> + '_ {
        self.terms.keys().map(String::as_str)
    }

    /// Кандидаты на исправление опечатки: близкая длина и общая первая буква.
    pub fn candidates(&self, token: &str) -> Vec<&str> {
        let length = token.chars().count();
        let first = token.chars().next();
        let mut result = Vec::new();
        // Точная длина обязана идти первой: иначе 64 кандидата из соседнего
        // ведра забивают лимит и правильное слово никогда не рассматривается.
        let mut buckets = vec![length];
        if length > 0 {
            buckets.push(length - 1);
        }
        buckets.push(length + 1);
        if length > 1 {
            buckets.push(length - 2);
        }
        buckets.push(length + 2);
        for bucket in buckets {
            if let Some(terms) = self.by_length.get(&bucket) {
                for term in terms {
                    if result.len() >= 64 {
                        return result;
                    }
                    if term.chars().next() == first {
                        result.push(term.as_str());
                    }
                }
            }
        }
        result
    }
}
