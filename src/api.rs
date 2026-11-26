//! Поисковый API: разные интерпретации, жёсткие фильтры и выбираемый план.

use crate::document::{self, documents_fingerprint, Document};
use crate::execution::wand::search_wand;
use crate::index::numeric::{CategoryIndex, NumericIndex, NumericRange};
use crate::index::{Hit, Index, IndexError};
use crate::language::dictionary::TermDictionary;
use crate::language::{self, Context, MIN_ALTERNATIVE_CONFIDENCE};
use crate::optimizer::{self, ExecutionPlan, SearchMethod};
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
        let price_index = NumericIndex::build(&documents, "price");
        let category_index = CategoryIndex::build(&documents);
        Ok(Self {
            documents,
            index,
            dictionary,
            price_index,
            category_index,
        })
    }

    /// Обычный поиск с фильтрами по умолчанию и ограничением Top-20.
    pub fn search(&self, raw_query: &str, context: Context) -> Vec<Hit> {
        self.search_with(raw_query, context, &SearchFilters::default(), DEFAULT_TOP_K)
            .hits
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

        let plan = optimizer::choose_plan(&self.index, &plan_terms, k);
        let allowed = self.allowed_doc_ids(filters);

        // При жёстких фильтрах нельзя усекать до k до проверки ограничений:
        // иначе подходящие документы теряются. Получаем весь список и обрезаем
        // после фильтрации (стоимость плана растёт — это осознанный выбор).
        let execution_k = if allowed.is_some() {
            self.index.doc_count()
        } else {
            k
        };
        let mut best: BTreeMap<u64, f32> = BTreeMap::new();
        for (terms, weight) in plans {
            for hit in self.execute(&terms, execution_k, plan.method) {
                if allowed
                    .as_ref()
                    .is_some_and(|set| !set.contains(&hit.doc_id))
                {
                    continue;
                }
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
        SearchOutcome { hits, plan }
    }

    fn execute(&self, terms: &[String], k: usize, method: SearchMethod) -> Vec<Hit> {
        match method {
            SearchMethod::Inverted => self.index.search_bm25f(terms),
            SearchMethod::TopK => self.index.search_top_k(terms, k),
            SearchMethod::Wand => search_wand(&self.index, terms, k),
        }
    }

    fn allowed_doc_ids(&self, filters: &SearchFilters) -> Option<HashSet<u64>> {
        if filters.price.is_none() && filters.categories.is_empty() {
            return None;
        }
        let mut allowed: Option<HashSet<u64>> = None;
        if let Some(range) = filters.price {
            let set: HashSet<u64> = self
                .price_index
                .matches(&range)
                .into_iter()
                .map(|doc_index| self.index.doc_ids()[doc_index as usize])
                .collect();
            allowed = Some(set);
        }
        if !filters.categories.is_empty() {
            let set: HashSet<u64> = self
                .category_index
                .matches(&filters.categories)
                .into_iter()
                .map(|doc_index| self.index.doc_ids()[doc_index as usize])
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

fn rebuild(documents: &[Document], index_path: &Path) -> Result<Index, EngineError> {
    let index = Index::build(documents);
    storage::write_snapshot(index_path, &index.to_bytes())?;
    Ok(index)
}
