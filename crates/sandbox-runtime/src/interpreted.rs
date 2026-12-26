//! R and Julia child-process adapters (Phase 25, deferred backlog
//! R/Julia).
//!
//! Both run guest source in a child interpreter reading the script
//! from stdin — `Rscript --vanilla -` and
//! `julia --startup-file=no --history-file=no -` — behind the native
//! child supervisor in `restricted` mode (R/Julia seccomp
//! allowlists) or directly in `trusted` mode. `--vanilla` /
//! `--startup-file=no` mean no user/site startup files are sourced,
//! so a workspace `.Rprofile` or `startup.jl` cannot hook the
//! interpreter. The child environment is cleared except for a
//! minimal `PATH=/usr/bin:/bin`, `HOME` pointed at the workspace,
//! and (Julia) a workspace-local depot so package/precompile state
//! never touches the host home. Network is deny-only; the seccomp
//! profiles deny socket syscalls.
//!
//! Unlike Python/Shell, the interpreter is not assumed to exist:
//! R and Julia are large optional installs. Resolution follows the
//! Shell pattern — `CORTEXENV_RSCRIPT` / `CORTEXENV_JULIA` override,
//! else a `PATH` search — and a missing interpreter is a clear
//! runtime error naming the install/override remedy, never a
//! silent fallback to another language. In `restricted` mode the
//! interpreter must additionally live under `/usr` (the supervisor
//! rootfs binds only `/usr` read-only); a distro package install
//! satisfies this, a home-directory install does not and will fail
//! inside the rootfs.
//! Do not use this adapter as protection against hostile code.

use crate::child::{build_child_command, resolve_executable, run_child_process};
use sandbox_common::{ExecutionRequest, ExecutionResult, Language, NetworkPolicy, SandboxError};
use std::{ffi::OsString, path::Path, process::Stdio};

/// Static description of one interpreted language.
struct InterpretedSpec {
    /// Display/adapter name used in errors.
    name: &'static str,
    /// Environment variable overriding the interpreter path.
    override_var: &'static str,
    /// Default interpreter binary name searched on `PATH`.
    binary: &'static str,
    /// Flags making the interpreter read the script from stdin
    /// without sourcing startup files.
    args: &'static [&'static str],
    /// Supervisor seccomp profile name.
    seccomp_profile: &'static str,
    /// Remedy named in the missing-interpreter error.
    install_hint: &'static str,
}

const R_SPEC: InterpretedSpec = InterpretedSpec {
    name: "R",
    override_var: "CORTEXENV_RSCRIPT",
    binary: "Rscript",
    args: &["--vanilla", "-"],
    seccomp_profile: "r",
    install_hint: "install R (e.g. the r-base package)",
};

const JULIA_SPEC: InterpretedSpec = InterpretedSpec {
    name: "Julia",
    override_var: "CORTEXENV_JULIA",
    binary: "julia",
    args: &["--startup-file=no", "--history-file=no", "-"],
    seccomp_profile: "julia",
    install_hint: "install Julia",
};

fn spec_for(language: Language) -> Option<&'static InterpretedSpec> {
    match language {
        Language::R => Some(&R_SPEC),
        Language::Julia => Some(&JULIA_SPEC),
        _ => None,
    }
}

/// Whether the interpreter for `language` resolves on this host.
/// Used by tests to branch honestly between the real execution
/// path and the missing-interpreter error path.
pub(crate) fn interpreter_available(language: Language) -> bool {
    spec_for(language)
        .map(|spec| resolve_executable(spec.override_var, spec.binary).is_some())
        .unwrap_or(false)
}

