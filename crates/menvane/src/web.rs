//! Local HTTP server with host and origin validation.

use crate::activity;
use crate::config::AppConfig;
use crate::live::LiveConfig;
use crate::paths::Paths;
use crate::settings::{self, Loaded, SaveError};
use anyhow::{Context, Result, anyhow};
use menvane_adapters::{ConnectCtx, identity};
use menvane_gateway::Gateway;
use menvane_store::Store;
use serde_json::{Value, json};
use std::io::Read;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tiny_http::{Header, Method, Response, Server, StatusCode};

const INDEX: &str = include_str!("../ui/index.html");
const APP_JS: &str = include_str!("../ui/app.js");
const APP_CSS: &str = include_str!("../ui/app.css");
const FONTS: &[(&str, &[u8])] = &[
    ("Fraunces-600.woff2", include_bytes!("../ui/fonts/Fraunces-600.woff2")),
    ("IBMPlexSans-var.woff2", include_bytes!("../ui/fonts/IBMPlexSans-var.woff2")),
    ("IBMPlexMono-400.woff2", include_bytes!("../ui/fonts/IBMPlexMono-400.woff2")),
    ("IBMPlexMono-500.woff2", include_bytes!("../ui/fonts/IBMPlexMono-500.woff2")),
];
const MAX_BODY: u64 = 10 << 20;

pub use crate::import::{AgentProgress, ImportStatus};

pub struct Ctx {
    pub paths: Paths,
    pub live: Arc<LiveConfig>,
    pub gateway: Option<Arc<Gateway>>,
    pub stages: Option<Arc<crate::stages::Stages>>,
    pub port: u16,
    pub import_status: Arc<Mutex<ImportStatus>>,
    pub import_stop: Arc<AtomicBool>,
}

impl Ctx {
    /// The configuration in force right now.
    pub fn cfg(&self) -> Arc<Loaded> {
        self.live.current()
    }
}

/// One bound listener and the thread serving it.
struct Bound {
    server: Arc<Server>,
    port: u16,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Bound {
    fn shutdown(&mut self) {
        self.server.unblock();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub struct ServerHandle {
    bound: Arc<Mutex<Bound>>,
    stop: Arc<AtomicBool>,
    watcher: Option<std::thread::JoinHandle<()>>,
}

impl ServerHandle {
    /// Port currently being served (it moves when `ui.port` changes).
    pub fn port(&self) -> u16 {
        self.bound.lock().unwrap_or_else(|e| e.into_inner()).port
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.watcher.take() {
            let _ = t.join();
        }
        self.bound.lock().unwrap_or_else(|e| e.into_inner()).shutdown();
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Serves with a fixed configuration; saved changes are still picked up, but the port stays put.
pub fn start(
    paths: Paths,
    config: AppConfig,
    gateway: Option<Arc<Gateway>>,
    stages: Option<Arc<crate::stages::Stages>>,
) -> Result<ServerHandle> {
    let live = Arc::new(LiveConfig::with(&paths, Loaded::from_config(config)));
    start_live(paths, live, gateway, stages, false)
}

/// Serves the live configuration. With `follow_port`, a changed `ui.port` moves the listener to the new port.
pub fn start_live(
    paths: Paths,
    live: Arc<LiveConfig>,
    gateway: Option<Arc<Gateway>>,
    stages: Option<Arc<crate::stages::Stages>>,
    follow_port: bool,
) -> Result<ServerHandle> {
    let shared = Shared {
        paths,
        live,
        gateway,
        stages,
        import_status: Arc::new(Mutex::new(ImportStatus::default())),
        import_stop: Arc::new(AtomicBool::new(false)),
    };
    let bound = Arc::new(Mutex::new(bind(&shared, shared.live.current().config.ui.port)?));
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = follow_port.then(|| {
        let (bound, stop) = (bound.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(250));
                let wanted = shared.live.current().config.ui.port;
                let mut current = bound.lock().unwrap_or_else(|e| e.into_inner());
                if wanted == 0 || wanted == current.port {
                    continue;
                }
                match bind(&shared, wanted) {
                    Ok(next) => {
                        current.shutdown();
                        *current = next;
                    }
                    Err(error) => eprintln!("menvane: não foi possível servir a UI na porta {wanted}: {error:#}"),
                }
            }
        })
    });
    Ok(ServerHandle { bound, stop, watcher })
}

#[derive(Clone)]
struct Shared {
    paths: Paths,
    live: Arc<LiveConfig>,
    gateway: Option<Arc<Gateway>>,
    stages: Option<Arc<crate::stages::Stages>>,
    import_status: Arc<Mutex<ImportStatus>>,
    import_stop: Arc<AtomicBool>,
}

fn bind(shared: &Shared, port: u16) -> Result<Bound> {
    let server = Arc::new(Server::http(("127.0.0.1", port)).map_err(|e| anyhow!("{e}"))?);
    let assigned_port = match server.server_addr() {
        tiny_http::ListenAddr::IP(sa) => sa.port(),
        _ => port,
    };
    let ctx = Arc::new(Ctx {
        paths: shared.paths.clone(),
        live: shared.live.clone(),
        gateway: shared.gateway.clone(),
        stages: shared.stages.clone(),
        port: assigned_port,
        import_status: shared.import_status.clone(),
        import_stop: shared.import_stop.clone(),
    });
    let srv = server.clone();
    let thread = std::thread::spawn(move || {
        for request in srv.incoming_requests() {
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = handle_request(&ctx, request);
            });
        }
    });
    Ok(Bound { server, port: assigned_port, thread: Some(thread) })
}

pub fn origin_host_allowed(origin: &str) -> bool {
    let s = origin.trim();
    let without_scheme = if let Some(rest) = s.strip_prefix("http://") {
        rest
    } else if let Some(rest) = s.strip_prefix("https://") {
        rest
    } else {
        return false;
    };
    let host = if without_scheme.starts_with('[') {
        if let Some(end) = without_scheme.find(']') {
            &without_scheme[..=end]
        } else {
            return false;
        }
    } else {
        let end = without_scheme.find([':', '/']).unwrap_or(without_scheme.len());
        &without_scheme[..end]
    };
    host.eq_ignore_ascii_case("127.0.0.1")
        || host.eq_ignore_ascii_case("localhost")
        || host.eq_ignore_ascii_case("[::1]")
}

pub fn host_allowed(host: Option<&str>, port: u16) -> bool {
    let hosts = [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")];
    let Some(h) = host else { return false };
    hosts.iter().any(|x| x.eq_ignore_ascii_case(h))
}

pub fn request_allowed(
    host: Option<&str>,
    origin: Option<&str>,
    content_type: Option<&str>,
    is_get: bool,
    port: u16,
) -> bool {
    if !host_allowed(host, port) {
        return false;
    }
    if let Some(o) = origin {
        if !origin_host_allowed(o) {
            return false;
        }
    }
    if is_get {
        return true;
    }
    if !content_type.is_some_and(|c| c.to_ascii_lowercase().starts_with("application/json")) {
        return false;
    }
    match origin {
        None => true,
        Some(o) => origin_host_allowed(o),
    }
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    headers: Vec<Header>,
}

impl Reply {
    fn json(v: &Value) -> Self {
        Self {
            status: 200,
            content_type: "application/json; charset=utf-8",
            body: serde_json::to_vec(v).unwrap_or_default(),
            headers: Vec::new(),
        }
    }

    fn json_status(status: u16, v: &Value) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body: serde_json::to_vec(v).unwrap_or_default(),
            headers: Vec::new(),
        }
    }

    fn empty(status: u16) -> Self {
        Self { status, content_type: "application/json; charset=utf-8", body: Vec::new(), headers: Vec::new() }
    }

    fn text(status: u16, text: &str) -> Self {
        Self { status, content_type: "text/plain; charset=utf-8", body: text.as_bytes().to_vec(), headers: Vec::new() }
    }

    fn error(status: u16, msg: &str) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body: serde_json::to_vec(&json!({ "error": msg })).unwrap_or_default(),
            headers: Vec::new(),
        }
    }

    fn html(content: &str) -> Self {
        Self {
            status: 200,
            content_type: "text/html; charset=utf-8",
            body: content.as_bytes().to_vec(),
            headers: Vec::new(),
        }
    }

    fn js(content: &str) -> Self {
        Self {
            status: 200,
            content_type: "application/javascript; charset=utf-8",
            body: content.as_bytes().to_vec(),
            headers: Vec::new(),
        }
    }

    fn css(content: &str) -> Self {
        Self {
            status: 200,
            content_type: "text/css; charset=utf-8",
            body: content.as_bytes().to_vec(),
            headers: Vec::new(),
        }
    }

    fn font(data: &[u8]) -> Self {
        Self { status: 200, content_type: "font/woff2", body: data.to_vec(), headers: Vec::new() }
    }

    fn with_header(mut self, header: Header) -> Self {
        self.headers.push(header);
        self
    }
}

