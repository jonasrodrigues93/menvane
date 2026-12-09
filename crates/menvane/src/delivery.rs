use crate::{capture, paths::Paths, settings::Loaded};
use anyhow::Result;
use menvane_adapters::identity;
use menvane_core::AgentEvent;
use menvane_engine::delivery::{self, Entry};
use menvane_engine::recall::{self, Candidate, Components, Query};
use menvane_gateway::{Gateway, Task};
use menvane_store::{DeliveryChannel, DeliveryRecord, EpisodeQuery, Store};
use serde::Serialize;
use std::time::Duration;

/// Why a candidate of a prompt was not injected, as stored in its components.
/// Candidates of one prompt that are logged: the best by score, plus every injected one. Each row repeats the prompt,
/// so logging all of the recall (up to 2 x `recall.candidates`) would cost far more than it shows.
const LOGGED_CANDIDATES: usize = 10;
/// Session start content when the project has no episodes to list.
const INDEX_EMPTY: &str = "No episodes.";
const BELOW_GATE: &str = "below_gate";
const ALREADY_DELIVERED: &str = "already_delivered";
const OVER_LIMIT: &str = "over_limit";

/// Components of a logged candidate: the recall numbers, whether the gate passed, and why it was left out.
#[derive(Serialize)]
struct Logged<'a> {
    #[serde(flatten)]
    components: &'a Components,
    gate: bool,
    left_out: Option<&'static str>,
}

fn template(loaded: &Loaded, name: &str, tag: &str) -> Result<String> {
    let text = loaded.prompt(name)?.to_string();
    if !text.contains("{content}") || !text.contains(&format!("<{tag}>")) || !text.contains(&format!("</{tag}>")) {
        anyhow::bail!("template {name} precisa de <{tag}>, </{tag}> e {{content}}");
    }
    Ok(text)
}

fn wrapper_chars(template: &str) -> usize {
    template.chars().count().saturating_sub("{content}".chars().count())
}

/// Keeps whole entries, in order, while they fit in `left` characters; `(episode id, entry)` pairs.
fn budget(entries: Vec<(String, String)>, mut left: usize) -> Vec<(String, String)> {
    let mut result: Vec<(String, String)> = Vec::new();
    for (id, line) in entries {
        let size = line.chars().count() + usize::from(!result.is_empty());
        if size <= left {
            left -= size;
            result.push((id, line));
        }
    }
    result
}

/// Episodes injected into an agent's context: the project index at session start, and the episodes related to
/// each prompt. Both are recorded in `deliveries`, so an episode is never injected twice in a session.
pub fn inject(paths: &Paths, loaded: &Loaded, gateway: &Gateway, event: &AgentEvent) -> Result<Option<String>> {
    match event {
        AgentEvent::SessionStart { .. } => session_index(paths, loaded, event),
        AgentEvent::UserPrompt { text, .. } if !capture::is_ignored_user_input(&loaded.config, text) => {
            related(paths, loaded, gateway, event, text)
        }
        _ => Ok(None),
    }
}

/// The episode index of a session's project, once per session, at its start. Without episodes the block still
/// goes out with "No episodes.", so the agent knows it can search.
fn session_index(paths: &Paths, loaded: &Loaded, event: &AgentEvent) -> Result<Option<String>> {
    let app = &loaded.config;
    let mut store = capture::open_store(paths)?;
    let (agent, session) = (event.agent(), event.session_id());
    if store.has_session_index(agent, session)? {
        return Ok(None);
    }
    let machine = capture::machine();
    let Some(project) = event.cwd().and_then(|cwd| identity::resolve(cwd, &machine)) else {
        return Ok(None);
    };
    let episodes = store.query_episodes(&EpisodeQuery {
        project: Some(project.key.clone()),
        limit: app.delivery.episode_index_limit,
        ..Default::default()
    })?;
    let mut index = Vec::new();
    for ep in episodes.items {
        let Some(title) = ep.title.as_deref().filter(|s| !s.trim().is_empty()) else { continue };
        let Some(summary) = ep.summary.as_deref().filter(|s| !s.trim().is_empty()) else { continue };
        let line = delivery::render_entry(&Entry {
            id: &ep.id,
            title,
            date_ms: ep.started_at_ms,
            project: ep.project_name.as_deref(),
            host: delivery::host_label(&ep.machine, &machine),
            summary,
            score: None,
        });
        index.push((ep.id, line));
    }
    let template = template(loaded, "delivery_episodes", "menvane-episodes")?;
    let available = app.delivery.token_budget.saturating_mul(app.delivery.token_chars);
    let kept = budget(index, available.saturating_sub(wrapper_chars(&template)));
    let content = if kept.is_empty() {
        INDEX_EMPTY.to_string()
    } else {
        let lines: Vec<&str> = kept.iter().map(|(_, line)| line.as_str()).collect();
        lines.join("\n")
    };
    let block = template.replace("{content}", &content);
    let now = menvane_engine::now_ms();
    let _ = store.mark_session_index(agent, session);
    let _ = store.record_session_start(agent, session, now, Some((&project.key, &project.name)), &block);
    let rows: Vec<DeliveryRecord> = kept
        .iter()
        .map(|(id, _)| DeliveryRecord {
            agent,
            session_id: session,
            prompt: "",
            delivered_at_ms: now,
            channel: DeliveryChannel::Start,
            episode_id: id,
            injected: true,
            components: None,
        })
        .collect();
    let _ = store.record_deliveries(&rows);
    Ok(Some(block))
}

