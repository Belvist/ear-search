//! Выбор плана исполнения на основе статистики индекса и допустимых ID.

use crate::compiler::ast::{ExecutionPlan, Method};
use crate::index::Index;
use std::collections::HashSet;

/// Обратная совместимость с блоками 1–2.
pub type SearchMethod = Method;

pub fn choose_plan(index: &Index, terms: &[String], k: usize) -> ExecutionPlan {
    choose_plan_for(index, terms, k, None, 0.0)
}

/// План считается отдельно для каждой исполняемой интерпретации.
pub fn choose_plan_for(
    index: &Index,
    terms: &[String],
    k: usize,
    allowed: Option<&HashSet<u32>>,
    interpretation_cost: f32,
) -> ExecutionPlan {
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
    if let Some(set) = allowed {
        if !set.is_empty() && index.doc_count() > 0 {
            work = work * set.len() as u64 / index.doc_count() as u64;
        }
    }
    let method = if k == 0 || terms.is_empty() {
        Method::Inverted
    } else if seen.len() >= 2 && work > 1024 && k <= 64 {
        Method::Wand
    } else if k < 64 {
        Method::TopK
    } else {
        Method::Inverted
    };
    ExecutionPlan {
        method,
        estimated_work: work,
        cost: interpretation_cost,
    }
}
