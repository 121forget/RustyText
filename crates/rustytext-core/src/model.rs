// SPDX-License-Identifier: GPL-3.0-or-later
// Portions originate from TextGO (Xylitol and contributors).
// Adapted for RustyText in December 2026. See the repository's NOTICE.md.

//! Data model ported from `src/lib/types.d.ts` (commit 91d940e).
//!
//! Unknown fields are kept in `extra` so that reading and re-writing configuration
//! never silently drops data owned by a newer version.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_empty_map(m: &Map<String, Value>) -> bool {
    m.is_empty()
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionMode {
    #[default]
    Toolbar,
    Quiet,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OutputMode {
    Replace,
    Popup,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ToolbarPosition {
    Top,
    TopRight,
    Right,
    Bottom,
    #[default]
    BottomRight,
}

/// Legacy toolbar size presets from the reference `toolbarSize` setting.
/// Kept for configuration compatibility; the live size is driven by
/// [`Settings::toolbar_scale`], which allows continuous adjustments.

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "lowercase")]
pub enum ToolbarSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl ToolbarSize {
    /// Multiplier applied to toolbar logical dimensions.
    pub fn scale_factor(self) -> f64 {
        match self {
            Self::Small => 0.875,
            Self::Medium => 1.0,
            Self::Large => 1.125,
        }
    }
}

