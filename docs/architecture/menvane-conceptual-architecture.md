# Menvane — Conceptual Architecture

*Conceptual model of the local episode system.*

---

## 1. Premise

Menvane is a **local episode system for developers**, not a chat log. It keeps what coding agents did in your machine, containers, services, and local workflows, so the next session can start from that context.

An episode is the **record of an operational task in your environment and workflow**, never a description of a codebase.

---

## 2. Context

Each event arrives with three identities, resolved on the machine where the agent runs, so the same model works when Menvane serves several environments:

- **Host:** the machine the events come from. It separates what is specific to an environment, such as paths, ports and services.
- **Folder:** the directory the session was opened in, inside that host.
- **Project:** a git repository, or a folder marked with a `.menvane.toml` that has a `[project]` table with an `id`. The nearest one going up from the folder wins. Its key depends on neither path nor machine, so the same repository in another folder, machine or worktree is the same project.

Outside any project, the folder and host scope the episodes.

---

## 3. Data Layers and Processes

The architecture defines **two data layers** and **five processes**, plus delivery:

```text
 coding agents ──▶ 1. CAPTURE ──▶ 2. SEGMENT ──▶ 3. CHAIN ──▶ 4. EXTRACT ──▶ 5. INDEX
                                                                               │
                  TURNS (raw) ◀──────────────────────────────────────────────┘ │
                  EPISODES (summary, objective, sections, full text) ◀────────┘
                                                                               │
                  6. DELIVERY and SEARCH ◀────────────────────────────────────┘
```

### 3.1 Data Layers

| Layer | Definition | Purpose | Agent Exposure |
|---|---|---|---|
| **A. Turn** | Normalized transcription delimited from a user prompt to the next prompt, session termination, or inactivity. | Empirical interaction record | On-demand search (MCP / CLI) |
| **B. Episode** | Structured distillation from a closed continuation chain (title, objective, summary, body), indexed by its objective, its sections and its full text. | Bridge between raw turns and recall | Session start index, per-prompt injection, search (MCP / CLI) |

### 3.2 Processes

1. **Capture:** Ingests native agent events, strips injection markers, redacts secrets, and logs events idempotently to SQLite.
2. **Turn Segmentation:** Deterministically cuts event streams into turns starting at root user prompts.
3. **Continuation Chaining:** Evaluates whether sequential turns in a session continue one developer task ([`prompts/chain.md`](../../prompts/chain.md)).
4. **Episode Extraction:** Distills closed chains into a structured episode ([`prompts/extraction.md`](../../prompts/extraction.md)).
5. **Indexing:** Stores the episode's objective and section vectors and its full text, so it can be found by meaning and by exact terms.
6. **Delivery:** Presents the index of the context's episodes at session start, offers the episodes that match each prompt when they are clearly relevant, and lets agents search and open episodes on demand. Every delivery is recorded, so the activity page shows what was offered and what the agent opened.

---
