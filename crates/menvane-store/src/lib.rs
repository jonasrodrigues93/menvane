//! Append-only, idempotent redacted event log keyed by source key.
#![allow(clippy::type_complexity)]
use menvane_core::{Episode, TranscriptEvent, Turn, TurnEnd};
use menvane_gateway::Vector;
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Params, Transaction, TransactionBehavior, params, types::Value,
};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

const DEFAULT_BUSY_TIMEOUT_MS: u64 = 30_000;
pub const SCHEMA_VERSION: i64 = 2;
static BUSY_TIMEOUT_MS: AtomicU64 = AtomicU64::new(DEFAULT_BUSY_TIMEOUT_MS);
static WRITE_GATE: Mutex<()> = Mutex::new(());
thread_local! { static WRITE_DEPTH: Cell<usize> = const { Cell::new(0) }; }

struct WriteGuard(Option<MutexGuard<'static, ()>>);

fn write_gate() -> WriteGuard {
    let nested = WRITE_DEPTH.with(|depth| {
        if depth.get() > 0 {
            depth.set(depth.get() + 1);
            true
        } else {
            false
        }
    });
    if nested {
        WriteGuard(None)
    } else {
        let guard = WRITE_GATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        WRITE_DEPTH.with(|depth| depth.set(1));
        WriteGuard(Some(guard))
    }
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        WRITE_DEPTH.with(|depth| depth.set(depth.get() - 1));
        // The mutex guard is dropped after the thread-local depth is reset.
        let _ = self.0.take();
    }
}

/// Configuration as stored: only the settings that differ from the defaults, plus customized prompts.
#[derive(Clone, Debug, Default)]
pub struct ConfigSnapshot {
    pub rev: i64,
    pub settings: BTreeMap<String, String>,
    pub prompts: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default)]
pub struct ConfigWrite {
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
    pub prompts_set: Vec<(String, String)>,
    pub prompts_unset: Vec<String>,
}

pub fn set_busy_timeout_ms(timeout_ms: u64) {
    BUSY_TIMEOUT_MS.store(timeout_ms, Ordering::Relaxed);
}

pub fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(failure, _) if matches!(failure.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

pub fn is_busy_anyhow(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.downcast_ref::<rusqlite::Error>().is_some_and(is_busy))
}

pub fn with_busy_retry<T>(mut operation: impl FnMut() -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    for attempt in 0..3 {
        match operation() {
            Err(error) if is_busy(&error) && attempt < 2 => {
                std::thread::sleep(Duration::from_millis(50 * (attempt + 1)))
            }
            result => return result,
        }
    }
    unreachable!()
}

/// Raw text injected on the first delivery of a session (see `Store::record_session_start`).
#[derive(Clone, Debug)]
pub struct SessionStartRow {
    pub id: i64,
    pub agent: String,
    pub session_id: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub delivered_at_ms: i64,
    pub text: String,
}

/// A call an agent made to a Menvane MCP tool. `mcp_session` is the `Mcp-Session-Id` the client sent, empty when
/// it sent none.
#[derive(Clone, Debug)]
pub struct McpCallRow {
    pub id: i64,
    pub at_ms: i64,
    pub client: String,
    pub mcp_session: String,
    pub tool: String,
    pub arguments: String,
    pub ok: bool,
    /// The text the tool delivered to the agent (or its error message).
    pub result: String,
    /// The whole `params` of the request (name, arguments, `_meta`) and the whole JSON-RPC response, as JSON.
    pub params: String,
    pub response: String,
}

/// Where an episode was delivered: the index of a session start, or a prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryChannel {
    Start,
    Prompt,
}

impl DeliveryChannel {
    fn as_str(self) -> &'static str {
        match self {
            DeliveryChannel::Start => "start",
            DeliveryChannel::Prompt => "prompt",
        }
    }
}

/// One episode delivered to a session (see `Store::record_deliveries`).
#[derive(Clone, Debug)]
pub struct DeliveryRecord<'a> {
    pub agent: &'a str,
    pub session_id: &'a str,
    /// Empty for session starts.
    pub prompt: &'a str,
    pub delivered_at_ms: i64,
    pub channel: DeliveryChannel,
    pub episode_id: &'a str,
    pub injected: bool,
    /// JSON of the recall components; `None` for session starts.
    pub components: Option<String>,
}

/// A candidate logged for a prompt or a session start, with the episode's fields (see `Store::delivery_rows`).
#[derive(Clone, Debug)]
pub struct DeliveryRow {
    pub agent: String,
    pub session_id: String,
    pub prompt: String,
    pub delivered_at_ms: i64,
    pub channel: DeliveryChannel,
    pub episode_id: String,
    pub injected: bool,
    /// JSON of the recall components and gate; `None` for session starts.
    pub components: Option<String>,
    /// `None` when the episode no longer exists.
    pub title: Option<String>,
    pub started_at_ms: Option<i64>,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
}

/// Episode fields that recall ranks and renders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallEpisode {
    pub id: String,
    pub agent: String,
    pub session_id: String,
    pub started_at_ms: i64,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub machine: String,
    pub title: String,
    pub summary: String,
}

/// Episode list filters and pagination (see `Store::query_episodes`).
#[derive(Clone, Debug, Default)]
pub struct EpisodeQuery {
    /// Already-trimmed, non-empty text; case-insensitive substring search.
    pub text: Option<String>,
    pub agents: Vec<String>,
    pub project: Option<String>,
    /// Pipeline job states to keep (e.g. `review`, `paused`); empty keeps every episode.
    pub job_states: Vec<String>,
    /// Range in ms on `started_at_ms`: `from_ms` inclusive, `to_ms` exclusive.
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    /// `true` sorts oldest first; default is newest first.
    pub ascending: bool,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Clone, Debug)]
pub struct EpisodeSummary {
    pub id: String,
    pub agent: String,
    pub session_id: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    /// Machine id of the turn's host.
    pub machine: String,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub title: Option<String>,
    pub objective: Option<String>,
    pub summary: Option<String>,
    /// State of the turn's pipeline job (`review`, `paused`, `done`, ...); `None` when there is no job.
    pub job_state: Option<String>,
    pub job_stage: Option<String>,
    pub turns_count: i64,
}

#[derive(Clone, Debug)]
pub struct EpisodePage {
    pub total: usize,
    pub items: Vec<EpisodeSummary>,
}

