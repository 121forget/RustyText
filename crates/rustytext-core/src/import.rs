//! Detailed configuration import with per-item reports (T13).
//!
//! Supported input formats:
//! - Native documents (`schemaVersion` + config fields).
//! - Legacy TextGO export wrappers
//!   `{ appName, appVersion, osType, settings: { ... } }`.
//! - Bare legacy settings objects (`shortcuts`, `prompts`, `toolbarMaxActions`, ...).
//!
//! Imports never silently drop rules or definitions: recognized sections are
//! mapped into [`ConfigFile`], unknown/unsupported legacy keys are preserved in
//! `ConfigFile::extra`, and every meaningful item gets a report entry with
//! status `supported`, `converted` or `unsupported`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::{validate_config, ValidationIssue};
use crate::constants::{
    GROUP_MARK, LLM_PROVIDERS, MODEL_MARK, POPUP_CORNER_RADIUS_MAX, POPUP_CORNER_RADIUS_MIN,
    POPUP_FONT_SIZE_MAX, POPUP_FONT_SIZE_MIN, POPUP_OPACITY_MAX, POPUP_OPACITY_MIN, PREDICATE_MARK,
    PROMPT_MARK, REGEXP_MARK, SCRIPT_MARK, SEARCHER_MARK, TOOLBAR_ACTION_COUNT_MAX,
    TOOLBAR_ACTION_COUNT_MIN, TOOLBAR_ANIMATION_DURATION_MAX, TOOLBAR_ANIMATION_DURATION_MIN,
    TOOLBAR_AUTO_HIDE_DELAY_MAX, TOOLBAR_AUTO_HIDE_DELAY_MIN, TOOLBAR_CORNER_RADIUS_MAX,
    TOOLBAR_CORNER_RADIUS_MIN, TOOLBAR_OPACITY_MAX, TOOLBAR_OPACITY_MIN,
    TOOLBAR_POSITION_OFFSET_MAX, TOOLBAR_POSITION_OFFSET_MIN, TOOLBAR_SCALE_MAX, TOOLBAR_SCALE_MIN,
};
use crate::matcher::{builtin_case, PROGRAMMING_CASES};
use crate::model::{
    ConfigFile, CustomProvider, DisplayMode, ExecutionMode, Rule, Shortcut,
    ToolbarAnimation, ToolbarPosition, ToolbarSize, NATURAL_CASES,
};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ImportStatus {
    Supported,
    Converted,
    Unsupported,
}

