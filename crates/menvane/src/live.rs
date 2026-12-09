//! Configuration that follows the database: every saved change reaches running code without a restart.
//!
//! Readers call [`LiveConfig::current`], which re-reads the stored revision at most every few hundred
//! milliseconds. [`spawn_applier`] pushes the parts that live inside long-lived objects (model gateway,
//! stage switches, SQLite timeout) whenever the revision changes.

use crate::paths::Paths;
use crate::settings::{self, Loaded};
use crate::stages::Stages;
use anyhow::Result;
use menvane_gateway::Gateway;
use menvane_store::Store;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const CHECK_EVERY: Duration = Duration::from_millis(200);

pub struct LiveConfig {
    paths: Paths,
    current: RwLock<Arc<Loaded>>,
    /// Kept open so a poll is a single indexed read.
    store: Mutex<Option<Store>>,
    last_check: Mutex<Instant>,
}

impl LiveConfig {
    pub fn new(paths: &Paths) -> Result<Arc<Self>> {
        Ok(Arc::new(Self::with(paths, settings::load(paths)?)))
    }

    /// Starts from an already built configuration (tests, one-shot commands).
    pub fn with(paths: &Paths, loaded: Loaded) -> Self {
        Self {
            paths: paths.clone(),
            current: RwLock::new(Arc::new(loaded)),
            store: Mutex::new(None),
            last_check: Mutex::new(Instant::now()),
        }
    }

    /// The latest configuration, refreshed when the stored revision moved.
    pub fn current(&self) -> Arc<Loaded> {
        {
            let mut last = self.last_check.lock().unwrap_or_else(|e| e.into_inner());
            if last.elapsed() < CHECK_EVERY {
                return self.snapshot();
            }
            *last = Instant::now();
        }
        self.refresh()
    }

    fn snapshot(&self) -> Arc<Loaded> {
        self.current.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Checks the stored revision now. A stored configuration that fails validation is reported and ignored,
    /// so the previous good one keeps running.
    pub fn refresh(&self) -> Arc<Loaded> {
        let known = self.snapshot();
        if !self.paths.db().exists() {
            return known;
        }
        let mut guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = crate::capture::open_store(&self.paths).ok();
        }
        let Some(store) = guard.as_ref() else { return known };
        let rev = match store.config_rev() {
            Ok(rev) => rev,
            Err(_) => {
                *guard = None;
                return known;
            }
        };
        if rev == known.rev {
            return known;
        }
        match store.config_snapshot().map_err(anyhow::Error::from).and_then(|s| Loaded::assemble(&s)) {
            Ok(loaded) => {
                let loaded = Arc::new(loaded);
                *self.current.write().unwrap_or_else(|e| e.into_inner()) = loaded.clone();
                loaded
            }
            Err(error) => {
                eprintln!("menvane: configuração salva ignorada: {error:#}");
                known
            }
        }
    }
}

/// Pushes configuration into long-lived objects whenever it changes. Runs until `stop` is set.
pub fn spawn_applier(
    live: Arc<LiveConfig>,
    gateway: Option<Arc<Gateway>>,
    stages: Option<Arc<Stages>>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut applied = None;
        while !stop.load(Ordering::Relaxed) {
            let loaded = live.refresh();
            if applied != Some(loaded.rev) {
                applied = Some(loaded.rev);
                let config = &loaded.config;
                menvane_store::set_busy_timeout_ms(config.daemon.sqlite_busy_timeout_ms);
                if let Some(gateway) = &gateway
                    && let Err(error) = gateway.reconfigure(
                        config.embeddings.clone(),
                        config.chat.clone(),
                        config.embedding_prefixes.clone(),
                    )
                {
                    eprintln!("menvane: gateway não reconfigurado: {error:#}");
                }
                if let Some(stages) = &stages {
                    stages.update_from_config(config);
                }
            }
            std::thread::sleep(CHECK_EVERY);
        }
    })
}
