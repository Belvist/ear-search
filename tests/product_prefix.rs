//! Интеграционные тесты индекса префиксов товаров.
//!
//! Исходник подключается напрямую через `#[path]`, чтобы тесты не зависели
//! от регистрации модуля в `src/suggest/mod.rs` (интеграция делается отдельно).
//! `pub use` на корне создаёт те же пути `crate::document` / `crate::language`,
//! которые использует модуль внутри библиотеки.

pub use ear_search::document;
pub use ear_search::language;

#[path = "../src/suggest/product_prefix.rs"]
mod product_prefix;

use document::{AttributeValue, Document};
use product_prefix::{ProductPrefixIndex, Suggestion, SuggestionKind};

fn document(
    id: u64,
    title: &str,
    sku: &str,
    category: &str,
    vendor: &str,
    params: &[(&str, &str)],
) -> Document {
    let mut attributes = Vec::new();
    if !vendor.is_empty() {
        attributes.push(("vendor".to_owned(), AttributeValue::Text(vendor.to_owned())));
    }
    if !sku.is_empty() {
        attributes.push((
            "vendor_code".to_owned(),
            AttributeValue::Text(sku.to_owned()),
        ));
    }
    if !category.is_empty() {
        attributes.push((
            "category_path".to_owned(),
            AttributeValue::Text(category.to_owned()),
        ));
    }
    attributes.extend(
        params
            .iter()
            .map(|(key, value)| ((*key).to_owned(), AttributeValue::Text((*value).to_owned()))),
    );
    Document {
        id,
        title: title.to_owned(),
        sku: sku.to_owned(),
        description: String::new(),
        category: category.to_owned(),
        attributes,
    }
}

fn fixtures() -> Vec<Document> {
    vec![
        document(
            1,
            "Сервер Dell PowerEdge R740",
            "DELL-R740",
            "Серверы / Стойкие",
            "Dell",
            &[("memory", "DDR4")],
        ),
        document(
            2,
            "Сервер Dell PowerEdge R640",
            "DELL-R640",
            "Серверы / Стойкие",
            "Dell",
            &[("тип", "server")],
        ),
        document(
            3,
            "Сервер HPE ProLiant DL380",
            "HPE-DL380",
            "Серверы / Стойкие",
            "HPE",
            &[],
        ),
        document(
            4,
            "Сервер Lenovo ThinkSystem SR650",
            "LEN-SR650",
            "Серверы / Стойкие",
            "Lenovo",
            &[],
        ),
        document(
            5,
            "Оперативная память DDR4 16ГБ Kingston",
            "KVR16",
            "Комплектующие / Память",
            "Kingston",
            &[("объём", "16 ГБ")],
        ),
        document(
            6,
            "Оперативная память DDR5 32ГБ Corsair",
            "CMK32",
            "Комплектующие / Память",
            "Corsair",
            &[("объём", "32 ГБ")],
        ),
        document(
            7,
            "Модуль памяти DDR4 8ГБ",
            "M8DDR4",
            "Комплектующие / Память",
            "Samsung",
            &[("тип", "память")],
        ),
        document(
            8,
            "Ноутбук Lenovo ThinkPad X1",
            "LEN-X1",
            "Ноутбуки / Бизнес",
            "Lenovo",
            &[("экран", "14")],
        ),
        document(
            9,
            "Ноутбук Lenovo IdeaPad 5",
            "LEN-IP5",
            "Ноутбуки / Бизнес",
            "Lenovo",
            &[],
        ),
        document(
            10,
            "Ноутбук ASUS ZenBook 14",
            "ASUS-ZB14",
            "Ноутбуки / Бизнес",
            "ASUS",
            &[],
        ),
        document(
            11,
            "Антивирус Касперский 2026",
            "KAV-2026",
            "ПО / Антивирусы",
            "Kaspersky",
            &[("лицензия", "год")],
        ),
        document(
            12,
            "Kaspersky Endpoint Security",
            "KES-2026",
            "ПО / Антивирусы",
            "Kaspersky",
            &[],
        ),
        document(
            13,
            "Серверное оборудование Supermicro",
            "SYS-621P-TRT",
            "Серверы / Стойкие",
            "Supermicro",
            &[("формфактор", "2U")],
        ),
        document(
            14,
            "Сервер Supermicro SYS-621P-TRT",
            "SYS-621P-TRT",
            "Серверы / Стойкие",
            "Supermicro",
            &[],
        ),
        document(
            15,
            "Роутер MikroTik RB4011",
            "RB4011",
            "Сеть / Роутеры",
            "MikroTik",
            &[],
        ),
        document(
            16,
            "Коммутатор Cisco 2960",
            "WS2960",
            "Сеть / Коммутаторы",
            "Cisco",
            &[],
        ),
        document(
            17,
            "Процессор Intel Xeon Gold",
            "XEON-G",
            "Комплектующие / Процессоры",
            "Intel",
            &[("ядра", "16")],
        ),
        document(
            18,
            "Видеокарта NVIDIA RTX 4090",
            "RTX4090",
            "Комплектующие / Видеокарты",
            "NVIDIA",
            &[],
        ),
        document(
            19,
            "SSD Samsung 980 Pro 1ТБ",
            "MZVLB",
            "Комплектующие / Диски",
            "Samsung",
            &[("объём", "1 ТБ")],
        ),
        document(
            20,
            "Серверная платформа Dell R750",
            "DELL-R750",
            "Серверы / Стойкие",
            "Dell",
            &[],
        ),
    ]
}

