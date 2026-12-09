# Menvane — Application Architecture

*Macro components and technical design.*
*Implements the episode architecture across Menvane's daemon, connectors, pipeline, store, and UI.*

---

## 1. Architectural Foundation

| Dimension | Design |
|---|---|
| **Stored unit** | **Episodes** (`Episode`: title, objective, summary, and sectioned body), extracted from closed chains of turns |
| **Capture** | **Full transcription** (reasoning, tool calls, tool outputs, compactions, subagents) read from agent session files |
| **Context** | Every event is resolved to a host, a folder and a project key (marker or git root commit), independent of path and machine |
| **Models** | **No internal weights.** External **OpenAI-compatible** endpoints: `/v1/embeddings` and `/v1/chat/completions` |
| **Generative LLM** | **Used for chaining and extraction**, strictly out of the synchronous delivery path |
| **Retrieval** | Hybrid recall over episodes: section vectors and BM25, fused by reciprocal rank, boosted by project and host |
| **Human review** | **Failed job management** (inspect, retry, or discard failed pipeline jobs) |
| **Agent delivery** | Session start index, per-prompt injection behind a similarity gate, and **on-demand search** via MCP and CLI |

Retained architectural patterns:
- Fail-open daemon design;
- Connectors with idempotent `connect` and `disconnect`;
- Append-only event log as primary record of interaction;
- Idempotent historical `import`;
- Local web interface on `127.0.0.1` with host and origin validation;
- Project scoping by repository root commit or by a `.menvane.toml` marker.

---

## 2. System Overview

```text
 Claude Code ─┐                                  ┌──────────────────────── DAEMON ─────────────────────────┐
 Codex ───────┤ hooks ──▶ hook client ──────────▶│ DELIVERY (sync, no LLM) ◀── episode_vectors ◀┐           │
 OpenCode ────┤                                  │ (session index, per-prompt recall)         │           │
 Antigravity ─┘                                  │ TRANSCRIPT READER ──────▶ EVENT LOG        │           │
      │                                          │      (live + import)          │            │           │
      └── session files ────────────────────────▶│                               ▼            │           │
                                                 │ PIPELINE (persistent async queue)          │           │
 agent ── search tool (MCP/CLI) ────────────────▶│  segment ──▶ chain ──▶ extract ──▶ index ─┴─▶ STORE  │
                                                 │                 │                           │          │
 browser ── local UI ───────────────────────────▶│ REVIEW ─────────┴─ failed jobs ◀────────────┘          │
                                                 └───────────────────────────────┬────────────────────────┘
                                                                                 │ OpenAI-compatible
                                                                     ┌───────────┴───────────┐
                                                                     │ MODEL GATEWAY         │
                                                                     │ embeddings · chat     │
                                                                     └───────────┬───────────┘
                                                                   local (e.g. llama.cpp) or remote server
```

---

## 3. Components

### 3.1 Connectors
- Dedicated adapter per agent: Claude Code, Codex, OpenCode, and Antigravity.
- Handled duties:
  1. Installing and uninstalling runtime hooks in agent configuration files;
  2. Translating native events to normalized `AgentEvent` payloads;
  3. Formatting prompt context blocks using the delivery templates.
- The hooks that may return context (for Claude Code, `SessionStart` and `UserPromptSubmit`) are synchronous, retrieving context from the daemon.
- Other hooks notify the daemon that new transcript data is ready to read.
- Fail-open: if the daemon is stopped or slow, the agent continues normally without context.

### 3.2 Transcript Readers
- Normalizes native session transcripts into a unified event format (`TranscriptEvent`):
  - User prompts;
  - Reasoning blocks;
  - Assistant text responses;
  - Tool invocations and outputs;
  - Context compactions;
  - Subagent events linked to parent sessions.
- **Two operating modes:**
  - *Live reader:* Incremental file reading from the last recorded offset;
  - *Import scanner:* Batch historical ingestion (`menvane import`).
- Ingest filtering strips injection markers and redacts secrets (`capture.redact_patterns`).

### 3.3 Event Log and Store
- **Event Log:** Append-only, sanitized records in `events.db`.
- **Derived storage:**
  - `turns` and `chains`, with the project key and name of each turn;
  - `episodes` (title, objective, summary, body), with `episode_vectors` (objective and section vectors) and `episode_fts` (full text);
  - `pipeline_jobs` (persistent state machine for pipeline stages);
  - `deliveries` and `session_starts` (what was offered to each session and prompt).
- Older schemas are refused at startup; Menvane does not perform schema migrations.

### 3.4 Async Pipeline
Persistent queue with three sequential stages after capture and segmentation:

| Stage | Operation | Mechanism |
|---|---|---|
| **`chain`** | Evaluates whether consecutive turns continue the same task | Lightweight LLM judge ([`prompts/chain.md`](../../prompts/chain.md)) |
| **`extract`** | Closed continuation chain → episode | LLM extraction ([`prompts/extraction.md`](../../prompts/extraction.md)) |
| **`index`** | Embeds the episode objective and each body section, writes the full-text row | Vector embedding with the `document` template; FTS5 table `episode_fts` |

