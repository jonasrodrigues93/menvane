use menvane::{config::AppConfig, live::LiveConfig, paths::Paths, settings::Loaded, stages::Stages};
use menvane_gateway::Gateway;
use std::sync::{Arc, atomic::AtomicBool};

fn live(paths: &Paths, config: AppConfig) -> Arc<LiveConfig> {
    Arc::new(LiveConfig::with(paths, Loaded::from_config(config)))
}

#[test]
fn disabled_pipeline_spawns_workers_that_idle_without_taking_work() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths {
        data_dir: temp.path().join("data"),
        config_dir: temp.path().join("config"),
        state_dir: temp.path().join("state"),
    };
    let mut config = AppConfig::default();
    config.pipeline.enabled = false;
    config.validate().unwrap();
    let gateway = Arc::new(
        Gateway::new(config.embeddings.clone(), config.chat.clone(), config.embedding_prefixes.clone()).unwrap(),
    );
    let stages = Arc::new(Stages::from_config(&config));
    let stop = Arc::new(AtomicBool::new(false));
    let handles = menvane::pipeline::start(paths.clone(), live(&paths, config), stop.clone(), gateway, stages).unwrap();
    // The extraction pool supervisor is always spawned.
    assert_eq!(handles.len(), 1);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for handle in handles {
        handle.join().unwrap();
    }
}

#[test]
fn pipeline_is_enabled_by_default_and_can_be_turned_off_in_toml() {
    assert!(AppConfig::default().pipeline.enabled);
    let config: AppConfig = toml::from_str("[pipeline]\nenabled = false").unwrap();
    config.validate().unwrap();
    assert!(!config.pipeline.enabled);
}

struct EpisodeGateway;
impl menvane_gateway::Transport for EpisodeGateway {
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
            Ok(
                serde_json::json!({"choices":[{"message":{"content":"---\ntitle: Configure service\nobjective: Configure service\nsummary: Service configuration completed.\n---\n## Details\nThe service uses port 5000.\n"}}]}),
            )
        }
    }
}

#[test]
fn extracted_episode_gets_its_objective_vector() {
    use menvane_core::{EventKind, TranscriptEvent, Turn, TurnEnd};
    use menvane_store::Store;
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
        agent: "a".into(),
        session_id: "s".into(),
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
            event("first", EventKind::UserInput, "configure service"),
            event("first-call", EventKind::ToolCall, "Bash {\"command\":\"configure --port 5000\"}"),
            event("first-reply", EventKind::Response, "Service configured on port 5000."),
        ])
        .unwrap();
    store
        .replace_turns(&[Turn {
            id: "first".into(),
            agent: "a".into(),
            session_id: "s".into(),
            project_id: None,
            project_name: None,
            machine: "m".into(),
            started_at_ms: 1,
            ended_at_ms: 2,
            end: TurnEnd::SessionEnd,
            event_source_keys: vec!["first".into(), "first-call".into(), "first-reply".into()],
        }])
        .unwrap();
    drop(store);
    let mut config = AppConfig::default();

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
            Arc::new(EpisodeGateway),
        )
        .unwrap(),
    );
    let stages = Arc::new(Stages::from_config(&config));
    let stop = Arc::new(AtomicBool::new(false));
    let handles = menvane::pipeline::start(paths.clone(), live(&paths, config), stop.clone(), gateway, stages).unwrap();
    assert_eq!(handles.len(), 1, "the extraction pool supervisor is always spawned");
    for _ in 0..200 {
        let store = Store::open(&db).unwrap();
        if store.episode("first").unwrap().is_some()
            && store.episode_vectors("objective_document").unwrap().iter().any(|(id, _)| id == "first")
        {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            for handle in handles {
                handle.join().unwrap();
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for handle in handles {
        handle.join().unwrap();
    }
    panic!("episode did not get its objective vector");
}
