//! The effective configuration is always `defaults + overrides stored in the database`. Saving merges a patch
//! over the current configuration, validates the whole result with `AppConfig::validate`, and stores only the
//! settings that differ from the defaults. Prompts work the same way: the bundled text applies unless a
//! customized one is stored. Every write bumps a revision that running processes poll (see `live`), so changes
//! apply without a restart. API keys are write-only: they are never serialized into any response.
//!
//! Installations that predate the database keep their `config.toml` and prompt files; both are imported once.

use crate::config::AppConfig;
use crate::paths::Paths;
use anyhow::{Context, Result, bail};
use menvane_store::{ConfigSnapshot, ConfigWrite, Store};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

/// Serializes read-modify-write cycles on the stored configuration within this process.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

const MAX_PROMPT_BYTES: usize = 256 * 1024;

pub const PROMPT_NAMES: [&str; 4] = ["chain", "extraction", "delivery_episodes", "delivery_related"];

/// Prompt text shipped with the binary.
pub fn default_prompt(name: &str) -> Option<&'static str> {
    Some(match name {
        "chain" => include_str!("../../../prompts/chain.md"),
        "extraction" => include_str!("../../../prompts/extraction.md"),
        "delivery_episodes" => include_str!("../../../prompts/delivery_episodes.md"),
        "delivery_related" => include_str!("../../../prompts/delivery_related.md"),
        _ => return None,
    })
}

/// Tag that wraps a delivery template, or `None` for the other prompts.
fn delivery_tag(name: &str) -> Option<&'static str> {
    match name {
        "delivery_episodes" => Some("menvane-episodes"),
        "delivery_related" => Some("menvane-related-episodes"),
        _ => None,
    }
}

fn prompt_label(name: &str) -> &'static str {
    match name {
        "extraction" => "Extração",
        "chain" => "Continuação",
        "delivery_related" => "Entrega: por prompt",
        _ => "Entrega: início da sessão",
    }
}

// ---------------------------------------------------------------------------------------------
// Loading

/// A configuration revision: settings plus the text of every prompt.
pub struct Loaded {
    pub rev: i64,
    pub config: AppConfig,
    /// Effective text of every prompt (customized or bundled).
    pub prompts: BTreeMap<String, String>,
    /// Prompts with a stored customization.
    pub customized: BTreeSet<String>,
}

impl Loaded {
    pub fn defaults() -> Self {
        Self::from_config(AppConfig::default())
    }

    /// An in-memory configuration with the bundled prompts and no stored revision.
    pub fn from_config(config: AppConfig) -> Self {
        let prompts = PROMPT_NAMES
            .iter()
            .map(|name| (name.to_string(), default_prompt(name).unwrap_or_default().to_string()))
            .collect();
        Self { rev: 0, config, prompts, customized: BTreeSet::new() }
    }

    pub fn assemble(snapshot: &ConfigSnapshot) -> Result<Self> {
        let defaults = defaults_json();
        let mut known = BTreeMap::new();
        leaf_paths("", &defaults, &mut known);
        let mut value = defaults.clone();
        for (path, text) in &snapshot.settings {
            // A setting removed by a newer version may linger in the store; it has no effect.
            if !known.contains_key(path) {
                continue;
            }
            let stored: Value =
                serde_json::from_str(text).with_context(|| format!("valor armazenado inválido em {path}"))?;
            set_path(&mut value, path, Some(stored));
        }
        let mut config: AppConfig = serde_json::from_value(value).context("configuração armazenada inválida")?;
        config.normalize();
        config.validate()?;
        let prompts = PROMPT_NAMES
            .iter()
            .map(|name| {
                let text = snapshot.prompts.get(*name).map(String::as_str).or_else(|| default_prompt(name));
                (name.to_string(), text.unwrap_or_default().to_string())
            })
            .collect();
        let customized = PROMPT_NAMES.iter().filter(|n| snapshot.prompts.contains_key(**n)).map(|n| n.to_string());
        Ok(Self { rev: snapshot.rev, config, prompts, customized: customized.collect() })
    }

    pub fn prompt(&self, name: &str) -> Result<&str> {
        self.prompts.get(name).map(String::as_str).context("prompt desconhecido")
    }
}

fn open_store(paths: &Paths) -> Result<Store> {
    std::fs::create_dir_all(&paths.data_dir).with_context(|| format!("criando {}", paths.data_dir.display()))?;
    crate::capture::open_store(paths).with_context(|| format!("abrindo {}", paths.db().display()))
}

