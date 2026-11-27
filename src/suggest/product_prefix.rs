//! EAR Product Prefix Engine — префиксные подсказки по реальному каталогу.
//!
//! Индекс хранит нормализованные последовательности токенов в `BTreeMap`.
//! Запрос не перебирает документы: он строит нижнюю границу из точных
//! предыдущих токенов и читает только диапазон ключей с этим префиксом,
//! последний (недописанный) токен проверяется как префикс.
//!
//! Ключи короткие (до трёх токенов) и начинаются с каждой из первых позиций
//! поля: это позволяет найти и «сервер del», и «каспер» в названии
//! «Антивирус Касперский». Опасные исправления применяются только к
//! завершённым токенам длиной от трёх символов через `language::normalize`.

use crate::document::{tokenize, AttributeValue, Document};
use crate::language::{normalize, Context, MIN_ALTERNATIVE_CONFIDENCE};
use std::collections::{BTreeMap, BTreeSet};

/// Максимум реальных идентификаторов в одной подсказке.
pub const MAX_DOC_IDS_PER_SUGGESTION: usize = 8;
/// Максимум токенов в одном ключе.
const MAX_KEY_TOKENS: usize = 3;
/// Сколько стартовых позиций поля порождают ключи.
const MAX_KEY_STARTS: usize = 3;
/// Потолок подсказок на один ключ (защита от «популярных» ключей).
const MAX_ENTRIES_PER_KEY: usize = 24;
/// Потолок просмотренных ключей за один запрос.
const MAX_KEY_VISITS: usize = 20_000;
/// Ниже этой длины не применяем раскладку, опечатки и синонимы.
const MIN_CORRECTION_CHARS: usize = 3;
/// Сколько атрибутов товара считаем параметрами.
const MAX_PARAMS: usize = 6;

/// Вид подсказки. Порядок вариантов одновременно задаёт приоритет ранжирования.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SuggestionKind {
    Query,
    Category,
    Brand,
    Product,
}

/// Подсказка с реальными документами каталога.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// Исходная (не нормализованная) отображаемая строка.
    pub text: String,
    pub kind: SuggestionKind,
    /// Отсортированные по возрастанию id, не более [`MAX_DOC_IDS_PER_SUGGESTION`].
    pub doc_ids: Vec<u64>,
    /// Полное число документов, породивших подсказку (без обрезки `doc_ids`).
    pub popularity: usize,
}

/// Внутренняя запись: одна подсказка со всеми породившими её документами.
#[derive(Clone, Debug)]
struct Entry {
    text: String,
    kind: SuggestionKind,
    popularity: usize,
    doc_ids: Vec<u64>,
}

/// Индекс префиксов товаров по каталогу `Document`.
#[derive(Clone, Debug, Default)]
pub struct ProductPrefixIndex {
    entries: Vec<Entry>,
    identities: BTreeMap<(SuggestionKind, String), usize>,
    keys: BTreeMap<Vec<String>, Vec<usize>>,
    aliases: BTreeMap<String, Vec<String>>,
}

impl ProductPrefixIndex {
    /// Строит индекс из каталога. Фильтры и поля читаются из канонического
    /// `Document`; исходные строки остаются в подсказках без изменений.
    pub fn build(documents: &[Document]) -> Self {
        let mut index = Self {
            aliases: build_aliases(),
            ..Self::default()
        };

        for document in documents {
            let mut touched = BTreeSet::new();
            let vendor = attr_text(
                document,
                &["vendor", "brand", "бренд", "производитель", "manufacturer"],
            )
            .filter(|value| !value.trim().is_empty());
            let category_path = attr_text(document, &["category_path"])
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    (!document.category.trim().is_empty()).then_some(document.category.as_str())
                });

            let title = document.title.trim();
            let sku = document.sku.trim();
            if title.is_empty() && sku.is_empty() {
                continue;
            }

            // Товар: название, артикул и параметры ведут на одну подсказку.
            let display = if title.is_empty() { sku } else { title };
            let product = index.entry(SuggestionKind::Product, display);
            touched.insert(product);
            if !title.is_empty() {
                index.add_keys(&tokenize(title), product, true, MAX_KEY_STARTS);
            }
            if !sku.is_empty() {
                index.add_keys(&tokenize(sku), product, false, 2);
            }
            for value in product_params(document) {
                index.add_keys(&tokenize(value), product, false, 2);
            }

            if let Some(vendor) = vendor {
                let brand = index.entry(SuggestionKind::Brand, vendor.trim());
                touched.insert(brand);
                index.add_keys(&tokenize(vendor.trim()), brand, true, 2);
            }

