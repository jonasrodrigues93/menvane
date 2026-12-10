use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

pub mod schema;

/// Valores aceitos em `chat.response_format`.
pub const RESPONSE_FORMAT_SCHEMA: &str = "json_schema";
pub const RESPONSE_FORMAT_OBJECT: &str = "json_object";
const MAX_EMBEDDING_CHARS: usize = 6000;

fn cap_embedding(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn embedding_body(config: &ModelConfig, input: &str) -> Value {
    let mut body = json!({"model": config.model, "input": input});
    body.as_object_mut().expect("corpo de embedding é objeto").extend(config.extra_body.clone());
    body
}

fn embedding_rejected_length(error: &anyhow::Error) -> bool {
    format!("{error:#}").to_ascii_lowercase().contains("http 400")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub timeout_ms: u64,
    pub concurrency: usize,
    pub retries: usize,
    pub retry_delay_ms: u64,
    /// Extra top-level fields merged into every request body of this endpoint.
    pub extra_body: serde_json::Map<String, Value>,
    /// Request paths that replace the OpenAI-compatible defaults, by operation (`embeddings` or `chat`, and
    /// `models`). A path starting with `/` is appended to `base_url`; an `http(s)://` URL is used as is; `{model}`
    /// is replaced by the model. An empty `models` path turns the connection check off.
    pub paths: BTreeMap<String, String>,
    /// Extra HTTP headers sent with every request. `{api_key}` in a value is replaced by the key; then, as when
    /// `Authorization` is set here, the default `Authorization: Bearer` header is not sent.
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
}
impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            timeout_ms: 30_000,
            concurrency: 2,
            retries: 2,
            retry_delay_ms: 500,
            extra_body: serde_json::Map::new(),
            paths: BTreeMap::new(),
            headers: BTreeMap::new(),
            response_format: None,
        }
    }
}

impl ModelConfig {
    pub fn validate(&self, name: &str) -> Result<()> {
        for key in self.extra_body.keys() {
            if matches!(key.as_str(), "model" | "input" | "messages" | "response_format") {
                bail!("{name}: extra_body não pode sobrescrever {key}");
            }
        }
        if let Some(format) = &self.response_format {
            if name != "chat" {
                bail!("{name}: response_format só existe para o chat");
            }
            if format != RESPONSE_FORMAT_SCHEMA && format != RESPONSE_FORMAT_OBJECT {
                bail!("{name}.response_format deve ser \"{RESPONSE_FORMAT_SCHEMA}\" ou \"{RESPONSE_FORMAT_OBJECT}\"");
            }
        }
        if self.base_url.is_empty() != self.model.is_empty() {
            bail!("{name}: base_url e model devem ser definidos juntos");
        }
        if !self.base_url.is_empty() && !(self.base_url.starts_with("http://") || self.base_url.starts_with("https://"))
        {
            bail!("{name}: base_url deve usar http ou https");
        }
        if !self.base_url.is_empty() && (self.timeout_ms == 0 || self.concurrency == 0) {
            bail!("{name}: timeout_ms e concurrency devem ser maiores que zero");
        }
        let own = if name == "chat" { "chat" } else { "embeddings" };
        for (operation, path) in &self.paths {
            if operation != own && operation != "models" {
                bail!("{name}.paths: operação desconhecida {operation:?} (use {own} ou models)");
            }
            if path.is_empty() {
                if operation == own {
                    bail!("{name}.paths.{own} não pode ficar vazio");
                }
                continue;
            }
            if !(path.starts_with('/') || path.starts_with("http://") || path.starts_with("https://")) {
                bail!("{name}.paths.{operation} deve começar com / ou com http:// ou https://");
            }
            if path.chars().any(char::is_whitespace) {
                bail!("{name}.paths.{operation} não pode conter espaços");
            }
        }
        for (header, value) in &self.headers {
            let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
            if header.is_empty() || !header.bytes().all(token) {
                bail!("{name}.headers: nome de header inválido {header:?}");
            }
            if value.contains(['\r', '\n']) {
                bail!("{name}.headers.{header} não pode conter quebras de linha");
            }
        }
        Ok(())
    }

    /// URL of a transport path (`embeddings`, `chat/completions` or `models`), or `None` when `paths` turns it
    /// off.
    pub fn url(&self, path: &str) -> Option<String> {
        let base = self.base_url.trim_end_matches('/');
        let operation = if path == "chat/completions" { "chat" } else { path };
        match self.paths.get(operation) {
            None => Some(format!("{base}/v1/{path}")),
            Some(custom) if custom.is_empty() => None,
            Some(custom) => {
                let custom = custom.replace("{model}", &self.model);
                Some(if custom.starts_with('/') { format!("{base}{custom}") } else { custom })
            }
        }
    }

    /// Headers sent with every request: `headers`, plus `Authorization: Bearer` when a key is set and no header
    /// takes it.
    pub fn request_headers(&self) -> Vec<(String, String)> {
        let custom_auth = self
            .headers
            .iter()
            .any(|(name, value)| value.contains("{api_key}") || name.eq_ignore_ascii_case("authorization"));
        let mut out: Vec<(String, String)> = self
            .headers
            .iter()
            .map(|(name, value)| (name.clone(), value.replace("{api_key}", &self.api_key)))
            .collect();
        if !custom_auth && !self.api_key.is_empty() {
            out.push(("Authorization".into(), format!("Bearer {}", self.api_key)));
        }
        out
    }
}

