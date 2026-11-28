// Разрешение товарного намерения запроса.
//
// Сначала запрос нормализуется базовым словарём `language::normalize`
// (опечатки, раскладка, синонимы, морфология, кратности `300к`), затем
// определяются **объекты** запроса (сервер, память, ПО, стойка, ...).
// Характеристики (`DDR5`, `32 ГБ`, цена, бренд, модель, исключения) не
// являются объектами: они попадают в `modifiers`, `price_max`, `brand`,
// `model` и `exclusions` и не могут подменить primary-объект.
//
// Все найденные классы сохраняются: основной в `primary`, остальные в
// `alternative_intents`. Никаких числовых id категорий: только слова из
// названия категории, заголовка и атрибутов документа.

use crate::document::tokenize;
use crate::language::correction::CorrectionIndex;
use crate::language::dictionary::TermDictionary;
use crate::language::{
    normalize, normalize_with_index, weighted_damerau_levenshtein, Context, EditWeights,
    Interpretation, NormalizedQuery, Transform, MIN_ALTERNATIVE_CONFIDENCE,
};

/// Класс товара, который хочет найти пользователь.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProductIntent {
    PhysicalServer,
    ServerSoftware,
    ServerRack,
    Memory,
    Component,
    Network,
    Workstation,
    License,
    Software,
    Service,
    Unknown,
}

/// Разрешённое намерение: объект + всё, что его уточняет.
#[derive(Clone, Debug, PartialEq)]
pub struct IntentResolution {
    pub primary: ProductIntent,
    pub modifiers: Vec<String>,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub price_max: Option<f64>,
    pub exclusions: Vec<String>,
    pub alternative_intents: Vec<ProductIntent>,
}

impl Default for IntentResolution {
    fn default() -> Self {
        Self {
            primary: ProductIntent::Unknown,
            modifiers: Vec::new(),
            brand: None,
            model: None,
            price_max: None,
            exclusions: Vec::new(),
            alternative_intents: Vec::new(),
        }
    }
}

