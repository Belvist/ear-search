//! Каноническая модель документа и единая токенизация.
//!
//! Это единый источник истины для формата документа: адаптеры (в том числе
//! adapters/softline) обязаны преобразовать свой вход в `Document`.

/// Значение атрибута товара.
#[derive(Clone, Debug, PartialEq)]
pub enum AttributeValue {
    Text(String),
    Number { value: f64, unit: String },
}

/// Канонический документ поискового индекса.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub id: u64,
    pub title: String,
    pub sku: String,
    pub description: String,
    pub category: String,
    pub attributes: Vec<(String, AttributeValue)>,
}

impl Document {
    /// Текстовые поля в фиксированном порядке. Порядок является частью
    /// контракта: позиции в индексе и эталонном переборе считаются одинаково.
    pub fn text_fields(&self) -> [&str; 4] {
        [&self.title, &self.sku, &self.description, &self.category]
    }
}

fn folded_char(ch: char) -> Option<&'static str> {
    match ch {
        'ё' => Some("е"),
        '\u{0307}' => Some(""),
        'à'..='å' | 'ā' => Some("a"),
        'ç' | 'č' => Some("c"),
        'è'..='ë' | 'ē' => Some("e"),
        'ì'..='ï' | 'ī' => Some("i"),
        'ñ' => Some("n"),
        'ò'..='ö' | 'ø' | 'ō' => Some("o"),
        'ù'..='ü' | 'ū' => Some("u"),
        'ý' | 'ÿ' => Some("y"),
        'æ' => Some("ae"),
        'œ' => Some("oe"),
        'ß' => Some("ss"),
        _ => None,
    }
}

/// Единая токенизация для индекса, эталонного перебора и запросов.
///
/// Делит по не-алфавитно-цифровым символам, приводит к нижнему регистру.
/// Десятичная точка или запятая между цифрами сохраняется внутри токена:
/// `1.5гб` остаётся одним токеном для нормализации единиц.
pub fn tokenize(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    let mut previous: Option<char> = None;
    for (index, &ch) in chars.iter().enumerate() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                match folded_char(lower) {
                    Some(replacement) => current.push_str(replacement),
                    None => current.push(lower),
                }
            }
            previous = Some(ch);
        } else if (ch == '.' || ch == ',')
            && previous.is_some_and(|symbol| symbol.is_ascii_digit())
            && chars
                .get(index + 1)
                .is_some_and(|next| next.is_ascii_digit())
        {
            current.push(ch);
            previous = Some(ch);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
            previous = None;
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn hash_bytes(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash ^= byte as u64;
        *hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(0x1000_0000_01b3);
}

/// Отпечаток полного набора документов: id, все индексируемые поля и атрибуты.
/// Используется, чтобы устаревший snapshot не принимался при неизменных id.
pub fn documents_fingerprint(documents: &[Document]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for document in documents {
        hash_bytes(&mut hash, &document.id.to_le_bytes());
        for field in document.text_fields() {
            hash_bytes(&mut hash, field.as_bytes());
        }
        for (key, value) in &document.attributes {
            hash_bytes(&mut hash, key.as_bytes());
            hash_bytes(&mut hash, format!("{value:?}").as_bytes());
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_mixed_scripts_and_numbers() {
        assert_eq!(
            tokenize("Сервер DDR5-64ГБ, 300к"),
            vec!["сервер", "ddr5", "64гб", "300к"]
        );
    }

    #[test]
    fn tokenize_decimal_and_empty() {
        assert_eq!(tokenize("Windows"), vec!["windows"]);
        assert_eq!(tokenize("1.5гб 0,3к"), vec!["1.5гб", "0,3к"]);
        assert_eq!(tokenize("цена 300000."), vec!["цена", "300000"]);
        assert_eq!(tokenize("Ёжик Café më"), vec!["ежик", "cafe", "me"]);
        assert_eq!(tokenize("İstanbul"), vec!["istanbul"]);
        assert!(tokenize("  !!!  ").is_empty());
    }

    #[test]
    fn fingerprint_tracks_content_not_only_ids() {
        let base = Document {
            id: 1,
            title: "Сервер".to_string(),
            sku: "s".to_string(),
            description: String::new(),
            category: String::new(),
            attributes: Vec::new(),
        };
        let changed = Document {
            title: "Windows".to_string(),
            ..base.clone()
        };
        assert_ne!(
            documents_fingerprint(std::slice::from_ref(&base)),
            documents_fingerprint(std::slice::from_ref(&changed))
        );
        assert_ne!(
            documents_fingerprint(std::slice::from_ref(&base)),
            documents_fingerprint(&[base.clone(), base])
        );
    }
}
