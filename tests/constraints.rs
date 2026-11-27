//! Тесты жёстких ограничений запроса.
//!
//! Используется публичный путь `ear_search::compiler::constraints`: это
//! позволяет показать RED, временно отключив регистрацию модуля интегратором.

use ear_search::compiler::constraints::{
    document_satisfies, extract_constraints, violation_reason, QueryConstraints,
};
use ear_search::document::{AttributeValue, Document};

fn text(key: &str, value: &str) -> (String, AttributeValue) {
    (key.to_string(), AttributeValue::Text(value.to_string()))
}

fn number(key: &str, value: f64, unit: &str) -> (String, AttributeValue) {
    (
        key.to_string(),
        AttributeValue::Number {
            value,
            unit: unit.to_string(),
        },
    )
}

fn document(
    id: u64,
    title: &str,
    sku: &str,
    description: &str,
    attributes: Vec<(String, AttributeValue)>,
) -> Document {
    Document {
        id,
        title: title.to_string(),
        sku: sku.to_string(),
        description: description.to_string(),
        category: "Серверное оборудование / Серверы".to_string(),
        attributes,
    }
}

fn plain(attributes: Vec<(String, AttributeValue)>) -> Document {
    document(1, "Сервер", "SRV-1", "", attributes)
}

// --- Извлечение типа памяти ------------------------------------------------

#[test]
fn ddr5_is_extracted_from_server_query() {
    assert_eq!(
        extract_constraints("сервер DDR5").memory_type.as_deref(),
        Some("ddr5")
    );
}

#[test]
fn ddr4_is_extracted_from_server_query() {
    assert_eq!(
        extract_constraints("сервер DDR4").memory_type.as_deref(),
        Some("ddr4")
    );
}

#[test]
fn ddr_case_and_layout_variants_are_equivalent() {
    let lower = extract_constraints("сервер ddr5");
    let upper = extract_constraints("SERVER DDR5");
    let spaced = extract_constraints("сервер DDR 5");
    let layout = extract_constraints("сервер ввк5");
    assert_eq!(lower.memory_type.as_deref(), Some("ddr5"));
    assert_eq!(upper.memory_type.as_deref(), Some("ddr5"));
    assert_eq!(spaced.memory_type.as_deref(), Some("ddr5"));
    assert_eq!(layout.memory_type.as_deref(), Some("ddr5"));
}

#[test]
fn memory_type_typo_is_corrected() {
    assert_eq!(
        extract_constraints("сервер DDRS").memory_type.as_deref(),
        Some("ddr5")
    );
}

#[test]
fn query_ddr5_is_accepted_by_confirmed_document() {
    let c = extract_constraints("сервер DDR5");
    let doc = plain(vec![text("Тип памяти", "DDR5")]);
    assert!(document_satisfies(&c, &doc));
    assert_eq!(violation_reason(&c, &doc), None);
}