fn with_headers<B>(mut request: ureq::RequestBuilder<B>, config: &ModelConfig) -> ureq::RequestBuilder<B> {
    for (name, value) in config.request_headers() {
        request = request.header(name, value);
    }
    request
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Prefixes {
    pub search_result: String,
    pub document: String,
}

impl Default for Prefixes {
    fn default() -> Self {
        Self { search_result: "task: search result | query: ".into(), document: "title: {title} | text: {text}".into() }
    }
}

impl Prefixes {
    pub fn validate(&self) -> Result<()> {
        if !self.document.contains("{title}") || !self.document.contains("{text}") {
            bail!("embeddings.prefixes.document precisa conter {{title}} e {{text}}");
        }
        for (name, value) in [("search_result", &self.search_result)] {
            if value.is_empty() {
                bail!("embeddings.prefixes.{name} vazio");
            }
        }
        Ok(())
    }
    pub fn prefix(&self, task: Task) -> &str {
        match task {
            Task::SearchResult => &self.search_result,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Task {
    SearchResult,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Delivery,
    Pipeline,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Vector {
    pub values: Vec<f32>,
    pub model: String,
    pub prefix: String,
    pub dimension: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatOutcome {
    pub content: String,
    pub finish_reason: String,
    pub queue_wait_ms: u64,
    pub wall_ms: u64,
    pub attempts: u32,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub prompt_n: Option<u64>,
    pub prompt_ms: Option<f64>,
    pub prompt_per_second: Option<f64>,
    pub predicted_n: Option<u64>,
    pub predicted_ms: Option<f64>,
    pub predicted_per_second: Option<f64>,
    pub reasoning_chars: Option<usize>,
    pub input_chars: usize,
    /// The provider's raw `usage` object (cached tokens, cost, ...), when present.
    #[serde(default)]
    pub usage: Option<Value>,
}

pub trait Transport: Send + Sync {
    fn post(&self, config: &ModelConfig, path: &str, body: Value) -> Result<Value>;
    fn get(&self, _config: &ModelConfig, path: &str) -> Result<Value> {
        bail!("{path}: transporte sem suporte a consultas GET")
    }
}

#[derive(Debug)]
pub struct Infrastructure;
impl std::fmt::Display for Infrastructure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("falha de infraestrutura")
    }
}
pub fn is_infrastructure(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Infrastructure>().is_some()
}

/// Identifies the failed endpoint attached to an infrastructure error.
#[derive(Debug)]
pub struct FailedEndpoint(pub Endpoint);
impl std::fmt::Display for FailedEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "endpoint {:?}", self.0)
    }
}
/// Marks an exhausted wait for a local queue slot; contention is not the turn's fault.
#[derive(Debug)]
pub struct QueueTimeout;
impl std::fmt::Display for QueueTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("fila local saturada")
    }
}
pub fn failed_endpoint(error: &anyhow::Error) -> Option<Endpoint> {
    error.downcast_ref::<FailedEndpoint>().map(|marker| marker.0)
}
pub fn is_queue_timeout(error: &anyhow::Error) -> bool {
    error.downcast_ref::<QueueTimeout>().is_some()
}

pub struct HttpTransport;
impl Transport for HttpTransport {
    fn get(&self, config: &ModelConfig, path: &str) -> Result<Value> {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_millis(config.timeout_ms)))
            .build()
            .new_agent();
        let url = config.url(path).ok_or_else(|| anyhow!("{path}: desativado em paths"))?;
        let request = with_headers(agent.get(&url), config);
        let mut response =
            request.call().with_context(|| format!("endpoint {url} indisponível ou recusou a consulta"))?;
        response.body_mut().read_json().with_context(|| format!("JSON inválido de {url}"))
    }
    fn post(&self, config: &ModelConfig, path: &str, body: Value) -> Result<Value> {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_millis(config.timeout_ms)))
            .build()
            .new_agent();
        let url = config.url(path).ok_or_else(|| anyhow!("{path}: desativado em paths"))?;
        let request = with_headers(agent.post(&url), config);
        let mut response =
            request.send_json(body).with_context(|| format!("endpoint {url} indisponível ou recusou a chamada"))?;
        let status = response.status();
        if !status.is_success() {
            let detail = response.body_mut().read_to_string().unwrap_or_default();
            let detail: String = detail.chars().take(2000).collect();
            bail!("endpoint {url} respondeu HTTP {}: {detail}", status.as_u16());
        }
        response.body_mut().read_json().with_context(|| format!("JSON inválido de {url}"))
    }
}

