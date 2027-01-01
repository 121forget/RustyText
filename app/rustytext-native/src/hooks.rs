//! Low-level mouse/keyboard hooks (T10).
//!
//! The hooks run on a dedicated thread with its own message pump. The hook
//! callbacks only decode the Win32 structures, run the pure [`GestureDetector`]
//! and push a job into the bounded queue (`PipelineShared::submit_gesture`).
//! They never call UI Automation, touch the disk, or perform network I/O.
//!
//! Input carrying `dwExtraInfo == INJECTED_INPUT_TAG` is our own synthetic
//! Ctrl+C from the clipboard fallback and is ignored completely. Physical
//! Ctrl+C is forwarded to `platform::clipboard::note_user_copy_shortcut()` so
//! an in-flight clipboard fallback yields to the user.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustytext_core::constants::TRIPLE_CLICK_SHORTCUT;
use rustytext_core::gesture::{
    is_injected_extra_info, GestureConfig, GestureDetector, GestureSignal, Point,
};
use rustytext_core::model::ConfigFile;
use rustytext_core::shortcut::{
    classify_shortcut, is_keyboard_shortcut_name, KeyboardShortcut, ShortcutKind, MOD_ALT,
    MOD_CONTROL, MOD_META, MOD_SHIFT,
};

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HINSTANCE, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_C, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_REMOVE,
    QS_ALLINPUT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
};

use crate::worker::{PipelineShared, PipelineStats, RuntimeFlags};

/// Default wait when no timer is pending.
const NO_TIMER_WAIT_MS: u32 = INFINITE;
/// Upper bound on a timed wait so pause/stop flag changes are observed even
/// without new input.
const MAX_TIMER_WAIT_MS: u32 = 1000;

/// Gesture configuration + cursor check policy derived from the dedicated config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HooksConfig {
    pub gesture: GestureConfig,
    pub check_i_beam: bool,
    /// Parsed global keyboard shortcut groups, in config key order.
    pub keyboard_shortcuts: Vec<(KeyboardShortcut, String)>,
    /// Configured groups that look like keyboard shortcuts but cannot be parsed.
    pub invalid_shortcuts: u32,
}

impl HooksConfig {
    pub fn from_config(config: &ConfigFile) -> Self {
        let mut keyboard_shortcuts = Vec::new();
        let mut invalid_shortcuts = 0u32;
        for (name, group) in &config.shortcuts {
            if !is_keyboard_shortcut_name(name) || group.disabled {
                continue;
            }
            match classify_shortcut(name) {
                ShortcutKind::Keyboard(parsed) => keyboard_shortcuts.push((parsed, name.clone())),
                ShortcutKind::Invalid(_) => invalid_shortcuts += 1,
                ShortcutKind::Mouse | ShortcutKind::LongPress => {}
            }
        }
        Self {
            gesture: GestureConfig {
                triple_click_registered: config.shortcuts.contains_key(TRIPLE_CLICK_SHORTCUT),
                long_press_enabled: config.settings.long_press,
                long_press_duration_ms: config.settings.long_press_duration.max(0) as u64,
            },
            check_i_beam: config.settings.i_beam_cursor,
            keyboard_shortcuts,
            invalid_shortcuts,
        }
    }
}

/// Which low-level hooks were installed successfully.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HookStatus {
    pub mouse: bool,
    pub keyboard: bool,
}

/// Platform cursor check policy: when disabled every cursor counts as valid.
pub fn cursor_is_valid(check_i_beam: bool) -> bool {
    if check_i_beam {
        crate::platform::is_ibeam_cursor()
    } else {
        true
    }
}

/// Gestures/shortcuts whose foreground source is one of our own windows
/// (settings window, toolbar, result popup) are ignored. Other applications
/// remain selectable even while the settings window stays open.
fn source_window_accepts_gestures(source_window: Option<isize>) -> bool {
    !source_window.is_some_and(crate::platform::window_belongs_to_current_process)
}

/// Hook-thread runtime state. The Win32 hook procedures access it through the
/// single global slot; all calls on the hook thread are short and non-blocking.
pub struct HookRuntime {
    detector: GestureDetector,
    shared: Arc<PipelineShared>,
    flags: Arc<RuntimeFlags>,
    check_i_beam: bool,
    shift_down: bool,
    ctrl_down: bool,
    meta_down: bool,
    alt_down: bool,
    was_paused: bool,
    /// Cursor-check result recorded at the last left press (diagnostics only).
    press_valid_cursor: Option<bool>,
    keyboard_shortcuts: Vec<(KeyboardShortcut, String)>,
    toolbar: Option<Arc<crate::toolbar::ToolbarShared>>,
}

impl HookRuntime {
    #[cfg(test)]
    pub fn new(shared: Arc<PipelineShared>, config: HooksConfig) -> Self {
        Self::with_toolbar(shared, config, None)
    }

    pub fn with_toolbar(
        shared: Arc<PipelineShared>,
        config: HooksConfig,
        toolbar: Option<Arc<crate::toolbar::ToolbarShared>>,
    ) -> Self {
        let flags = Arc::clone(&shared.flags);
        Self {
            detector: GestureDetector::new(config.gesture),
            shared,
            flags,
            check_i_beam: config.check_i_beam,
            shift_down: false,
            ctrl_down: false,
            meta_down: false,
            alt_down: false,
            was_paused: false,
            press_valid_cursor: None,
            keyboard_shortcuts: config.keyboard_shortcuts,
            toolbar,
        }
    }

