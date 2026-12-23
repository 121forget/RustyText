//! Native [`MatcherSupport`] implementation (T14).
//!
//! - Natural language: Lingua with the same 10 languages/features and
//!   `minimum_relative_distance(0.15)` as the reference native command. The
//!   models are only loaded when a rule targets a natural language case.
//! - Programming language: deterministic syntax/keyword heuristic
//!   ([`rustytext_core::matcher::detect_programming_languages`]); the reference
//!   guesslang model is not bundled.
//! - Custom ML models: explicitly unsupported — trained models live in the
//!   old WebView storage (`.settings.dat`) which is never migrated, and the
//!   TensorFlow.js inference runtime is not embedded. Rules using `model-*`
//!   simply do not match.
//! - Predicates: JavaScript `matches(data)` evaluated through the on-demand
//!   external runtime ([`ScriptRunner`]); missing runtimes/errors make the
//!   predicate not match and are counted for diagnostics.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use lingua::{LanguageDetector, LanguageDetectorBuilder};
use rustytext_core::matcher::{
    detect_programming_languages, MatcherSupport, ProgrammingLanguageResult,
};
use rustytext_core::model::{PredicateData, NATURAL_CASES};

use crate::config_cell::ConfigCell;
use crate::script::ScriptRunner;

/// Diagnostic counters (no text or script source).
#[derive(Default)]
pub struct MatcherStats {
    pub natural_calls: AtomicU64,
    pub programming_calls: AtomicU64,
    pub predicate_calls: AtomicU64,
    pub predicate_true: AtomicU64,
    pub predicate_false: AtomicU64,
    pub predicate_errors: AtomicU64,
    pub predicate_missing_runtime: AtomicU64,
    pub model_calls: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MatcherStatsSnapshot {
    pub natural_calls: u64,
    pub programming_calls: u64,
    pub predicate_calls: u64,
    pub predicate_true: u64,
    pub predicate_false: u64,
    pub predicate_errors: u64,
    pub predicate_missing_runtime: u64,
    pub model_calls: u64,
}

pub struct AppMatcherSupport {
    config: ConfigCell,
    scripts: Arc<ScriptRunner>,
    stats: MatcherStats,
}

impl AppMatcherSupport {
    #[cfg(test)]
    pub fn new(config: Arc<rustytext_core::model::ConfigFile>, scripts: Arc<ScriptRunner>) -> Self {
        Self::with_config_cell(ConfigCell::new(config), scripts)
    }

    /// Shares a hot-swappable snapshot so saved custom recognitions apply to
    /// the next match without a restart.
    pub fn with_config_cell(config: ConfigCell, scripts: Arc<ScriptRunner>) -> Self {
        Self {
            config,
            scripts,
            stats: MatcherStats::default(),
        }
    }

    pub fn stats(&self) -> MatcherStatsSnapshot {
        MatcherStatsSnapshot {
            natural_calls: self.stats.natural_calls.load(Ordering::Relaxed),
            programming_calls: self.stats.programming_calls.load(Ordering::Relaxed),
            predicate_calls: self.stats.predicate_calls.load(Ordering::Relaxed),
            predicate_true: self.stats.predicate_true.load(Ordering::Relaxed),
            predicate_false: self.stats.predicate_false.load(Ordering::Relaxed),
            predicate_errors: self.stats.predicate_errors.load(Ordering::Relaxed),
            predicate_missing_runtime: self.stats.predicate_missing_runtime.load(Ordering::Relaxed),
            model_calls: self.stats.model_calls.load(Ordering::Relaxed),
        }
    }
}

/// Reuse a lazily initialized detector for both matching rules and translation.
pub fn detect_natural_language(text: &str) -> Option<&'static str> {
    static DETECTOR: OnceLock<LanguageDetector> = OnceLock::new();
    if text.trim().is_empty() {
        return None;
    }
    let detector = DETECTOR.get_or_init(|| {
        LanguageDetectorBuilder::from_all_languages()
            .with_minimum_relative_distance(0.15)
            .build()
    });
    let code = detector
        .detect_language_of(text)?
        .iso_code_639_1()
        .to_string();
    NATURAL_CASES
        .iter()
        .find(|(value, _)| *value == code)
        .map(|(value, _)| *value)
}

impl MatcherSupport for AppMatcherSupport {
    fn natural_language(&self, text: &str) -> Option<String> {
        self.stats.natural_calls.fetch_add(1, Ordering::Relaxed);
        detect_natural_language(text).map(str::to_string)
    }

    fn programming_languages(&self, text: &str) -> Vec<ProgrammingLanguageResult> {
        self.stats.programming_calls.fetch_add(1, Ordering::Relaxed);
        detect_programming_languages(text)
    }

    fn model_confidence(&self, _model_id: &str, _text: &str) -> Option<f64> {
        self.stats.model_calls.fetch_add(1, Ordering::Relaxed);
        // Custom ML models are not migrated or inferred (see module docs).
        None
    }

