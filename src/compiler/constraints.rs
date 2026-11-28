//! Явные (жёсткие) ограничения товарного запроса.
//!
//! Запрос сначала проходит общий языковой конвейер `language::normalize`
//! `Context { price: true }`: исправляются опечатки, раскладка, синонимы и
//! кратность цены (`300к` → `300000`). Затем из канонической формы **и** из
//! исходного написания извлекаются только явно выраженные ограничения.
//!
//! Ключевое правило: ограничение — это фильтр, а не предпочтение. Если
//! документ не подтверждает ограничение структурированным полем, он не
//! проходит. «Неизвестно» никогда не считается «подтверждено»: документ без
//! информации о типе памяти, объёме или цене не удовлетворяет запросу,
//! который явно просит эти характеристики.
//!
//! Никаких числовых id и жёстко заданных артикулов: категории и параметры
//! реального каталога — это текстовые ключи (`Тип памяти`, `Объем памяти`,
//! `Модель`), распознаваемые по словам.

use crate::document::{tokenize, AttributeValue, Document};
use crate::language::correction::CorrectionIndex;
use crate::language::dictionary::TermDictionary;
use crate::language::{
    normalize, normalize_with_index, swap_keyboard_layout, transliterate_cyrillic,
    weighted_damerau_levenshtein, Context, EditWeights, NormalizedQuery,
    MIN_ALTERNATIVE_CONFIDENCE,
};

/// Ограничения, явно выраженные в запросе. `None`/пустой список означает,
/// что ограничения нет и документ по этому измерению не проверяется.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueryConstraints {
    /// Нормализованный тип памяти: `ddr5`, `ddr4`, …
    pub memory_type: Option<String>,
    /// Объём памяти в ГБ (`64гб`, `64 gb` → `64.0`).
    pub memory_gb: Option<f64>,
    /// Верхняя граница цены (`до 300к` → `300000.0`).
    pub price_max: Option<f64>,
    /// Нижняя граница цены (`от 300к`, `дороже 300к` → `300000.0`).
    pub price_min: Option<f64>,
    /// Исключаемые слова в нормализованной (stem) форме.
    pub exclusions: Vec<String>,
    /// Бренд в нижнем регистре; подтверждается полем производителя.
    pub brand: Option<String>,
    /// Модель; подтверждается полем модели или структурированным артикулом.
    pub model: Option<String>,
    /// Артикул; подтверждается полем SKU/артикула.
    pub sku: Option<String>,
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

fn push_unique<T: PartialEq>(target: &mut Vec<T>, value: T) {
    if !target.contains(&value) {
        target.push(value);
    }
}

// Порядок важен: сначала длинные окончания, затем короткие.
const RU_INFLECTIONS: &[&str] = &[
    "ами", "ями", "ах", "ях", "ов", "ев", "ом", "ем", "ий", "ой", "ей", "ая", "ое", "ые", "ую",
    "юю", "а", "я", "у", "ю", "е", "и", "ы", "ь",
];

/// Приводит слово к основе, чтобы `подписки`, `подписка` и `подписко` давали
/// одну и ту же проверяемую форму. Латинские слова и короткие слова не
/// меняются: `hp` не должен превращаться в `h` и совпадать с `hpe`.
fn stem(word: &str) -> String {
    let value = fold(word);
    if value.chars().count() >= 5 {
        for suffix in RU_INFLECTIONS {
            if let Some(base) = value.strip_suffix(suffix) {
                if base.chars().count() >= 4 {
                    return base.to_string();
                }
            }
        }
    }
    value
}

