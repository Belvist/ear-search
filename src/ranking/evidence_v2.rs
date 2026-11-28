// Признаки Evidence Ranking.
//
// Две реализации с разными контрактами:
//
// 1. `evidence_features(query_intent, doc)` — legacy V1-обёртка. Сохраняет
//    прежнюю сигнатуру и прежние значения (в том числе константный
//    `correction_cost` и нулевой `bm25f`) ради совместимости с уже
//    интегрированным контуром. НОВЫЙ КОД ДОЛЖЕН ВЫЗЫВАТЬ V2.
// 2. `evidence_features_v2(query_intent, forms, doc, inputs)` — полноценный
//    V2: все значимые слова исходной/нормализованной формы запроса,
//    раздельные признаки title/sku/category/attribute/description,
//    реальный BM25F и реальная цена языковой коррекции извне.
//
// Жёсткие ограничения намерения (цена, исключения, несовместимый тип)
// обнуляют `type_match`: их нельзя компенсировать остальными признаками.

use crate::compiler::intent::{intent_accepts, IntentResolution, ProductIntent};
use crate::document::{tokenize, AttributeValue, Document};
use crate::language::{self, NormalizedQuery, MIN_ALTERNATIVE_CONFIDENCE};
use crate::ranking::{EvidenceFeatures, RankingWeights};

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

/// Детерминированное заполнение всех 11 признаков Evidence Ranking V1.
/// Сохранено как внутренняя реализация legacy-обёртки; новые вызовы — в V2.
fn evidence_features_legacy(query_intent: &IntentResolution, doc: &Document) -> EvidenceFeatures {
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

// ---------------------------------------------------------------------------
// Evidence Ranking V2
// ---------------------------------------------------------------------------
//
// ДОКУМЕНТИРОВАННЫЙ КОНТРАКТ ШКАЛ (все числовые поля V2 лежат в [0, 1]):
//
// * `title_coverage`, `sku_coverage`, `category_coverage`,
//   `attribute_coverage`, `description_coverage` — доля значимых слов запроса,
//   найденных в соответствующем поле документа (0..1).
// * `query_coverage` = 0.45*title + 0.20*sku + 0.15*category
//                    + 0.15*attribute + 0.05*description.
//   Описание весит в 9 раз слабее заголовка: совпадение только в description
//   не приравнивается к совпадению в title/SKU. `core_coverage` — та же сумма
//   без description, нормированная на 0.95.
// * `exact_title` = 1, только если ВСЕ значимые слова есть в title;
//   `exact_sku` = 1, только если все токены модели есть в SKU;
//   `exact_entity` = доля токенов brand/model в title.
// * `phrase_proximity`, `type_match`, `attribute_match`,
//   `confirmed_characteristics`, `availability`, `diversity` — в [0, 1].
//   `relation_evidence` ограничено сверху RELATION_CAP = 0.2 и НЕ входит ни в
//   один вид coverage: связь «совместим с X» не доказывает релевантность X.
// * `bm25f` = raw/(1+raw) для неотрицательного конечного raw из retrieval;
//   `None`/нечисло/отрицание → 0.0 (ничего не выдумывается).
// * `correction_cost` = cost/(0.5+cost), где cost — сумма transform_cost
//   языкового модуля по выбранным интерпретациям. Это прокси реальных
//   правок, а не стоимость AST `QueryInterpretation::cost` (другая шкала);
//   сравнение с AST-стоимостью — V4, NOT RUN. `None` → 0.0;
//   `RankingWeights::correction_cost` отрицателен, поэтому штраф работает.
// * `purpose` = доля слов после служебного слова (`для`, `под`, `купить`,
//   `for`) в title/category/атрибутах; мягкий бонус 0.05 в `score`.
// * `diversity` приходит извне (group_id), 1.0 = нейтрально; это
//   мультипликатор итоговой оценки, а не поле контракта из 11 признаков.
//
// Итог V2: `score = diversity * (sum_i w_i * f_i + 0.05 * purpose)`,
// и ровно `0.0`, если `type_match == 0` (жёсткая непригодность).

/// Слова после служебного разделителя назначения. Зеркалит
/// `api::PURPOSE_WORDS` (изолированная копия: api.rs в этой задаче не меняется).
const PURPOSE_WORDS: &[&str] = &["для", "под", "купить", "for"];

/// Служебные слова, которые не являются значимыми признаками совпадения.
const STOPWORDS: &[&str] = &[
    "и", "в", "во", "на", "с", "со", "к", "ко", "по", "от", "до", "из", "за", "для", "под", "без",
    "не", "ни", "или", "при", "про", "это", "как", "что", "еще", "ещё", "the", "of", "and", "for",
    "with", "from", "into", "not", "no", "by", "on", "in", "a", "an", "to",
];

/// Ключи, которые не являются характеристикой товара.
const SERVICE_ATTRIBUTES: &[&str] = &[
    "available",
    "price",
    "product_type",
    "category_path",
    "group_id",
    "url",
    "picture",
];

const COVERAGE_WEIGHTS: [f32; 5] = [0.45, 0.20, 0.15, 0.15, 0.05];
const CORE_WEIGHT_SUM: f32 = 0.95; // 0.45 + 0.20 + 0.15 + 0.15
const RELATION_CAP: f32 = 0.2;
const CORRECTION_SATURATION: f32 = 0.5;
const PURPOSE_WEIGHT: f32 = 0.05;

/// Формы запроса: исходная, каноническая и уверенные альтернативы.
/// Все значимые слова берутся из трёх форм, а не только из brand/model/modifier.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryForms {
    pub raw: String,
    pub canonical: String,
    pub alternatives: Vec<String>,
}

