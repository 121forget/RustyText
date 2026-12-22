//! Clipboard fallback selection capture (T09).
//!
//! Flow: back up **every** HGLOBAL clipboard format (Unicode/ANSI text, RTF,
//! HTML, DIB/DIBV5 image, PNG/custom formats, file list CF_HDROP, ...), clear,
//! inject Ctrl+C, poll for a new non-empty Unicode text until the wait budget
//! ends, then restore the snapshot. Restoration is skipped when the user copied
//! something during the operation or another writer changed the clipboard after
//! our read. Log-safe errors only: no selected text or clipboard content.
//!
//! Note: the reference backs up text/RTF/HTML/image/files through
//! `clipboard-rs`; this implementation copies all raw HGLOBAL formats with
//! Win32 APIs directly, including unknown registered formats.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustytext_core::selection::{
    classify_clipboard_poll, decide_clipboard_restore, ClipboardPoll, RestoreDecision,
    SelectionErrorKind,
};

use super::{Result, SelectionError};

// Raw clipboard format ids (Win32 values; independent of wrapper module layout).
#[allow(dead_code)]
const CF_TEXT: u32 = 1;
const CF_BITMAP: u32 = 2;
const CF_METAFILEPICT: u32 = 3;
#[allow(dead_code)]
const CF_OEMTEXT: u32 = 7;
const CF_DIB: u32 = 8;
const CF_PALETTE: u32 = 9;
const CF_UNICODETEXT: u32 = 13;
const CF_ENHMETAFILE: u32 = 14;
#[allow(dead_code)]
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;
const CF_OWNERDISPLAY: u32 = 0x0080;
const CF_DSPFIRST: u32 = 0x0082;
const CF_DSPLAST: u32 = 0x008E;
const CF_PRIVATEFIRST: u32 = 0x0200;
const CF_PRIVATELAST: u32 = 0x02FF;
const CF_GDIOBJFIRST: u32 = 0x0300;
const CF_GDIOBJLAST: u32 = 0x03FF;
const CF_REGISTERED_FIRST: u32 = 0xC000;

/// Marker placed in `dwExtraInfo` of synthetic key events so the input hooks
/// (T10) can recognize and ignore our own Ctrl+C. Re-exported from the core
/// constants so hooks and pure-logic tests share one definition.
pub use rustytext_core::constants::INJECTED_INPUT_TAG;

/// Maximum number of formats enumerated (defensive bound).
const MAX_FORMATS: usize = 512;
/// Maximum bytes kept for a single format.
const MAX_SINGLE_FORMAT_BYTES: usize = 64 * 1024 * 1024;
/// Maximum bytes kept across the whole snapshot.
const MAX_TOTAL_SNAPSHOT_BYTES: usize = 128 * 1024 * 1024;
/// Attempts to open the clipboard before giving up.
const OPEN_ATTEMPTS: u32 = 20;
/// Delay between open attempts.
const OPEN_RETRY_MS: u64 = 5;

/// Set by the input layer when the user presses a copy shortcut while a
/// clipboard fallback is in flight; makes the restore step yield to the user.
static USER_COPY_INTERRUPT: AtomicBool = AtomicBool::new(false);

/// Marks that the user performed their own copy during the current fallback.
/// Called by the input hooks (T10) when a user copy shortcut is observed.
#[allow(dead_code)]
pub fn note_user_copy_shortcut() {
    USER_COPY_INTERRUPT.store(true, Ordering::SeqCst);
}

fn take_user_copy_interrupt() -> bool {
    USER_COPY_INTERRUPT.swap(false, Ordering::SeqCst)
}

/// Test-only accessor so hook tests can assert Ctrl+C detection without
/// exposing the interrupt flag in production.
#[cfg(test)]
pub(crate) fn take_user_copy_interrupt_for_test() -> bool {
    take_user_copy_interrupt()
}

/// Parameters for one clipboard fallback attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FallbackRequest {
    pub max_wait_ms: u32,
    pub poll_interval_ms: u32,
    /// Release Shift/Alt/Ctrl/Win before sending Ctrl+C (keyboard-triggered
    /// selections only; mouse gestures keep held modifiers untouched).
    pub release_modifiers: bool,
}

