//! EAR Agent backend: RED/GREEN tests.
//!
//! Модуль подключается через `#[path]`, чтобы тесты были самостоятельными до
//! интеграции (`pub mod agent;` в `src/lib.rs`). Сеть в тестах не используется:
//! модель заменяется сценарным `ModelTransport`.

use ear_search::api::SearchEngine;
use ear_search::document::{AttributeValue, Document};

#[path = "../src/agent/mod.rs"]
mod agent;

use agent::{AgentConfig, AgentResult, CurlTransport, ModelReply, ModelTransport, ToolCallable};

fn assert_prose_only(result: &AgentResult) {
    let mut fields: Vec<(&str, &str)> = vec![("answer", &result.answer)];
    for step in &result.steps {
        fields.push(("step", &step.detail));
    }
    if let Some(clarification) = &result.clarification {
        fields.push(("clarification", clarification));
    }
    for (name, text) in fields {
        assert!(!text.contains('{'), "{name} contains JSON brace: {text}");
        assert!(!text.contains('}'), "{name} contains JSON brace: {text}");
        assert!(
            !text.contains("\"tool\":"),
            "{name} contains tool payload: {text}"
        );
        assert!(
            !text.contains("OPENROUTER_API_KEY"),
            "{name} leaked a key name: {text}"
        );
        assert!(
            !text.contains("Bearer"),
            "{name} leaked API details: {text}"
        );
    }
}

fn document(id: u64, title: &str, category: &str, price: f64) -> Document {
    Document {
        id,
        title: title.to_string(),
        sku: format!("SKU-{id}"),
        description: String::new(),
        category: category.to_string(),
        attributes: vec![
            (
                "price".to_string(),
                AttributeValue::Number {
                    value: price,
                    unit: "RUR".to_string(),
                },
            ),
            (
                "vendor".to_string(),
                AttributeValue::Text("Supermicro".to_string()),
            ),
            (
                "product_type".to_string(),
                AttributeValue::Text("Hardware".to_string()),
            ),
            (
                "available".to_string(),
                AttributeValue::Text("true".to_string()),
            ),
        ],
    }
}

/// Реальное демо-подмножество фида Softline, не синтетические товары.
fn demo_documents() -> Vec<Document> {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/demo/catalog-demo.jsonl");
    let content = std::fs::read_to_string(&path).expect("demo catalogue");
    let mut out = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let root = agent::parse_json(line).expect("demo JSONL line");
        let id = root
            .get("id")
            .and_then(agent::Json::number)
            .expect("document id") as u64;
        let title = root
            .get("title")
            .and_then(agent::Json::text)
            .unwrap_or_default();
        let sku = root
            .get("vendor_code")
            .and_then(agent::Json::text)
            .unwrap_or_default();
        let category = root
            .get("category")
            .and_then(agent::Json::text)
            .unwrap_or_default();
        let mut attributes = Vec::new();
        if let Some(entries) = root.get("attributes").and_then(agent::Json::object) {
            for (key, value) in entries {
                let converted = if key == "price" {
                    match value.number() {
                        Some(number) => Some(AttributeValue::Number {
                            value: number,
                            unit: "RUR".to_string(),
                        }),
                        None => value.text().map(AttributeValue::Text),
                    }
                } else {
                    match value {
                        agent::Json::Null | agent::Json::Object(_) => None,
                        _ => value.text().map(AttributeValue::Text),
                    }
                };
                if let Some(converted) = converted {
                    attributes.push((key.clone(), converted));
                }
            }
        }
        if !attributes.iter().any(|(key, _)| key == "price") {
            if let Some(price) = root.get("price") {
                let value = match price.number() {
                    Some(number) => AttributeValue::Number {
                        value: number,
                        unit: "RUR".to_string(),
                    },
                    None => AttributeValue::Text(price.text().unwrap_or_default()),
                };
                attributes.push(("price".to_string(), value));
            }
        }
        out.push(Document {
            id,
            title,
            sku,
            description: String::new(),
            category,
            attributes,
        });
    }
    out
}

