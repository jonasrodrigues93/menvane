use anyhow::Result;
use menvane::{config::AppConfig, paths::Paths, web};
use menvane_gateway::{Gateway, ModelConfig, Transport};
use serde_json::{Value, json};
use std::sync::Arc;

struct FakeTransport;
impl Transport for FakeTransport {
    fn post(&self, _: &ModelConfig, _: &str, _: Value) -> Result<Value> {
        Ok(json!({"data":[{"embedding":[1.0, 0.0]}]}))
    }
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
fn d6_api_integrations_reports_mcp_connected_and_connect_disconnect_roundtrip() {
    let agent_temp = tempfile::tempdir().unwrap();
    // Point CODEX_HOME to a temporary directory for this test
    unsafe {
        std::env::set_var("CODEX_HOME", agent_temp.path());
    }

    let (_temp, paths, config, gateway) = setup();
    let server = web::start(paths, config, Some(gateway), None).unwrap();
    let base = format!("http://127.0.0.1:{}", server.port());

    // 1. Initial GET /api/integrations: codex should have mcp_connected == false
    let res = ureq::get(&format!("{base}/api/integrations")).call().unwrap();
    assert_eq!(res.status(), 200);
    let list: Value = res.into_body().read_json().unwrap();
    let codex_before = list.as_array().unwrap().iter().find(|a| a["name"] == "codex").expect("codex agent present");
    assert_eq!(codex_before["mcp_connected"], false, "initially mcp_connected should be false");

    // 2. POST /api/integrations/connect with agent = codex
    let connect_res = ureq::post(&format!("{base}/api/integrations/connect"))
        .send_json(json!({"agent": "codex", "force": true}))
        .unwrap();
    assert_eq!(connect_res.status(), 200);
    let rep: Value = connect_res.into_body().read_json().unwrap();
    assert_eq!(rep["ok"], true);

    // 3. GET /api/integrations: codex should now have mcp_connected == true
    let res2 = ureq::get(&format!("{base}/api/integrations")).call().unwrap();
    let list2: Value = res2.into_body().read_json().unwrap();
    let codex_after = list2.as_array().unwrap().iter().find(|a| a["name"] == "codex").unwrap();
    assert_eq!(codex_after["mcp_connected"], true, "after connect, mcp_connected must be true");

    // 4. POST /api/integrations/disconnect with agent = codex
    let disconnect_res =
        ureq::post(&format!("{base}/api/integrations/disconnect")).send_json(json!({"agent": "codex"})).unwrap();
    assert_eq!(disconnect_res.status(), 200);
    let rep2: Value = disconnect_res.into_body().read_json().unwrap();
    assert_eq!(rep2["ok"], true);
    assert_eq!(rep2["changed"], true);

    // 5. GET /api/integrations: codex should now have mcp_connected == false
    let res3 = ureq::get(&format!("{base}/api/integrations")).call().unwrap();
    let list3: Value = res3.into_body().read_json().unwrap();
    let codex_disc = list3.as_array().unwrap().iter().find(|a| a["name"] == "codex").unwrap();
    assert_eq!(codex_disc["mcp_connected"], false, "after disconnect, mcp_connected must be false");
}
