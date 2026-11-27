//! EAR Language Engine — собственный языковой процессор, не нейросеть.
//!
//! В блоке 1 это реализация по таблице примеров ТЗ, **не порт** `textnorm.go`.
//! Порт запланирован после получения исходников Earflow; goldens останутся
//! неизменными и будут использоваться как контракт совместимости.
//!
//! Ни одна интерпретация не заменяет исходную форму без следа: исходный запрос
//! хранится в `original`, все варианты — в `alternatives` вместе с уверенностью.

use crate::document::tokenize;
use std::cmp::Ordering;

pub mod correction;
pub mod dictionary;
pub mod lattice;

/// Единый порог уверенности: варианты ниже него не участвуют в поиске.
pub const MIN_ALTERNATIVE_CONFIDENCE: f32 = 0.35;
/// Ограничение длины токена для Дамерау — Левенштейна (DP-таблица O(n·m)).
const MAX_TYPO_TOKEN_CHARS: usize = 64;

/// Преобразование, породившее интерпретацию.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transform {
    Original,
    Casefold,
    KeyboardLayout,
    Damerau,
    Morphology,
    Transliteration,
    Synonym,
    NumberUnit,
    Multiplier,
}

/// Одна интерпретация токена с оценкой уверенности (эвристика, не обученная модель).
#[derive(Clone, Debug, PartialEq)]
pub struct Interpretation {
    pub text: String,
    pub transform: Transform,
    pub confidence: f32,
}

/// Контекст нормализации. `price` включает Interpretation `300к` → `300000`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Context {
    pub price: bool,
}

/// Результат нормализации: исходная форма, каноническая форма,
/// выбранная интерпретация каждого токена и все остальные варианты.
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedQuery {
    pub original: String,
    pub canonical: String,
    pub selected: Vec<Interpretation>,
    pub alternatives: Vec<Interpretation>,
}

/// Веса взвешенного расстояния Дамерау — Левенштейна (OSA).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditWeights {
    pub substitute: f64,
    pub insert: f64,
    pub delete: f64,
    pub transpose: f64,
}

impl Default for EditWeights {
    fn default() -> Self {
        Self {
            substitute: 1.0,
            insert: 0.9,
            delete: 0.9,
            transpose: 1.0,
        }
    }
}

/// Взвешенное расстояние Дамерау — Левенштейна (optimal string alignment).
pub fn weighted_damerau_levenshtein(a: &str, b: &str, weights: &EditWeights) -> f64 {
    let left: Vec<char> = a.chars().collect();
    let right: Vec<char> = b.chars().collect();
    let rows = left.len() + 1;
    let cols = right.len() + 1;
    let mut dp = vec![0.0f64; rows * cols];
    let at = |i: usize, j: usize| i * cols + j;

    for i in 0..rows {
        dp[at(i, 0)] = i as f64 * weights.delete;
    }
    for j in 0..cols {
        dp[at(0, j)] = j as f64 * weights.insert;
    }
    for i in 1..rows {
        for j in 1..cols {
            let substitution = if left[i - 1] == right[j - 1] {
                0.0
            } else {
                weights.substitute
            };
            let mut best = (dp[at(i - 1, j)] + weights.delete)
                .min(dp[at(i, j - 1)] + weights.insert)
                .min(dp[at(i - 1, j - 1)] + substitution);
            if i > 1 && j > 1 && left[i - 1] == right[j - 2] && left[i - 2] == right[j - 1] {
                best = best.min(dp[at(i - 2, j - 2)] + weights.transpose);
            }
            dp[at(i, j)] = best;
        }
    }
    dp[at(left.len(), right.len())]
}

pub(crate) const KNOWN_TERMS: &[&str] = &[
    "сервер",
    "серверное",
    "оборудование",
    "ram",
    "windows",
    "vmware",
    "kingston",
    "ddr5",
    "1с",
    "процессор",
    "компьютер",
];

/// Слова, для которых исправление раскладки подтверждено тестами Earflow.
/// Отдельный список, чтобы не превращать случайный латинский бренд в кириллицу.
const LAYOUT_TARGETS: &[&str] = &["привет", "платина", "скалли", "милано"];