fn parse_number(text: &str) -> Option<f64> {
    let cleaned = text.trim().replace(',', ".");
    if cleaned.is_empty() {
        return None;
    }
    let value = cleaned.parse::<f64>().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

fn parse_price_token(token: &str) -> Option<f64> {
    let lower = fold(token);
    if let Some(digits) = lower.strip_suffix('к').or_else(|| lower.strip_suffix('k')) {
        return parse_number(digits)
            .map(|value| value * 1000.0)
            .filter(|value| value.is_finite());
    }
    parse_number(&lower)
}

// ---------------------------------------------------------------------------
// Извлечение ограничений из запроса
// ---------------------------------------------------------------------------

fn ddr_value(token: &str) -> Option<String> {
    let lower = fold(token);
    // `ддр4` — кириллическая транслитерация технического обозначения, а не
    // модель. Как и `ввк4` (раскладка), оно означает DDR4.
    let digits: String = lower
        .strip_prefix("ddr")
        .or_else(|| lower.strip_prefix("ддр"))?
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    (!digits.is_empty()).then(|| format!("ddr{digits}"))
}

fn memory_type_in(tokens: &[String]) -> Option<String> {
    for (index, token) in tokens.iter().enumerate() {
        let lower = fold(token);
        if let Some(value) = ddr_value(&lower) {
            return Some(value);
        }
        if lower == "ddr" || lower == "ддр" {
            if let Some(next) = tokens.get(index + 1) {
                let digits: String = fold(next)
                    .chars()
                    .take_while(|ch| ch.is_ascii_digit())
                    .collect();
                if !digits.is_empty() {
                    return Some(format!("ddr{digits}"));
                }
            }
        }
    }
    None
}

/// Учитывает оба написания: прямое и набранное в другой раскладке
/// (`ввк5` → `ddr5`). Языковой движок чинит раскладку только для слов из
/// своего словаря, поэтому технические обозначения проверяются отдельно.
fn memory_types_from_tokens(tokens: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    if let Some(value) = memory_type_in(tokens) {
        push_unique(&mut found, value);
    }
    let swapped: Vec<String> = tokens
        .iter()
        .map(|token| {
            let converted = swap_keyboard_layout(token);
            if converted.is_empty() {
                token.clone()
            } else {
                fold(&converted)
            }
        })
        .collect();
    if let Some(value) = memory_type_in(&swapped) {
        push_unique(&mut found, value);
    }
    found
}

/// Числа с единицами `гб`/`gb`: и слитные (`64гб`), и раздельные (`64 gb`).
fn gb_in_tokens(tokens: &[String]) -> Vec<f64> {
    let mut found = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let lower = fold(token);
        for unit in ["гб", "gb"] {
            if let Some(digits) = lower.strip_suffix(unit) {
                if let Some(value) = parse_number(digits) {
                    push_unique(&mut found, value);
                }
            }
        }
        if lower
            .chars()
            .all(|ch| ch.is_ascii_digit() || ch == '.' || ch == ',')
            && !lower.is_empty()
        {
            if let Some(next) = tokens.get(index + 1) {
                if matches!(fold(next).as_str(), "гб" | "gb") {
                    if let Some(value) = parse_number(&lower) {
                        push_unique(&mut found, value);
                    }
                }
            }
        }
    }
    found
}

const UP_TO: &[&str] = &["до", "менее", "меньше", "up", "under", "below", "<"];
const FROM: &[&str] = &["от", "дороже", "более", "выше", ">", "over", "above"];