#[test]
fn query_ddr5_is_accepted_by_ddr5_in_title() {
    let c = extract_constraints("сервер DDR5");
    let doc = document(2, "Сервер DDR5 32 GB", "R760", "", vec![]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn query_ddr5_rejects_document_that_says_ddr4() {
    let c = extract_constraints("сервер DDR5");
    let doc = plain(vec![text("Тип памяти", "DDR4")]);
    assert!(!document_satisfies(&c, &doc));
    assert_eq!(violation_reason(&c, &doc), Some("memory_type_mismatch"));
}

#[test]
fn query_ddr5_rejects_document_without_memory_type() {
    let c = extract_constraints("сервер DDR5");
    let doc = plain(vec![text("vendor", "Dell")]);
    assert_eq!(violation_reason(&c, &doc), Some("memory_type_missing"));
}

#[test]
fn query_ddr4_rejects_document_that_says_ddr5() {
    let c = extract_constraints("сервер DDR4");
    let doc = plain(vec![text("Тип памяти", "DDR5")]);
    assert_eq!(violation_reason(&c, &doc), Some("memory_type_mismatch"));
}

#[test]
fn contradictory_memory_types_are_not_a_confirmation() {
    let c = extract_constraints("сервер DDR5");
    let doc = document(
        3,
        "Сервер DDR5",
        "R760",
        "",
        vec![text("Тип памяти", "DDR4")],
    );
    assert_eq!(violation_reason(&c, &doc), Some("memory_type_mismatch"));
}

// --- Извлечение объёма памяти ---------------------------------------------

#[test]
fn glued_gb_is_extracted() {
    assert_eq!(extract_constraints("сервер 64гб").memory_gb, Some(64.0));
}

#[test]
fn spaced_gb_is_extracted() {
    assert_eq!(extract_constraints("сервер 64 gb").memory_gb, Some(64.0));
}

#[test]
fn uppercase_gb_and_decimal_are_extracted() {
    assert_eq!(extract_constraints("сервер 1.5GB").memory_gb, Some(1.5));
    assert_eq!(extract_constraints("сервер 64 ГБ").memory_gb, Some(64.0));
}

#[test]
fn memory_gb_is_confirmed_by_numeric_attribute() {
    let c = extract_constraints("сервер 64 gb");
    let doc = plain(vec![number("memory", 64.0, "ГБ")]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn memory_gb_is_confirmed_by_text_attribute() {
    let c = extract_constraints("сервер 64гб");
    let doc = plain(vec![text("Объем памяти", "64 ГБ")]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn memory_gb_is_confirmed_by_title_token() {
    let c = extract_constraints("сервер 64гб");
    let doc = document(4, "Модуль памяти DDR5 64 ГБ", "KVR64", "", vec![]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn different_memory_gb_fails() {
    let c = extract_constraints("сервер 64гб");
    let doc = plain(vec![number("memory", 32.0, "ГБ")]);
    assert_eq!(violation_reason(&c, &doc), Some("memory_gb_mismatch"));
}

#[test]
fn missing_memory_gb_fails() {
    let c = extract_constraints("сервер 64гб");
    assert_eq!(
        violation_reason(&c, &plain(vec![])),
        Some("memory_gb_missing")
    );
}

#[test]
fn storage_gb_is_not_ram_confirmation() {
    let c = extract_constraints("сервер 64гб");
    let doc = plain(vec![number("ssd", 64.0, "GB")]);
    assert_eq!(violation_reason(&c, &doc), Some("memory_gb_missing"));
}

// --- Извлечение цены -------------------------------------------------------

#[test]
fn price_max_is_extracted_from_abbreviated_thousands() {
    assert_eq!(
        extract_constraints("сервер до 300к").price_max,
        Some(300_000.0)
    );
}

#[test]
fn price_max_is_extracted_from_full_number() {
    assert_eq!(
        extract_constraints("сервер до 300000").price_max,
        Some(300_000.0)
    );
    assert_eq!(
        extract_constraints("сервер до 300 000 руб").price_max,
        Some(300_000.0)
    );
}

#[test]
fn cheaper_document_passes_price_gate() {
    let c = extract_constraints("сервер до 300к");
    let doc = plain(vec![number("price", 250_000.0, "RUB")]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn expensive_document_fails_price_gate() {
    let c = extract_constraints("сервер до 300к");
    let doc = plain(vec![number("price", 400_000.0, "RUB")]);
    assert_eq!(violation_reason(&c, &doc), Some("price_exceeded"));
}

#[test]
fn price_missing_fails_price_gate() {
    let c = extract_constraints("сервер до 300к");
    let doc = plain(vec![text("price", "price_missing")]);
    assert_eq!(violation_reason(&c, &doc), Some("price_missing"));
}

#[test]
fn no_price_info_fails_price_gate() {
    let c = extract_constraints("сервер до 300к");
    assert_eq!(violation_reason(&c, &plain(vec![])), Some("price_missing"));
}

#[test]
fn absent_price_constraint_never_checks_price() {
    let c = extract_constraints("сервер");
    assert_eq!(c.price_max, None);
    let doc = plain(vec![text("price", "price_missing")]);
    assert!(document_satisfies(&c, &doc));
}

// --- Исключения ------------------------------------------------------------

#[test]
fn explicit_exclusion_is_extracted() {
    assert_eq!(
        extract_constraints("сервер не DEPO").exclusions,
        vec!["depo".to_string()]
    );
}

#[test]
fn without_subscription_is_extracted_as_stem() {
    let c = extract_constraints("сервер без подписки");
    assert!(c.exclusions.iter().any(|item| item.starts_with("подписк")));
}

#[test]
fn exclusion_matches_vendor_field() {
    let c = extract_constraints("сервер не DEPO");
    let doc = plain(vec![text("vendor", "DEPO")]);
    assert_eq!(violation_reason(&c, &doc), Some("exclusion_present"));
}

#[test]
fn exclusion_matches_description_morphology() {
    let c = extract_constraints("сервер без подписки");
    let doc = document(5, "Windows Server", "WIN", "лицензия с подпиской", vec![]);
    assert_eq!(violation_reason(&c, &doc), Some("exclusion_present"));
}

#[test]
fn exclusion_does_not_match_partial_token() {
    let c = extract_constraints("сервер не HP");
    let doc = plain(vec![text("vendor", "HPE")]);
    assert!(document_satisfies(&c, &doc));
}

// --- Бренд, модель, SKU ----------------------------------------------------

#[test]
fn brand_is_extracted_and_confirmed_in_vendor() {
    let c = extract_constraints("сервер Dell");
    assert_eq!(c.brand.as_deref(), Some("dell"));
    let doc = plain(vec![text("vendor", "Dell")]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn brand_only_in_title_is_not_a_confirmation() {
    let c = extract_constraints("сервер Dell");
    let doc = document(6, "Сервер Dell", "R760", "", vec![]);
    assert_eq!(violation_reason(&c, &doc), Some("brand_missing"));
}

#[test]
fn sku_is_extracted_and_confirmed() {
    let c = extract_constraints("SYS-621P-TRT");
    assert_eq!(c.sku.as_deref(), Some("SYS-621P-TRT"));
    assert!(c.model.is_none());
    let doc = document(7, "Сервер Supermicro", "SYS-621P-TRT", "", vec![]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn partially_different_sku_fails() {
    let c = extract_constraints("SYS-621P-TRT");
    let doc = document(8, "Сервер Supermicro", "SYS-620P-TRT", "", vec![]);
    assert_eq!(violation_reason(&c, &doc), Some("sku_missing"));
}

#[test]
fn model_is_confirmed_by_model_attribute() {
    let c = extract_constraints("сервер PowerEdge R760");
    assert_eq!(c.model.as_deref(), Some("PowerEdge R760"));
    let doc = plain(vec![text("Модель", "PowerEdge R760")]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn model_only_in_title_is_not_a_confirmation() {
    let c = extract_constraints("сервер R760");
    assert_eq!(c.model.as_deref(), Some("R760"));
    let doc = document(9, "Сервер R760", "OTHER", "", vec![]);
    assert_eq!(violation_reason(&c, &doc), Some("model_missing"));
}

// --- Комбинации и детерминизм ---------------------------------------------

fn full_document(price: f64) -> Document {
    document(
        10,
        "Сервер Dell PowerEdge R760 DDR5 64 ГБ",
        "SYS-621P-TRT",
        "серверное оборудование",
        vec![
            text("vendor", "Dell"),
            text("Модель", "PowerEdge R760"),
            text("Тип памяти", "DDR5"),
            number("Объем памяти", 64.0, "ГБ"),
            number("price", price, "RUB"),
        ],
    )
}

#[test]
fn all_constraints_together_pass() {
    let c = extract_constraints("сервер DDR5 64гб до 300к не DEPO Dell SYS-621P-TRT");
    let doc = full_document(250_000.0);
    assert_eq!(c.memory_type.as_deref(), Some("ddr5"));
    assert_eq!(c.memory_gb, Some(64.0));
    assert_eq!(c.price_max, Some(300_000.0));
    assert_eq!(c.exclusions, vec!["depo".to_string()]);
    assert_eq!(c.brand.as_deref(), Some("dell"));
    assert_eq!(c.sku.as_deref(), Some("SYS-621P-TRT"));
    assert!(
        document_satisfies(&c, &doc),
        "{:?}",
        violation_reason(&c, &doc)
    );
}

#[test]
fn one_violation_in_a_combination_fails() {
    let c = extract_constraints("сервер DDR5 64гб до 300к не DEPO Dell SYS-621P-TRT");
    assert_eq!(
        violation_reason(&c, &full_document(400_000.0)),
        Some("price_exceeded")
    );
    let mut depo = full_document(250_000.0);
    depo.attributes.push(text("vendor", "DEPO"));
    assert_eq!(violation_reason(&c, &depo), Some("exclusion_present"));
}

#[test]
fn empty_constraints_accept_any_document() {
    let c = QueryConstraints::default();
    assert!(document_satisfies(&c, &plain(vec![])));
}

#[test]
fn extraction_is_deterministic() {
    for raw in [
        "сервер DDR5 64гб до 300к не DEPO Dell SYS-621P-TRT",
        "сервер без подписки",
        "SERVER DDR 5",
    ] {
        assert_eq!(
            extract_constraints(raw),
            extract_constraints(raw),
            "raw={raw}"
        );
    }
}

#[test]
fn negated_price_marker_is_a_price_not_an_exclusion() {
    let c = extract_constraints("сервер не дороже 300к");
    assert_eq!(c.price_max, Some(300_000.0));
    assert!(c.exclusions.is_empty(), "exclusions={:?}", c.exclusions);
    let doc = plain(vec![number("price", 200_000.0, "RUB")]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn nested_attribute_key_is_understood() {
    let c = extract_constraints("сервер R760");
    let doc = plain(vec![text(
        "Основные характеристики / Модель",
        "PowerEdge R760",
    )]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn brand_typed_in_ru_layout_is_confirmed() {
    let c = extract_constraints("сервер вудд");
    assert_eq!(c.brand.as_deref(), Some("dell"));
    assert!(c.model.is_none(), "model={:?}", c.model);
    let doc = plain(vec![text("vendor", "Dell")]);
    assert!(document_satisfies(&c, &doc));
}

#[test]
fn exclusion_typed_in_ru_layout_is_enforced() {
    let c = extract_constraints("сервер не вузщ");
    assert!(c.exclusions.iter().any(|item| item == "depo"));
    let doc = plain(vec![text("vendor", "DEPO")]);
    assert_eq!(violation_reason(&c, &doc), Some("exclusion_present"));
}

#[test]
fn typo_or_layout_object_query_is_not_a_model_constraint() {
    for raw in ["сервре", "аервер", "cthdth", "SERVER"] {
        let c = extract_constraints(raw);
        assert_eq!(c.model, None, "raw={raw}, model={:?}", c.model);
        assert_eq!(c.sku, None, "raw={raw}, sku={:?}", c.sku);
    }
}

#[test]
fn ddr_digits_are_not_truncated() {
    assert_eq!(
        extract_constraints("сервер DDR10").memory_type.as_deref(),
        Some("ddr10")
    );
}

#[test]
fn violation_reason_is_none_exactly_when_document_satisfies() {
    let c = extract_constraints("сервер DDR5 до 300к не DEPO");
    for doc in [
        full_document(250_000.0),
        document(
            11,
            "Сервер DDR4",
            "R760",
            "",
            vec![number("price", 100.0, "RUB")],
        ),
        plain(vec![]),
    ] {
        assert_eq!(
            document_satisfies(&c, &doc),
            violation_reason(&c, &doc).is_none(),
            "doc={}",
            doc.title
        );
    }
}

#[test]
fn lower_price_bound_is_not_inverted() {
    let c = extract_constraints("сервер дороже 300к");
    assert_eq!(c.price_min, Some(300_000.0), "c={c:?}");
    assert_eq!(c.price_max, None, "c={c:?}");
    assert!(c.exclusions.is_empty(), "c={c:?}");
    assert!(document_satisfies(
        &c,
        &plain(vec![number("price", 1_700_000.0, "RUB")])
    ));
    assert_eq!(
        violation_reason(&c, &plain(vec![number("price", 100_000.0, "RUB")])),
        Some("price_below_min")
    );
    let c = extract_constraints("сервер от 300к");
    assert_eq!(c.price_min, Some(300_000.0), "c={c:?}");
    let c = extract_constraints("сервер не дороже 300к");
    assert_eq!(c.price_max, Some(300_000.0), "c={c:?}");
    assert_eq!(c.price_min, None, "c={c:?}");
}

#[test]
fn ordinary_words_are_not_model_constraints() {
    for raw in [
        "серверная платформа asus",
        "антивирусная защита для бизнеса",
        " PO latch",
        "сервер для резервного копирования",
    ] {
        let c = extract_constraints(raw);
        assert_eq!(c.model, None, "raw={raw}, c={c:?}");
    }
    // Явная модель с цифрой остаётся жёстким ограничением.
    assert_eq!(
        extract_constraints("сервер R760").model.as_deref(),
        Some("R760")
    );
}
