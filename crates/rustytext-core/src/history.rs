//! Selection history persistence (T14; reference `entries`/`historySize` store).
//!
//! History records contain user text (selection/clipboard/result). They are
//! stored only in the dedicated application-data history file; this module
//! never logs their contents. Log-safe error codes are exposed through
//! [`HistoryError::code`].
//!
//! The on-disk format is a plain JSON array of [`Entry`] values (the same
//! shape as the reference persisted `entries` store), written atomically via a
//! temporary file in the same directory.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::model::Entry;

/// Reference `historySize` default (`persisted('historySize', 5)`).
pub const DEFAULT_HISTORY_SIZE: i64 = 5;
/// Per-text-field character cap applied when persisting history so one huge
/// selection cannot bloat the history file without bound.
pub const MAX_HISTORY_TEXT_CHARS: usize = 200_000;
/// Upper bound on the history file read at startup; larger files are rejected
/// without being overwritten.
pub const MAX_HISTORY_FILE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryError {
    Io,
    Parse,
    TooLarge,
}

impl HistoryError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io => "history_io_failed",
            Self::Parse => "history_parse_failed",
            Self::TooLarge => "history_file_too_large",
        }
    }
}

impl std::fmt::Display for HistoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for HistoryError {}

/// Process-local monotonic counter used to build unique entry ids without an
/// extra UUID dependency.
static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generates a unique, log-safe history entry id (`<ms-hex>-<pid-hex>-<seq>`).
pub fn next_entry_id() -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{:x}-{:x}-{:x}", now_ms, std::process::id(), seq)
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

fn truncate_opt(value: &Option<String>, max: usize) -> Option<String> {
    value.as_ref().map(|text| truncate_chars(text, max))
}

/// Bounds every free-text field of one entry (id kept/assigned separately).
pub fn sanitize_entry(mut entry: Entry) -> Entry {
    entry.selection = truncate_chars(&entry.selection, MAX_HISTORY_TEXT_CHARS);
    entry.clipboard = truncate_chars(&entry.clipboard, MAX_HISTORY_TEXT_CHARS);
    entry.result = truncate_opt(&entry.result, MAX_HISTORY_TEXT_CHARS);
    entry.response = truncate_opt(&entry.response, MAX_HISTORY_TEXT_CHARS);
    entry.system_prompt = truncate_opt(&entry.system_prompt, MAX_HISTORY_TEXT_CHARS);
    if let Some(translation) = entry.translation.as_mut() {
        translation.prompt = truncate_chars(&translation.prompt, MAX_HISTORY_TEXT_CHARS);
        translation.system_prompt =
            truncate_opt(&translation.system_prompt, MAX_HISTORY_TEXT_CHARS);
    }
    entry
}

/// Ensures an entry has a non-empty id and bounded text fields.
pub fn prepare_entry(mut entry: Entry) -> Entry {
    if entry.id.is_empty() {
        entry.id = next_entry_id();
    }
    sanitize_entry(entry)
}

/// Normalizes a restored list: bounded fields, newest first, capped length.
pub fn normalize_entries(entries: Vec<Entry>, cap: i64) -> Vec<Entry> {
    let cap = cap.max(0) as usize;
    entries.into_iter().take(cap).map(sanitize_entry).collect()
}

/// Prepends `entry` (newest first) and truncates to `cap`. Non-positive caps
/// keep nothing, mirroring the reference `slice(0, 0)`.
pub fn add_entry(entries: &mut Vec<Entry>, entry: Entry, cap: i64) {
    entries.insert(0, prepare_entry(entry));
    let cap = cap.max(0) as usize;
    if entries.len() > cap {
        entries.truncate(cap);
    }
}

/// Removes the entry with `id`; returns true when one was removed.
pub fn remove_entry(entries: &mut Vec<Entry>, id: &str) -> bool {
    let before = entries.len();
    entries.retain(|entry| entry.id != id);
    entries.len() != before
}

/// Serializes entries as a compact JSON array.
pub fn serialize_history(entries: &[Entry]) -> Result<String, HistoryError> {
    serde_json::to_string(entries).map_err(|_| HistoryError::Parse)
}

/// Parses a JSON array of entries (tolerates a UTF-8 BOM).
pub fn parse_history(text: &str) -> Result<Vec<Entry>, HistoryError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let entries: Vec<Entry> = serde_json::from_str(text).map_err(|_| HistoryError::Parse)?;
    Ok(entries)
}

/// Loads history from `path`, returning an empty list when the file does not
/// exist. Missing files and parse/limit errors are distinguishable so callers
/// never silently overwrite a corrupt history file.
pub fn load_history(path: &Path, cap: i64) -> Result<Vec<Entry>, HistoryError> {
    let metadata = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(HistoryError::Io),
    };
    if metadata.len() > MAX_HISTORY_FILE_BYTES {
        return Err(HistoryError::TooLarge);
    }
    let text = fs::read_to_string(path).map_err(|_| HistoryError::Io)?;
    Ok(normalize_entries(parse_history(&text)?, cap))
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "history.json".into());
    name.push(format!(".tmp-{}", std::process::id()));
    path.with_file_name(name)
}

/// Atomically writes history: normalizes to `cap`, writes a sibling temp file,
/// fsyncs and renames over the target. Empty history is written as `[]` so an
/// explicit clear is persisted.
pub fn save_history_atomic(path: &Path, entries: &[Entry], cap: i64) -> Result<(), HistoryError> {
    let normalized = normalize_entries(entries.to_vec(), cap);
    let text = serialize_history(&normalized)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|_| HistoryError::Io)?;
    }
    let temp = temp_path_for(path);
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(text.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result.map_err(|_| HistoryError::Io)
}

