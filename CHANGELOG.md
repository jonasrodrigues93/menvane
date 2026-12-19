# Changelog

All notable changes are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/) and the project follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Command outputs sent to episode extraction are capped at 10 lines, preserving the beginning and end with an omission marker.
- Model endpoints accept `paths` and `headers`, for APIs with the OpenAI-compatible contract at another address or with another authentication header (corporate gateways, Azure OpenAI).
- The activity page lists the calls agents make to the MCP tools (`search_episodes`, `get_episode`, `open_turn`), with the client and the `Mcp-Session-Id` when the client sends one.

### Fixed

- OpenCode capture and history import read assistant responses, reasoning, and tool data stored in `session_part`. Run `menvane import --from opencode --all` to recover missing history.
- Antigravity sessions are recorded with their project: the workspace reported by its hooks, or the one in `conversation_summaries.db`, now takes precedence over the directory guessed from the transcript. Run `menvane import --from antigravity --all` to fill the project of turns already stored.
- The activity page's "Só com injeção" filter now runs in the database query, so the 100-entry limit counts only the entries shown instead of hiding most of them.
- Antigravity now receives the session start index: the `SessionStart` hook is registered (run `menvane connect antigravity` again).

### Removed

- The one-time import of `config.toml` and prompt files from installations older than the database. Settings and prompts live only in the database.

## [2.0.0] - 2026-10-24

Menvane now keeps only episodes. This is a breaking change from 0.x.

### Changed

- Sessions become episodes (title, objective, summary and body) and nothing else is stored as long-term memory.
- Every event is resolved to a host, a folder and a project; the project is the git repository or a `.menvane.toml` marker.
- The session start always injects the episodes prompt, with the project's recent episodes or "No episodes.".
- Episodes are found by a hybrid recall of section embeddings and full text, boosted by project and host.
- Settings and prompts live in the database and apply live; the settings screen is compact, with tooltips.
- The activity page replaces "Memória em ação" and shows what was offered to each prompt and session and which episodes the agent opened.

### Added

- Per-prompt recall of related episodes, behind a conservative gate and the `delivery.related_enabled` switch.
- `search_episodes`, `get_episode` and `open_turn` over MCP (stdio and HTTP).

### Removed

- Memory cards, the memory stage and verifier, card delivery, memory tools, and the memory screens and settings.
