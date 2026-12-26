//! One-time preset configuration delivery for v0.5.2.
//!
//! The NSIS installer writes `preset-request.json` into the application data
//! directory when the user opts in on the post-install Finish page:
//!
//! * no existing config: `mode = "fresh"`, applied as the initial configuration;
//! * existing config: `mode = "merge"`, merged so user settings, credentials and
//!   definitions are never lost (enforced here even if the request says fresh).
//!
//! On successful application this module writes `preset-applied.json`. The
//! installer checks that marker plus the user's explicit opt-out flag, so the
//! choice disappears only after a preset was actually loaded or explicitly
//! skipped. The preset itself never carries API credentials.

use std::fs;
use std::path::{Path, PathBuf};

use rustytext_core::config::validate_config;
use rustytext_core::model::{ConfigFile, Rule};
use rustytext_core::secrets::redact_config;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::credential_store;

pub const REQUEST_FILE_NAME: &str = "preset-request.json";
pub const APPLIED_FILE_NAME: &str = "preset-applied.json";
pub const PRESET_VERSION: &str = "0.5.2";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PresetMode {
    Fresh,
    Merge,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PresetRequest {
    pub version: String,
    pub mode: PresetMode,
    /// Defaults to `preset.json` next to `config.json`.
    #[serde(default)]
    pub preset_path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresetOutcome {
    pub mode: &'static str,
    pub merged: bool,
}

fn request_path(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(REQUEST_FILE_NAME)
}

fn applied_path(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(APPLIED_FILE_NAME)
}

fn write_applied_marker(config_path: &Path, outcome: PresetOutcome) -> Result<(), String> {
    let body = serde_json::json!({
        "version": PRESET_VERSION,
        "mode": outcome.mode,
        "merged": outcome.merged,
    });
    fs::write(applied_path(config_path), body.to_string())
        .map_err(|e| format!("写入预设完成标记失败：{e}"))
}

/// Credential-shaped field names, normalized to lowercase alphanumerics.
/// Covers every known API key plus defensive matches for unknown extra fields
/// carried through the flattened `extra` maps.
fn is_credential_key(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(
        normalized.as_str(),
        "apikey"
            | "apitoken"
            | "token"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "authtoken"
            | "authorization"
            | "secret"
            | "clientsecret"
            | "secretkey"
            | "secretaccesskey"
            | "password"
            | "credential"
            | "credentials"
    ) || normalized.ends_with("apikey")
        || normalized.ends_with("apisecret")
        || normalized.ends_with("accesstoken")
        || normalized.ends_with("refreshtoken")
        || normalized.ends_with("secretkey")
}

fn remove_credential_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|key, _| !is_credential_key(key));
            for child in map.values_mut() {
                remove_credential_fields(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                remove_credential_fields(item);
            }
        }
        _ => {}
    }
}

/// Remove every service credential from a preset: clear all known provider
/// keys and drop credential-shaped fields from unknown/flattened data so no
/// secret or credential slot can enter the preset or be merged into a user's
/// configuration.
fn strip_credentials(config: &mut ConfigFile) {
    let mut redacted = redact_config(config);
    if let Ok(mut value) = serde_json::to_value(&redacted) {
        remove_credential_fields(&mut value);
        if let Ok(clean) = serde_json::from_value(value) {
            redacted = clean;
        }
    }
    remove_credential_extra_from_config(&mut redacted);
    *config = redacted;
}

/// Fallback for flattened `extra` maps without a full JSON round-trip.
fn remove_credential_extra_from_config(config: &mut ConfigFile) {
    config.extra.retain(|key, _| !is_credential_key(key));
    for shortcut in config.shortcuts.values_mut() {
        shortcut.extra.retain(|key, _| !is_credential_key(key));
        for rule in &mut shortcut.rules {
            rule.extra.retain(|key, _| !is_credential_key(key));
        }
    }
    for group in &mut config.action_groups {
        group.extra.retain(|key, _| !is_credential_key(key));
        for action in &mut group.actions {
            action.extra.retain(|key, _| !is_credential_key(key));
        }
    }
}

