//! gpui-kit UI layer (T07, T13).
//!
//! GPUI is started **on demand** on the existing Win32 UI thread: the tray and
//! message loop stay owned by `main.rs`, and opening the settings window enters
//! a GPUI loop that returns as soon as the last GPUI window closes. This keeps
//! the background process at plain Win32 memory cost (no resident GPU/render
//! runtime) while using a native gpui-kit view for the settings window.
//!
//! T13 extends the settings window into a full configuration editor:
//! general/toolbar options, shortcuts & rules (enable/disable, add/delete,
//! reorder), prompts, searchers, providers & DPAPI-protected credentials, and
//! import/export with per-item reports. Validation failures never overwrite the
//! saved configuration; persistence goes through `main.rs` (atomic save +
//! encrypted credentials file).

mod icons;
mod palette;
pub(crate) mod settings_model;
mod updates;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{
    Editor, EditorState, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable, Theme, ThemeMode, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use self::icons::AppIcon;
use self::palette::Palette;
use self::updates::{UpdateCheck, RELEASES_URL, REPOSITORY_URL, WEBSITE_URL};

use rustytext_core::ai::{is_builtin_service, resolve_provider, ProviderError, BUILTIN_SERVICES};
use rustytext_core::config::{export_config_json, validate_config, ValidationIssue};
use rustytext_core::constants::{
    POPUP_CORNER_RADIUS_MAX, POPUP_OPACITY_MAX, POPUP_OPACITY_MIN, SEARCHER_BROWSERS,
    SETTINGS_CORNER_RADIUS_MAX, SETTINGS_CORNER_RADIUS_MIN, TOOLBAR_CORNER_RADIUS_MAX,
    TOOLBAR_OPACITY_MAX, TOOLBAR_OPACITY_MIN, TOOLBAR_SCALE_MAX, TOOLBAR_SCALE_MIN,
    UNIFIED_CORNER_RADIUS_MAX, UNIFIED_CORNER_RADIUS_MIN,
};
use rustytext_core::import::{import_detailed, DetailedImportReport, ImportStatus};
use rustytext_core::model::{
    AppearanceMode, ConfigFile, ExecutionMode, Rule, ScriptLang, Settings, ThinkingEffort,
    ThinkingMode, ToolbarAnimation, ToolbarPosition, NATURAL_CASES,
};

use settings_model::{
    action_choices, action_display, add_model, add_predicate, add_prompt, add_provider, add_regexp,
    add_app_jump, add_rule, add_script, add_searcher, add_shortcut, apply_field, case_choices, case_display,
    cycle_mode, cycle_rule_display, cycle_rule_output, cycle_script_lang, field_label, field_specs,
    format_issues, issue_for_field, keyboard_shortcut_from_capture, mouse_shortcut_label,
    move_model, move_predicate, move_prompt, move_provider, move_regexp, move_rule, move_script,
    move_app_jump, move_searcher, prepare_for_save, remove_app_jump, remove_model, remove_predicate, remove_prompt,
    remove_provider, remove_regexp, remove_rule, remove_script, remove_searcher, remove_shortcut,
    rule_flag_label, script_lang_label, toggle_rule_flag, validate_draft, Choice, Tab,
    ACTION_HINTS, CASE_HINTS, MOUSE_SHORTCUTS,
};

/// Snapshot passed from the process-owned state into the settings view.
pub struct SettingsInit {
    pub config: ConfigFile,
    pub open_extensions: bool,
    pub config_path: String,
    pub version: &'static str,
    /// When set, the window closes itself after this delay (smoke/tests only).
    pub auto_close_ms: Option<u32>,
    /// Process-owned history store (entries are read on render, operations
    /// persist immediately).
    pub history: Option<Arc<crate::history::HistoryHandle>>,
}

const CONTACT_QQ_GROUP: &str = "1139667225";
const WINDOW_WIDTH: f32 = 900.0;
const WINDOW_HEIGHT: f32 = 560.0;
/// Left navigation column, mirroring the reference layout (13rem sidebar).
const SIDEBAR_WIDTH: f32 = 200.0;
const CONTENT_CORNER_RADIUS: f32 = 12.0;

fn brand_icon() -> Arc<Image> {
    static ICON: OnceLock<Arc<Image>> = OnceLock::new();
    Arc::clone(ICON.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Ico,
            include_bytes!("../assets/app.ico").to_vec(),
        ))
    }))
}

fn contact_qr_image() -> Arc<Image> {
    static IMAGE: OnceLock<Arc<Image>> = OnceLock::new();
    Arc::clone(IMAGE.get_or_init(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Jpeg,
            include_bytes!("../assets/qq-group-qr.jpg").to_vec(),
        ))
    }))
}

/// Render a built-in tinted vector icon or a user-uploaded image at `size`.
fn icon_source_element(
    source: crate::action_icons::IconSource<'_>,
    size: f32,
    color: u32,
) -> AnyElement {
    use crate::action_icons::{ActionIcon, IconSource};
    match source {
        IconSource::Builtin(icon) => svg()
            .data(icon.bytes())
            .size(px(size))
            .flex_shrink_0()
            .text_color(rgb(color))
            .into_any_element(),
        IconSource::Custom(path) => {
            if std::path::Path::new(path).is_file() {
                img(std::path::PathBuf::from(path))
                    .size(px(size))
                    .flex_shrink_0()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            } else {
                svg()
                    .data(ActionIcon::Info.bytes())
                    .size(px(size))
                    .flex_shrink_0()
                    .text_color(rgb(color))
                    .into_any_element()
            }
        }
    }
}

/// Sidebar sections: recognitions/actions are split into two groups, and all
/// settings pages live under one consolidated "设置" group. The home page is
/// not listed here; it is reached by clicking the app name header.
const NAV_GROUPS: [(&str, &[Tab]); 3] = [
    ("自定义识别", &[Tab::Models, Tab::Regexps, Tab::Predicates]),
    ("自定义动作", &[Tab::Prompts, Tab::Scripts, Tab::Searchers, Tab::Apps]),
    (
        "设置",
        &[Tab::General, Tab::Toolbar, Tab::Extensions, Tab::Services],
    ),
];

struct ImportPreview {
    path: String,
    report: DetailedImportReport,
}

struct Banner {
    error: bool,
    text: String,
}

impl Banner {
    fn ok(text: impl Into<String>) -> Self {
        Self {
            error: false,
            text: text.into(),
        }
    }

