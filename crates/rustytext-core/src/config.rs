//! Independent native configuration: schema validation, import report and
//! atomic persistence. This is a new file format under the new application's
//! own identifier; it never reads or rewrites the original/Lite `.settings.dat`.

use crate::constants::{
    validate_icon_id, ACTION_GROUP_MAX, ACTION_GROUP_NAME_MAX, APP_MARK, GROUP_ACTIONS_MAX, GROUP_MARK,
    LLM_PROVIDERS, MODEL_MARK, POPUP_CORNER_RADIUS_MAX, POPUP_CORNER_RADIUS_MIN,
    POPUP_FONT_SIZE_MAX, POPUP_FONT_SIZE_MIN, POPUP_OPACITY_MAX, POPUP_OPACITY_MIN, PREDICATE_MARK,
    PROMPT_MARK, REGEXP_MARK, SCRIPT_MARK, SEARCHER_BROWSER_MAX, SEARCHER_MARK,
    SETTINGS_CORNER_RADIUS_MAX, SETTINGS_CORNER_RADIUS_MIN, TOOLBAR_ACTION_COUNT_MAX,
    TOOLBAR_ACTION_COUNT_MIN, TOOLBAR_ANIMATION_DURATION_MAX, TOOLBAR_ANIMATION_DURATION_MIN,
    TOOLBAR_AUTO_HIDE_DELAY_MAX, TOOLBAR_AUTO_HIDE_DELAY_MIN, TOOLBAR_CORNER_RADIUS_MAX,
    TOOLBAR_CORNER_RADIUS_MIN, TOOLBAR_OPACITY_MAX, TOOLBAR_OPACITY_MIN,
    TOOLBAR_POSITION_OFFSET_MAX, TOOLBAR_POSITION_OFFSET_MIN, TOOLBAR_SCALE_MAX, TOOLBAR_SCALE_MIN,
    UNIFIED_CORNER_RADIUS_MAX, UNIFIED_CORNER_RADIUS_MIN,
};
use crate::matcher::{builtin_case, natural_prompt_value, PROGRAMMING_CASES};
use crate::model::{ConfigFile, NATURAL_CASES};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const CURRENT_SCHEMA_VERSION: u32 = 1;

pub const BUILTIN_ACTIONS: &[&str] = &[
    "copy",
    "cut",
    "paste",
    "open_urls",
    "open_paths",
    "camel_case",
    "pascal_case",
    "lower_case",
    "start_case",
    "upper_case",
    "snake_case",
    "kebab_case",
    "constant_case",
    "words",
    "reverse",
    "trim",
    "ltrim",
    "rtrim",
    "deburr",
    "escape",
    "unescape",
    "latex_to_omml",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub path: String,
    pub message: String,
}

