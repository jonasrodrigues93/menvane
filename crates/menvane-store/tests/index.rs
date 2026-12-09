use menvane_core::{Episode, EventKind, TranscriptEvent, Turn, TurnEnd};
use menvane_gateway::Vector;
use menvane_store::Store;

fn count(store: &Store, sql: &str) -> i64 {
    store.connection().query_row(sql, [], |row| row.get(0)).unwrap()
}

fn vector(value: f32) -> Vector {
    Vector { values: vec![value, 0.0], model: "m".into(), prefix: "p".into(), dimension: 2 }
}

fn episode(title: &str, body: &str) -> Episode {
    Episode {
        title: title.into(),
        objective: "Configure the service".into(),
        summary: "Service configured.".into(),
        body: body.into(),
    }
}

fn open_temp() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("events.db")).unwrap();
    (dir, store)
}

fn event(key: &str) -> TranscriptEvent {
    TranscriptEvent {
        source_key: key.into(),
        agent: "a".into(),
        session_id: "s".into(),
        parent_session_id: None,
        project_id: None,
        project_name: None,
        cwd: None,
        machine: "m".into(),
        occurred_at_ms: 1,
        kind: EventKind::UserInput,
        content: key.into(),
        tool_call_id: None,
    }
}

fn turn(id: &str, keys: &[&str]) -> Turn {
    Turn {
        id: id.into(),
        agent: "a".into(),
        session_id: "s".into(),
        project_id: None,
        project_name: None,
        machine: "m".into(),
        started_at_ms: 1,
        ended_at_ms: 2,
        end: TurnEnd::SessionEnd,
        event_source_keys: keys.iter().map(|key| (*key).into()).collect(),
    }
}

/// Stores a turn with its episode and job, as extraction leaves them.
fn extracted(store: &mut Store, id: &str) -> Episode {
    let keys = [format!("{id}-u")];
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    store.append(&[event(&keys[0])]).unwrap();
    store.replace_turns(&[turn(id, &key_refs)]).unwrap();
    store.enqueue_turns("import", 3).unwrap();
    let episode = episode(id, "Intro.\n\n## Ports\nUse 5000.");
    store.save_episode(id, &episode).unwrap();
    episode
}

#[test]
fn episode_fts_uses_unicode61_and_folds_diacritics() {
    let (_dir, store) = open_temp();
    let sql = store
        .connection()
        .query_row("SELECT sql FROM sqlite_master WHERE name='episode_fts'", [], |row| row.get::<_, String>(0))
        .unwrap();
    assert!(sql.contains("unicode61 remove_diacritics 2"), "{sql}");
    store
        .connection()
        .execute("INSERT INTO episode_fts(id,title,objective,summary,body) VALUES('e','Informação','o','s','b')", [])
        .unwrap();
    assert_eq!(count(&store, "SELECT count(*) FROM episode_fts WHERE episode_fts MATCH 'informacao'"), 1);
}

