// SPDX-License-Identifier: GPL-3.0-or-later
// Portions originate from TextGO (Xylitol and contributors).
// Adapted for RustyText in December 2026. See the repository's NOTICE.md.

//! Action output policy, built-in result helpers, history and request guard
//! (commit 91d940e, `src/lib/executor.ts`).

use crate::model::{Entry, Rule};
use regex::Regex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// Shared execution generation. Starting any new request invalidates all earlier
/// guards in the process (the original stored the same token in shared browser
/// storage across windows).
#[derive(Clone, Debug, Default)]
pub struct ExecutionGuard {
    generation: Arc<AtomicU64>,
}

impl ExecutionGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a new request generation and return a check that becomes false
    /// once another request starts.
    pub fn begin(&self) -> GuardToken {
        let id = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        GuardToken {
            generation: self.generation.clone(),
            id,
        }
    }

    pub fn current(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Debug)]
pub struct GuardToken {
    generation: Arc<AtomicU64>,
    id: u64,
}

impl GuardToken {
    pub fn is_current(&self) -> bool {
        self.generation.load(Ordering::SeqCst) == self.id
    }
}

/// What the executor should do with an action result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputDecision {
    /// Return text to the toolbar without side effects.
    Preview(String),
    /// Replace the selection; optionally leave the result on the clipboard.
    Replace { text: String, clipboard: bool },
    /// Open the popup window; optionally copy when it appears.
    Popup { copy_on_popup: bool },
    /// Copy result to clipboard.
    Copy { text: String },
    /// No visible result and no side effect.
    None,
}

/// Built-in text processors whose result replaces the current selection by default.
pub fn is_text_processor_action(action: &str) -> bool {
    matches!(
        action,
        "trim"
            | "ltrim"
            | "rtrim"
            | "reverse"
            | "escape"
            | "unescape"
            | "camel_case"
            | "pascal_case"
            | "lower_case"
            | "start_case"
            | "upper_case"
            | "snake_case"
            | "kebab_case"
            | "constant_case"
            | "words"
            | "deburr"
    )
}

/// Output followed by an action when the rule leaves output settings unset.
/// Every text-producing action owns its default: built-in text processors
/// replace the selection directly, while LaTeX → OMML keeps the result-window
/// default and remaining actions copy their result.
pub fn default_output_for_action(action: &str, result: &str) -> OutputDecision {
    match action {
        "" => OutputDecision::None,
        "latex_to_omml" => OutputDecision::Popup {
            copy_on_popup: false,
        },
        _ if is_text_processor_action(action) => OutputDecision::Replace {
            text: result.to_string(),
            clipboard: false,
        },
        _ => OutputDecision::Copy {
            text: result.to_string(),
        },
    }
}

/// Output branch shared by builtin/script executors: preview first, then the
/// explicit output mode, then the action's own default output.
pub fn decide_output(rule: &Rule, result: &str) -> OutputDecision {
    if rule.preview == Some(true) {
        return OutputDecision::Preview(result.to_string());
    }
    match rule.output_mode {
        Some(crate::model::OutputMode::Replace) => OutputDecision::Replace {
            text: result.to_string(),
            clipboard: rule.clipboard == Some(true),
        },
        Some(crate::model::OutputMode::Popup) => OutputDecision::Popup {
            copy_on_popup: rule.clipboard == Some(true),
        },
        None => match rule.clipboard {
            Some(true) => OutputDecision::Copy {
                text: result.to_string(),
            },
            Some(false) => OutputDecision::None,
            None => default_output_for_action(&rule.action, result),
        },
    }
}

/// Insert a history record at the front and cap the list.
/// A non-positive cap stores nothing, mirroring `slice(0, 0)`.
pub fn push_history(entries: &mut Vec<Entry>, entry: Entry, cap: i64) {
    entries.insert(0, entry);
    let cap = cap.max(0) as usize;
    if entries.len() > cap {
        entries.truncate(cap);
    }
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"https?://(?:www\.)?[-a-zA-Z0-9@:%._+~#=]{1,256}\.[a-zA-Z0-9()]{1,6}\b[-a-zA-Z0-9()@:%_+.~#?&/=]*"#)
            .expect("valid url regex")
    })
}