            if let Some(category) = category_path {
                let category = category.trim();
                let full = index.entry(SuggestionKind::Category, category);
                touched.insert(full);
                index.add_keys(&tokenize(category), full, true, 2);

                // Первый сегмент пути — это тип товара («Серверы», «Ноутбуки»).
                let kind_word = category.split('/').next().unwrap_or("").trim();
                if !kind_word.is_empty() {
                    if kind_word != category {
                        let leaf = index.entry(SuggestionKind::Category, kind_word);
                        touched.insert(leaf);
                        index.add_keys(&tokenize(kind_word), leaf, true, 2);
                    }
                    if let Some(vendor) = vendor {
                        let query_text = format!("{} {}", kind_word, vendor.trim());
                        let query = index.entry(SuggestionKind::Query, &query_text);
                        touched.insert(query);
                        index.add_keys(&tokenize(&query_text), query, true, 2);
                    }
                }
            }

            // Один документ добавляется в запись один раз, даже если он дал
            // несколько ключей (название + артикул + категория).
            for id in touched {
                let entry = &mut index.entries[id];
                entry.popularity += 1;
                insert_doc_id(&mut entry.doc_ids, document.id);
            }
        }

        index
    }

    /// Возвращает до `limit` подсказок. Все завершённые токены, кроме
    /// последнего, сопоставляются точно (после безопасной нормализации),
    /// последний — по префиксу в `BTreeMap`.
    pub fn suggest(&self, prefix: &str, limit: usize) -> Vec<Suggestion> {
        if limit == 0 || prefix.trim().is_empty() {
            return Vec::new();
        }
        let raw = tokenize(prefix);
        if raw.is_empty() {
            return Vec::new();
        }

        // Пробел в конце означает, что последнее слово тоже завершено.
        let complete_words = if prefix.ends_with(char::is_whitespace) {
            raw.len()
        } else {
            raw.len() - 1
        };
        let exact_raw = &raw[..complete_words];
        // Пустой список завершённых токенов — нормальный случай для
        // однозначного префикса; он даёт нижнюю границу по первому токену.
        // Для многословного запроса пустой вариант опасен: он съедает весь
        // бюджет просмотра до того, как будет проверен точный префикс.
        let mut exact_variants = Vec::new();
        if exact_raw.is_empty() {
            exact_variants.push(Vec::new());
        } else {
            push_unique(
                &mut exact_variants,
                tokenize(&normalize(&exact_raw.join(" "), Context::default()).canonical),
            );
            push_unique(&mut exact_variants, exact_raw.to_vec());
        }

        let mut last_variants = Vec::new();
        if let Some(last) = raw.get(complete_words) {
            push_unique(&mut last_variants, vec![last.clone()]);
            // Недописанное слово не исправляем по опечаткам, но разрешаем
            // безопасную раскладку/транслитерацию для длины >= 3 символов.
            if last.chars().count() >= MIN_CORRECTION_CHARS {
                let canonical = tokenize(&normalize(last, Context::default()).canonical);
                if canonical.len() == 1 {
                    push_unique(&mut last_variants, canonical);
                }
            }
        } else {
            last_variants.push(Vec::new()); // все слова завершены
        }

        let mut found = BTreeSet::new();
        let mut visits = 0usize;
        for exact in &exact_variants {
            for last in &last_variants {
                let mut lower = exact.clone();
                if let Some(token) = last.first() {
                    lower.push(token.clone());
                }
                if lower.is_empty() {
                    continue;
                }
                self.collect_range(
                    &lower,
                    exact,
                    last.first().map(String::as_str),
                    &mut found,
                    &mut visits,
                );
                if visits >= MAX_KEY_VISITS {
                    break;
                }
            }
            if visits >= MAX_KEY_VISITS {
                break;
            }
        }

        let mut result: Vec<Suggestion> = found
            .into_iter()
            .map(|id| {
                let entry = &self.entries[id];
                Suggestion {
                    text: entry.text.clone(),
                    kind: entry.kind,
                    doc_ids: entry.doc_ids.clone(),
                    popularity: entry.popularity,
                }
            })
            .collect();
        result.sort_by(|left, right| {
            left.kind
                .cmp(&right.kind)
                .then_with(|| right.popularity.cmp(&left.popularity))
                .then_with(|| right.doc_ids.len().cmp(&left.doc_ids.len()))
                .then_with(|| left.text.cmp(&right.text))
        });
        result.truncate(limit);
        result
    }

    /// Число различных подсказок в индексе.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Читает только диапазон ключей с заданным точным префиксом.
    fn collect_range(
        &self,
        lower: &[String],
        exact: &[String],
        partial: Option<&str>,
        found: &mut BTreeSet<usize>,
        visits: &mut usize,
    ) {
        for (key, ids) in self.keys.range(lower.to_vec()..) {
            if *visits >= MAX_KEY_VISITS {
                return;
            }
            *visits += 1;
            if !key.starts_with(exact) {
                // Ключи с этим префиксом идут подряд в порядке BTreeMap.
                break;
            }
            if let Some(partial) = partial {
                match key.get(exact.len()) {
                    Some(token) if token.starts_with(partial) => {}
                    _ => continue,
                }
            }
            found.extend(ids.iter().copied());
        }
    }

    /// Создаёт или находит подсказку по идентичности `(вид, текст)`.
    fn entry(&mut self, kind: SuggestionKind, text: &str) -> usize {
        let text = text.trim();
        let identity = (kind, text.to_owned());
        if let Some(&id) = self.identities.get(&identity) {
            return id;
        }
        let id = self.entries.len();
        self.entries.push(Entry {
            text: identity.1.clone(),
            kind,
            popularity: 0,
            doc_ids: Vec::new(),
        });
        self.identities.insert(identity, id);
        id
    }

    /// Добавляет короткие ключи со всех стартовых позиций поля.
    fn add_keys(&mut self, tokens: &[String], entry_id: usize, aliases: bool, max_starts: usize) {
        for start in 0..tokens.len().min(max_starts) {
            for len in 1..=MAX_KEY_TOKENS.min(tokens.len() - start) {
                let mut key = tokens[start..start + len].to_vec();
                Self::insert_key(&mut self.keys, key.clone(), entry_id);
                if aliases && start == 0 {
                    if let Some(alternatives) = self.aliases.get(&key[0]) {
                        for alternative in alternatives {
                            key[0] = alternative.clone();
                            Self::insert_key(&mut self.keys, key.clone(), entry_id);
                        }
                        key[0] = tokens[start].clone();
                    }
                }
            }
        }
    }

    fn insert_key(keys: &mut BTreeMap<Vec<String>, Vec<usize>>, key: Vec<String>, entry_id: usize) {
        let entries = keys.entry(key).or_default();
        if entries.len() < MAX_ENTRIES_PER_KEY && !entries.contains(&entry_id) {
            entries.push(entry_id);
        }
    }
}