#[derive(Default)]
struct QueueState {
    active: usize,
    waiting_delivery: usize,
}
struct Queue {
    state: Mutex<QueueState>,
    ready: Condvar,
    limit: AtomicUsize,
}
struct Permit<'a>(&'a Queue);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.active -= 1;
        self.0.ready.notify_all();
    }
}
impl Queue {
    fn acquire(&self, priority: Priority, timeout: Duration) -> Result<Permit<'_>> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap();
        if priority == Priority::Delivery {
            state.waiting_delivery += 1;
        }
        loop {
            if state.active < self.limit.load(Ordering::Relaxed)
                && (priority == Priority::Delivery || state.waiting_delivery == 0)
            {
                if priority == Priority::Delivery {
                    state.waiting_delivery -= 1;
                }
                state.active += 1;
                return Ok(Permit(self));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                if priority == Priority::Delivery {
                    state.waiting_delivery -= 1;
                    self.ready.notify_all();
                }
                return Err(anyhow!("tempo esgotado aguardando vaga no gateway")
                    .context(QueueTimeout)
                    .context(Infrastructure));
            }
            let (next, _) = self.ready.wait_timeout(state, remaining).unwrap();
            state = next;
        }
    }
}

/// Endpoint configuration; replaced as a whole by `Gateway::reconfigure`.
struct Settings {
    embeddings: ModelConfig,
    chat: ModelConfig,
    prefixes: Prefixes,
}

pub struct Gateway {
    settings: RwLock<Arc<Settings>>,
    transport: Arc<dyn Transport>,
    embedding_queue: Queue,
    chat_queue: Queue,
    schema_unsupported: AtomicBool,
}

fn is_response_format_rejection(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}").to_lowercase();
    (text.contains("http 400") || text.contains("http 422"))
        && ["response_format", "schema", "grammar", "gramática"].iter().any(|word| text.contains(word))
}

impl Gateway {
    pub fn new(embeddings: ModelConfig, chat: ModelConfig, prefixes: Prefixes) -> Result<Self> {
        Self::with_transport(embeddings, chat, prefixes, Arc::new(HttpTransport))
    }
    pub fn with_transport(
        embeddings: ModelConfig,
        chat: ModelConfig,
        prefixes: Prefixes,
        transport: Arc<dyn Transport>,
    ) -> Result<Self> {
        embeddings.validate("embeddings")?;
        chat.validate("chat")?;
        prefixes.validate()?;
        Ok(Self {
            embedding_queue: Queue {
                state: Mutex::new(QueueState::default()),
                ready: Condvar::new(),
                limit: AtomicUsize::new(embeddings.concurrency),
            },
            chat_queue: Queue {
                state: Mutex::new(QueueState::default()),
                ready: Condvar::new(),
                limit: AtomicUsize::new(chat.concurrency),
            },
            settings: RwLock::new(Arc::new(Settings { embeddings, chat, prefixes })),
            transport,
            schema_unsupported: AtomicBool::new(false),
        })
    }

