//! Решётка токен-кандидатов и ограниченный beam-поиск по ней.
//!
//! `compiler::ast::TokenCandidate::transform` — стабильная строка в lower_snake_case;
//! её источник — [`transform_name`]. Исходная форма токена всегда присутствует
//! в списке с нулевой стоимостью и никогда не теряется в beam.

use super::correction::{damerau_cost, transform_cost, transform_name, CorrectionIndex};
use super::dictionary::TermDictionary;
use super::{
    fix_layout, lookup_synonym, normalize_number, strip_inflection, transliterate, Context,
    EditWeights, Transform,
};
use crate::compiler::ast::{EntityType, TokenCandidate};
use crate::document::tokenize;
use crate::language::weighted_damerau_levenshtein;
use std::cmp::Ordering;

/// Один список кандидатов на каждый токен запроса.
///
/// Порядок внутри списка: по возрастанию стоимости, затем по тексту и имени
/// преобразования. Нулевая стоимость у `original` гарантирует, что исходная
/// форма идёт первой.
pub fn token_candidates(
    raw: &str,
    context: Context,
    dictionary: &TermDictionary,
    correction: &CorrectionIndex,
) -> Vec<Vec<TokenCandidate>> {
    let canonical = tokenize(raw);
    let originals = raw_tokens(raw);
    if canonical.len() == originals.len() {
        canonical
            .iter()
            .zip(originals.iter())
            .map(|(lower, original)| {
                candidates_for_token(original, lower, context, dictionary, correction)
            })
            .collect()
    } else {
        canonical
            .iter()
            .map(|lower| candidates_for_token(lower, lower, context, dictionary, correction))
            .collect()
    }
}

/// Ограниченный beam-поиск по решётке.
///
/// Каждый элемент результата — одна последовательность кандидатов (по одному
/// на токен). Оценка последовательности: сумма стоимостей минус скромный бонус
/// за редкость термина и контекст, плюс штраф за несовместимость соседей.
/// Меньше — правдоподобнее. Разрешения раз в `beam`, детерминированный
/// tie-break по тексту и преобразованию. Полностью исходный путь сохраняется,
/// если его стоимость конечна.
pub fn build_lattice(
    raw: &str,
    context: Context,
    dictionary: &TermDictionary,
    correction: &CorrectionIndex,
    df: impl Fn(&str) -> usize,
    beam: usize,
) -> Vec<Vec<TokenCandidate>> {
    if raw.is_empty() {
        return Vec::new();
    }

    let mut per_token = token_candidates(raw, context, dictionary, correction);
    if per_token.is_empty() {
        // Запрос из одних знаков или пробелов: всё равно возвращаем исходную форму.
        let token = if raw.trim().is_empty() {
            raw
        } else {
            raw.trim()
        };
        let lower = token.to_lowercase();
        per_token.push(candidates_for_token(
            token, &lower, context, dictionary, correction,
        ));
    }

    let beam = beam.max(1);
    let mut states: Vec<(f32, Vec<TokenCandidate>)> = vec![(0.0, Vec::new())];

    for candidates in &per_token {
        let mut next: Vec<(f32, Vec<TokenCandidate>)> =
            Vec::with_capacity(states.len() * candidates.len());
        for (penalty, sequence) in &states {
            let previous = sequence.last();
            for candidate in candidates {
                let mut value = *penalty + candidate.cost;
                value -= informativeness(df(&candidate.text));
                value -= context_bonus(candidate, context);
                if let Some(previous) = previous {
                    value += compatibility(previous, candidate);
                }
                let mut extended = sequence.clone();
                extended.push(candidate.clone());
                next.push((value, extended));
            }
        }
        next.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| sequence_cmp(&a.1, &b.1)));
        next.truncate(beam);
        states = next;
    }

    if !states.iter().any(|(_, sequence)| is_all_original(sequence)) {
        let original: Vec<TokenCandidate> = per_token
            .iter()
            .map(|list| {
                list.iter()
                    .find(|candidate| candidate.transform == transform_name(Transform::Original))
                    .cloned()
                    .expect("original candidate always exists")
            })
            .collect();
        let cost: f32 = original.iter().map(|candidate| candidate.cost).sum();
        if cost.is_finite() {
            if states.len() < beam {
                states.push((cost, original));
            } else {
                states[beam - 1] = (cost, original);
            }
        }
    }

    states.into_iter().map(|(_, sequence)| sequence).collect()
}

