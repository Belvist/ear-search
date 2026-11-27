//! Разрешение сущностей и перебор кандидатов.
//!
//! Для каждого атома строится небольшой набор `TokenCandidate`, после чего
//! детерминированно перебирается решётка последовательностей. Каждая
//! последовательность превращается в `QueryInterpretation`. Количество
//! последовательностей ограничено, поэтому стоимость компиляции предсказуема.

use crate::compiler::ast::{
    Constraint, EntityId, EntityType, QueryExpr, QueryInterpretation, Range, RelationQuery,
    TokenCandidate, Value,
};
use crate::compiler::lexer::{self, TokenKind};
use crate::compiler::parser::{PlanAtom, PlanAtomKind, QueryPlan};
use crate::knowledge::KnowledgeIndex;
use crate::language::dictionary::TermDictionary;
use crate::language::{self, Context, Transform, MIN_ALTERNATIVE_CONFIDENCE};

const MAX_CANDIDATES_PER_ATOM: usize = 4;
const MAX_SEQUENCES: usize = 64;

/// Минимальный взгляд на базу знаний. Позволяет тестировать резолвер без
/// конкретного конструктора `KnowledgeIndex`.
pub(crate) trait KnowledgeView {
    fn find(&self, text: &str) -> Option<EntityId>;
    fn exists(&self, id: EntityId) -> bool;
    fn is_brand(&self, id: EntityId) -> bool;
    fn name(&self, id: EntityId) -> String;
}

impl KnowledgeView for KnowledgeIndex {
    fn find(&self, text: &str) -> Option<EntityId> {
        if let Some(entity) = self.entity(text) {
            return Some(entity.id);
        }
        let lower = text.trim().to_lowercase();
        let parts: Vec<&str> = lower.split_whitespace().collect();
        // `dell r760` должен найти сущность `R760`: проверяем и всю фразу,
        // и её суффиксы от самой длинной к shortest.
        for start in (0..parts.len()).rev() {
            let candidate = parts[start..].join(" ");
            if let Some(entity) = self.entity(&candidate) {
                return Some(entity.id);
            }
        }
        None
    }

    fn exists(&self, id: EntityId) -> bool {
        self.entity_by_id(id).is_some()
    }

    fn is_brand(&self, id: EntityId) -> bool {
        self.entity_by_id(id)
            .is_some_and(|entity| entity.entity_type == EntityType::Brand)
    }

    fn name(&self, id: EntityId) -> String {
        self.entity_by_id(id)
            .map(|entity| entity.canonical_name.clone())
            .unwrap_or_default()
    }
}

fn transform_cost(transform: Transform) -> f32 {
    match transform {
        Transform::Original => 0.0,
        Transform::Casefold => 0.05,
        Transform::NumberUnit | Transform::Multiplier => 0.15,
        Transform::Synonym => 0.25,
        Transform::KeyboardLayout | Transform::Morphology => 0.3,
        Transform::Damerau => 0.35,
        Transform::Transliteration => 0.4,
    }
}

fn original(text: &str) -> TokenCandidate {
    TokenCandidate {
        text: text.to_string(),
        transform: "original".to_string(),
        confidence: 1.0,
        cost: 0.0,
    }
}

