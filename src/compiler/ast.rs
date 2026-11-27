//! Типизированные инструкции поиска — единственный контракт блока 3.

pub type TermId = String;
pub type EntityId = u64;
pub type CategoryId = String;
pub type BrandId = String;
pub type AttributeId = String;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Text(String),
    Number(f64, String),
    Bool(bool),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub min: f64,
    pub max: f64,
}

impl Range {
    pub fn contains(&self, value: f64) -> bool {
        value >= self.min && value <= self.max
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntityType {
    Category,
    Brand,
    Model,
    Product,
    Attribute,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TokenCandidate {
    pub text: String,
    pub transform: String,
    pub confidence: f32,
    /// Стоимость преобразования; меньше — правдоподобнее.
    pub cost: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RelationType {
    Alternative,
    Compatible,
    Component,
    Hosts,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RelationQuery {
    pub source: EntityId,
    pub relation: RelationType,
    pub target_hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Constraint {
    Category(CategoryId),
    Brand(BrandId),
    AttributeEquals(AttributeId, Value),
    AttributeRange(AttributeId, Range),
    ExcludeBrand(BrandId),
    Available,
}

impl Constraint {
    /// Явные ограничения не зависят от уверенности ранжирования.
    pub fn is_hard(&self) -> bool {
        true
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum QueryExpr {
    Term(TermId),
    Phrase(Vec<TermId>),
    Entity(EntityId),
    And(Vec<QueryExpr>),
    Or(Vec<QueryExpr>),
    Not(Box<QueryExpr>),
    Filter(Constraint),
    Relation(RelationQuery),
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueryInterpretation {
    pub expr: QueryExpr,
    pub confidence: f32,
    /// Накопленная стоимость преобразований: меньше — правдоподобнее.
    pub cost: f32,
    pub constraints: Vec<Constraint>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledQuery {
    pub original: String,
    /// Все допустимые интерпретации в детерминированном порядке.
    pub interpretations: Vec<QueryInterpretation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Inverted,
    TopK,
    Wand,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExecutionPlan {
    pub method: Method,
    pub estimated_work: u64,
    pub cost: f32,
}
