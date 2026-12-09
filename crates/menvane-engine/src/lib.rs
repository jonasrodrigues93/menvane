//! Deterministic transformations over the event log.
#![allow(clippy::type_complexity)]
pub mod turns;
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}
pub mod delivery;
pub mod frontmatter;
pub mod pipeline;
pub mod recall;
pub mod schemas;
