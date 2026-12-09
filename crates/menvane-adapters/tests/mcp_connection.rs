use menvane_adapters::{Adapter, Antigravity, ClaudeCode, Codex, ConnectCtx, Opencode};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

fn ctx(mcp_url: &str) -> ConnectCtx {
    ConnectCtx {
        bin: PathBuf::from("/opt/menvane"),
        socket: PathBuf::from("/tmp/m.sock"),
        mcp_url: mcp_url.to_string(),
    }
}

// -----------------------------------------------------------------------------
// D1: connect on a config with unrelated keys -> menvane MCP entry present with
// exact URL, unrelated keys intact, .menvane.bak created once.
// -----------------------------------------------------------------------------

#[test]
fn d1_claude_code_connect_preserves_unrelated_and_creates_backup() {
    let dir = tempfile::tempdir().unwrap();
    let a = ClaudeCode::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    fs::write(&mcp_path, r#"{"theme":"dark","model":"opus"}"#).unwrap();

    let rep = a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(rep.backup.is_some());

    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["theme"], "dark");
    assert_eq!(doc["model"], "opus");
    assert_eq!(
        doc["mcpServers"]["menvane"],
        json!({
            "type": "http",
            "url": "http://127.0.0.1:7710/mcp"
        })
    );

    let bak = mcp_path.with_file_name(".claude.json.menvane.bak");
    assert!(bak.exists());
    let bak_doc: Value = serde_json::from_str(&fs::read_to_string(&bak).unwrap()).unwrap();
    assert_eq!(bak_doc, json!({"theme":"dark","model":"opus"}));
}

#[test]
fn d1_codex_connect_preserves_unrelated_and_creates_backup() {
    let dir = tempfile::tempdir().unwrap();
    let a = Codex::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    let initial = "[notice]\nhide_full_access_warning = true\n";
    fs::write(&mcp_path, initial).unwrap();

    let rep = a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(rep.backup.is_some());

    let content = fs::read_to_string(&mcp_path).unwrap();
    let table: toml::Table = content.parse().unwrap();
    assert_eq!(table["notice"]["hide_full_access_warning"].as_bool(), Some(true));
    assert_eq!(table["mcp_servers"]["menvane"]["url"].as_str(), Some("http://127.0.0.1:7710/mcp"));

    let bak = mcp_path.with_file_name("config.toml.menvane.bak");
    assert!(bak.exists());
    assert_eq!(fs::read_to_string(&bak).unwrap(), initial);
}

#[test]
fn d1_opencode_connect_preserves_unrelated_and_creates_backup() {
    let dir = tempfile::tempdir().unwrap();
    let a = Opencode::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    fs::write(&mcp_path, r#"{"theme":"nord","autoupdate":false}"#).unwrap();

    let rep = a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(rep.backup.is_some());

    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["theme"], "nord");
    assert_eq!(doc["autoupdate"], false);
    assert_eq!(
        doc["mcp"]["menvane"],
        json!({
            "type": "remote",
            "url": "http://127.0.0.1:7710/mcp",
            "enabled": true
        })
    );

    let bak = mcp_path.with_file_name("opencode.json.menvane.bak");
    assert!(bak.exists());
    let bak_doc: Value = serde_json::from_str(&fs::read_to_string(&bak).unwrap()).unwrap();
    assert_eq!(bak_doc, json!({"theme":"nord","autoupdate":false}));
}

