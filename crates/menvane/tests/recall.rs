use anyhow::{Result, bail};
use menvane::{capture, config::AppConfig, delivery, paths::Paths, protocol::Request, search, settings};
use menvane_adapters::identity;
use menvane_core::{AgentEvent, Episode};
use menvane_gateway::{Gateway, ModelConfig, Prefixes, Transport, Vector};
use menvane_store::Store;
use serde_json::{Value, json};
use std::sync::Arc;

/// Answers every embedding request with the same query vector, or fails when asked to.
struct Embedder {
    fail: bool,
}

impl Transport for Embedder {
    fn post(&self, _: &ModelConfig, _: &str, _: Value) -> Result<Value> {
        if self.fail {
            bail!("servidor de embeddings indisponível");
        }
        Ok(json!({"data":[{"embedding":[1.0, 0.0, 0.0]}]}))
    }
}

fn gateway(fail: bool) -> Gateway {
    let config = ModelConfig { base_url: "http://fake".into(), model: "fake".into(), retries: 0, ..Default::default() };
    Gateway::with_transport(config.clone(), config, Prefixes::default(), Arc::new(Embedder { fail })).unwrap()
}

/// Unit vector whose cosine with the query `[1, 0, 0]` is `cos`.
fn at(cos: f32) -> Vector {
    Vector {
        values: vec![cos, (1.0 - cos * cos).sqrt(), 0.0],
        model: "fake".into(),
        prefix: String::new(),
        dimension: 3,
    }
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

fn loaded(paths: &Paths, config: &AppConfig) -> settings::Loaded {
    let mut loaded = settings::load(paths).unwrap();
    loaded.config = config.clone();
    loaded
}

struct Ep<'a> {
    id: &'a str,
    session: &'a str,
    project: Option<&'a str>,
    project_name: Option<&'a str>,
    machine: String,
    cos: f32,
    body: &'a str,
}

fn add(store: &mut Store, ep: &Ep) {
    store
        .connection()
        .execute(
            "INSERT INTO turns(id, agent, session_id, project_id, project_name, machine, started_at_ms, ended_at_ms, end_reason) VALUES(?1, 'codex', ?2, ?3, ?4, ?5, 1700000000000, 1700000000000, 'session_end')",
            rusqlite::params![ep.id, ep.session, ep.project, ep.project_name, ep.machine],
        )
        .unwrap();
    let episode = Episode {
        title: format!("Title {}", ep.id),
        objective: "Objective".into(),
        summary: format!("Summary of {}.", ep.id),
        body: ep.body.into(),
    };
    store.save_episode(ep.id, &episode).unwrap();
    store.save_index(ep.id, &at(ep.cos), &[at(ep.cos)], &episode).unwrap();
}

fn plain<'a>(id: &'a str, cos: f32, body: &'a str) -> Ep<'a> {
    Ep { id, session: "old", project: None, project_name: None, machine: capture::machine(), cos, body }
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

fn prompt(session_id: &str, text: &str) -> AgentEvent {
    AgentEvent::UserPrompt { agent: "codex".into(), session_id: session_id.into(), cwd: None, text: text.into() }
}

fn session_start(session_id: &str, cwd: &str) -> AgentEvent {
    AgentEvent::SessionStart {
        agent: "codex".into(),
        session_id: session_id.into(),
        cwd: Some(cwd.into()),
        source: None,
    }
}

fn line_starting_with<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.lines().find(|line| line.starts_with(prefix)).unwrap_or_else(|| panic!("no {prefix} in:\n{text}"))
}

#[test]
fn related_episodes_below_the_threshold_are_not_injected() {
    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    add(&mut store, &plain("e-close", 0.9, "alpha"));
    add(&mut store, &plain("e-far", 0.5, "alpha beta"));

    let block = delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p1", "alpha beta"))
        .unwrap()
        .unwrap();
    assert!(block.contains("[e-close] Title e-close"), "{block}");
    assert!(!block.contains("e-far"), "a lexical match alone must not inject:\n{block}");

    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    add(&mut store, &plain("e-far", 0.5, "alpha beta"));
    let none =
        delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p2", "alpha beta")).unwrap();
    assert!(none.is_none(), "{none:?}");
}

#[test]
fn related_injection_can_be_turned_off_without_touching_the_session_start() {
    let (temp, paths, mut config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    add(&mut store, &plain("e-close", 0.9, "alpha"));
    config.delivery.related_enabled = false;

    let off = delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p-off", "alpha")).unwrap();
    assert!(off.is_none(), "{off:?}");
    assert!(logged(&store, "p-off").is_empty());

    let (cwd, _) = git_project(temp.path(), "proj");
    let start =
        delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &session_start("p-off", &cwd)).unwrap();
    assert!(start.is_some());
}

