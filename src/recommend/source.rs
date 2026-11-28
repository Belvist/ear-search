//! Проверяемые связи каталога и рекомендации на их основе.
//!
//! Источник истины — только явные атрибуты документа из [`Document::attributes`]:
//! `alternative_to`, `compatible_with`, `component_of`, `hosts`, `oldprice` и
//! численные характеристики. Совпадение слов, общая категория, соседство в
//! выдаче и совместная встречаемость связей **не порождают**. `oldprice` не
//! указывает на другой документ и поэтому используется только как явное
//! доказательство в тексте связи; скидка никогда не вычисляется.

use crate::document::{AttributeValue, Document};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Дата фида из манифеста; используется, если документ не сообщает свою дату.
pub const FEED_VERIFIED_ON: &str = "2026-11-25";

/// Вид проверенной связи. Порядок объявления фиксирует детерминированный вывод.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RelationKind {
    Alternative,
    Compatible,
    Component,
    Upsell,
    CrossSell,
}

impl RelationKind {
    /// Стабильный ранг для сортировки без требования `Ord` в публичном API.
    fn rank(self) -> u8 {
        match self {
            RelationKind::Alternative => 0,
            RelationKind::Compatible => 1,
            RelationKind::Component => 2,
            RelationKind::Upsell => 3,
            RelationKind::CrossSell => 4,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            RelationKind::Alternative => "alternative",
            RelationKind::Compatible => "compatible",
            RelationKind::Component => "component",
            RelationKind::Upsell => "upsell",
            RelationKind::CrossSell => "cross_sell",
        }
    }
}

/// Связь, у которой есть документ-источник, документ-цель и явное доказательство.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedRelation {
    pub source_doc: u64,
    pub target_doc: u64,
    pub kind: RelationKind,
    /// Имя атрибута документа с префиксом его id, например `42:compatible_with`.
    pub provenance: String,
    /// Дата проверки из документа или дата фида из манифеста.
    pub verified_on: String,
    /// Текст доказательства только с значениями из каталога.
    pub evidence: String,
}

/// Компактный результат рекомендательной подсистемы.
#[derive(Clone, Debug, PartialEq)]
pub struct RecommendationLite {
    pub doc_id: u64,
    pub kind: RelationKind,
    pub reason: String,
    pub confidence: f32,
}

/// Нормализация имени атрибута: алфавитно-цифровые символы в нижнем регистре,
/// `ё` приравнивается к `е`.
fn attr_key(name: &str) -> String {
    name.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| match ch {
            'ё' | 'Ё' => "е".chars().collect::<Vec<_>>(),
            other => other.to_lowercase().collect::<Vec<_>>(),
        })
        .collect()
}

fn folded_name(value: &str) -> String {
    attr_key(value)
}

/// Явные атрибуты связей. `hosts` — containment, поэтому это `Component`.
const RELATION_ATTRS: &[(&str, RelationKind)] = &[
    ("alternative_to", RelationKind::Alternative),
    ("compatible_with", RelationKind::Compatible),
    ("component_of", RelationKind::Component),
    ("hosts", RelationKind::Component),
];

/// Ключи, задающие дату проверки внутри документа.
const DATE_KEYS: &[&str] = &[
    "verified_on",
    "verified_at",
    "verification_date",
    "updated_at",
    "feed_date",
    "date",
    "дата",
];

/// Ключи текущей цены. `oldprice` сюда не входит: это прошлая цена.
fn is_price_key(name: &str) -> bool {
    let key = attr_key(name);
    // `oldprice` — архивная цена, а не текущая; её нельзя подменять ценой.
    if key == "oldprice" || key.ends_with("oldprice") {
        return false;
    }
    matches!(
        key.as_str(),
        "price" | "цена" | "cost" | "стоимость" | "rub"
    ) || key.ends_with("price")
        || key.starts_with("price")
}

fn is_relation_key(name: &str) -> bool {
    let key = attr_key(name);
    RELATION_ATTRS
        .iter()
        .any(|(candidate, _)| attr_key(candidate) == key)
        || key.ends_with("oldprice")
        || DATE_KEYS.iter().any(|candidate| attr_key(candidate) == key)
}

fn text_of(value: &AttributeValue) -> Option<&str> {
    match value {
        AttributeValue::Text(text) if !text.trim().is_empty() => Some(text.trim()),
        _ => None,
    }
}