    fn active_modifiers(&self) -> u8 {
        let mut modifiers = 0u8;
        if self.meta_down {
            modifiers |= MOD_META;
        }
        if self.ctrl_down {
            modifiers |= MOD_CONTROL;
        }
        if self.alt_down {
            modifiers |= MOD_ALT;
        }
        if self.shift_down {
            modifiers |= MOD_SHIFT;
        }
        modifiers
    }

    /// Fires a configured global keyboard shortcut on key release when the
    /// active modifier set matches exactly. Runs on the hook thread and only
    /// enqueues a capture job (no UIA/network/disk work).
    fn trigger_keyboard_shortcut(&mut self, vk: u32, now_ms: u64) {
        let modifiers = self.active_modifiers();
        let Some((_, name)) = self
            .keyboard_shortcuts
            .iter()
            .find(|(shortcut, _)| shortcut.matches_vk(modifiers, vk))
        else {
            return;
        };
        let name = name.clone();
        let source_window = crate::platform::foreground_window();
        if !source_window_accepts_gestures(source_window) {
            crate::log_event(&format!(
                "shortcut ignored reason=own_window shortcut={name}"
            ));
            return;
        }
        let trigger_pos = crate::platform::cursor_pos().unwrap_or_else(|| Point::new(0.0, 0.0));
        self.shared
            .submit_shortcut(&name, source_window, trigger_pos, now_ms);
    }

    fn stats(&self) -> &PipelineStats {
        &self.shared.stats
    }

    /// Applies a freshly derived configuration to the running hook thread.
    /// The thread keeps running and keeps both low-level hooks installed; only
    /// the gesture policy, the cursor check and the keyboard shortcut table
    /// change. `GestureDetector::set_config` bumps the click epoch when
    /// triple-click registration flips, so pending sequences from the old mode
    /// cannot fire.
    pub fn apply_config(&mut self, config: HooksConfig) {
        self.detector.set_config(config.gesture);
        self.check_i_beam = config.check_i_beam;
        self.keyboard_shortcuts = config.keyboard_shortcuts;
    }

    fn sync_pause(&mut self) {
        let paused = self.flags.is_gesture_paused();
        if paused != self.was_paused {
            self.detector.set_paused(paused);
            self.was_paused = paused;
            crate::log_event(&format!(
                "gestures paused={} system_reasons=0x{:x} enabled={}",
                paused as u8,
                self.flags.system_reasons().bits(),
                self.flags.is_enabled() as u8
            ));
        }
        // Keep the detector's shift state in sync with the physical keyboard
        // even if keys were pressed/released while handling was paused.
        self.detector.set_shift_pressed(self.shift_down);
    }

    /// Feeds a decoded mouse hook message. `extra_info` is `MSLLHOOKSTRUCT.dwExtraInfo`.
    pub fn on_mouse_message(&mut self, msg: u32, pos: Point, extra_info: usize, now_ms: u64) {
        if is_injected_extra_info(extra_info) {
            self.stats()
                .injected_ignored
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.stats()
            .raw_input_events
            .fetch_add(1, Ordering::Relaxed);
        if matches!(
            msg,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        ) {
            if let Some(toolbar) = &self.toolbar {
                toolbar.on_pointer_press(pos);
            }
        }
        self.sync_pause();
        if self.detector.is_paused() {
            return;
        }

        let was_dragging = self.detector.is_dragging();
        let signal = match msg {
            WM_LBUTTONDOWN => {
                // A click outside the visible toolbar dismisses it; clicks
                // inside are handled by the toolbar window itself.
                if let Some(toolbar) = &self.toolbar {
                    toolbar.on_left_press(pos);
                }
                let valid = cursor_is_valid(self.check_i_beam);
                self.press_valid_cursor = Some(valid);
                self.detector.on_left_press(now_ms, pos, valid)
            }
            WM_MOUSEMOVE => self.detector.on_mouse_move(now_ms, pos),
            WM_LBUTTONUP => {
                let valid = cursor_is_valid(self.check_i_beam);
                let press_valid = self.press_valid_cursor.unwrap_or(false);
                let signal = self.detector.on_left_release(now_ms, pos, valid);
                if signal.is_none() && was_dragging && !press_valid && !valid && self.check_i_beam {
                    crate::log_event(&format!(
                        "drag suppressed reason=cursor_check press_valid=0 release_valid=0 cursor=0x{:x}",
                        crate::platform::cursor_handle().unwrap_or(0)
                    ));
                }
                signal
            }
            WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                self.detector.on_other_button_press()
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                if let Some(toolbar) = &self.toolbar {
                    toolbar.on_wheel();
                }
                self.detector.on_wheel()
            }
            _ => None,
        };
        if let Some(signal) = signal {
            self.emit(signal, now_ms);
        }
        self.service(now_ms);
    }

