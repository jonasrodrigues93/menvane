use crate::paths::Paths;
use anyhow::{Context, Result, bail};
use menvane_gateway::{ModelConfig, Prefixes};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub daemon: DaemonConfig,
    pub embeddings: ModelConfig,
    pub embedding_prefixes: Prefixes,
    pub chat: ModelConfig,
    pub capture: CaptureConfig,
    pub turns: TurnsConfig,
    pub pipeline: PipelineConfig,
    pub extraction: ExtractionConfig,
    pub recall: RecallConfig,
    pub delivery: DeliveryConfig,
    pub search: SearchConfig,
    pub ui: UiConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            daemon: Default::default(),
            embeddings: Default::default(),
            embedding_prefixes: Default::default(),
            chat: ModelConfig {
                response_format: Some(menvane_gateway::RESPONSE_FORMAT_SCHEMA.into()),
                ..ModelConfig::default()
            },
            capture: Default::default(),
            turns: Default::default(),
            pipeline: Default::default(),
            extraction: Default::default(),
            recall: Default::default(),
            delivery: Default::default(),
            search: Default::default(),
            ui: Default::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    pub inject_timeout_ms: u64,
    pub capture_timeout_ms: u64,
    pub sqlite_busy_timeout_ms: u64,
}
impl Default for DaemonConfig {
    fn default() -> Self {
        Self { inject_timeout_ms: 2000, capture_timeout_ms: 500, sqlite_busy_timeout_ms: 30_000 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureConfig {
    pub claude_code_path: String,
    pub codex_path: String,
    pub opencode_path: String,
    pub antigravity_path: String,
    pub ignore_paths: Vec<String>,
    pub redact_patterns: Vec<String>,
    pub max_tool_output_chars: usize,
    pub ignored_codex_subagent_kinds: Vec<String>,
    pub ignored_user_input_prefixes: Vec<String>,
    pub types: CaptureTypes,
    pub injection_markers: Vec<String>,
    pub harness_markers: Vec<String>,
    pub standalone_markers: Vec<String>,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            claude_code_path: "~/.claude".into(),
            codex_path: "~/.codex".into(),
            opencode_path: "~/.local/share/opencode".into(),
            antigravity_path: "~/.gemini".into(),
            ignore_paths: vec![],
            redact_patterns: vec![
                r#"(?i)\b(api[_-]?key|token|password|secret)\s*[:=]\s*[^\s,;<>"']+"#.into(),
                r"\bsk-[A-Za-z0-9_-]+\b".into(),
            ],
            max_tool_output_chars: 16000,
            ignored_codex_subagent_kinds: vec!["guardian".into()],
            ignored_user_input_prefixes: vec![
                "# AGENTS.md instructions".into(),
                "<recommended_plugins>".into(),
                "[Subagent hand-back]".into(),
                "<agent-message".into(),
                "<task-notification>".into(),
                "[SYSTEM NOTIFICATION".into(),
                "<cross-session-message".into(),
            ],
            types: CaptureTypes::default(),
            injection_markers: vec![
                "<menvane-episodes>".into(),
                "</menvane-episodes>".into(),
                "<menvane-related-episodes>".into(),
                "</menvane-related-episodes>".into(),
            ],
            harness_markers: vec![
                "<ADDITIONAL_METADATA>".into(),
                "</ADDITIONAL_METADATA>".into(),
                "<environment_context>".into(),
                "</environment_context>".into(),
                "<user_instructions>".into(),
                "</user_instructions>".into(),
                "<INSTRUCTIONS>".into(),
                "</INSTRUCTIONS>".into(),
                "<system-reminder>".into(),
                "</system-reminder>".into(),
                "<task-notification>".into(),
                "</task-notification>".into(),
                "<local-command-caveat>".into(),
                "</local-command-caveat>".into(),
                "<local-command-stdout>".into(),
                "</local-command-stdout>".into(),
                "<command-name>".into(),
                "</command-name>".into(),
                "<command-message>".into(),
                "</command-message>".into(),
                "<command-args>".into(),
                "</command-args>".into(),
            ],
            standalone_markers: vec!["[MENVANE]".into()],
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureTypes {
    pub user_input: bool,
    pub reasoning: bool,
    pub response: bool,
    pub tool_call: bool,
    pub tool_output: bool,
    pub compaction: bool,
    pub subagent_start: bool,
    pub session_end: bool,
}
impl Default for CaptureTypes {
    fn default() -> Self {
        Self {
            user_input: true,
            reasoning: true,
            response: true,
            tool_call: true,
            tool_output: true,
            compaction: true,
            subagent_start: true,
            session_end: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TurnsConfig {
    pub inactivity_secs: u64,
}
impl Default for TurnsConfig {
    fn default() -> Self {
        Self { inactivity_secs: 1800 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PipelineConfig {
    /// When false, turns stay queued while capture and delivery continue.
    pub enabled: bool,
    pub job_preview_events: usize,
    pub job_preview_chars: usize,
    pub concurrency: usize,
    pub import_priority: i64,
    pub live_priority: i64,
    pub poll_interval_ms: u64,
    pub retry_interval_ms: u64,
    pub max_attempts: u32,
    pub max_infra_attempts: u32,
}
impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            job_preview_events: 6,
            job_preview_chars: 240,
            concurrency: 2,
            import_priority: 1,
            live_priority: 2,
            poll_interval_ms: 1000,
            retry_interval_ms: 30000,
            max_attempts: 5,
            max_infra_attempts: 12,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtractionConfig {
    pub enabled: bool,
    /// Ceiling on the characters sent to the extraction model. A longer input fails instead of being cut.
    pub max_input_chars: usize,
    /// Slug of the language the episodes are written in (see `EXTRACTION_LANGUAGES`).
    pub language: String,
}

impl Default for ExtractionConfig {
    fn default() -> Self {
        Self { enabled: true, max_input_chars: 800_000, language: "en".into() }
    }
}

/// Languages episodes can be written in: the slug stored in `extraction.language` and the name the prompt uses.
pub const EXTRACTION_LANGUAGES: [(&str, &str); 6] = [
    ("en", "English"),
    ("pt-BR", "Brazilian Portuguese"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("it", "Italian"),
];

impl ExtractionConfig {
    /// The language name for the prompt, or `None` when the slug is not a supported one.
    pub fn language_name(&self) -> Option<&'static str> {
        EXTRACTION_LANGUAGES.iter().find(|(slug, _)| *slug == self.language).map(|(_, name)| *name)
    }
}

/// Episode recall: how many candidates each list contributes, how they are fused and boosted, and how far an
/// episode and a query are read. Used by per-prompt injection and by search.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecallConfig {
    pub candidates: usize,
    pub rrf_k: usize,
    pub project_boost: f64,
    pub host_boost: f64,
    pub section_max_chars: usize,
    pub query_max_chars: usize,
}
impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            candidates: 50,
            rrf_k: 60,
            project_boost: 0.01,
            host_boost: 0.01,
            section_max_chars: 2000,
            query_max_chars: 2000,
        }
    }
}

impl RecallConfig {
    pub fn params(&self) -> menvane_engine::recall::Params {
        menvane_engine::recall::Params {
            candidates: self.candidates,
            rrf_k: self.rrf_k,
            project_boost: self.project_boost,
            host_boost: self.host_boost,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeliveryConfig {
    pub token_budget: usize,
    pub timeout_ms: u64,
    pub episode_index_limit: usize,
    pub token_chars: usize,
    /// Per-prompt injection of related episodes; the session start index is not affected.
    pub related_enabled: bool,
    /// Minimum cosine between a prompt and an episode's best section for per-prompt injection.
    pub related_threshold: f64,
    /// Most episodes injected per prompt.
    pub related_limit: usize,
}
impl Default for DeliveryConfig {
    fn default() -> Self {
        Self {
            token_budget: 4000,
            timeout_ms: 1500,
            episode_index_limit: 10,
            token_chars: 4,
            related_enabled: true,
            related_threshold: 0.81,
            related_limit: 3,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchConfig {
    pub result_limit: usize,
}
impl Default for SearchConfig {
    fn default() -> Self {
        Self { result_limit: 10 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    pub port: u16,
}
impl Default for UiConfig {
    fn default() -> Self {
        Self { port: 7710 }
    }
}

/// One extraction worker thread runs per unit of `pipeline.concurrency`, so the value is bounded.
const MAX_PIPELINE_CONCURRENCY: usize = 128;

impl AppConfig {
    /// Defaults plus the overrides stored in the database.
    pub fn load(paths: &Paths) -> Result<Self> {
        Ok(crate::settings::load(paths)?.config)
    }

    pub fn normalize(&mut self) {
        self.chat.response_format.get_or_insert_with(|| menvane_gateway::RESPONSE_FORMAT_SCHEMA.into());
    }

    pub fn validate(&self) -> Result<()> {
        if self.daemon.inject_timeout_ms == 0 || self.daemon.capture_timeout_ms == 0 {
            bail!("timeouts dos hooks devem ser maiores que zero");
        }
        if self.daemon.sqlite_busy_timeout_ms == 0 {
            bail!("daemon.sqlite_busy_timeout_ms deve ser maior que zero");
        }
        if self.pipeline.job_preview_events == 0 || self.pipeline.job_preview_chars == 0 {
            bail!("pipeline.job_preview_events e job_preview_chars devem ser maiores que zero");
        }
        if self.pipeline.concurrency == 0
            || self.pipeline.concurrency > MAX_PIPELINE_CONCURRENCY
            || self.pipeline.poll_interval_ms == 0
            || self.pipeline.retry_interval_ms == 0
            || self.pipeline.retry_interval_ms > i64::MAX as u64
            || self.pipeline.max_attempts == 0
            || self.pipeline.max_infra_attempts == 0
        {
            bail!("pipeline: concorrência, intervalos e tentativas inválidos");
        }
        if self.extraction.max_input_chars == 0 {
            bail!("extraction.max_input_chars deve ser maior que zero");
        }
        if self.extraction.language_name().is_none() {
            bail!("extraction.language desconhecido: {}", self.extraction.language);
        }
        self.embeddings.validate("embeddings")?;
        self.chat.validate("chat")?;
        self.embedding_prefixes.validate()?;
        if self.capture.max_tool_output_chars == 0 {
            bail!("capture.max_tool_output_chars deve ser maior que zero");
        }
        if self.turns.inactivity_secs == 0 || self.turns.inactivity_secs.checked_mul(1000).is_none() {
            bail!("turns.inactivity_secs deve ser positivo e caber em milissegundos");
        }
        for pattern in &self.capture.redact_patterns {
            regex::Regex::new(pattern).with_context(|| format!("capture.redact_patterns inválido: {pattern}"))?;
        }
        for (name, markers) in [
            ("capture.injection_markers", &self.capture.injection_markers),
            ("capture.harness_markers", &self.capture.harness_markers),
        ] {
            if markers.len() % 2 != 0 || markers.iter().any(String::is_empty) {
                bail!("{name} deve conter pares não vazios de abertura e fechamento");
            }
        }
        if self.capture.standalone_markers.iter().any(String::is_empty) {
            bail!("capture.standalone_markers não aceita marcadores vazios");
        }
        if self.capture.ignored_codex_subagent_kinds.iter().any(String::is_empty)
            || self.capture.ignored_user_input_prefixes.iter().any(String::is_empty)
        {
            bail!("regras de sessões e inputs ignorados não aceitam valores vazios");
        }
        if self.delivery.token_budget == 0
            || self.delivery.timeout_ms == 0
            || self.delivery.token_chars == 0
            || self.delivery.episode_index_limit == 0
            || self.search.result_limit == 0
        {
            bail!("configuração de entrega e busca inválida");
        }
        if self.delivery.related_limit == 0 || !(0.0..=1.0).contains(&self.delivery.related_threshold) {
            bail!("delivery.related_limit deve ser maior que zero e delivery.related_threshold deve estar entre 0 e 1");
        }
        if self.recall.candidates == 0
            || self.recall.rrf_k == 0
            || self.recall.section_max_chars == 0
            || self.recall.query_max_chars == 0
        {
            bail!("recall: candidatos, rrf_k e limites de texto devem ser maiores que zero");
        }
        if !(self.recall.project_boost.is_finite() && self.recall.project_boost >= 0.0)
            || !(self.recall.host_boost.is_finite() && self.recall.host_boost >= 0.0)
        {
            bail!("recall: os reforços de projeto e de host não podem ser negativos");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: serde_json::Value) -> AppConfig {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn default_roundtrip() {
        let config = parse(serde_json::to_value(AppConfig::default()).unwrap());
        config.validate().unwrap();
    }
    #[test]
    fn inline_nested_chat_extra_body_passes_validation() {
        let config = parse(json!({"chat": {"extra_body": {"chat_template_kwargs": {"enable_thinking": false}}}}));
        config.validate().unwrap();
        assert_eq!(config.chat.extra_body["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(config.chat.concurrency, 2);
        assert_eq!(config.pipeline.concurrency, 2);
    }

    #[test]
    fn chat_extra_body_round_trips() {
        let config = parse(json!({"chat": {
            "base_url": "http://127.0.0.1:8080",
            "model": "gemma-4-26b-no-reasoning",
            "extra_body": {"temperature": 0.25, "chat_template_kwargs": {"enable_thinking": false}}
        }}));
        config.validate().unwrap();
        assert_eq!(config.chat.extra_body["temperature"], 0.25);
        assert_eq!(config.chat.extra_body["chat_template_kwargs"]["enable_thinking"], false);
    }
    #[test]
    fn rejects_invalid_config() {
        assert!(parse(json!({"daemon": {"inject_timeout_ms": 0}})).validate().is_err());
        assert!(parse(json!({"turns": {"inactivity_secs": 0}})).validate().is_err());
        assert!(serde_json::from_value::<AppConfig>(json!({"daemon": {"unknown": 1}})).is_err());
    }

    #[test]
    fn extraction_language_defaults_to_english_and_must_be_supported() {
        let defaults = AppConfig::default();
        assert_eq!(defaults.extraction.language, "en");
        assert_eq!(defaults.extraction.language_name(), Some("English"));
        assert_eq!(
            parse(json!({"extraction": {"language": "pt-BR"}})).extraction.language_name(),
            Some("Brazilian Portuguese")
        );
        assert!(parse(json!({"extraction": {"language": "klingon"}})).validate().is_err());
        assert!(parse(json!({"extraction": {"max_input_chars": 0}})).validate().is_err());
        assert!(serde_json::from_value::<AppConfig>(json!({"extraction": {"tool_output_cap_chars": 4000}})).is_err());
    }

    #[test]
    fn recall_and_related_settings_are_validated() {
        let defaults = AppConfig::default();
        assert_eq!((defaults.recall.candidates, defaults.recall.rrf_k), (50, 60));
        assert_eq!((defaults.recall.project_boost, defaults.recall.host_boost), (0.01, 0.01));
        assert_eq!((defaults.recall.section_max_chars, defaults.recall.query_max_chars), (2000, 2000));
        assert_eq!((defaults.delivery.related_threshold, defaults.delivery.related_limit), (0.81, 3));
        assert!(defaults.delivery.related_enabled);
        defaults.validate().unwrap();
        for bad in [
            json!({"recall": {"candidates": 0}}),
            json!({"recall": {"rrf_k": 0}}),
            json!({"recall": {"section_max_chars": 0}}),
            json!({"recall": {"query_max_chars": 0}}),
            json!({"recall": {"project_boost": -0.1}}),
            json!({"recall": {"host_boost": -1.0}}),
            json!({"delivery": {"related_limit": 0}}),
            json!({"delivery": {"related_threshold": 1.5}}),
            json!({"delivery": {"related_threshold": -0.1}}),
        ] {
            assert!(parse(bad.clone()).validate().is_err(), "{bad}");
        }
        parse(json!({"recall": {"candidates": 20}, "delivery": {"related_threshold": 1.0}})).validate().unwrap();
    }

    #[test]
    fn chat_response_format_defaults_and_is_validated() {
        assert_eq!(AppConfig::default().chat.response_format.as_deref(), Some("json_schema"));
        assert!(AppConfig::default().embeddings.response_format.is_none());
        let config = parse(json!({"chat": {"response_format": "json_object"}}));
        config.validate().unwrap();
        assert_eq!(config.chat.response_format.as_deref(), Some("json_object"));
        let mut config = parse(json!({"chat": {"model": "m", "base_url": "http://x"}}));
        assert!(config.chat.response_format.is_none());
        config.normalize();
        assert_eq!(config.chat.response_format.as_deref(), Some("json_schema"));
        for bad in
            [json!({"chat": {"response_format": "xml"}}), json!({"embeddings": {"response_format": "json_schema"}})]
        {
            assert!(parse(bad.clone()).validate().is_err(), "{bad}");
        }
        assert!(parse(json!({"chat": {"extra_body": {"response_format": "x"}}})).validate().is_err());
    }

    #[test]
    fn sqlite_busy_timeout_is_positive_and_defaults_to_thirty_seconds() {
        assert_eq!(AppConfig::default().daemon.sqlite_busy_timeout_ms, 30_000);
        parse(json!({"daemon": {"sqlite_busy_timeout_ms": 1}})).validate().unwrap();
        assert!(parse(json!({"daemon": {"sqlite_busy_timeout_ms": 0}})).validate().is_err());
    }

    #[test]
    fn all_config_fields_are_documented() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let doc_path = manifest_dir.join("../../docs/configuration.md");
        let doc_text =
            std::fs::read_to_string(&doc_path).unwrap_or_else(|e| panic!("Erro lendo {}: {e}", doc_path.display()));

        let val = serde_json::to_value(&AppConfig::default()).expect("serialização falhou");
        fn collect_leaf_keys(prefix: &str, v: &serde_json::Value, out: &mut Vec<String>) {
            if let serde_json::Value::Object(map) = v {
                for (k, sub) in map {
                    let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                    if let serde_json::Value::Object(_) = sub {
                        collect_leaf_keys(&key, sub, out);
                    } else {
                        out.push(key);
                    }
                }
            }
        }
        let mut keys = Vec::new();
        collect_leaf_keys("", &val, &mut keys);
        assert!(!keys.is_empty(), "nenhuma chave de configuração foi descoberta");

        let mut missing = Vec::new();
        for key in &keys {
            if !doc_text.contains(key) {
                missing.push(key.clone());
            }
        }

        assert!(
            missing.is_empty(),
            "The following AppConfig fields are not documented in docs/configuration.md: {missing:#?}"
        );
    }
}
