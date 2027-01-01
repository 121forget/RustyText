//! Selection worker, bounded gesture queue and request-generation filtering (T10).
//!
//! The hook thread only decodes input, runs the pure gesture detector and
//! submits a [`GestureJob`] with a monotonically increasing generation. This
//! module owns the worker thread that consumes the bounded queue, runs the
//! expensive selection capture (UI Automation / clipboard fallback) outside the
//! hook callback, and discards any result that is no longer the newest request
//! or whose source window changed.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use rustytext_core::gesture::{GestureKind, Point};
use rustytext_core::model::Settings;
use rustytext_core::queue::BoundedQueue;
use rustytext_core::stability::PauseReasons;

use crate::platform::{
    self, PlatformSelection, SelectionBounds, SelectionOptions, SelectionSource,
};

/// Default capacity of the hook -> worker gesture queue.
pub const DEFAULT_QUEUE_CAPACITY: usize = 64;

/// Shared runtime switches read by the hook thread and the worker.
#[derive(Debug)]
pub struct RuntimeFlags {
    enabled: AtomicBool,
    ui_paused: AtomicBool,
    suspended: AtomicUsize,
    /// Independent system-scene reasons (fullscreen, session lock, power
    /// suspend). A bitmask keeps stacked scenes from clearing each other.
    system_pause: AtomicU8,
}

impl RuntimeFlags {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            ui_paused: AtomicBool::new(false),
            suspended: AtomicUsize::new(0),
            system_pause: AtomicU8::new(0),
        }
    }

    /// True while gesture handling must ignore input: disabled in settings,
    /// a settings/modal UI is open, a system scene suspends capture, or the
    /// worker is capturing a selection.
    pub fn is_gesture_paused(&self) -> bool {
        !self.enabled.load(Ordering::Relaxed)
            || self.ui_paused.load(Ordering::Relaxed)
            || !self.system_reasons().is_empty()
            || self.suspended.load(Ordering::Relaxed) > 0
    }

    /// True when a queued capture may still run (settings enabled, no UI
    /// modal and no system-scene pause; the capture suspension itself is not
    /// considered here).
    pub fn capture_allowed(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
            && !self.ui_paused.load(Ordering::Relaxed)
            && self.system_reasons().is_empty()
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Retained for modal UI pauses. The settings window deliberately does not
    /// use this global flag: gestures stay active so other apps can still be
    /// selected while the settings window remains open.
    #[allow(dead_code)]
    pub fn set_ui_paused(&self, paused: bool) {
        self.ui_paused.store(paused, Ordering::Relaxed);
    }

    /// Applies the complete scene bitmask from the tray UI thread.
    pub fn set_system_reasons(&self, reasons: PauseReasons) {
        self.system_pause.store(reasons.bits(), Ordering::Relaxed);
    }

    pub fn system_reasons(&self) -> PauseReasons {
        PauseReasons::from_bits_truncated(self.system_pause.load(Ordering::Relaxed))
    }

    /// Increments the suspension counter until the returned guard is dropped.
    pub fn suspend(&self) -> SuspendGuard<'_> {
        self.suspended.fetch_add(1, Ordering::Relaxed);
        SuspendGuard(&self.suspended)
    }
}

/// RAII guard for [`RuntimeFlags::suspend`].
pub struct SuspendGuard<'a>(&'a AtomicUsize);

impl Drop for SuspendGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// What triggered a selection request: a mouse gesture, a global keyboard
/// shortcut name (e.g. `Control+Shift+KeyS`), or an already-recognized OCR
/// selection coming from the in-place text layer.
#[derive(Clone, Debug, PartialEq)]
pub enum TriggerKind {
    Gesture(GestureKind),
    Shortcut(String),
    Ocr(Box<OcrSelectionRequest>),
}

/// Read-only delivery raised by the OCR text layer. Carries the recognized
/// text and screen geometry; no capture or foreground comparison is done.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrSelectionRequest {
    pub session_id: u64,
    pub text: String,
    pub bounds: SelectionBounds,
    pub trigger_pos: Point,
    pub source_app: Option<String>,
}

impl TriggerKind {
    pub fn gesture(&self) -> Option<GestureKind> {
        match self {
            Self::Gesture(kind) => Some(*kind),
            Self::Shortcut(_) | Self::Ocr(_) => None,
        }
    }

    pub fn shortcut_name(&self) -> String {
        match self {
            Self::Gesture(kind) => kind.shortcut().to_string(),
            Self::Shortcut(name) => name.clone(),
            Self::Ocr(_) => "MouseClick+MouseMove".to_string(),
        }
    }

    /// True for mouse-gesture triggers (drives the clipboard-fallback mouse
    /// flag; keyboard shortcuts call the reference with `mouse: false`).
    pub fn is_gesture(&self) -> bool {
        matches!(self, Self::Gesture(_))
    }
}

/// One trigger request enqueued by the hook thread.
#[allow(dead_code)] // trigger_pos/submitted_at_ms are kept for toolbar placement and logs (T11)
#[derive(Clone, Debug, PartialEq)]
pub struct GestureJob {
    pub generation: u64,
    pub trigger: TriggerKind,
    pub source_window: Option<isize>,
    pub trigger_pos: Point,
    pub submitted_at_ms: u64,
}

/// Diagnostic counters. None of these contain selected text.
#[derive(Default)]
pub struct PipelineStats {
    pub raw_input_events: AtomicU64,
    pub injected_ignored: AtomicU64,
    pub gestures_detected: AtomicU64,
    /// Global keyboard shortcuts fired by the hook thread.
    pub shortcuts_detected: AtomicU64,
    pub enqueued: AtomicU64,
    pub queue_dropped_oldest: AtomicU64,
    pub jobs_dequeued: AtomicU64,
    pub discarded_stale: AtomicU64,
    pub discarded_source_changed: AtomicU64,
    pub discarded_disabled: AtomicU64,
    /// Gestures dropped because a system scene (fullscreen/session/power)
    /// suspended capture; kept separate from user-disable for diagnostics.
    pub discarded_system_pause: AtomicU64,
    /// Gestures dropped before capture because the foreground app matches the
    /// application blacklist (`settings.blacklist`).
    pub blocked_blacklist: AtomicU64,
    pub captures_started: AtomicU64,
    pub delivered: AtomicU64,
    pub capture_failed: AtomicU64,
    /// 1-based [`GestureKind::index`] of the most recent detected gesture.
    pub last_gesture: AtomicU8,
}

/// Plain snapshot of [`PipelineStats`] for probes and logs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatsSnapshot {
    pub raw_input_events: u64,
    pub injected_ignored: u64,
    pub gestures_detected: u64,
    pub shortcuts_detected: u64,
    pub enqueued: u64,
    pub queue_dropped_oldest: u64,
    pub jobs_dequeued: u64,
    pub discarded_stale: u64,
    pub discarded_source_changed: u64,
    pub discarded_disabled: u64,
    pub discarded_system_pause: u64,
    pub blocked_blacklist: u64,
    pub captures_started: u64,
    pub delivered: u64,
    pub capture_failed: u64,
    pub last_gesture: Option<GestureKind>,
}