/// Renames a corrupt/unreadable history file out of the way (never deletes
/// it) so the next save does not overwrite user data. Returns true if moved.
pub fn quarantine_history(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut backup = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "history.json".into());
    backup.push(format!(".corrupt-{stamp}"));
    let backup_path = path.with_file_name(backup);
    fs::rename(path, &backup_path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ActionType, ScriptLang, TranslationPrompt};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rustytext-core-history-{}-{}-{}-{}",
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

    fn entry(id: &str) -> Entry {
        Entry {
            id: id.into(),
            shortcut: "MouseClick+MouseMove".into(),
            datetime: "2026-12-19T00:00:00.000Z".into(),
            clipboard: "clip".into(),
            selection: "selected".into(),
            action_type: Some(ActionType::Builtin),
            action_label: Some("trim".into()),
            result: Some("trimmed".into()),
            ..Default::default()
        }
    }

    #[test]
    fn history_default_matches_reference() {
        assert_eq!(DEFAULT_HISTORY_SIZE, 5);
        assert_eq!(crate::model::Settings::default().history_size, 5);
    }

    #[test]
    fn add_entry_prepends_caps_and_assigns_ids() {
        let mut entries = Vec::new();
        add_entry(&mut entries, entry("old"), 2);
        add_entry(&mut entries, entry("new"), 2);
        assert_eq!(
            entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["new", "old"]
        );
        add_entry(&mut entries, Entry::default(), 2);
        assert_eq!(entries.len(), 2);
        assert!(!entries[0].id.is_empty(), "missing id is generated");
        assert_eq!(entries[1].id, "new");

        // Non-positive caps keep nothing, like reference `slice(0, 0)`.
        add_entry(&mut entries, entry("zero"), 0);
        assert!(entries.is_empty());
        add_entry(&mut entries, entry("neg"), -3);
        assert!(entries.is_empty());
    }

    #[test]
    fn remove_and_clear_semantics() {
        let mut entries = vec![entry("a"), entry("b"), entry("a2")];
        assert!(remove_entry(&mut entries, "b"));
        assert!(!remove_entry(&mut entries, "missing"));
        assert_eq!(entries.len(), 2);
        entries.clear();
        assert!(entries.is_empty());
    }

    #[test]
    fn fields_are_bounded_on_add_and_load() {
        let huge = "x".repeat(MAX_HISTORY_TEXT_CHARS + 25);
        let mut e = entry("big");
        e.selection = huge.clone();
        e.clipboard = huge.clone();
        e.result = Some(huge.clone());
        e.response = Some(huge.clone());
        e.system_prompt = Some(huge.clone());
        e.translation = Some(TranslationPrompt {
            prompt: huge.clone(),
            system_prompt: Some(huge.clone()),
            target_language: "zh".into(),
        });
        let prepared = prepare_entry(e);
        assert_eq!(prepared.selection.chars().count(), MAX_HISTORY_TEXT_CHARS);
        assert_eq!(prepared.clipboard.chars().count(), MAX_HISTORY_TEXT_CHARS);
        assert_eq!(
            prepared.result.as_ref().unwrap().chars().count(),
            MAX_HISTORY_TEXT_CHARS
        );
        assert_eq!(
            prepared
                .translation
                .as_ref()
                .unwrap()
                .prompt
                .chars()
                .count(),
            MAX_HISTORY_TEXT_CHARS
        );
    }

    #[test]
    fn atomic_save_and_reload_roundtrip_caps_and_cleans_temp_files() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("history.json");
        // Missing file loads as empty.
        assert!(load_history(&path, 5).unwrap().is_empty());

        let mut e = entry("one");
        e.script_lang = Some(ScriptLang::Python);
        e.case_label = Some("url".into());
        let mut entries = vec![e, entry("two"), entry("three")];
        save_history_atomic(&path, &entries, 2).unwrap();
        let loaded = load_history(&path, 2).unwrap();
        assert_eq!(
            loaded.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["one", "two"]
        );
        assert_eq!(loaded[0].script_lang, Some(ScriptLang::Python));
        assert_eq!(loaded[0].case_label.as_deref(), Some("url"));

        // Loading with a smaller cap truncates in memory.
        let loaded_small = load_history(&path, 1).unwrap();
        assert_eq!(loaded_small.len(), 1);
        assert_eq!(loaded_small[0].id, "one");

        // Clearing persists an empty array.
        entries.clear();
        save_history_atomic(&path, &entries, 0).unwrap();
        assert!(load_history(&path, 5).unwrap().is_empty());
        assert!(load_history(&path, 0).unwrap().is_empty());

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_or_oversized_history_is_reported_and_quarantined() {
        let dir = temp_dir("corrupt");
        let path = dir.join("history.json");
        fs::write(&path, b"{not json").unwrap();
        assert_eq!(load_history(&path, 5), Err(HistoryError::Parse));
        assert!(quarantine_history(&path));
        assert!(!path.exists());
        let backups: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1, "corrupt file is preserved, not deleted");

        // Oversized file is rejected by metadata before reading.
        let big = dir.join("big.json");
        let file = fs::File::create(&big).unwrap();
        file.set_len(MAX_HISTORY_FILE_BYTES + 1).unwrap();
        drop(file);
        assert_eq!(load_history(&big, 5), Err(HistoryError::TooLarge));
        assert_eq!(HistoryError::TooLarge.code(), "history_file_too_large");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bom_is_tolerated_and_ids_are_unique() {
        let parsed = parse_history("\u{feff}[{\"id\":\"x\",\"selection\":\"s\"}]").unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "x");
        assert_eq!(parse_history("{}"), Err(HistoryError::Parse));
        let a = next_entry_id();
        let b = next_entry_id();
        assert_ne!(a, b);
    }
}
