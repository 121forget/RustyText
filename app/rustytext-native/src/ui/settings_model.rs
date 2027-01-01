//! Pure state helpers for the settings view (T13).
//!
//! Keeps field parsing, field registry generation, issue mapping and list
//! mutations outside GPUI so they are unit-testable without a window.

use rustytext_core::ai::{resolve_provider, BUILTIN_SERVICES};
use rustytext_core::config::{
    validate_config, ValidationIssue, BUILTIN_ACTIONS, CURRENT_SCHEMA_VERSION,
};
use rustytext_core::matcher::{BUILTIN_CASES, PROGRAMMING_CASES};
use rustytext_core::model::{
    ActionGroup, AppJump, ConfigFile, DisplayMode, ExecutionMode, GroupAction, Model, OutputMode,
    Predicate, Prompt, Regexp, Rule, Script, ScriptLang, Searcher, Shortcut, NATURAL_CASES,
};
use rustytext_core::shortcut::{
    classify_shortcut, is_mouse_shortcut, KeyboardShortcut, ShortcutKind, MOD_ALT, MOD_CONTROL,
    MOD_META, MOD_SHIFT,
};

/// Navigation targets. `Home` is the shortcuts overview; the recognition and
/// action definitions are split into two groups, mirroring the reference
/// settings menu (custom recognitions / custom actions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    Home,
    Models,
    Regexps,
    Predicates,
    Prompts,
    Scripts,
    Searchers,
    Apps,
    Services,
    General,
    Extensions,
    Toolbar,
    About,
}

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Tab::Home => "全局快捷键",
            Tab::Models => "分类模型",
            Tab::Regexps => "正则表达式",
            Tab::Predicates => "JavaScript 脚本",
            Tab::Prompts => "AI 对话",
            Tab::Scripts => "脚本执行",
            Tab::Searchers => "网页搜索",
            Tab::Apps => "跳转应用",
            Tab::Services => "服务凭证",
            Tab::General => "常规设置",
            Tab::Extensions => "扩展设置",
            Tab::Toolbar => "外观设置",
            Tab::About => "关于",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Tab::Home => "home",
            Tab::Models => "models",
            Tab::Regexps => "regexps",
            Tab::Predicates => "predicates",
            Tab::Prompts => "prompts",
            Tab::Scripts => "scripts",
            Tab::Searchers => "searchers",
            Tab::Apps => "apps",
            Tab::Services => "services",
            Tab::General => "general",
            Tab::Extensions => "extensions",
            Tab::Toolbar => "toolbar",
            Tab::About => "about",
        }
    }
}

/// Description of one text input bound to a config field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldSpec {
    pub key: String,
    pub value: String,
    pub masked: bool,
    pub placeholder: &'static str,
    pub issue_path: Option<String>,
}

fn push(
    out: &mut Vec<FieldSpec>,
    key: impl Into<String>,
    value: impl Into<String>,
    masked: bool,
    placeholder: &'static str,
    issue_path: Option<String>,
) {
    out.push(FieldSpec {
        key: key.into(),
        value: value.into(),
        masked,
        placeholder,
        issue_path,
    });
}

/// Every editable text field for the current draft, in tab order.
pub fn field_specs(config: &ConfigFile) -> Vec<FieldSpec> {
    let mut out = Vec::new();
    push(
        &mut out,
        "general.long_press_duration",
        config.settings.long_press_duration.to_string(),
        false,
        "500 - 2000 毫秒",
        Some("settings.longPressDuration".into()),
    );
    push(
        &mut out,
        "general.history_size",
        config.settings.history_size.to_string(),
        false,
        ">= 0",
        Some("settings.historySize".into()),
    );
    push(
        &mut out,
        "general.blacklist",
        config.settings.blacklist.join("; "),
        false,
        "应用路径通配符，用 ; 分隔，如 C:\\App\\*.exe",
        None,
    );
    push(
        &mut out,
        "general.show_in_system_tray",
        config.settings.show_in_system_tray.to_string(),
        false,
        "true / false",
        Some("settings.showInSystemTray".into()),
    );
    push(
        &mut out,
        "general.editor_project_path",
        config.settings.editor_project_path.clone(),
        false,
        "无法自动定位时使用的项目目录",
        Some("settings.editorProjectPath".into()),
    );
    push(
        &mut out,
        "general.editor_code_path",
        config.settings.editor_code_path.clone(),
        false,
        "输入编辑器程序的完整路径",
        Some("settings.editorCodePath".into()),
    );
    push(
        &mut out,
        "extensions.editor_jump_toolbar_auto_add",
        config.settings.editor_jump_toolbar_auto_add.to_string(),
        false,
        "true / false",
        None,
    );
    push(
        &mut out,
        "extensions.ocr_shortcut",
        config.settings.ocr_shortcut.clone(),
        false,
        "F5 或 Control+Shift+KeyO；留空不注册",
        None,
    );
    push(
        &mut out,
        "extensions.ocr_engine",
        config.settings.ocr_engine.clone(),
        false,
        "winrt / rapidocr（默认 winrt）",
        None,
    );
    push(
        &mut out,
        "toolbar.action_count",
        config.settings.toolbar_action_count.to_string(),
        false,
        "0 - 12（0 不显示工具栏按钮）",
        Some("settings.toolbarActionCount".into()),
    );
    push(
        &mut out,
        "toolbar.offset_x",
        config.settings.toolbar_position_offset_x.to_string(),
        false,
        "-200 - 200 逻辑像素",
        Some("settings.toolbarPositionOffsetX".into()),
    );
    push(
        &mut out,
        "toolbar.offset_y",
        config.settings.toolbar_position_offset_y.to_string(),
        false,
        "-200 - 200 逻辑像素",
        Some("settings.toolbarPositionOffsetY".into()),
    );
    push(
        &mut out,
        "toolbar.auto_hide_delay",
        config.settings.toolbar_auto_hide_delay.to_string(),
        false,
        "1 - 10 秒",
        Some("settings.toolbarAutoHideDelay".into()),
    );

    for (si, (name, section)) in config.shortcuts.iter().enumerate() {
        for (ri, rule) in section.rules.iter().enumerate() {
            let base = format!("shortcuts.{name}.rules[{ri}]");
            push(
                &mut out,
                format!("rule:{si}:{ri}:id"),
                rule.id.clone(),
                false,
                "规则 id（可空）",
                None,
            );
            push(
                &mut out,
                format!("rule:{si}:{ri}:case"),
                rule.case.clone(),
                false,
                "如 url / py / en / regexp-<id> / predicate-<id> / 留空匹配全部",
                Some(format!("{base}.case")),
            );
            push(
                &mut out,
                format!("rule:{si}:{ri}:action"),
                rule.action.clone(),
                false,
                "如 copy / open_urls / searcher-<id> / prompt-<id> / group-<id>",
                Some(format!("{base}.action")),
            );
            let group_name = rule
                .action
                .strip_prefix(rustytext_core::constants::GROUP_MARK)
                .and_then(|id| config.action_groups.iter().find(|g| g.id == id))
                .map(|g| g.name.clone())
                .unwrap_or_default();
            push(
                &mut out,
                format!("rule:{si}:{ri}:group_name"),
                group_name,
                false,
                "动作组名称",
                None,
            );
        }
    }

    for (mi, model) in config.models.iter().enumerate() {
        push(
            &mut out,
            format!("model:{mi}:id"),
            model.id.clone(),
            false,
            "模型 id（用于 model-<id>）",
            None,
        );
        push(
            &mut out,
            format!("model:{mi}:sample"),
            model.sample.clone(),
            false,
            "训练样本文本（每行一条）",
            None,
        );
        push(
            &mut out,
            format!("model:{mi}:threshold"),
            model.threshold.to_string(),
            false,
            "置信度阈值 0.0 - 1.0",
            None,
        );
    }

    for (ri, regexp) in config.regexps.iter().enumerate() {
        push(
            &mut out,
            format!("regexp:{ri}:id"),
            regexp.id.clone(),
            false,
            "正则 id（用于 regexp-<id>）",
            None,
        );
        push(
            &mut out,
            format!("regexp:{ri}:pattern"),
            regexp.pattern.clone(),
            false,
            "JavaScript 正则表达式，如 ^\\d{4}$",
            None,
        );
        push(
            &mut out,
            format!("regexp:{ri}:flags"),
            regexp.flags.clone().unwrap_or_default(),
            false,
            "标志位，如 i / m / s / y",
            None,
        );
    }

    for (pi, predicate) in config.predicates.iter().enumerate() {
        push(
            &mut out,
            format!("predicate:{pi}:id"),
            predicate.id.clone(),
            false,
            "脚本 id（用于 predicate-<id>）",
            None,
        );
        push(
            &mut out,
            format!("predicate:{pi}:script"),
            predicate.script.clone(),
            false,
            "function matches(data) { return data.selection.length > 0; }",
            None,
        );
    }

    for (si, script) in config.scripts.iter().enumerate() {
        push(
            &mut out,
            format!("script:{si}:id"),
            script.id.clone(),
            false,
            "脚本 id（用于 script-<id>）",
            None,
        );
        push(
            &mut out,
            format!("script:{si}:script"),
            script.script.clone(),
            false,
            "脚本源码；JavaScript 需返回字符串或 JSON 字符串",
            None,
        );
    }

    for (pi, prompt) in config.prompts.iter().enumerate() {
        push(
            &mut out,
            format!("prompt:{pi}:id"),
            prompt.id.clone(),
            false,
            "输入动作名称",
            None,
        );
        push(
            &mut out,
            format!("prompt:{pi}:provider"),
            prompt.provider.clone(),
            false,
            "openai / openrouter / ollama / 自定义服务名",
            Some(format!("prompts[{pi}]")),
        );
        push(
            &mut out,
            format!("prompt:{pi}:model"),
            prompt.model.clone(),
            false,
            "模型名，如 gpt-4o-mini",
            Some(format!("prompts[{pi}]")),
        );
        push(
            &mut out,
            format!("prompt:{pi}:system_prompt"),
            prompt.options.system_prompt.clone().unwrap_or_default(),
            false,
            "系统提示词（可选，支持 {{targetLanguage}} 等）",
            None,
        );
        push(
            &mut out,
            format!("prompt:{pi}:prompt"),
            prompt.prompt.clone(),
            false,
            "用户提示词，支持 {{selection}} {{clipboard}} {{datetime}}",
            None,
        );
        push(
            &mut out,
            format!("prompt:{pi}:max_tokens"),
            prompt
                .options
                .max_tokens
                .map(|value| value.to_string())
                .unwrap_or_default(),
            false,
            "0 或留空：使用供应商默认值",
            None,
        );
        push(
            &mut out,
            format!("prompt:{pi}:temperature"),
            prompt
                .options
                .temperature
                .map(|value| value.to_string())
                .unwrap_or_default(),
            false,
            "temperature（可选，0.0 - 2.0）",
            None,
        );
    }

    for (si, searcher) in config.searchers.iter().enumerate() {
        push(
            &mut out,
            format!("searcher:{si}:id"),
            searcher.id.clone(),
            false,
            "搜索 id（用于 searcher-<id>）",
            None,
        );
        push(
            &mut out,
            format!("searcher:{si}:browser"),
            searcher.browser.clone().unwrap_or_default(),
            false,
            "留空则使用默认浏览器",
            None,
        );
        push(
            &mut out,
            format!("searcher:{si}:url"),
            searcher.url.clone(),
            false,
            "https://example.com/search?q={{selection}}",
            Some(format!("searchers[{si}].url")),
        );
    }

    for (ai, app) in config.apps.iter().enumerate() {
        push(&mut out, format!("app:{ai}:id"), app.id.clone(), false, "动作 id（用于 app-<id>）", None);
        push(&mut out, format!("app:{ai}:target"), app.target.clone(), false, "应用 exe 路径、协议 URI 或 shell:AppsFolder\\...", Some(format!("apps[{ai}].target")));
        push(&mut out, format!("app:{ai}:args_template"), app.args_template.clone(), false, "参数模板，支持 {{selection}}、{{clipboard}}", None);
    }

    for (pi, provider) in config.providers.iter().enumerate() {
        push(
            &mut out,
            format!("provider:{pi}:name"),
            provider.name.clone(),
            false,
            "自定义服务名（用于提示词 provider）",
            None,
        );
        push(
            &mut out,
            format!("provider:{pi}:base_url"),
            provider.base_url.clone(),
            false,
            "OpenAI 兼容 Base URL，如 http://127.0.0.1:11434/v1",
            None,
        );
        push(
            &mut out,
            format!("provider:{pi}:api_key"),
            provider.api_key.clone(),
            true,
            "API Key（保存后由 DPAPI 加密，落盘不可见）",
            None,
        );
    }

    push(
        &mut out,
        "secret:openai",
        config.openai_api_key.clone(),
        true,
        "OpenAI API Key（DPAPI 加密保存）",
        None,
    );
    push(
        &mut out,
        "secret:openrouter",
        config.openrouter_api_key.clone(),
        true,
        "OpenRouter API Key（DPAPI 加密保存）",
        None,
    );
    push(
        &mut out,
        "secret:anthropic",
        config.anthropic_api_key.clone(),
        true,
        "Anthropic API Key（DPAPI 加密保存）",
        None,
    );
    push(
        &mut out,
        "secret:gemini",
        config.gemini_api_key.clone(),
        true,
        "Google Gemini API Key（DPAPI 加密保存）",
        None,
    );
    push(
        &mut out,
        "secret:xai",
        config.xai_api_key.clone(),
        true,
        "xAI API Key（DPAPI 加密保存）",
        None,
    );
    push(
        &mut out,
        "secret:deepseek",
        config.deepseek_api_key.clone(),
        true,
        "DeepSeek API Key（DPAPI 加密保存）",
        None,
    );
    push(
        &mut out,
        "secret:ollama_host",
        config.ollama_host.clone(),
        false,
        "Ollama 服务地址（可选，留空用默认）",
        None,
    );
    push(
        &mut out,
        "secret:lmstudio_host",
        config.lmstudio_host.clone(),
        false,
        "LM Studio 服务地址（可选，留空用默认）",
        None,
    );
    out
}

