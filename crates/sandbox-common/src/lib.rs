//! Shared request, result, configuration, and error types.
#![deny(unsafe_code)]
#![warn(missing_docs)]

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{fmt, time::Duration};
use thiserror::Error;
use uuid::Uuid;

/// Chat messages exchanged with a language model (shared with agent sessions).
pub mod chat;
/// Versioned API request/result schemas and stable lifecycle/error contracts.
pub mod contract;
/// Stateful agent sessions: durable ReAct conversation + tool state.
pub mod sessions;

/// Supported execution languages.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    /// WebAssembly.
    Wasm,
    /// JavaScript source executed by the deno_core adapter.
    JavaScript,
    /// Python source executed by a child interpreter process.
    Python,
    /// POSIX shell source executed by a child `bash` process
    /// (Phase 20, deferred backlog Shell/Bash).
    Shell,
    /// TypeScript source transpiled to JavaScript (type-stripping
    /// only, no type checking) and executed by the same `deno_core`
    /// adapter/helper as JavaScript (Phase 24, deferred backlog
    /// JavaScript/TypeScript).
    TypeScript,
    /// R source executed by a child `Rscript` process (Phase 25,
    /// deferred backlog R/Julia). The interpreter must be installed
    /// on the host; a missing interpreter is a clear runtime error,
    /// never a silent fallback.
    R,
    /// Julia source executed by a child `julia` process (Phase 25,
    /// deferred backlog R/Julia). Same host-interpreter requirement
    /// as R.
    Julia,
    /// C source compiled with the host C compiler and run in the
    /// same child (Phase 25, deferred backlog C/C++/Rust/Go build
    /// profiles). Linux-only in this phase.
    C,
    /// C++ source compiled with the host C++ compiler and run in
    /// the same child (Phase 25 build profiles). Linux-only.
    Cpp,
    /// Go source compiled with the host Go toolchain and run in
    /// the same child (Phase 25 build profiles). Linux-only.
    Go,
    /// Rust source compiled with the host `rustc` (single file,
    /// edition 2021, no Cargo project) and run in the same child
    /// (Phase 25 build profiles). Linux-only.
    Rust,
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Wasm => "wasm",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Shell => "shell",
            Self::TypeScript => "typescript",
            Self::R => "r",
            Self::Julia => "julia",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Go => "go",
            Self::Rust => "rust",
        })
    }
}

/// Network access policy. The default is deny.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    /// No network access.
    Deny,
    /// Loopback-only access.
    Loopback,
    /// Explicit host allowlist (future phase).
    Allowlist(Vec<String>),
}
impl Default for NetworkPolicy {
    fn default() -> Self {
        Self::Deny
    }
}

/// Per-execution resource ceilings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Wall-clock timeout in milliseconds.
    pub timeout_ms: u64,
    /// CPU quota in milli-CPUs (1000 is one full CPU core).
    #[serde(default = "default_cpu_quota_millis")]
    pub cpu_quota_millis: u32,
    /// Memory ceiling in bytes.
    pub memory_bytes: u64,
    /// Process/thread ceiling.
    pub process_count: u32,
    /// Open-file ceiling.
    pub file_descriptors: u64,
    /// Captured output ceiling per stream.
    pub output_bytes: usize,
}
impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            timeout_ms: 5_000,
            cpu_quota_millis: 1_000,
            memory_bytes: 128 * 1024 * 1024,
            process_count: 32,
            file_descriptors: 64,
            output_bytes: 1024 * 1024,
        }
    }
}

fn default_cpu_quota_millis() -> u32 {
    1_000
}

impl ResourceLimits {
    /// Validate a limit set before execution.
    pub fn validate(&self) -> Result<(), SandboxError> {
        if self.timeout_ms == 0 || self.timeout_ms > 300_000 {
            return Err(SandboxError::InvalidRequest(
                "timeout_ms must be between 1 and 300000".into(),
            ));
        }
        if !(100..=64_000).contains(&self.cpu_quota_millis) {
            return Err(SandboxError::InvalidRequest(
                "cpu_quota_millis must be between 100 and 64000".into(),
            ));
        }
        if !(64 * 1024..=8 * 1024 * 1024 * 1024).contains(&self.memory_bytes) {
            return Err(SandboxError::InvalidRequest(
                "memory_bytes is outside the supported range".into(),
            ));
        }
        if self.process_count == 0
            || self.process_count > 4096
            || self.file_descriptors == 0
            || self.file_descriptors > 4096
            || self.output_bytes == 0
            || self.output_bytes > 16 * 1024 * 1024
        {
            return Err(SandboxError::InvalidRequest(
                "resource limits are outside the supported range".into(),
            ));
        }
        Ok(())
    }
    /// Return the timeout as a standard duration.
    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }
}

