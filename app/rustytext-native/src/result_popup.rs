//! Modeless Win32 result, translation confirmation and follow-up window.
//! The window owns only its draft and presentation; the engine owns sessions.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, OnceLock};

use rustytext_core::ai::{SessionSnapshot, SessionStatus, MAX_FOLLOW_UP_CHARS};
use rustytext_core::constants::{POPUP_CORNER_RADIUS_MAX, POPUP_OPACITY_MAX, POPUP_OPACITY_MIN};
use rustytext_core::gesture::Point;
use rustytext_core::model::{Settings, NATURAL_CASES};
use windows_sys::Win32::Foundation::{
    GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetCapture, GetFocus, GetKeyState, IsWindowEnabled, ReleaseCapture, SetCapture,
    SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::actions::{ActionError, ActionReport, PendingPrompt};
use crate::ai::AiEngine;
use crate::history::HistoryHandle;

const CLASS: &str = "RustyTextAiResult";
const SCROLL_CLASS: &str = "RustyTextResultScroll";
const TARGET_CLASS: &str = "RustyTextResultTargets";
const TITLE: i32 = 100;
const STATUS: i32 = 101;
const BODY: i32 = 102;
const COPY: i32 = 103;
const PIN: i32 = 104;
const CLOSE: i32 = 105;
const QUESTION: i32 = 106;
const FOLLOW_UP: i32 = 107;
const TARGET: i32 = 108;
const TRANSLATE: i32 = 109;
const SCROLL: i32 = 110;
const INSERT: i32 = 111;
const SOURCE: i32 = 112;
const SOURCE_TOGGLE: i32 = 113;
const RERUN: i32 = 114;
const SOURCE_SINGLE: i32 = 115;

const INSET: i32 = 14;
const ICON_BUTTON: i32 = 32;
const HEADER_BUTTON_W: i32 = 30;
const HEADER_BUTTON_H: i32 = 28;
const ICON_SIZE: i32 = 18;
const MK_LBUTTON_MASK: WPARAM = 0x0001;
const SCROLL_AREA: i32 = 16;
const SCROLL_WIDTH: i32 = 12;
const TARGET_ITEM_H: i32 = 30;
const TARGET_PAD: i32 = 5;
const TARGET_ROWS: i32 = NATURAL_CASES.len() as i32 + 1;

#[derive(Clone, Copy, PartialEq, Eq)]
struct PopupPalette {
    frame: u32,
    surface: u32,
    text: u32,
    muted: u32,
    button: u32,
    button_down: u32,
    list_hot: u32,
    disabled_bg: u32,
    icon_muted: u32,
    border: u32,
    accent: u32,
    accent_down: u32,
    accent_text: u32,
    thumb: u32,
    thumb_active: u32,
}

impl PopupPalette {
    fn current() -> Self {
        use crate::theme::{
            colorref, native_is_dark, DARK_ACCENT, DARK_CANVAS, DARK_SURFACE, DARK_TEXT,
        };
        if native_is_dark() {
            Self {
                frame: colorref(DARK_CANVAS),
                surface: colorref(DARK_SURFACE),
                text: colorref(DARK_TEXT),
                muted: colorref(0xb8b8b8),
                button: colorref(0x333333),
                button_down: colorref(0x424242),
                list_hot: colorref(0x424242),
                disabled_bg: colorref(0x282828),
                icon_muted: colorref(0x808080),
                border: colorref(0x454545),
                accent: colorref(DARK_ACCENT),
                accent_down: colorref(0xbdbdbd),
                accent_text: colorref(DARK_CANVAS),
                thumb: colorref(0x494949),
                thumb_active: colorref(0x686868),
            }
        } else {
            Self {
                frame: colorref(0xf3f4f6),
                surface: colorref(0xf8f9fb),
                text: colorref(0x111827),
                muted: colorref(0x4b5563),
                button: colorref(0xe6eaf2),
                button_down: colorref(0xd7dfef),
                list_hot: colorref(0xeef1f8),
                disabled_bg: colorref(0xeceff3),
                icon_muted: colorref(0x6b7280),
                border: colorref(0xc4cbd8),
                accent: colorref(0x1f2544),
                accent_down: colorref(0x303b67),
                accent_text: colorref(0xffffff),
                thumb: colorref(0x8491a8),
                thumb_active: colorref(0x515e75),
            }
        }
    }
}

static BODY_ORIGINAL: OnceLock<isize> = OnceLock::new();
static SOURCE_ORIGINAL: OnceLock<isize> = OnceLock::new();

/// Small vector glyphs used by the result window. They are rasterised to an
/// alpha mask and tinted with the button's foreground colour, so normal,
/// disabled and active states share the same crisp vector shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PopupIcon {
    Pin,
    Close,
    Copy,
    Insert,
    Translate,
    ChatPlus,
    Send,
    Chevron,
    ChevronUp,
    Check,
    Rerun,
}

impl PopupIcon {
    #[cfg(test)]
    const ALL: [PopupIcon; 11] = [
        Self::Pin,
        Self::Close,
        Self::Copy,
        Self::Insert,
        Self::Translate,
        Self::ChatPlus,
        Self::Send,
        Self::Chevron,
        Self::ChevronUp,
        Self::Check,
        Self::Rerun,
    ];

    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Pin => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/popup-pin.svg"
            )),
            Self::Close => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/close.svg"
            )),
            Self::Copy => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/copy.svg"
            )),
            Self::Insert => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/popup-insert.svg"
            )),
            Self::Translate => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/act-translate.svg"
            )),
            Self::ChatPlus => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/popup-chat-plus.svg"
            )),
            Self::Send => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/popup-send.svg"
            )),
            Self::Chevron => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/popup-chevron.svg"
            )),
            Self::ChevronUp => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/popup-chevron-up.svg"
            )),
            Self::Check => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/check.svg"
            )),
            Self::Rerun => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/popup-rerun.svg"
            )),
        }
    }
}

struct IconMask {
    side: i32,
    alpha: Vec<u8>,
}

type IconCache = Mutex<HashMap<(PopupIcon, i32), Arc<IconMask>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Revision {
    generation: u64,
    status: SessionStatus,
    attempt: u32,
    chunks: u64,
}

/// Re-executes the original rule with the edited source text. Returns the
/// action report so the popup can update itself in place, or a displayable
/// error message.
pub type RerunHook = Arc<dyn Fn(&str) -> Result<ActionReport, String> + Send + Sync>;

pub enum ResultRequest {
    Session {
        id: u64,
        source: String,
    },
    PendingPrompt(Arc<PendingPrompt>),
    /// Plain text result from a built-in text action, shown in the same window.
    Text {
        text: String,
        source: String,
    },
}

struct WindowState {
    engine: Arc<AiEngine>,
    history: Option<Arc<HistoryHandle>>,
    rerun: Option<RerunHook>,
    session_id: Cell<Option<u64>>,
    pending: RefCell<Option<Arc<PendingPrompt>>>,
    /// Most recently clicked destination for inserting the result. Starts with
    /// the selection's source window and follows input windows clicked while
    /// this popup is open.
    insert_target_window: Cell<Option<isize>>,
    /// Delivery policy guard: false disables the insert (paste back) path so
    /// read-only sources (OCR) cannot write into the origin window.
    write_back: Cell<bool>,
    /// True for a built-in text result (no AI session or follow-up composer).
    plain: Cell<bool>,
    /// True for a translation popup, where the target language stays switchable
    /// from the title bar even after a result is shown.
    translation: Cell<bool>,
    /// True once the first translation has been sent; distinguishes the initial
    /// footer picker from the compact header switcher.
    translation_started: Cell<bool>,
    /// Draft kept for re-translating with a different target language.
    translation_draft: RefCell<Option<Arc<PendingPrompt>>>,
    target: Cell<usize>,
    target_list: Cell<HWND>,
    pinned: Cell<bool>,
    composing: Cell<bool>,
    can_follow: Cell<bool>,
    submitting: Cell<bool>,
    /// Authoritative value of the editable source region.
    source_text: RefCell<String>,
    source_expanded: Cell<bool>,
    /// Whether the user has edited the output; blocks streaming overwrite.
    output_dirty: Cell<bool>,
    /// Guards `EN_CHANGE` notifications caused by programmatic `set_text`.
    syncing: Cell<bool>,
    revision: RefCell<Option<Revision>>,
    copy_text: RefCell<String>,
    transcript: RefCell<String>,
    current_question: RefCell<String>,
    tooltip: HWND,
    palette: PopupPalette,
    panel: HBRUSH,
    field: HBRUSH,
    ui_font: HFONT,
    body_font: HFONT,
    x: i32,
    y: i32,
    width: i32,
    expanded_height: i32,
    /// Height of the collapsed single-line source EDIT, vertically centered in the source row.
    source_single_h: i32,
    /// Corner radius (ellipse diameter) shared by all editable text fields.
    field_radius: i32,
    scale: f64,
}

impl WindowState {
    fn px(&self, value: i32) -> i32 {
        scaled(self.scale, value)
    }

    fn window_height(&self) -> i32 {
        if self.source_expanded.get() {
            self.expanded_height
        } else {
            self.px(274)
        }
    }

    /// Initial footer picker: shown only before the first translation is sent.
    fn choosing_translation(&self) -> bool {
        self.translation.get()
            && !self.plain.get()
            && !self.translation_started.get()
            && self
                .pending
                .borrow()
                .as_ref()
                .is_some_and(|draft| !draft.is_question())
    }

    /// Footer switcher: stays available on the translation result page.
    fn footer_target(&self) -> bool {
        self.translation.get() && !self.plain.get() && self.translation_started.get()
    }

    fn footer_top(&self) -> i32 {
        self.window_height() - self.px(46)
    }

