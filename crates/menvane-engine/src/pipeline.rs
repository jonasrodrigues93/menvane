use crate::schemas;
use anyhow::{Context, Result, bail};
use menvane_core::{Episode, EventKind, TranscriptEvent, Turn};
use menvane_gateway::{Endpoint, Gateway, Priority};
use menvane_store::{Job, Store};
use std::path::Path;

#[derive(Clone)]
pub struct PipelineConfig {
    pub max_input_chars: usize,
    pub prompt: String,
    pub chain_prompt: String,
    pub retry_interval_ms: i64,
    /// Attempts per content failure before the job moves to human review.
    pub max_attempts: u32,
    /// Infrastructure failures specific to a turn (server healthy) before human review.
    pub max_infra_attempts: u32,
    /// Cap on characters per tool output in LLM input.
    pub tool_output_cap_chars: usize,
    /// Characters of a section (its heading and text) embedded for recall.
    pub section_max_chars: usize,
}

pub fn validate_episode(episode: &Episode) -> Result<()> {
    if episode.title.trim().is_empty()
        || episode.objective.trim().is_empty()
        || episode.summary.trim().is_empty()
        || episode.body.trim().is_empty()
    {
        bail!("episode needs non-empty title, objective, summary, and body");
    }
    Ok(())
}

const TRUNCATED_MARK: &str = " […truncado]";
const TOOL_OUTPUT_MAX_LINES: usize = 10;
const TOOL_OUTPUT_HEAD_LINES: usize = 4;
const TOOL_OUTPUT_TAIL_LINES: usize = TOOL_OUTPUT_MAX_LINES - TOOL_OUTPUT_HEAD_LINES - 1;
const MIDDLE_TRUNCATED_MARK: &str = "[…truncado no meio…]";

struct InputEntry {
    index: usize,
    label: String,
    text: String,
    user: bool,
    call: bool,
    tool_output: bool,
    response: bool,
    turn_number: usize,
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(max).collect();
    cut.push_str(TRUNCATED_MARK);
    cut
}

fn truncate_middle_chars(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let marker_len = MIDDLE_TRUNCATED_MARK.chars().count();
    if max <= marker_len {
        return MIDDLE_TRUNCATED_MARK.chars().take(max).collect();
    }
    let kept = max - marker_len;
    let head = kept.div_ceil(2);
    let tail = kept - head;
    let head: String = chars[..head].iter().collect();
    let tail: String = chars[chars.len() - tail..].iter().collect();
    format!("{head}{MIDDLE_TRUNCATED_MARK}{tail}")
}

fn truncate_tool_output(text: &str, max_chars: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let line_limited = if lines.len() > TOOL_OUTPUT_MAX_LINES {
        let omitted = lines.len() - TOOL_OUTPUT_MAX_LINES + 1;
        let mut kept = lines[..TOOL_OUTPUT_HEAD_LINES].join("\n");
        kept.push_str(&format!("\n[… {omitted} linhas omitidas …]\n"));
        kept.push_str(&lines[lines.len() - TOOL_OUTPUT_TAIL_LINES..].join("\n"));
        kept
    } else {
        text.to_string()
    };
    truncate_middle_chars(&line_limited, max_chars)
}

fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(max)).collect()
}

fn previous_reply_text(events: &[TranscriptEvent]) -> String {
    events
        .iter()
        .rev()
        .find(|event| event.kind == EventKind::Response && event.parent_session_id.is_none())
        .or_else(|| events.iter().find(|event| event.kind == EventKind::UserInput && event.parent_session_id.is_none()))
        .map(|event| tail_chars(&event.content, 1500))
        .unwrap_or_default()
}

fn entry_len(entry: &InputEntry) -> usize {
    format!("[e{}] ", entry.index).chars().count() + entry.label.chars().count() + entry.text.chars().count() + 4
}