    fn settings(&self) -> Arc<Settings> {
        self.settings.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Switches endpoints, concurrency limits and prefixes at runtime. Requests already in flight finish with the
    /// configuration they started with; the next request sees the new one.
    pub fn reconfigure(&self, embeddings: ModelConfig, chat: ModelConfig, prefixes: Prefixes) -> Result<()> {
        embeddings.validate("embeddings")?;
        chat.validate("chat")?;
        prefixes.validate()?;
        let current = self.settings();
        if current.chat.base_url != chat.base_url
            || current.chat.paths != chat.paths
            || current.chat.model != chat.model
            || current.chat.response_format != chat.response_format
        {
            self.schema_unsupported.store(false, Ordering::Relaxed);
        }
        self.embedding_queue.limit.store(embeddings.concurrency, Ordering::Relaxed);
        self.chat_queue.limit.store(chat.concurrency, Ordering::Relaxed);
        *self.settings.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(Settings { embeddings, chat, prefixes });
        self.embedding_queue.ready.notify_all();
        self.chat_queue.ready.notify_all();
        Ok(())
    }
    fn call(&self, config: &ModelConfig, queue: &Queue, priority: Priority, path: &str, body: Value) -> Result<Value> {
        if config.base_url.is_empty() {
            return Err(anyhow!("{path}: endpoint não configurado")
                .context(Infrastructure)
                .context(FailedEndpoint(Endpoint::Embeddings)));
        }
        let _permit = queue.acquire(priority, Duration::from_millis(config.timeout_ms))?;
        let mut last = None;
        for attempt in 0..=config.retries {
            match self.transport.post(config, path, body.clone()) {
                Ok(value) => return Ok(value),
                Err(error) => {
                    let length_error = path == "embeddings" && embedding_rejected_length(&error);
                    last = Some(error);
                    if length_error {
                        break;
                    }
                }
            }
            if attempt < config.retries {
                std::thread::sleep(Duration::from_millis(config.retry_delay_ms));
            }
        }
        Err(last
            .unwrap_or_else(|| anyhow!("falha desconhecida"))
            .context(Infrastructure)
            .context(FailedEndpoint(Endpoint::Embeddings)))
        .with_context(|| format!("{path}: {} tentativas falharam", config.retries + 1))
    }
    pub fn prefix(&self, task: Task) -> String {
        self.settings().prefixes.prefix(task).to_owned()
    }
    pub fn embed(&self, task: Task, text: &str, priority: Priority) -> Result<Vector> {
        let prefix = self.prefix(task);
        self.embed_text(format!("{prefix}{text}"), prefix, priority)
    }
    pub fn embed_delivery(&self, task: Task, text: &str, timeout: Duration) -> Result<Vector> {
        let prefix = self.prefix(task);
        let input = cap_embedding(&format!("{prefix}{text}"), MAX_EMBEDDING_CHARS);
        let started = Instant::now();
        let _permit = self.embedding_queue.acquire(Priority::Delivery, timeout)?;
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            bail!("entrega: timeout do embedding");
        }
        let mut config = self.settings().embeddings.clone();
        config.timeout_ms = remaining.as_millis().max(1) as u64;
        let value = match self.transport.post(&config, "embeddings", embedding_body(&config, &input)) {
            Ok(value) => value,
            Err(error) if embedding_rejected_length(&error) => {
                let shorter = cap_embedding(&input, input.chars().count() * 2 / 3);
                self.transport.post(&config, "embeddings", embedding_body(&config, &shorter))?
            }
            Err(error) => return Err(error),
        };
        let values: Vec<f32> = decode(&value, "/data/0/embedding", "vetor")?;
        if values.is_empty() || values.iter().any(|v| !v.is_finite()) {
            bail!("embeddings: vetor vazio ou não finito");
        }
        Ok(Vector { dimension: values.len(), values, model: config.model, prefix })
    }
    /// Embeds `text` as a document; a blank `title` becomes `none`, as EmbeddingGemma expects.
    pub fn embed_document(&self, title: &str, text: &str, priority: Priority) -> Result<Vector> {
        let template = self.settings().prefixes.document.clone();
        let title = if title.trim().is_empty() { "none" } else { title.trim() };
        let input = template.replace("{title}", title).replace("{text}", text);
        self.embed_text(input, template, priority)
    }
    fn embed_text(&self, input: String, prefix: String, priority: Priority) -> Result<Vector> {
        let input = cap_embedding(&input, MAX_EMBEDDING_CHARS);
        let settings = self.settings();
        let value = match self.call(
            &settings.embeddings,
            &self.embedding_queue,
            priority,
            "embeddings",
            embedding_body(&settings.embeddings, &input),
        ) {
            Ok(value) => value,
            Err(error) if embedding_rejected_length(&error) => {
                let shorter = cap_embedding(&input, input.chars().count() * 2 / 3);
                self.call(
                    &settings.embeddings,
                    &self.embedding_queue,
                    priority,
                    "embeddings",
                    embedding_body(&settings.embeddings, &shorter),
                )?
            }
            Err(error) => return Err(error),
        };
        let values: Vec<f32> = decode(&value, "/data/0/embedding", "vetor")?;
        if values.is_empty() || values.iter().any(|v| !v.is_finite()) {
            bail!("embeddings: vetor vazio ou não finito");
        }
        Ok(Vector { dimension: values.len(), values, model: settings.embeddings.model.clone(), prefix })
    }
    pub fn chat_text(&self, system: &str, user: &str, priority: Priority) -> Result<ChatOutcome> {
        self.chat_text_with_defaults(system, user, priority, &serde_json::Map::new())
    }
    /// Like `chat_text`, with request fields that apply only when `chat.extra_body` does not set them.
    pub fn chat_text_with_defaults(
        &self,
        system: &str,
        user: &str,
        priority: Priority,
        defaults: &serde_json::Map<String, Value>,
    ) -> Result<ChatOutcome> {
        let settings = self.settings();
        let chat = &settings.chat;
        if chat.base_url.is_empty() {
            return Err(anyhow!("chat: endpoint não configurado")
                .context(Infrastructure)
                .context(FailedEndpoint(Endpoint::Chat)));
        }
        let queue_start = Instant::now();
        let _permit = self.chat_queue.acquire(priority, Duration::from_millis(chat.timeout_ms))?;
        let queue_wait_ms = queue_start.elapsed().as_millis() as u64;
        let input_chars = system.chars().count() + user.chars().count();
        let mut body = json!({
            "model": chat.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user}
            ]
        });
        let fields = body.as_object_mut().expect("corpo de chat é objeto");
        fields.extend(defaults.clone());
        fields.extend(chat.extra_body.clone());
        let mut last = None;
        let mut attempt = 0;
        while attempt <= chat.retries {
            let call_start = Instant::now();
            match self.transport.post(chat, "chat/completions", body.clone()) {
                Err(error) => {
                    last = Some(error.context(Infrastructure).context(FailedEndpoint(Endpoint::Chat)));
                }
                Ok(value) => {
                    let wall_ms = call_start.elapsed().as_millis() as u64;
                    let content_result = decode::<String>(&value, "/choices/0/message/content", "conteúdo do chat");
                    let finish =
                        value.pointer("/choices/0/finish_reason").and_then(Value::as_str).unwrap_or("").to_string();
                    match content_result {
                        Ok(content) => {
                            if finish == "length" {
                                last = Some(anyhow!("chat: resposta truncada (finish_reason=length)"));
                            } else {
                                return Ok(extract_chat_outcome(
                                    &value,
                                    content,
                                    finish,
                                    queue_wait_ms,
                                    wall_ms,
                                    (attempt + 1) as u32,
                                    input_chars,
                                ));
                            }
                        }
                        Err(error) => last = Some(error),
                    }
                }
            }
            if attempt < chat.retries {
                std::thread::sleep(Duration::from_millis(chat.retry_delay_ms));
            }
            attempt += 1;
        }
        Err(last.unwrap_or_else(|| anyhow!("falha desconhecida"))).context("chat: tentativas esgotadas")
    }
    pub fn chat_json<T: DeserializeOwned>(&self, system: &str, user: &str, priority: Priority) -> Result<T> {
        self.chat_json_with_outcome(system, user, priority).map(|(v, _)| v)
    }
    pub fn chat_json_with_outcome<T: DeserializeOwned>(
        &self,
        system: &str,
        user: &str,
        priority: Priority,
    ) -> Result<(T, ChatOutcome)> {
        self.chat_structured_with_outcome(system, user, priority, None)
    }
    pub fn chat_json_schema<T: DeserializeOwned>(
        &self,
        system: &str,
        user: &str,
        priority: Priority,
        schema_name: &str,
        schema: &Value,
    ) -> Result<T> {
        self.chat_json_schema_with_outcome(system, user, priority, schema_name, schema).map(|(v, _)| v)
    }
    pub fn chat_json_schema_with_outcome<T: DeserializeOwned>(
        &self,
        system: &str,
        user: &str,
        priority: Priority,
        schema_name: &str,
        schema: &Value,
    ) -> Result<(T, ChatOutcome)> {
        self.chat_structured_with_outcome(system, user, priority, Some((schema_name, schema)))
    }
    pub fn json_schema_disabled(&self) -> bool {
        self.schema_unsupported.load(Ordering::Relaxed)
    }
    fn chat_body(&self, chat: &ModelConfig, system: &str, user: &str, schema: Option<(&str, &Value)>) -> Value {
        let use_schema = chat.response_format.as_deref().unwrap_or(RESPONSE_FORMAT_SCHEMA) == RESPONSE_FORMAT_SCHEMA
            && !self.schema_unsupported.load(Ordering::Relaxed);
        let response_format = match schema {
            Some((name, schema)) if use_schema => {
                json!({"type":"json_schema","json_schema":{"name":name,"strict":true,"schema":schema}})
            }
            _ => json!({"type":"json_object"}),
        };
        let mut body = json!({"model": chat.model, "messages": [{"role":"system","content":system},{"role":"user","content":user}], "response_format": response_format});
        body.as_object_mut().expect("corpo de chat é objeto").extend(chat.extra_body.clone());
        body
    }
    fn chat_structured_with_outcome<T: DeserializeOwned>(
        &self,
        system: &str,
        user: &str,
        priority: Priority,
        schema: Option<(&str, &Value)>,
    ) -> Result<(T, ChatOutcome)> {
        let settings = self.settings();
        let chat = &settings.chat;
        if chat.base_url.is_empty() {
            return Err(anyhow!("chat: endpoint não configurado")
                .context(Infrastructure)
                .context(FailedEndpoint(Endpoint::Chat)));
        }
        let queue_start = Instant::now();
        let _permit = self.chat_queue.acquire(priority, Duration::from_millis(chat.timeout_ms))?;
        let queue_wait_ms = queue_start.elapsed().as_millis() as u64;
        let input_chars = system.chars().count() + user.chars().count();
        let mut last = None;
        let mut attempt = 0;
        while attempt <= chat.retries {
            let body = self.chat_body(chat, system, user, schema);
            let sent_schema = body.pointer("/response_format/type").and_then(Value::as_str) == Some("json_schema");
            let call_start = Instant::now();
            let result = match self.transport.post(chat, "chat/completions", body) {
                Err(error) => {
                    if sent_schema && is_response_format_rejection(&error) {
                        if !self.schema_unsupported.swap(true, Ordering::Relaxed) {
                            eprintln!(
                                "menvane: o servidor de chat recusou response_format=json_schema ({error:#}); usando json_object até reiniciar"
                            );
                        }
                        continue;
                    }
                    Err(error.context(Infrastructure).context(FailedEndpoint(Endpoint::Chat)))
                }
                Ok(value) => {
                    let wall_ms = call_start.elapsed().as_millis() as u64;
                    let finish =
                        value.pointer("/choices/0/finish_reason").and_then(Value::as_str).unwrap_or("").to_string();
                    if finish == "length" {
                        Err(anyhow!("chat: resposta truncada (finish_reason=length)"))
                    } else {
                        decode::<String>(&value, "/choices/0/message/content", "conteúdo do chat").and_then(|content| {
                            serde_json::from_str::<T>(&content).context("chat: resposta estruturada inválida").map(
                                |parsed| {
                                    let outcome = extract_chat_outcome(
                                        &value,
                                        content,
                                        finish,
                                        queue_wait_ms,
                                        wall_ms,
                                        (attempt + 1) as u32,
                                        input_chars,
                                    );
                                    (parsed, outcome)
                                },
                            )
                        })
                    }
                }
            };
            match result {
                Ok(value) => return Ok(value),
                Err(error) => last = Some(error),
            }
            if attempt < chat.retries {
                std::thread::sleep(Duration::from_millis(chat.retry_delay_ms));
            }
            attempt += 1;
        }
        Err(last.unwrap_or_else(|| anyhow!("falha desconhecida"))).context("chat: tentativas esgotadas")
    }
    pub fn check_connection(&self, endpoint: Endpoint) -> ConnectionCheck {
        let settings = self.settings();
        let config = match endpoint {
            Endpoint::Embeddings => &settings.embeddings,
            Endpoint::Chat => &settings.chat,
        };
        let mut check = ConnectionCheck { model: config.model.clone(), ..ConnectionCheck::default() };
        if config.base_url.is_empty() {
            check.error = Some("endpoint não configurado".into());
            return check;
        }
        if config.url("models").is_none() {
            check.error = Some("verificação desativada: paths.models está vazio".into());
            return check;
        }
        let start = Instant::now();
        let result = self.transport.get(config, "models");
        check.latency_ms = start.elapsed().as_millis();
        match result {
            Ok(value) => {
                check.reachable = true;
                let entries = value
                    .get("data")
                    .or_else(|| value.get("models"))
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let entry = entries.iter().find(|entry| {
                    ["id", "model", "name"]
                        .iter()
                        .any(|key| entry.get(key).and_then(Value::as_str) == Some(config.model.as_str()))
                });
                check.model_listed = Some(entry.is_some());
                check.model_status =
                    entry.and_then(|e| e.pointer("/status/value")).and_then(Value::as_str).map(str::to_owned);
            }
            Err(error) => check.error = Some(format!("{error:#}")),
        }
        check
    }
}
fn decode<T: DeserializeOwned>(value: &Value, pointer: &str, name: &str) -> Result<T> {
    serde_json::from_value(value.pointer(pointer).cloned().ok_or_else(|| anyhow!("resposta sem {name}"))?)
        .with_context(|| format!("{name} inválido"))
}

