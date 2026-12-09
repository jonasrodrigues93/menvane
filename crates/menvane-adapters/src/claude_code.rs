use crate::config::{self, HookSpec};
use crate::{Adapter, ConnectCtx, ConnectReport, home_dir, hook_command, str_field};
use anyhow::Result;
use menvane_core::{
    AgentEvent, DEFAULT_MAX_TOOLS_PER_TURN, DEFAULT_TOOL_ARGS_CHARS, DEFAULT_TOOL_ERROR_CHARS, HookReply, ToolCall,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub struct ClaudeCode {
    dir: PathBuf,
    mcp_path: Option<PathBuf>,
    mcp_url: Option<String>,
}

const NAME: &str = "claude-code";

const EVENTS: &[(&str, u64)] = &[("SessionStart", 10), ("UserPromptSubmit", 10), ("Stop", 5), ("SessionEnd", 2)];

impl ClaudeCode {
    pub fn from_env() -> Self {
        let dir =
            std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".claude"));
        Self { dir, mcp_path: None, mcp_url: None }
    }

    pub fn with_dir(dir: PathBuf) -> Self {
        Self { dir, mcp_path: None, mcp_url: None }
    }

    pub fn with_mcp_path(mut self, path: PathBuf) -> Self {
        self.mcp_path = Some(path);
        self
    }

    pub fn with_mcp_url(mut self, url: impl Into<String>) -> Self {
        self.mcp_url = Some(url.into());
        self
    }

    pub fn mcp_path(&self) -> PathBuf {
        if let Some(ref p) = self.mcp_path {
            return p.clone();
        }
        if self.dir.join(".claude.json").exists() {
            self.dir.join(".claude.json")
        } else if let Some(parent) = self.dir.parent()
            && self.dir.file_name().is_some_and(|n| n == ".claude")
        {
            parent.join(".claude.json")
        } else {
            self.dir.join(".claude.json")
        }
    }

    fn is_ours(cmd: &str) -> bool {
        config::is_menvane_hook(cmd, NAME)
    }
}

impl Adapter for ClaudeCode {
    fn name(&self) -> &'static str {
        NAME
    }

    fn display_name(&self) -> &'static str {
        "Claude"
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
                let (transcript_text, tools) = str_field(p, "transcript_path")
                    .and_then(|t| read_last_turn(Path::new(&t), TAIL_CHUNK))
                    .unwrap_or((None, Vec::new()));
                let text = str_field(p, "last_assistant_message").or(transcript_text);
                text.map(|text| AgentEvent::AssistantTurnEnd { agent, session_id, cwd, text, tools })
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
            _ => String::new(),
        }
    }

    fn detect(&self) -> bool {
        self.dir.exists()
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("settings.json")
    }

    fn is_connected(&self) -> Result<bool> {
        Ok(config::has_hooks(&config::read_json(&self.config_path())?, &Self::is_ours))
    }

    fn mcp_connected(&self) -> Result<bool> {
        let mcp_path = self.mcp_path();
        if !mcp_path.exists() {
            return Ok(false);
        }
        let doc = config::read_json(&mcp_path)?;
        let expected_url = self.mcp_url.as_deref().unwrap_or(crate::DEFAULT_MCP_URL);
        let actual_url =
            doc.get("mcpServers").and_then(|m| m.get("menvane")).and_then(|e| e.get("url")).and_then(Value::as_str);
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

        // MCP configuration in ~/.claude.json
        let mcp_path = self.mcp_path();
        let mut mcp_doc = config::read_json(&mcp_path)?;
        if !mcp_doc.is_object() {
            mcp_doc = json!({});
        }
        let mcp_servers = mcp_doc.as_object_mut().unwrap().entry("mcpServers").or_insert_with(|| json!({}));
        if !mcp_servers.is_object() {
            *mcp_servers = json!({});
        }
        let servers_obj = mcp_servers.as_object_mut().unwrap();

        let mut notes = "Reinicie as sessões abertas do Claude para carregar os hooks.".to_string();
        let mut mcp_backup = None;

        let existing_entry = servers_obj.get("menvane");
        let existing_url = existing_entry.and_then(|e| e.get("url")).and_then(Value::as_str);

        if existing_entry.is_some() {
            if existing_url == Some(&ctx.mcp_url) {
                // Idempotent: already matches
            } else if !force {
                notes.push_str(" Servidor MCP menvane já configurado com outra URL; use force para sobrescrever.");
            } else {
                mcp_backup = config::backup_once(&mcp_path)?;
                servers_obj.insert("menvane".to_string(), json!({ "type": "http", "url": ctx.mcp_url }));
                config::write_json(&mcp_path, &mcp_doc)?;
            }
        } else {
            mcp_backup = config::backup_once(&mcp_path)?;
            servers_obj.insert("menvane".to_string(), json!({ "type": "http", "url": ctx.mcp_url }));
            config::write_json(&mcp_path, &mcp_doc)?;
        }

        let backup = mcp_backup.or(hooks_backup);

        Ok(ConnectReport { path, backup, notes: Some(notes) })
    }

    fn history(
        &self,
        opts: &crate::history::ScanOpts,
        _progress: &mut dyn FnMut(usize, usize),
    ) -> Result<Option<crate::history::AgentHistory>> {
        Ok(Some(crate::history::scan_claude_code(&self.dir, opts)?))
    }

    fn disconnect(&self) -> Result<bool> {
        let mut changed = false;

        // 1. Hooks in settings.json
        let path = self.config_path();
        if path.exists() {
            let mut doc = config::read_json(&path)?;
            if config::remove_hooks(&mut doc, &Self::is_ours) {
                changed = true;
                if doc.get("hooks").and_then(Value::as_object).is_some_and(|h| h.is_empty()) {
                    doc.as_object_mut().unwrap().remove("hooks");
                }
                config::write_json(&path, &doc)?;
            }
        }

        // 2. MCP in ~/.claude.json
        let mcp_path = self.mcp_path();
        if mcp_path.exists() {
            let mut mcp_doc = config::read_json(&mcp_path)?;
            if let Some(servers) = mcp_doc.get_mut("mcpServers").and_then(Value::as_object_mut)
                && servers.remove("menvane").is_some()
            {
                changed = true;
                if servers.is_empty() {
                    mcp_doc.as_object_mut().unwrap().remove("mcpServers");
                }
                config::write_json(&mcp_path, &mcp_doc)?;
            }
        }

        Ok(changed)
    }
}

