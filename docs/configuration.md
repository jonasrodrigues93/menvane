# Menvane — Configuration Reference

Menvane stores its configuration in its SQLite database (`events.db`, under `~/.local/share/menvane/` or the directory defined by `MENVANE_HOME`). Only the values that differ from the defaults are stored, so every parameter is optional and future default changes apply on their own. Edit the values in **Settings** or through the [settings API](ui-settings.md#5-settings-api); every change **applies on the fly**: the daemon, the hooks and the UI pick it up within a fraction of a second, with no restart.

Prompts are stored the same way and fall back to the text bundled in the binary (see [prompts.md](prompts.md)).

Menvane follows a **strict validation** policy: unrecognized fields or values outside valid boundaries are rejected with informative error messages (HTTP 422 with per-field errors when saving). A stored configuration that stops validating is ignored with a warning, and the last valid configuration keeps running.

On-the-fly notes: a changed `ui.port` moves the UI listener to the new port (agents registered with the old MCP URL need `menvane connect` again); `pipeline.concurrency` starts or retires extraction workers; `chat.*` and `embeddings.*` changes (endpoint, model, key, concurrency) reach the next request; requests already in flight finish with the settings they started with.

---

## 1. `daemon`

Controls communication timeout limits with agent hooks.

### `daemon.inject_timeout_ms`
- **Role:** Timeout (in milliseconds) that the prompt hook process waits for a daemon response containing injected episodes.
- **Default:** `2000` (2 seconds).
- **Effect of increasing:** Provides more headroom for the daemon to search and rank on heavily loaded servers or high-latency embedding connections.
- **Effect of decreasing:** Faster return to the agent prompt, but increases the frequency of silent injection drop (*fail-open*) if the daemon does not respond in time.
- **Validation:** Must be greater than 0.

### `daemon.capture_timeout_ms`
- **Role:** Timeout (in milliseconds) for asynchronous notification hooks (e.g. turn start, tool finish, session end).
- **Default:** `500` (0.5 seconds).
- **Effect of increasing:** Ensures the daemon captures events even when the local IPC queue is momentarily congested.
- **Effect of decreasing:** Minimizes any latency in the agent terminal.
- **Validation:** Must be greater than 0.

### `daemon.sqlite_busy_timeout_ms`
- **Role:** Maximum time (in milliseconds) each SQLite connection waits for a database lock before reporting contention. The daemon retries busy writes briefly; persistent contention waits for the next cycle without charging job attempts.
- **Default:** `30000` (30 seconds).
- **Effect of increasing:** Tolerates longer concurrent write transactions.
- **Effect of decreasing:** Detects contention sooner.
- **Validation:** Must be greater than 0.

---

## 2. `embeddings`

Configures the OpenAI-compatible endpoint for computing embedding vectors (recommended: **EmbeddingGemma 2**).

### `embeddings.base_url`
- **Role:** Base URL of the embedding server (e.g. `http://127.0.0.1:8080`). Requests are sent to `{base_url}/v1/embeddings` unless `embeddings.paths` says otherwise.
- **Default:** `""` (empty).
- **Effect of setting:** Points to the server instance (local or remote).
- **Validation:** Must start with `http://` or `https://`. If provided, `embeddings.model` is required.

### `embeddings.model`
- **Role:** Embedding model identifier sent in the JSON request body (e.g. `embeddinggemma-2`).
- **Default:** `""` (empty).
- **Effect of setting:** Defines which model on the server processes embeddings. Changing the model invalidates and requires regenerating existing vectors.
- **Validation:** Must be defined together with `embeddings.base_url`.

### `embeddings.api_key`
- **Role:** API key sent in the `Authorization: Bearer <key>` header, or in the `embeddings.headers` values that use `{api_key}`.
- **Default:** `""` (no authentication, default for local instances).
- **Effect of setting:** Allows authenticating against protected gateways or external providers.

### `embeddings.timeout_ms`
- **Role:** HTTP request timeout (in milliseconds) for the embeddings endpoint.
- **Default:** `30000` (30 seconds).
- **Effect of increasing:** Tolerates larger batches of text or GPU servers under load.
- **Effect of decreasing:** Fails hung connections faster, allowing immediate retries or clean degradation.
- **Validation:** Must be greater than 0 when the endpoint is configured.

### `embeddings.concurrency`
- **Role:** Maximum number of simultaneous HTTP calls to the embeddings endpoint.
- **Default:** `2`.
- **Effect of increasing:** Accelerates batch processing (during imports), provided the server supports concurrency.
- **Effect of decreasing:** Reduces pressure on model servers running single queues or low VRAM.
- **Validation:** Must be greater than 0.

### `embeddings.retries`
- **Role:** Number of additional retry attempts on connection failure or transient HTTP errors (5xx/429).
- **Default:** `2`.
- **Effect of increasing:** Makes the system more resilient to temporary inference server hiccups.
- **Effect of decreasing:** Fails the pipeline job faster, scheduling retries according to queue policy.

### `embeddings.retry_delay_ms`
- **Role:** Base wait time (in milliseconds) before retrying a call to the embeddings endpoint.
- **Default:** `500`.
- **Effect of increasing:** Gives more time for the server to recover from load spikes.
- **Effect of decreasing:** Retries faster.

### `embeddings.extra_body`
- **Role:** JSON object merged into the top-level JSON fields of `/v1/embeddings`, for options the server accepts. Works like `chat.extra_body`.
- **Default:** empty object (`{}`).
- **Validation:** Cannot overwrite `model`, `input`, `messages` or `response_format`.

### `embeddings.paths`
- **Role:** Request paths for APIs that keep the OpenAI-compatible contract at another address, such as corporate gateways or Azure OpenAI. Keys: `embeddings` and `models`. A value starting with `/` is appended to `embeddings.base_url`; an `http://` or `https://` URL is used as is; `{model}` is replaced by `embeddings.model`. An empty `models` path turns **Check connection** off, for gateways that do not list models. A missing key keeps the default (`/v1/embeddings`, `/v1/models`).
- **Example:** `{"embeddings": "/api/llm/v2/embeddings"}`
- **Default:** empty object (`{}`).
- **Validation:** Only `embeddings` and `models`; `embeddings` cannot be empty; each path starts with `/`, `http://` or `https://` and has no spaces.

### `embeddings.headers`
- **Role:** Extra HTTP headers sent with every request to this endpoint. `{api_key}` in a value is replaced by `embeddings.api_key`; when a header uses it, or when `Authorization` is set here, the default `Authorization: Bearer` header is not sent. Keep secrets in `embeddings.api_key` and reference them with `{api_key}`: header values are shown in the UI.
- **Example:** `{"X-API-Key": "{api_key}", "X-Tenant": "team-a"}`
- **Default:** empty object (`{}`).
- **Validation:** Header names are HTTP tokens; values cannot contain line breaks.

---

## 3. `embedding_prefixes`

Task prefixes required by **EmbeddingGemma 2** to extract optimal semantic representations depending on query purpose.

### `embedding_prefixes.search_result`
- **Role:** Asymmetric prefix applied to the queries of episode search (MCP and CLI) and of per-prompt injection.
- **Default:** `"task: search result | query: "`.
- **Validation:** Must not be empty.

### `embedding_prefixes.document`
- **Role:** Formatting template for indexed episode objectives and sections. A document without a title uses `title: none`, as EmbeddingGemma expects.
- **Default:** `"title: {title} | text: {text}"`.
- **Validation:** Must contain `{title}` and `{text}` placeholders.

---

## 4. `chat`

Configures the OpenAI-compatible endpoint for running the instruct LLM responsible for extracting episodes and deciding turn continuations.

### `chat.base_url`
- **Role:** Base URL of the chat server (e.g. `http://127.0.0.1:33685`). Requests are sent to `{base_url}/v1/chat/completions` unless `chat.paths` says otherwise.
- **Default:** `""` (empty).
- **Validation:** Must start with `http://` or `https://`. If provided, `chat.model` is required.

### `chat.model`
- **Role:** Model identifier sent in requests (e.g. `qwen3.8-27b-uncensored-q4_k_m`).
- **Default:** `""` (empty).
- **Validation:** Must be defined together with `chat.base_url`.

### `chat.api_key`
- **Role:** API key sent in the `Authorization: Bearer <key>` header, or in the `chat.headers` values that use `{api_key}`.
- **Default:** `""`.

### `chat.timeout_ms`
- **Role:** Response timeout (in milliseconds) for chat completion calls.
- **Default:** `30000` (30 seconds).
- **Effect of increasing:** Allows processing longer transcripts on models with lower token generation rates.
- **Effect of decreasing:** Aborts stuck requests earlier.
- **Validation:** Must be greater than 0 when the endpoint is configured.

### `chat.concurrency`
- **Role:** Maximum number of simultaneous generation calls to the chat model.
- **Default:** `2`.
- **Effect of increasing:** Increases throughput of the async pipeline if the server has enough slots.
- **Effect of decreasing:** Ensures the LLM server does not suffer from context or RAM contention.
- **Validation:** Must be greater than 0.

### `chat.retries`
- **Role:** Number of automatic retries if the request fails or the model produces JSON output that fails schema validation.
- **Default:** `2`.
- **Effect of increasing:** Greater tolerance to model formatting errors.
- **Effect of decreasing:** Fails the extraction job earlier if the model fails structured schema constraints.

### `chat.retry_delay_ms`
- **Role:** Wait interval (in milliseconds) before retrying a call to the chat LLM.
- **Default:** `500`.

### `chat.extra_body`
- **Role:** JSON object merged into the top-level JSON fields of `/v1/chat/completions`. For example, `{"temperature": 0.25}`; nested objects are also accepted.
- **Validated sampling settings (lab):** Thinking on, temperature 0.3, top_k 20, top_p 0.9. Example:
  ```json
  {"temperature": 0.3, "top_k": 20, "top_p": 0.9, "chat_template_kwargs": {"enable_thinking": true}}
  ```
- **Default:** empty object (`{}`).
- **Validation:** Cannot overwrite `model`, `input`, `messages`, or `response_format`.

### `chat.paths`
- **Role:** Request paths for APIs that keep the OpenAI-compatible contract at another address, such as corporate gateways or Azure OpenAI. Keys: `chat` and `models`. A value starting with `/` is appended to `chat.base_url`; an `http://` or `https://` URL is used as is; `{model}` is replaced by `chat.model`. An empty `models` path turns **Check connection** off, for gateways that do not list models. A missing key keeps the default (`/v1/chat/completions`, `/v1/models`).
- **Example:** `{"chat": "/openai/deployments/{model}/chat/completions?api-version=2024-10-21", "models": ""}`
- **Default:** empty object (`{}`).
- **Validation:** Only `chat` and `models`; `chat` cannot be empty; each path starts with `/`, `http://` or `https://` and has no spaces.

### `chat.headers`
- **Role:** Extra HTTP headers sent with every request to this endpoint. `{api_key}` in a value is replaced by `chat.api_key`; when a header uses it, or when `Authorization` is set here, the default `Authorization: Bearer` header is not sent. Keep secrets in `chat.api_key` and reference them with `{api_key}`: header values are shown in the UI.
- **Example:** `{"api-key": "{api_key}"}`
- **Default:** empty object (`{}`).
- **Validation:** Header names are HTTP tokens; values cannot contain line breaks.

### `chat.response_format`
- **Role:** How the gateway requests structured output from the chat server. With `"json_schema"`, each chain or extraction call sends `response_format: {"type":"json_schema","json_schema":{"name":...,"strict":true,"schema":...}}` and llama.cpp converts the schema into a grammar, restricting generation to the exact structure. With `"json_object"`, only syntactically valid JSON is guaranteed, and structure relies on prompt and validator.
- **Default:** `"json_schema"`.
- **Effect of `json_schema`:** Eliminates responses with the wrong shape that previously consumed retry attempts.
- **When to use `"json_object"`:** Servers lacking grammar/schema support. If the server returns HTTP 400/422 mentioning `response_format`, schema, or grammar, the gateway automatically falls back to `json_object` until the daemon restarts; setting `"json_object"` avoids the first rejected request.
- **Validation:** Must be `"json_schema"` or `"json_object"`. Only exists in `chat`.

---

## 5. `capture`

Configures reading, sanitization, and filtering of session transcripts.

### `capture.claude_code_path`
- **Role:** Data directory and session history path for Claude Code.
- **Default:** `"~/.claude"`.

### `capture.codex_path`
- **Role:** Data directory path for Codex.
- **Default:** `"~/.codex"`.

### `capture.opencode_path`
- **Role:** Data directory path for OpenCode.
- **Default:** `"~/.local/share/opencode"`.

### `capture.antigravity_path`
- **Role:** Data directory path for Antigravity CLI.
- **Default:** `"~/.gemini"`.

### `capture.ignore_paths`
- **Role:** List of project paths or glob patterns whose sessions should be ignored in capture (in addition to `.menvaneignore` files).
- **Default:** `[]` (empty).
- **Effect:** Sessions of matching folders are not captured, so nothing from them reaches the store.

### `capture.redact_patterns`
- **Role:** Regular expressions applied to message content to replace sensitive data with `[REDACTED]`.
- **Default:** Detection patterns for API keys, passwords, tokens (`api_key`, `token`, `password`, `secret`), and `sk-...` tokens.
- **Validation:** All strings must be valid regexes.

### `capture.max_tool_output_chars`
- **Role:** Maximum character limit preserved in tool outputs (bash commands, file reads). Excess characters are truncated during capture.
- **Default:** `16000` characters.
- **Effect of increasing:** Preserves more diagnostic and log details in raw turns.
- **Effect of decreasing:** Saves SQLite space and reduces turn payload sent to extraction.
- **Validation:** Must be greater than 0.

### `capture.ignored_codex_subagent_kinds`
- **Role:** Codex-specific subagent kinds discarded from session capture.
- **Default:** `["guardian"]`.
- **Validation:** Must not contain empty strings.

### `capture.ignored_user_input_prefixes`
- **Role:** Message prefixes that **were not typed by the user**: synthetic harness injections and inter-agent coordination messages. If text (after trimming whitespace and newlines) begins with any prefix in this list, the message is ignored in three places: (1) delivery by prompt skips embedding, injection, and delivery logging; (2) capture does not record the event as user input nor open a turn; (3) history import applies the same filter. Additionally, initial subagent prompts (written by parent agents) are never recorded as user input in Claude Code, Codex, or OpenCode readers; subagent tools, outputs, and responses remain linked to the parent turn.
- **Default:** `["# AGENTS.md instructions", "<recommended_plugins>", "[Subagent hand-back]", "<agent-message", "<task-notification>", "[SYSTEM NOTIFICATION", "<cross-session-message"]`.
- **Effect of adding prefixes:** Ignores more types of automated messages.
- **Effect of removing prefixes:** Treats those messages as user requests (embedding, injection, turn creation).
- **Validation:** Must not contain empty strings.

### `capture.injection_markers`
- **Role:** Tag pairs delimiting blocks injected by Menvane (the session index and the related episodes), removed before the event is stored so injected episodes are not re-ingested as new knowledge (*feedback loop*).
- **Default:** the pairs `<menvane-episodes>` / `</menvane-episodes>` and `<menvane-related-episodes>` / `</menvane-related-episodes>`.
- **Validation:** Must contain non-empty open/close tag pairs (even length).

### `capture.harness_markers`
- **Role:** Tag pairs delimiting internal harness metadata and evaluation environment context (e.g. `<ADDITIONAL_METADATA>`, `<INSTRUCTIONS>`, `<environment_context>`), stripped before logging.
- **Default:** Default pairs covering common evaluation tags.
- **Validation:** Must contain non-empty open/close tag pairs (even length).

### `capture.standalone_markers`
- **Role:** Standalone literal markers to remove from captured text.
- **Default:** `["[MENVANE]"]`.
- **Validation:** Must not contain empty strings.

---

## 6. `capture.types`

Booleans enabling or disabling selective event type capture in transcripts:

### `capture.types.user_input`
- **Role:** Captures prompts typed by the developer.
- **Default:** `true`.

### `capture.types.reasoning`
- **Role:** Captures model internal thinking / reasoning blocks.
- **Default:** `true`.

### `capture.types.response`
- **Role:** Captures text responses output by the agent.
- **Default:** `true`.

### `capture.types.tool_call`
- **Role:** Captures tool invocations (executed commands, read files).
- **Default:** `true`.

### `capture.types.tool_output`
- **Role:** Captures outputs returned by executed tools.
- **Default:** `true`.

### `capture.types.compaction`
- **Role:** Captures context compaction events triggered by the agent.
- **Default:** `true`.

### `capture.types.subagent_start`
- **Role:** Captures initialization of spawned subagents.
- **Default:** `true`.

### `capture.types.session_end`
- **Role:** Captures session termination events.
- **Default:** `true`.

---

## 7. `turns`

Rules for segmenting and grouping transcripts into turns.

### `turns.inactivity_secs`
- **Role:** Inactivity timeout (in seconds) without new events in the session to consider the turn completed.
- **Default:** `1800` (30 minutes).
- **Effect of increasing:** Groups actions separated by longer pauses into the same turn.
- **Effect of decreasing:** Closes turns faster after brief work interruptions.
- **Validation:** Must be greater than 0.

---

## 8. `pipeline`

Configuration of the persistent asynchronous queue processing turns through extraction.

### `pipeline.enabled`
- **Role:** Turns the whole background pipeline on or off: chaining, extraction and indexing.
- **Default:** `true`.
- **When `false`:** The daemon still captures events, segments turns, serves the UI and delivers the session index, but no episode is created or changed. Turns keep being queued and are processed once the pipeline is enabled again.

### `pipeline.concurrency`
- **Role:** Number of concurrent worker threads processing episode extraction.
- **Default:** `2`.
- **Effect of increasing:** Increases extraction throughput if the chat model supports concurrency.
- **Effect of decreasing:** Decreases load on the model server.
- **Validation:** Must be between 1 and 128: each unit is one worker thread.

### `pipeline.import_priority`
- **Role:** Scheduling priority weight assigned to turns originating from historical imports.
- **Default:** `1`.
- **Effect:** Keeps background processing steady without aggressively competing with recent turns.

### `pipeline.live_priority`
- **Role:** Priority weight assigned to turns captured live during developer activity.
- **Default:** `2`.
- **Effect:** Ensures newly completed turns jump ahead of the historical import queue.

### `pipeline.poll_interval_ms`
- **Role:** Polling interval (in milliseconds) at which queue workers check SQLite for new available jobs.
- **Default:** `1000` (1 second).
- **Effect of increasing:** Reduces idle queries to the database.
- **Effect of decreasing:** Starts new jobs more promptly.
- **Validation:** Must be greater than 0.

### `pipeline.retry_interval_ms`
- **Role:** Wait time (in milliseconds) before retrying a failed job (e.g. transient gateway downtime).
- **Default:** `30000` (30 seconds).
- **Effect of increasing:** Avoids overloading unstable model endpoints.
- **Effect of decreasing:** Retries failed jobs more quickly.
- **Validation:** Must be greater than 0.

### `pipeline.max_attempts`
- **Role:** Number of **content** failures (invalid episode, invalid model JSON) tolerated per turn before moving to `review` state and stopping re-processing. Infrastructure failures (gateway unavailable, HTTP 4xx/5xx, timeout, unloaded model) only pause the job and do **not** count towards attempts.
- **Default:** `5`.
- **Effect of increasing:** More automatic attempts before requiring human review.
- **Effect of decreasing:** Routes to Review screen earlier ("Processing failure" type).
- **Validation:** Must be greater than 0.

### `pipeline.max_infra_attempts`
- **Role:** Limit of **turn-specific infrastructure** failures before moving to `review`. On infrastructure failure (HTTP 4xx/5xx, timeout, connection), the system performs an inference-free health check (`GET /v1/models`) on the failed role. If the server is unreachable or the model is not listed/loaded, the failure is **global**: the job pauses and does **not** count (long server downtime never sends jobs to review). If the server is healthy and the job still failed, the failure is **turn-specific** and increments the counter. Local gateway queue timeouts never count. The counter resets when the job advances successfully or on manual retry in Review.
- **Default:** `12` (with a 5-minute interval, roughly 1 hour of retries; with the default 30-second `pipeline.retry_interval_ms`, roughly 6 minutes).
- **Effect of increasing:** Tolerates a problematic turn longer while it occupies the model server.
- **Effect of decreasing:** Routes problematic turns crashing a healthy server to Review earlier.
- **Validation:** Must be greater than 0.

### `pipeline.job_preview_events`
- **Role:** How many events (initial events of the turn, plus first user prompt) the Review screen displays in the summary of a "Processing failure" case.
- **Default:** `6`.
- **Validation:** Must be greater than 0.

### `pipeline.job_preview_chars`
- **Role:** Maximum characters per excerpt (user prompt or event) shown in "Processing failure" summaries.
- **Default:** `240`.
- **Validation:** Must be greater than 0.

---

## 9. `extraction`

The chain judge (prompt `chain`, see [prompts.md](prompts.md)) runs once for each closed turn after the first in a session. A chain produces one episode, stored on its first turn.

Rules for transforming turns into structured front-matter episodes via LLM, containing `title`, `objective`, `summary`, and `body`.

### `extraction.enabled`
- **Role:** Turns episode extraction workers on or off.
- **Default:** `true`.
- **When `false`:** Extracted episodes are not generated; turns remain queued until extraction is re-enabled.

### `extraction.max_input_chars`
- **Role:** Safety ceiling on the characters sent to the extraction LLM for one episode. Nothing is dropped to fit: every user request, command, output and reply goes in, in order. Only a command or tool output longer than 1,500 characters is clipped, keeping its first and last 700 characters with a marker that states how many characters were omitted. When the input still exceeds the ceiling, the extraction fails (and the turn goes to review after the usual attempts) instead of being cut silently.
- **Default:** `800000`.
- **Effect of increasing:** Lets longer sessions through; set it from the context window of the extraction model.
- **Effect of decreasing:** Fails long sessions earlier and saves tokens.
- **Validation:** Must be greater than 0.

### `extraction.language`
- **Role:** Language of the episode title, objective, summary and body. The extraction prompt states it through the `{language}` placeholder. Code, identifiers, paths, commands and error strings are kept verbatim.
- **Default:** `en`.
- **Values:** `en` (English), `pt-BR` (Brazilian Portuguese), `es` (Spanish), `fr` (French), `de` (German), `it` (Italian).
- **Effect of changing:** Applies to the next extractions; episodes already generated keep their language. A customized extraction prompt without `{language}` is used as written.
- **Validation:** Must be one of the values above.


---

## 10. `recall`

Configuration of episode recall, shared by per-prompt injection and search. Each episode is ranked by two lists: the best cosine between the query and its objective or section vectors, and BM25 over its title, objective, summary and body. Both lists are fused by reciprocal rank fusion, then a same-project and a same-host boost are added. BM25 column weights (title 3, objective 2, summary 2, body 1) and the stopwords are fixed in the code.

### `recall.candidates`
- **Role:** How many of the top episodes of each list are candidates for the fusion.
- **Default:** `50`.
- **Effect of increasing:** More chances to find an episode that matches by only one of the two signals.
- **Effect of decreasing:** Fewer candidates to rank; faster queries.
- **Validation:** Must be greater than 0.

### `recall.rrf_k`
- **Role:** Constant `k` of reciprocal rank fusion: each list contributes `1 / (k + position)`.
- **Default:** `60`.
- **Effect of increasing:** Smaller difference between the first positions and the later ones.
- **Validation:** Must be greater than 0.

### `recall.project_boost`
- **Role:** Added to the score of an episode of the same project as the prompt. It breaks ties; it never filters, so an episode of another project with a much better match still wins. Only repository and marker keys earn it; episodes of folders without a project never do.
- **Default:** `0.01`.
- **Validation:** Must be zero or positive.

### `recall.host_boost`
- **Role:** Added to the score of an episode recorded on the same machine as the prompt.
- **Default:** `0.01`.
- **Validation:** Must be zero or positive.

### `recall.section_max_chars`
- **Role:** Characters of each body section that are embedded as one vector. Applies to episodes indexed after the change.
- **Default:** `2000`.
- **Validation:** Must be greater than 0.

### `recall.query_max_chars`
- **Role:** Characters of the prompt (or of the search query) used for the query. The rest is ignored.
- **Default:** `2000`.
- **Validation:** Must be greater than 0.

---

## 11. `delivery`

Configuration for episode delivery: the index at the start of each session, and the episodes related to each prompt.

### `delivery.token_budget`
- **Role:** Maximum token budget reserved for the injected episode index.
- **Default:** `4000`.
- **Effect of increasing:** Allows including more episodes in the index.
- **Effect of decreasing:** Strictly bounds space to avoid cluttering the prompt. When exceeded, entries that do not fit are dropped whole; an entry is never cut in half.
- **Validation:** Must be greater than 0.

### `delivery.timeout_ms`
- **Role:** Timeout (in milliseconds) for computing the query embedding in episode searches and in per-prompt recall. If the embedding does not arrive in time, nothing is injected for that prompt.
- **Default:** `1500` (1.5 seconds).
- **Validation:** Must be greater than 0.

### `delivery.episode_index_limit`
- **Role:** Maximum number of episodes listed in the session start index: the project's episodes or, without a project, those of the same host and folder.
- **Default:** `10`.
- **Validation:** Must be greater than 0.

### `delivery.token_chars`
- **Role:** Approximate character-to-token ratio for text budget budgeting.
- **Default:** `4`.
- **Validation:** Must be greater than 0.

### `delivery.related_threshold`
- **Role:** Minimum cosine between a prompt and the objective or a section of an episode for that episode to be injected with the prompt. Only this similarity gates injection; the term match does not.
- **Default:** `0.81`.
- **Effect of increasing:** Injects fewer episodes, with higher precision.
- **Effect of decreasing:** Injects more episodes, with more noise.
- **Validation:** Between 0 and 1.

### `delivery.related_enabled`
- **Role:** Turns the per-prompt injection of related episodes on or off. Off, a prompt is not embedded, nothing is injected and nothing is logged in Atividade. The session start index does not depend on it.
- **Default:** `true`.

### `delivery.related_limit`
- **Role:** Maximum number of episodes injected with each prompt, the highest recall scores first. An episode already delivered to the session (by the session index or an earlier prompt) is not injected again.
- **Default:** `3`.
- **Validation:** Must be greater than 0.

---

## 12. `search`

Configuration for on-demand search via MCP and CLI.

### `search.result_limit`
- **Role:** Default maximum number of items returned in episode searches.
- **Default:** `10`.
- **Effect of increasing:** Returns more complete lists.
- **Effect of decreasing:** More concise tool responses in MCP calls.
- **Validation:** Must be greater than 0.

---

## 13. `ui`

Settings for the local web server.

### `ui.port`
- **Role:** TCP port where the UI web server listens on `127.0.0.1`.
- **Default:** `7710`.
- **Effect of changing:** Allows running on an alternate port if 7710 is in use. A value of `0` disables the UI in the daemon (decided at startup). A change made while the daemon runs moves the listener to the new port.

For a local llama.cpp server, nested chat parameters pass through unchanged, for example:

```toml
[chat]
extra_body = { chat_template_kwargs = { enable_thinking = false } }
```

A fresh configuration defaults to `pipeline.concurrency = 2` and `chat.concurrency = 2`.

---

## 14. Metrics & Diagnostics

Menvane records telemetry for all LLM calls in the SQLite database (`llm_calls` table) across stages (`extract`, `chain`).

### CLI: `menvane metrics`

Inspect LLM call latency, token throughput, and success/failure statistics:

```bash
menvane metrics [--since <duration>] [--stage <stage>] [--json]
```

- `--since <duration>`: Filter calls recorded within the given duration (e.g. `24h`, `30m`, `3600s`).
- `--stage <stage>`: Filter calls by pipeline stage (`extract`, `chain`).
- `--json`: Output raw JSON metrics report.

Per-stage reported metrics:
- Number of calls and failures (`ok = 0`).
- Wall-clock response latency: mean, p50, p95, and max (ms).
- Mean prefill and decode speeds (tokens/sec).
- Mean prompt and completion tokens.
- For `extract`: average seconds per episode and input characters per second.

### REST API: `GET /api/v1/metrics`

Read-only endpoint returning the aggregated metrics report as JSON:

```http
GET /api/v1/metrics?since=24h&stage=extract
```