/// Кандидаты одного атома. Исходное написание всегда первое и всегда остаётся.
fn candidates_for(
    atom: &PlanAtom,
    context: Context,
    dictionary: &TermDictionary,
) -> Vec<TokenCandidate> {
    let mut candidates = vec![original(&atom.text)];
    let lower = atom.text.to_lowercase();
    if lower != atom.text {
        candidates.push(TokenCandidate {
            text: lower.clone(),
            transform: "casefold".to_string(),
            confidence: 0.95,
            cost: 0.05,
        });
    }

    let normalized = language::normalize_with(&atom.text, context, dictionary);
    if normalized.canonical != atom.text {
        candidates.push(TokenCandidate {
            text: normalized.canonical.clone(),
            transform: "canonical".to_string(),
            confidence: 0.9,
            cost: 0.1,
        });
    }
    for interpretation in normalized.alternatives {
        if interpretation.confidence < MIN_ALTERNATIVE_CONFIDENCE {
            continue;
        }
        candidates.push(TokenCandidate {
            text: interpretation.text,
            transform: format!("{:?}", interpretation.transform).to_lowercase(),
            confidence: interpretation.confidence,
            cost: transform_cost(interpretation.transform),
        });
    }

    // SKU нельзя заменить даже регистром: исходное написание обязано
    // присутствовать в каждой интерпретации.
    if atom.kind == PlanAtomKind::Sku {
        candidates.retain(|candidate| candidate.text == atom.text);
    }

    candidates.sort_by(|left, right| {
        right
            .confidence
            .total_cmp(&left.confidence)
            .then_with(|| left.cost.total_cmp(&right.cost))
            .then_with(|| left.text.cmp(&right.text))
    });
    candidates.dedup_by(|left, right| left.text == right.text);
    candidates.truncate(MAX_CANDIDATES_PER_ATOM);
    if !candidates
        .iter()
        .any(|candidate| candidate.text == atom.text)
    {
        candidates.insert(0, original(&atom.text));
    }
    candidates
}

/// Детерминированный перебор решётки: кандидаты первого атома меняются
/// медленнее всего. Результат ограничен `cap` последовательностями.
fn sequences(candidates: &[Vec<TokenCandidate>], cap: usize) -> Vec<Vec<TokenCandidate>> {
    // Резервируем место под одиночные отклонения: иначе первые атомы съедают
    // весь beam и альтернативы последних атомов никогда не попадают в результат.
    let baseline: Vec<TokenCandidate> = candidates.iter().map(|list| list[0].clone()).collect();
    let mut deviations: Vec<Vec<TokenCandidate>> = Vec::new();
    for (position, list) in candidates.iter().enumerate() {
        for candidate in list.iter().skip(1) {
            let mut variant = baseline.clone();
            variant[position] = candidate.clone();
            if !deviations.contains(&variant) {
                deviations.push(variant);
            }
        }
    }
    let product_cap = cap.saturating_sub(deviations.len()).max(1);

    let mut current: Vec<Vec<TokenCandidate>> = vec![Vec::new()];
    for list in candidates {
        let mut next: Vec<Vec<TokenCandidate>> =
            Vec::with_capacity((current.len() * list.len()).min(product_cap));
        'outer: for prefix in &current {
            for candidate in list {
                if next.len() >= product_cap {
                    break 'outer;
                }
                let mut extended = prefix.clone();
                extended.push(candidate.clone());
                next.push(extended);
            }
        }
        current = next;
    }
    for variant in deviations {
        if current.len() >= cap {
            break;
        }
        if !current.contains(&variant) {
            current.push(variant);
        }
    }
    current
}

fn term_or_entity<K: KnowledgeView>(knowledge: &K, text: &str) -> QueryExpr {
    match knowledge.find(text) {
        Some(id) => QueryExpr::Entity(id),
        None => QueryExpr::Term(text.to_string()),
    }
}

/// Узлы, порождённые жёсткими ограничениями плана. Используются и основной
/// интерпретацией, и резервной — чтобы фильтры не терялись.
fn structural_nodes<K: KnowledgeView>(
    plan: &QueryPlan,
    knowledge: &K,
    constraints: &mut Vec<Constraint>,
) -> Vec<QueryExpr> {
    let mut nodes = Vec::new();
    for range in &plan.ranges {
        let normalized = Range {
            min: range.min.unwrap_or(0.0),
            max: range.max.unwrap_or(f64::MAX),
        };
        let constraint = Constraint::AttributeRange(range.attribute.clone(), normalized);
        constraints.push(constraint.clone());
        nodes.push(QueryExpr::Filter(constraint));
    }
    for group in &plan.or_groups {
        let mut alternatives = Vec::with_capacity(group.numbers.len());
        for (value, unit) in &group.numbers {
            let constraint = Constraint::AttributeEquals(
                group.attribute.clone(),
                Value::Number(*value, lexer::unit_display(unit)),
            );
            constraints.push(constraint.clone());
            alternatives.push(QueryExpr::Filter(constraint));
        }
        if alternatives.len() == 1 {
            nodes.push(alternatives.remove(0));
        } else if !alternatives.is_empty() {
            nodes.push(QueryExpr::Or(alternatives));
        }
    }
    for group in &plan.or_terms {
        let alternatives = group
            .iter()
            .map(|text| term_or_entity(knowledge, text))
            .collect();
        nodes.push(QueryExpr::Or(alternatives));
    }
    for target in &plan.negations {
        if let Some(id) = knowledge.find(target) {
            if knowledge.is_brand(id) {
                let constraint = Constraint::ExcludeBrand(knowledge.name(id));
                constraints.push(constraint.clone());
                nodes.push(QueryExpr::Filter(constraint));
            } else {
                nodes.push(QueryExpr::Not(Box::new(QueryExpr::Entity(id))));
            }
        } else {
            nodes.push(QueryExpr::Not(Box::new(QueryExpr::Term(target.clone()))));
        }
    }
    nodes
}