#[test]
fn d1_antigravity_connect_preserves_unrelated_and_creates_backup() {
    let dir = tempfile::tempdir().unwrap();
    let a = Antigravity::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    fs::write(&mcp_path, r#"{"mcpServers":{"sqlite":{"command":"sqlite3"}}}"#).unwrap();

    let rep = a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(rep.backup.is_some());

    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcpServers"]["sqlite"]["command"], "sqlite3");
    assert_eq!(
        doc["mcpServers"]["menvane"],
        json!({
            "url": "http://127.0.0.1:7710/mcp"
        })
    );

    let bak = mcp_path.with_file_name("mcp_config.json.menvane.bak");
    assert!(bak.exists());
    let bak_doc: Value = serde_json::from_str(&fs::read_to_string(&bak).unwrap()).unwrap();
    assert_eq!(bak_doc, json!({"mcpServers":{"sqlite":{"command":"sqlite3"}}}));
}

// -----------------------------------------------------------------------------
// D2: connect twice -> identical file (idempotent); URL change updates entry
// -----------------------------------------------------------------------------

#[test]
fn d2_claude_code_connect_idempotent_and_url_change() {
    let dir = tempfile::tempdir().unwrap();
    let a = ClaudeCode::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_path();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let first = fs::read_to_string(&mcp_path).unwrap();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let second = fs::read_to_string(&mcp_path).unwrap();
    assert_eq!(first, second, "connecting twice is idempotent");

    a.connect(&ctx("http://127.0.0.1:7711/mcp"), true).unwrap();
    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcpServers"]["menvane"]["url"], "http://127.0.0.1:7711/mcp");
}

#[test]
fn d2_codex_connect_idempotent_and_url_change() {
    let dir = tempfile::tempdir().unwrap();
    let a = Codex::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let first = fs::read_to_string(&mcp_path).unwrap();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let second = fs::read_to_string(&mcp_path).unwrap();
    assert_eq!(first, second, "connecting twice is idempotent");

    a.connect(&ctx("http://127.0.0.1:7711/mcp"), true).unwrap();
    let table: toml::Table = fs::read_to_string(&mcp_path).unwrap().parse().unwrap();
    assert_eq!(table["mcp_servers"]["menvane"]["url"].as_str(), Some("http://127.0.0.1:7711/mcp"));
}

#[test]
fn d2_opencode_connect_idempotent_and_url_change() {
    let dir = tempfile::tempdir().unwrap();
    let a = Opencode::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let first = fs::read_to_string(&mcp_path).unwrap();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let second = fs::read_to_string(&mcp_path).unwrap();
    assert_eq!(first, second, "connecting twice is idempotent");

    a.connect(&ctx("http://127.0.0.1:7711/mcp"), true).unwrap();
    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcp"]["menvane"]["url"], "http://127.0.0.1:7711/mcp");
}

#[test]
fn d2_antigravity_connect_idempotent_and_url_change() {
    let dir = tempfile::tempdir().unwrap();
    let a = Antigravity::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let first = fs::read_to_string(&mcp_path).unwrap();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let second = fs::read_to_string(&mcp_path).unwrap();
    assert_eq!(first, second, "connecting twice is idempotent");

    a.connect(&ctx("http://127.0.0.1:7711/mcp"), true).unwrap();
    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcpServers"]["menvane"]["url"], "http://127.0.0.1:7711/mcp");
}

// -----------------------------------------------------------------------------
// D3: disconnect removes only menvane MCP entry (and hooks) and restores
// unrelated content exactly; second disconnect returns false.
// -----------------------------------------------------------------------------

#[test]
fn d3_claude_code_disconnect_restores_unrelated_and_second_returns_false() {
    let dir = tempfile::tempdir().unwrap();
    let a = ClaudeCode::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    fs::write(&mcp_path, r#"{"theme":"dark"}"#).unwrap();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(a.disconnect().unwrap());

    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc, json!({"theme":"dark"}));

    assert!(!a.disconnect().unwrap());
}

#[test]
fn d3_codex_disconnect_restores_unrelated_and_second_returns_false() {
    let dir = tempfile::tempdir().unwrap();
    let a = Codex::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    let initial = "[notice]\nhide_full_access_warning = true\n";
    fs::write(&mcp_path, initial).unwrap();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(a.disconnect().unwrap());

    let table: toml::Table = fs::read_to_string(&mcp_path).unwrap().parse().unwrap();
    assert_eq!(table["notice"]["hide_full_access_warning"].as_bool(), Some(true));
    assert!(table.get("mcp_servers").is_none());

    assert!(!a.disconnect().unwrap());
}

#[test]
fn d3_opencode_disconnect_restores_unrelated_and_second_returns_false() {
    let dir = tempfile::tempdir().unwrap();
    let a = Opencode::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    fs::write(&mcp_path, r#"{"theme":"nord"}"#).unwrap();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(a.disconnect().unwrap());

    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc, json!({"theme":"nord"}));

    assert!(!a.disconnect().unwrap());
}

#[test]
fn d3_antigravity_disconnect_restores_unrelated_and_second_returns_false() {
    let dir = tempfile::tempdir().unwrap();
    let a = Antigravity::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    fs::write(&mcp_path, r#"{"mcpServers":{"sqlite":{"command":"sqlite3"}}}"#).unwrap();

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(a.disconnect().unwrap());

    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc, json!({"mcpServers":{"sqlite":{"command":"sqlite3"}}}));

    assert!(!a.disconnect().unwrap());
}

// -----------------------------------------------------------------------------
// D4: mcp_connected() is true only when entry exists with current URL.
// -----------------------------------------------------------------------------

#[test]
fn d4_claude_code_mcp_connected_requires_current_url() {
    let dir = tempfile::tempdir().unwrap();
    let a = ClaudeCode::with_dir(dir.path().to_path_buf()).with_mcp_url("http://127.0.0.1:7710/mcp");
    assert!(!a.mcp_connected().unwrap());

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(a.mcp_connected().unwrap());

    let other_url_adapter = ClaudeCode::with_dir(dir.path().to_path_buf()).with_mcp_url("http://127.0.0.1:8888/mcp");
    assert!(!other_url_adapter.mcp_connected().unwrap());
}

#[test]
fn d4_codex_mcp_connected_requires_current_url() {
    let dir = tempfile::tempdir().unwrap();
    let a = Codex::with_dir(dir.path().to_path_buf()).with_mcp_url("http://127.0.0.1:7710/mcp");
    assert!(!a.mcp_connected().unwrap());

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(a.mcp_connected().unwrap());

    let other_url_adapter = Codex::with_dir(dir.path().to_path_buf()).with_mcp_url("http://127.0.0.1:8888/mcp");
    assert!(!other_url_adapter.mcp_connected().unwrap());
}

#[test]
fn d4_opencode_mcp_connected_requires_current_url() {
    let dir = tempfile::tempdir().unwrap();
    let a = Opencode::with_dir(dir.path().to_path_buf()).with_mcp_url("http://127.0.0.1:7710/mcp");
    assert!(!a.mcp_connected().unwrap());

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(a.mcp_connected().unwrap());

    let other_url_adapter = Opencode::with_dir(dir.path().to_path_buf()).with_mcp_url("http://127.0.0.1:8888/mcp");
    assert!(!other_url_adapter.mcp_connected().unwrap());
}

#[test]
fn d4_antigravity_mcp_connected_requires_current_url() {
    let dir = tempfile::tempdir().unwrap();
    let a = Antigravity::with_dir(dir.path().to_path_buf()).with_mcp_url("http://127.0.0.1:7710/mcp");
    assert!(!a.mcp_connected().unwrap());

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(a.mcp_connected().unwrap());

    let other_url_adapter = Antigravity::with_dir(dir.path().to_path_buf()).with_mcp_url("http://127.0.0.1:8888/mcp");
    assert!(!other_url_adapter.mcp_connected().unwrap());
}

// -----------------------------------------------------------------------------
// D5: connect on a missing config file creates it with valid syntax.
// -----------------------------------------------------------------------------

#[test]
fn d5_claude_code_connect_missing_config() {
    let dir = tempfile::tempdir().unwrap();
    let a = ClaudeCode::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_path();
    assert!(!mcp_path.exists());

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(mcp_path.exists());
    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcpServers"]["menvane"]["url"], "http://127.0.0.1:7710/mcp");
}

#[test]
fn d5_codex_connect_missing_config() {
    let dir = tempfile::tempdir().unwrap();
    let a = Codex::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    assert!(!mcp_path.exists());

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(mcp_path.exists());
    let table: toml::Table = fs::read_to_string(&mcp_path).unwrap().parse().unwrap();
    assert_eq!(table["mcp_servers"]["menvane"]["url"].as_str(), Some("http://127.0.0.1:7710/mcp"));
}

#[test]
fn d5_opencode_connect_missing_config() {
    let dir = tempfile::tempdir().unwrap();
    let a = Opencode::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    assert!(!mcp_path.exists());

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(mcp_path.exists());
    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcp"]["menvane"]["url"], "http://127.0.0.1:7710/mcp");
}

#[test]
fn d5_antigravity_connect_missing_config() {
    let dir = tempfile::tempdir().unwrap();
    let a = Antigravity::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    assert!(!mcp_path.exists());

    a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    assert!(mcp_path.exists());
    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcpServers"]["menvane"]["url"], "http://127.0.0.1:7710/mcp");
}

// -----------------------------------------------------------------------------
// D7: a user's own pre-existing menvane entry with different URL is replaced
// only when force is true; otherwise reported in notes and left unchanged.
// -----------------------------------------------------------------------------

#[test]
fn d7_claude_code_pre_existing_different_url_replaced_only_with_force() {
    let dir = tempfile::tempdir().unwrap();
    let a = ClaudeCode::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    fs::write(&mcp_path, r#"{"mcpServers":{"menvane":{"type":"http","url":"http://127.0.0.1:9999/mcp"}}}"#).unwrap();

    let rep = a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcpServers"]["menvane"]["url"], "http://127.0.0.1:9999/mcp", "entry left unchanged without force");
    assert!(rep.notes.as_deref().unwrap_or("").contains("force"));

    let rep_forced = a.connect(&ctx("http://127.0.0.1:7710/mcp"), true).unwrap();
    let doc2: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc2["mcpServers"]["menvane"]["url"], "http://127.0.0.1:7710/mcp", "entry replaced with force");
    assert!(rep_forced.backup.is_some());
}

#[test]
fn d7_codex_pre_existing_different_url_replaced_only_with_force() {
    let dir = tempfile::tempdir().unwrap();
    let a = Codex::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    fs::write(&mcp_path, "[mcp_servers.menvane]\nurl = \"http://127.0.0.1:9999/mcp\"\n").unwrap();

    let rep = a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let table: toml::Table = fs::read_to_string(&mcp_path).unwrap().parse().unwrap();
    assert_eq!(
        table["mcp_servers"]["menvane"]["url"].as_str(),
        Some("http://127.0.0.1:9999/mcp"),
        "entry left unchanged without force"
    );
    assert!(rep.notes.as_deref().unwrap_or("").contains("force"));

    let rep_forced = a.connect(&ctx("http://127.0.0.1:7710/mcp"), true).unwrap();
    let table2: toml::Table = fs::read_to_string(&mcp_path).unwrap().parse().unwrap();
    assert_eq!(
        table2["mcp_servers"]["menvane"]["url"].as_str(),
        Some("http://127.0.0.1:7710/mcp"),
        "entry replaced with force"
    );
    assert!(rep_forced.backup.is_some());
}

#[test]
fn d7_opencode_pre_existing_different_url_replaced_only_with_force() {
    let dir = tempfile::tempdir().unwrap();
    let a = Opencode::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    fs::write(&mcp_path, r#"{"mcp":{"menvane":{"type":"remote","url":"http://127.0.0.1:9999/mcp","enabled":true}}}"#)
        .unwrap();

    let rep = a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcp"]["menvane"]["url"], "http://127.0.0.1:9999/mcp", "entry left unchanged without force");
    assert!(rep.notes.as_deref().unwrap_or("").contains("force"));

    let rep_forced = a.connect(&ctx("http://127.0.0.1:7710/mcp"), true).unwrap();
    let doc2: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc2["mcp"]["menvane"]["url"], "http://127.0.0.1:7710/mcp", "entry replaced with force");
    assert!(rep_forced.backup.is_some());
}

#[test]
fn d7_antigravity_pre_existing_different_url_replaced_only_with_force() {
    let dir = tempfile::tempdir().unwrap();
    let a = Antigravity::with_dir(dir.path().to_path_buf());
    let mcp_path = a.mcp_config_path();
    fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    fs::write(&mcp_path, r#"{"mcpServers":{"menvane":{"url":"http://127.0.0.1:9999/mcp"}}}"#).unwrap();

    let rep = a.connect(&ctx("http://127.0.0.1:7710/mcp"), false).unwrap();
    let doc: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc["mcpServers"]["menvane"]["url"], "http://127.0.0.1:9999/mcp", "entry left unchanged without force");
    assert!(rep.notes.as_deref().unwrap_or("").contains("force"));

    let rep_forced = a.connect(&ctx("http://127.0.0.1:7710/mcp"), true).unwrap();
    let doc2: Value = serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(doc2["mcpServers"]["menvane"]["url"], "http://127.0.0.1:7710/mcp", "entry replaced with force");
    assert!(rep_forced.backup.is_some());
}
