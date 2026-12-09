use anyhow::Result;
use menvane::{config::AppConfig, mcp, paths::Paths, protocol, search};
use menvane_gateway::{Gateway, ModelConfig, Transport, Vector};
use menvane_store::Store;
use serde_json::{Value, json};
use std::sync::Arc;

struct FakeTransport;
impl Transport for FakeTransport {
    fn post(&self, _: &ModelConfig, _: &str, _: Value) -> Result<Value> {
        Ok(json!({"data":[{"embedding":[1.0, 0.0]}]}))
    }
}

fn vector(values: [f32; 2]) -> Vector {
    Vector { model: "fake".into(), prefix: String::new(), dimension: 2, values: values.to_vec() }
}

fn fixture() -> (tempfile::TempDir, Paths, AppConfig, Arc<Gateway>) {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths {
        data_dir: temp.path().join("data"),
        config_dir: temp.path().join("config"),
        state_dir: temp.path().join("state"),
    };
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    std::fs::create_dir_all(&paths.state_dir).unwrap();
    std::fs::create_dir_all(paths.config_dir.join("prompts")).unwrap();
    std::fs::write(
        paths.config_dir.join("prompts/delivery_episodes.md"),
        "<menvane-episodes>\n{content}\n</menvane-episodes>",
    )
    .unwrap();
    let mut config = AppConfig::default();
    config.embeddings.base_url = "http://fake".into();
    config.embeddings.model = "fake".into();
    config.search.result_limit = 10;
    let gateway = Arc::new(
        Gateway::with_transport(
            config.embeddings.clone(),
            config.chat.clone(),
            config.embedding_prefixes.clone(),
            Arc::new(FakeTransport),
        )
        .unwrap(),
    );
    (temp, paths, config, gateway)
}

