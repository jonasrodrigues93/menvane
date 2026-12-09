//! History readers for agent imports, sharing the live capture filters.

use anyhow::{Context, Result, bail};
use menvane_core::time::parse_iso8601_ms;
use menvane_core::{
    DEFAULT_MAX_TOOLS_PER_TURN, DEFAULT_TOOL_ARGS_CHARS, DEFAULT_TOOL_ERROR_CHARS, ImportedMessage, Role, ToolCall,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug, Default)]
pub struct ScanOpts {
    pub since_ms: Option<i64>,
}

#[derive(Debug, Default)]
pub struct AgentHistory {
    pub sessions: usize,
    pub messages: Vec<ImportedMessage>,
    pub notes: Vec<String>,
}

impl AgentHistory {
    fn push_session(&mut self, msgs: Vec<ImportedMessage>, opts: &ScanOpts) {
        let msgs: Vec<ImportedMessage> = msgs.into_iter().filter(|m| opts.since_ms.is_none_or(|s| m.ts >= s)).collect();
        if !msgs.is_empty() {
            self.sessions += 1;
            self.messages.extend(msgs);
        }
    }
}

fn modified_ms(path: &Path) -> Option<i64> {
    let t = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(t.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_millis() as i64)
}

fn skip_by_mtime(path: &Path, opts: &ScanOpts) -> bool {
    matches!((opts.since_ms, modified_ms(path)), (Some(s), Some(m)) if m < s)
}

fn msg(
    agent: &str,
    session: &str,
    cwd: &Option<String>,
    role: Role,
    text: String,
    ts: i64,
    key: String,
) -> ImportedMessage {
    msg_with_tools(agent, session, cwd, role, text, ts, key, Vec::new())
}

#[allow(clippy::too_many_arguments)]
fn msg_with_tools(
    agent: &str,
    session: &str,
    cwd: &Option<String>,
    role: Role,
    text: String,
    ts: i64,
    key: String,
    tools: Vec<ToolCall>,
) -> ImportedMessage {
    ImportedMessage {
        agent: agent.into(),
        session_id: session.into(),
        cwd: cwd.clone(),
        role,
        text,
        ts,
        source_key: key,
        tools,
    }
}

fn text_parts(parts: &[Value], type_name: &str) -> String {
    parts.iter().filter(|p| p["type"] == type_name).filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n\n")
}

pub fn extract_user_prompt(raw: &str) -> String {
    const START: &str = "<USER_REQUEST>";
    const END: &str = "</USER_REQUEST>";
    if let Some(start_idx) = raw.find(START) {
        let after_start = &raw[start_idx + START.len()..];
        if let Some(end_idx) = after_start.find(END) {
            return after_start[..end_idx].trim().to_string();
        }
        return after_start.trim().to_string();
    }
    raw.trim().to_string()
}

// ==================================================================== Claude Code

pub fn parse_claude_transcript(content: &str, fallback_session: &str) -> Vec<ImportedMessage> {
    const AGENT: &str = "claude-code";
    let mut out = Vec::new();
    let mut session = fallback_session.to_string();
    let mut cwd: Option<String> = None;
    let mut last_answer: Option<(String, String, i64, Vec<ToolCall>)> = None;
    let mut current_tools: Vec<ToolCall> = Vec::new();
    let mut tool_indices: HashMap<String, usize> = HashMap::new();

    let flush = |last: &mut Option<(String, String, i64, Vec<ToolCall>)>,
                 out: &mut Vec<ImportedMessage>,
                 session: &str,
                 cwd: &Option<String>| {
        if let Some((id, text, ts, tools)) = last.take()
            && !text.trim().is_empty()
        {
            out.push(msg_with_tools(AGENT, session, cwd, Role::Assistant, text, ts, format!("{session}:{id}"), tools));
        }
    };

    for line in content.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        if let Some(s) = v["sessionId"].as_str() {
            session = s.to_string();
        }
        if let Some(c) = v["cwd"].as_str() {
            cwd = Some(c.to_string());
        }
        let ts = v["timestamp"].as_str().and_then(parse_iso8601_ms).unwrap_or(0);
        let uuid = v["uuid"].as_str().unwrap_or_default();
        match v["type"].as_str() {
            Some("user") => {
                if v["isMeta"].as_bool() == Some(true) {
                    continue;
                }
                let content = &v["message"]["content"];
                if let Value::Array(parts) = content {
                    for p in parts {
                        if p.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let tool_use_id = p.get("tool_use_id").and_then(Value::as_str).unwrap_or_default();
                            let is_error = p.get("is_error").and_then(Value::as_bool) == Some(true);
                            if is_error && let Some(&idx) = tool_indices.get(tool_use_id) {
                                let err_raw = match p.get("content") {
                                    Some(Value::String(s)) => s.clone(),
                                    Some(Value::Array(arr)) => text_parts(arr, "text"),
                                    Some(other) => other.to_string(),
                                    None => String::new(),
                                };
                                let err_text = err_raw.chars().take(DEFAULT_TOOL_ERROR_CHARS).collect::<String>();
                                if !err_text.is_empty() {
                                    current_tools[idx].error = Some(err_text);
                                }
                            }
                        }
                    }
                    if parts.iter().any(|p| p.get("type").and_then(Value::as_str) == Some("tool_result")) {
                        continue;
                    }
                }
                let prompt = match content {
                    Value::String(s) => s.clone(),
                    Value::Array(parts) => text_parts(parts, "text"),
                    _ => continue,
                };
                flush(&mut last_answer, &mut out, &session, &cwd);
                current_tools.clear();
                tool_indices.clear();
                if !prompt.trim().is_empty() {
                    out.push(msg(AGENT, &session, &cwd, Role::User, prompt, ts, format!("{session}:{uuid}")));
                }
            }
            Some("attachment") if v["attachment"]["type"] == "queued_command" => {
                let a = &v["attachment"];
                let prompt = match &a["prompt"] {
                    Value::String(s) => s.clone(),
                    Value::Array(parts) => text_parts(parts, "text"),
                    _ => continue,
                };
                let ts = a["timestamp"].as_str().and_then(parse_iso8601_ms).unwrap_or(ts);
                flush(&mut last_answer, &mut out, &session, &cwd);
                current_tools.clear();
                tool_indices.clear();
                if !prompt.trim().is_empty() {
                    out.push(msg(AGENT, &session, &cwd, Role::User, prompt, ts, format!("{session}:{uuid}")));
                }
            }
            Some("assistant") => {
                let Some(parts) = v["message"]["content"].as_array() else { continue };
                for p in parts {
                    if p.get("type").and_then(Value::as_str) == Some("tool_use")
                        && current_tools.len() < DEFAULT_MAX_TOOLS_PER_TURN
                    {
                        let name = p.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                        let args_raw = match p.get("input") {
                            Some(Value::String(s)) => s.clone(),
                            Some(other) => serde_json::to_string(other).unwrap_or_default(),
                            None => String::new(),
                        };
                        let args = args_raw.chars().take(DEFAULT_TOOL_ARGS_CHARS).collect::<String>();
                        let id = p.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                        let idx = current_tools.len();
                        current_tools.push(ToolCall { name, args, error: None });
                        if !id.is_empty() {
                            tool_indices.insert(id, idx);
                        }
                    }
                }
                let text = text_parts(parts, "text");
                if text.trim().is_empty() {
                    continue;
                }
                let id = v["message"]["id"].as_str().unwrap_or(uuid).to_string();
                match &mut last_answer {
                    Some((last_id, acc, _, tools)) if *last_id == id => {
                        acc.push_str("\n\n");
                        acc.push_str(&text);
                        *tools = current_tools.clone();
                    }
                    _ => last_answer = Some((id, text, ts, current_tools.clone())),
                }
            }
            _ => {}
        }
    }
    flush(&mut last_answer, &mut out, &session, &cwd);
    out
}

