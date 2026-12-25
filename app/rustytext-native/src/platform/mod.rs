//! Windows selection capture for T09.
//!
//! Order of operations (see `TextGO-Rust重写交接文档.md` §6.1):
//! 1. UI Automation `TextPattern` on the focused element (`uia.rs`).
//! 2. If that fails or returns empty text and `forceGetSelection` is enabled,
//!    back up every clipboard format, clear, synthesize Ctrl+C, wait for new
//!    text, read it and restore the backup (`clipboard.rs`).
//!
//! No selected text or clipboard content is ever logged. Errors are exposed as
//! a stable [`SelectionErrorKind`] code plus a non-sensitive detail string.

pub mod browser;
pub mod clipboard;
pub mod session;
pub mod uia;

use std::fmt;
use std::time::Instant;

use rustytext_core::selection::{
    should_try_clipboard_fallback, FallbackWaitBudget, SelectionErrorKind, FALLBACK_MIN_WAIT_MS,
    FALLBACK_WAIT_STEP_MS,
};

use windows::core::PWSTR;
use windows::Win32::Foundation::{HWND, MAX_PATH};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, GetForegroundWindow, GetWindowThreadProcessId, LoadCursorW, CURSORINFO,
    CURSOR_SHOWING, IDC_IBEAM,
};

/// Size of the Windows selection screen rectangle, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionBounds {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

#[allow(dead_code)] // used by toolbar placement in T11
impl SelectionBounds {
    pub fn width(&self) -> f64 {
        self.right - self.left
    }

    pub fn height(&self) -> f64 {
        self.bottom - self.top
    }
}

/// Which path produced the captured text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionSource {
    Uia,
    ClipboardFallback,
}

impl SelectionSource {
    pub fn code(self) -> &'static str {
        match self {
            Self::Uia => "uia",
            Self::ClipboardFallback => "clipboard",
        }
    }
}

/// Log-safe selection error. `detail` must never contain selected text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionError {
    pub kind: SelectionErrorKind,
    pub detail: String,
}

impl SelectionError {
    pub fn new(kind: SelectionErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    pub fn code(&self) -> &'static str {
        self.kind.code()
    }
}

impl fmt::Display for SelectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.code(), self.detail)
    }
}

impl std::error::Error for SelectionError {}

pub type Result<T> = std::result::Result<T, SelectionError>;

/// Caller-controlled options for [`capture_selection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionOptions {
    /// `Settings.forceGetSelection` from the dedicated config.
    pub force_get_selection: bool,
    /// Upper bound for the clipboard fallback wait, in milliseconds.
    pub wait_ms: u32,
    /// Clipboard poll interval in milliseconds.
    pub poll_interval_ms: u32,
    /// True when the selection was triggered by a mouse gesture; the fallback
    /// then avoids releasing modifiers the user may still be holding.
    pub mouse_triggered: bool,
}

/// Smallest accepted fallback wait; longer/shorter values are clamped.
pub const MIN_WAIT_MS: u32 = 50;
/// Largest accepted fallback wait; longer values are clamped.
pub const MAX_WAIT_MS: u32 = 5000;
/// Smallest accepted poll interval.
pub const MIN_POLL_INTERVAL_MS: u32 = 1;
/// Largest accepted poll interval.
pub const MAX_POLL_INTERVAL_MS: u32 = 100;

impl Default for SelectionOptions {
    fn default() -> Self {
        Self {
            force_get_selection: true,
            wait_ms: rustytext_core::selection::FALLBACK_INITIAL_WAIT_MS,
            poll_interval_ms: rustytext_core::selection::FALLBACK_POLL_INTERVAL_MS,
            mouse_triggered: false,
        }
    }
}

impl SelectionOptions {
    /// Clamps caller-supplied timing parameters to safe bounds.
    pub fn sanitized(&self) -> Self {
        Self {
            wait_ms: self.wait_ms.clamp(MIN_WAIT_MS, MAX_WAIT_MS),
            poll_interval_ms: self
                .poll_interval_ms
                .clamp(MIN_POLL_INTERVAL_MS, MAX_POLL_INTERVAL_MS),
            ..*self
        }
    }
}