struct Fixture {
    dir: std::path::PathBuf,
    engine: SearchEngine,
    by_id: std::collections::HashMap<u64, usize>,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        Self::from_documents(
            tag,
            vec![
                document(1, "Сервер Supermicro SYS-621P-TRT", "Серверы", 250_000.0),
                document(2, "Сервер Dell PowerEdge R650", "Серверы", 180_000.0),
                document(3, "Модуль памяти DDR5 64GB", "Память", 32_000.0),
            ],
        )
    }

    fn from_documents(tag: &str, documents: Vec<Document>) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "ear-agent-{tag}-{}-{}",
            std::process::id(),
            agent::now_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let engine = SearchEngine::open_or_build(&dir.join("index.earidx"), documents)
            .expect("engine builds");
        let by_id = engine
            .documents()
            .iter()
            .enumerate()
            .map(|(index, doc)| (doc.id, index))
            .collect();
        Self { dir, engine, by_id }
    }

    fn runtime<'a>(&'a self) -> agent::AgentRuntime<'a> {
        agent::AgentRuntime::new(&self.engine, &self.by_id, &[])
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct ScriptedTransport {
    replies: Vec<String>,
    calls: std::cell::Cell<usize>,
}

impl ScriptedTransport {
    fn new(replies: Vec<&str>) -> Self {
        Self {
            replies: replies.into_iter().map(str::to_string).collect(),
            calls: std::cell::Cell::new(0),
        }
    }
}

impl ModelTransport for ScriptedTransport {
    fn call(
        &self,
        _messages: &[agent::Message],
        _config: &AgentConfig,
    ) -> Result<ModelReply, String> {
        let index = self.calls.get();
        self.calls.set(index + 1);
        let raw = self.replies.get(index).ok_or("script exhausted")?.clone();
        Ok(ModelReply {
            content: raw,
            prompt_tokens: 40,
            completion_tokens: 20,
            cost_usd: Some(0.00012),
        })
    }
}

struct UnavailableTransport;

impl ModelTransport for UnavailableTransport {
    fn call(
        &self,
        _messages: &[agent::Message],
        _config: &AgentConfig,
    ) -> Result<ModelReply, String> {
        Err("agent_unavailable".to_string())
    }
}

fn json(body: &str) -> String {
    let mut out = String::new();
    agent::push_json_string(&mut out, body);
    out
}

#[test]
fn tool_validation_rejects_invented_ids_and_prices() {
    let fixture = Fixture::new("validate");
    let runtime = fixture.runtime();

    // Реальный инструмент возвращает только документы из каталога.
    let found = runtime
        .call_tool("search_products", "{\"query\":\"сервер\",\"k\":3}")
        .expect("real tool works");
    assert!(
        found.contains("\"doc_id\":1"),
        "tool must return real ids: {found}"
    );
    assert!(!found.contains("999999"), "invented id leaked: {found}");

    // Выдуманный id и выдуманная цена отклоняются на входе и на выходе.
    let invented = runtime.call_tool("get_product", "{\"doc_id\":999999}");
    assert!(
        invented.is_err(),
        "invented id must be rejected: {invented:?}"
    );
    assert!(!runtime.validate_ids(&[999999]));
    assert!(runtime.validate_ids(&[1, 2]));
    assert!(!runtime.validate_price_claim(1, 1.0, "1 RUR"));
    assert!(runtime.validate_price_claim(1, 250_000.0, "250000 RUR"));

    // Модель сослалась на несуществующий товар: он не попадает в products.
    let transport = ScriptedTransport::new(vec![
        r#"{"type":"final","answer":"Вот сервер","doc_ids":[999999,1],"clarification":null}"#,
    ]);
    let result = runtime.run(
        "сервер",
        "s-1",
        &transport,
        &AgentConfig::for_test(5, 20_000),
    );
    assert_eq!(result.products, vec![1]);
    assert!(
        result.clarification.is_some(),
        "invented id must ask for clarification"
    );
    assert!(result.error.is_none());
}

