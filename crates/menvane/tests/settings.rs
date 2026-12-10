use menvane::config::AppConfig;
use menvane::paths::Paths;
use menvane::web;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

struct Fixture {
    _dir: tempfile::TempDir,
    paths: Paths,
    base: String,
    port: u16,
    _server: web::ServerHandle,
    client: ureq::Agent,
}

fn fixture_with(stored: Option<Value>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    if let Some(patch) = stored {
        assert!(menvane::settings::save(&paths, &patch).is_ok(), "seed {patch}");
    }
    let mut config = AppConfig::load(&paths).unwrap();
    config.ui.port = 0;
    let server = web::start(paths.clone(), config, None, None).unwrap();
    let port = server.port();
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();
    Fixture { _dir: dir, paths, base: format!("http://127.0.0.1:{port}"), port, _server: server, client }
}

impl Fixture {
    fn get(&self, path: &str) -> (u16, Value) {
        let mut r = self.client.get(&format!("{}{path}", self.base)).call().unwrap();
        let status = r.status().as_u16();
        (status, r.body_mut().read_json().unwrap_or(Value::Null))
    }
    fn put(&self, path: &str, body: Value) -> (u16, Value) {
        let mut r = self
            .client
            .put(&format!("{}{path}", self.base))
            .header("Content-Type", "application/json")
            .send_json(body)
            .unwrap();
        let status = r.status().as_u16();
        (status, r.body_mut().read_json().unwrap_or(Value::Null))
    }
    fn delete(&self, path: &str) -> (u16, Value) {
        let mut r = self
            .client
            .delete(&format!("{}{path}", self.base))
            .header("Content-Type", "application/json")
            .call()
            .unwrap();
        let status = r.status().as_u16();
        (status, r.body_mut().read_json().unwrap_or(Value::Null))
    }
    /// What the database keeps: one `path = json` line per setting that differs from the defaults.
    fn file(&self) -> String {
        let store = menvane_store::Store::open(&self.paths.db()).unwrap();
        let snapshot = store.config_snapshot().unwrap();
        snapshot.settings.iter().map(|(path, value)| format!("{path} = {value}\n")).collect()
    }
    /// Writes a raw stored value, bypassing validation, as an older or hand-edited store could hold.
    fn store_raw(&self, path: &str, value: Option<&str>) {
        let mut store = menvane_store::Store::open(&self.paths.db()).unwrap();
        let mut write = menvane_store::ConfigWrite::default();
        match value {
            Some(value) => write.set.push((path.into(), value.into())),
            None => write.unset.push(path.into()),
        }
        store.write_config(&write).unwrap();
    }
}

#[test]
fn get_masks_api_keys_and_describes_fields() {
    let f = fixture_with(Some(
        json!({"chat": {"base_url": "http://127.0.0.1:1", "model": "m", "api_key": "SECRET-KEY-123"}}),
    ));
    let (status, body) = f.get("/api/config");
    assert_eq!(status, 200);
    let text = body.to_string();
    assert!(!text.contains("SECRET-KEY-123"), "the key must never be returned");
    assert!(body["config"]["chat"].get("api_key").is_none());
    assert_eq!(body["config"]["chat"]["has_key"], true);
    assert_eq!(body["config"]["embeddings"]["has_key"], false);
    assert_eq!(body["defaults"]["delivery"]["token_budget"], 4000);
    assert_eq!(body["meta"]["delivery.token_budget"]["min"], 1.0);
    assert_eq!(body["defaults"]["pipeline"]["max_infra_attempts"], 12);
    assert_eq!(body["meta"]["pipeline.max_infra_attempts"]["min"], 1.0);
    // A save response is masked too.
    let (status, saved) = f.put("/api/config/chat", json!({"model": "m2"}));
    assert_eq!(status, 200, "{saved}");
    assert!(!saved.to_string().contains("SECRET-KEY-123"));
    assert!(f.file().contains("chat.api_key = \"SECRET-KEY-123\""), "an empty/absent key keeps the stored one");
}

