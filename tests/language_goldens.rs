use ear_search::document::Document;
use ear_search::index::Index;
use ear_search::language::correction::CorrectionIndex;
use ear_search::language::dictionary::TermDictionary;
use ear_search::language::{
    normalize, normalize_with, normalize_with_index, swap_keyboard_layout, transliterate_cyrillic,
    transliterate_latin, Context, Interpretation, Transform,
};

fn has(alternatives: &[Interpretation], text: &str, transform: Transform) -> bool {
    alternatives
        .iter()
        .any(|item| item.text == text && item.transform == transform)
}

#[test]
fn keyboard_layout_cthdth_becomes_server() {
    let result = normalize("cthdth", Context::default());
    assert_eq!(result.original, "cthdth");
    assert_eq!(result.canonical, "сервер");
    assert!(has(&result.alternatives, "cthdth", Transform::Original));
}

#[test]
fn transposition_servre_becomes_server() {
    let result = normalize("сервре", Context::default());
    assert_eq!(result.canonical, "сервер");
    assert!(has(&result.alternatives, "сервре", Transform::Original));
    assert!(result
        .selected
        .iter()
        .any(|item| item.transform == Transform::Damerau && item.text == "сервер"));
}

#[test]
fn slang_terms_get_canonical_interpretations() {
    let server = normalize("сервак", Context::default());
    assert_eq!(server.canonical, "серверное оборудование");
    assert!(has(&server.alternatives, "сервак", Transform::Original));

    let ram = normalize("оперативка", Context::default());
    assert_eq!(ram.canonical, "ram");
    assert!(has(&ram.alternatives, "оперативка", Transform::Original));

    let windows = normalize("винда", Context::default());
    assert_eq!(windows.canonical, "windows");
    assert!(has(&windows.alternatives, "винда", Transform::Original));
}

#[test]
fn units_and_price_multiplier() {
    let memory = normalize("64гб", Context::default());
    assert_eq!(memory.canonical, "64 GB");
    assert!(has(&memory.alternatives, "64гб", Transform::Original));

    let price = normalize("300к", Context { price: true });
    assert_eq!(price.canonical, "300000");
    assert!(has(&price.alternatives, "300к", Transform::Original));

    let no_context = normalize("300к", Context::default());
    assert_eq!(no_context.canonical, "300к");
    assert!(has(
        &no_context.alternatives,
        "300000",
        Transform::Multiplier
    ));
}

#[test]
fn decimal_values_are_not_mistaken_for_typos() {
    let memory = normalize("1.5гб", Context::default());
    assert_eq!(memory.canonical, "1.5 GB");

    let comma = normalize("0,3к", Context { price: true });
    assert_eq!(comma.canonical, "300");

    let fraction = normalize("1.005к", Context { price: true });
    assert_eq!(fraction.canonical, "1005");
}

#[test]
fn negation_phrase_is_preserved_for_the_compiler() {
    let result = normalize("без подписки", Context::default());
    assert_eq!(result.original, "без подписки");
    assert_eq!(result.canonical, "без подписки");
}

/// Тест-векторы портированы из textnorm_test.go Earflow
/// (SHA 736ebc54f748ac29f8ff0502463f29453c0d4846).
#[test]
fn earflow_normalize_query_vectors() {
    assert_eq!(
        normalize("  Ёжик   в   тумане  ", Context::default()).canonical,
        "ежик в тумане"
    );
    assert_eq!(
        normalize("Tell më", Context::default()).canonical,
        "tell me"
    );
    assert_eq!(
        normalize("Lifëstylë", Context::default()).canonical,
        "lifestyle"
    );
    assert_eq!(
        normalize("Café Déjà Vu", Context::default()).canonical,
        "cafe deja vu"
    );
}

#[test]
fn earflow_query_length_is_capped_but_original_kept() {
    let raw = "д".repeat(121);
    let result = normalize(&raw, Context::default());
    assert_eq!(result.original.chars().count(), 121);
    assert_eq!(result.canonical.chars().count(), 120);
}

#[test]
fn earflow_keyboard_layout_vectors() {
    assert_eq!(swap_keyboard_layout("ghbdtn"), "привет");
    assert_eq!(swap_keyboard_layout("привет"), "ghbdtn");
    assert_eq!(swap_keyboard_layout("`"), "ё");
    assert_eq!(swap_keyboard_layout("юбка"), ".,rf");
    assert_eq!(swap_keyboard_layout("жара"), ";fhf");
    assert_eq!(swap_keyboard_layout("Привет"), "Ghbdtn");
    assert_eq!(swap_keyboard_layout("123"), "");
    assert_eq!(normalize("ghbdtn", Context::default()).canonical, "привет");
}

#[test]
fn earflow_transliteration_vectors() {
    assert_eq!(transliterate_cyrillic("Платина"), "platina");
    assert_eq!(transliterate_cyrillic("yeat"), "");
    assert_eq!(transliterate_latin("platina"), "платина");
    assert_eq!(transliterate_latin("skally milano"), "скалли милано");
    assert_eq!(transliterate_latin("scally milano"), "скалли милано");
    assert_eq!(transliterate_latin("zhara"), "жара");
    assert_eq!(transliterate_latin("café"), "кафé");
    assert_eq!(
        transliterate_cyrillic(&"д".repeat(121)).chars().count(),
        120
    );
}