fn render_entries(entries: &[InputEntry], kept: &[bool]) -> String {
    let mut out = String::new();
    let mut omitted_from: Option<usize> = None;
    let mut last_omitted = 0;
    let flush = |out: &mut String, from: &mut Option<usize>, to: usize| {
        if let Some(start) = from.take() {
            let range = if start == to { format!("e{start}") } else { format!("e{start}–e{to}") };
            out.push_str(&format!("[… omitidos {range} …]\n\n"));
        }
    };
    let mut last_turn = 0;
    for (position, entry) in entries.iter().enumerate() {
        if !kept[position] {
            omitted_from.get_or_insert(entry.index);
            last_omitted = entry.index;
            continue;
        }
        flush(&mut out, &mut omitted_from, last_omitted);
        if entry.turn_number != last_turn {
            out.push_str(&format!("===== TURNO {} =====\n", entry.turn_number));
            last_turn = entry.turn_number;
        }
        out.push_str(&format!("[e{}] {}:\n{}\n\n", entry.index, entry.label, entry.text));
    }
    flush(&mut out, &mut omitted_from, last_omitted);
    out
}

/// Characters kept per request and in total in the request list that heads the extraction input.
const REQUEST_CHARS: usize = 300;
const REQUESTS_CHARS: usize = 3000;

/// The user's own requests, in order, as the only source of the episode objective. Subagent
/// prompts and interruption markers are not requests.
fn request_list(events: &[TranscriptEvent]) -> String {
    let requests: Vec<String> = events
        .iter()
        .filter(|event| {
            event.kind == EventKind::UserInput && event.parent_session_id.is_none() && !is_interruption(event)
        })
        .map(|event| truncate_chars(&event.content.split_whitespace().collect::<Vec<_>>().join(" "), REQUEST_CHARS))
        .collect();
    if requests.is_empty() {
        return String::new();
    }
    let mut out = String::from("Pedidos do usuário, em ordem:\n");
    for (number, request) in requests.iter().enumerate() {
        let line = format!("{}. {request}\n", number + 1);
        if out.chars().count() + line.chars().count() > REQUESTS_CHARS {
            out.push_str(&format!("[… mais {} pedidos no registro]\n", requests.len() - number));
            break;
        }
        out.push_str(&line);
    }
    out.push('\n');
    out
}

