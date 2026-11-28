//! EAR Agent — консультант поверх поискового движка.
//!
//! Модуль не меняет ядро: все семь инструментов исполняются сервером через
//! публичный `SearchEngine::*` API. Модель (OpenRouter, `EAR_AGENT_MODEL`)
//! может только выбрать следующий инструмент и сформулировать ответ; она не
//! имеет доступа ни к каталогу, ни к ценам, ни к сети помимо одного вызова
//! chat-completions через `curl`.
//!
//! Инвариант: каждый `doc_id`, цена и характеристика в ответе берутся из
//! реального `Document`. Выдуманные идентификаторы отбрасываются и превращают
//! ответ в уточняющий вопрос, а не в выдуманный товар.
//!
//! Ключ читается **только** из `OPENROUTER_API_KEY`, никогда не пишется в логи,
//! файлы и код. Сеть вызывается через `std::process::Command("curl")`, новых
//! зависимостей нет.

// Модуль включается через #[path] в example и в тест; в каждом крейте
// используется своё подмножество публичных помощников.
#![allow(dead_code)]

use ear_search::api::SearchEngine;
use ear_search::compiler::constraints::{
    document_satisfies, extract_constraints_from_normalized, violation_reason, QueryConstraints,
};
use ear_search::document::{AttributeValue, Document};
use ear_search::knowledge::relation::Relation;
use ear_search::language::{normalize_with, Context};
use ear_search::recommend::source::RelaxReason;
use ear_search::recommend::{recommend, RecommendationKind};
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_MODEL: &str = "baidu/ernie-5.5-flash-preview:free";
const DEFAULT_MAX_CALLS: usize = 5;
const DEFAULT_TIMEOUT_MS: u64 = 20_000;
const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/chat/completions";

// --------------------------------------------------------------------- JSON

#[derive(Clone, Debug)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(entries) => entries.iter().find(|(name, _)| name == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<String> {
        match self {
            Json::Null => None,
            Json::Bool(value) => Some(value.to_string()),
            Json::Number(value) => Some(format_number(*value)),
            Json::String(value) => Some(value.clone()),
            Json::Array(items) => {
                let parts: Vec<String> = items.iter().filter_map(Json::text).collect();
                (!parts.is_empty()).then(|| parts.join(" / "))
            }
            Json::Object(_) => None,
        }
    }

    pub fn number(&self) -> Option<f64> {
        match self {
            Json::Number(value) => Some(*value),
            Json::String(value) => value.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    pub fn array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Object(entries) => Some(entries),
            _ => None,
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn parse(mut self) -> Result<Json, String> {
        self.whitespace();
        let value = self.value()?;
        self.whitespace();
        if self.pos != self.bytes.len() {
            return Err("лишние символы после JSON".to_string());
        }
        Ok(value)
    }

    fn whitespace(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            self.pos += 1;
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.whitespace();
        match self.bytes.get(self.pos).copied() {
            Some(b'"') => Ok(Json::String(self.string()?)),
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b't') => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(format!("неожидаемый байт в позиции {}", self.pos)),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(())
        } else {
            Err(format!("неверный литерал в позиции {}", self.pos))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err("ожидалась строка".to_string());
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(&byte) = self.bytes.get(self.pos) {
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escape = *self.bytes.get(self.pos).ok_or("незавершённый escape")?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            let code = if (0xD800..=0xDBFF).contains(&first) {
                                if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                    return Err("неверная пара суррогатов".to_string());
                                }
                                self.pos += 2;
                                let second = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&second) {
                                    return Err("неверный младший суррогат".to_string());
                                }
                                0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
                            } else {
                                first
                            };
                            out.push(char::from_u32(code).ok_or("неверный Unicode")?);
                        }
                        _ => return Err("неизвестный escape".to_string()),
                    }
                }
                0..=0x1f => return Err("управляющий символ в строке".to_string()),
                _ => {
                    let start = self.pos - 1;
                    let length = match byte {
                        0x00..=0x7f => 1,
                        0xc0..=0xdf => 2,
                        0xe0..=0xef => 3,
                        0xf0..=0xf7 => 4,
                        _ => 1,
                    };
                    let slice = self
                        .bytes
                        .get(start..start + length)
                        .ok_or("оборванная UTF-8 последовательность")?;
                    out.push_str(std::str::from_utf8(slice).map_err(|_| "неверная UTF-8")?);
                    self.pos = start + length;
                }
            }
        }
        Err("незакрытая строка".to_string())
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or("неверное \\u")?;
        self.pos += 4;
        let text = std::str::from_utf8(slice).map_err(|_| "неверное \\u")?;
        u32::from_str_radix(text, 16).map_err(|_| "неверное \\u".to_string())
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        while self.bytes.get(self.pos).is_some_and(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E')
        }) {
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "число")?;
        text.parse::<f64>()
            .map(Json::Number)
            .map_err(|_| "неверное число".to_string())
    }

    fn array(&mut self) -> Result<Json, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.whitespace();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.whitespace();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err("ожидалась запятая или ]".to_string()),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.pos += 1;
        let mut entries = Vec::new();
        self.whitespace();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(Json::Object(entries));
        }
        loop {
            self.whitespace();
            let key = self.string()?;
            self.whitespace();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err("ожидалось двоеточие".to_string());
            }
            self.pos += 1;
            let value = self.value()?;
            entries.push((key, value));
            self.whitespace();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(entries));
                }
                _ => return Err("ожидалась запятая или }".to_string()),
            }
        }
    }
}

pub fn parse_json(text: &str) -> Result<Json, String> {
    Parser::new(text).parse()
}

/// Достаёт первый JSON-объект из ответа модели (модель иногда добавляет
/// пояснения или оборачивает ответ в markdown-блок).
fn parse_model_object(content: &str) -> Option<Json> {
    let start = content.find('{')?;
    let end = content.rfind('}')?;
    if end <= start {
        return None;
    }
    parse_json(&content[start..=end]).ok()
}

pub fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            c if (c as u32) < 0x20 => {
                let _ = std::fmt::Write::write_fmt(out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn format_number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        value.to_string()
    }
}

fn json_number(out: &mut String, key: &str, value: f64) {
    push_json_string(out, key);
    out.push(':');
    out.push_str(&format_number(value));
}

fn json_text(out: &mut String, key: &str, value: &str) {
    push_json_string(out, key);
    out.push(':');
    push_json_string(out, value);
}

fn json_bool(out: &mut String, key: &str, value: bool) {
    push_json_string(out, key);
    out.push(':');
    out.push_str(if value { "true" } else { "false" });
}

pub fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

// ------------------------------------------------------------------ config

#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub model: String,
    pub max_calls: usize,
    pub timeout_ms: u64,
}