/// One backed-up clipboard format.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SnapshotEntry {
    format: u32,
    /// Registered format name for ids >= 0xC000, so it can be re-registered on
    /// restore if the id is no longer valid.
    name: Option<String>,
    data: Vec<u8>,
}

/// Complete clipboard snapshot used for restore.
#[derive(Debug, Clone)]
struct ClipboardSnapshot {
    entries: Vec<SnapshotEntry>,
}

/// Owns an open clipboard plus (for writes) a hidden owner window.
struct ClipboardSession {
    owner: Option<windows::Win32::Foundation::HWND>,
    open: bool,
}

impl ClipboardSession {
    fn open_for_read() -> Result<Self> {
        Self::open(None)
    }

    fn open_for_write() -> Result<Self> {
        let owner = create_owner_window()?;
        match Self::open(Some(owner)) {
            Ok(session) => Ok(session),
            Err(err) => {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(owner);
                }
                Err(err)
            }
        }
    }

    fn open(owner: Option<windows::Win32::Foundation::HWND>) -> Result<Self> {
        for attempt in 0..OPEN_ATTEMPTS {
            let opened = unsafe { windows::Win32::System::DataExchange::OpenClipboard(owner) };
            if opened.is_ok() {
                return Ok(Self { owner, open: true });
            }
            if attempt + 1 < OPEN_ATTEMPTS {
                std::thread::sleep(Duration::from_millis(OPEN_RETRY_MS));
            }
        }
        Err(SelectionError::new(
            SelectionErrorKind::ClipboardOpen,
            format!("OpenClipboard failed after {OPEN_ATTEMPTS} attempts"),
        ))
    }
}

impl Drop for ClipboardSession {
    fn drop(&mut self) {
        if self.open {
            unsafe {
                let _ = windows::Win32::System::DataExchange::CloseClipboard();
            }
            self.open = false;
        }
        if let Some(owner) = self.owner.take() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(owner);
            }
        }
    }
}

fn create_owner_window() -> Result<windows::Win32::Foundation::HWND> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
    };

    let class: Vec<u16> = "STATIC".encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = std::iter::once(0).collect();
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    }
    .map_err(|err| {
        SelectionError::new(
            SelectionErrorKind::ClipboardOpen,
            format!(
                "CreateWindowExW(clipboard owner) failed (0x{:08X})",
                err.code().0 as u32
            ),
        )
    })
}

/// Reads the clipboard's Unicode text, if any. Returns `None` when the
/// clipboard cannot be opened or holds no text.
fn read_clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::GetClipboardData;
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    let _session = ClipboardSession::open_for_read().ok()?;
    unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
        if handle.0.is_null() {
            return None;
        }
        let hglobal = HGLOBAL(handle.0);
        let capacity_units = GlobalSize(hglobal) / 2;
        if capacity_units == 0 {
            return None;
        }
        let ptr = GlobalLock(hglobal) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while len < capacity_units && *ptr.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        let _ = GlobalUnlock(hglobal);
        Some(text)
    }
}

fn clipboard_format_name(format: u32) -> Option<String> {
    let mut buffer = [0u16; 256];
    let len = unsafe {
        windows::Win32::System::DataExchange::GetClipboardFormatNameW(format, &mut buffer)
    };
    if len <= 0 {
        return None;
    }
    String::from_utf16(&buffer[..len as usize]).ok()
}

/// Formats that hold GDI handles or owner-private data and must not be copied
/// as HGLOBAL byte blobs. `CF_BITMAP` is handled separately by converting to
/// `CF_DIB` when no DIB is present.
fn should_skip_format(format: u32) -> bool {
    matches!(
        format,
        CF_METAFILEPICT | CF_PALETTE | CF_ENHMETAFILE | CF_OWNERDISPLAY
    ) || (CF_DSPFIRST..=CF_DSPLAST).contains(&format)
        || (CF_PRIVATEFIRST..=CF_PRIVATELAST).contains(&format)
        || (CF_GDIOBJFIRST..=CF_GDIOBJLAST).contains(&format)
}