fn fold(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|ch| if ch == 'ё' { 'е' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn words(text: &str) -> Vec<String> {
    tokenize(&fold(text))
}

fn has_phrase(tokens: &[String], phrase: &str) -> bool {
    let needle = words(phrase);
    if needle.is_empty() {
        return false;
    }
    // Однословные маркеры заданы основами (`стойк`, `лицензи`, `программ`),
    // чтобы ловить морфологические формы без словаря для каждого слова.
    if needle.len() == 1 {
        return tokens.iter().any(|token| token.starts_with(&needle[0]));
    }
    tokens
        .windows(needle.len())
        .any(|window| window == needle.as_slice())
}

fn has_stem(tokens: &[String], stem: &str) -> bool {
    tokens.iter().any(|token| token.starts_with(stem))
}

fn has_any(tokens: &[String], phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| has_phrase(tokens, phrase))
}

fn push_unique(target: &mut Vec<ProductIntent>, intent: ProductIntent) {
    if !target.contains(&intent) {
        target.push(intent);
    }
}

const SERVICE: &[&str] = &[
    "услуг",
    "сервис",
    "поддержк",
    "обучени",
    "консульт",
    "внедрен",
    "ремонт",
    "интеграц",
    "service",
    "support",
];
const LICENSE: &[&str] = &[
    "лицензи",
    "license",
    "licence",
    "ключ активац",
    "активац",
    "подписк",
    "subscription",
];
const SERVER_SOFTWARE: &[&str] = &[
    "серверное по",
    "серверные программы",
    "server software",
    "операционная система",
    "операционн система",
    "ос для сервера",
    "ос сервер",
];
const SOFTWARE: &[&str] = &[
    "программ",
    "софт",
    "software",
    "vmware",
    "windows",
    "office",
    "антивирус",
    "1с",
    "saas",
    "iaas",
    "облачн",
    "crm",
    "erp",
];
// «Rack-серверы» — физические серверы, а не стойки. В классе стоек
// оставляем только реальные шасси/стойки/монтажные комплекты.
const RACK: &[&str] = &["стойк", "шасси", "монтажн", "серверные опции"];
const NETWORK: &[&str] = &[
    "роутер",
    "маршрутизатор",
    "коммутатор",
    "сетевое оборудован",
    "router",
    "switch",
    "d-link",
    "tp-link",
];
const WORKSTATION: &[&str] = &[
    "рабочая станция",
    "workstation",
    "ноутбук",
    "лаптоп",
    "настольн компьютер",
    "настольн пк",
    "персональный компьютер",
];
const NAS: &[&str] = &[
    "nas",
    "сетевое хранилищ",
    "сетевые хранилища",
    "synology",
    "qnap",
];
const MEMORY: &[&str] = &["память", "оперативка", "ram", "dimm", "модуль памяти"];
const SERVER: &[&str] = &[
    "сервер",
    "сервак",
    "серверное оборудование",
    "серверная",
    "server",
];
const COMPONENT: &[&str] = &[
    "процессор",
    "материнск",
    "диск",
    "ssd",
    "hdd",
    "блок питани",
    "охлажд",
    "видеокарт",
    "комплектующ",
    "компонент",
];

/// Приоритет объектов: характеристики всегда ниже объектов.
const PRIORITY: &[ProductIntent] = &[
    ProductIntent::Service,
    ProductIntent::License,
    ProductIntent::ServerSoftware,
    ProductIntent::Software,
    ProductIntent::ServerRack,
    ProductIntent::Network,
    ProductIntent::Workstation,
    ProductIntent::Memory,
    ProductIntent::PhysicalServer,
    ProductIntent::Component,
];

fn detect_objects(tokens: &[String]) -> Vec<ProductIntent> {
    let mut found = Vec::new();
    if has_any(tokens, SERVICE) {
        push_unique(&mut found, ProductIntent::Service);
    }
    let license = has_any(tokens, LICENSE);
    if license {
        push_unique(&mut found, ProductIntent::License);
    }
    if has_any(tokens, SERVER_SOFTWARE) {
        push_unique(&mut found, ProductIntent::ServerSoftware);
    }
    // `серверное по` уже дало ServerSoftware: совпадение префикса `сервер`
    // не должно добавлять физический сервер.
    let server = (has_any(tokens, SERVER) || has_stem(tokens, "сервер"))
        && !has_any(tokens, SERVER_SOFTWARE);
    // `Windows` в запросе «лицензия Windows Server» или «сервер Windows» —
    // название продукта/ОС, а не самостоятельный класс ПО.
    let named_software = has_any(tokens, &["windows", "1с"]);
    if has_any(tokens, SOFTWARE)
        && (!named_software || !server)
        && (!license || has_any(tokens, &["программ", "софт", "software", "vmware"]))
    {
        push_unique(&mut found, ProductIntent::Software);
    }
    if has_any(tokens, RACK) {
        push_unique(&mut found, ProductIntent::ServerRack);
    }
    if has_any(tokens, NETWORK) {
        push_unique(&mut found, ProductIntent::Network);
    }
    if has_any(tokens, WORKSTATION) {
        push_unique(&mut found, ProductIntent::Workstation);
    }
    if has_any(tokens, NAS) {
        // В контракте нет отдельного варианта NAS: он остаётся Unknown,
        // но `intent_accepts` запрещает выдавать NAS за PhysicalServer.
        push_unique(&mut found, ProductIntent::Unknown);
    }
    if has_any(tokens, MEMORY) {
        push_unique(&mut found, ProductIntent::Memory);
    }
    if server && !license {
        push_unique(&mut found, ProductIntent::PhysicalServer);
    }
    if has_any(tokens, COMPONENT) || tokens.iter().any(|token| is_ddr(token)) {
        push_unique(&mut found, ProductIntent::Component);
    }
    found
}

fn is_ddr(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.starts_with("ddr")
        && lower[3..]
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_digit())
}

