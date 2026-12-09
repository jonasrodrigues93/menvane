use crate::config;
use crate::{Adapter, ConnectCtx, ConnectReport, home_dir, str_field};
use anyhow::{Result, bail};
use menvane_core::{
    AgentEvent, DEFAULT_MAX_TOOLS_PER_TURN, DEFAULT_TOOL_ARGS_CHARS, DEFAULT_TOOL_ERROR_CHARS, HookReply, ToolCall,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct Opencode {
    dir: PathBuf,
    mcp_url: Option<String>,
}

const NAME: &str = "opencode";
const MARKER: &str = "// managed-by: menvane";
const TEMPLATE: &str = include_str!("../../../integrations/opencode/menvane.js");

impl Opencode {
    pub fn from_env() -> Self {
        let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".config"));
        Self { dir: base.join("opencode"), mcp_url: None }
    }

    pub fn with_dir(dir: PathBuf) -> Self {
        Self { dir, mcp_url: None }
    }

    pub fn with_mcp_url(mut self, url: impl Into<String>) -> Self {
        self.mcp_url = Some(url.into());
        self
    }

    pub fn mcp_config_path(&self) -> PathBuf {
        let jsonc = self.dir.join("opencode.jsonc");
        if jsonc.exists() { jsonc } else { self.dir.join("opencode.json") }
    }

    /// The plugin speaks directly with the daemon socket (without spawning processes: opencode
    /// kills plugin child processes, producing noise in the terminal).
    pub fn plugin_source(socket: &Path) -> String {
        let s = serde_json::to_string(&socket.display().to_string()).unwrap();
        TEMPLATE.replace("\"__MENVANE_SOCKET__\"", &s)
    }
}

fn extract_opencode_tools(p: &Value) -> Vec<ToolCall> {
    let Some(arr) = p.get("tool_calls").or_else(|| p.get("tools")).and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .take(DEFAULT_MAX_TOOLS_PER_TURN)
        .map(|item| {
            let name = item.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
            let args_raw = match item.get("args").or_else(|| item.get("input")) {
                Some(Value::String(s)) => s.clone(),
                Some(other) => serde_json::to_string(other).unwrap_or_default(),
                None => String::new(),
            };
            let args = args_raw.chars().take(DEFAULT_TOOL_ARGS_CHARS).collect::<String>();
            let error = item
                .get("error")
                .and_then(Value::as_str)
                .map(|e| e.chars().take(DEFAULT_TOOL_ERROR_CHARS).collect::<String>());
            ToolCall { name, args, error }
        })
        .collect()
}