const SYNONYMS: &[(&str, &str)] = &[
    ("сервак", "серверное оборудование"),
    ("серверная", "серверное оборудование"),
    ("оперативка", "ram"),
    ("винда", "windows"),
];

/// Раскладка QWERTY → ЙЦУКЕН (физические клавиши).
const LAYOUT_EN_RU: &[(char, char)] = &[
    ('q', 'й'),
    ('w', 'ц'),
    ('e', 'у'),
    ('r', 'к'),
    ('t', 'е'),
    ('y', 'н'),
    ('u', 'г'),
    ('i', 'ш'),
    ('o', 'щ'),
    ('p', 'з'),
    ('[', 'х'),
    (']', 'ъ'),
    (';', 'ж'),
    ('\'', 'э'),
    ('`', 'ё'),
    (',', 'б'),
    ('.', 'ю'),
    ('a', 'ф'),
    ('s', 'ы'),
    ('d', 'в'),
    ('f', 'а'),
    ('g', 'п'),
    ('h', 'р'),
    ('j', 'о'),
    ('k', 'л'),
    ('l', 'д'),
    ('z', 'я'),
    ('x', 'ч'),
    ('c', 'с'),
    ('v', 'м'),
    ('b', 'и'),
    ('n', 'т'),
    ('m', 'ь'),
];

const RU_EN: &[(char, &str)] = &[
    ('а', "a"),
    ('б', "b"),
    ('в', "v"),
    ('г', "g"),
    ('д', "d"),
    ('е', "e"),
    ('ё', "e"),
    ('ж', "zh"),
    ('з', "z"),
    ('и', "i"),
    ('й', "y"),
    ('к', "k"),
    ('л', "l"),
    ('м', "m"),
    ('н', "n"),
    ('о', "o"),
    ('п', "p"),
    ('р', "r"),
    ('с', "s"),
    ('т', "t"),
    ('у', "u"),
    ('ф', "f"),
    ('х', "h"),
    ('ц', "ts"),
    ('ч', "ch"),
    ('ш', "sh"),
    ('щ', "sch"),
    ('ъ', ""),
    ('ы', "y"),
    ('ь', ""),
    ('э', "e"),
    ('ю', "yu"),
    ('я', "ya"),
];

const EN_RU: &[(char, char)] = &[
    ('a', 'а'),
    ('b', 'б'),
    ('c', 'с'),
    ('d', 'д'),
    ('e', 'е'),
    ('f', 'ф'),
    ('g', 'г'),
    ('h', 'х'),
    ('i', 'и'),
    ('j', 'й'),
    ('k', 'к'),
    ('l', 'л'),
    ('m', 'м'),
    ('n', 'н'),
    ('o', 'о'),
    ('p', 'п'),
    ('q', 'к'),
    ('r', 'р'),
    ('s', 'с'),
    ('t', 'т'),
    ('u', 'у'),
    ('v', 'в'),
    ('w', 'в'),
    ('x', 'х'),
    ('y', 'й'),
    ('z', 'з'),
];

const RU_INFLECTIONS: &[&str] = &[
    "ами", "ями", "ах", "ях", "ов", "ев", "ом", "ем", "ий", "ая", "ое", "ые", "ую", "юю", "а", "я",
    "у", "ю", "е", "и", "ы", "ь",
];

fn is_known(term: &str) -> bool {
    let lower = term.to_lowercase();
    KNOWN_TERMS.contains(&lower.as_str())
}

fn lookup_synonym(term: &str) -> Option<&'static str> {
    SYNONYMS
        .iter()
        .find(|(from, _)| *from == term)
        .map(|(_, to)| *to)
}

/// Исправляет набор текста, набранного английской раскладкой на русской.
fn fix_layout(token: &str) -> Option<String> {
    if token.chars().count() < 3 || !token.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let mut result = String::with_capacity(token.len());
    let mut changed = false;
    for ch in token.chars() {
        if let Some((_, ru)) = LAYOUT_EN_RU
            .iter()
            .find(|(en, _)| *en == ch.to_ascii_lowercase())
        {
            result.push(if ch.is_ascii_uppercase() {
                ru.to_ascii_uppercase()
            } else {
                *ru
            });
            changed = true;
        } else {
            result.push(ch);
        }
    }
    if changed && (is_known(&result) || is_layout_target(&result)) {
        Some(result)
    } else {
        None
    }
}