fn handle_mcp(ctx: &Ctx, mut request: tiny_http::Request) -> Result<()> {
    if request.method() != &Method::Post {
        let header_allow = Header::from_bytes("Allow", "POST").unwrap();
        let reply = Reply::text(405, "Method Not Allowed").with_header(header_allow);
        return send_reply(request, reply);
    }

    let mut buf = String::new();
    if let Err(e) = request.as_reader().take(MAX_BODY).read_to_string(&mut buf) {
        return send_reply(request, Reply::error(400, &e.to_string()));
    }

    let parsed: Value = match serde_json::from_str(&buf) {
        Ok(v) => v,
        Err(_) => {
            let err_body = json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {
                    "code": -32700,
                    "message": "Parse error"
                }
            });
            return send_reply(request, Reply::json(&err_body));
        }
    };

    if parsed.is_array() {
        let err_body = json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": {
                "code": -32600,
                "message": "Batch requests are not supported"
            }
        });
        return send_reply(request, Reply::json(&err_body));
    }

    if !parsed.is_object() {
        let err_body = json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": {
                "code": -32600,
                "message": "Invalid Request"
            }
        });
        return send_reply(request, Reply::json(&err_body));
    }

    let header = |name: &str| -> String {
        request
            .headers()
            .iter()
            .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
            .map(|h| h.value.to_string())
            .unwrap_or_default()
    };
    let client = header("User-Agent");
    let mcp_session = header("Mcp-Session-Id");

    let loaded = ctx.cfg();
    let backend =
        crate::mcp::DirectBackend { paths: &ctx.paths, config: &loaded.config, gateway: ctx.gateway.as_deref() };

    match crate::mcp::handle_message(&parsed, &backend) {
        Some(response) if parsed["method"] == "initialize" => {
            let nanos =
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let id = Header::from_bytes("Mcp-Session-Id", format!("mv-{nanos:x}")).unwrap();
            send_reply(request, Reply::json(&response).with_header(id))
        }
        Some(response) => {
            if parsed["method"] == "tools/call" {
                let at_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| i64::try_from(d.as_millis()).unwrap_or(0))
                    .unwrap_or(0);
                let ok = response["result"]["isError"] != true && response.get("error").is_none();
                let tool = parsed["params"]["name"].as_str().unwrap_or_default();
                let arguments = parsed["params"]["arguments"].to_string();
                let result = response["result"]["content"][0]["text"]
                    .as_str()
                    .or_else(|| response["error"]["message"].as_str())
                    .unwrap_or_default();
                if let Ok(store) = open_store(ctx) {
                    let call = menvane_store::McpCallRow {
                        id: 0,
                        at_ms,
                        client,
                        mcp_session,
                        tool: tool.to_string(),
                        arguments,
                        ok,
                        result: result.to_string(),
                        params: parsed["params"].to_string(),
                        response: response.to_string(),
                    };
                    let _ = store.record_mcp_call(&call);
                }
            }
            send_reply(request, Reply::json(&response))
        }
        None => send_reply(request, Reply::empty(202)),
    }
}

fn handle_request(ctx: &Ctx, mut request: tiny_http::Request) -> Result<()> {
    let host = request.headers().iter().find(|h| h.field.equiv("Host")).map(|h| h.value.as_str());
    let origin = request.headers().iter().find(|h| h.field.equiv("Origin")).map(|h| h.value.as_str());
    let content_type = request.headers().iter().find(|h| h.field.equiv("Content-Type")).map(|h| h.value.as_str());

    if !host_allowed(host, ctx.port) {
        let reply = Reply::text(403, "Forbidden");
        return send_reply(request, reply);
    }
    if let Some(o) = origin {
        if !origin_host_allowed(o) {
            let reply = Reply::text(403, "Forbidden");
            return send_reply(request, reply);
        }
    }

    let url = request.url().to_string();
    let (path, query) = split_url(&url);

    if path == "/mcp" {
        return handle_mcp(ctx, request);
    }

    let is_get = request.method() == &Method::Get || request.method() == &Method::Head;

    if !request_allowed(host, origin, content_type, is_get, ctx.port) {
        let reply = Reply::text(403, "Forbidden");
        return send_reply(request, reply);
    }
    let method = request.method().clone();

    let reply = match (method, path.as_str()) {
        (Method::Get, "/health") => Reply::text(200, "ok"),
        (Method::Get, "/") | (Method::Get, "/index.html") => Reply::html(&versioned_index()),
        (Method::Get, "/app.js") => Reply::js(APP_JS),
        (Method::Get, "/app.css") => Reply::css(APP_CSS),
        (Method::Get, p) if p.starts_with("/fonts/") => {
            let font_name = p.trim_start_matches("/fonts/");
            if let Some((_, bytes)) = FONTS.iter().find(|(name, _)| *name == font_name) {
                Reply::font(bytes)
            } else {
                Reply::error(404, "Fonte não encontrada")
            }
        }
        (Method::Get, "/api/status") => api_status(ctx),
        (Method::Get, "/api/review") => api_review(ctx),
        (Method::Post, "/api/review/job") => {
            let body = read_json_body(&mut request)?;
            api_review_job(ctx, &body)
        }
        (Method::Get, "/api/sessions") => api_sessions(ctx, &query),
        (Method::Get, p) if p.starts_with("/api/sessions/") => {
            api_session_detail(ctx, &percent_decode_path(p.trim_start_matches("/api/sessions/")))
        }
        (Method::Get, "/api/episodes") => api_episodes(ctx, &query),
        (Method::Get, "/api/turns") => api_turns_list(ctx, &query),
        (Method::Get, p) if p.starts_with("/api/episodes/") => {
            let id = p.trim_start_matches("/api/episodes/");
            api_episode_detail(ctx, id)
        }
        (Method::Get, p) if p.starts_with("/api/turns/") => {
            let id = p.trim_start_matches("/api/turns/");
            api_turn_detail(ctx, id)
        }
        (Method::Get, "/api/activity") => api_activity(ctx, &query),
        (Method::Get, "/api/v1/metrics") => api_v1_metrics(ctx, &query),
        (Method::Get, "/api/dashboard") => api_dashboard(ctx),
        (Method::Get, "/api/pipeline") => api_pipeline(ctx),
        (Method::Post, "/api/pipeline/retry") => api_pipeline_retry(ctx),
        (Method::Post, "/api/import/start") => {
            let body = read_json_body(&mut request)?;
            api_import_start(ctx, &body)
        }
        (Method::Post, "/api/import/stop") => api_import_stop(ctx),
        (Method::Get, "/api/import/status") => api_import_status(ctx),
        (Method::Get, "/api/integrations") => api_integrations(ctx),
        (Method::Post, "/api/integrations/connect") => {
            let body = read_json_body(&mut request)?;
            api_integration_connect(ctx, &body)
        }
        (Method::Post, "/api/integrations/disconnect") => {
            let body = read_json_body(&mut request)?;
            api_integration_disconnect(ctx, &body)
        }
        (Method::Get, "/api/models") => api_models(ctx),
        (Method::Post, "/api/models/check") => {
            let body = read_json_body(&mut request).unwrap_or_else(|_| json!({}));
            api_models_check(ctx, &body)
        }
        (Method::Get, "/api/stages") => api_stages(ctx),
        (Method::Get, "/api/config") => api_config_get(ctx),
        (Method::Put, "/api/config") => match read_json_body(&mut request) {
            Ok(body) => api_config_put(ctx, &body),
            Err(e) => Reply::error(400, &format!("{e:#}")),
        },
        (Method::Put, p) if p.starts_with("/api/config/") => {
            let section = p.trim_start_matches("/api/config/");
            match read_json_body(&mut request) {
                Ok(body) => api_config_put_section(ctx, section, body),
                Err(e) => Reply::error(400, &format!("{e:#}")),
            }
        }
        (Method::Get, "/api/prompts") => api_prompts_list(ctx),
        (Method::Get, p) if p.starts_with("/api/prompts/") => {
            api_prompt_get(ctx, p.trim_start_matches("/api/prompts/"))
        }
        (Method::Put, p) if p.starts_with("/api/prompts/") => {
            let name = p.trim_start_matches("/api/prompts/");
            match read_json_body(&mut request) {
                Ok(body) => api_prompt_put(ctx, name, &body),
                Err(e) => Reply::error(400, &format!("{e:#}")),
            }
        }
        (Method::Delete, p) if p.starts_with("/api/prompts/") => {
            api_prompt_reset(ctx, p.trim_start_matches("/api/prompts/"))
        }
        _ => Reply::error(404, "Endpoint não encontrado"),
    };

    send_reply(request, reply)
}