/// Число с необязательной единицей измерения из текстового атрибута.
fn number_of(value: &AttributeValue) -> Option<(f64, &str)> {
    match value {
        AttributeValue::Number { value, unit } if value.is_finite() => Some((*value, unit)),
        AttributeValue::Text(text) => {
            let text = text.trim();
            let mut end = 0usize;
            for (index, ch) in text.char_indices() {
                if ch.is_ascii_digit() || ch == '.' || ch == ',' {
                    end = index + ch.len_utf8();
                } else {
                    break;
                }
            }
            if end == 0 {
                return None;
            }
            let number = text[..end].replace(',', ".").parse::<f64>().ok()?;
            if number.is_finite() {
                Some((number, text[end..].trim()))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn unit_eq(left: &str, right: &str) -> bool {
    attr_key(left) == attr_key(right)
}

/// Дата проверки: явный атрибут документа или дата фида из манифеста.
fn verified_on_of(document: &Document) -> String {
    let mut best: Option<(String, String)> = None;
    for (key, value) in &document.attributes {
        let normalized = attr_key(key);
        if !DATE_KEYS
            .iter()
            .any(|candidate| attr_key(candidate) == normalized)
        {
            continue;
        }
        if let Some(text) = text_of(value) {
            if best
                .as_ref()
                .is_none_or(|(best_key, _)| normalized < *best_key)
            {
                best = Some((normalized, text.to_string()));
            }
        }
    }
    best.map(|(_, value)| value)
        .unwrap_or_else(|| FEED_VERIFIED_ON.to_string())
}

fn price_of(document: &Document) -> Option<(f64, &str)> {
    document
        .attributes
        .iter()
        .filter(|(key, _)| is_price_key(key))
        .filter_map(|(key, value)| number_of(value).map(|number| (attr_key(key), number)))
        .min_by(|left, right| left.0.cmp(&right.0))
        .map(|(_, number)| number)
}

/// Численные характеристики без цены, дат, связей и `oldprice`.
/// Ключ карты — нормализованное имя, значение — число, единица и исходный ключ.
fn numeric_map(document: &Document) -> BTreeMap<String, (f64, String, String)> {
    let mut out = BTreeMap::new();
    for (key, value) in &document.attributes {
        if is_price_key(key) || is_relation_key(key) {
            continue;
        }
        let Some((number, unit)) = number_of(value) else {
            continue;
        };
        use std::collections::btree_map::Entry;
        match out.entry(attr_key(key)) {
            Entry::Vacant(slot) => {
                slot.insert((number, unit.to_string(), key.clone()));
            }
            Entry::Occupied(mut slot) if key < &slot.get().2 => {
                slot.insert((number, unit.to_string(), key.clone()));
            }
            Entry::Occupied(_) => {}
        }
    }
    out
}

fn category_key(document: &Document) -> String {
    folded_name(document.category.trim())
}

/// Разрешение явного значения атрибута связи в идентификатор документа каталога.
/// Допускается числовой id, название или SKU — всё это явно записано в атрибуте.
struct CatalogueIndex {
    by_id: BTreeSet<u64>,
    by_name: BTreeMap<String, u64>,
}

impl CatalogueIndex {
    fn new(documents: &[Document]) -> Self {
        let mut by_id = BTreeSet::new();
        let mut by_name = BTreeMap::new();
        for document in documents {
            by_id.insert(document.id);
            for name in [document.title.trim(), document.sku.trim()] {
                if !name.is_empty() {
                    by_name.entry(folded_name(name)).or_insert(document.id);
                }
            }
        }
        Self { by_id, by_name }
    }

    fn resolve(&self, token: &str) -> Option<u64> {
        let token = token.trim();
        if token.is_empty() {
            return None;
        }
        if let Ok(id) = token.parse::<u64>() {
            return self.by_id.contains(&id).then_some(id);
        }
        self.by_name.get(&folded_name(token)).copied()
    }
}

fn relation_targets(value: &AttributeValue) -> Vec<String> {
    match value {
        AttributeValue::Text(text) => text
            .split([',', ';', '|'])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect(),
        AttributeValue::Number { value, .. } if value.fract() == 0.0 && *value >= 0.0 => {
            vec![format!("{}", *value as u64)]
        }
        _ => Vec::new(),
    }
}

fn insert_relation(
    out: &mut BTreeMap<(u64, u8, u64), VerifiedRelation>,
    relation: VerifiedRelation,
) {
    let key = (
        relation.source_doc,
        relation.kind.rank(),
        relation.target_doc,
    );
    let replace = match out.get(&key) {
        Some(existing) => {
            (&relation.provenance, &relation.evidence) < (&existing.provenance, &existing.evidence)
        }
        None => true,
    };
    if replace {
        out.insert(key, relation);
    }
}

/// Явные связи из атрибутов документа. Каждая пара группируется по
/// `(источник, вид, цель)`; при коллизии побеждает лексикографически меньшее
/// доказательство.
fn explicit_relations(
    documents: &[Document],
    index: &CatalogueIndex,
    out: &mut BTreeMap<(u64, u8, u64), VerifiedRelation>,
) {
    for document in documents {
        let verified_on = verified_on_of(document);
        for (key, value) in &document.attributes {
            let normalized = attr_key(key);
            let Some((_, kind)) = RELATION_ATTRS
                .iter()
                .find(|(candidate, _)| attr_key(candidate) == normalized)
            else {
                continue;
            };
            for target in relation_targets(value) {
                let Some(target_doc) = index.resolve(&target) else {
                    continue;
                };
                if target_doc == document.id {
                    continue;
                }
                let evidence = format!("{key}={target} (doc {target_doc})");
                insert_relation(
                    out,
                    VerifiedRelation {
                        source_doc: document.id,
                        target_doc,
                        kind: *kind,
                        provenance: format!("{}:{}", document.id, key),
                        verified_on: verified_on.clone(),
                        evidence,
                    },
                );
            }
        }
    }
}

/// Доказательство численного превосходства: та же категория, все сравнимые
/// численные атрибуты присутствуют, нет ухудшений, есть улучшение, а цена
/// кандидата не ниже цены якоря. Отсутствие явной цены исключает доказательство.
fn upsell_evidence(anchor: &Document, candidate: &Document) -> Option<(String, String, String)> {
    let anchor_category = category_key(anchor);
    if anchor_category.is_empty() || anchor_category != category_key(candidate) {
        return None;
    }
    let (candidate_price, candidate_unit) = price_of(candidate)?;
    let (anchor_price, anchor_unit) = price_of(anchor)?;
    if !unit_eq(candidate_unit, anchor_unit) || candidate_price < anchor_price {
        return None;
    }

    let anchor_numeric = numeric_map(anchor);
    let candidate_numeric = numeric_map(candidate);
    if anchor_numeric.is_empty() {
        return None;
    }
    let mut better = BTreeSet::new();
    for (key, (anchor_value, anchor_unit, _)) in &anchor_numeric {
        let (candidate_value, candidate_unit, _) = candidate_numeric.get(key)?;
        if !unit_eq(anchor_unit, candidate_unit) {
            return None;
        }
        match candidate_value.total_cmp(anchor_value) {
            Ordering::Less => return None,
            Ordering::Greater => {
                better.insert(key.clone());
            }
            Ordering::Equal => {}
        }
    }
    if better.is_empty() {
        return None;
    }

    let first = better.iter().next().expect("better is not empty");
    let provenance = format!("{}:{}", candidate.id, candidate_numeric[first].2);
    let improvements = better
        .iter()
        .map(|key| {
            format!(
                "{}:{}>{}",
                candidate_numeric[key].2, candidate_numeric[key].0, anchor_numeric[key].0
            )
        })
        .collect::<Vec<_>>()
        .join(";");
    let mut evidence = format!(
        "numeric:better={improvements} price={candidate_price}>={anchor_price} {candidate_unit}"
    );
    // Оглашаем только явно присутствующую в каталоге старую цену; скидку не считаем.
    for (key, value) in &candidate.attributes {
        if attr_key(key) == "oldprice" {
            if let Some((old_price, old_unit)) = number_of(value) {
                evidence.push_str(&format!(" oldprice={old_price} {old_unit}"));
            }
        }
    }
    Some((provenance, verified_on_of(candidate), evidence))
}

/// Группирует документы по категории и набору численных ключей: пары с
/// разными наборами не могут быть доказательством по правилу выше.
fn numeric_groups(documents: &[Document]) -> BTreeMap<(String, String), Vec<usize>> {
    let mut groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (index, document) in documents.iter().enumerate() {
        if price_of(document).is_none() {
            continue;
        }
        let signature = numeric_map(document)
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(",");
        if signature.is_empty() {
            continue;
        }
        groups
            .entry((category_key(document), signature))
            .or_default()
            .push(index);
    }
    groups
}

fn upsell_relations(documents: &[Document], out: &mut BTreeMap<(u64, u8, u64), VerifiedRelation>) {
    for indexes in numeric_groups(documents).into_values() {
        for &anchor_index in &indexes {
            for &candidate_index in &indexes {
                if anchor_index == candidate_index {
                    continue;
                }
                let anchor = &documents[anchor_index];
                let candidate = &documents[candidate_index];
                let Some((provenance, verified_on, evidence)) = upsell_evidence(anchor, candidate)
                else {
                    continue;
                };
                insert_relation(
                    out,
                    VerifiedRelation {
                        source_doc: anchor.id,
                        target_doc: candidate.id,
                        kind: RelationKind::Upsell,
                        provenance,
                        verified_on,
                        evidence,
                    },
                );
            }
        }
    }
}

/// Строит проверенные связи каталога. Результат детерминирован и не зависит
/// от порядка `documents` и атрибутов внутри документа.
pub fn build_verified_relations(documents: &[Document]) -> Vec<VerifiedRelation> {
    let index = CatalogueIndex::new(documents);
    let mut out = BTreeMap::new();
    explicit_relations(documents, &index, &mut out);
    upsell_relations(documents, &mut out);
    out.into_values().collect()
}

fn evidence_count(evidence: &str) -> usize {
    let Some(rest) = evidence.split_once("better=").map(|(_, rest)| rest) else {
        return 1;
    };
    let list = rest.split(' ').next().unwrap_or_default();
    list.split(';')
        .filter(|part| !part.is_empty())
        .count()
        .max(1)
}

/// Рекомендации для документа-якоря только из переданных проверенных связей.
/// `Compatible` — симметричное явное утверждение, поэтому учитываются оба
/// направления; остальные виды — только исходящие от якоря.
pub fn recommend_for(
    anchor: &Document,
    catalogue: &[Document],
    relations: &[VerifiedRelation],
    limit: usize,
) -> Vec<RecommendationLite> {
    if limit == 0 {
        return Vec::new();
    }
    let by_id: BTreeMap<u64, &Document> = catalogue.iter().map(|doc| (doc.id, doc)).collect();
    let mut best: BTreeMap<(u8, u64), RecommendationLite> = BTreeMap::new();

    for relation in relations {
        // Внешний вызов мог передать связь без доказательства: такая связь
        // проверенной не является и в рекомендации не попадает.
        if relation.provenance.trim().is_empty()
            || relation.verified_on.trim().is_empty()
            || relation.evidence.trim().is_empty()
        {
            continue;
        }
        let incoming_compatible =
            relation.kind == RelationKind::Compatible && relation.target_doc == anchor.id;
        if relation.source_doc != anchor.id && !incoming_compatible {
            continue;
        }
        let other_id = if relation.source_doc == anchor.id {
            relation.target_doc
        } else {
            relation.source_doc
        };
        if other_id == anchor.id {
            continue;
        }
        if !by_id.contains_key(&other_id) {
            continue;
        }

        let kind = match relation.kind {
            RelationKind::Compatible => RelationKind::CrossSell,
            other => other,
        };
        let confidence = if relation.kind == RelationKind::Upsell {
            (0.5 + 0.05 * evidence_count(&relation.evidence) as f32).min(0.95)
        } else {
            0.9
        };
        if !confidence.is_finite() || confidence <= 0.0 {
            continue;
        }
        let reason = format!(
            "relation:{} provenance={} verified_on={} evidence={}",
            kind.as_str(),
            relation.provenance,
            relation.verified_on,
            relation.evidence
        );
        let candidate = RecommendationLite {
            doc_id: other_id,
            kind,
            reason,
            confidence,
        };
        let key = (kind.rank(), other_id);
        let replace = match best.get(&key) {
            Some(existing) => {
                candidate.confidence.total_cmp(&existing.confidence) == Ordering::Greater
                    || (candidate.confidence.total_cmp(&existing.confidence) == Ordering::Equal
                        && candidate.reason < existing.reason)
            }
            None => true,
        };
        if replace {
            best.insert(key, candidate);
        }
    }

    let mut out: Vec<RecommendationLite> = best.into_values().collect();
    out.sort_by(|left, right| {
        left.kind
            .rank()
            .cmp(&right.kind.rank())
            .then_with(|| right.confidence.total_cmp(&left.confidence))
            .then_with(|| left.doc_id.cmp(&right.doc_id))
            .then_with(|| left.reason.cmp(&right.reason))
    });
    out.truncate(limit);
    out
}

// ---------------------------------------------------------------------------
// Канал альтернатив: структурированные причины ослабления ограничений.
// Отрицания, исключения и прямо запрещённые условия не ослабляются никогда.
// ---------------------------------------------------------------------------

/// Минимальное число точных совпадений; ниже него сообщается о нехватке.
pub const MIN_EXACT_MATCHES: usize = 4;

/// Ключи ограничений, которые запрещено ослаблять.
pub const NON_RELAXABLE_CONSTRAINTS: &[&str] = &[
    "exclusion",
    "exclusions",
    "exclude",
    "excluded",
    "negation",
    "negations",
    "not",
    "forbidden",
    "deny",
    "denied",
    "without",
    "исключение",
    "исключения",
    "без",
    "запрет",
    "запрещено",
];

fn is_non_relaxable(key: &str) -> bool {
    NON_RELAXABLE_CONSTRAINTS.iter().any(|candidate| {
        let needle = attr_key(candidate);
        // `not`/`без` проверяются точно, чтобы `notebook` не стал запретом.
        if needle == "not" || needle == "без" {
            key == needle
        } else {
            key.contains(&needle)
        }
    })
}

fn plain_number(text: &str) -> Option<f64> {
    let value = text.trim().replace(',', ".").parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

/// Структурированная причина, по которой кандидат не прошёл точный фильтр.
#[derive(Clone, Debug, PartialEq)]
pub enum RelaxReason {
    OverBudget {
        requested_max: f64,
        actual: f64,
    },
    DifferentManufacturer {
        requested: String,
        actual: String,
    },
    DifferentMemoryType {
        requested: String,
        actual: String,
    },
    DifferentConfiguration {
        constraint: String,
        requested: String,
        actual: String,
    },
}

impl RelaxReason {
    /// Стабильный код для JSON/логов.
    pub fn code(&self) -> &'static str {
        match self {
            Self::OverBudget { .. } => "over_budget",
            Self::DifferentManufacturer { .. } => "different_manufacturer",
            Self::DifferentMemoryType { .. } => "different_memory_type",
            Self::DifferentConfiguration { .. } => "different_configuration",
        }
    }

    /// Человекочитаемое описание с фактическими значениями из запроса и товара.
    pub fn describe(&self) -> String {
        match self {
            Self::OverBudget {
                requested_max,
                actual,
            } => format!("over budget: requested_max={requested_max} actual={actual}"),
            Self::DifferentManufacturer { requested, actual } => {
                format!("manufacturer: requested={requested} actual={actual}")
            }
            Self::DifferentMemoryType { requested, actual } => {
                format!("memory type: requested={requested} actual={actual}")
            }
            Self::DifferentConfiguration {
                constraint,
                requested,
                actual,
            } => format!("configuration {constraint}: requested={requested} actual={actual}"),
        }
    }
}

/// Одно сравнение запроса с кандидатом. `requested`/`actual` — значения из
/// разобранного запроса и атрибутов товара, без выдуманных подстановок.
#[derive(Clone, Debug, PartialEq)]
pub struct RelaxationAttempt {
    pub constraint: String,
    pub requested: String,
    pub actual: String,
}

impl RelaxationAttempt {
    pub fn new(
        constraint: impl Into<String>,
        requested: impl Into<String>,
        actual: impl Into<String>,
    ) -> Self {
        Self {
            constraint: constraint.into(),
            requested: requested.into(),
            actual: actual.into(),
        }
    }

    /// Возвращает причину только для известного ослабляемого измерения.
    /// Для отрицаний, исключений и запретов возвращает `None`.
    pub fn classify(&self) -> Option<RelaxReason> {
        let key = attr_key(&self.constraint);
        if is_non_relaxable(&key) {
            return None;
        }
        let requested = self.requested.trim().to_string();
        let actual = self.actual.trim().to_string();
        if key.contains("price") || key.contains("budget") || key.contains("цена") {
            let requested_max = plain_number(&requested)?;
            let value = plain_number(&actual)?;
            return (value > requested_max).then_some(RelaxReason::OverBudget {
                requested_max,
                actual: value,
            });
        }
        // Артикул — это конфигурация, а не производитель, хотя ключ содержит `vendor`.
        if key.contains("sku") || key.contains("vendorcode") || key.contains("артикул") {
            return Some(RelaxReason::DifferentConfiguration {
                constraint: key,
                requested,
                actual,
            });
        }
        if key.contains("manufacturer")
            || key.contains("brand")
            || key.contains("vendor")
            || key.contains("производител")
        {
            return Some(RelaxReason::DifferentManufacturer { requested, actual });
        }
        if key.contains("memorytype") || key.contains("ddr") || key.contains("типпамяти") {
            return Some(RelaxReason::DifferentMemoryType { requested, actual });
        }
        if key.contains("memory")
            || key.contains("model")
            || key.contains("config")
            || key.contains("памят")
            || key.contains("модел")
            || key.contains("объем")
        {
            return Some(RelaxReason::DifferentConfiguration {
                constraint: key,
                requested,
                actual,
            });
        }
        None
    }
}

/// Кандидат, попавший в выдачу только после ослабления ограничений.
#[derive(Clone, Debug, PartialEq)]
pub struct Alternative {
    pub doc_id: u64,
    pub reasons: Vec<RelaxReason>,
}

/// Факт нехватки точных совпадений.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExactMatchShortfall {
    pub minimum: usize,
    pub actual: usize,
}

impl ExactMatchShortfall {
    pub fn is_short(&self) -> bool {
        self.actual < self.minimum
    }

    pub fn describe(&self) -> String {
        format!("exact_matches={} < minimum={}", self.actual, self.minimum)
    }
}

pub fn exact_match_shortfall(actual: usize) -> Option<ExactMatchShortfall> {
    (actual < MIN_EXACT_MATCHES).then_some(ExactMatchShortfall {
        minimum: MIN_EXACT_MATCHES,
        actual,
    })
}

/// Три независимых канала ответа: точные совпадения, reasoned alternatives и
/// общее число уникальных товаров. Каналы не смешиваются.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AlternativesChannel {
    pub exact_matches: Vec<u64>,
    pub alternatives: Vec<Alternative>,
    pub total_matches: usize,
}

impl AlternativesChannel {
    pub fn new(exact_matches: Vec<u64>, alternatives: Vec<Alternative>) -> Self {
        let mut exact = Vec::new();
        for id in exact_matches {
            if !exact.contains(&id) {
                exact.push(id);
            }
        }
        let mut merged: Vec<Alternative> = Vec::new();
        let mut candidates = alternatives;
        candidates.retain(|item| !item.reasons.is_empty() && !exact.contains(&item.doc_id));
        candidates.sort_by_key(|item| item.doc_id);
        for item in candidates {
            match merged
                .iter_mut()
                .find(|existing| existing.doc_id == item.doc_id)
            {
                Some(existing) => {
                    for reason in item.reasons {
                        if !existing.reasons.contains(&reason) {
                            existing.reasons.push(reason);
                        }
                    }
                }
                None => merged.push(item),
            }
        }
        for item in &mut merged {
            item.reasons.sort_by(|left, right| {
                left.code()
                    .cmp(right.code())
                    .then_with(|| left.describe().cmp(&right.describe()))
            });
        }
        let total_matches = exact.len() + merged.len();
        Self {
            exact_matches: exact,
            alternatives: merged,
            total_matches,
        }
    }

    pub fn shortfall(&self) -> Option<ExactMatchShortfall> {
        exact_match_shortfall(self.exact_matches.len())
    }
}

// ---------------------------------------------------------------------------
// Проверенные демонстрационные связи реальных товаров Softline.
// ---------------------------------------------------------------------------

/// Вид связи в демонстрационном наборе. Порядок объявления фиксирует вывод.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DemoRelationKind {
    FunctionalAlternative,
    SimilarItem,
    UpgradedConfiguration,
    VerifiedCompatibleAccessory,
}

impl DemoRelationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FunctionalAlternative => "functional_alternative",
            Self::SimilarItem => "similar_item",
            Self::UpgradedConfiguration => "upgraded_configuration",
            Self::VerifiedCompatibleAccessory => "verified_compatible_accessory",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "functional_alternative" => Some(Self::FunctionalAlternative),
            "similar_item" => Some(Self::SimilarItem),
            "upgraded_configuration" => Some(Self::UpgradedConfiguration),
            "verified_compatible_accessory" => Some(Self::VerifiedCompatibleAccessory),
            _ => None,
        }
    }

    /// Приведение к виду связи existing recommendation engine.
    pub fn engine_kind(self) -> RelationKind {
        match self {
            Self::FunctionalAlternative | Self::SimilarItem => RelationKind::Alternative,
            Self::UpgradedConfiguration => RelationKind::Upsell,
            Self::VerifiedCompatibleAccessory => RelationKind::Compatible,
        }
    }
}

