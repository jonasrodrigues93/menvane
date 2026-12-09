use crate::{capture, config::AppConfig, paths::Paths, protocol::Request};
use anyhow::{Context, Result};
use menvane_engine::delivery::{self, EpisodeHit};
use menvane_engine::recall::{self, Query};
use menvane_gateway::{Gateway, Task};
use serde_json::{Value, json};

pub fn run(paths: &Paths, app: &AppConfig, gateway: &Gateway, request: &Request) -> Result<Value> {
    let store = crate::capture::open_store(paths)?;
    match request {
        Request::Search { kind, query, limit } => {
            let max = limit.unwrap_or(app.search.result_limit).min(app.search.result_limit);
            if kind != "episodes" {
                anyhow::bail!("tipo de busca desconhecido")
            }
            // Search has no session, project or host of its own, so it runs without gate and without boosts.
            let text = recall::query_text(query, app.recall.query_max_chars);
            let vector = gateway.embed_delivery(
                Task::SearchResult,
                &text,
                std::time::Duration::from_millis(app.delivery.timeout_ms),
            )?;
            let query =
                Query { text: &text, vector: &vector, session: None, before_ms: None, project: None, host: None };
            let machine = capture::machine();
            let hits: Vec<EpisodeHit> = recall::recall(&store, &query, &app.recall.params())?
                .into_iter()
                .take(max)
                .map(|candidate| {
                    let episode = candidate.episode;
                    EpisodeHit {
                        host: delivery::host_label(&episode.machine, &machine).map(str::to_string),
                        project: episode.project_name,
                        id: episode.id,
                        title: episode.title,
                        summary: episode.summary,
                        date_ms: episode.started_at_ms,
                        score: candidate.components.best_cosine,
                    }
                })
                .collect();
            Ok(json!({
                "text": delivery::render_episode_hits(&hits),
                "hits": hits,
            }))
        }
        Request::GetEpisode { id } => {
            let episode = store.episode(id)?.context("episódio não encontrado")?;
            let turn = store.turn_header(id)?;
            let date =
                turn.as_ref().map(|t| menvane_core::time::date_utc(t.started_at_ms)).unwrap_or_else(|| "—".into());
            let agent = turn.as_ref().map(|t| t.agent.as_str()).unwrap_or("—");
            let project = turn
                .as_ref()
                .and_then(|t| {
                    t.project_id
                        .as_deref()
                        .map(|key| menvane_adapters::identity::display_name(key, t.project_name.as_deref()))
                })
                .unwrap_or_else(|| "—".into());
            let title = delivery::single_line(&episode.title);
            let header = format!("[{id}] {title} ({date}) · {agent} · {project}");
            let text = format!("{header}\n{}", episode.render_markdown());
            Ok(json!({
                "text": text,
                "episode": episode,
                "turn": turn,
            }))
        }
        Request::OpenTurn { id, start, count } => {
            let (turn, events) = store.turn_with_events(id)?.context("turno não encontrado")?;
            let begin = start.unwrap_or(0).min(events.len());
            let end = begin.saturating_add(count.unwrap_or(events.len())).min(events.len());
            Ok(
                json!({"turn":turn,"episode":store.episode(id)?,"events":&events[begin..end],"total_events":events.len()}),
            )
        }
        _ => anyhow::bail!("pedido de busca inválido"),
    }
}
