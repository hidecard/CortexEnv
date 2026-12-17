//! Shared child-process execution for the out-of-process runtimes
//! (Python and Shell).
//!
//! Both adapters run guest code the same way: a child process is
//! spawned (behind the native supervisor in `restricted` mode, or
//! directly in `trusted` mode), the source is written to its stdin,
//! stdout/stderr are drained under the output cap, the process group
//! is killed on timeout, and requested workspace artifacts are
//! collected on a clean exit. Only the command construction differs
//! (interpreter + flags + environment), so each adapter supplies a
//! `build_command` closure and this module owns everything after
//! spawn. Extracted from `python.rs` in Phase 20 when Shell arrived;
//! the Python path is unchanged behaviourally (its tests prove it).

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
use nix::{
    errno::Errno,
    sys::signal::{kill, killpg, Signal},
    unistd::Pid,
};
use sandbox_common::{
    contract::{ArtifactManifestEntry, ArtifactRequest},
    ExecutionRequest, ExecutionResult, ResourceLimits, SandboxError,
};
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
use sandbox_core::linux::{ChildSupervisor, ChildSupervisorConfig, PreparedExecution};
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
use sandbox_core::security::SecurityMode;
use sandbox_core::ExecutionWorkspace;
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

/// Paths and flags a command builder needs. The cgroup admission
/// itself stays with the runner (it is moved into the process-group
/// guard after spawn); only the values the builder needs are copied
/// out here.
pub(crate) struct ChildPaths {
    /// The execution workspace (also the child working directory).
    pub workspace_path: PathBuf,
    /// `cgroup.procs` file to attach the child to, when cgroups are used.
    pub cgroup_procs: Option<PathBuf>,
    /// Whether the supervisor must fail closed when the pivot_root
    /// minimal rootfs is refused (restricted mode on Linux).
    pub require_pivot: bool,
    /// Whether the legacy stop-gate attach is needed (cgroup path).
    pub requires_attach: bool,
    /// Whether the supervisor manages this child (so the runner must not
    /// stop-gate it itself).
    pub supervisor_mode: bool,
}