#[test]
fn config_has_no_memory_section_or_removed_delivery_keys() {
    let f = fixture_with(None);
    let (status, body) = f.get("/api/config");
    assert_eq!(status, 200);
    assert!(body["config"].get("memory").is_none() && body["defaults"].get("memory").is_none());
    for key in ["memory_limit", "min_similarity", "objective_weight", "episodes_per_memory"] {
        assert!(body["config"]["delivery"].get(key).is_none(), "{key}");
        assert!(body["meta"].get(format!("delivery.{key}")).is_none(), "{key}");
    }
    assert_eq!(body["config"]["delivery"]["episode_index_limit"], 10);
    assert!(body["meta"].get("embedding_prefixes.fact_checking").is_none());
    assert!(body["meta"].get("pipeline.queue_capacity").is_none(), "nothing reads a queue capacity");
}

#[test]
fn put_persists_only_changed_keys_and_reloads_identically() {
    let f = fixture_with(None);
    let (status, body) = f.put(
        "/api/config",
        json!({
            "delivery": {"episode_index_limit": 7, "token_budget": 3000},
            "ui": {"port": 7789},
        }),
    );
    assert_eq!(status, 200, "{body}");
    let text = f.file();
    assert!(
        text.contains("delivery.episode_index_limit = 7")
            && text.contains("delivery.token_budget = 3000")
            && text.contains("ui.port = 7789"),
        "{text}"
    );
    assert!(!text.contains("token_chars"), "unchanged keys must not be written: {text}");
    assert!(!text.contains("daemon."), "{text}");
    let loaded = AppConfig::load(&f.paths).unwrap();
    assert_eq!(loaded.delivery.episode_index_limit, 7);
    assert_eq!(loaded.delivery.token_budget, 3000);
    assert_eq!(body["config"]["delivery"]["episode_index_limit"], 7);
    assert_eq!(body["changed"].as_array().unwrap().len(), 3);

    // Lists and extra_body round-trip.
    let (status, body) = f.put(
        "/api/config",
        json!({"capture": {"ignore_paths": ["/tmp/x", "*/secret/*"]}, "chat": {"base_url": "http://127.0.0.1:9", "model": "m", "extra_body": {"temperature": 0.25, "chat_template_kwargs": {"enable_thinking": false}}}}),
    );
    assert_eq!(status, 200, "{body}");
    let loaded = AppConfig::load(&f.paths).unwrap();
    assert_eq!(loaded.capture.ignore_paths, vec!["/tmp/x", "*/secret/*"]);
    assert_eq!(loaded.chat.extra_body["chat_template_kwargs"]["enable_thinking"], false);

    // Custom paths and headers are stored as whole objects, like extra_body.
    let (status, body) = f.put(
        "/api/config/chat",
        json!({"paths": {"chat": "/openai/deployments/{model}/chat/completions?api-version=2024-10-21", "models": ""}, "headers": {"api-key": "{api_key}"}}),
    );
    assert_eq!(status, 200, "{body}");
    let loaded = AppConfig::load(&f.paths).unwrap();
    assert_eq!(loaded.chat.paths["models"], "");
    assert_eq!(loaded.chat.headers["api-key"], "{api_key}");
    assert!(f.file().contains("chat.paths = "), "{}", f.file());
    assert_eq!(f.put("/api/config/chat", json!({"paths": null, "headers": null})).0, 200);
    assert!(AppConfig::load(&f.paths).unwrap().chat.paths.is_empty());
}

