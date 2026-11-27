//! Собственный pairwise learning-to-rank без внешних зависимостей.
//!
//! Каждая пара задаёт предпочтение `positive ≻ negative` для одного
//! запроса. Оптимизируется логистический pairwise-лосс
//! `ln(1 + exp(-(S(q,d+) - S(q,d-))))`, где `S` — линейная оценка
//! `sum_i w_i * f_i`. Множители пригодности `I` и уверенности `C`
//! применяются позже, в `explain::evidence_score`, и здесь не учитываются.
//!
//! Обновление детерминировано: пары обходятся в порядке среза, признаки —
//! в порядке контракта `EvidenceFeatures::as_slice`. Градиент усредняется
//! по числу пар, поэтому скорость обучения не зависит от размера выборки.

use super::evidence::{EvidenceFeatures, RankingWeights};

/// Обучающая пара предпочтений для запроса `query_id`.
/// `query_id` — метаданные для группировки; в градиенте не участвует,
/// поскольку пара уже задаёт явное отношение порядка.
#[derive(Clone, Debug, PartialEq)]
pub struct TrainingPair {
    pub query_id: u64,
    pub positive: EvidenceFeatures,
    pub negative: EvidenceFeatures,
}

/// Ограничение веса: предохраняет от расходящегося обновления при
/// большом `learning_rate` или больших значениях признаков.
const WEIGHT_CLAMP: f32 = 10.0;

/// Документированный пропуск уже разделённых пар: при зазоре
/// `S+ - S- >= GAP_SKIP` величина `sigmoid(-зазор) < 2.1e-9`, то есть
/// вклад пары в градиент пренебрежимо мал. Пропуск ускоряет обучение
/// и не меняет направление градиента.
const GAP_SKIP: f32 = 20.0;

#[derive(Clone, Debug, PartialEq)]
pub struct PairwiseRanker {
    pub weights: RankingWeights,
}

impl Default for PairwiseRanker {
    fn default() -> Self {
        Self::new()
    }
}

/// Устойчивая сигмоида: `exp` всегда вызывается от неположительного
/// аргумента, поэтому переполнения нет.
fn sigmoid(x: f32) -> f32 {
    if x >= 0.0 {
        let e = (-x).exp();
        1.0 / (1.0 + e)
    } else {
        let e = x.exp();
        e / (1.0 + e)
    }
}

/// Устойчивый `ln(1 + exp(-z))`. При `z < 0` используется тождество
/// `ln(1+exp(-z)) = -z + ln(1+exp(z))`, так что показатель снова ≤ 0.
fn log_one_plus_exp_neg(z: f32) -> f32 {
    if z >= 0.0 {
        let e = (-z).exp();
        (1.0 + e).ln()
    } else {
        -z + (1.0 + z.exp()).ln()
    }
}

fn clamp_update(old: f32, next: f32) -> f32 {
    if !next.is_finite() {
        return old;
    }
    next.clamp(-WEIGHT_CLAMP, WEIGHT_CLAMP)
}

fn weights_from_slice(w: [f32; 11]) -> RankingWeights {
    RankingWeights {
        exact_sku: w[0],
        exact_entity: w[1],
        bm25f: w[2],
        query_coverage: w[3],
        phrase_proximity: w[4],
        type_match: w[5],
        attribute_match: w[6],
        relation_evidence: w[7],
        correction_cost: w[8],
        behavioral: w[9],
        availability: w[10],
    }
}

impl PairwiseRanker {
    /// Стартовая точка — baseline-веса из контракта (не обученные).
    pub fn new() -> Self {
        Self {
            weights: RankingWeights::default(),
        }
    }

    /// Линейная оценка `S(q,d) = sum_i w_i * f_i` без `I` и `C`.
    pub fn predict(&self, features: &EvidenceFeatures) -> f32 {
        let f = features.as_slice();
        let w = self.weights.as_slice();
        let mut score = 0.0f32;
        for i in 0..11 {
            score += w[i] * f[i];
        }
        score
    }

    /// Средний по парам pairwise-лосс `ln(1+exp(-(S+ - S-)))`.
    /// Для пустой выборки возвращает `0.0`.
    pub fn loss(&self, pairs: &[TrainingPair]) -> f32 {
        if pairs.is_empty() {
            return 0.0;
        }
        let mut total = 0.0f32;
        for pair in pairs {
            let gap = self.predict(&pair.positive) - self.predict(&pair.negative);
            total += log_one_plus_exp_neg(gap);
        }
        total / pairs.len() as f32
    }

