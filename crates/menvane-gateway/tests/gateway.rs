use anyhow::{Result, bail};
use menvane_gateway::{Gateway, ModelConfig, Prefixes, Priority, Task, Transport};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<(String, Value)>>,
    failures: Mutex<usize>,
    invalid_chat: Mutex<usize>,
}
impl Transport for Fake {
    fn post(&self, _: &ModelConfig, path: &str, body: Value) -> Result<Value> {
        self.calls.lock().unwrap().push((path.into(), body));
        let mut failures = self.failures.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            bail!("endpoint fora");
        }
        match path {
            "embeddings" => Ok(json!({"data":[{"embedding":[0.25, 0.75]}]})),
            "chat/completions" => {
                let mut invalid = self.invalid_chat.lock().unwrap();
                if *invalid > 0 {
                    *invalid -= 1;
                    return Ok(json!({"choices":[{"message":{"content":"not json"}}]}));
                }
                Ok(json!({"choices":[{"message":{"content":"{\"ok\":true}"}}]}))
            }
            _ => bail!("rota inesperada"),
        }
    }
}
fn config() -> ModelConfig {
    ModelConfig {
        base_url: "http://fake".into(),
        model: "fake-model".into(),
        retry_delay_ms: 0,
        ..ModelConfig::default()
    }
}
#[test]
fn prefixes_and_vector_metadata() {
    let fake = Arc::new(Fake::default());
    let gateway = Gateway::with_transport(config(), config(), Prefixes::default(), fake.clone()).unwrap();
    let vector = gateway.embed(Task::SearchResult, "hello", Priority::Pipeline).unwrap();
    assert_eq!(vector.model, "fake-model");
    assert_eq!(vector.dimension, 2);
    assert_eq!(vector.values, vec![0.25, 0.75]);
    assert!(vector.prefix.starts_with("task: "));
    let document = gateway.embed_document("heading", "body", Priority::Pipeline).unwrap();
    assert_eq!(document.prefix, "title: {title} | text: {text}");
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls[0].1["input"], format!("{}hello", Prefixes::default().prefix(Task::SearchResult)));
    assert_eq!(calls.last().unwrap().1["input"], "title: heading | text: body");
    drop(calls);
    gateway.embed_document("  ", "body", Priority::Pipeline).unwrap();
    assert_eq!(fake.calls.lock().unwrap().last().unwrap().1["input"], "title: none | text: body");
}

#[test]
fn reconfigure_applies_to_the_next_request() {
    let fake = Arc::new(Fake::default());
    let gateway = Gateway::with_transport(config(), config(), Prefixes::default(), fake.clone()).unwrap();
    assert_eq!(gateway.embed(Task::SearchResult, "a", Priority::Pipeline).unwrap().model, "fake-model");
    let mut next = config();
    next.model = "other-model".into();
    let prefixes = Prefixes { search_result: "q: ".into(), ..Prefixes::default() };
    gateway.reconfigure(next, config(), prefixes).unwrap();
    let vector = gateway.embed(Task::SearchResult, "a", Priority::Pipeline).unwrap();
    assert_eq!(vector.model, "other-model");
    assert_eq!(vector.prefix, "q: ");
    assert_eq!(fake.calls.lock().unwrap().last().unwrap().1["input"], "q: a");
    let mut invalid = config();
    invalid.concurrency = 0;
    assert!(gateway.reconfigure(invalid, config(), Prefixes::default()).is_err());
    assert_eq!(gateway.embed(Task::SearchResult, "a", Priority::Pipeline).unwrap().model, "other-model");
}

struct EmbeddingLimit {
    inputs: Mutex<Vec<String>>,
    reject_first: Mutex<bool>,
}
impl Transport for EmbeddingLimit {
    fn post(&self, _: &ModelConfig, path: &str, body: Value) -> Result<Value> {
        assert_eq!(path, "embeddings");
        self.inputs.lock().unwrap().push(body["input"].as_str().unwrap().to_string());
        let mut reject = self.reject_first.lock().unwrap();
        if *reject {
            *reject = false;
            bail!("endpoint respondeu HTTP 400: too many tokens");
        }
        Ok(json!({"data":[{"embedding":[1.0, 0.0]}]}))
    }
}