impl ValidationIssue {
    fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

fn case_is_known(config: &ConfigFile, case: &str) -> Result<(), String> {
    if case.is_empty()
        || builtin_case(case).is_some()
        || NATURAL_CASES.iter().any(|(value, _)| *value == case)
        || PROGRAMMING_CASES.contains(&case)
        || case == "editor_jump_location"
        || crate::extensions::is_case(case)
    {
        return Ok(());
    }
    if let Some(id) = case.strip_prefix(REGEXP_MARK) {
        return if id.is_empty() {
            Err("regexp reference is empty".into())
        } else if config.regexps.iter().any(|r| r.id == id) {
            Ok(())
        } else {
            Err(format!("regexp '{id}' is not defined"))
        };
    }
    if let Some(id) = case.strip_prefix(MODEL_MARK) {
        return if id.is_empty() {
            Err("model reference is empty".into())
        } else if config.models.iter().any(|m| m.id == id) {
            Ok(())
        } else {
            Err(format!("model '{id}' is not defined"))
        };
    }
    if let Some(id) = case.strip_prefix(PREDICATE_MARK) {
        return if id.is_empty() {
            Err("predicate reference is empty".into())
        } else if config.predicates.iter().any(|p| p.id == id) {
            Ok(())
        } else {
            Err(format!("predicate '{id}' is not defined"))
        };
    }
    Err(format!("unknown case '{case}'"))
}

fn action_is_known(config: &ConfigFile, action: &str) -> Result<(), String> {
    if action.is_empty()
        || BUILTIN_ACTIONS.contains(&action)
        || action == "extension-editor-jump"
        || crate::extensions::is_action(action)
    {
        return Ok(());
    }
    if let Some(id) = action.strip_prefix(GROUP_MARK) {
        return if id.is_empty() {
            Err("action group reference is empty".into())
        } else if config.action_groups.iter().any(|group| group.id == id) {
            Ok(())
        } else {
            Err(format!("action group '{id}' is not defined"))
        };
    }
    if let Some(id) = action.strip_prefix(SCRIPT_MARK) {
        return if config.scripts.iter().any(|s| s.id == id) {
            Ok(())
        } else {
            Err(format!("script '{id}' is not defined"))
        };
    }
    if let Some(id) = action.strip_prefix(PROMPT_MARK) {
        return if config.prompts.iter().any(|p| p.id == id) {
            Ok(())
        } else {
            Err(format!("prompt '{id}' is not defined"))
        };
    }
    if let Some(id) = action.strip_prefix(SEARCHER_MARK) {
        return if config.searchers.iter().any(|s| s.id == id) {
            Ok(())
        } else {
            Err(format!("searcher '{id}' is not defined"))
        };
    }
    if let Some(id) = action.strip_prefix(APP_MARK) {
        return if id.is_empty() {
            Err("app reference is empty".into())
        } else if config.apps.iter().any(|app| app.id == id) {
            Ok(())
        } else {
            Err(format!("app '{id}' is not defined"))
        };
    }
    Err(format!("unknown action '{action}'"))
}

fn validate_action_groups(config: &ConfigFile, issues: &mut Vec<ValidationIssue>) {
    if config.action_groups.len() > ACTION_GROUP_MAX {
        issues.push(ValidationIssue::new(
            "actionGroups",
            format!("at most {ACTION_GROUP_MAX} action groups are allowed"),
        ));
    }
    let mut seen_ids = std::collections::BTreeSet::new();
    for (index, group) in config.action_groups.iter().enumerate() {
        let base = format!("actionGroups[{index}]");
        if group.id.is_empty() {
            issues.push(ValidationIssue::new(
                format!("{base}.id"),
                "action group id is empty".to_string(),
            ));
        } else if !seen_ids.insert(group.id.as_str()) {
            issues.push(ValidationIssue::new(
                format!("{base}.id"),
                format!("duplicate action group id '{}'", group.id),
            ));
        }
        let name_len = group.name.chars().count();
        if name_len == 0 || name_len > ACTION_GROUP_NAME_MAX {
            issues.push(ValidationIssue::new(
                format!("{base}.name"),
                format!("name must be 1..={ACTION_GROUP_NAME_MAX} characters"),
            ));
        }
        if let Some(icon) = group.icon.as_deref() {
            if let Err(message) = validate_icon_id(icon) {
                issues.push(ValidationIssue::new(format!("{base}.icon"), message));
            }
        }
        if group.actions.is_empty() || group.actions.len() > GROUP_ACTIONS_MAX {
            issues.push(ValidationIssue::new(
                format!("{base}.actions"),
                format!("action group must contain 1..={GROUP_ACTIONS_MAX} actions"),
            ));
        }
        let mut seen_actions = std::collections::BTreeSet::new();
        for (ai, item) in group.actions.iter().enumerate() {
            let item_base = format!("{base}.actions[{ai}]");
            if item.action.starts_with(GROUP_MARK) {
                issues.push(ValidationIssue::new(
                    format!("{item_base}.action"),
                    "nested action groups are not allowed".to_string(),
                ));
            } else if let Err(message) = action_is_known(config, &item.action) {
                issues.push(ValidationIssue::new(format!("{item_base}.action"), message));
            }
            if !item.action.is_empty() && !seen_actions.insert(item.action.as_str()) {
                issues.push(ValidationIssue::new(
                    format!("{item_base}.action"),
                    format!("duplicate action '{}' in group", item.action),
                ));
            }
            if let Some(icon) = item.icon.as_deref() {
                if let Err(message) = validate_icon_id(icon) {
                    issues.push(ValidationIssue::new(format!("{item_base}.icon"), message));
                }
            }
            if item
                .label
                .as_deref()
                .is_some_and(|label| label.chars().count() > ACTION_GROUP_NAME_MAX)
            {
                issues.push(ValidationIssue::new(
                    format!("{item_base}.label"),
                    format!("label exceeds {ACTION_GROUP_NAME_MAX} characters"),
                ));
            }
        }
    }
}

/// Validate a complete configuration and report every problem instead of
/// silently dropping rules.
pub fn validate_config(config: &ConfigFile) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    if config.schema_version != CURRENT_SCHEMA_VERSION {
        issues.push(ValidationIssue::new(
            "schemaVersion",
            format!(
                "expected {CURRENT_SCHEMA_VERSION}, found {}",
                config.schema_version
            ),
        ));
    }

    validate_action_groups(config, &mut issues);

    for (shortcut, section) in &config.shortcuts {
        if let Err(message) = action_is_known(config, "") {
            issues.push(ValidationIssue::new(shortcut, message));
        }
        let mut seen_ids = std::collections::BTreeSet::new();
        for (index, rule) in section.rules.iter().enumerate() {
            let base = format!("shortcuts.{shortcut}.rules[{index}]");
            if !rule.id.is_empty() && !seen_ids.insert(rule.id.clone()) {
                issues.push(ValidationIssue::new(
                    format!("{base}.id"),
                    format!("duplicate rule id '{}'", rule.id),
                ));
            }
            if let Err(message) = case_is_known(config, &rule.case) {
                issues.push(ValidationIssue::new(format!("{base}.case"), message));
            }
            if let Err(message) = action_is_known(config, &rule.action) {
                issues.push(ValidationIssue::new(format!("{base}.action"), message));
            }
            if let Some(icon) = rule.icon.as_deref() {
                if let Err(message) = validate_icon_id(icon) {
                    issues.push(ValidationIssue::new(format!("{base}.icon"), message));
                }
            }
        }
    }

