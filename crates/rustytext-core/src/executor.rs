// SPDX-License-Identifier: GPL-3.0-or-later
// Portions originate from TextGO (Xylitol and contributors).
// Adapted for RustyText in December 2026. See the repository's NOTICE.md.

//! Action output policy, built-in result helpers, history and request guard
//! (commit 91d940e, `src/lib/executor.ts`).

use crate::model::{AppJump, Entry, Rule};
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
        _ if action.starts_with(crate::constants::APP_MARK) => OutputDecision::Popup {
            copy_on_popup: true,
        },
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

/// Expands application arguments once. Replacement text is never scanned
/// again, so user text containing a template token stays literal.
pub fn plan_app_jump(app: &AppJump, selection: &str, clipboard: &str) -> (String, bool) {
    let template = app.args_template.as_str();
    if template.is_empty() {
        return (String::new(), false);
    }
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    let mut used_clipboard = false;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let token_start = &rest[start..];
        let Some(end) = token_start.find("}}") else {
            output.push_str(token_start);
            rest = "";
            break;
        };
        let token = &token_start[..end + 2];
        match token {
            "{{selection}}" => output.push_str(selection),
            "{{clipboard}}" => {
                output.push_str(clipboard);
                used_clipboard = true;
            }
            _ => output.push_str(token),
        }
        rest = &token_start[end + 2..];
    }
    output.push_str(rest);
    (output, used_clipboard)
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

/// Resolve the script's default when the rule follows the action.
pub fn decide_script_output(
    rule: &Rule,
    script: &crate::model::Script,
    result: &str,
) -> OutputDecision {
    decide_output_with_default(rule, script.output_mode, script.clipboard, result)
}

/// Use the action's output settings when the rule leaves both fields unset.
/// 维护标记：改动此默认解析逻辑时，请同步 `settings_model.rs` 的
/// `action_default_hint`（规则按钮「跟随动作（…）」提示文案）。
pub fn decide_output_with_default(
    rule: &Rule,
    output_mode: Option<crate::model::OutputMode>,
    clipboard: Option<bool>,
    result: &str,
) -> OutputDecision {
    if rule.output_mode.is_none()
        && rule.clipboard.is_none()
        && (output_mode.is_some() || clipboard.is_some())
    {
        let mut effective = rule.clone();
        effective.output_mode = output_mode;
        effective.clipboard = clipboard;
        decide_output(&effective, result)
    } else {
        decide_output(rule, result)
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

/// Returns the decoded character and consumed byte length when `tail` starts
/// with one of the entities handled by the reference `unescape`.
fn match_html_entity(tail: &str) -> Option<(char, usize)> {
    for (entity, ch) in [
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&quot;", '"'),
    ] {
        if tail.starts_with(entity) {
            return Some((ch, entity.len()));
        }
    }
    let after_hash = tail.strip_prefix("&#")?;
    let zeros = after_hash.bytes().take_while(|&b| b == b'0').count();
    if after_hash[zeros..].starts_with("39;") {
        // `&#` + zeros + `39;`
        Some(('\'', 2 + zeros + 3))
    } else {
        None
    }
}

/// `es-toolkit` `unescape`: reverse of `escape`.
///
/// Mirrors the reference regex `&(?:amp|lt|gt|quot|#(0+)?39);`, so zero-padded
/// apostrophe entities such as `&#039;` are decoded too.
pub fn unescape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if let Some((ch, len)) = match_html_entity(tail) {
            out.push(ch);
            rest = &tail[len..];
        } else {
            // Keep the raw character after `&`; retry from there so later
            // entities in the same text are still decoded.
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

fn words_regex() -> &'static fancy_regex::Regex {
    static RE: OnceLock<fancy_regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        fancy_regex::Regex::new(
            r"\p{Lu}?\p{Ll}+|[0-9]+|\p{Lu}+(?!\p{Ll})|\p{Emoji_Presentation}|\p{Extended_Pictographic}|\p{L}+",
        )
        .expect("valid words regex")
    })
}

