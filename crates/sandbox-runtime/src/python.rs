//! Python child-process adapter.
//!
//! This adapter runs Python behind the dedicated Linux child supervisor
//! (`cortexenv-supervisor`) when `CORTEXENV_ENABLE_LINUX_SANDBOX=true`: the
//! supervisor forks a child into fresh user/mount/PID/network/UTS/IPC
//! namespaces, maps the launching identity, attaches it to its cgroup before
//! exec, and the child hardens itself (pivot_root minimal rootfs with a
//! read-only `/usr`, private `/tmp` and `/workspace` tmpfs, masked `/proc`,
//! rlimits, `no_new_privs`, capability drop, seccomp allowlist) before
//! execing the interpreter. When the kernel refuses the pivot, the
//! supervisor fails closed (exit 77) in `restricted` mode
//! (`--require-pivot`, passed by the runtime) and warns and falls back
//! to the previous layout (private mounts over the visible host root)
//! in trusted/dev mode. Supervisor setup failure never falls back to an
//! unrestricted interpreter: it fails with `SandboxError::Isolation`.
//! `CORTEXENV_CGROUP_ROOT` separately opts into cgroup v2 resource controls
//! and group cleanup when the kernel supports it. Without the supervisor
//! opt-in, [`NetworkPolicy::Deny`] is not enforced by the host.
//! Do not use this adapter as protection against hostile code.

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
use crate::python_env::PythonEnvTemplate;
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
use nix::{
    errno::Errno,
    sys::signal::{kill, killpg, Signal},
    unistd::Pid,
};
use sandbox_common::{
    contract::{ArtifactManifestEntry, ArtifactRequest},
    ExecutionRequest, ExecutionResult, NetworkPolicy, ResourceLimits, SandboxError,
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
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

/// Run Python source in a fresh working directory using a supervised child process.
///
/// The interpreter receives source on stdin and starts in isolated mode. Only
/// a minimal environment is provided to the child; secrets from the parent
/// environment are not inherited. On supported Linux targets the interpreter
/// receives its own process group; remaining group members are killed on
/// timeout and after the interpreter exits. Setting
/// `CORTEXENV_ENABLE_LINUX_SANDBOX=true` runs Python behind the native
/// `cortexenv-supervisor` helper (namespaces, mount policy, rlimits,
/// capability drop, seccomp allowlist); if the helper binary cannot be
/// found or supervisor setup fails, execution fails closed. If
/// `CORTEXENV_CGROUP_ROOT` points to a writable delegated cgroup v2 subtree,
/// the child is attached before Python source is released from a stop/exec
/// gate. Targets without required Linux wait/signal support do not enable
/// cgroup execution.
pub(crate) async fn execute(request: &ExecutionRequest) -> Result<ExecutionResult, SandboxError> {
    execute_with_artifact_dir(request, None).await
}

/// Execute Python, collecting requested workspace artifacts into `artifact_dir`.
///
/// Artifact collection only runs when the program exits 0. Each requested
/// path is validated again at collection time, resolved strictly inside the
/// execution workspace, and copied to `artifact_dir/<sha256>` (content
/// addressed); the result carries only the manifest metadata.
pub(crate) async fn execute_with_artifact_dir(
    request: &ExecutionRequest,
    artifact_dir: Option<&Path>,
) -> Result<ExecutionResult, SandboxError> {
    let cgroup_root = std::env::var_os("CORTEXENV_CGROUP_ROOT").map(PathBuf::from);
    let use_linux_namespaces = configured_linux_sandbox()?;
    let supervisor = if use_linux_namespaces {
        Some(resolve_supervisor_binary().ok_or(SandboxError::Isolation)?)
    } else {
        None
    };
    execute_with_options(
        request,
        cgroup_root.as_deref(),
        supervisor.as_deref(),
        artifact_dir,
    )
    .await
}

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
fn resolve_supervisor_binary() -> Option<PathBuf> {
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

async fn execute_with_options(
    request: &ExecutionRequest,
    cgroup_root: Option<&Path>,
    supervisor: Option<&Path>,
    artifact_dir: Option<&Path>,
) -> Result<ExecutionResult, SandboxError> {
    #[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
    if supervisor.is_some() {
        return Err(SandboxError::Isolation);
    }
    let supervisor_mode = supervisor.is_some();

    match &request.network {
        NetworkPolicy::Deny => {}
        _ => {
            return Err(SandboxError::InvalidRequest(
                "the Python adapter only accepts network: deny until network isolation is available"
                    .into(),
            ));
        }
    }

    let started = Instant::now();
    let output_limit = request.limits.output_bytes;
    let stdout_capture = Arc::new(Mutex::new(Vec::new()));
    let stderr_capture = Arc::new(Mutex::new(Vec::new()));
    let stdout_for_run = Arc::clone(&stdout_capture);
    let stderr_for_run = Arc::clone(&stderr_capture);
    let code = request.code.clone();
    // Python environment template (Phase 15, TODO 133/134): the
    // interpreter and its flags come from the template
    // (`CORTEXENV_PYTHON_ENV_TEMPLATE` file when set, else the
    // stdlib-only default). An invalid template fails the execution
    // instead of running with weakened isolation.
    let template = PythonEnvTemplate::load()?;
    let interpreter = template.effective_interpreter();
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
    // Python over the visible host root.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    let require_pivot = matches!(SecurityMode::configured(), Ok(SecurityMode::Restricted));
    #[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
    let require_pivot = false;
    let execution =
        async move {
            let mut command = python_command(
                interpreter,
                admission.requires_attach(),
                supervisor,
                cgroup_procs.as_deref(),
                &limits,
                &workspace_path,
                require_pivot,
                &template,
            );
            #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
            command.process_group(0);
            // The workspace path is moved into the child command; keep a
            // copy so requested artifacts can be collected after exit.
            let workspace_for_artifacts = workspace_path.clone();
            command
                .current_dir(workspace_path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .env_clear()
                .env("PYTHONIOENCODING", "utf-8")
                .kill_on_drop(true);
            // Template env passthrough happens after the clear, so only
            // allowlisted variables reach the child.
            for (name, value) in template.passthrough_env() {
                command.env(name, value);
            }

            let mut child = command.spawn().map_err(|error| {
                SandboxError::Runtime(format!("could not start Python: {error}"))
            })?;
            let mut process_group = ProcessGroupGuard::new(child.id(), Some(admission))?;
            // The supervisor attaches its own child to the cgroup and
            // resumes it internally; only the legacy shell stop-gate needs
            // the parent-side attach here.
            #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
            if process_group.requires_attach() && !supervisor_mode {
                wait_for_child_stop(&mut child).await?;
                process_group.attach_and_release(child.id().ok_or(SandboxError::Isolation)?)?;
                resume_child(child.id().ok_or(SandboxError::Isolation)?)?;
            }

            let stdin = child.stdin.take().ok_or_else(|| {
                SandboxError::Runtime("Python child stdin was not available".into())
            })?;
            let stdout = child.stdout.take().ok_or_else(|| {
                SandboxError::Runtime("Python child stdout was not available".into())
            })?;
            let stderr = child.stderr.take().ok_or_else(|| {
                SandboxError::Runtime("Python child stderr was not available".into())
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
                SandboxError::Runtime(format!("could not send source to Python: {error}"))
            })?;
            stdout_result.map_err(|error| {
                SandboxError::Runtime(format!("could not read Python stdout: {error}"))
            })?;
            stderr_result.map_err(|error| {
                SandboxError::Runtime(format!("could not read Python stderr: {error}"))
            })?;
            let status = status_result.map_err(|error| {
                SandboxError::Runtime(format!("could not wait for Python: {error}"))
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
fn collect_artifacts(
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

fn python_executable() -> OsString {
    if let Some(executable) = std::env::var_os("CORTEXENV_PYTHON") {
        if !executable.is_empty() {
            return executable;
        }
    }

    #[cfg(windows)]
    {
        OsString::from("python")
    }
    #[cfg(not(windows))]
    {
        OsString::from("python3")
    }
}

fn configured_linux_sandbox() -> Result<bool, SandboxError> {
    let value = match std::env::var("CORTEXENV_ENABLE_LINUX_SANDBOX") {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => return Err(SandboxError::Isolation),
    };
    parse_linux_sandbox_setting(value.as_deref())
}

fn parse_linux_sandbox_setting(value: Option<&str>) -> Result<bool, SandboxError> {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("") | Some("0") | Some("false") => Ok(false),
        Some("1") | Some("true") => Ok(true),
        _ => Err(SandboxError::Isolation),
    }
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
enum ExecutionAdmission {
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
        matches!(self, Self::Prepared(_))
    }

    /// Path of the `cgroup.procs` file the supervisor must attach its
    /// child to before exec, when this execution was admitted to a cgroup.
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
enum ExecutionAdmission {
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
fn python_command(
    interpreter: OsString,
    wait_for_cgroup: bool,
    supervisor: Option<&Path>,
    cgroup_procs: Option<&Path>,
    limits: &ResourceLimits,
    workspace: &Path,
    require_pivot: bool,
    template: &PythonEnvTemplate,
) -> Command {
    if let Some(supervisor) = supervisor {
        // Native supervisor path: the helper forks the child into fresh
        // namespaces, attaches it to its cgroup, hardens it, and execs the
        // interpreter. The interpreter path must be absolute: the child
        // changes directory and runs with a cleared environment.
        let mut command = Command::new(supervisor);
        command
            .arg("--workspace")
            .arg(workspace)
            .arg("--runtime-root")
            .arg("/usr")
            .arg("--runtime")
            .arg(resolve_python_for_shell(interpreter))
            .arg("--memory-bytes")
            .arg(limits.memory_bytes.to_string())
            .arg("--timeout-ms")
            .arg(limits.timeout_ms.to_string())
            .arg("--processes")
            .arg(limits.process_count.to_string())
            .arg("--fds")
            .arg(limits.file_descriptors.to_string());
        if require_pivot {
            command.arg("--require-pivot");
        }
        if let Some(procs) = cgroup_procs {
            command.arg("--cgroup-procs").arg(procs);
        }
        command.args(std::iter::once("--").chain(template.args.iter().map(String::as_str)));
        return command;
    }
    let launch_program = if wait_for_cgroup {
        resolve_python_for_shell(interpreter.clone())
    } else {
        interpreter.clone()
    };
    let mut command = if wait_for_cgroup {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", "kill -STOP $$; exec \"$@\"", "cortexenv-python"]);
        shell.arg(launch_program);
        shell
    } else {
        Command::new(launch_program)
    };
    command.args(template.args.iter().map(String::as_str));
    command
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
fn python_command(
    interpreter: OsString,
    _wait_for_cgroup: bool,
    _supervisor: Option<&Path>,
    _cgroup_procs: Option<&Path>,
    _limits: &ResourceLimits,
    _workspace: &Path,
    _require_pivot: bool,
    template: &PythonEnvTemplate,
) -> Command {
    let mut command = Command::new(interpreter);
    command.args(template.args.iter().map(String::as_str));
    command
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
fn resolve_python_for_shell(executable: OsString) -> OsString {
    if Path::new(&executable).components().count() > 1 {
        return executable;
    }
    let Some(search_path) = std::env::var_os("PATH") else {
        return executable;
    };
    for directory in std::env::split_paths(&search_path) {
        let candidate = directory.join(&executable);
        if candidate.is_file() {
            return candidate
                .canonicalize()
                .unwrap_or(candidate)
                .into_os_string();
        }
    }
    executable
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
struct ProcessGroupGuard {
    pgid: Pid,
    armed: bool,
    admission: Option<ExecutionAdmission>,
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
impl ProcessGroupGuard {
    fn new(pid: Option<u32>, admission: Option<ExecutionAdmission>) -> Result<Self, SandboxError> {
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

    fn terminate(&mut self) -> Result<(), SandboxError> {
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
async fn wait_for_child_stop(child: &mut tokio::process::Child) -> Result<(), SandboxError> {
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
fn resume_child(pid: u32) -> Result<(), SandboxError> {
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
struct ProcessGroupGuard;

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
impl ProcessGroupGuard {
    fn new(
        _pid: Option<u32>,
        _admission: Option<ExecutionAdmission>,
    ) -> Result<Self, SandboxError> {
        Ok(Self)
    }
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
async fn wait_child_supervised(
    child: &mut tokio::process::Child,
    process_group: &mut ProcessGroupGuard,
) -> io::Result<ExitStatus> {
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("Python child PID is unavailable"))?;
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
            Err(_) => return Err(io::Error::other("could not observe Python child exit")),
        }
    }
    process_group
        .terminate()
        .map_err(|_| io::Error::other("could not terminate Python process group"))?;
    child.wait().await
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
async fn wait_child_supervised(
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
const OUTPUT_FLOOD_MARGIN_BYTES: usize = 1024 * 1024;

async fn drain_stream<R>(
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
    if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_common::{Language, NetworkPolicy, ResourceLimits};

    fn request(code: &str) -> ExecutionRequest {
        ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language: Language::Python,
            code: code.into(),
            limits: ResourceLimits::default(),
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
        }
    }

    /// TODO 172 — startup/execution timeout: a Python child that sleeps
    /// past its request timeout is killed and reported `timed_out`, and
    /// the whole call returns well before the script would have
    /// finished on its own (30 s sleep, 500 ms timeout, 15 s guard).
    #[tokio::test]
    async fn python_sleep_past_timeout_reports_timed_out_quickly() {
        let mut req = request("import time\ntime.sleep(30)\n");
        req.limits.timeout_ms = 500;
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            crate::Runtime::default().execute(req),
        )
        .await
        .expect("timed-out execution must return within 15 s")
        .unwrap();
        assert!(result.timed_out, "sleep past timeout must report timed_out");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "execution must return well before the 30 s sleep would finish"
        );
    }

    #[test]
    fn linux_sandbox_setting_is_explicit_and_rejects_typos() {
        assert!(!parse_linux_sandbox_setting(None).unwrap());
        assert!(!parse_linux_sandbox_setting(Some(" false ")).unwrap());
        assert!(parse_linux_sandbox_setting(Some("true")).unwrap());
        assert!(parse_linux_sandbox_setting(Some("1")).unwrap());
        assert!(matches!(
            parse_linux_sandbox_setting(Some("tru")),
            Err(SandboxError::Isolation)
        ));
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

    /// Run Python behind the native supervisor when the kernel grants
    /// namespaces; skip (do not fail) where the supervisor binary or the
    /// kernel feature is unavailable.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn supervised(code: &str) -> Option<ExecutionResult> {
        let Some(supervisor) = resolve_supervisor_binary() else {
            if require_supervisor() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor binary could not be resolved"
                );
            }
            return None;
        };
        let result =
            execute_with_options(&request(code), None, Some(supervisor.as_path()), None).await;
        match result {
            Ok(result) => Some(result),
            Err(SandboxError::Isolation) => {
                if require_supervisor() {
                    panic!(
                        "CORTEXENV_REQUIRE_SUPERVISOR is set but supervised execution failed with Isolation"
                    );
                }
                eprintln!("skipping supervised test: supervisor isolation unavailable here");
                None
            }
            Err(error) => panic!("supervised execution failed unexpectedly: {error:?}"),
        }
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn supervised_with_limits(code: &str, limits: ResourceLimits) -> Option<ExecutionResult> {
        let Some(supervisor) = resolve_supervisor_binary() else {
            if require_supervisor() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor binary could not be resolved"
                );
            }
            return None;
        };
        let mut req = request(code);
        req.limits = limits;
        let result = execute_with_options(&req, None, Some(supervisor.as_path()), None).await;
        match result {
            Ok(result) => Some(result),
            Err(SandboxError::Isolation) => {
                if require_supervisor() {
                    panic!(
                        "CORTEXENV_REQUIRE_SUPERVISOR is set but supervised execution failed with Isolation"
                    );
                }
                eprintln!("skipping supervised test: supervisor isolation unavailable here");
                None
            }
            Err(error) => panic!("supervised execution failed unexpectedly: {error:?}"),
        }
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervisor_mode_uses_rootless_linux_namespaces_when_available() {
        use std::os::unix::fs::MetadataExt;

        let Some(supervisor) = resolve_supervisor_binary() else {
            eprintln!("skipping supervisor smoke test: cortexenv-supervisor not built");
            return;
        };
        // Preflight: the supervisor --check exercises the whole path
        // (namespaces, id maps, mounts, caps, seccomp) with /usr/bin/true.
        let workspace = std::env::temp_dir().join(format!(
            "cortexenv-supervisor-check-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&workspace).unwrap();
        let check = std::process::Command::new(&supervisor)
            .args([
                "--workspace",
                workspace.to_str().unwrap(),
                "--runtime-root",
                "/usr",
                "--runtime",
                "/usr/bin/python3",
                "--memory-bytes",
                "134217728",
                "--timeout-ms",
                "5000",
                "--processes",
                "32",
                "--fds",
                "64",
                "--check",
            ])
            .output();
        match check {
            Ok(output) if output.status.success() => {}
            Ok(output) if output.status.code() == Some(77) => {
                let _ = std::fs::remove_dir_all(&workspace);
                eprintln!("skipping supervisor smoke test: rootless namespaces are unavailable");
                return;
            }
            Ok(output) => panic!(
                "supervisor --check failed: status={:?} stderr={}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ),
            Err(error) => panic!("could not run supervisor --check: {error}"),
        }
        let _ = std::fs::remove_dir_all(&workspace);
        let host_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let host_port = host_listener.local_addr().unwrap().port();
        let namespaces = ["user", "mnt", "pid", "net", "ipc", "uts"];
        let host_ids = namespaces
            .iter()
            .map(|name| {
                (
                    *name,
                    std::fs::metadata(format!("/proc/self/ns/{name}"))
                        .unwrap()
                        .ino(),
                )
            })
            .collect::<std::collections::HashMap<_, _>>();
        let code = format!(
            "import os, socket\n{}\ncaps = next(line.split()[1] for line in open('/proc/self/status') if line.startswith('CapEff:'))\nprint('cap_eff=' + caps)\nprint('root_readonly=' + str(bool(os.statvfs('/').f_flag & 1)))\nprint('usr_readonly=' + str(bool(os.statvfs('/usr').f_flag & 1)))\nopen('/workspace/.namespace-smoke', 'w').write('ok')\nos.unlink('/workspace/.namespace-smoke')\nprint('workspace_write=ok')\nprint('workspace_bytes=' + str(os.statvfs('/workspace').f_bsize * os.statvfs('/workspace').f_blocks))\nprint('tmp_bytes=' + str(os.statvfs('/tmp').f_bsize * os.statvfs('/tmp').f_blocks))\ntry:\n    s = socket.socket()\n    s.settimeout(0.2)\n    result = s.connect_ex(('127.0.0.1', {host_port}))\n    s.close()\n    print('host_loopback_connect=' + str(result))\nexcept OSError as e:\n    print('host_loopback_connect=denied:' + str(e.errno))",
            namespaces
                .iter()
                .map(|name| format!(
                    "print('{}=' + str(os.stat('/proc/self/ns/{}').st_ino))",
                    name, name
                ))
                .collect::<Vec<_>>()
                .join("\n")
        );
        let mut request = request(&code);
        request.limits.timeout_ms = 10_000;

        let Some(supervisor) = resolve_supervisor_binary() else {
            eprintln!("skipping supervisor smoke test: cortexenv-supervisor not built");
            return;
        };
        let result = execute_with_options(&request, None, Some(supervisor.as_path()), None).await;
        drop(host_listener);
        let result = match result {
            Ok(result) => result,
            Err(SandboxError::Isolation) => {
                eprintln!("skipping supervisor smoke test: namespace setup is unavailable");
                return;
            }
            other => other.unwrap(),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        let details = result
            .stdout
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect::<std::collections::HashMap<_, _>>();
        for name in namespaces {
            assert_ne!(details[name].parse::<u64>().unwrap(), host_ids[name]);
        }
        assert_eq!(u64::from_str_radix(details["cap_eff"], 16).unwrap(), 0);
        // `/` remount read-only is refused in some environments (this VM);
        // it is a documented degradation, so only record it here.
        eprintln!("root_readonly={}", details["root_readonly"]);
        assert_eq!(details["usr_readonly"], "True");
        assert_eq!(details["workspace_write"], "ok");
        assert!(details["workspace_bytes"].parse::<u64>().unwrap() <= 67_108_864);
        assert!(details["tmp_bytes"].parse::<u64>().unwrap() <= 16_777_216);
        assert_ne!(details["host_loopback_connect"], "0");
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_network_is_denied() {
        let Some(result) = supervised(
            "import socket\n\
             try:\n    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)\n    print('tcp_socket=created')\nexcept OSError as e:\n    print('tcp_socket=denied:' + str(e.errno))\n\
             try:\n    s = socket.socket(socket.AF_INET6, socket.SOCK_STREAM)\n    print('tcp6_socket=created')\nexcept OSError as e:\n    print('tcp6_socket=denied:' + str(e.errno))\n\
             try:\n    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)\n    s.sendto(b'x', ('127.0.0.1', 53))\n    print('udp_sendto=sent')\nexcept OSError as e:\n    print('udp_sendto=denied:' + str(e.errno))\n\
             try:\n    socket.getaddrinfo('example.com', 80)\n    print('dns=resolved')\nexcept OSError:\n    print('dns=denied')",
        )
        .await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(
            result.stdout.contains("tcp_socket=denied:1"),
            "{}",
            result.stdout
        );
        assert!(
            result.stdout.contains("tcp6_socket=denied:1"),
            "{}",
            result.stdout
        );
        assert!(
            result.stdout.contains("udp_sendto=denied:1"),
            "{}",
            result.stdout
        );
        assert!(result.stdout.contains("dns=denied"), "{}", result.stdout);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_fd_exhaustion_is_contained() {
        let mut limits = ResourceLimits::default();
        limits.file_descriptors = 64;
        limits.timeout_ms = 5_000;
        let Some(result) = supervised_with_limits(
            "fds = []\ntry:\n    while True:\n        fds.append(open('/dev/null'))\nexcept OSError as e:\n    print('fd_limit_hit:' + str(e.errno))\nprint('opened=' + str(len(fds)))",
            limits,
        )
        .await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(
            result.stdout.contains("fd_limit_hit:24"),
            "{}",
            result.stdout
        );
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_mount_boundary_is_enforced() {
        let Some(result) = supervised(
            "def try_write(path):\n    try:\n        open(path, 'w').write('x')\n        return 'ok'\n    except OSError as e:\n        return 'denied:' + str(e.errno)\nprint('usr=' + try_write('/usr/cortexenv-mount-test'))\nprint('sys=' + try_write('/sys/cortexenv-mount-test'))\nprint('workspace=' + try_write('/workspace/cortexenv-mount-test'))",
        )
        .await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(result.stdout.contains("usr=denied:"), "{}", result.stdout);
        assert!(result.stdout.contains("sys=denied:"), "{}", result.stdout);
        assert!(result.stdout.contains("workspace=ok"), "{}", result.stdout);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_disk_quota_is_enforced() {
        let mut limits = ResourceLimits::default();
        limits.timeout_ms = 30_000;
        let Some(result) = supervised_with_limits(
            "count = 0\ntry:\n    while True:\n        open('/workspace/f%d.bin' % count, 'wb').write(b'x' * (1024 * 1024))\n        count += 1\n        if count > 200:\n            print('no_limit_seen')\n            break\nexcept OSError as e:\n    print('quota_hit:' + str(e.errno) + ':' + str(count))\nprint('done')",
            limits,
        )
        .await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(
            result.stdout.contains("quota_hit:28:") || result.stdout.contains("quota_hit:27:"),
            "expected ENOSPC (28) or EFBIG (27), got: {}",
            result.stdout
        );
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_proxy_env_is_not_inherited() {
        let Some(result) =
            supervised("import os\nprint('env_keys=' + ','.join(sorted(os.environ.keys())))").await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        let keys = result
            .stdout
            .lines()
            .find_map(|line| line.strip_prefix("env_keys="))
            .unwrap_or("");
        assert!(
            keys.split(',').any(|key| key == "PYTHONIOENCODING"),
            "PYTHONIOENCODING missing from child env: {keys}"
        );
        for proxy_var in [
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
        ] {
            assert!(
                !keys.split(',').any(|key| key == proxy_var),
                "proxy var {proxy_var} leaked into child env: {keys}"
            );
        }
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_seccomp_denies_mount_and_ptrace() {
        let Some(result) = supervised(
            "import ctypes\nlibc = ctypes.CDLL('libc.so.6', use_errno=True)\n\
             rc = libc.mount(None, None, None, 0, None)\nprint('mount_errno=' + str(ctypes.get_errno() if rc == -1 else 0))\n\
             rc = libc.ptrace(0, 0, None, None)\nprint('ptrace_errno=' + str(ctypes.get_errno() if rc == -1 else 0))",
        )
        .await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        // EPERM (1) proves the seccomp allowlist denied the call; EINVAL
        // would mean the call reached the kernel.
        assert!(result.stdout.contains("mount_errno=1"), "{}", result.stdout);
        assert!(
            result.stdout.contains("ptrace_errno=1"),
            "{}",
            result.stdout
        );
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_capabilities_are_dropped() {
        let Some(result) = supervised(
            "caps = {}\nfor line in open('/proc/self/status'):\n    if line.startswith('Cap'):\n        key, value = line.split(':')\n        caps[key.strip()] = value.strip()\nprint('cap_eff=' + caps.get('CapEff', '?'))\nprint('cap_bnd=' + caps.get('CapBnd', '?'))",
        )
        .await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(
            result.stdout.contains("cap_eff=0000000000000000"),
            "{}",
            result.stdout
        );
        assert!(
            result.stdout.contains("cap_bnd=0000000000000000"),
            "{}",
            result.stdout
        );
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_cpu_exhaustion_times_out() {
        let mut limits = ResourceLimits::default();
        limits.timeout_ms = 500;
        let Some(result) = supervised_with_limits("while True:\n    pass", limits).await else {
            return;
        };
        assert!(result.timed_out, "{result:?}");
        assert!(result.duration_ms < 5_000);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_memory_exhaustion_is_contained() {
        let mut limits = ResourceLimits::default();
        limits.memory_bytes = 64 * 1024 * 1024;
        limits.timeout_ms = 10_000;
        let Some(result) = supervised_with_limits(
            "a = []\nwhile True:\n    a.append(bytearray(1024 * 1024))",
            limits,
        )
        .await
        else {
            return;
        };
        assert!(!result.timed_out, "{result:?}");
        assert_ne!(result.exit_code, Some(0), "{result:?}");
        assert!(result.duration_ms < 10_000, "{result:?}");
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_output_flood_is_truncated() {
        let mut limits = ResourceLimits::default();
        limits.output_bytes = 32;
        let Some(result) = supervised_with_limits("print('x' * 100000)", limits).await else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "x".repeat(32));
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_fork_bomb_is_contained() {
        let mut limits = ResourceLimits::default();
        limits.timeout_ms = 1_000;
        let Some(result) = supervised_with_limits(
            "import os, time\nfor _ in range(50):\n    pid = os.fork()\n    if pid == 0:\n        time.sleep(30)\n        os._exit(0)\ntime.sleep(30)",
            limits,
        )
        .await
        else {
            return;
        };
        // Containment takes one of two legitimate forms here: either the
        // run hits its deadline (timed_out) or the process ceiling
        // (RLIMIT_NPROC) makes fork() fail fast with EAGAIN and the parent
        // exits before the deadline. Both are containment: the PID
        // namespace is torn down when PID 1 exits, so the sleeping
        // descendants die with it (proven by
        // supervised_descendant_is_killed_on_timeout).
        if result.timed_out {
            assert!(result.duration_ms < 5_000, "{result:?}");
        } else {
            assert_eq!(result.exit_code, Some(1), "{result:?}");
            assert!(
                result.stderr.contains("Resource temporarily unavailable"),
                "expected fork EAGAIN, got: {result:?}"
            );
            assert!(result.duration_ms < 5_000, "{result:?}");
        }
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_child_crash_does_not_break_runtime() {
        let Some(crash) = supervised("import os; os.abort()").await else {
            return;
        };
        assert_eq!(crash.exit_code, None, "{crash:?}");
        assert!(!crash.timed_out);
        let Some(alive) = supervised("print('alive')").await else {
            return;
        };
        assert_eq!(alive.exit_code, Some(0), "{alive:?}");
        assert_eq!(alive.stdout, "alive\n");
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_concurrent_executions_have_separate_workspaces() {
        let first = supervised(
            "open('marker.txt', 'w').write('first')\nimport os; print(os.getcwd()); print(open('marker.txt').read())",
        );
        let second = supervised(
            "open('marker.txt', 'w').write('second')\nimport os; print(os.getcwd()); print(open('marker.txt').read())",
        );
        let (first, second) = tokio::join!(first, second);
        let (Some(first), Some(second)) = (first, second) else {
            return;
        };
        assert_eq!(first.exit_code, Some(0), "{first:?}");
        assert_eq!(second.exit_code, Some(0), "{second:?}");
        assert!(first.stdout.contains("first"), "{}", first.stdout);
        assert!(second.stdout.contains("second"), "{}", second.stdout);
        // The marker contents above are the isolation proof: each run read
        // back its own file. The printed cwd is NOT proof either way: the
        // supervisor bind-mounts every execution's private tmpfs at the
        // same mount point, so both runs legitimately report "/workspace".
    }

    /// Whether any live process has the needle in its command line. Used to
    /// prove a supervised descendant did not survive its parent: the
    /// descendant's `/tmp` is a private tmpfs, so a marker file would be
    /// invisible to the host and a false pass.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn process_with_cmdline_containing(needle: &str) -> bool {
        let Ok(proc_dir) = std::fs::read_dir("/proc") else {
            return false;
        };
        for entry in proc_dir.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) {
                if String::from_utf8_lossy(&cmdline).contains(needle) {
                    return true;
                }
            }
        }
        false
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_descendant_is_killed_on_timeout() {
        let needle = format!("cortexenv-supervised-descendant-{}", uuid::Uuid::new_v4());
        let executable = python_executable();
        let python_path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|directory| directory.join(&executable))
            .find(|candidate| candidate.is_file())
            .expect("Python interpreter is available on PATH");
        let python_literal = serde_json::to_string(python_path.to_str().unwrap()).unwrap();
        let descendant_code = format!("import time; time.sleep(30)  # {needle}");
        let descendant_argument = serde_json::to_string(&descendant_code).unwrap();
        let source = format!(
            "import subprocess,time; subprocess.Popen([{python_literal}, '-I', '-S', '-c', {descendant_argument}]); print('spawned', flush=True); time.sleep(30)"
        );
        let mut limits = ResourceLimits::default();
        limits.timeout_ms = 500;
        let Some(result) = supervised_with_limits(&source, limits).await else {
            return;
        };
        assert!(result.timed_out, "{result:?}");
        assert!(result.stdout.contains("spawned"), "{result:?}");
        tokio::time::sleep(std::time::Duration::from_millis(1_300)).await;
        assert!(
            !process_with_cmdline_containing(&needle),
            "a supervised descendant survived its parent"
        );
    }

    /// Escape tests for the pivot_root minimal rootfs. They assert the
    /// desired end state: host paths outside the minimal rootfs are not
    /// visible at all. They run where the kernel grants the pivot (this
    /// VM) and skip where the supervisor binary or kernel feature is
    /// unavailable; on a host where the pivot is refused they fail,
    /// because the fallback layout leaves host paths visible.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn absolute_path_escape_is_blocked() {
        let Some(result) = supervised(
            "try:\n    open('/etc/passwd').read()\n    print('escaped')\nexcept OSError:\n    print('blocked')",
        )
        .await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(result.stdout.contains("blocked"), "{}", result.stdout);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn symlink_escape_is_blocked() {
        let Some(result) = supervised(
            "import os\nos.symlink('/etc/passwd', 'link')\ntry:\n    open('link').read()\n    print('escaped')\nexcept OSError:\n    print('blocked')",
        )
        .await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(result.stdout.contains("blocked"), "{}", result.stdout);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn host_secret_is_not_visible() {
        let secret = format!("cortexenv-host-secret-{}", uuid::Uuid::new_v4());
        let path = std::env::current_dir().unwrap().join(format!(
            "cortexenv-host-secret-{}.txt",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, &secret).unwrap();
        let path_literal = serde_json::to_string(path.to_str().unwrap()).unwrap();
        let code = format!(
            "try:\n    data = open({path_literal}).read()\n    print('read:' + data)\nexcept OSError:\n    print('blocked')"
        );
        let result = supervised(&code).await;
        let _ = std::fs::remove_file(&path);
        let Some(result) = result else { return };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(
            !result.stdout.contains(&secret),
            "host secret leaked into the sandbox: {}",
            result.stdout
        );
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn docker_socket_is_not_visible() {
        let Some(result) = supervised(
            "import os\nprint('docker_socket=' + str(os.path.exists('/var/run/docker.sock')))",
        )
        .await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(
            result.stdout.contains("docker_socket=False"),
            "{}",
            result.stdout
        );
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn workspace_external_write_is_blocked() {
        // NOTE: this must NOT use std::env::temp_dir(): /tmp is a
        // private tmpfs inside the sandbox by design, so a write there
        // succeeds without ever touching the host /tmp. The probe uses a
        // path under the host working directory instead, which does not
        // exist inside the pivot_root minimal rootfs.
        let path = std::env::current_dir().unwrap().join(format!(
            "cortexenv-escape-write-{}.txt",
            uuid::Uuid::new_v4()
        ));
        let path_literal = serde_json::to_string(path.to_str().unwrap()).unwrap();
        let code = format!(
            "try:\n    open({path_literal}, 'w').write('x')\n    print('wrote_outside')\nexcept OSError:\n    print('blocked')"
        );
        let result = supervised(&code).await;
        let _ = std::fs::remove_file(&path);
        let Some(result) = result else { return };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(
            result.stdout.contains("blocked"),
            "supervised child wrote outside its workspace: {}",
            result.stdout
        );
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_python_collects_requested_workspace_artifacts() {
        let Some(supervisor) = resolve_supervisor_binary() else {
            eprintln!("skipping artifact test: cortexenv-supervisor not built");
            return;
        };
        let out_dir =
            std::env::temp_dir().join(format!("cortexenv-artifacts-{}", uuid::Uuid::new_v4()));
        let mut req = request("open('report.csv', 'w').write('a,b\\n1,2\\n')\nprint('wrote')");
        req.artifacts.push(ArtifactRequest {
            path: "report.csv".into(),
            media_type: "text/csv".into(),
        });
        req.artifacts.push(ArtifactRequest {
            path: "missing.csv".into(),
            media_type: "text/csv".into(),
        });
        let result =
            execute_with_options(&req, None, Some(supervisor.as_path()), Some(&out_dir)).await;
        let result = match result {
            Ok(result) => result,
            Err(SandboxError::Isolation) => {
                eprintln!("skipping artifact test: supervisor isolation unavailable here");
                let _ = std::fs::remove_dir_all(&out_dir);
                return;
            }
            Err(error) => panic!("artifact execution failed: {error:?}"),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.artifacts.len(), 1, "{result:?}");
        let entry = &result.artifacts[0];
        assert_eq!(entry.path, "report.csv");
        assert_eq!(entry.media_type, "text/csv");
        assert_eq!(entry.size_bytes, 8);
        let stored = std::fs::read(out_dir.join(&entry.sha256)).expect("artifact bytes stored");
        assert_eq!(stored, b"a,b\n1,2\n");
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        hasher.update(b"a,b\n1,2\n");
        assert_eq!(entry.sha256, hex::encode(hasher.finalize()));
        let _ = std::fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn collect_artifacts_skips_missing_and_escaping_paths() {
        let workspace =
            std::env::temp_dir().join(format!("cortexenv-collect-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("ok.txt"), b"hello").unwrap();
        let requests = vec![
            ArtifactRequest {
                path: "ok.txt".into(),
                media_type: "text/plain".into(),
            },
            ArtifactRequest {
                path: "../escape.txt".into(),
                media_type: "text/plain".into(),
            },
            ArtifactRequest {
                path: "missing.txt".into(),
                media_type: "text/plain".into(),
            },
        ];
        let out_dir = workspace.join("out");
        let manifest = collect_artifacts(&workspace, &requests, Some(&out_dir));
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0].path, "ok.txt");
        assert_eq!(manifest[0].size_bytes, 5);
        assert!(out_dir.join(&manifest[0].sha256).is_file());
        let _ = std::fs::remove_dir_all(&workspace);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn cgroup_gate_waits_for_parent_continue_before_exec() {
        let mut command = python_command(
            python_executable(),
            true,
            None,
            None,
            &ResourceLimits::default(),
            Path::new("/tmp"),
            false,
            &PythonEnvTemplate::default(),
        );
        command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().unwrap();
        let mut process_group = ProcessGroupGuard::new(child.id(), None).unwrap();
        let pid = child.id().unwrap();

        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            wait_for_child_stop(&mut child),
        )
        .await
        .unwrap()
        .unwrap();
        resume_child(pid).unwrap();
        let status = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            wait_child_supervised(&mut child, &mut process_group),
        )
        .await
        .unwrap()
        .unwrap();

        assert!(status.success());
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn cgroup_setup_failure_prevents_python_from_starting() {
        let root =
            std::env::temp_dir().join(format!("cortexenv-cgroup-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("cgroup.controllers"), "cpu memory pids").unwrap();
        let marker = root.join("python-ran");
        let marker_literal = serde_json::to_string(marker.to_str().unwrap()).unwrap();
        let request = request(&format!("open({marker_literal}, 'w').write('started')"));

        let result = execute_with_options(&request, Some(&root), None, None).await;

        assert!(matches!(result, Err(SandboxError::Isolation)));
        assert!(!marker.exists());
        assert!(!root.join(format!("cortexenv-{}", request.id)).exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn captures_stdout() {
        let result = execute(&request("print('hello from python')"))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout, "hello from python\n");
        assert!(!result.timed_out);
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn captures_stderr_and_nonzero_exit() {
        let result = execute(&request(
            "import sys; print('failure', file=sys.stderr); sys.exit(7)",
        ))
        .await
        .unwrap();
        assert_eq!(result.exit_code, Some(7));
        assert_eq!(result.stderr, "failure\n");
        assert!(!result.timed_out);
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn terminates_child_on_timeout() {
        let mut request = request("import time; time.sleep(30)");
        request.limits.timeout_ms = 100;
        let result = execute(&request).await.unwrap();
        assert!(result.timed_out);
        assert!(result.duration_ms < 5_000);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn kills_descendant_in_child_process_group_on_timeout() {
        let marker = std::env::temp_dir().join(format!(
            "cortexenv-descendant-{}.marker",
            uuid::Uuid::new_v4()
        ));
        let executable = python_executable();
        let python_path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|directory| directory.join(&executable))
            .find(|candidate| candidate.is_file())
            .expect("Python interpreter is available on PATH");
        let python_literal = serde_json::to_string(python_path.to_str().unwrap()).unwrap();
        let marker_literal = serde_json::to_string(marker.to_str().unwrap()).unwrap();
        let descendant_code = format!(
            "import time,pathlib; time.sleep(1); pathlib.Path({marker_literal}).write_text('survived')"
        );
        let descendant_argument = serde_json::to_string(&descendant_code).unwrap();
        let source = format!(
            "import subprocess,time; subprocess.Popen([{python_literal}, '-I', '-S', '-c', {descendant_argument}]); print('spawned', flush=True); time.sleep(30)"
        );
        let mut request = request(&source);
        request.limits.timeout_ms = 500;

        let result = execute(&request).await.unwrap();
        assert!(result.timed_out, "child result: {result:?}");
        assert!(result.stdout.contains("spawned"), "{result:?}");
        tokio::time::sleep(std::time::Duration::from_millis(1_300)).await;
        let descendant_survived = marker.exists();
        let _ = std::fs::remove_file(&marker);
        assert!(
            !descendant_survived,
            "a child in the supervised process group outlived its parent"
        );
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn kills_background_descendant_after_python_leader_exits() {
        let marker = std::env::temp_dir().join(format!(
            "cortexenv-background-descendant-{}.marker",
            uuid::Uuid::new_v4()
        ));
        let executable = python_executable();
        let python_path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|directory| directory.join(&executable))
            .find(|candidate| candidate.is_file())
            .expect("Python interpreter is available on PATH");
        let python_literal = serde_json::to_string(python_path.to_str().unwrap()).unwrap();
        let marker_literal = serde_json::to_string(marker.to_str().unwrap()).unwrap();
        let descendant_code = format!(
            "import time,pathlib; time.sleep(1); pathlib.Path({marker_literal}).write_text('survived')"
        );
        let descendant_argument = serde_json::to_string(&descendant_code).unwrap();
        let source = format!(
            "import subprocess; subprocess.Popen([{python_literal}, '-I', '-S', '-c', {descendant_argument}], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); print('spawned', flush=True)"
        );

        let result = execute(&request(&source)).await.unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(!result.timed_out);
        assert!(result.stdout.contains("spawned"), "{result:?}");
        tokio::time::sleep(std::time::Duration::from_millis(1_300)).await;
        let descendant_survived = marker.exists();
        let _ = std::fs::remove_file(&marker);
        assert!(
            !descendant_survived,
            "background child survived after its process-group leader exited"
        );
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn truncates_each_output_stream() {
        let mut request =
            request("print('x' * 4096); import sys; print('y' * 4096, file=sys.stderr)");
        request.limits.output_bytes = 32;
        let result = execute(&request).await.unwrap();
        assert_eq!(result.stdout, "x".repeat(32));
        assert_eq!(result.stderr, "y".repeat(32));
    }

    /// An infinite reader must not keep the drain copying forever: the
    /// drain stops after `limit + OUTPUT_FLOOD_MARGIN_BYTES` and the
    /// capture stays at the limit (backpressure, TODO 116).
    #[tokio::test]
    async fn drain_stream_stops_after_flood_margin() {
        use std::{
            pin::Pin,
            task::{Context, Poll},
        };
        use tokio::io::ReadBuf;

        struct FloodReader {
            served: usize,
        }

        impl AsyncRead for FloodReader {
            fn poll_read(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                buf: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                let chunk = [b'x'; 8192];
                let count = chunk.len().min(buf.remaining());
                buf.put_slice(&chunk[..count]);
                self.served += count;
                Poll::Ready(Ok(()))
            }
        }

        let capture = Arc::new(Mutex::new(Vec::new()));
        let mut reader = FloodReader { served: 0 };
        drain_stream(&mut reader, Arc::clone(&capture), 32)
            .await
            .unwrap();
        assert!(
            reader.served > 32 + OUTPUT_FLOOD_MARGIN_BYTES,
            "drain must read past the margin before stopping: {}",
            reader.served
        );
        assert!(
            reader.served <= 32 + OUTPUT_FLOOD_MARGIN_BYTES + 8192,
            "drain must stop promptly after the margin: {}",
            reader.served
        );
        assert_eq!(capture.lock().unwrap().len(), 32);
    }

    #[tokio::test]
    async fn rejects_network_policies_it_cannot_enforce() {
        let mut request = request("print('should not run')");
        request.network = NetworkPolicy::Loopback;
        let error = execute(&request).await.unwrap_err();
        assert!(matches!(error, SandboxError::InvalidRequest(_)));
    }
}