fn bounded_input(
    turns: &[Turn],
    events: &[TranscriptEvent],
    limit: usize,
    tool_output_cap: usize,
) -> Result<(String, Vec<String>)> {
    let requests = request_list(events);
    let limit = limit.saturating_sub(requests.chars().count());
    let events: Vec<&TranscriptEvent> = events
        .iter()
        .filter(|event| match event.kind {
            // A subagent's input is a prompt written by an agent, never a user request.
            EventKind::UserInput => event.parent_session_id.is_none(),
            // The agent's own replies carry the answer in turns without tools; reasoning never does.
            EventKind::Response => event.parent_session_id.is_none(),
            EventKind::ToolCall | EventKind::ToolOutput => true,
            _ => false,
        })
        .collect();
    let source_keys: Vec<String> = events.iter().map(|event| event.source_key.clone()).collect();
    let first = turns.first().context("chain without turns")?;
    let turn_numbers: std::collections::HashMap<&str, usize> = turns
        .iter()
        .enumerate()
        .flat_map(|(index, turn)| turn.event_source_keys.iter().map(move |key| (key.as_str(), index + 1)))
        .collect();
    let mut entries: Vec<InputEntry> = events
        .iter()
        .enumerate()
        .map(|(index, event)| {
            let (label, text) = match event.kind {
                EventKind::UserInput => ("Usuário".to_string(), event.content.clone()),
                EventKind::ToolCall => ("Comando".to_string(), event.content.clone()),
                EventKind::Response => ("Resposta".to_string(), event.content.clone()),
                EventKind::ToolOutput => {
                    let call = events.iter().position(|other| {
                        other.kind == EventKind::ToolCall
                            && other.tool_call_id.is_some()
                            && other.tool_call_id == event.tool_call_id
                    });
                    let label = call.map_or_else(|| "Saída".to_string(), |call| format!("Saída de e{call}"));
                    (label, truncate_tool_output(&event.content, tool_output_cap))
                }
                _ => {
                    let call = events.iter().position(|other| {
                        other.kind == EventKind::ToolCall
                            && other.tool_call_id.is_some()
                            && other.tool_call_id == event.tool_call_id
                    });
                    let label = call.map_or_else(|| "Saída".to_string(), |call| format!("Saída de e{call}"));
                    (label, event.content.clone())
                }
            };
            InputEntry {
                index,
                label,
                text,
                user: event.kind == EventKind::UserInput,
                call: event.kind == EventKind::ToolCall,
                tool_output: event.kind == EventKind::ToolOutput,
                response: event.kind == EventKind::Response,
                turn_number: turn_numbers.get(event.source_key.as_str()).copied().unwrap_or(1),
            }
        })
        .collect();
    let mut kept = vec![true; entries.len()];
    let total = |entries: &[InputEntry], kept: &[bool]| -> usize {
        let mut turns = std::collections::HashSet::new();
        entries
            .iter()
            .zip(kept)
            .filter(|(_, keep)| **keep)
            .map(|(entry, _)| {
                let separator = if turns.insert(entry.turn_number) {
                    format!("===== TURNO {} =====\n", entry.turn_number).chars().count()
                } else {
                    0
                };
                separator + entry_len(entry)
            })
            .sum()
    };
    let protected_from = entries.len().saturating_sub(2);
    let last_response = entries.iter().rposition(|entry| entry.response);
    if total(&entries, &kept) > limit {
        let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
        for (position, entry) in entries.iter().enumerate() {
            if entry.user || position >= protected_from || last_response == Some(position) {
                continue;
            }
            if entry.call {
                let mut members = vec![position];
                let call_id = events[position].tool_call_id.as_deref();
                if let Some(output) = (position + 1..protected_from).find(|&other| {
                    events[other].kind == EventKind::ToolOutput
                        && call_id.is_some()
                        && events[other].tool_call_id.as_deref() == call_id
                }) {
                    members.push(output);
                }
                groups.push((members.iter().map(|&m| entry_len(&entries[m])).sum(), members));
            } else if !groups.iter().any(|(_, members)| members.contains(&position)) {
                groups.push((entry_len(entry), vec![position]));
            }
        }
        groups.sort_by(|a, b| b.0.cmp(&a.0).then(a.1[0].cmp(&b.1[0])));
        for (_, members) in groups {
            if total(&entries, &kept) <= limit {
                break;
            }
            for member in members {
                kept[member] = false;
            }
        }
    }
    while total(&entries, &kept) > limit {
        let excess = total(&entries, &kept) - limit;
        let Some(entry) = entries
            .iter_mut()
            .zip(&kept)
            .filter(|(_, keep)| **keep)
            .map(|(entry, _)| entry)
            .max_by_key(|entry| entry.text.chars().count())
        else {
            bail!("limite de entrada insuficiente para o conteúdo do turno");
        };
        let len = entry.text.chars().count();
        if len == 0 {
            bail!("limite de entrada insuficiente para o conteúdo do turno");
        }
        let max = len.saturating_sub(excess);
        entry.text = if entry.tool_output {
            truncate_middle_chars(&entry.text, max)
        } else {
            entry.text.chars().take(max).collect()
        };
    }
    let header = format!(
        "Projeto: {}\nData do turno: {}\n\n",
        first.project_name.as_deref().or(first.project_id.as_deref()).unwrap_or("(sem projeto)"),
        menvane_core::time::date_utc(first.started_at_ms)
    );
    let last = turns.last().expect("non-empty chain");
    let header = if menvane_core::time::date_utc(last.started_at_ms)
        != menvane_core::time::date_utc(first.started_at_ms)
    {
        format!("{}Data do último turno: {}\n\n", header.trim_end(), menvane_core::time::date_utc(last.started_at_ms))
    } else {
        header
    };
    Ok((format!("{header}{requests}{}", render_entries(&entries, &kept).trim_end()), source_keys))
}

/// Reply lines at or below which a chain without tool calls has nothing to remember.
const TRIVIAL_REPLY_LINES: usize = 5;

/// Interruption markers: Claude Code records a user input, OpenCode an aborted tool output.
fn is_interruption(event: &TranscriptEvent) -> bool {
    match event.kind {
        EventKind::UserInput => event.content.starts_with("[Request interrupted by user"),
        EventKind::ToolOutput => event.content.contains("\"type\":\"aborted\""),
        _ => false,
    }
}