/// Result of one successful selection capture.
#[derive(Debug, Clone)]
pub struct PlatformSelection {
    /// The selected text. Never log this field.
    pub text: String,
    /// Screen rectangle reported by UI Automation; `None` for clipboard fallback.
    pub bounds: Option<SelectionBounds>,
    pub source: SelectionSource,
    /// Foreground window captured when the request started.
    pub source_window: Option<isize>,
    /// Executable path of the foreground window at request time, when readable.
    pub source_app: Option<String>,
    pub elapsed_ms: u64,
}

/// Handle of the cursor currently shown on screen, when readable. Used only
/// for log-safe diagnostics (never compared against system cursors here).
pub fn cursor_handle() -> Option<usize> {
    unsafe {
        let mut info: CURSORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
        if GetCursorInfo(&mut info).is_err() || info.flags != CURSOR_SHOWING {
            return None;
        }
        Some(info.hCursor.0 as usize)
    }
}

/// True when the system cursor is the I-beam text cursor (reference
/// `platform::is_ibeam_cursor`). Used by the mouse gesture detector.
pub fn is_ibeam_cursor() -> bool {
    unsafe {
        let mut info: CURSORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
        if GetCursorInfo(&mut info).is_err() {
            return false;
        }
        if info.flags != CURSOR_SHOWING {
            return false;
        }
        match LoadCursorW(None, IDC_IBEAM) {
            Ok(ibeam) => info.hCursor == ibeam,
            Err(_) => false,
        }
    }
}

/// Enables Per-Monitor-V2 DPI awareness early in `main` so hook points, UIA
/// rectangles and native windows all use physical pixels consistently.
pub fn set_process_dpi_aware() -> bool {
    use windows_sys::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) != 0 }
}

/// Monitor under a physical screen point with its DPI scale factor.
pub fn monitor_for_point(x: i32, y: i32) -> Option<rustytext_core::toolbar::MonitorInfo> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        if hmon.is_null() {
            return None;
        }
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut info) == 0 {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = if dx >= 48 { dx as f64 / 96.0 } else { 1.0 };
        Some(rustytext_core::toolbar::MonitorInfo {
            rect: rustytext_core::toolbar::Rect {
                left: info.rcMonitor.left,
                top: info.rcMonitor.top,
                right: info.rcMonitor.right,
                bottom: info.rcMonitor.bottom,
            },
            scale,
        })
    }
}

/// Opens a URL or path with the system default handler (ShellExecuteW).
pub fn open_target(target: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let target = target.trim();
    if target.is_empty() {
        return false;
    }
    let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let target_wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let result = ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target_wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
        (result as isize) > 32
    }
}

/// Opens a URL in a specific browser, falling back to the system default when
/// `browser` is empty.
pub fn open_target_in_browser(
    target: &str,
    browser: &str,
) -> std::result::Result<(), browser::BrowserOpenError> {
    if browser.trim().is_empty() {
        return if open_target(target) {
            Ok(())
        } else {
            Err(browser::BrowserOpenError::LaunchFailed)
        };
    }
    browser::open_target_in_browser(target, browser)
}

/// Current physical cursor position (used as the anchor for keyboard
/// shortcut triggered selections where there is no mouse release point).
pub fn cursor_pos() -> Option<rustytext_core::gesture::Point> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }
        .ok()
        .map(|_| rustytext_core::gesture::Point::new(point.x as f64, point.y as f64))
}

/// Foreground window handle at the moment of the call (captured once, before
/// any popup or toolbar can steal focus).
pub fn foreground_window() -> Option<isize> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        None
    } else {
        Some(hwnd.0 as isize)
    }
}

/// True when `window` belongs to this process (settings window, toolbar or
/// result popup). Selection gestures starting inside our own windows must not
/// trigger capture, while gestures in other apps keep working even when the
/// settings window is open in the background.
pub fn window_belongs_to_current_process(window: isize) -> bool {
    if window == 0 {
        return false;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(HWND(window as *mut _), Some(&mut pid));
    }
    pid != 0 && pid == unsafe { GetCurrentProcessId() }
}

