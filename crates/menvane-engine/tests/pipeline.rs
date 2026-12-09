use anyhow::{Result, bail};
use menvane_core::{EventKind, TranscriptEvent, Turn, TurnEnd};
use menvane_engine::pipeline::{self, PipelineConfig};
use menvane_gateway::{Gateway, ModelConfig, Prefixes, Transport};
use menvane_store::Store;
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

struct Fake {
    online: AtomicBool,
    /// Whether `GET /models` answers with the model listed.
    healthy: AtomicBool,
    invalid: AtomicBool,
    calls: AtomicUsize,
    last_input: Mutex<String>,
    chain_decisions: Mutex<Vec<bool>>,
    chain_inputs: Mutex<Vec<String>>,
    /// Inputs of every embedding call, in order.
    embedded: Mutex<Vec<String>>,
    /// Body of the episode the extraction returns.
    body: Mutex<String>,
}
impl Fake {
    fn new(online: bool, invalid: bool) -> Arc<Self> {
        Arc::new(Self {
            online: AtomicBool::new(online),
            healthy: AtomicBool::new(false),
            invalid: AtomicBool::new(invalid),
            calls: AtomicUsize::new(0),
            last_input: Mutex::new(String::new()),
            chain_decisions: Mutex::new(Vec::new()),
            chain_inputs: Mutex::new(Vec::new()),
            embedded: Mutex::new(Vec::new()),
            body: Mutex::new("body narrative\n".into()),
        })
    }
}
impl Transport for Fake {
    fn get(&self, _config: &ModelConfig, _path: &str) -> Result<Value> {
        if self.healthy.load(Ordering::Relaxed) {
            Ok(json!({"data":[{"id":"fake"}]}))
        } else {
            bail!("connection refused")
        }
    }
    fn post(&self, _config: &ModelConfig, path: &str, body: Value) -> Result<Value> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if !self.online.load(Ordering::Relaxed) {
            bail!("offline")
        }
        if path == "embeddings" {
            self.embedded.lock().unwrap().push(body["input"].as_str().unwrap_or_default().to_string());
            return Ok(json!({"data":[{"embedding":[0.1,0.2]}]}));
        }
        let input = body["messages"][1]["content"].as_str().unwrap_or_default().to_string();
        if body["response_format"]["json_schema"]["name"] == "chain_decision" {
            self.chain_inputs.lock().unwrap().push(input);
            let continuation = self.chain_decisions.lock().unwrap().remove(0);
            return Ok(
                json!({"choices":[{"message":{"content":json!({"continuation":continuation,"reason":"mesma tarefa"}).to_string()}}]}),
            );
        }
        *self.last_input.lock().unwrap() = input;
        let content = if self.invalid.load(Ordering::Relaxed) {
            "invalid frontmatter".to_string()
        } else {
            format!(
                "---\ntitle: build\nobjective: build\nsummary: build narrative summary\n---\n{}",
                self.body.lock().unwrap()
            )
        };
        Ok(json!({"choices":[{"message":{"content":content}}]}))
    }
}
fn setup(db: &Path) {
    let mut store = Store::open(db).unwrap();
    let events = [
        ("u", EventKind::UserInput, None),
        ("call", EventKind::ToolCall, Some("1")),
        ("out", EventKind::ToolOutput, Some("1")),
    ]
    .into_iter()
    .map(|(key, kind, call)| TranscriptEvent {
        source_key: key.into(),
        agent: "a".into(),
        session_id: "s".into(),
        parent_session_id: None,
        project_id: None,
        project_name: None,
        cwd: None,
        machine: "m".into(),
        occurred_at_ms: 1,
        kind,
        content: key.into(),
        tool_call_id: call.map(str::to_string),
    })
    .collect::<Vec<_>>();
    store.append(&events).unwrap();
    store
        .replace_turns(&[Turn {
            id: "u".into(),
            agent: "a".into(),
            session_id: "s".into(),
            project_id: None,
            project_name: None,
            machine: "m".into(),
            started_at_ms: 1,
            ended_at_ms: 2,
            end: TurnEnd::SessionEnd,
            event_source_keys: events.iter().map(|e| e.source_key.clone()).collect(),
        }])
        .unwrap();
    store.enqueue_turns("import", 3).unwrap();
    let turn = store.turn_header("u").unwrap().unwrap();
    store.save_chain(&turn, false, "first turn", 3).unwrap();
}
fn gateway(fake: Arc<Fake>) -> Gateway {
    let config = ModelConfig { base_url: "http://fake".into(), model: "fake".into(), retries: 0, ..Default::default() };
    Gateway::with_transport(config.clone(), config, Prefixes::default(), fake).unwrap()
}
fn config() -> PipelineConfig {
    PipelineConfig {
        max_input_chars: 10000,
        prompt: "extract".into(),
        chain_prompt: "chain".into(),
        retry_interval_ms: 0,
        max_attempts: 5,
        max_infra_attempts: 12,
        tool_output_cap_chars: 4000,
        section_max_chars: 2000,
    }
}
#[test]
fn offline_pauses_then_resumes_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let fake = Fake::new(false, false);
    let gw = gateway(fake.clone());
    assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    drop(gw);
    let gw = gateway(fake.clone());
    fake.online.store(true, Ordering::Relaxed);
    for _ in 0..2 {
        assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    }
    assert!(Store::open(&db).unwrap().episode("u").unwrap().is_some());
    assert_eq!(index_tasks(&db).len(), 2, "objective and one section");
    assert!(!pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
}
#[test]
fn invalid_json_is_not_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let fake = Fake::new(true, true);
    let gw = gateway(fake);
    assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    assert!(Store::open(&db).unwrap().episode("u").unwrap().is_none());
}

