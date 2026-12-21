//! Pure policy for system-scene stability (T15).
//!
//! No Win32 calls and no global state. The tray message loop reports scene
//! changes (foreground fullscreen, session lock/unlock, power suspend/resume)
//! and applies the resulting pause bitmask to the shared runtime flags. Keeping
//! the policy here makes the historical regressions testable without a real
//! desktop: entering fullscreen must not end the process, leaving fullscreen
//! must restore capture, and turning the fullscreen power-saving switch off
//! while still fullscreen must restore capture immediately.
//!
//! Log-safe: this module never sees selected text or clipboard content.

/// Bitmask of independent reasons that suspend selection capture. Multiple
/// reasons can be active at once (for example session lock while fullscreen).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PauseReasons(u8);

impl PauseReasons {
    pub const FULLSCREEN: u8 = 1;
    pub const SESSION_LOCKED: u8 = 2;
    pub const POWER_SUSPENDED: u8 = 4;

    pub const fn from_bits_truncated(bits: u8) -> Self {
        Self(bits & (Self::FULLSCREEN | Self::SESSION_LOCKED | Self::POWER_SUSPENDED))
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, flag: u8) -> bool {
        (self.0 & flag) != 0
    }

    fn set(&mut self, flag: u8, active: bool) -> bool {
        let before = self.0;
        if active {
            self.0 |= flag;
        } else {
            self.0 &= !flag;
        }
        before != self.0
    }
}

/// Stable event codes for logs and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneEvent {
    None,
    FullscreenEntered,
    FullscreenExited,
    SessionLocked,
    SessionUnlocked,
    PowerSuspended,
    PowerResumed,
    FullscreenSavingDisabled,
    FullscreenSavingEnabled,
}

impl SceneEvent {
    pub const fn code(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::FullscreenEntered => "fullscreen_entered",
            Self::FullscreenExited => "fullscreen_exited",
            Self::SessionLocked => "session_locked",
            Self::SessionUnlocked => "session_unlocked",
            Self::PowerSuspended => "power_suspended",
            Self::PowerResumed => "power_resumed",
            Self::FullscreenSavingDisabled => "fullscreen_saving_disabled",
            Self::FullscreenSavingEnabled => "fullscreen_saving_enabled",
        }
    }

    /// True when the event changed the effective pause mask and queued work
    /// must be cancelled before new captures are accepted.
    pub const fn changes_pause(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Counters for scene transitions. Plain numbers: the tracker is owned by the
/// single tray UI thread and copied into diagnostics on demand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneCounters {
    pub fullscreen_entered: u64,
    pub fullscreen_exited: u64,
    pub session_locked: u64,
    pub session_unlocked: u64,
    pub power_suspended: u64,
    pub power_resumed: u64,
    pub saving_disabled_while_fullscreen: u64,
    pub saving_enabled_while_fullscreen: u64,
    pub pause_changes: u64,
    pub polls: u64,
}

/// Scene state machine. `enabled` is the user's main on/off switch; it is kept
/// here only so the policy can report a truthful "ready" state after a scene
/// transition. The worker still owns the authoritative runtime flag.
#[derive(Clone, Debug)]
pub struct SceneTracker {
    reasons: PauseReasons,
    fullscreen: bool,
    session_locked: bool,
    fullscreen_power_saving: bool,
    enabled: bool,
    counters: SceneCounters,
}

impl SceneTracker {
    pub fn new(enabled: bool, fullscreen_power_saving: bool) -> Self {
        Self {
            // Start with no scene pause: a foreground fullscreen window that
            // predates our launch must not silently leave us paused forever.
            reasons: PauseReasons::default(),
            fullscreen: false,
            session_locked: false,
            fullscreen_power_saving,
            enabled,
            counters: SceneCounters::default(),
        }
    }

    pub fn reasons(&self) -> PauseReasons {
        self.reasons
    }

    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    pub fn fullscreen_power_saving(&self) -> bool {
        self.fullscreen_power_saving
    }

    pub fn counters(&self) -> SceneCounters {
        self.counters
    }

    /// True only when the main switch is on and no system scene suspends work.
    /// The settings-window pause is tracked separately by `RuntimeFlags`.
    pub fn ready(&self) -> bool {
        self.enabled && self.reasons.is_empty()
    }

