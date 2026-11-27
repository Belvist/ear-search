//! Скоринг и объяснение доказательств Evidence Ranking V1.
//!
//! Итоговая оценка документа: `S(q,d) = I * C * sum_i w_i * f_i`, где
//! `I` — пригодность (`0` означает жёсткую непригодность), `C` —
//! уверенность интерпретации. `explain` возвращает вклады `w_i * f_i`
//! без `I` и `C`: множители одинаковы для всех признаков документа и
//! накладываются на сумму снаружи.
//!
//! Порядок признаков в объяснении детерминирован: убывание модуля вклада,
//! при равенстве — порядок из контракта `EvidenceFeatures::NAMES`.

use super::evidence::{EvidenceFeatures, RankingWeights};

/// Необработанная линейная оценка `sum_i w_i * f_i` (без `I` и `C`).
fn raw_score(features: &EvidenceFeatures, weights: &RankingWeights) -> f32 {
    let f = features.as_slice();
    let w = weights.as_slice();
    let mut score = 0.0f32;
    for i in 0..11 {
        score += w[i] * f[i];
    }
    score
}

/// `S(q,d) = I * C * sum_i w_i * f_i`.
///
/// Жёсткая непригодность (`I == 0`), отрицательная или нечисловая
/// пригодность и нечисловая уверенность дают ровно `0.0`: проверка
/// делается до вычисления суммы, поэтому даже переполнение raw score
/// не может «просочиться» в результат непригодного документа.
/// Знак `C` не ограничивается — он задаётся интерпретацией запроса.
pub fn evidence_score(
    features: &EvidenceFeatures,
    weights: &RankingWeights,
    eligibility: f32,
    confidence: f32,
) -> f32 {
    if eligibility == 0.0
        || !eligibility.is_finite()
        || !confidence.is_finite()
        || eligibility < 0.0
    {
        return 0.0;
    }
    let score = raw_score(features, weights) * eligibility * confidence;
    if score.is_finite() {
        score
    } else {
        0.0
    }
}

/// Вклады `w_i * f_i` со всеми 11 именами из контракта, отсортированные
/// по убыванию модуля вклада. Сумма вкладов равна необработанной оценке
/// (с точностью до порядка сложения чисел с плавающей точкой).
pub fn explain(features: &EvidenceFeatures, weights: &RankingWeights) -> Vec<(&'static str, f32)> {
    let f = features.as_slice();
    let w = weights.as_slice();
    let mut entries: Vec<(usize, &'static str, f32)> = (0..11)
        .map(|i| (i, EvidenceFeatures::NAMES[i], w[i] * f[i]))
        .collect();

    entries.sort_by(|a, b| {
        let left = a.2.abs();
        let right = b.2.abs();
        match left.partial_cmp(&right) {
            Some(std::cmp::Ordering::Equal) | None => a.0.cmp(&b.0),
            Some(ordering) => ordering.reverse(),
        }
    });

    entries
        .into_iter()
        .map(|(_, name, value)| (name, value))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rich_features() -> EvidenceFeatures {
        EvidenceFeatures {
            exact_sku: 1.0,
            exact_entity: 0.5,
            bm25f: 2.0,
            query_coverage: 0.25,
            phrase_proximity: 0.75,
            type_match: 0.4,
            attribute_match: 0.6,
            relation_evidence: 0.3,
            correction_cost: -0.2,
            behavioral: 0.1,
            availability: 0.05,
        }
    }

    #[test]
    fn hard_ineligibility_forces_zero() {
        let features = rich_features();
        let weights = RankingWeights::default();
        assert_ne!(evidence_score(&features, &weights, 1.0, 1.0), 0.0);
        assert_eq!(evidence_score(&features, &weights, 0.0, 1.0), 0.0);
        assert_eq!(evidence_score(&features, &weights, 0.0, 0.5), 0.0);
        assert_eq!(evidence_score(&features, &weights, -1.0, 1.0), 0.0);
        assert_eq!(evidence_score(&features, &weights, f32::NAN, 1.0), 0.0);
    }

    #[test]
    fn ineligibility_survives_raw_score_overflow() {
        let features = EvidenceFeatures {
            exact_sku: f32::MAX,
            ..Default::default()
        };
        let weights = RankingWeights {
            exact_sku: f32::MAX,
            ..Default::default()
        };
        // MAX * MAX = inf; без проверки I результат стал бы NaN.
        assert_eq!(evidence_score(&features, &weights, 0.0, 1.0), 0.0);
    }

    #[test]
    fn confidence_scales_score() {
        let features = rich_features();
        let weights = RankingWeights::default();
        let full = evidence_score(&features, &weights, 1.0, 1.0);
        let half = evidence_score(&features, &weights, 1.0, 0.5);
        assert!((half - full * 0.5).abs() < 1e-6);
        assert_eq!(evidence_score(&features, &weights, 1.0, 0.0), 0.0);
    }

    #[test]
    fn eligibility_scales_score() {
        let features = rich_features();
        let weights = RankingWeights::default();
        let full = evidence_score(&features, &weights, 1.0, 1.0);
        let third = evidence_score(&features, &weights, 1.0 / 3.0, 1.0);
        assert!((third - full / 3.0).abs() < 1e-6);
    }

    #[test]
    fn explanation_sums_to_raw_score() {
        let features = rich_features();
        let weights = RankingWeights::default();
        let contributed: f32 = explain(&features, &weights)
            .iter()
            .map(|(_, value)| *value)
            .sum();
        let score = evidence_score(&features, &weights, 1.0, 1.0);
        assert!(
            (contributed - score).abs() < 1e-6,
            "сумма вкладов {contributed} != оценке {score}"
        );
    }

    #[test]
    fn explanation_uses_contract_names_and_is_sorted_deterministically() {
        let features = rich_features();
        let weights = RankingWeights::default();
        let explanation = explain(&features, &weights);
        assert_eq!(explanation.len(), 11);

        let mut seen_indices = Vec::new();
        for (name, value) in &explanation {
            let index = EvidenceFeatures::NAMES
                .iter()
                .position(|expected| expected == name)
                .expect("имя признака отсутствует в контракте");
            seen_indices.push(index);
            assert_eq!(
                *value,
                weights.as_slice()[index] * features.as_slice()[index]
            );
        }
        seen_indices.sort_unstable();
        assert_eq!(seen_indices, (0..11).collect::<Vec<_>>());

        for window in explanation.windows(2) {
            assert!(window[0].1.abs() >= window[1].1.abs());
        }
        assert_eq!(explanation, explain(&features, &weights));
    }

    #[test]
    fn tie_break_is_contract_order() {
        let features = EvidenceFeatures::default();
        let weights = RankingWeights::default();
        let explanation = explain(&features, &weights);
        let names: Vec<&'static str> = explanation.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, EvidenceFeatures::NAMES.to_vec());
    }
}
