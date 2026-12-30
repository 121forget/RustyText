//! Vector icons for toolbar actions.
//!
//! Each icon is a monochrome SVG embedded at compile time and identified by a
//! stable string stored in `Rule.icon`. The same identifiers are used by the
//! GPUI settings window and the native Win32 toolbar, so a choice made in the
//! settings view is rendered identically on the toolbar.

/// Icons selectable for a toolbar action button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionIcon {
    Copy,
    Cut,
    Paste,
    OpenUrls,
    OpenPaths,
    GoToLocation,
    Text,
    Case,
    Words,
    Reverse,
    Trim,
    Escape,
    Deburr,
    Ai,
    Translate,
    Explain,
    Summarize,
    Polish,
    Script,
    Search,
    Formula,
    Recognize,
    Info,
    /// Toolbar overflow ("more") trigger; never stored in `Rule.icon` and not
    /// offered in the icon picker.
    More,
}

impl ActionIcon {
    /// Stable id persisted in `Rule.icon`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Cut => "cut",
            Self::Paste => "paste",
            Self::OpenUrls => "open_urls",
            Self::OpenPaths => "open_paths",
            Self::GoToLocation => "go_to_location",
            Self::Text => "text",
            Self::Case => "case",
            Self::Words => "words",
            Self::Reverse => "reverse",
            Self::Trim => "trim",
            Self::Escape => "escape",
            Self::Deburr => "deburr",
            Self::Ai => "ai",
            Self::Translate => "translate",
            Self::Explain => "explain",
            Self::Summarize => "summarize",
            Self::Polish => "polish",
            Self::Script => "script",
            Self::Search => "search",
            Self::Formula => "formula",
            Self::Recognize => "recognize",
            Self::Info => "info",
            Self::More => "more",
        }
    }

    /// Chinese caption shown in the icon picker.
    pub fn label(self) -> &'static str {
        match self {
            Self::Copy => "复制",
            Self::Cut => "剪切",
            Self::Paste => "粘贴",
            Self::OpenUrls => "打开链接",
            Self::OpenPaths => "打开路径",
            Self::GoToLocation => "跳到编辑器",
            Self::Text => "文本",
            Self::Case => "命名格式",
            Self::Words => "拆分单词",
            Self::Reverse => "反转",
            Self::Trim => "修剪空白",
            Self::Escape => "转义",
            Self::Deburr => "变音符",
            Self::Ai => "AI 对话",
            Self::Translate => "翻译",
            Self::Explain => "解释",
            Self::Summarize => "总结",
            Self::Polish => "润色",
            Self::Script => "脚本",
            Self::Search => "网页搜索",
            Self::Formula => "公式",
            Self::Recognize => "识别",
            Self::Info => "通用",
            Self::More => "更多",
        }
    }

    /// Raw SVG bytes embedded at compile time.
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::Copy => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-copy.svg"
            )),
            Self::Cut => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-cut.svg"
            )),
            Self::Paste => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-paste.svg"
            )),
            Self::OpenUrls => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-open-urls.svg"
            )),
            Self::OpenPaths => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-open-paths.svg"
            )),
            Self::GoToLocation => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-go-to-location.svg"
            )),
            Self::Text => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-text.svg"
            )),
            Self::Case => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-case.svg"
            )),
            Self::Words => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-words.svg"
            )),
            Self::Reverse => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-reverse.svg"
            )),
            Self::Trim => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-trim.svg"
            )),
            Self::Escape => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-escape.svg"
            )),
            Self::Deburr => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-deburr.svg"
            )),
            Self::Ai => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-ai.svg"
            )),
            Self::Translate => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-translate.svg"
            )),
            Self::Explain => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-explain.svg"
            )),
            Self::Summarize => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-summarize.svg"
            )),
            Self::Polish => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-polish.svg"
            )),
            Self::Script => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-script.svg"
            )),
            Self::Search => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-search.svg"
            )),
            Self::Formula => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-formula.svg"
            )),
            Self::Recognize => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-recognize.svg"
            )),
            Self::Info => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-default.svg"
            )),
            Self::More => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-more.svg"
            )),
        }
    }

    /// All selectable icons, in picker order.
    pub const ALL: &'static [ActionIcon] = &[
        Self::Copy,
        Self::Cut,
        Self::Paste,
        Self::OpenUrls,
        Self::OpenPaths,
        Self::GoToLocation,
        Self::Text,
        Self::Case,
        Self::Words,
        Self::Reverse,
        Self::Trim,
        Self::Escape,
        Self::Deburr,
        Self::Ai,
        Self::Translate,
        Self::Explain,
        Self::Summarize,
        Self::Polish,
        Self::Script,
        Self::Search,
        Self::Formula,
        Self::Recognize,
        Self::Info,
    ];

    /// Resolve a persisted id, falling back to the generic icon.
    pub fn from_id(id: &str) -> Self {
        if id == Self::More.id() {
            return Self::More;
        }
        Self::ALL
            .iter()
            .copied()
            .find(|icon| icon.id() == id)
            .unwrap_or(Self::Info)
    }
}

