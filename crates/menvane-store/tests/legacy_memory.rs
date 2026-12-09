use menvane_store::Store;

/// Tables, rows and settings that a store from before the memory removal carries.
const LEGACY_MEMORY: &str = "
DROP TABLE IF EXISTS deliveries;
CREATE TABLE IF NOT EXISTS memories (id TEXT PRIMARY KEY, title TEXT NOT NULL, kind TEXT NOT NULL, description TEXT NOT NULL, entries TEXT NOT NULL, episodes TEXT NOT NULL, created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS memory_changes (card_id TEXT NOT NULL REFERENCES memories(id), episode_id TEXT NOT NULL, action TEXT NOT NULL, superseded TEXT NOT NULL, at_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS card_vectors (card_id TEXT PRIMARY KEY REFERENCES memories(id), model TEXT NOT NULL, prefix TEXT NOT NULL, dimension INTEGER NOT NULL, data TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS deliveries (id INTEGER PRIMARY KEY, agent TEXT NOT NULL, session_id TEXT NOT NULL, prompt TEXT NOT NULL, delivered_at_ms INTEGER NOT NULL, memory_id TEXT NOT NULL, memory_text TEXT NOT NULL, prompt_similarity REAL NOT NULL);
INSERT INTO turns(id, agent, session_id, project_id, machine, started_at_ms, ended_at_ms, end_reason) VALUES ('e-1', 'claude_code', 's', 'p', 'm', 1, 2, 'inactive'), ('e-2', 'claude_code', 's', 'p', 'm', 3, 4, 'inactive');
INSERT INTO episodes(id, turn_id, title, objective, summary, body) VALUES ('e-1', 'e-1', 't', 'o', 's', 'b'), ('e-2', 'e-2', 't', 'o', 's', 'b');
INSERT INTO episode_vectors(episode_id, task, model, prefix, dimension, data) VALUES ('e-1', 'objective_document', 'm', 'p', 2, '[1.0,0.0]');
INSERT INTO pipeline_jobs(turn_id, stage, origin, state, updated_at_ms) VALUES ('e-1', 'objective_document', 'live', 'ready', 1), ('e-2', 'memory', 'live', 'ready', 1);
INSERT INTO llm_calls(seq, stage, subject, started_at_ms, ok, error, data) VALUES (1, 'memory', 'e-1', 1, 1, NULL, '{}'), (2, 'memory_verify', 'e-1', 1, 1, NULL, '{}'), (3, 'extract', 'e-1', 1, 1, NULL, '{}');
INSERT INTO memories(id, title, kind, description, entries, episodes, created_ms, updated_ms) VALUES ('m-1', 't', 'resource', 'd', '[]', '[]', 1, 1);
INSERT INTO memory_changes(card_id, episode_id, action, superseded, at_ms) VALUES ('m-1', 'e-1', 'new', '', 1);
INSERT INTO card_vectors(card_id, model, prefix, dimension, data) VALUES ('m-1', 'm', 'p', 2, '[1.0,0.0]');
INSERT INTO deliveries(agent, session_id, prompt, delivered_at_ms, memory_id, memory_text, prompt_similarity) VALUES ('claude_code', 's', 'p', 1, 'm-1', 't', 0.9);
INSERT INTO settings(key, value) VALUES ('memory.enabled', 'false'), ('delivery.memory_limit', '3'), ('delivery.token_budget', '5000'), ('embedding_prefixes.fact_checking', '\"x\"');
INSERT INTO prompts(name, content) VALUES ('memory', 'old memory prompt'), ('chain', 'chain prompt');
";

fn count(store: &Store, sql: &str) -> i64 {
    store.connection().query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn legacy_store_with_memory_rows_opens_without_memory_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.db");
    {
        let store = Store::open(&path).unwrap();
        store.connection().execute_batch(LEGACY_MEMORY).unwrap();
    }

    let store = Store::open(&path).unwrap();

    for table in ["memories", "memory_changes", "card_vectors"] {
        assert_eq!(count(&store, &format!("SELECT count(*) FROM sqlite_master WHERE name='{table}'")), 0, "{table}");
    }
    assert_eq!(count(&store, "SELECT count(*) FROM pragma_table_info('deliveries') WHERE name='memory_id'"), 0);
    assert_eq!(count(&store, "SELECT count(*) FROM pragma_table_info('deliveries') WHERE name='channel'"), 1);
    assert_eq!(count(&store, "SELECT count(*) FROM pipeline_jobs WHERE stage='memory'"), 0);
    assert_eq!(
        count(&store, "SELECT count(*) FROM pipeline_jobs WHERE turn_id='e-2' AND stage='index' AND state='done'"),
        1
    );
    assert_eq!(count(&store, "SELECT count(*) FROM pipeline_jobs WHERE turn_id='e-1' AND stage='index'"), 1);
    assert_eq!(count(&store, "SELECT count(*) FROM llm_calls WHERE stage IN ('memory','memory_verify')"), 0);
    assert_eq!(count(&store, "SELECT count(*) FROM llm_calls WHERE stage='extract'"), 1);
    assert_eq!(
        count(&store, "SELECT count(*) FROM settings WHERE key LIKE 'memory.%' OR key='delivery.memory_limit'"),
        0
    );
    assert_eq!(count(&store, "SELECT count(*) FROM settings WHERE key='embedding_prefixes.fact_checking'"), 0);
    assert_eq!(count(&store, "SELECT count(*) FROM settings WHERE key='delivery.token_budget'"), 1);
    assert_eq!(count(&store, "SELECT count(*) FROM prompts WHERE name='memory'"), 0);
    assert_eq!(count(&store, "SELECT count(*) FROM prompts WHERE name='chain'"), 1);
    assert_eq!(count(&store, "SELECT count(*) FROM episodes"), 2);
    assert_eq!(count(&store, "SELECT count(*) FROM turns"), 2);
    assert_eq!(count(&store, "SELECT count(*) FROM episode_vectors WHERE task='objective_document'"), 1);
    let mut store = store;
    store.enqueue_turns("live", 1_000_000).unwrap();
    assert_eq!(
        count(&store, "SELECT count(*) FROM pipeline_jobs WHERE stage='chain'"),
        0,
        "turns that already have an episode must not be chained again"
    );
    let version: i64 = store.connection().query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    assert_eq!(version, 2);
}
