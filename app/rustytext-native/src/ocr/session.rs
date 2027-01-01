//! OCR capture session: frozen-screen overlay, in-place text layer and the
//! short-lived UI thread that owns both windows.

use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rustytext_core::gesture::Point;
use rustytext_core::ocr::{
    selection_text, Line, OcrErrorCode, MIN_SELECTION_PX, PRODUCT_MAX_IMAGE_DIM,
};

use super::geom::{self, RectF};
use super::job::{self, JobHandle, JobOutcome};
use crate::platform::SelectionBounds;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, ClientToScreen, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, InvalidateRect,
    ReleaseDC, ScreenToClient, SelectObject, SetBkMode, SetTextColor, StretchDIBits, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_NORMAL, HDC,
    HFONT, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
    LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW, SetCursor, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, CREATESTRUCTW,
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HWND_NOTOPMOST, MSG, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_SHOW, WNDCLASSW, WM_CAPTURECHANGED, WM_DESTROY,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCREATE, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WM_TIMER, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, IDC_ARROW, IDC_CROSS, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
};

const CLASS_NAME: &str = "RustyTextOcrSession";
const WM_OCR_JOB: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 10;
const WM_OCR_CANCEL: u32 = windows_sys::Win32::UI::WindowsAndMessaging::WM_APP + 11;
const TIMER_DISMISS: usize = 1;
const MAX_SNAPSHOT_PIXELS: i64 = 64_000_000;

pub struct OcrDelivery {
    pub session_id: u64,
    pub text: String,
    pub bounds: SelectionBounds,
    pub trigger_pos: Point,
    pub source_app: Option<String>,
}

pub type DeliveryFn = Arc<dyn Fn(OcrDelivery) + Send + Sync>;

pub struct ActiveToken {
    pub cancel: AtomicBool,
    pub hwnd: AtomicIsize,
    done: Mutex<bool>,
    ready: Condvar,
}

impl ActiveToken {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            cancel: AtomicBool::new(false),
            hwnd: AtomicIsize::new(0),
            done: Mutex::new(false),
            ready: Condvar::new(),
        })
    }

    fn complete(&self) {
        if let Ok(mut done) = self.done.lock() {
            *done = true;
            self.ready.notify_all();
        }
    }

    fn wait_done(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        if let Ok(mut done) = self.done.lock() {
            while !*done {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match self.ready.wait_timeout(done, remaining) {
                    Ok((guard, _)) => done = guard,
                    Err(_) => break,
                }
            }
        }
    }
}

struct ActiveEntry {
    id: u64,
    token: Arc<ActiveToken>,
}

static ACTIVE: Mutex<Option<ActiveEntry>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static DELIVERY: Mutex<Option<DeliveryFn>> = Mutex::new(None);

pub fn set_delivery(delivery: DeliveryFn) {
    if let Ok(mut slot) = DELIVERY.lock() {
        *slot = Some(delivery);
    }
}

pub fn is_session_active(id: u64) -> bool {
    ACTIVE
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|entry| entry.id == id))
        .unwrap_or(false)
}

/// Requests capture on the current thread's owner loop. Cancels and waits for
/// any previous session first so two layers never overlap.
pub fn trigger() {
    cancel_active_and_wait();
    let delivery = DELIVERY.lock().ok().and_then(|slot| slot.clone());
    let Some(delivery) = delivery else {
        return;
    };
    let token = ActiveToken::new();
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut slot) = ACTIVE.lock() {
        *slot = Some(ActiveEntry {
            id,
            token: Arc::clone(&token),
        });
    }
    let token_thread = Arc::clone(&token);
    let _ = std::thread::Builder::new()
        .name("rustytext-ocr-session".into())
        .spawn(move || {
            run_session(id, token_thread, delivery);
        });
}

/// Cancels the running session (if any) and waits until its thread has
/// reaped the helper and destroyed its windows.
pub fn cancel_active_and_wait() {
    let entry = ACTIVE
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    let Some(entry) = entry else {
        return;
    };
    entry.token.cancel.store(true, Ordering::SeqCst);
    let hwnd = entry.token.hwnd.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(hwnd as HWND, WM_OCR_CANCEL, 0, 0);
        }
    }
    entry.token.wait_done(Duration::from_secs(2));
    if let Ok(mut slot) = ACTIVE.lock() {
        if slot.as_ref().is_some_and(|current| current.id != entry.id) {
            return;
        }
        *slot = None;
    }
}

enum Phase {
    Capturing,
    /// Selection drawn; the user can move/resize the box before confirming.
    Adjusting,
    Recognizing,
    Selecting,
    Dismissing,
}

/// Active drag adjustment inside the Adjusting phase.
#[derive(Clone, Copy)]
enum Adjust {
    None,
    Move { grab_x: i32, grab_y: i32 },
    Resize { handle: Handle },
}

