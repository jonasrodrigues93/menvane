use menvane::{config::AppConfig, paths::Paths, web};
use menvane_core::{Episode, EventKind, TranscriptEvent, Turn, TurnEnd};
use menvane_store::Store;
use serde_json::{Value, json};
use std::path::Path;

fn seed_test_data(data_dir: &Path) {
    std::fs::create_dir_all(data_dir).unwrap();
    let mut store = Store::open(&data_dir.join("events.db")).unwrap();
    let now = menvane_engine::now_ms();
    let events = [
        ("user", "ep-1", "sess-1", EventKind::UserInput, "Como publico no registry local?"),
        ("tool", "ep-1", "sess-1", EventKind::ToolCall, "docker build -t localhost:5000/app ."),
        ("fail", "ep-fail", "sess-0", EventKind::UserInput, "Suba o serviço no NAS"),
    ];
    store
        .append(
            &events
                .iter()
                .enumerate()
                .map(|(i, (key, _, session, kind, content))| TranscriptEvent {
                    source_key: (*key).into(),
                    agent: "claude-code".into(),
                    session_id: (*session).into(),
                    parent_session_id: None,
                    project_id: Some("proj-alpha".into()),
                    project_name: None,
                    cwd: None,
                    machine: "dev-vm".into(),
                    occurred_at_ms: now - 5_000 + i as i64,
                    kind: kind.clone(),
                    content: (*content).into(),
                    tool_call_id: None,
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
    store
        .replace_turns(&[
            Turn {
                id: "ep-1".into(),
                agent: "claude-code".into(),
                session_id: "sess-1".into(),
                project_id: Some("proj-alpha".into()),
                project_name: None,
                machine: "dev-vm".into(),
                started_at_ms: now - 5_000,
                ended_at_ms: now - 4_000,
                end: TurnEnd::NextInput,
                event_source_keys: vec!["user".into(), "tool".into()],
            },
            Turn {
                id: "ep-fail".into(),
                agent: "claude-code".into(),
                session_id: "sess-0".into(),
                project_id: Some("proj-alpha".into()),
                project_name: None,
                machine: "dev-vm".into(),
                started_at_ms: now - 5_000,
                ended_at_ms: now - 4_000,
                end: TurnEnd::NextInput,
                event_source_keys: vec!["fail".into()],
            },
        ])
        .unwrap();
    store.enqueue_turns("live", now).unwrap();
    store
        .save_episode(
            "ep-1",
            &Episode {
                title: "Publicar imagem no registry local".into(),
                objective: "Publicar imagem no registry local".into(),
                summary: "Imagem criada na porta 5000.".into(),
                body: "Detalhes do container".into(),
            },
        )
        .unwrap();
    store.fail_job_content("ep-fail", "episódio sem objetivo", now, 1, now).unwrap();
    store
        .record_session_start(
            "claude-code",
            "sess-1",
            now - 1000,
            Some(("/work/registry", "registry")),
            "<menvane-episodes>\n[ep-1] Publicar imagem no registry local (2026-10-18)\nImagem publicada.\n</menvane-episodes>",
        )
        .unwrap();
}

fn fixture() -> (tempfile::TempDir, web::ServerHandle, String) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    seed_test_data(&data_dir);
    let paths = Paths { data_dir, state_dir: dir.path().join("state"), config_dir: dir.path().join("config") };
    let mut config = AppConfig::default();
    config.ui.port = 0;
    let server = web::start(paths, config, None, None).unwrap();
    let url = format!("http://127.0.0.1:{}", server.port());
    (dir, server, url)
}

fn get(url: &str, path: &str) -> (u16, Value) {
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();
    let response = client.get(&format!("{url}{path}")).call().unwrap();
    let status = response.status().as_u16();
    (status, response.into_body().read_json().unwrap())
}

#[test]
fn episodes_dashboard_and_failed_jobs_follow_contract() {
    let (dir, mut server, url) = fixture();
    assert_eq!(get(&url, "/api/memories").0, 404);
    assert_eq!(get(&url, "/api/memories/memory-registry").0, 404);
    assert_eq!(get(&url, "/api/graph").0, 404);

    let episodes = get(&url, "/api/episodes").1;
    assert!(episodes["items"][0].get("memories").is_none());
    assert!(episodes["items"][0].get("tags").is_none());
    let episode = get(&url, "/api/episodes/ep-1").1;
    assert!(episode.get("memories").is_none());
    assert!(episode["episode"].get("tags").is_none());
    let turn = get(&url, "/api/turns/ep-1").1;
    assert!(turn.get("feedback").is_none());
    let activity = get(&url, "/api/activity").1;
    assert_eq!(activity.as_array().unwrap().len(), 1);
    assert_eq!(activity[0]["kind"], "session_start");
    assert_eq!(activity[0]["agent"], "claude-code");
    assert_eq!(activity[0]["session_id"], "sess-1");
    assert_eq!(activity[0]["project_id"], "/work/registry");
    assert_eq!(activity[0]["project_name"], "registry");
    assert_eq!(
        activity[0]["text"],
        "<menvane-episodes>\n[ep-1] Publicar imagem no registry local (2026-10-18)\nImagem publicada.\n</menvane-episodes>"
    );

    let dashboard = get(&url, "/api/dashboard").1;
    assert_eq!(dashboard["totals"]["turns"], 2);
    assert!(dashboard["totals"].get("memories").is_none());
    assert!(dashboard["totals"].get("drafts").is_none());
    assert!(dashboard["queues"].get("memory").is_none());
    assert_eq!(dashboard["queues"]["review"]["count"], 1);
    assert!(dashboard["queues"].get("reconciliation").is_none());
    let review = get(&url, "/api/review").1;
    assert_eq!(review["failed_jobs"].as_array().unwrap().len(), 1);
    assert!(review.get("queue").is_none() && review.get("heads").is_none());
    let client = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();
    for path in ["/api/review/apply", "/api/review/retrain"] {
        let response = client
            .post(&format!("{url}{path}"))
            .header("Content-Type", "application/json")
            .send_json(json!({"action": "archive"}))
            .unwrap();
        assert_eq!(response.status(), 404, "{path}");
    }
    let retry = client
        .post(&format!("{url}/api/review/job"))
        .header("Content-Type", "application/json")
        .send_json(json!({"turn_id": "ep-fail", "action": "retry"}))
        .unwrap();
    assert_eq!(retry.status(), 200);
    assert!(get(&url, "/api/review").1["failed_jobs"].as_array().unwrap().is_empty());
    let store = Store::open(&dir.path().join("data/events.db")).unwrap();
    store.connection().execute("UPDATE pipeline_jobs SET state='review' WHERE turn_id='ep-fail'", []).unwrap();
    drop(store);
    let discard = client
        .post(&format!("{url}/api/review/job"))
        .header("Content-Type", "application/json")
        .send_json(json!({"turn_id": "ep-fail", "action": "discard"}))
        .unwrap();
    assert_eq!(discard.status(), 200);
    assert!(get(&url, "/api/review").1["failed_jobs"].as_array().unwrap().is_empty());
    server.stop();
}

#[test]
fn ui_routes_and_labels_have_no_memory_screens() {
    let js = include_str!("../ui/app.js");
    let html = include_str!("../ui/index.html");
    assert!(html.contains("#/episodes") && html.contains("#/review"));
    assert!(!html.contains("#/graph"));
    for text in ["class EpisodeDetailPage", "class DashboardPage", "class ReviewPage", "Indexação"] {
        assert!(js.contains(text), "missing {text}");
    }
    for obsolete in ["class GraphView", "tagPills(", "/api/review/apply", "/api/review/retrain"] {
        assert!(!js.contains(obsolete), "obsolete UI reference: {obsolete}");
    }
}

#[test]
fn real_browser_visual_validation() {
    if std::process::Command::new("google-chrome").arg("--version").output().is_err() {
        return;
    }
    let (_dir, mut server, url) = fixture();
    let shots = Path::new("../../target/ui-screenshots");
    std::fs::create_dir_all(shots).unwrap();
    let screens = [
        ("episodes", "#/episodes", "Publicar imagem no registry local"),
        ("episode_detail", "#/episodes/ep-1", "Imagem criada na porta 5000."),
        ("sessions", "#/sessions", "Sessões"),
        ("activity", "#/activity", "Atividade"),
        ("review", "#/review", "Falhas de processamento"),
        ("dashboard", "#/dashboard", "Totais acumulados"),
        ("settings", "#/settings/delivery", "Índice de sessão"),
    ];
    for theme in ["light", "dark"] {
        for (name, hash, expected) in screens {
            let shot = shots.join(format!("{name}_{theme}.png"));
            let output = std::process::Command::new("google-chrome")
                .args([
                    "--headless=new",
                    "--no-sandbox",
                    "--disable-gpu",
                    "--virtual-time-budget=2500",
                    "--window-size=1280,800",
                    &format!("--screenshot={}", shot.display()),
                    "--dump-dom",
                    &format!("{url}/?theme={theme}{hash}"),
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "Chrome failed on {name}/{theme}");
            let dom = String::from_utf8_lossy(&output.stdout);
            assert!(dom.contains(expected), "missing {expected} on {name}/{theme}");
            assert!(shot.metadata().is_ok_and(|m| m.len() > 1000), "empty screenshot {name}/{theme}");
        }
    }
    server.stop();
}