/// Copies every capturable clipboard format into memory.
fn snapshot_clipboard() -> Result<ClipboardSnapshot> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{EnumClipboardFormats, GetClipboardData};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    let _session = ClipboardSession::open_for_read()?;
    unsafe {
        let mut formats: Vec<u32> = Vec::new();
        let mut current = 0u32;
        loop {
            current = EnumClipboardFormats(current);
            if current == 0 || formats.len() >= MAX_FORMATS {
                break;
            }
            formats.push(current);
        }

        let has_dib = formats.iter().any(|f| *f == CF_DIB || *f == CF_DIBV5);
        let mut entries: Vec<SnapshotEntry> = Vec::new();
        let mut total_bytes: usize = 0;

        for format in formats {
            if format == CF_BITMAP {
                // DIB/DIBV5 are the standard HGLOBAL image formats; only
                // convert when neither is available.
                if !has_dib {
                    if let Ok(handle) = GetClipboardData(format) {
                        if !handle.0.is_null() {
                            if let Some(dib) = hbitmap_to_dib(handle) {
                                if dib.len() <= MAX_SINGLE_FORMAT_BYTES
                                    && total_bytes + dib.len() <= MAX_TOTAL_SNAPSHOT_BYTES
                                {
                                    total_bytes += dib.len();
                                    entries.push(SnapshotEntry {
                                        format: CF_DIB,
                                        name: None,
                                        data: dib,
                                    });
                                    continue;
                                }
                            }
                        }
                    }
                }
                continue;
            }
            if should_skip_format(format) {
                continue;
            }
            let Ok(handle) = GetClipboardData(format) else {
                continue;
            };
            if handle.0.is_null() {
                continue;
            }
            let hglobal = HGLOBAL(handle.0);
            let size = GlobalSize(hglobal);
            if size == 0
                || size > MAX_SINGLE_FORMAT_BYTES
                || total_bytes + size > MAX_TOTAL_SNAPSHOT_BYTES
            {
                continue;
            }
            let ptr = GlobalLock(hglobal) as *const u8;
            if ptr.is_null() {
                continue;
            }
            let data = std::slice::from_raw_parts(ptr, size).to_vec();
            let _ = GlobalUnlock(hglobal);
            let name = if format >= CF_REGISTERED_FIRST {
                clipboard_format_name(format)
            } else {
                None
            };
            total_bytes += data.len();
            entries.push(SnapshotEntry { format, name, data });
        }

        Ok(ClipboardSnapshot { entries })
    }
}

/// Writes entries into the currently open clipboard (caller must have emptied it).
fn write_entries(entries: &[SnapshotEntry]) -> std::result::Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{RegisterClipboardFormatW, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

    for entry in entries {
        let format = match &entry.name {
            Some(name) => {
                let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let id = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
                if id == 0 {
                    return Err("RegisterClipboardFormatW failed".into());
                }
                id
            }
            None => entry.format,
        };
        unsafe {
            let hmem = GlobalAlloc(GMEM_MOVEABLE, entry.data.len())
                .map_err(|err| format!("GlobalAlloc failed (0x{:08X})", err.code().0 as u32))?;
            let ptr = GlobalLock(hmem) as *mut u8;
            if ptr.is_null() {
                let _ = GlobalFree(Some(hmem));
                return Err("GlobalLock failed".into());
            }
            std::ptr::copy_nonoverlapping(entry.data.as_ptr(), ptr, entry.data.len());
            let _ = GlobalUnlock(hmem);
            // SetClipboardData takes ownership only on success.
            if let Err(err) = SetClipboardData(format, Some(HANDLE(hmem.0))) {
                let _ = GlobalFree(Some(HGLOBAL(hmem.0)));
                return Err(format!(
                    "SetClipboardData(0x{format:X}) failed (0x{:08X})",
                    err.code().0 as u32
                ));
            }
        }
    }
    Ok(())
}

/// Empties the clipboard using a valid owner window.
fn clear_clipboard() -> Result<()> {
    let _session = ClipboardSession::open_for_write()?;
    unsafe { windows::Win32::System::DataExchange::EmptyClipboard() }.map_err(|err| {
        SelectionError::new(
            SelectionErrorKind::ClipboardWrite,
            format!("EmptyClipboard failed (0x{:08X})", err.code().0 as u32),
        )
    })
}

