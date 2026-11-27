//! Потоковый байтовый разбор YML/XML фида Softline.
//!
//! Ни DOM, ни внешние сущности, ни загрузка DTD. Токенайзер читает вход
//! блоками фиксированного размера и возвращает поток токенов; машина состояний
//! над ним удерживает в памяти только текущий оффер.
//!
//! `CDATA` не декодируется, обычный текст декодируется (5 XML-сущностей,
//! числовые десятичные/шестнадцатеричные и несколько частых named-сущностей).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};

use ear_search::document::{AttributeValue, Document};

use super::{FeedStats, ImportResult};

/// Размер блока чтения из `R: Read`.
const READ_BUFFER: usize = 1 << 18;
/// Защита от патологически глубоко вложенного XML.
const MAX_DEPTH: usize = 128;
/// Максимальная длина распознаваемой ссылки на сущность.
const MAX_ENTITY_LEN: usize = 24;
/// Максимальная длина цепочки категорий (защита от циклов по `parentId`).
const MAX_CATEGORY_CHAIN: usize = 64;

#[inline]
fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

/// Байтовый источник с одним байтом "назад" — упрощает разбор атрибутов.
struct ByteSource<R> {
    inner: R,
    buffer: Vec<u8>,
    pos: usize,
    end: usize,
    pushback: Option<u8>,
}

impl<R: Read> ByteSource<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            buffer: vec![0; READ_BUFFER],
            pos: 0,
            end: 0,
            pushback: None,
        }
    }

    #[inline]
    fn next_byte(&mut self) -> io::Result<Option<u8>> {
        if let Some(byte) = self.pushback.take() {
            return Ok(Some(byte));
        }
        if self.pos == self.end {
            self.end = self.inner.read(&mut self.buffer)?;
            self.pos = 0;
            if self.end == 0 {
                return Ok(None);
            }
        }
        let byte = self.buffer[self.pos];
        self.pos += 1;
        Ok(Some(byte))
    }

    #[inline]
    fn unread(&mut self, byte: u8) {
        debug_assert!(self.pushback.is_none());
        self.pushback = Some(byte);
    }

    fn skip_whitespace(&mut self) -> io::Result<()> {
        while let Some(byte) = self.next_byte()? {
            if is_space(byte) {
                continue;
            }
            self.unread(byte);
            break;
        }
        Ok(())
    }

    /// Читает байты до `pattern` (не включая его); pattern длиной 1..=3.
    fn read_until_pattern(&mut self, pattern: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
        let mut window = Vec::with_capacity(pattern.len());
        while let Some(byte) = self.next_byte()? {
            window.push(byte);
            if window.as_slice() == pattern {
                window.clear();
                break;
            }
            if window.len() == pattern.len() {
                out.push(window.remove(0));
            }
        }
        out.extend_from_slice(&window);
        Ok(())
    }
}

enum Token {
    Start {
        name: String,
        attrs: Vec<(String, String)>,
        empty: bool,
    },
    End(String),
    Text(String),
    /// Комментарий, PI, DOCTYPE — пропускаются.
    Skip,
    Eof,
}

struct Tokenizer<R> {
    source: ByteSource<R>,
    /// `<` уже прочитан, но передан как граница текста.
    pending_lt: bool,
}

impl<R: Read> Tokenizer<R> {
    fn new(reader: R) -> Self {
        Self {
            source: ByteSource::new(reader),
            pending_lt: false,
        }
    }

    fn next_token(&mut self) -> io::Result<Token> {
        if self.pending_lt {
            self.pending_lt = false;
            return self.read_markup();
        }
        let mut raw = Vec::new();
        loop {
            match self.source.next_byte()? {
                None => {
                    return Ok(if raw.is_empty() {
                        Token::Eof
                    } else {
                        Token::Text(decode_entities(&raw))
                    });
                }
                Some(b'<') => {
                    if raw.is_empty() {
                        return self.read_markup();
                    }
                    self.pending_lt = true;
                    return Ok(Token::Text(decode_entities(&raw)));
                }
                Some(byte) => raw.push(byte),
            }
        }
    }

