//! Native Win32 selection toolbar (T11).
//!
//! Why a native window instead of gpui-kit: the GPUI runtime is started on
//! demand (see `ui.rs`) and cold start measured ~0.9 s, far above the handover
//! latency goal for showing the toolbar after a gesture (P95 <= 150 ms). This
//! window uses `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST`, so showing
//! and clicking it never activates it or steals focus from the source app, and
//! it lives on the existing Win32 message loop with minimal memory cost.
//!
//! The window is created lazily on first use and kept hidden afterwards.
//! Selection text and rules are cleared from memory whenever the toolbar hides.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rustytext_core::constants::{
    GROUP_MARK, POPUP_OPACITY_MAX, POPUP_OPACITY_MIN, TOOLBAR_OPACITY_MAX, TOOLBAR_OPACITY_MIN,
};
use rustytext_core::gesture::Point;
use rustytext_core::toolbar::{group_actions, place_toolbar, MonitorInfo, Rect, ToolbarEntry};

use windows_sys::Win32::Foundation::{
    GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteObject,
    EndPaint, FillRect, FrameRect, GetDC, GetTextExtentPoint32W, InvalidateRect, ReleaseDC,
    SelectObject, SetBkMode, SetTextColor, TextOutW, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BLENDFUNCTION, DEFAULT_GUI_FONT, DIB_RGB_COLORS, HDC, HGDIOBJ, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowRect, IsWindowVisible, KillTimer, LoadCursorW, PostMessageW,
    RegisterClassW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, UpdateLayeredWindow,
    GWL_EXSTYLE, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_DESTROY, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

/// `WM_MOUSELEAVE` is not exported by windows-sys 0.61.
const WM_MOUSELEAVE: u32 = 0x02A3;

use crate::actions::{
    execute_rule_action_with, format_action_error, ActionOps, ActionReport, ActionServices,
    ActionStats, PlatformOps, ToolbarRequest,
};
use crate::ai::AiEngine;
use crate::config_cell::ConfigCell;
use crate::history::HistoryHandle;
use crate::platform;
use crate::script::ScriptRunner;

pub const TOOLBAR_WINDOW_TITLE: &str = "RustyText Toolbar";
const TOOLBAR_CLASS: &str = "RustyTextToolbar";
const TOOLTIP_CLASS: &str = "RustyTextToolbarTooltip";
const POPUP_CLASS: &str = "RustyTextToolbarPopup";
const POPUP_WINDOW_TITLE: &str = "RustyText Toolbar More";

/// Posted by the hook thread (or anyone) to ask the toolbar window to hide.
pub const WM_TOOLBAR_HIDE: u32 = WM_APP + 20;
const WM_RESULT_POINTER_PRESS: u32 = WM_APP + 21;

const TIMER_AUTO_HIDE: usize = 1;
const TIMER_ERROR_HIDE: usize = 2;
const ERROR_DISPLAY_MS: u32 = 3000;

struct ToolbarPalette {
    bg: u32,
    border: u32,
    hover: u32,
    pressed: u32,
    text: u32,
    text_hover: u32,
    error: u32,
}

impl ToolbarPalette {
    fn current() -> Self {
        use crate::theme::{colorref, native_is_dark, DARK_SURFACE, DARK_TEXT};
        if native_is_dark() {
            Self {
                bg: colorref(DARK_SURFACE),
                border: colorref(0x484848),
                hover: colorref(0x303030),
                pressed: colorref(0x424242),
                text: colorref(DARK_TEXT),
                text_hover: colorref(0xffffff),
                error: colorref(0xffb4ac),
            }
        } else {
            Self {
                bg: colorref(0xf8f9fb),
                border: colorref(0xdee2e8),
                hover: colorref(0xe8ecf5),
                pressed: colorref(0xd6def0),
                text: colorref(0x1f2937),
                text_hover: colorref(0x1f2544),
                error: colorref(0xb91c1c),
            }
        }
    }
}

/// Why the toolbar was hidden (diagnostics only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HideReason {
    OutsideClick = 1,
    KeyPress = 2,
    Wheel = 3,
    Disabled = 6,
    OpenSettings = 7,
    Shutdown = 8,
    Fullscreen = 9,
    SessionLocked = 10,
    PowerSuspended = 11,
}

impl HideReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::OutsideClick => "outside_click",
            Self::KeyPress => "key_press",
            Self::Wheel => "wheel",
            Self::Disabled => "disabled",
            Self::OpenSettings => "open_settings",
            Self::Shutdown => "shutdown",
            Self::Fullscreen => "fullscreen",
            Self::SessionLocked => "session_locked",
            Self::PowerSuspended => "power_suspended",
        }
    }
}

/// Thread-safe toolbar visibility state shared with the hook thread.
pub struct ToolbarShared {
    visible: AtomicBool,
    rect: Mutex<Option<Rect>>,
    hwnd: AtomicIsize,
    hide_on_scroll: AtomicBool,
    hide_requests: AtomicU64,
    last_reason: Mutex<Option<HideReason>>,
    /// Screen rectangle of the open overflow popup, so hook clicks inside it
    /// do not dismiss the toolbar (the popup handles them itself).
    popup_rect: Mutex<Option<Rect>>,
}

impl ToolbarShared {
    pub fn new(hide_on_scroll: bool) -> Arc<Self> {
        Arc::new(Self {
            visible: AtomicBool::new(false),
            rect: Mutex::new(None),
            hwnd: AtomicIsize::new(0),
            hide_on_scroll: AtomicBool::new(hide_on_scroll),
            hide_requests: AtomicU64::new(0),
            last_reason: Mutex::new(None),
            popup_rect: Mutex::new(None),
        })
    }

    pub(crate) fn set_popup_rect(&self, rect: Option<Rect>) {
        *self.popup_rect.lock().unwrap_or_else(|e| e.into_inner()) = rect;
    }

    /// Applies `settings.toolbarHideOnScroll` live after a settings save.
    pub fn set_hide_on_scroll(&self, hide_on_scroll: bool) {
        self.hide_on_scroll.store(hide_on_scroll, Ordering::Relaxed);
    }

    pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::SeqCst)
    }

    pub fn bounds(&self) -> Option<Rect> {
        *self.rect.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn set_visible(&self, visible: bool, rect: Option<Rect>, hwnd: isize) {
        self.visible.store(visible, Ordering::SeqCst);
        *self.rect.lock().unwrap_or_else(|e| e.into_inner()) = rect;
        if visible {
            self.hwnd.store(hwnd, Ordering::SeqCst);
        }
    }

    pub fn on_pointer_press(&self, pos: Point) {
        let hwnd = self.hwnd.load(Ordering::Acquire) as HWND;
        if !hwnd.is_null() {
            unsafe {
                PostMessageW(
                    hwnd,
                    WM_RESULT_POINTER_PRESS,
                    pos.x as i32 as WPARAM,
                    pos.y as i32 as LPARAM,
                );
            }
        }
    }

    fn clear_hwnd(&self) {
        self.hwnd.store(0, Ordering::SeqCst);
    }

    /// Posts a hide request to the toolbar window; returns true when a visible
    /// toolbar was asked to hide. Safe to call from the hook thread.
    pub fn request_hide(&self, reason: HideReason) -> bool {
        if !self.visible.load(Ordering::SeqCst) {
            return false;
        }
        self.hide_requests.fetch_add(1, Ordering::Relaxed);
        *self.last_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
        let hwnd = self.hwnd.load(Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(hwnd as HWND, WM_TOOLBAR_HIDE, reason as usize, 0);
            }
        }
        true
    }

    /// Left button press: hide only when the point is outside the toolbar,
    /// matching the reference `hide_toolbar(true)`.
    pub fn on_left_press(&self, pos: Point) -> bool {
        if !self.visible.load(Ordering::SeqCst) {
            return false;
        }
        let x = pos.x.round() as i32;
        let y = pos.y.round() as i32;
        let inside_toolbar = self.bounds().is_some_and(|rect| rect.contains(x, y));
        let inside_popup = self
            .popup_rect
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|rect| rect.contains(x, y));
        let inside = inside_toolbar || inside_popup;
        if inside {
            false
        } else {
            self.request_hide(HideReason::OutsideClick)
        }
    }

    /// Any physical key press hides the toolbar.
    pub fn on_key_press(&self) -> bool {
        self.request_hide(HideReason::KeyPress)
    }

    /// Mouse wheel hides the toolbar when `toolbarHideOnScroll` is enabled.
    pub fn on_wheel(&self) -> bool {
        if self.hide_on_scroll.load(Ordering::Relaxed) {
            self.request_hide(HideReason::Wheel)
        } else {
            false
        }
    }

    #[cfg(test)]
    pub fn hide_request_count(&self) -> u64 {
        self.hide_requests.load(Ordering::Relaxed)
    }

    pub fn last_hide_reason(&self) -> Option<HideReason> {
        *self.last_reason.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Source of the secondary popup page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum PopupMode {
    #[default]
    Overflow,
    Group {
        group_id: String,
        /// True when the group was opened from the overflow popup, in which
        /// case a "返回更多" row is shown at the top.
        from_overflow: bool,
    },
}

/// Native layered popup listing overflow actions or a user-defined action
/// group. Owned by the toolbar window state; the WndProc receives the same
/// state pointer through `GWLP_USERDATA`.
#[derive(Default)]
struct PopupState {
    hwnd: isize,
    toolbar_hwnd: isize,
    mode: PopupMode,
    /// Toolbar hit-test index of the trigger currently owning the popup.
    open_for: Option<usize>,
    /// Whether `entries[0]` is a synthetic "返回更多" row.
    back_row: bool,
    entries: Vec<ToolbarEntry>,
    /// Rows in popup client coordinates.
    item_rects: Vec<Rect>,
    width: i32,
    height: i32,
    screen_rect: Rect,
    hover: Option<usize>,
    pressed: Option<usize>,
    tracking: bool,
    open: bool,
    font: isize,
    font_owned: bool,
    scale: f64,
    monitor_scale: f64,
}

impl Drop for PopupState {
    fn drop(&mut self) {
        if self.font_owned && self.font != 0 {
            unsafe {
                let _ = DeleteObject(self.font as HGDIOBJ);
            }
        }
        if self.hwnd != 0 {
            unsafe {
                let _ = DestroyWindow(self.hwnd as HWND);
            }
            self.hwnd = 0;
        }
    }
}

/// State owned by the toolbar window procedure (pointer stored in GWLP_USERDATA).
struct ToolbarWindowState {
    shared: Arc<ToolbarShared>,
    config: ConfigCell,
    stats: Arc<ActionStats>,
    ops: Box<dyn ActionOps>,
    ai: Option<Arc<AiEngine>>,
    scripts: Option<Arc<ScriptRunner>>,
    history: Option<Arc<HistoryHandle>>,
    selection: String,
    shortcut: String,
    source_window: Option<isize>,
    _source_app: Option<String>,
    write_back: bool,
    ocr_session: Option<u64>,
    result_popup: Option<crate::result_popup::ResultPopup>,
    pinned_results: Vec<crate::result_popup::ResultPopup>,
    items: Vec<ToolbarEntry>,
    item_rects: Vec<Rect>,
    /// Actions beyond the configured toolbar limit, listed in the popup.
    overflow: Vec<ToolbarEntry>,
    /// "More" trigger rect at the far right when `overflow` is non-empty.
    more_rect: Option<Rect>,
    popup: PopupState,
    /// Whether button labels are drawn; false renders icons only with a tooltip.
    show_text: bool,
    /// Dedicated hover tooltip window, created lazily.
    tooltip_hwnd: isize,
    error_rect: Option<Rect>,
    hover: Option<usize>,
    pressed: Option<usize>,
    font: isize,
    font_owned: bool,
    scale: f64,
    /// Monitor DPI scale (without the toolbar-size factor), used for chrome
    /// such as rounded corners and the border stroke.
    monitor_scale: f64,
    anchor: Point,
    mouse_anchor: bool,
    error: Option<String>,
    pointer_inside: bool,
    auto_hide_delay_ms: u32,
}

impl Drop for ToolbarWindowState {
    fn drop(&mut self) {
        if self.font_owned && self.font != 0 {
            unsafe {
                let _ = DeleteObject(self.font as HGDIOBJ);
            }
        }
    }
}

/// UI-thread owner of the native toolbar window.
pub struct ToolbarController {
    shared: Arc<ToolbarShared>,
    config: ConfigCell,
    stats: Arc<ActionStats>,
    hwnd: isize,
    state: Option<Box<ToolbarWindowState>>,
    ops_factory: Option<Box<dyn FnOnce() -> Box<dyn ActionOps>>>,
    ai: Option<Arc<AiEngine>>,
    scripts: Option<Arc<ScriptRunner>>,
    history: Option<Arc<HistoryHandle>>,
}

impl ToolbarController {
    /// Creates the controller around the shared, hot-swappable snapshot, so
    /// saved toolbar placement settings and rules apply to the next
    /// presentation without recreating the window.
    pub fn with_config_cell(
        shared: Arc<ToolbarShared>,
        config: ConfigCell,
        stats: Arc<ActionStats>,
    ) -> Self {
        Self {
            shared,
            config,
            stats,
            hwnd: 0,
            state: None,
            ops_factory: Some(Box::new(|| Box::new(PlatformOps) as Box<dyn ActionOps>)),
            ai: None,
            scripts: None,
            history: None,
        }
    }

    /// Attach the process-owned AI engine for `prompt-*` rule clicks.
    pub fn with_ai(mut self, ai: Arc<AiEngine>) -> Self {
        self.ai = Some(ai);
        self
    }

    /// Attach the on-demand script runner for `script-*` rule clicks.
    pub fn with_scripts(mut self, scripts: Arc<ScriptRunner>) -> Self {
        self.scripts = Some(scripts);
        self
    }

    /// Attach the process-owned history store for `history: true` rule clicks.
    pub fn with_history(mut self, history: Arc<HistoryHandle>) -> Self {
        self.history = Some(history);
        self
    }

    fn ensure_window(&mut self) -> Result<(), String> {
        if self.hwnd != 0 {
            return Ok(());
        }
        register_class()?;
        let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
        if hinstance.is_null() {
            return Err("GetModuleHandleW failed".into());
        }
        let class = wide(TOOLBAR_CLASS);
        let title = wide(TOOLBAR_WINDOW_TITLE);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(format!("CreateWindowExW(toolbar) failed: {}", unsafe {
                GetLastError()
            }));
        }
        let ops = match self.ops_factory.take() {
            Some(factory) => factory(),
            None => Box::new(PlatformOps),
        };
        let state = Box::new(ToolbarWindowState {
            shared: Arc::clone(&self.shared),
            config: self.config.clone(),
            stats: Arc::clone(&self.stats),
            ops,
            ai: self.ai.clone(),
            scripts: self.scripts.clone(),
            history: self.history.clone(),
            selection: String::new(),
            shortcut: String::new(),
            source_window: None,
            _source_app: None,
            write_back: true,
            ocr_session: None,
            result_popup: None,
            pinned_results: Vec::new(),
            items: Vec::new(),
            item_rects: Vec::new(),
            overflow: Vec::new(),
            more_rect: None,
            popup: PopupState::default(),
            show_text: true,
            tooltip_hwnd: 0,
            error_rect: None,
            hover: None,
            pressed: None,
            font: 0,
            font_owned: false,
            scale: 1.0,
            monitor_scale: 1.0,
            anchor: Point::new(0.0, 0.0),
            mouse_anchor: true,
            error: None,
            pointer_inside: false,
            auto_hide_delay_ms: 0,
        });
        let state_ptr = &*state as *const ToolbarWindowState as isize;
        unsafe {
            SetWindowLongPtrW(
                hwnd,
                windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                state_ptr,
            );
        }
        self.hwnd = hwnd as isize;
        self.state = Some(state);
        self.shared.hwnd.store(self.hwnd, Ordering::Release);
        Ok(())
    }

    pub fn refresh_appearance(&mut self) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        let hwnd = self.hwnd as HWND;
        if unsafe { IsWindowVisible(hwnd) } != 0 {
            render_window(hwnd, state);
            if popup_is_open(state) {
                render_popup(state);
            }
            if state.tooltip_hwnd != 0 {
                unsafe { InvalidateRect(state.tooltip_hwnd as HWND, std::ptr::null(), 0) };
            }
        }
        for popup in state
            .result_popup
            .iter_mut()
            .chain(&mut state.pinned_results)
        {
            popup.refresh_appearance();
        }
    }

    /// Refresh only the window opened by the corresponding toolbar action.
    /// Closing it does not cancel the process-owned session.
    pub fn refresh_ai_result(&mut self) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        if let Some(popup) = state.result_popup.as_mut() {
            if !popup.visible() {
                state.result_popup = None;
            } else {
                popup.sync();
            }
        }
        state.pinned_results.retain_mut(|popup| {
            if popup.visible() {
                popup.sync();
                true
            } else {
                false
            }
        });
    }

    pub fn show_pending_prompt(
        &mut self,
        title: &str,
        draft: Arc<crate::actions::PendingPrompt>,
        anchor: Point,
        source_window: Option<isize>,
    ) -> Result<(), String> {
        self.ensure_window()?;
        let state = self.state.as_mut().expect("toolbar state");
        hide_state(self.hwnd as HWND, state);
        state.source_window = source_window;
        let config = state.config.load();
        open_result(
            state,
            crate::result_popup::ResultRequest::PendingPrompt(draft),
            title,
            anchor,
            &config.settings,
            None,
        )
    }

    /// Presents plain output from a quiet rule (script or builtin) in the
    /// shared result popup window without showing the toolbar itself.
    pub fn show_result_text(
        &mut self,
        title: &str,
        text: String,
        source: String,
        anchor: Point,
        source_window: Option<isize>,
    ) -> Result<(), String> {
        self.ensure_window()?;
        let state = self.state.as_mut().expect("toolbar state");
        hide_state(self.hwnd as HWND, state);
        state.source_window = source_window;
        let config = state.config.load();
        open_result(
            state,
            crate::result_popup::ResultRequest::Text { text, source },
            title,
            anchor,
            &config.settings,
            None,
        )
    }

    /// Shows (or replaces) the toolbar for `request`. Returns the physical
    /// rectangle it occupies.
    pub fn show(&mut self, request: ToolbarRequest) -> Result<Rect, String> {
        self.ensure_window()?;
        let hwnd = self.hwnd as HWND;
        let state = self.state.as_mut().expect("toolbar state");
        if self.shared.is_visible() {
            hide_state(hwnd, state);
        }
        hide_popup(state);

        let anchor = match request.bounds {
            Some(bounds) => (Point::new(bounds.right, bounds.bottom), false),
            None => (request.trigger_pos, true),
        };
        state.anchor = anchor.0;
        state.mouse_anchor = anchor.1;
        let monitor = monitor_for(anchor.0);
        let config = self.config.load();
        let size_factor = config.settings.toolbar_scale_factor();
        let layout_scale = monitor.scale * size_factor;
        state.scale = layout_scale;
        state.monitor_scale = monitor.scale;

        let (font, owned) = make_font(layout_scale)?;
        replace_font(state, font, owned);

        let height = (40.0 * layout_scale).round().max(24.0) as i32;
        let item_top = (4.0 * layout_scale).round() as i32;
        let spacing = (2.0 * layout_scale).round() as i32;
        let outer = (4.0 * layout_scale).round() as i32;

        let show_text = config.settings.toolbar_show_text;

        let mut rects = Vec::with_capacity(request.entries.len());
        let mut x = outer;
        for entry in &request.entries {
            let text_w = if show_text {
                measure_text(hwnd, state.font, &entry.label)
            } else {
                0
            };
            let item_w = toolbar_item_width(text_w, layout_scale, show_text);
            rects.push(Rect {
                left: x,
                top: item_top,
                right: x + item_w,
                bottom: height - item_top,
            });
            x += item_w + spacing;
        }
        // The "more" trigger is icon-only and appended after the visible
        // actions whenever the rules produced overflow entries.
        let more_rect = if request.overflow.is_empty() {
            None
        } else {
            let item_w = toolbar_item_width(0, layout_scale, false);
            let rect = Rect {
                left: x,
                top: item_top,
                right: x + item_w,
                bottom: height - item_top,
            };
            x += item_w + spacing;
            Some(rect)
        };
        let width = if rects.is_empty() && more_rect.is_none() {
            (80.0 * layout_scale).round() as i32
        } else {
            x - spacing + outer
        };

        let additional = (
            config.settings.toolbar_position_offset_x as i32,
            config.settings.toolbar_position_offset_y as i32,
        );
        let (screen_x, screen_y) = place_toolbar(
            config.settings.toolbar_position,
            anchor.1,
            anchor.0,
            (width, height),
            monitor,
            additional,
        );
        let rect = Rect {
            left: screen_x,
            top: screen_y,
            right: screen_x + width,
            bottom: screen_y + height,
        };

        state.selection = request.selection;
        state.shortcut = request.shortcut;
        state.source_window = request.source_window;
        state._source_app = request.source_app;
        state.write_back = request.write_back;
        state.ocr_session = request.ocr_session;
        state.items = request.entries;
        state.item_rects = rects;
        state.overflow = request.overflow;
        state.more_rect = more_rect;
        state.show_text = show_text;
        state.hover = None;
        state.pressed = None;
        state.error = None;
        state.pointer_inside = false;
        let auto_delay = if config.settings.toolbar_auto_hide {
            let seconds = config.settings.toolbar_auto_hide_delay.clamp(1, 10) as u32;
            Some(seconds.saturating_mul(1000))
        } else {
            None
        };
        state.auto_hide_delay_ms = auto_delay.unwrap_or(0);

        present_window(hwnd, state, rect, monitor.scale);
        if let Some(delay) = auto_delay {
            unsafe {
                SetTimer(hwnd, TIMER_AUTO_HIDE, delay, None);
            }
        }
        Ok(rect)
    }

    pub fn hide(&mut self, _reason: HideReason) {
        if self.hwnd == 0 {
            return;
        }
        if let Some(state) = self.state.as_mut() {
            hide_state(self.hwnd as HWND, state);
        }
    }

    /// Hides the toolbar only when the visible request belongs to the given
    /// OCR session. Called when that session's text layer closes.
    pub fn hide_if_ocr_session(&mut self, session_id: u64) {
        if self.hwnd == 0 {
            return;
        }
        let matches = self
            .state
            .as_ref()
            .is_some_and(|state| state.ocr_session == Some(session_id));
        if matches {
            if let Some(state) = self.state.as_mut() {
                hide_state(self.hwnd as HWND, state);
            }
        }
    }

    /// Diagnostic snapshot of the native window (smoke verification only).
    pub fn window_diag(&self) -> Option<ToolbarDiag> {
        if self.hwnd == 0 {
            return None;
        }
        unsafe {
            let hwnd = self.hwnd as HWND;
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let visible = IsWindowVisible(hwnd) != 0;
            let mut rect: RECT = std::mem::zeroed();
            let _ = GetWindowRect(hwnd, &mut rect);
            Some(ToolbarDiag {
                ex_style,
                visible,
                rect: Rect {
                    left: rect.left,
                    top: rect.top,
                    right: rect.right,
                    bottom: rect.bottom,
                },
            })
        }
    }
}

/// Native window diagnostics for `--toolbar-smoke-ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolbarDiag {
    pub ex_style: u32,
    pub visible: bool,
    pub rect: Rect,
}

impl ToolbarDiag {
    pub fn noactivate(&self) -> bool {
        self.ex_style & WS_EX_NOACTIVATE != 0
    }

    pub fn topmost(&self) -> bool {
        self.ex_style & WS_EX_TOPMOST != 0
    }

    pub fn toolwindow(&self) -> bool {
        self.ex_style & WS_EX_TOOLWINDOW != 0
    }
}

