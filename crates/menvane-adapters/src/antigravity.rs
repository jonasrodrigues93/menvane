use crate::config;
use crate::history::{ScanOpts, extract_user_prompt, scan_antigravity};
use crate::{Adapter, ConnectCtx, ConnectReport, home_dir, hook_command, str_field};
use anyhow::Result;
use menvane_core::{
    AgentEvent, DEFAULT_MAX_TOOLS_PER_TURN, DEFAULT_TOOL_ARGS_CHARS, DEFAULT_TOOL_ERROR_CHARS, HookReply, ToolCall,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct Antigravity {
    gemini_dir: PathBuf,
    mcp_url: Option<String>,
}

const NAME: &str = "antigravity";

impl Antigravity {
    pub fn from_env() -> Self {
        let dir = std::env::var_os("GEMINI_HOME").map(PathBuf::from).unwrap_or_else(|| home_dir().join(".gemini"));
        Self { gemini_dir: dir, mcp_url: None }
    }

    pub fn with_dir(gemini_dir: PathBuf) -> Self {
        Self { gemini_dir, mcp_url: None }
    }

    pub fn with_mcp_url(mut self, url: impl Into<String>) -> Self {
        self.mcp_url = Some(url.into());
        self
    }

    pub fn mcp_config_path(&self) -> PathBuf {
        self.gemini_dir.join("config").join("mcp_config.json")
    }

    fn is_ours(cmd: &str) -> bool {
        config::is_menvane_hook(cmd, NAME)
    }

    fn find_transcript(&self, session_id: &str) -> Option<PathBuf> {
        let candidates = [
            self.gemini_dir
                .join("antigravity-cli")
                .join("brain")
                .join(session_id)
                .join(".system_generated")
                .join("logs")
                .join("transcript_full.jsonl"),
            self.gemini_dir
                .join("antigravity-cli")
                .join("brain")
                .join(session_id)
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl"),
            self.gemini_dir
                .join("antigravity")
                .join("brain")
                .join(session_id)
                .join(".system_generated")
                .join("logs")
                .join("transcript_full.jsonl"),
            self.gemini_dir
                .join("antigravity")
                .join("brain")
                .join(session_id)
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl"),
        ];
        candidates.into_iter().find(|p| p.exists())
    }
}

fn has_menvane_hook(v: &Value) -> bool {
    match v {
        Value::String(s) => Antigravity::is_ours(s),
        Value::Array(arr) => arr.iter().any(has_menvane_hook),
        Value::Object(map) => map.values().any(has_menvane_hook),
        _ => false,
    }
}

fn resolve_transcript_path(path: &Path) -> PathBuf {
    if path.file_name().is_some_and(|n| n == "transcript.jsonl") {
        let full = path.with_file_name("transcript_full.jsonl");
        if full.exists() {
            return full;
        }
    }
    path.to_path_buf()
}

pub(crate) fn parse_pre_invocation(transcript_path: &Path) -> Option<String> {
    let resolved = resolve_transcript_path(transcript_path);
    let content = std::fs::read_to_string(resolved).ok()?;
    let lines: Vec<&str> = content.lines().collect();
    let mut saw_model = false;
    for line in lines.into_iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let source = v.get("source").and_then(Value::as_str).unwrap_or_default();
        let step_type = v.get("type").and_then(Value::as_str).unwrap_or_default();
        if source == "MODEL" {
            saw_model = true;
        } else if step_type == "USER_INPUT" && (source == "USER_EXPLICIT" || source.is_empty()) {
            if saw_model {
                return None;
            }
            let raw = v.get("content").and_then(Value::as_str).unwrap_or_default();
            let prompt = extract_user_prompt(raw);
            if !prompt.is_empty() {
                return Some(prompt);
            }
            return None;
        }
    }
    None
}

