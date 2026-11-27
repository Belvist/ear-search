//! EAR Product Prefix Engine — префиксные подсказки по реальному каталогу.
//!
//! Индекс хранит нормализованные последовательности токенов в `BTreeMap`.
//! Каждый ключ помечен полем-источником (артикул, понятие товара, начало
//! названия, категория, бренд, параметр, описание): совпадение знает, откуда
//! оно пришло. Подсказки ранжируются по важности поля, а не по сырой
//! популярности — короткий префикс «сер» не должен поднимать серый цвет
//! клавиатуры выше серверов, категорий и брендов.
//!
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
use std::ops::Range;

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
/// Сколько токенов описания индексируем (описание — самый слабый источник).
const MAX_DESCRIPTION_TOKENS: usize = 24;

/// Точный артикул: самый сильный сигнал.
pub const PRIORITY_EXACT_SKU: i32 = 100;
/// Основное понятие товара — корень реальной категории («Серверы»).
pub const PRIORITY_CONCEPT: i32 = 95;
/// Синоним для основного понятия (совместимость с именами контракта).
#[allow(dead_code)]
pub const PRIORITY_MAIN_CONCEPT: i32 = PRIORITY_CONCEPT;
/// Начало названия товара.
pub const PRIORITY_TITLE_START: i32 = 90;
/// Категория: полный путь и дочерние сегменты.
pub const PRIORITY_CATEGORY: i32 = 85;
/// Бренд и модель.
pub const PRIORITY_BRAND_MODEL: i32 = 80;
/// Синонимы для бренда/модели (совместимость с именами контракта).
#[allow(dead_code)]
pub const PRIORITY_BRAND: i32 = PRIORITY_BRAND_MODEL;
#[allow(dead_code)]
pub const PRIORITY_MODEL: i32 = PRIORITY_BRAND_MODEL;
/// Слово внутри названия товара.
pub const PRIORITY_TITLE_WORD: i32 = 60;
/// Технический параметр, включая цвет.
pub const PRIORITY_PARAM: i32 = 25;
/// Синоним для технического параметра (совместимость с именами контракта).
#[allow(dead_code)]
pub const PRIORITY_TECH_PARAM: i32 = PRIORITY_PARAM;
/// Описание товара.
pub const PRIORITY_DESCRIPTION: i32 = 10;

/// Поле-источник совпадения. Порядок вариантов задаёт порядок ключей внутри
/// одного набора токенов; первым должен идти самый слабый источник — он
/// используется как нижняя граница `BTreeMap::range`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Field {
    Description,
    Param,
    TitleWord,
    BrandModel,
    Category,
    /// Категория, приписанная товару (отдельный ключ, чтобы не вытеснить
    /// одноимённую подсказку-категорию из лимита записей на ключ).
    ProductCategory,
    TitleStart,
    Concept,
    /// Понятие категории, приписанное товару.
    ProductConcept,
    ExactSku,
}

impl Field {
    fn priority(self) -> i32 {
        match self {
            Field::Description => PRIORITY_DESCRIPTION,
            Field::Param => PRIORITY_PARAM,
            Field::TitleWord => PRIORITY_TITLE_WORD,
            Field::BrandModel => PRIORITY_BRAND_MODEL,
            Field::Category | Field::ProductCategory => PRIORITY_CATEGORY,
            Field::TitleStart => PRIORITY_TITLE_START,
            Field::Concept | Field::ProductConcept => PRIORITY_CONCEPT,
            Field::ExactSku => PRIORITY_EXACT_SKU,
        }
    }
}

/// Ключ индекса: токены плюс метка поля. Токены идут первыми, чтобы все поля
/// одного префикса оставались подряд и range-поиск работал как раньше.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    tokens: Vec<String>,
    field: Field,
}

