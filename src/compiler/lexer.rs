//! Лексер поискового запроса.
//!
//! Главное правило: исходное написание токена не разрушается. SKU (`R760`,
//! `DDR5`, `1с`), регистр и дефисы сохраняются в `Token.text`; нормализованные
//! формы живут отдельно и становятся лишь дополнительными кандидатами.

/// Ключевые слова и операторы запроса.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operator {
    /// `до` — верхняя граница диапазона.
    UpTo,
    /// `от` — нижняя граница диапазона.
    From,
    /// `не` — отрицание.
    Not,
    /// `без` — отрицание.
    Without,
    /// `или` — альтернатива.
    Or,
    /// `аналог` — связь Alternative.
    Analog,
    /// `для` — связь Compatible.
    For,
    /// `под` — связь Compatible.
    Under,
}

impl Operator {
    pub fn as_str(self) -> &'static str {
        match self {
            Operator::UpTo => "до",
            Operator::From => "от",
            Operator::Not => "не",
            Operator::Without => "без",
            Operator::Or => "или",
            Operator::Analog => "аналог",
            Operator::For => "для",
            Operator::Under => "под",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    Word,
    /// Техническое обозначение: содержит и цифры, и буквы (`R760`, `DDR5`, `1с`).
    Sku,
    Number {
        value: f64,
        /// Канонический ключ единицы: `к`, `гб`, `мб`, `тб`, `вт`, `шт`.
        unit: Option<String>,
    },
    /// Отдельно стоящая единица (`гб` после `64`).
    Unit(String),
    Operator(Operator),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    /// Исходный фрагмент строки — не нормализуется.
    pub text: String,
    pub lower: String,
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
}

fn keyword(lower: &str) -> Option<Operator> {
    match lower {
        "до" => Some(Operator::UpTo),
        "от" => Some(Operator::From),
        "не" => Some(Operator::Not),
        "без" => Some(Operator::Without),
        "или" => Some(Operator::Or),
        "аналог" => Some(Operator::Analog),
        "для" => Some(Operator::For),
        "под" => Some(Operator::Under),
        _ => None,
    }
}

/// Канонический ключ единицы измерения.
pub fn canonical_unit(raw: &str) -> Option<&'static str> {
    match raw.to_lowercase().as_str() {
        "к" | "k" | "тыс" => Some("к"),
        "руб" | "руб." | "₽" | "р" => Some("руб"),
        "гб" | "gb" => Some("гб"),
        "мб" | "mb" => Some("мб"),
        "тб" | "tb" => Some("тб"),
        "вт" | "w" | "ватт" => Some("вт"),
        "шт" => Some("шт"),
        _ => None,
    }
}

/// Представление единицы в `Value::Number`.
pub fn unit_display(unit: &str) -> String {
    match canonical_unit(unit).unwrap_or(unit) {
        "к" => "к".to_string(),
        "руб" => "RUB".to_string(),
        "гб" => "ГБ".to_string(),
        "мб" => "МБ".to_string(),
        "тб" => "ТБ".to_string(),
        "вт" => "Вт".to_string(),
        "шт" => "шт".to_string(),
        other => other.to_string(),
    }
}

/// Множитель для кратных приставок (`300к` → `300000`).
pub fn unit_multiplier(unit: &str) -> f64 {
    if canonical_unit(unit) == Some("к") {
        1000.0
    } else {
        1.0
    }
}

pub fn scale(value: f64, unit: &str) -> f64 {
    value * unit_multiplier(unit)
}

/// Атрибут по умолчанию для единицы. Число без единицы в диапазоне цены — цена.
pub fn unit_attribute(unit: &str) -> &'static str {
    match canonical_unit(unit) {
        Some("гб") | Some("мб") | Some("тб") => "memory",
        Some("вт") => "power",
        Some("шт") => "quantity",
        _ => "price",
    }
}

/// Разделяет числовой префикс (`1500`) и суффикс (`вт`, `гб`, `к`).
fn split_number(text: &str) -> Option<(f64, &str)> {
    let mut end = 0usize;
    let mut seen_digit = false;
    for (index, ch) in text.char_indices() {
        if ch.is_ascii_digit() {
            seen_digit = true;
            end = index + ch.len_utf8();
        } else if (ch == '.' || ch == ',')
            && seen_digit
            && text[index + ch.len_utf8()..]
                .chars()
                .next()
                .is_some_and(|next| next.is_ascii_digit())
        {
            end = index + ch.len_utf8();
        } else {
            break;
        }
    }
    if !seen_digit {
        return None;
    }
    let value = text[..end].replace(',', ".").parse::<f64>().ok()?;
    Some((value, &text[end..]))
}

fn looks_like_sku(text: &str) -> bool {
    let mut digit = false;
    let mut alpha = false;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digit = true;
        } else if ch.is_alphabetic() {
            alpha = true;
        }
    }
    digit && alpha
}

fn is_token_char(ch: char) -> bool {
    ch.is_alphanumeric()
}