    fn err(text: impl Into<String>) -> Self {
        Self {
            error: true,
            text: text.into(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum IconTarget {
    Rule {
        shortcut: String,
        index: usize,
    },
    GroupAction {
        shortcut: String,
        rule_index: usize,
        group_id: String,
        index: usize,
    },
}

impl IconTarget {
    fn shortcut(&self) -> &str {
        match self {
            Self::Rule { shortcut, .. } | Self::GroupAction { shortcut, .. } => shortcut,
        }
    }
}

#[derive(Clone, Copy)]
enum ToggleTarget {
    Enabled,
    AutoStart,
    ShowInSystemTray,
    ForceGetSelection,
    LongPress,
    LongPressSilentPaste,
    IBeamCursor,
    FullscreenSaving,
    ToolbarHideOnScroll,
    ToolbarShowText,
    ToolbarAutoHide,
    PopupLineWrapping,
    UnifiedCornerRadius,
}

struct SettingsView {
    config_path: String,
    version: &'static str,
    update_check: UpdateCheck,
    draft: ConfigFile,
    saved: ConfigFile,
    palette: Palette,
    tab: Tab,
    inputs: HashMap<String, Entity<InputState>>,
    subs: Vec<Subscription>,
    field_errors: BTreeMap<String, String>,
    issues: Vec<ValidationIssue>,
    banner: Option<Banner>,
    export_include_secrets: bool,
    import_preview: Option<ImportPreview>,
    deeplink_import_id: u64,
    service_catalogs: HashMap<String, ModelCatalog>,
    expanded_builtin_services: HashSet<&'static str>,
    expanded_service_options: HashSet<String>,
    catalog_request_id: u64,
    custom_editor: Option<(Tab, usize)>,
    /// Selected row indices per custom definition list, used by export-selected.
    custom_selected: HashMap<Tab, HashSet<usize>>,
    custom_list_scroll: ScrollHandle,
    custom_list_claim: ClaimState,
    /// Open browser dropdown for one web search item (`searcher` tab index).
    searcher_browser_picker: Option<usize>,
    /// Only one browser dropdown is open at a time, so a single handle/claim
    /// pair is enough for its nested scroll area.
    browser_picker_scroll: ScrollHandle,
    browser_picker_claim: ClaimState,
    prompt_picker: Option<PromptPicker>,
    prompt_model_filter: Entity<InputState>,
    prompt_model_page: usize,
    prompt_advanced: bool,
    #[cfg(test)]
    prompt_scroll_probe: Option<ScrollHandle>,
    #[cfg(test)]
    prompt_menu_probe: Option<std::rc::Rc<std::cell::Cell<Option<Point<Pixels>>>>>,
    prompt_editors: HashMap<String, Entity<TextareaState>>,
    /// Source-code editors with line-number gutters for script fields.
    code_editors: HashMap<String, Entity<EditorState>>,
    prompt_sliders: HashMap<String, Entity<SliderState>>,
    history: Option<Arc<crate::history::HistoryHandle>>,
    /// Open inline picker for one rule cell: `(shortcut, rule index, kind)`.
    picker: Option<(String, usize, PickerKind)>,
    /// Rollback info for the rule currently editing an action group.
    group_composer: Option<GroupComposer>,
    /// Last confirmed name per action group, used by the name row's
    /// confirm/cancel buttons to restore a previous name.
    group_saved_names: HashMap<String, String>,
    /// Open inline icon picker for one rule: `(shortcut, rule index)`.
    icon_picker: Option<IconTarget>,
    /// Shortcuts whose recognition and action section is collapsed in this window.
    collapsed_shortcut_rules: HashSet<String>,
    /// Rule rows whose advanced options are expanded: `(shortcut, rule index)`.
    expanded: BTreeMap<(String, usize), bool>,
    /// Collapsed state for each sidebar group, indexed like `NAV_GROUPS`.
    collapsed_groups: Vec<bool>,
    /// Collapsed state for each group in a rule's inline option picker.
    collapsed_picker_groups: BTreeMap<String, bool>,
    /// Focus target for the custom shortcut recorder's capture pad.
    capture_focus: FocusHandle,
    /// Live custom-shortcut recording session, if any.
    capture: Option<ShortcutCapture>,
    /// Open appearance-page dropdown: maximum actions, size, position or animation.
    appearance_picker: Option<AppearancePicker>,
    /// Slider states for appearance settings, keyed by setting id.
    sliders: HashMap<&'static str, Entity<SliderState>>,
    /// Shared list for the blacklist and application jump pickers.
    installed_apps: Option<Vec<crate::installed_apps::InstalledApp>>,
    installed_apps_loading: bool,
    installed_app_open: bool,
    installed_app_filter: Entity<InputState>,
    installed_app_page: usize,
    app_jump_picker_open: bool,
    app_jump_filter: Entity<InputState>,
    app_jump_page: usize,
    extensions_available_open: bool,
    extensions_advanced_open: bool,
    extension_details_open: bool,
    extension_busy: Option<&'static str>,
    extension_catalog: Option<Vec<crate::editor_jump::CatalogEntry>>,
    ocr_catalog: Option<Vec<crate::ocr::CatalogEntry>>,
    ocr_confirm_uninstall: bool,
    rapidocr_catalog: Option<Vec<crate::ocr::rapid_package::CatalogEntry>>,
    rapidocr_confirm_uninstall: bool,
    /// Destination of the active shortcut capture (Home group vs OCR field).
    capture_target: CaptureTarget,
    extension_confirm_uninstall: bool,
    third_party_details: Option<String>,
    third_party_remove: Option<String>,
    extension_status: Option<(String, bool)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptPicker {
    Icon,
    Provider,
    Model,
    ManualModel,
    Language(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptTranslationMode {
    Off,
    OneWay,
    TwoWay,
}

const PROMPT_MODEL_PAGE_SIZE: usize = 6;

fn prompt_model_page<'a>(
    models: &'a [String],
    query: &str,
    requested: usize,
) -> (usize, usize, Vec<&'a str>) {
    let query = query.trim().to_ascii_lowercase();
    let filtered: Vec<_> = models
        .iter()
        .map(String::as_str)
        .filter(|model| query.is_empty() || model.to_ascii_lowercase().contains(&query))
        .collect();
    let pages = filtered.len().div_ceil(PROMPT_MODEL_PAGE_SIZE).max(1);
    let page = requested.min(pages - 1);
    let start = page * PROMPT_MODEL_PAGE_SIZE;
    let end = (start + PROMPT_MODEL_PAGE_SIZE).min(filtered.len());
    (page, pages, filtered[start..end].to_vec())
}

/// Visible scroll position of a nested container, kept in view state across
/// frames so `claim_wheel` can tell whether the inner container consumed a wheel
/// event. Elements are rebuilt every render and cannot hold this themselves.
#[derive(Clone, Default)]
struct ClaimState(std::rc::Rc<std::cell::Cell<Point<Pixels>>>);

impl ClaimState {
    fn new() -> Self {
        Self::default()
    }
}

/// Clamp to the visible `[−max, 0]` range. GPUI's scroll listener adds the raw
/// delta and defers clamping to the next paint, so a container parked at its
/// boundary keeps accumulating invisible offset. Comparing raw offsets would
/// make it look like the inner container is still scrolling and the wheel would
/// never reach the ancestor.
fn clamp_travel(value: Pixels, max: Pixels) -> Pixels {
    value.clamp(-max.max(px(0.0)), px(0.0))
}

fn visible_travel(handle: &ScrollHandle) -> Point<Pixels> {
    let (offset, max) = (handle.offset(), handle.max_offset());
    point(
        clamp_travel(offset.x, max.x),
        clamp_travel(offset.y, max.y),
    )
}

/// Chain scrolling for a nested `overflow_y_scroll` container: keep the wheel
/// while the container can still move, then hand it to the ancestor at the edge.
///
/// GPUI dispatches a wheel to every hit scrollable ancestor in the same frame
/// (no "inner first" handoff). The container's built-in scroll listener runs
/// before this one because the bubble phase is reverse registration order, so a
/// change in `visible_travel` means the inner container consumed the event and
/// we stop propagation; otherwise the ancestor is allowed to scroll.
fn claim_wheel<E: gpui_kit::InteractiveElement>(
    el: E,
    handle: &ScrollHandle,
    state: &ClaimState,
) -> E {
    let (handle, state) = (handle.clone(), state.0.clone());
    state.set(visible_travel(&handle));
    el.on_scroll(move |_, _, cx| {
        let now = visible_travel(&handle);
        let moved = now != state.get();
        // Tighten invisible overscroll back into the visible range so a reverse
        // wheel moves the inner container immediately instead of scrolling the
        // ancestor first.
        if handle.offset() != now {
            handle.set_offset(now);
        }
        if moved {
            state.set(now);
            cx.stop_propagation();
        }
    })
}

type MoveCustomItem = fn(&mut ConfigFile, usize, isize);
type RemoveCustomItem = fn(&mut ConfigFile, usize);

fn custom_editor_after_swap(
    editor: Option<(Tab, usize)>,
    tab: Tab,
    from: usize,
    to: usize,
) -> Option<(Tab, usize)> {
    match editor {
        Some((page, index)) if page == tab && index == from => Some((page, to)),
        Some((page, index)) if page == tab && index == to => Some((page, from)),
        _ => editor,
    }
}

fn custom_editor_after_remove(
    editor: Option<(Tab, usize)>,
    tab: Tab,
    index: usize,
) -> Option<(Tab, usize)> {
    match editor {
        Some((page, current)) if page == tab && current == index => None,
        Some((page, current)) if page == tab && current > index => Some((page, current - 1)),
        other => other,
    }
}

fn custom_selection_after_remove(selected: &HashSet<usize>, index: usize) -> HashSet<usize> {
    selected
        .iter()
        .filter(|&&i| i != index)
        .map(|&i| if i > index { i - 1 } else { i })
        .collect()
}

fn custom_selection_after_swap(
    selected: &HashSet<usize>,
    from: usize,
    to: usize,
) -> HashSet<usize> {
    selected
        .iter()
        .map(|&i| {
            if i == from {
                to
            } else if i == to {
                from
            } else {
                i
            }
        })
        .collect()
}

/// Append only the section belonging to `tab` from an imported configuration.
fn append_custom_items(target: &mut ConfigFile, tab: Tab, source: ConfigFile) -> usize {
    match tab {
        Tab::Models => {
            let count = source.models.len();
            target.models.extend(source.models);
            count
        }
        Tab::Regexps => {
            let count = source.regexps.len();
            target.regexps.extend(source.regexps);
            count
        }
        Tab::Predicates => {
            let count = source.predicates.len();
            target.predicates.extend(source.predicates);
            count
        }
        Tab::Prompts => {
            let count = source.prompts.len();
            target.prompts.extend(source.prompts);
            count
        }
        Tab::Scripts => {
            let count = source.scripts.len();
            target.scripts.extend(source.scripts);
            count
        }
        Tab::Searchers => {
            let count = source.searchers.len();
            target.searchers.extend(source.searchers);
            count
        }
        Tab::Apps => {
            let count = source.apps.len();
            target.apps.extend(source.apps);
            count
        }
        _ => 0,
    }
}

/// Build a native configuration document containing only the selected rows of
/// one custom list, preserving their original order for round-trip import.
fn selected_custom_config(source: &ConfigFile, tab: Tab, selected: &HashSet<usize>) -> ConfigFile {
    let mut out = ConfigFile {
        schema_version: 1,
        ..Default::default()
    };
    let keep = |index: usize| selected.contains(&index);
    match tab {
        Tab::Models => {
            out.models = source
                .models
                .iter()
                .enumerate()
                .filter(|(i, _)| keep(*i))
                .map(|(_, item)| item.clone())
                .collect();
        }
        Tab::Regexps => {
            out.regexps = source
                .regexps
                .iter()
                .enumerate()
                .filter(|(i, _)| keep(*i))
                .map(|(_, item)| item.clone())
                .collect();
        }
        Tab::Predicates => {
            out.predicates = source
                .predicates
                .iter()
                .enumerate()
                .filter(|(i, _)| keep(*i))
                .map(|(_, item)| item.clone())
                .collect();
        }
        Tab::Prompts => {
            out.prompts = source
                .prompts
                .iter()
                .enumerate()
                .filter(|(i, _)| keep(*i))
                .map(|(_, item)| item.clone())
                .collect();
        }
        Tab::Scripts => {
            out.scripts = source
                .scripts
                .iter()
                .enumerate()
                .filter(|(i, _)| keep(*i))
                .map(|(_, item)| item.clone())
                .collect();
        }
        Tab::Searchers => {
            out.searchers = source
                .searchers
                .iter()
                .enumerate()
                .filter(|(i, _)| keep(*i))
                .map(|(_, item)| item.clone())
                .collect();
        }
        Tab::Apps => {
            out.apps = source
                .apps
                .iter()
                .enumerate()
                .filter(|(i, _)| keep(*i))
                .map(|(_, item)| item.clone())
                .collect();
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod custom_list_tests {
    use super::{
        custom_editor_after_remove, custom_editor_after_swap, custom_selection_after_remove,
        custom_selection_after_swap, Tab,
    };
    use std::collections::HashSet;

    #[test]
    fn sorting_custom_rows_keeps_the_same_editor_open() {
        let tab = Tab::Prompts;
        assert_eq!(custom_editor_after_swap(None, tab, 1, 2), None);
        assert_eq!(
            custom_editor_after_swap(Some((tab, 1)), tab, 1, 2),
            Some((tab, 2))
        );
        assert_eq!(
            custom_editor_after_swap(Some((tab, 2)), tab, 1, 2),
            Some((tab, 1))
        );
        assert_eq!(
            custom_editor_after_swap(Some((tab, 0)), tab, 1, 2),
            Some((tab, 0))
        );
        let other_editor = Some((Tab::Scripts, 1));
        assert_eq!(
            custom_editor_after_swap(other_editor, tab, 1, 2),
            other_editor
        );
    }

    #[test]
    fn deleting_custom_row_keeps_editor_and_selection_aligned() {
        let tab = Tab::Prompts;
        assert_eq!(custom_editor_after_remove(None, tab, 2), None);
        assert_eq!(custom_editor_after_remove(Some((tab, 2)), tab, 2), None);
        assert_eq!(
            custom_editor_after_remove(Some((tab, 3)), tab, 2),
            Some((tab, 2))
        );
        assert_eq!(
            custom_editor_after_remove(Some((tab, 1)), tab, 2),
            Some((tab, 1))
        );
        assert_eq!(
            custom_editor_after_remove(Some((Tab::Scripts, 2)), tab, 2),
            Some((Tab::Scripts, 2))
        );

        let selected: HashSet<usize> = [0, 2, 3, 5].into_iter().collect();
        assert_eq!(
            custom_selection_after_remove(&selected, 2),
            [0, 2, 4].into_iter().collect()
        );
        assert_eq!(
            custom_selection_after_swap(&selected, 2, 4),
            [0, 3, 4, 5].into_iter().collect()
        );
    }
}

enum ModelCatalog {
    Loading(u64),
    Ready(Vec<String>),
    Failed(String),
}

/// Dropdown panels on the appearance page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppearancePicker {
    ActionCount,
    ToolbarPosition,
    Animation,
}

/// Pointer travel (in logical pixels) that turns a press into a drag gesture.
const DRAG_THRESHOLD_PX: f32 = 16.0;

/// In-progress recording for the custom shortcut button. While present, key
/// presses and mouse gestures on the capture pad become candidate shortcuts.
struct ShortcutCapture {
    /// Canonical shortcut name ready to be added on confirm.
    candidate: Option<String>,
    /// Feedback line shown below the capture pad.
    message: String,
    /// Whether `message` reports an invalid input.
    error: bool,
    /// Mouse-down origin inside the capture pad, used for drag detection.
    mouse_origin: Option<(f32, f32)>,
}

impl ShortcutCapture {
    fn new() -> Self {
        Self {
            candidate: None,
            message: "请按下键盘快捷键（如 Ctrl+Shift+A、Alt+1、F5），或在此区域使用鼠标手势（拖拽 / 双击 / 三击 / Shift+点击）。"
                .into(),
            error: false,
            mouse_origin: None,
        }
    }
}

/// Where a freshly captured shortcut should be applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureTarget {
    /// Register a new gesture/shortcut group on the Home tab.
    ShortcutGroup,
    /// Fill the OCR capture hotkey field on the Extensions tab.
    OcrHotkey,
}

/// Which column of a rule row the inline picker is choosing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickerKind {
    Case,
    Action,
}

impl PickerKind {
    fn code(self) -> &'static str {
        match self {
            Self::Case => "case",
            Self::Action => "action",
        }
    }
}

/// Rollback state for the action group being composed inline.
#[derive(Clone, Debug)]
struct GroupComposer {
    prev_action: String,
}

impl SettingsView {
    fn new(init: SettingsInit, window: &mut Window, cx: &mut Context<Self>) -> Self {
        palette::install_kit_dark_palette(cx);
        let draft = init.config.clone();
        let mut view = Self {
            config_path: init.config_path,
            version: init.version,
            update_check: UpdateCheck::Idle,
            draft,
            saved: init.config,
            palette: Palette::for_mode(false),
            tab: if init.open_extensions {
                Tab::Extensions
            } else {
                Tab::Home
            },
            inputs: HashMap::new(),
            subs: Vec::new(),
            field_errors: BTreeMap::new(),
            issues: Vec::new(),
            banner: None,
            export_include_secrets: false,
            import_preview: None,
            deeplink_import_id: 0,
            service_catalogs: HashMap::new(),
            expanded_builtin_services: HashSet::new(),
            expanded_service_options: HashSet::new(),
            catalog_request_id: 0,
            custom_editor: None,
            custom_selected: HashMap::new(),
            custom_list_scroll: ScrollHandle::new(),
            custom_list_claim: ClaimState::new(),
            searcher_browser_picker: None,
            browser_picker_scroll: ScrollHandle::new(),
            browser_picker_claim: ClaimState::new(),
            prompt_picker: None,
            prompt_model_filter: cx
                .new(|cx| InputState::new(window, cx).placeholder("搜索模型 ID")),
            prompt_model_page: 0,
            prompt_advanced: false,
            #[cfg(test)]
            prompt_scroll_probe: None,
            #[cfg(test)]
            prompt_menu_probe: None,
            prompt_editors: HashMap::new(),
            code_editors: HashMap::new(),
            prompt_sliders: HashMap::new(),
            history: init.history,
            picker: None,
            group_composer: None,
            group_saved_names: HashMap::new(),
            icon_picker: None,
            collapsed_shortcut_rules: HashSet::new(),
            expanded: BTreeMap::new(),
            collapsed_groups: vec![false; NAV_GROUPS.len()],
            collapsed_picker_groups: BTreeMap::new(),
            capture_focus: cx.focus_handle(),
            capture: None,
            appearance_picker: None,
            sliders: HashMap::new(),
            installed_apps: None,
            installed_apps_loading: false,
            installed_app_open: false,
            installed_app_filter: cx
                .new(|cx| InputState::new(window, cx).placeholder("搜索应用名称")),
            installed_app_page: 0,
            app_jump_picker_open: false,
            app_jump_filter: cx
                .new(|cx| InputState::new(window, cx).placeholder("搜索应用名称")),
            app_jump_page: 0,
            extensions_available_open: true,
            extensions_advanced_open: false,
            extension_details_open: init.open_extensions,
            extension_busy: None,
            extension_catalog: None,
            ocr_catalog: None,
            ocr_confirm_uninstall: false,
            rapidocr_catalog: None,
            rapidocr_confirm_uninstall: false,
            capture_target: CaptureTarget::ShortcutGroup,
            extension_confirm_uninstall: false,
            third_party_details: None,
            third_party_remove: None,
            extension_status: None,
        };
        view.apply_appearance(window, cx);
        cx.observe_window_appearance(window, |view, window, cx| {
            view.apply_appearance(window, cx);
        })
        .detach();
        view.build_inputs(window, cx);
        if let Some(url) = crate::with_state(|state| state.pending_install_url.take()) {
            view.start_deeplink_import(url, cx);
        }
        view
    }

    fn apply_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let system_dark = ThemeMode::from(window.appearance()).is_dark();
        let dark = self.draft.settings.appearance_mode.is_dark(system_dark);
        self.palette = Palette::for_mode(dark);
        if Theme::global(cx).is_dark() != dark {
            Theme::change(
                if dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                },
                None,
                cx,
            );
        }
        self.apply_corner_radius(cx);
        if let Ok(RawWindowHandle::Win32(handle)) =
            window.window_handle().map(|handle| handle.as_raw())
        {
            crate::theme::apply_titlebar(handle.hwnd.get() as _, dark);
        }
        cx.notify();
    }

    fn apply_corner_radius(&mut self, cx: &mut Context<Self>) {
        // Unified radius wins when enabled; otherwise the settings window uses
        // its own radius while toolbar/popup keep their independent values.
        let radius = px(self
            .draft
            .settings
            .effective_settings_corner_radius()
            .max(0) as f32);
        self.palette.surface_radius = Some(radius);
        palette::set_kit_corner_radius(cx, Some(radius));
    }

    fn preview_appearance(
        &mut self,
        mode: AppearanceMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft.settings.appearance_mode != mode {
            self.draft.settings.appearance_mode = mode;
            self.apply_appearance(window, cx);
        }
    }

    /// Quick dark/light switch in the custom title bar. Applies immediately,
    /// persists through the process-owned config (like the tray menu), and
    /// keeps the unsaved indicator accurate for the rest of the draft.
    fn toggle_titlebar_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = toggled_appearance(Theme::global(cx).is_dark());
        self.preview_appearance(next, window, cx);
        match crate::apply_tray_appearance(next) {
            Ok(()) => {
                self.saved.settings.appearance_mode = next;
                self.draft.settings.appearance_mode = next;
                cx.notify();
            }
            Err(err) => {
                self.banner = Some(Banner::err(format!("保存主题失败：{err}")));
                cx.notify();
            }
        }
    }

    /// 34px square button matching the native caption controls, placed at the
    /// right edge of the title bar's drag region (immediately left of minimize).
    fn titlebar_theme_toggle(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let dark = Theme::global(cx).is_dark();
        // Icon reflects the current appearance: sun in light mode, moon in
        // dark mode. The label still describes the action on click.
        let (icon, label) = if dark {
            (AppIcon::Moon, "切换到浅色模式")
        } else {
            (AppIcon::Sun, "切换到深色模式")
        };
        div()
            .id("titlebar-theme-toggle")
            .role(Role::Button)
            .aria_label(label)
            // Stop the hit test here so Windows returns HTCLIENT instead of
            // HTCAPTION and the click is not swallowed by the drag region.
            .occlude()
            .flex()
            .w(px(34.0))
            .h_full()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(rgb(palette.accent_soft)))
            .active(|style| style.bg(rgb(palette.border)))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(
                cx.listener(|this, _, window, cx| this.toggle_titlebar_appearance(window, cx)),
            )
            .child(icon.svg(16.0, rgb(palette.text_soft)))
            .into_any_element()
    }

    /// (Re)create all field input states from the current draft. Called on
    /// construction and after structural list edits/imports so indices and
    /// row counts stay in sync.
    fn build_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inputs.clear();
        self.subs.clear();
        self.prompt_editors.clear();
        self.code_editors.clear();
        self.prompt_sliders.clear();
        self.subs.push(
            cx.subscribe(&self.prompt_model_filter, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.prompt_model_page = 0;
                    cx.notify();
                }
            }),
        );
        self.subs.push(
            cx.subscribe(&self.installed_app_filter, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.installed_app_page = 0;
                    cx.notify();
                }
            }),
        );
        self.subs.push(
            cx.subscribe(&self.app_jump_filter, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.app_jump_page = 0;
                    cx.notify();
                }
            }),
        );
        self.field_errors.clear();
        self.issues.clear();
        for spec in field_specs(&self.draft) {
            if spec.key.starts_with("prompt:")
                && (spec.key.ends_with(":prompt") || spec.key.ends_with(":system_prompt"))
            {
                let rows = if spec.key.ends_with(":system_prompt") {
                    5
                } else {
                    8
                };
                let editor = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .rows(rows)
                        .default_value(spec.value)
                        .placeholder(spec.placeholder)
                });
                let key = spec.key.clone();
                self.subs
                    .push(cx.subscribe(&editor, move |this, editor, event, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.on_field_change(&key, editor.read(cx).value().to_string(), cx);
                        }
                    }));
                self.prompt_editors.insert(spec.key, editor);
                continue;
            }
            if spec.key.ends_with(":script") {
                let language: &'static str = spec
                    .key
                    .strip_prefix("script:")
                    .and_then(|rest| rest.split(':').next())
                    .and_then(|index| index.parse::<usize>().ok())
                    .and_then(|index| self.draft.scripts.get(index))
                    .map(|script| match script.lang {
                        Some(ScriptLang::Python) => "python",
                        Some(ScriptLang::Shell) => "bash",
                        Some(ScriptLang::Powershell) => "ps1",
                        Some(ScriptLang::Javascript) | None => "javascript",
                    })
                    .unwrap_or("javascript");
                let editor = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language(language)
                        .soft_wrap(false)
                        .default_value(spec.value)
                        .placeholder(spec.placeholder)
                });
                let key = spec.key.clone();
                self.subs
                    .push(cx.subscribe(&editor, move |this, editor, event, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.on_field_change(&key, editor.read(cx).value().to_string(), cx);
                        }
                    }));
                self.code_editors.insert(spec.key, editor);
                continue;
            }
            let entity = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(spec.value.clone())
                    .placeholder(spec.placeholder)
                    .masked(spec.masked)
            });
            let key = spec.key.clone();
            let browser_index = (spec.key.starts_with("searcher:")
                && spec.key.ends_with(":browser"))
            .then(|| spec.key.split(':').nth(1))
            .flatten()
            .and_then(|index| index.parse::<usize>().ok());
            let sub = cx.subscribe(
                &entity,
                move |this: &mut Self,
                      entity: Entity<InputState>,
                      event: &InputEvent,
                      cx: &mut Context<Self>| {
                    if matches!(event, InputEvent::Change) {
                        let value = entity.read(cx).unmask_value().to_string();
                        this.on_field_change(&key, value, cx);
                    } else if matches!(event, InputEvent::Focus) {
                        if let Some(index) = browser_index {
                            if this.searcher_browser_picker != Some(index) {
                                this.browser_picker_scroll = ScrollHandle::new();
                                this.browser_picker_claim = ClaimState::new();
                            }
                            this.searcher_browser_picker = Some(index);
                            cx.notify();
                        }
                    }
                },
            );
            self.inputs.insert(spec.key, entity);
            self.subs.push(sub);
        }

        for (index, prompt) in self.draft.prompts.iter().enumerate() {
            for (field, max, current) in [
                ("temperature", 2.0, prompt.options.temperature),
                ("top_p", 1.0, prompt.options.top_p),
            ] {
                let key = format!("prompt:{index}:{field}");
                let slider = cx.new(|_| {
                    SliderState::new()
                        .min(0.0)
                        .max(max)
                        .step(0.1)
                        .default_value(current.unwrap_or(1.0).clamp(0.0, f64::from(max)) as f32)
                });
                let changed_key = key.clone();
                self.subs
                    .push(cx.subscribe(&slider, move |this, _, event, cx| {
                        if let SliderEvent::Change(value) = event {
                            this.on_field_change(&changed_key, format!("{:.1}", value.end()), cx);
                        }
                    }));
                self.prompt_sliders.insert(key, slider);
            }
        }

        // Appearance sliders share the same rebuild lifecycle as text inputs,
        // so reset/import always reloads the draft values.
        self.sliders.clear();
        let settings = self.draft.settings.clone();
        let slider_specs = [
            (
                "appearance.unified_corner_radius",
                UNIFIED_CORNER_RADIUS_MIN as f32,
                UNIFIED_CORNER_RADIUS_MAX as f32,
                1.0,
                settings.unified_corner_radius as f32,
            ),
            (
                "appearance.settings_corner_radius",
                SETTINGS_CORNER_RADIUS_MIN as f32,
                SETTINGS_CORNER_RADIUS_MAX as f32,
                1.0,
                settings.settings_corner_radius as f32,
            ),
            (
                "toolbar.offset_x",
                -200.0,
                200.0,
                1.0,
                settings.toolbar_position_offset_x as f32,
            ),
            (
                "toolbar.offset_y",
                -200.0,
                200.0,
                1.0,
                settings.toolbar_position_offset_y as f32,
            ),
            (
                "toolbar.corner_radius",
                0.0,
                24.0,
                1.0,
                settings.toolbar_corner_radius as f32,
            ),
            (
                "toolbar.opacity",
                TOOLBAR_OPACITY_MIN as f32,
                TOOLBAR_OPACITY_MAX as f32,
                5.0,
                settings.toolbar_opacity as f32,
            ),
            (
                "toolbar.size",
                TOOLBAR_SCALE_MIN as f32,
                TOOLBAR_SCALE_MAX as f32,
                5.0,
                settings.toolbar_scale as f32,
            ),
            (
                "toolbar.animation_duration",
                50.0,
                300.0,
                5.0,
                settings.toolbar_animation_duration as f32,
            ),
            (
                "toolbar.auto_hide_delay",
                1.0,
                10.0,
                1.0,
                settings.toolbar_auto_hide_delay as f32,
            ),
            (
                "popup.corner_radius",
                0.0,
                POPUP_CORNER_RADIUS_MAX as f32,
                1.0,
                settings.popup_corner_radius as f32,
            ),
            (
                "popup.opacity",
                POPUP_OPACITY_MIN as f32,
                POPUP_OPACITY_MAX as f32,
                5.0,
                settings.popup_opacity as f32,
            ),
            (
                "popup.font_size",
                12.0,
                18.0,
                1.0,
                settings.popup_font_size as f32,
            ),
        ];
        for (key, min, max, step, value) in slider_specs {
            let entity = cx.new(|_| {
                SliderState::new()
                    .min(min)
                    .max(max)
                    .step(step)
                    .default_value(value)
            });
            let sub = cx.subscribe(
                &entity,
                move |this: &mut Self,
                      _entity: Entity<SliderState>,
                      event: &SliderEvent,
                      cx: &mut Context<Self>| {
                    if let SliderEvent::Change(value) = event {
                        let value = value.end().round() as i64;
                        apply_slider_value(&mut this.draft.settings, key, value);
                        if key == "appearance.unified_corner_radius"
                            || key == "appearance.settings_corner_radius"
                        {
                            this.apply_corner_radius(cx);
                        }
                        this.issues.clear();
                        if matches!(this.banner, Some(ref banner) if !banner.error) {
                            this.banner = None;
                        }
                        cx.notify();
                    }
                },
            );
            self.sliders.insert(key, entity);
            self.subs.push(sub);
        }
    }

    fn rebuild_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rollback_group_if_invalid(window, cx);
        self.collapsed_shortcut_rules
            .retain(|name| self.draft.shortcuts.contains_key(name));
        self.prompt_picker = None;
        self.searcher_browser_picker = None;
        self.app_jump_picker_open = false;
        self.icon_picker = None;
        self.build_inputs(window, cx);
        cx.notify();
    }

    fn on_field_change(&mut self, key: &str, value: String, cx: &mut Context<Self>) {
        if key == "general.editor_code_path" && self.draft.settings.automatically_select_editor() {
            return;
        }
        if let Some((id, _, _)) = BUILTIN_SERVICES.iter().find(|(_, _, field)| *field == key) {
            self.service_catalogs.remove(*id);
        } else if let Some(index) = key
            .strip_prefix("provider:")
            .and_then(|rest| rest.split(':').next())
            .and_then(|index| index.parse::<usize>().ok())
        {
            if let Some(provider) = self.draft.providers.get(index) {
                self.service_catalogs.remove(&provider.name);
            }
        }
        if key.starts_with("prompt:") && key.ends_with(":provider") {
            self.prompt_picker = None;
        }
        match apply_field(&mut self.draft, key, &value) {
            Ok(()) => {
                self.field_errors.remove(key);
            }
            Err(message) => {
                self.field_errors.insert(key.to_string(), message);
            }
        }
        self.issues.clear();
        if matches!(self.banner, Some(ref banner) if !banner.error) {
            self.banner = None;
        }
        cx.notify();
    }

    fn apply_toggle(&mut self, target: ToggleTarget) {
        let s = &mut self.draft.settings;
        match target {
            ToggleTarget::Enabled => s.enabled = !s.enabled,
            ToggleTarget::AutoStart => s.auto_start = !s.auto_start,
            ToggleTarget::ShowInSystemTray => s.show_in_system_tray = !s.show_in_system_tray,
            ToggleTarget::ForceGetSelection => s.force_get_selection = !s.force_get_selection,
            ToggleTarget::LongPress => s.long_press = !s.long_press,
            ToggleTarget::LongPressSilentPaste => {
                s.long_press_silent_paste = !s.long_press_silent_paste
            }
            ToggleTarget::IBeamCursor => s.i_beam_cursor = !s.i_beam_cursor,
            ToggleTarget::FullscreenSaving => {
                s.fullscreen_power_saving = !s.fullscreen_power_saving
            }
            ToggleTarget::ToolbarHideOnScroll => {
                s.toolbar_hide_on_scroll = !s.toolbar_hide_on_scroll
            }
            ToggleTarget::ToolbarShowText => s.toolbar_show_text = !s.toolbar_show_text,
            ToggleTarget::ToolbarAutoHide => s.toolbar_auto_hide = !s.toolbar_auto_hide,
            ToggleTarget::PopupLineWrapping => s.popup_line_wrapping = !s.popup_line_wrapping,
            ToggleTarget::UnifiedCornerRadius => {
                s.use_unified_corner_radius = !s.use_unified_corner_radius;
            }
        }
        self.issues.clear();
        self.banner = None;
    }

    fn toggle_control(
        &self,
        id: &'static str,
        label: &'static str,
        value: bool,
        target: ToggleTarget,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = self.palette;
        let control = switch(palette, id, value)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.apply_toggle(target);
                cx.notify();
            }))
            .into_any_element();
        setting_row(
            palette,
            label,
            Some(if value { "已开启" } else { "已关闭" }),
            control,
        )
    }

    /// Label-above-input field, used for long values (templates, lists, URLs).
    fn field_block(&self, key: &str) -> AnyElement {
        let palette = self.palette;
        let label = field_label(key);
        let mut col = div().flex().flex_col().gap_1().w_full().child(
            div()
                .text_sm()
                .text_color(rgb(palette.text_soft))
                .child(label.to_string()),
        );
        if let Some(entity) = self.code_editors.get(key) {
            col = col.child(Editor::new(entity).h(px(260.0)).w_full());
        } else if let Some(entity) = self.prompt_editors.get(key) {
            col = col.child(Textarea::new(entity).w_full());
        } else if let Some(entity) = self.inputs.get(key) {
            col = col.child(Input::new(entity).w_full());
        } else {
            col = col.child(div().text_sm().child("（字段未初始化）"));
        }
        col = col.child(self.field_error(key));
        col.into_any_element()
    }

    /// Label-left / input-right field, used for short values (numbers, names).
    fn field_row(&self, key: &str) -> AnyElement {
        self.field_row_with_state(key, false)
    }

    fn field_row_with_state(&self, key: &str, disabled: bool) -> AnyElement {
        let palette = self.palette;
        let label = field_label(key);
        let control = match self.inputs.get(key) {
            Some(entity) => div()
                .w(px(240.0))
                .flex_shrink_0()
                .child(Input::new(entity).w_full().disabled(disabled))
                .into_any_element(),
            None => div().text_sm().child("（字段未初始化）").into_any_element(),
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(setting_row(palette, label, None, control))
            .child(self.field_error(key))
            .into_any_element()
    }

    /// Inline validation message for one field (parse error or config issue).
    fn field_error(&self, key: &str) -> AnyElement {
        let palette = self.palette;
        if let Some(message) = self.field_errors.get(key) {
            return div()
                .text_xs()
                .text_color(rgb(palette.error))
                .child(format!("输入无效：{message}"))
                .into_any_element();
        }
        if let Some(issue) = issue_for_field(&self.draft, &self.issues, key) {
            return div()
                .text_xs()
                .text_color(rgb(palette.error))
                .child(format!("校验失败：{}", issue.message))
                .into_any_element();
        }
        div().into_any_element()
    }

    fn hint(&self, text: &str) -> AnyElement {
        let palette = self.palette;
        div()
            .text_xs()
            .text_color(rgb(palette.muted))
            .child(text.to_string())
            .into_any_element()
    }

    // -- navigation / persistence -------------------------------------------

    fn save(&mut self, cx: &mut Context<Self>) {
        let field_errors: Vec<(String, String)> = self
            .field_errors
            .iter()
            .map(|(key, message)| (key.clone(), message.clone()))
            .collect();
        let candidate = prepare_for_save(&self.draft);
        let issues = validate_config(&candidate);
        if !field_errors.is_empty() || !issues.is_empty() {
            let summary = format_issues(&issues);
            let parse_summary = field_errors
                .iter()
                .map(|(key, message)| format!("{}：{message}", field_label(key)))
                .collect::<Vec<_>>()
                .join("；");
            let text = match (parse_summary.is_empty(), summary.is_empty()) {
                (false, false) => format!("配置未保存：{parse_summary}；{summary}"),
                (false, true) => format!("配置未保存：{parse_summary}"),
                (true, false) => format!("配置未保存：{summary}"),
                (true, true) => "配置未保存".to_string(),
            };
            self.issues = issues;
            self.banner = Some(Banner::err(text));
            cx.notify();
            return;
        }
        match crate::save_config_from_ui(candidate.clone()) {
            Ok(()) => {
                self.saved = candidate;
                self.issues.clear();
                self.field_errors.clear();
                self.banner = Some(Banner::ok(
                    "配置已校验并原子保存；快捷方式、识别与动作已即时生效，无需重启",
                ));
            }
            Err(err) => {
                self.banner = Some(Banner::err(format!("保存失败：{err}")));
            }
        }
        cx.notify();
    }

    fn reset_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft = self.saved.clone();
        self.group_saved_names.clear();
        self.apply_appearance(window, cx);
        self.service_catalogs.clear();
        self.custom_editor = None;
        self.custom_selected.clear();
        self.banner = Some(Banner::ok("已还原为上次保存的配置"));
        self.rebuild_inputs(window, cx);
    }

    // -- structural edits ----------------------------------------------------

    fn add_preset_shortcut(
        &mut self,
        name: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture = None;
        match add_shortcut(&mut self.draft, name) {
            Ok(canonical) => {
                let label = mouse_shortcut_label(name).unwrap_or(name);
                self.banner = Some(Banner::ok(format!(
                    "已注册鼠标手势“{label}”（{canonical}；尚未保存，请添加识别与动作后点击“保存并应用”）"
                )));
                self.rebuild_inputs(window, cx);
            }
            Err(message) => {
                self.banner = Some(Banner::err(message));
                cx.notify();
            }
        }
    }

    // -- custom shortcut recorder --------------------------------------------

    fn start_capture(&mut self, target: CaptureTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.capture_target = target;
        self.capture = Some(ShortcutCapture::new());
        let handle = self.capture_focus.clone();
        window.focus(&handle, cx);
        cx.notify();
    }

    fn cancel_capture(&mut self, cx: &mut Context<Self>) {
        self.capture = None;
        cx.notify();
    }

    fn set_capture_state(&mut self, candidate: Option<String>, message: String, error: bool) {
        if let Some(capture) = self.capture.as_mut() {
            capture.candidate = candidate;
            capture.message = message;
            capture.error = error;
        }
    }

    /// Accepts a freshly recognized gesture/shortcut if it is not already
    /// registered, otherwise explains why it was rejected.
    fn accept_capture_shortcut(&mut self, shortcut: String, display: &str, cx: &mut Context<Self>) {
        if self.capture_target == CaptureTarget::OcrHotkey {
            // Mouse gestures are not valid OCR hotkeys.
            self.set_capture_state(
                None,
                "截屏取字快捷键仅支持键盘按键（F1–F24 或修饰键+按键）".into(),
                true,
            );
            cx.notify();
            return;
        }
        if self.draft.shortcuts.contains_key(&shortcut) {
            self.set_capture_state(
                None,
                format!("{display} 已注册，请重新输入其他快捷键或鼠标手势"),
                true,
            );
        } else {
            self.set_capture_state(
                Some(shortcut),
                format!("已识别：{display}，点击「确认保存」添加"),
                false,
            );
        }
        cx.notify();
    }

    fn capture_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.capture.is_none() || event.is_held {
            return;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key.eq_ignore_ascii_case("escape")
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.shift
            && !modifiers.platform
        {
            self.capture = None;
            cx.notify();
            return;
        }
        match keyboard_shortcut_from_capture(
            key,
            modifiers.control,
            modifiers.alt,
            modifiers.shift,
            modifiers.platform,
        ) {
            Ok(shortcut) => {
                let display = rustytext_core::shortcut::format_shortcut(&shortcut);
                match self.capture_target {
                    CaptureTarget::ShortcutGroup => {
                        self.accept_capture_shortcut(shortcut, &display, cx);
                    }
                    CaptureTarget::OcrHotkey => {
                        self.accept_ocr_hotkey(shortcut, &display, window, cx);
                    }
                }
            }
            Err(message) => {
                self.set_capture_state(None, message, true);
                cx.notify();
            }
        }
    }

    /// Applies a keyboard shortcut to the OCR hotkey field immediately and
    /// closes the recorder. Takes effect after「保存并应用」.
    fn accept_ocr_hotkey(
        &mut self,
        shortcut: String,
        display: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft.shortcuts.contains_key(&shortcut) {
            self.set_capture_state(
                None,
                format!("{display} 已被划词方案占用，请换一个快捷键"),
                true,
            );
            cx.notify();
            return;
        }
        self.capture = None;
        self.set_draft_field("extensions.ocr_shortcut", shortcut, window, cx);
        self.banner = Some(Banner::ok(format!(
            "已识别 {display} 并填入截屏取字快捷键（尚未保存，点击「保存并应用」后生效）"
        )));
        cx.notify();
    }

    fn capture_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.capture.is_none() {
            return;
        }
        if let Some(capture) = self.capture.as_mut() {
            capture.mouse_origin = Some((event.position.x.as_f32(), event.position.y.as_f32()));
        }
        let handle = self.capture_focus.clone();
        window.focus(&handle, cx);
        cx.notify();
    }

    fn capture_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !event.dragging() {
            return;
        }
        let Some((ox, oy)) = self.capture.as_ref().and_then(|c| c.mouse_origin) else {
            return;
        };
        let dx = event.position.x.as_f32() - ox;
        let dy = event.position.y.as_f32() - oy;
        if dx * dx + dy * dy >= DRAG_THRESHOLD_PX * DRAG_THRESHOLD_PX {
            if let Some(capture) = self.capture.as_mut() {
                capture.mouse_origin = None;
            }
            let display = mouse_shortcut_label(rustytext_core::constants::DRAG_SHORTCUT)
                .unwrap_or("鼠标拖拽");
            self.accept_capture_shortcut(
                rustytext_core::constants::DRAG_SHORTCUT.to_string(),
                display,
                cx,
            );
        }
    }

    fn capture_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        let origin = match self.capture.as_mut() {
            Some(capture) => capture.mouse_origin.take(),
            None => return,
        };
        let Some((ox, oy)) = origin else {
            return;
        };
        let dx = event.position.x.as_f32() - ox;
        let dy = event.position.y.as_f32() - oy;
        if dx * dx + dy * dy >= DRAG_THRESHOLD_PX * DRAG_THRESHOLD_PX {
            let display = mouse_shortcut_label(rustytext_core::constants::DRAG_SHORTCUT)
                .unwrap_or("鼠标拖拽");
            self.accept_capture_shortcut(
                rustytext_core::constants::DRAG_SHORTCUT.to_string(),
                display,
                cx,
            );
            return;
        }
        if event.modifiers.shift {
            let display = mouse_shortcut_label(rustytext_core::constants::SHIFT_CLICK_SHORTCUT)
                .unwrap_or("Shift + 点击");
            self.accept_capture_shortcut(
                rustytext_core::constants::SHIFT_CLICK_SHORTCUT.to_string(),
                display,
                cx,
            );
            return;
        }
        match event.click_count {
            2 => {
                let display = mouse_shortcut_label(rustytext_core::constants::DBCLICK_SHORTCUT)
                    .unwrap_or("鼠标双击");
                self.accept_capture_shortcut(
                    rustytext_core::constants::DBCLICK_SHORTCUT.to_string(),
                    display,
                    cx,
                );
            }
            n if n >= 3 => {
                let display =
                    mouse_shortcut_label(rustytext_core::constants::TRIPLE_CLICK_SHORTCUT)
                        .unwrap_or("鼠标三击");
                self.accept_capture_shortcut(
                    rustytext_core::constants::TRIPLE_CLICK_SHORTCUT.to_string(),
                    display,
                    cx,
                );
            }
            _ => {
                // A single click is not a valid gesture; keep any already
                // captured candidate when the user just refocused the pad.
                if self
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.candidate.is_none())
                {
                    self.set_capture_state(
                        None,
                        "单击不是有效方案：请双击、三击、按住拖动，或按住 Shift 点击".into(),
                        true,
                    );
                }
                cx.notify();
            }
        }
    }

    /// Renders the capture pad and confirm/cancel controls while recording.
    fn capture_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let palette = self.palette;
        let capture = self.capture.as_ref()?;
        let candidate = capture.candidate.clone();
        let message = capture.message.clone();
        let error = capture.error;
        let handle = self.capture_focus.clone();

        let (display, raw_line) = match candidate.as_deref() {
            Some(name) => match mouse_shortcut_label(name) {
                Some(label) => (label.to_string(), "鼠标手势".to_string()),
                None => (
                    rustytext_core::shortcut::format_shortcut(name),
                    name.to_string(),
                ),
            },
            None => (
                "等待输入…".to_string(),
                "请按键盘快捷键，或在此区域做鼠标手势".to_string(),
            ),
        };
        let has_candidate = candidate.is_some();

        let pad = div()
            .id("shortcut-capture-pad")
            .track_focus(&handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.capture_key_down(event, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.capture_mouse_down(event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                this.capture_mouse_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    this.capture_mouse_up(event, cx);
                }),
            )
            .w_full()
            .py_4()
            .px_3()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .bg(rgb(palette.surface))
            .border_1()
            .border_color(rgb(if has_candidate {
                palette.accent
            } else {
                palette.track_off
            }))
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .child(
                div()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(if has_candidate {
                        palette.accent
                    } else {
                        palette.muted
                    }))
                    .child(display),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(raw_line),
            );

        let mut actions = div().flex().flex_row().items_center().gap_2().w_full();
        if has_candidate {
            actions = actions.child(
                button_with_icon(
                    palette,
                    "confirm-custom-shortcut",
                    AppIcon::Check,
                    "确认保存",
                    true,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.confirm_capture(window, cx);
                })),
            );
        } else {
            actions = actions.child(
                div()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                    .border_1()
                    .border_color(rgb(palette.track_off))
                    .bg(rgb(palette.bg))
                    .text_sm()
                    .text_color(rgb(palette.track_off))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(AppIcon::Check.svg(BUTTON_ICON_PX, rgb(palette.track_off)))
                    .child("确认保存"),
            );
        }
        actions = actions.child(
            button_with_icon(
                palette,
                "cancel-custom-shortcut",
                AppIcon::Close,
                "取消",
                false,
            )
            .on_click(cx.listener(|this, _, _, cx| this.cancel_capture(cx))),
        );

        Some(
            div()
                .w_full()
                .mt_1()
                .p_3()
                .rounded_lg()
                .when_some(palette.surface_radius, |el, radius| el.rounded(radius))
                .bg(rgb(palette.accent_soft))
                .border_1()
                .border_color(Theme::global(cx).border)
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.accent))
                                .child("自定义快捷方式 · 正在识别输入"),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child("Esc 取消"),
                        ),
                )
                .child(pad)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(if error {
                            palette.error
                        } else {
                            palette.text_soft
                        }))
                        .child(message),
                )
                .child(actions)
                .into_any_element(),
        )
    }

    fn confirm_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shortcut) = self
            .capture
            .as_ref()
            .and_then(|capture| capture.candidate.clone())
        else {
            return;
        };
        if self.capture_target == CaptureTarget::OcrHotkey {
            self.accept_ocr_hotkey(shortcut.clone(), &shortcut, window, cx);
            return;
        }
        match add_shortcut(&mut self.draft, &shortcut) {
            Ok(canonical) => {
                self.capture = None;
                self.banner = Some(Banner::ok(format!(
                    "已注册快捷方式 {canonical}（尚未保存；请添加识别与动作后点击“保存并应用”）"
                )));
                self.rebuild_inputs(window, cx);
            }
            Err(message) => {
                self.set_capture_state(None, message, true);
                cx.notify();
            }
        }
    }

    fn mutate_rule(&mut self, name: &str, index: usize, f: impl FnOnce(&mut Rule)) {
        if let Some(section) = self.draft.shortcuts.get_mut(name) {
            if let Some(rule) = section.rules.get_mut(index) {
                f(rule);
                self.issues.clear();
            }
        }
    }

    // -- async native path prompts ------------------------------------------
    //
    // GPUI callbacks must never block in a synchronous Win32 common dialog:
    // GetOpenFileNameW on the UI thread freezes rendering and crashed the
    // process when settings changed (e.g. 自动探测 → 选择 Code.exe). Use the
    // platform's asynchronous dialog, which runs on its own worker thread with
    // the active window as owner.

    // -- import / export -----------------------------------------------------

    fn export_to_file(&mut self, cx: &mut Context<Self>) {
        let candidate = prepare_for_save(&self.draft);
        let field_errors: Vec<(String, String)> = self
            .field_errors
            .iter()
            .map(|(key, message)| (key.clone(), message.clone()))
            .collect();
        let problems = validate_draft(&candidate, &field_errors);
        if !problems.is_empty() {
            self.issues = validate_config(&candidate);
            self.banner = Some(Banner::err(format!(
                "配置存在错误，未导出：{}",
                problems.join("；")
            )));
            cx.notify();
            return;
        }
        let include_secrets = self.export_include_secrets;
        let json = match export_config_json(&candidate, include_secrets) {
            Ok(json) => json,
            Err(err) => {
                self.banner = Some(Banner::err(format!("导出序列化失败：{err}")));
                cx.notify();
                return;
            }
        };
        let dir = std::env::temp_dir();
        let receiver = cx.prompt_for_new_path(&dir, Some("rustytext-config.json"));
        cx.spawn(async move |view, cx| {
            let Some(path) = receiver.await.ok().and_then(|result| result.ok().flatten()) else {
                return;
            };
            let outcome = match crate::credential_store::write_text_file(&path, &json) {
                Ok(()) => Banner::ok(format!(
                    "已导出到 {}（{}）",
                    path.display(),
                    if include_secrets {
                        "包含明文密钥，请妥善保管"
                    } else {
                        "已脱敏，不含密钥"
                    }
                )),
                Err(err) => Banner::err(format!("导出失败：{err}")),
            };
            let _ = view.update(cx, |this, cx| {
                this.banner = Some(outcome);
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_import_file(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择要导入的配置 JSON".into()),
        });
        cx.spawn(async move |view, cx| {
            let Some(path) = receiver
                .await
                .ok()
                .and_then(|result| result.ok().flatten())
                .and_then(|mut paths| paths.drain(..).next())
            else {
                return;
            };
            let outcome: Result<Option<ImportPreview>, Banner> =
                match crate::credential_store::read_text_file(&path) {
                    Ok(text) => match import_detailed(&text) {
                        Ok(report) => Ok(Some(ImportPreview {
                            path: path.display().to_string(),
                            report,
                        })),
                        Err(err) => Err(Banner::err(format!("无法导入：{err}"))),
                    },
                    Err(err) => Err(Banner::err(format!("读取导入文件失败：{err}"))),
                };
            let _ = view.update(cx, |this, cx| {
                match outcome {
                    Ok(Some(preview)) => {
                        let summary = preview.report.summary();
                        this.banner = Some(Banner::ok(format!(
                            "已生成导入报告，尚未修改当前配置：{summary}"
                        )));
                        this.import_preview = Some(preview);
                    }
                    Ok(None) => {}
                    Err(banner) => {
                        this.banner = Some(banner);
                        this.import_preview = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Append definition rows of `tab` from a JSON file, reusing the full
    /// config importer so native and legacy documents are both accepted.
    fn import_custom_items(&mut self, tab: Tab, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(format!("选择要导入的{}条目 JSON", tab.label()).into()),
        });
        cx.spawn(async move |view, cx| {
            let Some(path) = receiver
                .await
                .ok()
                .and_then(|result| result.ok().flatten())
                .and_then(|mut paths| paths.drain(..).next())
            else {
                return;
            };
            let outcome: Result<ConfigFile, Banner> =
                match crate::credential_store::read_text_file(&path) {
                    Ok(text) => match import_detailed(&text) {
                        Ok(report) if report.applicable => Ok(report.config),
                        Ok(report) => Err(Banner::err(format!(
                            "导入文件存在阻塞问题：{}",
                            format_issues(&report.issues)
                        ))),
                        Err(err) => Err(Banner::err(format!("无法导入：{err}"))),
                    },
                    Err(err) => Err(Banner::err(format!("读取导入文件失败：{err}"))),
                };
            let _ = view.update_in(cx, |this, window, cx| match outcome {
                Ok(config) => {
                    let added = append_custom_items(&mut this.draft, tab, config);
                    this.banner = Some(if added == 0 {
                        Banner::ok(format!("文件中没有可导入的「{}」条目", tab.label()))
                    } else {
                        Banner::ok(format!(
                            "已导入 {added} 条「{}」条目；保存后生效",
                            tab.label()
                        ))
                    });
                    if added > 0 {
                        this.rebuild_inputs(window, cx);
                    } else {
                        cx.notify();
                    }
                }
                Err(banner) => {
                    this.banner = Some(banner);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Export rows selected with the row-leading ○ as a native config JSON
    /// that can be imported back into the same list.
    fn export_selected_custom_items(&mut self, tab: Tab, cx: &mut Context<Self>) {
        let selected = self.custom_selected.get(&tab).cloned().unwrap_or_default();
        if selected.is_empty() {
            self.banner = Some(Banner::err("请先点击行首 ○ 选中要导出的条目"));
            cx.notify();
            return;
        }
        let partial = selected_custom_config(&self.draft, tab, &selected);
        let json = match export_config_json(&partial, false) {
            Ok(json) => json,
            Err(err) => {
                self.banner = Some(Banner::err(format!("导出序列化失败：{err}")));
                cx.notify();
                return;
            }
        };
        let dir = std::env::temp_dir();
        let file_name = format!("rustytext-{}-selected.json", tab.code());
        let receiver = cx.prompt_for_new_path(&dir, Some(&file_name));
        let count = selected.len();
        cx.spawn(async move |view, cx| {
            let Some(path) = receiver.await.ok().and_then(|result| result.ok().flatten()) else {
                return;
            };
            let outcome = match crate::credential_store::write_text_file(&path, &json) {
                Ok(()) => Banner::ok(format!(
                    "已导出 {count} 条「{}」条目到 {}",
                    tab.label(),
                    path.display()
                )),
                Err(err) => Banner::err(format!("导出失败：{err}")),
            };
            let _ = view.update(cx, |this, cx| {
                this.banner = Some(outcome);
                cx.notify();
            });
        })
        .detach();
    }

    // -- application icon / installed applications --------------------------

    fn pick_app_icon(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择应用图标（.ico）".into()),
        });
        cx.spawn(async move |view, cx| {
            let Some(path) = receiver
                .await
                .ok()
                .and_then(|result| result.ok().flatten())
                .and_then(|mut paths| paths.drain(..).next())
            else {
                return;
            };
            let selected = path.to_string_lossy().into_owned();
            let outcome =
                if selected.len() > 4096 || !selected.to_ascii_lowercase().ends_with(".ico") {
                    Banner::err("仅支持路径长度不超过 4096 的 .ico 图标文件")
                } else {
                    Banner::ok(format!("已选择图标：{selected}；保存后应用到托盘图标"))
                };
            let _ = view.update(cx, |this, cx| {
                if selected.len() <= 4096 && selected.to_ascii_lowercase().ends_with(".ico") {
                    this.draft.settings.app_icon_path = selected.clone();
                }
                this.banner = Some(outcome);
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_app_icon(&mut self, cx: &mut Context<Self>) {
        self.draft.settings.app_icon_path.clear();
        self.banner = Some(Banner::ok("已恢复默认应用图标，保存后生效"));
        cx.notify();
    }

    fn set_draft_field(
        &mut self,
        key: &str,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_field_change(key, value.clone(), cx);
        if let Some(input) = self.inputs.get(key) {
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }

    fn pick_editor_project(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择包含源文件的项目目录".into()),
        });
        cx.spawn(async move |view, cx| {
            let Some(path) = receiver
                .await
                .ok()
                .and_then(|result| result.ok().flatten())
                .and_then(|mut paths| paths.drain(..).next())
            else {
                return;
            };
            let selected = path.to_string_lossy().into_owned();
            let _ = view.update_in(cx, |this, window, cx| {
                this.set_draft_field("general.editor_project_path", selected.clone(), window, cx);
                this.banner = Some(Banner::ok(format!(
                    "已选择项目目录：{selected}；保存后生效"
                )));
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_editor_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_draft_field("general.editor_project_path", String::new(), window, cx);
        self.banner = Some(Banner::ok("已清除项目目录，保存后生效"));
        cx.notify();
    }

    fn pick_jump_editor(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.draft.settings.automatically_select_editor() {
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择受支持的编辑器程序".into()),
        });
        cx.spawn(async move |view, cx| {
            let Some(path) = receiver.await.ok().and_then(|result| result.ok().flatten()).and_then(|paths| paths.into_iter().next()) else {
                return;
            };
            let editor_label = crate::editor_jump::editor_label(&path);
            let selected = path.to_string_lossy().into_owned();
            let _ = view.update_in(cx, |this, window, cx| {
                if this.draft.settings.automatically_select_editor() {
                    return;
                }
                if let Some(label) = editor_label {
                    this.set_draft_field("general.editor_code_path", selected, window, cx);
                    this.banner = Some(Banner::ok(format!("已选择 {label}；保存后生效")));
                } else {
                    this.banner = Some(Banner::err(
                        "请选择 Code.exe、Code - Insiders.exe、VSCodium.exe、devenv.exe、notepad++.exe 或 subl.exe。",
                    ));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_jump_editor_mode(&mut self, cx: &mut Context<Self>) {
        let enabled = !self.draft.settings.automatically_select_editor();
        self.draft.settings.editor_auto_select = Some(enabled);
        self.banner = Some(Banner::ok(if enabled {
            "已开启自动选择；保存后生效"
        } else {
            "已切换为手动选择；保存后生效"
        }));
        cx.notify();
    }

    fn pick_custom_action_icon(&mut self, target: IconTarget, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择按钮图标".into()),
        });
        cx.spawn(async move |view, cx| {
            let Some(path) = receiver
                .await
                .ok()
                .and_then(|result| result.ok().flatten())
                .and_then(|mut paths| paths.drain(..).next())
            else {
                return;
            };
            let selected = path.to_string_lossy().into_owned();
            let id = rustytext_core::constants::custom_icon_id(&selected);
            let id = match rustytext_core::constants::validate_icon_id(&id).map(|_| id) {
                Ok(id) => id,
                Err(err) => {
                    let _ = view.update(cx, |this, cx| {
                        this.banner = Some(Banner::err(format!("无法使用该图标：{err}")));
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = view.update(cx, |this, cx| {
                if this.set_action_icon(&target, id) {
                    this.banner = Some(Banner::ok("已选择自定义图标；保存后应用到对应按钮"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_custom_prompt_icon(&mut self, index: usize, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择按钮图标".into()),
        });
        cx.spawn(async move |view, cx| {
            let Some(path) = receiver
                .await
                .ok()
                .and_then(|result| result.ok().flatten())
                .and_then(|mut paths| paths.drain(..).next())
            else {
                return;
            };
            let selected = path.to_string_lossy().into_owned();
            let id = rustytext_core::constants::custom_icon_id(&selected);
            let id = match rustytext_core::constants::validate_icon_id(&id).map(|_| id) {
                Ok(id) => id,
                Err(err) => {
                    let _ = view.update(cx, |this, cx| {
                        this.banner = Some(Banner::err(format!("无法使用该图标：{err}")));
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = view.update(cx, |this, cx| {
                if let Some(prompt) = this.draft.prompts.get_mut(index) {
                    prompt.icon = Some(id);
                    this.issues.clear();
                    this.prompt_picker = None;
                    this.banner = Some(Banner::ok("已选择自定义图标；保存后应用到对应按钮"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_installed_apps(&mut self, cx: &mut Context<Self>) {
        if self.installed_apps.is_some() || self.installed_apps_loading {
            return;
        }
        self.installed_apps_loading = true;
        let load = cx.background_spawn(async { crate::installed_apps::installed_apps() });
        cx.spawn(async move |view, cx| {
            let apps = load.await;
            let _ = view.update(cx, |this, cx| {
                this.installed_apps = Some(apps);
                this.installed_apps_loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_installed_apps(&mut self, cx: &mut Context<Self>) {
        self.installed_app_page = 0;
        self.installed_app_open = !self.installed_app_open;
        if self.installed_app_open {
            self.load_installed_apps(cx);
        }
        cx.notify();
    }

    fn add_installed_app(
        &mut self,
        name: &str,
        rule: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.installed_app_open = false;
        let mut rules = self.draft.settings.blacklist.clone();
        if rules.iter().any(|item| item.eq_ignore_ascii_case(&rule)) {
            self.banner = Some(Banner::ok(format!("{name} 已在黑名单中")));
            cx.notify();
            return;
        }
        rules.push(rule);
        let joined = rules.join("; ");
        self.on_field_change("general.blacklist", joined.clone(), cx);
        if let Some(input) = self.inputs.get("general.blacklist") {
            input.update(cx, |state, cx| state.set_value(joined, window, cx));
        }
        self.banner = Some(Banner::ok(format!("已添加 {name} 到黑名单，保存后生效")));
        cx.notify();
    }

    fn apply_import_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = self.import_preview.as_ref() else {
            return;
        };
        if !preview.report.applicable {
            let summary = format_issues(&preview.report.issues);
            self.banner = Some(Banner::err(format!(
                "导入文件存在阻塞问题，未应用：{summary}"
            )));
            cx.notify();
            return;
        }
        let candidate = prepare_for_save(&preview.report.config);
        let summary = preview.report.summary();
        match crate::save_config_from_ui(candidate.clone()) {
            Ok(()) => {
                self.draft = candidate.clone();
                self.apply_appearance(window, cx);
                self.service_catalogs.clear();
                self.custom_editor = None;
                self.custom_selected.clear();
                self.saved = candidate;
                self.import_preview = None;
                self.banner = Some(Banner::ok(format!(
                    "导入已应用并原子保存（{summary}）；快捷方式、识别与动作已即时生效"
                )));
                self.rebuild_inputs(window, cx);
            }
            Err(err) => {
                self.banner = Some(Banner::err(format!("导入保存失败：{err}")));
                cx.notify();
            }
        }
    }

    fn start_deeplink_import(&mut self, url: String, cx: &mut Context<Self>) {
        self.deeplink_import_id = self.deeplink_import_id.wrapping_add(1);
        let request_id = self.deeplink_import_id;
        self.tab = Tab::General;
        self.import_preview = None;
        self.banner = Some(Banner::ok("正在从动作库下载动作配置，请稍候…"));
        cx.notify();

        let fetch_url = url.clone();
        let (send, receive) = tokio::sync::oneshot::channel();
        if std::thread::Builder::new()
            .name("rustytext-deeplink-import".into())
            .spawn(move || {
                let _ = send.send(crate::deeplink::fetch_package_text(&fetch_url));
            })
            .is_err()
        {
            self.banner = Some(Banner::err("无法启动下载任务，请改用「预览下载」手动导入。"));
            cx.notify();
            return;
        }
        cx.spawn(async move |view, cx| {
            let outcome = receive
                .await
                .unwrap_or_else(|_| Err("下载任务已中止，请重试。".into()));
            let _ = view.update(cx, |this, cx| {
                if this.deeplink_import_id != request_id {
                    return;
                }
                this.apply_deeplink_download(&url, outcome, cx);
            });
        })
        .detach();
    }

    fn apply_deeplink_download(
        &mut self,
        url: &str,
        outcome: Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        self.tab = Tab::General;
        let text = match outcome {
            Ok(text) => text,
            Err(err) => {
                self.import_preview = None;
                self.banner = Some(Banner::err(format!(
                    "从链接下载动作配置失败：{err}。可改用动作库「预览下载」下载 JSON 后手动导入。"
                )));
                cx.notify();
                return;
            }
        };
        let mut report = match import_detailed(&text) {
            Ok(report) => report,
            Err(err) => {
                self.import_preview = None;
                self.banner = Some(Banner::err(format!(
                    "动作包 JSON 无法解析：{err}。配置未改动。"
                )));
                cx.notify();
                return;
            }
        };
        if !report.applicable {
            self.import_preview = Some(ImportPreview {
                path: url.to_string(),
                report,
            });
            self.banner = Some(Banner::err(
                "动作包存在阻塞问题，未合并；详情见下方「导入配置」报告，配置未改动。",
            ));
            cx.notify();
            return;
        }

        let merged = crate::preset::merge_preset(&self.saved, &report.config);
        let added = merged.scripts.len().saturating_sub(self.saved.scripts.len())
            + merged
                .searchers
                .len()
                .saturating_sub(self.saved.searchers.len())
            + merged.prompts.len().saturating_sub(self.saved.prompts.len())
            + merged.regexps.len().saturating_sub(self.saved.regexps.len())
            + merged
                .predicates
                .len()
                .saturating_sub(self.saved.predicates.len())
            + merged.models.len().saturating_sub(self.saved.models.len());
        if added == 0 {
            self.import_preview = None;
            self.banner = Some(Banner::ok(
                "动作包中的条目均已存在于当前配置，无需重复导入（同名同 ID 条目已自动跳过）。",
            ));
            cx.notify();
            return;
        }

        report.config = merged;
        self.import_preview = Some(ImportPreview {
            path: url.to_string(),
            report,
        });
        self.banner = Some(Banner::ok(format!(
            "已下载动作包（新增 {added} 个条目，同名 ID 已跳过，不改动你的触发与界面设置）。请向下滚动到「导入配置」核对报告后点击「应用到当前配置并保存」。"
        )));
        cx.notify();
    }

    // -- tab renderers -------------------------------------------------------

    fn general_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let card_listen = card(palette, Theme::global(cx))
            .child(section_title(palette, "运行与划词"))
            .child(settings_subheading(palette, "划词监听"))
            .child(self.toggle_control(
                "toggle-enabled",
                "划词监听",
                self.draft.settings.enabled,
                ToggleTarget::Enabled,
                cx,
            ))
            .child(self.toggle_control(
                "toggle-force",
                "强制获取选区（UIA 失败时走剪贴板回退）",
                self.draft.settings.force_get_selection,
                ToggleTarget::ForceGetSelection,
                cx,
            ))
            .child(self.toggle_control(
                "toggle-ibeam",
                "仅 I-beam 光标触发鼠标手势",
                self.draft.settings.i_beam_cursor,
                ToggleTarget::IBeamCursor,
                cx,
            ))
            .child(self.toggle_control(
                "toggle-fullscreen-saving",
                "全屏时暂停取词（关闭后全屏中也可用）",
                self.draft.settings.fullscreen_power_saving,
                ToggleTarget::FullscreenSaving,
                cx,
            ));

        let card_long_press = card(palette, Theme::global(cx))
            .child(section_title(palette, "长按触发"))
            .child(self.toggle_control(
                "toggle-longpress",
                "长按触发",
                self.draft.settings.long_press,
                ToggleTarget::LongPress,
                cx,
            ))
            .child(self.field_row("general.long_press_duration"))
            .child(self.toggle_control(
                "toggle-longpress-silent-paste",
                "静默触发粘贴",
                self.draft.settings.long_press_silent_paste,
                ToggleTarget::LongPressSilentPaste,
                cx,
            ))
            .child(self.hint(
                "长按时长范围 500–2000 毫秒；启用长按后按住 I-beam 区域触发。开启「静默触发粘贴」后直接粘贴剪贴板内容，不弹出工具栏。",
            ));

        let card_permission = card(palette, Theme::global(cx))
            .child(section_title(palette, "行为权限"))
            .child(self.toggle_control(
                "toggle-autostart",
                "开机自启动",
                self.draft.settings.auto_start,
                ToggleTarget::AutoStart,
                cx,
            ))
            .child(self.toggle_control(
                "toggle-system-tray",
                "在系统托盘显示",
                self.draft.settings.show_in_system_tray,
                ToggleTarget::ShowInSystemTray,
                cx,
            ))
            .child(self.hint("关闭后将移除通知区域图标；设置窗口仍可通过应用启动入口重新打开。"));

        let (cap, path) = match self.history.as_ref() {
            Some(history) => (history.cap(), history.path().display().to_string()),
            None => (0, "（历史存储未初始化）".to_string()),
        };
        let card_history = card(palette, Theme::global(cx))
            .child(section_title(palette, "历史记录"))
            .child(self.field_row("general.history_size"))
            .child(self.hint(&format!(
                "仅保留最近 {} 条；保存在 {}；选区/结果文本不会写入日志。",
                cap, path
            )))
            .child(settings_divider(palette))
            .child(self.history_entries(cx));

        let mut card_blacklist = card(palette, Theme::global(cx))
            .child(section_title(palette, "黑名单"))
            .child(self.field_block("general.blacklist"))
            .child(self.hint(
                "应用黑名单使用路径通配符（* / ?，大小写不敏感），在取词前过滤；网站黑名单暂未接入前台 URL 获取。",
            ))
            .child(
                button_with_icon(
                    palette,
                    "pick-installed-app",
                    AppIcon::Plus,
                    "选择已安装应用…",
                    false,
                )
                .self_start()
                .on_click(cx.listener(|this, _, _, cx| this.toggle_installed_apps(cx))),
            );
        if self.installed_app_open {
            card_blacklist = card_blacklist.child(self.installed_apps_panel(None, cx));
        }

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(card_listen)
            .child(card_long_press)
            .child(card_permission)
            .child(card_blacklist)
            .child(self.config_card(cx))
            .child(card_history)
            .into_any_element()
    }

    fn extension_job(
        &mut self,
        label: &'static str,
        job: impl FnOnce() -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.extension_busy = Some(label);
        self.extension_status = None;
        let (send, receive) = tokio::sync::oneshot::channel();
        if let Err(err) = std::thread::Builder::new()
            .name("rustytext-extension".into())
            .spawn(move || {
                let _ = send.send(job());
            })
        {
            self.extension_busy = None;
            self.extension_status = Some((format!("无法开始操作：{err}"), true));
            cx.notify();
            return;
        }
        cx.spawn(async move |view, cx| {
            let result = receive
                .await
                .unwrap_or_else(|_| Err("扩展操作意外中断。".into()));
            let _ = view.update(cx, |this, cx| {
                this.extension_busy = None;
                this.extension_status = Some(match result {
                    Ok(()) => {
                        this.extension_details_open = crate::editor_jump::installed().is_some();
                        ("操作成功，扩展状态已更新。".into(), false)
                    }
                    Err(err) => (format!("操作失败：{err}"), true),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn pick_extension_package(&mut self, cx: &mut Context<Self>) {
        if self.extension_busy.is_some() {
            return;
        }
        self.extension_status = None;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 RustyText 扩展包（.rtxext）".into()),
        });
        cx.spawn(async move |view, cx| {
            let selected = paths
                .await
                .ok()
                .and_then(|result| result.ok().flatten())
                .and_then(|paths| paths.into_iter().next());
            let _ = view.update(cx, |this, cx| {
                if let Some(path) = selected.filter(|_| this.extension_busy.is_none()) {
                    this.extensions_available_open = false;
                    this.extension_job(
                        "正在安装…",
                        move || crate::third_party_extensions::install_file(&path),
                        cx,
                    );
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn read_ocr_catalog(&mut self, cx: &mut Context<Self>) {
        if self.extension_busy.is_some() {
            return;
        }
        self.extension_busy = Some("正在读取 GitHub 扩展列表…");
        self.extension_status = None;
        let (send, receive) = tokio::sync::oneshot::channel();
        if let Err(err) = std::thread::Builder::new()
            .name("rustytext-ocr-catalog".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| err.to_string())
                    .and_then(|rt| rt.block_on(crate::ocr::read_catalog()));
                let _ = send.send(result);
            })
        {
            self.extension_busy = None;
            self.extension_status = Some((format!("读取失败：{err}"), true));
            cx.notify();
            return;
        }
        cx.spawn(async move |view, cx| {
            let result = receive
                .await
                .unwrap_or_else(|_| Err("读取意外中断。".into()));
            let _ = view.update(cx, |this, cx| {
                this.extension_busy = None;
                match result {
                    Ok(entries) => {
                        this.ocr_catalog = Some(entries);
                        this.extension_status = Some(("已读取截屏取字组件列表。".into(), false));
                    }
                    Err(err) => this.extension_status = Some((format!("读取失败：{err}"), true)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn install_ocr(&mut self, cx: &mut Context<Self>) {
        self.extension_job(
            "正在从 GitHub 下载并安装截屏取字组件…",
            move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| err.to_string())?;
                let entries = rt.block_on(crate::ocr::read_catalog())?;
                let entry = entries
                    .into_iter()
                    .next()
                    .ok_or_else(|| "仓库暂无可用的截屏取字组件。".to_string())?;
                rt.block_on(crate::ocr::download_and_install(entry))?;
                crate::ocr::refresh_shortcut_registration();
                Ok(())
            },
            cx,
        );
    }

    fn toggle_ocr(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.extension_job(
            "正在更新状态…",
            move || {
                crate::ocr::enable(enabled).map_err(|err| err.to_string())?;
                crate::ocr::refresh_shortcut_registration();
                Ok(())
            },
            cx,
        );
    }

    fn uninstall_ocr(&mut self, cx: &mut Context<Self>) {
        self.extension_job(
            "正在卸载截屏取字组件…",
            move || {
                crate::ocr::uninstall().map_err(|err| err.to_string())?;
                crate::ocr::refresh_shortcut_registration();
                Ok(())
            },
            cx,
        );
    }

    fn select_ocr_engine(
        &mut self,
        engine: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::ocr::set_engine(engine);
        self.set_draft_field("extensions.ocr_engine", engine.to_string(), window, cx);
        cx.notify();
    }

    fn read_rapidocr_catalog(&mut self, cx: &mut Context<Self>) {
        if self.extension_busy.is_some() {
            return;
        }
        self.extension_busy = Some("正在读取 GitHub 扩展列表…");
        self.extension_status = None;
        let (send, receive) = tokio::sync::oneshot::channel();
        if let Err(err) = std::thread::Builder::new()
            .name("rustytext-rapidocr-catalog".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| err.to_string())
                    .and_then(|rt| rt.block_on(crate::ocr::rapid_package::read_catalog()));
                let _ = send.send(result);
            })
        {
            self.extension_busy = None;
            self.extension_status = Some((format!("读取失败：{err}"), true));
            cx.notify();
            return;
        }
        cx.spawn(async move |view, cx| {
            let result = receive
                .await
                .unwrap_or_else(|_| Err("读取意外中断。".into()));
            let _ = view.update(cx, |this, cx| {
                this.extension_busy = None;
                match result {
                    Ok(entries) => {
                        this.rapidocr_catalog = Some(entries);
                        this.extension_status = Some(("已读取 RapidOCR 组件列表。".into(), false));
                    }
                    Err(err) => this.extension_status = Some((format!("读取失败：{err}"), true)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn install_rapidocr(&mut self, cx: &mut Context<Self>) {
        self.extension_job(
            "正在从 GitHub 下载并安装 RapidOCR 引擎…",
            move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| err.to_string())?;
                let entries = rt.block_on(crate::ocr::rapid_package::read_catalog())?;
                let entry = entries
                    .into_iter()
                    .next()
                    .ok_or_else(|| "仓库暂无可用的 RapidOCR 引擎包。".to_string())?;
                rt.block_on(crate::ocr::rapid_package::download_and_install(entry))?;
                let _ = crate::ocr::rapid_package::probe();
                crate::ocr::set_engine("rapidocr");
                crate::ocr::refresh_shortcut_registration();
                Ok(())
            },
            cx,
        );
    }

    fn toggle_rapidocr(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.extension_job(
            "正在更新 RapidOCR 状态…",
            move || {
                crate::ocr::rapid_package::enable(enabled).map_err(|err| err.to_string())?;
                crate::ocr::refresh_shortcut_registration();
                Ok(())
            },
            cx,
        );
    }

    fn uninstall_rapidocr(&mut self, cx: &mut Context<Self>) {
        self.extension_job(
            "正在卸载 RapidOCR 引擎…",
            move || {
                crate::ocr::rapid_package::uninstall().map_err(|err| err.to_string())?;
                crate::ocr::set_engine("winrt");
                crate::ocr::refresh_shortcut_registration();
                Ok(())
            },
            cx,
        );
    }

    /// OCR capture card on the extensions tab: install state, toggle,
    /// uninstall and the global shortcut field.
    fn ocr_extension_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let busy = self.extension_busy.is_some();
        let mut card = card(palette, Theme::global(cx)).child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(section_title(palette, "截屏取字（OCR）"))
                .child(self.hint("按住快捷键框选屏幕区域，识别结果以原位文字层呈现；可对选中的文字执行划词动作，全程只读、不会写回原窗口。")),
        );
        if let Some(info) = crate::ocr::installed() {
            let state = if info.enabled { "已启用" } else { "已禁用" };
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{state} · 组件版本 {}", info.version)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                Button::new("toggle-ocr")
                                    .label(if info.enabled { "禁用" } else { "启用" })
                                    .when(info.enabled, |button| button.primary())
                                    .when(!info.enabled, |button| button.outline())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_ocr(!info.enabled, cx);
                                    })),
                            )
                            .child(
                                Button::new("remove-ocr")
                                    .ghost()
                                    .label("卸载")
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ocr_confirm_uninstall = true;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
            if self.ocr_confirm_uninstall {
                card = card
                    .child(self.hint("卸载仅移除截屏取字组件文件；设置中的快捷键配置会保留。"))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new("confirm-ocr-removal")
                                    .outline()
                                    .label("确认卸载")
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ocr_confirm_uninstall = false;
                                        this.uninstall_ocr(cx);
                                    })),
                            )
                            .child(
                                Button::new("cancel-ocr-removal")
                                    .ghost()
                                    .label("取消")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ocr_confirm_uninstall = false;
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            let ocr_recording = self.capture_target == CaptureTarget::OcrHotkey
                && self.capture.is_some();
            card = card
                .child(self.field_row("extensions.ocr_shortcut"))
                .child(
                    div().flex().items_center().gap_2().child(
                        Button::new("record-ocr-hotkey")
                            .outline()
                            .label(if ocr_recording { "取消录入" } else { "录入快捷键" })
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.capture_target == CaptureTarget::OcrHotkey
                                    && this.capture.is_some()
                                {
                                    this.cancel_capture(cx);
                                } else {
                                    this.start_capture(CaptureTarget::OcrHotkey, window, cx);
                                }
                            })),
                    ),
                )
                .child(self.hint("点击「录入快捷键」后直接按键：支持 F1–F24 单键，或 Ctrl / Alt / Shift / Win + 任意键；Esc 取消录入。留空则不注册快捷键，仍可通过托盘菜单「截屏取字」使用。"));
            if ocr_recording {
                if let Some(panel) = self.capture_panel(cx) {
                    card = card.child(panel);
                }
            }
        } else {
            card = card
                .child(self.hint("组件使用 Windows 系统自带 OCR（Windows.Media.Ocr）识别文字，安装包从 GitHub 下载并校验 sha256。"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(match &self.ocr_catalog {
                                    Some(entries) => format!(
                                        "仓库组件版本 {}",
                                        entries
                                            .first()
                                            .map(|e| e.version.as_str())
                                            .unwrap_or("未知")
                                    ),
                                    None => "尚未读取仓库列表".to_string(),
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new("read-ocr-catalog")
                                        .outline()
                                        .label(if self.ocr_catalog.is_none() {
                                            "读取列表"
                                        } else {
                                            "刷新列表"
                                        })
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.read_ocr_catalog(cx);
                                        })),
                                )
                                .child(
                                    Button::new("install-ocr")
                                        .primary()
                                        .label("下载并安装")
                                        .disabled(busy || self.ocr_catalog.is_none())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.install_ocr(cx);
                                        })),
                                ),
                        ),
                );
        }
        card.into_any_element()
    }

    /// Optional RapidOCR engine card: engine switch and one-click download.
    fn rapidocr_engine_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let busy = self.extension_busy.is_some();
        let active = crate::ocr::engine();
        let rapid = crate::ocr::rapid_package::installed();
        let mut card = card(palette, Theme::global(cx)).child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(section_title(palette, "识别引擎（可选）"))
                .child(self.hint("RapidOCR 基于 PP-OCRv4 ONNX 模型，本地离线识别中英混排文字；与 Windows 自带 OCR 可随时切换，按需下载安装。")),
        );
        card = card.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("engine-winrt")
                        .label("Windows 自带 OCR")
                        .when(active == crate::ocr::Engine::Winrt, |button| button.primary())
                        .when(active != crate::ocr::Engine::Winrt, |button| button.outline())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.select_ocr_engine("winrt", window, cx);
                        })),
                )
                .child(
                    Button::new("engine-rapidocr")
                        .label("RapidOCR")
                        .when(active == crate::ocr::Engine::RapidOcr, |button| button.primary())
                        .when(active != crate::ocr::Engine::RapidOcr, |button| button.outline())
                        .disabled(busy || rapid.as_ref().is_none_or(|info| !info.enabled))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.select_ocr_engine("rapidocr", window, cx);
                        })),
                ),
        );
        if let Some(info) = rapid {
            let state = if info.enabled { "已启用" } else { "已禁用" };
            card = card
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(format!("{state} · 引擎版本 {}", info.version)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .flex_shrink_0()
                                .child(
                                    Button::new("toggle-rapidocr")
                                        .label(if info.enabled { "禁用" } else { "启用" })
                                        .disabled(busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_rapidocr(!info.enabled, cx);
                                        })),
                                )
                                .child(
                                    Button::new("remove-rapidocr")
                                        .ghost()
                                        .label("卸载")
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.rapidocr_confirm_uninstall = true;
                                            cx.notify();
                                        })),
                                ),
                        ),
                );
            if self.rapidocr_confirm_uninstall {
                card = card
                    .child(self.hint("卸载仅移除 RapidOCR 引擎与模型文件；偏好设置会回退到 Windows 自带 OCR。"))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new("confirm-rapidocr-removal")
                                    .outline()
                                    .label("确认卸载")
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.rapidocr_confirm_uninstall = false;
                                        this.uninstall_rapidocr(cx);
                                    })),
                            )
                            .child(
                                Button::new("cancel-rapidocr-removal")
                                    .ghost()
                                    .label("取消")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.rapidocr_confirm_uninstall = false;
                                        cx.notify();
                                    })),
                            ),
                    );
            }
        } else {
            card = card
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(match &self.rapidocr_catalog {
                                    Some(entries) => format!(
                                        "仓库引擎版本 {}",
                                        entries
                                            .first()
                                            .map(|e| e.version.as_str())
                                            .unwrap_or("未知")
                                    ),
                                    None => "尚未读取仓库列表".to_string(),
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new("read-rapidocr-catalog")
                                        .outline()
                                        .label(if self.rapidocr_catalog.is_none() {
                                            "读取列表"
                                        } else {
                                            "刷新列表"
                                        })
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.read_rapidocr_catalog(cx);
                                        })),
                                )
                                .child(
                                    Button::new("install-rapidocr")
                                        .primary()
                                        .label("下载并安装 RapidOCR")
                                        .disabled(busy || self.rapidocr_catalog.is_none())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_draft_field(
                                                "extensions.ocr_engine",
                                                "rapidocr".to_string(),
                                                window,
                                                cx,
                                            );
                                            this.install_rapidocr(cx);
                                        })),
                                ),
                        ),
                );
        }
        card.into_any_element()
    }

    fn read_extension_catalog(&mut self, cx: &mut Context<Self>) {
        if self.extension_busy.is_some() {
            return;
        }
        self.extension_busy = Some("正在读取 GitHub 扩展列表…");
        self.extension_status = None;
        let (send, receive) = tokio::sync::oneshot::channel();
        if let Err(err) = std::thread::Builder::new()
            .name("rustytext-extension-catalog".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| err.to_string())
                    .and_then(|rt| rt.block_on(crate::editor_jump::read_catalog()));
                let _ = send.send(result);
            })
        {
            self.extension_busy = None;
            self.extension_status = Some((format!("读取失败：{err}"), true));
            cx.notify();
            return;
        }
        cx.spawn(async move |view, cx| {
            let result = receive
                .await
                .unwrap_or_else(|_| Err("读取意外中断。".into()));
            let _ = view.update(cx, |this, cx| {
                this.extension_busy = None;
                match result {
                    Ok((entries, warning)) => {
                        this.extension_catalog = Some(entries);
                        this.extension_status = warning.map(|message| (message, true));
                    }
                    Err(err) => this.extension_status = Some((format!("读取失败：{err}"), true)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn third_party_extension_row(
        &self,
        info: crate::third_party_extensions::Info,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::third_party_extensions as local;
        let palette = self.palette;
        let details = self.third_party_details.as_deref() == Some(info.id.as_str());
        let removing = self.third_party_remove.as_deref() == Some(info.id.as_str());
        let id = info.id.clone();
        let toggle_id = id.clone();
        let remove_id = id.clone();
        let confirm_id = id.clone();
        let enabled = info.enabled;
        let icon = |key: &str, label: &'static str, glyph: AppIcon, disabled| {
            Button::new(SharedString::from(format!("third-party-{key}-{id}")))
                .ghost()
                .size(px(32.0))
                .px_0()
                .tooltip(label)
                .accessibility_label(label)
                .disabled(disabled)
                .child(glyph.svg(17.0, rgb(palette.text)))
        };
        let details_id = id.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(section_title(palette, &info.name))
                            .child(self.hint(&format!(
                                "{} · {} · 本地扩展",
                                if enabled { "已启用" } else { "已禁用" },
                                info.version
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                icon("details", "扩展详情", AppIcon::More, false)
                                    .aria_selected(details)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.third_party_details =
                                            (!details).then(|| details_id.clone());
                                        cx.notify();
                                    })),
                            )
                            .child(
                                icon(
                                    "toggle",
                                    if enabled {
                                        "禁用扩展"
                                    } else {
                                        "启用扩展"
                                    },
                                    if enabled {
                                        AppIcon::Check
                                    } else {
                                        AppIcon::Plus
                                    },
                                    busy,
                                )
                                .aria_selected(enabled)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        let id = toggle_id.clone();
                                        this.extension_job(
                                            "正在更新状态…",
                                            move || local::set_enabled(&id, !enabled),
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(icon("remove", "卸载扩展", AppIcon::Trash, busy).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.third_party_remove =
                                        (!removing).then(|| remove_id.clone());
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .when(details, |row| {
                row.child(self.hint(&format!(
                    "扩展 ID：{id} · {} 项识别 · {} 项动作",
                    info.recognitions, info.actions
                )))
                .child(self.hint(
                    "启用后可在「识别」和「动作」的「扩展」分组选择可用条目。此类扩展仅处理文本。",
                ))
            })
            .when(removing, |row| {
                row.child(self.hint("卸载后，引用此扩展的规则会保留，但不再触发。"))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new(SharedString::from(format!(
                                    "third-party-confirm-{id}"
                                )))
                                .outline()
                                .label("确认卸载")
                                .disabled(busy)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        let id = confirm_id.clone();
                                        this.third_party_remove = None;
                                        this.extension_job(
                                            "正在卸载…",
                                            move || local::uninstall(&id),
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                Button::new(SharedString::from(format!("third-party-cancel-{id}")))
                                    .ghost()
                                    .label("取消")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.third_party_remove = None;
                                        cx.notify();
                                    })),
                            ),
                    )
            })
            .into_any_element()
    }

    fn extensions_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        use crate::editor_jump as extension;
        let palette = self.palette;
        let installed = extension::installed();
        let busy = self.extension_busy.is_some();
        let show_available = self.extensions_available_open;
        let tab =
            |id, label, selected| Button::new(id).ghost().label(label).aria_selected(selected);
        let icon_button = |id, label, icon: AppIcon, disabled| {
            Button::new(id)
                .ghost()
                .size(px(32.0))
                .px_0()
                .tooltip(label)
                .accessibility_label(label)
                .disabled(disabled)
                .child(icon.svg(17.0, rgb(palette.text)))
        };
        let mut content =
            card(palette, Theme::global(cx)).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(section_title(palette, "扩展管理"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                tab("extensions-show-installed", "已安装", !show_available)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.extensions_available_open = false;
                                        this.extension_confirm_uninstall = false;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                tab("extensions-show-available", "可安装", show_available)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.extensions_available_open = true;
                                        this.extension_confirm_uninstall = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        if show_available {
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        self.hint("点击「读取列表」，从 RustyText 的 GitHub 仓库获取可安装扩展。"),
                    )
                    .child(
                        Button::new("read-extension-list")
                            .outline()
                            .label(
                                if self.extension_catalog.is_none()
                                    && self
                                        .extension_status
                                        .as_ref()
                                        .is_some_and(|(_, failed)| *failed)
                                {
                                    "重试"
                                } else {
                                    "读取列表"
                                },
                            )
                            .disabled(busy)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.read_extension_catalog(cx)),
                            ),
                    ),
            );
            if let Some(entries) = &self.extension_catalog {
                if entries.is_empty() {
                    content = content.child(self.hint("仓库暂无适用于当前版本和架构的扩展。"));
                } else if installed.is_some() {
                    content = content
                        .child(self.hint("跳到编辑器已安装；如需安装其他版本，请先卸载当前扩展。"));
                } else {
                    for entry in entries {
                        let download = entry.clone();
                        content = content.child(
                            div().flex().items_center().justify_between().gap_3()
                                .child(div().flex().flex_col().gap_1()
                                    .child(section_title(palette, &entry.name))
                                    .child(div().text_xs().text_color(rgb(palette.muted))
                                        .child(format!("版本 {} · GitHub", entry.version))))
                                .child(div().flex().items_center().gap_1().flex_shrink_0()
                                    .child(icon_button("available-extension-details", "扩展详情", AppIcon::More, false)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.extension_details_open = !this.extension_details_open;
                                            cx.notify();
                                        })))
                                    .child(icon_button("download-extension", "下载并安装", AppIcon::Import, busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let download = download.clone();
                                            this.extension_job("正在从 GitHub 下载并安装…", move || {
                                                let rt = tokio::runtime::Builder::new_current_thread()
                                                    .enable_all().build().map_err(|err| err.to_string())?;
                                                rt.block_on(extension::download_and_install(download))
                                            }, cx);
                                        })))),
                        );
                        if self.extension_details_open {
                            content = content.child(self.hint(&entry.description));
                        }
                    }
                }
            }
        } else if let Some(info) = installed {
            let state = if info.enabled {
                "已启用"
            } else {
                "已禁用"
            };
            let source = if info.legacy {
                "旧版安装包"
            } else {
                extension::VERSION
            };
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(section_title(palette, "跳到编辑器"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child(format!("{state} · {source}")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                icon_button(
                                    "installed-extension-details",
                                    "扩展详情",
                                    AppIcon::More,
                                    false,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.extension_details_open = !this.extension_details_open;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                icon_button(
                                    "toggle-extension",
                                    if info.enabled {
                                        "禁用扩展"
                                    } else {
                                        "启用扩展"
                                    },
                                    if info.enabled {
                                        AppIcon::Check
                                    } else {
                                        AppIcon::Plus
                                    },
                                    busy,
                                )
                                .aria_selected(info.enabled)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.extension_job(
                                            "正在更新状态…",
                                            move || {
                                                extension::set_enabled(!info.enabled)
                                                    .map_err(|err| err.to_string())
                                            },
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                icon_button("remove-extension", "卸载扩展", AppIcon::Trash, busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.extension_confirm_uninstall =
                                            !this.extension_confirm_uninstall;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
            if self.extension_confirm_uninstall {
                content = content
                    .child(self.hint("卸载仅移除扩展文件；编辑器和项目目录设置会保留。"))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new("confirm-extension-removal")
                                    .outline()
                                    .label("确认卸载")
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.extension_confirm_uninstall = false;
                                        this.extension_job(
                                            "正在卸载…",
                                            || {
                                                extension::uninstall()
                                                    .map_err(|err| err.to_string())
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("cancel-extension-removal")
                                    .ghost()
                                    .label("取消")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.extension_confirm_uninstall = false;
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            if self.extension_details_open {
                content = content.child(self.editor_jump_details(cx));
                let enabled = self.draft.settings.editor_jump_toolbar_auto_add;
                content = content.child(div().flex().items_center().justify_between().gap_3()
                    .child(div().flex().flex_col().gap_1()
                        .child(section_title(palette, "拖拽工具栏自动追加"))
                        .child(div().text_xs().text_color(rgb(palette.muted))
                            .child("自动识别文件位置并追加跳转按钮；关闭后仍可在规则中绑定扩展动作。")))
                    .child(Button::new("toggle-editor-jump-toolbar-auto-add")
                        .label(if enabled { "已开启" } else { "已关闭" })
                        .aria_selected(enabled)
                        .when(enabled, |button| button.primary())
                        .when(!enabled, |button| button.outline())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.draft.settings.editor_jump_toolbar_auto_add = !this.draft.settings.editor_jump_toolbar_auto_add;
                            this.issues.clear();
                            this.banner = None;
                            cx.notify();
                        }))));
            }
        } else if crate::third_party_extensions::installed().is_empty() {
            content = content.child(self.hint(
                "当前没有已安装扩展。可切换到「可安装」下载，或在高级设置中安装本地扩展包。",
            ));
        }
        if !show_available {
            for info in crate::third_party_extensions::installed() {
                content = content.child(self.third_party_extension_row(info, busy, cx));
            }
        }
        content = content.child(
            self.hint("如果希望增加内置功能之外的文本识别或处理动作，可以自行添加第三方扩展。"),
        );

        let mut advanced = card(palette, Theme::global(cx)).child(
            Button::new("extensions-advanced")
                .ghost()
                .w_full()
                .justify_start()
                .child(
                    if self.extensions_advanced_open {
                        AppIcon::ChevronDown
                    } else {
                        AppIcon::ChevronRight
                    }
                    .svg(16.0, rgb(palette.muted)),
                )
                .label("高级设置")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.extensions_advanced_open = !this.extensions_advanced_open;
                    cx.notify();
                })),
        );
        if self.extensions_advanced_open {
            advanced = advanced
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            button_with_icon(
                                palette,
                                "extension-github",
                                AppIcon::GitHub,
                                "GitHub 下载页",
                                false,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !crate::platform::open_target(extension::DOWNLOAD_PAGE) {
                                    this.extension_status =
                                        Some(("无法打开 GitHub 下载页。".into(), true));
                                    cx.notify();
                                }
                            })),
                        )
                        .child(
                            Button::new("extension-local")
                                .outline()
                                .label("安装本地扩展包…")
                                .child(AppIcon::FolderOpen.svg(16.0, rgb(palette.text)))
                                .disabled(busy)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.pick_extension_package(cx)),
                                ),
                        ),
                )
                .child(
                    self.hint("仅从可信来源选择 .rtxext 文件。扩展启用后会通过辅助程序执行跳转。"),
                );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when_some(self.extension_busy, |body, label| {
                body.child(self.hint(label))
            })
            .when_some(self.extension_status.as_ref(), |body, (label, failed)| {
                body.child(
                    div()
                        .text_sm()
                        .text_color(rgb(if *failed {
                            palette.error
                        } else {
                            palette.text_soft
                        }))
                        .child(label.clone()),
                )
            })
            .child(content)
            .child(self.ocr_extension_card(cx))
            .child(self.rapidocr_engine_card(cx))
            .child(advanced)
            .into_any_element()
    }

    fn editor_jump_details(&self, cx: &Context<Self>) -> AnyElement {
        let palette = self.palette;
        let card_editor = div().flex().flex_col().gap_3();
        let auto_select = self.draft.settings.automatically_select_editor();
        let auto_button = Button::new("toggle-editor-auto-select")
            .label(if auto_select {
                "自动选择：已开启"
            } else {
                "自动选择：已关闭"
            })
            .aria_selected(auto_select);
        let auto_button = if auto_select {
            auto_button.primary()
        } else {
            auto_button.outline()
        };
        card_editor
            .child(self.hint(
                "用鼠标拖选 文件:行[:列]（例如 Program.cs:10:27），再点击工具栏的「跳到编辑器」。相对路径优先从划词来源定位；识别不到时使用下方设置的项目目录。",
            ))
            .child(self.field_row("general.editor_project_path"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .self_start()
                    .child(
                        button_with_icon(
                            palette,
                            "pick-editor-project",
                            AppIcon::FolderOpen,
                            "选择项目目录…",
                            false,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.pick_editor_project(window, cx))),
                    )
                    .child(
                        button(palette, "clear-editor-project", "清除", false).on_click(
                            cx.listener(|this, _, window, cx| this.clear_editor_project(window, cx)),
                        ),
                    ),
            )
            .child(self.field_row_with_state("general.editor_code_path", auto_select))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .self_start()
                    .child(auto_button.on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_jump_editor_mode(cx);
                    })))
                    .child(
                        Button::new("pick-editor-code")
                            .label("选择编辑器…")
                            .outline()
                            .disabled(auto_select)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_jump_editor(window, cx);
                            })),
                    ),
            )
            .child(self.hint(if auto_select {
                "跳转时优先使用受支持的来源编辑器，再查找常见安装目录。关闭自动选择后可手动指定。"
            } else {
                "输入或浏览选择目标编辑器的程序路径。"
            }))
            .into_any_element()
    }

    /// The history card owns the list, including its empty state and row actions.
    fn history_entries(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let entries = match self.history.as_ref() {
            Some(history) => history.entries(),
            None => Vec::new(),
        };
        if entries.is_empty() {
            return self.hint("暂无历史记录。在规则中开启历史记录并触发动作后，记录会出现在这里。");
        }
        let mut container = div().flex().flex_col().gap_3().child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.muted))
                        .child(format!("共 {} 条", entries.len())),
                )
                .child(
                    button_with_icon(palette, "history-clear", AppIcon::Clear, "清空历史", false)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(history) = this.history.as_ref() {
                                let _ = history.clear();
                                this.banner = Some(Banner::ok("历史记录已清空并持久化"));
                            }
                            cx.notify();
                        })),
                ),
        );
        for (index, entry) in entries.iter().enumerate() {
            let copy_text = entry.result.clone().unwrap_or_default();
            let remove_id = entry.id.clone();
            let meta = format!(
                "#{:02}  {}  {}  动作：{}",
                index + 1,
                rustytext_core::shortcut::format_shortcut(&entry.shortcut),
                entry.datetime,
                entry.action_label.clone().unwrap_or_default()
            );
            let selection_preview = preview_text(&entry.selection, 240);
            let result_preview = preview_text(entry.result.as_deref().unwrap_or(""), 240);
            let row = div()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .child(settings_divider(palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(meta),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(
                                    button_with_icon(
                                        palette,
                                        format!("history-copy-{index}"),
                                        AppIcon::Copy,
                                        "复制结果",
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            let result =
                                                crate::platform::clipboard::set_clipboard_text(
                                                    &copy_text,
                                                );
                                            this.banner = Some(match result {
                                                Ok(()) => Banner::ok("已复制历史结果到剪贴板"),
                                                Err(err) => Banner::err(format!("复制失败：{err}")),
                                            });
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    button_with_icon(
                                        palette,
                                        format!("history-del-{index}"),
                                        AppIcon::Trash,
                                        "删除",
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            if let Some(history) = this.history.as_ref() {
                                                let _ = history.remove(&remove_id);
                                                this.banner = Some(Banner::ok("已删除该历史记录"));
                                            }
                                            cx.notify();
                                        },
                                    )),
                                ),
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.text_soft))
                        .child(format!("选区：{selection_preview}")),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.text_soft))
                        .child(format!("结果：{result_preview}")),
                );
            container = container.child(row);
        }
        container.into_any_element()
    }

    /// Appearance mode, followed by the toolbar and result popup settings.
    fn appearance_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let s = self.draft.settings.clone();
        let open = self.appearance_picker;

        let mut toolbar_card = card(palette, Theme::global(cx))
            .child(section_title(palette, "工具栏设置"))
            .child(self.appearance_select(
                "appearance-action-count",
                "最大动作数量",
                Some("控制工具栏最多显示的动作数，0 为菜单模式"),
                s.toolbar_action_count.to_string(),
                AppearancePicker::ActionCount,
                cx,
            ));
        if open == Some(AppearancePicker::ActionCount) {
            toolbar_card =
                toolbar_card.child(self.appearance_picker_panel(AppearancePicker::ActionCount, cx));
        }
        toolbar_card = toolbar_card
            .child(appearance_divider(palette))
            .child(self.slider_row(
                "toolbar.size",
                "工具栏大小",
                format!("{}%", s.toolbar_scale),
                Some("按缩放比例连续调节工具栏尺寸，100% 为默认大小"),
                &["60%", "100%", "200%"],
                false,
            ));
        toolbar_card =
            toolbar_card
                .child(appearance_divider(palette))
                .child(self.appearance_select(
                    "appearance-toolbar-position",
                    "出现位置",
                    None,
                    toolbar_position_label(s.toolbar_position).to_string(),
                    AppearancePicker::ToolbarPosition,
                    cx,
                ));
        if open == Some(AppearancePicker::ToolbarPosition) {
            toolbar_card = toolbar_card
                .child(self.appearance_picker_panel(AppearancePicker::ToolbarPosition, cx));
        }
        toolbar_card = toolbar_card
            .child(appearance_divider(palette))
            .child(self.slider_row(
                "toolbar.offset_x",
                "出现位置 X 轴偏移",
                format!("{}px", s.toolbar_position_offset_x),
                Some("正值向右偏移，负值向左偏移"),
                &["-200px", "0px", "200px"],
                false,
            ))
            .child(appearance_divider(palette))
            .child(self.slider_row(
                "toolbar.offset_y",
                "出现位置 Y 轴偏移",
                format!("{}px", s.toolbar_position_offset_y),
                Some("正值沿出现方向向外偏移，负值反向偏移"),
                &["-200px", "0px", "200px"],
                false,
            ))
            .child(appearance_divider(palette))
            .child(self.slider_row(
                "toolbar.corner_radius",
                "圆角半径",
                format!("{}px", s.effective_toolbar_corner_radius()),
                Some(if s.use_unified_corner_radius {
                    "当前使用统一圆角；关闭后可单独调整"
                } else {
                    "调整工具栏圆角大小，单位为像素"
                }),
                &["0px", "8px", "16px", "24px"],
                s.use_unified_corner_radius,
            ))
            .child(appearance_divider(palette))
            .child(self.slider_row(
                "toolbar.opacity",
                "透明度",
                format!("{}%", s.toolbar_opacity),
                Some("调整工具栏背景透明度，数值越低越透明"),
                &["10%", "55%", "100%"],
                false,
            ))
            .child(appearance_divider(palette))
            .child(self.appearance_select(
                "appearance-toolbar-animation",
                "出现动画",
                None,
                toolbar_animation_label(s.toolbar_animation).to_string(),
                AppearancePicker::Animation,
                cx,
            ));
        if open == Some(AppearancePicker::Animation) {
            toolbar_card =
                toolbar_card.child(self.appearance_picker_panel(AppearancePicker::Animation, cx));
        }
        toolbar_card = toolbar_card
            .child(appearance_divider(palette))
            .child(self.slider_row(
                "toolbar.animation_duration",
                "出现动画时长",
                format!("{}ms", s.toolbar_animation_duration),
                None,
                &["50ms", "175ms", "300ms"],
                s.toolbar_animation == ToolbarAnimation::None,
            ))
            .child(appearance_divider(palette))
            .child(self.appearance_toggle_row(
                "toggle-show-text",
                "按钮显示文字",
                "关闭后按钮只显示矢量图标，鼠标悬停时显示动作名称",
                s.toolbar_show_text,
                ToggleTarget::ToolbarShowText,
                cx,
            ))
            .child(appearance_divider(palette))
            .child(self.appearance_toggle_row(
                "toggle-autohide",
                "自动隐藏",
                "无操作一段时间后自动隐藏工具栏",
                s.toolbar_auto_hide,
                ToggleTarget::ToolbarAutoHide,
                cx,
            ))
            .child(appearance_divider(palette))
            .child(self.slider_row(
                "toolbar.auto_hide_delay",
                "自动隐藏延时",
                format!("{}s", s.toolbar_auto_hide_delay),
                None,
                &["1s", "4s", "7s", "10s"],
                !s.toolbar_auto_hide,
            ))
            .child(appearance_divider(palette))
            .child(self.appearance_toggle_row(
                "toggle-hide-scroll",
                "滚轮滚动时隐藏",
                "鼠标滚轮滚动时隐藏工具栏",
                s.toolbar_hide_on_scroll,
                ToggleTarget::ToolbarHideOnScroll,
                cx,
            ))
            .child(self.hint(
                "工具栏大小、圆角半径、透明度与位置在保存后立即生效；出现动画参数当前版本仅保存。",
            ));

        let app_icon_card = card(palette, Theme::global(cx))
            .child(section_title(palette, "应用图标"))
            .child(div().text_sm().text_color(rgb(palette.text)).child(
                if s.app_icon_path.is_empty() {
                    "默认（内置图标）".to_string()
                } else {
                    s.app_icon_path.clone()
                },
            ))
            .child(self.hint(
                "选择本地 ICO 图标作为托盘图标；保存后立即生效。恢复默认会重新使用内置图标。",
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .self_start()
                    .child(
                        button_with_icon(
                            palette,
                            "pick-app-icon",
                            AppIcon::FolderOpen,
                            "选择 ICO 图标…",
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.pick_app_icon(cx))),
                    )
                    .child(
                        button(palette, "clear-app-icon", "恢复默认", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                if !this.draft.settings.app_icon_path.is_empty() {
                                    this.clear_app_icon(cx);
                                }
                            },
                        )),
                    ),
            );

        let popup_card = card(palette, Theme::global(cx))
            .child(section_title(palette, "弹窗设置"))
            .child(self.slider_row(
                "popup.corner_radius",
                "圆角半径",
                format!("{}px", s.effective_popup_corner_radius()),
                Some(if s.use_unified_corner_radius {
                    "当前使用统一圆角；关闭后可单独调整"
                } else {
                    "调整弹窗圆角大小，单位为像素"
                }),
                &["0px", "8px", "16px", "24px"],
                s.use_unified_corner_radius,
            ))
            .child(appearance_divider(palette))
            .child(self.slider_row(
                "popup.opacity",
                "透明度",
                format!("{}%", s.popup_opacity),
                Some("调整弹窗背景透明度，数值越低越透明"),
                &["10%", "55%", "100%"],
                false,
            ))
            .child(appearance_divider(palette))
            .child(self.slider_row(
                "popup.font_size",
                "字号",
                format!("{}px", s.popup_font_size),
                Some("调整弹窗结果内容的字体大小"),
                &["12px", "14px", "16px", "18px"],
                false,
            ))
            .child(appearance_divider(palette))
            .child(self.appearance_toggle_row(
                "toggle-popup-wrap",
                "自动换行",
                "非 AI 对话的弹窗结果超出宽度时自动换行",
                s.popup_line_wrapping,
                ToggleTarget::PopupLineWrapping,
                cx,
            ))
            .child(self.hint("AI 对话、翻译、内置文本处理与脚本的弹窗结果都会打开通用结果弹窗（支持复制、置顶、查看原文等），并应用圆角、透明度和字号设置。"));

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.appearance_mode_card(cx))
            .child(toolbar_card)
            .child(app_icon_card)
            .child(popup_card)
            .into_any_element()
    }

    fn appearance_mode_card(&self, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let mut choices = div().flex().gap_1().flex_shrink_0();
        for (mode, id, label) in [
            (AppearanceMode::System, "theme-system", "跟随系统"),
            (AppearanceMode::Light, "theme-light", "浅色"),
            (AppearanceMode::Dark, "theme-dark", "深色"),
        ] {
            let selected = self.draft.settings.appearance_mode == mode;
            let choice = Button::new(id).label(label).aria_selected(selected);
            let choice = if selected {
                choice.primary()
            } else {
                choice.outline()
            };
            choices = choices.child(choice.on_click(cx.listener(move |view, _, window, cx| {
                view.preview_appearance(mode, window, cx);
            })));
        }
        card(palette, Theme::global(cx))
            .child(section_title(palette, "界面主题"))
            .child(setting_row(
                palette,
                "主题模式",
                Some("设置窗口即时预览，保存后应用到划词工具栏和结果弹窗。"),
                choices.into_any_element(),
            ))
            .child(appearance_divider(palette))
            .child(self.appearance_toggle_row(
                "toggle-unified-corners",
                "统一圆角",
                "设置界面即时预览，保存后应用到划词工具栏和结果弹窗。",
                self.draft.settings.use_unified_corner_radius,
                ToggleTarget::UnifiedCornerRadius,
                cx,
            ))
            .child(appearance_divider(palette))
            .child(self.slider_row(
                "appearance.settings_corner_radius",
                "设置界面圆角",
                format!(
                    "{}px",
                    self.draft.settings.effective_settings_corner_radius()
                ),
                Some(if self.draft.settings.use_unified_corner_radius {
                    "当前使用统一圆角；关闭后可单独调整"
                } else {
                    "调整设置窗口卡片与控件圆角，单位为像素"
                }),
                &["0px", "8px", "16px", "24px"],
                self.draft.settings.use_unified_corner_radius,
            ))
            .when(self.draft.settings.use_unified_corner_radius, |card| {
                card.child(appearance_divider(palette))
                    .child(self.slider_row(
                        "appearance.unified_corner_radius",
                        "统一圆角半径",
                        format!("{}px", self.draft.settings.unified_corner_radius),
                        Some("同时应用于设置界面、工具栏与弹窗；0px 为直角。"),
                        &["0px", "8px", "16px", "24px"],
                        false,
                    ))
            })
    }

    fn appearance_select(
        &self,
        id: &'static str,
        label: &'static str,
        hint: Option<&'static str>,
        value: String,
        kind: AppearancePicker,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = self.palette;
        let open = self.appearance_picker == Some(kind);
        let control = div()
            .w(px(220.0))
            .flex_shrink_0()
            .child(self.choice_cell(
                id,
                value,
                open,
                true,
                move |this, _, cx| {
                    this.appearance_picker = if this.appearance_picker == Some(kind) {
                        None
                    } else {
                        Some(kind)
                    };
                    cx.notify();
                },
                cx,
            ))
            .into_any_element();
        setting_row(palette, label, hint, control)
    }

    fn appearance_toggle_row(
        &self,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
        value: bool,
        target: ToggleTarget,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = self.palette;
        let control = switch(palette, id, value)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.apply_toggle(target);
                if matches!(target, ToggleTarget::UnifiedCornerRadius) {
                    this.apply_corner_radius(cx);
                }
                cx.notify();
            }))
            .into_any_element();
        setting_row(palette, label, Some(hint), control)
    }

    fn slider_row(
        &self,
        key: &'static str,
        label: &str,
        value: String,
        hint: Option<&str>,
        marks: &[&str],
        disabled: bool,
    ) -> AnyElement {
        let palette = self.palette;
        let mut left = div()
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_w(px(0.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette.text))
                            .child(label.to_string()),
                    )
                    .child(div().text_xs().text_color(rgb(palette.muted)).child(value)),
            );
        if let Some(hint) = hint {
            left = left.child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(hint.to_string()),
            );
        }

        let slider = match self.sliders.get(key) {
            Some(state) => Slider::new(state)
                .w_full()
                .bg(rgb(palette.accent))
                .text_color(rgb(palette.accent))
                .disabled(disabled)
                .into_any_element(),
            None => div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child("（滑块未初始化）")
                .into_any_element(),
        };
        let mut marks_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2();
        for mark in marks {
            marks_row = marks_row.child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child((*mark).to_string()),
            );
        }
        let mut right = div()
            .w(px(300.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .child(slider),
            )
            .child(marks_row);
        if disabled {
            right = right.opacity(0.45);
        }

        div()
            .w_full()
            .py_2()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_4()
            .child(left)
            .child(right)
            .into_any_element()
    }

    fn appearance_picker_panel(
        &self,
        kind: AppearancePicker,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = self.palette;
        let s = &self.draft.settings;
        let mut row = div().w_full().flex().flex_row().flex_wrap().gap_2();
        match kind {
            AppearancePicker::ActionCount => {
                for value in 0..=12 {
                    row = row.child(self.appearance_option(
                        kind,
                        value.to_string(),
                        &value.to_string(),
                        s.toolbar_action_count == value,
                        64.0,
                        cx,
                    ));
                }
            }
            AppearancePicker::ToolbarPosition => {
                for (code, position, label) in [
                    ("top", ToolbarPosition::Top, "上"),
                    ("top-right", ToolbarPosition::TopRight, "右上"),
                    ("right", ToolbarPosition::Right, "右"),
                    ("bottom-right", ToolbarPosition::BottomRight, "右下"),
                    ("bottom", ToolbarPosition::Bottom, "下"),
                ] {
                    row = row.child(self.appearance_option(
                        kind,
                        code.to_string(),
                        label,
                        s.toolbar_position == position,
                        96.0,
                        cx,
                    ));
                }
            }
            AppearancePicker::Animation => {
                for (code, animation, label) in [
                    ("fly", ToolbarAnimation::Fly, "飞入"),
                    ("fade", ToolbarAnimation::Fade, "淡入"),
                    ("scale", ToolbarAnimation::Scale, "缩放"),
                    ("none", ToolbarAnimation::None, "无"),
                ] {
                    row = row.child(self.appearance_option(
                        kind,
                        code.to_string(),
                        label,
                        s.toolbar_animation == animation,
                        96.0,
                        cx,
                    ));
                }
            }
        }
        div()
            .w_full()
            .p_3()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .bg(rgb(palette.inset))
            .border_1()
            .border_color(inset_panel_border(
                Theme::global(cx),
                Some(rgb(palette.border).into()),
            ))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.muted))
                    .child(match kind {
                        AppearancePicker::ActionCount => "选择最大动作数量",
                        AppearancePicker::ToolbarPosition => "选择出现位置",
                        AppearancePicker::Animation => "选择出现动画",
                    }),
            )
            .child(row)
            .into_any_element()
    }

    /// Shared picker for the blacklist and application jump editor.
    fn installed_apps_panel(&self, jump_index: Option<usize>, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let (filter, current_page) = if jump_index.is_some() {
            (&self.app_jump_filter, self.app_jump_page)
        } else {
            (&self.installed_app_filter, self.installed_app_page)
        };
        let query = filter.read(cx).value().trim().to_lowercase();
        let apps = self.installed_apps.as_deref().unwrap_or(&[]);
        let filtered: Vec<_> = apps
            .iter()
            .filter(|app| {
                query.is_empty()
                    || app.name.to_lowercase().contains(&query)
                    || app.exe_name.to_lowercase().contains(&query)
            })
            .collect();
        const PAGE_SIZE: usize = 8;
        let pages = filtered.len().div_ceil(PAGE_SIZE).max(1);
        let page = current_page.min(pages - 1);
        let start = page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(filtered.len());

        let mut panel = div()
            .w_full()
            .p_3()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .bg(rgb(palette.inset))
            .border_1()
            .border_color(inset_panel_border(
                Theme::global(cx),
                Some(rgb(palette.border).into()),
            ))
            .flex()
            .flex_col()
            .gap_2()
            .child(Input::new(filter).w_full());
        if self.installed_apps_loading {
            panel = panel.child(self.hint("正在读取已安装应用…"));
        } else if filtered.is_empty() {
            panel = panel.child(self.hint(if jump_index.is_some() {
                "没有匹配的应用。可更换关键词，或手动填写目标路径。"
            } else {
                "没有匹配的应用。可更换关键词，或手动填写通配符规则。"
            }));
        }
        for (index, app) in filtered[start..end].iter().enumerate() {
            let app = (*app).clone();
            panel = panel.child(
                button(
                    palette,
                    format!("installed-app-{index}"),
                    format!("{} · {}", app.name, app.exe_name),
                    false,
                )
                .w_full()
                .text_ellipsis()
                .whitespace_nowrap()
                .overflow_hidden()
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(index) = jump_index {
                        this.app_jump_picker_open = false;
                        let key = format!("app:{index}:target");
                        this.on_field_change(&key, app.exe_path.clone(), cx);
                        if let Some(input) = this.inputs.get(&key) {
                            input.update(cx, |state, cx| {
                                state.set_value(app.exe_path.clone(), window, cx);
                            });
                        }
                    } else {
                        this.add_installed_app(&app.name, app.blacklist_rule(), window, cx);
                    }
                })),
            );
        }
        if pages > 1 {
            panel = panel.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        button(palette, "installed-app-prev", "上一页", false).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.set_installed_app_page(jump_index, page.saturating_sub(1));
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{}/{}", page + 1, pages)),
                    )
                    .child(
                        button(palette, "installed-app-next", "下一页", false).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.set_installed_app_page(jump_index, (page + 1).min(pages - 1));
                                cx.notify();
                            }),
                        ),
                    ),
            );
        }
        panel.into_any_element()
    }

    fn set_installed_app_page(&mut self, jump_index: Option<usize>, page: usize) {
        if jump_index.is_some() {
            self.app_jump_page = page;
        } else {
            self.installed_app_page = page;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn appearance_option(
        &self,
        kind: AppearancePicker,
        value: String,
        label: &str,
        selected: bool,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = self.palette;
        div()
            .w(px(width))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .justify_center()
            .child(
                button(
                    palette,
                    format!("appearance-pick-{}-{value}", appearance_kind_code(kind)),
                    label.to_string(),
                    selected,
                )
                .w_full()
                .flex()
                .flex_row()
                .justify_center()
                .on_click(cx.listener(move |this, _, _, cx| {
                    apply_appearance_choice(&mut this.draft.settings, kind, &value);
                    this.issues.clear();
                    this.banner = None;
                    this.appearance_picker = None;
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    /// Home page: registered global shortcuts, each with its own independent
    /// recognition → action rule list.
    fn home_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let shortcuts: Vec<(String, rustytext_core::model::Shortcut)> = self
            .draft
            .shortcuts
            .iter()
            .map(|(name, section)| (name.clone(), section.clone()))
            .collect();

        let capturing = self.capture.is_some();
        let mut schemes = div().flex().flex_row().items_center().gap_2().w_full();

        for (name, label) in MOUSE_SHORTCUTS {
            let already = shortcuts.iter().any(|(existing, _)| existing == name);
            let preset = if already {
                button_with_icon(
                    palette,
                    format!("preset-shortcut-{name}"),
                    AppIcon::Check,
                    label,
                    true,
                )
            } else {
                button(palette, format!("preset-shortcut-{name}"), label, false)
            };
            schemes = schemes.child(
                preset
                    .flex_1()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_preset_shortcut(name, window, cx)
                    })),
            );
        }

        let custom_button = if capturing {
            button_with_icon(palette, "custom-shortcut", AppIcon::Record, "录制中…", true)
        } else {
            button_with_icon_tinted(
                palette,
                "custom-shortcut",
                AppIcon::Plus,
                "自定义",
                false,
                palette.accent,
            )
            .border_color(rgb(palette.accent))
            .text_color(rgb(palette.accent))
        };
        schemes = schemes.child(custom_button.flex_1().flex().justify_center().on_click(
            cx.listener(|this, _, window, cx| {
                if this.capture.is_some() {
                    this.cancel_capture(cx);
                } else {
                    this.start_capture(CaptureTarget::ShortcutGroup, window, cx);
                }
            }),
        ));

        let long_press_toggle = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("启动长按"),
            )
            .child(
                switch(
                    palette,
                    "shortcut-longpress",
                    self.draft.settings.long_press,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.apply_toggle(ToggleTarget::LongPress);
                    cx.notify();
                })),
            );
        let register_header = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .child(section_title(palette, "注册全局快捷方式"))
            .child(long_press_toggle);

        let mut register = card(palette, Theme::global(cx))
            .child(register_header)
            .child(self.hint(
                "内置鼠标手势可一键添加；点击「自定义」后按下键盘快捷键，或做鼠标手势，识别无误后点击「确认保存」。",
            ))
            .child(schemes);

        if self.capture_target == CaptureTarget::ShortcutGroup {
            if let Some(panel) = self.capture_panel(cx) {
                register = register.child(panel);
            }
        }

        let mut root = div().flex().flex_col().gap_4().child(register);

        for (si, (name, section)) in shortcuts.iter().enumerate() {
            let mode_label = match section.mode {
                ExecutionMode::Toolbar => "工具栏模式",
                ExecutionMode::Quiet => "静默模式",
            };
            let rules_expanded = !self.collapsed_shortcut_rules.contains(name);
            let chevron = if rules_expanded {
                AppIcon::ChevronDown
            } else {
                AppIcon::ChevronRight
            };
            let rules_toggle = Button::new(format!("shortcut-rules-{name}"))
                .ghost()
                .flex_shrink_0()
                .size(px(28.0))
                .cursor_pointer()
                .aria_expanded(rules_expanded)
                .accessibility_label(if rules_expanded {
                    "收起识别与动作"
                } else {
                    "展开识别与动作"
                })
                .child(chevron.svg(14.0, rgb(palette.muted)))
                .on_click(cx.listener({
                    let name = name.clone();
                    move |this, _, _, cx| {
                        if !this.collapsed_shortcut_rules.remove(&name) {
                            this.collapsed_shortcut_rules.insert(name.clone());
                            if this.picker.as_ref().is_some_and(|(key, _, _)| key == &name) {
                                this.picker = None;
                            }
                            if this
                                .icon_picker
                                .as_ref()
                                .is_some_and(|target| target.shortcut() == name)
                            {
                                this.icon_picker = None;
                            }
                        }
                        cx.notify();
                    }
                }));
            let mut group = card(palette, Theme::global(cx)).child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(palette.text))
                                            .child(rustytext_core::shortcut::format_shortcut(name)),
                                    )
                                    .child(rules_toggle),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child(format!("{name} · {} 条规则", section.rules.len())),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                button(
                                    palette,
                                    format!("shortcut-mode-{si}"),
                                    format!("模式：{mode_label}"),
                                    false,
                                )
                                .on_click(cx.listener({
                                    let name = name.clone();
                                    move |this, _, _, cx| {
                                        if let Some(sec) = this.draft.shortcuts.get_mut(&name) {
                                            cycle_mode(sec);
                                            this.issues.clear();
                                        }
                                        cx.notify();
                                    }
                                })),
                            )
                            .child(
                                button(
                                    palette,
                                    format!("shortcut-disabled-{si}"),
                                    if section.disabled {
                                        "状态：已禁用"
                                    } else {
                                        "状态：启用"
                                    },
                                    !section.disabled,
                                )
                                .on_click(cx.listener({
                                    let name = name.clone();
                                    move |this, _, _, cx| {
                                        if let Some(sec) = this.draft.shortcuts.get_mut(&name) {
                                            sec.disabled = !sec.disabled;
                                            this.issues.clear();
                                        }
                                        cx.notify();
                                    }
                                })),
                            )
                            .child(
                                button_with_icon(
                                    palette,
                                    format!("remove-shortcut-{si}"),
                                    AppIcon::Trash,
                                    "删除快捷方式",
                                    false,
                                )
                                .on_click(cx.listener({
                                    let name = name.clone();
                                    move |this, _, window, cx| {
                                        remove_shortcut(&mut this.draft, &name);
                                        this.picker = None;
                                        this.rebuild_inputs(window, cx);
                                    }
                                })),
                            ),
                    ),
            );

            if rules_expanded {
                group = group.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(settings_subheading(palette, "识别与动作"))
                        .child(
                            button_with_icon(
                                palette,
                                format!("add-rule-{si}"),
                                AppIcon::Plus,
                                "添加识别与动作",
                                false,
                            )
                            .on_click(cx.listener({
                                let name = name.clone();
                                move |this, _, window, cx| {
                                    add_rule(&mut this.draft, &name);
                                    this.rebuild_inputs(window, cx);
                                }
                            })),
                        ),
                );
                group = group.child(div().text_xs().text_color(rgb(palette.muted)).child(
                    match section.mode {
                        ExecutionMode::Toolbar => "工具栏模式：所有命中的规则都会显示为按钮",
                        ExecutionMode::Quiet => "静默模式：仅执行第一条命中的规则",
                    },
                ));
                if section.rules.is_empty() {
                    group = group.child(self.hint(
                        "该快捷方式还没有规则；点击“添加识别与动作”后，选择识别条件与要执行的动作。",
                    ));
                }
                for (ri, rule) in section.rules.iter().enumerate() {
                    group = group.child(self.rule_row(name, si, ri, rule, cx));
                }
            }

            root = root.child(group);
        }

        if shortcuts.is_empty() {
            root = root.child(card(palette, Theme::global(cx)).child(self.hint(
                "当前没有注册任何全局快捷方式。注册后可为每个快捷方式独立配置识别条件与执行动作。",
            )));
        }

        root.into_any_element()
    }

    /// One rule row: index, recognition → action cells, and row actions.
    fn rule_row(
        &mut self,
        name: &str,
        si: usize,
        ri: usize,
        rule: &Rule,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = self.palette;
        let case_label = case_display(&self.draft, &rule.case);
        let action_label = settings_model::group_display(&self.draft, &rule.action)
            .unwrap_or_else(|| action_display(&rule.action));
        let picker_open = self
            .picker
            .as_ref()
            .is_some_and(|(n, index, _)| n == name && *index == ri);
        let picker_kind = self
            .picker
            .as_ref()
            .filter(|(n, index, _)| n == name && *index == ri)
            .map(|(_, _, kind)| *kind);
        let expanded = *self.expanded.get(&(name.to_string(), ri)).unwrap_or(&false);
        let expand_icon = if expanded {
            AppIcon::FoldUp
        } else {
            AppIcon::More
        };

        let mut row = div()
            .w_full()
            .p_3()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .bg(rgb(palette.inset))
            .border_1()
            .border_color(inset_panel_border(
                Theme::global(cx),
                Some(rgb(palette.border).into()),
            ))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(28.0))
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{:02}", ri + 1)),
                    )
                    .child(self.action_icon_button(
                        format!("rule-icon-{si}-{ri}"),
                        IconTarget::Rule { shortcut: name.to_string(), index: ri },
                        crate::action_icons::configured_icon_source(&self.draft, rule),
                        cx,
                    ))
                    .child(div().flex_1().min_w(px(0.0)).child(self.choice_cell(
                        format!("rule-case-{si}-{ri}"),
                        case_label,
                        picker_open && picker_kind == Some(PickerKind::Case),
                        false,
                        {
                            let name = name.to_string();
                            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                                this.toggle_picker(&name, ri, PickerKind::Case, window, cx);
                            }
                        },
                        cx,
                    )))
                    .child(AppIcon::ArrowRight.svg(14.0, rgb(palette.muted)))
                    .child(div().flex_1().min_w(px(0.0)).child(self.choice_cell(
                        format!("rule-action-{si}-{ri}"),
                        action_label,
                        picker_open && picker_kind == Some(PickerKind::Action),
                        false,
                        {
                            let name = name.to_string();
                            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                                this.toggle_picker(&name, ri, PickerKind::Action, window, cx);
                            }
                        },
                        cx,
                    )))
                    .child(
                        div()
                            .ml_auto()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .when(!settings_model::action_is_group(&rule.action), |el| {
                                let action_default = settings_model::action_default_hint(
                                    &self.draft,
                                    &rule.action,
                                );
                                el.child(
                                    output_mode_button(
                                        palette,
                                        format!("rule-output-{si}-{ri}"),
                                        &rule.action,
                                        settings_model::rule_output(rule),
                                        action_default,
                                    )
                                    .on_click(cx.listener({
                                        let name = name.to_string();
                                        move |this, _, _, cx| {
                                            this.mutate_rule(&name, ri, cycle_rule_output);
                                            cx.notify();
                                        }
                                    })),
                                )
                            })
                            .when(settings_model::action_is_group(&rule.action), |el| {
                                el.child(
                                    group_output_placeholder(
                                        palette,
                                        format!("rule-group-output-{si}-{ri}"),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.banner =
                                                Some(Banner::ok("需在动作组中具体设置输出方式"));
                                            cx.notify();
                                        },
                                    )),
                                )
                            })
                            .child(
                                icon_button_labeled(
                                    palette,
                                    format!("rule-up-{si}-{ri}"),
                                    AppIcon::ArrowUp,
                                    "上移规则",
                                )
                                .on_click(cx.listener({
                                    let name = name.to_string();
                                    move |this, _, window, cx| {
                                        move_rule(&mut this.draft, &name, ri, -1);
                                        this.picker = None;
                                        this.rebuild_inputs(window, cx);
                                    }
                                })),
                            )
                            .child(
                                icon_button_labeled(
                                    palette,
                                    format!("rule-down-{si}-{ri}"),
                                    AppIcon::ArrowDown,
                                    "下移规则",
                                )
                                .on_click(cx.listener({
                                    let name = name.to_string();
                                    move |this, _, window, cx| {
                                        move_rule(&mut this.draft, &name, ri, 1);
                                        this.picker = None;
                                        this.rebuild_inputs(window, cx);
                                    }
                                })),
                            )
                            .child(
                                icon_button_labeled(
                                    palette,
                                    format!("rule-expand-{si}-{ri}"),
                                    expand_icon,
                                    if expanded {
                                        "收起规则详情"
                                    } else {
                                        "展开规则详情"
                                    },
                                )
                                .on_click(cx.listener({
                                    let name = name.to_string();
                                    move |this, _, window, cx| {
                                        let key = (name.clone(), ri);
                                        let current = *this.expanded.get(&key).unwrap_or(&false);
                                        if !current {
                                            this.rollback_group_if_invalid(window, cx);
                                            this.picker = None;
                                            this.icon_picker = None;
                                        }
                                        this.expanded.insert(key, !current);
                                        cx.notify();
                                    }
                                })),
                            )
                            .child(
                                icon_button_labeled(
                                    palette,
                                    format!("rule-remove-{si}-{ri}"),
                                    AppIcon::Trash,
                                    "删除规则",
                                )
                                .on_click(cx.listener({
                                    let name = name.to_string();
                                    move |this, _, window, cx| {
                                        remove_rule(&mut this.draft, &name, ri);
                                        this.picker = None;
                                        this.rebuild_inputs(window, cx);
                                    }
                                })),
                            ),
                    ),
            );

        if picker_open {
            if let Some(kind) = picker_kind {
                row = row.child(self.picker_panel(name, ri, kind, cx));
            }
        }

        let icon_target = IconTarget::Rule { shortcut: name.to_string(), index: ri };
        if self.icon_picker.as_ref() == Some(&icon_target) {
            row = row.child(self.icon_picker_panel(
                icon_target,
                crate::action_icons::configured_icon_source(&self.draft, rule),
                cx,
            ));
        }

        if expanded {
            row = row
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .child(self.field_block(&format!("rule:{si}:{ri}:id"))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(self.field_block(&format!("rule:{si}:{ri}:case"))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(self.field_block(&format!("rule:{si}:{ri}:action"))),
                        ),
                )
                .when(!settings_model::action_is_group(&rule.action), |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                button(
                                    palette,
                                    format!("rule-display-{si}-{ri}"),
                                    format!(
                                        "显示：{}",
                                        match rule.display_mode {
                                            None => "默认",
                                            Some(rustytext_core::model::DisplayMode::Icon) =>
                                                "图标",
                                            Some(rustytext_core::model::DisplayMode::Label) =>
                                                "文字",
                                            Some(rustytext_core::model::DisplayMode::Both) => {
                                                "图标+文字"
                                            }
                                        }
                                    ),
                                    false,
                                )
                                .on_click(cx.listener({
                                    let name = name.to_string();
                                    move |this, _, _, cx| {
                                        this.mutate_rule(&name, ri, cycle_rule_display);
                                        cx.notify();
                                    }
                                })),
                            )
                            .child(
                                button(
                                    palette,
                                    format!("rule-preview-{si}-{ri}"),
                                    format!("preview：{}", rule_flag_label(rule.preview)),
                                    false,
                                )
                                .on_click(cx.listener({
                                    let name = name.to_string();
                                    move |this, _, _, cx| {
                                        this.mutate_rule(&name, ri, |rule| {
                                            toggle_rule_flag(rule, "preview")
                                        });
                                        cx.notify();
                                    }
                                })),
                            )
                            .child(
                                button(
                                    palette,
                                    format!("rule-history-{si}-{ri}"),
                                    format!("history：{}", rule_flag_label(rule.history)),
                                    false,
                                )
                                .on_click(cx.listener({
                                    let name = name.to_string();
                                    move |this, _, _, cx| {
                                        this.mutate_rule(&name, ri, |rule| {
                                            toggle_rule_flag(rule, "history")
                                        });
                                        cx.notify();
                                    }
                                })),
                            ),
                    )
                })
                .when(settings_model::action_is_group(&rule.action), |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child("动作组：组内每项输出默认跟随动作，可在每项右侧切换；工具栏左键展开、右键直接执行组内第 1 项"),
                    )
                })
                .child(self.hint(CASE_HINTS))
                .child(self.hint(ACTION_HINTS));
        }

        row.into_any_element()
    }

    /// A clickable label shared by appearance pickers and rule cells.
    fn choice_cell(
        &self,
        id: impl Into<ElementId>,
        label: String,
        open: bool,
        show_arrow: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = self.palette;
        let base = div()
            .id(id)
            .w_full()
            .px_2()
            .py_1()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .hover(|style| style.bg(rgb(palette.bg)))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.text_soft))
                    .child(label),
            )
            .when(show_arrow, |el| {
                el.child(AppIcon::ArrowDown.svg(12.0, rgb(palette.muted)))
            })
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)));
        let base = if open {
            base.bg(rgb(palette.accent_soft))
        } else {
            base
        };
        base.into_any_element()
    }

    fn toggle_picker(
        &mut self,
        name: &str,
        index: usize,
        kind: PickerKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same = self
            .picker
            .as_ref()
            .is_some_and(|(n, i, k)| n == name && *i == index && *k == kind);
        self.rollback_group_if_invalid(window, cx);
        if !same {
            // The recognition/action picker and the rule's "more" details
            // share one inline area; opening either closes the other.
            self.expanded.clear();
        }
        self.picker = if same {
            None
        } else {
            Some((name.to_string(), index, kind))
        };
        if !same && kind == PickerKind::Action {
            if let Some(group_id) = settings_model::group_id_for_rule(&self.draft, name, index) {
                let current_name = self
                    .draft
                    .action_groups
                    .iter()
                    .find(|group| group.id == group_id)
                    .map(|group| group.name.clone())
                    .unwrap_or_default();
                self.group_saved_names
                    .entry(group_id)
                    .or_insert(current_name);
            }
        }
        self.icon_picker = None;
        cx.notify();
    }

    fn shortcut_index(&self, name: &str) -> usize {
        self.draft
            .shortcuts
            .keys()
            .position(|key| key == name)
            .unwrap_or(0)
    }

    fn group_name_key(&self, name: &str, index: usize) -> String {
        format!("rule:{}:{}:group_name", self.shortcut_index(name), index)
    }

    fn group_is_valid(&self, name: &str, index: usize) -> bool {
        use rustytext_core::constants::{GROUP_ACTIONS_MAX, GROUP_MARK};
        let Some(group_id) = settings_model::group_id_for_rule(&self.draft, name, index) else {
            return false;
        };
        self.draft
            .action_groups
            .iter()
            .find(|group| group.id == group_id)
            .is_some_and(|group| {
                !group.name.trim().is_empty()
                    && !group.actions.is_empty()
                    && group.actions.len() <= GROUP_ACTIONS_MAX
            })
            && self.draft.shortcuts.get(name).is_some_and(|section| {
                section
                    .rules
                    .get(index)
                    .is_some_and(|rule| rule.action == format!("{GROUP_MARK}{group_id}"))
            })
    }

    /// Discard an incomplete action group and restore the rule's prior action.
    fn rollback_group_if_invalid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = self.group_composer.clone() else {
            return;
        };
        let Some((name, index, _)) = self.picker.clone() else {
            return;
        };
        if self.group_is_valid(&name, index) {
            return;
        }
        settings_model::remove_rule_group(&mut self.draft, &name, index, &composer.prev_action);
        let key = self.group_name_key(&name, index);
        if let Some(input) = self.inputs.get(&key) {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.group_composer = None;
        self.issues.clear();
    }

    fn toggle_group_mode(
        &mut self,
        name: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let enabled = settings_model::group_id_for_rule(&self.draft, name, index);
        if enabled.is_some() {
            let prev = self
                .group_composer
                .as_ref()
                .map(|composer| composer.prev_action.clone())
                .unwrap_or_default();
            settings_model::remove_rule_group(&mut self.draft, name, index, &prev);
            let key = self.group_name_key(name, index);
            if let Some(input) = self.inputs.get(&key) {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
            self.group_composer = None;
        } else {
            let rule_snapshot = self
                .draft
                .shortcuts
                .get(name)
                .and_then(|section| section.rules.get(index))
                .map(|rule| (rule.action.clone(), rule.id.clone()))
                .unwrap_or_default();
            settings_model::ensure_rule_group(&mut self.draft, name, index);
            let group_id =
                settings_model::group_id_for_rule(&self.draft, name, index).unwrap_or_default();
            self.group_saved_names.insert(group_id, String::new());
            let new_id = self
                .draft
                .shortcuts
                .get(name)
                .and_then(|section| section.rules.get(index))
                .map(|rule| rule.id.clone())
                .unwrap_or_default();
            if rule_snapshot.1.is_empty() && !new_id.is_empty() {
                let id_key = format!("rule:{}:{}:id", self.shortcut_index(name), index);
                if let Some(entity) = self.inputs.get(&id_key) {
                    entity.update(cx, |state, cx| state.set_value(&new_id, window, cx));
                }
            }
            self.group_composer = Some(GroupComposer {
                prev_action: rule_snapshot.0,
            });
        }
        self.issues.clear();
        self.banner = None;
        cx.notify();
    }

    fn toggle_group_chip(
        &mut self,
        name: &str,
        index: usize,
        action: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(group_id) = settings_model::group_id_for_rule(&self.draft, name, index) {
            settings_model::toggle_group_action(&mut self.draft, &group_id, action);
            self.icon_picker = None;
        }
        self.issues.clear();
        self.banner = None;
        cx.notify();
    }

    fn finish_group(
        &mut self,
        name: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group_id) = settings_model::group_id_for_rule(&self.draft, name, index) else {
            return;
        };
        let current = self
            .draft
            .action_groups
            .iter()
            .find(|group| group.id == group_id)
            .map(|group| group.name.trim().to_string())
            .unwrap_or_default();
        if current.is_empty() {
            self.banner = Some(Banner::err("动作组名称不能为空"));
            cx.notify();
            return;
        }
        if let Some(group) = self
            .draft
            .action_groups
            .iter_mut()
            .find(|group| group.id == group_id)
        {
            group.name = current.clone();
        }
        let key = self.group_name_key(name, index);
        if let Some(input) = self.inputs.get(&key) {
            input.update(cx, |state, cx| state.set_value(&current, window, cx));
        }
        self.group_saved_names.insert(group_id, current);
        self.field_errors.remove(&key);
        self.banner = None;
        self.issues.clear();
        cx.notify();
    }

    /// Revert the action-group name to the last value confirmed with 完成.
    fn cancel_group_name(
        &mut self,
        name: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group_id) = settings_model::group_id_for_rule(&self.draft, name, index) else {
            return;
        };
        let saved = self
            .group_saved_names
            .get(&group_id)
            .cloned()
            .or_else(|| {
                self.draft
                    .action_groups
                    .iter()
                    .find(|group| group.id == group_id)
                    .map(|group| group.name.clone())
            })
            .unwrap_or_default();
        if let Some(group) = self
            .draft
            .action_groups
            .iter_mut()
            .find(|group| group.id == group_id)
        {
            group.name = saved.clone();
        }
        let key = self.group_name_key(name, index);
        if let Some(input) = self.inputs.get(&key) {
            input.update(cx, |state, cx| state.set_value(&saved, window, cx));
        }
        self.field_errors.remove(&key);
        self.banner = None;
        self.issues.clear();
        cx.notify();
    }

    fn toggle_icon_picker(
        &mut self,
        target: IconTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(&target, IconTarget::Rule { .. }) {
            self.rollback_group_if_invalid(window, cx);
            self.picker = None;
        }
        self.icon_picker = (self.icon_picker.as_ref() != Some(&target)).then_some(target);
        cx.notify();
    }

    fn set_action_icon(&mut self, target: &IconTarget, id: String) -> bool {
        if self.icon_picker.as_ref() != Some(target) {
            return false;
        }
        let icon = match target {
            IconTarget::Rule { shortcut, index } => self.draft.shortcuts.get_mut(shortcut)
                .and_then(|section| section.rules.get_mut(*index))
                .map(|rule| &mut rule.icon),
            IconTarget::GroupAction { group_id, index, .. } => self.draft.action_groups.iter_mut()
                .find(|group| &group.id == group_id)
                .and_then(|group| group.actions.get_mut(*index))
                .map(|item| &mut item.icon),
        };
        let Some(icon) = icon else {
            return false;
        };
        *icon = Some(id);
        self.icon_picker = None;
        self.issues.clear();
        self.banner = None;
        true
    }

    fn action_icon_button(
        &self,
        id: String,
        target: IconTarget,
        source: crate::action_icons::IconSource<'_>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        div()
            .id(id)
            .w(px(32.0))
            .h(px(32.0))
            .flex_shrink_0()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .bg(rgb(palette.surface))
            .border_1()
            .border_color(rgb(palette.track_off))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .child(icon_source_element(source, 18.0, palette.text))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.toggle_icon_picker(target.clone(), window, cx);
            }))
    }

    fn icon_picker_panel(
        &self,
        target: IconTarget,
        source: crate::action_icons::IconSource<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::action_icons::IconSource;

        let palette = self.palette;
        let current_builtin = match source {
            IconSource::Builtin(icon) => Some(icon),
            _ => None,
        };
        let current_custom = match source {
            IconSource::Custom(path) => Some(path),
            _ => None,
        };

        let mut panel = div()
            .w_full()
            .p_3()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .bg(rgb(palette.surface))
            .border_1()
            .border_color(inset_panel_border(Theme::global(cx), None))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.muted))
                    .child("选择按钮图标"),
            );

        let mut row = div().w_full().flex().flex_row().flex_wrap().gap_2();
        for icon in crate::action_icons::ActionIcon::ALL {
            let selected = current_builtin == Some(*icon);
            let icon_id = icon.id();
            row = row.child(
                div()
                    .id(format!("icon-pick-{icon_id}"))
                    .w(px(92.0))
                    .h(px(64.0))
                    .rounded_md()
                    .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                    .bg(rgb(if selected {
                        palette.accent_soft
                    } else {
                        palette.surface
                    }))
                    .border_1()
                    .border_color(rgb(if selected {
                        palette.accent
                    } else {
                        palette.track_off
                    }))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .child(
                        gpui_kit::svg()
                            .data(icon.bytes())
                            .size(px(22.0))
                            .flex_shrink_0()
                            .text_color(rgb(palette.text)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(icon.label()),
                    )
                    .on_click(cx.listener({
                        let target = target.clone();
                        move |this, _, _, cx| {
                            this.set_action_icon(&target, icon_id.to_string());
                            cx.notify();
                        }
                    })),
            );
        }

        let custom_selected = current_custom.is_some();
        let custom_preview = match current_custom {
            Some(path) => icon_source_element(IconSource::Custom(path), 22.0, palette.text),
            None => AppIcon::Plus
                .svg(22.0, rgb(palette.muted))
                .into_any_element(),
        };
        row =
            row.child(
                div()
                    .id("icon-pick-custom")
                    .w(px(92.0))
                    .h(px(64.0))
                    .rounded_md()
                    .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                    .bg(rgb(if custom_selected {
                        palette.accent_soft
                    } else {
                        palette.surface
                    }))
                    .border_1()
                    .border_color(rgb(if custom_selected {
                        palette.accent
                    } else {
                        palette.track_off
                    }))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .child(custom_preview)
                    .child(div().text_xs().text_color(rgb(palette.muted)).child(
                        if custom_selected {
                            "自定义图标"
                        } else {
                            "上传图标"
                        },
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick_custom_action_icon(target.clone(), cx);
                    })),
            );
        panel = panel.child(row).child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child("上传图标支持 SVG、PNG、ICO 格式"),
        );
        panel.into_any_element()
    }

    /// Inline action-group composer above the action list.
    fn group_composer_panel(&self, name: &str, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let group_id = settings_model::group_id_for_rule(&self.draft, name, index);
        let enabled = group_id.is_some();
        let group = group_id
            .as_deref()
            .and_then(|id| self.draft.action_groups.iter().find(|g| g.id == id));

        let toggle = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                switch(palette, format!("group-switch-{name}-{index}"), enabled).on_click(
                    cx.listener({
                        let name = name.to_string();
                        move |this, _, window, cx| this.toggle_group_mode(&name, index, window, cx)
                    }),
                ),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.text))
                    .child("动作组"),
            );
        // Keep the hint on its own full-width line so it wraps instead of
        // being clipped when the header row runs out of horizontal space.
        let toggle_hint = div()
            .w_full()
            .text_xs()
            .text_color(rgb(palette.muted))
            .child(
            "开启后可在下方多选动作，组内每项默认跟随动作输出；工具栏左键展开、右键直接执行第 1 项",
        );

        let name_key = self.group_name_key(name, index);
        let mut card = div()
            .w_full()
            .p_3()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .bg(rgb(palette.inset))
            .border_1()
            .border_color(inset_panel_border(Theme::global(cx), None))
            .flex()
            .flex_col()
            .gap_2()
            .child(toggle)
            .child(toggle_hint);

        if let (Some(group_id), Some(group)) = (group_id.as_deref(), group) {
            let name_row = div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.text_soft))
                        .child("动作组名称"),
                )
                .child(
                    div()
                        .w(px(260.0))
                        .flex_shrink_0()
                        .child(match self.inputs.get(&name_key) {
                            Some(entity) => Input::new(entity).w_full().into_any_element(),
                            None => div().text_sm().child("（字段未初始化）").into_any_element(),
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child(format!(
                            "已选 {}/{}",
                            group.actions.len(),
                            rustytext_core::constants::GROUP_ACTIONS_MAX
                        )),
                )
                .child(div().flex_1())
                .child(
                    button(
                        palette,
                        format!("group-finish-{name}-{index}"),
                        "完成",
                        true,
                    )
                    .on_click(cx.listener({
                        let name = name.to_string();
                        move |this, _, window, cx| this.finish_group(&name, index, window, cx)
                    })),
                )
                .child(
                    button(
                        palette,
                        format!("group-cancel-{name}-{index}"),
                        "取消",
                        false,
                    )
                    .on_click(cx.listener({
                        let name = name.to_string();
                        move |this, _, window, cx| this.cancel_group_name(&name, index, window, cx)
                    })),
                );
            card = card.child(name_row).child(self.field_error(&name_key));

            let mut selected = div().w_full().flex().flex_col().gap_1().child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.muted))
                    .child("已选动作（第 1 项为工具栏右键默认动作；顺序即二级页顺序）"),
            );
            for (ai, item) in group.actions.iter().enumerate() {
                let icon_target = IconTarget::GroupAction {
                    shortcut: name.to_string(),
                    rule_index: index,
                    group_id: group_id.to_string(),
                    index: ai,
                };
                let icon_source = crate::action_icons::icon_source_for_id(
                    item.icon.as_deref(),
                    crate::action_icons::icon_for_action(&item.action),
                );
                let item_label = action_choices(&self.draft)
                    .into_iter()
                    .find(|choice| choice.value == item.action)
                    .map(|choice| settings_model::choice_caption(&choice))
                    .unwrap_or_else(|| item.action.clone());
                let output = settings_model::group_action_output(item);
                let row = div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{:02}", ai + 1)),
                    )
                    .child(self.action_icon_button(
                        format!("group-icon-{name}-{index}-{ai}"),
                        icon_target.clone(),
                        icon_source,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_sm()
                            .text_color(rgb(palette.text_soft))
                            .child(item_label),
                    )
                    .child({
                        let action_default = settings_model::action_default_hint(
                            &self.draft,
                            &item.action,
                        );
                        output_mode_button(
                            palette,
                            format!("group-output-{name}-{index}-{ai}"),
                            &item.action,
                            output,
                            action_default,
                        )
                        .on_click(cx.listener({
                            let group_id = group_id.to_string();
                            move |this, _, _, cx| {
                                settings_model::set_group_action_output(
                                    &mut this.draft,
                                    &group_id,
                                    ai,
                                    output.next(),
                                );
                                this.issues.clear();
                                cx.notify();
                            }
                        }))
                    })
                    .child(
                        icon_button_labeled(
                            palette,
                            format!("group-up-{name}-{index}-{ai}"),
                            AppIcon::ArrowUp,
                            "上移组内动作",
                        )
                        .on_click(cx.listener({
                            let group_id = group_id.to_string();
                            move |this, _, _, cx| {
                                settings_model::move_group_action(
                                    &mut this.draft,
                                    &group_id,
                                    ai,
                                    -1,
                                );
                                this.icon_picker = None;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        icon_button_labeled(
                            palette,
                            format!("group-down-{name}-{index}-{ai}"),
                            AppIcon::ArrowDown,
                            "下移组内动作",
                        )
                        .on_click(cx.listener({
                            let group_id = group_id.to_string();
                            move |this, _, _, cx| {
                                settings_model::move_group_action(
                                    &mut this.draft,
                                    &group_id,
                                    ai,
                                    1,
                                );
                                this.icon_picker = None;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        icon_button_labeled(
                            palette,
                            format!("group-remove-{name}-{index}-{ai}"),
                            AppIcon::Trash,
                            "移除组内动作",
                        )
                        .on_click(cx.listener({
                            let group_id = group_id.to_string();
                            move |this, _, _, cx| {
                                settings_model::remove_group_action(&mut this.draft, &group_id, ai);
                                this.icon_picker = None;
                                this.issues.clear();
                                cx.notify();
                            }
                        })),
                    );
                selected = selected.child(row);
                if self.icon_picker.as_ref() == Some(&icon_target) {
                    selected = selected.child(self.icon_picker_panel(icon_target, icon_source, cx));
                }
            }
            card = card.child(selected);
        }
        card.into_any_element()
    }

    /// Inline option list for one recognition/action cell.
    fn picker_panel(
        &self,
        name: &str,
        index: usize,
        kind: PickerKind,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = self.palette;
        let choices: Vec<Choice> = match kind {
            PickerKind::Case => case_choices(&self.draft),
            PickerKind::Action => action_choices(&self.draft),
        };
        let group_mode = kind == PickerKind::Action
            && self
                .draft
                .shortcuts
                .get(name)
                .and_then(|section| section.rules.get(index))
                .is_some_and(|rule| settings_model::action_is_group(&rule.action));
        let selected_actions: Vec<String> = if group_mode {
            settings_model::group_id_for_rule(&self.draft, name, index)
                .and_then(|id| self.draft.action_groups.iter().find(|group| group.id == id))
                .map(|group| {
                    group
                        .actions
                        .iter()
                        .map(|item| item.action.clone())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut groups: Vec<(&'static str, Vec<Choice>)> = Vec::new();
        for choice in choices {
            match groups.iter_mut().find(|(group, _)| *group == choice.group) {
                Some((_, items)) => items.push(choice),
                None => groups.push((choice.group, vec![choice])),
            }
        }

        let mut panel = div()
            .w_full()
            .p_3()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .bg(rgb(palette.surface))
            .border_1()
            .border_color(inset_panel_border(Theme::global(cx), None))
            .flex()
            .flex_col()
            .gap_3();
        if kind == PickerKind::Action {
            panel = panel.child(self.group_composer_panel(name, index, cx));
        }

        let kind_code = kind.code();
        for (group, items) in groups {
            let key = format!("{name}:{index}:{kind_code}:{group}");
            let collapsed = self
                .collapsed_picker_groups
                .get(&key)
                .copied()
                .unwrap_or(false);
            let header = div()
                .id(format!("pick-group-{name}-{index}-{kind_code}-{group}"))
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let flag = this
                        .collapsed_picker_groups
                        .entry(key.clone())
                        .or_insert(false);
                    *flag = !*flag;
                    cx.notify();
                }))
                .child(
                    if collapsed {
                        AppIcon::ChevronRight
                    } else {
                        AppIcon::ChevronDown
                    }
                    .svg(12.0, rgb(palette.muted)),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(palette.muted))
                        .child(group),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child(if group_mode {
                            format!("{} 项 · 已选 {}", items.len(), selected_actions.len())
                        } else {
                            format!("{} 项", items.len())
                        }),
                );

            let mut section = div().w_full().flex().flex_col().gap_2().child(header);
            if !collapsed {
                let mut chips = div().w_full().flex().flex_row().flex_wrap().gap_2();
                for choice in items {
                    let value = choice.value.clone();
                    let label = settings_model::choice_caption(&choice);
                    let selected = group_mode && selected_actions.contains(&value);
                    let chip_label = if selected {
                        format!("✓ {label}")
                    } else {
                        label
                    };
                    chips = chips.child(
                        div()
                            .w(px(260.0))
                            .flex_shrink_0()
                            .flex()
                            .flex_row()
                            .justify_center()
                            .child(
                                button(
                                    palette,
                                    format!("pick-{name}-{index}-{value}"),
                                    chip_label,
                                    selected,
                                )
                                .w_full()
                                .flex()
                                .flex_row()
                                .justify_center()
                                .on_click(cx.listener({
                                    let name = name.to_string();
                                    move |this, _, _, cx| {
                                        if group_mode {
                                            this.toggle_group_chip(&name, index, &value, cx);
                                        } else {
                                            this.mutate_rule(&name, index, |rule| match kind {
                                                PickerKind::Case => rule.case = value.clone(),
                                                PickerKind::Action => rule.action = value.clone(),
                                            });
                                            this.picker = None;
                                            this.banner = None;
                                            cx.notify();
                                        }
                                    }
                                })),
                            ),
                    );
                }
                section = section.child(chips);
            }
            panel = panel.child(section);
        }

        panel.into_any_element()
    }
    // -- custom definition editor ---------------------------------------------

    fn custom_tab(&self, tab: Tab, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let (add_label, description) = match tab {
            Tab::Models => ("添加模型", "分类模型用于识别选区文本。原生版保留配置，但不迁移原版模型文件，也不执行分类推断。"),
            Tab::Regexps => ("添加正则", "使用 JavaScript 正则语法，支持 i / m / s / u / g / d / y 标志。"),
            Tab::Predicates => ("添加脚本", "脚本须定义 function matches(data)，data 含 selection 与 appId；返回 true 时命中。需要 Node.js 或 Deno。"),
            Tab::Prompts => ("添加 AI 对话", "提示词支持选区、剪贴板和时间变量，可按动作启用单向翻译或两种语言互译。"),
            Tab::Scripts => ("添加脚本", "脚本接收 data（selection / clipboard / datetime）。JavaScript 需返回字符串或 JSON 字符串；解释器路径可在配置 JSON 中指定。"),
            Tab::Searchers => ("添加搜索", "URL 模板支持 {{selection}}、{{clipboard}}。可指定浏览器，留空则使用默认浏览器；多行模板会打开多个链接。"),
            Tab::Apps => ("添加应用跳转", "选择目标应用。启动参数支持 {{selection}}、{{clipboard}}。"),
            _ => unreachable!("not a custom definition tab"),
        };
        let ids: Vec<&str> = match tab {
            Tab::Models => self.draft.models.iter().map(|x| x.id.as_str()).collect(),
            Tab::Regexps => self.draft.regexps.iter().map(|x| x.id.as_str()).collect(),
            Tab::Predicates => self
                .draft
                .predicates
                .iter()
                .map(|x| x.id.as_str())
                .collect(),
            Tab::Prompts => self.draft.prompts.iter().map(|x| x.id.as_str()).collect(),
            Tab::Scripts => self.draft.scripts.iter().map(|x| x.id.as_str()).collect(),
            Tab::Searchers => self.draft.searchers.iter().map(|x| x.id.as_str()).collect(),
            Tab::Apps => self.draft.apps.iter().map(|x| x.id.as_str()).collect(),
            _ => unreachable!(),
        };
        let count = ids.len();
        let selected = self
            .custom_editor
            .and_then(|(page, index)| (page == tab && index < count).then_some(index));
        let move_item: MoveCustomItem = match tab {
            Tab::Models => move_model,
            Tab::Regexps => move_regexp,
            Tab::Predicates => move_predicate,
            Tab::Prompts => move_prompt,
            Tab::Scripts => move_script,
            Tab::Searchers => move_searcher,
            Tab::Apps => move_app_jump,
            _ => unreachable!(),
        };
        let remove_item: RemoveCustomItem = match tab {
            Tab::Models => remove_model,
            Tab::Regexps => remove_regexp,
            Tab::Predicates => remove_predicate,
            Tab::Prompts => remove_prompt,
            Tab::Scripts => remove_script,
            Tab::Searchers => remove_searcher,
            Tab::Apps => remove_app_jump,
            _ => unreachable!(),
        };
        let selected_rows: HashSet<usize> = self
            .custom_selected
            .get(&tab)
            .map(|rows| rows.iter().copied().filter(|&i| i < count).collect())
            .unwrap_or_default();
        let toolbar = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(section_title(palette, tab.label()))
                    .child(div().text_xs().text_color(rgb(palette.muted)).child(
                        if selected_rows.is_empty() {
                            format!("{count} 项")
                        } else {
                            format!("{count} 项 · 已选 {}", selected_rows.len())
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .child(
                        icon_button_labeled(
                            palette,
                            format!("custom-import-{}", tab.code()),
                            AppIcon::Import,
                            "导入条目",
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.import_custom_items(tab, cx)),
                        ),
                    )
                    .child(
                        icon_button_labeled(
                            palette,
                            format!("custom-export-selected-{}", tab.code()),
                            AppIcon::Export,
                            "导出选中条目",
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.export_selected_custom_items(tab, cx)
                        })),
                    )
                    .child(
                        button_with_icon(palette, "custom-add", AppIcon::Plus, add_label, true)
                            .flex_shrink_0()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                match tab {
                                    Tab::Models => add_model(&mut this.draft),
                                    Tab::Regexps => add_regexp(&mut this.draft),
                                    Tab::Predicates => add_predicate(&mut this.draft),
                                    Tab::Prompts => add_prompt(&mut this.draft),
                                    Tab::Scripts => add_script(&mut this.draft),
                                    Tab::Searchers => add_searcher(&mut this.draft),
                                    Tab::Apps => add_app_jump(&mut this.draft),
                                    _ => unreachable!(),
                                }
                                this.custom_editor = Some((tab, count));
                                this.custom_list_scroll.scroll_to_bottom();
                                this.rebuild_inputs(window, cx);
                            })),
                    ),
            );
        let mut list = claim_wheel(
            div()
                .id(format!("custom-list-{}", tab.code()))
                .max_h(px(156.0))
                .overflow_y_scroll()
                .track_scroll(&self.custom_list_scroll)
                .flex()
                .flex_col()
                .gap_1(),
            &self.custom_list_scroll,
            &self.custom_list_claim,
        );
        if ids.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("还没有条目，点击右上角添加。"),
            );
        }
        for (index, id) in ids.into_iter().enumerate() {
            let active = selected == Some(index);
            let checked = selected_rows.contains(&index);
            let title = if id.is_empty() { "未命名" } else { id };
            let mut order = div().flex().items_center().flex_shrink_0().gap_1();
            for (delta, icon, label) in [
                (-1, AppIcon::ArrowUp, "上移"),
                (1, AppIcon::ArrowDown, "下移"),
            ] {
                let target = index.checked_add_signed(delta).filter(|next| *next < count);
                let control = Button::new(format!("custom-move-{}-{index}-{delta}", tab.code()))
                    .ghost()
                    .size(px(28.0))
                    .px_0()
                    .accessibility_label(format!("{label}：{title}"))
                    .tooltip(label)
                    .disabled(target.is_none())
                    .child(icon.svg(14.0, rgb(palette.muted)));
                order = order.child(if let Some(next) = target {
                    control.on_click(cx.listener(move |this, _, window, cx| {
                        move_item(&mut this.draft, index, delta);
                        this.custom_editor =
                            custom_editor_after_swap(this.custom_editor, tab, index, next);
                        if let Some(rows) = this.custom_selected.get_mut(&tab) {
                            *rows = custom_selection_after_swap(rows, index, next);
                        }
                        this.custom_list_scroll.scroll_to_item(next);
                        this.rebuild_inputs(window, cx);
                    }))
                } else {
                    control.opacity(0.4)
                });
            }
            let toggle = div()
                .id(format!("custom-row-{index}"))
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap_3()
                .min_h(px(28.0))
                .px_3()
                .cursor_pointer()
                .text_sm()
                .text_color(rgb(palette.text))
                .child(
                    div()
                        .w(px(28.0))
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child(format!("{:02}", index + 1)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(title.to_string()),
                )
                .when(tab == Tab::Prompts, |row| {
                    let model = &self.draft.prompts[index].model;
                    let label: SharedString = if model.is_empty() {
                        "未配置模型".into()
                    } else {
                        model.clone().into()
                    };
                    row.child(
                        div()
                            .id("action-model")
                            .max_w(relative(0.45))
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(label.clone())
                            .tooltip(move |window, cx| {
                                Tooltip::new(label.clone()).build(window, cx)
                            }),
                    )
                })
                .when(tab == Tab::Apps, |row| {
                    let target = &self.draft.apps[index].target;
                    row.child(
                        div().max_w(relative(0.45)).overflow_hidden().text_ellipsis().whitespace_nowrap().text_xs().text_color(rgb(palette.muted)).child(
                            if target.is_empty() { "未选择应用".to_string() } else { target.clone() }
                        ),
                    )
                })
                .child(
                    (if active {
                        AppIcon::ChevronDown
                    } else {
                        AppIcon::ChevronRight
                    })
                    .svg(14.0, rgb(palette.muted))
                    .flex_shrink_0(),
                );
            let select = Button::new(format!("custom-select-{}-{index}", tab.code()))
                .ghost()
                .size(px(24.0))
                .px_0()
                .flex_shrink_0()
                .tooltip(if checked { "取消选中" } else { "选中" })
                .accessibility_label(format!(
                    "{}：{title}",
                    if checked { "取消选中" } else { "选中" }
                ))
                .child(
                    (if checked {
                        AppIcon::RadioChecked
                    } else {
                        AppIcon::Circle
                    })
                    .svg(
                        14.0,
                        rgb(if checked {
                            palette.accent
                        } else {
                            palette.muted
                        }),
                    ),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let rows = this.custom_selected.entry(tab).or_default();
                    if !rows.remove(&index) {
                        rows.insert(index);
                    }
                    cx.notify();
                }));
            let remove = Button::new(format!("custom-remove-{}-{index}", tab.code()))
                .ghost()
                .size(px(28.0))
                .px_0()
                .flex_shrink_0()
                .tooltip("删除")
                .accessibility_label(format!("删除：{title}"))
                .child(AppIcon::Trash.svg(14.0, rgb(palette.muted)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    remove_item(&mut this.draft, index);
                    this.custom_editor = custom_editor_after_remove(this.custom_editor, tab, index);
                    if let Some(rows) = this.custom_selected.get_mut(&tab) {
                        *rows = custom_selection_after_remove(rows, index);
                    }
                    this.rebuild_inputs(window, cx);
                }));
            let row = div()
                .id(format!("custom-item-{}-{index}", tab.code()))
                .w_full()
                .flex()
                .items_center()
                .flex_shrink_0()
                .pl_2()
                .pr_1()
                .py_1()
                .rounded_md()
                .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                .hover(|row| row.bg(rgb(palette.accent_soft)))
                .when(active, |row| {
                    row.bg(rgb(palette.accent_soft))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .child(select)
                .child(toggle.on_click(cx.listener(move |this, _, _, cx| {
                    this.custom_editor = (!active).then_some((tab, index));
                    this.prompt_picker = None;
                    this.searcher_browser_picker = None;
                    this.app_jump_picker_open = false;
                    if active && tab == Tab::Prompts {
                        this.prompt_advanced = false;
                    }
                    cx.notify();
                })))
                .child(order)
                .child(remove);
            list = list.child(row);
        }
        let mut root = div().flex().flex_col().gap_3().child(
            card(palette, Theme::global(cx))
                .child(toolbar)
                .child(settings_divider(palette))
                .child(list),
        );
        if let Some(index) = selected {
            root = root.child(self.custom_editor_panel(tab, index, cx));
        }
        root.child(self.hint(description)).into_any_element()
    }

    fn show_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            self.custom_list_scroll = ScrollHandle::new();
            self.custom_list_claim = ClaimState::new();
        }
        self.tab = tab;
        self.capture = None;
        self.appearance_picker = None;
        self.prompt_picker = None;
        self.searcher_browser_picker = None;
        self.app_jump_picker_open = false;
    }

    fn default_output_row(&self, tab: Tab, index: usize, cx: &mut Context<Self>) -> AnyElement {
        use settings_model::{definition_output, set_action_output, ActionOutput};

        let (mode, clipboard, default) = match tab {
            Tab::Scripts => {
                let script = &self.draft.scripts[index];
                (script.output_mode, script.clipboard, ActionOutput::Copy)
            }
            Tab::Apps => {
                let app = &self.draft.apps[index];
                (app.output_mode, app.clipboard, ActionOutput::PopupCopy)
            }
            _ => unreachable!(),
        };
        let current = definition_output(mode, clipboard, default);
        let palette = self.palette;
        setting_row(
            palette,
            "默认输出",
            Some("规则或动作组的输出方式选「跟随动作」时使用此设置。点击右侧按钮切换。"),
            button(
                palette,
                format!("{}-default-output-{index}", tab.code()),
                current.label(),
                false,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let fields = match tab {
                    Tab::Scripts => this
                        .draft
                        .scripts
                        .get_mut(index)
                        .map(|script| (&mut script.output_mode, &mut script.clipboard)),
                    Tab::Apps => this
                        .draft
                        .apps
                        .get_mut(index)
                        .map(|app| (&mut app.output_mode, &mut app.clipboard)),
                    _ => unreachable!(),
                };
                let Some((mode, clipboard)) = fields else {
                    return;
                };
                let next = match definition_output(*mode, *clipboard, default).next() {
                    ActionOutput::Follow => ActionOutput::Copy,
                    output => output,
                };
                let stored = if next == default {
                    ActionOutput::Follow
                } else {
                    next
                };
                set_action_output(mode, clipboard, stored);
                this.issues.clear();
                this.banner = None;
                cx.notify();
            }))
            .into_any_element(),
        )
    }

    fn custom_editor_panel(&self, tab: Tab, index: usize, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let prefix = match tab {
            Tab::Models => "model",
            Tab::Regexps => "regexp",
            Tab::Predicates => "predicate",
            Tab::Prompts => "prompt",
            Tab::Scripts => "script",
            Tab::Searchers => "searcher",
            Tab::Apps => "app",
            _ => unreachable!(),
        };
        let mut actions = div().flex().items_center().gap_2();
        if tab == Tab::Prompts {
            actions = actions.child(
                button_with_icon(
                    palette,
                    "close-prompt-editor",
                    AppIcon::Close,
                    "收起编辑",
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.custom_editor = None;
                    this.prompt_picker = None;
                    this.prompt_advanced = false;
                    cx.notify();
                })),
            );
        }
        let field = |name| format!("{prefix}:{index}:{name}");
        let panel = card(palette, Theme::global(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(section_title(
                        palette,
                        &if tab == Tab::Prompts {
                            "AI 对话模板".into()
                        } else {
                            format!("编辑第 {:02} 项", index + 1)
                        },
                    ))
                    .child(actions),
            )
            .child(settings_divider(palette));
        if tab == Tab::Prompts {
            return panel.gap_3().child(self.prompt_form(index, cx));
        }
        let panel = if tab == Tab::Searchers {
            panel.child(self.searcher_id_browser_row(index, cx))
        } else {
            panel.child(self.field_row(&field("id")))
        };
        match tab {
            Tab::Models => panel
                .child(self.field_row(&field("threshold")))
                .child(self.field_block(&field("sample"))),
            Tab::Regexps => panel
                .child(self.field_row(&field("flags")))
                .child(self.field_block(&field("pattern"))),
            Tab::Predicates => panel.child(self.field_block(&field("script"))),
            Tab::Scripts => panel
                .child(
                    button(
                        palette,
                        "custom-script-language",
                        format!(
                            "语言：{}",
                            script_lang_label(self.draft.scripts[index].lang)
                        ),
                        false,
                    )
                    .self_start()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(script) = this.draft.scripts.get_mut(index) {
                            cycle_script_lang(script);
                            cx.notify();
                        }
                    })),
                )
                .child(self.default_output_row(tab, index, cx))
                .child(self.field_block(&field("script"))),
            Tab::Searchers => panel.child(self.field_block(&field("url"))),
            Tab::Apps => panel
                .child(self.field_row(&field("target")))
                .child(
                    button(
                        palette,
                        "app-jump-select",
                        if self.app_jump_picker_open { "收起应用列表" } else { "选择已安装应用" },
                        false,
                    )
                    .self_start()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.app_jump_picker_open = !this.app_jump_picker_open;
                        if this.app_jump_picker_open {
                            this.app_jump_page = 0;
                            this.load_installed_apps(cx);
                        }
                        cx.notify();
                    })),
                )
                .when(self.app_jump_picker_open, |panel| {
                    panel.child(self.installed_apps_panel(Some(index), cx))
                })
                .child(self.hint("优先切换到已打开的窗口或唤起托盘应用。找不到可切换的窗口时，按下方参数启动应用。"))
                .child(self.field_block(&field("args_template")))
                .child(self.default_output_row(tab, index, cx)),
            _ => unreachable!(),
        }
    }

    /// Browser choices filtered by the current input, mirroring the reference
    /// combobox: hide the list once an exact config value is entered.
    fn browser_choices(query: &str) -> Vec<(&'static str, &'static str)> {
        let input = query.trim().to_ascii_lowercase();
        if SEARCHER_BROWSERS.iter().any(|(_, value)| *value == input) {
            return Vec::new();
        }
        SEARCHER_BROWSERS
            .iter()
            .copied()
            .filter(|(name, value)| {
                input.is_empty()
                    || name.to_ascii_lowercase().contains(&input)
                    || value.contains(&input)
            })
            .collect()
    }

    /// ID and browser selector share one row in the web search editor.
    fn searcher_id_browser_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let id_key = format!("searcher:{index}:id");
        let browser_key = format!("searcher:{index}:browser");
        let id_control = match self.inputs.get(&id_key) {
            Some(entity) => div()
                .w(px(176.0))
                .flex_shrink_0()
                .child(Input::new(entity).w_full())
                .into_any_element(),
            None => div().text_sm().child("（字段未初始化）").into_any_element(),
        };
        let control = div()
            .flex()
            .items_center()
            .gap_2()
            .child(id_control)
            .child(self.searcher_browser_combobox(index, cx));
        let mut col = div().w_full().flex().flex_col().gap_1().child(setting_row(
            palette,
            field_label(&id_key),
            None,
            control.into_any_element(),
        ));
        if self.searcher_browser_picker == Some(index) {
            col = col.child(self.searcher_browser_options_panel(index, cx));
        }
        col.child(self.field_error(&id_key))
            .child(self.field_error(&browser_key))
            .into_any_element()
    }

    fn searcher_browser_combobox(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let key = format!("searcher:{index}:browser");
        let open = self.searcher_browser_picker == Some(index);
        let mut combo = div()
            .w(px(232.0))
            .h(px(32.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .bg(rgb(palette.inset))
            .border_1()
            .border_color(if open {
                rgb(palette.accent)
            } else {
                rgb(palette.border)
            })
            .child(AppIcon::Globe.svg(14.0, rgb(palette.muted)));
        if let Some(entity) = self.inputs.get(&key) {
            combo = combo.child(
                Input::new(entity)
                    .flex_1()
                    .bordered(false)
                    .focus_bordered(false),
            );
        }
        combo
            .child(
                div()
                    .id(format!("searcher-browser-toggle-{index}"))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let opening = this.searcher_browser_picker != Some(index);
                        this.searcher_browser_picker = opening.then_some(index);
                        if opening {
                            this.browser_picker_scroll = ScrollHandle::new();
                            this.browser_picker_claim = ClaimState::new();
                        }
                        cx.notify();
                    }))
                    .child(AppIcon::ChevronDown.svg(12.0, rgb(palette.muted))),
            )
            .into_any_element()
    }

    fn searcher_browser_options_panel(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let key = format!("searcher:{index}:browser");
        let current = self
            .inputs
            .get(&key)
            .map(|entity| entity.read(cx).value().trim().to_string())
            .unwrap_or_default();
        let mut list = div().w_full().flex().flex_col().gap_1().child(
            div()
                .id(format!("searcher-browser-default-{index}"))
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .hover(|style| style.bg(rgb(palette.accent_soft)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_draft_field(
                        &format!("searcher:{index}:browser"),
                        String::new(),
                        window,
                        cx,
                    );
                    this.searcher_browser_picker = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.text))
                        .child("默认浏览器"),
                )
                .child(div().text_xs().text_color(rgb(palette.muted)).child("留空")),
        );
        for (name, value) in Self::browser_choices(&current) {
            let selected = current.eq_ignore_ascii_case(value);
            list = list.child(
                div()
                    .id(format!("searcher-browser-{index}-{value}"))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |el| el.bg(rgb(palette.accent_soft)))
                    .hover(|style| style.bg(rgb(palette.accent_soft)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_draft_field(
                            &format!("searcher:{index}:browser"),
                            value.to_string(),
                            window,
                            cx,
                        );
                        this.searcher_browser_picker = None;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.text))
                            .child(name),
                    )
                    .child(div().text_xs().text_color(rgb(palette.muted)).child(value)),
            );
        }
        div()
            .w_full()
            .flex()
            .justify_end()
            .child(claim_wheel(
                div()
                    .id(format!("searcher-browser-options-{index}"))
                    .w(px(232.0))
                    .max_h(px(240.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.browser_picker_scroll)
                    .p_1()
                    .rounded_md()
                    .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                    .bg(rgb(palette.surface))
                    .border_1()
                    .border_color(inset_panel_border(
                        Theme::global(cx),
                        Some(rgb(palette.border).into()),
                    ))
                    .child(list),
                &self.browser_picker_scroll,
                &self.browser_picker_claim,
            ))
            .into_any_element()
    }

    fn prompt_form(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let field = |name| format!("prompt:{index}:{name}");
        let prompt = &self.draft.prompts[index];
        let advanced = self.prompt_advanced;
        let mut more = div()
            .w_full()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .border_1()
            .border_color(inset_panel_border(
                Theme::global(cx),
                Some(rgb(palette.border).into()),
            ))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("prompt-advanced")
                    .w_full()
                    .min_h(px(36.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .rounded_md()
                    .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                    .px_3()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(palette.accent_soft)))
                    .child(settings_subheading(palette, "更多选项"))
                    .child(
                        (if advanced {
                            AppIcon::ChevronDown
                        } else {
                            AppIcon::ChevronRight
                        })
                        .svg(14.0, rgb(palette.muted)),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.prompt_advanced = !this.prompt_advanced;
                        cx.notify();
                    })),
            );
        if advanced {
            more = more.child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(self.prompt_text_editor(&field("system_prompt"), false))
                    .child(self.field_block(&field("max_tokens")))
                    .child(self.prompt_parameter(
                        &field("temperature"),
                        "温度",
                        prompt.options.temperature,
                        &["0", "0.5", "1.0", "1.5", "2.0"],
                    ))
                    .child(self.prompt_parameter(
                        &field("top_p"),
                        "Top-P",
                        prompt.options.top_p,
                        &["0", "0.5", "1.0"],
                    )),
            );
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.prompt_name(index, cx))
            .child(self.prompt_connection(index, cx))
            .child(setting_row(
                palette,
                "对话提问模式",
                Some("打开弹窗后，发送问题才会请求 AI"),
                switch(palette, "prompt-question-mode", prompt.question_mode)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let prompt = &mut this.draft.prompts[index];
                        prompt.question_mode = !prompt.question_mode;
                        this.banner = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(settings_subheading(palette, "提示词"))
                    .child(self.prompt_translation_controls(index, cx))
                    .child(self.prompt_text_editor(&field("prompt"), true))
                    .child(self.hint("可用变量：{{selection}} 选中文字、{{clipboard}} 剪贴板、{{datetime}} 当前时间。翻译模式还支持 {{sourceLanguage}} 与 {{targetLanguage}}。")),
            )
            .child(more)
    }

    fn prompt_name(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        use crate::action_icons::{ActionIcon, IconSource};
        let key = format!("prompt:{index}:id");
        let source = crate::action_icons::prompt_icon_source(&self.draft.prompts[index]);
        let current_builtin = match source {
            IconSource::Builtin(icon) => Some(icon),
            IconSource::Custom(_) => None,
        };
        let custom_path = match source {
            IconSource::Custom(path) => Some(path.to_string()),
            IconSource::Builtin(_) => None,
        };
        let icon_control = |id: String, icon: ActionIcon, selected: bool| {
            button_base(palette, id, selected)
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    svg()
                        .data(icon.bytes())
                        .size(px(16.0))
                        .text_color(rgb(if selected {
                            palette.on_accent
                        } else {
                            palette.text_soft
                        })),
                )
                .child(icon.label())
        };
        let main_control = if let Some(path) = &custom_path {
            button_base(palette, "prompt-icon-picker", false)
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_2()
                .child(icon_source_element(
                    IconSource::Custom(path.as_str()),
                    16.0,
                    palette.text_soft,
                ))
                .child("自定义")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.prompt_picker = (this.prompt_picker != Some(PromptPicker::Icon))
                        .then_some(PromptPicker::Icon);
                    cx.notify();
                }))
                .into_any_element()
        } else {
            icon_control(
                "prompt-icon-picker".into(),
                current_builtin.unwrap_or(ActionIcon::Ai),
                false,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.prompt_picker =
                    (this.prompt_picker != Some(PromptPicker::Icon)).then_some(PromptPicker::Icon);
                cx.notify();
            }))
            .into_any_element()
        };
        let mut row = div().flex().items_center().gap_2().child(main_control);
        if let Some(input) = self.inputs.get(&key) {
            row = row.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(Input::new(input).w_full()),
            );
        }
        let mut field = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(settings_subheading(palette, "动作名称"))
            .child(row)
            .child(self.field_error(&key));
        if self.prompt_picker == Some(PromptPicker::Icon) {
            let custom_selected = custom_path.is_some();
            let custom_control = button_base(
                palette,
                format!("prompt-icon-custom-{index}"),
                custom_selected,
            )
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .child(match custom_path.as_deref() {
                Some(path) => icon_source_element(
                    IconSource::Custom(path),
                    16.0,
                    if custom_selected {
                        palette.on_accent
                    } else {
                        palette.text_soft
                    },
                ),
                None => AppIcon::Plus
                    .svg(16.0, rgb(palette.text_soft))
                    .into_any_element(),
            })
            .child("自定义图标…")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.pick_custom_prompt_icon(index, cx);
            }));
            field = field.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                    .bg(rgb(palette.bg))
                    .children(ActionIcon::ALL.iter().copied().map(|choice| {
                        icon_control(
                            format!("prompt-icon-{}", choice.id()),
                            choice,
                            current_builtin == Some(choice),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.draft.prompts[index].icon =
                                (choice != ActionIcon::Ai).then(|| choice.id().to_string());
                            this.prompt_picker = None;
                            cx.notify();
                        }))
                    }))
                    .child(custom_control),
            );
        }
        field
    }

    fn prompt_text_editor(&self, key: &str, is_user_prompt: bool) -> Div {
        let palette = self.palette;
        let mut content = div().w_full().flex().flex_col().gap_1();
        if !is_user_prompt {
            content = content.child(settings_subheading(palette, "系统提示词"));
        }
        if let Some(editor) = self.prompt_editors.get(key) {
            content = content.child(Textarea::new(editor).w_full());
        }
        content.child(self.field_error(key))
    }

    fn prompt_parameter(
        &self,
        field: &str,
        title: &'static str,
        value: Option<f64>,
        marks: &[&'static str],
    ) -> Div {
        let palette = self.palette;
        let mut content = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(settings_subheading(palette, title));
        if let Some(slider) = self.prompt_sliders.get(field) {
            content = content.child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .child(
                                Slider::new(slider)
                                    .w_full()
                                    .bg(rgb(palette.accent))
                                    .text_color(rgb(palette.accent)),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .justify_between()
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .children(marks.iter().copied()),
                            ),
                    )
                    .child(
                        div()
                            .w(px(64.0))
                            .flex_shrink_0()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child(value.map_or_else(|| "默认".into(), |n| format!("{n:.1}"))),
                    ),
            );
        }
        content.child(self.field_error(field))
    }

    fn prompt_translation_controls(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        use PromptTranslationMode::{Off, OneWay, TwoWay};
        let prompt = &self.draft.prompts[index];
        let mode = if prompt.translation_pair.is_some() {
            TwoWay
        } else if prompt.target_language.is_some() || prompt.choose_translation_target {
            OneWay
        } else {
            Off
        };
        let mut controls = div()
            .flex()
            .items_center()
            .gap_2()
            .child(settings_subheading(palette, "翻译模式"));
        for (choice, label) in [
            (Off, "关闭"),
            (OneWay, "单向翻译"),
            (TwoWay, "两种语言互译"),
        ] {
            controls = controls.child(
                button(
                    palette,
                    format!("translation-mode-{label}"),
                    label,
                    choice == mode,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if mode == choice {
                        return;
                    }
                    let prompt = &mut this.draft.prompts[index];
                    prompt.choose_translation_target = false;
                    match choice {
                        Off => {
                            prompt.target_language = None;
                            prompt.translation_pair = None;
                        }
                        OneWay => {
                            prompt.target_language = Some(
                                prompt
                                    .translation_pair
                                    .take()
                                    .map_or_else(String::new, |[_, second]| second),
                            );
                        }
                        TwoWay => {
                            let target = prompt.target_language.take().unwrap_or_default();
                            prompt.translation_pair = Some([String::new(), target]);
                        }
                    }
                    this.prompt_picker = None;
                    this.issues.clear();
                    cx.notify();
                })),
            );
        }
        let mut panel = div().flex().flex_col().gap_2().child(controls);
        if mode == OneWay {
            let deferred = prompt.choose_translation_target;
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(settings_subheading(palette, "目标语言选择时机"))
                    .child(
                        button(
                            palette,
                            "translation-fixed",
                            "按预设语言直接翻译",
                            !deferred,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let prompt = &mut this.draft.prompts[index];
                            prompt.choose_translation_target = false;
                            prompt.target_language.get_or_insert_with(String::new);
                            this.issues.clear();
                            cx.notify();
                        })),
                    )
                    .child(
                        button(
                            palette,
                            "translation-confirm",
                            "发送前选择目标语言",
                            deferred,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let prompt = &mut this.draft.prompts[index];
                            prompt.choose_translation_target = true;
                            if prompt.target_language.as_deref() == Some("") {
                                prompt.target_language = None;
                            }
                            this.prompt_picker = None;
                            this.issues.clear();
                            cx.notify();
                        })),
                    ),
            );
            if deferred {
                return panel.child(
                    self.hint("点击划词动作后先预览原文；选好目标语言并点击「翻译」后才发送。"),
                );
            }
        }
        let mut language_row = div().flex().gap_3();
        if let Some(pair) = &prompt.translation_pair {
            language_row = language_row
                .child(self.prompt_language_column(0, "语言 A", &pair[0], cx))
                .child(self.prompt_language_column(1, "语言 B", &pair[1], cx));
        } else if let Some(target) = &prompt.target_language {
            language_row =
                language_row.child(self.prompt_language_column(0, "目标语言", target, cx));
        }
        if mode != Off {
            panel = panel.child(language_row);
        }
        if mode == TwoWay {
            panel = panel.child(self.hint("识别到语言 A 就译为 B，识别到 B 就译为 A；无法确定时由模型判断，仍不明确则译为 B。"));
        }
        if let Some(PromptPicker::Language(slot)) = self.prompt_picker {
            let selected = prompt
                .translation_pair
                .as_ref()
                .map(|pair| pair[slot].as_str())
                .or(prompt.target_language.as_deref())
                .unwrap_or("");
            let other = prompt
                .translation_pair
                .as_ref()
                .map(|pair| pair[1 - slot].as_str());
            let mut choices = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .p_2()
                .rounded_md()
                .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                .bg(rgb(palette.bg));
            for (code, _) in NATURAL_CASES {
                if other == Some(code) {
                    continue;
                }
                choices = choices.child(
                    button(
                        palette,
                        format!("prompt-language-{code}"),
                        settings_model::natural_cn(code),
                        selected == code,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let prompt = &mut this.draft.prompts[index];
                        if let Some(pair) = &mut prompt.translation_pair {
                            pair[slot] = code.into();
                        } else if prompt.target_language.is_some() {
                            prompt.target_language = Some(code.into());
                        }
                        this.prompt_picker = None;
                        this.issues.clear();
                        cx.notify();
                    })),
                );
            }
            panel = panel.child(choices);
        }
        for issue in &self.issues {
            if issue.path == format!("prompts[{index}].translationPair")
                || issue.path == format!("prompts[{index}].targetLanguage")
            {
                panel = panel.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.error))
                        .child(issue.message.clone()),
                );
            }
        }
        panel
    }

    fn prompt_language_column(
        &self,
        slot: usize,
        heading: &'static str,
        code: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let palette = self.palette;
        let label = match settings_model::natural_cn(code) {
            "" if code.is_empty() => "请选择语言",
            "" => code,
            label => label,
        };
        div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap_1()
            .child(settings_subheading(palette, heading))
            .child(self.prompt_choice(
                if slot == 0 {
                    "prompt-language-a"
                } else {
                    "prompt-language-b"
                },
                label.into(),
                PromptPicker::Language(slot),
                true,
                cx,
            ))
    }

    fn prompt_connection(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let prompt = &self.draft.prompts[index];
        let providers = settings_model::prompt_provider_choices(&self.draft);
        let provider = prompt.provider.as_str();
        let has_providers = !providers.is_empty();
        let configured_label = providers
            .iter()
            .find(|(id, _)| *id == provider)
            .map(|(_, label)| *label);
        let provider_label = match (provider, configured_label) {
            ("", _) if !has_providers => "暂无可用供应商".to_string(),
            ("", _) => "请选择供应商".to_string(),
            (_, Some(label)) => label.to_string(),
            (id, None) => format!("{id}（未配置）"),
        };
        let provider_field = format!("prompt:{index}:provider");
        let model_field = format!("prompt:{index}:model");
        let catalog = configured_label.and_then(|_| self.service_catalogs.get(provider));
        let model_label = if prompt.model.is_empty() {
            if provider.is_empty() {
                "请先选择供应商"
            } else {
                "请选择模型"
            }
        } else {
            &prompt.model
        };
        let provider_col = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap_1()
            .child(settings_subheading(palette, "模型提供商"))
            .child(self.prompt_choice(
                "prompt-provider-choice",
                provider_label,
                PromptPicker::Provider,
                has_providers,
                cx,
            ));
        let model_col = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap_1()
            .child(settings_subheading(palette, "模型名称"))
            .child(self.prompt_choice(
                "prompt-model-choice",
                model_label.to_string(),
                PromptPicker::Model,
                !provider.is_empty(),
                cx,
            ));
        let mut root = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().flex().gap_3().child(provider_col).child(model_col));
        let menu = || {
            div()
                .id("prompt-connection-menu")
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                .bg(rgb(palette.bg))
        };
        match self.prompt_picker {
            Some(PromptPicker::Provider) => {
                let mut menu = menu();
                for (i, (id, label)) in providers.into_iter().enumerate() {
                    let selected = id == provider;
                    let id = id.to_string();
                    menu = menu.child(
                        button(
                            palette,
                            format!("prompt-provider-{i}"),
                            label.to_string(),
                            selected,
                        )
                        .flex_shrink_0()
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.choose_prompt_provider(index, &id, window, cx);
                            },
                        )),
                    );
                }
                root = root.child(menu);
            }
            Some(PromptPicker::Model) if !provider.is_empty() => {
                let mut choices = div().flex().flex_col().gap_2();
                if let Some(ModelCatalog::Ready(models)) = catalog
                    .filter(|c| matches!(c, ModelCatalog::Ready(models) if !models.is_empty()))
                {
                    let query = self.prompt_model_filter.read(cx).value();
                    let (page, pages, visible_models) =
                        prompt_model_page(models, &query, self.prompt_model_page);
                    let mut menu = menu().child(Input::new(&self.prompt_model_filter).w_full());
                    if visible_models.is_empty() {
                        menu = menu
                            .child(self.hint("没有匹配的模型，可更换关键词或手动输入模型 ID。"));
                    }
                    for (i, model) in visible_models.into_iter().enumerate() {
                        let model = model.to_string();
                        let row = button(
                            palette,
                            format!("prompt-model-{i}"),
                            model.clone(),
                            model == prompt.model,
                        )
                        .flex_shrink_0()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.set_prompt_model(index, model.clone(), window, cx);
                                this.prompt_picker = None;
                                cx.notify();
                            },
                        ));
                        #[cfg(test)]
                        let row = if let Some(probe) =
                            self.prompt_menu_probe.clone().filter(|_| i == 0)
                        {
                            div()
                                .on_children_prepainted(move |bounds, _, _| {
                                    probe.set(bounds.first().map(Bounds::center));
                                })
                                .child(row)
                                .into_any_element()
                        } else {
                            row.into_any_element()
                        };
                        menu = menu.child(row);
                    }
                    if pages > 1 {
                        let nav = |id, label, target: Option<usize>, cx: &mut Context<Self>| {
                            let control = button(palette, id, label, false);
                            if let Some(target) = target {
                                control.on_click(cx.listener(move |this, _, _, cx| {
                                    this.prompt_model_page = target;
                                    cx.notify();
                                }))
                            } else {
                                control.opacity(0.45).cursor_default()
                            }
                        };
                        menu = menu.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(nav("prompt-model-prev", "上一页", page.checked_sub(1), cx))
                                .child(self.hint(&format!("第 {} / {pages} 页", page + 1)))
                                .child(nav(
                                    "prompt-model-next",
                                    "下一页",
                                    (page + 1 < pages).then_some(page + 1),
                                    cx,
                                )),
                        );
                    }
                    choices = choices.child(menu);
                }
                root = root.child(
                    choices.child(
                        button(palette, "prompt-model-manual", "手动输入模型 ID", false)
                            .self_start()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.prompt_picker = Some(PromptPicker::ManualModel);
                                cx.notify();
                            })),
                    ),
                );
            }
            Some(PromptPicker::ManualModel) if !provider.is_empty() => {
                root = root.child(self.field_block(&model_field));
            }
            _ => {}
        }
        if configured_label.is_none() {
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.hint("请在服务凭证中配置供应商，或选择可用的本地服务。"))
                    .child(
                        button(palette, "prompt-go-to-services", "服务凭证", false)
                            .flex_shrink_0()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_tab(Tab::Services);
                                cx.notify();
                            })),
                    ),
            );
        } else {
            let status = match catalog {
                None => "尚未拉取模型，也可手动输入模型 ID。",
                Some(ModelCatalog::Loading(_)) => "正在拉取模型…",
                Some(ModelCatalog::Ready(models)) if models.is_empty() => {
                    "服务未返回模型，可手动输入模型 ID。"
                }
                Some(ModelCatalog::Ready(_)) => "可从当前供应商的模型列表中选择。",
                Some(ModelCatalog::Failed(error)) => error.as_str(),
            };
            let mut row = div().flex().items_center().gap_2().child(self.hint(status));
            if !matches!(catalog, Some(ModelCatalog::Loading(_)))
                && !matches!(catalog, Some(ModelCatalog::Ready(models)) if !models.is_empty())
            {
                let service = provider.to_string();
                row = row.child(
                    button(palette, "prompt-fetch-models", "拉取模型", false)
                        .flex_shrink_0()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.prompt_picker != Some(PromptPicker::ManualModel) {
                                this.prompt_picker = Some(PromptPicker::Model);
                                this.reset_prompt_model_filter(window, cx);
                            }
                            this.refresh_service_catalog(service.clone(), cx);
                        })),
                );
            }
            root = root.child(row);
        }
        root = root.child(self.field_error(&provider_field));
        if self.prompt_picker != Some(PromptPicker::ManualModel) {
            root = root.child(self.field_error(&model_field));
        }
        root
    }

    fn prompt_choice(
        &self,
        id: &'static str,
        label: String,
        picker: PromptPicker,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let control = button_base(palette, id, false)
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .min_w(px(0.0))
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(label),
            )
            .child(AppIcon::ChevronDown.svg(12.0, rgb(palette.muted)));
        if enabled {
            control
                .hover(|style| style.bg(rgb(palette.accent_soft)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.prompt_picker = if this.prompt_picker == Some(picker) {
                        None
                    } else {
                        if picker == PromptPicker::Model {
                            this.reset_prompt_model_filter(window, cx);
                        }
                        Some(picker)
                    };
                    cx.notify();
                }))
        } else {
            control.opacity(0.55).cursor_default()
        }
    }

    fn choose_prompt_provider(
        &mut self,
        index: usize,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prompt) = self.draft.prompts.get_mut(index) {
            if settings_model::select_prompt_provider(prompt, id) {
                let key = format!("prompt:{index}:provider");
                self.on_field_change(&key, id.to_string(), cx);
                self.set_prompt_model(index, String::new(), window, cx);
            }
        }
        self.prompt_picker = if matches!(self.service_catalogs.get(id), Some(ModelCatalog::Ready(models)) if !models.is_empty())
        {
            self.reset_prompt_model_filter(window, cx);
            Some(PromptPicker::Model)
        } else {
            None
        };
        cx.notify();
    }

    fn reset_prompt_model_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt_model_page = 0;
        self.prompt_model_filter
            .update(cx, |state, cx| state.set_value("", window, cx));
    }

    fn set_prompt_model(
        &mut self,
        index: usize,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = format!("prompt:{index}:model");
        self.on_field_change(&key, value.clone(), cx);
        if let Some(input) = self.inputs.get(&key) {
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }

    fn refresh_service_catalog(&mut self, service: String, cx: &mut Context<Self>) {
        if matches!(
            self.service_catalogs.get(&service),
            Some(ModelCatalog::Loading(_))
        ) {
            return;
        }
        let provider = match resolve_provider(&service, &self.draft) {
            Ok(provider) => provider,
            Err(error) => {
                let message = match error {
                    ProviderError::MissingKey(_) => "请先填写 API Key",
                    ProviderError::MissingBaseUrl(_) => "请先填写服务地址",
                    ProviderError::Unsupported(_) => "找不到该服务",
                };
                self.service_catalogs
                    .insert(service, ModelCatalog::Failed(message.into()));
                cx.notify();
                return;
            }
        };
        self.catalog_request_id = self.catalog_request_id.wrapping_add(1);
        let id = self.catalog_request_id;
        self.service_catalogs
            .insert(service.clone(), ModelCatalog::Loading(id));
        cx.notify();
        let (send, receive) = tokio::sync::oneshot::channel();
        let anthropic = service == "anthropic";
        if std::thread::Builder::new()
            .name("rustytext-models".into())
            .spawn(move || {
                let _ = send.send(crate::ai::fetch_service_models(provider, anthropic));
            })
            .is_err()
        {
            self.service_catalogs
                .insert(service, ModelCatalog::Failed("无法启动拉取任务".into()));
            cx.notify();
            return;
        }
        cx.spawn(async move |view, cx| {
            let result = receive.await.unwrap_or_else(|_| Err("拉取任务已中止".into()));
            let _ = view.update(cx, |this, cx| {
                if matches!(this.service_catalogs.get(&service), Some(ModelCatalog::Loading(current)) if *current == id) {
                    this.service_catalogs.insert(service, match result {
                        Ok(models) => ModelCatalog::Ready(models),
                        Err(error) => ModelCatalog::Failed(error),
                    });
                    cx.notify();
                }
            });
        }).detach();
    }

    fn service_controls(&self, service: &str, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let mut root = div().flex().flex_col().gap_2();
        if service.trim().is_empty() {
            return root.child(self.hint("请先填写服务名称。"));
        }
        let expanded = self.expanded_service_options.contains(service);
        let disclosure_service = service.to_string();
        root = root.child(
            button_with_icon(
                palette,
                format!("service-options-{service}"),
                if expanded {
                    AppIcon::ChevronDown
                } else {
                    AppIcon::ChevronRight
                },
                "模型与思考设置",
                false,
            )
            .self_start()
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.expanded_service_options.remove(&disclosure_service) {
                    this.expanded_service_options
                        .insert(disclosure_service.clone());
                }
                cx.notify();
            })),
        );
        if expanded {
            root = root.child(self.service_model_settings(service, cx));
        }
        root
    }

    fn service_model_settings(&self, service: &str, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let mut root = div().flex().flex_col().gap_2();
        let service_id = service.to_string();
        let catalog = self.service_catalogs.get(service);
        let loading = matches!(catalog, Some(ModelCatalog::Loading(_)));
        let grab = button(
            palette,
            format!("fetch-models-{service}"),
            if loading {
                "拉取中…"
            } else {
                "拉取模型"
            },
            false,
        );
        let grab = if loading {
            grab
        } else {
            grab.on_click(cx.listener(move |this, _, _, cx| {
                this.refresh_service_catalog(service_id.clone(), cx)
            }))
        };
        let status = match catalog {
            None => "读取可用模型 ID；不下载模型文件。".into(),
            Some(ModelCatalog::Loading(_)) => "正在查询服务的模型列表…".into(),
            Some(ModelCatalog::Ready(models)) if models.is_empty() => {
                "服务未返回可用模型，可在提示词中手动填写。".into()
            }
            Some(ModelCatalog::Ready(models)) => {
                format!("已拉取 {} 个模型，可在该服务的提示词中选择。", models.len())
            }
            Some(ModelCatalog::Failed(error)) => error.clone(),
        };
        root = root.child(setting_row(
            palette,
            "模型列表",
            Some(&status),
            grab.into_any_element(),
        ));
        if let Some(ModelCatalog::Ready(models)) = catalog {
            if !models.is_empty() {
                let sample = models
                    .iter()
                    .take(6)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("、");
                root = root.child(self.hint(&format!(
                    "{sample}{}",
                    if models.len() > 6 { " 等" } else { "" }
                )));
            }
        }
        let setting = self
            .draft
            .service_thinking
            .get(service)
            .copied()
            .unwrap_or_default();
        let mut modes = div().flex().flex_row().gap_1();
        for (mode, label, key) in [
            (ThinkingMode::Default, "跟随服务", "default"),
            (ThinkingMode::Enabled, "开启", "on"),
            (ThinkingMode::Disabled, "关闭", "off"),
        ] {
            let service = service.to_string();
            modes = modes.child(
                button(
                    palette,
                    format!("thinking-mode-{service}-{key}"),
                    label,
                    setting.mode == mode,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.draft
                        .service_thinking
                        .entry(service.clone())
                        .or_default()
                        .mode = mode;
                    cx.notify();
                })),
            );
        }
        root = root.child(setting_row(
            palette,
            "思考开关",
            Some("跟随服务时不发送额外参数；部分模型不能关闭或不支持思考。"),
            modes.into_any_element(),
        ));
        if setting.mode == ThinkingMode::Enabled {
            let mut levels = div().flex().flex_row().gap_1();
            let labels = if service == "deepseek" {
                ["低", "高", "最高"]
            } else {
                ["低", "中", "高"]
            };
            for (effort, label, key) in [
                (ThinkingEffort::Low, labels[0], "low"),
                (ThinkingEffort::Medium, labels[1], "medium"),
                (ThinkingEffort::High, labels[2], "high"),
            ] {
                let service = service.to_string();
                levels = levels.child(
                    button(
                        palette,
                        format!("thinking-effort-{service}-{key}"),
                        label,
                        setting.effort == effort,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.draft
                            .service_thinking
                            .entry(service.clone())
                            .or_default()
                            .effort = effort;
                        cx.notify();
                    })),
                );
            }
            root = root.child(setting_row(
                palette,
                "思考强度",
                Some("仅对支持强度设置的模型生效。"),
                levels.into_any_element(),
            ));
        }
        root
    }

    fn services_tab(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let mut root =
            div().flex().flex_col().gap_4().child(
                card(palette, Theme::global(cx))
                    .child(section_title(palette, "服务凭证"))
                    .child(self.hint(
                        "API Key 加密保存。拉取模型可直接使用当前输入；思考设置需保存并应用。",
                    )),
            );
        let mut builtins =
            card(palette, Theme::global(cx)).child(section_title(palette, "内置服务"));
        for (index, (service, title, field)) in BUILTIN_SERVICES.into_iter().enumerate() {
            if index > 0 {
                builtins = builtins.child(settings_divider(palette));
            }
            let expanded = self.expanded_builtin_services.contains(service);
            let chevron =
                AppIcon::ChevronDown
                    .svg(18.0, rgb(palette.muted))
                    .when(expanded, |icon| {
                        icon.with_transformation(Transformation::rotate(Radians(
                            std::f32::consts::PI,
                        )))
                    });
            let toggle = Button::new(format!("builtin-service-{service}"))
                .ghost()
                .size(px(28.0))
                .w(px(28.0))
                .h(px(28.0))
                .px_0()
                .cursor_pointer()
                .accessibility_label(title)
                .aria_expanded(expanded)
                .child(chevron)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.expanded_builtin_services.remove(service) {
                        this.expanded_builtin_services.insert(service);
                    }
                    cx.notify();
                }));
            builtins = builtins.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(settings_subheading(palette, title))
                    .child(toggle),
            );
            if expanded {
                let details = if service == "deepseek"
                    && self
                        .draft
                        .providers
                        .iter()
                        .any(|provider| provider.name == service)
                {
                    self.hint("已有同名自定义服务，原提示词继续使用自定义地址。要启用内置 DeepSeek，请先修改自定义服务名及对应提示词的 Provider。")
                } else {
                    self.service_model_settings(service, cx).into_any_element()
                };
                builtins = builtins.child(self.field_block(field)).child(details);
            }
        }
        root = root.child(builtins);
        let providers = self.draft.providers.clone();
        let mut custom = card(palette, Theme::global(cx))
            .child(section_title(palette, "自定义 OpenAI 兼容服务"))
            .child(self.hint(
                "在提示词的 Provider 字段填写服务名即可使用。所有内置与自定义服务都按参考实现调用 OpenAI 兼容 /chat/completions 端点。",
            ));
        custom = custom.child(
            button_with_icon(
                palette,
                "add-provider",
                AppIcon::Plus,
                "添加自定义服务",
                true,
            )
            .self_start()
            .on_click(cx.listener(|this, _, window, cx| {
                add_provider(&mut this.draft);
                this.rebuild_inputs(window, cx);
            })),
        );
        root = root.child(custom);

        for (pi, provider) in providers.iter().enumerate() {
            let card_el = card(palette, Theme::global(cx))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(div().text_lg().font_weight(FontWeight::BOLD).child(format!(
                            "服务 {}",
                            if provider.name.is_empty() {
                                "(未命名)"
                            } else {
                                &provider.name
                            }
                        )))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(
                                    icon_button(
                                        palette,
                                        format!("provider-up-{pi}"),
                                        AppIcon::ArrowUp,
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            move_provider(&mut this.draft, pi, -1);
                                            this.rebuild_inputs(window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    icon_button(
                                        palette,
                                        format!("provider-down-{pi}"),
                                        AppIcon::ArrowDown,
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            move_provider(&mut this.draft, pi, 1);
                                            this.rebuild_inputs(window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    button_with_icon(
                                        palette,
                                        format!("provider-remove-{pi}"),
                                        AppIcon::Trash,
                                        "删除",
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            if let Some(provider) = this.draft.providers.get(pi) {
                                                this.service_catalogs.remove(&provider.name);
                                            }
                                            remove_provider(&mut this.draft, pi);
                                            this.rebuild_inputs(window, cx);
                                        },
                                    )),
                                ),
                        ),
                )
                .child(self.field_block(&format!("provider:{pi}:name")))
                .child(self.field_block(&format!("provider:{pi}:base_url")))
                .child(self.field_block(&format!("provider:{pi}:api_key")));
            let valid_name = !is_builtin_service(&provider.name)
                && providers
                    .iter()
                    .filter(|other| other.name == provider.name)
                    .count()
                    == 1;
            root = root.child(if valid_name {
                card_el.child(self.service_controls(&provider.name, cx))
            } else {
                card_el.child(
                    self.hint("请使用唯一且不与内置服务重复的名称，才能配置模型和思考选项。"),
                )
            });
        }
        root.into_any_element()
    }

    fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update_check, UpdateCheck::Checking) {
            return;
        }
        self.update_check = UpdateCheck::Checking;
        cx.notify();
        let version = self.version;
        let (send, receive) = tokio::sync::oneshot::channel();
        if std::thread::Builder::new()
            .name("rustytext-update-check".into())
            .spawn(move || {
                let _ = send.send(updates::check_latest_release(version));
            })
            .is_err()
        {
            self.update_check = UpdateCheck::Finished(Err("无法启动更新检查，请重试。".into()));
            cx.notify();
            return;
        }
        cx.spawn(async move |view, cx| {
            let result = receive
                .await
                .unwrap_or_else(|_| Err("更新检查已中止，请重试。".into()));
            let _ = view.update(cx, |this, cx| {
                this.update_check = UpdateCheck::Finished(result);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_contact_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let palette = self.palette;
        let settings = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let settings = settings.clone();
            dialog
                .title("联系我们")
                .centered()
                .width(px(336.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(div().text_sm().child("RustyText 体验交流群"))
                        .child(img(contact_qr_image()).size(px(256.0)).rounded_md())
                        .child(div().text_sm().child(format!("QQ群号：{CONTACT_QQ_GROUP}")))
                        .child(
                            button_with_icon(
                                palette,
                                "about-copy-group-number",
                                AppIcon::Copy,
                                "复制群号",
                                true,
                            )
                            .on_click(move |_, window, cx| {
                                let result = crate::platform::clipboard::set_clipboard_text(
                                    CONTACT_QQ_GROUP,
                                );
                                let _ = settings.update(cx, |this, cx| {
                                    this.banner = Some(match result {
                                        Ok(()) => Banner::ok("已复制群号到剪贴板"),
                                        Err(err) => Banner::err(format!("复制失败：{err}")),
                                    });
                                    cx.notify();
                                });
                                window.close_dialog(cx);
                            }),
                        ),
                )
        });
    }

    fn about_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let theme = Theme::global(cx);
        let check = if matches!(self.update_check, UpdateCheck::Checking) {
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child("检查中…")
                .into_any_element()
        } else {
            text_link(palette, "about-check-update")
                .child("检查更新")
                .on_click(cx.listener(|this, _, _, cx| this.check_for_updates(cx)))
                .into_any_element()
        };
        let status = match &self.update_check {
            UpdateCheck::Finished(Ok(Some(version))) => Some(format!("发现新版本 v{version}")),
            UpdateCheck::Finished(Ok(None)) => Some("当前版本已是最新。".into()),
            UpdateCheck::Finished(Err(error)) => Some(error.clone()),
            _ => None,
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                card(palette, theme)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(img(brand_icon()).size(px(48.0)).flex_shrink_0())
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .items_baseline()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(20.0))
                                            .font_weight(FontWeight::BOLD)
                                            .child(crate::APP_NAME),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(palette.muted))
                                            .child(format!("v{}", self.version)),
                                    ),
                            )
                            .child(div().flex_shrink_0().child(check)),
                    )
                    .when_some(status, |card, status| {
                        let mut row = div().flex().flex_col().gap_2().child(self.hint(&status));
                        if matches!(&self.update_check, UpdateCheck::Finished(Ok(Some(_)))) {
                            row = row.child(
                                text_link(palette, "about-open-release")
                                    .self_start()
                                    .child("查看发布页")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if !crate::platform::open_target(RELEASES_URL) {
                                            this.banner =
                                                Some(Banner::err("无法打开 GitHub 发布页。"));
                                            cx.notify();
                                        }
                                    })),
                            );
                        }
                        card.child(row)
                    })
                    .child(settings_divider(palette))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_5()
                            .child(
                                text_link(palette, "about-open-repository")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(AppIcon::GitHub.svg(16.0, rgb(palette.accent)))
                                    .child("GitHub 仓库")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if !crate::platform::open_target(REPOSITORY_URL) {
                                            this.banner =
                                                Some(Banner::err("无法打开 GitHub 仓库。"));
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child({
                                let mut website = text_link(palette, "about-open-website")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(AppIcon::Globe.svg(16.0, rgb(palette.accent)))
                                    .child("网站与动作库");
                                if WEBSITE_URL.trim().is_empty() {
                                    website = website.opacity(0.5).cursor_default();
                                } else {
                                    website = website.on_click(cx.listener(|this, _, _, cx| {
                                        if !crate::platform::open_target(WEBSITE_URL) {
                                            this.banner =
                                                Some(Banner::err("无法打开网站链接。"));
                                            cx.notify();
                                        }
                                    }));
                                }
                                website
                            }),
                    ),
            )
            .child(
                about_action_card(palette, theme, "about-contact", "联系我们")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_contact_dialog(window, cx);
                    })),
            )
            .child(
                about_action_card(palette, theme, "about-uninstall", "卸载")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Err(err) = open_uninstaller() {
                            this.banner = Some(Banner::err(err));
                            cx.notify();
                        }
                    })),
            )
            .into_any_element()
    }

    /// Configuration folder / export / import cards, folded into the
    /// consolidated General Settings page.
    fn config_card(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let include = self.export_include_secrets;
        let mut config_card = card(palette, Theme::global(cx))
            .child(section_title(palette, "配置管理"))
            .child(settings_subheading(palette, "配置文件夹"))
            .child(div().text_sm().text_color(rgb(palette.text)).child(self.config_path.clone()))
            .child(self.hint(
                "配置和运行日志使用独立目录，不会读写原版或 Lite 的设置。API 密钥由 Windows DPAPI（当前用户）加密，保存在同目录的 secrets.dat。",
            ))
            .child(
                button_with_icon(palette, "open-config-folder",
                    AppIcon::FolderOpen,
                    "打开配置文件夹…",
                    false,
                )
                .self_start()
                .on_click(cx.listener(|_, _, _, _| crate::open_config_folder())),
            )
            .child(settings_divider(palette))
            .child(settings_subheading(palette, "导出配置"))
            .child(self.hint(
                "导出为原生 schemaVersion 1 JSON；默认脱敏，不含任何 API 密钥。勾选包含密钥后将明文写入导出文件，请仅在可信位置保存并在用完后删除。",
            ))
            .child(setting_row(palette, "导出包含密钥",
                Some(if include {
                    "已开启：导出文件将包含明文密钥，请谨慎保管"
                } else {
                    "已关闭（默认）：导出内容已脱敏，不含任何密钥"
                }),
                switch(palette, "toggle-export-secrets", include)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.export_include_secrets = !this.export_include_secrets;
                        cx.notify();
                    }))
                    .into_any_element(),
            ))
            .child(
                button_with_icon(palette, "export-json", AppIcon::Export, "导出为 JSON 文件…", true)
                    .self_start()
                    .on_click(cx.listener(|this, _, _, cx| this.export_to_file(cx))),
            )
            .child(settings_divider(palette))
            .child(settings_subheading(palette, "导入配置"))
            .child(self.hint(
                "支持导入 RustyText 原生配置 JSON。导入先生成逐项报告，不会在应用前修改当前配置；不支持的规则/定义仍保留在配置中并明确标注，不会静默丢弃。",
            ))
            .child(
                button_with_icon(palette, "pick-import", AppIcon::Import, "选择 JSON 文件并生成报告…", true)
                    .self_start()
                    .on_click(cx.listener(|this, _, _, cx| this.pick_import_file(cx))),
            );

        if let Some(preview) = &self.import_preview {
            let (supported, converted, unsupported) = preview.report.counts();
            config_card = config_card.child(
                div()
                    .w_full()
                    .p_3()
                    .rounded_md()
                    .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                    .bg(rgb(palette.inset))
                    .border_1()
                    .border_color(inset_panel_border(
                        Theme::global(cx),
                        Some(rgb(palette.border).into()),
                    ))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("来源：{}", preview.path)),
                    )
                    .child(div().text_sm().text_color(rgb(palette.text_soft)).child(
                        match &preview.report.source_meta {
                            Some(meta) => format!("{} · 来源：{meta}", preview.report.summary()),
                            None => preview.report.summary(),
                        },
                    ))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette.text_soft))
                            .child(format!(
                                "共 {} 项：支持 {} / 需转换 {} / 不支持 {}",
                                preview.report.items.len(),
                                supported,
                                converted,
                                unsupported
                            )),
                    )
                    .child(if preview.report.applicable {
                        div()
                            .text_sm()
                            .text_color(rgb(palette.success))
                            .child("无阻塞问题，可应用到当前配置并原子保存。")
                    } else {
                        div()
                            .text_sm()
                            .text_color(rgb(palette.error))
                            .child(format!(
                                "存在阻塞问题（需修正后重新导入）：{}",
                                format_issues(&preview.report.issues)
                            ))
                    }),
            );

            let mut actions = div().flex().flex_row().gap_2();
            if preview.report.applicable {
                actions = actions.child(
                    button_with_icon(
                        palette,
                        "apply-import",
                        AppIcon::Check,
                        "应用到当前配置并保存",
                        true,
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.apply_import_preview(window, cx)),
                    ),
                );
            }
            actions = actions.child(
                button_with_icon(
                    palette,
                    "cancel-import",
                    AppIcon::Close,
                    "取消导入预览",
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.import_preview = None;
                    this.banner = Some(Banner::ok("已取消导入预览，配置未改动"));
                    cx.notify();
                })),
            );
            config_card = config_card.child(actions);

            let mut report_list = div().flex().flex_col().gap_1().child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("逐项报告"),
            );
            for entry in &preview.report.items {
                let color = match entry.status {
                    ImportStatus::Supported => palette.success,
                    ImportStatus::Converted => palette.warning,
                    ImportStatus::Unsupported => palette.error,
                };
                let bg = match entry.status {
                    ImportStatus::Supported => palette.success_bg,
                    ImportStatus::Converted => palette.warning_bg,
                    ImportStatus::Unsupported => palette.error_bg,
                };
                report_list = report_list.child(
                    div()
                        .w_full()
                        .p_2()
                        .rounded_md()
                        .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                        .bg(rgb(palette.surface))
                        .border_1()
                        .border_color(inset_panel_border(Theme::global(cx), None))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .when_some(palette.surface_radius, |el, radius| {
                                    el.rounded(radius / 2.)
                                })
                                .bg(rgb(bg))
                                .text_color(rgb(color))
                                .text_sm()
                                .child(entry.status.label()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("{}  ({})", entry.label, entry.path)),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(palette.text_soft))
                                        .child(entry.message.clone()),
                                ),
                        ),
                );
            }
            config_card = config_card.child(report_list);
        }

        config_card.into_any_element()
    }
}