pub(crate) fn parse_stop(transcript_path: &Path) -> (Option<String>, Vec<ToolCall>) {
    let resolved = resolve_transcript_path(transcript_path);
    let content = match std::fs::read_to_string(resolved) {
        Ok(c) => c,
        Err(_) => return (None, Vec::new()),
    };
    let mut last: Option<String> = None;
    let mut tools: Vec<ToolCall> = Vec::new();
    for line in content.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let source = v.get("source").and_then(Value::as_str).unwrap_or_default();
        let step_type = v.get("type").and_then(Value::as_str).unwrap_or_default();
        if step_type == "USER_INPUT" && (source == "USER_EXPLICIT" || source.is_empty()) {
            last = None;
            tools.clear();
        } else if let Some(text) = final_response(&v) {
            last = Some(text);
        } else if source == "MODEL" && step_type == "PLANNER_RESPONSE" {
            if let Some(tool_calls) = v.get("tool_calls").and_then(Value::as_array) {
                for tc in tool_calls {
                    if tools.len() < DEFAULT_MAX_TOOLS_PER_TURN {
                        let name = tc.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                        let args_raw = match tc.get("args") {
                            Some(Value::String(s)) => s.clone(),
                            Some(other) => serde_json::to_string(other).unwrap_or_default(),
                            None => String::new(),
                        };
                        let args = args_raw.chars().take(DEFAULT_TOOL_ARGS_CHARS).collect::<String>();
                        tools.push(ToolCall { name, args, error: None });
                    }
                }
            }
        } else if v.get("status").and_then(Value::as_str) == Some("ERROR") {
            let err_raw = match v.get("error").or_else(|| v.get("content")) {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            let err_text = err_raw.chars().take(DEFAULT_TOOL_ERROR_CHARS).collect::<String>();
            if !err_text.is_empty()
                && let Some(last_tool) = tools.last_mut()
            {
                last_tool.error = Some(err_text);
            }
        }
    }
    (last, tools)
}

pub(crate) fn final_response(v: &Value) -> Option<String> {
    let source = v.get("source").and_then(Value::as_str).unwrap_or_default();
    let step_type = v.get("type").and_then(Value::as_str).unwrap_or_default();
    if source != "MODEL" || step_type != "PLANNER_RESPONSE" {
        return None;
    }
    if v.get("tool_calls").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
        return None;
    }
    let text = v.get("content").and_then(Value::as_str)?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