fn extract_chat_outcome(
    value: &Value,
    content: String,
    finish_reason: String,
    queue_wait_ms: u64,
    wall_ms: u64,
    attempts: u32,
    input_chars: usize,
) -> ChatOutcome {
    let prompt_tokens = value.pointer("/usage/prompt_tokens").and_then(Value::as_u64);
    let completion_tokens = value.pointer("/usage/completion_tokens").and_then(Value::as_u64);
    let prompt_n = value.pointer("/timings/prompt_n").and_then(Value::as_u64);
    let prompt_ms = value.pointer("/timings/prompt_ms").and_then(Value::as_f64);
    let prompt_per_second = value.pointer("/timings/prompt_per_second").and_then(Value::as_f64);
    let predicted_n = value.pointer("/timings/predicted_n").and_then(Value::as_u64);
    let predicted_ms = value.pointer("/timings/predicted_ms").and_then(Value::as_f64);
    let predicted_per_second = value.pointer("/timings/predicted_per_second").and_then(Value::as_f64);
    let reasoning_chars =
        value.pointer("/choices/0/message/reasoning_content").and_then(Value::as_str).map(|s| s.chars().count());
    ChatOutcome {
        content,
        finish_reason,
        queue_wait_ms,
        wall_ms,
        attempts,
        prompt_tokens,
        completion_tokens,
        prompt_n,
        prompt_ms,
        prompt_per_second,
        predicted_n,
        predicted_ms,
        predicted_per_second,
        reasoning_chars,
        input_chars,
        usage: value.get("usage").cloned(),
    }
}
#[derive(Clone, Copy, Debug)]
pub enum Endpoint {
    Embeddings,
    Chat,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ConnectionCheck {
    pub reachable: bool,
    pub latency_ms: u128,
    pub model: String,
    pub model_listed: Option<bool>,
    pub model_status: Option<String>,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn delivery_waits_ahead_of_pipeline() {
        let queue = Arc::new(Queue {
            state: Mutex::new(QueueState { active: 1, waiting_delivery: 0 }),
            ready: Condvar::new(),
            limit: AtomicUsize::new(1),
        });
        let (tx, rx) = mpsc::channel();
        let pipeline_queue = queue.clone();
        let pipeline_tx = tx.clone();
        let pipeline = std::thread::spawn(move || {
            let _permit = pipeline_queue.acquire(Priority::Pipeline, Duration::from_secs(2)).unwrap();
            pipeline_tx.send("pipeline").unwrap();
        });
        let delivery_queue = queue.clone();
        let delivery = std::thread::spawn(move || {
            let _permit = delivery_queue.acquire(Priority::Delivery, Duration::from_secs(2)).unwrap();
            tx.send("delivery").unwrap();
        });
        while queue.state.lock().unwrap().waiting_delivery == 0 {
            std::thread::yield_now();
        }
        {
            let mut state = queue.state.lock().unwrap();
            state.active = 0;
            queue.ready.notify_all();
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "delivery");
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "pipeline");
        delivery.join().unwrap();
        pipeline.join().unwrap();
    }