/// Run one child process to completion under the request deadline.
///
/// `build_command` receives the prepared paths and the request limits
/// and returns a fully configured command (program, args, environment,
/// working directory, stdio, `kill_on_drop`). The runner spawns it,
/// drains its streams under the output cap, kills the process group on
/// timeout, collects requested artifacts on a clean exit, and maps the
/// supervisor's exit-77 isolation failure (never a guest exit code).
pub(crate) async fn run_child_process(
    request: &ExecutionRequest,
    cgroup_root: Option<&Path>,
    supervisor: Option<&Path>,
    artifact_dir: Option<&Path>,
    adapter_name: &str,
    build_command: impl FnOnce(&ChildPaths, &ResourceLimits) -> Command,
) -> Result<ExecutionResult, SandboxError> {
    #[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
    if supervisor.is_some() {
        return Err(SandboxError::Isolation);
    }
    let supervisor_mode = supervisor.is_some();

    let started = Instant::now();
    let output_limit = request.limits.output_bytes;
    let stdout_capture = Arc::new(Mutex::new(Vec::new()));
    let stderr_capture = Arc::new(Mutex::new(Vec::new()));
    let stdout_for_run = Arc::clone(&stdout_capture);
    let stderr_for_run = Arc::clone(&stderr_capture);
    let code = request.code.clone();
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    let admission = if let Some(root) = cgroup_root {
        ExecutionAdmission::Prepared(ChildSupervisor.prepare(
            request,
            &ChildSupervisorConfig {
                cgroup_root: Some(root.to_path_buf()),
                require_cgroup: true,
            },
        )?)
    } else {
        ExecutionAdmission::Workspace(ExecutionWorkspace::new()?)
    };
    #[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
    let admission = if cgroup_root.is_some() {
        return Err(SandboxError::Isolation);
    } else {
        ExecutionAdmission::Workspace(ExecutionWorkspace::new()?)
    };
    let workspace_path = admission.workspace_path();
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    let cgroup_procs = admission.cgroup_procs_path();
    #[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
    let cgroup_procs: Option<PathBuf> = None;
    let limits = request.limits.clone();
    let artifact_requests = request.artifacts.clone();
    let artifact_dir = artifact_dir.map(std::path::PathBuf::from);
    // Restricted mode requires the pivot_root minimal rootfs: a kernel
    // that refuses the pivot fails the execution instead of running
    // the runtime over the visible host root.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    let require_pivot = matches!(SecurityMode::configured(), Ok(SecurityMode::Restricted));
    #[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
    let require_pivot = false;
    let paths = ChildPaths {
        workspace_path,
        cgroup_procs,
        require_pivot,
        requires_attach: admission.requires_attach(),
        supervisor_mode,
    };
    let execution = async move {
        let mut command = build_command(&paths, &limits);
        #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
        command.process_group(0);
        // The workspace path is moved into the child command; keep a
        // copy so requested artifacts can be collected after exit.
        let workspace_for_artifacts = paths.workspace_path.clone();
        let mut child = command.spawn().map_err(|error| {
            SandboxError::Runtime(format!("could not start {adapter_name}: {error}"))
        })?;
        let mut process_group = ProcessGroupGuard::new(child.id(), Some(admission))?;
        // The supervisor attaches its own child to the cgroup and
        // resumes it internally; only the legacy shell stop-gate needs
        // the parent-side attach here.
        #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
        if process_group.requires_attach() && !paths.supervisor_mode {
            wait_for_child_stop(&mut child).await?;
            process_group.attach_and_release(child.id().ok_or(SandboxError::Isolation)?)?;
            resume_child(child.id().ok_or(SandboxError::Isolation)?)?;
        }

        let stdin = child.stdin.take().ok_or_else(|| {
            SandboxError::Runtime(format!("{adapter_name} child stdin was not available"))
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            SandboxError::Runtime(format!("{adapter_name} child stdout was not available"))
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            SandboxError::Runtime(format!("{adapter_name} child stderr was not available"))
        })?;

        let write_source = async move {
            let mut stdin = stdin;
            stdin.write_all(code.as_bytes()).await?;
            stdin.shutdown().await
        };
        let drain_stdout = drain_stream(stdout, stdout_for_run, output_limit);
        let drain_stderr = drain_stream(stderr, stderr_for_run, output_limit);
        let wait_child = wait_child_supervised(&mut child, &mut process_group);

        let (write_result, stdout_result, stderr_result, status_result) =
            tokio::join!(write_source, drain_stdout, drain_stderr, wait_child);

        write_result.map_err(|error| {
            SandboxError::Runtime(format!("could not send source to {adapter_name}: {error}"))
        })?;
        stdout_result.map_err(|error| {
            SandboxError::Runtime(format!("could not read {adapter_name} stdout: {error}"))
        })?;
        stderr_result.map_err(|error| {
            SandboxError::Runtime(format!("could not read {adapter_name} stderr: {error}"))
        })?;
        let status = status_result.map_err(|error| {
            SandboxError::Runtime(format!("could not wait for {adapter_name}: {error}"))
        })?;

        // Collect requested artifacts before the workspace guard drops.
        // Only a clean exit produces artifacts; anything else (timeout,
        // crash, spawn failure) leaves the workspace uncollected.
        let artifacts = if status.code() == Some(0) {
            collect_artifacts(
                &workspace_for_artifacts,
                &artifact_requests,
                artifact_dir.as_deref(),
            )
        } else {
            Vec::new()
        };

        Ok::<_, SandboxError>((status.code(), artifacts))
    };

    let execution_result = tokio::time::timeout(request.limits.timeout(), execution).await;
    let (exit_code, artifacts, timed_out) = match execution_result {
        Ok(result) => {
            let (code, artifacts) = result?;
            (code, artifacts, false)
        }
        Err(_) => (None, Vec::new(), true),
    };

    let stdout = captured_text(&stdout_capture, output_limit);
    let stderr = captured_text(&stderr_capture, output_limit);
    // The supervisor exits 77 only before the runtime starts, and always
    // reports why on stderr. Treat that as an isolation failure, not as a
    // user program that happened to exit 77.
    if supervisor_mode && exit_code == Some(77) && stderr.contains("cortexenv-supervisor:") {
        return Err(SandboxError::Isolation);
    }

    Ok(ExecutionResult {
        id: request.id,
        exit_code,
        stdout,
        stderr,
        timed_out,
        duration_ms: started.elapsed().as_millis(),
        completed_at: chrono::Utc::now(),
        artifacts,
    })
}