/// Execution profile preset (Phase 29, TODO 413 GPU/ML profiles).
///
/// A profile only fills in resource defaults the caller left at the
/// standard defaults — explicitly set limits always win. `MlGpu`
/// additionally requires a GPU device on the host and fails closed
/// when none is detected (see `docs/gpu-ml-profiles.md`); it never
/// silently falls back to CPU.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionProfile {
    /// Standard limits (5 s / 128 MiB defaults).
    #[default]
    Standard,
    /// CPU machine-learning work: longer timeout, more memory/CPU.
    MlCpu,
    /// GPU machine-learning work: ML limits plus a required GPU device.
    MlGpu,
}

impl ExecutionProfile {
    /// Whether this profile requires a GPU device on the host.
    pub fn requires_gpu(&self) -> bool {
        matches!(self, Self::MlGpu)
    }

    /// Fill in profile resource defaults for fields still at the
    /// standard default. Explicitly set limits are never overridden.
    pub fn apply_defaults(&self, limits: &mut ResourceLimits) {
        let standard = ResourceLimits::default();
        let (timeout_ms, memory_bytes, cpu_quota_millis, process_count, file_descriptors) =
            match self {
                Self::Standard => return,
                Self::MlCpu => (120_000, 2 * 1024 * 1024 * 1024, 4_000, 128, 256),
                Self::MlGpu => (300_000, 4 * 1024 * 1024 * 1024, 4_000, 128, 256),
            };
        if limits.timeout_ms == standard.timeout_ms {
            limits.timeout_ms = timeout_ms;
        }
        if limits.memory_bytes == standard.memory_bytes {
            limits.memory_bytes = memory_bytes;
        }
        if limits.cpu_quota_millis == standard.cpu_quota_millis {
            limits.cpu_quota_millis = cpu_quota_millis;
        }
        if limits.process_count == standard.process_count {
            limits.process_count = process_count;
        }
        if limits.file_descriptors == standard.file_descriptors {
            limits.file_descriptors = file_descriptors;
        }
    }
}

impl fmt::Display for ExecutionProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Standard => "standard",
            Self::MlCpu => "ml_cpu",
            Self::MlGpu => "ml_gpu",
        })
    }
}

/// A validated unit of untrusted work.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionRequest {
    /// Stable request identifier.
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    /// Runtime to invoke.
    pub language: Language,
    /// JavaScript/Python source text or a hex-encoded WASM module.
    pub code: String,
    /// Resource ceilings.
    #[serde(default)]
    pub limits: ResourceLimits,
    /// Network policy.
    #[serde(default)]
    pub network: NetworkPolicy,
    /// Output artifacts to collect from the execution workspace.
    #[serde(default)]
    pub artifacts: Vec<crate::contract::ArtifactRequest>,
    /// Execution profile preset (Phase 29). Defaults to `standard`;
    /// older payloads without the field keep working.
    #[serde(default)]
    pub profile: ExecutionProfile,
}
impl ExecutionRequest {
    /// Validate request shape and limits.
    pub fn validate(&self) -> Result<(), SandboxError> {
        if self.code.is_empty() || self.code.len() > 16 * 1024 * 1024 {
            return Err(SandboxError::InvalidRequest(
                "code must be non-empty and <= 16 MiB".into(),
            ));
        }
        if self.artifacts.len() > crate::contract::ArtifactRequest::MAX_ARTIFACTS {
            return Err(SandboxError::InvalidRequest(
                "at most 16 artifacts may be requested".into(),
            ));
        }
        for artifact in &self.artifacts {
            artifact.validate()?;
        }
        self.limits.validate()
    }
}

/// Result of one execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionResult {
    /// Request identifier.
    pub id: Uuid,
    /// Exit status.
    pub exit_code: Option<i32>,
    /// Captured standard output. Line endings are normalized to
    /// `\n` on Windows, where the C runtime and CPython translate
    /// `\n` to `\r\n` when writing to a pipe (Phase 21); Linux
    /// output is byte-faithful.
    pub stdout: String,
    /// Captured standard error (same line-ending rule as `stdout`).
    pub stderr: String,
    /// Whether the deadline was exceeded.
    pub timed_out: bool,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u128,
    /// Completion time.
    pub completed_at: DateTime<Utc>,
    /// Collected output artifacts (metadata only; bytes live in the artifact store).
    #[serde(default)]
    pub artifacts: Vec<contract::ArtifactManifestEntry>,
}

/// Errors exposed by the engine.
#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("invalid request: {0}")]
    /// Request validation failed.
    InvalidRequest(String),
    #[error("unsupported language: {0}")]
    /// The selected runtime is not enabled.
    UnsupportedLanguage(Language),
    #[error("unsupported feature: {0}")]
    /// The request uses a feature not implemented by the current executor.
    UnsupportedFeature(String),
    #[error("resource limit exceeded: {0}")]
    /// A resource ceiling could not be applied or was exceeded.
    ResourceLimit(String),
    #[error("execution timed out")]
    /// The execution exceeded its deadline.
    Timeout,
    #[error("runtime error: {0}")]
    /// The language runtime rejected the program.
    Runtime(String),
    #[error("isolation setup failed")]
    /// The isolation boundary could not be prepared.
    Isolation,
    #[error("internal error")]
    /// An unexpected internal failure occurred.
    Internal,
}