    fn read_markup(&mut self) -> io::Result<Token> {
        let Some(first) = self.source.next_byte()? else {
            return Ok(Token::Eof);
        };
        match first {
            b'/' => {
                let Some(byte) = self.source.next_byte()? else {
                    return Ok(Token::Eof);
                };
                let name = self.read_name(byte)?;
                self.source.read_until_pattern(b">", &mut Vec::new())?;
                Ok(Token::End(name))
            }
            b'!' => self.read_bang(),
            b'?' => {
                self.source.read_until_pattern(b"?>", &mut Vec::new())?;
                Ok(Token::Skip)
            }
            _ => self.read_start(first),
        }
    }

    /// `<!...`: комментарий, `CDATA`, `DOCTYPE` (включая internal subset).
    fn read_bang(&mut self) -> io::Result<Token> {
        let Some(first) = self.source.next_byte()? else {
            return Ok(Token::Eof);
        };
        match first {
            b'-' => {
                if let Some(byte) = self.source.next_byte()? {
                    if byte != b'-' {
                        self.source.unread(byte);
                    }
                }
                self.source.read_until_pattern(b"-->", &mut Vec::new())?;
                Ok(Token::Skip)
            }
            b'[' => {
                let mut prefix = [0u8; 6];
                let mut filled = 0;
                while filled < prefix.len() {
                    match self.source.next_byte()? {
                        Some(byte) => {
                            prefix[filled] = byte;
                            filled += 1;
                        }
                        None => break,
                    }
                }
                if filled == prefix.len() && &prefix == b"CDATA[" {
                    let mut raw = Vec::new();
                    self.source.read_until_pattern(b"]]>", &mut raw)?;
                    Ok(Token::Text(String::from_utf8_lossy(&raw).into_owned()))
                } else {
                    // Не CDATA — пропускаем остаток объявления как обычный DTD-блок.
                    self.skip_declaration()?;
                    Ok(Token::Skip)
                }
            }
            _ => {
                self.skip_declaration()?;
                Ok(Token::Skip)
            }
        }
    }

    /// Пропуск до `>` с учётом кавычек и квадратных скобок internal subset.
    /// Внешние сущности НЕ загружаются: объявления просто выбрасываются.
    fn skip_declaration(&mut self) -> io::Result<()> {
        let mut brackets = 0usize;
        let mut quote: Option<u8> = None;
        while let Some(byte) = self.source.next_byte()? {
            if let Some(marker) = quote {
                if byte == marker {
                    quote = None;
                }
                continue;
            }
            match byte {
                b'\'' | b'"' => quote = Some(byte),
                b'[' => brackets += 1,
                b']' => brackets = brackets.saturating_sub(1),
                b'>' if brackets == 0 => break,
                _ => {}
            }
        }
        Ok(())
    }

    fn read_name(&mut self, first: u8) -> io::Result<String> {
        let mut raw = vec![first];
        loop {
            match self.source.next_byte()? {
                Some(byte) if is_space(byte) || byte == b'=' || byte == b'/' || byte == b'>' => {
                    self.source.unread(byte);
                    break;
                }
                Some(byte) => raw.push(byte),
                None => break,
            }
        }
        Ok(String::from_utf8_lossy(&raw).into_owned())
    }

    fn read_start(&mut self, first: u8) -> io::Result<Token> {
        let name = self.read_name(first)?;
        let mut attrs = Vec::new();
        let mut empty = false;
        loop {
            self.source.skip_whitespace()?;
            let Some(byte) = self.source.next_byte()? else {
                return Ok(Token::Eof);
            };
            match byte {
                b'>' => break,
                b'/' => {
                    self.source.read_until_pattern(b">", &mut Vec::new())?;
                    empty = true;
                    break;
                }
                _ => {
                    let attr_name = self.read_name(byte)?;
                    self.source.skip_whitespace()?;
                    let value = match self.source.next_byte()? {
                        Some(b'=') => {
                            self.source.skip_whitespace()?;
                            match self.source.next_byte()? {
                                Some(marker @ (b'\'' | b'"')) => {
                                    let mut raw = Vec::new();
                                    self.source.read_until_pattern(&[marker], &mut raw)?;
                                    decode_entities(&raw)
                                }
                                Some(byte) => {
                                    let mut raw = vec![byte];
                                    loop {
                                        match self.source.next_byte()? {
                                            Some(next) if is_space(next) || next == b'>' => {
                                                self.source.unread(next);
                                                break;
                                            }
                                            Some(next) => raw.push(next),
                                            None => break,
                                        }
                                    }
                                    decode_entities(&raw)
                                }
                                None => return Ok(Token::Eof),
                            }
                        }
                        Some(byte) => {
                            self.source.unread(byte);
                            String::new()
                        }
                        None => return Ok(Token::Eof),
                    };
                    attrs.push((attr_name, value));
                }
            }
        }
        Ok(Token::Start { name, attrs, empty })
    }
}