fn spawn_test_daemon(
    paths: &Paths,
    config: &AppConfig,
    gateway: Arc<Gateway>,
) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let socket = paths.socket();
    let _ = std::fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel();
    let paths_clone = paths.clone();
    let config_clone = config.clone();
    let handle = std::thread::spawn(move || {
        while stop_rx.try_recv().is_err() {
            match listener.accept() {
                Ok((stream, _)) => {
                    let paths_req = paths_clone.clone();
                    let config_req = config_clone.clone();
                    let gateway_req = gateway.clone();
                    std::thread::spawn(move || {
                        let Ok(line) = protocol::read_line(&stream) else { return };
                        let Ok(req) = serde_json::from_str::<protocol::Request>(&line) else { return };
                        let resp = match search::run(&paths_req, &config_req, &gateway_req, &req) {
                            Ok(val) => protocol::Response::data(val),
                            Err(err) => protocol::Response::error(err),
                        };
                        let _ = protocol::write_json(&stream, &resp);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        let _ = std::fs::remove_file(paths_clone.socket());
    });
    (stop_tx, handle)
}

#[test]
fn a1_render_episode_entry_is_two_lines_and_collapses_whitespace() {
    let rendered = menvane_engine::delivery::render_entry(&menvane_engine::delivery::Entry {
        id: "e-5kwmet",
        title: "  Deploy \n Router   service  ",
        date_ms: 1_792_281_600_000,
        project: None,
        host: None,
        summary: "  Router was configured \n on port 5050.   \t Worked well. ",
        score: None,
    });
    assert_eq!(rendered.lines().count(), 2);
    let mut lines = rendered.lines();
    assert_eq!(lines.next().unwrap(), "[e-5kwmet] Deploy Router service (2026-10-18)");
    assert_eq!(lines.next().unwrap(), "Router was configured on port 5050. Worked well.");
}

#[test]
fn a2_render_score_variant_appends_score_to_line_1() {
    let ep = menvane_engine::delivery::render_entry(&menvane_engine::delivery::Entry {
        id: "e-5kwmet",
        title: "Title of the episode",
        date_ms: 1_792_281_600_000,
        project: Some("owner/repo"),
        host: Some("abcdef12"),
        summary: "Summary of the episode on one line.",
        score: Some(0.834),
    });
    assert_eq!(ep.lines().count(), 2);
    let mut ep_lines = ep.lines();
    assert_eq!(ep_lines.next().unwrap(), "[e-5kwmet] Title of the episode (2026-10-18 · owner/repo · abcdef12) · 0.83");
    assert_eq!(ep_lines.next().unwrap(), "Summary of the episode on one line.");
}

#[test]
fn a3_search_episodes_ordered_by_cosine_desc_then_id_asc_ignoring_timestamp() {
    let (_temp, paths, config, gateway) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();

    // 3 episodes:
    // e-top: cosine = 1.0 (vector [1.0, 0.0]), timestamp = 10
    // e-b:   cosine ~ 0.7071 (vector [0.7071, 0.7071]), timestamp = 5_000_000 (newer)
    // e-a:   cosine ~ 0.7071 (vector [0.7071, 0.7071]), timestamp = 1_000_000 (older)
    for (id, ts, title, summary, vec) in [
        ("e-b", 5_000_000, "B title", "B summary", [0.6, 0.8]),
        ("e-a", 1_000_000, "A title", "A summary", [0.6, 0.8]),
        ("e-top", 10, "Top title", "Top summary", [1.0, 0.0]),
    ] {
        store
            .connection()
            .execute(
                "INSERT INTO turns(id, agent, session_id, machine, started_at_ms, ended_at_ms, end_reason) VALUES(?1, 'agent', 's', 'm', ?2, ?2, 'session_end')",
                rusqlite::params![id, ts],
            )
            .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO episodes(id, turn_id, title, objective, summary, body) VALUES(?1, ?1, ?2, 'obj', ?3, 'body')",
                rusqlite::params![id, title, summary],
            )
            .unwrap();
        store.save_vector(id, "objective_document", &vector(vec), "ready").unwrap();
    }

    let req = protocol::Request::Search { kind: "episodes".into(), query: "query".into(), limit: None };
    let res = search::run(&paths, &config, &gateway, &req).unwrap();
    let hits = res["hits"].as_array().expect("hits array");
    let ids: Vec<&str> = hits.iter().map(|h| h["id"].as_str().unwrap()).collect();

    // e-top first (highest score), then e-a before e-b (equal score, tiebreak id asc, newer ts ignored)
    assert_eq!(ids, vec!["e-top", "e-a", "e-b"]);
    assert_eq!(hits[0]["title"], "Top title");
    assert_eq!(hits[0]["summary"], "Top summary");
    assert_eq!(hits[0]["date_ms"], 10);
}

#[test]
fn a4_search_episodes_searches_across_projects_and_honors_limit() {
    let (_temp, paths, mut config, gateway) = fixture();
    config.search.result_limit = 10;
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();

    for (id, proj) in [("e-1", Some("proj-alpha")), ("e-2", Some("proj-beta")), ("e-3", None)] {
        store
            .connection()
            .execute(
                "INSERT INTO turns(id, agent, session_id, project_id, machine, started_at_ms, ended_at_ms, end_reason) VALUES(?1, 'agent', 's', ?2, 'm', 10, 10, 'session_end')",
                rusqlite::params![id, proj],
            )
            .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO episodes(id, turn_id, title, objective, summary, body) VALUES(?1, ?1, 't', 'o', 's', 'b')",
                rusqlite::params![id],
            )
            .unwrap();
        store.save_vector(id, "objective_document", &vector([1.0, 0.0]), "ready").unwrap();
    }

    // Limit 2 honored across different projects
    let req2 = protocol::Request::Search { kind: "episodes".into(), query: "query".into(), limit: Some(2) };
    let res2 = search::run(&paths, &config, &gateway, &req2).unwrap();
    assert_eq!(res2["hits"].as_array().unwrap().len(), 2);

    // Limit None returns all 3 from different projects
    let req_all = protocol::Request::Search { kind: "episodes".into(), query: "query".into(), limit: None };
    let res_all = search::run(&paths, &config, &gateway, &req_all).unwrap();
    assert_eq!(res_all["hits"].as_array().unwrap().len(), 3);
}

#[test]
fn a6_tools_list_returns_episode_tools_with_natural_language_query() {
    let (_temp, paths, config, _gateway) = fixture();
    let backend =
        mcp::SocketBackend { paths: &paths, timeout: std::time::Duration::from_millis(config.delivery.timeout_ms) };
    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
    });
    let res = mcp::handle_message(&list_req, &backend).expect("response");
    let tools = res["result"]["tools"].as_array().expect("tools array");

    let tool_names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(tool_names, vec!["search_episodes", "get_episode", "open_turn"]);

    let tool = tools.iter().find(|t| t["name"] == "search_episodes").unwrap();
    let query_desc = tool["inputSchema"]["properties"]["query"]["description"].as_str().unwrap();
    assert!(
        query_desc.to_lowercase().contains("natural language"),
        "tool search_episodes query description must mention 'natural language': {query_desc}"
    );
}