#[test]
fn invalid_values_are_rejected_with_field_errors_and_file_untouched() {
    let f = fixture_with(Some(json!({"delivery": {"token_budget": 3000}})));
    let before = f.file();
    let cases = [
        (json!({"delivery": {"episode_index_limit": 0}}), "delivery.episode_index_limit"),
        (json!({"delivery": {"token_budget": "many"}}), "delivery.token_budget"),
        (json!({"delivery": {"token_budget": -2}}), "delivery.token_budget"),
        (json!({"delivery": {"nope": 1}}), "delivery.nope"),
        (json!({"nope": {"x": 1}}), "nope"),
        (json!({"pipeline": {"concurrency": 500}}), "pipeline.concurrency"),
        (json!({"pipeline": {"max_infra_attempts": 0}}), "pipeline.max_infra_attempts"),
        (json!({"chat": {"base_url": "ftp://x", "model": "m"}}), "chat.base_url"),
        (json!({"chat": {"extra_body": {"model": "x"}}}), "chat.extra_body"),
        (json!({"chat": {"paths": {"embeddings": "/x"}}}), "chat.paths"),
        (json!({"embeddings": {"paths": {"embeddings": "v1/x"}}}), "embeddings.paths"),
        (json!({"chat": {"headers": {"Bad Name": "x"}}}), "chat.headers"),
        (json!({"chat": {"headers": {"X-Ok": 1}}}), "chat.headers"),
        (json!({"chat": {"response_format": "xml"}}), "chat.response_format"),
        (json!({"capture": {"redact_patterns": ["("]}}), "capture.redact_patterns"),
        (json!({"embedding_prefixes": {"document": "no placeholders"}}), "embedding_prefixes.document"),
        (json!({"ui": {"port": 70000}}), "ui.port"),
        (json!({"recall": {"candidates": 0}}), "recall.candidates"),
        (json!({"delivery": {"related_limit": 0}}), "delivery.related_limit"),
        (json!({"delivery": {"related_threshold": 1.5}}), "delivery.related_threshold"),
    ];
    for (patch, field) in cases {
        let (status, body) = f.put("/api/config", patch.clone());
        assert_eq!(status, 422, "{patch} -> {body}");
        assert!(body["fields"][field].is_string(), "{patch}: expected error on {field}, got {body}");
        assert_eq!(f.file(), before, "file must stay untouched after {patch}");
    }
    // Unknown section route.
    let (status, _) = f.put("/api/config/nope", json!({}));
    assert_eq!(status, 404);
    // Several errors are reported together.
    let (_, body) = f.put("/api/config", json!({"delivery": {"episode_index_limit": 0, "token_budget": 0}}));
    assert!(
        body["fields"]["delivery.episode_index_limit"].is_string()
            && body["fields"]["delivery.token_budget"].is_string(),
        "{body}"
    );
}

#[test]
fn null_resets_a_key_to_default_and_removes_it_from_the_file() {
    let f = fixture_with(Some(json!({
        "delivery": {"episode_index_limit": 9, "token_budget": 900},
        "chat": {"base_url": "http://127.0.0.1:1", "model": "m", "api_key": "K"}
    })));
    let (status, body) = f.put("/api/config/delivery", json!({"episode_index_limit": null}));
    assert_eq!(status, 200, "{body}");
    let text = f.file();
    assert!(!text.contains("episode_index_limit"), "{text}");
    assert!(text.contains("delivery.token_budget = 900"));
    assert_eq!(body["config"]["delivery"]["episode_index_limit"], 10);
    let (status, body) = f.put("/api/config/chat", json!({"api_key": null}));
    assert_eq!(status, 200, "{body}");
    assert!(!f.file().contains("api_key"));
    assert_eq!(body["config"]["chat"]["has_key"], false);
    // Resetting every key leaves an empty file.
    let (status, _) = f.put("/api/config/delivery", json!({"token_budget": null}));
    assert_eq!(status, 200);
    assert!(!f.file().contains("delivery."));
}

