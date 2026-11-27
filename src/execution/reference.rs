//! Независимый эталон: интерпретация AST по исходным документам.
//!
//! Не использует индекс, `evaluate_plan` или `evaluate_ast`: это централизованный
//! эталон корректности для потокового исполнителя.

use crate::compiler::ast::{Constraint, QueryExpr, RelationType, Value};
use crate::document::{tokenize, AttributeValue, Document};
use crate::knowledge::entity::fold_name;

fn number_in_base_unit(value: f64, unit: &str) -> f64 {
    match fold_name(unit).as_str() {
        "к" | "k" | "тыс" => value * 1000.0,
        _ => value,
    }
}

fn text_has_phrase(text: &str, phrase: &[String]) -> bool {
    if phrase.is_empty() {
        return false;
    }
    let tokens = tokenize(text);
    tokens.windows(phrase.len()).any(|window| {
        window
            .iter()
            .zip(phrase.iter())
            .all(|(actual, expected)| actual == expected)
    })
}

fn constraint_holds(constraint: &Constraint, document: &Document) -> bool {
    match constraint {
        Constraint::Category(category) => fold_name(&document.category) == fold_name(category),
        Constraint::Brand(brand) => {
            let needle = fold_name(brand);
            fold_name(&document.title).contains(&needle)
                || fold_name(&document.sku).contains(&needle)
        }
        Constraint::ExcludeBrand(brand) => !constraint_holds(&Constraint::Brand(brand.clone()), document),
        Constraint::AttributeEquals(key, value) => document.attributes.iter().any(|(name, attribute)| {
            let matches_key = crate::index::attribute::AttributeIndex::key_matches(name, key);
            if !matches_key {
                return false;
            }
            match (attribute, value) {
                (AttributeValue::Text(actual), Value::Text(expected)) => {
                    fold_name(actual) == fold_name(expected)
                }
                (AttributeValue::Number { value: actual, unit }, Value::Number(expected, _)) => {
                    (number_in_base_unit(*actual, unit) - expected).abs() < 1e-9
                }
                _ => false,
            }
        }),
        Constraint::AttributeRange(key, range) => document.attributes.iter().any(|(name, attribute)| {
            crate::index::attribute::AttributeIndex::key_matches(name, key)
                && matches!(attribute, AttributeValue::Number { value, unit } if range.contains(number_in_base_unit(*value, unit)))
        }),
        Constraint::Available => document.attributes.iter().any(|(name, attribute)| {
            name == "available"
                && matches!(attribute, AttributeValue::Text(text) if fold_name(text) == "true")
        }),
    }
}

fn names_for_id(aliases: &[String], id: u64) -> Vec<String> {
    let key = id.to_string();
    aliases
        .iter()
        .filter_map(|entry| {
            entry
                .split_once(':')
                .filter(|(prefix, _)| *prefix == key)
                .map(|(_, name)| name.to_string())
        })
        .collect()
}

fn relation_holds(source_names: &[String], relation: RelationType, document: &Document) -> bool {
    let key = match relation {
        RelationType::Alternative => "alternative_to",
        RelationType::Compatible => "compatible_with",
        RelationType::Component => "component_of",
        RelationType::Hosts => "hosts",
    };
    document.attributes.iter().any(|(name, value)| {
        name == key
            && matches!(value, AttributeValue::Text(target) if {
                let target = tokenize(&fold_name(target));
                source_names.iter().any(|source| {
                    let source = tokenize(&fold_name(source));
                    target.iter().any(|token| source.contains(token))
                })
            })
    })
}

fn expr_holds(expr: &QueryExpr, document: &Document, aliases: &[String]) -> bool {
    match expr {
        QueryExpr::Term(term) => {
            let term = fold_name(term);
            document
                .text_fields()
                .iter()
                .flat_map(|field| tokenize(field))
                .any(|token| token == term)
        }
        QueryExpr::Phrase(phrase) => {
            let phrase: Vec<String> = phrase.iter().map(|term| fold_name(term)).collect();
            document
                .text_fields()
                .iter()
                .any(|field| text_has_phrase(field, &phrase))
        }
        QueryExpr::Entity(id) => {
            let names = names_for_id(aliases, *id);
            names.iter().any(|name| {
                let tokens: Vec<String> = tokenize(&fold_name(name));
                tokens.iter().any(|token| {
                    document
                        .text_fields()
                        .iter()
                        .flat_map(|field| tokenize(field))
                        .any(|actual| &actual == token)
                })
            })
        }
        QueryExpr::And(parts) => parts.iter().all(|part| expr_holds(part, document, aliases)),
        QueryExpr::Or(parts) => parts.iter().any(|part| expr_holds(part, document, aliases)),
        QueryExpr::Not(inner) => !expr_holds(inner, document, aliases),
        QueryExpr::Filter(constraint) => constraint_holds(constraint, document),
        QueryExpr::Relation(query) => {
            let names = names_for_id(aliases, query.source);
            relation_holds(&names, query.relation, document)
        }
    }
}

/// Полный перебор по документам — независимый от индекса эталон.
pub fn evaluate_reference(
    expr: &QueryExpr,
    documents: &[Document],
    aliases: &[String],
) -> Vec<u64> {
    documents
        .iter()
        .filter(|document| expr_holds(expr, document, aliases))
        .map(|document| document.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrase_requires_order() {
        let document = Document {
            id: 1,
            title: "сервер мощный".to_string(),
            sku: String::new(),
            description: String::new(),
            category: String::new(),
            attributes: Vec::new(),
        };
        let ordered = vec!["сервер".to_string(), "мощный".to_string()];
        let reversed = vec!["мощный".to_string(), "сервер".to_string()];
        assert!(text_has_phrase(&document.title, &ordered));
        assert!(!text_has_phrase(&document.title, &reversed));
    }
}