/// Вставляет минимальные id: результат не зависит от порядка документов.
fn insert_doc_id(doc_ids: &mut Vec<u64>, id: u64) {
    match doc_ids.binary_search(&id) {
        Ok(_) => {}
        Err(position) if position < MAX_DOC_IDS_PER_SUGGESTION => {
            doc_ids.insert(position, id);
            if doc_ids.len() > MAX_DOC_IDS_PER_SUGGESTION {
                doc_ids.pop();
            }
        }
        Err(_) => {}
    }
}

fn push_unique(target: &mut Vec<Vec<String>>, value: Vec<String>) {
    if !value.is_empty() && !target.contains(&value) {
        target.push(value);
    }
}

fn attr_text<'a>(document: &'a Document, keys: &[&str]) -> Option<&'a str> {
    document.attributes.iter().find_map(|(key, value)| {
        if keys
            .iter()
            .any(|expected| key.eq_ignore_ascii_case(expected))
        {
            match value {
                AttributeValue::Text(text) => Some(text.as_str()),
                AttributeValue::Number { .. } => None,
            }
        } else {
            None
        }
    })
}

fn product_params(document: &Document) -> Vec<&str> {
    const RESERVED: &[&str] = &[
        "price",
        "vendor",
        "vendor_code",
        "sku",
        "category",
        "category_id",
        "category_path",
        "product_type",
        "group_id",
        "url",
        "image",
        "name",
        "description",
        "id",
    ];
    document
        .attributes
        .iter()
        .filter(|(key, _)| {
            !RESERVED
                .iter()
                .any(|reserved| key.eq_ignore_ascii_case(reserved))
        })
        .filter_map(|(_, value)| match value {
            AttributeValue::Text(text) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .take(MAX_PARAMS)
        .collect()
}

/// Безопасные синонимы: только из фиксированного набора терминов и уверенных
/// альтернатив `language::normalize`. Нормализация каждого документа целиком
/// не выполняется — построение индекса остаётся линейным по каталогу.
fn build_aliases() -> BTreeMap<String, Vec<String>> {
    const GROUPS: &[&[&str]] = &[
        &["сервер", "серверы", "серверная", "сервак"],
        &["оперативная память", "оперативка", "ram", "память"],
        &["ноутбук", "ноутбуки", "ноут", "laptop"],
        &["касперский", "kaspersky", "каспер"],
    ];

    let mut aliases: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for group in GROUPS {
        let mut terms = BTreeSet::new();
        for seed in *group {
            let normalized = normalize(seed, Context::default());
            terms.insert(seed.to_lowercase());
            terms.insert(normalized.canonical);
            for alternative in &normalized.alternatives {
                if alternative.confidence >= MIN_ALTERNATIVE_CONFIDENCE
                    && alternative.text.chars().count() >= MIN_CORRECTION_CHARS
                {
                    terms.insert(alternative.text.clone());
                }
            }
        }
        let tokens: Vec<String> = terms
            .iter()
            .flat_map(|term| tokenize(term))
            .filter(|token| token.chars().count() >= MIN_CORRECTION_CHARS)
            .collect();
        for token in &tokens {
            let alternatives = aliases.entry(token.clone()).or_default();
            for other in &tokens {
                if token != other {
                    alternatives.insert(other.clone());
                }
            }
        }
    }
    aliases
        .into_iter()
        .map(|(token, alternatives)| (token, alternatives.into_iter().collect()))
        .collect()
}