fn infra_state(db: &Path) -> (String, i64, i64) {
    Store::open(db)
        .unwrap()
        .connection()
        .query_row("SELECT state,attempts,infra_attempts FROM pipeline_jobs WHERE turn_id='u'", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap()
}

fn job_state(db: &Path) -> (String, i64) {
    Store::open(db)
        .unwrap()
        .connection()
        .query_row("SELECT state,attempts FROM pipeline_jobs WHERE turn_id='u'", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
}

#[test]
fn infrastructure_failures_never_consume_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let gw = gateway(Fake::new(false, false));
    for _ in 0..10 {
        assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
        assert_eq!(job_state(&db), ("paused".to_string(), 0));
        assert_eq!(infra_state(&db).2, 0, "global outage (check fails) is never counted");
    }
    assert!(Store::open(&db).unwrap().review_jobs().unwrap().is_empty());
}

#[test]
fn turn_specific_infrastructure_failures_reach_review_exactly_at_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let fake = Fake::new(false, false);
    fake.healthy.store(true, Ordering::Relaxed);
    let gw = gateway(fake.clone());
    let mut cfg = config();
    cfg.max_infra_attempts = 4;
    for n in 1..=4 {
        assert!(pipeline::process_one(&db, &gw, &cfg, 1, 2).unwrap());
        let (state, attempts, infra) = infra_state(&db);
        assert_eq!((attempts, infra), (0, n));
        assert_eq!(state, if n == 4 { "review" } else { "paused" });
    }
    let calls = fake.calls.load(Ordering::Relaxed);
    assert!(!pipeline::process_one(&db, &gw, &cfg, 1, 2).unwrap(), "review jobs are not claimed");
    assert_eq!(fake.calls.load(Ordering::Relaxed), calls);
    let review = Store::open(&db).unwrap().review_jobs().unwrap();
    assert_eq!(review.len(), 1);
    assert!(review[0].is_infrastructure());
    assert_eq!(review[0].infra_attempts, 4);
    assert!(review[0].error.contains("infraestrutura com o servidor saudável (4/4)"));

    // Manual retry resets both counters.
    let mut store = Store::open(&db).unwrap();
    store.connection().execute("UPDATE pipeline_jobs SET attempts=2 WHERE turn_id='u'", []).unwrap();
    assert!(store.retry_job("u").unwrap());
    assert_eq!(infra_state(&db), ("ready".to_string(), 0, 0));
}

