use menvane::{
    config::AppConfig,
    paths::Paths,
    stages::{StageId, Stages},
    web,
};
use menvane_core::{EventKind, TranscriptEvent, Turn, TurnEnd};
use menvane_gateway::Gateway;
use menvane_store::Store;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration;

struct Fixture {
    _dir: tempfile::TempDir,
    base: String,
    _server: web::ServerHandle,
    client: ureq::Agent,
}

fn fixture_with(config_toml: Option<&str>, stages: Option<Arc<Stages>>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        data_dir: dir.path().join("data"),
        state_dir: dir.path().join("state"),
        config_dir: dir.path().join("config"),
    };
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    if let Some(text) = config_toml {
        std::fs::write(paths.config_file(), text).unwrap();
    }
    let mut config = AppConfig::load(&paths).unwrap();
    config.ui.port = 0;
    let server = web::start(paths.clone(), config, None, stages).unwrap();
    let port = server.port();
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();
    Fixture { _dir: dir, base: format!("http://127.0.0.1:{port}"), _server: server, client }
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
}

#[test]
fn stages_endpoint_returns_unavailable_without_workers() {
    let f = fixture_with(None, None);
    let (status, body) = f.get("/api/stages");
    assert_eq!(status, 200);
    assert_eq!(body["available"], false);
    assert_eq!(body["stages"], json!([]));
}

#[test]
fn stages_endpoint_returns_contract_shape_with_workers() {
    let stages = Arc::new(Stages::new());
    let f = fixture_with(None, Some(stages.clone()));
    let (status, body) = f.get("/api/stages");
    assert_eq!(status, 200);
    assert_eq!(body["available"], true);
    let stages_arr = body["stages"].as_array().expect("stages array");
    assert_eq!(stages_arr.len(), 5);
    let expected_ids = ["capture", "import", "chain", "extract", "index"];
    for (i, &expected_id) in expected_ids.iter().enumerate() {
        let s = &stages_arr[i];
        assert_eq!(s["id"], expected_id);
        assert_eq!(s["enabled"], true);
        assert_eq!(s["active"], false);
        assert!(s["current"].is_null());
        assert!(s["last_run_ms"].is_null());
    }
}

#[test]
fn saving_config_updates_live_switches() {
    let stages = Arc::new(Stages::new());
    let f = fixture_with(None, Some(stages.clone()));

    // Disable extraction via PUT /api/config
    let (status, body) = f.put("/api/config", json!({ "extraction": { "enabled": false } }));
    assert_eq!(status, 200, "{body}");
    assert!(!stages.is_effective_enabled(StageId::Extract));
    assert!(stages.pipeline.is_enabled());

    // Verify GET /api/stages reflects extraction disabled
    let (_, stages_body) = f.get("/api/stages");
    let ext = stages_body["stages"].as_array().unwrap().iter().find(|s| s["id"] == "extract").unwrap();
    assert_eq!(ext["enabled"], false);

    // Disable master switch via PUT /api/config/pipeline
    let (status, body) = f.put("/api/config/pipeline", json!({ "enabled": false }));
    assert_eq!(status, 200, "{body}");
    assert!(!stages.pipeline.is_enabled());
    for &id in &[StageId::Chain, StageId::Extract, StageId::Index] {
        assert!(!stages.is_effective_enabled(id));
    }

    let (_, stages_body) = f.get("/api/stages");
    for s in stages_body["stages"].as_array().unwrap().iter().filter(|s| s["id"] != "capture" && s["id"] != "import") {
        assert_eq!(s["enabled"], false, "stage {} should be disabled", s["id"]);
    }

    // Re-enable master switch via PUT /api/config/pipeline
    let (status, body) = f.put("/api/config/pipeline", json!({ "enabled": true }));
    assert_eq!(status, 200, "{body}");
    assert!(stages.pipeline.is_enabled());
    assert!(!stages.is_effective_enabled(StageId::Extract)); // still individually disabled
}

