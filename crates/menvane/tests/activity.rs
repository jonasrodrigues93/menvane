//! Episodes in action: the deliveries of prompts and session starts, and the "opened" mark derived from the
//! agent's `get_episode` calls.
use menvane::{activity, config::AppConfig, paths::Paths, web};
use menvane_core::{Episode, EventKind, TranscriptEvent};
use menvane_store::{DeliveryChannel, DeliveryRecord, McpCallRow, Store};
use serde_json::{Value, json};

const T0: i64 = 1_000;

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("events.db")).unwrap();
    (dir, store)
}

fn add_episode(store: &mut Store, id: &str, project: Option<(&str, &str)>) {
    store
        .connection()
        .execute(
            "INSERT INTO turns(id, agent, session_id, project_id, project_name, machine, started_at_ms, ended_at_ms, end_reason) VALUES(?1, 'codex', 'origin', ?2, ?3, 'm', 1700000000000, 1700000000000, 'session_end')",
            rusqlite::params![id, project.map(|p| p.0), project.map(|p| p.1)],
        )
        .unwrap();
    let episode = Episode {
        title: format!("Title {id}"),
        objective: "Objective".into(),
        summary: format!("Summary of {id}."),
        body: "body".into(),
    };
    store.save_episode(id, &episode).unwrap();
}

fn components_json(cos: f64, gate: bool, left_out: Option<&str>) -> String {
    json!({"best_cosine": cos, "bm25": 0.0, "rrf": 0.0, "project_boost": 0.0, "host_boost": 0.0, "score": cos, "gate": gate, "left_out": left_out}).to_string()
}

/// Logs one candidate of a prompt (`channel` prompt) or of a session start (`channel` start).
fn log(
    store: &mut Store,
    session: &str,
    at: i64,
    channel: DeliveryChannel,
    prompt: &str,
    episode: &str,
    injected: bool,
) {
    let json = (channel == DeliveryChannel::Prompt)
        .then(|| components_json(0.9, injected, (!injected).then_some("over_limit")));
    store
        .record_deliveries(&[DeliveryRecord {
            agent: "codex",
            session_id: session,
            prompt,
            delivered_at_ms: at,
            channel,
            episode_id: episode,
            injected,
            components: json,
        }])
        .unwrap();
}

fn tool_call(store: &mut Store, session: &str, at: i64, content: &str) {
    store
        .append(&[TranscriptEvent {
            source_key: format!("call-{session}-{at}-{content}"),
            agent: "codex".into(),
            session_id: session.into(),
            parent_session_id: None,
            project_id: None,
            project_name: None,
            cwd: None,
            machine: "m".into(),
            occurred_at_ms: at,
            kind: EventKind::ToolCall,
            content: content.into(),
            tool_call_id: None,
        }])
        .unwrap();
}

/// The candidate `episode` of the first prompt group of `session`, as activity lists it.
fn candidate(activity: &Value, session: &str, episode: &str) -> Value {
    activity
        .as_array()
        .unwrap()
        .iter()
        .filter(|group| group["session_id"] == session)
        .flat_map(|group| group["candidates"].as_array().unwrap().clone())
        .find(|c| c["episode_id"] == episode)
        .unwrap_or_else(|| panic!("{episode} not listed in {session}: {activity}"))
}

#[test]
fn a_later_get_episode_call_marks_the_entry_opened_also_with_an_agent_prefixed_name() {
    let (_temp, mut store) = store();
    add_episode(&mut store, "e-a", None);
    add_episode(&mut store, "e-b", None);
    log(&mut store, "plain", T0, DeliveryChannel::Prompt, "p", "e-a", true);
    log(&mut store, "prefixed", T0, DeliveryChannel::Prompt, "p", "e-a", true);
    tool_call(&mut store, "plain", T0 + 5, "get_episode {\"id\": \"e-a\"}");
    tool_call(&mut store, "prefixed", T0 + 5, "mcp__menvane__get_episode {\"id\":\"e-a\"}");

    let found = activity::activity(&store, 10, false).unwrap();
    assert_eq!(candidate(&found, "plain", "e-a")["opened"], true);
    assert_eq!(candidate(&found, "prefixed", "e-a")["opened"], true);
}

