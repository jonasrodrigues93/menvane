use menvane_core::Episode;
use menvane_engine::recall::{self, Candidate, Params, Query};
use menvane_gateway::Vector;
use menvane_store::Store;
use rusqlite::params;

/// Unit vector whose cosine with the query `[1, 0, 0]` is `cos`.
fn at(cos: f32) -> Vector {
    Vector {
        values: vec![cos, (1.0 - cos * cos).sqrt(), 0.0],
        model: "fake".into(),
        prefix: String::new(),
        dimension: 3,
    }
}

struct Ep<'a> {
    id: &'a str,
    agent: &'a str,
    session: &'a str,
    project: Option<&'a str>,
    machine: &'a str,
    started_ms: i64,
    title: &'a str,
    body: &'a str,
    cos: f32,
}

impl<'a> Ep<'a> {
    fn new(id: &'a str, cos: f32, body: &'a str) -> Self {
        Self { id, agent: "codex", session: "s", project: None, machine: "m", started_ms: 1_000, title: id, body, cos }
    }
}

fn add(store: &mut Store, ep: &Ep) {
    store
        .connection()
        .execute(
            "INSERT INTO turns(id, agent, session_id, project_id, machine, started_at_ms, ended_at_ms, end_reason) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?6, 'session_end')",
            params![ep.id, ep.agent, ep.session, ep.project, ep.machine, ep.started_ms],
        )
        .unwrap();
    let episode = Episode {
        title: ep.title.into(),
        objective: ep.title.into(),
        summary: format!("Summary of {}.", ep.id),
        body: ep.body.into(),
    };
    store.save_episode(ep.id, &episode).unwrap();
    store.save_index(ep.id, &at(ep.cos), &[at(ep.cos)], &episode).unwrap();
}

fn params() -> Params {
    Params { candidates: 50, rrf_k: 60, project_boost: 0.01, host_boost: 0.01 }
}

fn query<'a>(text: &'a str, vector: &'a Vector) -> Query<'a> {
    Query { text, vector, session: None, before_ms: None, project: None, host: None }
}

fn ids(candidates: &[Candidate]) -> Vec<&str> {
    candidates.iter().map(|c| c.episode.id.as_str()).collect()
}

#[test]
fn exact_term_episode_ranks_in_top_three_through_bm25() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("events.db")).unwrap();
    for (i, cos) in [0.95, 0.94, 0.93, 0.92, 0.91].into_iter().enumerate() {
        add(&mut store, &Ep::new(&format!("d-{i}"), cos, "Caching strategy notes for the team."));
    }
    let body = "The proxy listens on port 8443 through /etc/nginx/nginx.conf for build 9f3ab21c.";
    add(&mut store, &Ep::new("target", 0.10, body));

    let vector = at(1.0);
    let text = "which port does /etc/nginx/nginx.conf use for build 9f3ab21c";
    let candidates = recall::recall(&store, &query(text, &vector), &params()).unwrap();

    let position = ids(&candidates).iter().position(|id| *id == "target").expect("target is a candidate");
    assert!(position < 3, "target ranked {position}: {:?}", ids(&candidates));
    assert_eq!(candidates[position].components.bm25_rank, Some(1));
    assert_eq!(candidates[position].components.vector_rank, Some(6));
}

#[test]
fn project_boost_reorders_otherwise_equal_episodes() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("events.db")).unwrap();
    let mut other = Ep::new("a-other", 0.5, "alpha beta gamma");
    other.project = Some("git:other");
    add(&mut store, &other);
    let mut mine = Ep::new("b-mine", 0.5, "alpha beta gamma");
    mine.project = Some("git:mine");
    add(&mut store, &mine);

    let vector = at(1.0);
    let mut q = query("alpha beta", &vector);
    let without = recall::recall(&store, &q, &params()).unwrap();
    assert_eq!(ids(&without), ["a-other", "b-mine"]);

    q.project = Some("git:mine");
    let with = recall::recall(&store, &q, &params()).unwrap();
    assert_eq!(ids(&with), ["b-mine", "a-other"]);
    assert_eq!(with[0].components.project_boost, 0.01);
    assert_eq!(with[1].components.project_boost, 0.0);
}

#[test]
fn unrelated_project_with_a_much_better_match_still_wins() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("events.db")).unwrap();
    let mut other = Ep::new("a-other", 0.99, "alpha beta gamma");
    other.project = Some("git:other");
    add(&mut store, &other);
    let mut mine = Ep::new("b-mine", 0.2, "unrelated words");
    mine.project = Some("git:mine");
    add(&mut store, &mine);

    let vector = at(1.0);
    let mut q = query("alpha beta", &vector);
    q.project = Some("git:mine");
    let candidates = recall::recall(&store, &q, &params()).unwrap();
    assert_eq!(ids(&candidates)[0], "a-other");
}