pub fn scan_claude_code(config_dir: &Path, opts: &ScanOpts) -> Result<AgentHistory> {
    let mut h = AgentHistory::default();
    let projects = config_dir.join("projects");
    let Ok(dirs) = std::fs::read_dir(&projects) else { return Ok(h) };
    for dir in dirs.flatten().filter(|d| d.path().is_dir()) {
        let Ok(files) = std::fs::read_dir(dir.path()) else { continue };
        for f in files.flatten() {
            let path = f.path();
            if path.extension().is_none_or(|e| e != "jsonl") || skip_by_mtime(&path, opts) {
                continue;
            }
            match std::fs::read_to_string(&path) {
                Ok(content) => {
                    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    h.push_session(parse_claude_transcript(&content, &stem), opts);
                }
                Err(e) => h.notes.push(format!("{}: {e}", path.display())),
            }
        }
    }
    Ok(h)
}

// ==================================================================== Codex

pub fn parse_codex_rollout(content: &str) -> Option<Vec<ImportedMessage>> {
    const AGENT: &str = "codex";
    let mut lines = content.lines();
    let meta: Value = serde_json::from_str(lines.next()?).ok()?;
    if meta["type"] != "session_meta" {
        return None;
    }
    let p = &meta["payload"];
    if p["thread_source"].as_str().is_some_and(|s| s != "user") || p["source"].get("subagent").is_some() {
        return None;
    }
    let session = p["session_id"].as_str().or(p["id"].as_str())?.to_string();
    let cwd = p["cwd"].as_str().map(str::to_string);

    let parsed: Vec<(usize, Value)> =
        lines.enumerate().filter_map(|(n, l)| serde_json::from_str::<Value>(l).ok().map(|v| (n + 1, v))).collect();
    let has_user_events =
        parsed.iter().any(|(_, v)| v["type"] == "event_msg" && v["payload"]["type"] == "user_message");

    let mut out = Vec::new();
    let mut current_tools: Vec<ToolCall> = Vec::new();
    for (n, v) in &parsed {
        let n = *n - 1;
        let ts = v["timestamp"].as_str().and_then(parse_iso8601_ms).unwrap_or(0);
        let e = &v["payload"];
        if !has_user_events && v["type"] == "response_item" && e["type"] == "message" && e["role"] == "user" {
            current_tools.clear();
            let text = e["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p["type"] == "input_text")
                .filter_map(|p| p["text"].as_str())
                .filter(|t| !is_codex_injected(t))
                .collect::<Vec<_>>()
                .join("\n\n");
            if !text.trim().is_empty() {
                out.push(msg(AGENT, &session, &cwd, Role::User, text, ts, format!("{session}:L{}", n + 1)));
            }
            continue;
        }
        if ((v["type"] == "response_item" && e["type"] == "function_call") || e["type"] == "tool_call")
            && current_tools.len() < DEFAULT_MAX_TOOLS_PER_TURN
        {
            let name = e.get("name").or_else(|| e.get("tool")).and_then(Value::as_str).unwrap_or_default().to_string();
            let args_raw = match e.get("arguments").or_else(|| e.get("args")).or_else(|| e.get("input")) {
                Some(Value::String(s)) => s.clone(),
                Some(other) => serde_json::to_string(other).unwrap_or_default(),
                None => String::new(),
            };
            let args = args_raw.chars().take(DEFAULT_TOOL_ARGS_CHARS).collect::<String>();
            if !name.is_empty() {
                current_tools.push(ToolCall { name, args, error: None });
            }
        }
        if v["type"] != "event_msg" {
            continue;
        }
        match e["type"].as_str() {
            Some("user_message") => {
                current_tools.clear();
                if let Some(text) = e["message"].as_str().filter(|t| !t.trim().is_empty()) {
                    out.push(msg(AGENT, &session, &cwd, Role::User, text.into(), ts, format!("{session}:L{}", n + 1)));
                }
            }
            Some("task_complete") => {
                if let Some(text) = e["last_agent_message"].as_str().filter(|t| !t.trim().is_empty()) {
                    let turn = e["turn_id"].as_str().map(str::to_string).unwrap_or_else(|| format!("L{}", n + 1));
                    out.push(msg_with_tools(
                        AGENT,
                        &session,
                        &cwd,
                        Role::Assistant,
                        text.into(),
                        ts,
                        format!("{session}:{turn}"),
                        current_tools.clone(),
                    ));
                }
            }
            _ => {}
        }
    }
    Some(out)
}

fn is_codex_injected(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with('<') || t.starts_with("# AGENTS.md")
}

pub fn scan_codex(codex_home: &Path, opts: &ScanOpts) -> Result<AgentHistory> {
    let mut h = AgentHistory::default();
    let mut stack = vec![codex_home.join("sessions")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let is_rollout = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("rollout-"))
                && path.extension().is_some_and(|x| x == "jsonl");
            if !is_rollout || skip_by_mtime(&path, opts) {
                continue;
            }
            match std::fs::read_to_string(&path) {
                Ok(content) => {
                    if let Some(msgs) = parse_codex_rollout(&content) {
                        h.push_session(msgs, opts);
                    }
                }
                Err(e) => h.notes.push(format!("{}: {e}", path.display())),
            }
        }
    }
    Ok(h)
}