impl ImportStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Converted => "converted",
            Self::Unsupported => "unsupported",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Supported => "支持",
            Self::Converted => "需转换",
            Self::Unsupported => "不支持",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportItemReport {
    pub path: String,
    pub label: String,
    pub status: ImportStatus,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportFormat {
    Native,
    LegacyExport,
    LegacySettings,
}

impl ImportFormat {
    pub fn code(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::LegacyExport => "legacy-export",
            Self::LegacySettings => "legacy-settings",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Native => "原生配置",
            Self::LegacyExport => "旧版导出配置",
            Self::LegacySettings => "旧版设置对象",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DetailedImportReport {
    pub config: ConfigFile,
    pub issues: Vec<ValidationIssue>,
    pub items: Vec<ImportItemReport>,
    pub format: ImportFormat,
    /// True when the file is structurally valid and has no blocking issues.
    pub applicable: bool,
    pub source_meta: Option<String>,
}

impl DetailedImportReport {
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut supported = 0;
        let mut converted = 0;
        let mut unsupported = 0;
        for item in &self.items {
            match item.status {
                ImportStatus::Supported => supported += 1,
                ImportStatus::Converted => converted += 1,
                ImportStatus::Unsupported => unsupported += 1,
            }
        }
        (supported, converted, unsupported)
    }

    pub fn summary(&self) -> String {
        let (s, c, u) = self.counts();
        format!(
            "{}：支持 {} 项 / 需转换 {} 项 / 不支持 {} 项",
            self.format.label(),
            s,
            c,
            u
        )
    }
}

const LEGACY_LANGUAGE_CODES: [(&str, &str); 10] = [
    ("eng", "en"),
    ("cmn", "zh"),
    ("jpn", "ja"),
    ("kor", "ko"),
    ("rus", "ru"),
    ("fra", "fr"),
    ("deu", "de"),
    ("spa", "es"),
    ("por", "pt"),
    ("arb", "ar"),
];

const SUPPORTED_TEXT_ACTIONS: [&str; 18] = [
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
    "copy",
];

// ============================================================================
// 维护标记（重要，更新时请勿遗忘）：
// 本文件的 ImportStatus 判定必须与客户端真实运行时行为保持一致，不能只改报告不改
// 运行时、或改了运行时却漏改这里的报告。改动下列任一行为时，请同步更新本文件
// （is_supported_builtin_action / rule_support / report_rule / collect_native_report）、
// 对应单元测试，以及 app/rustytext-native/src/ui/settings_model.rs 的 ACTION_HINTS：
// - 脚本输出方式（Popup 走通用结果窗口 result_popup.rs、preview 未实现、Replace / Copy
//   默认值）与内置动作、group-*、editor_jump_location 执行支持范围：
//     app/rustytext-native/src/actions.rs（execute_rule_action_inner 及 OutputDecision 分支）
// - 文本内置动作实现列表：crates/rustytext-core/src/executor.rs
// - 条件脚本、语言匹配（Lingua 代码）、predicate-* 匹配支持：
//     crates/rustytext-core/src/matcher.rs、crates/rustytext-core/src/scripts.rs
// - 引用存在性校验（悬空 script/model/predicate 会阻断应用）：
//     crates/rustytext-core/src/config.rs（validate_config）
// - 工具栏模式与静默模式下 group / editor jump 的可用性：
//     crates/rustytext-core/src/toolbar.rs
// 背景：曾出现运行时已支持脚本/条件脚本/paste 等，但本报告表停留在早期阶段而误报
// 「不支持」的问题（如 text-statistics.json 导入误报）。
// ============================================================================
fn is_supported_builtin_action(action: &str) -> bool {
    matches!(action, "copy" | "open_urls" | "open_paths")
        || SUPPORTED_TEXT_ACTIONS.contains(&action)
}

fn normalize_legacy_case(case: &str) -> Option<&'static str> {
    LEGACY_LANGUAGE_CODES
        .iter()
        .find(|(old, _)| *old == case)
        .map(|(_, new)| *new)
}

fn item(
    items: &mut Vec<ImportItemReport>,
    path: impl Into<String>,
    label: impl Into<String>,
    status: ImportStatus,
    message: impl Into<String>,
) {
    items.push(ImportItemReport {
        path: path.into(),
        label: label.into(),
        status,
        message: message.into(),
    });
}

fn rule_support(
    config: &ConfigFile,
    rule: &Rule,
    case_converted: bool,
    shortcut_mode: ExecutionMode,
) -> (ImportStatus, String) {
    let mut reasons: Vec<String> = Vec::new();
    let converted = case_converted;
    let action = rule.action.as_str();
    if action.is_empty() || is_supported_builtin_action(action) || action == "paste" {
        // supported builtin (`paste` sends paste input directly in actions.rs)
    } else if action == "cut" {
        reasons.push("剪切（cut）模拟暂不支持，规则已保留".into());
    } else if let Some(id) = action.strip_prefix(SCRIPT_MARK) {
        if !config.scripts.iter().any(|s| s.id == id) {
            reasons.push(format!("引用的脚本 '{id}' 不存在"));
        }
        // scripts.rs execution supports copy/replace/none/popup (popup opens the
        // shared result popup window via popup_text in actions.rs); preview is not.
    } else if let Some(id) = action.strip_prefix(GROUP_MARK) {
        if shortcut_mode != ExecutionMode::Toolbar {
            reasons.push("动作组（group-）仅支持工具栏模式，静默模式下不会执行".into());
        }
        if !config.action_groups.iter().any(|g| g.id == id) {
            reasons.push(format!("引用的动作组 '{id}' 不存在"));
        }
    } else if action == "extension-editor-jump" {
        if shortcut_mode != ExecutionMode::Toolbar {
            reasons.push("编辑器跳转动作仅支持工具栏模式，静默模式下不会执行".into());
        }
    } else if crate::extensions::is_action(action) {
        // Third-party extension actions are executed by third_party_extensions::transform.
    } else if let Some(id) = action.strip_prefix(PROMPT_MARK) {
        if config.prompts.iter().any(|p| p.id == id) {
            // prompt action starts a background AI session (T12)
        } else {
            reasons.push(format!("引用的提示词 '{id}' 不存在"));
        }
    } else if let Some(id) = action.strip_prefix(SEARCHER_MARK) {
        if config.searchers.iter().any(|s| s.id == id) {
            // supported
        } else {
            reasons.push(format!("引用的搜索 '{id}' 不存在"));
        }
    } else if let Some(id) = action.strip_prefix(crate::constants::APP_MARK) {
        if config.apps.iter().any(|app| app.id == id) {
            // Application jump is executed by the native platform layer.
        } else {
            reasons.push(format!("引用的应用跳转 '{id}' 不存在"));
        }
    } else {
        reasons.push(format!("不支持的动作 '{action}'，规则已保留"));
    }

    if rule.preview == Some(true) {
        reasons.push("预览（preview）输出方式暂未实现，规则已保留".into());
    }

    let case = rule.case.as_str();
    if !case.is_empty() {
        if let Some(id) = case.strip_prefix(REGEXP_MARK) {
            if !config.regexps.iter().any(|r| r.id == id) {
                reasons.push(format!("引用的正则 '{id}' 不存在"));
            }
        } else if let Some(id) = case.strip_prefix(MODEL_MARK) {
            if !config.models.iter().any(|m| m.id == id) {
                reasons.push(format!("引用的模型 '{id}' 不存在"));
            } else {
                reasons.push("自定义模型匹配器尚未接入，规则已保留".into());
            }
        } else if let Some(id) = case.strip_prefix(PREDICATE_MARK) {
            if !config.predicates.iter().any(|p| p.id == id) {
                reasons.push(format!("引用的条件脚本 '{id}' 不存在"));
            }
            // Existing predicates are evaluated via AppMatcherSupport::predicate_matches.
        } else if builtin_case(case).is_some()
            || case == "editor_jump_location"
            || crate::extensions::is_case(case)
            || PROGRAMMING_CASES.contains(&case)
            || NATURAL_CASES.iter().any(|(value, _)| *value == case)
        {
            // Supported matchers: builtin cases, editor jump location, third-party
            // extension cases, programming language heuristics and Lingua natural
            // language detection (matcher.rs + support.rs).
        } else {
            reasons.push(format!("未知文本类型 '{case}'，规则已保留"));
        }
    }

    if !reasons.is_empty() {
        let prefix = if converted {
            "已转换旧版语言代码；"
        } else {
            ""
        };
        (
            ImportStatus::Unsupported,
            format!("{prefix}{}", reasons.join("；")),
        )
    } else if converted {
        (ImportStatus::Converted, "已转换旧版语言代码，可导入".into())
    } else {
        (ImportStatus::Supported, "规则可导入并生效".into())
    }
}

fn report_rule(
    items: &mut Vec<ImportItemReport>,
    config: &ConfigFile,
    base: &str,
    rule: &Rule,
    case_converted: bool,
    shortcut_mode: ExecutionMode,
) {
    let (status, message) = rule_support(config, rule, case_converted, shortcut_mode);
    let label = format!(
        "规则 {}{}",
        if rule.id.is_empty() {
            "(无 id) "
        } else {
            &rule.id
        },
        if rule.action.is_empty() {
            String::new()
        } else {
            format!(" [{}]", rule.action)
        }
    );
    item(items, base, label, status, message);
}

fn report_script_definition(
    items: &mut Vec<ImportItemReport>,
    index: usize,
    script: &crate::model::Script,
) {
    let (status, message) = match &script.lang {
        Some(lang) => {
            let lang_name = match lang {
                crate::model::ScriptLang::Javascript => "javascript",
                crate::model::ScriptLang::Python => "python",
                crate::model::ScriptLang::Shell => "shell",
                crate::model::ScriptLang::Powershell => "powershell",
            };
            let probe_rule = crate::model::Rule {
                action: format!("script-{}", script.id),
                ..Default::default()
            };
            let default_hint = match crate::executor::decide_script_output(&probe_rule, script, "") {
                crate::executor::OutputDecision::Popup { copy_on_popup: true } => {
                    "，默认输出：弹窗 + 复制"
                }
                crate::executor::OutputDecision::Popup { .. } => "，默认输出：弹窗",
                crate::executor::OutputDecision::Replace { .. } => "，默认输出：直接替换",
                crate::executor::OutputDecision::None => "，默认输出：无输出",
                _ => "",
            };
            (
                ImportStatus::Supported,
                format!(
                    "脚本定义支持执行（{lang_name}，按需调用外部解释器{default_hint}）"
                ),
            )
        }
        None => (
            ImportStatus::Unsupported,
            "脚本未指定语言 lang，执行时会报语言缺失错误".to_string(),
        ),
    };
    item(
        items,
        format!("scripts[{index}]"),
        format!(
            "脚本 {}",
            if script.id.is_empty() {
                "(无 id)"
            } else {
                &script.id
            }
        ),
        status,
        message,
    );
}

fn report_predicate_definition(
    items: &mut Vec<ImportItemReport>,
    index: usize,
    predicate: &crate::model::Predicate,
) {
    let empty = predicate.script.trim().is_empty();
    item(
        items,
        format!("predicates[{index}]"),
        format!(
            "条件脚本 {}",
            if predicate.id.is_empty() {
                "(无 id)"
            } else {
                &predicate.id
            }
        ),
        if empty {
            ImportStatus::Unsupported
        } else {
            ImportStatus::Supported
        },
        if empty {
            "条件脚本内容为空，运行时不会触发匹配"
        } else {
            "JS 条件匹配器已接入，定义可导入（通过 Node.js / Deno 执行）"
        },
    );
}

fn collect_native_report(
    config: &ConfigFile,
    issues: Vec<ValidationIssue>,
    items: &mut Vec<ImportItemReport>,
) -> DetailedImportReport {
    for (shortcut, section) in &config.shortcuts {
        for (index, rule) in section.rules.iter().enumerate() {
            report_rule(
                items,
                config,
                &format!("shortcuts.{shortcut}.rules[{index}]"),
                rule,
                false,
                section.mode,
            );
        }
    }
    for (index, prompt) in config.prompts.iter().enumerate() {
        item(
            items,
            format!("prompts[{index}]"),
            format!(
                "提示词 {}",
                if prompt.id.is_empty() {
                    "(无 id)"
                } else {
                    &prompt.id
                }
            ),
            ImportStatus::Supported,
            format!("Provider {} / 模型 {}", prompt.provider, prompt.model),
        );
    }
    for (index, searcher) in config.searchers.iter().enumerate() {
        let (status, message) = if searcher.browser.as_deref().is_some_and(|b| !b.is_empty()) {
            (
                ImportStatus::Supported,
                format!(
                    "浏览器 {} 与搜索 URL 保留",
                    searcher.browser.as_deref().unwrap_or("")
                ),
            )
        } else {
            (ImportStatus::Supported, "搜索 URL 保留".to_string())
        };
        item(
            items,
            format!("searchers[{index}]"),
            format!(
                "搜索 {}",
                if searcher.id.is_empty() {
                    "(无 id)"
                } else {
                    &searcher.id
                }
            ),
            status,
            message,
        );
    }
    for (index, script) in config.scripts.iter().enumerate() {
        report_script_definition(items, index, script);
    }
    for (index, predicate) in config.predicates.iter().enumerate() {
        report_predicate_definition(items, index, predicate);
    }
    for (index, group) in config.action_groups.iter().enumerate() {
        item(
            items,
            format!("actionGroups[{index}]"),
            format!(
                "动作组 {}",
                if group.name.is_empty() {
                    "(未命名)"
                } else {
                    &group.name
                }
            ),
            ImportStatus::Supported,
            format!(
                "定义保留（{} 个动作），可在工具栏模式规则中引用",
                group.actions.len()
            ),
        );
    }
    for (index, model) in config.models.iter().enumerate() {
        item(
            items,
            format!("models[{index}]"),
            format!(
                "分类模型 {}",
                if model.id.is_empty() {
                    "(无 id)"
                } else {
                    &model.id
                }
            ),
            ImportStatus::Unsupported,
            "自定义模型匹配器尚未接入，定义已保留",
        );
    }
    for (index, provider) in config.providers.iter().enumerate() {
        item(
            items,
            format!("providers[{index}]"),
            format!(
                "自定义服务 {}",
                if provider.name.is_empty() {
                    "(未命名)"
                } else {
                    &provider.name
                }
            ),
            if provider.api_key.is_empty() {
                ImportStatus::Supported
            } else {
                ImportStatus::Converted
            },
            if provider.api_key.is_empty() {
                "Base URL 保留（未设置密钥）".to_string()
            } else {
                "密钥将转入 DPAPI 加密凭据文件".to_string()
            },
        );
    }
    let applicable = issues.is_empty();
    DetailedImportReport {
        config: config.clone(),
        issues,
        items: std::mem::take(items),
        format: ImportFormat::Native,
        applicable,
        source_meta: None,
    }
}

fn legacy_key_preserved(
    config: &mut ConfigFile,
    items: &mut Vec<ImportItemReport>,
    key: &str,
    value: &Value,
    message: &str,
) {
    config.extra.insert(key.to_string(), value.clone());
    item(
        items,
        format!("settings.{key}"),
        format!("旧字段 {key}"),
        ImportStatus::Unsupported,
        message,
    );
}

fn parse_shortcuts(
    config: &mut ConfigFile,
    value: &Value,
    items: &mut Vec<ImportItemReport>,
) -> Result<(), String> {
    let map: BTreeMap<String, Shortcut> = serde_json::from_value(value.clone())
        .map_err(|e| format!("旧版 shortcuts 无法解析：{e}"))?;
    let mut converted_cases: Vec<(String, usize, String)> = Vec::new();
    for (name, section) in map {
        let mut section = section;
        for (index, rule) in section.rules.iter_mut().enumerate() {
            if let Some(new_case) = normalize_legacy_case(&rule.case).map(str::to_string) {
                converted_cases.push((name.clone(), index, rule.case.clone()));
                rule.case = new_case;
            }
            if rule.shortcut.is_empty() {
                rule.shortcut = name.clone();
            }
            if rule.id.is_empty() {
                rule.id = format!("r{}", index + 1);
            }
        }
        item(
            items,
            format!("shortcuts.{name}"),
            format!(
                "快捷键组 {name}（{}，{} 条规则{})",
                match section.mode {
                    ExecutionMode::Toolbar => "工具栏",
                    ExecutionMode::Quiet => "静默",
                },
                section.rules.len(),
                if section.disabled { "，已禁用" } else { "" }
            ),
            if converted_cases.iter().any(|(n, _, _)| n == &name) {
                ImportStatus::Converted
            } else {
                ImportStatus::Supported
            },
            if converted_cases.iter().any(|(n, _, _)| n == &name) {
                "组内旧版语言代码已转换为新代码".to_string()
            } else {
                "快捷键组与规则导入".to_string()
            },
        );
        for (index, rule) in section.rules.iter().enumerate() {
            let converted = converted_cases
                .iter()
                .any(|(n, i, _)| n == &name && *i == index);
            report_rule(
                items,
                config,
                &format!("shortcuts.{name}.rules[{index}]"),
                rule,
                converted,
                section.mode,
            );
        }
        config.shortcuts.insert(name, section);
    }
    Ok(())
}

fn take_i64(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|n| n.is_finite() && n.fract() == 0.0)
            .map(|n| n as i64)
    })
}

