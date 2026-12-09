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
use std::path::{Path, PathBuf};
use wasmtime::{Engine, Instance, Module, Store, StoreLimitsBuilder};

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
use sandbox_core::ExecutionWorkspace;
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
use std::{ffi::OsString, process::Stdio, time::Instant};
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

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

/// Extra wall-clock slack beyond the request timeout before the runtime
/// kills the supervisor process group. The helper normally traps on its
/// own epoch deadline at `timeout_ms` and reports the timeout itself;
/// the slack only covers a helper that hangs instead of trapping.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
const SUPERVISED_TIMEOUT_SLACK: std::time::Duration = std::time::Duration::from_secs(2);

/// Supervisor + helper paths for the out-of-process WASM path, when the
/// Linux sandbox is enabled and both binaries can be located. `None`
/// means the supervised path is unavailable and the caller must fail
/// closed (restricted mode) or fall back to the in-process adapter
/// (trusted mode only).
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) fn supervised_paths() -> Option<(PathBuf, PathBuf)> {
    if !crate::python::linux_supervisor_enabled() {
        return None;
    }
    let supervisor = crate::python::supervisor_binary()?;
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

/// Locate the `cortexenv-wasm-helper` binary.
///
/// Order: `CORTEXENV_WASM_HELPER` (explicit path), the directory
/// containing the supervisor binary, the directory containing the
/// current executable's parent (covers `target/debug/` next to the test
/// binaries in `target/debug/deps/`), then `PATH`.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
fn resolve_wasm_helper_binary(supervisor: &Path) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CORTEXENV_WASM_HELPER") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
        return None;
    }
    if let Some(dir) = supervisor.parent() {
        let candidate = dir.join("cortexenv-wasm-helper");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent().and_then(|deps| deps.parent()) {
            let candidate = dir.join("cortexenv-wasm-helper");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let name = OsString::from("cortexenv-wasm-helper");
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|directory| directory.join(&name))
            .find(|candidate| candidate.is_file())
    })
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

/// Kill the supervisor's whole process group when the helper is
/// abandoned (timeout backstop or caller drop). The supervisor is the
/// group leader; its forked children (middle child, helper) inherit the
/// group, so killing the group also kills a helper that outlived its
/// epoch deadline instead of trapping.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
struct SupervisorGroupGuard {
    pid: i32,
    armed: bool,
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
impl SupervisorGroupGuard {
    fn new(pid: u32) -> Option<Self> {
        i32::try_from(pid).ok().map(|pid| Self { pid, armed: true })
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn kill_group(&self) {
        use nix::{
            sys::signal::{killpg, Signal},
            unistd::Pid,
        };
        let _ = killpg(Pid::from_raw(self.pid), Signal::SIGKILL);
    }
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
impl Drop for SupervisorGroupGuard {
    fn drop(&mut self) {
        if self.armed {
            self.kill_group();
        }
    }
}

/// Drain one piped stream into a bounded buffer (excess bytes dropped).
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
async fn drain_bounded<R>(mut stream: R, limit: usize) -> std::io::Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let mut captured = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            return Ok(captured);
        }
        let remaining = limit.saturating_sub(captured.len());
        captured.extend_from_slice(&buffer[..count.min(remaining)]);
    }
}

