use menvane::{config::AppConfig, delivery, paths::Paths, settings::Loaded};
use menvane_core::AgentEvent;

/// Gateway whose embeddings endpoint refuses connections: prompts inject nothing through it.
fn unreachable_gateway() -> menvane_gateway::Gateway {
    let config = menvane_gateway::ModelConfig {
        base_url: "http://127.0.0.1:9".into(),
        model: "fake".into(),
        retries: 0,
        timeout_ms: 500,
        ..Default::default()
    };
    menvane_gateway::Gateway::new(config.clone(), config, menvane_gateway::Prefixes::default()).unwrap()
}

fn event(text: &str) -> AgentEvent {
    AgentEvent::UserPrompt { agent: "codex".into(), session_id: "s".into(), cwd: None, text: text.into() }
}

#[test]
fn prompts_never_inject_including_ignored_input() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        data_dir: dir.path().join("data"),
        config_dir: dir.path().join("config"),
        state_dir: dir.path().join("state"),
    };
    let loaded = Loaded::from_config(AppConfig::default());
    for text in [
        "[Subagent hand-back] done",
        "<task-notification>finished</task-notification>",
        "# AGENTS.md instructions for /work",
        "configure o router",
    ] {
        assert!(delivery::inject(&paths, &loaded, &unreachable_gateway(), &event(text)).unwrap().is_none());
    }
}