impl AgentConfig {
    pub fn from_env() -> Self {
        let model = std::env::var("EAR_AGENT_MODEL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        let max_calls = std::env::var("EAR_AGENT_MAX_CALLS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| *value >= 1 && *value <= 20)
            .unwrap_or(DEFAULT_MAX_CALLS);
        let timeout_ms = std::env::var("EAR_AGENT_TIMEOUT_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value >= 1_000 && *value <= 120_000)
            .unwrap_or(DEFAULT_TIMEOUT_MS);
        Self {
            model,
            max_calls,
            timeout_ms,
        }
    }

    pub fn for_test(max_calls: usize, timeout_ms: u64) -> Self {
        Self {
            model: DEFAULT_MODEL.to_string(),
            max_calls,
            timeout_ms,
        }
    }
}

/// Ключ берётся только из окружения; значение никогда не выводится.
pub fn api_key() -> Option<String> {
    std::env::var("OPENROUTER_API_KEY")
        .ok()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
}

#[derive(Clone, Debug)]
pub struct Message {
    pub role: &'static str,
    pub content: String,
}

#[derive(Clone, Debug)]
pub struct ModelReply {
    pub content: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// Фактическая стоимость, которую вернул провайдер. `None` = не сообщена.
    pub cost_usd: Option<f64>,
}

pub trait ModelTransport {
    fn call(&self, messages: &[Message], config: &AgentConfig) -> Result<ModelReply, String>;
}

/// Реальный вызов OpenRouter через `curl`. Только стандартная библиотека.
pub struct CurlTransport;

impl CurlTransport {
    pub fn availability() -> bool {
        api_key().is_some()
    }
}

impl ModelTransport for CurlTransport {
    fn call(&self, messages: &[Message], config: &AgentConfig) -> Result<ModelReply, String> {
        let key = api_key().ok_or_else(|| "agent_unavailable".to_string())?;
        let mut body = String::from("{\"model\":");
        push_json_string(&mut body, &config.model);
        body.push_str(",\"messages\":[");
        for (index, message) in messages.iter().enumerate() {
            if index > 0 {
                body.push(',');
            }
            body.push_str("{\"role\":");
            push_json_string(&mut body, message.role);
            body.push_str(",\"content\":");
            push_json_string(&mut body, &message.content);
            body.push('}');
        }
        body.push_str("],\"temperature\":0,\"max_tokens\":900}");

        let seconds = (config.timeout_ms.max(1_000) as f64) / 1000.0;
        // Ни один аргумент, ни stderr не попадают в логи: в заголовке есть ключ.
        let output = Command::new("curl")
            .arg("-sS")
            .arg("--fail-with-body")
            .arg("--max-time")
            .arg(format!("{seconds:.3}"))
            .arg("-H")
            .arg(format!("Authorization: Bearer {key}"))
            .arg("-H")
            .arg("Content-Type: application/json")
            .arg("--data-binary")
            .arg(&body)
            .arg(OPENROUTER_URL)
            .output()
            .map_err(|_| "agent_unavailable".to_string())?;
        if !output.status.success() {
            return Err(format!(
                "model_http_{}",
                output.status.code().unwrap_or_default()
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let root = parse_json(text.trim()).map_err(|_| "model_bad_json".to_string())?;
        if root.get("error").is_some() {
            return Err("model_error".to_string());
        }
        let content = root
            .get("choices")
            .and_then(Json::array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("message"))
            .and_then(|message| message.get("content"))
            .and_then(Json::text)
            .ok_or_else(|| "model_bad_json".to_string())?;
        let usage = root.get("usage");
        let prompt_tokens = usage
            .and_then(|value| value.get("prompt_tokens"))
            .and_then(Json::number)
            .unwrap_or(0.0) as u64;
        let completion_tokens = usage
            .and_then(|value| value.get("completion_tokens"))
            .and_then(Json::number)
            .unwrap_or(0.0) as u64;
        let cost_usd = usage
            .and_then(|value| value.get("cost").or_else(|| value.get("total_cost")))
            .and_then(Json::number)
            .filter(|value| value.is_finite() && *value >= 0.0);
        Ok(ModelReply {
            content,
            prompt_tokens,
            completion_tokens,
            cost_usd,
        })
    }
}

// ------------------------------------------------------------------ result

#[derive(Clone, Debug, Default)]
pub struct Usage {
    pub calls: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Clone, Debug)]
pub struct Step {
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct AlternativeView {
    pub doc_id: u64,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ToolCallable {
    pub calls: usize,
}

#[derive(Clone, Debug)]
pub struct AgentResult {
    pub answer: String,
    pub steps: Vec<Step>,
    pub products: Vec<u64>,
    pub alternatives: Vec<AlternativeView>,
    pub clarification: Option<String>,
    pub usage: Usage,
    pub error: Option<String>,
}

impl AgentResult {
    /// Точный контракт ответа UI. Карточки строятся сервером из реальных
    /// `Document`, поэтому модель не может подменить цену или заголовок.
    pub fn to_json<F>(&self, card: F) -> String
    where
        F: Fn(u64) -> Option<String>,
    {
        let mut out = String::from("{");
        json_text(&mut out, "answer", &self.answer);
        out.push_str(",\"steps\":[");
        for (index, step) in self.steps.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push('{');
            json_text(&mut out, "title", &step.title);
            out.push(',');
            json_text(&mut out, "detail", &step.detail);
            out.push('}');
        }
        out.push_str("],\"products\":[");
        let mut cards = Vec::new();
        for id in &self.products {
            if let Some(value) = card(*id) {
                cards.push(value);
            }
        }
        out.push_str(&cards.join(","));
        out.push_str("],\"alternatives\":[");
        let mut alternatives = Vec::new();
        for alternative in &self.alternatives {
            let Some(value) = card(alternative.doc_id) else {
                continue;
            };
            let mut item = String::from("{");
            let _ = std::fmt::Write::write_fmt(
                &mut item,
                format_args!("\"doc_id\":{},", alternative.doc_id),
            );
            item.push_str("\"reasons\":[");
            for (index, reason) in alternative.reasons.iter().enumerate() {
                if index > 0 {
                    item.push(',');
                }
                push_json_string(&mut item, reason);
            }
            item.push_str("],\"card\":");
            item.push_str(&value);
            item.push('}');
            alternatives.push(item);
        }
        out.push_str(&alternatives.join(","));
        out.push_str("],\"clarification\":");
        match &self.clarification {
            Some(value) => push_json_string(&mut out, value),
            None => out.push_str("null"),
        }
        out.push_str(",\"usage\":{\"calls\":");
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{}", self.usage.calls));
        out.push_str(",\"prompt_tokens\":");
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{}", self.usage.prompt_tokens));
        out.push_str(",\"completion_tokens\":");
        let _ =
            std::fmt::Write::write_fmt(&mut out, format_args!("{}", self.usage.completion_tokens));
        out.push_str(",\"cost_usd\":");
        out.push_str(&format_number(self.usage.cost_usd));
        out.push('}');
        out.push_str(",\"error\":");
        match &self.error {
            Some(value) => push_json_string(&mut out, value),
            None => out.push_str("null"),
        }
        out.push('}');
        out
    }
}

// ------------------------------------------------------------------ system

const SYSTEM_PROMPT: &str = "Ты консультант EAR Search по каталогу товаров. \
Отвечай на русском, кратко и только фактами, полученными от инструментов. \
Никогда не выдумывай товары, цены, характеристики и совместимость. \
Если данных недостаточно, задай конкретный уточняющий вопрос (например, сколько пользователей 1C и какой бюджет) \
и верни type=\"final\" с полем clarification.\n\
Инструменты (вызывай по одному за ответ):\n\
search_products {\"query\":\"...\",\"k\":5} — реальные хиты с doc_id, ценой, вендором;\n\
get_product {\"doc_id\":1} — реальные атрибуты товара;\n\
compare_products {\"doc_ids\":[1,2]} — сравнение атрибутов;\n\
find_alternatives {\"query\":\"...\"} — точные совпадения и обоснованные альтернативы;\n\
get_recommendations {\"doc_id\":1} — подтверждённые связи;\n\
validate_constraints {\"query\":\"...\",\"doc_id\":1} — проверка жёстких ограничений;\n\
calculate_total {\"doc_ids\":[1,2],\"quantity\":1} — сумма реальных цен.\n\
Формат ответа ровно один JSON-объект, без пояснений вокруг:\n\
{\"type\":\"tool\",\"tool\":\"search_products\",\"arguments\":{...}}\n\
или\n\
{\"type\":\"final\",\"answer\":\"...\",\"doc_ids\":[1,2],\"clarification\":null}\n\
В doc_ids указывай только id, которые вернули инструменты.";

// ------------------------------------------------------------------ runtime

pub struct AgentRuntime<'a> {
    engine: &'a SearchEngine,
    by_id: &'a HashMap<u64, usize>,
    relations: &'a [Relation],
}

impl<'a> AgentRuntime<'a> {
    pub fn new(
        engine: &'a SearchEngine,
        by_id: &'a HashMap<u64, usize>,
        relations: &'a [Relation],
    ) -> Self {
        Self {
            engine,
            by_id,
            relations,
        }
    }

    pub fn document(&self, id: u64) -> Option<&'a Document> {
        let index = self.by_id.get(&id)?;
        self.engine.documents().get(*index)
    }

    pub fn validate_ids(&self, ids: &[u64]) -> bool {
        ids.iter().all(|id| self.by_id.contains_key(id))
    }

    /// Проверка цены: и число, и подпись должны совпадать с реальным полем.
    pub fn validate_price_claim(&self, id: u64, value: f64, text: &str) -> bool {
        let Some(document) = self.document(id) else {
            return false;
        };
        let real = attribute(document, "price")
            .and_then(|attribute| match attribute {
                AttributeValue::Number { value, .. } => Some(*value),
                AttributeValue::Text(text) => text.trim().parse::<f64>().ok(),
            })
            .filter(|price| price.is_finite() && *price > 0.0);
        match real {
            Some(price) => (price - value).abs() < 0.005 && text.contains(&format_number(price)),
            None => false,
        }
    }

    fn price(document: &Document) -> Option<f64> {
        attribute(document, "price")
            .and_then(|value| match value {
                AttributeValue::Number { value, .. } => Some(*value),
                AttributeValue::Text(text) => text.trim().parse::<f64>().ok(),
            })
            .filter(|value| value.is_finite() && *value > 0.0)
    }

    fn card_fact(document: &Document, id: u64) -> String {
        let mut out = String::from("{");
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\"doc_id\":{id},"));
        json_text(&mut out, "title", &document.title);
        out.push(',');
        json_text(&mut out, "sku", &document.sku);
        out.push(',');
        json_text(
            &mut out,
            "price",
            &Self::price(document).map(format_number).unwrap_or_default(),
        );
        out.push(',');
        json_text(&mut out, "vendor", &attribute_text(document, "vendor"));
        out.push(',');
        json_text(
            &mut out,
            "availability",
            &attribute_text(document, "available"),
        );
        out.push('}');
        out
    }

