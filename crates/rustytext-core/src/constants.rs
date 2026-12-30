// SPDX-License-Identifier: GPL-3.0-or-later
// Portions originate from TextGO (Xylitol and contributors).
// Adapted for RustyText in December 2026. See the repository's NOTICE.md.

//! Constants ported from `src/lib/constants.ts` (commit 91d940e).

pub const LLM_PROVIDERS: [&str; 8] = [
    "ollama",
    "lmstudio",
    "openrouter",
    "openai",
    "anthropic",
    "google",
    "xai",
    "deepseek",
];

pub const DRAG_SHORTCUT: &str = "MouseClick+MouseMove";
pub const DBCLICK_SHORTCUT: &str = "MouseClick+MouseClick";
pub const TRIPLE_CLICK_SHORTCUT: &str = "MouseClick+MouseClick+MouseClick";
pub const SHIFT_CLICK_SHORTCUT: &str = "Shift+MouseClick";
pub const LONG_PRESS_SHORTCUT: &str = "LongPress";

/// `dwExtraInfo` marker attached to TextGO's own synthetic input (clipboard
/// fallback Ctrl+C). Hooks ignore events carrying this value.
pub const INJECTED_INPUT_TAG: usize = 0x5447_4F4E_4154_4956; // "TGONATIV"

pub const MODEL_MARK: &str = "model-";
pub const REGEXP_MARK: &str = "regexp-";
pub const PREDICATE_MARK: &str = "predicate-";
pub const SCRIPT_MARK: &str = "script-";
pub const PROMPT_MARK: &str = "prompt-";
pub const SEARCHER_MARK: &str = "searcher-";
pub const APP_MARK: &str = "app-";
pub const GROUP_MARK: &str = "group-";

/// Limits for user-defined action groups (a toolbar secondary page).
pub const ACTION_GROUP_MAX: usize = 32;
pub const GROUP_ACTIONS_MAX: usize = 16;
pub const ACTION_GROUP_NAME_MAX: usize = 64;

/// Browser choices offered for web search actions (display name, config value).
/// Extends the reference app's Windows list with mainstream Chinese browsers.
pub const SEARCHER_BROWSERS: [(&str, &str); 12] = [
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
];

/// Maximum length of a searcher's browser identifier or executable path.
pub const SEARCHER_BROWSER_MAX: usize = 128;

pub const TOOLBAR_ACTION_COUNT_MIN: i64 = 0;
pub const TOOLBAR_ACTION_COUNT_DEFAULT: i64 = 6;
pub const TOOLBAR_ACTION_COUNT_MAX: i64 = 12;

/// Continuous toolbar scale, expressed as a percentage of the reference size.
pub const TOOLBAR_SCALE_MIN: i64 = 60;
pub const TOOLBAR_SCALE_DEFAULT: i64 = 100;
pub const TOOLBAR_SCALE_MAX: i64 = 200;

pub const TOOLBAR_POSITION_OFFSET_MIN: i64 = -200;
pub const TOOLBAR_POSITION_OFFSET_DEFAULT: i64 = 0;
pub const TOOLBAR_POSITION_OFFSET_MAX: i64 = 200;

pub const TOOLBAR_AUTO_HIDE_DELAY_MIN: i64 = 1;
pub const TOOLBAR_AUTO_HIDE_DELAY_DEFAULT: i64 = 5;
pub const TOOLBAR_AUTO_HIDE_DELAY_MAX: i64 = 10;

pub const TOOLBAR_CORNER_RADIUS_MIN: i64 = 0;
pub const TOOLBAR_CORNER_RADIUS_DEFAULT: i64 = 8;
pub const TOOLBAR_CORNER_RADIUS_MAX: i64 = 24;

pub const TOOLBAR_OPACITY_MIN: i64 = 10;
pub const TOOLBAR_OPACITY_DEFAULT: i64 = 95;
pub const TOOLBAR_OPACITY_MAX: i64 = 100;

pub const TOOLBAR_ANIMATION_DURATION_MIN: i64 = 50;
pub const TOOLBAR_ANIMATION_DURATION_DEFAULT: i64 = 100;
pub const TOOLBAR_ANIMATION_DURATION_MAX: i64 = 300;