fn apply_slider_value(settings: &mut Settings, key: &str, value: i64) {
    match key {
        "toolbar.offset_x" => settings.toolbar_position_offset_x = value.clamp(-200, 200),
        "toolbar.offset_y" => settings.toolbar_position_offset_y = value.clamp(-200, 200),
        "appearance.unified_corner_radius" => {
            settings.unified_corner_radius =
                value.clamp(UNIFIED_CORNER_RADIUS_MIN, UNIFIED_CORNER_RADIUS_MAX);
        }
        "appearance.settings_corner_radius" => {
            settings.settings_corner_radius =
                value.clamp(SETTINGS_CORNER_RADIUS_MIN, SETTINGS_CORNER_RADIUS_MAX);
        }
        "toolbar.corner_radius" => {
            settings.toolbar_corner_radius = value.clamp(0, TOOLBAR_CORNER_RADIUS_MAX)
        }
        "toolbar.opacity" => {
            settings.toolbar_opacity = value.clamp(TOOLBAR_OPACITY_MIN, TOOLBAR_OPACITY_MAX)
        }
        "toolbar.size" => {
            settings.toolbar_scale = value.clamp(TOOLBAR_SCALE_MIN, TOOLBAR_SCALE_MAX);
        }
        "toolbar.animation_duration" => settings.toolbar_animation_duration = value.clamp(50, 300),
        "toolbar.auto_hide_delay" => settings.toolbar_auto_hide_delay = value.clamp(1, 10),
        "popup.corner_radius" => {
            settings.popup_corner_radius = value.clamp(0, POPUP_CORNER_RADIUS_MAX)
        }
        "popup.opacity" => {
            settings.popup_opacity = value.clamp(POPUP_OPACITY_MIN, POPUP_OPACITY_MAX)
        }
        "popup.font_size" => settings.popup_font_size = value.clamp(12, 18),
        _ => {}
    }
}