/// Collect requested output artifacts from the execution workspace.
///
/// Every path is re-validated at collection time and resolved strictly
/// inside the workspace; missing files, oversized files, and paths that
/// escape the workspace are skipped (never an error). Collected bytes are
/// written to `out_dir/<sha256>` when an output directory is given.
pub(crate) fn collect_artifacts(
    workspace: &Path,
    requests: &[ArtifactRequest],
    out_dir: Option<&Path>,
) -> Vec<ArtifactManifestEntry> {
    use sha2::Digest;
    let Some(out_dir) = out_dir else {
        return Vec::new();
    };
    let mut manifest = Vec::new();
    for request in requests {
        if request.validate().is_err() {
            continue;
        }
        let candidate = workspace.join(&request.path);
        let Ok(canonical) = candidate.canonicalize() else {
            continue;
        };
        let Ok(workspace_canonical) = workspace.canonicalize() else {
            continue;
        };
        if !canonical.starts_with(&workspace_canonical) || !canonical.is_file() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&canonical) else {
            continue;
        };
        if bytes.len() as u64 > ArtifactRequest::MAX_ARTIFACT_BYTES {
            continue;
        }
        let mut hasher = sha2::Sha256::new();
        hasher.update(&bytes);
        let sha256 = hex::encode(hasher.finalize());
        if std::fs::create_dir_all(out_dir).is_err() {
            continue;
        }
        if std::fs::write(out_dir.join(&sha256), &bytes).is_err() {
            continue;
        }
        manifest.push(ArtifactManifestEntry {
            path: request.path.clone(),
            media_type: request.media_type.clone(),
            size_bytes: bytes.len() as u64,
            sha256,
        });
    }
    manifest
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) enum ExecutionAdmission {
    Prepared(PreparedExecution),
    Workspace(ExecutionWorkspace),
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
impl ExecutionAdmission {
    fn workspace_path(&self) -> PathBuf {
        match self {
            Self::Prepared(prepared) => prepared.workspace().root().to_path_buf(),
            Self::Workspace(workspace) => workspace.root().to_path_buf(),
        }
    }

    fn requires_attach(&self) -> bool {
        match self {
            Self::Prepared(_) => true,
            Self::Workspace(_) => false,
        }
    }

    fn cgroup_procs_path(&self) -> Option<PathBuf> {
        match self {
            Self::Prepared(prepared) => {
                prepared.cgroup_path().map(|path| path.join("cgroup.procs"))
            }
            Self::Workspace(_) => None,
        }
    }
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
pub(crate) enum ExecutionAdmission {
    Workspace(ExecutionWorkspace),
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
impl ExecutionAdmission {
    fn workspace_path(&self) -> PathBuf {
        match self {
            Self::Workspace(workspace) => workspace.root().to_path_buf(),
        }
    }

    fn requires_attach(&self) -> bool {
        false
    }
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) struct ProcessGroupGuard {
    pgid: Pid,
    armed: bool,
    admission: Option<ExecutionAdmission>,
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
impl ProcessGroupGuard {
    pub(crate) fn new(
        pid: Option<u32>,
        admission: Option<ExecutionAdmission>,
    ) -> Result<Self, SandboxError> {
        let pid = pid.ok_or(SandboxError::Isolation)?;
        let pid = i32::try_from(pid).map_err(|_| SandboxError::Isolation)?;
        Ok(Self {
            pgid: Pid::from_raw(pid),
            armed: true,
            admission,
        })
    }

    fn requires_attach(&self) -> bool {
        self.admission
            .as_ref()
            .is_some_and(ExecutionAdmission::requires_attach)
    }

    fn attach_and_release(&mut self, pid: u32) -> Result<(), SandboxError> {
        let Some(ExecutionAdmission::Prepared(prepared)) = self.admission.as_mut() else {
            return Err(SandboxError::Isolation);
        };
        prepared.attach_child(pid)?;
        let _permit = prepared.release_source()?;
        Ok(())
    }

    pub(crate) fn terminate(&mut self) -> Result<(), SandboxError> {
        let result = loop {
            match killpg(self.pgid, Signal::SIGKILL) {
                Ok(()) | Err(Errno::ESRCH) => break Ok(()),
                Err(Errno::EINTR) => continue,
                Err(_) => break Err(SandboxError::Isolation),
            }
        };
        if let Some(ExecutionAdmission::Prepared(prepared)) = &self.admission {
            let _ = prepared.kill_children();
        }
        if result.is_ok() {
            self.armed = false;
        }
        result
    }
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) async fn wait_for_child_stop(
    child: &mut tokio::process::Child,
) -> Result<(), SandboxError> {
    let pid = child.id().ok_or(SandboxError::Isolation)?;
    let pid = i32::try_from(pid).map_err(|_| SandboxError::Isolation)?;
    loop {
        match nix::sys::wait::waitid(
            nix::sys::wait::Id::Pid(Pid::from_raw(pid)),
            nix::sys::wait::WaitPidFlag::WSTOPPED | nix::sys::wait::WaitPidFlag::WNOHANG,
        ) {
            Ok(nix::sys::wait::WaitStatus::Stopped(_, Signal::SIGSTOP)) => return Ok(()),
            Ok(nix::sys::wait::WaitStatus::StillAlive) => {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            Ok(_) => return Err(SandboxError::Isolation),
            Err(Errno::EINTR) => continue,
            Err(_) => return Err(SandboxError::Isolation),
        }
    }
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) fn resume_child(pid: u32) -> Result<(), SandboxError> {
    let pid = i32::try_from(pid).map_err(|_| SandboxError::Isolation)?;
    kill(Pid::from_raw(pid), Signal::SIGCONT).map_err(|_| SandboxError::Isolation)
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.terminate();
        }
    }
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
pub(crate) struct ProcessGroupGuard {
    /// The cgroup/workspace admission, kept alive until the guard
    /// drops. The workspace is a `TempDir`: it must outlive the
    /// child, which runs with it as its working directory, and
    /// artifacts are collected from it only after the child exits.
    /// Phase 21 (CI run 71): this guard used to drop the admission
    /// at creation, deleting the workspace mid-execution on Windows,
    /// so a guest file write failed, the exit code went non-zero,
    /// and no artifacts were collected
    /// (`sync_execute_collects_requested_artifacts` 0 instead of 1).
    /// The Linux guard already kept it; this one now does too.
    #[allow(dead_code)]
    admission: Option<ExecutionAdmission>,
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
impl ProcessGroupGuard {
    pub(crate) fn new(
        _pid: Option<u32>,
        admission: Option<ExecutionAdmission>,
    ) -> Result<Self, SandboxError> {
        Ok(Self { admission })
    }
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) async fn wait_child_supervised(
    child: &mut tokio::process::Child,
    process_group: &mut ProcessGroupGuard,
) -> io::Result<ExitStatus> {
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("child PID is unavailable"))?;
    let pid = i32::try_from(pid).map_err(io::Error::other)?;
    loop {
        match nix::sys::wait::waitid(
            nix::sys::wait::Id::Pid(Pid::from_raw(pid)),
            nix::sys::wait::WaitPidFlag::WEXITED
                | nix::sys::wait::WaitPidFlag::WNOWAIT
                | nix::sys::wait::WaitPidFlag::WNOHANG,
        ) {
            Ok(nix::sys::wait::WaitStatus::StillAlive) => {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            Ok(_) => break,
            Err(Errno::EINTR) => continue,
            Err(_) => return Err(io::Error::other("could not observe child exit")),
        }
    }
    process_group
        .terminate()
        .map_err(|_| io::Error::other("could not terminate process group"))?;
    child.wait().await
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
pub(crate) async fn wait_child_supervised(
    child: &mut tokio::process::Child,
    _process_group: &mut ProcessGroupGuard,
) -> io::Result<ExitStatus> {
    child.wait().await
}

/// Bytes one output stream may deliver past the capture limit before
/// the drain stops reading it (Phase 15 backpressure, TODO 116).
/// Past this point the child blocks on the OS pipe instead of the API
/// copying and discarding its output until the deadline; the execution
/// still ends at its deadline (timeout kill). Finite floods below the
/// margin complete normally with truncated output (see
/// `supervised_output_flood_is_truncated`). The capture itself stays
/// bounded by `output_bytes` throughout, so a flooder can never grow
/// API memory — only a bounded margin of CPU is spent discarding.
pub(crate) const OUTPUT_FLOOD_MARGIN_BYTES: usize = 1024 * 1024;

pub(crate) async fn drain_stream<R>(
    mut stream: R,
    capture: Arc<Mutex<Vec<u8>>>,
    limit: usize,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
{
    let mut buffer = [0_u8; 8192];
    let mut delivered: usize = 0;
    loop {
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            return Ok(());
        }
        delivered = delivered.saturating_add(count);
        let mut captured = capture
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let remaining = limit.saturating_sub(captured.len());
        captured.extend_from_slice(&buffer[..count.min(remaining)]);
        drop(captured);
        if delivered > limit.saturating_add(OUTPUT_FLOOD_MARGIN_BYTES) {
            tracing::warn!(
                delivered,
                limit,
                "output flood: stopping drain, child now throttled by the pipe until its deadline"
            );
            return Ok(());
        }
    }
}

fn captured_text(capture: &Mutex<Vec<u8>>, limit: usize) -> String {
    let bytes = capture
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    // Phase 21 (CI run 71): on Windows the C runtime and CPython
    // translate `\n` to `\r\n` when a program writes text to a pipe,
    // so the same program reported `hello\r\n` on Windows and
    // `hello\n` on Linux. The API promises one spelling, so the
    // Windows translation is undone here — the one place every
    // out-of-process runtime's stdout/stderr becomes text. Linux
    // output stays byte-faithful: a program that deliberately emits
    // `\r\n` keeps it. (WASM/JS are unaffected: their helpers capture
    // guest output in-process, never through OS text-mode pipes.)
    if cfg!(windows) {
        text = collapse_crlf(&text);
    }
    if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// Collapse CRLF pairs to LF, keeping a lone `\r` (progress output)
/// intact. Pure helper so the rule is unit-testable on every
/// platform; only called on Windows, from `captured_text`.
fn collapse_crlf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// Supervisor-binary resolution shared by the child-process adapters
/// (moved from `python.rs` in Phase 20 when Shell arrived: the
/// supervisor binary and the Linux-sandbox opt-in are not
/// Python-specific).
/// Whether the native Linux supervisor is available for `restricted` mode.
///
/// True only on Linux targets where the `cortexenv-supervisor` helper binary
/// can be located. It does not prove the kernel will grant namespaces; that
/// is checked at execution time and fails closed.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) fn linux_supervisor_available() -> bool {
    resolve_supervisor_binary().is_some()
}

/// Located supervisor binary path, when the helper can be found. The
/// WASM adapter reuses this so both supervised runtimes resolve the
/// same binary.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) fn supervisor_binary() -> Option<PathBuf> {
    resolve_supervisor_binary()
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
pub(crate) fn linux_supervisor_available() -> bool {
    false
}

/// Whether `restricted` mode may run Python right now: the Linux sandbox
/// opt-in is set and the supervisor helper binary can be located. Anything
/// else fails closed at the `Runtime::execute` gate.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) fn linux_supervisor_enabled() -> bool {
    configured_linux_sandbox().unwrap_or(false) && linux_supervisor_available()
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
pub(crate) fn linux_supervisor_enabled() -> bool {
    false
}

/// Locate the `cortexenv-supervisor` helper binary.
///
/// Order: `CORTEXENV_SUPERVISOR` (explicit path), the directory containing
/// the current executable's parent (covers `target/debug/` next to the test
/// binaries in `target/debug/deps/` and an installed `bin/` directory),
/// then `PATH`.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) fn resolve_supervisor_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CORTEXENV_SUPERVISOR") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
        return None;
    }
    // Test binaries live under `target/debug/build/<crate>/<hash>/out/`
    // (not `target/debug/deps/`), so a single parent hop never finds
    // the supervisor next to them. Walk up from the executable: the
    // `target/debug/` ancestor holds the freshly built supervisor.
    // Deployed binaries sit next to their helpers, so the walk also
    // covers `/usr/local/bin/` layouts.
    if let Ok(current) = std::env::current_exe() {
        let mut dir = current.parent().map(|path| path.to_path_buf());
        for _ in 0..8 {
            let Some(parent) = dir else { break };
            let candidate = parent.join("cortexenv-supervisor");
            if candidate.is_file() {
                return Some(candidate);
            }
            dir = parent.parent().map(|path| path.to_path_buf());
        }
    }
    let name = OsString::from("cortexenv-supervisor");
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|directory| directory.join(&name))
            .find(|candidate| candidate.is_file())
    })
}

/// No supervisor exists off Linux: there is no namespace-isolated
/// supervisor binary to resolve, so this always returns `None` and
/// `execute_with_artifact_dir` fails closed with `Isolation` when the
/// Linux sandbox is requested. The stub exists so the ungated call site
/// compiles on every target (Phase 20, CI run 48542147341:
/// `resolve_supervisor_binary` not in scope on Windows).
#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
pub(crate) fn resolve_supervisor_binary() -> Option<PathBuf> {
    None
}

/// Resolve a host interpreter/compiler executable (Phase 25: R,
/// Julia, and the C/C++/Go/Rust build profiles).
///
/// `override_var` (e.g. `CORTEXENV_RSCRIPT`) wins when set and
/// non-empty; otherwise `default_name` is searched on the parent
/// `PATH`. A value carrying a path separator is taken as a literal
/// path. Returns `None` when nothing usable exists, so the adapter
/// can report a clear "not found, install X or set Y" error instead
/// of a bare spawn failure. The returned path is absolute whenever
/// the search directory was, which the supervisor path requires.
pub(crate) fn resolve_executable(override_var: &str, default_name: &str) -> Option<PathBuf> {
    let name = match std::env::var_os(override_var) {
        Some(value) if !value.is_empty() => value,
        _ => OsString::from(default_name),
    };
    let path = Path::new(&name);
    if path.components().count() > 1 {
        return path.is_file().then(|| path.to_path_buf());
    }
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&search_path).collect();
    find_on_path(&name, &dirs)
}

