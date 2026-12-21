//! Hot-swappable configuration snapshot shared by every long-lived component.
//!
//! The hook thread, the capture worker, the AI engine, the matcher support and
//! the toolbar window are all created once at start-up. Before this module they
//! each froze an `Arc<ConfigFile>` clone, so a saved shortcut/rule only took
//! effect after a restart. [`ConfigCell`] keeps one snapshot that every reader
//! loads per use and the settings window replaces in place.
//!
//! Readers always take a whole `Arc<ConfigFile>` snapshot, so a single
//! delivery or AI turn never observes a half-applied configuration, and
//! replacing the snapshot never touches in-flight work (an AI session keeps the
//! provider it resolved when it started).

use std::sync::{Arc, Mutex};

use rustytext_core::model::ConfigFile;

/// Shared, replaceable configuration snapshot.
#[derive(Clone)]
pub struct ConfigCell {
    inner: Arc<Mutex<Arc<ConfigFile>>>,
}

impl ConfigCell {
    pub fn new(config: Arc<ConfigFile>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(config)),
        }
    }

    /// Current snapshot. Cheap: clones an `Arc`, never the config itself.
    pub fn load(&self) -> Arc<ConfigFile> {
        Arc::clone(&self.inner.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Replaces the snapshot. Subsequent loads observe the new configuration;
    /// work already holding a snapshot keeps using the old one.
    pub fn store(&self, config: Arc<ConfigFile>) {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = config;
    }
}

impl From<Arc<ConfigFile>> for ConfigCell {
    fn from(config: Arc<ConfigFile>) -> Self {
        Self::new(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustytext_core::model::Shortcut;

    #[test]
    fn store_replaces_the_snapshot_without_touching_held_clones() {
        let cell = ConfigCell::new(Arc::new(ConfigFile::default()));
        let before = cell.load();
        assert!(before.shortcuts.is_empty());

        let mut next = ConfigFile::default();
        next.shortcuts
            .insert("Control+Shift+KeyA".into(), Shortcut::default());
        cell.store(Arc::new(next));

        assert_eq!(cell.load().shortcuts.len(), 1);
        // A snapshot taken before the swap is unaffected.
        assert!(before.shortcuts.is_empty());
    }

    #[test]
    fn clones_share_one_snapshot() {
        let cell = ConfigCell::new(Arc::new(ConfigFile::default()));
        let other = cell.clone();
        let mut next = ConfigFile::default();
        next.settings.enabled = false;
        other.store(Arc::new(next));
        assert!(!cell.load().settings.enabled);
    }
}