// ==================================================================== opencode

/// Directly exposes `type` and `text`/`content`, without an `info`/`parts` envelope.
pub fn parse_opencode_messages(session_id: &str, cwd: Option<&str>, messages: &Value) -> Vec<ImportedMessage> {
    const AGENT: &str = "opencode";
    let cwd = cwd.map(str::to_string);
    let text_of = |parts: &Value| -> String {
        parts
            .as_array()
            .map(|ps| {
                ps.iter()
                    .filter(|p| p["type"] == "text" && p["synthetic"].as_bool() != Some(true))
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n")
            })
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    let mut last_answer: Option<ImportedMessage> = None;
    let mut current_tools: Vec<ToolCall> = Vec::new();
    for m in messages.as_array().into_iter().flatten() {
        let info = if m.get("info").is_some() { &m["info"] } else { m };
        let id = info["id"].as_str().unwrap_or_default();
        let ts = info["time"]["created"].as_i64().unwrap_or(0);
        match info["role"].as_str().or_else(|| info["type"].as_str()) {
            Some("user") => {
                if let Some(a) = last_answer.take() {
                    out.push(a);
                }
                current_tools.clear();
                let text = info["text"].as_str().map(str::to_string).unwrap_or_else(|| text_of(&m["parts"]));
                if !text.trim().is_empty() {
                    out.push(msg(AGENT, session_id, &cwd, Role::User, text, ts, format!("{session_id}:{id}")));
                }
            }
            Some("assistant") => {
                if info["summary"].as_bool() == Some(true) {
                    continue;
                }
                let parts_arr =
                    m.get("parts").and_then(Value::as_array).or_else(|| info.get("content").and_then(Value::as_array));
                if let Some(parts) = parts_arr {
                    for p in parts {
                        let p_type = p.get("type").and_then(Value::as_str).unwrap_or_default();
                        if (p_type == "tool" || p_type == "tool_use" || p_type == "call")
                            && current_tools.len() < DEFAULT_MAX_TOOLS_PER_TURN
                        {
                            let name = p
                                .get("name")
                                .or_else(|| p.get("tool"))
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            let args_raw = match p
                                .get("args")
                                .or_else(|| p.get("input"))
                                .or_else(|| p.get("arguments"))
                                .or_else(|| p.get("state").and_then(|state| state.get("input")))
                            {
                                Some(Value::String(s)) => s.clone(),
                                Some(other) => serde_json::to_string(other).unwrap_or_default(),
                                None => String::new(),
                            };
                            let args = args_raw.chars().take(DEFAULT_TOOL_ARGS_CHARS).collect::<String>();
                            let err_raw = match p
                                .get("error")
                                .or_else(|| p.get("err"))
                                .or_else(|| p.get("state").and_then(|state| state.get("error")))
                            {
                                Some(Value::String(s)) => s.clone(),
                                Some(other) => other.to_string(),
                                None => String::new(),
                            };
                            let error = if err_raw.is_empty() {
                                None
                            } else {
                                Some(err_raw.chars().take(DEFAULT_TOOL_ERROR_CHARS).collect::<String>())
                            };
                            current_tools.push(ToolCall { name, args, error });
                        }
                    }
                }
                let text = if let Some(content) = info["content"].as_array() {
                    content
                        .iter()
                        .filter(|p| p["type"] == "text")
                        .filter_map(|p| p["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n\n")
                } else {
                    text_of(&m["parts"])
                };
                if !text.trim().is_empty() {
                    last_answer = Some(msg_with_tools(
                        AGENT,
                        session_id,
                        &cwd,
                        Role::Assistant,
                        text,
                        ts,
                        format!("{session_id}:{id}"),
                        current_tools.clone(),
                    ));
                }
            }
            _ => {}
        }
    }
    out.extend(last_answer);
    out
}

struct OpencodeServer {
    child: Child,
    base: String,
    auth: String,
}

impl OpencodeServer {
    fn start(bin: &Path) -> Result<Self> {
        let password = random_hex(16)?;
        let mut child = Command::new(bin)
            .args(["serve", "--hostname", "127.0.0.1", "--port", "0"])
            .env("OPENCODE_SERVER_PASSWORD", &password)
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("executando {} serve", bin.display()))?;
        let stdout = child.stdout.take().context("sem stdout do opencode")?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(pos) = line.find("http://") {
                    let _ = tx.send(line[pos..].trim().trim_end_matches('/').to_string());
                    break;
                }
            }
        });
        let base = match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(b) => b,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("o opencode serve não iniciou em 30s");
            }
        };
        let auth = format!("Basic {}", base64(format!("opencode:{password}").as_bytes()));
        Ok(Self { child, base, auth })
    }

    fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        Ok(self.get_with_cursor(path, query)?.0)
    }

    fn get_with_cursor(&self, path: &str, query: &[(&str, &str)]) -> Result<(Value, Option<String>)> {
        let mut req = ureq::get(format!("{}{path}", self.base)).header("Authorization", &self.auth);
        for (k, v) in query {
            req = req.query(*k, *v);
        }
        let resp = req.call().with_context(|| format!("GET {path}"))?;
        let cursor = resp
            .headers()
            .get("x-next-cursor")
            .and_then(|h| h.to_str().ok())
            .map(str::to_string)
            .filter(|c| !c.is_empty());
        let mut body = resp.into_body();
        let text = body.with_config().limit(1 << 30).read_to_string()?;
        Ok((serde_json::from_str(&text)?, cursor))
    }

    fn root_sessions(&self) -> Result<Vec<Value>> {
        self.global_sessions()
    }

    fn global_sessions(&self) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut q = vec![("parentID", "null"), ("limit", "200"), ("order", "desc")];
            if let Some(c) = &cursor {
                q.push(("cursor", c.as_str()));
                q.retain(|(k, _)| *k != "order");
            }
            let page = self.get("/api/session", &q)?;
            let items = page["data"].as_array().context("resposta inesperada de /api/session")?;
            if items.is_empty() {
                break;
            }
            out.extend(items.iter().cloned());
            match page["cursor"]["next"].as_str() {
                Some(n) if cursor.as_deref() != Some(n) => cursor = Some(n.to_string()),
                _ => break,
            }
        }
        Ok(out)
    }

    fn messages(&self, id: &str) -> Result<Value> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut q = vec![("limit", "200"), ("order", "asc")];
            if let Some(c) = &cursor {
                q.push(("cursor", c.as_str()));
                q.retain(|(k, _)| *k != "order");
            }
            let page = self.get(&format!("/api/session/{id}/message"), &q)?;
            let items = page["data"].as_array().context("resposta inesperada de /api/session/{id}/message")?;
            if items.is_empty() {
                break;
            }
            out.extend(items.iter().cloned());
            match page["cursor"]["next"].as_str() {
                Some(n) if cursor.as_deref() != Some(n) => cursor = Some(n.to_string()),
                _ => break,
            }
        }
        Ok(Value::Array(out))
    }
}