#[test]
fn outage_after_healthy_failures_stops_counting_and_success_resets() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let fake = Fake::new(false, false);
    fake.healthy.store(true, Ordering::Relaxed);
    let gw = gateway(fake.clone());
    let cfg = config();
    for _ in 0..3 {
        pipeline::process_one(&db, &gw, &cfg, 1, 2).unwrap();
    }
    assert_eq!(infra_state(&db).2, 3);
    // The server goes down: failures stop counting.
    fake.healthy.store(false, Ordering::Relaxed);
    for _ in 0..30 {
        pipeline::process_one(&db, &gw, &cfg, 1, 2).unwrap();
    }
    assert_eq!(infra_state(&db), ("paused".to_string(), 0, 3));
    // Recovery: the job succeeds through every stage and the counter resets.
    fake.online.store(true, Ordering::Relaxed);
    for _ in 0..2 {
        assert!(pipeline::process_one(&db, &gw, &cfg, 1, 2).unwrap());
    }
    assert_eq!(infra_state(&db).2, 0);
}

#[test]
fn content_failures_reach_review_and_stop_being_reprocessed() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let fake = Fake::new(true, true);
    let gw = gateway(fake.clone());
    for attempt in 1..=5 {
        assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
        let (state, attempts) = job_state(&db);
        assert_eq!(attempts, attempt);
        assert_eq!(state, if attempt == 5 { "review" } else { "paused" });
    }
    let calls = fake.calls.load(Ordering::Relaxed);
    assert!(!pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap(), "review jobs are not claimed");
    assert_eq!(fake.calls.load(Ordering::Relaxed), calls);
    let review = Store::open(&db).unwrap().review_jobs().unwrap();
    assert_eq!(review.len(), 1);
    assert_eq!(review[0].attempts, 5);
    assert!(!review[0].error.is_empty());

    // Manual retry returns to ready with zeroed attempts and processes again.
    let mut store = Store::open(&db).unwrap();
    assert!(store.retry_job("u").unwrap());
    assert_eq!(job_state(&db), ("ready".to_string(), 0));
    fake.invalid.store(false, Ordering::Relaxed);
    for _ in 0..2 {
        assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    }
    assert!(Store::open(&db).unwrap().episode("u").unwrap().is_some());
}

#[test]
fn discarded_jobs_are_final_and_survive_requeue() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let gw = gateway(Fake::new(true, true));
    for _ in 0..5 {
        pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap();
    }
    let mut store = Store::open(&db).unwrap();
    assert!(store.skip_job("u").unwrap());
    store.enqueue_turns("live", 10).unwrap();
    assert_eq!(job_state(&db).0, "skipped");
    assert!(!pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    assert!(!store.retry_job("u").unwrap(), "skipped is terminal");
}

fn big_turn(db: &Path, pairs: usize) {
    let mut store = Store::open(db).unwrap();
    let mut events = Vec::new();
    let mut make = |key: String, kind: EventKind, call: Option<String>, content: String, at: i64| {
        events.push(TranscriptEvent {
            source_key: key,
            agent: "a".into(),
            session_id: "s".into(),
            parent_session_id: None,
            project_id: Some("proj".into()),
            project_name: None,
            cwd: None,
            machine: "m".into(),
            occurred_at_ms: at,
            kind,
            content,
            tool_call_id: call,
        });
    };
    make("u".into(), EventKind::UserInput, None, "Publique a imagem no registry".into(), 1);
    for i in 0..pairs {
        make(
            format!("call{i}"),
            EventKind::ToolCall,
            Some(format!("id{i}")),
            format!("docker push img:{i}"),
            2 + i as i64,
        );
        make(format!("out{i}"), EventKind::ToolOutput, Some(format!("id{i}")), "pushed ".repeat(300), 2 + i as i64);
    }
    store.append(&events).unwrap();
    store
        .replace_turns(&[Turn {
            id: "u".into(),
            agent: "a".into(),
            session_id: "s".into(),
            project_id: Some("proj".into()),
            project_name: None,
            machine: "m".into(),
            started_at_ms: 1,
            ended_at_ms: 2,
            end: TurnEnd::SessionEnd,
            event_source_keys: events.iter().map(|e| e.source_key.clone()).collect(),
        }])
        .unwrap();
    store.enqueue_turns("import", 1_000_000).unwrap();
    let turn = store.turn_header("u").unwrap().unwrap();
    store.save_chain(&turn, false, "first turn", 1_000_000).unwrap();
}