fn texts(suggestions: &[Suggestion]) -> Vec<String> {
    suggestions.iter().map(|s| s.text.clone()).collect()
}

fn all_doc_ids(suggestions: &[Suggestion]) -> Vec<u64> {
    let mut ids: Vec<u64> = suggestions
        .iter()
        .flat_map(|s| s.doc_ids.iter().copied())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn find<'a>(suggestions: &'a [Suggestion], text: &str) -> &'a Suggestion {
    suggestions
        .iter()
        .find(|s| s.text == text)
        .unwrap_or_else(|| panic!("нет подсказки {text:?} в {:?}", texts(suggestions)))
}

#[test]
fn incomplete_last_word_matches_dell_servers() {
    let index = ProductPrefixIndex::build(&fixtures());
    let result = index.suggest("сервер del", 20);
    assert!(!result.is_empty());
    assert_eq!(find(&result, "Серверы Dell").kind, SuggestionKind::Query);
    let ids = all_doc_ids(&result);
    for id in [1, 2, 20] {
        assert!(ids.contains(&id), "ожидался сервер Dell id={id}: {ids:?}");
    }
    assert!(!ids.contains(&15), "роутер не должен попасть в ответ");
    assert!(
        result
            .iter()
            .any(|s| s.kind == SuggestionKind::Product && s.text.contains("Dell")),
        "ожидалась подсказка-товар: {:?}",
        texts(&result)
    );
}

#[test]
fn incomplete_last_word_matches_memory() {
    let index = ProductPrefixIndex::build(&fixtures());
    let result = index.suggest("оперативная пам", 20);
    let ids = all_doc_ids(&result);
    assert!(ids.contains(&5), "{:?}", texts(&result));
    assert!(ids.contains(&6), "{:?}", texts(&result));
    assert!(ids.iter().all(|id| [5, 6, 7].contains(id)));
}

#[test]
fn brand_prefix_finds_kaspersky() {
    let index = ProductPrefixIndex::build(&fixtures());
    let result = index.suggest("каспер", 20);
    let ids = all_doc_ids(&result);
    assert!(ids.contains(&11), "{:?}", texts(&result));
    assert!(ids.contains(&12), "{:?}", texts(&result));
    assert!(
        result.iter().any(|s| s.kind == SuggestionKind::Brand),
        "ожидалась подсказка бренда: {:?}",
        texts(&result)
    );
}

#[test]
fn sku_prefix_finds_exact_model() {
    let index = ProductPrefixIndex::build(&fixtures());
    let result = index.suggest("sys-621", 20);
    let ids = all_doc_ids(&result);
    assert!(ids.contains(&13), "{:?}", texts(&result));
    assert!(ids.contains(&14), "{:?}", texts(&result));
    assert!(!ids.contains(&4));
}

#[test]
fn incomplete_last_word_finds_lenovo_laptops() {
    let index = ProductPrefixIndex::build(&fixtures());
    let result = index.suggest("ноут len", 20);
    assert_eq!(find(&result, "Ноутбуки Lenovo").kind, SuggestionKind::Query);
    let ids = all_doc_ids(&result);
    assert!(ids.contains(&8), "{:?}", texts(&result));
    assert!(ids.contains(&9), "{:?}", texts(&result));
    assert!(!ids.contains(&4), "сервер Lenovo не ноутбук");
}

#[test]
fn short_prefix_does_not_apply_aggressive_correction() {
    let index = ProductPrefixIndex::build(&fixtures());
    let result = index.suggest("de", 20);
    assert!(!result.is_empty());
    assert!(
        result
            .iter()
            .all(|s| s.text.to_lowercase().contains("dell")),
        "короткий префикс не должен порождать далёкие варианты: {:?}",
        texts(&result)
    );
    assert!(index.suggest("к", 20).len() <= 20);
}