    fn layout(&self, hwnd: HWND) {
        let pad = self.px(INSET);
        let right = self.width - pad;
        let footer = self.footer_top();
        let button_h = self.px(ICON_BUTTON);
        let choosing_translation = self.choosing_translation();
        let footer_target = self.footer_target();
        let composing = self.composing.get();
        let plain = self.plain.get();
        let header_w = self.px(HEADER_BUTTON_W);
        let header_h = self.px(HEADER_BUTTON_H);
        let gap = self.px(8);
        let place = |id, show, x, y, width: i32, height: i32| unsafe {
            let child = GetDlgItem(hwnd, id);
            MoveWindow(child, x, y, width.max(1), height.max(1), 1);
            ShowWindow(child, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        };
        place(PIN, true, pad, self.px(10), header_w, header_h);
        let has_rerun = self.rerun.is_some();
        let rerun_left = right - header_w - gap - header_w;
        place(
            RERUN,
            has_rerun,
            rerun_left,
            self.px(10),
            header_w,
            header_h,
        );
        place(
            CLOSE,
            true,
            right - header_w,
            self.px(10),
            header_w,
            header_h,
        );
        let title_left = pad + header_w + gap;
        let title_right = if has_rerun {
            rerun_left - gap
        } else {
            right - header_w - gap
        };
        place(
            TITLE,
            true,
            title_left,
            self.px(15),
            (title_right - title_left).max(1),
            self.px(22),
        );
        place(STATUS, true, pad, self.px(47), right - pad, self.px(23));
        self.layout_source(hwnd);
        let source_h = if self.source_expanded.get() {
            self.px(150)
        } else {
            self.px(30)
        };
        let body_top = self.px(73) + source_h + self.px(8);
        let body_bottom = footer - self.px(10);
        let body_h = (body_bottom - body_top).max(1);
        // Both editable boxes share the same left/right bounds: right of the
        // accent bar, left of the scrollbar column.
        let (body_left, body_right) = self.field_bounds();
        let body_w = body_right - body_left;
        place(BODY, true, body_left, body_top, body_w, body_h);
        unsafe {
            apply_field_region(GetDlgItem(hwnd, BODY), body_w, body_h, self.field_radius);
        }
        place(
            SCROLL,
            true,
            right - self.px(SCROLL_WIDTH),
            body_top,
            self.px(SCROLL_WIDTH),
            body_h,
        );
        place(COPY, !choosing_translation, pad, footer, button_h, button_h);
        place(
            INSERT,
            !choosing_translation,
            pad + button_h + gap,
            footer,
            button_h,
            button_h,
        );
        // The target field expands into an owner-drawn popup list and remains
        // in the footer on the result page so the language stays switchable.
        let target_w = if choosing_translation {
            right - button_h - gap - pad
        } else {
            self.px(140)
        };
        let target_left = right - button_h - gap - target_w;
        let question_left = pad + 2 * (button_h + gap);
        let question_right = if footer_target {
            target_left - gap
        } else {
            right - button_h - gap
        };
        let question_w = question_right - question_left;
        place(
            QUESTION,
            !choosing_translation && !plain && composing,
            question_left,
            footer,
            question_w,
            button_h,
        );
        place(
            FOLLOW_UP,
            !choosing_translation && !plain,
            right - button_h,
            footer,
            button_h,
            button_h,
        );
        place(
            TARGET,
            self.translation.get() && !plain,
            if choosing_translation {
                pad
            } else {
                target_left
            },
            footer,
            target_w,
            button_h,
        );
        unsafe {
            set_tooltip_text(
                self,
                GetDlgItem(hwnd, TARGET),
                if footer_target {
                    "切换目标语言"
                } else {
                    "请选择目标语言"
                },
            );
        }
        place(
            TRANSLATE,
            choosing_translation,
            right - button_h,
            footer,
            button_h,
            button_h,
        );
        unsafe {
            apply_field_region(
                GetDlgItem(hwnd, QUESTION),
                question_w,
                button_h,
                self.field_radius,
            );
        }
        invalidate_scroll(hwnd);
    }

    /// Shared horizontal bounds of the editable source and output boxes.
    fn field_bounds(&self) -> (i32, i32) {
        let pad = self.px(INSET);
        (pad + self.px(10), self.width - pad - self.px(SCROLL_AREA))
    }

    fn source_height(&self) -> i32 {
        if self.source_expanded.get() {
            self.px(150)
        } else {
            self.px(30)
        }
    }

    fn active_source(&self, hwnd: HWND) -> HWND {
        unsafe {
            GetDlgItem(
                hwnd,
                if self.source_expanded.get() {
                    SOURCE
                } else {
                    SOURCE_SINGLE
                },
            )
        }
    }

    fn source_needs_toggle(&self, hwnd: HWND, text: &str, available_w: i32) -> bool {
        if text.contains('\n') || text.contains('\r') {
            return true;
        }
        unsafe {
            let edit = GetDlgItem(hwnd, SOURCE_SINGLE);
            let dc = GetDC(edit);
            if dc.is_null() {
                return true;
            }
            let font = SendMessageW(edit, WM_GETFONT, 0, 0) as HFONT;
            let previous = if font.is_null() {
                null_mut()
            } else {
                SelectObject(dc, font as HGDIOBJ)
            };
            let units = wide(text);
            let mut extent = SIZE::default();
            let overflow = GetTextExtentPoint32W(
                dc,
                units.as_ptr(),
                units.len().saturating_sub(1) as i32,
                &mut extent,
            ) != 0
                && extent.cx > available_w;
            if !previous.is_null() {
                SelectObject(dc, previous);
            }
            ReleaseDC(edit, dc);
            overflow
        }
    }

    fn layout_source(&self, hwnd: HWND) {
        let right = self.width - self.px(INSET);
        let source_top = self.px(73);
        let source_h = self.source_height();
        let toggle_w = self.px(SCROLL_WIDTH);
        let (left, source_right) = self.field_bounds();
        let candidate_w = (source_right - left).max(1);
        let text = unsafe { read_text(self.active_source(hwnd)) };
        let show_toggle =
            self.source_expanded.get() || self.source_needs_toggle(hwnd, &text, candidate_w);
        unsafe {
            let width = candidate_w;
            let single_h = self.source_single_h.min(source_h);
            let single_top = source_top + (source_h - single_h) / 2;
            let single = GetDlgItem(hwnd, SOURCE_SINGLE);
            MoveWindow(single, left, single_top, width, single_h, 1);
            apply_field_region(single, width, single_h, self.field_radius);
            let multi = GetDlgItem(hwnd, SOURCE);
            MoveWindow(multi, left, source_top, width, source_h, 1);
            apply_field_region(multi, width, source_h, self.field_radius);
            let active = self.active_source(hwnd);
            ShowWindow(active, SW_SHOWNOACTIVATE);
            ShowWindow(
                if self.source_expanded.get() {
                    GetDlgItem(hwnd, SOURCE_SINGLE)
                } else {
                    GetDlgItem(hwnd, SOURCE)
                },
                SW_HIDE,
            );
            let toggle_h = self.px(24).min(source_h);
            let toggle = GetDlgItem(hwnd, SOURCE_TOGGLE);
            MoveWindow(
                toggle,
                right - self.px(SCROLL_WIDTH),
                source_top + (source_h - toggle_h) / 2,
                toggle_w,
                toggle_h,
                1,
            );
            ShowWindow(
                toggle,
                if show_toggle {
                    SW_SHOWNOACTIVATE
                } else {
                    SW_HIDE
                },
            );
            let caption = if self.source_expanded.get() {
                "收起原文"
            } else {
                "展开全部原文"
            };
            set_tooltip_text(self, toggle, caption);
            InvalidateRect(hwnd, null(), 0);
        }
    }

    fn toggle_source_expanded(&self, hwnd: HWND) {
        let next = !self.source_expanded.get();
        let from = self.active_source(hwnd);
        // ES_MULTILINE cannot be toggled safely after creation, so the two
        // source EDITs swap visibility while keeping text and caret in sync.
        let text = unsafe { read_text(from) };
        let mut start = 0u32;
        let mut end = 0u32;
        unsafe {
            SendMessageW(
                from,
                EM_GETSEL,
                &mut start as *mut u32 as WPARAM,
                &mut end as *mut u32 as LPARAM,
            );
        }
        self.source_expanded.set(next);
        self.source_text.replace(text.clone());
        unsafe {
            MoveWindow(hwnd, self.x, self.y, self.width, self.window_height(), 1);
            self.layout(hwnd);
            let to = self.active_source(hwnd);
            set_text_synced(to, &text, self);
            SendMessageW(to, EM_SETSEL, start as WPARAM, end as LPARAM);
            SendMessageW(to, EM_SCROLLCARET, 0, 0);
            if GetFocus() == from {
                SetFocus(to);
            }
            InvalidateRect(hwnd, null(), 0);
        }
    }

    fn sync(&self, hwnd: HWND) {
        let Some(id) = self.session_id.get() else {
            return;
        };
        if let Some(snapshot) = self.engine.snapshot(id) {
            self.render(hwnd, &snapshot);
        } else {
            self.can_follow.set(false);
            unsafe {
                set_text(GetDlgItem(hwnd, STATUS), "结果已不可用，请重新运行此动作。");
            }
            self.controls(hwnd);
        }
    }

    fn render(&self, hwnd: HWND, snapshot: &SessionSnapshot) {
        let revision = Revision {
            generation: snapshot.generation,
            status: snapshot.status,
            attempt: snapshot.attempt,
            chunks: snapshot.chunks,
        };
        if self.revision.borrow().as_ref() == Some(&revision) {
            return;
        }
        let (status, result, copyable) = display(snapshot);
        let mut rendered = self.transcript.borrow().clone();
        let question = self.current_question.borrow();
        if !question.is_empty() {
            if !rendered.is_empty() {
                rendered.push_str("\n\n");
            }
            rendered.push_str(&question);
            if !result.is_empty() {
                rendered.push_str("\n\nAI：");
            }
        }
        rendered.push_str(result);
        let previous = *self.revision.borrow();
        let new_turn = previous
            .as_ref()
            .is_some_and(|prev| prev.generation != revision.generation);
        let overwrite = new_turn || !self.output_dirty.get();
        unsafe {
            let body = GetDlgItem(hwnd, BODY);
            set_text(GetDlgItem(hwnd, STATUS), status);
            if overwrite {
                let mut start = 0u32;
                let mut end = 0u32;
                SendMessageW(
                    body,
                    EM_GETSEL,
                    &mut start as *mut u32 as WPARAM,
                    &mut end as *mut u32 as LPARAM,
                );
                let line = SendMessageW(body, EM_GETFIRSTVISIBLELINE, 0, 0) as i32;
                let (before_first, before_lines, before_visible) = text_view_metrics(body);
                let at_bottom = before_first + before_visible >= before_lines;
                set_text_synced(body, &rendered, self);
                if !question.is_empty() && (new_turn || (at_bottom && start == end)) {
                    SendMessageW(body, WM_VSCROLL, SB_BOTTOM as WPARAM, 0);
                    let (after_first, after_lines, after_visible) = text_view_metrics(body);
                    if after_first + after_visible < after_lines {
                        SendMessageW(body, EM_LINESCROLL, 0, after_lines as LPARAM);
                    }
                } else if previous.is_some() {
                    SendMessageW(body, EM_SETSEL, start as WPARAM, end as LPARAM);
                    let current = SendMessageW(body, EM_GETFIRSTVISIBLELINE, 0, 0) as i32;
                    SendMessageW(body, EM_LINESCROLL, 0, (line - current) as LPARAM);
                }
                *self.copy_text.borrow_mut() = if copyable {
                    result.to_owned()
                } else {
                    String::new()
                };
                self.output_dirty.set(false);
                EnableWindow(GetDlgItem(hwnd, COPY), i32::from(copyable));
                EnableWindow(GetDlgItem(hwnd, INSERT), i32::from(copyable));
            } else {
                let has_output = !read_text(body).is_empty();
                EnableWindow(GetDlgItem(hwnd, COPY), i32::from(has_output));
                EnableWindow(GetDlgItem(hwnd, INSERT), i32::from(has_output));
            }
            invalidate_scroll(hwnd);
            let can_follow = (snapshot.status == SessionStatus::Completed && copyable)
                || (snapshot.status != SessionStatus::Streaming && !question.is_empty());
            self.can_follow.set(can_follow);
            self.controls(hwnd);
        }
        *self.revision.borrow_mut() = Some(revision);
    }

    fn rerun_now(&self, hwnd: HWND) {
        let Some(hook) = self.rerun.as_ref() else {
            return;
        };
        let source = unsafe { read_text(self.active_source(hwnd)) };
        if source.trim().is_empty() {
            unsafe { set_text(GetDlgItem(hwnd, STATUS), "原文为空，无法重新运行") };
            return;
        }
        *self.source_text.borrow_mut() = source.clone();
        match hook(&source) {
            Ok(report) => {
                self.apply_report(hwnd, report);
            }
            Err(message) => unsafe { set_text(GetDlgItem(hwnd, STATUS), &message) },
        }
    }

    fn apply_report(&self, hwnd: HWND, report: ActionReport) {
        let ActionReport {
            pending_prompt,
            ai_session_id,
            popup_text,
            replace_text,
            ..
        } = report;
        *self.revision.borrow_mut() = None;
        self.output_dirty.set(false);
        self.transcript.borrow_mut().clear();
        self.current_question.borrow_mut().clear();
        let plain_text = popup_text.or(replace_text);
        let asking = pending_prompt
            .as_ref()
            .is_some_and(|draft| draft.is_question());
        let draft = pending_prompt.map(Arc::<PendingPrompt>::from);
        let translation = draft
            .as_ref()
            .is_some_and(|draft| draft.chooses_translation_target());
        self.translation.set(translation);
        self.translation_started.set(false);
        *self.translation_draft.borrow_mut() = if translation { draft.clone() } else { None };
        *self.pending.borrow_mut() = draft;
        self.session_id.set(ai_session_id);
        self.plain.set(plain_text.is_some());
        self.composing.set(asking);
        self.can_follow.set(false);
        unsafe {
            set_text_synced(GetDlgItem(hwnd, QUESTION), "", self);
            if let Some(text) = plain_text {
                set_text(GetDlgItem(hwnd, STATUS), "已完成");
                set_text_synced(GetDlgItem(hwnd, BODY), &text, self);
                *self.copy_text.borrow_mut() = text;
            } else {
                set_text(GetDlgItem(hwnd, STATUS), "正在请求 AI 服务…");
                set_text_synced(GetDlgItem(hwnd, BODY), "", self);
                self.copy_text.borrow_mut().clear();
            }
        }
        self.layout(hwnd);
        self.controls(hwnd);
        if ai_session_id.is_some() {
            self.sync(hwnd);
        }
    }

    fn controls(&self, hwnd: HWND) {
        unsafe {
            let entry = GetDlgItem(hwnd, QUESTION);
            let follow = GetDlgItem(hwnd, FOLLOW_UP);
            let has_question = !read_text(entry).trim().is_empty();
            EnableWindow(
                follow,
                i32::from(
                    !self.plain.get()
                        && self.can_follow.get()
                        && (!self.composing.get() || has_question),
                ),
            );
            InvalidateRect(follow, null(), 0);
            let translate = GetDlgItem(hwnd, TRANSLATE);
            EnableWindow(
                translate,
                i32::from(language_at(self.target.get() as LRESULT).is_some()),
            );
            InvalidateRect(translate, null(), 0);
            InvalidateRect(GetDlgItem(hwnd, TARGET), null(), 0);
        }
    }

    fn choose_target(&self, hwnd: HWND, index: usize) -> bool {
        if index >= TARGET_ROWS as usize {
            return false;
        }
        let changed = self.target.replace(index) != index;
        let label = target_label(index as i32);
        unsafe {
            set_button_caption(self, hwnd, TARGET, label);
        }
        if changed {
            self.controls(hwnd);
        } else {
            unsafe {
                InvalidateRect(GetDlgItem(hwnd, TARGET), null(), 0);
            }
        }
        changed
    }

    fn open_target_list(&self, hwnd: HWND) {
        if !self.target_list.get().is_null() {
            return;
        }
        let target = unsafe { GetDlgItem(hwnd, TARGET) };
        let mut rect = RECT::default();
        unsafe {
            if GetWindowRect(target, &mut rect) == 0 {
                return;
            }
        }
        // The compact header button is narrower than the language labels, so
        // give the popup list a comfortable minimum width anchored at its left.
        let width = (rect.right - rect.left).max(self.px(140));
        let row_h = self.px(TARGET_ITEM_H);
        let pad = self.px(TARGET_PAD);
        let height = row_h * TARGET_ROWS + pad * 2;
        let center = POINT {
            x: (rect.left + rect.right) / 2,
            y: (rect.top + rect.bottom) / 2,
        };
        let work = work_area(center);
        let gap = self.px(4);
        let mut y = rect.bottom + gap;
        if y + height > work.bottom {
            y = rect.top - height - gap;
        }
        let y = y.clamp(work.top, (work.bottom - height).max(work.top));
        let x = rect
            .left
            .clamp(work.left, (work.right - width).max(work.left));
        let instance = unsafe { GetModuleHandleW(null()) };
        let list_state = TargetListState {
            owner: hwnd,
            hover: self.target.get() as i32,
        };
        let list = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                wide(TARGET_CLASS).as_ptr(),
                wide("").as_ptr(),
                WS_POPUP,
                x,
                y,
                width,
                height,
                hwnd,
                null_mut(),
                instance,
                (&list_state as *const TargetListState).cast(),
            )
        };
        if list.is_null() {
            return;
        }
        let radius = self.px(10);
        unsafe {
            let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius * 2, radius * 2);
            if !region.is_null() && SetWindowRgn(list, region, 0) == 0 {
                DeleteObject(region);
            }
            self.target_list.set(list);
            SetWindowPos(
                list,
                HWND_TOPMOST,
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            SetFocus(target);
        }
    }

    fn dismiss_target_list(&self) -> bool {
        let list = self.target_list.replace(null_mut());
        if !list.is_null() && unsafe { IsWindow(list) } != 0 {
            unsafe {
                destroy_target_list(list);
            }
            true
        } else {
            false
        }
    }

    fn start_translation(&self, hwnd: HWND) {
        let selected = self.target.get() as LRESULT;
        let Some((code, _)) = language_at(selected) else {
            return;
        };
        let Some(draft) = self
            .translation_draft
            .borrow()
            .clone()
            .or_else(|| self.pending.borrow().clone())
        else {
            return;
        };
        let draft = draft.with_selection(&self.source_text.borrow());
        // Detach the previous session so stale streaming notifications cannot
        // overwrite the newly requested translation.
        self.session_id.set(None);
        self.revision.borrow_mut().take();
        self.output_dirty.set(false);
        self.transcript.borrow_mut().clear();
        self.current_question.borrow_mut().clear();
        self.can_follow.set(false);
        self.composing.set(false);
        match draft.send_translation(code, &self.engine, self.history.as_ref()) {
            Ok(id) => {
                self.session_id.set(Some(id));
                self.translation_started.set(true);
                unsafe {
                    set_text_synced(GetDlgItem(hwnd, BODY), "", self);
                    set_text(GetDlgItem(hwnd, STATUS), "正在请求 AI 服务…");
                }
                self.layout(hwnd);
                self.controls(hwnd);
                unsafe { SetFocus(GetDlgItem(hwnd, BODY)) };
            }
            Err(error) => {
                self.controls(hwnd);
                unsafe { set_text(GetDlgItem(hwnd, STATUS), error.message) };
            }
        }
    }

    fn follow_up(&self, hwnd: HWND) {
        if self.plain.get() || !self.can_follow.get() {
            return;
        }
        let entry = unsafe { GetDlgItem(hwnd, QUESTION) };
        if !self.composing.get() {
            self.composing.set(true);
            unsafe { set_button_caption(self, hwnd, FOLLOW_UP, "发送") };
            self.layout(hwnd);
            self.controls(hwnd);
            unsafe { SetFocus(entry) };
            return;
        }
        let question = unsafe { read_text(entry) };
        let question = question.trim();
        if question.is_empty() {
            return;
        }
        let id = self.session_id.get();
        let previous = id.and_then(|id| self.engine.snapshot(id));
        let result = if let Some(id) = id {
            self.engine
                .follow_up(id, question)
                .map(|()| id)
                .map_err(ActionError::from_ai_start)
        } else if let Some(draft) = self.pending.borrow().as_ref() {
            let source = self.source_text.borrow().clone();
            draft.with_selection(&source).send_question(
                question,
                &self.engine,
                self.history.as_ref(),
            )
        } else {
            return;
        };
        match result {
            Ok(id) => {
                self.session_id.set(Some(id));
                self.pending.borrow_mut().take();
                self.can_follow.set(false);
                if let Some(_snapshot) = previous.filter(|s| {
                    s.status == SessionStatus::Completed && !s.content.trim().is_empty()
                }) {
                    // Keep a readable local transcript bounded separately from the API context.
                    let mut history = self.transcript.borrow_mut();
                    if !history.is_empty() {
                        history.push_str("\n\n");
                    }
                    let question = self.current_question.borrow();
                    if !question.is_empty() {
                        history.push_str(&question);
                        history.push_str("\n\nAI：");
                    }
                    // Use the current (possibly user-edited) output text.
                    history.push_str(&unsafe { read_text(GetDlgItem(hwnd, BODY)) });
                    if history.chars().count() > 160_000 {
                        let suffix = history
                            .char_indices()
                            .rev()
                            .nth(120_000)
                            .map_or(0, |(offset, _)| offset);
                        history.drain(..suffix);
                    }
                }
                *self.current_question.borrow_mut() = format!("你：{question}");
                unsafe {
                    set_text(entry, "");
                    set_text(GetDlgItem(hwnd, STATUS), "正在请求 AI 服务…");
                }
                self.controls(hwnd);
            }
            Err(error) => unsafe { set_text(GetDlgItem(hwnd, STATUS), error.message) },
        }
    }

    fn collapse_composer(&self, hwnd: HWND) {
        self.composing.set(false);
        unsafe { set_button_caption(self, hwnd, FOLLOW_UP, "继续提问") };
        self.layout(hwnd);
        self.controls(hwnd);
    }

    fn remember_insert_target(&self, popup: HWND, clicked: HWND) {
        if clicked.is_null() || unsafe { IsWindow(clicked) } == 0 {
            return;
        }
        let root = unsafe { GetAncestor(clicked, GA_ROOT) };
        let root_owner = unsafe { GetAncestor(clicked, GA_ROOTOWNER) };
        if root_owner == popup {
            return;
        }
        let target = if root.is_null() { clicked } else { root };
        let current = self.insert_target_window.get();
        let next = target_window_after_click(current, popup, target);
        if next != current && next.is_some_and(|target| unsafe { IsWindow(target as HWND) } == 0) {
            return;
        }
        self.insert_target_window.set(next);
    }

    /// Pastes the result into the most recently activated input window through
    /// the clipboard. The result stays on the clipboard so a delayed paste
    /// cannot read restored contents.
    fn insert_result(&self, hwnd: HWND) {
        if !self.write_back.get() {
            unsafe { set_text(GetDlgItem(hwnd, STATUS), "当前结果为只读，不支持插入") };
            return;
        }
        let text = self.copy_text.borrow().clone();
        if text.is_empty() {
            return;
        }
        let Some(target) = self
            .insert_target_window
            .get()
            .filter(|window| *window != 0)
        else {
            unsafe { set_text(GetDlgItem(hwnd, STATUS), "插入失败：未找到目标窗口") };
            return;
        };
        if crate::platform::clipboard::set_clipboard_text(&text).is_err() {
            unsafe { set_text(GetDlgItem(hwnd, STATUS), "插入失败，请重试") };
            return;
        }
        self.dismiss_target_list();
        unsafe {
            ShowWindow(hwnd, SW_HIDE);
        }
        if !crate::platform::focus_window(target) {
            unsafe {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                SetForegroundWindow(hwnd);
                set_text(GetDlgItem(hwnd, STATUS), "插入失败：无法切回目标窗口");
            }
            return;
        }
        if crate::platform::clipboard::send_paste_keys().is_err() {
            unsafe {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                SetForegroundWindow(hwnd);
                set_text(GetDlgItem(hwnd, STATUS), "插入失败，请重试");
            }
        }
    }
}

