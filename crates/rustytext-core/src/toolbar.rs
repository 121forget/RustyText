//! Toolbar rule delivery planning, labels and screen placement
//! (reference `src/lib/shortcut.ts`, `routes/toolbar/+page.svelte` and
//! `commands/window.rs`).

use crate::constants::{
    APP_MARK, GROUP_MARK, PROMPT_MARK, SEARCHER_MARK, TOOLBAR_ACTION_COUNT_MAX, TOOLBAR_ACTION_COUNT_MIN,
    TOOLBAR_POSITION_OFFSET_MAX, TOOLBAR_POSITION_OFFSET_MIN,
};
use crate::gesture::Point;
use crate::matcher::{match_all, match_one, MatcherSupport};
use crate::model::{ConfigFile, ExecutionMode, Rule, Settings, ToolbarPosition};

/// Offset between the anchor and the toolbar in logical pixels.
pub const WINDOW_OFFSET: i32 = 5;
/// Bottom safe area (taskbar/dock) in logical pixels.
pub const SAFE_AREA_BOTTOM: i32 = 80;

/// `toolbarMaxActions` clamped to the documented range (default 6).
pub fn visible_action_limit(settings: &Settings) -> usize {
    settings
        .toolbar_action_count
        .clamp(TOOLBAR_ACTION_COUNT_MIN, TOOLBAR_ACTION_COUNT_MAX) as usize
}

/// Display label for a toolbar button: AI and search templates show their
/// configured name, built-ins a localized label.
pub fn toolbar_label(rule: &Rule) -> String {
    let action = rule.action.as_str();
    if let Some(id) = action
        .strip_prefix(SEARCHER_MARK)
        .or_else(|| action.strip_prefix(PROMPT_MARK))
        .or_else(|| action.strip_prefix(APP_MARK))
    {
        return id.to_string();
    }
    match action {
        "copy" => "复制".into(),
        "cut" => "剪切".into(),
        "paste" => "粘贴".into(),
        "open_urls" => "打开链接".into(),
        "open_paths" => "打开路径".into(),
        "go_to_location" => "跳到编辑器".into(),
        "trim" => "去除首尾空白".into(),
        "ltrim" => "去除左侧空白".into(),
        "rtrim" => "去除右侧空白".into(),
        "reverse" => "反转文本".into(),
        "escape" => "HTML 转义".into(),
        "unescape" => "HTML 反转义".into(),
        "camel_case" => "小驼峰命名".into(),
        "pascal_case" => "大驼峰命名".into(),
        "lower_case" => "小写单词".into(),
        "start_case" => "首字母大写".into(),
        "upper_case" => "大写单词".into(),
        "snake_case" => "下划线命名".into(),
        "kebab_case" => "短横线命名".into(),
        "constant_case" => "常量命名".into(),
        "words" => "拆分单词".into(),
        "deburr" => "去除变音符".into(),
        "latex_to_omml" => "LaTeX 转 OMML".into(),
        other => other.to_string(),
    }
}

/// Display label for a rule, resolving `group-<id>` to its configured name.
pub fn toolbar_label_for(config: &ConfigFile, rule: &Rule) -> String {
    if let Some(id) = rule.action.strip_prefix(GROUP_MARK) {
        if let Some(group) = config.action_groups.iter().find(|g| g.id == id) {
            return group.name.clone();
        }
    }
    toolbar_label(rule)
}

/// One button in the toolbar.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolbarEntry {
    pub rule: Rule,
    pub label: String,
}

impl ToolbarEntry {
    pub fn from_rule(rule: Rule) -> Self {
        let label = toolbar_label(&rule);
        Self { rule, label }
    }
}

/// Explicit rule icons override the icon of the AI template or action group
/// they invoke.
pub fn configured_rule_icon<'a>(config: &'a ConfigFile, rule: &'a Rule) -> Option<&'a str> {
    rule.icon.as_deref().or_else(|| {
        if let Some(id) = rule.action.strip_prefix(GROUP_MARK) {
            return config
                .action_groups
                .iter()
                .find(|group| group.id == id)?
                .icon
                .as_deref();
        }
        let id = rule.action.strip_prefix(PROMPT_MARK)?;
        config
            .prompts
            .iter()
            .find(|prompt| prompt.id == id)?
            .icon
            .as_deref()
    })
}