fn decode_entities(raw: &[u8]) -> String {
    if !raw.contains(&b'&') {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut plain = 0usize;
    let mut index = 0usize;
    while index < raw.len() {
        if raw[index] != b'&' {
            index += 1;
            continue;
        }
        out.push_str(&String::from_utf8_lossy(&raw[plain..index]));
        let mut handled = false;
        let limit = (index + 1 + MAX_ENTITY_LEN).min(raw.len());
        if let Some(relative) = raw[index + 1..limit].iter().position(|&byte| byte == b';') {
            let end = index + 1 + relative;
            if let Some(value) = decode_entity(&raw[index + 1..end]) {
                out.push_str(&value);
                index = end + 1;
                plain = index;
                handled = true;
            }
        }
        if !handled {
            out.push('&');
            index += 1;
            plain = index;
        }
    }
    out.push_str(&String::from_utf8_lossy(&raw[plain..]));
    out
}

fn decode_entity(entity: &[u8]) -> Option<String> {
    if entity.first() == Some(&b'#') {
        let (radix, digits) = match entity.get(1) {
            Some(b'x' | b'X') => (16, &entity[2..]),
            _ => (10, &entity[1..]),
        };
        let digits = std::str::from_utf8(digits).ok()?;
        let code = u32::from_str_radix(digits, radix).ok()?;
        return char::from_u32(code).map(|symbol| symbol.to_string());
    }
    let decoded = match entity {
        b"amp" => "&",
        b"lt" => "<",
        b"gt" => ">",
        b"quot" => "\"",
        b"apos" => "'",
        b"nbsp" => "\u{00a0}",
        b"mdash" => "\u{2014}",
        b"ndash" => "\u{2013}",
        b"laquo" => "\u{00ab}",
        b"raquo" => "\u{00bb}",
        b"copy" => "\u{00a9}",
        b"reg" => "\u{00ae}",
        b"trade" => "\u{2122}",
        b"hellip" => "\u{2026}",
        b"bull" => "\u{2022}",
        b"euro" => "\u{20ac}",
        b"larr" => "\u{2190}",
        b"rarr" => "\u{2192}",
        _ => return None,
    };
    Some(decoded.to_string())
}

#[derive(Default)]
struct CategoryRecord {
    id: String,
    parent_id: Option<String>,
    name: String,
}

#[derive(Default)]
struct OfferBuilder {
    raw_id: String,
    group_id: Option<String>,
    available: bool,
    /// Значения дочерних элементов оффера (последнее побеждает).
    fields: BTreeMap<String, String>,
    /// Каждый `<param>` — отдельная запись, включая повторяющиеся имена.
    params: Vec<(String, String)>,
}

enum Scope {
    Root,
    Element(String),
    Categories,
    Offers,
    Category {
        record: CategoryRecord,
        text: String,
    },
    Offer(OfferBuilder),
    Child {
        name: String,
        text: String,
    },
    Param {
        name: String,
        text: String,
    },
}

impl Scope {
    fn tag(&self) -> &str {
        match self {
            Scope::Root => "",
            Scope::Element(name) | Scope::Child { name, .. } => name,
            Scope::Categories => "categories",
            Scope::Offers => "offers",
            Scope::Category { .. } => "category",
            Scope::Offer(_) => "offer",
            Scope::Param { .. } => "param",
        }
    }
}

struct Parser<R> {
    tokenizer: Tokenizer<R>,
    stack: Vec<Scope>,
    categories: Vec<CategoryRecord>,
    documents: Vec<Document>,
    stats: FeedStats,
    vendors: BTreeSet<String>,
    groups: BTreeSet<String>,
    offer_index: u64,
}

pub(crate) fn parse<R: Read>(reader: R) -> io::Result<ImportResult> {
    Parser::new(reader).run()
}

impl<R: Read> Parser<R> {
    fn new(reader: R) -> Self {
        Self {
            tokenizer: Tokenizer::new(reader),
            stack: vec![Scope::Root],
            categories: Vec::new(),
            documents: Vec::new(),
            stats: FeedStats::default(),
            vendors: BTreeSet::new(),
            groups: BTreeSet::new(),
            offer_index: 0,
        }
    }

    fn run(mut self) -> io::Result<ImportResult> {
        loop {
            match self.tokenizer.next_token()? {
                Token::Eof => break,
                Token::Skip => {}
                Token::Text(text) => {
                    if let Some(
                        Scope::Category { text: target, .. }
                        | Scope::Child { text: target, .. }
                        | Scope::Param { text: target, .. },
                    ) = self.stack.last_mut()
                    {
                        target.push_str(&text);
                    }
                }
                Token::Start { name, attrs, empty } => self.start(name, &attrs, empty),
                Token::End(name) => self.end(&name),
            }
        }
        self.finish()
    }

    fn attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
        attrs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn start(&mut self, name: String, attrs: &[(String, String)], empty: bool) {
        let in_offer = matches!(self.stack.last(), Some(Scope::Offer(_)));
        let scope = if in_offer {
            if name == "param" {
                let param = Self::attr(attrs, "name").unwrap_or("").to_owned();
                Scope::Param {
                    name: param,
                    text: String::new(),
                }
            } else {
                Scope::Child {
                    name,
                    text: String::new(),
                }
            }
        } else {
            match (self.stack.last(), name.as_str()) {
                (Some(Scope::Categories), "category") => {
                    let record = CategoryRecord {
                        id: Self::attr(attrs, "id").unwrap_or("").to_owned(),
                        parent_id: Self::attr(attrs, "parentId").map(str::to_owned),
                        name: String::new(),
                    };
                    Scope::Category {
                        record,
                        text: String::new(),
                    }
                }
                (Some(Scope::Offers), "offer") => {
                    self.stats.offers += 1;
                    self.offer_index += 1;
                    let raw_id = Self::attr(attrs, "id").unwrap_or("").to_owned();
                    let group_id = Self::attr(attrs, "group_id")
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned);
                    let available = matches!(
                        Self::attr(attrs, "available")
                            .unwrap_or("")
                            .trim()
                            .to_ascii_lowercase()
                            .as_str(),
                        "true" | "1"
                    );
                    if available {
                        self.stats.available += 1;
                    }
                    Scope::Offer(OfferBuilder {
                        raw_id,
                        group_id,
                        available,
                        ..OfferBuilder::default()
                    })
                }
                (_, "categories") => Scope::Categories,
                (_, "offers") => Scope::Offers,
                _ => Scope::Element(name),
            }
        };
        if empty {
            self.apply_scope(scope);
            return;
        }
        if self.stack.len() >= MAX_DEPTH {
            self.stack.push(Scope::Element(scope.tag().to_owned()));
        } else {
            self.stack.push(scope);
        }
    }

    /// Lenient-close: при рассинхроне закрываем чужие теги, чтобы не потерять
    /// остаток фида.
    fn end(&mut self, name: &str) {
        while self.stack.len() > 1 && self.stack.last().is_some_and(|s| s.tag() != name) {
            let scope = self.stack.pop().expect("stack is non-empty");
            self.apply_scope(scope);
        }
        if self.stack.len() > 1 {
            let scope = self.stack.pop().expect("stack is non-empty");
            self.apply_scope(scope);
        }
    }

    fn apply_scope(&mut self, scope: Scope) {
        match scope {
            Scope::Category { mut record, text } => {
                record.name = text.trim().to_owned();
                self.stats.categories += 1;
                self.categories.push(record);
            }
            Scope::Offer(builder) => {
                let document = self.make_document(builder);
                self.documents.push(document);
            }
            Scope::Child { name, text } => {
                let value = text.trim();
                if !value.is_empty() {
                    if let Some(Scope::Offer(builder)) = self.stack.last_mut() {
                        builder.fields.insert(name, value.to_owned());
                    }
                }
            }
            Scope::Param { name, text } => {
                let value = text.trim();
                if value.is_empty() || is_marker(value) {
                    return;
                }
                if let Some(Scope::Offer(builder)) = self.stack.last_mut() {
                    builder.params.push((name, value.to_owned()));
                    self.stats.params += 1;
                }
            }
            _ => {}
        }
    }

    fn make_document(&mut self, builder: OfferBuilder) -> Document {
        // Нечисловые id получают отдельное пространство, чтобы не коллидировать
        // с числовым id другого предложения, равным порядковому номеру.
        let id = builder
            .raw_id
            .parse::<u64>()
            .unwrap_or_else(|_| u64::MAX - self.offer_index);
        let mut attributes: Vec<(String, AttributeValue)> = Vec::new();
        if !builder.raw_id.is_empty() {
            push_text(&mut attributes, "offer_id", &builder.raw_id);
        }
        // Атрибут `<offer group_id=...>` имеет приоритет; элемент `<group_id>`
        // используется как запасной источник (в фиде присутствуют оба).
        let group = builder
            .group_id
            .as_deref()
            .or_else(|| builder.fields.get("group_id").map(String::as_str))
            .filter(|value| !value.is_empty());
        if let Some(group) = group {
            push_text(&mut attributes, "group_id", group);
            self.groups.insert(group.to_owned());
        }
        push_text(
            &mut attributes,
            "available",
            if builder.available { "true" } else { "false" },
        );

        for (element, key) in [
            ("vendor", "vendor"),
            ("vendorCode", "vendor_code"),
            ("url", "url"),
            ("picture", "picture"),
            ("categoryId", "category_id"),
            ("sales_notes", "sales_notes"),
            ("oldprice", "oldprice"),
        ] {
            if let Some(value) = builder.fields.get(element) {
                push_text(&mut attributes, key, value);
                if key == "vendor" {
                    self.vendors.insert(value.clone());
                }
            }
        }

        let currency = builder
            .fields
            .get("currencyId")
            .cloned()
            .unwrap_or_default();
        if !currency.is_empty() {
            push_text(&mut attributes, "currency_id", &currency);
        }
        let price = builder
            .fields
            .get("price")
            .and_then(|raw| raw.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value > 0.0);
        match price {
            Some(value) => attributes.push((
                "price".to_owned(),
                AttributeValue::Number {
                    value,
                    unit: currency,
                },
            )),
            None => {
                self.stats.zero_price += 1;
                push_text(&mut attributes, "price", "price_missing");
            }
        }
        attributes.extend(
            builder
                .params
                .into_iter()
                .map(|(key, value)| (key, AttributeValue::Text(value))),
        );

        Document {
            id,
            title: builder.fields.get("name").cloned().unwrap_or_default(),
            sku: builder
                .fields
                .get("vendorCode")
                .cloned()
                .unwrap_or_default(),
            description: builder
                .fields
                .get("description")
                .cloned()
                .unwrap_or_default(),
            category: String::new(),
            attributes,
        }
    }

    fn finish(mut self) -> io::Result<ImportResult> {
        let categories = build_category_paths(&self.categories);
        for document in &mut self.documents {
            let category_id = document
                .attributes
                .iter()
                .find(|(key, _)| key == "category_id")
                .and_then(|(_, value)| match value {
                    AttributeValue::Text(text) => Some(text.as_str()),
                    AttributeValue::Number { .. } => None,
                })
                .unwrap_or("");
            let chain = categories.get(category_id).cloned().unwrap_or_default();
            let path = chain.join(" / ");
            document.category = path.clone();
            document.attributes.push((
                "category_path".to_owned(),
                AttributeValue::Text(path.clone()),
            ));
            document.attributes.push((
                "product_type".to_owned(),
                AttributeValue::Text(product_type(&path).to_owned()),
            ));
        }
        self.stats.categories = self.categories.len();
        self.stats.vendors = self.vendors.len();
        self.stats.groups = self.groups.len();
        Ok(ImportResult {
            documents: self.documents,
            categories,
            stats: self.stats,
        })
    }
}

