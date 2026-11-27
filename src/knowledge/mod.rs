//! EAR Knowledge Engine: сущности и типизированные связи из каталога.

pub mod entity;
pub mod extraction;
pub mod relation;

pub use entity::Entity;
pub use extraction::KnowledgeIndex;
pub use relation::{Relation, RelationIndex};