fn apply_appearance_choice(settings: &mut Settings, kind: AppearancePicker, value: &str) {
    match kind {
        AppearancePicker::ActionCount => {
            if let Ok(count) = value.parse::<i64>() {
                settings.toolbar_action_count = count.clamp(0, 12);
            }
        }
        AppearancePicker::ToolbarPosition => {
            settings.toolbar_position = match value {
                "top" => ToolbarPosition::Top,
                "top-right" => ToolbarPosition::TopRight,
                "right" => ToolbarPosition::Right,
                "bottom" => ToolbarPosition::Bottom,
                _ => ToolbarPosition::BottomRight,
            };
        }
        AppearancePicker::Animation => {
            settings.toolbar_animation = match value {
                "fade" => ToolbarAnimation::Fade,
                "scale" => ToolbarAnimation::Scale,
                "none" => ToolbarAnimation::None,
                _ => ToolbarAnimation::Fly,
            };
        }
    }
}

fn appearance_kind_code(kind: AppearancePicker) -> &'static str {
    match kind {
        AppearancePicker::ActionCount => "actions",
        AppearancePicker::ToolbarPosition => "position",
        AppearancePicker::Animation => "animation",
    }
}

fn toolbar_position_label(position: ToolbarPosition) -> &'static str {
    match position {
        ToolbarPosition::Top => "上",
        ToolbarPosition::TopRight => "右上",
        ToolbarPosition::Right => "右",
        ToolbarPosition::Bottom => "下",
        ToolbarPosition::BottomRight => "右下",
    }
}

