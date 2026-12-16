use crate::{config::AppConfig, paths::Paths};
use anyhow::Result;
use menvane_adapters::transcript::{self, ReadConfig};
use menvane_core::{EventKind, TranscriptEvent};
use menvane_engine::turns;
use menvane_store::Store;
use regex::Regex;
use std::path::{Path, PathBuf};

fn expand(s: &str) -> PathBuf {
    if let Some(rest) = s.strip_prefix("~/") { menvane_adapters::home_dir().join(rest) } else { PathBuf::from(s) }
}
pub(crate) fn read_config(config: &AppConfig) -> ReadConfig {
    let c = &config.capture;
    ReadConfig {
        claude_code_path: expand(&c.claude_code_path),
        codex_path: expand(&c.codex_path),
        opencode_path: expand(&c.opencode_path),
        antigravity_path: expand(&c.antigravity_path),
        max_tool_output_chars: c.max_tool_output_chars,
        ignored_codex_subagent_kinds: c.ignored_codex_subagent_kinds.clone(),
    }
}
/// Opens the event store, re-keying turns that still carry a path-based project (`Store::migrate_project_keys`).
pub fn open_store(paths: &Paths) -> Result<Store> {
    let mut store = Store::open(&paths.db())?;
    store.migrate_project_keys(&|cwd, machine| {
        menvane_adapters::identity::resolve(cwd, machine).map(|project| (project.key, project.name))
    })?;
    Ok(store)
}
/// Replaces the directory read from the transcript with the workspace the session's hooks reported.
pub(crate) fn apply_hook_workspaces(store: &Store, events: &mut [TranscriptEvent]) -> Result<()> {
    let mut sessions = std::collections::HashMap::new();
    for event in events {
        let key = (event.agent.clone(), event.session_id.clone());
        if !sessions.contains_key(&key) {
            let cwd = store.session_workspace(&key.0, &key.1)?;
            let project = cwd.as_deref().and_then(|cwd| menvane_adapters::identity::resolve(cwd, &event.machine));
            sessions.insert(key.clone(), cwd.zip(project));
        }
        if let Some((cwd, project)) = &sessions[&key] {
            event.cwd = Some(cwd.clone());
            event.project_id = Some(project.key.clone());
            event.project_name = Some(project.name.clone());
        }
    }
    Ok(())
}
pub fn machine() -> String {
    std::fs::read_to_string("/etc/machine-id")
        .map(|s| s.trim().to_string())
        .or_else(|_| std::env::var("HOSTNAME").map_err(std::io::Error::other))
        .unwrap_or_else(|_| "unknown".into())
}
fn remove_blocks(mut s: String, markers: &[String]) -> String {
    for pair in markers.chunks_exact(2) {
        while let Some(start) = s.find(&pair[0]) {
            let end = s[start + pair[0].len()..]
                .find(&pair[1])
                .map(|n| start + pair[0].len() + n + pair[1].len())
                .unwrap_or(s.len());
            s.replace_range(start..end, "");
        }
        s = s.replace(&pair[1], "");
    }
    s
}
fn ignored(event: &TranscriptEvent, patterns: &[String]) -> bool {
    let Some(cwd) = &event.cwd else { return false };
    let mut all = patterns.to_vec();
    let ignore = Path::new(cwd).join(".menvaneignore");
    if let Ok(contents) = std::fs::read_to_string(ignore) {
        all.extend(
            contents.lines().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with('#')).map(str::to_string),
        );
    }
    let mut builder = globset::GlobSetBuilder::new();
    for pattern in all {
        if let Ok(glob) = globset::Glob::new(&pattern) {
            builder.add(glob);
        }
    }
    builder.build().is_ok_and(|set| set.is_match(cwd))
}
/// True when a prompt is not typed by the user (harness, subagent hand-back, notifications).
pub fn is_ignored_user_input(config: &AppConfig, text: &str) -> bool {
    let text = text.trim_start();
    config.capture.ignored_user_input_prefixes.iter().any(|prefix| text.starts_with(prefix.as_str()))
}
pub(crate) fn filter(mut event: TranscriptEvent, config: &AppConfig, redact: &[Regex]) -> Option<TranscriptEvent> {
    let c = &config.capture;
    let enabled = match event.kind {
        EventKind::UserInput => c.types.user_input,
        EventKind::Reasoning => c.types.reasoning,
        EventKind::Response => c.types.response,
        EventKind::ToolCall => c.types.tool_call,
        EventKind::ToolOutput => c.types.tool_output,
        EventKind::Compaction => c.types.compaction,
        EventKind::SubagentStart => c.types.subagent_start,
        EventKind::SessionEnd => c.types.session_end,
    };
    if !enabled
        || ignored(&event, &c.ignore_paths)
        || (event.kind == EventKind::UserInput && is_ignored_user_input(config, &event.content))
    {
        return None;
    }
    event.content = remove_blocks(event.content, &c.injection_markers);
    event.content = remove_blocks(event.content, &c.harness_markers);
    for marker in &c.standalone_markers {
        event.content = event.content.replace(marker, "");
    }
    for pattern in redact {
        event.content = pattern.replace_all(&event.content, "[REDACTED]").into_owned();
    }
    if event.content.trim().is_empty() { None } else { Some(event) }
}
pub fn import(paths: &Paths, config: &AppConfig, agents: &[&str]) -> Result<(usize, usize)> {
    let opts = crate::import::ImportOpts {
        all: true,
        from: agents.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    let report = crate::import::run(paths, config, opts)?;
    Ok((report.total_read, report.total_inserted))
}

pub(crate) fn rebuild_turns(store: &mut Store, config: &AppConfig) -> Result<usize> {
    let inactivity_ms = i64::try_from(config.turns.inactivity_secs.checked_mul(1000).unwrap())?;
    let turns = turns::segment(&store.events()?, inactivity_ms);
    store.replace_turns(&turns)?;
    Ok(turns.len())
}

pub fn reprocess_turns(paths: &Paths, config: &AppConfig) -> Result<usize> {
    std::fs::create_dir_all(&paths.data_dir)?;
    let mut store = open_store(paths)?;
    let count = rebuild_turns(&mut store, config)?;
    store.enqueue_turns("import", menvane_engine::now_ms())?;
    Ok(count)
}

pub fn live(paths: &Paths, config: &AppConfig, agents: &[&str], reader: &mut transcript::LiveReader) -> Result<usize> {
    live_with_session(paths, config, agents, None, reader)
}

pub fn live_with_session(
    paths: &Paths,
    config: &AppConfig,
    agents: &[&str],
    session_id: Option<&str>,
    reader: &mut transcript::LiveReader,
) -> Result<usize> {
    std::fs::create_dir_all(&paths.data_dir)?;
    let mut store = open_store(paths)?;
    if reader.is_empty() {
        if let Ok((files, opencode_time)) = store.load_live_cursors() {
            reader.load_cursors(files, opencode_time);
        }
    }
    let redact = config.capture.redact_patterns.iter().map(|s| Regex::new(s)).collect::<Result<Vec<_>, _>>()?;
    let machine = machine();
    let mut inserted = 0;
    for agent in agents {
        let mut events = reader.scan_session(agent, &read_config(config), &machine, session_id)?;
        apply_hook_workspaces(&store, &mut events)?;
        let filtered = events.into_iter().filter_map(|e| filter(e, config, &redact)).collect::<Vec<_>>();
        inserted += store.append(&filtered)?;
    }
    let (files, opencode_time) = reader.export_cursors();
    store.save_live_cursors(&files, opencode_time, menvane_engine::now_ms())?;
    if inserted > 0 {
        rebuild_turns(&mut store, config)?;
        store.enqueue_turns("live", menvane_engine::now_ms())?;
    }
    Ok(inserted)
}

pub fn session_end(paths: &Paths, config: &AppConfig, agent: &str, session_id: &str) -> Result<()> {
    if !config.capture.types.session_end {
        return Ok(());
    }
    std::fs::create_dir_all(&paths.data_dir)?;
    let mut store = open_store(paths)?;
    let event = TranscriptEvent {
        source_key: format!("{agent}:{session_id}:session_end"),
        agent: agent.to_string(),
        session_id: session_id.to_string(),
        parent_session_id: None,
        project_id: None,
        project_name: None,
        cwd: None,
        machine: machine(),
        occurred_at_ms: menvane_engine::now_ms(),
        kind: EventKind::SessionEnd,
        content: "session_end".into(),
        tool_call_id: None,
    };
    if store.append(&[event])? > 0 {
        rebuild_turns(&mut store, config)?;
        store.enqueue_turns("live", menvane_engine::now_ms())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use menvane_core::EventKind;
    fn fixture(agent: &str, content: &str) -> TranscriptEvent {
        TranscriptEvent {
            source_key: format!("{agent}:fixture"),
            agent: agent.into(),
            session_id: "fixture".into(),
            parent_session_id: None,
            project_id: None,
            project_name: None,
            cwd: None,
            machine: "test".into(),
            occurred_at_ms: 0,
            kind: EventKind::UserInput,
            content: content.into(),
            tool_call_id: None,
        }
    }
    fn redactors(config: &AppConfig) -> Vec<Regex> {
        config.capture.redact_patterns.iter().map(|s| Regex::new(s).unwrap()).collect()
    }
    #[test]
    fn filters_injection_and_secret() {
        let config = AppConfig::default();
        let out = filter(
            fixture("codex", "hello <menvane-episodes>private</menvane-episodes> password=abc"),
            &config,
            &redactors(&config),
        )
        .unwrap();
        assert!(!out.content.contains("private"));
        assert!(!out.content.contains("abc"));
    }

    #[test]
    fn filters_related_episodes_injected_per_prompt() {
        let config = AppConfig::default();
        let out = filter(
            fixture(
                "codex",
                "fix it <menvane-related-episodes>\n[e-1] old (2026-01-01)\nprivate\n</menvane-related-episodes> please",
            ),
            &config,
            &redactors(&config),
        )
        .unwrap();
        assert_eq!(out.content, "fix it  please");
    }

    #[test]
    fn synthetic_harness_fixtures_for_all_readers() {
        let config = AppConfig::default();
        let redact = redactors(&config);
        let blocks = [
            ("claude-code", "local-command-caveat"),
            ("claude-code", "local-command-stdout"),
            ("claude-code", "command-name"),
            ("claude-code", "command-message"),
            ("claude-code", "command-args"),
            ("claude-code", "task-notification"),
            ("claude-code", "system-reminder"),
            ("codex", "environment_context"),
            ("codex", "user_instructions"),
            ("codex", "INSTRUCTIONS"),
            ("opencode", "system-reminder"),
            ("antigravity", "ADDITIONAL_METADATA"),
        ];
        for (agent, tag) in blocks {
            let content = format!("before <{tag}>injected</{tag}> after");
            let out = filter(fixture(agent, &content), &config, &redact).unwrap();
            assert_eq!(out.content, "before  after", "{agent}: {tag}");
            let orphan = format!("before </{tag}> after");
            let out = filter(fixture(agent, &orphan), &config, &redact).unwrap();
            assert_eq!(out.content, "before  after", "orphan: {agent}: {tag}");
        }
        for agent in ["claude-code", "codex", "opencode", "antigravity"] {
            let out = filter(
                fixture(agent, "keep <menvane-episodes>private</menvane-episodes> [MENVANE] rest"),
                &config,
                &redact,
            )
            .unwrap();
            assert_eq!(out.content, "keep   rest");
        }
    }

    #[test]
    fn redacts_secrets_without_damaging_tags_or_words() {
        let config = AppConfig::default();
        let out = filter(
            fixture("claude-code", "<system-reminder>ready</system-reminder> system-reminder ask-word password=abc</ordinary> api_key: xyz sk-abc123"),
            &config,
            &redactors(&config),
        ).unwrap();
        assert_eq!(out.content, " system-reminder ask-word [REDACTED]</ordinary> [REDACTED] [REDACTED]");
        assert!(!out.content.contains("<sy[REDACTED]>"));
    }

    #[test]
    fn custom_config_controls_filter_rules() {
        let mut config = AppConfig::default();
        config.capture.harness_markers = vec!["<custom>".into(), "</custom>".into()];
        config.capture.injection_markers.clear();
        config.capture.standalone_markers = vec!["[CUSTOM]".into()];
        config.capture.redact_patterns.clear();
        let out = filter(
            fixture("codex", "<custom>injected</custom> [CUSTOM] <system-reminder>kept</system-reminder>"),
            &config,
            &[],
        )
        .unwrap();
        assert_eq!(out.content, "  <system-reminder>kept</system-reminder>");
    }

    #[test]
    fn ignores_configured_harness_input_before_it_can_open_a_turn() {
        let mut config = AppConfig::default();
        assert!(
            filter(
                fixture("codex", "# AGENTS.md instructions\n<INSTRUCTIONS>...</INSTRUCTIONS>"),
                &config,
                &redactors(&config)
            )
            .is_none()
        );
        config.capture.ignored_user_input_prefixes.clear();
        assert!(
            filter(fixture("codex", "# AGENTS.md instructions\nreal text"), &config, &redactors(&config)).is_some()
        );
    }

    #[test]
    fn default_markers_drop_hand_backs_and_notifications() {
        let config = AppConfig::default();
        for text in [
            "[Subagent hand-back] report",
            "  \n<agent-message from=\"a\">x</agent-message>",
            "<task-notification>x</task-notification>",
            "[SYSTEM NOTIFICATION] x",
            "<cross-session-message from=\"a\">x</cross-session-message>",
        ] {
            assert!(filter(fixture("claude-code", text), &config, &redactors(&config)).is_none(), "{text}");
        }
        assert!(filter(fixture("claude-code", "please fix the build"), &config, &redactors(&config)).is_some());
    }
}