fn rule_key(rule: &Rule) -> String {
    if !rule.id.is_empty() {
        format!("id:{}", rule.id)
    } else {
        format!("{}|{}|{}", rule.shortcut, rule.case, rule.action)
    }
}

fn append_rules(target: &mut Vec<Rule>, extra: &[Rule]) {
    let existing: std::collections::HashSet<String> = target.iter().map(rule_key).collect();
    for rule in extra {
        if !existing.contains(&rule_key(rule)) {
            target.push(rule.clone());
        }
    }
}

fn append_by_id<T, F>(target: &mut Vec<T>, extra: &[T], key: F)
where
    T: Clone,
    F: Fn(&T) -> &str,
{
    let existing: std::collections::HashSet<String> =
        target.iter().map(|x| key(x).to_string()).collect();
    for item in extra {
        if !existing.contains(key(item)) {
            target.push(item.clone());
        }
    }
}

/// Merge preset definitions and rule groups into the current configuration.
/// Current settings, credentials, existing definitions and rule order always
/// take precedence; only missing items are appended.
pub fn merge_preset(current: &ConfigFile, preset: &ConfigFile) -> ConfigFile {
    let mut merged = current.clone();

    append_by_id(&mut merged.prompts, &preset.prompts, |x| x.id.as_str());
    append_by_id(&mut merged.searchers, &preset.searchers, |x| x.id.as_str());
    append_by_id(&mut merged.scripts, &preset.scripts, |x| x.id.as_str());
    append_by_id(&mut merged.regexps, &preset.regexps, |x| x.id.as_str());
    append_by_id(&mut merged.predicates, &preset.predicates, |x| {
        x.id.as_str()
    });
    append_by_id(&mut merged.models, &preset.models, |x| x.id.as_str());

    for provider in &preset.providers {
        if merged.providers.iter().any(|p| p.name == provider.name) {
            continue;
        }
        let mut clean = provider.clone();
        clean.api_key.clear();
        merged.providers.push(clean);
    }
    for (name, value) in &preset.service_thinking {
        merged
            .service_thinking
            .entry(name.clone())
            .or_insert_with(|| *value);
    }

    for (group_name, preset_shortcut) in &preset.shortcuts {
        match merged.shortcuts.get_mut(group_name) {
            Some(existing) => append_rules(&mut existing.rules, &preset_shortcut.rules),
            None => {
                merged
                    .shortcuts
                    .insert(group_name.clone(), preset_shortcut.clone());
            }
        }
    }

    for preset_group in &preset.action_groups {
        match merged
            .action_groups
            .iter_mut()
            .find(|group| group.id == preset_group.id)
        {
            Some(existing) => {
                let present: std::collections::HashSet<String> =
                    existing.actions.iter().map(|a| a.action.clone()).collect();
                for action in &preset_group.actions {
                    if !present.contains(&action.action) {
                        existing.actions.push(action.clone());
                    }
                }
            }
            None => merged.action_groups.push(preset_group.clone()),
        }
    }

    merged
}

/// Load a preset file from disk, parse it and ensure it contains no secrets.
fn load_preset(path: &Path) -> Result<ConfigFile, String> {
    let text =
        fs::read_to_string(path).map_err(|_| format!("读取预设文件失败：{}", path.display()))?;
    let mut preset: ConfigFile =
        serde_json::from_str(&text).map_err(|e| format!("解析预设文件失败：{e}"))?;
    strip_credentials(&mut preset);
    if !validate_config(&preset).is_empty() {
        return Err("预设文件存在校验问题，已忽略".into());
    }
    Ok(preset)
}

