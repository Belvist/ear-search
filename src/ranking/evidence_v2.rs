// Признаки Evidence Ranking V2, вычисляемые из разрешённого намерения.
//
// Все 11 признаков заполняются детерминированно из `IntentResolution` и
// `Document`. `bm25f` и `behavioral` приходят из внешнего контура
// (retrieval/аналитика), поэтому здесь они нулевые и не выдумываются.
// Жёсткие ограничения намерения (цена, исключения, несовместимый тип)
// обнуляют `type_match`: их нельзя компенсировать остальными признаками.

use crate::compiler::intent::{intent_accepts, IntentResolution, ProductIntent};
use crate::document::{tokenize, AttributeValue, Document};
use crate::ranking::EvidenceFeatures;

const CORRECTION_COST: f32 = 0.05;
const ALTERNATIVE_TYPE_MATCH: f32 = 0.5;

const RELATION_ATTRIBUTES: &[&str] =
    &["alternative_to", "compatible_with", "component_of", "hosts"];

fn fold(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|ch| if ch == 'ё' { 'е' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn words(text: &str) -> Vec<String> {
    tokenize(&fold(text))
}

fn add_unique(target: &mut Vec<String>, source: &[String]) {
    for value in source {
        if !target.contains(value) {
            target.push(value.clone());
        }
    }
}

/// Токенное сравнение: подстрока `hp` не совпадает с `hpe`.
fn contains_token(tokens: &[String], needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if tokens.iter().any(|token| token == needle) {
        return true;
    }
    // `32 GB` в атрибуте и `32gb` в запросе — одно и то же значение.
    tokens
        .windows(2)
        .any(|window| format!("{}{}", window[0], window[1]) == needle)
}

fn attr_text<'a>(doc: &'a Document, key: &str) -> Option<&'a str> {
    doc.attributes.iter().find_map(|(name, value)| {
        if fold(name) == fold(key) {
            match value {
                AttributeValue::Text(text) => Some(text.as_str()),
                _ => None,
            }
        } else {
            None
        }
    })
}

fn query_tokens(intent: &IntentResolution) -> Vec<String> {
    let mut tokens = Vec::new();
    if let Some(brand) = &intent.brand {
        add_unique(&mut tokens, &words(brand));
    }
    if let Some(model) = &intent.model {
        add_unique(&mut tokens, &words(model));
    }
    for modifier in &intent.modifiers {
        add_unique(&mut tokens, &words(modifier));
    }
    tokens
}

// Без ценового ограничения отсутствие цены не должно исключать документ:
// в реальном фиде ~80k предложений сохраняются как `price_missing`.
fn price_exceeds(doc: &Document, limit: Option<f64>) -> bool {
    let Some(limit) = limit else {
        return false;
    };
    for (key, value) in &doc.attributes {
        if fold(key) != "price" {
            continue;
        }
        match value {
            AttributeValue::Number { value, .. } => {
                if *value > limit {
                    return true;
                }
            }
            AttributeValue::Text(text) if fold(text) == "price_missing" => return true,
            _ => {}
        }
    }
    false
}

fn has_excluded_token(doc: &Document, exclusions: &[String]) -> bool {
    if exclusions.is_empty() {
        return false;
    }
    let mut text = format!("{} {}", doc.title, doc.sku);
    for (key, value) in &doc.attributes {
        if matches!(fold(key).as_str(), "vendor" | "brand" | "name") {
            if let AttributeValue::Text(value) = value {
                text.push(' ');
                text.push_str(value);
            }
        }
    }
    let tokens = words(&text);
    exclusions
        .iter()
        .any(|exclusion| words(exclusion).iter().any(|token| tokens.contains(token)))
}

fn type_match_features(intent: &IntentResolution, doc: &Document) -> f32 {
    if price_exceeds(doc, intent.price_max) || has_excluded_token(doc, &intent.exclusions) {
        return 0.0;
    }
    let product_type = attr_text(doc, "product_type").unwrap_or("");
    let category_path = attr_text(doc, "category_path").unwrap_or(&doc.category);
    if intent_accepts(
        intent.primary,
        product_type,
        category_path,
        &doc.title,
        &doc.attributes,
    ) {
        return 1.0;
    }
    if intent.primary == ProductIntent::Unknown {
        return 0.0;
    }
    if intent.alternative_intents.iter().any(|alternative| {
        intent_accepts(
            *alternative,
            product_type,
            category_path,
            &doc.title,
            &doc.attributes,
        )
    }) {
        return ALTERNATIVE_TYPE_MATCH;
    }
    0.0
}

