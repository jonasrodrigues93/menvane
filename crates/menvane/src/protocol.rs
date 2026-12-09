//! Line-oriented JSON request and response protocol over the daemon socket.

use anyhow::{Context, Result, bail};
use menvane_core::AgentEvent;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

pub const MAX_LINE: usize = 32 << 20;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Event { event: AgentEvent },
    Status,
    Search { kind: String, query: String, limit: Option<usize> },
    GetEpisode { id: String },
    OpenTurn { id: String, start: Option<usize>, count: Option<usize> },
    Shutdown,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn ok() -> Self {
        Self { ok: true, ..Default::default() }
    }

    pub fn data(v: Value) -> Self {
        Self { ok: true, data: Some(v), ..Default::default() }
    }

    pub fn error(e: impl std::fmt::Display) -> Self {
        Self { ok: false, error: Some(e.to_string()), ..Default::default() }
    }
}

pub fn read_line<R: Read>(r: R) -> Result<String> {
    let mut reader = BufReader::new(r.take(MAX_LINE as u64));
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        bail!("conexão fechada sem dados");
    }
    Ok(line)
}

pub fn write_json<W: Write, T: Serialize>(mut w: W, v: &T) -> Result<()> {
    let mut s = serde_json::to_string(v)?;
    s.push('\n');
    w.write_all(s.as_bytes())?;
    w.flush()?;
    Ok(())
}

pub fn call(socket: &Path, req: &Request, timeout: Option<Duration>) -> Result<Response> {
    let stream =
        UnixStream::connect(socket).with_context(|| format!("daemon não está respondendo em {}", socket.display()))?;
    stream.set_write_timeout(timeout)?;
    stream.set_read_timeout(timeout)?;
    write_json(&stream, req)?;
    let line = read_line(&stream)?;
    Ok(serde_json::from_str(&line)?)
}
