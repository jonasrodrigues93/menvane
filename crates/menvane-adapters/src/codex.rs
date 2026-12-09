use crate::config::{self, HookSpec};
use crate::{Adapter, ConnectCtx, ConnectReport, home_dir, hook_command, str_field};
use anyhow::{Context, Result};

fn read_toml(path: &std::path::Path) -> Result<toml::Table> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(toml::Table::new()),
        Ok(s) => s.parse::<toml::Table>().with_context(|| format!("{} não é TOML válido", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(e) => Err(e).with_context(|| format!("lendo {}", path.display())),
    }
}
use menvane_core::{
    AgentEvent, DEFAULT_MAX_TOOLS_PER_TURN, DEFAULT_TOOL_ARGS_CHARS, DEFAULT_TOOL_ERROR_CHARS, HookReply, ToolCall,
};
use serde_json::{Value, json};
use std::path::PathBuf;

pub struct Codex {
    dir: PathBuf,
    mcp_url: Option<String>,
}

const NAME: &str = "codex";

const EVENTS: &[(&str, u64)] = &[("SessionStart", 10), ("UserPromptSubmit", 10), ("Stop", 5), ("SessionEnd", 2)];

impl Codex {
    pub fn from_env() -> Self {
        let dir = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".codex"));
        Self { dir, mcp_url: None }
    }

    pub fn with_dir(dir: PathBuf) -> Self {
        Self { dir, mcp_url: None }
    }

    pub fn with_mcp_url(mut self, url: impl Into<String>) -> Self {
        self.mcp_url = Some(url.into());
        self
    }

    pub fn mcp_config_path(&self) -> PathBuf {
        self.dir.join("config.toml")
    }

    fn is_ours(cmd: &str) -> bool {
        config::is_menvane_hook(cmd, NAME)
    }
}

