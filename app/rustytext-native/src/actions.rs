//! Action execution and selection delivery → toolbar/quiet dispatch (T11).
//!
//! The worker thread never touches UI: accepted selections are planned against
//! the configured shortcut groups ([`rustytext_core::toolbar::plan_delivery`]).
//! Quiet-mode actions execute directly on the worker thread; toolbar-mode
//! actions are published as a single latest [`ToolbarRequest`] and the UI
//! thread is woken with a posted message. Action errors are exposed as stable
//! codes plus short readable messages and never include selection text.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rustytext_core::ai as core_ai;
use rustytext_core::constants::{APP_MARK, LONG_PRESS_SHORTCUT, PROMPT_MARK, SCRIPT_MARK, SEARCHER_MARK};
use rustytext_core::executor::{
    decide_output, plan_app_jump, plan_rule_action, ActionPlan, ActionPlanError, OutputDecision,
};
use rustytext_core::gesture::Point;
use rustytext_core::history as core_history;
use rustytext_core::matcher::{MatcherSupport, StaticSupport};
use rustytext_core::model::{ActionType, ConfigFile, Entry, Prompt, Rule, TranslationPrompt};
use rustytext_core::script::{ScriptError, ScriptInput, ScriptLanguage};
use rustytext_core::toolbar::{
    plan_delivery_with_policy, toolbar_label, DeliveryPlan, ToolbarEntry,
};

use crate::ai::{AiEngine, AiStartError};
use crate::config_cell::ConfigCell;
use crate::history::HistoryHandle;
use crate::platform::{self, SelectionBounds};
use crate::script::ScriptRunner;
use crate::worker::{
    CaptureFailure, DeliveredSelection, DeliverySink, LongPressRequest,
};
#[cfg(test)]
use crate::worker::DeliveryPolicy;

/// Latest-only mailbox between the worker and the UI thread.
#[derive(Default)]
pub struct ToolbarRequests {
    inner: Mutex<Option<ToolbarRequest>>,
}

impl ToolbarRequests {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn publish(&self, request: ToolbarRequest) {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = Some(request);
    }

    pub fn take(&self) -> Option<ToolbarRequest> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Everything the native toolbar window needs for one presentation.
#[derive(Clone)]
pub struct ToolbarRequest {
    pub generation: u64,
    pub shortcut: String,
    /// Quiet rules that require confirmation present a result window instead.
    pub pending_prompt: Option<(String, Arc<PendingPrompt>)>,
    /// Quiet rules with popup output present the generic result window
    /// instead: (title, result text, original selection).
    pub result_popup: Option<(String, String, String)>,
    /// Selected text; kept in memory only while the toolbar is visible.
    pub selection: String,
    pub bounds: Option<SelectionBounds>,
    pub trigger_pos: Point,
    pub source_window: Option<isize>,
    pub source_app: Option<String>,
    pub entries: Vec<ToolbarEntry>,
    /// Matching actions beyond `toolbarActionCount`, listed in the toolbar's
    /// "more" popup.
    pub overflow: Vec<ToolbarEntry>,
    /// False for OCR text-layer selections: replace/paste output degrades to
    /// "copy + notice" and result popups hide their insert action.
    pub write_back: bool,
    /// Owning OCR session; the UI drops the request when that session closed.
    pub ocr_session: Option<u64>,
}

/// Platform side effects used by action execution (injectable for tests).
pub trait ActionOps: Send {
    fn set_clipboard_text(&mut self, text: &str) -> Result<(), String>;
    fn get_clipboard_text(&mut self) -> String;
    /// Sends Ctrl+V to the foreground window (paste action).
    fn send_paste(&mut self) -> Result<(), String>;
    fn open_target(&mut self, target: &str) -> Result<(), String>;
    fn launch_app(
        &mut self,
        target: &str,
        args: Option<&str>,
        working_dir: Option<&str>,
    ) -> Result<(), String> {
        let _ = (target, args, working_dir);
        Err("app_launch_not_supported".into())
    }
    fn activate_app(&mut self, _target: &str) -> Result<(), platform::AppActivationError> {
        Err(platform::AppActivationError::WindowNotFound)
    }
    /// Open a target in a chosen browser; empty `browser` means system default.
    fn open_target_in_browser(&mut self, target: &str, browser: &str) -> Result<(), String> {
        let _ = browser;
        self.open_target(target)
    }
}

/// Production platform implementation.
pub struct PlatformOps;

impl ActionOps for PlatformOps {
    fn set_clipboard_text(&mut self, text: &str) -> Result<(), String> {
        platform::clipboard::set_clipboard_text(text)
    }

    fn get_clipboard_text(&mut self) -> String {
        platform::clipboard::get_clipboard_text()
    }

    fn send_paste(&mut self) -> Result<(), String> {
        platform::clipboard::send_paste_keys()
    }

    fn open_target(&mut self, target: &str) -> Result<(), String> {
        if platform::open_target(target) {
            Ok(())
        } else {
            Err("ShellExecuteW failed".into())
        }
    }

    fn launch_app(
        &mut self,
        target: &str,
        args: Option<&str>,
        working_dir: Option<&str>,
    ) -> Result<(), String> {
        platform::launch_app(target, args, working_dir)
    }

    fn activate_app(&mut self, target: &str) -> Result<(), platform::AppActivationError> {
        platform::activate_app(target)
    }

    fn open_target_in_browser(&mut self, target: &str, browser: &str) -> Result<(), String> {
        use platform::browser::BrowserOpenError;
        match platform::open_target_in_browser(target, browser) {
            Ok(()) => Ok(()),
            Err(BrowserOpenError::NotFound) => Err("browser_not_found".into()),
            Err(BrowserOpenError::LaunchFailed) => Err("browser_launch_failed".into()),
        }
    }
}

/// Stable log-safe action failure with a short user-readable message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionError {
    pub code: &'static str,
    pub message: &'static str,
}

impl ActionError {
    fn from_plan(err: ActionPlanError) -> Self {
        match err {
            ActionPlanError::UnsupportedAction(_) => Self {
                code: "unsupported_action",
                message: "暂不支持该动作",
            },
            ActionPlanError::UnsupportedOutputMode => Self {
                code: "unsupported_output_mode",
                message: "该动作未配置可执行的输出方式",
            },
            ActionPlanError::PreviewNotSupported => Self {
                code: "preview_not_supported",
                message: "预览动作暂不支持点击执行",
            },
            ActionPlanError::SearcherNotFound(_) => Self {
                code: "searcher_not_found",
                message: "未找到对应的搜索配置",
            },
            ActionPlanError::NothingToOpen => Self {
                code: "nothing_to_open",
                message: "未找到可打开的链接或路径",
            },
        }
    }

    fn clipboard() -> Self {
        Self {
            code: "clipboard_failed",
            message: "无法写入系统剪贴板",
        }
    }

    fn paste_failed() -> Self {
        Self {
            code: "paste_failed",
            message: "无法发送粘贴快捷键",
        }
    }

    fn open_failed() -> Self {
        Self {
            code: "open_failed",
            message: "无法打开链接或路径",
        }
    }

    fn browser_not_found() -> Self {
        Self {
            code: "browser_not_found",
            message: "未找到指定的浏览器，请检查浏览器设置",
        }
    }

    fn prompt_not_found() -> Self {
        Self {
            code: "prompt_not_found",
            message: "未找到对应的提示词配置",
        }
    }

    fn ai_unavailable() -> Self {
        Self {
            code: "ai_unavailable",
            message: "AI 引擎不可用",
        }
    }

    fn script_not_found() -> Self {
        Self {
            code: "script_not_found",
            message: "未找到对应的脚本配置",
        }
    }

    fn app_not_found() -> Self {
        Self {
            code: "app_not_found",
            message: "目标应用配置不存在或已失效，请重新选择",
        }
    }

    fn app_path_missing() -> Self {
        Self {
            code: "app_path_missing",
            message: "应用路径不存在，可能已卸载或移动",
        }
    }

    fn app_launch_failed() -> Self {
        Self {
            code: "app_launch_failed",
            message: "无法启动目标应用",
        }
    }

    fn script_unavailable() -> Self {
        Self {
            code: "script_unavailable",
            message: "脚本执行器不可用",
        }
    }

    // 维护标记：脚本 Popup 已支持（下方脚本分支返回 popup_text，经 toolbar.rs /
    // result_popup.rs 的通用结果窗口展示；静默路径经 ToolbarRequest::result_popup）。
    // 若今后实现了 preview（悬停预览）或改动脚本 Popup 行为，必须同步更新导入报告
    // crates/rustytext-core/src/import.rs、settings_model.rs 的 ACTION_HINTS 和
    // ui.rs 的「弹窗设置」提示文案，避免报告/文案与运行时再次脱节。
    fn preview_not_supported() -> Self {
        Self {
            code: "preview_not_supported",
            message: "预览动作暂不支持点击执行",
        }
    }

    fn from_script(err: ScriptError) -> Self {
        match err {
            ScriptError::UnsupportedLanguage(_) => Self {
                code: "script_unsupported_language",
                message: "脚本语言缺失或不受支持",
            },
            ScriptError::MissingRuntime(lang) => Self {
                code: "script_runtime_missing",
                message: match lang {
                    ScriptLanguage::Javascript => "缺少 JavaScript 运行时（需要 Node.js 或 Deno）",
                    ScriptLanguage::Python => "缺少 Python 解释器",
                    ScriptLanguage::Shell => "缺少 Shell 运行时（sh）",
                    ScriptLanguage::Powershell => "缺少 PowerShell",
                },
            },
            ScriptError::SpawnFailed => Self {
                code: "script_spawn_failed",
                message: "无法启动脚本运行时",
            },
            ScriptError::Failed => Self {
                code: "script_failed",
                message: "脚本执行失败",
            },
            ScriptError::BlockedByPolicy => Self {
                code: "script_blocked",
                message: "Windows 应用控制策略阻止了脚本解释器启动",
            },
            ScriptError::Timeout => Self {
                code: "script_timeout",
                message: "脚本执行超时",
            },
            ScriptError::OutputTooLarge => Self {
                code: "script_output_too_large",
                message: "脚本输出超过大小上限",
            },
            ScriptError::InvalidOutput => Self {
                code: "script_invalid_output",
                message: "脚本输出格式无效",
            },
        }
    }