/// Execute a WASM request out-of-process: the supervisor forks the
/// helper into fresh namespaces behind the WASM seccomp allowlist, the
/// helper runs the module and returns one JSON result on stdout.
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
    use tokio::time::timeout;

    let started = Instant::now();
    let limits = request.limits.clone();
    let workspace = ExecutionWorkspace::new()?;
    let workspace_path = workspace.root().to_path_buf();
    let helper_request = HelperRequest {
        code_hex: request.code.clone(),
        memory_bytes: limits.memory_bytes,
        timeout_ms: limits.timeout_ms,
    };
    let helper_input = serde_json::to_string(&helper_request).map_err(|error| {
        SandboxError::Runtime(format!("could not encode WASM request: {error}"))
    })?;

    let mut command = Command::new(supervisor);
    command
        .arg("--workspace")
        .arg(&workspace_path)
        .arg("--runtime-root")
        .arg("/usr")
        .arg("--runtime")
        .arg(helper)
        .arg("--seccomp-profile")
        .arg("wasm")
        .arg("--memory-bytes")
        .arg(limits.memory_bytes.to_string())
        .arg("--timeout-ms")
        .arg(limits.timeout_ms.to_string())
        .arg("--processes")
        .arg(limits.process_count.to_string())
        .arg("--fds")
        .arg(limits.file_descriptors.to_string())
        .current_dir(&workspace_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .kill_on_drop(true);
    command.process_group(0);

    let mut child = command.spawn().map_err(|error| {
        SandboxError::Runtime(format!("could not start WASM supervisor: {error}"))
    })?;
    let mut group = SupervisorGroupGuard::new(child.id().ok_or(SandboxError::Isolation)?)
        .ok_or(SandboxError::Isolation)?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| SandboxError::Runtime("WASM supervisor stdin was not available".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| SandboxError::Runtime("WASM supervisor stdout was not available".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| SandboxError::Runtime("WASM supervisor stderr was not available".into()))?;

    let output_limit = limits.output_bytes;
    // The wait borrows `child` instead of moving it, so the timeout
    // path below can still kill the group and reap the supervisor
    // after the future is dropped.
    let execution = async {
        stdin.write_all(helper_input.as_bytes()).await?;
        stdin.shutdown().await?;
        drop(stdin);
        let (stdout_bytes, stderr_bytes, status) = tokio::join!(
            drain_bounded(stdout, HELPER_STDOUT_CAP_BYTES),
            drain_bounded(stderr, output_limit),
            child.wait()
        );
        std::io::Result::Ok((stdout_bytes?, stderr_bytes?, status?))
    };
    let outer_timeout = limits.timeout() + SUPERVISED_TIMEOUT_SLACK;
    let outcome = timeout(outer_timeout, execution).await;
    // Whatever happened, the group must not outlive this call.
    group.kill_group();
    group.disarm();
    // Reap the supervisor after the group kill (it may have been the
    // timeout path); a second wait is a no-op when it already exited.
    let _ = child.wait().await;

    let (stdout_bytes, stderr_bytes, status) = match outcome {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => {
            return Err(SandboxError::Runtime(format!(
                "could not run supervised WASM: {error}"
            )));
        }
        Err(_) => {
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
    };
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
    // The supervisor exits 77 only before the helper starts, and always
    // reports why on stderr. Treat that as an isolation failure, not as
    // a guest that happened to exit 77.
    if status.code() == Some(77) && stderr.contains("cortexenv-supervisor:") {
        return Err(SandboxError::Isolation);
    }
    if !status.success() {
        return Err(SandboxError::Runtime(format!(
            "WASM supervisor exited unsuccessfully (status: {status}); stderr: {}",
            stderr.chars().take(500).collect::<String>()
        )));
    }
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
        };
        let engine = create_engine().unwrap();

        let result = execute_wasm_sync(&engine, &request);

        assert!(matches!(result, Err(SandboxError::Runtime(_))));
    }

    /// Resolve supervisor + helper for tests, bypassing the
    /// `CORTEXENV_ENABLE_LINUX_SANDBOX` gate the way the Python
    /// supervised tests do (they pass the supervisor path explicitly).
    /// Returns `None` when either binary cannot be located.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn test_supervised_paths() -> Option<(PathBuf, PathBuf)> {
        let supervisor = crate::python::supervisor_binary()?;
        let helper = resolve_wasm_helper_binary(&supervisor)?;
        Some((supervisor, helper))
    }

    /// Run WASM behind the supervisor when the binaries exist; skip (do
    /// not fail) where they or the kernel feature are unavailable.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn supervised(
        code: &str,
        limits: ResourceLimits,
    ) -> Option<Result<ExecutionResult, SandboxError>> {
        let Some((supervisor, helper)) = test_supervised_paths() else {
            return None;
        };
        let request = ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language: Language::Wasm,
            code: code.into(),
            limits,
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
        };
        match execute_wasm_supervised(&request, &supervisor, &helper).await {
            Ok(result) => Some(Ok(result)),
            Err(SandboxError::Isolation) => {
                eprintln!("skipping supervised test: supervisor isolation unavailable here");
                None
            }
            Err(error) => Some(Err(error)),
        }
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_wasm_executes_trivial_module() {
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
        std::env::set_var(
            "CORTEXENV_WASM_HELPER",
            "/definitely/missing/cortexenv-wasm-helper",
        );
        let supervisor = PathBuf::from("/tmp/cortexenv-supervisor");
        assert!(resolve_wasm_helper_binary(&supervisor).is_none());
        std::env::remove_var("CORTEXENV_WASM_HELPER");
    }
}