/// Каталог из реальных категорий, производителей и продуктовых линий.
fn catalogue() -> (TermDictionary, CorrectionIndex) {
    let titles = [
        "Сервер Dell R760",
        "Ноутбук Lenovo ThinkPad",
        "Модуль памяти Kingston DDR4 16 ГБ",
        "Антивирус Kaspersky Endpoint",
        "Ноутбук Acer Aspire",
        "Сканер FineReader",
        "Точка доступа WiFi",
        "Программа 1С:Предприятие",
        "1C Программа",
        "Файнридер для сканирования",
    ];
    let documents: Vec<Document> = titles
        .iter()
        .enumerate()
        .map(|(id, title)| Document {
            id: id as u64 + 1,
            title: (*title).to_string(),
            sku: String::new(),
            description: String::new(),
            category: "каталог".to_string(),
            attributes: Vec::new(),
        })
        .collect();
    let index = Index::build(&documents);
    let dictionary = TermDictionary::from_index(&index);
    let correction = CorrectionIndex::from_terms(dictionary.all_terms().map(str::to_string));
    (dictionary, correction)
}

fn has_selected(result: &ear_search::language::NormalizedQuery, text: &str) -> bool {
    result.selected.iter().any(|item| item.text == text)
}

#[test]
fn punctuation_layout_variant_before_tokenization() {
    let (dictionary, correction) = catalogue();
    // `yjen,er` — «ноутбук», набранный английской раскладкой: запятая —
    // это клавиша «б». Размеченный до токенизации вариант сохраняет её.
    let result = normalize_with_index("yjen,er", Context::default(), &dictionary, &correction);
    assert_eq!(result.original, "yjen,er");
    assert_eq!(result.canonical, "ноутбук");
    assert!(has(&result.alternatives, "yjen", Transform::Original));
    assert!(has(&result.alternatives, "er", Transform::Original));
    assert!(has(
        &result.alternatives,
        "ноутбук",
        Transform::KeyboardLayout
    ));
    // Точный пример из дефекта: запятая не теряется при замене раскладки.
    assert!(swap_keyboard_layout("yjene,er").contains('б'));
}

#[test]
fn layout_is_validated_against_catalogue() {
    let (dictionary, correction) = catalogue();
    // Без подтверждения каталогом исправление не должно вытеснять исходник.
    let empty = TermDictionary::default();
    let no_correction = CorrectionIndex::default();
    let result = normalize_with_index("yjen,er", Context::default(), &empty, &no_correction);
    assert_ne!(result.canonical, "ноутбук");

    let confirmed = normalize_with_index("yjen,er", Context::default(), &dictionary, &correction);
    assert_eq!(confirmed.canonical, "ноутбук");
}

#[test]
fn layout_works_in_both_directions_and_keeps_original() {
    let (dictionary, correction) = catalogue();
    let ru = normalize_with_index("ноутбук", Context::default(), &dictionary, &correction);
    assert_eq!(ru.canonical, "ноутбук");
    // Обратная раскладка не подтверждена каталогом: вариант сохранён с
    // пониженной уверенностью и не вытесняет исходную форму.
    assert!(has(&ru.alternatives, "yjen", Transform::KeyboardLayout));
    assert!(has(&ru.alternatives, "er", Transform::KeyboardLayout));
    assert!(ru
        .alternatives
        .iter()
        .any(|item| item.text == "yjen" && item.confidence < 0.6));

    let en = normalize_with_index("yjen,er", Context::default(), &dictionary, &correction);
    assert_eq!(en.canonical, "ноутбук");
    assert!(has(&en.alternatives, "yjen", Transform::Original));
    assert!(has(&en.alternatives, "er", Transform::Original));

    let baseline_ru = normalize("привет", Context::default());
    assert!(has(
        &baseline_ru.alternatives,
        "ghbdtn",
        Transform::Original
    ));
    let baseline_en = normalize("ghbdtn", Context::default());
    assert_eq!(baseline_en.canonical, "привет");
    assert!(has(
        &baseline_en.alternatives,
        "ghbdtn",
        Transform::Original
    ));
}