/// Search `dirs` for a file named `name` (plus `name.exe` on
/// Windows). Pure over its arguments, so resolution is
/// unit-testable without touching the process environment (env
/// mutation in parallel tests poisoned the Shell suite in
/// Phase 22; do not reintroduce it).
pub(crate) fn find_on_path(name: &std::ffi::OsStr, dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        let mut exe = name.to_os_string();
        exe.push(".exe");
        for candidate in [dir.join(name), dir.join(exe)] {
            if candidate.is_file() {
                // Do NOT canonicalize: multi-call binaries dispatch
                // on argv[0]'s file name, and canonicalizing
                // `~/.cargo/bin/rustc` resolves the symlink to
                // `rustup`, which then rejects compiler flags
                // (reproduced Phase 25). Absolutize lexically
                // instead, preserving the final component.
                if candidate.is_absolute() {
                    return Some(candidate);
                }
                if let Ok(cwd) = std::env::current_dir() {
                    return Some(cwd.join(candidate));
                }
                return Some(candidate);
            }
        }
    }
    None
}

/// Build the child command for the Phase 25 adapters (R, Julia,
/// build profiles): behind the native supervisor with the named
/// seccomp profile when one is supplied (Linux), behind the legacy
/// cgroup stop-gate when admission requires it, or directly
/// otherwise. The caller sets cwd, stdio, and environment on the
/// returned command. `program` must be an absolute path for the
/// supervisor path (it becomes `--runtime` inside the rootfs).
pub(crate) fn build_child_command(
    program: OsString,
    args: &[OsString],
    seccomp_profile: &str,
    paths: &ChildPaths,
    supervisor: Option<&Path>,
    limits: &ResourceLimits,
) -> Command {
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    if let Some(supervisor) = supervisor {
        let mut command = Command::new(supervisor);
        command
            .arg("--workspace")
            .arg(&paths.workspace_path)
            .arg("--runtime-root")
            .arg("/usr")
            .arg("--runtime")
            .arg(&program)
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
        if paths.require_pivot {
            command.arg("--require-pivot");
        }
        if let Some(procs) = &paths.cgroup_procs {
            command.arg("--cgroup-procs").arg(procs);
        }
        command.arg("--");
        command.args(args);
        return command;
    }
    #[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
    let _ = (seccomp_profile, supervisor, limits);
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    if paths.requires_attach {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", "kill -STOP $$; exec \"$@\"", "cortexenv-child"]);
        shell.arg(&program);
        shell.args(args);
        return shell;
    }
    let mut command = Command::new(program);
    command.args(args);
    command
}

