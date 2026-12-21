//! System-scene detection for T15: foreground fullscreen windows, session
//! lock/unlock and power suspend/resume.
//!
//! The tray window owns all of this. Fullscreen is checked by a low-frequency
//! timer (1 s) rather than a hook, using only lightweight user32/GDI calls;
//! no window titles, selected text or clipboard data are read. Session and
//! power notifications arrive as window messages from Windows.

use windows_sys::Win32::Foundation::{GetLastError, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSRegisterSessionNotification, WTSSessionInfoEx,
    WTSUnRegisterSessionNotification, WTSINFOEXW, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK,
};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_READOBJECTS, UOI_NAME,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetSystemMetrics, GetWindowLongW,
    GetWindowRect, GetWindowThreadProcessId, GWL_STYLE, SM_CMONITORS, SM_CXSCREEN,
    SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    WS_CAPTION,
};

/// Low-frequency fullscreen poll period. A long fullscreen session costs one
/// transition, not one event per poll.
pub const FULLSCREEN_POLL_MS: u32 = 1000;

/// `WM_WTSSESSION_CHANGE` and the two codes we handle. The WTS constants are
/// not exported by windows-sys, so they are declared here with their stable
/// Win32 values.
pub const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
pub const WTS_SESSION_LOCK: u32 = 0x07;
pub const WTS_SESSION_UNLOCK: u32 = 0x08;

/// A fullscreen window has no caption and covers its monitor. Overlay windows
/// from screen composition/recording tools can also be borderless, so layered,
/// no-activate and tool-window styles are excluded to avoid false pauses.
const EX_OVERLAY_BITS: u32 = 0x0008_0000 // WS_EX_LAYERED
    | 0x0800_0000 // WS_EX_NOACTIVATE
    | 0x0000_0080 // WS_EX_TOOLWINDOW
    | 0x0000_0020; // WS_EX_TRANSPARENT

fn is_fullscreen_candidate(style: u32, ex_style: u32) -> bool {
    style & WS_CAPTION == 0 && ex_style & EX_OVERLAY_BITS == 0
}

/// Geometry + style evidence for a detected fullscreen foreground window.
/// Contains no window title or process command line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FullscreenDiag {
    pub hwnd: isize,
    pub style: u32,
    pub ex_style: u32,
    pub monitor_left: i32,
    pub monitor_top: i32,
    pub monitor_right: i32,
    pub monitor_bottom: i32,
    pub dpi_x: u32,
    /// True when the window also covers the whole virtual desktop (all monitors).
    pub covers_virtual_desktop: bool,
}

/// Pure geometry check. Physical coordinates are signed so monitors placed to
/// the left/above the primary monitor (negative coordinates) work correctly.
fn covers(outer: &RECT, inner: &RECT) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

/// True when the foreground window is a borderless window covering its
/// monitor. Own windows (tray/toolbar) and the shell/desktop never count.
pub fn foreground_fullscreen() -> Option<FullscreenDiag> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() || hwnd == GetDesktopWindow() || hwnd == GetShellWindow() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid as *mut u32);
        if pid != 0 && pid == GetCurrentProcessId() {
            return None;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongW(hwnd, -20) as u32; // GWL_EXSTYLE
        if !is_fullscreen_candidate(style, ex_style) {
            return None;
        }
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return None;
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() {
            return None;
        }
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        if !covers(&rect, &info.rcMonitor) {
            return None;
        }
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);

        let virtual_rect = RECT {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            right: GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        };
        Some(FullscreenDiag {
            hwnd: hwnd as isize,
            style,
            ex_style,
            monitor_left: info.rcMonitor.left,
            monitor_top: info.rcMonitor.top,
            monitor_right: info.rcMonitor.right,
            monitor_bottom: info.rcMonitor.bottom,
            dpi_x: if dpi_x >= 48 { dpi_x } else { 96 },
            covers_virtual_desktop: covers(&rect, &virtual_rect),
        })
    }
}

/// Registers the hidden tray window for lock/unlock notifications. Failure is
/// reported with its Win32 error code and the 1 s WTS state poll remains the
/// fallback detection path.
pub fn register_session_notifications(hwnd: HWND) -> Result<(), u32> {
    unsafe {
        if WTSRegisterSessionNotification(hwnd, 0) != 0 {
            Ok(())
        } else {
            Err(GetLastError())
        }
    }
}

/// Desktop names used while the workstation is locked or the screen saver is
/// active. These are fixed Win32 desktop names; comparison is case-insensitive
/// so a localized/custom build cannot bypass the pause.
fn locked_from_input_desktop(name: &str) -> bool {
    name.eq_ignore_ascii_case("Winlogon") || name.eq_ignore_ascii_case("Screen-saver")
}

/// Reads the name of the desktop currently receiving input. A locked
/// workstation switches the input desktop to `Winlogon` (or `Screen-saver`),
/// which is a more reliable observation than WTS session flags in automated
/// and service-like sessions. Returns `None` when the desktop cannot be
/// opened or queried.
pub fn input_desktop_name() -> Option<String> {
    unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            return None;
        }
        let mut needed = 0u32;
        // The first call is expected to fail with ERROR_INSUFFICIENT_BUFFER;
        // only the reported byte count is consumed here.
        let _ = GetUserObjectInformationW(desktop, UOI_NAME, std::ptr::null_mut(), 0, &mut needed);
        let words = ((needed as usize / 2) + 1).max(1);
        let mut buffer = vec![0u16; words];
        let ok = GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            buffer.as_mut_ptr() as *mut std::ffi::c_void,
            (buffer.len() * 2) as u32,
            &mut needed,
        );
        CloseDesktop(desktop);
        if ok == 0 {
            return None;
        }
        let len = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..len]))
    }
}

