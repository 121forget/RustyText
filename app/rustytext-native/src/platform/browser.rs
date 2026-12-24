//! Launch web-search URLs in a user-selected browser.
//!
//! The setting stores a short browser identifier (`chrome`, `msedge`,
//! `firefox`, `opera`, `quark`, `qqbrowser`, ...), but also accepts a display
//! name or an explicit `.exe` path. Resolution checks Windows `App Paths`
//! first, then common install directories and `PATH`, and finally launches
//! the executable with the URL as its argument via `ShellExecuteW`.

use std::path::{Path, PathBuf};

use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use winreg::enums::HKEY_CURRENT_USER;
use winreg::enums::HKEY_LOCAL_MACHINE;
use winreg::RegKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserOpenError {
    /// The configured browser identifier could not be resolved to an exe.
    NotFound,
    /// The browser executable exists but the shell failed to launch it.
    LaunchFailed,
}

/// Canonical Windows executable name for a known browser value.
pub fn browser_exe_name(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "chrome" | "chrome.exe" | "google chrome" | "google-chrome" => Some("chrome.exe"),
        "msedge" | "msedge.exe" | "edge" | "edge.exe" | "microsoft edge" => Some("msedge.exe"),
        "firefox" | "firefox.exe" | "mozilla firefox" => Some("firefox.exe"),
        "opera" | "opera.exe" | "opera browser" => Some("opera.exe"),
        "quark" | "quark.exe" | "quark browser" | "夸克" | "夸克浏览器" => Some("quark.exe"),
        "qqbrowser" | "qqbrowser.exe" | "qq browser" | "qq浏览器" => Some("qqbrowser.exe"),
        "360se" | "360se.exe" | "360安全浏览器" => Some("360se.exe"),
        "360chrome" | "360chrome.exe" | "360极速浏览器" => Some("360chrome.exe"),
        "sogou"
        | "sogou.exe"
        | "sogouexplorer"
        | "sogouexplorer.exe"
        | "搜狗浏览器"
        | "搜狗高速浏览器" => Some("sogouexplorer.exe"),
        "liebao" | "liebao.exe" | "猎豹浏览器" | "猎豹安全浏览器" => Some("liebao.exe"),
        "2345explorer" | "2345explorer.exe" | "2345浏览器" | "2345加速浏览器" => {
            Some("2345explorer.exe")
        }
        "maxthon" | "maxthon.exe" | "傲游浏览器" => Some("maxthon.exe"),
        _ => None,
    }
}

/// Normalize a browser identifier to an `.exe` file name for lookup.
pub fn lookup_exe_name(value: &str) -> String {
    if let Some(known) = browser_exe_name(value) {
        return known.to_string();
    }
    let value = value.trim();
    if value.to_ascii_lowercase().ends_with(".exe") {
        value.to_string()
    } else {
        format!("{value}.exe")
    }
}

/// Quote a URL for use as `lpParameters` of `ShellExecuteW`.
pub fn quote_url(url: &str) -> String {
    format!("\"{}\"", url.replace('"', "%22"))
}