    fn predicate_matches(&self, predicate_id: &str, data: &PredicateData) -> Option<bool> {
        self.stats.predicate_calls.fetch_add(1, Ordering::Relaxed);
        let config = self.config.load();
        let predicate = config
            .predicates
            .iter()
            .find(|p| p.id == predicate_id && !p.script.trim().is_empty())?;
        match self
            .scripts
            .run_predicate(&predicate.script, &data.selection, &data.app_id)
        {
            Ok(true) => {
                self.stats.predicate_true.fetch_add(1, Ordering::Relaxed);
                Some(true)
            }
            Ok(false) => {
                self.stats.predicate_false.fetch_add(1, Ordering::Relaxed);
                Some(false)
            }
            Err(rustytext_core::script::ScriptError::MissingRuntime(_)) => {
                self.stats
                    .predicate_missing_runtime
                    .fetch_add(1, Ordering::Relaxed);
                None
            }
            Err(_) => {
                self.stats.predicate_errors.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }
}

/// Adapter so one [`AppMatcherSupport`] (with shared diagnostics counters) can
/// be handed to the worker-side `ActionSink` as a boxed trait object.
pub struct SharedMatcherSupport(pub Arc<AppMatcherSupport>);

impl MatcherSupport for SharedMatcherSupport {
    fn extension_matches(&self, key: &str, text: &str) -> bool {
        crate::third_party_extensions::matches(key, text)
    }

    fn extension_action_name(&self, key: &str) -> Option<String> {
        crate::third_party_extensions::action_name(key)
    }
    fn natural_language(&self, text: &str) -> Option<String> {
        self.0.natural_language(text)
    }

    fn programming_languages(&self, text: &str) -> Vec<ProgrammingLanguageResult> {
        self.0.programming_languages(text)
    }

    fn model_confidence(&self, model_id: &str, text: &str) -> Option<f64> {
        self.0.model_confidence(model_id, text)
    }

    fn predicate_matches(&self, predicate_id: &str, data: &PredicateData) -> Option<bool> {
        self.0.predicate_matches(predicate_id, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustytext_core::matcher::match_one;
    use rustytext_core::model::{ConfigFile, Predicate, Rule};

    #[test]
    fn natural_language_uses_lingua_on_demand_for_supported_languages() {
        let config = Arc::new(ConfigFile::default());
        let support = AppMatcherSupport::new(config, Arc::new(ScriptRunner::without_runtimes()));
        assert_eq!(
            support.natural_language("This is a simple English sentence for detection."),
            Some("en".into())
        );
        assert_eq!(
            support.natural_language("这是一个用于测试自然语言识别的中文句子。"),
            Some("zh".into())
        );
        assert_eq!(
            support.natural_language("Ceci est une phrase française simple."),
            Some("fr".into())
        );
        // Blank input skips detection and reports unknown.
        assert_eq!(support.natural_language("   "), None);
        let stats = support.stats();
        assert_eq!(stats.natural_calls, 4);
    }

    #[test]
    fn programming_heuristic_and_model_boundary_are_reported() {
        let mut config = ConfigFile::default();
        config.models.push(rustytext_core::model::Model {
            id: "m1".into(),
            threshold: 0.5,
            model_trained: Some(true),
            ..Default::default()
        });
        let support =
            AppMatcherSupport::new(Arc::new(config), Arc::new(ScriptRunner::without_runtimes()));
        let langs = support.programming_languages("fn main() {\n    println!(\"x\");\n}\n");
        assert_eq!(langs[0].language_id, "rs");
        assert!(support.model_confidence("m1", "text").is_none());
        let stats = support.stats();
        assert_eq!(stats.programming_calls, 1);
        assert_eq!(stats.model_calls, 1);
    }

    #[test]
    fn predicate_uses_external_js_runtime_or_reports_missing() {
        let mut config = ConfigFile::default();
        config.predicates.push(Predicate {
            id: "p".into(),
            script: "function matches(data){ return data.selection.length === 3; }".into(),
            ..Default::default()
        });
        let config = Arc::new(config);

        // Without any runtime: no match, missing runtime counted.
        let missing = AppMatcherSupport::new(
            Arc::clone(&config),
            Arc::new(ScriptRunner::without_runtimes()),
        );
        let data = PredicateData {
            selection: "abc".into(),
            app_id: "app.exe".into(),
        };
        assert_eq!(missing.predicate_matches("p", &data), None);
        assert_eq!(missing.stats().predicate_missing_runtime, 1);
        assert_eq!(missing.predicate_matches("unknown", &data), None);

        // With a real JS runtime when available: boolean result drives matching.
        let scripts = Arc::new(ScriptRunner::new());
        if scripts
            .run_predicate("function matches(){ return true; }", "", "")
            .is_err()
        {
            eprintln!("skipping predicate runtime check: no JavaScript runtime discovered");
            return;
        }
        let support = AppMatcherSupport::new(Arc::clone(&config), scripts);
        assert_eq!(support.predicate_matches("p", &data), Some(true));
        let other = PredicateData {
            selection: "abcd".into(),
            app_id: "app.exe".into(),
        };
        assert_eq!(support.predicate_matches("p", &other), Some(false));
        let stats = support.stats();
        assert_eq!(stats.predicate_true, 1);
        assert_eq!(stats.predicate_false, 1);

        // Full matcher chain with the native support.
        let rules = vec![Rule {
            id: "r".into(),
            case: "predicate-p".into(),
            action: "copy".into(),
            ..Default::default()
        }];
        let matched = match_one("abc", &rules, "app.exe", &config, &support).unwrap();
        assert_eq!(matched.case_label.as_deref(), Some("p"));
    }
}
