use crate::live::{self, LiveConfig};
use crate::paths::Paths;
use crate::protocol::{self, Request, Response};
use anyhow::{Context, Result};
use menvane_core::AgentEvent;
use menvane_gateway::Gateway;
use serde_json::json;
use std::os::unix::net::UnixListener;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub fn run(paths: &Paths, live: Arc<LiveConfig>) -> Result<()> {
    let config = live.current().config.clone();
    std::fs::create_dir_all(&paths.state_dir)?;
    let socket = paths.socket();
    if socket.exists() {
        if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            anyhow::bail!("daemon já está em execução");
        }
        std::fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket).with_context(|| format!("abrindo {}", socket.display()))?;
    let _guard = SocketGuard(socket);
    let gateway =
        Arc::new(Gateway::new(config.embeddings.clone(), config.chat.clone(), config.embedding_prefixes.clone())?);
    eprintln!(
        "menvane: chat response_format = {}",
        config.chat.response_format.as_deref().unwrap_or(menvane_gateway::RESPONSE_FORMAT_SCHEMA)
    );
    let stages = Arc::new(crate::stages::Stages::from_config(&config));
    let _ui_handle = if config.ui.port != 0 {
        Some(crate::web::start_live(paths.clone(), live.clone(), Some(gateway.clone()), Some(stages.clone()), true)?)
    } else {
        None
    };
    let stop = Arc::new(AtomicBool::new(false));
    let applier = live::spawn_applier(live.clone(), Some(gateway.clone()), Some(stages.clone()), stop.clone());
    let (notify_tx, notify_rx) = std::sync::mpsc::channel::<AgentEvent>();
    let capture_paths = paths.clone();
    let capture_live = live.clone();
    let capture_stages = stages.clone();
    let worker = std::thread::spawn(move || {
        let mut reader = menvane_adapters::transcript::LiveReader::default();
        if let Ok(store) = crate::capture::open_store(&capture_paths) {
            if let Ok((files, opencode_time)) = store.load_live_cursors() {
                reader.load_cursors(files, opencode_time);
            }
        }
        while let Ok(event) = notify_rx.recv() {
            // Antigravity transcripts often name no directory; its hooks always carry the workspace.
            if event.agent() == "antigravity"
                && let Some(cwd) = event.cwd().filter(|cwd| !cwd.is_empty())
                && let Ok(store) = crate::capture::open_store(&capture_paths)
            {
                let _ = store.set_session_workspace(event.agent(), event.session_id(), cwd);
            }
            if !capture_stages.is_effective_enabled(crate::stages::StageId::Capture) {
                continue;
            }
            let _guard = capture_stages.capture.enter(Some(event.session_id().to_string()));
            let session_id = event.session_id();
            let loaded = capture_live.current();
            let _ = crate::capture::live_with_session(
                &capture_paths,
                &loaded.config,
                &[event.agent()],
                Some(session_id),
                &mut reader,
            );
            if let AgentEvent::SessionEnd { agent, session_id } = event {
                let _ = crate::capture::session_end(&capture_paths, &loaded.config, &agent, &session_id);
            }
            capture_stages.capture.record_finished(menvane_engine::now_ms());
        }
    });
    let pipeline_workers =
        crate::pipeline::start(paths.clone(), live.clone(), stop.clone(), gateway.clone(), stages.clone())?;
    for incoming in listener.incoming() {
        let stream = incoming?;
        let paths = (*paths).clone();
        let live = live.clone();
        let gateway = gateway.clone();
        let notify_tx = notify_tx.clone();
        let result = (|| -> Result<bool> {
            let line = protocol::read_line(&stream)?;
            let request: Request = serde_json::from_str(&line)?;
            let stop = matches!(request, Request::Shutdown);
            if stop {
                protocol::write_json(&stream, &Response::ok())?;
                return Ok(true);
            }
            let response_stream = stream.try_clone()?;
            std::thread::spawn(move || {
                let response = match request {
                    Request::Status => Response::data(json!({"running": true, "phase": 8})),
                    Request::Event { event } => {
                        let inject = if event.wants_injection() {
                            crate::delivery::inject(&paths, &live.current(), &gateway, &event).ok().flatten()
                        } else {
                            None
                        };
                        let _ = notify_tx.send(event);
                        Response { ok: true, inject, ..Response::default() }
                    }
                    request @ (Request::Search { .. } | Request::GetEpisode { .. } | Request::OpenTurn { .. }) => {
                        match crate::search::run(&paths, &live.current().config, &gateway, &request) {
                            Ok(value) => Response::data(value),
                            Err(error) => Response::error(error),
                        }
                    }
                    Request::Shutdown => unreachable!(),
                };
                let _ = protocol::write_json(&response_stream, &response);
            });
            Ok(false)
        })();
        match result {
            Ok(true) => break,
            Ok(false) => {}
            Err(error) => {
                let _ = protocol::write_json(&stream, &Response::error(error));
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
    for handle in pipeline_workers {
        let _ = handle.join();
    }
    let _ = applier.join();
    drop(notify_tx);
    let _ = worker.join();
    Ok(())
}

struct SocketGuard(std::path::PathBuf);
impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