#[test]
fn unrelated_calls_and_fetches_of_other_episodes_do_not_mark_it() {
    let (_temp, mut store) = store();
    add_episode(&mut store, "e-a", None);
    add_episode(&mut store, "e-b", None);
    log(&mut store, "s", T0, DeliveryChannel::Prompt, "p", "e-a", true);
    log(&mut store, "s", T0, DeliveryChannel::Prompt, "p", "e-b", true);
    tool_call(&mut store, "s", T0 + 1, "Bash {\"command\":\"get_episode e-a\"}");
    tool_call(&mut store, "s", T0 + 2, "mcp__menvane__get_episode {\"id\":\"e-b\"}");
    tool_call(&mut store, "s", T0 - 1, "mcp__menvane__get_episode {\"id\":\"e-a\"}");
    tool_call(&mut store, "other-session", T0 + 3, "mcp__menvane__get_episode {\"id\":\"e-a\"}");

    let found = activity::activity(&store, 10, false).unwrap();
    assert_eq!(candidate(&found, "s", "e-a")["opened"], false);
    assert_eq!(candidate(&found, "s", "e-b")["opened"], true);
}

#[test]
fn activity_lists_prompts_and_session_starts_newest_first_with_their_candidates() {
    let (_temp, mut store) = store();
    add_episode(&mut store, "e-a", Some(("git:x", "owner/repo")));
    add_episode(&mut store, "e-b", None);
    log(&mut store, "s", T0, DeliveryChannel::Start, "", "e-a", true);
    log(&mut store, "s", T0 + 10, DeliveryChannel::Prompt, "qual a porta?", "e-a", true);
    log(&mut store, "s", T0 + 10, DeliveryChannel::Prompt, "qual a porta?", "e-b", false);
    store.record_session_start("codex", "s", T0, Some(("git:x", "owner/repo")), "index text").unwrap();

    let found = activity::activity(&store, 10, false).unwrap();
    let groups = found.as_array().unwrap();
    assert_eq!(groups.len(), 2, "{found}");
    assert_eq!(groups[0]["kind"], "prompt");
    assert_eq!(groups[0]["prompt"], "qual a porta?");
    assert_eq!(groups[1]["kind"], "session_start");
    assert_eq!(groups[1]["text"], "index text");
    assert_eq!(groups[1]["project_name"], "owner/repo");

    let injected = candidate(&found, "s", "e-a");
    assert_eq!(injected["title"], "Title e-a");
    assert_eq!(injected["project_name"], "owner/repo");
    assert_eq!(injected["injected"], true);
    assert_eq!(injected["gate"], true);
    assert_eq!(injected["left_out"], Value::Null);
    assert!(injected["components"]["best_cosine"].is_f64());
    let left_out =
        groups[0]["candidates"].as_array().unwrap().iter().find(|c| c["episode_id"] == "e-b").unwrap().clone();
    assert_eq!((left_out["injected"].clone(), left_out["left_out"].clone()), (json!(false), json!("over_limit")));

    let limited = activity::activity(&store, 1, false).unwrap();
    assert_eq!(limited.as_array().unwrap().len(), 1);
    assert_eq!(limited[0]["kind"], "prompt");
}