#[test]
fn prompts_get_put_reset_and_reject_traversal() {
    let f = fixture_with(None);
    let (status, list) = f.get("/api/prompts");
    assert_eq!(status, 200);
    let items = list.as_array().unwrap();
    assert_eq!(items.len(), 4);
    let names: Vec<_> = items.iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["chain", "extraction", "delivery_episodes", "delivery_related"]);
    let (status, p) = f.get("/api/prompts/extraction");
    assert_eq!(status, 200);
    assert_eq!(p["customized"], false);
    assert_eq!(p["content"], p["default"]);
    assert!(p["content"].as_str().unwrap().len() > 10);
    let bundled = p["default"].as_str().unwrap().to_string();

    let (status, p) = f.put("/api/prompts/extraction", json!({"content": "custom extraction prompt"}));
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["customized"], true);
    assert_eq!(p["content"], "custom extraction prompt");
    assert_eq!(p["default"], bundled);
    let loaded = menvane::settings::load(&f.paths).unwrap();
    assert_eq!(loaded.prompt("extraction").unwrap(), "custom extraction prompt");

    // Back to the bundled text, by saving it or by resetting.
    assert_eq!(f.put("/api/prompts/extraction", json!({"content": bundled})).1["customized"], false);
    f.put("/api/prompts/extraction", json!({"content": "custom again"}));
    let (status, p) = f.delete("/api/prompts/extraction");
    assert_eq!(status, 200, "{p}");
    assert_eq!(p["customized"], false);
    assert_eq!(p["content"], bundled);

    // Validation.
    assert_eq!(f.put("/api/prompts/extraction", json!({"content": "   "})).0, 422);
    assert_eq!(f.put("/api/prompts/delivery_episodes", json!({"content": "no marker"})).0, 422);
    assert_eq!(f.put("/api/prompts/delivery_episodes", json!({"content": "<menvane-episodes>\n{content}"})).0, 422);
    assert_eq!(f.put("/api/prompts/extraction", json!({})).0, 400);
    let ok = "<menvane-episodes>\n{content}\n</menvane-episodes>";
    assert_eq!(f.put("/api/prompts/delivery_episodes", json!({"content": ok})).0, 200);

    // Allowlist and traversal.
    for name in
        ["unknown", "..", "../config", "..%2Fconfig", "extraction/../../x", "%2e%2e%2fsecret", "extraction.md", ""]
    {
        let path = format!("/api/prompts/{name}");
        assert!(matches!(f.get(&path).0, 404), "GET {name}");
        assert_eq!(f.put(&path, json!({"content": "x"})).0, 404, "PUT {name}");
        assert_eq!(f.delete(&path).0, 404, "DELETE {name}");
    }
}

#[test]
fn chain_prompt_is_editable() {
    let fixture = fixture_with(None);
    assert_eq!(fixture.get("/api/prompts/chain").1["customized"], false);
    assert_eq!(fixture.put("/api/prompts/chain", json!({"content": "Julgue a continuação."})).0, 200);
    assert_eq!(fixture.get("/api/prompts/chain").1["content"], "Julgue a continuação.");
}

#[test]
fn saved_changes_reach_a_running_live_config_without_restart() {
    let f = fixture_with(None);
    let live = menvane::live::LiveConfig::new(&f.paths).unwrap();
    assert_eq!(live.current().config.delivery.episode_index_limit, 10);
    assert_eq!(f.put("/api/config/delivery", json!({"episode_index_limit": 8})).0, 200);
    assert_eq!(live.refresh().config.delivery.episode_index_limit, 8);
    f.put("/api/prompts/chain", json!({"content": "novo prompt"}));
    assert_eq!(live.refresh().prompt("chain").unwrap(), "novo prompt");
    // A stored value that no longer validates is ignored; the last good configuration keeps running.
    f.store_raw("delivery.episode_index_limit", Some("0"));
    assert_eq!(live.refresh().config.delivery.episode_index_limit, 8);
}