#[derive(Clone, Copy, PartialEq)]
enum Handle {
    TopLeft,
    Top,
    TopRight,
    Left,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

struct Session {
    id: u64,
    token: Arc<ActiveToken>,
    delivery: DeliveryFn,
    phase: Phase,
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
    scale: f32,
    bright: Vec<u32>,
    dim: Vec<u32>,
    overlay: HWND,
    font: HFONT,
    dragging: bool,
    drag_start: (i32, i32),
    drag_current: (i32, i32),
    sel_rect: Option<(i32, i32, i32, i32)>,
    status: Option<String>,
    job: Option<JobHandle>,
    lines: Vec<Line>,
    source_app: Option<String>,
    // text layer state
    layer_x: i32,
    layer_y: i32,
    layer_w: i32,
    layer_h: i32,
    layer_scratch: Vec<u32>,
    highlights: Vec<RectF>,
    sel_start: Option<(usize, usize)>,
    sel_end: Option<(usize, usize)>,
    sel_active: bool,
    press_pos: (i32, i32),
    adjust: Adjust,
    closing: bool,
    finished: Cell<bool>,
}

fn wide(text: &str) -> Vec<u16> {
    crate::wide(text)
}

fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

fn bitmap_info(width: i32, height: i32) -> BITMAPINFO {
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    info
}

unsafe fn blit_pixels(
    hdc: HDC,
    pixels: &[u32],
    bitmap_w: i32,
    bitmap_h: i32,
    dst_x: i32,
    dst_y: i32,
    width: i32,
    height: i32,
    src_x: i32,
    src_y: i32,
) {
    if width <= 0 || height <= 0 || pixels.is_empty() {
        return;
    }
    let info = bitmap_info(bitmap_w, bitmap_h);
    StretchDIBits(
        hdc,
        dst_x,
        dst_y,
        width,
        height,
        src_x,
        src_y,
        width,
        height,
        pixels.as_ptr() as *const _,
        &info,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
}

fn fill_rect_solid(hdc: HDC, x: i32, y: i32, w: i32, h: i32, color: u32) {
    if w <= 0 || h <= 0 {
        return;
    }
    let rect = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    unsafe {
        let brush = CreateSolidBrush(color);
        if !brush.is_null() {
            FillRect(hdc, &rect, brush);
            DeleteObject(brush);
        }
    }
}

fn blend_rect(buf: &mut [u32], width: i32, height: i32, rect: RectF, color: (u8, u8, u8), alpha: f32) {
    let x0 = rect.x.floor().max(0.0) as i32;
    let y0 = rect.y.floor().max(0.0) as i32;
    let x1 = (rect.x + rect.w).ceil().min(width as f32) as i32;
    let y1 = (rect.y + rect.h).ceil().min(height as f32) as i32;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let (cr, cg, cb) = (color.0 as f32, color.1 as f32, color.2 as f32);
    let inverse = 1.0 - alpha;
    for y in y0..y1 {
        let row = y as usize * width as usize;
        for x in x0..x1 {
            let index = row + x as usize;
            let pixel = buf[index];
            let b = (pixel & 0xFF) as f32 * inverse + cb * alpha;
            let g = ((pixel >> 8) & 0xFF) as f32 * inverse + cg * alpha;
            let r = ((pixel >> 16) & 0xFF) as f32 * inverse + cr * alpha;
            buf[index] = (pixel & 0xFF00_0000)
                | ((r as u32) << 16)
                | ((g as u32) << 8)
                | (b as u32);
        }
    }
}

fn dim_pixels(source: &[u32]) -> Vec<u32> {
    source
        .iter()
        .map(|pixel| {
            let b = (pixel & 0xFF) * 45 / 100;
            let g = ((pixel >> 8) & 0xFF) * 45 / 100;
            let r = ((pixel >> 16) & 0xFF) * 45 / 100;
            0xFF00_0000 | (r << 16) | (g << 8) | b
        })
        .collect()
}

unsafe fn capture_screen(vx: i32, vy: i32, vw: i32, vh: i32) -> Option<Vec<u32>> {
    let screen_dc = GetDC(null_mut());
    if screen_dc.is_null() {
        return None;
    }
    let mem_dc = CreateCompatibleDC(screen_dc);
    if mem_dc.is_null() {
        ReleaseDC(null_mut(), screen_dc);
        return None;
    }
    let info = bitmap_info(vw, vh);
    let mut bits: *mut core::ffi::c_void = null_mut();
    let dib = CreateDIBSection(mem_dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if dib.is_null() || bits.is_null() {
        DeleteDC(mem_dc);
        ReleaseDC(null_mut(), screen_dc);
        return None;
    }
    let old = SelectObject(mem_dc, dib);
    let ok = BitBlt(mem_dc, 0, 0, vw, vh, screen_dc, vx, vy, SRCCOPY | CAPTUREBLT);
    let pixels = if ok != 0 {
        let count = vw as usize * vh as usize;
        Some(std::slice::from_raw_parts(bits as *const u32, count).to_vec())
    } else {
        None
    };
    SelectObject(mem_dc, old);
    DeleteObject(dib);
    DeleteDC(mem_dc);
    ReleaseDC(null_mut(), screen_dc);
    pixels
}

fn ensure_class() -> bool {
    use std::sync::OnceLock;
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| unsafe {
        let hinstance = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.style = CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS;
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = hinstance;
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        let class = wide(CLASS_NAME);
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc) != 0
    })
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = lparam as *const CREATESTRUCTW;
        if !create.is_null() {
            let ptr = (*create).lpCreateParams as isize;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr);
        }
        return 1;
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Session;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let session = &mut *ptr;
    session.handle(hwnd, msg, wparam, lparam)
}