struct TestEpisodeGateway;
impl menvane_gateway::Transport for TestEpisodeGateway {
    fn get(&self, _: &menvane_gateway::ModelConfig, _: &str) -> anyhow::Result<serde_json::Value> {
        Ok(serde_json::json!({"data":[{"id":"fake"}]}))
    }
    fn post(
        &self,
        _: &menvane_gateway::ModelConfig,
        path: &str,
        _: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        if path == "embeddings" {
            Ok(serde_json::json!({"data":[{"embedding":[0.1,0.2]}]}))
        } else {
            Ok(serde_json::json!({
                "choices": [{
                    "message": {
                        "content": "---\ntitle: Task completed\nobjective: Configure service\nsummary: Completed.\n---\n## Details\nDone.\n"
                    }
                }]
            }))
        }
    }
}

#[test]
fn disabled_stage_does_not_take_work_and_resumes_when_reenabled() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths {
        data_dir: temp.path().join("data"),
        config_dir: temp.path().join("config"),
        state_dir: temp.path().join("state"),
    };
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let db = paths.data_dir.join("events.db");
    let mut store = Store::open(&db).unwrap();
    let event = |source_key: &str, kind: EventKind, content: &str| TranscriptEvent {
        source_key: source_key.into(),
        agent: "test".into(),
        session_id: "sess1".into(),
        parent_session_id: None,
        project_id: None,
        project_name: None,
        cwd: None,
        machine: "m".into(),
        occurred_at_ms: 1,
        kind,
        content: content.into(),
        tool_call_id: None,
    };
    store
        .append(&[
            event("turn1", EventKind::UserInput, "run task"),
            event("turn1-call", EventKind::ToolCall, "Bash {\"command\":\"make\"}"),
            event("turn1-reply", EventKind::Response, "Task done."),
        ])
        .unwrap();
    store
        .replace_turns(&[Turn {
            id: "turn1".into(),
            agent: "test".into(),
            session_id: "sess1".into(),
            project_id: None,
            project_name: None,
            machine: "m".into(),
            started_at_ms: 1,
            ended_at_ms: 2,
            end: TurnEnd::SessionEnd,
            event_source_keys: vec!["turn1".into(), "turn1-call".into(), "turn1-reply".into()],
        }])
        .unwrap();
    store.enqueue_turns("live", 10).unwrap();
    drop(store);

    let mut config = AppConfig::default();
    config.extraction.enabled = false; // Initially disabled
    config.pipeline.poll_interval_ms = 10;
    config.chat.base_url = "http://fake".into();
    config.chat.model = "fake".into();
    config.embeddings.base_url = "http://fake".into();
    config.embeddings.model = "fake".into();

    let gateway = Arc::new(
        Gateway::with_transport(
            config.embeddings.clone(),
            config.chat.clone(),
            config.embedding_prefixes.clone(),
            Arc::new(TestEpisodeGateway),
        )
        .unwrap(),
    );

    let stages = Arc::new(Stages::from_config(&config));
    let stop = Arc::new(AtomicBool::new(false));
    let handles = menvane::pipeline::start(
        paths.clone(),
        Arc::new(menvane::live::LiveConfig::with(&paths, menvane::settings::Loaded::from_config(config.clone()))),
        stop.clone(),
        gateway,
        stages.clone(),
    )
    .unwrap();

    // While extraction is disabled, sleep a bit and verify no episode is extracted
    std::thread::sleep(Duration::from_millis(100));
    {
        let store = Store::open(&db).unwrap();
        assert!(
            store.episode("turn1").unwrap().is_none(),
            "episode should not be extracted while extraction is disabled"
        );
    }

    // Now re-enable extraction live
    stages.set_extraction_enabled(true);
    assert!(stages.is_effective_enabled(StageId::Extract));

    // Wait for the worker to process the turn
    let mut extracted = false;
    for _ in 0..200 {
        let store = Store::open(&db).unwrap();
        if store.episode("turn1").unwrap().is_some() {
            extracted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for handle in handles {
        handle.join().unwrap();
    }

    assert!(extracted, "turn should have been extracted after re-enabling extraction stage");
}