/// Test-only lock serializing environment writers against readers.
///
/// Several dispatch tests mutate process-global env
/// (`CORTEXENV_SECURITY_MODE`, `CORTEXENV_ENABLE_LINUX_SANDBOX`,
/// `CORTEXENV_SHELL`) while every other dispatch test reads the
/// same variables through `Runtime::execute`; under cargo's
/// default test parallelism a reader could observe the flipped
/// environment and take the supervised path unexpectedly
/// (reproduced Phase 25: a Shell stderr assertion gained the
/// supervisor's procfs warning). Readers take the read guard,
/// writers the write guard; readers still run in parallel.
#[cfg(test)]
fn env_lock() -> &'static std::sync::RwLock<()> {
    static LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());
    &LOCK
}

#[cfg(test)]
pub(crate) fn env_read_lock() -> std::sync::RwLockReadGuard<'static, ()> {
    // Poison only means an earlier test panicked while holding the
    // lock; that must not cascade into every later test.
    match env_lock().read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Write side of [`env_read_lock`], for tests that mutate env.
#[cfg(test)]
pub(crate) fn env_write_lock() -> std::sync::RwLockWriteGuard<'static, ()> {
    match env_lock().write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(crate) fn configured_linux_sandbox() -> Result<bool, SandboxError> {
    let value = match std::env::var("CORTEXENV_ENABLE_LINUX_SANDBOX") {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => return Err(SandboxError::Isolation),
    };
    parse_linux_sandbox_setting(value.as_deref())
}