impl QueryForms {
    pub fn new(raw: &str, canonical: &str, alternatives: &[String]) -> Self {
        Self {
            raw: raw.to_string(),
            canonical: canonical.to_string(),
            alternatives: alternatives.to_vec(),
        }
    }

    /// Сборка из языкового движка. Альтернативы ниже порога
    /// уверенности отбрасываются по общему контракту `language`.
    pub fn from_normalized(normalized: &NormalizedQuery) -> Self {
        Self {
            raw: normalized.original.clone(),
            canonical: normalized.canonical.clone(),
            alternatives: normalized
                .alternatives
                .iter()
                .filter(|item| item.confidence >= MIN_ALTERNATIVE_CONFIDENCE)
                .map(|item| item.text.clone())
                .collect(),
        }
    }
}

/// Данные, которые приходят извне Evidence-этапа. `None` означает
/// «нет данных», а не выдуманное значение.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EvidenceInputs {
    /// Сырая оценка BM25F из retrieval.
    pub bm25f: Option<f32>,
    /// Реальная накопленная стоимость выбранной интерпретации запроса
    /// (`compiler::ast::QueryInterpretation::cost`).
    pub correction_cost: Option<f32>,
    /// Diversity в [0,1] из `search_diverse_ranked`: 1 — уникальный товар,
    /// 0 — все результаты одного `group_id`. `None` — нейтрально.
    pub diversity: Option<f32>,
}

/// Минимальная цена среди интерпретаций — та же величина, которую api.rs
/// уже считает как `min_cost`, но без правки api.rs.
pub fn interpretation_cost(costs: &[f32]) -> f32 {
    let minimum = costs
        .iter()
        .copied()
        .filter(|cost| cost.is_finite())
        .fold(f32::INFINITY, f32::min);
    if minimum.is_finite() {
        minimum.max(0.0)
    } else {
        0.0
    }
}

/// Резервная оценка цены правок по выбранным интерпретациям языка,
/// если скомпилированный AST недоступен.
pub fn correction_cost_from_normalized(normalized: &NormalizedQuery) -> f32 {
    normalized
        .selected
        .iter()
        .map(|item| language::correction::transform_cost(item.transform))
        .fold(0.0f32, |sum, cost| sum + cost)
        .max(0.0)
}

/// Все признаки V2. Первые 11 проецируются на неизменный контракт
/// `EvidenceFeatures`; `exact_title`, coverage-детали, `purpose`, `diversity`
/// и `term_count` доступны только здесь.
#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceFeaturesV2 {
    pub exact_sku: f32,
    pub exact_entity: f32,
    pub exact_title: f32,
    pub bm25f: f32,
    pub query_coverage: f32,
    pub core_coverage: f32,
    pub title_coverage: f32,
    pub sku_coverage: f32,
    pub category_coverage: f32,
    pub attribute_coverage: f32,
    pub description_coverage: f32,
    pub phrase_proximity: f32,
    pub type_match: f32,
    pub attribute_match: f32,
    pub confirmed_characteristics: f32,
    pub relation_evidence: f32,
    pub purpose: f32,
    pub correction_cost: f32,
    pub behavioral: f32,
    pub availability: f32,
    pub diversity: f32,
    pub term_count: usize,
}

impl EvidenceFeaturesV2 {
    /// Проекция на 11-полевой контракт (порядок = `EvidenceFeatures::NAMES`).
    pub fn to_v1(&self) -> EvidenceFeatures {
        EvidenceFeatures {
            exact_sku: self.exact_sku,
            exact_entity: self.exact_entity,
            bm25f: self.bm25f,
            query_coverage: self.query_coverage,
            phrase_proximity: self.phrase_proximity,
            type_match: self.type_match,
            attribute_match: self.attribute_match,
            relation_evidence: self.relation_evidence,
            correction_cost: self.correction_cost,
            behavioral: self.behavioral,
            availability: self.availability,
        }
    }

