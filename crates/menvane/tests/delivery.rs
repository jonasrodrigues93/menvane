use menvane::{capture, config::AppConfig, delivery, paths::Paths, settings};
use menvane_adapters::identity;
use menvane_core::AgentEvent;
use menvane_store::Store;

/// Stored prompts of the fixture with the test's own settings.
fn loaded(paths: &Paths, config: &AppConfig) -> settings::Loaded {
    let mut loaded = settings::load(paths).unwrap();
    loaded.config = config.clone();
    loaded
}

fn fixture() -> (tempfile::TempDir, Paths, AppConfig) {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths {
        data_dir: temp.path().join("data"),
        config_dir: temp.path().join("config"),
        state_dir: temp.path().join("state"),
    };
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    settings::write_prompt(&paths, "delivery_episodes", "<menvane-episodes>\n{content}\n</menvane-episodes>").unwrap();
    (temp, paths, AppConfig::default())
}

fn add_episode(store: &Store, id: &str, project: &str, started_at_ms: i64, title: &str, summary: &str) {
    store
        .connection()
        .execute(
            "INSERT INTO turns(id, agent, session_id, project_id, machine, started_at_ms, ended_at_ms, end_reason) VALUES(?1, 'codex', 'sess', ?2, ?3, ?4, ?4, 'session_end')",
            rusqlite::params![id, project, capture::machine(), started_at_ms],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO episodes(id, turn_id, title, objective, summary, body) VALUES(?1, ?1, ?2, 'obj', ?3, 'body')",
            rusqlite::params![id, title, summary],
        )
        .unwrap();
}

fn git_project(temp: &std::path::Path, name: &str) -> (String, String) {
    let dir = temp.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(std::process::Command::new("git").args(["init", "-q"]).arg(&dir).status().unwrap().success());
    assert!(
        std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args([
                "-c",
                "user.name=menvane",
                "-c",
                "user.email=menvane@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m"
            ])
            .arg(format!("init {name}"))
            .status()
            .unwrap()
            .success()
    );
    let cwd = dir.to_str().unwrap().to_string();
    let project = identity::resolve(&cwd, &capture::machine()).unwrap().key;
    (cwd, project)
}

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

fn session_start(session_id: &str, cwd: Option<&str>) -> AgentEvent {
    AgentEvent::SessionStart {
        agent: "codex".into(),
        session_id: session_id.into(),
        cwd: cwd.map(Into::into),
        source: None,
    }
}

fn user_prompt(session_id: &str, cwd: Option<&str>) -> AgentEvent {
    AgentEvent::UserPrompt {
        agent: "codex".into(),
        session_id: session_id.into(),
        cwd: cwd.map(Into::into),
        text: "configure o router".into(),
    }
}

#[test]
fn c1_first_event_delivers_ten_newest_episodes_of_project() {
    let (temp, paths, config) = fixture();
    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let (cwd_p, proj_p) = git_project(temp.path(), "p");
    let (_, proj_q) = git_project(temp.path(), "q");
    for i in 1..=12 {
        let ts = 1_700_000_000_000 + i * 86_400_000;
        add_episode(&store, &format!("e-p-{i:02}"), &proj_p, ts, &format!("Episode P {i}"), &format!("Summary P {i}."));
    }
    for i in 1..=3 {
        let ts = 1_700_000_000_000 + i * 86_400_000;
        add_episode(&store, &format!("e-q-{i:02}"), &proj_q, ts, &format!("Episode Q {i}"), &format!("Summary Q {i}."));
    }

    let injected = delivery::inject(
        &paths,
        &loaded(&paths, &config),
        &unreachable_gateway(),
        &session_start("s-c1", Some(&cwd_p)),
    )
    .unwrap()
    .unwrap();

    assert_eq!(injected.matches("[e-").count(), 10);
    let mut expected = String::new();
    for i in (3..=12).rev() {
        let date = menvane_core::time::date_utc(1_700_000_000_000 + i * 86_400_000);
        expected.push_str(&format!("[e-p-{i:02}] Episode P {i} ({date})\nSummary P {i}.\n"));
    }
    assert!(injected.contains(&expected), "episodes not newest first in:\n{injected}");
    assert!(!injected.contains("e-q-"));
}

#[test]
fn c2_episode_index_limit_is_honoured_and_zero_rejected() {
    let (temp, paths, mut config) = fixture();
    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let (cwd, project) = git_project(temp.path(), "p");
    for i in 1..=5 {
        let ts = 1_700_000_000_000 + i * 86_400_000;
        add_episode(&store, &format!("e-p-{i:02}"), &project, ts, &format!("Title {i}"), &format!("Summary {i}."));
    }

    config.delivery.episode_index_limit = 3;
    let injected =
        delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c2", Some(&cwd)))
            .unwrap()
            .unwrap();
    assert_eq!(injected.matches("[e-").count(), 3);
    assert!(injected.contains("e-p-05") && injected.contains("e-p-04") && injected.contains("e-p-03"));

    config.delivery.episode_index_limit = 0;
    assert!(config.validate().is_err());
}

#[test]
fn c3_prompt_without_related_episodes_injects_nothing_and_the_index_is_not_repeated() {
    let (temp, paths, config) = fixture();
    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let (cwd, project) = git_project(temp.path(), "p");
    add_episode(&store, "e-p-01", &project, 1_700_000_000_000, "Title 1", "Summary 1.");

    let first =
        delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c3", Some(&cwd)))
            .unwrap()
            .unwrap();
    assert!(first.contains("e-p-01"));

    assert!(
        delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &user_prompt("s-c3", Some(&cwd)))
            .unwrap()
            .is_none()
    );
    assert!(
        delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c3", Some(&cwd)))
            .unwrap()
            .is_none()
    );
}

