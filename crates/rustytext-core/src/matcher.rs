// SPDX-License-Identifier: GPL-3.0-or-later
// Portions originate from TextGO (Xylitol and contributors).
// Adapted for RustyText in December 2026. See the repository's NOTICE.md.

//! Rule matching ported from `src/lib/matcher.ts` (commit 91d940e).
//!
//! Matching order is preserved: rules are visited in order, a rule is skipped
//! when its action already matched (match-all mode), and each rule runs the
//! matcher chain skip -> builtin -> natural -> programming -> regexp -> model -> predicate.
//!
//! Compatibility notes:
//! - Labels are stable identifiers rather than localized UI strings.
//! - Custom regular expressions run through `fancy-regex`; the JS `y` flag is
//!   emulated by anchoring the first match at offset 0. Other JS-only regex
//!   semantics remain a best-effort mapping and need a case-by-case review.

use crate::constants::{MODEL_MARK, PREDICATE_MARK, REGEXP_MARK};
use crate::model::{ConfigFile, PredicateData, Rule};
use fancy_regex::Regex;
use std::cell::RefCell;
use std::sync::OnceLock;

pub const MIN_CONFIDENCE: f64 = 0.2;
pub const INITIAL_THRESHOLD: f64 = 0.5;
pub const RELATIVE_THRESHOLD: f64 = 0.15;

#[derive(Clone, Debug, PartialEq)]
pub struct ProgrammingLanguageResult {
    pub language_id: String,
    pub confidence: f64,
}

/// External inputs for matchers that the original computed through WebView-only
/// facilities (Lingua, guesslang, custom classifier, predicate JS).
pub trait MatcherSupport {
    fn natural_language(&self, text: &str) -> Option<String>;
    fn programming_languages(&self, text: &str) -> Vec<ProgrammingLanguageResult>;
    /// Positive-class probability, or `None` when the model is unavailable.
    fn model_confidence(&self, model_id: &str, text: &str) -> Option<f64>;
    /// Result of the user predicate script, or `None` when it could not run.
    fn predicate_matches(&self, predicate_id: &str, data: &PredicateData) -> Option<bool>;
    fn extension_matches(&self, _key: &str, _text: &str) -> bool {
        false
    }
    fn extension_action_name(&self, _key: &str) -> Option<String> {
        None
    }
}

/// Deterministic support implementation for tests and offline mode.
#[derive(Clone, Debug, Default)]
pub struct StaticSupport {
    pub natural_language: Option<String>,
    pub programming_languages: Vec<ProgrammingLanguageResult>,
    pub model_confidences: std::collections::BTreeMap<String, Option<f64>>,
    pub predicates: std::collections::BTreeMap<String, bool>,
}

impl MatcherSupport for StaticSupport {
    fn natural_language(&self, _text: &str) -> Option<String> {
        self.natural_language.clone()
    }

    fn programming_languages(&self, _text: &str) -> Vec<ProgrammingLanguageResult> {
        self.programming_languages.clone()
    }

    fn model_confidence(&self, model_id: &str, _text: &str) -> Option<f64> {
        self.model_confidences.get(model_id).copied().flatten()
    }

    fn predicate_matches(&self, predicate_id: &str, _data: &PredicateData) -> Option<bool> {
        self.predicates.get(predicate_id).copied()
    }
}

pub struct BuiltinCase {
    pub value: &'static str,
    pub pattern: &'static str,
    pub case_insensitive: bool,
}

