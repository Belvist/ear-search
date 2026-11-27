//! Поисковый API: разные интерпретации, жёсткие фильтры и выбираемый план.

use crate::compiler::ast::{
    CompiledQuery, Constraint, ExecutionPlan, Method, QueryExpr, QueryInterpretation,
    RelationQuery, RelationType, Value,
};
use crate::compiler::compile as compile_query;
use crate::document::{self, documents_fingerprint, Document};
use crate::execution::wand::search_wand_allowed;
use crate::index::numeric::{CategoryIndex, NumericIndex, NumericRange};
use crate::index::{Hit, Index, IndexError};
use crate::knowledge::entity::fold_name;
use crate::knowledge::KnowledgeIndex;
use crate::language::correction::CorrectionIndex;
use crate::language::dictionary::TermDictionary;
use crate::language::{self, Context, MIN_ALTERNATIVE_CONFIDENCE};
use crate::optimizer;
use crate::storage::{self, StorageError};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::Path;

/// Штраф за префиксное совпадение относительно точного термина.
const PREFIX_WEIGHT: f32 = 0.3;
const DEFAULT_TOP_K: usize = 20;

#[derive(Debug)]
pub enum EngineError {
    Storage(StorageError),
    Index(IndexError),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Storage(error) => write!(f, "{error}"),
            EngineError::Index(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<StorageError> for EngineError {
    fn from(error: StorageError) -> Self {
        EngineError::Storage(error)
    }
}

impl From<IndexError> for EngineError {
    fn from(error: IndexError) -> Self {
        EngineError::Index(error)
    }
}

/// Жёсткие фильтры считаются отдельно от релевантности.
#[derive(Clone, Debug, Default)]
pub struct SearchFilters {
    pub price: Option<NumericRange>,
    pub categories: Vec<String>,
}

/// Результат вместе с выбранным планом — для объяснимости.
#[derive(Clone, Debug)]
pub struct SearchOutcome {
    pub hits: Vec<Hit>,
    pub plan: ExecutionPlan,
}

/// Движок с одним источником истины: документы и индекс из одного набора.
pub struct SearchEngine {
    documents: Vec<Document>,
    index: Index,
    dictionary: TermDictionary,
    correction: CorrectionIndex,
    knowledge: KnowledgeIndex,
    price_index: NumericIndex,
    category_index: CategoryIndex,
}

impl SearchEngine {
    /// Загружает подходящий snapshot или строит и сохраняет новый.
    /// Snapshot считается устаревшим при изменении id **или содержимого**.
    pub fn open_or_build(index_path: &Path, documents: Vec<Document>) -> Result<Self, EngineError> {
        let ids: Vec<u64> = documents.iter().map(|document| document.id).collect();
        let fingerprint = documents_fingerprint(&documents);
        let index = match storage::read_snapshot(index_path)? {
            Some(bytes) => match Index::from_bytes(&bytes) {
                Ok(index)
                    if index.doc_ids() == ids.as_slice()
                        && index.fingerprint() == Some(fingerprint) =>
                {
                    index
                }
                _ => rebuild(&documents, index_path)?,
            },
            None => rebuild(&documents, index_path)?,
        };
        let dictionary = TermDictionary::from_index(&index);
        let correction = CorrectionIndex::from_terms(dictionary.all_terms().map(str::to_string));
        let knowledge = KnowledgeIndex::from_documents(&documents);
        let price_index = NumericIndex::build(&documents, "price");
        let category_index = CategoryIndex::build(&documents);
        Ok(Self {
            documents,
            index,
            dictionary,
            correction,
            knowledge,
            price_index,
            category_index,
        })
    }

    /// Обычный поиск с фильтрами по умолчанию и ограничением Top-20.
    pub fn search(&self, raw_query: &str, context: Context) -> Vec<Hit> {
        self.search_with(raw_query, context, &SearchFilters::default(), DEFAULT_TOP_K)
            .hits
    }

    /// Компилирует запрос во все допустимые интерпретации.
    pub fn compile(&self, raw_query: &str, context: Context) -> CompiledQuery {
        compile_query(
            raw_query,
            context,
            &self.knowledge,
            &self.dictionary,
            &self.correction,
            |term| self.index.term_df(term),
        )
    }

    /// Поиск через Query Intelligence: каждая интерпретация исполняется отдельно.
    pub fn search_intelligent(&self, raw_query: &str, context: Context) -> Vec<Hit> {
        self.search_intelligent_k(raw_query, context, DEFAULT_TOP_K)
    }

    pub fn search_intelligent_k(&self, raw_query: &str, context: Context, k: usize) -> Vec<Hit> {
        self.search_intelligent_impl(raw_query, context, k, None)
    }

    /// Интеллектуальный поиск с дополнительными жёсткими фильтрами API.
    pub fn search_intelligent_with(
        &self,
        raw_query: &str,
        context: Context,
        filters: &SearchFilters,
        k: usize,
    ) -> Vec<Hit> {
        self.search_intelligent_impl(raw_query, context, k, self.allowed_doc_indices(filters))
    }

    fn search_intelligent_impl(
        &self,
        raw_query: &str,
        context: Context,
        k: usize,
        base_allowed: Option<HashSet<u32>>,
    ) -> Vec<Hit> {
        let compiled = self.compile(raw_query, context);
        let mut best: BTreeMap<u64, f32> = BTreeMap::new();

        for interpretation in &compiled.interpretations {
            let mut terms = Vec::new();
            let mut excluded_terms = Vec::new();
            let mut relations: Vec<&RelationQuery> = Vec::new();
            self.collect_expr_terms(
                &interpretation.expr,
                &mut terms,
                &mut excluded_terms,
                &mut relations,
            );
            let excluded_keys: HashSet<String> =
                excluded_terms.iter().map(|term| fold_name(term)).collect();
            terms.retain(|term| !excluded_keys.contains(&fold_name(term)));

            let mut allowed = self.allowed_for_expr(&interpretation.expr);
            for relation in relations {
                if let Some(set) = self.relation_allowed(relation) {
                    allowed = Some(match allowed {
                        Some(previous) => previous.intersection(&set).copied().collect(),
                        None => set,
                    });
                }
            }
            if !excluded_terms.is_empty() {
                let excluded = self.indices_for_terms(&excluded_terms);
                let all: HashSet<u32> = (0..self.index.doc_count() as u32).collect();
                allowed = Some(match allowed {
                    Some(previous) => previous.difference(&excluded).copied().collect(),
                    None => all.difference(&excluded).copied().collect(),
                });
            }
            let allowed = match (allowed, &base_allowed) {
                (Some(set), Some(base)) => Some(set.intersection(base).copied().collect()),
                (Some(set), None) => Some(set),
                (None, Some(base)) => Some(base.clone()),
                (None, None) => None,
            };
            let weight = interpretation_weight(interpretation);

            if terms.is_empty() {
                if let Some(set) = &allowed {
                    for &doc_index in set {
                        let doc_id = self.index.doc_ids()[doc_index as usize];
                        best.entry(doc_id).or_insert(0.0);
                    }
                }
                continue;
            }

            let plan = optimizer::choose_plan_for(
                &self.index,
                &terms,
                k,
                allowed.as_ref(),
                interpretation.cost,
            );
            for hit in self.execute(&terms, k, &plan, allowed.as_ref()) {
                let score = hit.score * weight;
                let entry = best.entry(hit.doc_id).or_insert(f32::NEG_INFINITY);
                if score > *entry {
                    *entry = score;
                }
            }
        }

        let mut hits: Vec<Hit> = best
            .into_iter()
            .map(|(doc_id, score)| Hit { doc_id, score })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        hits.truncate(k);
        hits
    }

    fn collect_expr_terms<'a>(
        &self,
        expr: &'a QueryExpr,
        out: &mut Vec<String>,
        excluded: &mut Vec<String>,
        relations: &mut Vec<&'a RelationQuery>,
    ) {
        match expr {
            QueryExpr::Term(term) => out.push(term.clone()),
            QueryExpr::Phrase(terms) => out.extend(terms.iter().cloned()),
            QueryExpr::Entity(id) => {
                if let Some(entity) = self.knowledge.entities().iter().find(|item| item.id == *id) {
                    // Индекс хранит токены в нижнем регистре: `Kingston` и
                    // `DDR5` обязаны находиться по тем же токенам.
                    out.extend(crate::document::tokenize(&entity.canonical_name));
                    for alias in &entity.aliases {
                        out.extend(crate::document::tokenize(alias));
                    }
                }
            }
            QueryExpr::And(parts) | QueryExpr::Or(parts) => {
                for part in parts {
                    self.collect_expr_terms(part, out, excluded, relations);
                }
            }
            QueryExpr::Not(inner) => {
                let mut ignored = Vec::new();
                self.collect_expr_terms(inner, excluded, &mut ignored, &mut Vec::new());
            }
            QueryExpr::Relation(query) => {
                relations.push(query);
                if let Some(hint) = &query.target_hint {
                    out.extend(crate::document::tokenize(hint));
                }
            }
            QueryExpr::Filter(_) => {}
        }
    }

    fn indices_for_terms(&self, terms: &[String]) -> HashSet<u32> {
        let mut result = HashSet::new();
        for term in terms {
            if let Some(list) = self.index.postings().get(&fold_name(term)) {
                result.extend(list.iter().map(|posting| posting.doc_index));
            }
            if let Some(list) = self.index.postings().get(term) {
                result.extend(list.iter().map(|posting| posting.doc_index));
            }
        }
        result
    }

    /// Документы, у которых есть явная связь нужного типа с сущностью-источником.
    fn relation_allowed(&self, query: &RelationQuery) -> Option<HashSet<u32>> {
        let source = self
            .knowledge
            .entities()
            .iter()
            .find(|entity| entity.id == query.source)?;
        let attribute = match query.relation {
            RelationType::Alternative => "alternative_to",
            RelationType::Compatible => "compatible_with",
            RelationType::Component => "component_of",
            RelationType::Hosts => "hosts",
        };
        let mut names = vec![fold_name(&source.canonical_name)];
        names.extend(source.aliases.iter().map(|alias| fold_name(alias)));
        Some(self.matching_documents(|document| {
            document.attributes.iter().any(|(key, value)| {
                key == attribute
                    && matches!(value, crate::document::AttributeValue::Text(text) if {
                        let folded = fold_name(text);
                        names.iter().any(|name| folded.contains(name) || name.contains(&folded))
                    })
            })
        }))
    }

    fn allowed_for_expr(&self, expr: &QueryExpr) -> Option<HashSet<u32>> {
        match expr {
            QueryExpr::Filter(constraint) => self.allowed_for_constraint(constraint),
            QueryExpr::And(parts) => self.intersect_allowed(parts),
            QueryExpr::Or(parts) => {
                let mut union: Option<HashSet<u32>> = None;
                for part in parts {
                    if let Some(set) = self.allowed_for_expr(part) {
                        union = Some(match union {
                            Some(previous) => previous.union(&set).copied().collect(),
                            None => set,
                        });
                    }
                }
                union
            }
            QueryExpr::Not(inner) => {
                let excluded = self.allowed_for_expr(inner)?;
                Some(
                    (0..self.index.doc_count() as u32)
                        .filter(|index| !excluded.contains(index))
                        .collect(),
                )
            }
            _ => None,
        }
    }

    fn intersect_allowed(&self, parts: &[QueryExpr]) -> Option<HashSet<u32>> {
        let mut allowed: Option<HashSet<u32>> = None;
        for part in parts {
            if let Some(set) = self.allowed_for_expr(part) {
                allowed = Some(match allowed {
                    Some(previous) => previous.intersection(&set).copied().collect(),
                    None => set,
                });
            }
        }
        allowed
    }

    fn allowed_for_constraint(&self, constraint: &Constraint) -> Option<HashSet<u32>> {
        {
            let set = match constraint {
                Constraint::Category(category) => self
                    .category_index
                    .matches(std::slice::from_ref(category))
                    .into_iter()
                    .collect(),
                Constraint::Brand(brand) => {
                    let needle = fold_name(brand);
                    self.matching_documents(|document| {
                        fold_name(&document.title).contains(&needle)
                            || fold_name(&document.sku).contains(&needle)
                    })
                }
                Constraint::ExcludeBrand(brand) => {
                    let needle = fold_name(brand);
                    let excluded = self.matching_documents(|document| {
                        fold_name(&document.title).contains(&needle)
                            || fold_name(&document.sku).contains(&needle)
                    });
                    (0..self.index.doc_count() as u32)
                        .filter(|index| !excluded.contains(index))
                        .collect::<HashSet<u32>>()
                }
                Constraint::AttributeEquals(key, Value::Text(value)) => {
                    let needle = fold_name(value);
                    self.matching_documents(|document| {
                        document.attributes.iter().any(|(name, attribute)| {
                            attribute_name_matches(name, key)
                                && matches!(attribute, crate::document::AttributeValue::Text(text) if fold_name(text) == needle)
                        })
                    })
                }
                Constraint::AttributeEquals(key, Value::Number(value, _)) => {
                    self.matching_documents(|document| {
                        document.attributes.iter().any(|(name, attribute)| {
                            attribute_name_matches(name, key)
                                && matches!(attribute, crate::document::AttributeValue::Number { value: actual, .. } if (actual - value).abs() < 1e-9)
                        })
                    })
                }
                Constraint::AttributeEquals(_, Value::Bool(_)) => HashSet::new(),
                Constraint::AttributeRange(key, range) => {
                    if key == "price" {
                        self.price_index
                            .matches(&NumericRange {
                                min: range.min,
                                max: range.max,
                            })
                            .into_iter()
                            .collect()
                    } else {
                        self.matching_documents(|document| {
                            document.attributes.iter().any(|(name, attribute)| {
                                attribute_name_matches(name, key)
                                    && matches!(attribute, crate::document::AttributeValue::Number { value, .. } if range.contains(*value))
                            })
                        })
                    }
                }
                Constraint::Available => {
                    self.matching_documents(|document| {
                        document.attributes.iter().any(|(name, attribute)| {
                            name == "available"
                                && matches!(
                                    attribute,
                                    crate::document::AttributeValue::Text(text)
                                        if fold_name(text) == "true"
                                )
                        })
                    })
                }
            };
            Some(set)
        }
    }

    fn matching_documents(&self, predicate: impl Fn(&Document) -> bool) -> HashSet<u32> {
        self.documents
            .iter()
            .enumerate()
            .filter(|(_, document)| predicate(document))
            .map(|(index, _)| index as u32)
            .collect()
    }

    /// Поиск с объяснением выбранного плана и жёсткими фильтрами.
    pub fn search_with(
        &self,
        raw_query: &str,
        context: Context,
        filters: &SearchFilters,
        k: usize,
    ) -> SearchOutcome {
        let normalized = language::normalize_with(raw_query, context, &self.dictionary);
        let mut variants: Vec<Vec<String>> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        let mut add_variant = |text: &str| {
            let terms = document::tokenize(text);
            if terms.is_empty() {
                return;
            }
            let key = terms.join("\u{1f}");
            if seen.insert(key) {
                variants.push(terms);
            }
        };
        add_variant(&normalized.original);
        add_variant(&normalized.canonical);
        for interpretation in &normalized.alternatives {
            if interpretation.confidence >= MIN_ALTERNATIVE_CONFIDENCE {
                add_variant(&interpretation.text);
            }
        }

        let plan_terms = document::tokenize(&normalized.canonical);
        let mut plans: Vec<(Vec<String>, f32)> = variants
            .iter()
            .cloned()
            .map(|terms| (terms, 1.0f32))
            .collect();
        // Префикс — запасной путь: он включается только для терминов,
        // которых нет в индексе в точном виде. Иначе редкий префиксный
        // термин с высоким IDF может перебить частое точное совпадение.
        let needs_prefix = plan_terms.iter().any(|term| self.index.term_df(term) == 0);
        if needs_prefix {
            for terms in &variants {
                let mut extra: Vec<String> = Vec::new();
                for term in terms {
                    if term.chars().count() < 3 {
                        continue;
                    }
                    for candidate in self.index.terms_with_prefix_limited(term, 16) {
                        if !terms.iter().any(|existing| existing == candidate)
                            && !extra.iter().any(|existing| existing == candidate)
                        {
                            extra.push(candidate.to_string());
                        }
                    }
                }
                if !extra.is_empty() {
                    let mut expanded = terms.clone();
                    expanded.extend(extra);
                    plans.push((expanded, PREFIX_WEIGHT));
                }
            }
        }

        let allowed_indices = self.allowed_doc_indices(filters);
        let fallback_plan =
            optimizer::choose_plan_for(&self.index, &plan_terms, k, allowed_indices.as_ref(), 0.0);

        let mut best: BTreeMap<u64, f32> = BTreeMap::new();
        for (terms, weight) in plans {
            // План выбирается для каждой интерпретации отдельно: частоты
            // терминов у разных вариантов могут сильно отличаться.
            let plan =
                optimizer::choose_plan_for(&self.index, &terms, k, allowed_indices.as_ref(), 0.0);
            for hit in self.execute(&terms, k, &plan, allowed_indices.as_ref()) {
                let score = hit.score * weight;
                let entry = best.entry(hit.doc_id).or_insert(f32::NEG_INFINITY);
                if score > *entry {
                    *entry = score;
                }
            }
        }

        let mut hits: Vec<Hit> = best
            .into_iter()
            .map(|(doc_id, score)| Hit { doc_id, score })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        hits.truncate(k);
        SearchOutcome {
            hits,
            plan: fallback_plan,
        }
    }

    fn execute(
        &self,
        terms: &[String],
        k: usize,
        plan: &ExecutionPlan,
        allowed: Option<&HashSet<u32>>,
    ) -> Vec<Hit> {
        match plan.method {
            Method::Inverted => self.index.search_bm25f_allowed(terms, allowed),
            Method::TopK => self.index.search_top_k_allowed(terms, k, allowed),
            Method::Wand => search_wand_allowed(&self.index, terms, k, allowed),
        }
    }

    fn allowed_doc_indices(&self, filters: &SearchFilters) -> Option<HashSet<u32>> {
        if filters.price.is_none() && filters.categories.is_empty() {
            return None;
        }
        let mut allowed: Option<HashSet<u32>> = None;
        if let Some(range) = filters.price {
            allowed = Some(self.price_index.matches(&range).into_iter().collect());
        }
        if !filters.categories.is_empty() {
            let set: HashSet<u32> = self
                .category_index
                .matches(&filters.categories)
                .into_iter()
                .collect();
            allowed = Some(match allowed {
                Some(previous) => previous.intersection(&set).copied().collect(),
                None => set,
            });
        }
        allowed
    }

    pub fn documents(&self) -> &[Document] {
        &self.documents
    }

    pub fn index(&self) -> &Index {
        &self.index
    }

    pub fn dictionary(&self) -> &TermDictionary {
        &self.dictionary
    }
}

/// Вес интерпретации: уверенность, ослабленная стоимостью преобразований.
fn attribute_name_matches(name: &str, key: &str) -> bool {
    let name = fold_name(name);
    let key = fold_name(key);
    if name == key {
        return true;
    }
    match key.as_str() {
        "memory" => matches!(
            name.as_str(),
            "gb" | "capacity" | "объем" | "объём" | "memory_gb"
        ),
        "power" => matches!(name.as_str(), "watt" | "вт" | "power_w"),
        "price" => matches!(name.as_str(), "цена" | "cost" | "rub"),
        _ => false,
    }
}

pub fn interpretation_weight(interpretation: &QueryInterpretation) -> f32 {
    interpretation.confidence / (1.0 + interpretation.cost).max(1e-6)
}

fn rebuild(documents: &[Document], index_path: &Path) -> Result<Index, EngineError> {
    let index = Index::build(documents);
    storage::write_snapshot(index_path, &index.to_bytes())?;
    Ok(index)
}