#[test]
fn index_writes_objective_section_vectors_and_fts_row_and_replaces_them() {
    let (_dir, mut store) = open_temp();
    let episode = extracted(&mut store, "e");
    store.save_index("e", &vector(1.0), &[vector(0.1), vector(0.2)], &episode).unwrap();

    assert_eq!(count(&store, "SELECT count(*) FROM episode_vectors WHERE task='objective_document'"), 1);
    let sections: Vec<String> = store
        .connection()
        .prepare("SELECT task FROM episode_vectors WHERE episode_id='e' AND task LIKE 'section:%' ORDER BY task")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(sections, ["section:0", "section:1"]);
    assert_eq!(count(&store, "SELECT count(*) FROM episode_fts WHERE id='e'"), 1);
    let (title, body): (String, String) = store
        .connection()
        .query_row("SELECT title, body FROM episode_fts WHERE id='e'", [], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    assert_eq!((title.as_str(), body.as_str()), ("e", episode.body.as_str()));

    store.save_index("e", &vector(1.0), &[vector(0.3)], &episode).unwrap();
    assert_eq!(count(&store, "SELECT count(*) FROM episode_vectors WHERE episode_id='e' AND task LIKE 'section:%'"), 1);
    assert_eq!(
        count(&store, "SELECT count(*) FROM episode_vectors WHERE episode_id='e' AND task='objective_document'"),
        1
    );
    assert_eq!(count(&store, "SELECT count(*) FROM episode_fts WHERE id='e'"), 1);
    assert_eq!(store.job_state("e").unwrap().as_deref(), Some("done"));
}

#[test]
fn deleting_an_episode_by_removing_its_turn_leaves_no_index_rows() {
    let (_dir, mut store) = open_temp();
    let episode = extracted(&mut store, "e");
    store.save_index("e", &vector(1.0), &[vector(0.1)], &episode).unwrap();
    store.replace_turns(&[]).unwrap();

    for sql in
        ["SELECT count(*) FROM episodes", "SELECT count(*) FROM episode_vectors", "SELECT count(*) FROM episode_fts"]
    {
        assert_eq!(count(&store, sql), 0, "{sql}");
    }
}

#[test]
fn merging_a_turn_into_its_chain_leaves_no_index_rows_of_the_merged_episode() {
    let (_dir, mut store) = open_temp();
    store.append(&[event("first-u"), event("second-u")]).unwrap();
    let first = Turn { end: TurnEnd::NextInput, ..turn("first", &["first-u"]) };
    let second = Turn { started_at_ms: 3, ..turn("second", &["second-u"]) };
    store.replace_turns(&[first.clone(), second.clone()]).unwrap();
    store.enqueue_turns("import", 100).unwrap();
    store.save_chain(&first, false, "first", 100).unwrap();
    let episode = episode("first", "## Ports\nUse 5000.");
    store.save_episode("first", &episode).unwrap();
    store.save_index("first", &vector(1.0), &[vector(0.1)], &episode).unwrap();
    store
        .connection()
        .execute("UPDATE pipeline_jobs SET stage='chain', state='waiting' WHERE turn_id='first'", [])
        .unwrap();

    store.save_chain(&second, true, "same task", 100).unwrap();

    assert_eq!(store.job_state("second").unwrap().as_deref(), Some("done"));
    for sql in
        ["SELECT count(*) FROM episodes", "SELECT count(*) FROM episode_vectors", "SELECT count(*) FROM episode_fts"]
    {
        assert_eq!(count(&store, sql), 0, "{sql}");
    }
}

#[test]
fn old_stage_jobs_and_setting_key_are_renamed_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.db");
    {
        let store = Store::open(&path).unwrap();
        store
            .connection()
            .execute_batch(
                "INSERT INTO pipeline_jobs(turn_id, stage, origin, state, updated_at_ms) VALUES ('e-1', 'objective_document', 'live', 'ready', 1), ('e-2', 'objective_document', 'import', 'paused', 1);
                 INSERT INTO settings(key, value) VALUES ('objective_document.enabled', 'false');",
            )
            .unwrap();
    }

    let store = Store::open(&path).unwrap();

    assert_eq!(count(&store, "SELECT count(*) FROM pipeline_jobs WHERE stage='objective_document'"), 0);
    assert_eq!(
        count(&store, "SELECT count(*) FROM pipeline_jobs WHERE stage='index' AND state IN ('ready','paused')"),
        2
    );
    assert_eq!(count(&store, "SELECT count(*) FROM settings WHERE key='objective_document.enabled'"), 0);
    let value: String = store
        .connection()
        .query_row("SELECT value FROM settings WHERE key='index.enabled'", [], |row| row.get(0))
        .unwrap();
    assert_eq!(value, "false");
}

#[test]
fn backfill_queues_only_done_episodes_missing_index_data() {
    let (_dir, mut store) = open_temp();
    let indexed = extracted(&mut store, "indexed");
    store.save_index("indexed", &vector(1.0), &[vector(0.1)], &indexed).unwrap();
    extracted(&mut store, "objective-only");
    store.save_vector("objective-only", "objective_document", &vector(1.0), "done").unwrap();
    let heading_only = episode("heading-only", "## Nothing under it\n");
    store.save_episode("heading-only", &heading_only).unwrap();
    store.save_index("heading-only", &vector(1.0), &[], &heading_only).unwrap();

    assert_eq!(store.queue_index_backfill(50).unwrap(), 1);

    let queued: Vec<(String, String, String, String)> = store
        .connection()
        .prepare("SELECT turn_id, stage, origin, state FROM pipeline_jobs WHERE stage='index' ORDER BY turn_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(queued, [("objective-only".into(), "index".into(), "import".into(), "ready".into())]);
}
