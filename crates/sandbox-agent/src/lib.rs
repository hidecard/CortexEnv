//! Agent-facing execution tool abstraction.
//!
//! # Guardrails (Phase 9)
//!
//! Agent-produced code is untrusted input: it only ever runs through
//! the sandbox execution path ([`RuntimeTool`] → `sandbox_runtime::Runtime`),
//! never through a host shell or host process spawn, and only with
//! `NetworkPolicy::Deny`. Execution output is scanned for prompt
//! injection ([`injection`]) and secret-redacted ([`secrets`]) before
//! it re-enters model context. The agent may only use tools on the
//! [`tools::ToolAllowlist`], and file access is confined to the
//! execution workspace by [`policy::WorkspacePolicy`]. Runs are bounded
//! by [`budgets::AgentBudgets`] and record reproducibility metadata
//! ([`config::RunMetadata`]); results are never final without a user
//! approval, and claimed numbers are checked against recomputed values
//! ([`correctness::AnalysisVerdict`]).
#![deny(unsafe_code)]
#![warn(missing_docs)]

use async_trait::async_trait;
use sandbox_common::{ExecutionRequest, ExecutionResult, SandboxError};
use std::sync::Arc;

/// Agent budgets: step / wall-time / model-call / token / repair limits.
pub mod budgets;
/// Model/provider configuration from the environment, and per-run
/// reproducibility metadata.
pub mod config;
/// Data-analysis correctness sample suite and hallucination checks.
pub mod correctness;
/// Prompt-injection boundary for execution output.
pub mod injection;
/// Language-model interfaces and OpenAI-compatible HTTP provider.
pub mod llm;
/// File read/write policy for the agent.
pub mod policy;
/// Bounded code-execution and self-correction loop.
pub mod react;
/// Secret redaction for anything fed back to the model.
pub mod secrets;
/// Tool allowlist for the agent.
pub mod tools;

/// Runtime used by the built-in local execution tool.
pub use sandbox_runtime::Runtime;

/// Stateful agent sessions: durable conversation + tool state across runs.
pub mod sessions;

/// Provider-neutral code execution tool.
#[async_trait]
pub trait ExecuteCode: Send + Sync {
    /// Execute one request.
    async fn execute(&self, request: ExecutionRequest) -> Result<ExecutionResult, SandboxError>;
}

#[async_trait]
impl<T> ExecuteCode for Arc<T>
where
    T: ExecuteCode + ?Sized,
{
    async fn execute(&self, request: ExecutionRequest) -> Result<ExecutionResult, SandboxError> {
        (**self).execute(request).await
    }
}

/// Local runtime tool implementation.
///
/// This is the only way agent-produced code runs: through the sandbox
/// [`Runtime`], which applies the security-mode gate per request. There
/// is no host-exec path in this crate.
pub struct RuntimeTool {
    runtime: Arc<Runtime>,
}
impl RuntimeTool {
    /// Construct a tool around a runtime.
    pub fn new(runtime: Arc<Runtime>) -> Self {
        Self { runtime }
    }
}
#[async_trait]
impl ExecuteCode for RuntimeTool {
    async fn execute(&self, request: ExecutionRequest) -> Result<ExecutionResult, SandboxError> {
        self.runtime.execute(request).await
    }
}