/// Fallback only: reads the WTS session flag when the input desktop cannot be
/// queried. `WTSSessionInfoEx.SessionFlags == WTS_SESSIONSTATE_LOCK` means the
/// workstation is locked. Returns `None` when WTS is unavailable.
fn wts_session_locked() -> Option<bool> {
    unsafe {
        let mut buffer: windows_sys::core::PWSTR = std::ptr::null_mut();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(
            std::ptr::null_mut(),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        ) == 0
            || buffer.is_null()
            || bytes as usize != std::mem::size_of::<WTSINFOEXW>()
        {
            if !buffer.is_null() {
                WTSFreeMemory(buffer as *mut std::ffi::c_void);
            }
            return None;
        }
        let info = &*(buffer as *const WTSINFOEXW);
        let locked = info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK;
        WTSFreeMemory(buffer as *mut std::ffi::c_void);
        Some(locked)
    }
}

/// Reads the current lock state. The input desktop is authoritative; WTS
/// flags are used only when that desktop cannot be inspected. This avoids the
/// false lock observed in automated sessions where WTS reports flags=0 while
/// the interactive `Default` desktop remains active.
pub fn session_locked() -> Option<bool> {
    input_desktop_name()
        .map(|name| locked_from_input_desktop(&name))
        .or_else(wts_session_locked)
}

pub fn unregister_session_notifications(hwnd: HWND) {
    unsafe {
        let _ = WTSUnRegisterSessionNotification(hwnd);
    }
}

/// Display topology summary for diagnostics (no per-window data).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplaySummary {
    pub monitors: i32,
    pub primary_width: i32,
    pub primary_height: i32,
    pub virtual_left: i32,
    pub virtual_top: i32,
    pub virtual_width: i32,
    pub virtual_height: i32,
    pub primary_dpi_x: u32,
}

pub fn display_summary() -> DisplaySummary {
    unsafe {
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        let monitor = MonitorFromWindow(GetDesktopWindow(), MONITOR_DEFAULTTONEAREST);
        if !monitor.is_null() {
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        }
        DisplaySummary {
            monitors: GetSystemMetrics(SM_CMONITORS),
            primary_width: GetSystemMetrics(SM_CXSCREEN),
            primary_height: GetSystemMetrics(SM_CYSCREEN),
            virtual_left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            virtual_top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            virtual_width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            virtual_height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            primary_dpi_x: if dpi_x >= 48 { dpi_x } else { 96 },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn fullscreen_covers_primary_monitor() {
        assert!(covers(&rect(0, 0, 1920, 1080), &rect(0, 0, 1920, 1080)));
        assert!(covers(&rect(-10, -10, 1930, 1090), &rect(0, 0, 1920, 1080)));
    }

    #[test]
    fn partially_covering_or_smaller_window_is_not_fullscreen() {
        assert!(!covers(&rect(100, 100, 1820, 980), &rect(0, 0, 1920, 1080)));
        assert!(!covers(
            &rect(100, 100, 2020, 1180),
            &rect(0, 0, 1920, 1080)
        ));
    }

    #[test]
    fn negative_coordinate_monitor_is_supported() {
        assert!(covers(&rect(-2560, 0, 0, 1440), &rect(-2560, 0, 0, 1440)));
        assert!(!covers(&rect(-2000, 0, 0, 1440), &rect(-2560, 0, 0, 1440)));
    }

    #[test]
    fn overlay_windows_are_not_fullscreen_candidates() {
        // Borderless popup or borderless WinForms window: both can be fullscreen.
        assert!(is_fullscreen_candidate(0x9600_0000, 0));
        assert!(is_fullscreen_candidate(0x1601_0000, 0x0001_0008));
        // Layered/no-activate/tool-window overlays must not pause capture.
        assert!(!is_fullscreen_candidate(0x9600_0000, 0x0008_0000));
        assert!(!is_fullscreen_candidate(0x9600_0000, 0x0800_0000));
        assert!(!is_fullscreen_candidate(0x9600_0000, 0x0000_0080));
        // Captioned app window: not fullscreen.
        assert!(!is_fullscreen_candidate(0x15C7_0000, 0x0000_0100));
        assert!(!is_fullscreen_candidate(0x9600_0000 | WS_CAPTION, 0));
    }

    #[test]
    fn scene_message_constants_match_win32() {
        assert_eq!(WM_WTSSESSION_CHANGE, 0x02B1);
        assert_eq!(WTS_SESSION_LOCK, 0x07);
        assert_eq!(WTS_SESSION_UNLOCK, 0x08);
        assert_eq!(FULLSCREEN_POLL_MS, 1000);
    }

    #[test]
    fn input_desktop_name_decides_lock_state() {
        assert!(locked_from_input_desktop("Winlogon"));
        assert!(locked_from_input_desktop("winlogon"));
        assert!(locked_from_input_desktop("Screen-saver"));
        assert!(!locked_from_input_desktop("Default"));
        assert!(!locked_from_input_desktop(""));
    }
}
