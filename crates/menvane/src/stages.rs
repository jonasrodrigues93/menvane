use crate::config::AppConfig;
use serde::{Deserialize, Serialize};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageId {
    Capture,
    Import,
    Chain,
    Extract,
    Index,
}

impl StageId {
    pub const ALL: [StageId; 5] = [StageId::Capture, StageId::Import, StageId::Chain, StageId::Extract, StageId::Index];

    pub fn as_str(&self) -> &'static str {
        match self {
            StageId::Capture => "capture",
            StageId::Import => "import",
            StageId::Chain => "chain",
            StageId::Extract => "extract",
            StageId::Index => "index",
        }
    }
}

pub struct StageState {
    pub id: &'static str,
    enabled: AtomicBool,
    active: AtomicUsize,
    current: Mutex<Option<String>>,
    last_run_ms: AtomicI64,
}

pub struct StageGuard<'a> {
    stage: &'a StageState,
}

impl<'a> Drop for StageGuard<'a> {
    fn drop(&mut self) {
        self.stage.active.fetch_sub(1, Ordering::Relaxed);
        if let Ok(mut cur) = self.stage.current.lock() {
            *cur = None;
        }
    }
}

impl StageState {
    pub fn new(id: &'static str) -> Self {
        Self {
            id,
            enabled: AtomicBool::new(true),
            active: AtomicUsize::new(0),
            current: Mutex::new(None),
            last_run_ms: AtomicI64::new(-1),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, val: bool) {
        self.enabled.store(val, Ordering::Relaxed);
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed) > 0
    }

    pub fn active_count(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }

    pub fn enter(&self, current: Option<String>) -> StageGuard<'_> {
        self.active.fetch_add(1, Ordering::Relaxed);
        if let Some(id) = current {
            if let Ok(mut cur) = self.current.lock() {
                *cur = Some(id);
            }
        }
        StageGuard { stage: self }
    }

    pub fn record_finished(&self, now_ms: i64) {
        self.last_run_ms.store(now_ms, Ordering::Relaxed);
    }

    pub fn last_run_ms(&self) -> Option<i64> {
        let val = self.last_run_ms.load(Ordering::Relaxed);
        if val >= 0 { Some(val) } else { None }
    }

    pub fn current(&self) -> Option<String> {
        self.current.lock().ok().and_then(|c| c.clone())
    }
}

pub struct Stages {
    pub capture: StageState,
    pub import: StageState,
    pub chain: StageState,
    pub extract: StageState,
    pub index: StageState,
    // Master switch is retained for the live configuration API.
    pub pipeline: StageState,
}

impl Stages {
    pub fn new() -> Self {
        Self {
            capture: StageState::new("capture"),
            import: StageState::new("import"),
            chain: StageState::new("chain"),
            extract: StageState::new("extract"),
            index: StageState::new("index"),
            pipeline: StageState::new("pipeline"),
        }
    }

    pub fn from_config(config: &AppConfig) -> Self {
        let stages = Self::new();
        stages.update_from_config(config);
        stages
    }

    pub fn stage(&self, id: StageId) -> &StageState {
        match id {
            StageId::Capture => &self.capture,
            StageId::Import => &self.import,
            StageId::Chain => &self.chain,
            StageId::Extract => &self.extract,
            StageId::Index => &self.index,
        }
    }

    pub fn set_extraction_enabled(&self, val: bool) {
        for stage in [&self.chain, &self.extract, &self.index] {
            stage.set_enabled(val);
        }
    }

    pub fn update_from_config(&self, config: &AppConfig) {
        self.pipeline.set_enabled(config.pipeline.enabled);
        self.set_extraction_enabled(config.extraction.enabled);
    }

    pub fn is_effective_enabled(&self, stage: StageId) -> bool {
        let master = self.pipeline.is_enabled();
        match stage {
            StageId::Capture | StageId::Import => self.stage(stage).is_enabled(),
            _ => master && self.stage(stage).is_enabled(),
        }
    }

    pub fn to_view(&self) -> StagesResponse {
        let stages = StageId::ALL
            .iter()
            .map(|&id| {
                let s = self.stage(id);
                StageView {
                    id: id.as_str().to_string(),
                    enabled: self.is_effective_enabled(id),
                    active: s.is_active(),
                    current: s.current(),
                    last_run_ms: s.last_run_ms(),
                }
            })
            .collect();
        StagesResponse { available: true, stages }
    }
}

impl Default for Stages {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StageView {
    pub id: String,
    pub enabled: bool,
    pub active: bool,
    pub current: Option<String>,
    pub last_run_ms: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StagesResponse {
    pub available: bool,
    pub stages: Vec<StageView>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_live_stages_are_listed_and_master_switch_applies_to_jobs() {
        let stages = Stages::new();
        let ids: Vec<_> = stages.to_view().stages.into_iter().map(|s| s.id).collect();
        assert_eq!(ids, ["capture", "import", "chain", "extract", "index"]);
        stages.pipeline.set_enabled(false);
        assert!(!stages.is_effective_enabled(StageId::Extract));
        assert!(stages.is_effective_enabled(StageId::Capture));
        assert!(stages.is_effective_enabled(StageId::Import));
        stages.pipeline.set_enabled(true);
        assert!(stages.is_effective_enabled(StageId::Index));
    }
}