/// `GENERAL_CASES` followed by `TEXT_CASES`, with labels equal to their stable IDs.
pub const BUILTIN_CASES: &[BuiltinCase] = &[
    BuiltinCase {
        value: "url",
        pattern: r"^https?://(?:www\.)?[-a-zA-Z0-9@:%._+~#=]{1,256}\.[a-zA-Z0-9()]{1,6}\b[-a-zA-Z0-9()@:%_+.~#?&/=]*$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "path",
        pattern: r#"^(?:[a-zA-Z]:\\[^<>:"|?*\n\r/]+(?:\\[^<>:"|?*\n\r/]+)*|~?/[^<>:"|?*\n\r\\]+(?:/[^<>:"|?*\n\r\\]+)*)$"#,
        case_insensitive: false,
    },
    BuiltinCase {
        value: "email",
        pattern: r"^[a-z0-9!#$%&'*+/=?^_`{|}~-]+(?:\.[a-z0-9!#$%&'*+/=?^_`{|}~-]+)*@(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$",
        case_insensitive: true,
    },
    BuiltinCase {
        value: "numbers",
        pattern: r"^[0-9]+$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "small_letters",
        pattern: r"^(?=.*[a-z])[a-z0-9_\W]+$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "capital_letters",
        pattern: r"^(?=.*[A-Z])[A-Z0-9_\W]+$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "uuid",
        pattern: r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-5][0-9a-f]{3}-[089ab][0-9a-f]{3}-[0-9a-f]{12}$",
        case_insensitive: true,
    },
    BuiltinCase {
        value: "guid",
        pattern: r"^\{?[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\}?$",
        case_insensitive: true,
    },
    BuiltinCase {
        value: "ipv4",
        pattern: r"^(?:25[0-5]|2[0-4][0-9]|[01]?[0-9][0-9]?)\.(?:25[0-5]|2[0-4][0-9]|[01]?[0-9][0-9]?)\.(?:25[0-5]|2[0-4][0-9]|[01]?[0-9][0-9]?)\.(?:25[0-5]|2[0-4][0-9]|[01]?[0-9][0-9]?)$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "ipv6",
        pattern: r"^(?:(?:[0-9a-f]{1,4}:){7}[0-9a-f]{1,4}|(?:[0-9a-f]{1,4}:){1,7}:|(?:[0-9a-f]{1,4}:){1,6}:[0-9a-f]{1,4}|(?:[0-9a-f]{1,4}:){1,5}(?::[0-9a-f]{1,4}){1,2}|(?:[0-9a-f]{1,4}:){1,4}(?::[0-9a-f]{1,4}){1,3}|(?:[0-9a-f]{1,4}:){1,3}(?::[0-9a-f]{1,4}){1,4}|(?:[0-9a-f]{1,4}:){1,2}(?::[0-9a-f]{1,4}){1,5}|[0-9a-f]{1,4}:(?::[0-9a-f]{1,4}){1,6}|:(?:(?::[0-9a-f]{1,4}){1,7}|:)|fe80:(?::[0-9a-f]{0,4}){0,4}%[0-9a-z]+|::(?:ffff(?::0{1,4})?:)?(?:(?:25[0-5]|(?:2[0-4]|1?[0-9])?[0-9])\.){3}(?:25[0-5]|(?:2[0-4]|1?[0-9])?[0-9])|(?:[0-9a-f]{1,4}:){1,4}:(?:(?:25[0-5]|(?:2[0-4]|1?[0-9])?[0-9])\.){3}(?:25[0-5]|(?:2[0-4]|1?[0-9])?[0-9]))$",
        case_insensitive: true,
    },
    BuiltinCase {
        value: "info_hash",
        pattern: r"^(?:[0-9a-zA-Z]{32}|[0-9a-fA-F]{40}|1220[0-9a-fA-F]{64})$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "iso8601",
        pattern: r"^(?:(?:[0-9][0-9][2468][048]|[0-9][0-9][13579][26]|[0-9][0-9]0[48]|[02468][048]00|[13579][26]00)-02-29|[0-9]{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12][0-9]|3[01])|(?:0[469]|11)-(?:0[1-9]|[12][0-9]|30)|02-(?:0[1-9]|1[0-9]|2[0-8])))T(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\.[0-9]+)?(?:[+-](?:[01][0-9]|2[0-3]):[0-5][0-9]|Z)?$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "timestamp",
        pattern: r"^(?:[1-9][0-9]{9}|[1-9][0-9]{12})$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "camel_case",
        pattern: r"^[a-z][a-z0-9]*(?:[A-Z][a-z0-9]*)+$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "pascal_case",
        pattern: r"^[A-Z]+[a-z0-9]+(?:[A-Z][a-z0-9]*)+$|^[A-Z]{2,}[a-z0-9]+$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "lower_case",
        pattern: r"^(?=.*[a-z])[a-z0-9]+(?: [a-z0-9]+)*$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "start_case",
        pattern: r"^[A-Z][a-z0-9]*(?: [A-Z][a-z0-9]+)+$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "upper_case",
        pattern: r"^(?=.*[A-Z])[A-Z0-9]+(?: [A-Z0-9]+)*$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "snake_case",
        pattern: r"^[a-z0-9]+(?:_[a-z0-9]+)+$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "kebab_case",
        pattern: r"^[a-z0-9]+(?:-[a-z0-9]+)+$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "constant_case",
        pattern: r"^[A-Z0-9]+(?:_[A-Z0-9]+)+$",
        case_insensitive: false,
    },
    BuiltinCase {
        value: "latex",
        pattern: r"^\s*(?:\$\$[\s\S]+\$\$|\$[^$\r\n]+\$|\\\([\s\S]+\\\)|\\\[[\s\S]+\\\]|(?=[\s\S]*(?:\\[a-zA-Z]{2,}|\^|_\{))[\s\S]+)\s*$",
        case_insensitive: false,
    },
];

pub const PROGRAMMING_CASES: &[&str] = &[
    "asm",
    "bat",
    "c",
    "cs",
    "cpp",
    "clj",
    "cmake",
    "cbl",
    "coffee",
    "css",
    "csv",
    "dart",
    "dm",
    "dockerfile",
    "ex",
    "erl",
    "f90",
    "go",
    "groovy",
    "hs",
    "html",
    "ini",
    "java",
    "js",
    "json",
    "jl",
    "kt",
    "lisp",
    "lua",
    "makefile",
    "md",
    "matlab",
    "mm",
    "ml",
    "pas",
    "pm",
    "php",
    "ps1",
    "prolog",
    "py",
    "r",
    "rb",
    "rs",
    "scala",
    "sh",
    "sql",
    "swift",
    "tex",
    "toml",
    "ts",
    "v",
    "vba",
    "xml",
    "yaml",
];

fn compiled_builtins() -> &'static Vec<Option<Regex>> {
    static COMPILED: OnceLock<Vec<Option<Regex>>> = OnceLock::new();
    COMPILED.get_or_init(|| {
        BUILTIN_CASES
            .iter()
            .map(|c| {
                let pattern = if c.case_insensitive {
                    format!("(?i){}", c.pattern)
                } else {
                    c.pattern.to_string()
                };
                Regex::new(&pattern).ok()
            })
            .collect()
    })
}

pub fn builtin_case(value: &str) -> Option<&'static BuiltinCase> {
    BUILTIN_CASES.iter().find(|c| c.value == value)
}