/// Reads the stored configuration. Nothing is created when neither the database nor a legacy file exists.
pub fn load(paths: &Paths) -> Result<Loaded> {
    if !paths.db().exists() && !paths.config_file().exists() {
        return Ok(Loaded::defaults());
    }
    let mut store = open_store(paths)?;
    Loaded::assemble(&snapshot(paths, &mut store)?)
}

/// Snapshot of the store, importing the legacy files first when that has not happened yet.
pub fn snapshot(paths: &Paths, store: &mut Store) -> Result<ConfigSnapshot> {
    let snapshot = store.config_snapshot()?;
    if snapshot.legacy_imported {
        return Ok(snapshot);
    }
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !store.config_snapshot()?.legacy_imported {
        import_legacy(paths, store)?;
    }
    Ok(store.config_snapshot()?)
}

/// Settings that used to name prompt files; they no longer exist.
const LEGACY_PROMPT_KEYS: [(&str, &str, &str); 3] = [
    ("extraction", "extraction.prompt_file", "prompts/extraction.md"),
    ("chain", "chain.prompt_file", "prompts/chain.md"),
    ("delivery_episodes", "delivery.episodes_template_file", "prompts/delivery_episodes.md"),
];

/// Moves `config.toml` and customized prompt files into the store, once. The files are left untouched.
fn import_legacy(paths: &Paths, store: &mut Store) -> Result<()> {
    let mut write = ConfigWrite { mark_legacy_imported: true, ..ConfigWrite::default() };
    let mut file_names: BTreeMap<&str, String> = BTreeMap::new();
    let path = paths.config_file();
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let parsed: toml::Value =
                toml::from_str(&text).with_context(|| format!("config inválida em {}", path.display()))?;
            let mut json = serde_json::to_value(parsed)?;
            for (name, key, default) in LEGACY_PROMPT_KEYS {
                let mut file = default.to_string();
                if let Some(Value::String(configured)) = take_path(&mut json, key) {
                    file = configured;
                }
                file_names.insert(name, file);
            }
            let defaults = defaults_json();
            let (mut known, mut stored) = (BTreeMap::new(), BTreeMap::new());
            leaf_paths("", &defaults, &mut known);
            leaf_paths("", &json, &mut stored);
            for (key, value) in stored {
                match known.get(&key) {
                    None => bail!("{}: campo desconhecido {key}", path.display()),
                    Some(default) if *default != value => write.set.push((key, value.to_string())),
                    Some(_) => {}
                }
            }
            let overrides =
                ConfigSnapshot { settings: write.set.iter().cloned().collect(), ..ConfigSnapshot::default() };
            Loaded::assemble(&overrides).with_context(|| format!("config inválida em {}", path.display()))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("lendo {}", path.display())),
    }
    for (name, _, default) in LEGACY_PROMPT_KEYS {
        let file = file_names.get(name).map_or(default, String::as_str);
        let file = std::path::PathBuf::from(file);
        let file = if file.is_absolute() { file } else { paths.config_dir.join(file) };
        let Ok(content) = std::fs::read_to_string(&file) else { continue };
        if default_prompt(name) != Some(content.as_str()) && validate_prompt(name, &content).is_ok() {
            write.prompts_set.push((name.to_string(), content));
        }
    }
    store.write_config(&write)?;
    Ok(())
}

fn take_path(root: &mut Value, path: &str) -> Option<Value> {
    let (head, last) = path.rsplit_once('.')?;
    let parent = head.split('.').try_fold(root, |cursor, part| cursor.get_mut(part))?;
    parent.as_object_mut()?.remove(last)
}

// ---------------------------------------------------------------------------------------------
// Prompts

pub fn prompt_view(loaded: &Loaded, name: &str) -> Option<Value> {
    let default = default_prompt(name)?;
    Some(json!({
        "name": name,
        "label": prompt_label(name),
        "content": loaded.prompts.get(name),
        "default": default,
        "customized": loaded.customized.contains(name),
        "requires": match delivery_tag(name) {
            Some(tag) => json!(["{content}", format!("<{tag}>"), format!("</{tag}>")]),
            None => json!([]),
        },
    }))
}

pub fn validate_prompt(name: &str, content: &str) -> Result<(), String> {
    if content.trim().is_empty() {
        return Err("o prompt não pode ficar vazio".into());
    }
    if content.len() > MAX_PROMPT_BYTES {
        return Err(format!("o prompt excede {} KiB", MAX_PROMPT_BYTES / 1024));
    }
    if let Some(tag) = delivery_tag(name) {
        for marker in ["{content}".to_string(), format!("<{tag}>"), format!("</{tag}>")] {
            if !content.contains(&marker) {
                return Err(format!("o template de entrega precisa conter {marker}"));
            }
        }
    }
    Ok(())
}