    #[derive(Default)]
    struct MockTransport {
        calls: Mutex<Vec<(String, Value)>>,
        responses: Mutex<Vec<Result<Value>>>,
    }
    impl Transport for MockTransport {
        fn post(&self, _config: &ModelConfig, path: &str, body: Value) -> Result<Value> {
            self.calls.lock().unwrap().push((path.into(), body));
            let mut responses = self.responses.lock().unwrap();
            if !responses.is_empty() { responses.remove(0) } else { bail!("sem resposta configurada no mock") }
        }
    }

    fn test_config() -> ModelConfig {
        ModelConfig {
            base_url: "http://test".into(),
            model: "test-model".into(),
            retry_delay_ms: 0,
            retries: 1,
            ..ModelConfig::default()
        }
    }

    #[test]
    fn paths_replace_the_default_urls() {
        let mut config = test_config();
        assert_eq!(config.url("embeddings").as_deref(), Some("http://test/v1/embeddings"));
        assert_eq!(config.url("chat/completions").as_deref(), Some("http://test/v1/chat/completions"));
        config.base_url = "https://gw.example/".into();
        config.paths = BTreeMap::from([
            ("chat".into(), "/openai/deployments/{model}/chat/completions?api-version=2024-10-21".into()),
            ("models".into(), "https://other.example/catalog".into()),
        ]);
        config.validate("chat").unwrap();
        assert_eq!(
            config.url("chat/completions").as_deref(),
            Some("https://gw.example/openai/deployments/test-model/chat/completions?api-version=2024-10-21")
        );
        assert_eq!(config.url("models").as_deref(), Some("https://other.example/catalog"));
        config.paths.insert("models".into(), String::new());
        config.validate("chat").unwrap();
        assert_eq!(config.url("models"), None);
        let gateway =
            Gateway::with_transport(test_config(), config, Prefixes::default(), Arc::new(MockTransport::default()))
                .unwrap();
        let check = gateway.check_connection(Endpoint::Chat);
        assert!(!check.reachable && check.error.unwrap().contains("paths.models"));
    }