/// Why a chain is not worth an episode: no agent activity, an interruption before any reply,
/// or a short reply without tool calls (greetings, connectivity tests).
fn trivial_chain(events: &[TranscriptEvent]) -> Option<&'static str> {
    let root: Vec<&TranscriptEvent> = events.iter().filter(|event| event.parent_session_id.is_none()).collect();
    let calls = root.iter().filter(|event| event.kind == EventKind::ToolCall).count();
    let replies: Vec<&str> =
        root.iter().filter(|event| event.kind == EventKind::Response).map(|event| event.content.as_str()).collect();
    let reply_lines: usize =
        replies.iter().map(|reply| reply.lines().filter(|line| !line.trim().is_empty()).count()).sum();
    let ends_interrupted = root
        .iter()
        .rev()
        .find(|event| {
            matches!(
                event.kind,
                EventKind::UserInput | EventKind::Response | EventKind::ToolCall | EventKind::ToolOutput
            )
        })
        .is_some_and(|event| is_interruption(event));
    if replies.is_empty() && calls == 0 {
        Some("cadeia sem resposta nem ferramentas")
    } else if replies.is_empty() && ends_interrupted {
        Some("cadeia interrompida antes de qualquer resposta")
    } else if calls == 0 && reply_lines <= TRIVIAL_REPLY_LINES {
        Some("resposta curta sem ferramentas")
    } else {
        None
    }
}

pub fn process_one(
    db: &Path,
    gateway: &Gateway,
    config: &PipelineConfig,
    import_priority: i64,
    live_priority: i64,
) -> Result<bool> {
    let mut store = Store::open(db)?;
    store.enqueue_turns("live", crate::now_ms())?;
    let Some(job) = store.claim_job(import_priority, live_priority, crate::now_ms())? else { return Ok(false) };
    let result = run_job(&mut store, gateway, config, &job);
    if let Err(error) = result {
        if menvane_store::is_busy_anyhow(&error) {
            store.release_job(&job.turn_id)?;
            eprintln!("pipeline: contenção temporária do SQLite: {error:#}");
            return Ok(false);
        }
        fail(&mut store, gateway, &job.turn_id, &error, config)?;
    }
    Ok(true)
}

/// Job retry limits.
#[derive(Clone, Copy, Debug)]
pub struct FailureLimits {
    pub retry_interval_ms: i64,
    pub max_attempts: u32,
    pub max_infra_attempts: u32,
}

impl Default for FailureLimits {
    fn default() -> Self {
        Self { retry_interval_ms: 1000, max_attempts: 3, max_infra_attempts: 3 }
    }
}

impl PipelineConfig {
    pub fn limits(&self) -> FailureLimits {
        FailureLimits {
            retry_interval_ms: self.retry_interval_ms,
            max_attempts: self.max_attempts,
            max_infra_attempts: self.max_infra_attempts,
        }
    }
}

/// Determines whether an infrastructure failure is turn-specific: the server responds to
/// `GET /v1/models` (without inference), the configured model is listed and not unloaded.
/// Otherwise, unavailability is GLOBAL and must not be counted.
fn endpoint_is_healthy(gateway: &Gateway, endpoint: Endpoint) -> bool {
    let check = gateway.check_connection(endpoint);
    check.reachable
        && check.model_listed == Some(true)
        && check.model_status.as_deref().is_none_or(|status| status == "loaded")
}

