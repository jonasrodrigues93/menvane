use crate::identity;
use anyhow::{Context, Result};
use menvane_core::{EventKind, TranscriptEvent, time::parse_iso8601_ms};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct ReadConfig {
    pub claude_code_path: PathBuf,
    pub codex_path: PathBuf,
    pub opencode_path: PathBuf,
    pub antigravity_path: PathBuf,
    pub max_tool_output_chars: usize,
    /// Codex `session_meta.payload.source.subagent.other` values excluded from capture.
    pub ignored_codex_subagent_kinds: Vec<String>,
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        _ => v.to_string(),
    }
}
fn field(v: &Value, key: &str) -> String {
    value_text(&v[key])
}
fn parts(v: &Value, kind: &str) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["type"] == kind)
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}
fn text_parts(v: &Value, kind: &str, separator: &str) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["type"] == kind)
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join(separator)
}
#[allow(clippy::too_many_arguments)]
fn event(
    agent: &str,
    session: &str,
    parent: Option<&str>,
    cwd: Option<&str>,
    machine: &str,
    source: String,
    ts: i64,
    kind: EventKind,
    content: String,
    call_id: Option<String>,
) -> TranscriptEvent {
    let project = cwd.and_then(|cwd| identity::resolve(cwd, machine));
    TranscriptEvent {
        source_key: format!("{agent}:{session}:{source}"),
        agent: agent.into(),
        session_id: session.into(),
        parent_session_id: parent.map(str::to_string),
        project_id: project.as_ref().map(|project| project.key.clone()),
        project_name: project.map(|project| project.name),
        cwd: cwd.map(str::to_string),
        machine: machine.into(),
        occurred_at_ms: ts,
        kind,
        content,
        tool_call_id: call_id,
    }
}
fn walk(dir: &Path, out: &mut Vec<PathBuf>, accept: &dyn Fn(&Path) -> bool) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            walk(&p, out, accept);
        } else if accept(&p) {
            out.push(p);
        }
    }
}
fn json_lines(path: &Path) -> Result<Vec<(usize, Value)>> {
    let content = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
    Ok(content.lines().enumerate().filter_map(|(i, line)| serde_json::from_str(line).ok().map(|v| (i, v))).collect())
}
fn short(s: String, limit: usize) -> String {
    s.chars().take(limit).collect()
}

pub fn claude(path: &Path, machine: &str, limit: usize) -> Result<Vec<TranscriptEvent>> {
    claude_rows(path, json_lines(path)?, machine, limit)
}
fn claude_rows(path: &Path, rows: Vec<(usize, Value)>, machine: &str, limit: usize) -> Result<Vec<TranscriptEvent>> {
    let fallback = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let session_cwd = rows.iter().find_map(|(_, v)| v["cwd"].as_str().map(str::to_string));
    let first_ts =
        rows.iter().find_map(|(_, v)| v["timestamp"].as_str().and_then(parse_iso8601_ms)).unwrap_or_default();
    let mut last_ts = first_ts;
    let mut out = Vec::new();
    for (i, v) in rows {
        let native_session = v["sessionId"].as_str().unwrap_or(&fallback);
        let parent = v["agentId"].as_str().and_then(|_| path.parent()?.parent()?.file_name()?.to_str());
        let session = if parent.is_some() { v["agentId"].as_str().unwrap_or(&fallback) } else { native_session };
        let cwd = v["cwd"].as_str().or(session_cwd.as_deref());
        let ts = match v["timestamp"].as_str().and_then(parse_iso8601_ms) {
            Some(t) => {
                last_ts = t;
                t
            }
            None => last_ts,
        };
        let key = v["uuid"].as_str().map(str::to_string).unwrap_or_else(|| format!("line:{i}"));
        if parent.is_some() && i == 0 {
            out.push(event(
                "claude-code",
                session,
                parent,
                cwd,
                machine,
                "subagent".into(),
                first_ts,
                EventKind::SubagentStart,
                "subagent".into(),
                None,
            ));
        }
        let mut push = |suffix: &str, kind, content: String, call| {
            // A subagent's first "user" message is the prompt the parent agent wrote, not something the user typed.
            if !content.trim().is_empty() && !(parent.is_some() && kind == EventKind::UserInput) {
                out.push(event(
                    "claude-code",
                    session,
                    parent,
                    cwd,
                    machine,
                    format!("{key}:{suffix}"),
                    ts,
                    kind,
                    content,
                    call,
                ));
            }
        };
        if v["type"] == "user" && v["isMeta"] != true {
            match &v["message"]["content"] {
                Value::String(s) => push("user", EventKind::UserInput, s.clone(), None),
                Value::Array(items) => {
                    // Text blocks in one native user message form one input/turn.
                    push("user", EventKind::UserInput, text_parts(&v["message"]["content"], "text", "\n\n"), None);
                    for (n, p) in items.iter().enumerate() {
                        if p["type"] == "tool_result" {
                            push(
                                &format!("result:{n}"),
                                EventKind::ToolOutput,
                                short(field(p, "content"), limit),
                                p["tool_use_id"].as_str().map(str::to_string),
                            );
                        }
                    }
                }
                _ => {}
            }
        } else if v["type"] == "assistant" {
            if let Some(items) = v["message"]["content"].as_array() {
                for (n, p) in items.iter().enumerate() {
                    match p["type"].as_str() {
                        Some("text") => push(&format!("text:{n}"), EventKind::Response, field(p, "text"), None),
                        Some("thinking") => {
                            push(&format!("thinking:{n}"), EventKind::Reasoning, field(p, "thinking"), None)
                        }
                        Some("tool_use") => push(
                            &format!("tool:{n}"),
                            EventKind::ToolCall,
                            format!("{} {}", field(p, "name"), field(p, "input")),
                            p["id"].as_str().map(str::to_string),
                        ),
                        _ => {}
                    }
                }
            }
        } else if v["type"] == "system" && v["subtype"] == "compact_boundary" {
            push("compact", EventKind::Compaction, field(&v, "content"), None);
        }
    }
    Ok(out)
}

