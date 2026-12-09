# Retrieval and delivery

Menvane gives episode context to coding agents in three ways:
1. **Session start:** An index of the most recent episodes of the session's context (its project, or its host and folder).
2. **Each prompt:** Up to `delivery.related_limit` past episodes that closely match the prompt (section 4).
3. **On demand:** `search_episodes`, `get_episode` and `open_turn` through MCP or the CLI (section 5).

Delivery runs without LLM inference. It needs one query embedding and some vector and full-text lookups, so it fits the hook timeouts (`daemon.inject_timeout_ms`, default 2,000 ms). If the daemon or the embedding endpoint is unreachable, Menvane fails open and the agent continues without the extra context.

---

## 1. Context: host, folder and project

Every event carries three identities, resolved on the machine where the agent runs:

- **Host:** the machine id (`/etc/machine-id`). Entries recorded on another host show its first 8 characters.
- **Folder:** the directory the session was opened in.
- **Project:** the nearest `.menvane.toml` marker or git repository going up from the folder. The nearest one wins.

The project key does not depend on path or machine:

| Found as | Key | Name |
|---|---|---|
| `.menvane.toml` with a `[project]` table holding `id` | `marker:<id>` | `[project].name`, else the folder name |
| git repository with commits | `git:<root commit>` | `owner/repo` from the `origin` remote (else the first remote), else the folder name of the main checkout |
| git repository without commits | `gitdir:<common git dir>` | as for git |
| no project | `cwd:<machine>:<folder>` | the folder name |

A marker is a `.menvane.toml` file with a `[project]` table. `id` is required and `name` is optional:

```toml
[project]
id = "menvane"
name = "Menvane"
```

A file without `[project]`, or without `id`, is not a marker, and the search keeps going up. Clones, worktrees and renamed folders of the same repository share its git key. A marker keeps its key wherever the folder is moved.

Folders outside any project keep a `cwd:` key. They scope the session start to that host and folder, but never earn the project boost. The answer is cached per folder and rechecked when a marker or `.git` entry it looked at changes, so adding a marker or running `git init` takes effect without restarting the daemon.

---

## 2. Episode index

