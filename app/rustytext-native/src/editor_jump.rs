//! Host integration for the optional editor-jump component.
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

#[path = "editor_jump_package.rs"]
mod package;

use rustytext_core::constants::DRAG_SHORTCUT;
use rustytext_core::matcher::{compile_user_regex, regex_test};
use rustytext_core::model::{ConfigFile, ExecutionMode, Rule};
use rustytext_core::toolbar::ToolbarEntry;

pub const ACTION: &str = "extension-editor-jump";
const TITLE: &str = "跳到编辑器";
const EXE: &str = "rustytext-editor-jump.exe";
const PATTERN: &str = "editor-jump-v1.regex";
static RUNNING: Mutex<()> = Mutex::new(());

pub use package::{
    download_and_install, install_file, read_catalog, CatalogEntry, DOWNLOAD_PAGE, VERSION,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Installed {
    pub enabled: bool,
    pub legacy: bool,
}

struct Component {
    exe: PathBuf,
    matches: Box<dyn Fn(&str) -> bool + Send + Sync>,
}

struct Store {
    root: PathBuf,
    legacy: Option<PathBuf>,
    component: Option<Component>,
    installed: Option<Installed>,
}

impl Store {
    fn open(root: PathBuf, legacy: Option<PathBuf>) -> Self {
        let mut store = Self {
            root,
            legacy,
            component: None,
            installed: None,
        };
        store.reload();
        store
    }

    fn reload(&mut self) {
        let managed = self.root.join("payload");
        let use_legacy = !self.root.exists();
        let dir = if use_legacy {
            self.legacy.as_deref()
        } else {
            Some(managed.as_path())
        };
        self.component = dir.and_then(load_component);
        self.installed = self.component.as_ref().map(|_| Installed {
            enabled: !dir
                .expect("component has a directory")
                .join("disabled")
                .exists(),
            legacy: use_legacy,
        });
    }

    fn active(&self) -> Option<&Component> {
        self.installed.filter(|info| info.enabled)?;
        self.component.as_ref()
    }

    fn set_enabled(&mut self, enabled: bool) -> io::Result<()> {
        let info = self.installed.ok_or(io::ErrorKind::NotFound)?;
        if info.enabled == enabled {
            return Ok(());
        }
        if info.legacy {
            let legacy = self
                .legacy
                .as_ref()
                .expect("legacy component has a directory");
            let exe = package::read_bounded(&legacy.join(EXE), package::MAX_EXE)?;
            let pattern = package::read_bounded(&legacy.join(PATTERN), package::MAX_PATTERN)?;
            self.write_payload(&exe, &pattern, enabled, true)?;
        } else {
            let marker = self.root.join("payload").join("disabled");
            if enabled {
                std::fs::remove_file(marker)?;
            } else {
                std::fs::write(marker, [])?;
            }
            self.installed = Some(Installed { enabled, ..info });
        }
        Ok(())
    }

    fn uninstall(&mut self) -> io::Result<()> {
        let info = self.installed.ok_or(io::ErrorKind::NotFound)?;
        if info.legacy {
            // Remove only the two files owned by the old installer. The empty
            // managed root prevents the legacy copy from reappearing on restart.
            let legacy = self
                .legacy
                .as_ref()
                .expect("legacy component has a directory");
            std::fs::create_dir_all(&self.root)?;
            if let Err(error) = std::fs::remove_file(legacy.join(EXE)) {
                let _ = std::fs::remove_dir(&self.root);
                return Err(error);
            }
            let _ = std::fs::remove_file(legacy.join(PATTERN));
        } else {
            let payload = self.root.join("payload");
            // Delete the executable first: if Windows has it locked, leave the
            // installed state and remaining files untouched.
            std::fs::remove_file(payload.join(EXE))?;
            let _ = std::fs::remove_file(payload.join(PATTERN));
            let _ = std::fs::remove_file(payload.join("disabled"));
            let _ = std::fs::remove_dir(payload);
        }
        self.reload();
        Ok(())
    }

    fn write_payload(
        &mut self,
        exe: &[u8],
        pattern: &[u8],
        enabled: bool,
        migrate: bool,
    ) -> io::Result<()> {
        if !migrate && self.installed.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "请先卸载当前扩展",
            ));
        }
        let parent = self.root.parent().ok_or(io::ErrorKind::InvalidInput)?;
        std::fs::create_dir_all(parent)?;
        let mut stage = package::Stage::new(parent)?;
        let root_exists = self.root.exists();
        let staged_payload = if root_exists {
            stage.path().to_path_buf()
        } else {
            stage.path().join("payload")
        };
        std::fs::create_dir_all(&staged_payload)?;
        std::fs::write(staged_payload.join(EXE), exe)?;
        std::fs::write(staged_payload.join(PATTERN), pattern)?;
        if !enabled {
            std::fs::write(staged_payload.join("disabled"), [])?;
        }
        let mut component = load_component(&staged_payload)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "无法加载扩展的识别规则"))?;
        let dest = if root_exists {
            self.root.join("payload")
        } else {
            self.root.clone()
        };
        if root_exists && dest.exists() {
            // Recover only an empty or partially removed payload; never overwrite a live executable.
            if dest.join(EXE).exists() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            for name in [PATTERN, "disabled"] {
                match std::fs::remove_file(dest.join(name)) {
                    Ok(()) => (),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                    Err(err) => return Err(err),
                }
            }
            std::fs::remove_dir(&dest)?;
        }
        stage.commit(&dest)?;
        component.exe = self.root.join("payload").join(EXE);
        self.component = Some(component);
        self.installed = Some(Installed {
            enabled,
            legacy: false,
        });
        if let (true, Some(legacy)) = (migrate, self.legacy.as_ref()) {
            let _ = std::fs::remove_file(legacy.join(EXE));
            let _ = std::fs::remove_file(legacy.join(PATTERN));
        }
        Ok(())
    }
}

