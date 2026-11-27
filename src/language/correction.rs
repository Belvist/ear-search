//! Исправление опечаток без требования совпадения первой буквы.
//!
//! Индекс строится по «делеционному соседству»: каждый термин каталога
//! разбивается на все подпоследовательности с удалением не более двух
//! символов. Токен запроса разбивается точно так же, поэтому опечатка в
//! первой букве (`аервер` → `сервер`) и перестановка (`сервре` → `сервер`)
//! дают общий ключ. Кандидаты затем проверяются точным взвешенным
//! расстоянием Дамерау — Левенштейна из `language::mod`.

use super::{weighted_damerau_levenshtein, EditWeights, Transform};
use std::collections::{BTreeMap, BTreeSet};

/// Максимальное взвешенное расстояние, при котором слово считается опечаткой.
const MAX_DISTANCE: f64 = 2.0;
/// Жёсткий предел кандидатов на один токен.
const MAX_CANDIDATES: usize = 64;
/// Сколько символов удаляется при построении ключа.
const MAX_DELETIONS: usize = 2;
/// Минимальная длина ключа; короткие ключи превратили бы индекс в полный перебор.
const MIN_KEY_CHARS: usize = 2;

/// Индекс опечаток, построенный из терминов каталога.
#[derive(Clone, Debug, Default)]
pub struct CorrectionIndex {
    /// Термины в детерминированном (лексикографическом) порядке.
    terms: Vec<String>,
    /// deleter-ключ → индексы терминов.
    keys: BTreeMap<String, Vec<usize>>,
}

impl CorrectionIndex {
    /// Строит индекс из списка терминов каталога.
    ///
    /// Повторы отбрасываются, порядок терминов детерминирован.
    pub fn from_terms(terms: impl IntoIterator<Item = String>) -> Self {
        let unique: BTreeSet<String> = terms.into_iter().collect();
        let terms: Vec<String> = unique.into_iter().collect();
        let mut keys: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (index, term) in terms.iter().enumerate() {
            for key in deletion_keys(term, MAX_DELETIONS) {
                if key.chars().count() < MIN_KEY_CHARS {
                    continue;
                }
                keys.entry(key).or_default().push(index);
            }
        }
        Self { terms, keys }
    }

    /// Кандидаты на исправление токена в детерминированном порядке.
    ///
    /// Сначала идут кандидаты той же длины, затем по расстоянию и тексту.
    /// Так лимит в 64 кандидата не «съедает» правильное слово той же длины.
    /// Технические SKU (цифры, дефисы) и очень короткие токены не исправляются.
    pub fn candidates(&self, token: &str) -> Vec<&str> {
        let lower = token.to_lowercase();
        if !eligible(&lower) {
            return Vec::new();
        }

        let mut found: BTreeSet<usize> = BTreeSet::new();
        for key in deletion_keys(&lower, MAX_DELETIONS) {
            if key.chars().count() < MIN_KEY_CHARS {
                continue;
            }
            if let Some(indices) = self.keys.get(&key) {
                for &index in indices {
                    found.insert(index);
                }
            }
        }

        let weights = EditWeights::default();
        let token_len = lower.chars().count() as i32;
        let mut ranked: Vec<(usize, f64, &str)> = Vec::new();
        for index in found {
            let term = self.terms[index].as_str();
            let length_diff = (term.chars().count() as i32 - token_len).unsigned_abs() as usize;
            if length_diff > MAX_DELETIONS {
                continue;
            }
            let distance = weighted_damerau_levenshtein(&lower, term, &weights);
            if distance <= 0.0 || distance > MAX_DISTANCE {
                continue;
            }
            ranked.push((length_diff, distance, term));
        }
        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.2.cmp(b.2))
        });
        ranked.truncate(MAX_CANDIDATES);
        ranked.into_iter().map(|(_, _, term)| term).collect()
    }
}

/// Базовый стоимостный коэффициент преобразования.
///
/// Для `Damerau` возвращается базовые 0.08; полная цена считается
/// функцией [`damerau_cost`] как `0.08 + 0.05 * distance`.
pub fn transform_cost(transform: Transform) -> f32 {
    match transform {
        Transform::Original => 0.0,
        Transform::Casefold => 0.01,
        Transform::NumberUnit => 0.05,
        Transform::Multiplier => 0.03,
        Transform::KeyboardLayout => 0.08,
        Transform::Damerau => 0.08,
        Transform::Synonym => 0.15,
        Transform::Morphology => 0.20,
        Transform::Transliteration => 0.35,
    }
}

/// Полная стоимость исправления опечатки с учётом расстояния.
pub fn damerau_cost(distance: f64) -> f32 {
    transform_cost(Transform::Damerau) + 0.05 * distance as f32
}

