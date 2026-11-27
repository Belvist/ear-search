//! Парсер запроса и точка входа компилятора.
//!
//! Парсер превращает поток токенов в `QueryPlan` — явный набор положительных
//! атомов, диапазонов, отрицаний, групп `или` и связей. План детерминирован и
//! не зависит от словаря: разрешение сущностей и перебор кандидатов делает
//! `resolver`, проверку — `typecheck`.

use crate::compiler::ast::{CompiledQuery, RelationType};
use crate::compiler::lexer::{self, Operator, Token, TokenKind};
use crate::compiler::{resolver, typecheck};
use crate::knowledge::KnowledgeIndex;
use crate::language::correction::CorrectionIndex;
use crate::language::dictionary::TermDictionary;
use crate::language::{self, Context};

/// Ширина луча решётки: достаточно для всех описанных в ТЗ примеров и
/// ограниченного числа интерпретаций.
const LATTICE_BEAM: usize = 32;

/// Атом положительной части запроса.
#[derive(Clone, Debug)]
pub(crate) struct PlanAtom {
    pub text: String,
    pub kind: PlanAtomKind,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PlanAtomKind {
    Word,
    Sku,
    Number { value: f64, unit: Option<String> },
}

#[derive(Clone, Debug)]
pub(crate) struct RangeSpec {
    pub attribute: String,
    pub unit: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

#[derive(Clone, Debug)]
pub(crate) struct OrGroupSpec {
    pub attribute: String,
    /// `(значение, единица)`; пустая единица означает "взять из группы".
    pub numbers: Vec<(f64, String)>,
}

#[derive(Clone, Debug)]
pub(crate) struct RelationSpec {
    pub relation: RelationType,
    pub source_hint: String,
    pub target_hint: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct QueryPlan {
    pub atoms: Vec<PlanAtom>,
    pub ranges: Vec<RangeSpec>,
    pub negations: Vec<String>,
    pub or_groups: Vec<OrGroupSpec>,
    pub or_terms: Vec<Vec<String>>,
    pub relations: Vec<RelationSpec>,
}

fn is_text_token(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Word | TokenKind::Sku | TokenKind::Number { .. } | TokenKind::Unit(_)
    )
}

/// Собирает исходные написания подряд идущих текстовых токенов.
fn collect_texts(tokens: &[Token], start: usize) -> (Vec<String>, usize) {
    let mut texts = Vec::new();
    let mut index = start;
    while index < tokens.len() && is_text_token(&tokens[index].kind) {
        texts.push(tokens[index].text.clone());
        index += 1;
    }
    (texts, index)
}

fn collect_phrase(tokens: &[Token], start: usize) -> (String, usize) {
    let (texts, next) = collect_texts(tokens, start);
    (texts.join(" "), next)
}

/// Альтернативы `или` на уровне слов: числа и единицы не поглощаются,
/// чтобы следующий числовой фильтр остался отдельным атомом.
fn collect_word_texts(tokens: &[Token], start: usize) -> (Vec<String>, usize) {
    let mut texts = Vec::new();
    let mut index = start;
    while let Some(token) = tokens.get(index) {
        if !matches!(token.kind, TokenKind::Word | TokenKind::Sku) {
            break;
        }
        texts.push(token.text.clone());
        index += 1;
    }
    (texts, index)
}

/// Число после `до`/`от`, возможно с отдельно стоящей единицей.
fn number_ahead(tokens: &[Token], start: usize) -> Option<(f64, String, usize)> {
    match &tokens.get(start)?.kind {
        TokenKind::Number { value, unit } => {
            let mut unit = unit.clone().unwrap_or_default();
            let mut next = start + 1;
            if unit.is_empty() {
                if let Some(Token {
                    kind: TokenKind::Unit(found),
                    ..
                }) = tokens.get(next)
                {
                    unit = found.clone();
                    next += 1;
                }
            }
            Some((*value, unit, next))
        }
        _ => None,
    }
}

fn range_mut<'a>(ranges: &'a mut Vec<RangeSpec>, attribute: &str, unit: &str) -> &'a mut RangeSpec {
    if let Some(index) = ranges
        .iter()
        .position(|range| range.attribute == attribute && range.unit == unit)
    {
        return &mut ranges[index];
    }
    ranges.push(RangeSpec {
        attribute: attribute.to_string(),
        unit: unit.to_string(),
        min: None,
        max: None,
    });
    ranges.last_mut().expect("range was just inserted")
}