fn combine(mut nodes: Vec<QueryExpr>) -> Option<QueryExpr> {
    match nodes.len() {
        0 => None,
        1 => Some(nodes.remove(0)),
        _ => Some(QueryExpr::And(nodes)),
    }
}

fn relation_nodes<K: KnowledgeView>(
    plan: &QueryPlan,
    knowledge: &K,
    cost: &mut f32,
) -> Vec<QueryExpr> {
    let mut nodes = Vec::new();
    for relation in &plan.relations {
        match knowledge.find(&relation.source_hint) {
            Some(id) => nodes.push(QueryExpr::Relation(RelationQuery {
                source: id,
                relation: relation.relation,
                target_hint: relation.target_hint.clone(),
            })),
            None => *cost += 0.25,
        }
    }
    nodes
}

/// Кандидат решётки, уже разобранный как оператор или число в диапазоне,
/// не должен превращаться в отдельный термин.
fn is_consumed_by_plan(text: &str, plan: &QueryPlan) -> bool {
    let tokens = lexer::lex(text);
    if tokens.len() != 1 {
        return false;
    }
    match tokens[0].kind {
        TokenKind::Operator(_) => true,
        TokenKind::Number { .. } | TokenKind::Unit(_) => {
            !plan.ranges.is_empty() || !plan.or_groups.is_empty()
        }
        _ => false,
    }
}

/// Исходные написания SKU из запроса.
fn sku_originals(raw: &str) -> Vec<String> {
    lexer::lex(raw)
        .into_iter()
        .filter(|token| matches!(token.kind, TokenKind::Sku))
        .map(|token| token.text)
        .collect()
}

/// Кандидат подменяет SKU, если отличается от исходного написанием.
fn replaces_sku(text: &str, originals: &[String]) -> bool {
    originals
        .iter()
        .any(|sku| sku != text && sku.eq_ignore_ascii_case(text))
}

/// Интерпретация из последовательности языковой решётки (Agent A).
fn build_lattice_interpretation<K: KnowledgeView>(
    plan: &QueryPlan,
    knowledge: &K,
    df: &dyn Fn(&str) -> usize,
    sku: &[String],
    sequence: &[TokenCandidate],
) -> Option<QueryInterpretation> {
    let mut nodes = Vec::new();
    let mut constraints = Vec::new();
    let mut confidence = 1.0f32;
    let mut cost = 0.0f32;
    for candidate in sequence {
        if is_consumed_by_plan(&candidate.text, plan) || replaces_sku(&candidate.text, sku) {
            continue;
        }
        confidence *= candidate.confidence;
        cost += candidate.cost;
        if df(&candidate.text) > 0 {
            confidence = (confidence + 0.01).min(1.0);
        }
        nodes.push(term_or_entity(knowledge, &candidate.text));
    }
    nodes.extend(structural_nodes(plan, knowledge, &mut constraints));
    nodes.extend(relation_nodes(plan, knowledge, &mut cost));
    let expr = combine(nodes)?;
    Some(QueryInterpretation {
        expr,
        confidence,
        cost,
        constraints,
    })
}