/// Одна строка `datasets/verified-relations.jsonl`.
#[derive(Clone, Debug, PartialEq)]
pub struct DemoRelation {
    pub source_offer_id: String,
    pub source_title: String,
    pub recommended_offer_id: String,
    pub recommended_title: String,
    pub kind: DemoRelationKind,
    /// Отношение проверено по указанным атрибутам фида.
    pub verified: bool,
    /// Взаимная совместимость аксессуара прямо доказана фидом.
    pub compatibility_verified: bool,
    pub source_url: String,
    pub target_url: String,
    pub verified_on: String,
    pub confirming_attributes: Vec<String>,
    pub explanation: String,
    /// Причина, по которой совместимость не утверждается (NOT VERIFIED).
    pub note: Option<String>,
}

/// Ошибка загрузки или валидации демонстрационных связей.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DemoRelationError {
    /// Номер строки JSONL; 0 — ошибка уже разобранной структуры.
    pub line: usize,
    pub detail: String,
}

impl std::fmt::Display for DemoRelationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line == 0 {
            write!(formatter, "{}", self.detail)
        } else {
            write!(formatter, "line {}: {}", self.line, self.detail)
        }
    }
}

impl std::error::Error for DemoRelationError {}

#[derive(Clone, Debug, PartialEq)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