/// Build the secondary-page entries for an action group. Each item carries
/// its own output settings into a temporary `Rule`; no group-level output
/// policy is applied.
pub fn group_actions(config: &ConfigFile, group_id: &str) -> Vec<ToolbarEntry> {
    let Some(group) = config
        .action_groups
        .iter()
        .find(|group| group.id == group_id)
    else {
        return Vec::new();
    };
    group
        .actions
        .iter()
        .map(|item| {
            let rule = Rule {
                action: item.action.clone(),
                output_mode: item.output_mode,
                clipboard: item.clipboard,
                preview: item.preview,
                history: item.history,
                icon: item.icon.clone(),
                ..Default::default()
            };
            let label = item
                .label
                .clone()
                .unwrap_or_else(|| toolbar_label_for(config, &rule));
            ToolbarEntry { rule, label }
        })
        .collect()
}

/// Why no toolbar/action was produced for a delivered selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliverySkip {
    NoShortcut,
    ShortcutDisabled,
    NoRules,
    EmptySelection,
    NoMatchingRule,
    NoVisibleActions,
}

impl DeliverySkip {
    pub fn code(self) -> &'static str {
        match self {
            Self::NoShortcut => "no_shortcut",
            Self::ShortcutDisabled => "shortcut_disabled",
            Self::NoRules => "no_rules",
            Self::EmptySelection => "empty_selection",
            Self::NoMatchingRule => "no_matching_rule",
            Self::NoVisibleActions => "no_visible_actions",
        }
    }
}

/// Outcome of planning a delivered selection against the shortcut groups.
// `Rule` is intentionally stored inline in `Quiet`; boxing it would add an
// allocation on every quiet-mode delivery for a small size difference.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum DeliveryPlan {
    Toolbar {
        shortcut: String,
        /// Actions shown directly on the toolbar, capped by
        /// `toolbarActionCount`.
        entries: Vec<ToolbarEntry>,
        /// Matching actions beyond the configured limit. When non-empty the
        /// toolbar appends a "more" button that lists these in a popup.
        overflow: Vec<ToolbarEntry>,
    },
    Quiet {
        shortcut: String,
        rule: Rule,
    },
    Skip(DeliverySkip),
}

/// Plans what to do with a captured selection for `shortcut`:
/// lookup group → disabled/rules checks → empty selection → `match_all`
/// (toolbar mode, capped by `toolbarActionCount`) or `match_one` (quiet mode).
pub fn plan_delivery(
    config: &ConfigFile,
    shortcut: &str,
    selection: &str,
    app_id: &str,
    support: &dyn MatcherSupport,
) -> DeliveryPlan {
    plan_delivery_with_extra(config, shortcut, selection, app_id, support, None)
}

/// Add a runtime-provided, click-only entry without editing the user's profile.
/// The caller is responsible for recognizing the selection and choosing the gesture.
pub fn plan_delivery_with_extra(
    config: &ConfigFile,
    shortcut: &str,
    selection: &str,
    app_id: &str,
    support: &dyn MatcherSupport,
    extra: Option<ToolbarEntry>,
) -> DeliveryPlan {
    plan_delivery_with_policy(config, shortcut, selection, app_id, support, extra, false)
}

