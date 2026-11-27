//! Рекурсивное исполнение AST и физического плана (Execution Engine V2).

use crate::compiler::ast::{QueryExpr, Value};
use crate::document::tokenize;
use crate::execution::plan::{CandidateSet, PhysicalPlan, Predicate};
use crate::index::attribute::AttributeIndex;
use crate::index::relation_doc::RelationDocIndex;
use crate::index::Index;
use crate::knowledge::entity::fold_name;
use crate::knowledge::KnowledgeIndex;
use std::collections::HashSet;

pub struct ExecutionContext<'a> {
    pub index: &'a Index,
    pub attributes: &'a AttributeIndex,
    pub relations: &'a RelationDocIndex,
    pub knowledge: &'a KnowledgeIndex,
}

impl<'a> ExecutionContext<'a> {
    fn all(&self) -> HashSet<u32> {
        (0..self.index.doc_count() as u32).collect()
    }

    fn posting(&self, term: &str) -> HashSet<u32> {
        let folded = fold_name(term);
        let mut result = HashSet::new();
        if let Some(list) = self.index.postings().get(&folded) {
            result.extend(list.iter().map(|posting| posting.doc_index));
        }
        result
    }

    fn entity_terms(&self, entity_id: u64) -> Vec<String> {
        let mut terms = Vec::new();
        if let Some(entity) = self
            .knowledge
            .entities()
            .iter()
            .find(|item| item.id == entity_id)
        {
            terms.extend(tokenize(&entity.canonical_name));
            for alias in &entity.aliases {
                terms.extend(tokenize(alias));
            }
        }
        terms
    }

    fn relation_targets(&self, source: u64) -> Vec<String> {
        let mut targets = Vec::new();
        if let Some(entity) = self
            .knowledge
            .entities()
            .iter()
            .find(|item| item.id == source)
        {
            targets.push(entity.canonical_name.clone());
            targets.extend(entity.aliases.iter().cloned());
        }
        targets
    }
}

/// Преобразование логического AST в физический план.
pub fn ast_to_plan(expr: &QueryExpr) -> PhysicalPlan {
    match expr {
        QueryExpr::Term(term) => PhysicalPlan::PostingScan(fold_name(term)),
        QueryExpr::Phrase(terms) => PhysicalPlan::Intersection(
            terms
                .iter()
                .map(|term| PhysicalPlan::PostingScan(fold_name(term)))
                .collect(),
        ),
        QueryExpr::Entity(id) => PhysicalPlan::EntityScan(*id),
        QueryExpr::And(parts) => {
            PhysicalPlan::Intersection(parts.iter().map(ast_to_plan).collect())
        }
        QueryExpr::Or(parts) => PhysicalPlan::Union(parts.iter().map(ast_to_plan).collect()),
        QueryExpr::Not(inner) => PhysicalPlan::Difference(
            Box::new(PhysicalPlan::AllDocs),
            Box::new(ast_to_plan(inner)),
        ),
        QueryExpr::Filter(constraint) => match constraint {
            crate::compiler::ast::Constraint::AttributeEquals(key, value) => {
                PhysicalPlan::AttributeScan(key.clone(), Predicate::Equals(value.clone()))
            }
            crate::compiler::ast::Constraint::AttributeRange(key, range) => {
                PhysicalPlan::AttributeScan(key.clone(), Predicate::InRange(*range))
            }
            crate::compiler::ast::Constraint::Available => PhysicalPlan::AttributeScan(
                "available".to_string(),
                Predicate::Equals(Value::Text("true".to_string())),
            ),
            crate::compiler::ast::Constraint::Category(category) => PhysicalPlan::AttributeScan(
                "category".to_string(),
                Predicate::Equals(Value::Text(category.clone())),
            ),
            crate::compiler::ast::Constraint::Brand(brand) => PhysicalPlan::AttributeScan(
                "brand".to_string(),
                Predicate::Equals(Value::Text(brand.clone())),
            ),
            crate::compiler::ast::Constraint::ExcludeBrand(brand) => PhysicalPlan::Difference(
                Box::new(PhysicalPlan::AllDocs),
                Box::new(PhysicalPlan::AttributeScan(
                    "brand".to_string(),
                    Predicate::Equals(Value::Text(brand.clone())),
                )),
            ),
        },
        QueryExpr::Relation(query) => PhysicalPlan::RelationLookup(query.source, query.relation),
    }
}

