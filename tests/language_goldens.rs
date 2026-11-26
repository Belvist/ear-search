use ear_search::language::{
    normalize, swap_keyboard_layout, transliterate_cyrillic, transliterate_latin, Context,
    Interpretation, Transform,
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