An episode becomes searchable once the [`index` stage](pipeline.md#1-stages-and-stage-switches) has run for it. For each episode the index holds:

- **Objective vector:** the objective, embedded with the `document` template.
- **Section vectors:** one per non-empty section of the body. A section is the text under a markdown heading, outside fenced code. Each is embedded as `title: {episode title} | text: {heading}` followed by the section text, cut at `recall.section_max_chars` (default 2,000 characters).
- **Full-text row:** title, objective, summary and body in FTS5, tokenized with `unicode61 remove_diacritics 2`, so accents do not matter.

Indexing an episode again replaces its section vectors and its full-text row. Episodes extracted before this stage existed are indexed when the daemon starts.

---

## 3. Recall

Search and per-prompt injection share one recall. It ranks episodes in two lists and fuses them:

1. **Eligibility:** Per-prompt recall considers only episodes that started before the prompt and that do not belong to the prompt's own session. Search has neither restriction.
2. **Vector list:** Each episode's best cosine between the query and its objective or section vectors. The top `recall.candidates` (default 50) enter the list.
3. **Term list:** BM25 over title (weight 3), objective (2), summary (2) and body (1). The query is the distinct words of two or more characters in the text, without Portuguese and English stopwords, joined by `OR` (at most 64 terms). The top `recall.candidates` enter the list.
4. **Fusion:** Reciprocal rank fusion. Each list adds `1 / (recall.rrf_k + position)` to an episode's score, so the scales of the two signals never meet.
5. **Boosts:** `recall.project_boost` is added to episodes of the prompt's project and `recall.host_boost` to episodes recorded on the prompt's host. Boosts break ties. They never filter, so an episode of another project with a much better match still ranks first, which is how facts about the environment reach a project that does not own them.
6. **Order:** Score descending, then episode ID ascending.

The vector list decides nothing on its own: per-prompt injection has its own gate (section 4), and the term list never passes it.

---

## 4. Per-prompt injection

On each user prompt that is not ignored input (see `capture.ignored_user_input_prefixes`):

1. The prompt, cut to `recall.query_max_chars`, is embedded with the `search_result` prefix within `delivery.timeout_ms`. If the embedding fails or times out, nothing is injected for this prompt and nothing is logged.
2. The recall runs (section 3).
3. **Gate:** a candidate passes only if its best cosine is at least `delivery.related_threshold` (default `0.81`).
4. **Left out:** a candidate is not injected if it was already delivered to this session (by the session index or an earlier prompt), or if `delivery.related_limit` (default `3`) episodes were already picked.
5. The rest, best recall score first, is wrapped in `<menvane-related-episodes>` (template [`delivery_related`](prompts.md#24-delivery_relatedmd-per-prompt-template)) and sent with the prompt.

Injection is rare by design. A useful episode left out costs less than an irrelevant one injected into every prompt. The ten best candidates of the recall, plus every injected one, are logged with their components, injected or not (section 7). The injected block is removed from the captured user input, so it never comes back as a new prompt.

Recall and injection read the `recall` section and `delivery.related_threshold`, `delivery.related_limit` and `delivery.timeout_ms` (see [configuration](configuration.md#10-recall)).

---

## 5. Explicit agent search (MCP and CLI)

Agents can search and read episodes and raw turns on demand. The search uses the same recall without the gate and without the boosts, since it has no session context, and returns up to `search.result_limit` entries.

### Model Context Protocol (MCP)

Menvane provides MCP tools through two transports that share one implementation:
1. **Stdio:** A standalone process started with `menvane mcp`.
2. **HTTP:** A streamable HTTP endpoint at `POST /mcp` served by the daemon (`http://127.0.0.1:<ui.port>/mcp`, default port `7710`).

Both expose three tools:

- `search_episodes(query)`: Searches the episodes of all projects and hosts by meaning and by exact terms. The `query` is a natural-language sentence or question, and its exact terms are matched too. Returns up to `search.result_limit` entries in the [entry format](#index-format). Nothing is filtered by a threshold.
- `get_episode(id)`: Returns a header line (`[id] title (YYYY-MM-DD) · agent · project`) followed by the episode's full markdown.
- `open_turn(id, start, count)`: Returns the raw events and tool outputs of a turn, for deep diagnosis.

#### HTTP MCP transport (`POST /mcp`)

The HTTP endpoint implements a streamable, JSON-only JSON-RPC 2.0 interface:
- Requests send a standard JSON-RPC 2.0 payload (`initialize`, `ping`, `tools/list`, `tools/call`) via `POST /mcp` with `Content-Type: application/json` and receive `200 application/json`.
- Notifications (messages without an `id`, such as `notifications/initialized`) receive `202 Accepted` with an empty body.
- Batch requests (arrays) are rejected with JSON-RPC error `-32600`.
- Unsupported HTTP methods (`GET /mcp`, `DELETE /mcp`) return `405 Method Not Allowed` with `Allow: POST`. No sessions are required.

#### Agent auto-registration

Connecting an agent with `menvane connect <agent>`, or from **Settings → Agents**, registers the HTTP MCP server (`http://127.0.0.1:<ui.port>/mcp`) in that agent's configuration file, keeping unrelated settings. The first time, a `.menvane.bak` copy of the file is kept. Disconnecting removes the runtime hooks and the `menvane` MCP entry.

#### Manual agent configuration

If not using automatic connection, you can connect coding agents to Menvane's HTTP MCP server manually:

**Claude Code:** Add to `~/.claude.json` under `mcpServers`:
```json
{
  "mcpServers": {
    "menvane": {
      "type": "http",
      "url": "http://127.0.0.1:7710/mcp"
    }
  }
}
```

**Codex:** Add to `~/.codex/config.toml`:
```toml
[mcp_servers.menvane]
url = "http://127.0.0.1:7710/mcp"
```

**OpenCode:** Add to `opencode.json` (or `opencode.jsonc`):
```json
{
  "mcp": {
    "menvane": {
      "type": "remote",
      "url": "http://127.0.0.1:7710/mcp",
      "enabled": true
    }
  }
}
```

**Antigravity:** Register via CLI or configuration:
```bash
agy mcp add --url http://127.0.0.1:7710/mcp
```

### Index format

Session indexes, per-prompt injections and search results share one entry format: two lines, with internal whitespace collapsed.

- **Line 1:** `[id] title (date · project · host)`. The project is left out when the episode has none. The host is shown only when the episode was recorded on another machine. Search results append the best cosine of the query to the line, as ` · 0.83`.
- **Line 2:** the summary.

```text
[e-5kwmet] Configure model router presets (2026-10-18 · owner/homelab)
Configured systemd service and added Intel GPU acceleration presets.
[e-1a2b3c] Deploy local docker registry (2026-10-17 · owner/homelab · a1b2c3d4)
Initialized registry container listening on port 5000 with volume mounts.
```

Search results of MCP `tools/call` are returned in `content[0].text`, and the CLI prints the same text.

### Command-line interface (CLI)

Developers can run equivalent queries from the terminal:

```bash
menvane search episodes "docker push"
menvane search episode e-1a2b3c
menvane search turn e-1a2b3c --start 0 --count 20
```

---

## 6. Session start index

At the start of a session, Menvane injects up to `delivery.episode_index_limit` (default `10`) episodes of the session's context, newest first:
- **With a project:** the project's episodes, from any host and any folder.
- **Without a project:** the episodes of the same host and the same folder.

The episodes are budgeted as whole entries against `delivery.token_budget` tokens at `delivery.token_chars` characters per token, so an episode title is never injected without its summary. When the context has no episodes the block is still injected, with a line saying so, so the agent knows it can search; only a session without a cwd gets nothing. The index needs no embedding, so it is delivered even when the model endpoints are offline. It is injected once per session.

Each session start is recorded with the episodes it contained, and the [activity page](#7-telemetry-atividade) shows it.

---

## 7. Telemetry: "Atividade"

Every session start and every prompt is recorded with all of its candidates. For each candidate Menvane keeps the components of the recall (the cosine, the BM25 score and rank, the RRF score and the boosts), whether it passed the gate, and whether it was injected or why not:

| Reason | Meaning |
|---|---|
| `abaixo do limiar` | best cosine below `delivery.related_threshold` |
| `já entregue na sessão` | already delivered to the session |
| `acima do limite` | `delivery.related_limit` already reached |

The **Atividade** page (`#/activity`) lists these deliveries newest first. An injected episode is marked `aberto` when a later `get_episode` call of the same session fetched it. That mark is derived when the page is read and is not stored. The page also lists every call an agent made to the MCP tools over HTTP (`search_episodes`, `get_episode`, `open_turn`) with the full request parameters (name, arguments and `_meta`), the text delivered to the agent, the whole JSON-RPC response, the client's `User-Agent` and the `Mcp-Session-Id`. Menvane issues that id on `initialize`; a client that does not send it back leaves the field empty, and the call cannot be tied to an agent session. The dashboard shows how many prompts received an injected episode, and the share of injected episodes that were opened.

---

## 8. Fail-open architecture

Menvane is designed as a background assistant that never obstructs developer progress:

- **Hook timeouts:** The prompt and session-start hooks wait at most `daemon.inject_timeout_ms` (default `2000` ms). If the daemon does not answer in time, the hook exits with code 0 and no context. Hook errors are written to `hook.log`, not to the agent's terminal.
- **Service downtime:** If the daemon is stopped or crashes, the hooks fail open without displaying errors.
- **Model endpoint failure:** If the embedding endpoint is offline or slower than `delivery.timeout_ms`, per-prompt injection is skipped for that prompt. The session index, which needs no embedding, is still delivered.