/// Execute R/Julia source, collecting requested workspace artifacts
/// into `artifact_dir` (same content-addressed rules as Python).
pub(crate) async fn execute_with_artifact_dir(
    request: &ExecutionRequest,
    artifact_dir: Option<&Path>,
) -> Result<ExecutionResult, SandboxError> {
    let spec = spec_for(request.language).ok_or_else(|| {
        SandboxError::InvalidRequest(format!(
            "the interpreted adapter does not run {}",
            request.language
        ))
    })?;
    match &request.network {
        NetworkPolicy::Deny => {}
        _ => {
            return Err(SandboxError::InvalidRequest(format!(
                "the {} adapter only accepts network: deny until network isolation is available",
                spec.name
            )));
        }
    }

    let interpreter = resolve_executable(spec.override_var, spec.binary).ok_or_else(|| {
        SandboxError::Runtime(format!(
            "{} interpreter `{}` not found on PATH; {} or set {} to its path",
            spec.name, spec.binary, spec.install_hint, spec.override_var
        ))
    })?;

    let cgroup_root = std::env::var_os("CORTEXENV_CGROUP_ROOT").map(std::path::PathBuf::from);
    let use_linux_namespaces = crate::child::configured_linux_sandbox()?;
    let supervisor = if use_linux_namespaces {
        Some(crate::child::resolve_supervisor_binary().ok_or(SandboxError::Isolation)?)
    } else {
        None
    };
    let args: Vec<OsString> = spec.args.iter().map(OsString::from).collect();
    let language = request.language;
    run_child_process(
        request,
        cgroup_root.as_deref(),
        supervisor.as_deref(),
        artifact_dir,
        spec.name,
        |paths, limits| {
            let mut command = build_child_command(
                interpreter.into_os_string(),
                &args,
                spec.seccomp_profile,
                paths,
                supervisor.as_deref(),
                limits,
            );
            command
                .current_dir(paths.workspace_path.clone())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &paths.workspace_path)
                .kill_on_drop(true);
            if language == Language::Julia {
                // Keep the depot (packages, precompile cache) inside
                // the ephemeral workspace and pin one thread so the
                // process ceiling is predictable.
                command
                    .env(
                        "JULIA_DEPOT_PATH",
                        paths.workspace_path.join(".julia-depot"),
                    )
                    .env("JULIA_NUM_THREADS", "1");
            }
            command
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_common::ResourceLimits;

    fn request(language: Language, code: &str) -> ExecutionRequest {
        ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language,
            code: code.into(),
            limits: ResourceLimits {
                timeout_ms: 60_000,
                memory_bytes: 2 * 1024 * 1024 * 1024,
                ..ResourceLimits::default()
            },
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
            profile: Default::default(),
        }
    }

    /// R runs for real when `Rscript` is installed (it is, on the
    /// Windows CI runner); where it is not (this VM, the Ubuntu CI
    /// runner) the adapter must say so clearly instead of failing
    /// obscurely or pretending to run.
    #[tokio::test]
    async fn r_runs_or_reports_missing_interpreter() {
        let _env_guard = crate::child::env_read_lock();
        let result = crate::Runtime::default()
            .execute(request(Language::R, "cat(\"hello\", 40 + 2, \"\\n\")\n"))
            .await;
        if interpreter_available(Language::R) {
            let result = result.expect("R execution must succeed when Rscript exists");
            assert_eq!(result.exit_code, Some(0), "{result:?}");
            // Trimmed compare: R's cat() separator formatting varies
            // by platform (Windows R emits "hello 42 \n" with a
            // trailing space). The runtime stays byte-faithful to
            // guest stdout; only the test is formatting-tolerant.
            assert_eq!(result.stdout.trim(), "hello 42", "{result:?}");
            assert!(!result.timed_out);
        } else {
            match result {
                Err(SandboxError::Runtime(message)) => {
                    assert!(message.contains("Rscript"), "{message}");
                    assert!(message.contains("CORTEXENV_RSCRIPT"), "{message}");
                }
                other => panic!("missing Rscript must be a clear runtime error: {other:?}"),
            }
        }
    }

    /// Julia runs for real when `julia` is installed; where it is
    /// not, the adapter must say so clearly.
    #[tokio::test]
    async fn julia_runs_or_reports_missing_interpreter() {
        let _env_guard = crate::child::env_read_lock();
        let result = crate::Runtime::default()
            .execute(request(Language::Julia, "println(\"hello \", 40 + 2)\n"))
            .await;
        if interpreter_available(Language::Julia) {
            let result = result.expect("Julia execution must succeed when julia exists");
            assert_eq!(result.exit_code, Some(0), "{result:?}");
            // Trimmed compare, same rationale as the R test above:
            // interpreter whitespace formatting is not the behavior
            // under test, and the runtime must not rewrite stdout.
            assert_eq!(result.stdout.trim(), "hello 42", "{result:?}");
            assert!(!result.timed_out);
        } else {
            match result {
                Err(SandboxError::Runtime(message)) => {
                    assert!(message.contains("julia"), "{message}");
                    assert!(message.contains("CORTEXENV_JULIA"), "{message}");
                }
                other => panic!("missing julia must be a clear runtime error: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn interpreted_rejects_non_deny_network() {
        let _env_guard = crate::child::env_read_lock();
        let mut req = request(Language::R, "cat(1)\n");
        req.network = NetworkPolicy::Loopback;
        let result = crate::Runtime::default().execute(req).await;
        assert!(
            matches!(result, Err(SandboxError::InvalidRequest(_))),
            "{result:?}"
        );
    }
}