#[test]
fn hundreds_of_events_fit_as_clean_text() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    big_turn(&db, 300);
    let fake = Fake::new(true, false);
    let gw = gateway(fake.clone());
    let mut cfg = config();
    cfg.max_input_chars = 8_000;
    cfg.tool_output_cap_chars = 100;
    assert!(pipeline::process_one(&db, &gw, &cfg, 1, 2).unwrap());
    let input = fake.last_input.lock().unwrap().clone();
    assert!(
        input.starts_with(
            "Projeto: proj\nData do turno: 1970-01-01\n\nPedidos do usuário, em ordem:\n1. Publique a imagem no registry"
        ),
        "{}",
        &input[..120]
    );
    assert!(input.contains("\n\n===== TURNO 1 ====="));
    assert!(input.contains("[e0] Usuário:\nPublique a imagem no registry"));
    assert!(input.contains("[e599] Comando:\ndocker push img:299"));
    assert!(input.contains("[e600] Saída de e599:"));
    assert!(input.contains("[… omitidos"));
    assert!(!input.contains("tool_call_id") && !input.contains("\"source_key\""));
    assert!(input.chars().count() < cfg.max_input_chars + 400);
    assert!(Store::open(&db).unwrap().episode("u").unwrap().is_some(), "turn extracted: {:?}", job_state(&db));
}

fn chain_fixture(db: &Path, with_response: bool) {
    let mut store = Store::open(db).unwrap();
    let mut events = Vec::new();
    let mut turns = Vec::new();
    for (index, id, request) in
        [(0, "first", "configure service"), (1, "second", "check progress"), (2, "third", "different task")]
    {
        let mut keys = vec![id.to_string()];
        events.push(TranscriptEvent {
            source_key: id.into(),
            agent: "a".into(),
            session_id: "s".into(),
            parent_session_id: None,
            project_id: None,
            project_name: None,
            cwd: None,
            machine: "m".into(),
            occurred_at_ms: index * 10 + 1,
            kind: EventKind::UserInput,
            content: request.into(),
            tool_call_id: None,
        });
        if index == 0 && with_response {
            keys.push("reply".into());
            events.push(TranscriptEvent {
                source_key: "reply".into(),
                agent: "a".into(),
                session_id: "s".into(),
                parent_session_id: None,
                project_id: None,
                project_name: None,
                cwd: None,
                machine: "m".into(),
                occurred_at_ms: 2,
                kind: EventKind::Response,
                content: "service configured\nport 5000\nunit enabled\nlogs clean\nhealth check ok\nrestart policy set"
                    .into(),
                tool_call_id: None,
            });
        }
        turns.push(Turn {
            id: id.into(),
            agent: "a".into(),
            session_id: "s".into(),
            project_id: None,
            project_name: None,
            machine: "m".into(),
            started_at_ms: index * 10 + 1,
            ended_at_ms: index * 10 + 2,
            end: if index == 2 { TurnEnd::SessionEnd } else { TurnEnd::NextInput },
            event_source_keys: keys,
        });
    }
    store.append(&events).unwrap();
    store.replace_turns(&turns).unwrap();
    store.enqueue_turns("import", 100).unwrap();
}