fn target_window_after_click(current: Option<isize>, popup: HWND, clicked: HWND) -> Option<isize> {
    if clicked.is_null() || clicked == popup {
        current
    } else {
        Some(clicked as isize)
    }
}

impl Drop for WindowState {
    fn drop(&mut self) {
        self.dismiss_target_list();
        if !self.tooltip.is_null() && unsafe { IsWindow(self.tooltip) } != 0 {
            unsafe {
                let _ = DestroyWindow(self.tooltip);
            }
        }
        for object in [self.panel, self.field, self.ui_font, self.body_font] {
            if !object.is_null() {
                unsafe { DeleteObject(object) };
            }
        }
    }
}

pub struct ResultPopup {
    hwnd: HWND,
    data: Box<WindowState>,
}

impl ResultPopup {
    pub fn open(
        request: ResultRequest,
        title: &str,
        anchor: Point,
        settings: &Settings,
        engine: Arc<AiEngine>,
        history: Option<Arc<HistoryHandle>>,
        source_window: Option<isize>,
        rerun: Option<RerunHook>,
        write_back: bool,
    ) -> Result<Self, String> {
        let source_window = source_window.or_else(crate::platform::foreground_window);
        let instance = register_class()?;
        register_scroll_class()?;
        register_target_class()?;
        let screen = POINT {
            x: anchor.x.round() as i32,
            y: anchor.y.round() as i32,
        };
        let scale = crate::platform::monitor_for_point(screen.x, screen.y).map_or(1.0, |m| m.scale);
        let px = |value| scaled(scale, value);
        let mut work = work_area(screen);
        work.left += px(8);
        work.top += px(8);
        work.right -= px(8);
        work.bottom -= px(8);
        let width = px(500).min((work.right - work.left).max(1));
        let height = px(274).min((work.bottom - work.top).max(1));
        let x = screen
            .x
            .clamp(work.left, (work.right - width).max(work.left));
        let y = if screen.y + px(14) + height <= work.bottom {
            screen.y + px(14)
        } else {
            screen.y - height - px(14)
        }
        .clamp(work.top, (work.bottom - height).max(work.top));
        let source = match &request {
            ResultRequest::Session { source, .. } | ResultRequest::Text { source, .. } => {
                source.clone()
            }
            ResultRequest::PendingPrompt(draft) => draft.source().to_owned(),
        };
        let (session_id, pending, plain_text) = match request {
            ResultRequest::Session { id, .. } => (Some(id), None, None),
            ResultRequest::PendingPrompt(draft) => (None, Some(draft), None),
            ResultRequest::Text { text, .. } => (None, None, Some(text)),
        };
        let plain = plain_text.is_some();
        let asking = !plain && pending.as_ref().is_some_and(|draft| draft.is_question());
        let translation = title == "翻译"
            || pending
                .as_ref()
                .is_some_and(|draft| draft.chooses_translation_target());
        let translation_draft = if translation { pending.clone() } else { None };
        let palette = PopupPalette::current();
        let ui_font = make_font(px(13));
        let body_font = make_font(px(settings.popup_font_size.clamp(12, 18) as i32));
        let source_single_h = (font_line_height(ui_font) + px(4)).clamp(px(18), px(30));
        let field_radius = px(settings
            .effective_popup_corner_radius()
            .clamp(0, POPUP_CORNER_RADIUS_MAX) as i32);
        let data = Box::new(WindowState {
            palette,
            engine,
            history,
            rerun,
            session_id: Cell::new(session_id),
            pending: RefCell::new(pending),
            insert_target_window: Cell::new(source_window),
            write_back: Cell::new(write_back),
            plain: Cell::new(plain),
            translation: Cell::new(translation),
            translation_started: Cell::new(false),
            translation_draft: RefCell::new(translation_draft),
            target: Cell::new(0),
            target_list: Cell::new(null_mut()),
            pinned: Cell::new(false),
            composing: Cell::new(asking),
            can_follow: Cell::new(asking),
            submitting: Cell::new(false),
            source_text: RefCell::new(source),
            source_expanded: Cell::new(false),
            output_dirty: Cell::new(false),
            syncing: Cell::new(false),
            revision: RefCell::new(None),
            copy_text: RefCell::new(String::new()),
            transcript: RefCell::new(String::new()),
            current_question: RefCell::new(String::new()),
            tooltip: null_mut(),
            panel: unsafe { CreateSolidBrush(palette.frame) },
            field: unsafe { CreateSolidBrush(palette.surface) },
            ui_font,
            body_font,
            x,
            y,
            width,
            expanded_height: (work.bottom - y).min(px(400)).max(px(274)),
            source_single_h,
            field_radius,
            scale,
        });
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_CONTROLPARENT,
                wide(CLASS).as_ptr(),
                wide(&format!("{title} · RustyText")).as_ptr(),
                WS_POPUP | WS_CLIPCHILDREN,
                x,
                y,
                width,
                height,
                null_mut(),
                null_mut(),
                instance,
                (&*data as *const WindowState).cast(),
            )
        };
        if hwnd.is_null() {
            return Err(window_error("CreateWindowExW"));
        }
        let mut popup = Self { hwnd, data };
        let create = |id, class: &str, label: &str, style, edge| unsafe {
            CreateWindowExW(
                edge,
                wide(class).as_ptr(),
                wide(label).as_ptr(),
                WS_CHILD | style,
                0,
                0,
                1,
                1,
                hwnd,
                id as usize as _,
                instance,
                null(),
            )
        };
        let button =
            |id, caption| create(id, "BUTTON", caption, WS_TABSTOP | BS_OWNERDRAW as u32, 0);
        let status = create(STATUS, "STATIC", "正在请求 AI 服务…", 0, 0);
        let title = create(TITLE, "STATIC", title, 0x4000, 0); // SS_ENDELLIPSIS
        let body = create(
            BODY,
            "EDIT",
            "",
            WS_TABSTOP | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32,
            0,
        );
        // Collapsed and expanded states use separate EDITs because ES_MULTILINE
        // cannot be toggled reliably after creation.
        let source_single = create(
            SOURCE_SINGLE,
            "EDIT",
            "",
            WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            0,
        );
        let source = create(
            SOURCE,
            "EDIT",
            "",
            WS_TABSTOP | (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32,
            0,
        );
        let question = create(QUESTION, "EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32, 0);
        let target = button(TARGET, "请选择目标语言");
        let ui = [
            button(PIN, "固定"),
            button(CLOSE, "关闭"),
            button(RERUN, ""),
            button(SOURCE_TOGGLE, ""),
            title,
            status,
            source_single,
            source,
            body,
            button(COPY, "复制结果"),
            button(INSERT, "插入结果"),
            question,
            button(FOLLOW_UP, if asking { "发送" } else { "继续提问" }),
            target,
            button(TRANSLATE, "翻译"),
        ];
        if ui.iter().any(|h| h.is_null()) {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(window_error("CreateWindowExW(control)"));
        }
        let scroll_state = Box::into_raw(Box::new(ScrollState {
            scale,
            dragging: false,
            drag_offset: 0,
        }));
        let scroll = unsafe {
            CreateWindowExW(
                0,
                wide(SCROLL_CLASS).as_ptr(),
                wide("").as_ptr(),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                1,
                1,
                hwnd,
                SCROLL as usize as _,
                instance,
                scroll_state.cast(),
            )
        };
        if scroll.is_null() {
            unsafe {
                drop(Box::from_raw(scroll_state));
                let _ = DestroyWindow(hwnd);
            }
            return Err(window_error("CreateWindowExW(scroll)"));
        }
        unsafe {
            for control in ui {
                let font = if control == body {
                    popup.data.body_font
                } else {
                    popup.data.ui_font
                };
                let font = if font.is_null() {
                    GetStockObject(DEFAULT_GUI_FONT)
                } else {
                    font
                };
                SendMessageW(control, WM_SETFONT, font as WPARAM, 1);
            }
            let margins = px(9) as LPARAM;
            SendMessageW(body, EM_SETMARGINS, 3, margins | margins << 16);
            let source_margins = px(6) as LPARAM;
            for edit in [source_single, source] {
                SendMessageW(
                    edit,
                    EM_SETMARGINS,
                    3,
                    source_margins | source_margins << 16,
                );
            }
            let question_margins = px(8) as LPARAM;
            SendMessageW(
                question,
                EM_SETMARGINS,
                3,
                question_margins | question_margins << 16,
            );
            SendMessageW(question, EM_SETLIMITTEXT, MAX_FOLLOW_UP_CHARS, 0);
            SendMessageW(
                question,
                EM_SETCUEBANNER,
                1,
                wide(if asking {
                    "围绕选中文字提问…"
                } else {
                    "围绕当前结果继续提问…"
                })
                .as_ptr() as LPARAM,
            );
            if !body.is_null() {
                let previous = SetWindowLongPtrW(
                    body,
                    GWLP_WNDPROC,
                    body_subclass_proc as *const () as usize as isize,
                );
                if previous != 0 {
                    let _ = BODY_ORIGINAL.set(previous);
                }
            }
            for edit in [source_single, source] {
                if !edit.is_null() {
                    let previous = SetWindowLongPtrW(
                        edit,
                        GWLP_WNDPROC,
                        source_subclass_proc as *const () as usize as isize,
                    );
                    if previous != 0 {
                        let _ = SOURCE_ORIGINAL.set(previous);
                    }
                }
            }
            popup.data.tooltip = create_tooltips(hwnd, instance, scale);
            apply_tooltip_palette(popup.data.tooltip, palette);
            let initial_source = popup.data.source_text.borrow().clone();
            for edit in [source_single, source] {
                set_text_synced(edit, &initial_source, &popup.data);
            }
            EnableWindow(GetDlgItem(hwnd, COPY), 0);
            EnableWindow(GetDlgItem(hwnd, INSERT), 0);
            if let Some(text) = plain_text {
                set_text(status, "已完成");
                set_text_synced(body, &text, &popup.data);
                *popup.data.copy_text.borrow_mut() = text;
                EnableWindow(GetDlgItem(hwnd, COPY), 1);
                EnableWindow(GetDlgItem(hwnd, INSERT), 1);
            }
            if asking {
                set_text(status, "待提问 · 输入问题后发送");
            } else if popup.data.pending.borrow().is_some() {
                set_text(status, "待翻译原文 · 选择目标语言后发送");
            }
            let radius = px(settings
                .effective_popup_corner_radius()
                .clamp(0, POPUP_CORNER_RADIUS_MAX) as i32);
            if radius > 0 {
                let region =
                    CreateRoundRectRgn(0, 0, width + 1, height + 1, radius * 2, radius * 2);
                if !region.is_null() && SetWindowRgn(hwnd, region, 0) == 0 {
                    DeleteObject(region);
                }
            }
            let opacity = (settings
                .popup_opacity
                .clamp(POPUP_OPACITY_MIN, POPUP_OPACITY_MAX)
                * 255
                / 100) as u8;
            SetLayeredWindowAttributes(hwnd, 0, opacity, LWA_ALPHA);
            popup.data.layout(hwnd);
            popup.data.controls(hwnd);
            popup.sync();
            let shown = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            if shown == 0 {
                let error = window_error("SetWindowPos(result popup)");
                DestroyWindow(hwnd);
                return Err(error);
            }
            SetForegroundWindow(hwnd);
            if asking {
                SetFocus(question);
            } else if plain {
                SetFocus(body);
            } else {
                SetFocus(source_single);
            }
        }
        Ok(popup)
    }

    pub fn visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) != 0 }
    }

    pub fn refresh_appearance(&mut self) {
        let palette = PopupPalette::current();
        if self.data.palette == palette || !self.visible() {
            return;
        }
        unsafe {
            let panel = CreateSolidBrush(palette.frame);
            let field = CreateSolidBrush(palette.surface);
            if panel.is_null() || field.is_null() {
                for brush in [panel, field] {
                    if !brush.is_null() {
                        DeleteObject(brush);
                    }
                }
                return;
            }
            DeleteObject(std::mem::replace(&mut self.data.panel, panel));
            DeleteObject(std::mem::replace(&mut self.data.field, field));
            self.data.palette = palette;
            apply_tooltip_palette(self.data.tooltip, palette);
            RedrawWindow(
                self.hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
            let list = self.data.target_list.get();
            if !list.is_null() {
                InvalidateRect(list, null(), 0);
            }
        }
    }

    pub fn pinned(&self) -> bool {
        self.data.pinned.get()
    }

    pub fn on_pointer_press(&self, point: POINT) {
        if !self.visible() || window_contains_point(self.data.target_list.get(), point) {
            return;
        }
        self.data
            .remember_insert_target(self.hwnd, unsafe { WindowFromPoint(point) });
        if !self.pinned() && !window_contains_point(self.hwnd, point) {
            unsafe { SendMessageW(self.hwnd, WM_CLOSE, 0, 0) };
        } else if !self.data.target_list.get().is_null()
            && !window_contains_point(unsafe { GetDlgItem(self.hwnd, TARGET) }, point)
        {
            self.data.dismiss_target_list();
        }
    }

    pub fn sync(&mut self) {
        self.data.sync(self.hwnd);
    }

    #[cfg(test)]
    pub fn test_hwnd(&self) -> HWND {
        self.hwnd
    }

    #[cfg(test)]
    pub fn test_texts(&self) -> (String, String) {
        unsafe {
            (
                read_text(GetDlgItem(self.hwnd, STATUS)),
                read_text(GetDlgItem(self.hwnd, BODY)),
            )
        }
    }

    #[cfg(test)]
    pub fn test_close(&self) {
        unsafe {
            SendMessageW(self.hwnd, WM_CLOSE, 0, 0);
        }
    }

    #[cfg(test)]
    pub fn test_pin(&self) -> bool {
        self.test_command(PIN, 0);
        unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST as isize != 0 }
    }

    #[cfg(test)]
    pub fn test_choose(&self, code: &str) {
        let index = NATURAL_CASES
            .iter()
            .position(|(value, _)| *value == code)
            .unwrap()
            + 1;
        self.data.dismiss_target_list();
        self.data.choose_target(self.hwnd, index);
    }

    #[cfg(test)]
    pub fn test_translate(&self) {
        self.test_command(TRANSLATE, 0);
    }

    #[cfg(test)]
    pub fn test_retranslate(&self) {
        unsafe { SendMessageW(self.hwnd, WM_RETRANSLATE, 0, 0) };
    }

    #[cfg(test)]
    pub fn test_ask(&self, question: &str) {
        if !self.data.composing.get() {
            self.test_command(FOLLOW_UP, 0);
        }
        unsafe { set_text(GetDlgItem(self.hwnd, QUESTION), question) };
        self.test_command(QUESTION, EN_CHANGE);
        self.test_command(FOLLOW_UP, 0);
    }

    #[cfg(test)]
    fn test_command(&self, id: i32, event: u32) {
        unsafe {
            SendMessageW(
                self.hwnd,
                WM_COMMAND,
                id as WPARAM | (event as WPARAM) << 16,
                GetDlgItem(self.hwnd, id) as LPARAM,
            );
        }
    }

    #[cfg(test)]
    pub fn test_source_text(&self) -> String {
        unsafe { read_text(self.data.active_source(self.hwnd)) }
    }

    #[cfg(test)]
    pub fn test_copy_text(&self) -> String {
        self.data.copy_text.borrow().clone()
    }

    #[cfg(test)]
    pub fn test_output_dirty(&self) -> bool {
        self.data.output_dirty.get()
    }

    #[cfg(test)]
    pub fn test_source_expanded(&self) -> bool {
        self.data.source_expanded.get()
    }

    #[cfg(test)]
    pub fn test_set_source(&self, value: &str) {
        let edit = self.data.active_source(self.hwnd);
        unsafe {
            set_text(edit, value);
        }
        self.test_command(
            if self.data.source_expanded.get() {
                SOURCE
            } else {
                SOURCE_SINGLE
            },
            EN_CHANGE,
        );
    }

    #[cfg(test)]
    pub fn test_set_body(&self, value: &str) {
        unsafe {
            set_text(GetDlgItem(self.hwnd, BODY), value);
        }
        self.test_command(BODY, EN_CHANGE);
    }

    #[cfg(test)]
    pub fn test_toggle_source(&self) {
        self.test_command(SOURCE_TOGGLE, BN_CLICKED);
    }

    #[cfg(test)]
    pub fn test_rerun(&self) {
        self.test_command(RERUN, BN_CLICKED);
    }
}