fn parse_i64(value: &str, label: &str) -> Result<i64, String> {
    value
        .trim()
        .parse::<i64>()
        .map_err(|_| format!("{label} 必须是整数"))
}

fn parse_optional_i64(value: &str, label: &str) -> Result<Option<i64>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        trimmed
            .parse::<i64>()
            .map(Some)
            .map_err(|_| format!("{label} 必须是整数或留空"))
    }
}

fn parse_optional_f64(value: &str, label: &str) -> Result<Option<f64>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = trimmed
        .parse::<f64>()
        .map_err(|_| format!("{label} 必须是数字或留空"))?;
    if !parsed.is_finite() {
        return Err(format!("{label} 必须是有限数字"));
    }
    Ok(Some(parsed))
}

fn parse_required_f64(value: &str, label: &str) -> Result<f64, String> {
    let parsed = value
        .trim()
        .parse::<f64>()
        .map_err(|_| format!("{label} 必须是数字"))?;
    if !parsed.is_finite() {
        return Err(format!("{label} 必须是有限数字"));
    }
    if !(0.0..=1.0).contains(&parsed) {
        return Err(format!("{label} 必须在 0.0 - 1.0 之间"));
    }
    Ok(parsed)
}

fn rule_mut(config: &mut ConfigFile, si: usize, ri: usize) -> Result<&mut Rule, String> {
    config
        .shortcuts
        .iter_mut()
        .nth(si)
        .and_then(|(_, section)| section.rules.get_mut(ri))
        .ok_or_else(|| "条目已不存在".to_string())
}

fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// Apply one text field value to the draft. Parsing failures return a message
/// without modifying the previous numeric/optional value.
pub fn apply_field(config: &mut ConfigFile, key: &str, value: &str) -> Result<(), String> {
    let parts: Vec<&str> = key.split(':').collect();
    match key {
        "new_shortcut" => Ok(()),
        "general.long_press_duration" => {
            config.settings.long_press_duration = parse_i64(value, "长按时长")?;
            Ok(())
        }
        "general.history_size" => {
            config.settings.history_size = parse_i64(value, "历史上限")?;
            Ok(())
        }
        "general.show_in_system_tray" => {
            config.settings.show_in_system_tray = match value.trim() {
                "true" => true,
                "false" => false,
                _ => return Err("系统托盘显示设置必须是 true 或 false".into()),
            };
            Ok(())
        }
        "general.blacklist" => {
            config.settings.blacklist = value
                .split([';', '\n', '\r'])
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect();
            Ok(())
        }
        "general.editor_project_path" => {
            config.settings.editor_project_path = value.trim().to_string();
            Ok(())
        }
        "general.editor_code_path" => {
            config.settings.editor_code_path = value.trim().to_string();
            Ok(())
        }
        "extensions.editor_jump_toolbar_auto_add" => {
            config.settings.editor_jump_toolbar_auto_add = match value.trim() {
                "true" => true,
                "false" => false,
                _ => return Err("工具栏自动追加设置必须是 true 或 false".into()),
            };
            Ok(())
        }
        "extensions.ocr_shortcut" => {
            let trimmed = value.trim().to_string();
            if !trimmed.is_empty() {
                match rustytext_core::shortcut::KeyboardShortcut::parse(&trimmed) {
                    Ok(parsed) => {
                        let is_function_key = parsed
                            .key
                            .strip_prefix('F')
                            .and_then(|rest| rest.parse::<u32>().ok())
                            .is_some_and(|n| (1..=24).contains(&n));
                        if parsed.modifiers == 0 && !is_function_key {
                            return Err(
                                "截屏取字快捷键：单独按键仅支持 F1–F24，其他按键需搭配 Ctrl / Alt / Shift / Win"
                                    .into(),
                            );
                        }
                    }
                    Err(err) => {
                        return Err(format!("截屏取字快捷键无效：{err}；可用「录入快捷键」直接按键"));
                    }
                }
            }
            config.settings.ocr_shortcut = trimmed;
            Ok(())
        }
        "extensions.ocr_engine" => {
            let engine = value.trim().to_ascii_lowercase();
            match engine.as_str() {
                "" | "winrt" | "rapidocr" => {
                    config.settings.ocr_engine = engine;
                    crate::ocr::set_engine(&config.settings.ocr_engine);
                    Ok(())
                }
                _ => Err("OCR 引擎只能是 winrt 或 rapidocr".into()),
            }
        }
        "toolbar.action_count" => {
            config.settings.toolbar_action_count = parse_i64(value, "工具栏动作数")?;
            Ok(())
        }
        "toolbar.offset_x" => {
            config.settings.toolbar_position_offset_x = parse_i64(value, "X 偏移")?;
            Ok(())
        }
        "toolbar.offset_y" => {
            config.settings.toolbar_position_offset_y = parse_i64(value, "Y 偏移")?;
            Ok(())
        }
        "toolbar.auto_hide_delay" => {
            config.settings.toolbar_auto_hide_delay = parse_i64(value, "自动隐藏延迟")?;
            Ok(())
        }
        "secret:openai" => {
            config.openai_api_key = value.to_string();
            Ok(())
        }
        "secret:openrouter" => {
            config.openrouter_api_key = value.to_string();
            Ok(())
        }
        "secret:anthropic" => {
            config.anthropic_api_key = value.to_string();
            Ok(())
        }
        "secret:gemini" => {
            config.gemini_api_key = value.to_string();
            Ok(())
        }
        "secret:xai" => {
            config.xai_api_key = value.to_string();
            Ok(())
        }
        "secret:deepseek" => {
            config.deepseek_api_key = value.to_string();
            Ok(())
        }
        "secret:ollama_host" => {
            config.ollama_host = value.to_string();
            Ok(())
        }
        "secret:lmstudio_host" => {
            config.lmstudio_host = value.to_string();
            Ok(())
        }
        "editor_jump_toolbar_auto_add" => {
            config.settings.editor_jump_toolbar_auto_add = match value.trim() {
                "true" => true,
                "false" => false,
                _ => return Err("工具栏自动追加设置必须是 true 或 false".into()),
            };
            Ok(())
        }
        _ => {
            let index = parts
                .get(1)
                .and_then(|v| v.parse::<usize>().ok())
                .ok_or_else(|| "未知字段".to_string())?;
            match parts.first().copied() {
                Some("rule") => {
                    let ri = parts
                        .get(2)
                        .and_then(|v| v.parse::<usize>().ok())
                        .ok_or_else(|| "未知字段".to_string())?;
                    let field = *parts.get(3).ok_or_else(|| "未知字段".to_string())?;
                    let rule = rule_mut(config, index, ri)?;
                    match field {
                        "id" => rule.id = value.to_string(),
                        "case" => rule.case = value.to_string(),
                        "action" => rule.action = value.to_string(),
                        "group_name" => {
                            let group_id = rule
                                .action
                                .strip_prefix(rustytext_core::constants::GROUP_MARK)
                                .map(str::to_string);
                            if let Some(id) = group_id {
                                if let Some(group) =
                                    config.action_groups.iter_mut().find(|g| g.id == id)
                                {
                                    group.name = value.to_string();
                                }
                            }
                            return Ok(());
                        }
                        _ => return Err("未知规则字段".into()),
                    }
                    Ok(())
                }
                Some("model") => {
                    let model = config
                        .models
                        .get_mut(index)
                        .ok_or_else(|| "条目已不存在".to_string())?;
                    match *parts.get(2).ok_or_else(|| "未知字段".to_string())? {
                        "id" => model.id = value.to_string(),
                        "sample" => model.sample = value.to_string(),
                        "threshold" => {
                            model.threshold = parse_required_f64(value, "置信度阈值")?;
                        }
                        _ => return Err("未知模型字段".into()),
                    }
                    Ok(())
                }
                Some("regexp") => {
                    let regexp = config
                        .regexps
                        .get_mut(index)
                        .ok_or_else(|| "条目已不存在".to_string())?;
                    match *parts.get(2).ok_or_else(|| "未知字段".to_string())? {
                        "id" => regexp.id = value.to_string(),
                        "pattern" => regexp.pattern = value.to_string(),
                        "flags" => regexp.flags = non_empty(value),
                        _ => return Err("未知正则字段".into()),
                    }
                    Ok(())
                }
                Some("predicate") => {
                    let predicate = config
                        .predicates
                        .get_mut(index)
                        .ok_or_else(|| "条目已不存在".to_string())?;
                    match *parts.get(2).ok_or_else(|| "未知字段".to_string())? {
                        "id" => predicate.id = value.to_string(),
                        "script" => predicate.script = value.to_string(),
                        _ => return Err("未知脚本字段".into()),
                    }
                    Ok(())
                }
                Some("script") => {
                    let script = config
                        .scripts
                        .get_mut(index)
                        .ok_or_else(|| "条目已不存在".to_string())?;
                    match *parts.get(2).ok_or_else(|| "未知字段".to_string())? {
                        "id" => script.id = value.to_string(),
                        "script" => script.script = value.to_string(),
                        _ => return Err("未知脚本字段".into()),
                    }
                    Ok(())
                }
                Some("prompt") => {
                    let prompt = config
                        .prompts
                        .get_mut(index)
                        .ok_or_else(|| "条目已不存在".to_string())?;
                    let field = *parts.get(2).ok_or_else(|| "未知字段".to_string())?;
                    match field {
                        "id" => prompt.id = value.to_string(),
                        "provider" => prompt.provider = value.to_string(),
                        "model" => prompt.model = value.to_string(),
                        "system_prompt" => prompt.options.system_prompt = non_empty(value),
                        "prompt" => prompt.prompt = value.to_string(),
                        "target_language" => prompt.target_language = non_empty(value),
                        "max_tokens" => {
                            let limit = parse_optional_i64(value, "最大令牌数")?;
                            if limit.is_some_and(|n| n < 0) {
                                return Err("最大令牌数不能为负数".into());
                            }
                            prompt.options.max_tokens = limit.filter(|n| *n > 0);
                        }
                        "temperature" => {
                            prompt.options.temperature = parse_optional_f64(value, "温度")?
                        }
                        "top_p" => prompt.options.top_p = parse_optional_f64(value, "Top-P")?,
                        _ => return Err("未知提示词字段".into()),
                    }
                    Ok(())
                }
                Some("searcher") => {
                    let searcher = config
                        .searchers
                        .get_mut(index)
                        .ok_or_else(|| "条目已不存在".to_string())?;
                    match *parts.get(2).ok_or_else(|| "未知字段".to_string())? {
                        "id" => searcher.id = value.to_string(),
                        "browser" => {
                            let browser = value.trim();
                            searcher.browser = (!browser.is_empty()).then(|| browser.to_string());
                        }
                        "url" => searcher.url = value.to_string(),
                        _ => return Err("未知搜索字段".into()),
                    }
                    Ok(())
                }
                Some("app") => {
                    let field = *parts.get(2).ok_or_else(|| "未知应用字段".to_string())?;
                    if field == "id" {
                        let new_id = value.trim();
                        if new_id.is_empty() {
                            return Err("应用标识不能为空".into());
                        }
                        if config.apps.iter().enumerate().any(|(i, app)| i != index && app.id == new_id) {
                            return Err("应用标识已存在".into());
                        }
                        let old_id = config.apps.get(index).ok_or_else(|| "条目已不存在".to_string())?.id.clone();
                        config.apps[index].id = new_id.to_string();
                        if old_id != new_id {
                            let old_action = format!("{}{}", rustytext_core::constants::APP_MARK, old_id);
                            let new_action = format!("{}{}", rustytext_core::constants::APP_MARK, new_id);
                            for section in config.shortcuts.values_mut() {
                                for rule in &mut section.rules {
                                    if rule.action == old_action { rule.action = new_action.clone(); }
                                }
                            }
                            for group in &mut config.action_groups {
                                for item in &mut group.actions {
                                    if item.action == old_action { item.action = new_action.clone(); }
                                }
                            }
                        }
                    } else {
                        let app = config.apps.get_mut(index).ok_or_else(|| "条目已不存在".to_string())?;
                        match field {
                            "target" => app.target = value.trim().to_string(),
                            "args_template" => app.args_template = value.to_string(),
                            _ => return Err("未知应用字段".into()),
                        }
                    }
                    Ok(())
                }
                Some("provider") => {
                    let provider = config
                        .providers
                        .get_mut(index)
                        .ok_or_else(|| "条目已不存在".to_string())?;
                    match *parts.get(2).ok_or_else(|| "未知字段".to_string())? {
                        "name" => {
                            let old = std::mem::replace(&mut provider.name, value.to_string());
                            if old != value
                                && !rustytext_core::ai::is_builtin_service(&old)
                                && !rustytext_core::ai::is_builtin_service(value)
                                && !config.service_thinking.contains_key(value)
                            {
                                if let Some(setting) = config.service_thinking.remove(&old) {
                                    config.service_thinking.insert(value.to_string(), setting);
                                }
                            }
                        }
                        "base_url" => provider.base_url = value.to_string(),
                        "api_key" => provider.api_key = value.to_string(),
                        _ => return Err("未知服务字段".into()),
                    }
                    Ok(())
                }
                _ => Err("未知字段".into()),
            }
        }
    }
}