fn push_text(attributes: &mut Vec<(String, AttributeValue)>, key: &str, value: &str) {
    attributes.push((key.to_owned(), AttributeValue::Text(value.to_owned())));
}

/// Маркеры-"пустышки" из реального фида не несут поискового смысла.
fn is_marker(value: &str) -> bool {
    matches!(
        value.trim().to_lowercase().as_str(),
        "другое или отсутствует" | "не определено" | "-"
    )
}

fn build_category_paths(records: &[CategoryRecord]) -> BTreeMap<String, Vec<String>> {
    let by_id: BTreeMap<&str, &CategoryRecord> = records
        .iter()
        .map(|record| (record.id.as_str(), record))
        .collect();
    let mut paths = BTreeMap::new();
    for record in records {
        let mut chain = Vec::new();
        let mut seen = BTreeSet::new();
        let mut current = Some(record);
        while let Some(node) = current {
            if !seen.insert(node.id.as_str()) {
                break;
            }
            chain.push(node.name.clone());
            if chain.len() >= MAX_CATEGORY_CHAIN {
                break;
            }
            current = node
                .parent_id
                .as_deref()
                .and_then(|parent| by_id.get(parent))
                .copied();
        }
        chain.reverse();
        paths.insert(record.id.clone(), chain);
    }
    paths
}

