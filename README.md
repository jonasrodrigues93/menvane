<div align="center">

# Menvane

**Session episodes for coding agents.**

[English](README.md) · [Português](README.pt-BR.md)

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENCE.md)
[![Rust](https://img.shields.io/badge/built%20with-Rust-orange.svg)](https://www.rust-lang.org/)
[![Local first](https://img.shields.io/badge/local-first-green.svg)](docs/security-and-privacy.md)
[![Agents](https://img.shields.io/badge/agents-Claude%20Code%20%C2%B7%20Codex%20%C2%B7%20OpenCode%20%C2%B7%20Antigravity-lightgrey.svg)](#supported-agents)

</div>

Menvane watches your coding-agent sessions and turns each task into an episode: a title, an objective, a summary and a body. The next session in the same project starts with the episodes that matter, so the port a service listens on, the command that works and the pitfall already solved are not rediscovered.

- **Not a chat log.** It keeps one short episode per task (title, objective, summary and body), not transcripts.
- **Not a search you have to remember to run.** The recent episodes of your project are offered to the agent when a session starts.
- **Not a cloud service.** Everything runs on your machine, and the models are the endpoints you choose.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/episodes_dark.png">
    <img alt="The Menvane episodes view" src="docs/screenshots/episodes_light.png" width="860">
  </picture>
</p>
<p align="center"><em>Episodes learned from real sessions, each with its objective and summary.</em></p>

---

## Install

### Requirements

- **Rust 1.98+** with Cargo (`mise install` picks the pinned toolchain from `mise.toml`).
- An OpenAI-compatible **chat** endpoint (`/v1/chat/completions`) for extraction.
- An OpenAI-compatible **embedding** endpoint (`/v1/embeddings`) for recall; EmbeddingGemma 2 is recommended.

Menvane does not bundle a model. A local runner such as `llama.cpp` keeps everything on your machine; a remote provider works too.

### Embedding model: EmbeddingGemma 2

Menvane is tuned for **EmbeddingGemma 2**. Its default task prefixes (`embedding_prefixes.*`) follow the format that model expects: `task: search result | query: ` for queries and `title: {title} | text: {text}` for documents. With llama.cpp, serve it with embeddings enabled:

```bash
llama-server -m <path-to-embeddinggemma-2.gguf> --embedding --port 8081
```

Then set `embeddings.base_url = http://127.0.0.1:8081` and `embeddings.model = embeddinggemma-2`.

- **Another model?** Adjust or clear the prefixes in Settings to match its format, or recall quality drops.
- **Changing the model later** invalidates the stored vectors; episodes must be indexed again.
- Each request fits the model's 2,048-token slot: Menvane caps the text at 6,000 characters and retries shorter on HTTP 400.

### 1. Build and install

```bash
git clone git@github.com:jonasrodrigues93/menvane.git
cd menvane
scripts/install.sh          # cargo build --release, then installs to ~/.local/bin/menvane
```

Make sure `~/.local/bin` is in your `PATH`.

### 2. Start the daemon and point it at your models

```bash
menvane daemon              # start the local service
menvane ui                  # open http://127.0.0.1:7710/
```

In **Settings**, fill `chat.base_url` / `chat.model` and `embeddings.base_url` / `embeddings.model` (plus `api_key` if the endpoint needs one). Changes apply immediately, no restart. Then check everything:

```bash
menvane doctor              # validates config and reaches both endpoints
```

Configuration lives in the SQLite database under `~/.local/share/menvane/` (or `$MENVANE_HOME`). See [Configuration](docs/configuration.md) for every field.

### 3. Connect your agents

```bash
menvane connect claude-code # or: codex, opencode, antigravity
```

This installs the agent's hooks. Optionally, register the MCP server so agents can search on their own (see [Common commands](#common-commands)).

### 4. Import past sessions (optional)

```bash
menvane import --since 30d --dry-run
menvane import --since 30d
```

Work as usual from here. Menvane captures sessions in the background, and the next session in the same project starts with what was learned.

---

## How it works

```text
agent hooks / transcripts ──▶ capture ──▶ turns ──▶ chain ──▶ extract ──▶ index ──▶ episode
                                                                                       │
                                                     ┌─────────────────────────────────┤
                                                     ▼                                 ▼
                                         session start / prompt              search: CLI, MCP, UI
```

1. **Capture.** Agent hooks notify the daemon, which reads each agent's native transcripts and stores normalized events in a local SQLite database. Secrets are redacted and `.menvaneignore` paths are dropped before anything is stored.
2. **Turns.** Events are grouped into turns: one user request up to the next request, the end of the session or a period of inactivity.
3. **Chain.** A small model call decides whether each new turn continues the previous task, so one task spread across several prompts becomes one unit.
4. **Extract.** When a chain closes, the chat model writes an episode: title, objective, summary and a markdown body. Trivial chains (no tool calls, almost no reply) are skipped.
5. **Index.** The episode's objective and each body section are embedded, and a full-text row is written, so it can be found by meaning and by exact terms (paths, ports, error names).
6. **Deliver.** When a session starts, the agent receives a compact index of the project's recent episodes. When a prompt closely matches a past episode, that episode is offered with the prompt. The agent can open any episode in full or search older ones through the CLI or MCP tools.

Everything is fail-open: if the daemon or a model endpoint is down, the agent continues without the extra context. Details in [Pipeline](docs/pipeline.md) and [Retrieval and delivery](docs/retrieval-and-delivery.md).

---

## See it in action

At the start of a session the agent receives a compact index of recent work in the project. When a prompt closely matches a past episode, that episode is offered alongside the prompt:

```text
<menvane-episodes>
[e-q54zxh] Per-session dedup in menvane delivery (2026-10-19 · menvane)
The session index is delivered once per session, at its start.
</menvane-episodes>
```

The agent can open any entry in full, or search older ones, through the CLI or MCP tools. If the daemon or a model endpoint is down, the agent simply continues without the extra context.

---

## What it does

| Capability | What you get |
|---|---|
| **Session capture** | Agent events are recorded locally from Claude Code, Codex, OpenCode and Antigravity. |
| **Episodes** | Each task becomes an episode with a title, objective, summary and body, so you can see what was done and why. |
| **Session start index** | The most recent episodes of the project are offered to the agent when a session starts, within a budget. |
| **Per-prompt recall** | An episode is offered with a prompt only when its content closely matches the request, so irrelevant context stays out. |
| **Project awareness** | The project is the git repository (clones and worktrees share it) or a folder marked with a `.menvane.toml` file. Folders outside any project keep their episodes for their host and folder. |
| **Episodes in action** | The activity page shows what was offered to each prompt and session, what was left out and why, and which episodes the agent opened. |
| **Search** | Search episodes by meaning and by exact terms, and raw turns, from the CLI, the UI or the MCP server. |
| **Import** | Bring in past sessions by time range, with a dry run, filters and safe stopping. Imports are idempotent. |
| **Web UI** | Browse and review episodes and sessions, watch the pipeline, and edit settings and prompts. |
| **Privacy** | Local only, no telemetry, secrets redacted before storage, `.menvaneignore` to skip paths. |

### Marking a project

A folder can mark a project with a `.menvane.toml` file that has a `[project]` table. `id` is required and `name` is optional. The marker works without git, and the nearest marker or repository going up from the folder decides the project:

```toml
[project]
id = "homelab"
name = "Homelab"
```

### Supported agents

Claude Code · Codex · OpenCode · Antigravity. Remove an agent's hooks any time with `menvane disconnect <agent>`.

---

## Common commands

```bash
menvane status                                   # is the daemon running?
menvane stop                                     # stop it

menvane import --since 7d --dry-run              # preview a recent period
menvane import --since 7d                        # import it
menvane import --all                             # import everything

menvane search episodes "publish image"          # find past work
menvane search turn <turn-id> --start 0 --count 20
```

Use the MCP server so agents can search by themselves (`search_episodes`, `get_episode`, `open_turn`):

```json
{"mcpServers":{"menvane":{"command":"menvane","args":["mcp"]}}}
```

---

## Privacy

- **Local by default.** The daemon, database, socket and web UI stay on your machine; the UI binds only to `127.0.0.1`.
- **No telemetry.** Nothing is sent anywhere except to the model endpoints you configure. With a local model runner, nothing leaves the machine.
- **Secrets are redacted** before anything is stored, and `.menvaneignore` keeps chosen paths out entirely.

Details are in [Security and privacy](docs/security-and-privacy.md). To report a vulnerability, see [SECURITY.md](SECURITY.md).

---

## Documentation

- [Documentation index](docs/README.md)
- [Pipeline](docs/pipeline.md) and [retrieval and delivery](docs/retrieval-and-delivery.md)
- [Configuration](docs/configuration.md), [settings UI](docs/ui-settings.md) and [connectors](docs/connectors-guide.md)
- [Architecture](docs/architecture.md): how it is built, for contributors

## Contributing

Issues and pull requests are welcome. Releases follow [Semantic Versioning](https://semver.org/) and are listed in [CHANGELOG.md](CHANGELOG.md). Please use [Conventional Commits](https://www.conventionalcommits.org/) (see [AGENTS.md](AGENTS.md)) and make sure `cargo fmt --check`, `cargo clippy` and `cargo test` pass.

## License

Distributed under the [MIT license](LICENCE.md).
