//! Рекурсивное исполнение AST и физического плана (Execution Engine V2).
//!
//! Кандидаты — отсортированные `Vec<u32>`; отрицания represented как lazy
//! Exclude, чтобы не материализовать AllDocs.

use crate::compiler::ast::{QueryExpr, Value};
use crate::document::tokenize;
use crate::execution::plan::{CandidateSet, PhysicalPlan, Predicate};
use crate::index::attribute::AttributeIndex;
use crate::index::relation_doc::RelationDocIndex;
use crate::index::Index;
use crate::knowledge::entity::fold_name;
use crate::knowledge::KnowledgeIndex;

pub struct ExecutionContext<'a> {
    pub index: &'a Index,
    pub attributes: &'a AttributeIndex,
    pub relations: &'a RelationDocIndex,
    pub knowledge: &'a KnowledgeIndex,
}

impl<'a> ExecutionContext<'a> {
    fn all(&self) -> Vec<u32> {
        (0..self.index.doc_count() as u32).collect()
    }

    fn posting(&self, term: &str) -> Vec<u32> {
        self.index
            .posting_doc_ids(&fold_name(term))
            .unwrap_or_default()
    }

    fn entity_terms(&self, entity_id: u64) -> Vec<String> {
        let mut terms = Vec::new();
        if let Some(entity) = self.knowledge.entity_by_id(entity_id) {
            terms.extend(tokenize(&entity.canonical_name));
            for alias in &entity.aliases {
                terms.extend(tokenize(alias));
            }
        }
        terms
    }

    fn relation_targets(&self, source: u64) -> Vec<String> {
        let mut targets = Vec::new();
        if let Some(entity) = self.knowledge.entity_by_id(source) {
            targets.push(entity.canonical_name.clone());
            targets.extend(entity.aliases.iter().cloned());
        }
        targets
    }
}

fn intersect(mut left: Vec<u32>, right: &[u32]) -> Vec<u32> {
    left.retain(|doc| right.binary_search(doc).is_ok());
    left
}