    /// Feeds a decoded keyboard hook message. `vk` is `KBDLLHOOKSTRUCT.vkCode`.
    pub fn on_key_message(&mut self, vk: u32, is_down: bool, extra_info: usize, now_ms: u64) {
        if is_injected_extra_info(extra_info) {
            self.stats()
                .injected_ignored
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.stats()
            .raw_input_events
            .fetch_add(1, Ordering::Relaxed);

        let vk = vk as u16;
        let is_shift = vk == VK_SHIFT.0 || vk == VK_LSHIFT.0 || vk == VK_RSHIFT.0;
        let is_ctrl = vk == VK_CONTROL.0 || vk == VK_LCONTROL.0 || vk == VK_RCONTROL.0;
        let is_meta = vk == VK_LWIN.0 || vk == VK_RWIN.0;
        let is_alt = vk == VK_MENU.0 || vk == VK_LMENU.0 || vk == VK_RMENU.0;
        let is_c = vk == VK_C.0;
        let is_modifier = is_shift || is_ctrl || is_meta || is_alt;

        if is_shift {
            self.shift_down = is_down;
        }
        if is_ctrl {
            self.ctrl_down = is_down;
        }
        if is_meta {
            self.meta_down = is_down;
        }
        if is_alt {
            self.alt_down = is_down;
        }

        // Physical user copy during a clipboard fallback: mark the restore as
        // interrupted even while our worker holds the gesture suspension.
        if is_down && is_c && self.ctrl_down {
            crate::platform::clipboard::note_user_copy_shortcut();
        }

        self.sync_pause();
        if self.detector.is_paused() {
            return;
        }

        // Any physical key press hides a visible toolbar (reference
        // `KeyPress -> hide_toolbar(false)`).
        if is_down {
            if let Some(toolbar) = &self.toolbar {
                toolbar.on_key_press();
            }
        }

        if is_shift {
            if is_down {
                self.detector.on_key_press(true);
            } else {
                self.detector.on_shift_release();
            }
        } else if is_down {
            self.detector.on_key_press(false);
        }
        // Reference global-hotkey handler triggers on key release only.
        if !is_down && !is_modifier {
            self.trigger_keyboard_shortcut(vk as u32, now_ms);
        }
        self.service(now_ms);
    }

    /// Polls timed gestures (long press, delayed double click). Called after
    /// every input event and from the hook thread message loop.
    pub fn service(&mut self, now_ms: u64) {
        self.sync_pause();
        if self.detector.is_paused() {
            return;
        }
        // At most one long-press and one pending double click can be due;
        // loop defensively but bound iterations.
        for _ in 0..4 {
            let Some(signal) = self.detector.poll(now_ms) else {
                break;
            };
            self.emit(signal, now_ms);
        }
    }

    /// Message-loop wait timeout derived from the next timer deadline.
    pub fn next_wait_ms(&self, now_ms: u64) -> u32 {
        match self.detector.next_deadline_ms() {
            Some(due) => {
                let delta = due.saturating_sub(now_ms);
                let capped = delta.min(MAX_TIMER_WAIT_MS as u64);
                capped.max(1) as u32
            }
            None => NO_TIMER_WAIT_MS,
        }
    }

    fn emit(&mut self, signal: GestureSignal, now_ms: u64) {
        // `GetForegroundWindow` is a lightweight user32 call and is allowed in
        // the hook callback; no UIA/disk/network work happens here.
        let source_window = crate::platform::foreground_window();
        if !source_window_accepts_gestures(source_window) {
            crate::log_event(&format!(
                "gesture ignored reason=own_window kind={}",
                signal.kind.code()
            ));
            return;
        }
        crate::log_event(&format!(
            "gesture detected kind={} at={:.0},{:.0}",
            signal.kind.code(),
            signal.position.x,
            signal.position.y
        ));
        self.shared
            .submit_gesture(signal.kind, source_window, signal.position, now_ms);
    }
}

static RUNTIME: OnceLock<Mutex<Option<HookRuntime>>> = OnceLock::new();
static CLOCK_ORIGIN: OnceLock<Instant> = OnceLock::new();

fn runtime_slot() -> &'static Mutex<Option<HookRuntime>> {
    RUNTIME.get_or_init(|| Mutex::new(None))
}

fn with_runtime<R>(f: impl FnOnce(&mut HookRuntime) -> R) -> Option<R> {
    let mut guard = runtime_slot().lock().unwrap_or_else(|e| e.into_inner());
    guard.as_mut().map(f)
}

/// Applies a saved configuration to the already running hook thread without
/// unhooking or restarting it. Returns the number of keyboard shortcut groups
/// now registered, or `None` when no hook thread is running.
///
/// Safe to call from any thread: the runtime slot is only locked for the
/// duration of the swap, and hook callbacks take the same lock briefly.
pub fn reload_config(config: &ConfigFile) -> Option<usize> {
    let derived = HooksConfig::from_config(config);
    let keyboard_shortcuts = derived.keyboard_shortcuts.len();
    with_runtime(|rt| rt.apply_config(derived))?;
    Some(keyboard_shortcuts)
}

