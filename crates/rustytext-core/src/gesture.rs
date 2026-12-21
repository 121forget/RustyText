// SPDX-License-Identifier: GPL-3.0-or-later
// Portions originate from TextGO (Xylitol and contributors).
// Adapted for RustyText in December 2026. See the repository's NOTICE.md.

//! Pure mouse-gesture state machine ported from
//! `src-tauri/src/handlers/mouse.rs` (commit 91d940e).
//!
//! The platform hook callback must stay lightweight: it feeds decoded input
//! into this state machine, which only does arithmetic and returns gesture
//! signals. Timed outputs (long press, delayed double click with triple-click
//! registration) are emitted through [`GestureDetector::poll`], driven by the
//! hook thread's message loop.
//!
//! Behavior preserved from the reference:
//! - drag requires Euclidean movement `>= 8 px` from the left-press position;
//!   the gesture fires on release only when the press or release cursor is
//!   an I-beam (or cursor checking is disabled);
//! - consecutive clicks need `< 3 px` displacement and `< 500 ms` interval;
//! - click count is recorded on release; double click fires immediately unless
//!   a triple-click shortcut group is registered, in which case it waits
//!   500 ms and is cancelled by a timely third press (which then yields a
//!   triple click on release) or by other input (`key`, `wheel`, other button);
//! - a valid I-beam press with long press enabled emits `LongPress` after the
//!   configured duration; dragging, releasing, pausing or a new press cancel it;
//! - own synthetic input carrying `dwExtraInfo == INJECTED_INPUT_TAG` is
//!   ignored by the caller (see [`is_injected_extra_info`]).

use crate::constants::{
    DBCLICK_SHORTCUT, DRAG_SHORTCUT, INJECTED_INPUT_TAG, LONG_PRESS_SHORTCUT, SHIFT_CLICK_SHORTCUT,
    TRIPLE_CLICK_SHORTCUT,
};

/// Minimum pointer travel from the press position to count as a drag.
pub const MIN_DRAG_DISTANCE: f64 = 8.0;
/// Maximum distance between consecutive clicks of a double/triple click.
pub const MAX_DBCLICK_DISTANCE: f64 = 3.0;
/// Maximum interval between consecutive clicks, in milliseconds.
pub const MAX_DBCLICK_INTERVAL_MS: u64 = 500;
/// Reference UI default for the long press threshold (`stores.svelte.ts`).
pub const DEFAULT_LONG_PRESS_MS: u64 = 1000;

/// Screen position in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// Euclidean distance between two points (matches the reference helper).
pub fn distance(a: Point, b: Point) -> f64 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

/// True when `extra_info` belongs to TextGO's own synthetic input and must be
/// ignored by hooks (our clipboard fallback attaches this tag to Ctrl+C).
pub fn is_injected_extra_info(extra_info: usize) -> bool {
    extra_info == INJECTED_INPUT_TAG
}

/// The five mouse gestures recognised by the reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GestureKind {
    Drag,
    DoubleClick,
    TripleClick,
    ShiftClick,
    LongPress,
}

impl GestureKind {
    /// Shortcut group key used by the reference and by this port.
    pub fn shortcut(self) -> &'static str {
        match self {
            Self::Drag => DRAG_SHORTCUT,
            Self::DoubleClick => DBCLICK_SHORTCUT,
            Self::TripleClick => TRIPLE_CLICK_SHORTCUT,
            Self::ShiftClick => SHIFT_CLICK_SHORTCUT,
            Self::LongPress => LONG_PRESS_SHORTCUT,
        }
    }

    /// Stable log/diagnostic code (never contains selection text).
    pub fn code(self) -> &'static str {
        match self {
            Self::Drag => "drag",
            Self::DoubleClick => "double_click",
            Self::TripleClick => "triple_click",
            Self::ShiftClick => "shift_click",
            Self::LongPress => "long_press",
        }
    }

    /// Dense 1-based index used in atomic diagnostic slots (`0` = none).
    pub fn index(self) -> u8 {
        match self {
            Self::Drag => 1,
            Self::DoubleClick => 2,
            Self::TripleClick => 3,
            Self::ShiftClick => 4,
            Self::LongPress => 5,
        }
    }

    pub fn from_index(index: u8) -> Option<Self> {
        match index {
            1 => Some(Self::Drag),
            2 => Some(Self::DoubleClick),
            3 => Some(Self::TripleClick),
            4 => Some(Self::ShiftClick),
            5 => Some(Self::LongPress),
            _ => None,
        }
    }
}

