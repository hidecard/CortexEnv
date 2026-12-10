//! Shared out-of-process launch path for the JSON-IPC helper binaries
//! (`cortexenv-wasm-helper`, `cortexenv-js-helper`).
//!
//! Both helpers run the same way: the runtime spawns
//! `cortexenv-supervisor` with the helper binary as its `--runtime`,
//! writes one JSON request to the supervisor's stdin, and reads one JSON
//! result from its stdout. This module owns that spawn/drain/timeout/
//! group-kill sequence once, so the WASM and JavaScript adapters only
//! differ in their request/result shapes and seccomp profiles. Python
//! keeps its own launch path (its stdin is program source, its stdout
//! is program output, and it carries cgroup admission).
//!
//! Failure mapping (shared by both helpers): the supervisor exits 77
//! only before the helper starts, and always reports why on stderr —
//! that is `SandboxError::Isolation`. Any other non-zero supervisor
//! exit is a `SandboxError::Runtime`. A helper that never reports
//! within the request timeout plus slack is killed with its process
//! group and reported as a timeout, never trusted to have finished.

use sandbox_common::{ExecutionRequest, SandboxError};
use sandbox_core::{security::SecurityMode, ExecutionWorkspace};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    time::Instant,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

/// Extra wall-clock slack beyond the request timeout before the runtime
/// kills the supervisor process group. The helper normally reports its
/// own deadline timeout; the slack only covers a helper that hangs
/// instead of reporting.
const SUPERVISED_TIMEOUT_SLACK: std::time::Duration = std::time::Duration::from_secs(2);

/// Outcome of one supervised helper run.
pub(crate) enum SupervisedRun {
    /// The helper finished (exit status available) with its captured
    /// streams. `stdout` is the helper's result JSON (bounded by the
    /// caller's cap); `stderr` is the helper's diagnostics (bounded by
    /// the request's output limit). The exit status itself is already
    /// checked here (exit 77 → isolation, other non-zero → runtime),
    /// so callers only need the streams.
    Finished { stdout: Vec<u8>, stderr: String },
    /// The helper never reported within timeout + slack; the supervisor
    /// process group was killed. The caller reports a timeout.
    TimedOut,
}

/// Whether the supervisor must fail closed when the pivot_root minimal
/// rootfs is unavailable: true in `restricted` mode, false otherwise
/// (trusted/dev mode keeps the warn-and-continue degradation).
pub(crate) fn require_pivot_for_current_mode() -> bool {
    matches!(SecurityMode::configured(), Ok(SecurityMode::Restricted))
}

/// Locate a helper binary (`cortexenv-wasm-helper`,
/// `cortexenv-js-helper`).
///
/// Order: the explicit env var (`CORTEXENV_WASM_HELPER` /
/// `CORTEXENV_JS_HELPER`), the directory containing the supervisor
/// binary, the directory containing the current executable's parent
/// (covers `target/debug/` next to the test binaries in
/// `target/debug/deps/`), then `PATH`. An explicit env var pointing at
/// a missing file fails closed (returns `None`) instead of falling
/// through to another candidate.
pub(crate) fn resolve_helper_binary(
    supervisor: &Path,
    env_var: &str,
    binary_name: &str,
) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(env_var) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
        return None;
    }
    if let Some(dir) = supervisor.parent() {
        let candidate = dir.join(binary_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    // Test binaries live under `target/debug/build/<crate>/<hash>/out/`
    // (not `target/debug/deps/`), so a single parent hop never finds
    // the helper next to them. Walk up from the executable: the
    // `target/debug/` ancestor holds the freshly built helpers.
    if let Ok(current) = std::env::current_exe() {
        let mut dir = current.parent().map(|path| path.to_path_buf());
        for _ in 0..8 {
            let Some(parent) = dir else { break };
            let candidate = parent.join(binary_name);
            if candidate.is_file() {
                return Some(candidate);
            }
            dir = parent.parent().map(|path| path.to_path_buf());
        }
    }
    let name = OsString::from(binary_name);
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|directory| directory.join(&name))
            .find(|candidate| candidate.is_file())
    })
}

/// Kill the supervisor's whole process group when the helper is
/// abandoned (timeout backstop or caller drop). The supervisor is the
/// group leader; its forked children (middle child, helper) inherit the
/// group, so killing the group also kills a helper that outlived its
/// deadline instead of reporting.
struct SupervisorGroupGuard {
    pid: i32,
    armed: bool,
}