fn toolbar_animation_label(animation: ToolbarAnimation) -> &'static str {
    match animation {
        ToolbarAnimation::Fly => "飞入",
        ToolbarAnimation::Fade => "淡入",
        ToolbarAnimation::Scale => "缩放",
        ToolbarAnimation::None => "无",
    }
}

fn appearance_divider(palette: Palette) -> AnyElement {
    div()
        .w_full()
        .h(px(1.0))
        .bg(rgb(palette.divider))
        .into_any_element()
}

fn preview_text(text: &str, max_chars: usize) -> String {
    let flattened = text.replace(['\r', '\n'], " ");
    if flattened.chars().count() <= max_chars {
        flattened
    } else {
        let mut out: String = flattened.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn card(palette: Palette, theme: &Theme) -> Div {
    let base = div()
        .w_full()
        .p_4()
        .rounded_xl()
        .when_some(palette.surface_radius, |el, radius| el.rounded(radius))
        .bg(rgb(palette.surface))
        .border_1()
        .border_color(theme.border)
        .flex()
        .flex_col()
        .gap_2();
    if theme.is_dark() {
        base
    } else {
        // GPUI's shadow_sm preset has two layers; Kit's sm token is single-layer.
        base.shadow(theme.shadow_tokens().sm)
    }
}

fn about_action_card(
    palette: Palette,
    theme: &Theme,
    id: &'static str,
    label: &'static str,
) -> Stateful<Div> {
    card(palette, theme)
        .id(id)
        .flex_row()
        .items_center()
        .justify_between()
        .px_4()
        .py_2()
        .cursor_pointer()
        .hover(|style| style.bg(rgb(palette.accent_soft)))
        .child(div().text_sm().child(label))
        .child(
            div()
                .size(px(28.0))
                .rounded_full()
                .bg(rgb(palette.inset))
                .flex()
                .items_center()
                .justify_center()
                .child(AppIcon::ChevronRight.svg(14.0, rgb(palette.text_soft))),
        )
}

fn inset_panel_border(theme: &Theme, light_border_override: Option<Hsla>) -> Hsla {
    if theme.is_dark() {
        // Keep nested outlines quieter than the outer card without changing widths.
        theme.border.opacity(0.55)
    } else {
        light_border_override.unwrap_or_else(|| theme.border.opacity(0.5))
    }
}

fn settings_divider(palette: Palette) -> Div {
    div()
        .w_full()
        .h(px(1.0))
        .flex_shrink_0()
        .bg(rgb(palette.border))
}

fn settings_subheading(palette: Palette, title: &'static str) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette.text))
        .child(title)
}

fn section_title(palette: Palette, title: &str) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .pb_1()
        .child(
            div()
                .w(px(4.0))
                .h(px(14.0))
                .rounded_full()
                .bg(rgb(palette.accent)),
        )
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(palette.text))
                .child(title.to_string()),
        )
}