pub const POPUP_CORNER_RADIUS_MIN: i64 = 0;
pub const POPUP_CORNER_RADIUS_DEFAULT: i64 = 8;
pub const POPUP_CORNER_RADIUS_MAX: i64 = 24;

pub const SETTINGS_CORNER_RADIUS_MIN: i64 = 0;
pub const SETTINGS_CORNER_RADIUS_DEFAULT: i64 = 8;
pub const SETTINGS_CORNER_RADIUS_MAX: i64 = 24;

/// Unified radius covers every themed surface: settings, toolbar and popup.
pub const UNIFIED_CORNER_RADIUS_MIN: i64 = 0;
pub const UNIFIED_CORNER_RADIUS_MAX: i64 = SETTINGS_CORNER_RADIUS_MAX;
pub const UNIFIED_CORNER_RADIUS_DEFAULT: i64 = SETTINGS_CORNER_RADIUS_DEFAULT;

pub const POPUP_OPACITY_MIN: i64 = 10;
pub const POPUP_OPACITY_DEFAULT: i64 = 100;
pub const POPUP_OPACITY_MAX: i64 = 100;

pub const POPUP_FONT_SIZE_MIN: i64 = 12;
pub const POPUP_FONT_SIZE_DEFAULT: i64 = 14;
pub const POPUP_FONT_SIZE_MAX: i64 = 18;

/// Custom action icons persist in `Rule.icon` / `Prompt.icon` as
/// `custom:<absolute path>` so built-in vector ids stay untouched.
pub const CUSTOM_ICON_PREFIX: &str = "custom:";
pub const CUSTOM_ICON_PATH_MAX: usize = 4096;
pub const CUSTOM_ICON_EXTENSIONS: [&str; 3] = ["svg", "png", "ico"];

/// Path carried by a custom icon id, or `None` for a built-in icon id.
pub fn custom_icon_path(id: &str) -> Option<&str> {
    id.strip_prefix(CUSTOM_ICON_PREFIX)
        .filter(|path| !path.is_empty())
}

/// Persisted id for a custom icon file path.
pub fn custom_icon_id(path: &str) -> String {
    format!("{CUSTOM_ICON_PREFIX}{path}")
}

/// Whether `path` carries one of the supported icon extensions.
pub fn custom_icon_extension_supported(path: &str) -> bool {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("");
    CUSTOM_ICON_EXTENSIONS
        .iter()
        .any(|allowed| extension.eq_ignore_ascii_case(allowed))
}

/// Validate an icon id that may reference a custom file. Built-in ids pass
/// through unchanged; custom ids must be a supported image file path.
pub fn validate_icon_id(id: &str) -> Result<(), String> {
    let Some(path) = custom_icon_path(id) else {
        return Ok(());
    };
    if path.len() > CUSTOM_ICON_PATH_MAX {
        return Err("自定义图标路径不能超过 4096 个字符".to_string());
    }
    if !custom_icon_extension_supported(path) {
        return Err("自定义图标仅支持 SVG、PNG 或 ICO 文件".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_icon_ids_parse_and_validate() {
        assert_eq!(custom_icon_path("copy"), None);
        assert_eq!(custom_icon_path("custom:"), None);
        let id = custom_icon_id(r"C:\icons\star.png");
        assert_eq!(custom_icon_path(&id), Some(r"C:\icons\star.png"));
        assert!(validate_icon_id(&id).is_ok());
        assert!(validate_icon_id(&custom_icon_id("a/b/icon.SVG")).is_ok());
        assert!(validate_icon_id(&custom_icon_id("a/b/icon.ico")).is_ok());
        assert!(validate_icon_id(&custom_icon_id("a/b/icon.jpg")).is_err());
        let long = format!("custom:{}", "a".repeat(CUSTOM_ICON_PATH_MAX + 1));
        assert!(validate_icon_id(&long).is_err());
        // Built-in ids are not the concern of this helper.
        assert!(validate_icon_id("ai").is_ok());
    }
}
