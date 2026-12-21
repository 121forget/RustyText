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

pub const TOOLBAR_ACTION_COUNT_MIN: i64 = 0;
pub const TOOLBAR_ACTION_COUNT_DEFAULT: i64 = 6;
pub const TOOLBAR_ACTION_COUNT_MAX: i64 = 12;

pub const TOOLBAR_POSITION_OFFSET_MIN: i64 = -200;
pub const TOOLBAR_POSITION_OFFSET_DEFAULT: i64 = 0;
pub const TOOLBAR_POSITION_OFFSET_MAX: i64 = 200;

pub const TOOLBAR_AUTO_HIDE_DELAY_MIN: i64 = 1;
pub const TOOLBAR_AUTO_HIDE_DELAY_DEFAULT: i64 = 5;
pub const TOOLBAR_AUTO_HIDE_DELAY_MAX: i64 = 10;

pub const TOOLBAR_CORNER_RADIUS_MIN: i64 = 0;
pub const TOOLBAR_CORNER_RADIUS_DEFAULT: i64 = 8;
pub const TOOLBAR_CORNER_RADIUS_MAX: i64 = 24;

pub const TOOLBAR_OPACITY_MIN: i64 = 50;
pub const TOOLBAR_OPACITY_DEFAULT: i64 = 95;
pub const TOOLBAR_OPACITY_MAX: i64 = 100;

pub const TOOLBAR_ANIMATION_DURATION_MIN: i64 = 50;
pub const TOOLBAR_ANIMATION_DURATION_DEFAULT: i64 = 100;
pub const TOOLBAR_ANIMATION_DURATION_MAX: i64 = 300;

pub const POPUP_CORNER_RADIUS_MIN: i64 = 0;
pub const POPUP_CORNER_RADIUS_DEFAULT: i64 = 8;
pub const POPUP_CORNER_RADIUS_MAX: i64 = 18;

pub const UNIFIED_CORNER_RADIUS_MIN: i64 = 0;
pub const UNIFIED_CORNER_RADIUS_MAX: i64 = POPUP_CORNER_RADIUS_MAX;
pub const UNIFIED_CORNER_RADIUS_DEFAULT: i64 = POPUP_CORNER_RADIUS_DEFAULT;

pub const POPUP_OPACITY_MIN: i64 = 80;
pub const POPUP_OPACITY_DEFAULT: i64 = 100;
pub const POPUP_OPACITY_MAX: i64 = 100;

pub const POPUP_FONT_SIZE_MIN: i64 = 12;
pub const POPUP_FONT_SIZE_DEFAULT: i64 = 14;
pub const POPUP_FONT_SIZE_MAX: i64 = 18;
