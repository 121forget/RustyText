//! Pure policy units for platform text selection (T09).
//!
//! These units decide whether the clipboard fallback is allowed, how long the
//! fallback may wait, how a polled clipboard observation is classified and
//! whether the original clipboard snapshot must be restored. They contain no
//! Windows API calls and no selected/clipboard text, so they are deterministic
//! and unit-testable.

/// Stable, log-safe classification of a selection failure.
///
/// The code is safe to write to logs: it never contains selected text,
/// clipboard content or credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionErrorKind {
    /// `CoInitializeEx` failed for a reason other than an existing apartment.
    ComInit,
    /// There is no foreground window / focused UI element to read from.
    NoFocusedElement,
    /// The focused element is a password field; selection must be skipped.
    PasswordField,
    /// The focused element does not expose the UI Automation TextPattern.
    NoTextPattern,
    /// The TextPattern reported zero selection ranges.
    NoSelection,
    /// The selection range exists but contains no text.
    EmptySelection,
    /// UI Automation returned access denied (for example an elevated target).
    AccessDenied,
    /// The element or range became unavailable while being read.
    ElementUnavailable,
    /// The Windows clipboard could not be opened within the retry budget.
    ClipboardOpen,
    /// The clipboard could not be backed up; the fallback must not clear it.
    ClipboardSnapshot,
    /// A clipboard write (clear/restore) failed.
    ClipboardWrite,
    /// The clipboard restore step failed after the operation finished.
    ClipboardRestore,
    /// The synthetic copy shortcut could not be injected.
    InputInjection,
    /// Clipboard content did not become readable before the wait budget ended.
    Timeout,
    /// Clipboard fallback is disabled by configuration.
    FallbackDisabled,
    /// The platform cannot perform the requested operation.
    Unsupported,
}

impl SelectionErrorKind {
    /// Stable identifier used in diagnostics and logs.
    pub fn code(self) -> &'static str {
        match self {
            Self::ComInit => "com_init_failed",
            Self::NoFocusedElement => "no_focused_element",
            Self::PasswordField => "password_field",
            Self::NoTextPattern => "no_text_pattern",
            Self::NoSelection => "no_selection",
            Self::EmptySelection => "empty_selection",
            Self::AccessDenied => "access_denied",
            Self::ElementUnavailable => "element_unavailable",
            Self::ClipboardOpen => "clipboard_open_failed",
            Self::ClipboardSnapshot => "clipboard_backup_failed",
            Self::ClipboardWrite => "clipboard_write_failed",
            Self::ClipboardRestore => "clipboard_restore_failed",
            Self::InputInjection => "input_injection_failed",
            Self::Timeout => "clipboard_fallback_timeout",
            Self::FallbackDisabled => "clipboard_fallback_disabled",
            Self::Unsupported => "unsupported",
        }
    }

    /// Whether a UI Automation failure of this kind may be retried through the
    /// clipboard fallback when the user enabled `forceGetSelection`.
    ///
    /// Password fields and missing focus targets are never retried: sending a
    /// copy shortcut to a password control or to no window would either leak
    /// sensitive input or act on the wrong window.
    pub fn uia_failure_allows_fallback(self) -> bool {
        !matches!(self, Self::PasswordField | Self::NoFocusedElement)
    }
}

/// Decides whether the clipboard fallback should run after a native failure.
pub fn should_try_clipboard_fallback(kind: SelectionErrorKind, force_get_selection: bool) -> bool {
    force_get_selection && kind.uia_failure_allows_fallback()
}

/// Default upper bound for one clipboard fallback wait.
pub const FALLBACK_INITIAL_WAIT_MS: u32 = 1000;
/// Lowest upper bound the adaptive wait may shrink to.
pub const FALLBACK_MIN_WAIT_MS: u32 = 200;
/// Amount removed from the upper bound after each successful fallback.
pub const FALLBACK_WAIT_STEP_MS: u32 = 100;
/// Default poll interval while waiting for the copied text.
pub const FALLBACK_POLL_INTERVAL_MS: u32 = 5;

/// Adaptive wait budget for the clipboard fallback.
///
/// Mirrors the reference behaviour: start at 1000 ms, shrink by 100 ms after
/// each success down to 200 ms; failures keep the current budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FallbackWaitBudget {
    current_ms: u32,
    min_ms: u32,
    step_ms: u32,
}