#[test]
fn new_routes_keep_host_origin_and_content_type_protection() {
    let f = fixture_with(None);
    let port = f.port;
    let before = f.file();
    for path in ["/api/config", "/api/prompts", "/api/prompts/extraction"] {
        let r = f.client.get(&format!("{}{path}", f.base)).header("Host", "evil.example:80").call().unwrap();
        assert_eq!(r.status().as_u16(), 403, "{path} DNS rebinding");
    }
    let put = |headers: &[(&str, &str)], path: &str| {
        let mut req = f.client.put(&format!("{}{path}", f.base));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req.send(r#"{"delivery":{"episode_index_limit":9}}"#).unwrap().status().as_u16()
    };
    assert_eq!(put(&[("Content-Type", "application/json"), ("Origin", "http://evil.example")], "/api/config"), 403);
    assert_eq!(put(&[("Content-Type", "text/plain")], "/api/config"), 403);
    assert_eq!(put(&[("Content-Type", "application/x-www-form-urlencoded")], "/api/config/delivery"), 403);
    assert_eq!(put(&[("Content-Type", "application/json"), ("Host", "evil.example:80")], "/api/config"), 403);
    assert_eq!(put(&[("Content-Type", "text/plain")], "/api/prompts/extraction"), 403);
    let same = format!("http://127.0.0.1:{port}");
    assert_eq!(put(&[("Content-Type", "application/json"), ("Origin", same.as_str())], "/api/config"), 200);
    let r = f
        .client
        .delete(&format!("{}/api/prompts/extraction", f.base))
        .header("Origin", "http://evil.example")
        .header("Content-Type", "application/json")
        .call()
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
    assert_ne!(f.file(), before, "only the allowed same-origin save changed the file");
    assert!(f.file().contains("delivery.episode_index_limit = 9"));
}

fn recording_server() -> (String, Arc<Mutex<Vec<String>>>, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log: Arc<Mutex<Vec<String>>> = Default::default();
    let stop = Arc::new(AtomicBool::new(false));
    let (l, s) = (log.clone(), stop.clone());
    std::thread::spawn(move || {
        while !s.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    let mut first = true;
                    let mut length = 0usize;
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        if first {
                            l.lock().unwrap().push(line.trim().to_string());
                            first = false;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                        line.clear();
                    }
                    let mut body = vec![0; length];
                    let _ = reader.read_exact(&mut body);
                    let content = r#"{"data":[{"id":"the-model"}]}"#;
                    let _ = stream.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{content}",
                            content.len()
                        )
                        .as_bytes(),
                    );
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    });
    (url, log, stop)
}

#[test]
fn settings_and_connection_check_never_run_inference() {
    let (url, log, stop) = recording_server();
    let f = fixture_with(None);
    // Configure both endpoints through the API, then exercise every settings route.
    let (status, body) = f.put(
        "/api/config",
        json!({"embeddings": {"base_url": url, "model": "the-model"}, "chat": {"base_url": url, "model": "the-model", "api_key": "K-SECRET"}}),
    );
    assert_eq!(status, 200, "{body}");
    f.get("/api/config");
    f.get("/api/prompts");
    f.put("/api/prompts/chain", json!({"content": "x"}));
    assert_eq!(f.delete("/api/prompts/chain").0, 200);
    f.put("/api/config/delivery", json!({"episode_index_limit": 4}));
    assert!(
        log.lock().unwrap().is_empty(),
        "saving settings must not call any model endpoint: {:?}",
        log.lock().unwrap()
    );

    // The draft check lists models only.
    for endpoint in ["embeddings", "chat"] {
        let (status, body) = {
            let mut r = f
                .client
                .post(&format!("{}/api/models/check", f.base))
                .header("Content-Type", "application/json")
                .send_json(
                    json!({"endpoint": endpoint, "draft": {"base_url": url, "model": "the-model", "api_key": ""}}),
                )
                .unwrap();
            (r.status().as_u16(), r.body_mut().read_json::<Value>().unwrap())
        };
        assert_eq!(status, 200, "{body}");
        assert_eq!(body[endpoint]["reachable"], true);
        assert_eq!(body[endpoint]["model_listed"], true);
        assert!(!body.to_string().contains("K-SECRET"));
    }
    let requests = log.lock().unwrap().clone();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests.iter().all(|r| r.starts_with("GET /v1/models")), "{requests:?}");
    // The draft's custom paths reach the check; an empty models path turns it off.
    let check = |draft: Value| -> Value {
        let mut r = f
            .client
            .post(&format!("{}/api/models/check", f.base))
            .header("Content-Type", "application/json")
            .send_json(json!({"endpoint": "chat", "draft": draft}))
            .unwrap();
        r.body_mut().read_json::<Value>().unwrap()
    };
    let body = check(json!({"base_url": url, "model": "the-model", "paths": {"models": "/gw/{model}/models?v=2"}}));
    assert_eq!(body["chat"]["reachable"], true, "{body}");
    assert_eq!(log.lock().unwrap().last().unwrap(), "GET /gw/the-model/models?v=2 HTTP/1.1");
    let body = check(json!({"base_url": url, "model": "the-model", "paths": {"models": ""}}));
    assert!(body["chat"]["error"].as_str().unwrap().contains("paths.models"), "{body}");
    assert_eq!(log.lock().unwrap().len(), 3);
    // Bad endpoint name.
    let r = f
        .client
        .post(&format!("{}/api/models/check", f.base))
        .header("Content-Type", "application/json")
        .send_json(json!({"endpoint": "nope", "draft": {}}))
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    stop.store(true, Ordering::Relaxed);
}