fn union(left: Vec<u32>, right: Vec<u32>) -> Vec<u32> {
    let mut result = Vec::with_capacity(left.len() + right.len());
    let (mut i, mut j) = (0usize, 0usize);
    while i < left.len() && j < right.len() {
        match left[i].cmp(&right[j]) {
            std::cmp::Ordering::Less => {
                result.push(left[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                result.push(right[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                result.push(left[i]);
                i += 1;
                j += 1;
            }
        }
    }
    result.extend_from_slice(&left[i..]);
    result.extend_from_slice(&right[j..]);
    result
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
        QueryExpr::Not(inner) => PhysicalPlan::Exclude(Box::new(ast_to_plan(inner))),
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
            crate::compiler::ast::Constraint::ExcludeBrand(brand) => {
                PhysicalPlan::Exclude(Box::new(PhysicalPlan::AttributeScan(
                    "brand".to_string(),
                    Predicate::Equals(Value::Text(brand.clone())),
                )))
            }
        },
        QueryExpr::Relation(query) => PhysicalPlan::RelationLookup(query.source, query.relation),
    }
}

fn evaluate_part(plan: &PhysicalPlan, ctx: &ExecutionContext<'_>) -> CandidateSet {
    let result = match plan {
        PhysicalPlan::AllDocs => ctx.all(),
        PhysicalPlan::PostingScan(term) => ctx.posting(term),
        PhysicalPlan::EntityScan(id) => {
            let mut docs = Vec::new();
            for term in ctx.entity_terms(*id) {
                docs = union(docs, ctx.posting(&term));
            }
            docs
        }
        PhysicalPlan::AttributeScan(key, predicate) => {
            let mut docs = match predicate {
                Predicate::Equals(value) => ctx.attributes.equals(key, value),
                Predicate::InRange(range) => ctx.attributes.in_range(key, range),
                Predicate::Present => ctx.attributes.present(key),
            };
            docs.sort_unstable();
            docs.dedup();
            docs
        }
        PhysicalPlan::RelationLookup(source, relation) => {
            let targets = ctx.relation_targets(*source);
            let mut docs = if targets.is_empty() {
                ctx.relations.all_with_relation(*relation)
            } else {
                ctx.relations.lookup(*relation, &targets)
            };
            docs.sort_unstable();
            docs.dedup();
            docs
        }
        PhysicalPlan::Exclude(inner) => {
            let inner = evaluate_part(inner, ctx);
            return CandidateSet {
                docs: inner.docs,
                excluded: !inner.excluded,
            };
        }
        PhysicalPlan::Intersection(parts) => {
            let mut excluded = Vec::new();
            let mut sets = Vec::new();
            for part in parts {
                let candidate = evaluate_part(part, ctx);
                if candidate.excluded {
                    excluded = union(excluded, candidate.docs);
                } else {
                    sets.push(candidate.docs);
                }
            }
            if sets.is_empty() {
                return CandidateSet {
                    docs: excluded,
                    excluded: true,
                };
            }
            sets.sort_by_key(Vec::len);
            let mut docs = sets[0].clone();
            for right in sets.iter().skip(1) {
                docs = intersect(docs, right);
                if docs.is_empty() {
                    break;
                }
            }
            docs.retain(|doc| excluded.binary_search(doc).is_err());
            docs
        }
        PhysicalPlan::Union(parts) => {
            let mut allowed_docs = Vec::new();
            let mut excluded_docs: Option<Vec<u32>> = None;
            for part in parts {
                let candidate = evaluate_part(part, ctx);
                if candidate.excluded {
                    // ¬E1 ∪ ¬E2 = ¬(E1 ∩ E2): несколько дополнений
                    // пересекаются, а не объединяются.
                    excluded_docs = Some(match excluded_docs {
                        Some(previous) => intersect(previous, &candidate.docs),
                        None => candidate.docs,
                    });
                } else {
                    allowed_docs = union(allowed_docs, candidate.docs);
                }
            }
            if let Some(excluded_docs) = excluded_docs {
                // U ∪ (All \ E) = All \ (E \ U) — без материализации AllDocs.
                let complement: Vec<u32> = excluded_docs
                    .into_iter()
                    .filter(|doc| allowed_docs.binary_search(doc).is_err())
                    .collect();
                return CandidateSet {
                    docs: complement,
                    excluded: true,
                };
            }
            allowed_docs
        }
        PhysicalPlan::Difference(left, right) => {
            let left = evaluate_part(left, ctx);
            let right = evaluate_part(right, ctx);
            return match (left.excluded, right.excluded) {
                (false, false) => CandidateSet {
                    docs: left
                        .docs
                        .into_iter()
                        .filter(|doc| right.docs.binary_search(doc).is_err())
                        .collect(),
                    excluded: false,
                },
                // (All \ L) \ R = All \ (L ∪ R)
                (true, false) => CandidateSet {
                    docs: union(left.docs, right.docs),
                    excluded: true,
                },
                // L \ (All \ R) = L ∩ R
                (false, true) => CandidateSet {
                    docs: left
                        .docs
                        .into_iter()
                        .filter(|doc| right.docs.binary_search(doc).is_ok())
                        .collect(),
                    excluded: false,
                },
                // (All \ L) \ (All \ R) = R \ L
                (true, true) => CandidateSet {
                    docs: right
                        .docs
                        .into_iter()
                        .filter(|doc| left.docs.binary_search(doc).is_err())
                        .collect(),
                    excluded: false,
                },
            };
        }
    };
    CandidateSet {
        docs: result,
        excluded: false,
    }
}

pub fn evaluate_plan(plan: &PhysicalPlan, ctx: &ExecutionContext<'_>) -> CandidateSet {
    evaluate_part(plan, ctx)
}

/// Эталон по физическому плану; независимый перебор — `execution::reference`.
pub fn evaluate_ast(expr: &QueryExpr, ctx: &ExecutionContext<'_>) -> CandidateSet {
    evaluate_plan(&ast_to_plan(expr), ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclude_does_not_materialize_all_docs() {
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
        let plan = PhysicalPlan::Exclude(Box::new(PhysicalPlan::PostingScan("x".to_string())));
        let candidate = evaluate_plan(&plan, &ctx);
        assert!(candidate.excluded);
        assert!(candidate.docs.is_empty());
    }
}