### 3.5 Delivery (Synchronous)
- **Zero LLM latency:** Delivery uses one query embedding, vector cosine similarity and an FTS5 query, to meet hook timeouts.
- **Session start:** The index of the context's latest episodes (the project's, or the host and folder's when there is no project), capped by `delivery.episode_index_limit` and `delivery.token_budget`.
- **Each prompt:** Recall over all episodes, a gate on the best cosine (`delivery.related_threshold`), and at most `delivery.related_limit` episodes injected with the prompt. Each episode is injected once per session.
- **Telemetry:** Every delivery is logged with all its candidates and their components; the activity page shows what was injected, what was left out, and what the agent opened.
- **Fail-open:** Timeouts or network failures cause delivery to exit cleanly without blocking the developer.

### 3.6 Search Tools
Exposed to agents via stdio MCP server (`menvane mcp`), HTTP MCP (`POST /mcp`) and CLI (`menvane search`):
- `search_episodes`: Search over episodes by meaning and exact terms, with the same recall as per-prompt injection and without the gate;
- `get_episode`: Reads an episode's markdown;
- `open_turn`: Retrieves raw turn event transcripts and tool outputs.

### 3.7 Model Gateway
- Unified client for OpenAI-compatible `/v1/embeddings` and `/v1/chat/completions`.
- Prepends the task prefixes (`search_result` for queries, `document` for episodes) to embedding inputs.
- Cuts each embedding request to 6,000 characters, with an automatic single retry on HTTP 400.
- Prioritizes delivery embedding requests ahead of background pipeline jobs.

### 3.8 Human Review
- Dedicated UI queue (`#/review`) for failed pipeline jobs.
- Allows inspecting error context, retrying failed stages, or discarding broken jobs.
- No classifier heads or training loop.

### 3.9 Local Web UI
Runs on `127.0.0.1:7710`:
- **Episodes:** List and detail view showing title, objective, summary, and body.
- **Sessions:** Transcript browser with turn separators and deep-linking.
- **Episodes in action** (`#/activity`): Deliveries per prompt and session start, with their candidates, injected or left out, and whether the episode was opened.
- **Dashboard:** Queue counters, throughput timings, total counts, and the delivery numbers.
- **Review:** Inspection and retry interface for failed pipeline jobs.
- **Settings:** In-browser configuration editor and prompt manager.

---

## 4. Embeddings

### 4.1 Request limits
- Target embedding model: EmbeddingGemma 2 or compatible text embeddings.
- Standard embedding dimension: 768 dimensions.
- Server slot constraint: Input text is cut at 6,000 characters to stay within the server's 2,048-token request slot.

### 4.2 Task Prefixes

| Prefix | Type | Usage |
|---|---|---|
| `task: search result \| query:` (`search_result`) | asymmetric | Queries of episode search and of per-prompt injection |
| `title: {title} \| text: {text}` (`document`) | symmetric | Episode objective vectors and section vectors |

### 4.3 Indexed Text per Object

| Object | Indexed text | Vectors |
|---|---|---|
| **Episode** | Objective, and each body section under its heading | One objective vector and one vector per section (`episode_vectors`) |
| **Episode text** | Title, objective, summary and body | FTS5 row (`episode_fts`), for exact terms |
| **Prompt / Query** | Raw user prompt or search query | `search_result` prefix applied at request time |

---

## 5. Main Flows

### Live Mode
1. **Session start:** Hook → Daemon → session index (the context's latest episodes) → inject `<menvane-episodes>`.
2. **Each prompt:** Hook → Daemon → embed the prompt → recall → gate → inject `<menvane-related-episodes>` (when an episode passes), and log the ten best candidates plus every injected one.
3. **Turn / Session End:** Hook notifies → Live reader parses new events → Persist to `events.db`.
4. **Turn Segmentation:** Deterministic rule segments events into turns.
5. **Pipeline:**
   - Turn evaluated by `chain` judge;
   - Closed chain extracted into `episode` by `extract`;
   - Episode indexed by `index` (objective vector, section vectors, full-text row).

### Import Mode
- History scanner parses existing session directories.
- Segments turns and evaluates continuation chains.
- Processes the extraction stages in chronological order of `occurred_at_ms`.

---

## 6. Constraints

| Constraint | Rule |
|---|---|
| **Locality** | Local by default; remote endpoints require explicit configuration. |
| **Synchronous path** | No generative LLM in delivery: prompt embedding, vector scoring and the FTS5 query must fit the hook timeout. |
| **Fail-open** | Agent workflows are never interrupted if Menvane is offline or encounters an error. |
| **Model independence** | Uses standard OpenAI-compatible REST APIs; no embedded model weights. |
| **Auditability** | Every turn and episode keeps its source events with timestamps. |
| **Privacy** | Secrets redacted before logging, `.menvaneignore` respected, no telemetry. |