/// Генерация кандидатов для одного токена.
fn candidates_for_token(
    original: &str,
    lower: &str,
    context: Context,
    dictionary: &TermDictionary,
    correction: &CorrectionIndex,
) -> Vec<TokenCandidate> {
    let mut out = Vec::new();
    let base_confidence = if dictionary.contains(lower) { 1.0 } else { 0.5 };
    push(
        &mut out,
        original.to_string(),
        Transform::Original,
        base_confidence,
        transform_cost(Transform::Original),
    );

    if lower != original {
        let confidence = if dictionary.contains(lower) {
            0.99
        } else {
            0.6
        };
        push(
            &mut out,
            lower.to_string(),
            Transform::Casefold,
            confidence,
            transform_cost(Transform::Casefold),
        );
    }

    if let Some(interpretation) = normalize_number(lower, context) {
        push(
            &mut out,
            interpretation.text,
            interpretation.transform,
            interpretation.confidence,
            transform_cost(interpretation.transform),
        );
    }
    if let Some(target) = lookup_synonym(lower) {
        push(
            &mut out,
            target.to_string(),
            Transform::Synonym,
            0.85,
            transform_cost(Transform::Synonym),
        );
    }
    if let Some(fixed) = fix_layout(lower) {
        push(
            &mut out,
            fixed,
            Transform::KeyboardLayout,
            0.92,
            transform_cost(Transform::KeyboardLayout),
        );
    }

    let weights = EditWeights::default();
    for word in correction.candidates(lower) {
        let distance = weighted_damerau_levenshtein(lower, word, &weights);
        let longest = lower.chars().count().max(word.chars().count());
        let confidence = (1.0 - distance / (longest as f64 + 1.0)) as f32;
        push(
            &mut out,
            word.to_string(),
            Transform::Damerau,
            confidence,
            damerau_cost(distance),
        );
    }

    if let Some(stem) = strip_inflection(lower) {
        push(
            &mut out,
            stem,
            Transform::Morphology,
            0.8,
            transform_cost(Transform::Morphology),
        );
    }
    if let Some(term) = transliterate(lower) {
        push(
            &mut out,
            term,
            Transform::Transliteration,
            0.65,
            transform_cost(Transform::Transliteration),
        );
    }

    out.sort_by(|a, b| {
        a.cost
            .total_cmp(&b.cost)
            .then_with(|| a.text.cmp(&b.text))
            .then_with(|| a.transform.cmp(&b.transform))
    });
    out
}

fn push(
    out: &mut Vec<TokenCandidate>,
    text: String,
    transform: Transform,
    confidence: f32,
    cost: f32,
) {
    let name = transform_name(transform);
    if let Some(existing) = out
        .iter_mut()
        .find(|candidate| candidate.text == text && candidate.transform == name)
    {
        if cost < existing.cost || (cost == existing.cost && confidence > existing.confidence) {
            existing.cost = cost;
            existing.confidence = confidence;
        }
        return;
    }
    out.push(TokenCandidate {
        text,
        transform: name.to_string(),
        confidence,
        cost,
    });
}

/// Редкий термин даёт небольшой информационный бонус.
fn informativeness(df: usize) -> f32 {
    0.02 / (1.0 + (df as f32).ln_1p())
}

/// Поддержка контекста цены и единиц измерения.
fn context_bonus(candidate: &TokenCandidate, context: Context) -> f32 {
    match candidate.transform.as_str() {
        "multiplier" => {
            if context.price {
                0.04
            } else {
                -0.04
            }
        }
        "number_unit" if context.price => 0.01,
        "number_unit" => 0.0,
        _ => 0.0,
    }
}

/// Грубая классификация кандидата для проверки совместимости соседей.
fn entity_type(candidate: &TokenCandidate) -> EntityType {
    let text = candidate.text.trim();
    if text.chars().any(char::is_whitespace) {
        return EntityType::Product;
    }
    let upper = text.to_uppercase();
    if upper.ends_with(" GB") || upper.ends_with(" MB") || upper.ends_with(" TB") {
        return EntityType::Attribute;
    }
    if is_numeric(candidate) {
        return EntityType::Attribute;
    }
    if text.chars().any(|ch| ch.is_ascii_digit()) {
        return EntityType::Model;
    }
    EntityType::Category
}

fn is_numeric(candidate: &TokenCandidate) -> bool {
    candidate.text.trim().parse::<f64>().is_ok()
}

fn is_unit(candidate: &TokenCandidate) -> bool {
    let upper = candidate.text.trim().to_uppercase();
    upper.ends_with(" GB") || upper.ends_with(" MB") || upper.ends_with(" TB")
}

/// Штрафы за несовместимые пары: две единицы подряд, единица перед другой
/// сущностью, две многословные сущности подряд.
///
/// Обычная пара «сущность → единица» (`сервер 64гб`) не штрафуется: число
/// находится внутри самого кандидата-единицы, а не в предыдущем токене.
fn compatibility(previous: &TokenCandidate, next: &TokenCandidate) -> f32 {
    let previous_type = entity_type(previous);
    let next_type = entity_type(next);
    if is_unit(previous) && is_unit(next) {
        return -0.05;
    }
    if is_unit(previous) && previous_type != next_type {
        return -0.02;
    }
    if previous_type == EntityType::Product && next_type == EntityType::Product {
        return -0.03;
    }
    0.0
}