/// Apply a pending installer preset request, if one exists. Always consumes
/// the request file so a failed or already-handled request cannot loop.
pub fn apply_pending_preset(config_path: &Path) -> Result<Option<PresetOutcome>, String> {
    let req_path = request_path(config_path);
    if !req_path.exists() {
        return Ok(None);
    }
    let result = apply_request(config_path, &req_path);
    let _ = fs::remove_file(&req_path);
    result
}

fn apply_request(config_path: &Path, req_path: &Path) -> Result<Option<PresetOutcome>, String> {
    let text = fs::read_to_string(req_path).map_err(|e| format!("读取预设请求失败：{e}"))?;
    let request: PresetRequest =
        serde_json::from_str(&text).map_err(|e| format!("解析预设请求失败：{e}"))?;
    if request.version != PRESET_VERSION {
        return Ok(None);
    }
    let preset_path = request.preset_path.unwrap_or_else(|| {
        config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("preset.json")
    });
    let preset = load_preset(&preset_path)?;
    let config_exists = config_path.exists()
        && fs::metadata(config_path)
            .map(|m| m.len() > 0)
            .unwrap_or(false);

    let (final_config, outcome) = if request.mode == PresetMode::Fresh && !config_exists {
        (
            preset,
            PresetOutcome {
                mode: "fresh",
                merged: false,
            },
        )
    } else {
        let current = credential_store::load_config_secure(config_path)?;
        (
            merge_preset(&current, &preset),
            PresetOutcome {
                mode: "merge",
                merged: true,
            },
        )
    };
    credential_store::save_config_secure(config_path, &final_config)?;
    write_applied_marker(config_path, outcome)?;
    Ok(Some(outcome))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustytext_core::model::{
        ActionGroup, CustomProvider, GroupAction, Script, ScriptLang, Shortcut,
    };
    use serde_json::json;

    fn sample_preset() -> ConfigFile {
        let mut cfg = ConfigFile {
            schema_version: 1,
            ..Default::default()
        };
        cfg.settings.long_press = true;
        cfg.scripts.push(Script {
            id: "preset-script".into(),
            lang: Some(ScriptLang::Javascript),
            script: "return data.selection;".into(),
            ..Default::default()
        });
        cfg.providers.push(CustomProvider {
            name: "FastAI".into(),
            base_url: "https://example.invalid".into(),
            api_key: "sk-should-never-be-used".into(),
        });
        let mut rules = Shortcut::default();
        rules.rules.push(Rule {
            id: "pr1".into(),
            action: "copy".into(),
            ..Default::default()
        });
        cfg.shortcuts.insert("MouseClick+MouseMove".into(), rules);
        cfg.action_groups.push(ActionGroup {
            id: "preset-group".into(),
            name: "预设分组".into(),
            actions: vec![GroupAction {
                action: "upper_case".into(),
                ..Default::default()
            }],
            ..Default::default()
        });
        cfg
    }

    #[test]
    fn bundled_preset_is_valid_and_secret_free() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/preset.json");
        let preset = load_preset(&path).expect("bundled preset must pass validation");
        assert!(!preset.scripts.is_empty());
        assert!(!preset.prompts.is_empty());
        assert!(preset.providers.iter().all(|p| p.api_key.is_empty()));
        assert!(preset.openai_api_key.is_empty());
        assert!(preset.deepseek_api_key.is_empty());
        assert!(preset.providers.is_empty());
        let explain = preset.prompts.iter().find(|p| p.id == "解释").unwrap();
        assert!(explain.provider.is_empty());
        let ask = preset.prompts.iter().find(|p| p.id == "提问").unwrap();
        assert!(ask.provider.is_empty());
        let actions: Vec<&str> = preset
            .shortcuts
            .get("MouseClick+MouseMove")
            .unwrap()
            .rules
            .iter()
            .map(|rule| rule.action.as_str())
            .collect();
        assert!(actions.contains(&"prompt-解释"));
        assert!(actions.contains(&"prompt-提问"));
    }

    fn contains_credential_key(value: &Value) -> bool {
        match value {
            Value::Object(map) => map
                .iter()
                .any(|(key, child)| is_credential_key(key) || contains_credential_key(child)),
            Value::Array(items) => items.iter().any(contains_credential_key),
            _ => false,
        }
    }

    #[test]
    fn bundled_preset_has_no_credential_fields() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/preset.json");
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("apiKey"),
            "preset must not contain apiKey fields"
        );
        assert!(
            !text.contains("api_key"),
            "preset must not contain api_key fields"
        );
        assert!(
            !text.contains("FastAI"),
            "preset must not carry the custom FastAI provider"
        );
        let value: Value = serde_json::from_str(&text).unwrap();
        assert!(!contains_credential_key(&value));
        for legacy in [
            "openrouterApiKey",
            "openaiApiKey",
            "anthropicApiKey",
            "geminiApiKey",
            "xaiApiKey",
            "deepseekApiKey",
        ] {
            assert!(
                value.get(legacy).is_none(),
                "unexpected credential field {legacy}"
            );
        }
    }

    #[test]
    fn strip_credentials_removes_known_and_unknown_secret_slots() {
        let mut preset = sample_preset();
        preset
            .extra
            .insert("accessToken".into(), json!("sk-extra-secret"));
        preset
            .extra
            .insert("customApiKey".into(), json!("sk-unknown"));
        preset.extra.insert("keepMe".into(), json!("metadata"));

        strip_credentials(&mut preset);

        assert!(preset.providers.iter().all(|p| p.api_key.is_empty()));
        assert!(preset.openrouter_api_key.is_empty());
        assert!(preset.openai_api_key.is_empty());
        assert!(preset.anthropic_api_key.is_empty());
        assert!(preset.gemini_api_key.is_empty());
        assert!(preset.xai_api_key.is_empty());
        assert!(preset.deepseek_api_key.is_empty());
        assert!(!contains_credential_key(
            &serde_json::to_value(&preset).unwrap()
        ));
        assert_eq!(preset.extra.get("keepMe"), Some(&json!("metadata")));
        let serialized = serde_json::to_string(&preset).unwrap();
        assert!(!serialized.contains("sk-should-never-be-used"));
        assert!(!serialized.contains("sk-extra-secret"));
        assert!(!serialized.contains("sk-unknown"));
    }

    #[test]
    fn merge_preset_keeps_user_settings_and_appends_missing_definitions() {
        let mut current = ConfigFile {
            schema_version: 1,
            ..Default::default()
        };
        current.settings.long_press = false;
        current.settings.toolbar_size = rustytext_core::model::ToolbarSize::Small;
        current.scripts.push(Script {
            id: "user-script".into(),
            script: "return 'user';".into(),
            ..Default::default()
        });
        let mut own_rules = Shortcut::default();
        own_rules.rules.push(Rule {
            id: "ur1".into(),
            action: "copy".into(),
            ..Default::default()
        });
        current
            .shortcuts
            .insert("MouseClick+MouseMove".into(), own_rules);

        let merged = merge_preset(&current, &sample_preset());
        assert!(!merged.settings.long_press);
        assert_eq!(
            merged.settings.toolbar_size,
            rustytext_core::model::ToolbarSize::Small
        );
        assert_eq!(merged.scripts.len(), 2);
        assert_eq!(merged.scripts[0].id, "user-script");
        assert_eq!(merged.scripts[1].id, "preset-script");
        assert_eq!(
            merged
                .shortcuts
                .get("MouseClick+MouseMove")
                .unwrap()
                .rules
                .len(),
            2
        );
        assert_eq!(merged.providers.len(), 1);
        assert!(merged.providers[0].api_key.is_empty());
        assert_eq!(merged.action_groups.len(), 1);
    }

    #[test]
    fn preset_request_is_consumed_and_respects_fresh_vs_merge() {
        let dir =
            std::env::temp_dir().join(format!("rustytext-preset-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.json");
        let preset_path = dir.join("preset.json");
        let req_path = request_path(&config_path);
        fs::write(
            &preset_path,
            serde_json::to_string(&sample_preset()).unwrap(),
        )
        .unwrap();

        // Fresh install: no config yet, preset becomes the initial config.
        fs::write(
            &req_path,
            json!({
                "version": PRESET_VERSION,
                "mode": "fresh"
            })
            .to_string(),
        )
        .unwrap();
        let outcome = apply_pending_preset(&config_path).unwrap().unwrap();
        assert_eq!(outcome.mode, "fresh");
        assert!(!outcome.merged);
        assert!(!req_path.exists());
        let loaded = credential_store::load_config_secure(&config_path).unwrap();
        assert!(loaded.settings.long_press);
        assert_eq!(loaded.providers[0].api_key, "");

        // Existing config: preset merges without overwriting user settings.
        let mut user = credential_store::load_config_secure(&config_path).unwrap();
        user.settings.long_press = false;
        user.scripts[0].id = "user-script".into();
        credential_store::save_config_secure(&config_path, &user).unwrap();
        fs::write(
            &req_path,
            json!({
                "version": PRESET_VERSION,
                "mode": "merge"
            })
            .to_string(),
        )
        .unwrap();
        let outcome = apply_pending_preset(&config_path).unwrap().unwrap();
        assert_eq!(outcome.mode, "merge");
        assert!(outcome.merged);
        assert!(!req_path.exists());
        let loaded = credential_store::load_config_secure(&config_path).unwrap();
        assert!(!loaded.settings.long_press);
        assert_eq!(loaded.scripts.len(), 2);
        assert_eq!(loaded.scripts[0].id, "user-script");

        // Stale version request is ignored and still consumed.
        fs::write(
            &req_path,
            json!({
                "version": "0.5.1",
                "mode": "fresh"
            })
            .to_string(),
        )
        .unwrap();
        assert!(apply_pending_preset(&config_path).unwrap().is_none());
        assert!(!req_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_config_always_merges_and_writes_applied_marker() {
        let dir = std::env::temp_dir().join(format!(
            "rustytext-preset-merge-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.json");
        let preset_path = dir.join("preset.json");
        let req_path = request_path(&config_path);
        let marker_path = applied_path(&config_path);
        fs::write(
            &preset_path,
            serde_json::to_string(&sample_preset()).unwrap(),
        )
        .unwrap();

        let mut user = ConfigFile {
            schema_version: 1,
            ..Default::default()
        };
        user.settings.long_press = false;
        user.openai_api_key = "sk-user-secret".into();
        user.scripts.push(Script {
            id: "user-script".into(),
            script: "return 'user';".into(),
            ..Default::default()
        });
        credential_store::save_config_secure(&config_path, &user).unwrap();

        // Even a fresh request must merge when config.json already exists.
        fs::write(
            &req_path,
            json!({
                "version": PRESET_VERSION,
                "mode": "fresh"
            })
            .to_string(),
        )
        .unwrap();
        let outcome = apply_pending_preset(&config_path).unwrap().unwrap();
        assert_eq!(outcome.mode, "merge");
        assert!(outcome.merged);
        assert!(!req_path.exists());

        let loaded = credential_store::load_config_secure(&config_path).unwrap();
        assert!(!loaded.settings.long_press);
        assert_eq!(loaded.openai_api_key, "sk-user-secret");
        assert_eq!(loaded.scripts.len(), 2);
        assert_eq!(loaded.scripts[0].id, "user-script");
        assert_eq!(loaded.scripts[1].id, "preset-script");

        let marker =
            serde_json::from_str::<serde_json::Value>(&fs::read_to_string(&marker_path).unwrap())
                .unwrap();
        assert_eq!(marker["version"], PRESET_VERSION);
        assert_eq!(marker["mode"], "merge");
        assert_eq!(marker["merged"], true);

        // No pending request left: a later launch does not re-apply.
        assert!(apply_pending_preset(&config_path).unwrap().is_none());
        assert!(marker_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