fn builtin_matches(case: &str, text: &str) -> bool {
    if case == "editor_jump_location" {
        return crate::location::parse(text).is_some();
    }
    let Some(index) = BUILTIN_CASES.iter().position(|c| c.value == case) else {
        return false;
    };
    let Some(Some(re)) = compiled_builtins().get(index) else {
        return false;
    };
    re.is_match(text).unwrap_or(false)
}

/// Translates JavaScript-only `\cA`..`\cZ`/`\ca`..`\cz` control escapes into
/// `\x{...}` form understood by the native engine, leaving escaped
/// backslashes (`\\cA`) untouched.
fn translate_js_control_escapes(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\\' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if i + 1 >= chars.len() {
            out.push('\\');
            break;
        }
        let next = chars[i + 1];
        if next == 'c' && i + 2 < chars.len() && chars[i + 2].is_ascii_alphabetic() {
            let code = (chars[i + 2].to_ascii_uppercase() as u32) - ('A' as u32) + 1;
            out.push_str(&format!("\\x{{{:02x}}}", code));
            i += 3;
        } else {
            out.push('\\');
            out.push(next);
            i += 2;
        }
    }
    out
}

/// Compile a user regular expression using its JS flags.
/// Supported flags: i, m, s (u is a no-op on valid UTF-8 input; g and d are
/// irrelevant for `test`). `y` anchors the match at position 0.
pub fn compile_user_regex(pattern: &str, flags: &str) -> Result<(Regex, bool), String> {
    let mut inline = String::new();
    for flag in flags.chars() {
        match flag {
            'i' => inline.push('i'),
            'm' => inline.push('m'),
            's' => inline.push('s'),
            'g' | 'u' | 'd' => {}
            'y' => {}
            other => return Err(format!("unsupported regex flag: {other}")),
        }
    }
    let translated = translate_js_control_escapes(pattern);
    let source = if inline.is_empty() {
        translated
    } else {
        format!("(?{}){}", inline, translated)
    };
    let re = Regex::new(&source).map_err(|e| e.to_string())?;
    Ok((re, flags.contains('y')))
}

pub fn regex_test(re: &Regex, sticky: bool, text: &str) -> bool {
    if sticky {
        match re.find_from_pos(text, 0) {
            Ok(Some(m)) => m.start() == 0,
            _ => false,
        }
    } else {
        re.is_match(text).unwrap_or(false)
    }
}

/// Port of `matchProgrammingCase` from `src/lib/matcher.ts`.
pub fn match_programming_case(target_id: &str, results: &[ProgrammingLanguageResult]) -> bool {
    if results.is_empty() {
        return false;
    }
    let Some(target_index) = results.iter().position(|r| r.language_id == target_id) else {
        return false;
    };
    let target_confidence = results[target_index].confidence;
    let threshold = INITIAL_THRESHOLD + 0.1 * target_index as f64;
    if target_confidence > threshold {
        return true;
    }
    if target_confidence <= MIN_CONFIDENCE || target_index >= 3 {
        return false;
    }
    let next_confidence = results
        .get(target_index + 1)
        .map(|r| r.confidence)
        .unwrap_or(0.0);
    target_confidence - next_confidence > RELATIVE_THRESHOLD
}

/// Port of `guessProgrammingLanguage` filtering/threshold step.
pub fn guess_programming_language(
    results: &[ProgrammingLanguageResult],
    allowed: &[String],
) -> Option<String> {
    let filtered: Vec<&ProgrammingLanguageResult> = results
        .iter()
        .filter(|r| allowed.iter().any(|a| a == &r.language_id))
        .collect();
    let first = filtered.first()?;
    if first.confidence >= MIN_CONFIDENCE / 2.0 {
        Some(first.language_id.clone())
    } else {
        None
    }
}