    fn apply(&mut self, flag: u8, active: bool, event: SceneEvent) -> SceneEvent {
        if !self.reasons.set(flag, active) {
            return SceneEvent::None;
        }
        self.counters.pause_changes += 1;
        event
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Low-frequency poll result. Repeated identical observations are ignored
    /// so a long fullscreen session costs one state change, not one event per
    /// poll.
    pub fn on_fullscreen_observed(&mut self, observed: bool) -> SceneEvent {
        self.counters.polls += 1;
        if self.fullscreen == observed {
            return SceneEvent::None;
        }
        self.fullscreen = observed;
        if observed {
            self.counters.fullscreen_entered += 1;
            if self.fullscreen_power_saving {
                self.apply(
                    PauseReasons::FULLSCREEN,
                    true,
                    SceneEvent::FullscreenEntered,
                )
            } else {
                SceneEvent::FullscreenEntered
            }
        } else {
            self.counters.fullscreen_exited += 1;
            self.apply(
                PauseReasons::FULLSCREEN,
                false,
                SceneEvent::FullscreenExited,
            )
        }
    }

    /// Explicit user toggle of the fullscreen power-saving switch. Turning it
    /// off while a fullscreen window is still active restores capture without
    /// waiting for that window to close (historical 7.4 regression).
    pub fn set_fullscreen_power_saving(&mut self, enabled: bool) -> SceneEvent {
        if self.fullscreen_power_saving == enabled {
            return SceneEvent::None;
        }
        self.fullscreen_power_saving = enabled;
        if !self.fullscreen {
            return if enabled {
                SceneEvent::FullscreenSavingEnabled
            } else {
                SceneEvent::FullscreenSavingDisabled
            };
        }
        if enabled {
            self.counters.saving_enabled_while_fullscreen += 1;
            self.apply(
                PauseReasons::FULLSCREEN,
                true,
                SceneEvent::FullscreenSavingEnabled,
            )
        } else {
            self.counters.saving_disabled_while_fullscreen += 1;
            self.apply(
                PauseReasons::FULLSCREEN,
                false,
                SceneEvent::FullscreenSavingDisabled,
            )
        }
    }

    pub fn on_session_locked(&mut self, locked: bool) -> SceneEvent {
        self.session_locked = locked;
        if locked {
            self.counters.session_locked += 1;
            self.apply(
                PauseReasons::SESSION_LOCKED,
                true,
                SceneEvent::SessionLocked,
            )
        } else {
            self.counters.session_unlocked += 1;
            self.apply(
                PauseReasons::SESSION_LOCKED,
                false,
                SceneEvent::SessionUnlocked,
            )
        }
    }

    /// Low-frequency WTS state poll. Repeated observations are ignored so a
    /// long locked session produces one transition. Message-driven lock/unlock
    /// and the poll share the same state, so they cannot double-count.
    pub fn on_session_locked_polled(&mut self, locked: bool) -> SceneEvent {
        if self.session_locked == locked {
            return SceneEvent::None;
        }
        self.on_session_locked(locked)
    }

    pub fn on_power_suspended(&mut self, suspended: bool) -> SceneEvent {
        if suspended {
            self.counters.power_suspended += 1;
            self.apply(
                PauseReasons::POWER_SUSPENDED,
                true,
                SceneEvent::PowerSuspended,
            )
        } else {
            self.counters.power_resumed += 1;
            self.apply(
                PauseReasons::POWER_SUSPENDED,
                false,
                SceneEvent::PowerResumed,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_reasons_are_independent_and_masked() {
        let mut reasons = PauseReasons::default();
        assert!(reasons.is_empty());
        reasons.set(PauseReasons::FULLSCREEN, true);
        reasons.set(PauseReasons::SESSION_LOCKED, true);
        assert!(reasons.contains(PauseReasons::FULLSCREEN));
        assert!(reasons.contains(PauseReasons::SESSION_LOCKED));
        assert!(!reasons.contains(PauseReasons::POWER_SUSPENDED));
        reasons.set(PauseReasons::FULLSCREEN, false);
        assert!(reasons.contains(PauseReasons::SESSION_LOCKED));
        assert_eq!(
            PauseReasons::from_bits_truncated(u8::MAX),
            PauseReasons(
                PauseReasons::FULLSCREEN
                    | PauseReasons::SESSION_LOCKED
                    | PauseReasons::POWER_SUSPENDED
            )
        );
    }

    #[test]
    fn fullscreen_pause_and_resume_are_idempotent() {
        let mut scene = SceneTracker::new(true, true);
        assert!(scene.ready());
        assert_eq!(
            scene.on_fullscreen_observed(true),
            SceneEvent::FullscreenEntered
        );
        assert!(scene.reasons().contains(PauseReasons::FULLSCREEN));
        assert!(!scene.ready());
        assert_eq!(scene.on_fullscreen_observed(true), SceneEvent::None);
        assert_eq!(
            scene.on_fullscreen_observed(false),
            SceneEvent::FullscreenExited
        );
        assert!(scene.ready());
        let counters = scene.counters();
        assert_eq!(counters.fullscreen_entered, 1);
        assert_eq!(counters.fullscreen_exited, 1);
        assert_eq!(counters.polls, 3);
        assert_eq!(counters.pause_changes, 2);
    }

    #[test]
    fn disabling_power_saving_while_fullscreen_restores_immediately() {
        let mut scene = SceneTracker::new(true, true);
        scene.on_fullscreen_observed(true);
        assert!(!scene.ready());
        assert_eq!(
            scene.set_fullscreen_power_saving(false),
            SceneEvent::FullscreenSavingDisabled
        );
        assert!(scene.ready(), "must not wait for fullscreen exit");
        assert!(scene.is_fullscreen());
        assert_eq!(
            scene.set_fullscreen_power_saving(true),
            SceneEvent::FullscreenSavingEnabled
        );
        assert!(!scene.ready());
        assert_eq!(scene.counters().saving_disabled_while_fullscreen, 1);
        assert_eq!(scene.counters().saving_enabled_while_fullscreen, 1);
    }

    #[test]
    fn power_saving_off_persists_across_a_new_fullscreen_window() {
        let mut scene = SceneTracker::new(true, false);
        assert_eq!(
            scene.on_fullscreen_observed(true),
            SceneEvent::FullscreenEntered
        );
        assert!(scene.ready());
        assert_eq!(
            scene.set_fullscreen_power_saving(true),
            SceneEvent::FullscreenSavingEnabled
        );
        assert_eq!(
            scene.on_fullscreen_observed(false),
            SceneEvent::FullscreenExited
        );
        assert_eq!(
            scene.on_fullscreen_observed(true),
            SceneEvent::FullscreenEntered
        );
        assert!(!scene.ready());
    }

    #[test]
    fn scene_reasons_stack_and_clear_independently() {
        let mut scene = SceneTracker::new(true, true);
        scene.on_fullscreen_observed(true);
        assert_eq!(scene.on_session_locked(true), SceneEvent::SessionLocked);
        assert_eq!(scene.on_power_suspended(true), SceneEvent::PowerSuspended);
        assert_eq!(
            scene.reasons().bits(),
            PauseReasons::FULLSCREEN | PauseReasons::SESSION_LOCKED | PauseReasons::POWER_SUSPENDED
        );
        assert_eq!(scene.on_session_locked(false), SceneEvent::SessionUnlocked);
        assert!(!scene.ready(), "fullscreen and power still pause");
        assert_eq!(scene.on_power_suspended(false), SceneEvent::PowerResumed);
        assert!(!scene.ready(), "fullscreen still pauses");
        scene.on_fullscreen_observed(false);
        assert!(scene.ready());
    }

    #[test]
    fn user_disabled_state_survives_scene_changes() {
        let mut scene = SceneTracker::new(false, true);
        assert!(!scene.ready());
        scene.on_fullscreen_observed(true);
        scene.on_fullscreen_observed(false);
        assert!(!scene.ready());
        scene.set_enabled(true);
        assert!(scene.ready());
    }

    #[test]
    fn polled_session_state_does_not_duplicate_transitions() {
        let mut scene = SceneTracker::new(true, true);
        assert_eq!(
            scene.on_session_locked_polled(true),
            SceneEvent::SessionLocked
        );
        assert_eq!(scene.on_session_locked_polled(true), SceneEvent::None);
        assert!(!scene.ready());
        assert_eq!(scene.on_session_locked(false), SceneEvent::SessionUnlocked);
        assert_eq!(scene.on_session_locked_polled(false), SceneEvent::None);
        assert!(scene.ready());
        assert_eq!(scene.counters().session_locked, 1);
        assert_eq!(scene.counters().session_unlocked, 1);
    }

    #[test]
    fn event_codes_are_stable_for_logs() {
        assert_eq!(SceneEvent::FullscreenEntered.code(), "fullscreen_entered");
        assert_eq!(SceneEvent::SessionUnlocked.code(), "session_unlocked");
        assert_eq!(SceneEvent::PowerResumed.code(), "power_resumed");
        assert_eq!(
            SceneEvent::FullscreenSavingDisabled.code(),
            "fullscreen_saving_disabled"
        );
        assert!(!SceneEvent::None.changes_pause());
        assert!(SceneEvent::FullscreenExited.changes_pause());
    }
}