#[test]
fn correction_index_beyond_first_letter_cap() {
    let letters: Vec<char> = ('а'..='я').filter(|ch| *ch != 'ё').collect();
    let mut titles: Vec<String> = Vec::new();
    for prefix in ['а', 'б'] {
        for ch in &letters {
            // Все 66 слов короче «сервер» лексикографически и занимают
            // первые 64 слота однобуквенного ведра `candidates()`.
            titles.push(format!("серв{prefix}{ch}"));
        }
    }
    titles.push("сервер".to_string());
    let documents: Vec<Document> = titles
        .iter()
        .enumerate()
        .map(|(id, title)| Document {
            id: id as u64 + 1,
            title: (*title).to_string(),
            sku: String::new(),
            description: String::new(),
            category: "каталог".to_string(),
            attributes: Vec::new(),
        })
        .collect();
    let index = Index::build(&documents);
    let dictionary = TermDictionary::from_index(&index);
    let correction = CorrectionIndex::from_terms(dictionary.all_terms().map(str::to_string));

    let legacy = normalize_with("сервре", Context::default(), &dictionary);
    assert_ne!(legacy.canonical, "сервер");

    let full = normalize_with_index("сервре", Context::default(), &dictionary, &correction);
    assert_eq!(full.canonical, "сервер");
    assert!(has_selected(&full, "сервер"));
    assert!(has(&full.alternatives, "сервре", Transform::Original));
}

#[test]
fn sku_and_technical_tokens_are_protected() {
    let (dictionary, correction) = catalogue();
    for (sku, expected) in [
        ("SYS-621P-TRT", "sys 621p trt"),
        ("DDR4", "ddr4"),
        ("R760", "r760"),
        ("1C", "1c"),
    ] {
        let result = normalize_with_index(sku, Context::default(), &dictionary, &correction);
        assert_eq!(result.canonical, expected, "SKU {sku} was corrupted");
        assert!(!result_has(&result, "SYS-621P-TRT"));
        assert!(!result_has(&result, "ддр4"));
    }
    // Единицы нормализуются, но раскладка и опечатка SKU не применяются.
    let memory = normalize_with_index("64GB", Context::default(), &dictionary, &correction);
    assert_eq!(memory.canonical, "64 GB");
    assert!(!result_has(&memory, "64GБ"));

    // `1s` — написание SKU; каталожный «1с» остаётся только вариантом.
    let one_s = normalize_with_index("1s", Context::default(), &dictionary, &correction);
    assert_eq!(one_s.canonical, "1s");
    assert!(has(&one_s.alternatives, "1с", Transform::Transliteration));
}

fn result_has(result: &ear_search::language::NormalizedQuery, text: &str) -> bool {
    has(&result.alternatives, text, Transform::KeyboardLayout)
        || has(&result.alternatives, text, Transform::Transliteration)
        || has(&result.alternatives, text, Transform::Damerau)
}

#[test]
fn aliases_follow_general_rules_and_catalogue() {
    let (dictionary, correction) = catalogue();
    for (raw, expected) in [
        ("Леново", "lenovo"),
        ("Кингстон", "kingston"),
        ("Касперски Ендпоинт", "kaspersky endpoint"),
        ("Асер Аспайр", "acer aspire"),
        ("вайфай", "wifi"),
        ("FineReader", "finereader"),
        ("Файнридер", "файнридер"),
    ] {
        let result = normalize_with_index(raw, Context::default(), &dictionary, &correction);
        assert_eq!(result.canonical, expected, "alias {raw}");
        for token in ear_search::document::tokenize(&raw.to_lowercase()) {
            assert!(
                has(&result.alternatives, &token, Transform::Original),
                "original {token} lost for {raw}"
            );
        }
    }
    // Технические обозначения остаются в исходном написании, но получают
    // проверенный каталогом вариант другой письменности.
    let ddr = normalize_with_index("ДДР4", Context::default(), &dictionary, &correction);
    assert_eq!(ddr.canonical, "ддр4");
    assert!(has(&ddr.alternatives, "ddr4", Transform::Transliteration));

    let one_c = normalize_with_index("1с", Context::default(), &dictionary, &correction);
    assert!(has(&one_c.alternatives, "1c", Transform::Transliteration));
    let one_s = normalize_with_index("1s", Context::default(), &dictionary, &correction);
    assert!(has(&one_s.alternatives, "1с", Transform::Transliteration));
}

#[test]
fn fuzzy_alias_never_outranks_exact_catalogue_alias() {
    let titles = [
        "Ноутбук Acer Aspire",
        "Ноутбук Asus Zenbook",
        "Ноутбук Ascon",
        "Ноутбук Asrock",
    ];
    let documents: Vec<Document> = titles
        .iter()
        .enumerate()
        .map(|(id, title)| Document {
            id: id as u64 + 1,
            title: (*title).to_string(),
            sku: String::new(),
            description: String::new(),
            category: "каталог".to_string(),
            attributes: Vec::new(),
        })
        .collect();
    let index = Index::build(&documents);
    let dictionary = TermDictionary::from_index(&index);
    let correction = CorrectionIndex::from_terms(dictionary.all_terms().map(str::to_string));
    let result = normalize_with_index("Асер", Context::default(), &dictionary, &correction);
    let selected: Vec<&str> = result
        .selected
        .iter()
        .map(|item| item.text.as_str())
        .collect();
    assert!(
        selected.contains(&"acer"),
        "selected={selected:?}, canonical={}",
        result.canonical
    );
    assert!(
        !selected.contains(&"asus"),
        "fuzzy alias overtook exact: selected={selected:?}"
    );
}