#[test]
fn fallback_works_without_key_and_reports_ordinary_search() {
    let fixture = Fixture::new("fallback");
    let runtime = fixture.runtime();
    let result = runtime.run(
        "сервер",
        "s-2",
        &UnavailableTransport,
        &AgentConfig::for_test(5, 20_000),
    );
    assert_eq!(result.error.as_deref(), Some("agent_unavailable"));
    assert_eq!(result.usage.calls, 0);
    assert!(
        !result.products.is_empty(),
        "fallback still shows real products"
    );
    assert!(result
        .products
        .iter()
        .all(|id| runtime.validate_ids(&[*id])));

    let rendered = result.to_json(|id| {
        fixture.by_id.get(&id)?;
        Some(format!("{{\"doc_id\":{id},\"title\":\"реальный\"}}"))
    });
    assert!(
        rendered.contains("\"error\":\"agent_unavailable\""),
        "{rendered}"
    );
    assert!(rendered.contains("\"products\":[{"), "{rendered}");
    assert!(
        !rendered.contains("OPENROUTER_API_KEY"),
        "key must never leak"
    );

    // Реальный transports не имеет ключа -> недоступен, но не паникует.
    assert_eq!(
        CurlTransport::availability(),
        std::env::var("OPENROUTER_API_KEY")
            .map(|key| !key.trim().is_empty())
            .unwrap_or(false)
    );
    assert_eq!(json("a\"b"), "\"a\\\"b\"");
}

#[test]
fn multi_step_plan_executes_at_least_two_real_tool_calls() {
    let fixture = Fixture::new("multi");
    let runtime = fixture.runtime();
    let transport = ScriptedTransport::new(vec![
        r#"{"type":"tool","tool":"search_products","arguments":{"query":"сервер","k":3}}"#,
        r#"{"type":"tool","tool":"get_product","arguments":{"doc_id":1}}"#,
        r#"{"type":"tool","tool":"compare_products","arguments":{"doc_ids":[1,2]}}"#,
        r#"{"type":"final","answer":"Сравнил два сервера по данным каталога.","doc_ids":[1,2],"clarification":null}"#,
    ]);
    let result = runtime.run(
        "сравни серверы",
        "s-3",
        &transport,
        &AgentConfig::for_test(5, 20_000),
    );

    assert!(
        result.usage.calls >= 2,
        "expected a multi-step plan, got {}",
        result.usage.calls
    );
    assert!(result.steps.len() >= 2, "steps: {:?}", result.steps);
    assert_eq!(result.products, vec![1, 2]);
    assert!(result.clarification.is_none());
    assert!(result.usage.prompt_tokens >= 40 * result.usage.calls as u64);
    assert!(result.usage.cost_usd > 0.0);

    // Каждый шаг описан реальным результатом инструмента, а не выдумкой.
    let detail = result.steps[1].detail.clone();
    assert!(
        detail.contains("Supermicro"),
        "real attributes missing: {detail}"
    );
    assert!(detail.contains("250 000"), "real price missing: {detail}");
}

#[test]
fn invented_price_in_model_answer_is_replaced_by_verified_data() {
    let fixture = Fixture::new("price");
    let runtime = fixture.runtime();
    let transport = ScriptedTransport::new(vec![
        r#"{"type":"tool","tool":"search_products","arguments":{"query":"сервер","k":2}}"#,
        r#"{"type":"final","answer":"Сервер стоит 999000 RUR","doc_ids":[1],"clarification":null}"#,
    ]);
    let result = runtime.run(
        "сервер",
        "s-price",
        &transport,
        &AgentConfig::for_test(5, 20_000),
    );
    assert!(
        !result.answer.contains("999000"),
        "invented price leaked: {}",
        result.answer
    );
    assert!(
        result.answer.contains("250000"),
        "real price missing: {}",
        result.answer
    );
    assert!(
        result.clarification.is_some(),
        "price mismatch must ask for clarification"
    );
    assert_eq!(result.products, vec![1]);
}

#[test]
fn insufficient_information_produces_concrete_clarification() {
    let fixture = Fixture::new("clarify");
    let runtime = fixture.runtime();
    let transport = ScriptedTransport::new(vec![
        r#"{"type":"final","answer":"","doc_ids":[],"clarification":"Сколько пользователей 1C и какой бюджет?"}"#,
    ]);
    let result = runtime.run("1с", "s-4", &transport, &AgentConfig::for_test(5, 20_000));
    assert!(result.products.is_empty());
    assert_eq!(
        result.clarification.as_deref(),
        Some("Сколько пользователей 1C и какой бюджет?")
    );
}