fn unit_modifier(token: &str) -> Option<String> {
    let lower = fold(token);
    for unit in ["гб", "gb", "мб", "mb", "тб", "tb"] {
        let normalized = match unit {
            "гб" => "gb",
            "мб" => "mb",
            "тб" => "tb",
            other => other,
        };
        if let Some(digits) = lower.strip_suffix(unit) {
            if !digits.is_empty() && digits.chars().all(|ch| ch.is_ascii_digit()) {
                return Some(format!("{digits}{normalized}"));
            }
        }
    }
    None
}

fn extract_modifiers(canonical: &[String], original: &[String]) -> Vec<String> {
    let mut modifiers = Vec::new();
    let mut add = |value: String| {
        if !value.is_empty() && !modifiers.contains(&value) {
            modifiers.push(value);
        }
    };
    for (index, token) in canonical.iter().enumerate() {
        if is_ddr(token) {
            add(fold(token));
        } else if let Some(modifier) = unit_modifier(token) {
            add(modifier);
        } else if token.chars().all(|ch| ch.is_ascii_digit()) {
            match canonical.get(index + 1).map(|next| fold(next)) {
                Some(unit) if matches!(unit.as_str(), "gb" | "гб" | "mb" | "мб" | "tb" | "тб") =>
                {
                    let normalized = match unit.as_str() {
                        "гб" => "gb",
                        "мб" => "mb",
                        "тб" => "tb",
                        other => other,
                    };
                    add(format!("{token}{normalized}"));
                }
                Some(next) => {
                    if let Some(unit) = unit_modifier(&next) {
                        add(format!("{token}{unit}"));
                    }
                }
                None => {}
            }
        }
    }
    for token in original {
        if is_ddr(token) {
            add(fold(token));
        } else if let Some(modifier) = unit_modifier(token) {
            add(modifier);
        }
    }
    modifiers
}

fn parse_price(token: &str) -> Option<f64> {
    let lower = fold(token);
    let (digits, multiplier) = if let Some(digits) = lower.strip_suffix('к') {
        (digits, 1000.0)
    } else if let Some(digits) = lower.strip_suffix('k') {
        (digits, 1000.0)
    } else if lower.chars().all(|ch| ch.is_ascii_digit()) {
        (lower.as_str(), 1.0)
    } else {
        return None;
    };
    digits.parse::<f64>().ok().map(|value| value * multiplier)
}

fn extract_price_max(canonical: &[String], original: &[String]) -> Option<f64> {
    const UP_TO: &[&str] = &[
        "до",
        "менее",
        "меньше",
        "не дороже",
        "up",
        "under",
        "below",
        "<",
    ];
    for tokens in [canonical, original] {
        for (index, token) in tokens.iter().enumerate() {
            if !UP_TO.iter().any(|word| fold(token) == *word) {
                continue;
            }
            for next in tokens.iter().skip(index + 1).take(2) {
                if let Some(value) = parse_price(next) {
                    return Some(value);
                }
            }
        }
    }
    None
}

const NEGATORS: &[&str] = &["не", "без", "исключая", "исключ", "except", "without"];
const NEGATION_STOP: &[&str] = &[
    "до",
    "от",
    "под",
    "для",
    "или",
    "и",
    "с",
    "with",
    "for",
    "сервер",
    "память",
];

fn extract_exclusions(original: &[String], canonical: &[String]) -> Vec<String> {
    let mut exclusions = Vec::new();
    for tokens in [original, canonical] {
        for (index, token) in tokens.iter().enumerate() {
            if !NEGATORS.iter().any(|word| fold(token) == *word) {
                continue;
            }
            for next in tokens.iter().skip(index + 1) {
                let value = fold(next);
                if value.is_empty()
                    || NEGATION_STOP.contains(&value.as_str())
                    || parse_price(next).is_some()
                {
                    break;
                }
                if value.chars().count() >= 2 && !exclusions.contains(&value) {
                    exclusions.push(value);
                }
            }
        }
    }
    exclusions
}

