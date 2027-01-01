//! Pure logic units for RustyText.
//!
//! No Windows API, no WebView, no network and no global state. All functions in
//! this crate are deterministic and unit-testable, which also makes them the
//! right units to check with rust-anything.

pub mod ai;
pub mod blacklist;
pub mod config;
pub mod constants;
pub mod executor;
pub mod extensions;
pub mod gesture;
pub mod history;
pub mod import;
pub mod js;
pub mod latex;
pub mod llm;
pub mod location;
pub mod matcher;
pub mod model;
pub mod ocr;
pub mod queue;
pub mod script;
pub mod secrets;
pub mod selection;
pub mod shortcut;
pub mod stability;
pub mod template;
pub mod toolbar;