/// The index with the script and stylesheet URLs tagged by a hash of their content, so a rebuilt UI is never served
/// from a browser's copy of the previous app.js or app.css.
fn versioned_index() -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    APP_JS.hash(&mut hasher);
    APP_CSS.hash(&mut hasher);
    let version = format!("{:x}", hasher.finish());
    INDEX
        .replace("\"/app.css\"", &format!("\"/app.css?v={version}\""))
        .replace("\"/app.js\"", &format!("\"/app.js?v={version}\""))
}

fn send_reply(request: tiny_http::Request, reply: Reply) -> Result<()> {
    let header_ct = Header::from_bytes("Content-Type", reply.content_type).unwrap();
    let header_xct = Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap();
    let header_xf = Header::from_bytes("X-Frame-Options", "DENY").unwrap();
    // The UI is embedded in the binary: make the browser revalidate so a reinstall shows up on the next load.
    let header_cache = Header::from_bytes("Cache-Control", "no-cache").unwrap();
    let mut resp = Response::from_data(reply.body)
        .with_status_code(StatusCode(reply.status))
        .with_header(header_ct)
        .with_header(header_xct)
        .with_header(header_xf)
        .with_header(header_cache);
    for h in reply.headers {
        resp = resp.with_header(h);
    }
    let _ = request.respond(resp);
    Ok(())
}

fn read_json_body(request: &mut tiny_http::Request) -> Result<Value> {
    let mut buf = String::new();
    request.as_reader().take(MAX_BODY).read_to_string(&mut buf)?;
    if buf.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&buf).context("JSON inválido no corpo da requisição")
}

fn split_url(url: &str) -> (String, String) {
    if let Some((path, query)) = url.split_once('?') {
        (path.to_string(), query.to_string())
    } else {
        (url.to_string(), String::new())
    }
}

pub fn percent_decode(s: &str) -> String {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(val) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(val);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn percent_decode_path(s: &str) -> String {
    // A plus sign is literal in a path segment; only query form values map it to a space.
    percent_decode(&s.replace('+', "%2B"))
}

pub fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(percent_decode(v));
            }
        } else if pair == key {
            return Some(String::new());
        }
    }
    None
}

/// Display name of an optional project key.
fn project_display(key: Option<&str>, name: Option<&str>) -> Option<String> {
    key.map(|key| identity::display_name(key, name))
}

fn open_store(ctx: &Ctx) -> Result<Store> {
    crate::capture::open_store(&ctx.paths).context("abrindo banco events.db")
}

fn api_status(ctx: &Ctx) -> Reply {
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("Erro no banco: {e:#}")),
    };

    let turns_count =
        store.connection().query_row("SELECT count(*) FROM turns", [], |r| r.get::<_, i64>(0)).unwrap_or(0);
    let events_count = store.count().unwrap_or(0);
    let pipeline_jobs_count = store
        .connection()
        .query_row(
            "SELECT count(*) FROM pipeline_jobs WHERE state IN ('ready', 'running', 'paused', 'error')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0);
    let pending_reviews = store.review_jobs().map(|jobs| jobs.len()).unwrap_or(0);

    Reply::json(&json!({
        "running": true,
        "port": ctx.port,
        "counts": {
            "turns": turns_count,
            "events": events_count,
            "pipeline_jobs": pipeline_jobs_count,
            "pending_reviews": pending_reviews
        }
    }))
}

fn api_v1_metrics(ctx: &Ctx, query: &str) -> Reply {
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let stage = query_param(query, "stage");
    let since_ms = if let Some(s) = query_param(query, "since") {
        if let Some(dur) = menvane_core::time::parse_duration_ms(&s) {
            Some(menvane_core::time::now_ms().saturating_sub(dur))
        } else if let Ok(ts) = s.parse::<i64>() {
            Some(ts)
        } else {
            return Reply::error(400, "parâmetro 'since' inválido (esperado duração como 30m, 2h ou timestamp ms)");
        }
    } else {
        None
    };

    match store.metrics(since_ms, stage.as_deref()) {
        Ok(report) => match serde_json::to_value(&report) {
            Ok(val) => Reply::json(&val),
            Err(e) => Reply::error(500, &format!("erro serializando métricas: {e:#}")),
        },
        Err(e) => Reply::error(500, &format!("erro consultando métricas: {e:#}")),
    }
}

fn api_review(ctx: &Ctx) -> Reply {
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let failed_jobs: Vec<Value> =
        store.review_jobs().unwrap_or_default().iter().filter_map(|job| failed_job_case(ctx, &store, job)).collect();
    Reply::json(&json!({"total_pending": failed_jobs.len(), "failed_jobs": failed_jobs}))
}

fn failed_job_case(ctx: &Ctx, store: &Store, job: &menvane_store::ReviewJob) -> Option<Value> {
    use menvane_core::EventKind;
    let (turn, events) = store.turn_with_events(&job.turn_id).ok().flatten()?;
    let clip = |text: &str| {
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let max = ctx.cfg().config.pipeline.job_preview_chars;
        if flat.chars().count() > max { format!("{}…", flat.chars().take(max).collect::<String>()) } else { flat }
    };
    let count = |kind: EventKind| events.iter().filter(|event| event.kind == kind).count();
    let first_request =
        events.iter().find(|event| event.kind == EventKind::UserInput).map(|event| clip(&event.content));
    let preview: Vec<Value> = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::UserInput | EventKind::ToolCall | EventKind::ToolOutput))
        .take(ctx.cfg().config.pipeline.job_preview_events)
        .map(|event| json!({ "kind": event.kind, "text": clip(&event.content) }))
        .collect();
    Some(json!({
        "id": job.turn_id,
        "type": "job",
        "stage": job.stage,
        "error": job.error,
        "attempts": job.attempts,
        "max_attempts": ctx.cfg().config.pipeline.max_attempts,
        "infra_attempts": job.infra_attempts,
        "max_infra_attempts": ctx.cfg().config.pipeline.max_infra_attempts,
        "reason": if job.is_infrastructure() { "infrastructure" } else { "content" },
        "agent": turn.agent,
        "project_id": turn.project_id,
        "project_name": project_display(turn.project_id.as_deref(), turn.project_name.as_deref()),
        "started_at_ms": turn.started_at_ms,
        "first_request": first_request,
        "events": {
            "total": events.len(),
            "user_inputs": count(EventKind::UserInput),
            "commands": count(EventKind::ToolCall),
            "outputs": count(EventKind::ToolOutput),
        },
        "preview": preview,
    }))
}

