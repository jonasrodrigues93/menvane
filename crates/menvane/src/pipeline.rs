use crate::{live::LiveConfig, paths::Paths, stages::StageId};
use anyhow::Result;
use menvane_engine::pipeline::{self, PipelineConfig};
use menvane_gateway::Gateway;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// The extraction prompt with the output language filled in. A customized prompt without the placeholder is
/// used as written.
fn extraction_prompt(prompt: &str, language: &str) -> String {
    prompt.replace("{language}", language)
}

/// One extraction worker. Workers are numbered; those at or above `pipeline.concurrency` retire themselves.
fn extraction_worker(
    index: usize,
    db: std::path::PathBuf,
    live: Arc<LiveConfig>,
    gateway: Arc<Gateway>,
    stop: Arc<AtomicBool>,
    stages: Arc<crate::stages::Stages>,
) {
    while !stop.load(Ordering::Relaxed) {
        let loaded = live.current();
        let config = &loaded.config;
        if index >= config.pipeline.concurrency {
            return;
        }
        let poll = Duration::from_millis(config.pipeline.poll_interval_ms);
        if !stages.is_effective_enabled(StageId::Chain)
            || !stages.is_effective_enabled(StageId::Extract)
            || !stages.is_effective_enabled(StageId::Index)
        {
            std::thread::sleep(poll);
            continue;
        }
        let prompt = |name: &str| loaded.prompt(name).map(str::to_string).unwrap_or_default();
        let extraction = PipelineConfig {
            max_input_chars: config.extraction.max_input_chars,
            prompt: extraction_prompt(&prompt("extraction"), config.extraction.language_name().unwrap_or("English")),
            chain_prompt: prompt("chain"),
            retry_interval_ms: config.pipeline.retry_interval_ms as i64,
            max_attempts: config.pipeline.max_attempts,
            max_infra_attempts: config.pipeline.max_infra_attempts,
            section_max_chars: config.recall.section_max_chars,
        };
        let guard = stages.extract.enter(None);
        let result = pipeline::process_one(
            &db,
            &gateway,
            &extraction,
            config.pipeline.import_priority,
            config.pipeline.live_priority,
        );
        drop(guard);
        match result {
            Ok(true) => {
                let now = menvane_engine::now_ms();
                stages.extract.record_finished(now);
                stages.pipeline.record_finished(now);
            }
            Ok(false) => std::thread::sleep(poll),
            Err(error) => {
                eprintln!("pipeline: {error:#}");
                std::thread::sleep(poll);
            }
        }
    }
}

pub fn start(
    paths: Paths,
    live: Arc<LiveConfig>,
    stop: Arc<AtomicBool>,
    gateway: Arc<Gateway>,
    stages: Arc<crate::stages::Stages>,
) -> Result<Vec<std::thread::JoinHandle<()>>> {
    std::fs::create_dir_all(&paths.data_dir)?;
    menvane_store::set_busy_timeout_ms(live.current().config.daemon.sqlite_busy_timeout_ms);
    let db = paths.db();
    let mut store = crate::capture::open_store(&paths)?;
    store.recover_running()?;
    store.enqueue_turns("import", menvane_engine::now_ms())?;
    store.queue_index_backfill(menvane_engine::now_ms())?;
    let mut handles = Vec::new();
    {
        // Keeps the extraction pool at `pipeline.concurrency`, starting or retiring workers as it changes.
        let (db, live, gateway, stop, stages) =
            (db.clone(), live.clone(), gateway.clone(), stop.clone(), stages.clone());
        handles.push(std::thread::spawn(move || {
            let mut workers: Vec<Option<std::thread::JoinHandle<()>>> = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                let wanted = live.current().config.pipeline.concurrency;
                if workers.len() < wanted {
                    workers.resize_with(wanted, || None);
                }
                for (index, slot) in workers.iter_mut().enumerate() {
                    if slot.as_ref().is_some_and(|handle| handle.is_finished()) {
                        let _ = slot.take().map(|handle| handle.join());
                    }
                    if index < wanted && slot.is_none() {
                        let (db, live, gateway, stop, stages) =
                            (db.clone(), live.clone(), gateway.clone(), stop.clone(), stages.clone());
                        *slot =
                            Some(std::thread::spawn(move || extraction_worker(index, db, live, gateway, stop, stages)));
                    }
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            for handle in workers.into_iter().flatten() {
                let _ = handle.join();
            }
        }));
    }
    Ok(handles)
}