#[test]
fn related_block_is_wrapped_in_its_tag_and_lists_at_most_the_limit() {
    let (_temp, paths, mut config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    for (i, cos) in [0.95, 0.94, 0.93, 0.92, 0.91].into_iter().enumerate() {
        add(&mut store, &plain(&format!("e-{i}"), cos, "alpha"));
    }
    config.delivery.related_limit = 3;

    let block =
        delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p1", "alpha")).unwrap().unwrap();
    assert!(block.starts_with("<menvane-related-episodes>\n"), "{block}");
    assert!(block.trim_end().ends_with("</menvane-related-episodes>"), "{block}");
    assert_eq!(block.matches("[e-").count(), 3, "{block}");
    let (first, second, third) = (block.find("[e-0]"), block.find("[e-1]"), block.find("[e-2]"));
    assert!(first < second && second < third, "best first:\n{block}");
}

#[test]
fn an_episode_is_never_injected_twice_in_a_session() {
    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    add(&mut store, &plain("e-1", 0.9, "alpha"));

    let first = delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p3", "alpha")).unwrap();
    assert!(first.unwrap().contains("[e-1]"));
    let again = delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p3", "alpha")).unwrap();
    assert!(again.is_none(), "{again:?}");
    let other_session =
        delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p4", "alpha")).unwrap();
    assert!(other_session.unwrap().contains("[e-1]"));

    let rows = store.delivered_episodes("codex", "p3").unwrap();
    assert_eq!(rows.len(), 1);
}

#[test]
fn an_episode_of_the_session_start_index_is_not_injected_again() {
    let (temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let (cwd, project) = git_project(temp.path(), "proj");
    add(&mut store, &Ep { project: Some(&project), project_name: Some("proj"), ..plain("e-index", 0.9, "alpha") });

    let index = delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &session_start("s4", &cwd))
        .unwrap()
        .unwrap();
    assert!(index.contains("[e-index]"));
    add(&mut store, &Ep { project: Some(&project), project_name: Some("proj"), ..plain("e-new", 0.95, "alpha") });

    let block =
        delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("s4", "alpha")).unwrap().unwrap();
    assert!(!block.contains("[e-index]") && block.contains("[e-new]"), "{block}");
}

#[test]
fn episodes_of_the_same_session_are_never_candidates() {
    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    add(&mut store, &Ep { session: "s5", ..plain("e-same", 0.99, "alpha") });
    add(&mut store, &plain("e-other", 0.9, "alpha"));

    let block =
        delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("s5", "alpha")).unwrap().unwrap();
    assert!(!block.contains("e-same") && block.contains("[e-other]"), "{block}");
}

#[test]
fn entry_shows_the_host_only_when_it_differs_and_omits_a_missing_project() {
    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    add(&mut store, &plain("e-here", 0.9, "alpha"));
    add(
        &mut store,
        &Ep {
            machine: "abcdef0123456789".into(),
            project_name: Some("proj-x"),
            project: Some("git:x"),
            ..plain("e-there", 0.88, "alpha")
        },
    );

    let block =
        delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p6", "alpha")).unwrap().unwrap();
    let date = menvane_core::time::date_utc(1_700_000_000_000);
    assert_eq!(line_starting_with(&block, "[e-here]"), format!("[e-here] Title e-here ({date})"), "{block}");
    assert_eq!(
        line_starting_with(&block, "[e-there]"),
        format!("[e-there] Title e-there ({date} · proj-x · abcdef01)"),
        "{block}"
    );
    assert!(block.contains("\nSummary of e-there.\n"), "{block}");
}