const TAIL_CHUNK: u64 = 256 * 1024;

fn read_last_turn(path: &Path, first_chunk: u64) -> Option<(Option<String>, Vec<ToolCall>)> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut chunk = first_chunk.max(1);
    loop {
        let start = len.saturating_sub(chunk);
        f.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        let text = String::from_utf8_lossy(&buf);
        let body = if start == 0 { &text[..] } else { text.split_once('\n').map_or("", |(_, rest)| rest) };
        let (turn_text, tools, found_start) = parse_last_turn(body);
        if found_start || start == 0 {
            return Some((turn_text, tools));
        }
        chunk = chunk.saturating_mul(4);
    }
}

#[cfg(test)]
fn parse_claude_transcript_last_turn(content: &str) -> (Option<String>, Vec<ToolCall>) {
    let (text, tools, _) = parse_last_turn(content);
    (text, tools)
}

fn parse_last_turn(content: &str) -> (Option<String>, Vec<ToolCall>, bool) {
    let mut found_start = false;
    let mut texts: Vec<String> = Vec::new();
    let mut tools: Vec<ToolCall> = Vec::new();
    let mut tool_indices: HashMap<String, usize> = HashMap::new();

    for line in content.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        match v.get("type").and_then(Value::as_str) {
            Some("user") => {
                if v["isMeta"].as_bool() == Some(true) {
                    continue;
                }
                let c = &v["message"]["content"];
                if let Some(parts) = c.as_array() {
                    for p in parts {
                        if p.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let tool_use_id = p.get("tool_use_id").and_then(Value::as_str).unwrap_or_default();
                            let is_error = p.get("is_error").and_then(Value::as_bool) == Some(true);
                            if is_error && let Some(&idx) = tool_indices.get(tool_use_id) {
                                let err_raw = match p.get("content") {
                                    Some(Value::String(s)) => s.clone(),
                                    Some(Value::Array(arr)) => arr
                                        .iter()
                                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                                        .filter_map(|b| b.get("text").and_then(Value::as_str))
                                        .collect::<Vec<_>>()
                                        .join("\n\n"),
                                    Some(other) => other.to_string(),
                                    None => String::new(),
                                };
                                let err_text = err_raw.chars().take(DEFAULT_TOOL_ERROR_CHARS).collect::<String>();
                                if !err_text.is_empty() {
                                    tools[idx].error = Some(err_text);
                                }
                            }
                        }
                    }
                }
                let is_prompt = match c {
                    Value::String(_) => true,
                    Value::Array(parts) => {
                        !parts.iter().any(|p| p.get("type").and_then(Value::as_str) == Some("tool_result"))
                            && parts.iter().any(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                    }
                    _ => false,
                };
                if is_prompt {
                    found_start = true;
                    texts.clear();
                    tools.clear();
                    tool_indices.clear();
                }
            }
            Some("attachment") if v["attachment"]["type"] == "queued_command" => {
                found_start = true;
                texts.clear();
                tools.clear();
                tool_indices.clear();
            }
            Some("assistant") => {
                if let Some(parts) = v["message"]["content"].as_array() {
                    for p in parts {
                        match p.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(t) = p.get("text").and_then(Value::as_str) {
                                    texts.push(t.to_string());
                                }
                            }
                            Some("tool_use") if tools.len() < DEFAULT_MAX_TOOLS_PER_TURN => {
                                let name = p.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                                let args_raw = match p.get("input") {
                                    Some(Value::String(s)) => s.clone(),
                                    Some(other) => serde_json::to_string(other).unwrap_or_default(),
                                    None => String::new(),
                                };
                                let args = args_raw.chars().take(DEFAULT_TOOL_ARGS_CHARS).collect::<String>();
                                let id = p.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                                let idx = tools.len();
                                tools.push(ToolCall { name, args, error: None });
                                if !id.is_empty() {
                                    tool_indices.insert(id, idx);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let joined = texts.join("\n\n");
    let text = (!joined.trim().is_empty()).then_some(joined);
    (text, tools, found_start)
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
    fn parses_events() {
        let a = ClaudeCode::with_dir("/nonexistent".into());
        let p = json!({"session_id": "s", "cwd": "/w", "prompt": "oi tudo bem"});
        assert_eq!(
            a.parse("UserPromptSubmit", &p).unwrap(),
            Some(AgentEvent::UserPrompt {
                agent: NAME.into(),
                session_id: "s".into(),
                cwd: Some("/w".into()),
                text: "oi tudo bem".into()
            })
        );
        let p = json!({"session_id": "s", "last_assistant_message": "feito"});
        assert!(
            matches!(a.parse("Stop", &p).unwrap(), Some(AgentEvent::AssistantTurnEnd { text, .. }) if text == "feito")
        );
        assert!(a.parse("PreToolUse", &p).unwrap().is_none());
        assert!(a.parse("Stop", &json!({})).unwrap().is_none());
    }

    #[test]
    fn transcript_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("t.jsonl");
        std::fs::write(
            &t,
            [
                json!({"type": "user", "message": {"content": "primeira"}}).to_string(),
                json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "velho"}]}}).to_string(),
                json!({"type": "user", "message": {"content": "segunda"}}).to_string(),
                json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "x"}]}}).to_string(),
                json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "saida"}]}})
                    .to_string(),
                json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "resposta final"}]}})
                    .to_string(),
            ]
            .join("\n"),
        )
        .unwrap();
        assert_eq!(read_last_turn(&t, TAIL_CHUNK).unwrap().0.as_deref(), Some("resposta final"));
    }

    #[test]
    fn tail_read_grows_until_the_turn_starts() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("t.jsonl");
        let mut lines = vec![json!({"type": "user", "message": {"content": "antigo"}}).to_string()];
        for i in 0..200 {
            lines.push(
                json!({"type": "assistant", "message": {"content": [{"type": "text", "text": format!("ruído {i}")}]}})
                    .to_string(),
            );
        }
        lines.push(json!({"type": "user", "message": {"content": "pedido"}}).to_string());
        lines.push(json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "a", "name": "Bash", "input": {"command": "ls"}}]}}).to_string());
        for i in 0..50 {
            lines.push(
                json!({"type": "assistant", "message": {"content": [{"type": "text", "text": format!("parte {i}")}]}})
                    .to_string(),
            );
        }
        let content = lines.join("\n");
        std::fs::write(&t, &content).unwrap();
        let full = parse_claude_transcript_last_turn(&content);
        let tail = read_last_turn(&t, 64).unwrap();
        assert_eq!(tail, full);
        assert_eq!(tail.1.len(), 1);
        assert!(tail.0.unwrap().starts_with("parte 0"));
    }

    #[test]
    fn renders_additional_context() {
        let a = ClaudeCode::with_dir("/x".into());
        let out = a.render("UserPromptSubmit", &HookReply::Inject("ctx".into()));
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["hookSpecificOutput"]["additionalContext"], "ctx");
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
        assert_eq!(a.render("Stop", &HookReply::Nothing), "");
    }

    #[test]
    fn connect_and_disconnect_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let a = ClaudeCode::with_dir(dir.path().to_path_buf());
        std::fs::write(a.config_path(), r#"{"model":"opus","env":{"X":"1"}}"#).unwrap();
        let r = a.connect(&ctx(), false).unwrap();
        assert!(r.backup.is_some());
        assert!(a.is_connected().unwrap());
        let v = config::read_json(&a.config_path()).unwrap();
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "'/opt/menvane' hook claude-code Stop");
        assert!(a.disconnect().unwrap());
        let v = config::read_json(&a.config_path()).unwrap();
        assert_eq!(v, json!({"model": "opus", "env": {"X": "1"}}));
        assert!(!a.disconnect().unwrap());
    }

    #[test]
    fn real_transcript_with_tool_use_and_error() {
        let dir = tempfile::tempdir().unwrap();
        let transcript_path = dir.path().join("transcript.jsonl");

        let long_input = "x".repeat(350);
        let long_error = format!(
            "error[E0425]: cannot find function `evict_expired` in module `lru`\n{}",
            "detalhes do erro: ".repeat(30)
        );

        let lines = [
            json!({
                "type": "user",
                "message": { "role": "user", "content": "Investigue a falha no módulo de cache e tente reproduzir" }
            }),
            json!({
                "type": "assistant",
                "message": {
                    "role": "assistant",
                    "content": [
                        { "type": "text", "text": "Vou rodar os testes do módulo de cache." },
                        {
                            "type": "tool_use",
                            "id": "toolu_01A",
                            "name": "Bash",
                            "input": { "command": "cargo test -p cache" }
                        }
                    ]
                }
            }),
            json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "toolu_01A",
                            "is_error": true,
                            "content": long_error
                        }
                    ]
                }
            }),
            json!({
                "type": "assistant",
                "message": {
                    "role": "assistant",
                    "content": [
                        { "type": "text", "text": "O teste falhou. Vou editar o arquivo." },
                        {
                            "type": "tool_use",
                            "id": "toolu_02B",
                            "name": "FileEdit",
                            "input": { "path": "/repo/crates/cache/src/lru.rs", "content": long_input }
                        }
                    ]
                }
            }),
            json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "toolu_02B",
                            "is_error": false,
                            "content": "arquivo salvo com sucesso"
                        }
                    ]
                }
            }),
            json!({
                "type": "assistant",
                "message": {
                    "role": "assistant",
                    "content": [
                        { "type": "text", "text": "Identifiquei a função faltante e corrigi o módulo lru." }
                    ]
                }
            }),
        ];

        let content = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        std::fs::write(&transcript_path, &content).unwrap();

        let (text, tools) = parse_claude_transcript_last_turn(&content);
        assert!(text.as_deref().unwrap().contains("Identifiquei a função faltante e corrigi o módulo lru."));
        assert_eq!(tools.len(), 2);

        assert_eq!(tools[0].name, "Bash");
        assert!(tools[0].args.contains("cargo test -p cache"));
        let err0 = tools[0].error.as_ref().expect("erro capturado na ferramenta 1");
        assert!(err0.starts_with("error[E0425]: cannot find function `evict_expired`"));
        assert!(err0.len() <= DEFAULT_TOOL_ERROR_CHARS);

        assert_eq!(tools[1].name, "FileEdit");
        assert_eq!(tools[1].args.len(), DEFAULT_TOOL_ARGS_CHARS);
        assert_eq!(tools[1].error, None);

        let a = ClaudeCode::with_dir("/tmp".into());
        let payload = json!({
            "session_id": "sess_tools",
            "cwd": "/repo",
            "transcript_path": transcript_path.display().to_string(),
        });
        let ev = a.parse("Stop", &payload).unwrap();
        match ev {
            Some(AgentEvent::AssistantTurnEnd { agent, session_id, text, tools: ev_tools, .. }) => {
                assert_eq!(agent, "claude-code");
                assert_eq!(session_id, "sess_tools");
                assert!(text.contains("Identifiquei a função faltante e corrigi o módulo lru."));
                assert_eq!(ev_tools.len(), 2);
                assert_eq!(ev_tools[0].name, "Bash");
                assert!(ev_tools[0].error.is_some());
                assert_eq!(ev_tools[1].name, "FileEdit");
                assert_eq!(ev_tools[1].error, None);
            }
            other => panic!("evento inesperado: {other:?}"),
        }
    }
}