fn api_review_job(ctx: &Ctx, body: &Value) -> Reply {
    let Some(id) = body.get("turn_id").and_then(Value::as_str) else {
        return Reply::error(400, "turn_id é obrigatório");
    };
    let mut store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let result = match body.get("action").and_then(Value::as_str) {
        Some("retry" | "tentar" | "tentar_de_novo") => store.retry_job(id),
        Some("discard" | "descartar") => store.skip_job(id),
        _ => return Reply::error(400, "action deve ser retry ou discard"),
    };
    match result {
        Ok(true) => Reply::json(&json!({ "ok": true })),
        Ok(false) => Reply::error(404, "Job não encontrado ou não está aguardando decisão"),
        Err(e) => Reply::error(500, &format!("{e:#}")),
    }
}

fn api_sessions(ctx: &Ctx, query: &str) -> Reply {
    let session_id = query_param(query, "session_id");
    if session_id.as_deref().is_some_and(|id| !valid_session_id(id)) {
        return Reply::error(400, "session_id inválido");
    }
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };

    let limit = query_param(query, "limit").and_then(|l| l.parse::<usize>().ok()).unwrap_or(100);
    let agent_filter = query_param(query, "agent");
    let project_filter = query_param(query, "project");

    let sessions = match store.list_sessions(
        limit,
        session_id.as_deref(),
        agent_filter.as_deref().filter(|a| *a != "all"),
        project_filter.as_deref().filter(|p| *p != "all"),
    ) {
        Ok(sessions) => sessions,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    Reply::json(&json!(
        sessions
            .into_iter()
            .map(|session| json!({
                "session_id": session.session_id,
                "agent": session.agent,
                "project_id": session.project_id,
                "project_name": project_display(session.project_id.as_deref(), session.project_name.as_deref()),
                "started_at_ms": session.started_at_ms,
                "ended_at_ms": session.ended_at_ms,
                "turns_count": session.turns_count,
                "events_count": session.events_count,
                "episodes_count": session.episodes_count,
            }))
            .collect::<Vec<_>>()
    ))
}

fn api_turns_list(ctx: &Ctx, query: &str) -> Reply {
    let session_id = query_param(query, "session_id");
    if session_id.as_deref().is_some_and(|id| !valid_session_id(id)) {
        return Reply::error(400, "session_id inválido");
    }
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let limit = query_param(query, "limit").and_then(|l| l.parse::<usize>().ok()).unwrap_or(100);
    let agent_filter = query_param(query, "agent");
    let project_filter = query_param(query, "project");

    let turns = match store.list_turns(limit, session_id.as_deref()) {
        Ok(eps) => eps,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };

    let mut list = Vec::new();
    for turn in turns {
        if let Some(ref a) = agent_filter
            && a != "all"
            && &turn.agent != a
        {
            continue;
        }
        if let Some(ref prj) = project_filter
            && prj != "all"
            && turn.project_id.as_deref() != Some(prj.as_str())
        {
            continue;
        }

        let episode = store.episode(&turn.id).ok().flatten();
        let events_count = store.turn_event_count(&turn.id).unwrap_or(0);

        list.push(json!({
            "id": turn.id,
            "agent": turn.agent,
            "session_id": turn.session_id,
            "project_id": turn.project_id,
            "project_name": project_display(turn.project_id.as_deref(), turn.project_name.as_deref()),
            "machine": turn.machine,
            "started_at_ms": turn.started_at_ms,
            "ended_at_ms": turn.ended_at_ms,
            "end_reason": turn.end.as_str(),
            "has_episode": episode.is_some(),
            "objective": episode.as_ref().map(|r| &r.objective),
            "events_count": events_count,
            "chain_id": store.chain_info(&turn.id).ok().flatten().map(|info| info.chain_id)
        }));
    }

    Reply::json(&Value::Array(list))
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

fn enriched_turn_events(events: &[menvane_core::TranscriptEvent], turn_id: Option<&str>) -> Vec<Value> {
    let mut enriched = crate::turn_view::enrich_events(events);
    if let Some(id) = turn_id {
        for event in &mut enriched {
            event["turn_id"] = json!(id);
        }
    }
    enriched
}

fn api_session_detail(ctx: &Ctx, id: &str) -> Reply {
    if !valid_session_id(id) {
        return Reply::error(400, "session_id inválido");
    }
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let mut turns = match store.list_turns(i64::MAX as usize, Some(id)) {
        Ok(turns) => turns,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    if turns.is_empty() {
        return Reply::error(404, "Sessão não encontrada");
    }
    turns.sort_by(|a, b| a.started_at_ms.cmp(&b.started_at_ms).then(a.id.cmp(&b.id)));
    let mut items = Vec::with_capacity(turns.len());
    let mut all_events = Vec::new();
    let mut end = turns[0].ended_at_ms;
    for turn in &turns {
        let (_, events) = match store.turn_individual_with_events(&turn.id) {
            Ok(Some(pair)) => pair,
            Ok(None) => return Reply::error(500, "Turno não encontrado"),
            Err(e) => return Reply::error(500, &format!("{e:#}")),
        };
        let episode = match store.episode(&turn.id) {
            Ok(episode) => episode,
            Err(e) => return Reply::error(500, &format!("{e:#}")),
        };
        let job_state = store.job_state(&turn.id).unwrap_or_default();
        let first_input =
            events.iter().find(|event| event.kind == menvane_core::EventKind::UserInput).map(|event| &event.content);
        items.push(json!({
            "id": turn.id,
            "started_at_ms": turn.started_at_ms,
            "ended_at_ms": turn.ended_at_ms,
            "end_reason": turn.end.as_str(),
            "episode_id": episode.as_ref().map(|_| &turn.id),
            "objective": episode.as_ref().map(|episode| &episode.objective),
            "has_episode": episode.is_some(),
            "job_state": job_state,
            "first_input": first_input,
            "episode": episode,
        }));
        all_events.extend(enriched_turn_events(&events, Some(&turn.id)));
        end = end.max(turn.ended_at_ms);
    }
    let first = &turns[0];
    Reply::json(&json!({
        "session": {
            "id": id,
            "agent": first.agent,
            "project_id": first.project_id,
            "project_name": project_display(first.project_id.as_deref(), first.project_name.as_deref()),
            "machine": first.machine,
            "started_at_ms": first.started_at_ms,
            "ended_at_ms": end,
            "turn_count": turns.len(),
        },
        "turns": items,
        "events": all_events,
    }))
}

const EPISODES_PAGE_SIZE: usize = 50;
const EPISODES_MAX_LIMIT: usize = 200;
const EPISODE_QUERY_MAX_CHARS: usize = 200;
const EPISODE_TZ_MAX_MINUTES: i64 = 1440;
fn csv_param(query: &str, key: &str) -> Vec<String> {
    query_param(query, key)
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "all")
        .collect()
}

fn parse_episode_day(param: &str, raw: &str) -> Result<time::Date, String> {
    let invalid = || format!("{param} inválido: use a data no formato AAAA-MM-DD");
    let mut parts = raw.trim().split('-');
    let (Some(y), Some(m), Some(d), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(invalid());
    };
    let year: i32 = y.parse().map_err(|_| invalid())?;
    let month = time::Month::try_from(m.parse::<u8>().map_err(|_| invalid())?).map_err(|_| invalid())?;
    let day: u8 = d.parse().map_err(|_| invalid())?;
    time::Date::from_calendar_date(year, month, day).map_err(|_| invalid())
}

fn episode_day_start_ms(date: time::Date, tz_minutes: i64) -> i64 {
    let utc_seconds = date.midnight().assume_utc().unix_timestamp();
    (utc_seconds + tz_minutes * 60) * 1000
}

fn parse_episode_query(query: &str) -> Result<menvane_store::EpisodeQuery, String> {
    let text = query_param(query, "q").map(|q| q.trim().to_string()).filter(|q| !q.is_empty());
    if let Some(t) = &text {
        if t.chars().count() > EPISODE_QUERY_MAX_CHARS {
            return Err(format!("q deve ter no máximo {EPISODE_QUERY_MAX_CHARS} caracteres"));
        }
    }

    let agents = csv_param(query, "agent");
    if let Some(bad) =
        agents.iter().find(|a| !a.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
    {
        return Err(format!("agent inválido: {bad}"));
    }

    let project = query_param(query, "project").map(|p| p.trim().to_string()).filter(|p| !p.is_empty() && p != "all");
    // Job state filter: `review`, `paused`, `done`, and the remaining pipeline states.
    let job_states = csv_param(query, "state");
    if let Some(bad) = job_states
        .iter()
        .find(|s| !["ready", "running", "paused", "review", "error", "done", "skipped"].contains(&s.as_str()))
    {
        return Err(format!("state inválido: {bad}"));
    }

    let tz_minutes = match query_param(query, "tz") {
        Some(tz) => tz
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|v| v.abs() <= EPISODE_TZ_MAX_MINUTES)
            .ok_or_else(|| "tz deve ser o deslocamento em minutos (ex.: 180)".to_string())?,
        None => 0,
    };

    let from_date = query_param(query, "from")
        .filter(|s| !s.trim().is_empty())
        .map(|s| parse_episode_day("from", &s))
        .transpose()?;
    let to_date =
        query_param(query, "to").filter(|s| !s.trim().is_empty()).map(|s| parse_episode_day("to", &s)).transpose()?;
    if let (Some(from), Some(to)) = (from_date, to_date) {
        if from > to {
            return Err("from não pode ser posterior a to".to_string());
        }
    }
    let to_ms = match to_date {
        Some(to) => {
            let next = to.next_day().ok_or_else(|| "to inválido: data fora do intervalo".to_string())?;
            Some(episode_day_start_ms(next, tz_minutes))
        }
        None => None,
    };

    let ascending = match query_param(query, "order").as_deref().map(str::trim) {
        None | Some("") | Some("desc") => false,
        Some("asc") => true,
        Some(other) => return Err(format!("order inválido: {other} (use desc ou asc)")),
    };

    let limit = match query_param(query, "limit") {
        Some(raw) => raw
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|l| (1..=EPISODES_MAX_LIMIT).contains(l))
            .ok_or_else(|| format!("limit deve ser um inteiro entre 1 e {EPISODES_MAX_LIMIT}"))?,
        None => EPISODES_PAGE_SIZE,
    };
    let offset = match query_param(query, "offset") {
        Some(raw) => {
            raw.trim().parse::<usize>().map_err(|_| "offset deve ser um inteiro maior ou igual a 0".to_string())?
        }
        None => 0,
    };

    Ok(menvane_store::EpisodeQuery {
        text,
        agents,
        project,
        job_states,
        from_ms: from_date.map(|d| episode_day_start_ms(d, tz_minutes)),
        to_ms,
        ascending,
        offset,
        limit,
    })
}

