//! JS RegExp regression: compares `compile_user_regex` / `regex_test` against
//! behaviour recorded from Node/V8 in `fixtures/js_regexp_cases.json`.
//!
//! Regenerate the fixture with:
//!   node scripts/record-js-regexp.mjs > crates/rustytext-core/tests/fixtures/js_regexp_cases.json

use serde::Deserialize;
use rustytext_core::matcher::{compile_user_regex, regex_test};

#[derive(Deserialize)]
struct Case {
    pattern: String,
    flags: String,
    text: String,
    expected: bool,
}

/// Known differences from Node/V8. Any mismatch outside
/// this list fails the regression; every listed case must still be present in
/// the recorded fixture.
const KNOWN_DIVERGENCES: &[(&str, &str, &str, &str)] = &[
    (
        "(?<=a+)b",
        "",
        "aaab",
        "fancy-regex rejects variable-length lookbehind (JS allows it)",
    ),
    (
        "(a)?b\\1",
        "",
        "b",
        "unmatched JS backreference matches empty; fancy-regex treats it as non-match",
    ),
    (
        "\\p{Han}",
        "",
        "中",
        "JS requires the u flag for Unicode property escapes; native accepts them regardless",
    ),
    (
        "a$",
        "m",
        "x\na\r\ny",
        "JS multiline `$` also matches before a lone CR; native multiline anchors use LF",
    ),
];

#[test]
fn js_regexp_recorded_cases_match_native_regex_engine() {
    let fixture = include_str!("fixtures/js_regexp_cases.json");
    let cases: Vec<Case> = serde_json::from_str(fixture).expect("valid regex fixture");
    assert!(
        cases.len() >= 80,
        "fixture unexpectedly small: {}",
        cases.len()
    );
    let mut unexpected = Vec::new();
    let mut observed_known = 0usize;
    for case in &cases {
        let actual = match compile_user_regex(&case.pattern, &case.flags) {
            Ok((re, sticky)) => regex_test(&re, sticky, &case.text),
            Err(err) => {
                let known = KNOWN_DIVERGENCES
                    .iter()
                    .any(|(p, f, t, _)| *p == case.pattern && *f == case.flags && *t == case.text);
                if known {
                    observed_known += 1;
                } else {
                    unexpected.push(format!(
                        "/{}/{} on {:?}: compile error {:?} (js={})",
                        case.pattern, case.flags, case.text, err, case.expected
                    ));
                }
                continue;
            }
        };
        if actual != case.expected {
            let known = KNOWN_DIVERGENCES
                .iter()
                .any(|(p, f, t, _)| *p == case.pattern && *f == case.flags && *t == case.text);
            if known {
                observed_known += 1;
            } else {
                unexpected.push(format!(
                    "/{}/{} on {:?}: rust={} js={}",
                    case.pattern, case.flags, case.text, actual, case.expected
                ));
            }
        }
    }
    assert!(
        unexpected.is_empty(),
        "undocumented JS regexp divergences ({}):\n{}",
        unexpected.len(),
        unexpected.join("\n")
    );
    assert_eq!(
        observed_known,
        KNOWN_DIVERGENCES.len(),
        "documented regexp divergences changed; update COMPATIBILITY.md and KNOWN_DIVERGENCES"
    );
}
