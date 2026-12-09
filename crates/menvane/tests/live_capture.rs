use menvane::config::AppConfig;
use menvane::paths::Paths;
use menvane_adapters::transcript::LiveReader;
use menvane_store::Store;
use rusqlite::Connection;
use serde_json::json;
use std::io::Write;

fn setup_paths(temp_dir: &std::path::Path) -> Paths {
    Paths { data_dir: temp_dir.join("data"), config_dir: temp_dir.join("config"), state_dir: temp_dir.join("state") }
}

#[test]
fn test_live_claude_isolation_and_growth_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let paths = setup_paths(dir.path());
    let mut config = AppConfig::default();

    let claude_dir = dir.path().join("claude");
    let proj_dir = claude_dir.join("projects").join("test-proj");
    std::fs::create_dir_all(&proj_dir).unwrap();
    config.capture.claude_code_path = claude_dir.to_string_lossy().to_string();

    // 1. Write an old session with 3 messages
    let old_file = proj_dir.join("old_sess.jsonl");
    let mut f_old = std::fs::File::create(&old_file).unwrap();
    for i in 1..=3 {
        writeln!(
            f_old,
            "{}",
            json!({
                "type": "user",
                "sessionId": "old_sess",
                "uuid": format!("u-old-{i}"),
                "timestamp": "2026-01-01T00:00:00Z",
                "message": { "content": format!("old prompt {i}") }
            })
        )
        .unwrap();
    }
    drop(f_old);

    // 2. Write the notified session with 2 messages
    let notified_file = proj_dir.join("notified_sess.jsonl");
    let mut f_notif = std::fs::File::create(&notified_file).unwrap();
    for i in 1..=2 {
        writeln!(
            f_notif,
            "{}",
            json!({
                "type": "user",
                "sessionId": "notified_sess",
                "uuid": format!("u-notif-{i}"),
                "timestamp": "2026-01-02T00:00:00Z",
                "message": { "content": format!("notified prompt {i}") }
            })
        )
        .unwrap();
    }
    drop(f_notif);

    // 3. First run: hook fires for "notified_sess"
    let mut reader = LiveReader::default();
    let inserted =
        menvane::capture::live_with_session(&paths, &config, &["claude-code"], Some("notified_sess"), &mut reader)
            .unwrap();

    assert_eq!(inserted, 2, "only 2 events from notified_sess should be inserted");

    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let events = store.events().unwrap();
    assert_eq!(events.len(), 2);
    for ev in &events {
        assert_eq!(ev.session_id, "notified_sess");
        assert_eq!(ev.agent, "claude-code");
    }

    // Check that old_sess was registered at EOF and NOT read
    let (cursors, _) = store.load_live_cursors().unwrap();
    assert!(cursors.contains_key(&old_file));
    assert!(cursors.contains_key(&notified_file));

    // 4. Daemon restart: new reader loads cursors from store
    let mut restarted_reader = LiveReader::default();
    let (saved_files, saved_time) = store.load_live_cursors().unwrap();
    restarted_reader.load_cursors(saved_files, saved_time);

    let inserted_again = menvane::capture::live_with_session(
        &paths,
        &config,
        &["claude-code"],
        Some("notified_sess"),
        &mut restarted_reader,
    )
    .unwrap();
    assert_eq!(inserted_again, 0, "restart must not duplicate or reread events");
    assert_eq!(store.events().unwrap().len(), 2);

    // 5. File grows: append 1 new event to notified_file
    let mut f_append = std::fs::OpenOptions::new().append(true).open(&notified_file).unwrap();
    writeln!(
        f_append,
        "{}",
        json!({
            "type": "user",
            "sessionId": "notified_sess",
            "uuid": "u-notif-3",
            "timestamp": "2026-01-02T01:00:00Z",
            "message": { "content": "appended prompt 3" }
        })
    )
    .unwrap();
    drop(f_append);

    let inserted_delta = menvane::capture::live_with_session(
        &paths,
        &config,
        &["claude-code"],
        Some("notified_sess"),
        &mut restarted_reader,
    )
    .unwrap();
    assert_eq!(inserted_delta, 1, "growing file must read only the delta");
    assert_eq!(store.events().unwrap().len(), 3);
}

