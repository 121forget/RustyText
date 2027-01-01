#![windows_subsystem = "windows"]
#![allow(clippy::missing_safety_doc)]

mod action_icons;
mod actions;
mod ai;
mod autostart;
mod config_cell;
mod config_dialog;
mod credential_store;
mod deeplink;
mod editor_jump;
mod history;
mod hooks;
mod installed_apps;
// OCR 组件处于 P0 实施中：probe/language_summary 等接口即将被探测与诊断使用。
#[allow(dead_code)]
mod ocr;
mod platform;
mod preset;
mod result_popup;
mod script;
mod support;
mod theme;
mod third_party_extensions;
mod toolbar;
mod toolbar_icons;
mod toolbar_surface;
mod tray_menu;
mod ui;
mod worker;

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustytext_core::config::{validate_config, CURRENT_SCHEMA_VERSION};
use rustytext_core::model::{AppearanceMode, ConfigFile, Settings};
use rustytext_core::stability::{self, SceneEvent};

use windows::core::PCWSTR;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM,
    LRESULT, WPARAM,
};
use windows_sys::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN,
};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
    DispatchMessageW, FindWindowW, GetMessageW, GetSystemMetrics, GetWindowThreadProcessId,
    IsIconic, LoadCursorW, LoadIconW, LoadImageW, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassW, SendMessageTimeoutW, SetForegroundWindow, SetTimer, ShowWindow,
    TranslateMessage, IDC_ARROW, IDI_APPLICATION, IMAGE_ICON, LR_LOADFROMFILE, MB_ICONERROR, MB_OK,
    MSGF_MENU, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, SMTO_ABORTIFHUNG,
    SW_RESTORE, SW_SHOWNORMAL, WM_APP, WM_CLOSE, WM_COMMAND, WM_COPYDATA, WM_DESTROY, WM_DRAWITEM,
    WM_ENTERIDLE, WM_HOTKEY, WM_LBUTTONUP, WM_MEASUREITEM, WM_POWERBROADCAST, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_THEMECHANGED, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
};

const APP_NAME: &str = "RustyText";
const APP_ID: &str = "top.xylitol.rustytext";
// Defined as (NIN_SELECT | NINF_KEY) in shellapi.h; not in windows-sys.
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
/// An earlier development build used a misspelled product identity.
const MISNAMED_APP_ID: &str = "top.xylitol.rustytxet";
/// Pre-rename configuration folder. Seeded into `APP_ID` once on first run so
/// existing settings, credentials and history survive the rename.
const LEGACY_APP_ID: &str = "top.xylitol.textgo.native";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const SINGLE_INSTANCE_MUTEX: &str = "Local\\RustyText-SingleInstance";
const TRAY_CLASS: &str = "RustyTextTrayWindow";
/// Icon resource id compiled by `build.rs` (`1 ICON "app.ico"`). Both the tray
/// and gpui-kit's Windows backend load icon resource `1`.
pub(crate) const APP_ICON_RESOURCE: u16 = 1;
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_TOOLBAR_EVENT: u32 = WM_APP + 2;
/// Wake-up only: AI session state is pulled from the process-owned engine.
const WM_AI_EVENT: u32 = WM_APP + 3;
const WM_OPEN_SETTINGS: u32 = WM_APP + 4;
/// OCR session wake-up: the tray loop starts (or restarts) the capture session.
pub const WM_OCR_TRIGGER: u32 = WM_APP + 5;
/// OCR hotkey re-registration request, posted from any thread and executed on
/// the tray thread (RegisterHotKey must run on the window-owning thread).
pub const WM_OCR_RELOAD_HOTKEY: u32 = WM_APP + 6;
const COPYDATA_DEEPLINK: usize = 0x5254_0001;
const MAX_DEEPLINK_IPC_BYTES: usize = 8192;

const CMD_OPEN_SETTINGS: u32 = 1001;
const CMD_TOGGLE_ENABLED: u32 = 1002;
const CMD_EXIT: u32 = 1003;
const CMD_TOGGLE_FULLSCREEN_SAVING: u32 = 1004;
/// Tray command: start the screenshot-to-text OCR session.
const CMD_OCR_CAPTURE: u32 = 1008;
/// `RegisterHotKey` id for the OCR capture shortcut on the tray window.
pub const OCR_HOTKEY_ID: i32 = 1;
const APPEARANCE_COMMANDS: [(u32, AppearanceMode, &str); 3] = [
    (1005, AppearanceMode::System, "主题 · 跟随系统"),
    (1006, AppearanceMode::Light, "主题 · 浅色"),
    (1007, AppearanceMode::Dark, "主题 · 深色"),
];
/// Timer IDs on the tray window: 1 = smoke exit, 2 = low-frequency scene poll.
const TIMER_EXIT: usize = 1;
const TIMER_SCENE: usize = 2;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Diagnostic switches are the only invocations that intentionally print to a
/// console. Everything else (double-click, Run key, protocol link) is a tray
/// session and must not leave a command window behind.
fn args_need_console(args: &[String]) -> bool {
    args.iter()
        .any(|arg| (arg.starts_with("--") && arg != autostart::ARG) || arg == "-V" || arg == "-h")
}