/// Short label shown next to an input.
pub fn field_label(key: &str) -> &'static str {
    match key {
        "new_shortcut" => "新快捷键组名",
        "general.long_press_duration" => "长按时长（毫秒）",
        "general.history_size" => "历史记录上限",
        "general.show_in_system_tray" => "在系统托盘显示",
        "general.blacklist" => "黑名单（应用路径通配符，用 ; 分隔）",
        "general.editor_project_path" => "跳到编辑器：项目目录",
        "general.editor_code_path" => "跳到编辑器：目标程序",
        "extensions.editor_jump_toolbar_auto_add" => "拖拽工具栏自动追加跳转按钮",
        "extensions.ocr_shortcut" => "截屏取字：全局快捷键",
        "extensions.ocr_engine" => "截屏取字：识别引擎",
        "toolbar.action_count" => "工具栏最多显示动作数",
        "toolbar.offset_x" => "X 偏移",
        "toolbar.offset_y" => "Y 偏移",
        "toolbar.auto_hide_delay" => "自动隐藏延迟（秒）",
        "secret:openai" => "OpenAI API Key",
        "secret:openrouter" => "OpenRouter API Key",
        "secret:anthropic" => "Anthropic API Key",
        "secret:gemini" => "Google Gemini API Key",
        "secret:xai" => "xAI API Key",
        "secret:deepseek" => "DeepSeek API Key",
        "secret:ollama_host" => "Ollama 地址",
        "secret:lmstudio_host" => "LM Studio 地址",
        other => match other.split(':').nth(3) {
            Some("group_name") => "动作组名称",
            Some("id") => "规则 ID",
            Some("case") => "文本类型 / 条件 case",
            Some("action") => "动作 action",
            _ => match other.split(':').nth(2) {
                Some("id") if other.starts_with("prompt:") || other.starts_with("app:") => "动作名称",
                Some("target") if other.starts_with("app:") => "目标应用",
                Some("args_template") if other.starts_with("app:") => "启动参数模板",
                Some("id") => "ID",
                Some("provider") => "模型提供商",
                Some("model") => "模型",
                Some("system_prompt") => "系统提示词",
                Some("prompt") => "提示词",
                Some("target_language") => "目标语言",
                Some("max_tokens") => "最大令牌数",
                Some("temperature") => "温度",
                Some("top_p") => "Top-P",
                Some("browser") => "浏览器",
                Some("url") => "URL 模板",
                Some("name") => "服务名",
                Some("base_url") => "Base URL",
                Some("api_key") => "API Key",
                Some("sample") => "训练样本",
                Some("threshold") => "置信度阈值",
                Some("pattern") => "正则表达式",
                Some("flags") => "标志位",
                Some("script") => "脚本源码",
                _ => "字段",
            },
        },
    }
}

/// Validation issue path associated with a field key, when one exists.
pub fn issue_path_for_key(config: &ConfigFile, key: &str) -> Option<String> {
    match key {
        "general.long_press_duration" => Some("settings.longPressDuration".into()),
        "general.history_size" => Some("settings.historySize".into()),
        "general.editor_project_path" => Some("settings.editorProjectPath".into()),
        "general.editor_code_path" => Some("settings.editorCodePath".into()),
        "toolbar.action_count" => Some("settings.toolbarActionCount".into()),
        "toolbar.offset_x" => Some("settings.toolbarPositionOffsetX".into()),
        "toolbar.offset_y" => Some("settings.toolbarPositionOffsetY".into()),
        "toolbar.auto_hide_delay" => Some("settings.toolbarAutoHideDelay".into()),
        _ => {
            let parts: Vec<&str> = key.split(':').collect();
            let index = parts.get(1).and_then(|v| v.parse::<usize>().ok())?;
            match parts.first().copied()? {
                "rule" => {
                    let ri = parts.get(2).and_then(|v| v.parse::<usize>().ok())?;
                    let name = config.shortcuts.keys().nth(index)?;
                    let field = parts.get(3)?;
                    if *field == "group_name" {
                        let group_id = config
                            .shortcuts
                            .get(name)
                            .and_then(|section| section.rules.get(ri))
                            .and_then(|rule| {
                                rule.action
                                    .strip_prefix(rustytext_core::constants::GROUP_MARK)
                            })?;
                        let gi = config
                            .action_groups
                            .iter()
                            .position(|group| group.id == group_id)?;
                        return Some(format!("actionGroups[{gi}].name"));
                    }
                    Some(format!("shortcuts.{name}.rules[{ri}].{field}"))
                }
                "prompt" => Some(format!("prompts[{index}]")),
                "searcher" => match parts.get(2).copied() {
                    Some(field @ ("url" | "browser")) => {
                        Some(format!("searchers[{index}].{field}"))
                    }
                    _ => None,
                },
                "app" => match parts.get(2).copied() {
                    Some(field @ ("id" | "target" | "args_template")) => {
                        Some(format!("apps[{index}].{field}"))
                    }
                    _ => None,
                },
                _ => None,
            }
        }
    }
}

/// First issue matching a field key's validation path.
pub fn issue_for_field<'a>(
    config: &ConfigFile,
    issues: &'a [ValidationIssue],
    key: &str,
) -> Option<&'a ValidationIssue> {
    let path = issue_path_for_key(config, key)?;
    issues
        .iter()
        .find(|issue| issue.path == path || issue.path.starts_with(&format!("{path}.")))
}

/// Apply a validated draft to the canonical schema version before saving.
pub fn prepare_for_save(config: &ConfigFile) -> ConfigFile {
    let mut out = config.clone();
    out.schema_version = CURRENT_SCHEMA_VERSION;
    out
}

// ---------------------------------------------------------------------------
// Structural edits (lists, reordering, enable/disable, cycles)
// ---------------------------------------------------------------------------

/// Registers a shortcut group. Keyboard shortcuts must parse; mouse gestures
/// and long-press are accepted as-is. The name is stored canonically so the
/// hook thread and the settings view always agree on the key.
pub fn add_shortcut(config: &mut ConfigFile, raw_name: &str) -> Result<String, String> {
    let name = normalize_shortcut_name(raw_name)?;
    if config.shortcuts.contains_key(&name) {
        return Err(format!("快捷方式 '{name}' 已注册"));
    }
    let mode = if is_preset_mouse_shortcut(&name) {
        ExecutionMode::Toolbar
    } else {
        ExecutionMode::Quiet
    };
    config.shortcuts.insert(
        name.clone(),
        Shortcut {
            mode,
            rules: Vec::new(),
            ..Default::default()
        },
    );
    Ok(name)
}

pub fn remove_shortcut(config: &mut ConfigFile, name: &str) {
    config.shortcuts.remove(name);
}

/// Appends a rule to a shortcut group. New rules start with "skip recognition"
/// plus the copy action so an unfinished row never fires unexpectedly.
pub fn add_rule(config: &mut ConfigFile, name: &str) {
    if let Some(section) = config.shortcuts.get_mut(name) {
        let mut n = section.rules.len() + 1;
        while section.rules.iter().any(|rule| rule.id == format!("r{n}")) {
            n += 1;
        }
        section.rules.push(Rule {
            id: format!("r{n}"),
            shortcut: name.to_string(),
            case: String::new(),
            action: "copy".into(),
            ..Default::default()
        });
    }
}

pub fn remove_rule(config: &mut ConfigFile, name: &str, index: usize) {
    if let Some(section) = config.shortcuts.get_mut(name) {
        if index < section.rules.len() {
            section.rules.remove(index);
        }
    }
    prune_unused_groups(config);
}

pub fn move_rule(config: &mut ConfigFile, name: &str, index: usize, delta: isize) {
    if let Some(section) = config.shortcuts.get_mut(name) {
        let target = index as isize + delta;
        if target >= 0 && (target as usize) < section.rules.len() {
            section.rules.swap(index, target as usize);
        }
    }
}

pub fn cycle_mode(section: &mut Shortcut) {
    section.mode = match section.mode {
        ExecutionMode::Toolbar => ExecutionMode::Quiet,
        ExecutionMode::Quiet => ExecutionMode::Toolbar,
    };
}

pub fn cycle_rule_display(rule: &mut Rule) {
    rule.display_mode = match rule.display_mode {
        None => Some(DisplayMode::Label),
        Some(DisplayMode::Label) => Some(DisplayMode::Icon),
        Some(DisplayMode::Icon) => Some(DisplayMode::Both),
        Some(DisplayMode::Both) => None,
    };
}

pub fn cycle_rule_output(rule: &mut Rule) {
    let next = rule_output(rule).next();
    set_action_output(&mut rule.output_mode, &mut rule.clipboard, next);
}

pub fn toggle_rule_flag(rule: &mut Rule, flag: &str) {
    let slot = match flag {
        "preview" => &mut rule.preview,
        "history" => &mut rule.history,
        "clipboard" => &mut rule.clipboard,
        _ => return,
    };
    *slot = match *slot {
        None => Some(true),
        Some(true) => Some(false),
        Some(false) => None,
    };
}

pub fn rule_flag_label(value: Option<bool>) -> &'static str {
    match value {
        None => "默认",
        Some(true) => "开",
        Some(false) => "关",
    }
}

// -- Unified output policy -------------------------------------------------

/// Output policy shared by rule rows and action-group items. `Follow` keeps
/// the action's own default output; the other variants explicitly override it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionOutput {
    /// Use whatever the action produces by default.
    Follow,
    /// Copy the result to the clipboard.
    Copy,
    /// Show the result in the result window.
    Popup,
    /// Show the result window and copy the result.
    PopupCopy,
    /// Paste the result over the current selection.
    Replace,
    /// Explicitly produce no output.
    Silent,
}

impl ActionOutput {
    pub fn label(self) -> &'static str {
        match self {
            Self::Follow => "跟随动作",
            Self::Copy => "复制",
            Self::Popup => "弹窗",
            Self::PopupCopy => "弹窗 + 复制",
            Self::Replace => "直接替换",
            Self::Silent => "无输出",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Follow => Self::Copy,
            Self::Copy => Self::Popup,
            Self::Popup => Self::PopupCopy,
            Self::PopupCopy => Self::Replace,
            Self::Replace => Self::Silent,
            Self::Silent => Self::Follow,
        }
    }
}

/// Label for the output button. `Follow` appends the action's own default so
/// the effective behavior stays visible before clicking through options.
pub fn action_output_label_with_default(
    action: &str,
    output: ActionOutput,
    action_default: Option<&str>,
) -> String {
    match output {
        ActionOutput::Follow => {
            let default = if let Some(custom) = action_default {
                custom
            } else if action == "latex_to_omml" {
                "弹窗"
            } else if action.starts_with(rustytext_core::constants::APP_MARK) {
                "弹窗 + 复制"
            } else if action == "open_urls"
                || action == "open_paths"
                || action.starts_with("searcher-")
            {
                "打开"
            } else if action.starts_with("prompt-") {
                "结果窗口"
            } else if rustytext_core::executor::is_text_processor_action(action) {
                "直接替换"
            } else {
                "复制"
            };
            format!("跟随动作（{default}）")
        }
        other => other.label().to_string(),
    }
}