/// Lightweight deterministic programming-language detector used when a rule
/// targets a programming language. The reference uses the guesslang ML model;
/// this native implementation scores syntax/keyword signals instead and is
/// used as a heuristic. Results are sorted by
/// descending confidence and feed the unchanged [`match_programming_case`]
/// thresholds.
pub fn detect_programming_languages(text: &str) -> Vec<ProgrammingLanguageResult> {
    use std::collections::BTreeMap;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let lower = trimmed.to_lowercase();
    let lines: Vec<&str> = trimmed.lines().collect();
    let mut scores: BTreeMap<&'static str, f64> = BTreeMap::new();
    let mut hit = |lang: &'static str, weight: f64| {
        *scores.entry(lang).or_insert(0.0) += weight;
    };
    const SIGNALS: &[(&str, &[&str])] = &[
        (
            "py",
            &[
                "def ", "import ", "from ", "print(", "elif ", "self.", "__name__", "lambda ",
            ],
        ),
        (
            "rs",
            &[
                "fn ", "let mut ", "println!", "use std", "impl ", "pub fn", "-> ", "unwrap(",
                "match ",
            ],
        ),
        (
            "js",
            &[
                "function ",
                "const ",
                "let ",
                "=>",
                "console.log",
                "require(",
                "var ",
                "===",
                "export ",
                "document.",
                "window.",
            ],
        ),
        (
            "ts",
            &[
                "interface ",
                ": string",
                ": number",
                "type ",
                ": boolean",
                "readonly ",
                " as ",
                "enum ",
                "implements ",
            ],
        ),
        (
            "c",
            &[
                "#include", "int main", "printf(", "malloc(", "scanf(", "sizeof(",
            ],
        ),
        (
            "cpp",
            &[
                "#include <iostream>",
                "std::",
                "using namespace",
                "template<",
                "cout <<",
                "nullptr",
            ],
        ),
        (
            "cs",
            &[
                "using system",
                "console.writeline",
                "static void main",
                "namespace ",
                "string[] args",
            ],
        ),
        (
            "java",
            &[
                "public static void main",
                "system.out.println",
                "import java.",
                "public class",
                "private final ",
            ],
        ),
        ("go", &["package main", "func ", "fmt.", ":=", "import ("]),
        (
            "html",
            &[
                "<!doctype html",
                "<html",
                "<div",
                "</div>",
                "<body",
                "<script",
                "<span",
            ],
        ),
        ("xml", &["<?xml", "xmlns=", "</"]),
        (
            "css",
            &[
                "@media",
                "color:",
                "margin:",
                "padding:",
                "display:",
                "font-size:",
                "background:",
            ],
        ),
        (
            "sql",
            &[
                "select ",
                " from ",
                "insert into",
                "update ",
                "delete from",
                "create table",
                " where ",
            ],
        ),
        (
            "sh",
            &[
                "#!/bin/sh",
                "#!/bin/bash",
                "echo ",
                "$(",
                "export ",
                "fi\n",
                "then\n",
            ],
        ),
        (
            "ps1",
            &["write-host", "get-", "$env:", "param(", "-eq ", "foreach "],
        ),
        ("bat", &["@echo off", "if exist", "set ", "goto "]),
        ("md", &["```", "- [", "](", "**", "## "]),
        ("lua", &["local ", "function ", "then\n", "end\n"]),
        ("rb", &["def ", "puts ", "require ", "end\n", "module "]),
        ("php", &["<?php", "$_", "echo "]),
        ("r", &["<-", "library(", "data.frame("]),
        ("kt", &["fun ", "val ", "var ", "package "]),
        ("swift", &["func ", "import ", "let ", "guard "]),
        (
            "dart",
            &["void main", "import 'package:", "final ", "widget "],
        ),
        ("scala", &["object ", "case class", "val ", "def "]),
        ("ex", &["defmodule ", "iex>", "Enum."]),
        ("clj", &["(defn ", "(def ", "(ns "]),
        ("hs", &["main ::", "import ", "let ", "where"]),
        ("lisp", &["(defun ", "(defparameter ", "(let ("]),
    ];
    for (lang, patterns) in SIGNALS {
        let mut count = 0usize;
        for pattern in *patterns {
            if lower.contains(pattern) {
                count += 1;
            }
        }
        if count > 0 {
            hit(lang, count as f64 + if count >= 2 { 0.5 } else { 0.0 });
        }
    }
    // Line/syntax based scoring.
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
    {
        hit("json", 8.0);
    }
    if trimmed.contains(": string") || trimmed.contains(": number") || trimmed.contains(": boolean")
    {
        hit("ts", 4.0);
    }
    if trimmed.contains(": ") && trimmed.contains("public enum ") {
        hit("java", 2.0);
    }
    let yaml_lines = lines
        .iter()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty()
                && !t.starts_with('#')
                && t.contains(": ")
                && !t.contains('{')
                && !t.starts_with('<')
                && t.find(": ").is_some_and(|i| i > 0)
        })
        .count();
    if yaml_lines >= 2 && !trimmed.contains(';') {
        hit("yaml", 2.5 + yaml_lines.min(6) as f64 * 0.4);
    }
    let toml_section = lines
        .iter()
        .filter(|l| {
            let t = l.trim();
            t.starts_with('[') && t.ends_with(']') && !t.contains('(') && t.len() > 2
        })
        .count();
    let toml_assign = lines
        .iter()
        .filter(|l| {
            let t = l.trim();
            !t.starts_with('#') && t.contains(" = ") && !t.contains(';')
        })
        .count();
    if toml_section >= 1 && toml_assign >= 1 {
        hit("toml", 3.0 + toml_assign.min(5) as f64 * 0.4);
    }
    if lines
        .iter()
        .any(|l| l.trim_start().starts_with("#!/usr/bin/env python"))
        || (lower.contains("def ") && lower.contains(":\n"))
        || (lower.contains("def ") && trimmed.contains(":\n"))
    {
        hit("py", 2.0);
    }
    if lower.contains("def ") && trimmed.contains(')') && trimmed.contains(':') {
        hit("py", 1.5);
    }
    if trimmed.starts_with("# ") || trimmed.contains("\n# ") || trimmed.contains("\n## ") {
        hit("md", 1.5);
    }
    if trimmed.starts_with('[')
        && trimmed.contains(']')
        && trimmed.contains("\"")
        && !trimmed.contains('{')
    {
        // array-like JSON is already caught above; ignore otherwise
    }
    let mut results: Vec<ProgrammingLanguageResult> = scores
        .into_iter()
        .map(|(language_id, score)| ProgrammingLanguageResult {
            language_id: language_id.to_string(),
            confidence: (score / (score + 2.5)).min(0.99),
        })
        .collect();
    results.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.language_id.cmp(&b.language_id))
    });
    results.truncate(10);
    results
}

/// Natural language value -> prompt value, or `None` when unsupported.
pub fn natural_prompt_value(code: &str) -> Option<&'static str> {
    crate::model::NATURAL_CASES
        .iter()
        .find(|(value, _)| *value == code)
        .map(|(_, prompt)| *prompt)
}