/// `GET /api/episodes`: filtered, paginated list, newest first.
fn api_episodes(ctx: &Ctx, query: &str) -> Reply {
    let params = match parse_episode_query(query) {
        Ok(p) => p,
        Err(msg) => return Reply::error(400, &msg),
    };
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let page = match store.query_episodes(&params) {
        Ok(p) => p,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let projects: Vec<Value> = store
        .turn_projects()
        .unwrap_or_default()
        .into_iter()
        .map(|(key, name)| json!({ "name": identity::display_name(&key, name.as_deref()), "key": key }))
        .collect();

    let items: Vec<Value> = page
        .items
        .into_iter()
        .map(|turn| {
            json!({
                "id": turn.id,
                "agent": turn.agent,
                "session_id": turn.session_id,
                "project_id": turn.project_id,
                "project_name": project_display(turn.project_id.as_deref(), turn.project_name.as_deref()),
                "started_at_ms": turn.started_at_ms,
                "ended_at_ms": turn.ended_at_ms,
                "title": turn.title,
                "objective": turn.objective,
                "summary": turn.summary,
                "job_state": turn.job_state,
                "job_stage": turn.job_stage,
                "turns_count": turn.turns_count,
            })
        })
        .collect();

    Reply::json(&json!({
        "items": items,
        "total": page.total,
        "offset": params.offset,
        "limit": params.limit,
        "projects": projects
    }))
}

fn api_turn_detail(ctx: &Ctx, id: &str) -> Reply {
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };

    let (turn, events) = match store.turn_individual_with_events(id) {
        Ok(Some(pair)) => pair,
        Ok(None) => return Reply::error(404, "Turno não encontrado"),
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };

    let episode = store.episode(id).ok().flatten();

    Reply::json(&json!({
        "turn": turn,
        "episode": episode,
        "events": enriched_turn_events(&events, None)
    }))
}

