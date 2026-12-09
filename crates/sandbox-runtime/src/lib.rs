//! Language runtime adapters for WebAssembly, JavaScript, and Python.
#![deny(unsafe_code)]
#![warn(missing_docs)]

use sandbox_common::{ExecutionRequest, ExecutionResult, Language, SandboxError};
use sandbox_core::{log_execution_start, security::SecurityMode, SandboxEngine};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};
use tokio::time::sleep;

mod javascript;
mod python;
mod wasm;

/// Runtime dispatcher.
pub struct Runtime {
    engine: SandboxEngine,
}

/// Input encoding accepted by a runtime adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeInput {
    /// Hexadecimal WebAssembly module bytes.
    WasmHex,
    /// UTF-8 source text.
    SourceText,
}

/// Static capability and security profile for one runtime adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeProfile {
    /// Runtime language exposed to callers.
    pub language: Language,
    /// Adapter/runtime name.
    pub runtime: &'static str,
    /// Expected request payload encoding.
    pub input: RuntimeInput,
    /// Whether the adapter launches a separate operating-system process.
    pub child_process: bool,
    /// Whether the adapter enforces a runtime-local timeout.
    pub timeout: bool,
    /// Whether the adapter enforces its runtime-local memory bound.
    pub memory_limit: bool,
    /// Network policies accepted by the current adapter.
    pub network: &'static str,
    /// Whether a complete host isolation boundary is active.
    pub hostile_code_boundary: bool,
}

const RUNTIME_PROFILES: [RuntimeProfile; 3] = [
    RuntimeProfile {
        language: Language::Wasm,
        runtime: "wasmtime",
        input: RuntimeInput::WasmHex,
        // Out-of-process `cortexenv-wasm-helper` behind the supervisor
        // when the Linux sandbox is enabled; in-process Wasmtime in
        // trusted mode only.
        child_process: true,
        timeout: true,
        memory_limit: true,
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::JavaScript,
        runtime: "deno_core",
        input: RuntimeInput::SourceText,
        child_process: false,
        timeout: true,
        memory_limit: false,
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::Python,
        runtime: "python3",
        input: RuntimeInput::SourceText,
        child_process: true,
        timeout: true,
        memory_limit: true,
        network: "deny",
        hostile_code_boundary: false,
    },
];

/// Return the capabilities of all currently registered runtime adapters.
pub fn runtime_profiles() -> &'static [RuntimeProfile] {
    &RUNTIME_PROFILES
}

/// Find the profile for one language.
pub fn runtime_profile(language: Language) -> Option<&'static RuntimeProfile> {
    runtime_profiles()
        .iter()
        .find(|profile| profile.language == language)
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new().expect("default Wasmtime configuration must be valid")
    }
}
impl Runtime {
    /// Create a runtime with a conservative Wasmtime engine.
    pub fn new() -> Result<Self, SandboxError> {
        // `restricted` may start so health/metrics serve, but execution
        // requests are gated per request in `execute`. `hostile-code`
        // still fails closed before the API service can start.
        SecurityMode::configured()?.ensure_startup_allowed()?;
        // Validate Wasmtime configuration at service startup. Each execution
        // receives a distinct Engine so one job's timeout tick cannot interrupt
        // unrelated jobs sharing a global epoch counter.
        wasm::create_engine()?;
        Ok(Self {
            engine: SandboxEngine::new(),
        })
    }