/// A GUI executable starts without a console. Diagnostics can reuse the
/// caller's existing console; never allocate one or replace redirected output.
fn attach_diagnostic_console() {
    unsafe {
        let has_output = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
            .into_iter()
            .any(|stream| {
                let handle = GetStdHandle(stream);
                !handle.is_null() && handle != INVALID_HANDLE_VALUE
            });
        if !has_output {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Load the embedded RustyText application icon (resource ID 1).
fn load_app_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    let hinstance = unsafe { GetModuleHandleW(null_mut()) };
    let icon = unsafe { LoadIconW(hinstance, APP_ICON_RESOURCE as usize as *const u16) };
    if icon.is_null() {
        unsafe { LoadIconW(null_mut(), IDI_APPLICATION) }
    } else {
        icon
    }
}

/// Resolve the tray icon: a user-selected `.ico` file when it exists and loads,
/// otherwise the icon embedded in the executable. The boolean marks handles
/// owned by us (loaded from file) and therefore requiring `DestroyIcon`.
fn load_configured_app_icon(
    settings: &Settings,
) -> (windows_sys::Win32::UI::WindowsAndMessaging::HICON, bool) {
    type HICON = windows_sys::Win32::UI::WindowsAndMessaging::HICON;
    if !settings.app_icon_path.is_empty() {
        let path = std::path::Path::new(&settings.app_icon_path);
        if path.is_file() {
            let name = wide(&settings.app_icon_path);
            let loaded =
                unsafe { LoadImageW(null_mut(), name.as_ptr(), IMAGE_ICON, 0, 0, LR_LOADFROMFILE) };
            if !loaded.is_null() {
                return (loaded as HICON, true);
            }
        }
    }
    (load_app_icon(), false)
}

/// Files that carry user state across the rename. The diagnostic log is
/// deliberately left behind so the new identity folder starts clean.
const LEGACY_MIGRATED_FILES: [&str; 3] = ["config.json", "secrets.dat", "history.json"];

/// Seed the current identity folder from previous RustyText or TextGO-native
/// data on first run. Existing data under `target` is never overwritten.
fn migrate_legacy_app_data(base: &Path, target: &Path) {
    if target.exists() {
        return;
    }
    for legacy_id in [MISNAMED_APP_ID, LEGACY_APP_ID] {
        let legacy = base.join(legacy_id);
        if !legacy.is_dir() {
            continue;
        }
        let mut created = false;
        for name in LEGACY_MIGRATED_FILES {
            let src = legacy.join(name);
            if !src.is_file() {
                continue;
            }
            if !created {
                if std::fs::create_dir_all(target).is_err() {
                    return;
                }
                created = true;
            }
            let _ = std::fs::copy(&src, target.join(name));
        }
        if created {
            return;
        }
    }
}

fn app_data_dir() -> PathBuf {
    let base = match std::env::var_os("APPDATA") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from("."),
    };
    let dir = base.join(APP_ID);
    migrate_legacy_app_data(&base, &dir);
    dir
}

fn config_path() -> PathBuf {
    app_data_dir().join("config.json")
}

struct AppState {
    config: ConfigFile,
    config_path: PathBuf,
    log_path: PathBuf,
    /// Shared snapshot every long-lived component reads from. Replaced in
    /// place when the settings window saves, so shortcuts, rules, custom
    /// recognitions and actions take effect without a restart.
    config_cell: Option<config_cell::ConfigCell>,
    tray_hwnd: isize,
    tray_icon: isize,
    /// Handle of a user-supplied icon that must be destroyed on replacement.
    custom_icon: Option<isize>,
    tray_added: bool,
    open_settings_requested: bool,
    open_extensions_requested: bool,
    settings_open: bool,
    settings_hwnd: isize,
    settings_theme: Option<tokio::sync::watch::Sender<AppearanceMode>>,
    pending_install_url: Option<String>,
    settings_deeplink_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    settings_auto_close_ms: Option<u32>,
    settings_cycles_remaining: u32,
    exiting: bool,
    runtime: Option<Runtime>,
    ai_engine: Option<Arc<ai::AiEngine>>,
    toolbar_shared: Option<Arc<toolbar::ToolbarShared>>,
    toolbar_requests: Arc<actions::ToolbarRequests>,
    action_stats: Arc<actions::ActionStats>,
    toolbar: Option<toolbar::ToolbarController>,
    toolbar_smoke: bool,
    smoke_foreground: Option<isize>,
    history: Option<Arc<history::HistoryHandle>>,
    scripts: Option<Arc<script::ScriptRunner>>,
    matcher_support: Option<Arc<support::AppMatcherSupport>>,
    /// Owned by the tray UI thread: scene policy and the last fullscreen probe.
    scene: stability::SceneTracker,
    scene_diag: Option<platform::session::FullscreenDiag>,
    scene_wts_registered: bool,
}

// Win32 handles are only touched on the UI thread; the state is guarded by a mutex
// so that WndProc and the menu handlers can share it.
unsafe impl Send for AppState {}

static STATE: OnceLock<Mutex<AppState>> = OnceLock::new();

fn with_state<R>(f: impl FnOnce(&mut AppState) -> R) -> R {
    let mut guard = STATE
        .get_or_init(|| {
            Mutex::new(AppState {
                config: ConfigFile::default(),
                config_path: config_path(),
                log_path: app_data_dir().join("native.log"),
                config_cell: None,
                tray_hwnd: 0,
                tray_icon: 0,
                custom_icon: None,
                tray_added: false,
                open_settings_requested: false,
                open_extensions_requested: false,
                settings_open: false,
                settings_hwnd: 0,
                settings_theme: None,
                pending_install_url: None,
                settings_deeplink_tx: None,
                settings_auto_close_ms: None,
                settings_cycles_remaining: 0,
                exiting: false,
                runtime: None,
                ai_engine: None,
                toolbar_shared: None,
                toolbar_requests: actions::ToolbarRequests::new(),
                action_stats: Arc::new(actions::ActionStats::default()),
                toolbar: None,
                toolbar_smoke: false,
                smoke_foreground: None,
                history: None,
                scripts: None,
                matcher_support: None,
                scene: stability::SceneTracker::new(true, true),
                scene_diag: None,
                scene_wts_registered: false,
            })
        })
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

fn append_log(path: &Path, message: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(file, "unix={now} version={VERSION} {message}");
    }
}

/// Process-wide log path so components without `AppState` access (hook and
/// worker threads) can append safe diagnostic lines. Unset in unit tests.
static PROCESS_LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

fn init_process_log(path: PathBuf) {
    let _ = PROCESS_LOG_PATH.set(path);
}

/// Appends one log-safe diagnostic line (never selection text or clipboard
/// contents). No-op when the process log has not been initialized.
pub fn log_event(message: &str) {
    if let Some(path) = PROCESS_LOG_PATH.get() {
        append_log(path, message);
    }
}

/// Background gesture pipeline owned by the process: shared flags, bounded
/// queue, hook thread and selection worker. Dropping/stopping it unhooks input
/// and closes the worker queue; the worker thread is never joined on exit so a
/// stuck UI Automation call cannot block shutdown.
struct Runtime {
    flags: Arc<worker::RuntimeFlags>,
    shared: Arc<worker::PipelineShared>,
    hooks: Option<hooks::HooksHandle>,
    worker: Option<worker::WorkerHandle>,
    hook_status: hooks::HookStatus,
    toolbar_shared: Arc<toolbar::ToolbarShared>,
    ai: Arc<ai::AiEngine>,
}

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    fn start(
        config: &ConfigFile,
        config_cell: config_cell::ConfigCell,
        log_path: &Path,
        toolbar_shared: Arc<toolbar::ToolbarShared>,
        requests: Arc<actions::ToolbarRequests>,
        action_stats: Arc<actions::ActionStats>,
        ai_engine: Arc<ai::AiEngine>,
        scripts: Arc<script::ScriptRunner>,
        history: Arc<history::HistoryHandle>,
        support: Box<dyn rustytext_core::matcher::MatcherSupport + Send>,
        tray_hwnd: Arc<AtomicIsize>,
    ) -> Option<Self> {
        let flags = Arc::new(worker::RuntimeFlags::new(config.settings.enabled));
        let shared =
            worker::PipelineShared::new(worker::DEFAULT_QUEUE_CAPACITY, Arc::clone(&flags));
        let notify_hwnd = Arc::clone(&tray_hwnd);
        let notify: actions::Notifier = Arc::new(move || {
            let hwnd = notify_hwnd.load(Ordering::SeqCst);
            if hwnd != 0 {
                // Wake the tray message loop; the request itself lives in the
                // latest-only mailbox.
                unsafe {
                    let _ = PostMessageW(hwnd as HWND, WM_TOOLBAR_EVENT, 0, 0);
                }
            }
        });
        let sink = actions::ActionSink::with_config_cell(
            config_cell,
            requests,
            notify,
            Box::new(actions::PlatformOps),
            action_stats,
        )
        .with_ai(Arc::clone(&ai_engine))
        .with_support(support)
        .with_scripts(scripts)
        .with_history(history);
        let worker = match worker::spawn_worker(
            Arc::clone(&shared),
            worker::WorkerSettings::from_settings(&config.settings),
            Box::new(worker::PlatformBackend),
            Box::new(sink),
        ) {
            Ok(handle) => handle,
            Err(err) => {
                append_log(log_path, &format!("worker start failed: {err}"));
                return None;
            }
        };
        let hook_config = hooks::HooksConfig::from_config(config);
        let keyboard_shortcuts = hook_config.keyboard_shortcuts.len();
        let invalid_shortcuts = hook_config.invalid_shortcuts;
        let (hooks, hook_status) = match hooks::start_hooks(
            Arc::clone(&shared),
            hook_config,
            Some(Arc::clone(&toolbar_shared)),
        ) {
            Ok(handle) => {
                let status = handle.status();
                (Some(handle), status)
            }
            Err(err) => {
                append_log(log_path, &format!("hooks start failed: {err}"));
                (None, hooks::HookStatus::default())
            }
        };
        append_log(
            log_path,
            &format!(
                "runtime ready hooks_mouse={} hooks_keyboard={} queue_capacity={} keyboard_shortcuts={} invalid_shortcuts={}",
                hook_status.mouse,
                hook_status.keyboard,
                worker::DEFAULT_QUEUE_CAPACITY,
                keyboard_shortcuts,
                invalid_shortcuts
            ),
        );
        Some(Self {
            flags,
            shared,
            hooks,
            worker: Some(worker),
            hook_status,
            toolbar_shared,
            ai: ai_engine,
        })
    }

    fn set_enabled(&self, enabled: bool) {
        self.flags.set_enabled(enabled);
        if !enabled {
            self.shared.cancel();
            self.toolbar_shared
                .request_hide(toolbar::HideReason::Disabled);
        }
        // Policy (T12): disabling shortcuts or hiding the toolbar does not
        // cancel an AI response that is already streaming; only explicit
        // cancel/retry/new prompt/process shutdown does.
    }

    /// Drops queued/in-flight selections and hides the toolbar when moving
    /// into a state that must not surface stale results (e.g. opening the
    /// settings window). Gesture handling itself stays enabled so selections
    /// in other apps keep working while the settings window is open.
    fn cancel_and_hide_toolbar(&self) {
        self.shared.cancel();
        self.toolbar_shared
            .request_hide(toolbar::HideReason::OpenSettings);
    }

    /// Applies the complete system scene bitmask. Transitions invalidate
    /// queued and in-flight jobs in both directions: nothing captured during
    /// a fullscreen/session pause may surface after recovery.
    fn set_system_reasons(&self, reasons: rustytext_core::stability::PauseReasons) {
        if self.flags.system_reasons() == reasons {
            return;
        }
        self.flags.set_system_reasons(reasons);
        self.shared.cancel();
        // Policy (T12): a scene pause never cancels an AI response that is
        // already streaming; only explicit cancel/shutdown does.
    }

    fn cancel(&self) {
        self.shared.cancel();
    }

    /// Applies a saved configuration to the running pipeline. The hook thread
    /// re-derives its gesture policy and keyboard shortcut table in place (no
    /// unhook/rehook gap), and the worker picks up capture options and the
    /// blacklist from its next job. Returns the number of keyboard shortcut
    /// groups now registered, or `None` when no hook thread is running.
    fn reload(&self, config: &ConfigFile) -> Option<usize> {
        if let Some(worker) = self.worker.as_ref() {
            worker.update_settings(worker::WorkerSettings::from_settings(&config.settings));
        }
        hooks::reload_config(config)
    }

    fn shutdown(&mut self) {
        self.cancel();
        self.toolbar_shared
            .request_hide(toolbar::HideReason::Shutdown);
        if let Some(hooks) = self.hooks.take() {
            hooks.stop();
        }
        if let Some(worker) = self.worker.take() {
            worker.stop();
        }
        self.ai.shutdown();
    }
}

fn tray_tooltip() -> String {
    APP_NAME.to_string()
}

fn set_notify_icon(hwnd: HWND, icon: isize, add: bool) -> bool {
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = 1;
    if !add {
        return unsafe { Shell_NotifyIconW(NIM_DELETE, &data) } != 0;
    }
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = WM_TRAY_CALLBACK;
    data.hIcon = icon as windows_sys::Win32::UI::WindowsAndMessaging::HICON;
    let tip = wide(&tray_tooltip());
    let copy_len = tip.len().saturating_sub(1).min(data.szTip.len() - 1);
    data.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
    if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } == 0 {
        return false;
    }
    // The shell can reject version 4 and still retain the icon. Accept both
    // modern and legacy callbacks rather than treating that as an add failure.
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
    true
}

fn sync_tray_visibility(added: &mut bool, visible: bool, apply: impl FnOnce(bool) -> bool) -> bool {
    if *added != visible {
        if !apply(visible) {
            return false;
        }
        *added = visible;
    }
    true
}

fn refresh_system_tray(state: &mut AppState) -> bool {
    let visible = state.config.settings.show_in_system_tray;
    let hwnd = state.tray_hwnd as HWND;
    let icon = state.tray_icon;
    let ok = sync_tray_visibility(&mut state.tray_added, visible, |add| {
        set_notify_icon(hwnd, icon, add)
    });
    if !ok {
        append_log(
            &state.log_path,
            &format!("tray visibility update failed visible={visible}"),
        );
    }
    ok
}

fn refresh_tray_tip(state: &mut AppState) {
    if !state.tray_added {
        return;
    }
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = state.tray_hwnd as HWND;
    data.uID = 1;
    data.uFlags = NIF_TIP | NIF_SHOWTIP;
    let tip = wide(&tray_tooltip());
    let copy_len = tip.len().saturating_sub(1).min(data.szTip.len() - 1);
    data.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}

/// Re-resolve and apply the tray icon after a settings save.
fn refresh_tray_icon(state: &mut AppState) {
    type HICON = windows_sys::Win32::UI::WindowsAndMessaging::HICON;
    let (icon, owned) = load_configured_app_icon(&state.config.settings);
    if let Some(old) = state.custom_icon.take() {
        unsafe { DestroyIcon(old as HICON) };
    }
    state.tray_icon = icon as isize;
    state.custom_icon = owned.then_some(icon as isize);
    if !state.tray_added {
        return;
    }
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = state.tray_hwnd as HWND;
    data.uID = 1;
    data.uFlags = NIF_ICON;
    data.hIcon = icon;
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}

fn hide_reason_for_scene(event: SceneEvent) -> Option<toolbar::HideReason> {
    match event {
        SceneEvent::FullscreenEntered | SceneEvent::FullscreenSavingEnabled => {
            Some(toolbar::HideReason::Fullscreen)
        }
        SceneEvent::SessionLocked => Some(toolbar::HideReason::SessionLocked),
        SceneEvent::PowerSuspended => Some(toolbar::HideReason::PowerSuspended),
        _ => None,
    }
}

/// Single mutation point for scene events: updates the policy, applies the
/// resulting bitmask to the shared worker flags, hides the toolbar and writes
/// a log-safe transition record. Win32 handles/geometry are logged, never text.
fn apply_scene(mutate: impl FnOnce(&mut stability::SceneTracker) -> SceneEvent) -> SceneEvent {
    let (event, reasons, fullscreen, diag) = with_state(|state| {
        let event = mutate(&mut state.scene);
        (
            event,
            state.scene.reasons(),
            state.scene.is_fullscreen(),
            state.scene_diag,
        )
    });
    if event == SceneEvent::None {
        return event;
    }
    let diag_text = match diag {
        Some(d) => format!(
            "hwnd=0x{:X} style=0x{:X} exstyle=0x{:X} monitor=({},{},{},{}) dpi={} virtual={}",
            d.hwnd,
            d.style,
            d.ex_style,
            d.monitor_left,
            d.monitor_top,
            d.monitor_right,
            d.monitor_bottom,
            d.dpi_x,
            d.covers_virtual_desktop as u8
        ),
        None => "none".into(),
    };
    with_state(|state| {
        if let Some(runtime) = state.runtime.as_ref() {
            runtime.set_system_reasons(reasons);
        }
        if !reasons.is_empty() {
            if let Some(reason) = hide_reason_for_scene(event) {
                if let Some(shared) = state.toolbar_shared.as_ref() {
                    shared.request_hide(reason);
                }
            }
        }
        append_log(
            &state.log_path,
            &format!(
                "scene event={} reasons={} fullscreen={} diag={}",
                event.code(),
                reasons.bits(),
                fullscreen as u8,
                diag_text
            ),
        );
    });
    event
}