/// Like [`plan_delivery_with_extra`] but `force_toolbar` ignores the group's
/// `ExecutionMode` and always plans a click-only toolbar. Used for OCR text
/// selections, where releasing the mouse must never auto-execute a rule.
pub fn plan_delivery_with_policy(
    config: &ConfigFile,
    shortcut: &str,
    selection: &str,
    app_id: &str,
    support: &dyn MatcherSupport,
    extra: Option<ToolbarEntry>,
    force_toolbar: bool,
) -> DeliveryPlan {
    let fallback = crate::model::Shortcut::default();
    let group = match config.shortcuts.get(shortcut) {
        Some(group) => group,
        None if extra.is_some() => &fallback,
        None => return DeliveryPlan::Skip(DeliverySkip::NoShortcut),
    };
    if group.disabled {
        return DeliveryPlan::Skip(DeliverySkip::ShortcutDisabled);
    }
    let mode = if force_toolbar {
        ExecutionMode::Toolbar
    } else {
        group.mode
    };
    if group.rules.is_empty() && (extra.is_none() || mode != ExecutionMode::Toolbar) {
        return DeliveryPlan::Skip(DeliverySkip::NoRules);
    }
    if crate::js::js_trim(selection).is_empty() {
        return DeliveryPlan::Skip(DeliverySkip::EmptySelection);
    }

    match mode {
        ExecutionMode::Toolbar => {
            let matched = match_all(selection, &group.rules, app_id, config, support);
            if matched.is_empty() && extra.is_none() {
                return DeliveryPlan::Skip(DeliverySkip::NoMatchingRule);
            }
            let limit = visible_action_limit(&config.settings);
            if limit == 0 {
                return DeliveryPlan::Skip(DeliverySkip::NoVisibleActions);
            }
            let mut matched_entries = matched
                .into_iter()
                .filter_map(|mut rule| {
                    if rule.icon.is_none() {
                        rule.icon = configured_rule_icon(config, &rule).map(str::to_string);
                    }
                    let label = if crate::extensions::is_action(&rule.action) {
                        support.extension_action_name(&rule.action)
                    } else {
                        Some(toolbar_label_for(config, &rule))
                    }?;
                    Some(ToolbarEntry { rule, label })
                })
                .chain(extra);
            let entries: Vec<ToolbarEntry> = matched_entries.by_ref().take(limit).collect();
            if entries.is_empty() {
                return DeliveryPlan::Skip(DeliverySkip::NoMatchingRule);
            }
            let overflow: Vec<ToolbarEntry> = matched_entries.collect();
            DeliveryPlan::Toolbar {
                shortcut: shortcut.to_string(),
                entries,
                overflow,
            }
        }
        ExecutionMode::Quiet => {
            let eligible;
            let rules = if group.rules.iter().any(|rule| {
                rule.action == "go_to_location"
                    || rule.action == "extension-editor-jump"
                    || rule.action.starts_with(GROUP_MARK)
            }) {
                eligible = group
                    .rules
                    .iter()
                    .filter(|rule| {
                        rule.action != "go_to_location"
                            && rule.action != "extension-editor-jump"
                            && !rule.action.starts_with(GROUP_MARK)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                &eligible
            } else {
                &group.rules
            };
            match match_one(selection, rules, app_id, config, support) {
                Some(rule) => DeliveryPlan::Quiet {
                    shortcut: shortcut.to_string(),
                    rule,
                },
                None => DeliveryPlan::Skip(DeliverySkip::NoMatchingRule),
            }
        }
    }
}

/// Physical pixel rectangle (screen or client coordinates, top-left origin).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(self) -> i32 {
        self.right - self.left
    }

    pub fn height(self) -> i32 {
        self.bottom - self.top
    }

    /// Inclusive edge hit test (matches the reference `hide_toolbar` bounds).
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }
}

/// Monitor rectangle in physical pixels plus its DPI scale factor (1.0 = 96 DPI).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorInfo {
    pub rect: Rect,
    pub scale: f64,
}

/// Reference `toolbar_position_offset` in logical pixels.
pub fn toolbar_offsets(
    position: ToolbarPosition,
    width: i32,
    height: i32,
    mouse_anchor: bool,
    additional: (i32, i32),
) -> (i32, i32) {
    let default_offset = if mouse_anchor {
        WINDOW_OFFSET
    } else {
        -WINDOW_OFFSET
    };
    let (x, y) = match position {
        ToolbarPosition::Top => (-width / 2, -height - WINDOW_OFFSET),
        ToolbarPosition::TopRight => (WINDOW_OFFSET, -height - WINDOW_OFFSET),
        ToolbarPosition::Right => (WINDOW_OFFSET, -height / 2),
        ToolbarPosition::Bottom => (-width / 2, WINDOW_OFFSET),
        ToolbarPosition::BottomRight => (default_offset, default_offset),
    };
    let additional_x = additional.0.clamp(
        TOOLBAR_POSITION_OFFSET_MIN as i32,
        TOOLBAR_POSITION_OFFSET_MAX as i32,
    );
    let additional_y = additional.1.clamp(
        TOOLBAR_POSITION_OFFSET_MIN as i32,
        TOOLBAR_POSITION_OFFSET_MAX as i32,
    );
    let y = if matches!(position, ToolbarPosition::Top | ToolbarPosition::TopRight) {
        y - additional_y
    } else {
        y + additional_y
    };
    (x + additional_x, y)
}

