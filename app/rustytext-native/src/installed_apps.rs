//! Installed desktop application discovery for the blacklist and jump pickers.
//!
//! The source of truth is the Windows uninstall registry (per-machine,
//! 32-bit-on-64-bit view and per-user). Each entry contributes a display name
//! and the executable referenced by `DisplayIcon` or, as a
//! last resort, the installation directory. Only entries resolving to an
//! existing `.exe` are offered; duplicate executable paths are collapsed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use winreg::RegKey;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    pub exe_path: String,
    pub exe_name: String,
}

impl InstalledApp {
    /// A blacklist rule matching this executable regardless of its install
    /// directory, e.g. `*\wechat.exe`.
    pub fn blacklist_rule(&self) -> String {
        format!("*\\{}", self.exe_name)
    }
}

const UNINSTALL_SUBKEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const WOW_UNINSTALL_SUBKEY: &str =
    r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

/// Enumerate installed applications, sorted by display name.
pub fn installed_apps() -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();
    collect(
        &RegKey::predef(HKEY_LOCAL_MACHINE),
        UNINSTALL_SUBKEY,
        &mut apps,
        &mut seen,
    );
    collect(
        &RegKey::predef(HKEY_LOCAL_MACHINE),
        WOW_UNINSTALL_SUBKEY,
        &mut apps,
        &mut seen,
    );
    collect(
        &RegKey::predef(HKEY_CURRENT_USER),
        UNINSTALL_SUBKEY,
        &mut apps,
        &mut seen,
    );
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
}

fn collect(root: &RegKey, subkey: &str, apps: &mut Vec<InstalledApp>, seen: &mut HashSet<String>) {
    let key = match root.open_subkey(subkey) {
        Ok(key) => key,
        Err(_) => return,
    };
    for entry in key.enum_keys() {
        let entry_name = match entry {
            Ok(name) => name,
            Err(_) => continue,
        };
        let item = match key.open_subkey(&entry_name) {
            Ok(item) => item,
            Err(_) => continue,
        };
        let system_component: u32 = item.get_value("SystemComponent").unwrap_or(0);
        let no_display: u32 = item.get_value("NoDisplay").unwrap_or(0);
        if system_component == 1 || no_display == 1 {
            continue;
        }
        let name: String = item
            .get_value::<String, _>("DisplayName")
            .unwrap_or_default();
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let icon: String = item
            .get_value::<String, _>("DisplayIcon")
            .unwrap_or_default();
        let location: String = item
            .get_value::<String, _>("InstallLocation")
            .unwrap_or_default();
        let exe = exe_from_display_icon(&icon).or_else(|| exe_from_directory(&location));
        let exe = match exe {
            Some(exe) => exe,
            None => continue,
        };
        let exe_name = match exe.file_name().and_then(|value| value.to_str()) {
            Some(exe_name) => exe_name.to_string(),
            None => continue,
        };
        if !seen.insert(exe.to_string_lossy().to_ascii_lowercase()) {
            continue;
        }
        apps.push(InstalledApp {
            name: name.to_string(),
            exe_path: exe.to_string_lossy().into_owned(),
            exe_name,
        });
    }
}

/// `DisplayIcon` often carries an icon index (`"C:\App\app.exe,0"`).
fn strip_icon_index(raw: &str) -> &str {
    let raw = raw.trim();
    raw.rsplit_once(',')
        .filter(|(_, index)| index.trim().parse::<i32>().is_ok())
        .map_or(raw, |(path, _)| path.trim())
}

fn exe_from_display_icon(raw: &str) -> Option<PathBuf> {
    launchable_exe(PathBuf::from(strip_icon_index(raw).trim_matches('"')))
}

fn launchable_exe(path: PathBuf) -> Option<PathBuf> {
    let file_name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    if file_name == "msiexec.exe"
        || file_name == "rundll32.exe"
        || ["uninstall", "unins", "setup", "update", "installer"]
            .iter()
            .any(|part| file_name.contains(part))
    {
        return None;
    }
    let is_exe = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    if is_exe && path.is_absolute() && path.is_file() {
        Some(path)
    } else {
        None
    }
}

fn exe_from_directory(raw: &str) -> Option<PathBuf> {
    let dir = Path::new(raw.trim().trim_matches('"'));
    if raw.trim().is_empty() || !dir.is_dir() {
        return None;
    }
    let mut candidates = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| launchable_exe(entry.path()));
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_icon_index_is_stripped() {
        assert_eq!(strip_icon_index(r"C:\App\app.exe,0"), r"C:\App\app.exe");
        assert_eq!(strip_icon_index(r"  C:\App\app.exe  "), r"C:\App\app.exe");
    }

    #[test]
    fn installer_stubs_are_not_treated_as_applications() {
        for name in ["msiexec.exe", "rundll32.exe", "unins000.exe", "setup.exe", "update.exe"] {
            assert!(exe_from_display_icon(&format!(r"C:\App\{name},0")).is_none());
        }
    }

    #[test]
    fn blacklist_rule_matches_any_install_directory() {
        let app = InstalledApp {
            name: "示例应用".into(),
            exe_path: r"C:\Program Files\Demo\demo.exe".into(),
            exe_name: "demo.exe".into(),
        };
        assert_eq!(app.blacklist_rule(), r"*\demo.exe");
        assert!(rustytext_core::blacklist::wildcard_match_ci(
            &app.blacklist_rule(),
            r"D:\Other\demo.exe"
        ));
    }
}