fn is_layout_target(term: &str) -> bool {
    let lower = term.to_lowercase();
    LAYOUT_TARGETS.contains(&lower.as_str())
}

/// Полный обмен раскладки в обе стороны (совместимость с `textnorm.go`).
/// Возвращает пустую строку, если ни один символ не изменился.
pub fn swap_keyboard_layout(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    for ch in text.chars() {
        if let Some((_, ru)) = LAYOUT_EN_RU
            .iter()
            .find(|(en, _)| *en == ch.to_ascii_lowercase())
        {
            out.push(if ch.is_ascii_uppercase() {
                ru.to_ascii_uppercase()
            } else {
                *ru
            });
            changed = true;
            continue;
        }
        let lower = ch.to_lowercase().next();
        if let Some((en, _)) =
            lower.and_then(|value| LAYOUT_EN_RU.iter().find(|(_, ru)| *ru == value))
        {
            out.push(if ch.is_uppercase() {
                en.to_ascii_uppercase()
            } else {
                *en
            });
            changed = true;
        } else {
            out.push(ch);
        }
    }
    if changed {
        out
    } else {
        String::new()
    }
}

/// Кириллица → латиница по таблице `textnorm.go`.
pub fn transliterate_cyrillic(text: &str) -> String {
    let collapsed: String = tokenize(text).join(" ");
    let processed: String = collapsed.chars().take(120).collect();
    let mut out = String::new();
    let mut changed = false;
    for ch in processed.chars() {
        if let Some((_, latin)) = RU_EN.iter().find(|(ru, _)| *ru == ch) {
            out.push_str(latin);
            changed = true;
        } else {
            out.push(ch);
        }
    }
    if changed {
        out
    } else {
        String::new()
    }
}

const LATIN_TO_CYR: &[(&str, &str)] = &[
    ("shch", "щ"),
    ("sch", "щ"),
    ("yo", "е"),
    ("yu", "ю"),
    ("ya", "я"),
    ("zh", "ж"),
    ("ch", "ч"),
    ("sh", "ш"),
    ("ts", "ц"),
    ("ph", "ф"),
    ("ck", "к"),
    ("a", "а"),
    ("b", "б"),
    ("c", "к"),
    ("v", "в"),
    ("g", "г"),
    ("d", "д"),
    ("e", "е"),
    ("z", "з"),
    ("i", "и"),
    ("j", "й"),
    ("y", "и"),
    ("k", "к"),
    ("l", "л"),
    ("m", "м"),
    ("n", "н"),
    ("o", "о"),
    ("p", "п"),
    ("q", "к"),
    ("r", "р"),
    ("s", "с"),
    ("t", "т"),
    ("u", "у"),
    ("f", "ф"),
    ("w", "в"),
    ("x", "кс"),
    ("h", "х"),
];

/// Латиница → кириллица жадным разбором по самой длинной клавише.
pub fn transliterate_latin(text: &str) -> String {
    let lower = text.to_lowercase();
    let mut out = String::new();
    let mut changed = false;
    for part in lower.split_whitespace() {
        let chars: Vec<char> = part.chars().collect();
        let mut index = 0usize;
        while index < chars.len() {
            let mut matched = false;
            for (from, to) in LATIN_TO_CYR {
                let pattern: Vec<char> = from.chars().collect();
                if chars[index..].starts_with(&pattern) {
                    out.push_str(to);
                    changed = true;
                    index += pattern.len();
                    matched = true;
                    break;
                }
            }
            if !matched {
                out.push(chars[index]);
                index += 1;
            }
        }
        out.push(' ');
    }
    if changed {
        out.trim().to_string()
    } else {
        String::new()
    }
}