/// Low-frequency timer callback on the tray thread. Repeated identical
/// observations produce no event and no log line.
fn poll_fullscreen_scene() {
    let diag = platform::session::foreground_fullscreen();
    let observed = diag.is_some();
    with_state(|state| state.scene_diag = diag);
    apply_scene(|scene| scene.on_fullscreen_observed(observed));
    // WTS notification registration can fail in some sessions; the same 1 s
    // timer also reads the authoritative session lock flag as a fallback.
    if let Some(locked) = platform::session::session_locked() {
        apply_scene(|scene| scene.on_session_locked_polled(locked));
    }
}

fn handle_deep_link(link: deeplink::DeepLink) {
    match link {
        deeplink::DeepLink::OpenSettings => request_open_settings(),
        deeplink::DeepLink::Install { url } => {
            append_log(
                &app_data_dir().join("native.log"),
                &format!("deep link install url={url}"),
            );
            let delivered = with_state(|state| {
                state
                    .settings_deeplink_tx
                    .as_ref()
                    .is_some_and(|tx| tx.send(url.clone()).is_ok())
            });
            if !delivered {
                with_state(|state| state.pending_install_url = Some(url));
            }
            request_open_settings();
        }
    }
}

fn forward_uri_to_running_instance(uri: &str) -> bool {
    let class = wide(TRAY_CLASS);
    let title = wide(APP_NAME);
    let hwnd = unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
    if hwnd.is_null() {
        return false;
    }
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
    if owner == 0 {
        return false;
    }
    let mut wide_uri: Vec<u16> = uri.encode_utf16().collect();
    wide_uri.push(0);
    let mut cds = COPYDATASTRUCT {
        dwData: COPYDATA_DEEPLINK,
        cbData: (wide_uri.len() * std::mem::size_of::<u16>()) as u32,
        lpData: wide_uri.as_mut_ptr() as *mut core::ffi::c_void,
    };
    let mut result: usize = 0;
    unsafe {
        AllowSetForegroundWindow(owner);
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            0,
            &mut cds as *mut COPYDATASTRUCT as LPARAM,
            SMTO_ABORTIFHUNG,
            3000,
            &mut result,
        );
    }
    result != 0
}

fn request_open_settings() {
    let hwnd = with_state(|state| {
        if state.exiting {
            return 0;
        }
        if !state.settings_open {
            state.open_settings_requested = true;
        }
        state.settings_hwnd
    }) as HWND;
    if !hwnd.is_null() {
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }
}

fn open_config_folder() {
    let dir = app_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let verb = wide("open");
    let target = wide(&dir.to_string_lossy());
    unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

fn toggle_enabled_with_result() -> Result<bool, String> {
    // Do not show a modal message box while holding the state lock: the message
    // box pumps window messages, which can re-enter WndProc.
    let result = with_state(|state| {
        state.config.settings.enabled = !state.config.settings.enabled;
        let enabled = state.config.settings.enabled;
        match credential_store::save_config_secure(&state.config_path, &state.config) {
            Ok(()) => {
                append_log(&state.log_path, &format!("toggle enabled={enabled}"));
                Ok(enabled)
            }
            Err(err) => {
                append_log(&state.log_path, &format!("toggle save failed: {err}"));
                Err(err)
            }
        }
    });
    if let Ok(enabled) = &result {
        with_state(|state| {
            state.scene.set_enabled(*enabled);
            if let Some(runtime) = state.runtime.as_ref() {
                runtime.set_enabled(*enabled);
            }
        });
    }
    with_state(refresh_tray_tip);
    result
}

fn toggle_enabled() {
    if let Err(err) = toggle_enabled_with_result() {
        let text = wide(&format!("保存配置失败：{err}"));
        let title = wide(APP_NAME);
        let hwnd = with_state(|state| state.tray_hwnd);
        unsafe {
            MessageBoxW(
                hwnd as HWND,
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            )
        };
    }
}

/// T15: the fullscreen power-saving switch is independent from the main
/// on/off switch. Toggling it off while a fullscreen window is active restores
/// capture immediately; toggling it on re-applies the pause.
fn toggle_fullscreen_saving() {
    let result = with_state(|state| {
        state.config.settings.fullscreen_power_saving =
            !state.config.settings.fullscreen_power_saving;
        let enabled = state.config.settings.fullscreen_power_saving;
        match credential_store::save_config_secure(&state.config_path, &state.config) {
            Ok(()) => {
                append_log(
                    &state.log_path,
                    &format!("fullscreen_power_saving={enabled}"),
                );
                Ok(enabled)
            }
            Err(err) => {
                append_log(
                    &state.log_path,
                    &format!("fullscreen_power_saving save failed: {err}"),
                );
                Err(err)
            }
        }
    });
    if let Ok(enabled) = result {
        apply_scene(|scene| scene.set_fullscreen_power_saving(enabled));
    }
}

/// Called by the gpui-kit settings view: validate, atomically persist with
/// DPAPI-protected credentials, update process state and apply the new
/// configuration to every long-lived component.
///
/// Shortcuts, rules, custom recognitions/actions, provider credentials, the
/// blacklist and toolbar placement take effect immediately: the shared config
/// cell is replaced, the hook thread re-derives its gesture policy and
/// keyboard shortcut table in place, and the worker reads fresh capture
/// settings from its next job. An AI response that is already streaming keeps
/// the provider it resolved when it started and is never cancelled here.
fn save_config_from_ui(mut config: ConfigFile) -> Result<(), String> {
    config.schema_version = CURRENT_SCHEMA_VERSION;
    let issues = validate_config(&config);
    if !issues.is_empty() {
        let summary = issues
            .iter()
            .take(6)
            .map(|issue| format!("{}：{}", issue.path, issue.message))
            .collect::<Vec<_>>()
            .join("；");
        return Err(format!("配置校验失败：{summary}"));
    }
    let enabled = config.settings.enabled;
    let hide_on_scroll = config.settings.toolbar_hide_on_scroll;
    let history_limit = config.settings.history_size;
    let fullscreen_saving = config.settings.fullscreen_power_saving;
    let (keyboard_shortcuts, hooks_running) =
        with_state(|state| -> Result<(Option<usize>, bool), String> {
            autostart::save_with_setting(config.settings.auto_start, || {
                credential_store::save_config_secure(&state.config_path, &config)
            })?;
            let appearance_changed =
                state.config.settings.appearance_mode != config.settings.appearance_mode;
            let icon_changed = state.config.settings.app_icon_path != config.settings.app_icon_path;
            state.config = config;
            let snapshot = Arc::new(state.config.clone());
            if let Some(cell) = state.config_cell.as_ref() {
                cell.store(snapshot);
            }
            state.scene.set_enabled(enabled);
            if let Some(history) = state.history.as_ref() {
                history.set_limit(history_limit);
            }
            if let Some(scripts) = state.scripts.as_ref() {
                scripts.apply_settings(&state.config.settings);
            }
            if let Some(runtime) = state.runtime.as_ref() {
                runtime.set_enabled(enabled);
            }
            if let Some(shared) = state.toolbar_shared.as_ref() {
                shared.set_hide_on_scroll(hide_on_scroll);
            }
            if let Some(toolbar) = state.toolbar.as_mut() {
                if !enabled {
                    toolbar.hide(toolbar::HideReason::Disabled);
                }
            }
            // A request planned against the previous rules must not be presented
            // after the save; drop it and hide a toolbar that is already visible.
            let _ = state.toolbar_requests.take();
            if let Some(toolbar) = state.toolbar.as_mut() {
                toolbar.hide(toolbar::HideReason::OpenSettings);
            }
            if appearance_changed {
                refresh_native_appearance(state);
            }
            if icon_changed {
                refresh_tray_icon(state);
            }
            refresh_system_tray(state);
            refresh_tray_tip(state);
            let reloaded = state
                .runtime
                .as_ref()
                .and_then(|runtime| runtime.reload(&state.config));
            Ok((reloaded, state.runtime.is_some()))
        })?;
    // Outside the state lock: it takes the lock itself.
    reload_ocr_hooks();
    append_log(
        &app_data_dir().join("native.log"),
        &format!(
            "settings saved enabled={enabled} fullscreen_power_saving={fullscreen_saving} keyboard_shortcuts={} hooks_running={}",
            keyboard_shortcuts
                .map(|count| count.to_string())
                .unwrap_or_else(|| "none".into()),
            hooks_running as u8
        ),
    );
    apply_scene(|scene| scene.set_fullscreen_power_saving(fullscreen_saving));
    Ok(())
}

fn request_exit() {
    // Collect handles under the lock, then destroy windows outside it.
    // DestroyWindow dispatches WM_DESTROY synchronously; doing that while
    // holding the mutex would deadlock against WndProc.
    let (already, tray_hwnd) = with_state(|state| {
        if state.exiting {
            return (true, 0);
        }
        state.exiting = true;
        if let Some(runtime) = state.runtime.as_ref() {
            runtime.cancel();
        }
        crate::ocr::shutdown();
        if let Some(toolbar) = state.toolbar.as_mut() {
            toolbar.hide(toolbar::HideReason::Shutdown);
        }
        if state.tray_added {
            let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
            data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            data.hWnd = state.tray_hwnd as HWND;
            data.uID = 1;
            unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            state.tray_added = false;
        }
        if let Some(icon) = state.custom_icon.take() {
            unsafe { DestroyIcon(icon as windows_sys::Win32::UI::WindowsAndMessaging::HICON) };
        }
        if state.scene_wts_registered {
            platform::session::unregister_session_notifications(state.tray_hwnd as HWND);
            state.scene_wts_registered = false;
        }
        append_log(&state.log_path, "exit");
        let tray = state.tray_hwnd;
        state.tray_hwnd = 0;
        (false, tray)
    });
    if already {
        return;
    }
    let hooks = with_state(|state| {
        state
            .runtime
            .as_mut()
            .and_then(|runtime| runtime.hooks.take())
    });
    if let Some(hooks) = hooks {
        hooks.stop();
    }
    if tray_hwnd != 0 {
        unsafe { DestroyWindow(tray_hwnd as HWND) };
    }
}

fn set_tray_appearance(mode: AppearanceMode) {
    if let Err(err) = apply_tray_appearance(mode) {
        let text = wide(&format!("保存主题失败：{err}"));
        let title = wide(APP_NAME);
        let hwnd = with_state(|state| state.tray_hwnd) as HWND;
        unsafe { MessageBoxW(hwnd, text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
    }
}

/// Persist and apply an explicit appearance mode; shared by the tray menu and
/// the settings title-bar toggle. Errors are surfaced by the caller.
pub(crate) fn apply_tray_appearance(mode: AppearanceMode) -> Result<(), String> {
    with_state(|state| {
        if state.exiting || state.config.settings.appearance_mode == mode {
            return Ok(());
        }
        let mut updated = state.config.clone();
        updated.settings.appearance_mode = mode;
        credential_store::save_config_secure(&state.config_path, &updated)?;
        if let Some(cell) = &state.config_cell {
            cell.store(Arc::new(updated.clone()));
        }
        state.config = updated;
        refresh_native_appearance(state);
        if let Some(theme) = &state.settings_theme {
            theme.send_replace(mode);
        }
        Ok::<_, String>(())
    })
}

/// Thread-safe: asks the tray thread to re-register the OCR hotkey.
pub fn post_ocr_reload() {
    let hwnd = with_state(|state| state.tray_hwnd);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(hwnd as HWND, WM_OCR_RELOAD_HOTKEY, 0, 0);
        }
    }
}

/// Re-registers the OCR capture hotkey on the tray window. Safe to call any
/// time after the tray window exists; unconditionally called on settings save.
fn reload_ocr_hooks() {
    use rustytext_core::shortcut::{KeyboardShortcut, MOD_ALT as CORE_ALT, MOD_CONTROL as CORE_CTRL, MOD_META as CORE_META, MOD_SHIFT as CORE_SHIFT};

    let (hwnd, raw, active) = with_state(|state| {
        crate::ocr::set_engine(&state.config.settings.ocr_engine);
        (
            state.tray_hwnd,
            state.config.settings.ocr_shortcut.clone(),
            state.config.settings.enabled && crate::ocr::engine_exe().is_some(),
        )
    });
    if hwnd == 0 {
        return;
    }
    // SAFETY: hwnd is our tray window and the id is reserved for the OCR hook.
    unsafe {
        UnregisterHotKey(hwnd as HWND, OCR_HOTKEY_ID);
    }
    crate::ocr::set_fallback_hotkey(0, 0);
    if !active {
        return;
    }
    if raw.trim().is_empty() {
        return;
    }
    let shortcut = match KeyboardShortcut::parse(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            log_event(&format!("ocr hotkey skipped reason=invalid_shortcut err={err}"));
            return;
        }
    };
    let Some(vk) = shortcut.vk() else {
        log_event("ocr hotkey skipped reason=no_vk_mapping");
        return;
    };
    // Core modifier bits (META=1 CTRL=2 ALT=4 SHIFT=8) differ from Win32.
    let mut fs_modifiers = 0u32;
    if shortcut.modifiers & CORE_META != 0 {
        fs_modifiers |= MOD_WIN;
    }
    if shortcut.modifiers & CORE_CTRL != 0 {
        fs_modifiers |= MOD_CONTROL;
    }
    if shortcut.modifiers & CORE_ALT != 0 {
        fs_modifiers |= MOD_ALT;
    }
    if shortcut.modifiers & CORE_SHIFT != 0 {
        fs_modifiers |= MOD_SHIFT;
    }
    if fs_modifiers == 0 {
        // A bare key is only accepted for function keys F1–F24 (0x70–0x87);
        // anything else would swallow normal typing.
        if !(0x70..=0x87).contains(&vk) {
            log_event("ocr hotkey skipped reason=bare_non_function_key");
            return;
        }
    }
    // SAFETY: hwnd is our tray window; conflicts simply return false.
    let ok = unsafe { RegisterHotKey(hwnd as HWND, OCR_HOTKEY_ID, fs_modifiers, vk) } != 0;
    if ok {
        crate::ocr::set_fallback_hotkey(0, 0);
    } else {
        // Another process holds this global hotkey (common with bare F12).
        // Fall back to the low-level keyboard hook to still honor the choice.
        crate::ocr::set_fallback_hotkey(vk, u32::from(shortcut.modifiers));
        log_event(&format!(
            "ocr hotkey fallback enabled vk=0x{:02X} mods={}",
            vk, shortcut.modifiers
        ));
    }
    log_event(&format!("ocr hotkey register ok={}", ok as u8));
}

