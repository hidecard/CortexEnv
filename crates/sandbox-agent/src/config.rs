//! Model/provider configuration from the environment, and per-run
//! reproducibility metadata.
//!
//! Secrets are never hard-coded: the provider base URL, API key, and
//! model name come from the environment only (`CORTEXENV_LLM_BASE_URL`,
//! `CORTEXENV_LLM_API_KEY`, `CORTEXENV_LLM_MODEL`). A missing variable
//! fails closed at configuration time — the agent never starts a run
//! with a guessed endpoint or a placeholder key. The key is held in
//! memory only for the client that needs it and is never logged, never
//! serialized, and never included in run metadata.
//!
//! Every run records reproducibility metadata — prompt hash, model,
//! runtime, agent-template version, and guardrail-policy version — so
//! a result can be traced back to the exact inputs that produced it.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use thiserror::Error;

/// Agent prompt-template version recorded on every run.
pub const TEMPLATE_VERSION: &str = "react-v1";
/// Guardrail-policy version recorded on every run.
pub const POLICY_VERSION: &str = "guardrails-v1";

/// Error returned when provider configuration is missing or invalid.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    /// A required environment variable is unset or empty.
    #[error("missing LLM configuration: {0} is not set")]
    MissingEnv(&'static str),
    /// A configured value is invalid (bad URL, empty model name).
    #[error("invalid LLM configuration: {0}")]
    Invalid(&'static str),
}

/// Provider configuration. The API key is deliberately not `Serialize`:
/// it must never be written to a log, a job record, or a metadata file.
#[derive(Debug, Clone)]
pub struct ModelConfig {
    /// OpenAI-compatible base URL (e.g. `https://api.example.test/v1`).
    pub base_url: String,
    /// Provider API key, from the environment only.
    pub api_key: String,
    /// Model name sent to the provider.
    pub model: String,
}

impl ModelConfig {
    /// Build configuration from explicit values (callers still obtain
    /// the key from their own secret handling, never a literal in code).
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self, ConfigError> {
        let base_url = base_url.into();
        let api_key = api_key.into();
        let model = model.into();
        if base_url.trim().is_empty() {
            return Err(ConfigError::Invalid("base URL is empty"));
        }
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(ConfigError::Invalid("base URL must be http(s)"));
        }
        if api_key.trim().is_empty() {
            return Err(ConfigError::Invalid("API key is empty"));
        }
        if model.trim().is_empty() {
            return Err(ConfigError::Invalid("model name is empty"));
        }
        Ok(Self {
            base_url,
            api_key,
            model,
        })
    }

    /// Build configuration from the environment only. Fails closed when
    /// any of `CORTEXENV_LLM_BASE_URL`, `CORTEXENV_LLM_API_KEY`, or
    /// `CORTEXENV_LLM_MODEL` is unset or empty. No default key or
    /// endpoint is ever substituted.
    pub fn from_env() -> Result<Self, ConfigError> {
        let read = |name: &'static str| -> Result<String, ConfigError> {
            std::env::var(name)
                .map(|value| value.trim().to_string())
                .map_err(|_| ConfigError::MissingEnv(name))
                .and_then(|value| {
                    if value.is_empty() {
                        Err(ConfigError::MissingEnv(name))
                    } else {
                        Ok(value)
                    }
                })
        };
        Self::new(
            read("CORTEXENV_LLM_BASE_URL")?,
            read("CORTEXENV_LLM_API_KEY")?,
            read("CORTEXENV_LLM_MODEL")?,
        )
    }

    /// Debug view that never includes the API key.
    pub fn redacted_debug(&self) -> String {
        format!(
            "ModelConfig {{ base_url: {}, model: {}, api_key: [REDACTED] }}",
            self.base_url, self.model
        )
    }
}

/// Reproducibility metadata stored with a run. Contains no secrets.
/// Deserializable so sessions can persist it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunMetadata {
    /// SHA-256 hex of the (secret-redacted) task prompt.
    pub prompt_hash: String,
    /// Model name used for the run.
    pub model: String,
    /// Runtime the agent executes code with (`sandbox`).
    pub runtime: String,
    /// Agent prompt-template version.
    pub template_version: String,
    /// Guardrail-policy version.
    pub policy_version: String,
    /// When the run started.
    pub started_at: DateTime<Utc>,
}

impl RunMetadata {
    /// Build metadata for a task. The prompt hash is computed over the
    /// secret-redacted task text, so a leaked hash cannot reveal a key
    /// that was pasted into the prompt.
    pub fn for_task(task: &str, model: &str) -> Self {
        Self {
            prompt_hash: prompt_hash(task),
            model: model.to_string(),
            runtime: "sandbox".to_string(),
            template_version: TEMPLATE_VERSION.to_string(),
            policy_version: POLICY_VERSION.to_string(),
            started_at: Utc::now(),
        }
    }
}

/// SHA-256 hex of the secret-redacted task text.
pub fn prompt_hash(task: &str) -> String {
    let redacted = crate::secrets::redact_for_model(task);
    let mut hasher = sha2::Sha256::new();
    hasher.update(redacted.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_rejects_empty_or_non_http_values() {
        assert!(ModelConfig::new("", "key", "model").is_err());
        assert!(ModelConfig::new("https://example.test/v1", "", "model").is_err());
        assert!(ModelConfig::new("https://example.test/v1", "key", "").is_err());
        assert!(ModelConfig::new("file:///tmp/x", "key", "model").is_err());
        assert!(ModelConfig::new("https://example.test/v1", "key", "model").is_ok());
    }

    #[test]
    fn debug_view_never_contains_the_key() {
        let config =
            ModelConfig::new("https://example.test/v1", "super-secret-key", "model").unwrap();
        let debug = config.redacted_debug();
        assert!(!debug.contains("super-secret-key"));
        assert!(debug.contains("[REDACTED]"));
        assert!(debug.contains("model"));
    }

    #[test]
    fn prompt_hash_is_stable_and_hides_redacted_secrets() {
        let first = prompt_hash("Sum the sales column.");
        let second = prompt_hash("Sum the sales column.");
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
        assert_ne!(first, prompt_hash("Sum the profit column."));
        // Two prompts differing only by a pasted secret hash identically:
        // the secret is redacted before hashing.
        assert_eq!(
            prompt_hash("Use token=aaa111 to sum sales."),
            prompt_hash("Use token=bbb222 to sum sales.")
        );
    }

    #[test]
    fn metadata_carries_template_and_policy_versions() {
        let metadata = RunMetadata::for_task("Sum sales.", "test-model");
        assert_eq!(metadata.model, "test-model");
        assert_eq!(metadata.template_version, TEMPLATE_VERSION);
        assert_eq!(metadata.policy_version, POLICY_VERSION);
        assert_eq!(metadata.runtime, "sandbox");
        assert_eq!(metadata.prompt_hash.len(), 64);
    }
}