#[test]
fn ui_exposes_every_setting_and_menu_has_one_entry() {
    let js = include_str!("../ui/app.js");
    let html = include_str!("../ui/index.html");
    let f = fixture_with(None);
    let (_, body) = f.get("/api/config");
    let skipped = ["embeddings.api_key", "chat.api_key"];
    for path in body["meta"].as_object().unwrap().keys() {
        // Prompt files are edited separately.
        if skipped.contains(&path.as_str()) || path.ends_with("prompt_file") || path.ends_with("_template_file") {
            continue;
        }
        assert!(
            js.contains(&format!("'{path}'")) || js.contains(&format!("`{path}`")) || js.contains(path.as_str()),
            "tela sem controle para {path}"
        );
    }
    // Per-endpoint fields are built from templates; check their template names exist.
    for key in ["base_url", "model", "timeout_ms", "concurrency", "retries", "retry_delay_ms"] {
        assert!(js.contains(&format!("`${{ep}}.{key}`")), "{key}");
    }
    assert!(html.contains("data-route=\"settings\""));
    assert!(html.contains("#/settings/models"));
    assert!(js.contains("['models', 'Modelos']") && js.contains("['agents', 'Agentes']"));
    assert!(!js.contains("class ModelsPage") && !js.contains("class IntegrationsPage"));
}

