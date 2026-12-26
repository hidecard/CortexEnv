//! Shell child-process adapter (Phase 20, deferred backlog Shell/Bash).
//!
//! Runs POSIX shell source in a child `bash --noprofile --norc -s`
//! reading the script from stdin, behind the native child supervisor
//! in `restricted` mode (Shell seccomp allowlist) or directly in
//! `trusted` mode. `--noprofile --norc` means no startup files are
//! sourced: a workspace that contained a `.bashrc` could not hook the
//! shell. The child environment is cleared except for a minimal
//! `PATH=/usr/bin:/bin`, so external commands resolve only from the
//! read-only system directories. Network is deny-only; the seccomp
//! profile denies socket syscalls, so `curl`/`nc` and bash's
//! `/dev/tcp` fail inside the guest. Job control is off (stdin is a
//! pipe, not a terminal) and `setsid`/`setpgid` stay denied by the
//! profile, so a script cannot escape its process group.
//!
//! On Windows the interpreter is resolved by `shell_executable()`,
//! which searches `PATH` and then the standard Git for Windows
//! locations (`C:\Program Files\Git\bin\bash.exe`,
//! `...\usr\bin\bash.exe`). The `bash.exe` in
//! `C:\Windows\System32` is the WSL launcher, not a POSIX shell —
//! WSL has no installed distribution on the CI runners, so that
//! candidate is skipped rather than spawned. If no usable shell is
//! found the bare name is passed through and the spawn reports the
//! existing `could not start Shell` error instead of running
//! something broken.
//! Do not use this adapter as protection against hostile code.

use crate::child::run_child_process;
use sandbox_common::{ExecutionRequest, ExecutionResult, NetworkPolicy, SandboxError};
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::process::Command;

/// Run shell source in a fresh working directory using a supervised child process.
pub(crate) async fn execute(request: &ExecutionRequest) -> Result<ExecutionResult, SandboxError> {
    execute_with_artifact_dir(request, None).await
}

/// Execute shell source, collecting requested workspace artifacts into
/// `artifact_dir` (same content-addressed rules as Python).
pub(crate) async fn execute_with_artifact_dir(
    request: &ExecutionRequest,
    artifact_dir: Option<&Path>,
) -> Result<ExecutionResult, SandboxError> {
    match &request.network {
        NetworkPolicy::Deny => {}
        _ => {
            return Err(SandboxError::InvalidRequest(
                "the Shell adapter only accepts network: deny until network isolation is available"
                    .into(),
            ));
        }
    }

    let cgroup_root = std::env::var_os("CORTEXENV_CGROUP_ROOT").map(PathBuf::from);
    let use_linux_namespaces = crate::child::configured_linux_sandbox()?;
    let supervisor = if use_linux_namespaces {
        Some(crate::child::resolve_supervisor_binary().ok_or(SandboxError::Isolation)?)
    } else {
        None
    };
    let interpreter = shell_executable();
    run_child_process(
        request,
        cgroup_root.as_deref(),
        supervisor.as_deref(),
        artifact_dir,
        "Shell",
        |paths, limits| {
            let mut command = shell_command(
                interpreter,
                paths.requires_attach,
                supervisor.as_deref(),
                paths.cgroup_procs.as_deref(),
                limits,
                &paths.workspace_path,
                paths.require_pivot,
            );
            command
                .current_dir(paths.workspace_path.clone())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .kill_on_drop(true);
            command
        },
    )
    .await
}

/// The shell binary: `CORTEXENV_SHELL` when set, else `bash`,
/// resolved to a concrete path by `resolve_shell_path`.
///
/// Resolution matters on Windows, where a bare `bash` would find
/// the WSL launcher (`C:\Windows\System32\bash.exe`) first on
/// `PATH` — WSL has no installed distribution on the CI runners,
/// so that only produces a confusing "no installed distributions"
/// failure. The resolved path is also what the Linux supervisor
/// path wants: an absolute interpreter path.
fn shell_executable() -> OsString {
    if let Some(executable) = std::env::var_os("CORTEXENV_SHELL") {
        if !executable.is_empty() {
            return resolve_shell_path(&executable);
        }
    }
    resolve_shell_path(OsStr::new("bash"))
}

