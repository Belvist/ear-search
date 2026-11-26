//! Выбор плана исполнения на основе статистики индекса.

use crate::index::Index;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchMethod {
    /// Полный обход постнг-списков с сортировкой.
    Inverted,
    /// Ограниченная куча без полной сортировки.
    TopK,
    /// Block-Max WAND с отсечением по верхним оценкам.
    Wand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionPlan {
    pub method: SearchMethod,
    pub estimated_work: u64,
}

/// Выбирает метод по размеру постнг-списков, числу терминов и Top-K.
pub fn choose_plan(index: &Index, terms: &[String], k: usize) -> ExecutionPlan {
    let mut work = 0u64;
    let mut seen: Vec<&str> = Vec::new();
    for term in terms {
        let key = term.as_str();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        work += index.term_df(term) as u64;
    }
    if k == 0 || terms.is_empty() {
        return ExecutionPlan {
            method: SearchMethod::Inverted,
            estimated_work: 0,
        };
    }
    // Порог откалиброван синтетическим замером: на малых posting-листах
    // WAND проигрывает Top-K из-за накладных расходов на курсоры.
    if seen.len() >= 2 && work > 1024 && k <= 64 {
        return ExecutionPlan {
            method: SearchMethod::Wand,
            estimated_work: work,
        };
    }
    if k < 64 {
        return ExecutionPlan {
            method: SearchMethod::TopK,
            estimated_work: work,
        };
    }
    ExecutionPlan {
        method: SearchMethod::Inverted,
        estimated_work: work,
    }
}