impl PipelineStats {
    pub fn snapshot(&self) -> StatsSnapshot {
        StatsSnapshot {
            raw_input_events: self.raw_input_events.load(Ordering::Relaxed),
            injected_ignored: self.injected_ignored.load(Ordering::Relaxed),
            gestures_detected: self.gestures_detected.load(Ordering::Relaxed),
            shortcuts_detected: self.shortcuts_detected.load(Ordering::Relaxed),
            enqueued: self.enqueued.load(Ordering::Relaxed),
            queue_dropped_oldest: self.queue_dropped_oldest.load(Ordering::Relaxed),
            jobs_dequeued: self.jobs_dequeued.load(Ordering::Relaxed),
            discarded_stale: self.discarded_stale.load(Ordering::Relaxed),
            discarded_source_changed: self.discarded_source_changed.load(Ordering::Relaxed),
            discarded_disabled: self.discarded_disabled.load(Ordering::Relaxed),
            discarded_system_pause: self.discarded_system_pause.load(Ordering::Relaxed),
            blocked_blacklist: self.blocked_blacklist.load(Ordering::Relaxed),
            captures_started: self.captures_started.load(Ordering::Relaxed),
            delivered: self.delivered.load(Ordering::Relaxed),
            capture_failed: self.capture_failed.load(Ordering::Relaxed),
            last_gesture: GestureKind::from_index(self.last_gesture.load(Ordering::Relaxed)),
        }
    }
}

struct QueueState {
    items: BoundedQueue<GestureJob>,
    closed: bool,
}

/// Mutex + condvar wrapper around [`BoundedQueue`]. The hook side only locks
/// for the push; the worker waits on the condvar.
pub struct JobQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

impl JobQueue {
    pub fn new(capacity: usize) -> Arc<Self> {
        let capacity = capacity.max(1);
        Arc::new(Self {
            state: Mutex::new(QueueState {
                items: BoundedQueue::new(capacity),
                closed: false,
            }),
            ready: Condvar::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Pushes a job, returning true when the oldest job was evicted.
    pub fn push(&self, job: GestureJob) -> bool {
        let mut state = self.lock();
        let evicted = state.items.push(job).is_some();
        drop(state);
        self.ready.notify_one();
        evicted
    }

    /// Non-blocking pop used by tests; production consumers use `pop_blocking`.
    #[cfg(test)]
    pub fn try_pop(&self) -> Option<GestureJob> {
        self.lock().items.pop()
    }

    fn pop_blocking(&self) -> Option<GestureJob> {
        let mut state = self.lock();
        loop {
            if let Some(job) = state.items.pop() {
                return Some(job);
            }
            if state.closed {
                return None;
            }
            state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.lock().items.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.lock().items.is_empty()
    }

    pub fn clear(&self) {
        self.lock().items.clear();
    }

    pub fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        drop(state);
        self.ready.notify_all();
    }
}

/// Shared hook/worker pipeline state: queue, newest generation, flags, stats.
pub struct PipelineShared {
    pub queue: Arc<JobQueue>,
    pub latest_generation: AtomicU64,
    pub stats: Arc<PipelineStats>,
    pub flags: Arc<RuntimeFlags>,
}

impl PipelineShared {
    pub fn new(capacity: usize, flags: Arc<RuntimeFlags>) -> Arc<Self> {
        Arc::new(Self {
            queue: JobQueue::new(capacity),
            latest_generation: AtomicU64::new(0),
            stats: Arc::new(PipelineStats::default()),
            flags,
        })
    }

    fn enqueue(
        &self,
        trigger: TriggerKind,
        source_window: Option<isize>,
        trigger_pos: Point,
        now_ms: u64,
    ) -> u64 {
        let generation = self
            .latest_generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        let job = GestureJob {
            generation,
            trigger,
            source_window,
            trigger_pos,
            submitted_at_ms: now_ms,
        };
        let evicted = self.queue.push(job);
        self.stats.enqueued.fetch_add(1, Ordering::Relaxed);
        if evicted {
            self.stats
                .queue_dropped_oldest
                .fetch_add(1, Ordering::Relaxed);
        }
        generation
    }

    /// Called from the hook thread when the gesture detector emits a signal:
    /// allocates a new generation, enqueues the job and updates counters.
    pub fn submit_gesture(
        &self,
        kind: GestureKind,
        source_window: Option<isize>,
        trigger_pos: Point,
        now_ms: u64,
    ) -> u64 {
        self.stats.gestures_detected.fetch_add(1, Ordering::Relaxed);
        self.stats
            .last_gesture
            .store(kind.index(), Ordering::Relaxed);
        self.enqueue(
            TriggerKind::Gesture(kind),
            source_window,
            trigger_pos,
            now_ms,
        )
    }

    /// Called from the hook thread when a configured global keyboard shortcut
    /// (key release, exact modifiers) fires. Uses the same generation/bounded
    /// queue as mouse gestures so stale keyboard captures are discarded too.
    pub fn submit_shortcut(
        &self,
        shortcut: &str,
        source_window: Option<isize>,
        trigger_pos: Point,
        now_ms: u64,
    ) -> u64 {
        self.stats
            .shortcuts_detected
            .fetch_add(1, Ordering::Relaxed);
        self.enqueue(
            TriggerKind::Shortcut(shortcut.to_string()),
            source_window,
            trigger_pos,
            now_ms,
        )
    }

    /// Enqueues a completed OCR text selection. The worker skips capture and
    /// foreground checks and delivers it straight to the action sink; the
    /// generation keeps stale OCR selections from replacing newer ones.
    pub fn submit_ocr_selection(&self, request: OcrSelectionRequest, now_ms: u64) -> u64 {
        let trigger_pos = request.trigger_pos;
        self.enqueue(
            TriggerKind::Ocr(Box::new(request)),
            None,
            trigger_pos,
            now_ms,
        )
    }

    /// Invalidates any in-flight or queued request (disable, modal open, hide).
    pub fn cancel(&self) {
        self.latest_generation.fetch_add(1, Ordering::SeqCst);
        self.queue.clear();
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.latest_generation.load(Ordering::SeqCst) == generation
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        self.stats.snapshot()
    }
}

/// How the delivery is allowed to act on the system.
///
/// Normal UI Automation / clipboard selections keep both flags enabled. The
/// OCR text layer cannot write back into any window: releasing a drag there
/// means "pick an action", and the screen may show a pasted image rather than
/// an editable text field. It also forces the toolbar (no quiet auto-run).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeliveryPolicy {
    pub write_back: bool,
    pub allow_quiet: bool,
}

impl Default for DeliveryPolicy {
    fn default() -> Self {
        Self {
            write_back: true,
            allow_quiet: true,
        }
    }
}

impl DeliveryPolicy {
    pub const fn ocr() -> Self {
        Self {
            write_back: false,
            allow_quiet: false,
        }
    }
}

/// Result handed to the delivery sink; contains selected text, never log it.
#[allow(dead_code)] // kind/source/timings are kept for result UI and diagnostics
#[derive(Clone, Debug)]
pub struct DeliveredSelection {
    pub generation: u64,
    /// Mouse gesture kind for gesture triggers; `None` for keyboard shortcuts.
    pub kind: Option<GestureKind>,
    /// Shortcut group name (`MouseClick+MouseMove` or e.g. `Control+KeyC`).
    pub shortcut: String,
    pub text: String,
    pub bounds: Option<SelectionBounds>,
    /// Physical mouse position where the gesture fired (fallback anchor for
    /// toolbar placement when `bounds` is unavailable, e.g. clipboard mode).
    pub trigger_pos: Point,
    pub source: SelectionSource,
    pub source_window: Option<isize>,
    pub source_app: Option<String>,
    pub elapsed_ms: u64,
    pub total_ms: u64,
    pub policy: DeliveryPolicy,
    /// Set when this delivery came from the OCR text layer.
    pub ocr_session: Option<u64>,
}

impl DeliveredSelection {
    pub fn is_ocr(&self) -> bool {
        self.ocr_session.is_some() || self.source == SelectionSource::Ocr
    }
}

/// Log-safe capture failure delivered by the worker.
#[allow(dead_code)] // some fields are recorded but only `code` is shown in T11
#[derive(Clone, Debug)]
pub struct CaptureFailure {
    pub generation: u64,
    pub kind: Option<GestureKind>,
    pub shortcut: String,
    pub code: String,
    pub detail: String,
    pub source_window: Option<isize>,
}

/// Long-press trigger: the reference shows a paste-only toolbar immediately,
/// without capturing a selection (the button is still held and nothing needs
/// to be selected).
#[derive(Clone, Debug)]
pub struct LongPressRequest {
    pub generation: u64,
    pub trigger_pos: Point,
    pub source_window: Option<isize>,
    pub source_app: Option<String>,
}

/// Consumer of accepted results (shared slot now, toolbar/popup in T11).
pub trait DeliverySink: Send {
    fn deliver(&mut self, result: DeliveredSelection);
    fn fail(&mut self, failure: CaptureFailure);
    /// Shows the paste toolbar for a long press. Default: ignored.
    fn long_press(&mut self, _request: LongPressRequest) {}
}

/// Platform abstraction so tests can drive the worker deterministically.
pub trait CaptureBackend: Send {
    fn capture(&mut self, options: &SelectionOptions) -> platform::Result<PlatformSelection>;
    fn foreground_window(&mut self) -> Option<isize>;
    /// Normalized executable path of the foreground window owner; used for
    /// blacklist filtering before capture.
    fn app_id_for_window(&mut self, hwnd: isize) -> Option<String> {
        platform::app_id_for_window(hwnd)
    }
}

/// Production backend: real UI Automation / clipboard fallback.
pub struct PlatformBackend;

impl CaptureBackend for PlatformBackend {
    fn capture(&mut self, options: &SelectionOptions) -> platform::Result<PlatformSelection> {
        platform::capture_selection(options)
    }

    fn foreground_window(&mut self) -> Option<isize> {
        platform::foreground_window()
    }

    fn app_id_for_window(&mut self, hwnd: isize) -> Option<String> {
        platform::app_id_for_window(hwnd)
    }
}

/// Settings snapshot used for every capture performed by the worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerSettings {
    pub force_get_selection: bool,
    pub wait_ms: u32,
    pub poll_interval_ms: u32,
    /// Application/website blacklist rules from `Settings.blacklist`.
    pub blacklist: Vec<String>,
}

impl WorkerSettings {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            force_get_selection: settings.force_get_selection,
            wait_ms: rustytext_core::selection::FALLBACK_INITIAL_WAIT_MS,
            poll_interval_ms: rustytext_core::selection::FALLBACK_POLL_INTERVAL_MS,
            blacklist: settings.blacklist.clone(),
        }
    }
}