#[test]
fn cwd_and_legacy_keys_never_earn_the_project_boost() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("events.db")).unwrap();
    let mut other = Ep::new("a-other", 0.5, "alpha beta gamma");
    other.project = Some("cwd:m:/tmp/x");
    add(&mut store, &other);
    let mut mine = Ep::new("b-mine", 0.5, "alpha beta gamma");
    mine.project = Some("legacy:/tmp/y");
    add(&mut store, &mine);

    let vector = at(1.0);
    let mut q = query("alpha beta", &vector);
    q.project = Some("legacy:/tmp/y");
    let candidates = recall::recall(&store, &q, &params()).unwrap();
    assert_eq!(ids(&candidates), ["a-other", "b-mine"]);
    assert!(candidates.iter().all(|c| c.components.project_boost == 0.0));
}

#[test]
fn host_boost_applies_to_episodes_of_the_same_machine() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("events.db")).unwrap();
    let mut elsewhere = Ep::new("a-elsewhere", 0.5, "alpha beta gamma");
    elsewhere.machine = "other-machine";
    add(&mut store, &elsewhere);
    let mut here = Ep::new("b-here", 0.5, "alpha beta gamma");
    here.machine = "this-machine";
    add(&mut store, &here);

    let vector = at(1.0);
    let mut q = query("alpha beta", &vector);
    q.host = Some("this-machine");
    let candidates = recall::recall(&store, &q, &params()).unwrap();
    assert_eq!(ids(&candidates), ["b-here", "a-elsewhere"]);
    assert_eq!(candidates[0].components.host_boost, 0.01);
}

#[test]
fn same_session_and_newer_episodes_are_never_candidates() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("events.db")).unwrap();
    let mut same = Ep::new("e-same", 0.99, "alpha beta");
    same.session = "s1";
    add(&mut store, &same);
    let mut newer = Ep::new("e-newer", 0.98, "alpha beta");
    newer.started_ms = 5_000;
    add(&mut store, &newer);
    let mut other_agent = Ep::new("e-other-agent", 0.6, "alpha beta");
    other_agent.agent = "claude-code";
    other_agent.session = "s1";
    add(&mut store, &other_agent);
    let mut older = Ep::new("e-older", 0.5, "alpha beta");
    older.session = "s2";
    add(&mut store, &older);

    let vector = at(1.0);
    let mut q = query("alpha beta", &vector);
    q.session = Some(("codex", "s1"));
    q.before_ms = Some(2_000);
    let candidates = recall::recall(&store, &q, &params()).unwrap();
    let mut found = ids(&candidates);
    found.sort();
    assert_eq!(found, ["e-older", "e-other-agent"]);
}

#[test]
fn score_is_the_rrf_of_the_lists_plus_the_boosts() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("events.db")).unwrap();
    let mut ep = Ep::new("e-1", 0.9, "alpha beta");
    ep.project = Some("git:mine");
    add(&mut store, &ep);
    add(&mut store, &Ep::new("e-2", 0.1, "gamma"));

    let vector = at(1.0);
    let mut q = query("alpha", &vector);
    q.project = Some("git:mine");
    q.host = Some("m");
    let candidates = recall::recall(&store, &q, &params()).unwrap();
    let first = &candidates[0].components;
    assert_eq!(first.vector_rank, Some(1));
    assert_eq!(first.bm25_rank, Some(1));
    assert!((first.rrf - (1.0 / 61.0 + 1.0 / 61.0)).abs() < 1e-12);
    assert_eq!((first.project_boost, first.host_boost), (0.01, 0.01));
    assert!((first.score - (first.rrf + 0.02)).abs() < 1e-12);
    assert!(first.bm25 > 0.0);
    assert!((first.best_cosine - 0.9).abs() < 1e-6);
}

#[test]
fn title_terms_outweigh_body_terms() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(&temp.path().join("events.db")).unwrap();
    let mut in_body = Ep::new("e-body", 0.5, "zebra");
    in_body.title = "plain";
    add(&mut store, &in_body);
    let mut in_title = Ep::new("e-title", 0.5, "plain");
    in_title.title = "zebra";
    add(&mut store, &in_title);

    let vector = at(1.0);
    let candidates = recall::recall(&store, &query("zebra", &vector), &params()).unwrap();
    let score = |id: &str| candidates.iter().find(|c| c.episode.id == id).unwrap().components.bm25;
    assert!(score("e-title") > score("e-body"), "title {} body {}", score("e-title"), score("e-body"));
}