    pub fn call_tool(&self, tool: &str, arguments: &str) -> Result<String, String> {
        let args = parse_json(arguments).map_err(|_| "bad_arguments".to_string())?;
        match tool {
            "search_products" => self.tool_search_products(&args),
            "get_product" => self.tool_get_product(&args),
            "compare_products" => self.tool_compare_products(&args),
            "find_alternatives" => self.tool_find_alternatives(&args),
            "get_recommendations" => self.tool_get_recommendations(&args),
            "validate_constraints" => self.tool_validate_constraints(&args),
            "calculate_total" => self.tool_calculate_total(&args),
            _ => Err("unknown_tool".to_string()),
        }
    }

    fn tool_search_products(&self, args: &Json) -> Result<String, String> {
        let query = args.get("query").and_then(Json::text).unwrap_or_default();
        let k = args
            .get("k")
            .and_then(Json::number)
            .map(|value| value as usize)
            .unwrap_or(5)
            .clamp(1, 20);
        let hits = self
            .engine
            .search_diverse_ranked(&query, Context::default(), k, 1);
        let mut items = Vec::new();
        for hit in hits {
            if let Some(document) = self.document(hit.doc_id) {
                // Валидация каждого id immediately после результата инструмента.
                if !self.validate_ids(&[hit.doc_id]) {
                    continue;
                }
                items.push(Self::card_fact(document, hit.doc_id));
            }
        }
        let mut out = String::from("{\"tool\":\"search_products\",\"items\":[");
        out.push_str(&items.join(","));
        out.push_str("]}");
        Ok(out)
    }