/// Hot-swappable worker settings. The worker thread reads a snapshot per job,
/// so a saved blacklist or capture option applies to the next capture without
/// restarting the thread.
pub type WorkerSettingsCell = Arc<Mutex<WorkerSettings>>;

/// Spawns the worker thread with a fixed settings snapshot. The thread is
/// detached on drop; call [`WorkerHandle::shutdown`] in tests to join
/// deterministically.
pub fn spawn_worker(
    shared: Arc<PipelineShared>,
    settings: WorkerSettings,
    backend: Box<dyn CaptureBackend>,
    sink: Box<dyn DeliverySink>,
) -> Result<WorkerHandle, String> {
    spawn_worker_with_settings(shared, Arc::new(Mutex::new(settings)), backend, sink)
}

/// Spawns the worker thread against a shared settings cell so the settings
/// window can replace capture options and the blacklist at runtime.
pub fn spawn_worker_with_settings(
    shared: Arc<PipelineShared>,
    settings: WorkerSettingsCell,
    mut backend: Box<dyn CaptureBackend>,
    mut sink: Box<dyn DeliverySink>,
) -> Result<WorkerHandle, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let shared_thread = Arc::clone(&shared);
    let settings_thread = Arc::clone(&settings);
    let thread = thread::Builder::new()
        .name("rustytext-worker".into())
        .spawn(move || {
            worker_main(
                shared_thread,
                stop_thread,
                settings_thread,
                backend.as_mut(),
                sink.as_mut(),
            );
        })
        .map_err(|err| format!("spawn worker thread failed: {err}"))?;
    Ok(WorkerHandle {
        shared,
        stop,
        settings,
        thread: Some(thread),
    })
}

/// Handle to the worker thread and its shared pipeline state.
pub struct WorkerHandle {
    shared: Arc<PipelineShared>,
    stop: Arc<AtomicBool>,
    settings: WorkerSettingsCell,
    /// Only joined by tests; production exit never blocks on a stuck capture.
    #[allow(dead_code)]
    thread: Option<JoinHandle<()>>,
}

impl WorkerHandle {
    /// Signals the worker to stop after the current job and closes the queue.
    /// Does not wait: a stuck UI Automation call must never block app exit.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.shared.queue.close();
    }

    /// Replaces the settings snapshot used by subsequent jobs.
    pub fn update_settings(&self, settings: WorkerSettings) {
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = settings;
    }
}

#[cfg(test)]
impl WorkerHandle {
    /// Deterministic shutdown for tests (joins the worker thread).
    pub fn shutdown(mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.stop();
        // Intentionally do not join here: shutdown may run while a COM call
        // is blocked; the process exit reclaims the thread.
    }
}

fn worker_main(
    shared: Arc<PipelineShared>,
    stop: Arc<AtomicBool>,
    settings: WorkerSettingsCell,
    backend: &mut dyn CaptureBackend,
    sink: &mut dyn DeliverySink,
) {
    while let Some(job) = shared.queue.pop_blocking() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        shared.stats.jobs_dequeued.fetch_add(1, Ordering::Relaxed);
        // Snapshot per job: a settings save mid-queue applies from the next
        // job without restarting the thread.
        let snapshot = settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
        process_job(&shared, &snapshot, backend, sink, job);
        if stop.load(Ordering::Relaxed) {
            break;
        }
    }
}

