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
    /// Ленивое исключение:contains ID, которые нужно исключить, а не всё множество.
    Exclude(Box<PhysicalPlan>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CandidateSet {
    /// Отсортированный уникальный список ID: дешевле HashSet и совместим
    /// с бинарным поиском в потоковом исполнителе.
    pub docs: Vec<u32>,
    /// `true` означает, что `docs` — исключаемые ID, а не допустимые.
    pub excluded: bool,
}

impl CandidateSet {
    pub fn from_docs(docs: impl IntoIterator<Item = u32>) -> Self {
        let mut docs: Vec<u32> = docs.into_iter().collect();
        docs.sort_unstable();
        docs.dedup();
        Self {
            docs,
            excluded: false,
        }
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }
}
