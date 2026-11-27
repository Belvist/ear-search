//! Тесты адаптера Softline. Источник адаптера подключается по `#[path]`, чтобы
//! не требовать регистрации модуля в `src/lib.rs` (адаптер не часть ядра).

#[path = "../adapters/softline/mod.rs"]
mod softline;

use std::path::Path;

use ear_search::document::{AttributeValue, Document};
use softline::{detect_gzip, import_feed, import_from_reader};

/// Фикстура: DOCTYPE с internal subset, внешняя сущность, комментарий с фейковым
/// оффером, PI, CDATA, повторяющийся `param`, маркеры и нулевая цена.
const FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE yml_catalog [
  <!ELEMENT offer (#PCDATA|name)*>
  <!ENTITY xxe SYSTEM "file:///etc/passwd">
]>
<!-- <offer id="999"><name>fake</name></offer> -->
<?process skip-me?>
<yml_catalog date="2026-11-25"><shop>
<name>store.softline.ru</name>
<currencies><currency id="RUR" rate="1"/></currencies>
<categories>
<category id="1">Серверное ПО</category>
<category id="2" parentId="1">Лицензии</category>
<category id="3">Серверы и опции</category>
</categories>
<offers>
<offer id="100" group_id="900" available="true">
<name>Server &amp; Software &#x2116; &#49;</name>
<vendor>Adobe &quot;Systems&quot;</vendor>
<vendorCode>VC-100</vendorCode>
<url>https://ex.com/a?x=1&amp;y=2</url>
<price>123.50</price>
<oldprice>200.00</oldprice>
<currencyId>RUR</currencyId>
<categoryId>2</categoryId>
<picture>https://ex.com/pic.png</picture>
<sales_notes>Скидка</sales_notes>
<description>&xxe; <![CDATA[<b>&amp; raw</b>]]> ok</description>
<param name="Язык интерфейса">Русская версия</param>
<param name="Язык интерфейса">Мультиязычный</param>
<param name="Версия">другое или отсутствует</param>
<param name="Страна">не определено</param>
<param name="Пусто"></param>
</offer>
<offer id="101" available="false">
<name>Zero Box</name>
<vendor>Other</vendor>
<categoryId>3</categoryId>
<price>0.00</price>
</offer>
</offers>
</shop></yml_catalog>
"#;

fn attr_text<'a>(document: &'a Document, key: &str) -> &'a str {
    document
        .attributes
        .iter()
        .find_map(|(name, value)| match value {
            AttributeValue::Text(text) if name == key => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing text attribute {key}"))
}

fn fixture() -> softline::ImportResult {
    import_from_reader(FIXTURE.as_bytes()).expect("fixture must parse")
}

#[test]
fn detects_gzip_signature() {
    assert!(detect_gzip(&[0x1f, 0x8b, 0x08, 0x00]));
    assert!(!detect_gzip(&[0x1f]));
    assert!(!detect_gzip(b"<?xml version=\"1.0\"?>"));
    assert!(!detect_gzip(&[]));
}

#[test]
fn parses_fixture_and_never_resolves_external_entities() {
    let import = fixture();
    assert_eq!(import.stats.offers, 2);
    assert_eq!(import.stats.categories, 3);
    assert_eq!(import.documents.len(), 2);

    let first = &import.documents[0];
    assert_eq!(first.id, 100);
    assert_eq!(first.title, "Server & Software № 1");
    assert_eq!(first.sku, "VC-100");
    assert_eq!(first.description, "&xxe; <b>&amp; raw</b> ok");
    assert!(
        !first.description.contains("root:"),
        "external entity must not load"
    );
    assert_eq!(first.category, "Серверное ПО / Лицензии");

    assert_eq!(
        import.categories.get("2").expect("category 2"),
        &vec!["Серверное ПО".to_string(), "Лицензии".to_string()]
    );
    assert_eq!(
        import.categories.get("1").expect("category 1"),
        &vec!["Серверное ПО".to_string()]
    );

    assert_eq!(attr_text(first, "offer_id"), "100");
    assert_eq!(attr_text(first, "group_id"), "900");
    assert_eq!(attr_text(first, "vendor_code"), "VC-100");
    assert_eq!(attr_text(first, "url"), "https://ex.com/a?x=1&y=2");
    assert_eq!(attr_text(first, "picture"), "https://ex.com/pic.png");
    assert_eq!(attr_text(first, "currency_id"), "RUR");
    assert_eq!(attr_text(first, "sales_notes"), "Скидка");
    assert_eq!(attr_text(first, "available"), "true");
    assert_eq!(attr_text(first, "category_path"), "Серверное ПО / Лицензии");
    assert_eq!(attr_text(first, "product_type"), "Software");
}

#[test]
fn duplicate_params_survive_and_markers_are_dropped() {
    let import = fixture();
    let first = &import.documents[0];
    let languages: Vec<&str> = first
        .attributes
        .iter()
        .filter_map(|(key, value)| match value {
            AttributeValue::Text(text) if key == "Язык интерфейса" => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(languages, vec!["Русская версия", "Мультиязычный"]);

    for dropped in ["Версия", "Страна", "Пусто"] {
        assert!(
            !first.attributes.iter().any(|(key, _)| key == dropped),
            "marker {dropped} must be skipped"
        );
    }
    assert_eq!(import.stats.params, 2);
}

#[test]
fn zero_price_is_not_free_and_identity_fields_are_separate() {
    let import = fixture();
    let first = &import.documents[0];
    match first
        .attributes
        .iter()
        .find(|(key, _)| key == "price")
        .map(|(_, value)| value)
    {
        Some(AttributeValue::Number { value, unit }) => {
            assert_eq!(*value, 123.5);
            assert_eq!(unit, "RUR");
        }
        other => panic!("expected numeric price, got {other:?}"),
    }

    let second = &import.documents[1];
    assert_eq!(attr_text(second, "offer_id"), "101");
    assert_eq!(attr_text(second, "price"), "price_missing");
    assert_eq!(attr_text(second, "available"), "false");
    assert_eq!(attr_text(second, "product_type"), "Component");
    assert_eq!(second.sku, "");
    assert!(!second.attributes.iter().any(|(key, _)| key == "group_id"));
    assert!(!second
        .attributes
        .iter()
        .any(|(key, _)| key == "vendor_code"));

    assert_eq!(import.stats.offers, 2);
    assert_eq!(import.stats.available, 1);
    assert_eq!(import.stats.zero_price, 1);
    assert_eq!(import.stats.vendors, 2);
    assert_eq!(import.stats.groups, 1);
}

#[test]
fn group_id_element_is_used_when_attribute_is_missing() {
    let xml = r#"<yml_catalog><shop><offers>
        <offer id="7"><name>Group only</name><group_id>42</group_id><price>1</price></offer>
    </offers></shop></yml_catalog>"#;
    let import = import_from_reader(xml.as_bytes()).expect("xml must parse");
    assert_eq!(attr_text(&import.documents[0], "group_id"), "42");
    assert_eq!(import.stats.groups, 1);
}

#[test]
fn gzipped_feed_uses_the_optional_gzip_tool() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    if Command::new("gzip").arg("--version").output().is_err() {
        return;
    }
    let mut compressor = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("gzip -c");
    compressor
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(FIXTURE.as_bytes())
        .expect("write fixture to gzip");
    let compressed = compressor.wait_with_output().expect("wait for gzip");
    assert!(detect_gzip(&compressed.stdout));

    let path = std::env::temp_dir().join(format!("softline-adapter-{}.gz", std::process::id()));
    std::fs::write(&path, &compressed.stdout).expect("write temporary gzip file");
    let import = import_feed(&path).expect("gzip feed must parse");
    std::fs::remove_file(&path).expect("clean up temporary gzip file");

    assert_eq!(import.stats, fixture().stats);
    assert_eq!(import.documents, fixture().documents);
}

/// Замер на настоящем фиде: `SOFTLINE_FEED=/path/to/Mindbox.yml.gz.xml \
/// cargo test --test softline_adapter -- --ignored --nocapture`.
#[test]
#[ignore = "requires SOFTLINE_FEED pointing at the real feed"]
fn real_feed_stats() {
    let Some(path) = std::env::var_os("SOFTLINE_FEED") else {
        return;
    };
    let import = import_feed(Path::new(&path)).expect("real feed must parse");
    let mut product_types: std::collections::BTreeMap<&str, usize> =
        std::collections::BTreeMap::new();
    for document in &import.documents {
        if let Some(AttributeValue::Text(kind)) = document
            .attributes
            .iter()
            .find(|(key, _)| key == "product_type")
            .map(|(_, value)| value)
        {
            *product_types.entry(kind).or_default() += 1;
        }
    }
    println!(
        "offers={} categories={} available={} zero_price={} vendors={} groups={} params={} documents={}",
        import.stats.offers,
        import.stats.categories,
        import.stats.available,
        import.stats.zero_price,
        import.stats.vendors,
        import.stats.groups,
        import.stats.params,
        import.documents.len(),
    );
    println!("product_types={product_types:?}");
    assert_eq!(import.documents.len() as u64, import.stats.offers);
}

#[test]
fn network_equipment_is_not_a_server() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<yml_catalog date="2026-11-25 14:12"><shop><categories>
<category id="1">Серверы и опции</category>
<category id="2" parentId="1">Сетевое оборудование</category>
</categories><offers>
<offer id="R1" available="true"><name>Роутер MikroTik</name><vendor>MikroTik</vendor>
<vendorCode>RB750GR3</vendorCode><categoryId>2</categoryId><price>10000</price><currencyId>RUB</currencyId>
</offer>
</offers></shop></yml_catalog>"#;
    let import = import_from_reader(xml.as_bytes()).expect("fixture import");
    let doc = &import.documents[0];
    let kind = doc
        .attributes
        .iter()
        .find(|(key, _)| key == "product_type")
        .and_then(|(_, value)| match value {
            AttributeValue::Text(text) => Some(text.as_str()),
            _ => None,
        });
    assert_eq!(kind, Some("Network"));
}