impl Default for FallbackWaitBudget {
    fn default() -> Self {
        Self::new(
            FALLBACK_INITIAL_WAIT_MS,
            FALLBACK_MIN_WAIT_MS,
            FALLBACK_WAIT_STEP_MS,
        )
    }
}

impl FallbackWaitBudget {
    /// Creates a budget, clamping so that `min_ms >= 1` and `current >= min`.
    pub fn new(initial_ms: u32, min_ms: u32, step_ms: u32) -> Self {
        let min_ms = min_ms.max(1);
        let current_ms = initial_ms.max(min_ms);
        Self {
            current_ms,
            min_ms,
            step_ms,
        }
    }

    pub fn current_ms(&self) -> u32 {
        self.current_ms
    }

    pub fn min_ms(&self) -> u32 {
        self.min_ms
    }

    /// Number of polls to perform for the given interval (interval clamped to >= 1).
    pub fn poll_attempts(&self, poll_interval_ms: u32) -> u32 {
        let interval = poll_interval_ms.max(1);
        self.current_ms.div_ceil(interval).max(1)
    }

    /// Records a successful capture and shrinks the next wait budget.
    pub fn on_captured(&mut self) {
        if self.current_ms > self.min_ms {
            self.current_ms = self
                .current_ms
                .saturating_sub(self.step_ms)
                .max(self.min_ms);
        }
    }
}

/// Result of observing the clipboard while waiting for the synthetic copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardPoll {
    /// Keep polling.
    Pending,
    /// The clipboard changed after our clear and now exposes non-empty text.
    Captured,
}

/// Classifies one clipboard poll observation.
///
/// A capture requires both a sequence number that differs from the one taken
/// right after our `EmptyClipboard` and non-empty Unicode text. A change that
/// only carries non-text data keeps polling until the budget runs out.
pub fn classify_clipboard_poll(
    cleared_sequence: u32,
    current_sequence: u32,
    text: Option<&str>,
) -> ClipboardPoll {
    if current_sequence != cleared_sequence && text.is_some_and(|text| !text.is_empty()) {
        ClipboardPoll::Captured
    } else {
        ClipboardPoll::Pending
    }
}

/// What to do with the backed-up clipboard snapshot after the fallback ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreDecision {
    /// Put the original snapshot back.
    Restore,
    /// The user copied something during the fallback; keep the user's data.
    SkipInterrupted,
    /// Someone else wrote the clipboard after our read; keep that newer data.
    SkipChanged,
}

