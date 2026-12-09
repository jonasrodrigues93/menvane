use menvane::config::AppConfig;
use menvane::paths::Paths;
use menvane::web;
use menvane_core::{EventKind, TranscriptEvent, Turn, TurnEnd};
use menvane_store::Store;
use serde_json::Value;

#[test]
fn turn_endpoint_pairs_tools_and_reports_status() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let mut store = Store::open(&data_dir.join("events.db")).unwrap();
    let rows: [(&str, EventKind, &str, Option<&str>); 7] = [
        ("u1", EventKind::UserInput, "rode os testes", None),
        ("c1", EventKind::ToolCall, r#"Bash {"command":"cargo test"}"#, Some("t1")),
        ("o1", EventKind::ToolOutput, "Exit code 101\nthread 'x' panicked", Some("t1")),
        ("c2", EventKind::ToolCall, r#"Read {"file_path":"/a/b.rs"}"#, Some("t2")),
        ("o2", EventKind::ToolOutput, "fn main() {}", Some("t2")),
        ("c3", EventKind::ToolCall, r#"Bash {"command":"sleep 1"}"#, Some("t3")),
        ("r1", EventKind::Response, "pronto", None),
    ];
    let events: Vec<TranscriptEvent> = rows
        .iter()
        .enumerate()
        .map(|(i, (key, kind, content, call))| TranscriptEvent {
            source_key: (*key).into(),
            agent: "claude-code".into(),
            session_id: "s".into(),
            parent_session_id: None,
            project_id: None,
            project_name: None,
            cwd: None,
            machine: "m".into(),
            occurred_at_ms: 1_000 + i as i64,
            kind: kind.clone(),
            content: (*content).into(),
            tool_call_id: call.map(str::to_string),
        })
        .collect();
    store.append(&events).unwrap();
    let turn = Turn {
        id: "ep".into(),
        agent: "claude-code".into(),
        session_id: "s".into(),
        project_id: None,
        project_name: None,
        machine: "m".into(),
        started_at_ms: 1_000,
        ended_at_ms: 1_006,
        end: TurnEnd::NextInput,
        event_source_keys: rows.iter().map(|r| r.0.to_string()).collect(),
    };
    store.replace_turns(&[turn]).unwrap();
    drop(store);

    let paths = Paths { data_dir, state_dir: dir.path().join("state"), config_dir: dir.path().join("config") };
    let mut config = AppConfig::default();
    config.ui.port = 0;
    let mut server = web::start(paths, config, None, None).unwrap();
    let url = format!("http://127.0.0.1:{}/api/turns/ep", server.port());
    let body: Value =
        ureq::Agent::config_builder().build().new_agent().get(&url).call().unwrap().into_body().read_json().unwrap();
    server.stop();

    assert!(body.get("feedback").is_none());
    let ev: std::collections::HashMap<&str, &Value> =
        body["events"].as_array().unwrap().iter().map(|e| (e["source_key"].as_str().unwrap(), e)).collect();
    assert_eq!(ev["c1"]["tool_name"], "Bash");
    assert_eq!(ev["c1"]["status"], "error");
    assert_eq!(ev["c1"]["output_source_key"], "o1");
    assert_eq!(ev["c2"]["status"], "ok");
    assert_eq!(ev["c3"]["status"], "unknown");
    assert!(ev["c3"]["output_source_key"].is_null());
    assert_eq!(ev["o1"]["paired"], true);
    assert!(ev["u1"].get("status").is_none());
}

#[test]
fn session_endpoint_returns_all_turns_and_events_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let mut store = Store::open(&data_dir.join("events.db")).unwrap();
    let events: Vec<TranscriptEvent> = [
        ("u1", EventKind::UserInput, "first", 1_000),
        ("r1", EventKind::Response, "answer", 1_010),
        ("u2", EventKind::UserInput, "second", 2_000),
        ("c2", EventKind::ToolCall, "Bash {}", 2_010),
        ("sub2", EventKind::Response, "subagent answer", 2_020),
    ]
    .into_iter()
    .map(|(key, kind, content, occurred_at_ms)| TranscriptEvent {
        source_key: key.into(),
        agent: "codex".into(),
        session_id: if key == "sub2" { "child" } else { "session/one" }.into(),
        parent_session_id: (key == "sub2").then(|| "session/one".into()),
        project_id: Some("project".into()),
        project_name: None,
        cwd: None,
        machine: "machine".into(),
        occurred_at_ms,
        kind,
        content: content.into(),
        tool_call_id: None,
    })
    .collect();
    store.append(&events).unwrap();
    let turns = [
        ("turn-1", 1_000, 1_010, vec!["u1".into(), "r1".into()]),
        ("turn-2", 2_000, 2_020, vec!["u2".into(), "c2".into(), "sub2".into()]),
    ]
    .into_iter()
    .map(|(id, started_at_ms, ended_at_ms, event_source_keys)| Turn {
        id: id.into(),
        agent: "codex".into(),
        session_id: "session/one".into(),
        project_id: Some("project".into()),
        project_name: None,
        machine: "machine".into(),
        started_at_ms,
        ended_at_ms,
        end: TurnEnd::NextInput,
        event_source_keys,
    })
    .collect::<Vec<_>>();
    store.replace_turns(&turns).unwrap();
    drop(store);

    let paths = Paths { data_dir, state_dir: dir.path().join("state"), config_dir: dir.path().join("config") };
    let mut config = AppConfig::default();
    config.ui.port = 0;
    let mut server = web::start(paths, config, None, None).unwrap();
    let base = format!("http://127.0.0.1:{}/api/sessions/", server.port());
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();
    let get = |id: &str| {
        let response = client.get(&format!("{base}{id}")).call().unwrap();
        let status = response.status().as_u16();
        let body: Value = response.into_body().read_json().unwrap();
        (status, body)
    };
    let (status, body) = get("session%2Fone");
    assert_eq!(status, 200);
    assert_eq!(body["session"]["id"], "session/one");
    assert_eq!(body["session"]["turn_count"], 2);
    assert!(body["turns"][0].get("chain_id").is_none());
    assert_eq!(body["session"]["started_at_ms"], 1_000);
    assert_eq!(body["session"]["ended_at_ms"], 2_020);
    assert_eq!(
        body["turns"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap()).collect::<Vec<_>>(),
        vec!["turn-1", "turn-2"]
    );
    assert_eq!(
        body["events"].as_array().unwrap().iter().map(|e| e["source_key"].as_str().unwrap()).collect::<Vec<_>>(),
        vec!["u1", "r1", "u2", "c2", "sub2"]
    );
    assert_eq!(
        body["events"].as_array().unwrap().iter().map(|e| e["turn_id"].as_str().unwrap()).collect::<Vec<_>>(),
        vec!["turn-1", "turn-1", "turn-2", "turn-2", "turn-2"]
    );
    assert_eq!(body["events"][3]["tool_name"], "Bash");
    assert_eq!(body["events"][4]["session_id"], "child");
    assert_eq!(get("").0, 400);
    assert_eq!(get("%0A").0, 400);
    assert_eq!(get(&"x".repeat(257)).0, 400);
    assert_eq!(get("missing").0, 404);
    server.stop();
}