/// One settings row: label (plus optional hint) on the left, control on the
/// right, mirroring the reference `Setting` rows (label / control fieldsets).
fn setting_row(
    palette: Palette,
    label: impl Into<SharedString>,
    hint: Option<&str>,
    control: AnyElement,
) -> AnyElement {
    let mut left = div().flex().flex_col().gap_1().flex_1().min_w(px(0.0));
    left = left.child(
        div()
            .text_sm()
            .text_color(rgb(palette.text))
            .child(label.into()),
    );
    if let Some(hint) = hint {
        left = left.child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child(hint.to_string()),
        );
    }
    div()
        .w_full()
        .py_2()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_4()
        .child(left)
        .child(control)
        .into_any_element()
}

/// Switch-shaped toggle (track + thumb), replacing the old text buttons.
fn switch(palette: Palette, id: impl Into<ElementId>, checked: bool) -> Stateful<Div> {
    let track = if checked {
        rgb(palette.accent)
    } else {
        rgb(palette.track_off)
    };
    let base = div()
        .id(id)
        .w(px(40.0))
        .h(px(22.0))
        .rounded_full()
        .bg(track)
        .p_0p5()
        .flex()
        .flex_row()
        .items_center()
        .cursor_pointer()
        .child(
            div()
                .w(px(18.0))
                .h(px(18.0))
                .rounded_full()
                .bg(rgb(if checked {
                    palette.on_accent
                } else {
                    palette.thumb_off
                })),
        );
    if checked {
        base.justify_end()
    } else {
        base.justify_start()
    }
}