impl SandboxError {
    /// Map an internal error to the stable API v1 error category.
    pub fn code(&self) -> contract::ErrorCode {
        match self {
            Self::InvalidRequest(_) => contract::ErrorCode::InvalidRequest,
            Self::UnsupportedLanguage(_) => contract::ErrorCode::Unsupported,
            Self::UnsupportedFeature(_) => contract::ErrorCode::Unsupported,
            Self::ResourceLimit(_) => contract::ErrorCode::ResourceLimit,
            Self::Timeout => contract::ErrorCode::TimedOut,
            Self::Runtime(_) => contract::ErrorCode::RuntimeFailure,
            Self::Isolation => contract::ErrorCode::IsolationUnavailable,
            Self::Internal => contract::ErrorCode::Internal,
        }
    }
}

/// Service configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// API bind address.
    pub bind_addr: String,
    /// Default limits.
    #[serde(default)]
    pub default_limits: ResourceLimits,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            bind_addr: "127.0.0.1:8080".into(),
            default_limits: ResourceLimits::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_deny_network() {
        assert_eq!(NetworkPolicy::default(), NetworkPolicy::Deny);
        assert!(ResourceLimits::default().validate().is_ok());
    }

    /// Safe defaults, pinned (Phase 15, TODO 267): the numbers in
    /// `docs/safe-defaults.md` must not drift silently.
    #[test]
    fn resource_limit_defaults_are_pinned() {
        let limits = ResourceLimits::default();
        assert_eq!(limits.timeout_ms, 5_000);
        assert_eq!(limits.cpu_quota_millis, 1_000);
        assert_eq!(limits.memory_bytes, 128 * 1024 * 1024);
        assert_eq!(limits.process_count, 32);
        assert_eq!(limits.file_descriptors, 64);
        assert_eq!(limits.output_bytes, 1024 * 1024);
    }
    #[test]
    fn rejects_zero_timeout() {
        let mut l = ResourceLimits::default();
        l.timeout_ms = 0;
        assert!(l.validate().is_err());
    }

    #[test]
    fn rejects_excessive_output_limit() {
        let mut limits = ResourceLimits::default();
        limits.output_bytes = 16 * 1024 * 1024 + 1;
        assert!(limits.validate().is_err());
    }

    #[test]
    fn deserializes_legacy_limits_with_default_cpu_quota() {
        let limits: ResourceLimits = serde_json::from_str(
            r#"{"timeout_ms":5000,"memory_bytes":134217728,"process_count":32,"file_descriptors":64,"output_bytes":1048576}"#,
        )
        .unwrap();
        assert_eq!(limits.cpu_quota_millis, 1_000);
        assert!(limits.validate().is_ok());
    }

    #[test]
    fn rejects_cpu_quota_outside_supported_range() {
        for cpu_quota_millis in [99, 64_001] {
            let mut limits = ResourceLimits::default();
            limits.cpu_quota_millis = cpu_quota_millis;
            assert!(limits.validate().is_err());
        }
    }

    #[test]
    fn ml_profiles_fill_only_standard_defaults() {
        let mut limits = ResourceLimits::default();
        ExecutionProfile::MlCpu.apply_defaults(&mut limits);
        assert_eq!(limits.timeout_ms, 120_000);
        assert_eq!(limits.memory_bytes, 2 * 1024 * 1024 * 1024);
        assert_eq!(limits.cpu_quota_millis, 4_000);
        assert!(limits.validate().is_ok());

        // Explicit limits always win over the profile.
        let mut explicit = ResourceLimits {
            timeout_ms: 9_000,
            memory_bytes: 256 * 1024 * 1024,
            ..ResourceLimits::default()
        };
        ExecutionProfile::MlGpu.apply_defaults(&mut explicit);
        assert_eq!(explicit.timeout_ms, 9_000);
        assert_eq!(explicit.memory_bytes, 256 * 1024 * 1024);
        assert!(ExecutionProfile::MlGpu.requires_gpu());
        assert!(!ExecutionProfile::MlCpu.requires_gpu());

        let mut standard = ResourceLimits::default();
        ExecutionProfile::Standard.apply_defaults(&mut standard);
        assert_eq!(standard, ResourceLimits::default());
    }

    #[test]
    fn request_without_profile_field_defaults_to_standard() {
        let request: ExecutionRequest =
            serde_json::from_str(r#"{"language":"python","code":"print(1)"}"#).unwrap();
        assert_eq!(request.profile, ExecutionProfile::Standard);
        let ml: ExecutionRequest =
            serde_json::from_str(r#"{"language":"python","code":"print(1)","profile":"ml_gpu"}"#)
                .unwrap();
        assert_eq!(ml.profile, ExecutionProfile::MlGpu);
    }
}
