//! Source locations accepted by the editor jump action.

// Also installed as an editable custom regexp preset. Keep this compatible
// with the existing JavaScript-style regexp configuration.
pub const PATTERN: &str = r#"^[ \t]*(?:-->[ \t]+)?(?:[A-Za-z]:[/\\])?(?:[^<>:"|?*\r\n/\\]+[/\\])*[^<>:"|?*\r\n/\\]+\.[A-Za-z0-9_+-]{1,16}:[1-9][0-9]*(?::[1-9][0-9]*)?[ \t]*$"#;

#[derive(Debug, PartialEq, Eq)]
pub struct Location<'a> {
    pub path: &'a str,
    pub line: u32,
    pub column: Option<u32>,
}

pub fn parse(selection: &str) -> Option<Location<'_>> {
    let text = selection.trim();
    let text = text.strip_prefix("-->").map_or(text, str::trim_start);
    let (head, tail) = text.rsplit_once(':')?;
    let number = |s: &str| {
        if s.starts_with('0') || !s.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        s.parse::<u32>().ok().filter(|n| *n > 0)
    };
    let last = number(tail)?;
    let (path, line, column) = match head.rsplit_once(':') {
        Some((path, middle)) if middle.bytes().all(|c| c.is_ascii_digit()) => {
            (path, number(middle)?, Some(last))
        }
        _ => (head, last, None),
    };
    let body = match path.as_bytes() {
        [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic() => &path[3..],
        _ => path,
    };
    if body.split(['/', '\\']).any(|component| {
        component.is_empty()
            || component == ".."
            || component
                .chars()
                .any(|c| c.is_control() || "<>:\"|?*".contains(c))
    }) {
        return None;
    }
    let name = body.rsplit(['/', '\\']).next()?;
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.trim().is_empty()
        || !(1..=16).contains(&extension.len())
        || !extension
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_+-".contains(&c))
    {
        return None;
    }
    Some(Location { path, line, column })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rust_diagnostics_and_windows_drive_paths() {
        assert_eq!(
            parse("main.rs:42"),
            Some(Location {
                path: "main.rs",
                line: 42,
                column: None
            })
        );
        assert_eq!(parse(" --> src/main.rs:42:7 ").unwrap().column, Some(7));
        assert_eq!(
            parse(r"D:\我的 项目\main.rs:42:7").unwrap().path,
            r"D:\我的 项目\main.rs"
        );
        assert_eq!(parse(r"D:\main.rs:42").unwrap().line, 42);
    }

    #[test]
    fn rejects_non_locations_and_unsafe_paths() {
        for text in [
            "12:30",
            "https://example.com:42",
            "main.rs:0",
            "main.rs:42:0",
            "main.rs:4294967296",
            "../main.rs:42",
            r"D:main.rs:42",
            "a.rs:1\nb.rs:2",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