/// Resolve the output shown in an action definition's editor.
pub fn definition_output(
    output_mode: Option<OutputMode>,
    clipboard: Option<bool>,
    default: ActionOutput,
) -> ActionOutput {
    match action_output(output_mode, clipboard) {
        ActionOutput::Follow => default,
        output => output,
    }
}

/// 维护标记：与 `executor.rs::decide_output_with_default` 的解析规则保持一致。
pub fn action_default_hint(config: &ConfigFile, action: &str) -> Option<&'static str> {
    let (mode, clipboard) = if let Some(id) = action.strip_prefix("script-") {
        let script = config.scripts.iter().find(|script| script.id == id)?;
        (script.output_mode, script.clipboard)
    } else {
        let id = action.strip_prefix(rustytext_core::constants::APP_MARK)?;
        let app = config.apps.iter().find(|app| app.id == id)?;
        (app.output_mode, app.clipboard)
    };
    let output = action_output(mode, clipboard);
    (output != ActionOutput::Follow).then(|| output.label())
}

#[cfg(test)]
mod script_default_tests {
    use super::*;
    use rustytext_core::model::Script;

    #[test]
    fn script_default_labels_and_follow_hint_match_runtime() {
        assert_eq!(definition_output(None, None, ActionOutput::Copy), ActionOutput::Copy);
        let mut cfg = ConfigFile::default();
        cfg.scripts.push(Script {
            id: "文本统计".into(),
            output_mode: Some(OutputMode::Popup),
            ..Default::default()
        });
        let hint = action_default_hint(&cfg, "script-文本统计");
        assert_eq!(hint, Some("弹窗"));
        assert_eq!(
            action_output_label_with_default("script-文本统计", ActionOutput::Follow, hint),
            "跟随动作（弹窗）"
        );
        // Built-in default script returns None -> falls back to copy hint.
        cfg.scripts.push(Script {
            id: "plain".into(),
            ..Default::default()
        });
        assert!(action_default_hint(&cfg, "script-plain").is_none());
        assert!(action_default_hint(&cfg, "script-missing").is_none());
        assert!(action_default_hint(&cfg, "copy").is_none());
        let label = action_output_label_with_default("script-文本统计", ActionOutput::Copy, hint);
        assert_eq!(label, "复制", "rule-level explicit output ignores script default");
    }
}

pub fn action_output(output_mode: Option<OutputMode>, clipboard: Option<bool>) -> ActionOutput {
    match (output_mode, clipboard) {
        (Some(OutputMode::Replace), _) => ActionOutput::Replace,
        (Some(OutputMode::Popup), Some(true)) => ActionOutput::PopupCopy,
        (Some(OutputMode::Popup), _) => ActionOutput::Popup,
        (None, Some(true)) => ActionOutput::Copy,
        (None, Some(false)) => ActionOutput::Silent,
        (None, None) => ActionOutput::Follow,
    }
}

pub fn set_action_output(
    output_mode: &mut Option<OutputMode>,
    clipboard: &mut Option<bool>,
    output: ActionOutput,
) {
    match output {
        ActionOutput::Follow => {
            *output_mode = None;
            *clipboard = None;
        }
        ActionOutput::Copy => {
            *output_mode = None;
            *clipboard = Some(true);
        }
        ActionOutput::Popup => {
            *output_mode = Some(OutputMode::Popup);
            *clipboard = None;
        }
        ActionOutput::PopupCopy => {
            *output_mode = Some(OutputMode::Popup);
            *clipboard = Some(true);
        }
        ActionOutput::Replace => {
            *output_mode = Some(OutputMode::Replace);
            *clipboard = None;
        }
        ActionOutput::Silent => {
            *output_mode = None;
            *clipboard = Some(false);
        }
    }
}

pub fn rule_output(rule: &Rule) -> ActionOutput {
    action_output(rule.output_mode, rule.clipboard)
}

pub fn group_action_output(item: &GroupAction) -> ActionOutput {
    action_output(item.output_mode, item.clipboard)
}

pub fn set_group_action_output(
    config: &mut ConfigFile,
    group_id: &str,
    index: usize,
    output: ActionOutput,
) {
    let Some(group) = config
        .action_groups
        .iter_mut()
        .find(|group| group.id == group_id)
    else {
        return;
    };
    let Some(item) = group.actions.get_mut(index) else {
        return;
    };
    set_action_output(&mut item.output_mode, &mut item.clipboard, output);
    item.preview = None;
}

pub fn action_is_group(action: &str) -> bool {
    action.starts_with(rustytext_core::constants::GROUP_MARK)
}

pub fn group_id_for_rule(config: &ConfigFile, shortcut: &str, ri: usize) -> Option<String> {
    let action = config
        .shortcuts
        .get(shortcut)
        .and_then(|section| section.rules.get(ri))
        .map(|rule| rule.action.as_str())?;
    action
        .strip_prefix(rustytext_core::constants::GROUP_MARK)
        .map(str::to_string)
}

pub fn group_display(config: &ConfigFile, action: &str) -> Option<String> {
    let id = action.strip_prefix(rustytext_core::constants::GROUP_MARK)?;
    config
        .action_groups
        .iter()
        .find(|group| group.id == id)
        .map(|group| format!("{}（{} 项）", group.name, group.actions.len()))
}