fn path_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?:[a-zA-Z]:\\[^<>:"|?*\n\r/]+(?:\\[^<>:"|?*\n\r/]+)*|~?/[^<>:"|?*\n\r\\]+(?:/[^<>:"|?*\n\r\\]+)*)"#)
            .expect("valid path regex")
    })
}

/// Extract every HTTP(S) URL in order (`open_urls` builtin).
pub fn extract_urls(text: &str) -> Vec<String> {
    url_regex()
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect()
}

/// Extract every Windows/Unix-looking path in order (`open_paths` builtin).
pub fn extract_paths(text: &str) -> Vec<String> {
    path_regex()
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect()
}

// --- Built-in text processors -------------------------------------------------

pub fn reverse_string(text: &str) -> String {
    text.chars().rev().collect()
}

/// `es-toolkit` `escape`: HTML-escape `& < > " '`.
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// `es-toolkit` `unescape`: reverse of `escape`.
pub fn unescape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let mut replaced = false;
        for (entity, ch) in [
            ("&amp;", '&'),
            ("&lt;", '<'),
            ("&gt;", '>'),
            ("&quot;", '"'),
            ("&#39;", '\''),
        ] {
            if let Some(after) = tail.strip_prefix(entity) {
                out.push(ch);
                rest = after;
                replaced = true;
                break;
            }
        }
        if !replaced {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

fn word_category(c: char) -> u8 {
    if c.is_lowercase() {
        1
    } else if c.is_uppercase() {
        2
    } else if c.is_numeric() {
        3
    } else if c.is_alphabetic() {
        4
    } else {
        0
    }
}

/// Word tokenizer approximating `es-toolkit/string` `words` for the naming
/// converters: splits on non-alphanumeric separators, lower→upper, acronym
/// boundaries (`XMLHttp` -> `XML`, `Http`), letter↔digit transitions and
/// uncased scripts (CJK) vs cased runs. Exact es-toolkit edge cases for
/// contractions and emoji may be counted differently.
pub fn words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    let mut prev_cat = 0u8;
    for (i, &c) in chars.iter().enumerate() {
        let cat = word_category(c);
        if cat == 0 {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            prev_cat = 0;
            continue;
        }
        if !current.is_empty() {
            let next_cat = chars.get(i + 1).map(|&n| word_category(n)).unwrap_or(0);
            let boundary = match (prev_cat, cat) {
                (1, 2) | (1, 3) | (2, 3) | (3, 1) | (3, 2) => true,
                (2, 2) if next_cat == 1 => true,
                (4, _) if cat != 4 => true,
                (_, 4) if prev_cat != 4 => true,
                _ => false,
            };
            if boundary {
                out.push(std::mem::take(&mut current));
            }
        }
        current.push(c);
        prev_cat = cat;
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn upper_first(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn capitalize_lower(word: &str) -> String {
    let lower = word.to_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn camel_case(text: &str) -> String {
    words(text)
        .into_iter()
        .enumerate()
        .map(|(index, word)| {
            if index == 0 {
                word.to_lowercase()
            } else {
                capitalize_lower(&word)
            }
        })
        .collect()
}

pub fn pascal_case(text: &str) -> String {
    words(text).iter().map(|w| capitalize_lower(w)).collect()
}

pub fn lower_case(text: &str) -> String {
    words(text)
        .iter()
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn upper_case(text: &str) -> String {
    words(text)
        .iter()
        .map(|w| w.to_uppercase())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn start_case(text: &str) -> String {
    words(text)
        .iter()
        .map(|w| upper_first(w))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn snake_case(text: &str) -> String {
    words(text)
        .iter()
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join("_")
}

pub fn kebab_case(text: &str) -> String {
    words(text)
        .iter()
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join("-")
}

pub fn constant_case(text: &str) -> String {
    words(text)
        .iter()
        .map(|w| w.to_uppercase())
        .collect::<Vec<_>>()
        .join("_")
}

fn deburr_char(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{0300}'..='\u{036F}' => "",
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' => "A",
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => "C",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'Ð' | 'Ď' | 'Đ' => "D",
        'ð' | 'ď' | 'đ' => "d",
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => "E",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => "G",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'Ĥ' | 'Ħ' => "H",
        'ĥ' | 'ħ' => "h",
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => "I",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'Ĵ' => "J",
        'ĵ' => "j",
        'Ķ' => "K",
        'ķ' => "k",
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' => "L",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' => "N",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' => "O",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'Ŕ' | 'Ŗ' | 'Ř' => "R",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'Ś' | 'Ŝ' | 'Ş' | 'Š' => "S",
        'ś' | 'ŝ' | 'ş' | 'š' => "s",
        'Ţ' | 'Ť' | 'Ŧ' => "T",
        'ţ' | 'ť' | 'ŧ' => "t",
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => "U",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'Ŵ' => "W",
        'ŵ' => "w",
        'Ý' | 'Ÿ' | 'Ŷ' => "Y",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'Ź' | 'Ż' | 'Ž' => "Z",
        'ź' | 'ż' | 'ž' => "z",
        'Æ' => "Ae",
        'æ' => "ae",
        'Œ' => "Oe",
        'œ' => "oe",
        'ß' => "ss",
        'Þ' => "Th",
        'þ' => "th",
        _ => return None,
    })
}

/// Removes common Latin diacritics and combining marks (approximates
/// `es-toolkit` `deburr`; non-Latin combining sequences outside the basic
/// range are left as-is).
pub fn deburr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match deburr_char(c) {
            Some(replacement) => out.push_str(replacement),
            None => out.push(c),
        }
    }
    out
}

/// Built-in processors supported in the native core. Covers the T14 naming
/// converters (`es-toolkit/string`-style) in addition to the simple text
/// processors from T11. `cut`/`paste` remain explicit unsupported actions in
/// the action planner (keyboard simulation is not part of this stage).
pub fn builtin_text_result(action: &str, selection: &str) -> Option<String> {
    match action {
        "copy" | "cut" | "paste" => Some(String::new()),
        "open_urls" => {
            let urls = extract_urls(selection);
            Some(urls.join("\n"))
        }
        "open_paths" => {
            let paths = extract_paths(selection);
            Some(paths.join("\n"))
        }
        "trim" => Some(crate::js::js_trim(selection).to_string()),
        "ltrim" => Some(crate::js::js_trim_start(selection).to_string()),
        "rtrim" => Some(crate::js::js_trim_end(selection).to_string()),
        "reverse" => Some(reverse_string(selection)),
        "escape" => Some(escape_html(selection)),
        "unescape" => Some(unescape_html(selection)),
        "camel_case" => Some(camel_case(selection)),
        "pascal_case" => Some(pascal_case(selection)),
        "lower_case" => Some(lower_case(selection)),
        "start_case" => Some(start_case(selection)),
        "upper_case" => Some(upper_case(selection)),
        "snake_case" => Some(snake_case(selection)),
        "kebab_case" => Some(kebab_case(selection)),
        "constant_case" => Some(constant_case(selection)),
        "words" => Some(words(selection).join(" ")),
        "deburr" => Some(deburr(selection)),
        "latex_to_omml" => Some(crate::latex::latex_to_omml(selection)),
        _ => None,
    }
}

/// Percent-encode like JavaScript `encodeURIComponent` (UTF-8 bytes, uppercase
/// hex, unreserved set `A-Z a-z 0-9 - _ . ! ~ * ' ( )`).
pub fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Expand a searcher URL template exactly like the reference:
/// `{{selection}}` then `{{clipboard}}` are replaced with the trimmed,
/// percent-encoded values; the result is split on newlines and blank lines are
/// dropped.
pub fn searcher_urls(template: &str, selection: &str, clipboard: &str) -> Vec<String> {
    let expanded = template
        .replace("{{selection}}", &encode_uri_component(selection.trim()))
        .replace("{{clipboard}}", &encode_uri_component(clipboard.trim()));
    expanded
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Side effects a T11 action plans to perform. Everything expensive or
/// platform-specific stays outside this pure crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionPlan {
    CopyToClipboard(String),
    /// Built-in text result to paste over the current selection.
    Replace(String),
    /// Explicitly produce no output and no side effect.
    NoOutput,
    /// URLs or paths to open through the shell in order (`open_urls`,
    /// `open_paths`, and searcher expansions). `browser` is set only by a
    /// searcher that specifies a browser; `None` uses the system default.
    OpenTargets {
        targets: Vec<String>,
        browser: Option<String>,
    },
    /// Built-in text result to show in the existing result popup window.
    Popup {
        text: String,
        copy_on_popup: bool,
    },
}

/// Stable, log-safe reasons an action cannot be executed yet (or at all).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionPlanError {
    /// Action id is unknown or belongs to a later stage (scripts, prompts,
    /// cut/paste keyboard simulation).
    UnsupportedAction(String),
    UnsupportedOutputMode,
    PreviewNotSupported,
    SearcherNotFound(String),
    NothingToOpen,
}

impl ActionPlanError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedAction(_) => "unsupported_action",
            Self::UnsupportedOutputMode => "unsupported_output_mode",
            Self::PreviewNotSupported => "preview_not_supported",
            Self::SearcherNotFound(_) => "searcher_not_found",
            Self::NothingToOpen => "nothing_to_open",
        }
    }
}

