use menvane_core::{EventKind, TranscriptEvent, Turn, TurnEnd};
use menvane_store::Store;

fn event(source: &str, project: Option<&str>, cwd: Option<&str>) -> TranscriptEvent {
    TranscriptEvent {
        source_key: format!("claude-code:s1:{source}"),
        agent: "claude-code".into(),
        session_id: "s1".into(),
        parent_session_id: None,
        project_id: project.map(Into::into),
        project_name: None,
        cwd: cwd.map(Into::into),
        machine: "m1".into(),
        occurred_at_ms: 1,
        kind: EventKind::UserInput,
        content: "hi".into(),
        tool_call_id: None,
    }
}

fn turn(id: &str, project: &str, events: &[&TranscriptEvent]) -> Turn {
    Turn {
        id: id.into(),
        agent: "claude-code".into(),
        session_id: "s1".into(),
        project_id: Some(project.into()),
        project_name: None,
        machine: "m1".into(),
        started_at_ms: 1,
        ended_at_ms: 2,
        end: TurnEnd::Inactivity,
        event_source_keys: events.iter().map(|e| e.source_key.clone()).collect(),
    }
}

#[test]
fn path_keys_of_turns_and_events_are_rekeyed_on_migration() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("events.db")).unwrap();
    let first = event("1", Some("/old/repo"), Some("/old/repo/src"));
    let later = event("2", Some("/old/repo"), Some("/old/repo/src"));
    store.append(&[first.clone(), later.clone()]).unwrap();
    store.replace_turns(&[turn("t1", "/old/repo", &[&first, &later])]).unwrap();

    let resolve = |cwd: &str, machine: &str| {
        assert_eq!(machine, "m1");
        (cwd == "/old/repo/src").then(|| ("git:root1".to_string(), "acme/repo".to_string()))
    };
    assert_eq!(store.migrate_project_keys(&resolve).unwrap(), 1);

    let header = store.turn_header("t1").unwrap().unwrap();
    assert_eq!(header.project_id.as_deref(), Some("git:root1"));
    assert_eq!(header.project_name.as_deref(), Some("acme/repo"));
    for migrated in store.events().unwrap() {
        assert_eq!(migrated.project_id.as_deref(), Some("git:root1"));
        assert_eq!(migrated.project_name.as_deref(), Some("acme/repo"));
    }
    assert_eq!(store.migrate_project_keys(&resolve).unwrap(), 0, "a second open changes nothing");
}

#[test]
fn path_key_without_cwd_or_answer_becomes_a_legacy_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("events.db")).unwrap();
    let gone = event("3", Some("/home/user/old-project"), None);
    store.append(std::slice::from_ref(&gone)).unwrap();
    store.replace_turns(&[turn("t2", "/home/user/old-project", &[&gone])]).unwrap();

    assert_eq!(store.migrate_project_keys(&|_, _| None).unwrap(), 1);

    let header = store.turn_header("t2").unwrap().unwrap();
    assert_eq!(header.project_id.as_deref(), Some("legacy:/home/user/old-project"));
    assert_eq!(header.project_name.as_deref(), Some("old-project"));
}

fn turn_without_project(id: &str, events: &[&TranscriptEvent]) -> Turn {
    Turn { project_id: None, ..turn(id, "", events) }
}

#[test]
fn turn_without_project_is_keyed_from_the_cwd_of_its_events() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("events.db")).unwrap();
    let silent = event("4", None, None);
    let known = event("5", None, Some("/mnt/data/ai"));
    let nowhere = event("6", None, None);
    store.append(&[silent.clone(), known.clone(), nowhere.clone()]).unwrap();
    store
        .replace_turns(&[turn_without_project("t3", &[&silent, &known]), turn_without_project("t4", &[&nowhere])])
        .unwrap();

    let resolve = |cwd: &str, machine: &str| Some((format!("cwd:{machine}:{cwd}"), "ai".to_string()));
    assert_eq!(store.migrate_project_keys(&resolve).unwrap(), 1);

    let header = store.turn_header("t3").unwrap().unwrap();
    assert_eq!(header.project_id.as_deref(), Some("cwd:m1:/mnt/data/ai"));
    assert_eq!(header.project_name.as_deref(), Some("ai"));
    let untouched = store.turn_header("t4").unwrap().unwrap();
    assert_eq!(untouched.project_id, None, "a turn that never knew a cwd stays without a project");
    assert_eq!(store.migrate_project_keys(&resolve).unwrap(), 0, "a second open changes nothing");
}

#[test]
fn stores_without_project_name_columns_gain_them_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("events.db");
    {
        let store = Store::open(&db).unwrap();
        store
            .connection()
            .execute_batch(
                "ALTER TABLE turns DROP COLUMN project_name; ALTER TABLE session_starts DROP COLUMN project_name;",
            )
            .unwrap();
    }
    let store = Store::open(&db).unwrap();
    for table in ["turns", "session_starts"] {
        let columns: i64 = store
            .connection()
            .query_row("SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = 'project_name'", [table], |r| r.get(0))
            .unwrap();
        assert_eq!(columns, 1, "{table} lacks project_name");
    }
}