fn classify(text: String, start: usize, end: usize) -> Token {
    let lower = text.to_lowercase();
    let kind = if let Some(operator) = keyword(&lower) {
        TokenKind::Operator(operator)
    } else if let Some(unit) = canonical_unit(&lower) {
        // Отдельно стоящая единица: `64 гб`, `1500 вт`.
        TokenKind::Unit(unit.to_string())
    } else if let Some((value, suffix)) = split_number(&text) {
        if suffix.is_empty() {
            TokenKind::Number { value, unit: None }
        } else if let Some(unit) = canonical_unit(suffix) {
            TokenKind::Number {
                value,
                unit: Some(unit.to_string()),
            }
        } else if looks_like_sku(&text) {
            // `1с` — обозначение, а не число с неизвестной единицей.
            TokenKind::Sku
        } else {
            TokenKind::Number { value, unit: None }
        }
    } else if looks_like_sku(&text) {
        TokenKind::Sku
    } else {
        TokenKind::Word
    };
    Token {
        text,
        lower,
        kind,
        start,
        end,
    }
}

/// Разбивает запрос на токены, сохраняя исходные фрагменты и их позиции.
///
/// Разделители (пробелы, дефисы, запятые между буквами) не попадают в токены,
/// но сами фрагменты остаются нетронутыми: `DDR5-64ГБ` → `DDR5`, `64ГБ`.
pub fn lex(raw: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < raw.len() {
        let ch = raw[index..].chars().next().expect("valid utf-8 boundary");
        if !is_token_char(ch) {
            index += ch.len_utf8();
            continue;
        }
        let start = index;
        while index < raw.len() {
            let current = raw[index..].chars().next().expect("valid utf-8 boundary");
            if is_token_char(current) {
                index += current.len_utf8();
                continue;
            }
            let is_decimal = (current == '.' || current == ',')
                && raw[start..index]
                    .chars()
                    .last()
                    .is_some_and(|previous| previous.is_ascii_digit())
                && raw[index + current.len_utf8()..]
                    .chars()
                    .next()
                    .is_some_and(|next| next.is_ascii_digit());
            if is_decimal {
                index += current.len_utf8();
                continue;
            }
            break;
        }
        tokens.push(classify(raw[start..index].to_string(), start, index));
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sku_spelling_is_preserved() {
        let tokens = lex("R760 DDR5 1с ноут Lenovo");
        let texts: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
        assert_eq!(texts, vec!["R760", "DDR5", "1с", "ноут", "Lenovo"]);
        assert_eq!(tokens[0].kind, TokenKind::Sku);
        assert_eq!(tokens[1].kind, TokenKind::Sku);
        assert_eq!(tokens[2].kind, TokenKind::Sku);
        assert_eq!(tokens[4].kind, TokenKind::Word);
    }

    #[test]
    fn hyphen_does_not_destroy_designators() {
        let tokens = lex("DDR5-64ГБ");
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].text, "DDR5");
        assert_eq!(tokens[1].text, "64ГБ");
        assert_eq!(
            tokens[1].kind,
            TokenKind::Number {
                value: 64.0,
                unit: Some("гб".to_string())
            }
        );
    }

    #[test]
    fn numbers_with_units_and_decimals() {
        let tokens = lex("300к 64гб 1500вт 1.5гб 0,3к");
        assert_eq!(
            tokens[0].kind,
            TokenKind::Number {
                value: 300.0,
                unit: Some("к".into())
            }
        );
        assert_eq!(
            tokens[1].kind,
            TokenKind::Number {
                value: 64.0,
                unit: Some("гб".into())
            }
        );
        assert_eq!(
            tokens[2].kind,
            TokenKind::Number {
                value: 1500.0,
                unit: Some("вт".into())
            }
        );
        assert_eq!(
            tokens[3].kind,
            TokenKind::Number {
                value: 1.5,
                unit: Some("гб".into())
            }
        );
        assert_eq!(
            tokens[4].kind,
            TokenKind::Number {
                value: 0.3,
                unit: Some("к".into())
            }
        );
        assert_eq!(scale(300.0, "к"), 300_000.0);
        assert_eq!(unit_attribute("к"), "price");
        assert_eq!(unit_attribute("вт"), "power");
    }

    #[test]
    fn operators_are_recognized_without_case_loss() {
        let tokens = lex("сервер ДО 300к БЕЗ винды или 1с");
        assert_eq!(tokens[1].kind, TokenKind::Operator(Operator::UpTo));
        assert_eq!(tokens[1].text, "ДО");
        assert_eq!(tokens[3].kind, TokenKind::Operator(Operator::Without));
        assert_eq!(tokens[5].kind, TokenKind::Operator(Operator::Or));
        assert_eq!(tokens[6].kind, TokenKind::Sku);
    }

    #[test]
    fn standalone_unit_is_separate_token() {
        let tokens = lex("от 1500 вт");
        assert_eq!(tokens[0].kind, TokenKind::Operator(Operator::From));
        assert_eq!(
            tokens[1].kind,
            TokenKind::Number {
                value: 1500.0,
                unit: None
            }
        );
        assert_eq!(tokens[2].kind, TokenKind::Unit("вт".to_string()));
    }
}