    /// Градиентный спуск по всем парам сразу (batch, детерминированный).
    ///
    /// Для зазора `z = S+ - S-` производная лосса по весу `w_i` равна
    /// `-(sigmoid(-z)) * (f+_i - f-_i)`, поэтому шаг имеет вид
    /// `w_i += lr/N * sigmoid(-z) * (f+_i - f-_i)`. Все веса обновляются
    /// из одной и той же точки эпохи и затем ограничиваются диапазоном
    /// `[-WEIGHT_CLAMP, WEIGHT_CLAMP]`.
    pub fn train(&mut self, pairs: &[TrainingPair], learning_rate: f32, epochs: usize) {
        if pairs.is_empty() || epochs == 0 || !learning_rate.is_finite() || learning_rate <= 0.0 {
            return;
        }

        let mut w = self.weights.as_slice();
        let inv_n = 1.0 / pairs.len() as f32;

        for _ in 0..epochs {
            let mut grad = [0.0f32; 11];
            for pair in pairs {
                let positive = pair.positive.as_slice();
                let negative = pair.negative.as_slice();
                let mut diff = [0.0f32; 11];
                let mut gap = 0.0f32;
                for i in 0..11 {
                    let d = positive[i] - negative[i];
                    diff[i] = d;
                    gap += w[i] * d;
                }
                if !gap.is_finite() || gap >= GAP_SKIP {
                    continue;
                }
                let scale = sigmoid(-gap);
                for i in 0..11 {
                    grad[i] += scale * diff[i];
                }
            }
            for i in 0..11 {
                let next = w[i] + learning_rate * inv_n * grad[i];
                w[i] = clamp_update(w[i], next);
            }
        }

        self.weights = weights_from_slice(w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(id: u64, positive: EvidenceFeatures, negative: EvidenceFeatures) -> TrainingPair {
        TrainingPair {
            query_id: id,
            positive,
            negative,
        }
    }

    /// Разделимая синтетика: положительные документы отличаются
    /// только бо́льшим `exact_sku`, остальные признаки нулевые.
    fn separable_pairs() -> Vec<TrainingPair> {
        (0..8)
            .map(|i| {
                let positive = EvidenceFeatures {
                    exact_sku: 0.5 + 0.05 * i as f32,
                    ..Default::default()
                };
                let negative = EvidenceFeatures {
                    exact_sku: 0.1 + 0.02 * i as f32,
                    ..Default::default()
                };
                pair(i, positive, negative)
            })
            .collect()
    }

    #[test]
    fn loss_decreases_over_epochs() {
        let pairs = separable_pairs();
        let mut ranker = PairwiseRanker::new();
        let initial = ranker.loss(&pairs);
        assert!(initial.is_finite() && initial > 0.0);

        let mut previous = initial;
        for _ in 0..60 {
            ranker.train(&pairs, 0.5, 1);
            let current = ranker.loss(&pairs);
            assert!(
                current <= previous + 1e-6,
                "лосс вырос: {previous} -> {current}"
            );
            previous = current;
        }
        assert!(
            previous < initial * 0.5,
            "лосс не уменьшился достаточно: {initial} -> {previous}"
        );
    }

    #[test]
    fn trained_ranker_scores_positive_above_negative() {
        let pairs = separable_pairs();
        let mut ranker = PairwiseRanker::new();
        ranker.train(&pairs, 0.5, 60);
        for p in &pairs {
            assert!(
                ranker.predict(&p.positive) > ranker.predict(&p.negative),
                "пара {} не разделена после обучения",
                p.query_id
            );
        }
    }

    #[test]
    fn learning_can_flip_baseline_weight_sign() {
        // Единственный отличительный признак имеет отрицательный
        // baseline-вес; обучение должно это исправить.
        let positive = EvidenceFeatures {
            correction_cost: 1.0,
            ..Default::default()
        };
        let negative = EvidenceFeatures::default();
        let pairs = vec![pair(7, positive, negative)];

        let mut ranker = PairwiseRanker::new();
        let before = ranker.loss(&pairs);
        ranker.train(&pairs, 0.5, 50);
        let after = ranker.loss(&pairs);
        assert!(ranker.weights.correction_cost > 0.0);
        assert!(after < before);
        assert!(ranker.predict(&pairs[0].positive) > ranker.predict(&pairs[0].negative));
    }

    #[test]
    fn linear_baseline_is_cheaper_than_pairwise() {
        // Только структурная стоимость на синтетике: линейный скоринг
        // делает 11 умножений без трансцендентных функций, pairwise-лосс —
        // два scor'а плюс exp/ln на пару. Никаких заявок о качестве.
        let pairs = separable_pairs();
        let ranker = PairwiseRanker::new();
        let features = &pairs[0].positive;
        let mut sink = 0.0f32;

        let linear_start = std::time::Instant::now();
        for _ in 0..100_000 {
            sink += ranker.predict(features);
        }
        let linear = linear_start.elapsed();

        let pairwise_start = std::time::Instant::now();
        for _ in 0..100_000 {
            sink += ranker.loss(&pairs);
        }
        let pairwise = pairwise_start.elapsed();

        assert!(sink.is_finite());
        assert!(
            pairwise > linear,
            "pairwise ({:?}) должен быть дороже линейного скоринга ({:?})",
            pairwise,
            linear
        );
    }

    #[test]
    fn zero_features_do_not_produce_nan() {
        let mut ranker = PairwiseRanker::new();
        let zero = EvidenceFeatures::default();
        assert_eq!(ranker.predict(&zero), 0.0);

        let pairs = vec![pair(0, zero, zero)];
        ranker.train(&pairs, 0.5, 30);
        assert!(ranker.loss(&pairs).is_finite());
        assert!(ranker.weights.as_slice().iter().all(|w| w.is_finite()));
        assert_eq!(ranker.predict(&zero), 0.0);

        // Экстремальные зазоры не должны дать NaN/inf.
        assert!(log_one_plus_exp_neg(1e30).is_finite());
        assert!(log_one_plus_exp_neg(-1e30).is_finite());
    }

    #[test]
    fn train_ignores_invalid_hyperparameters() {
        let pairs = separable_pairs();
        let mut ranker = PairwiseRanker::new();
        let before = ranker.weights;
        ranker.train(&pairs, f32::NAN, 10);
        ranker.train(&pairs, 0.0, 10);
        ranker.train(&pairs, -1.0, 10);
        ranker.train(&[], 0.5, 10);
        assert_eq!(ranker.weights, before);
    }
}
