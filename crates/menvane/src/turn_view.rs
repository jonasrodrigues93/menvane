//! View of a turn for the detail screen: pairs `tool_call` and `tool_output` by
//! `tool_call_id` and classifies each tool's result.
//!
//! Transcript readers do not persist the agent's `is_error` flag: the event only contains
//! the output text. Therefore, status comes from a conservative heuristic on that text (see
//! [`tool_status`]).

use menvane_core::{EventKind, TranscriptEvent};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::OnceLock;

/// How many initial lines of output are inspected for errors at the beginning of a line.
const HEAD_LINES: usize = 3;

struct Patterns {
    exit_nonzero: Regex,
    exit_zero: Regex,
    head_error: Regex,
    anywhere: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| Patterns {
        // "Exit code 1" (Claude Code/Bash), "Process exited with code 2", and "exit_code": 1,
        // including escaped quotes (JSON within JSON, as in Codex).
        exit_nonzero: Regex::new(
            r#"(?mi)(^exit code[: ]+[1-9]\d*\b|exited with code[: ]+[1-9]\d*\b|exit_?code\\*"?\s*[:=]\s*-?[1-9]\d*\b)"#,
        )
        .unwrap(),
        exit_zero: Regex::new(r#"(?mi)(^exit code[: ]+0\b|exited with code[: ]+0\b|exit_?code\\*"?\s*[:=]\s*0\b)"#)
            .unwrap(),
        // Only in initial lines: an "error" in the middle of long output is usually content
        // (grep, logs, source code), not a tool failure.
        head_error: Regex::new(
            r"(?i)^\s*(error\b|error\[|fatal\b|failed\b|<tool_use_error>|cargo: error|bash: .*: (command not found|no such file))",
        )
        .unwrap(),
        // Anywhere, but only at the beginning of a line.
        anywhere: Regex::new(r"(?m)^(Traceback \(most recent call last\)|thread '.*' panicked|panic: |FAILED\b)").unwrap(),
    })
}

/// Classifies tool output: `"ok"`, `"error"`, or `"unknown"` (empty output).
///
/// Precedence: (1) explicit exit code (non-zero = error, zero = ok); (2) `Traceback`,
/// `panicked`, `FAILED` at line start; (3) error in initial lines (`Error`,
/// `error[E…]`, `<tool_use_error>`); otherwise, success.
pub fn tool_status(output: &str) -> &'static str {
    if output.trim().is_empty() {
        return "unknown";
    }
    let p = patterns();
    if p.exit_nonzero.is_match(output) {
        return "error";
    }
    if p.exit_zero.is_match(output) {
        return "ok";
    }
    if p.anywhere.is_match(output) {
        return "error";
    }
    if output.lines().filter(|l| !l.trim().is_empty()).take(HEAD_LINES).any(|l| p.head_error.is_match(l)) {
        return "error";
    }
    "ok"
}

/// Tool name: first word of `tool_call` content (`"Bash {...}"`).
pub fn tool_name(content: &str) -> String {
    content.split_whitespace().next().unwrap_or("").to_string()
}

/// Serializes events, adding `tool_name`, `status`, and `output_source_key` to `tool_call`,
/// and `paired` (has corresponding call) to `tool_output`.
pub fn enrich_events(events: &[TranscriptEvent]) -> Vec<Value> {
    let mut outputs: HashMap<&str, &TranscriptEvent> = HashMap::new();
    let mut calls: HashMap<&str, ()> = HashMap::new();
    for e in events {
        let Some(id) = e.tool_call_id.as_deref() else { continue };
        match e.kind {
            EventKind::ToolOutput => {
                outputs.entry(id).or_insert(e);
            }
            EventKind::ToolCall => {
                calls.insert(id, ());
            }
            _ => {}
        }
    }
    events
        .iter()
        .map(|e| {
            let mut v = serde_json::to_value(e).unwrap_or(Value::Null);
            let Some(obj) = v.as_object_mut() else { return v };
            match e.kind {
                EventKind::ToolCall => {
                    let out = e.tool_call_id.as_deref().and_then(|id| outputs.get(id));
                    obj.insert("tool_name".into(), json!(tool_name(&e.content)));
                    obj.insert("status".into(), json!(out.map_or("unknown", |o| tool_status(&o.content))));
                    obj.insert("output_source_key".into(), json!(out.map(|o| o.source_key.as_str())));
                }
                EventKind::ToolOutput => {
                    let paired = e.tool_call_id.as_deref().is_some_and(|id| calls.contains_key(id));
                    obj.insert("paired".into(), json!(paired));
                }
                _ => {}
            }
            v
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_from_exit_codes_and_patterns() {
        assert_eq!(tool_status("Exit code 1\nboom"), "error");
        assert_eq!(tool_status("Exit code 0\nfine"), "ok");
        assert_eq!(tool_status(r#"{\"exit_code\":2,\"out\":\"x\"}"#), "error");
        assert_eq!(tool_status(r#"{\"exit_code\":0}"#), "ok");
        assert_eq!(tool_status("a\nTraceback (most recent call last):\n  x"), "error");
        assert_eq!(tool_status("error[E0432]: unresolved import"), "error");
        assert_eq!(tool_status("<tool_use_error>File not found</tool_use_error>"), "error");
        assert_eq!(tool_status("1\n2\n3\n4\nsome error in the middle"), "ok");
        assert_eq!(tool_status("tudo certo"), "ok");
        assert_eq!(tool_status("  "), "unknown");
    }
}