/// Records a job failure. Content errors increment `attempts`. Infrastructure pauses; it only
/// counts toward `infra_attempts` if the server of the failing role is healthy (turn-specific
/// failure). `attributed` is false when the failure cannot be attributed to a single turn:
/// in that case infrastructure errors are never counted.
pub fn fail_classified(
    store: &mut Store,
    gateway: &Gateway,
    turn_id: &str,
    error: &anyhow::Error,
    limits: FailureLimits,
    attributed: bool,
) -> Result<()> {
    if menvane_store::is_busy_anyhow(error) {
        return Ok(());
    }
    let now = crate::now_ms();
    let message = format!("{error:#}");
    let retry_at = now.saturating_add(limits.retry_interval_ms);
    if menvane_gateway::is_infrastructure(error) {
        let turn_specific = attributed
            && !menvane_gateway::is_queue_timeout(error)
            && match menvane_gateway::failed_endpoint(error) {
                Some(endpoint) => endpoint_is_healthy(gateway, endpoint),
                None => {
                    endpoint_is_healthy(gateway, Endpoint::Chat) && endpoint_is_healthy(gateway, Endpoint::Embeddings)
                }
            };
        if turn_specific {
            store.fail_job_infra(turn_id, &message, retry_at, limits.max_infra_attempts, now)?;
        } else {
            store.fail_job(turn_id, &message, retry_at)?;
        }
    } else {
        store.fail_job_content(turn_id, &message, retry_at, limits.max_attempts, now)?;
    }
    Ok(())
}

fn fail(
    store: &mut Store,
    gateway: &Gateway,
    turn_id: &str,
    error: &anyhow::Error,
    config: &PipelineConfig,
) -> Result<()> {
    fail_classified(store, gateway, turn_id, error, config.limits(), true)
}