/// Минимальный разборщик JSON на `std`: внешних зависимостей в ядре нет.
struct JsonReader<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> JsonReader<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, pos: 0 }
    }

    fn peek(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
    }

    fn expect(&mut self, expected: char) -> Result<(), String> {
        self.skip_ws();
        if self.bump() == Some(expected) {
            Ok(())
        } else {
            Err(format!("expected '{expected}'"))
        }
    }

    fn value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        match self.peek() {
            Some('"') => Ok(JsonValue::Str(self.string()?)),
            Some('{') => self.object(),
            Some('[') => self.array(),
            Some('t') => self.literal("true", JsonValue::Bool(true)),
            Some('f') => self.literal("false", JsonValue::Bool(false)),
            Some('n') => self.literal("null", JsonValue::Null),
            Some(ch) if ch == '-' || ch.is_ascii_digit() => self.number(),
            _ => Err("unexpected or missing JSON value".to_string()),
        }
    }

    fn literal(&mut self, word: &str, value: JsonValue) -> Result<JsonValue, String> {
        if self.text[self.pos..].starts_with(word) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(format!("expected {word}"))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('"') => return Ok(out),
                Some('\\') => match self.bump() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('b') => out.push('\u{0008}'),
                    Some('f') => out.push('\u{000c}'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('u') => {
                        let mut code = 0u32;
                        for _ in 0..4 {
                            let ch = self.bump().ok_or("short unicode escape")?;
                            code = code * 16 + ch.to_digit(16).ok_or("bad unicode escape")?;
                        }
                        let ch = char::from_u32(code).ok_or("unsupported unicode escape")?;
                        out.push(ch);
                    }
                    _ => return Err("bad string escape".to_string()),
                },
                Some(ch) => out.push(ch),
                None => return Err("unterminated string".to_string()),
            }
        }
    }

    fn number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|ch| ch.is_ascii_digit() || matches!(ch, '-' | '+' | '.' | 'e' | 'E'))
        {
            self.bump();
        }
        self.text[start..self.pos]
            .parse::<f64>()
            .map(JsonValue::Number)
            .map_err(|_| "bad number".to_string())
    }

    fn array(&mut self) -> Result<JsonValue, String> {
        self.expect('[')?;
        let mut out = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.bump();
            return Ok(JsonValue::Array(out));
        }
        loop {
            out.push(self.value()?);
            self.skip_ws();
            match self.bump() {
                Some(',') => {}
                Some(']') => return Ok(JsonValue::Array(out)),
                _ => return Err("expected ',' or ']'".to_string()),
            }
        }
    }

    fn object(&mut self) -> Result<JsonValue, String> {
        self.expect('{')?;
        let mut out = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(JsonValue::Object(out));
        }
        loop {
            let key = self.string()?;
            self.expect(':')?;
            let value = self.value()?;
            out.insert(key, value);
            self.skip_ws();
            match self.bump() {
                Some(',') => {}
                Some('}') => return Ok(JsonValue::Object(out)),
                _ => return Err("expected ',' or '}'".to_string()),
            }
        }
    }
}

