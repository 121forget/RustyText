//! Credential splitting for at-rest protection (T13).
//!
//! The config file stores non-secret configuration only. API keys are split
//! into a [`SecretBundle`] that the native app encrypts with Windows DPAPI in a
//! sibling `secrets.dat` file (see `app/rustytext-native/src/credential_store.rs`).
//! Core stays platform-independent so these rules are unit-testable.

use serde::{Deserialize, Serialize};

use crate::model::ConfigFile;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSecret {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub api_key: String,
}

/// Every secret that must not be written to `config.json` in plaintext.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretBundle {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub openrouter_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub openai_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub anthropic_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gemini_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub xai_api_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub deepseek_api_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_api_keys: Vec<ProviderSecret>,
}

impl SecretBundle {
    pub fn is_empty(&self) -> bool {
        self.openrouter_api_key.is_empty()
            && self.openai_api_key.is_empty()
            && self.anthropic_api_key.is_empty()
            && self.gemini_api_key.is_empty()
            && self.xai_api_key.is_empty()
            && self.deepseek_api_key.is_empty()
            && self
                .provider_api_keys
                .iter()
                .all(|provider| provider.api_key.is_empty())
    }
}

/// Extract all secrets from a full in-memory configuration.
pub fn extract_secrets(config: &ConfigFile) -> SecretBundle {
    SecretBundle {
        openrouter_api_key: config.openrouter_api_key.clone(),
        openai_api_key: config.openai_api_key.clone(),
        anthropic_api_key: config.anthropic_api_key.clone(),
        gemini_api_key: config.gemini_api_key.clone(),
        xai_api_key: config.xai_api_key.clone(),
        deepseek_api_key: config.deepseek_api_key.clone(),
        provider_api_keys: config
            .providers
            .iter()
            .map(|provider| ProviderSecret {
                name: provider.name.clone(),
                api_key: provider.api_key.clone(),
            })
            .collect(),
    }
}

/// Copy of `config` safe to persist/export without secrets: every API key is
/// cleared while provider names/base URLs remain.
pub fn redact_config(config: &ConfigFile) -> ConfigFile {
    let mut out = config.clone();
    out.openrouter_api_key.clear();
    out.openai_api_key.clear();
    out.anthropic_api_key.clear();
    out.gemini_api_key.clear();
    out.xai_api_key.clear();
    out.deepseek_api_key.clear();
    for provider in &mut out.providers {
        provider.api_key.clear();
    }
    out
}

fn merge_provider_keys(config: &mut ConfigFile, bundle: &SecretBundle) {
    for (index, provider) in config.providers.iter_mut().enumerate() {
        let matched = bundle
            .provider_api_keys
            .iter()
            .find(|secret| !secret.name.is_empty() && secret.name == provider.name)
            .or_else(|| {
                bundle
                    .provider_api_keys
                    .get(index)
                    .filter(|secret| secret.name.is_empty())
            });
        if let Some(secret) = matched {
            if !secret.api_key.is_empty() {
                provider.api_key = secret.api_key.clone();
            }
        }
    }
}

/// Apply a decrypted bundle to a config loaded from disk. Non-empty bundle
/// values win; otherwise legacy plaintext values already in `config` remain.
pub fn apply_secrets(config: &mut ConfigFile, bundle: &SecretBundle) {
    if !bundle.openrouter_api_key.is_empty() {
        config.openrouter_api_key = bundle.openrouter_api_key.clone();
    }
    if !bundle.openai_api_key.is_empty() {
        config.openai_api_key = bundle.openai_api_key.clone();
    }
    if !bundle.anthropic_api_key.is_empty() {
        config.anthropic_api_key = bundle.anthropic_api_key.clone();
    }
    if !bundle.gemini_api_key.is_empty() {
        config.gemini_api_key = bundle.gemini_api_key.clone();
    }
    if !bundle.xai_api_key.is_empty() {
        config.xai_api_key = bundle.xai_api_key.clone();
    }
    if !bundle.deepseek_api_key.is_empty() {
        config.deepseek_api_key = bundle.deepseek_api_key.clone();
    }
    merge_provider_keys(config, bundle);
}

