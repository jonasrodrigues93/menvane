//! Short-lived, fail-open hook client for agent events.

use crate::paths::Paths;
use crate::protocol::{self, Request};
use anyhow::{Context, Result};
use menvane_core::HookReply;
use std::io::{Read, Write};
use std::time::Duration;

const MAX_STDIN: u64 = 16 << 20;

pub fn run(paths: &Paths, agent: &str, event: &str) -> i32 {
    let Some(adapter) = menvane_adapters::by_name(agent) else {
        log(paths, &format!("agente desconhecido: {agent}"));
        return 0;
    };
    let reply = match exchange(paths, adapter.as_ref(), event) {
        Ok(r) => r,
        Err(e) => {
            log(paths, &format!("{agent} {event}: {e:#}"));
            HookReply::Nothing
        }
    };
    let out = adapter.render(event, &reply);
    if !out.is_empty() {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(out.as_bytes());
        let _ = stdout.write_all(b"\n");
    }
    0
}

fn exchange(paths: &Paths, adapter: &dyn menvane_adapters::Adapter, event: &str) -> Result<HookReply> {
    let mut input = String::new();
    std::io::stdin().take(MAX_STDIN).read_to_string(&mut input)?;
    let payload: serde_json::Value = serde_json::from_str(&input).context("payload do hook não é JSON")?;
    let Some(ev) = adapter.parse(event, &payload)? else {
        return Ok(HookReply::Nothing);
    };
    let config = crate::config::AppConfig::load(paths)?;
    let timeout_ms =
        if ev.wants_injection() { config.daemon.inject_timeout_ms } else { config.daemon.capture_timeout_ms };
    let timeout = Duration::from_millis(timeout_ms);
    let resp = protocol::call(&paths.socket(), &Request::Event { event: ev }, Some(timeout))?;
    if !resp.ok {
        anyhow::bail!("daemon: {}", resp.error.unwrap_or_default());
    }
    Ok(HookReply::from_option(resp.inject))
}

fn log(paths: &Paths, msg: &str) {
    let path = paths.hook_log();
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
    }
    let _ = std::fs::create_dir_all(&paths.state_dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let ts = menvane_engine::now_ms();
        let _ = writeln!(f, "{ts} {msg}");
    }
}