fn json_error(line: usize, detail: impl Into<String>) -> DemoRelationError {
    DemoRelationError {
        line,
        detail: detail.into(),
    }
}

fn row_string(
    object: &BTreeMap<String, JsonValue>,
    field: &str,
    line: usize,
) -> Result<String, DemoRelationError> {
    match object.get(field) {
        Some(JsonValue::Str(value)) if !value.trim().is_empty() => Ok(value.clone()),
        _ => Err(json_error(
            line,
            format!("missing or empty string field '{field}'"),
        )),
    }
}

fn row_bool(
    object: &BTreeMap<String, JsonValue>,
    field: &str,
    line: usize,
) -> Result<bool, DemoRelationError> {
    match object.get(field) {
        Some(JsonValue::Bool(value)) => Ok(*value),
        _ => Err(json_error(line, format!("missing bool field '{field}'"))),
    }
}

fn row_strings(
    object: &BTreeMap<String, JsonValue>,
    field: &str,
    line: usize,
) -> Result<Vec<String>, DemoRelationError> {
    match object.get(field) {
        Some(JsonValue::Array(values)) => {
            let mut out = Vec::new();
            for value in values {
                match value {
                    JsonValue::Str(text) if !text.trim().is_empty() => out.push(text.clone()),
                    _ => return Err(json_error(line, format!("bad item in '{field}'"))),
                }
            }
            if out.is_empty() {
                Err(json_error(line, format!("empty field '{field}'")))
            } else {
                Ok(out)
            }
        }
        _ => Err(json_error(line, format!("missing array field '{field}'"))),
    }
}