struct MatchContext<'a> {
    text: &'a str,
    app_id: &'a str,
    config: &'a ConfigFile,
    support: &'a dyn MatcherSupport,
    natural_cache: RefCell<Option<Option<String>>>,
    programming_cache: RefCell<Option<Vec<ProgrammingLanguageResult>>>,
}

impl MatchContext<'_> {
    fn natural_language(&self) -> Option<String> {
        if let Some(cached) = self.natural_cache.borrow().as_ref() {
            return cached.clone();
        }
        let value = self.support.natural_language(self.text);
        *self.natural_cache.borrow_mut() = Some(value.clone());
        value
    }

    fn programming_languages(&self) -> Vec<ProgrammingLanguageResult> {
        if let Some(cached) = self.programming_cache.borrow().as_ref() {
            return cached.clone();
        }
        let value = self.support.programming_languages(self.text);
        *self.programming_cache.borrow_mut() = Some(value.clone());
        value
    }

    fn match_rule(&self, rule: &Rule) -> Option<Rule> {
        if crate::extensions::is_action(&rule.action)
            && self.support.extension_action_name(&rule.action).is_none()
        {
            return None;
        }
        if crate::extensions::is_case(&rule.case) {
            return self
                .support
                .extension_matches(&rule.case, self.text)
                .then(|| {
                    let mut matched = rule.clone();
                    matched.case_label = Some(rule.case.clone());
                    matched
                });
        }
        // 1. skip matcher: empty case means "no recognition".
        if rule.case.is_empty() {
            return Some(rule.clone());
        }

        // 2. built-in and extension matchers.
        if !self.text.is_empty() {
            if rule.case == "editor_jump_location" && crate::location::parse(self.text).is_some() {
                let mut matched = rule.clone();
                matched.case_label = Some("editor_jump_location".to_string());
                return Some(matched);
            }
            if let Some(builtin) = builtin_case(&rule.case) {
                if builtin_matches(builtin.value, self.text) {
                    let mut matched = rule.clone();
                    matched.case_label = Some(builtin.value.to_string());
                    return Some(matched);
                }
            }
        }

        // 3. natural language matcher.
        if crate::model::NATURAL_CASES
            .iter()
            .any(|(value, _)| *value == rule.case)
            && !crate::js::js_trim(self.text).is_empty()
        {
            let detected = self.natural_language();
            if detected.as_deref() == Some(rule.case.as_str()) {
                let mut matched = rule.clone();
                matched.case_label = Some(rule.case.clone());
                return Some(matched);
            }
        }

        // 4. programming language matcher.
        if !self.text.is_empty() && PROGRAMMING_CASES.contains(&rule.case.as_str()) {
            let results = self.programming_languages();
            if match_programming_case(&rule.case, &results) {
                let mut matched = rule.clone();
                matched.case_label = Some(rule.case.clone());
                return Some(matched);
            }
        }

        // 5. custom regexp matcher.
        if !self.text.is_empty() {
            if let Some(regexp_id) = rule.case.strip_prefix(REGEXP_MARK) {
                if let Some(regexp) = self
                    .config
                    .regexps
                    .iter()
                    .find(|r| r.id == regexp_id && !r.pattern.is_empty())
                {
                    if let Ok((re, sticky)) =
                        compile_user_regex(&regexp.pattern, regexp.flags.as_deref().unwrap_or(""))
                    {
                        if regex_test(&re, sticky, self.text) {
                            let mut matched = rule.clone();
                            matched.case_label = Some(regexp.id.clone());
                            return Some(matched);
                        }
                    }
                }
            }
        }

        // 6. custom model matcher.
        if !self.text.is_empty() {
            if let Some(model_id) = rule.case.strip_prefix(MODEL_MARK) {
                if let Some(model) = self.config.models.iter().find(|m| m.id == model_id) {
                    if model.model_trained == Some(true) {
                        if let Some(confidence) =
                            self.support.model_confidence(&model.id, self.text)
                        {
                            if confidence >= model.threshold {
                                let mut matched = rule.clone();
                                matched.case_label = Some(model.id.clone());
                                return Some(matched);
                            }
                        }
                    }
                }
            }
        }

        // 7. custom predicate matcher (always evaluated through a script host).
        if let Some(predicate_id) = rule.case.strip_prefix(PREDICATE_MARK) {
            if let Some(predicate) = self
                .config
                .predicates
                .iter()
                .find(|p| p.id == predicate_id && !crate::js::js_trim(&p.script).is_empty())
            {
                let data = PredicateData {
                    selection: self.text.to_string(),
                    app_id: self.app_id.to_string(),
                };
                if self.support.predicate_matches(&predicate.id, &data) == Some(true) {
                    let mut matched = rule.clone();
                    matched.case_label = Some(predicate.id.clone());
                    return Some(matched);
                }
            }
        }

        None
    }
}

fn match_internal(
    text: &str,
    rules: &[Rule],
    match_all: bool,
    app_id: &str,
    config: &ConfigFile,
    support: &dyn MatcherSupport,
) -> Vec<Rule> {
    let context = MatchContext {
        text,
        app_id,
        config,
        support,
        natural_cache: RefCell::new(None),
        programming_cache: RefCell::new(None),
    };
    let mut matched_rules = Vec::new();
    let mut matched_actions: Vec<String> = Vec::new();

    for rule in rules {
        if matched_actions.iter().any(|a| a == &rule.action) {
            continue;
        }
        if let Some(matched) = context.match_rule(rule) {
            if match_all {
                matched_actions.push(matched.action.clone());
                matched_rules.push(matched);
            } else {
                return vec![matched];
            }
        }
    }
    matched_rules
}