#[test]
fn test_live_codex_isolation_and_growth_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let paths = setup_paths(dir.path());
    let mut config = AppConfig::default();

    let codex_dir = dir.path().join("codex");
    let sess_dir = codex_dir.join("sessions").join("2026").join("08");
    std::fs::create_dir_all(&sess_dir).unwrap();
    config.capture.codex_path = codex_dir.to_string_lossy().to_string();

    // 1. Write an old session with 3 messages
    let old_file = sess_dir.join("rollout-2026-08-01T10-00-00-old_sess.jsonl");
    let mut f_old = std::fs::File::create(&old_file).unwrap();
    writeln!(
        f_old,
        "{}",
        json!({
            "type": "session_meta",
            "payload": { "id": "old_sess", "timestamp": "2026-08-01T10:00:00Z" }
        })
    )
    .unwrap();
    for i in 1..=3 {
        writeln!(
            f_old,
            "{}",
            json!({
                "type": "event_msg",
                "timestamp": "2026-08-01T10:01:00Z",
                "payload": { "type": "user_message", "message": format!("old prompt {i}") }
            })
        )
        .unwrap();
    }
    drop(f_old);

    // 2. Write notified session with 2 messages
    let notified_file = sess_dir.join("rollout-2026-08-02T10-00-00-notified_sess.jsonl");
    let mut f_notif = std::fs::File::create(&notified_file).unwrap();
    writeln!(
        f_notif,
        "{}",
        json!({
            "type": "session_meta",
            "payload": { "id": "notified_sess", "timestamp": "2026-08-02T10:00:00Z" }
        })
    )
    .unwrap();
    for i in 1..=2 {
        writeln!(
            f_notif,
            "{}",
            json!({
                "type": "event_msg",
                "timestamp": "2026-08-02T10:01:00Z",
                "payload": { "type": "user_message", "message": format!("notified prompt {i}") }
            })
        )
        .unwrap();
    }
    drop(f_notif);

    // 3. First run: hook fires for "notified_sess"
    let mut reader = LiveReader::default();
    let inserted =
        menvane::capture::live_with_session(&paths, &config, &["codex"], Some("notified_sess"), &mut reader).unwrap();

    assert_eq!(inserted, 2, "only 2 events from notified_sess should be inserted");

    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let events = store.events().unwrap();
    assert_eq!(events.len(), 2);
    for ev in &events {
        assert_eq!(ev.session_id, "notified_sess");
        assert_eq!(ev.agent, "codex");
    }

    // 4. Daemon restart
    let mut restarted_reader = LiveReader::default();
    let (saved_files, saved_time) = store.load_live_cursors().unwrap();
    restarted_reader.load_cursors(saved_files, saved_time);

    let inserted_again =
        menvane::capture::live_with_session(&paths, &config, &["codex"], Some("notified_sess"), &mut restarted_reader)
            .unwrap();
    assert_eq!(inserted_again, 0, "restart must not duplicate or reread events");

    // 5. File grows: append 1 new event
    let mut f_append = std::fs::OpenOptions::new().append(true).open(&notified_file).unwrap();
    writeln!(
        f_append,
        "{}",
        json!({
            "type": "event_msg",
            "timestamp": "2026-08-02T10:05:00Z",
            "payload": { "type": "user_message", "message": "appended prompt 3" }
        })
    )
    .unwrap();
    drop(f_append);

    let inserted_delta =
        menvane::capture::live_with_session(&paths, &config, &["codex"], Some("notified_sess"), &mut restarted_reader)
            .unwrap();
    assert_eq!(inserted_delta, 1, "growing file must read only the delta");
    assert_eq!(store.events().unwrap().len(), 3);
}