fn row_optional_string(
    object: &BTreeMap<String, JsonValue>,
    field: &str,
    line: usize,
) -> Result<Option<String>, DemoRelationError> {
    match object.get(field) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Str(value)) => Ok(Some(value.clone())),
        _ => Err(json_error(line, format!("bad optional string '{field}'"))),
    }
}

fn parse_row(
    object: &BTreeMap<String, JsonValue>,
    line: usize,
) -> Result<DemoRelation, DemoRelationError> {
    let source_offer_id = row_string(object, "source_offer_id", line)?;
    let recommended_offer_id = row_string(object, "recommended_offer_id", line)?;
    let kind_value = row_string(object, "kind", line)?;
    let kind = DemoRelationKind::parse(&kind_value)
        .ok_or_else(|| json_error(line, format!("unknown relation kind '{kind_value}'")))?;
    let relation = DemoRelation {
        source_offer_id,
        source_title: row_string(object, "source_title", line)?,
        recommended_offer_id,
        recommended_title: row_string(object, "recommended_title", line)?,
        kind,
        verified: row_bool(object, "verified", line)?,
        compatibility_verified: row_bool(object, "compatibility_verified", line)?,
        source_url: row_string(object, "source_url", line)?,
        target_url: row_string(object, "target_url", line)?,
        verified_on: row_string(object, "verified_on", line)?,
        confirming_attributes: row_strings(object, "confirming_attributes", line)?,
        explanation: row_string(object, "explanation", line)?,
        note: row_optional_string(object, "note", line)?,
    };
    validate_row(&relation, line)?;
    Ok(relation)
}

fn validate_row(relation: &DemoRelation, line: usize) -> Result<(), DemoRelationError> {
    let source = relation
        .source_offer_id
        .parse::<u64>()
        .map_err(|_| json_error(line, "source_offer_id must be a numeric feed offer id"))?;
    let target = relation
        .recommended_offer_id
        .parse::<u64>()
        .map_err(|_| json_error(line, "recommended_offer_id must be a numeric feed offer id"))?;
    if source == target {
        return Err(json_error(line, "self relation is not allowed"));
    }
    for url in [&relation.source_url, &relation.target_url] {
        if !url.starts_with("https://") || !url.contains("softline.ru") {
            return Err(json_error(
                line,
                "URL must be an https://store.softline.ru/ product URL",
            ));
        }
    }
    let date = &relation.verified_on;
    if date.len() != 10
        || !date.chars().enumerate().all(|(index, ch)| {
            if index == 4 || index == 7 {
                ch == '-'
            } else {
                ch.is_ascii_digit()
            }
        })
    {
        return Err(json_error(line, "verified_on must be YYYY-MM-DD"));
    }
    if !relation.verified && relation.compatibility_verified {
        return Err(json_error(
            line,
            "compatibility cannot be verified on an unverified row",
        ));
    }
    if relation.kind == DemoRelationKind::VerifiedCompatibleAccessory
        && relation.verified
        && !relation.compatibility_verified
    {
        return Err(json_error(
            line,
            "a verified accessory needs explicit compatibility evidence",
        ));
    }
    if !relation.verified
        && relation
            .note
            .as_deref()
            .is_none_or(|note| note.trim().is_empty())
    {
        return Err(json_error(line, "NOT VERIFIED row must explain why"));
    }
    Ok(())
}

/// Загрузить и проверить строки JSONL. Пустые строки игнорируются.
pub fn load_demo_relations(jsonl: &str) -> Result<Vec<DemoRelation>, DemoRelationError> {
    let mut out = Vec::new();
    for (index, raw) in jsonl.lines().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let line = index + 1;
        let mut reader = JsonReader::new(raw);
        let value = reader.value().map_err(|detail| json_error(line, detail))?;
        reader.skip_ws();
        if reader.peek().is_some() {
            return Err(json_error(line, "trailing characters after JSON object"));
        }
        let JsonValue::Object(object) = value else {
            return Err(json_error(line, "expected a JSON object per line"));
        };
        out.push(parse_row(&object, line)?);
    }
    validate_demo_relations(&out)?;
    Ok(out)
}

