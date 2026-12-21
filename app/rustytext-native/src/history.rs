//! Process-owned history store (T14).
//!
//! Thin thread-safe wrapper around [`rustytext_core::history`]: the worker/UI
//! threads call [`HistoryHandle`] to prepend accepted action records, persist
//! them atomically to the dedicated history file and enforce the configured
//! `historySize` cap. Log lines contain only counts/codes — never selection,
//! clipboard or result text.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;

use rustytext_core::history as core_history;
use rustytext_core::model::Entry;

/// Snapshot for diagnostics/UI (no text contents).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryStatsSnapshot {
    pub entries: usize,
    pub cap: i64,
    pub pushed: u64,
    pub removed: u64,
    pub cleared: u64,
    pub save_errors: u64,
    pub load_error: Option<&'static str>,
}

pub struct HistoryHandle {
    path: PathBuf,
    log_path: PathBuf,
    cap: AtomicI64,
    entries: Mutex<Vec<Entry>>,
    pushed: AtomicU64,
    removed: AtomicU64,
    cleared: AtomicU64,
    save_errors: AtomicU64,
    load_error: Mutex<Option<&'static str>>,
}

impl HistoryHandle {
    /// Loads persisted history (missing file => empty). Corrupt or oversized
    /// files are quarantined (renamed, never deleted or overwritten) and the
    /// log records only a safe error code.
    pub fn load(path: PathBuf, cap: i64, log_path: PathBuf) -> Self {
        let (entries, load_error) = match core_history::load_history(&path, cap) {
            Ok(entries) => {
                crate::append_log(
                    &log_path,
                    &format!("history loaded count={} cap={}", entries.len(), cap.max(0)),
                );
                (entries, None)
            }
            Err(err) => {
                let quarantined = core_history::quarantine_history(&path);
                crate::append_log(
                    &log_path,
                    &format!(
                        "history load failed code={} quarantined={}",
                        err.code(),
                        quarantined as u8
                    ),
                );
                (Vec::new(), Some(err.code()))
            }
        };
        Self {
            path,
            log_path,
            cap: AtomicI64::new(cap.max(0)),
            entries: Mutex::new(entries),
            pushed: AtomicU64::new(0),
            removed: AtomicU64::new(0),
            cleared: AtomicU64::new(0),
            save_errors: AtomicU64::new(0),
            load_error: Mutex::new(load_error),
        }
    }