    pub fn as_slice(&self) -> [f32; 11] {
        self.to_v1().as_slice()
    }

    /// `score = diversity * (sum_i w_i * f_i + 0.05 * purpose)`.
    /// Жёсткая непригодность даёт ровно 0.0.
    pub fn score(&self, weights: &RankingWeights) -> f32 {
        if self.type_match <= 0.0 || !self.diversity.is_finite() {
            return 0.0;
        }
        let features = self.as_slice();
        let weight_values = weights.as_slice();
        let mut total = 0.0f32;
        for index in 0..11 {
            total += weight_values[index] * features[index];
        }
        total += PURPOSE_WEIGHT * self.purpose;
        let score = total * self.diversity;
        if score.is_finite() {
            score
        } else {
            0.0
        }
    }
}

fn is_price_like(token: &str) -> bool {
    let digits = token.trim_end_matches(['к', 'k']);
    !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit())
}

fn is_significant(token: &str, exclusions: &[String]) -> bool {
    if token.chars().count() < 2 || is_price_like(token) {
        return false;
    }
    if STOPWORDS.contains(&token) || PURPOSE_WORDS.contains(&token) {
        return false;
    }
    !exclusions.iter().any(|excluded| {
        words(excluded)
            .iter()
            .any(|word| word == token || token.contains(word.as_str()))
    })
}

/// Все значимые слова исходной и нормализованной формы. `IntentResolution`
/// добавляет бренд/модель/характеристики, но НЕ является единственным
/// источником слов. Альтернативы (`cthdth`, `вудд`) остаются в `QueryForms`
/// для объяснения, но не раздувают coverage: это варианты раскладки, а не
/// новые слова запроса.
fn significant_terms(forms: &QueryForms, intent: &IntentResolution) -> Vec<String> {
    let mut terms = Vec::new();
    for source in [&forms.raw, &forms.canonical] {
        for token in words(source) {
            if is_significant(&token, &intent.exclusions) {
                add_unique(&mut terms, &[token]);
            }
        }
    }
    let mut intent_words = Vec::new();
    if let Some(brand) = &intent.brand {
        add_unique(&mut intent_words, &words(brand));
    }
    if let Some(model) = &intent.model {
        add_unique(&mut intent_words, &words(model));
    }
    for modifier in &intent.modifiers {
        add_unique(&mut intent_words, &words(modifier));
    }
    for token in intent_words {
        if is_significant(&token, &intent.exclusions) {
            add_unique(&mut terms, &[token]);
        }
    }
    terms
}

fn attribute_terms(doc: &Document) -> Vec<String> {
    let mut stream = Vec::new();
    for (key, value) in &doc.attributes {
        let folded_key = fold(key);
        if RELATION_ATTRIBUTES.contains(&folded_key.as_str())
            || SERVICE_ATTRIBUTES.contains(&folded_key.as_str())
        {
            continue;
        }
        add_unique(&mut stream, &words(key));
        match value {
            AttributeValue::Text(text) => add_unique(&mut stream, &words(text)),
            AttributeValue::Number { value, unit } => {
                add_unique(&mut stream, &words(&format!("{value} {unit}")));
            }
        }
    }
    stream
}

/// Подтверждённая характеристика: только обычные атрибуты товара.
/// В отличие от legacy `attribute_match`, relation-атрибуты здесь не
/// подтверждают совпадение характеристик.
fn confirmed_characteristics(doc: &Document, modifiers: &[String]) -> f32 {
    if modifiers.is_empty() {
        return 0.0;
    }
    let stream = attribute_terms(doc);
    let matched = modifiers
        .iter()
        .filter(|modifier| contains_token(&stream, modifier))
        .count();
    matched as f32 / modifiers.len() as f32
}

fn field_coverage(terms: &[String], field: &[String]) -> f32 {
    if terms.is_empty() {
        return 0.0;
    }
    terms
        .iter()
        .filter(|term| contains_token(field, term))
        .count() as f32
        / terms.len() as f32
}

fn weighted(parts: [f32; 5]) -> f32 {
    let mut total = 0.0f32;
    for (weight, part) in COVERAGE_WEIGHTS.into_iter().zip(parts) {
        total += weight * part;
    }
    total
}

fn purpose_terms(raw: &str) -> Vec<String> {
    let tokens = words(raw);
    let Some(position) = tokens
        .iter()
        .position(|token| PURPOSE_WORDS.contains(&token.as_str()))
    else {
        return Vec::new();
    };
    tokens[position + 1..].to_vec()
}

/// Мягкое сравнение назначения: `центра` совпадает с `центр`.
/// Применяется только к purpose — coverage остаётся строгим.
fn purpose_match(field: &[String], term: &str) -> bool {
    field.iter().any(|token| {
        token.as_str() == term
            || (term.chars().count() >= 4
                && token.chars().count() >= 4
                && (token.starts_with(term) || term.starts_with(token.as_str())))
    })
}