/// True when the persisted text contains plaintext secret fields that should
/// be migrated to the encrypted bundle.
pub fn config_contains_plaintext_secrets(config: &ConfigFile) -> bool {
    !extract_secrets(config).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CustomProvider;

    fn config() -> ConfigFile {
        let mut config = ConfigFile {
            openai_api_key: "sk-openai".into(),
            openrouter_api_key: "sk-or".into(),
            anthropic_api_key: "sk-anthropic".into(),
            gemini_api_key: "sk-gemini".into(),
            xai_api_key: "sk-xai".into(),
            ..ConfigFile::default()
        };
        config.providers.push(CustomProvider {
            name: "local".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            api_key: "sk-local".into(),
        });
        config.providers.push(CustomProvider {
            name: "empty".into(),
            base_url: "http://127.0.0.1:9090/v1".into(),
            api_key: String::new(),
        });
        config
    }

    #[test]
    fn extract_redact_apply_roundtrip() {
        let original = config();
        let bundle = extract_secrets(&original);
        assert!(!bundle.is_empty());
        let redacted = redact_config(&original);
        let text = serde_json::to_string(&redacted).unwrap();
        for secret in [
            "sk-openai",
            "sk-or",
            "sk-anthropic",
            "sk-gemini",
            "sk-xai",
            "sk-local",
        ] {
            assert!(!text.contains(secret), "secret leaked into redacted JSON");
        }
        // Provider metadata survives redaction.
        assert!(text.contains("http://127.0.0.1:8080/v1"));
        let mut restored = redacted.clone();
        apply_secrets(&mut restored, &bundle);
        assert_eq!(restored.openai_api_key, "sk-openai");
        assert_eq!(restored.openrouter_api_key, "sk-or");
        assert_eq!(restored.anthropic_api_key, "sk-anthropic");
        assert_eq!(restored.gemini_api_key, "sk-gemini");
        assert_eq!(restored.xai_api_key, "sk-xai");
        assert_eq!(restored.providers[0].api_key, "sk-local");
        assert!(restored.providers[1].api_key.is_empty());
        assert_eq!(restored.providers[0].name, "local");
    }

    #[test]
    fn deepseek_key_is_separated_and_redacted() {
        let config = ConfigFile {
            deepseek_api_key: "fake-deepseek-key".into(),
            ..Default::default()
        };
        let bundle = extract_secrets(&config);
        assert!(!bundle.is_empty());
        let mut redacted = redact_config(&config);
        assert!(redacted.deepseek_api_key.is_empty());
        assert!(!crate::config::export_config_json(&config, false)
            .unwrap()
            .contains("fake-deepseek-key"));
        assert!(crate::config::export_config_json(&config, true)
            .unwrap()
            .contains("fake-deepseek-key"));
        apply_secrets(&mut redacted, &bundle);
        assert_eq!(redacted.deepseek_api_key, config.deepseek_api_key);
        assert!(serde_json::from_str::<SecretBundle>("{}")
            .unwrap()
            .deepseek_api_key
            .is_empty());
    }

    #[test]
    fn apply_matches_provider_by_name_across_reordering() {
        let original = config();
        let bundle = extract_secrets(&original);
        let mut reordered = redact_config(&original);
        reordered.providers.reverse();
        apply_secrets(&mut reordered, &bundle);
        assert_eq!(reordered.providers[0].name, "empty");
        assert!(reordered.providers[0].api_key.is_empty());
        assert_eq!(reordered.providers[1].name, "local");
        assert_eq!(reordered.providers[1].api_key, "sk-local");
    }

    #[test]
    fn empty_bundle_does_not_clear_legacy_plaintext_values() {
        let mut legacy = config();
        let empty = SecretBundle::default();
        assert!(empty.is_empty());
        apply_secrets(&mut legacy, &empty);
        assert_eq!(legacy.openai_api_key, "sk-openai");
        assert_eq!(legacy.providers[0].api_key, "sk-local");
        assert!(config_contains_plaintext_secrets(&legacy));
        assert!(!config_contains_plaintext_secrets(&redact_config(&legacy)));
    }
}
