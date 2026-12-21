//! Application/website blacklist matching (reference `commands/identifier.rs`):
//! rules starting with `http://` or `https://` are website rules, everything
//! else matches the foreground application path case-insensitively with `*`
//! and `?` wildcards.

/// True when a rule targets a website rather than an application.
pub fn is_website_rule(rule: &str) -> bool {
    let lower = rule.to_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Case-insensitive wildcard match (`*` = any sequence, `?` = any one char).
pub fn wildcard_match_ci(pattern: &str, input: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let input: Vec<char> = input.to_lowercase().chars().collect();
    let (mut pi, mut ii) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);

    while ii < input.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == input[ii]) {
            pi += 1;
            ii += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = pi;
            mark = ii;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ii = mark;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

/// Application-rule decision only (website rules are ignored here).
pub fn is_app_blocked(blacklist: &[String], app_id: &str) -> bool {
    blacklist
        .iter()
        .filter(|rule| !is_website_rule(rule))
        .any(|rule| wildcard_match_ci(rule, app_id))
}

/// Full decision mirroring the reference order: application rules are checked
/// first and a block skips the website lookup; website rules compare after
/// trimming trailing slashes and match case-insensitively.
pub fn is_blocked(blacklist: &[String], app_id: Option<&str>, url: Option<&str>) -> bool {
    let app_rules: Vec<&String> = blacklist
        .iter()
        .filter(|rule| !is_website_rule(rule))
        .collect();
    let website_rules: Vec<&String> = blacklist
        .iter()
        .filter(|rule| is_website_rule(rule))
        .collect();

    if !app_rules.is_empty() {
        if let Some(app_id) = app_id {
            if app_rules.iter().any(|rule| wildcard_match_ci(rule, app_id)) {
                return true;
            }
        }
    }
    if !website_rules.is_empty() {
        if let Some(url) = url {
            if website_rules.iter().any(|rule| {
                wildcard_match_ci(rule.trim_end_matches('/'), url.trim_end_matches('/'))
            }) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_matching_is_case_insensitive_and_handles_stars_and_questions() {
        assert!(wildcard_match_ci(
            "*\\notepad.exe",
            "C:\\Windows\\notepad.exe"
        ));
        assert!(wildcard_match_ci("C:\\APPS\\*.EXE", "c:\\apps\\tool.exe"));
        assert!(wildcard_match_ci("a?c", "AbC"));
        assert!(wildcard_match_ci("*", ""));
        assert!(wildcard_match_ci("a*b*c", "aXXbYYc"));
        assert!(wildcard_match_ci("exact", "exact"));
        assert!(!wildcard_match_ci("a?c", "ac"));
        assert!(!wildcard_match_ci("abc", "abcd"));
        assert!(!wildcard_match_ci("", "x"));
        assert!(wildcard_match_ci("", ""));
    }

    #[test]
    fn app_and_website_rules_are_partitioned_and_trimmed() {
        let blacklist = vec![
            "C:\\Program Files\\Secret\\*.exe".to_string(),
            "HTTPS://BLOCKED.EXAMPLE/*".to_string(),
        ];
        assert_eq!(blacklist.iter().filter(|r| is_website_rule(r)).count(), 1);
        assert!(is_app_blocked(
            &blacklist,
            "c:\\program files\\secret\\viewer.exe"
        ));
        assert!(!is_app_blocked(&blacklist, "C:\\Windows\\notepad.exe"));

        // Website trailing slash trimming and case insensitivity.
        let sites = vec!["https://blocked.example/page/".to_string()];
        assert!(is_blocked(
            &sites,
            Some("C:\\Windows\\msedge.exe"),
            Some("HTTPS://BLOCKED.EXAMPLE/PAGE")
        ));
        // App block wins and ignores the website rules.
        let both = vec![
            "com.example.*".to_string(),
            "https://blocked.example/*".to_string(),
        ];
        assert!(is_blocked(
            &both,
            Some("COM.EXAMPLE.Game"),
            Some("https://allowed.example/")
        ));
        assert!(!is_blocked(
            &both,
            Some("com.allowed.App"),
            Some("https://allowed.example/")
        ));
        assert!(!is_blocked(&[], Some("x"), Some("y")));
        assert!(!is_blocked(&["*.exe".to_string()], None, None));
    }
}
