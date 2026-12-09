//! Safe, idempotent hook configuration edits for Claude Code and Codex.

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub fn read_json(path: &Path) -> Result<Value> {
    match fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(&s).with_context(|| format!("{} não é JSON válido", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e).with_context(|| format!("lendo {}", path.display())),
    }
}

pub fn backup_once(path: &Path) -> Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".menvane.bak");
    let backup = path.with_file_name(name);
    if !backup.exists() {
        fs::copy(path, &backup).with_context(|| format!("backup de {}", path.display()))?;
    }
    Ok(Some(backup))
}

pub fn write_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("menvane.tmp");
    fs::write(&tmp, content)?;
    if let Ok(meta) = fs::metadata(path) {
        let _ = fs::set_permissions(&tmp, meta.permissions());
    }
    fs::rename(&tmp, path).with_context(|| format!("gravando {}", path.display()))?;
    Ok(())
}

pub fn write_json(path: &Path, v: &Value) -> Result<()> {
    let mut s = serde_json::to_string_pretty(v)?;
    s.push('\n');
    write_atomic(path, &s)
}

pub struct HookSpec {
    pub event: &'static str,
    pub command: String,
    pub timeout: u64,
}

fn hooks_obj(doc: &mut Value) -> Result<&mut Map<String, Value>> {
    if !doc.is_object() {
        anyhow::bail!("configuração não é um objeto JSON");
    }
    let hooks = doc.as_object_mut().unwrap().entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    Ok(hooks.as_object_mut().unwrap())
}

pub fn remove_hooks(doc: &mut Value, is_ours: &dyn Fn(&str) -> bool) -> bool {
    let Some(hooks) = doc.get_mut("hooks").and_then(Value::as_object_mut) else { return false };
    let mut changed = false;
    let mut empty_events = Vec::new();
    for (event, groups) in hooks.iter_mut() {
        let Some(groups) = groups.as_array_mut() else { continue };
        groups.retain_mut(|group| {
            let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) else { return true };
            let before = list.len();
            list.retain(|h| !h.get("command").and_then(Value::as_str).is_some_and(is_ours));
            if list.len() != before {
                changed = true;
                return !list.is_empty();
            }
            true
        });
        if groups.is_empty() && changed {
            empty_events.push(event.clone());
        }
    }
    for e in empty_events {
        if hooks.get(&e).and_then(Value::as_array).is_some_and(Vec::is_empty) {
            hooks.remove(&e);
        }
    }
    changed
}

pub fn upsert_hooks(doc: &mut Value, specs: &[HookSpec], is_ours: &dyn Fn(&str) -> bool) -> Result<()> {
    remove_hooks(doc, is_ours);
    let hooks = hooks_obj(doc)?;
    for spec in specs {
        let groups = hooks.entry(spec.event).or_insert_with(|| json!([]));
        if !groups.is_array() {
            *groups = json!([]);
        }
        groups.as_array_mut().unwrap().push(json!({
            "hooks": [{ "type": "command", "command": spec.command, "timeout": spec.timeout }]
        }));
    }
    Ok(())
}

pub fn has_hooks(doc: &Value, is_ours: &dyn Fn(&str) -> bool) -> bool {
    doc.get("hooks").and_then(Value::as_object).is_some_and(|hooks| {
        hooks.values().filter_map(Value::as_array).flatten().any(|g| {
            g.get("hooks")
                .and_then(Value::as_array)
                .is_some_and(|l| l.iter().any(|h| h.get("command").and_then(Value::as_str).is_some_and(is_ours)))
        })
    })
}

pub fn is_menvane_hook(command: &str, agent: &str) -> bool {
    let needle = format!(" hook {agent} ");
    let Some(pos) = command.find(&needle) else { return false };
    let exe = command[..pos].trim().trim_matches(['\'', '"']);
    Path::new(exe).file_name().is_some_and(|n| n.to_string_lossy().starts_with("menvane"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ours(c: &str) -> bool {
        is_menvane_hook(c, "claude-code")
    }

    #[test]
    fn upsert_is_idempotent_and_preserves_user_hooks() {
        let mut doc = json!({
            "model": "opus",
            "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "notify-send pronto" }] }] }
        });
        let specs = || {
            vec![
                HookSpec { event: "Stop", command: "'/bin/menvane' hook claude-code Stop".into(), timeout: 5 },
                HookSpec {
                    event: "UserPromptSubmit",
                    command: "'/bin/menvane' hook claude-code UserPromptSubmit".into(),
                    timeout: 10,
                },
            ]
        };
        upsert_hooks(&mut doc, &specs(), &ours).unwrap();
        upsert_hooks(&mut doc, &specs(), &ours).unwrap();
        assert_eq!(doc["model"], "opus");
        assert_eq!(doc["hooks"]["Stop"].as_array().unwrap().len(), 2, "hook do usuário + o nosso, sem duplicar");
        assert_eq!(doc["hooks"]["UserPromptSubmit"].as_array().unwrap().len(), 1);
        assert!(has_hooks(&doc, &ours));

        assert!(remove_hooks(&mut doc, &ours));
        assert_eq!(doc["hooks"]["Stop"][0]["hooks"][0]["command"], "notify-send pronto");
        assert!(doc["hooks"].get("UserPromptSubmit").is_none());
        assert!(!has_hooks(&doc, &ours));
    }

    #[test]
    fn recognizes_only_menvane_commands() {
        assert!(is_menvane_hook("'/home/u/.local/bin/menvane' hook claude-code Stop", "claude-code"));
        assert!(is_menvane_hook("menvane hook codex Stop", "codex"));
        assert!(!is_menvane_hook("python3 hook.py hook claude-code Stop", "claude-code"));
        assert!(!is_menvane_hook("'/bin/menvane' hook codex Stop", "claude-code"));
    }

    #[test]
    fn backup_is_taken_once() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        fs::write(&p, "{\"a\":1}").unwrap();
        let b = backup_once(&p).unwrap().unwrap();
        fs::write(&p, "{\"a\":2}").unwrap();
        backup_once(&p).unwrap();
        assert_eq!(fs::read_to_string(b).unwrap(), "{\"a\":1}");
    }
}
