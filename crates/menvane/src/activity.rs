//! Episodes in action: the deliveries of each prompt and session start, with every candidate of the recall, and
//! whether the agent opened the episode afterwards. "Opened" is derived here at read time from the session's
//! `get_episode` calls, so it is never stored. The calls agents make to the MCP tools are listed alongside.

use anyhow::Result;
use menvane_adapters::identity;
use menvane_core::{EventKind, TranscriptEvent};
use menvane_store::{DeliveryChannel, DeliveryRow, SessionStartRow, Store};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Deliveries of the newest `limit` prompts and session starts, newest first. With `only_injected`, prompts
/// that injected nothing are left out in the query, so the limit counts only what is shown.
pub fn activity(store: &Store, limit: usize, only_injected: bool) -> Result<Value> {
    let mut fetches = Fetches::default();
    let mut groups: Vec<Group> = Vec::new();
    let mut starts: HashMap<(String, String, i64), usize> = HashMap::new();
    for row in store.delivery_rows(limit, only_injected)? {
        let same = groups
            .last()
            .is_some_and(|group| group.key(&row.agent, &row.session_id, row.channel, row.delivered_at_ms, &row.prompt));
        if !same {
            groups.push(Group::new(&row));
        }
        groups.last_mut().expect("a group was just pushed").rows.push(row);
    }
    for (index, group) in groups.iter().enumerate() {
        if group.channel == DeliveryChannel::Start {
            starts.insert((group.agent.clone(), group.session_id.clone(), group.delivered_at_ms), index);
        }
    }
    for start in store.list_session_starts(limit)? {
        let key = (start.agent.clone(), start.session_id.clone(), start.delivered_at_ms);
        match starts.get(&key) {
            Some(&index) => groups[index].start = Some(start),
            None => groups.push(Group::start_without_rows(start)),
        }
    }
    groups.sort_by_key(|group| std::cmp::Reverse(group.delivered_at_ms));
    groups.truncate(limit);

    let mut out = Vec::with_capacity(groups.len());
    for group in &groups {
        let mut candidates = Vec::with_capacity(group.rows.len());
        for row in &group.rows {
            let opened = fetches.opened(store, &row.agent, &row.session_id, &row.episode_id, row.delivered_at_ms)?;
            candidates.push(candidate(row, opened));
        }
        out.push(group.json(candidates));
    }
    for call in store.list_mcp_calls(limit)? {
        out.push(json!({
            "kind": "mcp_call",
            "client": call.client,
            "mcp_session": call.mcp_session,
            "tool": call.tool,
            "arguments": serde_json::from_str::<Value>(&call.arguments).unwrap_or(Value::Null),
            "ok": call.ok,
            "result": call.result,
            "params": serde_json::from_str::<Value>(&call.params).unwrap_or(Value::Null),
            "response": serde_json::from_str::<Value>(&call.response).unwrap_or(Value::Null),
            "delivered_at_ms": call.at_ms,
        }));
    }
    out.sort_by_key(|entry| std::cmp::Reverse(entry["delivered_at_ms"].as_i64().unwrap_or(0)));
    out.truncate(limit);
    Ok(Value::Array(out))
}

/// Dashboard figures over every logged delivery: prompts with an injected episode out of all prompts, and the
/// injected episodes the agent opened out of all injected episodes.
pub fn summary(store: &Store) -> Result<Value> {
    let (prompts, prompts_with_injection) = store.prompt_delivery_totals()?;
    let injected = store.injected_deliveries()?;
    let mut fetches = Fetches::default();
    let mut opened = 0usize;
    for (agent, session, episode, delivered_at_ms) in &injected {
        if fetches.opened(store, agent, session, episode, *delivered_at_ms)? {
            opened += 1;
        }
    }
    let total = injected.len();
    Ok(json!({
        "prompts": prompts,
        "prompts_with_injection": prompts_with_injection,
        "injected": total,
        "opened": opened,
        "open_rate": (total > 0).then(|| opened as f64 / total as f64),
    }))
}

/// One prompt (`prompt` set) or one session start (`start` set), with its candidates.
struct Group {
    agent: String,
    session_id: String,
    channel: DeliveryChannel,
    delivered_at_ms: i64,
    prompt: String,
    rows: Vec<DeliveryRow>,
    start: Option<SessionStartRow>,
}