impl Drop for OpencodeServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn random_hex(n: usize) -> Result<String> {
    use std::io::Read;
    let mut buf = vec![0u8; n];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

pub fn opencode_bin() -> Option<PathBuf> {
    find_in_path("opencode").or_else(|| {
        let p = crate::home_dir().join(".opencode/bin/opencode");
        p.is_file().then_some(p)
    })
}

pub fn scan_opencode(opts: &ScanOpts, progress: &mut dyn FnMut(usize, usize)) -> Result<AgentHistory> {
    let db = crate::home_dir().join(".local/share/opencode/opencode.db");
    if db.exists() {
        return scan_opencode_db(&db, opts, progress);
    }
    scan_opencode_server(opts, progress)
}

fn scan_opencode_server(opts: &ScanOpts, progress: &mut dyn FnMut(usize, usize)) -> Result<AgentHistory> {
    let mut h = AgentHistory::default();
    let Some(bin) = opencode_bin() else {
        h.notes.push("binário do opencode não encontrado; histórico do opencode ignorado".into());
        return Ok(h);
    };
    let server = OpencodeServer::start(&bin)?;
    let mut seen = std::collections::HashSet::new();
    let sessions: Vec<Value> = server
        .root_sessions()?
        .into_iter()
        .filter(|s| !s["parentID"].is_string()) // subagente
        .filter(|s| opts.since_ms.is_none_or(|since| s["time"]["updated"].as_i64().unwrap_or(i64::MAX) >= since))
        .filter(|s| s["id"].as_str().is_some_and(|id| seen.insert(id.to_string())))
        .collect();
    let total = sessions.len();
    for (i, s) in sessions.iter().enumerate() {
        progress(i + 1, total);
        let Some(id) = s["id"].as_str() else { continue };
        let dir = s["location"]["directory"].as_str().or_else(|| s["directory"].as_str());
        match server.messages(id) {
            Ok(messages) => h.push_session(parse_opencode_messages(id, dir, &messages), opts),
            Err(e) => h.notes.push(format!("sessão {id}: {e:#}")),
        }
    }
    Ok(h)
}

/// Read both native schemas directly. Prefer v2 for IDs present in both tables.
pub(crate) fn scan_opencode_db(
    db: &Path,
    opts: &ScanOpts,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<AgentHistory> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let has = |name: &str| -> Result<bool> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [name],
            |r| r.get(0),
        )?)
    };
    let v1 = has("session")? && has("message")? && has("part")?;
    let v2 = has("session_v2")? && has("session_message")?;
    let query = match (v1, v2) {
        (true, true) => {
            "SELECT id,directory,MAX(time_updated,COALESCE((SELECT MAX(time_updated) FROM session_message WHERE session_id=session_v2.id),time_updated)),2 FROM session_v2 WHERE parent_id IS NULL UNION ALL SELECT id,directory,time_updated,1 FROM session WHERE parent_id IS NULL AND id NOT IN (SELECT id FROM session_v2)"
        }
        (true, false) => "SELECT id,directory,time_updated,1 FROM session WHERE parent_id IS NULL",
        (false, true) => {
            "SELECT id,directory,MAX(time_updated,COALESCE((SELECT MAX(time_updated) FROM session_message WHERE session_id=session_v2.id),time_updated)),2 FROM session_v2 WHERE parent_id IS NULL"
        }
        _ => return Ok(AgentHistory::default()),
    };
    let mut stmt = conn.prepare(query)?;
    let sessions: Vec<(String, String, i64, i64)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut history = AgentHistory::default();
    let total = sessions.len();
    for (index, (id, cwd, updated, version)) in sessions.into_iter().enumerate() {
        progress(index + 1, total);
        if opts.since_ms.is_some_and(|since| updated < since) {
            continue;
        }
        let mut messages = Vec::new();
        if version == 2 {
            let mut stmt = conn
                .prepare("SELECT id,type,time_created,data FROM session_message WHERE session_id=?1 ORDER BY seq,id")?;
            let rows = stmt.query_map([&id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?))
            })?;
            for row in rows {
                let (message_id, kind, created, data) = row?;
                if kind != "user" && kind != "assistant" {
                    continue;
                }
                let mut value: Value = serde_json::from_str(&data)?;
                value["id"] = message_id.into();
                value["type"] = kind.into();
                if value["time"]["created"].is_null() {
                    value["time"]["created"] = created.into();
                }
                messages.push(value);
            }
        } else {
            let mut stmt =
                conn.prepare("SELECT id,time_created,data FROM message WHERE session_id=?1 ORDER BY time_created,id")?;
            let rows =
                stmt.query_map([&id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?;
            for row in rows {
                let (message_id, created, data) = row?;
                let mut info: Value = serde_json::from_str(&data)?;
                info["id"] = message_id.clone().into();
                if info["time"]["created"].is_null() {
                    info["time"]["created"] = created.into();
                }
                let mut parts = Vec::new();
                let mut stmt = conn.prepare("SELECT data FROM part WHERE message_id=?1 ORDER BY time_created,id")?;
                let rows = stmt.query_map([&message_id], |r| r.get::<_, String>(0))?;
                for row in rows {
                    parts.push(serde_json::from_str::<Value>(&row?)?);
                }
                messages.push(serde_json::json!({"info":info,"parts":parts}));
            }
        }
        history.push_session(parse_opencode_messages(&id, Some(&cwd), &Value::Array(messages)), opts);
    }
    Ok(history)
}