#[test]
fn test_live_antigravity_isolation_and_growth_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let paths = setup_paths(dir.path());
    let mut config = AppConfig::default();

    let agy_dir = dir.path().join("antigravity");
    let old_log_dir = agy_dir.join("brain").join("old_conv").join(".system_generated").join("logs");
    let notif_log_dir = agy_dir.join("brain").join("notified_conv").join(".system_generated").join("logs");
    std::fs::create_dir_all(&old_log_dir).unwrap();
    std::fs::create_dir_all(&notif_log_dir).unwrap();
    config.capture.antigravity_path = agy_dir.to_string_lossy().to_string();

    // 1. Write an old session with 3 messages
    let old_file = old_log_dir.join("transcript_full.jsonl");
    let mut f_old = std::fs::File::create(&old_file).unwrap();
    for i in 1..=3 {
        writeln!(
            f_old,
            "{}",
            json!({
                "step_index": i,
                "type": "USER_INPUT",
                "source": "USER_EXPLICIT",
                "content": format!("old prompt {i}"),
                "created_at": "2026-01-01T00:00:00Z"
            })
        )
        .unwrap();
    }
    drop(f_old);

    // 2. Write notified session with 2 messages
    let notified_file = notif_log_dir.join("transcript_full.jsonl");
    let mut f_notif = std::fs::File::create(&notified_file).unwrap();
    for i in 1..=2 {
        writeln!(
            f_notif,
            "{}",
            json!({
                "step_index": i,
                "type": "USER_INPUT",
                "source": "USER_EXPLICIT",
                "content": format!("Active Workspaces:\n- /tmp/proj\nnotified prompt {i}"),
                "created_at": "2026-01-02T00:00:00Z"
            })
        )
        .unwrap();
    }
    drop(f_notif);

    // 3. First run: hook fires for "notified_conv"
    let mut reader = LiveReader::default();
    let inserted =
        menvane::capture::live_with_session(&paths, &config, &["antigravity"], Some("notified_conv"), &mut reader)
            .unwrap();

    assert_eq!(inserted, 2, "only 2 events from notified_conv should be inserted");

    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let events = store.events().unwrap();
    assert_eq!(events.len(), 2);
    for ev in &events {
        assert_eq!(ev.session_id, "notified_conv");
        assert_eq!(ev.agent, "antigravity");
    }

    // 4. Daemon restart
    let mut restarted_reader = LiveReader::default();
    let (saved_files, saved_time) = store.load_live_cursors().unwrap();
    restarted_reader.load_cursors(saved_files, saved_time);

    let inserted_again = menvane::capture::live_with_session(
        &paths,
        &config,
        &["antigravity"],
        Some("notified_conv"),
        &mut restarted_reader,
    )
    .unwrap();
    assert_eq!(inserted_again, 0, "restart must not duplicate or reread events");

    // 5. File grows: append 1 new event
    let mut f_append = std::fs::OpenOptions::new().append(true).open(&notified_file).unwrap();
    writeln!(
        f_append,
        "{}",
        json!({
            "step_index": 3,
            "type": "USER_INPUT",
            "source": "USER_EXPLICIT",
            "content": "appended prompt 3",
            "created_at": "2026-01-02T01:00:00Z"
        })
    )
    .unwrap();
    drop(f_append);

    let inserted_delta = menvane::capture::live_with_session(
        &paths,
        &config,
        &["antigravity"],
        Some("notified_conv"),
        &mut restarted_reader,
    )
    .unwrap();
    assert_eq!(inserted_delta, 1, "growing file must read only the delta");
    assert_eq!(store.events().unwrap().len(), 3);
}