#[test]
fn embedding_inputs_are_capped_and_http_400_retries_once_shorter() {
    let fake = Arc::new(EmbeddingLimit { inputs: Mutex::new(Vec::new()), reject_first: Mutex::new(true) });
    let gateway = Gateway::with_transport(config(), config(), Prefixes::default(), fake.clone()).unwrap();
    gateway.embed(Task::SearchResult, &"a".repeat(10_000), Priority::Pipeline).unwrap();
    let inputs = fake.inputs.lock().unwrap();
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0].chars().count(), 6000);
    assert_eq!(inputs[1].chars().count(), 4000);
    drop(inputs);
    gateway.embed_document("title", &"b".repeat(10_000), Priority::Pipeline).unwrap();
    assert_eq!(fake.inputs.lock().unwrap()[2].chars().count(), 6000);
    *fake.reject_first.lock().unwrap() = true;
    gateway.embed_delivery(Task::SearchResult, &"c".repeat(10_000), std::time::Duration::from_secs(1)).unwrap();
    let inputs = fake.inputs.lock().unwrap();
    assert_eq!(inputs[3].chars().count(), 6000);
    assert_eq!(inputs[4].chars().count(), 4000);
}
#[test]
fn retry_and_structured_chat() {
    #[derive(Debug, Deserialize, PartialEq)]
    struct Reply {
        ok: bool,
    }
    let fake = Arc::new(Fake::default());
    *fake.failures.lock().unwrap() = 1;
    let gateway = Gateway::with_transport(config(), config(), Prefixes::default(), fake.clone()).unwrap();
    assert_eq!(gateway.chat_json::<Reply>("system", "user", Priority::Pipeline).unwrap(), Reply { ok: true });
    assert_eq!(fake.calls.lock().unwrap().len(), 2);
}
#[test]
fn endpoint_failure_is_bounded_and_clear() {
    let fake = Arc::new(Fake::default());
    *fake.failures.lock().unwrap() = 9;
    let gateway = Gateway::with_transport(config(), config(), Prefixes::default(), fake.clone()).unwrap();
    let error = gateway.embed(Task::SearchResult, "x", Priority::Pipeline).unwrap_err().to_string();
    assert!(error.contains("tentativas falharam"));
    assert_eq!(fake.calls.lock().unwrap().len(), config().retries + 1);
}

#[test]
fn invalid_chat_json_is_retried() {
    #[derive(Deserialize)]
    struct Reply {
        ok: bool,
    }
    let fake = Arc::new(Fake::default());
    *fake.invalid_chat.lock().unwrap() = 1;
    let gateway = Gateway::with_transport(config(), config(), Prefixes::default(), fake.clone()).unwrap();
    let reply: Reply = gateway.chat_json("system", "user", Priority::Pipeline).unwrap();
    assert!(reply.ok);
    assert_eq!(fake.calls.lock().unwrap().len(), 2);
}

#[test]
fn extra_chat_body_is_forwarded_without_changing_embeddings() {
    #[derive(Deserialize)]
    struct Reply {
        ok: bool,
    }
    let fake = Arc::new(Fake::default());
    let mut chat = config();
    chat.extra_body.insert("temperature".into(), json!(0.25));
    chat.extra_body.insert("chat_template_kwargs".into(), json!({"enable_thinking": false}));
    let gateway = Gateway::with_transport(config(), chat, Prefixes::default(), fake.clone()).unwrap();
    gateway.embed(Task::SearchResult, "hello", Priority::Pipeline).unwrap();
    let reply: Reply = gateway.chat_json("system", "user", Priority::Pipeline).unwrap();
    assert!(reply.ok);
    let calls = fake.calls.lock().unwrap();
    assert!(calls[0].1.get("temperature").is_none());
    assert_eq!(calls[1].1["temperature"], 0.25);
    assert_eq!(calls[1].1["chat_template_kwargs"]["enable_thinking"], false);
    assert_eq!(calls[1].1["model"], "fake-model");
}

#[test]
fn extra_chat_body_cannot_override_required_fields() {
    for key in ["model", "input", "messages", "response_format"] {
        let mut chat = config();
        chat.extra_body.insert(key.into(), json!(null));
        assert!(Gateway::new(config(), chat, Prefixes::default()).is_err());
    }
}

#[test]
fn extra_embedding_body_is_forwarded_and_cannot_override_required_fields() {
    let fake = Arc::new(Fake::default());
    let mut embeddings = config();
    embeddings.extra_body.insert("truncate".into(), json!(true));
    let gateway = Gateway::with_transport(embeddings, config(), Prefixes::default(), fake.clone()).unwrap();
    gateway.embed(Task::SearchResult, "hello", Priority::Pipeline).unwrap();
    let calls = fake.calls.lock().unwrap();
    assert_eq!(calls[0].1["truncate"], true);
    assert_eq!(calls[0].1["model"], "fake-model");
    drop(calls);
    for key in ["model", "input"] {
        let mut embeddings = config();
        embeddings.extra_body.insert(key.into(), json!(null));
        assert!(Gateway::new(embeddings, config(), Prefixes::default()).is_err(), "{key}");
    }
}

