use menvane::{config::AppConfig, live::LiveConfig, paths::Paths, settings::Loaded, stages::Stages};
use menvane_core::{Episode, EventKind, TranscriptEvent, Turn, TurnEnd};
use menvane_gateway::{Gateway, ModelConfig, Transport, Vector};
use menvane_store::Store;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};

struct EmbeddingOnly;
impl Transport for EmbeddingOnly {
    fn get(&self, _: &ModelConfig, _: &str) -> anyhow::Result<Value> {
        Ok(json!({"data":[{"id":"fake"}]}))
    }
    fn post(&self, _: &ModelConfig, _: &str, _: Value) -> anyhow::Result<Value> {
        Ok(json!({"data":[{"embedding":[0.1,0.2]}]}))
    }
}

fn count(db: &std::path::Path, sql: &str) -> i64 {
    Store::open(db).unwrap().connection().query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn old_store_episode_is_indexed_by_the_startup_backfill() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths {
        data_dir: temp.path().join("data"),
        config_dir: temp.path().join("config"),
        state_dir: temp.path().join("state"),
    };
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let db = paths.data_dir.join("events.db");
    let mut store = Store::open(&db).unwrap();
    let event = TranscriptEvent {
        source_key: "old".into(),
        agent: "a".into(),
        session_id: "s".into(),
        parent_session_id: None,
        project_id: None,
        project_name: None,
        cwd: None,
        machine: "m".into(),
        occurred_at_ms: 1,
        kind: EventKind::UserInput,
        content: "configure service".into(),
        tool_call_id: None,
    };
    store.append(std::slice::from_ref(&event)).unwrap();
    store
        .replace_turns(&[Turn {
            id: "old".into(),
            agent: "a".into(),
            session_id: "s".into(),
            project_id: None,
            project_name: None,
            machine: "m".into(),
            started_at_ms: 1,
            ended_at_ms: 2,
            end: TurnEnd::SessionEnd,
            event_source_keys: vec!["old".into()],
        }])
        .unwrap();
    let episode = Episode {
        title: "Configure service".into(),
        objective: "Configure service".into(),
        summary: "Service configured.".into(),
        body: "Port 5000.\n## Details\nThe service uses port 5000.".into(),
    };
    store.enqueue_turns("import", 2).unwrap();
    store.save_episode("old", &episode).unwrap();
    let vector = Vector { values: vec![1.0, 0.0], model: "fake".into(), prefix: "p".into(), dimension: 2 };
    store.save_vector("old", "objective_document", &vector, "done").unwrap();
    drop(store);
    assert_eq!(count(&db, "SELECT count(*) FROM episode_fts"), 0);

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
            Arc::new(EmbeddingOnly),
        )
        .unwrap(),
    );
    let stages = Arc::new(Stages::from_config(&config));
    let live = Arc::new(LiveConfig::with(&paths, Loaded::from_config(config)));
    let stop = Arc::new(AtomicBool::new(false));
    let handles = menvane::pipeline::start(paths.clone(), live, stop.clone(), gateway, stages).unwrap();

    let mut indexed = false;
    for _ in 0..300 {
        if count(&db, "SELECT count(*) FROM episode_fts WHERE id='old'") == 1
            && count(&db, "SELECT count(*) FROM episode_vectors WHERE episode_id='old' AND task='section:0'") == 1
        {
            indexed = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for handle in handles {
        handle.join().unwrap();
    }
    assert!(indexed, "the startup backfill did not index the episode");
    assert_eq!(count(&db, "SELECT count(*) FROM episode_vectors WHERE episode_id='old' AND task='section:1'"), 1);
    assert_eq!(
        count(&db, "SELECT count(*) FROM episode_vectors WHERE episode_id='old' AND task='objective_document'"),
        1
    );
}
