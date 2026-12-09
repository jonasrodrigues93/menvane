use menvane_store::{ConfigWrite, Store};

#[test]
fn config_writes_bump_the_revision_and_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.db");
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.config_rev().unwrap(), 0);
    let empty = store.config_snapshot().unwrap();
    assert!(empty.settings.is_empty() && empty.prompts.is_empty() && !empty.legacy_imported);

    let rev = store
        .write_config(&ConfigWrite {
            set: vec![("a.b".into(), "1".into()), ("c.d".into(), "\"x\"".into())],
            prompts_set: vec![("chain".into(), "mine".into())],
            mark_legacy_imported: true,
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

    // Another connection sees the same state, and the import marker is sticky.
    let other = Store::open(&path).unwrap();
    let snapshot = other.config_snapshot().unwrap();
    assert_eq!(snapshot.rev, 2);
    assert!(snapshot.legacy_imported);
    assert_eq!(snapshot.settings.get("a.b").map(String::as_str), Some("2"));
    assert!(!snapshot.settings.contains_key("c.d"));
    assert_eq!(snapshot.prompts.get("chain").map(String::as_str), Some("mine"));

    store.write_config(&ConfigWrite { prompts_unset: vec!["chain".into()], ..ConfigWrite::default() }).unwrap();
    assert!(other.config_snapshot().unwrap().prompts.is_empty());
}
