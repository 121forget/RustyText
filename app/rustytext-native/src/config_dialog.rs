//! Native "needs configuration" bridge for the editor-jump action.
//!
//! The jump worker runs off the UI thread. When no project directory or VS
//! Code path is configured yet, the most useful next step is the existing
//! settings window, focused on the editor card — not a dead-end modal. The
//! tray window handles `WM_OPEN_SETTINGS` on the UI thread, so this module
//! only locates it and posts the documented message.

use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW};

use crate::{wide, APP_NAME, TRAY_CLASS, WM_OPEN_SETTINGS};

/// Ask the tray window to bring the settings window forward. Returns `false`
/// when the tray window is not running (for example in unit tests).
pub fn open_editor_jump_settings() -> bool {
    let class = wide(TRAY_CLASS);
    let title = wide(APP_NAME);
    let hwnd = unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
    if hwnd.is_null() {
        return false;
    }
    unsafe { PostMessageW(hwnd, WM_OPEN_SETTINGS, 1, 0) != 0 }
}