fn extract_codex_tools(p: &Value) -> Vec<ToolCall> {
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

impl Adapter for Codex {
    fn name(&self) -> &'static str {
        NAME
    }

    fn display_name(&self) -> &'static str {
        "Codex"
    }

    fn parse(&self, event: &str, p: &Value) -> Result<Option<AgentEvent>> {
        let session_id = str_field(p, "session_id").unwrap_or_default();
        if session_id.is_empty() {
            return Ok(None);
        }
        let agent = NAME.to_string();
        let cwd = str_field(p, "cwd");
        Ok(match event {
            "SessionStart" => Some(AgentEvent::SessionStart { agent, session_id, cwd, source: str_field(p, "source") }),
            "UserPromptSubmit" => {
                str_field(p, "prompt").map(|text| AgentEvent::UserPrompt { agent, session_id, cwd, text })
            }
            "Stop" => {
                let tools = extract_codex_tools(p);
                str_field(p, "last_assistant_message").map(|text| AgentEvent::AssistantTurnEnd {
                    agent,
                    session_id,
                    cwd,
                    text,
                    tools,
                })
            }
            "SessionEnd" => Some(AgentEvent::SessionEnd { agent, session_id }),
            _ => None,
        })
    }

    fn render(&self, event: &str, reply: &HookReply) -> String {
        match reply {
            HookReply::Inject(text) if matches!(event, "SessionStart" | "UserPromptSubmit") => json!({
                "hookSpecificOutput": { "hookEventName": event, "additionalContext": text }
            })
            .to_string(),
            _ => "{}".to_string(),
        }
    }

    fn detect(&self) -> bool {
        self.dir.exists()
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("hooks.json")
    }

    fn is_connected(&self) -> Result<bool> {
        Ok(config::has_hooks(&config::read_json(&self.config_path())?, &Self::is_ours))
    }

    fn mcp_connected(&self) -> Result<bool> {
        let mcp_path = self.mcp_config_path();
        if !mcp_path.exists() {
            return Ok(false);
        }
        let table = read_toml(&mcp_path)?;
        let expected_url = self.mcp_url.as_deref().unwrap_or(crate::DEFAULT_MCP_URL);
        let actual_url = table
            .get("mcp_servers")
            .and_then(|v| v.as_table())
            .and_then(|m| m.get("menvane"))
            .and_then(|v| v.as_table())
            .and_then(|t| t.get("url"))
            .and_then(|v| v.as_str());
        Ok(actual_url == Some(expected_url))
    }

    fn connect(&self, ctx: &ConnectCtx, force: bool) -> Result<ConnectReport> {
        let path = self.config_path();
        let mut doc = config::read_json(&path)?;
        let specs: Vec<HookSpec> = EVENTS
            .iter()
            .map(|(e, t)| HookSpec { event: e, command: hook_command(&ctx.bin, NAME, e), timeout: *t })
            .collect();
        config::upsert_hooks(&mut doc, &specs, &Self::is_ours)?;
        let hooks_backup = config::backup_once(&path)?;
        config::write_json(&path, &doc)?;

        // MCP in config.toml
        let mcp_path = self.mcp_config_path();
        let mut table = read_toml(&mcp_path)?;
        let mut notes = "O Codex só executa hooks confiáveis: abra o Codex e aprove os hooks do Menvane em /hooks. \
             Os hooks precisam estar habilitados ([features] hooks = true, o padrão)."
            .to_string();
        let mut mcp_backup = None;

        let existing_url = table
            .get("mcp_servers")
            .and_then(|v| v.as_table())
            .and_then(|m| m.get("menvane"))
            .and_then(|v| v.as_table())
            .and_then(|t| t.get("url"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let existing_entry = table.get("mcp_servers").and_then(|v| v.as_table()).and_then(|m| m.get("menvane"));

        if existing_entry.is_some() {
            if existing_url.as_deref() == Some(&ctx.mcp_url) {
                // Idempotent: already matches
            } else if !force {
                notes.push_str(" Servidor MCP menvane já configurado com outra URL; use force para sobrescrever.");
            } else {
                mcp_backup = config::backup_once(&mcp_path)?;
                let mcp_servers = table.entry("mcp_servers").or_insert_with(|| toml::Value::Table(toml::Table::new()));
                if let toml::Value::Table(mcp) = mcp_servers {
                    let mut s = toml::Table::new();
                    s.insert("url".to_string(), toml::Value::String(ctx.mcp_url.clone()));
                    mcp.insert("menvane".to_string(), toml::Value::Table(s));
                }
                config::write_atomic(&mcp_path, &toml::to_string_pretty(&table)?)?;
            }
        } else {
            mcp_backup = config::backup_once(&mcp_path)?;
            let mcp_servers = table.entry("mcp_servers").or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if let toml::Value::Table(mcp) = mcp_servers {
                let mut s = toml::Table::new();
                s.insert("url".to_string(), toml::Value::String(ctx.mcp_url.clone()));
                mcp.insert("menvane".to_string(), toml::Value::Table(s));
            }
            config::write_atomic(&mcp_path, &toml::to_string_pretty(&table)?)?;
        }

        let backup = mcp_backup.or(hooks_backup);

        Ok(ConnectReport { path, backup, notes: Some(notes) })
    }

    fn history(
        &self,
        opts: &crate::history::ScanOpts,
        _progress: &mut dyn FnMut(usize, usize),
    ) -> Result<Option<crate::history::AgentHistory>> {
        Ok(Some(crate::history::scan_codex(&self.dir, opts)?))
    }

    fn disconnect(&self) -> Result<bool> {
        let mut changed = false;

        // 1. Hooks in hooks.json
        let path = self.config_path();
        if path.exists() {
            let mut doc = config::read_json(&path)?;
            if config::remove_hooks(&mut doc, &Self::is_ours) {
                changed = true;
                config::write_json(&path, &doc)?;
            }
        }

        // 2. MCP in config.toml
        let mcp_path = self.mcp_config_path();
        if mcp_path.exists() {
            let mut table = read_toml(&mcp_path)?;
            if let Some(toml::Value::Table(mcp)) = table.get_mut("mcp_servers")
                && mcp.remove("menvane").is_some()
            {
                changed = true;
                if mcp.is_empty() {
                    table.remove("mcp_servers");
                }
                config::write_atomic(&mcp_path, &toml::to_string_pretty(&table)?)?;
            }
        }

        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ConnectCtx {
        ConnectCtx {
            bin: "/opt/menvane".into(),
            socket: "/tmp/m.sock".into(),
            mcp_url: "http://127.0.0.1:7710/mcp".into(),
        }
    }

    #[test]
    fn nothing_renders_empty_object() {
        let a = Codex::with_dir("/x".into());
        assert_eq!(a.render("Stop", &HookReply::Nothing), "{}");
        let out: Value = serde_json::from_str(&a.render("SessionStart", &HookReply::Inject("m".into()))).unwrap();
        assert_eq!(out["hookSpecificOutput"]["additionalContext"], "m");
    }

    #[test]
    fn connect_writes_hooks_json() {
        let dir = tempfile::tempdir().unwrap();
        let a = Codex::with_dir(dir.path().to_path_buf());
        std::fs::write(a.config_path(), r#"{"hooks": {}}"#).unwrap();
        a.connect(&ctx(), false).unwrap();
        let v = config::read_json(&a.config_path()).unwrap();
        assert_eq!(v["hooks"]["SessionEnd"][0]["hooks"][0]["timeout"], 2);
        assert!(a.disconnect().unwrap());
        assert_eq!(config::read_json(&a.config_path()).unwrap(), json!({"hooks": {}}));
    }
}
