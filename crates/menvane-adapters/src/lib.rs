//! Agent adapters for hook events, replies, and installation.

mod antigravity;
mod claude_code;
mod codex;
mod config;
pub mod history;
pub mod identity;
mod opencode;

use anyhow::Result;
use menvane_core::{AgentEvent, HookReply};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub use antigravity::Antigravity;
pub use claude_code::ClaudeCode;
pub use codex::Codex;
pub use opencode::Opencode;

pub const DEFAULT_MCP_URL: &str = "http://127.0.0.1:7710/mcp";

#[derive(Clone, Debug)]
pub struct ConnectCtx {
    pub bin: PathBuf,
    pub socket: PathBuf,
    pub mcp_url: String,
}

#[derive(Debug)]
pub struct ConnectReport {
    pub path: PathBuf,
    pub backup: Option<PathBuf>,
    pub notes: Option<String>,
}

pub trait Adapter: Send + Sync {
    fn name(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn parse(&self, event: &str, payload: &Value) -> Result<Option<AgentEvent>>;
    fn render(&self, event: &str, reply: &HookReply) -> String;
    fn detect(&self) -> bool;
    fn config_path(&self) -> PathBuf;
    fn is_connected(&self) -> Result<bool>;
    fn mcp_connected(&self) -> Result<bool> {
        Ok(false)
    }
    fn connect(&self, ctx: &ConnectCtx, force: bool) -> Result<ConnectReport>;
    fn disconnect(&self) -> Result<bool>;
    fn history(
        &self,
        _opts: &history::ScanOpts,
        _progress: &mut dyn FnMut(usize, usize),
    ) -> Result<Option<history::AgentHistory>> {
        Ok(None)
    }
}

pub fn all() -> Vec<Box<dyn Adapter>> {
    vec![
        Box::new(Antigravity::from_env()),
        Box::new(ClaudeCode::from_env()),
        Box::new(Codex::from_env()),
        Box::new(Opencode::from_env()),
    ]
}

pub fn all_with_url(mcp_url: &str) -> Vec<Box<dyn Adapter>> {
    vec![
        Box::new(Antigravity::from_env().with_mcp_url(mcp_url)),
        Box::new(ClaudeCode::from_env().with_mcp_url(mcp_url)),
        Box::new(Codex::from_env().with_mcp_url(mcp_url)),
        Box::new(Opencode::from_env().with_mcp_url(mcp_url)),
    ]
}

pub fn by_name(name: &str) -> Option<Box<dyn Adapter>> {
    let n = name.trim().to_lowercase();
    all().into_iter().find(|a| {
        a.name() == n
            || match n.as_str() {
                "claude" => a.name() == "claude-code",
                "open-code" => a.name() == "opencode",
                _ => false,
            }
    })
}

pub fn by_name_with_url(name: &str, mcp_url: &str) -> Option<Box<dyn Adapter>> {
    let n = name.trim().to_lowercase();
    all_with_url(mcp_url).into_iter().find(|a| {
        a.name() == n
            || match n.as_str() {
                "claude" => a.name() == "claude-code",
                "open-code" => a.name() == "opencode",
                _ => false,
            }
    })
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn hook_command(bin: &Path, agent: &str, event: &str) -> String {
    let b = bin.display().to_string().replace('\'', r"'\''");
    format!("'{b}' hook {agent} {event}")
}

pub(crate) fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}
pub mod transcript;
