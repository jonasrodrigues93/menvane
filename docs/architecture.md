# Menvane — System Architecture

This document describes the technical architecture of **Menvane**, strictly reflecting the Rust codebase.

---

## 1. Overview and Principles

Menvane is a local episode system for developers. It records what coding agents (Claude Code, Codex, OpenCode, Antigravity) did in your machine, containers, networks and tools, and offers the relevant past work back to the next session, without constant rediscovery.

```text
agents ──hooks──▶ daemon ──▶ delivery (sync, no LLM) ──▶ session context and prompt context
   │                │
   │                ├──▶ event log ──▶ turns ──▶ chain ──▶ extract ──▶ index
   │                │                                                  │
   └──session files─┘                                                  ▼
                                               store: episodes, section vectors, full text
search tools (MCP, CLI) ──▶ daemon ──▶ recall ──▶ store
local UI ──▶ daemon             daemon ──▶ model gateway (/v1/embeddings, /v1/chat/completions)
```

---

## 2. Data Layers

The data model is organized into two layers:

| Layer | Structure | Responsibility | Agent Exposure |
|---|---|---|---|
| **A. Turn** | `Turn` | Normalized transcription delimited from a user prompt to the next prompt, session termination, or inactivity. | On-demand search (MCP / CLI) |
| **B. Episode** | `Episode` | Structured extraction from a closed chain of continuation turns (title, objective, summary, body), with its index. | Session start index, per-prompt injection, search (MCP / CLI) |