/// Default icon for a bound action identifier.
pub fn icon_for_action(action: &str) -> ActionIcon {
    use rustytext_core::constants::{APP_MARK, GROUP_MARK, PROMPT_MARK, SCRIPT_MARK, SEARCHER_MARK};

    if action.starts_with(GROUP_MARK) {
        return ActionIcon::More;
    }
    if action.starts_with(PROMPT_MARK) {
        return ActionIcon::Ai;
    }
    if action.starts_with(SCRIPT_MARK) {
        return ActionIcon::Script;
    }
    if action.starts_with(SEARCHER_MARK) {
        return ActionIcon::Search;
    }
    if action.starts_with(APP_MARK) {
        return ActionIcon::GoToLocation;
    }
    match action {
        "copy" => ActionIcon::Copy,
        "cut" => ActionIcon::Cut,
        "paste" => ActionIcon::Paste,
        "open_urls" => ActionIcon::OpenUrls,
        "open_paths" => ActionIcon::OpenPaths,
        "go_to_location" => ActionIcon::GoToLocation,
        "camel_case" | "pascal_case" | "lower_case" | "start_case" | "upper_case"
        | "snake_case" | "kebab_case" | "constant_case" => ActionIcon::Case,
        "words" => ActionIcon::Words,
        "reverse" => ActionIcon::Reverse,
        "trim" | "ltrim" | "rtrim" => ActionIcon::Trim,
        "escape" | "unescape" => ActionIcon::Escape,
        "deburr" => ActionIcon::Deburr,
        "latex_to_omml" => ActionIcon::Formula,
        _ => ActionIcon::Info,
    }
}

/// A resolved button icon: either a built-in vector glyph or a user-uploaded
/// image file (`custom:<path>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconSource<'a> {
    Builtin(ActionIcon),
    Custom(&'a str),
}

/// Resolve a persisted icon id, falling back to `fallback` when absent.
pub fn icon_source_for_id<'a>(id: Option<&'a str>, fallback: ActionIcon) -> IconSource<'a> {
    match id {
        Some(id) => match rustytext_core::constants::custom_icon_path(id) {
            Some(path) => IconSource::Custom(path),
            None => IconSource::Builtin(ActionIcon::from_id(id)),
        },
        None => IconSource::Builtin(fallback),
    }
}

/// Effective icon for a runtime rule (already resolved by toolbar planning).
pub fn rule_icon_source(rule: &rustytext_core::model::Rule) -> IconSource<'_> {
    icon_source_for_id(rule.icon.as_deref(), icon_for_action(&rule.action))
}

/// Effective icon before runtime toolbar planning, for the settings rule editor.
pub fn configured_icon_source<'a>(
    config: &'a rustytext_core::model::ConfigFile,
    rule: &'a rustytext_core::model::Rule,
) -> IconSource<'a> {
    icon_source_for_id(
        rustytext_core::toolbar::configured_rule_icon(config, rule),
        icon_for_action(&rule.action),
    )
}

/// Effective icon for an AI prompt entry.
pub fn prompt_icon_source<'a>(prompt: &'a rustytext_core::model::Prompt) -> IconSource<'a> {
    icon_source_for_id(prompt.icon.as_deref(), ActionIcon::Ai)
}

#[cfg(test)]
mod tests {
    use super::{icon_for_action, icon_source_for_id, ActionIcon, IconSource};

    #[test]
    fn all_icon_ids_round_trip() {
        for icon in ActionIcon::ALL {
            assert_eq!(ActionIcon::from_id(icon.id()), *icon);
        }
    }

    #[test]
    fn custom_icon_ids_resolve_to_their_path() {
        assert_eq!(
            icon_source_for_id(Some("custom:C:\\icons\\star.png"), ActionIcon::Ai),
            IconSource::Custom("C:\\icons\\star.png")
        );
        assert_eq!(
            icon_source_for_id(Some("copy"), ActionIcon::Ai),
            IconSource::Builtin(ActionIcon::Copy)
        );
        assert_eq!(
            icon_source_for_id(None, ActionIcon::Info),
            IconSource::Builtin(ActionIcon::Info)
        );
        // Empty custom ids are not valid files and fall back like unknown ids.
        assert_eq!(
            icon_source_for_id(Some("custom:"), ActionIcon::Ai),
            IconSource::Builtin(ActionIcon::Info)
        );
    }

    #[test]
    fn ai_dialog_icons_are_selectable() {
        let ids: Vec<&str> = ActionIcon::ALL.iter().map(|icon| icon.id()).collect();
        for id in ["translate", "explain", "summarize", "polish"] {
            assert!(ids.contains(&id), "missing selectable icon: {id}");
        }
    }

    #[test]
    fn go_to_location_uses_its_dedicated_icon_and_is_selectable() {
        assert_eq!(icon_for_action("go_to_location"), ActionIcon::GoToLocation);
        assert_eq!(
            ActionIcon::from_id("go_to_location"),
            ActionIcon::GoToLocation
        );
        assert_eq!(ActionIcon::GoToLocation.label(), "跳到编辑器");
        assert!(ActionIcon::ALL.contains(&ActionIcon::GoToLocation));
        assert_eq!(
            icon_for_action("copy"),
            ActionIcon::Copy,
            "existing action icon mapping must not change"
        );
    }
}