#[test]
fn chain_judge_uses_final_reply_and_closes_on_new_task() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    chain_fixture(&db, true);
    let fake = Fake::new(true, false);
    *fake.chain_decisions.lock().unwrap() = vec![true, false];
    let gw = gateway(fake.clone());
    assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    assert_eq!(Store::open(&db).unwrap().job_state("first").unwrap().as_deref(), Some("waiting"));
    assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    assert_eq!(Store::open(&db).unwrap().job_state("first").unwrap().as_deref(), Some("waiting"));
    assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    assert_eq!(Store::open(&db).unwrap().job_stage("first").unwrap().as_deref(), Some("extract"));
    let inputs = fake.chain_inputs.lock().unwrap().clone();
    assert_eq!(inputs.len(), 2);
    assert!(inputs[0].contains("service configured"));
    assert!(inputs[0].contains("check progress"));
    let store = Store::open(&db).unwrap();
    assert_eq!(store.chain_info("second").unwrap().unwrap().chain_id, "first");
    assert_eq!(store.chain_info("third").unwrap().unwrap().chain_id, "third");
    assert_eq!(store.job_state("second").unwrap().as_deref(), Some("done"));
    drop(store);
    assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    let input = fake.last_input.lock().unwrap().clone();
    assert!(
        input.contains("===== TURNO 1 =====\n[e0] Usuário:\nconfigure service\n\n[e1] Resposta:\nservice configured")
    );
    assert!(input.contains("===== TURNO 2 =====\n[e2] Usuário:\ncheck progress"));
    assert!(!input.contains("Answer in Brazilian Portuguese."));
    let store = Store::open(&db).unwrap();
    assert!(store.episode("first").unwrap().is_some());
    assert!(store.episode("second").unwrap().is_none());
    assert_eq!(store.turn_with_events("first").unwrap().unwrap().0.ended_at_ms, 12);
    drop(store);
    let mut store = Store::open(&db).unwrap();
    let turns: Vec<Turn> = ["first", "second", "third"]
        .iter()
        .map(|id| store.turn_individual_with_events(id).unwrap().unwrap().0)
        .collect();
    store.replace_turns(&turns).unwrap();
    assert_eq!(store.chain_info("second").unwrap().unwrap().chain_id, "first");
    assert!(store.episode("first").unwrap().is_some());
}

#[test]
fn chain_judge_falls_back_to_previous_first_request() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    chain_fixture(&db, false);
    let fake = Fake::new(true, false);
    *fake.chain_decisions.lock().unwrap() = vec![true, false];
    let gw = gateway(fake.clone());
    for _ in 0..2 {
        pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap();
    }
    let input = fake.chain_inputs.lock().unwrap()[0].clone();
    assert!(input.contains("Previous final reply:\nconfigure service"));
}

#[test]
fn inactivity_turn_is_judged_only_after_its_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let mut store = Store::open(&db).unwrap();
    let event = TranscriptEvent {
        source_key: "first".into(),
        agent: "a".into(),
        session_id: "s".into(),
        parent_session_id: None,
        project_id: None,
        project_name: None,
        cwd: None,
        machine: "m".into(),
        occurred_at_ms: 1,
        kind: EventKind::UserInput,
        content: "configure service".into(),
        tool_call_id: None,
    };
    store.append(&[event]).unwrap();
    let mut turn = Turn {
        id: "first".into(),
        agent: "a".into(),
        session_id: "s".into(),
        project_id: None,
        project_name: None,
        machine: "m".into(),
        started_at_ms: 1,
        ended_at_ms: i64::MAX / 2,
        end: TurnEnd::Inactivity,
        event_source_keys: vec!["first".into()],
    };
    store.replace_turns(&[turn.clone()]).unwrap();
    let gw = gateway(Fake::new(true, false));
    assert!(!pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    turn.ended_at_ms = 2;
    store.replace_turns(&[turn]).unwrap();
    drop(store);
    assert!(pipeline::process_one(&db, &gw, &config(), 1, 2).unwrap());
    assert_eq!(Store::open(&db).unwrap().job_stage("first").unwrap().as_deref(), Some("extract"));
}

fn index_tasks(db: &Path) -> Vec<String> {
    let store = Store::open(db).unwrap();
    let mut stmt =
        store.connection().prepare("SELECT task FROM episode_vectors WHERE episode_id='u' ORDER BY task").unwrap();
    stmt.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}
