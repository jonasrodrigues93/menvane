# UI settings screen

The **Settings** screen allows configuring Menvane directly from the web interface without editing files by hand. Everything is stored in the database and applies on the fly. Its routes follow the pattern `#/settings/<section>`.

---

## 1. Sections

| Section | Route | Content |
|---|---|---|
| **Models** | `#/settings/models` | Embedding and chat endpoints: URLs, model identifiers, API keys, timeout, concurrency, retries, `chat.response_format` (chat only), JSON `extra_body` for each endpoint, the task prefixes `search_result` and `document`, and a **Check connection** button per endpoint. |
| **Agents** | `#/settings/agents` | Connect and disconnect coding agents (hooks and HTTP MCP server registration, with independent status indicators), data directories, captured event types, ignored input prefixes (`capture.ignored_user_input_prefixes`), ignored projects, capture markers, redaction patterns, and the limits for tool output and capture hooks. |
| **Pipeline** | `#/settings/pipeline` | Master switch `pipeline.enabled`, the extraction switch `extraction.enabled` (it covers the chain, extraction and indexing stages), concurrency, poll and retry intervals, priorities, max attempts, `daemon.sqlite_busy_timeout_ms`, and `turns.inactivity_secs`. |
| **Extraction** | `#/settings/extraction` | Max input characters (`extraction.max_input_chars`) and tool output cap (`extraction.tool_output_cap_chars`). |
| **Recall** | `#/settings/recall` | Ordering: candidates per list (`recall.candidates`), RRF constant (`recall.rrf_k`), project and host boosts (`recall.project_boost`, `recall.host_boost`). Text sizes: indexed section size (`recall.section_max_chars`) and query size (`recall.query_max_chars`). |
| **Delivery** | `#/settings/delivery` | Per-prompt injection: on/off switch (`delivery.related_enabled`), threshold and limit (`delivery.related_threshold`, `delivery.related_limit`). Session start index: episode limit (`delivery.episode_index_limit`), token budget (`delivery.token_budget`) and characters per token (`delivery.token_chars`). Timeouts: embedding of the query (`delivery.timeout_ms`), hook wait (`daemon.inject_timeout_ms`), and search result limit (`search.result_limit`). |
| **Prompts** | `#/settings/prompts` | Text editor for the prompts `chain`, `extraction`, `delivery_episodes` and `delivery_related`, with **Restore default** to drop a customization. |
| **Interface** | `#/settings/interface` | Local web server port (`ui.port`). |
| **Import** | `#/settings/import` | History import runner: preview, agent and project filters, time ranges (`--since`), progress indicators, and safe stopping. |

Each control sits on one compact row with its label. Settings whose label is not self-explanatory have an **i** button that opens a tooltip with the explanation on click. A **modified** indicator shows the default value once a setting differs from it, and validation feedback appears under the control. Click **Save** (or press Ctrl+S) to commit changes, or **Discard changes** to reset unsaved inputs.

Every key of the configuration appears on exactly one of these tabs, and every tab key is a configuration key. The settings test checks both directions against the keys that `/api/config` exposes.

---

## 2. Stage switches

The **Pipeline** section provides control over background processing:

- **`pipeline.enabled`:** Master switch for all background processing. Disabling it pauses the background stages while event capture continues.
- **`extraction.enabled`:** Switches the three stages that follow capture together: **Encadeamento** (`chain`), **Extração** (`extract`) and **Indexação** (`index`). Chain and index have no switch of their own.

When a switch is disabled, pending jobs remain queued in SQLite and resume when it is enabled again.

---

## 3. When changes take effect

Every change applies on the fly; there is no restart banner. The running daemon notices a saved change within about 200 ms and updates the values it holds: model endpoints and limits, stage switches, the number of extraction workers, the SQLite timeout and, if `ui.port` changed, the UI listener (the old port stops answering; agents registered with the old MCP URL need `menvane connect` again). Hooks read the stored configuration on every event. Work already in flight finishes with the settings it started with.

---

## 4. Storage and persistence

- **Only differences written:** Only settings that differ from built-in defaults are stored, one row each, in the `settings` table of `events.db`. Unmodified defaults remain unwritten so future default updates apply automatically.
- **Atomic write:** A save is one SQLite transaction that also bumps the configuration revision the daemon watches.
- **Strict validation:** Unsaved inputs are validated against `AppConfig` constraints. Invalid inputs return HTTP 422 with inline field error messages, leaving the stored configuration untouched.
- **Migration:** A `config.toml` from an older installation is imported once and then ignored. Stored settings of keys that no longer exist have no effect and are dropped on the next save.
- **API keys:** Stored in the database (protect `events.db` like any file holding credentials) and write-only; the UI shows only whether a key is configured (`has_key`). Entering an empty value leaves an existing key unchanged; click **Remove key** to clear it.

---

## 5. Settings API

| Endpoint | Method | Role |
|---|---|---|
| `/api/config` | `GET` | Returns effective configuration, defaults, and field metadata (`min`, `max`, `step`, `choices`). |
| `/api/config` | `PUT` | Updates `{section: {field: value}}`; passing `null` restores default. |
| `/api/config/<section>` | `PUT` | Updates fields specific to a single section. |
| `/api/prompts` | `GET` | Lists the prompts with their effective text, bundled default and whether they are customized. |
| `/api/prompts/<name>` | `GET` / `PUT` / `DELETE` | Reads, customizes or (`DELETE`) restores the default of a prompt (`chain`, `extraction`, `delivery_episodes`, `delivery_related`). |
| `/api/models/check` | `POST` | Validates model endpoints using model listing (`/v1/models`) without invoking inference. |

---

## 6. Screenshots

Visual captures of the settings screens are maintained under [`docs/screenshots/`](screenshots/):
- `docs/screenshots/settings_light.png`
- `docs/screenshots/settings_dark.png`
