//! EAR Recommendation Engine: рекомендации из проверяемых связей.

pub mod engine;

pub use engine::{recommend, Recommendation, RecommendationKind};