const BRANDS: &[&str] = &[
    "dell",
    "hpe",
    "hp",
    "lenovo",
    "kingston",
    "windows",
    "vmware",
    "microsoft",
    "cisco",
    "huawei",
    "fujitsu",
    "ibm",
    "supermicro",
    "intel",
    "amd",
    "samsung",
    "asus",
    "apple",
    "depo",
    "synology",
    "qnap",
    "d-link",
    "tp-link",
];

fn looks_like_sku(word: &str) -> bool {
    let has_digit = word.chars().any(|ch| ch.is_ascii_digit());
    let has_latin = word.chars().any(|ch| ch.is_ascii_alphabetic());
    let has_hyphen = word.contains('-');
    (has_digit && has_latin) || (has_hyphen && has_digit && word.chars().count() >= 4)
}

fn extract_brand_model(
    raw: &str,
    modifiers: &[String],
    exclusions: &[String],
    license: bool,
) -> (Option<String>, Option<String>) {
    let mut brand = None;
    let mut model = None;
    let mut previous_brand = false;
    for word in raw.split_whitespace() {
        let value = fold(word);
        if value.is_empty() {
            continue;
        }
        if BRANDS.contains(&value.as_str()) && !exclusions.contains(&value) {
            if brand.is_none() {
                brand = Some(value.clone());
            }
            previous_brand = true;
            continue;
        }
        if license && previous_brand && value == "server" && model.is_none() {
            model = Some(
                word.trim_matches(|ch: char| !ch.is_alphanumeric())
                    .to_string(),
            );
            previous_brand = false;
            continue;
        }
        previous_brand = false;
        if modifiers.contains(&value) || parse_price(word).is_some() || value.chars().count() < 3 {
            continue;
        }
        if model.is_none() && looks_like_sku(word) {
            model = Some(
                word.trim_matches(|ch: char| !ch.is_alphanumeric())
                    .to_string(),
            );
        }
    }
    (brand, model)
}

/// Разрешает намерение запроса. Языковая нормализация выполняется первой;
/// объект определятся по канонической форме, а бренд/модель/исключения —
/// по исходному написанию (чтобы сохранить регистр SKU).
pub fn resolve_intent(raw: &str) -> IntentResolution {
    resolve_intent_from_normalized(normalize(raw, Context { price: true }))
}

/// Тот же контур, но с каталожным словарём и общим индексом опечаток.
/// Вызывается поисковым ядром: раскладка, транслитерация и псевдонимы
/// проверяются одними и теми же данными каталога.
pub fn resolve_intent_indexed(
    raw: &str,
    dictionary: &TermDictionary,
    correction: &CorrectionIndex,
) -> IntentResolution {
    resolve_intent_from_normalized(normalize_with_index(
        raw,
        Context { price: true },
        dictionary,
        correction,
    ))
}