/// Stores a customized prompt; text equal to the bundled one clears the customization.
pub fn write_prompt(paths: &Paths, name: &str, content: &str) -> Result<()> {
    let default = default_prompt(name).context("prompt desconhecido")?;
    if content == default {
        return reset_prompt(paths, name);
    }
    let mut store = open_store(paths)?;
    snapshot(paths, &mut store)?;
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    store.write_config(&ConfigWrite { prompts_set: vec![(name.into(), content.into())], ..ConfigWrite::default() })?;
    Ok(())
}

/// Drops the customization so the bundled prompt applies again.
pub fn reset_prompt(paths: &Paths, name: &str) -> Result<()> {
    default_prompt(name).context("prompt desconhecido")?;
    let mut store = open_store(paths)?;
    snapshot(paths, &mut store)?;
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    store.write_config(&ConfigWrite { prompts_unset: vec![name.into()], ..ConfigWrite::default() })?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Field metadata

fn is_free_map(path: &str) -> bool {
    path.ends_with(".extra_body")
}

/// (min, max, step) in the unit of the field.
fn bounds(path: &str, value: &Value) -> (Option<f64>, Option<f64>, Option<f64>) {
    const ZERO_OK: &[&str] =
        &["embeddings.retries", "embeddings.retry_delay_ms", "chat.retries", "chat.retry_delay_ms", "ui.port"];
    match path {
        "ui.port" => return (Some(0.0), Some(65535.0), Some(1.0)),
        "pipeline.import_priority" | "pipeline.live_priority" => return (None, None, Some(1.0)),
        "delivery.related_threshold" => return (Some(0.0), Some(1.0), Some(0.01)),
        "recall.project_boost" | "recall.host_boost" => return (Some(0.0), None, Some(0.001)),
        _ => {}
    }
    if value.is_number() {
        let min = if ZERO_OK.contains(&path) { 0.0 } else { 1.0 };
        return (Some(min), None, Some(1.0));
    }
    (None, None, None)
}

/// Closed vocabularies of string settings (the UI renders them as a select).
fn choices(path: &str) -> Option<&'static [&'static str]> {
    match path {
        "chat.response_format" => Some(&["json_schema", "json_object"]),
        _ => None,
    }
}

fn kind_of(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "bool",
        Value::String(_) => "string",
        Value::Array(_) => "list",
        Value::Object(_) => "object",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::Null => "null",
    }
}

fn collect_meta(prefix: &str, defaults: &Value, out: &mut Map<String, Value>) {
    let Value::Object(map) = defaults else { return };
    for (key, value) in map {
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        if matches!(value, Value::Object(_)) && !is_free_map(&path) {
            collect_meta(&path, value, out);
            continue;
        }
        let (min, max, step) = bounds(&path, value);
        out.insert(
            path.clone(),
            json!({ "kind": kind_of(value), "min": min, "max": max, "step": step, "choices": choices(&path) }),
        );
    }
}

pub fn defaults_json() -> Value {
    serde_json::to_value(AppConfig::default()).expect("default config serializes")
}

pub fn meta() -> Value {
    let mut out = Map::new();
    collect_meta("", &defaults_json(), &mut out);
    Value::Object(out)
}

/// Removes API keys, replacing them by `has_key`.
pub fn masked(config: &Value) -> Value {
    let mut copy = config.clone();
    for section in ["embeddings", "chat"] {
        if let Some(Value::Object(map)) = copy.get_mut(section) {
            let has_key = map.get("api_key").and_then(Value::as_str).is_some_and(|k| !k.is_empty());
            map.remove("api_key");
            map.insert("has_key".into(), Value::Bool(has_key));
        }
    }
    copy
}