/// Toolbar appearance animation mirroring the reference `toolbarAnimation`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "lowercase")]
pub enum ToolbarAnimation {
    #[default]
    Fly,
    Fade,
    Scale,
    None,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DisplayMode {
    Icon,
    Label,
    Both,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ActionType {
    Builtin,
    Script,
    Prompt,
    Searcher,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScriptLang {
    Javascript,
    Python,
    Shell,
    Powershell,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub shortcut: String,
    /// Bound text type: `""` (skip), builtin case, natural/programming language,
    /// or a prefixed id (`model-`, `regexp-`, `predicate-`).
    #[serde(default)]
    pub case: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_label: Option<String>,
    #[serde(default)]
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    /// Optional vector icon id for the toolbar button. When absent, the icon
    /// is derived from the bound action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_mode: Option<DisplayMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_mode: Option<OutputMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard: Option<bool>,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

/// One action inside an [`ActionGroup`]. Output settings belong to the item
/// itself; the group and the rule pointing to it carry no output semantics.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct GroupAction {
    #[serde(default)]
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_mode: Option<OutputMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<bool>,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

/// A user-defined secondary toolbar page, analogous to the built-in "more"
/// overflow menu. Referenced by a rule via `group-<id>`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ActionGroup {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub actions: Vec<GroupAction>,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Shortcut {
    #[serde(default)]
    pub mode: ExecutionMode,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collapsed: Option<bool>,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChatOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_params: Option<Map<String, Value>>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct TranslationPrompt {
    #[serde(default)]
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub target_language: String,
}

fn deserialize_target_language<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    // Older configs may explicitly store an empty target to disable translation.
    // In the editor, Some("") instead marks an unfinished single-target draft.
    Ok(Option::<String>::deserialize(deserializer)?.filter(|code| !code.trim().is_empty()))
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Prompt {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(
        default,
        deserialize_with = "deserialize_target_language",
        skip_serializing_if = "Option::is_none"
    )]
    pub target_language: Option<String>,
    /// Two natural-language codes for automatic bidirectional translation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation_pair: Option<[String; 2]>,
    /// Open the composer and wait for a question before starting an AI request.
    #[serde(default, skip_serializing_if = "is_false")]
    pub question_mode: bool,
    /// Wait for the user to choose a one-way translation target in the popup.
    #[serde(default, skip_serializing_if = "is_false")]
    pub choose_translation_target: bool,
    #[serde(flatten)]
    pub options: ChatOptions,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Searcher {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
    #[serde(default)]
    pub url: String,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Script {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub lang: Option<ScriptLang>,
    #[serde(default)]
    pub script: String,
    /// Script-level default output when a rule uses "follow action"
    /// (`outputMode` + `clipboard` mirror `Rule`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_mode: Option<OutputMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard: Option<bool>,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppJump {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub args_template: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_mode: Option<OutputMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard: Option<bool>,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Regexp {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flags: Option<String>,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub sample: String,
    /// Confidence threshold in 0..1 (number in types.d.ts).
    #[serde(default)]
    pub threshold: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_trained: Option<bool>,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Predicate {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub script: String,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

/// Input passed to a JavaScript predicate `matches(data)`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PredicateData {
    /// Selected text, without trimming.
    pub selection: String,
    /// Source application identifier, empty when unavailable.
    pub app_id: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub shortcut: String,
    #[serde(default)]
    pub datetime: String,
    #[serde(default)]
    pub clipboard: String,
    #[serde(default)]
    pub selection: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_type: Option<ActionType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_on_popup: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_lang: Option<ScriptLang>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<TranslationPrompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_params: Option<Map<String, Value>>,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct WindowPlacement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_size: Option<WindowSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_position: Option<WindowPoint>,
    #[serde(default)]
    pub window_position: WindowPoint,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct WindowSize {
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct WindowPoint {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

/// User-defined OpenAI-compatible provider (reference `CustomLLMProvider`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct CustomProvider {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ThinkingMode {
    #[default]
    Default,
    Enabled,
    Disabled,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ThinkingEffort {
    Low,
    #[default]
    Medium,
    High,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceThinking {
    pub mode: ThinkingMode,
    pub effort: ThinkingEffort,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFile {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub shortcuts: BTreeMap<String, Shortcut>,
    #[serde(default)]
    pub prompts: Vec<Prompt>,
    #[serde(default)]
    pub searchers: Vec<Searcher>,
    #[serde(default)]
    pub scripts: Vec<Script>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<AppJump>,
    #[serde(default)]
    pub regexps: Vec<Regexp>,
    #[serde(default)]
    pub predicates: Vec<Predicate>,
    #[serde(default)]
    pub models: Vec<Model>,
    /// Provider credentials/hosts (reference persisted store keys). Kept in
    /// the dedicated config file; exports redact them unless explicitly asked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<CustomProvider>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub service_thinking: BTreeMap<String, ServiceThinking>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub openrouter_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub openai_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub anthropic_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gemini_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub xai_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub deepseek_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ollama_host: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lmstudio_host: String,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub action_groups: Vec<ActionGroup>,
    #[serde(default, flatten, skip_serializing_if = "is_empty_map")]
    pub extra: Map<String, Value>,
}

/// Application appearance preference, independent of the current OS colors.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AppearanceMode {
    #[default]
    System,
    Light,
    Dark,
}

impl AppearanceMode {
    pub fn is_dark(self, system_is_dark: bool) -> bool {
        match self {
            Self::System => system_is_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(default)]
    pub appearance_mode: AppearanceMode,
    /// Optional user-supplied `.ico` file used for the tray/application icon.
    /// Empty means the icon embedded in the executable is used.
    #[serde(default)]
    pub app_icon_path: String,
    #[serde(default)]
    pub use_unified_corner_radius: bool,
    #[serde(default = "default_unified_corner_radius")]
    pub unified_corner_radius: i64,
    #[serde(default = "default_settings_corner_radius")]
    pub settings_corner_radius: i64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub auto_start: bool,
    /// Whether the application registers an icon in the Windows notification area.
    #[serde(default = "default_true")]
    pub show_in_system_tray: bool,
    #[serde(default = "default_true")]
    pub force_get_selection: bool,
    /// Reference `longPress` (disabled by default).
    #[serde(default)]
    pub long_press: bool,
    /// Reference `longPressDuration` in milliseconds (500..=2000 in the UI).
    #[serde(default = "default_long_press_duration")]
    pub long_press_duration: i64,
    /// When enabled, a long press pastes directly via Ctrl+V without showing
    /// the paste toolbar.
    #[serde(default)]
    pub long_press_silent_paste: bool,
    /// Reference `iBeamCursor`: require an I-beam cursor for mouse gestures.
    #[serde(default = "default_true")]
    pub i_beam_cursor: bool,
    /// T15: pause selection while a fullscreen window owns the foreground.
    /// Turning this off restores capture immediately even during fullscreen.
    #[serde(default = "default_true")]
    pub fullscreen_power_saving: bool,
    #[serde(default)]
    pub blacklist: Vec<String>,
    #[serde(default = "default_action_count")]
    pub toolbar_action_count: i64,
    #[serde(default)]
    pub toolbar_size: ToolbarSize,
    /// Continuous toolbar scale in percent (60..=200). This is the value the
    /// UI slider edits and the one used for rendering.
    #[serde(default = "default_toolbar_scale", rename = "toolbarScale")]
    pub toolbar_scale: i64,
    #[serde(default)]
    pub toolbar_position_offset_x: i64,
    #[serde(default)]
    pub toolbar_position_offset_y: i64,
    #[serde(default)]
    pub toolbar_position: ToolbarPosition,
    #[serde(default = "default_toolbar_corner_radius")]
    pub toolbar_corner_radius: i64,
    #[serde(default = "default_toolbar_opacity")]
    pub toolbar_opacity: i64,
    #[serde(default)]
    pub toolbar_animation: ToolbarAnimation,
    #[serde(default = "default_toolbar_animation_duration")]
    pub toolbar_animation_duration: i64,
    #[serde(default = "default_true")]
    pub toolbar_hide_on_scroll: bool,
    /// Show text labels on toolbar buttons; when false only the icon is drawn
    /// and the label appears as a hover tooltip.
    #[serde(default = "default_true")]
    pub toolbar_show_text: bool,
    #[serde(default)]
    pub toolbar_auto_hide: bool,
    #[serde(default = "default_auto_hide")]
    pub toolbar_auto_hide_delay: i64,
    #[serde(default = "default_popup_corner_radius")]
    pub popup_corner_radius: i64,
    #[serde(default = "default_popup_opacity")]
    pub popup_opacity: i64,
    #[serde(default = "default_popup_font_size")]
    pub popup_font_size: i64,
    #[serde(default)]
    pub popup_line_wrapping: bool,
    #[serde(default = "default_history_size")]
    pub history_size: i64,
    /// Optional custom script runtime paths (old settings keys `nodePath`,
    /// `denoPath`, `pythonPath`); empty means automatic discovery on demand.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub node_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub deno_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub python_path: String,
    /// Default project directory used to resolve relative and bare source
    /// locations for the "跳到编辑器" action. Empty means ask on demand.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub editor_project_path: String,
    /// Manually selected executable. Retained when automatic selection is on.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub editor_code_path: String,
    /// Older profiles infer the mode from whether they have an executable path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_auto_select: Option<bool>,
    /// Keep the optional editor-jump matcher in the drag toolbar.
    #[serde(default = "default_true")]
    pub editor_jump_toolbar_auto_add: bool,
    /// Global shortcut for the optional screenshot OCR extension. Empty means
    /// no shortcut is registered; the tray entry remains available.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ocr_shortcut: String,
    /// Preferred OCR engine: `winrt` (default) or `rapidocr` when installed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ocr_engine: String,
}

fn default_true() -> bool {
    true
}
fn default_long_press_duration() -> i64 {
    1000
}
fn default_action_count() -> i64 {
    crate::constants::TOOLBAR_ACTION_COUNT_DEFAULT
}
fn default_toolbar_scale() -> i64 {
    crate::constants::TOOLBAR_SCALE_DEFAULT
}
fn default_auto_hide() -> i64 {
    crate::constants::TOOLBAR_AUTO_HIDE_DELAY_DEFAULT
}
fn default_toolbar_corner_radius() -> i64 {
    crate::constants::TOOLBAR_CORNER_RADIUS_DEFAULT
}
fn default_toolbar_opacity() -> i64 {
    crate::constants::TOOLBAR_OPACITY_DEFAULT
}
fn default_toolbar_animation_duration() -> i64 {
    crate::constants::TOOLBAR_ANIMATION_DURATION_DEFAULT
}
fn default_unified_corner_radius() -> i64 {
    crate::constants::UNIFIED_CORNER_RADIUS_DEFAULT
}
fn default_settings_corner_radius() -> i64 {
    crate::constants::SETTINGS_CORNER_RADIUS_DEFAULT
}
fn default_popup_corner_radius() -> i64 {
    crate::constants::POPUP_CORNER_RADIUS_DEFAULT
}
fn default_popup_opacity() -> i64 {
    crate::constants::POPUP_OPACITY_DEFAULT
}
fn default_popup_font_size() -> i64 {
    crate::constants::POPUP_FONT_SIZE_DEFAULT
}
fn default_history_size() -> i64 {
    crate::history::DEFAULT_HISTORY_SIZE
}

impl Settings {
    pub fn automatically_select_editor(&self) -> bool {
        self.editor_auto_select
            .unwrap_or_else(|| self.editor_code_path.trim().is_empty())
    }

    /// Multiplier applied to toolbar logical dimensions. Out-of-range values
    /// are clamped so a corrupted config cannot collapse the toolbar.
    pub fn toolbar_scale_factor(&self) -> f64 {
        use crate::constants::{TOOLBAR_SCALE_MAX, TOOLBAR_SCALE_MIN};
        self.toolbar_scale
            .clamp(TOOLBAR_SCALE_MIN, TOOLBAR_SCALE_MAX) as f64
            / 100.0
    }

    pub fn active_unified_corner_radius(&self) -> Option<i64> {
        use crate::constants::{UNIFIED_CORNER_RADIUS_MAX, UNIFIED_CORNER_RADIUS_MIN};
        self.use_unified_corner_radius.then(|| {
            self.unified_corner_radius
                .clamp(UNIFIED_CORNER_RADIUS_MIN, UNIFIED_CORNER_RADIUS_MAX)
        })
    }

    /// Corner radius used by the settings window's own surfaces.
    pub fn effective_settings_corner_radius(&self) -> i64 {
        self.active_unified_corner_radius()
            .unwrap_or(self.settings_corner_radius)
    }

    pub fn effective_toolbar_corner_radius(&self) -> i64 {
        self.active_unified_corner_radius()
            .unwrap_or(self.toolbar_corner_radius)
    }

    pub fn effective_popup_corner_radius(&self) -> i64 {
        self.active_unified_corner_radius()
            .unwrap_or(self.popup_corner_radius)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            appearance_mode: AppearanceMode::default(),
            app_icon_path: String::new(),
            use_unified_corner_radius: false,
            unified_corner_radius: default_unified_corner_radius(),
            settings_corner_radius: default_settings_corner_radius(),
            enabled: true,
            auto_start: true,
            show_in_system_tray: true,
            force_get_selection: true,
            long_press: false,
            long_press_duration: default_long_press_duration(),
            long_press_silent_paste: false,
            i_beam_cursor: true,
            fullscreen_power_saving: true,
            blacklist: Vec::new(),
            toolbar_action_count: default_action_count(),
            toolbar_size: ToolbarSize::default(),
            toolbar_scale: default_toolbar_scale(),
            toolbar_position_offset_x: 0,
            toolbar_position_offset_y: 0,
            toolbar_position: ToolbarPosition::default(),
            toolbar_corner_radius: default_toolbar_corner_radius(),
            toolbar_opacity: default_toolbar_opacity(),
            toolbar_animation: ToolbarAnimation::default(),
            toolbar_animation_duration: default_toolbar_animation_duration(),
            toolbar_hide_on_scroll: true,
            toolbar_show_text: true,
            toolbar_auto_hide: false,
            toolbar_auto_hide_delay: default_auto_hide(),
            popup_corner_radius: default_popup_corner_radius(),
            popup_opacity: default_popup_opacity(),
            popup_font_size: default_popup_font_size(),
            popup_line_wrapping: false,
            history_size: default_history_size(),
            node_path: String::new(),
            deno_path: String::new(),
            python_path: String::new(),
            editor_project_path: String::new(),
            editor_code_path: String::new(),
            editor_auto_select: None,
            editor_jump_toolbar_auto_add: true,
            ocr_shortcut: String::new(),
            ocr_engine: String::new(),
        }
    }
}

/// Natural language choices with their prompt values (from `NATURAL_CASES`).
pub const NATURAL_CASES: [(&str, &str); 10] = [
    ("en", "English (en)"),
    ("zh", "Chinese (zh)"),
    ("ja", "Japanese (ja)"),
    ("ko", "Korean (ko)"),
    ("ru", "Russian (ru)"),
    ("fr", "French (fr)"),
    ("de", "German (de)"),
    ("es", "Spanish (es)"),
    ("pt", "Portuguese (pt)"),
    ("ar", "Arabic (ar)"),
];
