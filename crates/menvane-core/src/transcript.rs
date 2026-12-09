use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    UserInput,
    Reasoning,
    Response,
    ToolCall,
    ToolOutput,
    Compaction,
    SubagentStart,
    SessionEnd,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TranscriptEvent {
    pub source_key: String,
    pub agent: String,
    pub session_id: String,
    pub parent_session_id: Option<String>,
    pub project_id: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
    pub cwd: Option<String>,
    pub machine: String,
    pub occurred_at_ms: i64,
    pub kind: EventKind,
    pub content: String,
    pub tool_call_id: Option<String>,
}
