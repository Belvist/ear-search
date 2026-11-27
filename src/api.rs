//! Поисковый API: разные интерпретации, жёсткие фильтры и выбираемый план.

use crate::analytics::{AnalyticsStore, SearchEvent};
use crate::compiler::ast::{
    CompiledQuery, ExecutionPlan, Method, QueryExpr, QueryInterpretation, RelationQuery,
    RelationType,
};
use crate::compiler::compile as compile_query;
use crate::compiler::constraints::{document_satisfies, extract_constraints};
use crate::compiler::intent::{intent_accepts, resolve_intent, ProductIntent};
use crate::document::{self, documents_fingerprint, Document};
use crate::execution::daat::{
    search_bounded_with_stats, search_daat_with_stats, DaatMode, DaatStats,
};
use crate::execution::eval::{ast_to_plan, evaluate_plan, ExecutionContext};
use crate::execution::topk::{HeapItem, TopKHeap};
use crate::execution::wand::search_wand_allowed;
use crate::index::attribute::AttributeIndex;
use crate::index::numeric::{CategoryIndex, NumericIndex, NumericRange};
use crate::index::ranges::{range_size_from_env, RangeIndex};
use crate::index::relation_doc::RelationDocIndex;
use crate::index::{Hit, Index, IndexError};
use crate::knowledge::entity::fold_name;
use crate::knowledge::KnowledgeIndex;
use crate::language::correction::CorrectionIndex;
use crate::language::dictionary::TermDictionary;
use crate::language::{self, Context, MIN_ALTERNATIVE_CONFIDENCE};
use crate::optimizer;
use crate::ranking::evidence_v2::evidence_features;
use crate::ranking::{evidence_score, explain, EvidenceFeatures, RankingWeights};
use crate::storage::{self, StorageError};
use crate::suggest::product_prefix::ProductPrefixIndex;
use crate::suggest::ProductSuggestion;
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
    range_index: Option<RangeIndex>,
    price_index: NumericIndex,
    category_index: CategoryIndex,
    id_to_index: HashMap<u64, usize>,
    prefix_index: ProductPrefixIndex,
    analytics: AnalyticsStore,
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
        let range_index = if std::env::var("EAR_USE_BOUNDED").as_deref() == Ok("1") {
            Some(RangeIndex::build(&index, range_size_from_env()))
        } else {
            None
        };
        let price_index = NumericIndex::build(&documents, "price");
        let category_index = CategoryIndex::build(&documents);
        let id_to_index = documents
            .iter()
            .enumerate()
            .map(|(index, document)| (document.id, index))
            .collect();
        // Префиксный индекс и связи строятся один раз при открытии каталога.
        let prefix_index = ProductPrefixIndex::build(&documents);
        Ok(Self {
            documents,
            index,
            dictionary,
            correction,
            knowledge,
            attribute_index,
            relation_doc_index,
            range_index,
            price_index,
            category_index,
            id_to_index,
            prefix_index,
            analytics: AnalyticsStore::default(),
        })
    }

    /// Товарные подсказки по незавершённому последнему слову.
    pub fn suggest_products(&self, prefix: &str, limit: usize) -> Vec<ProductSuggestion> {
        self.prefix_index.suggest(prefix, limit)
    }

    pub fn record_event(&mut self, event: SearchEvent) {
        self.analytics.record(event);
    }

    pub fn analytics_store(&self) -> &AnalyticsStore {
        &self.analytics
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

    /// Переранжирование кандидатов через Evidence Ranking V1 (baseline-веса).
    pub fn search_evidence(&self, raw_query: &str, context: Context, k: usize) -> Vec<EvidenceHit> {
        self.search_evidence_with_weights(raw_query, context, k, &RankingWeights::default())
    }

    /// Переранжирование с явно переданными (в том числе обученными) весами.
    pub fn search_evidence_with_weights(
        &self,
        raw_query: &str,
        context: Context,
        k: usize,
        weights: &RankingWeights,
    ) -> Vec<EvidenceHit> {
        let compiled = self.compile(raw_query, context);
        // Один вызов компилятора: кандидаты и объяснения из одного AST.
        let (hits, _) = self.search_compiled_impl(&compiled, k, None);
        let normalized = language::normalize_with(raw_query, context, &self.dictionary);
        let terms = document::tokenize(&normalized.canonical);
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
        let id_to_index = &self.id_to_index;
        let mut relations: Vec<&RelationQuery> = Vec::new();
        for interpretation in &compiled.interpretations {
            collect_relations(&interpretation.expr, &mut relations);
        }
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
                    exact_sku: {
                        let sku_tokens = document::tokenize(&doc.sku);
                        if terms.iter().any(|term| sku_tokens.contains(term)) { 1.0 } else { 0.0 }
                    },
                    exact_entity: if terms.iter().any(|term| title.contains(term.as_str())) { 1.0 } else { 0.0 },
                    bm25f: hit.score.min(2.0) / 2.0,
                    query_coverage: coverage,
                    phrase_proximity: if normalized.canonical.split_whitespace().count() > 1
                        && title.contains(&fold_name(&normalized.canonical)) { 1.0 } else { 0.0 },
                    type_match: if terms.iter().any(|term| fold_name(&doc.category).contains(term.as_str())) { 1.0 } else { 0.0 },
                    attribute_match: if doc.attributes.iter().any(|(key, _)| {
                        terms.iter().any(|term| fold_name(key) == *term)
                    }) { 1.0 } else { 0.0 },
                    relation_evidence: relation_evidence(&relations, doc, &self.knowledge),
                    correction_cost: if min_cost.is_finite() { min_cost } else { 0.0 },
                    behavioral: 0.0,
                    availability: if doc.attributes.iter().any(|(key, value)| {
                        key == "available" && matches!(value, crate::document::AttributeValue::Text(text) if fold_name(text) == "true")
                    }) { 1.0 } else { 0.0 },
                };
                Some(EvidenceHit {
                    doc_id: hit.doc_id,
                    score: evidence_score(&features, weights, 1.0, confidence),
                    explanation: explain(&features, weights),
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

    /// Intent-aware поиск: объект определяется до характеристик и фильтрует
    /// кандидатов до ранжирования, а не множителем после него.
    pub fn search_diverse_ranked(
        &self,
        raw_query: &str,
        context: Context,
        k: usize,
        max_per_group: usize,
    ) -> Vec<Hit> {
        if k == 0 || max_per_group == 0 {
            return Vec::new();
        }
        let intent = resolve_intent(raw_query);
        let constraints = extract_constraints(raw_query);
        let mut pool = self.search_intelligent_k(raw_query, context, k.saturating_mul(12).max(80));
        // Синонимы («сервак» → сервер) расширяют предметное намерение через
        // товарный prefix-индекс, а не заменой запроса случайной фразой.
        if intent.primary != ProductIntent::Unknown {
            let anchor = match intent.primary {
                ProductIntent::PhysicalServer => Some("сервер"),
                ProductIntent::ServerSoftware => Some("программное обеспечение"),
                ProductIntent::Memory => Some("память"),
                ProductIntent::Component => Some("комплектующие"),
                ProductIntent::Network => Some("роутер"),
                _ => None,
            };
            if let Some(anchor) = anchor {
                for hit in self.search_intelligent_k(anchor, context, k.saturating_mul(12).max(80))
                {
                    pool.push(hit);
                }
            }
            let mut present: std::collections::HashSet<u64> =
                pool.iter().map(|hit| hit.doc_id).collect();
            for suggestion in self.prefix_index.suggest(raw_query, k.saturating_mul(3)) {
                for doc_id in suggestion.doc_ids {
                    if present.insert(doc_id) {
                        pool.push(Hit { doc_id, score: 0.1 });
                    }
                    if pool.len() >= k.saturating_mul(3) {
                        break;
                    }
                }
            }
        }
        let mut unique_pool: HashMap<u64, f32> = HashMap::new();
        for hit in pool {
            let entry = unique_pool.entry(hit.doc_id).or_insert(f32::NEG_INFINITY);
            if hit.score > *entry {
                *entry = hit.score;
            }
        }
        let mut pool: Vec<Hit> = unique_pool
            .into_iter()
            .map(|(doc_id, score)| Hit { doc_id, score })
            .collect();
        pool.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        let weights = RankingWeights::default();
        let weight_values = weights.as_slice();
        let mut primary_hits: Vec<Hit> = Vec::with_capacity(pool.len());
        let mut alternative_hits: Vec<Hit> = Vec::new();
        for hit in pool {
            let Some(&doc_index) = self.id_to_index.get(&hit.doc_id) else {
                continue;
            };
            let document = &self.documents[doc_index];
            let product_type = document
                .attributes
                .iter()
                .find(|(key, _)| key == "product_type")
                .and_then(|(_, value)| match value {
                    document::AttributeValue::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .unwrap_or("Other");
            let primary_ok = intent.primary == ProductIntent::Unknown
                || intent_accepts(
                    intent.primary,
                    product_type,
                    &document.category,
                    &document.title,
                    &document.attributes,
                );
            let alternative_ok = intent.alternative_intents.iter().any(|candidate| {
                intent_accepts(
                    *candidate,
                    product_type,
                    &document.category,
                    &document.title,
                    &document.attributes,
                )
            });
            if !primary_ok && !alternative_ok {
                continue;
            }
            if !document_satisfies(&constraints, document) {
                // Жёсткое ограничение не подтверждено: товар не попадает ни в
                // основную выдачу, ни в запасную. Иначе при отсутствии
                // подходящих документов нарушители стали бы результатом.
                continue;
            }
            let price_ok = match intent.price_max {
                Some(max) => document
                    .attributes
                    .iter()
                    .find(|(key, _)| key == "price")
                    .and_then(|(_, value)| match value {
                        document::AttributeValue::Number { value, .. } => Some(*value <= max),
                        _ => None,
                    })
                    .unwrap_or(false),
                None => true,
            };
            let vendor = document
                .attributes
                .iter()
                .find(|(key, _)| key == "vendor")
                .and_then(|(_, value)| match value {
                    document::AttributeValue::Text(text) => Some(fold_name(text)),
                    _ => None,
                })
                .unwrap_or_default();
            let title_folded = fold_name(&document.title);
            let excluded_ok = intent
                .exclusions
                .iter()
                .all(|value| !title_folded.contains(value) && !vendor.contains(value));
            if !price_ok || !excluded_ok {
                continue;
            }
            let features = evidence_features(&intent, document);
            let evidence: f32 = features
                .as_slice()
                .iter()
                .zip(weight_values.iter())
                .map(|(feature, weight)| feature * weight)
                .sum();
            let final_score = hit.score * 0.45 + evidence * 0.55;
            if primary_ok {
                primary_hits.push(Hit {
                    doc_id: hit.doc_id,
                    score: final_score,
                });
            } else {
                // Альтернативные намерения не смешиваются с основной выдачей.
                alternative_hits.push(Hit {
                    doc_id: hit.doc_id,
                    score: final_score * 0.5,
                });
            }
        }
        let mut ranked = if primary_hits.is_empty() {
            alternative_hits
        } else {
            primary_hits
        };
        ranked.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        self.apply_group_diversity(ranked, k, max_per_group)
    }

    fn apply_group_diversity(&self, pool: Vec<Hit>, k: usize, max_per_group: usize) -> Vec<Hit> {
        let mut per_group: HashMap<String, usize> = HashMap::new();
        let mut result = Vec::with_capacity(k);
        for hit in pool {
            let doc_index = self.id_to_index.get(&hit.doc_id).copied().unwrap_or(0);
            let document = &self.documents[doc_index];
            let group = document
                .attributes
                .iter()
                .find(|(key, _)| key == "group_id")
                .map(|(_, value)| match value {
                    document::AttributeValue::Text(text) => text.clone(),
                    document::AttributeValue::Number { value, .. } => format!("{value}"),
                })
                .unwrap_or_else(|| {
                    // У предложений без group_id группируем по названию+вендору:
                    // варианты одного продукта не должны занимать всю выдачу.
                    let vendor = document
                        .attributes
                        .iter()
                        .find(|(key, _)| key == "vendor")
                        .and_then(|(_, value)| match value {
                            document::AttributeValue::Text(text) => Some(text.as_str()),
                            _ => None,
                        })
                        .unwrap_or("");
                    format!("{}|{}", fold_name(&document.title), fold_name(vendor))
                });
            let used = per_group.entry(group).or_insert(0);
            if *used >= max_per_group {
                continue;
            }
            *used += 1;
            result.push(hit);
            if result.len() == k {
                break;
            }
        }
        result
    }

    /// Поиск с контролируемым разнообразием по `group_id` (варианты одного продукта).
    pub fn search_diverse(
        &self,
        raw_query: &str,
        context: Context,
        k: usize,
        max_per_group: usize,
    ) -> Vec<Hit> {
        if k == 0 || max_per_group == 0 {
            return Vec::new();
        }
        let pool = self.search_intelligent_k(raw_query, context, k.saturating_mul(10).max(50));
        self.apply_group_diversity(pool, k, max_per_group)
    }

    /// Поиск через Query Intelligence: каждая интерпретация исполняется отдельно.
    pub fn search_intelligent(&self, raw_query: &str, context: Context) -> Vec<Hit> {
        self.search_intelligent_k(raw_query, context, DEFAULT_TOP_K)
    }

    pub fn search_intelligent_k(&self, raw_query: &str, context: Context, k: usize) -> Vec<Hit> {
        self.search_intelligent_impl(raw_query, context, k, None).0
    }

    /// Счётчики посещённых postings и вычисленных оценок для текущего запроса.
    pub fn search_intelligent_k_with_stats(
        &self,
        raw_query: &str,
        context: Context,
        k: usize,
    ) -> (Vec<Hit>, DaatStats) {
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
            .0
    }

    fn search_intelligent_impl(
        &self,
        raw_query: &str,
        context: Context,
        k: usize,
        base_allowed: Option<HashSet<u32>>,
    ) -> (Vec<Hit>, DaatStats) {
        let compiled = self.compile(raw_query, context);
        self.search_compiled_impl(&compiled, k, base_allowed)
    }

    /// Исполняет уже скомпилированный запрос без повторной компиляции.
    pub fn search_compiled(&self, compiled: &CompiledQuery, k: usize) -> Vec<Hit> {
        self.search_compiled_impl(compiled, k, None).0
    }

    fn search_compiled_impl(
        &self,
        compiled: &CompiledQuery,
        k: usize,
        base_allowed: Option<HashSet<u32>>,
    ) -> (Vec<Hit>, DaatStats) {
        let mut best: BTreeMap<u64, f32> = BTreeMap::new();
        let mut total_stats = DaatStats::default();
        let base_sorted: Option<Vec<u32>> = base_allowed.as_ref().map(|set| {
            let mut values: Vec<u32> = set.iter().copied().collect();
            values.sort_unstable();
            values
        });
        let eval_ctx = ExecutionContext {
            index: &self.index,
            attributes: &self.attribute_index,
            relations: &self.relation_doc_index,
            knowledge: &self.knowledge,
        };

        for interpretation in &compiled.interpretations {
            let weight = interpretation_weight(interpretation);
            // Потоковый быстрый путь для чистых текстовых выражений:
            // posting lists → intersection/union → Top-K, без HashSet.
            if let Some((mode, terms, excluded_terms)) = fast_text_expr(&interpretation.expr) {
                let excluded = if excluded_terms.is_empty() {
                    None
                } else {
                    let folded: Vec<String> =
                        excluded_terms.iter().map(|term| fold_name(term)).collect();
                    Some(self.index.union_term_lists(&folded))
                };
                if terms.is_empty() {
                    // Только отрицания: все документы, кроме исключённых.
                    let universe = base_sorted
                        .clone()
                        .unwrap_or_else(|| (0..self.index.doc_count() as u32).collect());
                    for doc in universe {
                        if excluded
                            .as_ref()
                            .is_none_or(|list| list.binary_search(&doc).is_err())
                        {
                            best.entry(self.index.doc_ids()[doc as usize])
                                .or_insert(0.0);
                        }
                    }
                    continue;
                }
                // DAAT сам обеспечивает AND/OR семантику: промежуточные
                // intersect/union списки больше не материализуются.
                let allowed = base_sorted.clone();
                let daat_mode = match mode {
                    FastMode::And => DaatMode::And,
                    FastMode::Or => DaatMode::Or,
                };
                let (hits, stats) = if let Some(ranges) = &self.range_index {
                    search_bounded_with_stats(
                        &self.index,
                        ranges,
                        &terms,
                        k,
                        daat_mode,
                        allowed.as_deref(),
                        excluded.as_deref(),
                        weight,
                    )
                } else {
                    let (hits, stats) = search_daat_with_stats(
                        &self.index,
                        &terms,
                        k,
                        daat_mode,
                        allowed.as_deref(),
                        excluded.as_deref(),
                    );
                    (
                        hits.into_iter()
                            .map(|mut hit| {
                                hit.score *= weight;
                                hit
                            })
                            .collect(),
                        stats,
                    )
                };
                total_stats.postings_visited += stats.postings_visited;
                total_stats.scores_computed += stats.scores_computed;
                total_stats.ranges_total += stats.ranges_total;
                total_stats.ranges_skipped += stats.ranges_skipped;
                total_stats.postings_skipped += stats.postings_skipped;
                total_stats.seek_comparisons += stats.seek_comparisons;
                total_stats.heap_updates += stats.heap_updates;
                for hit in hits {
                    let entry = best.entry(hit.doc_id).or_insert(f32::NEG_INFINITY);
                    if hit.score > *entry {
                        *entry = hit.score;
                    }
                }
                continue;
            }
            // Логика целиком исполняется физическим планом: fallback к
            // "всем документам" или глобальное исключение Not-терминов
            // разрушали бы AND/OR/NOT семантику.
            let candidate = evaluate_plan(&ast_to_plan(&interpretation.expr), &eval_ctx);
            let is_excluded = candidate.excluded;
            let (mut allowed, excluded) = if is_excluded {
                (
                    base_sorted.clone().unwrap_or_default(),
                    Some(candidate.docs),
                )
            } else {
                (candidate.docs, None)
            };
            if !is_excluded {
                if let Some(base) = &base_sorted {
                    allowed.retain(|doc| base.binary_search(doc).is_ok());
                }
            }
            let mut terms = Vec::new();
            self.collect_expr_terms(&interpretation.expr, &mut terms);

            if terms.is_empty() {
                let docs = if let Some(excluded) = &excluded {
                    let universe = base_sorted
                        .clone()
                        .unwrap_or_else(|| (0..self.index.doc_count() as u32).collect());
                    universe
                        .into_iter()
                        .filter(|doc| excluded.binary_search(doc).is_err())
                        .collect::<Vec<_>>()
                } else {
                    allowed
                };
                for doc_index in &docs {
                    let doc_id = self.index.doc_ids()[*doc_index as usize];
                    best.entry(doc_id).or_insert(0.0);
                }
                continue;
            }

            let allowed_ref = if is_excluded && base_sorted.is_none() {
                None
            } else {
                Some(allowed.as_slice())
            };
            let mode = positive_daat_mode(&interpretation.expr);
            let (hits, stats) = search_daat_with_stats(
                &self.index,
                &terms,
                k,
                mode,
                allowed_ref,
                excluded.as_deref(),
            );
            total_stats.postings_visited += stats.postings_visited;
            total_stats.scores_computed += stats.scores_computed;
            total_stats.ranges_total += stats.ranges_total;
            total_stats.ranges_skipped += stats.ranges_skipped;
            total_stats.postings_skipped += stats.postings_skipped;
            total_stats.seek_comparisons += stats.seek_comparisons;
            total_stats.heap_updates += stats.heap_updates;
            for hit in hits {
                let score = hit.score * weight;
                let entry = best.entry(hit.doc_id).or_insert(f32::NEG_INFINITY);
                if score > *entry {
                    *entry = score;
                }
            }
            // OR с структурированным фильтром: документ, удовлетворяющий
            // только фильтру, должен остаться в выдаче с нулевой текстовой
            // оценкой. Ограничиваем число добавляемых ID, чтобы не обходить
            // каждый раз весь каталог.
            if mode == DaatMode::Or && !is_excluded && k > 0 {
                // Нулевые оценки тоже участвуют в Top-K: Limited heap
                // выбирает k минимальных doc_id без произвольного среза.
                let mut zero_heap = TopKHeap::new(k);
                for &doc_index in &allowed {
                    zero_heap.push(HeapItem {
                        doc_index: doc_index as usize,
                        doc_id: self.index.doc_ids()[doc_index as usize],
                        score: 0.0,
                    });
                }
                for item in zero_heap.finish() {
                    best.entry(item.doc_id).or_insert(0.0);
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
        (hits, total_stats)
    }

    /// Термины для BM25F-оценки. Логика AND/OR/NOT уже исполнена планом,
    /// поэтому сюда собираются только поисковые слова, не ограничения.
    fn collect_expr_terms(&self, expr: &QueryExpr, out: &mut Vec<String>) {
        match expr {
            QueryExpr::Term(term) => out.push(term.clone()),
            QueryExpr::Phrase(terms) => out.extend(terms.iter().cloned()),
            QueryExpr::Entity(id) => {
                if let Some(entity) = self.knowledge.entity_by_id(*id) {
                    // Сущность: только каноническое имя. Псевдонимы не
                    // должны превращаться в AND-обязательные термины.
                    out.extend(crate::document::tokenize(&entity.canonical_name));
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

/// Режим DAAT определяется положительной структурой выражения:
/// OR внутри AND означает, что термины объединяются, а не пересекаются.
fn positive_daat_mode(expr: &QueryExpr) -> DaatMode {
    match expr {
        QueryExpr::Or(_) => DaatMode::Or,
        QueryExpr::And(parts) => {
            if parts
                .iter()
                .any(|part| positive_daat_mode(part) == DaatMode::Or)
            {
                DaatMode::Or
            } else {
                DaatMode::And
            }
        }
        _ => DaatMode::And,
    }
}

fn collect_relations<'a>(expr: &'a QueryExpr, out: &mut Vec<&'a RelationQuery>) {
    match expr {
        QueryExpr::Relation(query) => out.push(query),
        QueryExpr::And(parts) | QueryExpr::Or(parts) => {
            for part in parts {
                collect_relations(part, out);
            }
        }
        _ => {}
    }
}

fn relation_evidence(
    relations: &[&RelationQuery],
    document: &Document,
    knowledge: &KnowledgeIndex,
) -> f32 {
    if relations.is_empty() {
        return 0.0;
    }
    for query in relations {
        let key = match query.relation {
            RelationType::Alternative => "alternative_to",
            RelationType::Compatible => "compatible_with",
            RelationType::Component => "component_of",
            RelationType::Hosts => "hosts",
        };
        let source_names: Vec<String> = knowledge
            .entity_by_id(query.source)
            .map(|entity| {
                let mut names = vec![entity.canonical_name.clone()];
                names.extend(entity.aliases.iter().cloned());
                names
            })
            .unwrap_or_default();
        let holds = document.attributes.iter().any(|(name, value)| {
            name == key
                && matches!(value, crate::document::AttributeValue::Text(target) if {
                    let target_tokens = document::tokenize(&fold_name(target));
                    source_names.iter().any(|source| {
                        document::tokenize(&fold_name(source))
                            .iter()
                            .any(|token| target_tokens.contains(token))
                    })
                })
        });
        if holds {
            return 1.0;
        }
    }
    0.0
}

#[derive(Clone, Copy)]
enum FastMode {
    And,
    Or,
}

fn collect_plain_term(expr: &QueryExpr, out: &mut Vec<String>) -> bool {
    match expr {
        QueryExpr::Term(term) => {
            out.push(term.clone());
            true
        }
        _ => false,
    }
}

/// Распознаёт выражения, которые исполняются без HashSet и evaluator.
fn fast_text_expr(expr: &QueryExpr) -> Option<(FastMode, Vec<String>, Vec<String>)> {
    match expr {
        QueryExpr::Term(term) => Some((FastMode::And, vec![term.clone()], Vec::new())),
        QueryExpr::And(parts) => {
            let mut terms = Vec::new();
            let mut excluded = Vec::new();
            for part in parts {
                match part {
                    QueryExpr::Term(term) => terms.push(term.clone()),
                    QueryExpr::Not(inner) => {
                        if !collect_plain_term(inner, &mut excluded) {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
            Some((FastMode::And, terms, excluded))
        }
        QueryExpr::Or(parts) => {
            let mut terms = Vec::new();
            for part in parts {
                if !collect_plain_term(part, &mut terms) {
                    return None;
                }
            }
            Some((FastMode::Or, terms, Vec::new()))
        }
        _ => None,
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
