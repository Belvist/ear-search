//! Метрики качества поиска и агрегат неудовлетворённого спроса.
//!
//! Знаменатель каждой доли — число событий (`searches`). Если событий нет,
//! метод возвращает `0.0`: «нет данных», а не «идеальный показатель».
//! Перцентиль считается по nearest-rank: `ceil(0.95 * n)`-е значение
//! в отсортированном по возрастанию порядке.

use std::collections::HashMap;

use super::events::SearchEvent;

/// Срез показателей по всем записанным событиям поиска.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    /// Число событий; знаменатель всех остальных долей.
    pub searches: usize,
    /// Доля событий с `result_count == 0`.
    pub zero_results_rate: f64,
    /// Доля событий с кликом по результату.
    pub search_ctr: f64,
    /// Доля событий, помеченных как повторный запрос.
    pub reformulation_rate: f64,
    /// Доля событий с покупкой.
    pub search_conversion: f64,
    /// Доля событий с просмотром карточки товара.
    pub product_view_rate: f64,
    /// Доля событий с добавлением в корзину.
    pub cart_rate: f64,
    /// Средняя задержка события в миллисекундах.
    pub avg_latency_ms: f64,
    /// 95-й перцентиль задержки по nearest-rank; `0.0` без событий.
    pub p95_latency_ms: f64,
}

impl Metrics {
    /// Все показатели нулевые: используется, когда событий нет.
    pub fn zero() -> Self {
        Self {
            searches: 0,
            zero_results_rate: 0.0,
            search_ctr: 0.0,
            reformulation_rate: 0.0,
            search_conversion: 0.0,
            product_view_rate: 0.0,
            cart_rate: 0.0,
            avg_latency_ms: 0.0,
            p95_latency_ms: 0.0,
        }
    }

    /// Считает метрики из событий. Пустой срез даёт [`Metrics::zero`].
    pub fn from_events(events: &[SearchEvent]) -> Self {
        let searches = events.len();
        if searches == 0 {
            return Self::zero();
        }

        let mut zero_results = 0usize;
        let mut clicked = 0usize;
        let mut repeated = 0usize;
        let mut purchased = 0usize;
        let mut product_views = 0usize;
        let mut carts = 0usize;
        let mut total_latency = 0u64;
        let mut latencies = Vec::with_capacity(searches);

        for event in events {
            if event.result_count == 0 {
                zero_results += 1;
            }
            if event.clicked.is_some() {
                clicked += 1;
            }
            if event.repeated {
                repeated += 1;
            }
            if event.purchase {
                purchased += 1;
            }
            if event.product_view {
                product_views += 1;
            }
            if event.cart {
                carts += 1;
            }
            total_latency += event.latency_ms as u64;
            latencies.push(event.latency_ms);
        }

        latencies.sort_unstable();
        // Индекс nearest-rank на один меньше ранга.
        let rank = rank_for_nearest_rank_p95(searches);

        Self {
            searches,
            zero_results_rate: ratio(zero_results, searches),
            search_ctr: ratio(clicked, searches),
            reformulation_rate: ratio(repeated, searches),
            search_conversion: ratio(purchased, searches),
            product_view_rate: ratio(product_views, searches),
            cart_rate: ratio(carts, searches),
            avg_latency_ms: total_latency as f64 / searches as f64,
            p95_latency_ms: latencies[rank - 1] as f64,
        }
    }
}

/// Число запросов без результатов, сгруппированных по исходной строке запроса.
///
/// Строки не нормализуются и не регистронезависимы: в отчёт попадает ровно то,
/// что прислал вызывающий код.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryLogAggregate {
    zero_result_counts: HashMap<String, usize>,
}

impl QueryLogAggregate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Учитывает событие, если оно закончилось нулём результатов.
    pub fn record(&mut self, event: &SearchEvent) {
        if event.result_count == 0 {
            *self
                .zero_result_counts
                .entry(event.query.clone())
                .or_insert(0) += 1;
        }
    }

    pub fn from_events(events: &[SearchEvent]) -> Self {
        let mut aggregate = Self::new();
        for event in events {
            aggregate.record(event);
        }
        aggregate
    }

    /// Возвращает до `n` запросов с наибольшим числом пустых выдач.
    /// Равные счётчики разрешаются по алфавиту — результат детерминирован.
    pub fn top_unmet(&self, n: usize) -> Vec<(String, usize)> {
        let mut rows: Vec<(String, usize)> = self
            .zero_result_counts
            .iter()
            .map(|(query, &count)| (query.clone(), count))
            .collect();
        rows.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        rows.truncate(n);
        rows
    }

    /// Суммарное число событий без результатов.
    pub fn total_unmet(&self) -> usize {
        self.zero_result_counts.values().sum()
    }
}

impl From<&[SearchEvent]> for QueryLogAggregate {
    fn from(events: &[SearchEvent]) -> Self {
        Self::from_events(events)
    }
}

/// `ceil(0.95 * n)`, вычисленный без дробных операций и переполнения.
fn rank_for_nearest_rank_p95(n: usize) -> usize {
    n - n / 20
}

fn ratio(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64
    }
}

#[cfg(test)]
mod tests {
    use super::rank_for_nearest_rank_p95;

    #[test]
    fn nearest_rank_uses_ceil() {
        assert_eq!(rank_for_nearest_rank_p95(1), 1);
        assert_eq!(rank_for_nearest_rank_p95(20), 19);
        assert_eq!(rank_for_nearest_rank_p95(21), 20);
        assert_eq!(rank_for_nearest_rank_p95(100), 95);
    }
}