/// Проверить уже разобранные связи (например, полученные из другого источника).
pub fn validate_demo_relations(relations: &[DemoRelation]) -> Result<(), DemoRelationError> {
    let mut seen = BTreeSet::new();
    for relation in relations {
        validate_row(relation, 0)?;
        let key = (
            relation.source_offer_id.clone(),
            relation.recommended_offer_id.clone(),
            relation.kind,
        );
        if !seen.insert(key) {
            return Err(json_error(
                0,
                format!(
                    "duplicate relation {} -> {}",
                    relation.source_offer_id, relation.recommended_offer_id
                ),
            ));
        }
    }
    Ok(())
}

/// Связи, вшитые в библиотеку (`include_str!`), для карточки товара.
pub fn embedded_demo_relations() -> Result<Vec<DemoRelation>, DemoRelationError> {
    load_demo_relations(include_str!("../../datasets/verified-relations.jsonl"))
}

/// Все проверенные связи для offer_id товара-источника.
pub fn demo_relations_for<'a>(
    relations: &'a [DemoRelation],
    offer_id: &str,
) -> Vec<&'a DemoRelation> {
    let mut out: Vec<&DemoRelation> = relations
        .iter()
        .filter(|relation| relation.source_offer_id == offer_id)
        .collect();
    out.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| left.recommended_offer_id.cmp(&right.recommended_offer_id))
    });
    out
}