pub fn codex(path: &Path, machine: &str, limit: usize, ignored_kinds: &[String]) -> Result<Vec<TranscriptEvent>> {
    codex_rows(path, json_lines(path)?, machine, limit, ignored_kinds)
}
fn codex_rows(
    _path: &Path,
    rows: Vec<(usize, Value)>,
    machine: &str,
    limit: usize,
    ignored_kinds: &[String],
) -> Result<Vec<TranscriptEvent>> {
    let Some(meta) = rows.iter().find(|(_, v)| v["type"] == "session_meta").map(|(_, v)| v["payload"].clone()) else {
        return Ok(vec![]);
    };
    let session = meta["session_id"].as_str().or(meta["id"].as_str()).unwrap_or_default();
    if meta["source"]["subagent"]["other"]
        .as_str()
        .is_some_and(|kind| ignored_kinds.iter().any(|ignored| ignored == kind))
    {
        return Ok(vec![]);
    }
    let parent = meta["parent_thread_id"]
        .as_str()
        .or(meta["source"]["subagent"]["parent_thread_id"].as_str())
        .or(meta["source"]["subagent"]["thread_id"].as_str());
    let cwd = meta["cwd"].as_str();
    let meta_ts = meta["timestamp"]
        .as_str()
        .and_then(parse_iso8601_ms)
        .or_else(|| rows.iter().find_map(|(_, v)| v["timestamp"].as_str().and_then(parse_iso8601_ms)))
        .unwrap_or_default();
    let mut last_ts = meta_ts;
    let mut out = Vec::new();
    if let Some(p) = parent {
        out.push(event(
            "codex",
            session,
            Some(p),
            cwd,
            machine,
            "subagent".into(),
            meta_ts,
            EventKind::SubagentStart,
            String::from("subagent"),
            None,
        ));
    }
    let has_user_event = rows.iter().any(|(_, v)| v["type"] == "event_msg" && v["payload"]["type"] == "user_message");
    for (i, v) in rows {
        let ts = match v["timestamp"].as_str().and_then(parse_iso8601_ms) {
            Some(t) => {
                last_ts = t;
                t
            }
            None => last_ts,
        };
        let p = &v["payload"];
        let mut push = |suffix: &str, kind, content: String, call| {
            // A subagent's input is the prompt written by its parent agent, not by the user.
            if !content.trim().is_empty() && !(parent.is_some() && kind == EventKind::UserInput) {
                out.push(event(
                    "codex",
                    session,
                    parent,
                    cwd,
                    machine,
                    format!("{i}:{suffix}"),
                    ts,
                    kind,
                    content,
                    call,
                ));
            }
        };
        if v["type"] == "response_item" {
            match p["type"].as_str() {
                Some("message") if p["role"] == "user" && !has_user_event => {
                    push("user", EventKind::UserInput, text_parts(&p["content"], "input_text", ""), None);
                }
                Some("message") if p["role"] == "assistant" => {
                    for (n, part) in p["content"].as_array().into_iter().flatten().enumerate() {
                        if part["type"] == "output_text" {
                            push(&format!("answer:{n}"), EventKind::Response, field(part, "text"), None);
                        }
                    }
                }
                Some("reasoning") => {
                    let summary = parts(&p["summary"], "summary_text");
                    push("reasoning", EventKind::Reasoning, summary, None);
                }
                Some("function_call" | "custom_tool_call") => push(
                    "call",
                    EventKind::ToolCall,
                    format!(
                        "{} {}",
                        field(p, "name"),
                        p.get("arguments").or_else(|| p.get("input")).map(value_text).unwrap_or_default()
                    ),
                    p["call_id"].as_str().map(str::to_string),
                ),
                Some("function_call_output" | "custom_tool_call_output") => push(
                    "output",
                    EventKind::ToolOutput,
                    short(field(p, "output"), limit),
                    p["call_id"].as_str().map(str::to_string),
                ),
                _ => {}
            }
        } else if v["type"] == "event_msg" && p["type"] == "user_message" {
            push("user", EventKind::UserInput, field(p, "message"), None);
        } else if v["type"] == "compacted" {
            push(
                "compact",
                EventKind::Compaction,
                p["message"].as_str().filter(|s| !s.is_empty()).unwrap_or("compaction").into(),
                None,
            );
        }
    }
    Ok(out)
}

/// First workspace of a conversation in `conversation_summaries.db`, which sits in the app directory
/// holding `brain/<session>/.system_generated/logs/<transcript>`.
fn antigravity_workspace(transcript: &Path, session: &str) -> Option<String> {
    let db = transcript.ancestors().nth(5)?.join("conversation_summaries.db");
    let connection = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let uris: String = connection
        .query_row("SELECT workspace_uris FROM conversation_summaries WHERE conversation_id=?1", [session], |row| {
            row.get(0)
        })
        .ok()?;
    let uris: Vec<String> = serde_json::from_str(&uris).ok()?;
    uris.iter().find_map(|uri| file_uri_path(uri))
}

