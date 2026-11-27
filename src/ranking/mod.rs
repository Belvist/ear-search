//! EAR Evidence Ranking и Pairwise Learning to Rank.

pub mod evidence;
pub mod evidence_v2;
pub mod explain;
pub mod learning;

pub use evidence::{EvidenceFeatures, RankingWeights};
pub use explain::{evidence_score, explain};
pub use learning::{PairwiseRanker, TrainingPair};