/// Restores a snapshot into the clipboard.
fn restore_snapshot(snapshot: &ClipboardSnapshot) -> Result<()> {
    let _session = ClipboardSession::open_for_write()?;
    unsafe { windows::Win32::System::DataExchange::EmptyClipboard() }.map_err(|err| {
        SelectionError::new(
            SelectionErrorKind::ClipboardRestore,
            format!(
                "EmptyClipboard(restore) failed (0x{:08X})",
                err.code().0 as u32
            ),
        )
    })?;
    write_entries(&snapshot.entries).map_err(|detail| {
        SelectionError::new(
            SelectionErrorKind::ClipboardRestore,
            format!("restore failed: {detail}"),
        )
    })
}

/// Converts an `CF_BITMAP` handle to a `CF_DIB` byte buffer (BITMAPINFOHEADER
/// followed by 32-bit top-down-compatible pixel rows).
fn hbitmap_to_dib(handle: windows::Win32::Foundation::HANDLE) -> Option<Vec<u8>> {
    use std::ffi::c_void;
    use windows::Win32::Graphics::Gdi::{
        GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
    };

    if handle.0.is_null() {
        return None;
    }
    unsafe {
        let hbitmap = HBITMAP(handle.0);
        let mut bitmap = BITMAP::default();
        if GetObjectW(
            HGDIOBJ(hbitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bitmap as *mut _ as *mut c_void),
        ) == 0
        {
            return None;
        }
        let width = bitmap.bmWidth;
        let height = bitmap.bmHeight;
        if width <= 0 || height <= 0 || width > 16_384 || height > 16_384 {
            return None;
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let image_size = (width as usize)
            .checked_mul(4)?
            .checked_mul(height as usize)?;
        if image_size > MAX_SINGLE_FORMAT_BYTES / 2 {
            return None;
        }
        let mut pixels = vec![0u8; image_size];
        let hdc = GetDC(None);
        if hdc.0.is_null() {
            return None;
        }
        let lines = GetDIBits(
            hdc,
            hbitmap,
            0,
            height as u32,
            Some(pixels.as_mut_ptr() as *mut c_void),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, hdc);
        if lines == 0 {
            return None;
        }
        info.bmiHeader.biSizeImage = image_size as u32;
        let header_len = std::mem::size_of::<BITMAPINFOHEADER>();
        let mut dib = Vec::with_capacity(header_len + image_size);
        dib.extend_from_slice(std::slice::from_raw_parts(
            &info.bmiHeader as *const BITMAPINFOHEADER as *const u8,
            header_len,
        ));
        dib.extend_from_slice(&pixels);
        Some(dib)
    }
}

/// Restores the clipboard backup when dropped unless already finished.
struct RestoreGuard {
    snapshot: Option<ClipboardSnapshot>,
    expected_sequence: Option<u32>,
    finished: bool,
}

impl RestoreGuard {
    fn new(snapshot: ClipboardSnapshot) -> Self {
        Self {
            snapshot: Some(snapshot),
            expected_sequence: None,
            finished: false,
        }
    }

    /// Gives up ownership of the backup without restoring (used when clearing
    /// itself failed, so the original clipboard was never touched).
    fn abandon(&mut self) {
        self.finished = true;
        self.snapshot = None;
    }

    fn finish(&mut self) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let Some(snapshot) = self.snapshot.take() else {
            return Ok(());
        };
        let interrupted = take_user_copy_interrupt();
        let current_sequence =
            unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        match decide_clipboard_restore(interrupted, self.expected_sequence, current_sequence) {
            RestoreDecision::Restore => restore_snapshot(&snapshot),
            RestoreDecision::SkipInterrupted | RestoreDecision::SkipChanged => Ok(()),
        }
    }
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.finish();
        }
    }
}