fn push_number(group: &mut OrGroupSpec, atom: PlanAtom) {
    if let PlanAtomKind::Number { value, unit } = atom.kind {
        group.numbers.push((value, unit.unwrap_or_default()));
    }
}

/// Строит детерминированный план из токенов.
pub(crate) fn parse(tokens: &[Token]) -> QueryPlan {
    let mut plan = QueryPlan::default();
    let mut index = 0usize;
    while index < tokens.len() {
        let token = &tokens[index];
        match &token.kind {
            TokenKind::Operator(operator) => match operator {
                Operator::UpTo | Operator::From => {
                    if let Some((value, unit, next)) = number_ahead(tokens, index + 1) {
                        let attribute = lexer::unit_attribute(&unit);
                        let scaled = lexer::scale(value, &unit);
                        let range = range_mut(&mut plan.ranges, attribute, &unit);
                        if *operator == Operator::UpTo {
                            range.max = Some(scaled);
                        } else {
                            range.min = Some(scaled);
                        }
                        index = next;
                        continue;
                    }
                    plan.atoms.push(PlanAtom {
                        text: token.text.clone(),
                        kind: PlanAtomKind::Word,
                    });
                }
                Operator::Not | Operator::Without => {
                    let (phrase, next) = collect_phrase(tokens, index + 1);
                    if !phrase.is_empty() {
                        plan.negations.push(phrase);
                        index = next;
                        continue;
                    }
                    plan.atoms.push(PlanAtom {
                        text: token.text.clone(),
                        kind: PlanAtomKind::Word,
                    });
                }
                Operator::Analog => {
                    let (phrase, next) = collect_phrase(tokens, index + 1);
                    if !phrase.is_empty() {
                        plan.relations.push(RelationSpec {
                            relation: RelationType::Alternative,
                            source_hint: phrase,
                            target_hint: None,
                        });
                        index = next;
                        continue;
                    }
                    plan.atoms.push(PlanAtom {
                        text: token.text.clone(),
                        kind: PlanAtomKind::Word,
                    });
                }
                Operator::For | Operator::Under => {
                    let (phrase, next) = collect_phrase(tokens, index + 1);
                    if !phrase.is_empty() {
                        let target_hint = plan.atoms.last().map(|atom| atom.text.clone());
                        plan.relations.push(RelationSpec {
                            relation: RelationType::Compatible,
                            source_hint: phrase,
                            target_hint,
                        });
                        index = next;
                        continue;
                    }
                    plan.atoms.push(PlanAtom {
                        text: token.text.clone(),
                        kind: PlanAtomKind::Word,
                    });
                }
                Operator::Or => {
                    let previous = plan.atoms.pop();
                    let is_number = previous
                        .as_ref()
                        .is_some_and(|atom| matches!(atom.kind, PlanAtomKind::Number { .. }));
                    if is_number {
                        let mut group = OrGroupSpec {
                            attribute: "value".to_string(),
                            numbers: Vec::new(),
                        };
                        push_number(&mut group, previous.expect("checked above"));
                        let mut next = index + 1;
                        let mut unit = String::new();
                        while let Some(following) = tokens.get(next) {
                            match &following.kind {
                                TokenKind::Number { value, unit: found } => {
                                    group
                                        .numbers
                                        .push((*value, found.clone().unwrap_or_default()));
                                    next += 1;
                                }
                                TokenKind::Unit(found) => {
                                    unit = found.clone();
                                    next += 1;
                                }
                                _ => break,
                            }
                        }
                        if !unit.is_empty() {
                            for number in &mut group.numbers {
                                if number.1.is_empty() {
                                    number.1 = unit.clone();
                                }
                            }
                        }
                        group.attribute = group
                            .numbers
                            .iter()
                            .find(|number| !number.1.is_empty())
                            .map(|number| lexer::unit_attribute(&number.1))
                            .unwrap_or("value")
                            .to_string();
                        plan.or_groups.push(group);
                        index = next;
                        continue;
                    }
                    let (texts, next) = collect_word_texts(tokens, index + 1);
                    let mut alternatives: Vec<String> =
                        previous.iter().map(|atom| atom.text.clone()).collect();
                    alternatives.extend(texts);
                    if alternatives.len() >= 2 {
                        plan.or_terms.push(alternatives);
                        index = next;
                        continue;
                    }
                    plan.atoms.extend(previous);
                }
            },
            TokenKind::Unit(unit) => {
                let attached = plan.atoms.last_mut().is_some_and(|last| {
                    if let PlanAtomKind::Number { unit: slot, .. } = &mut last.kind {
                        if slot.is_none() {
                            *slot = Some(unit.clone());
                            return true;
                        }
                    }
                    false
                });
                if attached {
                    index += 1;
                    continue;
                }
                plan.atoms.push(PlanAtom {
                    text: token.text.clone(),
                    kind: PlanAtomKind::Word,
                });
            }
            TokenKind::Number { value, unit } => plan.atoms.push(PlanAtom {
                text: token.text.clone(),
                kind: PlanAtomKind::Number {
                    value: *value,
                    unit: unit.clone(),
                },
            }),
            TokenKind::Word => plan.atoms.push(PlanAtom {
                text: token.text.clone(),
                kind: PlanAtomKind::Word,
            }),
            TokenKind::Sku => plan.atoms.push(PlanAtom {
                text: token.text.clone(),
                kind: PlanAtomKind::Sku,
            }),
        }
        index += 1;
    }
    plan
}