pub fn match_one(
    text: &str,
    rules: &[Rule],
    app_id: &str,
    config: &ConfigFile,
    support: &dyn MatcherSupport,
) -> Option<Rule> {
    let mut result = match_internal(text, rules, false, app_id, config, support);
    if result.is_empty() {
        None
    } else {
        Some(result.remove(0))
    }
}

pub fn match_all(
    text: &str,
    rules: &[Rule],
    app_id: &str,
    config: &ConfigFile,
    support: &dyn MatcherSupport,
) -> Vec<Rule> {
    match_internal(text, rules, true, app_id, config, support)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Model, Predicate, Regexp};

    fn rule(id: &str, case: &str, action: &str) -> Rule {
        Rule {
            id: id.into(),
            shortcut: DRAG_SHORTCUT_DEFAULT.into(),
            case: case.into(),
            action: action.into(),
            ..Default::default()
        }
    }

    const DRAG_SHORTCUT_DEFAULT: &str = "MouseClick+MouseMove";

    #[test]
    fn builtin_general_and_text_cases() {
        let cases = [
            ("https://example.com/a?b=1", true, "url"),
            ("http://localhost", false, "url"),
            ("C:\\Users\\a\\b.txt", true, "path"),
            ("/home/user/file", true, "path"),
            ("user@example.com", true, "email"),
            ("USER@EXAMPLE.COM", true, "email"),
            ("12345", true, "numbers"),
            ("123a", false, "numbers"),
            ("true", false, "numbers"),
            ("abc123", true, "small_letters"),
            ("Abc123", false, "small_letters"),
            ("ABC", true, "capital_letters"),
            ("AbC", false, "capital_letters"),
            ("550e8400-e29b-41d4-a716-446655440000", true, "uuid"),
            ("{550e8400-e29b-41d4-a716-446655440000}", false, "uuid"),
            ("{550e8400-e29b-41d4-a716-446655440000}", true, "guid"),
            ("192.168.0.1", true, "ipv4"),
            ("256.1.1.1", false, "ipv4"),
            ("2001:db8::1", true, "ipv6"),
            ("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", true, "info_hash"),
            ("2024-02-29T12:00:00Z", true, "iso8601"),
            ("2023-02-29T12:00:00Z", false, "iso8601"),
            ("1700000000", true, "timestamp"),
            ("12345", false, "timestamp"),
            ("myVarName", true, "camel_case"),
            ("MyClassName", true, "pascal_case"),
            ("lower case words", true, "lower_case"),
            ("Title Case", true, "start_case"),
            ("UPPER CASE", true, "upper_case"),
            ("snake_case_name", true, "snake_case"),
            ("kebab-case-name", true, "kebab_case"),
            ("CONSTANT_CASE", true, "constant_case"),
        ];
        for (text, expected, case) in cases {
            assert_eq!(
                builtin_matches(case, text),
                expected,
                "case={case} text={text:?}"
            );
        }
    }

    #[test]
    fn latex_builtin_case_matches_math_and_rejects_plain_text() {
        for input in [
            r"\frac{a}{b}",
            r"$\frac{a}{b}$",
            "$$E = mc^2$$",
            r"\(x^2 + y^2 = 1\)",
            r"\[x \in \mathbb{R}\]",
            "x^2 + y_1",
            "y_{1}",
            r"\alpha + \beta",
            r"\sum_{i=1}^{n} a_i",
        ] {
            assert!(builtin_matches("latex", input), "should match: {input:?}");
        }
        for input in [
            "hello world",
            "snake_case_name",
            "user@example.com",
            "12345",
            "https://example.com",
            "",
        ] {
            assert!(
                !builtin_matches("latex", input),
                "should not match: {input:?}"
            );
        }
    }

    #[test]
    fn builtin_case_is_ascii_case_insensitive_where_js_uses_i_flag() {
        assert!(builtin_matches("email", "User.Name@Example.COM"));
        assert!(builtin_matches(
            "uuid",
            "550E8400-E29B-41D4-A716-446655440000"
        ));
        assert!(builtin_matches(
            "guid",
            "{550E8400-E29B-41D4-A716-446655440000}"
        ));
    }

    #[test]
    fn skip_rule_matches_without_label_and_empty_text() {
        let config = ConfigFile::default();
        let rules = vec![rule("r1", "", "copy")];
        let matched = match_one("", &rules, "", &config, &StaticSupport::default()).unwrap();
        assert_eq!(matched.id, "r1");
        assert_eq!(matched.case_label, None);
    }

    #[test]
    fn match_all_deduplicates_by_action_and_keeps_rule_order() {
        let config = ConfigFile::default();
        let mut r1 = rule("r1", "numbers", "copy");
        r1.case_label = Some("stale".into());
        let rules = vec![
            r1,
            rule("r2", "small_letters", "copy"),
            rule("r3", "numbers", "trim"),
        ];
        let matched = match_all("12345", &rules, "", &config, &StaticSupport::default());
        assert_eq!(
            matched.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["r1", "r3"]
        );
        assert_eq!(matched[0].case_label.as_deref(), Some("numbers"));
    }

    #[test]
    fn match_one_returns_none_when_no_rule_matches() {
        let config = ConfigFile::default();
        let rules = vec![rule("r1", "email", "copy")];
        assert!(match_one(
            "not an email",
            &rules,
            "",
            &config,
            &StaticSupport::default()
        )
        .is_none());
    }

    #[test]
    fn custom_regexp_match_and_invalid_regex_is_ignored() {
        let mut config = ConfigFile::default();
        config.regexps.push(Regexp {
            id: "order".into(),
            pattern: r"^#(\d+)$".into(),
            flags: None,
            ..Default::default()
        });
        config.regexps.push(Regexp {
            id: "broken".into(),
            pattern: "(".into(),
            flags: None,
            ..Default::default()
        });
        let rules = vec![
            rule("r1", "regexp-order", "copy"),
            rule("r2", "regexp-broken", "trim"),
        ];
        let support = StaticSupport::default();
        let matched = match_one("#42", &rules, "", &config, &support).unwrap();
        assert_eq!(matched.id, "r1");
        assert_eq!(matched.case_label.as_deref(), Some("order"));
        assert!(match_one("no", &rules, "", &config, &support).is_none());
    }

    #[test]
    fn custom_regexp_flags_case_insensitive_and_sticky() {
        let mut config = ConfigFile::default();
        config.regexps.push(Regexp {
            id: "word".into(),
            pattern: "^abc".into(),
            flags: Some("i".into()),
            ..Default::default()
        });
        let rules = vec![rule("r1", "regexp-word", "copy")];
        let support = StaticSupport::default();
        assert!(match_one("ABC", &rules, "", &config, &support).is_some());

        config.regexps[0].flags = Some("y".into());
        config.regexps[0].pattern = "abc".into();
        assert!(match_one("abc", &rules, "", &config, &support).is_some());
        assert!(match_one("xabc", &rules, "", &config, &support).is_none());
    }

    #[test]
    fn custom_regexp_lookahead_and_backreference() {
        let mut config = ConfigFile::default();
        config.regexps.push(Regexp {
            id: "look".into(),
            pattern: r"^(?=.*\d)\w+$".into(),
            flags: None,
            ..Default::default()
        });
        config.regexps.push(Regexp {
            id: "back".into(),
            pattern: r"^(\w)\1$".into(),
            flags: None,
            ..Default::default()
        });
        let support = StaticSupport::default();
        let rules = vec![rule("r1", "regexp-look", "copy")];
        assert!(match_one("abc123", &rules, "", &config, &support).is_some());
        assert!(match_one("abcdef", &rules, "", &config, &support).is_none());
        let rules2 = vec![rule("r2", "regexp-back", "copy")];
        assert!(match_one("aa", &rules2, "", &config, &support).is_some());
        assert!(match_one("ab", &rules2, "", &config, &support).is_none());
    }

    #[test]
    fn custom_regexp_unsupported_flag_is_treated_as_no_match() {
        let mut config = ConfigFile::default();
        config.regexps.push(Regexp {
            id: "bad".into(),
            pattern: "a".into(),
            flags: Some("q".into()),
            ..Default::default()
        });
        let rules = vec![rule("r1", "regexp-bad", "copy")];
        assert!(match_one("a", &rules, "", &config, &StaticSupport::default()).is_none());
    }

    #[test]
    fn natural_language_matcher_skips_blank_and_matches_code() {
        let config = ConfigFile::default();
        let rules = vec![rule("r1", "zh", "copy")];
        let support = StaticSupport {
            natural_language: Some("zh".into()),
            ..Default::default()
        };
        let matched = match_one("你好", &rules, "", &config, &support).unwrap();
        assert_eq!(matched.case_label.as_deref(), Some("zh"));
        assert!(match_one("   ", &rules, "", &config, &support).is_none());
        let english = StaticSupport {
            natural_language: Some("en".into()),
            ..Default::default()
        };
        assert!(match_one("hello", &rules, "", &config, &english).is_none());
    }

    #[test]
    fn programming_language_confidence_strategy() {
        let mk = |id: &str, c: f64| ProgrammingLanguageResult {
            language_id: id.into(),
            confidence: c,
        };
        // index 0 threshold 0.5 -> strictly greater passes
        assert!(match_programming_case("rs", &[mk("rs", 0.51)]));
        // 0.5 does not clear strategy 1, but clears strategy 2 against a missing runner-up (0)
        assert!(match_programming_case("rs", &[mk("rs", 0.5)]));
        assert!(!match_programming_case(
            "rs",
            &[mk("rs", 0.5), mk("py", 0.4)]
        ));
        // index 0, <=0.5, >0.2 and lead over next > 0.15 passes
        assert!(match_programming_case(
            "rs",
            &[mk("rs", 0.4), mk("py", 0.2)]
        ));
        assert!(!match_programming_case(
            "rs",
            &[mk("rs", 0.4), mk("py", 0.3)]
        ));
        // index 1 threshold 0.6; below threshold it needs a >0.15 lead over the next entry
        assert!(match_programming_case(
            "py",
            &[mk("rs", 0.7), mk("py", 0.61)]
        ));
        assert!(!match_programming_case(
            "py",
            &[mk("rs", 0.7), mk("py", 0.6), mk("go", 0.5)]
        ));
        assert!(match_programming_case(
            "py",
            &[mk("rs", 0.7), mk("py", 0.6), mk("go", 0.4)]
        ));
        // index 3 cannot use strategy 2 and threshold is 0.8
        assert!(!match_programming_case(
            "go",
            &[mk("a", 0.9), mk("b", 0.85), mk("c", 0.8), mk("go", 0.79)]
        ));
        assert!(match_programming_case(
            "go",
            &[mk("a", 0.9), mk("b", 0.85), mk("c", 0.8), mk("go", 0.81)]
        ));
        // missing target or empty results
        assert!(!match_programming_case("rs", &[mk("py", 0.9)]));
        assert!(!match_programming_case("rs", &[]));
        // minimum confidence gate
        assert!(!match_programming_case(
            "rs",
            &[mk("rs", 0.2), mk("py", 0.0)]
        ));
    }

    #[test]
    fn custom_model_requires_trained_and_threshold() {
        let mut config = ConfigFile::default();
        config.models.push(Model {
            id: "m1".into(),
            threshold: 0.8,
            model_trained: Some(true),
            ..Default::default()
        });
        config.models.push(Model {
            id: "m2".into(),
            threshold: 0.1,
            model_trained: Some(false),
            ..Default::default()
        });
        let mut support = StaticSupport::default();
        support.model_confidences.insert("m1".into(), Some(0.8));
        support.model_confidences.insert("m2".into(), Some(0.99));
        let rules = vec![
            rule("r1", "model-m1", "copy"),
            rule("r2", "model-m2", "trim"),
        ];
        let matched = match_one("sample", &rules, "", &config, &support).unwrap();
        assert_eq!(matched.id, "r1");
        assert_eq!(matched.case_label.as_deref(), Some("m1"));
        assert!(match_one("sample", &[rules[1].clone()], "", &config, &support).is_none());
        support.model_confidences.insert("m1".into(), Some(0.79));
        assert!(match_one("sample", &[rules[0].clone()], "", &config, &support).is_none());
    }

    #[test]
    fn predicate_gets_untrimmed_selection_and_app_id_and_blank_script_is_skipped() {
        let mut config = ConfigFile::default();
        config.predicates.push(Predicate {
            id: "p1".into(),
            script: "function matches(d){return true}".into(),
            ..Default::default()
        });
        config.predicates.push(Predicate {
            id: "p2".into(),
            script: "   ".into(),
            ..Default::default()
        });
        let mut support = StaticSupport::default();
        support.predicates.insert("p1".into(), true);
        support.predicates.insert("p2".into(), true);
        let rules = vec![
            rule("r1", "predicate-p2", "copy"),
            rule("r2", "predicate-p1", "trim"),
        ];
        let matched = match_one("  hi  ", &rules, "chrome.exe", &config, &support).unwrap();
        assert_eq!(matched.id, "r2");
        assert_eq!(matched.case_label.as_deref(), Some("p1"));
    }

    #[test]
    fn missing_config_entities_do_not_match() {
        let config = ConfigFile::default();
        let support = StaticSupport::default();
        for case in ["regexp-x", "model-x", "predicate-x"] {
            let rules = vec![rule("r", case, "copy")];
            assert!(
                match_one("text", &rules, "", &config, &support).is_none(),
                "{case}"
            );
        }
    }

    #[test]
    fn programming_language_heuristic_ranks_common_snippets() {
        let py = "def greet(name):\n    print(f'hello {name}')\n\nif __name__ == '__main__':\n    greet('x')\n";
        let results = detect_programming_languages(py);
        assert_eq!(results[0].language_id, "py", "{results:?}");
        assert!(match_programming_case("py", &results));

        let rs = "fn main() {\n    let mut x = 1;\n    println!(\"{}\", x);\n}\n";
        let results = detect_programming_languages(rs);
        assert_eq!(results[0].language_id, "rs", "{results:?}");
        assert!(match_programming_case("rs", &results));

        let ts = "interface User { name: string; age: number }\nconst u: User = { name: 'a', age: 1 };\n";
        let results = detect_programming_languages(ts);
        assert_eq!(results[0].language_id, "ts", "{results:?}");
        assert!(match_programming_case("ts", &results));

        let json = "{\"name\": \"textgo\", \"count\": 2}";
        let results = detect_programming_languages(json);
        assert_eq!(results[0].language_id, "json", "{results:?}");
        assert!(match_programming_case("json", &results));

        let html = "<!DOCTYPE html>\n<html><body><div>hi</div></body></html>";
        let results = detect_programming_languages(html);
        assert_eq!(results[0].language_id, "html", "{results:?}");

        let sh = "#!/bin/bash\necho \"hi\"\nexport FOO=1\n$(";
        let results = detect_programming_languages(sh);
        assert_eq!(results[0].language_id, "sh", "{results:?}");

        let yaml = "name: textgo\nversion: 1\nitems://n  - a\n  - b\n";
        let results = detect_programming_languages(yaml);
        assert_eq!(results[0].language_id, "yaml", "{results:?}");

        let toml = "[package]\nname = \"textgo\"\nversion = \"0.1.0\"\n";
        let results = detect_programming_languages(toml);
        assert_eq!(results[0].language_id, "toml", "{results:?}");

        // Blank input yields no candidates; unknown prose does not match anything.
        assert!(detect_programming_languages("   ").is_empty());
        let prose = "hello world this is plain English text";
        assert!(detect_programming_languages(prose)
            .iter()
            .all(|r| r.confidence < 0.2));
    }

    #[test]
    fn programming_heuristic_feeds_matcher_via_static_support() {
        let snippet = "fn main() { println!(\"hello\"); }";
        let support = StaticSupport {
            programming_languages: detect_programming_languages(snippet),
            ..Default::default()
        };
        let config = ConfigFile::default();
        let rules = vec![rule("r1", "rs", "copy")];
        let matched = match_one(snippet, &rules, "", &config, &support).unwrap();
        assert_eq!(matched.case_label.as_deref(), Some("rs"));
    }
}