    pub(crate) fn from_ai_start(err: AiStartError) -> Self {
        match err {
            AiStartError::Provider(provider) => match provider {
                core_ai::ProviderError::MissingKey(_) => Self {
                    code: "ai_missing_key",
                    message: "AI 服务缺少 API 密钥",
                },
                core_ai::ProviderError::MissingBaseUrl(_) => Self {
                    code: "ai_missing_base_url",
                    message: "AI 服务未配置 Base URL",
                },
                core_ai::ProviderError::Unsupported(_) => Self {
                    code: "ai_unsupported_provider",
                    message: "不支持的 AI 服务提供方",
                },
            },
            AiStartError::Engine(_) => Self::ai_unavailable(),
            AiStartError::FollowUpUnavailable => Self {
                code: "ai_follow_up_unavailable",
                message: "无法继续此对话，请等待结果完成或重新运行此动作。",
            },
        }
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct ActionReport {
    pub copied: bool,
    pub opened: usize,
    /// Lets the presenting UI follow the session that this action started.
    pub ai_session_id: Option<u64>,
    pub pending_prompt: Option<Box<PendingPrompt>>,
    /// Plain text result to show in the existing result window.
    pub popup_text: Option<String>,
    /// Result that should replace the current selection after the clipboard
    /// has been written.
    pub replace_text: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct PendingPrompt {
    prompt: Prompt,
    entry: Entry,
    wants_history: bool,
}

impl PendingPrompt {
    #[cfg(test)]
    pub fn test_draft(prompt: Prompt, selection: &str) -> Self {
        Self {
            prompt,
            entry: Entry {
                selection: selection.to_owned(),
                ..Default::default()
            },
            wants_history: false,
        }
    }

    pub fn source(&self) -> &str {
        &self.entry.selection
    }

    /// Returns a copy whose selection is replaced, so a popup can render a
    /// prompt from source text the user edited before sending.
    pub fn with_selection(&self, selection: &str) -> Self {
        let mut entry = self.entry.clone();
        entry.selection = selection.to_owned();
        Self {
            prompt: self.prompt.clone(),
            entry,
            wants_history: self.wants_history,
        }
    }

    pub fn is_question(&self) -> bool {
        self.prompt.question_mode
    }

    /// Whether this draft expects the user to pick a target language before sending.
    pub fn chooses_translation_target(&self) -> bool {
        self.prompt.choose_translation_target && self.prompt.translation_pair.is_none()
    }

    pub fn send_question(
        &self,
        question: &str,
        engine: &AiEngine,
        history: Option<&Arc<HistoryHandle>>,
    ) -> Result<u64, ActionError> {
        let question = question.trim();
        if question.is_empty() || question.chars().count() > core_ai::MAX_FOLLOW_UP_CHARS {
            return Err(ActionError {
                code: "invalid_question",
                message: "请输入有效的提问。",
            });
        }
        let request = core_ai::render_question_request(&self.prompt, &self.entry, question);
        self.start(request, None, engine, history)
    }

    pub fn send_translation(
        &self,
        target: &str,
        engine: &AiEngine,
        history: Option<&Arc<HistoryHandle>>,
    ) -> Result<u64, ActionError> {
        let request = core_ai::render_chosen_translation(&self.prompt, &self.entry, target).ok_or(
            ActionError {
                code: "invalid_translation_target",
                message: "请选择有效的目标语言。",
            },
        )?;
        self.start(request, Some(target), engine, history)
    }

    fn start(
        &self,
        request: core_ai::PromptRequest,
        target: Option<&str>,
        engine: &AiEngine,
        history: Option<&Arc<HistoryHandle>>,
    ) -> Result<u64, ActionError> {
        let entry = self
            .wants_history
            .then(|| prompt_history(self.entry.clone(), &self.prompt, &request, target));
        let id = engine
            .start_prompt(request)
            .map_err(ActionError::from_ai_start)?;
        if let Some(entry) = entry {
            record_history(history, entry);
        }
        Ok(id)
    }
}

/// Optional process services available to action execution.
#[derive(Clone, Copy, Default)]
pub struct ActionServices<'a> {
    pub ai: Option<&'a Arc<AiEngine>>,
    pub scripts: Option<&'a Arc<ScriptRunner>>,
    pub history: Option<&'a Arc<HistoryHandle>>,
}

fn record_history(history: Option<&Arc<HistoryHandle>>, entry: Entry) {
    if let Some(history) = history {
        let _ = history.record(entry);
    }
}

fn base_entry(rule: &Rule, selection: &str, clipboard: &str) -> Entry {
    Entry {
        id: core_history::next_entry_id(),
        shortcut: rule.shortcut.clone(),
        datetime: core_ai::iso8601_utc_now(),
        clipboard: clipboard.to_string(),
        selection: selection.to_string(),
        case_label: rule.case_label.clone(),
        ..Default::default()
    }
}

fn prompt_history(
    mut entry: Entry,
    prompt: &Prompt,
    request: &core_ai::PromptRequest,
    target: Option<&str>,
) -> Entry {
    entry.action_type = Some(ActionType::Prompt);
    entry.action_label = Some(prompt.id.clone());
    entry.provider = Some(prompt.provider.clone());
    entry.model = Some(prompt.model.clone());
    entry.result = Some(request.follow_up.last().map_or_else(
        || request.user_prompt.clone(),
        |message| message.content.clone(),
    ));
    entry.system_prompt = Some(request.system_prompt.clone());
    entry.max_tokens = prompt.options.max_tokens;
    entry.temperature = prompt.options.temperature;
    entry.top_p = prompt.options.top_p;
    entry.custom_params = prompt.options.custom_params.clone();
    if let Some(target) = target.filter(|target| !target.is_empty()) {
        entry.translation = Some(TranslationPrompt {
            prompt: prompt.prompt.clone(),
            system_prompt: prompt.options.system_prompt.clone(),
            target_language: target.to_string(),
        });
    }
    entry
}

/// Executes a rule for toolbar clicks and quiet deliveries. Prompt actions
/// (`prompt-<id>`) start a process-owned AI session and return immediately.
/// This compatibility wrapper keeps the T12 signature (no script runner or
/// history sink); production callers use [`execute_rule_action_with`].
#[cfg(test)]
pub fn execute_rule_action(
    rule: &Rule,
    selection: &str,
    config: &ConfigFile,
    ops: &mut dyn ActionOps,
    ai: Option<&Arc<AiEngine>>,
) -> Result<ActionReport, ActionError> {
    let services = ActionServices {
        ai,
        ..Default::default()
    };
    execute_rule_action_with(rule, selection, config, ops, &services)
}

/// Executes a rule with the full T14 action services: `prompt-*` (AI),
/// `script-*` (on-demand external runtime), built-in text processors,
/// searchers and clipboard/open side effects. Rules with `history: true`
/// record an entry through the process-owned history store; nothing here logs
/// selection, clipboard or result text.
pub fn execute_rule_action_with(
    rule: &Rule,
    selection: &str,
    config: &ConfigFile,
    ops: &mut dyn ActionOps,
    services: &ActionServices<'_>,
) -> Result<ActionReport, ActionError> {
    let action = rule.action.as_str();
    // A toolbar may still be open after the recognition was disabled.
    if rustytext_core::extensions::is_case(&rule.case)
        && !crate::third_party_extensions::matches(&rule.case, selection)
    {
        return Err(extension_unavailable());
    }
    let is_prompt = action.starts_with(PROMPT_MARK);
    let is_script = action.starts_with(SCRIPT_MARK);
    let wants_history = rule.history == Some(true);
    let searcher_needs_clipboard = action
        .strip_prefix(SEARCHER_MARK)
        .and_then(|id| config.searchers.iter().find(|s| s.id == id))
        .is_some_and(|searcher| searcher.url.contains("{{clipboard}}"));
    // Reference `execute` reads the clipboard once per action and stores it in
    // the Entry; scripts/prompts always need it, as do history entries.
    let clipboard = if is_prompt || is_script || wants_history || searcher_needs_clipboard {
        ops.get_clipboard_text()
    } else {
        String::new()
    };
    let entry = base_entry(rule, selection, &clipboard);

    if rustytext_core::extensions::is_action(action) {
        let (label, output) = crate::third_party_extensions::transform(action, selection)
            .ok_or_else(extension_unavailable)?;
        let report = deliver_text_output(decide_output(rule, &output), &output, ops)?;
        if wants_history {
            let mut history_entry = entry;
            history_entry.action_type = Some(ActionType::Builtin);
            history_entry.action_label = Some(label);
            history_entry.result = Some(output);
            record_history(services.history, history_entry);
        }
        return Ok(report);
    }

    if let Some(id) = action.strip_prefix(PROMPT_MARK) {
        let prompt = config
            .prompts
            .iter()
            .find(|prompt| prompt.id == id)
            .ok_or_else(ActionError::prompt_not_found)?;
        let engine = services.ai.ok_or_else(ActionError::ai_unavailable)?;
        if prompt.question_mode
            || (prompt.choose_translation_target && prompt.translation_pair.is_none())
        {
            return Ok(ActionReport {
                pending_prompt: Some(Box::new(PendingPrompt {
                    prompt: prompt.clone(),
                    entry,
                    wants_history,
                })),
                ..Default::default()
            });
        }
        let detected = prompt
            .translation_pair
            .as_ref()
            .and_then(|_| crate::support::detect_natural_language(&entry.selection));
        let request = core_ai::render_prompt_request(prompt, &entry, detected);
        let history_entry = wants_history
            .then(|| prompt_history(entry, prompt, &request, prompt.target_language.as_deref()));
        let ai_session_id = engine
            .start_prompt(request)
            .map_err(ActionError::from_ai_start)?;
        if let Some(entry) = history_entry {
            record_history(services.history, entry);
        }
        return Ok(ActionReport {
            ai_session_id: Some(ai_session_id),
            ..Default::default()
        });
    }

    if let Some(id) = action.strip_prefix(SCRIPT_MARK) {
        let script = config
            .scripts
            .iter()
            .find(|script| script.id == id)
            .ok_or_else(ActionError::script_not_found)?;
        let lang = ScriptLanguage::from_model(script.lang).map_err(ActionError::from_script)?;
        let runner = services
            .scripts
            .ok_or_else(ActionError::script_unavailable)?;
        let input = ScriptInput {
            datetime: entry.datetime.clone(),
            clipboard: clipboard.clone(),
            selection: selection.to_string(),
        };
        let output = runner
            .run_action(lang, &script.script, &input)
            .map_err(ActionError::from_script)?;
        if wants_history {
            let mut history_entry = entry.clone();
            history_entry.action_type = Some(ActionType::Script);
            history_entry.action_label = Some(script.id.clone());
            history_entry.script_lang = script.lang;
            history_entry.result = Some(output.clone());
            record_history(services.history, history_entry);
        }
        return match rustytext_core::executor::decide_script_output(rule, script, &output) {
            OutputDecision::Copy { text } => {
                ops.set_clipboard_text(&text)
                    .map_err(|_| ActionError::clipboard())?;
                Ok(ActionReport {
                    copied: true,
                    ..Default::default()
                })
            }
            OutputDecision::Replace { text, .. } => {
                ops.set_clipboard_text(&text)
                    .map_err(|_| ActionError::clipboard())?;
                Ok(ActionReport {
                    copied: true,
                    replace_text: Some(text),
                    ..Default::default()
                })
            }
            OutputDecision::Popup { copy_on_popup } => {
                if copy_on_popup {
                    ops.set_clipboard_text(&output)
                        .map_err(|_| ActionError::clipboard())?;
                }
                Ok(ActionReport {
                    copied: copy_on_popup,
                    popup_text: Some(output),
                    ..Default::default()
                })
            }
            OutputDecision::None => Ok(ActionReport::default()),
            OutputDecision::Preview(_) => Err(ActionError::preview_not_supported()),
        };
    }

    if let Some(id) = action.strip_prefix(APP_MARK) {
        if rule.preview == Some(true) {
            return Err(ActionError::preview_not_supported());
        }
        let app = config
            .apps
            .iter()
            .find(|app| app.id == id)
            .ok_or_else(ActionError::app_not_found)?;
        let target = app.target.trim();
        if target.is_empty()
            || (!target.starts_with("shell:")
                && std::path::Path::new(target).extension().is_some()
                && !std::path::Path::new(target).is_file())
        {
            return Err(ActionError::app_path_missing());
        }
        use platform::AppActivationError;
        let args;
        let output = match ops.activate_app(target) {
            Ok(()) => selection,
            Err(AppActivationError::WindowNotFound | AppActivationError::AmbiguousHiddenWindows) => {
                let clipboard = if !wants_history && app.args_template.contains("{{clipboard}}") {
                    ops.get_clipboard_text()
                } else {
                    clipboard
                };
                (args, _) = plan_app_jump(app, selection, &clipboard);
                ops.launch_app(
                    target,
                    (!args.is_empty()).then_some(args.as_str()),
                    app.working_dir.as_deref(),
                )
                .map_err(|_| ActionError::app_launch_failed())?;
                if app.args_template.is_empty() {
                    selection
                } else {
                    &args
                }
            }
            Err(AppActivationError::FocusFailed) => {
                return Err(ActionError {
                    code: "app_window_focus_failed",
                    message: "已找到目标应用，但无法唤起到前台",
                });
            }
        };
        if wants_history {
            let mut history_entry = entry;
            history_entry.action_type = Some(ActionType::Builtin);
            history_entry.action_label = Some(app.id.clone());
            history_entry.result = Some(output.to_owned());
            record_history(services.history, history_entry);
        }
        let decision = rustytext_core::executor::decide_output_with_default(
            rule,
            app.output_mode,
            app.clipboard,
            output,
        );
        let mut report = deliver_text_output(decision, output, ops)?;
        if let Some(text) = &mut report.popup_text {
            *text = selection.to_owned();
        }
        return Ok(report);
    }

    let (report, result_text) = run_rule_action_inner(rule, selection, &clipboard, config, ops)?;
    if wants_history {
        let is_searcher = action.starts_with(SEARCHER_MARK);
        let mut history_entry = entry.clone();
        history_entry.action_type = Some(if is_searcher {
            ActionType::Searcher
        } else {
            ActionType::Builtin
        });
        history_entry.action_label = if is_searcher {
            action.strip_prefix(SEARCHER_MARK).map(str::to_string)
        } else {
            Some(toolbar_label(rule))
        };
        history_entry.result = result_text;
        record_history(services.history, history_entry);
    }
    Ok(report)
}

fn extension_unavailable() -> ActionError {
    ActionError {
        code: "extension_unavailable",
        message: "扩展不可用，或所选文本不符合扩展规则",
    }
}

fn deliver_text_output(
    decision: OutputDecision,
    output: &str,
    ops: &mut dyn ActionOps,
) -> Result<ActionReport, ActionError> {
    let (copy, popup, replace) = match decision {
        OutputDecision::Copy { .. } => (true, false, false),
        OutputDecision::Popup { copy_on_popup } => (copy_on_popup, true, false),
        OutputDecision::Replace { .. } => (true, false, true),
        OutputDecision::None => (false, false, false),
        OutputDecision::Preview(_) => return Err(ActionError::preview_not_supported()),
    };
    if copy {
        ops.set_clipboard_text(output)
            .map_err(|_| ActionError::clipboard())?;
    }
    Ok(ActionReport {
        copied: copy,
        popup_text: popup.then(|| output.to_owned()),
        replace_text: replace.then(|| output.to_owned()),
        ..Default::default()
    })
}

/// Executes one rule against the selection (T11 wrapper). `clipboard` is only
/// read from `ops` when a searcher template actually contains `{{clipboard}}`.
#[cfg(test)]
pub fn run_rule_action(
    rule: &Rule,
    selection: &str,
    config: &ConfigFile,
    ops: &mut dyn ActionOps,
) -> Result<ActionReport, ActionError> {
    let needs_clipboard = rule
        .action
        .strip_prefix(SEARCHER_MARK)
        .and_then(|id| config.searchers.iter().find(|s| s.id == id))
        .is_some_and(|searcher| searcher.url.contains("{{clipboard}}"));
    let clipboard = if needs_clipboard {
        ops.get_clipboard_text()
    } else {
        String::new()
    };
    run_rule_action_inner(rule, selection, &clipboard, config, ops).map(|(report, _)| report)
}

/// Core built-in/searcher execution shared by the wrappers; also returns the
/// text used for a history record (never logged).
fn run_rule_action_inner(
    rule: &Rule,
    selection: &str,
    clipboard: &str,
    config: &ConfigFile,
    ops: &mut dyn ActionOps,
) -> Result<(ActionReport, Option<String>), ActionError> {
    // `paste` is pure keyboard simulation and needs no selection; the other
    // built-in actions are planned by the core executor.
    if rule.action == "paste" {
        ops.send_paste().map_err(|_| ActionError::paste_failed())?;
        return Ok((ActionReport::default(), None));
    }
    let plan =
        plan_rule_action(rule, selection, clipboard, config).map_err(ActionError::from_plan)?;
    let is_searcher = rule.action.starts_with(SEARCHER_MARK);
    match plan {
        ActionPlan::CopyToClipboard(text) => {
            ops.set_clipboard_text(&text)
                .map_err(|_| ActionError::clipboard())?;
            let history_text = if is_searcher {
                Some(text)
            } else {
                rustytext_core::executor::builtin_text_result(&rule.action, selection)
            };
            Ok((
                ActionReport {
                    copied: true,
                    ..Default::default()
                },
                history_text,
            ))
        }
        ActionPlan::Popup {
            text,
            copy_on_popup,
        } => {
            if copy_on_popup {
                ops.set_clipboard_text(&text)
                    .map_err(|_| ActionError::clipboard())?;
            }
            Ok((
                ActionReport {
                    copied: copy_on_popup,
                    popup_text: Some(text.clone()),
                    ..Default::default()
                },
                Some(text),
            ))
        }
        ActionPlan::Replace(text) => {
            ops.set_clipboard_text(&text)
                .map_err(|_| ActionError::clipboard())?;
            let history_text = if is_searcher {
                Some(text.clone())
            } else {
                rustytext_core::executor::builtin_text_result(&rule.action, selection)
            };
            Ok((
                ActionReport {
                    copied: true,
                    replace_text: Some(text),
                    ..Default::default()
                },
                history_text,
            ))
        }
        ActionPlan::NoOutput => {
            let history_text = if is_searcher {
                None
            } else {
                rustytext_core::executor::builtin_text_result(&rule.action, selection)
            };
            Ok((ActionReport::default(), history_text))
        }
        ActionPlan::OpenTargets { targets, browser } => {
            let mut opened = 0;
            for target in &targets {
                let result = match browser.as_deref() {
                    Some(browser) => ops.open_target_in_browser(target, browser),
                    None => ops.open_target(target),
                };
                result.map_err(|err| {
                    if err == "browser_not_found" {
                        ActionError::browser_not_found()
                    } else {
                        ActionError::open_failed()
                    }
                })?;
                opened += 1;
            }
            let history_text = if is_searcher {
                Some(targets.join("\n"))
            } else {
                rustytext_core::executor::builtin_text_result(&rule.action, selection)
            };
            Ok((
                ActionReport {
                    opened,
                    ..Default::default()
                },
                history_text,
            ))
        }
    }
}

/// Readable error text for site action to come later; for T12/T14 popups.
pub fn format_action_error(err: &ActionError) -> String {
    format!("{} ({})", err.message, err.code)
}

/// Diagnostic counters for the delivery/action stage (no selected text).
#[derive(Default)]
pub struct ActionStats {
    pub toolbar_requests: AtomicU64,
    pub plan_skipped: AtomicU64,
    pub quiet_actions: AtomicU64,
    pub actions_ok: AtomicU64,
    pub actions_failed: AtomicU64,
    pub capture_failures: AtomicU64,
    last_skip: Mutex<Option<&'static str>>,
    last_error: Mutex<Option<&'static str>>,
    last_capture_failure: Mutex<Option<String>>,
}

impl ActionStats {
    pub fn snapshot(&self) -> ActionStatsSnapshot {
        ActionStatsSnapshot {
            toolbar_requests: self.toolbar_requests.load(Ordering::Relaxed),
            plan_skipped: self.plan_skipped.load(Ordering::Relaxed),
            quiet_actions: self.quiet_actions.load(Ordering::Relaxed),
            actions_ok: self.actions_ok.load(Ordering::Relaxed),
            actions_failed: self.actions_failed.load(Ordering::Relaxed),
            capture_failures: self.capture_failures.load(Ordering::Relaxed),
            last_skip: *self.last_skip.lock().unwrap_or_else(|e| e.into_inner()),
            last_error: *self.last_error.lock().unwrap_or_else(|e| e.into_inner()),
            last_capture_failure: self
                .last_capture_failure
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActionStatsSnapshot {
    pub toolbar_requests: u64,
    pub plan_skipped: u64,
    pub quiet_actions: u64,
    pub actions_ok: u64,
    pub actions_failed: u64,
    pub capture_failures: u64,
    pub last_skip: Option<&'static str>,
    pub last_error: Option<&'static str>,
    pub last_capture_failure: Option<String>,
}

pub type Notifier = Arc<dyn Fn() + Send + Sync>;

/// Worker-side sink: plans delivered selections and either executes quiet
/// actions immediately or publishes a toolbar request and wakes the UI thread.
pub struct ActionSink {
    config: ConfigCell,
    support: Box<dyn MatcherSupport + Send>,
    requests: Arc<ToolbarRequests>,
    notify: Notifier,
    ops: Box<dyn ActionOps>,
    stats: Arc<ActionStats>,
    ai: Option<Arc<AiEngine>>,
    scripts: Option<Arc<ScriptRunner>>,
    history: Option<Arc<HistoryHandle>>,
}

impl ActionSink {
    #[cfg(test)]
    pub fn new(
        config: Arc<ConfigFile>,
        requests: Arc<ToolbarRequests>,
        notify: Notifier,
        ops: Box<dyn ActionOps>,
        stats: Arc<ActionStats>,
    ) -> Self {
        Self::with_config_cell(ConfigCell::new(config), requests, notify, ops, stats)
    }

    /// Same as [`ActionSink::new`] but shares a hot-swappable snapshot, so a
    /// saved shortcut/rule applies to the next delivery without a restart.
    pub fn with_config_cell(
        config: ConfigCell,
        requests: Arc<ToolbarRequests>,
        notify: Notifier,
        ops: Box<dyn ActionOps>,
        stats: Arc<ActionStats>,
    ) -> Self {
        Self {
            config,
            support: Box::new(StaticSupport::default()),
            requests,
            notify,
            ops,
            stats,
            ai: None,
            scripts: None,
            history: None,
        }
    }

    /// Attach the process-owned AI engine so quiet prompt rules can start
    /// sessions directly from the worker thread.
    pub fn with_ai(mut self, ai: Arc<AiEngine>) -> Self {
        self.ai = Some(ai);
        self
    }

    /// Use the native matcher support (Lingua + heuristic programming language
    /// detection + JS predicates via the external runtime).
    pub fn with_support(mut self, support: Box<dyn MatcherSupport + Send>) -> Self {
        self.support = support;
        self
    }

    /// Attach the on-demand script runner for `script-*` quiet actions.
    pub fn with_scripts(mut self, scripts: Arc<ScriptRunner>) -> Self {
        self.scripts = Some(scripts);
        self
    }

    /// Attach the process-owned history store for rules with `history: true`.
    pub fn with_history(mut self, history: Arc<HistoryHandle>) -> Self {
        self.history = Some(history);
        self
    }
}

impl DeliverySink for ActionSink {
    fn deliver(&mut self, result: DeliveredSelection) {
        let app_id = result.source_app.clone().unwrap_or_default();
        // One snapshot per delivery: a save that lands mid-delivery never
        // mixes old and new rules.
        let config = self.config.load();
        let extra = (config.settings.editor_jump_toolbar_auto_add && !result.is_ocr())
            .then(|| crate::editor_jump::entry(&config, &result.shortcut, &result.text))
            .flatten();
        match plan_delivery_with_policy(
            &config,
            &result.shortcut,
            &result.text,
            &app_id,
            self.support.as_ref(),
            extra,
            !result.policy.allow_quiet,
        ) {
            DeliveryPlan::Skip(reason) => {
                self.stats.plan_skipped.fetch_add(1, Ordering::Relaxed);
                *self
                    .stats
                    .last_skip
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(reason.code());
                crate::log_event(&format!(
                    "plan skipped shortcut={} reason={}",
                    result.shortcut,
                    reason.code()
                ));
            }
            DeliveryPlan::Quiet { rule, .. } => {
                self.stats.quiet_actions.fetch_add(1, Ordering::Relaxed);
                crate::log_event(&format!(
                    "plan quiet shortcut={} rule={}",
                    result.shortcut, rule.id
                ));
                let services = ActionServices {
                    ai: self.ai.as_ref(),
                    scripts: self.scripts.as_ref(),
                    history: self.history.as_ref(),
                };
                match execute_rule_action_with(
                    &rule,
                    &result.text,
                    &config,
                    self.ops.as_mut(),
                    &services,
                ) {
                    Ok(report) => {
                        self.stats.actions_ok.fetch_add(1, Ordering::Relaxed);
                        if report.replace_text.is_some() && result.policy.write_back {
                            if let Err(code) =
                                crate::platform::paste_into_window(result.source_window)
                            {
                                crate::log_event(&format!("replace output failed code={code}"));
                            }
                        }
                        let label = toolbar_label(&rule);
                        if let Some(pending) = report.pending_prompt {
                            self.requests.publish(ToolbarRequest {
                                generation: result.generation,
                                shortcut: result.shortcut,
                                pending_prompt: Some((label, Arc::from(pending))),
                                result_popup: None,
                                selection: String::new(),
                                bounds: result.bounds,
                                trigger_pos: result.trigger_pos,
                                source_window: result.source_window,
                                source_app: result.source_app,
                                entries: Vec::new(),
                                overflow: Vec::new(),
                                write_back: result.policy.write_back,
                                ocr_session: result.ocr_session,
                            });
                            (self.notify)();
                        } else if let Some(text) = report.popup_text {
                            self.requests.publish(ToolbarRequest {
                                generation: result.generation,
                                shortcut: result.shortcut,
                                pending_prompt: None,
                                result_popup: Some((label, text, result.text.clone())),
                                selection: String::new(),
                                bounds: result.bounds,
                                trigger_pos: result.trigger_pos,
                                source_window: result.source_window,
                                source_app: result.source_app,
                                entries: Vec::new(),
                                overflow: Vec::new(),
                                write_back: result.policy.write_back,
                                ocr_session: result.ocr_session,
                            });
                            (self.notify)();
                        }
                    }
                    Err(err) => {
                        self.stats.actions_failed.fetch_add(1, Ordering::Relaxed);
                        *self
                            .stats
                            .last_error
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(err.code);
                    }
                }
            }
            DeliveryPlan::Toolbar {
                shortcut,
                entries,
                overflow,
            } => {
                crate::log_event(&format!(
                    "plan toolbar shortcut={} entries={} overflow={}",
                    shortcut,
                    entries.len(),
                    overflow.len()
                ));
                self.requests.publish(ToolbarRequest {
                    generation: result.generation,
                    shortcut,
                    pending_prompt: None,
                    result_popup: None,
                    selection: result.text,
                    bounds: result.bounds,
                    trigger_pos: result.trigger_pos,
                    source_window: result.source_window,
                    source_app: result.source_app,
                    entries,
                    overflow,
                    write_back: result.policy.write_back,
                    ocr_session: result.ocr_session,
                });
                self.stats.toolbar_requests.fetch_add(1, Ordering::Relaxed);
                (self.notify)();
            }
        }
    }

    fn fail(&mut self, failure: CaptureFailure) {
        self.stats.capture_failures.fetch_add(1, Ordering::Relaxed);
        crate::log_event(&format!(
            "capture failure shortcut={} code={}",
            failure.shortcut, failure.code
        ));
        *self
            .stats
            .last_capture_failure
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(failure.code);
    }

    /// Reference `handleShortcutEvent` special case: long press shows a toolbar
    /// containing a single `paste` button at the pointer, without a captured
    /// selection and without consulting configured shortcut groups. When silent
    /// paste is enabled, it sends Ctrl+V directly instead of showing the toolbar.
    fn long_press(&mut self, request: LongPressRequest) {
        if self.config.load().settings.long_press_silent_paste {
            crate::log_event("long press silent paste shortcut=LongPress");
            if let Err(err) = self.ops.send_paste() {
                crate::log_event(&format!("long press silent paste failed code={err}"));
            }
            return;
        }
        let rule = Rule {
            shortcut: LONG_PRESS_SHORTCUT.to_string(),
            action: "paste".into(),
            ..Default::default()
        };
        let entry = ToolbarEntry::from_rule(rule);
        crate::log_event("plan toolbar shortcut=LongPress entries=1 overflow=0");
        self.requests.publish(ToolbarRequest {
            generation: request.generation,
            shortcut: LONG_PRESS_SHORTCUT.to_string(),
            pending_prompt: None,
            result_popup: None,
            selection: String::new(),
            bounds: None,
            trigger_pos: request.trigger_pos,
            source_window: request.source_window,
            source_app: request.source_app,
            entries: vec![entry],
            overflow: Vec::new(),
            write_back: true,
            ocr_session: None,
        });
        self.stats.toolbar_requests.fetch_add(1, Ordering::Relaxed);
        (self.notify)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{SelectionBounds, SelectionSource};
    use crate::worker::DeliverySink;
    use rustytext_core::constants::DRAG_SHORTCUT;
    use rustytext_core::gesture::GestureKind;
    use rustytext_core::model::{ExecutionMode, Searcher, Shortcut};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    #[derive(Default)]
    struct MockOps {
        clipboard: String,
        written: Vec<String>,
        opened: Vec<String>,
        opened_with_browser: Vec<(String, String)>,
        fail_clipboard: bool,
        fail_open: bool,
        clipboard_reads: usize,
        pastes: Arc<AtomicUsize>,
        launched: Vec<(String, Option<String>)>,
        activated: Vec<String>,
        activation_error: Option<platform::AppActivationError>,
    }

    impl ActionOps for MockOps {
        fn activate_app(&mut self, target: &str) -> Result<(), platform::AppActivationError> {
            self.activated.push(target.to_owned());
            self.activation_error.map_or(Ok(()), Err)
        }

        fn launch_app(
            &mut self,
            target: &str,
            args: Option<&str>,
            _working_dir: Option<&str>,
        ) -> Result<(), String> {
            self.launched.push((target.to_owned(), args.map(str::to_owned)));
            Ok(())
        }

        fn set_clipboard_text(&mut self, text: &str) -> Result<(), String> {
            if self.fail_clipboard {
                return Err("denied".into());
            }
            self.written.push(text.to_string());
            self.clipboard = text.to_string();
            Ok(())
        }

        fn get_clipboard_text(&mut self) -> String {
            self.clipboard_reads += 1;
            self.clipboard.clone()
        }

        fn send_paste(&mut self) -> Result<(), String> {
            self.pastes.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn open_target(&mut self, target: &str) -> Result<(), String> {
            if self.fail_open {
                return Err("no handler".into());
            }
            self.opened.push(target.to_string());
            Ok(())
        }

        fn open_target_in_browser(&mut self, target: &str, browser: &str) -> Result<(), String> {
            if self.fail_open {
                return Err("no handler".into());
            }
            self.opened_with_browser
                .push((target.to_string(), browser.to_string()));
            Ok(())
        }
    }

    #[test]
    fn app_jump_popup_displays_selection_while_copy_uses_expanded_text() {
        let mut config = ConfigFile::default();
        config.apps.push(rustytext_core::model::AppJump {
            id: "demo".into(),
            target: "example:open".into(),
            args_template: "--query {{selection}}".into(),
            ..Default::default()
        });
        let rule = Rule {
            action: "app-demo".into(),
            ..Default::default()
        };
        let mut ops = MockOps {
            activation_error: Some(platform::AppActivationError::WindowNotFound),
            ..Default::default()
        };
        let run = |ops: &mut MockOps, config: &ConfigFile| {
            execute_rule_action_with(&rule, "原始文本", config, ops, &ActionServices::default())
        };
        let report = run(&mut ops, &config).unwrap();
        assert_eq!(report.popup_text.as_deref(), Some("原始文本"));
        assert_eq!(ops.activated, ["example:open"]);
        assert_eq!(ops.written, ["--query 原始文本"]);
        assert_eq!(ops.launched[0].1.as_deref(), Some("--query 原始文本"));

        config.apps[0].args_template.clear();
        let report = run(&mut ops, &config).unwrap();
        assert_eq!(report.popup_text.as_deref(), Some("原始文本"));
        assert_eq!(ops.written[1], "原始文本");
        assert!(ops.launched[1].1.is_none());

        config.apps[0].output_mode = Some(rustytext_core::model::OutputMode::Popup);
        let report = run(&mut ops, &config).unwrap();
        assert_eq!(report.popup_text.as_deref(), Some("原始文本"));
        assert!(!report.copied);
        assert_eq!(ops.written.len(), 2);

        let silent_rule = Rule {
            clipboard: Some(false),
            ..rule.clone()
        };
        let report = execute_rule_action_with(
            &silent_rule,
            "原始文本",
            &config,
            &mut ops,
            &ActionServices::default(),
        )
        .unwrap();
        assert!(report.popup_text.is_none());
        assert!(!report.copied);
        assert_eq!(ops.written.len(), 2);
    }

    #[test]
    fn app_jump_automatically_reuses_or_launches_even_with_legacy_config() {
        let mut config = ConfigFile::default();
        config.apps.push(
            serde_json::from_value(serde_json::json!({
                "id": "demo",
                "target": "example:open",
                "existingWindowOnly": true,
                "argsTemplate": "--query {{selection}} --input {{clipboard}}"
            }))
            .unwrap(),
        );
        let rule = Rule {
            action: "app-demo".into(),
            ..Default::default()
        };
        let run = |ops: &mut MockOps| {
            execute_rule_action_with(&rule, "原始文本", &config, ops, &ActionServices::default())
        };
        let mut ops = MockOps::default();
        let report = run(&mut ops).unwrap();
        assert_eq!(ops.activated, ["example:open"]);
        assert!(ops.launched.is_empty());
        assert_eq!(ops.clipboard_reads, 0);
        assert_eq!(report.popup_text.as_deref(), Some("原始文本"));
        assert_eq!(ops.written, ["原始文本"]);

        ops.activation_error = Some(platform::AppActivationError::FocusFailed);
        assert_eq!(run(&mut ops).unwrap_err().code, "app_window_focus_failed");
        assert!(ops.launched.is_empty());

        for error in [
            platform::AppActivationError::WindowNotFound,
            platform::AppActivationError::AmbiguousHiddenWindows,
        ] {
            let mut ops = MockOps {
                activation_error: Some(error),
                clipboard: "剪贴板内容".into(),
                ..Default::default()
            };
            let report = run(&mut ops).unwrap();
            assert_eq!(
                ops.launched,
                [("example:open".into(), Some("--query 原始文本 --input 剪贴板内容".into()))],
            );
            assert_eq!(ops.clipboard_reads, 1);
            assert_eq!(report.popup_text.as_deref(), Some("原始文本"));
            assert_eq!(ops.written, ["--query 原始文本 --input 剪贴板内容"]);
        }
    }

    fn base_config(mode: ExecutionMode, rules: Vec<Rule>) -> ConfigFile {
        let mut config = ConfigFile::default();
        config.shortcuts.insert(
            DRAG_SHORTCUT.into(),
            Shortcut {
                mode,
                rules,
                ..Default::default()
            },
        );
        config
    }

    fn rule(action: &str, case: &str) -> Rule {
        Rule {
            id: action.into(),
            shortcut: DRAG_SHORTCUT.into(),
            case: case.into(),
            action: action.into(),
            ..Default::default()
        }
    }

    fn delivery(text: &str) -> DeliveredSelection {
        DeliveredSelection {
            generation: 7,
            kind: Some(GestureKind::Drag),
            shortcut: DRAG_SHORTCUT.to_string(),
            text: text.into(),
            bounds: Some(SelectionBounds {
                left: 10.0,
                top: 20.0,
                right: 110.0,
                bottom: 40.0,
            }),
            trigger_pos: Point::new(110.0, 40.0),
            source: SelectionSource::Uia,
            source_window: Some(99),
            source_app: Some("C:\\Apps\\Note.exe".into()),
            elapsed_ms: 3,
            total_ms: 5,
            policy: DeliveryPolicy::default(),
            ocr_session: None,
        }
    }

    #[test]
    fn toolbar_delivery_publishes_latest_request_and_notifies() {
        let config = Arc::new(base_config(
            ExecutionMode::Toolbar,
            vec![rule("copy", ""), rule("open_urls", "")],
        ));
        let requests = ToolbarRequests::new();
        let stats = Arc::new(ActionStats::default());
        let (tx, rx) = mpsc::channel();
        let notify: Notifier = Arc::new(move || {
            let _ = tx.send(());
        });
        let mut sink = ActionSink::new(
            config,
            Arc::clone(&requests),
            notify,
            Box::new(MockOps::default()),
            Arc::clone(&stats),
        );
        sink.deliver(delivery("see https://a.com/a"));
        rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();

        let req = requests.take().expect("toolbar request published");
        assert_eq!(req.generation, 7);
        assert_eq!(req.shortcut, DRAG_SHORTCUT);
        assert_eq!(req.selection, "see https://a.com/a");
        assert_eq!(req.trigger_pos, Point::new(110.0, 40.0));
        assert_eq!(req.source_window, Some(99));
        let labels: Vec<&str> = req.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, vec!["复制", "打开链接"]);
        assert!(req.overflow.is_empty());
        assert!(requests.take().is_none());
        let snap = stats.snapshot();
        assert_eq!(snap.toolbar_requests, 1);
        assert_eq!(snap.plan_skipped, 0);
    }

    #[test]
    fn long_press_publishes_paste_only_toolbar_without_selection() {
        let config = Arc::new(base_config(ExecutionMode::Toolbar, vec![rule("copy", "")]));
        let requests = ToolbarRequests::new();
        let stats = Arc::new(ActionStats::default());
        let (tx, rx) = mpsc::channel();
        let notify: Notifier = Arc::new(move || {
            let _ = tx.send(());
        });
        let mut sink = ActionSink::new(
            config,
            Arc::clone(&requests),
            notify,
            Box::new(MockOps::default()),
            Arc::clone(&stats),
        );
        sink.long_press(LongPressRequest {
            generation: 11,
            trigger_pos: Point::new(12.0, 34.0),
            source_window: Some(42),
            source_app: Some("C:\\Apps\\Note.exe".into()),
        });
        rx.recv_timeout(std::time::Duration::from_secs(1))
            .expect("toolbar notified");

        let req = requests.take().expect("paste toolbar published");
        assert_eq!(req.generation, 11);
        assert_eq!(req.shortcut, LONG_PRESS_SHORTCUT);
        assert_eq!(req.selection, "");
        assert!(req.bounds.is_none());
        assert_eq!(req.trigger_pos, Point::new(12.0, 34.0));
        assert_eq!(req.source_window, Some(42));
        assert_eq!(req.entries.len(), 1);
        assert_eq!(req.entries[0].rule.action, "paste");
        assert_eq!(req.entries[0].label, "粘贴");
        assert!(req.overflow.is_empty());
        assert!(req.pending_prompt.is_none());
        assert_eq!(stats.snapshot().toolbar_requests, 1);
    }

    #[test]
    fn long_press_silent_paste_sends_paste_without_publishing_toolbar() {
        let mut config = base_config(ExecutionMode::Toolbar, vec![rule("copy", "")]);
        config.settings.long_press_silent_paste = true;
        let requests = ToolbarRequests::new();
        let stats = Arc::new(ActionStats::default());
        let (tx, _rx) = mpsc::channel();
        let notify: Notifier = Arc::new(move || {
            let _ = tx.send(());
        });
        let pastes = Arc::new(AtomicUsize::new(0));
        let ops = MockOps {
            pastes: Arc::clone(&pastes),
            ..Default::default()
        };
        let mut sink = ActionSink::new(
            Arc::new(config),
            Arc::clone(&requests),
            notify,
            Box::new(ops),
            Arc::clone(&stats),
        );
        sink.long_press(LongPressRequest {
            generation: 12,
            trigger_pos: Point::new(12.0, 34.0),
            source_window: Some(42),
            source_app: Some("C:\\Apps\\Note.exe".into()),
        });
        assert_eq!(pastes.load(Ordering::Relaxed), 1);
        assert!(requests.take().is_none());
        assert_eq!(stats.snapshot().toolbar_requests, 0);
    }

    #[test]
    fn paste_action_sends_paste_without_touching_clipboard() {
        let config = base_config(ExecutionMode::Toolbar, Vec::new());
        let mut ops = MockOps::default();
        let services = ActionServices::default();
        let rule = Rule {
            id: "paste".into(),
            shortcut: LONG_PRESS_SHORTCUT.to_string(),
            action: "paste".into(),
            ..Default::default()
        };
        let report = execute_rule_action_with(&rule, "", &config, &mut ops, &services)
            .expect("paste action executes");
        assert!(!report.copied);
        assert!(report.replace_text.is_none());
        assert!(report.popup_text.is_none());
        assert!(ops.written.is_empty(), "paste must not write the clipboard");
        assert_eq!(ops.clipboard_reads, 0);
    }

    #[test]
    fn toolbar_limit_publishes_overflow_entries() {
        let mut config = base_config(
            ExecutionMode::Toolbar,
            vec![rule("copy", ""), rule("open_urls", "")],
        );
        config.settings.toolbar_action_count = 1;
        let config = Arc::new(config);
        let requests = ToolbarRequests::new();
        let stats = Arc::new(ActionStats::default());
        let notify: Notifier = Arc::new(|| {});
        let mut sink = ActionSink::new(
            config,
            Arc::clone(&requests),
            notify,
            Box::new(MockOps::default()),
            Arc::clone(&stats),
        );
        sink.deliver(delivery("see https://a.com/a"));

        let req = requests.take().expect("toolbar request published");
        let visible: Vec<&str> = req.entries.iter().map(|e| e.label.as_str()).collect();
        let hidden: Vec<&str> = req.overflow.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(visible, vec!["复制"]);
        assert_eq!(hidden, vec!["打开链接"]);
    }

    #[test]
    fn quiet_popup_output_publishes_generic_result_popup_request() {
        use rustytext_core::model::OutputMode;
        let mut popup_rule = rule("reverse", "");
        popup_rule.output_mode = Some(OutputMode::Popup);
        let config = Arc::new(base_config(ExecutionMode::Quiet, vec![popup_rule]));
        let requests = ToolbarRequests::new();
        let notified = Arc::new(AtomicUsize::new(0));
        let flag = Arc::clone(&notified);
        let notify: Notifier = Arc::new(move || {
            flag.fetch_add(1, Ordering::Relaxed);
        });
        let mut sink = ActionSink::new(
            Arc::clone(&config),
            Arc::clone(&requests),
            notify,
            Box::new(MockOps::default()),
            Arc::new(ActionStats::default()),
        );
        sink.deliver(delivery("abc"));
        let req = requests.take().expect("popup toolbar request");
        let (title, text, source) = req.result_popup.expect("result popup payload");
        assert!(!title.is_empty());
        assert_eq!(text, "cba");
        assert_eq!(source, "abc");
        assert!(req.pending_prompt.is_none());
        assert!(req.entries.is_empty());
        assert_eq!(req.source_window, Some(99));
        assert_eq!(notified.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn quiet_mode_executes_copy_without_showing_toolbar() {
        let config = Arc::new(base_config(
            ExecutionMode::Quiet,
            vec![rule("copy", ""), rule("open_urls", "url")],
        ));
        let requests = ToolbarRequests::new();
        let stats = Arc::new(ActionStats::default());
        let notified = Arc::new(AtomicUsize::new(0));
        let flag = Arc::clone(&notified);
        let notify: Notifier = Arc::new(move || {
            flag.fetch_add(1, Ordering::Relaxed);
        });
        let mut sink = ActionSink::new(
            Arc::clone(&config),
            Arc::clone(&requests),
            notify,
            Box::new(MockOps::default()),
            Arc::clone(&stats),
        );
        sink.deliver(delivery("https://example.com"));
        assert!(requests.take().is_none());
        assert_eq!(notified.load(Ordering::Relaxed), 0);
        let snap = stats.snapshot();
        assert_eq!(snap.quiet_actions, 1);
        assert_eq!(snap.actions_ok, 1);
        assert_eq!(snap.toolbar_requests, 0);

        // Recorded clipboard write through a direct MockOps run.
        let mut ops = MockOps::default();
        let report = run_rule_action(&rule("copy", ""), "quoted text", &config, &mut ops).unwrap();
        assert_eq!(
            report,
            ActionReport {
                copied: true,
                ..Default::default()
            }
        );
        assert_eq!(ops.written, vec!["quoted text"]);
    }

    #[test]
    fn skipped_deliveries_do_not_publish_or_execute() {
        let config = Arc::new(base_config(
            ExecutionMode::Toolbar,
            vec![rule("copy", "url")],
        ));
        let requests = ToolbarRequests::new();
        let stats = Arc::new(ActionStats::default());
        let notified = Arc::new(AtomicUsize::new(0));
        let flag = Arc::clone(&notified);
        let mut sink = ActionSink::new(
            config,
            Arc::clone(&requests),
            Arc::new(move || {
                flag.fetch_add(1, Ordering::Relaxed);
            }),
            Box::new(MockOps::default()),
            Arc::clone(&stats),
        );
        sink.deliver(delivery("not a url"));
        assert!(requests.take().is_none());
        assert_eq!(notified.load(Ordering::Relaxed), 0);
        let snap = stats.snapshot();
        assert_eq!(snap.plan_skipped, 1);
        assert_eq!(snap.last_skip, Some("no_matching_rule"));
        assert_eq!(snap.toolbar_requests, 0);
        assert_eq!(snap.quiet_actions, 0);
    }

    #[test]
    fn actions_open_urls_and_expand_searchers_with_clipboard_only_when_needed() {
        let mut config = base_config(ExecutionMode::Toolbar, vec![rule("open_urls", "url")]);
        config.searchers.push(Searcher {
            id: "web".into(),
            url: "https://search.example/?q={{selection}}&c={{clipboard}}".into(),
            ..Default::default()
        });
        config.searchers.push(Searcher {
            id: "plain".into(),
            url: "https://plain.example/?q={{selection}}".into(),
            ..Default::default()
        });
        let mut ops = MockOps {
            clipboard: " from clipboard ".into(),
            ..Default::default()
        };
        let report = run_rule_action(
            &rule("open_urls", ""),
            "https://a.com/1 and https://b.com/2",
            &config,
            &mut ops,
        )
        .unwrap();
        assert_eq!(report.opened, 2);
        assert_eq!(ops.opened, vec!["https://a.com/1", "https://b.com/2"]);
        assert_eq!(ops.clipboard_reads, 0);

        ops.opened.clear();
        let report =
            run_rule_action(&rule("searcher-web", ""), "hello world", &config, &mut ops).unwrap();
        assert_eq!(report.opened, 1);
        assert_eq!(
            ops.opened,
            vec!["https://search.example/?q=hello%20world&c=from%20clipboard"]
        );
        assert_eq!(ops.clipboard_reads, 1);

        // Searcher template without {{clipboard}} never reads the clipboard.
        ops.opened.clear();
        run_rule_action(&rule("searcher-plain", ""), "x", &config, &mut ops).unwrap();
        assert_eq!(ops.clipboard_reads, 1);
        assert_eq!(ops.opened, vec!["https://plain.example/?q=x"]);
    }

    #[test]
    fn searcher_browser_is_passed_to_platform_ops() {
        let mut config = base_config(ExecutionMode::Toolbar, vec![rule("open_urls", "")]);
        config.searchers.push(Searcher {
            id: "edge".into(),
            url: "https://example.com/?q={{selection}}\nhttps://example.org/?q={{selection}}"
                .into(),
            browser: Some("msedge".into()),
            ..Default::default()
        });
        config.searchers.push(Searcher {
            id: "default".into(),
            url: "https://plain.example/?q={{selection}}".into(),
            browser: Some("  ".into()),
            ..Default::default()
        });
        let mut ops = MockOps::default();
        let report =
            run_rule_action(&rule("searcher-edge", ""), "hello", &config, &mut ops).unwrap();
        assert_eq!(report.opened, 2);
        assert!(ops.opened.is_empty());
        assert_eq!(
            ops.opened_with_browser,
            vec![
                ("https://example.com/?q=hello".into(), "msedge".into()),
                ("https://example.org/?q=hello".into(), "msedge".into()),
            ]
        );
        // Whitespace-only browser falls back to the system default handler.
        run_rule_action(&rule("searcher-default", ""), "x", &config, &mut ops).unwrap();
        assert_eq!(ops.opened, vec!["https://plain.example/?q=x"]);
        assert_eq!(ops.opened_with_browser.len(), 2);
    }

    #[test]
    fn failures_return_readable_codes_without_selection_text() {
        let config = base_config(ExecutionMode::Toolbar, Vec::new());
        let mut ops = MockOps {
            fail_clipboard: true,
            ..Default::default()
        };
        let err = run_rule_action(&rule("copy", ""), "secret text", &config, &mut ops).unwrap_err();
        assert_eq!(err.code, "clipboard_failed");
        assert!(!err.message.contains("secret text"));

        let mut ops = MockOps {
            fail_open: true,
            ..Default::default()
        };
        let err = run_rule_action(&rule("open_urls", ""), "https://a.com", &config, &mut ops)
            .unwrap_err();
        assert_eq!(err.code, "open_failed");
        assert!(format_action_error(&err).contains("open_failed"));

        let mut ops = MockOps::default();
        let err =
            run_rule_action(&rule("searcher-missing", ""), "x", &config, &mut ops).unwrap_err();
        assert_eq!(err.code, "searcher_not_found");
        let err = run_rule_action(&rule("cut", ""), "x", &config, &mut ops).unwrap_err();
        assert_eq!(err.code, "unsupported_action");
        let err =
            run_rule_action(&rule("open_urls", ""), "no link", &config, &mut ops).unwrap_err();
        assert_eq!(err.code, "nothing_to_open");
    }

    #[test]
    fn quiet_failure_is_counted_and_capture_failure_is_log_safe() {
        let config = Arc::new(base_config(ExecutionMode::Quiet, vec![rule("copy", "")]));
        let requests = ToolbarRequests::new();
        let stats = Arc::new(ActionStats::default());
        let notify: Notifier = Arc::new(|| {});
        let mut sink = ActionSink::new(
            Arc::clone(&config),
            Arc::clone(&requests),
            notify,
            Box::new(MockOps {
                fail_clipboard: true,
                ..Default::default()
            }),
            Arc::clone(&stats),
        );
        sink.deliver(delivery("value"));
        let snap = stats.snapshot();
        assert_eq!(snap.quiet_actions, 1);
        assert_eq!(snap.actions_failed, 1);
        assert_eq!(snap.last_error, Some("clipboard_failed"));
        assert_eq!(snap.actions_ok, 0);

        sink.fail(CaptureFailure {
            generation: 8,
            kind: Some(GestureKind::Drag),
            shortcut: DRAG_SHORTCUT.to_string(),
            code: "no_text_pattern".into(),
            detail: "focused element has no TextPattern".into(),
            source_window: Some(99),
        });
        let snap = stats.snapshot();
        assert_eq!(snap.capture_failures, 1);
        assert_eq!(
            snap.last_capture_failure.as_deref(),
            Some("no_text_pattern")
        );
    }

    fn prompt_config(server: &crate::ai::mock::MockServer) -> ConfigFile {
        let mut config = ConfigFile::default();
        config
            .providers
            .push(rustytext_core::model::CustomProvider {
                name: "mock".into(),
                base_url: server.base_url(),
                api_key: "sk-test-secret".into(),
            });
        config.prompts.push(rustytext_core::model::Prompt {
            id: "p1".into(),
            provider: "mock".into(),
            model: "m1".into(),
            prompt: "Q={{selection}} C={{clipboard}} D={{datetime}}".into(),
            options: rustytext_core::model::ChatOptions {
                system_prompt: Some("SYS {{selection}}".into()),
                ..Default::default()
            },
            ..Default::default()
        });
        config
    }

    fn wait_snapshot(engine: &crate::ai::AiEngine) -> rustytext_core::ai::SessionSnapshot {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Some(snapshot) = engine.recent_snapshots().into_iter().next() {
                if !snapshot.is_busy() {
                    return snapshot;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "AI session did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn prompt_action_renders_templates_and_starts_ai_session() {
        use crate::ai::{mock, AiEngine, EngineConfig};
        let server = mock::MockServer::start(vec![mock::MockResponse::sse(
            "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: [DONE]\n\n",
        )]);
        let config = prompt_config(&server);
        let log_path = std::env::temp_dir().join(format!(
            "rustytext-native-actions-ai-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Arc::new(AiEngine::with_config(
            Arc::new(config.clone()),
            log_path.clone(),
            Arc::new(|| {}),
            EngineConfig {
                retry: rustytext_core::ai::RetryPolicy {
                    max_attempts: 1,
                    base_delay_ms: 1,
                    max_delay_ms: 1,
                },
                ..EngineConfig::default()
            },
        ));
        let mut ops = MockOps {
            clipboard: "CLIP".into(),
            ..Default::default()
        };
        let mut r = rule("prompt-p1", "");
        r.shortcut = DRAG_SHORTCUT.into();
        let report = execute_rule_action(&r, "SEL", &config, &mut ops, Some(&engine)).unwrap();
        assert!(!report.copied);
        assert_eq!(report.opened, 0);
        assert_eq!(
            ops.clipboard_reads, 1,
            "reference reads clipboard for prompts"
        );
        let snapshot = wait_snapshot(&engine);
        assert_eq!(report.ai_session_id, Some(snapshot.id));
        assert_eq!(
            snapshot.status,
            rustytext_core::ai::SessionStatus::Completed
        );
        assert_eq!(snapshot.content, "done");
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let body = requests[0].body_json();
        let system = body["messages"][0]["content"].as_str().unwrap();
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert_eq!(system, "SYS SEL");
        assert!(user.starts_with("Q=SEL C=CLIP D=20"), "user={user}");
        assert_eq!(
            requests[0].header("authorization"),
            Some("Bearer sk-test-secret")
        );
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn bidirectional_prompt_detects_language_and_sends_both_directions() {
        use crate::ai::{mock, AiEngine, EngineConfig};
        let response = || {
            mock::MockResponse::sse(
                "data: {\"choices\":[{\"delta\":{\"content\":\"translated\"}}]}\n\ndata: [DONE]\n\n",
            )
        };
        let server = mock::MockServer::start(vec![response(), response()]);
        let mut config = prompt_config(&server);
        let prompt = &mut config.prompts[0];
        prompt.translation_pair = Some(["zh".into(), "en".into()]);
        prompt.prompt =
            "从 {{sourceLanguage}} 翻译为 {{targetLanguage}}，保留 Markdown。\n\n{{selection}}"
                .into();
        prompt.options.temperature = Some(0.6);
        prompt.options.top_p = Some(0.8);
        prompt.options.max_tokens = Some(512);
        let log_path = std::env::temp_dir().join(format!(
            "rustytext-native-bidirectional-{}.log",
            std::process::id()
        ));
        let engine = Arc::new(AiEngine::with_config(
            Arc::new(config.clone()),
            log_path.clone(),
            Arc::new(|| {}),
            EngineConfig::default(),
        ));
        let mut ops = MockOps::default();
        let r = rule("prompt-p1", "");
        let selections = [
            (
                "这是一段中文，用来验证应用能自动选择翻译方向。",
                "Chinese (zh)",
                "English (en)",
            ),
            (
                "This English sentence verifies the reverse translation direction.",
                "English (en)",
                "Chinese (zh)",
            ),
        ];
        for (index, (selection, source, target)) in selections.into_iter().enumerate() {
            execute_rule_action(&r, selection, &config, &mut ops, Some(&engine)).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                let sessions = engine.recent_snapshots();
                if sessions.len() > index {
                    assert_eq!(
                        sessions[0].status,
                        rustytext_core::ai::SessionStatus::Completed
                    );
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "translation did not finish"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let requests = server.requests();
            assert_eq!(requests.len(), index + 1);
            let body = requests[index].body_json();
            let system = body["messages"][0]["content"].as_str().unwrap();
            assert!(
                system.contains(&format!("from {source} into {target}")),
                "{system}"
            );
            assert!(system.contains(&format!("从 {source} 翻译为 {target}，保留 Markdown。")));
            assert!(!system.contains(selection));
            assert_eq!(body["messages"][1]["content"], selection);
            assert_eq!(body["max_tokens"], 512);
            assert_eq!(body["temperature"], 0.6);
            assert_eq!(body["top_p"], 0.8);
        }
        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn quiet_prompt_delivery_uses_attached_ai_engine_and_missing_cases_are_stable() {
        use crate::ai::{mock, AiEngine, EngineConfig};
        let server = mock::MockServer::start(vec![mock::MockResponse::sse(
            "data: {\"choices\":[{\"delta\":{\"content\":\"quiet-ok\"}}]}\n\ndata: [DONE]\n\n",
        )]);
        let config = Arc::new(prompt_config(&server));
        let log_path = std::env::temp_dir().join(format!(
            "rustytext-native-actions-ai-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Arc::new(AiEngine::with_config(
            Arc::clone(&config),
            log_path.clone(),
            Arc::new(|| {}),
            EngineConfig {
                retry: rustytext_core::ai::RetryPolicy {
                    max_attempts: 1,
                    base_delay_ms: 1,
                    max_delay_ms: 1,
                },
                ..EngineConfig::default()
            },
        ));

        // Without an attached engine the action fails with a stable code.
        let mut ops = MockOps::default();
        let err =
            execute_rule_action(&rule("prompt-p1", ""), "x", &config, &mut ops, None).unwrap_err();
        assert_eq!(err.code, "ai_unavailable");
        let err = execute_rule_action(
            &rule("prompt-missing", ""),
            "x",
            &config,
            &mut ops,
            Some(&engine),
        )
        .unwrap_err();
        assert_eq!(err.code, "prompt_not_found");

        let stats = Arc::new(ActionStats::default());
        // Quiet mode picks the first rule; the prompt rule starts a session.
        let mut config_quiet = (*config).clone();
        config_quiet.shortcuts.insert(
            DRAG_SHORTCUT.into(),
            Shortcut {
                mode: ExecutionMode::Quiet,
                rules: vec![rule("prompt-p1", "")],
                ..Default::default()
            },
        );
        let mut quiet_sink = ActionSink::new(
            Arc::new(config_quiet),
            ToolbarRequests::new(),
            Arc::new(|| {}),
            Box::new(MockOps::default()),
            Arc::clone(&stats),
        )
        .with_ai(Arc::clone(&engine));
        quiet_sink.deliver(delivery("quiet selection"));
        let snapshot = wait_snapshot(&engine);
        assert_eq!(
            snapshot.status,
            rustytext_core::ai::SessionStatus::Completed
        );
        assert_eq!(snapshot.content, "quiet-ok");
        let action_snap = stats.snapshot();
        assert_eq!(action_snap.quiet_actions, 1);
        assert_eq!(action_snap.actions_ok, 1);
        assert_eq!(engine.stats().started, 1);

        engine.shutdown();
        let _ = std::fs::remove_file(log_path);
    }

    #[test]
    fn quiet_question_delivery_waits_for_an_explicit_question() {
        use crate::ai::{mock, AiEngine};
        let server = mock::MockServer::start(vec![mock::MockResponse::sse(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Answer\"}}]}\n\ndata: [DONE]\n\n",
        )]);
        let mut config = prompt_config(&server);
        config.prompts[0].question_mode = true;
        config.prompts[0].prompt = "Use the provided context.".into();
        config.shortcuts.insert(
            DRAG_SHORTCUT.into(),
            Shortcut {
                mode: ExecutionMode::Quiet,
                rules: vec![rule("prompt-p1", "")],
                ..Default::default()
            },
        );
        let config = Arc::new(config);
        let log = std::env::temp_dir().join(format!(
            "rustytext-quiet-question-{}.log",
            std::process::id()
        ));
        let engine = Arc::new(AiEngine::new(
            Arc::clone(&config),
            log.clone(),
            Arc::new(|| {}),
        ));
        let requests = ToolbarRequests::new();
        let mut sink = ActionSink::new(
            config,
            Arc::clone(&requests),
            Arc::new(|| {}),
            Box::new(MockOps::default()),
            Arc::new(ActionStats::default()),
        )
        .with_ai(Arc::clone(&engine));

        sink.deliver(delivery("Selected source"));
        let (_, draft) = requests.take().unwrap().pending_prompt.unwrap();
        assert!(draft.is_question());
        assert_eq!(draft.source(), "Selected source");
        assert!(draft.send_question("   ", &engine, None).is_err());
        assert_eq!(engine.stats().started, 0);
        assert!(server.requests().is_empty());

        let id = draft
            .send_question("  What does it mean?  ", &engine, None)
            .unwrap();
        let answer = wait_snapshot(&engine);
        assert_eq!(answer.id, id);
        assert_eq!(answer.content, "Answer");
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let body = requests[0].body_json();
        assert_eq!(
            body["messages"][1]["content"],
            "Selected source\n\nUse the provided context."
        );
        assert_eq!(
            body["messages"][2],
            serde_json::json!({
                "role": "user", "content": "What does it mean?"
            })
        );
        engine.shutdown();
        let _ = std::fs::remove_file(log);
    }

    fn temp_history(tag: &str, cap: i64) -> (std::path::PathBuf, Arc<HistoryHandle>) {
        let dir = std::env::temp_dir().join(format!(
            "rustytext-native-actions-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.json");
        let log = dir.join("native.log");
        let handle = Arc::new(HistoryHandle::load(path, cap, log));
        (dir, handle)
    }

    #[test]
    fn script_action_runs_external_runtime_and_records_history() {
        use rustytext_core::model::{ActionType, Script, ScriptLang};
        let (dir, history) = temp_history("script", 5);
        let mut config = ConfigFile::default();
        config.scripts.push(Script {
            id: "s1".into(),
            lang: Some(ScriptLang::Javascript),
            script: "function process(data) { return data.selection.toUpperCase() + '|' + data.clipboard; }"
                .into(),
            ..Default::default()
        });
        let scripts = Arc::new(crate::script::ScriptRunner::new());
        let services = ActionServices {
            ai: None,
            scripts: Some(&scripts),
            history: Some(&history),
        };
        let mut ops = MockOps {
            clipboard: "CLIP".into(),
            ..Default::default()
        };
        let mut r = rule("script-s1", "");
        r.clipboard = Some(true);
        r.history = Some(true);
        r.shortcut = DRAG_SHORTCUT.into();
        let result = execute_rule_action_with(&r, "hello", &config, &mut ops, &services);
        match result {
            Ok(report) => {
                assert!(report.copied);
                assert_eq!(ops.written.last().map(String::as_str), Some("HELLO|CLIP"));
                let entries = history.entries();
                assert_eq!(entries.len(), 1);
                let entry = &entries[0];
                assert_eq!(entry.action_type, Some(ActionType::Script));
                assert_eq!(entry.action_label.as_deref(), Some("s1"));
                assert_eq!(entry.script_lang, Some(ScriptLang::Javascript));
                assert_eq!(entry.result.as_deref(), Some("HELLO|CLIP"));
                assert_eq!(entry.selection, "hello");
                assert_eq!(entry.clipboard, "CLIP");
                assert_eq!(scripts.stats().runs, 1);
                assert_eq!(scripts.stats().succeeded, 1);
                let log = std::fs::read_to_string(dir.join("native.log")).unwrap_or_default();
                assert!(!log.contains("HELLO"), "log leaked result: {log}");
                assert!(!log.contains("hello"), "log leaked selection: {log}");
            }
            Err(err) => {
                // Environment without Node.js/Deno: missing runtime is reported
                // explicitly and nothing is recorded.
                assert_eq!(err.code, "script_runtime_missing", "{err:?}");
                assert!(history.entries().is_empty());
                assert_eq!(scripts.stats().missing_runtime, 1);
            }
        }

        // Missing script / unsupported language / no runner are stable errors.
        let mut ops = MockOps::default();
        let err = execute_rule_action_with(
            &rule("script-missing", ""),
            "x",
            &config,
            &mut ops,
            &services,
        )
        .unwrap_err();
        assert_eq!(err.code, "script_not_found");
        let mut no_lang = ConfigFile::default();
        no_lang.scripts.push(Script {
            id: "bad".into(),
            lang: None,
            script: "x".into(),
            ..Default::default()
        });
        let err =
            execute_rule_action_with(&rule("script-bad", ""), "x", &no_lang, &mut ops, &services)
                .unwrap_err();
        assert_eq!(err.code, "script_unsupported_language");
        let no_runner = ActionServices {
            ai: None,
            scripts: None,
            history: None,
        };
        let err =
            execute_rule_action_with(&rule("script-s1", ""), "x", &config, &mut ops, &no_runner)
                .unwrap_err();
        assert_eq!(err.code, "script_unavailable");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn script_action_output_modes_map_to_reference_policy() {
        use rustytext_core::model::{OutputMode, Script, ScriptLang};
        let mut config = ConfigFile::default();
        config.scripts.push(Script {
            id: "s1".into(),
            lang: Some(ScriptLang::Javascript),
            script: "function process(data) { return 'out'; }".into(),
            ..Default::default()
        });
        let scripts = Arc::new(crate::script::ScriptRunner::new());
        let services = ActionServices {
            ai: None,
            scripts: Some(&scripts),
            history: None,
        };
        let mut ops = MockOps::default();
        // Probe runtime availability; an unset output follows the action
        // default (copy) instead of silently dropping the result.
        let base = rule("script-s1", "");
        let probe = execute_rule_action_with(&base, "x", &config, &mut ops, &services);
        if let Err(err) = &probe {
            assert_eq!(err.code, "script_runtime_missing", "{err:?}");
            return;
        }
        let report = probe.unwrap();
        assert!(report.copied);
        assert_eq!(ops.written.last().map(String::as_str), Some("out"));

        let mut preview = base.clone();
        preview.preview = Some(true);
        assert_eq!(
            execute_rule_action_with(&preview, "x", &config, &mut ops, &services)
                .unwrap_err()
                .code,
            "preview_not_supported"
        );
        let mut replace = base.clone();
        replace.output_mode = Some(OutputMode::Replace);
        let report = execute_rule_action_with(&replace, "x", &config, &mut ops, &services).unwrap();
        assert_eq!(report.replace_text.as_deref(), Some("out"));
        assert_eq!(ops.written.last().map(String::as_str), Some("out"));
        let mut popup = base.clone();
        popup.output_mode = Some(OutputMode::Popup);
        let before_writes = ops.written.len();
        let report = execute_rule_action_with(&popup, "x", &config, &mut ops, &services).unwrap();
        assert_eq!(report.popup_text.as_deref(), Some("out"));
        assert!(report.replace_text.is_none());
        assert!(!report.copied);
        assert_eq!(ops.written.len(), before_writes);

        let mut popup_copy = popup.clone();
        popup_copy.clipboard = Some(true);
        let report =
            execute_rule_action_with(&popup_copy, "x", &config, &mut ops, &services).unwrap();
        assert_eq!(report.popup_text.as_deref(), Some("out"));
        assert!(report.copied);
        assert_eq!(ops.written.last().map(String::as_str), Some("out"));
        let mut with_clip = base.clone();
        with_clip.clipboard = Some(true);
        let report =
            execute_rule_action_with(&with_clip, "x", &config, &mut ops, &services).unwrap();
        assert!(report.copied);
        assert_eq!(ops.written.last().map(String::as_str), Some("out"));

        // Script-level default output applies when the rule follows the action.
        let mut script_popup_cfg = config.clone();
        script_popup_cfg.scripts[0].output_mode = Some(OutputMode::Popup);
        let report =
            execute_rule_action_with(&base, "x", &script_popup_cfg, &mut ops, &services).unwrap();
        assert_eq!(report.popup_text.as_deref(), Some("out"));
        assert!(report.replace_text.is_none());
        assert!(!report.copied);
    }

    #[test]
    fn builtin_default_output_follows_action_and_supports_replace() {
        use rustytext_core::model::OutputMode;
        let config = base_config(ExecutionMode::Toolbar, Vec::new());
        let mut ops = MockOps::default();
        let services = ActionServices::default();

        // Unset output: a built-in text processor replaces the selection by default.
        let report =
            execute_rule_action_with(&rule("reverse", ""), "abc", &config, &mut ops, &services)
                .unwrap();
        assert!(report.copied);
        assert_eq!(report.replace_text.as_deref(), Some("cba"));
        assert_eq!(ops.written.last().map(String::as_str), Some("cba"));

        // Explicit copy overrides the action default.
        let mut copy = rule("reverse", "");
        copy.clipboard = Some(true);
        let report = execute_rule_action_with(&copy, "abc", &config, &mut ops, &services).unwrap();
        assert!(report.copied);
        assert!(report.replace_text.is_none());
        assert_eq!(ops.written.last().map(String::as_str), Some("cba"));

        // Direct replace writes the result to the clipboard and asks the
        // presenter to paste it over the selection.
        let mut replace = rule("reverse", "");
        replace.output_mode = Some(OutputMode::Replace);
        let report =
            execute_rule_action_with(&replace, "abc", &config, &mut ops, &services).unwrap();
        assert!(report.copied);
        assert_eq!(report.replace_text.as_deref(), Some("cba"));
        assert_eq!(ops.written.last().map(String::as_str), Some("cba"));

        // Explicit "no output" stays silent without an error.
        let mut silent = rule("reverse", "");
        silent.clipboard = Some(false);
        let report =
            execute_rule_action_with(&silent, "abc", &config, &mut ops, &services).unwrap();
        assert!(!report.copied);
        assert!(report.replace_text.is_none());
        assert!(report.popup_text.is_none());
    }

    #[test]
    fn latex_to_omml_defaults_to_result_popup_and_optional_copy() {
        let config = base_config(ExecutionMode::Toolbar, Vec::new());
        let mut ops = MockOps::default();
        let report = run_rule_action(
            &rule("latex_to_omml", ""),
            r"$\frac{a}{b}$",
            &config,
            &mut ops,
        )
        .unwrap();
        assert!(!report.copied);
        assert!(ops.written.is_empty());
        let text = report.popup_text.expect("popup text");
        assert!(text.starts_with("<m:oMath"), "{text}");
        assert!(text.contains("<m:f><m:num>"), "{text}");

        let mut popup_copy = rule("latex_to_omml", "");
        popup_copy.output_mode = Some(rustytext_core::model::OutputMode::Popup);
        popup_copy.clipboard = Some(true);
        let report = run_rule_action(&popup_copy, r"$\frac{a}{b}$", &config, &mut ops).unwrap();
        assert!(report.copied);
        assert_eq!(ops.written.len(), 1);
        assert_eq!(report.popup_text.as_ref(), ops.written.first());
    }

    #[test]
    fn builtin_and_searcher_actions_record_history_only_when_enabled() {
        use rustytext_core::model::ActionType;
        let (dir, history) = temp_history("builtin", 5);
        let services = ActionServices {
            ai: None,
            scripts: None,
            history: Some(&history),
        };
        let mut config = base_config(ExecutionMode::Quiet, vec![]);
        config.searchers.push(Searcher {
            id: "go".into(),
            url: "https://s.example/?q={{selection}}".into(),
            ..Default::default()
        });
        let mut ops = MockOps {
            clipboard: "pre-clip".into(),
            ..Default::default()
        };

        // Built-in processor with output to clipboard + history enabled.
        let mut trim = rule("trim", "");
        trim.clipboard = Some(true);
        trim.history = Some(true);
        let report =
            execute_rule_action_with(&trim, "  hi  ", &config, &mut ops, &services).unwrap();
        assert!(report.copied);
        assert_eq!(ops.written.last().map(String::as_str), Some("hi"));
        let entries = history.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].action_type, Some(ActionType::Builtin));
        assert_eq!(entries[0].action_label.as_deref(), Some("去除首尾空白"));
        assert_eq!(entries[0].result.as_deref(), Some("hi"));
        assert_eq!(entries[0].clipboard, "pre-clip");
        assert_eq!(entries[0].selection, "  hi  ");

        // History disabled: no new record.
        let mut no_hist = trim.clone();
        no_hist.history = Some(false);
        execute_rule_action_with(&no_hist, "  yo  ", &config, &mut ops, &services).unwrap();
        assert_eq!(history.entries().len(), 1);

        // Searcher with history records the opened URLs as result.
        let mut search = rule("searcher-go", "");
        search.history = Some(true);
        let report =
            execute_rule_action_with(&search, "hello world", &config, &mut ops, &services).unwrap();
        assert_eq!(report.opened, 1);
        let entries = history.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].action_type, Some(ActionType::Searcher));
        assert_eq!(entries[0].action_label.as_deref(), Some("go"));
        assert_eq!(
            entries[0].result.as_deref(),
            Some("https://s.example/?q=hello%20world")
        );

        // History cap applied through the handle.
        history.set_limit(1);
        assert_eq!(history.entries().len(), 1);
        assert_eq!(history.entries()[0].action_type, Some(ActionType::Searcher));
        let log = std::fs::read_to_string(dir.join("native.log")).unwrap_or_default();
        assert!(!log.contains("hello world"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompt_action_with_history_records_rendered_entry() {
        use crate::ai::{mock, AiEngine, EngineConfig};
        use rustytext_core::model::ActionType;
        let server = mock::MockServer::start(vec![mock::MockResponse::sse(
            "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: [DONE]\n\n",
        )]);
        let config = Arc::new(prompt_config(&server));
        let dir = std::env::temp_dir().join(format!(
            "rustytext-native-actions-prompt-hist-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let history = Arc::new(HistoryHandle::load(
            dir.join("history.json"),
            5,
            dir.join("native.log"),
        ));
        let engine = Arc::new(AiEngine::with_config(
            Arc::clone(&config),
            dir.join("ai.log"),
            Arc::new(|| {}),
            EngineConfig {
                retry: rustytext_core::ai::RetryPolicy {
                    max_attempts: 1,
                    base_delay_ms: 1,
                    max_delay_ms: 1,
                },
                ..EngineConfig::default()
            },
        ));
        let services = ActionServices {
            ai: Some(&engine),
            scripts: None,
            history: Some(&history),
        };
        let mut ops = MockOps {
            clipboard: "CLIP".into(),
            ..Default::default()
        };
        let mut r = rule("prompt-p1", "");
        r.shortcut = DRAG_SHORTCUT.into();
        r.history = Some(true);
        execute_rule_action_with(&r, "SEL", &config, &mut ops, &services).unwrap();
        let snapshot = wait_snapshot(&engine);
        assert_eq!(
            snapshot.status,
            rustytext_core::ai::SessionStatus::Completed
        );
        let entries = history.entries();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.action_type, Some(ActionType::Prompt));
        assert_eq!(entry.action_label.as_deref(), Some("p1"));
        assert_eq!(entry.provider.as_deref(), Some("mock"));
        assert_eq!(entry.model.as_deref(), Some("m1"));
        let result = entry.result.as_deref().unwrap();
        assert!(result.starts_with("Q=SEL C=CLIP D=20"), "result={result}");
        assert_eq!(entry.system_prompt.as_deref(), Some("SYS SEL"));
        assert_eq!(entry.shortcut, DRAG_SHORTCUT);
        engine.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn action_sink_uses_injected_matcher_support_for_delivery() {
        use rustytext_core::matcher::StaticSupport;
        let mut config = ConfigFile::default();
        config.shortcuts.insert(
            DRAG_SHORTCUT.into(),
            Shortcut {
                mode: ExecutionMode::Quiet,
                rules: vec![rule("trim", "en")],
                ..Default::default()
            },
        );
        let mut trim = rule("trim", "en");
        trim.clipboard = Some(true);
        config.shortcuts.get_mut(DRAG_SHORTCUT).unwrap().rules[0] = trim;
        let stats = Arc::new(ActionStats::default());
        let mut sink = ActionSink::new(
            Arc::new(config),
            ToolbarRequests::new(),
            Arc::new(|| {}),
            Box::new(MockOps::default()),
            Arc::clone(&stats),
        )
        .with_support(Box::new(StaticSupport {
            natural_language: Some("en".into()),
            ..Default::default()
        }));
        sink.deliver(delivery("hello"));
        let snap = stats.snapshot();
        assert_eq!(snap.quiet_actions, 1);
        assert_eq!(snap.actions_ok, 1);
        assert_eq!(snap.plan_skipped, 0);
    }
}
