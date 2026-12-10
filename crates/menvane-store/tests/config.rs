use menvane_store::{ConfigWrite, Store};

#[test]
fn config_writes_bump_the_revision_and_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.db");
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.config_rev().unwrap(), 0);
    let empty = store.config_snapshot().unwrap();
    assert!(empty.settings.is_empty() && empty.prompts.is_empty());

    let rev = store
        .write_config(&ConfigWrite {
            set: vec![("a.b".into(), "1".into()), ("c.d".into(), "\"x\"".into())],
            prompts_set: vec![("chain".into(), "mine".into())],
            ..ConfigWrite::default()
        })
        .unwrap();
    assert_eq!(rev, 1);
    let rev = store
        .write_config(&ConfigWrite {
            set: vec![("a.b".into(), "2".into())],
            unset: vec!["c.d".into()],
            ..ConfigWrite::default()
        })
        .unwrap();
    assert_eq!(rev, 2);

    // Another connection sees the same state.
    let other = Store::open(&path).unwrap();
    let snapshot = other.config_snapshot().unwrap();
    assert_eq!(snapshot.rev, 2);
    assert_eq!(snapshot.settings.get("a.b").map(String::as_str), Some("2"));
    assert!(!snapshot.settings.contains_key("c.d"));
    assert_eq!(snapshot.prompts.get("chain").map(String::as_str), Some("mine"));

    store.write_config(&ConfigWrite { prompts_unset: vec!["chain".into()], ..ConfigWrite::default() }).unwrap();
    assert!(other.config_snapshot().unwrap().prompts.is_empty());
}

#[test]
fn the_legacy_import_marker_is_dropped_from_older_databases() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.db");
    let has_marker = |store: &Store| -> bool {
        store
            .connection()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('config_state') WHERE name='legacy_imported')",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let store = Store::open(&path).unwrap();
    assert!(!has_marker(&store));
    store
        .connection()
        .execute("ALTER TABLE config_state ADD COLUMN legacy_imported INTEGER NOT NULL DEFAULT 0", [])
        .unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert!(!has_marker(&store));
    assert_eq!(store.write_config(&ConfigWrite::default()).unwrap(), 1);
}
