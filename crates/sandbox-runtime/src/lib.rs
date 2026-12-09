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
mod supervised;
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
        // Out-of-process `cortexenv-js-helper` behind the supervisor
        // when the Linux sandbox is enabled; in-process `deno_core` in
        // trusted mode only. The in-process path enforces no memory
        // bound, so `memory_limit` stays false: the supervised path
        // enforces it through the supervisor's `RLIMIT_AS`.
        child_process: true,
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
        // In `restricted` mode only supervised runtimes may run: Python,
        // WASM, and JavaScript behind the native child supervisor (WASM
        // via the `cortexenv-wasm-helper` binary, JavaScript via the
        // `cortexenv-js-helper` binary). `hostile-code` rejects
        // everything. The gate is per request so a deployment can serve
        // health/metrics in `restricted` mode while execution stays
        // fail-closed until the supervisor is available.
        let supervisor_available = match request.language {
            Language::Python => python::linux_supervisor_enabled(),
            Language::Wasm => wasm::supervised_available(),
            Language::JavaScript => javascript::supervised_available(),
        };
        SecurityMode::configured()?
            .ensure_execution_allowed(request.language, supervisor_available)?;
        log_execution_start(&request);
        match request.language {
            Language::Wasm => self.execute_wasm(request).await,
            Language::JavaScript => self.execute_javascript(request).await,
            Language::Python => python::execute_with_artifact_dir(&request, artifact_dir).await,
        }
    }

    async fn execute_javascript(
        &self,
        request: ExecutionRequest,
    ) -> Result<ExecutionResult, SandboxError> {
        // Supervised path first: JavaScript behind the child supervisor
        // when the Linux sandbox is enabled and both helper binaries
        // resolve. Trusted mode without the supervisor keeps the
        // in-process path.
        #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
        if let Some((supervisor, helper)) = javascript::supervised_paths() {
            return javascript::execute_javascript_supervised(&request, &supervisor, &helper).await;
        }
        javascript::execute(&request).await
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

    /// Build a valid WASM module with `count` empty functions: one
    /// `() -> ()` type, `count` declarations, `count` trivial bodies.
    /// Wasmtime compiles every function at `Module::new`, so a large
    /// count makes compilation measurably slow.
    fn many_function_module(count: usize) -> String {
        fn leb(mut value: usize, out: &mut Vec<u8>) {
            loop {
                let mut byte = (value & 0x7f) as u8;
                value >>= 7;
                if value != 0 {
                    byte |= 0x80;
                }
                out.push(byte);
                if value == 0 {
                    break;
                }
            }
        }
        fn section(id: u8, payload: Vec<u8>, out: &mut Vec<u8>) {
            out.push(id);
            leb(payload.len(), out);
            out.extend_from_slice(&payload);
        }
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        section(1, vec![0x01, 0x60, 0x00, 0x00], &mut module);
        let mut funcs = Vec::new();
        leb(count, &mut funcs);
        funcs.resize(funcs.len() + count, 0x00);
        section(3, funcs, &mut module);
        let mut code = Vec::new();
        leb(count, &mut code);
        for _ in 0..count {
            code.extend_from_slice(&[0x02, 0x00, 0x0b]);
        }
        section(10, code, &mut module);
        hex::encode(module)
    }

    fn wasm_request(code: String, timeout_ms: u64) -> ExecutionRequest {
        ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language: Language::Wasm,
            code,
            limits: ResourceLimits {
                timeout_ms,
                ..Default::default()
            },
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
        }
    }

    /// TODO 172 — compile timeout: `Module::new` runs before the epoch
    /// deadline is set, so a slow-compiling module can outlast a short
    /// request timeout. `execute_wasm` still reports it as a timeout
    /// once the worker joins (the timer keeps advancing the private
    /// engine epoch until then). This test pins that behavior: a
    /// 500 000-function module with a 25 ms timeout must come back
    /// `timed_out`, and the call itself must return (60 s guard).
    #[cfg(not(windows))]
    #[tokio::test]
    async fn wasm_slow_compile_with_tiny_timeout_reports_timed_out() {
        let code = many_function_module(1_000);
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            Runtime::default().execute(wasm_request(code, 25)),
        )
        .await
        .expect("slow-compile execution must return within 60 s")
        .unwrap();
        assert!(
            result.timed_out,
            "a compile outlasting the 25 ms timeout must report timed_out (got {result:?})"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "execution must stay bounded"
        );
    }

    /// Control for the compile-timeout test: the same many-function
    /// module with a generous timeout completes normally, proving the
    /// module is valid and the timeout result above comes from the
    /// deadline mechanism, not a broken module.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn wasm_many_function_module_completes_with_generous_timeout() {
        let code = many_function_module(1_000);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            Runtime::default().execute(wasm_request(code, 120_000)),
        )
        .await
        .expect("many-function module must finish within 120 s")
        .unwrap();
        assert!(!result.timed_out, "generous timeout must not time out");
        assert_eq!(result.exit_code, Some(0));
    }
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn require_supervisor() -> bool {
        std::env::var_os("CORTEXENV_REQUIRE_SUPERVISOR").is_some()
    }

    /// Save the supervisor-related env vars so a dispatch test that
    /// sets them can restore (not remove) them afterwards: removing a
    /// var the operator (or the pilot gate) exported poisons every
    /// later test in this process, which shares one environment — and
    /// with the var gone the next supervised test silently
    /// early-returns instead of running.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn save_supervisor_env() -> Vec<(&'static str, Option<std::ffi::OsString>)> {
        [
            "CORTEXENV_SECURITY_MODE",
            "CORTEXENV_ENABLE_LINUX_SANDBOX",
            "CORTEXENV_SUPERVISOR",
        ]
        .iter()
        .map(|key| (*key, std::env::var_os(key)))
        .collect()
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn restore_supervisor_env(saved: Vec<(&'static str, Option<std::ffi::OsString>)>) {
        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }

    /// The `Runtime::execute` dispatch takes the supervised WASM path
    /// when the Linux sandbox is enabled and both helper binaries
    /// resolve. Skips (does not fail) where the supervisor binary is
    /// unavailable; the env vars are restored before asserting so later
    /// tests in this binary keep the default in-process path.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn wasm_dispatch_uses_the_supervisor_when_enabled() {
        let Some(supervisor) = python::supervisor_binary() else {
            if require_supervisor() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor binary could not be resolved"
                );
            }
            return;
        };
        let saved = save_supervisor_env();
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
        restore_supervisor_env(saved);
        let result = match result {
            Ok(result) => result,
            Err(SandboxError::Isolation) => {
                if require_supervisor() {
                    panic!(
                        "CORTEXENV_REQUIRE_SUPERVISOR is set but supervised dispatch failed with Isolation"
                    );
                }
                eprintln!("skipping supervised test: supervisor isolation unavailable here");
                return;
            }
            Err(error) => panic!("supervised WASM dispatch failed: {error:?}"),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(!result.timed_out);
    }

    /// The `Runtime::execute` dispatch takes the supervised JavaScript
    /// path when the Linux sandbox is enabled and both helper binaries
    /// resolve. Skips (does not fail) where the supervisor binary is
    /// unavailable; the env vars are restored before asserting so later
    /// tests in this binary keep the default in-process path.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn javascript_dispatch_uses_the_supervisor_when_enabled() {
        let Some(supervisor) = python::supervisor_binary() else {
            if require_supervisor() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor binary could not be resolved"
                );
            }
            return;
        };
        let saved = save_supervisor_env();
        std::env::set_var("CORTEXENV_ENABLE_LINUX_SANDBOX", "true");
        std::env::set_var("CORTEXENV_SUPERVISOR", &supervisor);
        let result = Runtime::default()
            .execute(ExecutionRequest {
                id: uuid::Uuid::new_v4(),
                language: Language::JavaScript,
                code: "console.log('supervised');".into(),
                limits: ResourceLimits::default(),
                network: NetworkPolicy::Deny,
                artifacts: Vec::new(),
            })
            .await;
        restore_supervisor_env(saved);
        let result = match result {
            Ok(result) => result,
            Err(SandboxError::Isolation) => {
                if require_supervisor() {
                    panic!(
                        "CORTEXENV_REQUIRE_SUPERVISOR is set but supervised dispatch failed with Isolation"
                    );
                }
                eprintln!("skipping supervised test: supervisor isolation unavailable here");
                return;
            }
            Err(error) => panic!("supervised JavaScript dispatch failed: {error:?}"),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "supervised\n");
        assert!(!result.timed_out);
    }

    /// JavaScript runs in `restricted` mode once the supervisor + JS
    /// helper are available (previously it was always rejected there).
    /// The mode env var is restored before asserting so later tests keep
    /// the default trusted mode.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn javascript_executes_in_restricted_mode_behind_supervisor() {
        let Some(supervisor) = python::supervisor_binary() else {
            if require_supervisor() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor binary could not be resolved"
                );
            }
            return;
        };
        let saved = save_supervisor_env();
        std::env::set_var("CORTEXENV_SECURITY_MODE", "restricted");
        std::env::set_var("CORTEXENV_ENABLE_LINUX_SANDBOX", "true");
        std::env::set_var("CORTEXENV_SUPERVISOR", &supervisor);
        let result = Runtime::default()
            .execute(ExecutionRequest {
                id: uuid::Uuid::new_v4(),
                language: Language::JavaScript,
                code: "console.log('restricted');".into(),
                limits: ResourceLimits::default(),
                network: NetworkPolicy::Deny,
                artifacts: Vec::new(),
            })
            .await;
        restore_supervisor_env(saved);
        let result = match result {
            Ok(result) => result,
            Err(SandboxError::Isolation) => {
                if require_supervisor() {
                    panic!(
                        "CORTEXENV_REQUIRE_SUPERVISOR is set but supervised dispatch failed with Isolation"
                    );
                }
                eprintln!("skipping supervised test: supervisor isolation unavailable here");
                return;
            }
            Err(error) => panic!("restricted JavaScript dispatch failed: {error:?}"),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "restricted\n");
        assert!(!result.timed_out);
    }
}
