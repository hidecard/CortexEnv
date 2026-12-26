//! Wasmtime execution and per-store resource limits.
//!
//! Two execution paths exist. In `trusted` mode the module runs
//! in-process in a per-execution engine (epoch deadline, store limits).
//! When the Linux supervisor is enabled, the module runs out-of-process
//! in the `cortexenv-wasm-helper` binary, launched by
//! `cortexenv-supervisor` inside fresh namespaces behind the WASM
//! seccomp allowlist; the request and result travel as one JSON object
//! each over the helper's stdin/stdout (see
//! `crates/sandbox-wasm-helper/src/main.rs` for the protocol). The
//! supervised path is the only one `restricted` mode allows.

use sandbox_common::{ExecutionRequest, ExecutionResult, SandboxError};
use serde::{Deserialize, Serialize};
/// `Path`/`PathBuf` are only used by the Linux-gated supervised path
/// (helper resolution); gating the import keeps the Windows build
/// warning-free (Phase 20, CI run 48542147341).
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
use std::path::{Path, PathBuf};
use wasmtime::{Engine, Instance, Module, Store, StoreLimitsBuilder};

/// Result object the WASM helper writes to stdout (mirrors
/// `sandbox-wasm-helper::HelperResult`; kept in sync by the supervised
/// tests, not shared code — the helper is a separate binary).
#[derive(Debug, Deserialize)]
struct HelperResult {
    exit_code: Option<i32>,
    timed_out: bool,
    #[allow(dead_code)]
    duration_ms: u128,
    error: Option<String>,
}

/// Request object written to the WASM helper's stdin.
#[derive(Debug, Serialize)]
struct HelperRequest {
    code_hex: String,
    memory_bytes: u64,
    timeout_ms: u64,
}

/// Maximum helper stdout accepted (the result is one small JSON object).
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
const HELPER_STDOUT_CAP_BYTES: usize = 64 * 1024;

/// Supervisor + helper paths for the out-of-process WASM path, when the
/// Linux sandbox is enabled and both binaries can be located. `None`
/// means the supervised path is unavailable and the caller must fail
/// closed (restricted mode) or fall back to the in-process adapter
/// (trusted mode only).
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) fn supervised_paths() -> Option<(PathBuf, PathBuf)> {
    if !crate::child::linux_supervisor_enabled() {
        return None;
    }
    let supervisor = crate::child::supervisor_binary()?;
    let helper = resolve_wasm_helper_binary(&supervisor)?;
    Some((supervisor, helper))
}

/// Whether the supervised WASM path is available for `restricted` mode.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) fn supervised_available() -> bool {
    supervised_paths().is_some()
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
pub(crate) fn supervised_available() -> bool {
    false
}

/// Locate the `cortexenv-wasm-helper` binary (see
/// `crate::supervised::resolve_helper_binary` for the search order).
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
fn resolve_wasm_helper_binary(supervisor: &Path) -> Option<PathBuf> {
    crate::supervised::resolve_helper_binary(
        supervisor,
        "CORTEXENV_WASM_HELPER",
        "cortexenv-wasm-helper",
    )
}

pub(super) fn create_engine() -> Result<Engine, SandboxError> {
    let mut config = wasmtime::Config::new();
    config.epoch_interruption(true);
    Engine::new(&config).map_err(|error| SandboxError::Runtime(error.to_string()))
}

pub(super) fn execute_wasm_sync(
    engine: &Engine,
    request: &ExecutionRequest,
) -> Result<ExecutionResult, SandboxError> {
    let started = std::time::Instant::now();
    let bytes = hex::decode(&request.code)
        .map_err(|_| SandboxError::InvalidRequest("WASM code must be hex-encoded bytes".into()))?;
    let module =
        Module::new(engine, bytes).map_err(|error| SandboxError::Runtime(error.to_string()))?;
    let memory_limit = usize::try_from(request.limits.memory_bytes).map_err(|_| {
        SandboxError::InvalidRequest(
            "WASM memory limit exceeds this platform's address size".into(),
        )
    })?;
    let store_limits = StoreLimitsBuilder::new()
        .memory_size(memory_limit)
        .instances(1)
        .memories(1)
        .trap_on_grow_failure(true)
        .build();
    let mut store = Store::new(engine, store_limits);
    store.limiter(|limits| limits);
    store.set_epoch_deadline(1);
    let instance = Instance::new(&mut store, &module, &[])
        .map_err(|error| SandboxError::Runtime(error.to_string()))?;
    if let Ok(start) = instance.get_typed_func::<(), ()>(&mut store, "_start") {
        start
            .call(&mut store, ())
            .map_err(|error| SandboxError::Runtime(error.to_string()))?;
    }
    Ok(ExecutionResult {
        id: request.id,
        exit_code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
        timed_out: false,
        duration_ms: started.elapsed().as_millis(),
        completed_at: chrono::Utc::now(),
        artifacts: Vec::new(),
    })
}

