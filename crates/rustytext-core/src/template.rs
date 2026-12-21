// SPDX-License-Identifier: GPL-3.0-or-later
// Portions originate from TextGO (Xylitol and contributors).
// Adapted for RustyText in December 2026. See the repository's NOTICE.md.

//! Prompt and search URL template expansion (commit 91d940e, `executor.ts`).
//!
//! Contract from the handover document §4.3:
//! - AI prompt templates insert raw text.
//! - Search URL templates trim and URL-encode `selection` / `clipboard`,
//!   then split on newlines into multiple addresses.
//! - Substituted user text is never scanned again for template markers.
//!   The original TypeScript performed sequential `String.replace` calls, which
//!   could expand a marker that came from the selected text; the single-pass
//!   scanner here is the documented boundary fix.

use crate::js::js_trim;
use crate::matcher::natural_prompt_value;
use crate::model::{Entry, TranslationPrompt};

fn push_encoded(out: &mut String, s: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &byte in s.as_bytes() {
        let ch = byte as char;
        let unreserved = ch.is_ascii_alphanumeric()
            || matches!(ch, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')');
        if unreserved {
            out.push(ch);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
}

/// JavaScript `encodeURIComponent` for valid UTF-8 input.
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_encoded(&mut out, s);
    out
}

fn substitute(template: &str, resolve: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            let name = &after[..end];
            let replacement = resolve(name);
            match replacement {
                Some(value) => {
                    out.push_str(&value);
                    rest = &after[end + 2..];
                }
                None => {
                    // Unknown marker: keep it verbatim and continue after `{{`.
                    out.push_str("{{");
                    rest = after;
                }
            }
        } else {
            out.push_str("{{");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Render an AI prompt template.
///
/// Order and supported variables follow `renderPrompt` in `src/lib/executor.ts`:
/// `{{clipboard}}`, `{{selection}}`, `{{datetime}}`, `{{sourceLanguage}}`,
/// `{{targetLanguage}}`. Values are inserted raw and never re-expanded.
pub fn render_prompt(
    template: &str,
    entry: &Entry,
    source_language: &str,
    target_language: &str,
) -> String {
    substitute(template, |name| match name {
        "clipboard" => Some(entry.clipboard.clone()),
        "selection" => Some(entry.selection.clone()),
        "datetime" => Some(entry.datetime.clone()),
        "sourceLanguage" => Some(source_language.to_string()),
        "targetLanguage" => Some(target_language.to_string()),
        _ => None,
    })
}

fn split_lines(s: &str) -> Vec<&str> {
    s.split(['\n', '\r'])
        .map(js_trim)
        .filter(|line| !line.is_empty())
        .collect()
}

/// Expand a search URL template into one or more addresses.
///
/// Mirrors `searcherExecutor`: trim `selection` and `clipboard`, URL-encode them,
/// substitute `{{selection}}` / `{{clipboard}}`, then split on `\r\n`, `\r` or `\n`,
/// trim each URL and drop empty lines.
pub fn expand_searcher_urls(template: &str, selection: &str, clipboard: &str) -> Vec<String> {
    let selection_encoded = encode_uri_component(js_trim(selection));
    let clipboard_encoded = encode_uri_component(js_trim(clipboard));
    let rendered = substitute(template, |name| match name {
        "selection" => Some(selection_encoded.clone()),
        "clipboard" => Some(clipboard_encoded.clone()),
        _ => None,
    });
    split_lines(&rendered)
        .into_iter()
        .map(|s| s.to_string())
        .collect()
}

/// Render translation prompt templates after language detection.
///
/// `detected_language` is the Lingua result (used only when `source_language`
/// is empty). Blank selection yields empty prompts without language detection.
pub fn render_translation_prompt(
    entry: &Entry,
    translation: &TranslationPrompt,
    source_language: &str,
    detected_language: Option<&str>,
) -> (String, String) {
    if js_trim(&entry.selection).is_empty() {
        return (String::new(), String::new());
    }
    let source_code = if !source_language.is_empty() {
        source_language
    } else {
        detected_language.unwrap_or("")
    };
    let source_value =
        natural_prompt_value(source_code).unwrap_or("Unknown (infer from source text)");
    let target_value = natural_prompt_value(&translation.target_language).unwrap_or("");
    let result = render_prompt(&translation.prompt, entry, source_value, target_value);
    let system_prompt = render_prompt(
        translation.system_prompt.as_deref().unwrap_or(""),
        entry,
        source_value,
        target_value,
    );
    (result, system_prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(selection: &str, clipboard: &str) -> Entry {
        Entry {
            selection: selection.into(),
            clipboard: clipboard.into(),
            datetime: "2026-12-18T10:00:00.000Z".into(),
            ..Default::default()
        }
    }

    #[test]
    fn prompt_renders_all_supported_variables() {
        let e = entry("hello world", "clip");
        let template = "S={{selection}}|C={{clipboard}}|D={{datetime}}|F={{sourceLanguage}}|T={{targetLanguage}}";
        assert_eq!(
            render_prompt(template, &e, "English (en)", "Chinese (zh)"),
            "S=hello world|C=clip|D=2026-12-18T10:00:00.000Z|F=English (en)|T=Chinese (zh)"
        );
    }

    #[test]
    fn prompt_preserves_unknown_markers_and_unclosed_braces() {
        let e = entry("x", "y");
        assert_eq!(
            render_prompt("{{unknown}} {{selection}} {{oops", &e, "", ""),
            "{{unknown}} x {{oops"
        );
        assert_eq!(render_prompt("plain text", &e, "", ""), "plain text");
        assert_eq!(render_prompt("", &e, "", ""), "");
    }

    #[test]
    fn prompt_does_not_re_expand_values_from_user_text() {
        let e = entry("{{datetime}} {{clipboard}}", "{{selection}}");
        assert_eq!(
            render_prompt("A={{selection}} B={{clipboard}} C={{datetime}}", &e, "", ""),
            "A={{datetime}} {{clipboard}} B={{selection}} C=2026-12-18T10:00:00.000Z"
        );
    }

    #[test]
    fn prompt_repeated_placeholders_and_unicode() {
        let e = entry("中文🙂", "剪辑");
        assert_eq!(
            render_prompt("{{selection}}-{{selection}}/{{clipboard}}", &e, "", ""),
            "中文🙂-中文🙂/剪辑"
        );
    }

    #[test]
    fn encode_uri_component_matches_js() {
        assert_eq!(
            encode_uri_component("abcXYZ019-_.!~*'()"),
            "abcXYZ019-_.!~*'()"
        );
        assert_eq!(
            encode_uri_component("a b&c=d?e#f/g+h"),
            "a%20b%26c%3Dd%3Fe%23f%2Fg%2Bh"
        );
        assert_eq!(encode_uri_component("中文"), "%E4%B8%AD%E6%96%87");
        assert_eq!(encode_uri_component("🙂"), "%F0%9F%99%82");
        assert_eq!(encode_uri_component("100%"), "100%25");
        assert_eq!(encode_uri_component(""), "");
    }

    #[test]
    fn searcher_trims_encodes_and_splits_multiple_urls() {
        let urls = expand_searcher_urls(
            " https://a.example/s?q={{selection}}&c={{clipboard}}\r\n\r\nhttps://b.example/{{selection}} \n",
            "  a b&c  ",
            "  clip/1  ",
        );
        assert_eq!(
            urls,
            vec![
                "https://a.example/s?q=a%20b%26c&c=clip%2F1",
                "https://b.example/a%20b%26c"
            ]
        );
    }

    #[test]
    fn searcher_empty_template_selection_and_clipboard() {
        assert!(expand_searcher_urls("", "a", "b").is_empty());
        assert!(expand_searcher_urls("  \n \r\n ", "a", "b").is_empty());
        assert_eq!(
            expand_searcher_urls("https://s/?q={{selection}}&c={{clipboard}}", "   ", ""),
            vec!["https://s/?q=&c="]
        );
    }

    #[test]
    fn searcher_keeps_unknown_markers_and_unicode() {
        assert_eq!(
            expand_searcher_urls("https://s/?q={{selection}}&x={{other}}", "中文", ""),
            vec!["https://s/?q=%E4%B8%AD%E6%96%87&x={{other}}"]
        );
    }

    #[test]
    fn translation_blank_selection_returns_empty_prompts() {
        let e = entry(" \t\n ", "c");
        let t = TranslationPrompt {
            prompt: "{{selection}}".into(),
            system_prompt: Some("{{targetLanguage}}".into()),
            target_language: "zh".into(),
        };
        assert_eq!(
            render_translation_prompt(&e, &t, "", Some("en")),
            (String::new(), String::new())
        );
    }

    #[test]
    fn translation_uses_explicit_then_detected_then_unknown_source() {
        let e = entry("hello", "");
        let t = TranslationPrompt {
            prompt: "{{sourceLanguage}}->{{targetLanguage}}: {{selection}}".into(),
            system_prompt: Some("sys {{sourceLanguage}}".into()),
            target_language: "zh".into(),
        };
        let (p, s) = render_translation_prompt(&e, &t, "", Some("en"));
        assert_eq!(p, "English (en)->Chinese (zh): hello");
        assert_eq!(s, "sys English (en)");

        let (p, _) = render_translation_prompt(&e, &t, "ja", Some("en"));
        assert_eq!(p, "Japanese (ja)->Chinese (zh): hello");

        let (p, _) = render_translation_prompt(&e, &t, "", None);
        assert_eq!(p, "Unknown (infer from source text)->Chinese (zh): hello");
    }

    #[test]
    fn translation_unknown_target_language_becomes_empty() {
        let e = entry("hello", "");
        let t = TranslationPrompt {
            prompt: "[{{targetLanguage}}]{{selection}}".into(),
            system_prompt: None,
            target_language: "xx".into(),
        };
        assert_eq!(
            render_translation_prompt(&e, &t, "en", None),
            ("[]hello".into(), String::new())
        );
    }
}
