# Menvane documentation

Menvane captures coding-agent sessions and extracts episodes from them. Episodes are indexed for search, offered to agents at the start of each session, and offered again with a prompt when that prompt closely matches one.

## Documentation Index

| Guide | Contents |
|---|---|
| [Pipeline](pipeline.md) | Capture through episode extraction and indexing, stage switches, storage, and limits. |
| [Retrieval and delivery](retrieval-and-delivery.md) | Project identity, the episode index, recall, session start and per-prompt injection, search, telemetry, and fail-open behavior. |
| [Prompts](prompts.md) | Model prompts and their reply contracts. |
| [Turns and episodes](turns-and-episodes-guide.md) | Session views, episode search, filters, and API. |
| [System architecture](architecture.md) | Components, data flow, and Rust crates. |
| [Conceptual architecture](architecture/menvane-conceptual-architecture.md) and [application architecture](architecture/menvane-application-architecture.md) | Design rationale and implementation boundaries. |
| [Configuration](configuration.md) and [UI Settings](ui-settings.md) | Configuration values, validation, and the Settings screen. |
| [Connectors](connectors-guide.md) | Agent hooks, transcript readers, and adding an adapter. |
| [Security and privacy](security-and-privacy.md) | Local boundaries, filtering, and provenance. |
| [Evaluation](evaluation.md) | How recall quality is measured, and the production telemetry used to calibrate it. |

## Workspace Crates

- [`menvane-core`](../crates/menvane-core): Domain types: `Episode`, `Turn`, `AgentEvent`, `TranscriptEvent`, ID utilities, and time functions.
- [`menvane-store`](../crates/menvane-store): SQLite persistence layer (`events.db`). Manages the relational schema, the section vectors and full-text index of episodes, deliveries, write locks, and job queues.
- [`menvane-gateway`](../crates/menvane-gateway): Unified OpenAI-compatible client for `/v1/embeddings` and `/v1/chat/completions`. Handles task prefixes, the embedding size cap, and retries.
- [`menvane-adapters`](../crates/menvane-adapters): Connectors for Claude Code, Codex, OpenCode, and Antigravity. Hook management, transcript parsing, and the context identity resolver (host, folder and project).
- [`menvane-engine`](../crates/menvane-engine): Turn segmentation, continuation chaining, episode extraction, the episode index, the recall, and the delivery rules.
- [`menvane`](../crates/menvane): CLI binary, daemon orchestrator, stdio and HTTP MCP servers, local HTTP web server, settings, and the activity page.

For building, installation, and first use, start with the [main README](../README.md).