/// Стабильное имя преобразования для `compiler::ast::TokenCandidate::transform`.
pub fn transform_name(transform: Transform) -> &'static str {
    match transform {
        Transform::Original => "original",
        Transform::Casefold => "casefold",
        Transform::NumberUnit => "number_unit",
        Transform::Multiplier => "multiplier",
        Transform::KeyboardLayout => "keyboard_layout",
        Transform::Damerau => "damerau",
        Transform::Synonym => "synonym",
        Transform::Morphology => "morphology",
        Transform::Transliteration => "transliteration",
    }
}

/// Все подпоследовательности строки с удалением не более `max` символов.
fn deletion_keys(term: &str, max: usize) -> BTreeSet<String> {
    let chars: Vec<char> = term.chars().collect();
    let mut out = BTreeSet::new();
    let mut buffer = String::new();
    collect_deletions(&chars, 0, 0, max, &mut buffer, &mut out);
    out
}

fn collect_deletions(
    chars: &[char],
    index: usize,
    deleted: usize,
    max: usize,
    buffer: &mut String,
    out: &mut BTreeSet<String>,
) {
    if deleted > max {
        return;
    }
    if index == chars.len() {
        out.insert(buffer.clone());
        return;
    }
    buffer.push(chars[index]);
    collect_deletions(chars, index + 1, deleted, max, buffer, out);
    buffer.pop();
    if deleted < max {
        collect_deletions(chars, index + 1, deleted + 1, max, buffer, out);
    }
}

/// Опечатки исправляются только в alphabet-токенах разумной длины.
fn eligible(token: &str) -> bool {
    let length = token.chars().count();
    (4..=super::MAX_TYPO_TOKEN_CHARS).contains(&length) && token.chars().all(char::is_alphabetic)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> CorrectionIndex {
        CorrectionIndex::from_terms(
            ["сервер", "серверное", "оборудование", "windows", "ddr5"]
                .into_iter()
                .map(str::to_string),
        )
    }

    #[test]
    fn first_letter_typo_does_not_require_matching_first_letter() {
        let index = index();
        let candidates = index.candidates("аервер");
        assert!(candidates.contains(&"сервер"), "{candidates:?}");
    }

    #[test]
    fn transposition_is_found() {
        let index = index();
        let candidates = index.candidates("сервре");
        assert!(candidates.contains(&"сервер"), "{candidates:?}");
    }

    #[test]
    fn technical_skus_are_not_corrected() {
        let index = index();
        assert!(index.candidates("DDR5-64GB").is_empty());
        assert!(index.candidates("R760").is_empty());
        assert!(index.candidates("ddr5").is_empty());
    }

    #[test]
    fn cap_does_not_starve_exact_length() {
        // 100 слов длиной 7 имеют общий deleter-ключ «серве» с запросом
        // «сервре», но правильный «сервер» той же длины должен идти первым.
        let mut all: Vec<String> = (0..100).map(|i| format!("сервеы{i}")).collect();
        all.push("сервер".to_string());
        let index = CorrectionIndex::from_terms(all);
        let candidates = index.candidates("сервре");
        assert!(candidates.len() <= MAX_CANDIDATES);
        assert!(
            candidates.contains(&"сервер"),
            "exact-length candidate lost: {candidates:?}"
        );
        assert_eq!(candidates[0], "сервер");
    }

    #[test]
    fn transform_costs_match_table() {
        assert_eq!(transform_cost(Transform::Original), 0.0);
        assert_eq!(transform_cost(Transform::Casefold), 0.01);
        assert_eq!(transform_cost(Transform::Multiplier), 0.03);
        assert_eq!(transform_cost(Transform::NumberUnit), 0.05);
        assert_eq!(transform_cost(Transform::KeyboardLayout), 0.08);
        assert_eq!(transform_cost(Transform::Damerau), 0.08);
        assert_eq!(transform_cost(Transform::Synonym), 0.15);
        assert_eq!(transform_cost(Transform::Morphology), 0.20);
        assert_eq!(transform_cost(Transform::Transliteration), 0.35);
        assert!((damerau_cost(1.0) - 0.13).abs() < 1e-6);
    }

    #[test]
    fn order_is_deterministic() {
        let index = index();
        assert_eq!(index.candidates("сервре"), index.candidates("сервре"));
    }

    #[test]
    fn catalogue_dictionary_feeds_index_without_first_letter_filter() {
        let dictionary = crate::language::dictionary::TermDictionary::baseline();
        let correction = CorrectionIndex::from_terms(dictionary.all_terms().map(str::to_string));
        assert!(correction.candidates("сервре").contains(&"сервер"));
        assert!(dictionary.all_terms().any(|term| term == "сервер"));
    }
}