#[test]
fn c4_no_cwd_injects_nothing_and_a_project_without_episodes_gets_the_block_saying_so() {
    let (temp, paths, config) = fixture();
    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    add_episode(&store, "e-p-01", "/somewhere/else", 1_700_000_000_000, "Title 1", "Summary 1.");

    assert!(
        delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c4a", None))
            .unwrap()
            .is_none()
    );
    let plain = temp.path().join("not-a-repo");
    std::fs::create_dir_all(&plain).unwrap();
    let event = session_start("s-c4b", plain.to_str());
    let injected = delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &event).unwrap().unwrap();
    assert!(injected.contains("No episodes."));
    assert!(!injected.contains("Title 1"));
    assert_eq!(Store::open(&paths.data_dir.join("events.db")).unwrap().list_session_starts(10).unwrap().len(), 1);
}

#[test]
fn c5_non_git_cwd_injects_episodes_stored_for_that_directory() {
    let (temp, paths, config) = fixture();
    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let plain = temp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let cwd = plain.to_str().unwrap().to_string();
    let project = identity::resolve(&cwd, &capture::machine()).unwrap().key;
    assert_eq!(project, format!("cwd:{}:{}", capture::machine(), plain.canonicalize().unwrap().display()));
    add_episode(&store, "e-plain-01", &project, 1_700_000_000_000, "Plain title", "Plain summary.");

    let injected =
        delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c5", Some(&cwd)))
            .unwrap()
            .unwrap();
    assert!(injected.contains("[e-plain-01] Plain title"), "episode missing from:\n{injected}");
    assert!(injected.contains("Plain summary."));
}

#[test]
fn c6_tiny_budget_drops_whole_entries() {
    let (temp, paths, mut config) = fixture();
    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let (cwd, project) = git_project(temp.path(), "p");
    for i in 1..=5 {
        let ts = 1_700_000_000_000 + i * 86_400_000;
        add_episode(&store, &format!("e-p-{i:02}"), &project, ts, &format!("Title {i}"), &format!("Summary {i}."));
    }

    config.delivery.token_budget = 35;
    let injected =
        delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c6", Some(&cwd)))
            .unwrap()
            .unwrap();
    for i in 1..=5 {
        if injected.contains(&format!("e-p-{i:02}")) {
            assert!(injected.contains(&format!("Summary {i}.")), "id without summary in:\n{injected}");
        }
    }
}

#[test]
fn c7_default_template_names_episode_tools_and_wraps_the_block() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("../../prompts/delivery_episodes.md");
    let episodes = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("Erro lendo {}: {e}", path.display()));
    assert!(episodes.contains("<menvane-episodes>") && episodes.contains("</menvane-episodes>"));
    assert!(episodes.contains("{content}"));
    for tool in ["get_episode", "search_episodes"] {
        assert!(episodes.contains(tool), "template misses {tool}");
    }

    let temp = tempfile::tempdir().unwrap();
    let paths = Paths {
        data_dir: temp.path().join("data"),
        config_dir: temp.path().join("config"),
        state_dir: temp.path().join("state"),
    };
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    settings::write_prompt(&paths, "delivery_episodes", &episodes).unwrap();

    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let (cwd, project) = git_project(temp.path(), "proj");
    add_episode(&store, "e-1", &project, 1_700_000_000_000, "Ep 1", "Sum 1.");
    let config = AppConfig::default();

    let injected =
        delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c7", Some(&cwd)))
            .unwrap()
            .unwrap();
    assert!(injected.starts_with("<menvane-episodes>") && injected.trim_end().ends_with("</menvane-episodes>"));
    assert!(injected.contains("[e-1] Ep 1"));
}

#[test]
fn c10_session_start_injection_is_logged_with_its_raw_text() {
    let (temp, paths, config) = fixture();
    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let (cwd, project) = git_project(temp.path(), "p");
    add_episode(&store, "e-p-01", &project, 1_700_000_000_000, "Title 1", "Summary 1.");

    let injected =
        delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c10", Some(&cwd)))
            .unwrap()
            .unwrap();

    let logged = store.list_session_starts(10).unwrap();
    assert_eq!(logged.len(), 1);
    assert_eq!((logged[0].agent.as_str(), logged[0].session_id.as_str()), ("codex", "s-c10"));
    assert_eq!(logged[0].project_id.as_deref(), Some(project.as_str()));
    assert_eq!(logged[0].text, injected);
    assert!(logged[0].delivered_at_ms > 0);
}

#[test]
fn c11_only_the_first_session_start_of_a_session_is_logged() {
    let (temp, paths, config) = fixture();
    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let (cwd, project) = git_project(temp.path(), "p");
    add_episode(&store, "e-p-01", &project, 1_700_000_000_000, "Title 1", "Summary 1.");

    delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c11", Some(&cwd)))
        .unwrap();
    delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &user_prompt("s-c11", Some(&cwd)))
        .unwrap();
    delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c11", Some(&cwd)))
        .unwrap();

    assert_eq!(store.list_session_starts(10).unwrap().len(), 1);
}

#[test]
fn c12_nothing_is_logged_when_session_start_injects_nothing() {
    let (_temp, paths, config) = fixture();
    let store = Store::open(&paths.data_dir.join("events.db")).unwrap();

    assert!(
        delivery::inject(&paths, &loaded(&paths, &config), &unreachable_gateway(), &session_start("s-c12", None))
            .unwrap()
            .is_none()
    );
    assert!(store.list_session_starts(10).unwrap().is_empty());
}