impl SupervisorGroupGuard {
    fn new(pid: u32) -> Option<Self> {
        i32::try_from(pid).ok().map(|pid| Self { pid, armed: true })
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn kill_group(&self) {
        // Linux only: kill the supervisor's whole process group so a
        // helper that outlived its deadline dies with it. On other
        // targets there is no process-group concept; the child itself
        // is still killed on drop via `kill_on_drop(true)` on the
        // Command, so the timeout backstop holds there too.
        #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
        {
            use nix::{
                sys::signal::{killpg, Signal},
                unistd::Pid,
            };
            let _ = killpg(Pid::from_raw(self.pid), Signal::SIGKILL);
        }
        #[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
        let _ = self.pid;
    }
}

impl Drop for SupervisorGroupGuard {
    fn drop(&mut self) {
        if self.armed {
            self.kill_group();
        }
    }
}

/// Drain one piped stream into a bounded buffer (excess bytes dropped).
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

/// Run one helper behind the supervisor and return its streams.
///
/// `seccomp_profile` is `"wasm"` or `"javascript"`; `request_json` is
/// written to the helper's stdin; `stdout_cap` bounds the result JSON
/// accepted on stdout. The helper's own deadline is the request
/// timeout; this function only kills the supervisor process group
/// after the timeout plus slack, so a looping guest is normally
/// reported as a structured timeout by the helper itself.
pub(crate) async fn run_supervised(
    request: &ExecutionRequest,
    supervisor: &Path,
    helper: &Path,
    seccomp_profile: &str,
    request_json: String,
    stdout_cap: usize,
) -> Result<SupervisedRun, SandboxError> {
    use tokio::time::timeout;

    let started = Instant::now();
    let limits = request.limits.clone();
    let workspace = ExecutionWorkspace::new()?;
    let workspace_path = workspace.root().to_path_buf();

    let mut command = Command::new(supervisor);
    command
        .arg("--workspace")
        .arg(&workspace_path)
        .arg("--runtime-root")
        .arg("/usr")
        .arg("--runtime")
        .arg(helper)
        .arg("--seccomp-profile")
        .arg(seccomp_profile)
        .arg("--memory-bytes")
        .arg(limits.memory_bytes.to_string())
        .arg("--timeout-ms")
        .arg(limits.timeout_ms.to_string())
        .arg("--processes")
        .arg(limits.process_count.to_string())
        .arg("--fds")
        .arg(limits.file_descriptors.to_string());
    if require_pivot_for_current_mode() {
        command.arg("--require-pivot");
    }
    command
        .current_dir(&workspace_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .kill_on_drop(true);
    // Unix only: put the supervisor in its own process group so the
    // timeout backstop can kill the whole group. `process_group` does
    // not exist on Windows; there the child alone is killed on drop.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    command.process_group(0);

    let mut child = command.spawn().map_err(|error| {
        SandboxError::Runtime(format!("could not start supervised helper: {error}"))
    })?;
    let mut group = SupervisorGroupGuard::new(child.id().ok_or(SandboxError::Isolation)?)
        .ok_or(SandboxError::Isolation)?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| SandboxError::Runtime("supervisor stdin was not available".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| SandboxError::Runtime("supervisor stdout was not available".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| SandboxError::Runtime("supervisor stderr was not available".into()))?;

    let output_limit = limits.output_bytes;
    // The wait borrows `child` instead of moving it, so the timeout
    // path below can still kill the group and reap the supervisor
    // after the future is dropped.
    let execution = async {
        stdin.write_all(request_json.as_bytes()).await?;
        stdin.shutdown().await?;
        drop(stdin);
        let (stdout_bytes, stderr_bytes, status) = tokio::join!(
            drain_bounded(stdout, stdout_cap),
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
                "could not run supervised helper: {error}"
            )));
        }
        Err(_) => {
            // Outer timeout: the helper never reported (hung past its own
            // deadline). The group is dead; the caller reports a timeout.
            let _ = started;
            return Ok(SupervisedRun::TimedOut);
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
            "supervised helper exited unsuccessfully (status: {status}); stderr: {}",
            stderr.chars().take(500).collect::<String>()
        )));
    }
    Ok(SupervisedRun::Finished {
        stdout: stdout_bytes,
        stderr,
    })
}