/// Word tokenizer identical to `es-toolkit/string` `words`
/// (`CASE_SPLIT_PATTERN`): cased runs (`XMLHttp` -> `XML`, `Http`),
/// ASCII digits, letters of any script, and emoji are kept as words; all
/// other characters act as separators. Used by the naming converters so they
/// match the original TextGO output, including emoji and mixed-script text.
pub fn words(text: &str) -> Vec<String> {
    words_regex()
        .find_iter(text)
        .filter_map(Result::ok)
        .map(|m| m.as_str().to_string())
        .collect()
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
        .map(|w| capitalize_lower(w))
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

/// Deburring outputs for every Latin letter the reference touches (Latin-1
/// Supplement, Latin Extended-A/B, Latin Extended Additional, Kelvin and
/// Angstrom signs), generated from `es-toolkit`'s NFD-based `deburrChar`.
/// Sorted by code point for binary search.
#[rustfmt::skip]
const DEBURR_TABLE: &[(u32, &str)] = &[
    (0x00C0, "A"), (0x00C1, "A"), (0x00C2, "A"), (0x00C3, "A"), (0x00C4, "A"), (0x00C5, "A"),
    (0x00C6, "Ae"), (0x00C7, "C"), (0x00C8, "E"), (0x00C9, "E"), (0x00CA, "E"), (0x00CB, "E"),
    (0x00CC, "I"), (0x00CD, "I"), (0x00CE, "I"), (0x00CF, "I"), (0x00D0, "D"), (0x00D1, "N"),
    (0x00D2, "O"), (0x00D3, "O"), (0x00D4, "O"), (0x00D5, "O"), (0x00D6, "O"), (0x00D8, "O"),
    (0x00D9, "U"), (0x00DA, "U"), (0x00DB, "U"), (0x00DC, "U"), (0x00DD, "Y"), (0x00DE, "Th"),
    (0x00DF, "ss"), (0x00E0, "a"), (0x00E1, "a"), (0x00E2, "a"), (0x00E3, "a"), (0x00E4, "a"),
    (0x00E5, "a"), (0x00E6, "ae"), (0x00E7, "c"), (0x00E8, "e"), (0x00E9, "e"), (0x00EA, "e"),
    (0x00EB, "e"), (0x00EC, "i"), (0x00ED, "i"), (0x00EE, "i"), (0x00EF, "i"), (0x00F0, "d"),
    (0x00F1, "n"), (0x00F2, "o"), (0x00F3, "o"), (0x00F4, "o"), (0x00F5, "o"), (0x00F6, "o"),
    (0x00F8, "o"), (0x00F9, "u"), (0x00FA, "u"), (0x00FB, "u"), (0x00FC, "u"), (0x00FD, "y"),
    (0x00FE, "th"), (0x00FF, "y"), (0x0100, "A"), (0x0101, "a"), (0x0102, "A"), (0x0103, "a"),
    (0x0104, "A"), (0x0105, "a"), (0x0106, "C"), (0x0107, "c"), (0x0108, "C"), (0x0109, "c"),
    (0x010A, "C"), (0x010B, "c"), (0x010C, "C"), (0x010D, "c"), (0x010E, "D"), (0x010F, "d"),
    (0x0110, "D"), (0x0111, "d"), (0x0112, "E"), (0x0113, "e"), (0x0114, "E"), (0x0115, "e"),
    (0x0116, "E"), (0x0117, "e"), (0x0118, "E"), (0x0119, "e"), (0x011A, "E"), (0x011B, "e"),
    (0x011C, "G"), (0x011D, "g"), (0x011E, "G"), (0x011F, "g"), (0x0120, "G"), (0x0121, "g"),
    (0x0122, "G"), (0x0123, "g"), (0x0124, "H"), (0x0125, "h"), (0x0126, "H"), (0x0127, "h"),
    (0x0128, "I"), (0x0129, "i"), (0x012A, "I"), (0x012B, "i"), (0x012C, "I"), (0x012D, "i"),
    (0x012E, "I"), (0x012F, "i"), (0x0130, "I"), (0x0131, "i"), (0x0132, "IJ"), (0x0133, "ij"),
    (0x0134, "J"), (0x0135, "j"), (0x0136, "K"), (0x0137, "k"), (0x0138, "k"), (0x0139, "L"),
    (0x013A, "l"), (0x013B, "L"), (0x013C, "l"), (0x013D, "L"), (0x013E, "l"), (0x013F, "L"),
    (0x0140, "l"), (0x0141, "L"), (0x0142, "l"), (0x0143, "N"), (0x0144, "n"), (0x0145, "N"),
    (0x0146, "n"), (0x0147, "N"), (0x0148, "n"), (0x0149, "'n"), (0x014A, "N"), (0x014B, "n"),
    (0x014C, "O"), (0x014D, "o"), (0x014E, "O"), (0x014F, "o"), (0x0150, "O"), (0x0151, "o"),
    (0x0152, "Oe"), (0x0153, "oe"), (0x0154, "R"), (0x0155, "r"), (0x0156, "R"), (0x0157, "r"),
    (0x0158, "R"), (0x0159, "r"), (0x015A, "S"), (0x015B, "s"), (0x015C, "S"), (0x015D, "s"),
    (0x015E, "S"), (0x015F, "s"), (0x0160, "S"), (0x0161, "s"), (0x0162, "T"), (0x0163, "t"),
    (0x0164, "T"), (0x0165, "t"), (0x0166, "T"), (0x0167, "t"), (0x0168, "U"), (0x0169, "u"),
    (0x016A, "U"), (0x016B, "u"), (0x016C, "U"), (0x016D, "u"), (0x016E, "U"), (0x016F, "u"),
    (0x0170, "U"), (0x0171, "u"), (0x0172, "U"), (0x0173, "u"), (0x0174, "W"), (0x0175, "w"),
    (0x0176, "Y"), (0x0177, "y"), (0x0178, "Y"), (0x0179, "Z"), (0x017A, "z"), (0x017B, "Z"),
    (0x017C, "z"), (0x017D, "Z"), (0x017E, "z"), (0x017F, "s"), (0x01A0, "O"), (0x01A1, "o"),
    (0x01AF, "U"), (0x01B0, "u"), (0x01CD, "A"), (0x01CE, "a"), (0x01CF, "I"), (0x01D0, "i"),
    (0x01D1, "O"), (0x01D2, "o"), (0x01D3, "U"), (0x01D4, "u"), (0x01D5, "U"), (0x01D6, "u"),
    (0x01D7, "U"), (0x01D8, "u"), (0x01D9, "U"), (0x01DA, "u"), (0x01DB, "U"), (0x01DC, "u"),
    (0x01DE, "A"), (0x01DF, "a"), (0x01E0, "A"), (0x01E1, "a"), (0x01E2, "Ae"), (0x01E3, "ae"),
    (0x01E6, "G"), (0x01E7, "g"), (0x01E8, "K"), (0x01E9, "k"), (0x01EA, "O"), (0x01EB, "o"),
    (0x01EC, "O"), (0x01ED, "o"), (0x01EE, "Ʒ"), (0x01EF, "ʒ"), (0x01F0, "j"), (0x01F4, "G"),
    (0x01F5, "g"), (0x01F8, "N"), (0x01F9, "n"), (0x01FA, "A"), (0x01FB, "a"), (0x01FC, "Ae"),
    (0x01FD, "ae"), (0x01FE, "O"), (0x01FF, "o"), (0x0200, "A"), (0x0201, "a"), (0x0202, "A"),
    (0x0203, "a"), (0x0204, "E"), (0x0205, "e"), (0x0206, "E"), (0x0207, "e"), (0x0208, "I"),
    (0x0209, "i"), (0x020A, "I"), (0x020B, "i"), (0x020C, "O"), (0x020D, "o"), (0x020E, "O"),
    (0x020F, "o"), (0x0210, "R"), (0x0211, "r"), (0x0212, "R"), (0x0213, "r"), (0x0214, "U"),
    (0x0215, "u"), (0x0216, "U"), (0x0217, "u"), (0x0218, "S"), (0x0219, "s"), (0x021A, "T"),
    (0x021B, "t"), (0x021E, "H"), (0x021F, "h"), (0x0226, "A"), (0x0227, "a"), (0x0228, "E"),
    (0x0229, "e"), (0x022A, "O"), (0x022B, "o"), (0x022C, "O"), (0x022D, "o"), (0x022E, "O"),
    (0x022F, "o"), (0x0230, "O"), (0x0231, "o"), (0x0232, "Y"), (0x0233, "y"), (0x1E00, "A"),
    (0x1E01, "a"), (0x1E02, "B"), (0x1E03, "b"), (0x1E04, "B"), (0x1E05, "b"), (0x1E06, "B"),
    (0x1E07, "b"), (0x1E08, "C"), (0x1E09, "c"), (0x1E0A, "D"), (0x1E0B, "d"), (0x1E0C, "D"),
    (0x1E0D, "d"), (0x1E0E, "D"), (0x1E0F, "d"), (0x1E10, "D"), (0x1E11, "d"), (0x1E12, "D"),
    (0x1E13, "d"), (0x1E14, "E"), (0x1E15, "e"), (0x1E16, "E"), (0x1E17, "e"), (0x1E18, "E"),
    (0x1E19, "e"), (0x1E1A, "E"), (0x1E1B, "e"), (0x1E1C, "E"), (0x1E1D, "e"), (0x1E1E, "F"),
    (0x1E1F, "f"), (0x1E20, "G"), (0x1E21, "g"), (0x1E22, "H"), (0x1E23, "h"), (0x1E24, "H"),
    (0x1E25, "h"), (0x1E26, "H"), (0x1E27, "h"), (0x1E28, "H"), (0x1E29, "h"), (0x1E2A, "H"),
    (0x1E2B, "h"), (0x1E2C, "I"), (0x1E2D, "i"), (0x1E2E, "I"), (0x1E2F, "i"), (0x1E30, "K"),
    (0x1E31, "k"), (0x1E32, "K"), (0x1E33, "k"), (0x1E34, "K"), (0x1E35, "k"), (0x1E36, "L"),
    (0x1E37, "l"), (0x1E38, "L"), (0x1E39, "l"), (0x1E3A, "L"), (0x1E3B, "l"), (0x1E3C, "L"),
    (0x1E3D, "l"), (0x1E3E, "M"), (0x1E3F, "m"), (0x1E40, "M"), (0x1E41, "m"), (0x1E42, "M"),
    (0x1E43, "m"), (0x1E44, "N"), (0x1E45, "n"), (0x1E46, "N"), (0x1E47, "n"), (0x1E48, "N"),
    (0x1E49, "n"), (0x1E4A, "N"), (0x1E4B, "n"), (0x1E4C, "O"), (0x1E4D, "o"), (0x1E4E, "O"),
    (0x1E4F, "o"), (0x1E50, "O"), (0x1E51, "o"), (0x1E52, "O"), (0x1E53, "o"), (0x1E54, "P"),
    (0x1E55, "p"), (0x1E56, "P"), (0x1E57, "p"), (0x1E58, "R"), (0x1E59, "r"), (0x1E5A, "R"),
    (0x1E5B, "r"), (0x1E5C, "R"), (0x1E5D, "r"), (0x1E5E, "R"), (0x1E5F, "r"), (0x1E60, "S"),
    (0x1E61, "s"), (0x1E62, "S"), (0x1E63, "s"), (0x1E64, "S"), (0x1E65, "s"), (0x1E66, "S"),
    (0x1E67, "s"), (0x1E68, "S"), (0x1E69, "s"), (0x1E6A, "T"), (0x1E6B, "t"), (0x1E6C, "T"),
    (0x1E6D, "t"), (0x1E6E, "T"), (0x1E6F, "t"), (0x1E70, "T"), (0x1E71, "t"), (0x1E72, "U"),
    (0x1E73, "u"), (0x1E74, "U"), (0x1E75, "u"), (0x1E76, "U"), (0x1E77, "u"), (0x1E78, "U"),
    (0x1E79, "u"), (0x1E7A, "U"), (0x1E7B, "u"), (0x1E7C, "V"), (0x1E7D, "v"), (0x1E7E, "V"),
    (0x1E7F, "v"), (0x1E80, "W"), (0x1E81, "w"), (0x1E82, "W"), (0x1E83, "w"), (0x1E84, "W"),
    (0x1E85, "w"), (0x1E86, "W"), (0x1E87, "w"), (0x1E88, "W"), (0x1E89, "w"), (0x1E8A, "X"),
    (0x1E8B, "x"), (0x1E8C, "X"), (0x1E8D, "x"), (0x1E8E, "Y"), (0x1E8F, "y"), (0x1E90, "Z"),
    (0x1E91, "z"), (0x1E92, "Z"), (0x1E93, "z"), (0x1E94, "Z"), (0x1E95, "z"), (0x1E96, "h"),
    (0x1E97, "t"), (0x1E98, "w"), (0x1E99, "y"), (0x1E9B, "s"), (0x1EA0, "A"), (0x1EA1, "a"),
    (0x1EA2, "A"), (0x1EA3, "a"), (0x1EA4, "A"), (0x1EA5, "a"), (0x1EA6, "A"), (0x1EA7, "a"),
    (0x1EA8, "A"), (0x1EA9, "a"), (0x1EAA, "A"), (0x1EAB, "a"), (0x1EAC, "A"), (0x1EAD, "a"),
    (0x1EAE, "A"), (0x1EAF, "a"), (0x1EB0, "A"), (0x1EB1, "a"), (0x1EB2, "A"), (0x1EB3, "a"),
    (0x1EB4, "A"), (0x1EB5, "a"), (0x1EB6, "A"), (0x1EB7, "a"), (0x1EB8, "E"), (0x1EB9, "e"),
    (0x1EBA, "E"), (0x1EBB, "e"), (0x1EBC, "E"), (0x1EBD, "e"), (0x1EBE, "E"), (0x1EBF, "e"),
    (0x1EC0, "E"), (0x1EC1, "e"), (0x1EC2, "E"), (0x1EC3, "e"), (0x1EC4, "E"), (0x1EC5, "e"),
    (0x1EC6, "E"), (0x1EC7, "e"), (0x1EC8, "I"), (0x1EC9, "i"), (0x1ECA, "I"), (0x1ECB, "i"),
    (0x1ECC, "O"), (0x1ECD, "o"), (0x1ECE, "O"), (0x1ECF, "o"), (0x1ED0, "O"), (0x1ED1, "o"),
    (0x1ED2, "O"), (0x1ED3, "o"), (0x1ED4, "O"), (0x1ED5, "o"), (0x1ED6, "O"), (0x1ED7, "o"),
    (0x1ED8, "O"), (0x1ED9, "o"), (0x1EDA, "O"), (0x1EDB, "o"), (0x1EDC, "O"), (0x1EDD, "o"),
    (0x1EDE, "O"), (0x1EDF, "o"), (0x1EE0, "O"), (0x1EE1, "o"), (0x1EE2, "O"), (0x1EE3, "o"),
    (0x1EE4, "U"), (0x1EE5, "u"), (0x1EE6, "U"), (0x1EE7, "u"), (0x1EE8, "U"), (0x1EE9, "u"),
    (0x1EEA, "U"), (0x1EEB, "u"), (0x1EEC, "U"), (0x1EED, "u"), (0x1EEE, "U"), (0x1EEF, "u"),
    (0x1EF0, "U"), (0x1EF1, "u"), (0x1EF2, "Y"), (0x1EF3, "y"), (0x1EF4, "Y"), (0x1EF5, "y"),
    (0x1EF6, "Y"), (0x1EF7, "y"), (0x1EF8, "Y"), (0x1EF9, "y"), (0x212A, "K"), (0x212B, "A"),
];

fn is_combining_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

fn deburr_char(c: char) -> Option<&'static str> {
    if is_combining_mark(c) {
        return Some("");
    }
    DEBURR_TABLE
        .binary_search_by_key(&(c as u32), |&(code, _)| code)
        .ok()
        .map(|index| DEBURR_TABLE[index].1)
}