/// Reference `position_window_near_cursor` for the toolbar, in physical pixels.
///
/// `anchor` is the mouse position (`mouse_anchor == true`, selection bounds
/// unavailable) or the bottom-right corner of the last valid UIA selection
/// rectangle (`mouse_anchor == false`); both are physical screen pixels.
/// `size` is the toolbar window size in physical pixels and `monitor.rect` the
/// monitor containing the anchor.
pub fn place_toolbar(
    position: ToolbarPosition,
    mouse_anchor: bool,
    anchor: Point,
    size: (i32, i32),
    monitor: MonitorInfo,
    additional: (i32, i32),
) -> (i32, i32) {
    let scale = if monitor.scale.is_finite() && monitor.scale > 0.0 {
        monitor.scale
    } else {
        1.0
    };
    let to_logical = |value: i32| (value as f64 / scale) as i32;

    let ax = to_logical(anchor.x.round() as i32);
    let ay = to_logical(anchor.y.round() as i32);
    let win_w = to_logical(size.0);
    let win_h = to_logical(size.1);
    let screen_x = to_logical(monitor.rect.left);
    let screen_y = to_logical(monitor.rect.top);
    let screen_w = to_logical(monitor.rect.width());
    let screen_h = to_logical(monitor.rect.height());

    let (offset_x, offset_y) = toolbar_offsets(position, win_w, win_h, mouse_anchor, additional);
    let min_x = screen_x;
    let max_x = (screen_x + screen_w - win_w).max(min_x);
    let min_y = screen_y;
    let safe_bottom = (SAFE_AREA_BOTTOM as f64 / scale) as i32;
    let max_y = (screen_y + screen_h - win_h - safe_bottom).max(min_y);

    let x = (ax + offset_x).clamp(min_x, max_x);
    let y = (ay + offset_y).clamp(min_y, max_y);
    (
        (x as f64 * scale).round() as i32,
        (y as f64 * scale).round() as i32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matcher::StaticSupport;
    use crate::model::{Regexp, Shortcut};

    fn config_with_rules(mode: ExecutionMode, rules: Vec<Rule>) -> ConfigFile {
        let mut config = ConfigFile::default();
        config.shortcuts.insert(
            "MouseClick+MouseMove".into(),
            Shortcut {
                mode,
                rules,
                ..Default::default()
            },
        );
        config
    }

    fn rule(id: &str, case: &str, action: &str) -> Rule {
        Rule {
            id: id.into(),
            shortcut: "MouseClick+MouseMove".into(),
            case: case.into(),
            action: action.into(),
            ..Default::default()
        }
    }

    #[test]
    fn labels_cover_builtins_and_custom_ids() {
        assert_eq!(toolbar_label(&rule("a", "", "copy")), "复制");
        assert_eq!(toolbar_label(&rule("b", "", "open_urls")), "打开链接");
        assert_eq!(toolbar_label(&rule("c", "", "searcher-google")), "google");
        assert_eq!(toolbar_label(&rule("d", "", "script-abc")), "script-abc");
        assert_eq!(
            toolbar_label(&rule("e", "", "go_to_location")),
            "跳到编辑器"
        );
    }

    #[test]
    fn runtime_toolbar_entry_is_optional_and_does_not_override_quiet_mode() {
        let config = crate::config::default_config();
        let support = crate::matcher::StaticSupport::default();
        let shortcut = crate::constants::DRAG_SHORTCUT;
        let plan = |config: &ConfigFile, extra| {
            plan_delivery_with_extra(
                config,
                shortcut,
                "src/main.rs:42:7",
                "test.exe",
                &support,
                extra,
            )
        };
        let extra = ToolbarEntry {
            rule: rule("extension", "", "extension-test"),
            label: "Extension".into(),
        };
        assert_eq!(
            plan(&config, None),
            DeliveryPlan::Skip(DeliverySkip::NoShortcut)
        );
        let DeliveryPlan::Toolbar {
            entries, overflow, ..
        } = plan(&config, Some(extra.clone()))
        else {
            panic!("runtime entry should work without an existing group");
        };
        assert_eq!(entries, vec![extra.clone()]);
        assert!(overflow.is_empty());
        let quiet = config_with_rules(ExecutionMode::Quiet, vec![rule("copy", "", "copy")]);
        assert!(
            matches!(plan(&quiet, Some(extra)), DeliveryPlan::Quiet { rule, .. } if rule.action == "copy")
        );
    }

    #[test]
    fn prompt_name_and_icon_reach_toolbar_with_rule_icon_override() {
        let mut explicit = rule("r2", "", "prompt-explain");
        explicit.icon = Some("info".into());
        let mut config = config_with_rules(
            ExecutionMode::Toolbar,
            vec![rule("r1", "", "prompt-translate"), explicit],
        );
        config.settings.toolbar_action_count = 1;
        for (id, icon) in [("translate", "translate"), ("explain", "explain")] {
            config.prompts.push(crate::model::Prompt {
                id: id.into(),
                icon: Some(icon.into()),
                ..Default::default()
            });
        }
        let DeliveryPlan::Toolbar {
            entries, overflow, ..
        } = plan_delivery(
            &config,
            "MouseClick+MouseMove",
            "text",
            "",
            &StaticSupport::default(),
        )
        else {
            panic!("expected a toolbar plan");
        };
        assert_eq!(entries[0].label, "translate");
        assert_eq!(entries[0].rule.icon.as_deref(), Some("translate"));
        assert_eq!(overflow[0].label, "explain");
        assert_eq!(overflow[0].rule.icon.as_deref(), Some("info"));
    }

    #[test]
    fn visible_action_limit_clamps_reference_range() {
        let mut settings = Settings::default();
        assert_eq!(settings.toolbar_action_count, 6);
        assert_eq!(visible_action_limit(&settings), 6);
        settings.toolbar_action_count = -3;
        assert_eq!(visible_action_limit(&settings), 0);
        settings.toolbar_action_count = 99;
        assert_eq!(visible_action_limit(&settings), 12);
    }

    #[test]
    fn toolbar_mode_matches_all_caps_visible_and_dedupes_actions() {
        let mut config = config_with_rules(
            ExecutionMode::Toolbar,
            vec![
                rule("r1", "url", "open_urls"),
                rule("r2", "", "copy"),
                rule("r3", "", "copy"),
                rule("r4", "url", "searcher-x"),
            ],
        );
        config.searchers.push(crate::model::Searcher {
            id: "x".into(),
            url: "https://x/{{selection}}".into(),
            ..Default::default()
        });
        let plan = plan_delivery(
            &config,
            "MouseClick+MouseMove",
            "https://example.com",
            "",
            &StaticSupport::default(),
        );
        match plan {
            DeliveryPlan::Toolbar { entries, .. } => {
                let labels: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
                // Duplicate action 'copy' is skipped; the order of the first
                // occurrence is kept. 'url' matcher only matches the URL rule.
                assert_eq!(labels, vec!["打开链接", "复制", "x"]);
            }
            other => panic!("expected toolbar plan, got {other:?}"),
        }

        config.settings.toolbar_action_count = 1;
        match plan_delivery(
            &config,
            "MouseClick+MouseMove",
            "https://example.com",
            "",
            &StaticSupport::default(),
        ) {
            DeliveryPlan::Toolbar {
                entries, overflow, ..
            } => {
                assert_eq!(entries.len(), 1);
                let visible: Vec<&str> = entries.iter().map(|e| e.label.as_str()).collect();
                assert_eq!(visible, vec!["打开链接"]);
                let hidden: Vec<&str> = overflow.iter().map(|e| e.label.as_str()).collect();
                assert_eq!(hidden, vec!["复制", "x"]);
            }
            other => panic!("expected toolbar plan, got {other:?}"),
        }
        // At or below the limit there is nothing to overflow into the popup.
        config.settings.toolbar_action_count = 3;
        match plan_delivery(
            &config,
            "MouseClick+MouseMove",
            "https://example.com",
            "",
            &StaticSupport::default(),
        ) {
            DeliveryPlan::Toolbar {
                entries, overflow, ..
            } => {
                assert_eq!(entries.len(), 3);
                assert!(overflow.is_empty());
            }
            other => panic!("expected toolbar plan, got {other:?}"),
        }
        config.settings.toolbar_action_count = 0;
        assert_eq!(
            plan_delivery(
                &config,
                "MouseClick+MouseMove",
                "https://example.com",
                "",
                &StaticSupport::default()
            ),
            DeliveryPlan::Skip(DeliverySkip::NoVisibleActions)
        );
    }

    #[test]
    fn quiet_mode_picks_first_match_and_skip_reasons_are_explicit() {
        let mut config = config_with_rules(
            ExecutionMode::Quiet,
            vec![
                rule("r1", "url", "open_urls"),
                rule("r2", "numbers", "copy"),
            ],
        );
        match plan_delivery(
            &config,
            "MouseClick+MouseMove",
            "https://example.com",
            "",
            &StaticSupport::default(),
        ) {
            DeliveryPlan::Quiet { rule, .. } => assert_eq!(rule.action, "open_urls"),
            other => panic!("expected quiet plan, got {other:?}"),
        }

        let skipped = |cfg: &ConfigFile, shortcut: &str, text: &str| {
            plan_delivery(cfg, shortcut, text, "", &StaticSupport::default())
        };
        assert_eq!(
            skipped(&config, "Shift+MouseClick", "https://example.com"),
            DeliveryPlan::Skip(DeliverySkip::NoShortcut)
        );
        assert_eq!(
            skipped(&config, "MouseClick+MouseMove", "   \n\t"),
            DeliveryPlan::Skip(DeliverySkip::EmptySelection)
        );
        assert_eq!(
            skipped(&config, "MouseClick+MouseMove", "no match here"),
            DeliveryPlan::Skip(DeliverySkip::NoMatchingRule)
        );

        config
            .shortcuts
            .get_mut("MouseClick+MouseMove")
            .unwrap()
            .disabled = true;
        assert_eq!(
            skipped(&config, "MouseClick+MouseMove", "https://example.com"),
            DeliveryPlan::Skip(DeliverySkip::ShortcutDisabled)
        );
        config
            .shortcuts
            .get_mut("MouseClick+MouseMove")
            .unwrap()
            .disabled = false;
        config
            .shortcuts
            .get_mut("MouseClick+MouseMove")
            .unwrap()
            .rules
            .clear();
        assert_eq!(
            skipped(&config, "MouseClick+MouseMove", "https://example.com"),
            DeliveryPlan::Skip(DeliverySkip::NoRules)
        );
        assert_eq!(DeliverySkip::EmptySelection.code(), "empty_selection");
    }

    #[test]
    fn regexp_case_matches_through_the_matcher() {
        let mut config = config_with_rules(
            ExecutionMode::Toolbar,
            vec![rule("r1", "regexp-digits", "copy")],
        );
        config.regexps.push(Regexp {
            id: "digits".into(),
            pattern: "\\d+".into(),
            ..Default::default()
        });
        match plan_delivery(
            &config,
            "MouseClick+MouseMove",
            "order 123",
            "",
            &StaticSupport::default(),
        ) {
            DeliveryPlan::Toolbar { entries, .. } => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].rule.case_label.as_deref(), Some("digits"));
            }
            other => panic!("expected toolbar plan, got {other:?}"),
        }
    }

    #[test]
    fn toolbar_offsets_follow_reference_position_table() {
        // width=240, height=42 logical, no additional offset.
        assert_eq!(
            toolbar_offsets(ToolbarPosition::Top, 240, 42, true, (0, 0)),
            (-120, -47)
        );
        assert_eq!(
            toolbar_offsets(ToolbarPosition::TopRight, 240, 42, true, (0, 0)),
            (5, -47)
        );
        assert_eq!(
            toolbar_offsets(ToolbarPosition::Right, 240, 42, false, (0, 0)),
            (5, -21)
        );
        assert_eq!(
            toolbar_offsets(ToolbarPosition::Bottom, 240, 42, true, (0, 0)),
            (-120, 5)
        );
        assert_eq!(
            toolbar_offsets(ToolbarPosition::BottomRight, 240, 42, true, (0, 0)),
            (5, 5)
        );
        assert_eq!(
            toolbar_offsets(ToolbarPosition::BottomRight, 240, 42, false, (0, 0)),
            (-5, -5)
        );
        // Additional offsets add on x, invert on y for top positions, clamp to +-200.
        assert_eq!(
            toolbar_offsets(ToolbarPosition::Top, 240, 42, true, (10, 20)),
            (-110, -67)
        );
        assert_eq!(
            toolbar_offsets(ToolbarPosition::Bottom, 240, 42, true, (500, -500)),
            (80, -195)
        );
    }

    #[test]
    fn placement_clamps_to_monitor_and_handles_negative_and_dpi_scaling() {
        let monitor = MonitorInfo {
            rect: Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            scale: 1.0,
        };
        let size = (240, 42);

        // Near the bottom-right corner: clamped inside the monitor and above
        // the 80 px safe area (x max = 1920-240, y max = 1080-42-80).
        let (x, y) = place_toolbar(
            ToolbarPosition::BottomRight,
            false,
            Point::new(1918.0, 1076.0),
            size,
            monitor,
            (0, 0),
        );
        assert_eq!(x, 1680);
        assert_eq!(y, 958);

        // Negative-origin secondary monitor keeps the toolbar inside it.
        let left_monitor = MonitorInfo {
            rect: Rect {
                left: -1920,
                top: -200,
                right: 0,
                bottom: 880,
            },
            scale: 1.0,
        };
        let (x, y) = place_toolbar(
            ToolbarPosition::Top,
            true,
            Point::new(-1910.0, -195.0),
            size,
            left_monitor,
            (0, 0),
        );
        assert_eq!(x, -1920);
        assert_eq!(y, -200);

        // 150% DPI: physical 2880x1800, toolbar 300x60 physical = 200x40 logical.
        let hidpi = MonitorInfo {
            rect: Rect {
                left: 0,
                top: 0,
                right: 2880,
                bottom: 1800,
            },
            scale: 1.5,
        };
        let (x, y) = place_toolbar(
            ToolbarPosition::BottomRight,
            false,
            Point::new(2800.0, 1700.0),
            (300, 60),
            hidpi,
            (0, 0),
        );
        // Anchor logical (1866,1133); offsets -5 -> (1861,1128), clamped to
        // x max 1920-200=1720, y max 1200-40-53=1107; physical = *1.5.
        assert_eq!((x, y), (2580, 1661));

        // 200% DPI with a top position.
        let hidpi2 = MonitorInfo {
            rect: Rect {
                left: 0,
                top: 0,
                right: 3840,
                bottom: 2160,
            },
            scale: 2.0,
        };
        let (x, y) = place_toolbar(
            ToolbarPosition::Top,
            true,
            Point::new(1000.0, 100.0),
            (400, 80),
            hidpi2,
            (0, 0),
        );
        // Logical anchor (500,50); size 200x40; top offsets (-100, -45)
        // -> (400, 5) logical = (800, 10) physical.
        assert_eq!((x, y), (800, 10));
    }

    #[test]
    fn rect_hit_testing_is_inclusive() {
        let r = Rect {
            left: 10,
            top: 20,
            right: 110,
            bottom: 56,
        };
        assert_eq!(r.width(), 100);
        assert_eq!(r.height(), 36);
        assert!(r.contains(10, 20));
        assert!(r.contains(110, 56));
        assert!(!r.contains(9, 20));
        assert!(!r.contains(111, 20));
        assert!(!r.contains(50, 57));
    }

    #[test]
    fn quiet_mode_never_runs_go_to_location_even_when_it_matches() {
        let mut config = crate::config::default_config();
        // Replace the toolbar group with a quiet one that binds the jump
        // action to a match-all case, so only the quiet filter prevents it.
        let shortcut = crate::constants::DRAG_SHORTCUT.to_string();
        config.shortcuts.insert(
            shortcut.clone(),
            crate::model::Shortcut {
                mode: crate::model::ExecutionMode::Quiet,
                rules: vec![crate::model::Rule {
                    id: "quiet-jump".into(),
                    shortcut: shortcut.clone(),
                    case: String::new(),
                    action: "go_to_location".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        let support = crate::matcher::StaticSupport::default();
        let plan = plan_delivery(&config, &shortcut, "src/main.rs:42:7", "test.exe", &support);
        assert!(matches!(
            plan,
            DeliveryPlan::Skip(DeliverySkip::NoMatchingRule)
        ));

        // A normal quiet action in the same group still runs.
        config
            .shortcuts
            .get_mut(&shortcut)
            .unwrap()
            .rules
            .push(crate::model::Rule {
                id: "quiet-copy".into(),
                shortcut: shortcut.clone(),
                case: String::new(),
                action: "copy".into(),
                ..Default::default()
            });
        let plan = plan_delivery(&config, &shortcut, "src/main.rs:42:7", "test.exe", &support);
        match plan {
            DeliveryPlan::Quiet { rule, .. } => assert_eq!(rule.action, "copy"),
            other => panic!("expected quiet copy, got {other:?}"),
        }
    }

    #[test]
    fn action_group_delivery_resolves_label_icon_and_independent_item_outputs() {
        use crate::model::{ActionGroup, GroupAction, OutputMode};
        let mut config = config_with_rules(
            ExecutionMode::Toolbar,
            vec![rule("r1", "", "group-code"), rule("r2", "", "group-code")],
        );
        config.action_groups.push(ActionGroup {
            id: "code".into(),
            name: "代码处理组".into(),
            icon: Some("code".into()),
            actions: vec![
                GroupAction {
                    action: "trim".into(),
                    clipboard: Some(true),
                    ..Default::default()
                },
                GroupAction {
                    action: "snake_case".into(),
                    output_mode: Some(OutputMode::Popup),
                    clipboard: Some(true),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let DeliveryPlan::Toolbar {
            entries, overflow, ..
        } = plan_delivery(
            &config,
            "MouseClick+MouseMove",
            "text",
            "",
            &StaticSupport::default(),
        )
        else {
            panic!("expected a toolbar plan");
        };
        // Two rules referencing the same group collapse into one button.
        assert_eq!(entries.len(), 1);
        assert!(overflow.is_empty());
        assert_eq!(entries[0].label, "代码处理组");
        assert_eq!(entries[0].rule.icon.as_deref(), Some("code"));

        let members = group_actions(&config, "code");
        assert_eq!(members.len(), 2);
        assert_eq!(members[0].label, "去除首尾空白");
        assert_eq!(members[0].rule.clipboard, Some(true));
        assert_eq!(members[0].rule.output_mode, None);
        assert_eq!(members[1].label, "下划线命名");
        assert_eq!(members[1].rule.output_mode, Some(OutputMode::Popup));
        assert_eq!(members[1].rule.clipboard, Some(true));
        assert!(group_actions(&config, "missing").is_empty());
    }

    #[test]
    fn quiet_mode_skips_action_group_rules() {
        let mut config =
            config_with_rules(ExecutionMode::Quiet, vec![rule("r1", "", "group-code")]);
        config.action_groups.push(crate::model::ActionGroup {
            id: "code".into(),
            name: "代码处理组".into(),
            actions: vec![crate::model::GroupAction {
                action: "trim".into(),
                clipboard: Some(true),
                ..Default::default()
            }],
            ..Default::default()
        });
        let plan = plan_delivery(
            &config,
            "MouseClick+MouseMove",
            "text",
            "",
            &StaticSupport::default(),
        );
        assert_eq!(plan, DeliveryPlan::Skip(DeliverySkip::NoMatchingRule));
    }
}