pub fn resolve_intent_from_normalized(normalized: NormalizedQuery) -> IntentResolution {
    // `price: true` включает `300к → 300000` в канонической форме.
    let canonical = words(&normalized.canonical);
    let original: Vec<String> = words(&normalized.original);
    let mut alternatives: Vec<String> = normalized
        .alternatives
        .iter()
        .map(|Interpretation { text, .. }| text.clone())
        .collect();
    // Альтернативы языкового движка тоже участвуют в разрешении: например,
    // original `сервре` остаётся рядом с каноническим `сервер`.
    alternatives.extend(original.iter().cloned());
    let alternative_tokens: Vec<String> = words(&alternatives.join(" "));

    // Исходные слова идут первыми: нормализация ломает фразы вроде
    // «серверные программы» / «ос для сервера», а они должны разрешаться.
    let mut detection_tokens = original.clone();
    for token in canonical.iter().chain(alternative_tokens.iter()) {
        if !detection_tokens.contains(token) {
            detection_tokens.push(token.clone());
        }
    }

    let modifiers = extract_modifiers(&canonical, &original);
    let price_max = extract_price_max(&canonical, &original);
    let mut exclusions = extract_exclusions(&original, &canonical);
    // Явное отрицание действует и на кросс-алфавитный псевдоним:
    // «без асер» исключает и `Acer`. Берём только близкие transliteration-
    // альтернативы, а не все слова запроса.
    let extra: Vec<String> = normalized
        .alternatives
        .iter()
        .filter(|item| {
            item.confidence >= MIN_ALTERNATIVE_CONFIDENCE
                && item.transform == Transform::Transliteration
        })
        .flat_map(|item| words(&item.text))
        .filter(|candidate| {
            candidate.chars().count() >= 3
                && exclusions.iter().any(|excluded| {
                    weighted_damerau_levenshtein(
                        &fold(excluded),
                        &fold(candidate),
                        &EditWeights::default(),
                    ) <= 1.0
                })
        })
        .collect();
    for item in extra {
        if !exclusions.contains(&item) {
            exclusions.push(item);
        }
    }

    // Любое отрицание (`без X`, `не X`) — фильтр, а не объект намерения.
    // Убираем отрицаемые слова из разрешения класса до detect_objects.
    let object_tokens: Vec<String> = detection_tokens
        .iter()
        .filter(|token| {
            let value = fold(token);
            if value == "без" || value == "не" {
                return false;
            }
            !exclusions.iter().any(|excluded| {
                let excluded = fold(excluded);
                value.contains(&excluded) || excluded.contains(&value)
            })
        })
        .cloned()
        .collect();
    let license = has_any(&object_tokens, LICENSE);
    let (brand, model) =
        extract_brand_model(&normalized.original, &modifiers, &exclusions, license);
    let mut found = detect_objects(&object_tokens);
    // «Сервер в стойку» / «rack сервер» — физический сервер в исполнении
    // стойки, а не сама стойка как товар. Класс стойки сохраняется как
    // альтернатива, но не перехватывает primary.
    let mut extra_alternatives = Vec::new();
    if detection_tokens
        .iter()
        .any(|token| fold(token).contains("rack"))
    {
        extra_alternatives.push(ProductIntent::ServerRack);
    }
    if found.contains(&ProductIntent::PhysicalServer) && found.contains(&ProductIntent::ServerRack)
    {
        found.retain(|intent| *intent != ProductIntent::ServerRack);
        extra_alternatives.push(ProductIntent::ServerRack);
    }
    let primary = PRIORITY
        .iter()
        .copied()
        .find(|intent| found.contains(intent))
        .unwrap_or(ProductIntent::Unknown);
    let mut alternative_intents: Vec<ProductIntent> = found
        .into_iter()
        .filter(|intent| *intent != primary && *intent != ProductIntent::Unknown)
        .collect();
    for intent in extra_alternatives {
        push_unique(&mut alternative_intents, intent);
    }

    IntentResolution {
        primary,
        modifiers,
        brand,
        model,
        price_max,
        exclusions,
        alternative_intents,
    }
}

fn attr_text<'a>(
    attributes: &'a [(String, crate::document::AttributeValue)],
    key: &str,
) -> Option<&'a str> {
    attributes.iter().find_map(|(name, value)| {
        if fold(name) == fold(key) {
            match value {
                crate::document::AttributeValue::Text(text) => Some(text.as_str()),
                _ => None,
            }
        } else {
            None
        }
    })
}