#[test]
fn transport_failures_are_infrastructure_but_invalid_json_is_content() {
    #[derive(Debug, Deserialize)]
    struct Reply {
        #[allow(dead_code)]
        ok: bool,
    }
    let fake = Arc::new(Fake::default());
    *fake.failures.lock().unwrap() = 99;
    let gateway = Gateway::with_transport(config(), config(), Prefixes::default(), fake.clone()).unwrap();
    let error = gateway.chat_json::<Reply>("s", "u", Priority::Pipeline).unwrap_err();
    assert!(menvane_gateway::is_infrastructure(&error), "{error:#}");
    let error = gateway.embed(Task::SearchResult, "x", Priority::Pipeline).unwrap_err();
    assert!(menvane_gateway::is_infrastructure(&error), "{error:#}");

    let fake = Arc::new(Fake::default());
    *fake.invalid_chat.lock().unwrap() = 99;
    let gateway = Gateway::with_transport(config(), config(), Prefixes::default(), fake).unwrap();
    let error = gateway.chat_json::<Reply>("s", "u", Priority::Pipeline).unwrap_err();
    assert!(!menvane_gateway::is_infrastructure(&error), "{error:#}");

    let unconfigured = Gateway::new(ModelConfig::default(), ModelConfig::default(), Prefixes::default()).unwrap();
    assert!(menvane_gateway::is_infrastructure(
        &unconfigured.embed(Task::SearchResult, "x", Priority::Pipeline).unwrap_err()
    ));
}

struct Listing(Value);
impl Transport for Listing {
    fn post(&self, _: &ModelConfig, _: &str, _: Value) -> Result<Value> {
        bail!("inferência não deve ser chamada")
    }
    fn get(&self, _: &ModelConfig, path: &str) -> Result<Value> {
        assert_eq!(path, "models");
        Ok(self.0.clone())
    }
}

#[test]
fn connection_check_uses_model_listing_without_inference() {
    use menvane_gateway::Endpoint;
    let listing = json!({"data":[
        {"id":"fake-model","status":{"value":"unloaded"}},
        {"id":"other","status":{"value":"loaded"}}
    ]});
    let gateway = Gateway::with_transport(config(), config(), Prefixes::default(), Arc::new(Listing(listing))).unwrap();
    let check = gateway.check_connection(Endpoint::Chat);
    assert!(check.reachable);
    assert_eq!(check.model_listed, Some(true));
    assert_eq!(check.model_status.as_deref(), Some("unloaded"));

    let mut missing = config();
    missing.model = "absent".into();
    let gateway = Gateway::with_transport(
        config(),
        missing,
        Prefixes::default(),
        Arc::new(Listing(json!({"data":[{"id":"x"}]}))),
    )
    .unwrap();
    let check = gateway.check_connection(Endpoint::Chat);
    assert!(check.reachable);
    assert_eq!(check.model_listed, Some(false));
    assert_eq!(check.model_status, None);

    let down = Gateway::with_transport(config(), config(), Prefixes::default(), Arc::new(Fake::default())).unwrap();
    let check = down.check_connection(Endpoint::Embeddings);
    assert!(!check.reachable);
    assert!(check.error.is_some());
    let unconfigured = Gateway::new(ModelConfig::default(), ModelConfig::default(), Prefixes::default()).unwrap();
    assert_eq!(unconfigured.check_connection(Endpoint::Chat).error.as_deref(), Some("endpoint não configurado"));
}

#[derive(Debug, Deserialize, PartialEq)]
struct Ok1 {
    ok: bool,
}
fn ok_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["ok"],"properties":{"ok":{"type":"boolean"}}})
}
fn chat_with(format: Option<&str>) -> ModelConfig {
    ModelConfig { response_format: format.map(str::to_owned), ..config() }
}
fn chat_calls(fake: &Fake) -> Vec<Value> {
    fake.calls.lock().unwrap().iter().filter(|(p, _)| p == "chat/completions").map(|(_, b)| b.clone()).collect()
}