impl Group {
    fn new(row: &DeliveryRow) -> Self {
        Self {
            agent: row.agent.clone(),
            session_id: row.session_id.clone(),
            channel: row.channel,
            delivered_at_ms: row.delivered_at_ms,
            prompt: row.prompt.clone(),
            rows: Vec::new(),
            start: None,
        }
    }

    fn start_without_rows(start: SessionStartRow) -> Self {
        Self {
            agent: start.agent.clone(),
            session_id: start.session_id.clone(),
            channel: DeliveryChannel::Start,
            delivered_at_ms: start.delivered_at_ms,
            prompt: String::new(),
            rows: Vec::new(),
            start: Some(start),
        }
    }

    fn key(&self, agent: &str, session: &str, channel: DeliveryChannel, at: i64, prompt: &str) -> bool {
        self.agent == agent
            && self.session_id == session
            && self.channel == channel
            && self.delivered_at_ms == at
            && self.prompt == prompt
    }

    fn json(&self, candidates: Vec<Value>) -> Value {
        match (self.channel, &self.start) {
            (DeliveryChannel::Start, start) => json!({
                "kind": "session_start",
                "agent": self.agent,
                "session_id": self.session_id,
                "project_id": start.as_ref().and_then(|s| s.project_id.clone()),
                "project_name": start.as_ref().and_then(|s| s.project_id.as_deref().map(|key| identity::display_name(key, s.project_name.as_deref()))),
                "delivered_at_ms": self.delivered_at_ms,
                "text": start.as_ref().map(|s| s.text.clone()),
                "candidates": candidates,
            }),
            (DeliveryChannel::Prompt, _) => json!({
                "kind": "prompt",
                "agent": self.agent,
                "session_id": self.session_id,
                "delivered_at_ms": self.delivered_at_ms,
                "prompt": self.prompt,
                "candidates": candidates,
            }),
        }
    }
}

/// A candidate as the Activity page lists it. `gate` and `left_out` come from the logged components; session
/// starts have neither.
fn candidate(row: &DeliveryRow, opened: bool) -> Value {
    let components: Option<Value> = row.components.as_deref().and_then(|raw| serde_json::from_str(raw).ok());
    let logged = |key: &str| components.as_ref().map(|c| c[key].clone()).unwrap_or(Value::Null);
    json!({
        "episode_id": row.episode_id,
        "title": row.title,
        "started_at_ms": row.started_at_ms,
        "project_name": row.project_id.as_deref().map(|key| identity::display_name(key, row.project_name.as_deref())),
        "injected": row.injected,
        "gate": logged("gate"),
        "left_out": logged("left_out"),
        "opened": opened,
        "components": components,
    })
}

/// The episodes each session fetched with `get_episode`, loaded once per session.
#[derive(Default)]
struct Fetches(HashMap<(String, String), Vec<(i64, String)>>);

impl Fetches {
    /// Whether the session called `get_episode` for `episode` after `delivered_at_ms`.
    fn opened(
        &mut self,
        store: &Store,
        agent: &str,
        session: &str,
        episode: &str,
        delivered_at_ms: i64,
    ) -> Result<bool> {
        let key = (agent.to_string(), session.to_string());
        if !self.0.contains_key(&key) {
            let fetched = store.episode_fetch_calls(agent, session)?.iter().filter_map(fetched_episode).collect();
            self.0.insert(key.clone(), fetched);
        }
        Ok(self.0[&key].iter().any(|(at, id)| *at > delivered_at_ms && id == episode))
    }
}

/// The time and episode id of a `get_episode` call. The tool name may carry a prefix (`mcp__menvane__get_episode`).
fn fetched_episode(event: &TranscriptEvent) -> Option<(i64, String)> {
    if event.kind != EventKind::ToolCall {
        return None;
    }
    let (name, args) = event.content.split_once(' ')?;
    let separators = ["__", ".", "/", ":"];
    let is_fetch = name == "get_episode" || separators.iter().any(|sep| name.ends_with(&format!("{sep}get_episode")));
    if !is_fetch {
        return None;
    }
    let args: Value = serde_json::from_str(args).ok()?;
    Some((event.occurred_at_ms, args["id"].as_str()?.to_string()))
}