fn run_job(store: &mut Store, gateway: &Gateway, config: &PipelineConfig, job: &Job) -> Result<()> {
    if job.stage == "chain" {
        let (turn, events) = store.turn_individual_with_events(&job.turn_id)?.context("turn missing")?;
        let previous = store.previous_turn_id(&turn)?;
        let (continuation, reason) = if let Some(previous_id) = previous {
            let (_, previous_events) =
                store.turn_individual_with_events(&previous_id)?.context("previous turn missing")?;
            let previous_text = previous_reply_text(&previous_events);
            let current_text = events
                .iter()
                .find(|event| event.kind == EventKind::UserInput && event.parent_session_id.is_none())
                .map(|event| truncate_chars(&event.content, 1500))
                .unwrap_or_default();
            #[derive(serde::Deserialize)]
            struct Decision {
                continuation: bool,
                reason: String,
            }
            let call_start = crate::now_ms();
            let outcome_result = gateway.chat_json_schema_with_outcome::<Decision>(
                &config.chain_prompt,
                &format!("Previous final reply:\n{previous_text}\n\nNew request:\n{current_text}\n\nAnswer in Brazilian Portuguese."),
                Priority::Pipeline,
                schemas::CHAIN,
                &schemas::chain(),
            );
            match outcome_result {
                Ok((decision, outcome)) => {
                    let mut data = serde_json::to_value(&outcome).unwrap_or_default();
                    if let Some(obj) = data.as_object_mut() {
                        obj.remove("content");
                    }
                    store.record_llm_call("chain", &job.turn_id, call_start, true, None, &data)?;
                    (decision.continuation, decision.reason)
                }
                Err(err) => {
                    let err_msg = format!("{err:#}");
                    store.record_llm_call(
                        "chain",
                        &job.turn_id,
                        call_start,
                        false,
                        Some(&err_msg),
                        &serde_json::json!({}),
                    )?;
                    return Err(err);
                }
            }
        } else {
            (false, "Primeiro turno da sessão.".to_string())
        };
        store.save_chain(&turn, continuation, &reason, crate::now_ms())?;
        return Ok(());
    }
    let (turn, events) = store.turn_with_events(&job.turn_id)?.context("turno sumiu")?;
    if job.stage == "extract" {
        if let Some(reason) = trivial_chain(&events) {
            store.skip_trivial_job(&job.turn_id, reason)?;
            return Ok(());
        }
        let mut turns = store.chain_members(&job.turn_id)?;
        if turns.is_empty() {
            turns.push(turn.clone());
        }
        for member in &mut turns {
            member.event_source_keys =
                store.turn_individual_with_events(&member.id)?.context("chain member missing")?.0.event_source_keys;
        }
        let (input, _) = bounded_input(&turns, &events, config.max_input_chars, config.tool_output_cap_chars)?;
        let call_start = crate::now_ms();
        let outcome_result = gateway.chat_text(&config.prompt, &input, Priority::Pipeline);
        let outcome = match outcome_result {
            Ok(outcome) => outcome,
            Err(err) => {
                let err_msg = format!("{err:#}");
                store.record_llm_call(
                    "extract",
                    &job.turn_id,
                    call_start,
                    false,
                    Some(&err_msg),
                    &serde_json::json!({}),
                )?;
                return Err(err);
            }
        };

        let episode_chars = outcome.content.chars().count();
        let episode = match crate::frontmatter::parse_episode(&outcome.content) {
            Ok(ep) => ep,
            Err(err) => {
                let err_msg = format!("{err:#}");
                let mut data = serde_json::to_value(&outcome).unwrap_or_default();
                if let Some(obj) = data.as_object_mut() {
                    obj.remove("content");
                    obj.insert("episode_chars".to_string(), serde_json::json!(episode_chars));
                }
                store.record_llm_call("extract", &job.turn_id, call_start, false, Some(&err_msg), &data)?;
                return Err(err);
            }
        };

        if let Err(err) = validate_episode(&episode) {
            let err_msg = format!("{err:#}");
            let mut data = serde_json::to_value(&outcome).unwrap_or_default();
            if let Some(obj) = data.as_object_mut() {
                obj.remove("content");
                obj.insert("episode_chars".to_string(), serde_json::json!(episode_chars));
            }
            store.record_llm_call("extract", &job.turn_id, call_start, false, Some(&err_msg), &data)?;
            return Err(err);
        }

        let body_chars = episode.body.chars().count();
        let mut data = serde_json::to_value(&outcome).unwrap_or_default();
        if let Some(obj) = data.as_object_mut() {
            obj.remove("content");
            obj.insert("episode_chars".to_string(), serde_json::json!(episode_chars));
            obj.insert("body_chars".to_string(), serde_json::json!(body_chars));
        }
        store.record_llm_call("extract", &job.turn_id, call_start, true, None, &data)?;

        store.save_episode(&job.turn_id, &episode)?;
        return Ok(());
    }
    let episode = store.episode(&job.turn_id)?.context("episódio ausente")?;
    match job.stage.as_str() {
        "index" => {
            let objective = gateway.embed_document(&episode.objective, &episode.objective, Priority::Pipeline)?;
            let mut sections = Vec::new();
            for section in episode.sections() {
                let body = if section.heading.is_empty() {
                    section.text
                } else {
                    format!("{}\n{}", section.heading, section.text)
                };
                let body: String = body.chars().take(config.section_max_chars).collect();
                sections.push(gateway.embed_document(&episode.title, &body, Priority::Pipeline)?);
            }
            store.save_index(&job.turn_id, &objective, &sections, &episode)?;
        }
        _ => bail!("estágio inválido"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use menvane_core::TurnEnd;
    #[test]
    fn previous_reply_cap_preserves_tail() {
        let reply = format!("{}question at the end?", "x".repeat(2_000));
        let capped = tail_chars(&reply, 1_500);
        assert_eq!(capped.chars().count(), 1_500);
        assert!(capped.ends_with("question at the end?"));
    }
    #[test]
    fn previous_reply_ignores_subagent_response() {
        let (_, mut events) = turn();
        let mut root = events[0].clone();
        root.kind = EventKind::Response;
        root.content = "root reply".into();
        events.push(root.clone());
        let mut subagent = root;
        subagent.parent_session_id = Some("s".into());
        subagent.content = "subagent reply".into();
        events.push(subagent);
        assert_eq!(previous_reply_text(&events), "root reply");
    }
    fn turn() -> (Turn, Vec<TranscriptEvent>) {
        let event = |key: &str, kind: EventKind, call: Option<&str>| TranscriptEvent {
            source_key: key.into(),
            agent: "test".into(),
            session_id: "s".into(),
            parent_session_id: None,
            project_id: None,
            project_name: None,
            cwd: None,
            machine: "m".into(),
            occurred_at_ms: 1,
            kind,
            content: key.into(),
            tool_call_id: call.map(str::to_string),
        };
        let events = vec![
            event("u", EventKind::UserInput, None),
            event("call", EventKind::ToolCall, Some("1")),
            event("out", EventKind::ToolOutput, Some("1")),
        ];
        (
            Turn {
                id: "u".into(),
                agent: "test".into(),
                session_id: "s".into(),
                project_id: None,
                project_name: None,
                machine: "m".into(),
                started_at_ms: 1,
                ended_at_ms: 2,
                end: TurnEnd::SessionEnd,
                event_source_keys: events.iter().map(|e| e.source_key.clone()).collect(),
            },
            events,
        )
    }
    #[test]
    fn episode_validation_requires_every_field() {
        let mut episode = Episode {
            title: "Build service".into(),
            objective: "Build service".into(),
            summary: "Service build completed.".into(),
            body: "Body details.".into(),
        };
        validate_episode(&episode).unwrap();
        episode.title.clear();
        assert!(validate_episode(&episode).is_err());
        episode.title = "Build service".into();
        episode.objective.clear();
        assert!(validate_episode(&episode).is_err());
        episode.objective = "Build service".into();
        episode.summary.clear();
        assert!(validate_episode(&episode).is_err());
        episode.summary = "Valid summary".into();
        episode.body.clear();
        assert!(validate_episode(&episode).is_err());
    }

    #[test]
    fn trivial_chains_are_empty_interrupted_without_reply_or_short_without_tools() {
        let (_, events) = turn();
        let reply = |content: &str| {
            let mut event = events[0].clone();
            event.kind = EventKind::Response;
            event.content = content.into();
            event
        };
        let user = events[0].clone();
        assert_eq!(trivial_chain(std::slice::from_ref(&user)), Some("cadeia sem resposta nem ferramentas"));
        let mut interrupted = events.clone();
        let mut marker = user.clone();
        marker.content = "[Request interrupted by user for tool use]".into();
        interrupted.push(marker);
        assert_eq!(trivial_chain(&interrupted), Some("cadeia interrompida antes de qualquer resposta"));
        let mut aborted = events.clone();
        aborted[2].content = r#"{"message":"Tool execution interrupted","type":"aborted"}"#.into();
        assert_eq!(trivial_chain(&aborted), Some("cadeia interrompida antes de qualquer resposta"));
        assert_eq!(
            trivial_chain(&[user.clone(), reply("Olá!\n\nComo posso ajudar?")]),
            Some("resposta curta sem ferramentas")
        );
        let mut subagent_call = events[1].clone();
        subagent_call.parent_session_id = Some("parent".into());
        assert_eq!(trivial_chain(&[user.clone(), subagent_call, reply("ok")]), Some("resposta curta sem ferramentas"));
        assert_eq!(trivial_chain(&[user.clone(), reply(&"linha\n".repeat(6))]), None);
        assert_eq!(trivial_chain(&events), None);
        let mut answered = events.clone();
        answered.push(reply("feito"));
        assert_eq!(trivial_chain(&answered), None);
    }

    #[test]
    fn extraction_input_has_responses_but_not_reasoning_or_subagent_replies() {
        let (mut turn, mut events) = turn();
        let mut reply = events[0].clone();
        reply.source_key = "reply".into();
        reply.kind = EventKind::Response;
        reply.content = "assistant answer".into();
        let mut thought = reply.clone();
        thought.source_key = "thought".into();
        thought.kind = EventKind::Reasoning;
        thought.content = "private thinking".into();
        let mut child = reply.clone();
        child.source_key = "child".into();
        child.parent_session_id = Some("parent".into());
        child.content = "subagent answer".into();
        for event in [&reply, &thought, &child] {
            turn.event_source_keys.push(event.source_key.clone());
        }
        events.extend([reply, thought, child]);
        let (input, keys) = bounded_input(&[turn.clone()], &events, 10_000, 1_000).unwrap();
        assert!(!input.contains("private thinking") && !input.contains("subagent answer"));
        assert_eq!(keys, ["u", "call", "out", "reply"]);
        assert!(input.starts_with(
            "Projeto: (sem projeto)\nData do turno: 1970-01-01\n\nPedidos do usuário, em ordem:\n1. u\n\n===== TURNO 1 ====="
        ));
        assert!(input.contains("[e0] Usuário:\nu"));
        assert!(input.contains("[e1] Comando:\ncall"));
        assert!(input.contains("[e2] Saída de e1:\nout"));
        assert!(input.contains("[e3] Resposta:\nassistant answer"));
        assert!(!input.contains("tool_call_id") && !input.contains('{'));
    }

    #[test]
    fn extraction_tool_outputs_keep_four_head_lines_marker_and_five_tail_lines() {
        let (turn, mut events) = turn();
        let output = &mut events[2];
        output.content = (1..=14).map(|n| format!("linha {n}")).collect::<Vec<_>>().join("\n");

        let (input, _) = bounded_input(&[turn], &events, 10_000, 4_000).unwrap();
        let output = input.split("[e2] Saída de e1:\n").nth(1).unwrap();
        let output = output.lines().take(10).collect::<Vec<_>>();
        assert_eq!(output.len(), TOOL_OUTPUT_MAX_LINES);
        assert_eq!(&output[..4], ["linha 1", "linha 2", "linha 3", "linha 4"]);
        assert_eq!(output[4], "[… 5 linhas omitidas …]");
        assert_eq!(&output[5..], ["linha 10", "linha 11", "linha 12", "linha 13", "linha 14"]);
    }

    #[test]
    fn extraction_tool_output_character_cap_keeps_both_ends() {
        let text = format!("{}MID{}", "a".repeat(80), "z".repeat(80));
        let clipped = truncate_tool_output(&text, 40);
        assert_eq!(clipped.chars().count(), 40);
        assert!(clipped.starts_with(&"a".repeat(10)));
        assert!(clipped.contains(MIDDLE_TRUNCATED_MARK));
        assert!(clipped.ends_with(&"z".repeat(10)));
    }

    #[test]
    fn request_list_has_only_user_requests_and_is_bounded() {
        let (_, events) = turn();
        let mut subagent = events[0].clone();
        subagent.parent_session_id = Some("parent".into());
        subagent.content = "subagent prompt".into();
        let mut interrupted = events[0].clone();
        interrupted.content = "[Request interrupted by user for tool use]".into();
        let mut second = events[0].clone();
        second.content = "  deploy\n  again ".into();
        let list = request_list(&[events[0].clone(), subagent, interrupted, second.clone()]);
        assert_eq!(list, "Pedidos do usuário, em ordem:\n1. u\n2. deploy again\n\n");
        assert_eq!(request_list(&events[1..]), "");
        second.content = "x".repeat(1_000);
        let list = request_list(&vec![second; 20]);
        assert!(list.chars().count() <= REQUESTS_CHARS + 40);
        assert!(list.contains("[… mais"));
    }

    #[test]
    fn long_turns_fit_by_dropping_middle_and_capping_outputs() {
        let (mut turn, mut events) = turn();
        let template = events[1].clone();
        let output = events[2].clone();
        events.truncate(1);
        for i in 0..300 {
            let mut call = template.clone();
            call.source_key = format!("c{i}");
            call.content = format!("cmd {i}");
            call.tool_call_id = Some(format!("id{i}"));
            let mut out = output.clone();
            out.source_key = format!("o{i}");
            out.content = "x".repeat(2_000);
            out.tool_call_id = Some(format!("id{i}"));
            events.push(call);
            events.push(out);
        }
        let mut last_user = events[0].clone();
        last_user.source_key = "u2".into();
        last_user.content = "obrigado, funcionou".into();
        events.push(last_user);
        turn.event_source_keys = events.iter().map(|e| e.source_key.clone()).collect();
        let (input, keys) = bounded_input(&[turn.clone()], &events, 20_000, 100).unwrap();
        assert!(input.chars().count() < 20_000 + 200);
        assert_eq!(keys.len(), events.len());
        assert!(input.contains("[e0] Usuário:"), "pedido inicial preservado");
        assert!(
            input.contains(&format!("[e{}] Usuário:\nobrigado, funcionou", events.len() - 1)),
            "desfecho preservado"
        );
        assert!(input.contains("[… omitidos"));
        assert!(input.contains(MIDDLE_TRUNCATED_MARK));
        assert!(bounded_input(&[turn.clone()], &events, 10, 100).is_err());
    }
}
