//! Проверка типов интерпретаций.
//!
//! Отбрасывает невалидные интерпретации (в частности, связи с несуществующим
//! источником), нормализует диапазоны, устраняет дубликаты и задаёт единственный
//! детерминированный порядок: `(cost, -confidence, expr debug)`.

use crate::compiler::ast::{Constraint, QueryExpr, QueryInterpretation, RelationType};
use crate::compiler::resolver::KnowledgeView;

fn normalize_constraint(constraint: &mut Constraint) {
    if let Constraint::AttributeRange(_, range) = constraint {
        if range.min > range.max {
            std::mem::swap(&mut range.min, &mut range.max);
        }
    }
}

fn normalize_expr(expr: &mut QueryExpr) {
    match expr {
        QueryExpr::And(nodes) | QueryExpr::Or(nodes) => {
            for node in nodes.iter_mut() {
                normalize_expr(node);
            }
        }
        QueryExpr::Not(node) => normalize_expr(node),
        QueryExpr::Filter(constraint) => normalize_constraint(constraint),
        _ => {}
    }
}

fn validate<K: KnowledgeView>(expr: &QueryExpr, knowledge: &K, constraints: &[Constraint]) -> bool {
    match expr {
        QueryExpr::Term(text) => !text.is_empty(),
        QueryExpr::Phrase(terms) => !terms.is_empty() && terms.iter().all(|term| !term.is_empty()),
        QueryExpr::Entity(id) => knowledge.exists(*id),
        QueryExpr::And(nodes) | QueryExpr::Or(nodes) => {
            !nodes.is_empty()
                && nodes
                    .iter()
                    .all(|node| validate(node, knowledge, constraints))
        }
        QueryExpr::Not(node) => validate(node, knowledge, constraints),
        // Жёсткое ограничение обязано присутствовать в `constraints`:
        // исполнитель читает именно этот список, а не дерево выражения.
        QueryExpr::Filter(constraint) => constraints.iter().any(|item| item == constraint),
        QueryExpr::Relation(relation) => {
            knowledge.exists(relation.source)
                && matches!(
                    relation.relation,
                    RelationType::Alternative
                        | RelationType::Compatible
                        | RelationType::Component
                        | RelationType::Hosts
                )
        }
    }
}

fn key(interpretation: &QueryInterpretation) -> String {
    format!("{:?}|{:?}", interpretation.expr, interpretation.constraints)
}

/// Сортирует интерпретации по контракту блока 3.
pub(crate) fn sort_interpretations(interpretations: &mut [QueryInterpretation]) {
    interpretations.sort_by(|left, right| {
        left.cost
            .total_cmp(&right.cost)
            .then_with(|| right.confidence.total_cmp(&left.confidence))
            .then_with(|| format!("{:?}", left.expr).cmp(&format!("{:?}", right.expr)))
            .then_with(|| {
                format!("{:?}", left.constraints).cmp(&format!("{:?}", right.constraints))
            })
    });
}

/// Фильтрует, нормализует и упорядочивает интерпретации.
pub(crate) fn typecheck<K: KnowledgeView>(
    raw: &str,
    knowledge: &K,
    interpretations: Vec<QueryInterpretation>,
) -> Vec<QueryInterpretation> {
    let mut valid: Vec<QueryInterpretation> = Vec::new();
    for mut interpretation in interpretations {
        normalize_expr(&mut interpretation.expr);
        for constraint in &mut interpretation.constraints {
            normalize_constraint(constraint);
        }
        if validate(&interpretation.expr, knowledge, &interpretation.constraints) {
            valid.push(interpretation);
        }
    }

    let mut unique: Vec<QueryInterpretation> = Vec::new();
    for interpretation in valid {
        let candidate_key = key(&interpretation);
        if let Some(existing) = unique.iter_mut().find(|other| key(other) == candidate_key) {
            if interpretation.cost < existing.cost
                || (interpretation.cost == existing.cost
                    && interpretation.confidence > existing.confidence)
            {
                *existing = interpretation;
            }
            continue;
        }
        unique.push(interpretation);
    }

    if unique.is_empty() {
        unique.push(QueryInterpretation {
            expr: QueryExpr::Term(raw.trim().to_string()),
            confidence: 1.0,
            cost: 0.5,
            constraints: Vec::new(),
        });
    }
    sort_interpretations(&mut unique);
    unique
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::ast::{Constraint, Range};
    use crate::compiler::resolver::KnowledgeView;

    #[derive(Default)]
    struct EmptyKnowledge;

    impl KnowledgeView for EmptyKnowledge {
        fn find(&self, _text: &str) -> Option<u64> {
            None
        }
        fn exists(&self, _id: u64) -> bool {
            false
        }
        fn is_brand(&self, _id: u64) -> bool {
            false
        }
        fn name(&self, _id: u64) -> String {
            String::new()
        }
    }

    fn interpretation(expr: QueryExpr, cost: f32, confidence: f32) -> QueryInterpretation {
        QueryInterpretation {
            expr,
            confidence,
            cost,
            constraints: Vec::new(),
        }
    }

    #[test]
    fn reversed_range_is_normalized() {
        let mut expr = QueryExpr::Filter(Constraint::AttributeRange(
            "price".to_string(),
            Range {
                min: 300.0,
                max: 100.0,
            },
        ));
        normalize_expr(&mut expr);
        assert_eq!(
            expr,
            QueryExpr::Filter(Constraint::AttributeRange(
                "price".to_string(),
                Range {
                    min: 100.0,
                    max: 300.0
                }
            ))
        );
    }

    #[test]
    fn relation_without_source_is_dropped() {
        let relation = QueryInterpretation {
            expr: QueryExpr::Relation(crate::compiler::ast::RelationQuery {
                source: 42,
                relation: RelationType::Alternative,
                target_hint: None,
            }),
            confidence: 1.0,
            cost: 0.0,
            constraints: Vec::new(),
        };
        let result = typecheck("аналог vmware", &EmptyKnowledge, vec![relation]);
        assert_eq!(result.len(), 1);
        assert!(matches!(result[0].expr, QueryExpr::Term(_)));
    }

    #[test]
    fn sort_order_is_cost_then_confidence_then_debug() {
        let mut values = vec![
            interpretation(QueryExpr::Term("b".to_string()), 0.0, 0.9),
            interpretation(QueryExpr::Term("a".to_string()), 0.0, 0.9),
            interpretation(QueryExpr::Term("c".to_string()), 0.1, 1.0),
        ];
        sort_interpretations(&mut values);
        assert_eq!(
            values
                .iter()
                .map(|value| format!("{:?}", value.expr))
                .collect::<Vec<_>>(),
            vec!["Term(\"a\")", "Term(\"b\")", "Term(\"c\")"]
        );
    }

    #[test]
    fn hard_filter_without_constraint_is_dropped() {
        let broken = interpretation(
            QueryExpr::Filter(Constraint::AttributeRange(
                "price".to_string(),
                Range {
                    min: 0.0,
                    max: 300.0,
                },
            )),
            0.0,
            1.0,
        );
        let result = typecheck("до 300", &EmptyKnowledge, vec![broken]);
        assert!(result
            .iter()
            .all(|item| { !matches!(item.expr, QueryExpr::Filter(_)) }));
    }
}