    for (index, prompt) in config.prompts.iter().enumerate() {
        let base = format!("prompts[{index}]");
        if !prompt.provider.is_empty() && prompt.model.is_empty() {
            issues.push(ValidationIssue::new(
                base.clone(),
                "prompt requires model when provider is set".to_string(),
            ));
        }
        if prompt.target_language.as_deref() == Some("") {
            issues.push(ValidationIssue::new(
                format!("{base}.targetLanguage"),
                "请选择翻译目标语言".to_string(),
            ));
        }
        if prompt.choose_translation_target && prompt.translation_pair.is_some() {
            issues.push(ValidationIssue::new(
                format!("{base}.chooseTranslationTarget"),
                "发送前选择目标语言仅适用于单向翻译".to_string(),
            ));
        }
        if let Some([first, second]) = &prompt.translation_pair {
            if first == second
                || natural_prompt_value(first).is_none()
                || natural_prompt_value(second).is_none()
            {
                issues.push(ValidationIssue::new(
                    format!("{base}.translationPair"),
                    "互译需要选择两种不同的受支持语言".to_string(),
                ));
            }
            if prompt
                .target_language
                .as_deref()
                .is_some_and(|target| !target.is_empty())
            {
                issues.push(ValidationIssue::new(
                    format!("{base}.translationPair"),
                    "单向翻译和互译不能同时启用".to_string(),
                ));
            }
        }
        if !prompt.provider.is_empty() && !LLM_PROVIDERS.contains(&prompt.provider.as_str()) {
            // Custom providers are allowed by the product; this is informational only.
            let _ = &prompt.provider;
        }
        if let Some(icon) = prompt.icon.as_deref() {
            if let Err(message) = validate_icon_id(icon) {
                issues.push(ValidationIssue::new(format!("{base}.icon"), message));
            }
        }
    }

    for (index, searcher) in config.searchers.iter().enumerate() {
        if searcher.url.trim().is_empty() {
            issues.push(ValidationIssue::new(
                format!("searchers[{index}].url"),
                "search URL template is empty".to_string(),
            ));
        }
        if let Some(browser) = searcher.browser.as_deref() {
            if browser.trim().len() > SEARCHER_BROWSER_MAX {
                issues.push(ValidationIssue::new(
                    format!("searchers[{index}].browser"),
                    format!("browser exceeds {SEARCHER_BROWSER_MAX} characters"),
                ));
            } else if browser.chars().any(|c| c.is_control()) {
                issues.push(ValidationIssue::new(
                    format!("searchers[{index}].browser"),
                    "browser contains invalid control characters".to_string(),
                ));
            }
        }
    }

    let mut seen_apps = std::collections::BTreeSet::new();
    for (index, app) in config.apps.iter().enumerate() {
        let base = format!("apps[{index}]");
        if app.id.trim().is_empty() {
            issues.push(ValidationIssue::new(format!("{base}.id"), "应用标识不能为空"));
        } else if !seen_apps.insert(app.id.as_str()) {
            issues.push(ValidationIssue::new(
                format!("{base}.id"),
                format!("duplicate app id '{}'", app.id),
            ));
        }
        if app.target.trim().is_empty() {
            issues.push(ValidationIssue::new(format!("{base}.target"), "应用目标不能为空"));
        }
        if let Some(icon) = app.icon.as_deref() {
            if let Err(message) = validate_icon_id(icon) {
                issues.push(ValidationIssue::new(format!("{base}.icon"), message));
            }
        }
    }