fn proximity(title: &[String], tokens: &[String]) -> f32 {
    if tokens.len() < 2 {
        return 0.0;
    }
    let found = title.windows(tokens.len()).any(|window| window == tokens);
    if found {
        1.0
    } else {
        0.0
    }
}

fn relation_evidence(doc: &Document, query: &[String]) -> f32 {
    let meaningful: Vec<&String> = query
        .iter()
        .filter(|token| token.chars().count() >= 3)
        .collect();
    if meaningful.is_empty() {
        return 0.0;
    }
    for (key, value) in &doc.attributes {
        if !RELATION_ATTRIBUTES.contains(&fold(key).as_str()) {
            continue;
        }
        if let AttributeValue::Text(target) = value {
            let target_tokens = words(target);
            if meaningful.iter().any(|token| target_tokens.contains(token)) {
                return 1.0;
            }
        }
    }
    0.0
}

fn availability(doc: &Document) -> f32 {
    let value = doc
        .attributes
        .iter()
        .find_map(|(key, value)| (fold(key) == "available").then_some(value));
    match value {
        Some(AttributeValue::Text(text)) if fold(text) == "true" => 1.0,
        Some(AttributeValue::Number { value, .. }) if *value > 0.0 => 1.0,
        _ => 0.0,
    }
}

fn attribute_match(doc: &Document, modifiers: &[String]) -> f32 {
    if modifiers.is_empty() {
        return 0.0;
    }
    let mut stream: Vec<String> = Vec::new();
    for (key, value) in &doc.attributes {
        add_unique(&mut stream, &words(key));
        match value {
            AttributeValue::Text(text) => add_unique(&mut stream, &words(text)),
            AttributeValue::Number { value, unit } => {
                add_unique(&mut stream, &words(&format!("{value} {unit}")));
            }
        }
    }
    let matched = modifiers
        .iter()
        .filter(|modifier| contains_token(&stream, modifier))
        .count();
    matched as f32 / modifiers.len() as f32
}

/// Детерминированное заполнение всех 11 признаков Evidence Ranking.
pub fn evidence_features(query_intent: &IntentResolution, doc: &Document) -> EvidenceFeatures {
    let query = query_tokens(query_intent);
    let title = words(&doc.title);
    let sku = words(&doc.sku);
    let mut all_text = title.clone();
    add_unique(&mut all_text, &sku);
    add_unique(&mut all_text, &words(&doc.description));
    add_unique(&mut all_text, &words(&doc.category));
    for (key, value) in &doc.attributes {
        add_unique(&mut all_text, &words(key));
        match value {
            AttributeValue::Text(text) => add_unique(&mut all_text, &words(text)),
            AttributeValue::Number { value, unit } => {
                add_unique(&mut all_text, &words(&format!("{value} {unit}")))
            }
        }
    }

    let entity_tokens: Vec<String> = query
        .iter()
        .filter(|token| {
            query_intent
                .brand
                .as_ref()
                .is_some_and(|brand| words(brand).contains(token))
                || query_intent
                    .model
                    .as_ref()
                    .is_some_and(|model| words(model).contains(token))
        })
        .cloned()
        .collect();
    let coverage = if query.is_empty() {
        0.0
    } else {
        query
            .iter()
            .filter(|token| contains_token(&all_text, token))
            .count() as f32
            / query.len() as f32
    };
    let exact_entity = if entity_tokens.is_empty() {
        0.0
    } else {
        entity_tokens
            .iter()
            .filter(|token| title.contains(token))
            .count() as f32
            / entity_tokens.len() as f32
    };
    let model_tokens = query_intent
        .model
        .as_ref()
        .map(|model| words(model))
        .unwrap_or_default();
    // Точное совпадение SKU: все токены модели обязаны присутствовать в
    // токенах артикула. Частичное совпадение (`621p` из `620p`) не считается.
    let exact_sku = if model_tokens.is_empty() {
        0.0
    } else if model_tokens.iter().all(|token| sku.contains(token)) {
        1.0
    } else {
        0.0
    };

    EvidenceFeatures {
        exact_sku,
        exact_entity,
        bm25f: 0.0,
        query_coverage: coverage,
        phrase_proximity: proximity(&title, &model_tokens),
        type_match: type_match_features(query_intent, doc),
        attribute_match: attribute_match(doc, &query_intent.modifiers),
        relation_evidence: relation_evidence(doc, &query),
        correction_cost: CORRECTION_COST,
        behavioral: 0.0,
        availability: availability(doc),
    }
}