/// Проверяет, относится ли документ к классу товара из намерения.
///
/// Решение принимается только по словам `product_type`, `category_path`,
/// заголовка и текстовых атрибутов. Числовые id и жёстко заданные артикулы
/// не используются. Важно: `Hardware` из адаптера — широкий тип, поэтому
/// для физического сервера требуется подтверждение словом «сервер» и
/// отсутствие признаков ПО, стоек, сети, рабочих станций и NAS.
pub fn intent_accepts(
    intent: ProductIntent,
    product_type: &str,
    category_path: &str,
    title: &str,
    attributes: &[(String, crate::document::AttributeValue)],
) -> bool {
    if intent == ProductIntent::Unknown {
        return false;
    }
    let type_value = fold(product_type);
    let path = attr_text(attributes, "category_path").unwrap_or(category_path);
    let mut text = format!("{product_type} {path} {title}");
    for (key, value) in attributes {
        if let crate::document::AttributeValue::Text(value) = value {
            if matches!(
                fold(key).as_str(),
                "product_type" | "category_path" | "vendor" | "name" | "type"
            ) {
                text.push(' ');
                text.push_str(value);
            }
        }
    }
    let tokens = words(&text);
    // Тип и категория — авторитетный признак класса. `Windows`, `DDR5`, `SSD`
    // в названии физического сервера описывают конфигурацию, а не класс
    // товара, поэтому такие слова не должны переводить сервер в ПО/комплектующие.
    let class_tokens = words(&format!("{product_type} {path}"));
    let has_server_word = has_any(&tokens, SERVER) || has_stem(&tokens, "сервер");

    let is_software = type_value == "software"
        || has_any(&class_tokens, SOFTWARE)
        || (type_value != "hardware" && has_any(&tokens, SOFTWARE));
    let is_license = type_value == "license"
        || has_any(
            &tokens,
            &["лицензи", "license", "активац", "ключ активац", "подписк"],
        );
    let is_service = type_value == "service" || has_any(&tokens, SERVICE);
    let is_rack = type_value == "serverrack"
        || has_any(&class_tokens, RACK)
        || (!has_server_word && has_any(&tokens, RACK));
    let is_network = type_value == "network"
        || has_any(
            &tokens,
            &[
                "роутер",
                "маршрутизатор",
                "коммутатор",
                "сетевое оборудован",
                "router",
                "switch",
            ],
        );
    let is_nas = has_any(&tokens, NAS);
    let is_workstation = has_any(&tokens, WORKSTATION);
    let memory_markers = &["память", "оператив", "ram", "dimm"][..];
    let is_memory = type_value == "memory"
        || has_any(&class_tokens, memory_markers)
        || (!has_server_word
            && (has_any(&tokens, memory_markers) || tokens.iter().any(|token| is_ddr(token))));
    let is_component = type_value == "component"
        || type_value == "serverrack"
        || has_any(&class_tokens, COMPONENT)
        || (!has_server_word && has_any(&tokens, COMPONENT));
    let is_server = has_server_word
        && !is_software
        && !is_license
        && !is_service
        && !is_rack
        && !is_network
        && !is_nas
        && !is_workstation
        && !is_memory
        && !is_component;

    match intent {
        ProductIntent::PhysicalServer => is_server || type_value == "physicalserver",
        ProductIntent::ServerSoftware => {
            (type_value == "serversoftware" || is_software) && has_server_word && !is_license
        }
        ProductIntent::ServerRack => is_rack,
        ProductIntent::Memory => is_memory,
        ProductIntent::Component => is_component || is_memory,
        ProductIntent::Network => is_network && !is_nas,
        ProductIntent::Workstation => is_workstation,
        // Лицензия — частный случай программного продукта: в реальном фиде
        // лицензии часто лежат в категории «Серверное ПО» без слова «лицензия».
        ProductIntent::License => is_license || is_software,
        ProductIntent::Software => is_software,
        ProductIntent::Service => is_service,
        ProductIntent::Unknown => false,
    }
}