fn format_number(value: f64) -> String {
    // Умножение на 1000 даёт бинарный артефакт (1.005 * 1000 → 1004.999...).
    // Ограниченное округление убирает его, не меняя большие значения.
    let rounded = if value.abs() < 1e12 {
        (value * 1e9).round() / 1e9
    } else {
        value
    };
    if rounded.fract().abs() < 1e-9 {
        format!("{}", rounded as u64)
    } else {
        format!("{rounded}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

/// Нормализует числительные с единицами и кратными приставками.
fn normalize_number(token: &str, context: Context) -> Option<Interpretation> {
    let mut split = 0usize;
    for (index, ch) in token.char_indices() {
        if ch.is_ascii_digit() || ch == ',' || ch == '.' {
            split = index + ch.len_utf8();
        } else {
            break;
        }
    }
    if split == 0 || split == token.len() {
        return None;
    }
    let value: f64 = token[..split].replace(',', ".").parse().ok()?;
    let suffix = token[split..].to_lowercase();
    let (text, transform, confidence) = match suffix.as_str() {
        "гб" | "gb" => (
            format!("{} GB", format_number(value)),
            Transform::NumberUnit,
            0.95,
        ),
        "мб" | "mb" => (
            format!("{} MB", format_number(value)),
            Transform::NumberUnit,
            0.95,
        ),
        "тб" | "tb" => (
            format!("{} TB", format_number(value)),
            Transform::NumberUnit,
            0.95,
        ),
        "к" | "k" if context.price => (format_number(value * 1000.0), Transform::Multiplier, 0.97),
        "к" | "k" => (format_number(value * 1000.0), Transform::Multiplier, 0.4),
        _ => return None,
    };
    Some(Interpretation {
        text,
        transform,
        confidence,
    })
}

fn strip_inflection(token: &str) -> Option<String> {
    if token.chars().count() < 5 {
        return None;
    }
    for suffix in RU_INFLECTIONS {
        if let Some(stem) = token.strip_suffix(suffix) {
            if stem.chars().count() >= 4 && is_known(stem) {
                return Some(stem.to_string());
            }
        }
    }
    None
}

/// Транслитерация только тогда, когда результат — известный термин.
fn transliterate(token: &str) -> Option<String> {
    if token.chars().all(|c| c.is_ascii_alphabetic()) {
        let mut out = String::new();
        for ch in token.chars() {
            let (_, ru) = EN_RU
                .iter()
                .find(|(en, _)| *en == ch.to_ascii_lowercase())?;
            out.push(*ru);
        }
        if is_known(&out) {
            return Some(out);
        }
    }
    if token
        .chars()
        .all(|c: char| matches!(c, '\u{0410}'..='\u{044f}' | '\u{0451}'))
    {
        let mut out = String::new();
        for ch in token.chars() {
            let lower = ch.to_lowercase().next()?;
            let (_, latin) = RU_EN.iter().find(|(ru, _)| *ru == lower)?;
            out.push_str(latin);
        }
        if is_known(&out) {
            return Some(out);
        }
    }
    None
}

fn priority(transform: Transform) -> u8 {
    match transform {
        Transform::Original => 0,
        Transform::Casefold => 1,
        Transform::NumberUnit | Transform::Multiplier => 2,
        Transform::KeyboardLayout => 3,
        Transform::Damerau => 4,
        Transform::Synonym => 5,
        Transform::Morphology => 6,
        Transform::Transliteration => 7,
    }
}

fn best_candidate(candidates: &[Interpretation]) -> Interpretation {
    candidates
        .iter()
        .max_by(|a, b| {
            a.confidence
                .partial_cmp(&b.confidence)
                .unwrap_or(Ordering::Equal)
                .then_with(|| priority(b.transform).cmp(&priority(a.transform)))
        })
        .expect("original interpretation always exists")
        .clone()
}

/// Нормализует запрос с базовым словарём.
pub fn normalize(raw: &str, context: Context) -> NormalizedQuery {
    normalize_with(raw, context, &dictionary::TermDictionary::baseline())
}

/// Нормализует запрос со словарём, построенным из каталога.
pub fn normalize_with(
    raw: &str,
    context: Context,
    dictionary: &dictionary::TermDictionary,
) -> NormalizedQuery {
    let original = raw.trim().to_string();
    // Ограничение длины запроса перенесено из textnorm.go: 120 символов
    // после свёртки пробелов. Исходная форма сохраняется полностью.
    let collapsed = tokenize(&original).join(" ");
    let processed: String = collapsed.chars().take(120).collect();
    let mut canonical = Vec::new();
    let mut selected = Vec::new();
    let mut alternatives = Vec::new();

    for token in tokenize(&processed) {
        let mut candidates = Vec::new();
        let base_confidence = if dictionary.contains(&token) {
            1.0
        } else {
            0.5
        };
        candidates.push(Interpretation {
            text: token.clone(),
            transform: Transform::Original,
            confidence: base_confidence,
        });

        let lower = token.to_lowercase();
        if lower != token {
            candidates.push(Interpretation {
                text: lower.clone(),
                transform: Transform::Casefold,
                confidence: if dictionary.contains(&lower) {
                    0.99
                } else {
                    0.6
                },
            });
        }

        if let Some(interpretation) = normalize_number(&lower, context) {
            candidates.push(interpretation);
        }
        if let Some(target) = lookup_synonym(&lower) {
            candidates.push(Interpretation {
                text: target.to_string(),
                transform: Transform::Synonym,
                confidence: 0.85,
            });
        }
        if let Some(fixed) = fix_layout(&lower) {
            candidates.push(Interpretation {
                text: fixed,
                transform: Transform::KeyboardLayout,
                confidence: 0.92,
            });
        }
        {
            let weights = EditWeights::default();
            let allowed = if lower.chars().count() >= 8 { 2.0 } else { 1.0 };
            // Короткие токены и числа не нуждаются в исправлении опечаток:
            // иначе `1` превращается в `1с`, а `0,3к` — в `0 3000`.
            let typo_candidate = lower.chars().count() >= 4
                && lower.chars().count() <= MAX_TYPO_TOKEN_CHARS
                && !lower.chars().any(|ch| ch.is_ascii_digit());
            for word in dictionary
                .candidates(&lower)
                .into_iter()
                .filter(|_| typo_candidate)
            {
                let distance = weighted_damerau_levenshtein(&lower, word, &weights);
                if distance > 0.0 && distance <= allowed {
                    let longest = lower.chars().count().max(word.chars().count());
                    let confidence = (1.0 - distance / (longest as f64 + 1.0)) as f32;
                    candidates.push(Interpretation {
                        text: word.to_string(),
                        transform: Transform::Damerau,
                        confidence,
                    });
                }
            }
        }
        if let Some(stem) = strip_inflection(&lower) {
            candidates.push(Interpretation {
                text: stem,
                transform: Transform::Morphology,
                confidence: 0.8,
            });
        }
        if let Some(term) = transliterate(&lower) {
            candidates.push(Interpretation {
                text: term,
                transform: Transform::Transliteration,
                confidence: 0.65,
            });
        }

        let chosen = best_candidate(&candidates);
        canonical.push(chosen.text.clone());
        selected.push(chosen.clone());
        for candidate in candidates {
            if candidate == chosen || candidate.confidence < MIN_ALTERNATIVE_CONFIDENCE {
                continue;
            }
            if alternatives.iter().any(|existing: &Interpretation| {
                existing.text == candidate.text && existing.transform == candidate.transform
            }) {
                continue;
            }
            alternatives.push(candidate);
        }
    }

    NormalizedQuery {
        original,
        canonical: canonical.join(" "),
        selected,
        alternatives,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damerau_transposition_cost_is_one() {
        let weights = EditWeights::default();
        assert_eq!(
            weighted_damerau_levenshtein("сервер", "сервер", &weights),
            0.0
        );
        assert_eq!(
            weighted_damerau_levenshtein("сервре", "сервер", &weights),
            1.0
        );
        assert!(weighted_damerau_levenshtein("cthdth", "сервер", &weights) > 5.0);
    }

    #[test]
    fn layout_mapping() {
        assert_eq!(fix_layout("cthdth"), Some("сервер".to_string()));
        assert_eq!(fix_layout("serwer"), None);
    }
}