/// Create (or reuse) the group owned by `shortcut.rules[ri]` and bind the rule
/// to `group-<id>`. Returns the group id.
pub fn ensure_rule_group(config: &mut ConfigFile, shortcut: &str, ri: usize) -> String {
    if let Some(id) = group_id_for_rule(config, shortcut, ri) {
        if let Some(group) = config.action_groups.iter().find(|g| g.id == id) {
            return group.id.clone();
        }
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut id = format!("g{:x}", stamp & 0xFFFF_FFFF);
    let mut suffix = 1u32;
    while config.action_groups.iter().any(|g| g.id == id) {
        id = format!("g{:x}{suffix}", stamp & 0xFFFF_FFFF);
        suffix += 1;
    }
    if let Some(rule) = config
        .shortcuts
        .get_mut(shortcut)
        .and_then(|section| section.rules.get_mut(ri))
    {
        if rule.id.is_empty() {
            rule.id = id.clone();
        }
        rule.action = format!("{}{}", rustytext_core::constants::GROUP_MARK, id);
    }
    config.action_groups.push(ActionGroup {
        id: id.clone(),
        ..Default::default()
    });
    id
}

/// Remove the group owned by `shortcut.rules[ri]` if no other rule references
/// it, and restore the rule's action to `prev_action`.
pub fn remove_rule_group(config: &mut ConfigFile, shortcut: &str, ri: usize, prev_action: &str) {
    let group_id = group_id_for_rule(config, shortcut, ri);
    if let Some(rule) = config
        .shortcuts
        .get_mut(shortcut)
        .and_then(|section| section.rules.get_mut(ri))
    {
        rule.action = prev_action.to_string();
    }
    if let Some(id) = group_id {
        remove_group_if_unused(config, &id);
    }
}

pub fn remove_group_if_unused(config: &mut ConfigFile, group_id: &str) {
    let action = format!("{}{}", rustytext_core::constants::GROUP_MARK, group_id);
    let still_used = config
        .shortcuts
        .values()
        .any(|section| section.rules.iter().any(|rule| rule.action == action));
    if !still_used {
        config.action_groups.retain(|group| group.id != group_id);
    }
}

/// Prune action groups no longer referenced by any rule (e.g. after deletion).
pub fn prune_unused_groups(config: &mut ConfigFile) {
    let ids: Vec<String> = config
        .action_groups
        .iter()
        .map(|group| group.id.clone())
        .collect();
    for id in ids {
        remove_group_if_unused(config, &id);
    }
}

/// Toggle one action in a group. Newly added items leave output settings
/// unset, so their output follows the action's own default; each item can
/// override it later.
/// Returns `true` if the action was added, `false` if removed.
pub fn toggle_group_action(config: &mut ConfigFile, group_id: &str, action: &str) -> bool {
    let Some(group) = config
        .action_groups
        .iter_mut()
        .find(|group| group.id == group_id)
    else {
        return false;
    };
    if let Some(index) = group.actions.iter().position(|item| item.action == action) {
        group.actions.remove(index);
        return false;
    }
    if group.actions.len() >= rustytext_core::constants::GROUP_ACTIONS_MAX {
        return false;
    }
    group.actions.push(GroupAction {
        action: action.to_string(),
        ..Default::default()
    });
    true
}

pub fn move_group_action(config: &mut ConfigFile, group_id: &str, index: usize, delta: isize) {
    let Some(group) = config
        .action_groups
        .iter_mut()
        .find(|group| group.id == group_id)
    else {
        return;
    };
    let Some(target) = (index as isize).checked_add(delta) else {
        return;
    };
    if target < 0 || target as usize >= group.actions.len() {
        return;
    }
    group.actions.swap(index, target as usize);
}

pub fn remove_group_action(config: &mut ConfigFile, group_id: &str, index: usize) {
    let Some(group) = config
        .action_groups
        .iter_mut()
        .find(|group| group.id == group_id)
    else {
        return;
    };
    if index < group.actions.len() {
        group.actions.remove(index);
    }
}

fn unique_id(prefix: &str, existing: impl Fn(&str) -> bool) -> String {
    let mut n = 1;
    loop {
        let candidate = format!("{prefix}{n}");
        if !existing(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

pub fn add_model(config: &mut ConfigFile) {
    let existing: Vec<String> = config.models.iter().map(|m| m.id.clone()).collect();
    let id = unique_id("model", |candidate| {
        existing.iter().any(|id| id == candidate)
    });
    config.models.push(Model {
        id,
        sample: String::new(),
        threshold: rustytext_core::matcher::INITIAL_THRESHOLD,
        model_trained: Some(false),
        ..Default::default()
    });
}

pub fn remove_model(config: &mut ConfigFile, index: usize) {
    if index < config.models.len() {
        config.models.remove(index);
    }
}

pub fn move_model(config: &mut ConfigFile, index: usize, delta: isize) {
    let target = index as isize + delta;
    if target >= 0 && (target as usize) < config.models.len() {
        config.models.swap(index, target as usize);
    }
}

pub fn add_regexp(config: &mut ConfigFile) {
    let existing: Vec<String> = config.regexps.iter().map(|r| r.id.clone()).collect();
    let id = unique_id("regexp", |candidate| {
        existing.iter().any(|id| id == candidate)
    });
    config.regexps.push(Regexp {
        id,
        pattern: "^.+$".into(),
        flags: Some("i".into()),
        ..Default::default()
    });
}

pub fn remove_regexp(config: &mut ConfigFile, index: usize) {
    if index < config.regexps.len() {
        config.regexps.remove(index);
    }
}

pub fn move_regexp(config: &mut ConfigFile, index: usize, delta: isize) {
    let target = index as isize + delta;
    if target >= 0 && (target as usize) < config.regexps.len() {
        config.regexps.swap(index, target as usize);
    }
}

pub fn add_predicate(config: &mut ConfigFile) {
    let existing: Vec<String> = config.predicates.iter().map(|p| p.id.clone()).collect();
    let id = unique_id("predicate", |candidate| {
        existing.iter().any(|id| id == candidate)
    });
    config.predicates.push(Predicate {
        id,
        script: "function matches(data) {\n  return data.selection.length > 0;\n}".into(),
        ..Default::default()
    });
}

pub fn remove_predicate(config: &mut ConfigFile, index: usize) {
    if index < config.predicates.len() {
        config.predicates.remove(index);
    }
}

pub fn move_predicate(config: &mut ConfigFile, index: usize, delta: isize) {
    let target = index as isize + delta;
    if target >= 0 && (target as usize) < config.predicates.len() {
        config.predicates.swap(index, target as usize);
    }
}

pub fn add_script(config: &mut ConfigFile) {
    let existing: Vec<String> = config.scripts.iter().map(|s| s.id.clone()).collect();
    let id = unique_id("script", |candidate| {
        existing.iter().any(|id| id == candidate)
    });
    config.scripts.push(Script {
        id,
        lang: Some(ScriptLang::Javascript),
        script: "return data.selection;".into(),
        ..Default::default()
    });
}

pub fn remove_script(config: &mut ConfigFile, index: usize) {
    if index < config.scripts.len() {
        config.scripts.remove(index);
    }
}

pub fn move_script(config: &mut ConfigFile, index: usize, delta: isize) {
    let target = index as isize + delta;
    if target >= 0 && (target as usize) < config.scripts.len() {
        config.scripts.swap(index, target as usize);
    }
}

pub fn cycle_script_lang(script: &mut Script) {
    script.lang = Some(match script.lang {
        Some(ScriptLang::Javascript) | None => ScriptLang::Python,
        Some(ScriptLang::Python) => ScriptLang::Shell,
        Some(ScriptLang::Shell) => ScriptLang::Powershell,
        Some(ScriptLang::Powershell) => ScriptLang::Javascript,
    });
}

pub fn script_lang_label(lang: Option<ScriptLang>) -> &'static str {
    match lang {
        Some(ScriptLang::Javascript) | None => "JavaScript",
        Some(ScriptLang::Python) => "Python",
        Some(ScriptLang::Shell) => "Shell",
        Some(ScriptLang::Powershell) => "PowerShell",
    }
}

/// Only offer services that have enough configuration for the runtime to
/// resolve them. The two local services can also use their built-in addresses.
/// Older configurations may reserve `deepseek` for a custom endpoint.
pub fn prompt_provider_choices(config: &ConfigFile) -> Vec<(&str, &str)> {
    let legacy_deepseek = config
        .providers
        .iter()
        .any(|service| service.name == "deepseek");
    let mut result: Vec<_> = BUILTIN_SERVICES
        .iter()
        .filter_map(|&(id, label, _)| {
            if id == "deepseek" && legacy_deepseek {
                return None;
            }
            let service = resolve_provider(id, config).ok()?;
            (!service.api_key.trim().is_empty()).then_some((id, label))
        })
        .collect();
    for service in &config.providers {
        let id = service.name.as_str();
        if !id.trim().is_empty()
            && !BUILTIN_SERVICES
                .iter()
                .any(|&(built_in, _, _)| built_in == id && id != "deepseek")
            && !result.iter().any(|(existing, _)| *existing == id)
            && resolve_provider(id, config).is_ok()
        {
            result.push((id, id));
        }
    }
    result
}

pub fn select_prompt_provider(prompt: &mut Prompt, provider: &str) -> bool {
    if prompt.provider == provider {
        return false;
    }
    prompt.provider = provider.to_string();
    prompt.model.clear();
    true
}

pub fn add_prompt(config: &mut ConfigFile) {
    let existing: Vec<String> = config.prompts.iter().map(|p| p.id.clone()).collect();
    let id = unique_id("prompt", |candidate| {
        existing.iter().any(|id| id == candidate)
    });
    config.prompts.push(Prompt {
        id,
        prompt: "{{selection}}".into(),
        ..Default::default()
    });
}

pub fn remove_prompt(config: &mut ConfigFile, index: usize) {
    if index < config.prompts.len() {
        config.prompts.remove(index);
    }
}

pub fn move_prompt(config: &mut ConfigFile, index: usize, delta: isize) {
    let target = index as isize + delta;
    if target >= 0 && (target as usize) < config.prompts.len() {
        config.prompts.swap(index, target as usize);
    }
}

pub fn add_searcher(config: &mut ConfigFile) {
    let existing: Vec<String> = config.searchers.iter().map(|s| s.id.clone()).collect();
    let id = unique_id("searcher", |candidate| {
        existing.iter().any(|id| id == candidate)
    });
    config.searchers.push(Searcher {
        id,
        url: "https://www.bing.com/search?q={{selection}}".into(),
        ..Default::default()
    });
}

pub fn remove_searcher(config: &mut ConfigFile, index: usize) {
    if index < config.searchers.len() {
        config.searchers.remove(index);
    }
}

pub fn move_searcher(config: &mut ConfigFile, index: usize, delta: isize) {
    let target = index as isize + delta;
    if target >= 0 && (target as usize) < config.searchers.len() {
        config.searchers.swap(index, target as usize);
    }
}

pub fn add_app_jump(config: &mut ConfigFile) {
    let existing: Vec<String> = config.apps.iter().map(|app| app.id.clone()).collect();
    let id = unique_id("app", |candidate| existing.iter().any(|item| item == candidate));
    config.apps.push(AppJump { id, ..Default::default() });
}

pub fn remove_app_jump(config: &mut ConfigFile, index: usize) {
    if index < config.apps.len() {
        let id = config.apps.remove(index).id;
        let action = format!("{}{}", rustytext_core::constants::APP_MARK, id);
        for section in config.shortcuts.values_mut() {
            section.rules.retain(|rule| rule.action != action);
        }
        for group in &mut config.action_groups {
            group.actions.retain(|item| item.action != action);
        }
    }
}

pub fn move_app_jump(config: &mut ConfigFile, index: usize, delta: isize) {
    let target = index as isize + delta;
    if target >= 0 && (target as usize) < config.apps.len() {
        config.apps.swap(index, target as usize);
    }
}

pub fn add_provider(config: &mut ConfigFile) {
    let mut n = 1;
    while config
        .providers
        .iter()
        .any(|provider| provider.name == format!("provider{n}"))
    {
        n += 1;
    }
    config
        .providers
        .push(rustytext_core::model::CustomProvider {
            name: format!("provider{n}"),
            base_url: "http://127.0.0.1:11434/v1".into(),
            api_key: String::new(),
        });
}

pub fn remove_provider(config: &mut ConfigFile, index: usize) {
    if index < config.providers.len() {
        let name = config.providers.remove(index).name;
        if !rustytext_core::ai::is_builtin_service(&name)
            && !config
                .providers
                .iter()
                .any(|provider| provider.name == name)
        {
            config.service_thinking.remove(&name);
        }
    }
}

pub fn move_provider(config: &mut ConfigFile, index: usize, delta: isize) {
    let target = index as isize + delta;
    if target >= 0 && (target as usize) < config.providers.len() {
        config.providers.swap(index, target as usize);
    }
}

/// Action suggestions shown as a hint in the rules editor.
// 维护标记：修改此处支持范围提示时，请同步检查导入报告 crates/rustytext-core/src/import.rs
// 的 ImportStatus 判定，确保提示、报告与运行时三者一致。
pub const ACTION_HINTS: &str = "动作：copy、open_urls、open_paths、go_to_location（跳到编辑器，仅工具栏点击，选中 文件:行[:列]）、命名/文本转换（camel_case、snake_case、deburr 等）、latex_to_omml（LaTeX 转 OMML）、searcher-<id>、prompt-<id>、script-<id>；cut 暂不支持，paste 为模拟粘贴；输出默认跟随动作（内置文本处理动作默认直接替换，latex_to_omml 默认打开结果弹窗，脚本取脚本编辑页的「默认输出」设置、未设时默认复制），可切换为复制、弹窗、弹窗+复制、直接替换或无输出（弹窗对内置与脚本动作均打开通用结果弹窗）";
/// Case suggestions shown as a hint in the rules editor.
pub const CASE_HINTS: &str = "case：内置类型（url/email/numbers/latex/camel_case 等）、自然语言（en/zh/ja 等，Lingua）、编程语言（py/rs/js 等，启发式）、regexp-<id>、predicate-<id>（JS 条件）、model-<id>（推断暂不支持）或留空匹配全部";

/// One selectable recognition (`case`) or action value with its group label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
    pub group: &'static str,
}

fn choice(value: impl Into<String>, label: impl Into<String>, group: &'static str) -> Choice {
    Choice {
        value: value.into(),
        label: label.into(),
        group,
    }
}

/// Chinese explanation for a built-in recognition/action value.
fn builtin_cn(value: &str) -> &'static str {
    match value {
        "url" => "网址",
        "path" => "路径",
        "email" => "邮箱",
        "numbers" => "纯数字",
        "small_letters" => "小写字母",
        "capital_letters" => "大写字母",
        "uuid" => "UUID",
        "guid" => "GUID",
        "ipv4" => "IPv4 地址",
        "ipv6" => "IPv6 地址",
        "info_hash" => "种子哈希",
        "iso8601" => "ISO 时间",
        "timestamp" => "时间戳",
        "camel_case" => "小驼峰",
        "pascal_case" => "大驼峰",
        "lower_case" => "全小写",
        "start_case" => "首字母大写",
        "upper_case" => "全大写",
        "snake_case" => "下划线命名",
        "kebab_case" => "短横线命名",
        "constant_case" => "常量命名",
        "copy" => "复制",
        "cut" => "剪切",
        "paste" => "粘贴",
        "open_urls" => "打开链接",
        "open_paths" => "打开路径",
        "extension-editor-jump" | "go_to_location" => "跳到编辑器",
        "words" => "拆分单词",
        "reverse" => "反转文本",
        "trim" => "去除首尾空白",
        "ltrim" => "去除左侧空白",
        "rtrim" => "去除右侧空白",
        "deburr" => "去除变音符",
        "escape" => "HTML 转义",
        "unescape" => "HTML 反转义",
        "latex" => "LaTeX 公式",
        "latex_to_omml" => "LaTeX 转 OMML",
        _ => "",
    }
}

/// Full language name for a programming-case identifier.
fn programming_cn(value: &str) -> &'static str {
    match value {
        "asm" => "汇编",
        "bat" => "批处理",
        "c" => "C",
        "cs" => "C#",
        "cpp" => "C++",
        "clj" => "Clojure",
        "cmake" => "CMake",
        "cbl" => "COBOL",
        "coffee" => "CoffeeScript",
        "css" => "CSS",
        "csv" => "CSV",
        "dart" => "Dart",
        "dm" => "DM",
        "dockerfile" => "Dockerfile",
        "ex" => "Elixir",
        "erl" => "Erlang",
        "f90" => "Fortran",
        "go" => "Go",
        "groovy" => "Groovy",
        "hs" => "Haskell",
        "html" => "HTML",
        "ini" => "INI",
        "java" => "Java",
        "js" => "JavaScript",
        "json" => "JSON",
        "jl" => "Julia",
        "kt" => "Kotlin",
        "lisp" => "Lisp",
        "lua" => "Lua",
        "makefile" => "Makefile",
        "md" => "Markdown",
        "matlab" => "MATLAB",
        "mm" => "Objective-C++",
        "ml" => "OCaml",
        "pas" => "Pascal",
        "pm" => "Perl",
        "php" => "PHP",
        "ps1" => "PowerShell",
        "prolog" => "Prolog",
        "py" => "Python",
        "r" => "R",
        "rb" => "Ruby",
        "rs" => "Rust",
        "scala" => "Scala",
        "sh" => "Shell",
        "sql" => "SQL",
        "swift" => "Swift",
        "tex" => "LaTeX",
        "toml" => "TOML",
        "ts" => "TypeScript",
        "v" => "V",
        "vba" => "VBA",
        "xml" => "XML",
        "yaml" => "YAML",
        _ => "",
    }
}

pub fn natural_cn(value: &str) -> &'static str {
    match value {
        "en" => "英语",
        "zh" => "中文",
        "ja" => "日语",
        "ko" => "韩语",
        "ru" => "俄语",
        "fr" => "法语",
        "de" => "德语",
        "es" => "西班牙语",
        "pt" => "葡萄牙语",
        "ar" => "阿拉伯语",
        _ => "",
    }
}

/// Picker button caption: `value（中文说明）`. Values with no dedicated
/// translation fall back to the group name, so the parentheses always carry
/// Chinese text instead of repeating the identifier.
pub fn choice_caption(choice: &Choice) -> String {
    if choice.value.is_empty() {
        return choice.label.clone();
    }
    let value = choice.value.as_str();
    if value == "editor_jump_location" {
        return choice.label.clone();
    }
    let (main, cn) = if let Some(id) = value
        .strip_prefix(rustytext_core::constants::REGEXP_MARK)
        .or_else(|| value.strip_prefix(rustytext_core::constants::PREDICATE_MARK))
        .or_else(|| value.strip_prefix(rustytext_core::constants::MODEL_MARK))
    {
        (id, "自定义识别")
    } else if let Some(id) = value.strip_prefix(rustytext_core::constants::PROMPT_MARK) {
        (id, "AI 对话")
    } else if let Some(id) = value.strip_prefix(rustytext_core::constants::SCRIPT_MARK) {
        (id, "脚本执行")
    } else if let Some(id) = value.strip_prefix(rustytext_core::constants::SEARCHER_MARK) {
        (id, "网页搜索")
    } else {
        let cn = builtin_cn(value);
        let cn = if cn.is_empty() {
            programming_cn(value)
        } else {
            cn
        };
        let cn = if cn.is_empty() { natural_cn(value) } else { cn };
        (value, if cn.is_empty() { choice.group } else { cn })
    };
    format!("{}（{}）", main, cn)
}