fn build_interpretation<K: KnowledgeView>(
    plan: &QueryPlan,
    knowledge: &K,
    df: &dyn Fn(&str) -> usize,
    sequence: &[TokenCandidate],
) -> Option<QueryInterpretation> {
    let mut nodes = Vec::new();
    let mut constraints = Vec::new();
    let mut confidence = 1.0f32;
    let mut cost = 0.0f32;

    for candidate in sequence {
        confidence *= candidate.confidence;
        cost += candidate.cost;
        if df(&candidate.text) > 0 {
            confidence = (confidence + 0.01).min(1.0);
        }
        nodes.push(term_or_entity(knowledge, &candidate.text));
    }
    nodes.extend(structural_nodes(plan, knowledge, &mut constraints));
    nodes.extend(relation_nodes(plan, knowledge, &mut cost));

    let expr = combine(nodes)?;
    Some(QueryInterpretation {
        expr,
        confidence,
        cost,
        constraints,
    })
}

/// Резервная интерпретация из исходных написаний: SKU и регистр не теряются
/// даже если ни одна сущность не разрешилась.
fn fallback_interpretation<K: KnowledgeView>(
    plan: &QueryPlan,
    raw: &str,
    knowledge: &K,
) -> QueryInterpretation {
    let mut constraints = Vec::new();
    let mut nodes: Vec<QueryExpr> = lexer::lex(raw)
        .into_iter()
        .filter(|token| !is_consumed_by_plan(&token.text, plan))
        .map(|token| QueryExpr::Term(token.text))
        .collect();
    nodes.extend(structural_nodes(plan, knowledge, &mut constraints));
    if nodes.is_empty() {
        nodes.push(QueryExpr::Term(raw.trim().to_string()));
    }
    QueryInterpretation {
        expr: combine(nodes).expect("fallback always has one node"),
        confidence: 1.0,
        cost: 0.5,
        constraints,
    }
}

/// Строит все допустимые интерпретации плана.
pub(crate) fn resolve<K: KnowledgeView>(
    plan: &QueryPlan,
    raw: &str,
    context: Context,
    knowledge: &K,
    dictionary: &TermDictionary,
    df: &dyn Fn(&str) -> usize,
    language_lattice: &[Vec<TokenCandidate>],
) -> Vec<QueryInterpretation> {
    let per_atom: Vec<Vec<TokenCandidate>> = plan
        .atoms
        .iter()
        .map(|atom| candidates_for(atom, context, dictionary))
        .collect();
    let atom_lattice = sequences(&per_atom, MAX_SEQUENCES);
    let sku = sku_originals(raw);

    let mut interpretations: Vec<QueryInterpretation> = atom_lattice
        .iter()
        .filter_map(|sequence| build_interpretation(plan, knowledge, df, sequence))
        .collect();
    interpretations.extend(
        language_lattice.iter().filter_map(|sequence| {
            build_lattice_interpretation(plan, knowledge, df, &sku, sequence)
        }),
    );
    interpretations.push(fallback_interpretation(plan, raw, knowledge));

    // Одинаковые выражения оставляем один раз — структурный ключ считается
    // один раз на интерпретацию, вместо повторного Debug-форматирования
    // при каждом сравнении (квадратичная работа на предыдущей версии).
    let mut unique: Vec<(String, QueryInterpretation)> = Vec::new();
    for interpretation in interpretations {
        let key = expr_key(&interpretation.expr);
        if let Some((_, existing)) = unique.iter_mut().find(|(other, _)| *other == key) {
            if interpretation.cost < existing.cost
                || (interpretation.cost == existing.cost
                    && interpretation.confidence > existing.confidence)
            {
                *existing = interpretation;
            }
            continue;
        }
        unique.push((key, interpretation));
    }
    unique
        .into_iter()
        .map(|(_, interpretation)| interpretation)
        .collect()
}