/// Извлекает ценовую границу. `upper = true` — «до/менее/не дороже»,
/// `upper = false` — «от/дороже/более». Направление не подменяется:
/// «дороже 300к» не должно превращаться в «до 300к».
fn extract_price_bound(canonical: &[String], original: &[String], upper: bool) -> Option<f64> {
    let markers: &[&str] = if upper { UP_TO } else { FROM };
    for tokens in [canonical, original] {
        for (index, token) in tokens.iter().enumerate() {
            let value = fold(token);
            // «не дороже» — двухсловный маркер верхней границы.
            let phrase_upper = upper
                && value == "не"
                && tokens
                    .get(index + 1)
                    .is_some_and(|next| fold(next) == "дороже");
            // «не дороже» — верхняя граница; отдельно «дороже» не должна
            // вычитаться как нижняя из той же фразы.
            let negated_lower =
                !upper && value == "дороже" && index > 0 && fold(&tokens[index - 1]) == "не";
            if negated_lower || (!markers.iter().any(|marker| value == *marker) && !phrase_upper) {
                continue;
            }
            let number_start = if phrase_upper { index + 2 } else { index + 1 };
            // `до 300 000` — число разбито пробелом: склеиваем соседние
            // цифровые токены, иначе ограничение считалось бы равным 300.
            let mut digits = String::new();
            for next in tokens.iter().skip(number_start).take(2) {
                let value = fold(next);
                if !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit()) {
                    digits.push_str(&value);
                    continue;
                }
                if !digits.is_empty() {
                    if let Some(price) = parse_number(&digits) {
                        return Some(price);
                    }
                    digits.clear();
                }
                if let Some(price) = parse_price_token(next) {
                    return Some(price);
                }
                break;
            }
            if !digits.is_empty() {
                if let Some(price) = parse_number(&digits) {
                    return Some(price);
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
    "server",
    "memory",
    "gb",
    "гб",
    "ddr",
    "rack",
    "дороже",
    "более",
    "менее",
    "меньше",
    "up",
    "under",
    "below",
];

fn extract_exclusions(original: &[String], canonical: &[String], raw: &[&str]) -> Vec<String> {
    let mut exclusions = Vec::new();
    // Исходные слова нужны для составных брендов (`без d-link`): общая
    // токенизация делит дефис, и `без d` теряло бы отрицание целиком.
    let raw_tokens: Vec<String> = raw.iter().map(|word| word.to_string()).collect();
    for tokens in [original, canonical, raw_tokens.as_slice()] {
        for (index, token) in tokens.iter().enumerate() {
            if !NEGATORS.iter().any(|word| fold(token) == *word) {
                continue;
            }
            // Отрицание относится к одному следующему слову: в запросе
            // `не DEPO Dell SYS-621P-TRT` исключается только DEPO, а не всё,
            // что стоит после `не`.
            if let Some(next) = tokens.get(index + 1) {
                let value = fold(next);
                if !value.is_empty()
                    && !NEGATION_STOP.contains(&value.as_str())
                    && parse_price_token(next).is_none()
                {
                    let value = stem(&value);
                    if value.chars().count() >= 2 {
                        push_unique(&mut exclusions, value);
                    }
                    // Бренд, набранный в другой раскладке (`вузщ` → `depo`),
                    // должен исключать тот же товар, что и латинское написание.
                    let swapped = swap_keyboard_layout(&fold(next));
                    if !swapped.is_empty() {
                        let swapped = fold(&swapped);
                        if BRANDS.contains(&swapped.as_str()) {
                            let value = stem(&swapped);
                            if value.chars().count() >= 2 {
                                push_unique(&mut exclusions, value);
                            }
                        }
                    }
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
    // "windows" — линейка продуктов, а не производитель: её подтверждает
    // текст запроса, а не поле vendor. Как бренд она давала пустую выдачу.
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

fn is_excluded(exclusions: &[String], value: &str) -> bool {
    exclusions.iter().any(|item| stem(item) == stem(value))
}

fn raw_word(word: &str) -> &str {
    word.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '-')
}

fn extract_brand(raw_words: &[&str], exclusions: &[String]) -> Option<String> {
    for word in raw_words {
        let clean = raw_word(word);
        if clean.is_empty() {
            continue;
        }
        let folded = fold(clean);
        let mut candidates = vec![folded.clone()];
        let swapped = swap_keyboard_layout(&folded);
        if !swapped.is_empty() {
            push_unique(&mut candidates, fold(&swapped));
        }
        for candidate in candidates {
            if BRANDS.contains(&candidate.as_str()) && !is_excluded(exclusions, &candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

const GENERIC_WORDS: &[&str] = &[
    "сервер",
    "серверное",
    "серверная",
    "server",
    "servers",
    "память",
    "memory",
    "ram",
    "ddr",
    "ddr5",
    "ddr4",
    "оперативка",
    "оборудование",
    "лицензия",
    "лицензи",
    "license",
    "программ",
    "software",
    "до",
    "от",
    "менее",
    "меньше",
    "дороже",
    "не",
    "без",
    "исключая",
    "except",
    "without",
    "gb",
    "гб",
    "шт",
    "руб",
    "rub",
    "р",
];

/// `64гб`, `1.5gb`, `32 ГБ` — это значение характеристики, а не модель.
fn is_unit_word(word: &str) -> bool {
    let value = fold(word);
    if ["гб", "gb", "мб", "mb", "тб", "tb", "руб", "rub"].contains(&value.as_str()) {
        return true;
    }
    ["гб", "gb", "мб", "mb", "тб", "tb"]
        .iter()
        .filter_map(|unit| value.strip_suffix(unit))
        .any(|digits| {
            !digits.is_empty()
                && digits
                    .chars()
                    .all(|ch| ch.is_ascii_digit() || ch == '.' || ch == ',')
        })
}

/// `42u`, `10g`, `1500va` — численное значение характеристики с единицей
/// измерения (высота стойки, скорость порта, мощность), а не модель/артикул.
fn is_characteristic_token(word: &str) -> bool {
    let value = fold(word);
    let digits: String = value.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if digits.is_empty() {
        return false;
    }
    let unit = &value[digits.len()..];
    !unit.is_empty()
        && unit.chars().all(|ch| ch.is_ascii_alphabetic())
        && [
            "g", "gb", "u", "va", "v", "w", "vt", "a", "ah", "гб", "вт", "ва", "кг",
        ]
        .contains(&unit)
}

/// Стандарты и интерфейсы — характеристики, а не идентификаторы модели.
const INTERFACE_WORDS: &[&str] = &[
    "m.2", "m2", "nvme", "sata", "sata2", "sata3", "pcie", "pci", "sas", "scsi",
];

/// `сервре`, `аервер`, `cthdth` — это исправляемые слова-объекты, а не модель.
/// Сравниваем исходное слово с каноническими токенами языкового движка:
/// точное совпадение, раскладка и одна опечатка (Дамерау — Левенштейн).
fn is_corrected_object_word(raw: &str, canonical: &[String]) -> bool {
    let value = fold(raw);
    let swapped = swap_keyboard_layout(&value);
    let weights = EditWeights::default();
    // Базовый словарь языкового движка не исправляет опечатку в первой
    // букве, поэтому объектные слова проверяются дополнительно.
    const OBJECT_FALLBACK: &[&str] = &["сервер", "память", "server", "memory", "ram"];
    canonical
        .iter()
        .map(|token| fold(token))
        .chain(OBJECT_FALLBACK.iter().map(|token| fold(token)))
        .filter(|token| GENERIC_WORDS.contains(&token.as_str()))
        .any(|token| {
            value == token
                || (!swapped.is_empty() && fold(&swapped) == token)
                || (value.chars().count() >= 4
                    && weighted_damerau_levenshtein(&value, &token, &weights) <= 1.0)
        })
}

fn looks_like_sku(word: &str) -> bool {
    let has_digit = word.chars().any(|ch| ch.is_ascii_digit());
    let has_latin = word.chars().any(|ch| ch.is_ascii_alphabetic());
    let has_hyphen = word.contains('-');
    let length = word.chars().count();
    // `SYS-621P-TRT` — явный артикул; `3470S2A` — тоже; короткое `R760` — модель.
    (has_hyphen && has_digit && length >= 4) || (has_digit && has_latin && length >= 6)
}

/// Модель — структурированный идентификатор с цифрой (`R760`), а не обычное
/// слово запроса. Иначе «платформа», «для бизнеса», «защита» стали бы
/// жёсткими ограничениями и обратили выдачу в ноль.
fn looks_like_model(word: &str) -> bool {
    if !word.chars().any(|ch| ch.is_ascii_digit()) {
        return false;
    }
    word.chars().any(|ch| ch.is_ascii_alphabetic()) || word.chars().count() >= 4
}

/// PRODUCT-line word before a model number (`PowerEdge R760`, `ThinkBook 14`):
/// internal capital letter or a known manufacturer name. An ordinary lowercase
/// word («платформа», «защита», «для бизнеса») is not a model.
fn looks_like_model_prefix(word: &str) -> bool {
    word.chars().skip(1).any(|ch| ch.is_ascii_uppercase()) || BRANDS.contains(&fold(word).as_str())
}

/// Возвращает `(model, sku)`. SKU и модель взаимоисключающи: один и тот же
/// токен не попадает в оба поля, иначе документ обязан был бы подтвердить
/// ограничение дважды.
fn extract_model_sku(
    raw_words: &[&str],
    canonical: &[String],
    brand: &Option<String>,
    exclusions: &[String],
    memory_type: &Option<String>,
) -> (Option<String>, Option<String>) {
    let mut model_words: Vec<String> = Vec::new();
    let mut sku = None;
    for (position, word) in raw_words.iter().enumerate() {
        let clean = raw_word(word);
        if clean.is_empty() || clean.chars().count() < 3 {
            continue;
        }
        let folded = fold(clean);
        let swapped = swap_keyboard_layout(&folded);
        let brand_match = brand.as_deref().is_some_and(|value| {
            stem(value) == stem(&folded)
                || (!swapped.is_empty() && stem(value) == stem(&fold(&swapped)))
        });
        if brand_match
            || is_corrected_object_word(clean, canonical)
            || is_excluded(exclusions, &folded)
            || memory_type.as_deref().is_some_and(|value| folded == *value)
            || GENERIC_WORDS.contains(&folded.as_str())
            || INTERFACE_WORDS.contains(&folded.as_str())
            || is_unit_word(clean)
            || is_characteristic_token(clean)
            || ddr_value(&folded).is_some()
            || parse_price_token(clean).is_some()
            || folded.chars().all(|ch| ch.is_ascii_digit())
        {
            continue;
        }
        if looks_like_sku(clean) {
            if sku.is_none() {
                sku = Some(clean.to_string());
            }
            continue;
        }
        if looks_like_model_prefix(clean) {
            push_unique(&mut model_words, clean.to_string());
            continue;
        }
        let explicit_marker = position > 0
            && matches!(
                fold(raw_words[position - 1]).as_str(),
                "модель" | "модели" | "model"
            );
        if explicit_marker || looks_like_model(clean) {
            push_unique(&mut model_words, clean.to_string());
        }
    }
    let model = if model_words.is_empty() {
        None
    } else {
        Some(model_words.join(" "))
    };
    (model, sku)
}

/// Извлекает все явно выраженные ограничения запроса.
pub fn extract_constraints(raw: &str) -> QueryConstraints {
    extract_constraints_from_normalized(normalize(raw, Context { price: true }))
}

/// Извлечение ограничений из того же нормализованного запроса, который
/// использует намерение: никаких независимых исправлений одного текста.
pub fn extract_constraints_indexed(
    raw: &str,
    dictionary: &TermDictionary,
    correction: &CorrectionIndex,
) -> QueryConstraints {
    extract_constraints_from_normalized(normalize_with_index(
        raw,
        Context { price: true },
        dictionary,
        correction,
    ))
}

pub fn extract_constraints_from_normalized(normalized: NormalizedQuery) -> QueryConstraints {
    let canonical = words(&normalized.canonical);
    let original = words(&normalized.original);
    let raw_words: Vec<&str> = normalized.original.split_whitespace().collect();

    let mut types = Vec::new();
    for tokens in [&canonical, &original] {
        for value in memory_types_from_tokens(tokens) {
            push_unique(&mut types, value);
        }
    }
    let memory_type = types.first().cloned();

    let mut sizes = Vec::new();
    for tokens in [&canonical, &original] {
        for value in gb_in_tokens(tokens) {
            push_unique(&mut sizes, value);
        }
    }
    let memory_gb = sizes.first().copied();

    // Направление берём из исходного написания: нормализация может свести
    // «дороже» к «до» и перевернуть ограничение. Каноническая форма служит
    // только запасным источником, если исходник маркера не содержит.
    let empty: [String; 0] = [];
    let upper_original = extract_price_bound(&empty, &original, true);
    let lower_original = extract_price_bound(&empty, &original, false);
    let price_max = if lower_original.is_some() && upper_original.is_none() {
        None
    } else {
        upper_original.or_else(|| extract_price_bound(&canonical, &original, true))
    };
    let price_min = if upper_original.is_some() && lower_original.is_none() {
        None
    } else {
        lower_original.or_else(|| extract_price_bound(&canonical, &original, false))
    };
    // Отрицание может относиться к псевдониму из другой раскладки/алфавита:
    // «без леново» должно исключать и `Леново`, и `Lenovo`.
    let mut exclusion_source = original.clone();
    for interpretation in &normalized.alternatives {
        if interpretation.confidence >= MIN_ALTERNATIVE_CONFIDENCE {
            for word in words(&interpretation.text) {
                if !exclusion_source.contains(&word) {
                    exclusion_source.push(word);
                }
            }
        }
    }
    let exclusions = extract_exclusions(&exclusion_source, &canonical, &raw_words);
    let brand = extract_brand(&raw_words, &exclusions);
    let (model, sku) = extract_model_sku(&raw_words, &canonical, &brand, &exclusions, &memory_type);

    QueryConstraints {
        memory_type,
        memory_gb,
        price_max,
        price_min,
        exclusions,
        brand,
        model,
        sku,
    }
}

// ---------------------------------------------------------------------------
// Проверка документа
// ---------------------------------------------------------------------------

fn is_storage_key(key: &str) -> bool {
    let value = fold(key);
    [
        "ssd",
        "hdd",
        "disk",
        "накопитель",
        "жестк",
        "жесткий",
        "storage",
        "объем диска",
    ]
    .iter()
    .any(|marker| value.contains(marker))
}

fn document_memory_types(doc: &Document) -> Vec<String> {
    let mut found = Vec::new();
    let mut add = |text: &str| {
        for value in memory_types_from_tokens(&words(text)) {
            push_unique(&mut found, value);
        }
    };
    for (key, value) in &doc.attributes {
        let name = fold(key);
        // Связи описывают совместимость, а не фактическую конфигурацию.
        if matches!(
            name.as_str(),
            "compatible_with" | "alternative_to" | "component_of" | "hosts"
        ) {
            continue;
        }
        add(key);
        match value {
            AttributeValue::Text(text) => add(text),
            AttributeValue::Number { unit, .. } => add(unit),
        }
    }
    add(&doc.title);
    found
}

fn document_memory_gb(doc: &Document) -> Vec<f64> {
    let mut found = Vec::new();
    for (key, value) in &doc.attributes {
        if is_storage_key(key) {
            continue;
        }
        match value {
            AttributeValue::Number { value, unit } => {
                if matches!(fold(unit).as_str(), "гб" | "gb") && value.is_finite() && *value >= 0.0
                {
                    push_unique(&mut found, *value);
                }
            }
            AttributeValue::Text(text) => {
                for value in gb_in_tokens(&words(text)) {
                    push_unique(&mut found, value);
                }
            }
        }
    }
    for value in gb_in_tokens(&words(&doc.title)) {
        push_unique(&mut found, value);
    }
    found
}

fn is_price_key(key: &str) -> bool {
    words(key)
        .first()
        .is_some_and(|token| matches!(token.as_str(), "price" | "цена" | "стоимость"))
}

/// `(подтверждённые цены, признак отсутствия цены)`.
fn document_prices(doc: &Document) -> (Vec<f64>, bool) {
    let mut prices = Vec::new();
    let mut seen = false;
    let mut missing = false;
    for (key, value) in &doc.attributes {
        if !is_price_key(key) {
            continue;
        }
        seen = true;
        match value {
            AttributeValue::Number { value, .. } => {
                if value.is_finite() && *value >= 0.0 {
                    push_unique(&mut prices, *value);
                }
            }
            AttributeValue::Text(text) => {
                let value = fold(text);
                if value.contains("price_missing") {
                    missing = true;
                } else if let Some(number) = parse_number(&value) {
                    push_unique(&mut prices, number);
                } else {
                    missing = true;
                }
            }
        }
    }
    (prices, missing || !seen)
}

/// Токены, сохраняющие дефис внутри составного бренда (`tp-link`, `d-link`).
/// Общая токенизация индекса делит дефис, поэтому однословный бренд иначе не
/// подтверждается даже структурированным полем производителя.
fn fold_phrases(text: &str) -> Vec<String> {
    fold(text).split_whitespace().map(str::to_string).collect()
}

fn exclusion_haystack(doc: &Document) -> Vec<String> {
    let mut text = format!("{} {} {}", doc.title, doc.sku, doc.description);
    let mut vendor_text = String::new();
    for (key, value) in &doc.attributes {
        if matches!(
            fold(key).as_str(),
            "vendor" | "brand" | "name" | "бренд" | "производитель"
        ) {
            if let AttributeValue::Text(value) = value {
                text.push(' ');
                text.push_str(value);
                vendor_text.push(' ');
                vendor_text.push_str(value);
            }
        }
    }
    let mut out = words(&text);
    for piece in [
        doc.title.as_str(),
        doc.sku.as_str(),
        doc.description.as_str(),
        vendor_text.as_str(),
    ] {
        out.extend(fold_phrases(piece));
    }
    out
}

fn attribute_key_matches(key: &str, keys: &[&str]) -> bool {
    let key_tokens = words(key);
    keys.iter()
        .any(|wanted| key_tokens.iter().any(|token| token == wanted))
}

fn attributes_with_text(doc: &Document, keys: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for (key, value) in &doc.attributes {
        if !attribute_key_matches(key, keys) {
            continue;
        }
        match value {
            AttributeValue::Text(text) => out.extend(words(text)),
            AttributeValue::Number { value, unit } => {
                out.extend(words(&format!("{value} {unit}")));
            }
        }
    }
    out
}

fn brand_haystack(doc: &Document) -> Vec<String> {
    let keys = ["vendor", "brand", "бренд", "производитель"];
    let mut out = attributes_with_text(doc, &keys);
    for (key, value) in &doc.attributes {
        if !attribute_key_matches(key, &keys) {
            continue;
        }
        match value {
            AttributeValue::Text(text) => out.extend(fold_phrases(text)),
            AttributeValue::Number { value, unit } => {
                out.extend(fold_phrases(&format!("{value} {unit}")));
            }
        }
    }
    out
}

fn model_haystack(doc: &Document) -> Vec<String> {
    let mut out = attributes_with_text(doc, &["model", "модель"]);
    // Артикул — тоже структурированное поле, модель может быть подтверждена им.
    out.extend(words(&doc.sku));
    out.extend(attributes_with_text(doc, &["sku", "артикул", "articul"]));
    out
}

fn sku_haystack(doc: &Document) -> Vec<String> {
    let mut out = words(&doc.sku);
    out.extend(attributes_with_text(
        doc,
        &["sku", "артикул", "articul", "код"],
    ));
    out
}

/// Явная модель может быть зашифрована в артикуле: `A400` ↔ `SA400S37/240G`.
/// Совпадение допускается только внутри структурированного поля модели/SKU и
/// только для идентификатора с цифрой и буквой; отдельные слова текста запроса
/// подтверждением не являются.
fn model_token_present(needed: &str, haystack: &[String]) -> bool {
    haystack.iter().any(|token| {
        if token == needed {
            return true;
        }
        if needed.chars().count() < 4 || token.chars().count() <= needed.chars().count() {
            return false;
        }
        let Some(index) = token.find(needed) else {
            return false;
        };
        // Граница сегмента: `A400` — часть `SA400S37`, но не `XA4000S37`.
        // Продолжение цифрой меняет сам идентификатор модели.
        let before = token[..index].chars().next_back();
        let after = token[index + needed.len()..].chars().next();
        if before.is_some_and(|ch| ch.is_ascii_digit())
            || after.is_some_and(|ch| ch.is_ascii_digit())
        {
            return false;
        }
        token.chars().any(|ch| ch.is_ascii_digit())
            && token.chars().any(|ch| ch.is_ascii_alphabetic())
    })
}

/// Возвращает причину первого нарушенного ограничения либо `None`, если
/// документ удовлетворяет всем ограничениям. Порядок проверок фиксирован:
/// память → цена → исключения → бренд → модель → артикул.
pub fn violation_reason(c: &QueryConstraints, doc: &Document) -> Option<&'static str> {
    if let Some(wanted) = &c.memory_type {
        let found = document_memory_types(doc);
        if found.is_empty() {
            return Some("memory_type_missing");
        }
        // Противоречивые данные (DDR5 в заголовке и DDR4 в атрибуте) не
        // считаются подтверждением: неизвестность и противоречие — провал.
        if found.iter().any(|value| value != wanted) {
            return Some("memory_type_mismatch");
        }
    }

    if let Some(wanted) = c.memory_gb {
        let found = document_memory_gb(doc);
        if found.is_empty() {
            return Some("memory_gb_missing");
        }
        if !found.iter().any(|value| (value - wanted).abs() < 1e-9) {
            return Some("memory_gb_mismatch");
        }
    }

    if let Some(limit) = c.price_max {
        let (prices, missing) = document_prices(doc);
        if missing || prices.is_empty() {
            return Some("price_missing");
        }
        if prices.iter().any(|value| *value > limit) {
            return Some("price_exceeded");
        }
    }

    if let Some(floor) = c.price_min {
        let (prices, missing) = document_prices(doc);
        if missing || prices.is_empty() {
            return Some("price_missing");
        }
        if prices.iter().any(|value| *value < floor) {
            return Some("price_below_min");
        }
    }

    if !c.exclusions.is_empty() {
        let haystack = exclusion_haystack(doc);
        if c.exclusions.iter().any(|excluded| {
            let excluded = fold(excluded);
            let excluded_latin = {
                let value = transliterate_cyrillic(&excluded);
                if value.is_empty() {
                    excluded.clone()
                } else {
                    value
                }
            };
            haystack.iter().any(|token| {
                let token = fold(token);
                let token_latin = {
                    let value = transliterate_cyrillic(&token);
                    if value.is_empty() {
                        token.clone()
                    } else {
                        value
                    }
                };
                stem(&token) == stem(&excluded) || stem(&token_latin) == stem(&excluded_latin)
            })
        }) {
            return Some("exclusion_present");
        }
    }

    if let Some(wanted) = &c.brand {
        let haystack = brand_haystack(doc);
        if !haystack.iter().any(|token| stem(token) == stem(wanted)) {
            return Some("brand_missing");
        }
    }

    if let Some(wanted) = &c.model {
        let needed = words(wanted);
        let haystack = model_haystack(doc);
        if needed.is_empty()
            || !needed
                .iter()
                .all(|token| model_token_present(token, &haystack))
        {
            return Some("model_missing");
        }
    }

    if let Some(wanted) = &c.sku {
        let needed = words(wanted);
        let haystack = sku_haystack(doc);
        if needed.is_empty() || !needed.iter().all(|token| haystack.contains(token)) {
            return Some("sku_missing");
        }
    }

    None
}

/// `true` только если документ подтверждает все явные ограничения запроса.
pub fn document_satisfies(c: &QueryConstraints, doc: &Document) -> bool {
    violation_reason(c, doc).is_none()
}