/// Every recognition value a rule may bind to, grouped for the picker.
pub fn case_choices(config: &ConfigFile) -> Vec<Choice> {
    let mut out = vec![choice("", "跳过识别（匹配全部）", "通用")];
    for case in BUILTIN_CASES {
        out.push(choice(case.value, case.value, "内置类型"));
    }
    for (value, label) in NATURAL_CASES {
        out.push(choice(value, label, "自然语言"));
    }
    if crate::editor_jump::installed().is_some_and(|info| info.enabled) {
        out.push(choice("editor_jump_location", "文件位置", "扩展"));
    }
    out.extend(
        crate::third_party_extensions::choices(false)
            .into_iter()
            .map(|(key, label)| choice(key, label, "扩展")),
    );
    for value in PROGRAMMING_CASES {
        out.push(choice(*value, *value, "编程语言"));
    }
    for regexp in &config.regexps {
        out.push(choice(
            format!("{}{}", rustytext_core::constants::REGEXP_MARK, regexp.id),
            regexp.id.clone(),
            "自定义识别",
        ));
    }
    for predicate in &config.predicates {
        out.push(choice(
            format!(
                "{}{}",
                rustytext_core::constants::PREDICATE_MARK,
                predicate.id
            ),
            predicate.id.clone(),
            "自定义识别",
        ));
    }
    for model in &config.models {
        out.push(choice(
            format!("{}{}", rustytext_core::constants::MODEL_MARK, model.id),
            model.id.clone(),
            "自定义识别",
        ));
    }
    out
}

/// Every action value a rule may bind to, grouped for the picker.
pub fn action_choices(config: &ConfigFile) -> Vec<Choice> {
    let mut out: Vec<Choice> = BUILTIN_ACTIONS
        .iter()
        .map(|action| choice(*action, *action, "内置动作"))
        .collect();
    if crate::editor_jump::installed().is_some_and(|info| info.enabled) {
        out.push(choice(crate::editor_jump::ACTION, "跳到编辑器", "扩展"));
    }
    out.extend(
        crate::third_party_extensions::choices(true)
            .into_iter()
            .map(|(key, label)| choice(key, label, "扩展")),
    );
    for prompt in &config.prompts {
        out.push(choice(
            format!("{}{}", rustytext_core::constants::PROMPT_MARK, prompt.id),
            prompt.id.clone(),
            "AI 对话",
        ));
    }
    for script in &config.scripts {
        out.push(choice(
            format!("{}{}", rustytext_core::constants::SCRIPT_MARK, script.id),
            script.id.clone(),
            "脚本执行",
        ));
    }
    for searcher in &config.searchers {
        out.push(choice(
            format!(
                "{}{}",
                rustytext_core::constants::SEARCHER_MARK,
                searcher.id
            ),
            searcher.id.clone(),
            "网页搜索",
        ));
    }
    for app in &config.apps {
        out.push(choice(
            format!("{}{}", rustytext_core::constants::APP_MARK, app.id),
            app.id.clone(),
            Tab::Apps.label(),
        ));
    }
    out
}

/// Display label for a bound recognition value.
pub fn case_display(config: &ConfigFile, case: &str) -> String {
    if case.is_empty() {
        return "跳过识别".into();
    }
    case_choices(config)
        .into_iter()
        .find(|choice| choice.value == case)
        .map(|choice| choice.label)
        .unwrap_or_else(|| {
            if rustytext_core::extensions::is_case(case) {
                format!("扩展不可用（{case}）")
            } else {
                case.to_string()
            }
        })
}

/// Display label for a bound action value. Custom actions (`prompt-`,
/// `script-`, `searcher-`) show the definition id, matching how the
/// recognition column shows a custom recognition id.
pub fn action_display(action: &str) -> String {
    if rustytext_core::extensions::is_action(action) {
        return crate::third_party_extensions::action_name(action)
            .unwrap_or_else(|| format!("扩展不可用（{action}）"));
    }
    if action == crate::editor_jump::ACTION {
        return "跳到编辑器".into();
    }
    if action.is_empty() {
        return "未设置动作".into();
    }
    for mark in [
        rustytext_core::constants::PROMPT_MARK,
        rustytext_core::constants::SCRIPT_MARK,
        rustytext_core::constants::SEARCHER_MARK,
        rustytext_core::constants::APP_MARK,
    ] {
        if let Some(id) = action.strip_prefix(mark) {
            return id.to_string();
        }
    }
    rustytext_core::toolbar::toolbar_label(&Rule {
        action: action.to_string(),
        ..Default::default()
    })
}

/// Mouse-gesture shortcut groups offered by the reference UI.
pub const MOUSE_SHORTCUTS: [(&str, &str); 4] = [
    (rustytext_core::constants::DRAG_SHORTCUT, "鼠标拖拽"),
    (rustytext_core::constants::DBCLICK_SHORTCUT, "鼠标双击"),
    (rustytext_core::constants::TRIPLE_CLICK_SHORTCUT, "鼠标三击"),
    (
        rustytext_core::constants::SHIFT_CLICK_SHORTCUT,
        "Shift + 点击",
    ),
];

/// Rewrites a hand-typed key segment into the `KeyboardEvent.code` form the
/// core parser expects. `a` / `A` become `KeyA`, `1` becomes `Digit1`, and the
/// `Key`/`Digit`/`Numpad` prefixes are accepted in any casing. Named keys and
/// F-keys are already matched case-insensitively by the core parser.
fn loosen_key_segment(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() == 1 {
        let ch = trimmed.chars().next().expect("single char");
        if ch.is_ascii_alphabetic() {
            return format!("Key{}", ch.to_ascii_uppercase());
        }
        if ch.is_ascii_digit() {
            return format!("Digit{ch}");
        }
    }
    for prefix in ["key", "digit", "numpad"] {
        if trimmed.len() > prefix.len() && trimmed[..prefix.len()].eq_ignore_ascii_case(prefix) {
            let mut canonical = String::from(&trimmed[..prefix.len()]);
            // "key" -> "Key", "digit" -> "Digit", "numpad" -> "Numpad".
            canonical[..1].make_ascii_uppercase();
            canonical.push_str(&trimmed[prefix.len()..]);
            return canonical;
        }
    }
    trimmed.to_string()
}

/// Rewrites a hand-typed keyboard shortcut so the core parser accepts it.
/// Modifier names are already case-insensitive; only the key segment needs
/// loosening. Mouse gestures and long-press names are returned unchanged.
fn loosen_shortcut_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if is_mouse_shortcut(trimmed) || trimmed == rustytext_core::constants::LONG_PRESS_SHORTCUT {
        return trimmed.to_string();
    }
    let mut parts: Vec<String> = trimmed.split('+').map(str::to_string).collect();
    if let Some(last) = parts.last_mut() {
        *last = loosen_key_segment(last);
    }
    parts.join("+")
}

/// Validates and canonicalizes a shortcut group name before registration.
/// Mouse gestures and long-press pass through; keyboard shortcuts are parsed
/// and rewritten to their canonical `Modifier+Key` form.
pub fn normalize_shortcut_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("快捷键名不能为空".into());
    }
    if is_mouse_shortcut(trimmed) {
        return Ok(trimmed.to_string());
    }
    if trimmed == rustytext_core::constants::LONG_PRESS_SHORTCUT {
        return Ok(trimmed.to_string());
    }
    match classify_shortcut(&loosen_shortcut_name(trimmed)) {
        ShortcutKind::Mouse => Ok(trimmed.to_string()),
        ShortcutKind::LongPress => Ok(trimmed.to_string()),
        ShortcutKind::Keyboard(parsed) => Ok(parsed.canonical()),
        ShortcutKind::Invalid(message) => Err(format!("无法识别的快捷键：{message}")),
    }
}

/// True when the name is one of the built-in mouse gesture groups.
pub fn is_preset_mouse_shortcut(name: &str) -> bool {
    is_mouse_shortcut(name)
}

/// Localized label for a built-in mouse gesture shortcut name.
pub fn mouse_shortcut_label(name: &str) -> Option<&'static str> {
    MOUSE_SHORTCUTS
        .iter()
        .find(|(shortcut, _)| *shortcut == name)
        .map(|(_, label)| *label)
}

/// Maps shifted punctuation produced by `ToUnicode` back to the underlying
/// `KeyboardEvent.code` plus an implied Shift flag.
fn punctuation_code(ch: char) -> Option<(&'static str, bool)> {
    Some(match ch {
        '`' => ("Backquote", false),
        '~' => ("Backquote", true),
        '-' => ("Minus", false),
        '_' => ("Minus", true),
        '=' => ("Equal", false),
        '+' => ("Equal", true),
        '[' => ("BracketLeft", false),
        '{' => ("BracketLeft", true),
        ']' => ("BracketRight", false),
        '}' => ("BracketRight", true),
        '\\' => ("Backslash", false),
        '|' => ("Backslash", true),
        ';' => ("Semicolon", false),
        ':' => ("Semicolon", true),
        '\'' => ("Quote", false),
        '"' => ("Quote", true),
        ',' => ("Comma", false),
        '<' => ("Comma", true),
        '.' => ("Period", false),
        '>' => ("Period", true),
        '/' => ("Slash", false),
        '?' => ("Slash", true),
        '!' => ("Digit1", true),
        '@' => ("Digit2", true),
        '#' => ("Digit3", true),
        '$' => ("Digit4", true),
        '%' => ("Digit5", true),
        '^' => ("Digit6", true),
        '&' => ("Digit7", true),
        '*' => ("Digit8", true),
        '(' => ("Digit9", true),
        ')' => ("Digit0", true),
        _ => return None,
    })
}

/// Converts the key name reported by GPUI into a canonical
/// `KeyboardEvent.code`. Returns `(code, implied_shift)`.
fn gpui_key_code(key: &str) -> Option<(String, bool)> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        if ch.is_ascii_alphabetic() {
            return Some((format!("Key{}", ch.to_ascii_uppercase()), false));
        }
        if ch.is_ascii_digit() {
            return Some((format!("Digit{ch}"), false));
        }
        if let Some((code, shift)) = punctuation_code(ch) {
            return Some((code.to_string(), shift));
        }
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(number) = rest.parse::<u32>() {
            if (1..=24).contains(&number) {
                return Some((format!("F{number}"), false));
            }
        }
    }
    let named = match lower.as_str() {
        "space" => "Space",
        "backspace" => "Backspace",
        "enter" | "return" => "Enter",
        "tab" => "Tab",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "escape" | "esc" => "Escape",
        "insert" => "Insert",
        "delete" | "del" => "Delete",
        "printscreen" => "PrintScreen",
        "numlock" => "NumLock",
        "scrolllock" => "ScrollLock",
        _ => return None,
    };
    Some((named.to_string(), false))
}

/// Builds a canonical keyboard shortcut from the recorder's key event.
///
/// Ordinary keys require at least one modifier; function keys (`F1`–`F24`)
/// may be registered on their own.
pub fn keyboard_shortcut_from_capture(
    key: &str,
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
) -> Result<String, String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err("未识别到按键".into());
    }
    let raw_lower = trimmed.to_ascii_lowercase();
    if matches!(
        raw_lower.as_str(),
        "control" | "ctrl" | "shift" | "alt" | "meta" | "platform" | "cmd" | "command"
    ) {
        return Err("请继续按下主键（如 A、1、F5、Space）".into());
    }
    let Some((code, implied_shift)) = gpui_key_code(trimmed) else {
        return Err(format!("暂不支持按键“{trimmed}”"));
    };
    let mut modifiers = 0u8;
    if platform {
        modifiers |= MOD_META;
    }
    if control {
        modifiers |= MOD_CONTROL;
    }
    if alt {
        modifiers |= MOD_ALT;
    }
    if shift || implied_shift {
        modifiers |= MOD_SHIFT;
    }
    let is_function_key = code
        .strip_prefix('F')
        .and_then(|rest| rest.parse::<u32>().ok())
        .is_some_and(|n| (1..=24).contains(&n));
    if modifiers == 0 && !is_function_key {
        return Err("普通按键需搭配 Ctrl / Alt / Shift / Win 使用（F1–F24 可单独使用）".into());
    }
    Ok(KeyboardShortcut {
        modifiers,
        key: code,
    }
    .canonical())
}

/// Compile a validation summary for the banner (never contains text content).
pub fn format_issues(issues: &[ValidationIssue]) -> String {
    issues
        .iter()
        .take(6)
        .map(|issue| format!("{}：{}", issue.path, issue.message))
        .collect::<Vec<_>>()
        .join("；")
}