    let settings = &config.settings;
    if !(TOOLBAR_ACTION_COUNT_MIN..=TOOLBAR_ACTION_COUNT_MAX)
        .contains(&settings.toolbar_action_count)
    {
        issues.push(ValidationIssue::new(
            "settings.toolbarActionCount",
            format!("must be within {TOOLBAR_ACTION_COUNT_MIN}..={TOOLBAR_ACTION_COUNT_MAX}"),
        ));
    }
    for (name, value) in [
        ("toolbarPositionOffsetX", settings.toolbar_position_offset_x),
        ("toolbarPositionOffsetY", settings.toolbar_position_offset_y),
    ] {
        if !(TOOLBAR_POSITION_OFFSET_MIN..=TOOLBAR_POSITION_OFFSET_MAX).contains(&value) {
            issues.push(ValidationIssue::new(
                format!("settings.{name}"),
                format!(
                    "must be within {TOOLBAR_POSITION_OFFSET_MIN}..={TOOLBAR_POSITION_OFFSET_MAX}"
                ),
            ));
        }
    }
    if !(TOOLBAR_AUTO_HIDE_DELAY_MIN..=TOOLBAR_AUTO_HIDE_DELAY_MAX)
        .contains(&settings.toolbar_auto_hide_delay)
    {
        issues.push(ValidationIssue::new(
            "settings.toolbarAutoHideDelay",
            format!("must be within {TOOLBAR_AUTO_HIDE_DELAY_MIN}..={TOOLBAR_AUTO_HIDE_DELAY_MAX}"),
        ));
    }
    for (name, value, min, max) in [
        (
            "unifiedCornerRadius",
            settings.unified_corner_radius,
            UNIFIED_CORNER_RADIUS_MIN,
            UNIFIED_CORNER_RADIUS_MAX,
        ),
        (
            "settingsCornerRadius",
            settings.settings_corner_radius,
            SETTINGS_CORNER_RADIUS_MIN,
            SETTINGS_CORNER_RADIUS_MAX,
        ),
        (
            "toolbarCornerRadius",
            settings.toolbar_corner_radius,
            TOOLBAR_CORNER_RADIUS_MIN,
            TOOLBAR_CORNER_RADIUS_MAX,
        ),
        (
            "toolbarOpacity",
            settings.toolbar_opacity,
            TOOLBAR_OPACITY_MIN,
            TOOLBAR_OPACITY_MAX,
        ),
        (
            "toolbarScale",
            settings.toolbar_scale,
            TOOLBAR_SCALE_MIN,
            TOOLBAR_SCALE_MAX,
        ),
        (
            "toolbarAnimationDuration",
            settings.toolbar_animation_duration,
            TOOLBAR_ANIMATION_DURATION_MIN,
            TOOLBAR_ANIMATION_DURATION_MAX,
        ),
        (
            "popupCornerRadius",
            settings.popup_corner_radius,
            POPUP_CORNER_RADIUS_MIN,
            POPUP_CORNER_RADIUS_MAX,
        ),
        (
            "popupOpacity",
            settings.popup_opacity,
            POPUP_OPACITY_MIN,
            POPUP_OPACITY_MAX,
        ),
        (
            "popupFontSize",
            settings.popup_font_size,
            POPUP_FONT_SIZE_MIN,
            POPUP_FONT_SIZE_MAX,
        ),
    ] {
        if !(min..=max).contains(&value) {
            issues.push(ValidationIssue::new(
                format!("settings.{name}"),
                format!("must be within {min}..={max}"),
            ));
        }
    }
    if !settings.app_icon_path.is_empty() {
        if !settings
            .app_icon_path
            .to_ascii_lowercase()
            .ends_with(".ico")
        {
            issues.push(ValidationIssue::new(
                "settings.appIconPath",
                "must be a .ico file",
            ));
        }
        if settings.app_icon_path.len() > 4096 {
            issues.push(ValidationIssue::new(
                "settings.appIconPath",
                "must be at most 4096 characters",
            ));
        }
    }
    if !(500..=2000).contains(&settings.long_press_duration) {
        issues.push(ValidationIssue::new(
            "settings.longPressDuration",
            "must be within 500..=2000",
        ));
    }
    if settings.history_size < 0 {
        issues.push(ValidationIssue::new(
            "settings.historySize",
            "must not be negative",
        ));
    }
    if settings.editor_project_path.chars().count() > 4096 {
        issues.push(ValidationIssue::new(
            "settings.editorProjectPath",
            "must be at most 4096 characters",
        ));
    }
    if settings.editor_code_path.chars().count() > 4096 {
        issues.push(ValidationIssue::new(
            "settings.editorCodePath",
            "must be at most 4096 characters",
        ));
    }
    issues
}

pub fn default_config() -> ConfigFile {
    ConfigFile {
        schema_version: CURRENT_SCHEMA_VERSION,
        ..Default::default()
    }
}

/// Remove the old editor jump registration while keeping editor preferences
/// and unrelated custom rules. Called for both on-disk and imported profiles.
fn migrate_legacy_editor_preset(config: &mut ConfigFile) {
    const OLD_CASE: &str = "regexp-代码位置（文件:行[:列]）";
    config.extra.remove("editorJumpPresetAdded");
    for group in config.shortcuts.values_mut() {
        group.rules.retain(|rule| rule.action != "go_to_location");
    }
    let still_used = config
        .shortcuts
        .values()
        .any(|group| group.rules.iter().any(|rule| rule.case == OLD_CASE));
    if !still_used {
        config.regexps.retain(|item| {
            item.id != "代码位置（文件:行[:列]）" || item.pattern != crate::location::PATTERN
        });
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportReport {
    pub config: ConfigFile,
    pub issues: Vec<ValidationIssue>,
    pub accepted: bool,
}

/// Older configurations only had the three `toolbarSize` presets. When the
/// new continuous `toolbarScale` field is absent, carry the old choice over so
/// upgrading does not silently reset the toolbar size.
fn migrate_legacy_toolbar_scale(config: &mut ConfigFile, json_text: &str) {
    let value = match serde_json::from_str::<serde_json::Value>(json_text) {
        Ok(value) => value,
        Err(_) => return,
    };
    let settings = match value.get("settings") {
        Some(settings) => settings,
        None => return,
    };
    if settings.get("toolbarScale").is_some() {
        return;
    }
    let preset = match settings.get("toolbarSize").and_then(|v| v.as_str()) {
        Some(preset) => preset,
        None => return,
    };
    config.settings.toolbar_scale = match preset {
        "small" => 88,
        "large" => 112,
        _ => 100,
    };
}

/// Parse an import JSON document. Unknown fields are preserved by the model's
/// flatten maps; validation issues are returned so the UI can show exactly
/// which rules would be disabled rather than dropping them silently.
pub fn import_config(json_text: &str) -> Result<ImportReport, String> {
    let mut config: ConfigFile =
        serde_json::from_str(json_text).map_err(|e| format!("invalid config JSON: {e}"))?;
    migrate_legacy_toolbar_scale(&mut config, json_text);
    migrate_legacy_editor_preset(&mut config);
    if config.schema_version == 0 {
        // Documents without a version are likely legacy exports; do not guess.
        config.schema_version = 0;
    }
    let issues = validate_config(&config);
    let accepted = issues.is_empty();
    Ok(ImportReport {
        config,
        issues,
        accepted,
    })
}

/// Load configuration or return a default when the file does not exist.
pub fn load_config(path: &Path) -> Result<ConfigFile, String> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let mut config: ConfigFile =
                serde_json::from_str(&text).map_err(|e| format!("config parse failed: {e}"))?;
            migrate_legacy_toolbar_scale(&mut config, &text);
            migrate_legacy_editor_preset(&mut config);
            Ok(config)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(default_config()),
        Err(err) => Err(format!("config read failed: {err}")),
    }
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "config.json".into());
    name.push(format!(".tmp-{}", std::process::id()));
    path.with_file_name(name)
}