    /// Return the static capability profile for a requested language.
    pub fn profile(language: Language) -> Option<&'static RuntimeProfile> {
        runtime_profile(language)
    }

    /// Execute a request. WASM `code` is a hex-encoded module; JavaScript and Python `code` is source text.
    pub async fn execute(
        &self,
        request: ExecutionRequest,
    ) -> Result<ExecutionResult, SandboxError> {
        self.execute_with_artifact_dir(request, None).await
    }

    /// Execute a request, collecting requested Python workspace artifacts
    /// into `artifact_dir` (content-addressed by SHA-256). Other runtimes
    /// ignore the directory and return an empty artifact manifest.
    pub async fn execute_with_artifact_dir(
        &self,
        request: ExecutionRequest,
        artifact_dir: Option<&std::path::Path>,
    ) -> Result<ExecutionResult, SandboxError> {
        self.engine.validate(&request)?;
        // In `restricted` mode only supervised runtimes may run: Python
        // and WASM behind the native child supervisor (WASM via the
        // `cortexenv-wasm-helper` binary); JavaScript is still in-process
        // and is rejected. `hostile-code` rejects everything. The gate is
        // per request so a deployment can serve health/metrics in
        // `restricted` mode while execution stays fail-closed until the
        // supervisor is available.
        let supervisor_available = match request.language {
            Language::Python => python::linux_supervisor_enabled(),
            Language::Wasm => wasm::supervised_available(),
            Language::JavaScript => false,
        };
        SecurityMode::configured()?
            .ensure_execution_allowed(request.language, supervisor_available)?;
        log_execution_start(&request);
        match request.language {
            Language::Wasm => self.execute_wasm(request).await,
            Language::JavaScript => javascript::execute(&request).await,
            Language::Python => python::execute_with_artifact_dir(&request, artifact_dir).await,
        }
    }

    async fn execute_wasm(
        &self,
        request: ExecutionRequest,
    ) -> Result<ExecutionResult, SandboxError> {
        // Supervised path first: WASM behind the child supervisor when
        // the Linux sandbox is enabled and both helper binaries resolve.
        // Trusted mode without the supervisor keeps the in-process path.
        #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
        if let Some((supervisor, helper)) = wasm::supervised_paths() {
            return wasm::execute_wasm_supervised(&request, &supervisor, &helper).await;
        }
        let started = Instant::now();
        let timed_out = Arc::new(AtomicBool::new(false));
        let timer_timed_out = Arc::clone(&timed_out);
        let worker_engine = wasm::create_engine()?;
        let timer_engine = worker_engine.clone();
        let timeout = request.limits.timeout().saturating_sub(started.elapsed());
        if timeout.is_zero() {
            return Ok(self.engine.timeout_result(&request, started));
        }
        let timer = tokio::spawn(async move {
            sleep(timeout).await;
            timer_timed_out.store(true, Ordering::Release);
            // Module validation/compilation can outlast short request timeouts.
            // Keep advancing this execution's private engine epoch until the
            // worker is joined, so its store cannot miss the one deadline tick.
            loop {
                timer_engine.increment_epoch();
                sleep(std::time::Duration::from_millis(10)).await;
            }
        });

        let worker_request = request.clone();
        let result = tokio::task::spawn_blocking(move || {
            wasm::execute_wasm_sync(&worker_engine, &worker_request)
        })
        .await
        .map_err(|error| SandboxError::Runtime(error.to_string()))?;
        timer.abort();

        if timed_out.load(Ordering::Acquire) {
            return Ok(self.engine.timeout_result(&request, started));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_common::{Language, NetworkPolicy, ResourceLimits};

    #[test]
    fn discovers_all_registered_runtime_profiles() {
        assert_eq!(runtime_profiles().len(), 3);
        assert_eq!(
            Runtime::profile(Language::Wasm).unwrap().runtime,
            "wasmtime"
        );
        assert_eq!(
            Runtime::profile(Language::JavaScript).unwrap().runtime,
            "deno_core"
        );
        let python = Runtime::profile(Language::Python).unwrap();
        assert!(python.child_process);
        assert!(python.memory_limit);
        assert!(!python.hostile_code_boundary);
    }

    // Wasmtime 51's Windows epoch-trap unwind path can abort the test process
    // instead of returning a trap. Linux keeps this deadline regression test;
    // Windows still builds and runs the non-timeout runtime tests.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn wasm_execution_is_interrupted_at_deadline() {
        // A minimal module whose _start function loops forever.
        let infinite_loop = concat!(
            "0061736d01000000",
            "010401600000",
            "03020100",
            "070a01065f73746172740000",
            "0a0901070003400c000b0b"
        );
        let result = Runtime::default()
            .execute(ExecutionRequest {
                id: uuid::Uuid::new_v4(),
                language: Language::Wasm,
                code: infinite_loop.into(),
                limits: ResourceLimits {
                    timeout_ms: 25,
                    ..Default::default()
                },
                network: NetworkPolicy::Deny,
                artifacts: Vec::new(),
            })
            .await
            .unwrap();
        assert!(result.timed_out);
    }

    /// The `Runtime::execute` dispatch takes the supervised WASM path
    /// when the Linux sandbox is enabled and both helper binaries
    /// resolve. Skips (does not fail) where the supervisor binary is
    /// unavailable; the env vars are removed before asserting so later
    /// tests in this binary keep the default in-process path.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn wasm_dispatch_uses_the_supervisor_when_enabled() {
        let Some(supervisor) = python::supervisor_binary() else {
            return;
        };
        // A minimal module with a `_start` that returns immediately.
        let empty_start = concat!(
            "0061736d01000000",
            "010401600000",
            "03020100",
            "070a01065f73746172740000",
            "0a040102000b"
        );
        std::env::set_var("CORTEXENV_ENABLE_LINUX_SANDBOX", "true");
        std::env::set_var("CORTEXENV_SUPERVISOR", &supervisor);
        let result = Runtime::default()
            .execute(ExecutionRequest {
                id: uuid::Uuid::new_v4(),
                language: Language::Wasm,
                code: empty_start.into(),
                limits: ResourceLimits::default(),
                network: NetworkPolicy::Deny,
                artifacts: Vec::new(),
            })
            .await;
        std::env::remove_var("CORTEXENV_ENABLE_LINUX_SANDBOX");
        std::env::remove_var("CORTEXENV_SUPERVISOR");
        let result = match result {
            Ok(result) => result,
            Err(SandboxError::Isolation) => {
                eprintln!("skipping supervised test: supervisor isolation unavailable here");
                return;
            }
            Err(error) => panic!("supervised WASM dispatch failed: {error:?}"),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(!result.timed_out);
    }
}