/// Checks draft validity without saving. Returns issues from validation plus
/// any pending field parse errors.
pub fn validate_draft(config: &ConfigFile, field_errors: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = field_errors
        .iter()
        .map(|(key, message)| format!("{}：{}", field_label(key), message))
        .collect();
    for issue in validate_config(config) {
        out.push(format!("{}：{}", issue.path, issue.message));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustytext_core::constants::{DBCLICK_SHORTCUT, DRAG_SHORTCUT, TRIPLE_CLICK_SHORTCUT};
    use rustytext_core::model::{CustomProvider, Rule};

    fn sample() -> ConfigFile {
        let mut cfg = ConfigFile {
            schema_version: 1,
            ..ConfigFile::default()
        };
        cfg.prompts.push(Prompt {
            id: "p1".into(),
            provider: "openai".into(),
            model: "gpt".into(),
            prompt: "{{selection}}".into(),
            ..Default::default()
        });
        cfg.searchers.push(Searcher {
            id: "s1".into(),
            browser: Some("msedge".into()),
            url: "https://example.com/?q={{selection}}".into(),
            ..Default::default()
        });
        cfg.providers.push(CustomProvider {
            name: "local".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            api_key: "sk-local".into(),
        });
        cfg.shortcuts.insert(
            "MouseClick+MouseMove".into(),
            Shortcut {
                mode: ExecutionMode::Toolbar,
                rules: vec![
                    Rule {
                        id: "r1".into(),
                        shortcut: "MouseClick+MouseMove".into(),
                        case: "numbers".into(),
                        action: "copy".into(),
                        ..Default::default()
                    },
                    Rule {
                        id: "r2".into(),
                        shortcut: "MouseClick+MouseMove".into(),
                        case: "url".into(),
                        action: "open_urls".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        cfg
    }

    #[test]
    fn field_specs_cover_every_editable_section_and_roundtrip_via_apply() {
        let mut cfg = sample();
        let specs = field_specs(&cfg);
        let keys: Vec<&str> = specs.iter().map(|s| s.key.as_str()).collect();
        for expected in [
            "general.long_press_duration",
            "general.blacklist",
            "general.show_in_system_tray",
            "general.editor_project_path",
            "general.editor_code_path",
            "extensions.editor_jump_toolbar_auto_add",
            "toolbar.action_count",
            "rule:0:0:case",
            "rule:0:1:action",
            "prompt:0:provider",
            "prompt:0:prompt",
            "searcher:0:browser",
            "searcher:0:url",
            "provider:0:base_url",
            "secret:openai",
            "secret:ollama_host",
        ] {
            assert!(keys.contains(&expected), "missing field {expected}");
        }
        // Re-applying every current value is a no-op (and valid).
        for spec in &specs {
            apply_field(&mut cfg, &spec.key, &spec.value).unwrap();
        }
        assert_eq!(cfg, sample());
    }

    #[test]
    fn searcher_browser_field_trims_and_clears_to_default() {
        let mut cfg = sample();
        apply_field(&mut cfg, "searcher:0:browser", "  chrome  ").unwrap();
        assert_eq!(cfg.searchers[0].browser.as_deref(), Some("chrome"));
        apply_field(&mut cfg, "searcher:0:browser", "   ").unwrap();
        assert_eq!(cfg.searchers[0].browser, None);
        assert_eq!(field_label("searcher:0:browser"), "浏览器");
        assert_eq!(
            issue_path_for_key(&cfg, "searcher:0:browser").as_deref(),
            Some("searchers[0].browser")
        );
    }

    #[test]
    fn apply_field_parses_optional_values_and_reports_bad_numbers() {
        let mut cfg = sample();
        apply_field(&mut cfg, "general.long_press_duration", "1200").unwrap();
        assert_eq!(cfg.settings.long_press_duration, 1200);
        assert!(apply_field(&mut cfg, "general.show_in_system_tray", "false").is_ok());
        assert!(!cfg.settings.show_in_system_tray);
        assert!(apply_field(&mut cfg, "general.show_in_system_tray", "perhaps").is_err());
        assert!(
            !cfg.settings.show_in_system_tray,
            "bad input keeps old value"
        );
        apply_field(&mut cfg, "general.show_in_system_tray", "true").unwrap();
        assert!(cfg.settings.show_in_system_tray);

        let err = apply_field(&mut cfg, "general.long_press_duration", "abc").unwrap_err();
        assert!(err.contains("整数"));
        assert_eq!(
            cfg.settings.long_press_duration, 1200,
            "bad input keeps old value"
        );

        apply_field(
            &mut cfg,
            "general.blacklist",
            "C:\\App\\*.exe; https://x.test ; ",
        )
        .unwrap();
        assert_eq!(
            cfg.settings.blacklist,
            vec!["C:\\App\\*.exe", "https://x.test"]
        );
        apply_field(
            &mut cfg,
            "general.editor_project_path",
            "  D:\\Code\\demo  ",
        )
        .unwrap();
        assert_eq!(cfg.settings.editor_project_path, "D:\\Code\\demo");
        apply_field(&mut cfg, "extensions.editor_jump_toolbar_auto_add", "false").unwrap();
        assert!(!cfg.settings.editor_jump_toolbar_auto_add);
        assert!(apply_field(&mut cfg, "extensions.editor_jump_toolbar_auto_add", "bad").is_err());
        apply_field(&mut cfg, "extensions.editor_jump_toolbar_auto_add", "true").unwrap();
        apply_field(&mut cfg, "general.editor_code_path", "  ").unwrap();
        assert!(cfg.settings.editor_code_path.is_empty());

        apply_field(&mut cfg, "rule:0:0:case", "regexp-rx").unwrap();
        assert_eq!(
            cfg.shortcuts["MouseClick+MouseMove"].rules[0].case,
            "regexp-rx"
        );
        apply_field(&mut cfg, "prompt:0:system_prompt", "sys").unwrap();
        assert_eq!(cfg.prompts[0].options.system_prompt.as_deref(), Some("sys"));
        apply_field(&mut cfg, "prompt:0:system_prompt", "").unwrap();
        assert!(cfg.prompts[0].options.system_prompt.is_none());
        apply_field(&mut cfg, "prompt:0:max_tokens", "512").unwrap();
        assert_eq!(cfg.prompts[0].options.max_tokens, Some(512));
        apply_field(&mut cfg, "prompt:0:max_tokens", "").unwrap();
        assert!(cfg.prompts[0].options.max_tokens.is_none());
        assert!(apply_field(&mut cfg, "prompt:0:max_tokens", "x").is_err());
        apply_field(&mut cfg, "prompt:0:max_tokens", "0").unwrap();
        assert!(cfg.prompts[0].options.max_tokens.is_none());
        assert!(apply_field(&mut cfg, "prompt:0:max_tokens", "-1").is_err());
        apply_field(&mut cfg, "prompt:0:top_p", "0.8").unwrap();
        assert_eq!(cfg.prompts[0].options.top_p, Some(0.8));
        apply_field(&mut cfg, "prompt:0:temperature", "0.5").unwrap();
        assert_eq!(cfg.prompts[0].options.temperature, Some(0.5));
        assert!(apply_field(&mut cfg, "prompt:0:temperature", "NaN").is_err());
        apply_field(&mut cfg, "secret:openai", "sk-openai").unwrap();
        assert_eq!(cfg.openai_api_key, "sk-openai");
        apply_field(&mut cfg, "provider:0:api_key", "").unwrap();
        assert!(cfg.providers[0].api_key.is_empty());
        assert!(apply_field(&mut cfg, "rule:9:0:id", "x").is_err());
        assert!(apply_field(&mut cfg, "unknown", "x").is_err());
    }

    #[test]
    fn issue_mapping_links_fields_to_validation_paths() {
        let mut cfg = sample();
        cfg.settings.toolbar_action_count = 99;
        cfg.prompts[0].provider = "openai".into();
        cfg.prompts[0].model.clear();
        cfg.shortcuts.get_mut("MouseClick+MouseMove").unwrap().rules[0].case = "nonsense".into();
        let issues = validate_config(&cfg);
        let long = issue_for_field(&cfg, &issues, "toolbar.action_count").unwrap();
        assert_eq!(long.path, "settings.toolbarActionCount");
        let prompt = issue_for_field(&cfg, &issues, "prompt:0:provider").unwrap();
        assert_eq!(prompt.path, "prompts[0]");
        let rule = issue_for_field(&cfg, &issues, "rule:0:0:case").unwrap();
        assert!(rule.path.ends_with(".case"));
        assert!(issue_for_field(&cfg, &issues, "rule:0:0:action").is_none());
    }

    #[test]
    fn shortcut_and_rule_edits_toggle_disable_add_remove_and_reorder() {
        let mut cfg = sample();
        assert!(add_shortcut(&mut cfg, " ").is_err());
        assert!(add_shortcut(&mut cfg, "MouseClick+MouseMove").is_err());
        // New groups start empty: an unfinished shortcut must never fire.
        let created = add_shortcut(&mut cfg, "MouseClick+MouseClick").unwrap();
        assert_eq!(created, DBCLICK_SHORTCUT);
        let section = cfg.shortcuts.get_mut("MouseClick+MouseClick").unwrap();
        assert!(section.rules.is_empty());
        assert_eq!(section.mode, ExecutionMode::Toolbar);
        add_rule(&mut cfg, "MouseClick+MouseClick");
        let section = cfg.shortcuts.get_mut("MouseClick+MouseClick").unwrap();
        assert_eq!(section.rules.len(), 1);
        assert!(
            section.rules[0].case.is_empty(),
            "new rules skip recognition"
        );
        assert!(section.rules[0].action == "copy");
        cycle_mode(section);
        assert_eq!(section.mode, ExecutionMode::Quiet);
        section.disabled = true;
        assert!(section.disabled);

        let name = "MouseClick+MouseMove";
        add_rule(&mut cfg, name);
        assert_eq!(cfg.shortcuts[name].rules.len(), 3);
        assert_eq!(cfg.shortcuts[name].rules[2].id, "r3");
        move_rule(&mut cfg, name, 2, -1);
        assert_eq!(cfg.shortcuts[name].rules[1].id, "r3");
        move_rule(&mut cfg, name, 0, 1);
        assert_eq!(cfg.shortcuts[name].rules[0].id, "r3");
        move_rule(&mut cfg, name, 0, -1);
        assert_eq!(
            cfg.shortcuts[name].rules[0].id, "r3",
            "out-of-range move is a no-op"
        );
        remove_rule(&mut cfg, name, 0);
        assert_eq!(cfg.shortcuts[name].rules.len(), 2);
        remove_shortcut(&mut cfg, name);
        assert!(!cfg.shortcuts.contains_key(name));
    }

    #[test]
    fn shortcut_names_are_validated_and_canonicalized() {
        assert!(normalize_shortcut_name("   ").is_err());
        assert!(normalize_shortcut_name("Ctrl+").is_err());
        assert!(normalize_shortcut_name("Hyper+KeyA").is_err());
        assert!(normalize_shortcut_name("KeyAA").is_err());
        assert_eq!(
            normalize_shortcut_name(DRAG_SHORTCUT).unwrap(),
            DRAG_SHORTCUT
        );
        assert_eq!(normalize_shortcut_name("LongPress").unwrap(), "LongPress");
        assert_eq!(
            normalize_shortcut_name("ctrl+shift+keya").unwrap(),
            "Control+Shift+KeyA"
        );
        assert_eq!(normalize_shortcut_name("win+f5").unwrap(), "Meta+F5");
        assert_eq!(normalize_shortcut_name("alt+digit1").unwrap(), "Alt+Digit1");
        assert!(is_preset_mouse_shortcut(TRIPLE_CLICK_SHORTCUT));
        assert!(!is_preset_mouse_shortcut("Control+Shift+KeyA"));

        // Keyboard groups default to quiet mode; mouse gestures to the toolbar.
        let mut cfg = sample();
        let name = add_shortcut(&mut cfg, "ctrl+shift+keya").unwrap();
        assert_eq!(name, "Control+Shift+KeyA");
        assert_eq!(cfg.shortcuts[&name].mode, ExecutionMode::Quiet);
        assert!(add_shortcut(&mut cfg, "Control+Shift+KeyA").is_err());
    }

    #[test]
    fn captured_keyboard_shortcuts_map_to_canonical_names() {
        // GPUI reports letters lowercased and shifted punctuation as the
        // produced character; both must land on the core code format.
        assert_eq!(
            keyboard_shortcut_from_capture("a", true, false, true, false).unwrap(),
            "Control+Shift+KeyA"
        );
        assert_eq!(
            keyboard_shortcut_from_capture("1", false, true, false, false).unwrap(),
            "Alt+Digit1"
        );
        assert_eq!(
            keyboard_shortcut_from_capture("space", false, false, false, true).unwrap(),
            "Meta+Space"
        );
        assert_eq!(
            keyboard_shortcut_from_capture("f5", false, false, false, false).unwrap(),
            "F5"
        );
        assert_eq!(
            keyboard_shortcut_from_capture("!", false, false, false, false).unwrap(),
            "Shift+Digit1"
        );
        assert_eq!(
            keyboard_shortcut_from_capture("?", false, false, true, false).unwrap(),
            "Shift+Slash"
        );
        assert_eq!(
            keyboard_shortcut_from_capture("left", true, false, true, false).unwrap(),
            "Control+Shift+ArrowLeft"
        );
        assert!(
            keyboard_shortcut_from_capture("a", false, false, false, false)
                .unwrap_err()
                .contains("Ctrl")
        );
        assert!(keyboard_shortcut_from_capture("control", true, false, false, false).is_err());
        assert!(keyboard_shortcut_from_capture("unknown-key", true, false, false, false).is_err());
        assert_eq!(mouse_shortcut_label(DRAG_SHORTCUT), Some("鼠标拖拽"));
        assert_eq!(mouse_shortcut_label(DBCLICK_SHORTCUT), Some("鼠标双击"));
        assert_eq!(mouse_shortcut_label("Control+KeyA"), None);
    }

    #[test]
    fn recognition_and_action_catalogs_cover_custom_definitions() {
        let mut cfg = sample();
        add_regexp(&mut cfg);
        add_predicate(&mut cfg);
        add_model(&mut cfg);
        add_script(&mut cfg);

        let cases = case_choices(&cfg);
        assert_eq!(cases[0].value, "", "skip recognition is always offered");
        assert!(cases.iter().any(|c| c.group == "内置类型"));
        assert!(cases.iter().any(|c| c.group == "自然语言"));
        assert!(cases.iter().any(|c| c.group == "编程语言"));
        let editor_jump_enabled = crate::editor_jump::installed().is_some_and(|info| info.enabled);
        assert_eq!(
            cases.iter().any(|c| c.group == "扩展" && c.value == "editor_jump_location"),
            editor_jump_enabled
        );
        let custom: Vec<&str> = cases
            .iter()
            .filter(|c| c.group == "自定义识别")
            .map(|c| c.value.as_str())
            .collect();
        assert_eq!(custom.len(), 3, "regexp + predicate + model");
        assert!(custom.iter().any(|v| v.starts_with("regexp-")));
        assert!(custom.iter().any(|v| v.starts_with("predicate-")));
        assert!(custom.iter().any(|v| v.starts_with("model-")));

        let actions = action_choices(&cfg);
        assert!(actions.iter().any(|c| c.group == "内置动作"));
        assert_eq!(
            actions.iter().any(|c| c.group == "扩展" && c.value == crate::editor_jump::ACTION),
            editor_jump_enabled
        );
        assert!(actions
            .iter()
            .any(|c| c.group == "AI 对话" && c.value == "prompt-p1"));
        assert!(actions
            .iter()
            .any(|c| c.group == "脚本执行" && c.value.starts_with("script-")));
        assert!(actions
            .iter()
            .any(|c| c.group == "网页搜索" && c.value == "searcher-s1"));

        assert_eq!(case_display(&cfg, ""), "跳过识别");
        assert_eq!(case_display(&cfg, "regexp-nope"), "regexp-nope");
        assert_eq!(action_display(""), "未设置动作");
        assert!(!action_display("copy").is_empty());
        // Custom actions show their definition id, not the prefixed value.
        assert_eq!(action_display("prompt-p1"), "p1");
        assert_eq!(action_display("script-s1"), "s1");
        assert_eq!(action_display("searcher-s1"), "s1");
    }

    #[test]
    fn custom_recognition_and_action_lists_add_remove_and_move() {
        let mut cfg = sample();
        add_model(&mut cfg);
        add_model(&mut cfg);
        assert_eq!(cfg.models.len(), 2);
        assert_ne!(cfg.models[0].id, cfg.models[1].id);
        move_model(&mut cfg, 1, -1);
        assert_eq!(cfg.models[0].id, "model2");
        remove_model(&mut cfg, 0);
        assert_eq!(cfg.models.len(), 1);

        add_regexp(&mut cfg);
        add_regexp(&mut cfg);
        assert_eq!(cfg.regexps.len(), 2);
        move_regexp(&mut cfg, 1, -1);
        assert_eq!(cfg.regexps[0].id, "regexp2");
        remove_regexp(&mut cfg, 0);
        assert_eq!(cfg.regexps.len(), 1);

        add_predicate(&mut cfg);
        add_predicate(&mut cfg);
        assert_eq!(cfg.predicates.len(), 2);
        move_predicate(&mut cfg, 1, -1);
        assert_eq!(cfg.predicates[0].id, "predicate2");
        remove_predicate(&mut cfg, 0);
        assert_eq!(cfg.predicates.len(), 1);

        add_script(&mut cfg);
        add_script(&mut cfg);
        assert_eq!(cfg.scripts.len(), 2);
        assert_eq!(script_lang_label(cfg.scripts[0].lang), "JavaScript");
        cycle_script_lang(&mut cfg.scripts[0]);
        assert_eq!(script_lang_label(cfg.scripts[0].lang), "Python");
        cycle_script_lang(&mut cfg.scripts[0]);
        assert_eq!(script_lang_label(cfg.scripts[0].lang), "Shell");
        cycle_script_lang(&mut cfg.scripts[0]);
        assert_eq!(script_lang_label(cfg.scripts[0].lang), "PowerShell");
        cycle_script_lang(&mut cfg.scripts[0]);
        assert_eq!(script_lang_label(cfg.scripts[0].lang), "JavaScript");
        move_script(&mut cfg, 1, -1);
        assert_eq!(cfg.scripts[0].id, "script2");
        remove_script(&mut cfg, 0);
        assert_eq!(cfg.scripts.len(), 1);
    }

    #[test]
    fn rule_cycles_and_flags_rotate_through_defaults() {
        let mut rule = Rule::default();
        cycle_rule_display(&mut rule);
        assert_eq!(rule.display_mode, Some(DisplayMode::Label));
        cycle_rule_display(&mut rule);
        assert_eq!(rule.display_mode, Some(DisplayMode::Icon));
        cycle_rule_display(&mut rule);
        assert_eq!(rule.display_mode, Some(DisplayMode::Both));
        cycle_rule_display(&mut rule);
        assert_eq!(rule.display_mode, None);

        cycle_rule_output(&mut rule);
        assert_eq!(rule_output(&rule), ActionOutput::Copy);
        assert_eq!(rule.clipboard, Some(true));
        cycle_rule_output(&mut rule);
        assert_eq!(rule_output(&rule), ActionOutput::Popup);
        assert_eq!(rule.output_mode, Some(OutputMode::Popup));
        cycle_rule_output(&mut rule);
        assert_eq!(rule_output(&rule), ActionOutput::PopupCopy);
        cycle_rule_output(&mut rule);
        assert_eq!(rule_output(&rule), ActionOutput::Replace);
        assert_eq!(rule.output_mode, Some(OutputMode::Replace));
        cycle_rule_output(&mut rule);
        assert_eq!(rule_output(&rule), ActionOutput::Silent);
        cycle_rule_output(&mut rule);
        assert_eq!(rule_output(&rule), ActionOutput::Follow);
        assert_eq!(rule.output_mode, None);
        assert_eq!(rule.clipboard, None);

        for flag in ["preview", "history", "clipboard"] {
            toggle_rule_flag(&mut rule, flag);
        }
        assert_eq!(rule.preview, Some(true));
        toggle_rule_flag(&mut rule, "preview");
        assert_eq!(rule.preview, Some(false));
        toggle_rule_flag(&mut rule, "preview");
        assert_eq!(rule.preview, None);
        assert_eq!(rule_flag_label(rule.preview), "默认");
    }

    #[test]
    fn prompt_provider_choices_only_list_resolvable_services() {
        let mut cfg = sample();
        cfg.deepseek_api_key = "test-key".into();
        cfg.xai_api_key = "   ".into();
        cfg.providers[0].api_key.clear(); // A custom local endpoint can be unauthenticated.
        cfg.providers.push(CustomProvider {
            name: "missing-address".into(),
            base_url: String::new(),
            api_key: String::new(),
        });
        cfg.providers.push(CustomProvider {
            name: "openai".into(), // Built-in routing has priority.
            base_url: "http://127.0.0.1:8081/v1".into(),
            api_key: String::new(),
        });
        assert_eq!(
            prompt_provider_choices(&cfg),
            vec![
                ("deepseek", "DeepSeek"),
                ("ollama", "Ollama"),
                ("lmstudio", "LM Studio"),
                ("local", "local")
            ]
        );

        cfg.providers.push(CustomProvider {
            name: "deepseek".into(),
            base_url: "http://127.0.0.1:8082/v1".into(),
            api_key: String::new(),
        });
        assert_eq!(
            prompt_provider_choices(&cfg)
                .into_iter()
                .filter(|(id, _)| *id == "deepseek")
                .collect::<Vec<_>>(),
            vec![("deepseek", "deepseek")]
        );
    }

    #[test]
    fn selecting_a_different_prompt_provider_clears_only_its_model() {
        let mut cfg = sample();
        add_prompt(&mut cfg);
        assert!(cfg.prompts[1].provider.is_empty());
        assert!(cfg.prompts[1].model.is_empty());

        let prompt = &mut cfg.prompts[0];
        assert!(!select_prompt_provider(prompt, "openai"));
        assert_eq!(prompt.model, "gpt");
        assert!(select_prompt_provider(prompt, "deepseek"));
        assert_eq!(prompt.provider, "deepseek");
        assert!(prompt.model.is_empty());
        assert_eq!(prompt.prompt, "{{selection}}");
        apply_field(&mut cfg, "prompt:0:model", "deepseek-chat").unwrap();
        assert_eq!(cfg.prompts[0].model, "deepseek-chat");
        assert!(cfg.prompts[1].model.is_empty());
    }

    #[test]
    fn prompt_searcher_provider_lists_add_remove_and_move() {
        let mut cfg = sample();
        add_prompt(&mut cfg);
        assert_eq!(cfg.prompts.len(), 2);
        assert_eq!(cfg.prompts[1].id, "prompt1");
        move_prompt(&mut cfg, 1, -1);
        assert_eq!(cfg.prompts[0].id, "prompt1");
        remove_prompt(&mut cfg, 0);
        assert_eq!(cfg.prompts.len(), 1);

        add_searcher(&mut cfg);
        assert_eq!(cfg.searchers.len(), 2);
        move_searcher(&mut cfg, 1, -1);
        assert_eq!(
            cfg.searchers[0].url,
            "https://www.bing.com/search?q={{selection}}"
        );
        remove_searcher(&mut cfg, 0);
        assert_eq!(cfg.searchers.len(), 1);

        add_provider(&mut cfg);
        assert_eq!(cfg.providers.len(), 2);
        move_provider(&mut cfg, 1, -1);
        assert_eq!(cfg.providers[0].name, "provider1");
        remove_provider(&mut cfg, 0);
        assert_eq!(cfg.providers.len(), 1);
    }

    #[test]
    fn prepare_and_validate_draft_merge_parse_errors() {
        let cfg = sample();
        let prepared = prepare_for_save(&cfg);
        assert_eq!(prepared.schema_version, CURRENT_SCHEMA_VERSION);
        assert!(validate_draft(&prepared, &[]).is_empty());
        let errors = vec![("toolbar.action_count".into(), "必须是整数".into())];
        let lines = validate_draft(&prepared, &errors);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("工具栏最多显示动作数"));
    }

    #[test]
    fn action_group_composer_roundtrip_and_cleanup() {
        let mut cfg = sample();
        let shortcut = rustytext_core::constants::DRAG_SHORTCUT;
        cfg.shortcuts.insert(
            shortcut.into(),
            Shortcut {
                rules: vec![Rule {
                    action: "copy".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        let id = ensure_rule_group(&mut cfg, shortcut, 0);
        assert_eq!(
            cfg.shortcuts[shortcut].rules[0].action,
            format!("group-{id}")
        );
        assert_eq!(cfg.action_groups.len(), 1);
        assert!(apply_field(&mut cfg, "rule:0:0:group_name", "代码处理组").is_ok());
        assert_eq!(cfg.action_groups[0].name, "代码处理组");
        assert_eq!(
            group_display(&cfg, &cfg.shortcuts[shortcut].rules[0].action).as_deref(),
            Some("代码处理组（0 项）")
        );
        assert!(toggle_group_action(&mut cfg, &id, "trim"));
        assert!(toggle_group_action(&mut cfg, &id, "snake_case"));
        assert_eq!(
            group_action_output(&cfg.action_groups[0].actions[0]),
            ActionOutput::Follow
        );
        set_group_action_output(&mut cfg, &id, 1, ActionOutput::PopupCopy);
        assert_eq!(
            group_action_output(&cfg.action_groups[0].actions[1]),
            ActionOutput::PopupCopy
        );
        move_group_action(&mut cfg, &id, 1, -1);
        assert_eq!(cfg.action_groups[0].actions[0].action, "snake_case");
        assert!(!toggle_group_action(&mut cfg, &id, "trim"));
        assert_eq!(cfg.action_groups[0].actions.len(), 1);
        assert!(validate_draft(&cfg, &[]).is_empty());

        remove_rule_group(&mut cfg, shortcut, 0, "copy");
        assert_eq!(cfg.shortcuts[shortcut].rules[0].action, "copy");
        assert!(cfg.action_groups.is_empty());
    }
}