fn handle_command(command: u32) {
    match command {
        CMD_OPEN_SETTINGS => request_open_settings(),
        CMD_TOGGLE_ENABLED => toggle_enabled(),
        CMD_TOGGLE_FULLSCREEN_SAVING => toggle_fullscreen_saving(),
        CMD_OCR_CAPTURE => crate::ocr::request_trigger(),
        CMD_EXIT => request_exit(),
        _ => {
            if let Some((_, mode, _)) = APPEARANCE_COMMANDS.iter().find(|entry| entry.0 == command)
            {
                set_tray_appearance(*mode);
            }
        }
    }
}

fn show_tray_menu(hwnd: HWND) {
    use tray_menu::Item;

    let (enabled, fullscreen_saving, appearance) = with_state(|state| {
        refresh_native_appearance(state);
        let settings = &state.config.settings;
        (
            settings.enabled,
            settings.fullscreen_power_saving,
            settings.appearance_mode,
        )
    });
    let appearance_items = APPEARANCE_COMMANDS.map(|(command, mode, label)| {
        let mut item = Item::command(command, label);
        item.checked = mode == appearance;
        item
    });
    let ocr_ready = crate::ocr::engine_exe().is_some();
    let mut items = vec![
        Item::header(concat!("RustyText v", env!("CARGO_PKG_VERSION"))),
        Item::separator(),
        Item::command(CMD_OPEN_SETTINGS, "打开设置"),
        Item::command(
            CMD_TOGGLE_ENABLED,
            if enabled {
                "暂停划词"
            } else {
                "启用划词"
            },
        ),
    ];
    if ocr_ready {
        items.push(Item::command(CMD_OCR_CAPTURE, "截屏取字"));
    }
    items.extend([
        Item::command(
            CMD_TOGGLE_FULLSCREEN_SAVING,
            if fullscreen_saving {
                "全屏节能：开（点击关闭）"
            } else {
                "全屏节能：关（点击开启）"
            },
        ),
        Item::separator(),
        appearance_items[0],
        appearance_items[1],
        appearance_items[2],
        Item::separator(),
        Item::command(CMD_EXIT, "退出"),
    ]);
    let selected = tray_menu::show(hwnd, &items, theme::native_is_dark());
    if selected != 0 {
        handle_command(selected);
    }
}