    fn tool_get_product(&self, args: &Json) -> Result<String, String> {
        let id = args
            .get("doc_id")
            .and_then(Json::number)
            .map(|value| value as u64)
            .ok_or("missing_doc_id")?;
        let document = self.document(id).ok_or("unknown_doc_id")?;
        let mut attributes = Vec::new();
        for (key, value) in &document.attributes {
            let mut item = String::from("{");
            json_text(&mut item, "key", key);
            item.push(',');
            json_text(&mut item, "value", &attribute_text_value(value));
            item.push('}');
            attributes.push(item);
        }
        let mut out = String::from("{\"tool\":\"get_product\",");
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\"doc_id\":{id},"));
        json_text(&mut out, "title", &document.title);
        out.push_str(",\"attributes\":[");
        out.push_str(&attributes.join(","));
        out.push_str("]}");
        Ok(out)
    }

    fn tool_compare_products(&self, args: &Json) -> Result<String, String> {
        let ids: Vec<u64> = args
            .get("doc_ids")
            .and_then(Json::array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Json::number)
                    .map(|value| value as u64)
                    .take(6)
                    .collect()
            })
            .unwrap_or_default();
        if ids.is_empty() || !self.validate_ids(&ids) {
            return Err("unknown_doc_id".to_string());
        }
        let documents: Vec<&Document> = ids.iter().filter_map(|id| self.document(*id)).collect();
        let mut rows = Vec::new();
        for (id, document) in ids.iter().zip(documents.iter()) {
            rows.push(Self::card_fact(document, *id));
        }
        let mut diff = Vec::new();
        if let Some(first) = documents.first() {
            for (key, value) in &first.attributes {
                if documents.iter().all(|doc| attribute(doc, key).is_some())
                    && documents.iter().any(|doc| {
                        attribute(doc, key).map(attribute_text_value)
                            != Some(attribute_text_value(value))
                    })
                {
                    let mut row = String::from("{");
                    json_text(&mut row, "key", key);
                    row.push_str(",\"values\":[");
                    // Каждое значение берём из соответствующего документа.
                    let values: Vec<String> = documents
                        .iter()
                        .map(|doc| {
                            let mut item = String::new();
                            push_json_string(
                                &mut item,
                                &attribute(doc, key)
                                    .map(attribute_text_value)
                                    .unwrap_or_default(),
                            );
                            item
                        })
                        .collect();
                    row.push_str(&values.join(","));
                    row.push_str("]}");
                    diff.push(row);
                }
            }
        }
        let mut out = String::from("{\"tool\":\"compare_products\",\"items\":[");
        out.push_str(&rows.join(","));
        out.push_str("],\"diff\":[");
        out.push_str(&diff.join(","));
        out.push_str("]}");
        Ok(out)
    }

    fn tool_find_alternatives(&self, args: &Json) -> Result<String, String> {
        let query = args.get("query").and_then(Json::text).unwrap_or_default();
        let channel = self
            .engine
            .search_with_alternatives(&query, Context::default(), 10, 1);
        let exact: Vec<u64> = channel
            .exact_matches
            .into_iter()
            .filter(|id| self.validate_ids(&[*id]))
            .collect();
        let mut alternatives = Vec::new();
        for alternative in &channel.alternatives {
            if !self.validate_ids(&[alternative.doc_id]) {
                continue;
            }
            let reasons: Vec<String> = alternative.reasons.iter().map(reason_describe).collect();
            let mut row = String::from("{");
            let _ = std::fmt::Write::write_fmt(
                &mut row,
                format_args!("\"doc_id\":{},\"reasons\":[", alternative.doc_id),
            );
            for (index, reason) in reasons.iter().enumerate() {
                if index > 0 {
                    row.push(',');
                }
                push_json_string(&mut row, reason);
            }
            if let Some(document) = self.document(alternative.doc_id) {
                row.push_str("],\"card\":");
                row.push_str(&Self::card_fact(document, alternative.doc_id));
                row.push('}');
                alternatives.push(row);
            }
        }
        let mut out = String::from("{\"tool\":\"find_alternatives\",\"exact\":[");
        out.push_str(
            &exact
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push_str("],\"alternatives\":[");
        out.push_str(&alternatives.join(","));
        out.push_str("]}");
        Ok(out)
    }

    fn tool_get_recommendations(&self, args: &Json) -> Result<String, String> {
        let id = args
            .get("doc_id")
            .and_then(Json::number)
            .map(|value| value as u64)
            .ok_or("missing_doc_id")?;
        let document = self.document(id).ok_or("unknown_doc_id")?;
        let recommendations = recommend(
            document,
            self.engine.documents(),
            self.relations,
            self.engine.knowledge(),
            8,
        );
        let mut items = Vec::new();
        for recommendation in recommendations {
            if !self.validate_ids(&[recommendation.doc_id]) {
                continue;
            }
            let Some(candidate) = self.document(recommendation.doc_id) else {
                continue;
            };
            let mut row = String::from("{");
            let _ = std::fmt::Write::write_fmt(
                &mut row,
                format_args!("\"doc_id\":{},\"kind\":", recommendation.doc_id),
            );
            push_json_string(&mut row, recommendation_kind(recommendation.kind));
            row.push_str(",\"reason\":");
            push_json_string(&mut row, &recommendation.reason);
            row.push_str(",\"card\":");
            row.push_str(&Self::card_fact(candidate, recommendation.doc_id));
            row.push('}');
            items.push(row);
        }
        let mut out = String::from("{\"tool\":\"get_recommendations\",\"items\":[");
        out.push_str(&items.join(","));
        out.push_str("]}");
        Ok(out)
    }

    fn tool_validate_constraints(&self, args: &Json) -> Result<String, String> {
        let query = args.get("query").and_then(Json::text).unwrap_or_default();
        let id = args
            .get("doc_id")
            .and_then(Json::number)
            .map(|value| value as u64)
            .ok_or("missing_doc_id")?;
        let document = self.document(id).ok_or("unknown_doc_id")?;
        let constraints = self.constraints_for(&query);
        let satisfies = document_satisfies(&constraints, document);
        let violation = violation_reason(&constraints, document).unwrap_or("none");
        let mut out = String::from("{");
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\"doc_id\":{id},"));
        json_bool(&mut out, "satisfies", satisfies);
        out.push(',');
        json_text(&mut out, "violation", violation);
        out.push('}');
        Ok(out)
    }

    fn tool_calculate_total(&self, args: &Json) -> Result<String, String> {
        let ids: Vec<u64> = args
            .get("doc_ids")
            .and_then(Json::array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Json::number)
                    .map(|value| value as u64)
                    .take(50)
                    .collect()
            })
            .unwrap_or_default();
        let quantity = args
            .get("quantity")
            .and_then(Json::number)
            .map(|value| value as usize)
            .unwrap_or(1)
            .clamp(1, 1_000);
        let mut sum = 0.0;
        let mut priced = 0usize;
        for id in &ids {
            if let Some(document) = self.document(*id) {
                if let Some(price) = Self::price(document) {
                    sum += price;
                    priced += 1;
                }
            }
        }
        let total = sum * quantity as f64;
        let mut out = String::from("{");
        json_number(&mut out, "total", total);
        out.push(',');
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\"priced\":{priced},"));
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\"requested\":{},", ids.len()));
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\"quantity\":{quantity}}}"));
        Ok(out)
    }

    fn ordinary_search_ids(&self, query: &str) -> Vec<u64> {
        if query.trim().is_empty() {
            return Vec::new();
        }
        self.engine
            .search_diverse_ranked(query, Context::default(), 5, 1)
            .into_iter()
            .map(|hit| hit.doc_id)
            .filter(|id| self.validate_ids(&[*id]))
            .collect()
    }

    /// Те же ограничения, что использует инструмент validate_constraints.
    /// Словесное «до миллиона» раскрывается здесь до языкового конвейера:
    /// иначе жёсткая цена из исходного запроса теряется и финальный гейт
    /// пропускает товары дороже бюджета.
    fn constraints_for(&self, query: &str) -> QueryConstraints {
        let expanded = expand_budget_words(query);
        let normalized =
            normalize_with(&expanded, Context { price: true }, self.engine.dictionary());
        extract_constraints_from_normalized(normalized)
    }

    /// Финальный гейт: id должен существовать И удовлетворять жёстким
    /// ограничениям исходного запроса (цена, память, бренд, модель, SKU).
    fn revalidate_final(&self, query: &str, ids: &[u64]) -> (Vec<u64>, Vec<u64>) {
        let constraints = self.constraints_for(query);
        let mut accepted = Vec::new();
        let mut rejected = Vec::new();
        let mut seen = HashSet::new();
        for id in ids {
            if !seen.insert(*id) {
                continue;
            }
            let ok = self
                .document(*id)
                .is_some_and(|document| document_satisfies(&constraints, document));
            if ok {
                accepted.push(*id);
            } else {
                rejected.push(*id);
            }
        }
        (accepted, rejected)
    }

    /// Проза модели допустима, только если она не упоминает исключённые id,
    /// цены и товары. Любое нарушение заставляет пересобрать ответ из
    /// проверенных документов.
    fn final_prose_is_safe(
        &self,
        answer: &str,
        verified: &[u64],
        rejected: &[u64],
        steps: &[Step],
    ) -> bool {
        if !rejected.is_empty() || !self.answer_grounded(answer, verified, steps) {
            return false;
        }
        let verified_prices: HashSet<String> = verified
            .iter()
            .filter_map(|id| self.document(*id))
            .filter_map(Self::price)
            .map(format_number)
            .collect();
        for claim in answer_price_claims(answer) {
            if !verified_prices.contains(&claim) {
                return false;
            }
        }
        for token in numeric_tokens(answer) {
            if let Ok(id) = token.parse::<u64>() {
                if self.by_id.contains_key(&id) && !verified.contains(&id) {
                    return false;
                }
            }
        }
        true
    }

    /// Альтернативы приходят только из реального канала find_alternatives и
    /// всегда лежат отдельно от products, с причинами ослабления.
    fn add_alternatives(&self, query: &str, result: &mut AgentResult) {
        if !result.alternatives.is_empty() {
            return;
        }
        let mut args = String::from("{\"query\":");
        push_json_string(&mut args, query);
        args.push('}');
        if let Ok(detail) = self.call_tool("find_alternatives", &args) {
            self.collect_alternatives(&detail, &mut result.alternatives);
            result.steps.push(Step {
                title: "Обоснованные альтернативы".to_string(),
                detail,
            });
        }
    }

    /// Если канал find_alternatives пуст, но есть реальные товары, не прошедшие
    /// гейт, показываем их отдельно с настоящей причиной нарушения — никогда
    /// не в `products` и не в тексте ответа.
    fn add_rejected_alternatives(&self, query: &str, rejected: &[u64], result: &mut AgentResult) {
        if !result.alternatives.is_empty() || rejected.is_empty() {
            return;
        }
        let constraints = self.constraints_for(query);
        for id in rejected {
            let Some(document) = self.document(*id) else {
                continue;
            };
            let violation = violation_reason(&constraints, document)
                .unwrap_or("constraint_violation")
                .to_string();
            let price = Self::price(document)
                .map(format_number)
                .unwrap_or_else(|| "не указана".to_string());
            result.alternatives.push(AlternativeView {
                doc_id: *id,
                reasons: vec![format!("{violation}: цена {price} RUR")],
            });
        }
    }

    /// Короткое человеческое описание реального результата инструмента.
    /// Структурный JSON остаётся только в сообщениях для модели.
    fn describe_tool_result(&self, tool: &str, detail: &str, query: &str) -> String {
        let Ok(root) = parse_json(detail) else {
            return "Инструмент вернул проверенные данные каталога.".to_string();
        };
        let item_titles = |values: Option<&[Json]>| -> Vec<String> {
            values
                .unwrap_or(&[])
                .iter()
                .take(3)
                .filter_map(|item| item.get("title").and_then(Json::text))
                .collect()
        };
        let sentence = match tool {
            "search_products" => {
                let items = root.get("items").and_then(Json::array).unwrap_or(&[]);
                let names = item_titles(Some(items));
                if names.is_empty() {
                    "Товары по запросу не найдены.".to_string()
                } else {
                    format!("Найдено {} товаров: {}", items.len(), names.join(", "))
                }
            }
            "get_product" => {
                let id = root
                    .get("doc_id")
                    .and_then(Json::number)
                    .map(|value| value as u64)
                    .unwrap_or_default();
                let title = self
                    .document(id)
                    .map(|document| document.title.clone())
                    .unwrap_or_else(|| root.get("title").and_then(Json::text).unwrap_or_default());
                let attributes = root.get("attributes").and_then(Json::array).unwrap_or(&[]);
                let find_value = |key_match: fn(&str) -> bool| -> String {
                    attributes
                        .iter()
                        .find(|item| {
                            item.get("key")
                                .and_then(Json::text)
                                .is_some_and(|key| key_match(&key.to_lowercase()))
                        })
                        .and_then(|item| item.get("value").and_then(Json::text))
                        .unwrap_or_default()
                };
                let price = find_value(|key| key == "price")
                    .split_whitespace()
                    .next()
                    .and_then(|value| value.parse::<f64>().ok())
                    .map(money)
                    .unwrap_or_default();
                let extra = find_value(|key| {
                    key.contains("памят") || key.contains("memory") || key.contains("ddr")
                });
                let vendor = find_value(|key| key == "vendor" || key == "бренд");
                let detail = if !extra.is_empty() {
                    extra
                } else if !vendor.is_empty() {
                    vendor
                } else {
                    "характеристики из каталога".to_string()
                };
                format!("Карточка: {title}, {price}, {detail}")
            }
            "compare_products" => {
                let items = root.get("items").and_then(Json::array).unwrap_or(&[]);
                format!(
                    "Сравнено товаров: {}: {}",
                    items.len(),
                    item_titles(Some(items)).join(", ")
                )
            }
            "find_alternatives" => {
                let alternatives = root
                    .get("alternatives")
                    .and_then(Json::array)
                    .unwrap_or(&[]);
                let exact = root.get("exact").and_then(Json::array).unwrap_or(&[]);
                let reason = alternatives
                    .first()
                    .and_then(|item| item.get("reasons").and_then(Json::array))
                    .and_then(|reasons| reasons.first())
                    .and_then(Json::text)
                    .unwrap_or_default();
                let reason = if reason.to_lowercase().contains("over budget")
                    || reason.contains("price_exceeded")
                {
                    "превышение бюджета".to_string()
                } else {
                    reason
                };
                if alternatives.is_empty() {
                    format!(
                        "Точных совпадений: {}; обоснованных альтернатив нет",
                        exact.len()
                    )
                } else {
                    format!("Найдено {} альтернатив: {}", alternatives.len(), reason)
                }
            }
            "get_recommendations" => {
                let items = root.get("items").and_then(Json::array).unwrap_or(&[]);
                format!(
                    "Подтверждённых связей: {}: {}",
                    items.len(),
                    item_titles(Some(items)).join(", ")
                )
            }
            "validate_constraints" => {
                let id = root
                    .get("doc_id")
                    .and_then(Json::number)
                    .map(|value| value as u64)
                    .unwrap_or_default();
                let title = self
                    .document(id)
                    .map(|document| document.title.clone())
                    .unwrap_or_default();
                let violation = root
                    .get("violation")
                    .and_then(Json::text)
                    .unwrap_or_default();
                let satisfies = root.get("satisfies").and_then(Json::object).is_none()
                    && root.get("satisfies").and_then(Json::text).as_deref() == Some("true");
                if satisfies {
                    format!("Ограничения соблюдены: {title}")
                } else {
                    let reason = match violation.as_str() {
                        "price_exceeded" => match self.constraints_for(query).price_max {
                            Some(max) => format!("цена выше {}", money(max)),
                            None => "цена выше максимума".to_string(),
                        },
                        "price_below_min" => "цена ниже минимума".to_string(),
                        "brand_missing" => "бренд не совпадает с запросом".to_string(),
                        _ => "характеристики не соответствуют запросу".to_string(),
                    };
                    format!("Ограничение нарушено: {reason}")
                }
            }
            "calculate_total" => {
                let total = root
                    .get("total")
                    .and_then(Json::number)
                    .map(money)
                    .unwrap_or_default();
                let priced = root
                    .get("priced")
                    .and_then(Json::number)
                    .map(|value| value as usize)
                    .unwrap_or_default();
                format!("Сумма по ценам каталога: {total} (товаров с ценой: {priced})")
            }
            _ => "Инструмент вернул проверенные данные каталога.".to_string(),
        };
        clean_prose(&sentence)
    }

    fn verified_answer(&self, verified: &[u64], rejected: &[u64], alternatives: bool) -> String {
        if verified.is_empty() {
            let mut out = String::from(
                "Ни один из найденных товаров не удовлетворяет ограничениям запроса \
                 (например, цена выше заданного максимума).",
            );
            if alternatives {
                out.push_str(" Обоснованные альтернативы с указанием причин показаны отдельно.");
            }
            out
        } else {
            let mut out = self.summary(verified);
            if !rejected.is_empty() {
                out.push_str(
                    " Товары, нарушающие ограничения запроса (например, цена выше максимума), \
                     исключены из ответа.",
                );
            }
            out
        }
    }

    pub fn run(
        &self,
        query: &str,
        session: &str,
        transport: &dyn ModelTransport,
        config: &AgentConfig,
    ) -> AgentResult {
        let _ = session; // сессия нужна вызывающему для аналитики, а не модели
        let started = Instant::now();
        let mut result = AgentResult {
            answer: String::new(),
            steps: Vec::new(),
            products: Vec::new(),
            alternatives: Vec::new(),
            clarification: None,
            usage: Usage::default(),
            error: None,
        };
        let mut messages = vec![
            Message {
                role: "system",
                content: SYSTEM_PROMPT.to_string(),
            },
            Message {
                role: "user",
                content: format!("Запрос пользователя: {query}"),
            },
        ];
        let mut final_reached = false;
        // Идентификаторы из реальных результатов инструментов: fallback собирает
        // ответ из них, уже не разбирая сырой JSON в шагах.
        let mut candidate_ids: Vec<u64> = Vec::new();

        for _ in 0..config.max_calls {
            let elapsed = started.elapsed().as_millis();
            if elapsed >= config.timeout_ms as u128 {
                break;
            }
            // Общий лимит времени, а не лимит на каждый вызов: curl получает
            // остаток бюджета, поэтому сумма вызовов не превышает timeout_ms.
            let remaining = (config.timeout_ms as u128 - elapsed) as u64;
            if remaining < 1_000 {
                break;
            }
            let budget = AgentConfig {
                model: config.model.clone(),
                max_calls: config.max_calls,
                timeout_ms: remaining,
            };
            let reply = match transport.call(&messages, &budget) {
                Ok(reply) => reply,
                Err(_) => {
                    result.error = Some("agent_unavailable".to_string());
                    break;
                }
            };
            result.usage.calls += 1;
            result.usage.prompt_tokens += reply.prompt_tokens;
            result.usage.completion_tokens += reply.completion_tokens;
            result.usage.cost_usd += reply.cost_usd.unwrap_or(0.0);

            let Some(command) = parse_model_object(&reply.content) else {
                result.clarification = Some(
                    "Не удалось разобрать план. Уточните запрос: какой товар и бюджет вас интересуют?"
                        .to_string(),
                );
                break;
            };
            match command.get("type").and_then(Json::text).as_deref() {
                Some("tool") => {
                    let tool = command.get("tool").and_then(Json::text).unwrap_or_default();
                    let arguments = command
                        .get("arguments")
                        .map(stringify_json)
                        .unwrap_or_else(|| "{}".to_string());
                    match self.call_tool(&tool, &arguments) {
                        Ok(detail) => {
                            if tool == "find_alternatives" {
                                self.collect_alternatives(&detail, &mut result.alternatives);
                            }
                            if let Some(ids) = extract_ids(&detail)
                                .or_else(|| extract_single_id(&detail).map(|id| vec![id]))
                            {
                                for id in ids {
                                    if !candidate_ids.contains(&id) {
                                        candidate_ids.push(id);
                                    }
                                }
                            }
                            result.steps.push(Step {
                                title: tool_title(&tool).to_string(),
                                detail: self.describe_tool_result(&tool, &detail, query),
                            });
                            messages.push(Message {
                                role: "assistant",
                                content: reply.content,
                            });
                            messages.push(Message {
                                role: "user",
                                content: format!("Результат инструмента: {detail}"),
                            });
                        }
                        Err(error) => {
                            messages.push(Message {
                                role: "user",
                                content: format!(
                                    "Инструмент {tool} отверг аргументы ({error}). Повторите с существующим doc_id."
                                ),
                            });
                        }
                    }
                }
                Some("final") => {
                    let answer = command
                        .get("answer")
                        .and_then(Json::text)
                        .unwrap_or_default();
                    let ids: Vec<u64> = command
                        .get("doc_ids")
                        .and_then(Json::array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Json::number)
                                .map(|value| value as u64)
                                .collect()
                        })
                        .unwrap_or_default();
                    let unknown: Vec<u64> = ids
                        .iter()
                        .copied()
                        .filter(|id| self.document(*id).is_none())
                        .collect();
                    if !unknown.is_empty() {
                        result.clarification = Some(
                            "Часть указанных позиций отсутствует в каталоге. Уточните, какие именно товары вы имели в виду?"
                                .to_string(),
                        );
                    }
                    // Финальный гейт: id должен существовать И проходить жёсткие
                    // ограничения запроса. Нарушители не попадают ни в products,
                    // ни в текст ответа.
                    let (verified, rejected) = self.revalidate_final(query, &ids);
                    if rejected.iter().any(|id| self.document(*id).is_some()) {
                        result.clarification = Some(
                            "Часть найденных товаров не удовлетворяет ограничениям запроса \
                             (цена выше максимума). Уточните бюджет или выберите обоснованную альтернативу."
                                .to_string(),
                        );
                    }
                    if let Some(clarification) = command.get("clarification").and_then(Json::text) {
                        if !clarification.trim().is_empty() && rejected.is_empty() {
                            result.clarification = Some(clean_prose(&clarification));
                        }
                    }
                    result.products = verified.clone();
                    let proposed = if answer.trim().is_empty() {
                        self.summary(&verified)
                    } else {
                        clean_prose(&answer)
                    };
                    if verified.is_empty() && !rejected.is_empty() {
                        self.add_alternatives(query, &mut result);
                        self.add_rejected_alternatives(query, &rejected, &mut result);
                    }
                    if self.final_prose_is_safe(&proposed, &verified, &rejected, &result.steps) {
                        result.answer = proposed;
                    } else {
                        result.answer = self.verified_answer(
                            &verified,
                            &rejected,
                            !result.alternatives.is_empty(),
                        );
                        if result.clarification.is_none() {
                            result.clarification = Some(
                                "Часть указанных цен не подтверждена каталогом. Ниже только проверенные данные; уточните запрос."
                                    .to_string(),
                            );
                        }
                    }
                    final_reached = true;
                    break;
                }
                _ => {
                    result.clarification = Some(
                        "Уточните запрос: назовите товар, бюджет и характеристики.".to_string(),
                    );
                    break;
                }
            }
        }

        if !final_reached {
            // Предел вызовов или таймаут: отвечаем только реальными данными.
            let ids = if candidate_ids.is_empty() {
                self.ordinary_search_ids(query)
            } else {
                candidate_ids.clone()
            };
            let (verified, rejected) = self.revalidate_final(query, &ids);
            result.products = verified.iter().copied().take(10).collect();
            if verified.is_empty() && !rejected.is_empty() && result.error.is_none() {
                self.add_alternatives(query, &mut result);
                self.add_rejected_alternatives(query, &rejected, &mut result);
                result.answer =
                    self.verified_answer(&verified, &rejected, !result.alternatives.is_empty());
                result.clarification = Some(
                    "Найденные товары не удовлетворяют ограничениям запроса (цена выше максимума). Уточните бюджет или выберите альтернативу."
                        .to_string(),
                );
            } else {
                result.answer = if result.error.is_some() {
                    "Агент недоступен: показан обычный поиск по каталогу.".to_string()
                } else {
                    self.summary(&result.products)
                };
            }
        }
        if result.error.is_some() && result.products.is_empty() {
            let fallback = self.ordinary_search_ids(query);
            let (verified, _) = self.revalidate_final(query, &fallback);
            result.products = verified;
        }
        if result.products.is_empty() && result.clarification.is_none() && result.error.is_none() {
            result.clarification = Some(
                "В каталоге нет товаров по этому запросу. Уточните модель, бренд или бюджет?"
                    .to_string(),
            );
        }
        // Последний проход по всем полям, которые видит UI: ни одного сырого
        // JSON, ключей, env-переменных и деталей API.
        result.answer = clean_prose(&result.answer);
        if result.answer.is_empty() {
            result.answer = self.summary(&result.products);
        }
        for step in &mut result.steps {
            step.detail = clean_prose(&step.detail);
        }
        result.clarification = result
            .clarification
            .as_deref()
            .map(clean_prose)
            .filter(|text| !text.is_empty());
        result
    }

    fn collect_alternatives(&self, detail: &str, target: &mut Vec<AlternativeView>) {
        let Ok(root) = parse_json(detail) else {
            return;
        };
        let Some(items) = root.get("alternatives").and_then(Json::array) else {
            return;
        };
        for item in items {
            let Some(id) = item.get("doc_id").and_then(Json::number).map(|v| v as u64) else {
                continue;
            };
            if !self.validate_ids(&[id]) || target.iter().any(|alt| alt.doc_id == id) {
                continue;
            }
            let reasons = item
                .get("reasons")
                .and_then(Json::array)
                .map(|values| values.iter().filter_map(Json::text).collect())
                .unwrap_or_default();
            target.push(AlternativeView {
                doc_id: id,
                reasons,
            });
        }
    }

    /// Ценовые числа в ответе модели должны встречаться в реальных результатах
    /// инструментов. Это не блокирует обычные числа (количество, id), но не
    /// даёт модели назвать цену, которой нет в каталоге.
    fn answer_grounded(&self, answer: &str, products: &[u64], steps: &[Step]) -> bool {
        let mut grounded: HashSet<String> = HashSet::new();
        for step in steps {
            for token in numeric_tokens(&step.detail) {
                grounded.insert(token);
            }
        }
        for id in products {
            if let Some(document) = self.document(*id) {
                if let Some(price) = Self::price(document) {
                    grounded.insert(format_number(price));
                }
                grounded.insert(id.to_string());
            }
        }
        answer_price_claims(answer)
            .iter()
            .all(|claim| grounded.contains(claim))
    }

    fn summary(&self, ids: &[u64]) -> String {
        if ids.is_empty() {
            return "По этому запросу в каталоге ничего не найдено. Уточните запрос.".to_string();
        }
        let mut parts = Vec::new();
        for id in ids.iter().take(3) {
            if let Some(document) = self.document(*id) {
                parts.push(format!(
                    "{} — {} (проверено в каталоге)",
                    document.title,
                    Self::price(document)
                        .map(format_number)
                        .unwrap_or_else(|| "цена не указана".to_string())
                ));
            }
        }
        format!(
            "Нашёл {} товаров по каталогу. {}. Цены и характеристики проверены по фиду.",
            ids.len(),
            parts.join("; ")
        )
    }
}