/// Core fallback implementation with an injectable copy trigger so tests can
/// exercise backup/poll/timeout/interrupt paths without injecting real keys.
fn capture_with_trigger<F>(request: &FallbackRequest, trigger: F) -> Result<String>
where
    F: FnOnce() -> Result<()>,
{
    let max_wait_ms = request.max_wait_ms.max(1);
    let poll_interval_ms = request.poll_interval_ms.max(1);

    USER_COPY_INTERRUPT.store(false, Ordering::SeqCst);

    // If the backup fails we must not clear the user's clipboard.
    let snapshot = snapshot_clipboard()?;
    let mut guard = RestoreGuard::new(snapshot);

    if let Err(err) = clear_clipboard() {
        guard.abandon();
        return Err(err);
    }
    let cleared_sequence =
        unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };

    if let Err(err) = trigger() {
        let _ = guard.finish();
        return Err(err);
    }

    let attempts = max_wait_ms.div_ceil(poll_interval_ms).max(1);
    let mut captured: Option<(String, u32)> = None;
    for _ in 0..attempts {
        std::thread::sleep(Duration::from_millis(poll_interval_ms as u64));
        let Some(text) = read_clipboard_text() else {
            continue;
        };
        let sequence =
            unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        if classify_clipboard_poll(cleared_sequence, sequence, Some(&text))
            == ClipboardPoll::Captured
        {
            captured = Some((text, sequence));
            break;
        }
    }

    match captured {
        Some((text, sequence)) => {
            guard.expected_sequence = Some(sequence);
            guard.finish()?;
            Ok(text)
        }
        None => {
            let _ = guard.finish();
            Err(SelectionError::new(
                SelectionErrorKind::Timeout,
                format!("clipboard did not expose text within {max_wait_ms} ms"),
            ))
        }
    }
}

fn key_input(
    vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY,
    key_up: bool,
) -> windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    };

    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: INJECTED_INPUT_TAG,
            },
        },
    }
}

/// Synthesizes Ctrl+C through `SendInput` with [`INJECTED_INPUT_TAG`] attached.
fn send_copy_keys(release_modifiers: bool) -> Result<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, VK_C, VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT,
    };

    let mut inputs = Vec::with_capacity(8);
    if release_modifiers {
        for vk in [VK_SHIFT, VK_MENU, VK_CONTROL, VK_LWIN] {
            inputs.push(key_input(vk, true));
        }
    }
    inputs.push(key_input(VK_CONTROL, false));
    inputs.push(key_input(VK_C, false));
    inputs.push(key_input(VK_C, true));
    inputs.push(key_input(VK_CONTROL, true));

    let expected = inputs.len() as u32;
    let sent = unsafe {
        SendInput(
            &inputs,
            std::mem::size_of::<windows::Win32::UI::Input::KeyboardAndMouse::INPUT>() as i32,
        )
    };
    if sent != expected {
        return Err(SelectionError::new(
            SelectionErrorKind::InputInjection,
            format!("SendInput sent {sent}/{expected} keyboard events"),
        ));
    }
    Ok(())
}

/// Runs the clipboard fallback with the real Ctrl+C injection.
pub fn capture_selection_via_clipboard(request: &FallbackRequest) -> Result<String> {
    let release_modifiers = request.release_modifiers;
    capture_with_trigger(request, || send_copy_keys(release_modifiers))
}

/// Synthesizes Ctrl+V through `SendInput` with [`INJECTED_INPUT_TAG`] attached.
/// Held modifiers are released first so the paste reaches the source
/// application instead of re-triggering one of our shortcuts. The key-up is
/// delayed so editors that drop their paste buffer on key-up (RichEdit) still
/// receive the full text. Returns a log-safe error message on failure.
pub fn send_paste_keys() -> std::result::Result<(), String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT, VK_V,
    };

    let size = std::mem::size_of::<INPUT>() as i32;
    let release = [
        key_input(VK_SHIFT, true),
        key_input(VK_MENU, true),
        key_input(VK_CONTROL, true),
        key_input(VK_LWIN, true),
    ];
    let sent = unsafe { SendInput(&release, size) };
    if sent != release.len() as u32 {
        return Err(format!(
            "SendInput sent {sent}/{} modifier release events",
            release.len()
        ));
    }
    let press = [key_input(VK_CONTROL, false), key_input(VK_V, false)];
    let sent = unsafe { SendInput(&press, size) };
    if sent != press.len() as u32 {
        let undo = [key_input(VK_V, true), key_input(VK_CONTROL, true)];
        unsafe { SendInput(&undo, size) };
        return Err(format!(
            "SendInput sent {sent}/{} paste events",
            press.len()
        ));
    }
    // Give the target time to read the clipboard before the key-up arrives.
    std::thread::sleep(Duration::from_millis(100));
    let release_paste = [key_input(VK_V, true), key_input(VK_CONTROL, true)];
    let sent = unsafe { SendInput(&release_paste, size) };
    if sent != release_paste.len() as u32 {
        return Err(format!(
            "SendInput sent {sent}/{} paste release events",
            release_paste.len()
        ));
    }
    Ok(())
}