fn refresh_native_appearance(state: &mut AppState) {
    if theme::apply_native(state.config.settings.appearance_mode) {
        if let Some(toolbar) = state.toolbar.as_mut() {
            toolbar.refresh_appearance();
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_CALLBACK => {
            let event = (lparam as usize) & 0xFFFF;
            if event == WM_RBUTTONUP as usize {
                show_tray_menu(hwnd);
            } else if event == WM_LBUTTONUP as usize
                || event == NIN_SELECT as usize
                || event == NIN_KEYSELECT as usize
            {
                request_open_settings();
            }
            0
        }
        WM_OPEN_SETTINGS => {
            if wparam == 1 {
                with_state(|state| {
                    if !state.settings_open {
                        state.open_extensions_requested = true;
                    }
                });
            }
            request_open_settings();
            0
        }
        WM_COPYDATA => {
            let cds_ptr = lparam as *const COPYDATASTRUCT;
            if cds_ptr.is_null() {
                return 0;
            }
            let cds = unsafe { &*cds_ptr };
            if cds.dwData != COPYDATA_DEEPLINK || cds.lpData.is_null() {
                return 0;
            }
            let byte_len = cds.cbData as usize;
            if byte_len < 2 || byte_len > MAX_DEEPLINK_IPC_BYTES || byte_len % 2 != 0 {
                return 0;
            }
            let slice =
                unsafe { std::slice::from_raw_parts(cds.lpData as *const u16, byte_len / 2) };
            let text_units = match slice.iter().position(|&c| c == 0) {
                Some(end) => &slice[..end],
                None => slice,
            };
            if let Ok(text) = String::from_utf16(text_units) {
                if let Ok(link) = deeplink::parse_url(&text) {
                    handle_deep_link(link);
                    return 1;
                }
            }
            0
        }
        WM_ENTERIDLE if wparam == MSGF_MENU as usize => {
            tray_menu::frame_active_popup(lparam as HWND);
            0
        }
        WM_MEASUREITEM if lparam != 0 => {
            i32::from(tray_menu::measure(&mut *(lparam as *mut _))) as LRESULT
        }
        WM_DRAWITEM if lparam != 0 => i32::from(tray_menu::draw(&*(lparam as *const _))) as LRESULT,
        WM_COMMAND => {
            handle_command((wparam & 0xFFFF) as u32);
            0
        }
        WM_TOOLBAR_EVENT => {
            // Wake-up for both loops: the tray loop calls this on its next
            // iteration, while the GPUI settings loop only dispatches window
            // messages, so present the request here as well.
            service_pending_toolbar();
            0
        }
        WM_AI_EVENT => {
            with_state(|state| {
                if !state.exiting {
                    if let Some(toolbar) = state.toolbar.as_mut() {
                        toolbar.refresh_ai_result();
                    }
                }
            });
            0
        }
        WM_OCR_TRIGGER => {
            crate::ocr::trigger();
            0
        }
        WM_OCR_RELOAD_HOTKEY => {
            reload_ocr_hooks();
            0
        }
        WM_HOTKEY if wparam == OCR_HOTKEY_ID as usize => {
            crate::ocr::trigger();
            0
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED if wparam == 0 => {
            with_state(|state| {
                if state.config.settings.appearance_mode
                    == rustytext_core::model::AppearanceMode::System
                {
                    refresh_native_appearance(state);
                }
            });
            0
        }
        WM_CLOSE => {
            // Only the tray window is owned here; closing GPUI windows is handled by GPUI.
            let is_tray = with_state(|state| hwnd == state.tray_hwnd as HWND);
            if is_tray {
                request_exit();
            }
            0
        }
        platform::session::WM_WTSSESSION_CHANGE => {
            match wparam as u32 {
                platform::session::WTS_SESSION_LOCK => {
                    // WTS notifications are only an event source. The input
                    // desktop remains the authority so a stale/incorrect flag
                    // cannot pause capture while the session is usable.
                    let locked = platform::session::session_locked().unwrap_or(true);
                    apply_scene(|scene| scene.on_session_locked(locked));
                }
                platform::session::WTS_SESSION_UNLOCK => {
                    let locked = platform::session::session_locked().unwrap_or(false);
                    apply_scene(|scene| scene.on_session_locked(locked));
                }
                _ => {}
            }
            0
        }
        WM_POWERBROADCAST => {
            match wparam as u32 {
                PBT_APMSUSPEND => {
                    apply_scene(|scene| scene.on_power_suspended(true));
                }
                PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC => {
                    apply_scene(|scene| scene.on_power_suspended(false));
                }
                _ => {}
            }
            0
        }
        WM_TIMER => {
            if wparam == TIMER_EXIT {
                request_exit();
            } else if wparam == TIMER_SCENE {
                poll_fullscreen_scene();
            }
            0
        }
        WM_DESTROY => {
            // DestroyWindow is called without holding STATE; a quit message from
            // any destroyed window ends the loop.
            if with_state(|state| hwnd == state.tray_hwnd as HWND) {
                platform::session::unregister_session_notifications(hwnd);
                with_state(|state| state.scene_wts_registered = false);
            }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn register_class(class_name: &str) -> Result<(), String> {
    let hinstance = unsafe { GetModuleHandleW(null()) };
    let mut wc: WNDCLASSW = unsafe { std::mem::zeroed() };
    wc.style = 0;
    wc.lpfnWndProc = Some(wnd_proc);
    wc.hInstance = hinstance;
    wc.hIcon = load_app_icon();
    wc.hCursor = unsafe { LoadCursorW(null_mut(), IDC_ARROW) };
    // RegisterClassW copies the class name, but the buffer must live for the call.
    let class = wide(class_name);
    wc.lpszClassName = class.as_ptr();
    let atom = unsafe { RegisterClassW(&wc) };
    if atom == 0 {
        return Err(format!("RegisterClassW({class_name}) failed: {}", unsafe {
            GetLastError()
        }));
    }
    Ok(())
}

fn create_tray_window() -> Result<HWND, String> {
    let hinstance = unsafe { GetModuleHandleW(null()) };
    let class = wide(TRAY_CLASS);
    let title = wide(APP_NAME);
    let hwnd = unsafe {
        // This message-only/tray host must never become a taskbar button. The
        // visible settings window has WS_EX_APPWINDOW and is the single shell
        // surface users should see while the settings UI is open.
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        )
    };
    if hwnd.is_null() {
        return Err(format!("CreateWindowExW(tray) failed: {}", unsafe {
            GetLastError()
        }));
    }
    Ok(hwnd)
}

fn single_instance_mutex() -> Result<Option<HANDLE>, String> {
    let name = wide(SINGLE_INSTANCE_MUTEX);
    let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(format!("CreateMutexW failed: {}", unsafe {
            GetLastError()
        }));
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe { CloseHandle(handle) };
        return Ok(None);
    }
    Ok(Some(handle))
}

fn notify_running_instance() -> bool {
    let class = wide(TRAY_CLASS);
    let title = wide(APP_NAME);
    let hwnd = unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
    if hwnd.is_null() {
        return false;
    }
    let mut owner = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner == 0 {
            return false;
        }
        // A launch from Explorer can hand its foreground permission to the tray process.
        AllowSetForegroundWindow(owner);
        PostMessageW(hwnd, WM_OPEN_SETTINGS, 0, 0) != 0
    }
}

/// Presents the newest captured selection in the native toolbar. The request
/// is only drained on the UI thread, never in a hook. Called from the tray
/// loop and from `WM_TOOLBAR_EVENT` so toolbars keep working while the GPUI
/// settings window owns the message loop.
fn service_pending_toolbar() {
    let pending_toolbar = with_state(|state| {
        if state.exiting
            || state
                .runtime
                .as_ref()
                .is_some_and(|runtime| !runtime.flags.system_reasons().is_empty())
        {
            // Scene pause invalidated these requests; they must not be
            // presented after recovery (historical stale-result bug).
            return None;
        }
        state.toolbar_requests.take()
    });
    let Some(request) = pending_toolbar else {
        return;
    };
    let outcome = with_state(|state| -> Result<(), String> {
        if state.toolbar.is_none() {
            let shared = state
                .toolbar_shared
                .clone()
                .ok_or_else(|| "toolbar shared state missing".to_string())?;
            let config = state
                .config_cell
                .clone()
                .ok_or_else(|| "config cell missing".to_string())?;
            let mut controller = toolbar::ToolbarController::with_config_cell(
                shared,
                config,
                Arc::clone(&state.action_stats),
            );
            if let Some(ai) = state.ai_engine.as_ref() {
                controller = controller.with_ai(Arc::clone(ai));
            }
            if let Some(scripts) = state.scripts.as_ref() {
                controller = controller.with_scripts(Arc::clone(scripts));
            }
            if let Some(history) = state.history.as_ref() {
                controller = controller.with_history(Arc::clone(history));
            }
            state.toolbar = Some(controller);
        }
        if let Some((title, text, source)) = request.result_popup {
            return state
                .toolbar
                .as_mut()
                .expect("toolbar controller")
                .show_result_text(
                    &title,
                    text,
                    source,
                    request.trigger_pos,
                    request.source_window,
                );
        }
        if let Some((title, draft)) = request.pending_prompt {
            return state
                .toolbar
                .as_mut()
                .expect("toolbar controller")
                .show_pending_prompt(&title, draft, request.trigger_pos, request.source_window);
        }
        let item_count = request.entries.len();
        let generation = request.generation;
        let rect = state
            .toolbar
            .as_mut()
            .expect("toolbar controller")
            .show(request)?;
        let log_path = state.log_path.clone();
        append_log(
            &log_path,
            &format!(
                "toolbar shown generation={} items={} at={},{} size={}x{}",
                generation,
                item_count,
                rect.left,
                rect.top,
                rect.width(),
                rect.height()
            ),
        );
        Ok(())
    });
    let smoke = with_state(|state| state.toolbar_smoke);
    match outcome {
        Ok(()) => {
            if smoke {
                println!("toolbar_shown=ok");
                let info = with_state(|state| {
                    let diag = state
                        .toolbar
                        .as_ref()
                        .and_then(|toolbar| toolbar.window_diag());
                    let before = state.smoke_foreground;
                    let after = platform::foreground_window();
                    (diag, before, after)
                });
                if let Some(diag) = info.0 {
                    println!(
                        "toolbar_rect={},{},{},{}",
                        diag.rect.left, diag.rect.top, diag.rect.right, diag.rect.bottom
                    );
                    println!("toolbar_visible={}", diag.visible as u8);
                    println!("toolbar_noactivate={}", diag.noactivate() as u8);
                    println!("toolbar_topmost={}", diag.topmost() as u8);
                    println!("toolbar_toolwindow={}", diag.toolwindow() as u8);
                }
                println!(
                    "foreground_before={}",
                    info.1
                        .map(|h| format!("0x{h:X}"))
                        .unwrap_or_else(|| "none".into())
                );
                println!(
                    "foreground_after={}",
                    info.2
                        .map(|h| format!("0x{h:X}"))
                        .unwrap_or_else(|| "none".into())
                );
                println!(
                    "foreground_preserved={}",
                    (info.1.is_some() && info.1 == info.2) as u8
                );
            }
        }
        Err(err) => {
            with_state(|state| {
                let log_path = state.log_path.clone();
                append_log(&log_path, &format!("toolbar show failed: {err}"));
            });
            if smoke {
                println!("toolbar_shown=failed");
            }
        }
    }
}

/// Background message loop. GPUI runs only while a settings window is open;
/// closing it returns here, leaving tray, hooks and config state in this loop.
fn run_message_loop() -> i32 {
    let mut msg = unsafe { std::mem::zeroed() };
    loop {
        // Exit requested from inside the GPUI settings loop (its "退出应用"
        // button) destroys the tray window and posts WM_QUIT on that thread;
        // the GPUI loop consumes that WM_QUIT before returning here, so a
        // blocking GetMessageW would never wake up again. Honor the flag
        // directly instead of waiting for another quit message.
        if with_state(|state| state.exiting) {
            break;
        }
        let pending_settings = with_state(|state| {
            if state.exiting || !state.open_settings_requested {
                return None;
            }
            state.open_settings_requested = false;
            state.settings_open = true;
            Some((
                state.config.clone(),
                state.config_path.to_string_lossy().into_owned(),
                state.settings_auto_close_ms,
                state.history.clone(),
                std::mem::take(&mut state.open_extensions_requested),
            ))
        });
        if let Some((config, config_path, auto_close_ms, history, open_extensions)) =
            pending_settings
        {
            with_state(|state| {
                if let Some(toolbar) = state.toolbar.as_mut() {
                    toolbar.hide(toolbar::HideReason::OpenSettings);
                }
                // Drop any selection still queued or in flight when the
                // settings window opens. The running settings window no longer
                // pauses gesture handling globally: gestures originating in
                // other apps keep working and their toolbars are serviced by
                // WM_TOOLBAR_EVENT while the GPUI loop is running.
                let _ = state.toolbar_requests.take();
                if let Some(runtime) = state.runtime.as_ref() {
                    runtime.cancel_and_hide_toolbar();
                }
            });
            let _ = ui::run_settings(ui::SettingsInit {
                config,
                config_path,
                version: VERSION,
                auto_close_ms,
                history,
                open_extensions,
            });
            with_state(|state| {
                state.settings_open = false;
                if state.pending_install_url.is_some() && !state.exiting {
                    state.open_settings_requested = true;
                }
                state.settings_hwnd = 0;
                state.settings_theme = None;
                if state.exiting {
                    state.settings_cycles_remaining = 0;
                } else if state.settings_cycles_remaining > 0 {
                    state.settings_cycles_remaining -= 1;
                    if state.settings_cycles_remaining > 0 {
                        state.open_settings_requested = true;
                    }
                }
            });
            // GPUI leaves platform working-set pages behind once its runtime
            // returns. When we are really back in the tray loop (not chaining
            // another settings window and not exiting), release them so idle
            // memory returns to the tray baseline instead of staying at the
            // post-settings residue.
            if !with_state(|state| state.exiting || state.open_settings_requested) {
                platform::trim_working_set();
            }
            continue;
        }

        service_pending_toolbar();

        let ret = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if ret == 0 || ret == -1 {
            break;
        }
        if !result_popup::handle_dialog_key(&msg) {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    let _ = with_state(|state| state.exiting);
    0
}

enum RunMode {
    Background,
    OpenSettings,
    TraySmoke(u32),
    SettingsSmoke {
        auto_close_ms: u32,
        cycles: u32,
        /// Test-only: stay in the Win32 background loop this long after the last
        /// settings window closes, so post-close resource release can be sampled.
        hold_ms: u32,
    },
    /// Test-only: measures the GPUI runtime without any window.
    UiIdle(u32),
    /// Diagnostic: run hooks + worker for N ms, then print counters.
    HookProbe(u32),
    /// Test-only: show the native toolbar with sample actions for N ms, then
    /// exit. Used to verify visibility, focus retention and screenshots.
    ToolbarSmoke(u32),
}

impl RunMode {
    fn is_smoke(&self) -> bool {
        !matches!(self, RunMode::Background | RunMode::OpenSettings)
    }
}

fn run_background(mode: RunMode, initial_link: Option<deeplink::DeepLink>) -> i32 {
    let is_smoke = mode.is_smoke();
    let deadline = Instant::now() + Duration::from_secs(3);
    let _mutex = loop {
        match single_instance_mutex() {
            Ok(Some(handle)) => break handle,
            Ok(None) if matches!(mode, RunMode::OpenSettings) || initial_link.is_some() => {
                let notified = match &initial_link {
                    Some(link) => forward_uri_to_running_instance(&link.to_uri()),
                    None => notify_running_instance(),
                };
                if notified {
                    return 0;
                }
                // The first process may still be loading config before creating its tray window.
                if Instant::now() >= deadline {
                    if let Some(link) = &initial_link {
                        append_log(
                            &app_data_dir().join("native.log"),
                            &format!("deep link forward failed link={}", link.to_uri()),
                        );
                        notify_running_instance();
                        return 0;
                    }
                    eprintln!("running instance has no reachable tray window");
                    return 1;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                if is_smoke {
                    println!("single_instance=already_running");
                }
                return 0;
            }
            Err(err) => {
                eprintln!("{err}");
                return 1;
            }
        }
    };
    if !is_smoke {
        if let Err(err) = autostart::migrate_legacy_entry() {
            append_log(&app_data_dir().join("native.log"), &err);
        }
    }

    let path = config_path();
    match preset::apply_pending_preset(&path) {
        Ok(Some(outcome)) => append_log(
            &app_data_dir().join("native.log"),
            &format!(
                "preset applied mode={} merged={}",
                outcome.mode, outcome.merged as u8
            ),
        ),
        Ok(None) => {}
        Err(err) => append_log(
            &app_data_dir().join("native.log"),
            &format!("preset skipped reason={err}"),
        ),
    }
    let config = match credential_store::load_config_secure(&path) {
        Ok(config) => config,
        Err(err) => {
            let text = wide(&format!("配置读取失败：{err}"));
            unsafe {
                MessageBoxW(
                    null_mut(),
                    text.as_ptr(),
                    wide(APP_NAME).as_ptr(),
                    MB_OK | MB_ICONERROR,
                )
            };
            return 2;
        }
    };

    theme::apply_native(config.settings.appearance_mode);
    let initial_enabled = config.settings.enabled;
    let initial_saving = config.settings.fullscreen_power_saving;
    with_state(|state| {
        state.config = config;
        state.config_path = path.clone();
        state.scene = stability::SceneTracker::new(initial_enabled, initial_saving);
    });

    if let Err(err) = register_class(TRAY_CLASS) {
        let text = wide(&err);
        unsafe {
            MessageBoxW(
                null_mut(),
                text.as_ptr(),
                wide(APP_NAME).as_ptr(),
                MB_OK | MB_ICONERROR,
            )
        };
        return 3;
    }

    let tray = match create_tray_window() {
        Ok(hwnd) => hwnd,
        Err(err) => {
            let text = wide(&err);
            unsafe {
                MessageBoxW(
                    null_mut(),
                    text.as_ptr(),
                    wide(APP_NAME).as_ptr(),
                    MB_OK | MB_ICONERROR,
                )
            };
            return 3;
        }
    };

    let (icon, owned) = with_state(|state| load_configured_app_icon(&state.config.settings));
    with_state(|state| {
        state.tray_hwnd = tray as isize;
        state.tray_icon = icon as isize;
        state.custom_icon = owned.then_some(icon as isize);
    });

    let tray_ok = with_state(|state| refresh_system_tray(state));
    if !tray_ok {
        eprintln!("tray=failed (Shell_NotifyIconW returned 0)");
        return 4;
    }

    // T15: hidden window receives lock/unlock messages; fullscreen is checked
    // by a 1 s timer instead of input hooks. Neither creates a visible window,
    // so "no window left" never ends the process (historical 7.3 regression).
    let wts_result = platform::session::register_session_notifications(tray);
    let wts_ok = wts_result.is_ok();
    let wts_error = wts_result.err().unwrap_or(0);
    with_state(|state| state.scene_wts_registered = wts_ok);
    unsafe {
        SetTimer(
            tray,
            TIMER_SCENE,
            platform::session::FULLSCREEN_POLL_MS,
            None,
        );
    }
    append_log(
        &app_data_dir().join("native.log"),
        &format!(
            "scene monitoring poll_ms={} wts={} wts_error={}",
            platform::session::FULLSCREEN_POLL_MS,
            wts_ok as u8,
            wts_error
        ),
    );

    let runtime_config = with_state(|state| state.config.clone());
    let runtime_log_path = with_state(|state| state.log_path.clone());
    let config_cell = config_cell::ConfigCell::new(Arc::new(runtime_config.clone()));
    let toolbar_shared =
        toolbar::ToolbarShared::new(runtime_config.settings.toolbar_hide_on_scroll);
    let toolbar_requests = actions::ToolbarRequests::new();
    let action_stats = Arc::new(actions::ActionStats::default());
    let tray_hwnd = Arc::new(AtomicIsize::new(tray as isize));
    let ai_hwnd = Arc::clone(&tray_hwnd);
    let ai_notify: actions::Notifier = Arc::new(move || {
        let hwnd = ai_hwnd.load(Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(hwnd as HWND, WM_AI_EVENT, 0, 0);
            }
        }
    });
    let ai_engine = Arc::new(ai::AiEngine::with_config_cell(
        config_cell.clone(),
        runtime_log_path.clone(),
        ai_notify,
        ai::EngineConfig::default(),
    ));
    let history = Arc::new(history::HistoryHandle::load(
        app_data_dir().join("history.json"),
        runtime_config.settings.history_size,
        runtime_log_path.clone(),
    ));
    let scripts = Arc::new(script::ScriptRunner::from_settings(
        &runtime_config.settings,
    ));
    let matcher_support = Arc::new(support::AppMatcherSupport::with_config_cell(
        config_cell.clone(),
        Arc::clone(&scripts),
    ));
    with_state(|state| {
        state.config_cell = Some(config_cell.clone());
        state.toolbar_shared = Some(Arc::clone(&toolbar_shared));
        state.toolbar_requests = Arc::clone(&toolbar_requests);
        state.action_stats = Arc::clone(&action_stats);
        state.ai_engine = Some(Arc::clone(&ai_engine));
        state.toolbar_smoke = matches!(mode, RunMode::ToolbarSmoke(_));
        state.history = Some(Arc::clone(&history));
        state.scripts = Some(Arc::clone(&scripts));
        state.matcher_support = Some(Arc::clone(&matcher_support));
    });
    let runtime = Runtime::start(
        &runtime_config,
        config_cell,
        &runtime_log_path,
        toolbar_shared,
        toolbar_requests,
        action_stats,
        ai_engine,
        Arc::clone(&scripts),
        Arc::clone(&history),
        Box::new(support::SharedMatcherSupport(Arc::clone(&matcher_support))),
        tray_hwnd,
    );
    with_state(|state| state.runtime = runtime);

    // OCR delivery: recognized text goes straight into the read-only worker
    // pipeline; the closure runs on the OCR session's short-lived UI thread.
    let ocr_shared = with_state(|state| {
        let shared = state.runtime.as_ref().map(|rt| Arc::clone(&rt.shared));
        crate::ocr::set_tray_hwnd(state.tray_hwnd);
        shared
    });
    if let Some(shared) = ocr_shared {
        crate::ocr::set_delivery(Arc::new(move |delivery| {
            shared.submit_ocr_selection(
                worker::OcrSelectionRequest {
                    session_id: delivery.session_id,
                    text: delivery.text,
                    bounds: delivery.bounds,
                    trigger_pos: delivery.trigger_pos,
                    source_app: delivery.source_app,
                },
                hooks::clock_now_ms(),
            );
        }));
    }
    reload_ocr_hooks();

    let (exit_after_ms, idle_ms) = match mode {
        RunMode::Background => (None, None),
        RunMode::OpenSettings => {
            match initial_link {
                Some(link) => handle_deep_link(link),
                None => request_open_settings(),
            }
            (None, None)
        }
        RunMode::TraySmoke(ms) => (Some(ms), None),
        RunMode::SettingsSmoke {
            auto_close_ms,
            cycles,
            hold_ms,
        } => {
            with_state(|state| {
                state.open_settings_requested = true;
                state.settings_auto_close_ms = Some(auto_close_ms);
                state.settings_cycles_remaining = cycles;
            });
            let total = auto_close_ms
                .saturating_mul(cycles)
                .saturating_add(hold_ms)
                .saturating_add(1500);
            (Some(total), None)
        }
        RunMode::UiIdle(ms) => (Some(ms.saturating_add(1500)), Some(ms)),
        RunMode::HookProbe(ms) => (Some(ms), None),
        RunMode::ToolbarSmoke(ms) => {
            with_state(|state| {
                state.toolbar_requests.publish(sample_toolbar_request());
                state.smoke_foreground = platform::foreground_window();
            });
            (Some(ms), None)
        }
    };

    if let Some(ms) = exit_after_ms {
        unsafe { SetTimer(tray, TIMER_EXIT, ms, None) };
        println!("tray=ok");
        println!("single_instance=ok");
        append_log(&app_data_dir().join("native.log"), "smoke started");
    } else {
        append_log(&app_data_dir().join("native.log"), "started");
    }

    let code = if let Some(ms) = idle_ms {
        ui::run_idle(ms)
    } else {
        run_message_loop()
    };
    if matches!(mode, RunMode::HookProbe(_)) {
        print_hook_probe();
    }
    with_state(|state| {
        if let Some(mut toolbar) = state.toolbar.take() {
            toolbar.hide(toolbar::HideReason::Shutdown);
        }
    });
    with_state(|state| {
        if let Some(runtime) = state.runtime.as_mut() {
            runtime.shutdown();
        }
        // Runtime::shutdown already stopped the engine; this is a defensive
        // idempotent cleanup if startup returned early.
        if let Some(ai) = state.ai_engine.as_ref() {
            ai.shutdown();
        }
    });
    if is_smoke {
        println!("smoke=ok");
    }
    code
}

/// Sample request for the test-only `--toolbar-smoke-ms` diagnostic.
fn sample_toolbar_request() -> actions::ToolbarRequest {
    use rustytext_core::model::Rule;
    use rustytext_core::toolbar::ToolbarEntry;
    let entries = vec![
        ToolbarEntry::from_rule(Rule {
            id: "smoke-copy".into(),
            action: "copy".into(),
            ..Default::default()
        }),
        ToolbarEntry::from_rule(Rule {
            id: "smoke-open".into(),
            action: "open_urls".into(),
            ..Default::default()
        }),
    ];
    let overflow = vec![
        ToolbarEntry::from_rule(Rule {
            id: "smoke-reverse".into(),
            action: "reverse".into(),
            clipboard: Some(true),
            ..Default::default()
        }),
        ToolbarEntry::from_rule(Rule {
            id: "smoke-camel".into(),
            action: "camel_case".into(),
            clipboard: Some(true),
            ..Default::default()
        }),
    ];
    let width = unsafe { GetSystemMetrics(0) };
    let height = unsafe { GetSystemMetrics(1) };
    actions::ToolbarRequest {
        generation: 0,
        pending_prompt: None,
        result_popup: None,
        shortcut: "MouseClick+MouseMove".into(),
        selection: "RustyText toolbar smoke sample https://example.com".into(),
        bounds: None,
        ocr_session: None,
        write_back: true,
        trigger_pos: rustytext_core::gesture::Point::new((width / 2) as f64, (height / 3) as f64),
        source_window: None,
        source_app: None,
        entries,
        overflow,
    }
}

/// Prints hook diagnostics without any selection text or clipboard content.
fn print_hook_probe() {
    let info = with_state(|state| {
        state.runtime.as_ref().map(|runtime| {
            (
                runtime.hook_status,
                runtime.shared.snapshot(),
                state.action_stats.snapshot(),
                state
                    .toolbar_shared
                    .as_ref()
                    .and_then(|shared| shared.last_hide_reason())
                    .map(|reason| reason.code()),
                state
                    .ai_engine
                    .as_ref()
                    .map(|engine| engine.stats())
                    .unwrap_or_default(),
                state.scene.counters(),
                state.scene.reasons().bits(),
                state.scene.is_fullscreen(),
                state.scene.fullscreen_power_saving(),
                state.scene_wts_registered,
            )
        })
    });
    let Some((
        status,
        snap,
        action,
        last_hide,
        ai_stats,
        scene_counters,
        scene_reasons,
        scene_fullscreen,
        scene_saving,
        scene_wts,
    )) = info
    else {
        println!("mouse_hook=failed");
        println!("keyboard_hook=failed");
        println!("pipeline=unavailable");
        return;
    };
    println!("mouse_hook={}", if status.mouse { "ok" } else { "failed" });
    println!(
        "keyboard_hook={}",
        if status.keyboard { "ok" } else { "failed" }
    );
    println!("raw_events={}", snap.raw_input_events);
    println!("injected_ignored={}", snap.injected_ignored);
    println!("gestures_detected={}", snap.gestures_detected);
    println!("enqueued={}", snap.enqueued);
    println!("queue_dropped_oldest={}", snap.queue_dropped_oldest);
    println!("jobs_dequeued={}", snap.jobs_dequeued);
    println!("captures_started={}", snap.captures_started);
    println!("delivered={}", snap.delivered);
    println!("capture_failed={}", snap.capture_failed);
    println!("discarded_stale={}", snap.discarded_stale);
    println!("discarded_source_changed={}", snap.discarded_source_changed);
    println!("discarded_disabled={}", snap.discarded_disabled);
    println!("blocked_blacklist={}", snap.blocked_blacklist);
    println!("toolbar_requests={}", action.toolbar_requests);
    println!("plan_skipped={}", action.plan_skipped);
    println!("quiet_actions={}", action.quiet_actions);
    println!("actions_ok={}", action.actions_ok);
    println!("actions_failed={}", action.actions_failed);
    println!("last_skip={}", action.last_skip.unwrap_or("none"));
    println!("last_error={}", action.last_error.unwrap_or("none"));
    println!(
        "last_capture_failure={}",
        action.last_capture_failure.as_deref().unwrap_or("none")
    );
    println!("last_toolbar_hide={}", last_hide.unwrap_or("none"));
    println!("ai_started={}", ai_stats.started);
    println!("ai_completed={}", ai_stats.completed);
    println!("ai_failed={}", ai_stats.failed);
    println!("ai_cancelled={}", ai_stats.cancelled);
    println!("ai_superseded={}", ai_stats.superseded);
    println!("ai_retried={}", ai_stats.retried);
    println!("ai_active={}", ai_stats.active);
    println!("ai_stored={}", ai_stats.stored);
    println!(
        "ai_last_error={}",
        ai_stats.last_error.as_deref().unwrap_or("none")
    );
    println!(
        "last_gesture={}",
        snap.last_gesture.map(|kind| kind.code()).unwrap_or("none")
    );
    println!("shortcuts_detected={}", snap.shortcuts_detected);
    println!("discarded_system_pause={}", snap.discarded_system_pause);
    println!("scene_fullscreen={}", scene_fullscreen as u8);
    println!("scene_fullscreen_saving={}", scene_saving as u8);
    println!("scene_wts_registered={}", scene_wts as u8);
    println!("scene_reasons={}", scene_reasons);
    println!("scene_polls={}", scene_counters.polls);
    println!(
        "scene_fullscreen_entered={}",
        scene_counters.fullscreen_entered
    );
    println!(
        "scene_fullscreen_exited={}",
        scene_counters.fullscreen_exited
    );
    println!("scene_session_locked={}", scene_counters.session_locked);
    println!("scene_session_unlocked={}", scene_counters.session_unlocked);
    println!("scene_power_suspended={}", scene_counters.power_suspended);
    println!("scene_power_resumed={}", scene_counters.power_resumed);
    println!(
        "scene_saving_disabled_while_fullscreen={}",
        scene_counters.saving_disabled_while_fullscreen
    );
    println!("scene_pause_changes={}", scene_counters.pause_changes);
    let (history_stats, script_stats, matcher_stats) = with_state(|state| {
        (
            state.history.as_ref().map(|history| history.stats()),
            state.scripts.as_ref().map(|scripts| scripts.stats()),
            state
                .matcher_support
                .as_ref()
                .map(|support| support.stats()),
        )
    });
    if let Some(stats) = history_stats {
        println!("history_entries={}", stats.entries);
        println!("history_cap={}", stats.cap);
        println!("history_pushed={}", stats.pushed);
        println!("history_save_errors={}", stats.save_errors);
        println!("history_load_error={}", stats.load_error.unwrap_or("none"));
    }
    if let Some(stats) = script_stats {
        println!("scripts_runs={}", stats.runs);
        println!("scripts_succeeded={}", stats.succeeded);
        println!("scripts_missing_runtime={}", stats.missing_runtime);
        println!("scripts_failures={}", stats.failures);
        println!("scripts_timeouts={}", stats.timeouts);
    }
    if let Some(stats) = matcher_stats {
        println!("matcher_natural={}", stats.natural_calls);
        println!("matcher_programming={}", stats.programming_calls);
        println!("matcher_predicate_calls={}", stats.predicate_calls);
        println!("matcher_predicate_true={}", stats.predicate_true);
        println!("matcher_predicate_false={}", stats.predicate_false);
        println!("matcher_predicate_errors={}", stats.predicate_errors);
        println!(
            "matcher_predicate_missing_runtime={}",
            stats.predicate_missing_runtime
        );
        println!("matcher_model_calls={}", stats.model_calls);
    }
}

fn format_bounds(bounds: Option<platform::SelectionBounds>) -> String {
    match bounds {
        Some(b) => format!(
            "some({:.0},{:.0},{:.0},{:.0})",
            b.left, b.top, b.right, b.bottom
        ),
        None => "none".into(),
    }
}

#[derive(Clone, Copy)]
enum ProbeMode {
    Selection,
    Uia,
    Clipboard,
}

impl ProbeMode {
    fn name(self) -> &'static str {
        match self {
            Self::Selection => "selection",
            Self::Uia => "uia",
            Self::Clipboard => "clipboard",
        }
    }
}

/// Diagnostic probe for T09: prints only log-safe metadata (never the selected
/// text or clipboard contents). The delay lets the user focus a target window
/// and select text before capture starts.
fn run_probe(mode: ProbeMode, delay_ms: u32) -> i32 {
    println!("probe={} delay_ms={}", mode.name(), delay_ms);
    if delay_ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(delay_ms as u64));
    }
    match mode {
        ProbeMode::Uia => match platform::uia::capture_selection() {
            Ok(sel) => {
                println!(
                    "uia_probe=ok chars={} bounds={}",
                    sel.text.chars().count(),
                    format_bounds(sel.bounds)
                );
                0
            }
            Err(err) => {
                println!("uia_probe=failed code={} detail={}", err.code(), err.detail);
                1
            }
        },
        ProbeMode::Clipboard => match platform::capture_selection_via_clipboard_probe(true) {
            Ok((text, elapsed_ms)) => {
                println!(
                    "clipboard_probe=ok chars={} elapsed_ms={}",
                    text.chars().count(),
                    elapsed_ms
                );
                0
            }
            Err(err) => {
                println!(
                    "clipboard_probe=failed code={} elapsed_ms_detail={}",
                    err.code(),
                    err.detail
                );
                1
            }
        },
        ProbeMode::Selection => {
            let force_get_selection = credential_store::load_config_secure(&config_path())
                .map(|config| config.settings.force_get_selection)
                .unwrap_or(true);
            let options = platform::SelectionOptions {
                force_get_selection,
                mouse_triggered: true,
                ..platform::SelectionOptions::default()
            };
            match platform::capture_selection(&options) {
                Ok(sel) => {
                    println!(
                        "selection_probe=ok source={} chars={} bounds={} hwnd={} app={} elapsed_ms={}",
                        sel.source.code(),
                        sel.text.chars().count(),
                        format_bounds(sel.bounds),
                        sel.source_window
                            .map(|h| format!("0x{h:X}"))
                            .unwrap_or_else(|| "none".into()),
                        sel.source_app.as_deref().unwrap_or("none"),
                        sel.elapsed_ms
                    );
                    0
                }
                Err(err) => {
                    println!(
                        "selection_probe=failed code={} detail={}",
                        err.code(),
                        err.detail
                    );
                    1
                }
            }
        }
    }
}

fn self_check() -> i32 {
    println!("name={APP_NAME}");
    println!("version={VERSION}");
    println!("app_id={APP_ID}");
    println!("pid={}", std::process::id());
    let path = config_path();
    println!("config_path={}", path.display());
    let config = match credential_store::load_config_secure(&path) {
        Ok(config) => config,
        Err(err) => {
            println!("config_error={err}");
            return 2;
        }
    };
    let issues = validate_config(&config);
    println!("config_valid={}", issues.is_empty());
    for issue in &issues {
        println!("config_issue={} : {}", issue.path, issue.message);
    }
    println!(
        "config_plaintext_secrets={}",
        credential_store::config_file_has_plaintext_secrets(&path)
    );
    println!(
        "secrets_file_present={}",
        credential_store::secrets_path_for(&path).exists()
    );
    println!("credentials_protected=true");
    println!("enabled={}", config.settings.enabled);
    println!("webview2_required=false");

    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) } != 0;
    if ok {
        println!("working_set_bytes={}", counters.WorkingSetSize);
        println!("private_bytes={}", counters.PagefileUsage);
    } else {
        println!("memory_query=failed");
    }
    println!("screen={}x{}", unsafe { GetSystemMetrics(0) }, unsafe {
        GetSystemMetrics(1)
    });
    let display = platform::session::display_summary();
    println!("monitors={}", display.monitors);
    println!(
        "virtual_screen={},{},{}x{}",
        display.virtual_left, display.virtual_top, display.virtual_width, display.virtual_height
    );
    println!("primary_dpi_x={}", display.primary_dpi_x);
    println!(
        "fullscreen_power_saving={}",
        config.settings.fullscreen_power_saving
    );
    println!(
        "input_desktop={}",
        platform::session::input_desktop_name().unwrap_or_else(|| "unavailable".into())
    );
    println!(
        "session_locked={}",
        platform::session::session_locked()
            .map(|locked| locked as u8)
            .map(|v| v.to_string())
            .unwrap_or_else(|| "unknown".into())
    );
    if issues.is_empty() {
        0
    } else {
        2
    }
}