#[derive(Clone, Debug)]
pub struct ChainInfo {
    pub chain_id: String,
    pub position: i64,
    pub continuation: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SessionSummary {
    pub session_id: String,
    pub agent: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub turns_count: i64,
    pub events_count: i64,
    pub episodes_count: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct StageMetrics {
    pub stage: String,
    pub calls: u64,
    pub failures: u64,
    pub wall_ms_mean: f64,
    pub wall_ms_p50: f64,
    pub wall_ms_p95: f64,
    pub wall_ms_max: u64,
    pub prefill_tok_per_sec: Option<f64>,
    pub decode_tok_per_sec: Option<f64>,
    pub prompt_tokens_mean: Option<f64>,
    pub completion_tokens_mean: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds_per_episode: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_chars_per_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct MetricsReport {
    pub stages: Vec<StageMetrics>,
}

pub fn percentile(sorted: &[u64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0] as f64;
    }
    let rank = pct * (sorted.len() - 1) as f64;
    let lower = rank.floor() as usize;
    let upper = rank.ceil() as usize;
    let weight = rank - lower as f64;
    sorted[lower] as f64 * (1.0 - weight) + sorted[upper] as f64 * weight
}

/// Every extracted episode, including those whose job is paused or in review (they already have an extraction).
const EPISODE_BASE_SQL: &str =
    "SELECT t.id AS id, t.agent AS agent, t.session_id AS session_id, t.project_id AS project_id,
        t.project_name AS project_name, t.machine AS machine, t.started_at_ms AS started_at_ms,
        COALESCE((SELECT last.ended_at_ms FROM chains c JOIN turns last ON last.id=c.turn_id
                  WHERE c.chain_id=t.id ORDER BY c.position DESC LIMIT 1),t.ended_at_ms) AS ended_at_ms,
        r.title AS title, r.objective AS objective, r.summary AS summary, r.body AS body,
        j.state AS job_state, j.stage AS job_stage,
        MAX(1,(SELECT COUNT(*) FROM chains c WHERE c.chain_id=t.id)) AS turns_count
   FROM turns t
   JOIN episodes r ON r.turn_id = t.id
   LEFT JOIN pipeline_jobs j ON j.turn_id = t.id";

/// Prefixes of the project identity scheme; any other project id is a path key from an older menvane.
const PROJECT_KEY_PREFIXES: [&str; 5] = ["git:", "gitdir:", "marker:", "cwd:", "legacy:"];

/// Removes an episode with its vectors and full-text row. Its pipeline job is left to the caller.
fn forget_episode(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM episode_vectors WHERE episode_id=?1", [id])?;
    tx.execute("DELETE FROM episode_fts WHERE id=?1", [id])?;
    tx.execute("DELETE FROM episodes WHERE turn_id=?1", [id])?;
    Ok(())
}

fn put_vector(tx: &Transaction<'_>, id: &str, task: &str, vector: &Vector) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO episode_vectors(episode_id,task,model,prefix,dimension,data) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(episode_id,task) DO UPDATE SET model=excluded.model,prefix=excluded.prefix,dimension=excluded.dimension,data=excluded.data",
        params![
            id,
            task,
            vector.model,
            vector.prefix,
            vector.dimension,
            serde_json::to_string(&vector.values).map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?
        ],
    )?;
    Ok(())
}

fn is_project_key(key: &str) -> bool {
    PROJECT_KEY_PREFIXES.iter().any(|prefix| key.starts_with(prefix))
}

/// Key and name of a path key that cannot be resolved any more.
fn legacy_project(path: &str) -> (String, Option<String>) {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or(path);
    (format!("legacy:{path}"), Some(name.to_string()))
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

pub struct Store {
    connection: Connection,
}
impl Store {
    fn write(&self, sql: &str, params: impl Params) -> rusqlite::Result<usize> {
        let _gate = write_gate();
        self.connection.execute(sql, params)
    }

    fn write_transaction(&mut self) -> rusqlite::Result<(WriteGuard, Transaction<'_>)> {
        let gate = write_gate();
        let tx = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Ok((gate, tx))
    }

    // --- configuration ---
    /// Revision counter bumped by every configuration write; cheap to poll.
    pub fn config_rev(&self) -> rusqlite::Result<i64> {
        self.connection.query_row("SELECT rev FROM config_state WHERE id=1", [], |r| r.get(0))
    }

    /// Stored overrides (JSON text per setting path) and prompt texts, read in one consistent snapshot.
    pub fn config_snapshot(&self) -> rusqlite::Result<ConfigSnapshot> {
        let tx = self.connection.unchecked_transaction()?;
        let rev = tx.query_row("SELECT rev FROM config_state WHERE id=1", [], |r| r.get(0))?;
        let pairs = |sql: &str| -> rusqlite::Result<BTreeMap<String, String>> {
            tx.prepare(sql)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        };
        let settings = pairs("SELECT key, value FROM settings")?;
        let prompts = pairs("SELECT name, content FROM prompts")?;
        Ok(ConfigSnapshot { rev, settings, prompts })
    }

    /// Applies a configuration change atomically and returns the new revision.
    pub fn write_config(&mut self, write: &ConfigWrite) -> rusqlite::Result<i64> {
        let (_gate, tx) = self.write_transaction()?;
        for (key, value) in &write.set {
            tx.execute(
                "INSERT INTO settings(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, value],
            )?;
        }
        for key in &write.unset {
            tx.execute("DELETE FROM settings WHERE key=?1", params![key])?;
        }
        for (name, content) in &write.prompts_set {
            tx.execute(
                "INSERT INTO prompts(name, content) VALUES(?1, ?2) ON CONFLICT(name) DO UPDATE SET content=excluded.content",
                params![name, content],
            )?;
        }
        for name in &write.prompts_unset {
            tx.execute("DELETE FROM prompts WHERE name=?1", params![name])?;
        }
        tx.execute("UPDATE config_state SET rev=rev+1 WHERE id=1", [])?;
        let rev = tx.query_row("SELECT rev FROM config_state WHERE id=1", [], |r| r.get(0))?;
        tx.commit()?;
        Ok(rev)
    }

    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        Self::open_with_busy_timeout(path, BUSY_TIMEOUT_MS.load(Ordering::Relaxed))
    }

    pub fn open_with_busy_timeout(path: &Path, timeout_ms: u64) -> rusqlite::Result<Self> {
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_millis(timeout_ms))?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version < SCHEMA_VERSION {
            // Recheck after taking the gate: another opener may have initialized the file.
            let _gate = write_gate();
            let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            if version < SCHEMA_VERSION {
                let has_tables: bool = connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%')",
                    [],
                    |row| row.get(0),
                )?;
                if has_tables {
                    return Err(rusqlite::Error::InvalidParameterName(format!(
                        "this store is from an older menvane (schema version {version}); move it aside and start with a fresh store"
                    )));
                }
                let mode: String = connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
                if !mode.eq_ignore_ascii_case("wal") {
                    connection.pragma_update(None, "journal_mode", "WAL")?;
                }
                connection.pragma_update(None, "foreign_keys", "ON")?;
                connection.pragma_update(None, "synchronous", "NORMAL")?;
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute_batch("\
            CREATE TABLE IF NOT EXISTS events (seq INTEGER PRIMARY KEY, source_key TEXT NOT NULL UNIQUE, agent TEXT NOT NULL, session_id TEXT NOT NULL, occurred_at_ms INTEGER NOT NULL, kind TEXT NOT NULL, data TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS events_session ON events(agent, session_id, seq);
            CREATE TABLE IF NOT EXISTS turns (id TEXT PRIMARY KEY, agent TEXT NOT NULL, session_id TEXT NOT NULL, project_id TEXT, machine TEXT NOT NULL, started_at_ms INTEGER NOT NULL, ended_at_ms INTEGER NOT NULL, end_reason TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS turns_session_started ON turns(session_id, started_at_ms, id);
            CREATE TABLE IF NOT EXISTS turn_events (turn_id TEXT NOT NULL REFERENCES turns(id) ON DELETE CASCADE, source_key TEXT NOT NULL UNIQUE REFERENCES events(source_key), position INTEGER NOT NULL, PRIMARY KEY(turn_id, position));
            CREATE TABLE IF NOT EXISTS unsegmented_events (source_key TEXT PRIMARY KEY REFERENCES events(source_key), reason TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS pipeline_jobs (turn_id TEXT PRIMARY KEY, stage TEXT NOT NULL, origin TEXT NOT NULL, state TEXT NOT NULL, error TEXT, updated_at_ms INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, infra_attempts INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS chains (turn_id TEXT PRIMARY KEY REFERENCES turns(id) ON DELETE CASCADE, chain_id TEXT NOT NULL, position INTEGER NOT NULL, continuation INTEGER NOT NULL, reason TEXT);
            CREATE INDEX IF NOT EXISTS chains_id_position ON chains(chain_id,position);
            CREATE TABLE IF NOT EXISTS episodes (id TEXT PRIMARY KEY, turn_id TEXT NOT NULL UNIQUE, title TEXT NOT NULL, objective TEXT NOT NULL, summary TEXT NOT NULL, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS llm_calls (seq INTEGER PRIMARY KEY, stage TEXT NOT NULL, subject TEXT NOT NULL, started_at_ms INTEGER NOT NULL, ok INTEGER NOT NULL, error TEXT, data TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS llm_calls_stage_started ON llm_calls(stage, started_at_ms);
            CREATE TABLE IF NOT EXISTS episode_vectors (episode_id TEXT NOT NULL, task TEXT NOT NULL, model TEXT NOT NULL, prefix TEXT NOT NULL, dimension INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY(episode_id,task));
            CREATE TABLE IF NOT EXISTS delivery_sessions (agent TEXT NOT NULL, session_id TEXT NOT NULL, PRIMARY KEY(agent,session_id));
            CREATE TABLE IF NOT EXISTS live_cursors (key TEXT PRIMARY KEY, byte_offset INTEGER NOT NULL, line_count INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL);")?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
                tx.commit()?;
            }
        }
        // Added after schema version 2 without a bump, so stores created before it keep opening.
        let has_session_starts: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='session_starts')",
            [],
            |row| row.get(0),
        )?;
        if !has_session_starts {
            let _gate = write_gate();
            connection.execute_batch(
                "CREATE TABLE IF NOT EXISTS session_starts (id INTEGER PRIMARY KEY, agent TEXT NOT NULL, session_id TEXT NOT NULL, project_id TEXT, delivered_at_ms INTEGER NOT NULL, text TEXT NOT NULL);",
            )?;
        }
        // Workspace each session's hooks reported, added after schema version 2 without a bump.
        {
            let _gate = write_gate();
            connection.execute_batch(
                "CREATE TABLE IF NOT EXISTS session_workspaces (agent TEXT NOT NULL, session_id TEXT NOT NULL, cwd TEXT NOT NULL, PRIMARY KEY(agent, session_id));",
            )?;
        }
        // MCP tool calls, added after schema version 2 without a bump.
        {
            let _gate = write_gate();
            connection.execute_batch(
                "CREATE TABLE IF NOT EXISTS mcp_calls (id INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL, client TEXT NOT NULL, mcp_session TEXT NOT NULL, tool TEXT NOT NULL, arguments TEXT NOT NULL, ok INTEGER NOT NULL);",
            )?;
        }
        for column in ["result", "params", "response"] {
            let exists: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('mcp_calls') WHERE name=?1)",
                [column],
                |row| row.get(0),
            )?;
            if !exists {
                let _gate = write_gate();
                connection
                    .execute_batch(&format!("ALTER TABLE mcp_calls ADD COLUMN {column} TEXT NOT NULL DEFAULT ''"))?;
            }
        }
        // Episode full-text index, added after schema version 2 without a bump.
        let has_fts: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='episode_fts')",
            [],
            |row| row.get(0),
        )?;
        if !has_fts {
            let _gate = write_gate();
            connection.execute_batch(
                "CREATE VIRTUAL TABLE IF NOT EXISTS episode_fts USING fts5(id UNINDEXED, title, objective, summary, body, tokenize = 'unicode61 remove_diacritics 2');",
            )?;
        }
        // Columns added after schema version 2 without a bump, so stores created before them keep opening.
        for (table, column) in [("turns", "project_name"), ("session_starts", "project_name")] {
            let exists: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
                params![table, column],
                |row| row.get(0),
            )?;
            if !exists {
                let _gate = write_gate();
                connection.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))?;
            }
        }
        // Tables, jobs, LLM calls and settings of the removed features are dropped on open, without a schema bump.
        let has_memory: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='memories') OR EXISTS(SELECT 1 FROM pragma_table_info('deliveries') WHERE name='memory_id')",
            [],
            |row| row.get(0),
        )?;
        if has_memory {
            let _gate = write_gate();
            connection.execute_batch(
                "DROP TABLE IF EXISTS memory_changes;
                DROP TABLE IF EXISTS card_vectors;
                DROP TABLE IF EXISTS memories;
                DROP TABLE IF EXISTS deliveries;
                UPDATE pipeline_jobs SET stage='index',state='done',error=NULL WHERE stage='memory';
                DELETE FROM llm_calls WHERE stage IN ('memory','memory_verify');
                DELETE FROM settings WHERE key LIKE 'memory.%' OR key IN ('delivery.memory_limit','delivery.min_similarity','delivery.objective_weight','delivery.episodes_per_memory','embedding_prefixes.fact_checking','embedding_prefixes.sentence_similarity');
                DELETE FROM prompts WHERE name IN ('memory','memory_verify','delivery_memories');",
            )?;
        }
        // Episodes delivered to sessions (session-start index and prompts); added without a bump.
        let has_deliveries: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='deliveries')",
            [],
            |row| row.get(0),
        )?;
        if !has_deliveries {
            let _gate = write_gate();
            connection.execute_batch(
                "CREATE TABLE IF NOT EXISTS deliveries (id INTEGER PRIMARY KEY, agent TEXT NOT NULL, session_id TEXT NOT NULL, prompt TEXT NOT NULL, delivered_at_ms INTEGER NOT NULL, channel TEXT NOT NULL, episode_id TEXT NOT NULL, injected INTEGER NOT NULL, components TEXT);
                CREATE INDEX IF NOT EXISTS deliveries_session ON deliveries(agent, session_id);",
            )?;
        }
        // Configuration lives in the store; added after schema version 2 without a bump.
        let has_config: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='config_state')",
            [],
            |row| row.get(0),
        )?;
        if !has_config {
            let _gate = write_gate();
            connection.execute_batch(
                "CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS prompts (name TEXT PRIMARY KEY, content TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS config_state (id INTEGER PRIMARY KEY CHECK(id=1), rev INTEGER NOT NULL);
                INSERT OR IGNORE INTO config_state(id, rev) VALUES(1, 0);",
            )?;
        }
        // The one-time import of config.toml is gone, and so is its marker; dropped without a bump.
        let has_legacy_marker: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('config_state') WHERE name='legacy_imported')",
            [],
            |row| row.get(0),
        )?;
        if has_legacy_marker {
            let _gate = write_gate();
            connection.execute_batch("ALTER TABLE config_state DROP COLUMN legacy_imported;")?;
        }
        // The objective_document stage became index, and its setting moved with it; added without a bump.
        let has_old_stage: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pipeline_jobs WHERE stage='objective_document') OR EXISTS(SELECT 1 FROM settings WHERE key='objective_document.enabled')",
            [],
            |row| row.get(0),
        )?;
        if has_old_stage {
            let _gate = write_gate();
            connection.execute_batch(
                "UPDATE pipeline_jobs SET stage='index' WHERE stage='objective_document';
                INSERT OR REPLACE INTO settings(key, value) SELECT 'index.enabled', value FROM settings WHERE key='objective_document.enabled';
                DELETE FROM settings WHERE key='objective_document.enabled';",
            )?;
        }
        let mode: String = connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            let _gate = write_gate();
            connection.pragma_update(None, "journal_mode", "WAL")?;
        }
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        Ok(Self { connection })
    }
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Re-keys turns and events whose project is still a path key from before the identity scheme.
    /// Each such event is resolved from its own cwd, on the machine of its turn; a turn takes the key of its
    /// first event that has one. Without a cwd or an answer, the path is kept as a `legacy:` key.
    /// Returns the number of turns re-keyed.
    pub fn migrate_project_keys(
        &mut self,
        resolve: &dyn Fn(&str, &str) -> Option<(String, String)>,
    ) -> rusqlite::Result<usize> {
        // A turn is stale when its project is a path, or missing while one of its events knows the cwd.
        let keys = PROJECT_KEY_PREFIXES.iter().map(|prefix| format!("project_id LIKE '{prefix}%'")).collect::<Vec<_>>();
        let stale: Vec<(String, String, Option<String>)> = {
            let mut stmt = self.connection.prepare(&format!(
                "SELECT id, machine, project_id FROM turns WHERE (project_id IS NOT NULL AND NOT ({})) OR (project_id IS NULL AND EXISTS (SELECT 1 FROM turn_events te JOIN events ev ON ev.source_key=te.source_key WHERE te.turn_id=turns.id AND coalesce(json_extract(ev.data,'$.cwd'),'')<>''))",
                keys.join(" OR ")
            ))?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if stale.is_empty() {
            return Ok(0);
        }
        let (_gate, tx) = self.write_transaction()?;
        for (turn_id, machine, old_key) in &stale {
            let sources: Vec<String> = {
                let mut stmt = tx.prepare("SELECT source_key FROM turn_events WHERE turn_id=?1 ORDER BY position")?;
                stmt.query_map([turn_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            let mut turn_project: Option<(String, Option<String>)> = None;
            for source_key in sources {
                let data: String =
                    tx.query_row("SELECT data FROM events WHERE source_key=?1", [&source_key], |r| r.get(0))?;
                let mut event: TranscriptEvent = serde_json::from_str(&data)
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, e.into()))?;
                if event.project_id.as_deref().is_none_or(|key| !is_project_key(key)) {
                    let resolved =
                        event.cwd.as_deref().filter(|cwd| !cwd.is_empty()).and_then(|cwd| resolve(cwd, machine));
                    let target = match (resolved, event.project_id.as_deref()) {
                        (Some((key, name)), _) => Some((key, Some(name))),
                        (None, Some(old)) => Some(legacy_project(old)),
                        (None, None) => None,
                    };
                    if let Some((key, name)) = target {
                        event.project_id = Some(key);
                        event.project_name = name;
                        let json = serde_json::to_string(&event)
                            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
                        tx.execute("UPDATE events SET data=?1 WHERE source_key=?2", params![json, source_key])?;
                    }
                }
                if turn_project.is_none()
                    && let Some(key) = &event.project_id
                {
                    turn_project = Some((key.clone(), event.project_name.clone()));
                }
            }
            let Some((key, name)) = turn_project.or_else(|| old_key.as_deref().map(legacy_project)) else { continue };
            tx.execute("UPDATE turns SET project_id=?1, project_name=?2 WHERE id=?3", params![key, name, turn_id])?;
        }
        tx.commit()?;
        Ok(stale.len())
    }
    pub fn set_session_workspace(&self, agent: &str, session_id: &str, cwd: &str) -> rusqlite::Result<()> {
        let _gate = write_gate();
        self.connection.execute(
            "INSERT INTO session_workspaces(agent, session_id, cwd) VALUES (?1, ?2, ?3) ON CONFLICT(agent, session_id) DO UPDATE SET cwd=excluded.cwd",
            params![agent, session_id, cwd],
        )?;
        Ok(())
    }

    pub fn session_workspace(&self, agent: &str, session_id: &str) -> rusqlite::Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT cwd FROM session_workspaces WHERE agent=?1 AND session_id=?2",
                params![agent, session_id],
                |row| row.get(0),
            )
            .optional()
    }

    /// Gives a project to stored events that have none, from the same events read again.
    pub fn fill_missing_projects(&mut self, events: &[TranscriptEvent]) -> rusqlite::Result<usize> {
        let (_gate, tx) = self.write_transaction()?;
        let mut filled = 0;
        {
            let mut stmt = tx.prepare("UPDATE events SET data=json_set(data, '$.cwd', ?2, '$.project_id', ?3, '$.project_name', ?4) WHERE source_key=?1 AND json_extract(data, '$.project_id') IS NULL")?;
            for event in events.iter().filter(|event| event.project_id.is_some()) {
                filled += stmt.execute(params![event.source_key, event.cwd, event.project_id, event.project_name])?;
            }
        }
        tx.commit()?;
        Ok(filled)
    }

    /// Gives a session's events without a project the one recorded when its episode index was delivered.
    pub fn fill_from_session_start(&mut self, agent: &str, session_id: &str) -> rusqlite::Result<usize> {
        let (_gate, tx) = self.write_transaction()?;
        let filled = tx.execute(
            "UPDATE events SET data=json_set(events.data, '$.project_id', s.project_id, '$.project_name', s.project_name) FROM (SELECT project_id, project_name FROM session_starts WHERE agent=?1 AND session_id=?2 AND project_id IS NOT NULL ORDER BY id DESC LIMIT 1) AS s WHERE events.agent=?1 AND events.session_id=?2 AND json_extract(events.data, '$.project_id') IS NULL",
            params![agent, session_id],
        )?;
        tx.commit()?;
        Ok(filled)
    }

    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }
    pub fn append(&mut self, events: &[TranscriptEvent]) -> rusqlite::Result<usize> {
        let mut inserted = 0;
        for chunk in events.chunks(500) {
            inserted += self.append_chunk(chunk)?;
        }
        Ok(inserted)
    }

    fn append_chunk(&mut self, events: &[TranscriptEvent]) -> rusqlite::Result<usize> {
        let (_gate, tx) = self.write_transaction()?;
        let mut inserted = 0;
        {
            let mut stmt = tx.prepare("INSERT OR IGNORE INTO events(source_key, agent, session_id, occurred_at_ms, kind, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
            for event in events {
                inserted += stmt.execute(params![
                    event.source_key,
                    event.agent,
                    event.session_id,
                    event.occurred_at_ms,
                    format!("{:?}", event.kind),
                    serde_json::to_string(event).map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?
                ])?;
            }
        }
        tx.commit()?;
        Ok(inserted)
    }
    pub fn count(&self) -> rusqlite::Result<i64> {
        self.connection.query_row("SELECT count(*) FROM events", [], |r| r.get(0))
    }
    pub fn events(&self) -> rusqlite::Result<Vec<TranscriptEvent>> {
        let mut stmt = self.connection.prepare("SELECT data FROM events ORDER BY seq")?;
        stmt.query_map([], |r| {
            let data: String = r.get(0)?;
            serde_json::from_str(&data)
                .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, e.into()))
        })?
        .collect()
    }

    /// Atomically replaces projections; the append-only log remains intact.
    pub fn replace_turns(&mut self, turns: &[Turn]) -> rusqlite::Result<()> {
        let (_gate, tx) = self.write_transaction()?;
        let previous: std::collections::HashMap<String, Vec<String>> = {
            let mut map: std::collections::HashMap<String, Vec<String>> = tx
                .prepare("SELECT id FROM turns")?
                .query_map([], |r| r.get::<_, String>(0))?
                .map(|id| id.map(|id| (id, Vec::new())))
                .collect::<rusqlite::Result<_>>()?;
            let mut stmt = tx.prepare("SELECT turn_id,source_key FROM turn_events ORDER BY turn_id,position")?;
            for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (id, key) = row?;
                map.entry(id).or_default().push(key);
            }
            map
        };
        let previous_chains: Vec<(String, String, i64, bool, Option<String>)> = {
            let mut stmt = tx.prepare("SELECT turn_id,chain_id,position,continuation,reason FROM chains")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0, r.get(4)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let current: std::collections::HashMap<&str, &Vec<String>> =
            turns.iter().map(|turn| (turn.id.as_str(), &turn.event_source_keys)).collect();
        let changed: std::collections::HashSet<&str> = previous
            .iter()
            .filter(|(id, keys)| current.get(id.as_str()).is_none_or(|now| *now != *keys))
            .map(|(id, _)| id.as_str())
            .collect();
        let mut reset_from = std::collections::HashMap::<&str, i64>::new();
        for (turn_id, chain_id, position, _, _) in &previous_chains {
            if changed.contains(turn_id.as_str()) {
                reset_from.entry(chain_id).and_modify(|first| *first = (*first).min(*position)).or_insert(*position);
            }
        }
        let reset_members: std::collections::HashSet<&str> = previous_chains
            .iter()
            .filter(|(_, chain_id, position, _, _)| {
                reset_from.get(chain_id.as_str()).is_some_and(|first| position >= first)
            })
            .map(|(turn_id, _, _, _, _)| turn_id.as_str())
            .collect();
        tx.execute("DELETE FROM turn_events", [])?;
        tx.execute("DELETE FROM turns", [])?;
        tx.execute("DELETE FROM unsegmented_events", [])?;
        {
            let mut turn_stmt = tx.prepare("INSERT INTO turns(id,agent,session_id,project_id,project_name,machine,started_at_ms,ended_at_ms,end_reason) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)")?;
            let mut event_stmt =
                tx.prepare("INSERT INTO turn_events(turn_id,source_key,position) VALUES (?1,?2,?3)")?;
            for turn in turns {
                turn_stmt.execute(params![
                    turn.id,
                    turn.agent,
                    turn.session_id,
                    turn.project_id,
                    turn.project_name,
                    turn.machine,
                    turn.started_at_ms,
                    turn.ended_at_ms,
                    turn.end.as_str()
                ])?;
                for (position, source_key) in turn.event_source_keys.iter().enumerate() {
                    event_stmt.execute(params![turn.id, source_key, position])?;
                }
            }
        }
        for (turn_id, chain_id, position, continuation, reason) in &previous_chains {
            if !reset_members.contains(turn_id.as_str())
                && current.get(turn_id.as_str()).is_some_and(|keys| previous.get(turn_id) == Some(*keys))
            {
                tx.execute(
                    "INSERT INTO chains(turn_id,chain_id,position,continuation,reason) VALUES(?1,?2,?3,?4,?5)",
                    params![turn_id, chain_id, position, continuation, reason],
                )?;
            }
        }
        for chain_id in reset_from.keys() {
            forget_episode(&tx, chain_id)?;
            tx.execute("UPDATE pipeline_jobs SET stage='chain',state='waiting',error=NULL,attempts=0,infra_attempts=0 WHERE turn_id=?1", [chain_id])?;
        }
        for turn_id in &reset_members {
            if current.contains_key(turn_id) {
                tx.execute("UPDATE pipeline_jobs SET stage='chain',state='ready',error=NULL,attempts=0,infra_attempts=0 WHERE turn_id=?1", [turn_id])?;
            }
        }
        // Removed turns count as changed too: their episodes go with them.
        for turn_id in &changed {
            forget_episode(&tx, turn_id)?;
            if current.contains_key(turn_id) {
                tx.execute(
                    "UPDATE pipeline_jobs SET stage='chain',state='ready',error=NULL,attempts=0,infra_attempts=0 WHERE turn_id=?1",
                    [turn_id],
                )?;
            }
        }
        tx.execute("DELETE FROM pipeline_jobs WHERE turn_id NOT IN (SELECT id FROM turns)", [])?;
        tx.execute("INSERT INTO unsegmented_events(source_key,reason) SELECT e.source_key,'no_user_input' FROM events e LEFT JOIN turn_events te ON te.source_key=e.source_key WHERE te.source_key IS NULL", [])?;
        tx.commit()
    }

    pub fn enqueue_turns(&mut self, origin: &str, now_ms: i64) -> rusqlite::Result<()> {
        self.write("INSERT OR IGNORE INTO pipeline_jobs(turn_id,stage,origin,state,updated_at_ms) SELECT id,'chain',?1,'ready',?2 FROM turns WHERE end_reason != 'inactivity' OR ended_at_ms <= ?2", params![origin,now_ms])?;
        Ok(())
    }
    pub fn recover_running(&mut self) -> rusqlite::Result<()> {
        self.write("UPDATE pipeline_jobs SET state='ready' WHERE state='running'", [])?;
        Ok(())
    }
    pub fn claim_job(
        &mut self,
        import_priority: i64,
        live_priority: i64,
        now_ms: i64,
    ) -> rusqlite::Result<Option<Job>> {
        with_busy_retry(|| self.claim_job_once(import_priority, live_priority, now_ms))
    }

    fn claim_job_once(
        &mut self,
        import_priority: i64,
        live_priority: i64,
        now_ms: i64,
    ) -> rusqlite::Result<Option<Job>> {
        let (_gate, tx) = self.write_transaction()?;
        let found = {
            let mut stmt = tx.prepare("SELECT j.turn_id,j.stage FROM pipeline_jobs j JOIN turns t ON t.id=j.turn_id WHERE
              (j.stage != 'chain' OR NOT EXISTS (
                SELECT 1 FROM turns prev
                WHERE prev.agent=t.agent AND prev.session_id=t.session_id
                  AND (prev.started_at_ms<t.started_at_ms OR (prev.started_at_ms=t.started_at_ms AND prev.id<t.id))
                  AND NOT EXISTS (SELECT 1 FROM chains pc WHERE pc.turn_id=prev.id)
                  AND NOT EXISTS (SELECT 1 FROM pipeline_jobs pj WHERE pj.turn_id=prev.id AND pj.state='skipped')
              )) AND (j.state='ready' OR (j.state='paused' AND j.updated_at_ms<=?3)) ORDER BY CASE j.origin WHEN 'import' THEN ?1 ELSE ?2 END DESC, t.started_at_ms, j.turn_id LIMIT 1")?;
            stmt.query_row(params![import_priority, live_priority, now_ms], |r| {
                Ok(Job { turn_id: r.get(0)?, stage: r.get(1)? })
            })
            .optional()?
        };
        if let Some(job) = &found {
            tx.execute("UPDATE pipeline_jobs SET state='running' WHERE turn_id=?1", [&job.turn_id])?;
        }
        tx.commit()?;
        Ok(found)
    }
    /// Turn metadata only (no events; `event_source_keys` is empty).
    pub fn turn_header(&self, id: &str) -> rusqlite::Result<Option<Turn>> {
        self.connection.query_row("SELECT agent,session_id,project_id,project_name,machine,started_at_ms,ended_at_ms,end_reason FROM turns WHERE id=?1", [id], |r| {
            let end: String = r.get(7)?;
            Ok(Turn { id:id.into(), agent:r.get(0)?, session_id:r.get(1)?, project_id:r.get(2)?, project_name:r.get(3)?, machine:r.get(4)?, started_at_ms:r.get(5)?, ended_at_ms:r.get(6)?, end:match end.as_str() {"next_input"=>TurnEnd::NextInput,"session_end"=>TurnEnd::SessionEnd,_=>TurnEnd::Inactivity}, event_source_keys:vec![] })
        }).optional()
    }

    pub fn previous_turn_id(&self, turn: &Turn) -> rusqlite::Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT id FROM turns WHERE agent=?1 AND session_id=?2 AND
             (started_at_ms<?3 OR (started_at_ms=?3 AND id<?4))
             ORDER BY started_at_ms DESC,id DESC LIMIT 1",
                params![turn.agent, turn.session_id, turn.started_at_ms, turn.id],
                |r| r.get(0),
            )
            .optional()
    }

    pub fn chain_info(&self, turn_id: &str) -> rusqlite::Result<Option<ChainInfo>> {
        self.connection
            .query_row("SELECT chain_id,position,continuation,reason FROM chains WHERE turn_id=?1", [turn_id], |r| {
                Ok(ChainInfo {
                    chain_id: r.get(0)?,
                    position: r.get(1)?,
                    continuation: r.get::<_, i64>(2)? != 0,
                    reason: r.get(3)?,
                })
            })
            .optional()
    }

    pub fn chain_members(&self, chain_id: &str) -> rusqlite::Result<Vec<Turn>> {
        let mut stmt = self.connection.prepare("SELECT turn_id FROM chains WHERE chain_id=?1 ORDER BY position")?;
        let ids: Vec<String> = stmt.query_map([chain_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        ids.into_iter().map(|id| self.turn_header(&id).map(Option::unwrap)).collect()
    }

    pub fn save_chain(&mut self, turn: &Turn, continuation: bool, reason: &str, now_ms: i64) -> rusqlite::Result<()> {
        with_busy_retry(|| self.save_chain_once(turn, continuation, reason, now_ms))
    }

    fn save_chain_once(&mut self, turn: &Turn, continuation: bool, reason: &str, now_ms: i64) -> rusqlite::Result<()> {
        let (_gate, tx) = self.write_transaction()?;
        let previous: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT id,end_reason,ended_at_ms FROM turns WHERE agent=?1 AND session_id=?2 AND
             (started_at_ms<?3 OR (started_at_ms=?3 AND id<?4)) ORDER BY started_at_ms DESC,id DESC LIMIT 1",
                params![turn.agent, turn.session_id, turn.started_at_ms, turn.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let previous_chain: Option<ChainInfo> = tx
            .query_row(
                "SELECT c.chain_id,c.position,c.continuation,c.reason FROM chains c JOIN turns t ON t.id=c.turn_id
             WHERE t.agent=?1 AND t.session_id=?2 AND
             (t.started_at_ms<?3 OR (t.started_at_ms=?3 AND t.id<?4))
             ORDER BY t.started_at_ms DESC,t.id DESC LIMIT 1",
                params![turn.agent, turn.session_id, turn.started_at_ms, turn.id],
                |r| {
                    Ok(ChainInfo {
                        chain_id: r.get(0)?,
                        position: r.get(1)?,
                        continuation: r.get::<_, i64>(2)? != 0,
                        reason: r.get(3)?,
                    })
                },
            )
            .optional()?;
        let direct_previous_chain = if let Some((id, _, _)) = &previous {
            tx.query_row("SELECT 1 FROM chains WHERE turn_id=?1", [id], |r| r.get::<_, i64>(0)).optional()?.is_some()
        } else {
            false
        };
        if let Some((previous_id, _, _)) = &previous
            && continuation
            && !direct_previous_chain
        {
            let skipped = tx
                .query_row("SELECT state FROM pipeline_jobs WHERE turn_id=?1", [previous_id], |r| r.get::<_, String>(0))
                .optional()?
                .as_deref()
                == Some("skipped");
            if !skipped {
                return Err(rusqlite::Error::InvalidQuery);
            }
        }
        let can_continue = continuation
            && direct_previous_chain
            && previous
                .as_ref()
                .is_some_and(|(_, end, ended)| end != "session_end" && !(end == "inactivity" && *ended <= now_ms));
        let mut merged = false;
        let (chain_id, position) = if can_continue {
            let info = previous_chain.as_ref().ok_or(rusqlite::Error::InvalidQuery)?;
            merged = tx.execute(
                "UPDATE pipeline_jobs SET stage='chain',state='waiting',error=NULL,attempts=0,infra_attempts=0
                 WHERE turn_id=?1 AND ((stage='chain' AND state='waiting') OR (stage='extract' AND state IN ('ready','paused')))",
                [&info.chain_id],
            )? == 1;
            if merged { (info.chain_id.clone(), info.position + 1) } else { (turn.id.clone(), 0) }
        } else {
            (turn.id.clone(), 0)
        };
        tx.execute(
            "INSERT INTO chains(turn_id,chain_id,position,continuation,reason) VALUES(?1,?2,?3,?4,?5)",
            params![turn.id, chain_id, position, merged, reason],
        )?;
        if merged {
            tx.execute(
                "UPDATE pipeline_jobs SET state='done',error=?2 WHERE turn_id=?1",
                params![turn.id, format!("merged into {chain_id}")],
            )?;
            forget_episode(&tx, &chain_id)?;
        } else {
            tx.execute("UPDATE pipeline_jobs SET stage='chain',state='waiting' WHERE turn_id=?1", [&turn.id])?;
            if let Some(info) = previous_chain {
                tx.execute("UPDATE pipeline_jobs SET stage='extract',state='ready',error=NULL WHERE turn_id=?1 AND stage='chain' AND state='waiting'", [info.chain_id])?;
            }
        }
        if turn.end == TurnEnd::SessionEnd || (turn.end == TurnEnd::Inactivity && turn.ended_at_ms <= now_ms) {
            tx.execute(
                "UPDATE pipeline_jobs SET stage='extract',state='ready',error=NULL WHERE turn_id=?1 AND stage='chain'",
                [&chain_id],
            )?;
        }
        tx.commit()
    }

    pub fn turn_individual_with_events(&self, id: &str) -> rusqlite::Result<Option<(Turn, Vec<TranscriptEvent>)>> {
        let turn = self.turn_header(id)?;
        let Some(mut turn) = turn else { return Ok(None) };
        let mut stmt = self.connection.prepare("SELECT e.data FROM turn_events te JOIN events e ON e.source_key=te.source_key WHERE te.turn_id=?1 ORDER BY te.position")?;
        let events: Vec<TranscriptEvent> = stmt
            .query_map([id], |r| {
                let data: String = r.get(0)?;
                serde_json::from_str(&data)
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, e.into()))
            })?
            .collect::<rusqlite::Result<_>>()?;
        turn.event_source_keys = events.iter().map(|e| e.source_key.clone()).collect();
        Ok(Some((turn, events)))
    }
    pub fn turn_with_events(&self, id: &str) -> rusqlite::Result<Option<(Turn, Vec<TranscriptEvent>)>> {
        let Some((mut first, mut events)) = self.turn_individual_with_events(id)? else { return Ok(None) };
        if self.chain_info(id)?.is_some_and(|info| info.position == 0) {
            for member in self.chain_members(id)?.into_iter().skip(1) {
                if let Some((_, more)) = self.turn_individual_with_events(&member.id)? {
                    first.ended_at_ms = member.ended_at_ms;
                    first.end = member.end;
                    events.extend(more);
                }
            }
            first.event_source_keys = events.iter().map(|event| event.source_key.clone()).collect();
        }
        Ok(Some((first, events)))
    }

    pub fn save_episode(&mut self, id: &str, episode: &Episode) -> rusqlite::Result<()> {
        with_busy_retry(|| self.save_episode_once(id, episode))
    }

    fn save_episode_once(&mut self, id: &str, episode: &Episode) -> rusqlite::Result<()> {
        self.write(
            "INSERT INTO episodes(id,turn_id,title,objective,summary,body) VALUES(?1,?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET title=excluded.title, objective=excluded.objective, summary=excluded.summary, body=excluded.body",
            params![id, episode.title, episode.objective, episode.summary, episode.body],
        )?;
        self.write(
            "UPDATE pipeline_jobs SET stage='index',state='ready',error=NULL,infra_attempts=0 WHERE turn_id=?1",
            [id],
        )?;
        Ok(())
    }
    /// Writes an episode's index in one transaction, replacing an earlier one: the objective vector, one vector
    /// per section (task `section:{n}`) and the full-text row. The job is done when it commits.
    pub fn save_index(
        &mut self,
        id: &str,
        objective: &Vector,
        sections: &[Vector],
        episode: &Episode,
    ) -> rusqlite::Result<()> {
        with_busy_retry(|| self.save_index_once(id, objective, sections, episode))
    }

    fn save_index_once(
        &mut self,
        id: &str,
        objective: &Vector,
        sections: &[Vector],
        episode: &Episode,
    ) -> rusqlite::Result<()> {
        let (_gate, tx) = self.write_transaction()?;
        put_vector(&tx, id, "objective_document", objective)?;
        tx.execute("DELETE FROM episode_vectors WHERE episode_id=?1 AND task LIKE 'section:%'", [id])?;
        for (position, vector) in sections.iter().enumerate() {
            put_vector(&tx, id, &format!("section:{position}"), vector)?;
        }
        tx.execute("DELETE FROM episode_fts WHERE id=?1", [id])?;
        tx.execute(
            "INSERT INTO episode_fts(id,title,objective,summary,body) VALUES(?1,?2,?3,?4,?5)",
            params![id, episode.title, episode.objective, episode.summary, episode.body],
        )?;
        tx.execute(
            "UPDATE pipeline_jobs SET stage='done',state='done',error=NULL,infra_attempts=0 WHERE turn_id=?1",
            [id],
        )?;
        tx.commit()
    }

    /// Queues the index stage, with import priority, for done episodes without a full-text row or whose sections
    /// have no vectors. An episode without sections needs only its full-text row. Returns the number queued.
    pub fn queue_index_backfill(&mut self, now_ms: i64) -> rusqlite::Result<usize> {
        let (_gate, tx) = self.write_transaction()?;
        let candidates: Vec<(String, Episode, bool)> = {
            let mut stmt = tx.prepare(
                "SELECT e.id, e.title, e.objective, e.summary, e.body, e.id NOT IN (SELECT id FROM episode_fts)
                 FROM episodes e JOIN pipeline_jobs j ON j.turn_id=e.turn_id
                 WHERE j.state='done' AND (e.id NOT IN (SELECT id FROM episode_fts)
                    OR NOT EXISTS (SELECT 1 FROM episode_vectors v WHERE v.episode_id=e.id AND v.task LIKE 'section:%'))",
            )?;
            let rows = stmt.query_map([], |r| {
                let episode = Episode { title: r.get(1)?, objective: r.get(2)?, summary: r.get(3)?, body: r.get(4)? };
                Ok((r.get(0)?, episode, r.get::<_, i64>(5)? != 0))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut queued = 0;
        for (id, episode, fts_missing) in candidates {
            if fts_missing || !episode.sections().is_empty() {
                tx.execute(
                    "UPDATE pipeline_jobs SET stage='index',state='ready',origin='import',error=NULL,attempts=0,infra_attempts=0,updated_at_ms=?2 WHERE turn_id=?1",
                    params![id, now_ms],
                )?;
                queued += 1;
            }
        }
        tx.commit()?;
        Ok(queued)
    }
    /// State of the turn's pipeline job, if any.
    pub fn job_state(&self, id: &str) -> rusqlite::Result<Option<String>> {
        self.connection.query_row("SELECT state FROM pipeline_jobs WHERE turn_id=?1", [id], |r| r.get(0)).optional()
    }
    pub fn job_stage(&self, id: &str) -> rusqlite::Result<Option<String>> {
        self.connection.query_row("SELECT stage FROM pipeline_jobs WHERE turn_id=?1", [id], |r| r.get(0)).optional()
    }
    pub fn episode(&self, id: &str) -> rusqlite::Result<Option<Episode>> {
        self.connection
            .query_row("SELECT title, objective, summary, body FROM episodes WHERE turn_id=?1", [id], |r| {
                let title: String = r.get(0)?;
                let objective: String = r.get(1)?;
                let summary: String = r.get(2)?;
                let body: String = r.get(3)?;
                Ok(Episode { title, objective, summary, body })
            })
            .optional()
    }
    pub fn save_vector(&mut self, id: &str, task: &str, vector: &Vector, next: &str) -> rusqlite::Result<()> {
        with_busy_retry(|| self.save_vector_once(id, task, vector, next))
    }

    fn save_vector_once(&mut self, id: &str, task: &str, vector: &Vector, next: &str) -> rusqlite::Result<()> {
        let (_gate, tx) = self.write_transaction()?;
        put_vector(&tx, id, task, vector)?;
        tx.execute(
            "UPDATE pipeline_jobs SET stage=?2,state=?3,error=NULL,infra_attempts=0 WHERE turn_id=?1",
            params![id, next, if next == "done" { "done" } else { "ready" }],
        )?;
        tx.commit()
    }
    /// Infrastructure failure: job pauses and resumes automatically, without consuming attempts.
    pub fn fail_job(&mut self, id: &str, error: &str, retry_at_ms: i64) -> rusqlite::Result<()> {
        with_busy_retry(|| {
            self.write(
                "UPDATE pipeline_jobs SET state='paused',error=?2,updated_at_ms=?3 WHERE turn_id=?1",
                params![id, error, retry_at_ms],
            )
        })?;
        Ok(())
    }

    /// Restore a claimed job after local database contention without consuming an attempt.
    pub fn release_job(&mut self, id: &str) -> rusqlite::Result<()> {
        with_busy_retry(|| {
            self.write("UPDATE pipeline_jobs SET state='ready' WHERE turn_id=?1 AND state='running'", [id])
        })?;
        Ok(())
    }

    /// Infrastructure failure with healthy server (turn-specific): counts an infra attempt.
    /// Upon reaching `max_infra_attempts`, job transitions to `review`.
    pub fn fail_job_infra(
        &mut self,
        id: &str,
        error: &str,
        retry_at_ms: i64,
        max_infra_attempts: u32,
        now_ms: i64,
    ) -> rusqlite::Result<JobState> {
        with_busy_retry(|| self.fail_job_infra_once(id, error, retry_at_ms, max_infra_attempts, now_ms))
    }

    fn fail_job_infra_once(
        &mut self,
        id: &str,
        error: &str,
        retry_at_ms: i64,
        max_infra_attempts: u32,
        now_ms: i64,
    ) -> rusqlite::Result<JobState> {
        let (_gate, tx) = self.write_transaction()?;
        let count: i64 = tx
            .query_row("SELECT infra_attempts FROM pipeline_jobs WHERE turn_id=?1", [id], |r| r.get(0))
            .optional()?
            .unwrap_or(0)
            + 1;
        let review = count >= i64::from(max_infra_attempts);
        let message = if review {
            format!("{INFRA_REVIEW_PREFIX} ({count}/{max_infra_attempts}); último erro: {error}")
        } else {
            error.to_string()
        };
        tx.execute(
            "UPDATE pipeline_jobs SET state=?2,error=?3,infra_attempts=?4,updated_at_ms=?5 WHERE turn_id=?1",
            params![
                id,
                if review { "review" } else { "paused" },
                message,
                count,
                if review { now_ms } else { retry_at_ms }
            ],
        )?;
        tx.commit()?;
        Ok(if review { JobState::Review } else { JobState::Paused })
    }

    /// Content failure: counts an attempt. Upon reaching `max_attempts`, job transitions to
    /// `review` and stops being reprocessed until a human decides. Returns the new state.
    pub fn fail_job_content(
        &mut self,
        id: &str,
        error: &str,
        retry_at_ms: i64,
        max_attempts: u32,
        now_ms: i64,
    ) -> rusqlite::Result<JobState> {
        with_busy_retry(|| self.fail_job_content_once(id, error, retry_at_ms, max_attempts, now_ms))
    }

    fn fail_job_content_once(
        &mut self,
        id: &str,
        error: &str,
        retry_at_ms: i64,
        max_attempts: u32,
        now_ms: i64,
    ) -> rusqlite::Result<JobState> {
        let (_gate, tx) = self.write_transaction()?;
        let attempts: i64 = tx
            .query_row("SELECT attempts FROM pipeline_jobs WHERE turn_id=?1", [id], |r| r.get(0))
            .optional()?
            .unwrap_or(0)
            + 1;
        let review = attempts >= i64::from(max_attempts);
        tx.execute(
            "UPDATE pipeline_jobs SET state=?2,error=?3,attempts=?4,updated_at_ms=?5 WHERE turn_id=?1",
            params![
                id,
                if review { "review" } else { "paused" },
                error,
                attempts,
                if review { now_ms } else { retry_at_ms }
            ],
        )?;
        tx.commit()?;
        Ok(if review { JobState::Review } else { JobState::Paused })
    }

    /// Retry manually: resets to `ready` and clears attempts.
    pub fn retry_job(&mut self, id: &str) -> rusqlite::Result<bool> {
        Ok(self.write(
            "UPDATE pipeline_jobs SET state='ready',error=NULL,attempts=0,infra_attempts=0 WHERE turn_id=?1 AND state IN ('paused','error','review')",
            [id],
        )? > 0)
    }

    /// Discard turn: final state `skipped`, never reprocessed again.
    pub fn skip_job(&mut self, id: &str) -> rusqlite::Result<bool> {
        Ok(self.write(
            "UPDATE pipeline_jobs SET state='skipped' WHERE turn_id=?1 AND state IN ('paused','error','review')",
            [id],
        )? > 0)
    }

    /// Discard a chain with nothing worth an episode: final state `skipped`, with the reason as its error.
    pub fn skip_trivial_job(&mut self, id: &str, reason: &str) -> rusqlite::Result<()> {
        self.write("UPDATE pipeline_jobs SET state='skipped',error=?2 WHERE turn_id=?1", params![id, reason])?;
        Ok(())
    }

    /// Jobs awaiting human decision, oldest to newest.
    pub fn review_jobs(&self) -> rusqlite::Result<Vec<ReviewJob>> {
        let mut stmt = self.connection.prepare(
            "SELECT turn_id,stage,COALESCE(error,''),attempts,updated_at_ms,infra_attempts FROM pipeline_jobs WHERE state='review' ORDER BY updated_at_ms,turn_id",
        )?;
        stmt.query_map([], |r| {
            Ok(ReviewJob {
                turn_id: r.get(0)?,
                stage: r.get(1)?,
                error: r.get(2)?,
                attempts: r.get(3)?,
                updated_at_ms: r.get(4)?,
                infra_attempts: r.get(5)?,
            })
        })?
        .collect()
    }

    pub fn review_job(&self, id: &str) -> rusqlite::Result<Option<ReviewJob>> {
        Ok(self.review_jobs()?.into_iter().find(|job| job.turn_id == id))
    }

    /// Content attempts consumed, by turn.
    pub fn job_attempts(&self) -> rusqlite::Result<std::collections::HashMap<String, i64>> {
        let mut stmt = self.connection.prepare("SELECT turn_id,attempts FROM pipeline_jobs WHERE attempts>0")?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?.collect()
    }

    /// Turn-specific infrastructure failures already counted, by turn.
    pub fn job_infra_attempts(&self) -> rusqlite::Result<std::collections::HashMap<String, i64>> {
        let mut stmt =
            self.connection.prepare("SELECT turn_id,infra_attempts FROM pipeline_jobs WHERE infra_attempts>0")?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?.collect()
    }

    pub fn job_counts(&self) -> rusqlite::Result<std::collections::BTreeMap<String, i64>> {
        let mut stmt = self.connection.prepare("SELECT state,count(*) FROM pipeline_jobs GROUP BY state")?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?.collect()
    }

    pub fn last_embedding_info(&self) -> rusqlite::Result<Option<(String, String, usize)>> {
        self.connection
            .query_row("SELECT model,prefix,dimension FROM episode_vectors ORDER BY rowid DESC LIMIT 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as usize))
            })
            .optional()
    }

    pub fn record_session_start(
        &self,
        agent: &str,
        session: &str,
        at_ms: i64,
        project: Option<(&str, &str)>,
        text: &str,
    ) -> rusqlite::Result<()> {
        let (project_id, project_name) = project.unzip();
        self.write(
            "INSERT INTO session_starts(agent,session_id,project_id,project_name,delivered_at_ms,text) VALUES(?1,?2,?3,?4,?5,?6)",
            params![agent, session, project_id, project_name, at_ms, text],
        )?;
        Ok(())
    }
    pub fn list_session_starts(&self, limit: usize) -> rusqlite::Result<Vec<SessionStartRow>> {
        let mut stmt = self.connection.prepare(
            "SELECT id, agent, session_id, project_id, project_name, delivered_at_ms, text
             FROM session_starts
             ORDER BY delivered_at_ms DESC, id DESC
             LIMIT ?1",
        )?;
        stmt.query_map([limit], |r| {
            Ok(SessionStartRow {
                id: r.get(0)?,
                agent: r.get(1)?,
                session_id: r.get(2)?,
                project_id: r.get(3)?,
                project_name: r.get(4)?,
                delivered_at_ms: r.get(5)?,
                text: r.get(6)?,
            })
        })?
        .collect()
    }
    /// Records `call`; its `id` is assigned by the database.
    pub fn record_mcp_call(&self, call: &McpCallRow) -> rusqlite::Result<()> {
        self.write(
            "INSERT INTO mcp_calls(at_ms,client,mcp_session,tool,arguments,ok,result,params,response) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                call.at_ms,
                call.client,
                call.mcp_session,
                call.tool,
                call.arguments,
                call.ok,
                call.result,
                call.params,
                call.response
            ],
        )?;
        Ok(())
    }
    pub fn list_mcp_calls(&self, limit: usize) -> rusqlite::Result<Vec<McpCallRow>> {
        let mut stmt = self.connection.prepare(
            "SELECT id, at_ms, client, mcp_session, tool, arguments, ok, result, params, response FROM mcp_calls ORDER BY at_ms DESC, id DESC LIMIT ?1",
        )?;
        stmt.query_map([limit], |r| {
            Ok(McpCallRow {
                id: r.get(0)?,
                at_ms: r.get(1)?,
                client: r.get(2)?,
                mcp_session: r.get(3)?,
                tool: r.get(4)?,
                arguments: r.get(5)?,
                ok: r.get(6)?,
                result: r.get(7)?,
                params: r.get(8)?,
                response: r.get(9)?,
            })
        })?
        .collect()
    }
    pub fn has_session_index(&self, agent: &str, session: &str) -> rusqlite::Result<bool> {
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM delivery_sessions WHERE agent=?1 AND session_id=?2",
                params![agent, session],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .is_some())
    }
    pub fn mark_session_index(&self, agent: &str, session: &str) -> rusqlite::Result<()> {
        self.write("INSERT OR IGNORE INTO delivery_sessions(agent,session_id) VALUES(?1,?2)", params![agent, session])?;
        Ok(())
    }

    pub fn episode_vectors(&self, task: &str) -> rusqlite::Result<Vec<(String, Vector)>> {
        self.read_vectors("SELECT episode_id,model,prefix,dimension,data FROM episode_vectors WHERE task=?1", [task])
    }

    /// Objective and section vectors of every episode, as `(episode id, vector)` pairs.
    pub fn index_vectors(&self) -> rusqlite::Result<Vec<(String, Vector)>> {
        self.read_vectors(
            "SELECT episode_id,model,prefix,dimension,data FROM episode_vectors WHERE task='objective_document' OR task LIKE 'section:%'",
            [],
        )
    }

    fn read_vectors(&self, sql: &str, params: impl Params) -> rusqlite::Result<Vec<(String, Vector)>> {
        let mut stmt = self.connection.prepare(sql)?;
        stmt.query_map(params, |r| {
            let raw: String = r.get(4)?;
            let values = serde_json::from_str(&raw)
                .map_err(|e| rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, e.into()))?;
            Ok((r.get(0)?, Vector { model: r.get(1)?, prefix: r.get(2)?, dimension: r.get(3)?, values }))
        })?
        .collect()
    }

    /// Every episode with the fields recall needs. Episodes without an index are included.
    pub fn recall_episodes(&self) -> rusqlite::Result<Vec<RecallEpisode>> {
        let mut stmt = self.connection.prepare(
            "SELECT t.id, t.agent, t.session_id, t.started_at_ms, t.project_id, t.project_name, t.machine, r.title, r.summary
             FROM turns t JOIN episodes r ON r.turn_id = t.id",
        )?;
        stmt.query_map([], |r| {
            Ok(RecallEpisode {
                id: r.get(0)?,
                agent: r.get(1)?,
                session_id: r.get(2)?,
                started_at_ms: r.get(3)?,
                project_id: r.get(4)?,
                project_name: r.get(5)?,
                machine: r.get(6)?,
                title: r.get(7)?,
                summary: r.get(8)?,
            })
        })?
        .collect()
    }

    /// BM25 score of every episode matching the full-text query; `weights` are the columns' weights in the
    /// order id, title, objective, summary, body. Higher is better.
    pub fn full_text_scores(&self, query: &str, weights: [f64; 5]) -> rusqlite::Result<Vec<(String, f64)>> {
        let mut stmt = self
            .connection
            .prepare("SELECT id, -bm25(episode_fts, ?2, ?3, ?4, ?5, ?6) FROM episode_fts WHERE episode_fts MATCH ?1")?;
        stmt.query_map(params![query, weights[0], weights[1], weights[2], weights[3], weights[4]], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect()
    }

    /// Logged candidates of the newest `limit` deliveries, newest first. A delivery is one prompt or one session
    /// start: its rows share agent, session, channel, time and prompt, and come out together.
    pub fn delivery_rows(&self, limit: usize, only_injected: bool) -> rusqlite::Result<Vec<DeliveryRow>> {
        let mut stmt = self.connection.prepare(
            "SELECT d.agent, d.session_id, d.prompt, d.delivered_at_ms, d.channel, d.episode_id, d.injected, d.components,
                    e.title, t.started_at_ms, t.project_id, t.project_name
             FROM deliveries d
             JOIN (SELECT agent, session_id, channel, delivered_at_ms, prompt FROM deliveries
                   GROUP BY agent, session_id, channel, delivered_at_ms, prompt
                   HAVING ?2 = 0 OR channel = 'start' OR max(injected) = 1
                   ORDER BY delivered_at_ms DESC LIMIT ?1) g
               ON d.agent = g.agent AND d.session_id = g.session_id AND d.channel = g.channel
              AND d.delivered_at_ms = g.delivered_at_ms AND d.prompt = g.prompt
             LEFT JOIN turns t ON t.id = d.episode_id
             LEFT JOIN episodes e ON e.turn_id = d.episode_id
             ORDER BY d.delivered_at_ms DESC, d.agent, d.session_id, d.channel, d.prompt, d.id",
        )?;
        stmt.query_map(rusqlite::params![limit, only_injected as i64], |r| {
            let channel: String = r.get(4)?;
            Ok(DeliveryRow {
                agent: r.get(0)?,
                session_id: r.get(1)?,
                prompt: r.get(2)?,
                delivered_at_ms: r.get(3)?,
                channel: if channel == "prompt" { DeliveryChannel::Prompt } else { DeliveryChannel::Start },
                episode_id: r.get(5)?,
                injected: r.get::<_, i64>(6)? == 1,
                components: r.get(7)?,
                title: r.get(8)?,
                started_at_ms: r.get(9)?,
                project_id: r.get(10)?,
                project_name: r.get(11)?,
            })
        })?
        .collect()
    }

    /// Prompts logged, and how many of them injected at least one episode.
    pub fn prompt_delivery_totals(&self) -> rusqlite::Result<(i64, i64)> {
        self.connection.query_row(
            "SELECT count(*), coalesce(sum(injected_any), 0) FROM (
                 SELECT max(injected) AS injected_any FROM deliveries WHERE channel = 'prompt'
                 GROUP BY agent, session_id, delivered_at_ms, prompt)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }

    /// Every injected delivery as `(agent, session id, episode id, delivered at ms)`.
    pub fn injected_deliveries(&self) -> rusqlite::Result<Vec<(String, String, String, i64)>> {
        let mut stmt = self
            .connection
            .prepare("SELECT agent, session_id, episode_id, delivered_at_ms FROM deliveries WHERE injected = 1")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect()
    }

    /// The `ToolCall` events of a session whose content mentions `get_episode`, in order.
    pub fn episode_fetch_calls(&self, agent: &str, session: &str) -> rusqlite::Result<Vec<TranscriptEvent>> {
        let mut stmt = self.connection.prepare(
            "SELECT data FROM events WHERE agent = ?1 AND session_id = ?2 AND kind = 'ToolCall' AND data LIKE '%get_episode%' ORDER BY seq",
        )?;
        stmt.query_map(params![agent, session], |r| {
            let data: String = r.get(0)?;
            serde_json::from_str(&data)
                .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, e.into()))
        })?
        .collect()
    }

    /// Episodes injected into a session so far, by any channel.
    pub fn delivered_episodes(
        &self,
        agent: &str,
        session: &str,
    ) -> rusqlite::Result<std::collections::HashSet<String>> {
        let mut stmt = self
            .connection
            .prepare("SELECT DISTINCT episode_id FROM deliveries WHERE agent=?1 AND session_id=?2 AND injected=1")?;
        stmt.query_map(params![agent, session], |r| r.get(0))?.collect()
    }

    /// Writes one row per delivered episode in a single transaction.
    pub fn record_deliveries(&mut self, rows: &[DeliveryRecord]) -> rusqlite::Result<()> {
        with_busy_retry(|| self.record_deliveries_once(rows))
    }

    fn record_deliveries_once(&mut self, rows: &[DeliveryRecord]) -> rusqlite::Result<()> {
        let (_gate, tx) = self.write_transaction()?;
        for row in rows {
            tx.execute(
                "INSERT INTO deliveries(agent,session_id,prompt,delivered_at_ms,channel,episode_id,injected,components) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    row.agent,
                    row.session_id,
                    row.prompt,
                    row.delivered_at_ms,
                    row.channel.as_str(),
                    row.episode_id,
                    row.injected,
                    row.components
                ],
            )?;
        }
        tx.commit()
    }

    pub fn list_turns(&self, limit: usize, session_id: Option<&str>) -> rusqlite::Result<Vec<Turn>> {
        let mut stmt = self.connection.prepare(
            "SELECT id, agent, session_id, project_id, project_name, machine, started_at_ms, ended_at_ms, end_reason
             FROM turns WHERE (?1 IS NULL OR session_id = ?1) ORDER BY started_at_ms DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![session_id, limit], |r| {
                let end_str: String = r.get(8)?;
                let end = match end_str.as_str() {
                    "next_input" => TurnEnd::NextInput,
                    "session_end" => TurnEnd::SessionEnd,
                    _ => TurnEnd::Inactivity,
                };
                Ok(Turn {
                    id: r.get(0)?,
                    agent: r.get(1)?,
                    session_id: r.get(2)?,
                    project_id: r.get(3)?,
                    project_name: r.get(4)?,
                    machine: r.get(5)?,
                    started_at_ms: r.get(6)?,
                    ended_at_ms: r.get(7)?,
                    end,
                    event_source_keys: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// One row per session, with filters applied before the session limit.
    pub fn list_sessions(
        &self,
        limit: usize,
        session_id: Option<&str>,
        agent: Option<&str>,
        project: Option<&str>,
    ) -> rusqlite::Result<Vec<SessionSummary>> {
        let mut stmt = self.connection.prepare(
            "WITH matching AS (
                SELECT DISTINCT session_id FROM turns
                WHERE (?1 IS NULL OR session_id = ?1)
                  AND (?2 IS NULL OR agent = ?2)
                  AND (?3 IS NULL OR project_id = ?3)
             ), totals AS (
                SELECT t.session_id, MIN(t.started_at_ms) AS started_at_ms,
                       MAX(t.ended_at_ms) AS ended_at_ms,
                       COUNT(DISTINCT t.id) AS turns_count,
                       COUNT(te.source_key) AS events_count,
                       COUNT(DISTINCT ep.turn_id) AS episodes_count
                FROM turns t
                JOIN matching m ON m.session_id = t.session_id
                LEFT JOIN turn_events te ON te.turn_id = t.id
                LEFT JOIN episodes ep ON ep.turn_id = t.id
                GROUP BY t.session_id
             )
             SELECT totals.session_id, first.agent, first.project_id, first.project_name,
                    totals.started_at_ms, totals.ended_at_ms,
                    totals.turns_count, totals.events_count, totals.episodes_count
             FROM totals
             JOIN turns first ON first.id = (
                SELECT id FROM turns WHERE session_id = totals.session_id
                ORDER BY started_at_ms, id LIMIT 1
             )
             ORDER BY totals.started_at_ms DESC, totals.session_id DESC LIMIT ?4",
        )?;
        stmt.query_map(params![session_id, agent, project, i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
            Ok(SessionSummary {
                session_id: r.get(0)?,
                agent: r.get(1)?,
                project_id: r.get(2)?,
                project_name: r.get(3)?,
                started_at_ms: r.get(4)?,
                ended_at_ms: r.get(5)?,
                turns_count: r.get(6)?,
                events_count: r.get(7)?,
                episodes_count: r.get(8)?,
            })
        })?
        .collect()
    }

    pub fn turn_event_count(&self, turn_id: &str) -> rusqlite::Result<usize> {
        self.connection.query_row("SELECT count(*) FROM turn_events WHERE turn_id=?1", [turn_id], |r| r.get(0))
    }

    /// Lists turns with filters, sorted by date (newest first) and pagination.
    /// All filters are applied in SQL; `total` is the unpaginated count.
    pub fn query_episodes(&self, query: &EpisodeQuery) -> rusqlite::Result<EpisodePage> {
        // Case-insensitive text comparison, including accents.
        self.connection.create_scalar_function(
            "fold_text",
            1,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8 | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| {
                let text: Option<String> = ctx.get(0)?;
                Ok(text.map(|t| t.to_lowercase()))
            },
        )?;

        let mut conditions: Vec<String> = Vec::new();
        let mut filter_params: Vec<Value> = Vec::new();
        if let Some(text) = &query.text {
            let needle = Value::Text(text.to_lowercase());
            conditions.push(
                "instr(fold_text(b.title || ' ' || b.objective || ' ' || b.summary || ' ' || b.body), ?) > 0"
                    .to_string(),
            );
            filter_params.push(needle);
        }
        if !query.agents.is_empty() {
            conditions.push(format!("b.agent IN ({})", placeholders(query.agents.len())));
            filter_params.extend(query.agents.iter().cloned().map(Value::Text));
        }
        if !query.job_states.is_empty() {
            conditions.push(format!("b.job_state IN ({})", placeholders(query.job_states.len())));
            filter_params.extend(query.job_states.iter().cloned().map(Value::Text));
        }
        if let Some(project) = &query.project {
            conditions.push("b.project_id = ?".to_string());
            filter_params.push(Value::Text(project.clone()));
        }
        if let Some(from_ms) = query.from_ms {
            conditions.push("b.started_at_ms >= ?".to_string());
            filter_params.push(Value::Integer(from_ms));
        }
        if let Some(to_ms) = query.to_ms {
            conditions.push("b.started_at_ms < ?".to_string());
            filter_params.push(Value::Integer(to_ms));
        }
        let where_sql = if conditions.is_empty() { "1 = 1".to_string() } else { conditions.join(" AND ") };

        let total: i64 = self.connection.query_row(
            &format!("SELECT COUNT(*) FROM ({EPISODE_BASE_SQL}) b WHERE {where_sql}"),
            rusqlite::params_from_iter(filter_params.iter()),
            |r| r.get(0),
        )?;

        // Parameter order: filters (WHERE), limit and offset.
        let mut page_params = filter_params;
        page_params.push(Value::Integer(query.limit as i64));
        page_params.push(Value::Integer(query.offset as i64));
        let direction = if query.ascending { "ASC" } else { "DESC" };
        let mut stmt = self.connection.prepare(&format!(
            "SELECT b.id, b.agent, b.session_id, b.project_id, b.project_name, b.started_at_ms, b.ended_at_ms,
                    b.title, b.objective, b.summary, b.job_state, b.job_stage, b.turns_count, b.machine
             FROM ({EPISODE_BASE_SQL}) b
             WHERE {where_sql}
             ORDER BY b.started_at_ms {direction}, b.id {direction}
             LIMIT ? OFFSET ?"
        ))?;
        let items = stmt
            .query_map(rusqlite::params_from_iter(page_params.iter()), |r| {
                Ok(EpisodeSummary {
                    id: r.get(0)?,
                    agent: r.get(1)?,
                    session_id: r.get(2)?,
                    project_id: r.get(3)?,
                    project_name: r.get(4)?,
                    machine: r.get(13)?,
                    started_at_ms: r.get(5)?,
                    ended_at_ms: r.get(6)?,
                    title: r.get(7)?,
                    objective: r.get(8)?,
                    summary: r.get(9)?,
                    job_state: r.get(10)?,
                    job_stage: r.get(11)?,
                    turns_count: r.get(12)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(EpisodePage { total: total as usize, items })
    }

    /// Distinct projects with turns as `(key, name)`, for the project filters.
    pub fn turn_projects(&self) -> rusqlite::Result<Vec<(String, Option<String>)>> {
        let mut stmt = self.connection.prepare(
            "SELECT project_id, MAX(project_name) FROM turns
             WHERE project_id IS NOT NULL AND project_id != ''
             GROUP BY project_id ORDER BY MAX(project_name), project_id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn list_pipeline_jobs(&self) -> rusqlite::Result<Vec<(String, String, String, String, Option<String>, i64)>> {
        let mut stmt = self.connection.prepare(
            "SELECT turn_id, stage, origin, state, error, updated_at_ms FROM pipeline_jobs ORDER BY updated_at_ms DESC",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn retry_failed_jobs(&mut self) -> rusqlite::Result<usize> {
        self.write("UPDATE pipeline_jobs SET state='ready', error=NULL, attempts=0, infra_attempts=0 WHERE state IN ('paused', 'error', 'review')", [])
    }

    pub fn episodes_count(&self) -> rusqlite::Result<usize> {
        self.connection.query_row("SELECT count(*) FROM episodes", [], |r| r.get(0))
    }

    pub fn queue_waiting_extraction(&self, now_ms: i64) -> rusqlite::Result<(usize, Option<i64>)> {
        let (count, min_updated): (usize, Option<i64>) = self.connection.query_row(
            "SELECT count(*), MIN(updated_at_ms) FROM pipeline_jobs WHERE stage IN ('chain', 'extract', 'index') AND state IN ('ready', 'waiting', 'paused')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let age = min_updated.map(|ts| now_ms.saturating_sub(ts));
        Ok((count, age))
    }

    pub fn queue_in_review(&self, now_ms: i64) -> rusqlite::Result<(usize, Option<i64>)> {
        let (job_count, job_min): (usize, Option<i64>) = self.connection.query_row(
            "SELECT count(*), MIN(updated_at_ms) FROM pipeline_jobs WHERE state = 'review'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let age = job_min.map(|ts| now_ms.saturating_sub(ts));
        Ok((job_count, age))
    }

    /// Turn of the oldest extraction job a worker has claimed, if any.
    pub fn running_extraction_job(&self) -> rusqlite::Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT turn_id FROM pipeline_jobs WHERE state = 'running' ORDER BY updated_at_ms LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
    }

    pub fn queue_in_error(&self, now_ms: i64) -> rusqlite::Result<(usize, Option<i64>)> {
        let (count, min_updated): (usize, Option<i64>) = self.connection.query_row(
            "SELECT count(*), MIN(updated_at_ms) FROM pipeline_jobs WHERE state = 'error'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let age = min_updated.map(|ts| now_ms.saturating_sub(ts));
        Ok((count, age))
    }

    pub fn agent_stats(&self) -> rusqlite::Result<std::collections::HashMap<String, (usize, Option<i64>)>> {
        let mut stmt = self
            .connection
            .prepare("SELECT agent, COUNT(DISTINCT session_id), MAX(occurred_at_ms) FROM events GROUP BY agent")?;
        let mut map = std::collections::HashMap::new();
        for row in
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?, r.get::<_, Option<i64>>(2)?)))?
        {
            let (agent, count, max_time) = row?;
            map.insert(agent, (count, max_time));
        }
        Ok(map)
    }

    pub fn load_live_cursors(
        &self,
    ) -> rusqlite::Result<(std::collections::HashMap<std::path::PathBuf, (u64, usize)>, Option<i64>)> {
        let mut stmt = self.connection.prepare("SELECT key, byte_offset, line_count FROM live_cursors")?;
        let mut files = std::collections::HashMap::new();
        let mut opencode_time = None;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
        for row in rows {
            let (key, offset, lines) = row?;
            if key == "opencode:time" {
                opencode_time = Some(offset);
            } else {
                files.insert(std::path::PathBuf::from(key), (offset as u64, lines as usize));
            }
        }
        Ok((files, opencode_time))
    }

    pub fn save_live_cursors(
        &mut self,
        files: &std::collections::HashMap<std::path::PathBuf, (u64, usize)>,
        opencode_time: Option<i64>,
        now_ms: i64,
    ) -> rusqlite::Result<()> {
        let (_gate, tx) = self.write_transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO live_cursors(key, byte_offset, line_count, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(key) DO UPDATE SET
                    byte_offset=excluded.byte_offset,
                    line_count=excluded.line_count,
                    updated_at_ms=excluded.updated_at_ms",
            )?;
            for (path, (offset, lines)) in files {
                stmt.execute(rusqlite::params![
                    path.to_string_lossy().to_string(),
                    *offset as i64,
                    *lines as i64,
                    now_ms,
                ])?;
            }
            if let Some(ts) = opencode_time {
                stmt.execute(rusqlite::params!["opencode:time", ts, 0i64, now_ms,])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn record_llm_call(
        &self,
        stage: &str,
        subject: &str,
        started_at_ms: i64,
        ok: bool,
        error: Option<&str>,
        data: &serde_json::Value,
    ) -> rusqlite::Result<()> {
        self.write(
            "INSERT INTO llm_calls(stage, subject, started_at_ms, ok, error, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![stage, subject, started_at_ms, if ok { 1 } else { 0 }, error, data.to_string()],
        )?;
        Ok(())
    }

    pub fn metrics(&self, since_ms: Option<i64>, stage_filter: Option<&str>) -> rusqlite::Result<MetricsReport> {
        let mut sql = "SELECT stage, ok, data FROM llm_calls WHERE 1=1".to_string();
        let mut params_vec: Vec<Value> = Vec::new();
        if let Some(since) = since_ms {
            sql.push_str(" AND started_at_ms >= ?");
            params_vec.push(Value::Integer(since));
        }
        if let Some(st) = stage_filter {
            sql.push_str(" AND stage = ?");
            params_vec.push(Value::Text(st.to_string()));
        }
        sql.push_str(" ORDER BY seq ASC");

        let mut stmt = self.connection.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params_vec.iter()), |r| {
            let stage: String = r.get(0)?;
            let ok: i64 = r.get(1)?;
            let data: String = r.get(2)?;
            Ok((stage, ok != 0, data))
        })?;

        let mut by_stage: BTreeMap<String, Vec<(bool, serde_json::Value)>> = BTreeMap::new();
        for row in rows {
            let (stage, ok, data_str) = row?;
            let data: serde_json::Value = serde_json::from_str(&data_str).unwrap_or(serde_json::Value::Null);
            by_stage.entry(stage).or_default().push((ok, data));
        }

        let mut stages = Vec::new();
        for (stage_name, items) in by_stage {
            let calls = items.len() as u64;
            let mut failures = 0u64;
            let mut wall_ms_list = Vec::new();
            let mut prefill_list = Vec::new();
            let mut decode_list = Vec::new();
            let mut prompt_tokens_list = Vec::new();
            let mut completion_tokens_list = Vec::new();
            let mut total_extract_wall_ms = 0u64;
            let mut total_input_chars = 0usize;
            let mut extract_success_count = 0u64;

            for (ok, data) in &items {
                if !*ok {
                    failures += 1;
                }
                if let Some(obj) = data.as_object() {
                    if let Some(wall) = obj.get("wall_ms").and_then(|v| v.as_u64()) {
                        wall_ms_list.push(wall);
                        if stage_name == "extract" {
                            total_extract_wall_ms += wall;
                        }
                    }
                    if let Some(p_tok) = obj.get("prompt_tokens").and_then(|v| v.as_u64()) {
                        prompt_tokens_list.push(p_tok as f64);
                    }
                    let c_tok = obj.get("completion_tokens").and_then(|v| v.as_u64());
                    if let Some(tok) = c_tok {
                        completion_tokens_list.push(tok as f64);
                    }

                    if let Some(pps) = obj.get("prompt_per_second").and_then(|v| v.as_f64()) {
                        prefill_list.push(pps);
                    } else if let (Some(p_tok), Some(p_ms)) = (
                        obj.get("prompt_tokens").and_then(|v| v.as_u64()),
                        obj.get("prompt_ms").and_then(|v| v.as_f64()),
                    ) && p_ms > 0.0
                    {
                        prefill_list.push((p_tok as f64) / (p_ms / 1000.0));
                    }

                    if let Some(dps) = obj.get("predicted_per_second").and_then(|v| v.as_f64()) {
                        decode_list.push(dps);
                    } else if let (Some(tok), Some(wall)) = (c_tok, obj.get("wall_ms").and_then(|v| v.as_u64()))
                        && wall > 0
                    {
                        decode_list.push((tok as f64) / (wall as f64 / 1000.0));
                    }

                    if stage_name == "extract" {
                        if *ok {
                            extract_success_count += 1;
                        }
                        if let Some(inp) = obj.get("input_chars").and_then(|v| v.as_u64()) {
                            total_input_chars += inp as usize;
                        }
                    }
                }
            }

            wall_ms_list.sort_unstable();
            let wall_ms_mean = if wall_ms_list.is_empty() {
                0.0
            } else {
                wall_ms_list.iter().sum::<u64>() as f64 / wall_ms_list.len() as f64
            };
            let wall_ms_p50 = percentile(&wall_ms_list, 0.50);
            let wall_ms_p95 = percentile(&wall_ms_list, 0.95);
            let wall_ms_max = wall_ms_list.last().copied().unwrap_or(0);

            let mean_of = |vec: &[f64]| -> Option<f64> {
                if vec.is_empty() { None } else { Some(vec.iter().sum::<f64>() / vec.len() as f64) }
            };

            let prefill_tok_per_sec = mean_of(&prefill_list);
            let decode_tok_per_sec = mean_of(&decode_list);
            let prompt_tokens_mean = mean_of(&prompt_tokens_list);
            let completion_tokens_mean = mean_of(&completion_tokens_list);

            let (seconds_per_episode, input_chars_per_sec) = if stage_name == "extract" {
                let sec_per_ep = if extract_success_count > 0 {
                    Some((total_extract_wall_ms as f64 / 1000.0) / extract_success_count as f64)
                } else {
                    None
                };
                let in_chars_sec = if total_extract_wall_ms > 0 {
                    Some(total_input_chars as f64 / (total_extract_wall_ms as f64 / 1000.0))
                } else {
                    None
                };
                (sec_per_ep, in_chars_sec)
            } else {
                (None, None)
            };

            stages.push(StageMetrics {
                stage: stage_name,
                calls,
                failures,
                wall_ms_mean,
                wall_ms_p50,
                wall_ms_p95,
                wall_ms_max,
                prefill_tok_per_sec,
                decode_tok_per_sec,
                prompt_tokens_mean,
                completion_tokens_mean,
                seconds_per_episode,
                input_chars_per_sec,
                extra: BTreeMap::new(),
            });
        }

        Ok(MetricsReport { stages })
    }
}

pub struct Job {
    pub turn_id: String,
    pub stage: String,
}

/// Job failure state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Paused,
    Review,
}

/// Job awaiting human decision.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ReviewJob {
    pub turn_id: String,
    pub stage: String,
    pub error: String,
    pub attempts: i64,
    pub updated_at_ms: i64,
    pub infra_attempts: i64,
}

impl ReviewJob {
    /// True when the job was sent to review due to repeated infrastructure failures.
    pub fn is_infrastructure(&self) -> bool {
        self.error.starts_with(INFRA_REVIEW_PREFIX)
    }
}

pub const INFRA_REVIEW_PREFIX: &str = "excedeu o limite de falhas repetidas de infraestrutura com o servidor saudável";

#[cfg(test)]
mod tests {
    use super::*;
    fn chain_turn(id: &str, at: i64, end: TurnEnd, keys: &[&str]) -> Turn {
        Turn {
            id: id.into(),
            agent: "a".into(),
            session_id: "s".into(),
            project_id: None,
            project_name: None,
            machine: "m".into(),
            started_at_ms: at,
            ended_at_ms: at + 1,
            end,
            event_source_keys: keys.iter().map(|key| (*key).into()).collect(),
        }
    }

    fn chain_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("events.db")).unwrap();
        (dir, store)
    }

    #[test]
    fn continuation_never_reopens_running_or_completed_chain() {
        for (stage, state) in [
            ("extract", "running"),
            ("index", "ready"),
            ("index", "done"),
            ("extract", "review"),
            ("extract", "skipped"),
        ] {
            let (_dir, mut store) = chain_store();
            let first = chain_turn("first", 1, TurnEnd::NextInput, &[]);
            let second = chain_turn("second", 3, TurnEnd::SessionEnd, &[]);
            store.replace_turns(&[first.clone(), second.clone()]).unwrap();
            store.enqueue_turns("import", 100).unwrap();
            store.save_chain(&first, false, "first", 100).unwrap();
            store
                .connection
                .execute("UPDATE pipeline_jobs SET stage=?1,state=?2 WHERE turn_id='first'", params![stage, state])
                .unwrap();
            let episode = Episode {
                title: "title".into(),
                objective: "objective".into(),
                summary: "summary".into(),
                body: "body".into(),
            };
            store.save_episode("first", &episode).unwrap();
            store
                .connection
                .execute("UPDATE pipeline_jobs SET stage=?1,state=?2 WHERE turn_id='first'", params![stage, state])
                .unwrap();
            store.save_chain(&second, true, "judge continuation", 100).unwrap();
            let info = store.chain_info("second").unwrap().unwrap();
            assert_eq!(
                (info.chain_id.as_str(), info.position, info.continuation, info.reason.as_deref()),
                ("second", 0, false, Some("judge continuation")),
                "{stage}/{state}"
            );
            assert_eq!(store.job_stage("first").unwrap().as_deref(), Some(stage));
            assert_eq!(store.job_state("first").unwrap().as_deref(), Some(state));
            assert!(store.episode("first").unwrap().is_some());
        }
        for end in [TurnEnd::SessionEnd, TurnEnd::Inactivity] {
            let (_dir, mut store) = chain_store();
            let first = chain_turn("first", 1, end, &[]);
            let second = chain_turn("second", 3, TurnEnd::SessionEnd, &[]);
            store.replace_turns(&[first.clone(), second.clone()]).unwrap();
            store.enqueue_turns("import", 100).unwrap();
            store.save_chain(&first, false, "first", 100).unwrap();
            assert_eq!(store.job_stage("first").unwrap().as_deref(), Some("extract"));
            store.save_chain(&second, true, "judge continuation", 100).unwrap();
            assert_eq!(store.chain_info("second").unwrap().unwrap().chain_id, "second");
            assert_eq!(store.job_stage("first").unwrap().as_deref(), Some("extract"));
        }
    }

    #[test]
    fn changed_or_dropped_chain_member_resets_suffix_without_duplicate_positions() {
        for dropped in [false, true] {
            let (_dir, mut store) = chain_store();
            let first = chain_turn("first", 1, TurnEnd::NextInput, &[]);
            let middle = chain_turn("middle", 3, TurnEnd::NextInput, &[]);
            let last = chain_turn("last", 5, TurnEnd::SessionEnd, &[]);
            store.replace_turns(&[first.clone(), middle.clone(), last.clone()]).unwrap();
            store.enqueue_turns("import", 100).unwrap();
            store.save_chain(&first, false, "first", 100).unwrap();
            store.save_chain(&middle, true, "same", 100).unwrap();
            store.save_chain(&last, true, "same", 100).unwrap();
            store
                .save_episode(
                    "first",
                    &Episode {
                        title: "old".into(),
                        objective: "old".into(),
                        summary: "old".into(),
                        body: "old body".into(),
                    },
                )
                .unwrap();
            store
                .append(&[TranscriptEvent {
                    source_key: "new-key".into(),
                    agent: "a".into(),
                    session_id: "s".into(),
                    parent_session_id: None,
                    project_id: None,
                    project_name: None,
                    cwd: None,
                    machine: "m".into(),
                    occurred_at_ms: 3,
                    kind: menvane_core::EventKind::UserInput,
                    content: "new".into(),
                    tool_call_id: None,
                }])
                .unwrap();
            let mut revised = middle.clone();
            revised.event_source_keys.push("new-key".into());
            let turns =
                if dropped { vec![first.clone(), last.clone()] } else { vec![first.clone(), revised, last.clone()] };
            store.replace_turns(&turns).unwrap();
            assert!(store.episode("first").unwrap().is_none());
            assert!(store.chain_info("last").unwrap().is_none());
            assert_eq!(store.job_state("last").unwrap().as_deref(), Some("ready"));
            assert_eq!(store.chain_info("first").unwrap().unwrap().position, 0);
            if !dropped {
                assert_eq!(store.job_state("middle").unwrap().as_deref(), Some("ready"));
                store.save_chain(&middle, true, "same", 100).unwrap();
            }
            store.save_chain(&last, true, "same", 100).unwrap();
            let positions: Vec<i64> = store
                .connection
                .prepare("SELECT position FROM chains WHERE chain_id='first' ORDER BY position")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(positions, if dropped { vec![0, 1] } else { vec![0, 1, 2] });
        }
    }

    #[test]
    fn skipped_middle_turn_closes_nearest_open_chain() {
        let (_dir, mut store) = chain_store();
        let first = chain_turn("first", 1, TurnEnd::NextInput, &[]);
        let middle = chain_turn("middle", 3, TurnEnd::NextInput, &[]);
        let last = chain_turn("last", 5, TurnEnd::SessionEnd, &[]);
        store.replace_turns(&[first.clone(), middle, last.clone()]).unwrap();
        store.enqueue_turns("import", 100).unwrap();
        store.save_chain(&first, false, "first", 100).unwrap();
        store.connection.execute("UPDATE pipeline_jobs SET state='skipped' WHERE turn_id='middle'", []).unwrap();
        store.save_chain(&last, true, "judge continuation", 100).unwrap();
        assert_eq!(store.job_stage("first").unwrap().as_deref(), Some("extract"));
        assert_eq!(store.job_state("first").unwrap().as_deref(), Some("ready"));
        let info = store.chain_info("last").unwrap().unwrap();
        assert_eq!((info.chain_id.as_str(), info.continuation), ("last", false));
        assert_eq!(info.reason.as_deref(), Some("judge continuation"));

        let (_dir, mut store) = chain_store();
        store.replace_turns(&[first, last.clone()]).unwrap();
        store.enqueue_turns("import", 100).unwrap();
        assert!(matches!(store.save_chain(&last, true, "stale judge", 100), Err(rusqlite::Error::InvalidQuery)));
    }
    #[test]
    fn append_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("events.db")).unwrap();
        let event = TranscriptEvent {
            source_key: "a:1".into(),
            agent: "a".into(),
            session_id: "s".into(),
            parent_session_id: None,
            project_id: None,
            project_name: None,
            cwd: None,
            machine: "m".into(),
            occurred_at_ms: 1,
            kind: menvane_core::EventKind::UserInput,
            content: "x".into(),
            tool_call_id: None,
        };
        assert_eq!(store.append(std::slice::from_ref(&event)).unwrap(), 1);
        assert_eq!(store.append(&[event]).unwrap(), 0);
        assert_eq!(store.count().unwrap(), 1);
    }

    #[test]
    fn live_cursors_persist_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("events.db");
        let mut files = std::collections::HashMap::new();
        files.insert(std::path::PathBuf::from("/tmp/a.jsonl"), (1024, 15));
        files.insert(std::path::PathBuf::from("/tmp/b.jsonl"), (2048, 30));
        {
            let mut store = Store::open(&db).unwrap();
            store.save_live_cursors(&files, Some(1790000000000), 100).unwrap();
        }
        {
            let store = Store::open(&db).unwrap();
            let (loaded_files, loaded_time) = store.load_live_cursors().unwrap();
            assert_eq!(loaded_files.len(), 2);
            assert_eq!(loaded_files.get(std::path::Path::new("/tmp/a.jsonl")), Some(&(1024, 15)));
            assert_eq!(loaded_files.get(std::path::Path::new("/tmp/b.jsonl")), Some(&(2048, 30)));
            assert_eq!(loaded_time, Some(1790000000000));
        }
    }
}

#[cfg(test)]
mod pipeline_tests {
    use super::*;
    use menvane_core::{EventKind, TurnEnd};
    #[test]
    fn write_gate_allows_nested_sections() {
        let outer = write_gate();
        let inner = write_gate();
        drop(inner);
        drop(outer);
        std::thread::spawn(|| drop(write_gate())).join().unwrap();
    }

    #[test]
    fn vector_commit_retries_a_released_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        let mut store = Store::open_with_busy_timeout(&db, 10).unwrap();
        store.connection().execute("INSERT INTO pipeline_jobs(turn_id,stage,origin,state,updated_at_ms) VALUES('t','index','import','ready',0)", []).unwrap();
        let lock = Connection::open(&db).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(85));
            lock.execute_batch("COMMIT").unwrap();
        });
        store.save_vector("t", "objective_document", &vector(), "done").unwrap();
        release.join().unwrap();
        assert_eq!(store.job_state("t").unwrap().as_deref(), Some("done"));
    }

    #[test]
    fn persistent_write_lock_keeps_ready_job_and_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        let mut store = Store::open_with_busy_timeout(&db, 10).unwrap();
        store.connection().execute("INSERT INTO pipeline_jobs(turn_id,stage,origin,state,updated_at_ms) VALUES('t','index','import','ready',0)", []).unwrap();
        let lock = Connection::open(&db).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        let error = store.save_vector("t", "objective_document", &vector(), "done").unwrap_err();
        assert!(is_busy(&error));
        assert!(is_busy_anyhow(&anyhow::Error::new(error).context("vector commit")));
        lock.execute_batch("ROLLBACK").unwrap();
        let (state, attempts, infra_attempts): (String, i64, i64) = store
            .connection()
            .query_row("SELECT state,attempts,infra_attempts FROM pipeline_jobs WHERE turn_id='t'", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
        assert_eq!((state.as_str(), attempts, infra_attempts), ("ready", 0, 0));
    }

    fn vector() -> Vector {
        Vector { values: vec![1.0], model: "m".into(), prefix: "p".into(), dimension: 1 }
    }
    fn event(key: &str, kind: EventKind, call: Option<&str>) -> TranscriptEvent {
        TranscriptEvent {
            source_key: key.into(),
            agent: "test".into(),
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
        }
    }
    #[test]
    fn running_job_recovers_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        {
            let mut store = Store::open(&db).unwrap();
            store.append(&[event("u", EventKind::UserInput, None)]).unwrap();
            store
                .replace_turns(&[Turn {
                    id: "u".into(),
                    agent: "test".into(),
                    session_id: "s".into(),
                    project_id: None,
                    project_name: None,
                    machine: "m".into(),
                    started_at_ms: 1,
                    ended_at_ms: 2,
                    end: TurnEnd::SessionEnd,
                    event_source_keys: vec!["u".into()],
                }])
                .unwrap();
            store.enqueue_turns("import", 3).unwrap();
            assert_eq!(store.claim_job(1, 2, 3).unwrap().unwrap().stage, "chain");
        }
        let mut store = Store::open(&db).unwrap();
        assert!(store.claim_job(1, 2, 4).unwrap().is_none());
        store.recover_running().unwrap();
        assert_eq!(store.claim_job(1, 2, 4).unwrap().unwrap().turn_id, "u");
    }
    #[test]
    fn paused_job_waits_then_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("test.db");
        let mut store = Store::open(&db).unwrap();
        store.append(&[event("u", EventKind::UserInput, None)]).unwrap();
        store
            .replace_turns(&[Turn {
                id: "u".into(),
                agent: "test".into(),
                session_id: "s".into(),
                project_id: None,
                project_name: None,
                machine: "m".into(),
                started_at_ms: 1,
                ended_at_ms: 2,
                end: TurnEnd::SessionEnd,
                event_source_keys: vec!["u".into()],
            }])
            .unwrap();
        store.enqueue_turns("live", 3).unwrap();
        store.claim_job(1, 2, 3).unwrap().unwrap();
        store.fail_job("u", "gateway down", 10).unwrap();
        assert!(store.claim_job(1, 2, 9).unwrap().is_none());
        assert_eq!(store.claim_job(1, 2, 10).unwrap().unwrap().stage, "chain");
    }

    #[test]
    fn query_episodes_filters_sorts_and_paginates() {
        use menvane_core::Episode;
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("test.db")).unwrap();
        let ev = |key: &str, agent: &str, kind: EventKind, content: &str| TranscriptEvent {
            agent: agent.into(),
            content: content.into(),
            ..event(key, kind, None)
        };
        store
            .append(&[
                ev("a-user", "claude-code", EventKind::UserInput, "Subir o registry"),
                ev("a-resp", "claude-code", EventKind::Response, "Feito, porta 5000"),
                ev("b-user", "codex", EventKind::UserInput, "Corrigir Ação no Crème"),
                ev("c-user", "claude-code", EventKind::UserInput, "Listar pastas"),
                ev("d-user", "codex", EventKind::UserInput, "Dúvida"),
                ev("e-user", "codex", EventKind::UserInput, "Ajustar portas"),
            ])
            .unwrap();
        let turn = |id: &str, agent: &str, project: Option<&str>, started: i64, keys: &[&str]| Turn {
            id: id.into(),
            agent: agent.into(),
            session_id: "s".into(),
            project_id: project.map(str::to_string),
            project_name: None,
            machine: "m".into(),
            started_at_ms: started,
            ended_at_ms: started + 1,
            end: TurnEnd::SessionEnd,
            event_source_keys: keys.iter().map(|k| k.to_string()).collect(),
        };
        store
            .replace_turns(&[
                turn("a", "claude-code", Some("alpha"), 1000, &["a-user", "a-resp"]),
                turn("b", "codex", Some("beta"), 2000, &["b-user"]),
                turn("c", "claude-code", None, 3000, &["c-user"]),
                turn("d", "codex", Some("alpha"), 4000, &["d-user"]),
                turn("e", "codex", Some("alpha"), 5000, &["e-user"]),
            ])
            .unwrap();
        let episode = Episode {
            title: "Publicar imagem".into(),
            objective: "Publicar imagem no registry".into(),
            summary: "Construção do container e push para o registry local na porta 5000.".into(),
            body: "Detalhes do container".into(),
        };
        store.save_episode("a", &episode).unwrap();
        store
            .save_episode(
                "c",
                &Episode {
                    title: "Ver arquivos".into(),
                    objective: "Ver arquivos".into(),
                    summary: "Listagem de diretórios".into(),
                    body: "Detalhes dos arquivos".into(),
                },
            )
            .unwrap();
        store
            .save_episode(
                "e",
                &Episode {
                    title: "Configurar rede".into(),
                    objective: "Configurar rede".into(),
                    summary: "Ajuste fino de portas no compose".into(),
                    body: "Detalhes da rede".into(),
                },
            )
            .unwrap();
        // "c" has an episode and its job is in review: it is listed, carrying the job state.
        // "b" is paused and without episode; "d" is without episode and without job.
        store
            .connection()
            .execute_batch(
                "INSERT INTO pipeline_jobs(turn_id, stage, origin, state, updated_at_ms) VALUES ('b','extract','live','paused',1);
                 INSERT INTO pipeline_jobs(turn_id, stage, origin, state, updated_at_ms) VALUES ('c','extract','live','review',1);",
            )
            .unwrap();

        let base = EpisodeQuery { limit: 50, ..Default::default() };
        let ids = |q: &EpisodeQuery| -> (usize, Vec<String>) {
            let page = store.query_episodes(q).unwrap();
            (page.total, page.items.into_iter().map(|e| e.id).collect())
        };

        // Default: newest first; every episode, including those whose job is in review or paused.
        assert_eq!(ids(&base), (3, vec!["e".into(), "c".into(), "a".into()]));
        let asc = EpisodeQuery { ascending: true, ..base.clone() };
        assert_eq!(ids(&asc).1, vec!["a", "c", "e"]);
        let in_review = EpisodeQuery { job_states: vec!["review".into()], ..base.clone() };
        assert_eq!(ids(&in_review), (1, vec!["c".into()]));
        let listed = store.query_episodes(&base).unwrap();
        let states: Vec<_> = listed.items.iter().map(|e| e.job_state.clone()).collect();
        assert_eq!(states, vec![None, Some("review".to_string()), None]);

        let by_agent = EpisodeQuery { agents: vec!["claude-code".into()], ..base.clone() };
        assert_eq!(ids(&by_agent), (2, vec!["c".into(), "a".into()]));
        let by_project = EpisodeQuery { project: Some("alpha".into()), ..base.clone() };
        assert_eq!(ids(&by_project), (2, vec!["e".into(), "a".into()]));

        // Range with inclusive start and exclusive end.
        let by_date = EpisodeQuery { from_ms: Some(4000), ..base.clone() };
        assert_eq!(ids(&by_date), (1, vec!["e".into()]));

        // Text: substring search on the extracted content only (never raw events), case-insensitive.
        let text = |t: &str| EpisodeQuery { text: Some(t.into()), ..base.clone() };
        assert_eq!(ids(&text("registry")).1, vec!["a"]);
        assert_eq!(ids(&text("PORTA 5000")).1, vec!["a"]);
        assert_eq!(ids(&text("ajuste FINO de portas")).1, vec!["e"]);
        assert_eq!(ids(&text("rede")).1, vec!["e"]);
        assert_eq!(ids(&text("inexistente")), (0, vec![]));
        assert_eq!(ids(&text("Subir o registry")), (0, vec![]), "raw event text must not match");

        // Pagination: `total` counts every episode (3).
        let page1 = EpisodeQuery { limit: 1, ..base.clone() };
        assert_eq!(ids(&page1), (3, vec!["e".into()]));
        let page2 = EpisodeQuery { limit: 1, offset: 1, ..base.clone() };
        assert_eq!(ids(&page2), (3, vec!["c".into()]));

        let page = store.query_episodes(&base).unwrap();
        let a = page.items.iter().find(|e| e.id == "a").unwrap();
        assert_eq!(a.title.as_deref(), Some("Publicar imagem"));
        assert_eq!(a.objective.as_deref(), Some("Publicar imagem no registry"));
        assert_eq!(a.summary.as_deref(), Some("Construção do container e push para o registry local na porta 5000."));
        assert_eq!(store.turn_projects().unwrap(), vec![("alpha".to_string(), None), ("beta".to_string(), None)]);
    }

    #[test]
    fn episode_shape_roundtrips_through_store() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("test.db")).unwrap();
        let turn = Turn {
            id: "turn-1".into(),
            agent: "agent".into(),
            session_id: "sess".into(),
            project_id: None,
            project_name: None,
            machine: "mach".into(),
            started_at_ms: 1000,
            ended_at_ms: 1001,
            end: TurnEnd::SessionEnd,
            event_source_keys: vec![],
        };
        store.replace_turns(&[turn]).unwrap();
        store.enqueue_turns("live", 1000).unwrap();

        let original = Episode {
            title: "Setup Redis Cache".into(),
            objective: "Install and configure redis server".into(),
            summary: "Redis running on 127.0.0.1:6379".into(),
            body: "## Config\nMaxclients 2048\n```conf\nport 6379\n```".into(),
        };

        store.save_episode("turn-1", &original).unwrap();
        let loaded = store.episode("turn-1").unwrap().expect("episode should exist");
        assert_eq!(loaded, original);
    }

    #[test]
    fn llm_calls_recorded_and_aggregated_into_metrics() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("test.db")).unwrap();

        // 3 extract calls: 2 ok, 1 failure
        store
            .record_llm_call(
                "extract",
                "ep-1",
                1000,
                true,
                None,
                &serde_json::json!({
                    "wall_ms": 1000,
                    "prompt_tokens": 500,
                    "completion_tokens": 100,
                    "prompt_per_second": 200.0,
                    "predicted_per_second": 50.0,
                    "input_chars": 1500,
                    "episode_chars": 300,
                    "body_chars": 200,
                }),
            )
            .unwrap();

        store
            .record_llm_call(
                "extract",
                "ep-2",
                2000,
                true,
                None,
                &serde_json::json!({
                    "wall_ms": 2000,
                    "prompt_tokens": 700,
                    "completion_tokens": 200,
                    "prompt_per_second": 300.0,
                    "predicted_per_second": 60.0,
                    "input_chars": 2500,
                    "episode_chars": 400,
                    "body_chars": 300,
                }),
            )
            .unwrap();

        store
            .record_llm_call(
                "extract",
                "ep-3",
                3000,
                false,
                Some("failed"),
                &serde_json::json!({
                    "wall_ms": 500,
                    "input_chars": 1000,
                }),
            )
            .unwrap();

        // 1 chain call: ok
        store
            .record_llm_call(
                "chain",
                "t-1",
                4000,
                true,
                None,
                &serde_json::json!({
                    "wall_ms": 300,
                    "prompt_tokens": 150,
                    "completion_tokens": 20,
                    "completion_tokens": 20,
                }),
            )
            .unwrap();

        let report = store.metrics(None, None).unwrap();
        assert_eq!(report.stages.len(), 2);

        let chain_m = report.stages.iter().find(|s| s.stage == "chain").unwrap();
        assert_eq!(chain_m.calls, 1);
        assert_eq!(chain_m.failures, 0);
        assert_eq!(chain_m.wall_ms_mean, 300.0);
        assert_eq!(chain_m.wall_ms_p50, 300.0);
        assert_eq!(chain_m.wall_ms_p95, 300.0);
        assert_eq!(chain_m.wall_ms_max, 300);
        // decode tok/s fallback: 20 tokens / (300 ms / 1000) = 66.666...
        assert!((chain_m.decode_tok_per_sec.unwrap() - 66.666).abs() < 0.1);

        let extract_m = report.stages.iter().find(|s| s.stage == "extract").unwrap();
        assert_eq!(extract_m.calls, 3);
        assert_eq!(extract_m.failures, 1);
        // sorted wall_ms: [500, 1000, 2000]
        assert_eq!(extract_m.wall_ms_mean, (500.0 + 1000.0 + 2000.0) / 3.0);
        // p50 rank = 0.5 * 2 = 1.0 -> 1000.0
        assert_eq!(extract_m.wall_ms_p50, 1000.0);
        // p95 rank = 0.95 * 2 = 1.9 -> 1000 * 0.1 + 2000 * 0.9 = 1900.0
        assert!((extract_m.wall_ms_p95 - 1900.0).abs() < 0.001);
        assert_eq!(extract_m.wall_ms_max, 2000);

        // prefill mean: (200 + 300) / 2 = 250
        assert_eq!(extract_m.prefill_tok_per_sec, Some(250.0));
        // decode mean: (50 + 60) / 2 = 55
        assert_eq!(extract_m.decode_tok_per_sec, Some(55.0));
        // prompt tokens mean: (500 + 700) / 2 = 600
        assert_eq!(extract_m.prompt_tokens_mean, Some(600.0));
        // completion tokens mean: (100 + 200) / 2 = 150
        assert_eq!(extract_m.completion_tokens_mean, Some(150.0));

        // extract specific:
        // seconds_per_episode: total wall_ms (3500) / 1000 / 2 successes = 1.75
        assert_eq!(extract_m.seconds_per_episode, Some(1.75));
        // input_chars_per_sec: total input chars (5000) / (3500 / 1000) = 1428.57...
        assert!((extract_m.input_chars_per_sec.unwrap() - 1428.57).abs() < 0.1);

        // Filter by stage
        let chain_only = store.metrics(None, Some("chain")).unwrap();
        assert_eq!(chain_only.stages.len(), 1);
        assert_eq!(chain_only.stages[0].stage, "chain");

        // Filter by since_ms
        let since_recent = store.metrics(Some(2500), None).unwrap();
        let extract_recent = since_recent.stages.iter().find(|s| s.stage == "extract").unwrap();
        assert_eq!(extract_recent.calls, 1);
        assert_eq!(extract_recent.failures, 1);
    }
}