pub(crate) fn parse_linux_sandbox_setting(value: Option<&str>) -> Result<bool, SandboxError> {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("") | Some("0") | Some("false") => Ok(false),
        Some("1") | Some("true") => Ok(true),
        _ => Err(SandboxError::Isolation),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_crlf_collapses_pairs_and_keeps_lone_cr() {
        assert_eq!(collapse_crlf("hello\r\n"), "hello\n");
        assert_eq!(collapse_crlf("a\r\nb\r\n"), "a\nb\n");
        assert_eq!(collapse_crlf("a\rb\n"), "a\rb\n");
        assert_eq!(collapse_crlf("no newlines"), "no newlines");
        assert_eq!(collapse_crlf(""), "");
    }

    #[test]
    fn find_on_path_finds_named_binary_and_misses_cleanly() {
        let dir =
            std::env::temp_dir().join(format!("cortexenv-find-on-path-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("cortexenv-fake-tool");
        std::fs::write(&tool, b"#!/bin/sh\n").unwrap();
        let found = find_on_path(
            std::ffi::OsStr::new("cortexenv-fake-tool"),
            std::slice::from_ref(&dir),
        )
        .expect("tool in search dir must resolve");
        assert_eq!(found.canonicalize().unwrap(), tool.canonicalize().unwrap());
        assert!(find_on_path(
            std::ffi::OsStr::new("cortexenv-no-such-tool"),
            std::slice::from_ref(&dir),
        )
        .is_none());
        assert!(find_on_path(std::ffi::OsStr::new("cortexenv-fake-tool"), &[]).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Phase 21 (CI run 71): the non-Linux guard dropped the
    /// admission at creation, deleting the execution workspace while
    /// the child still ran in it — guest file writes failed and no
    /// artifacts were collected on Windows. The guard must keep the
    /// workspace alive until it drops (after artifact collection).
    /// Linux-only by construction: the Linux guard keeps the
    /// admission in its struct already, and its `new` needs a live
    /// pid; this test targets the Windows/macOS path.
    #[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
    #[test]
    fn process_group_guard_keeps_workspace_alive_until_drop() {
        let workspace = ExecutionWorkspace::new().expect("workspace");
        let root = workspace.root().to_path_buf();
        let admission = ExecutionAdmission::Workspace(workspace);
        let guard = ProcessGroupGuard::new(None, Some(admission)).expect("guard");
        assert!(
            root.exists(),
            "workspace must survive guard creation: the child still runs in it"
        );
        drop(guard);
        assert!(
            !root.exists(),
            "workspace must be removed when the guard drops"
        );
    }
}
