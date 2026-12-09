# Menvane — Connectors and Agents Guide

This guide details how coding agent integration functions internally within Menvane and provides a step-by-step walkthrough for implementing a connector for a **new agent**.

---

## 1. Integration Overview

Integration with any coding agent fulfills two complementary and decoupled roles:

1. **Execution Hooks (runtime):**
   - **Synchronous Context Hooks:** Invoked when a session starts (Claude Code `SessionStart`) and when a prompt is submitted (`UserPromptSubmit`). They send the event to the Menvane daemon and return the formatted context block: the session index (`<menvane-episodes>`) or the related episodes (`<menvane-related-episodes>`).
   - **Asynchronous Notification Hooks:** Invoked on events such as turn end (`Stop`) and session exit (`SessionEnd`). Notifies the daemon of new activity so incremental reading can trigger.
2. **Native Transcript Readers (live & history):**
   - Transforms agent session files (JSONL, SQLite, or logs) into Menvane's unified event format (`TranscriptEvent`).
   - Operates both incrementally (*live reader* tracking file offsets) and via full history scans (`menvane import`).

---

## 2. The `Adapter` Trait

Each connector implements the [`Adapter`](../crates/menvane-adapters/src/lib.rs) trait in `menvane-adapters`:

```rust
pub trait Adapter: Send + Sync {
    /// Canonical name in CLI and hook commands (e.g. "my-agent").
    fn name(&self) -> &'static str;

    /// Human-readable display name for UI and logs (e.g. "My Agent CLI").
    fn display_name(&self) -> &'static str;

    /// Translates JSON payload received on hook stdin into an `AgentEvent`.
    /// Returns `Ok(None)` if the event is ignored by Menvane.
    fn parse(&self, event: &str, payload: &Value) -> Result<Option<AgentEvent>>;

    /// Formats the text response to write to hook stdout.
    fn render(&self, event: &str, reply: &HookReply) -> String;

    /// Checks if agent executable or directory exists on this machine.
    fn detect(&self) -> bool;

    /// Path to the agent configuration file containing hooks.
    fn config_path(&self) -> PathBuf;

    /// Checks if Menvane is already configured in agent hooks.
    fn is_connected(&self) -> Result<bool>;

    /// Checks if Menvane HTTP MCP server is configured in agent MCP settings.
    fn mcp_connected(&self) -> Result<bool> {
        Ok(false)
    }

    /// Installs hooks and registers HTTP MCP server in agent configuration.
    fn connect(&self, ctx: &ConnectCtx, force: bool) -> Result<ConnectReport>;

    /// Removes Menvane command and MCP server entry, restoring original config.
    fn disconnect(&self) -> Result<bool>;

    /// Scans history for batch import (`menvane import`).
    fn history(
        &self,
        opts: &history::ScanOpts,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<Option<history::AgentHistory>> {
        Ok(None)
    }
}
```

---

## 3. Step-by-Step: Implementing a New Agent

Suppose we want to add an agent called `nexus`.

### Step 1: Create Adapter Module

Create `crates/menvane-adapters/src/nexus.rs`:

```rust
use crate::config::{self, HookSpec};
use crate::{Adapter, ConnectCtx, ConnectReport, home_dir, hook_command, str_field};
use anyhow::Result;
use menvane_core::{AgentEvent, HookReply};
use serde_json::{Value, json};
use std::path::PathBuf;

pub struct Nexus {
    dir: PathBuf,
}

const NAME: &str = "nexus";

impl Nexus {
    pub fn from_env() -> Self {
        let dir = std::env::var_os("NEXUS_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".nexus"));
        Self { dir }
    }
}

impl Adapter for Nexus {
    fn name(&self) -> &'static str {
        NAME
    }

    fn display_name(&self) -> &'static str {
        "Nexus Agent"
    }

    fn detect(&self) -> bool {
        self.dir.exists()
    }

    fn config_path(&self) -> PathBuf {
        self.dir.join("hooks.json")
    }

    fn is_connected(&self) -> Result<bool> {
        Ok(false)
    }

    fn mcp_connected(&self) -> Result<bool> {
        Ok(false)
    }

    fn connect(&self, ctx: &ConnectCtx, force: bool) -> Result<ConnectReport> {
        todo!()
    }

    fn disconnect(&self) -> Result<bool> {
        todo!()
    }

    fn parse(&self, event: &str, payload: &Value) -> Result<Option<AgentEvent>> {
        let session_id = str_field(payload, "session_id").unwrap_or_default();
        let cwd = str_field(payload, "cwd");
        match event {
            "UserPromptSubmit" => {
                let text = str_field(payload, "prompt").unwrap_or_default();
                Ok(Some(AgentEvent::UserPrompt {
                    agent: NAME.into(),
                    session_id,
                    cwd,
                    text,
                }))
            }
            "SessionEnd" => {
                Ok(Some(AgentEvent::SessionEnd {
                    agent: NAME.into(),
                    session_id,
                }))
            }
            _ => Ok(None),
        }
    }

    fn render(&self, event: &str, reply: &HookReply) -> String {
        match reply {
            HookReply::Nothing => String::new(),
            HookReply::Text(text) => {
                json!({ "additional_context": text }).to_string()
            }
        }
    }
}
```

### Step 2: Register Adapter

In `crates/menvane-adapters/src/lib.rs`:

1. Declare module:
   ```rust
   mod nexus;
   pub use nexus::Nexus;
   ```
2. Add to `all()`:
   ```rust
   pub fn all() -> Vec<Box<dyn Adapter>> {
       vec![
           Box::new(Antigravity::from_env()),
           Box::new(ClaudeCode::from_env()),
           Box::new(Codex::from_env()),
           Box::new(Opencode::from_env()),
           Box::new(Nexus::from_env()),
       ]
   }
   ```

### Step 3: Implement Transcript Reader

In `crates/menvane-adapters/src/transcript.rs`:

1. Add agent path to `ReadConfig`:
   ```rust
   pub struct ReadConfig {
       pub nexus_path: PathBuf,
   }
   ```
2. Add parser mapping native messages to canonical [`EventKind`](../crates/menvane-core/src/event.rs) variants:
   - `UserInput`: actual user input;
   - `Reasoning`: internal thinking;
   - `Response`: text shown to the user;
   - `ToolCall`: tool invocation with `tool_call_id`;
   - `ToolOutput`: output paired by the same `tool_call_id`;
   - `Compaction`: context-compaction summary;
   - `SubagentStart`: child agent linked to its parent session;
   - `SessionEnd`: session termination.
3. Connect the parser to `scan_since` (used by `menvane import` for event-time filtering, project filtering, progress, and dry run) and to the incremental `LiveReader`.

### Step 4: Update Configuration & Documentation

1. Add path in `CaptureConfig` (`crates/menvane/src/config.rs`):
   ```rust
   pub nexus_path: String,
   ```
2. Add default value in `Default for CaptureConfig` (e.g. `"~/.nexus"`).
3. Document `capture.nexus_path` in `docs/configuration.md`.

---

## 4. Connector Principles

- **Strict Fail-Open:** Hooks must always exit with code 0 (`exit code 0`), even on errors, missing sockets, or malformed JSON. Agent workflows must never be interrupted.
- **Idempotent Connection:** Running `menvane connect <agent>` repeatedly must not duplicate entries.
- **Preserve Foreign Hooks:** `connect` and `disconnect` must only modify Menvane commands (`hook <agent> <event>`), preserving developer tools, linters, or telemetry.
- **Anti-Echo Isolation:** Injection markers (`<menvane-episodes>` and `<menvane-related-episodes>`) and harness tags must be stripped when reading transcripts.