fn leaf_paths(prefix: &str, value: &Value, out: &mut BTreeMap<String, Value>) {
    match value {
        Value::Object(map) if !is_free_map(prefix) => {
            for (key, sub) in map {
                let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
                leaf_paths(&path, sub, out);
            }
        }
        other => {
            out.insert(prefix.to_string(), other.clone());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Saving

pub type FieldErrors = BTreeMap<String, String>;

pub struct Saved {
    pub changed: Vec<String>,
    pub config: AppConfig,
}

pub enum SaveError {
    Fields(FieldErrors),
    Other(String),
}

fn set_path(root: &mut Value, path: &str, value: Option<Value>) {
    let mut cursor = root;
    let mut parts = path.split('.').peekable();
    while let Some(part) = parts.next() {
        let Value::Object(map) = cursor else { return };
        if parts.peek().is_none() {
            match value {
                Some(v) => {
                    map.insert(part.to_string(), v);
                }
                None => {
                    map.remove(part);
                }
            }
            return;
        }
        cursor = map.entry(part.to_string()).or_insert_with(|| Value::Object(Map::new()));
    }
}

fn get_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(root, |cursor, part| cursor.get(part))
}

/// Walks the patch against the defaults, rejecting unknown keys and wrong types.
/// A leaf with value `None` means "reset to default".
fn collect_leaves(
    prefix: &str,
    patch: &Value,
    default: &Value,
    leaves: &mut Vec<(String, Option<Value>)>,
    errors: &mut FieldErrors,
) {
    let Value::Object(patch_map) = patch else {
        errors.insert(prefix.to_string(), "esperado um objeto".into());
        return;
    };
    let Value::Object(default_map) = default else { return };
    for (key, value) in patch_map {
        let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        let Some(default_value) = default_map.get(key) else {
            errors.insert(path, "campo desconhecido".into());
            continue;
        };
        if matches!(default_value, Value::Object(_)) && !is_free_map(&path) {
            if value.is_null() {
                // Reset the whole subsection to defaults.
                let mut inner = BTreeMap::new();
                leaf_paths(&path, default_value, &mut inner);
                leaves.extend(inner.into_keys().map(|p| (p, None)));
            } else {
                collect_leaves(&path, value, default_value, leaves, errors);
            }
            continue;
        }
        if value.is_null() {
            leaves.push((path, None));
            continue;
        }
        if path.ends_with(".api_key") && value.as_str() == Some("") {
            continue; // write-only field: empty means "keep the current key"
        }
        let type_ok = match default_value {
            Value::Bool(_) => value.is_boolean(),
            Value::String(_) => value.is_string(),
            Value::Array(_) => value.as_array().is_some_and(|items| items.iter().all(Value::is_string)),
            Value::Object(_) => value.is_object(),
            Value::Number(n) if n.is_f64() => value.is_number(),
            Value::Number(_) => value.is_i64() || value.is_u64(),
            Value::Null => false,
        };
        if !type_ok {
            let expected = match default_value {
                Value::Bool(_) => "verdadeiro ou falso",
                Value::String(_) => "texto",
                Value::Array(_) => "lista de textos",
                Value::Object(_) => "objeto",
                Value::Number(n) if n.is_f64() => "número",
                _ => "número inteiro",
            };
            errors.insert(path, format!("valor inválido: esperado {expected}"));
            continue;
        }
        leaves.push((path, Some(value.clone())));
    }
}

fn build(base: &Value, leaves: &[(String, Option<Value>)], defaults: &Value) -> Result<AppConfig, String> {
    let mut next = base.clone();
    for (path, value) in leaves {
        let value = match value {
            Some(v) => Some(v.clone()),
            None if path.ends_with(".api_key") => Some(Value::String(String::new())),
            None => get_path(defaults, path).cloned(),
        };
        set_path(&mut next, path, value);
    }
    let config: AppConfig = serde_json::from_value(next).map_err(|e| e.to_string())?;
    config.validate().map_err(|e| format!("{e:#}"))?;
    Ok(config)
}

/// Leaf settings that differ from the defaults: exactly what the store keeps.
fn overrides(config: &Value, defaults: &Value) -> BTreeMap<String, Value> {
    let (mut all, mut base) = (BTreeMap::new(), BTreeMap::new());
    leaf_paths("", config, &mut all);
    leaf_paths("", defaults, &mut base);
    all.retain(|path, value| base.get(path) != Some(value));
    all
}

pub fn read_current(paths: &Paths) -> Result<Loaded> {
    load(paths)
}

/// Applies a patch ({section: {key: value}}) to the stored configuration. A `null` value resets a key to its
/// default; an empty `api_key` keeps the stored one.
pub fn save(paths: &Paths, patch: &Value) -> Result<Saved, SaveError> {
    let other = |e: &dyn std::fmt::Display| SaveError::Other(format!("{e:#}"));
    let defaults = defaults_json();
    let mut store = open_store(paths).map_err(|e| other(&e))?;
    snapshot(paths, &mut store).map_err(|e| other(&e))?;
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Read under the lock so concurrent saves do not overwrite each other.
    let snapshot = store.config_snapshot().map_err(|e| other(&e))?;
    let current = Loaded::assemble(&snapshot)
        .map_err(|e| SaveError::Other(format!("a configuração armazenada está inválida: {e:#}")))?
        .config;
    let base = serde_json::to_value(&current).map_err(|e| SaveError::Other(e.to_string()))?;

    let mut errors = FieldErrors::new();
    let mut leaves = Vec::new();
    if patch.is_object() {
        collect_leaves("", patch, &defaults, &mut leaves, &mut errors);
    } else {
        return Err(SaveError::Other("o corpo precisa ser um objeto JSON".into()));
    }
    if !errors.is_empty() {
        return Err(SaveError::Fields(errors));
    }

    let config = match build(&base, &leaves, &defaults) {
        Ok(config) => config,
        Err(message) => return Err(SaveError::Fields(locate_errors(&base, &leaves, &defaults, message))),
    };

    let new_json = serde_json::to_value(&config).map_err(|e| SaveError::Other(e.to_string()))?;
    let wanted = overrides(&new_json, &defaults);
    let stored: BTreeMap<String, Value> = snapshot
        .settings
        .iter()
        .filter_map(|(path, text)| Some((path.clone(), serde_json::from_str(text).ok()?)))
        .collect();
    let mut write = ConfigWrite::default();
    for (path, value) in &wanted {
        if stored.get(path) != Some(value) {
            write.set.push((path.clone(), value.to_string()));
        }
    }
    write.unset = stored.keys().filter(|path| !wanted.contains_key(*path)).cloned().collect();
    store.write_config(&write).map_err(|e| other(&e))?;

    let (mut before, mut after) = (BTreeMap::new(), BTreeMap::new());
    leaf_paths("", &base, &mut before);
    leaf_paths("", &new_json, &mut after);
    let changed = after.into_iter().filter(|(p, v)| before.get(p) != Some(v)).map(|(p, _)| p).collect();
    Ok(Saved { changed, config })
}

/// Attributes a whole-config failure to the patched fields responsible for it.
fn locate_errors(base: &Value, leaves: &[(String, Option<Value>)], defaults: &Value, whole: String) -> FieldErrors {
    let mut errors = FieldErrors::new();
    for leaf in leaves {
        if let Err(message) = build(base, std::slice::from_ref(leaf), defaults) {
            errors.insert(leaf.0.clone(), message);
        }
    }
    if errors.is_empty() {
        // Interaction between fields: blame every field whose removal fixes the combination.
        for (i, leaf) in leaves.iter().enumerate() {
            let rest: Vec<_> = leaves.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, l)| l.clone()).collect();
            if build(base, &rest, defaults).is_ok() {
                errors.insert(leaf.0.clone(), whole.clone());
            }
        }
    }
    if errors.is_empty() {
        errors.insert("_".into(), whole);
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_default_leaf_has_metadata() {
        let meta = meta();
        let mut leaves = BTreeMap::new();
        leaf_paths("", &defaults_json(), &mut leaves);
        for path in leaves.keys() {
            assert!(meta.get(path).is_some(), "sem metadados: {path}");
        }
    }

    #[test]
    fn declared_minimums_are_enforced_by_validation() {
        let meta = meta();
        let defaults = defaults_json();
        // Priorities accept any integer; endpoint limits are only checked once an endpoint is configured.
        let unvalidated = ["pipeline.import_priority", "pipeline.live_priority"];
        for (path, info) in meta.as_object().unwrap() {
            if info["kind"] != "int" && info["kind"] != "float" {
                continue;
            }
            let Some(min) = info["min"].as_f64() else { continue };
            let model_endpoint = path.starts_with("embeddings.") || path.starts_with("chat.");
            if min < 1.0 || model_endpoint || unvalidated.contains(&path.as_str()) {
                continue;
            }
            let below = min - 1.0;
            let mut cfg = defaults.clone();
            // Integer fields must get an integer JSON number, otherwise deserialization (not validation) rejects them.
            let value = if info["kind"] == "int" { json!(below as i64) } else { json!(below) };
            set_path(&mut cfg, path, Some(value));
            let result = serde_json::from_value::<AppConfig>(cfg).map(|c| c.validate());
            assert!(!matches!(result, Ok(Ok(()))), "{path} = {below} deveria ser rejeitado");
        }
    }

    #[test]
    fn overrides_keep_only_changed_leaves() {
        let defaults = defaults_json();
        let mut changed = defaults.clone();
        set_path(&mut changed, "delivery.episode_index_limit", Some(json!(9)));
        let found = overrides(&changed, &defaults);
        assert_eq!(found.into_iter().collect::<Vec<_>>(), vec![("delivery.episode_index_limit".to_string(), json!(9))]);
        assert!(overrides(&defaults, &defaults).is_empty());
    }

    #[test]
    fn bundled_prompts_satisfy_their_own_validation() {
        for name in PROMPT_NAMES {
            validate_prompt(name, default_prompt(name).unwrap()).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }
}