/// Runs one job with generation/source-window checks before and after the
/// expensive capture. Only the newest request for the current source window is
/// delivered; everything else is counted and dropped.
pub fn process_job(
    shared: &PipelineShared,
    settings: &WorkerSettings,
    backend: &mut dyn CaptureBackend,
    sink: &mut dyn DeliverySink,
    job: GestureJob,
) {
    let stats = &shared.stats;
    if !shared.is_current(job.generation) {
        stats.discarded_stale.fetch_add(1, Ordering::Relaxed);
        crate::log_event(&format!(
            "job discarded reason=stale shortcut={}",
            job.trigger.shortcut_name()
        ));
        return;
    }
    if !shared.flags.system_reasons().is_empty() {
        stats.discarded_system_pause.fetch_add(1, Ordering::Relaxed);
        crate::log_event(&format!(
            "job discarded reason=system_pause reasons=0x{:x}",
            shared.flags.system_reasons().bits()
        ));
        return;
    }
    // OCR selections already carry recognized text and screen geometry. They
    // skip capture and the foreground-equality check, but still honour the
    // master disable switch and generation ordering.
    if let TriggerKind::Ocr(ocr) = &job.trigger {
        if !shared.flags.is_enabled() {
            stats.discarded_disabled.fetch_add(1, Ordering::Relaxed);
            crate::log_event("job discarded reason=disabled_or_ui_paused");
            return;
        }
        stats.delivered.fetch_add(1, Ordering::Relaxed);
        sink.deliver(DeliveredSelection {
            generation: job.generation,
            kind: None,
            shortcut: job.trigger.shortcut_name(),
            text: ocr.text.clone(),
            bounds: Some(ocr.bounds),
            trigger_pos: ocr.trigger_pos,
            source: SelectionSource::Ocr,
            source_window: None,
            source_app: ocr.source_app.clone(),
            elapsed_ms: 0,
            total_ms: 0,
            policy: DeliveryPolicy::ocr(),
            ocr_session: Some(ocr.session_id),
        });
        return;
    }
    if !shared.flags.capture_allowed() {
        stats.discarded_disabled.fetch_add(1, Ordering::Relaxed);
        crate::log_event("job discarded reason=disabled_or_ui_paused");
        return;
    }
    if backend.foreground_window() != job.source_window {
        stats
            .discarded_source_changed
            .fetch_add(1, Ordering::Relaxed);
        crate::log_event("job discarded reason=source_changed");
        return;
    }
    // Application blacklist is checked before any expensive capture or
    // clipboard fallback so blocked apps never flash a toolbar or touch the
    // clipboard.
    if !settings.blacklist.is_empty() {
        if let Some(app_id) = job
            .source_window
            .and_then(|hwnd| backend.app_id_for_window(hwnd))
        {
            if rustytext_core::blacklist::is_app_blocked(&settings.blacklist, &app_id) {
                stats.blocked_blacklist.fetch_add(1, Ordering::Relaxed);
                crate::log_event("job discarded reason=blacklist");
                return;
            }
        }
    }

    // Long press is not a selection gesture: the reference pops a toolbar
    // with a single paste button at the pointer, while the button is still
    // held. Capturing here would always fail (nothing selected yet, and the
    // clipboard fallback cannot copy while left mouse is down).
    if job.trigger.gesture() == Some(GestureKind::LongPress) {
        let source_app = job
            .source_window
            .and_then(|hwnd| backend.app_id_for_window(hwnd));
        crate::log_event("long press toolbar shortcut=LongPress");
        sink.long_press(LongPressRequest {
            generation: job.generation,
            trigger_pos: job.trigger_pos,
            source_window: job.source_window,
            source_app,
        });
        return;
    }

    stats.captures_started.fetch_add(1, Ordering::Relaxed);
    let options = SelectionOptions {
        force_get_selection: settings.force_get_selection,
        wait_ms: settings.wait_ms,
        poll_interval_ms: settings.poll_interval_ms,
        mouse_triggered: job.trigger.is_gesture(),
    };
    let started = Instant::now();
    let outcome = {
        // Suspend gesture handling for the whole capture (including synthetic
        // Ctrl+C), like the reference ShortcutHandlerGuard.
        let _guard = shared.flags.suspend();
        backend.capture(&options)
    };
    let total_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;

    // Re-check after the capture: a newer request, a settings disable/modal,
    // or a foreground-window switch makes this result obsolete.
    if !shared.is_current(job.generation) {
        stats.discarded_stale.fetch_add(1, Ordering::Relaxed);
        crate::log_event(&format!(
            "result discarded reason=stale total_ms={}",
            total_ms
        ));
        return;
    }
    if !shared.flags.system_reasons().is_empty() {
        stats.discarded_system_pause.fetch_add(1, Ordering::Relaxed);
        crate::log_event(&format!(
            "result discarded reason=system_pause reasons=0x{:x} total_ms={}",
            shared.flags.system_reasons().bits(),
            total_ms
        ));
        return;
    }
    if !shared.flags.capture_allowed() {
        stats.discarded_disabled.fetch_add(1, Ordering::Relaxed);
        crate::log_event(&format!(
            "result discarded reason=disabled total_ms={}",
            total_ms
        ));
        return;
    }
    if backend.foreground_window() != job.source_window {
        stats
            .discarded_source_changed
            .fetch_add(1, Ordering::Relaxed);
        crate::log_event(&format!(
            "result discarded reason=source_changed total_ms={}",
            total_ms
        ));
        return;
    }

    match outcome {
        Ok(selection) => {
            stats.delivered.fetch_add(1, Ordering::Relaxed);
            crate::log_event(&format!(
                "capture ok source={} chars={} total_ms={}",
                selection.source.code(),
                selection.text.chars().count(),
                total_ms
            ));
            sink.deliver(DeliveredSelection {
                generation: job.generation,
                kind: job.trigger.gesture(),
                shortcut: job.trigger.shortcut_name(),
                text: selection.text,
                bounds: selection.bounds,
                trigger_pos: job.trigger_pos,
                source: selection.source,
                source_window: selection.source_window.or(job.source_window),
                source_app: selection.source_app,
                elapsed_ms: selection.elapsed_ms,
                total_ms,
                policy: DeliveryPolicy::default(),
                ocr_session: None,
            });
        }
        Err(err) => {
            stats.capture_failed.fetch_add(1, Ordering::Relaxed);
            crate::log_event(&format!(
                "capture failed code={} total_ms={} shortcut={}",
                err.code(),
                total_ms,
                job.trigger.shortcut_name()
            ));
            sink.fail(CaptureFailure {
                generation: job.generation,
                kind: job.trigger.gesture(),
                shortcut: job.trigger.shortcut_name(),
                code: err.code().to_string(),
                detail: err.detail,
                source_window: job.source_window,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::Duration;

    use rustytext_core::selection::SelectionErrorKind;

    /// Backend that reports a controllable foreground window and uses a
    /// channel-driven trigger for each capture. It never touches UIA or the
    /// clipboard.
    struct MockBackend {
        window: Arc<Mutex<Option<isize>>>,
        started_tx: Sender<usize>,
        release_rx: Receiver<()>,
        calls: usize,
    }

    impl CaptureBackend for MockBackend {
        fn capture(&mut self, options: &SelectionOptions) -> platform::Result<PlatformSelection> {
            assert!(options.mouse_triggered);
            self.calls += 1;
            let call = self.calls;
            let _ = self.started_tx.send(call);
            let _ = self.release_rx.recv();
            Ok(PlatformSelection {
                text: format!("captured-{call}"),
                bounds: Some(SelectionBounds {
                    left: 10.0,
                    top: 20.0,
                    right: 110.0,
                    bottom: 40.0,
                }),
                source: SelectionSource::Uia,
                source_window: *self.window.lock().unwrap(),
                source_app: Some("mock.exe".into()),
                elapsed_ms: 1,
            })
        }

        fn foreground_window(&mut self) -> Option<isize> {
            *self.window.lock().unwrap()
        }
    }

    struct RecordingSink {
        delivered: Sender<DeliveredSelection>,
        failures: Sender<CaptureFailure>,
    }

    impl DeliverySink for RecordingSink {
        fn deliver(&mut self, result: DeliveredSelection) {
            let _ = self.delivered.send(result);
        }

        fn fail(&mut self, failure: CaptureFailure) {
            let _ = self.failures.send(failure);
        }
    }

    struct Harness {
        shared: Arc<PipelineShared>,
        flags: Arc<RuntimeFlags>,
        window: Arc<Mutex<Option<isize>>>,
        started_rx: Receiver<usize>,
        release_tx: Sender<()>,
        delivered_rx: Receiver<DeliveredSelection>,
        worker: Option<WorkerHandle>,
    }

    impl Harness {
        fn new(capacity: usize) -> Self {
            let flags = Arc::new(RuntimeFlags::new(true));
            let shared = PipelineShared::new(capacity, Arc::clone(&flags));
            let window = Arc::new(Mutex::new(Some(100)));
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let (delivered_tx, delivered_rx) = mpsc::channel();
            let (failures_tx, _) = mpsc::channel();
            let backend = Box::new(MockBackend {
                window: Arc::clone(&window),
                started_tx,
                release_rx,
                calls: 0,
            });
            let sink = Box::new(RecordingSink {
                delivered: delivered_tx,
                failures: failures_tx,
            });
            let worker = spawn_worker(
                Arc::clone(&shared),
                WorkerSettings {
                    force_get_selection: true,
                    wait_ms: 100,
                    poll_interval_ms: 5,
                    blacklist: Vec::new(),
                },
                backend,
                sink,
            )
            .expect("spawn mock worker");
            Self {
                shared,
                flags,
                window,
                started_rx,
                release_tx,
                delivered_rx,
                worker: Some(worker),
            }
        }

        fn submit(&self, kind: GestureKind, window: Option<isize>) -> u64 {
            self.shared
                .submit_gesture(kind, window, Point::new(1.0, 2.0), 0)
        }

        fn wait_started(&self) -> usize {
            self.started_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("capture should start")
        }

        fn release(&self) {
            let _ = self.release_tx.send(());
        }

        fn recv_delivery(&self, timeout_ms: u64) -> Option<DeliveredSelection> {
            self.delivered_rx
                .recv_timeout(Duration::from_millis(timeout_ms))
                .ok()
        }

        fn no_delivery(&self, wait_ms: u64) -> bool {
            self.delivered_rx
                .recv_timeout(Duration::from_millis(wait_ms))
                .is_err()
        }

        fn shutdown(mut self) {
            if let Some(worker) = self.worker.take() {
                worker.shutdown();
            }
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            if let Some(worker) = self.worker.take() {
                worker.stop();
            }
        }
    }

    /// Wait until a counter reaches `target` or timeout, returning the value.
    fn wait_counter(counter: &AtomicU64, target: u64, timeout_ms: u64) -> u64 {
        let start = Instant::now();
        loop {
            let value = counter.load(Ordering::Relaxed);
            if value >= target || start.elapsed().as_millis() > timeout_ms as u128 {
                return value;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn current_request_is_delivered_and_source_window_recorded() {
        let h = Harness::new(4);
        h.submit(GestureKind::Drag, Some(100));
        assert_eq!(h.wait_started(), 1);
        h.release();
        let result = h.recv_delivery(1000).expect("result delivered");
        assert_eq!(result.generation, 1);
        assert_eq!(result.kind, Some(GestureKind::Drag));
        assert_eq!(result.shortcut, "MouseClick+MouseMove");
        assert_eq!(result.text, "captured-1");
        assert_eq!(result.source, SelectionSource::Uia);
        assert_eq!(result.source_window, Some(100));
        let stats = h.shared.snapshot();
        assert_eq!(stats.delivered, 1);
        assert_eq!(stats.discarded_stale, 0);
        h.shutdown();
    }

    #[test]
    fn newer_request_discards_in_flight_older_result() {
        let h = Harness::new(4);
        h.submit(GestureKind::Drag, Some(100));
        assert_eq!(h.wait_started(), 1);

        // While capture #1 is running, a newer gesture arrives (generation 2).
        let gen2 = h.submit(GestureKind::DoubleClick, Some(100));
        assert_eq!(gen2, 2);
        h.release(); // release capture #1 -> must be discarded as stale
        assert_eq!(h.wait_started(), 2);
        h.release(); // release capture #2 -> delivered
        let result = h.recv_delivery(1000).expect("second result delivered");
        assert_eq!(result.generation, 2);
        assert_eq!(result.kind, Some(GestureKind::DoubleClick));
        assert_eq!(result.text, "captured-2");
        let stats = h.shared.snapshot();
        assert_eq!(stats.delivered, 1);
        assert_eq!(stats.discarded_stale, 1);
        assert!(h.no_delivery(50));
        h.shutdown();
    }

    #[test]
    fn cancel_invalidates_in_flight_result_and_clears_queue() {
        let h = Harness::new(4);
        h.submit(GestureKind::Drag, Some(100));
        assert_eq!(h.wait_started(), 1);
        h.submit(GestureKind::ShiftClick, Some(100)); // queued generation 2
        h.shared.cancel(); // generation 3, queue cleared
        h.release(); // finish capture #1 -> stale
        h.release(); // allow any later capture (none expected)
        assert!(h.no_delivery(100));
        let stats = h.shared.snapshot();
        assert_eq!(stats.delivered, 0);
        assert!(stats.discarded_stale >= 1);
        assert!(h.shared.queue.is_empty());
        h.shutdown();
    }

    #[test]
    fn source_window_switch_before_and_during_capture_discards_result() {
        // Switch before capture starts: discarded without calling capture.
        let h = Harness::new(4);
        *h.window.lock().unwrap() = Some(200);
        h.submit(GestureKind::Drag, Some(100));
        let started = wait_counter(&h.shared.stats.discarded_source_changed, 1, 1000);
        assert_eq!(started, 1);
        assert!(h.started_rx.try_recv().is_err());
        assert!(h.no_delivery(30));
        h.shutdown();

        // Switch while capture is running: result discarded.
        let h = Harness::new(4);
        h.submit(GestureKind::Drag, Some(100));
        assert_eq!(h.wait_started(), 1);
        *h.window.lock().unwrap() = Some(200);
        h.release();
        assert_eq!(
            wait_counter(&h.shared.stats.discarded_source_changed, 1, 1000),
            1
        );
        assert_eq!(h.shared.snapshot().delivered, 0);
        assert!(h.no_delivery(50));
        h.shutdown();
    }

    #[test]
    fn disabled_flag_discards_queued_and_in_flight_results() {
        let h = Harness::new(4);
        h.submit(GestureKind::Drag, Some(100));
        assert_eq!(h.wait_started(), 1);
        h.flags.set_enabled(false);
        h.release();
        assert!(h.no_delivery(80));
        assert_eq!(h.shared.snapshot().delivered, 0);
        assert!(h.shared.snapshot().discarded_disabled >= 1);

        // Re-enabling does not resurrect the discarded result.
        h.flags.set_enabled(true);
        assert!(h.no_delivery(50));
        h.shutdown();
    }

    #[test]
    fn ui_pause_discards_in_flight_result() {
        let h = Harness::new(4);
        h.submit(GestureKind::Drag, Some(100));
        assert_eq!(h.wait_started(), 1);
        h.flags.set_ui_paused(true);
        h.release();
        assert!(h.no_delivery(80));
        assert_eq!(h.shared.snapshot().delivered, 0);
        h.shutdown();
    }

    #[test]
    fn system_scene_pause_discards_work_and_recovers_after_clear() {
        let h = Harness::new(4);
        h.flags
            .set_system_reasons(PauseReasons::from_bits_truncated(
                PauseReasons::FULLSCREEN | PauseReasons::SESSION_LOCKED,
            ));
        assert!(h.flags.is_gesture_paused());
        assert!(!h.flags.capture_allowed());

        h.submit(GestureKind::Drag, Some(100));
        assert_eq!(
            wait_counter(&h.shared.stats.discarded_system_pause, 1, 1000),
            1
        );
        assert!(h.started_rx.try_recv().is_err());

        h.flags
            .set_system_reasons(PauseReasons::from_bits_truncated(
                PauseReasons::SESSION_LOCKED,
            ));
        assert!(!h.flags.capture_allowed(), "stacked reasons must not clear");
        h.flags.set_system_reasons(PauseReasons::default());
        assert!(h.flags.capture_allowed());

        h.submit(GestureKind::Drag, Some(100));
        assert_eq!(h.wait_started(), 1);
        h.release();
        assert!(h.recv_delivery(500).is_some());
        assert_eq!(h.shared.snapshot().discarded_system_pause, 1);
        h.shutdown();
    }

    #[test]
    fn capture_failure_is_reported_without_text() {
        struct FailingBackend;
        impl CaptureBackend for FailingBackend {
            fn capture(&mut self, _: &SelectionOptions) -> platform::Result<PlatformSelection> {
                Err(crate::platform::SelectionError::new(
                    SelectionErrorKind::NoSelection,
                    "no range",
                ))
            }
            fn foreground_window(&mut self) -> Option<isize> {
                Some(5)
            }
        }
        let flags = Arc::new(RuntimeFlags::new(true));
        let shared = PipelineShared::new(4, Arc::clone(&flags));
        let (delivered_tx, delivered_rx) = mpsc::channel();
        let (failures_tx, failures_rx) = mpsc::channel();
        let worker = spawn_worker(
            Arc::clone(&shared),
            WorkerSettings {
                force_get_selection: false,
                wait_ms: 100,
                poll_interval_ms: 5,
                blacklist: Vec::new(),
            },
            Box::new(FailingBackend),
            Box::new(RecordingSink {
                delivered: delivered_tx,
                failures: failures_tx,
            }),
        )
        .unwrap();
        shared.submit_gesture(GestureKind::Drag, Some(5), Point::new(0.0, 0.0), 0);
        let failure = failures_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(failure.code, "no_selection");
        assert_eq!(failure.detail, "no range");
        assert!(delivered_rx.try_recv().is_err());
        assert_eq!(shared.snapshot().capture_failed, 1);
        worker.shutdown();
    }

    #[test]
    fn full_queue_drops_oldest_and_counts_eviction() {
        let flags = Arc::new(RuntimeFlags::new(true));
        let shared = PipelineShared::new(2, Arc::clone(&flags));
        let g1 = shared.submit_gesture(GestureKind::Drag, Some(1), Point::new(0.0, 0.0), 1);
        let g2 = shared.submit_gesture(GestureKind::DoubleClick, Some(1), Point::new(0.0, 0.0), 2);
        let g3 = shared.submit_gesture(GestureKind::TripleClick, Some(1), Point::new(0.0, 0.0), 3);
        let g4 = shared.submit_gesture(GestureKind::LongPress, Some(1), Point::new(0.0, 0.0), 4);
        assert_eq!((g1, g2, g3, g4), (1, 2, 3, 4));
        let stats = shared.snapshot();
        assert_eq!(stats.enqueued, 4);
        assert_eq!(stats.queue_dropped_oldest, 2);
        assert_eq!(stats.gestures_detected, 4);
        assert_eq!(stats.last_gesture, Some(GestureKind::LongPress));
        assert_eq!(shared.queue.len(), 2);
        let first = shared.queue.pop_blocking().unwrap();
        let second = shared.queue.pop_blocking().unwrap();
        assert_eq!(first.generation, 3);
        assert_eq!(first.trigger.gesture(), Some(GestureKind::TripleClick));
        assert_eq!(second.generation, 4);
    }

    #[test]
    fn stress_100_gestures_cancel_and_source_switches_never_deliver_stale() {
        // Shared invariant checked at every sink delivery: the delivered
        // generation must still be the newest and its source window must
        // still be the active backend window at delivery time.
        struct InvariantSink {
            latest: Arc<PipelineShared>,
            window: Arc<Mutex<Option<isize>>>,
            delivered: Sender<DeliveredSelection>,
            violations: Arc<AtomicU64>,
        }
        impl DeliverySink for InvariantSink {
            fn deliver(&mut self, result: DeliveredSelection) {
                let current_window = *self.window.lock().unwrap();
                if !self.latest.is_current(result.generation)
                    || result.source_window != current_window
                {
                    self.violations.fetch_add(1, Ordering::Relaxed);
                }
                let _ = self.delivered.send(result);
            }
            fn fail(&mut self, _: CaptureFailure) {}
        }

        let flags = Arc::new(RuntimeFlags::new(true));
        let shared = PipelineShared::new(8, Arc::clone(&flags));
        let window = Arc::new(Mutex::new(Some(1000)));
        let violations = Arc::new(AtomicU64::new(0));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (delivered_tx, delivered_rx) = mpsc::channel();
        let backend = Box::new(MockBackend {
            window: Arc::clone(&window),
            started_tx,
            release_rx,
            calls: 0,
        });
        let sink = Box::new(InvariantSink {
            latest: Arc::clone(&shared),
            window: Arc::clone(&window),
            delivered: delivered_tx,
            violations: Arc::clone(&violations),
        });
        let worker = spawn_worker(
            Arc::clone(&shared),
            WorkerSettings {
                force_get_selection: true,
                wait_ms: 100,
                poll_interval_ms: 5,
                blacklist: Vec::new(),
            },
            backend,
            sink,
        )
        .unwrap();

        // Long press is handled separately (paste toolbar without capture), so
        // only the selection gestures participate in this capture stress.
        let kinds = [
            GestureKind::Drag,
            GestureKind::DoubleClick,
            GestureKind::TripleClick,
            GestureKind::ShiftClick,
        ];
        let mut delivered_count = 0usize;

        for i in 0..100usize {
            let current = 1000 + i as isize * 10;
            *window.lock().unwrap() = Some(current);
            let kind = kinds[i % kinds.len()];

            match i % 4 {
                // Normal gesture: capture and deliver the newest generation.
                0 => {
                    let gen =
                        shared.submit_gesture(kind, Some(current), Point::new(1.0, 1.0), i as u64);
                    // Drain the started signal (calls accumulate across iterations).
                    let _ = started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    let _ = release_tx.send(());
                    let result = delivered_rx
                        .recv_timeout(Duration::from_secs(2))
                        .expect("normal gesture delivered");
                    assert_eq!(result.generation, gen);
                    assert_eq!(result.source_window, Some(current));
                    delivered_count += 1;
                }
                // Cancel during capture: in-flight result must be discarded.
                1 => {
                    let before_stale = shared.stats.discarded_stale.load(Ordering::Relaxed);
                    shared.submit_gesture(kind, Some(current), Point::new(1.0, 1.0), i as u64);
                    let _ = started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    shared.cancel();
                    let _ = release_tx.send(());
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while shared.stats.discarded_stale.load(Ordering::Relaxed) == before_stale
                        && Instant::now() < deadline
                    {
                        thread::sleep(Duration::from_millis(1));
                    }
                    assert!(shared.stats.discarded_stale.load(Ordering::Relaxed) > before_stale);
                    assert!(delivered_rx.try_recv().is_err());
                }
                // Newer gesture supersedes in-flight capture; older is dropped,
                // newer is delivered.
                2 => {
                    let before_stale = shared.stats.discarded_stale.load(Ordering::Relaxed);
                    shared.submit_gesture(
                        GestureKind::Drag,
                        Some(current),
                        Point::new(1.0, 1.0),
                        i as u64,
                    );
                    let _ = started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    let newest = shared.submit_gesture(
                        GestureKind::ShiftClick,
                        Some(current),
                        Point::new(2.0, 2.0),
                        i as u64,
                    );
                    let _ = release_tx.send(()); // old capture finishes -> discarded
                    let _ = started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    let _ = release_tx.send(()); // newer capture finishes -> delivered
                    let result = delivered_rx
                        .recv_timeout(Duration::from_secs(2))
                        .expect("newest gesture delivered");
                    assert_eq!(result.generation, newest);
                    assert_eq!(result.kind, Some(GestureKind::ShiftClick));
                    assert!(shared.stats.discarded_stale.load(Ordering::Relaxed) > before_stale);
                    delivered_count += 1;
                }
                // Source window switches while capture is in flight: discarded.
                _ => {
                    let before = shared
                        .stats
                        .discarded_source_changed
                        .load(Ordering::Relaxed);
                    shared.submit_gesture(kind, Some(current), Point::new(1.0, 1.0), i as u64);
                    let _ = started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    *window.lock().unwrap() = Some(current + 1);
                    let _ = release_tx.send(());
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while shared
                        .stats
                        .discarded_source_changed
                        .load(Ordering::Relaxed)
                        == before
                        && Instant::now() < deadline
                    {
                        thread::sleep(Duration::from_millis(1));
                    }
                    assert!(
                        shared
                            .stats
                            .discarded_source_changed
                            .load(Ordering::Relaxed)
                            > before
                    );
                    assert!(delivered_rx.try_recv().is_err());
                }
            }
        }

        assert_eq!(
            violations.load(Ordering::Relaxed),
            0,
            "stale result was delivered"
        );
        let stats = shared.snapshot();
        assert_eq!(stats.delivered as usize, delivered_count);
        assert!(stats.discarded_stale > 0);
        assert!(stats.discarded_source_changed > 0);
        // 100 iterations submit one gesture each, and the 25 "newer gesture
        // supersedes" iterations submit a second one: 125 jobs, each of which
        // starts a capture (25 of those results are discarded as stale).
        assert_eq!(stats.captures_started, 125);
        worker.shutdown();
    }

    #[test]
    fn blacklisted_app_is_dropped_before_capture() {
        struct BlockedBackend {
            capture_called: Arc<AtomicBool>,
        }
        impl CaptureBackend for BlockedBackend {
            fn capture(&mut self, _: &SelectionOptions) -> platform::Result<PlatformSelection> {
                self.capture_called.store(true, Ordering::Relaxed);
                unreachable!("blacklisted app must not reach capture");
            }
            fn foreground_window(&mut self) -> Option<isize> {
                Some(4242)
            }
            fn app_id_for_window(&mut self, _: isize) -> Option<String> {
                Some("C:\\Apps\\Blocked.exe".into())
            }
        }

        let flags = Arc::new(RuntimeFlags::new(true));
        let shared = PipelineShared::new(4, Arc::clone(&flags));
        let capture_called = Arc::new(AtomicBool::new(false));
        let mut backend = BlockedBackend {
            capture_called: Arc::clone(&capture_called),
        };
        let (delivered_tx, delivered_rx) = mpsc::channel();
        let (failures_tx, _) = mpsc::channel();
        let mut sink = RecordingSink {
            delivered: delivered_tx,
            failures: failures_tx,
        };
        let settings = WorkerSettings {
            force_get_selection: true,
            wait_ms: 100,
            poll_interval_ms: 5,
            blacklist: vec!["*\\blocked.exe".into()],
        };
        let generation =
            shared.submit_gesture(GestureKind::Drag, Some(4242), Point::new(5.0, 5.0), 0);
        shared.queue.clear(); // drive process_job directly
        let job = GestureJob {
            generation,
            trigger: TriggerKind::Gesture(GestureKind::Drag),
            source_window: Some(4242),
            trigger_pos: Point::new(5.0, 5.0),
            submitted_at_ms: 0,
        };
        process_job(&shared, &settings, &mut backend, &mut sink, job.clone());

        let stats = shared.snapshot();
        assert_eq!(stats.blocked_blacklist, 1);
        assert_eq!(stats.captures_started, 0);
        assert_eq!(stats.delivered, 0);
        assert!(!capture_called.load(Ordering::Relaxed));
        assert!(delivered_rx.try_recv().is_err());

        // A non-matching rule does not block the same window.
        let allowed = WorkerSettings {
            blacklist: vec!["*\\other.exe".into(), "https://blocked.example/*".into()],
            ..settings
        };
        let generation = shared.latest_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let job = GestureJob { generation, ..job };
        // Use a counting backend that tolerates capture so we only assert the
        // blacklist check did not drop it.
        struct CountingBackend {
            window: Option<isize>,
        }
        impl CaptureBackend for CountingBackend {
            fn capture(&mut self, _: &SelectionOptions) -> platform::Result<PlatformSelection> {
                Ok(PlatformSelection {
                    text: "text".into(),
                    bounds: None,
                    source: SelectionSource::Uia,
                    source_window: self.window,
                    source_app: Some("C:\\Apps\\Blocked.exe".into()),
                    elapsed_ms: 1,
                })
            }
            fn foreground_window(&mut self) -> Option<isize> {
                self.window
            }
            fn app_id_for_window(&mut self, _: isize) -> Option<String> {
                Some("C:\\Apps\\Blocked.exe".into())
            }
        }
        let mut counting = CountingBackend { window: Some(4242) };
        let mut sink2 = RecordingSink {
            delivered: mpsc::channel().0,
            failures: mpsc::channel().0,
        };
        process_job(&shared, &allowed, &mut counting, &mut sink2, job);
        let stats = shared.snapshot();
        assert_eq!(stats.blocked_blacklist, 1);
        assert_eq!(stats.captures_started, 1);
        assert_eq!(stats.delivered, 1);
    }

    #[test]
    fn long_press_requests_paste_toolbar_without_capturing_selection() {
        struct NoCaptureBackend;
        impl CaptureBackend for NoCaptureBackend {
            fn capture(&mut self, _: &SelectionOptions) -> platform::Result<PlatformSelection> {
                panic!("long press must not capture a selection");
            }
            fn foreground_window(&mut self) -> Option<isize> {
                Some(77)
            }
            fn app_id_for_window(&mut self, _: isize) -> Option<String> {
                Some("C:\\Apps\\Note.exe".into())
            }
        }
        struct LongPressSink {
            long_presses: Sender<LongPressRequest>,
            delivered: Sender<DeliveredSelection>,
            failures: Sender<CaptureFailure>,
        }
        impl DeliverySink for LongPressSink {
            fn deliver(&mut self, result: DeliveredSelection) {
                let _ = self.delivered.send(result);
            }
            fn fail(&mut self, failure: CaptureFailure) {
                let _ = self.failures.send(failure);
            }
            fn long_press(&mut self, request: LongPressRequest) {
                let _ = self.long_presses.send(request);
            }
        }

        let flags = Arc::new(RuntimeFlags::new(true));
        let shared = PipelineShared::new(4, Arc::clone(&flags));
        let (long_press_tx, long_press_rx) = mpsc::channel();
        let (delivered_tx, delivered_rx) = mpsc::channel();
        let (failures_tx, failures_rx) = mpsc::channel();
        let mut sink = LongPressSink {
            long_presses: long_press_tx,
            delivered: delivered_tx,
            failures: failures_tx,
        };
        let mut backend = NoCaptureBackend;
        let settings = WorkerSettings {
            force_get_selection: true,
            wait_ms: 100,
            poll_interval_ms: 5,
            blacklist: Vec::new(),
        };
        let generation =
            shared.submit_gesture(GestureKind::LongPress, Some(77), Point::new(12.0, 34.0), 9);
        shared.queue.clear(); // drive process_job directly
        let job = GestureJob {
            generation,
            trigger: TriggerKind::Gesture(GestureKind::LongPress),
            source_window: Some(77),
            trigger_pos: Point::new(12.0, 34.0),
            submitted_at_ms: 9,
        };
        process_job(&shared, &settings, &mut backend, &mut sink, job);

        let request = long_press_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("long press request");
        assert_eq!(request.generation, generation);
        assert_eq!(request.trigger_pos, Point::new(12.0, 34.0));
        assert_eq!(request.source_window, Some(77));
        assert_eq!(request.source_app.as_deref(), Some("C:\\Apps\\Note.exe"));
        assert!(delivered_rx.try_recv().is_err());
        assert!(failures_rx.try_recv().is_err());
        let stats = shared.snapshot();
        assert_eq!(stats.captures_started, 0);
        assert_eq!(stats.delivered, 0);
        assert_eq!(stats.capture_failed, 0);
    }

    #[test]
    fn keyboard_shortcut_job_uses_non_mouse_options_and_delivers_shortcut_name() {
        struct ShortcutBackend {
            seen_mouse: Arc<AtomicBool>,
        }
        impl CaptureBackend for ShortcutBackend {
            fn capture(
                &mut self,
                options: &SelectionOptions,
            ) -> platform::Result<PlatformSelection> {
                self.seen_mouse
                    .store(options.mouse_triggered, Ordering::Relaxed);
                Ok(PlatformSelection {
                    text: "shortcut-text".into(),
                    bounds: None,
                    source: SelectionSource::ClipboardFallback,
                    source_window: Some(77),
                    source_app: Some("C:\\Apps\\Note.exe".into()),
                    elapsed_ms: 2,
                })
            }
            fn foreground_window(&mut self) -> Option<isize> {
                Some(77)
            }
        }
        let flags = Arc::new(RuntimeFlags::new(true));
        let shared = PipelineShared::new(4, Arc::clone(&flags));
        let generation =
            shared.submit_shortcut("Control+Shift+KeyS", Some(77), Point::new(123.0, 45.0), 9);
        assert_eq!(generation, 1);
        let stats = shared.snapshot();
        assert_eq!(stats.shortcuts_detected, 1);
        assert_eq!(stats.gestures_detected, 0);
        assert_eq!(stats.last_gesture, None);
        assert_eq!(shared.queue.len(), 1);
        let job = shared.queue.try_pop().expect("queued shortcut job");
        assert_eq!(
            job.trigger,
            TriggerKind::Shortcut("Control+Shift+KeyS".into())
        );
        assert_eq!(job.trigger_pos, Point::new(123.0, 45.0));

        let (delivered_tx, delivered_rx) = mpsc::channel();
        let (failures_tx, _) = mpsc::channel();
        let mut sink = RecordingSink {
            delivered: delivered_tx,
            failures: failures_tx,
        };
        let seen_mouse = Arc::new(AtomicBool::new(true));
        let mut backend = ShortcutBackend {
            seen_mouse: Arc::clone(&seen_mouse),
        };
        let settings = WorkerSettings {
            force_get_selection: true,
            wait_ms: 50,
            poll_interval_ms: 5,
            blacklist: Vec::new(),
        };
        process_job(&shared, &settings, &mut backend, &mut sink, job);
        assert!(
            !seen_mouse.load(Ordering::Relaxed),
            "keyboard shortcuts are not mouse-triggered"
        );
        let result = delivered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("delivered");
        assert_eq!(result.generation, 1);
        assert_eq!(result.shortcut, "Control+Shift+KeyS");
        assert_eq!(result.kind, None);
        assert_eq!(result.trigger_pos, Point::new(123.0, 45.0));
        assert_eq!(shared.snapshot().delivered, 1);
    }

    #[test]
    fn updating_the_settings_cell_applies_to_the_next_job() {
        struct StaticBackend {
            window: Option<isize>,
            app: String,
        }
        impl CaptureBackend for StaticBackend {
            fn capture(&mut self, _: &SelectionOptions) -> platform::Result<PlatformSelection> {
                Ok(PlatformSelection {
                    text: "text".into(),
                    bounds: None,
                    source: SelectionSource::Uia,
                    source_window: self.window,
                    source_app: Some(self.app.clone()),
                    elapsed_ms: 1,
                })
            }
            fn foreground_window(&mut self) -> Option<isize> {
                self.window
            }
            fn app_id_for_window(&mut self, _: isize) -> Option<String> {
                Some(self.app.clone())
            }
        }

        let flags = Arc::new(RuntimeFlags::new(true));
        let shared = PipelineShared::new(4, Arc::clone(&flags));
        let (delivered_tx, delivered_rx) = mpsc::channel();
        let (failures_tx, _) = mpsc::channel();
        let settings = Arc::new(Mutex::new(WorkerSettings {
            force_get_selection: true,
            wait_ms: 50,
            poll_interval_ms: 5,
            blacklist: vec!["*\\blocked.exe".into()],
        }));
        let worker = spawn_worker_with_settings(
            Arc::clone(&shared),
            Arc::clone(&settings),
            Box::new(StaticBackend {
                window: Some(42),
                app: "C:\\Apps\\Blocked.exe".into(),
            }),
            Box::new(RecordingSink {
                delivered: delivered_tx,
                failures: failures_tx,
            }),
        )
        .expect("spawn worker");

        // The configured blacklist blocks the app before any capture.
        shared.submit_gesture(GestureKind::Drag, Some(42), Point::new(1.0, 1.0), 0);
        assert!(
            delivered_rx
                .recv_timeout(Duration::from_millis(300))
                .is_err(),
            "blacklisted app must not be captured"
        );
        assert_eq!(shared.snapshot().blocked_blacklist, 1);

        // Saving an empty blacklist applies to the very next job.
        let mut next = settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
        next.blacklist.clear();
        worker.update_settings(next);
        shared.submit_gesture(GestureKind::Drag, Some(42), Point::new(1.0, 1.0), 1);
        let delivered = delivered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("delivery after the settings update");
        assert_eq!(delivered.text, "text");
        worker.shutdown();
    }
}