/// «До миллиона» и «до 1 млн» значат то же, что «до 1000000». Языковой
/// конвейер распознаёт цифры, но не словесный миллион; раскрываем слово до
/// извлечения жёстких ограничений, чтобы бюджет не терялся.
fn expand_budget_words(query: &str) -> String {
    const WORDS: [(&str, &str); 5] = [
        ("полмиллиона", "500000"),
        ("миллионов", "1000000"),
        ("миллиона", "1000000"),
        ("миллион", "1000000"),
        ("млн", "1000000"),
    ];
    let mut text = query.to_string();
    for (word, digits) in WORDS {
        if !text.to_lowercase().contains(word) {
            continue;
        }
        let mut out = String::new();
        let mut rest = text.as_str();
        let folded_text = rest.to_lowercase();
        let mut folded = folded_text.as_str();
        while let Some(position) = folded.find(word) {
            let (prefix, tail) = rest.split_at(position);
            out.push_str(prefix);
            out.push_str(digits);
            rest = &tail[word.len()..];
            folded = &folded[position + word.len()..];
        }
        out.push_str(rest);
        text = out;
    }
    text
}

/// Деньги из реального ценового поля: 1143183 -> «1 143 183 ₽».
fn money(value: f64) -> String {
    let raw = format_number(value);
    let (integer, fraction) = raw.split_once('.').unwrap_or((&raw, ""));
    let mut grouped = String::new();
    for (index, ch) in integer.chars().rev().enumerate() {
        if index > 0 && index % 3 == 0 {
            grouped.push(' ');
        }
        grouped.push(ch);
    }
    let body: String = grouped.chars().rev().collect();
    if fraction.is_empty() {
        format!("{body} ₽")
    } else {
        format!("{body}.{fraction} ₽")
    }
}

