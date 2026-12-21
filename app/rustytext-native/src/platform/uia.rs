//! UI Automation selection capture (T09).
//!
//! Uses `IUIAutomation::GetFocusedElement` -> password check ->
//! `IUIAutomationTextPattern::GetSelection` -> first range -> `GetText(-1)` and
//! optional bounding rectangles. COM is initialized per call on the calling
//! thread with `COINIT_APARTMENTTHREADED`, so this must run on a worker thread
//! that is allowed to block (never inside a low-level hook callback).

use std::ffi::c_void;
use std::ptr::null_mut;

use windows::core::{IUnknown, Interface};
use windows::Win32::Foundation::{E_ACCESSDENIED, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationTextRange, UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use super::{Result, SelectionBounds, SelectionError, SelectionErrorKind};

// Bounds validation constants carried over from the reference implementation.
const MIN_VALID_WIDTH: f64 = 1.0;
const MAX_VALID_HEIGHT: f64 = 100.0;
const MAX_VALID_COORDINATE: f64 = 10000.0;

#[derive(Debug, Clone)]
pub(crate) struct UiaSelection {
    pub text: String,
    pub bounds: Option<SelectionBounds>,
}

/// RAII guard for `CoInitializeEx`.
struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn new() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self { initialized: true })
        } else if hr == RPC_E_CHANGED_MODE {
            // COM is already initialized on this thread with another mode;
            // we must not call CoUninitialize in that case.
            Ok(Self { initialized: false })
        } else {
            Err(SelectionError::new(
                SelectionErrorKind::ComInit,
                format!("CoInitializeEx failed (0x{:08X})", hr.0 as u32),
            ))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

fn map_error(context: &'static str, err: windows::core::Error) -> SelectionError {
    let hr = err.code();
    let detail = format!("{context} (0x{:08X})", hr.0 as u32);
    if hr == E_ACCESSDENIED {
        SelectionError::new(SelectionErrorKind::AccessDenied, detail)
    } else {
        SelectionError::new(SelectionErrorKind::ElementUnavailable, detail)
    }
}

/// Reads the current selection through UI Automation.
pub fn capture_selection() -> Result<UiaSelection> {
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.0.is_null() {
        return Err(SelectionError::new(
            SelectionErrorKind::NoFocusedElement,
            "no foreground window",
        ));
    }

    let _com = ComGuard::new()?;

    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None::<&IUnknown>, CLSCTX_ALL) }.map_err(
            |err| {
                SelectionError::new(
                    SelectionErrorKind::ComInit,
                    format!(
                        "CoCreateInstance(CUIAutomation) failed (0x{:08X})",
                        err.code().0 as u32
                    ),
                )
            },
        )?;

    let element = unsafe { automation.GetFocusedElement() }
        .map_err(|err| map_error("GetFocusedElement failed", err))?;

    ensure_not_password(&element)?;

    let text_range = selected_range(&element)?;

    let raw_text = unsafe { text_range.GetText(-1) }
        .map_err(|err| map_error("TextRange::GetText failed", err))?;
    let text = raw_text.to_string();
    if text.is_empty() {
        return Err(SelectionError::new(
            SelectionErrorKind::EmptySelection,
            "selection range contained no text",
        ));
    }

    let bounds = read_bounds(&text_range);

    Ok(UiaSelection { text, bounds })
}

fn ensure_not_password(element: &IUIAutomationElement) -> Result<()> {
    if let Ok(is_password) = unsafe { element.CurrentIsPassword() } {
        if is_password.as_bool() {
            return Err(SelectionError::new(
                SelectionErrorKind::PasswordField,
                "focused element is a password field",
            ));
        }
    }
    Ok(())
}

fn selected_range(element: &IUIAutomationElement) -> Result<IUIAutomationTextRange> {
    let pattern: IUIAutomationTextPattern = unsafe {
        element
            .GetCurrentPattern(UIA_TextPatternId)
            .and_then(|pattern| pattern.cast())
    }
    .map_err(|_| {
        SelectionError::new(
            SelectionErrorKind::NoTextPattern,
            "focused element has no TextPattern",
        )
    })?;

    let ranges = unsafe { pattern.GetSelection() }
        .map_err(|err| map_error("TextPattern::GetSelection failed", err))?;
    let count = unsafe { ranges.Length() }.unwrap_or(0);
    if count <= 0 {
        return Err(SelectionError::new(
            SelectionErrorKind::NoSelection,
            "TextPattern reported no selection ranges",
        ));
    }
    unsafe { ranges.GetElement(0) }.map_err(|err| map_error("TextPattern::GetElement failed", err))
}

/// Reads the last valid bounding rectangle (physical screen pixels) from the
/// range. Bounds are best-effort: failure never invalidates the captured text.
fn read_bounds(range: &IUIAutomationTextRange) -> Option<SelectionBounds> {
    unsafe {
        let array = range.GetBoundingRectangles().ok()?;
        if array.is_null() {
            return None;
        }
        let bounds = read_bounds_array(array);
        let _ = SafeArrayDestroy(array);
        bounds
    }
}

unsafe fn read_bounds_array(array: *mut SAFEARRAY) -> Option<SelectionBounds> {
    let mut data: *mut c_void = null_mut();
    if SafeArrayAccessData(array, &mut data).is_err() || data.is_null() {
        return None;
    }
    let result = {
        let lower = SafeArrayGetLBound(array, 1).unwrap_or(0);
        let upper = SafeArrayGetUBound(array, 1).unwrap_or(-1);
        if upper < lower {
            None
        } else {
            let count = (upper - lower + 1) as usize;
            let values = std::slice::from_raw_parts(data as *const f64, count);
            let rect_count = count / 4;
            let mut found = None;
            for index in (0..rect_count).rev() {
                let left = values[index * 4];
                let top = values[index * 4 + 1];
                let width = values[index * 4 + 2];
                let height = values[index * 4 + 3];
                let finite =
                    left.is_finite() && top.is_finite() && width.is_finite() && height.is_finite();
                if finite
                    && width > MIN_VALID_WIDTH
                    && height > 0.0
                    && height < MAX_VALID_HEIGHT
                    && left >= 0.0
                    && top >= 0.0
                    && left < MAX_VALID_COORDINATE
                    && top < MAX_VALID_COORDINATE
                {
                    found = Some(SelectionBounds {
                        left,
                        top,
                        right: left + width,
                        bottom: top + height,
                    });
                    break;
                }
            }
            found
        }
    };
    let _ = SafeArrayUnaccessData(array);
    result
}