/// Reads the clipboard's Unicode text for actions (empty when unavailable or
/// the clipboard holds no text). The content is never logged.
pub fn get_clipboard_text() -> String {
    read_clipboard_text().unwrap_or_default()
}

/// Replaces the clipboard with plain Unicode text (copy action / quiet mode).
pub fn set_clipboard_text(text: &str) -> std::result::Result<(), String> {
    let _session = ClipboardSession::open_for_write().map_err(|err| err.detail)?;
    unsafe { windows::Win32::System::DataExchange::EmptyClipboard() }
        .map_err(|err| format!("EmptyClipboard failed (0x{:08X})", err.code().0 as u32))?;
    write_entries(&[text_entry(text)])
}

fn text_entry(text: &str) -> SnapshotEntry {
    let mut data = Vec::new();
    for unit in text.encode_utf16() {
        data.extend_from_slice(&unit.to_le_bytes());
    }
    data.extend_from_slice(&0u16.to_le_bytes());
    SnapshotEntry {
        format: CF_UNICODETEXT,
        name: None,
        data,
    }
}

/// Reads the raw clipboard text (for tests/probes only; never log the result).
#[cfg(test)]
fn test_set_clipboard_entries(entries: &[SnapshotEntry]) -> std::result::Result<(), String> {
    let _session = ClipboardSession::open_for_write()
        .map_err(|err| format!("open write failed: {}", err.detail))?;
    unsafe { windows::Win32::System::DataExchange::EmptyClipboard() }
        .map_err(|err| format!("EmptyClipboard failed (0x{:08X})", err.code().0 as u32))?;
    write_entries(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Restores the user's clipboard when the test finishes (even on panic).
    struct ClipboardFixture {
        original: Option<ClipboardSnapshot>,
    }

    impl ClipboardFixture {
        fn new() -> Self {
            let original = snapshot_clipboard().ok();
            assert!(original.is_some(), "clipboard backup failed before test");
            Self { original }
        }
    }

    impl Drop for ClipboardFixture {
        fn drop(&mut self) {
            if let Some(original) = &self.original {
                let _ = restore_snapshot(original);
            }
        }
    }

    fn registered(name: &str) -> u32 {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            windows::Win32::System::DataExchange::RegisterClipboardFormatW(windows::core::PCWSTR(
                wide.as_ptr(),
            ))
        }
    }

    fn dropfiles_bytes(path: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&20u32.to_le_bytes()); // pFiles offset
        bytes.extend_from_slice(&0i32.to_le_bytes()); // pt.x
        bytes.extend_from_slice(&0i32.to_le_bytes()); // pt.y
        bytes.extend_from_slice(&0i32.to_le_bytes()); // fNC
        bytes.extend_from_slice(&1i32.to_le_bytes()); // fWide
        for unit in path.encode_utf16().chain([0u16, 0u16]) {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    fn tiny_dib() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&40u32.to_le_bytes()); // biSize
        bytes.extend_from_slice(&2i32.to_le_bytes()); // width
        bytes.extend_from_slice(&2i32.to_le_bytes()); // height
        bytes.extend_from_slice(&1u16.to_le_bytes()); // planes
        bytes.extend_from_slice(&32u16.to_le_bytes()); // bit count
        bytes.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        bytes.extend_from_slice(&16u32.to_le_bytes()); // image size
        bytes.extend_from_slice(&[0u8; 16]); // xppm, yppm, used, important
        bytes.extend_from_slice(&[0x11u8; 16]); // 2x2 RGBA pixels
        bytes
    }

    /// Text + RTF + HTML + DIB image + file list + custom registered format.
    fn rich_test_entries() -> Vec<SnapshotEntry> {
        vec![
            text_entry("原始剪贴板 ✅ original"),
            SnapshotEntry {
                format: 0,
                name: Some("Rich Text Format".into()),
                data: b"{\\rtf1\\ansi \\b bold\\b0 }".to_vec(),
            },
            SnapshotEntry {
                format: 0,
                name: Some("HTML Format".into()),
                data: b"Version:0.9\r\n<html><b>rich</b></html>".to_vec(),
            },
            SnapshotEntry {
                format: CF_DIB,
                name: None,
                data: tiny_dib(),
            },
            SnapshotEntry {
                format: CF_HDROP,
                name: None,
                data: dropfiles_bytes("C:\\Users\\Public\\RustyText-Test.txt"),
            },
            SnapshotEntry {
                format: 0,
                name: Some("RustyText.Test".into()),
                data: b"custom-format-payload".to_vec(),
            },
        ]
    }

    fn install_entries(entries: &[SnapshotEntry]) -> ClipboardSnapshot {
        // Registered formats need their real numeric ids before writing.
        let resolved: Vec<SnapshotEntry> = entries
            .iter()
            .map(|entry| match &entry.name {
                Some(name) => SnapshotEntry {
                    format: registered(name),
                    name: Some(name.clone()),
                    data: entry.data.clone(),
                },
                None => entry.clone(),
            })
            .collect();
        test_set_clipboard_entries(&resolved).expect("write synthetic clipboard");
        snapshot_clipboard().expect("snapshot synthetic clipboard")
    }

    fn sorted_entries(snapshot: &ClipboardSnapshot) -> Vec<(u32, Option<String>, Vec<u8>)> {
        let mut rows: Vec<_> = snapshot
            .entries
            .iter()
            .map(|e| (e.format, e.name.clone(), e.data.clone()))
            .collect();
        rows.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        rows
    }

    fn contains_format(snapshot: &ClipboardSnapshot, format: u32) -> bool {
        snapshot.entries.iter().any(|e| e.format == format)
    }

    fn registered_has(snapshot: &ClipboardSnapshot, name: &str) -> bool {
        let id = registered(name);
        snapshot
            .entries
            .iter()
            .any(|e| e.format == id && !e.data.is_empty())
    }

    #[test]
    #[ignore = "uses the shared Windows clipboard; run with --ignored --test-threads=1"]
    fn snapshot_restore_roundtrip_preserves_all_formats() {
        let fixture = ClipboardFixture::new();
        let expected = install_entries(&rich_test_entries());
        assert!(contains_format(&expected, CF_UNICODETEXT));
        assert!(contains_format(&expected, CF_DIB));
        assert!(contains_format(&expected, CF_HDROP));
        assert!(registered_has(&expected, "Rich Text Format"));
        assert!(registered_has(&expected, "HTML Format"));
        assert!(registered_has(&expected, "RustyText.Test"));

        let captured = snapshot_clipboard().expect("capture test snapshot");
        assert!(contains_format(&captured, CF_DIB), "image format backed up");
        assert!(contains_format(&captured, CF_HDROP), "file list backed up");
        assert_ne!(captured.entries.len(), 0);

        clear_clipboard().expect("clear");
        restore_snapshot(&captured).expect("restore");
        let after = snapshot_clipboard().expect("read restored snapshot");
        assert_eq!(sorted_entries(&after), sorted_entries(&expected));
        drop(fixture);
    }

    #[test]
    #[ignore = "uses the shared Windows clipboard; run with --ignored --test-threads=1"]
    fn action_clipboard_helpers_set_and_read_unicode_text() {
        let fixture = ClipboardFixture::new();
        set_clipboard_text("动作复制 text ✨").expect("set clipboard text");
        assert_eq!(get_clipboard_text(), "动作复制 text ✨");
        // Overwriting again replaces the previous text.
        set_clipboard_text("second").expect("set clipboard text again");
        assert_eq!(get_clipboard_text(), "second");
        drop(fixture);
    }

    #[test]
    #[ignore = "uses the shared Windows clipboard; run with --ignored --test-threads=1"]
    fn fallback_reads_copied_text_and_restores_rich_clipboard() {
        let fixture = ClipboardFixture::new();
        let expected = install_entries(&rich_test_entries());
        let request = FallbackRequest {
            max_wait_ms: 500,
            poll_interval_ms: 5,
            release_modifiers: false,
        };
        let text = capture_with_trigger(&request, || {
            test_set_clipboard_entries(&[text_entry("选区文本 selection ✨")])
                .map_err(|detail| SelectionError::new(SelectionErrorKind::ClipboardWrite, detail))
        })
        .expect("fallback capture");
        assert_eq!(text, "选区文本 selection ✨");

        let after = snapshot_clipboard().expect("snapshot after restore");
        assert_eq!(sorted_entries(&after), sorted_entries(&expected));
        // Clipboard sequence changed because restoring rewrote the formats, but
        // all original formats are present again (text, RTF, HTML, DIB, HDROP, custom).
        assert!(contains_format(&after, CF_UNICODETEXT));
        assert!(contains_format(&after, CF_DIB));
        assert!(contains_format(&after, CF_HDROP));
        assert!(registered_has(&after, "Rich Text Format"));
        assert!(registered_has(&after, "HTML Format"));
        assert!(registered_has(&after, "RustyText.Test"));
        drop(fixture);
    }

    #[test]
    #[ignore = "uses the shared Windows clipboard; run with --ignored --test-threads=1"]
    fn timeout_restores_original_clipboard_and_reports_timeout() {
        let fixture = ClipboardFixture::new();
        let expected = install_entries(&rich_test_entries());
        let request = FallbackRequest {
            max_wait_ms: 60,
            poll_interval_ms: 5,
            release_modifiers: false,
        };
        let err = capture_with_trigger(&request, || Ok(())).unwrap_err();
        assert_eq!(err.kind, SelectionErrorKind::Timeout);
        assert!(!err.detail.contains("原始"));
        let after = snapshot_clipboard().expect("snapshot after timeout");
        assert_eq!(sorted_entries(&after), sorted_entries(&expected));
        drop(fixture);
    }

    #[test]
    #[ignore = "uses the shared Windows clipboard; run with --ignored --test-threads=1"]
    fn injection_error_restores_original_clipboard() {
        let fixture = ClipboardFixture::new();
        let expected = install_entries(&rich_test_entries());
        let request = FallbackRequest {
            max_wait_ms: 500,
            poll_interval_ms: 5,
            release_modifiers: false,
        };
        let err = capture_with_trigger(&request, || {
            Err(SelectionError::new(
                SelectionErrorKind::InputInjection,
                "simulated SendInput failure",
            ))
        })
        .unwrap_err();
        assert_eq!(err.kind, SelectionErrorKind::InputInjection);
        let after = snapshot_clipboard().expect("snapshot after injection error");
        assert_eq!(sorted_entries(&after), sorted_entries(&expected));
        drop(fixture);
    }

    #[test]
    #[ignore = "uses the shared Windows clipboard; run with --ignored --test-threads=1"]
    fn user_copy_during_fallback_is_not_overwritten() {
        let _fixture = ClipboardFixture::new();
        let request = FallbackRequest {
            max_wait_ms: 500,
            poll_interval_ms: 5,
            release_modifiers: false,
        };
        let text = capture_with_trigger(&request, || {
            test_set_clipboard_entries(&[text_entry("用户主动复制的新内容")]).map_err(
                |detail| SelectionError::new(SelectionErrorKind::ClipboardWrite, detail),
            )?;
            note_user_copy_shortcut();
            Ok(())
        })
        .expect("fallback capture with interrupt");
        assert_eq!(text, "用户主动复制的新内容");
        // Restore must have been skipped: the clipboard still holds the user's text.
        let after = snapshot_clipboard().expect("snapshot after user copy");
        assert!(contains_format(&after, CF_UNICODETEXT));
        assert!(!contains_format(&after, CF_HDROP));
        assert_eq!(
            test_read_unicode_text(),
            Some("用户主动复制的新内容".to_string())
        );
    }

    fn test_read_unicode_text() -> Option<String> {
        read_clipboard_text()
    }

    #[test]
    fn skip_format_rules_cover_handle_and_private_ranges() {
        for skipped in [
            CF_METAFILEPICT,
            CF_PALETTE,
            CF_ENHMETAFILE,
            CF_OWNERDISPLAY,
            CF_DSPFIRST,
            CF_DSPLAST,
            CF_PRIVATEFIRST,
            CF_GDIOBJFIRST,
        ] {
            assert!(
                should_skip_format(skipped),
                "0x{skipped:X} should be skipped"
            );
        }
        for kept in [
            CF_TEXT,
            CF_OEMTEXT,
            CF_DIB,
            CF_UNICODETEXT,
            CF_HDROP,
            CF_DIBV5,
            0xC100,
        ] {
            assert!(!should_skip_format(kept), "0x{kept:X} should be copied");
        }
    }
}
