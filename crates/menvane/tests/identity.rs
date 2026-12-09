use menvane::{capture, config::AppConfig, delivery, paths::Paths, settings};
use menvane_adapters::identity;
use menvane_core::{AgentEvent, EventKind, TranscriptEvent, Turn, TurnEnd};
use menvane_store::Store;

fn fixture() -> (tempfile::TempDir, Paths) {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths {
        data_dir: temp.path().join("data"),
        config_dir: temp.path().join("config"),
        state_dir: temp.path().join("state"),
    };
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    settings::write_prompt(&paths, "delivery_episodes", "<menvane-episodes>\n{content}\n</menvane-episodes>").unwrap();
    (temp, paths)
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

fn loaded(paths: &Paths) -> settings::Loaded {
    let mut loaded = settings::load(paths).unwrap();
    loaded.config = AppConfig::default();
    loaded
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=menvane", "-c", "user.email=menvane@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

fn episode(store: &Store, id: &str, project: &str, project_name: &str, started_at_ms: i64) {
    store
        .connection()
        .execute(
            "INSERT INTO turns(id, agent, session_id, project_id, project_name, machine, started_at_ms, ended_at_ms, end_reason)
             VALUES(?1, 'codex', ?1, ?2, ?3, 'm', ?4, ?4, 'session_end')",
            rusqlite::params![id, project, project_name, started_at_ms],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO episodes(id, turn_id, title, objective, summary, body) VALUES(?1, ?1, ?2, 'obj', ?3, 'body')",
            rusqlite::params![id, format!("Title {id}"), format!("Summary {id}.")],
        )
        .unwrap();
}

fn session_start(session_id: &str, cwd: &std::path::Path) -> AgentEvent {
    AgentEvent::SessionStart {
        agent: "codex".into(),
        session_id: session_id.into(),
        cwd: Some(cwd.to_str().unwrap().into()),
        source: None,
    }
}

#[test]
fn session_start_in_a_plain_folder_lists_only_that_host_and_folder() {
    let (temp, paths) = fixture();
    let store = Store::open(&paths.db()).unwrap();
    let notes = temp.path().join("notes");
    let other = temp.path().join("other");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let here = identity::resolve(notes.to_str().unwrap(), &capture::machine()).unwrap();
    let elsewhere = identity::resolve(other.to_str().unwrap(), &capture::machine()).unwrap();
    let other_host = format!("cwd:other-machine:{}", notes.canonicalize().unwrap().display());
    episode(&store, "e-here", &here.key, &here.name, 1_700_000_000_000);
    episode(&store, "e-other-folder", &elsewhere.key, &elsewhere.name, 1_700_000_100_000);
    episode(&store, "e-other-host", &other_host, "notes", 1_700_000_200_000);

    let injected = delivery::inject(&paths, &loaded(&paths), &unreachable_gateway(), &session_start("s-plain", &notes))
        .unwrap()
        .unwrap();

    assert!(injected.contains("[e-here]"), "missing episode in:\n{injected}");
    assert!(!injected.contains("e-other-folder") && !injected.contains("e-other-host"), "{injected}");
}

#[test]
fn session_start_in_a_repo_lists_its_episodes_from_any_folder() {
    let (temp, paths) = fixture();
    let store = Store::open(&paths.db()).unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    assert!(std::process::Command::new("git").arg("init").arg("-q").arg(&repo).status().unwrap().success());
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let worktree = temp.path().join("worktree");
    git(&repo, &["worktree", "add", "-q", "-b", "feature", worktree.to_str().unwrap()]);
    let project = identity::resolve(repo.to_str().unwrap(), &capture::machine()).unwrap();
    let plain = temp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let unrelated = identity::resolve(plain.to_str().unwrap(), &capture::machine()).unwrap();
    episode(&store, "e-repo", &project.key, &project.name, 1_700_000_000_000);
    episode(&store, "e-unrelated", &unrelated.key, &unrelated.name, 1_700_000_100_000);

    for (session, cwd) in [("s-subfolder", repo.join("src")), ("s-worktree", worktree)] {
        let injected = delivery::inject(&paths, &loaded(&paths), &unreachable_gateway(), &session_start(session, &cwd))
            .unwrap()
            .unwrap();
        assert!(injected.contains("[e-repo]"), "{session} misses the repo episode:\n{injected}");
        assert!(!injected.contains("e-unrelated"), "{session} lists another project:\n{injected}");
    }
}

#[test]
fn old_path_keys_are_migrated_on_open_and_then_listed() {
    let (temp, paths) = fixture();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    assert!(std::process::Command::new("git").arg("init").arg("-q").arg(&repo).status().unwrap().success());
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let project = identity::resolve(repo.to_str().unwrap(), &capture::machine()).unwrap();

    let old_key = repo.display().to_string();
    let event = TranscriptEvent {
        source_key: "codex:s-old:1".into(),
        agent: "codex".into(),
        session_id: "s-old".into(),
        parent_session_id: None,
        project_id: Some(old_key.clone()),
        project_name: None,
        cwd: Some(repo.join("src").display().to_string()),
        machine: capture::machine(),
        occurred_at_ms: 1_700_000_000_000,
        kind: EventKind::UserInput,
        content: "old prompt".into(),
        tool_call_id: None,
    };
    {
        let mut store = Store::open(&paths.db()).unwrap();
        store.append(std::slice::from_ref(&event)).unwrap();
        store
            .replace_turns(&[Turn {
                id: "e-old".into(),
                agent: "codex".into(),
                session_id: "s-old".into(),
                project_id: Some(old_key.clone()),
                project_name: None,
                machine: capture::machine(),
                started_at_ms: 1_700_000_000_000,
                ended_at_ms: 1_700_000_000_000,
                end: TurnEnd::Inactivity,
                event_source_keys: vec![event.source_key.clone()],
            }])
            .unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO episodes(id, turn_id, title, objective, summary, body) VALUES('e-old', 'e-old', 'Old title', 'obj', 'Old summary.', 'body')",
                [],
            )
            .unwrap();
    }

    let store = capture::open_store(&paths).unwrap();
    let turn = store.turn_header("e-old").unwrap().unwrap();
    assert_eq!(turn.project_id.as_deref(), Some(project.key.as_str()));
    assert_eq!(turn.project_name.as_deref(), Some(project.name.as_str()));
    drop(store);

    let injected = delivery::inject(&paths, &loaded(&paths), &unreachable_gateway(), &session_start("s-new", &repo))
        .unwrap()
        .unwrap();
    assert!(injected.contains("[e-old] Old title"), "migrated episode missing from:\n{injected}");
}