impl Drop for ToolbarController {
    fn drop(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                let hwnd = self.hwnd as HWND;
                let _ = KillTimer(hwnd, TIMER_AUTO_HIDE);
                let _ = KillTimer(hwnd, TIMER_ERROR_HIDE);
                let _ = SetWindowLongPtrW(
                    hwnd,
                    windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                    0,
                );
                let _ = ShowWindow(hwnd, SW_HIDE);
                let _ = DestroyWindow(hwnd);
            }
            self.hwnd = 0;
        }
        self.state.take();
        self.shared.set_visible(false, None, 0);
        self.shared.clear_hwnd();
    }
}

// ---------------------------------------------------------------------------
// Window state helpers (must stay consistent with WndProc)
// ---------------------------------------------------------------------------

fn hide_state(hwnd: HWND, state: &mut ToolbarWindowState) {
    hide_tooltip(state);
    hide_popup(state);
    unsafe {
        let _ = KillTimer(hwnd, TIMER_AUTO_HIDE);
        let _ = KillTimer(hwnd, TIMER_ERROR_HIDE);
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    state.shared.set_visible(false, None, hwnd as isize);
    state.items.clear();
    state.item_rects.clear();
    state.overflow.clear();
    state.more_rect = None;
    state.hover = None;
    state.pressed = None;
    state.selection.clear();
    state.shortcut.clear();
    state.error = None;
    state.pointer_inside = false;
    state.error_rect = None;
}

/// Position and present the toolbar surface.
///
/// The window is a per-pixel-alpha layered window: content is rendered into a
/// software-composited premultiplied BGRA surface and pushed with
/// `UpdateLayeredWindow`. Avoiding `SetWindowRgn` keeps the rounded corners
/// smooth instead of hard-clipped.
fn present_window(hwnd: HWND, state: &mut ToolbarWindowState, rect: Rect, scale: f64) {
    state.monitor_scale = scale;
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            rect.left,
            rect.top,
            rect.width().max(1),
            rect.height().max(1),
            SWP_NOACTIVATE,
        );
    }
    render_window(hwnd, state);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    state.shared.set_visible(true, Some(rect), hwnd as isize);
}

fn make_font(scale: f64) -> Result<(isize, bool), String> {
    let height = -((14.0 * scale).round().max(9.0) as i32);
    let face = wide("Microsoft YaHei UI");
    let font = unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            500, // medium
            0,
            0,
            0,
            1, // DEFAULT_CHARSET
            0, // OUT_DEFAULT_PRECIS
            0, // CLIP_DEFAULT_PRECIS
            5, // CLEARTYPE_QUALITY
            0, // DEFAULT_PITCH | FF_DONTCARE
            face.as_ptr(),
        )
    };
    if !font.is_null() {
        return Ok((font as isize, true));
    }
    let stock = unsafe { windows_sys::Win32::Graphics::Gdi::GetStockObject(DEFAULT_GUI_FONT) };
    if stock.is_null() {
        return Err("font creation failed".into());
    }
    Ok((stock as isize, false))
}

fn replace_font(state: &mut ToolbarWindowState, font: isize, owned: bool) {
    if state.font_owned && state.font != 0 {
        unsafe {
            let _ = DeleteObject(state.font as HGDIOBJ);
        }
    }
    state.font = font;
    state.font_owned = owned;
}

fn icon_size(scale: f64) -> i32 {
    (22.0 * scale).round().max(16.0) as i32
}

fn icon_gap(scale: f64) -> i32 {
    (6.0 * scale).round().max(3.0) as i32
}

fn icon_pad(scale: f64) -> i32 {
    (8.0 * scale).round().max(4.0) as i32
}

fn item_pad_x(scale: f64) -> i32 {
    (10.0 * scale).round() as i32
}

fn min_item_width(scale: f64) -> i32 {
    (38.0 * scale).round() as i32
}

/// Width of one toolbar button, including the SVG icon and its gap when
/// labels are visible. Keeping layout and painting on the same helper avoids
/// the label/icon overlap caused by sizing text-only buttons.
fn toolbar_item_width(text_w: i32, scale: f64, show_text: bool) -> i32 {
    if show_text {
        (icon_size(scale) + icon_gap(scale) + text_w.max(4) + 2 * item_pad_x(scale))
            .max(min_item_width(scale))
    } else {
        icon_size(scale) + 2 * icon_pad(scale)
    }
}

fn measure_text(hwnd: HWND, font: isize, text: &str) -> i32 {
    unsafe {
        let hdc: HDC = GetDC(hwnd);
        if hdc.is_null() {
            return (text.chars().count() as i32) * 12;
        }
        let old = SelectObject(hdc, font as HGDIOBJ);
        let width = measure_text_hdc(hdc, text);
        let _ = SelectObject(hdc, old);
        ReleaseDC(hwnd, hdc);
        width
    }
}

/// Measure text using the font already selected into `hdc` (paint path).
/// Do not route this through `measure_text`: passing an HDC where the window
/// handle is expected makes `GetDC` return a DC with a different font, which
/// under-measures labels and shifts icon+text groups to the right.
unsafe fn measure_text_hdc(hdc: HDC, text: &str) -> i32 {
    let wide_text: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE { cx: 0, cy: 0 };
    let _ = GetTextExtentPoint32W(hdc, wide_text.as_ptr(), wide_text.len() as i32, &mut size);
    size.cx.max(4)
}