fn print_help() {
    println!("{APP_NAME} {VERSION}");
    println!("Usage:");
    println!("  rustytext                         Open settings and run in the tray");
    println!("  rustytext run | --autostart       Run in the tray without opening settings");
    println!("  rustytext --smoke-ms N            Test the tray and exit after N ms");
    println!("  rustytext --settings-smoke-ms N   Open gpui-kit settings on demand, close after N ms, exit");
    println!(
        "  rustytext --settings-cycles C     With settings smoke: open/close the window C times"
    );
    println!("  rustytext --settings-hold-ms N    With settings smoke: stay in tray N ms after the last close");
    println!("  rustytext --ui-smoke-ms N         Alias of --settings-smoke-ms N");
    println!("  rustytext --ui-idle-ms N          Test-only: GPUI runtime without a window, exits after N ms");
    println!("  rustytext --probe-hooks [ms]      Diagnostic: run hooks + worker for ms, print safe counters");
    println!("  rustytext --toolbar-smoke-ms N    Test-only: show the native toolbar with sample actions for N ms, exit");
    println!("  rustytext --ai-smoke-ms N         Diagnostic: one loopback SSE request through the AI client, exit");
    println!("  rustytext --config-smoke          Diagnostic: secure save/DPAPI/import/export self-test in temp dir");
    println!(
        "  rustytext --history-smoke         Test-only: history cap/reload/log-safety self test"
    );
    println!("  rustytext --self-check            Print diagnostics without creating windows");
    println!(
        "  rustytext --probe-uia [ms]        Diagnostic: capture selection via UI Automation only"
    );
    println!("  rustytext --probe-clipboard [ms]  Diagnostic: clipboard fallback only (backs up/restores)");
    println!(
        "  rustytext --probe-selection [ms]  Diagnostic: UIA then configured clipboard fallback"
    );
    println!(
        "  (probes wait [ms] before capturing; they print metadata only, never selected text)"
    );
    println!("  rustytext --version | --help");
    println!(
        "Config: {} (dedicated schema, never shares settings with other apps)",
        config_path().display()
    );
}