/// Resolve a shell name to a concrete binary path.
///
/// A name that already carries a path separator is returned
/// unchanged (the spawn reports the existing missing-binary error
/// if it does not exist). A bare name is searched on the parent
/// `PATH` — skipping the WSL launcher on Windows — then, on
/// Windows only, in the standard Git for Windows locations. When
/// nothing is found the bare name is returned unchanged, so the
/// spawn still reports the clear `could not start Shell` error
/// instead of silently running something broken.
fn resolve_shell_path(name: &OsStr) -> OsString {
    let path = Path::new(name);
    if path.components().count() > 1 {
        return name.to_os_string();
    }
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&search_path).collect();
    if let Some(found) = find_shell_in_dirs(name, &dirs, &windows_system_dirs()) {
        return found.into_os_string();
    }
    #[cfg(windows)]
    {
        for candidate in git_bash_candidates() {
            if candidate.is_file() {
                return candidate.into_os_string();
            }
        }
    }
    name.to_os_string()
}

/// Search `dirs` for a file named `name` (plus `name.exe` on
/// Windows), skipping any directory listed in `skip_parents`.
/// Returns the first candidate that is a file. Pure over its
/// arguments, so the WSL-skip behaviour is unit-testable on any
/// platform.
fn find_shell_in_dirs(name: &OsStr, dirs: &[PathBuf], skip_parents: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        if skip_parents.iter().any(|skip| same_dir(dir, skip)) {
            continue;
        }
        let mut exe = name.to_os_string();
        exe.push(".exe");
        let candidates = [dir.join(name), dir.join(exe)];
        for candidate in candidates {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Directory equality: case-insensitive on Windows (where
/// `C:\Windows\System32` and `c:\windows\system32` are the same
/// directory), exact elsewhere.
fn same_dir(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.as_os_str().to_string_lossy().to_lowercase()
            == b.as_os_str().to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// The Windows system directories that hold the WSL launcher
/// (`bash.exe` in System32 is WSL, not a POSIX shell). Empty on
/// every other platform.
fn windows_system_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut dirs = Vec::new();
        if let Some(root) = std::env::var_os("SystemRoot") {
            let root = PathBuf::from(root);
            dirs.push(root.join("System32"));
            dirs.push(root.join("SysWOW64"));
        }
        dirs
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Git for Windows locations to try when `bash` is not on `PATH`:
/// the install root from `ProgramFiles` (plus a hard-coded
/// fallback when the variable is missing), `bash.exe` from
/// `git.exe`'s own directory when Git is on `PATH` (covers a
/// non-standard install), and the well-known `bin` / `usr\bin`
/// layouts under the install root.
#[cfg(windows)]
fn git_bash_candidates() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(search_path) = std::env::var_os("PATH") {
        let dirs: Vec<PathBuf> = std::env::split_paths(&search_path).collect();
        if let Some(git) = find_shell_in_dirs(OsStr::new("git"), &dirs, &[]) {
            if let Some(dir) = git.parent() {
                // `git.exe` lives in `<root>\cmd` or `<root>\bin`.
                candidates.push(dir.join("bash.exe"));
                if let Some(root) = dir.parent() {
                    candidates.push(root.join("bin").join("bash.exe"));
                    candidates.push(root.join("usr").join("bin").join("bash.exe"));
                }
            }
        }
    }
    let mut bases: Vec<PathBuf> = Vec::new();
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(value) = std::env::var_os(key) {
            bases.push(PathBuf::from(value));
        }
    }
    bases.push(PathBuf::from(r"C:\Program Files"));
    bases.push(PathBuf::from(r"C:\Program Files (x86)"));
    for base in bases {
        candidates.push(base.join("Git").join("bin").join("bash.exe"));
        candidates.push(base.join("Git").join("usr").join("bin").join("bash.exe"));
    }
    candidates
}

/// Flags for the interpreter: bash gets `--noprofile --norc -s`
/// (no startup files are sourced); any other shell gets plain `-s`,
/// because `--noprofile`/`--norc` are bash-only and e.g. dash rejects
/// them with "Illegal option". The stem is used so `bash.exe` on
/// Windows still gets the bash flags.
fn shell_args(interpreter: &OsStr) -> Vec<&'static str> {
    let name = Path::new(interpreter)
        .file_stem()
        .and_then(std::ffi::OsStr::to_str);
    match name {
        Some("bash") => vec!["--noprofile", "--norc", "-s"],
        _ => vec!["-s"],
    }
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
fn shell_command(
    interpreter: OsString,
    wait_for_cgroup: bool,
    supervisor: Option<&Path>,
    cgroup_procs: Option<&Path>,
    limits: &sandbox_common::ResourceLimits,
    workspace: &Path,
    require_pivot: bool,
) -> Command {
    let args = shell_args(&interpreter);
    if let Some(supervisor) = supervisor {
        // Native supervisor path: the helper forks the child into fresh
        // namespaces, attaches it to its cgroup, hardens it, and execs
        // bash with the Shell seccomp allowlist. The interpreter path
        // must be absolute: the child changes directory and runs with
        // a cleared environment.
        let mut command = Command::new(supervisor);
        command
            .arg("--workspace")
            .arg(workspace)
            .arg("--runtime-root")
            .arg("/usr")
            .arg("--runtime")
            .arg(resolve_shell_for_supervisor(interpreter))
            .arg("--seccomp-profile")
            .arg("shell")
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
        command.arg("--");
        command.args(&args);
        return command;
    }
    let launch_program = if wait_for_cgroup {
        resolve_shell_for_supervisor(interpreter.clone())
    } else {
        interpreter.clone()
    };
    let mut command = if wait_for_cgroup {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", "kill -STOP $$; exec \"$@\"", "cortexenv-shell"]);
        shell.arg(launch_program);
        shell
    } else {
        Command::new(launch_program)
    };
    command.args(&args);
    command
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
fn shell_command(
    interpreter: OsString,
    _wait_for_cgroup: bool,
    _supervisor: Option<&Path>,
    _cgroup_procs: Option<&Path>,
    _limits: &sandbox_common::ResourceLimits,
    _workspace: &Path,
    _require_pivot: bool,
) -> Command {
    let mut command = Command::new(interpreter.clone());
    command.args(shell_args(&interpreter));
    command
}

#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
fn resolve_shell_for_supervisor(executable: OsString) -> OsString {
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

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_common::{Language, ResourceLimits};

    fn request(code: &str) -> ExecutionRequest {
        ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language: Language::Shell,
            code: code.into(),
            limits: ResourceLimits::default(),
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
            profile: Default::default(),
        }
    }

    #[tokio::test]
    async fn shell_echo_variables_and_exit_code() {
        let _env_guard = crate::child::env_read_lock();
        let result = crate::Runtime::default()
            .execute(request("echo hello\nX=42\necho $X\nexit 0\n"))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "hello\n42\n");
        assert!(!result.timed_out);
    }

    #[tokio::test]
    async fn shell_pipelines_and_command_substitution() {
        let _env_guard = crate::child::env_read_lock();
        let result = crate::Runtime::default()
            .execute(request("echo hello | tr a-z A-Z\necho $(echo nested)\n"))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "HELLO\nnested\n");
    }

    #[tokio::test]
    async fn shell_nonzero_exit_keeps_its_code_and_stderr() {
        let _env_guard = crate::child::env_read_lock();
        let result = crate::Runtime::default()
            .execute(request("echo out\necho err >&2\nexit 3\n"))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(3), "{result:?}");
        assert_eq!(result.stdout, "out\n");
        assert_eq!(result.stderr, "err\n");
        assert!(!result.timed_out);
    }

    #[tokio::test]
    async fn shell_sleep_past_timeout_reports_timed_out_quickly() {
        let _env_guard = crate::child::env_read_lock();
        let mut req = request("sleep 30\n");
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

    #[tokio::test]
    async fn shell_writes_workspace_artifacts_on_clean_exit() {
        let _env_guard = crate::child::env_read_lock();
        use sandbox_common::contract::ArtifactRequest;
        let dir =
            std::env::temp_dir().join(format!("cortexenv-shell-artifact-{}", uuid::Uuid::new_v4()));
        let mut req = request("echo artifact-data > out.txt\n");
        req.artifacts = vec![ArtifactRequest {
            path: "out.txt".into(),
            media_type: "text/plain".into(),
        }];
        let result = execute_with_artifact_dir(&req, Some(&dir)).await.unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.artifacts.len(), 1, "{result:?}");
        assert_eq!(result.artifacts[0].path, "out.txt");
        assert_eq!(result.artifacts[0].size_bytes, 14);
        let stored = std::fs::read(dir.join(&result.artifacts[0].sha256)).unwrap();
        assert_eq!(stored, b"artifact-data\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn shell_executable_override_is_honoured() {
        let _env_guard = crate::child::env_write_lock();
        let saved = std::env::var_os("CORTEXENV_SHELL");
        // The override must name a shell that exists on this
        // platform: `/bin/sh` on POSIX, the resolved Git Bash on
        // Windows (where `/bin/sh` does not exist and a bare `bash`
        // would find the WSL launcher). A valid override also keeps
        // this test harmless to the tests running in parallel, which
        // read the same variable: they just run under a different
        // working shell for the duration.
        #[cfg(windows)]
        let override_shell = shell_executable();
        #[cfg(not(windows))]
        let override_shell = OsString::from("/bin/sh");
        std::env::set_var("CORTEXENV_SHELL", &override_shell);
        let result = crate::Runtime::default()
            .execute(request("echo via-sh\n"))
            .await
            .unwrap();
        match saved {
            Some(value) => std::env::set_var("CORTEXENV_SHELL", value),
            None => std::env::remove_var("CORTEXENV_SHELL"),
        }
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "via-sh\n");
    }

    /// Resolution finds a named binary on the search path.
    #[test]
    fn shell_resolution_finds_named_binary_on_path() {
        let dir =
            std::env::temp_dir().join(format!("cortexenv-shell-resolve-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bash = dir.join("bash");
        std::fs::write(&bash, b"#!/bin/sh\n").unwrap();
        let found = find_shell_in_dirs(OsStr::new("bash"), &[dir.clone()], &[]);
        assert_eq!(found, Some(bash));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Resolution returns nothing when the binary is nowhere on the
    /// search path (the caller then passes the bare name through and
    /// the spawn reports the missing-binary error).
    #[test]
    fn shell_resolution_returns_none_when_nothing_found() {
        let found = find_shell_in_dirs(
            OsStr::new("bash"),
            &[PathBuf::from("/definitely/not/here")],
            &[],
        );
        assert_eq!(found, None);
    }

    /// A `bash` under a skipped directory must not win over a real
    /// one later on the path. This mirrors the Windows WSL case:
    /// `bash.exe` in System32 is the WSL launcher, not a POSIX
    /// shell, and must be skipped in favour of Git Bash.
    #[test]
    fn shell_resolution_skips_listed_system_directories() {
        let base =
            std::env::temp_dir().join(format!("cortexenv-shell-skip-{}", uuid::Uuid::new_v4()));
        let system = base.join("System32");
        let real = base.join("gitbin");
        std::fs::create_dir_all(&system).unwrap();
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(system.join("bash"), b"x").unwrap();
        std::fs::write(real.join("bash"), b"x").unwrap();
        let found = find_shell_in_dirs(
            OsStr::new("bash"),
            &[system, real.clone()],
            &[base.join("System32")],
        );
        assert_eq!(found, Some(real.join("bash")));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// On Windows the resolved shell must never be the WSL launcher:
    /// it lives in System32 and has no distribution on the CI
    /// runners. Runs only where it matters (Windows); on other
    /// platforms the pure `find_shell_in_dirs` tests above cover
    /// the skip behaviour.
    #[cfg(windows)]
    #[test]
    fn shell_resolution_never_returns_the_wsl_launcher() {
        let resolved = shell_executable();
        let path = PathBuf::from(&resolved);
        assert!(
            path.is_file(),
            "no usable bash found on Windows: {resolved:?}"
        );
        let system_dirs = windows_system_dirs();
        assert!(
            !path.parent().map_or(false, |parent| system_dirs
                .iter()
                .any(|dir| same_dir(parent, dir))),
            "resolved shell must not be the WSL launcher in System32: {resolved:?}"
        );
    }

    /// Save the supervisor-related env vars so a dispatch test that
    /// sets them can restore (not remove) them afterwards: removing a
    /// var the operator (or the pilot gate) exported poisons every
    /// later test in this process, which shares one environment.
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

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn require_supervisor() -> bool {
        std::env::var_os("CORTEXENV_REQUIRE_SUPERVISOR").is_some()
    }

    /// Run shell behind the native supervisor when the kernel grants
    /// namespaces; skip (do not fail) where the supervisor binary or
    /// the kernel feature is unavailable.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn supervised(code: &str) -> Option<ExecutionResult> {
        let Some(supervisor) = crate::child::resolve_supervisor_binary() else {
            if require_supervisor() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor binary could not be resolved"
                );
            }
            return None;
        };
        let result = crate::child::run_child_process(
            &request(code),
            None,
            Some(supervisor.as_path()),
            None,
            "Shell",
            |paths, limits| {
                let mut command = shell_command(
                    shell_executable(),
                    paths.requires_attach,
                    Some(supervisor.as_path()),
                    paths.cgroup_procs.as_deref(),
                    limits,
                    &paths.workspace_path,
                    paths.require_pivot,
                );
                command
                    .current_dir(paths.workspace_path.clone())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .kill_on_drop(true);
                command
            },
        )
        .await;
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

    /// Shell runs behind the supervisor (echo + external commands +
    /// pipes must all work under the Shell seccomp allowlist).
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn shell_supervised_echo_pipeline_and_substitution() {
        let _env_guard = crate::child::env_read_lock();
        let Some(result) = supervised("echo hello | tr a-z A-Z\necho $(echo nested)\n").await
        else {
            return;
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "HELLO\nnested\n");
        assert!(!result.timed_out);
    }

    /// Network is denied under the supervisor: bash's /dev/tcp needs
    /// the socket syscall, which the Shell allowlist denies (EPERM).
    /// A failed redirect does not abort the script, so the test
    /// branches on it: without the filter this would print
    /// "connected".
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn shell_supervised_tcp_connect_is_denied() {
        let _env_guard = crate::child::env_read_lock();
        let Some(result) =
            supervised("exec 3<>/dev/tcp/127.0.0.1/9 && echo connected || echo blocked\n").await
        else {
            return;
        };
        assert_eq!(result.stdout, "blocked\n", "{result:?}");
        assert!(
            result.stderr.contains("Operation not permitted"),
            "the socket syscall must be denied by the seccomp filter: {result:?}"
        );
    }

    /// Shell runs in `restricted` mode once the supervisor is
    /// available (previously it was rejected there).
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn shell_executes_in_restricted_mode_behind_supervisor() {
        let _env_guard = crate::child::env_write_lock();
        let Some(supervisor) = crate::child::resolve_supervisor_binary() else {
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
        let result = crate::Runtime::default()
            .execute(request("echo restricted\n"))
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
            Err(error) => panic!("restricted Shell dispatch failed: {error:?}"),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "restricted\n");
        assert!(!result.timed_out);
    }
}