/// Extraction data plus the turn reference (turn id, session id) needed to link to the session.
/// Raw events are served by `/api/turns/<id>` and `/api/sessions/<session_id>`.
fn api_episode_detail(ctx: &Ctx, id: &str) -> Reply {
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let turn = match store.turn_header(id) {
        Ok(turn) => turn,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let episode = match store.episode(id) {
        Ok(episode) => episode,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    match (turn, episode) {
        (Some(turn), Some(episode)) => Reply::json(&json!({
            "id": id,
            "session_id": turn.session_id,
            "agent": turn.agent,
            "project_id": turn.project_id,
            "project_name": project_display(turn.project_id.as_deref(), turn.project_name.as_deref()),
            "started_at_ms": turn.started_at_ms,
            "job_state": store.job_state(id).ok().flatten(),
            "job_stage": store.job_stage(id).ok().flatten(),
            "turns_count": store.chain_members(id).map(|members| members.len().max(1)).unwrap_or(1),
            "episode": episode
        })),
        // The turn exists but has no extraction (yet): 404 with a body the UI turns into a friendly message.
        (Some(turn), None) => Reply::json_status(
            404,
            &json!({
                "error": "Este turno não tem episódio extraído",
                "id": id,
                "session_id": turn.session_id,
                "has_turn": true
            }),
        ),
        _ => Reply::error(404, "Episódio não encontrado"),
    }
}

fn api_activity(ctx: &Ctx, query: &str) -> Reply {
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let limit = query_param(query, "limit").and_then(|l| l.parse::<usize>().ok()).unwrap_or(100);
    let only_injected = query_param(query, "only_injected").is_some_and(|v| v == "1" || v == "true");
    match activity::activity(&store, limit, only_injected) {
        Ok(groups) => Reply::json(&groups),
        Err(e) => Reply::error(500, &format!("{e:#}")),
    }
}

fn api_dashboard(ctx: &Ctx) -> Reply {
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let now = menvane_engine::now_ms();
    let (extract_count, extract_age) = store.queue_waiting_extraction(now).unwrap_or((0, None));
    let review_jobs = store.review_jobs().unwrap_or_default();
    let review_count = review_jobs.len();
    let review_age = review_jobs.iter().map(|job| now.saturating_sub(job.updated_at_ms)).max();
    let (error_count, error_age) = store.queue_in_error(now).unwrap_or((0, None));
    let turns_total =
        store.connection().query_row("SELECT count(*) FROM turns", [], |r| r.get::<_, i64>(0)).unwrap_or(0);
    let episodes_total = store.episodes_count().unwrap_or(0);
    let window_ms = 86_400_000i64;
    let since_ms = now.saturating_sub(window_ms);
    let metrics_report =
        store.metrics(Some(since_ms), None).unwrap_or_else(|_| menvane_store::MetricsReport { stages: Vec::new() });
    let stages: Vec<_> = metrics_report
        .stages
        .into_iter()
        .filter(|metric| ["chain", "extract", "index"].contains(&metric.stage.as_str()))
        .collect();
    let deliveries = match activity::summary(&store) {
        Ok(figures) => figures,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };
    let import_st = ctx.import_status.lock().unwrap().clone();
    let percent = if import_st.total > 0 {
        (import_st.done * 100) / import_st.total
    } else if import_st.phase == "concluído" {
        100
    } else {
        0
    };
    Reply::json(&json!({
        "queues": {
            "extraction": { "count": extract_count, "oldest_age_ms": extract_age },
            "review": { "count": review_count, "oldest_age_ms": review_age },
            "error": { "count": error_count, "oldest_age_ms": error_age },
        },
        "totals": {
            "turns": turns_total,
            "episodes": episodes_total
        },
        "deliveries": deliveries,
        "timings": { "window_ms": window_ms, "since_ms": since_ms, "stages": stages },
        "import": { "running": import_st.running, "phase": import_st.phase, "percent": percent }
    }))
}

fn api_pipeline(ctx: &Ctx) -> Reply {
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };

    let raw_jobs = store.list_pipeline_jobs().unwrap_or_default();
    let attempts = store.job_attempts().unwrap_or_default();
    let infra_attempts = store.job_infra_attempts().unwrap_or_default();
    let now = menvane_engine::now_ms();

    let mut ready = 0;
    let mut running = 0;
    let mut paused = 0;
    let mut error = 0;
    let mut review = 0;
    let mut skipped = 0;
    let mut oldest_pending_ms: Option<i64> = None;

    let jobs: Vec<_> = raw_jobs
        .iter()
        .map(|(ep_id, stage, origin, state, err, updated_at)| {
            match state.as_str() {
                "ready" => {
                    ready += 1;
                    oldest_pending_ms = Some(oldest_pending_ms.map_or(*updated_at, |m| m.min(*updated_at)));
                }
                "running" => running += 1,
                "paused" => paused += 1,
                "error" => error += 1,
                "review" => review += 1,
                "skipped" => skipped += 1,
                _ => {}
            }
            json!({
                "turn_id": ep_id,
                "stage": stage,
                "origin": origin,
                "state": state,
                "error": err,
                "attempts": attempts.get(ep_id).copied().unwrap_or(0),
                "max_attempts": ctx.cfg().config.pipeline.max_attempts,
                "infra_attempts": infra_attempts.get(ep_id).copied().unwrap_or(0),
                "max_infra_attempts": ctx.cfg().config.pipeline.max_infra_attempts,
                "updated_at_ms": updated_at,
                "age_ms": now.saturating_sub(*updated_at)
            })
        })
        .collect();

    let delay_ms = oldest_pending_ms.map(|t| now.saturating_sub(t)).unwrap_or(0);
    let import_status = ctx.import_status.lock().unwrap().clone();

    Reply::json(&json!({
        "jobs": jobs,
        "summary": {
            "total": jobs.len(),
            "ready": ready,
            "running": running,
            "paused": paused,
            "error": error,
            "review": review,
            "skipped": skipped,
            "max_attempts": ctx.cfg().config.pipeline.max_attempts,
            "max_infra_attempts": ctx.cfg().config.pipeline.max_infra_attempts,
            "delay_ms": delay_ms
        },
        "import_status": import_status
    }))
}

fn api_pipeline_retry(ctx: &Ctx) -> Reply {
    let mut store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };

    let count = store.retry_failed_jobs().unwrap_or(0);
    Reply::json(&json!({ "ok": true, "retried": count }))
}

fn api_import_start(ctx: &Ctx, body: &Value) -> Reply {
    let mut st = ctx.import_status.lock().unwrap();
    if st.running {
        return Reply::error(409, "Já existe uma importação em andamento");
    }

    let all = body.get("all").and_then(Value::as_bool).unwrap_or(false);
    let since = body.get("since").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let dry_run = body.get("dry_run").and_then(Value::as_bool).unwrap_or(false);
    let project = body
        .get("project")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);

    let default_agents =
        vec!["claude-code".to_string(), "codex".to_string(), "opencode".to_string(), "antigravity".to_string()];
    let selected_agents = if let Some(arr) = body.get("agents").or_else(|| body.get("from")).and_then(Value::as_array) {
        arr.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>()
    } else {
        default_agents
    };

    if selected_agents.is_empty() {
        return Reply::error(400, "Selecione ao menos um agente para importação");
    }

    let opts = crate::import::ImportOpts { all, since, from: selected_agents, project, dry_run };

    if let Err(e) = crate::import::validate_opts(&opts) {
        return Reply::error(400, &format!("{e:#}"));
    }

    *st = ImportStatus {
        running: true,
        dry_run,
        phase: if dry_run { "simulando".to_string() } else { "iniciando".to_string() },
        detail: format!(
            "{} de {} agente(s)…",
            if dry_run { "Simulando histórico" } else { "Iniciando importação" },
            opts.from.len()
        ),
        started_at_ms: menvane_engine::now_ms(),
        total: opts.from.len(),
        ..Default::default()
    };
    drop(st);

    ctx.import_stop.store(false, Ordering::SeqCst);
    let paths = ctx.paths.clone();
    let config = ctx.cfg().config.clone();
    let stop = ctx.import_stop.clone();
    let status_arc = ctx.import_status.clone();

    std::thread::spawn(move || {
        let status_cb = {
            let status_arc = status_arc.clone();
            move |s: &ImportStatus| {
                *status_arc.lock().unwrap() = s.clone();
            }
        };

        let result = crate::import::run_with_progress(&paths, &config, opts, Some(stop), Some(status_cb));
        if let Err(e) = result {
            let mut st = status_arc.lock().unwrap();
            st.running = false;
            st.phase = "erro".to_string();
            st.detail = format!("Erro na importação: {e:#}");
            st.error = Some(format!("{e:#}"));
            st.finished_at_ms = Some(menvane_engine::now_ms());
        }
    });

    Reply::json(&json!({ "ok": true, "started": true }))
}

fn api_import_stop(ctx: &Ctx) -> Reply {
    ctx.import_stop.store(true, Ordering::SeqCst);
    let mut st = ctx.import_status.lock().unwrap();
    if st.running {
        st.phase = "interrompendo".to_string();
        st.detail = "Solicitação de parada enviada…".to_string();
    }
    Reply::json(&json!({ "ok": true, "stopped": true }))
}

fn api_import_status(ctx: &Ctx) -> Reply {
    let st = ctx.import_status.lock().unwrap().clone();
    Reply::json(&json!({
        "ok": true,
        "state": st,
        "running": st.running,
        "dry_run": st.dry_run,
        "phase": st.phase,
        "detail": st.detail,
        "done": st.done,
        "total": st.total,
        "imported": st.imported,
        "already_present": st.already_present,
        "filtered": st.filtered,
        "started_at_ms": st.started_at_ms,
        "finished_at_ms": st.finished_at_ms,
        "error": st.error,
        "agents": st.agents,
        "report": st.report
    }))
}