/// Перевод в связи recommendation engine для существующего `recommend_for`.
/// Строки NOT VERIFIED отбрасываются: они не становятся утверждением.
pub fn demo_relations_to_verified(
    relations: &[DemoRelation],
    documents: &[Document],
) -> Vec<VerifiedRelation> {
    let mut by_offer: BTreeMap<String, u64> = BTreeMap::new();
    for document in documents {
        by_offer.insert(document.id.to_string(), document.id);
        if let Some((_, AttributeValue::Text(raw))) = document
            .attributes
            .iter()
            .find(|(key, _)| attr_key(key) == "offerid")
        {
            if !raw.trim().is_empty() {
                by_offer.insert(raw.trim().to_string(), document.id);
            }
        }
    }
    let mut out: BTreeMap<(u64, u8, u64), VerifiedRelation> = BTreeMap::new();
    for relation in relations {
        if !relation.verified
            || (relation.kind == DemoRelationKind::VerifiedCompatibleAccessory
                && !relation.compatibility_verified)
        {
            continue;
        }
        let (Some(&source), Some(&target)) = (
            by_offer.get(&relation.source_offer_id),
            by_offer.get(&relation.recommended_offer_id),
        ) else {
            continue;
        };
        if source == target {
            continue;
        }
        let mut evidence = relation.confirming_attributes.join(";");
        evidence.push_str(" explanation=");
        evidence.push_str(&relation.explanation);
        if let Some(note) = &relation.note {
            evidence.push_str(" note=");
            evidence.push_str(note);
        }
        insert_relation(
            &mut out,
            VerifiedRelation {
                source_doc: source,
                target_doc: target,
                kind: relation.kind.engine_kind(),
                provenance: format!(
                    "demo:{}->{}:{}",
                    relation.source_offer_id,
                    relation.recommended_offer_id,
                    relation.kind.as_str()
                ),
                verified_on: relation.verified_on.clone(),
                evidence,
            },
        );
    }
    out.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn offer_doc(id: u64, offer_id: &str, title: &str) -> Document {
        let mut document = Document {
            id,
            title: title.to_string(),
            sku: String::new(),
            description: String::new(),
            category: String::new(),
            attributes: Vec::new(),
        };
        document.attributes.push((
            "offer_id".to_string(),
            AttributeValue::Text(offer_id.to_string()),
        ));
        document
    }

    fn catalogue_for(relations: &[DemoRelation]) -> Vec<Document> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for relation in relations {
            for (id, title) in [
                (&relation.source_offer_id, &relation.source_title),
                (&relation.recommended_offer_id, &relation.recommended_title),
            ] {
                let numeric = id.parse::<u64>().expect("numeric offer id");
                if seen.insert(numeric) {
                    out.push(offer_doc(numeric, id, title));
                }
            }
        }
        out
    }

    #[test]
    fn relaxation_reasons_are_structured_per_constraint() {
        let reason = RelaxationAttempt::new("price_max", "300000", "350000")
            .classify()
            .expect("over budget");
        assert_eq!(
            reason,
            RelaxReason::OverBudget {
                requested_max: 300_000.0,
                actual: 350_000.0
            }
        );
        assert_eq!(reason.code(), "over_budget");
        assert_eq!(
            RelaxationAttempt::new("brand", "Dell", "HPE").classify(),
            Some(RelaxReason::DifferentManufacturer {
                requested: "Dell".to_string(),
                actual: "HPE".to_string()
            })
        );
        assert_eq!(
            RelaxationAttempt::new("memory_type", "ddr5", "ddr4").classify(),
            Some(RelaxReason::DifferentMemoryType {
                requested: "ddr5".to_string(),
                actual: "ddr4".to_string()
            })
        );
        assert_eq!(
            RelaxationAttempt::new("memory_gb", "64", "32").classify(),
            Some(RelaxReason::DifferentConfiguration {
                constraint: "memorygb".to_string(),
                requested: "64".to_string(),
                actual: "32".to_string()
            })
        );
        assert_eq!(
            RelaxationAttempt::new("vendor_code", "KVR32", "KF556").classify(),
            Some(RelaxReason::DifferentConfiguration {
                constraint: "vendorcode".to_string(),
                requested: "KVR32".to_string(),
                actual: "KF556".to_string()
            })
        );
        assert_eq!(
            RelaxationAttempt::new("price_max", "300000", "250000").classify(),
            None
        );
        assert_eq!(
            RelaxationAttempt::new("random_dimension", "a", "b").classify(),
            None
        );
    }

    #[test]
    fn negations_and_explicit_forbidden_conditions_are_never_relaxed() {
        for key in [
            "exclusions",
            "negation",
            "explicitly_forbidden",
            "deny_list",
            "without_subscription",
            "без подписки",
            "исключение",
        ] {
            assert_eq!(
                RelaxationAttempt::new(key, "x", "y").classify(),
                None,
                "must not relax {key}"
            );
        }
        assert_eq!(
            RelaxationAttempt::new("notebook_category", "server", "laptop").classify(),
            None,
            "substring 'not' must not ban ordinary dimensions"
        );
    }

    #[test]
    fn alternatives_channel_keeps_channels_separate_and_reports_shortfall() {
        let channel = AlternativesChannel::new(
            vec![1, 2, 3, 3],
            vec![
                Alternative {
                    doc_id: 3,
                    reasons: vec![RelaxReason::DifferentMemoryType {
                        requested: "ddr5".to_string(),
                        actual: "ddr4".to_string(),
                    }],
                },
                Alternative {
                    doc_id: 4,
                    reasons: vec![RelaxReason::DifferentManufacturer {
                        requested: "Dell".to_string(),
                        actual: "HPE".to_string(),
                    }],
                },
                Alternative {
                    doc_id: 5,
                    reasons: Vec::new(),
                },
                Alternative {
                    doc_id: 4,
                    reasons: vec![RelaxReason::OverBudget {
                        requested_max: 300_000.0,
                        actual: 350_000.0,
                    }],
                },
            ],
        );
        assert_eq!(channel.exact_matches, vec![1, 2, 3]);
        assert_eq!(channel.alternatives.len(), 1);
        assert_eq!(channel.alternatives[0].doc_id, 4);
        assert_eq!(channel.alternatives[0].reasons.len(), 2);
        assert_eq!(
            channel.alternatives[0].reasons[0].code(),
            "different_manufacturer"
        );
        assert_eq!(channel.alternatives[0].reasons[1].code(), "over_budget");
        assert_eq!(channel.total_matches, 4);

        let shortfall = channel.shortfall().expect("fewer than four exact matches");
        assert_eq!(shortfall.actual, 3);
        assert_eq!(shortfall.minimum, MIN_EXACT_MATCHES);
        assert!(shortfall.is_short());
        assert_eq!(shortfall.describe(), "exact_matches=3 < minimum=4");
        assert_eq!(exact_match_shortfall(MIN_EXACT_MATCHES), None);
    }

    #[test]
    fn demo_dataset_loads_with_at_least_five_verified_rows() {
        let relations = embedded_demo_relations().expect("embedded dataset must load");
        validate_demo_relations(&relations).expect("dataset must validate");
        let verified = relations
            .iter()
            .filter(|relation| relation.verified)
            .count();
        assert!(verified >= 5, "only {verified} verified rows");
        assert!(relations
            .iter()
            .any(|relation| !relation.verified && relation.note.is_some()));
        let kinds: BTreeSet<&str> = relations
            .iter()
            .map(|relation| relation.kind.as_str())
            .collect();
        assert_eq!(kinds.len(), 4);
    }

    #[test]
    fn demo_relations_are_non_empty_for_demo_products() {
        let relations = embedded_demo_relations().expect("embedded dataset must load");
        for offer_id in ["447005", "419489", "82167", "362172", "42950"] {
            let found = demo_relations_for(&relations, offer_id);
            assert!(!found.is_empty(), "no demo relations for {offer_id}");
            for relation in found {
                println!(
                    "DEMO {} | {} -> {} | {} | {} | verified={}",
                    relation.source_offer_id,
                    relation.source_title,
                    relation.recommended_offer_id,
                    relation.recommended_title,
                    relation.kind.as_str(),
                    relation.verified
                );
            }
        }
    }

    #[test]
    fn not_verified_relation_is_never_exposed_to_the_card() {
        let relations = embedded_demo_relations().expect("embedded dataset must load");
        let catalogue = catalogue_for(&relations);
        let converted = demo_relations_to_verified(&relations, &catalogue);
        let verified_rows = relations
            .iter()
            .filter(|relation| relation.verified)
            .count();
        assert_eq!(converted.len(), verified_rows);
        assert!(converted
            .iter()
            .all(|relation| relation.provenance.starts_with("demo:")));
        assert!(!converted
            .iter()
            .any(|relation| relation.source_doc == 419489 && relation.target_doc == 413762));
    }

    #[test]
    fn verified_demo_relations_feed_existing_recommendation_api() {
        let relations = embedded_demo_relations().expect("embedded dataset must load");
        let catalogue = catalogue_for(&relations);
        let converted = demo_relations_to_verified(&relations, &catalogue);
        let anchor = catalogue
            .iter()
            .find(|document| document.id == 447005)
            .expect("server CPU document");
        let recommendations = recommend_for(anchor, &catalogue, &converted, 10);
        // `recommend_for` трактует исходящую Compatible-связь как кросс-селл.
        assert!(recommendations
            .iter()
            .any(|item| item.doc_id == 479545 && item.kind == RelationKind::CrossSell));
        assert!(!recommendations.iter().any(|item| item.doc_id == 413762));
    }

    #[test]
    fn loader_rejects_broken_and_duplicate_rows() {
        assert!(load_demo_relations("{\"source_offer_id\":\"1\"}\n").is_err());
        let mut relations = embedded_demo_relations().expect("embedded dataset must load");
        relations[0].source_offer_id = relations[0].recommended_offer_id.clone();
        assert!(validate_demo_relations(&relations).is_err());
        let mut relations = embedded_demo_relations().expect("embedded dataset must load");
        relations.push(relations[0].clone());
        assert!(validate_demo_relations(&relations).is_err());
        let mut relations = embedded_demo_relations().expect("embedded dataset must load");
        relations[0].verified = false;
        relations[0].compatibility_verified = true;
        relations[0].note = None;
        assert!(validate_demo_relations(&relations).is_err());
    }
}
