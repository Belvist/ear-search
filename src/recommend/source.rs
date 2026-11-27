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