#[test]
fn all_seven_tools_are_callable_and_grounded() {
    let fixture = Fixture::new("tools");
    let runtime = fixture.runtime();
    let calls = [
        ("search_products", "{\"query\":\"сервер\",\"k\":2}"),
        ("get_product", "{\"doc_id\":1}"),
        ("compare_products", "{\"doc_ids\":[1,2]}"),
        ("find_alternatives", "{\"query\":\"сервер\"}"),
        ("get_recommendations", "{\"doc_id\":1}"),
        (
            "validate_constraints",
            "{\"query\":\"сервер до 300000\",\"doc_id\":1}",
        ),
        ("calculate_total", "{\"doc_ids\":[1,2],\"quantity\":2}"),
    ];
    let mut callable = ToolCallable::default();
    for (tool, args) in calls {
        let detail = runtime
            .call_tool(tool, args)
            .unwrap_or_else(|error| panic!("{tool}: {error}"));
        assert!(!detail.is_empty(), "{tool} returned nothing");
        assert!(!detail.contains("999999"), "{tool} invented an id");
        callable.calls += 1;
    }
    assert_eq!(callable.calls, 7);

    let total = runtime
        .call_tool("calculate_total", "{\"doc_ids\":[1,2],\"quantity\":2}")
        .unwrap();
    assert!(total.contains("860000"), "2*(250000+180000): {total}");
    let missing = runtime
        .call_tool("calculate_total", "{\"doc_ids\":[999999],\"quantity\":2}")
        .unwrap();
    assert!(
        missing.contains("\"priced\":0") || missing.contains("\"total\":0"),
        "{missing}"
    );
}

#[test]
fn million_word_in_original_query_is_a_budget_constraint() {
    let fixture = Fixture::from_documents("million", demo_documents());
    let runtime = fixture.runtime();
    let check = runtime
        .call_tool(
            "validate_constraints",
            "{\"query\":\"Подбери сервер для 1С на 100 сотрудников до миллиона\",\"doc_id\":467607}",
        )
        .expect("constraint check");
    assert!(
        check.contains("price_exceeded"),
        "до миллиона must bound the price: {check}"
    );
}

#[test]
fn budget_is_enforced_when_model_never_returns_a_final_answer() {
    let fixture = Fixture::from_documents("budget-fallback", demo_documents());
    let runtime = fixture.runtime();
    // Модель исчерпала лимит вызовов: ответ собирается из шагов, но гейт
    // бюджета должен работать и в этом пути (как в живой проверке владельца).
    let transport = ScriptedTransport::new(vec![
        r#"{"type":"tool","tool":"search_products","arguments":{"query":"сервер","k":5}}"#,
        r#"{"type":"tool","tool":"get_product","arguments":{"doc_id":467607}}"#,
    ]);
    let result = runtime.run(
        "Подбери сервер для 1С на 100 сотрудников до миллиона",
        "s-fallback",
        &transport,
        &AgentConfig::for_test(5, 20_000),
    );
    assert!(
        !result.products.contains(&467607),
        "over-budget doc leaked via fallback: {:?}",
        result.products
    );
    assert!(!result.answer.contains("467607"), "{}", result.answer);
    assert!(!result.answer.contains("1143183"), "{}", result.answer);
    for id in &result.products {
        let document = runtime.document(*id).expect("real document");
        let price = document
            .attributes
            .iter()
            .find(|(key, _)| key == "price")
            .and_then(|(_, value)| match value {
                AttributeValue::Number { value, .. } => Some(*value),
                AttributeValue::Text(text) => text.parse().ok(),
            })
            .expect("real price");
        assert!(price <= 1_000_000.0, "doc {id} costs {price} over budget");
    }
}