#[test]
fn typo_layout_and_transliteration_in_earlier_tokens() {
    let index = ProductPrefixIndex::build(&fixtures());
    for prefix in ["сервре del", "cthdth del", "serwer del"] {
        let ids = all_doc_ids(&index.suggest(prefix, 20));
        assert!(ids.contains(&1), "{prefix}: {ids:?}");
        assert!(ids.contains(&2), "{prefix}: {ids:?}");
    }
}

#[test]
fn safe_synonyms_from_language_normalize() {
    let index = ProductPrefixIndex::build(&fixtures());
    let memory = all_doc_ids(&index.suggest("оперативка пам", 20));
    assert!(memory.contains(&5), "{memory:?}");
    assert!(memory.contains(&6), "{memory:?}");
    let servers = all_doc_ids(&index.suggest("сервак del", 20));
    assert!(servers.contains(&1), "{servers:?}");
}

#[test]
fn vendor_sku_params_and_category_path_are_indexed() {
    let index = ProductPrefixIndex::build(&fixtures());
    assert!(all_doc_ids(&index.suggest("king", 20)).contains(&5));
    assert!(all_doc_ids(&index.suggest("kvr", 20)).contains(&5));
    assert!(all_doc_ids(&index.suggest("xeon", 20)).contains(&17));
    assert!(all_doc_ids(&index.suggest("стойкие", 20)).contains(&1));
}

#[test]
fn ranking_is_deterministic_and_doc_ids_are_capped() {
    let docs = fixtures();
    let forward = ProductPrefixIndex::build(&docs);
    let mut reversed = docs.clone();
    reversed.reverse();
    let backward = ProductPrefixIndex::build(&reversed);

    for prefix in ["сервер del", "ноут len", "каспер", "память", "de"] {
        assert_eq!(
            forward.suggest(prefix, 20),
            backward.suggest(prefix, 20),
            "prefix: {prefix}"
        );
    }
    for suggestion in forward.suggest("сервер del", 20) {
        assert!(suggestion.doc_ids.len() <= 8);
        assert!(suggestion.doc_ids.windows(2).all(|w| w[0] < w[1]));
        assert!(suggestion.popularity >= suggestion.doc_ids.len());
    }

    let many: Vec<Document> = (0..30)
        .map(|i| {
            document(
                100 + i,
                &format!("Сервер Dell PowerEdge R{}", 700 + i),
                &format!("DELL-R{}", 700 + i),
                "Серверы / Стойкие",
                "Dell",
                &[],
            )
        })
        .collect();
    let big = ProductPrefixIndex::build(&many);
    let big_result = big.suggest("dell", 20);
    let brand = find(&big_result, "Dell");
    assert_eq!(brand.popularity, 30);
    assert_eq!(brand.doc_ids, (100..108).collect::<Vec<u64>>());
    assert_eq!(
        brand,
        find(
            &ProductPrefixIndex::build(&many.iter().rev().cloned().collect::<Vec<_>>())
                .suggest("dell", 20),
            "Dell"
        )
    );
}

#[test]
fn ranking_order_and_all_kinds() {
    let index = ProductPrefixIndex::build(&fixtures());
    let result = index.suggest("dell", 20);
    assert_eq!(result[0].kind, SuggestionKind::Query);
    assert_eq!(result[0].text, "Серверы Dell");
    assert_eq!(result[1].kind, SuggestionKind::Brand);
    assert_eq!(result[1].text, "Dell");
    assert!(result[2..]
        .iter()
        .all(|suggestion| suggestion.kind == SuggestionKind::Product));
    let product_texts = texts(&result[2..]);
    let mut sorted = product_texts.clone();
    sorted.sort();
    assert_eq!(
        product_texts, sorted,
        "равные популярности ломаются текстом"
    );

    let category = index.suggest("стойкие", 20);
    assert!(category.iter().any(|suggestion| {
        suggestion.kind == SuggestionKind::Category && suggestion.text == "Серверы / Стойкие"
    }));
}

#[test]
fn limit_and_missing_prefix() {
    let index = ProductPrefixIndex::build(&fixtures());
    assert!(index.suggest("", 20).is_empty());
    assert!(index.suggest("   ", 20).is_empty());
    assert!(index.suggest("zzzzz", 20).is_empty());
    assert!(index.suggest("сервер del", 0).is_empty());
    let limited = index.suggest("сервер del", 2);
    assert_eq!(limited.len(), 2);
    assert_eq!(limited, index.suggest("сервер del", 20)[..2]);
    let empty = ProductPrefixIndex::build(&[]);
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert!(empty.suggest("dell", 10).is_empty());
    assert!(!index.is_empty());
    assert_ne!(index.len(), 0);
}