/// Configuration that influences gesture detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GestureConfig {
    /// `shortcuts` contains the triple-click group (`set_triple_click_registered`).
    pub triple_click_registered: bool,
    pub long_press_enabled: bool,
    pub long_press_duration_ms: u64,
}

impl Default for GestureConfig {
    fn default() -> Self {
        Self {
            triple_click_registered: false,
            long_press_enabled: false,
            long_press_duration_ms: DEFAULT_LONG_PRESS_MS,
        }
    }
}

/// A detected gesture. `at_ms` is the detector clock time of emission;
/// `position` is the screen position at release (or the press position for a
/// long press).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GestureSignal {
    pub kind: GestureKind,
    pub at_ms: u64,
    pub position: Point,
}

impl GestureSignal {
    fn new(kind: GestureKind, at_ms: u64, position: Point) -> Self {
        Self {
            kind,
            at_ms,
            position,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Click {
    at_ms: u64,
    pos: Point,
    valid_cursor: bool,
    count: u8,
    third_pressed: bool,
    epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PendingDouble {
    epoch: u64,
    due_ms: u64,
    position: Point,
}

/// Deterministic gesture detector. All methods are non-blocking and allocate
/// nothing; callers provide a monotonic millisecond clock.
#[derive(Clone, Debug)]
pub struct GestureDetector {
    config: GestureConfig,
    paused: bool,
    epoch: u64,
    last_click: Option<Click>,
    drag_origin: Option<Point>,
    dragging: bool,
    press_valid_cursor: bool,
    shift_pressed: bool,
    long_press_epoch: u64,
    long_press_deadline: Option<(u64, Point)>,
    long_press_triggered: bool,
    pending_double: Option<PendingDouble>,
}

impl Default for GestureDetector {
    fn default() -> Self {
        Self::new(GestureConfig::default())
    }
}

impl GestureDetector {
    pub fn new(config: GestureConfig) -> Self {
        Self {
            config,
            paused: false,
            epoch: 0,
            last_click: None,
            drag_origin: None,
            dragging: false,
            press_valid_cursor: false,
            shift_pressed: false,
            long_press_epoch: 0,
            long_press_deadline: None,
            long_press_triggered: false,
            pending_double: None,
        }
    }

    pub fn config(&self) -> GestureConfig {
        self.config
    }

    /// Applies new configuration. Changing the triple-click registration bumps
    /// the click epoch like `set_triple_click_registered`, so pending sequences
    /// and delayed double clicks from the old mode do not fire.
    pub fn set_config(&mut self, config: GestureConfig) {
        if self.config.triple_click_registered != config.triple_click_registered {
            self.epoch = self.epoch.wrapping_add(1);
            self.pending_double = None;
        }
        self.config = config;
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Pausing (shortcut handling suspended/disabled) suppresses all gesture
    /// input. Entering the paused state clears transient press state and
    /// pending clicks, like the reference cancellation on suspend.
    pub fn set_paused(&mut self, paused: bool) {
        if paused && !self.paused {
            if self.config.triple_click_registered {
                self.cancel_pending_click(true);
            }
            self.pending_double = None;
            self.drag_origin = None;
            self.dragging = false;
            self.long_press_deadline = None;
            self.long_press_triggered = false;
            self.long_press_epoch = self.long_press_epoch.wrapping_add(1);
        }
        self.paused = paused;
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    pub fn shift_pressed(&self) -> bool {
        self.shift_pressed
    }

    pub fn last_click_count(&self) -> u8 {
        self.last_click.map(|click| click.count).unwrap_or(0)
    }

    /// Synchronises the physical shift state without producing gesture input
    /// (used by the hook thread while handling is paused).
    pub fn set_shift_pressed(&mut self, pressed: bool) {
        self.shift_pressed = pressed;
    }

    /// Earliest pending timer deadline, if any. The hook thread uses this to
    /// compute its message-wait timeout.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        if self.paused {
            return None;
        }
        match (self.long_press_deadline, self.pending_double) {
            (Some((a, _)), Some(p)) => Some(a.min(p.due_ms)),
            (Some((a, _)), None) => Some(a),
            (None, Some(p)) => Some(p.due_ms),
            (None, None) => None,
        }
    }

    /// Feeds a left-button press. `i_beam_cursor` must already include the
    /// "cursor check disabled => always true" policy.
    pub fn on_left_press(
        &mut self,
        now_ms: u64,
        pos: Point,
        i_beam_cursor: bool,
    ) -> Option<GestureSignal> {
        if self.gate_paused() {
            return None;
        }
        // Cancel any delayed double click; keep click sequence for triple detection.
        self.cancel_pending_click(false);
        self.record_third_press(now_ms, pos);
        self.drag_origin = Some(pos);
        self.dragging = false;
        self.press_valid_cursor = i_beam_cursor;
        self.long_press_triggered = false;
        self.long_press_epoch = self.long_press_epoch.wrapping_add(1);
        self.long_press_deadline = if i_beam_cursor && self.config.long_press_enabled {
            Some((
                now_ms.saturating_add(self.config.long_press_duration_ms),
                pos,
            ))
        } else {
            None
        };
        None
    }

    /// Feeds pointer movement.
    pub fn on_mouse_move(&mut self, _now_ms: u64, pos: Point) -> Option<GestureSignal> {
        if self.gate_paused() {
            return None;
        }
        if let Some(origin) = self.drag_origin {
            if distance(pos, origin) >= MIN_DRAG_DISTANCE {
                self.dragging = true;
                // Dragging invalidates a pending long press.
                self.long_press_epoch = self.long_press_epoch.wrapping_add(1);
                self.long_press_deadline = None;
            }
        }
        None
    }

    /// Feeds a left-button release. `i_beam_cursor` is evaluated at release
    /// (the reference combines it with the press-time cursor validity).
    pub fn on_left_release(
        &mut self,
        now_ms: u64,
        pos: Point,
        i_beam_cursor: bool,
    ) -> Option<GestureSignal> {
        if self.gate_paused() {
            return None;
        }
        // Any release invalidates a long press timer.
        self.long_press_epoch = self.long_press_epoch.wrapping_add(1);
        self.long_press_deadline = None;
        self.drag_origin = None;

        let triple = self.config.triple_click_registered;
        if triple && (self.long_press_triggered || self.dragging || self.shift_pressed) {
            self.cancel_pending_click(true);
        }

        if self.long_press_triggered {
            self.long_press_triggered = false;
            self.dragging = false;
            return None;
        }

        let valid_cursor = self.press_valid_cursor || i_beam_cursor;

        if self.dragging {
            self.dragging = false;
            return if valid_cursor {
                Some(GestureSignal::new(GestureKind::Drag, now_ms, pos))
            } else {
                None
            };
        }

        if self.shift_pressed {
            return if valid_cursor {
                Some(GestureSignal::new(GestureKind::ShiftClick, now_ms, pos))
            } else {
                None
            };
        }

        let (count, epoch) = self.record_click(now_ms, pos, valid_cursor, triple);
        match count {
            2 if triple => {
                self.pending_double = Some(PendingDouble {
                    epoch,
                    due_ms: now_ms.saturating_add(MAX_DBCLICK_INTERVAL_MS),
                    position: pos,
                });
                None
            }
            2 => Some(GestureSignal::new(GestureKind::DoubleClick, now_ms, pos)),
            3 => Some(GestureSignal::new(GestureKind::TripleClick, now_ms, pos)),
            _ => None,
        }
    }

    /// Any non-shift key press. Cancels a delayed double click / click sequence
    /// when triple-click detection is active, as the reference does on KeyPress.
    pub fn on_key_press(&mut self, is_shift: bool) -> Option<GestureSignal> {
        if self.gate_paused() {
            return None;
        }
        if self.config.triple_click_registered {
            self.cancel_pending_click(true);
        }
        if is_shift {
            self.shift_pressed = true;
        }
        None
    }

    /// Shift key release. Non-shift key releases do not affect gesture state.
    pub fn on_shift_release(&mut self) -> Option<GestureSignal> {
        if self.gate_paused() {
            return None;
        }
        self.shift_pressed = false;
        None
    }

    /// Mouse wheel. Cancels pending sequences when triple-click is registered.
    pub fn on_wheel(&mut self) -> Option<GestureSignal> {
        if self.gate_paused() {
            return None;
        }
        if self.config.triple_click_registered {
            self.cancel_pending_click(true);
        }
        None
    }

    /// A non-left mouse button press. Cancels pending sequences when
    /// triple-click is registered.
    pub fn on_other_button_press(&mut self) -> Option<GestureSignal> {
        if self.gate_paused() {
            return None;
        }
        if self.config.triple_click_registered {
            self.cancel_pending_click(true);
        }
        None
    }

    /// Emits timed gestures whose deadline has been reached. Returns at most
    /// one signal per call; call again if `next_deadline_ms` is still due.
    pub fn poll(&mut self, now_ms: u64) -> Option<GestureSignal> {
        if self.paused {
            return None;
        }
        if let Some((due_ms, position)) = self.long_press_deadline {
            if now_ms >= due_ms {
                self.long_press_deadline = None;
                self.long_press_triggered = true;
                return Some(GestureSignal::new(GestureKind::LongPress, now_ms, position));
            }
        }
        if let Some(pending) = self.pending_double {
            if now_ms >= pending.due_ms {
                self.pending_double = None;
                if self.config.triple_click_registered && pending.epoch == self.epoch {
                    self.epoch = self.epoch.wrapping_add(1);
                    return Some(GestureSignal::new(
                        GestureKind::DoubleClick,
                        now_ms,
                        pending.position,
                    ));
                }
            }
        }
        None
    }

    fn gate_paused(&mut self) -> bool {
        if self.paused {
            if self.config.triple_click_registered {
                self.cancel_pending_click(true);
            }
            return true;
        }
        false
    }

    /// Port of `record_third_press`: decides whether the current press is a
    /// timely third press for the recorded second click.
    fn record_third_press(&mut self, now_ms: u64, pos: Point) {
        if let Some(click) = self.last_click.as_mut() {
            let timely = click.count == 2
                && now_ms
                    .checked_sub(click.at_ms)
                    .is_some_and(|delta| delta < MAX_DBCLICK_INTERVAL_MS);
            click.third_pressed = timely && distance(pos, click.pos) < MAX_DBCLICK_DISTANCE;
        }
    }

    /// Port of `record_click`. Records the release and returns the click count
    /// and the epoch to use for a delayed double-click dispatch.
    fn record_click(
        &mut self,
        now_ms: u64,
        pos: Point,
        valid_cursor: bool,
        triple_click_registered: bool,
    ) -> (u8, u64) {
        let epoch = self.epoch;
        let mut click = Click {
            at_ms: now_ms,
            pos,
            valid_cursor,
            count: 1,
            third_pressed: false,
            epoch,
        };
        if let Some(last) = self.last_click {
            let valid_interval = if last.count == 2 {
                last.third_pressed
            } else {
                now_ms
                    .checked_sub(last.at_ms)
                    .is_some_and(|delta| delta < MAX_DBCLICK_INTERVAL_MS)
            };
            if last.epoch == epoch
                && (valid_cursor || last.valid_cursor)
                && valid_interval
                && distance(pos, last.pos) < MAX_DBCLICK_DISTANCE
            {
                click.count = last.count + 1;
                click.valid_cursor |= last.valid_cursor;
            }
        }
        self.last_click = if click.count == 3 || (click.count == 2 && !triple_click_registered) {
            None
        } else {
            Some(click)
        };
        (click.count, epoch)
    }

    /// Port of `cancel_pending_click`: always bumps the epoch (invalidating a
    /// delayed double click); keeps the click sequence with the new epoch when
    /// `reset_sequence` is false, otherwise clears it.
    fn cancel_pending_click(&mut self, reset_sequence: bool) {
        let old_epoch = self.epoch;
        self.epoch = old_epoch.wrapping_add(1);
        self.pending_double = None;
        self.last_click = self
            .last_click
            .filter(|click| !reset_sequence && click.epoch == old_epoch)
            .map(|mut click| {
                click.epoch = old_epoch.wrapping_add(1);
                click
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64, y: f64) -> Point {
        Point::new(x, y)
    }

    fn config_triple() -> GestureConfig {
        GestureConfig {
            triple_click_registered: true,
            ..GestureConfig::default()
        }
    }

    #[test]
    fn drag_requires_eight_pixels_and_valid_cursor() {
        // Distance below 8 px does not drag.
        let mut det = GestureDetector::default();
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_mouse_move(10, p(17.9, 10.0));
        assert!(!det.is_dragging());
        let ev = det.on_left_release(20, p(17.9, 10.0), true);
        assert!(ev.is_none());

        // Exactly 8 px starts dragging (Euclidean distance, not per-axis).
        let mut det = GestureDetector::default();
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_mouse_move(10, p(10.0, 18.0));
        assert!(det.is_dragging());
        let ev = det.on_left_release(20, p(10.0, 18.0), true).unwrap();
        assert_eq!(ev.kind, GestureKind::Drag);
        assert_eq!(ev.kind.shortcut(), DRAG_SHORTCUT);
        assert_eq!(ev.position, p(10.0, 18.0));
        assert_eq!(ev.at_ms, 20);

        // Diagonal movement uses sqrt(dx^2 + dy^2): (6, 6) is > 8 px,
        // (5.6, 5.6) is < 8 px.
        let mut det = GestureDetector::default();
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_mouse_move(10, p(15.6, 15.6));
        assert!(!det.is_dragging());
        det.on_mouse_move(11, p(16.0, 16.0));
        assert!(det.is_dragging());
        assert_eq!(
            det.on_left_release(20, p(16.0, 16.0), true).unwrap().kind,
            GestureKind::Drag
        );

        // Invalid cursor on both press and release suppresses the drag.
        let mut det = GestureDetector::default();
        det.on_left_press(0, p(10.0, 10.0), false);
        det.on_mouse_move(10, p(30.0, 10.0));
        assert!(det.on_left_release(20, p(30.0, 10.0), false).is_none());

        // A valid cursor at press-only or release-only is sufficient.
        for (press_valid, release_valid) in [(true, false), (false, true)] {
            let mut det = GestureDetector::default();
            det.on_left_press(0, p(10.0, 10.0), press_valid);
            det.on_mouse_move(10, p(30.0, 10.0));
            assert_eq!(
                det.on_left_release(20, p(30.0, 10.0), release_valid)
                    .unwrap()
                    .kind,
                GestureKind::Drag
            );
        }
    }

    #[test]
    fn double_click_boundaries_interval_distance_and_cursor() {
        // Reference matrix: (interval ms, x offset, valid cursor, expected count).
        for (interval, offset, valid, expected) in [
            (100, 0.0, true, 2),
            (499, 2.0, true, 2),
            (500, 0.0, true, 1),
            (100, 3.0, true, 1),
            (100, 0.0, false, 1),
        ] {
            let mut det = GestureDetector::default();
            let mut last = None;
            let mut count = 0;
            for i in 1..=2u64 {
                let t = i * interval;
                let pos = p(10.0 + (i as f64) * offset, 10.0);
                det.on_left_press(t - 10, pos, valid);
                last = det.on_left_release(t, pos, valid);
                count = det.last_click_count();
            }
            if expected == 2 {
                assert_eq!(last.map(|s| s.kind), Some(GestureKind::DoubleClick));
            } else {
                assert!(last.is_none());
                assert_eq!(count, 1);
            }
        }

        // Cursor validity is ORed across the two clicks.
        let mut det = GestureDetector::default();
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_left_release(100, p(10.0, 10.0), false);
        det.on_left_press(150, p(10.0, 10.0), false);
        let ev = det.on_left_release(200, p(10.0, 10.0), false).unwrap();
        assert_eq!(ev.kind, GestureKind::DoubleClick);
        // Double click without triple registration resets the sequence.
        assert_eq!(det.last_click_count(), 0);
    }

    #[test]
    fn double_click_requires_same_epoch_and_starts_over_after_overlap() {
        let mut det = GestureDetector::default();
        det.on_left_press(0, p(5.0, 5.0), true);
        let first = det.on_left_release(100, p(5.0, 5.0), true);
        assert!(first.is_none());
        assert_eq!(det.last_click_count(), 1);

        // Exactly 500 ms later is a new single click.
        det.on_left_press(590, p(5.0, 5.0), true);
        let second = det.on_left_release(600, p(5.0, 5.0), true);
        assert!(second.is_none());
        assert_eq!(det.last_click_count(), 1);
    }

    #[test]
    fn triple_click_delays_double_until_timeout() {
        let mut det = GestureDetector::new(config_triple());
        det.on_left_press(0, p(10.0, 10.0), true);
        assert!(det.on_left_release(100, p(10.0, 10.0), true).is_none());
        det.on_left_press(200, p(10.0, 10.0), true);
        assert!(det.on_left_release(300, p(10.0, 10.0), true).is_none());
        assert_eq!(det.last_click_count(), 2);
        assert_eq!(det.next_deadline_ms(), Some(800));
        assert!(det.poll(799).is_none());
        let ev = det.poll(800).unwrap();
        assert_eq!(ev.kind, GestureKind::DoubleClick);
        assert_eq!(ev.position, p(10.0, 10.0));
        // Delayed dispatch happens only once and advances the epoch.
        assert!(det.poll(800).is_none());
        assert!(det.poll(2000).is_none());
        // Following click starts a fresh sequence.
        det.on_left_press(2100, p(10.0, 10.0), true);
        assert!(det.on_left_release(2200, p(10.0, 10.0), true).is_none());
        assert_eq!(det.last_click_count(), 1);
    }

    #[test]
    fn triple_click_requires_timely_and_near_third_press() {
        // (press after second release, press offset, release offset, expected)
        for (press_ms, press_offset, release_offset, expected) in [
            (450u64, 0.0, 0.0, 3u8),
            (499, 0.0, 0.0, 3),
            (500, 0.0, 0.0, 1),
            (501, 0.0, 0.0, 1),
            (450, 3.0, 0.0, 1),
            (450, 0.0, 3.0, 1),
            (450, 2.9, 2.9, 3),
        ] {
            let mut det = GestureDetector::new(config_triple());
            det.on_left_press(0, p(10.0, 10.0), true);
            det.on_left_release(100, p(10.0, 10.0), true);
            det.on_left_press(150, p(10.0, 10.0), true);
            let second_release = 200u64;
            assert!(det
                .on_left_release(second_release, p(10.0, 10.0), true)
                .is_none());
            assert_eq!(det.next_deadline_ms(), Some(700));

            // Third press cancels the pending double click.
            det.on_left_press(
                second_release + press_ms,
                p(10.0 + press_offset, 10.0),
                true,
            );
            assert!(det.poll(second_release + 600).is_none());
            assert!(det.poll(second_release + 5000).is_none());

            let ev =
                det.on_left_release(second_release + 550, p(10.0 + release_offset, 10.0), true);
            if expected == 3 {
                assert_eq!(ev.unwrap().kind, GestureKind::TripleClick);
                assert_eq!(det.last_click_count(), 0);
            } else {
                assert!(ev.is_none());
                assert_eq!(det.last_click_count(), 1);
            }
        }
    }

    #[test]
    fn triple_click_selection_itself() {
        let mut det = GestureDetector::new(config_triple());
        let mut kinds = Vec::new();
        det.on_left_press(0, p(10.0, 10.0), true);
        kinds.push(det.on_left_release(100, p(10.0, 10.0), true));
        det.on_left_press(200, p(10.0, 10.0), true);
        kinds.push(det.on_left_release(300, p(10.0, 10.0), true));
        // Third press within 500 ms cancels the delayed double click.
        det.on_left_press(400, p(10.0, 10.0), true);
        kinds.push(det.poll(900));
        kinds.push(det.on_left_release(1000, p(10.0, 10.0), true));
        assert!(kinds[0].is_none());
        assert!(kinds[1].is_none());
        assert!(kinds[2].is_none());
        assert_eq!(kinds[3].unwrap().kind, GestureKind::TripleClick);
    }

    #[test]
    fn triple_click_registered_third_release_after_interval_still_counts() {
        // Timely third press at +450 ms, late release at +600 ms.
        let mut det = GestureDetector::new(config_triple());
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_left_release(100, p(10.0, 10.0), true);
        det.on_left_press(200, p(10.0, 10.0), true);
        assert!(det.on_left_release(300, p(10.0, 10.0), true).is_none());
        det.on_left_press(750, p(10.0, 10.0), true);
        assert!(det.poll(800).is_none());
        let ev = det.on_left_release(900, p(10.0, 10.0), true).unwrap();
        assert_eq!(ev.kind, GestureKind::TripleClick);
    }

    #[test]
    fn cancellations_reset_or_cancel_pending_double_click() {
        // Any key press, wheel and other button press cancel pending sequences
        // only while triple-click detection is registered.
        for cancel in [0u8, 1, 2] {
            // 0 = key, 1 = wheel, 2 = other button
            let mut det = GestureDetector::new(config_triple());
            det.on_left_press(0, p(10.0, 10.0), true);
            det.on_left_release(100, p(10.0, 10.0), true);
            det.on_left_press(150, p(10.0, 10.0), true);
            assert!(det.on_left_release(200, p(10.0, 10.0), true).is_none());
            match cancel {
                0 => {
                    det.on_key_press(false);
                }
                1 => {
                    det.on_wheel();
                }
                _ => {
                    det.on_other_button_press();
                }
            }
            assert!(det.poll(700).is_none());
            // Sequence is cleared: next click is a single click.
            det.on_left_press(800, p(10.0, 10.0), true);
            assert!(det.on_left_release(850, p(10.0, 10.0), true).is_none());
            assert_eq!(det.last_click_count(), 1);
        }

        // Without triple registration, another input does not affect the next click.
        let mut det = GestureDetector::default();
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_left_release(100, p(10.0, 10.0), true);
        assert_eq!(det.last_click_count(), 1);
        det.on_wheel();
        det.on_left_press(150, p(10.0, 10.0), true);
        let ev = det.on_left_release(200, p(10.0, 10.0), true).unwrap();
        assert_eq!(ev.kind, GestureKind::DoubleClick);

        // A new press preserves the click sequence for triple detection while
        // cancelling the delayed double click.
        let mut det = GestureDetector::new(config_triple());
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_left_release(100, p(10.0, 10.0), true);
        det.on_left_press(200, p(10.0, 10.0), true);
        assert!(det.on_left_release(300, p(10.0, 10.0), true).is_none());
        det.on_left_press(400, p(10.0, 10.0), true);
        assert!(det.poll(1000).is_none());
        assert_ne!(det.last_click_count(), 0);
    }

    #[test]
    fn shift_click_requires_shift_and_valid_cursor() {
        let mut det = GestureDetector::default();
        det.on_key_press(true);
        assert!(det.shift_pressed());
        det.on_left_press(0, p(10.0, 10.0), true);
        let ev = det.on_left_release(50, p(10.0, 10.0), true).unwrap();
        assert_eq!(ev.kind, GestureKind::ShiftClick);
        assert_eq!(ev.kind.shortcut(), SHIFT_CLICK_SHORTCUT);
        assert_eq!(det.last_click_count(), 0);

        // Invalid cursor suppresses the shift click; release still resets.
        det.set_shift_pressed(false);
        det.on_key_press(true);
        det.on_left_press(100, p(10.0, 10.0), false);
        assert!(det.on_left_release(150, p(10.0, 10.0), false).is_none());

        // Shift released before the click becomes a normal click.
        det.set_shift_pressed(false);
        det.on_left_press(200, p(10.0, 10.0), true);
        let ev = det.on_left_release(250, p(10.0, 10.0), true);
        assert!(ev.is_none());
        assert_eq!(det.last_click_count(), 1);

        // Dragging takes precedence over shift click.
        let mut det = GestureDetector::default();
        det.on_key_press(true);
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_mouse_move(10, p(30.0, 10.0));
        assert_eq!(
            det.on_left_release(20, p(30.0, 10.0), true).unwrap().kind,
            GestureKind::Drag
        );
        assert!(det.shift_pressed()); // shift state preserved until key release
    }

    #[test]
    fn long_press_fires_once_and_is_cancelled_by_release_drag_or_invalid_cursor() {
        let cfg = GestureConfig {
            long_press_enabled: true,
            long_press_duration_ms: 1000,
            ..GestureConfig::default()
        };
        let mut det = GestureDetector::new(cfg);
        det.on_left_press(0, p(10.0, 10.0), true);
        assert_eq!(det.next_deadline_ms(), Some(1000));
        assert!(det.poll(999).is_none());
        let ev = det.poll(1000).unwrap();
        assert_eq!(ev.kind, GestureKind::LongPress);
        assert_eq!(ev.kind.shortcut(), LONG_PRESS_SHORTCUT);
        assert_eq!(ev.position, p(10.0, 10.0));
        assert!(det.poll(1001).is_none());
        // Release after a triggered long press produces no click/drag.
        det.on_mouse_move(1100, p(40.0, 10.0));
        assert!(det.on_left_release(1200, p(40.0, 10.0), true).is_none());

        // Release before the deadline cancels the timer.
        let mut det = GestureDetector::new(cfg);
        det.on_left_press(0, p(10.0, 10.0), true);
        assert!(det.on_left_release(900, p(10.0, 10.0), true).is_none());
        assert!(det.poll(2000).is_none());
        assert_eq!(det.last_click_count(), 1);

        // Dragging cancels the timer.
        let mut det = GestureDetector::new(cfg);
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_mouse_move(100, p(18.0, 10.0));
        assert_eq!(det.next_deadline_ms(), None);
        assert!(det.poll(2000).is_none());

        // A non-I-beam press never arms the timer.
        let mut det = GestureDetector::new(cfg);
        det.on_left_press(0, p(10.0, 10.0), false);
        assert_eq!(det.next_deadline_ms(), None);
        assert!(det.poll(5000).is_none());

        // Disabled long press never emits.
        let mut det = GestureDetector::new(GestureConfig {
            long_press_enabled: false,
            long_press_duration_ms: 100,
            ..GestureConfig::default()
        });
        det.on_left_press(0, p(10.0, 10.0), true);
        assert_eq!(det.next_deadline_ms(), None);
        assert!(det.poll(1000).is_none());
    }

    #[test]
    fn long_press_release_resets_triple_click_pending_sequence() {
        let cfg = GestureConfig {
            triple_click_registered: true,
            long_press_enabled: true,
            long_press_duration_ms: 500,
        };
        let mut det = GestureDetector::new(cfg);
        // Two clicks arm the pending double click.
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_left_release(50, p(10.0, 10.0), true);
        det.on_left_press(100, p(10.0, 10.0), true);
        assert!(det.on_left_release(150, p(10.0, 10.0), true).is_none());
        // Third press held long enough to trigger LongPress.
        det.on_left_press(200, p(10.0, 10.0), true);
        assert_eq!(det.poll(700).unwrap().kind, GestureKind::LongPress);
        assert!(det.poll(1000).is_none());
        // Long press release cancels the pending double click and yields no click.
        assert!(det.on_left_release(900, p(10.0, 10.0), true).is_none());
        assert!(det.poll(2000).is_none());
    }

    #[test]
    fn paused_state_ignores_input_and_clears_armed_timers() {
        let cfg = GestureConfig {
            triple_click_registered: true,
            long_press_enabled: true,
            long_press_duration_ms: 100,
        };
        let mut det = GestureDetector::new(cfg);
        det.on_left_press(0, p(10.0, 10.0), true);
        det.set_paused(true);
        assert!(det.is_paused());
        assert_eq!(det.next_deadline_ms(), None);
        assert!(det.poll(1000).is_none());
        // Inputs while paused do nothing.
        assert!(det.on_mouse_move(1100, p(40.0, 10.0)).is_none());
        assert!(det.on_left_release(1200, p(40.0, 10.0), true).is_none());
        assert!(det.on_key_press(true).is_none());
        assert!(!det.shift_pressed());
        det.set_paused(false);
        // Resuming starts a fresh press; the stale drag is not carried over.
        det.on_left_press(1300, p(10.0, 10.0), true);
        assert!(det.on_left_release(1350, p(10.0, 10.0), true).is_none());
        assert!(det.poll(1400).is_none());
        assert_eq!(det.last_click_count(), 1);
    }

    #[test]
    fn changing_triple_registration_invalidates_pending_double_click() {
        let mut det = GestureDetector::new(config_triple());
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_left_release(100, p(10.0, 10.0), true);
        det.on_left_press(150, p(10.0, 10.0), true);
        assert!(det.on_left_release(200, p(10.0, 10.0), true).is_none());
        // Disable triple-click registration while the delayed double click is pending.
        det.set_config(GestureConfig::default());
        assert!(det.poll(800).is_none());
        assert_eq!(det.next_deadline_ms(), None);
        // Next click starts a new sequence.
        det.on_left_press(900, p(10.0, 10.0), true);
        assert!(det.on_left_release(950, p(10.0, 10.0), true).is_none());
        assert_eq!(det.last_click_count(), 1);
    }

    #[test]
    fn injected_input_tag_is_isolated() {
        assert!(is_injected_extra_info(INJECTED_INPUT_TAG));
        assert_eq!(INJECTED_INPUT_TAG, 0x5447_4F4E_4154_4956);
        assert!(!is_injected_extra_info(0));
        assert!(!is_injected_extra_info(0x0054_474f));
        // A non-injected gesture is processed normally.
        let mut det = GestureDetector::default();
        det.on_left_press(0, p(10.0, 10.0), true);
        det.on_mouse_move(10, p(30.0, 10.0));
        assert_eq!(
            det.on_left_release(20, p(30.0, 10.0), true).unwrap().kind,
            GestureKind::Drag
        );
    }

    #[test]
    fn gesture_kind_codes_and_indices_round_trip() {
        for kind in [
            GestureKind::Drag,
            GestureKind::DoubleClick,
            GestureKind::TripleClick,
            GestureKind::ShiftClick,
            GestureKind::LongPress,
        ] {
            assert_eq!(GestureKind::from_index(kind.index()), Some(kind));
            assert!(!kind.code().is_empty());
            assert!(!kind.shortcut().is_empty());
        }
        assert_eq!(GestureKind::from_index(0), None);
        assert_eq!(GestureKind::from_index(6), None);
    }
}