fn map_legacy_settings(
    root_obj: &Map<String, Value>,
    items: &mut Vec<ImportItemReport>,
) -> Result<ConfigFile, String> {
    let mut config = ConfigFile {
        schema_version: crate::config::CURRENT_SCHEMA_VERSION,
        ..ConfigFile::default()
    };
    // Parse sections that rules reference before reporting rules.
    for key in [
        "prompts",
        "searchers",
        "scripts",
        "regexps",
        "predicates",
        "models",
        "providers",
    ] {
        let Some(value) = root_obj.get(key) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        match key {
            "prompts" => {
                config.prompts = serde_json::from_value(value.clone())
                    .map_err(|e| format!("旧版 prompts 无法解析：{e}"))?;
                for (i, prompt) in config.prompts.iter().enumerate() {
                    item(
                        items,
                        format!("prompts[{i}]"),
                        format!(
                            "提示词 {}",
                            if prompt.id.is_empty() {
                                "(无 id)"
                            } else {
                                &prompt.id
                            }
                        ),
                        ImportStatus::Supported,
                        format!("Provider {} / 模型 {}", prompt.provider, prompt.model),
                    );
                }
            }
            "searchers" => {
                config.searchers = serde_json::from_value(value.clone())
                    .map_err(|e| format!("旧版 searchers 无法解析：{e}"))?;
                for (i, searcher) in config.searchers.iter().enumerate() {
                    item(
                        items,
                        format!("searchers[{i}]"),
                        format!(
                            "搜索 {}",
                            if searcher.id.is_empty() {
                                "(无 id)"
                            } else {
                                &searcher.id
                            }
                        ),
                        ImportStatus::Supported,
                        if let Some(browser) = searcher.browser.as_deref().filter(|b| !b.is_empty())
                        {
                            format!("浏览器 {browser} 与搜索 URL 保留")
                        } else {
                            "搜索 URL 保留".to_string()
                        },
                    );
                }
            }
            "scripts" => {
                config.scripts = serde_json::from_value(value.clone())
                    .map_err(|e| format!("旧版 scripts 无法解析：{e}"))?;
                for (i, script) in config.scripts.iter().enumerate() {
                    report_script_definition(items, i, script);
                }
            }
            "regexps" => {
                config.regexps = serde_json::from_value(value.clone())
                    .map_err(|e| format!("旧版 regexps 无法解析：{e}"))?;
                for (i, regexp) in config.regexps.iter().enumerate() {
                    item(
                        items,
                        format!("regexps[{i}]"),
                        format!(
                            "正则 {}",
                            if regexp.id.is_empty() {
                                "(无 id)"
                            } else {
                                &regexp.id
                            }
                        ),
                        ImportStatus::Supported,
                        "正则定义保留",
                    );
                }
            }
            "predicates" => {
                config.predicates = serde_json::from_value(value.clone())
                    .map_err(|e| format!("旧版 predicates 无法解析：{e}"))?;
                for (i, predicate) in config.predicates.iter().enumerate() {
                    report_predicate_definition(items, i, predicate);
                }
            }
            "models" => {
                config.models = serde_json::from_value(value.clone())
                    .map_err(|e| format!("旧版 models 无法解析：{e}"))?;
                for (i, model) in config.models.iter().enumerate() {
                    item(
                        items,
                        format!("models[{i}]"),
                        format!(
                            "分类模型 {}",
                            if model.id.is_empty() {
                                "(无 id)"
                            } else {
                                &model.id
                            }
                        ),
                        ImportStatus::Unsupported,
                        "自定义模型匹配器尚未接入，定义已保留",
                    );
                }
            }
            "providers" => {
                config.providers = serde_json::from_value::<Vec<CustomProvider>>(value.clone())
                    .map_err(|e| format!("旧版 providers 无法解析：{e}"))?;
                for (i, provider) in config.providers.iter().enumerate() {
                    item(
                        items,
                        format!("providers[{i}]"),
                        format!(
                            "自定义服务 {}",
                            if provider.name.is_empty() {
                                "(未命名)"
                            } else {
                                &provider.name
                            }
                        ),
                        if provider.api_key.is_empty() {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if provider.api_key.is_empty() {
                            "Base URL 保留（未设置密钥）"
                        } else {
                            "密钥将转入 DPAPI 加密凭据文件"
                        },
                    );
                }
            }
            _ => {}
        }
    }

    for (key, value) in root_obj {
        match key.as_str() {
            "prompts" | "searchers" | "scripts" | "regexps" | "predicates" | "models"
            | "providers" => {}
            "shortcuts" => {
                if !value.is_null() {
                    let mut parsed = Vec::new();
                    parse_shortcuts(&mut config, value, &mut parsed)?;
                    items.extend(parsed);
                }
            }
            // Simple boolean/integer settings.
            "enabled" => {
                if let Some(v) = value.as_bool() {
                    config.settings.enabled = v;
                    item(
                        items,
                        "settings.enabled",
                        "启用划词",
                        ImportStatus::Supported,
                        "布尔值",
                    );
                } else {
                    item(
                        items,
                        "settings.enabled",
                        "启用划词",
                        ImportStatus::Converted,
                        "非布尔值已忽略，保持默认",
                    );
                }
            }
            "autoStart" => {
                if let Some(v) = value.as_bool() {
                    config.settings.auto_start = v;
                    item(
                        items,
                        "settings.autoStart",
                        "开机自启动",
                        ImportStatus::Supported,
                        "已导入（保存配置时写入系统自启动项）",
                    );
                } else {
                    item(
                        items,
                        "settings.autoStart",
                        "开机自启动",
                        ImportStatus::Converted,
                        "非布尔值已忽略，保持默认",
                    );
                }
            }
            "forceGetSelection" => {
                if let Some(v) = value.as_bool() {
                    config.settings.force_get_selection = v;
                    item(
                        items,
                        "settings.forceGetSelection",
                        "强制获取选区（剪贴板回退）",
                        ImportStatus::Supported,
                        "已导入",
                    );
                } else {
                    item(
                        items,
                        "settings.forceGetSelection",
                        "强制获取选区（剪贴板回退）",
                        ImportStatus::Converted,
                        "非布尔值已忽略",
                    );
                }
            }
            "longPress" => {
                if let Some(v) = value.as_bool() {
                    config.settings.long_press = v;
                    item(
                        items,
                        "settings.longPress",
                        "长按触发",
                        ImportStatus::Supported,
                        "已导入",
                    );
                } else {
                    item(
                        items,
                        "settings.longPress",
                        "长按触发",
                        ImportStatus::Converted,
                        "非布尔值已忽略",
                    );
                }
            }
            "longPressDuration" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(500, 2000);
                    config.settings.long_press_duration = clamped;
                    item(
                        items,
                        "settings.longPressDuration",
                        "长按时长（毫秒）",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 500..=2000 → {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.longPressDuration",
                        "长按时长（毫秒）",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "longPressSilentPaste" => {
                if let Some(v) = value.as_bool() {
                    config.settings.long_press_silent_paste = v;
                    item(
                        items,
                        "settings.longPressSilentPaste",
                        "静默触发粘贴",
                        ImportStatus::Supported,
                        "已导入",
                    );
                } else {
                    item(
                        items,
                        "settings.longPressSilentPaste",
                        "静默触发粘贴",
                        ImportStatus::Converted,
                        "非布尔值已忽略",
                    );
                }
            }
            "iBeamCursor" => {
                if let Some(v) = value.as_bool() {
                    config.settings.i_beam_cursor = v;
                    item(
                        items,
                        "settings.iBeamCursor",
                        "仅 I-beam 光标触发",
                        ImportStatus::Supported,
                        "已导入",
                    );
                } else {
                    item(
                        items,
                        "settings.iBeamCursor",
                        "仅 I-beam 光标触发",
                        ImportStatus::Converted,
                        "非布尔值已忽略",
                    );
                }
            }
            "blacklist" => {
                if let Some(list) = value.as_array() {
                    let mut kept = Vec::new();
                    for (index, entry) in list.iter().enumerate() {
                        let Some(text) = entry.as_str() else {
                            item(
                                items,
                                format!("settings.blacklist[{index}]"),
                                "黑名单条目",
                                ImportStatus::Converted,
                                "非字符串条目已忽略",
                            );
                            continue;
                        };
                        kept.push(text.to_string());
                        if is_website_rule(text) {
                            item(
                                items,
                                format!("settings.blacklist[{index}]"),
                                format!("网站黑名单 {text}"),
                                ImportStatus::Unsupported,
                                "网站规则尚未接入前台 URL 获取，条目已保留",
                            );
                        } else {
                            item(
                                items,
                                format!("settings.blacklist[{index}]"),
                                format!("应用黑名单 {text}"),
                                ImportStatus::Supported,
                                "取词前按应用路径通配符过滤",
                            );
                        }
                    }
                    config.settings.blacklist = kept;
                } else {
                    item(
                        items,
                        "settings.blacklist",
                        "黑名单",
                        ImportStatus::Converted,
                        "非数组已忽略",
                    );
                }
            }
            "toolbarMaxActions" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(TOOLBAR_ACTION_COUNT_MIN, TOOLBAR_ACTION_COUNT_MAX);
                    config.settings.toolbar_action_count = clamped;
                    item(
                        items,
                        "settings.toolbarMaxActions",
                        "工具栏最多动作数",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.toolbarMaxActions",
                        "工具栏最多动作数",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "toolbarPosition" => match value.as_str().and_then(parse_toolbar_position) {
                Some(pos) => {
                    config.settings.toolbar_position = pos;
                    item(
                        items,
                        "settings.toolbarPosition",
                        "工具栏位置",
                        ImportStatus::Supported,
                        "已导入",
                    );
                }
                None => {
                    item(
                        items,
                        "settings.toolbarPosition",
                        "工具栏位置",
                        ImportStatus::Converted,
                        "未知位置，保持默认 bottom-right",
                    );
                }
            },
            "toolbarPositionOffsetX" | "toolbarPositionOffsetY" => {
                let is_x = key.ends_with('X');
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(TOOLBAR_POSITION_OFFSET_MIN, TOOLBAR_POSITION_OFFSET_MAX);
                    if is_x {
                        config.settings.toolbar_position_offset_x = clamped;
                    } else {
                        config.settings.toolbar_position_offset_y = clamped;
                    }
                    item(
                        items,
                        format!("settings.{key}"),
                        format!("工具栏偏移 {}", if is_x { "X" } else { "Y" }),
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        format!("settings.{key}"),
                        "工具栏偏移",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "toolbarHideOnScroll" => {
                if let Some(v) = value.as_bool() {
                    config.settings.toolbar_hide_on_scroll = v;
                    item(
                        items,
                        "settings.toolbarHideOnScroll",
                        "滚动隐藏工具栏",
                        ImportStatus::Supported,
                        "已导入",
                    );
                } else {
                    item(
                        items,
                        "settings.toolbarHideOnScroll",
                        "滚动隐藏工具栏",
                        ImportStatus::Converted,
                        "非布尔值已忽略",
                    );
                }
            }
            "toolbarAutoHide" => {
                if let Some(v) = value.as_bool() {
                    config.settings.toolbar_auto_hide = v;
                    item(
                        items,
                        "settings.toolbarAutoHide",
                        "工具栏自动隐藏",
                        ImportStatus::Supported,
                        "已导入",
                    );
                } else {
                    item(
                        items,
                        "settings.toolbarAutoHide",
                        "工具栏自动隐藏",
                        ImportStatus::Converted,
                        "非布尔值已忽略",
                    );
                }
            }
            "toolbarAutoHideDelay" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(TOOLBAR_AUTO_HIDE_DELAY_MIN, TOOLBAR_AUTO_HIDE_DELAY_MAX);
                    config.settings.toolbar_auto_hide_delay = clamped;
                    item(
                        items,
                        "settings.toolbarAutoHideDelay",
                        "自动隐藏延迟（秒）",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 {clamped} 秒")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.toolbarAutoHideDelay",
                        "自动隐藏延迟（秒）",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "historySize" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.max(0);
                    config.settings.history_size = clamped;
                    item(
                        items,
                        "settings.historySize",
                        "历史记录上限",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("负数已修正为 {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.historySize",
                        "历史记录上限",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "ollamaHost" => {
                if let Some(v) = value.as_str() {
                    config.ollama_host = v.to_string();
                }
                item(
                    items,
                    "settings.ollamaHost",
                    "Ollama 地址",
                    ImportStatus::Supported,
                    "已导入",
                );
            }
            "lmstudioHost" => {
                if let Some(v) = value.as_str() {
                    config.lmstudio_host = v.to_string();
                }
                item(
                    items,
                    "settings.lmstudioHost",
                    "LM Studio 地址",
                    ImportStatus::Supported,
                    "已导入",
                );
            }
            "openrouterApiKey" | "openaiApiKey" | "anthropicApiKey" | "geminiApiKey"
            | "xaiApiKey" | "deepseekApiKey" => {
                if let Some(v) = value.as_str() {
                    match key.as_str() {
                        "openrouterApiKey" => config.openrouter_api_key = v.to_string(),
                        "openaiApiKey" => config.openai_api_key = v.to_string(),
                        "anthropicApiKey" => config.anthropic_api_key = v.to_string(),
                        "geminiApiKey" => config.gemini_api_key = v.to_string(),
                        "xaiApiKey" => config.xai_api_key = v.to_string(),
                        "deepseekApiKey" => config.deepseek_api_key = v.to_string(),
                        _ => {}
                    }
                    item(
                        items,
                        format!("settings.{key}"),
                        format!("服务密钥 {key}"),
                        if v.is_empty() {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if v.is_empty() {
                            "未设置".to_string()
                        } else {
                            "密钥将转入 DPAPI 加密凭据文件，不写入 config.json".to_string()
                        },
                    );
                } else {
                    item(
                        items,
                        format!("settings.{key}"),
                        format!("服务密钥 {key}"),
                        ImportStatus::Converted,
                        "非字符串已忽略",
                    );
                }
            }
            "nodePath" | "denoPath" | "pythonPath" => {
                if let Some(v) = value.as_str() {
                    let trimmed = v.trim();
                    match key.as_str() {
                        "nodePath" => config.settings.node_path = trimmed.to_string(),
                        "denoPath" => config.settings.deno_path = trimmed.to_string(),
                        _ => config.settings.python_path = trimmed.to_string(),
                    }
                    item(
                        items,
                        format!("settings.{key}"),
                        format!("脚本运行时路径 {key}"),
                        ImportStatus::Supported,
                        if trimmed.is_empty() {
                            "留空：自动发现".to_string()
                        } else {
                            "已导入（按需启动脚本时使用）".to_string()
                        },
                    );
                } else {
                    item(
                        items,
                        format!("settings.{key}"),
                        format!("脚本运行时路径 {key}"),
                        ImportStatus::Converted,
                        "非字符串已忽略",
                    );
                }
            }
            "appIconPath" => {
                if let Some(path) = value.as_str() {
                    if path.len() <= 4096 && path.to_ascii_lowercase().ends_with(".ico") {
                        config.settings.app_icon_path = path.to_string();
                        item(
                            items,
                            "settings.appIconPath",
                            "应用图标",
                            ImportStatus::Supported,
                            "已导入".to_string(),
                        );
                    } else {
                        item(
                            items,
                            "settings.appIconPath",
                            "应用图标",
                            ImportStatus::Converted,
                            "仅支持 .ico 路径，已忽略".to_string(),
                        );
                    }
                } else {
                    item(
                        items,
                        "settings.appIconPath",
                        "应用图标",
                        ImportStatus::Converted,
                        "非字符串已忽略",
                    );
                }
            }
            "toolbarSize" => {
                let parsed = match value.as_str() {
                    Some("small") => Some((ToolbarSize::Small, 88)),
                    Some("medium") => Some((ToolbarSize::Medium, 100)),
                    Some("large") => Some((ToolbarSize::Large, 112)),
                    _ => None,
                };
                let supported = parsed.is_some();
                let (preset, scale) = parsed.unwrap_or((ToolbarSize::default(), 100));
                config.settings.toolbar_size = preset;
                config.settings.toolbar_scale = scale;
                item(
                    items,
                    "settings.toolbarSize",
                    "工具栏大小",
                    if supported {
                        ImportStatus::Supported
                    } else {
                        ImportStatus::Converted
                    },
                    if supported {
                        "已导入".to_string()
                    } else {
                        "未知大小，保持默认 medium".to_string()
                    },
                );
            }
            "toolbarScale" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(TOOLBAR_SCALE_MIN, TOOLBAR_SCALE_MAX);
                    config.settings.toolbar_scale = clamped;
                    item(
                        items,
                        "settings.toolbarScale",
                        "工具栏缩放比例",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.toolbarScale",
                        "工具栏缩放比例",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "toolbarOpacity" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(TOOLBAR_OPACITY_MIN, TOOLBAR_OPACITY_MAX);
                    config.settings.toolbar_opacity = clamped;
                    item(
                        items,
                        "settings.toolbarOpacity",
                        "工具栏透明度",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.toolbarOpacity",
                        "工具栏透明度",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "toolbarCornerRadius" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(TOOLBAR_CORNER_RADIUS_MIN, TOOLBAR_CORNER_RADIUS_MAX);
                    config.settings.toolbar_corner_radius = clamped;
                    item(
                        items,
                        "settings.toolbarCornerRadius",
                        "工具栏圆角半径",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.toolbarCornerRadius",
                        "工具栏圆角半径",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "toolbarAnimation" => {
                let parsed = match value.as_str() {
                    Some("fly") => Some(ToolbarAnimation::Fly),
                    Some("fade") => Some(ToolbarAnimation::Fade),
                    Some("scale") => Some(ToolbarAnimation::Scale),
                    Some("none") => Some(ToolbarAnimation::None),
                    _ => None,
                };
                let supported = parsed.is_some();
                config.settings.toolbar_animation = parsed.unwrap_or_default();
                item(
                    items,
                    "settings.toolbarAnimation",
                    "出现动画",
                    if supported {
                        ImportStatus::Supported
                    } else {
                        ImportStatus::Converted
                    },
                    if supported {
                        "已导入".to_string()
                    } else {
                        "未知动画，保持默认 fly".to_string()
                    },
                );
            }
            "toolbarAnimationDuration" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(
                        TOOLBAR_ANIMATION_DURATION_MIN,
                        TOOLBAR_ANIMATION_DURATION_MAX,
                    );
                    config.settings.toolbar_animation_duration = clamped;
                    item(
                        items,
                        "settings.toolbarAnimationDuration",
                        "出现动画时长（毫秒）",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.toolbarAnimationDuration",
                        "出现动画时长（毫秒）",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "popupCornerRadius" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(POPUP_CORNER_RADIUS_MIN, POPUP_CORNER_RADIUS_MAX);
                    config.settings.popup_corner_radius = clamped;
                    item(
                        items,
                        "settings.popupCornerRadius",
                        "弹窗圆角半径",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.popupCornerRadius",
                        "弹窗圆角半径",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "popupOpacity" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(POPUP_OPACITY_MIN, POPUP_OPACITY_MAX);
                    config.settings.popup_opacity = clamped;
                    item(
                        items,
                        "settings.popupOpacity",
                        "弹窗透明度",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.popupOpacity",
                        "弹窗透明度",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "popupFontSize" => {
                if let Some(v) = take_i64(value) {
                    let clamped = v.clamp(POPUP_FONT_SIZE_MIN, POPUP_FONT_SIZE_MAX);
                    config.settings.popup_font_size = clamped;
                    item(
                        items,
                        "settings.popupFontSize",
                        "弹窗字号",
                        if clamped == v {
                            ImportStatus::Supported
                        } else {
                            ImportStatus::Converted
                        },
                        if clamped == v {
                            "已导入".to_string()
                        } else {
                            format!("{v} 已限制到 {clamped}")
                        },
                    );
                } else {
                    item(
                        items,
                        "settings.popupFontSize",
                        "弹窗字号",
                        ImportStatus::Converted,
                        "非数值已忽略",
                    );
                }
            }
            "popupLineWrapping" => {
                if let Some(v) = value.as_bool() {
                    config.settings.popup_line_wrapping = v;
                    item(
                        items,
                        "settings.popupLineWrapping",
                        "弹窗自动换行",
                        ImportStatus::Supported,
                        "已导入",
                    );
                } else {
                    item(
                        items,
                        "settings.popupLineWrapping",
                        "弹窗自动换行",
                        ImportStatus::Converted,
                        "非布尔值已忽略",
                    );
                }
            }
            other => {
                let message = match other {
                    "popupPinned" | "popupWindowSize" => {
                        "弹窗固定/窗口尺寸当前版本未实现，原值保留"
                    }
                    "copyKey" => "复制按键选项当前版本未实现，原值保留",
                    "entries" => "旧历史记录不迁移，原值保留",
                    "autoUpdate" | "minimizeToTray" | "accessibility" => {
                        "该平台选项当前版本未实现，原值保留"
                    }
                    _ => "未识别的旧版字段，原值保留",
                };
                legacy_key_preserved(&mut config, items, other, value, message);
            }
        }
    }
    Ok(config)
}

fn parse_toolbar_position(value: &str) -> Option<ToolbarPosition> {
    match value {
        "top" => Some(ToolbarPosition::Top),
        "top-right" => Some(ToolbarPosition::TopRight),
        "right" => Some(ToolbarPosition::Right),
        "bottom" => Some(ToolbarPosition::Bottom),
        "bottom-right" => Some(ToolbarPosition::BottomRight),
        _ => None,
    }
}

fn is_website_rule(entry: &str) -> bool {
    let lower = entry.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Parse a configuration import (native or legacy) and return a detailed
/// per-item report. Rules and definitions are always retained in `config`;
/// validation issues are returned separately.
pub fn import_detailed(json_text: &str) -> Result<DetailedImportReport, String> {
    let root: Value =
        serde_json::from_str(json_text).map_err(|e| format!("invalid config JSON: {e}"))?;
    let Some(obj) = root.as_object() else {
        return Err("配置根节点必须是 JSON 对象".into());
    };
    let mut items: Vec<ImportItemReport> = Vec::new();

    if obj.contains_key("schemaVersion") || obj.is_empty() {
        let config: ConfigFile = serde_json::from_value(root.clone())
            .map_err(|e| format!("原生配置字段无法解析：{e}"))?;
        let issues = validate_config(&config);
        return Ok(collect_native_report(&config, issues, &mut items));
    }

    // Legacy export wrapper: { appName, appVersion, osType, settings }.
    if let Some(settings_value) = obj.get("settings") {
        let Some(settings_obj) = settings_value.as_object() else {
            return Err("旧版导出配置的 settings 必须是对象".into());
        };
        let meta = match (
            obj.get("appName").and_then(Value::as_str),
            obj.get("appVersion").and_then(Value::as_str),
            obj.get("osType").and_then(Value::as_str),
        ) {
            (Some(name), Some(version), Some(os)) => Some(format!("{name} v{version} ({os})")),
            _ => None,
        };
        item(
            &mut items,
            "format",
            "旧版导出包装",
            ImportStatus::Converted,
            "已展开 settings 并转换为独立配置 schemaVersion 1",
        );
        let mut config = map_legacy_settings(settings_obj, &mut items)?;
        let issues = validate_config(&config);
        // Fill schema version after validation.
        config.schema_version = crate::config::CURRENT_SCHEMA_VERSION;
        let applicable = issues.is_empty();
        return Ok(DetailedImportReport {
            config,
            issues,
            items,
            format: ImportFormat::LegacyExport,
            applicable,
            source_meta: meta,
        });
    }

    // Bare legacy settings object: must contain at least one known legacy key.
    let legacy_hint = [
        "shortcuts",
        "prompts",
        "searchers",
        "providers",
        "scripts",
        "regexps",
        "predicates",
        "models",
        "toolbarMaxActions",
        "toolbarPosition",
        "forceGetSelection",
        "blacklist",
    ];
    if legacy_hint.iter().any(|key| obj.contains_key(*key)) {
        item(
            &mut items,
            "format",
            "旧版设置对象",
            ImportStatus::Converted,
            "已按旧版字段映射为独立配置 schemaVersion 1",
        );
        let config = map_legacy_settings(obj, &mut items)?;
        let issues = validate_config(&config);
        let applicable = issues.is_empty();
        return Ok(DetailedImportReport {
            config,
            issues,
            items,
            format: ImportFormat::LegacySettings,
            applicable,
            source_meta: None,
        });
    }

    Err("无法识别的配置文件（缺少 schemaVersion）".into())
}

/// Extract the legacy export wrapper from a JSON document, if present. Used
/// only to classify stored `.settings.dat` contents supplied explicitly by
/// the user; the app never opens the original app's files by itself.
#[allow(dead_code)]
pub fn legacy_export_settings(
    json_text: &str,
) -> Result<(Map<String, Value>, Option<String>), String> {
    let root: Value =
        serde_json::from_str(json_text).map_err(|e| format!("invalid config JSON: {e}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "配置根节点必须是 JSON 对象".to_string())?;
    if obj.contains_key("schemaVersion") {
        return Err("这是原生配置，不是旧版导出".into());
    }
    let settings = obj
        .get("settings")
        .and_then(Value::as_object)
        .ok_or_else(|| "未找到旧版 settings 对象".to_string())?;
    let meta = match (
        obj.get("appName").and_then(Value::as_str),
        obj.get("appVersion").and_then(Value::as_str),
        obj.get("osType").and_then(Value::as_str),
    ) {
        (Some(name), Some(version), Some(os)) => Some(format!("{name} v{version} ({os})")),
        _ => None,
    };
    Ok((settings.clone(), meta))
}

// Keep these public model exports referenced for downstream UI option lists.
pub fn provider_choices() -> Vec<&'static str> {
    LLM_PROVIDERS.to_vec()
}

pub fn structural_rule_defaults(rule: &mut Rule) {
    if rule.id.is_empty() {
        rule.id = "r1".into();
    }
    if rule.action.is_empty() {
        rule.action = "copy".into();
    }
    if rule.case.is_empty() {
        rule.case = "numbers".into();
    }
    let _ = DisplayMode::Label;
}

pub fn definition_kind_hint(value: &Value) -> Option<&'static str> {
    if value.get("modelTrained").is_some() {
        Some("model")
    } else if value.get("lang").is_some() && value.get("script").is_some() {
        Some("script")
    } else if value.get("pattern").is_some() {
        Some("regexp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::OutputMode;

    fn legacy_export() -> String {
        serde_json::json!({
            "appName": "TextGO",
            "appVersion": "1.1.0",
            "osType": "windows",
            "settings": {
                "shortcuts": {
                    "MouseClick+MouseMove": {
                        "mode": "toolbar",
                        "rules": [
                            {"id": "copy1", "shortcut": "MouseClick+MouseMove", "case": "numbers", "action": "copy"},
                            {"id": "url1", "shortcut": "MouseClick+MouseMove", "case": "url", "action": "open_urls"},
                            {"id": "tr1", "shortcut": "MouseClick+MouseMove", "case": "eng", "action": "prompt-p1"},
                            {"id": "script1", "shortcut": "MouseClick+MouseMove", "case": "numbers", "action": "script-s1"},
                            {"id": "replace1", "shortcut": "MouseClick+MouseMove", "case": "numbers", "action": "copy", "outputMode": "replace"},
                            {"id": "site1", "shortcut": "MouseClick+MouseMove", "case": "url", "action": "searcher-s1"}
                        ]
                    },
                    "MouseClick+MouseClick": {
                        "mode": "quiet",
                        "disabled": true,
                        "rules": [
                            {"id": "quiet1", "shortcut": "MouseClick+MouseClick", "case": "", "action": "open_paths"}
                        ]
                    }
                },
                "prompts": [
                    {"id": "p1", "provider": "openai", "model": "gpt-4o-mini", "prompt": "{{selection}}"}
                ],
                "searchers": [
                    {"id": "s1", "url": "https://example.com/?q={{selection}}", "browser": "edge"}
                ],
                "scripts": [
                    {"id": "s1", "lang": "javascript", "script": "return data.selection"}
                ],
                "regexps": [{"id": "rx1", "pattern": "^[0-9]+$"}],
                "predicates": [{"id": "pred1", "script": "return true"}],
                "models": [{"id": "m1", "sample": "abc", "threshold": 0.5}],
                "providers": [
                    {"name": "local", "baseUrl": "http://127.0.0.1:11434/v1", "apiKey": "sk-local-secret"}
                ],
                "openaiApiKey": "sk-openai-secret",
                "ollamaHost": "http://127.0.0.1:11434",
                "forceGetSelection": true,
                "longPress": true,
                "longPressDuration": 1200,
                "iBeamCursor": false,
                "toolbarMaxActions": 8,
                "toolbarPosition": "top-right",
                "toolbarPositionOffsetX": 120,
                "toolbarPositionOffsetY": -30,
                "toolbarHideOnScroll": false,
                "toolbarAutoHide": true,
                "toolbarAutoHideDelay": 7,
                "historySize": 20,
                "blacklist": ["C:\\Program Files\\App\\app.exe", "https://example.org/*"],
                "toolbarSize": "large",
                "toolbarCornerRadius": 12,
                "toolbarOpacity": 80,
                "toolbarAnimation": "fade",
                "toolbarAnimationDuration": 180,
                "popupCornerRadius": 6,
                "popupOpacity": 90,
                "popupFontSize": 16,
                "popupLineWrapping": true,
                "popupPinned": true,
                "futureUnknown": {"keep": true}
            }
        })
        .to_string()
    }

    #[test]
    fn legacy_export_maps_supported_converted_unsupported_without_dropping() {
        let report = import_detailed(&legacy_export()).unwrap();
        assert_eq!(report.format, ImportFormat::LegacyExport);
        assert_eq!(
            report.source_meta.as_deref(),
            Some("TextGO v1.1.0 (windows)")
        );
        let (_, converted, unsupported) = report.counts();
        assert!(converted >= 4, "converted={converted}");
        assert_eq!(unsupported, 4, "unsupported={unsupported}");

        let cfg = &report.config;
        assert_eq!(cfg.schema_version, 1);
        assert_eq!(cfg.settings.toolbar_action_count, 8);
        assert_eq!(cfg.settings.toolbar_position, ToolbarPosition::TopRight);
        assert_eq!(cfg.settings.toolbar_position_offset_x, 120);
        assert_eq!(cfg.settings.toolbar_position_offset_y, -30);
        assert_eq!(cfg.settings.toolbar_size, ToolbarSize::Large);
        assert_eq!(cfg.settings.toolbar_scale, 112);
        assert_eq!(cfg.settings.toolbar_corner_radius, 12);
        assert_eq!(cfg.settings.toolbar_opacity, 80);
        assert_eq!(cfg.settings.toolbar_animation, ToolbarAnimation::Fade);
        assert_eq!(cfg.settings.toolbar_animation_duration, 180);
        assert_eq!(cfg.settings.popup_corner_radius, 6);
        assert_eq!(cfg.settings.popup_opacity, 90);
        assert_eq!(cfg.settings.popup_font_size, 16);
        assert!(cfg.settings.popup_line_wrapping);
        assert!(!cfg.settings.toolbar_hide_on_scroll);
        assert!(cfg.settings.toolbar_auto_hide);
        assert_eq!(cfg.settings.toolbar_auto_hide_delay, 7);
        assert_eq!(cfg.settings.history_size, 20);
        assert!(cfg.settings.long_press);
        assert_eq!(cfg.settings.long_press_duration, 1200);
        assert!(!cfg.settings.i_beam_cursor);
        assert_eq!(cfg.openai_api_key, "sk-openai-secret");
        assert_eq!(cfg.providers[0].api_key, "sk-local-secret");
        assert_eq!(cfg.settings.blacklist.len(), 2);
        assert!(!cfg.extra.contains_key("toolbarOpacity"));
        assert_eq!(cfg.extra["popupPinned"], true);
        assert_eq!(cfg.extra["futureUnknown"]["keep"], true);

        // Rules retained, including unsupported ones.
        assert_eq!(cfg.shortcuts.len(), 2);
        let rules = &cfg.shortcuts["MouseClick+MouseMove"].rules;
        assert_eq!(rules.len(), 6);
        assert_eq!(rules[2].case, "en", "old language code converted");
        assert_eq!(rules[4].output_mode, Some(OutputMode::Replace));
        assert_eq!(rules[5].action, "searcher-s1");
        assert!(cfg.shortcuts["MouseClick+MouseClick"].disabled);

        // Definitions retained.
        assert_eq!(cfg.prompts.len(), 1);
        assert_eq!(cfg.searchers.len(), 1);
        assert_eq!(cfg.scripts.len(), 1);
        assert_eq!(cfg.regexps.len(), 1);
        assert_eq!(cfg.predicates.len(), 1);
        assert_eq!(cfg.models.len(), 1);

        // Report marks each category.
        let find = |path: &str| report.items.iter().find(|i| i.path == path).unwrap();
        assert_eq!(
            find("shortcuts.MouseClick+MouseMove.rules[0]").status,
            ImportStatus::Supported
        );
        assert_eq!(
            find("shortcuts.MouseClick+MouseMove.rules[2]").status,
            ImportStatus::Converted
        );
        assert!(find("shortcuts.MouseClick+MouseMove.rules[2]")
            .message
            .contains("已转换旧版语言代码"));
        assert_eq!(
            find("shortcuts.MouseClick+MouseMove.rules[3]").status,
            ImportStatus::Supported
        );
        assert_eq!(
            find("shortcuts.MouseClick+MouseMove.rules[4]").status,
            ImportStatus::Supported
        );
        assert_eq!(
            find("settings.blacklist[1]").status,
            ImportStatus::Unsupported
        );
        assert_eq!(
            find("settings.toolbarOpacity").status,
            ImportStatus::Supported
        );
        assert_eq!(
            find("settings.toolbarAnimation").status,
            ImportStatus::Supported
        );
        assert_eq!(
            find("settings.popupFontSize").status,
            ImportStatus::Supported
        );
        assert_eq!(
            find("settings.popupPinned").status,
            ImportStatus::Unsupported
        );
        assert_eq!(find("providers[0]").status, ImportStatus::Converted);
        assert_eq!(
            find("settings.openaiApiKey").status,
            ImportStatus::Converted
        );
        assert_eq!(find("scripts[0]").status, ImportStatus::Supported);
        assert_eq!(find("predicates[0]").status, ImportStatus::Supported);
        assert_eq!(find("models[0]").status, ImportStatus::Unsupported);
        assert_eq!(find("prompts[0]").status, ImportStatus::Supported);
        assert_eq!(find("searchers[0]").status, ImportStatus::Supported);
        assert!(find("searchers[0]").message.contains("edge"));
        assert_eq!(cfg.searchers[0].browser.as_deref(), Some("edge"));
        assert!(report.applicable);
        assert!(report.issues.is_empty(), "issues={:?}", report.issues);
    }

    #[test]
    fn legacy_out_of_range_values_are_clamped_or_converted_with_report() {
        let json = serde_json::json!({
            "shortcuts": {},
            "toolbarMaxActions": 99,
            "toolbarPositionOffsetX": -999,
            "toolbarPositionOffsetY": 50,
            "toolbarAutoHideDelay": 30,
            "longPressDuration": 100,
            "historySize": -5,
            "blacklist": ["C:\\App\\x.exe", "https://site.test"]
        })
        .to_string();
        let report = import_detailed(&json).unwrap();
        assert_eq!(report.format, ImportFormat::LegacySettings);
        assert_eq!(report.config.settings.toolbar_action_count, 12);
        assert_eq!(report.config.settings.toolbar_position_offset_x, -200);
        assert_eq!(report.config.settings.toolbar_position_offset_y, 50);
        assert_eq!(report.config.settings.toolbar_auto_hide_delay, 10);
        assert_eq!(report.config.settings.long_press_duration, 500);
        assert_eq!(report.config.settings.history_size, 0);
        let find = |path: &str| report.items.iter().find(|i| i.path == path).unwrap();
        assert_eq!(
            find("settings.toolbarMaxActions").status,
            ImportStatus::Converted
        );
        assert!(find("settings.toolbarMaxActions").message.contains("12"));
        assert_eq!(
            find("settings.toolbarPositionOffsetY").status,
            ImportStatus::Supported
        );
        assert_eq!(
            find("settings.toolbarAutoHideDelay").status,
            ImportStatus::Converted
        );
        assert_eq!(
            find("settings.longPressDuration").status,
            ImportStatus::Converted
        );
        assert_eq!(find("settings.historySize").status, ImportStatus::Converted);
        assert!(report.issues.is_empty());
    }

    #[test]
    fn native_import_reports_rules_and_retains_unknown_fields() {
        let mut cfg = ConfigFile {
            schema_version: 1,
            ..ConfigFile::default()
        };
        cfg.shortcuts.insert(
            "MouseClick+MouseMove".into(),
            Shortcut {
                mode: ExecutionMode::Toolbar,
                rules: vec![
                    Rule {
                        id: "ok".into(),
                        shortcut: "MouseClick+MouseMove".into(),
                        case: "numbers".into(),
                        action: "copy".into(),
                        ..Default::default()
                    },
                    Rule {
                        id: "bad".into(),
                        shortcut: "MouseClick+MouseMove".into(),
                        case: "en".into(),
                        action: "cut".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        cfg.extra
            .insert("future".into(), serde_json::json!({"x": 1}));
        let report = import_detailed(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(report.format, ImportFormat::Native);
        assert_eq!(report.config.extra["future"]["x"], 1);
        let ok = report
            .items
            .iter()
            .find(|i| i.path.ends_with("rules[0]"))
            .unwrap();
        assert_eq!(ok.status, ImportStatus::Supported);
        let bad = report
            .items
            .iter()
            .find(|i| i.path.ends_with("rules[1]"))
            .unwrap();
        assert_eq!(bad.status, ImportStatus::Unsupported);
        assert!(bad.message.contains("自然语言") || bad.message.contains("剪切"));
        assert!(report.applicable);
    }

    #[test]
    fn native_import_matches_implemented_runtime_capabilities() {
        let json = serde_json::json!({
            "schemaVersion": 1,
            "scripts": [
                {"id": "text-statistics", "lang": "javascript", "script": "function process(d){ return String(d.selection.length) }"},
                {"id": "no-lang", "script": "return 1"}
            ],
            "predicates": [
                {"id": "is-upper", "script": "return selection === selection.toUpperCase()"},
                {"id": "empty-pred", "script": "   "}
            ],
            "actionGroups": [
                {"id": "g1", "name": "排版", "actions": [{"action": "trim"}]}
            ],
            "shortcuts": {
                "MouseClick": {
                    "mode": "toolbar",
                    "rules": [
                        {"id": "r-script", "action": "script-text-statistics", "case": "", "outputMode": "replace"},
                        {"id": "r-popup-script", "action": "script-text-statistics", "case": "", "outputMode": "popup"},
                        {"id": "r-paste", "action": "paste", "case": ""},
                        {"id": "r-pred", "action": "copy", "case": "predicate-is-upper"},
                        {"id": "r-zh", "action": "copy", "case": "zh"},
                        {"id": "r-prog", "action": "copy", "case": PROGRAMMING_CASES[0]},
                        {"id": "r-loc", "action": "extension-editor-jump", "case": "editor_jump_location"},
                        {"id": "r-group", "action": "group-g1", "case": ""}
                    ]
                },
                "MouseClick+MouseMove": {
                    "mode": "quiet",
                    "rules": [
                        {"id": "q-group", "action": "group-g1", "case": ""}
                    ]
                }
            }
        });
        let report = import_detailed(&json.to_string()).unwrap();
        let find = |path: &str| report.items.iter().find(|i| i.path == path).unwrap();

        assert_eq!(find("scripts[0]").status, ImportStatus::Supported);
        assert_eq!(find("scripts[1]").status, ImportStatus::Unsupported);
        let with_default = serde_json::from_str::<crate::model::Script>(
            r#"{"id":"stats","lang":"javascript","script":"function process(d){return '1'}"}"#,
        );
        assert!(with_default.is_ok());
        let mut popup_script: crate::model::Script = with_default.unwrap();
        assert_eq!(popup_script.output_mode, None);
        popup_script.output_mode = Some(OutputMode::Popup);
        let mut items = Vec::new();
        report_script_definition(&mut items, 9, &popup_script);
        assert_eq!(items[0].status, ImportStatus::Supported);
        assert!(items[0].message.contains("默认输出：弹窗"), "{}", items[0].message);
        assert_eq!(find("predicates[0]").status, ImportStatus::Supported);
        assert_eq!(find("predicates[1]").status, ImportStatus::Unsupported);
        assert_eq!(find("actionGroups[0]").status, ImportStatus::Supported);

        let r = |i: usize| find(&format!("shortcuts.MouseClick.rules[{i}]")).status;
        assert_eq!(r(0), ImportStatus::Supported, "脚本+替换选区");
        assert_eq!(r(1), ImportStatus::Supported, "脚本+弹窗输出走通用结果弹窗");
        assert_eq!(r(2), ImportStatus::Supported, "paste");
        assert_eq!(r(3), ImportStatus::Supported, "条件脚本匹配");
        assert_eq!(r(4), ImportStatus::Supported, "自然语言匹配");
        assert_eq!(r(5), ImportStatus::Supported, "编程语言匹配");
        assert_eq!(r(6), ImportStatus::Supported, "编辑器跳转（工具栏）");
        assert_eq!(r(7), ImportStatus::Supported, "动作组（工具栏）");
        assert_eq!(
            find("shortcuts.MouseClick+MouseMove.rules[0]").status,
            ImportStatus::Unsupported,
            "动作组在静默模式下不执行"
        );
        assert!(report.applicable, "issues={:?}", report.issues);

        // Dangling script/model references are marked Unsupported and block application.
        let dangling = import_detailed(
            &serde_json::json!({
                "schemaVersion": 1,
                "models": [{"id": "m1", "threshold": 0.5}],
                "shortcuts": {
                    "MouseClick": {
                        "mode": "toolbar",
                        "rules": [
                            {"id": "r-missing-script", "action": "script-ghost", "case": ""},
                            {"id": "r-model", "action": "copy", "case": "model-m1"}
                        ]
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(dangling.items[0].status, ImportStatus::Unsupported);
        assert_eq!(dangling.items[1].status, ImportStatus::Unsupported);
        assert!(dangling.items[1].message.contains("自定义模型匹配器"));
        assert!(!dangling.applicable);
    }

    #[test]
    fn native_invalid_schema_is_reported_not_applicable_and_malformed_is_error() {
        let report = import_detailed("{}").unwrap();
        assert_eq!(report.format, ImportFormat::Native);
        assert!(!report.applicable);
        assert!(report.issues.iter().any(|i| i.path == "schemaVersion"));
        assert!(import_detailed("{bad").is_err());
        assert!(import_detailed("[]").is_err());
        assert!(import_detailed(r#"{"hello": 1}"#).is_err());
    }

    #[test]
    fn legacy_export_with_bad_shortcuts_fails_loudly_instead_of_dropping_rules() {
        let json = serde_json::json!({
            "appName": "TextGO",
            "appVersion": "1.1.0",
            "osType": "windows",
            "settings": { "shortcuts": "not-an-object" }
        })
        .to_string();
        let err = import_detailed(&json).unwrap_err();
        assert!(err.contains("shortcuts"), "err={err}");
    }

    #[test]
    fn legacy_export_extraction_helper_only_accepts_wrapper() {
        let (settings, meta) = legacy_export_settings(&legacy_export()).unwrap();
        assert_eq!(meta.as_deref(), Some("TextGO v1.1.0 (windows)"));
        assert!(settings.contains_key("shortcuts"));
        assert!(legacy_export_settings("{}").is_err());
    }

    #[test]
    fn legacy_runtime_paths_are_imported_as_supported_and_history_remains_unmigrated() {
        let json = serde_json::json!({
            "appName": "TextGO",
            "appVersion": "1.1.0",
            "osType": "windows",
            "settings": {
                "shortcuts": {},
                "nodePath": "D:////Tools////node.exe",
                "denoPath": "",
                "pythonPath": "D:////Python////python.exe",
                "entries": [{"id": "old", "selection": "secret"}],
                "historySize": 10
            }
        })
        .to_string();
        let report = import_detailed(&json).unwrap();
        assert_eq!(report.config.settings.node_path, "D:////Tools////node.exe");
        assert_eq!(report.config.settings.deno_path, "");
        assert_eq!(
            report.config.settings.python_path,
            "D:////Python////python.exe"
        );
        assert_eq!(report.config.settings.history_size, 10);
        let status = |path: &str| {
            report
                .items
                .iter()
                .find(|item| item.path == path)
                .map(|item| item.status)
        };
        assert_eq!(status("settings.nodePath"), Some(ImportStatus::Supported));
        assert_eq!(status("settings.denoPath"), Some(ImportStatus::Supported));
        assert_eq!(status("settings.pythonPath"), Some(ImportStatus::Supported));
        assert_eq!(status("settings.entries"), Some(ImportStatus::Unsupported));
        assert!(!serde_json::to_string(&report.config)
            .unwrap()
            .contains("old-history-secret"));
        assert!(report.config.extra.contains_key("entries"));
    }
}