/// Episodes related to one prompt: the recall, gated by the best section's cosine, minus those already delivered
/// to the session, at most `delivery.related_limit`. Every candidate of the recall is logged, injected or not.
/// Does nothing when `delivery.related_enabled` is off. Fails open: without the query embedding nothing is injected
/// and nothing is logged.
fn related(
    paths: &Paths,
    loaded: &Loaded,
    gateway: &Gateway,
    event: &AgentEvent,
    prompt: &str,
) -> Result<Option<String>> {
    let app = &loaded.config;
    if !app.delivery.related_enabled {
        return Ok(None);
    }
    let (agent, session) = (event.agent(), event.session_id());
    let text = recall::query_text(prompt, app.recall.query_max_chars);
    if text.trim().is_empty() {
        return Ok(None);
    }
    let Ok(vector) = gateway.embed_delivery(Task::SearchResult, &text, Duration::from_millis(app.delivery.timeout_ms))
    else {
        return Ok(None);
    };
    let template = template(loaded, "delivery_related", "menvane-related-episodes")?;
    let mut store = capture::open_store(paths)?;
    let machine = capture::machine();
    let project = event.cwd().and_then(|cwd| identity::resolve(cwd, &machine)).map(|p| p.key);
    let query = Query {
        text: &text,
        vector: &vector,
        session: Some((agent, session)),
        before_ms: Some(menvane_engine::now_ms()),
        project: project.as_deref(),
        host: Some(&machine),
    };
    let candidates = recall::recall(&store, &query, &app.recall.params())?;
    let delivered = store.delivered_episodes(agent, session)?;
    let threshold = app.delivery.related_threshold;
    let mut picked: Vec<&Candidate> = Vec::new();
    let mut left_out: Vec<Option<&'static str>> = Vec::with_capacity(candidates.len());
    for candidate in &candidates {
        let reason = if candidate.components.best_cosine < threshold {
            Some(BELOW_GATE)
        } else if delivered.contains(&candidate.episode.id) {
            Some(ALREADY_DELIVERED)
        } else if picked.len() >= app.delivery.related_limit {
            Some(OVER_LIMIT)
        } else {
            picked.push(candidate);
            None
        };
        left_out.push(reason);
    }
    log_prompt(&mut store, (agent, session), prompt, &candidates, &left_out, threshold);
    if picked.is_empty() {
        return Ok(None);
    }
    let entries: Vec<String> = picked
        .iter()
        .map(|c| {
            delivery::render_entry(&Entry {
                id: &c.episode.id,
                title: &c.episode.title,
                date_ms: c.episode.started_at_ms,
                project: c.episode.project_name.as_deref(),
                host: delivery::host_label(&c.episode.machine, &machine),
                summary: &c.episode.summary,
                score: None,
            })
        })
        .collect();
    Ok(Some(template.replace("{content}", &entries.join("\n"))))
}

/// One row per logged candidate of a prompt (see `LOGGED_CANDIDATES`), with its components. Logging never blocks or
/// fails a delivery, so errors are ignored and a candidate that could not be serialized is logged without components.
fn log_prompt(
    store: &mut Store,
    (agent, session): (&str, &str),
    prompt: &str,
    candidates: &[Candidate],
    left_out: &[Option<&'static str>],
    threshold: f64,
) {
    let now = menvane_engine::now_ms();
    let rows: Vec<DeliveryRecord> = candidates
        .iter()
        .zip(left_out)
        .enumerate()
        .filter(|(rank, (_, reason))| *rank < LOGGED_CANDIDATES || reason.is_none())
        .map(|(_, (candidate, reason))| DeliveryRecord {
            agent,
            session_id: session,
            prompt,
            delivered_at_ms: now,
            channel: DeliveryChannel::Prompt,
            episode_id: &candidate.episode.id,
            injected: reason.is_none(),
            components: serde_json::to_string(&Logged {
                components: &candidate.components,
                gate: candidate.components.best_cosine >= threshold,
                left_out: *reason,
            })
            .ok(),
        })
        .collect();
    let _ = store.record_deliveries(&rows);
}