    fn lock_entries(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save_locked(&self, entries: &[Entry], cap: i64) -> bool {
        match core_history::save_history_atomic(&self.path, entries, cap) {
            Ok(()) => true,
            Err(err) => {
                self.save_errors.fetch_add(1, Ordering::Relaxed);
                crate::append_log(
                    &self.log_path,
                    &format!("history save failed code={}", err.code()),
                );
                false
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn cap(&self) -> i64 {
        self.cap.load(Ordering::Relaxed)
    }

    /// Copies current entries (newest first) for the settings history view.
    pub fn entries(&self) -> Vec<Entry> {
        self.lock_entries().clone()
    }

    pub fn len(&self) -> usize {
        self.lock_entries().len()
    }

    /// Appends a record (newest first) honoring the cap, then persists.
    pub fn record(&self, entry: Entry) -> bool {
        let cap = self.cap.load(Ordering::Relaxed);
        let mut entries = self.lock_entries();
        core_history::add_entry(&mut entries, entry, cap);
        self.pushed.fetch_add(1, Ordering::Relaxed);
        self.save_locked(&entries, cap)
    }

    /// Updates the cap (e.g. after the settings page is saved), truncates and
    /// persists immediately.
    pub fn set_limit(&self, cap: i64) {
        let cap = cap.max(0);
        self.cap.store(cap, Ordering::Relaxed);
        let mut entries = self.lock_entries();
        entries.truncate(cap as usize);
        self.save_locked(&entries, cap);
    }

    pub fn remove(&self, id: &str) -> bool {
        let cap = self.cap.load(Ordering::Relaxed);
        let mut entries = self.lock_entries();
        let removed = core_history::remove_entry(&mut entries, id);
        if removed {
            self.removed.fetch_add(1, Ordering::Relaxed);
            self.save_locked(&entries, cap);
        }
        removed
    }

    /// Clears all records and persists an empty list. Returns true when the
    /// empty history was saved successfully (even if it was already empty).
    pub fn clear(&self) -> bool {
        let cap = self.cap.load(Ordering::Relaxed);
        let mut entries = self.lock_entries();
        entries.clear();
        self.cleared.fetch_add(1, Ordering::Relaxed);
        self.save_locked(&entries, cap)
    }

    pub fn stats(&self) -> HistoryStatsSnapshot {
        HistoryStatsSnapshot {
            entries: self.len(),
            cap: self.cap(),
            pushed: self.pushed.load(Ordering::Relaxed),
            removed: self.removed.load(Ordering::Relaxed),
            cleared: self.cleared.load(Ordering::Relaxed),
            save_errors: self.save_errors.load(Ordering::Relaxed),
            load_error: *self.load_error.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }
}

/// Self-contained diagnostic used by `--history-smoke` and regression runs:
/// exercises cap enforcement, newest-first order, restart reload, limit
/// changes, removal/clear, corrupt-file quarantine and log safety in a
/// temporary directory (never touches the real application data).
pub fn run_smoke() -> i32 {
    use std::fs;
    let dir = std::env::temp_dir().join(format!(
        "rustytext-native-history-smoke-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    if fs::create_dir_all(&dir).is_err() {
        println!("history_smoke=failed reason=temp_dir");
        return 1;
    }
    let path = dir.join("history.json");
    let log = dir.join("native.log");
    let sentinel = "SMOKE-SECRET-SELECTION-7f3a";
    let make = |id: &str| Entry {
        id: id.into(),
        shortcut: "MouseClick+MouseMove".into(),
        selection: format!("{sentinel}-{id}"),
        clipboard: "clip".into(),
        result: Some(format!("result-{id}")),
        ..Default::default()
    };
    let history = HistoryHandle::load(path.clone(), 3, log.clone());
    for i in 1..=5 {
        let _ = history.record(make(&format!("e{i}")));
    }
    let cap_entries = history.len();
    let order = history
        .entries()
        .iter()
        .map(|e| e.id.clone())
        .collect::<Vec<_>>();
    let newest_first = order == vec!["e5", "e4", "e3"];
    let reloaded = HistoryHandle::load(path.clone(), 3, log.clone());
    let reload =
        reloaded.len() == 3 && reloaded.entries()[0].id == "e5" && reloaded.entries()[2].id == "e3";
    let log_text = fs::read_to_string(&log).unwrap_or_default();
    let log_safe = !log_text.contains(sentinel) && !log_text.contains("result-e");
    let reloaded2 = HistoryHandle::load(path.clone(), 1, log.clone());
    let limit_change = reloaded2.len() == 1 && reloaded2.entries()[0].id == "e5";
    let removed = reloaded2.remove("e5") && reloaded2.len() == 0;
    let cleared = reloaded2.clear();
    let empty_after_clear = HistoryHandle::load(path.clone(), 3, log.clone()).len() == 0;
    let leftovers = fs::read_dir(&dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
                .count()
        })
        .unwrap_or(0)
        == 0;
    let _ = fs::remove_dir_all(&dir);
    let ok = cap_entries == 3
        && newest_first
        && reload
        && log_safe
        && limit_change
        && removed
        && cleared
        && empty_after_clear
        && leftovers;
    println!("history_cap_entries={cap_entries}");
    println!("history_newest_first={}", newest_first as u8);
    println!("history_reload={}", reload as u8);
    println!("history_log_safe={}", log_safe as u8);
    println!("history_limit_change={}", limit_change as u8);
    println!("history_remove={}", removed as u8);
    println!("history_clear={}", (cleared && empty_after_clear) as u8);
    println!("history_temp_clean={}", leftovers as u8);
    println!("history_smoke={}", if ok { "ok" } else { "failed" });
    if ok {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rustytext-native-history-{}-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            n
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(id: &str, secret: &str) -> Entry {
        Entry {
            id: id.into(),
            shortcut: "MouseClick+MouseMove".into(),
            selection: secret.into(),
            result: Some(format!("result-{secret}")),
            ..Default::default()
        }
    }

    #[test]
    fn records_cap_and_reload_on_restart() {
        let dir = temp_dir("restart");
        let path = dir.join("history.json");
        let log = dir.join("native.log");
        let history = HistoryHandle::load(path.clone(), 3, log.clone());
        assert!(history.entries().is_empty());

        for i in 1..=5 {
            assert!(history.record(entry(&format!("id{i}"), &format!("secret-{i}"))));
        }
        let stored = history.entries();
        assert_eq!(
            stored.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["id5", "id4", "id3"]
        );
        assert_eq!(history.stats().pushed, 5);

        // Simulated restart restores the same newest-first records.
        let reloaded = HistoryHandle::load(path.clone(), 3, log.clone());
        let stored = reloaded.entries();
        assert_eq!(
            stored.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["id5", "id4", "id3"]
        );
        assert_eq!(stored[0].selection, "secret-5");

        // Lower cap applies on restart and truncates in memory.
        let reloaded = HistoryHandle::load(path.clone(), 1, log.clone());
        assert_eq!(reloaded.entries().len(), 1);
        assert_eq!(reloaded.entries()[0].id, "id5");

        // Log never contains user text.
        let log_text = fs::read_to_string(&log).unwrap_or_default();
        assert!(
            !log_text.contains("secret"),
            "log leaked history text: {log_text}"
        );
        assert!(log_text.contains("history loaded count=3"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_limit_remove_and_clear_persist() {
        let dir = temp_dir("ops");
        let path = dir.join("history.json");
        let log = dir.join("native.log");
        let history = HistoryHandle::load(path.clone(), 5, log.clone());
        for i in 1..=4 {
            history.record(entry(&format!("e{i}"), "x"));
        }
        history.set_limit(2);
        assert_eq!(history.cap(), 2);
        let ids = |h: &HistoryHandle| h.entries().iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&history), vec!["e4", "e3"]);
        assert_eq!(
            ids(&HistoryHandle::load(path.clone(), 5, log.clone())),
            vec!["e4", "e3"]
        );

        assert!(history.remove("e4"));
        assert!(!history.remove("missing"));
        assert_eq!(ids(&history), vec!["e3"]);
        let cleared = history.clear();
        assert!(cleared);
        assert!(history.entries().is_empty());
        assert!(HistoryHandle::load(path.clone(), 5, log.clone())
            .entries()
            .is_empty());
        assert!(history.clear(), "empty clear still persists successfully");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_is_quarantined_and_logged_safely() {
        let dir = temp_dir("corrupt");
        let path = dir.join("history.json");
        let log = dir.join("native.log");
        fs::write(&path, b"[not-json-secret-text").unwrap();
        let history = HistoryHandle::load(path.clone(), 3, log.clone());
        assert!(history.entries().is_empty());
        assert_eq!(history.stats().load_error, Some("history_parse_failed"));
        assert!(!path.exists());
        let backups: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("history.json.corrupt-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        let log_text = fs::read_to_string(&log).unwrap_or_default();
        assert!(log_text.contains("history load failed code=history_parse_failed"));
        assert!(!log_text.contains("secret"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_records_preserve_valid_json_and_cap() {
        let dir = temp_dir("concurrent");
        let path = dir.join("history.json");
        let log = dir.join("native.log");
        let history = Arc::new(HistoryHandle::load(path.clone(), 8, log.clone()));
        let mut handles = Vec::new();
        for t in 0..4 {
            let history = Arc::clone(&history);
            handles.push(std::thread::spawn(move || {
                for i in 0..10 {
                    history.record(entry(&format!("t{t}-{i}"), "payload"));
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(history.len(), 8);
        let reloaded = HistoryHandle::load(path.clone(), 8, log.clone());
        assert_eq!(reloaded.len(), 8);
        assert_eq!(history.stats().pushed, 40);
        assert_eq!(history.stats().save_errors, 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