impl Adapter for Antigravity {
    fn name(&self) -> &'static str {
        NAME
    }

    fn display_name(&self) -> &'static str {
        "Antigravity"
    }

    fn detect(&self) -> bool {
        self.gemini_dir.join("antigravity-cli").exists()
            || self.gemini_dir.join("antigravity").exists()
            || self.gemini_dir.join("config").exists()
    }

    fn config_path(&self) -> PathBuf {
        self.gemini_dir.join("config").join("hooks.json")
    }

    fn is_connected(&self) -> Result<bool> {
        let path = self.config_path();
        if !path.exists() {
            return Ok(false);
        }
        let doc = config::read_json(&path)?;
        Ok(has_menvane_hook(&doc))
    }

    fn mcp_connected(&self) -> Result<bool> {
        let mcp_path = self.mcp_config_path();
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
        if !doc.is_object() {
            doc = json!({});
        }
        let hooks_backup = config::backup_once(&path)?;

        let session_start_cmd = hook_command(&ctx.bin, NAME, "SessionStart");
        let pre_invocation_cmd = hook_command(&ctx.bin, NAME, "PreInvocation");
        let stop_cmd = hook_command(&ctx.bin, NAME, "Stop");

        let menvane_hooks = json!({
            "SessionStart": [
                {
                    "type": "command",
                    "command": session_start_cmd,
                    "timeout": 10
                }
            ],
            "PreInvocation": [
                {
                    "type": "command",
                    "command": pre_invocation_cmd,
                    "timeout": 10
                }
            ],
            "Stop": [
                {
                    "type": "command",
                    "command": stop_cmd,
                    "timeout": 5
                }
            ]
        });

        doc.as_object_mut().unwrap().insert("menvane".to_string(), menvane_hooks);
        config::write_json(&path, &doc)?;

        // MCP in mcp_config.json
        let mcp_path = self.mcp_config_path();
        let mut mcp_doc = config::read_json(&mcp_path)?;
        if !mcp_doc.is_object() {
            mcp_doc = json!({});
        }
        let mcp_servers = mcp_doc.as_object_mut().unwrap().entry("mcpServers").or_insert_with(|| json!({}));
        if !mcp_servers.is_object() {
            *mcp_servers = json!({});
        }
        let servers = mcp_servers.as_object_mut().unwrap();

        let mut notes = "Reinicie as sessões abertas do Antigravity CLI para carregar os hooks.".to_string();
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
                servers.insert("menvane".to_string(), json!({ "url": ctx.mcp_url }));
                config::write_json(&mcp_path, &mcp_doc)?;
            }
        } else {
            mcp_backup = config::backup_once(&mcp_path)?;
            servers.insert("menvane".to_string(), json!({ "url": ctx.mcp_url }));
            config::write_json(&mcp_path, &mcp_doc)?;
        }

        let backup = mcp_backup.or(hooks_backup);

        Ok(ConnectReport { path, backup, notes: Some(notes) })
    }

    fn disconnect(&self) -> Result<bool> {
        let mut changed = false;

        // 1. Hooks in hooks.json
        let path = self.config_path();
        if path.exists() {
            let mut doc = config::read_json(&path)?;
            if let Some(obj) = doc.as_object_mut() {
                if obj.remove("menvane").is_some() {
                    changed = true;
                }

                for (_, val) in obj.iter_mut() {
                    if let Some(event_map) = val.as_object_mut() {
                        for (_, handlers) in event_map.iter_mut() {
                            if let Some(list) = handlers.as_array_mut() {
                                let before = list.len();
                                list.retain(|h| !has_menvane_hook(h));
                                if list.len() != before {
                                    changed = true;
                                }
                            }
                        }
                    }
                }
            }
            if changed {
                config::write_json(&path, &doc)?;
            }
        }

        // 2. MCP in mcp_config.json
        let mcp_path = self.mcp_config_path();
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

    fn parse(&self, event: &str, p: &Value) -> Result<Option<AgentEvent>> {
        let session_id = str_field(p, "conversationId").unwrap_or_default();
        if session_id.is_empty() {
            return Ok(None);
        }
        let agent = NAME.to_string();
        let cwd = p
            .get("workspacePaths")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(String::from);

        // The transcript may not exist yet when the session starts, and the index needs only the cwd.
        if event == "SessionStart" {
            return Ok(Some(AgentEvent::SessionStart { agent, session_id, cwd, source: None }));
        }

        let transcript_path =
            str_field(p, "transcriptPath").map(PathBuf::from).or_else(|| self.find_transcript(&session_id));

        let Some(transcript_path) = transcript_path else {
            return Ok(None);
        };

        if !transcript_path.exists() {
            return Ok(None);
        }

        Ok(match event {
            "PreInvocation" => {
                let text = parse_pre_invocation(&transcript_path);
                text.map(|text| AgentEvent::UserPrompt { agent, session_id, cwd, text })
            }
            "Stop" => {
                let (text, tools) = parse_stop(&transcript_path);
                text.map(|text| AgentEvent::AssistantTurnEnd { agent, session_id, cwd, text, tools })
            }
            _ => None,
        })
    }

    fn render(&self, event: &str, reply: &HookReply) -> String {
        match reply {
            HookReply::Inject(text) if event == "PreInvocation" => json!({
                "injectSteps": [
                    { "ephemeralMessage": text }
                ]
            })
            .to_string(),
            HookReply::Inject(text) if event == "SessionStart" => json!({
                "injectSteps": [
                    { "systemMessage": { "systemMessage": text } }
                ]
            })
            .to_string(),
            _ => match event {
                "Stop" => json!({ "decision": "allow" }).to_string(),
                _ => "{}".to_string(),
            },
        }
    }

    fn history(
        &self,
        opts: &ScanOpts,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<Option<crate::history::AgentHistory>> {
        Ok(Some(scan_antigravity(&self.gemini_dir, opts, progress)?))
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
    fn parses_events_and_continuation() {
        let dir = tempfile::tempdir().unwrap();
        let transcript_path = dir.path().join("transcript_full.jsonl");

        // 1. User submits prompt
        std::fs::write(
            &transcript_path,
            json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "content": "<USER_REQUEST>\nFaça um deploy\n</USER_REQUEST>"
            })
            .to_string()
                + "\n",
        )
        .unwrap();

        let a = Antigravity::with_dir(dir.path().to_path_buf());
        let payload = json!({
            "conversationId": "sess_1",
            "workspacePaths": ["/home/user/project"],
            "transcriptPath": transcript_path.display().to_string()
        });

        let ev = a.parse("PreInvocation", &payload).unwrap();
        assert_eq!(
            ev,
            Some(AgentEvent::UserPrompt {
                agent: NAME.into(),
                session_id: "sess_1".into(),
                cwd: Some("/home/user/project".into()),
                text: "Faça um deploy".into(),
            })
        );

        // 2. Model calls a tool -> PreInvocation should now return None (turn continuation)
        let mut content = std::fs::read_to_string(&transcript_path).unwrap();
        content.push_str(
            &json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "tool_calls": [{"name": "run_command"}]
            })
            .to_string(),
        );
        content.push('\n');
        std::fs::write(&transcript_path, &content).unwrap();

        assert_eq!(a.parse("PreInvocation", &payload).unwrap(), None);

        // 3. Model answers and stops
        content.push_str(
            &json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "content": "Deploy finalizado com sucesso."
            })
            .to_string(),
        );
        content.push('\n');
        std::fs::write(&transcript_path, &content).unwrap();

        let ev_stop = a.parse("Stop", &payload).unwrap();
        assert_eq!(
            ev_stop,
            Some(AgentEvent::AssistantTurnEnd {
                agent: NAME.into(),
                session_id: "sess_1".into(),
                cwd: Some("/home/user/project".into()),
                text: "Deploy finalizado com sucesso.".into(),
                tools: vec![ToolCall { name: "run_command".into(), args: "".into(), error: None }],
            })
        );

        // 4. Other events ignored
        assert_eq!(a.parse("PostToolUse", &payload).unwrap(), None);
    }

    #[test]
    fn stop_keeps_only_the_last_final_response() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript_full.jsonl");
        let lines = [
            json!({"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "content": "Mova os modelos"}),
            json!({"step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "content": "Wait for task-286 to finish.", "tool_calls": [{"name": "manage_task"}]}),
            json!({"step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE", "content": "Progresso: 460/500."}),
            json!({"step_index": 3, "source": "SYSTEM", "type": "SYSTEM_MESSAGE", "content": "timer"}),
            json!({"step_index": 4, "source": "MODEL", "type": "PLANNER_RESPONSE", "content": "Concluído: 500/500."}),
        ];
        std::fs::write(&path, lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
        let (text, tools) = parse_stop(&path);
        assert_eq!(text.as_deref(), Some("Concluído: 500/500."));
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "manage_task");

        let only_tools = [
            json!({"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "content": "Mova os modelos"}),
            json!({"step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "content": "Wait for task-286 to finish.", "tool_calls": [{"name": "manage_task"}]}),
        ];
        std::fs::write(&path, only_tools.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
        let (text, tools) = parse_stop(&path);
        assert_eq!(text, None);
        assert_eq!(tools.len(), 1);
    }

    #[test]
    fn session_start_needs_no_transcript() {
        let a = Antigravity::with_dir("/tmp".into());
        let p = json!({"conversationId": "c1", "workspacePaths": ["/work/app"]});
        match a.parse("SessionStart", &p).unwrap() {
            Some(AgentEvent::SessionStart { session_id, cwd, .. }) => {
                assert_eq!(session_id, "c1");
                assert_eq!(cwd.as_deref(), Some("/work/app"));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn renders_output_properly() {
        let a = Antigravity::with_dir("/tmp".into());
        let out = a.render("PreInvocation", &HookReply::Inject("contexto recuperado".into()));
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["injectSteps"][0]["ephemeralMessage"], "contexto recuperado");

        let out = a.render("SessionStart", &HookReply::Inject("índice".into()));
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["injectSteps"][0]["systemMessage"]["systemMessage"], "índice");

        assert_eq!(a.render("PreInvocation", &HookReply::Nothing), "{}");
        assert_eq!(a.render("Stop", &HookReply::Nothing), r#"{"decision":"allow"}"#);
    }

    #[test]
    fn connect_and_disconnect_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let a = Antigravity::with_dir(dir.path().to_path_buf());
        let hooks_path = a.config_path();
        std::fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        std::fs::write(&hooks_path, r#"{"existing_tool": {"PreToolUse": []}}"#).unwrap();

        assert!(!a.is_connected().unwrap());

        let report = a.connect(&ctx(), false).unwrap();
        assert!(report.backup.is_some());
        assert!(a.is_connected().unwrap());

        let doc = config::read_json(&hooks_path).unwrap();
        assert!(doc.get("existing_tool").is_some(), "preserves other tools");
        assert_eq!(doc["menvane"]["SessionStart"][0]["command"], "'/opt/menvane' hook antigravity SessionStart");
        assert_eq!(doc["menvane"]["PreInvocation"][0]["command"], "'/opt/menvane' hook antigravity PreInvocation");
        assert_eq!(doc["menvane"]["Stop"][0]["command"], "'/opt/menvane' hook antigravity Stop");

        assert!(a.disconnect().unwrap());
        assert!(!a.is_connected().unwrap());

        let doc_after = config::read_json(&hooks_path).unwrap();
        assert!(doc_after.get("existing_tool").is_some());
        assert!(doc_after.get("menvane").is_none());
    }
}