fn run_session(id: u64, token: Arc<ActiveToken>, delivery: DeliveryFn) {
    if token.cancel.load(Ordering::SeqCst) {
        crate::log_event(&format!("ocr session={id} superseded before start"));
        token.complete();
        return;
    }
    let (vx, vy, vw, vh) = virtual_screen();
    if vw <= 0 || vh <= 0 || i64::from(vw) * i64::from(vh) > MAX_SNAPSHOT_PIXELS {
        crate::log_event("ocr capture rejected reason=screen_budget");
        token.complete();
        return;
    }
    if !ensure_class() {
        crate::log_event("ocr capture failed reason=register_class");
        token.complete();
        return;
    }
    let Some(bright) = (unsafe { capture_screen(vx, vy, vw, vh) }) else {
        crate::log_event("ocr capture failed reason=bitblt");
        token.complete();
        return;
    };
    let dim = dim_pixels(&bright);
    let scale = crate::platform::monitor_for_point(vx + 1, vy + 1)
        .map(|monitor| monitor.scale as f32)
        .unwrap_or(1.0);
    let font = unsafe {
        CreateFontW(
            -(15.0 * scale).round() as i32,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            u32::from(OUT_DEFAULT_PRECIS),
            u32::from(CLIP_DEFAULT_PRECIS),
            u32::from(CLEARTYPE_QUALITY),
            u32::from(DEFAULT_PITCH | FF_SWISS),
            wide("Microsoft YaHei UI").as_ptr(),
        )
    };
    let session = Box::new(Session {
        id,
        token: Arc::clone(&token),
        delivery,
        phase: Phase::Capturing,
        vx,
        vy,
        vw,
        vh,
        scale,
        bright,
        dim,
        overlay: null_mut(),
        font,
        dragging: false,
        drag_start: (0, 0),
        drag_current: (0, 0),
        sel_rect: None,
        status: None,
        job: None,
        lines: Vec::new(),
        source_app: None,
        layer_x: 0,
        layer_y: 0,
        layer_w: 0,
        layer_h: 0,
        layer_scratch: Vec::new(),
        highlights: Vec::new(),
        sel_start: None,
        sel_end: None,
        sel_active: false,
        press_pos: (0, 0),
        adjust: Adjust::None,
        closing: false,
        finished: Cell::new(false),
    });
    let raw = Box::into_raw(session);
    unsafe {
        let hinstance = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(null());
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            wide(CLASS_NAME).as_ptr(),
            wide("RustyText OCR").as_ptr(),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            null_mut(),
            null_mut(),
            hinstance,
            raw as *const core::ffi::c_void,
        );
        if hwnd.is_null() {
            drop(Box::from_raw(raw));
            token.complete();
            return;
        }
        let state = &mut *raw;
        state.overlay = hwnd;
        state.token.hwnd.store(hwnd as isize, Ordering::SeqCst);
        // Re-assert the exact physical bounds after creation. On high-DPI
        // displays the initial popup position/size can be adjusted by Windows,
        // which would shift every client-space hit coordinate relative to the
        // captured screen pixels.
        SetWindowPos(
            hwnd,
            null_mut(),
            vx,
            vy,
            vw,
            vh,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
        let mut wr: RECT = std::mem::zeroed();
        let mut cr: RECT = std::mem::zeroed();
        let mut origin = POINT { x: 0, y: 0 };
        GetWindowRect(hwnd, &mut wr);
        GetClientRect(hwnd, &mut cr);
        ClientToScreen(hwnd, &mut origin);
        crate::log_event(&format!(
            "ocr session={id} geometry want=({vx},{vy},{vw},{vh}) win=({},{},{},{}) origin=({},{}) client=({},{}) dpi={}",
            wr.left,
            wr.top,
            wr.right - wr.left,
            wr.bottom - wr.top,
            origin.x,
            origin.y,
            cr.right - cr.left,
            cr.bottom - cr.top,
            GetDpiForWindow(hwnd),
        ));
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        let _ = set_focus_compat(hwnd);

        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        drop(Box::from_raw(raw));
    }
    token.complete();
}

unsafe fn set_focus_compat(hwnd: HWND) -> isize {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    SetFocus(hwnd) as isize
}

impl Session {
    fn log(&self, message: &str) {
        crate::log_event(&format!("ocr session={} {message}", self.id));
    }

    /// Switches the overlay into the editable-selection phase: the box can be
    /// moved or resized before the user confirms recognition.
    fn enter_adjust(&mut self) {
        if !matches!(self.phase, Phase::Adjusting) {
            self.phase = Phase::Adjusting;
            self.adjust = Adjust::None;
            self.log("adjust enter");
        }
        unsafe {
            if !self.overlay.is_null() {
                InvalidateRect(self.overlay, null(), 0);
            }
        }
    }

    /// Confirms the current selection and starts OCR.
    fn start_recognition(&mut self) {
        let Some((x, y, w, h)) = self.sel_rect else {
            self.finish();
            return;
        };
        if w < MIN_SELECTION_PX || h < MIN_SELECTION_PX {
            self.finish();
            return;
        }
        self.begin_recognition(x, y, w, h);
    }

    fn point_in_selection(&self, point: (i32, i32)) -> bool {
        matches!(self.sel_rect, Some((x, y, w, h))
            if point.0 >= x && point.0 <= x + w && point.1 >= y && point.1 <= y + h)
    }

    /// Handle hit test; grab zones extend ~9px around each handle.
    fn hover_handle(&self, point: (i32, i32)) -> Option<Handle> {
        let (x, y, w, h) = self.sel_rect?;
        const HIT: i32 = 9;
        let near_x = |ax: i32| (point.0 - ax).abs() <= HIT;
        let near_y = |ay: i32| (point.1 - ay).abs() <= HIT;
        let (cx0, cx1, cy0, cy1) = (x, x + w, y, y + h);
        let top = near_y(cy0) && point.0 >= cx0 - HIT && point.0 <= cx1 + HIT;
        let bottom = near_y(cy1) && point.0 >= cx0 - HIT && point.0 <= cx1 + HIT;
        let left = near_x(cx0) && point.1 >= cy0 - HIT && point.1 <= cy1 + HIT;
        let right = near_x(cx1) && point.1 >= cy0 - HIT && point.1 <= cy1 + HIT;
        match (top, bottom, left, right) {
            (true, _, true, _) => Some(Handle::TopLeft),
            (true, _, _, true) => Some(Handle::TopRight),
            (_, true, true, _) => Some(Handle::BottomLeft),
            (_, true, _, true) => Some(Handle::BottomRight),
            (true, _, _, _) => Some(Handle::Top),
            (_, true, _, _) => Some(Handle::Bottom),
            (_, _, true, _) => Some(Handle::Left),
            (_, _, _, true) => Some(Handle::Right),
            _ => None,
        }
    }

