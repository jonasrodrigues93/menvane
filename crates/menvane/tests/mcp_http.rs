use anyhow::Result;
use menvane::{config::AppConfig, mcp, paths::Paths, protocol, search, web};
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

fn setup() -> (tempfile::TempDir, Paths, AppConfig, Arc<Gateway>) {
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
    config.ui.port = 0;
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

#[test]
fn b1_initialize_returns_server_info_and_capabilities() {
    let (_temp, paths, config, gateway) = setup();
    let server = web::start(paths, config, Some(gateway), None).unwrap();
    let port = server.port();
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "test-client", "version": "1.0" }
        }
    });

    let mut resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .send_json(&init_req)
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.body_mut().read_json().unwrap();
    assert_eq!(body["id"], 1);
    assert_eq!(body["result"]["serverInfo"]["name"], "menvane");
    assert!(body["result"]["capabilities"]["tools"].is_object());
}

#[test]
fn b2_tools_list_over_http_equals_stdio_list() {
    let (_temp, paths, config, gateway) = setup();
    let server = web::start(paths.clone(), config.clone(), Some(gateway), None).unwrap();
    let port = server.port();
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();

    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 42,
        "method": "tools/list"
    });

    let mut resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .send_json(&list_req)
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    let http_body: Value = resp.body_mut().read_json().unwrap();

    let stdio_backend =
        mcp::SocketBackend { paths: &paths, timeout: std::time::Duration::from_millis(config.delivery.timeout_ms) };
    let stdio_resp = mcp::handle_message(&list_req, &stdio_backend).expect("stdio tools/list");
    assert_eq!(http_body["result"]["tools"], stdio_resp["result"]["tools"]);
}

#[test]
fn b3_tools_call_search_episodes_returns_same_text_as_core() {
    let (_temp, paths, config, gateway) = setup();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO turns(id, agent, session_id, machine, started_at_ms, ended_at_ms, end_reason) VALUES('e-1', 'agent', 's', 'm', 1000, 1000, 'session_end')",
            [],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO episodes(id, turn_id, title, objective, summary, body) VALUES('e-1', 'e-1', 'Test Ep', 'obj', 'Test summary', 'body')",
            [],
        )
        .unwrap();
    store.save_vector("e-1", "objective_document", &vector([1.0, 0.0]), "ready").unwrap();
    drop(store);

    let server = web::start(paths.clone(), config.clone(), Some(gateway.clone()), None).unwrap();
    let port = server.port();
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();

    let call_req = json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": {
            "name": "search_episodes",
            "arguments": { "query": "find test" }
        }
    });

    let mut resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .send_json(&call_req)
        .unwrap();

    assert_eq!(resp.status().as_u16(), 200);
    let http_body: Value = resp.body_mut().read_json().unwrap();
    let http_text = http_body["result"]["content"][0]["text"].as_str().expect("text string");

    let core_req = protocol::Request::Search { kind: "episodes".into(), query: "find test".into(), limit: None };
    let core_res = search::run(&paths, &config, &gateway, &core_req).unwrap();
    let core_text = core_res["text"].as_str().expect("core text string");

    assert_eq!(http_text, core_text);
}

#[test]
fn b4_notification_initialized_returns_202_empty_body() {
    let (_temp, paths, config, gateway) = setup();
    let server = web::start(paths, config, Some(gateway), None).unwrap();
    let port = server.port();
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();

    let notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });

    let mut resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .send_json(&notif)
        .unwrap();

    assert_eq!(resp.status().as_u16(), 202);
    let body_str = resp.body_mut().read_to_string().unwrap();
    assert!(body_str.is_empty(), "expected empty body, got: {body_str}");
}