fn app_paths_exe(exe_name: &str) -> Option<PathBuf> {
    const APP_PATHS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
    const WOW_APP_PATHS: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths";
    let stem = exe_name.strip_suffix(".exe").unwrap_or(exe_name);
    for (root, base) in [
        (HKEY_LOCAL_MACHINE, APP_PATHS),
        (HKEY_LOCAL_MACHINE, WOW_APP_PATHS),
        (HKEY_CURRENT_USER, APP_PATHS),
    ] {
        let root = RegKey::predef(root);
        for name in [exe_name, stem] {
            let Ok(key) = root.open_subkey(format!("{base}\\{name}")) else {
                continue;
            };
            let Ok(raw) = key.get_value::<String, _>("") else {
                continue;
            };
            let candidate = raw.trim().trim_matches('"').trim();
            if candidate.is_empty() {
                continue;
            }
            let path = PathBuf::from(candidate);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn install_subpaths(exe_name: &str) -> &'static [&'static str] {
    match exe_name {
        "chrome.exe" => &[
            "Google\\Chrome\\Application\\chrome.exe",
            "Google\\Chrome Beta\\Application\\chrome.exe",
            "Google\\Chrome Dev\\Application\\chrome.exe",
        ],
        "msedge.exe" => &[
            "Microsoft\\Edge\\Application\\msedge.exe",
            "Microsoft\\Edge Beta\\Application\\msedge.exe",
            "Microsoft\\Edge Dev\\Application\\msedge.exe",
        ],
        "firefox.exe" => &[
            "Mozilla Firefox\\firefox.exe",
            "Mozilla Firefox Developer Edition\\firefox.exe",
            "Mozilla Firefox Nightly\\firefox.exe",
        ],
        "opera.exe" => &[
            "Opera\\opera.exe",
            "Opera Software\\Opera Stable\\opera.exe",
            "Opera Software\\Opera GX\\opera.exe",
        ],
        "quark.exe" => &[
            "Quark\\quark.exe",
            "Quark\\Quark\\Application\\quark.exe",
            "Quark\\QuarkApp\\quark.exe",
            "QuarkPC\\Quark\\quark.exe",
        ],
        "qqbrowser.exe" => &[
            "Tencent\\QQBrowser\\QQBrowser.exe",
            "Tencent\\QQBrowser\\Application\\QQBrowser.exe",
            "QQBrowser\\QQBrowser.exe",
        ],
        "360se.exe" => &[
            "360\\360se6\\Application\\360se.exe",
            "360\\360se6\\360se.exe",
            "360\\360SE\\Application\\360se.exe",
        ],
        "360chrome.exe" => &[
            "360\\360Chrome\\Chrome\\Application\\360chrome.exe",
            "360\\360ChromeX\\Chrome\\Application\\360chrome.exe",
            "360\\360Chrome\\Application\\360chrome.exe",
        ],
        "sogouexplorer.exe" => &["Sogou\\SogouExplorer\\SogouExplorer.exe"],
        "liebao.exe" => &["Kingsoft\\Liebao\\Liebao.exe", "Liebao\\Liebao.exe"],
        "2345explorer.exe" => &[
            "2345Soft\\2345Explorer\\2345Explorer.exe",
            "2345\\2345Explorer\\2345Explorer.exe",
        ],
        "maxthon.exe" => &["Maxthon\\Maxthon.exe", "Maxthon\\Application\\Maxthon.exe"],
        _ => &[],
    }
}

/// Resolve a browser setting to an existing executable path.
pub fn resolve_browser(browser: &str) -> Option<PathBuf> {
    let value = browser.trim();
    if value.is_empty() {
        return None;
    }
    if value.contains('\\') || value.contains('/') {
        let path = Path::new(value);
        return path.is_file().then(|| path.to_path_buf());
    }
    let exe_name = lookup_exe_name(value);
    if let Some(path) = app_paths_exe(&exe_name) {
        return Some(path);
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "LOCALAPPDATA",
        "APPDATA",
    ] {
        if let Ok(dir) = std::env::var(var) {
            if !dir.is_empty() {
                roots.push(PathBuf::from(dir));
            }
        }
    }
    for root in &roots {
        let mut candidates = Vec::new();
        candidates.push(root.join(&exe_name));
        for subpath in install_subpaths(&exe_name) {
            candidates.push(root.join(subpath));
        }
        for candidate in candidates {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    // Quark's Windows installer offers `%SystemDrive%\Quark` as its default
    // directory, which is outside Program Files / LOCALAPPDATA.
    if exe_name.eq_ignore_ascii_case("quark.exe") {
        if let Ok(drive) = std::env::var("SystemDrive") {
            let candidate = PathBuf::from(drive).join("Quark").join("quark.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(&exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Open one URL with the specified browser.
pub fn open_target_in_browser(target: &str, browser: &str) -> Result<(), BrowserOpenError> {
    let target = target.trim();
    if target.is_empty() {
        return Err(BrowserOpenError::LaunchFailed);
    }
    let exe = resolve_browser(browser).ok_or(BrowserOpenError::NotFound)?;
    let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let file: Vec<u16> = exe
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let params: Vec<u16> = quote_url(target)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result as isize) > 32 {
        Ok(())
    } else {
        Err(BrowserOpenError::LaunchFailed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_aliases_resolve_to_canonical_exe_names() {
        assert_eq!(browser_exe_name("chrome"), Some("chrome.exe"));
        assert_eq!(browser_exe_name("Google Chrome"), Some("chrome.exe"));
        assert_eq!(browser_exe_name("  MSEDGE  "), Some("msedge.exe"));
        assert_eq!(browser_exe_name("Edge"), Some("msedge.exe"));
        assert_eq!(browser_exe_name("firefox"), Some("firefox.exe"));
        assert_eq!(browser_exe_name("Opera"), Some("opera.exe"));
        assert_eq!(browser_exe_name("quark"), Some("quark.exe"));
        assert_eq!(browser_exe_name("夸克"), Some("quark.exe"));
        assert_eq!(browser_exe_name("QQ浏览器"), Some("qqbrowser.exe"));
        assert_eq!(browser_exe_name("360se"), Some("360se.exe"));
        assert_eq!(browser_exe_name("360chrome"), Some("360chrome.exe"));
        assert_eq!(
            browser_exe_name("搜狗高速浏览器"),
            Some("sogouexplorer.exe")
        );
        assert_eq!(browser_exe_name("猎豹安全浏览器"), Some("liebao.exe"));
        assert_eq!(browser_exe_name("2345加速浏览器"), Some("2345explorer.exe"));
        assert_eq!(browser_exe_name("傲游浏览器"), Some("maxthon.exe"));
        assert_eq!(browser_exe_name("custom-browser"), None);
        assert_eq!(lookup_exe_name("chrome"), "chrome.exe");
        assert_eq!(lookup_exe_name("custom-browser"), "custom-browser.exe");
        assert_eq!(lookup_exe_name("my-browser.exe"), "my-browser.exe");
    }

    #[test]
    fn known_browsers_have_install_subpaths() {
        for alias in [
            "chrome",
            "msedge",
            "firefox",
            "opera",
            "quark",
            "qqbrowser",
            "360se",
            "360chrome",
            "sogou",
            "liebao",
            "2345explorer",
            "maxthon",
        ] {
            let exe = lookup_exe_name(alias);
            assert!(
                !install_subpaths(&exe).is_empty(),
                "missing install subpaths for {alias} ({exe})"
            );
        }
    }

    #[test]
    fn url_parameters_are_quoted_safely() {
        assert_eq!(quote_url("https://a.com/?q=hi"), "\"https://a.com/?q=hi\"");
        assert_eq!(
            quote_url("https://a.com/?q=\"x\""),
            "\"https://a.com/?q=%22x%22\""
        );
    }

    #[test]
    fn empty_browser_never_resolves() {
        assert_eq!(resolve_browser(""), None);
        assert_eq!(resolve_browser("   "), None);
    }
}