/// Milliseconds since the process-wide clock origin; shared with the OCR
/// delivery path so queue timestamps stay comparable.
pub fn clock_now_ms() -> u64 {
    let origin = CLOCK_ORIGIN.get_or_init(Instant::now);
    origin.elapsed().as_millis().min(u64::MAX as u128) as u64
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let _ = std::panic::catch_unwind(|| {
            // SAFETY: the system provides a valid MSLLHOOKSTRUCT for nCode >= 0.
            let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            let pos = Point::new(info.pt.x as f64, info.pt.y as f64);
            let msg = wparam.0 as u32;
            let extra_info = info.dwExtraInfo;
            let now = clock_now_ms();
            with_runtime(|rt| rt.on_mouse_message(msg, pos, extra_info, now));
        });
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn ocr_fallback_modifiers_match(expected: u32) -> bool {
    let down = |vk: u16| unsafe { (GetAsyncKeyState(i32::from(vk)) as u16 & 0x8000) != 0 };
    let actual = (if down(VK_LWIN.0) || down(VK_RWIN.0) {
        MOD_META
    } else {
        0
    }) | (if down(VK_CONTROL.0) { MOD_CONTROL } else { 0 })
        | (if down(VK_MENU.0) { MOD_ALT } else { 0 })
        | (if down(VK_SHIFT.0) { MOD_SHIFT } else { 0 });
    u32::from(actual) == expected
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let _ = std::panic::catch_unwind(|| {
            // SAFETY: the system provides a valid KBDLLHOOKSTRUCT for nCode >= 0.
            let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let msg = wparam.0 as u32;
            let is_down = if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                true
            } else if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                false
            } else {
                return;
            };
            let vk = info.vkCode;
            let extra_info = info.dwExtraInfo;
            let now = clock_now_ms();
            let (fb_vk, fb_mods) = crate::ocr::fallback_hotkey();
            if is_down && fb_vk != 0 && vk == fb_vk && ocr_fallback_modifiers_match(fb_mods) {
                crate::ocr::request_trigger();
            }
            with_runtime(|rt| rt.on_key_message(vk, is_down, extra_info, now));
        });
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Owned manual-reset event used to wake and stop the hook thread.
struct StopEvent(HANDLE);

// The event HANDLE is only used through thread-safe Win32 calls (Wait/Set/Close).
unsafe impl Send for StopEvent {}
unsafe impl Sync for StopEvent {}