// ==================================================================== Antigravity

pub fn parse_antigravity_transcript(content: &str, fallback_session: &str) -> Vec<ImportedMessage> {
    const AGENT: &str = "antigravity";
    let mut out = Vec::new();
    let session = fallback_session.to_string();
    let mut last_answer: Option<(String, String, i64, Vec<ToolCall>)> = None;
    let mut current_tools: Vec<ToolCall> = Vec::new();

    let mut cwd: Option<String> = None;
    for line in content.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if let Some(tool_calls) = v.get("tool_calls").and_then(Value::as_array) {
            for tc in tool_calls {
                if let Some(c) = tc.get("args").and_then(|a| a.get("Cwd")).and_then(Value::as_str) {
                    cwd = Some(c.to_string());
                    break;
                }
            }
        }
        if cwd.is_some() {
            break;
        }
    }

    let flush = |last: &mut Option<(String, String, i64, Vec<ToolCall>)>,
                 out: &mut Vec<ImportedMessage>,
                 session: &str,
                 cwd: &Option<String>| {
        if let Some((id, text, ts, tools)) = last.take()
            && !text.trim().is_empty()
        {
            out.push(msg_with_tools(AGENT, session, cwd, Role::Assistant, text, ts, format!("{session}:{id}"), tools));
        }
    };

    for line in content.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let source = v.get("source").and_then(Value::as_str).unwrap_or_default();
        let step_type = v.get("type").and_then(Value::as_str).unwrap_or_default();
        let step_index = v.get("step_index").and_then(Value::as_i64).unwrap_or(0);
        let ts = v.get("created_at").and_then(Value::as_str).and_then(parse_iso8601_ms).unwrap_or(0);

        if step_type == "USER_INPUT" && (source == "USER_EXPLICIT" || source.is_empty()) {
            flush(&mut last_answer, &mut out, &session, &cwd);
            current_tools.clear();
            let raw = v.get("content").and_then(Value::as_str).unwrap_or_default();
            let prompt = extract_user_prompt(raw);
            if !prompt.is_empty() {
                out.push(msg(AGENT, &session, &cwd, Role::User, prompt, ts, format!("{session}:{step_index}")));
            }
        } else if let Some(text) = crate::antigravity::final_response(&v) {
            match &mut last_answer {
                Some((_, acc, _, tools)) => {
                    *acc = text;
                    *tools = current_tools.clone();
                }
                None => last_answer = Some((step_index.to_string(), text, ts, current_tools.clone())),
            }
        } else if source == "MODEL" && step_type == "PLANNER_RESPONSE" {
            if let Some(tool_calls) = v.get("tool_calls").and_then(Value::as_array) {
                for tc in tool_calls {
                    if current_tools.len() < DEFAULT_MAX_TOOLS_PER_TURN {
                        let name = tc.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                        let args_raw = match tc.get("args") {
                            Some(Value::String(s)) => s.clone(),
                            Some(other) => serde_json::to_string(other).unwrap_or_default(),
                            None => String::new(),
                        };
                        let args = args_raw.chars().take(DEFAULT_TOOL_ARGS_CHARS).collect::<String>();
                        current_tools.push(ToolCall { name, args, error: None });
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
                && let Some(last_tool) = current_tools.last_mut()
            {
                last_tool.error = Some(err_text);
            }
        }
    }
    flush(&mut last_answer, &mut out, &session, &cwd);
    out
}

pub fn scan_antigravity(
    gemini_dir: &Path,
    opts: &ScanOpts,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<AgentHistory> {
    let mut h = AgentHistory::default();
    let candidates = [gemini_dir.join("antigravity-cli").join("brain"), gemini_dir.join("antigravity").join("brain")];

    let mut session_dirs = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for brain in &candidates {
        let Ok(dirs) = std::fs::read_dir(brain) else { continue };
        for entry in dirs.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            if seen.insert(name) {
                session_dirs.push(path);
            }
        }
    }

    let total = session_dirs.len();
    for (done, dir) in session_dirs.into_iter().enumerate() {
        progress(done + 1, total);
        let logs = dir.join(".system_generated").join("logs");
        let full = logs.join("transcript_full.jsonl");
        let compact = logs.join("transcript.jsonl");
        let transcript_path = if full.exists() {
            full
        } else if compact.exists() {
            compact
        } else {
            continue;
        };

        if skip_by_mtime(&transcript_path, opts) {
            continue;
        }

        match std::fs::read_to_string(&transcript_path) {
            Ok(content) => {
                let stem = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
                h.push_session(parse_antigravity_transcript(&content, &stem), opts);
            }
            Err(e) => h.notes.push(format!("{}: {e}", transcript_path.display())),
        }
    }
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn jsonl(lines: &[Value]) -> String {
        lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn claude_pairs_prompt_with_final_text_and_skips_noise() {
        let t = jsonl(&[
            json!({"type": "user", "sessionId": "S", "cwd": "/p", "uuid": "u1", "timestamp": "2026-09-01T10:00:00Z", "message": {"content": "<local-command-caveat>x</local-command-caveat>"}, "isMeta": true}),
            json!({"type": "user", "sessionId": "S", "cwd": "/p", "uuid": "u2", "timestamp": "2026-09-01T10:00:01Z", "message": {"content": "Como rodo os testes?"}}),
            json!({"type": "attachment", "sessionId": "S", "uuid": "a1", "attachment": {"type": "hook_additional_context", "content": "contexto injetado"}}),
            json!({"type": "assistant", "sessionId": "S", "uuid": "x1", "timestamp": "2026-09-01T10:00:02Z", "message": {"id": "m1", "content": [{"type": "text", "text": "Vou olhar o projeto."}]}}),
            json!({"type": "assistant", "sessionId": "S", "uuid": "x2", "timestamp": "2026-09-01T10:00:03Z", "message": {"id": "m1", "content": [{"type": "tool_use", "id": "t"}]}}),
            json!({"type": "user", "sessionId": "S", "uuid": "r1", "message": {"content": [{"type": "tool_result", "content": "ok"}]}}),
            json!({"type": "assistant", "sessionId": "S", "uuid": "x3", "timestamp": "2026-09-01T10:00:05Z", "message": {"id": "m2", "content": [{"type": "text", "text": "Rode cargo test."}]}}),
            json!({"type": "assistant", "sessionId": "S", "uuid": "x4", "timestamp": "2026-09-01T10:00:05Z", "message": {"id": "m2", "content": [{"type": "text", "text": "Todos passam."}]}}),
            json!({"type": "assistant", "sessionId": "S", "uuid": "s1", "isSidechain": true, "message": {"id": "m9", "content": [{"type": "text", "text": "subagente"}]}}),
            json!({"type": "attachment", "sessionId": "S", "uuid": "q1", "timestamp": "2026-09-01T10:01:00Z", "attachment": {"type": "queued_command", "prompt": "E o lint?"}}),
        ]);
        let m = parse_claude_transcript(&t, "fallback");
        let view: Vec<(Role, &str, &str)> =
            m.iter().map(|x| (x.role, x.text.as_str(), x.source_key.as_str())).collect();
        assert_eq!(
            view,
            vec![
                (Role::User, "Como rodo os testes?", "S:u2"),
                (Role::Assistant, "Rode cargo test.\n\nTodos passam.", "S:m2"),
                (Role::User, "E o lint?", "S:q1"),
            ]
        );
        assert_eq!(m[0].cwd.as_deref(), Some("/p"));
        assert_eq!(m[0].ts, parse_iso8601_ms("2026-09-01T10:00:01Z").unwrap());
    }

    #[test]
    fn codex_uses_user_message_and_task_complete() {
        let t = jsonl(&[
            json!({"timestamp": "2026-09-01T10:00:00Z", "type": "session_meta", "payload": {"id": "C", "session_id": "C", "cwd": "/w", "thread_source": "user"}}),
            json!({"timestamp": "2026-09-01T10:00:01Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>x</environment_context>"}]}}),
            json!({"timestamp": "2026-09-01T10:00:01Z", "type": "event_msg", "payload": {"type": "user_message", "message": "Corrija o bug do parser"}}),
            json!({"timestamp": "2026-09-01T10:00:02Z", "type": "event_msg", "payload": {"type": "agent_message", "message": "Olhando...", "phase": "commentary"}}),
            json!({"timestamp": "2026-09-01T10:00:09Z", "type": "event_msg", "payload": {"type": "task_complete", "turn_id": "T1", "last_agent_message": "Corrigido: faltava tratar o fuso."}}),
            json!({"timestamp": "2026-09-01T10:01:00Z", "type": "event_msg", "payload": {"type": "task_complete", "turn_id": "T2", "last_agent_message": null}}),
        ]);
        let m = parse_codex_rollout(&t).unwrap();
        let view: Vec<(Role, &str, &str)> =
            m.iter().map(|x| (x.role, x.text.as_str(), x.source_key.as_str())).collect();
        assert_eq!(
            view,
            vec![
                (Role::User, "Corrija o bug do parser", "C:L2"),
                (Role::Assistant, "Corrigido: faltava tratar o fuso.", "C:T1")
            ]
        );
        let old = jsonl(&[
            json!({"timestamp": "2026-08-07T10:00:00Z", "type": "session_meta", "payload": {"id": "O", "cwd": "/w"}}),
            json!({"timestamp": "2026-08-07T10:00:01Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "# AGENTS.md instructions for /w"}]}}),
            json!({"timestamp": "2026-08-07T10:00:01Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>x</environment_context>"}, {"type": "input_text", "text": "Adicione testes ao módulo"}]}}),
            json!({"timestamp": "2026-08-07T10:00:09Z", "type": "event_msg", "payload": {"type": "task_complete", "turn_id": "T1", "last_agent_message": "Testes adicionados."}}),
        ]);
        let m = parse_codex_rollout(&old).unwrap();
        assert_eq!(
            m.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(),
            vec!["Adicione testes ao módulo", "Testes adicionados."]
        );
        let sub = jsonl(&[json!({"type": "session_meta", "payload": {"id": "X", "thread_source": "subagent"}})]);
        assert!(parse_codex_rollout(&sub).is_none());
        let guardian =
            jsonl(&[json!({"type": "session_meta", "payload": {"id": "X", "thread_source": "guardian_review"}})]);
        assert!(parse_codex_rollout(&guardian).is_none());
    }

    #[test]
    fn opencode_skips_synthetic_and_summaries() {
        let msgs = json!([
            {"info": {"id": "m1", "role": "user", "time": {"created": 1000}, "summary": {"diffs": []}},
             "parts": [{"type": "text", "text": "Explique o módulo de cache"}, {"type": "text", "text": "<menvane-episodes>x</menvane-episodes>", "synthetic": true}]},
            {"info": {"id": "m2", "role": "assistant", "time": {"created": 2000}}, "parts": [{"type": "reasoning", "text": "hmm"}, {"type": "text", "text": "Parcial."}]},
            {"info": {"id": "m3", "role": "assistant", "time": {"created": 3000}}, "parts": [{"type": "tool"}, {"type": "text", "text": "O cache usa LRU com TTL."}]},
            {"info": {"id": "m4", "role": "assistant", "time": {"created": 4000}, "summary": true}, "parts": [{"type": "text", "text": "Resumo da compactação"}]},
        ]);
        let m = parse_opencode_messages("ses_1", Some("/w"), &msgs);
        let view: Vec<(Role, &str, &str)> =
            m.iter().map(|x| (x.role, x.text.as_str(), x.source_key.as_str())).collect();
        assert_eq!(
            view,
            vec![
                (Role::User, "Explique o módulo de cache", "ses_1:m1"),
                (Role::Assistant, "O cache usa LRU com TTL.", "ses_1:m3")
            ]
        );
    }

    #[test]
    fn opencode_v2_projected_messages() {
        let msgs = json!([
            {"id": "msg_1", "type": "user", "time": {"created": 1000}, "text": "Explique o cache"},
            {"id": "msg_2", "type": "synthetic", "time": {"created": 1100}, "text": "contexto injetado"},
            {"id": "msg_3", "type": "assistant", "time": {"created": 2000}, "content": [
                {"type": "reasoning", "text": "pensando"}, {"type": "text", "text": "Resposta parcial"}
            ]},
            {"id": "msg_4", "type": "assistant", "time": {"created": 3000}, "content": [
                {"type": "tool", "name": "read"}, {"type": "text", "text": "O cache usa LRU."}
            ]},
            {"id": "msg_5", "type": "compaction", "time": {"created": 4000}, "summary": "resumo"}
        ]);
        let m = parse_opencode_messages("ses_1", Some("/w"), &msgs);
        assert_eq!(m.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), ["Explique o cache", "O cache usa LRU."]);
        assert_eq!(m[0].source_key, "ses_1:msg_1");
        assert_eq!(m[1].source_key, "ses_1:msg_4");
    }

    #[test]
    fn opencode_database_history_reads_v1_v2_and_deduplicates() {
        for versions in [(true, false), (false, true), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("opencode.db");
            let conn = Connection::open(&db).unwrap();
            if versions.0 {
                conn.execute_batch(
                    "CREATE TABLE session(id TEXT PRIMARY KEY,parent_id TEXT,directory TEXT,time_created INTEGER,time_updated INTEGER);
                     CREATE TABLE message(id TEXT PRIMARY KEY,session_id TEXT,time_created INTEGER,time_updated INTEGER,data TEXT);
                     CREATE TABLE part(id TEXT PRIMARY KEY,message_id TEXT,session_id TEXT,time_created INTEGER,time_updated INTEGER,data TEXT);
                     INSERT INTO session VALUES('old',NULL,'/tmp',1,21);
                     INSERT INTO message VALUES('old-user','old',11,11,'{\"role\":\"user\"}');
                     INSERT INTO message VALUES('old-answer','old',21,21,'{\"role\":\"assistant\"}');
                     INSERT INTO part VALUES('p1','old-user','old',11,11,'{\"type\":\"text\",\"text\":\"old prompt\"}');
                     INSERT INTO part VALUES('p2','old-answer','old',21,21,'{\"type\":\"text\",\"text\":\"old answer\"}');",
                ).unwrap();
            }
            if versions.1 {
                conn.execute_batch(
                    "CREATE TABLE session_v2(id TEXT PRIMARY KEY,project_id TEXT,workspace_id TEXT,parent_id TEXT,fork_session_id TEXT,slug TEXT,directory TEXT,path TEXT,title TEXT,version TEXT,time_created INTEGER,time_updated INTEGER);
                     CREATE TABLE session_message(id TEXT PRIMARY KEY,session_id TEXT,type TEXT,seq INTEGER,time_created INTEGER,time_updated INTEGER,data TEXT);
                     INSERT INTO session_v2 VALUES('new','project',NULL,NULL,NULL,'slug','/tmp',NULL,'title','2.0.17',10,30);
                     INSERT INTO session_v2 VALUES('child','project',NULL,'new',NULL,'child','/tmp',NULL,'child','2.0.17',10,30);
                     INSERT INTO session_message VALUES('new-user','new','user',1,12,12,'{\"text\":\"new prompt\"}');
                     INSERT INTO session_message VALUES('new-answer','new','assistant',2,22,30,'{\"content\":[{\"type\":\"tool\",\"name\":\"read\",\"state\":{\"input\":{\"path\":\"x\"}}},{\"type\":\"text\",\"text\":\"new answer\"}]}');
                     INSERT INTO session_message VALUES('child-user','child','user',1,13,13,'{\"text\":\"delegated prompt\"}');",
                ).unwrap();
            }
            if versions == (true, true) {
                conn.execute_batch("INSERT INTO session VALUES('new',NULL,'/tmp',1,30)").unwrap();
            }
            drop(conn);
            let history = scan_opencode_db(&db, &ScanOpts::default(), &mut |_, _| {}).unwrap();
            assert_eq!(history.sessions, usize::from(versions.0) + usize::from(versions.1));
            assert_eq!(history.messages.iter().filter(|m| m.text == "new prompt").count(), usize::from(versions.1));
            assert!(!history.messages.iter().any(|m| m.text == "delegated prompt"));
            if versions.1 {
                let answer = history.messages.iter().find(|m| m.text == "new answer").unwrap();
                assert_eq!(answer.tools[0].name, "read");
                assert!(answer.tools[0].args.contains("path"));
            }
            let recent = scan_opencode_db(&db, &ScanOpts { since_ms: Some(22) }, &mut |_, _| {}).unwrap();
            assert_eq!(recent.messages.iter().filter(|m| m.role == Role::User).count(), 0);
        }
    }

    #[test]
    fn since_filters_messages() {
        let mut h = AgentHistory::default();
        let mk = |ts| msg("a", "s", &None, Role::User, "x".into(), ts, format!("k{ts}"));
        h.push_session(vec![mk(10), mk(20)], &ScanOpts { since_ms: Some(15) });
        h.push_session(vec![mk(5)], &ScanOpts { since_ms: Some(15) });
        assert_eq!(h.messages.len(), 1);
        assert_eq!(h.sessions, 1);
    }

    #[test]
    fn base64_encodes() {
        assert_eq!(base64(b"opencode:abc"), "b3BlbmNvZGU6YWJj");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
    }

    #[test]
    fn antigravity_pairs_prompt_with_final_text_and_skips_noise() {
        let t = jsonl(&[
            json!({"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "created_at": "2026-09-01T10:00:00Z", "content": "<USER_REQUEST>\nComo rodo os testes?\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\ntime\n</ADDITIONAL_METADATA>"}),
            json!({"step_index": 1, "source": "SYSTEM_SDK", "type": "EPHEMERAL_MESSAGE", "created_at": "2026-09-01T10:00:01Z", "content": "ephemeral info"}),
            json!({"step_index": 2, "source": "MODEL", "type": "PLANNER_RESPONSE", "created_at": "2026-09-01T10:00:02Z", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "cargo test", "Cwd": "/project"}}]}),
            json!({"step_index": 3, "source": "MODEL", "type": "GENERIC", "created_at": "2026-09-01T10:00:04Z", "content": "test result ok"}),
            json!({"step_index": 4, "source": "MODEL", "type": "PLANNER_RESPONSE", "created_at": "2026-09-01T10:00:05Z", "content": "Rode cargo test.\n\nTodos passam."}),
            json!({"step_index": 5, "source": "USER_EXPLICIT", "type": "USER_INPUT", "created_at": "2026-09-01T10:01:00Z", "content": "E o clippy?"}),
            json!({"step_index": 6, "source": "MODEL", "type": "PLANNER_RESPONSE", "created_at": "2026-09-01T10:01:05Z", "content": "Vou rodar.", "tool_calls": [{"name": "run_command"}]}),
            json!({"step_index": 7, "source": "MODEL", "type": "PLANNER_RESPONSE", "created_at": "2026-09-01T10:01:06Z", "content": "Rodando clippy..."}),
            json!({"step_index": 8, "source": "MODEL", "type": "PLANNER_RESPONSE", "created_at": "2026-09-01T10:01:09Z", "content": "Rode cargo clippy."}),
        ]);
        let m = parse_antigravity_transcript(&t, "S1");
        let view: Vec<(Role, &str, &str)> =
            m.iter().map(|x| (x.role, x.text.as_str(), x.source_key.as_str())).collect();
        assert_eq!(
            view,
            vec![
                (Role::User, "Como rodo os testes?", "S1:0"),
                (Role::Assistant, "Rode cargo test.\n\nTodos passam.", "S1:4"),
                (Role::User, "E o clippy?", "S1:5"),
                (Role::Assistant, "Rode cargo clippy.", "S1:7"),
            ]
        );
        assert_eq!(m[0].cwd.as_deref(), Some("/project"));
        assert_eq!(m[0].ts, parse_iso8601_ms("2026-09-01T10:00:00Z").unwrap());
    }
}
