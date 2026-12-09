//! Episodes API: single id, review/paused episodes listed with their state,
//! and a 404 with a JSON body for a turn that has no episode.
use menvane::{config::AppConfig, paths::Paths, web};
use menvane_core::{Episode, EventKind, TranscriptEvent, Turn, TurnEnd};
use menvane_store::Store;
use serde_json::Value;

fn get(port: u16, path: &str) -> (u16, Value) {
    let agent = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();
    let mut response = agent.get(&format!("http://127.0.0.1:{port}{path}")).call().unwrap();
    (response.status().as_u16(), response.body_mut().read_json().unwrap_or(Value::Null))
}

#[test]
fn episodes_api_uses_fact_shape_lists_review_and_handles_turns_without_episode() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let mut store = Store::open(&data_dir.join("events.db")).unwrap();
    let ids = ["e-aaaaaa", "e-bbbbbb", "e-cccccc"];
    for (i, id) in ids.iter().enumerate() {
        store
            .append(&[TranscriptEvent {
                source_key: format!("k-{id}"),
                agent: "codex".into(),
                session_id: "s".into(),
                parent_session_id: None,
                project_id: None,
                project_name: None,
                cwd: None,
                machine: "m".into(),
                occurred_at_ms: 1_000 + i as i64,
                kind: EventKind::UserInput,
                content: "oi".into(),
                tool_call_id: None,
            }])
            .unwrap();
    }
    let turns: Vec<Turn> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| Turn {
            id: (*id).into(),
            agent: "codex".into(),
            session_id: "s".into(),
            project_id: None,
            project_name: None,
            machine: "m".into(),
            started_at_ms: 1_000 + i as i64,
            ended_at_ms: 1_001 + i as i64,
            end: TurnEnd::NextInput,
            event_source_keys: vec![format!("k-{id}")],
        })
        .collect();
    store.replace_turns(&turns).unwrap();
    for id in ["e-aaaaaa", "e-bbbbbb"] {
        store
            .save_episode(
                id,
                &Episode {
                    title: format!("Título {id}"),
                    objective: format!("Objetivo {id}"),
                    summary: "resumo".into(),
                    body: "corpo".into(),
                },
            )
            .unwrap();
    }
    store
        .connection()
        .execute_batch(
            "INSERT INTO pipeline_jobs(turn_id, stage, origin, state, updated_at_ms) VALUES ('e-bbbbbb','index','live','review',1);",
        )
        .unwrap();
    store
        .record_llm_call(
            "extract",
            "e-aaaaaa",
            1000,
            true,
            None,
            &serde_json::json!({
                "wall_ms": 1200,
                "prompt_tokens": 800,
                "completion_tokens": 150,
                "prompt_per_second": 250.0,
                "predicted_per_second": 50.0,
                "input_chars": 2000,
                "episode_chars": 350,
                "body_chars": 250,
            }),
        )
        .unwrap();
    drop(store);

    let paths = Paths { data_dir, state_dir: dir.path().join("state"), config_dir: dir.path().join("config") };
    let mut config = AppConfig::default();
    config.ui.port = 0;
    let mut server = web::start(paths, config, None, None).unwrap();
    let port = server.port();

    let (status, detail) = get(port, "/api/episodes/e-aaaaaa");
    assert_eq!(status, 200);
    let episode = detail["episode"].as_object().unwrap();
    assert_eq!(episode["title"], "Título e-aaaaaa");
    assert_eq!(episode.len(), 4);
    for field in ["title", "objective", "summary", "body"] {
        assert!(episode.contains_key(field), "detail must carry {field}");
    }
    assert!(episode.get("tags").is_none());
    assert_eq!(episode["body"], "corpo");
    assert_eq!(detail["id"], "e-aaaaaa");
    assert!(detail.get("short_id").is_none() && detail.get("turn_id").is_none());

    let (_, list) = get(port, "/api/episodes");
    assert_eq!(list["total"], 2, "{list}");
    let first = &list["items"][1];
    assert_eq!((first["id"].as_str(), first["title"].as_str()), (Some("e-aaaaaa"), Some("Título e-aaaaaa")));
    assert!(first.get("tags").is_none());
    assert!(first.get("body").is_none());
    let states: Vec<(&str, &Value)> =
        list["items"].as_array().unwrap().iter().map(|i| (i["id"].as_str().unwrap(), &i["job_state"])).collect();
    assert_eq!(states, vec![("e-bbbbbb", &Value::from("review")), ("e-aaaaaa", &Value::Null)]);
    let (_, filtered) = get(port, "/api/episodes?state=review");
    assert_eq!(filtered["total"], 1);
    let (status, _) = get(port, "/api/episodes?state=bogus");
    assert_eq!(status, 400);
    let (_, review_detail) = get(port, "/api/episodes/e-bbbbbb");
    assert_eq!(review_detail["job_state"], "review");
    assert_eq!(review_detail["job_stage"], "index");

    let (status, none) = get(port, "/api/episodes/e-cccccc");
    assert_eq!(status, 404);
    assert_eq!((none["has_turn"].as_bool(), none["session_id"].as_str()), (Some(true), Some("s")));
    assert_eq!(none["error"], "Este turno não tem episódio extraído");
    let (status, none) = get(port, "/api/episodes/e-zzzzzz");
    assert_eq!(status, 404);
    assert!(none.get("has_turn").is_none());

    let (status, metrics) = get(port, "/api/v1/metrics");
    assert_eq!(status, 200);
    assert_eq!(metrics["stages"].as_array().unwrap().len(), 1);
    let s0 = &metrics["stages"][0];
    assert_eq!(s0["stage"], "extract");
    assert_eq!(s0["calls"], 1);
    assert_eq!(s0["failures"], 0);
    assert_eq!(s0["wall_ms_mean"], 1200.0);
    assert_eq!(s0["wall_ms_p50"], 1200.0);
    assert_eq!(s0["wall_ms_p95"], 1200.0);
    assert_eq!(s0["prefill_tok_per_sec"], 250.0);
    assert_eq!(s0["decode_tok_per_sec"], 50.0);
    assert_eq!(s0["seconds_per_episode"], 1.2);
    assert_eq!(s0["input_chars_per_sec"], 2000.0 / 1.2);

    server.stop();
}