#[test]
fn test_live_opencode_isolation_and_growth_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let paths = setup_paths(dir.path());
    let mut config = AppConfig::default();

    let opencode_dir = dir.path().join("opencode");
    std::fs::create_dir_all(&opencode_dir).unwrap();
    config.capture.opencode_path = opencode_dir.to_string_lossy().to_string();

    let db_path = opencode_dir.join("opencode.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE session(id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, time_compacting INTEGER, time_created INTEGER);
         CREATE TABLE message(id TEXT PRIMARY KEY, data TEXT);
         CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
    )
    .unwrap();

    // 1. Insert old session with 3 user parts
    conn.execute("INSERT INTO session VALUES('old_sess', NULL, '/tmp', NULL, 1000)", []).unwrap();
    for i in 1..=3 {
        let msg_id = format!("m_old_{i}");
        let part_id = format!("p_old_{i}");
        let ts = 1000 + i * 10;
        conn.execute("INSERT INTO message VALUES(?1, '{\"role\":\"user\"}')", [&msg_id]).unwrap();
        conn.execute(
            "INSERT INTO part VALUES(?1, ?2, 'old_sess', ?3, ?4)",
            rusqlite::params![
                part_id,
                msg_id,
                ts,
                json!({ "type": "text", "text": format!("old prompt {i}") }).to_string()
            ],
        )
        .unwrap();
    }

    // 2. Insert notified session with 2 user parts
    conn.execute("INSERT INTO session VALUES('notified_sess', NULL, '/tmp', NULL, 2000)", []).unwrap();
    for i in 1..=2 {
        let msg_id = format!("m_notif_{i}");
        let part_id = format!("p_notif_{i}");
        let ts = 2000 + i * 10;
        conn.execute("INSERT INTO message VALUES(?1, '{\"role\":\"user\"}')", [&msg_id]).unwrap();
        conn.execute(
            "INSERT INTO part VALUES(?1, ?2, 'notified_sess', ?3, ?4)",
            rusqlite::params![
                part_id,
                msg_id,
                ts,
                json!({ "type": "text", "text": format!("notified prompt {i}") }).to_string()
            ],
        )
        .unwrap();
    }

    // 3. First run: hook fires for "notified_sess"
    let mut reader = LiveReader::default();
    let inserted =
        menvane::capture::live_with_session(&paths, &config, &["opencode"], Some("notified_sess"), &mut reader)
            .unwrap();

    assert_eq!(inserted, 2, "only 2 events from notified_sess should be inserted");

    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let events = store.events().unwrap();
    assert_eq!(events.len(), 2);
    for ev in &events {
        assert_eq!(ev.session_id, "notified_sess");
        assert_eq!(ev.agent, "opencode");
    }

    // 4. Daemon restart
    let mut restarted_reader = LiveReader::default();
    let (saved_files, saved_time) = store.load_live_cursors().unwrap();
    restarted_reader.load_cursors(saved_files, saved_time);

    let inserted_again = menvane::capture::live_with_session(
        &paths,
        &config,
        &["opencode"],
        Some("notified_sess"),
        &mut restarted_reader,
    )
    .unwrap();
    assert_eq!(inserted_again, 0, "restart must not duplicate or reread events");

    // 5. Database grows: insert 1 new part to notified_sess
    let ts_new = 3000;
    conn.execute("INSERT INTO message VALUES('m_notif_3', '{\"role\":\"user\"}')", []).unwrap();
    conn.execute(
        "INSERT INTO part VALUES('p_notif_3', 'm_notif_3', 'notified_sess', ?1, ?2)",
        rusqlite::params![ts_new, json!({ "type": "text", "text": "appended prompt 3" }).to_string()],
    )
    .unwrap();

    let inserted_delta = menvane::capture::live_with_session(
        &paths,
        &config,
        &["opencode"],
        Some("notified_sess"),
        &mut restarted_reader,
    )
    .unwrap();
    assert_eq!(inserted_delta, 1, "growing db must read only the delta");
    assert_eq!(store.events().unwrap().len(), 3);
}

#[test]
fn test_general_scan_registers_eof_and_reads_zero_history() {
    let dir = tempfile::tempdir().unwrap();
    let paths = setup_paths(dir.path());
    let mut config = AppConfig::default();

    let claude_dir = dir.path().join("claude");
    let proj_dir = claude_dir.join("projects").join("test-proj");
    std::fs::create_dir_all(&proj_dir).unwrap();
    config.capture.claude_code_path = claude_dir.to_string_lossy().to_string();

    // Create 3 existing files with history
    for s in 1..=3 {
        let f = proj_dir.join(format!("session_{s}.jsonl"));
        let mut file = std::fs::File::create(&f).unwrap();
        for i in 1..=5 {
            writeln!(
                file,
                "{}",
                json!({
                    "type": "user",
                    "sessionId": format!("session_{s}"),
                    "uuid": format!("u-{s}-{i}"),
                    "timestamp": "2026-01-01T00:00:00Z",
                    "message": { "content": format!("prompt {i}") }
                })
            )
            .unwrap();
        }
    }

    // Call live WITHOUT session (general sweep)
    let mut reader = LiveReader::default();
    let inserted = menvane::capture::live(&paths, &config, &["claude-code"], &mut reader).unwrap();
    assert_eq!(inserted, 0, "general scan on new daemon must register EOF and insert 0 history events");

    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    assert_eq!(store.count().unwrap(), 0);

    let (cursors, _) = store.load_live_cursors().unwrap();
    assert_eq!(cursors.len(), 3, "all 3 files must have cursors saved at EOF");

    // Now append to session_1
    let s1_file = proj_dir.join("session_1.jsonl");
    let mut f_append = std::fs::OpenOptions::new().append(true).open(&s1_file).unwrap();
    writeln!(
        f_append,
        "{}",
        json!({
            "type": "user",
            "sessionId": "session_1",
            "uuid": "u-1-new",
            "timestamp": "2026-01-02T00:00:00Z",
            "message": { "content": "brand new message" }
        })
    )
    .unwrap();
    drop(f_append);

    let inserted_delta = menvane::capture::live(&paths, &config, &["claude-code"], &mut reader).unwrap();
    assert_eq!(inserted_delta, 1, "subsequent scan must only read the appended delta");
    assert_eq!(store.count().unwrap(), 1);
}
