use menvane_core::Episode;
use menvane_gateway::Vector;
use menvane_store::{DeliveryChannel, DeliveryRecord, SCHEMA_VERSION, Store};
use std::collections::HashSet;

fn open_temp() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("events.db")).unwrap();
    (dir, store)
}

fn columns(store: &Store) -> Vec<String> {
    let mut stmt = store.connection().prepare("SELECT name FROM pragma_table_info('deliveries')").unwrap();
    stmt.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

fn record<'a>(channel: DeliveryChannel, session: &'a str, episode: &'a str, prompt: &'a str) -> DeliveryRecord<'a> {
    DeliveryRecord {
        agent: "codex",
        session_id: session,
        prompt,
        delivered_at_ms: 10,
        channel,
        episode_id: episode,
        injected: true,
        components: None,
    }
}

#[test]
fn deliveries_is_episode_shaped_and_the_schema_version_is_unchanged() {
    let (_dir, store) = open_temp();
    assert_eq!(
        columns(&store),
        ["id", "agent", "session_id", "prompt", "delivered_at_ms", "channel", "episode_id", "injected", "components"]
    );
    let version: i64 = store.connection().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    let indexed: i64 = store
        .connection()
        .query_row("SELECT COUNT(*) FROM pragma_index_list('deliveries') WHERE name='deliveries_session'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(indexed, 1);
}

#[test]
fn legacy_deliveries_table_is_replaced_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.db");
    drop(Store::open(&path).unwrap());
    let raw = rusqlite::Connection::open(&path).unwrap();
    raw.execute_batch("DROP TABLE deliveries; CREATE TABLE deliveries (id INTEGER PRIMARY KEY, memory_id TEXT);")
        .unwrap();
    drop(raw);

    let store = Store::open(&path).unwrap();
    let names = columns(&store);
    assert!(!names.iter().any(|n| n == "memory_id"), "{names:?}");
    assert!(names.iter().any(|n| n == "channel"), "{names:?}");
}

#[test]
fn delivered_episodes_are_listed_per_session() {
    let (_dir, mut store) = open_temp();
    store
        .record_deliveries(&[
            record(DeliveryChannel::Start, "s1", "e-1", ""),
            DeliveryRecord {
                components: Some("{\"score\":0.9}".into()),
                ..record(DeliveryChannel::Prompt, "s1", "e-2", "configure o router")
            },
        ])
        .unwrap();

    let delivered: HashSet<String> = store.delivered_episodes("codex", "s1").unwrap();
    assert_eq!(delivered, HashSet::from(["e-1".to_string(), "e-2".to_string()]));
    assert!(store.delivered_episodes("codex", "s2").unwrap().is_empty());
    assert!(store.delivered_episodes("claude-code", "s1").unwrap().is_empty());

    let rows: Vec<(String, String, Option<String>)> = store
        .connection()
        .prepare("SELECT channel, prompt, components FROM deliveries ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(rows[0], ("start".into(), String::new(), None));
    assert_eq!(rows[1], ("prompt".into(), "configure o router".into(), Some("{\"score\":0.9}".into())));
}

#[test]
fn recall_rows_carry_host_project_and_indexed_text() {
    let (_dir, mut store) = open_temp();
    store
        .connection()
        .execute(
            "INSERT INTO turns(id, agent, session_id, project_id, project_name, machine, started_at_ms, ended_at_ms, end_reason) VALUES('e-1', 'codex', 's', 'git:abc', 'owner/repo', 'host-b', 42, 42, 'session_end')",
            [],
        )
        .unwrap();
    let episode = Episode {
        title: "Router setup".into(),
        objective: "Configure the router".into(),
        summary: "Router configured.".into(),
        body: "## Ports\nThe admin page is on port 8443.".into(),
    };
    store.save_episode("e-1", &episode).unwrap();
    let vector = |v: f32| Vector { values: vec![v, 0.0], model: "m".into(), prefix: "p".into(), dimension: 2 };
    store.save_index("e-1", &vector(1.0), &[vector(0.5)], &episode).unwrap();

    let rows = store.recall_episodes().unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        (row.id.as_str(), row.machine.as_str(), row.project_id.as_deref(), row.project_name.as_deref()),
        ("e-1", "host-b", Some("git:abc"), Some("owner/repo"))
    );
    assert_eq!(
        (row.started_at_ms, row.title.as_str(), row.summary.as_str()),
        (42, "Router setup", "Router configured.")
    );

    let vectors = store.index_vectors().unwrap();
    assert_eq!(vectors.len(), 2);
    assert!(vectors.iter().all(|(id, _)| id == "e-1"));

    let weights = [0.0, 3.0, 2.0, 2.0, 1.0];
    let hits = store.full_text_scores("8443", weights).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0, "e-1");
    assert!(hits[0].1 > 0.0);
    assert!(store.full_text_scores("absent", weights).unwrap().is_empty());
}