fn api_integrations(ctx: &Ctx) -> Reply {
    let store = match open_store(ctx) {
        Ok(s) => s,
        Err(e) => return Reply::error(500, &format!("{e:#}")),
    };

    let stats = store.agent_stats().unwrap_or_default();
    let mcp_url = format!("http://127.0.0.1:{}/mcp", ctx.port);
    let adapters = menvane_adapters::all_with_url(&mcp_url);

    let list: Vec<_> = adapters
        .iter()
        .map(|a| {
            let (sessions, last_event) = stats.get(a.name()).cloned().unwrap_or((0, None));
            let (how, events) = describe_adapter(a.as_ref());
            json!({
                "name": a.name(),
                "display": a.display_name(),
                "detected": a.detect(),
                "connected": a.is_connected().unwrap_or(false),
                "mcp_connected": a.mcp_connected().unwrap_or(false),
                "config_path": a.config_path(),
                "sessions": sessions,
                "last_event_ms": last_event,
                "how": how,
                "events": events
            })
        })
        .collect();

    Reply::json(&Value::Array(list))
}

fn api_integration_connect(ctx: &Ctx, body: &Value) -> Reply {
    let agent = match body.get("agent").and_then(Value::as_str) {
        Some(a) => a,
        None => return Reply::error(400, "agent é obrigatório"),
    };
    let force = body.get("force").and_then(Value::as_bool).unwrap_or(false);

    let adapter = match menvane_adapters::by_name(agent) {
        Some(a) => a,
        None => return Reply::error(404, "Agente desconhecido"),
    };

    let binary = match std::env::current_exe() {
        Ok(b) => b,
        Err(e) => return Reply::error(500, &format!("Erro localizando executável: {e:#}")),
    };

    let mcp_url = format!("http://127.0.0.1:{}/mcp", ctx.port);
    let ctx_adapter = ConnectCtx { bin: binary, socket: ctx.paths.socket(), mcp_url };
    match adapter.connect(&ctx_adapter, force) {
        Ok(report) => Reply::json(&json!({ "ok": true, "path": report.path, "notes": report.notes })),
        Err(e) => Reply::error(500, &format!("Erro conectando agente: {e:#}")),
    }
}

fn api_integration_disconnect(_ctx: &Ctx, body: &Value) -> Reply {
    let agent = match body.get("agent").and_then(Value::as_str) {
        Some(a) => a,
        None => return Reply::error(400, "agent é obrigatório"),
    };

    let adapter = match menvane_adapters::by_name(agent) {
        Some(a) => a,
        None => return Reply::error(404, "Agente desconhecido"),
    };

    match adapter.disconnect() {
        Ok(changed) => Reply::json(&json!({ "ok": true, "changed": changed })),
        Err(e) => Reply::error(500, &format!("Erro desconectando agente: {e:#}")),
    }
}

fn last_dimension(ctx: &Ctx) -> Option<Value> {
    let store = open_store(ctx).ok()?;
    let (model, prefix, dimension) = store.last_embedding_info().ok().flatten()?;
    Some(json!({ "model": model, "prefix": prefix, "dimension": dimension }))
}

fn api_models(ctx: &Ctx) -> Reply {
    Reply::json(&json!({
        "embeddings": {
            "base_url": ctx.cfg().config.embeddings.base_url,
            "model": ctx.cfg().config.embeddings.model,
            "timeout_ms": ctx.cfg().config.embeddings.timeout_ms,
            "concurrency": ctx.cfg().config.embeddings.concurrency,
            "last_vector": last_dimension(ctx)
        },
        "chat": {
            "base_url": ctx.cfg().config.chat.base_url,
            "model": ctx.cfg().config.chat.model,
            "timeout_ms": ctx.cfg().config.chat.timeout_ms,
            "concurrency": ctx.cfg().config.chat.concurrency
        },
        "prefixes": {
            "search_result": ctx.cfg().config.embedding_prefixes.search_result,
            "document": ctx.cfg().config.embedding_prefixes.document
        }
    }))
}

fn api_models_check(ctx: &Ctx, body: &Value) -> Reply {
    if let Some(draft) = body.get("draft").filter(|d| d.is_object()) {
        return api_models_check_draft(ctx, body.get("endpoint").and_then(Value::as_str), draft);
    }
    let gw = match &ctx.gateway {
        Some(g) => g.clone(),
        None => {
            match Gateway::new(
                ctx.cfg().config.embeddings.clone(),
                ctx.cfg().config.chat.clone(),
                ctx.cfg().config.embedding_prefixes.clone(),
            ) {
                Ok(g) => Arc::new(g),
                Err(e) => return Reply::error(500, &format!("Gateway indisponível: {e:#}")),
            }
        }
    };
    Reply::json(&json!({
        "embeddings": gw.check_connection(menvane_gateway::Endpoint::Embeddings),
        "chat": gw.check_connection(menvane_gateway::Endpoint::Chat),
        "last_vector": last_dimension(ctx)
    }))
}

fn api_models_check_draft(ctx: &Ctx, endpoint: Option<&str>, draft: &Value) -> Reply {
    let which = match endpoint {
        Some("embeddings") => menvane_gateway::Endpoint::Embeddings,
        Some("chat") => menvane_gateway::Endpoint::Chat,
        _ => return Reply::error(400, "endpoint deve ser embeddings ou chat"),
    };
    let saved = ctx.live.refresh().config.clone();
    let mut model = match which {
        menvane_gateway::Endpoint::Embeddings => saved.embeddings.clone(),
        menvane_gateway::Endpoint::Chat => saved.chat.clone(),
    };
    let text = |key: &str| draft.get(key).and_then(Value::as_str).map(str::trim);
    if let Some(v) = text("base_url") {
        model.base_url = v.to_string();
    }
    if let Some(v) = text("model") {
        model.model = v.to_string();
    }
    if let Some(v) = text("api_key").filter(|k| !k.is_empty()) {
        model.api_key = v.to_string();
    }
    if draft.get("clear_key").and_then(Value::as_bool) == Some(true) && text("api_key").is_none_or(str::is_empty) {
        model.api_key.clear();
    }
    for (key, target) in [("paths", &mut model.paths), ("headers", &mut model.headers)] {
        if let Some(value) = draft.get(key) {
            match serde_json::from_value(value.clone()) {
                Ok(map) => *target = map,
                Err(e) => return Reply::error(422, &format!("{key}: {e}")),
            }
        }
    }
    if let Some(ms) = draft.get("timeout_ms").and_then(Value::as_u64).filter(|ms| *ms > 0) {
        model.timeout_ms = ms.min(10_000);
    } else {
        model.timeout_ms = model.timeout_ms.min(10_000);
    }
    let (embeddings, chat) = match which {
        menvane_gateway::Endpoint::Embeddings => (model, saved.chat.clone()),
        menvane_gateway::Endpoint::Chat => (saved.embeddings.clone(), model),
    };
    let gw = match Gateway::new(embeddings, chat, saved.embedding_prefixes.clone()) {
        Ok(g) => g,
        Err(e) => return Reply::error(422, &format!("{e:#}")),
    };
    let key = if matches!(which, menvane_gateway::Endpoint::Embeddings) { "embeddings" } else { "chat" };
    Reply::json(&json!({ key: gw.check_connection(which) }))
}

fn config_payload(ctx: &Ctx) -> Value {
    let loaded = ctx.live.refresh();
    json!({
        "config": settings::masked(&serde_json::to_value(&loaded.config).unwrap_or_default()),
        "defaults": settings::masked(&settings::defaults_json()),
        "meta": settings::meta(),
    })
}

fn api_config_get(ctx: &Ctx) -> Reply {
    Reply::json(&config_payload(ctx))
}

fn api_config_put_section(ctx: &Ctx, section: &str, body: Value) -> Reply {
    let known = settings::defaults_json();
    if !known.get(section).is_some_and(Value::is_object) {
        return Reply::error(404, "Seção de configuração desconhecida");
    }
    api_config_put(ctx, &json!({ section: body }))
}

fn api_stages(ctx: &Ctx) -> Reply {
    match &ctx.stages {
        Some(stages) => {
            let mut view = stages.to_view();
            // Extraction claims its job inside the engine, so the turn being processed comes from the queue.
            if let Some(extraction) = view.stages.iter_mut().find(|s| s.id == "extract" && s.current.is_none()) {
                extraction.current =
                    open_store(ctx).ok().and_then(|store| store.running_extraction_job().ok().flatten());
            }
            Reply::json(&serde_json::to_value(view).unwrap_or_default())
        }
        None => Reply::json(&json!({
            "available": false,
            "stages": []
        })),
    }
}