/// Decides whether the original clipboard snapshot may be restored.
///
/// - `user_copied_during` records an explicit user copy shortcut seen while the
///   fallback was running.
/// - `expected_sequence` is the sequence observed when the selected text was
///   read. `None` means no text was captured (timeout/error), where restoring
///   the backup is the cleanup path.
/// - `current_sequence` is the sequence read immediately before restoring.
pub fn decide_clipboard_restore(
    user_copied_during: bool,
    expected_sequence: Option<u32>,
    current_sequence: u32,
) -> RestoreDecision {
    if user_copied_during {
        return RestoreDecision::SkipInterrupted;
    }
    match expected_sequence {
        Some(expected) if expected != current_sequence => RestoreDecision::SkipChanged,
        _ => RestoreDecision::Restore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_and_missing_focus_never_fall_back() {
        assert!(!should_try_clipboard_fallback(
            SelectionErrorKind::PasswordField,
            true
        ));
        assert!(!should_try_clipboard_fallback(
            SelectionErrorKind::NoFocusedElement,
            true
        ));
        assert!(!SelectionErrorKind::PasswordField.uia_failure_allows_fallback());
    }

    #[test]
    fn fallback_waits_for_native_failures_when_enabled() {
        for kind in [
            SelectionErrorKind::ComInit,
            SelectionErrorKind::NoTextPattern,
            SelectionErrorKind::NoSelection,
            SelectionErrorKind::EmptySelection,
            SelectionErrorKind::AccessDenied,
            SelectionErrorKind::ElementUnavailable,
            SelectionErrorKind::Unsupported,
        ] {
            assert!(should_try_clipboard_fallback(kind, true), "{kind:?}");
            assert!(!should_try_clipboard_fallback(kind, false), "{kind:?}");
        }
        assert!(!should_try_clipboard_fallback(
            SelectionErrorKind::NoTextPattern,
            false
        ));
    }

    #[test]
    fn error_codes_are_stable_and_log_safe() {
        assert_eq!(SelectionErrorKind::PasswordField.code(), "password_field");
        assert_eq!(SelectionErrorKind::AccessDenied.code(), "access_denied");
        assert_eq!(
            SelectionErrorKind::Timeout.code(),
            "clipboard_fallback_timeout"
        );
        // Every code is plain ASCII without whitespace so it can be logged.
        for kind in [
            SelectionErrorKind::ComInit,
            SelectionErrorKind::NoFocusedElement,
            SelectionErrorKind::PasswordField,
            SelectionErrorKind::NoTextPattern,
            SelectionErrorKind::NoSelection,
            SelectionErrorKind::EmptySelection,
            SelectionErrorKind::AccessDenied,
            SelectionErrorKind::ElementUnavailable,
            SelectionErrorKind::ClipboardOpen,
            SelectionErrorKind::ClipboardSnapshot,
            SelectionErrorKind::ClipboardWrite,
            SelectionErrorKind::ClipboardRestore,
            SelectionErrorKind::InputInjection,
            SelectionErrorKind::Timeout,
            SelectionErrorKind::FallbackDisabled,
            SelectionErrorKind::Unsupported,
        ] {
            let code = kind.code();
            assert!(!code.is_empty());
            assert!(code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
        }
    }

    #[test]
    fn budget_starts_at_reference_defaults() {
        let budget = FallbackWaitBudget::default();
        assert_eq!(budget.current_ms(), 1000);
        assert_eq!(budget.min_ms(), 200);
        assert_eq!(budget.poll_attempts(5), 200);
        assert_eq!(budget.poll_attempts(0), 1000);
    }

    #[test]
    fn budget_shrinks_on_success_and_floors_at_min() {
        let mut budget = FallbackWaitBudget::default();
        budget.on_captured();
        assert_eq!(budget.current_ms(), 900);
        for _ in 0..7 {
            budget.on_captured();
        }
        assert_eq!(budget.current_ms(), 200);
        budget.on_captured();
        assert_eq!(budget.current_ms(), 200);
    }

    #[test]
    fn budget_clamps_invalid_parameters() {
        let budget = FallbackWaitBudget::new(0, 0, 100);
        assert_eq!(budget.min_ms(), 1);
        assert_eq!(budget.current_ms(), 1);
        assert_eq!(budget.poll_attempts(5), 1);

        let budget = FallbackWaitBudget::new(60, 200, 100);
        assert_eq!(budget.current_ms(), 200);

        let budget = FallbackWaitBudget::new(64, 10, 100);
        assert_eq!(budget.poll_attempts(5), 13); // ceil(64 / 5)
    }

    #[test]
    fn poll_requires_sequence_change_and_non_empty_text() {
        assert_eq!(
            classify_clipboard_poll(10, 10, Some("stale")),
            ClipboardPoll::Pending
        );
        assert_eq!(
            classify_clipboard_poll(10, 11, Some("")),
            ClipboardPoll::Pending
        );
        assert_eq!(
            classify_clipboard_poll(10, 11, None),
            ClipboardPoll::Pending
        );
        assert_eq!(
            classify_clipboard_poll(10, 11, Some("selected")),
            ClipboardPoll::Captured
        );
    }

    #[test]
    fn restore_is_skipped_when_user_copied_or_clipboard_changed() {
        assert_eq!(
            decide_clipboard_restore(true, Some(5), 5),
            RestoreDecision::SkipInterrupted
        );
        assert_eq!(
            decide_clipboard_restore(true, None, 7),
            RestoreDecision::SkipInterrupted
        );
        assert_eq!(
            decide_clipboard_restore(false, Some(5), 6),
            RestoreDecision::SkipChanged
        );
        assert_eq!(
            decide_clipboard_restore(false, Some(5), 5),
            RestoreDecision::Restore
        );
        // Timeout/error cleanup restores the backup unless the user interrupted.
        assert_eq!(
            decide_clipboard_restore(false, None, 9),
            RestoreDecision::Restore
        );
    }
}
