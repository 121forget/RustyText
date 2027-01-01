//! Screenshot-to-text OCR extension: capture session, helper job, text layer
//! and component package management.

pub mod geom;
pub mod job;
pub mod package;
pub mod rapid_package;
mod rapid_worker;
mod session;

use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

pub use job::Engine;

#[allow(unused_imports)]
pub use package::{
    download_and_install, enable, installed, read_catalog, uninstall, CatalogEntry, Installed,
    ProbeInfo,
};
#[allow(unused_imports)] // ActiveToken/OcrDelivery/DeliveryFn stay exported for upcoming UI wiring
pub use session::{
    cancel_active_and_wait, is_session_active, set_delivery, trigger, ActiveToken, DeliveryFn,
    OcrDelivery,
};

static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
/// Fallback hotkey used when `RegisterHotKey` fails (e.g. F12 is claimed by
/// another global hotkey). Stored in core modifier bits: META=1 CTRL=2 ALT=4 SHIFT=8.
static FALLBACK_VK: AtomicU32 = AtomicU32::new(0);
static FALLBACK_MODS: AtomicU32 = AtomicU32::new(0);
/// Selected OCR engine: 0 = Windows.Media.Ocr, 1 = RapidOCR.
static ENGINE: AtomicU32 = AtomicU32::new(0);

pub fn set_fallback_hotkey(vk: u32, core_modifiers: u32) {
    FALLBACK_MODS.store(core_modifiers, Ordering::SeqCst);
    FALLBACK_VK.store(vk, Ordering::SeqCst);
}

pub fn fallback_hotkey() -> (u32, u32) {
    (
        FALLBACK_VK.load(Ordering::SeqCst),
        FALLBACK_MODS.load(Ordering::SeqCst),
    )
}

pub fn set_tray_hwnd(hwnd: isize) {
    TRAY_HWND.store(hwnd, Ordering::SeqCst);
}

/// Hook-thread safe trigger: wakes the tray loop which starts the session.
pub fn request_trigger() {
    let hwnd = TRAY_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(hwnd as _, crate::WM_OCR_TRIGGER, 0, 0);
        }
    }
}

pub fn refresh_shortcut_registration() {
    crate::post_ocr_reload();
}

/// Called when the extension is disabled, updated or the host exits.
pub fn shutdown() {
    cancel_active_and_wait();
    rapid_worker::stop();
}

/// Cached runtime limit used by the job thread.
pub fn max_dimension() -> u32 {
    package::max_dimension()
}

/// Configures the preferred engine from persisted settings.
pub fn set_engine(name: &str) {
    ENGINE.store(
        if name.eq_ignore_ascii_case("rapidocr") { 1 } else { 0 },
        Ordering::SeqCst,
    );
}

/// Effective engine, falling back to an installed one when the preference is
/// unavailable.
pub fn engine() -> Engine {
    let preferred = if ENGINE.load(Ordering::SeqCst) == 1 {
        Engine::RapidOcr
    } else {
        Engine::Winrt
    };
    let rapid = rapid_package::installed();
    let winrt = package::installed();
    match (preferred, rapid, winrt) {
        (Engine::RapidOcr, Some(info), _) if info.enabled => Engine::RapidOcr,
        (Engine::Winrt, _, Some(info)) if info.enabled => Engine::Winrt,
        (_, Some(info), _) if info.enabled => Engine::RapidOcr,
        (_, _, Some(info)) if info.enabled => Engine::Winrt,
        _ => preferred,
    }
}

/// Executable of the effective engine, or `None` if no component is enabled.
pub fn engine_exe() -> Option<(PathBuf, Engine)> {
    let engine = engine();
    match engine {
        Engine::RapidOcr => rapid_package::exe_path().map(|path| (path, Engine::RapidOcr)),
        Engine::Winrt => package::exe_path().map(|path| (path, Engine::Winrt)),
    }
}

/// Maximum input dimension supported by the effective engine.
pub fn engine_max_dimension() -> u32 {
    match engine() {
        Engine::RapidOcr => rapid_package::max_dimension(),
        Engine::Winrt => package::max_dimension(),
    }
}