fn file_uri_path(uri: &str) -> Option<String> {
    let encoded = uri.strip_prefix("file://")?.as_bytes();
    let mut decoded = Vec::with_capacity(encoded.len());
    let mut i = 0;
    while i < encoded.len() {
        let escaped = (encoded[i] == b'%')
            .then(|| encoded.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                i += 3;
            }
            None => {
                decoded.push(encoded[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(decoded).ok().filter(|path| !path.is_empty())
}

pub fn antigravity(path: &Path, machine: &str, limit: usize) -> Result<Vec<TranscriptEvent>> {
    antigravity_rows(path, json_lines(path)?, machine, limit)
}
fn antigravity_rows(
    path: &Path,
    rows: Vec<(usize, Value)>,
    machine: &str,
    limit: usize,
) -> Result<Vec<TranscriptEvent>> {
    let session = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    // The workspace Antigravity recorded for the conversation wins: a command's `Cwd` may be outside it,
    // and many conversations run no command at all.
    let cwd = antigravity_workspace(path, &session)
        .or_else(|| {
            rows.iter()
                .flat_map(|(_, v)| v["tool_calls"].as_array().into_iter().flatten())
                .find_map(|tc| tc["args"]["Cwd"].as_str())
                .map(str::to_string)
        })
        .or_else(|| {
            rows.iter().find_map(|(_, v)| {
                let content = v["content"].as_str()?;
                let marker = "Active Workspaces:\n- ";
                let idx = content.find(marker)?;
                let rest = &content[idx + marker.len()..];
                let line = rest.lines().next()?.trim();
                (!line.is_empty()).then(|| line.to_string())
            })
        })
        .or_else(|| {
            let f = std::fs::File::open(path).ok()?;
            let mut reader = BufReader::new(f.take(65536));
            let mut line = String::new();
            while reader.read_line(&mut line).ok()? > 0 {
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && let Some(content) = v["content"].as_str()
                {
                    let marker = "Active Workspaces:\n- ";
                    if let Some(idx) = content.find(marker) {
                        let rest = &content[idx + marker.len()..];
                        if let Some(l) = rest.lines().next() {
                            let trimmed = l.trim();
                            if !trimmed.is_empty() {
                                return Some(trimmed.to_string());
                            }
                        }
                    }
                }
                line.clear();
            }
            None
        });
    let first_ts =
        rows.iter().find_map(|(_, v)| v["created_at"].as_str().and_then(parse_iso8601_ms)).unwrap_or_default();
    let mut last_ts = first_ts;
    let mut out = Vec::new();
    for (i, v) in rows {
        let ts = match v["created_at"].as_str().and_then(parse_iso8601_ms) {
            Some(t) => {
                last_ts = t;
                t
            }
            None => last_ts,
        };
        let key = v["step_index"].as_i64().map(|x| x.to_string()).unwrap_or_else(|| i.to_string());
        let mut push = |suffix: &str, kind, content: String| {
            if !content.trim().is_empty() {
                out.push(event(
                    "antigravity",
                    &session,
                    None,
                    cwd.as_deref(),
                    machine,
                    format!("{key}:{suffix}"),
                    ts,
                    kind,
                    content,
                    None,
                ));
            }
        };
        match v["type"].as_str() {
            Some("USER_INPUT") if v["source"] == "USER_EXPLICIT" => {
                push("user", EventKind::UserInput, crate::history::extract_user_prompt(&field(&v, "content")))
            }
            Some("PLANNER_RESPONSE") => {
                if let Some(c) = v["content"].as_str() {
                    push("reasoning", EventKind::Reasoning, c.into());
                }
                for (n, tc) in v["tool_calls"].as_array().into_iter().flatten().enumerate() {
                    push(
                        &format!("call:{n}"),
                        EventKind::ToolCall,
                        format!("{} {}", field(tc, "name"), field(tc, "args")),
                    );
                }
            }
            Some("GENERIC") if v["source"] == "MODEL" => push("response", EventKind::Response, field(&v, "content")),
            Some("GENERIC" | "SYSTEM_MESSAGE") if v["source"] != "MODEL" => {
                push("output", EventKind::ToolOutput, short(field(&v, "content"), limit))
            }
            _ => {}
        }
    }
    Ok(out)
}

pub fn opencode(db: &Path, machine: &str, limit: usize) -> Result<Vec<TranscriptEvent>> {
    opencode_query(db, machine, limit, None, false, None)
}
pub fn opencode_since(db: &Path, machine: &str, limit: usize, since: Option<i64>) -> Result<Vec<TranscriptEvent>> {
    opencode_query(db, machine, limit, since, false, None)
}
fn opencode_table_exists(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn
        .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)", [name], |r| r.get(0))?)
}
fn opencode_max_time(conn: &Connection) -> Result<Option<i64>> {
    let mut max_time: Option<i64> = None;
    for table in ["session", "part", "session_v2", "session_message"] {
        if opencode_table_exists(conn, table)? {
            let column =
                if table.ends_with("_v2") || table == "session_message" { "time_updated" } else { "time_created" };
            let value: Option<i64> = conn.query_row(&format!("SELECT MAX({column}) FROM {table}"), [], |r| r.get(0))?;
            max_time = max_time.max(value);
        }
    }
    Ok(max_time)
}
fn opencode_query(
    db: &Path,
    machine: &str,
    limit: usize,
    since: Option<i64>,
    strict: bool,
    target_session: Option<&str>,
) -> Result<Vec<TranscriptEvent>> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let v1 = opencode_table_exists(&conn, "session")? && opencode_table_exists(&conn, "part")?;
    let v2 = opencode_table_exists(&conn, "session_v2")? && opencode_table_exists(&conn, "session_message")?;
    let sql = match (v1, v2, target_session.is_some()) {
        (true, true, true) => {
            "SELECT id,parent_id,directory,time_compacting,time_created,2 FROM session_v2 WHERE id=?1 OR parent_id=?1 UNION ALL SELECT id,parent_id,directory,time_compacting,time_created,1 FROM session WHERE (id=?1 OR parent_id=?1) AND id NOT IN (SELECT id FROM session_v2)"
        }
        (true, true, false) => {
            "SELECT id,parent_id,directory,time_compacting,time_created,2 FROM session_v2 UNION ALL SELECT id,parent_id,directory,time_compacting,time_created,1 FROM session WHERE id NOT IN (SELECT id FROM session_v2)"
        }
        (false, true, true) => {
            "SELECT id,parent_id,directory,time_compacting,time_created,2 FROM session_v2 WHERE id=?1 OR parent_id=?1"
        }
        (false, true, false) => "SELECT id,parent_id,directory,time_compacting,time_created,2 FROM session_v2",
        (true, false, true) => {
            "SELECT id,parent_id,directory,time_compacting,time_created,1 FROM session WHERE id=?1 OR parent_id=?1"
        }
        (true, false, false) => "SELECT id,parent_id,directory,time_compacting,time_created,1 FROM session",
        _ => return Ok(Vec::new()),
    };
    let mut sessions = conn.prepare(sql)?;
    let mut out = Vec::new();
    let rows: Vec<_> = if let Some(target) = target_session {
        sessions
            .query_map([target], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?
    } else {
        sessions
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut v2_parts =
        if v2 && opencode_table_exists(&conn, "session_part")? {
            Some(conn.prepare(
                "SELECT ordinal,data FROM session_part WHERE session_id=?1 AND message_id=?2 ORDER BY ordinal",
            )?)
        } else {
            None
        };
    for (session, parent, cwd, compact, created, version) in rows {
        let subagent_in_range = match since {
            Some(s) => {
                if strict {
                    created > s
                } else {
                    created >= s
                }
            }
            None => true,
        };
        if subagent_in_range && let Some(p) = &parent {
            out.push(event(
                "opencode",
                &session,
                Some(p),
                Some(&cwd),
                machine,
                "subagent".into(),
                created,
                EventKind::SubagentStart,
                "subagent".into(),
                None,
            ));
        }
        if let Some(ts) = compact {
            let compact_in_range = match since {
                Some(s) => {
                    if strict {
                        ts > s
                    } else {
                        ts >= s
                    }
                }
                None => true,
            };
            if compact_in_range {
                out.push(event(
                    "opencode",
                    &session,
                    parent.as_deref(),
                    Some(&cwd),
                    machine,
                    "compact".into(),
                    ts,
                    EventKind::Compaction,
                    "compaction".into(),
                    None,
                ));
            }
        }
        if version == 2 {
            let mut stmt = conn.prepare(if strict {
                "SELECT id,type,time_created,data FROM session_message WHERE session_id=?1 AND time_updated>?2 ORDER BY seq,id"
            } else {
                "SELECT id,type,time_created,data FROM session_message WHERE session_id=?1 AND time_created>=?2 ORDER BY seq,id"
            })?;
            let messages = stmt.query_map(rusqlite::params![session, since.unwrap_or(i64::MIN)], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?))
            })?;
            for message in messages {
                let (id, kind, ts, data) = message?;
                let mut data: Value = serde_json::from_str(&data)?;
                if kind == "user" {
                    if parent.is_none() {
                        let content = field(&data, "text");
                        if !content.trim().is_empty() {
                            out.push(event(
                                "opencode",
                                &session,
                                None,
                                Some(&cwd),
                                machine,
                                format!("{id}:user"),
                                ts,
                                EventKind::UserInput,
                                content,
                                None,
                            ));
                        }
                    }
                } else if kind == "assistant" {
                    let mut message_parts = Vec::new();
                    if let Some(stmt) = &mut v2_parts {
                        let parts = stmt.query_map(rusqlite::params![session, id], |row| {
                            Ok((row.get::<_, usize>(0)?, row.get::<_, String>(1)?))
                        })?;
                        for part in parts {
                            let (ordinal, data) = part?;
                            message_parts.push((ordinal, serde_json::from_str(&data)?));
                        }
                    }
                    // Older V2 messages can still carry inline parts in the same database.
                    if message_parts.is_empty()
                        && let Value::Array(parts) = data["content"].take()
                    {
                        message_parts.extend(parts.into_iter().enumerate());
                    }
                    for (index, part) in message_parts {
                        let key = format!("{id}:{index}");
                        let (event_kind, content, call) = match part["type"].as_str() {
                            Some("text") if part["synthetic"] != true => {
                                (EventKind::Response, field(&part, "text"), None)
                            }
                            Some("reasoning") => (EventKind::Reasoning, field(&part, "text"), None),
                            Some("tool") => {
                                let call = part["id"].as_str().map(str::to_string);
                                let call_ts = part["time"]["created"].as_i64().unwrap_or(ts);
                                out.push(event(
                                    "opencode",
                                    &session,
                                    parent.as_deref(),
                                    Some(&cwd),
                                    machine,
                                    format!("{key}:call"),
                                    call_ts,
                                    EventKind::ToolCall,
                                    format!("{} {}", field(&part, "name"), field(&part["state"], "input")),
                                    call.clone(),
                                ));
                                (
                                    EventKind::ToolOutput,
                                    short(
                                        if part["state"]["content"].is_array() {
                                            parts(&part["state"]["content"], "text")
                                        } else {
                                            part["state"]
                                                .get("output")
                                                .or_else(|| part["state"].get("error"))
                                                .map(value_text)
                                                .unwrap_or_default()
                                        },
                                        limit,
                                    ),
                                    call,
                                )
                            }
                            _ => continue,
                        };
                        if !content.trim().is_empty() {
                            out.push(event(
                                "opencode",
                                &session,
                                parent.as_deref(),
                                Some(&cwd),
                                machine,
                                key,
                                if event_kind == EventKind::ToolOutput {
                                    part["time"]["completed"].as_i64().unwrap_or(ts)
                                } else {
                                    ts
                                },
                                event_kind,
                                content,
                                call,
                            ));
                        }
                    }
                } else if kind == "compaction" {
                    out.push(event(
                        "opencode",
                        &session,
                        parent.as_deref(),
                        Some(&cwd),
                        machine,
                        id,
                        ts,
                        EventKind::Compaction,
                        "compaction".into(),
                        None,
                    ));
                }
            }
            continue;
        }
        let sql = if strict {
            "SELECT p.id,p.message_id,p.time_created,p.data,m.data FROM part p JOIN message m ON m.id=p.message_id WHERE p.session_id=?1 AND (p.time_created>?2 OR p.message_id IN (SELECT message_id FROM part WHERE session_id=?1 AND time_created>?2)) ORDER BY p.time_created,p.id"
        } else {
            "SELECT p.id,p.message_id,p.time_created,p.data,m.data FROM part p JOIN message m ON m.id=p.message_id WHERE p.session_id=?1 AND (p.time_created>=?2 OR p.message_id IN (SELECT message_id FROM part WHERE session_id=?1 AND time_created>=?2)) ORDER BY p.time_created,p.id"
        };
        let mut stmt = conn.prepare(sql)?;
        let parts = stmt.query_map(rusqlite::params![session, since.unwrap_or(i64::MIN)], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut user_messages: HashMap<String, usize> = HashMap::new();
        for part in parts {
            let (id, message_id, ts, data, info) = part?;
            let p: Value = serde_json::from_str(&data)?;
            let m: Value = serde_json::from_str(&info)?;
            if p["type"] == "text" && p["synthetic"] != true && m["role"] == "user" {
                let content = field(&p, "text");
                // Child sessions start with the prompt the parent agent wrote; it is not user input.
                if content.trim().is_empty() || parent.is_some() {
                    continue;
                }
                if let Some(&index) = user_messages.get(&message_id) {
                    out[index].content.push_str("\n\n");
                    out[index].content.push_str(&content);
                } else {
                    user_messages.insert(message_id.clone(), out.len());
                    out.push(event(
                        "opencode",
                        &session,
                        parent.as_deref(),
                        Some(&cwd),
                        machine,
                        format!("{message_id}:user"),
                        ts,
                        EventKind::UserInput,
                        content,
                        None,
                    ));
                }
                continue;
            }
            let (kind, content, call) = match p["type"].as_str() {
                Some("text") if p["synthetic"] != true => (EventKind::Response, field(&p, "text"), None),
                Some("reasoning") => (EventKind::Reasoning, field(&p, "text"), None),
                Some("tool") => {
                    let state = &p["state"];
                    let call = p["callID"].as_str().map(str::to_string);
                    out.push(event(
                        "opencode",
                        &session,
                        parent.as_deref(),
                        Some(&cwd),
                        machine,
                        format!("{id}:call"),
                        ts,
                        EventKind::ToolCall,
                        format!("{} {}", field(&p, "tool"), field(state, "input")),
                        call.clone(),
                    ));
                    (
                        EventKind::ToolOutput,
                        short(
                            state.get("output").or_else(|| state.get("error")).map(value_text).unwrap_or_default(),
                            limit,
                        ),
                        call,
                    )
                }
                Some("compaction") => (EventKind::Compaction, "compaction".into(), None),
                _ => continue,
            };
            if !content.trim().is_empty() {
                out.push(event(
                    "opencode",
                    &session,
                    parent.as_deref(),
                    Some(&cwd),
                    machine,
                    id,
                    ts,
                    kind,
                    content,
                    call,
                ));
            }
        }
    }
    Ok(out)
}

pub fn scan(agent: &str, config: &ReadConfig, machine: &str) -> Result<Vec<TranscriptEvent>> {
    scan_since(agent, config, machine, None)
}

pub fn scan_since(
    agent: &str,
    config: &ReadConfig,
    machine: &str,
    since_ms: Option<i64>,
) -> Result<Vec<TranscriptEvent>> {
    let mut paths = Vec::new();
    let limit = config.max_tool_output_chars;
    let mut events = Vec::new();
    match agent {
        "claude-code" => {
            walk(&config.claude_code_path.join("projects"), &mut paths, &|p| {
                p.extension().is_some_and(|e| e == "jsonl")
            });
            for p in paths {
                events.extend(claude(&p, machine, limit)?);
            }
        }
        "codex" => {
            walk(&config.codex_path.join("sessions"), &mut paths, &|p| {
                p.extension().is_some_and(|e| e == "jsonl")
                    && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("rollout-"))
            });
            for p in paths {
                events.extend(codex(&p, machine, limit, &config.ignored_codex_subagent_kinds)?);
            }
        }
        "opencode" => {
            let p = config.opencode_path.join("opencode.db");
            if p.exists() {
                events.extend(opencode_query(&p, machine, limit, since_ms, false, None)?);
            }
        }
        "antigravity" => {
            walk(&config.antigravity_path, &mut paths, &|p| {
                p.file_name().is_some_and(|n| n == "transcript_full.jsonl")
            });
            for p in paths {
                events.extend(antigravity(&p, machine, limit)?);
            }
        }
        _ => anyhow::bail!("agente desconhecido: {agent}"),
    }
    if let Some(cutoff) = since_ms {
        events.retain(|e| e.occurred_at_ms >= cutoff);
    }
    Ok(events)
}

pub fn file_matches_session(agent: &str, path: &Path, session_id: &str) -> bool {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return false;
    }
    match agent {
        "claude-code" => {
            path.file_stem().is_some_and(|s| s == session_id) || path.components().any(|c| c.as_os_str() == session_id)
        }
        "codex" => path.file_name().and_then(|s| s.to_str()).is_some_and(|name| name.contains(session_id)),
        "antigravity" => {
            path.components().any(|c| c.as_os_str() == session_id) || path.to_string_lossy().contains(session_id)
        }
        _ => false,
    }
}