impl StopEvent {
    fn signal(&self) {
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for StopEvent {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn hook_thread_main(
    shared: Arc<PipelineShared>,
    config: HooksConfig,
    stop: Arc<AtomicBool>,
    stop_event: Arc<StopEvent>,
    status_tx: mpsc::Sender<HookStatus>,
    toolbar: Option<Arc<crate::toolbar::ToolbarShared>>,
) {
    let _ = CLOCK_ORIGIN.get_or_init(Instant::now);
    {
        let mut guard = runtime_slot().lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(HookRuntime::with_toolbar(shared, config, toolbar));
    }

    let hinstance = unsafe { GetModuleHandleW(None) }
        .ok()
        .map(|module| HINSTANCE(module.0));
    let mouse_hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinstance, 0) };
    let keyboard_hook =
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hinstance, 0) };
    let status = HookStatus {
        mouse: mouse_hook.is_ok(),
        keyboard: keyboard_hook.is_ok(),
    };
    let _ = status_tx.send(status);

    let mut quit = false;
    while !stop.load(Ordering::SeqCst) {
        with_runtime(|rt| rt.service(clock_now_ms()));

        let wait_ms =
            with_runtime(|rt| rt.next_wait_ms(clock_now_ms())).unwrap_or(NO_TIMER_WAIT_MS);
        let handles = [stop_event.0];
        let wait_result =
            unsafe { MsgWaitForMultipleObjects(Some(&handles), false, wait_ms, QS_ALLINPUT) };
        if stop.load(Ordering::SeqCst) || wait_result == WAIT_OBJECT_0 {
            break;
        }

        // Drain the thread queue; low-level hook procedures are invoked by the
        // system while messages are retrieved here.
        loop {
            if stop.load(Ordering::SeqCst) {
                quit = true;
                break;
            }
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            let has_message = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) };
            if !has_message.as_bool() {
                break;
            }
            if msg.message == WM_QUIT {
                quit = true;
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
        if quit {
            break;
        }
    }

    if let Ok(hook) = mouse_hook {
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
    if let Ok(hook) = keyboard_hook {
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
    {
        let mut guard = runtime_slot().lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }
}

/// Handle to the hook thread. Dropping signals the thread to stop without
/// joining; call [`HooksHandle::stop`] for a synchronous shutdown.
pub struct HooksHandle {
    stop: Arc<AtomicBool>,
    stop_event: Arc<StopEvent>,
    thread: Option<JoinHandle<()>>,
    status: HookStatus,
}

impl HooksHandle {
    pub fn status(&self) -> HookStatus {
        self.status
    }

    fn signal_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.stop_event.signal();
    }

    /// Stops the hook thread and waits for it to unhook and exit.
    pub fn stop(mut self) {
        self.signal_stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for HooksHandle {
    fn drop(&mut self) {
        self.signal_stop();
    }
}

/// Starts the dedicated hook thread. Returns a handle even if one/both hooks
/// failed to install (check [`HooksHandle::status`]); only thread/event setup
/// failures return `Err`.
pub fn start_hooks(
    shared: Arc<PipelineShared>,
    config: HooksConfig,
    toolbar: Option<Arc<crate::toolbar::ToolbarShared>>,
) -> Result<HooksHandle, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_event = unsafe { CreateEventW(None, true, false, None) }
        .map(|handle| Arc::new(StopEvent(handle)))
        .map_err(|err| format!("CreateEventW failed: {err}"))?;

    let (status_tx, status_rx) = mpsc::channel::<HookStatus>();
    let thread_stop = Arc::clone(&stop);
    let thread_event = Arc::clone(&stop_event);
    let thread = thread::Builder::new()
        .name("rustytext-hooks".into())
        .spawn(move || {
            hook_thread_main(
                shared,
                config,
                thread_stop,
                thread_event,
                status_tx,
                toolbar,
            );
        })
        .map_err(|err| format!("spawn hook thread failed: {err}"))?;

    let status = status_rx
        .recv_timeout(Duration::from_millis(2000))
        .unwrap_or_default();
    Ok(HooksHandle {
        stop,
        stop_event,
        thread: Some(thread),
        status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{GestureJob, TriggerKind, DEFAULT_QUEUE_CAPACITY};
    use rustytext_core::constants::INJECTED_INPUT_TAG;
    use rustytext_core::gesture::GestureKind;

    fn test_shared(capacity: usize) -> Arc<PipelineShared> {
        let flags = Arc::new(RuntimeFlags::new(true));
        PipelineShared::new(capacity, flags)
    }

    fn runtime_with(shared: Arc<PipelineShared>, triple: bool) -> HookRuntime {
        HookRuntime::new(
            shared,
            HooksConfig {
                gesture: GestureConfig {
                    triple_click_registered: triple,
                    ..GestureConfig::default()
                },
                // Treat every cursor as valid in unit tests (no real desktop).
                check_i_beam: false,
                keyboard_shortcuts: Vec::new(),
                invalid_shortcuts: 0,
            },
        )
    }

    fn pop_job(rt: &HookRuntime) -> GestureJob {
        rt.shared
            .queue
            .try_pop()
            .expect("expected a queued gesture job")
    }

    #[test]
    fn injected_marker_is_ignored_and_not_counted_as_input() {
        let shared = test_shared(4);
        let mut rt = runtime_with(Arc::clone(&shared), false);
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(1.0, 1.0), INJECTED_INPUT_TAG, 0);
        rt.on_mouse_message(WM_MOUSEMOVE, Point::new(50.0, 1.0), INJECTED_INPUT_TAG, 10);
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(50.0, 1.0), INJECTED_INPUT_TAG, 20);
        rt.on_key_message(VK_C.0 as u32, true, INJECTED_INPUT_TAG, 30);
        let stats = shared.snapshot();
        assert_eq!(stats.injected_ignored, 4);
        assert_eq!(stats.raw_input_events, 0);
        assert_eq!(stats.gestures_detected, 0);
        assert!(shared.queue.is_empty());

        // The same sequence without the marker produces a drag.
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(1.0, 1.0), 0, 100);
        rt.on_mouse_message(WM_MOUSEMOVE, Point::new(50.0, 1.0), 0, 110);
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(50.0, 1.0), 0, 120);
        let job = pop_job(&rt);
        assert_eq!(job.trigger.gesture(), Some(GestureKind::Drag));
        assert_eq!(job.trigger_pos, Point::new(50.0, 1.0));
        assert_eq!(shared.snapshot().gestures_detected, 1);
    }

    #[test]
    fn mouse_hook_routes_drag_double_triple_and_shift_click() {
        // Drag
        let shared = test_shared(8);
        let mut rt = runtime_with(Arc::clone(&shared), false);
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(10.0, 10.0), 0, 0);
        rt.on_mouse_message(WM_MOUSEMOVE, Point::new(40.0, 10.0), 0, 50);
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(40.0, 10.0), 0, 100);
        assert_eq!(pop_job(&rt).trigger.gesture(), Some(GestureKind::Drag));

        // Double click (triple not registered -> immediate)
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(5.0, 5.0), 0, 200);
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(5.0, 5.0), 0, 220);
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(5.0, 5.0), 0, 240);
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(5.0, 5.0), 0, 260);
        assert_eq!(
            pop_job(&rt).trigger.gesture(),
            Some(GestureKind::DoubleClick)
        );

        // Shift click
        rt.on_key_message(VK_SHIFT.0 as u32, true, 0, 300);
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(2.0, 2.0), 0, 310);
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(2.0, 2.0), 0, 330);
        rt.on_key_message(VK_SHIFT.0 as u32, false, 0, 340);
        assert_eq!(
            pop_job(&rt).trigger.gesture(),
            Some(GestureKind::ShiftClick)
        );

        // Triple click (registered): second release schedules delayed double.
        let shared = test_shared(8);
        let mut rt = runtime_with(Arc::clone(&shared), true);
        for (i, t) in [0u64, 100, 200, 300].iter().enumerate() {
            let msg = if i % 2 == 0 {
                WM_LBUTTONDOWN
            } else {
                WM_LBUTTONUP
            };
            rt.on_mouse_message(msg, Point::new(7.0, 7.0), 0, *t);
        }
        // 4 events = 2 clicks; the delayed double click fires at 300 + 500 ms.
        assert!(shared.queue.is_empty());
        rt.service(799);
        assert!(shared.queue.is_empty());
        rt.service(800);
        assert_eq!(
            pop_job(&rt).trigger.gesture(),
            Some(GestureKind::DoubleClick)
        );

        // Three complete clicks within interval -> triple on the third release.
        let shared = test_shared(8);
        let mut rt = runtime_with(Arc::clone(&shared), true);
        for (i, t) in [0u64, 50, 100, 150, 200, 250].iter().enumerate() {
            let msg = if i % 2 == 0 {
                WM_LBUTTONDOWN
            } else {
                WM_LBUTTONUP
            };
            rt.on_mouse_message(msg, Point::new(7.0, 7.0), 0, *t);
        }
        assert_eq!(
            pop_job(&rt).trigger.gesture(),
            Some(GestureKind::TripleClick)
        );
    }

    #[test]
    fn long_press_and_delayed_double_click_are_driven_by_service() {
        let shared = test_shared(4);
        let mut rt = HookRuntime::new(
            Arc::clone(&shared),
            HooksConfig {
                gesture: GestureConfig {
                    long_press_enabled: true,
                    long_press_duration_ms: 100,
                    ..GestureConfig::default()
                },
                check_i_beam: false,
                keyboard_shortcuts: Vec::new(),
                invalid_shortcuts: 0,
            },
        );
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(3.0, 3.0), 0, 0);
        assert!(shared.queue.is_empty());
        assert_eq!(rt.next_wait_ms(50), 50);
        rt.service(99);
        assert!(shared.queue.is_empty());
        rt.service(100);
        let job = pop_job(&rt);
        assert_eq!(job.trigger.gesture(), Some(GestureKind::LongPress));
        assert_eq!(job.trigger_pos, Point::new(3.0, 3.0));
        // Release after long press produces nothing else.
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(3.0, 3.0), 0, 150);
        assert!(shared.queue.is_empty());
    }

    #[test]
    fn physical_ctrl_c_marks_user_copy_but_injected_ctrl_c_does_not() {
        // Clear any stale flag from other tests.
        let _ = crate::platform::clipboard::take_user_copy_interrupt_for_test();
        let shared = test_shared(4);
        let mut rt = runtime_with(Arc::clone(&shared), false);
        rt.on_key_message(VK_C.0 as u32, true, INJECTED_INPUT_TAG, 0);
        rt.on_key_message(VK_LCONTROL.0 as u32, true, INJECTED_INPUT_TAG, 1);
        assert!(!crate::platform::clipboard::take_user_copy_interrupt_for_test());

        rt.on_key_message(VK_LCONTROL.0 as u32, true, 0, 2);
        rt.on_key_message(VK_C.0 as u32, true, 0, 3);
        assert!(crate::platform::clipboard::take_user_copy_interrupt_for_test());
        // C key release and control release do not set it again.
        rt.on_key_message(VK_C.0 as u32, false, 0, 4);
        rt.on_key_message(VK_LCONTROL.0 as u32, false, 0, 5);
        assert!(!crate::platform::clipboard::take_user_copy_interrupt_for_test());
    }

    #[test]
    fn own_process_foreground_windows_are_not_gesture_sources() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow};
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let title: Vec<u16> = "rustytext-own-window-test\0".encode_utf16().collect();
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed");
        let raw = hwnd as isize;
        assert!(crate::platform::window_belongs_to_current_process(raw));
        assert!(!source_window_accepts_gestures(Some(raw)));
        assert!(source_window_accepts_gestures(None));
        assert!(!crate::platform::window_belongs_to_current_process(0));
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn paused_or_disabled_flags_suppress_gestures_and_reset_sequence() {
        let shared = test_shared(4);
        let mut rt = runtime_with(Arc::clone(&shared), true);
        // First click recorded.
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(1.0, 1.0), 0, 0);
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(1.0, 1.0), 0, 30);
        // Worker capture suspension suppresses subsequent input completely.
        {
            let _guard = shared.flags.suspend();
            rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(1.0, 1.0), 0, 40);
            rt.on_mouse_message(WM_LBUTTONUP, Point::new(1.0, 1.0), 0, 60);
        }
        assert!(shared.queue.is_empty());
        // Disabling settings also pauses and clears the pending sequence.
        shared.flags.set_enabled(false);
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(1.0, 1.0), 0, 80);
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(1.0, 1.0), 0, 100);
        assert!(shared.queue.is_empty());
        shared.flags.set_enabled(true);
        // A fresh click must not pair with the click recorded before pausing.
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(1.0, 1.0), 0, 120);
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(1.0, 1.0), 0, 140);
        assert!(shared.queue.is_empty());
        // A second fresh click within the interval yields a delayed double click.
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(1.0, 1.0), 0, 160);
        rt.on_mouse_message(WM_LBUTTONUP, Point::new(1.0, 1.0), 0, 180);
        assert!(shared.queue.is_empty());
        rt.service(680);
        assert_eq!(
            pop_job(&rt).trigger.gesture(),
            Some(GestureKind::DoubleClick)
        );
    }

    #[test]
    fn full_queue_through_runtime_drops_oldest_and_counts() {
        let shared = test_shared(2);
        let mut rt = runtime_with(Arc::clone(&shared), false);
        // Three separate drag gestures.
        for i in 0..3u64 {
            let base = i * 1000;
            rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(1.0, 1.0), 0, base);
            rt.on_mouse_message(WM_MOUSEMOVE, Point::new(20.0, 1.0), 0, base + 10);
            rt.on_mouse_message(WM_LBUTTONUP, Point::new(20.0, 1.0), 0, base + 20);
        }
        let stats = shared.snapshot();
        assert_eq!(stats.gestures_detected, 3);
        assert_eq!(stats.enqueued, 3);
        assert_eq!(stats.queue_dropped_oldest, 1);
        assert_eq!(shared.queue.len(), 2);
        // Queue contains the two newest generations (2 and 3); the oldest
        // (generation 1) was evicted when the third drag arrived.
        let first = pop_job(&rt);
        assert_eq!(first.generation, 2);
        assert_eq!(first.trigger_pos, Point::new(20.0, 1.0));
        let second = pop_job(&rt);
        assert_eq!(second.generation, 3);
        assert_eq!(second.trigger.gesture(), Some(GestureKind::Drag));
        assert!(shared.queue.is_empty());
    }

    #[test]
    fn config_derivation_matches_reference_defaults_and_shortcut_presence() {
        let mut config = ConfigFile::default();
        let hooks = HooksConfig::from_config(&config);
        assert!(!hooks.gesture.triple_click_registered);
        assert!(!hooks.gesture.long_press_enabled);
        assert_eq!(hooks.gesture.long_press_duration_ms, 1000);
        assert!(hooks.check_i_beam);
        assert!(hooks.keyboard_shortcuts.is_empty());
        assert_eq!(hooks.invalid_shortcuts, 0);

        config
            .shortcuts
            .insert(TRIPLE_CLICK_SHORTCUT.to_string(), Default::default());
        config
            .shortcuts
            .insert("Control+Shift+KeyS".to_string(), Default::default());
        let disabled = rustytext_core::model::Shortcut {
            disabled: true,
            ..Default::default()
        };
        config.shortcuts.insert("Alt+KeyD".to_string(), disabled);
        config
            .shortcuts
            .insert("bad-shortcut".to_string(), Default::default());
        config.settings.long_press = true;
        config.settings.long_press_duration = 1500;
        config.settings.i_beam_cursor = false;
        let hooks = HooksConfig::from_config(&config);
        assert!(hooks.gesture.triple_click_registered);
        assert!(hooks.gesture.long_press_enabled);
        assert_eq!(hooks.gesture.long_press_duration_ms, 1500);
        assert!(!hooks.check_i_beam);
        assert_eq!(hooks.keyboard_shortcuts.len(), 1);
        assert_eq!(hooks.keyboard_shortcuts[0].1, "Control+Shift+KeyS");
        assert_eq!(hooks.invalid_shortcuts, 1);
    }

    fn runtime_with_shortcuts(
        shared: Arc<PipelineShared>,
        shortcuts: Vec<(KeyboardShortcut, String)>,
    ) -> HookRuntime {
        HookRuntime::new(
            shared,
            HooksConfig {
                gesture: GestureConfig::default(),
                check_i_beam: false,
                keyboard_shortcuts: shortcuts,
                invalid_shortcuts: 0,
            },
        )
    }

    #[test]
    fn keyboard_shortcut_fires_on_key_release_with_exact_modifiers_and_ignores_injected() {
        let shared = test_shared(8);
        let parsed = KeyboardShortcut::parse("Control+Shift+KeyS").unwrap();
        let mut rt = runtime_with_shortcuts(
            Arc::clone(&shared),
            vec![(parsed, "Control+Shift+KeyS".to_string())],
        );
        // Key down never enqueues the shortcut; only release does.
        rt.on_key_message(VK_CONTROL.0 as u32, true, 0, 10);
        rt.on_key_message(VK_SHIFT.0 as u32, true, 0, 11);
        rt.on_key_message(0x53, true, 0, 12);
        assert!(shared.queue.is_empty());
        rt.on_key_message(0x53, false, 0, 20);
        let job = pop_job(&rt);
        assert_eq!(
            job.trigger,
            TriggerKind::Shortcut("Control+Shift+KeyS".into())
        );
        assert_eq!(job.trigger.gesture(), None);
        assert_eq!(job.trigger.shortcut_name(), "Control+Shift+KeyS");
        let snap = shared.snapshot();
        assert_eq!(snap.shortcuts_detected, 1);
        assert_eq!(snap.gestures_detected, 0);
        assert_eq!(snap.last_gesture, None);

        // Modifier release alone triggers nothing.
        rt.on_key_message(VK_SHIFT.0 as u32, false, 0, 30);
        rt.on_key_message(VK_CONTROL.0 as u32, false, 0, 31);
        assert!(shared.queue.is_empty());

        // Extra modifier held: exact-match rule rejects the shortcut.
        rt.on_key_message(VK_CONTROL.0 as u32, true, 0, 40);
        rt.on_key_message(VK_SHIFT.0 as u32, true, 0, 41);
        rt.on_key_message(VK_MENU.0 as u32, true, 0, 42);
        rt.on_key_message(0x53, false, 0, 50);
        assert!(shared.queue.is_empty());
        // Injected release is ignored entirely.
        rt.on_key_message(0x53, false, INJECTED_INPUT_TAG, 51);
        assert!(shared.queue.is_empty());
        rt.on_key_message(VK_MENU.0 as u32, false, 0, 52);
        rt.on_key_message(VK_SHIFT.0 as u32, false, 0, 53);
        rt.on_key_message(VK_CONTROL.0 as u32, false, 0, 54);

        // Disabled runtime suppresses shortcuts as well.
        shared.flags.set_enabled(false);
        rt.sync_pause();
        rt.on_key_message(VK_CONTROL.0 as u32, true, 0, 60);
        rt.on_key_message(VK_SHIFT.0 as u32, true, 0, 61);
        rt.on_key_message(0x53, false, 0, 70);
        assert!(shared.queue.is_empty());
        assert_eq!(shared.snapshot().shortcuts_detected, 1);

        // Re-enable while modifiers are still held: release now fires.
        shared.flags.set_enabled(true);
        rt.sync_pause();
        rt.on_key_message(0x53, false, 0, 80);
        let job = pop_job(&rt);
        assert_eq!(
            job.trigger,
            TriggerKind::Shortcut("Control+Shift+KeyS".into())
        );
        assert_eq!(shared.snapshot().shortcuts_detected, 2);
    }

    #[test]
    fn default_queue_capacity_is_bounded() {
        assert_eq!(DEFAULT_QUEUE_CAPACITY, 64);
        let shared = test_shared(DEFAULT_QUEUE_CAPACITY);
        assert_eq!(shared.queue.len(), 0);
    }

    #[test]
    fn toolbar_dismiss_routes_outside_click_key_and_wheel() {
        use crate::toolbar::{HideReason, ToolbarShared};
        let shared = test_shared(8);
        let toolbar = ToolbarShared::new(true);
        let mut rt = HookRuntime::with_toolbar(
            Arc::clone(&shared),
            HooksConfig {
                gesture: GestureConfig::default(),
                check_i_beam: false,
                keyboard_shortcuts: Vec::new(),
                invalid_shortcuts: 0,
            },
            Some(Arc::clone(&toolbar)),
        );
        let rect = rustytext_core::toolbar::Rect {
            left: 100,
            top: 100,
            right: 300,
            bottom: 140,
        };
        toolbar.set_visible(true, Some(rect), 0);

        // A press inside the toolbar window is left to the toolbar itself.
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(150.0, 120.0), 0, 0);
        assert_eq!(toolbar.hide_request_count(), 0);

        // A press outside hides it.
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(50.0, 50.0), 0, 10);
        assert_eq!(toolbar.hide_request_count(), 1);
        assert_eq!(toolbar.last_hide_reason(), Some(HideReason::OutsideClick));

        // Any physical key press hides it.
        toolbar.set_visible(true, Some(rect), 0);
        rt.on_key_message(VK_SHIFT.0 as u32, true, 0, 20);
        assert_eq!(toolbar.hide_request_count(), 2);
        assert_eq!(toolbar.last_hide_reason(), Some(HideReason::KeyPress));

        // Wheel hides it when toolbarHideOnScroll is enabled.
        toolbar.set_visible(true, Some(rect), 0);
        rt.on_mouse_message(WM_MOUSEWHEEL, Point::new(10.0, 10.0), 0, 30);
        assert_eq!(toolbar.hide_request_count(), 3);
        assert_eq!(toolbar.last_hide_reason(), Some(HideReason::Wheel));

        // Injected events never dismiss the toolbar.
        toolbar.set_visible(true, Some(rect), 0);
        rt.on_mouse_message(WM_LBUTTONDOWN, Point::new(1.0, 1.0), INJECTED_INPUT_TAG, 40);
        assert_eq!(toolbar.hide_request_count(), 3);

        // Disabled hide-on-scroll: wheel is ignored.
        let quiet = ToolbarShared::new(false);
        quiet.set_visible(true, Some(rect), 0);
        let mut rt2 = HookRuntime::with_toolbar(
            Arc::clone(&shared),
            HooksConfig {
                gesture: GestureConfig::default(),
                check_i_beam: false,
                keyboard_shortcuts: Vec::new(),
                invalid_shortcuts: 0,
            },
            Some(Arc::clone(&quiet)),
        );
        rt2.on_mouse_message(WM_MOUSEWHEEL, Point::new(10.0, 10.0), 0, 50);
        assert_eq!(quiet.hide_request_count(), 0);
    }

    #[test]
    fn applying_a_new_config_swaps_shortcuts_and_gesture_policy_in_place() {
        let shared = test_shared(8);
        let mut rt = runtime_with_shortcuts(Arc::clone(&shared), Vec::new());
        // Control is held; with no registered group the release fires nothing.
        rt.on_key_message(VK_CONTROL.0 as u32, true, 0, 10);
        rt.on_key_message(0x53, false, 0, 20);
        assert!(shared.queue.is_empty());

        let parsed = KeyboardShortcut::parse("Control+KeyS").unwrap();
        rt.apply_config(HooksConfig {
            gesture: GestureConfig {
                triple_click_registered: true,
                long_press_enabled: true,
                long_press_duration_ms: 200,
            },
            check_i_beam: false,
            keyboard_shortcuts: vec![(parsed, "Control+KeyS".to_string())],
            invalid_shortcuts: 0,
        });

        // The held modifier survives the swap, so the release now fires.
        rt.on_key_message(0x53, false, 0, 30);
        let job = pop_job(&rt);
        assert_eq!(job.trigger, TriggerKind::Shortcut("Control+KeyS".into()));
        assert!(rt.detector.config().triple_click_registered);
        assert!(rt.detector.config().long_press_enabled);

        // Removing the group again stops it without touching the thread.
        rt.apply_config(HooksConfig {
            gesture: GestureConfig::default(),
            check_i_beam: false,
            keyboard_shortcuts: Vec::new(),
            invalid_shortcuts: 0,
        });
        rt.on_key_message(0x53, false, 0, 40);
        assert!(shared.queue.is_empty());
        assert!(!rt.detector.config().triple_click_registered);
    }

    /// Real hook install/uninstall on the interactive desktop. Kept ignored
    /// because it attaches global low-level hooks; run explicitly with
    /// `cargo test -p rustytext-native -- --ignored --test-threads=1`.
    #[test]
    #[ignore]
    fn real_low_level_hooks_install_and_stop_cleanly() {
        let shared = test_shared(DEFAULT_QUEUE_CAPACITY);
        let handle = start_hooks(
            Arc::clone(&shared),
            HooksConfig {
                gesture: GestureConfig::default(),
                check_i_beam: true,
                keyboard_shortcuts: Vec::new(),
                invalid_shortcuts: 0,
            },
            None,
        )
        .expect("start hooks");
        let status = handle.status();
        assert!(status.mouse, "WH_MOUSE_LL installation failed");
        assert!(status.keyboard, "WH_KEYBOARD_LL installation failed");
        thread::sleep(Duration::from_millis(150));
        handle.stop();
    }
}
