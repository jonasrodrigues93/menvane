use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEnd {
    NextInput,
    SessionEnd,
    Inactivity,
}

impl TurnEnd {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NextInput => "next_input",
            Self::SessionEnd => "session_end",
            Self::Inactivity => "inactivity",
        }
    }
}

/// Reconstructible view of the event log. The ID is the stable source key of the initial user input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub id: String,
    pub agent: String,
    pub session_id: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub machine: String,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub end: TurnEnd,
    pub event_source_keys: Vec<String>,
}