#[test]
fn a7_get_episode_and_unknown_ids() {
    let (_temp, paths, config, gateway) = fixture();
    let (stop_tx, daemon_thread) = spawn_test_daemon(&paths, &config, gateway.clone());

    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO turns(id, agent, session_id, project_id, machine, started_at_ms, ended_at_ms, end_reason) VALUES('e-known', 'codex', 's-1', 'my-project', 'm', 1700000000000, 1700000000000, 'session_end')",
            [],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO episodes(id, turn_id, title, objective, summary, body) VALUES('e-known', 'e-known', 'Known Episode', 'Set up project', 'Episode summary.', '## Details\nBody content.')",
            [],
        )
        .unwrap();

    let backend =
        mcp::SocketBackend { paths: &paths, timeout: std::time::Duration::from_millis(config.delivery.timeout_ms) };

    // get_episode on known id
    let get_ep_msg = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "get_episode",
            "arguments": { "id": "e-known" }
        }
    });
    let ep_res = mcp::handle_message(&get_ep_msg, &backend).unwrap();
    let ep_text = ep_res["result"]["content"][0]["text"].as_str().unwrap();
    let first_line = ep_text.lines().next().unwrap();
    assert!(first_line.contains("[e-known] Known Episode"));
    assert!(first_line.contains("codex"));
    assert!(first_line.contains("my-project"));
    assert!(ep_text.contains("title: Known Episode"));
    assert!(ep_text.contains("summary: Episode summary."));
    assert!(ep_text.contains("## Details\nBody content."));
    assert!(!ep_res["result"]["isError"].as_bool().unwrap_or(false));

    // get_episode on unknown id
    let unk_ep_msg = json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {
            "name": "get_episode",
            "arguments": { "id": "e-missing" }
        }
    });
    let unk_ep_res = mcp::handle_message(&unk_ep_msg, &backend).unwrap();
    assert_eq!(unk_ep_res["result"]["isError"], true);

    let _ = stop_tx.send(());
    let _ = daemon_thread.join();
}

#[test]
fn a8_tools_call_for_search_returns_rendered_index_not_json() {
    let (_temp, paths, config, gateway) = fixture();
    let (stop_tx, daemon_thread) = spawn_test_daemon(&paths, &config, gateway.clone());

    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO turns(id, agent, session_id, machine, started_at_ms, ended_at_ms, end_reason) VALUES('e-search', 'agent', 's', 'm', 1700000000000, 1700000000000, 'session_end')",
            [],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO episodes(id, turn_id, title, objective, summary, body) VALUES('e-search', 'e-search', 'Search Episode', 'Obj', 'Summary of search episode', 'Body')",
            [],
        )
        .unwrap();
    store.save_vector("e-search", "objective_document", &vector([1.0, 0.0]), "ready").unwrap();

    let backend =
        mcp::SocketBackend { paths: &paths, timeout: std::time::Duration::from_millis(config.delivery.timeout_ms) };

    // tools/call search_episodes
    let call_ep = json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": {
            "name": "search_episodes",
            "arguments": { "query": "something" }
        }
    });
    let ep_res = mcp::handle_message(&call_ep, &backend).unwrap();
    let ep_text = ep_res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ep_text.contains("[e-search] Search Episode ("));
    assert!(ep_text.contains("· 1.00\nSummary of search episode"));
    assert!(!ep_text.contains("\"id\":\"e-search\""));

    let _ = stop_tx.send(());
    let _ = daemon_thread.join();
}