impl Drop for ResultPopup {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

fn scaled(scale: f64, value: i32) -> i32 {
    (f64::from(value) * scale).round() as i32
}

fn window_contains_point(hwnd: HWND, point: POINT) -> bool {
    let mut rect = RECT::default();
    unsafe { !hwnd.is_null() && GetWindowRect(hwnd, &mut rect) != 0 && PtInRect(&rect, point) != 0 }
}

fn work_area(screen: POINT) -> RECT {
    unsafe {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(
            MonitorFromPoint(screen, MONITOR_DEFAULTTONEAREST),
            &mut info,
        ) != 0
        {
            info.rcWork
        } else {
            RECT {
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
                ..Default::default()
            }
        }
    }
}

fn font_line_height(font: HFONT) -> i32 {
    unsafe {
        let dc = GetDC(null_mut());
        if dc.is_null() {
            return 16;
        }
        let previous = if font.is_null() {
            null_mut()
        } else {
            SelectObject(dc, font as HGDIOBJ)
        };
        let mut metrics = TEXTMETRICW::default();
        let height = if GetTextMetricsW(dc, &mut metrics) != 0 {
            (metrics.tmHeight + metrics.tmExternalLeading).max(1)
        } else {
            16
        };
        if !previous.is_null() {
            SelectObject(dc, previous);
        }
        ReleaseDC(null_mut(), dc);
        height
    }
}

/// Clips an editable text field to a rounded rectangle matching the popup's
/// configured corner radius, so both its background and text follow the curve.
fn apply_field_region(edit: HWND, width: i32, height: i32, radius: i32) {
    unsafe {
        if edit.is_null() || width <= 0 || height <= 0 {
            return;
        }
        let region = if radius > 0 {
            CreateRoundRectRgn(0, 0, width + 1, height + 1, radius * 2, radius * 2)
        } else {
            CreateRectRgn(0, 0, width + 1, height + 1)
        };
        if !region.is_null() && SetWindowRgn(edit, region, 0) == 0 {
            DeleteObject(region);
        }
    }
}

fn make_font(height: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            0,
            wide("Microsoft YaHei UI").as_ptr(),
        )
    }
}

fn language_at(selected: LRESULT) -> Option<(&'static str, &'static str)> {
    usize::try_from(selected)
        .ok()?
        .checked_sub(1)
        .and_then(|index| NATURAL_CASES.get(index).copied())
}

fn display(snapshot: &SessionSnapshot) -> (&'static str, &str, bool) {
    let has_text = !snapshot.content.trim().is_empty();
    match snapshot.status {
        SessionStatus::Streaming => (
            if snapshot.attempt > 1 {
                "正在重试…"
            } else if has_text {
                "正在生成…"
            } else {
                "正在请求 AI 服务…"
            },
            &snapshot.content,
            has_text,
        ),
        SessionStatus::Completed if has_text => ("已完成", &snapshot.content, true),
        SessionStatus::Completed => ("已完成 · 无文本", "模型没有返回可显示的文本。", false),
        SessionStatus::Cancelled if snapshot.error_code.as_deref() == Some("superseded") => {
            ("已被新请求替换", &snapshot.content, has_text)
        }
        SessionStatus::Cancelled => ("已取消", &snapshot.content, has_text),
        SessionStatus::Failed => (
            "请求失败",
            snapshot
                .error_message
                .as_deref()
                .unwrap_or("AI 服务未能完成请求。"),
            false,
        ),
    }
}

fn register_class() -> Result<HINSTANCE, String> {
    static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
    let instance = unsafe { GetModuleHandleW(null()) };
    REGISTERED
        .get_or_init(|| {
            let name = wide(CLASS);
            let wc = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
                lpszClassName: name.as_ptr(),
                ..Default::default()
            };
            (unsafe { RegisterClassW(&wc) } != 0)
                .then_some(())
                .ok_or_else(|| window_error("RegisterClassW"))
        })
        .clone()?;
    Ok(instance)
}

fn register_scroll_class() -> Result<(), String> {
    static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
    REGISTERED
        .get_or_init(|| {
            let instance = unsafe { GetModuleHandleW(null()) };
            let name = wide(SCROLL_CLASS);
            let wc = WNDCLASSW {
                lpfnWndProc: Some(scroll_proc),
                hInstance: instance,
                hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
                lpszClassName: name.as_ptr(),
                ..Default::default()
            };
            (unsafe { RegisterClassW(&wc) } != 0)
                .then_some(())
                .ok_or_else(|| window_error("RegisterClassW(scroll)"))
        })
        .clone()
}