/// Inline icon size inside a labelled button (matches `text_sm`).
const BUTTON_ICON_PX: f32 = 14.0;
/// Icon size inside a compact icon-only button.
const ICON_BUTTON_PX: f32 = 16.0;
/// Padding around the icon in a compact icon-only button.
const ICON_BUTTON_PAD_PX: f32 = 6.0;

fn button_color(palette: Palette, primary: bool) -> u32 {
    if primary {
        palette.on_accent
    } else {
        palette.text_soft
    }
}

/// Borderless inline link: keeps the text/action without button chrome.
fn text_link(palette: Palette, id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .text_sm()
        .text_color(rgb(palette.accent))
        .cursor_pointer()
        .hover(move |style| style.text_color(rgb(palette.text)))
}

/// Shared button chrome: bordered rounded surface with small text and pointer.
fn button_base(palette: Palette, id: impl Into<ElementId>, primary: bool) -> Stateful<Div> {
    let base = div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
        .border_1()
        .text_sm()
        .cursor_pointer();
    if primary {
        base.bg(rgb(palette.accent))
            .border_color(rgb(palette.accent))
            .text_color(rgb(palette.on_accent))
    } else {
        base.bg(rgb(palette.surface))
            .border_color(rgb(palette.track_off))
            .text_color(rgb(palette.text_soft))
    }
}

fn button(
    palette: Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
) -> Stateful<Div> {
    button_base(palette, id, primary).child(label.into())
}

/// Text button with a leading monochrome vector icon tinted to match the text.
fn button_with_icon(
    palette: Palette,
    id: impl Into<ElementId>,
    icon: AppIcon,
    label: impl Into<SharedString>,
    primary: bool,
) -> Stateful<Div> {
    let color = button_color(palette, primary);
    button_with_icon_tinted(palette, id, icon, label, primary, color)
}

/// [`button_with_icon`] with an explicit icon colour (for outlined accent
/// buttons whose text colour differs from the default secondary ink).
fn button_with_icon_tinted(
    palette: Palette,
    id: impl Into<ElementId>,
    icon: AppIcon,
    label: impl Into<SharedString>,
    primary: bool,
    icon_color: u32,
) -> Stateful<Div> {
    button_base(palette, id, primary)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(icon.svg(BUTTON_ICON_PX, rgb(icon_color)))
        .child(label.into())
}

/// Compact square button showing only a vector icon, with a discoverable label.
fn icon_button_labeled(
    palette: Palette,
    id: impl Into<ElementId>,
    icon: AppIcon,
    label: &'static str,
) -> Button {
    Button::new(id)
        .ghost()
        .size(px(32.0))
        .px_0()
        .tooltip(label)
        .accessibility_label(label)
        .child(icon.svg(17.0, rgb(palette.text)))
}

/// Leading icon for the unified output-mode button.
fn output_mode_icon(output: settings_model::ActionOutput) -> AppIcon {
    use settings_model::ActionOutput;
    match output {
        ActionOutput::Follow => AppIcon::Undo,
        ActionOutput::Copy => AppIcon::Copy,
        ActionOutput::Popup => AppIcon::Window,
        ActionOutput::PopupCopy => AppIcon::More,
        ActionOutput::Replace => AppIcon::ArrowRight,
        ActionOutput::Silent => AppIcon::Close,
    }
}

/// Output-mode switch shared by rule rows and action-group items. It renders
/// only a vector icon; the current policy (including the action default while
/// following) stays available through the hover tooltip and accessible name.
fn output_mode_button(
    palette: Palette,
    id: impl Into<ElementId>,
    action: &str,
    output: settings_model::ActionOutput,
    action_default: Option<&str>,
) -> Button {
    let label =
        settings_model::action_output_label_with_default(action, output, action_default);
    Button::new(id)
        .ghost()
        .size(px(32.0))
        .px_0()
        .tooltip(SharedString::from(format!("输出方式：{label}")))
        .accessibility_label(SharedString::from(format!("输出方式，当前：{label}")))
        .child(output_mode_icon(output).svg(17.0, rgb(palette.text)))
}

/// Placeholder slot for action-group rules so their action row keeps the same
/// alignment as regular rules. It does not switch output; hovering or clicking
/// explains that output is configured per item inside the group.
fn group_output_placeholder(palette: Palette, id: impl Into<ElementId>) -> Button {
    const HINT: &str = "需在动作组中具体设置输出方式";
    Button::new(id)
        .ghost()
        .size(px(32.0))
        .px_0()
        .tooltip(HINT)
        .accessibility_label(HINT)
        .child(AppIcon::Window.svg(17.0, rgb(palette.muted)))
}

/// Compact square button showing only a vector icon.
fn icon_button(
    palette: Palette,
    id: impl Into<ElementId>,
    icon: AppIcon,
    primary: bool,
) -> Stateful<Div> {
    let color = button_color(palette, primary);
    button_base(palette, id, primary)
        .px(px(ICON_BUTTON_PAD_PX))
        .py(px(ICON_BUTTON_PAD_PX))
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .child(icon.svg(ICON_BUTTON_PX, rgb(color)))
}

impl SettingsView {
    /// Left navigation column: a fixed app-name header (clicking it returns to
    /// the home tab), a scrollable collapsible navigation list, and a pinned
    /// exit button at the bottom.
    fn sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let mut nav = div()
            .id("settings-sidebar-scroll")
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .px_3()
            .pb_3()
            .gap_1();

