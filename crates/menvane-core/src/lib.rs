//! Domain types and pure rules.
pub mod event;
pub mod ids;
pub mod time;
pub use event::{
    AgentEvent, DEFAULT_MAX_TOOLS_PER_TURN, DEFAULT_TOOL_ARGS_CHARS, DEFAULT_TOOL_ERROR_CHARS, HookReply,
    ImportedMessage, ToolCall,
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}
pub mod transcript;
pub use transcript::{EventKind, TranscriptEvent};
pub mod turn;
pub use turn::{Turn, TurnEnd};
pub mod episode;
pub use episode::Episode;