impl Adapter for Opencode {
    fn name(&self) -> &'static str {
        NAME
    }

    fn display_name(&self) -> &'static str {
        "opencode"
    }

    fn parse(&self, event: &str, p: &Value) -> Result<Option<AgentEvent>> {
        let session_id = str_field(p, "session_id").unwrap_or_default();
        if session_id.is_empty() {
            return Ok(None);
        }
        let agent = NAME.to_string();
        let cwd = str_field(p, "cwd");
        Ok(match event {
            "session-start" => {
                Some(AgentEvent::SessionStart { agent, session_id, cwd, source: str_field(p, "source") })
            }
            "prompt" => str_field(p, "text").map(|text| AgentEvent::UserPrompt { agent, session_id, cwd, text }),
            "turn-end" => {
                let tools = extract_opencode_tools(p);
                str_field(p, "text").map(|text| AgentEvent::AssistantTurnEnd { agent, session_id, cwd, text, tools })
            }
            "session-end" => Some(AgentEvent::SessionEnd { agent, session_id }),
            _ => None,
        })
    }

    fn render(&self, _event: &str, reply: &HookReply) -> String {
        match reply {
            HookReply::Inject(text) => json!({ "context": text }).to_string(),
            HookReply::Nothing => "{}".to_string(),
        }
    }

    fn detect(&self) -> bool {
        self.dir.exists()
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("plugins").join("menvane.js")
    }

    fn is_connected(&self) -> Result<bool> {
        Ok(std::fs::read_to_string(self.config_path()).is_ok_and(|s| s.starts_with(MARKER)))
    }

    fn mcp_connected(&self) -> Result<bool> {
        let mcp_path = self.mcp_config_path();
        if !mcp_path.exists() {
            return Ok(false);
        }
        let doc = config::read_json(&mcp_path)?;
        let expected_url = self.mcp_url.as_deref().unwrap_or(crate::DEFAULT_MCP_URL);
        let menvane = doc.get("mcp").and_then(|m| m.get("menvane"));
        let actual_url = menvane.and_then(|e| e.get("url")).and_then(Value::as_str);
        let actual_type = menvane.and_then(|e| e.get("type")).and_then(Value::as_str);
        let enabled = menvane.and_then(|e| e.get("enabled")).and_then(Value::as_bool).unwrap_or(false);
        Ok(actual_url == Some(expected_url) && actual_type == Some("remote") && enabled)
    }

    fn connect(&self, ctx: &ConnectCtx, force: bool) -> Result<ConnectReport> {
        let path = self.config_path();
        let mut plugin_backup = None;
        if let Ok(existing) = std::fs::read_to_string(&path)
            && !existing.starts_with(MARKER)
        {
            if !force {
                bail!(
                    "{} já existe e não foi criado pelo Menvane. Remova-o ou use --force (um backup será feito).",
                    path.display()
                );
            }
            plugin_backup = config::backup_once(&path)?;
        }
        config::write_atomic(&path, &Self::plugin_source(&ctx.socket))?;

        // MCP in opencode.json
        let mcp_path = self.mcp_config_path();
        let mut mcp_doc = config::read_json(&mcp_path)?;
        if !mcp_doc.is_object() {
            mcp_doc = json!({});
        }
        let mcp_obj = mcp_doc.as_object_mut().unwrap().entry("mcp").or_insert_with(|| json!({}));
        if !mcp_obj.is_object() {
            *mcp_obj = json!({});
        }
        let servers = mcp_obj.as_object_mut().unwrap();

        let mut notes = "Reinicie o opencode para carregar o plugin.".to_string();
        let mut mcp_backup = None;

        let existing_entry = servers.get("menvane");
        let existing_url = existing_entry.and_then(|e| e.get("url")).and_then(Value::as_str);

        if existing_entry.is_some() {
            if existing_url == Some(&ctx.mcp_url) {
                // Idempotent
            } else if !force {
                notes.push_str(" Servidor MCP menvane já configurado com outra URL; use force para sobrescrever.");
            } else {
                mcp_backup = config::backup_once(&mcp_path)?;
                servers.insert(
                    "menvane".to_string(),
                    json!({
                        "type": "remote",
                        "url": ctx.mcp_url,
                        "enabled": true
                    }),
                );
                config::write_json(&mcp_path, &mcp_doc)?;
            }
        } else {
            mcp_backup = config::backup_once(&mcp_path)?;
            servers.insert(
                "menvane".to_string(),
                json!({
                    "type": "remote",
                    "url": ctx.mcp_url,
                    "enabled": true
                }),
            );
            config::write_json(&mcp_path, &mcp_doc)?;
        }

        let backup = mcp_backup.or(plugin_backup);

        Ok(ConnectReport { path, backup, notes: Some(notes) })
    }

    fn history(
        &self,
        opts: &crate::history::ScanOpts,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<Option<crate::history::AgentHistory>> {
        let db = self.dir.join("opencode.db");
        Ok(Some(if db.exists() {
            crate::history::scan_opencode_db(&db, opts, progress)?
        } else {
            crate::history::scan_opencode(opts, progress)?
        }))
    }

    fn disconnect(&self) -> Result<bool> {
        let mut changed = false;

        // 1. Plugin
        let path = self.config_path();
        match std::fs::read_to_string(&path) {
            Ok(s) if s.starts_with(MARKER) => {
                std::fs::remove_file(&path)?;
                let mut name = path.file_name().unwrap_or_default().to_os_string();
                name.push(".menvane.bak");
                let backup = path.with_file_name(name);
                if backup.exists() {
                    std::fs::rename(&backup, &path)?;
                }
                changed = true;
            }
            _ => {}
        }

        // 2. MCP in opencode.json
        let mcp_path = self.mcp_config_path();
        if mcp_path.exists() {
            let mut mcp_doc = config::read_json(&mcp_path)?;
            if let Some(servers) = mcp_doc.get_mut("mcp").and_then(Value::as_object_mut)
                && servers.remove("menvane").is_some()
            {
                changed = true;
                if servers.is_empty() {
                    mcp_doc.as_object_mut().unwrap().remove("mcp");
                }
                config::write_json(&mcp_path, &mcp_doc)?;
            }
        }

        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_embeds_escaped_socket_path() {
        let src = Opencode::plugin_source(Path::new("/home/a b/menvane.sock"));
        assert!(src.starts_with(MARKER));
        assert!(src.contains(r#": "/home/a b/menvane.sock""#));
        assert!(!src.contains("__MENVANE_SOCKET__"));
    }

    fn ctx() -> ConnectCtx {
        ConnectCtx {
            bin: "/bin/menvane".into(),
            socket: "/tmp/m.sock".into(),
            mcp_url: "http://127.0.0.1:7710/mcp".into(),
        }
    }

    #[test]
    fn refuses_foreign_plugin_without_force() {
        let dir = tempfile::tempdir().unwrap();
        let a = Opencode::with_dir(dir.path().to_path_buf());
        std::fs::create_dir_all(dir.path().join("plugins")).unwrap();
        std::fs::write(a.config_path(), "export const X = 1").unwrap();
        assert!(a.connect(&ctx(), false).is_err());
        let r = a.connect(&ctx(), true).unwrap();
        assert!(r.backup.is_some());
        assert!(a.is_connected().unwrap());
        assert!(a.disconnect().unwrap());
        assert_eq!(std::fs::read_to_string(a.config_path()).unwrap(), "export const X = 1", "original restaurado");
    }

    #[test]
    fn disconnect_without_backup_removes_plugin() {
        let dir = tempfile::tempdir().unwrap();
        let a = Opencode::with_dir(dir.path().to_path_buf());
        a.connect(&ctx(), false).unwrap();
        assert!(a.disconnect().unwrap());
        assert!(!a.config_path().exists());
    }

    #[test]
    fn parses_shim_events() {
        let a = Opencode::with_dir("/x".into());
        let ev = a.parse("prompt", &json!({"session_id": "s", "cwd": "/w", "text": "oi"})).unwrap();
        assert!(matches!(ev, Some(AgentEvent::UserPrompt { .. })));
        assert_eq!(a.render("prompt", &HookReply::Inject("c".into())), r#"{"context":"c"}"#);
    }
}