fn monitor_for(anchor: Point) -> MonitorInfo {
    platform::monitor_for_point(anchor.x.round() as i32, anchor.y.round() as i32).unwrap_or(
        MonitorInfo {
            rect: Rect {
                left: 0,
                top: 0,
                right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
                bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
            },
            scale: 1.0,
        },
    )
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Text rendered by the tooltip window (shared with its WndProc).
static TOOLTIP_TEXT: Mutex<String> = Mutex::new(String::new());
static TOOLTIP_FONT: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn tooltip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut client = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let _ = GetClientRect(hwnd, &mut client);
            let palette = ToolbarPalette::current();
            let bg = CreateSolidBrush(palette.bg);
            let _ = FillRect(hdc, &client, bg);
            let _ = DeleteObject(bg as HGDIOBJ);
            let border = CreateSolidBrush(palette.border);
            let _ = FrameRect(hdc, &client, border);
            let _ = DeleteObject(border as HGDIOBJ);
            let font = TOOLTIP_FONT.load(Ordering::Relaxed);
            let old_font = if font != 0 {
                SelectObject(hdc, font as HGDIOBJ)
            } else {
                std::ptr::null_mut()
            };
            let _ = SetBkMode(hdc, 1);
            SetTextColor(hdc, palette.text);
            let text = TOOLTIP_TEXT.lock().map(|s| s.clone()).unwrap_or_default();
            let wide_text: Vec<u16> = text.encode_utf16().collect();
            let mut size = SIZE { cx: 0, cy: 0 };
            let _ =
                GetTextExtentPoint32W(hdc, wide_text.as_ptr(), wide_text.len() as i32, &mut size);
            let x = ((client.right - size.cx) / 2).max(0);
            let y = ((client.bottom - size.cy) / 2).max(0);
            let _ = TextOutW(hdc, x, y, wide_text.as_ptr(), wide_text.len() as i32);
            if !old_font.is_null() {
                let _ = SelectObject(hdc, old_font);
            }
            let _ = EndPaint(hwnd, &ps);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn register_class() -> Result<(), String> {
    static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
    REGISTERED
        .get_or_init(|| {
            let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
            if hinstance.is_null() {
                return Err("GetModuleHandleW failed".into());
            }
            let class_name = wide(TOOLBAR_CLASS);
            let wc = WNDCLASSW {
                style: 0x0003, // CS_HREDRAW | CS_VREDRAW
                lpfnWndProc: Some(toolbar_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: std::ptr::null_mut(),
                hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            let atom = unsafe { RegisterClassW(&wc) };
            if atom == 0 {
                let err = unsafe { GetLastError() };
                if err != 1410 {
                    // ERROR_CLASS_ALREADY_EXISTS
                    return Err(format!("RegisterClassW(toolbar) failed: {err}"));
                }
            }

            let tooltip_class = wide(TOOLTIP_CLASS);
            let twc = WNDCLASSW {
                style: 0x0003,
                lpfnWndProc: Some(tooltip_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: std::ptr::null_mut(),
                hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: tooltip_class.as_ptr(),
            };
            let atom = unsafe { RegisterClassW(&twc) };
            if atom == 0 {
                let err = unsafe { GetLastError() };
                if err != 1410 {
                    return Err(format!("RegisterClassW(tooltip) failed: {err}"));
                }
            }

            let popup_class = wide(POPUP_CLASS);
            let pwc = WNDCLASSW {
                style: 0x0003,
                lpfnWndProc: Some(popup_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: std::ptr::null_mut(),
                hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: popup_class.as_ptr(),
            };
            let atom = unsafe { RegisterClassW(&pwc) };
            if atom == 0 {
                let err = unsafe { GetLastError() };
                if err != 1410 {
                    return Err(format!("RegisterClassW(popup) failed: {err}"));
                }
            }
            Ok(())
        })
        .clone()
}

/// Show the hover tooltip below the toolbar window, centred on `item`.
unsafe fn update_tooltip(state: &mut ToolbarWindowState, hwnd: HWND) {
    if state.hover.is_none() || state.error.is_some() {
        hide_tooltip(state);
        return;
    }
    let index = state.hover.unwrap_or(0);
    let is_more = hit_is_more(state, index);
    let is_trigger = hit_is_trigger(state, index);
    if !is_trigger && state.show_text {
        hide_tooltip(state);
        return;
    }
    let label = if is_more {
        "更多".to_string()
    } else {
        match state.items.get(index) {
            Some(entry) => entry.label.clone(),
            None => {
                hide_tooltip(state);
                return;
            }
        }
    };
    let Some(item) = rect_for_index(state, index) else {
        hide_tooltip(state);
        return;
    };

    if state.tooltip_hwnd == 0 {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let class = wide(TOOLTIP_CLASS);
        let tip = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if tip.is_null() {
            return;
        }
        state.tooltip_hwnd = tip as isize;
        TOOLTIP_FONT.store(state.font, Ordering::Relaxed);
    }
    if let Ok(mut text) = TOOLTIP_TEXT.lock() {
        if *text != label {
            *text = label.clone();
        }
    }
    let tip = state.tooltip_hwnd as HWND;
    let dc = GetDC(hwnd);
    if !dc.is_null() {
        let mut size = SIZE { cx: 0, cy: 0 };
        let wide_text: Vec<u16> = label.encode_utf16().collect();
        let font = TOOLTIP_FONT.load(Ordering::Relaxed);
        let old_font = if font != 0 {
            SelectObject(dc, font as HGDIOBJ)
        } else {
            std::ptr::null_mut()
        };
        let _ = GetTextExtentPoint32W(dc, wide_text.as_ptr(), wide_text.len() as i32, &mut size);
        if !old_font.is_null() {
            let _ = SelectObject(dc, old_font);
        }
        let _ = ReleaseDC(hwnd, dc);
        let pad = (10.0 * state.scale).round().max(4.0) as i32;
        let tw = size.cx + 2 * pad;
        let th = size.cy + 2 * pad;
        let mut toolbar_rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let _ = GetWindowRect(hwnd, &mut toolbar_rect);
        let screen_x = toolbar_rect.left + item.left + (item.width() - tw) / 2;
        let screen_y = toolbar_rect.bottom + (4.0 * state.scale).round().max(2.0) as i32;
        let _ = SetWindowPos(
            tip,
            HWND_TOPMOST,
            screen_x,
            screen_y,
            tw,
            th,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = InvalidateRect(tip, std::ptr::null(), 1);
    }
}

fn hide_tooltip(state: &ToolbarWindowState) {
    if state.tooltip_hwnd != 0 {
        unsafe {
            let _ = ShowWindow(state.tooltip_hwnd as HWND, SW_HIDE);
        }
    }
}

fn loword_x(lparam: LPARAM) -> i32 {
    (lparam & 0xFFFF) as i16 as i32
}

fn hiword_y(lparam: LPARAM) -> i32 {
    ((lparam >> 16) & 0xFFFF) as i16 as i32
}

/// Hit test returning an action index, or `items.len()` for the "more" trigger.
fn hit_test(state: &ToolbarWindowState, x: i32, y: i32) -> Option<usize> {
    if let Some(index) = state.item_rects.iter().position(|r| r.contains(x, y)) {
        return Some(index);
    }
    if state.more_rect.is_some_and(|r| r.contains(x, y)) {
        return Some(state.items.len());
    }
    None
}

/// Screen/client rect of a hit-test index (action row or "more" trigger).
fn rect_for_index(state: &ToolbarWindowState, index: usize) -> Option<Rect> {
    if index < state.items.len() {
        state.item_rects.get(index).copied()
    } else if index == state.items.len() {
        state.more_rect
    } else {
        None
    }
}

/// Whether `index` refers to the "more" trigger rather than an action.
fn hit_is_more(state: &ToolbarWindowState, index: usize) -> bool {
    state.more_rect.is_some() && index == state.items.len()
}

/// Whether a toolbar entry opens a custom action-group page.
fn entry_opens_group(entry: &ToolbarEntry) -> bool {
    entry.rule.action.starts_with(GROUP_MARK)
}

/// Right-clicking an action-group entry runs its first action directly.
/// Nested groups resolve to their first runnable action, with a depth cap
/// guarding against cyclic group references.
fn first_runnable_group_entry(
    config: &rustytext_core::model::ConfigFile,
    entry: &ToolbarEntry,
) -> Option<ToolbarEntry> {
    if !entry_opens_group(entry) {
        return None;
    }
    let mut current = entry.clone();
    for _ in 0..8 {
        if !entry_opens_group(&current) {
            return Some(current);
        }
        let group_id = current.rule.action.trim_start_matches(GROUP_MARK);
        current = group_actions(config, group_id).into_iter().next()?;
    }
    None
}

/// Whether `index` opens a secondary popup page ("more" or an action group).
fn hit_is_trigger(state: &ToolbarWindowState, index: usize) -> bool {
    hit_is_more(state, index) || state.items.get(index).is_some_and(entry_opens_group)
}

// ---------------------------------------------------------------------------
// Overflow "more" and action-group popup
// ---------------------------------------------------------------------------

/// Pixel metrics of the overflow popup derived from its logical scale.
fn popup_metrics(scale: f64) -> (i32, i32, i32, i32, i32, i32) {
    let icon_px = (20.0 * scale).round().max(14.0) as i32;
    let gap = (8.0 * scale).round().max(4.0) as i32;
    let row_pad = (8.0 * scale).round().max(4.0) as i32;
    let outer = (4.0 * scale).round().max(2.0) as i32;
    let row_h = (36.0 * scale).round().max(24.0) as i32;
    let row_gap = (2.0 * scale).round().max(1.0) as i32;
    (icon_px, gap, row_pad, outer, row_h, row_gap)
}

fn replace_popup_font(popup: &mut PopupState, font: isize, owned: bool) {
    if popup.font_owned && popup.font != 0 {
        unsafe {
            let _ = DeleteObject(popup.font as HGDIOBJ);
        }
    }
    popup.font = font;
    popup.font_owned = owned;
}

fn popup_is_open(state: &ToolbarWindowState) -> bool {
    state.popup.open
}

/// Place a toolbar-triggered page directly under its button. All rectangles
/// are in physical screen pixels; the popup flips above the trigger near the
/// bottom edge and remains clamped to its monitor.
fn popup_position(anchor: Rect, monitor: Rect, size: (i32, i32), scale: f64) -> (i32, i32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let (width, height) = size;
    let gap = (4.0 * scale).round().max(2.0) as i32;
    let margin = (8.0 * scale).round().max(4.0) as i32;
    let min_x = monitor.left + margin;
    let max_x = (monitor.right - margin - width).max(min_x);
    let x = (anchor.right - width).clamp(min_x, max_x);

    let min_y = monitor.top + margin;
    let max_y = (monitor.bottom - margin - height).max(min_y);
    let below = anchor.bottom + gap;
    let above = anchor.top - gap - height;
    let y = if below + height <= monitor.bottom - margin {
        below
    } else if above >= min_y {
        above
    } else {
        below
    }
    .clamp(min_y, max_y);
    (x, y)
}

/// Place a submenu next to the row that opened it, like a native cascading
/// menu. It flips to the left when the monitor's right edge leaves no room.
fn submenu_position(anchor: Rect, monitor: Rect, size: (i32, i32), scale: f64) -> (i32, i32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let (width, height) = size;
    let gap = (2.0 * scale).round().max(1.0) as i32;
    let margin = (8.0 * scale).round().max(4.0) as i32;
    let min_x = monitor.left + margin;
    let max_x = (monitor.right - margin - width).max(min_x);
    let right = anchor.right + gap;
    let left = anchor.left - gap - width;
    let x = if right + width <= monitor.right - margin {
        right
    } else if left >= min_x {
        left
    } else {
        right
    }
    .clamp(min_x, max_x);

    let min_y = monitor.top + margin;
    let max_y = (monitor.bottom - margin - height).max(min_y);
    (x, anchor.top.clamp(min_y, max_y))
}

fn hide_popup(state: &mut ToolbarWindowState) {
    state.shared.set_popup_rect(None);
    let was_open = state.popup.open;
    if state.popup.hwnd != 0 {
        unsafe {
            let popup_hwnd = state.popup.hwnd as HWND;
            if GetCapture() == popup_hwnd {
                let _ = ReleaseCapture();
            }
            if was_open {
                let _ = ShowWindow(popup_hwnd, SW_HIDE);
            }
        }
    }
    let toolbar_hwnd = state.popup.toolbar_hwnd as HWND;
    state.popup.open = false;
    state.popup.mode = PopupMode::Overflow;
    state.popup.open_for = None;
    state.popup.back_row = false;
    state.popup.hover = None;
    state.popup.pressed = None;
    state.popup.tracking = false;
    state.popup.entries.clear();
    state.popup.item_rects.clear();
    state.popup.width = 0;
    state.popup.height = 0;
    state.popup.screen_rect = Rect::default();
    if was_open
        && !toolbar_hwnd.is_null()
        && state.auto_hide_delay_ms > 0
        && !state.pointer_inside
        && !state.items.is_empty()
        && state.error.is_none()
    {
        unsafe {
            SetTimer(
                toolbar_hwnd,
                TIMER_AUTO_HIDE,
                state.auto_hide_delay_ms,
                None,
            );
        }
    }
}

/// Toggle the secondary popup from a toolbar trigger (same trigger closes it;
/// a different trigger replaces the popup content).
unsafe fn toggle_popup(toolbar_hwnd: HWND, state: &mut ToolbarWindowState, index: usize) {
    if popup_is_open(state) && state.popup.open_for == Some(index) {
        hide_popup(state);
    } else {
        show_popup(toolbar_hwnd, state, index);
    }
}

/// Convert the trigger's toolbar-client rectangle to physical screen pixels.
fn screen_rect_for_trigger(
    toolbar_hwnd: HWND,
    state: &ToolbarWindowState,
    trigger_index: usize,
) -> Option<Rect> {
    let trigger = rect_for_index(state, trigger_index)?;
    let mut toolbar = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe { GetWindowRect(toolbar_hwnd, &mut toolbar) } == 0 {
        return None;
    }
    Some(Rect {
        left: toolbar.left + trigger.left,
        top: toolbar.top + trigger.top,
        right: toolbar.left + trigger.right,
        bottom: toolbar.top + trigger.bottom,
    })
}

/// Lay out and show the secondary page for a toolbar trigger.
unsafe fn show_popup(toolbar_hwnd: HWND, state: &mut ToolbarWindowState, trigger_index: usize) {
    let Some(anchor) = screen_rect_for_trigger(toolbar_hwnd, state, trigger_index) else {
        return;
    };
    if hit_is_more(state, trigger_index) {
        present_popup_entries(
            toolbar_hwnd,
            state,
            PopupMode::Overflow,
            state.overflow.clone(),
            false,
            trigger_index,
            anchor,
            false,
        );
    } else if let Some(group_id) = state
        .items
        .get(trigger_index)
        .filter(|entry| entry_opens_group(entry))
        .and_then(|entry| entry.rule.action.strip_prefix(GROUP_MARK))
    {
        let group_id = group_id.to_string();
        let config = state.config.load();
        let entries = group_actions(&config, &group_id);
        present_popup_entries(
            toolbar_hwnd,
            state,
            PopupMode::Group {
                group_id,
                from_overflow: false,
            },
            entries,
            false,
            trigger_index,
            anchor,
            false,
        );
    }
}

/// Replace the current popup with an action group's page.
unsafe fn show_group_from_popup(
    toolbar_hwnd: HWND,
    state: &mut ToolbarWindowState,
    group_id: &str,
    popup_index: usize,
) {
    let Some(item) = state.popup.item_rects.get(popup_index).copied() else {
        return;
    };
    let anchor = Rect {
        left: state.popup.screen_rect.left + item.left,
        top: state.popup.screen_rect.top + item.top,
        right: state.popup.screen_rect.left + item.right,
        bottom: state.popup.screen_rect.top + item.bottom,
    };
    let config = state.config.load();
    let mut entries = group_actions(&config, group_id);
    if entries.is_empty() {
        return;
    }
    let from_overflow = matches!(state.popup.mode, PopupMode::Overflow);
    if from_overflow {
        entries.insert(
            0,
            ToolbarEntry {
                rule: rustytext_core::model::Rule::default(),
                label: "← 返回更多".into(),
            },
        );
    }
    let open_for = if from_overflow {
        state.items.len()
    } else {
        state.popup.open_for.unwrap_or(state.items.len())
    };
    present_popup_entries(
        toolbar_hwnd,
        state,
        PopupMode::Group {
            group_id: group_id.to_string(),
            from_overflow,
        },
        entries,
        from_overflow,
        open_for,
        anchor,
        true,
    );
}

unsafe fn present_popup_entries(
    toolbar_hwnd: HWND,
    state: &mut ToolbarWindowState,
    mode: PopupMode,
    entries: Vec<ToolbarEntry>,
    back_row: bool,
    anchor_index: usize,
    anchor: Rect,
    submenu: bool,
) {
    if entries.is_empty() {
        hide_popup(state);
        return;
    }
    let config = state.config.load();
    let monitor_scale = state.monitor_scale.max(0.25);
    let font_px = config.settings.popup_font_size.clamp(12, 18) as f64;
    let pscale = monitor_scale * (font_px / 14.0);
    let Ok((font, owned)) = make_font(pscale) else {
        return;
    };
    replace_popup_font(&mut state.popup, font, owned);
    state.popup.mode = mode;
    state.popup.open_for = Some(anchor_index);
    state.popup.back_row = back_row;
    state.popup.scale = pscale;
    state.popup.monitor_scale = monitor_scale;
    state.popup.entries = entries;
    state.popup.hover = None;
    state.popup.pressed = None;
    state.popup.tracking = false;

    let (icon_px, gap, row_pad, outer, row_h, row_gap) = popup_metrics(pscale);
    let mut max_text = 0;
    for entry in &state.popup.entries {
        max_text = max_text.max(measure_text(toolbar_hwnd, state.popup.font, &entry.label));
    }
    let rows = state.popup.entries.len() as i32;
    let width =
        (2 * outer + 2 * row_pad + icon_px + gap + max_text).max((140.0 * pscale).round() as i32);
    let height = 2 * outer + rows * row_h + (rows - 1).max(0) * row_gap;

    let mut item_rects = Vec::with_capacity(rows as usize);
    for index in 0..rows {
        let top = outer + index * (row_h + row_gap);
        item_rects.push(Rect {
            left: outer,
            top,
            right: width - outer,
            bottom: top + row_h,
        });
    }

    let monitor = monitor_for(Point::new(
        ((anchor.left + anchor.right) as f64) / 2.0,
        ((anchor.top + anchor.bottom) as f64) / 2.0,
    ));
    let (x, y) = if submenu {
        submenu_position(anchor, monitor.rect, (width, height), monitor_scale)
    } else {
        popup_position(anchor, monitor.rect, (width, height), monitor_scale)
    };

    if state.popup.hwnd == 0 {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let class = wide(POPUP_CLASS);
        let title = wide(POPUP_WINDOW_TITLE);
        let popup_hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if popup_hwnd.is_null() {
            return;
        }
        state.popup.hwnd = popup_hwnd as isize;
    }
    let popup_hwnd = state.popup.hwnd as HWND;
    // The popup WndProc resolves the owning toolbar state through
    // GWLP_USERDATA; the state lives in a Box for its whole lifetime.
    let state_ptr = state as *mut ToolbarWindowState as isize;
    SetWindowLongPtrW(
        popup_hwnd,
        windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
        state_ptr,
    );
    state.popup.toolbar_hwnd = toolbar_hwnd as isize;
    state.popup.width = width;
    state.popup.height = height;
    state.popup.item_rects = item_rects;
    state.popup.screen_rect = Rect {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    };
    state.popup.open = true;

    let _ = SetWindowPos(
        popup_hwnd,
        HWND_TOPMOST,
        x,
        y,
        width,
        height,
        SWP_NOACTIVATE,
    );
    render_popup(state);
    let _ = ShowWindow(popup_hwnd, SW_SHOWNOACTIVATE);
    state.shared.set_popup_rect(Some(state.popup.screen_rect));
    // Auto-hide is suspended while the user browses the popup.
    let _ = KillTimer(toolbar_hwnd, TIMER_AUTO_HIDE);
}

/// Composite and present the overflow popup surface with the same rounded,
/// anti-aliased style as the toolbar.
fn render_popup(state: &ToolbarWindowState) {
    let palette = ToolbarPalette::current();
    let popup = &state.popup;
    if popup.hwnd == 0 || popup.width <= 0 || popup.height <= 0 {
        return;
    }
    let config = state.config.load();
    let monitor_scale = popup.monitor_scale.max(0.25) as f32;
    let radius = config.settings.effective_popup_corner_radius().max(0) as f32 * monitor_scale;
    let opacity = config
        .settings
        .popup_opacity
        .clamp(POPUP_OPACITY_MIN, POPUP_OPACITY_MAX) as u8;
    let (width, height) = (popup.width, popup.height);
    let mut surface = crate::toolbar_surface::Surface::new(width, height);
    let (w, h) = (width as f32, height as f32);
    surface.fill_rounded_rect(0.0, 0.0, w, h, radius, palette.bg, 255);

    for (index, rect) in popup.item_rects.iter().enumerate() {
        let hovered = popup.hover == Some(index);
        let pressed = popup.pressed == Some(index) && hovered;
        if !hovered && !pressed {
            continue;
        }
        let fill = if pressed {
            palette.pressed
        } else {
            palette.hover
        };
        let item_radius = radius
            .min(rect.width() as f32 * 0.5)
            .min(rect.height() as f32 * 0.5);
        surface.fill_rounded_rect(
            rect.left as f32,
            rect.top as f32,
            rect.right as f32,
            rect.bottom as f32,
            item_radius,
            fill,
            255,
        );
    }

    let border = (1.0 * monitor_scale).max(1.0);
    surface.stroke_rounded_rect(0.0, 0.0, w, h, radius, border, palette.border, 255);

    let (icon_px, gap, row_pad, _, _, _) = popup_metrics(popup.scale);
    for (index, entry) in popup.entries.iter().enumerate() {
        let Some(rect) = popup.item_rects.get(index).copied() else {
            continue;
        };
        let hovered = popup.hover == Some(index);
        let text_color = if hovered {
            palette.text_hover
        } else {
            palette.text
        };
        let icon_x = rect.left + row_pad;
        let is_back_row = popup.back_row && index == 0;
        if !is_back_row {
            draw_action_icon(
                &mut surface,
                crate::action_icons::rule_icon_source(&entry.rule),
                icon_x,
                rect.top + (rect.height() - icon_px) / 2,
                icon_px,
                text_color,
                255,
            );
        }
        if let Some(text) = unsafe { rasterize_text(popup.font, &entry.label) } {
            let text_x = if is_back_row {
                icon_x
            } else {
                icon_x + icon_px + gap
            };
            let text_y = rect.top + ((rect.height() - text.measured_height) / 2).max(0);
            surface.blend_mask(
                text_x - text.pad,
                text_y - text.pad,
                text.width,
                text.height,
                &text.coverage,
                text_color,
                255,
            );
        }
    }

    surface.scale_alpha(opacity);
    let r = popup.screen_rect;
    let window_rect = RECT {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    unsafe {
        present_layered(popup.hwnd as HWND, &window_rect, &surface);
    }
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(
        hwnd,
        windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
    ) as *mut ToolbarWindowState;
    let Some(state) = (unsafe { ptr.as_mut() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            unsafe {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let _ = hdc;
                let _ = EndPaint(hwnd, &ps);
            }
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = (loword_x(lparam), hiword_y(lparam));
            if !state.popup.tracking {
                state.popup.tracking = true;
                unsafe {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            let hover = state.popup.item_rects.iter().position(|r| r.contains(x, y));
            if hover != state.popup.hover {
                state.popup.hover = hover;
                render_popup(state);
            }
            0
        }
        WM_MOUSELEAVE => {
            state.popup.tracking = false;
            if state.popup.hover.is_some() {
                state.popup.hover = None;
                render_popup(state);
            }
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = (loword_x(lparam), hiword_y(lparam));
            if let Some(index) = state.popup.item_rects.iter().position(|r| r.contains(x, y)) {
                state.popup.pressed = Some(index);
                state.popup.hover = Some(index);
                unsafe {
                    SetCapture(hwnd);
                }
                render_popup(state);
            }
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = (loword_x(lparam), hiword_y(lparam));
            let pressed = state.popup.pressed.take();
            unsafe {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
            }
            let index = pressed.filter(|i| {
                state
                    .popup
                    .item_rects
                    .get(*i)
                    .is_some_and(|r| r.contains(x, y))
            });
            if let Some(index) = index {
                if state.popup.back_row && index == 0 {
                    let toolbar_hwnd = state.popup.toolbar_hwnd as HWND;
                    unsafe {
                        show_popup(toolbar_hwnd, state, state.items.len());
                    }
                    return 0;
                }
                if let Some(entry) = state.popup.entries.get(index).cloned() {
                    if entry_opens_group(&entry) {
                        let group_id = entry.rule.action.trim_start_matches(GROUP_MARK);
                        let toolbar_hwnd = state.popup.toolbar_hwnd as HWND;
                        unsafe {
                            show_group_from_popup(toolbar_hwnd, state, group_id, index);
                        }
                        return 0;
                    }
                    let toolbar_hwnd = state.popup.toolbar_hwnd as HWND;
                    unsafe {
                        execute_entry(toolbar_hwnd, state, entry);
                    }
                    return 0;
                }
            }
            render_popup(state);
            0
        }
        WM_RBUTTONDOWN => 0,
        WM_RBUTTONUP => {
            let (x, y) = (loword_x(lparam), hiword_y(lparam));
            if let Some(index) = state.popup.item_rects.iter().position(|r| r.contains(x, y)) {
                if let Some(entry) = state.popup.entries.get(index).cloned() {
                    if let Some(first) = first_runnable_group_entry(&state.config.load(), &entry) {
                        let toolbar_hwnd = state.popup.toolbar_hwnd as HWND;
                        unsafe {
                            execute_entry(toolbar_hwnd, state, first);
                        }
                        return 0;
                    }
                }
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn toolbar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(
        hwnd,
        windows_sys::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
    ) as *mut ToolbarWindowState;
    let Some(state) = (unsafe { ptr.as_mut() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            // Content is presented through UpdateLayeredWindow; just validate.
            unsafe {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let _ = hdc;
                let _ = EndPaint(hwnd, &ps);
            }
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = (loword_x(lparam), hiword_y(lparam));
            let hover = hit_test(state, x, y);
            if !state.pointer_inside {
                state.pointer_inside = true;
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_AUTO_HIDE);
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            if hover != state.hover {
                state.hover = hover;
                render_window(hwnd, state);
                unsafe {
                    update_tooltip(state, hwnd);
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            state.pointer_inside = false;
            state.hover = None;
            hide_tooltip(state);
            if state.auto_hide_delay_ms > 0
                && state.error.is_none()
                && !state.items.is_empty()
                && !popup_is_open(state)
            {
                unsafe {
                    SetTimer(hwnd, TIMER_AUTO_HIDE, state.auto_hide_delay_ms, None);
                }
            }
            render_window(hwnd, state);
            0
        }
        WM_LBUTTONDOWN => {
            let (x, y) = (loword_x(lparam), hiword_y(lparam));
            if let Some(index) = hit_test(state, x, y) {
                // The active trigger is handled on LBUTTONUP so clicking it
                // again closes the secondary page instead of hidden-then-open.
                if popup_is_open(state) && !hit_is_trigger(state, index) {
                    hide_popup(state);
                }
                state.pressed = Some(index);
                state.hover = Some(index);
                unsafe {
                    SetCapture(hwnd);
                }
                render_window(hwnd, state);
            } else if popup_is_open(state) {
                hide_popup(state);
                render_window(hwnd, state);
            }
            0
        }
        WM_LBUTTONUP => {
            let (x, y) = (loword_x(lparam), hiword_y(lparam));
            let pressed = state.pressed.take();
            unsafe {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
            }
            let index =
                pressed.filter(|i| rect_for_index(state, *i).is_some_and(|r| r.contains(x, y)));
            if let Some(index) = index {
                if hit_is_trigger(state, index) {
                    unsafe {
                        toggle_popup(hwnd, state, index);
                    }
                    render_window(hwnd, state);
                } else {
                    execute_click(hwnd, state, index);
                }
            } else {
                render_window(hwnd, state);
            }
            0
        }
        // No context menu: right-clicking an action group runs its first action.
        WM_RBUTTONDOWN => 0,
        WM_RBUTTONUP => {
            let (x, y) = (loword_x(lparam), hiword_y(lparam));
            if let Some(index) = hit_test(state, x, y) {
                if let Some(entry) = state.items.get(index).cloned() {
                    if let Some(first) = first_runnable_group_entry(&state.config.load(), &entry) {
                        execute_entry(hwnd, state, first);
                    }
                }
            }
            0
        }
        WM_TIMER => {
            let id = wparam;
            if id == TIMER_AUTO_HIDE {
                if !state.pointer_inside {
                    hide_state(hwnd, state);
                } else {
                    unsafe {
                        SetTimer(hwnd, TIMER_AUTO_HIDE, state.auto_hide_delay_ms.max(1), None);
                    }
                }
            } else if id == TIMER_ERROR_HIDE {
                hide_state(hwnd, state);
            }
            0
        }
        WM_TOOLBAR_HIDE => {
            hide_state(hwnd, state);
            0
        }
        WM_RESULT_POINTER_PRESS => {
            let point = POINT {
                x: wparam as i32,
                y: lparam as i32,
            };
            for popup in state.result_popup.iter().chain(&state.pinned_results) {
                popup.on_pointer_press(point);
            }
            0
        }
        WM_DESTROY => {
            hide_tooltip(state);
            if state.tooltip_hwnd != 0 {
                unsafe {
                    let _ = DestroyWindow(state.tooltip_hwnd as HWND);
                }
                state.tooltip_hwnd = 0;
            }
            hide_popup(state);
            if state.popup.hwnd != 0 {
                unsafe {
                    let _ = DestroyWindow(state.popup.hwnd as HWND);
                }
                state.popup.hwnd = 0;
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn execute_click(hwnd: HWND, state: &mut ToolbarWindowState, index: usize) {
    if let Some(entry) = state.items.get(index).cloned() {
        execute_entry(hwnd, state, entry);
    }
}

fn open_result(
    state: &mut ToolbarWindowState,
    request: crate::result_popup::ResultRequest,
    label: &str,
    anchor: Point,
    settings: &rustytext_core::model::Settings,
    rerun: Option<crate::result_popup::RerunHook>,
) -> Result<(), String> {
    let engine = state
        .ai
        .clone()
        .ok_or_else(|| "AI engine unavailable".to_string())?;
    let popup = crate::result_popup::ResultPopup::open(
        request,
        label,
        anchor,
        settings,
        engine,
        state.history.clone(),
        state.source_window,
        rerun,
        state.write_back,
    )?;
    state
        .pinned_results
        .retain(|window| window.pinned() && window.visible());
    if let Some(old) = state
        .result_popup
        .replace(popup)
        .filter(|window| window.pinned() && window.visible())
    {
        state.pinned_results.push(old);
        if state.pinned_results.len() >= rustytext_core::ai::MAX_STORED_SESSIONS {
            state.pinned_results.remove(0);
        }
    }
    Ok(())
}

/// Hide the toolbar and popup, then run `entry` against the captured
/// selection using the configuration current at click time.
unsafe fn execute_entry(hwnd: HWND, state: &mut ToolbarWindowState, entry: ToolbarEntry) {
    let selection = std::mem::take(&mut state.selection);
    let anchor = state.anchor;
    let origin = state.source_window.zip(state._source_app.clone());
    let ocr_session = state.ocr_session;
    hide_state(hwnd, state);
    if ocr_session.is_some() {
        // The OCR overlay is a full-screen frozen window. Tear it down before
        // running the action or opening the result popup so the output can
        // never be covered by it.
        crate::ocr::cancel_active_and_wait();
    }
    if entry.rule.action == crate::editor_jump::ACTION {
        let config = state.config.load();
        if crate::editor_jump::start(selection, origin, config, Arc::clone(&state.stats)).is_err() {
            state.stats.actions_failed.fetch_add(1, Ordering::Relaxed);
            show_error_for_state(hwnd, state, "无法启动编辑器跳转任务");
        }
        return;
    }
    let services = ActionServices {
        ai: state.ai.as_ref(),
        scripts: state.scripts.as_ref(),
        history: state.history.as_ref(),
    };
    // Snapshot at click time: a rule saved after the toolbar appeared is
    // executed with the configuration that is current now.
    let config = state.config.load();
    let result = execute_rule_action_with(
        &entry.rule,
        &selection,
        &config,
        state.ops.as_mut(),
        &services,
    );
    let source = selection.clone();
    drop(selection);
    match result {
        Ok(report) => {
            state.stats.actions_ok.fetch_add(1, Ordering::Relaxed);
            let rerun = build_rerun_hook(
                entry.clone(),
                Arc::clone(&config),
                state.ai.clone(),
                state.scripts.clone(),
                state.history.clone(),
                Arc::clone(&state.stats),
            );
            use crate::result_popup::ResultRequest;
            let ActionReport {
                pending_prompt,
                ai_session_id,
                popup_text,
                replace_text,
                ..
            } = report;
            if replace_text.is_some() {
                if !state.write_back {
                    show_error_for_state(hwnd, state, "已复制到剪贴板（OCR 选区不直接替换）");
                } else if let Err(code) = crate::platform::paste_into_window(state.source_window) {
                    crate::log_event(&format!("replace output failed code={code}"));
                    show_error_for_state(hwnd, state, "无法直接替换，结果已复制到剪贴板");
                    return;
                }
            }
            let request = pending_prompt
                .map(|draft| ResultRequest::PendingPrompt(Arc::from(draft)))
                .or_else(|| {
                    ai_session_id.map(|id| ResultRequest::Session {
                        id,
                        source: source.clone(),
                    })
                })
                .or_else(|| popup_text.map(|text| ResultRequest::Text { text, source }));
            if let Some(request) = request {
                if let Err(err) = open_result(
                    state,
                    request,
                    &entry.label,
                    anchor,
                    &config.settings,
                    Some(rerun),
                ) {
                    crate::log_event(&err);
                    show_error_for_state(hwnd, state, "无法打开结果弹窗");
                }
            }
        }
        Err(err) => {
            state.stats.actions_failed.fetch_add(1, Ordering::Relaxed);
            let message = format_action_error(&err);
            crate::log_event(&format!("action failed: {message}"));
            show_error_for_state(hwnd, state, &message);
        }
    }
}

/// Builds the callback used by the result popup's "重新运行" action. It
/// re-executes the same rule with the source text the user edited in the
/// popup, using the configuration snapshot captured at the original click.
/// Platform side effects are deliberately limited to `PlatformOps`: the
/// callback never pastes back into the source window (that remains an
/// explicit user action via "插入结果").
fn build_rerun_hook(
    entry: ToolbarEntry,
    config: Arc<rustytext_core::model::ConfigFile>,
    ai: Option<Arc<AiEngine>>,
    scripts: Option<Arc<ScriptRunner>>,
    history: Option<Arc<HistoryHandle>>,
    stats: Arc<ActionStats>,
) -> crate::result_popup::RerunHook {
    Arc::new(move |selection: &str| {
        let services = ActionServices {
            ai: ai.as_ref(),
            scripts: scripts.as_ref(),
            history: history.as_ref(),
        };
        let mut ops = PlatformOps;
        match execute_rule_action_with(&entry.rule, selection, &config, &mut ops, &services) {
            Ok(report) => {
                stats.actions_ok.fetch_add(1, Ordering::Relaxed);
                Ok(report)
            }
            Err(err) => {
                stats.actions_failed.fetch_add(1, Ordering::Relaxed);
                Err(format_action_error(&err))
            }
        }
    })
}

unsafe fn show_error_for_state(hwnd: HWND, state: &mut ToolbarWindowState, message: &str) {
    let monitor = MonitorInfo {
        rect: state.shared.bounds().unwrap_or(Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }),
        scale: state.scale.max(0.5),
    };
    // Recompute placement from the anchor using the real monitor under it.
    let monitor =
        platform::monitor_for_point(state.anchor.x.round() as i32, state.anchor.y.round() as i32)
            .unwrap_or(MonitorInfo {
                rect: Rect {
                    left: 0,
                    top: 0,
                    right: GetSystemMetrics(SM_CXSCREEN),
                    bottom: GetSystemMetrics(SM_CYSCREEN),
                },
                scale: monitor.scale,
            });
    let config = state.config.load();
    let layout_scale = monitor.scale * config.settings.toolbar_scale_factor();
    state.scale = layout_scale;
    if let Ok((font, owned)) = make_font(layout_scale) {
        replace_font(state, font, owned);
    }
    let text_w = measure_text(hwnd, state.font, message);
    let pad = (14.0 * layout_scale).round() as i32;
    let width = (text_w + 2 * pad).max((80.0 * layout_scale).round() as i32);
    let height = (34.0 * layout_scale).round().max(24.0) as i32;
    let additional = (
        config.settings.toolbar_position_offset_x as i32,
        config.settings.toolbar_position_offset_y as i32,
    );
    let (screen_x, screen_y) = place_toolbar(
        config.settings.toolbar_position,
        state.mouse_anchor,
        state.anchor,
        (width, height),
        monitor,
        additional,
    );
    let rect = Rect {
        left: screen_x,
        top: screen_y,
        right: screen_x + width,
        bottom: screen_y + height,
    };
    state.error = Some(message.to_string());
    state.items.clear();
    state.item_rects.clear();
    state.overflow.clear();
    state.more_rect = None;
    hide_popup(state);
    state.error_rect = Some(Rect {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    });
    present_window(hwnd, state, rect, monitor.scale);
    let _ = SetTimer(hwnd, TIMER_ERROR_HIDE, ERROR_DISPLAY_MS, None);
}

/// Render the whole toolbar into a premultiplied layered surface and push it
/// to the window with `UpdateLayeredWindow`.
fn render_window(hwnd: HWND, state: &ToolbarWindowState) {
    let palette = ToolbarPalette::current();
    unsafe {
        let mut window_rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut window_rect) == 0 {
            return;
        }
        let width = (window_rect.right - window_rect.left).max(1);
        let height = (window_rect.bottom - window_rect.top).max(1);
        let config = state.config.load();
        let monitor_scale = state.monitor_scale.max(0.25) as f32;
        let radius =
            config.settings.effective_toolbar_corner_radius().max(0) as f32 * monitor_scale;
        let opacity = config
            .settings
            .toolbar_opacity
            .clamp(TOOLBAR_OPACITY_MIN, TOOLBAR_OPACITY_MAX) as u8;

        let mut surface = crate::toolbar_surface::Surface::new(width, height);
        let (w, h) = (width as f32, height as f32);
        surface.fill_rounded_rect(0.0, 0.0, w, h, radius, palette.bg, 255);

        if state.error.is_none() {
            let slots = state.items.len() + usize::from(state.more_rect.is_some());
            for index in 0..slots {
                let Some(rect) = rect_for_index(state, index) else {
                    continue;
                };
                let hovered = state.hover == Some(index);
                let pressed = state.pressed == Some(index) && hovered;
                if !hovered && !pressed {
                    continue;
                }
                let fill = if pressed {
                    palette.pressed
                } else {
                    palette.hover
                };
                // Highlight uses the toolbar corner radius, clamped so it fits
                // inside the button rectangle.
                let item_radius = radius
                    .min(rect.width() as f32 * 0.5)
                    .min(rect.height() as f32 * 0.5);
                surface.fill_rounded_rect(
                    rect.left as f32,
                    rect.top as f32,
                    rect.right as f32,
                    rect.bottom as f32,
                    item_radius,
                    fill,
                    255,
                );
            }
        }

        let border = (1.0 * monitor_scale).max(1.0);
        surface.stroke_rounded_rect(0.0, 0.0, w, h, radius, border, palette.border, 255);

        if let Some(message) = &state.error {
            let rect = state.error_rect.unwrap_or(Rect {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            });
            draw_text_block(&mut surface, state.font, message, rect, palette.error);
        } else {
            for (index, entry) in state.items.iter().enumerate() {
                let Some(rect) = state.item_rects.get(index).copied() else {
                    continue;
                };
                let hovered = state.hover == Some(index);
                let text_color = if hovered {
                    palette.text_hover
                } else {
                    palette.text
                };
                let icon_px = icon_size(state.scale);
                let icon_source = crate::action_icons::rule_icon_source(&entry.rule);
                if state.show_text {
                    let Some(text) = rasterize_text(state.font, &entry.label) else {
                        continue;
                    };
                    let gap = icon_gap(state.scale);
                    let total = icon_px + gap + text.measured_width;
                    let start_x = rect.left + ((rect.width() - total) / 2).max(0);
                    draw_action_icon(
                        &mut surface,
                        icon_source,
                        start_x,
                        rect.top + (rect.height() - icon_px) / 2,
                        icon_px,
                        text_color,
                        255,
                    );
                    let text_x = start_x + icon_px + gap;
                    let text_y = rect.top + ((rect.height() - text.measured_height) / 2).max(0);
                    surface.blend_mask(
                        text_x - text.pad,
                        text_y - text.pad,
                        text.width,
                        text.height,
                        &text.coverage,
                        text_color,
                        255,
                    );
                } else {
                    draw_action_icon(
                        &mut surface,
                        icon_source,
                        rect.left + (rect.width() - icon_px) / 2,
                        rect.top + (rect.height() - icon_px) / 2,
                        icon_px,
                        text_color,
                        255,
                    );
                }
            }
            // The overflow trigger is always icon-only; hovering it shows the
            // "更多" tooltip even when labels are enabled.
            if let Some(rect) = state.more_rect {
                let icon_px = icon_size(state.scale);
                if let Some(raster) =
                    crate::toolbar_icons::raster(crate::action_icons::ActionIcon::More, icon_px)
                {
                    surface.blend_mask(
                        rect.left + (rect.width() - icon_px) / 2,
                        rect.top + (rect.height() - icon_px) / 2,
                        raster.width,
                        raster.height,
                        &raster.coverage,
                        if state.hover == Some(state.items.len()) {
                            palette.text_hover
                        } else {
                            palette.text
                        },
                        255,
                    );
                }
            }
        }

        surface.scale_alpha(opacity);
        present_layered(hwnd, &window_rect, &surface);
    }
}

/// A grayscale coverage bitmap of one text label rendered with the toolbar
/// font. GDI cannot write straight-alpha pixels into a layered surface, so
/// text is rendered white-on-black and converted into coverage for the
/// software compositor.
struct TextMask {
    width: i32,
    height: i32,
    pad: i32,
    measured_width: i32,
    measured_height: i32,
    coverage: Vec<u8>,
}

/// Draw a built-in (theme-tinted) or custom (original colour) action icon.
fn draw_action_icon(
    surface: &mut crate::toolbar_surface::Surface,
    source: crate::action_icons::IconSource<'_>,
    x: i32,
    y: i32,
    icon_px: i32,
    color: u32,
    alpha: u8,
) {
    match source {
        crate::action_icons::IconSource::Builtin(icon) => {
            if let Some(raster) = crate::toolbar_icons::raster(icon, icon_px) {
                surface.blend_mask(
                    x,
                    y,
                    raster.width,
                    raster.height,
                    &raster.coverage,
                    color,
                    alpha,
                );
            }
        }
        crate::action_icons::IconSource::Custom(path) => {
            if let Some(icon) = crate::toolbar_icons::raster_custom(path, icon_px) {
                surface.blend_rgba(x, y, icon.width, icon.height, &icon.pixels, alpha);
            }
        }
    }
}

unsafe fn rasterize_text(font: isize, text: &str) -> Option<TextMask> {
    let wide_text: Vec<u16> = text.encode_utf16().collect();
    if wide_text.is_empty() {
        return None;
    }
    let screen = GetDC(std::ptr::null_mut());
    if screen.is_null() {
        return None;
    }
    let mem = CreateCompatibleDC(screen);
    if mem.is_null() {
        let _ = ReleaseDC(std::ptr::null_mut(), screen);
        return None;
    }
    let old_font = SelectObject(mem, font as HGDIOBJ);
    let mut size = SIZE { cx: 0, cy: 0 };
    let _ = GetTextExtentPoint32W(mem, wide_text.as_ptr(), wide_text.len() as i32, &mut size);
    let measured_width = size.cx.max(4);
    let measured_height = size.cy.max(8);
    let pad = 2i32;
    let width = measured_width + pad * 2;
    let height = measured_height + pad * 2;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let bitmap = CreateDIBSection(
        mem,
        &bmi,
        DIB_RGB_COLORS,
        &mut bits,
        std::ptr::null_mut(),
        0,
    );
    if bitmap.is_null() || bits.is_null() {
        if !bitmap.is_null() {
            let _ = DeleteObject(bitmap as HGDIOBJ);
        }
        let _ = SelectObject(mem, old_font);
        let _ = DeleteObject(mem as HGDIOBJ);
        let _ = ReleaseDC(std::ptr::null_mut(), screen);
        return None;
    }
    let old_bitmap = SelectObject(mem, bitmap);
    std::ptr::write_bytes(bits as *mut u8, 0, (width * height * 4) as usize);
    let _ = SetBkMode(mem, 1); // TRANSPARENT
    SetTextColor(mem, 0x00ff_ffff);
    let _ = TextOutW(mem, pad, pad, wide_text.as_ptr(), wide_text.len() as i32);
    let mut coverage = vec![0u8; (width * height) as usize];
    let pixels = bits as *const u8;
    for (index, slot) in coverage.iter_mut().enumerate() {
        let b = *pixels.add(index * 4) as u32;
        let g = *pixels.add(index * 4 + 1) as u32;
        let r = *pixels.add(index * 4 + 2) as u32;
        *slot = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
    }
    let _ = SelectObject(mem, old_bitmap);
    let _ = SelectObject(mem, old_font);
    let _ = DeleteObject(bitmap as HGDIOBJ);
    let _ = DeleteObject(mem as HGDIOBJ);
    let _ = ReleaseDC(std::ptr::null_mut(), screen);
    Some(TextMask {
        width,
        height,
        pad,
        measured_width,
        measured_height,
        coverage,
    })
}

fn draw_text_block(
    surface: &mut crate::toolbar_surface::Surface,
    font: isize,
    text: &str,
    rect: Rect,
    color: u32,
) {
    let Some(mask) = (unsafe { rasterize_text(font, text) }) else {
        return;
    };
    let x = rect.left + ((rect.width() - mask.measured_width) / 2).max(0);
    let y = rect.top + ((rect.height() - mask.measured_height) / 2).max(0);
    surface.blend_mask(
        x - mask.pad,
        y - mask.pad,
        mask.width,
        mask.height,
        &mask.coverage,
        color,
        255,
    );
}

/// Push the premultiplied surface to the layered window.
unsafe fn present_layered(
    hwnd: HWND,
    window_rect: &RECT,
    surface: &crate::toolbar_surface::Surface,
) -> bool {
    let screen = GetDC(std::ptr::null_mut());
    if screen.is_null() {
        return false;
    }
    let mem = CreateCompatibleDC(screen);
    if mem.is_null() {
        let _ = ReleaseDC(std::ptr::null_mut(), screen);
        return false;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: surface.width,
            biHeight: -surface.height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let bitmap = CreateDIBSection(
        mem,
        &bmi,
        DIB_RGB_COLORS,
        &mut bits,
        std::ptr::null_mut(),
        0,
    );
    if bitmap.is_null() || bits.is_null() {
        if !bitmap.is_null() {
            let _ = DeleteObject(bitmap as HGDIOBJ);
        }
        let _ = DeleteObject(mem as HGDIOBJ);
        let _ = ReleaseDC(std::ptr::null_mut(), screen);
        return false;
    }
    std::ptr::copy_nonoverlapping(
        surface.pixels.as_ptr() as *const u8,
        bits as *mut u8,
        surface.pixels.len() * 4,
    );
    let old = SelectObject(mem, bitmap);
    let dst = POINT {
        x: window_rect.left,
        y: window_rect.top,
    };
    let src = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: surface.width,
        cy: surface.height,
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let ok = UpdateLayeredWindow(hwnd, screen, &dst, &size, mem, &src, 0, &blend, ULW_ALPHA);
    let _ = SelectObject(mem, old);
    let _ = DeleteObject(bitmap as HGDIOBJ);
    let _ = DeleteObject(mem as HGDIOBJ);
    let _ = ReleaseDC(std::ptr::null_mut(), screen);
    ok != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::SelectionBounds;
    use rustytext_core::model::Rule;
    use rustytext_core::toolbar::DeliveryPlan;

    fn entry(label: &str) -> ToolbarEntry {
        ToolbarEntry {
            rule: Rule {
                action: "copy".into(),
                ..Default::default()
            },
            label: label.into(),
        }
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop"]
    fn clicking_ai_shows_translation_and_question_popups() {
        use crate::ai::{mock, EngineConfig};
        use rustytext_core::model::{ConfigFile, CustomProvider, Prompt};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

        struct NoExternalActions;
        impl ActionOps for NoExternalActions {
            fn set_clipboard_text(&mut self, _: &str) -> Result<(), String> {
                unreachable!()
            }
            fn get_clipboard_text(&mut self) -> String {
                String::new()
            }
            fn send_paste(&mut self) -> Result<(), String> {
                unreachable!()
            }
            fn open_target(&mut self, _: &str) -> Result<(), String> {
                unreachable!()
            }
        }

        let body = |text: &str| {
            format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n")
                .into_bytes()
        };
        let server = mock::MockServer::start(vec![
            mock::MockResponse::sse("").with_chunks(vec![
                (400, body("Hello")),
                (
                    500,
                    [body(" there."), b"data: [DONE]\n\n".to_vec()].concat(),
                ),
            ]),
            mock::MockResponse::json(
                400,
                r#"{"error":{"message":"Invalid parameters for local-test-key"}}"#,
            ),
            mock::MockResponse::sse("").with_chunks(vec![(
                0,
                [body("Bonjour."), b"data: [DONE]\n\n".to_vec()].concat(),
            )]),
            mock::MockResponse::sse("").with_chunks(vec![(
                0,
                [body("It is a greeting."), b"data: [DONE]\n\n".to_vec()].concat(),
            )]),
            mock::MockResponse::sse("").with_chunks(vec![(
                0,
                [body("First answer"), b"data: [DONE]\n\n".to_vec()].concat(),
            )]),
            mock::MockResponse::sse("").with_chunks(vec![(
                0,
                [body("Second answer"), b"data: [DONE]\n\n".to_vec()].concat(),
            )]),
        ]);
        let mut config = ConfigFile::default();
        config.providers.push(CustomProvider {
            name: "popup-mock".into(),
            base_url: server.base_url(),
            api_key: "local-test-key".into(),
        });
        config.prompts.push(Prompt {
            id: "翻译".into(),
            provider: "popup-mock".into(),
            model: "mock-model".into(),
            translation_pair: Some(["en".into(), "zh".into()]),
            ..Default::default()
        });
        let log =
            std::env::temp_dir().join(format!("rustytext-ai-popup-{}.log", std::process::id()));
        let (notify_tx, notify_rx) = mpsc::channel();
        let config = Arc::new(config);
        let engine = Arc::new(AiEngine::with_config(
            Arc::clone(&config),
            log.clone(),
            Arc::new(move || {
                let _ = notify_tx.send(());
            }),
            EngineConfig::default(),
        ));
        let mut toolbar = ToolbarController::with_config_cell(
            ToolbarShared::new(true),
            ConfigCell::new(Arc::clone(&config)),
            Arc::new(ActionStats::default()),
        )
        .with_ai(Arc::clone(&engine));
        toolbar.ops_factory = Some(Box::new(|| Box::new(NoExternalActions)));

        let click_translation = |toolbar: &mut ToolbarController, generation| {
            toolbar
                .show(ToolbarRequest {
                    generation,
                    pending_prompt: None,
                    result_popup: None,
                    shortcut: String::new(),
                    selection: "这是一段中文，用来验证工具栏翻译会显示结果。".into(),
                    bounds: None,
                    trigger_pos: Point::new(120.0, 120.0),
                    source_window: None,
                    source_app: None,
                    entries: vec![ToolbarEntry::from_rule(Rule {
                        action: "prompt-翻译".into(),
                        ..Default::default()
                    })],
                    overflow: Vec::new(),
                    ocr_session: None,
                    write_back: true,
                })
                .unwrap();
            let rect = toolbar.state.as_ref().unwrap().item_rects[0];
            let pos = ((rect.top + rect.bottom) / 2) << 16 | ((rect.left + rect.right) / 2);
            let hwnd = toolbar.hwnd as HWND;
            unsafe {
                SendMessageW(hwnd, WM_LBUTTONDOWN, 1, pos as LPARAM);
                SendMessageW(hwnd, WM_LBUTTONUP, 0, pos as LPARAM);
            }
            assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
            assert!(toolbar
                .state
                .as_ref()
                .unwrap()
                .result_popup
                .as_ref()
                .unwrap()
                .visible());
            assert_ne!(
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                        toolbar
                            .state
                            .as_ref()
                            .unwrap()
                            .result_popup
                            .as_ref()
                            .unwrap()
                            .test_hwnd(),
                        windows_sys::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE,
                    )
                } & windows_sys::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST as isize,
                0,
                "result popup must be above topmost toolbar and foreground windows"
            );
        };
        let texts = |toolbar: &ToolbarController| {
            toolbar
                .state
                .as_ref()
                .unwrap()
                .result_popup
                .as_ref()
                .unwrap()
                .test_texts()
        };
        let wait = |toolbar: &mut ToolbarController,
                    condition: &dyn Fn(&(String, String)) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                toolbar.refresh_ai_result();
                let text = texts(toolbar);
                if condition(&text) {
                    return text;
                }
                notify_rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or_else(|_| {
                        panic!("result window did not reach expected state: {text:?}")
                    });
            }
        };

        click_translation(&mut toolbar, 1);
        assert_eq!(texts(&toolbar), ("正在请求 AI 服务…".into(), String::new()));
        wait(&mut toolbar, &|text| {
            text.0 == "正在生成…" && text.1 == "Hello"
        });
        wait(&mut toolbar, &|text| {
            text.0 == "已完成" && text.1 == "Hello there."
        });
        click_translation(&mut toolbar, 2);
        let (_, message) = wait(&mut toolbar, &|text| text.0 == "请求失败");
        assert!(message.contains("400") && message.contains("Invalid parameters"));
        assert!(!message.contains("local-test-key"));
        let popup = toolbar
            .state
            .as_ref()
            .unwrap()
            .result_popup
            .as_ref()
            .unwrap();
        popup.test_close();
        assert!(!popup.visible());
        toolbar.refresh_ai_result();
        assert!(toolbar.state.as_ref().unwrap().result_popup.is_none());
        assert_eq!(server.requests().len(), 2);

        let mut deferred = (*config).clone();
        deferred.prompts[0].translation_pair = None;
        deferred.prompts[0].choose_translation_target = true;
        toolbar.config.store(Arc::new(deferred));
        let pending_popup = |toolbar: &ToolbarController| {
            toolbar
                .state
                .as_ref()
                .unwrap()
                .result_popup
                .as_ref()
                .unwrap()
                .test_texts()
        };
        click_translation(&mut toolbar, 3);
        assert!(pending_popup(&toolbar).0.starts_with("待翻译原文"));
        let original = pending_popup(&toolbar).1;
        let popup = toolbar
            .state
            .as_ref()
            .unwrap()
            .result_popup
            .as_ref()
            .unwrap();
        popup.test_translate();
        popup.test_choose("fr");
        assert_eq!(engine.stats().started, 2);
        assert_eq!(server.requests().len(), 2);
        popup.test_close();
        assert_eq!(engine.stats().started, 2);
        click_translation(&mut toolbar, 4);
        let popup = toolbar
            .state
            .as_ref()
            .unwrap()
            .result_popup
            .as_ref()
            .unwrap();
        assert!(popup.test_pin());
        assert!(!popup.test_pin());
        assert!(popup.test_pin());
        popup.test_choose("fr");
        popup.test_translate();
        popup.test_translate();
        wait(&mut toolbar, &|text| {
            text.0 == "已完成" && text.1 == "Bonjour."
        });
        assert_eq!(engine.stats().started, 3);
        let popup = toolbar
            .state
            .as_ref()
            .unwrap()
            .result_popup
            .as_ref()
            .unwrap();
        popup.test_ask("这句话的语气是什么？");
        wait(&mut toolbar, &|text| {
            text.0 == "已完成"
                && text.1.contains("Bonjour.")
                && text.1.contains("It is a greeting.")
        });
        let requests = server.requests();
        assert_eq!(requests.len(), 4);
        let translation = requests[2].body_json();
        assert!(translation["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("French"));
        assert_eq!(translation["messages"][1]["content"], original);
        let follow = requests[3].body_json();
        let messages = follow["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert!(messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("Do not translate the follow-up question"));
        assert_eq!(messages[1]["content"], original);
        assert_eq!(
            messages[2],
            serde_json::json!({"role": "assistant", "content": "Bonjour."})
        );
        assert_eq!(
            messages[3],
            serde_json::json!({"role": "user", "content": "这句话的语气是什么？"})
        );
        click_translation(&mut toolbar, 5);
        let state = toolbar.state.as_ref().unwrap();
        assert_eq!(state.pinned_results.len(), 1);
        assert!(state.pinned_results[0].visible());

        let mut ask = (*config).clone();
        ask.prompts[0].question_mode = true;
        ask.prompts[0].translation_pair = None;
        toolbar.config.store(Arc::new(ask));
        click_translation(&mut toolbar, 6);
        assert!(texts(&toolbar).0.starts_with("待提问"));
        assert_eq!(texts(&toolbar).1, original);
        assert_eq!(server.requests().len(), 4);
        assert_eq!(engine.stats().started, 4);

        let ask = |toolbar: &ToolbarController, question| {
            toolbar
                .state
                .as_ref()
                .unwrap()
                .result_popup
                .as_ref()
                .unwrap()
                .test_ask(question);
        };
        ask(&toolbar, "第一问");
        wait(&mut toolbar, &|text| {
            text.0 == "已完成" && text.1.contains("First answer")
        });
        ask(&toolbar, "第二问");
        let (_, transcript) = wait(&mut toolbar, &|text| {
            text.0 == "已完成" && text.1.contains("Second answer")
        });
        assert!(transcript.contains("你：第一问\r\n\r\nAI：First answer"));
        assert!(transcript.contains("你：第二问\r\n\r\nAI：Second answer"));

        let requests = server.requests();
        assert_eq!(requests.len(), 6);
        let first = requests[4].body_json();
        assert_eq!(first["messages"][1]["content"], original);
        assert_eq!(first["messages"][2]["content"], "第一问");
        let second = requests[5].body_json();
        assert_eq!(second["messages"][2]["content"], "第一问");
        assert_eq!(second["messages"][3]["content"], "First answer");
        assert_eq!(second["messages"][4]["content"], "第二问");

        engine.shutdown();
        let _ = std::fs::remove_file(log);
    }

    #[test]
    fn shared_state_tracks_visibility_and_bounds() {
        let shared = ToolbarShared::new(true);
        assert!(!shared.is_visible());
        assert!(!shared.on_left_press(Point::new(1.0, 1.0)));
        assert!(!shared.on_key_press());
        assert!(!shared.on_wheel());

        shared.set_visible(
            true,
            Some(Rect {
                left: 100,
                top: 100,
                right: 300,
                bottom: 140,
            }),
            0,
        );
        assert!(shared.is_visible());
        assert_eq!(
            shared.bounds(),
            Some(Rect {
                left: 100,
                top: 100,
                right: 300,
                bottom: 140
            })
        );
        // A press inside the toolbar is handled by the window itself.
        assert!(!shared.on_left_press(Point::new(150.0, 120.0)));
        assert_eq!(shared.hide_request_count(), 0);

        // Outside press, key press and wheel request a hide with reasons.
        assert!(shared.on_left_press(Point::new(301.0, 120.0)));
        assert_eq!(shared.last_hide_reason(), Some(HideReason::OutsideClick));
        assert!(shared.on_key_press());
        assert_eq!(shared.last_hide_reason(), Some(HideReason::KeyPress));
        assert!(shared.on_wheel());
        assert_eq!(shared.last_hide_reason(), Some(HideReason::Wheel));
        assert_eq!(shared.hide_request_count(), 3);
    }

    #[test]
    fn popup_bounds_do_not_dismiss_toolbar_from_hook_click() {
        let shared = ToolbarShared::new(true);
        shared.set_visible(
            true,
            Some(Rect {
                left: 100,
                top: 100,
                right: 300,
                bottom: 140,
            }),
            0,
        );
        shared.set_popup_rect(Some(Rect {
            left: 200,
            top: 146,
            right: 420,
            bottom: 240,
        }));
        // A click inside the open popup is handled by the popup itself.
        assert!(!shared.on_left_press(Point::new(260.0, 200.0)));
        assert_eq!(shared.hide_request_count(), 0);
        // Leaving both the toolbar and its popup still dismisses the toolbar.
        assert!(shared.on_left_press(Point::new(500.0, 200.0)));
        assert_eq!(shared.last_hide_reason(), Some(HideReason::OutsideClick));
    }

    #[test]
    fn wheel_dismiss_respects_hide_on_scroll_setting() {
        let disabled = ToolbarShared::new(false);
        disabled.set_visible(
            true,
            Some(Rect {
                left: 0,
                top: 0,
                right: 10,
                bottom: 10,
            }),
            0,
        );
        assert!(!disabled.on_wheel());
        assert_eq!(disabled.hide_request_count(), 0);

        let enabled = ToolbarShared::new(true);
        enabled.set_visible(
            true,
            Some(Rect {
                left: 0,
                top: 0,
                right: 10,
                bottom: 10,
            }),
            0,
        );
        assert!(enabled.on_wheel());
        assert_eq!(enabled.hide_request_count(), 1);
    }

    #[test]
    fn hide_reason_codes_are_stable() {
        assert_eq!(HideReason::OutsideClick.code(), "outside_click");
        assert_eq!(HideReason::KeyPress.code(), "key_press");
        assert_eq!(HideReason::Wheel.code(), "wheel");
        assert_eq!(HideReason::Disabled.code(), "disabled");
    }

    #[test]
    fn toolbar_item_width_includes_icon_and_gap() {
        assert_eq!(toolbar_item_width(40, 1.0, true), 22 + 6 + 40 + 20);
        assert!(toolbar_item_width(40, 1.0, true) > 40 + 2 * 10);
        assert_eq!(toolbar_item_width(10, 1.0, false), 22 + 2 * 8);
        assert_eq!(toolbar_item_width(1, 1.0, true), 22 + 6 + 4 + 2 * 10);
    }

    #[test]
    fn request_placeholder_sanity() {
        // Ensures the constants and request type used by main/actions line up.
        let req = ToolbarRequest {
            generation: 1,
            pending_prompt: None,
            result_popup: None,
            shortcut: "MouseClick+MouseMove".into(),
            selection: "x".into(),
            bounds: Some(SelectionBounds {
                left: 0.0,
                top: 0.0,
                right: 10.0,
                bottom: 10.0,
            }),
            trigger_pos: Point::new(5.0, 5.0),
            source_window: Some(1),
            source_app: None,
            entries: vec![entry("复制")],
            overflow: Vec::new(),
            ocr_session: None,
            write_back: true,
        };
        assert_eq!(req.entries.len(), 1);
        assert_eq!(TOOLBAR_WINDOW_TITLE, "RustyText Toolbar");
        // Guard against accidental removal of the delivery-plan import.
        let _ = DeliveryPlan::Skip(rustytext_core::toolbar::DeliverySkip::EmptySelection);
    }

    #[test]
    fn toolbar_popup_opens_below_trigger_and_aligns_to_its_right_edge() {
        let anchor = Rect {
            left: 400,
            top: 100,
            right: 480,
            bottom: 132,
        };
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 1200,
            bottom: 900,
        };

        assert_eq!(popup_position(anchor, monitor, (240, 180), 1.0), (240, 136));
    }

    #[test]
    fn toolbar_popup_flips_above_near_monitor_bottom() {
        let anchor = Rect {
            left: 400,
            top: 760,
            right: 480,
            bottom: 790,
        };
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 1200,
            bottom: 900,
        };

        assert_eq!(popup_position(anchor, monitor, (240, 180), 1.0), (240, 576));
    }

    #[test]
    fn cascading_group_popup_flips_left_at_monitor_edge() {
        let anchor = Rect {
            left: 700,
            top: 130,
            right: 760,
            bottom: 160,
        };
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };

        assert_eq!(
            submenu_position(anchor, monitor, (200, 120), 1.0),
            (498, 130)
        );
    }

    #[test]
    fn action_group_entry_is_a_popup_trigger_not_an_executable_action() {
        let mut group_entry = entry("复制");
        assert!(!entry_opens_group(&group_entry));
        group_entry.rule.action = "group-code".into();
        assert!(entry_opens_group(&group_entry));
        assert_eq!(PopupMode::default(), PopupMode::Overflow);
        let mode = PopupMode::Group {
            group_id: "code".into(),
            from_overflow: true,
        };
        assert_eq!(
            mode,
            PopupMode::Group {
                group_id: "code".into(),
                from_overflow: true
            }
        );
    }

    #[test]
    fn right_click_action_group_resolves_to_first_runnable_action() {
        use rustytext_core::model::{ActionGroup, ConfigFile, GroupAction};

        let mut config = ConfigFile::default();
        config.action_groups.push(ActionGroup {
            id: "code".into(),
            name: "代码".into(),
            actions: vec![
                GroupAction {
                    action: "cut".into(),
                    ..Default::default()
                },
                GroupAction {
                    action: "copy".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        config.action_groups.push(ActionGroup {
            id: "nested".into(),
            name: "嵌套".into(),
            actions: vec![GroupAction {
                action: "group-code".into(),
                ..Default::default()
            }],
            ..Default::default()
        });
        config.action_groups.push(ActionGroup {
            id: "empty".into(),
            ..Default::default()
        });

        let mut group_entry = entry("代码");
        group_entry.rule.action = "group-code".into();
        assert_eq!(
            first_runnable_group_entry(&config, &group_entry)
                .unwrap()
                .rule
                .action,
            "cut"
        );
        assert!(first_runnable_group_entry(&config, &entry("复制")).is_none());
        group_entry.rule.action = "group-nested".into();
        assert_eq!(
            first_runnable_group_entry(&config, &group_entry)
                .unwrap()
                .rule
                .action,
            "cut"
        );
        group_entry.rule.action = "group-empty".into();
        assert!(first_runnable_group_entry(&config, &group_entry).is_none());
    }
}