        for (index, (group, tabs)) in NAV_GROUPS.iter().enumerate() {
            let collapsed = self.collapsed_groups.get(index).copied().unwrap_or(false);
            nav = nav.child(
                div()
                    .id(format!("nav-group-{index}"))
                    .w_full()
                    .px_2()
                    .pt_3()
                    .pb_1()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(flag) = this.collapsed_groups.get_mut(index) {
                            *flag = !*flag;
                            cx.notify();
                        }
                    }))
                    .child(div().text_xs().text_color(rgb(palette.muted)).child(*group))
                    .child(
                        if collapsed {
                            AppIcon::ChevronRight
                        } else {
                            AppIcon::ChevronDown
                        }
                        .svg(12.0, rgb(palette.muted)),
                    ),
            );
            if !collapsed {
                for &tab in *tabs {
                    nav = nav.child(self.nav_item(tab, cx));
                }
            }
        }

        div()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("nav-home-brand")
                    .w_full()
                    .flex_shrink_0()
                    .px_3()
                    .pt_2()
                    .pb_2()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_tab(Tab::Home);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .px_2()
                            .pb_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(img(brand_icon()).size(px(22.0)).flex_shrink_0())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(16.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(palette.text))
                                            .child("RustyText"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(palette.muted))
                                            .child(format!("v{}", self.version)),
                                    ),
                            ),
                    ),
            )
            .child(nav.child(self.nav_item(Tab::About, cx)))
            .child(
                div().w_full().flex_shrink_0().px_3().pb_3().pt_2().child(
                    button_with_icon(palette, "exit-app", AppIcon::Logout, "退出应用", false)
                        .w_full()
                        .on_click(cx.listener(|_, _, _, cx| {
                            crate::request_exit();
                            cx.quit();
                        })),
                ),
            )
            .into_any_element()
    }

    fn nav_item(&self, tab: Tab, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let active = self.tab == tab;
        let mut item = div()
            .id(format!("nav-{}", tab.code()))
            .w_full()
            .px_2()
            .py_1()
            .rounded_md()
            .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .cursor_pointer();
        if active {
            item = item.bg(rgb(palette.accent_soft));
        }

        let mut label = div()
            .text_sm()
            .text_color(rgb(if active {
                palette.accent
            } else {
                palette.text_soft
            }))
            .child(tab.label());
        if active {
            label = label.font_weight(FontWeight::SEMIBOLD);
        }

        item.child(
            div()
                .w(px(6.0))
                .h(px(6.0))
                .rounded_full()
                .bg(rgb(if active {
                    palette.accent
                } else {
                    palette.nav_dot
                })),
        )
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.show_tab(tab);
            cx.notify();
        }))
        .into_any_element()
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let dirty = self.draft != self.saved || !self.field_errors.is_empty();

        let content = match self.tab {
            Tab::Home => self.home_tab(cx),
            tab @ (Tab::Models
            | Tab::Regexps
            | Tab::Predicates
            | Tab::Prompts
            | Tab::Scripts
            | Tab::Searchers
            | Tab::Apps) => self.custom_tab(tab, cx),
            Tab::Services => self.services_tab(cx),
            Tab::General => self.general_tab(cx),
            Tab::Extensions => self.extensions_tab(cx),
            Tab::Toolbar => self.appearance_tab(cx),
            Tab::About => self.about_tab(cx),
        };

        let mut footer = div()
            .w_full()
            .flex_shrink_0()
            .px_5()
            .py_3()
            .bg(rgb(palette.inset))
            .border_t_1()
            .border_color(rgb(palette.divider))
            .flex()
            .flex_col()
            .gap_2();

        if let Some(banner) = &self.banner {
            let (fg, bg, border) = if banner.error {
                (palette.error, palette.error_bg, palette.error_border)
            } else {
                (palette.success, palette.success_bg, palette.success_border)
            };
            footer = footer.child(
                div()
                    .w_full()
                    .p_2()
                    .rounded_md()
                    .when_some(palette.surface_radius, |el, radius| el.rounded(radius / 2.))
                    .bg(rgb(bg))
                    .border_1()
                    .border_color(rgb(border))
                    .text_sm()
                    .text_color(rgb(fg))
                    .child(banner.text.clone()),
            );
        }

        if self.tab != Tab::About {
            footer = footer.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        button_with_icon(
                            palette,
                            "save-settings",
                            AppIcon::Save,
                            "保存并应用",
                            true,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    )
                    .child(
                        button_with_icon(
                            palette,
                            "reset-settings",
                            AppIcon::Undo,
                            "还原未保存修改",
                            false,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.reset_draft(window, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(if dirty {
                                "有未保存修改，保存后生效"
                            } else {
                                "当前显示已保存的配置"
                            }),
                    ),
            );
        }

        let scroll = div()
            .id(format!("settings-scroll-{}", self.tab.code()))
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .px_5()
            .py_4()
            .child(content);
        #[cfg(test)]
        let scroll = if let Some(probe) = &self.prompt_scroll_probe {
            scroll.track_scroll(probe)
        } else {
            scroll
        };

        let show_native_title = show_native_settings_title();
        let body = div()
            .w_full()
            .h_full()
            .bg(rgb(palette.surface))
            .text_color(rgb(palette.text))
            .flex()
            .flex_row()
            .child(self.sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .bg(rgb(palette.bg))
                    .rounded_tl(palette.surface_radius.unwrap_or(px(CONTENT_CORNER_RADIUS)))
                    .rounded_bl(palette.surface_radius.unwrap_or(px(CONTENT_CORNER_RADIUS)))
                    .border_l_1()
                    .border_color(rgb(palette.border))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .flex_1()
                            .min_h(px(0.0))
                            .flex_shrink_1()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(scroll),
                    )
                    .when(self.tab != Tab::About || self.banner.is_some(), |content| {
                        content.child(footer)
                    }),
            );

        if show_native_title {
            body
        } else {
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    gpui_kit::component::TitleBar::new()
                        .border_b_0()
                        .bg(rgb(palette.surface))
                        .text_color(rgb(palette.text))
                        .child(
                            div()
                                .ml_auto()
                                .h_full()
                                .flex()
                                .items_center()
                                .child(self.titlebar_theme_toggle(cx)),
                        ),
                )
                .child(div().w_full().flex_1().min_h(px(0.0)).child(body))
        }
    }
}

fn open_uninstaller() -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|err| format!("无法读取程序路径：{err}"))?;
    let uninstaller = executable.with_file_name("uninstall.exe");
    std::process::Command::new(uninstaller)
        .spawn()
        .map(|_| ())
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                "当前目录中没有找到卸载程序。".into()
            } else {
                format!("无法打开卸载程序：{err}")
            }
        })
}

// Diagnostic switch for comparing the native caption against the default, title-free UI.
fn show_native_settings_title() -> bool {
    std::env::var_os("RUSTYTEXT_NATIVE_SETTINGS_TITLE").is_some_and(|value| value == "1")
}

/// Title-bar toggle alternates between the two explicit appearances.
fn toggled_appearance(dark: bool) -> AppearanceMode {
    if dark {
        AppearanceMode::Light
    } else {
        AppearanceMode::Dark
    }
}

fn window_options(cx: &App) -> WindowOptions {
    let show_native_title = show_native_settings_title();
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            // The shell can read the window title in either presentation mode.
            title: Some("RustyText".into()),
            appears_transparent: !show_native_title,
            traffic_light_position: None,
        }),
        app_owns_titlebar_drag: !show_native_title,
        ..Default::default()
    }
}

fn make_settings_shell_visible(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, LoadIconW, SendMessageW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE,
        ICON_BIG, ICON_SMALL, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_SETICON,
        WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    };
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let updated = (style | WS_EX_APPWINDOW as isize) & !(WS_EX_TOOLWINDOW as isize);
        if updated != style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated);
        }

        // Set the actual window icon, not only the process identity. Taskbar
        // grouping alone cannot make Magic Vision display a useful icon, and
        // GPUI's class icon may be absent/incorrect on alternate shells.
        let instance =
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
        let icon = LoadIconW(instance, crate::APP_ICON_RESOURCE as usize as *const u16);
        if !icon.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, icon as isize);
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon as isize);
        }
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
    }
}

fn settings_application() -> Application {
    gpui_kit::application().with_assets(gpui_kit::assets::Assets)
}

/// Opens the native settings window and blocks until it closes (on-demand GPUI).
pub fn run_settings(init: SettingsInit) -> i32 {
    let auto_close_ms = init.auto_close_ms;
    let (sender, mut theme_changes) =
        tokio::sync::watch::channel(init.config.settings.appearance_mode);
    crate::with_state(|state| state.settings_theme = Some(sender));
    let (deeplink_tx, mut deeplink_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    crate::with_state(|state| state.settings_deeplink_tx = Some(deeplink_tx));
    let result = Arc::new(AtomicI32::new(0));
    let result_for_app = Arc::clone(&result);
    settings_application().run(move |cx| {
        gpui_kit::init(cx);
        let options = window_options(cx);
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            if let Ok(RawWindowHandle::Win32(handle)) =
                window.window_handle().map(|handle| handle.as_raw())
            {
                make_settings_shell_visible(handle.hwnd.get() as _);
                crate::with_state(|state| state.settings_hwnd = handle.hwnd.get());
            }
            cx.new(|cx| SettingsView::new(init, window, cx))
        });
        let result_for_async = Arc::clone(&result_for_app);
        cx.spawn(async move |cx| match opened.await {
            Ok((handle, view)) => {
                println!("settings_window=ok");
                let handle_dl = handle;
                let view_dl = view.clone();
                cx.spawn(async move |cx| {
                    while let Some(url) = deeplink_rx.recv().await {
                        if handle_dl
                            .update(cx, |_, _window, cx| {
                                view_dl.update(cx, |view, cx| {
                                    view.start_deeplink_import(url, cx);
                                });
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                if let Some(ms) = auto_close_ms {
                    cx.background_executor()
                        .timer(Duration::from_millis(ms as u64))
                        .await;
                    let _ = handle.update(cx, |_, window, cx| {
                        window.remove_window();
                        cx.quit();
                    });
                } else {
                    while theme_changes.changed().await.is_ok() {
                        let mode = *theme_changes.borrow_and_update();
                        if handle
                            .update(cx, |_, window, cx| {
                                view.update(cx, |view, cx| {
                                    view.saved.settings.appearance_mode = mode;
                                    view.draft.settings.appearance_mode = mode;
                                    view.apply_appearance(window, cx);
                                });
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
            Err(err) => {
                eprintln!("settings_window=failed: {err}");
                result_for_async.store(1, Ordering::SeqCst);
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        println!("ui_runtime=gpui-kit");
    });
    crate::with_state(|state| state.settings_deeplink_tx = None);
    result.load(Ordering::SeqCst)
}

/// Test-only: runs the GPUI loop with no window and quits after `ms`.
/// Used to compare runtime overhead; not reachable in normal tray behavior.
pub fn run_idle(ms: u32) -> i32 {
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        println!("ui_runtime=gpui-kit");
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ms as u64))
                .await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    0
}

#[cfg(test)]
mod prompt_editor_tests {
    use super::{
        prompt_model_page, window_options, ModelCatalog, PromptPicker, SettingsInit, SettingsView,
        Tab,
    };
    use gpui_kit::{
        point, AppContext, InputEvent, MouseMoveEvent, ScrollDelta, ScrollEvent, ScrollHandle,
    };
    use rustytext_core::model::ConfigFile;

    #[test]
    #[ignore = "opens the native settings window; run explicitly on an interactive desktop"]
    fn model_picker_wheel_scrolls_the_editor_not_the_model_page() {
        use std::cell::Cell;
        use std::rc::Rc;

        let passed = Rc::new(Cell::new(false));
        let pass_flag = passed.clone();
        gpui_kit::application().run(move |cx| {
            gpui_kit::init(cx);
            let scroll = ScrollHandle::new();
            let model_position = Rc::new(Cell::new(None));
            let options = window_options(cx);
            let opened = gpui_kit::open_window(options, cx, {
                let scroll = scroll.clone();
                let model_position = model_position.clone();
                move |window, cx| {
                    cx.new(|cx| {
                        let mut config = ConfigFile::default();
                        config.prompts.push(rustytext_core::model::Prompt {
                            id: "Smoke template".into(),
                            provider: "ollama".into(),
                            model: "Model-00".into(),
                            ..Default::default()
                        });
                        let mut view = SettingsView::new(
                            SettingsInit {
                                config,
                                open_extensions: false,
                                config_path: "(in-memory test)".into(),
                                version: "test",
                                auto_close_ms: None,
                                history: None,
                            },
                            window,
                            cx,
                        );
                        view.tab = Tab::Prompts;
                        view.custom_editor = Some((Tab::Prompts, 0));
                        view.prompt_picker = Some(PromptPicker::Model);
                        view.prompt_scroll_probe = Some(scroll);
                        view.prompt_menu_probe = Some(model_position);
                        view.service_catalogs.insert(
                            "ollama".into(),
                            ModelCatalog::Ready((0..17).map(|n| format!("Model-{n:02}")).collect()),
                        );
                        view
                    })
                }
            });
            cx.spawn(async move |cx| {
                match opened.await {
                    Ok((handle, view)) => {
                        let (before, after, max, page) = handle.update(cx, |_, window, cx| {
                            window.draw(cx).clear(cx);
                            let before = scroll.offset().y;
                            if let Some(position) = model_position.get() {
                                window.dispatch_event(
                                    MouseMoveEvent { position, ..Default::default() }.to_platform_input(),
                                    cx,
                                );
                                window.dispatch_event(
                                    ScrollEvent {
                                        position,
                                        delta: ScrollDelta::Lines(point(0.0, -3.0)),
                                        ..Default::default()
                                    }.to_platform_input(),
                                    cx,
                                );
                                window.draw(cx).clear(cx);
                            }
                            let result = (before, scroll.offset().y, scroll.max_offset().y,
                                          view.read(cx).prompt_model_page);
                            window.remove_window();
                            cx.quit();
                            result
                        }).unwrap();
                        println!("editor_wheel: before={before:?} after={after:?} max={max:?} model_page={page}");
                        pass_flag.set(after < before && page == 0);
                    }
                    Err(err) => {
                        eprintln!("editor window failed: {err}");
                        cx.update(|cx| cx.quit());
                    }
                }
            }).detach();
        });
        assert!(
            passed.get(),
            "scrolling over a model row must move the outer editor only"
        );
    }

    #[test]
    fn long_model_catalog_pages_and_filters_without_an_inner_scroll_list() {
        let models: Vec<_> = (0..17).map(|n| format!("Model-{n:02}")).collect();
        let (page, total, first) = prompt_model_page(&models, "", 0);
        assert_eq!((page, total, first.len()), (0, 3, 6));
        assert_eq!(first[0], "Model-00");
        let (page, total, next) = prompt_model_page(&models, "", 1);
        assert_eq!((page, total, next.len()), (1, 3, 6));
        assert_eq!(next[0], "Model-06");
        assert_eq!(
            prompt_model_page(&models, "MoDeL-16 ", 2),
            (0, 1, vec!["Model-16"])
        );
        assert_eq!(prompt_model_page(&models, "no result", 2), (0, 1, vec![]));
    }

    #[test]
    fn browser_choices_filter_by_name_or_value() {
        assert_eq!(
            SettingsView::browser_choices(""),
            vec![
                ("Chrome", "chrome"),
                ("Edge", "msedge"),
                ("Firefox", "firefox"),
                ("Opera", "opera"),
                ("夸克", "quark"),
                ("QQ浏览器", "qqbrowser"),
                ("360安全浏览器", "360se"),
                ("360极速浏览器", "360chrome"),
                ("搜狗高速浏览器", "sogou"),
                ("猎豹安全浏览器", "liebao"),
                ("2345加速浏览器", "2345explorer"),
                ("傲游浏览器", "maxthon"),
            ]
        );
        assert_eq!(
            SettingsView::browser_choices("edge"),
            vec![("Edge", "msedge")]
        );
        assert_eq!(
            SettingsView::browser_choices("fire"),
            vec![("Firefox", "firefox")]
        );
        assert_eq!(
            SettingsView::browser_choices("夸克"),
            vec![("夸克", "quark")]
        );
        assert_eq!(
            SettingsView::browser_choices("qq"),
            vec![("QQ浏览器", "qqbrowser")]
        );
        assert_eq!(
            SettingsView::browser_choices("360"),
            vec![("360安全浏览器", "360se"), ("360极速浏览器", "360chrome")]
        );
        assert!(SettingsView::browser_choices("msedge").is_empty());
        assert!(SettingsView::browser_choices("quark").is_empty());
        assert!(SettingsView::browser_choices("unknown").is_empty());
    }
}

#[cfg(test)]
mod scroll_arbitration_tests {
    use super::{
        clamp_travel, visible_travel, window_options, ClaimState, SettingsInit, SettingsView, Tab,
    };
    use gpui_kit::{
        point, px, AppContext, InputEvent, MouseMoveEvent, ScrollDelta, ScrollEvent, ScrollHandle,
    };
    use rustytext_core::model::{ConfigFile, Prompt, Searcher};

    #[test]
    fn clamp_travel_keeps_scroll_offset_in_visible_range() {
        assert_eq!(clamp_travel(px(10.0), px(100.0)), px(0.0));
        assert_eq!(clamp_travel(px(-40.0), px(100.0)), px(-40.0));
        assert_eq!(clamp_travel(px(-180.0), px(100.0)), px(-100.0));
        assert_eq!(clamp_travel(px(-40.0), px(0.0)), px(0.0));
    }

    #[test]
    fn visible_travel_ignores_hidden_offset_when_content_does_not_overflow() {
        let handle = ScrollHandle::new();
        assert_eq!(visible_travel(&handle), point(px(0.0), px(0.0)));
        handle.set_offset(point(px(0.0), px(-240.0)));
        assert_eq!(visible_travel(&handle), point(px(0.0), px(0.0)));
        assert_eq!(ClaimState::new().0.get(), point(px(0.0), px(0.0)));
    }

    #[test]
    #[ignore = "opens the native settings window; run explicitly on an interactive desktop"]
    fn custom_list_wheel_claims_until_boundary_then_scrolls_settings() {
        use std::cell::Cell;
        use std::rc::Rc;

        let passed = Rc::new(Cell::new(false));
        let pass_flag = passed.clone();
        gpui_kit::application().run(move |cx| {
            gpui_kit::init(cx);
            let outer = ScrollHandle::new();
            let options = window_options(cx);
            let opened = gpui_kit::open_window(options, cx, {
                let outer = outer.clone();
                move |window, cx| {
                    cx.new(|cx| {
                        let mut config = ConfigFile::default();
                        for n in 0..12 {
                            config.prompts.push(Prompt {
                                id: format!("Prompt-{n:02}"),
                                ..Default::default()
                            });
                        }
                        let mut view = SettingsView::new(
                            SettingsInit {
                                config,
                                open_extensions: false,
                                config_path: "(in-memory test)".into(),
                                version: "test",
                                auto_close_ms: None,
                                history: None,
                            },
                            window,
                            cx,
                        );
                        view.tab = Tab::Prompts;
                        view.custom_editor = Some((Tab::Prompts, 0));
                        view.prompt_scroll_probe = Some(outer);
                        view
                    })
                }
            });
            cx.spawn(async move |cx| {
                match opened.await {
                    Ok((handle, view)) => {
                        let result = handle
                            .update(cx, |_, window, cx| {
                                window.draw(cx).clear(cx);
                                let inner = view.read(cx).custom_list_scroll.clone();
                                let position = inner.bounds().center();
                                let inner_before = inner.offset().y;
                                let outer_before = outer.offset().y;

                                window.dispatch_event(
                                    MouseMoveEvent {
                                        position,
                                        ..Default::default()
                                    }
                                    .to_platform_input(),
                                    cx,
                                );
                                window.dispatch_event(
                                    ScrollEvent {
                                        position,
                                        delta: ScrollDelta::Lines(point(0.0, -3.0)),
                                        ..Default::default()
                                    }
                                    .to_platform_input(),
                                    cx,
                                );
                                window.draw(cx).clear(cx);
                                let inner_after = inner.offset().y;
                                let outer_after = outer.offset().y;

                                // Park the inner container at its bottom edge,
                                // then scroll again: the wheel must chain to
                                // the settings page instead of getting stuck.
                                let max = inner.max_offset().y;
                                inner.set_offset(point(px(0.0), -max));
                                window.draw(cx).clear(cx);
                                let outer_before_edge = outer.offset().y;
                                window.dispatch_event(
                                    MouseMoveEvent {
                                        position,
                                        ..Default::default()
                                    }
                                    .to_platform_input(),
                                    cx,
                                );
                                window.dispatch_event(
                                    ScrollEvent {
                                        position,
                                        delta: ScrollDelta::Lines(point(0.0, -3.0)),
                                        ..Default::default()
                                    }
                                    .to_platform_input(),
                                    cx,
                                );
                                window.draw(cx).clear(cx);
                                let outer_after_edge = outer.offset().y;
                                window.remove_window();
                                cx.quit();
                                (
                                    inner_before,
                                    inner_after,
                                    outer_before,
                                    outer_after,
                                    outer_before_edge,
                                    outer_after_edge,
                                )
                            })
                            .unwrap();
                        println!("custom_list_wheel: {result:?}");
                        let (
                            inner_before,
                            inner_after,
                            outer_before,
                            outer_after,
                            outer_before_edge,
                            outer_after_edge,
                        ) = result;
                        pass_flag.set(
                            inner_after < inner_before
                                && outer_after == outer_before
                                && outer_after_edge < outer_before_edge,
                        );
                    }
                    Err(err) => {
                        eprintln!("settings window failed: {err}");
                        cx.update(|cx| cx.quit());
                    }
                }
            })
            .detach();
        });
        assert!(
            passed.get(),
            "inner list must claim the wheel until its edge, then chain to the settings page"
        );
    }

    #[test]
    #[ignore = "opens the native settings window; run explicitly on an interactive desktop"]
    fn browser_picker_wheel_claims_until_boundary_then_scrolls_settings() {
        use std::cell::Cell;
        use std::rc::Rc;

        let passed = Rc::new(Cell::new(false));
        let pass_flag = passed.clone();
        gpui_kit::application().run(move |cx| {
            gpui_kit::init(cx);
            let outer = ScrollHandle::new();
            let options = window_options(cx);
            let opened = gpui_kit::open_window(options, cx, {
                let outer = outer.clone();
                move |window, cx| {
                    cx.new(|cx| {
                        let mut config = ConfigFile::default();
                        config.searchers.push(Searcher {
                            id: "test-search".into(),
                            url: "https://example.com/?q={{selection}}".into(),
                            ..Default::default()
                        });
                        let mut view = SettingsView::new(
                            SettingsInit {
                                config,
                                open_extensions: false,
                                config_path: "(in-memory test)".into(),
                                version: "test",
                                auto_close_ms: None,
                                history: None,
                            },
                            window,
                            cx,
                        );
                        view.tab = Tab::Searchers;
                        view.custom_editor = Some((Tab::Searchers, 0));
                        view.searcher_browser_picker = Some(0);
                        view.prompt_scroll_probe = Some(outer);
                        view
                    })
                }
            });
            cx.spawn(async move |cx| {
                match opened.await {
                    Ok((handle, view)) => {
                        let result = handle
                            .update(cx, |_, window, cx| {
                                window.draw(cx).clear(cx);
                                let inner = view.read(cx).browser_picker_scroll.clone();
                                let position = inner.bounds().center();
                                let inner_before = inner.offset().y;
                                let outer_before = outer.offset().y;

                                window.dispatch_event(
                                    MouseMoveEvent {
                                        position,
                                        ..Default::default()
                                    }
                                    .to_platform_input(),
                                    cx,
                                );
                                window.dispatch_event(
                                    ScrollEvent {
                                        position,
                                        delta: ScrollDelta::Lines(point(0.0, -3.0)),
                                        ..Default::default()
                                    }
                                    .to_platform_input(),
                                    cx,
                                );
                                window.draw(cx).clear(cx);
                                let inner_after = inner.offset().y;
                                let outer_after = outer.offset().y;

                                let max = inner.max_offset().y;
                                inner.set_offset(point(px(0.0), -max));
                                window.draw(cx).clear(cx);
                                let outer_before_edge = outer.offset().y;
                                window.dispatch_event(
                                    MouseMoveEvent {
                                        position,
                                        ..Default::default()
                                    }
                                    .to_platform_input(),
                                    cx,
                                );
                                window.dispatch_event(
                                    ScrollEvent {
                                        position,
                                        delta: ScrollDelta::Lines(point(0.0, -3.0)),
                                        ..Default::default()
                                    }
                                    .to_platform_input(),
                                    cx,
                                );
                                window.draw(cx).clear(cx);
                                let outer_after_edge = outer.offset().y;
                                window.remove_window();
                                cx.quit();
                                (
                                    inner_before,
                                    inner_after,
                                    outer_before,
                                    outer_after,
                                    outer_before_edge,
                                    outer_after_edge,
                                )
                            })
                            .unwrap();
                        println!("browser_picker_wheel: {result:?}");
                        let (
                            inner_before,
                            inner_after,
                            outer_before,
                            outer_after,
                            outer_before_edge,
                            outer_after_edge,
                        ) = result;
                        pass_flag.set(
                            inner_after < inner_before
                                && outer_after == outer_before
                                && outer_after_edge < outer_before_edge,
                        );
                    }
                    Err(err) => {
                        eprintln!("settings window failed: {err}");
                        cx.update(|cx| cx.quit());
                    }
                }
            })
            .detach();
        });
        assert!(
            passed.get(),
            "browser picker must claim the wheel until its edge, then chain to the settings page"
        );
    }
}

#[cfg(test)]
mod appearance_tests {
    use super::{
        apply_appearance_choice, apply_slider_value, card, inset_panel_border, AppearancePicker,
    };

    #[test]
    fn card_edges_use_theme_tokens_in_both_modes() {
        use super::Palette;
        use gpui_kit::{
            component::{Theme, ThemeMode},
            rgb, Styled,
        };

        let mut theme = Theme::default();
        theme.mode = ThemeMode::Light;
        theme.colors.border = rgb(0xd4d4d4).into();
        let light = Palette::for_mode(false);
        let mut light_card = card(light, &theme);
        let light_style = light_card.style();
        assert_eq!(light_style.border_color, Some(theme.border));
        let light_shadows = light_style.box_shadow.as_ref().unwrap();
        assert_eq!(light_shadows.len(), 1);
        assert_eq!(*light_shadows, theme.shadow_tokens().sm);
        let light_override = rgb(light.border).into();
        assert_eq!(inset_panel_border(&theme, None), theme.border.opacity(0.5));
        assert_eq!(
            inset_panel_border(&theme, Some(light_override)),
            light_override,
        );

        theme.shadow = false;
        assert!(card(light, &theme)
            .style()
            .box_shadow
            .as_ref()
            .unwrap()
            .is_empty());

        theme.mode = ThemeMode::Dark;
        theme.shadow = true;
        // Deliberately differ from the app palette to verify the theme is the source.
        theme.colors.border = rgb(0x444444).into();
        let dark = Palette::for_mode(true);
        let mut dark_card = card(dark, &theme);
        let dark_style = dark_card.style();
        assert_eq!(dark_style.border_color, Some(theme.border));
        assert!(dark_style.box_shadow.is_none());
        let dark_inset = theme.border.opacity(0.55);
        assert_eq!(inset_panel_border(&theme, None), dark_inset);
        assert_eq!(
            inset_panel_border(&theme, Some(rgb(dark.border).into())),
            dark_inset,
        );
    }

    #[test]
    #[ignore = "opens the native settings window; run explicitly on an interactive desktop"]
    fn settings_theme_preview_updates_kit_widgets_and_can_be_reverted() {
        use super::{window_options, Palette, SettingsInit, SettingsView, Tab, ToggleTarget};
        use gpui_kit::{
            component::{Theme, ThemeMode},
            px, AppContext,
        };
        use rustytext_core::constants::SETTINGS_CORNER_RADIUS_DEFAULT;
        use rustytext_core::model::{AppearanceMode, ConfigFile};
        use std::{cell::RefCell, rc::Rc};

        let result = Rc::new(RefCell::new(None));
        let output = result.clone();
        gpui_kit::application().run(move |cx| {
            gpui_kit::init(cx);
            let options = window_options(cx);
            let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    let mut config = ConfigFile::default();
                    config.settings.appearance_mode = AppearanceMode::Light;
                    let mut view = SettingsView::new(
                        SettingsInit {
                            config,
                            open_extensions: false,
                            config_path: "(in-memory test)".into(),
                            version: "test",
                            auto_close_ms: None,
                            history: None,
                        },
                        window,
                        cx,
                    );
                    view.tab = Tab::Toolbar;
                    view
                })
            });
            cx.spawn(async move |cx| {
                let outcomes = match opened.await {
                    Ok((handle, view)) => handle
                        .update(cx, |_, window, cx| {
                            let observations = view.update(cx, |view, cx| {
                                let started_light = !Theme::global(cx).is_dark()
                                    && view.palette.bg == Palette::for_mode(false).bg;
                                let kit_colors = |theme: &Theme| {
                                    [theme.background, theme.primary, theme.selection, theme.ring]
                                };
                                let light_colors = kit_colors(Theme::global(cx));
                                apply_slider_value(
                                    &mut view.draft.settings,
                                    "appearance.settings_corner_radius",
                                    11,
                                );
                                view.apply_corner_radius(cx);
                                let custom_settings_radius =
                                    view.palette.surface_radius == Some(px(11.));
                                view.apply_toggle(ToggleTarget::UnifiedCornerRadius);
                                apply_slider_value(
                                    &mut view.draft.settings,
                                    "appearance.unified_corner_radius",
                                    14,
                                );
                                view.apply_corner_radius(cx);
                                let previewed_corners = view.palette.surface_radius
                                    == Some(px(14.))
                                    && Theme::global(cx).radius_tokens().xl == px(14.)
                                    && !view.saved.settings.use_unified_corner_radius;
                                view.preview_appearance(AppearanceMode::Dark, window, cx);
                                let dark_theme = Theme::global(cx);
                                let previewed_dark = dark_theme.is_dark()
                                    && view.palette.bg == 0x181818
                                    && kit_colors(dark_theme)
                                        == [0x1b1c1e, 0xd4d4d4, 0x505050, 0xa6a6a6]
                                            .map(|color| gpui_kit::rgb(color).into())
                                    && view.saved.settings.appearance_mode == AppearanceMode::Light;
                                view.preview_appearance(AppearanceMode::System, window, cx);
                                let follows_system = Theme::global(cx).is_dark()
                                    == ThemeMode::from(window.appearance()).is_dark();
                                let preserved_corners = view.palette.surface_radius
                                    == Some(px(14.))
                                    && Theme::global(cx).radius_tokens().xl == px(14.);
                                view.reset_draft(window, cx);
                                let reverted = view.draft == view.saved
                                    && !Theme::global(cx).is_dark()
                                    && kit_colors(Theme::global(cx)) == light_colors
                                    && view.palette.bg == Palette::for_mode(false).bg;
                                let default_radius = px(SETTINGS_CORNER_RADIUS_DEFAULT as f32);
                                let restored_corners = view.palette.surface_radius
                                    == Some(default_radius)
                                    && Theme::global(cx).radius_tokens().md == default_radius / 2.
                                    && Theme::global(cx).radius_tokens().lg == default_radius;
                                [
                                    started_light,
                                    custom_settings_radius,
                                    previewed_dark,
                                    follows_system,
                                    reverted,
                                    previewed_corners,
                                    preserved_corners,
                                    restored_corners,
                                ]
                            });
                            window.draw(cx).clear(cx);
                            window.remove_window();
                            cx.quit();
                            observations
                        })
                        .map_err(|e| e.to_string()),
                    Err(err) => {
                        cx.update(|cx| cx.quit());
                        Err(err.to_string())
                    }
                };
                *output.borrow_mut() = Some(outcomes);
            })
            .detach();
        });
        assert_eq!(result.borrow_mut().take().unwrap().unwrap(), [true; 8]);
    }

    use rustytext_core::model::{Settings, ToolbarAnimation, ToolbarPosition};

    #[test]
    fn appearance_slider_values_clamp_to_reference_ranges() {
        let mut settings = Settings::default();
        apply_slider_value(&mut settings, "appearance.unified_corner_radius", -999);
        assert_eq!(settings.unified_corner_radius, 0);
        apply_slider_value(&mut settings, "appearance.unified_corner_radius", 999);
        assert_eq!(settings.unified_corner_radius, 24);
        apply_slider_value(&mut settings, "appearance.settings_corner_radius", -999);
        assert_eq!(settings.settings_corner_radius, 0);
        apply_slider_value(&mut settings, "appearance.settings_corner_radius", 999);
        assert_eq!(settings.settings_corner_radius, 24);
        apply_slider_value(&mut settings, "toolbar.offset_x", -999);
        assert_eq!(settings.toolbar_position_offset_x, -200);
        apply_slider_value(&mut settings, "toolbar.offset_y", 999);
        assert_eq!(settings.toolbar_position_offset_y, 200);
        apply_slider_value(&mut settings, "toolbar.corner_radius", 99);
        assert_eq!(settings.toolbar_corner_radius, 24);
        apply_slider_value(&mut settings, "toolbar.opacity", 1);
        assert_eq!(settings.toolbar_opacity, 10);
        apply_slider_value(&mut settings, "toolbar.size", 999);
        assert_eq!(settings.toolbar_scale, 200);
        apply_slider_value(&mut settings, "toolbar.size", 1);
        assert_eq!(settings.toolbar_scale, 60);
        apply_slider_value(&mut settings, "toolbar.size", 100);
        assert_eq!(settings.toolbar_scale, 100);
        apply_slider_value(&mut settings, "toolbar.animation_duration", 999);
        assert_eq!(settings.toolbar_animation_duration, 300);
        apply_slider_value(&mut settings, "toolbar.auto_hide_delay", 0);
        assert_eq!(settings.toolbar_auto_hide_delay, 1);
        apply_slider_value(&mut settings, "popup.corner_radius", 99);
        assert_eq!(settings.popup_corner_radius, 24);
        apply_slider_value(&mut settings, "popup.opacity", 1);
        assert_eq!(settings.popup_opacity, 10);
        apply_slider_value(&mut settings, "popup.font_size", 99);
        assert_eq!(settings.popup_font_size, 18);
    }

    #[test]
    fn titlebar_toggle_alternates_explicit_appearances() {
        use super::toggled_appearance;
        use rustytext_core::model::AppearanceMode;

        assert_eq!(toggled_appearance(false), AppearanceMode::Dark);
        assert_eq!(toggled_appearance(true), AppearanceMode::Light);
    }

    #[test]
    fn appearance_choices_parse_reference_values() {
        let mut settings = Settings::default();
        apply_appearance_choice(&mut settings, AppearancePicker::ActionCount, "4");
        assert_eq!(settings.toolbar_action_count, 4);
        apply_appearance_choice(&mut settings, AppearancePicker::ActionCount, "99");
        assert_eq!(settings.toolbar_action_count, 12);
        apply_appearance_choice(
            &mut settings,
            AppearancePicker::ToolbarPosition,
            "top-right",
        );
        assert_eq!(settings.toolbar_position, ToolbarPosition::TopRight);
        apply_appearance_choice(&mut settings, AppearancePicker::Animation, "fade");
        assert_eq!(settings.toolbar_animation, ToolbarAnimation::Fade);
        apply_appearance_choice(&mut settings, AppearancePicker::Animation, "none");
        assert_eq!(settings.toolbar_animation, ToolbarAnimation::None);
    }
}