/// Write configuration atomically: temp file in the same directory, fsync, rename.
pub fn save_config_atomic(path: &Path, config: &ConfigFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("config directory failed: {e}"))?;
    }
    let text =
        serde_json::to_string_pretty(config).map_err(|e| format!("serialize failed: {e}"))?;
    let temp = temp_path_for(path);
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(text.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result.map_err(|e| format!("config write failed: {e}"))
}

/// Serialize a configuration document for export.
///
/// Secrets (provider API keys, custom provider keys) are omitted unless
/// `include_secrets` is explicitly true. Storage via [`save_config_atomic`]
/// keeps the full document; imports/exports and diagnostics default to the
/// redacted form.
pub fn export_config_json(config: &ConfigFile, include_secrets: bool) -> Result<String, String> {
    let redacted;
    let out = if include_secrets {
        config
    } else {
        redacted = crate::secrets::redact_config(config);
        &redacted
    };
    serde_json::to_string_pretty(out).map_err(|e| format!("serialize failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AppearanceMode, CustomProvider, Prompt, Rule, Searcher, Shortcut, ToolbarAnimation,
        ToolbarSize,
    };

    #[test]
    fn default_config_is_valid() {
        let config = default_config();
        assert!(validate_config(&config).is_empty());
        assert_eq!(config.settings.toolbar_size, ToolbarSize::Medium);
        assert_eq!(config.settings.app_icon_path, "");
        assert_eq!(config.settings.toolbar_scale, 100);
        assert_eq!(config.settings.toolbar_scale_factor(), 1.0);
        assert_eq!(config.settings.toolbar_corner_radius, 8);
        assert_eq!(config.settings.settings_corner_radius, 8);
        assert_eq!(config.settings.toolbar_opacity, 95);
        assert_eq!(config.settings.toolbar_animation, ToolbarAnimation::Fly);
        assert_eq!(config.settings.toolbar_animation_duration, 100);
        assert_eq!(config.settings.popup_corner_radius, 8);
        assert_eq!(config.settings.popup_opacity, 100);
        assert_eq!(config.settings.popup_font_size, 14);
        assert!(!config.settings.popup_line_wrapping);
    }

    #[test]
    fn legacy_toolbar_preset_maps_to_continuous_scale() {
        let report =
            import_config(r#"{"schemaVersion":1,"settings":{"toolbarSize":"large"}}"#).unwrap();
        assert_eq!(report.config.settings.toolbar_scale, 112);

        let report = import_config(
            r#"{"schemaVersion":1,"settings":{"toolbarSize":"small","toolbarScale":150}}"#,
        )
        .unwrap();
        assert_eq!(report.config.settings.toolbar_scale, 150);
    }

    #[test]
    fn unified_corners_preserve_legacy_values_and_round_trip() {
        let mut legacy = serde_json::to_value(default_config()).unwrap();
        let settings = legacy["settings"].as_object_mut().unwrap();
        settings.remove("useUnifiedCornerRadius");
        settings.remove("unifiedCornerRadius");
        settings.insert("toolbarCornerRadius".into(), 21.into());
        settings.insert("popupCornerRadius".into(), 5.into());
        let mut config: ConfigFile = serde_json::from_value(legacy).unwrap();
        assert_eq!(config.settings.active_unified_corner_radius(), None);
        assert_eq!(config.settings.effective_toolbar_corner_radius(), 21);
        assert_eq!(config.settings.effective_popup_corner_radius(), 5);
        assert_eq!(config.settings.effective_settings_corner_radius(), 8);

        config.settings.use_unified_corner_radius = true;
        config.settings.unified_corner_radius = 0;
        let report = import_config(&export_config_json(&config, false).unwrap()).unwrap();
        assert!(report.accepted);
        let mut restored = report.config;
        assert_eq!(restored.settings.active_unified_corner_radius(), Some(0));
        assert_eq!(restored.settings.effective_toolbar_corner_radius(), 0);
        assert_eq!(restored.settings.effective_popup_corner_radius(), 0);
        assert_eq!(restored.settings.effective_settings_corner_radius(), 0);

        restored.settings.use_unified_corner_radius = false;
        assert_eq!(restored.settings.effective_toolbar_corner_radius(), 21);
        assert_eq!(restored.settings.effective_popup_corner_radius(), 5);
        assert_eq!(restored.settings.effective_settings_corner_radius(), 8);
        restored.settings.unified_corner_radius = UNIFIED_CORNER_RADIUS_MAX + 1;
        assert!(validate_config(&restored)
            .iter()
            .any(|issue| issue.path == "settings.unifiedCornerRadius"));
    }

    #[test]
    fn appearance_defaults_for_old_configs_and_round_trips() {
        let mut old = serde_json::to_value(default_config()).unwrap();
        old["settings"]
            .as_object_mut()
            .unwrap()
            .remove("appearanceMode");
        let mut config: ConfigFile = serde_json::from_value(old).unwrap();
        assert_eq!(config.settings.appearance_mode, AppearanceMode::System);

        for (mode, value, resolved) in [
            (AppearanceMode::System, "system", [false, true]),
            (AppearanceMode::Light, "light", [false, false]),
            (AppearanceMode::Dark, "dark", [true, true]),
        ] {
            config.settings.appearance_mode = mode;
            let json = export_config_json(&config, false).unwrap();
            let raw: serde_json::Value = serde_json::from_str(&json).unwrap();
            let report = import_config(&json).unwrap();
            assert!(report.accepted);
            assert_eq!(raw["settings"]["appearanceMode"], value);
            let restored = report.config.settings.appearance_mode;
            assert_eq!(restored, mode);
            assert_eq!([restored.is_dark(false), restored.is_dark(true)], resolved);
        }
    }

    #[test]
    fn translation_target_can_be_chosen_later_without_a_preset() {
        let mut config = default_config();
        config.prompts.push(Prompt {
            id: "Translate".into(),
            provider: "ollama".into(),
            model: "example".into(),
            choose_translation_target: true,
            ..Default::default()
        });
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json["prompts"][0]["chooseTranslationTarget"], true);
        let mut restored: ConfigFile = serde_json::from_value(json).unwrap();
        assert!(restored.prompts[0].choose_translation_target);
        assert!(restored.prompts[0].target_language.is_none());
        assert!(validate_config(&restored).is_empty());
        restored.prompts[0].translation_pair = Some(["zh".into(), "en".into()]);
        assert!(validate_config(&restored)
            .iter()
            .any(|e| e.path == "prompts[0].chooseTranslationTarget"));
    }

    #[test]
    fn translation_pair_round_trips_and_rejects_invalid_choices() {
        let mut cfg = default_config();
        cfg.prompts.push(Prompt {
            id: "mutual-translation".into(),
            provider: "ollama".into(),
            model: "test".into(),
            prompt: "{{selection}}".into(),
            translation_pair: Some(["zh".into(), "en".into()]),
            ..Prompt::default()
        });
        let report = import_config(&export_config_json(&cfg, false).unwrap()).unwrap();
        assert!(report.accepted);
        assert_eq!(
            report.config.prompts[0].translation_pair,
            cfg.prompts[0].translation_pair
        );
        for pair in [["zh", "zh"], ["zh", "xx"], ["", "en"]] {
            cfg.prompts[0].translation_pair = Some(pair.map(str::to_string));
            assert!(validate_config(&cfg)
                .iter()
                .any(|i| i.path == "prompts[0].translationPair"));
        }
        cfg.prompts[0].translation_pair = Some(["zh".into(), "en".into()]);
        cfg.prompts[0].target_language = Some("zh".into());
        assert!(validate_config(&cfg)
            .iter()
            .any(|i| i.path == "prompts[0].translationPair"));
    }

    #[test]
    fn legacy_empty_translation_target_stays_disabled() {
        let config = import_config(
            r#"{"schemaVersion":1,"prompts":[{"id":"plain","provider":"ollama","model":"test","targetLanguage":""}]}"#,
        )
        .unwrap();
        assert!(config.accepted, "{:?}", config.issues);
        assert!(config.config.prompts[0].target_language.is_none());
        assert!(config.config.prompts[0].translation_pair.is_none());
    }

    #[test]
    fn import_preserves_unknown_fields_and_reports_issues() {
        let json = r#"{
            "schemaVersion": 1,
            "futureTopLevel": {"keep": true},
            "shortcuts": {
                "Meta+Shift+KeyA": {
                    "mode": "toolbar",
                    "futureShortcutField": 7,
                    "rules": [
                        {"id": "r1", "shortcut": "Meta+Shift+KeyA", "case": "numbers", "action": "copy", "futureRuleField": "x"},
                        {"id": "r2", "shortcut": "Meta+Shift+KeyA", "case": "regexp-missing", "action": "prompt-missing"},
                        {"id": "r3", "shortcut": "Meta+Shift+KeyA", "case": "not-a-case", "action": "not-an-action"}
                    ]
                }
            }
        }"#;
        let report = import_config(json).unwrap();
        assert!(!report.accepted);
        assert_eq!(report.issues.len(), 4);
        assert_eq!(report.config.extra["futureTopLevel"]["keep"], true);
        let section = &report.config.shortcuts["Meta+Shift+KeyA"];
        assert_eq!(section.extra["futureShortcutField"], 7);
        assert_eq!(section.rules[0].extra["futureRuleField"], "x");
        assert_eq!(section.rules.len(), 3, "rules must not be dropped");
        // Re-serialization keeps unknown fields.
        let round = serde_json::to_value(&report.config).unwrap();
        assert_eq!(round["futureTopLevel"]["keep"], true);
        assert_eq!(
            round["shortcuts"]["Meta+Shift+KeyA"]["rules"][1]["case"],
            "regexp-missing"
        );
    }

    #[test]
    fn import_rejects_malformed_json_and_unknown_schema() {
        assert!(import_config("{bad").is_err());
        let report = import_config("{}").unwrap();
        assert!(!report.accepted);
        assert!(report.issues.iter().any(|i| i.path == "schemaVersion"));
    }

    #[test]
    fn validation_checks_ranges_references_and_duplicate_rule_ids() {
        let mut config = default_config();
        config.settings.toolbar_action_count = 99;
        config.settings.toolbar_position_offset_x = -999;
        config.settings.toolbar_auto_hide_delay = 0;
        config.settings.toolbar_corner_radius = 99;
        config.settings.toolbar_opacity = 5;
        config.settings.toolbar_animation_duration = 500;
        config.settings.toolbar_scale = 5;
        config.settings.app_icon_path = "C:\\icon.png".into();
        config.settings.settings_corner_radius = 99;
        config.settings.popup_corner_radius = 30;
        config.settings.popup_opacity = 5;
        config.settings.popup_font_size = 30;
        config.settings.history_size = -1;
        config.prompts.push(Prompt {
            id: "p1".into(),
            provider: "openai".into(),
            model: "m".into(),
            ..Default::default()
        });
        config.searchers.push(Searcher {
            id: "s1".into(),
            url: "https://e/?q={{selection}}".into(),
            ..Default::default()
        });
        config.shortcuts.insert(
            "Meta+KeyK".into(),
            Shortcut {
                rules: vec![
                    Rule {
                        id: "dup".into(),
                        case: "numbers".into(),
                        action: "prompt-p1".into(),
                        ..Default::default()
                    },
                    Rule {
                        id: "dup".into(),
                        case: "predicate-missing".into(),
                        action: "searcher-s1".into(),
                        ..Default::default()
                    },
                    Rule {
                        id: "r3".into(),
                        case: "model-missing".into(),
                        action: "script-missing".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        let issues = validate_config(&config);
        for needle in [
            "toolbarActionCount",
            "toolbarPositionOffsetX",
            "toolbarAutoHideDelay",
            "toolbarCornerRadius",
            "toolbarOpacity",
            "toolbarAnimationDuration",
            "toolbarScale",
            "appIconPath",
            "settingsCornerRadius",
            "popupCornerRadius",
            "popupOpacity",
            "popupFontSize",
            "historySize",
            "duplicate rule id",
            "predicate 'missing' is not defined",
            "model 'missing' is not defined",
            "script 'missing' is not defined",
        ] {
            assert!(
                issues
                    .iter()
                    .any(|i| i.message.contains(needle) || i.path.contains(needle)),
                "missing issue: {needle}; got {issues:?}"
            );
        }
    }

    #[test]
    fn validation_accepts_supported_custom_icons_and_rejects_others() {
        let mut config = default_config();
        config.shortcuts.insert(
            "Meta+KeyK".into(),
            Shortcut {
                rules: vec![Rule {
                    id: "r".into(),
                    case: "numbers".into(),
                    action: "copy".into(),
                    icon: Some("custom:C:\\icons\\star.png".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        config.prompts.push(Prompt {
            id: "p".into(),
            provider: "openai".into(),
            model: "m".into(),
            icon: Some("custom:C:\\icons\\star.jpg".into()),
            ..Default::default()
        });
        let issues = validate_config(&config);
        assert!(
            !issues
                .iter()
                .any(|issue| issue.path == "shortcuts.Meta+KeyK.rules[0].icon"),
            "supported custom icon should pass: {issues:?}"
        );
        assert!(
            issues.iter().any(|issue| issue.path == "prompts[0].icon"),
            "unsupported custom icon extension should be reported: {issues:?}"
        );

        config.prompts[0].icon = Some("custom:C:\\icons\\star.svg".into());
        assert!(validate_config(&config).is_empty());
    }

    #[test]
    fn searcher_browser_validation_rejects_overlong_and_control_values() {
        let mut config = default_config();
        config.searchers.push(crate::model::Searcher {
            id: "web".into(),
            url: "https://example.com/?q={{selection}}".into(),
            browser: Some("msedge".into()),
            ..Default::default()
        });
        assert!(validate_config(&config).is_empty());
        config.searchers[0].browser = Some("a".repeat(SEARCHER_BROWSER_MAX + 1));
        assert!(validate_config(&config)
            .iter()
            .any(|issue| issue.path == "searchers[0].browser"));
        config.searchers[0].browser = Some("chrome\n".into());
        assert!(validate_config(&config)
            .iter()
            .any(|issue| issue.path == "searchers[0].browser"));
    }

    #[test]
    fn empty_prompt_provider_is_allowed_but_chosen_provider_requires_model() {
        let mut config = default_config();
        config.prompts.push(Prompt {
            id: "unconfigured".into(),
            provider: "".into(),
            model: "".into(),
            ..Default::default()
        });
        config.prompts.push(Prompt {
            id: "custom".into(),
            provider: "my-local".into(),
            model: "m".into(),
            ..Default::default()
        });
        assert!(validate_config(&config).is_empty());

        config.prompts.push(Prompt {
            id: "missing-model".into(),
            provider: "openai".into(),
            model: "".into(),
            ..Default::default()
        });
        let issues = validate_config(&config);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].path, "prompts[2]");
    }

    #[test]
    fn atomic_save_and_load_roundtrip_and_missing_file_defaults() {
        let dir = std::env::temp_dir().join(format!(
            "rustytext-native-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("config.json");
        assert_eq!(load_config(&path).unwrap(), default_config());

        let mut config = default_config();
        config.settings.enabled = false;
        config.shortcuts.insert(
            "Meta+Shift+KeyT".into(),
            Shortcut {
                rules: vec![Rule {
                    id: "r".into(),
                    case: "numbers".into(),
                    action: "copy".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        save_config_atomic(&path, &config).unwrap();
        assert!(path.exists());
        assert_eq!(load_config(&path).unwrap(), config);

        // No temp files left behind.
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_omits_secrets_by_default_and_keeps_them_when_requested() {
        let mut config = ConfigFile {
            openai_api_key: "sk-openai-secret".into(),
            openrouter_api_key: "sk-openrouter-secret".into(),
            ..ConfigFile::default()
        };
        config.providers.push(CustomProvider {
            name: "local".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            api_key: "sk-local-secret".into(),
        });
        let redacted = export_config_json(&config, false).unwrap();
        assert!(redacted.contains("http://127.0.0.1:8080/v1"));
        assert!(!redacted.contains("sk-openai-secret"));
        assert!(!redacted.contains("sk-openrouter-secret"));
        assert!(!redacted.contains("sk-local-secret"));
        let full = export_config_json(&config, true).unwrap();
        assert!(full.contains("sk-openai-secret"));
        assert!(full.contains("sk-local-secret"));
        // Storage keeps the full document.
        let stored = serde_json::to_string(&config).unwrap();
        assert!(stored.contains("sk-openai-secret"));
    }

    #[test]
    fn legacy_editor_preset_is_removed_on_import() {
        let mut config = default_config();
        assert!(!BUILTIN_ACTIONS.contains(&"go_to_location"));
        assert!(config.regexps.is_empty());
        config.settings.editor_code_path = r"D:\Apps\notepad++.exe".into();
        config
            .extra
            .insert("editorJumpPresetAdded".into(), true.into());
        config.regexps.push(crate::model::Regexp {
            id: "代码位置（文件:行[:列]）".into(),
            pattern: crate::location::PATTERN.into(),
            ..Default::default()
        });
        let shortcut = crate::constants::DRAG_SHORTCUT;
        config.shortcuts.insert(
            shortcut.into(),
            crate::model::Shortcut {
                mode: crate::model::ExecutionMode::Quiet,
                rules: vec![
                    crate::model::Rule {
                        id: "old-jump".into(),
                        shortcut: shortcut.into(),
                        case: "regexp-代码位置（文件:行[:列]）".into(),
                        action: "go_to_location".into(),
                        ..Default::default()
                    },
                    crate::model::Rule {
                        id: "copy".into(),
                        shortcut: shortcut.into(),
                        action: "copy".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        let report = import_config(&serde_json::to_string(&config).unwrap()).unwrap();
        assert!(report.accepted, "{:?}", report.issues);
        assert!(!report.config.extra.contains_key("editorJumpPresetAdded"));
        assert!(report.config.regexps.is_empty());
        assert_eq!(
            report.config.settings.editor_code_path,
            config.settings.editor_code_path
        );
        let group = &report.config.shortcuts[shortcut];
        assert_eq!(group.mode, crate::model::ExecutionMode::Quiet);
        assert_eq!(group.rules.len(), 1);
        assert_eq!(group.rules[0].action, "copy");

        // A normal rule referring to the legacy pattern is still a custom rule.
        config.shortcuts.get_mut(shortcut).unwrap().rules[1].case =
            "regexp-代码位置（文件:行[:列]）".into();
        migrate_legacy_editor_preset(&mut config);
        assert_eq!(config.regexps.len(), 1);
    }

    #[test]
    fn action_group_validation_catches_broken_references_and_nesting() {
        use crate::model::{ActionGroup, GroupAction};
        let mut config = default_config();
        config.shortcuts.insert(
            "MouseClick+MouseMove".into(),
            Shortcut {
                rules: vec![Rule {
                    action: "group-code".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        // Missing group definition.
        assert!(validate_config(&config)
            .iter()
            .any(|issue| issue.path == "shortcuts.MouseClick+MouseMove.rules[0].action"));
        config.action_groups.push(ActionGroup {
            id: "code".into(),
            name: "代码处理组".into(),
            actions: vec![GroupAction {
                action: "trim".into(),
                clipboard: Some(true),
                ..Default::default()
            }],
            ..Default::default()
        });
        assert!(validate_config(&config).is_empty());

        // Duplicate id, empty name, nested group, unknown action, duplicate member.
        config.action_groups.push(ActionGroup {
            id: "code".into(),
            name: String::new(),
            actions: vec![
                GroupAction {
                    action: "group-code".into(),
                    ..Default::default()
                },
                GroupAction {
                    action: "trim".into(),
                    ..Default::default()
                },
                GroupAction {
                    action: "trim".into(),
                    ..Default::default()
                },
                GroupAction {
                    action: "nope".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let issues = validate_config(&config);
        let paths: Vec<&str> = issues.iter().map(|i| i.path.as_str()).collect();
        assert!(paths.contains(&"actionGroups[1].id"));
        assert!(paths.contains(&"actionGroups[1].name"));
        assert!(paths.contains(&"actionGroups[1].actions[0].action"));
        assert!(paths.contains(&"actionGroups[1].actions[2].action"));
        assert!(paths.contains(&"actionGroups[1].actions[3].action"));
    }
}