/// Структурный ключ выражения: дешевле и стабильнее, чем Debug-строка.
fn expr_key(expr: &QueryExpr) -> String {
    match expr {
        QueryExpr::Term(term) => format!("T:{term}"),
        QueryExpr::Phrase(terms) => format!("P:{}", terms.join(",")),
        QueryExpr::Entity(id) => format!("E:{id}"),
        QueryExpr::And(parts) => format!(
            "A({})",
            parts.iter().map(expr_key).collect::<Vec<_>>().join(";")
        ),
        QueryExpr::Or(parts) => format!(
            "O({})",
            parts.iter().map(expr_key).collect::<Vec<_>>().join(";")
        ),
        QueryExpr::Not(inner) => format!("N({})", expr_key(inner)),
        QueryExpr::Filter(constraint) => format!("F:{constraint:?}"),
        QueryExpr::Relation(query) => format!(
            "R:{}:{:?}:{:?}",
            query.source, query.relation, query.target_hint
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::parser::parse;
    use crate::language::dictionary::TermDictionary;

    #[derive(Default)]
    struct EmptyKnowledge;

    impl KnowledgeView for EmptyKnowledge {
        fn find(&self, _text: &str) -> Option<EntityId> {
            None
        }
        fn exists(&self, _id: EntityId) -> bool {
            false
        }
        fn is_brand(&self, _id: EntityId) -> bool {
            false
        }
        fn name(&self, _id: EntityId) -> String {
            String::new()
        }
    }

    fn resolve_raw(raw: &str) -> Vec<QueryInterpretation> {
        let tokens = crate::compiler::lexer::lex(raw);
        let plan = parse(&tokens);
        resolve(
            &plan,
            raw,
            Context::default(),
            &EmptyKnowledge,
            &TermDictionary::baseline(),
            &|_| 0,
            &[],
        )
    }

    #[test]
    fn sku_survives_in_every_interpretation() {
        let interpretations = resolve_raw("DDR5 64гб");
        assert!(!interpretations.is_empty());
        assert!(interpretations
            .iter()
            .all(|interpretation| { format!("{:?}", interpretation.expr).contains("DDR5") }));
    }

    #[test]
    fn ambiguity_produces_several_interpretations() {
        let interpretations = resolve_raw("сервак под 1с до 300к без винды");
        assert!(interpretations.len() > 1);
        assert!(interpretations.iter().any(|interpretation| {
            format!("{:?}", interpretation.constraints).contains("300000")
        }));
    }

    #[test]
    fn filter_only_keeps_price_constraint() {
        let interpretations = resolve_raw("до 300к");
        assert!(!interpretations.is_empty());
        assert!(interpretations.iter().all(|interpretation| {
            interpretation.constraints.iter().any(|constraint| {
                matches!(constraint, Constraint::AttributeRange(attribute, range)
                    if attribute == "price" && range.max == 300_000.0)
            })
        }));
    }

    #[test]
    fn negation_without_knowledge_is_a_term_negation() {
        let interpretations = resolve_raw("ноут не lenovo");
        assert!(interpretations
            .iter()
            .any(|interpretation| { format!("{:?}", interpretation.expr).contains("Not") }));
    }

    #[test]
    fn lattice_is_deterministic() {
        let first = resolve_raw("сервер до 300к");
        let second = resolve_raw("сервер до 300к");
        assert_eq!(first, second);
    }

    #[test]
    fn beam_keeps_alternatives_of_late_atoms() {
        let candidate = |text: &str| TokenCandidate {
            text: text.to_string(),
            transform: "original".to_string(),
            confidence: 1.0,
            cost: 0.0,
        };
        let lists: Vec<Vec<TokenCandidate>> = (0..8)
            .map(|index| {
                vec![
                    candidate(&format!("a{index}")),
                    candidate(&format!("b{index}")),
                ]
            })
            .collect();
        let result = sequences(&lists, 16);
        assert!(result.len() <= 16);
        for (position, list) in lists.iter().enumerate() {
            assert!(
                result.iter().any(|sequence| sequence[position] == list[1]),
                "alternative of atom {position} was starved"
            );
        }
    }

    #[test]
    fn filter_only_queries_have_only_filter_nodes() {
        let interpretations = resolve_raw("до 300к");
        assert!(!interpretations.is_empty());
        assert!(interpretations
            .iter()
            .all(|item| !format!("{:?}", item.expr).contains("Term(")));
    }
}