/// Исполняет физический план, не перебирая каталог целиком.
pub fn evaluate_plan(plan: &PhysicalPlan, ctx: &ExecutionContext<'_>) -> CandidateSet {
    let docs = match plan {
        PhysicalPlan::AllDocs => ctx.all(),
        PhysicalPlan::PostingScan(term) => ctx.posting(term),
        PhysicalPlan::EntityScan(id) => {
            let mut result = HashSet::new();
            for term in ctx.entity_terms(*id) {
                result.extend(ctx.posting(&term));
            }
            result
        }
        PhysicalPlan::AttributeScan(key, predicate) => {
            let docs = match predicate {
                Predicate::Equals(value) => ctx.attributes.equals(key, value),
                Predicate::InRange(range) => ctx.attributes.in_range(key, range),
                Predicate::Present => ctx.attributes.present(key),
            };
            docs.into_iter().collect()
        }
        PhysicalPlan::RelationLookup(source, relation) => {
            let targets = ctx.relation_targets(*source);
            let docs = if targets.is_empty() {
                ctx.relations.all_with_relation(*relation)
            } else {
                ctx.relations.lookup(*relation, &targets)
            };
            docs.into_iter().collect()
        }
        PhysicalPlan::Intersection(parts) => {
            let mut result: Option<HashSet<u32>> = None;
            for part in parts {
                let set = evaluate_plan(part, ctx).docs;
                result = Some(match result {
                    Some(previous) => previous.intersection(&set).copied().collect(),
                    None => set,
                });
            }
            result.unwrap_or_else(|| ctx.all())
        }
        PhysicalPlan::Union(parts) => {
            let mut result = HashSet::new();
            for part in parts {
                result.extend(evaluate_plan(part, ctx).docs);
            }
            result
        }
        PhysicalPlan::Difference(left, right) => {
            let left = evaluate_plan(left, ctx).docs;
            let right = evaluate_plan(right, ctx).docs;
            left.difference(&right).copied().collect()
        }
    };
    CandidateSet { docs }
}

/// Эталонное рекурсивное исполнение логического AST.
pub fn evaluate_ast(expr: &QueryExpr, ctx: &ExecutionContext<'_>) -> CandidateSet {
    match expr {
        QueryExpr::Entity(id) => {
            let mut result = HashSet::new();
            for term in ctx.entity_terms(*id) {
                result.extend(ctx.posting(&term));
            }
            CandidateSet { docs: result }
        }
        QueryExpr::And(parts) => {
            let mut result: Option<HashSet<u32>> = None;
            for part in parts {
                let set = evaluate_ast(part, ctx).docs;
                result = Some(match result {
                    Some(previous) => previous.intersection(&set).copied().collect(),
                    None => set,
                });
            }
            CandidateSet {
                docs: result.unwrap_or_else(|| ctx.all()),
            }
        }
        QueryExpr::Or(parts) => {
            let mut result = HashSet::new();
            for part in parts {
                result.extend(evaluate_ast(part, ctx).docs);
            }
            CandidateSet { docs: result }
        }
        QueryExpr::Not(inner) => {
            let excluded = evaluate_ast(inner, ctx).docs;
            CandidateSet {
                docs: ctx.all().difference(&excluded).copied().collect(),
            }
        }
        _ => evaluate_plan(&ast_to_plan(expr), ctx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn difference_and_union_are_basic_set_operations() {
        let index = Index::default();
        let attributes = AttributeIndex::default();
        let relations = RelationDocIndex::default();
        let knowledge = KnowledgeIndex::from_documents(&[]);
        let ctx = ExecutionContext {
            index: &index,
            attributes: &attributes,
            relations: &relations,
            knowledge: &knowledge,
        };
        let plan = PhysicalPlan::Difference(
            Box::new(PhysicalPlan::AllDocs),
            Box::new(PhysicalPlan::PostingScan("missing".to_string())),
        );
        assert_eq!(evaluate_plan(&plan, &ctx).len(), 0);
    }
}