/// Компилирует запрос в набор допустимых интерпретаций.
///
/// Порядок интерпретаций детерминирован: `(cost, -confidence, expr debug)`.
/// Непустой запрос всегда даёт хотя бы одну интерпретацию.
pub fn compile(
    raw: &str,
    context: Context,
    knowledge: &KnowledgeIndex,
    dictionary: &TermDictionary,
    correction: &CorrectionIndex,
    df: impl Fn(&str) -> usize,
) -> CompiledQuery {
    let lattice =
        language::lattice::build_lattice(raw, context, dictionary, correction, &df, LATTICE_BEAM);
    let tokens = lexer::lex(raw);
    let plan = parse(&tokens);
    let mut interpretations =
        resolver::resolve(&plan, raw, context, knowledge, dictionary, &df, &lattice);
    interpretations = typecheck::typecheck(raw, knowledge, interpretations);
    CompiledQuery {
        original: raw.to_string(),
        interpretations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{AttributeValue, Document};
    use crate::index::Index;
    use crate::knowledge::KnowledgeIndex;
    use crate::language::correction::CorrectionIndex;

    fn parsed(raw: &str) -> QueryPlan {
        parse(&lexer::lex(raw))
    }

    fn catalog() -> Vec<Document> {
        let mut documents = Vec::new();
        for (id, title, sku, category) in [
            (1, "Сервер Dell R760", "R760", "серверное оборудование"),
            (2, "Модуль памяти DDR5", "DDR5", "память"),
            (3, "VMware", "VMware", "программное обеспечение"),
            (4, "Windows", "windows", "программное обеспечение"),
            (5, "Lenovo", "lenovo", "производитель"),
            (6, "1С", "1с", "программное обеспечение"),
        ] {
            documents.push(Document {
                id,
                title: title.to_string(),
                sku: sku.to_string(),
                description: String::new(),
                category: category.to_string(),
                attributes: vec![(
                    "price".to_string(),
                    AttributeValue::Number {
                        value: 100_000.0,
                        unit: "руб".to_string(),
                    },
                )],
            });
        }
        documents
    }

    fn compiled(raw: &str) -> CompiledQuery {
        let documents = catalog();
        let index = Index::build(&documents);
        let dictionary = TermDictionary::from_index(&index);
        let terms: Vec<String> = index.postings().keys().cloned().collect();
        let correction = CorrectionIndex::from_terms(terms);
        let knowledge = KnowledgeIndex::from_documents(&documents);
        compile(
            raw,
            Context { price: true },
            &knowledge,
            &dictionary,
            &correction,
            |term| index.term_df(term),
        )
    }

    #[test]
    fn price_range_is_parsed() {
        let plan = parsed("сервер до 300к");
        assert_eq!(plan.atoms.len(), 1);
        assert_eq!(plan.atoms[0].text, "сервер");
        assert_eq!(plan.ranges.len(), 1);
        assert_eq!(plan.ranges[0].attribute, "price");
        assert_eq!(plan.ranges[0].max, Some(300_000.0));
    }

    #[test]
    fn from_and_separate_unit_are_merged() {
        let plan = parsed("ибп от 1500 вт");
        assert_eq!(plan.atoms.len(), 1);
        assert_eq!(plan.atoms[0].text, "ибп");
        assert_eq!(plan.ranges.len(), 1);
        assert_eq!(plan.ranges[0].attribute, "power");
        assert_eq!(plan.ranges[0].min, Some(1500.0));
    }

    #[test]
    fn or_group_keeps_sku_and_shares_unit() {
        let plan = parsed("ddr5 32 или 64 гб");
        assert_eq!(plan.atoms.len(), 1);
        assert_eq!(plan.atoms[0].text, "ddr5");
        assert_eq!(plan.or_groups.len(), 1);
        assert_eq!(plan.or_groups[0].attribute, "memory");
        assert_eq!(
            plan.or_groups[0].numbers,
            vec![(32.0, "гб".to_string()), (64.0, "гб".to_string())]
        );
    }

    #[test]
    fn negation_and_relation_with_multiple_clauses() {
        let plan = parsed("сервак под 1с до 300к без винды");
        assert_eq!(plan.atoms.len(), 1);
        assert_eq!(plan.atoms[0].text, "сервак");
        assert_eq!(plan.negations, vec!["винды"]);
        assert_eq!(plan.ranges[0].max, Some(300_000.0));
        assert_eq!(plan.relations.len(), 1);
        assert_eq!(plan.relations[0].relation, RelationType::Compatible);
        assert_eq!(plan.relations[0].source_hint, "1с");
        assert_eq!(plan.relations[0].target_hint.as_deref(), Some("сервак"));
    }

    #[test]
    fn word_or_does_not_swallow_following_numbers() {
        let plan = parsed("сервер или ноут 64гб");
        assert_eq!(
            plan.or_terms,
            vec![vec!["сервер".to_string(), "ноут".to_string()]]
        );
        assert_eq!(plan.atoms.len(), 1);
        assert_eq!(plan.atoms[0].text, "64гб");
    }

    #[test]
    fn filter_only_plan_has_no_positive_atoms() {
        let plan = parsed("до 300к");
        assert!(plan.atoms.is_empty());
        assert_eq!(plan.ranges[0].max, Some(300_000.0));
    }

    #[test]
    fn analog_becomes_alternative_relation() {
        let plan = parsed("аналог vmware");
        assert!(plan.atoms.is_empty());
        assert_eq!(plan.relations[0].relation, RelationType::Alternative);
        assert_eq!(plan.relations[0].source_hint, "vmware");
    }

    #[test]
    fn owner_examples_are_non_empty_and_deterministic() {
        for raw in [
            "сервер",
            "сервер до 300к",
            "сервер без ос",
            "ddr5 32 или 64 гб",
            "ноут не lenovo",
            "аналог vmware",
            "память для dell r760",
            "ибп от 1500 вт",
            "сервак под 1с до 300к без винды",
        ] {
            let first = compiled(raw);
            assert!(!first.interpretations.is_empty(), "empty: {raw}");
            assert_eq!(first, compiled(raw), "non-deterministic: {raw}");
        }
    }

    #[test]
    fn owner_examples_produce_expected_structures() {
        use crate::compiler::ast::Constraint;

        let priced = compiled("сервер до 300к");
        assert!(priced.interpretations.iter().any(|item| {
            item.constraints.iter().any(|constraint| {
                matches!(constraint, Constraint::AttributeRange(attribute, range)
                    if attribute == "price" && range.max == 300_000.0)
            })
        }));

        let complex = compiled("сервак под 1с до 300к без винды");
        assert!(complex.interpretations.len() > 1);
        assert!(complex.interpretations.iter().any(|item| {
            item.constraints.iter().any(|constraint| {
                matches!(constraint, Constraint::AttributeRange(attribute, range)
                    if attribute == "price" && range.max == 300_000.0)
            })
        }));

        let analog = compiled("аналог vmware");
        assert!(analog
            .interpretations
            .iter()
            .any(|item| { format!("{:?}", item.expr).contains("Alternative") }));

        let compatible = compiled("память для dell r760");
        assert!(compatible
            .interpretations
            .iter()
            .any(|item| { format!("{:?}", item.expr).contains("Compatible") }));

        let negated = compiled("ноут не lenovo");
        assert!(negated.interpretations.iter().any(|item| {
            format!("{:?}", item.expr).contains("Not")
                || format!("{:?}", item.constraints).contains("ExcludeBrand")
        }));

        let no_os = compiled("сервер без ос");
        assert!(no_os.interpretations.iter().any(|item| {
            format!("{:?}", item.expr).contains("Not")
                || format!("{:?}", item.constraints).contains("ExcludeBrand")
        }));

        let memory = compiled("ddr5 32 или 64 гб");
        // Часть интерпретаций резолвит SKU в сущность, но исходное написание
        // обязано оставаться в lexical-варианте.
        assert!(memory
            .interpretations
            .iter()
            .any(|item| format!("{:?}", item.expr).contains("Term(\"ddr5\")")));
        assert_eq!(memory.original, "ddr5 32 или 64 гб");
    }
}