/// Parses `--flag [ms]`; a missing or non-numeric value falls back to 1500 ms.
fn flag_ms(args: &[String], flag: &str) -> Option<u32> {
    args.iter().position(|a| a == flag).map(|index| {
        args.get(index + 1)
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(1500)
    })
}

/// Parses a positive `--flag N`; missing/invalid/zero values fall back to 1.
fn flag_count(args: &[String], flag: &str) -> u32 {
    args.iter()
        .position(|a| a == flag)
        .and_then(|index| args.get(index + 1))
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(1)
}

/// gpui-kit asks Windows for `UISettings` when a settings window opens. WinRT
/// activation requires COM on the calling thread, so the main/tray thread must
/// be an STA before any GPUI window is created. The apartment is intentionally
/// kept for the process lifetime; process exit releases it.
fn init_main_thread_com() {
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    // A different component already initialized this thread; WinRT activation
    // can still work, but the apartment mode cannot be changed here.
    if !hr.is_ok() && hr != RPC_E_CHANGED_MODE {
        append_log(
            &app_data_dir().join("native.log"),
            &format!("com init failed code=0x{:08X}", hr.0 as u32),
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args_need_console(&args) {
        attach_diagnostic_console();
    }
    init_process_log(app_data_dir().join("native.log"));
    init_main_thread_com();
    // Give Explorer and alternate shells a stable identity for taskbar/dock
    // grouping. Without this, GPUI's settings window can be treated as an
    // unrelated app and Magic Vision may hide both the window and tray entry.
    // Keep the shell identity aligned with the executable's version-resource
    // AppUserModelID. Some alternate shells group taskbar/dock items by that
    // property rather than the process-wide fallback used by Explorer.
    let app_user_model_id = wide(APP_ID);
    unsafe {
        if let Err(err) =
            SetCurrentProcessExplicitAppUserModelID(PCWSTR(app_user_model_id.as_ptr()))
        {
            append_log(
                &app_data_dir().join("native.log"),
                &format!(
                    "process app user model id failed code=0x{:08X}",
                    err.code().0 as u32
                ),
            );
        }
    }
    // Per-monitor DPI awareness so hook/UIA coordinates and native windows all
    // use physical pixels. Must run before any window is created.
    let _dpi_aware = platform::set_process_dpi_aware();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{APP_NAME} {VERSION}");
        return;
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return;
    }
    if args.iter().any(|a| a == "--self-check") {
        std::process::exit(self_check());
    }
    if args.iter().any(|a| a == "--config-smoke") {
        std::process::exit(credential_store::run_config_smoke());
    }
    if args.iter().any(|a| a == "--history-smoke") {
        std::process::exit(history::run_smoke());
    }
    if let Some(ms) = flag_ms(&args, "--ai-smoke-ms") {
        std::process::exit(ai::run_smoke(ms));
    }
    for (flag, mode) in [
        ("--probe-uia", ProbeMode::Uia),
        ("--probe-clipboard", ProbeMode::Clipboard),
        ("--probe-selection", ProbeMode::Selection),
    ] {
        if let Some(delay_ms) = flag_ms(&args, flag) {
            std::process::exit(run_probe(mode, delay_ms));
        }
    }
    if args.iter().any(|a| a == "--config-path") {
        println!("{}", config_path().display());
        return;
    }
    let initial_link = match deeplink::from_args(&args) {
        Some(Ok(link)) => Some(link),
        Some(Err(err)) => {
            append_log(
                &app_data_dir().join("native.log"),
                &format!("deep link ignored: {err}"),
            );
            Some(deeplink::DeepLink::OpenSettings)
        }
        None => None,
    };
    let mode = if let Some(ms) = flag_ms(&args, "--probe-hooks") {
        RunMode::HookProbe(ms)
    } else if let Some(ms) = flag_ms(&args, "--toolbar-smoke-ms") {
        RunMode::ToolbarSmoke(ms)
    } else if let Some(ms) = flag_ms(&args, "--smoke-ms") {
        RunMode::TraySmoke(ms)
    } else if let Some(ms) =
        flag_ms(&args, "--settings-smoke-ms").or_else(|| flag_ms(&args, "--ui-smoke-ms"))
    {
        RunMode::SettingsSmoke {
            auto_close_ms: ms,
            cycles: flag_count(&args, "--settings-cycles"),
            hold_ms: flag_ms(&args, "--settings-hold-ms").unwrap_or(0),
        }
    } else if let Some(ms) = flag_ms(&args, "--ui-idle-ms") {
        RunMode::UiIdle(ms)
    } else if args.is_empty() || initial_link.is_some() {
        RunMode::OpenSettings
    } else {
        RunMode::Background
    };
    let code = run_background(mode, initial_link);
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::{
        args_need_console, migrate_legacy_app_data, sync_tray_visibility, APP_ID, LEGACY_APP_ID,
        MISNAMED_APP_ID,
    };

    #[test]
    fn tray_visibility_transitions_apply_once_and_preserve_state_on_failure() {
        let mut added = true;
        let mut calls = Vec::new();
        assert!(sync_tray_visibility(&mut added, true, |add| {
            calls.push(add);
            true
        }));
        assert_eq!(calls, Vec::<bool>::new());

        assert!(sync_tray_visibility(&mut added, false, |add| {
            calls.push(add);
            true
        }));
        assert!(!added);
        assert_eq!(calls, vec![false]);

        assert!(!sync_tray_visibility(&mut added, true, |_| false));
        assert!(
            !added,
            "failed shell call must not claim the icon was added"
        );
    }

    #[test]
    fn console_stays_for_diagnostic_invocations() {
        assert!(args_need_console(&["--version".to_string()]));
        assert!(args_need_console(&["-h".to_string()]));
        assert!(args_need_console(&["--self-check".to_string()]));
    }

    #[test]
    fn console_is_released_for_tray_invocations() {
        assert!(!args_need_console(&[]));
        assert!(!args_need_console(&[super::autostart::ARG.to_string()]));
        assert!(!args_need_console(&["rustytext://open".to_string()]));
    }

    #[test]
    fn legacy_app_data_migrates_once_into_new_identity() {
        let base = std::env::temp_dir().join(format!(
            "rustytext-migrate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let legacy = base.join(LEGACY_APP_ID);
        std::fs::create_dir_all(legacy.join("nested")).unwrap();
        std::fs::write(legacy.join("config.json"), "{}").unwrap();
        std::fs::write(legacy.join("secrets.dat"), b"secret").unwrap();
        std::fs::write(legacy.join("history.json"), "[]").unwrap();
        std::fs::write(legacy.join("native.log"), "old log").unwrap();
        std::fs::write(legacy.join("nested").join("skip.txt"), "x").unwrap();

        let target = base.join(APP_ID);
        migrate_legacy_app_data(&base, &target);
        assert_eq!(
            std::fs::read_to_string(target.join("config.json")).unwrap(),
            "{}"
        );
        assert_eq!(
            std::fs::read(target.join("secrets.dat")).unwrap(),
            b"secret"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("history.json")).unwrap(),
            "[]"
        );
        // The diagnostic log and unrelated files are not carried over.
        assert!(!target.join("native.log").exists());
        assert!(!target.join("nested").exists());

        // Existing data under the new identity is never overwritten.
        std::fs::write(target.join("config.json"), "{\"new\":true}").unwrap();
        migrate_legacy_app_data(&base, &target);
        assert_eq!(
            std::fs::read_to_string(target.join("config.json")).unwrap(),
            "{\"new\":true}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn misspelled_rustytext_identity_migrates_user_data() {
        let base = std::env::temp_dir().join(format!(
            "rustytext-misspelled-migrate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let legacy = base.join(MISNAMED_APP_ID);
        let target = base.join(APP_ID);
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("config.json"), "{\"schemaVersion\":1}").unwrap();
        std::fs::write(legacy.join("secrets.dat"), b"encrypted test data").unwrap();
        std::fs::write(legacy.join("history.json"), "[]").unwrap();
        std::fs::write(legacy.join("native.log"), "old log").unwrap();

        migrate_legacy_app_data(&base, &target);

        assert_eq!(
            std::fs::read_to_string(target.join("config.json")).unwrap(),
            "{\"schemaVersion\":1}"
        );
        assert_eq!(
            std::fs::read(target.join("secrets.dat")).unwrap(),
            b"encrypted test data"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("history.json")).unwrap(),
            "[]"
        );
        assert!(!target.join("native.log").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
