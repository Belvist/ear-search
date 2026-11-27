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
use product_prefix::{
    ProductPrefixIndex, Suggestion, SuggestionKind, PRIORITY_BRAND_MODEL, PRIORITY_CATEGORY,
    PRIORITY_CONCEPT, PRIORITY_DESCRIPTION, PRIORITY_EXACT_SKU, PRIORITY_PARAM,
    PRIORITY_TITLE_START, PRIORITY_TITLE_WORD,
};

fn document_with_description(
    id: u64,
    title: &str,
    sku: &str,
    category: &str,
    vendor: &str,
    params: &[(&str, &str)],
    description: &str,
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
        description: description.to_owned(),
        category: category.to_owned(),
        attributes,
    }
}

fn document(
    id: u64,
    title: &str,
    sku: &str,
    category: &str,
    vendor: &str,
    params: &[(&str, &str)],
) -> Document {
    document_with_description(id, title, sku, category, vendor, params, "")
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

/// Отдельный набор для проверки приоритетов полей и коротких префиксов.
fn priority_fixtures() -> Vec<Document> {
    vec![
        document_with_description(
            100,
            "Сервер DEPO Storm 310",
            "DEPO-310",
            "Серверы / Стойкие",
            "DEPO",
            &[("память", "DDR4")],
            "",
        ),
        document_with_description(
            101,
            "Сервер Supermicro SYS-620",
            "SYS-620",
            "Серверы / Стойкие",
            "Supermicro",
            &[],
            "",
        ),
        document_with_description(
            102,
            "Серверная платформа Dell R750",
            "DELL-R750",
            "Серверы / Платформы",
            "Dell",
            &[],
            "",
        ),
        document_with_description(
            103,
            "Серверное ПО Microsoft Windows Server",
            "WSRV-2022",
            "ПО / Серверное ПО",
            "Microsoft",
            &[],
            "",
        ),
        document_with_description(
            104,
            "Сертификат SSL Sectigo",
            "SSL-SEC",
            "Сертификаты / SSL",
            "Sectigo",
            &[],
            "",
        ),
        document_with_description(
            105,
            "Клавиатура механическая Logitech",
            "LOG-KB-GRAY",
            "Периферия / Клавиатуры",
            "Logitech",
            &[("цвет", "серый")],
            "Серый корпус, тихие переключатели",
        ),
        document_with_description(
            106,
            "Сервис ИИ для аналитики",
            "AI-SVC",
            "Услуги / ИИ",
            "AI Lab",
            &[],
            "Сервис машинного обучения",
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

fn position(suggestions: &[Suggestion], text: &str) -> usize {
    suggestions
        .iter()
        .position(|s| s.text == text)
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
                &format!("SRV-{}", 700 + i),
                "Серверы / Стойкие",
                "Acme",
                &[],
            )
        })
        .collect();
    let big = ProductPrefixIndex::build(&many);
    let big_result = big.suggest("acme", 20);
    let brand = find(&big_result, "Acme");
    assert_eq!(brand.popularity, 30);
    assert_eq!(brand.doc_ids, (100..108).collect::<Vec<u64>>());
    assert_eq!(
        brand,
        find(
            &ProductPrefixIndex::build(&many.iter().rev().cloned().collect::<Vec<_>>())
                .suggest("acme", 20),
            "Acme"
        )
    );
}

#[test]
fn ranking_order_and_all_kinds() {
    let index = ProductPrefixIndex::build(&fixtures());
    let result = index.suggest("dell", 20);
    // Артикула DELL-... — точное совпадение, оно сильнее категории и бренда.
    assert_eq!(result[0].priority, PRIORITY_EXACT_SKU);
    assert_eq!(find(&result, "Серверы Dell").priority, PRIORITY_CATEGORY);
    assert_eq!(find(&result, "Dell").priority, PRIORITY_BRAND_MODEL);
    for pair in result.windows(2) {
        assert!(
            pair[0].priority >= pair[1].priority,
            "приоритеты не убывают"
        );
        if pair[0].priority == pair[1].priority {
            assert!(
                pair[0].kind <= pair[1].kind,
                "равный приоритет ломается видом"
            );
        }
    }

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

// ------------------------------------------------ приоритеты полей (Agent B)

#[test]
fn priority_constants_match_contract() {
    assert_eq!(PRIORITY_EXACT_SKU, 100);
    assert_eq!(PRIORITY_CONCEPT, 95);
    assert_eq!(PRIORITY_TITLE_START, 90);
    assert_eq!(PRIORITY_CATEGORY, 85);
    assert_eq!(PRIORITY_BRAND_MODEL, 80);
    assert_eq!(PRIORITY_TITLE_WORD, 60);
    assert_eq!(PRIORITY_PARAM, 25);
    assert_eq!(PRIORITY_DESCRIPTION, 10);
}

/// Строит каталог из одного документа: в нём уникальный токен встречается
/// ровно в одном поле, что позволяет изолированно проверить его приоритет.
fn top_priority(document: Document, prefix: &str) -> i32 {
    let index = ProductPrefixIndex::build(&[document]);
    let result = index.suggest(prefix, 20);
    assert!(!result.is_empty(), "нет подсказки для {prefix:?}");
    result[0].priority
}

#[test]
fn priority_ordering_for_all_eight_sources() {
    let cases: [(Document, &str, i32); 8] = [
        (
            document(1, "Устройство", "ABC123", "Прочее", "V", &[]),
            "abc123",
            PRIORITY_EXACT_SKU,
        ),
        (
            document(2, "Устройство", "SKU2", "Концепты / Разное", "V", &[]),
            "концепты",
            PRIORITY_CONCEPT,
        ),
        (
            document(3, "ЗаголовокУстройства девайс", "SKU3", "Прочее", "V", &[]),
            "заголовокустройства",
            PRIORITY_TITLE_START,
        ),
        (
            document(4, "Устройство", "SKU4", "Родитель / Лист", "V", &[]),
            "лист",
            PRIORITY_CATEGORY,
        ),
        (
            document(5, "Устройство", "SKU5", "", "БрендМодель", &[]),
            "брендмодель",
            PRIORITY_BRAND_MODEL,
        ),
        (
            document(6, "Устройство ВнутриНазвания", "SKU6", "Прочее", "V", &[]),
            "внутриназвания",
            PRIORITY_TITLE_WORD,
        ),
        (
            document(
                7,
                "Устройство",
                "SKU7",
                "Прочее",
                "V",
                &[("цвет", "ПараметрТех")],
            ),
            "параметртех",
            PRIORITY_PARAM,
        ),
        (
            document_with_description(
                8,
                "Устройство",
                "SKU8",
                "Прочее",
                "V",
                &[],
                "ОписаниеТовара",
            ),
            "описаниетовара",
            PRIORITY_DESCRIPTION,
        ),
    ];

    for (doc, prefix, expected) in cases {
        assert_eq!(
            top_priority(doc, prefix),
            expected,
            "неверный приоритет источника для {prefix:?}"
        );
    }
}

#[test]
fn short_prefix_ser_ranks_product_concepts_first() {
    let index = ProductPrefixIndex::build(&priority_fixtures());
    let result = index.suggest("сер", 20);

    let top = &result[0];
    assert!(
        matches!(top.kind, SuggestionKind::Category | SuggestionKind::Product),
        "первой должна быть категория/товар, а не {top:?}"
    );
    assert!(
        top.text.to_lowercase().contains("сервер"),
        "ожидалось понятие «Серверы»: {:?}",
        texts(&result)
    );
    assert!(top.priority >= PRIORITY_CATEGORY, "{top:?}");
    assert_eq!(find(&result, "Серверы").priority, PRIORITY_CONCEPT);

    // Короткий префикс допускает несколько намерений, но они ниже понятий.
    assert!(
        result.iter().any(|s| s.text.contains("Серверное ПО")),
        "ПО должно оставаться в ответе: {:?}",
        texts(&result)
    );
    assert!(
        result.iter().any(|s| s.text.contains("Сертификат")),
        "сертификаты должны оставаться в ответе: {:?}",
        texts(&result)
    );

    // Серый цвет из параметра/описания не должен обгонять товары и категории.
    let keyboard = find(&result, "Клавиатура механическая Logitech");
    assert!(
        keyboard.priority <= PRIORITY_PARAM,
        "серый цвет получил приоритет {}: {keyboard:?}",
        keyboard.priority
    );
    assert!(
        position(&result, "Сервер DEPO Storm 310")
            < position(&result, "Клавиатура механическая Logitech")
    );
    for pair in result.windows(2) {
        assert!(pair[0].priority >= pair[1].priority, "{:?}", texts(&result));
    }
}

#[test]
fn short_prefix_serv_prefers_servers_over_ai_service() {
    let index = ProductPrefixIndex::build(&priority_fixtures());
    let result = index.suggest("серв", 20);

    assert!(
        result[0].text.to_lowercase().contains("сервер"),
        "серверная категория/товар должна быть первой: {:?}",
        texts(&result)
    );
    let depo = find(&result, "Сервер DEPO Storm 310");
    let ai = find(&result, "Сервис ИИ для аналитики");
    assert!(depo.priority >= PRIORITY_CATEGORY, "{depo:?}");
    assert!(
        ai.priority <= PRIORITY_TITLE_START,
        "AI-сервис не должен получить приоритет concepts: {ai:?}"
    );
    assert!(
        position(&result, "Сервер DEPO Storm 310") < position(&result, "Сервис ИИ для аналитики"),
        "сервер должен идти раньше AI-сервиса: {:?}",
        texts(&result)
    );
}

#[test]
fn brand_depo_is_indexed_at_brand_priority() {
    let index = ProductPrefixIndex::build(&priority_fixtures());
    let result = index.suggest("depo", 20);
    let brand = find(&result, "DEPO");
    assert_eq!(brand.kind, SuggestionKind::Brand);
    assert_eq!(brand.priority, PRIORITY_BRAND_MODEL);
}

#[test]
fn model_attribute_uses_brand_priority_without_vendor() {
    let index = ProductPrefixIndex::build(&[document(
        9,
        "Устройство",
        "SKU9",
        "",
        "",
        &[("model", "МодельТовара")],
    )]);
    let result = index.suggest("модельтовара", 20);
    assert_eq!(result[0].priority, PRIORITY_BRAND_MODEL);
}

#[test]
fn popularity_cannot_beat_field_priority() {
    let mut docs: Vec<Document> = (0..30)
        .map(|i| {
            document_with_description(
                200 + i,
                "Клавиатура механическая",
                &format!("KB-{i}"),
                "Периферия / Клавиатуры",
                "Logitech",
                &[("цвет", "серый")],
                "Серый корпус, тихие переключатели",
            )
        })
        .collect();
    docs.push(document_with_description(
        99,
        "Сервер DEPO",
        "DEPO-1",
        "Серверы / Стойкие",
        "DEPO",
        &[],
        "",
    ));
    let result = ProductPrefixIndex::build(&docs).suggest("сер", 20);

    assert!(
        result[0].text.contains("Сервер"),
        "популярный серый цвет не должен обгонять сервер: {:?}",
        texts(&result)
    );
    assert!(result[0].priority >= PRIORITY_CATEGORY);
    let gray = find(&result, "Клавиатура механическая");
    assert!(
        gray.popularity > result[0].popularity,
        "серый должен быть популярнее: gray={} top={}",
        gray.popularity,
        result[0].popularity
    );
    assert!(gray.priority <= PRIORITY_PARAM, "{gray:?}");
}
