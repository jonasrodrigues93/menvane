# Capture to episode pipeline

Menvane transforms raw coding-agent interactions into episodes through a structured pipeline:

```text
agent events ──▶ capture ──▶ turns ──▶ chain ──▶ extract ──▶ index ──▶ episode
                                                                          │
                                                       ┌──────────────────┴──────────────┐
                                                       ▼                                 ▼
                                             injection and search                 MCP, CLI, UI
```

---

## 1. Stages and stage switches

The pipeline consists of capture, segmentation, and three sequential asynchronous job stages:

1. **`capture` / `import`:** Records native agent events (user input, model responses, reasoning, tool calls, tool outputs, subagent events, session terminations) into `events.db` as normalized, append-only events. Ingestion performs secret redaction (`capture.redact_patterns`) and drops sessions whose folder matches a `.menvaneignore` file in that folder or `capture.ignore_paths`, without running model inference.
2. **Turn segmentation:** Groups events into discrete turns. A turn begins with a root user request and extends until the next user request, session end, or inactivity timeout (`turns.inactivity_secs`). Subagents and context compactions belong to the turn that initiated them.
3. **`chain`:** Evaluates whether consecutive turns in a session continue the same overarching developer task. A lightweight judge ([`prompts/chain.md`](../prompts/chain.md)) compares the new user request with the previous turn's final reply and answers `continuation` and `reason`.
4. **`extract`:** When a continuation chain closes, extraction produces a structured episode with a title, an objective, a summary and a markdown body ([`prompts/extraction.md`](../prompts/extraction.md)). Before calling the model, a chain is discarded (job state `skipped`, with the reason in its error) when it has no reply and no tool call, when it has no reply and ends in an interruption, or when it has no tool call and at most 5 non-blank reply lines in total.
5. **`index`:** After extraction, writes three things for the episode: the objective vector (task `objective_document`), one vector per non-empty body section (task `section:{n}`: the text under each markdown heading, cut at `recall.section_max_chars`), and one full-text row in `episode_fts` (FTS5, `unicode61 remove_diacritics 2`). The recall that uses this index is described in [retrieval and delivery](retrieval-and-delivery.md#2-episode-index). Episodes that lack this index data, such as episodes extracted before this stage, are queued again at daemon startup.

### Stage switches

The pipeline is governed by two switches:

- **`pipeline.enabled` (master switch):** When disabled, all background jobs pause. Capture and history import keep storing events, and turns are not chained, extracted or indexed.
- **`extraction.enabled`:** Controls the three stages `chain`, `extract` and `index` together. When disabled while `pipeline.enabled` is active, turns accumulate in the queue without being processed.

Paused jobs remain stored in the `pipeline_jobs` table and resume when their switches are enabled again. Session-start and per-prompt injection do not depend on these switches: they read the episodes already indexed.

---

## 2. Embedding limits

Local embedding servers (such as EmbeddingGemma 2 on llama.cpp) accept a fixed 2,048-token slot per request. To keep requests within it:

- **Gateway text cap:** `menvane-gateway` cuts the text of each embedding request to 6,000 characters before dispatching it.
- **HTTP 400 retry:** If an embedding endpoint rejects an input with HTTP 400, the gateway retries once with the text cut to two thirds of its length.

---

## 3. SQLite store schema

Menvane stores all data in a single SQLite database (`events.db`) using WAL mode. The main tables are:

- **`events`:** Raw, sanitized captured agent events.
- **`turns`:** Normalized turns, with the project key (`project_id`), the project name (`project_name`) and the machine that recorded them.
- **`turn_events`, `unsegmented_events`:** The events of each turn, and the events that belong to no turn.
- **`chains`:** Turn-to-chain mappings and continuation decisions.
- **`episodes`:** Extracted episodes (`id`, `title`, `objective`, `summary`, `body`, timestamps).
- **`episode_vectors`:** Objective and section vectors of each episode.
- **`episode_fts`:** FTS5 full-text rows (title, objective, summary, body) of extracted episodes.
- **`pipeline_jobs`:** Persistent state machine for the `chain`, `extract` and `index` jobs.
- **`llm_calls`:** One row per model call, for the metrics.
- **`deliveries`, `session_starts`, `delivery_sessions`:** What was offered to each session and prompt, and which sessions already received their index.
- **`settings`, `prompts`, `config_state`:** Configuration overrides, customized prompts and the configuration revision.

Older store schemas are refused at startup with an explanatory error that tells the user to move the database aside. Menvane does not perform automatic migrations across breaking schema redesigns. New tables and columns are created when a store opens.

### Concurrency and the database

Opening an initialized store reads its schema version and sets connection-local options without running schema DDL or changing an existing WAL journal mode. A new, empty store creates its schema once in an IMMEDIATE transaction. Connections use WAL, `synchronous=NORMAL`, foreign keys, and the configured busy timeout.

Store writes acquire one process-wide gate before SQLite's write lock. Write transactions start IMMEDIATE, so a worker waits before reading data it intends to update and cannot hit `SQLITE_BUSY_SNAPSHOT`. Event imports commit in batches of at most 500 rows. A writer in another process, such as `menvane import`, is handled by SQLite's busy timeout; job claims and result commits also have bounded retries. The in-process gate does not cover other processes. A residual busy error releases a claimed job without consuming an attempt or sending it to review.

`pipeline.concurrency = 8` is safe with capture, web requests, and imports in the same daemon. SQLite still permits only one writer at a time. More workers help while they are waiting on model calls, not while writing to the database.
