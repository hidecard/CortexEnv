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

/// The shell binary: `CORTEXENV_SHELL` when set, else `bash`.
fn shell_executable() -> OsString {
    if let Some(executable) = std::env::var_os("CORTEXENV_SHELL") {
        if !executable.is_empty() {
            return executable;
        }
    }
    OsString::from("bash")
}

/// Flags for the interpreter: bash gets `--noprofile --norc -s`
/// (no startup files are sourced); any other shell gets plain `-s`,
/// because `--noprofile`/`--norc` are bash-only and e.g. dash rejects
/// them with "Illegal option".
fn shell_args(interpreter: &OsStr) -> Vec<&'static str> {
    let name = Path::new(interpreter)
        .file_name()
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
        }
    }

    #[tokio::test]
    async fn shell_echo_variables_and_exit_code() {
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
        let result = crate::Runtime::default()
            .execute(request("echo hello | tr a-z A-Z\necho $(echo nested)\n"))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "HELLO\nnested\n");
    }

    #[tokio::test]
    async fn shell_nonzero_exit_keeps_its_code_and_stderr() {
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
        let saved = std::env::var_os("CORTEXENV_SHELL");
        std::env::set_var("CORTEXENV_SHELL", "/bin/sh");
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