#[test]
fn dashboard_figures_match_a_hand_computed_fixture() {
    let (_temp, mut store) = store();
    add_episode(&mut store, "e-1", None);
    add_episode(&mut store, "e-2", None);
    add_episode(&mut store, "e-3", None);
    add_episode(&mut store, "e-4", None);
    // Session s1: prompt at T0 injects e-1 and leaves e-2 out; a second prompt injects nothing.
    log(&mut store, "s1", T0, DeliveryChannel::Prompt, "a", "e-1", true);
    log(&mut store, "s1", T0, DeliveryChannel::Prompt, "a", "e-2", false);
    log(&mut store, "s1", T0 + 2_000, DeliveryChannel::Prompt, "b", "e-3", false);
    // Session s2: prompt at T0 + 3000 injects e-1 again (another session).
    log(&mut store, "s2", T0 + 3_000, DeliveryChannel::Prompt, "c", "e-1", true);
    // Session s3: session start injects e-4.
    log(&mut store, "s3", T0 + 500, DeliveryChannel::Start, "", "e-4", true);
    // Opened: e-1 in s1 (after T0), e-4 in s3 (after T0 + 500). Not e-1 in s2.
    tool_call(&mut store, "s1", T0 + 100, "mcp__menvane__get_episode {\"id\":\"e-1\"}");
    tool_call(&mut store, "s3", T0 + 900, "mcp__menvane__get_episode {\"id\":\"e-4\"}");

    let figures = activity::summary(&store).unwrap();
    assert_eq!(figures["prompts"], 3, "{figures}");
    assert_eq!(figures["prompts_with_injection"], 2, "{figures}");
    assert_eq!(figures["injected"], 3, "{figures}");
    assert_eq!(figures["opened"], 2, "{figures}");
    assert!((figures["open_rate"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-9, "{figures}");
}

#[test]
fn api_returns_the_activity_shape_and_the_dashboard_figures() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let mut store = Store::open(&data_dir.join("events.db")).unwrap();
    add_episode(&mut store, "e-1", Some(("git:x", "owner/repo")));
    log(&mut store, "s", T0 + 10, DeliveryChannel::Prompt, "pergunta", "e-1", true);
    tool_call(&mut store, "s", T0 + 20, "mcp__menvane__get_episode {\"id\":\"e-1\"}");
    drop(store);

    let paths = Paths { data_dir, state_dir: dir.path().join("state"), config_dir: dir.path().join("config") };
    let mut config = AppConfig::default();
    config.ui.port = 0;
    let mut server = web::start(paths, config, None, None).unwrap();
    let agent = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();
    let mut response = agent.get(&format!("http://127.0.0.1:{}/api/activity", server.port())).call().unwrap();
    let body: Value = response.body_mut().read_json().unwrap();
    let group = &body[0];
    assert_eq!(group["kind"], "prompt");
    assert_eq!(group["agent"], "codex");
    assert_eq!(group["session_id"], "s");
    assert_eq!(group["prompt"], "pergunta");
    assert_eq!(group["delivered_at_ms"], T0 + 10);
    let entry = &group["candidates"][0];
    assert_eq!(entry["episode_id"], "e-1");
    assert_eq!(entry["title"], "Title e-1");
    assert_eq!(entry["project_name"], "owner/repo");
    assert_eq!(entry["injected"], true);
    assert_eq!(entry["opened"], true);
    assert!(entry["components"].is_object());

    let mut response = agent.get(&format!("http://127.0.0.1:{}/api/dashboard", server.port())).call().unwrap();
    let dashboard: Value = response.body_mut().read_json().unwrap();
    assert_eq!(dashboard["deliveries"]["prompts"], 1);
    assert_eq!(dashboard["deliveries"]["prompts_with_injection"], 1);
    assert_eq!(dashboard["deliveries"]["open_rate"], 1.0);
    server.stop();
}

#[test]
fn mcp_calls_are_listed_with_the_session_id_or_empty() {
    let (_dir, store) = store();
    let call = |at_ms, client: &str, session: &str, tool: &str, arguments: &str, ok, result: &str| {
        McpCallRow {
        id: 0,
        at_ms,
        client: client.into(),
        mcp_session: session.into(),
        tool: tool.into(),
        arguments: arguments.into(),
        ok,
        result: result.into(),
        params: json!({"name": tool, "arguments": serde_json::from_str::<Value>(arguments).unwrap(), "_meta": {"progressToken": 3}}).to_string(),
        response: json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": result}]}}).to_string(),
    }
    };
    store
        .record_mcp_call(&call(
            T0,
            "claude-code/2",
            "mv-1",
            "search_episodes",
            r#"{"query":"porta"}"#,
            true,
            "[e-a] Título",
        ))
        .unwrap();
    store
        .record_mcp_call(&call(T0 + 5, "codex/1", "", "get_episode", r#"{"id":"e-x"}"#, false, "não encontrado"))
        .unwrap();

    let out = activity::activity(&store, 10, false).unwrap();
    let calls: Vec<&Value> = out.as_array().unwrap().iter().filter(|e| e["kind"] == "mcp_call").collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["tool"], "get_episode");
    assert_eq!(calls[0]["mcp_session"], "");
    assert_eq!(calls[0]["ok"], false);
    assert_eq!(calls[1]["mcp_session"], "mv-1");
    assert_eq!(calls[1]["arguments"]["query"], "porta");
    assert_eq!(calls[1]["result"], "[e-a] Título");
    assert_eq!(calls[1]["params"]["_meta"]["progressToken"], 3);
    assert_eq!(calls[1]["response"]["result"]["content"][0]["text"], "[e-a] Título");
}

#[test]
fn only_injected_filters_in_the_query_so_the_limit_counts_shown_entries() {
    let (_temp, mut store) = store();
    add_episode(&mut store, "e-a", None);
    log(&mut store, "s", T0, DeliveryChannel::Prompt, "com injeção", "e-a", true);
    for i in 1..=3 {
        log(&mut store, "s", T0 + i, DeliveryChannel::Prompt, &format!("sem injeção {i}"), "e-a", false);
    }

    let found = activity::activity(&store, 2, true).unwrap();
    let groups = found.as_array().unwrap();
    assert_eq!(groups.len(), 1, "{found}");
    assert_eq!(groups[0]["prompt"], "com injeção");
    assert_eq!(activity::activity(&store, 2, false).unwrap().as_array().unwrap().len(), 2);
}