/// Execute a WASM request out-of-process: the supervisor forks the
/// helper into fresh namespaces behind the WASM seccomp allowlist, the
/// helper runs the module and returns one JSON result on stdout. The
/// spawn/drain/timeout/group-kill sequence lives in
/// `crate::supervised::run_supervised`; this function only maps the
/// helper's result object onto an `ExecutionResult`.
///
/// The helper's epoch deadline is the request timeout; the runtime only
/// kills the supervisor process group after the timeout plus slack, so
/// a looping guest is normally reported as a structured timeout by the
/// helper itself. A supervisor exit 77 (isolation unavailable before
/// exec) fails closed as `SandboxError::Isolation`; a guest trap is a
/// `SandboxError::Runtime`, exactly like the in-process adapter.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) async fn execute_wasm_supervised(
    request: &ExecutionRequest,
    supervisor: &Path,
    helper: &Path,
) -> Result<ExecutionResult, SandboxError> {
    use crate::supervised::SupervisedRun;

    let started = std::time::Instant::now();
    let limits = request.limits.clone();
    let helper_request = HelperRequest {
        code_hex: request.code.clone(),
        memory_bytes: limits.memory_bytes,
        timeout_ms: limits.timeout_ms,
    };
    let helper_input = serde_json::to_string(&helper_request).map_err(|error| {
        SandboxError::Runtime(format!("could not encode WASM request: {error}"))
    })?;
    let run = crate::supervised::run_supervised(
        request,
        supervisor,
        helper,
        "wasm",
        helper_input,
        HELPER_STDOUT_CAP_BYTES,
    )
    .await?;
    let (stdout_bytes, stderr) = match run {
        SupervisedRun::TimedOut => {
            // Outer timeout: the helper never reported (hung past its own
            // epoch deadline). The group is dead; report a timeout.
            return Ok(ExecutionResult {
                id: request.id,
                exit_code: None,
                stdout: String::new(),
                stderr: "execution timed out\n".into(),
                timed_out: true,
                duration_ms: started.elapsed().as_millis(),
                completed_at: chrono::Utc::now(),
                artifacts: Vec::new(),
            });
        }
        SupervisedRun::Finished { stdout, stderr, .. } => (stdout, stderr),
    };
    let helper_result: HelperResult = serde_json::from_slice(&stdout_bytes).map_err(|error| {
        SandboxError::Runtime(format!(
            "WASM helper returned unparseable output: {error}; stdout: {}",
            String::from_utf8_lossy(&stdout_bytes)
                .chars()
                .take(500)
                .collect::<String>()
        ))
    })?;
    if helper_result.timed_out {
        return Ok(ExecutionResult {
            id: request.id,
            exit_code: None,
            stdout: String::new(),
            stderr: "execution timed out\n".into(),
            timed_out: true,
            duration_ms: started.elapsed().as_millis(),
            completed_at: chrono::Utc::now(),
            artifacts: Vec::new(),
        });
    }
    if let Some(error) = helper_result.error {
        return Err(SandboxError::Runtime(error));
    }
    Ok(ExecutionResult {
        id: request.id,
        exit_code: helper_result.exit_code,
        stdout: String::new(),
        stderr,
        timed_out: false,
        duration_ms: started.elapsed().as_millis(),
        completed_at: chrono::Utc::now(),
        artifacts: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_common::{Language, NetworkPolicy, ResourceLimits};

    /// Minimal module with a `_start` that returns immediately.
    const EMPTY_START: &str = concat!(
        "0061736d01000000",
        "010401600000",
        "03020100",
        "070a01065f73746172740000",
        "0a040102000b"
    );

    /// Minimal module whose `_start` loops forever.
    const INFINITE_LOOP: &str = concat!(
        "0061736d01000000",
        "010401600000",
        "03020100",
        "070a01065f73746172740000",
        "0a0901070003400c000b0b"
    );

    /// One-page memory with a `_start` that tries to grow it by one page.
    const GROW_BEYOND_LIMIT: &str = concat!(
        "0061736d01000000",
        "010401600000",
        "03020100",
        "0503010001",
        "070a0106065f73746172740000",
        "0a09010700410140001a0b"
    );

    #[test]
    fn enforces_the_request_memory_limit_during_wasm_growth() {
        // One-page memory with an _start that tries to grow it by one more page.
        let grow_beyond_limit = concat!(
            "0061736d01000000",
            "010401600000",
            "03020100",
            "0503010001",
            "070a0106065f73746172740000",
            "0a09010700410140001a0b"
        );
        let mut limits = ResourceLimits::default();
        limits.memory_bytes = 65_536;
        let request = ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language: Language::Wasm,
            code: grow_beyond_limit.into(),
            limits,
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
            profile: Default::default(),
        };
        let engine = create_engine().unwrap();

        let result = execute_wasm_sync(&engine, &request);

        assert!(matches!(result, Err(SandboxError::Runtime(_))));
    }

    /// Deterministic xorshift64* PRNG (fixed seed, no extra dependency).
    fn next_random(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Seeded fuzz test: random bytes as a WASM module must never panic
    /// the adapter and must never run to completion — module validation
    /// rejects them with a runtime error. A panic (including inside
    /// Wasmtime's validator) or a spurious success fails the test.
    #[test]
    fn fuzz_random_bytes_are_rejected_safely() {
        let engine = create_engine().unwrap();
        let mut state = 0x5EED_F00D_CAFE_BABE_u64;
        for _ in 0..64 {
            let len = (next_random(&mut state) % 129) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| next_random(&mut state) as u8).collect();
            let request = ExecutionRequest {
                id: uuid::Uuid::new_v4(),
                language: Language::Wasm,
                code: hex::encode(&bytes),
                limits: ResourceLimits::default(),
                network: NetworkPolicy::Deny,
                artifacts: Vec::new(),
                profile: Default::default(),
            };
            assert!(
                matches!(
                    execute_wasm_sync(&engine, &request),
                    Err(SandboxError::Runtime(_))
                ),
                "random {}-byte module must be rejected, not run",
                len
            );
        }
    }

    /// Resolve supervisor + helper for tests, bypassing the
    /// `CORTEXENV_ENABLE_LINUX_SANDBOX` gate the way the Python
    /// supervised tests do (they pass the supervisor path explicitly).
    /// Returns `None` when either binary cannot be located.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn test_supervised_paths() -> Option<(PathBuf, PathBuf)> {
        let supervisor = crate::child::supervisor_binary()?;
        let helper = resolve_wasm_helper_binary(&supervisor)?;
        Some((supervisor, helper))
    }

    /// When the pilot gate sets `CORTEXENV_REQUIRE_SUPERVISOR`, a
    /// skipped supervised test is a failure, not a pass: the gate must
    /// prove the supervisor really ran. (Without it, a test binary
    /// that cannot resolve the supervisor silently returns `None` and
    /// reports `ok` — a vacuous pass that once hid the supervisor's
    /// inability to exec the WASM/JS helpers at all.)
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn require_supervisor() -> bool {
        std::env::var_os("CORTEXENV_REQUIRE_SUPERVISOR").is_some()
    }

    /// Run WASM behind the supervisor when the binaries exist; skip (do
    /// not fail) where they or the kernel feature are unavailable.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn supervised(
        code: &str,
        limits: ResourceLimits,
    ) -> Option<Result<ExecutionResult, SandboxError>> {
        let Some((supervisor, helper)) = test_supervised_paths() else {
            if require_supervisor() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor/helper binaries could not be resolved"
                );
            }
            return None;
        };
        let request = ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language: Language::Wasm,
            code: code.into(),
            limits,
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
            profile: Default::default(),
        };
        match execute_wasm_supervised(&request, &supervisor, &helper).await {
            Ok(result) => Some(Ok(result)),
            Err(SandboxError::Isolation) => {
                if require_supervisor() {
                    panic!(
                        "CORTEXENV_REQUIRE_SUPERVISOR is set but supervised execution failed with Isolation"
                    );
                }
                eprintln!("skipping supervised test: supervisor isolation unavailable here");
                None
            }
            Err(error) => Some(Err(error)),
        }
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_wasm_executes_trivial_module() {
        let _env_guard = crate::child::env_read_lock();
        let Some(result) = supervised(EMPTY_START, ResourceLimits::default()).await else {
            return;
        };
        let result = result.unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(!result.timed_out);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_wasm_trap_is_a_runtime_error() {
        let _env_guard = crate::child::env_read_lock();
        let mut limits = ResourceLimits::default();
        limits.memory_bytes = 65_536;
        let Some(result) = supervised(GROW_BEYOND_LIMIT, limits).await else {
            return;
        };
        assert!(
            matches!(result, Err(SandboxError::Runtime(_))),
            "{result:?}"
        );
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_wasm_infinite_loop_times_out() {
        let _env_guard = crate::child::env_read_lock();
        let mut limits = ResourceLimits::default();
        limits.timeout_ms = 25;
        let Some(result) = supervised(INFINITE_LOOP, limits).await else {
            return;
        };
        let result = result.unwrap();
        assert!(result.timed_out, "{result:?}");
        assert_eq!(result.exit_code, None);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[test]
    fn helper_resolution_fails_closed_on_an_explicit_bad_path() {
        let saved = std::env::var_os("CORTEXENV_WASM_HELPER");
        std::env::set_var(
            "CORTEXENV_WASM_HELPER",
            "/definitely/missing/cortexenv-wasm-helper",
        );
        let supervisor = PathBuf::from("/tmp/cortexenv-supervisor");
        assert!(resolve_wasm_helper_binary(&supervisor).is_none());
        match saved {
            Some(value) => std::env::set_var("CORTEXENV_WASM_HELPER", value),
            None => std::env::remove_var("CORTEXENV_WASM_HELPER"),
        }
    }
}