#[test]
fn b5_methods_errors_and_batch_rejection() {
    let (_temp, paths, config, gateway) = setup();
    let server = web::start(paths, config, Some(gateway), None).unwrap();
    let port = server.port();
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();

    // GET /mcp -> 405 with Allow: POST
    let get_resp = client.get(&format!("http://127.0.0.1:{port}/mcp")).call().unwrap();
    assert_eq!(get_resp.status().as_u16(), 405);
    let allow = get_resp.headers().get("allow").and_then(|v| v.to_str().ok()).unwrap_or_default();
    assert!(allow.contains("POST"), "expected Allow header to contain POST, got: {allow}");

    // DELETE /mcp -> 405 with Allow: POST
    let del_resp = client.delete(&format!("http://127.0.0.1:{port}/mcp")).call().unwrap();
    assert_eq!(del_resp.status().as_u16(), 405);
    let allow_del = del_resp.headers().get("allow").and_then(|v| v.to_str().ok()).unwrap_or_default();
    assert!(allow_del.contains("POST"), "expected Allow header to contain POST, got: {allow_del}");

    // Invalid JSON -> JSON-RPC parse error (-32700) with HTTP 200
    let mut parse_err_resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .send("not json at all")
        .unwrap();
    assert_eq!(parse_err_resp.status().as_u16(), 200);
    let parse_err_body: Value = parse_err_resp.body_mut().read_json().unwrap();
    assert_eq!(parse_err_body["error"]["code"], -32700);

    // Unknown method -> -32601 with HTTP 200
    let mut unknown_resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .send_json(json!({"jsonrpc": "2.0", "id": 99, "method": "unknown/method"}))
        .unwrap();
    assert_eq!(unknown_resp.status().as_u16(), 200);
    let unknown_body: Value = unknown_resp.body_mut().read_json().unwrap();
    assert_eq!(unknown_body["id"], 99);
    assert_eq!(unknown_body["error"]["code"], -32601);

    // Batch array -> rejected with error
    let mut batch_resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .send_json(json!([{"jsonrpc": "2.0", "id": 1, "method": "ping"}]))
        .unwrap();
    assert_eq!(batch_resp.status().as_u16(), 200);
    let batch_body: Value = batch_resp.body_mut().read_json().unwrap();
    assert!(batch_body.get("error").is_some());
}

#[test]
fn b6_origin_validation() {
    let (_temp, paths, config, gateway) = setup();
    let server = web::start(paths, config, Some(gateway), None).unwrap();
    let port = server.port();
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();

    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});

    // Origin: http://evil.example -> 403
    let evil_resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .header("Origin", "http://evil.example")
        .send_json(&ping)
        .unwrap();
    assert_eq!(evil_resp.status().as_u16(), 403);

    // Origin: http://localhost:7710 (or server port) -> 200
    let ok_resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .header("Origin", &format!("http://localhost:{port}"))
        .send_json(&ping)
        .unwrap();
    assert_eq!(ok_resp.status().as_u16(), 200);

    // No Origin -> 200
    let no_origin_resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .send_json(&ping)
        .unwrap();
    assert_eq!(no_origin_resp.status().as_u16(), 200);
}

#[test]
fn b7_tool_call_unknown_tool_and_missing_gateway() {
    let (_temp, paths, config, gateway) = setup();
    let server = web::start(paths.clone(), config.clone(), Some(gateway), None).unwrap();
    let port = server.port();
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();

    // Unknown tool -> isError: true
    let unk_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "nonexistent_tool",
            "arguments": {}
        }
    });
    let mut unk_resp = client
        .post(&format!("http://127.0.0.1:{port}/mcp"))
        .header("Content-Type", "application/json")
        .send_json(&unk_req)
        .unwrap();
    assert_eq!(unk_resp.status().as_u16(), 200);
    let unk_body: Value = unk_resp.body_mut().read_json().unwrap();
    assert_eq!(unk_body["result"]["isError"], true);

    // Gateway missing -> isError: true, no panic
    let server_no_gw = web::start(paths, config, None, None).unwrap();
    let port_no_gw = server_no_gw.port();

    let call_ep = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "search_episodes",
            "arguments": { "query": "anything" }
        }
    });
    let mut no_gw_resp = client
        .post(&format!("http://127.0.0.1:{port_no_gw}/mcp"))
        .header("Content-Type", "application/json")
        .send_json(&call_ep)
        .unwrap();
    assert_eq!(no_gw_resp.status().as_u16(), 200);
    let no_gw_body: Value = no_gw_resp.body_mut().read_json().unwrap();
    assert_eq!(no_gw_body["result"]["isError"], true);
}
