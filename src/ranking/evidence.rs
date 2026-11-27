//! Признаки Evidence Ranking V1. Веса — baseline, не обученные значения.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EvidenceFeatures {
    pub exact_sku: f32,
    pub exact_entity: f32,
    pub bm25f: f32,
    pub query_coverage: f32,
    pub phrase_proximity: f32,
    pub type_match: f32,
    pub attribute_match: f32,
    pub relation_evidence: f32,
    pub correction_cost: f32,
    pub behavioral: f32,
    pub availability: f32,
}

impl EvidenceFeatures {
    pub fn as_slice(&self) -> [f32; 11] {
        [
            self.exact_sku,
            self.exact_entity,
            self.bm25f,
            self.query_coverage,
            self.phrase_proximity,
            self.type_match,
            self.attribute_match,
            self.relation_evidence,
            self.correction_cost,
            self.behavioral,
            self.availability,
        ]
    }

    pub const NAMES: [&'static str; 11] = [
        "exact_sku",
        "exact_entity",
        "bm25f",
        "query_coverage",
        "phrase_proximity",
        "type_match",
        "attribute_match",
        "relation_evidence",
        "correction_cost",
        "behavioral",
        "availability",
    ];
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RankingWeights {
    pub exact_sku: f32,
    pub exact_entity: f32,
    pub bm25f: f32,
    pub query_coverage: f32,
    pub phrase_proximity: f32,
    pub type_match: f32,
    pub attribute_match: f32,
    pub relation_evidence: f32,
    pub correction_cost: f32,
    pub behavioral: f32,
    pub availability: f32,
}

impl Default for RankingWeights {
    fn default() -> Self {
        Self {
            exact_sku: 0.18,
            exact_entity: 0.15,
            bm25f: 0.20,
            query_coverage: 0.10,
            phrase_proximity: 0.05,
            type_match: 0.10,
            attribute_match: 0.08,
            relation_evidence: 0.06,
            correction_cost: -0.05,
            behavioral: 0.02,
            availability: 0.01,
        }
    }
}

impl RankingWeights {
    pub fn as_slice(&self) -> [f32; 11] {
        [
            self.exact_sku,
            self.exact_entity,
            self.bm25f,
            self.query_coverage,
            self.phrase_proximity,
            self.type_match,
            self.attribute_match,
            self.relation_evidence,
            self.correction_cost,
            self.behavioral,
            self.availability,
        ]
    }
}