/// The settings tabs of app.js: `[(tab id, [setting paths])]` in tab order, computed by the page's own code.
fn settings_tabs(meta: &Value) -> Vec<(String, Vec<String>)> {
    const SCRIPT: &str = r#"
const fs = require('fs');
const source = fs.readFileSync(process.argv[1], 'utf8');
const block = /\/\/ BEGIN settings-tabs\n([\s\S]*?)\/\/ END settings-tabs/.exec(source)[1];
const meta = JSON.parse(fs.readFileSync(0, 'utf8'));
const { CFG_SECTIONS, settingsSectionPaths } = new Function(`${block}\nreturn { CFG_SECTIONS, settingsSectionPaths };`)();
console.log(JSON.stringify(CFG_SECTIONS.map(([id]) => [id, settingsSectionPaths(id, meta)])));
"#;
    let app_js = concat!(env!("CARGO_MANIFEST_DIR"), "/ui/app.js");
    let mut child = std::process::Command::new("node")
        .arg("-e")
        .arg(SCRIPT)
        .arg(app_js)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("node is needed to run the settings tab definitions of app.js");
    child.stdin.take().unwrap().write_all(meta.to_string().as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn settings_tabs_are_the_planned_layout_and_show_exactly_the_config_keys() {
    let f = fixture_with(None);
    let (_, body) = f.get("/api/config");
    let tabs = settings_tabs(&body["meta"]);
    let ids: Vec<&str> = tabs.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        ids,
        ["models", "agents", "pipeline", "extraction", "recall", "delivery", "prompts", "interface", "import"]
    );

    let mut on_screen: BTreeMap<&str, &str> = BTreeMap::new();
    for (tab, paths) in &tabs {
        for path in paths {
            if let Some(other) = on_screen.insert(path, tab) {
                panic!("{path} is on tabs {other} and {tab}");
            }
        }
    }
    let config_keys: BTreeSet<&str> = body["meta"].as_object().unwrap().keys().map(String::as_str).collect();
    let shown: BTreeSet<&str> = on_screen.keys().copied().collect();
    let orphans: Vec<&&str> = shown.difference(&config_keys).collect();
    assert!(orphans.is_empty(), "tabs show keys the config does not have: {orphans:?}");
    let unshown: Vec<&&str> = config_keys.difference(&shown).collect();
    assert!(unshown.is_empty(), "config keys without a screen: {unshown:?}");
}

#[test]
fn chat_response_format_is_exposed_saved_and_listed_in_the_ui() {
    let f = fixture_with(None);
    let (_, body) = f.get("/api/config");
    let meta = &body["meta"]["chat.response_format"];
    assert_eq!(meta["kind"], "string");
    assert_eq!(meta["choices"], json!(["json_schema", "json_object"]));
    assert_eq!(body["config"]["chat"]["response_format"], "json_schema");
    assert_eq!(body["defaults"]["chat"]["response_format"], "json_schema");
    assert!(body["meta"].get("embeddings.response_format").is_none());
    let (status, body) = f.put("/api/config", json!({"chat": {"response_format": "json_object"}}));
    assert_eq!(status, 200, "{body}");
    assert!(f.file().contains("chat.response_format = \"json_object\""), "{}", f.file());
    assert_eq!(AppConfig::load(&f.paths).unwrap().chat.response_format.as_deref(), Some("json_object"));
    assert!(include_str!("../ui/app.js").contains("this.selectControl('chat.response_format')"));
}

#[test]
fn recall_and_related_settings_round_trip_through_api_config() {
    let f = fixture_with(None);
    let (_, body) = f.get("/api/config");
    assert_eq!(body["defaults"]["recall"]["candidates"], 50);
    assert_eq!(body["defaults"]["delivery"]["related_threshold"], 0.81);
    assert_eq!(body["defaults"]["delivery"]["related_limit"], 3);
    assert_eq!(body["defaults"]["delivery"]["related_enabled"], true);
    assert_eq!(body["meta"]["delivery.related_threshold"]["min"], 0.0);
    assert_eq!(body["meta"]["delivery.related_threshold"]["max"], 1.0);
    assert_eq!(body["meta"]["recall.project_boost"]["kind"], "float");
    assert_eq!(body["meta"]["recall.rrf_k"]["kind"], "int");

    let (status, saved) = f.put(
        "/api/config",
        json!({"recall": {"candidates": 20}, "delivery": {"related_enabled": false, "related_limit": 2, "related_threshold": 0.9}}),
    );
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["config"]["recall"]["candidates"], 20);
    assert_eq!(saved["config"]["delivery"]["related_threshold"], 0.9);
    let file = f.file();
    for line in [
        "recall.candidates = 20",
        "delivery.related_enabled = false",
        "delivery.related_limit = 2",
        "delivery.related_threshold = 0.9",
    ] {
        assert!(file.contains(line), "{file}");
    }
    let (_, again) = f.get("/api/config");
    assert_eq!(again["config"]["recall"]["candidates"], 20);
    assert_eq!(again["config"]["delivery"]["related_limit"], 2);
}

#[test]
fn delivery_related_prompt_is_listed_and_must_keep_its_tags() {
    let f = fixture_with(None);
    let (_, list) = f.get("/api/prompts");
    assert!(list.as_array().unwrap().iter().any(|p| p["name"] == "delivery_related"));
    let (status, p) = f.get("/api/prompts/delivery_related");
    assert_eq!(status, 200);
    assert_eq!(p["requires"], json!(["{content}", "<menvane-related-episodes>", "</menvane-related-episodes>"]));
    assert!(p["default"].as_str().unwrap().contains("<menvane-related-episodes>"));
    assert_eq!(
        f.put("/api/prompts/delivery_related", json!({"content": "<menvane-related-episodes>\n{content}"})).0,
        422
    );
    let ok = "<menvane-related-episodes>\n{content}\n</menvane-related-episodes>";
    assert_eq!(f.put("/api/prompts/delivery_related", json!({"content": ok})).0, 200);
}