    #[test]
    fn paths_are_validated() {
        for (name, operation, path) in [
            ("chat", "embeddings", "/x"),
            ("embeddings", "chat", "/x"),
            ("chat", "nope", "/x"),
            ("chat", "chat", ""),
            ("embeddings", "embeddings", ""),
            ("chat", "chat", "v1/chat"),
            ("chat", "models", "ftp://x"),
            ("chat", "chat", "/a b"),
        ] {
            let config = ModelConfig { paths: BTreeMap::from([(operation.into(), path.into())]), ..test_config() };
            assert!(config.validate(name).is_err(), "{name}.paths.{operation} = {path:?}");
        }
    }

    #[test]
    fn headers_carry_the_key_instead_of_bearer() {
        let mut config = ModelConfig { api_key: "K".into(), ..test_config() };
        assert_eq!(config.request_headers(), [("Authorization".to_string(), "Bearer K".to_string())]);
        config.headers = BTreeMap::from([("api-key".into(), "{api_key}".into()), ("X-Tenant".into(), "t1".into())]);
        config.validate("chat").unwrap();
        assert_eq!(
            config.request_headers(),
            [("X-Tenant".to_string(), "t1".to_string()), ("api-key".to_string(), "K".to_string())]
        );
        config.headers = BTreeMap::from([("authorization".into(), "Token fixed".into())]);
        assert_eq!(config.request_headers(), [("authorization".to_string(), "Token fixed".to_string())]);
        config.api_key.clear();
        config.headers.clear();
        assert!(config.request_headers().is_empty());
        for (header, value) in [("", "x"), ("Bad Name", "x"), ("X-Ok", "a\r\nInjected: 1")] {
            let config = ModelConfig { headers: BTreeMap::from([(header.into(), value.into())]), ..test_config() };
            assert!(config.validate("chat").is_err(), "{header:?}: {value:?}");
        }
    }

    #[test]
    fn chat_text_success_with_metrics_and_no_response_format() {
        let mock = Arc::new(MockTransport::default());
        mock.responses.lock().unwrap().push(Ok(json!({
            "choices": [{
                "message": {
                    "content": "Olá mundo!",
                    "reasoning_content": "pensamento interno"
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 15,
                "completion_tokens": 42
            },
            "timings": {
                "prompt_n": 15,
                "prompt_ms": 25.5,
                "prompt_per_second": 588.2,
                "predicted_n": 42,
                "predicted_ms": 105.0,
                "predicted_per_second": 400.0
            }
        })));

        let gateway = Gateway::with_transport(test_config(), test_config(), Prefixes::default(), mock.clone()).unwrap();
        let outcome = gateway.chat_text("sistema", "pergunta do usuário", Priority::Delivery).unwrap();

        assert_eq!(outcome.content, "Olá mundo!");
        assert_eq!(outcome.finish_reason, "stop");
        assert_eq!(outcome.attempts, 1);
        assert_eq!(outcome.prompt_tokens, Some(15));
        assert_eq!(outcome.completion_tokens, Some(42));
        assert_eq!(outcome.prompt_n, Some(15));
        assert_eq!(outcome.prompt_ms, Some(25.5));
        assert_eq!(outcome.prompt_per_second, Some(588.2));
        assert_eq!(outcome.predicted_n, Some(42));
        assert_eq!(outcome.predicted_ms, Some(105.0));
        assert_eq!(outcome.predicted_per_second, Some(400.0));
        assert_eq!(outcome.reasoning_chars, Some("pensamento interno".chars().count()));
        assert_eq!(outcome.input_chars, "sistema".chars().count() + "pergunta do usuário".chars().count());

        // Body must NOT contain response_format
        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].1.get("response_format").is_none());
        assert_eq!(calls[0].1["messages"][0]["content"], "sistema");
        assert_eq!(calls[0].1["messages"][1]["content"], "pergunta do usuário");
    }