fn api_config_put(ctx: &Ctx, patch: &Value) -> Reply {
    match settings::save(&ctx.paths, patch) {
        Ok(saved) => {
            if let Some(stages) = &ctx.stages {
                stages.update_from_config(&saved.config);
            }
            let mut payload = config_payload(ctx);
            payload["ok"] = json!(true);
            payload["changed"] = json!(saved.changed);
            Reply::json(&payload)
        }
        Err(SaveError::Fields(fields)) => {
            Reply::json_status(422, &json!({ "error": "Há valores inválidos", "fields": fields }))
        }
        Err(SaveError::Other(message)) => Reply::error(500, &message),
    }
}

fn api_prompts_list(ctx: &Ctx) -> Reply {
    let loaded = ctx.live.refresh();
    let list: Vec<Value> =
        settings::PROMPT_NAMES.iter().filter_map(|name| settings::prompt_view(&loaded, name)).collect();
    Reply::json(&Value::Array(list))
}

fn prompt_name(name: &str) -> Option<&'static str> {
    settings::PROMPT_NAMES.iter().copied().find(|known| *known == name)
}

fn api_prompt_get(ctx: &Ctx, name: &str) -> Reply {
    let Some(name) = prompt_name(name) else { return Reply::error(404, "Prompt desconhecido") };
    match settings::prompt_view(&ctx.live.refresh(), name) {
        Some(view) => Reply::json(&view),
        None => Reply::error(404, "Prompt desconhecido"),
    }
}

fn api_prompt_put(ctx: &Ctx, name: &str, body: &Value) -> Reply {
    let Some(name) = prompt_name(name) else { return Reply::error(404, "Prompt desconhecido") };
    let Some(content) = body.get("content").and_then(Value::as_str) else {
        return Reply::error(400, "content é obrigatório");
    };
    if let Err(message) = settings::validate_prompt(name, content) {
        return Reply::error(422, &message);
    }
    if let Err(e) = settings::write_prompt(&ctx.paths, name, content) {
        return Reply::error(500, &format!("{e:#}"));
    }
    api_prompt_get(ctx, name)
}

/// Drops the customization so the bundled prompt applies again.
fn api_prompt_reset(ctx: &Ctx, name: &str) -> Reply {
    let Some(name) = prompt_name(name) else { return Reply::error(404, "Prompt desconhecido") };
    if let Err(e) = settings::reset_prompt(&ctx.paths, name) {
        return Reply::error(500, &format!("{e:#}"));
    }
    api_prompt_get(ctx, name)
}

fn describe_adapter(a: &dyn menvane_adapters::Adapter) -> (&'static str, &'static [&'static str]) {
    match a.name() {
        "antigravity" => (
            "Hooks do Antigravity CLI (~/.gemini/config/hooks.json): injeta episódios no SessionStart/PreInvocation e captura no Stop.",
            &["SessionStart", "PreInvocation", "Stop"],
        ),
        "claude-code" => (
            "Hooks do Claude (~/.claude/settings.json): captura no início da sessão, a cada pedido e ao fim da resposta.",
            &["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"],
        ),
        "codex" => (
            "Hooks do Codex (~/.codex/hooks.json): injeta no SessionStart/UserPromptSubmit e captura no Stop.",
            &["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"],
        ),
        "opencode" => (
            "Plugin leve que fala direto com o Menvane, sem abrir processos. O contexto entra junto com a mensagem.",
            &["session.created", "chat.message", "session.idle", "session.deleted"],
        ),
        _ => ("", &[]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_must_be_local_with_port() {
        assert!(request_allowed(Some("127.0.0.1:7710"), None, None, true, 7710));
        assert!(request_allowed(Some("localhost:7710"), None, None, true, 7710));
        assert!(!request_allowed(Some("evil.example:7710"), None, None, true, 7710), "DNS rebinding");
        assert!(!request_allowed(Some("127.0.0.1:9999"), None, None, true, 7710));
        assert!(!request_allowed(None, None, None, true, 7710));
    }

    #[test]
    fn writes_need_json_and_same_origin() {
        let h = Some("127.0.0.1:7710");
        assert!(request_allowed(h, Some("http://127.0.0.1:7710"), Some("application/json"), false, 7710));
        assert!(request_allowed(h, None, Some("application/json; charset=utf-8"), false, 7710));
        assert!(!request_allowed(h, Some("https://evil.example"), Some("application/json"), false, 7710), "CSRF");
        assert!(!request_allowed(h, None, Some("application/x-www-form-urlencoded"), false, 7710), "formulário");
        assert!(!request_allowed(h, None, Some("text/plain"), false, 7710));
        assert!(!request_allowed(h, None, None, false, 7710));
    }

    #[test]
    fn turn_query_defaults_and_validation() {
        let ok = parse_episode_query("").unwrap();
        assert_eq!(ok.limit, EPISODES_PAGE_SIZE);
        assert_eq!(ok.offset, 0);
        assert!(!ok.ascending);
        assert!(ok.text.is_none() && ok.from_ms.is_none() && ok.to_ms.is_none());

        let all = parse_episode_query("agent=all&project=all&q=%20%20").unwrap();
        assert!(all.agents.is_empty() && all.project.is_none() && all.text.is_none());

        let filtered =
            parse_episode_query("q=Registry&agent=codex,claude-code&project=alpha&order=asc&limit=10&offset=20")
                .unwrap();
        assert_eq!(filtered.text.as_deref(), Some("Registry"));
        assert_eq!(filtered.agents, vec!["codex", "claude-code"]);
        assert_eq!(filtered.project.as_deref(), Some("alpha"));
        assert!(filtered.ascending);
        assert_eq!((filtered.limit, filtered.offset), (10, 20));

        // Datas: `to` inclui o dia inteiro; tz segue getTimezoneOffset (UTC-3 = 180).
        let dated = parse_episode_query("from=2026-10-01&to=2026-10-01&tz=180").unwrap();
        let start = dated.from_ms.unwrap();
        assert_eq!(dated.to_ms.unwrap() - start, 86_400_000);
        assert_eq!(start % 1000, 0);
        assert_eq!((start / 1000) % 86_400, 3 * 3600, "meia-noite local (UTC-3) cai às 03:00 UTC");

        assert!(parse_episode_query("limit=0").unwrap_err().contains("limit"));
        assert!(parse_episode_query("limit=201").unwrap_err().contains("limit"));
        assert!(parse_episode_query("limit=abc").unwrap_err().contains("limit"));
        assert!(parse_episode_query("offset=-1").unwrap_err().contains("offset"));
        assert!(parse_episode_query("from=2026-02-30").unwrap_err().contains("from"));
        assert!(parse_episode_query("to=10/10/2026").unwrap_err().contains("to"));
        assert!(parse_episode_query("from=2026-10-09&to=2026-10-01").unwrap_err().contains("posterior"));
        assert!(parse_episode_query("agent=Codex").unwrap_err().contains("agent"));
        assert!(parse_episode_query("order=random").unwrap_err().contains("order"));
        assert!(parse_episode_query("tz=abc").unwrap_err().contains("tz"));
        let long = format!("q={}", "a".repeat(EPISODE_QUERY_MAX_CHARS + 1));
        assert!(parse_episode_query(&long).unwrap_err().contains("q deve"));
    }

    #[test]
    fn decodes_query() {
        assert_eq!(query_param("q=caf%C3%A9+com+leite&x=1", "q").as_deref(), Some("café com leite"));
        assert_eq!(query_param("a=1", "q"), None);
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode_path("session+one"), "session+one");
    }
}