/// Removes Latin diacritics and combining marks, matching `es-toolkit`
/// `deburr`: Latin-1 Supplement, Latin Extended-A/B, Latin Extended
/// Additional, Kelvin/Angstrom signs, and the three combining-mark blocks are
/// converted; other scripts are preserved.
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
    fn script_default_output_applies_only_when_rule_follows_action() {
        use crate::model::{OutputMode, Script};
        let script = Script {
            id: "stats".into(),
            output_mode: Some(OutputMode::Popup),
            ..Default::default()
        };
        let rule = Rule {
            action: "script-stats".into(),
            ..Default::default()
        };
        assert_eq!(
            decide_script_output(&rule, &script, "r"),
            OutputDecision::Popup {
                copy_on_popup: false
            }
        );

        let copy_popup = Script {
            clipboard: Some(true),
            ..script.clone()
        };
        assert_eq!(
            decide_script_output(&rule, &copy_popup, "r"),
            OutputDecision::Popup {
                copy_on_popup: true
            }
        );

        // Rule-level explicit settings override the script default.
        let rule_replace = Rule {
            output_mode: Some(OutputMode::Replace),
            ..rule.clone()
        };
        assert_eq!(
            decide_script_output(&rule_replace, &script, "r"),
            OutputDecision::Replace {
                text: "r".into(),
                clipboard: false
            }
        );
        let rule_copy = Rule {
            clipboard: Some(true),
            ..rule.clone()
        };
        assert_eq!(
            decide_script_output(&rule_copy, &script, "r"),
            OutputDecision::Copy { text: "r".into() }
        );

        // Silent and explicit Copy defaults on the script itself.
        let silent = Script {
            output_mode: None,
            clipboard: Some(false),
            ..script.clone()
        };
        assert_eq!(decide_script_output(&rule, &silent, "r"), OutputDecision::None);

        // Preview still takes precedence.
        let preview = Rule {
            preview: Some(true),
            ..rule.clone()
        };
        assert_eq!(
            decide_script_output(&preview, &script, "r"),
            OutputDecision::Preview("r".into())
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
            builtin_text_result("unescape", "&lt;a&gt;&amp;&#39;&quot;&#039;").unwrap(),
            "<a>&'\"'"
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
        // es-toolkit keeps emoji as words, treats only ASCII digits as runs,
        // and lets `\p{L}+` absorb adjacent uncased/cased letters alike.
        assert_eq!(
            words("camelCaseHTTPRequest🚀"),
            vec!["camel", "Case", "HTTP", "Request", "🚀"]
        );
        assert_eq!(words("Keep unicode 😅"), vec!["Keep", "unicode", "😅"]);
        assert_eq!(words("你好world"), vec!["你好world"]);
        assert_eq!(words("foo²bar"), vec!["foo", "bar"]);
        assert_eq!(words("ǅungla"), vec!["ǅungla"]);

        assert_eq!(camel_case("Foo Bar"), "fooBar");
        assert_eq!(camel_case("--foo-bar--"), "fooBar");
        assert_eq!(camel_case("__FOO_BAR__"), "fooBar");
        assert_eq!(camel_case("XMLHttpRequest"), "xmlHttpRequest");
        assert_eq!(camel_case("Keep unicode 😅"), "keepUnicode😅");
        assert_eq!(camel_case(""), "");
        assert_eq!(pascal_case("foo_bar baz"), "FooBarBaz");
        assert_eq!(snake_case("camelCase"), "camel_case");
        assert_eq!(kebab_case("XMLHttpRequest"), "xml-http-request");
        assert_eq!(constant_case("Foo bar"), "FOO_BAR");
        assert_eq!(lower_case("fooBar BAZ"), "foo bar baz");
        assert_eq!(upper_case("fooBar baz"), "FOO BAR BAZ");
        // startCase lowercases the remainder of every word.
        assert_eq!(start_case("fooBar baz"), "Foo Bar Baz");
        assert_eq!(start_case("HELLO WORLD"), "Hello World");

        assert_eq!(deburr("déjà vu"), "deja vu");
        assert_eq!(deburr("Ærøskøbing Straße"), "Aeroskobing Strasse");
        assert_eq!(deburr("e\u{0301}"), "e");
        assert_eq!(deburr("Tiếng Việt"), "Tieng Viet");
        assert_eq!(deburr("Ĳsselmeer ŉ ŋ"), "IJsselmeer 'n n");
        assert_eq!(deburr("a\u{20D0}b\u{FE20}c"), "abc");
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