fn contains_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| text.contains(needle))
}

/// Тип продукта выводится из ИМЕН category path, никогда из числовых id.
/// Решающим считается последний сегмент пути: "Серверы и опции / Стойки"
/// не должны давать Hardware только из-за предка.
fn product_type(path: &str) -> &'static str {
    let lower = path.to_lowercase();
    let leaf = path.rsplit(" / ").next().unwrap_or(path).to_lowercase();

    if contains_any(
        &lower,
        &[
            "услуг",
            "service",
            "сервис",
            "обучени",
            "консульт",
            "поддержк",
            "внедрен",
            "ремонт",
            "интеграц",
        ],
    ) {
        return "Service";
    }
    if contains_any(
        &lower,
        &[
            "серверное по",
            "серверные программы",
            "программное обеспечение",
            "программ",
            "лицензи",
            "софт",
            "software",
            "license",
            "подписк",
            "office",
            "1с",
            "антивирус",
            "операционн",
            "облачн",
            "saas",
            "iaas",
            "crm",
            "erp",
            "сапр",
            "гис",
            "бухгалтери",
            "искусственный интеллект",
        ],
    ) {
        return "Software";
    }
    if contains_any(
        &leaf,
        &[
            "стойки",
            "стойков",
            "шасси",
            "монтажн",
            "серверные опции",
            "серверы и опции",
            "комплектующ",
            "компонент",
            "оператив",
            "память",
            "модул",
            "процессор",
            "диск",
            "материнск",
            "блок питани",
            "охлажд",
            "кабел",
            "ssd",
            "hdd",
            "аксессуар",
            "переходник",
            "options",
            "видеокарт",
        ],
    ) {
        return "Component";
    }
    if contains_any(
        &leaf,
        &[
            "rack-сервер",
            "rack сервер",
            "микросервер",
            "серверы",
            "сервер",
            "hpe",
            "dell",
            "poweredge",
            "thinksystem",
            "hardware",
            "компьютер",
            "ноутбук",
            "настольн",
            "монитор",
            "принтер",
            "сканер",
            "смартфон",
            "телефон",
            "жестк",
            "fujitsu",
            "ibm",
            "lenovo",
            "cisco",
            "huawei",
        ],
    ) {
        return "Hardware";
    }
    // Сетевое оборудование — отдельный тип: роутер не является сервером.
    if contains_any(
        &lower,
        &[
            "сетевое оборудован",
            "маршрутизатор",
            "роутер",
            "router",
            "коммутатор",
        ],
    ) {
        return "Network";
    }
    if contains_any(&lower, &["оборудован", "техник", "перифери"]) {
        return "Hardware";
    }
    "Other"
}
