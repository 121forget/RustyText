use std::mem::size_of;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateSolidBrush, DeleteObject, DrawTextW, FillRect, GetStockObject,
    GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor, DEFAULT_GUI_FONT, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HFONT, TRANSPARENT,
};
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_SELECTED, ODT_MENU};
use windows_sys::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, EnumThreadWindows, GetClassNameW, GetCursorPos,
    GetWindowRect, GetWindowThreadProcessId, PostMessageW, SetForegroundWindow, SetMenuInfo,
    SetWindowPos, TrackPopupMenuEx, MENUINFO, MF_DISABLED, MF_OWNERDRAW, MIM_BACKGROUND,
    NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_NULL,
};

use crate::theme::{colorref, DARK_ACCENT, DARK_SURFACE, DARK_TEXT};

#[derive(Clone, Copy)]
pub(super) struct Item {
    pub command: u32,
    pub label: &'static str,
    pub checked: bool,
    separator: bool,
    header: bool,
}

impl Item {
    pub const fn command(command: u32, label: &'static str) -> Self {
        Self {
            command,
            label,
            checked: false,
            separator: false,
            header: false,
        }
    }

    pub const fn separator() -> Self {
        Self {
            command: 0,
            label: "",
            checked: false,
            separator: true,
            header: false,
        }
    }

    /// Non-interactive menu row, used for the version header.
    pub const fn header(label: &'static str) -> Self {
        Self {
            command: 0,
            label,
            checked: false,
            separator: false,
            header: true,
        }
    }
}

thread_local! {
    static FRAMED_MENU: std::cell::Cell<HWND> = const { std::cell::Cell::new(null_mut()) };
    static DRAW_ITEMS: std::cell::RefCell<Vec<DrawItem>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct DrawItem {
    text: Vec<u16>,
    checked: bool,
    separator: bool,
    header: bool,
    font: HFONT,
    width: u32,
    scale: f64,
    dark: bool,
}

fn scaled(value: i32, scale: f64) -> i32 {
    (f64::from(value) * scale).round() as i32
}

unsafe fn menu_font(dpi: u32) -> HFONT {
    let mut metrics: NONCLIENTMETRICSW = std::mem::zeroed();
    metrics.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
    if SystemParametersInfoForDpi(
        SPI_GETNONCLIENTMETRICS,
        metrics.cbSize,
        (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
        0,
        dpi,
    ) == 0
    {
        return null_mut();
    }
    CreateFontIndirectW(&metrics.lfMenuFont)
}

pub(super) fn show(hwnd: HWND, items: &[Item], dark: bool) -> u32 {
    if DRAW_ITEMS.with(|items| !items.borrow().is_empty()) {
        return 0;
    }
    let mut cursor = POINT { x: 0, y: 0 };
    unsafe {
        if GetCursorPos(&mut cursor) == 0 {
            return 0;
        }
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        let scale = crate::platform::monitor_for_point(cursor.x, cursor.y)
            .map_or(1.0, |monitor| monitor.scale);
        let custom_font = menu_font((96.0 * scale).round() as u32);
        let font = if custom_font.is_null() {
            GetStockObject(DEFAULT_GUI_FONT) as HFONT
        } else {
            custom_font
        };
        let background = CreateSolidBrush(colorref(canvas(dark)));
        let info = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: background,
            ..std::mem::zeroed()
        };
        SetMenuInfo(menu, &info);
        let dc = windows_sys::Win32::Graphics::Gdi::GetDC(hwnd);
        let old_font = if dc.is_null() {
            null_mut()
        } else {
            SelectObject(dc, font)
        };
        let draw_items: Vec<_> = items
            .iter()
            .map(|item| {
                let text: Vec<_> = item.label.encode_utf16().collect();
                let mut size = SIZE { cx: 0, cy: 0 };
                if !dc.is_null() && !text.is_empty() {
                    GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut size);
                }
                DrawItem {
                    text,
                    checked: item.checked,
                    separator: item.separator,
                    header: item.header,
                    font,
                    width: (size.cx + scaled(52, scale)) as u32,
                    scale,
                    dark,
                }
            })
            .collect();
        if !dc.is_null() {
            SelectObject(dc, old_font);
            windows_sys::Win32::Graphics::Gdi::ReleaseDC(hwnd, dc);
        }
        DRAW_ITEMS.with(|items| items.replace(draw_items));
        for (index, item) in items.iter().enumerate() {
            let flags = MF_OWNERDRAW | if item.command == 0 { MF_DISABLED } else { 0 };
            AppendMenuW(
                menu,
                flags,
                item.command as usize,
                (index + 1) as *const u16,
            );
        }
        SetForegroundWindow(hwnd);
        FRAMED_MENU.with(|menu| menu.set(null_mut()));
        let selected = TrackPopupMenuEx(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            cursor.x,
            cursor.y,
            hwnd,
            null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        FRAMED_MENU.with(|menu| menu.set(null_mut()));
        DRAW_ITEMS.with(|items| items.borrow_mut().clear());
        DeleteObject(background);
        if !custom_font.is_null() {
            DeleteObject(custom_font);
        }
        selected as u32
    }
}

fn window_has_class(hwnd: HWND, expected: &str) -> bool {
    let mut class = [0u16; 16];
    let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    len > 0
        && class[..len as usize]
            .iter()
            .copied()
            .eq(expected.encode_utf16())
}

unsafe extern "system" fn hide_menu_shadow(hwnd: HWND, data: LPARAM) -> i32 {
    if window_has_class(hwnd, "SysShadow") {
        let menu = &*(data as *const RECT);
        let mut shadow: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut shadow) != 0
            && shadow.left == menu.left
            && shadow.top == menu.top
            && shadow.right >= menu.right
            && shadow.bottom >= menu.bottom
        {
            SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
    }
    1
}

pub(super) fn frame_active_popup(hwnd: HWND) {
    let dark = DRAW_ITEMS.with(|items| items.borrow().first().map(|item| item.dark));
    let Some(dark) = dark else {
        return;
    };
    // Win32 uses the menu window class for the popup created by TrackPopupMenuEx.
    if !window_has_class(hwnd, "#32768") {
        return;
    }
    if FRAMED_MENU.with(|menu| menu.replace(hwnd)) != hwnd {
        crate::theme::apply_window_frame(hwnd, dark);
    }
    // The menu's classic shadow is a separate rectangular window, outside the
    // rounded DWM frame. Suppress only the shadow attached to this popup.
    unsafe {
        let mut bounds: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut bounds) != 0 {
            let thread = GetWindowThreadProcessId(hwnd, null_mut());
            EnumThreadWindows(
                thread,
                Some(hide_menu_shadow),
                (&bounds as *const RECT) as LPARAM,
            );
        }
    }
}