#[test]
fn final_revalidation_drops_over_budget_doc_and_rewrites_answer() {
    let documents = demo_documents();
    assert!(
        documents.iter().any(|doc| doc.id == 467607),
        "real demo document 467607 must be present"
    );
    let fixture = Fixture::from_documents("budget", documents);
    let runtime = fixture.runtime();
    let query = "сервер до 1000000";

    let check = runtime
        .call_tool(
            "validate_constraints",
            "{\"query\":\"сервер до 1000000\",\"doc_id\":467607}",
        )
        .expect("constraint check");
    assert!(
        check.contains("price_exceeded"),
        "over-budget document must be detected: {check}"
    );

    // Модель видела цену 1143183 в результате инструмента, но предлагает её
    // как подходящую. Финальный гейт обязан отклонить и id, и цену.
    let transport = ScriptedTransport::new(vec![
        r#"{"type":"tool","tool":"validate_constraints","arguments":{"query":"сервер до 1000000","doc_id":467607}}"#,
        r#"{"type":"final","answer":"Сервер 467607 за 1143183 RUB проверено в каталоге и подходит","doc_ids":[467607],"clarification":null}"#,
    ]);
    let result = runtime.run(
        query,
        "s-budget",
        &transport,
        &AgentConfig::for_test(5, 20_000),
    );

    assert!(
        result.products.is_empty(),
        "over-budget doc leaked into products: {:?}",
        result.products
    );
    assert!(
        !result.answer.contains("467607"),
        "over-budget id leaked into answer: {}",
        result.answer
    );
    assert!(
        !result.answer.contains("1143183"),
        "over-budget price leaked into answer: {}",
        result.answer
    );
    assert!(
        result.answer.contains("не удовлетворяет"),
        "honest explanation missing: {}",
        result.answer
    );
    assert!(result.clarification.is_some(), "must ask to clarify budget");

    // Альтернативы — отдельный канал: там причины превышения бюджета допустимы,
    // но все id должны быть реальными.
    assert!(
        result.alternatives.iter().any(|alternative| {
            alternative.doc_id == 467607
                && alternative.reasons.iter().any(|reason| {
                    reason.contains("price_exceeded")
                        || reason.to_lowercase().contains("over budget")
                })
        }),
        "over-budget reason must be shown in the separated alternatives channel: {:?}",
        result.alternatives
    );
    for alternative in &result.alternatives {
        assert!(runtime.validate_ids(&[alternative.doc_id]));
        assert!(!alternative.reasons.is_empty());
    }

    let rendered = result.to_json(|id| {
        let index = fixture.by_id.get(&id)?;
        Some(format!("{{\"doc_id\":{id},\"index\":{index}}}"))
    });
    let products_part = rendered
        .split("\"products\":[")
        .nth(1)
        .expect("products field")
        .split("],\"alternatives\"")
        .next()
        .expect("alternatives field");
    assert!(
        !products_part.contains("467607"),
        "rendered products contain the violating id: {products_part}"
    );
    assert_prose_only(&result);
}

#[test]
fn prose_fields_never_contain_raw_json_or_api_details() {
    let fixture = Fixture::new("prose");
    let runtime = fixture.runtime();
    let transport = ScriptedTransport::new(vec![
        r#"{"type":"tool","tool":"search_products","arguments":{"query":"сервер","k":2}}"#,
        r#"{"type":"final","answer":"Вот {\"tool\":\"search_products\",\"items\":[{\"doc_id\":1}]} и OpenAI ключ OPENROUTER_API_KEY \u0073ecret","doc_ids":[1],"clarification":"{\"tool\":\"get_product\"} уточните модель?"}"#,
    ]);
    let result = runtime.run(
        "сервер",
        "s-prose",
        &transport,
        &AgentConfig::for_test(5, 20_000),
    );

    assert_prose_only(&result);
    assert!(
        !result.answer.contains("tool"),
        "payload leaked: {}",
        result.answer
    );
    assert!(result.clarification.is_some());
    let clarification = result.clarification.as_deref().unwrap();
    assert!(clarification.contains("уточните модель"), "{clarification}");

    // Шаг — короткая русская фраза о реальном результате, а не JSON.
    assert_eq!(result.steps.len(), 1);
    assert!(
        result.steps[0].detail.starts_with("Найдено"),
        "{}",
        result.steps[0].detail
    );
    assert!(
        result.steps[0].detail.contains("Supermicro"),
        "{}",
        result.steps[0].detail
    );
    assert_eq!(result.products, vec![1]);
}