fn load_component(root: &Path) -> Option<Component> {
    let exe = root.join(EXE);
    if !exe.is_file() {
        return None;
    }
    let pattern = package::read_bounded(&root.join(PATTERN), package::MAX_PATTERN).ok()?;
    let pattern = std::str::from_utf8(&pattern)
        .ok()?
        .trim_end_matches(['\r', '\n']);
    if pattern.is_empty() {
        return None;
    }
    let (regex, sticky) = compile_user_regex(pattern, "").ok()?;
    Some(Component {
        exe,
        matches: Box::new(move |text| regex_test(&regex, sticky, text)),
    })
}

fn store() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| {
        let legacy = std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join("extensions").join("editor-jump")));
        Mutex::new(Store::open(
            crate::app_data_dir().join("extensions").join("editor-jump"),
            legacy,
        ))
    })
}

pub fn installed() -> Option<Installed> {
    store().lock().ok()?.installed
}

fn modify(f: impl FnOnce(&mut Store) -> io::Result<()>) -> io::Result<()> {
    let _running = RUNNING
        .try_lock()
        .map_err(|_| io::Error::other("请等待本次编辑器跳转结束后再试"))?;
    let mut store = store()
        .lock()
        .map_err(|_| io::Error::other("无法读取扩展状态"))?;
    f(&mut store)
}

pub fn set_enabled(enabled: bool) -> io::Result<()> {
    modify(|store| store.set_enabled(enabled))
}

pub fn uninstall() -> io::Result<()> {
    modify(Store::uninstall)
}

pub fn entry(config: &ConfigFile, shortcut: &str, selection: &str) -> Option<ToolbarEntry> {
    if shortcut != DRAG_SHORTCUT
        || selection.len() > 8192
        || config
            .shortcuts
            .get(shortcut)
            .is_some_and(|group| group.disabled || group.mode != ExecutionMode::Toolbar)
    {
        return None;
    }
    let store = store().try_lock().ok()?;
    if !(store.active()?.matches)(selection) {
        return None;
    }
    Some(ToolbarEntry {
        rule: Rule {
            id: ACTION.into(),
            action: ACTION.into(),
            shortcut: shortcut.into(),
            icon: Some("go_to_location".into()),
            ..Rule::default()
        },
        label: TITLE.into(),
    })
}

pub fn editor_label(path: &Path) -> Option<&'static str> {
    match path.file_name()?.to_str()?.to_ascii_lowercase().as_str() {
        "code.exe" | "code - insiders.exe" | "vscodium.exe" => Some("VS Code / VSCodium"),
        "devenv.exe" => Some("Visual Studio（仅行号）"),
        "notepad++.exe" => Some("Notepad++"),
        "subl.exe" | "sublime_text.exe" => Some("Sublime Text"),
        _ => None,
    }
}