    /// What a press at `point` does in the Adjusting phase: resize from a
    /// handle, move from inside the box, or nothing (new drag handled by the
    /// caller) from outside.
    fn adjust_hit(&self, point: (i32, i32)) -> Option<Adjust> {
        if let Some(handle) = self.hover_handle(point) {
            return Some(Adjust::Resize { handle });
        }
        if self.point_in_selection(point) {
            return Some(Adjust::Move {
                grab_x: point.0,
                grab_y: point.1,
            });
        }
        None
    }

    /// Applies a resize drag for `handle`, keeping the opposite edge fixed.
    fn resize_rect(&self, handle: Handle, cur: (i32, i32)) -> (i32, i32, i32, i32) {
        let Some((x, y, w, h)) = self.sel_rect else {
            return (0, 0, 0, 0);
        };
        let min = MIN_SELECTION_PX;
        match handle {
            Handle::Top => {
                let ny = cur.1.clamp(0, y + h - min);
                (x, ny, w, y + h - ny)
            }
            Handle::Bottom => (x, y, w, (cur.1 - y).clamp(min, self.vh - y)),
            Handle::Left => {
                let nx = cur.0.clamp(0, x + w - min);
                (nx, y, x + w - nx, h)
            }
            Handle::Right => (x, y, (cur.0 - x).clamp(min, self.vw - x), h),
            _ => {
                let anchor = match handle {
                    Handle::TopLeft => (x + w, y + h),
                    Handle::TopRight => (x, y + h),
                    Handle::BottomLeft => (x + w, y),
                    _ => (x, y),
                };
                corner_rect(anchor, cur, min, self.vw, self.vh)
            }
        }
    }

    fn update_cursor(&self, point: (i32, i32)) {
        let id = if matches!(self.phase, Phase::Adjusting) {
            match self.hover_handle(point) {
                Some(handle) => match handle {
                    Handle::TopLeft | Handle::BottomRight => IDC_SIZENWSE,
                    Handle::TopRight | Handle::BottomLeft => IDC_SIZENESW,
                    Handle::Top | Handle::Bottom => IDC_SIZENS,
                    Handle::Left | Handle::Right => IDC_SIZEWE,
                },
                None => {
                    if self.point_in_selection(point) {
                        IDC_SIZEALL
                    } else {
                        IDC_CROSS
                    }
                }
            }
        } else {
            IDC_CROSS
        };
        unsafe {
            SetCursor(LoadCursorW(null_mut(), id));
        }
    }