### 2.1 Turns (`Turn`)
- Empirical interaction unit.
- Identified by `e-xxxxxx`, a short hash of the starting user input's source key, extended when two turns collide.
- Attributes: `agent`, `session_id`, `project_id` (the project key, see [retrieval and delivery](retrieval-and-delivery.md#1-context-host-folder-and-project)), `project_name`, `machine`, `started_at_ms`, `ended_at_ms`, and termination reason (`NextInput`, `SessionEnd`, `Inactivity`).
- Stores the ordered sequence of event keys composing it. Subagents and compactions belong to the turn that initiated them.

### 2.2 Chains and Episodes (`Episode`)
- Turns in a session are evaluated sequentially by a continuation judge ([`prompts/chain.md`](../prompts/chain.md)). Consecutive turns continuing the same developer task form a continuation chain.
- When a chain closes, extraction produces a single structured episode saved under the first turn's ID.
- Episode fields:
  - `title`: Short title naming the task.
  - `objective`: Technical intent of the developer.
  - `summary`: Narrative summary of the work performed and the final state.
  - `body`: Detailed Markdown description of commands, tools, and technical specifics.
- Episode index: an objective vector, one vector per body section, and a full-text row (see [retrieval and delivery](retrieval-and-delivery.md#2-episode-index)).

## 3. Operational Processes

### 3.1 Capture and Transcript Readers
- **Live mode:** Agent hooks notify the daemon over a local UNIX socket. For Claude Code, `SessionStart` and `UserPromptSubmit` are synchronous and may return context; `Stop` and `SessionEnd` only notify the daemon. `LiveReader` performs incremental reads from the last recorded file offset in the agent session.
- **Import mode:** Scans existing history directories (`~/.claude`, `~/.codex`, `~/.local/share/opencode`, `~/.gemini`).
- **Input filtering:**
  - Strips the injected `<menvane-episodes>` and `<menvane-related-episodes>` blocks.
  - Strips evaluation/test harness metadata (`<ADDITIONAL_METADATA>`, etc.).
  - Redacts sensitive secrets and API keys via `capture.redact_patterns`.
  - Respects `.menvaneignore` files in the session's folder and `capture.ignore_paths`.
- **Event log:** Events are saved idempotently into `events.db` by `source_key`.
- **Context:** Each event is resolved to its host, folder and project when it enters the daemon, and the project is cached per folder.

### 3.2 Turn Segmentation
- Deterministic segmentation based on user requests and timing rules.
- Events before the first root user request of a session stay unsegmented (`no_user_input`).
- A turn closes when:
  1. A new root user request arrives;
  2. The session formally ends;
  3. Inactivity exceeds `turns.inactivity_secs`.

### 3.3 Continuation Chaining and Episode Extraction
- Closed turns are evaluated by `prompts/chain.md` using the previous final reply and the new user request.
- When a chain closes, `prompts/extraction.md` extracts an episode from the unified event sequence. Chains without a reply and tool call, or with a short reply and no tool call, are discarded before extraction (see [pipeline](pipeline.md#1-stages-and-stage-switches)).
- The input keeps every event of the chain; only commands and tool outputs longer than 1,500 characters are clipped to their two ends. Input above `extraction.max_input_chars` fails instead of being cut.

### 3.4 Synchronous Delivery and Recall
- **Session start:** The session's context (its project, or its host and folder) gets an index of its most recent episodes, limited by `delivery.episode_index_limit` and `delivery.token_budget`. No embedding is needed.
- **Each prompt:** The prompt is embedded and recalled against the episodes: a vector list (best cosine over objective and sections) and a BM25 list over the text, fused by reciprocal rank. Only an episode whose best cosine reaches `delivery.related_threshold` is injected, at most `delivery.related_limit` of them.
- Each delivery and each candidate of its recall is logged for the activity page.
- Fails open: timeouts or network failures cause delivery to exit cleanly without blocking the developer.

### 3.5 Explicit Search
- Exposed via stdio MCP server (`menvane mcp`), MCP over HTTP (`POST /mcp` on `127.0.0.1:7710`), and CLI (`menvane search`):
  - `search_episodes`: Search over episodes by meaning and exact terms. It is the same recall as per-prompt injection, without the gate and without the boosts.
  - `get_episode`: Reads episode metadata and markdown body.
  - `open_turn`: Retrieves raw turn event transcripts and tool outputs.

### 3.6 Model Gateway
- OpenAI-compatible HTTP client for embeddings and chat completions.
- Applies the task prefixes `search_result` (queries) and `document` (episode objectives and sections).
- Cuts each embedding request to 6,000 characters, with a single retry on HTTP 400 at two thirds of the length.
- Prioritizes delivery embedding requests over pipeline background jobs.

---

## 4. Human Review

Human review is reserved strictly for failed pipeline jobs:
- If a model response cannot be parsed or an infrastructure error persists past `pipeline.max_attempts`, the job enters the review queue.
- Through the UI (`#/review`), developers can inspect the error, retry the job, or discard it.
- There are no classifier heads, training labels, or manual item approval queues.

---

## 5. Storage and Repository Crate Structure

### Storage Policy
- Single SQLite database (`events.db`) using WAL mode.
- Schema versioning via `PRAGMA user_version`. Older stores are refused on startup with an instruction to move the file aside; no automatic migrations are performed. New tables and columns are created when a store opens.
- Stable IDs:
  - Turns and episodes: `e-xxxxxx` (short hash of the initiating user prompt key).
- Main tables: `events`, `turns`, `turn_events`, `chains`, `episodes`, `episode_vectors`, `episode_fts`, `pipeline_jobs`, `llm_calls`, `deliveries`, `session_starts`, `settings`, `prompts`. The full list is in [pipeline](pipeline.md#3-sqlite-store-schema).

### Workspace Crates

- [`crates/menvane-core`](../crates/menvane-core): Domain types: `Episode`, `Turn`, `AgentEvent`, `TranscriptEvent`, ID utilities, and time functions.
- [`crates/menvane-store`](../crates/menvane-store): SQLite persistence (`events.db`). Manages the tables, the vector and full-text indexes, queue counters, and write transactions.
- [`crates/menvane-gateway`](../crates/menvane-gateway): OpenAI-compatible HTTP client for `/v1/embeddings` and `/v1/chat/completions`. Handles task prefixes, the embedding cap, and priority queues.
- [`crates/menvane-adapters`](../crates/menvane-adapters): Connectors for Claude Code, Codex, OpenCode, and Antigravity, hook management, transcript parsing, and the context identity resolver (host, folder, project).
- [`crates/menvane-engine`](../crates/menvane-engine): Core business logic: turn segmentation, continuation chaining, episode extraction, the index, the recall, and the delivery rules.
- [`crates/menvane`](../crates/menvane): Executable application: daemon orchestrator, CLI commands, stdio and HTTP MCP server (`POST /mcp`), settings, activity, and local HTTP web server (`127.0.0.1:7710`).