/// Decides what clicking/triggering `rule` should do without touching the
/// platform. Built-in copy/open actions, text processors with the clipboard
/// output and searchers are covered; replace/popup/preview/script/prompt/cut/
/// paste return explicit unsupported errors for later stages.
pub fn plan_rule_action(
    rule: &Rule,
    selection: &str,
    clipboard: &str,
    config: &crate::model::ConfigFile,
) -> Result<ActionPlan, ActionPlanError> {
    let action = rule.action.as_str();

    if let Some(id) = action.strip_prefix(crate::constants::SEARCHER_MARK) {
        let searcher = config
            .searchers
            .iter()
            .find(|s| s.id == id && !s.url.trim().is_empty())
            .ok_or_else(|| ActionPlanError::SearcherNotFound(id.to_string()))?;
        let urls = searcher_urls(&searcher.url, selection, clipboard);
        if urls.is_empty() {
            return Err(ActionPlanError::NothingToOpen);
        }
        let browser = searcher
            .browser
            .as_deref()
            .map(str::trim)
            .filter(|browser| !browser.is_empty())
            .map(str::to_string);
        return Ok(ActionPlan::OpenTargets {
            targets: urls,
            browser,
        });
    }

    match action {
        "copy" => return Ok(ActionPlan::CopyToClipboard(selection.to_string())),
        "cut" | "paste" => return Err(ActionPlanError::UnsupportedAction(action.to_string())),
        "open_urls" => {
            let urls = extract_urls(selection);
            if urls.is_empty() {
                return Err(ActionPlanError::NothingToOpen);
            }
            return Ok(ActionPlan::OpenTargets {
                targets: urls,
                browser: None,
            });
        }
        "open_paths" => {
            let paths = extract_paths(selection);
            if paths.is_empty() {
                return Err(ActionPlanError::NothingToOpen);
            }
            return Ok(ActionPlan::OpenTargets {
                targets: paths,
                browser: None,
            });
        }
        _ => {}
    }

    let Some(result) = builtin_text_result(action, selection) else {
        return Err(ActionPlanError::UnsupportedAction(action.to_string()));
    };
    match decide_output(rule, &result) {
        OutputDecision::Preview(_) => Err(ActionPlanError::PreviewNotSupported),
        OutputDecision::Copy { text } => Ok(ActionPlan::CopyToClipboard(text)),
        OutputDecision::Replace { text, .. } => Ok(ActionPlan::Replace(text)),
        OutputDecision::Popup { copy_on_popup } => Ok(ActionPlan::Popup {
            text: result,
            copy_on_popup,
        }),
        // The LaTeX → OMML converter defaults to the existing result window
        // even when an old rule explicitly disables clipboard copying.
        OutputDecision::None if action == "latex_to_omml" => Ok(ActionPlan::Popup {
            text: result,
            copy_on_popup: false,
        }),
        OutputDecision::None => Ok(ActionPlan::NoOutput),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{OutputMode, Rule};

    #[test]
    fn guard_invalidates_earlier_token_when_new_request_starts() {
        let guard = ExecutionGuard::new();
        let first = guard.begin();
        assert!(first.is_current());
        let second = guard.begin();
        assert!(!first.is_current());
        assert!(second.is_current());
        assert_eq!(guard.current(), 2);
    }

    #[test]
    fn guard_tokens_from_shared_clone_interfere_as_in_original() {
        let guard = ExecutionGuard::new();
        let other = guard.clone();
        let first = guard.begin();
        let _second = other.begin();
        assert!(!first.is_current());
    }

    #[test]
    fn output_decision_prefers_preview_then_output_mode_then_clipboard() {
        let mut rule = Rule {
            preview: Some(true),
            output_mode: Some(OutputMode::Replace),
            ..Rule::default()
        };
        assert_eq!(
            decide_output(&rule, "r"),
            OutputDecision::Preview("r".into())
        );

        rule.preview = Some(false);
        rule.clipboard = Some(true);
        assert_eq!(
            decide_output(&rule, "r"),
            OutputDecision::Replace {
                text: "r".into(),
                clipboard: true
            }
        );

        rule.output_mode = Some(OutputMode::Popup);
        assert_eq!(
            decide_output(&rule, "r"),
            OutputDecision::Popup {
                copy_on_popup: true
            }
        );

        rule.output_mode = None;
        assert_eq!(
            decide_output(&rule, "r"),
            OutputDecision::Copy { text: "r".into() }
        );

        rule.clipboard = Some(false);
        assert_eq!(decide_output(&rule, "r"), OutputDecision::None);
        rule.clipboard = None;
        assert_eq!(decide_output(&rule, "r"), OutputDecision::None);
    }

    #[test]
    fn unset_output_follows_the_action_default() {
        let mut rule = Rule {
            action: "reverse".into(),
            ..Rule::default()
        };
        // Built-in text processors replace the selection by default.
        assert_eq!(
            decide_output(&rule, "cba"),
            OutputDecision::Replace {
                text: "cba".into(),
                clipboard: false,
            }
        );
        // An explicit "off" still suppresses output.
        rule.clipboard = Some(false);
        assert_eq!(decide_output(&rule, "cba"), OutputDecision::None);
        // A non-text action still copies by default.
        let copy = Rule {
            action: "copy".into(),
            ..Rule::default()
        };
        assert_eq!(
            decide_output(&copy, "abc"),
            OutputDecision::Copy { text: "abc".into() }
        );
        // LaTeX → OMML keeps its result-window default.
        let latex = Rule {
            action: "latex_to_omml".into(),
            ..Rule::default()
        };
        assert_eq!(
            decide_output(&latex, "<m:oMath/>"),
            OutputDecision::Popup {
                copy_on_popup: false
            }
        );
    }

    #[test]
    fn history_unshifts_and_caps() {
        let mk = |id: &str| Entry {
            id: id.into(),
            ..Default::default()
        };
        let mut entries = vec![mk("old")];
        push_history(&mut entries, mk("new"), 2);
        assert_eq!(
            entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["new", "old"]
        );
        push_history(&mut entries, mk("newer"), 2);
        assert_eq!(
            entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["newer", "new"]
        );
        push_history(&mut entries, mk("zero"), 0);
        assert!(entries.is_empty());
        push_history(&mut entries, mk("neg"), -5);
        assert!(entries.is_empty());
    }

    #[test]
    fn url_and_path_extraction_match_multiple_items_in_order() {
        assert_eq!(
            extract_urls("see https://a.com/x?y=1 and http://b.cn/z end"),
            vec!["https://a.com/x?y=1", "http://b.cn/z"]
        );
        // Path extraction is run on its own input: on mixed text the original
        // greedy path pattern also captures URL path fragments.
        assert_eq!(
            extract_paths("C:\\Temp\\a.txt\n/home/u/b"),
            vec!["C:\\Temp\\a.txt", "/home/u/b"]
        );
        assert!(extract_urls("no links").is_empty());
        assert!(extract_paths("no paths").is_empty());
    }

    #[test]
    fn builtin_processors_handle_edge_cases() {
        assert_eq!(builtin_text_result("trim", "  a  ").unwrap(), "a");
        assert_eq!(builtin_text_result("ltrim", "  a  ").unwrap(), "a  ");
        assert_eq!(builtin_text_result("rtrim", "  a  ").unwrap(), "  a");
        assert_eq!(
            builtin_text_result("reverse", "abc中文").unwrap(),
            "文中cba"
        );
        assert_eq!(builtin_text_result("reverse", "").unwrap(), "");
        assert_eq!(
            builtin_text_result("escape", r#"<a href="x">&'</a>"#).unwrap(),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;&lt;/a&gt;"
        );
        assert_eq!(
            builtin_text_result("unescape", "&lt;a&gt;&amp;&#39;&quot;").unwrap(),
            "<a>&'\""
        );
        assert_eq!(
            builtin_text_result("unescape", "a & b &unknown;").unwrap(),
            "a & b &unknown;"
        );
        assert_eq!(builtin_text_result("copy", "anything").unwrap(), "");
        assert_eq!(
            builtin_text_result("camel_case", "hello world").unwrap(),
            "helloWorld"
        );
        let omml = builtin_text_result("latex_to_omml", r"$\frac{a}{b}$").unwrap();
        assert!(omml.starts_with("<m:oMath"), "{omml}");
        assert!(
            omml.contains("<m:f><m:num><m:r><m:t>a</m:t></m:r></m:num>"),
            "{omml}"
        );
        assert!(omml.ends_with("</m:oMath>"), "{omml}");
    }

    #[test]
    fn naming_converters_match_es_toolkit_style_examples() {
        assert_eq!(
            words("fred, barney, & pebbles"),
            vec!["fred", "barney", "pebbles"]
        );
        assert_eq!(words("fooBar"), vec!["foo", "Bar"]);
        assert_eq!(words("XMLHttpRequest"), vec!["XML", "Http", "Request"]);
        assert_eq!(words("foo_bar-baz"), vec!["foo", "bar", "baz"]);
        assert_eq!(words("walk1Meter"), vec!["walk", "1", "Meter"]);
        assert_eq!(words("你好 world"), vec!["你好", "world"]);
        assert!(words("  --  ").is_empty());

        assert_eq!(camel_case("Foo Bar"), "fooBar");
        assert_eq!(camel_case("--foo-bar--"), "fooBar");
        assert_eq!(camel_case("__FOO_BAR__"), "fooBar");
        assert_eq!(camel_case("XMLHttpRequest"), "xmlHttpRequest");
        assert_eq!(camel_case(""), "");
        assert_eq!(pascal_case("foo_bar baz"), "FooBarBaz");
        assert_eq!(snake_case("camelCase"), "camel_case");
        assert_eq!(kebab_case("XMLHttpRequest"), "xml-http-request");
        assert_eq!(constant_case("Foo bar"), "FOO_BAR");
        assert_eq!(lower_case("fooBar BAZ"), "foo bar baz");
        assert_eq!(upper_case("fooBar baz"), "FOO BAR BAZ");
        assert_eq!(start_case("fooBar baz"), "Foo Bar Baz");

        assert_eq!(deburr("déjà vu"), "deja vu");
        assert_eq!(deburr("Ærøskøbing Straße"), "Aeroskobing Strasse");
        assert_eq!(deburr("e\u{0301}"), "e");
        assert_eq!(deburr("中文"), "中文");
        for action in [
            "camel_case",
            "pascal_case",
            "lower_case",
            "start_case",
            "upper_case",
            "snake_case",
            "kebab_case",
            "constant_case",
            "words",
            "deburr",
        ] {
            assert!(
                builtin_text_result(action, "Hello World").is_some(),
                "{action}"
            );
        }
    }

    #[test]
    fn uri_component_encoding_matches_javascript_rules() {
        assert_eq!(encode_uri_component("a b"), "a%20b");
        assert_eq!(encode_uri_component("-_.!~*'()"), "-_.!~*'()");
        assert_eq!(encode_uri_component("a/b?c=d&e"), "a%2Fb%3Fc%3Dd%26e");
        assert_eq!(encode_uri_component("中文"), "%E4%B8%AD%E6%96%87");
        assert_eq!(encode_uri_component(""), "");
    }

    #[test]
    fn searcher_template_expands_selection_and_clipboard() {
        let urls = searcher_urls(
            "https://search.example/q?q={{selection}}&extra={{clipboard}}\r\n\r\n  ",
            " 你好 world ",
            "  clip ",
        );
        assert_eq!(
            urls,
            vec!["https://search.example/q?q=%E4%BD%A0%E5%A5%BD%20world&extra=clip".to_string()]
        );
        // Multiple non-empty lines are trimmed and preserved.
        assert_eq!(
            searcher_urls(
                "https://a/{{selection}}\n\n https://b/{{selection}} \r\n",
                "x y",
                ""
            ),
            vec!["https://a/x%20y", "https://b/x%20y"]
        );
        assert!(searcher_urls("https://a/\n  \n", "x", "").len() == 1);
    }

    #[test]
    fn action_plan_covers_copy_open_links_searcher_and_rejects_unsupported() {
        use crate::model::{ConfigFile, OutputMode, Searcher};

        let mut config = ConfigFile::default();
        config.searchers.push(Searcher {
            id: "go".into(),
            url: "https://go.example/?q={{selection}}".into(),
            browser: Some("msedge".into()),
            ..Default::default()
        });
        let rule = |action: &str| Rule {
            action: action.into(),
            ..Default::default()
        };

        assert_eq!(
            plan_rule_action(&rule("copy"), "hello", "", &config),
            Ok(ActionPlan::CopyToClipboard("hello".into()))
        );
        assert_eq!(
            plan_rule_action(
                &rule("open_urls"),
                "see https://a.com/1 and https://b.com/2",
                "",
                &config
            ),
            Ok(ActionPlan::OpenTargets {
                targets: vec!["https://a.com/1".into(), "https://b.com/2".into()],
                browser: None,
            })
        );
        assert_eq!(
            plan_rule_action(&rule("open_urls"), "no links", "", &config),
            Err(ActionPlanError::NothingToOpen)
        );
        assert_eq!(
            plan_rule_action(&rule("open_paths"), "C:\\Temp\\a.txt", "", &config),
            Ok(ActionPlan::OpenTargets {
                targets: vec!["C:\\Temp\\a.txt".into()],
                browser: None,
            })
        );
        assert_eq!(
            plan_rule_action(&rule("searcher-go"), "a b", "", &config),
            Ok(ActionPlan::OpenTargets {
                targets: vec!["https://go.example/?q=a%20b".into()],
                browser: Some("msedge".into()),
            })
        );
        assert_eq!(
            plan_rule_action(&rule("searcher-missing"), "a", "", &config),
            Err(ActionPlanError::SearcherNotFound("missing".into()))
        );
        assert_eq!(
            plan_rule_action(&rule("cut"), "a", "", &config),
            Err(ActionPlanError::UnsupportedAction("cut".into()))
        );
        assert_eq!(
            plan_rule_action(&rule("script-x"), "a", "", &config),
            Err(ActionPlanError::UnsupportedAction("script-x".into()))
        );

        let mut trim = rule("trim");
        trim.clipboard = Some(true);
        assert_eq!(
            plan_rule_action(&trim, "  hi  ", "", &config),
            Ok(ActionPlan::CopyToClipboard("hi".into()))
        );
        // With no output settings, text processors follow their own default
        // (direct replace over the selection).
        trim.clipboard = None;
        assert_eq!(
            plan_rule_action(&trim, "  hi  ", "", &config),
            Ok(ActionPlan::Replace("hi".into()))
        );
        // An explicit "off" suppresses output without an error.
        trim.clipboard = Some(false);
        assert_eq!(
            plan_rule_action(&trim, "  hi  ", "", &config),
            Ok(ActionPlan::NoOutput)
        );
        trim.output_mode = Some(OutputMode::Replace);
        trim.clipboard = None;
        assert_eq!(
            plan_rule_action(&trim, "  hi  ", "", &config),
            Ok(ActionPlan::Replace("hi".into()))
        );
        trim.output_mode = Some(OutputMode::Popup);
        assert_eq!(
            plan_rule_action(&trim, "  hi  ", "", &config),
            Ok(ActionPlan::Popup {
                text: "hi".into(),
                copy_on_popup: false,
            })
        );
        trim.clipboard = Some(true);
        assert_eq!(
            plan_rule_action(&trim, "  hi  ", "", &config),
            Ok(ActionPlan::Popup {
                text: "hi".into(),
                copy_on_popup: true,
            })
        );
        trim.output_mode = None;
        trim.clipboard = None;
        trim.preview = Some(true);
        assert_eq!(
            plan_rule_action(&trim, "  hi  ", "", &config),
            Err(ActionPlanError::PreviewNotSupported)
        );

        // latex_to_omml falls back to the result window when unconfigured.
        let latex = rule("latex_to_omml");
        match plan_rule_action(&latex, r"$\frac{a}{b}$", "", &config) {
            Ok(ActionPlan::Popup {
                text,
                copy_on_popup: false,
            }) => {
                assert!(text.starts_with("<m:oMath"), "{text}");
                assert!(text.ends_with("</m:oMath>"), "{text}");
            }
            other => panic!("unexpected plan: {other:?}"),
        }
        assert_eq!(ActionPlanError::NothingToOpen.code(), "nothing_to_open");
    }
}