fn register_target_class() -> Result<(), String> {
    static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
    REGISTERED
        .get_or_init(|| {
            let instance = unsafe { GetModuleHandleW(null()) };
            let name = wide(TARGET_CLASS);
            let wc = WNDCLASSW {
                lpfnWndProc: Some(target_list_proc),
                hInstance: instance,
                hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
                lpszClassName: name.as_ptr(),
                ..Default::default()
            };
            (unsafe { RegisterClassW(&wc) } != 0)
                .then_some(())
                .ok_or_else(|| window_error("RegisterClassW(targets)"))
        })
        .clone()
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
    }
    let state = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState).as_ref() };
    let Some(state) = state else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_NCDESTROY => unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        },
        WM_CLOSE => unsafe {
            state.dismiss_target_list();
            state.pending.borrow_mut().take();
            state.translation_draft.borrow_mut().take();
            if !state.tooltip.is_null() {
                SendMessageW(state.tooltip, TTM_POP, 0, 0);
            }
            ShowWindow(hwnd, SW_HIDE);
            state.syncing.set(true);
            set_text(GetDlgItem(hwnd, SOURCE_SINGLE), "");
            set_text(GetDlgItem(hwnd, SOURCE), "");
            set_text(GetDlgItem(hwnd, BODY), "");
            set_text(GetDlgItem(hwnd, QUESTION), "");
            state.syncing.set(false);
            0
        },
        WM_ACTIVATE if (wparam & 0xffff) as u32 == WA_INACTIVE => {
            state.remember_insert_target(hwnd, lparam as HWND);
            state.dismiss_target_list();
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCHITTEST => unsafe {
            let result = DefWindowProcW(hwnd, msg, wparam, lparam);
            let mut point = POINT {
                x: lparam as i16 as i32,
                y: (lparam >> 16) as i16 as i32,
            };
            ScreenToClient(hwnd, &mut point);
            if result == HTCLIENT as LRESULT && point.y >= 0 && point.y < state.px(42) {
                let pad = state.px(INSET);
                let header_w = state.px(HEADER_BUTTON_W);
                let pin_range = pad..pad + header_w;
                let close_right = state.width - pad;
                let close_range = close_right - header_w..close_right;
                let rerun_range = if state.rerun.is_some() {
                    let gap = state.px(8);
                    close_range.start - gap - header_w..close_range.start - gap
                } else {
                    0..0
                };
                if !pin_range.contains(&point.x)
                    && !close_range.contains(&point.x)
                    && !rerun_range.contains(&point.x)
                {
                    return HTCAPTION as LRESULT;
                }
            }
            result
        },
        WM_ERASEBKGND => unsafe {
            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect);
            FillRect(wparam as HDC, &rect, state.panel);
            1
        },
        WM_PAINT => unsafe {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            if !dc.is_null() {
                let pad = state.px(INSET);
                let top = state.px(73);
                let source_h = state.source_height();
                let bar = RECT {
                    left: pad,
                    top: top + state.px(2),
                    right: pad + state.px(3),
                    bottom: top + source_h - state.px(2),
                };
                fill_rounded_rect(dc, &bar, state.px(2), state.palette.accent, None);
                EndPaint(hwnd, &paint);
            }
            0
        },
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => unsafe {
            let palette = state.palette;
            let dc = wparam as HDC;
            let child = lparam as HWND;
            let field = child == GetDlgItem(hwnd, SOURCE_SINGLE)
                || child == GetDlgItem(hwnd, SOURCE)
                || child == GetDlgItem(hwnd, BODY)
                || child == GetDlgItem(hwnd, QUESTION);
            SetTextColor(
                dc,
                if child == GetDlgItem(hwnd, STATUS) {
                    palette.muted
                } else {
                    palette.text
                },
            );
            SetBkColor(
                dc,
                if field {
                    palette.surface
                } else {
                    palette.frame
                },
            );
            if field {
                state.field as LRESULT
            } else {
                state.panel as LRESULT
            }
        },
        WM_DRAWITEM if lparam != 0 => unsafe {
            let item = &*(lparam as *const DRAWITEMSTRUCT);
            draw_button(state, item);
            1
        },
        WM_RETRANSLATE if state.footer_target() => {
            state.dismiss_target_list();
            state.start_translation(hwnd);
            0
        }
        WM_COMMAND if lparam != 0 => {
            let id = (wparam & 0xffff) as i32;
            let event = (wparam >> 16) as u32;
            if id == TARGET {
                if event == BN_CLICKED
                    && unsafe { IsWindowVisible(hwnd) != 0 && IsWindowEnabled(lparam as HWND) != 0 }
                    && !state.dismiss_target_list()
                {
                    state.open_target_list(hwnd);
                }
                return 0;
            }
            if id == QUESTION && event == EN_CHANGE {
                state.controls(hwnd);
                return 0;
            }
            if (id == SOURCE || id == SOURCE_SINGLE) && event == EN_CHANGE {
                if !state.syncing.get() {
                    *state.source_text.borrow_mut() = read_text(lparam as HWND);
                    state.layout_source(hwnd);
                }
                return 0;
            }
            if id == BODY && event == EN_CHANGE {
                if !state.syncing.get() {
                    state.output_dirty.set(true);
                    let text = read_text(lparam as HWND);
                    *state.copy_text.borrow_mut() = text.clone();
                    let available = !text.is_empty();
                    EnableWindow(GetDlgItem(hwnd, COPY), i32::from(available));
                    EnableWindow(GetDlgItem(hwnd, INSERT), i32::from(available));
                    invalidate_scroll(hwnd);
                }
                return 0;
            }
            if event != BN_CLICKED
                || unsafe { IsWindowVisible(hwnd) == 0 || IsWindowEnabled(lparam as HWND) == 0 }
            {
                return 0;
            }
            match id {
                PIN => {
                    let next = !state.pinned.get();
                    let placement = if next { HWND_TOPMOST } else { HWND_NOTOPMOST };
                    if unsafe {
                        SetWindowPos(
                            hwnd,
                            placement,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        )
                    } != 0
                    {
                        state.pinned.set(next);
                        unsafe {
                            set_button_caption(
                                state,
                                hwnd,
                                PIN,
                                if next { "取消固定" } else { "固定" },
                            );
                        }
                    }
                }
                CLOSE => unsafe {
                    SendMessageW(hwnd, WM_CLOSE, 0, 0);
                },
                SOURCE_TOGGLE => state.toggle_source_expanded(hwnd),
                RERUN if state.rerun.is_some() && !state.submitting.replace(true) => {
                    state.rerun_now(hwnd);
                    state.submitting.set(false);
                }
                COPY => {
                    let text = state.copy_text.borrow();
                    if !text.is_empty() {
                        let message =
                            if crate::platform::clipboard::set_clipboard_text(&text).is_ok() {
                                "结果已复制"
                            } else {
                                "复制失败，请重试"
                            };
                        unsafe {
                            set_text(GetDlgItem(hwnd, STATUS), message);
                        }
                    }
                }
                INSERT => state.insert_result(hwnd),
                TRANSLATE | FOLLOW_UP if !state.submitting.replace(true) => {
                    if id == TRANSLATE {
                        state.start_translation(hwnd);
                    } else {
                        state.follow_up(hwnd);
                    }
                    state.submitting.set(false);
                }
                _ => {}
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

struct ScrollState {
    scale: f64,
    dragging: bool,
    drag_offset: i32,
}

struct ThumbInfo {
    track_top: i32,
    track_height: i32,
    thumb_top: i32,
    thumb_height: i32,
    first: i32,
    visible: i32,
    max_scroll: i32,
}

unsafe extern "system" fn scroll_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
    }
    if msg == WM_NCDESTROY {
        return unsafe {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ScrollState;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let result = DefWindowProcW(hwnd, msg, wparam, lparam);
            if !raw.is_null() {
                drop(Box::from_raw(raw));
            }
            result
        };
    }
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ScrollState };
    let Some(state) = (unsafe { raw.as_mut() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            unsafe {
                paint_scroll(hwnd, state);
            }
            0
        }
        WM_LBUTTONDOWN => {
            let y = (lparam >> 16) as i16 as i32;
            unsafe {
                if let Some(info) = scroll_thumb_info(hwnd, state.scale) {
                    let thumb_y = info.track_top + info.thumb_top;
                    if y >= thumb_y && y < thumb_y + info.thumb_height {
                        state.dragging = true;
                        state.drag_offset = y - thumb_y;
                        SetCapture(hwnd);
                        InvalidateRect(hwnd, null(), 0);
                    } else if info.max_scroll > 0 {
                        let direction = if y < thumb_y {
                            -info.visible
                        } else {
                            info.visible
                        };
                        let target = (info.first + direction).clamp(0, info.max_scroll);
                        let body = scroll_body(hwnd);
                        scroll_body_to(body, target - info.first);
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            if state.dragging && unsafe { GetCapture() } == hwnd {
                let y = (lparam >> 16) as i16 as i32;
                unsafe {
                    if let Some(info) = scroll_thumb_info(hwnd, state.scale) {
                        let target = scrollbar_drag_first(
                            y,
                            state.drag_offset,
                            info.track_top,
                            info.track_height,
                            info.thumb_height,
                            info.max_scroll,
                        );
                        let body = scroll_body(hwnd);
                        scroll_body_to(body, target - info.first);
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            0
        }
        WM_LBUTTONUP => {
            if state.dragging {
                state.dragging = false;
                unsafe {
                    if GetCapture() == hwnd {
                        ReleaseCapture();
                    }
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_CAPTURECHANGED => {
            if state.dragging {
                state.dragging = false;
                unsafe {
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xffff) as i16 as i32;
            unsafe {
                let body = scroll_body(hwnd);
                scroll_body_to(body, wheel_lines(delta));
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn paint_scroll(hwnd: HWND, state: &ScrollState) {
    unsafe {
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut paint);
        if dc.is_null() {
            return;
        }
        let mut client = RECT::default();
        GetClientRect(hwnd, &mut client);
        let owner = GetParent(hwnd);
        let palette = (GetWindowLongPtrW(owner, GWLP_USERDATA) as *const WindowState)
            .as_ref()
            .map_or_else(PopupPalette::current, |owner| owner.palette);
        fill_rect_color(dc, &client, palette.frame);
        if let Some(info) = scroll_thumb_info(hwnd, state.scale) {
            let width = scaled(state.scale, 6).clamp(3, (client.right - client.left).max(1));
            let x = client.left + ((client.right - client.left) - width) / 2;
            let top = client.top + info.track_top + info.thumb_top;
            let brush_color = if state.dragging {
                palette.thumb_active
            } else {
                palette.thumb
            };
            let brush = CreateSolidBrush(brush_color);
            let pen = CreatePen(PS_SOLID, 1, brush_color);
            let old_brush = SelectObject(dc, brush);
            let old_pen = SelectObject(dc, pen);
            RoundRect(dc, x, top, x + width, top + info.thumb_height, width, width);
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);
            DeleteObject(pen);
            DeleteObject(brush);
        }
        EndPaint(hwnd, &paint);
    }
}

unsafe fn scroll_thumb_info(scroll: HWND, scale: f64) -> Option<ThumbInfo> {
    let body = scroll_body(scroll);
    if body.is_null() {
        return None;
    }
    let mut client = RECT::default();
    unsafe {
        if GetClientRect(scroll, &mut client) == 0 {
            return None;
        }
    }
    let client_h = (client.bottom - client.top).max(1);
    let track_top = scaled(scale, 2);
    let track_height = (client_h - scaled(scale, 4)).max(1);
    let (first, lines, visible) = unsafe { text_view_metrics(body) };
    let (thumb_top, thumb_height) =
        scrollbar_geometry(track_height, lines, visible, first, scaled(scale, 24))?;
    Some(ThumbInfo {
        track_top,
        track_height,
        thumb_top,
        thumb_height,
        first,
        visible,
        max_scroll: (lines - visible).max(0),
    })
}

fn scroll_body(scroll: HWND) -> HWND {
    let parent = unsafe { GetParent(scroll) };
    if parent.is_null() {
        return null_mut();
    }
    unsafe { GetDlgItem(parent, BODY) }
}

unsafe fn scroll_body_to(body: HWND, delta: i32) {
    if !body.is_null() && delta != 0 {
        unsafe {
            SendMessageW(body, EM_LINESCROLL, 0, delta as LPARAM);
        }
    }
}

fn invalidate_scroll(parent: HWND) {
    let scroll = unsafe { GetDlgItem(parent, SCROLL) };
    if !scroll.is_null() {
        unsafe {
            InvalidateRect(scroll, null(), 0);
        }
    }
}

fn scrollbar_geometry(
    track_height: i32,
    lines: i32,
    visible: i32,
    first: i32,
    min_thumb: i32,
) -> Option<(i32, i32)> {
    if track_height <= 0 || visible <= 0 || lines <= visible {
        return None;
    }
    let max_scroll = (lines - visible).max(0);
    let natural = ((i64::from(track_height) * i64::from(visible)) / i64::from(lines)) as i32;
    let thumb_height = natural.max(min_thumb.min(track_height)).min(track_height);
    let travel = track_height - thumb_height;
    let first = first.clamp(0, max_scroll);
    let thumb_top = if max_scroll == 0 || travel <= 0 {
        0
    } else {
        (i64::from(travel) * i64::from(first) / i64::from(max_scroll)) as i32
    };
    Some((thumb_top, thumb_height))
}

fn scrollbar_drag_first(
    pointer_y: i32,
    drag_offset: i32,
    track_top: i32,
    track_height: i32,
    thumb_height: i32,
    max_scroll: i32,
) -> i32 {
    let travel = track_height - thumb_height;
    if travel <= 0 || max_scroll <= 0 {
        return 0;
    }
    let top = (pointer_y - drag_offset - track_top).clamp(0, travel);
    ((i64::from(top) * i64::from(max_scroll) + i64::from(travel / 2)) / i64::from(travel)) as i32
}

fn wheel_lines(delta: i32) -> i32 {
    if delta == 0 {
        return 0;
    }
    let lines = (f32::from(delta as i16) / WHEEL_DELTA as f32 * 3.0).round() as i32;
    if lines == 0 {
        if delta > 0 {
            -1
        } else {
            1
        }
    } else {
        -lines
    }
}

fn target_label(index: i32) -> &'static str {
    usize::try_from(index)
        .ok()
        .and_then(|index| index.checked_sub(1))
        .and_then(|index| NATURAL_CASES.get(index))
        .map_or("请选择目标语言", |(code, _)| {
            crate::ui::settings_model::natural_cn(code)
        })
}

unsafe fn text_view_metrics(body: HWND) -> (i32, i32, i32) {
    unsafe {
        let lines = SendMessageW(body, EM_GETLINECOUNT, 0, 0).max(1) as i32;
        let first = SendMessageW(body, EM_GETFIRSTVISIBLELINE, 0, 0).max(0) as i32;
        let mut rect = RECT::default();
        SendMessageW(body, EM_GETRECT, 0, &mut rect as *mut RECT as LPARAM);
        let height = (rect.bottom - rect.top).max(1);
        let font = SendMessageW(body, WM_GETFONT, 0, 0) as HFONT;
        let dc = GetDC(body);
        let mut line_height = 16;
        if !dc.is_null() {
            let previous = if font.is_null() {
                null_mut()
            } else {
                SelectObject(dc, font as HGDIOBJ)
            };
            let mut metrics = TEXTMETRICW::default();
            if GetTextMetricsW(dc, &mut metrics) != 0 {
                line_height = (metrics.tmHeight + metrics.tmExternalLeading).max(1);
            }
            if !previous.is_null() {
                SelectObject(dc, previous);
            }
            ReleaseDC(body, dc);
        }
        let visible = (height / line_height).max(1);
        (first, lines, visible)
    }
}

fn call_original(
    original: &'static OnceLock<isize>,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match original.get().copied().filter(|raw| *raw != 0) {
        Some(raw) => {
            let proc: WNDPROC = unsafe { std::mem::transmute::<isize, WNDPROC>(raw) };
            unsafe { CallWindowProcW(proc, hwnd, msg, wparam, lparam) }
        }
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn body_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEWHEEL {
        let delta = ((wparam >> 16) & 0xffff) as i16 as i32;
        let lines = wheel_lines(delta);
        unsafe {
            SendMessageW(hwnd, EM_LINESCROLL, 0, lines as LPARAM);
            let parent = GetParent(hwnd);
            if !parent.is_null() {
                invalidate_scroll(parent);
            }
        }
        return 0;
    }
    let result = call_original(&BODY_ORIGINAL, hwnd, msg, wparam, lparam);
    let moved = matches!(
        msg,
        WM_KEYDOWN
            | WM_KEYUP
            | WM_CHAR
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_LBUTTONDBLCLK
            | WM_VSCROLL
            | WM_PASTE
            | WM_CUT
            | WM_CLEAR
            | WM_UNDO
    ) || (msg == WM_MOUSEMOVE && (wparam & MK_LBUTTON_MASK) != 0);
    if moved {
        let parent = unsafe { GetParent(hwnd) };
        if !parent.is_null() {
            invalidate_scroll(parent);
        }
    }
    result
}

unsafe extern "system" fn source_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEWHEEL {
        let delta = ((wparam >> 16) & 0xffff) as i16 as i32;
        let lines = wheel_lines(delta).abs().min(8);
        let parent = unsafe { GetParent(hwnd) };
        let expanded = unsafe {
            (GetWindowLongPtrW(parent, GWLP_USERDATA) as *const WindowState)
                .as_ref()
                .is_some_and(|state| state.source_expanded.get())
        };
        if lines > 0 {
            unsafe {
                if expanded {
                    SendMessageW(hwnd, EM_LINESCROLL, 0, wheel_lines(delta) as LPARAM);
                } else {
                    let direction = if delta > 0 { SB_LINELEFT } else { SB_LINERIGHT };
                    for _ in 0..lines {
                        SendMessageW(hwnd, WM_HSCROLL, direction as WPARAM, 0);
                    }
                    SendMessageW(hwnd, EM_SCROLLCARET, 0, 0);
                }
            }
        }
        return 0;
    }
    call_original(&SOURCE_ORIGINAL, hwnd, msg, wparam, lparam)
}

const WM_TARGET_DISMISS: u32 = WM_APP + 0x41;
const WM_RETRANSLATE: u32 = WM_APP + 0x42;
const KEY_ESCAPE: WPARAM = 0x1b;
const KEY_RETURN: WPARAM = 0x0d;
const KEY_UP: WPARAM = 0x26;
const KEY_DOWN: WPARAM = 0x28;

struct TargetListState {
    owner: HWND,
    hover: i32,
}

unsafe fn target_list_owner(state: &TargetListState) -> Option<&WindowState> {
    let owner = state.owner;
    if owner.is_null() || unsafe { IsWindow(owner) } == 0 {
        return None;
    }
    (unsafe { GetWindowLongPtrW(owner, GWLP_USERDATA) as *const WindowState }).as_ref()
}

fn target_row_at(state: &WindowState, y: i32) -> i32 {
    let pad = state.px(TARGET_PAD);
    let row_h = state.px(TARGET_ITEM_H).max(1);
    let row = (y - pad).div_euclid(row_h);
    if y >= pad && (0..TARGET_ROWS).contains(&row) {
        row
    } else {
        -1
    }
}

unsafe fn destroy_target_list(list: HWND) {
    unsafe {
        if list.is_null() || IsWindow(list) == 0 {
            return;
        }
        let owner = GetParent(list);
        if !owner.is_null() {
            if let Some(state) =
                (GetWindowLongPtrW(owner, GWLP_USERDATA) as *const WindowState).as_ref()
            {
                if state.target_list.get() == list {
                    state.target_list.set(null_mut());
                }
            }
        }
        DestroyWindow(list);
        if !owner.is_null() && IsWindow(owner) != 0 {
            let target = GetDlgItem(owner, TARGET);
            if !target.is_null() {
                InvalidateRect(target, null(), 0);
            }
        }
    }
}

unsafe fn paint_target_list(list: HWND, list_state: &TargetListState) {
    unsafe {
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(list, &mut paint);
        if dc.is_null() {
            return;
        }
        let mut client = RECT::default();
        GetClientRect(list, &mut client);
        let Some(owner) = target_list_owner(list_state) else {
            EndPaint(list, &paint);
            return;
        };
        let palette = owner.palette;
        fill_rect_color(dc, &client, palette.surface);
        let pad = owner.px(TARGET_PAD);
        let row_h = owner.px(TARGET_ITEM_H);
        let selected = owner.target.get() as i32;
        for row in 0..TARGET_ROWS {
            let top = pad + row * row_h;
            let item = RECT {
                left: pad,
                top,
                right: client.right - pad,
                bottom: top + row_h,
            };
            if row == list_state.hover {
                fill_rounded_rect(dc, &item, owner.px(6), palette.list_hot, None);
            }
            let current = row == selected && selected > 0;
            let color = if current {
                palette.accent
            } else if row == 0 {
                palette.muted
            } else {
                palette.text
            };
            let text_rect = RECT {
                left: item.left + owner.px(10),
                right: item.right - owner.px(28),
                ..item
            };
            draw_label(owner, dc, target_label(row), text_rect, color, false);
            if current {
                let side = owner.px(14);
                let left = item.right - owner.px(8) - side;
                let icon_top = item.top + (row_h - side) / 2;
                draw_icon(dc, PopupIcon::Check, left, icon_top, side, palette.accent);
            }
        }
        // Hairline border inside the rounded window region.
        let pen = CreatePen(PS_SOLID, 1, palette.border);
        if !pen.is_null() {
            let old_pen = SelectObject(dc, pen);
            let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
            let radius = owner.px(10);
            RoundRect(
                dc,
                0,
                0,
                client.right,
                client.bottom,
                radius * 2,
                radius * 2,
            );
            SelectObject(dc, old_brush);
            SelectObject(dc, old_pen);
            DeleteObject(pen);
        }
        EndPaint(list, &paint);
    }
}

unsafe extern "system" fn target_list_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
        let initial = unsafe { &*(create.lpCreateParams as *const TargetListState) };
        let data = Box::into_raw(Box::new(TargetListState {
            owner: initial.owner,
            hover: initial.hover,
        }));
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
        }
    }
    if msg == WM_NCDESTROY {
        return unsafe {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TargetListState;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let result = DefWindowProcW(hwnd, msg, wparam, lparam);
            if !raw.is_null() {
                drop(Box::from_raw(raw));
            }
            result
        };
    }
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TargetListState };
    let Some(state) = (unsafe { raw.as_mut() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            unsafe {
                paint_target_list(hwnd, state);
            }
            0
        }
        WM_MOUSEMOVE => {
            let y = (lparam >> 16) as i16 as i32;
            if let Some(owner) = unsafe { target_list_owner(state) } {
                let row = target_row_at(owner, y);
                if row != state.hover {
                    state.hover = row;
                    unsafe {
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            unsafe {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                TrackMouseEvent(&mut track);
            }
            0
        }
        WM_MOUSELEAVE => {
            if state.hover != -1 {
                state.hover = -1;
                unsafe {
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            let y = (lparam >> 16) as i16 as i32;
            if let Some(owner) = unsafe { target_list_owner(state) } {
                let row = target_row_at(owner, y);
                if row >= 0 {
                    let changed = owner.choose_target(state.owner, row as usize);
                    if changed && owner.footer_target() {
                        unsafe { PostMessageW(state.owner, WM_RETRANSLATE, 0, 0) };
                    }
                    unsafe {
                        PostMessageW(hwnd, WM_TARGET_DISMISS, 0, 0);
                    }
                }
            }
            0
        }
        WM_KEYDOWN => {
            match wparam {
                KEY_ESCAPE => unsafe {
                    PostMessageW(hwnd, WM_TARGET_DISMISS, 0, 0);
                },
                KEY_UP | KEY_DOWN => {
                    let current = if state.hover < 0 { 0 } else { state.hover };
                    state.hover = if wparam == KEY_UP {
                        if current <= 0 {
                            TARGET_ROWS - 1
                        } else {
                            current - 1
                        }
                    } else if current + 1 >= TARGET_ROWS {
                        0
                    } else {
                        current + 1
                    };
                    unsafe {
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                KEY_RETURN => {
                    if let Some(owner) = unsafe { target_list_owner(state) } {
                        let row = if state.hover < 0 {
                            owner.target.get() as i32
                        } else {
                            state.hover
                        };
                        if (0..TARGET_ROWS).contains(&row) {
                            let changed = owner.choose_target(state.owner, row as usize);
                            if changed && owner.footer_target() {
                                unsafe { PostMessageW(state.owner, WM_RETRANSLATE, 0, 0) };
                            }
                            unsafe {
                                PostMessageW(hwnd, WM_TARGET_DISMISS, 0, 0);
                            }
                        }
                    }
                }
                _ => {}
            }
            0
        }
        WM_CLOSE | WM_TARGET_DISMISS => {
            unsafe { destroy_target_list(hwnd) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn tooltip_info(target: HWND, owner: HWND, text: &mut [u16]) -> TTTOOLINFOW {
    TTTOOLINFOW {
        cbSize: size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_IDISHWND | TTF_SUBCLASS,
        hwnd: owner,
        uId: target as usize,
        lpszText: text.as_mut_ptr(),
        ..Default::default()
    }
}

unsafe fn create_tooltips(hwnd: HWND, instance: HINSTANCE, scale: f64) -> HWND {
    unsafe {
        let tip = CreateWindowExW(
            0,
            TOOLTIPS_CLASSW,
            null(),
            WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX,
            0,
            0,
            0,
            0,
            hwnd,
            null_mut(),
            instance,
            null_mut(),
        );
        if tip.is_null() {
            return tip;
        }
        // Disable visual theming for this tooltip so the explicit palette is honored.
        let empty = [0u16];
        let _ = SetWindowTheme(tip, empty.as_ptr(), empty.as_ptr());
        SendMessageW(tip, TTM_SETMAXTIPWIDTH, 0, scaled(scale, 280) as LPARAM);
        for id in [
            PIN,
            CLOSE,
            RERUN,
            SOURCE_TOGGLE,
            COPY,
            INSERT,
            FOLLOW_UP,
            TRANSLATE,
        ] {
            let target = GetDlgItem(hwnd, id);
            if target.is_null() {
                continue;
            }
            let caption: String = match id {
                RERUN => "按当前原文重新运行".into(),
                SOURCE_TOGGLE => "展开全部原文".into(),
                _ => read_text(target),
            };
            let mut text = wide(&caption);
            let mut info = tooltip_info(target, hwnd, &mut text);
            SendMessageW(
                tip,
                TTM_ADDTOOLW,
                0,
                &mut info as *mut TTTOOLINFOW as LPARAM,
            );
        }
        tip
    }
}

fn apply_tooltip_palette(hwnd: HWND, palette: PopupPalette) {
    if !hwnd.is_null() {
        unsafe {
            SendMessageW(hwnd, TTM_SETTIPBKCOLOR, palette.surface as WPARAM, 0);
            SendMessageW(hwnd, TTM_SETTIPTEXTCOLOR, palette.text as WPARAM, 0);
        }
    }
}

unsafe fn set_tooltip_text(state: &WindowState, target: HWND, caption: &str) {
    if state.tooltip.is_null() || target.is_null() {
        return;
    }
    unsafe {
        let parent = GetParent(target);
        let mut text = wide(caption);
        let mut info = tooltip_info(target, parent, &mut text);
        SendMessageW(
            state.tooltip,
            TTM_UPDATETIPTEXTW,
            0,
            &mut info as *mut TTTOOLINFOW as LPARAM,
        );
    }
}

unsafe fn set_button_caption(state: &WindowState, hwnd: HWND, id: i32, caption: &str) {
    unsafe {
        let target = GetDlgItem(hwnd, id);
        if target.is_null() {
            return;
        }
        set_text(target, caption);
        set_tooltip_text(state, target, caption);
        InvalidateRect(target, null(), 0);
    }
}

/// Writes to an editable control without marking the user's output as edited.
unsafe fn set_text_synced(hwnd: HWND, text: &str, state: &WindowState) {
    state.syncing.set(true);
    set_text(hwnd, text);
    state.syncing.set(false);
}

unsafe fn fill_rect_color(dc: HDC, rect: &RECT, color: u32) {
    unsafe {
        let brush = CreateSolidBrush(color);
        if !brush.is_null() {
            FillRect(dc, rect, brush);
            DeleteObject(brush);
        }
    }
}

unsafe fn fill_rounded_rect(dc: HDC, rect: &RECT, radius: i32, fill: u32, border: Option<u32>) {
    unsafe {
        let brush = CreateSolidBrush(fill);
        if brush.is_null() {
            return;
        }
        let (pen, owned_pen) = match border {
            Some(color) => {
                let pen = CreatePen(PS_SOLID, 1, color);
                (pen, true)
            }
            None => (GetStockObject(NULL_PEN), false),
        };
        let old_brush = SelectObject(dc, brush);
        let old_pen = SelectObject(dc, pen);
        let diameter = (radius * 2).max(0);
        RoundRect(
            dc,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
            diameter,
            diameter,
        );
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        if owned_pen && !pen.is_null() {
            DeleteObject(pen);
        }
        DeleteObject(brush);
    }
}

fn icon_mask(icon: PopupIcon, side: i32) -> Option<Arc<IconMask>> {
    if !(4..=96).contains(&side) {
        return None;
    }
    static CACHE: OnceLock<IconCache> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()?;
    if let Some(hit) = cache.get(&(icon, side)) {
        return Some(Arc::clone(hit));
    }
    let tree = resvg::usvg::Tree::from_data(icon.bytes(), &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(side as u32, side as u32)?;
    let scale = side as f32 / tree.size().width().max(tree.size().height()).max(1.0);
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let alpha: Vec<u8> = pixmap.data().chunks_exact(4).map(|px| px[3]).collect();
    let mask = Arc::new(IconMask { side, alpha });
    cache.insert((icon, side), Arc::clone(&mask));
    Some(mask)
}

/// Draw a tinted vector mask with per-pixel alpha using a premultiplied DIB.
unsafe fn draw_icon(dc: HDC, icon: PopupIcon, left: i32, top: i32, side: i32, color: u32) {
    let Some(mask) = icon_mask(icon, side) else {
        return;
    };
    let side = mask.side;
    let red = color & 0xff;
    let green = (color >> 8) & 0xff;
    let blue = (color >> 16) & 0xff;
    let mut pixels = vec![0u8; mask.alpha.len() * 4];
    for (index, &alpha) in mask.alpha.iter().enumerate() {
        let alpha = alpha as u32;
        let premultiply = |channel: u32| ((channel * alpha + 127) / 255) as u8;
        pixels[index * 4] = premultiply(blue);
        pixels[index * 4 + 1] = premultiply(green);
        pixels[index * 4 + 2] = premultiply(red);
        pixels[index * 4 + 3] = alpha as u8;
    }
    let memory = CreateCompatibleDC(dc);
    if memory.is_null() {
        return;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: side,
            biHeight: -side, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = null_mut();
    let bitmap = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if bitmap.is_null() || bits.is_null() {
        if !bitmap.is_null() {
            DeleteObject(bitmap as HGDIOBJ);
        }
        DeleteDC(memory);
        return;
    }
    std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
    let previous = SelectObject(memory, bitmap as HGDIOBJ);
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    AlphaBlend(dc, left, top, side, side, memory, 0, 0, side, side, blend);
    SelectObject(memory, previous);
    DeleteObject(bitmap as HGDIOBJ);
    DeleteDC(memory);
}

unsafe fn draw_target_field(state: &WindowState, item: &DRAWITEMSTRUCT) {
    let palette = state.palette;
    let dc = item.hDC;
    let down = item.itemState & ODS_SELECTED != 0;
    let focused = item.itemState & ODS_FOCUS != 0 || unsafe { GetFocus() == item.hwndItem };
    let open = !state.target_list.get().is_null();
    let active = focused || open;
    let selected = state.target.get() as i32;
    let compact = state.footer_target();
    unsafe {
        FillRect(dc, &item.rcItem, state.panel);
        fill_rounded_rect(
            dc,
            &item.rcItem,
            state.px(9),
            if down {
                palette.button
            } else {
                palette.surface
            },
            Some(if active {
                palette.accent
            } else {
                palette.border
            }),
        );
        let text_rect = RECT {
            left: item.rcItem.left + state.px(if compact { 8 } else { 11 }),
            right: item.rcItem.right - state.px(if compact { 24 } else { 32 }),
            ..item.rcItem
        };
        draw_label(
            state,
            dc,
            target_label(selected),
            text_rect,
            if active || selected > 0 {
                palette.text
            } else {
                palette.muted
            },
            true,
        );
        let side = state.px(if compact { 12 } else { 14 });
        let left = item.rcItem.right - state.px(if compact { 6 } else { 10 }) - side;
        let top = item.rcItem.top + (item.rcItem.bottom - item.rcItem.top - side) / 2;
        draw_icon(
            dc,
            PopupIcon::Chevron,
            left,
            top,
            side,
            if active {
                palette.accent
            } else {
                palette.muted
            },
        );
    }
}

unsafe fn draw_button(state: &WindowState, button: &DRAWITEMSTRUCT) {
    let palette = state.palette;
    let id = button.CtlID as i32;
    if id == TARGET {
        unsafe {
            draw_target_field(state, button);
        }
        return;
    }
    let dc = button.hDC;
    let disabled = button.itemState & ODS_DISABLED != 0;
    let focused = button.itemState & ODS_FOCUS != 0;
    let down = button.itemState & ODS_SELECTED != 0;
    let secondary = id == PIN || id == CLOSE || id == RERUN || id == SOURCE_TOGGLE;
    let composing = state.composing.get();
    let icon = match id {
        PIN => PopupIcon::Pin,
        CLOSE => PopupIcon::Close,
        RERUN => PopupIcon::Rerun,
        SOURCE_TOGGLE => {
            if state.source_expanded.get() {
                PopupIcon::ChevronUp
            } else {
                PopupIcon::Chevron
            }
        }
        COPY => PopupIcon::Copy,
        INSERT => PopupIcon::Insert,
        TRANSLATE => PopupIcon::Translate,
        FOLLOW_UP => {
            if composing {
                PopupIcon::Send
            } else {
                PopupIcon::ChatPlus
            }
        }
        _ => return,
    };
    let accent = !disabled
        && match id {
            PIN => state.pinned.get(),
            FOLLOW_UP | TRANSLATE => true,
            _ => false,
        };
    let background = if accent {
        if down {
            palette.accent_down
        } else {
            palette.accent
        }
    } else if secondary {
        if down {
            palette.button
        } else {
            palette.frame
        }
    } else if disabled {
        palette.disabled_bg
    } else if down {
        palette.button_down
    } else {
        palette.button
    };
    let foreground = if accent {
        palette.accent_text
    } else if disabled {
        palette.icon_muted
    } else if secondary {
        palette.muted
    } else {
        palette.text
    };
    unsafe {
        // Paint the square corners back to the panel colour before the rounded fill.
        FillRect(dc, &button.rcItem, state.panel);
        fill_rounded_rect(
            dc,
            &button.rcItem,
            if secondary { state.px(8) } else { state.px(9) },
            background,
            None,
        );
        let width = button.rcItem.right - button.rcItem.left;
        let height = button.rcItem.bottom - button.rcItem.top;
        let side = state.px(ICON_SIZE).min(width).min(height).max(1);
        let left = button.rcItem.left + (width - side) / 2;
        let top = button.rcItem.top + (height - side) / 2;
        draw_icon(dc, icon, left, top, side, foreground);
        if focused {
            let mut bounds = button.rcItem;
            let inset = state.px(3);
            bounds.left += inset;
            bounds.right -= inset;
            bounds.top += inset;
            bounds.bottom -= inset;
            DrawFocusRect(dc, &bounds);
        }
    }
}

unsafe fn draw_label(
    state: &WindowState,
    dc: HDC,
    text: &str,
    mut rect: RECT,
    color: u32,
    ellipsis: bool,
) {
    unsafe {
        let previous = if state.ui_font.is_null() {
            null_mut()
        } else {
            SelectObject(dc, state.ui_font)
        };
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, color);
        let label = wide(text);
        let mut format = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
        if ellipsis {
            format |= DT_END_ELLIPSIS;
        }
        DrawTextW(dc, label.as_ptr(), -1, &mut rect, format);
        if !previous.is_null() {
            SelectObject(dc, previous);
        }
    }
}

/// Native dialog navigation (Tab/Shift+Tab) plus contextual Escape.
/// Sending is explicit so Enter may be used normally by an IME.
pub fn handle_dialog_key(message: &MSG) -> bool {
    if message.message != WM_KEYDOWN {
        return false;
    }
    unsafe {
        let root = GetAncestor(message.hwnd, GA_ROOT);
        if root.is_null()
            || GetWindowLongPtrW(root, GWLP_WNDPROC) != window_proc as *const () as isize
        {
            return false;
        }
        if let Some(state) = (GetWindowLongPtrW(root, GWLP_USERDATA) as *const WindowState).as_ref()
        {
            if message.hwnd == GetDlgItem(root, SOURCE)
                && message.wParam == KEY_RETURN
                && GetKeyState(VK_CONTROL.into()) < 0
            {
                state.toggle_source_expanded(root);
                return true;
            }
            if message.wParam == KEY_ESCAPE {
                if state.dismiss_target_list() {
                    return true;
                }
                if state.composing.get()
                    && state.can_follow.get()
                    && state.session_id.get().is_some()
                {
                    state.collapse_composer(root);
                    SetFocus(GetDlgItem(root, FOLLOW_UP));
                    return true;
                }
                SendMessageW(root, WM_CLOSE, 0, 0);
                return true;
            }
            let list = state.target_list.get();
            if !list.is_null() {
                match message.wParam {
                    0x09 => {
                        state.dismiss_target_list();
                    }
                    KEY_UP | KEY_DOWN | KEY_RETURN if message.hwnd == GetDlgItem(root, TARGET) => {
                        SendMessageW(list, WM_KEYDOWN, message.wParam, message.lParam);
                        return true;
                    }
                    _ => {}
                }
            }
        }
        message.wParam == 0x09 && IsDialogMessageW(root, message) != 0
    }
}

unsafe fn read_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    let mut buffer = vec![0; len.max(0) as usize + 1];
    let count = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..count.max(0) as usize])
}

unsafe fn set_text(hwnd: HWND, text: &str) {
    let text = text
        .replace("\r\n", "\n")
        .replace('\n', "\r\n")
        .replace('\0', "\u{fffd}");
    unsafe {
        SetWindowTextW(hwnd, wide(&text).as_ptr());
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn window_error(operation: &str) -> String {
    format!("{operation}(AI result) failed: {}", unsafe {
        GetLastError()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_popup_icon_has_a_non_empty_mask() {
        for icon in PopupIcon::ALL {
            let mask = icon_mask(icon, 18)
                .unwrap_or_else(|| panic!("failed to rasterise popup icon {icon:?}"));
            assert_eq!(mask.side, 18);
            assert_eq!(mask.alpha.len(), 18 * 18);
            assert!(
                mask.alpha.iter().any(|alpha| *alpha > 0),
                "popup icon {icon:?} rendered empty"
            );
        }
    }

    #[test]
    fn target_labels_match_language_choices() {
        assert_eq!(target_label(0), "请选择目标语言");
        assert_eq!(target_label(-1), "请选择目标语言");
        assert_eq!(target_label(1), "英语");
        assert_eq!(target_label(2), "中文");
        assert_eq!(target_label(TARGET_ROWS - 1), "阿拉伯语");
        assert_eq!(target_label(TARGET_ROWS), "请选择目标语言");
    }

    #[test]
    fn scrollbar_geometry_tracks_overflow_and_drag_mapping() {
        assert_eq!(scrollbar_geometry(100, 5, 8, 0, 24), None);
        assert_eq!(scrollbar_geometry(100, 40, 10, 0, 24), Some((0, 25)));
        assert_eq!(scrollbar_geometry(100, 40, 10, 30, 24), Some((75, 25)));
        assert_eq!(scrollbar_geometry(100, 40, 10, 99, 24), Some((75, 25)));
        assert_eq!(
            scrollbar_drag_first(100, 0, 0, 100, 25, 30),
            30,
            "dragging to the bottom reaches the final scroll position"
        );
        assert_eq!(scrollbar_drag_first(0, 0, 4, 100, 25, 30), 0);
        assert_eq!(scrollbar_drag_first(50, 5, 4, 96, 24, 24), 14);
    }

    #[test]
    fn wheel_steps_scroll_in_expected_direction() {
        assert_eq!(wheel_lines(0), 0);
        assert_eq!(wheel_lines(120), -3);
        assert_eq!(wheel_lines(-120), 3);
        assert_eq!(wheel_lines(1), -1);
    }

    #[test]
    fn insert_target_tracks_the_window_under_the_mouse_click() {
        let popup = 20 as HWND;
        let original = Some(10);
        assert_eq!(
            target_window_after_click(original, popup, null_mut()),
            original
        );
        assert_eq!(target_window_after_click(original, popup, popup), original);
        assert_eq!(
            target_window_after_click(original, popup, 30 as HWND),
            Some(30)
        );
    }

    #[test]
    #[ignore = "opens a native result popup; run explicitly on an interactive desktop"]
    fn popup_edits_source_and_output_and_reruns_with_edited_source() {
        use crate::ai::EngineConfig;
        use rustytext_core::model::ConfigFile;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let log =
            std::env::temp_dir().join(format!("rustytext-popup-rerun-{}.log", std::process::id()));
        let engine = Arc::new(AiEngine::with_config(
            Arc::new(ConfigFile::default()),
            log,
            Arc::new(|| {}),
            EngineConfig::default(),
        ));
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(std::sync::Mutex::new(String::new()));
        let hook_calls = Arc::clone(&calls);
        let hook_seen = Arc::clone(&seen);
        let rerun: RerunHook = Arc::new(move |source: &str| {
            hook_calls.fetch_add(1, Ordering::Relaxed);
            *hook_seen.lock().unwrap() = source.to_owned();
            Ok(ActionReport {
                popup_text: Some(format!("重跑结果：{source}")),
                ..Default::default()
            })
        });
        let popup = ResultPopup::open(
            ResultRequest::Text {
                text: "初始输出".into(),
                source: "初始原文".into(),
            },
            "测试动作",
            Point::new(160.0, 80.0),
            &Settings::default(),
            engine,
            None,
            None,
            Some(rerun),
            true,

        )
        .unwrap();
        assert_eq!(popup.test_source_text(), "初始原文");
        assert_eq!(popup.test_texts().1, "初始输出");
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        unsafe {
            // All editable fields are clipped to the configured round region.
            for id in [SOURCE_SINGLE, BODY, QUESTION] {
                let region = CreateRectRgn(0, 0, 0, 0);
                assert!(!region.is_null());
                assert_ne!(
                    GetWindowRgn(GetDlgItem(popup.hwnd, id), region),
                    0,
                    "editable field {id} has no round region"
                );
                assert!(
                    GetRegionData(region, 0, null_mut())
                        > (size_of::<RGNDATA>() + size_of::<RECT>()) as u32,
                    "editable field {id} region is not rounded"
                );
                DeleteObject(region);
            }
            // The collapsed source EDIT is vertically centered on the accent bar.
            let mut popup_rect = RECT::default();
            let mut single_rect = RECT::default();
            let mut body_rect = RECT::default();
            assert_ne!(GetWindowRect(popup.hwnd, &mut popup_rect), 0);
            assert_ne!(
                GetWindowRect(GetDlgItem(popup.hwnd, SOURCE_SINGLE), &mut single_rect),
                0
            );
            assert_ne!(
                GetWindowRect(GetDlgItem(popup.hwnd, BODY), &mut body_rect),
                0
            );
            let bar_center = popup_rect.top + popup.data.px(73) + popup.data.source_height() / 2;
            assert_eq!((single_rect.top + single_rect.bottom) / 2, bar_center);
            assert_eq!(
                body_rect.left, single_rect.left,
                "source and output boxes must align on the left"
            );
            assert_eq!(
                body_rect.right, single_rect.right,
                "source and output boxes must align on the right"
            );
        }

        popup.test_set_source("修改后的原文");
        assert_eq!(popup.data.source_text.borrow().as_str(), "修改后的原文");
        popup.test_rerun();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(seen.lock().unwrap().as_str(), "修改后的原文");
        assert_eq!(popup.test_texts().1, "重跑结果：修改后的原文");
        assert_eq!(popup.test_copy_text(), "重跑结果：修改后的原文");
        assert!(!popup.test_output_dirty());

        popup.test_set_body("我手动改过的输出");
        assert!(popup.test_output_dirty());
        assert_eq!(popup.test_copy_text(), "我手动改过的输出");
        assert_eq!(popup.test_texts().1, "我手动改过的输出");

        popup.test_toggle_source();
        assert!(popup.test_source_expanded());
        popup.test_toggle_source();
        assert!(!popup.test_source_expanded());
        popup.test_close();
    }

    #[test]
    #[ignore = "opens a native result popup; run explicitly on an interactive desktop"]
    fn translation_popup_toggles_and_dismisses_on_outside_press() {
        use crate::ai::EngineConfig;
        use rustytext_core::model::{ConfigFile, Prompt};

        let engine = Arc::new(AiEngine::with_config(
            Arc::new(ConfigFile::default()),
            std::env::temp_dir().join(format!("rustytext-popup-click-{}.log", std::process::id())),
            Arc::new(|| {}),
            EngineConfig::default(),
        ));
        let draft = Arc::new(PendingPrompt::test_draft(
            Prompt {
                choose_translation_target: true,
                ..Default::default()
            },
            "Translation selection",
        ));
        let popup = ResultPopup::open(
            ResultRequest::PendingPrompt(draft),
            "翻译",
            Point::new(160.0, 80.0),
            &Settings::default(),
            engine,
            None,
            None,
            None,
            true,

        )
        .unwrap();

        unsafe {
            let target = GetDlgItem(popup.hwnd, TARGET);
            SendMessageW(target, BM_CLICK, 0, 0);
            let list = popup.data.target_list.get();
            assert!(IsWindowVisible(list) != 0);

            let mut list_rect = RECT::default();
            assert_ne!(GetWindowRect(list, &mut list_rect), 0);
            popup.on_pointer_press(POINT {
                x: list_rect.left + 20,
                y: list_rect.top + 20,
            });
            assert!(popup.visible() && IsWindowVisible(list) != 0);

            SendMessageW(target, BM_CLICK, 0, 0);
            assert_eq!(IsWindowVisible(list), 0);
            assert!(popup.visible());

            assert!(popup.test_pin() && popup.pinned());
            let outside = POINT {
                x: -100000,
                y: -100000,
            };
            SendMessageW(target, BM_CLICK, 0, 0);
            assert!(IsWindowVisible(popup.data.target_list.get()) != 0);
            popup.on_pointer_press(outside);
            assert!(popup.visible() && popup.data.target_list.get().is_null());

            popup.test_pin();
            assert!(!popup.pinned());
            popup.on_pointer_press(outside);
            assert!(!popup.visible());
        }
    }

    #[test]
    #[ignore = "opens a native result popup; run explicitly on an interactive desktop"]
    fn translation_target_stays_switchable_in_footer_after_sending() {
        use crate::ai::{mock, EngineConfig};
        use rustytext_core::model::{ConfigFile, CustomProvider, Prompt};

        let server = mock::MockServer::start(vec![
            mock::MockResponse::sse(
                "data: {\"choices\":[{\"delta\":{\"content\":\"translated-en\"}}]}\n\ndata: [DONE]\n\n",
            ),
            mock::MockResponse::sse(
                "data: {\"choices\":[{\"delta\":{\"content\":\"translated-zh\"}}]}\n\ndata: [DONE]\n\n",
            ),
        ]);
        let mut config = ConfigFile::default();
        config.providers.push(CustomProvider {
            name: "mock".into(),
            base_url: server.base_url(),
            api_key: "sk-test-secret".into(),
        });
        let engine = Arc::new(AiEngine::with_config(
            Arc::new(config),
            std::env::temp_dir().join(format!(
                "rustytext-popup-translate-{}.log",
                std::process::id()
            )),
            Arc::new(|| {}),
            EngineConfig::default(),
        ));
        let draft = Arc::new(PendingPrompt::test_draft(
            Prompt {
                provider: "mock".into(),
                model: "mock-model".into(),
                choose_translation_target: true,
                ..Default::default()
            },
            "Hello",
        ));
        let mut popup = ResultPopup::open(
            ResultRequest::PendingPrompt(draft),
            "翻译",
            Point::new(160.0, 80.0),
            &Settings::default(),
            engine,
            None,
            None,
            None,
            true,

        )
        .unwrap();
        assert_ne!(
            unsafe { IsWindowVisible(GetDlgItem(popup.hwnd, TARGET)) },
            0
        );
        popup.test_choose(NATURAL_CASES[0].0);
        popup.test_translate();
        assert!(popup.data.session_id.get().is_some());
        assert_ne!(
            unsafe { IsWindowVisible(GetDlgItem(popup.hwnd, TARGET)) },
            0
        );
        assert_eq!(
            unsafe { IsWindowVisible(GetDlgItem(popup.hwnd, TRANSLATE)) },
            0
        );
        assert_ne!(unsafe { IsWindowVisible(GetDlgItem(popup.hwnd, COPY)) }, 0);
        for _ in 0..40 {
            popup.sync();
            if popup.test_texts().1 == "translated-en" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(popup.test_texts().1, "translated-en");
        let first_session = popup.data.session_id.get();
        popup.test_choose(NATURAL_CASES[1].0);
        popup.test_retranslate();
        assert_ne!(popup.data.session_id.get(), first_session);
        for _ in 0..40 {
            popup.sync();
            if popup.test_texts().1 == "translated-zh" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(popup.test_texts().1, "translated-zh");
        assert_ne!(
            unsafe { IsWindowVisible(GetDlgItem(popup.hwnd, TARGET)) },
            0
        );
        assert_eq!(
            unsafe { IsWindowVisible(GetDlgItem(popup.hwnd, TRANSLATE)) },
            0
        );
        popup.test_close();
    }

    #[test]
    #[ignore = "opens a native result popup; run explicitly on an interactive desktop"]
    fn open_result_popup_switches_theme_without_losing_its_draft() {
        use crate::ai::EngineConfig;
        use crate::theme::{apply_native, colorref};
        use rustytext_core::model::{AppearanceMode, ConfigFile, Prompt};

        fn brush_color(brush: HBRUSH) -> u32 {
            let mut info = LOGBRUSH::default();
            let count = size_of::<LOGBRUSH>() as i32;
            assert_eq!(
                unsafe { GetObjectW(brush, count, (&mut info as *mut LOGBRUSH).cast()) },
                count
            );
            info.lbColor
        }

        apply_native(AppearanceMode::Light);
        let log =
            std::env::temp_dir().join(format!("rustytext-popup-theme-{}.log", std::process::id()));
        let engine = Arc::new(AiEngine::with_config(
            Arc::new(ConfigFile::default()),
            log,
            Arc::new(|| {}),
            EngineConfig::default(),
        ));
        let draft = Arc::new(PendingPrompt::test_draft(
            Prompt {
                choose_translation_target: true,
                ..Default::default()
            },
            "Theme test selection",
        ));
        let mut popup = ResultPopup::open(
            ResultRequest::PendingPrompt(Arc::clone(&draft)),
            "Theme test",
            Point::new(160.0, 80.0),
            &Settings::default(),
            engine,
            None,
            None,
            None,
            true,
        )
        .unwrap();
        assert_eq!(brush_color(popup.data.panel), colorref(0xf3f4f6));
        assert_eq!(brush_color(popup.data.field), colorref(0xf8f9fb));

        assert!(popup.test_pin());
        let hwnd = popup.test_hwnd();
        let previous = popup.test_texts();
        apply_native(AppearanceMode::Dark);
        popup.refresh_appearance();
        assert_eq!(brush_color(popup.data.panel), colorref(0x181818));
        assert_eq!(brush_color(popup.data.field), colorref(0x1b1c1e));
        apply_native(AppearanceMode::Light);
        popup.refresh_appearance();
        assert_eq!(brush_color(popup.data.panel), colorref(0xf3f4f6));
        assert_eq!(popup.test_hwnd(), hwnd);
        assert!(popup.visible() && popup.pinned());
        assert_eq!(popup.test_texts(), previous);
        assert!(Arc::ptr_eq(
            popup.data.pending.borrow().as_ref().unwrap(),
            &draft
        ));
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop"]
    fn debug_capture_popup_screenshot() {
        use crate::ai::{AiEngine, EngineConfig};
        use rustytext_core::model::{ConfigFile, Prompt};

        #[link(name = "user32")]
        unsafe extern "system" {
            fn PrintWindow(hwnd: HWND, dc: HDC, flags: u32) -> i32;
        }

        unsafe fn save_window_bmp(hwnd: HWND, path: &std::path::Path) {
            let mut rect = RECT::default();
            assert_ne!(GetClientRect(hwnd, &mut rect), 0);
            let width = rect.right;
            let height = rect.bottom;
            let screen = GetDC(hwnd);
            assert!(!screen.is_null());
            let memory = CreateCompatibleDC(screen);
            assert!(!memory.is_null());
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: 0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = null_mut();
            let dib = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!dib.is_null() && !bits.is_null());
            let previous = SelectObject(memory, dib);
            let rendered = PrintWindow(hwnd, memory, 1);
            assert_ne!(rendered, 0, "PrintWindow failed for popup capture");
            GdiFlush();
            let mut pixels = vec![0u8; (width * height * 4) as usize];
            std::ptr::copy_nonoverlapping(bits as *const u8, pixels.as_mut_ptr(), pixels.len());
            for px in pixels.chunks_exact_mut(4) {
                px[3] = 255;
            }
            let mut out = Vec::with_capacity(54 + pixels.len());
            out.extend_from_slice(b"BM");
            out.extend_from_slice(&((54 + pixels.len()) as u32).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&54u32.to_le_bytes());
            out.extend_from_slice(&40u32.to_le_bytes());
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&32u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            for row in (0..height).rev() {
                let start = (row * width * 4) as usize;
                out.extend_from_slice(&pixels[start..start + (width * 4) as usize]);
            }
            SelectObject(memory, previous);
            DeleteObject(dib as HGDIOBJ);
            DeleteDC(memory);
            ReleaseDC(hwnd, screen);
            std::fs::write(path, out).unwrap();
        }

        unsafe fn paint_now(hwnd: HWND) {
            RedrawWindow(
                hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
            );
        }

        let log =
            std::env::temp_dir().join(format!("rustytext-popup-shot-{}.log", std::process::id()));
        let engine = Arc::new(AiEngine::with_config(
            Arc::new(ConfigFile::default()),
            log.clone(),
            Arc::new(|| {}),
            EngineConfig::default(),
        ));
        let prompt = Prompt {
            id: "翻译".into(),
            provider: "mock".into(),
            model: "mock-model".into(),
            choose_translation_target: true,
            ..Default::default()
        };
        let selection = (1..=24)
            .map(|i| {
                format!("这是用于检查正文滚动条的第 {i:02} 行翻译原文，长度足够形成多行滚动内容。")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let draft = Arc::new(PendingPrompt::test_draft(prompt, &selection));
        let settings = Settings::default();
        let anchor = Point::new(160.0, 80.0);
        let popup = ResultPopup::open(
            ResultRequest::PendingPrompt(draft),
            "翻译",
            anchor,
            &settings,
            Arc::clone(&engine),
            None,
            None,
            None,
            true,

        )
        .unwrap();
        if unsafe { IsWindowVisible(popup.test_hwnd()) } == 0 {
            panic!("result popup is not visible after opening");
        }
        if unsafe { GetWindowLongPtrW(popup.test_hwnd(), GWL_EXSTYLE) } & WS_EX_TOPMOST as isize
            == 0
        {
            panic!("result popup did not enter the topmost z-order");
        }
        unsafe {
            paint_now(popup.test_hwnd());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        let screenshot_dir = std::env::temp_dir();
        let path1 = screenshot_dir.join("rustytext-popup-shot-pending.bmp");
        unsafe {
            save_window_bmp(popup.test_hwnd(), &path1);
        }
        unsafe {
            let target = GetDlgItem(popup.test_hwnd(), TARGET);
            SendMessageW(
                popup.test_hwnd(),
                WM_COMMAND,
                TARGET as WPARAM | (BN_CLICKED as WPARAM) << 16,
                target as LPARAM,
            );
            std::thread::sleep(std::time::Duration::from_millis(150));
            let list = popup.data.target_list.get();
            assert!(!list.is_null() && IsWindowVisible(list) != 0);
            UpdateWindow(list);
            paint_now(list);
            let path2 = screenshot_dir.join("rustytext-popup-shot-dropdown.bmp");
            save_window_bmp(list, &path2);

            let mut message = MSG::default();
            SendMessageW(list, WM_KEYDOWN, KEY_ESCAPE, 0);
            assert_ne!(
                PeekMessageW(
                    &mut message,
                    list,
                    WM_TARGET_DISMISS,
                    WM_TARGET_DISMISS,
                    PM_REMOVE
                ),
                0
            );
            DispatchMessageW(&message);
            assert!(popup.data.target_list.get().is_null());
            assert_eq!(popup.data.target.get(), 0);
            assert_eq!(IsWindowEnabled(GetDlgItem(popup.hwnd, TRANSLATE)), 0);

            popup.test_command(TARGET, BN_CLICKED);
            let list = popup.data.target_list.get();
            assert!(!list.is_null());
            SendMessageW(list, WM_KEYDOWN, KEY_DOWN, 0);
            SendMessageW(list, WM_KEYDOWN, KEY_RETURN, 0);
            assert_ne!(
                PeekMessageW(
                    &mut message,
                    list,
                    WM_TARGET_DISMISS,
                    WM_TARGET_DISMISS,
                    PM_REMOVE
                ),
                0
            );
            DispatchMessageW(&message);
            assert!(popup.data.target_list.get().is_null());
            assert_eq!(read_text(target), "英语");
            assert_ne!(IsWindowEnabled(GetDlgItem(popup.hwnd, TRANSLATE)), 0);
            assert!(popup.data.session_id.get().is_none());

            popup.test_set_source(&selection);
            popup.test_toggle_source();
            assert!(popup.test_source_expanded());
            let source = GetDlgItem(popup.hwnd, SOURCE);
            assert_eq!(read_text(source), selection.replace('\n', "\r\n"));
            assert_ne!(IsWindowVisible(GetDlgItem(popup.hwnd, SOURCE_TOGGLE)), 0);
            let first = SendMessageW(source, EM_GETFIRSTVISIBLELINE, 0, 0);
            SendMessageW(source, WM_MOUSEWHEEL, (-120i16 as u16 as WPARAM) << 16, 0);
            assert!(SendMessageW(source, EM_GETFIRSTVISIBLELINE, 0, 0) > first);
        }
        eprintln!("saved screenshots under target/");
        drop(popup);
        engine.shutdown();
        let _ = std::fs::remove_file(log);
    }
}