    /// Recognized-words view rendered on the overlay: the frozen crop is
    /// re-blended with selection highlights, plus a hint bar.
    fn paint_result_ui(&mut self, hdc: HDC, x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 || self.bright.is_empty() {
            return;
        }
        self.layer_scratch.clear();
        self.layer_scratch.reserve((w * h) as usize);
        for row in 0..h {
            let start = ((y + row) as usize) * self.vw as usize + x as usize;
            self.layer_scratch
                .extend_from_slice(&self.bright[start..start + w as usize]);
        }
        for rect in &self.highlights {
            blend_rect(&mut self.layer_scratch, w, h, *rect, (64, 128, 255), 0.35);
        }
        unsafe {
            blit_pixels(hdc, &self.layer_scratch, w, h, x, y, w, h, 0, 0);
        }
        let hint = "划选文字执行动作 · 点击空白或 Esc 退出";
        let hw = (hint.chars().count() as f32 * 15.0 * self.scale + 24.0).round() as i32;
        let hh = (26.0 * self.scale).round() as i32;
        let hx = (x + w / 2 - hw / 2).clamp(4, (self.vw - hw - 4).max(4));
        let hy = if y + h + hh + 8 <= self.vh {
            y + h + 8
        } else {
            (y - hh - 8).max(4)
        };
        unsafe {
            fill_rect_solid(hdc, hx, hy, hw, hh, 0x0020_2020);
            draw_frame(hdc, hx, hy, hw, hh, 0x0070_7070);
            draw_text(
                hdc,
                self.font,
                hint,
                RECT {
                    left: hx + 12,
                    top: hy,
                    right: hx + hw - 12,
                    bottom: hy + hh,
                },
                0x00FF_FFFF,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
    }

    /// Handle squares and the operation hint drawn in the Adjusting phase.
    fn paint_adjust_ui(&self, hdc: HDC, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            let size = (9.0 * self.scale).round() as i32;
            let half = size / 2;
            let spots = [
                (x, y),
                (x + w / 2, y),
                (x + w, y),
                (x, y + h / 2),
                (x + w, y + h / 2),
                (x, y + h),
                (x + w / 2, y + h),
                (x + w, y + h),
            ];
            for (hx, hy) in spots {
                fill_rect_solid(hdc, hx - half, hy - half, size, size, 0x00FF_FFFF);
                draw_frame(hdc, hx - half, hy - half, size, size, 0x0020_2020);
            }
            let hint = "拖动调整选框 · 回车或双击识别 · Esc 取消";
            let hw = (hint.chars().count() as f32 * 15.0 * self.scale + 24.0).round() as i32;
            let hh = (26.0 * self.scale).round() as i32;
            let hx = (x + w / 2 - hw / 2).clamp(4, (self.vw - hw - 4).max(4));
            let hy = if y + h + hh + 8 <= self.vh {
                y + h + 8
            } else {
                (y - hh - 8).max(4)
            };
            fill_rect_solid(hdc, hx, hy, hw, hh, 0x0020_2020);
            draw_frame(hdc, hx, hy, hw, hh, 0x0070_7070);
            draw_text(
                hdc,
                self.font,
                hint,
                RECT {
                    left: hx + 12,
                    top: hy,
                    right: hx + hw - 12,
                    bottom: hy + hh,
                },
                0x00FF_FFFF,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
    }


    fn handle(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if hwnd == self.overlay {
            self.overlay_message(hwnd, msg, wparam, lparam)
        } else {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }

    fn finish(&mut self) {
        if self.closing {
            return;
        }
        self.closing = true;
        if let Some(mut job) = self.job.take() {
            job.cancel_and_join();
        }
        if !self.overlay.is_null() {
            unsafe {
                DestroyWindow(self.overlay);
            }
            self.overlay = null_mut();
        }
        self.bright.clear();
        self.dim.clear();
        self.bright.shrink_to_fit();
        self.dim.shrink_to_fit();
        self.layer_scratch.clear();
        if self.finished.replace(true) == false {
            crate::platform::trim_working_set();
            self.log("closed");
        }
        unsafe {
            PostQuitMessage(0);
        }
    }

    fn schedule_dismiss(&mut self, message: String, delay_ms: u32) {
        self.phase = Phase::Dismissing;
        let brief: String = message.chars().take(48).collect();
        self.log(&format!("dismiss {brief}"));
        self.status = Some(message);
        let hwnd = self.overlay;
        if !hwnd.is_null() {
            unsafe {
                SetTimer(hwnd, TIMER_DISMISS, delay_ms, None);
                InvalidateRect(hwnd, null(), 0);
            }
        }
    }

    // -----------------------------------------------------------------
    // Overlay
    // -----------------------------------------------------------------

    fn overlay_message(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_PAINT => {
                self.paint_overlay(hwnd);
                0
            }
            WM_ERASEBKGND => 1,
            WM_LBUTTONDOWN => {
                match self.phase {
                    Phase::Capturing => {
                        self.dragging = true;
                        self.drag_start = pointer_point(hwnd, lparam);
                        self.drag_current = self.drag_start;
                        self.sel_rect = Some((self.drag_start.0, self.drag_start.1, 0, 0));
                        unsafe {
                            SetCapture(hwnd);
                            InvalidateRect(hwnd, null(), 0);
                        }
                    }
                    Phase::Adjusting => {
                        let point = pointer_point(hwnd, lparam);
                        match self.adjust_hit(point) {
                            Some(hit) => {
                                self.adjust = hit;
                                unsafe {
                                    SetCapture(hwnd);
                                }
                            }
                            None => {
                                // Click outside the box starts a fresh selection.
                                self.dragging = true;
                                self.drag_start = point;
                                self.drag_current = point;
                                self.sel_rect = Some((point.0, point.1, 0, 0));
                                unsafe {
                                    SetCapture(hwnd);
                                    InvalidateRect(hwnd, null(), 0);
                                }
                            }
                        }
                    }
                    Phase::Selecting => {
                        let (cx, cy) = pointer_point(hwnd, lparam);
                        let Some((x, y, w, h)) = self.sel_rect else {
                            return 0;
                        };
                        let (px, py) = (cx - x, cy - y);
                        // Only a click outside the recognized box dismisses the
                        // session. Inside the box, a click always selects the
                        // nearest word instead of closing the overlay.
                        if px < 0 || py < 0 || px > w || py > h {
                            self.finish();
                            return 0;
                        }
                        let hit = geom::hit_start(&self.lines, px as f32, py as f32)
                            .or_else(|| geom::hit_end(&self.lines, px as f32, py as f32));
                        if let Some(hit) = hit {
                            self.sel_start = Some(hit);
                            self.sel_end = Some(hit);
                            self.sel_active = false;
                            self.press_pos = (px, py);
                            self.recompute_highlights();
                            unsafe {
                                SetCapture(hwnd);
                                InvalidateRect(hwnd, null(), 0);
                            }
                        }
                    }
                    _ => {}
                }
                0
            }
            WM_MOUSEMOVE => {
                let point = pointer_point(hwnd, lparam);
                if self.dragging {
                    self.drag_current = point;
                    self.sel_rect = Some(normalized_rect(self.drag_start, self.drag_current));
                    unsafe {
                        InvalidateRect(hwnd, null(), 0);
                    }
                } else if matches!(self.phase, Phase::Adjusting) {
                    match self.adjust {
                        Adjust::Move { grab_x, grab_y } => {
                            if let Some((x, y, w, h)) = self.sel_rect {
                                // Re-anchor every event and cap the per-event
                                // delta so a stray coordinate cannot fling the
                                // box across the screen.
                                let dx = (point.0 - grab_x).clamp(-64, 64);
                                let dy = (point.1 - grab_y).clamp(-64, 64);
                                let nx = (x + dx).clamp(0, (self.vw - w).max(0));
                                let ny = (y + dy).clamp(0, (self.vh - h).max(0));
                                self.sel_rect = Some((nx, ny, w, h));
                                self.adjust = Adjust::Move {
                                    grab_x: point.0,
                                    grab_y: point.1,
                                };
                                unsafe {
                                    InvalidateRect(hwnd, null(), 0);
                                }
                            }
                        }
                        Adjust::Resize { handle } => {
                            self.sel_rect = Some(self.resize_rect(handle, point));
                            unsafe {
                                InvalidateRect(hwnd, null(), 0);
                            }
                        }
                        Adjust::None => {
                            self.update_cursor(point);
                        }
                    }
                } else if matches!(self.phase, Phase::Selecting)
                    && self.sel_start.is_some()
                    && unsafe { GetCapture() == hwnd }
                {
                    let Some((x, y, _, _)) = self.sel_rect else {
                        return 0;
                    };
                    let (px, py) = (point.0 - x, point.1 - y);
                    if !self.sel_active
                        && ((px - self.press_pos.0).abs() >= 2
                            || (py - self.press_pos.1).abs() >= 2)
                    {
                        self.sel_active = true;
                    }
                    if let Some(hit) = geom::hit_end(&self.lines, px as f32, py as f32) {
                        self.sel_end = Some(hit);
                        self.recompute_highlights();
                        unsafe {
                            InvalidateRect(hwnd, null(), 0);
                        }
                    }
                }
                0
            }
            WM_LBUTTONUP => {
                if self.dragging {
                    self.dragging = false;
                    unsafe {
                        ReleaseCapture();
                    }
                    self.drag_current = pointer_point(hwnd, lparam);
                    let (x, y, w, h) = normalized_rect(self.drag_start, self.drag_current);
                    if w < MIN_SELECTION_PX || h < MIN_SELECTION_PX {
                        self.finish();
                        return 0;
                    }
                    self.sel_rect = Some((x, y, w, h));
                    self.enter_adjust();
                } else if !matches!(self.adjust, Adjust::None) {
                    self.adjust = Adjust::None;
                    unsafe {
                        ReleaseCapture();
                    }
                    if let Some((_, _, w, h)) = self.sel_rect {
                        if w < MIN_SELECTION_PX || h < MIN_SELECTION_PX {
                            self.finish();
                            return 0;
                        }
                    }
                    unsafe {
                        InvalidateRect(hwnd, null(), 0);
                    }
                } else if matches!(self.phase, Phase::Selecting) && self.sel_start.is_some() {
                    unsafe {
                        ReleaseCapture();
                    }
                    if let (true, Some(start), Some(end)) =
                        (self.sel_active, self.sel_start, self.sel_end)
                    {
                        // Keep the highlighted range visible while the toolbar
                        // is open; the next click or dismissal clears it.
                        self.deliver_selection(start, end);
                    } else {
                        self.highlights.clear();
                    }
                    self.sel_start = None;
                    self.sel_end = None;
                    self.sel_active = false;
                    unsafe {
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                0
            }
            WM_LBUTTONDBLCLK => {
                if matches!(self.phase, Phase::Adjusting) {
                    let point = pointer_point(hwnd, lparam);
                    if self.point_in_selection(point) {
                        self.start_recognition();
                        return 0;
                    }
                }
                0
            }
            WM_RBUTTONDOWN => {
                if matches!(
                    self.phase,
                    Phase::Capturing | Phase::Adjusting | Phase::Selecting
                ) {
                    self.finish();
                }
                0
            }
            WM_KEYDOWN => {
                if wparam as u16 == VK_ESCAPE {
                    self.finish();
                } else if wparam as u16 == VK_RETURN && matches!(self.phase, Phase::Adjusting) {
                    self.start_recognition();
                }
                0
            }
            WM_CAPTURECHANGED => {
                if self.dragging {
                    self.dragging = false;
                    self.sel_rect = None;
                    unsafe {
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                0
            }
            WM_OCR_JOB => {
                self.handle_job_done();
                0
            }
            WM_OCR_CANCEL => {
                self.log("cancel");
                self.finish();
                0
            }
            WM_SETCURSOR => {
                if (lparam & 0xFFFF) as u16 == 1 {
                    let point = cursor_client(hwnd).unwrap_or((0, 0));
                    if matches!(self.phase, Phase::Selecting) {
                        let over_text = self.sel_rect.is_some_and(|(x, y, _, _)| {
                            geom::hit_start(&self.lines, (point.0 - x) as f32, (point.1 - y) as f32)
                                .is_some()
                        });
                        let cursor = unsafe {
                            LoadCursorW(null_mut(), if over_text { IDC_IBEAM } else { IDC_ARROW })
                        };
                        unsafe {
                            SetCursor(cursor);
                        }
                    } else {
                        self.update_cursor(point);
                    }
                    1
                } else {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            WM_TIMER => {
                if wparam == TIMER_DISMISS {
                    self.finish();
                }
                0
            }
            WM_DESTROY => 0,
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn paint_overlay(&mut self, hwnd: HWND) {
        unsafe {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut paint);
            if hdc.is_null() {
                return;
            }
            blit_pixels(
                hdc, &self.dim, self.vw, self.vh, 0, 0, self.vw, self.vh, 0, 0,
            );
            if let Some((x, y, w, h)) = self.sel_rect {
                if w > 0 && h > 0 {
                    // `StretchDIBits` interprets `src_y` of a top-down DIB
                    // from the bottom edge even though `biHeight < 0` makes
                    // the buffer top-down. Passing a non-zero `src_y` therefore
                    // mirrors the crop vertically. Always blit a tightly packed
                    // crop with `src_x = src_y = 0` instead.
                    self.layer_scratch.clear();
                    self.layer_scratch.reserve((w * h) as usize);
                    for row in 0..h {
                        let start = ((y + row) as usize) * self.vw as usize + x as usize;
                        self.layer_scratch
                            .extend_from_slice(&self.bright[start..start + w as usize]);
                    }
                    blit_pixels(hdc, &self.layer_scratch, w, h, x, y, w, h, 0, 0);
                    draw_frame(hdc, x, y, w, h, 0x00FF_FFFF);
                }
                if matches!(self.phase, Phase::Capturing) {
                    let label = format!("{w} × {h}");
                    let label_w = (text_width(&label, self.scale) + 12.0).round() as i32;
                    let label_h = (22.0 * self.scale).round() as i32;
                    let lx = (x + 6).min(self.vw - label_w - 2).max(2);
                    let ly = (y - label_h - 4).max(4);
                    fill_rect_solid(hdc, lx, ly, label_w, label_h, 0x0020_2020);
                    draw_text(
                            hdc,
                            self.font,
                            &label,
                            RECT {
                                left: lx,
                                top: ly,
                                right: lx + label_w,
                                bottom: ly + label_h,
                            },
                            0x00FF_FFFF,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        );
                }
                if matches!(self.phase, Phase::Adjusting) {
                    self.paint_adjust_ui(hdc, x, y, w, h);
                }
                if matches!(self.phase, Phase::Selecting) {
                    self.paint_result_ui(hdc, x, y, w, h);
                }
            }
            if let Some(status) = self.status.clone() {
                self.draw_status(hdc, &status);
            }
            EndPaint(hwnd, &paint);
        }
    }

    fn draw_status(&self, hdc: HDC, text: &str) {
        let (cx, cy) = if let Some((x, y, w, h)) = self.sel_rect {
            (x + w / 2, y + h / 2)
        } else {
            (self.vw / 2, self.vh / 2)
        };
        let max_w = if let Some((_, _, w, _)) = self.sel_rect {
            w.max(220)
        } else {
            self.vw
        };
        let box_w = ((text.chars().count() as f32 * 15.0 + 40.0) * self.scale)
            .round()
            .clamp(140.0, max_w.min(720) as f32) as i32;
        let box_h = (34.0 * self.scale).round() as i32;
        let x = (cx - box_w / 2).clamp(4, (self.vw - box_w - 4).max(4));
        let y = (cy - box_h / 2).clamp(4, (self.vh - box_h - 4).max(4));
        fill_rect_solid(hdc, x, y, box_w, box_h, 0x0020_2020);
        // SAFETY: hdc is valid for the duration of WM_PAINT.
        unsafe {
            draw_frame(hdc, x, y, box_w, box_h, 0x0070_7070);
        }
        // SAFETY: hdc is valid for the duration of WM_PAINT.
        unsafe {
            draw_text(
                hdc,
                self.font,
                text,
                RECT {
                    left: x + 8,
                    top: y,
                    right: x + box_w - 8,
                    bottom: y + box_h,
                },
                0x00FF_FFFF,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
    }

    // -----------------------------------------------------------------
    // Recognition
    // -----------------------------------------------------------------

    fn begin_recognition(&mut self, x: i32, y: i32, w: i32, h: i32) {
        // 16 MP cap is validated before cropping/allocating the selection.
        if (w as i64) * (h as i64) > rustytext_core::ocr::MAX_IMAGE_PIXELS as i64 {
            self.schedule_dismiss(OcrErrorCode::ImageTooLarge.message().to_string(), 2200);
            return;
        }
        let Some((exe, engine)) = super::engine_exe() else {
            self.schedule_dismiss(OcrErrorCode::NotInstalled.message().to_string(), 2200);
            return;
        };
        let mut crop = Vec::with_capacity((w * h) as usize);
        for row in 0..h {
            let start = ((y + row) as usize) * self.vw as usize + x as usize;
            crop.extend_from_slice(&self.bright[start..start + w as usize]);
        }
        // Remember the foreground application under the selection for rules
        // scoped to an app.
        self.source_app = {
            let center = POINT {
                x: self.vx + x + w / 2,
                y: self.vy + y + h / 2,
            };
            unsafe {
                use windows_sys::Win32::UI::WindowsAndMessaging::WindowFromPoint;
                let target = WindowFromPoint(center);
                if target.is_null() {
                    None
                } else {
                    let root = root_window(target);
                    if root.is_null() || crate::platform::window_belongs_to_current_process(root as isize) {
                        None
                    } else {
                        crate::platform::app_id_for_window(root as isize)
                    }
                }
            }
        };
        self.phase = Phase::Recognizing;
        self.status = Some("识别中…".to_string());
        self.dragging = false;
        let hwnd = self.overlay;
        let started = Instant::now();
        unsafe {
            InvalidateRect(hwnd, null(), 0);
        }
        let max_dim = super::engine_max_dimension().min(PRODUCT_MAX_IMAGE_DIM);
        self.job = Some(job::spawn(
            exe,
            engine,
            crop,
            w as u32,
            h as u32,
            max_dim,
            started,
            hwnd as isize,
            WM_OCR_JOB,
        ));
        self.log(&format!("recognize engine={engine:?} size={w}x{h}"));
    }

    fn handle_job_done(&mut self) {
        let Some(job) = self.job.as_mut() else {
            return;
        };
        job.join();
        let outcome = job.take_outcome();
        self.job = None;
        if self.closing || !matches!(self.phase, Phase::Recognizing) {
            return;
        }
        match outcome {
            Some(JobOutcome::Ok { lines, .. }) => {
                if lines.is_empty() {
                    self.log("empty");
                    self.schedule_dismiss("未识别到文字".to_string(), 1200);
                    return;
                }
                self.log(&format!("recognized words={}", lines.iter().map(|l| l.words.len()).sum::<usize>()));
                self.lines = lines;
                self.enter_selecting();
            }
            Some(JobOutcome::Err(code)) => {
                crate::log_event(&format!("ocr failed code={}", code.code()));
                let message = if code == OcrErrorCode::NoOcrLanguage {
                    "未安装 OCR 语言包：请到 系统设置 → 时间和语言 → 语言选项中添加中文（简体）".to_string()
                } else {
                    code.message().to_string()
                };
                self.schedule_dismiss(message, 2600);
            }
            None => {
                self.schedule_dismiss(OcrErrorCode::ProtocolError.message().to_string(), 2200);
            }
        }
    }

    // -----------------------------------------------------------------
    // Result on the overlay
    // -----------------------------------------------------------------

    /// After a successful recognition the frozen overlay and the selection box
    /// stay on screen; recognized words are rendered inside the box and can be
    /// drag-selected. There is no separate text-layer window, so nothing can
    /// linger, intercept clicks or drift out of alignment.
    fn enter_selecting(&mut self) {
        let Some((x, y, w, h)) = self.sel_rect else {
            self.finish();
            return;
        };
        self.layer_x = self.vx + x;
        self.layer_y = self.vy + y;
        self.layer_w = w;
        self.layer_h = h;
        self.status = None;
        self.highlights.clear();
        self.sel_start = None;
        self.sel_end = None;
        self.sel_active = false;
        self.phase = Phase::Selecting;
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        for line in &self.lines {
            for word in &line.words {
                min_x = min_x.min(word.x);
                min_y = min_y.min(word.y);
                max_x = max_x.max(word.right());
                max_y = max_y.max(word.bottom());
            }
        }
        self.log(&format!(
            "selecting box=({x},{y},{w},{h}) words_bbox=({min_x:.0},{min_y:.0},{max_x:.0},{max_y:.0})"
        ));
        unsafe {
            if !self.overlay.is_null() {
                InvalidateRect(self.overlay, null(), 0);
            }
        }
    }

    fn recompute_highlights(&mut self) {
        self.highlights = match (self.sel_start, self.sel_end) {
            (Some(start), Some(end)) => geom::selected_rects(&self.lines, start, end),
            _ => Vec::new(),
        };
    }

    fn deliver_selection(&mut self, start: (usize, usize), end: (usize, usize)) {
        // The toolbar and result popup are WS_EX_TOPMOST. Lower this full-screen
        // overlay to the top of the normal z-order band: it still covers normal
        // app windows (so the selection highlight stays visible), but can never
        // cover the toolbar or the action's output.
        unsafe {
            if !self.overlay.is_null() {
                SetWindowPos(
                    self.overlay,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        let Some(text) = selection_text(&self.lines, start, end) else {
            return;
        };
        let Some(bounds) = geom::selection_bounds(&self.lines, start, end) else {
            return;
        };
        let trigger = {
            let mut point = POINT { x: 0, y: 0 };
            unsafe {
                GetCursorPos(&mut point);
            }
            Point::new(point.x as f64, point.y as f64)
        };
        let left = self.layer_x as f64 + bounds.x as f64;
        let top = self.layer_y as f64 + bounds.y as f64;
        let right = left + bounds.w as f64;
        let bottom = top + bounds.h as f64;
        let delivery = OcrDelivery {
            session_id: self.id,
            text,
            bounds: SelectionBounds {
                left,
                top,
                right,
                bottom,
            },
            trigger_pos: trigger,
            source_app: self.source_app.clone(),
        };
        crate::log_event(&format!(
            "ocr delivery session={} chars={}",
            self.id,
            delivery.text.chars().count()
        ));
        (self.delivery)(delivery);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.font != null_mut() && !self.font.is_null() {
            unsafe {
                DeleteObject(self.font);
            }
            self.font = null_mut();
        }
    }
}

fn client_point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam & 0xFFFF) as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

/// Mouse position in overlay client space. Resolving through the cursor and
/// `ScreenToClient` keeps hit testing aligned with the physical screen pixels
/// even when Windows DPI-virtualizes message coordinates.
fn pointer_point(hwnd: HWND, lparam: LPARAM) -> (i32, i32) {
    cursor_client(hwnd).unwrap_or_else(|| client_point(lparam))
}

fn cursor_client(hwnd: HWND) -> Option<(i32, i32)> {
    unsafe {
        let mut point = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut point) == 0 {
            return None;
        }
        ScreenToClient(hwnd, &mut point);
        Some((point.x, point.y))
    }
}

fn normalized_rect(start: (i32, i32), end: (i32, i32)) -> (i32, i32, i32, i32) {
    let left = start.0.min(end.0);
    let top = start.1.min(end.1);
    let right = start.0.max(end.0);
    let bottom = start.1.max(end.1);
    (left, top, right - left, bottom - top)
}

/// Rectangle from a fixed corner (anchor) to the moving point, enforcing the
/// minimum size and screen bounds.
fn corner_rect(
    anchor: (i32, i32),
    cur: (i32, i32),
    min: i32,
    vw: i32,
    vh: i32,
) -> (i32, i32, i32, i32) {
    let (x, y, mut w, mut h);
    if cur.0 >= anchor.0 {
        x = anchor.0;
        w = (cur.0 - anchor.0).max(min);
    } else {
        w = min;
        x = (anchor.0 - min).max(0);
    }
    if cur.1 >= anchor.1 {
        y = anchor.1;
        h = (cur.1 - anchor.1).max(min);
    } else {
        h = min;
        y = (anchor.1 - min).max(0);
    }
    if x + w > vw {
        w = (vw - x).max(min);
    }
    if y + h > vh {
        h = (vh - y).max(min);
    }
    (x, y, w, h)
}

unsafe fn draw_frame(hdc: HDC, x: i32, y: i32, w: i32, h: i32, color: u32) {
    fill_rect_solid(hdc, x, y, w, 1, color);
    fill_rect_solid(hdc, x, y + h - 1, w, 1, color);
    fill_rect_solid(hdc, x, y, 1, h, color);
    fill_rect_solid(hdc, x + w - 1, y, 1, h, color);
}

fn text_width(text: &str, scale: f32) -> f32 {
    text.chars().count() as f32 * 9.0 * scale
}

unsafe fn draw_text(hdc: HDC, font: HFONT, text: &str, mut rect: RECT, color: u32, format: u32) {
    let old = if font.is_null() {
        null_mut()
    } else {
        SelectObject(hdc, font)
    };
    SetBkMode(hdc, TRANSPARENT as i32);
    SetTextColor(hdc, color);
    let text = wide(text);
    DrawTextW(hdc, text.as_ptr(), -1, &mut rect, format);
    if !old.is_null() {
        SelectObject(hdc, old);
    }
}

unsafe fn root_window(hwnd: HWND) -> HWND {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOT};
    GetAncestor(hwnd, GA_ROOT)
}

// Keep constants referenced so the imports stay honest when features change.
#[allow(dead_code)]
const _: u32 = WM_KEYDOWN;
