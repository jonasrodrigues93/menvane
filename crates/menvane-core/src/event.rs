use serde::{Deserialize, Serialize};

/// Normalized event. Every agent is translated to this format by an adapter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentEvent {
    SessionStart {
        agent: String,
        session_id: String,
        cwd: Option<String>,
        /// startup | resume | clear | compact
        source: Option<String>,
    },
    UserPrompt {
        agent: String,
        session_id: String,
        cwd: Option<String>,
        text: String,
    },
    AssistantTurnEnd {
        agent: String,
        session_id: String,
        cwd: Option<String>,
        text: String,
        #[serde(default)]
        tools: Vec<ToolCall>,
    },
    SessionEnd {
        agent: String,
        session_id: String,
    },
}

impl AgentEvent {
    pub fn agent(&self) -> &str {
        match self {
            AgentEvent::SessionStart { agent, .. }
            | AgentEvent::UserPrompt { agent, .. }
            | AgentEvent::AssistantTurnEnd { agent, .. }
            | AgentEvent::SessionEnd { agent, .. } => agent,
        }
    }

    pub fn session_id(&self) -> &str {
        match self {
            AgentEvent::SessionStart { session_id, .. }
            | AgentEvent::UserPrompt { session_id, .. }
            | AgentEvent::AssistantTurnEnd { session_id, .. }
            | AgentEvent::SessionEnd { session_id, .. } => session_id,
        }
    }

    pub fn cwd(&self) -> Option<&str> {
        match self {
            AgentEvent::SessionStart { cwd, .. }
            | AgentEvent::UserPrompt { cwd, .. }
            | AgentEvent::AssistantTurnEnd { cwd, .. } => cwd.as_deref(),
            AgentEvent::SessionEnd { .. } => None,
        }
    }

    /// Only these events expect a synchronous reply with context to inject.
    pub fn wants_injection(&self) -> bool {
        matches!(self, AgentEvent::SessionStart { .. } | AgentEvent::UserPrompt { .. })
    }

    pub fn kind_str(&self) -> &'static str {
        match self {
            AgentEvent::SessionStart { .. } => "session_start",
            AgentEvent::UserPrompt { .. } => "user_prompt",
            AgentEvent::AssistantTurnEnd { .. } => "assistant_turn_end",
            AgentEvent::SessionEnd { .. } => "session_end",
        }
    }
}

pub const DEFAULT_TOOL_ARGS_CHARS: usize = 200;
pub const DEFAULT_TOOL_ERROR_CHARS: usize = 300;
pub const DEFAULT_MAX_TOOLS_PER_TURN: usize = 30;

/// Tool call performed by the assistant during the turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub name: String,
    pub args: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ToolCall {
    pub fn new(name: impl Into<String>, args: impl Into<String>, error: Option<impl Into<String>>) -> Self {
        Self { name: name.into(), args: args.into(), error: error.map(Into::into) }
    }

    /// Truncates arguments and error by specified character limits.
    pub fn truncated(mut self, args_limit: usize, error_limit: usize) -> Self {
        if self.args.chars().count() > args_limit {
            self.args = self.args.chars().take(args_limit).collect();
        }
        if let Some(err) = self.error {
            if err.chars().count() > error_limit {
                self.error = Some(err.chars().take(error_limit).collect());
            } else {
                self.error = Some(err);
            }
        }
        self
    }
}

/// History message from an agent, read by `menvane import`. Turned into an event with
/// original timestamp, but only feeds capture: does not participate in grounding or turns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportedMessage {
    pub agent: String,
    pub session_id: String,
    pub cwd: Option<String>,
    pub role: crate::Role,
    pub text: String,
    /// Unix ms of the original message timestamp.
    pub ts: i64,
    /// Stable origin key (import idempotency).
    pub source_key: String,
    #[serde(default)]
    pub tools: Vec<ToolCall>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HookReply {
    Inject(String),
    Nothing,
}

impl HookReply {
    pub fn from_option(text: Option<String>) -> Self {
        match text {
            Some(t) if !t.trim().is_empty() => HookReply::Inject(t),
            _ => HookReply::Nothing,
        }
    }
}