/// Удаляет JSON-подобные фрагменты из текста, который видит пользователь.
/// Модель получает структурированные результаты инструментов, но в answer,
/// steps и clarification не должно попасть ни одного сырого payload-а.
fn clean_prose(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut depth = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '{' {
            depth += 1;
            index += 1;
            continue;
        }
        if ch == '}' {
            depth = depth.saturating_sub(1);
            if !out.ends_with(' ') {
                out.push(' ');
            }
            index += 1;
            continue;
        }
        if depth == 0 && ch == '"' {
            // Кавычка с двоеточием после неё — ключ JSON, а не обычная речь.
            let mut end = index + 1;
            while end < chars.len() && chars[end] != '"' {
                end += 1;
            }
            let mut after = end + 1;
            while after < chars.len() && chars[after].is_whitespace() {
                after += 1;
            }
            if after < chars.len() && chars[after] == ':' {
                index = after + 1;
                while index < chars.len() && chars[index].is_whitespace() {
                    index += 1;
                }
                if index < chars.len() && chars[index] == '"' {
                    index += 1;
                    while index < chars.len() && chars[index] != '"' {
                        index += 1;
                    }
                    index = (index + 1).min(chars.len());
                } else {
                    while index < chars.len()
                        && (chars[index].is_ascii_alphanumeric()
                            || matches!(chars[index], '.' | ',' | '-' | '_'))
                    {
                        index += 1;
                    }
                }
                continue;
            }
            out.extend(chars[index + 1..end].iter());
            index = (end + 1).min(chars.len());
            continue;
        }
        if depth == 0 {
            out.push(ch);
        }
        index += 1;
    }
    for marker in [
        "OPENROUTER_API_KEY",
        "Authorization",
        "Bearer",
        "openrouter.ai",
        "max_tokens",
        "prompt_tokens",
        "completion_tokens",
        "EAR_AGENT_",
        "/api/",
        "api/v1",
        "cost_usd",
        "doc_ids",
        "tool:",
        "search_products",
        "get_product",
        "compare_products",
        "find_alternatives",
        "get_recommendations",
        "validate_constraints",
        "calculate_total",
        "curl",
    ] {
        out = replace_ci(&out, marker, "");
    }
    out = out
        .chars()
        .map(|ch| {
            if ch == '"' || ch == '{' || ch == '}' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn replace_ci(text: &str, marker: &str, replacement: &str) -> String {
    let lower = text.to_lowercase();
    let needle = marker.to_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut folded = lower.as_str();
    while let Some(position) = folded.find(&needle) {
        let (prefix, tail) = rest.split_at(position);
        out.push_str(prefix);
        out.push_str(replacement);
        rest = &tail[needle.len()..];
        folded = &folded[position + needle.len()..];
    }
    out.push_str(rest);
    out
}

fn numeric_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() || ch == '.' || ch == ',' || ch == '-' {
            current.push(if ch == ',' { '.' } else { ch });
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
        .into_iter()
        .filter(|token| token.chars().any(|ch| ch.is_ascii_digit()))
        .collect()
}

/// Числа рядом с маркерами цены ("цена", "руб", "RUR", "стоимость").
fn answer_price_claims(answer: &str) -> Vec<String> {
    let chars: Vec<char> = answer.to_lowercase().chars().collect();
    let mut claims = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        if !chars[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let start = index;
        let mut token = String::new();
        while index < chars.len()
            && (chars[index].is_ascii_digit() || chars[index] == '.' || chars[index] == ',')
        {
            token.push(if chars[index] == ',' {
                '.'
            } else {
                chars[index]
            });
            index += 1;
        }
        let before: String = chars[start.saturating_sub(14)..start].iter().collect();
        let after: String = chars[index..(index + 10).min(chars.len())].iter().collect();
        if ["руб", "rur", "₽", "цена", "price", "стоим"]
            .iter()
            .any(|marker| before.contains(marker) || after.contains(marker))
        {
            claims.push(token);
        }
    }
    claims
}

fn extract_single_id(detail: &str) -> Option<u64> {
    let root = parse_json(detail).ok()?;
    root.get("doc_id")
        .and_then(Json::number)
        .map(|value| value as u64)
}

fn extract_ids(detail: &str) -> Option<Vec<u64>> {
    let root = parse_json(detail).ok()?;
    let candidates = root
        .get("items")
        .and_then(Json::array)
        .or_else(|| root.get("exact").and_then(Json::array))?;
    let ids: Vec<u64> = candidates
        .iter()
        .filter_map(|item| item.get("doc_id").and_then(Json::number).map(|v| v as u64))
        .collect();
    (!ids.is_empty()).then_some(ids)
}

fn stringify_json(value: &Json) -> String {
    match value {
        Json::Null => "null".to_string(),
        Json::Bool(flag) => flag.to_string(),
        Json::Number(value) => format_number(*value),
        Json::String(text) => {
            let mut out = String::new();
            push_json_string(&mut out, text);
            out
        }
        Json::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(stringify_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Json::Object(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(key, value)| {
                    let mut out = String::new();
                    push_json_string(&mut out, key);
                    out.push(':');
                    out.push_str(&stringify_json(value));
                    out
                })
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

fn tool_title(tool: &str) -> &'static str {
    match tool {
        "search_products" => "Поиск товаров",
        "get_product" => "Карточка товара",
        "compare_products" => "Сравнение характеристик",
        "find_alternatives" => "Обоснованные альтернативы",
        "get_recommendations" => "Связанные товары",
        "validate_constraints" => "Проверка ограничений",
        "calculate_total" => "Расчёт стоимости",
        _ => "Инструмент",
    }
}

fn attribute<'a>(document: &'a Document, key: &str) -> Option<&'a AttributeValue> {
    document
        .attributes
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn attribute_text(document: &Document, key: &str) -> String {
    attribute(document, key)
        .map(attribute_text_value)
        .unwrap_or_default()
}

fn attribute_text_value(value: &AttributeValue) -> String {
    match value {
        AttributeValue::Text(text) => text.clone(),
        AttributeValue::Number { value, unit } => {
            let number = format_number(*value);
            if unit.is_empty() {
                number
            } else {
                format!("{number} {unit}")
            }
        }
    }
}

fn recommendation_kind(kind: RecommendationKind) -> &'static str {
    match kind {
        RecommendationKind::Alternative => "alternative",
        RecommendationKind::Component => "component",
        RecommendationKind::Upsell => "upsell",
        RecommendationKind::CrossSell => "cross_sell",
        RecommendationKind::CheaperVariant => "cheaper_variant",
    }
}

fn reason_describe(reason: &RelaxReason) -> String {
    reason.describe()
}
