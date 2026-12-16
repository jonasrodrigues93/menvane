//! Period-filtered history import with project filtering and dry-run support.

use crate::config::AppConfig;
use crate::paths::Paths;
use anyhow::{Result, bail};
use menvane_adapters::transcript;
use menvane_core::TranscriptEvent;
use menvane_core::time::{date_utc, parse_duration_ms};
use menvane_engine::turns;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ImportOpts {
    #[serde(default)]
    pub all: bool,
    pub since: Option<String>,
    #[serde(default)]
    pub from: Vec<String>,
    pub project: Option<PathBuf>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentImportSummary {
    pub name: String,
    pub display: String,
    pub sessions: usize,
    pub events_read: usize,
    pub events_inserted: usize,
    pub events_already_present: usize,
    pub turns: usize,
    pub period_covered: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ImportReport {
    pub total_read: usize,
    pub total_inserted: usize,
    pub total_already_present: usize,
    pub total_turns: usize,
    pub agents: Vec<AgentImportSummary>,
    pub dry_run: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentProgress {
    pub name: String,
    pub display: String,
    pub phase: String,
    pub percent: u8,
    pub sessions: usize,
    pub events_read: usize,
    pub events_inserted: usize,
    pub events_already_present: usize,
    pub events_filtered: usize,
    pub turns: usize,
    pub period_covered: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ImportStatus {
    pub running: bool,
    pub dry_run: bool,
    pub phase: String,
    pub detail: String,
    pub done: usize,
    pub total: usize,
    pub imported: usize,
    pub already_present: usize,
    pub filtered: usize,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub error: Option<String>,
    pub agents: Vec<AgentProgress>,
    pub report: Option<ImportReport>,
}

pub fn parse_since(since: &str, now_ms: i64) -> Result<i64> {
    let dur_ms = parse_duration_ms(since)
        .ok_or_else(|| anyhow::anyhow!("período inválido: '{since}' (use por exemplo 12h, 3d, 7d, 2w)"))?;
    Ok(now_ms - dur_ms)
}

/// Project key of a directory, as the events read from it carry it.
pub fn project_key_of(path: &Path) -> String {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    menvane_adapters::identity::resolve(&canonical.to_string_lossy(), &crate::capture::machine())
        .map_or_else(String::new, |project| project.key)
}

pub fn filter_by_project(events: &mut Vec<TranscriptEvent>, project_key: &str) {
    let matching_sessions: HashSet<String> =
        events.iter().filter(|e| e.project_id.as_deref() == Some(project_key)).map(|e| e.session_id.clone()).collect();

    events.retain(|e| matching_sessions.contains(&e.session_id));
}

pub fn resolve_agents(from: &[String]) -> Result<Vec<(String, String)>> {
    if from.is_empty() {
        let detected: Vec<(String, String)> = menvane_adapters::all()
            .into_iter()
            .filter(|a| a.detect())
            .map(|a| (a.name().to_string(), a.display_name().to_string()))
            .collect();
        Ok(detected)
    } else {
        let mut list = Vec::new();
        for name in from {
            let adapter = menvane_adapters::by_name(name).ok_or_else(|| {
                anyhow::anyhow!("agente desconhecido: '{name}' (use claude-code, codex, opencode ou antigravity)")
            })?;
            list.push((adapter.name().to_string(), adapter.display_name().to_string()));
        }
        Ok(list)
    }
}

pub fn validate_opts(opts: &ImportOpts) -> Result<()> {
    if !opts.all && opts.since.is_none() {
        bail!("informe um período com --since <12h|3d|7d|2w...> ou use --all para todo o histórico");
    }
    if opts.all && opts.since.is_some() {
        bail!("não combine --all com --since");
    }
    if let Some(since) = &opts.since {
        let now = menvane_engine::now_ms();
        parse_since(since, now)?;
    }
    if let Some(project) = &opts.project {
        if !project.exists() {
            bail!("diretório de projeto não encontrado: {}", project.display());
        }
        if !project.is_dir() {
            bail!("caminho de projeto não é um diretório: {}", project.display());
        }
    }
    if !opts.from.is_empty() {
        resolve_agents(&opts.from)?;
    }
    Ok(())
}

pub fn run(paths: &Paths, config: &AppConfig, opts: ImportOpts) -> Result<ImportReport> {
    run_with_progress(paths, config, opts, None, None::<fn(&ImportStatus)>)
}

pub fn run_with_progress<F>(
    paths: &Paths,
    config: &AppConfig,
    opts: ImportOpts,
    stop: Option<Arc<AtomicBool>>,
    mut on_progress: Option<F>,
) -> Result<ImportReport>
where
    F: FnMut(&ImportStatus),
{
    validate_opts(&opts)?;

    let now = menvane_engine::now_ms();
    let since_ms = match &opts.since {
        Some(s) => Some(parse_since(s, now)?),
        None => None,
    };

    let agents = resolve_agents(&opts.from)?;
    if agents.is_empty() {
        if on_progress.is_none() {
            println!("Nenhum agente detectado no sistema.");
        }
        return Ok(ImportReport { dry_run: opts.dry_run, ..Default::default() });
    }

    let mut status = ImportStatus {
        running: true,
        dry_run: opts.dry_run,
        phase: if opts.dry_run { "simulando".into() } else { "iniciando".into() },
        detail: format!(
            "{} de {} agente(s)…",
            if opts.dry_run { "Simulando histórico" } else { "Iniciando importação" },
            agents.len()
        ),
        started_at_ms: now,
        total: agents.len(),
        agents: agents
            .iter()
            .map(|(name, display)| AgentProgress {
                name: name.clone(),
                display: display.clone(),
                phase: "aguardando".into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    if let Some(cb) = on_progress.as_mut() {
        cb(&status);
    }

    let project_key = opts.project.as_ref().map(|p| project_key_of(p));

    let period_desc =
        opts.since.as_deref().map(|s| format!("últimos {s}")).unwrap_or_else(|| "todo o histórico".into());

    if on_progress.is_none() {
        if opts.dry_run {
            println!("Simulando importação dos agentes ({period_desc}) [--dry-run]:");
        } else {
            println!("Importando histórico dos agentes ({period_desc}):");
        }
    }

    let mut store = if !opts.dry_run {
        std::fs::create_dir_all(&paths.data_dir)?;
        Some(crate::capture::open_store(paths)?)
    } else {
        None
    };

    let redact = config.capture.redact_patterns.iter().map(|s| Regex::new(s)).collect::<Result<Vec<_>, _>>()?;

    let machine = crate::capture::machine();
    let read_cfg = crate::capture::read_config(config);
    let inactivity_ms =
        i64::try_from(config.turns.inactivity_secs.checked_mul(1000).unwrap_or(300_000)).unwrap_or(300_000);

    let mut report = ImportReport { dry_run: opts.dry_run, ..Default::default() };
    let mut was_stopped = false;

    for (agent_idx, (agent_name, agent_display)) in agents.into_iter().enumerate() {
        if stop.as_ref().is_some_and(|s| s.load(Ordering::SeqCst)) {
            was_stopped = true;
            break;
        }

        status.agents[agent_idx].phase = "lendo".to_string();
        status.phase = if opts.dry_run { "simulando".to_string() } else { "importando".to_string() };
        status.detail = format!("Lendo histórico de {agent_display}…");
        if let Some(cb) = on_progress.as_mut() {
            cb(&status);
        }

        let mut summary =
            AgentImportSummary { name: agent_name.clone(), display: agent_display.clone(), ..Default::default() };

        let scan_result = transcript::scan_since(&agent_name, &read_cfg, &machine, since_ms);
        let mut events = match scan_result {
            Ok(ev) => ev,
            Err(e) => {
                let err_msg = format!("{e:#}");
                if on_progress.is_none() {
                    eprintln!("  {agent_display:<12} erro na leitura: {err_msg}");
                }
                status.agents[agent_idx].phase = "erro".to_string();
                status.agents[agent_idx].error = Some(err_msg.clone());
                status.error = Some(err_msg.clone());
                summary.error = Some(err_msg);
                report.agents.push(summary);
                if let Some(cb) = on_progress.as_mut() {
                    cb(&status);
                }
                continue;
            }
        };

        if let Some(store) = &store {
            crate::capture::apply_hook_workspaces(store, &mut events)?;
        }

        if let Some(key) = &project_key {
            filter_by_project(&mut events, key);
        }

        let raw_count = events.len();
        let mut filtered_events: Vec<TranscriptEvent> =
            events.into_iter().filter_map(|e| crate::capture::filter(e, config, &redact)).collect();
        let filtered_out = raw_count.saturating_sub(filtered_events.len());
        status.filtered += filtered_out;
        status.agents[agent_idx].events_filtered = filtered_out;

        filtered_events.sort_by(|a, b| {
            (a.occurred_at_ms, &a.agent, &a.session_id, &a.source_key).cmp(&(
                b.occurred_at_ms,
                &b.agent,
                &b.session_id,
                &b.source_key,
            ))
        });

        let sessions_set: HashSet<String> = filtered_events.iter().map(|e| e.session_id.clone()).collect();
        summary.sessions = sessions_set.len();
        summary.events_read = filtered_events.len();

        let est_turns = turns::segment(&filtered_events, inactivity_ms).len();
        summary.turns = est_turns;

        if !filtered_events.is_empty() {
            let min_ts = filtered_events.iter().map(|e| e.occurred_at_ms).min().unwrap_or(0);
            let max_ts = filtered_events.iter().map(|e| e.occurred_at_ms).max().unwrap_or(0);
            summary.period_covered = Some(format!("{} a {}", date_utc(min_ts), date_utc(max_ts)));
        } else {
            summary.period_covered = Some("nenhum evento no período".into());
        }

        let period_label = summary.period_covered.clone().unwrap_or_else(|| "nenhum evento".into());

        status.agents[agent_idx].sessions = summary.sessions;
        status.agents[agent_idx].events_read = summary.events_read;
        status.agents[agent_idx].turns = summary.turns;
        status.agents[agent_idx].period_covered = summary.period_covered.clone();

        if opts.dry_run {
            if on_progress.is_none() {
                println!(
                    "  {:<12} {:>4} sessões  {:>5} eventos (~{:>3} turnos)  [{period_label}]",
                    summary.display, summary.sessions, summary.events_read, summary.turns
                );
            }
            status.agents[agent_idx].phase = "concluído".to_string();
            status.agents[agent_idx].percent = 100;
            status.done += 1;
            report.total_read += summary.events_read;
            report.agents.push(summary);
            if let Some(cb) = on_progress.as_mut() {
                cb(&status);
            }
        } else {
            status.agents[agent_idx].phase = "gravando".to_string();
            status.detail = format!("Gravando sessões de {agent_display}…");
            if let Some(cb) = on_progress.as_mut() {
                cb(&status);
            }

            let mut session_order = Vec::new();
            let mut session_map: std::collections::HashMap<String, Vec<TranscriptEvent>> =
                std::collections::HashMap::new();
            for ev in filtered_events {
                if !session_map.contains_key(&ev.session_id) {
                    session_order.push(ev.session_id.clone());
                }
                session_map.entry(ev.session_id.clone()).or_default().push(ev);
            }

            let total_agent_sessions = session_order.len();
            let mut agent_inserted = 0;
            let mut agent_already = 0;
            let mut stopped_during_sessions = false;

            if total_agent_sessions == 0 {
                status.agents[agent_idx].percent = 100;
                status.agents[agent_idx].phase = "concluído".to_string();
            } else {
                for (s_idx, s_id) in session_order.iter().enumerate() {
                    if stop.as_ref().is_some_and(|s| s.load(Ordering::SeqCst)) {
                        stopped_during_sessions = true;
                        break;
                    }
                    if let Some(evs) = session_map.remove(s_id) {
                        let store = store.as_mut().unwrap();
                        let ins = store.append(&evs)?;
                        // Events stored before their directory was known get it on a new import.
                        store.fill_missing_projects(&evs)?;
                        store.fill_from_session_start(&agent_name, s_id)?;
                        let already = evs.len() - ins;
                        agent_inserted += ins;
                        agent_already += already;
                        status.imported += ins;
                        status.already_present += already;
                        let pct = (((s_idx + 1) * 100) / total_agent_sessions).min(100) as u8;
                        status.agents[agent_idx].percent = pct;
                        status.agents[agent_idx].events_inserted = agent_inserted;
                        status.agents[agent_idx].events_already_present = agent_already;
                        if let Some(cb) = on_progress.as_mut() {
                            cb(&status);
                        }
                    }
                }
            }

            summary.events_inserted = agent_inserted;
            summary.events_already_present = agent_already;
            report.total_read += summary.events_read;
            report.total_inserted += agent_inserted;
            report.total_already_present += agent_already;
            report.agents.push(summary);

            if on_progress.is_none() {
                println!(
                    "  {:<12} {:>4} sessões  {:>5} eventos ({agent_inserted} novos, {agent_already} já existiam)  [{period_label}]",
                    agent_display,
                    total_agent_sessions,
                    agent_inserted + agent_already
                );
            }

            if stopped_during_sessions {
                was_stopped = true;
                status.agents[agent_idx].phase = "interrompido".to_string();
                break;
            } else {
                status.agents[agent_idx].percent = 100;
                status.agents[agent_idx].phase = "concluído".to_string();
                status.done += 1;
                if let Some(cb) = on_progress.as_mut() {
                    cb(&status);
                }
            }
        }
    }

    let total_sessions: usize = report.agents.iter().map(|a| a.sessions).sum();
    let total_est_turns: usize = report.agents.iter().map(|a| a.turns).sum();

    if !opts.dry_run {
        let store_mut = store.as_mut().unwrap();
        if !was_stopped || report.total_inserted > 0 {
            status.phase = "reconstruindo".to_string();
            status.detail = "Reconstruindo turnos e enfileirando pipeline…".to_string();
            if let Some(cb) = on_progress.as_mut() {
                cb(&status);
            }
            let total_turns = crate::capture::rebuild_turns(store_mut, config)?;
            store_mut.enqueue_turns("import", menvane_engine::now_ms())?;
            report.total_turns = total_turns;
        }

        if on_progress.is_none() {
            println!(
                "\nImportação concluída: {} lidos, {} novos, {} já existiam.",
                report.total_read, report.total_inserted, report.total_already_present
            );
            println!("Turnos na base: {}.", report.total_turns);
        }
    } else {
        report.total_turns = total_est_turns;
        if on_progress.is_none() {
            println!(
                "\nTotal estimado: {} eventos em {} sessões (~{} turnos).",
                report.total_read, total_sessions, total_est_turns
            );
            println!("(--dry-run: nada foi gravado no banco)");
        }
    }

    status.running = false;
    status.finished_at_ms = Some(menvane_engine::now_ms());
    if was_stopped {
        status.phase = "interrompido".to_string();
        status.detail = "Importação interrompida pelo usuário.".to_string();
    } else {
        status.phase = "concluído".to_string();
        status.detail = if opts.dry_run {
            "Simulação concluída com sucesso.".to_string()
        } else {
            "Importação concluída com sucesso.".to_string()
        };
    }
    status.report = Some(report.clone());
    if let Some(cb) = on_progress.as_mut() {
        cb(&status);
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use menvane_core::EventKind;

    #[test]
    fn parse_since_valid_and_invalid() {
        let now = 1_000_000_000_000i64;
        assert_eq!(parse_since("12h", now).unwrap(), now - 12 * 3_600_000);
        assert_eq!(parse_since("3d", now).unwrap(), now - 3 * 86_400_000);
        assert_eq!(parse_since("7d", now).unwrap(), now - 7 * 86_400_000);
        assert_eq!(parse_since("2w", now).unwrap(), now - 14 * 86_400_000);
        assert_eq!(parse_since("30m", now).unwrap(), now - 30 * 60_000);

        assert!(parse_since("invalido", now).is_err());
        assert!(parse_since("0d", now).is_err());
        assert!(parse_since("10x", now).is_err());
        assert!(parse_since("", now).is_err());
    }

    #[test]
    fn refuses_without_period() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
        let config = AppConfig::default();
        let opts = ImportOpts { all: false, since: None, ..Default::default() };
        let err = run(&paths, &config, opts).unwrap_err();
        assert!(err.to_string().contains("--since"));
    }

    #[test]
    fn refuses_conflicting_period() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
        let config = AppConfig::default();
        let opts = ImportOpts { all: true, since: Some("3d".into()), ..Default::default() };
        let err = run(&paths, &config, opts).unwrap_err();
        assert!(err.to_string().contains("não combine"));
    }

    #[test]
    fn dry_run_does_not_create_or_write_db() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
        let config = AppConfig::default();
        let opts = ImportOpts {
            all: false,
            since: Some("7d".into()),
            from: vec!["claude-code".into()],
            dry_run: true,
            ..Default::default()
        };
        let report = run(&paths, &config, opts).unwrap();
        assert!(report.dry_run);
        assert!(!paths.data_dir.join("events.db").exists());
    }

    #[test]
    fn filter_by_project_isolates_directories() {
        let mut events = vec![
            TranscriptEvent {
                source_key: "s1:1".into(),
                agent: "claude-code".into(),
                session_id: "s1".into(),
                parent_session_id: None,
                project_id: Some("marker:project-a".into()),
                project_name: None,
                cwd: Some("/home/user/project_a/src".into()),
                machine: "m".into(),
                occurred_at_ms: 100,
                kind: EventKind::UserInput,
                content: "in project a".into(),
                tool_call_id: None,
            },
            TranscriptEvent {
                source_key: "s2:1".into(),
                agent: "claude-code".into(),
                session_id: "s2".into(),
                parent_session_id: None,
                project_id: Some("marker:project-b".into()),
                project_name: None,
                cwd: Some("/home/user/project_b".into()),
                machine: "m".into(),
                occurred_at_ms: 200,
                kind: EventKind::UserInput,
                content: "in project b".into(),
                tool_call_id: None,
            },
        ];

        filter_by_project(&mut events, "marker:project-a");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].session_id, "s1");
    }

    #[test]
    fn synthetic_fixture_claude_cutoff_and_subagent() {
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join("claude");
        let proj_dir = claude_dir.join("projects").join("test-proj");
        let sub_dir = proj_dir.join("session_main").join("subagents");
        std::fs::create_dir_all(&sub_dir).unwrap();

        let now = menvane_engine::now_ms();
        let t_old = now - 5 * 86_400_000;
        let t_recent = now - 1 * 86_400_000;
        let d_old = format!("{}T10:00:00Z", date_utc(t_old));
        let d_recent = format!("{}T10:00:00Z", date_utc(t_recent));

        let main_file = proj_dir.join("session_main.jsonl");
        let l1 = serde_json::json!({
            "type": "user",
            "sessionId": "session_main",
            "uuid": "u1",
            "cwd": "/path/test",
            "timestamp": d_old,
            "message": { "content": "old prompt" }
        });
        let l2 = serde_json::json!({
            "type": "user",
            "sessionId": "session_main",
            "uuid": "u2",
            "cwd": "/path/test",
            "timestamp": d_recent,
            "message": { "content": "recent prompt" }
        });
        std::fs::write(&main_file, format!("{l1}\n{l2}\n")).unwrap();

        let sub_file = sub_dir.join("sub_1.jsonl");
        let s1 = serde_json::json!({
            "type": "user",
            "sessionId": "sub_1",
            "agentId": "sub_1",
            "uuid": "sub_u1",
            "cwd": "/path/test",
            "timestamp": d_recent,
            "message": { "content": "subagent prompt" }
        });
        std::fs::write(&sub_file, format!("{s1}\n")).unwrap();

        let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
        let mut config = AppConfig::default();
        config.capture.claude_code_path = claude_dir.display().to_string();

        let r_3d = run(
            &paths,
            &config,
            ImportOpts { all: false, since: Some("3d".into()), from: vec!["claude-code".into()], ..Default::default() },
        )
        .unwrap();
        assert_eq!(r_3d.total_read, 2); // recent main + subagent start (the subagent prompt is not user input)
        assert_eq!(r_3d.total_inserted, 2);

        let r_reimport = run(
            &paths,
            &config,
            ImportOpts { all: false, since: Some("3d".into()), from: vec!["claude-code".into()], ..Default::default() },
        )
        .unwrap();
        assert_eq!(r_reimport.total_inserted, 0);
        assert_eq!(r_reimport.total_already_present, 2);

        let r_all =
            run(&paths, &config, ImportOpts { all: true, from: vec!["claude-code".into()], ..Default::default() })
                .unwrap();
        assert_eq!(r_all.total_inserted, 1); // the 1 old event
    }

    #[test]
    fn synthetic_fixture_codex_cutoff_and_subagent() {
        let dir = tempfile::tempdir().unwrap();
        let codex_dir = dir.path().join("codex");
        let sess_dir = codex_dir.join("sessions").join("2026").join("10").join("01");
        std::fs::create_dir_all(&sess_dir).unwrap();

        let now = menvane_engine::now_ms();
        let t_old = now - 5 * 86_400_000;
        let t_recent = now - 1 * 86_400_000;
        let d_old = format!("{}T10:00:00Z", date_utc(t_old));
        let d_recent = format!("{}T10:00:00Z", date_utc(t_recent));

        let file = sess_dir.join("rollout-main.jsonl");
        let m = serde_json::json!({
            "type": "session_meta",
            "timestamp": d_old,
            "payload": { "id": "s_codex", "cwd": "/tmp", "timestamp": d_old }
        });
        let u1 = serde_json::json!({
            "type": "response_item",
            "timestamp": d_old,
            "payload": { "type": "message", "role": "user", "content": [{"type": "input_text", "text": "old msg"}] }
        });
        let u2 = serde_json::json!({
            "type": "response_item",
            "timestamp": d_recent,
            "payload": { "type": "message", "role": "user", "content": [{"type": "input_text", "text": "recent msg"}] }
        });
        std::fs::write(&file, format!("{m}\n{u1}\n{u2}\n")).unwrap();

        let sub_file = sess_dir.join("rollout-sub.jsonl");
        let sm = serde_json::json!({
            "type": "session_meta",
            "timestamp": d_recent,
            "payload": {
                "id": "s_sub",
                "parent_thread_id": "s_codex",
                "cwd": "/tmp",
                "timestamp": d_recent
            }
        });
        let su = serde_json::json!({
            "type": "response_item",
            "timestamp": d_recent,
            "payload": { "type": "message", "role": "user", "content": [{"type": "input_text", "text": "sub msg"}] }
        });
        std::fs::write(&sub_file, format!("{sm}\n{su}\n")).unwrap();

        let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
        let mut config = AppConfig::default();
        config.capture.codex_path = codex_dir.display().to_string();

        let r_3d = run(
            &paths,
            &config,
            ImportOpts { all: false, since: Some("3d".into()), from: vec!["codex".into()], ..Default::default() },
        )
        .unwrap();
        assert_eq!(r_3d.total_read, 2); // 1 main recent + 1 subagent start (its prompt is not user input)
        assert_eq!(r_3d.total_inserted, 2);

        let r_all =
            run(&paths, &config, ImportOpts { all: true, from: vec!["codex".into()], ..Default::default() }).unwrap();
        assert_eq!(r_all.total_inserted, 1); // 1 old event
    }

    #[test]
    fn synthetic_fixture_opencode_cutoff_and_subagent() {
        let dir = tempfile::tempdir().unwrap();
        let opencode_dir = dir.path().join("opencode");
        std::fs::create_dir_all(&opencode_dir).unwrap();
        let db_path = opencode_dir.join("opencode.db");

        let now = menvane_engine::now_ms();
        let t_old = now - 5 * 86_400_000;
        let t_recent = now - 1 * 86_400_000;

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session(id TEXT, parent_id TEXT, directory TEXT, time_compacting INTEGER, time_created INTEGER);
            CREATE TABLE message(id TEXT, data TEXT);
            CREATE TABLE part(id TEXT, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
        )
        .unwrap();
        conn.execute("INSERT INTO session VALUES('s_old', NULL, '/tmp', NULL, ?1)", [t_old]).unwrap();
        conn.execute("INSERT INTO message VALUES('m1', '{\"role\":\"user\"}')", []).unwrap();
        conn.execute(
            "INSERT INTO part VALUES('p1', 'm1', 's_old', ?1, '{\"type\":\"text\",\"text\":\"old msg\"}')",
            [t_old],
        )
        .unwrap();

        conn.execute("INSERT INTO session VALUES('s_recent', 's_old', '/tmp', NULL, ?1)", [t_recent]).unwrap();
        conn.execute("INSERT INTO message VALUES('m2', '{\"role\":\"user\"}')", []).unwrap();
        conn.execute(
            "INSERT INTO part VALUES('p2', 'm2', 's_recent', ?1, '{\"type\":\"text\",\"text\":\"recent sub msg\"}')",
            [t_recent],
        )
        .unwrap();
        drop(conn);

        let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
        let mut config = AppConfig::default();
        config.capture.opencode_path = opencode_dir.display().to_string();

        let r_3d = run(
            &paths,
            &config,
            ImportOpts { all: false, since: Some("3d".into()), from: vec!["opencode".into()], ..Default::default() },
        )
        .unwrap();
        assert_eq!(r_3d.total_read, 1); // subagent start (the child's prompt is not user input)
        assert_eq!(r_3d.total_inserted, 1);

        let r_all = run(&paths, &config, ImportOpts { all: true, from: vec!["opencode".into()], ..Default::default() })
            .unwrap();
        assert_eq!(r_all.total_inserted, 1); // s_old part
    }

    #[test]
    fn reimport_fills_antigravity_projects_and_hook_workspace_wins() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("gemini/antigravity");
        let logs = app.join("brain/conv_1/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let step = serde_json::json!({"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "created_at": "2026-01-01T10:00:00Z", "content": "<USER_REQUEST>hello</USER_REQUEST>"});
        std::fs::write(logs.join("transcript_full.jsonl"), step.to_string()).unwrap();

        let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
        let mut config = AppConfig::default();
        config.capture.antigravity_path = dir.path().join("gemini").display().to_string();
        let opts = || ImportOpts { all: true, from: vec!["antigravity".into()], ..Default::default() };
        let cwd_of_turn = || {
            let store = crate::capture::open_store(&paths).unwrap();
            let event = store.events().unwrap().remove(0);
            (event.cwd, event.project_name)
        };

        run(&paths, &config, opts()).unwrap();
        assert_eq!(cwd_of_turn(), (None, None));

        let conn = rusqlite::Connection::open(app.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries(conversation_id TEXT, workspace_uris TEXT);
             INSERT INTO conversation_summaries VALUES('conv_1','[\"file:///work/from-db\"]');",
        )
        .unwrap();
        run(&paths, &config, opts()).unwrap();
        assert_eq!(cwd_of_turn(), (Some("/work/from-db".into()), Some("from-db".into())));

        let other = Paths { data_dir: dir.path().join("data2"), state_dir: dir.path().join("state2") };
        std::fs::create_dir_all(&other.data_dir).unwrap();
        crate::capture::open_store(&other)
            .unwrap()
            .set_session_workspace("antigravity", "conv_1", "/work/from-hook")
            .unwrap();
        run(&other, &config, opts()).unwrap();
        let event = crate::capture::open_store(&other).unwrap().events().unwrap().remove(0);
        assert_eq!(event.cwd.as_deref(), Some("/work/from-hook"));
    }

    #[test]
    fn synthetic_fixture_antigravity_cutoff() {
        let dir = tempfile::tempdir().unwrap();
        let ag_dir = dir.path().join("gemini");
        let log_dir = ag_dir.join("brain").join("conv_1").join(".system_generated").join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();

        let now = menvane_engine::now_ms();
        let t_old = now - 5 * 86_400_000;
        let t_recent = now - 1 * 86_400_000;
        let d_old = format!("{}T10:00:00Z", date_utc(t_old));
        let d_recent = format!("{}T10:00:00Z", date_utc(t_recent));

        let file = log_dir.join("transcript_full.jsonl");
        let s0 = serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": d_old,
            "content": "<USER_REQUEST>old request</USER_REQUEST>"
        });
        let s1 = serde_json::json!({
            "step_index": 1,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": d_recent,
            "content": "<USER_REQUEST>recent request</USER_REQUEST>"
        });
        std::fs::write(&file, format!("{s0}\n{s1}\n")).unwrap();

        let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
        let mut config = AppConfig::default();
        config.capture.antigravity_path = ag_dir.display().to_string();

        let r_3d = run(
            &paths,
            &config,
            ImportOpts { all: false, since: Some("3d".into()), from: vec!["antigravity".into()], ..Default::default() },
        )
        .unwrap();
        assert_eq!(r_3d.total_read, 1);
        assert_eq!(r_3d.total_inserted, 1);

        let r_all =
            run(&paths, &config, ImportOpts { all: true, from: vec!["antigravity".into()], ..Default::default() })
                .unwrap();
        assert_eq!(r_all.total_inserted, 1);
    }

    #[test]
    fn synthetic_fixture_project_filter_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join("claude");
        let proj_dir = claude_dir.join("projects").join("test-proj");
        std::fs::create_dir_all(&proj_dir).unwrap();

        let target_proj = dir.path().join("my_target_project");
        let other_proj = dir.path().join("other_project");
        std::fs::create_dir_all(&target_proj).unwrap();
        std::fs::create_dir_all(&other_proj).unwrap();

        let now = menvane_engine::now_ms();
        let d = format!("{}T10:00:00Z", date_utc(now));

        let f1 = proj_dir.join("s_target.jsonl");
        let l1 = serde_json::json!({
            "type": "user",
            "sessionId": "s_target",
            "uuid": "u1",
            "cwd": target_proj.display().to_string(),
            "timestamp": d,
            "message": { "content": "target prompt" }
        });
        std::fs::write(&f1, format!("{l1}\n")).unwrap();

        let f2 = proj_dir.join("s_other.jsonl");
        let l2 = serde_json::json!({
            "type": "user",
            "sessionId": "s_other",
            "uuid": "u2",
            "cwd": other_proj.display().to_string(),
            "timestamp": d,
            "message": { "content": "other prompt" }
        });
        std::fs::write(&f2, format!("{l2}\n")).unwrap();

        let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
        let mut config = AppConfig::default();
        config.capture.claude_code_path = claude_dir.display().to_string();

        let r = run(
            &paths,
            &config,
            ImportOpts {
                all: true,
                project: Some(target_proj),
                from: vec!["claude-code".into()],
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(r.total_read, 1);
        assert_eq!(r.total_inserted, 1);
        assert_eq!(r.agents[0].sessions, 1);
    }

    #[test]
    fn cancellation_stops_and_resumption_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join("claude");
        let proj_dir = claude_dir.join("projects").join("test-proj");
        std::fs::create_dir_all(&proj_dir).unwrap();

        let now = menvane_engine::now_ms();
        let d = format!("{}T10:00:00Z", date_utc(now));

        for i in 1..=5 {
            let f = proj_dir.join(format!("s_{i}.jsonl"));
            let l = serde_json::json!({
                "type": "user",
                "sessionId": format!("s_{i}"),
                "uuid": format!("u_{i}"),
                "cwd": "/tmp/test",
                "timestamp": d,
                "message": { "content": format!("prompt {i}") }
            });
            std::fs::write(&f, format!("{l}\n")).unwrap();
        }

        let paths = Paths { data_dir: dir.path().join("data"), state_dir: dir.path().join("state") };
        let mut config = AppConfig::default();
        config.capture.claude_code_path = claude_dir.display().to_string();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = stop.clone();

        let opts = ImportOpts { all: true, from: vec!["claude-code".into()], ..Default::default() };

        let mut recorded_phases = Vec::new();
        let r1 = run_with_progress(
            &paths,
            &config,
            opts.clone(),
            Some(stop.clone()),
            Some(|st: &ImportStatus| {
                recorded_phases.push(st.phase.clone());
                if st.imported >= 1 {
                    stop_clone.store(true, Ordering::SeqCst);
                }
            }),
        )
        .unwrap();

        assert!(r1.total_inserted >= 1 && r1.total_inserted < 5);
        let first_inserted = r1.total_inserted;

        // Reset stop flag and run again to verify idempotency
        stop.store(false, Ordering::SeqCst);
        let r2 = run_with_progress(&paths, &config, opts, Some(stop), None::<fn(&ImportStatus)>).unwrap();

        assert_eq!(r2.total_read, 5);
        assert_eq!(r2.total_already_present, first_inserted);
        assert_eq!(r2.total_inserted, 5 - first_inserted);
    }
}
