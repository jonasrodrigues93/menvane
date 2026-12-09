# Turns and episodes guide

Menvane structures interaction history into a four-stage hierarchy:

```text
Session ──▶ Turn ──▶ Continuation Chain ──▶ Episode
```

---

## 1. Turns and Sessions

### Turns
A **turn** represents a single user interaction unit: from the user's initial prompt through all reasoning steps, tool calls, tool outputs, and assistant messages, ending when a subsequent user input is entered, the session terminates, or the inactivity threshold (`turns.inactivity_secs`) passes.

- **Subagents:** Tasks performed by background or delegated subagents are grouped under the turn that launched them.
- **Pre-input activity:** Context or setup events logged before the session's first user prompt are not assigned to any turn and remain marked as `no_user_input`.
- **Identifiers:** Every turn has an ID formatted as `e-xxxxxx`, derived as a base32 hash of the starting user input event key.

### Sessions screen (`#/sessions`)
The Sessions view provides a bird's-eye view of all captured agent sessions, listed newest first:
- Each session tile displays the agent name, project name, session ID, start and end timestamps, turn count, event count, and extracted episode count.
- Clicking a tile opens `#/sessions/<session_id>`, rendering a continuous chronological transcript of the session.
- Each turn features a distinct separator displaying its ID, duration, objective (or initial prompt text), extraction status badge, and a direct link to the extracted episode when available.
- Direct URL anchors allow precise deep-linking:
  - `#/sessions/<session_id>/turns/<turn_id>` scrolls directly to the specified turn.
  - Appending `?highlight=<source_key>` highlights a specific tool call, output, or event.

---

## 2. Episodes

An **episode** is the distilled operational extraction produced from a closed continuation chain of turns.

### Structure
An extracted episode contains:
- **`title`:** A short, descriptive title summarizing the task.
- **`objective`:** The developer's technical goal.
- **`summary`:** An impersonal narrative summary of what was performed and the final result.
- **`body`:** A comprehensive Markdown account detailing specific commands run, outcomes observed, and technical discoveries.

Each episode is also indexed for recall: one vector for its objective, one for each section of its body, and a full-text row. See [retrieval and delivery](retrieval-and-delivery.md#2-episode-index).

### Episodes screen (`#/episodes`)
The Episodes screen lists all extracted episodes in reverse chronological order:
- **List view:** Shows each episode's title, objective (or summary), agent, project name, turn count, date, and a **Ver na sessão** link to jump directly into the raw session transcript.
- **Job state badges:** Each row shows the state of the episode's pipeline job: `aguardando`, `processando`, `pausado`, `em revisão`, `falha`, `ignorado` or `concluído`.
- **Detail view (`#/episodes/<id>`):** Displays the full episode record (title, objective, summary, and markdown body).

### Search and filters
- **Search (`q`):** Case-insensitive substring search across episode title, objective, summary and body. Does not search raw turn transcripts. Semantic search is available through the MCP tool and the CLI (see [retrieval and delivery](retrieval-and-delivery.md#5-explicit-agent-search-mcp-and-cli)).
- **Agent:** Filter by one or more agents (`codex`, `claude-code`, `opencode`, `antigravity`).
- **Project:** Filter by project. The list offers the projects by name; the filter uses their keys (`marker:`, `git:`, `gitdir:`, `cwd:` or `legacy:`).
- **Date range:** Inclusive `from` and `to` date selectors.
- **Order:** Toggle between descending (newest first) and ascending (oldest first).

---

## 3. Web API

The web API provides read access to sessions, turns, and episodes.

```http
GET /api/episodes?q=&agent=&project=&from=&to=&tz=&order=&offset=&limit=
GET /api/episodes/<id>
GET /api/sessions?session_id=&agent=&project=&limit=
GET /api/sessions/<id>
GET /api/turns
GET /api/turns/<id>
```

### Episode list (`GET /api/episodes`)
Returns paginated episode items:

```json
{
  "items": [
    {
      "id": "e-7x2qpd",
      "agent": "codex",
      "session_id": "sess-123",
      "project_id": "git:3f9c2a7d",
      "project_name": "acme/menvane",
      "started_at_ms": 1729177200000,
      "ended_at_ms": 1729177320000,
      "title": "Build local Docker image",
      "objective": "Publish the application container to nas.local:5000",
      "summary": "Built image and pushed successfully over HTTP insecure registry.",
      "job_state": "done",
      "job_stage": "index",
      "turns_count": 2
    }
  ],
  "total": 1,
  "offset": 0,
  "limit": 50,
  "projects": [{"key": "git:3f9c2a7d", "name": "acme/menvane"}]
}
```

### Episode detail (`GET /api/episodes/<id>`)
Returns full episode details:

```json
{
  "id": "e-7x2qpd",
  "session_id": "sess-123",
  "agent": "codex",
  "project_id": "git:3f9c2a7d",
  "project_name": "acme/menvane",
  "started_at_ms": 1729177200000,
  "job_state": "done",
  "job_stage": "index",
  "turns_count": 2,
  "episode": {
    "title": "Build local Docker image",
    "objective": "Publish the application container to nas.local:5000",
    "summary": "Built image and pushed successfully over HTTP insecure registry.",
    "body": "Executed `docker build` followed by `docker push nas.local:5000/app:latest`. Configured insecure registry flag in daemon.json."
  }
}
```

If the turn exists but has no extracted episode, the endpoint responds with HTTP 404:
```json
{
  "error": "Este turno não tem episódio extraído",
  "id": "e-7x2qpd",
  "session_id": "sess-123",
  "has_turn": true
}
```
The UI displays an informative message with a link to view the raw turn in the session transcript rather than a generic error.