/// Activates `hwnd` and waits until Windows confirms it owns the foreground.
/// The result popup calls this before synthesizing Ctrl+V so the paste lands
/// in the application that originally owned the selection. Retries for up to
/// 500 ms because foreground activation can be briefly deferred.
pub fn focus_window(hwnd: isize) -> bool {
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindow, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };

    if hwnd == 0 {
        return false;
    }
    let target = HWND(hwnd as *mut _);
    unsafe {
        if !IsWindow(Some(target)).as_bool() {
            return false;
        }
        if IsIconic(target).as_bool() {
            let _ = ShowWindow(target, SW_RESTORE);
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            let _ = SetForegroundWindow(target);
            if GetForegroundWindow() == target {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Hands focus back to the source window (when known) and pastes the clipboard
/// over its current selection. Used by the "直接替换" output mode after the
/// result text has been written to the clipboard.
pub fn paste_into_window(source_window: Option<isize>) -> std::result::Result<(), &'static str> {
    if let Some(hwnd) = source_window.filter(|window| *window != 0) {
        if !focus_window(hwnd) {
            return Err("focus_failed");
        }
    }
    clipboard::send_paste_keys().map_err(|_| "paste_failed")
}

/// Returns the process's resident working-set pages to the OS. Called after
/// the on-demand GPUI settings window closes and the process is back in the
/// lightweight tray loop: the GPUI runtime leaves platform state behind, so
/// without this trim the idle working set stays several megabytes above the
/// tray baseline. Private commit is unchanged; pages are faulted back in on
/// demand the next time they are touched.
pub fn trim_working_set() {
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        K32EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Normalized executable path for the process owning `hwnd`.
pub fn app_id_for_window(hwnd: isize) -> Option<String> {
    if hwnd == 0 {
        return None;
    }
    unsafe {
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        // Owned handle wrapper released through `CloseHandle`.
        let process = windows::core::Owned::new(process);
        let mut buffer = vec![0u16; MAX_PATH as usize];
        let mut size = buffer.len() as u32;
        QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
        .ok()?;
        if size == 0 {
            return None;
        }
        let raw = String::from_utf16(&buffer[..size as usize]).ok()?;
        let path = std::path::Path::new(&raw);
        let normalized = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        Some(
            normalized
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_string(),
        )
    }
}

/// Captures the current selection: UI Automation first, clipboard fallback on
/// eligible failures when enabled by configuration.
pub fn capture_selection(options: &SelectionOptions) -> Result<PlatformSelection> {
    let options = options.sanitized();
    let started = Instant::now();
    let source_window = foreground_window();
    let source_app = source_window.and_then(app_id_for_window);

    let uia_failure = match uia::capture_selection() {
        Ok(selection) if !selection.text.is_empty() => {
            return Ok(PlatformSelection {
                text: selection.text,
                bounds: selection.bounds,
                source: SelectionSource::Uia,
                source_window,
                source_app,
                elapsed_ms: elapsed_ms(started),
            });
        }
        Ok(_) => SelectionError::new(
            SelectionErrorKind::EmptySelection,
            "UI Automation returned empty selection text",
        ),
        Err(err) => err,
    };
    finish_with_fallback(uia_failure, &options, started, source_window, source_app)
}

fn finish_with_fallback(
    uia_failure: SelectionError,
    options: &SelectionOptions,
    started: Instant,
    source_window: Option<isize>,
    source_app: Option<String>,
) -> Result<PlatformSelection> {
    if !should_try_clipboard_fallback(uia_failure.kind, options.force_get_selection) {
        return Err(uia_failure);
    }

    let budget =
        FallbackWaitBudget::new(options.wait_ms, FALLBACK_MIN_WAIT_MS, FALLBACK_WAIT_STEP_MS);
    let request = clipboard::FallbackRequest {
        max_wait_ms: budget.current_ms(),
        poll_interval_ms: options.poll_interval_ms,
        release_modifiers: !options.mouse_triggered,
    };
    let text = clipboard::capture_selection_via_clipboard(&request).map_err(|clip_err| {
        // Keep the original UI Automation failure visible in the detail while
        // classifying by the fallback failure code.
        SelectionError::new(
            clip_err.kind,
            format!("uia={} ({})", uia_failure.kind.code(), clip_err.detail),
        )
    })?;

    Ok(PlatformSelection {
        text,
        bounds: None,
        source: SelectionSource::ClipboardFallback,
        source_window,
        source_app,
        elapsed_ms: elapsed_ms(started),
    })
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u64::MAX as u128) as u64
}

/// Test/probe helper: runs only the clipboard fallback path.
pub fn capture_selection_via_clipboard_probe(mouse_triggered: bool) -> Result<(String, u64)> {
    let started = Instant::now();
    let request = clipboard::FallbackRequest {
        max_wait_ms: rustytext_core::selection::FALLBACK_INITIAL_WAIT_MS,
        poll_interval_ms: rustytext_core::selection::FALLBACK_POLL_INTERVAL_MS,
        release_modifiers: !mouse_triggered,
    };
    let text = clipboard::capture_selection_via_clipboard(&request)?;
    Ok((text, elapsed_ms(started)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_options_match_reference_timing() {
        let opts = SelectionOptions::default();
        assert!(opts.force_get_selection);
        assert_eq!(opts.wait_ms, 1000);
        assert_eq!(opts.poll_interval_ms, 5);
        assert!(!opts.mouse_triggered);
        assert_eq!(opts.sanitized(), opts);
    }

    #[test]
    fn sanitize_clamps_wait_and_poll_bounds() {
        let low = SelectionOptions {
            wait_ms: 0,
            poll_interval_ms: 0,
            ..SelectionOptions::default()
        }
        .sanitized();
        assert_eq!(low.wait_ms, MIN_WAIT_MS);
        assert_eq!(low.poll_interval_ms, MIN_POLL_INTERVAL_MS);

        let high = SelectionOptions {
            wait_ms: u32::MAX,
            poll_interval_ms: u32::MAX,
            ..SelectionOptions::default()
        }
        .sanitized();
        assert_eq!(high.wait_ms, MAX_WAIT_MS);
        assert_eq!(high.poll_interval_ms, MAX_POLL_INTERVAL_MS);

        let edge = SelectionOptions {
            wait_ms: MAX_WAIT_MS,
            poll_interval_ms: MAX_POLL_INTERVAL_MS,
            ..SelectionOptions::default()
        }
        .sanitized();
        assert_eq!(
            edge,
            SelectionOptions {
                wait_ms: MAX_WAIT_MS,
                poll_interval_ms: MAX_POLL_INTERVAL_MS,
                ..SelectionOptions::default()
            }
        );
    }

    #[test]
    fn password_failure_is_not_replaced_by_fallback() {
        let err = SelectionError::new(SelectionErrorKind::PasswordField, "password input");
        let start = Instant::now();
        let result = finish_with_fallback(
            err.clone(),
            &SelectionOptions::default(),
            start,
            Some(1),
            Some("C:\\Windows\\notepad.exe".into()),
        );
        let got = result.unwrap_err();
        assert_eq!(got.kind, SelectionErrorKind::PasswordField);
        assert_eq!(got.code(), "password_field");
    }

    #[test]
    fn disabled_fallback_preserves_uia_failure_code() {
        let err = SelectionError::new(SelectionErrorKind::NoSelection, "no range");
        let opts = SelectionOptions {
            force_get_selection: false,
            ..SelectionOptions::default()
        };
        let got = finish_with_fallback(err.clone(), &opts, Instant::now(), None, None).unwrap_err();
        assert_eq!(got.kind, SelectionErrorKind::NoSelection);
    }

    #[test]
    fn selection_error_display_is_log_safe() {
        let err = SelectionError::new(SelectionErrorKind::AccessDenied, "0x80070005");
        let text = format!("{err}");
        assert_eq!(text, "access_denied: 0x80070005");
    }

    #[test]
    fn app_id_for_invalid_window_is_none() {
        assert_eq!(app_id_for_window(0), None);
    }

    #[test]
    fn focus_window_rejects_null_handles() {
        assert!(!focus_window(0));
    }
}