/// Вид подсказки. Порядок вариантов задаёт вторичный ключ ранжирования.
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
    /// Важность поля, через которое подсказка совпала с этим префиксом.
    pub priority: i32,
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
    keys: BTreeMap<Key, Vec<usize>>,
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

            // Товар: название, артикул, параметры, описание и категория ведут
            // на одну подсказку, но с разной меткой поля.
            let display = if title.is_empty() { sku } else { title };
            let product = index.entry(SuggestionKind::Product, display);
            touched.insert(product);
            if !title.is_empty() {
                let tokens = tokenize(title);
                index.add_keys(&tokens, product, true, 0..1, Field::TitleStart);
                index.add_keys(&tokens, product, false, 1..MAX_KEY_STARTS, Field::TitleWord);
            }
            if !sku.is_empty() {
                index.add_keys(&tokenize(sku), product, false, 0..2, Field::ExactSku);
            }
            for value in product_params(document) {
                index.add_keys(&tokenize(value), product, false, 0..2, Field::Param);
            }
            let description: Vec<String> = tokenize(&document.description)
                .into_iter()
                .take(MAX_DESCRIPTION_TOKENS)
                .collect();
            if !description.is_empty() {
                index.add_keys(&description, product, false, 0..2, Field::Description);
            }

            if let Some(vendor) = vendor {
                let brand = index.entry(SuggestionKind::Brand, vendor.trim());
                touched.insert(brand);
                index.add_keys(
                    &tokenize(vendor.trim()),
                    brand,
                    true,
                    0..2,
                    Field::BrandModel,
                );
            }
            // Модель индексируется и без бренда: это тот же уровень важности.
            for value in model_values(document) {
                index.add_keys(&tokenize(value), product, false, 0..2, Field::BrandModel);
            }

            if let Some(category) = category_path {
                let category = category.trim();
                let segments: Vec<&str> = category
                    .split('/')
                    .map(str::trim)
                    .filter(|segment| !segment.is_empty())
                    .collect();
                let full = index.entry(SuggestionKind::Category, category);
                touched.insert(full);
                index.add_keys(&tokenize(category), full, true, 0..2, Field::Category);

                // Реальная иерархия каталога: корень — понятие товара
                // («Серверы»), остальные сегменты — уточняющие категории.
                // Незавершённое слово «серв» должно находить оба уровня.
                for (position, segment) in segments.iter().enumerate() {
                    let field = if position == 0 {
                        Field::Concept
                    } else {
                        Field::Category
                    };
                    let product_field = if position == 0 {
                        Field::ProductConcept
                    } else {
                        Field::ProductCategory
                    };
                    let tokens = tokenize(segment);
                    index.add_keys(&tokens, product, true, 0..2, product_field);
                    if *segment != category {
                        let leaf = index.entry(SuggestionKind::Category, segment);
                        touched.insert(leaf);
                        index.add_keys(&tokens, leaf, true, 0..2, field);
                    }
                }

                if let Some(root) = segments.first() {
                    if let Some(vendor) = vendor {
                        let query_text = format!("{} {}", root, vendor.trim());
                        let query = index.entry(SuggestionKind::Query, &query_text);
                        touched.insert(query);
                        index.add_keys(&tokenize(&query_text), query, true, 0..2, Field::Category);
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
    /// последний — по префиксу в `BTreeMap`. Итог сортируется по важности
    /// совпавшего поля, затем по виду, популярности и тексту.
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

        // Для каждой подсказки запоминаем максимальную важность поля среди
        // всех совпавших ключей: одно и то же слово может прийти и из названия,
        // и из описания — решает более сильный источник.
        let mut found: BTreeMap<usize, i32> = BTreeMap::new();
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
            .map(|(id, priority)| {
                let entry = &self.entries[id];
                Suggestion {
                    text: entry.text.clone(),
                    kind: entry.kind,
                    doc_ids: entry.doc_ids.clone(),
                    popularity: entry.popularity,
                    priority,
                }
            })
            .collect();
        result.sort_by(|left, right| {
            right
                .priority
                .cmp(&left.priority)
                .then_with(|| left.kind.cmp(&right.kind))
                .then_with(|| right.popularity.cmp(&left.popularity))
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
        found: &mut BTreeMap<usize, i32>,
        visits: &mut usize,
    ) {
        // `Field::Description` — младший вариант, поэтому ключи с любым
        // другим полем для тех же токенов попадут в диапазон.
        let lower_key = Key {
            tokens: lower.to_vec(),
            field: Field::Description,
        };
        let mut last_tokens: Option<&Vec<String>> = None;
        for (key, ids) in self.keys.range(lower_key..) {
            if !key.tokens.starts_with(exact) {
                // Ключи с этим префиксом идут подряд в порядке BTreeMap.
                break;
            }
            // Метки полей не считаем за отдельные просмотренные ключи:
            // бюджет задан для токенов, как и до введения меток.
            if last_tokens != Some(&key.tokens) {
                if *visits >= MAX_KEY_VISITS {
                    return;
                }
                *visits += 1;
                last_tokens = Some(&key.tokens);
            }
            if let Some(partial) = partial {
                match key.tokens.get(exact.len()) {
                    Some(token) if token.starts_with(partial) => {}
                    _ => continue,
                }
            }
            let priority = key.field.priority();
            for &id in ids {
                let best = found.entry(id).or_insert(0);
                if priority > *best {
                    *best = priority;
                }
            }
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

    /// Добавляет короткие ключи с заданных стартовых позиций поля.
    fn add_keys(
        &mut self,
        tokens: &[String],
        entry_id: usize,
        aliases: bool,
        starts: Range<usize>,
        field: Field,
    ) {
        let end = starts.end.min(tokens.len());
        for start in starts.start..end {
            for len in 1..=MAX_KEY_TOKENS.min(tokens.len() - start) {
                let mut key = tokens[start..start + len].to_vec();
                Self::insert_key(&mut self.keys, key.clone(), field, entry_id);
                if aliases && start == 0 {
                    if let Some(alternatives) = self.aliases.get(&key[0]) {
                        for alternative in alternatives {
                            key[0] = alternative.clone();
                            Self::insert_key(&mut self.keys, key.clone(), field, entry_id);
                        }
                        key[0] = tokens[start].clone();
                    }
                }
            }
        }
    }

    fn insert_key(
        keys: &mut BTreeMap<Key, Vec<usize>>,
        tokens: Vec<String>,
        field: Field,
        entry_id: usize,
    ) {
        let entries = keys.entry(Key { tokens, field }).or_default();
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

fn model_values(document: &Document) -> Vec<&str> {
    const MODEL_KEYS: &[&str] = &["model", "модель", "model_name", "modelname"];
    document
        .attributes
        .iter()
        .filter(|(key, _)| {
            MODEL_KEYS
                .iter()
                .any(|expected| key.eq_ignore_ascii_case(expected))
        })
        .filter_map(|(_, value)| match value {
            AttributeValue::Text(text) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect()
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
        "model",
        "модель",
        "model_name",
        "modelname",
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