fn fts_rows(db: &Path) -> i64 {
    Store::open(db)
        .unwrap()
        .connection()
        .query_row("SELECT count(*) FROM episode_fts WHERE id='u'", [], |r| r.get(0))
        .unwrap()
}
fn extract_and_index(db: &Path, fake: &Arc<Fake>) {
    let gw = gateway(fake.clone());
    assert!(pipeline::process_one(db, &gw, &config(), 1, 2).unwrap(), "extraction");
    assert!(pipeline::process_one(db, &gw, &config(), 1, 2).unwrap(), "index");
}
fn section_inputs(fake: &Fake) -> Vec<String> {
    fake.embedded.lock().unwrap().iter().filter(|input| !input.ends_with("| text: build")).cloned().collect()
}

#[test]
fn episode_gets_one_vector_per_non_empty_section_and_one_fts_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let fake = Fake::new(true, false);
    *fake.body.lock().unwrap() = "Intro line.\n\n## Ports\nUse 5000.\n\n## Empty\n\n## Notes\nKeep it.\n".into();
    extract_and_index(&db, &fake);

    assert_eq!(index_tasks(&db), ["objective_document", "section:0", "section:1", "section:2"]);
    assert_eq!(fts_rows(&db), 1);
    let store = Store::open(&db).unwrap();
    assert_eq!(store.job_state("u").unwrap().as_deref(), Some("done"));
    let (title, body): (String, String) = store
        .connection()
        .query_row("SELECT title, body FROM episode_fts WHERE id='u'", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(title, "build");
    assert_eq!(body, store.episode("u").unwrap().unwrap().body);
    assert_eq!(
        section_inputs(&fake),
        [
            "title: build | text: Intro line.",
            "title: build | text: Ports\nUse 5000.",
            "title: build | text: Notes\nKeep it.",
        ]
    );
}

#[test]
fn rerunning_the_index_stage_replaces_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let fake = Fake::new(true, false);
    *fake.body.lock().unwrap() = "Intro.\n## Ports\nUse 5000.\n".into();
    extract_and_index(&db, &fake);
    Store::open(&db)
        .unwrap()
        .connection()
        .execute("UPDATE pipeline_jobs SET stage='index', state='ready' WHERE turn_id='u'", [])
        .unwrap();

    assert!(pipeline::process_one(&db, &gateway(fake.clone()), &config(), 1, 2).unwrap());

    assert_eq!(index_tasks(&db), ["objective_document", "section:0", "section:1"]);
    assert_eq!(fts_rows(&db), 1);
}

#[test]
fn section_input_is_cut_at_2000_characters() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let fake = Fake::new(true, false);
    *fake.body.lock().unwrap() = format!("## Long\n{}", "y".repeat(5000));
    extract_and_index(&db, &fake);

    let inputs = section_inputs(&fake);
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].chars().count(), "title: build | text: ".chars().count() + 2000);
    assert!(inputs[0].starts_with("title: build | text: Long\nyyy"));
}

#[test]
fn objective_only_episode_is_completed_by_backfill() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    setup(&db);
    let fake = Fake::new(true, false);
    *fake.body.lock().unwrap() = "Intro.\n## Ports\nUse 5000.\n".into();
    extract_and_index(&db, &fake);
    // A store from before the index stage: only the objective vector and no full-text row.
    Store::open(&db)
        .unwrap()
        .connection()
        .execute_batch("DELETE FROM episode_vectors WHERE task LIKE 'section:%'; DELETE FROM episode_fts;")
        .unwrap();
    let mut store = Store::open(&db).unwrap();
    assert_eq!(store.queue_index_backfill(10).unwrap(), 1);

    assert!(pipeline::process_one(&db, &gateway(fake.clone()), &config(), 1, 2).unwrap());

    assert_eq!(index_tasks(&db), ["objective_document", "section:0", "section:1"]);
    assert_eq!(fts_rows(&db), 1);
}
