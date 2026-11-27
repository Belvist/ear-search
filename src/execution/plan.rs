//! Физический план запроса и множество кандидатов блока 4.

use crate::compiler::ast::{AttributeId, EntityId, Range, RelationType, Value};

#[derive(Clone, Debug, PartialEq)]
pub enum Predicate {
    Equals(Value),
    InRange(Range),
    Present,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PhysicalPlan {
    AllDocs,
    PostingScan(String),
    EntityScan(EntityId),
    AttributeScan(AttributeId, Predicate),
    RelationLookup(EntityId, RelationType),
    Intersection(Vec<PhysicalPlan>),
    Union(Vec<PhysicalPlan>),
    Difference(Box<PhysicalPlan>, Box<PhysicalPlan>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CandidateSet {
    pub docs: std::collections::HashSet<u32>,
}

impl CandidateSet {
    pub fn from_docs(docs: impl IntoIterator<Item = u32>) -> Self {
        Self {
            docs: docs.into_iter().collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }
}
