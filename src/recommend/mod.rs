//! EAR Recommendation Engine: рекомендации из проверяемых связей.

pub mod engine;
pub mod source;

pub use engine::{recommend, Recommendation, RecommendationKind};