fn sequence_cmp(left: &[TokenCandidate], right: &[TokenCandidate]) -> Ordering {
    for (a, b) in left.iter().zip(right.iter()) {
        let order = a
            .text
            .cmp(&b.text)
            .then_with(|| a.transform.cmp(&b.transform));
        if order != Ordering::Equal {
            return order;
        }
    }
    left.len().cmp(&right.len())
}

fn is_all_original(sequence: &[TokenCandidate]) -> bool {
    !sequence.is_empty()
        && sequence
            .iter()
            .all(|candidate| candidate.transform == transform_name(Transform::Original))
}

/// Делит исходный текст так же, как `tokenize`, но сохраняет регистр и не
/// применяет `folded_char`. Позволяет оставить исходную форму токена в решётке.
fn raw_tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    let mut previous: Option<char> = None;
    for (index, &ch) in chars.iter().enumerate() {
        let decimal_separator = (ch == '.' || ch == ',')
            && previous.is_some_and(|symbol| symbol.is_ascii_digit())
            && chars
                .get(index + 1)
                .is_some_and(|next| next.is_ascii_digit());
        if ch.is_alphanumeric() || decimal_separator {
            current.push(ch);
            previous = Some(ch);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
            previous = None;
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn setup() -> (TermDictionary, CorrectionIndex) {
        (
            TermDictionary::baseline(),
            CorrectionIndex::from_terms(
                super::super::KNOWN_TERMS
                    .iter()
                    .map(|term| (*term).to_string()),
            ),
        )
    }

    #[test]
    fn preserves_original_and_creates_alternatives() {
        let (dictionary, correction) = setup();
        let per_token = token_candidates("Серверы", Context::default(), &dictionary, &correction);
        assert_eq!(per_token.len(), 1);
        assert_eq!(per_token[0][0].text, "Серверы");
        assert_eq!(per_token[0][0].transform, "original");
        assert_eq!(per_token[0][0].cost, 0.0);
        assert!(per_token[0]
            .iter()
            .any(|candidate| candidate.transform == "casefold"));
        assert!(per_token[0]
            .iter()
            .any(|candidate| candidate.transform == "morphology"));
    }

    #[test]
    fn ambiguous_query_yields_two_distinct_sequences() {
        let (dictionary, correction) = setup();
        let lattice = build_lattice(
            "серверы",
            Context::default(),
            &dictionary,
            &correction,
            |term| term.len(),
            8,
        );
        assert!(lattice.len() >= 2, "{lattice:?}");
        let distinct: BTreeSet<String> = lattice
            .iter()
            .map(|sequence| {
                sequence
                    .iter()
                    .map(|candidate| format!("{}:{}", candidate.text, candidate.transform))
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect();
        assert!(distinct.len() >= 2);
    }

    #[test]
    fn beam_is_deterministic() {
        let (dictionary, correction) = setup();
        let first = build_lattice(
            "серверы 64гб",
            Context { price: false },
            &dictionary,
            &correction,
            |term| term.len(),
            4,
        );
        let second = build_lattice(
            "серверы 64гб",
            Context { price: false },
            &dictionary,
            &correction,
            |term| term.len(),
            4,
        );
        assert_eq!(first, second);
    }

    #[test]
    fn beam_is_never_empty_for_non_empty_input() {
        let (dictionary, correction) = setup();
        assert_eq!(
            build_lattice(
                "сервер",
                Context::default(),
                &dictionary,
                &correction,
                |_| 0,
                1
            )
            .len(),
            1
        );
        let punctuation = build_lattice(
            "!!!",
            Context::default(),
            &dictionary,
            &correction,
            |_| 0,
            4,
        );
        assert_eq!(punctuation.len(), 1);
        assert_eq!(punctuation[0][0].text, "!!!");
        let spaces = build_lattice(
            "   ",
            Context::default(),
            &dictionary,
            &correction,
            |_| 0,
            4,
        );
        assert_eq!(spaces.len(), 1);
        assert_eq!(spaces[0][0].text, "   ");
    }

    #[test]
    fn cost_affects_order_and_all_original_survives() {
        let (dictionary, correction) = setup();
        let per_token = token_candidates("серверы", Context::default(), &dictionary, &correction);
        let costs: Vec<f32> = per_token[0]
            .iter()
            .map(|candidate| candidate.cost)
            .collect();
        assert!(costs.windows(2).all(|pair| pair[0] <= pair[1]), "{costs:?}");

        let lattice = build_lattice(
            "серверы",
            Context::default(),
            &dictionary,
            &correction,
            |_| 0,
            1,
        );
        assert_eq!(lattice.len(), 1);
        assert!(is_all_original(&lattice[0]), "{:?}", lattice[0]);
    }

    #[test]
    fn technical_tokens_do_not_get_typo_candidates() {
        let (dictionary, correction) = setup();
        let per_token = token_candidates(
            "R760 DDR5-64GB",
            Context::default(),
            &dictionary,
            &correction,
        );
        assert!(per_token
            .iter()
            .flatten()
            .all(|candidate| candidate.transform != "damerau"));
    }
}