#[derive(serde::Serialize)]
struct Request<'a> {
    selection: &'a str,
    origin: Option<(isize, String)>,
    project_path: &'a str,
    editor_path: &'a str,
    editor_auto_select: bool,
}

fn invoke(request: Request<'_>) -> io::Result<Option<i32>> {
    let exe = store()
        .lock()
        .ok()
        .and_then(|store| store.active().map(|item| item.exe.clone()))
        .ok_or(io::ErrorKind::NotFound)?;
    let bytes = serde_json::to_vec(&request)?;
    if bytes.len() > 65_536 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut child = Command::new(exe)
        .arg("--jump-v1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child.stdin.take().expect("piped stdin").write_all(&bytes);
    let status = child.wait()?;
    written?;
    Ok(status.code())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_extension_and_enabled_state_when_host_is_replaced() -> io::Result<()> {
        let outer = package::Stage::new(&std::env::temp_dir())?;
        let root = outer.path().join("user-data").join("editor-jump");
        let old_host = outer.path().join("old-host");
        let new_host = outer.path().join("new-host");
        let result = (|| {
            std::fs::create_dir(&old_host)?;
            std::fs::write(old_host.join(EXE), b"legacy helper")?;
            std::fs::write(old_host.join(PATTERN), br"\.rs:\d+")?;
            let mut old = Store::open(root.clone(), Some(old_host.clone()));
            assert!(old.installed.unwrap().legacy);
            assert!((old.active().unwrap().matches)("main.rs:42"));
            old.set_enabled(false)?;
            let mut upgraded = Store::open(root.clone(), Some(new_host));
            assert_eq!(
                upgraded.installed,
                Some(Installed {
                    enabled: false,
                    legacy: false
                })
            );
            assert!(upgraded.active().is_none());
            assert_eq!(
                std::fs::read(root.join("payload").join(EXE))?,
                b"legacy helper"
            );
            upgraded.set_enabled(true)?;
            let mut reopened = Store::open(root.clone(), Some(old_host.clone()));
            assert!((reopened.active().unwrap().matches)("main.rs:42"));
            reopened.uninstall()?;
            std::fs::write(old_host.join(EXE), b"old helper")?;
            std::fs::write(old_host.join(PATTERN), br"\.rs:\d+")?;
            assert!(Store::open(root.clone(), Some(old_host.clone()))
                .installed
                .is_none());
            reopened.write_payload(b"new helper", br"\.rs:\d+", true, false)?;
            assert!(Store::open(root, None).active().is_some());
            Ok(())
        })();
        // The test only creates files beneath this uniquely owned directory.
        let _ = std::fs::remove_dir_all(outer.path());
        result
    }
}

fn notice(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONINFORMATION, MB_OK, MB_TOPMOST,
    };
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            crate::wide(message).as_ptr(),
            crate::wide(TITLE).as_ptr(),
            MB_OK | MB_TOPMOST | MB_ICONINFORMATION,
        );
    }
}

pub fn start(
    selection: String,
    origin: Option<(isize, String)>,
    config: Arc<ConfigFile>,
    stats: Arc<crate::actions::ActionStats>,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("editor-jump".into())
        .spawn(move || {
            let Ok(_guard) = RUNNING.try_lock() else {
                return;
            };
            let editor_auto_select = config.settings.automatically_select_editor();
            let request = Request {
                selection: &selection,
                origin,
                project_path: &config.settings.editor_project_path,
                // An older helper still interprets an empty path as automatic.
                editor_path: if editor_auto_select {
                    ""
                } else {
                    &config.settings.editor_code_path
                },
                editor_auto_select,
            };
            match invoke(request) {
                Ok(Some(0)) => {
                    stats.actions_ok.fetch_add(1, Ordering::Relaxed);
                }
                Ok(Some(4)) => {}
                other => {
                    stats.actions_failed.fetch_add(1, Ordering::Relaxed);
                    match other {
                        Ok(Some(1)) => (), // the extension already displayed the specific error
                        Ok(Some(3)) => {
                            crate::config_dialog::open_editor_jump_settings();
                        }
                        Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                        _ => notice(
                            "无法运行编辑器跳转扩展。请在扩展设置中检查状态，必要时重新安装。",
                        ),
                    }
                }
            }
        })
        .map(|_| ())
}