#[test]
fn schema_request_carries_strict_json_schema() {
    for format in [None, Some("json_schema")] {
        let fake = Arc::new(Fake::default());
        let gateway = Gateway::with_transport(config(), chat_with(format), Prefixes::default(), fake.clone()).unwrap();
        let reply: Ok1 = gateway.chat_json_schema("s", "u", Priority::Pipeline, "ok_reply", &ok_schema()).unwrap();
        assert!(reply.ok);
        let body = &chat_calls(&fake)[0];
        let rf = &body["response_format"];
        assert_eq!(rf["type"], "json_schema");
        assert_eq!(rf["json_schema"]["name"], "ok_reply");
        assert_eq!(rf["json_schema"]["strict"], true);
        assert_eq!(rf["json_schema"]["schema"]["additionalProperties"], false);
        assert_eq!(rf["json_schema"]["schema"], ok_schema());
    }
}

#[test]
fn json_object_mode_and_plain_chat_json_keep_the_old_body() {
    let fake = Arc::new(Fake::default());
    let gateway =
        Gateway::with_transport(config(), chat_with(Some("json_object")), Prefixes::default(), fake.clone()).unwrap();
    gateway.chat_json_schema::<Ok1>("s", "u", Priority::Pipeline, "ok_reply", &ok_schema()).unwrap();
    assert_eq!(chat_calls(&fake)[0]["response_format"], json!({"type": "json_object"}));

    let fake = Arc::new(Fake::default());
    let gateway = Gateway::with_transport(config(), chat_with(None), Prefixes::default(), fake.clone()).unwrap();
    gateway.chat_json::<Ok1>("s", "u", Priority::Pipeline).unwrap();
    assert_eq!(chat_calls(&fake)[0]["response_format"], json!({"type": "json_object"}));
}

struct Rejecting {
    inner: Fake,
    reject: Mutex<usize>,
    message: String,
}
impl Transport for Rejecting {
    fn post(&self, config: &ModelConfig, path: &str, body: Value) -> Result<Value> {
        if path == "chat/completions" && body["response_format"]["type"] == "json_schema" {
            let mut reject = self.reject.lock().unwrap();
            if *reject > 0 {
                *reject -= 1;
                self.inner.calls.lock().unwrap().push((path.into(), body));
                bail!("{}", self.message);
            }
        }
        self.inner.post(config, path, body)
    }
}

#[test]
fn rejected_schema_falls_back_to_json_object_once_without_spending_attempts() {
    let fake = Arc::new(Rejecting {
        inner: Fake::default(),
        reject: Mutex::new(99),
        message: "endpoint http://fake respondeu HTTP 400: {\"error\":\"response_format json_schema unsupported\"}"
            .into(),
    });
    let mut chat = chat_with(None);
    chat.retries = 0;
    let gateway = Gateway::with_transport(config(), chat, Prefixes::default(), fake.clone()).unwrap();
    assert!(!gateway.json_schema_disabled());
    let reply: Ok1 = gateway.chat_json_schema("s", "u", Priority::Pipeline, "ok_reply", &ok_schema()).unwrap();
    assert!(reply.ok);
    assert!(gateway.json_schema_disabled());
    let calls = chat_calls(&fake.inner);
    assert_eq!(calls.len(), 2, "uma recusa e uma chamada json_object, mesmo com retries=0");
    assert_eq!(calls[0]["response_format"]["type"], "json_schema");
    assert_eq!(calls[1]["response_format"], json!({"type": "json_object"}));
    gateway.chat_json_schema::<Ok1>("s", "u", Priority::Pipeline, "ok_reply", &ok_schema()).unwrap();
    let calls = chat_calls(&fake.inner);
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2]["response_format"], json!({"type": "json_object"}));
}

#[test]
fn unrelated_http_errors_do_not_trigger_the_fallback() {
    for message in ["endpoint respondeu HTTP 500: schema error", "endpoint respondeu HTTP 400: context too long"] {
        let fake = Arc::new(Rejecting { inner: Fake::default(), reject: Mutex::new(99), message: message.into() });
        let mut chat = chat_with(None);
        chat.retries = 1;
        let gateway = Gateway::with_transport(config(), chat, Prefixes::default(), fake.clone()).unwrap();
        let error =
            gateway.chat_json_schema::<Ok1>("s", "u", Priority::Pipeline, "ok_reply", &ok_schema()).unwrap_err();
        assert!(menvane_gateway::is_infrastructure(&error));
        assert!(!gateway.json_schema_disabled());
        assert_eq!(chat_calls(&fake.inner).len(), 2);
    }
}

#[test]
fn response_format_is_validated_and_chat_only() {
    assert!(Gateway::new(config(), chat_with(Some("xml")), Prefixes::default()).is_err());
    assert!(Gateway::new(chat_with(Some("json_schema")), config(), Prefixes::default()).is_err());
    assert!(Gateway::new(config(), chat_with(Some("json_object")), Prefixes::default()).is_ok());
}