    #[test]
    fn chat_text_tolerates_missing_optional_metrics() {
        let mock = Arc::new(MockTransport::default());
        mock.responses.lock().unwrap().push(Ok(json!({
            "choices": [{
                "message": {
                    "content": "resposta sem métricas"
                },
                "finish_reason": "stop"
            }]
        })));

        let gateway = Gateway::with_transport(test_config(), test_config(), Prefixes::default(), mock).unwrap();
        let outcome = gateway.chat_text("s", "u", Priority::Pipeline).unwrap();

        assert_eq!(outcome.content, "resposta sem métricas");
        assert_eq!(outcome.finish_reason, "stop");
        assert_eq!(outcome.attempts, 1);
        assert_eq!(outcome.prompt_tokens, None);
        assert_eq!(outcome.completion_tokens, None);
        assert_eq!(outcome.prompt_n, None);
        assert_eq!(outcome.prompt_ms, None);
        assert_eq!(outcome.prompt_per_second, None);
        assert_eq!(outcome.predicted_n, None);
        assert_eq!(outcome.predicted_ms, None);
        assert_eq!(outcome.predicted_per_second, None);
        assert_eq!(outcome.reasoning_chars, None);
        assert_eq!(outcome.input_chars, 2);
    }

    #[test]
    fn chat_text_defaults_have_the_lowest_priority_and_usage_is_kept() {
        let reply = json!({
            "choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1, "cost": 0.5}
        });
        let defaults = json!({"temperature": 0.3, "top_p": 0.9}).as_object().unwrap().clone();

        let mock = Arc::new(MockTransport::default());
        mock.responses.lock().unwrap().extend([Ok(reply.clone()), Ok(reply.clone())]);
        let gateway = Gateway::with_transport(test_config(), test_config(), Prefixes::default(), mock.clone()).unwrap();
        let outcome = gateway.chat_text_with_defaults("s", "u", Priority::Pipeline, &defaults).unwrap();
        assert_eq!(outcome.usage.as_ref().and_then(|usage| usage.get("cost")), Some(&json!(0.5)));
        gateway.chat_text("s", "u", Priority::Pipeline).unwrap();
        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls[0].1["temperature"], 0.3);
        assert_eq!(calls[0].1["top_p"], 0.9);
        assert!(calls[1].1.get("temperature").is_none(), "plain chat_text must not add defaults");
        drop(calls);

        let mut chat = test_config();
        chat.extra_body.insert("temperature".into(), json!(0.7));
        let mock = Arc::new(MockTransport::default());
        mock.responses.lock().unwrap().push(Ok(reply));
        let gateway = Gateway::with_transport(test_config(), chat, Prefixes::default(), mock.clone()).unwrap();
        gateway.chat_text_with_defaults("s", "u", Priority::Pipeline, &defaults).unwrap();
        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls[0].1["temperature"], 0.7);
        assert_eq!(calls[0].1["top_p"], 0.9);
    }

    #[test]
    fn chat_text_length_finish_reason_is_content_failure() {
        let mock = Arc::new(MockTransport::default());
        // Both attempts return finish_reason: length
        mock.responses.lock().unwrap().push(Ok(json!({
            "choices": [{
                "message": { "content": "truncada 1" },
                "finish_reason": "length"
            }]
        })));
        mock.responses.lock().unwrap().push(Ok(json!({
            "choices": [{
                "message": { "content": "truncada 2" },
                "finish_reason": "length"
            }]
        })));

        let gateway = Gateway::with_transport(test_config(), test_config(), Prefixes::default(), mock.clone()).unwrap();
        let err = gateway.chat_text("s", "u", Priority::Pipeline).unwrap_err();

        assert!(format!("{err:#}").contains("resposta truncada (finish_reason=length)"));
        assert!(!is_infrastructure(&err));
        assert_eq!(mock.calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn chat_json_with_outcome_returns_tuple_and_metrics() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct Output {
            value: i32,
        }

        let mock = Arc::new(MockTransport::default());
        mock.responses.lock().unwrap().push(Ok(json!({
            "choices": [{
                "message": { "content": "{\"value\": 42}" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 10 }
        })));

        let gateway = Gateway::with_transport(test_config(), test_config(), Prefixes::default(), mock).unwrap();
        let (output, outcome): (Output, ChatOutcome) =
            gateway.chat_json_with_outcome("s", "u", Priority::Pipeline).unwrap();

        assert_eq!(output, Output { value: 42 });
        assert_eq!(outcome.content, "{\"value\": 42}");
        assert_eq!(outcome.prompt_tokens, Some(5));
        assert_eq!(outcome.completion_tokens, Some(10));
    }

    #[test]
    fn chat_json_schema_with_outcome_returns_tuple() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct Output {
            flag: bool,
        }

        let mock = Arc::new(MockTransport::default());
        mock.responses.lock().unwrap().push(Ok(json!({
            "choices": [{
                "message": { "content": "{\"flag\": true}" },
                "finish_reason": "stop"
            }]
        })));

        let gateway = Gateway::with_transport(test_config(), test_config(), Prefixes::default(), mock).unwrap();
        let schema = json!({"type": "object", "properties": {"flag": {"type": "boolean"}}});
        let (output, outcome): (Output, ChatOutcome) =
            gateway.chat_json_schema_with_outcome("s", "u", Priority::Pipeline, "flag_schema", &schema).unwrap();

        assert_eq!(output, Output { flag: true });
        assert_eq!(outcome.finish_reason, "stop");
    }
}
