//! Поисковый API: разные интерпретации, жёсткие фильтры и выбираемый план.

use crate::compiler::ast::{CompiledQuery, ExecutionPlan, Method, QueryExpr, QueryInterpretation};
use crate::compiler::compile as compile_query;
use crate::document::{self, documents_fingerprint, Document};
use crate::execution::eval::{ast_to_plan, evaluate_plan, ExecutionContext};
use crate::execution::wand::search_wand_allowed;
use crate::index::attribute::AttributeIndex;
use crate::index::numeric::{CategoryIndex, NumericIndex, NumericRange};
use crate::index::relation_doc::RelationDocIndex;
use crate::index::{Hit, Index, IndexError};
use crate::knowledge::entity::fold_name;
use crate::knowledge::KnowledgeIndex;
use crate::language::correction::CorrectionIndex;
use crate::language::dictionary::TermDictionary;
use crate::language::{self, Context, MIN_ALTERNATIVE_CONFIDENCE};
use crate::optimizer;
use crate::ranking::{evidence_score, explain, EvidenceFeatures, RankingWeights};
use crate::storage::{self, StorageError};
use std::collections::{BTreeMap, HashMap, HashSet};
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

/// Результат Evidence Ranking V1 с объяснением вклада признаков.
#[derive(Clone, Debug)]
pub struct EvidenceHit {
    pub doc_id: u64,
    pub score: f32,
    pub features: EvidenceFeatures,
    pub explanation: Vec<(&'static str, f32)>,
}

/// Движок с одним источником истины: документы и индекс из одного набора.
pub struct SearchEngine {
    documents: Vec<Document>,
    index: Index,
    dictionary: TermDictionary,
    correction: CorrectionIndex,
    knowledge: KnowledgeIndex,
    attribute_index: AttributeIndex,
    relation_doc_index: RelationDocIndex,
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
        let attribute_index = AttributeIndex::build(&documents);
        let relation_doc_index = RelationDocIndex::build(&documents);
        let price_index = NumericIndex::build(&documents, "price");
        let category_index = CategoryIndex::build(&documents);
        Ok(Self {
            documents,
            index,
            dictionary,
            correction,
            knowledge,
            attribute_index,
            relation_doc_index,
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

    /// Переранжирование кандидатов через Evidence Ranking V1.
    pub fn search_evidence(&self, raw_query: &str, context: Context, k: usize) -> Vec<EvidenceHit> {
        let hits = self.search_intelligent_k(raw_query, context, k);
        let normalized = language::normalize_with(raw_query, context, &self.dictionary);
        let terms = document::tokenize(&normalized.canonical);
        let compiled = self.compile(raw_query, context);
        // Кандидаты приходят из разных интерпретаций: используем агрегат,
        // чтобы не приписывать всем хитам cost/confidence первой из них.
        let confidence = compiled
            .interpretations
            .iter()
            .map(interpretation_weight)
            .fold(0.0f32, f32::max);
        let min_cost = compiled
            .interpretations
            .iter()
            .map(|item| item.cost)
            .fold(f32::INFINITY, f32::min);
        let id_to_index: HashMap<u64, usize> = self
            .index
            .doc_ids()
            .iter()
            .enumerate()
            .map(|(index, id)| (*id, index))
            .collect();
        let weights = RankingWeights::default();
        let mut evidence_hits: Vec<EvidenceHit> = hits
            .into_iter()
            .filter_map(|hit| {
                let doc_index = *id_to_index.get(&hit.doc_id)?;
                let doc = &self.documents[doc_index];
                let title = fold_name(&doc.title);
                let sku = fold_name(&doc.sku);
                let description = fold_name(&doc.description);
                let coverage = if terms.is_empty() {
                    0.0
                } else {
                    terms.iter().filter(|term| {
                        title.contains(term.as_str())
                            || sku.contains(term.as_str())
                            || description.contains(term.as_str())
                    }).count() as f32 / terms.len() as f32
                };
                let features = EvidenceFeatures {
                    exact_sku: if terms.iter().any(|term| sku.contains(term.as_str())) { 1.0 } else { 0.0 },
                    exact_entity: if terms.iter().any(|term| title.contains(term.as_str())) { 1.0 } else { 0.0 },
                    bm25f: hit.score.min(2.0) / 2.0,
                    query_coverage: coverage,
                    phrase_proximity: if normalized.canonical.split_whitespace().count() > 1
                        && title.contains(&fold_name(&normalized.canonical)) { 1.0 } else { 0.0 },
                    type_match: if terms.iter().any(|term| fold_name(&doc.category).contains(term.as_str())) { 1.0 } else { 0.0 },
                    attribute_match: if doc.attributes.iter().any(|(key, _)| {
                        terms.iter().any(|term| fold_name(key) == *term)
                    }) { 1.0 } else { 0.0 },
                    relation_evidence: if doc.attributes.iter().any(|(key, _)| {
                        matches!(key.as_str(), "alternative_to" | "compatible_with" | "component_of" | "hosts")
                    }) { 1.0 } else { 0.0 },
                    correction_cost: if min_cost.is_finite() { min_cost } else { 0.0 },
                    behavioral: 0.0,
                    availability: if doc.attributes.iter().any(|(key, value)| {
                        key == "available" && matches!(value, crate::document::AttributeValue::Text(text) if fold_name(text) == "true")
                    }) { 1.0 } else { 0.0 },
                };
                Some(EvidenceHit {
                    doc_id: hit.doc_id,
                    score: evidence_score(&features, &weights, 1.0, confidence),
                    explanation: explain(&features, &weights),
                    features,
                })
            })
            .collect();
        evidence_hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        evidence_hits.truncate(k);
        evidence_hits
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
        let eval_ctx = ExecutionContext {
            index: &self.index,
            attributes: &self.attribute_index,
            relations: &self.relation_doc_index,
            knowledge: &self.knowledge,
        };

        for interpretation in &compiled.interpretations {
            // Логика целиком исполняется физическим планом: fallback к
            // "всем документам" или глобальное исключение Not-терминов
            // разрушали бы AND/OR/NOT семантику.
            let evaluated = evaluate_plan(&ast_to_plan(&interpretation.expr), &eval_ctx).docs;
            let allowed = match &base_allowed {
                Some(base) => Some(evaluated.intersection(base).copied().collect()),
                None => Some(evaluated),
            };
            let mut terms = Vec::new();
            self.collect_expr_terms(&interpretation.expr, &mut terms);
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

    /// Термины для BM25F-оценки. Логика AND/OR/NOT уже исполнена планом,
    /// поэтому сюда собираются только поисковые слова, не ограничения.
    fn collect_expr_terms(&self, expr: &QueryExpr, out: &mut Vec<String>) {
        match expr {
            QueryExpr::Term(term) => out.push(term.clone()),
            QueryExpr::Phrase(terms) => out.extend(terms.iter().cloned()),
            QueryExpr::Entity(id) => {
                if let Some(entity) = self.knowledge.entities().iter().find(|item| item.id == *id) {
                    out.extend(crate::document::tokenize(&entity.canonical_name));
                    for alias in &entity.aliases {
                        out.extend(crate::document::tokenize(alias));
                    }
                }
            }
            QueryExpr::And(parts) | QueryExpr::Or(parts) => {
                for part in parts {
                    self.collect_expr_terms(part, out);
                }
            }
            QueryExpr::Relation(query) => {
                if let Some(hint) = &query.target_hint {
                    out.extend(crate::document::tokenize(hint));
                }
            }
            QueryExpr::Not(_) | QueryExpr::Filter(_) => {}
        }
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

    pub fn knowledge(&self) -> &KnowledgeIndex {
        &self.knowledge
    }

    pub fn attribute_index(&self) -> &AttributeIndex {
        &self.attribute_index
    }

    pub fn relation_doc_index(&self) -> &RelationDocIndex {
        &self.relation_doc_index
    }
}

/// Вес интерпретации: уверенность, ослабленная стоимостью преобразований.
pub fn interpretation_weight(interpretation: &QueryInterpretation) -> f32 {
    interpretation.confidence / (1.0 + interpretation.cost).max(1e-6)
}

fn rebuild(documents: &[Document], index_path: &Path) -> Result<Index, EngineError> {
    let index = Index::build(documents);
    storage::write_snapshot(index_path, &index.to_bytes())?;
    Ok(index)
}