fn eof_cursor(path: &Path) -> Result<(u64, usize)> {
    let file = std::fs::File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut count = 0;
    let mut offset = 0u64;
    let mut buf = Vec::new();
    while let Ok(n) = reader.read_until(b'\n', &mut buf) {
        if n == 0 {
            break;
        }
        if buf.ends_with(b"\n") {
            count += 1;
            offset += n as u64;
        } else {
            break;
        }
        buf.clear();
    }
    Ok((offset, count))
}

#[derive(Clone, Default)]
pub struct LiveReader {
    files: HashMap<PathBuf, (u64, usize)>,
    opencode_time: Option<i64>,
}
impl LiveReader {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.opencode_time.is_none()
    }

    pub fn load_cursors(&mut self, files: HashMap<PathBuf, (u64, usize)>, opencode_time: Option<i64>) {
        self.files.extend(files);
        if self.opencode_time.is_none() {
            self.opencode_time = opencode_time;
        } else if let Some(t) = opencode_time {
            self.opencode_time = Some(self.opencode_time.unwrap().max(t));
        }
    }

    pub fn export_cursors(&self) -> (HashMap<PathBuf, (u64, usize)>, Option<i64>) {
        (self.files.clone(), self.opencode_time)
    }

    pub fn cursor_for_file(&self, path: &Path) -> Option<(u64, usize)> {
        self.files.get(path).copied()
    }

    pub fn opencode_time(&self) -> Option<i64> {
        self.opencode_time
    }

    pub fn rows(&mut self, path: &Path) -> Result<Vec<(usize, Value)>> {
        self.rows_live(path, true)
    }

    fn rows_live(&mut self, path: &Path, is_target_session: bool) -> Result<Vec<(usize, Value)>> {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        let (start, base) = if let Some(&(start, base)) = self.files.get(path) {
            if start <= len {
                (start, base)
            } else if is_target_session {
                (0, 0)
            } else {
                let (eof_off, eof_lines) = eof_cursor(path)?;
                self.files.insert(path.to_path_buf(), (eof_off, eof_lines));
                return Ok(Vec::new());
            }
        } else if is_target_session {
            (0, 0)
        } else {
            let (eof_off, eof_lines) = eof_cursor(path)?;
            self.files.insert(path.to_path_buf(), (eof_off, eof_lines));
            return Ok(Vec::new());
        };

        if start >= len {
            return Ok(Vec::new());
        }

        file.seek(SeekFrom::Start(start))?;
        let mut buf = String::new();
        file.read_to_string(&mut buf)?;
        let complete = buf.rfind('\n').map_or(0, |p| p + 1);
        if complete == 0 {
            return Ok(Vec::new());
        }
        let parsed = buf[..complete]
            .lines()
            .enumerate()
            .filter_map(|(i, l)| serde_json::from_str(l).ok().map(|v| (base + i, v)))
            .collect();
        let new_lines = buf[..complete].lines().count();
        self.files.insert(path.to_path_buf(), (start + complete as u64, base + new_lines));
        Ok(parsed)
    }

    pub fn scan(&mut self, agent: &str, config: &ReadConfig, machine: &str) -> Result<Vec<TranscriptEvent>> {
        self.scan_session(agent, config, machine, None)
    }

    #[allow(clippy::map_entry)]
    pub fn scan_session(
        &mut self,
        agent: &str,
        config: &ReadConfig,
        machine: &str,
        target_session: Option<&str>,
    ) -> Result<Vec<TranscriptEvent>> {
        let mut paths = Vec::new();
        let limit = config.max_tool_output_chars;
        let mut events = Vec::new();
        match agent {
            "claude-code" => {
                walk(&config.claude_code_path.join("projects"), &mut paths, &|p| {
                    p.extension().is_some_and(|e| e == "jsonl")
                });
                for p in paths {
                    let is_target = target_session.is_some_and(|t| file_matches_session("claude-code", &p, t));
                    if is_target {
                        let rows = self.rows_live(&p, true)?;
                        if !rows.is_empty() {
                            events.extend(claude_rows(&p, rows, machine, limit)?);
                        }
                    } else if target_session.is_none() {
                        let rows = self.rows_live(&p, false)?;
                        if !rows.is_empty() {
                            events.extend(claude_rows(&p, rows, machine, limit)?);
                        }
                    } else if !self.files.contains_key(&p) {
                        let (eof_off, eof_lines) = eof_cursor(&p)?;
                        self.files.insert(p, (eof_off, eof_lines));
                    }
                }
            }
            "codex" => {
                walk(&config.codex_path.join("sessions"), &mut paths, &|p| {
                    p.extension().is_some_and(|e| e == "jsonl")
                        && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("rollout-"))
                });
                for p in paths {
                    let is_target = target_session.is_some_and(|t| file_matches_session("codex", &p, t));
                    if is_target {
                        let mut rows = self.rows_live(&p, true)?;
                        if rows.is_empty() {
                            continue;
                        }
                        if rows[0].0 != 0 {
                            let mut first = String::new();
                            BufReader::new(std::fs::File::open(&p)?).read_line(&mut first)?;
                            if let Ok(meta) = serde_json::from_str(&first) {
                                rows.insert(0, (0, meta));
                            }
                        }
                        events.extend(codex_rows(&p, rows, machine, limit, &config.ignored_codex_subagent_kinds)?);
                    } else if target_session.is_none() {
                        let mut rows = self.rows_live(&p, false)?;
                        if rows.is_empty() {
                            continue;
                        }
                        if rows[0].0 != 0 {
                            let mut first = String::new();
                            BufReader::new(std::fs::File::open(&p)?).read_line(&mut first)?;
                            if let Ok(meta) = serde_json::from_str(&first) {
                                rows.insert(0, (0, meta));
                            }
                        }
                        events.extend(codex_rows(&p, rows, machine, limit, &config.ignored_codex_subagent_kinds)?);
                    } else if !self.files.contains_key(&p) {
                        let (eof_off, eof_lines) = eof_cursor(&p)?;
                        self.files.insert(p, (eof_off, eof_lines));
                    }
                }
            }
            "opencode" => {
                let p = config.opencode_path.join("opencode.db");
                if p.exists() {
                    let conn = Connection::open_with_flags(&p, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                    let db_max = opencode_max_time(&conn)?;
                    if let Some(ts) = self.opencode_time {
                        let found = opencode_query(&p, machine, limit, Some(ts), true, target_session)?;
                        events.extend(found);
                        self.opencode_time = db_max.map(|m| m.max(ts)).or(Some(ts));
                    } else if let Some(target) = target_session {
                        let found = opencode_query(&p, machine, limit, None, false, Some(target))?;
                        events.extend(found);
                        self.opencode_time = db_max.or(Some(0));
                    } else {
                        self.opencode_time = db_max.or(Some(0));
                    }
                }
            }
            "antigravity" => {
                walk(&config.antigravity_path, &mut paths, &|p| {
                    p.file_name().is_some_and(|n| n == "transcript_full.jsonl")
                });
                for p in paths {
                    let is_target = target_session.is_some_and(|t| file_matches_session("antigravity", &p, t));
                    if is_target {
                        let rows = self.rows_live(&p, true)?;
                        if !rows.is_empty() {
                            events.extend(antigravity_rows(&p, rows, machine, limit)?);
                        }
                    } else if target_session.is_none() {
                        let rows = self.rows_live(&p, false)?;
                        if !rows.is_empty() {
                            events.extend(antigravity_rows(&p, rows, machine, limit)?);
                        }
                    } else if !self.files.contains_key(&p) {
                        let (eof_off, eof_lines) = eof_cursor(&p)?;
                        self.files.insert(p, (eof_off, eof_lines));
                    }
                }
            }
            _ => anyhow::bail!("agente desconhecido: {agent}"),
        }
        Ok(events)
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    #[test]
    fn reads_only_appended_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        std::fs::write(&file,"{\"type\":\"user\",\"sessionId\":\"s\",\"uuid\":\"a\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"message\":{\"content\":\"first\"}}\n").unwrap();
        let mut reader = LiveReader::default();
        assert_eq!(reader.rows(&file).unwrap().len(), 1);
        assert!(reader.rows(&file).unwrap().is_empty());
        writeln!(std::fs::OpenOptions::new().append(true).open(&file).unwrap(),"{{\"type\":\"user\",\"sessionId\":\"s\",\"uuid\":\"b\",\"timestamp\":\"2026-01-01T00:00:01Z\",\"message\":{{\"content\":\"second\"}}}}").unwrap();
        let rows = reader.rows(&file).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 1);
    }

    #[test]
    fn codex_user_content_parts_form_one_event_and_guardian_is_configurable() {
        let meta = json!({"type":"session_meta","payload":{"id":"s","source":{"subagent":{"other":"guardian"}}}});
        let user = json!({"type":"response_item","payload":{"type":"message","role":"user","content":[
            {"type":"input_text","text":"Planned action JSON:\n"},
            {"type":"input_text","text":"{\"action\":\"read\"}"},
            {"type":"input_text","text":"\nProceed"}
        ]}});
        let rows = vec![(0, meta), (6, user)];
        let included = codex_rows(Path::new("s.jsonl"), rows.clone(), "m", 100, &[]).unwrap();
        assert_eq!(included.len(), 1);
        assert_eq!(included[0].source_key, "codex:s:6:user");
        assert_eq!(included[0].content, "Planned action JSON:\n{\"action\":\"read\"}\nProceed");
        assert!(codex_rows(Path::new("s.jsonl"), rows, "m", 100, &["guardian".into()]).unwrap().is_empty());
    }

    #[test]
    fn claude_text_parts_form_one_input_while_tool_results_stay_separate() {
        let rows = vec![(
            0,
            json!({"type":"user","sessionId":"s","uuid":"u","message":{"content":[
                {"type":"text","text":"first"},{"type":"text","text":"second"},
                {"type":"tool_result","content":"done","tool_use_id":"t"}
            ]}}),
        )];
        let events = claude_rows(Path::new("s.jsonl"), rows, "m", 100).unwrap();
        assert_eq!(events.iter().filter(|e| e.kind == EventKind::UserInput).count(), 1);
        assert_eq!(events[0].content, "first\n\nsecond");
        assert_eq!(events[1].kind, EventKind::ToolOutput);
    }

    #[test]
    fn antigravity_multiline_prompt_stays_one_input() {
        let rows = vec![(0, json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":"first\nsecond"}))];
        let events = antigravity_rows(Path::new("root/a/b/transcript_full.jsonl"), rows, "m", 100).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].content, "first\nsecond");
    }

    #[test]
    fn opencode_text_parts_in_one_message_form_one_input() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session(id TEXT,parent_id TEXT,directory TEXT,time_compacting INTEGER,time_created INTEGER);
            CREATE TABLE message(id TEXT,data TEXT);
            CREATE TABLE part(id TEXT,message_id TEXT,session_id TEXT,time_created INTEGER,data TEXT);
            INSERT INTO session VALUES('s',NULL,'/tmp',NULL,1);
            INSERT INTO message VALUES('m','{\"role\":\"user\"}');
            INSERT INTO part VALUES('p1','m','s',2,'{\"type\":\"text\",\"text\":\"first\"}');
            INSERT INTO part VALUES('p2','m','s',3,'{\"type\":\"text\",\"text\":\"second\"}');",
        )
        .unwrap();
        drop(conn);
        let events = opencode(&db, "machine", 100).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source_key, "opencode:s:m:user");
        assert_eq!(events[0].content, "first\n\nsecond");
        let live = opencode_since(&db, "machine", 100, Some(2)).unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].content, events[0].content);
    }

    fn v2_fixture(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE session_v2(id TEXT PRIMARY KEY,project_id TEXT,workspace_id TEXT,parent_id TEXT,fork_session_id TEXT,slug TEXT,directory TEXT,path TEXT,title TEXT,version TEXT,time_created INTEGER,time_updated INTEGER,time_compacting INTEGER);
             CREATE TABLE session_message(id TEXT PRIMARY KEY,session_id TEXT,type TEXT,seq INTEGER,time_created INTEGER,time_updated INTEGER,data TEXT);
             INSERT INTO session_v2 VALUES('new','project',NULL,NULL,NULL,'slug','/tmp',NULL,'title','2.0.17',10,30,NULL);
             INSERT INTO session_v2 VALUES('child','project',NULL,'new',NULL,'child','/tmp',NULL,'child','2.0.17',11,31,NULL);
             INSERT INTO session_message VALUES('u','new','user',1,12,12,'{\"time\":{\"created\":12},\"text\":\"hello\"}');
             INSERT INTO session_message VALUES('a','new','assistant',2,13,30,'{\"time\":{\"created\":13},\"content\":[{\"type\":\"reasoning\",\"text\":\"think\"},{\"type\":\"tool\",\"id\":\"call-1\",\"name\":\"read\",\"state\":{\"input\":{\"path\":\"x\"},\"content\":[{\"type\":\"text\",\"text\":\"file\"}]},\"time\":{\"created\":14,\"completed\":15}},{\"type\":\"text\",\"text\":\"done\"}]}');
             INSERT INTO session_message VALUES('cu','child','user',1,14,14,'{\"text\":\"delegated prompt\"}');
             INSERT INTO session_message VALUES('ca','child','assistant',2,15,15,'{\"content\":[{\"type\":\"text\",\"text\":\"child done\"}]}');",
        ).unwrap();
    }

    #[test]
    fn opencode_v2_maps_messages_and_skips_child_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let conn = Connection::open(&db).unwrap();
        v2_fixture(&conn);
        drop(conn);
        let events = opencode(&db, "machine", 100).unwrap();
        assert_eq!(events.iter().filter(|e| e.kind == EventKind::UserInput).count(), 1);
        assert!(events.iter().any(|e| e.kind == EventKind::ToolCall && e.tool_call_id.as_deref() == Some("call-1")));
        assert!(events.iter().any(|e| e.kind == EventKind::ToolOutput && e.content == "file"));
        assert!(events.iter().any(|e| e.kind == EventKind::Response && e.content == "done"));
        assert!(events.iter().any(|e| e.kind == EventKind::Response && e.content == "child done"));
        assert!(!events.iter().any(|e| e.content == "delegated prompt"));
    }

    #[test]
    fn opencode_v2_reads_split_and_inline_parts_with_stable_keys() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let conn = Connection::open(&db).unwrap();
        v2_fixture(&conn);
        let inline = opencode(&db, "machine", 100).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_part(message_id TEXT,session_id TEXT,ordinal INTEGER,type TEXT,call_id TEXT,time_created INTEGER,time_updated INTEGER,data TEXT,PRIMARY KEY(message_id,ordinal));
             INSERT INTO session_part
                 SELECT m.id,m.session_id,p.key,json_extract(p.value,'$.type'),json_extract(p.value,'$.id'),
                        m.time_created,m.time_updated,p.value
                 FROM session_message m, json_each(m.data,'$.content') p WHERE m.id='a' ORDER BY p.key DESC;
             UPDATE session_message SET data=json_set(data,'$.content',json('[]')) WHERE id='a';",
        ).unwrap();

        let split = opencode(&db, "machine", 100).unwrap();
        assert_eq!(split, inline);

        let updated = opencode_query(&db, "machine", 100, Some(20), true, Some("new")).unwrap();
        assert_eq!(
            updated,
            split.into_iter().filter(|event| event.source_key.starts_with("opencode:new:a:")).collect::<Vec<_>>()
        );
    }

    #[test]
    fn opencode_both_schemas_deduplicate_by_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let conn = Connection::open(&db).unwrap();
        v2_fixture(&conn);
        conn.execute_batch(
            "CREATE TABLE session(id TEXT PRIMARY KEY,parent_id TEXT,directory TEXT,time_compacting INTEGER,time_created INTEGER);
             CREATE TABLE message(id TEXT PRIMARY KEY,data TEXT);
             CREATE TABLE part(id TEXT PRIMARY KEY,message_id TEXT,session_id TEXT,time_created INTEGER,data TEXT);
             INSERT INTO session VALUES('new',NULL,'/tmp',NULL,1);
             INSERT INTO session VALUES('old',NULL,'/tmp',NULL,1);
             INSERT INTO message VALUES('old-message','{\"role\":\"user\"}');
             INSERT INTO part VALUES('old-part','old-message','old',2,'{\"type\":\"text\",\"text\":\"old prompt\"}');",
        ).unwrap();
        drop(conn);
        let events = opencode(&db, "machine", 100).unwrap();
        assert_eq!(events.iter().filter(|e| e.session_id == "new" && e.kind == EventKind::UserInput).count(), 1);
        assert!(events.iter().any(|e| e.content == "old prompt"));
    }

    #[test]
    fn opencode_v2_incremental_uses_update_time() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let conn = Connection::open(&db).unwrap();
        v2_fixture(&conn);
        assert_eq!(opencode_max_time(&conn).unwrap(), Some(31));
        drop(conn);
        let events = opencode_query(&db, "machine", 100, Some(20), true, None).unwrap();
        assert!(events.iter().any(|e| e.content == "done"));
        assert!(!events.iter().any(|e| e.content == "hello"));

        let config = ReadConfig {
            claude_code_path: dir.path().into(),
            codex_path: dir.path().into(),
            opencode_path: dir.path().into(),
            antigravity_path: dir.path().into(),
            max_tool_output_chars: 100,
            ignored_codex_subagent_kinds: Vec::new(),
        };
        let mut live = LiveReader::default();
        assert!(live.scan("opencode", &config, "machine").unwrap().is_empty());
        assert_eq!(live.opencode_time(), Some(31));
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE session_message SET time_updated=40, data=?1 WHERE id='a'",
            [r#"{"content":[{"type":"text","text":"done"},{"type":"text","text":"later"}]}"#],
        )
        .unwrap();
        drop(conn);
        let appended = live.scan("opencode", &config, "machine").unwrap();
        assert!(appended.iter().any(|e| e.content == "later"));
        assert_eq!(live.opencode_time(), Some(40));
        assert!(live.scan("opencode", &config, "machine").unwrap().is_empty());
    }

    #[test]
    fn subagent_prompts_are_not_user_input_in_any_reader() {
        // Claude Code: <session>/subagents/agent-x.jsonl carries agentId.
        let path = Path::new("proj/sess-1/subagents/agent-a.jsonl");
        let rows = vec![
            (
                0,
                json!({"type":"user","sessionId":"sess-1","agentId":"a","uuid":"u0","message":{"content":"prompt written by the parent"}}),
            ),
            (
                1,
                json!({"type":"assistant","sessionId":"sess-1","agentId":"a","uuid":"u1","message":{"id":"m","content":[{"type":"text","text":"working"}]}}),
            ),
        ];
        let events = claude_rows(path, rows, "m", 100).unwrap();
        assert!(events.iter().all(|e| e.kind != EventKind::UserInput), "{events:?}");
        assert!(
            events.iter().any(|e| e.kind == EventKind::Response && e.parent_session_id.as_deref() == Some("sess-1"))
        );

        // Codex: child thread with a parent.
        let meta = json!({"type":"session_meta","payload":{"id":"child","parent_thread_id":"root"}});
        let user =
            json!({"type":"event_msg","payload":{"type":"user_message","message":"prompt written by the parent"}});
        let answer = json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}});
        let events = codex_rows(Path::new("c.jsonl"), vec![(0, meta), (1, user), (2, answer)], "m", 100, &[]).unwrap();
        assert!(events.iter().all(|e| e.kind != EventKind::UserInput), "{events:?}");
        assert!(events.iter().any(|e| e.kind == EventKind::Response));

        // opencode: child session (parent_id set) keeps tool/response events but not the parent's prompt.
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opencode.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session(id TEXT,parent_id TEXT,directory TEXT,time_compacting INTEGER,time_created INTEGER);
            CREATE TABLE message(id TEXT,data TEXT);
            CREATE TABLE part(id TEXT,message_id TEXT,session_id TEXT,time_created INTEGER,data TEXT);
            INSERT INTO session VALUES('root',NULL,'/tmp',NULL,1);
            INSERT INTO session VALUES('child','root','/tmp',NULL,2);
            INSERT INTO message VALUES('mu','{\"role\":\"user\"}');
            INSERT INTO message VALUES('ma','{\"role\":\"assistant\"}');
            INSERT INTO part VALUES('p1','mu','child',3,'{\"type\":\"text\",\"text\":\"prompt written by the parent\"}');
            INSERT INTO part VALUES('p2','ma','child',4,'{\"type\":\"text\",\"text\":\"child answer\"}');",
        )
        .unwrap();
        drop(conn);
        let events = opencode(&db, "machine", 100).unwrap();
        assert!(events.iter().all(|e| e.kind != EventKind::UserInput), "{events:?}");
        assert!(events.iter().any(|e| e.kind == EventKind::Response && e.content == "child answer"));

        // Antigravity has no subagent sessions; only explicit user input is a prompt.
        let rows = vec![
            (0, json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":"typed by the user"})),
            (1, json!({"type":"USER_INPUT","source":"SYSTEM","content":"[SYSTEM NOTIFICATION] something"})),
        ];
        let events = antigravity_rows(Path::new("root/a/b/transcript_full.jsonl"), rows, "m", 100).unwrap();
        assert_eq!(events.iter().filter(|e| e.kind == EventKind::UserInput).count(), 1);
    }

    #[test]
    fn antigravity_workspace_beats_command_cwd() {
        let temp = tempfile::tempdir().unwrap();
        let logs = temp.path().join("brain/s1/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript_full.jsonl");
        let call = json!({"step_index":0,"source":"MODEL","type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"Cwd":"/from-command"}}]});
        std::fs::write(&transcript, call.to_string()).unwrap();
        assert_eq!(antigravity(&transcript, "m", 100).unwrap()[0].cwd.as_deref(), Some("/from-command"));

        let conn = Connection::open(temp.path().join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries(conversation_id TEXT, workspace_uris TEXT);
             INSERT INTO conversation_summaries VALUES('s1','[\"file:///work/my%20app\"]');",
        )
        .unwrap();
        assert_eq!(antigravity(&transcript, "m", 100).unwrap()[0].cwd.as_deref(), Some("/work/my app"));
    }
}