fn purpose_signal(doc: &Document, terms: &[String]) -> f32 {
    if terms.is_empty() {
        return 0.0;
    }
    let mut field = words(&doc.title);
    add_unique(&mut field, &words(&doc.category));
    add_unique(&mut field, &attribute_terms(doc));
    terms
        .iter()
        .filter(|term| purpose_match(&field, term))
        .count() as f32
        / terms.len() as f32
}

fn saturating(value: Option<f32>, half_point: f32) -> f32 {
    let Some(value) = value else {
        return 0.0;
    };
    if !value.is_finite() || value <= 0.0 {
        return 0.0;
    }
    value / (half_point + value)
}

fn unit(value: Option<f32>, default: f32) -> f32 {
    match value {
        Some(value) if value.is_finite() => value.clamp(0.0, 1.0),
        _ => default,
    }
}

/// V2: все significant-слова запроса, раздельные поля, реальные внешние
/// сигналы. См. контракт шкал в начале файла.
pub fn evidence_features_v2(
    query_intent: &IntentResolution,
    forms: &QueryForms,
    doc: &Document,
    inputs: &EvidenceInputs,
) -> EvidenceFeaturesV2 {
    let terms = significant_terms(forms, query_intent);
    let title = words(&doc.title);
    let sku = words(&doc.sku);
    let category = words(&doc.category);
    let mut category_field = category.clone();
    for (key, value) in &doc.attributes {
        let folded_key = fold(key);
        if folded_key == "category_path" || folded_key == "product_type" {
            match value {
                AttributeValue::Text(text) => add_unique(&mut category_field, &words(text)),
                AttributeValue::Number { value, unit } => {
                    add_unique(&mut category_field, &words(&format!("{value} {unit}")))
                }
            }
        }
    }
    let attributes = attribute_terms(doc);
    let description = words(&doc.description);

    let title_coverage = field_coverage(&terms, &title);
    let sku_coverage = field_coverage(&terms, &sku);
    let category_coverage = field_coverage(&terms, &category_field);
    let attribute_coverage = field_coverage(&terms, &attributes);
    let description_coverage = field_coverage(&terms, &description);
    let parts = [
        title_coverage,
        sku_coverage,
        category_coverage,
        attribute_coverage,
        description_coverage,
    ];
    let query_coverage = weighted(parts);
    let core_coverage = (COVERAGE_WEIGHTS[0] * parts[0]
        + COVERAGE_WEIGHTS[1] * parts[1]
        + COVERAGE_WEIGHTS[2] * parts[2]
        + COVERAGE_WEIGHTS[3] * parts[3])
        / CORE_WEIGHT_SUM;

    let all_terms_present = |field: &[String]| {
        !terms.is_empty() && terms.iter().all(|term| contains_token(field, term))
    };
    let exact_title = if all_terms_present(&title) { 1.0 } else { 0.0 };

    let entity_tokens: Vec<String> = terms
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
    let exact_sku = if model_tokens.is_empty() {
        0.0
    } else if model_tokens.iter().all(|token| sku.contains(token)) {
        1.0
    } else {
        0.0
    };

    let mut purpose = Vec::new();
    for token in purpose_terms(&forms.raw) {
        if is_significant(&token, &query_intent.exclusions) {
            add_unique(&mut purpose, &[token]);
        }
    }
    let purpose_signal = purpose_signal(doc, &purpose);
    let confirmed = confirmed_characteristics(doc, &query_intent.modifiers);

    EvidenceFeaturesV2 {
        exact_sku,
        exact_entity,
        exact_title,
        bm25f: saturating(inputs.bm25f, 1.0),
        query_coverage,
        core_coverage: core_coverage.clamp(0.0, 1.0),
        title_coverage,
        sku_coverage,
        category_coverage,
        attribute_coverage,
        description_coverage,
        phrase_proximity: proximity(&title, &model_tokens),
        type_match: type_match_features(query_intent, doc),
        attribute_match: confirmed,
        confirmed_characteristics: confirmed,
        relation_evidence: (relation_evidence(doc, &terms) * RELATION_CAP).min(1.0),
        purpose: purpose_signal,
        correction_cost: saturating(inputs.correction_cost, CORRECTION_SATURATION),
        behavioral: 0.0,
        availability: availability(doc),
        diversity: unit(inputs.diversity, 1.0),
        term_count: terms.len(),
    }
}

/// Legacy-обёртка: прежняя сигнатура и прежняя семантика V1.
/// Для нового кода используется `evidence_features_v2`.
pub fn evidence_features(query_intent: &IntentResolution, doc: &Document) -> EvidenceFeatures {
    evidence_features_legacy(query_intent, doc)
}