#[test]
fn injected_prompt_rows_are_logged_with_their_components() {
    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    add(&mut store, &plain("e-1", 0.9, "alpha"));

    delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p7", "alpha beta")).unwrap();
    let row: (String, String, i64, Option<String>) = store
        .connection()
        .query_row("SELECT channel, prompt, injected, components FROM deliveries WHERE session_id='p7'", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap();
    assert_eq!(row.0, "prompt");
    assert_eq!(row.1, "alpha beta");
    assert_eq!(row.2, 1);
    let components: Value = serde_json::from_str(row.3.as_deref().unwrap()).unwrap();
    assert!((components["best_cosine"].as_f64().unwrap() - 0.9).abs() < 1e-6, "{components}");
    assert_eq!(components["vector_rank"], 1);
}

#[test]
fn session_start_entries_use_the_unified_format_and_are_logged_as_start_rows() {
    let (temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    let (cwd, project) = git_project(temp.path(), "proj");
    add(&mut store, &Ep { project: Some(&project), project_name: Some("owner/repo"), ..plain("e-p-01", 0.9, "alpha") });

    let index = delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &session_start("s8", &cwd))
        .unwrap()
        .unwrap();
    let date = menvane_core::time::date_utc(1_700_000_000_000);
    assert_eq!(
        line_starting_with(&index, "[e-p-01]"),
        format!("[e-p-01] Title e-p-01 ({date} · owner/repo)"),
        "{index}"
    );
    assert_eq!(store.delivered_episodes("codex", "s8").unwrap().len(), 1);
    let row: (String, i64, Option<String>, String) = store
        .connection()
        .query_row("SELECT channel, injected, components, episode_id FROM deliveries WHERE session_id='s8'", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap();
    assert_eq!(row, ("start".to_string(), 1, None, "e-p-01".to_string()));
}

#[test]
fn embedding_failure_injects_nothing_and_logs_nothing() {
    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    add(&mut store, &plain("e-1", 0.9, "alpha"));

    let injected = delivery::inject(&paths, &loaded(&paths, &config), &gateway(true), &prompt("p9", "alpha"));
    assert!(injected.unwrap().is_none());
    assert!(store.delivered_episodes("codex", "p9").unwrap().is_empty());
}

#[test]
fn search_returns_results_below_the_threshold_with_their_cosine() {
    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    add(&mut store, &plain("e-low", 0.5, "unrelated"));

    let result = search::run(
        &paths,
        &config,
        &gateway(false),
        &Request::Search { kind: "episodes".into(), query: "anything".into(), limit: None },
    )
    .unwrap();
    let hits = result["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], "e-low");
    let text = result["text"].as_str().unwrap();
    assert!(text.starts_with("[e-low] Title e-low ("), "{text}");
    assert!(text.contains("· 0.50\nSummary of e-low."), "{text}");
}

/// `(episode id, injected, gate, left_out)` of the rows logged for a session, from the components JSON.
fn logged(store: &Store, session: &str) -> Vec<(String, bool, Option<bool>, Option<String>)> {
    let mut stmt = store
        .connection()
        .prepare("SELECT episode_id, injected, components FROM deliveries WHERE session_id=?1 ORDER BY id")
        .unwrap();
    stmt.query_map([session], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?)))
        .unwrap()
        .map(|row| {
            let (id, injected, components) = row.unwrap();
            let components: Value = serde_json::from_str(components.as_deref().unwrap()).unwrap();
            (id, injected == 1, components["gate"].as_bool(), components["left_out"].as_str().map(str::to_string))
        })
        .collect()
}

#[test]
fn every_candidate_of_a_prompt_is_logged_with_its_components_and_why_it_was_left_out() {
    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    for (i, cos) in [0.95, 0.94, 0.93, 0.92].into_iter().enumerate() {
        add(&mut store, &plain(&format!("e-{i}"), cos, "alpha"));
    }
    add(&mut store, &plain("e-far", 0.5, "alpha"));

    let block =
        delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p10", "alpha")).unwrap().unwrap();
    assert_eq!(block.matches("[e-").count(), 3, "{block}");

    let rows = logged(&store, "p10");
    assert_eq!(rows.len(), 5, "{rows:?}");
    let by_id = |id: &str| rows.iter().find(|row| row.0 == id).unwrap_or_else(|| panic!("{id} not logged")).clone();
    assert_eq!(by_id("e-0"), ("e-0".into(), true, Some(true), None));
    assert_eq!(by_id("e-2"), ("e-2".into(), true, Some(true), None));
    assert_eq!(by_id("e-3"), ("e-3".into(), false, Some(true), Some("over_limit".into())));
    assert_eq!(by_id("e-far"), ("e-far".into(), false, Some(false), Some("below_gate".into())));

    let components: Value = store
        .connection()
        .query_row("SELECT components FROM deliveries WHERE session_id='p10' AND episode_id='e-far'", [], |r| {
            r.get::<_, String>(0).map(|s| serde_json::from_str(&s).unwrap())
        })
        .unwrap();
    for key in ["best_cosine", "bm25", "rrf", "project_boost", "host_boost", "score"] {
        assert!(components[key].is_f64(), "{key} missing in {components}");
    }
    assert!(components.get("bm25_rank").is_some() && components.get("vector_rank").is_some(), "{components}");
}

#[test]
fn only_the_best_candidates_and_the_injected_ones_are_logged() {
    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    for i in 0..14 {
        add(&mut store, &plain(&format!("e-{i:02}"), 0.5 - i as f32 * 0.01, "alpha"));
    }

    let none = delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p12", "alpha")).unwrap();
    assert!(none.is_none(), "nothing passes the gate");
    assert_eq!(logged(&store, "p12").len(), 10, "14 candidates, 10 logged");
}

#[test]
fn a_left_out_candidate_is_not_counted_as_delivered() {
    let (_temp, paths, config) = fixture();
    let mut store = Store::open(&paths.data_dir.join("events.db")).unwrap();
    for (i, cos) in [0.95, 0.94, 0.93, 0.92].into_iter().enumerate() {
        add(&mut store, &plain(&format!("e-{i}"), cos, "alpha"));
    }

    let first =
        delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p11", "alpha")).unwrap().unwrap();
    assert!(!first.contains("[e-3]"), "{first}");
    assert!(!store.delivered_episodes("codex", "p11").unwrap().contains("e-3"));

    let second =
        delivery::inject(&paths, &loaded(&paths, &config), &gateway(false), &prompt("p11", "alpha")).unwrap().unwrap();
    assert!(second.contains("[e-3]") && !second.contains("[e-0]"), "{second}");
    assert_eq!(store.delivered_episodes("codex", "p11").unwrap().len(), 4);
}