const fn canvas(dark: bool) -> u32 {
    if dark {
        DARK_SURFACE
    } else {
        0xffffff
    }
}

pub(super) fn measure(event: &mut MEASUREITEMSTRUCT) -> bool {
    if event.CtlType != ODT_MENU || event.itemData == 0 {
        return false;
    }
    DRAW_ITEMS.with(|items| {
        let items = items.borrow();
        let Some(item) = items.get(event.itemData - 1) else {
            return false;
        };
        event.itemWidth = item.width;
        event.itemHeight = scaled(if item.separator { 7 } else { 28 }, item.scale) as u32;
        true
    })
}

unsafe fn fill(dc: windows_sys::Win32::Graphics::Gdi::HDC, rect: &RECT, rgb: u32) {
    let brush = CreateSolidBrush(colorref(rgb));
    if !brush.is_null() {
        FillRect(dc, rect, brush);
        DeleteObject(brush);
    }
}

pub(super) fn draw(event: &DRAWITEMSTRUCT) -> bool {
    if event.CtlType != ODT_MENU || event.itemData == 0 {
        return false;
    }
    DRAW_ITEMS.with(|items| {
        let items = items.borrow();
        let Some(item) = items.get(event.itemData - 1) else {
            return false;
        };
        unsafe { draw_row(event, item) };
        true
    })
}

unsafe fn draw_row(event: &DRAWITEMSTRUCT, item: &DrawItem) {
    let row = event.rcItem;
    let dc = event.hDC;
    let pad = |value| scaled(value, item.scale);
    fill(dc, &row, canvas(item.dark));
    if item.separator {
        let y = (row.top + row.bottom) / 2;
        let line = RECT {
            left: row.left + pad(8),
            top: y,
            right: row.right - pad(8),
            bottom: y + pad(1).max(1),
        };
        fill(dc, &line, crate::theme::border(item.dark));
        return;
    }

    if event.itemState & ODS_SELECTED != 0 {
        let inset = RECT {
            left: row.left + pad(4),
            top: row.top,
            right: row.right - pad(4),
            bottom: row.bottom,
        };
        fill(dc, &inset, if item.dark { 0x37383b } else { 0xeceff3 });
    }
    let prior_font = SelectObject(dc, item.font);
    let prior_background = SetBkMode(dc, TRANSPARENT as i32);
    let text_color = if item.header {
        if item.dark {
            DARK_ACCENT
        } else {
            0x6b7280
        }
    } else if item.dark {
        DARK_TEXT
    } else {
        0x171717
    };
    let prior_text = SetTextColor(dc, colorref(text_color));
    let flags = DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
    let mut label = RECT {
        left: row.left + pad(if item.header { 14 } else { 30 }),
        right: row.right - pad(10),
        ..row
    };
    DrawTextW(
        dc,
        item.text.as_ptr(),
        item.text.len() as i32,
        &mut label,
        flags,
    );
    if item.checked {
        let check = [0x2713u16];
        let mut mark = RECT {
            left: row.left + pad(10),
            right: label.left,
            ..row
        };
        DrawTextW(dc, check.as_ptr(), 1, &mut mark, flags);
    }
    SetTextColor(dc, prior_text);
    SetBkMode(dc, prior_background);
    SelectObject(dc, prior_font);
}
