//! C/C++/Go/Rust build profiles (Phase 25, deferred backlog
//! C/C++/Rust/Go build profiles).
//!
//! Each profile compiles the submitted single source file with the
//! host toolchain and runs the resulting program in the same child:
//! a `bash` wrapper reads the source from stdin into the workspace
//! (`cat > main.c`), invokes the compiler, and `exec`s the built
//! program, so the guest program's exit code, stdout, and stderr
//! are the execution result and a compile failure surfaces as the
//! compiler's own exit code with its diagnostics on stderr. The
//! wrapper runs behind the native child supervisor in `restricted`
//! mode (Build seccomp allowlist: the compiler driver forks + execs
//! its sub-tools, then execs the program) or directly in `trusted`
//! mode. The child environment is cleared except for
//! `PATH=/usr/bin:/bin` and `HOME` in the workspace; Go additionally
//! gets workspace-local `GOCACHE`/`GOPATH`, `GOPROXY=off`, and
//! `GOTOOLCHAIN=local`, so a build never reaches the network or the
//! host home. Network is deny-only; the Build profile denies socket
//! syscalls.
//!
//! Build and run share one environment and one deadline in this
//! phase — a separate build environment remains a deferred item
//! (TODO 385), as do multi-file projects and dependency fetching:
//! C/C++ link only the system libraries, Go builds one file with
//! the standard library, Rust is a single `rustc` file (edition
//! 2021, no Cargo). The program's stdin is the source stream, so a
//! built program reading stdin sees EOF.
//!
//! The toolchain must be installed on the host
//! (`CORTEXENV_CC`/`CORTEXENV_CXX`/`CORTEXENV_GO`/`CORTEXENV_RUSTC`
//! override the `gcc`/`g++`/`go`/`rustc` PATH lookup); a missing
//! compiler is a clear runtime error. In `restricted` mode the
//! compiler must additionally live under `/usr` (the supervisor
//! rootfs binds only `/usr` read-only): distro gcc/g++/golang/rustc
//! packages satisfy this, while a home-directory rustup or
//! `/usr/local/go` install does not and will fail inside the
//! rootfs. The profiles are Linux-only in this phase; other
//! platforms get a clear runtime error rather than a half-working
//! wrapper.
//! Do not use this adapter as protection against hostile code.

use crate::child::{build_child_command, resolve_executable, run_child_process};
use sandbox_common::{ExecutionRequest, ExecutionResult, Language, NetworkPolicy, SandboxError};
use std::{ffi::OsString, path::Path, process::Stdio};

/// Static description of one build profile.
struct BuildSpec {
    /// Display/adapter name used in errors.
    name: &'static str,
    /// Environment variable overriding the compiler path.
    override_var: &'static str,
    /// Default compiler binary name searched on `PATH`.
    binary: &'static str,
    /// Source file name written in the workspace.
    source_file: &'static str,
    /// Compiler arguments between the compiler and `-o prog <src>`
    /// (Go's `build` subcommand rides here).
    compile_args: &'static [&'static str],
    /// Remedy named in the missing-compiler error.
    install_hint: &'static str,
}

const C_SPEC: BuildSpec = BuildSpec {
    name: "C",
    override_var: "CORTEXENV_CC",
    binary: "gcc",
    source_file: "main.c",
    compile_args: &["-O2", "-std=c11", "-Wall", "-Wextra"],
    install_hint: "install a C compiler (e.g. the gcc package)",
};

const CPP_SPEC: BuildSpec = BuildSpec {
    name: "C++",
    override_var: "CORTEXENV_CXX",
    binary: "g++",
    source_file: "main.cpp",
    compile_args: &["-O2", "-std=c++17", "-Wall", "-Wextra"],
    install_hint: "install a C++ compiler (e.g. the g++ package)",
};

const GO_SPEC: BuildSpec = BuildSpec {
    name: "Go",
    override_var: "CORTEXENV_GO",
    binary: "go",
    source_file: "main.go",
    compile_args: &["build"],
    install_hint: "install the Go toolchain",
};

const RUST_SPEC: BuildSpec = BuildSpec {
    name: "Rust",
    override_var: "CORTEXENV_RUSTC",
    binary: "rustc",
    source_file: "main.rs",
    compile_args: &["--edition=2021", "-O"],
    install_hint: "install rustc",
};

fn spec_for(language: Language) -> Option<&'static BuildSpec> {
    match language {
        Language::C => Some(&C_SPEC),
        Language::Cpp => Some(&CPP_SPEC),
        Language::Go => Some(&GO_SPEC),
        Language::Rust => Some(&RUST_SPEC),
        _ => None,
    }
}

/// Whether the compiler for `language` resolves on this host.
/// Used by tests to branch honestly between the real
/// compile-and-run path and the missing-compiler error path.
pub(crate) fn compiler_available(language: Language) -> bool {
    spec_for(language)
        .map(|spec| resolve_executable(spec.override_var, spec.binary).is_some())
        .unwrap_or(false)
}

/// Single-quote a path for the wrapper script.
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

/// The wrapper script: source from stdin to file, compile, exec.
/// `&&` chaining means a compile failure stops the chain with the
/// compiler's exit code and diagnostics; `exec` means the built
/// program replaces the shell, so its exit code and signals are
/// the child's.
fn wrapper_script(spec: &BuildSpec, compiler: &Path) -> String {
    let args = spec.compile_args.join(" ");
    format!(
        "cat > {src} && {cc} {args} -o prog {src} && exec ./prog",
        src = spec.source_file,
        cc = shell_quote(compiler),
    )
}

/// Wrapper invocation: bash gets `--noprofile --norc -c` (no
/// startup files); a plain `sh` fallback gets just `-c`, because
/// the bash flags are rejected by dash.
fn wrapper_args(shell: &Path, script: String) -> Vec<OsString> {
    let stem = shell.file_stem().and_then(std::ffi::OsStr::to_str);
    let mut args: Vec<OsString> = Vec::new();
    if stem == Some("bash") {
        args.push(OsString::from("--noprofile"));
        args.push(OsString::from("--norc"));
    }
    args.push(OsString::from("-c"));
    args.push(OsString::from(script));
    args
}

/// Host `RUSTUP_HOME`: the parent's value when set, else
/// `$HOME/.rustup` when that directory exists.
fn host_rustup_home() -> Option<std::path::PathBuf> {
    if let Some(value) = std::env::var_os("RUSTUP_HOME") {
        if !value.is_empty() {
            return Some(std::path::PathBuf::from(value));
        }
    }
    let home = std::env::var_os("HOME")?;
    let candidate = std::path::PathBuf::from(home).join(".rustup");
    candidate.is_dir().then_some(candidate)
}

/// Execute a build profile, collecting requested workspace
/// artifacts into `artifact_dir` (same rules as Python).
pub(crate) async fn execute_with_artifact_dir(
    request: &ExecutionRequest,
    artifact_dir: Option<&Path>,
) -> Result<ExecutionResult, SandboxError> {
    let spec = spec_for(request.language).ok_or_else(|| {
        SandboxError::InvalidRequest(format!(
            "the build adapter does not run {}",
            request.language
        ))
    })?;
    match &request.network {
        NetworkPolicy::Deny => {}
        _ => {
            return Err(SandboxError::InvalidRequest(format!(
                "the {} build profile only accepts network: deny until network isolation is available",
                spec.name
            )));
        }
    }
    if !cfg!(target_os = "linux") {
        return Err(SandboxError::Runtime(format!(
            "the {} build profile is Linux-only in this phase",
            spec.name
        )));
    }

    let compiler = resolve_executable(spec.override_var, spec.binary).ok_or_else(|| {
        SandboxError::Runtime(format!(
            "{} compiler `{}` not found on PATH; {} or set {} to its path",
            spec.name, spec.binary, spec.install_hint, spec.override_var
        ))
    })?;
    let shell = resolve_executable("CORTEXENV_SHELL", "bash")
        .or_else(|| resolve_executable("CORTEXENV_SHELL", "sh"))
        .ok_or_else(|| {
            SandboxError::Runtime(
                "build profiles need a host `bash` (or `sh`) for the compile wrapper".into(),
            )
        })?;

    let cgroup_root = std::env::var_os("CORTEXENV_CGROUP_ROOT").map(std::path::PathBuf::from);
    let use_linux_namespaces = crate::child::configured_linux_sandbox()?;
    let supervisor = if use_linux_namespaces {
        Some(crate::child::resolve_supervisor_binary().ok_or(SandboxError::Isolation)?)
    } else {
        None
    };
    let script = wrapper_script(spec, &compiler);
    let args = wrapper_args(&shell, script);
    let language = request.language;
    run_child_process(
        request,
        cgroup_root.as_deref(),
        supervisor.as_deref(),
        artifact_dir,
        spec.name,
        |paths, limits| {
            let mut command = build_child_command(
                shell.into_os_string(),
                &args,
                "build",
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
            if language == Language::Rust {
                // A rustup-proxy `rustc` (~/.cargo/bin/rustc) finds
                // its toolchain through RUSTUP_HOME or $HOME/.rustup;
                // the cleared env + workspace HOME would strand it
                // (reproduced Phase 25: the proxy printed rustup
                // usage instead of compiling). Pass the host
                // RUSTUP_HOME through when it exists. Supervised
                // mode still needs a /usr rustc: the host home is
                // not in the rootfs.
                if let Some(rustup_home) = host_rustup_home() {
                    command.env("RUSTUP_HOME", rustup_home);
                }
            }
            if language == Language::Go {
                command
                    .env("GOCACHE", paths.workspace_path.join(".gocache"))
                    .env("GOPATH", paths.workspace_path.join(".gopath"))
                    .env("GOPROXY", "off")
                    .env("GOTOOLCHAIN", "local")
                    .env("CGO_ENABLED", "0");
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
                timeout_ms: 120_000,
                memory_bytes: 2 * 1024 * 1024 * 1024,
                process_count: 128,
                file_descriptors: 256,
                ..ResourceLimits::default()
            },
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
        }
    }

    /// Assert the honest branch for a build profile: real
    /// compile-and-run where the compiler exists, a clear
    /// missing-compiler (or Linux-only) error where it does not.
    async fn assert_builds_or_reports_missing(
        language: Language,
        code: &str,
        expected_stdout: &str,
        binary: &str,
        override_var: &str,
    ) {
        let result = crate::Runtime::default()
            .execute(request(language, code))
            .await;
        if !cfg!(target_os = "linux") {
            match result {
                Err(SandboxError::Runtime(message)) => {
                    assert!(message.contains("Linux-only"), "{message}")
                }
                other => panic!("build profiles must refuse off Linux: {other:?}"),
            }
            return;
        }
        if compiler_available(language) {
            let result = result.expect("build profile must succeed when the compiler exists");
            assert_eq!(result.exit_code, Some(0), "{result:?}");
            assert_eq!(result.stdout, expected_stdout, "{result:?}");
            assert!(!result.timed_out);
        } else {
            match result {
                Err(SandboxError::Runtime(message)) => {
                    assert!(message.contains(binary), "{message}");
                    assert!(message.contains(override_var), "{message}");
                }
                other => panic!("missing compiler must be a clear runtime error: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn c_compiles_and_runs_or_reports_missing_compiler() {
        let _env_guard = crate::child::env_read_lock();
        assert_builds_or_reports_missing(
            Language::C,
            "#include <stdio.h>\nint main(void) { printf(\"hello %d\\n\", 40 + 2); return 0; }\n",
            "hello 42\n",
            "gcc",
            "CORTEXENV_CC",
        )
        .await;
    }

    #[tokio::test]
    async fn cpp_compiles_and_runs_or_reports_missing_compiler() {
        let _env_guard = crate::child::env_read_lock();
        assert_builds_or_reports_missing(
            Language::Cpp,
            "#include <iostream>\nint main() { std::cout << \"hello \" << 40 + 2 << \"\\n\"; }\n",
            "hello 42\n",
            "g++",
            "CORTEXENV_CXX",
        )
        .await;
    }

    #[tokio::test]
    async fn go_compiles_and_runs_or_reports_missing_compiler() {
        let _env_guard = crate::child::env_read_lock();
        assert_builds_or_reports_missing(
            Language::Go,
            "package main\n\nimport \"fmt\"\n\nfunc main() { fmt.Println(\"hello\", 40+2) }\n",
            "hello 42\n",
            "go",
            "CORTEXENV_GO",
        )
        .await;
    }

    #[tokio::test]
    async fn rust_compiles_and_runs_or_reports_missing_compiler() {
        let _env_guard = crate::child::env_read_lock();
        assert_builds_or_reports_missing(
            Language::Rust,
            "fn main() { println!(\"hello {}\", 40 + 2); }\n",
            "hello 42\n",
            "rustc",
            "CORTEXENV_RUSTC",
        )
        .await;
    }

    /// A compile failure is the compiler's exit code + diagnostics,
    /// not a sandbox error and not a fake success.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn c_compile_error_surfaces_diagnostics_and_nonzero_exit() {
        let _env_guard = crate::child::env_read_lock();
        if !compiler_available(Language::C) {
            return;
        }
        let result = crate::Runtime::default()
            .execute(request(Language::C, "int main(void) { return oops; }\n"))
            .await
            .expect("compile failure is a guest result, not a sandbox error");
        assert_ne!(result.exit_code, Some(0), "{result:?}");
        assert!(result.stderr.contains("error"), "{result:?}");
        assert!(!result.timed_out);
    }

    /// The built program's exit code and stderr pass through `exec`.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn c_program_exit_code_and_stderr_pass_through() {
        let _env_guard = crate::child::env_read_lock();
        if !compiler_available(Language::C) {
            return;
        }
        let result = crate::Runtime::default()
            .execute(request(
                Language::C,
                "#include <stdio.h>\nint main(void) { fprintf(stderr, \"err\\n\"); return 3; }\n",
            ))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(3), "{result:?}");
        assert_eq!(result.stderr, "err\n");
    }

    /// C compiles and runs behind the native supervisor (gcc lives
    /// under `/usr`, inside the rootfs; the workspace tmpfs allows
    /// exec). Skips where the supervisor/kernel is unavailable,
    /// unless `CORTEXENV_REQUIRE_SUPERVISOR` demands it.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn c_compiles_and_runs_behind_supervisor() {
        let _env_guard = crate::child::env_read_lock();
        if !compiler_available(Language::C) {
            return;
        }
        let Some(supervisor) = crate::child::resolve_supervisor_binary() else {
            if std::env::var_os("CORTEXENV_REQUIRE_SUPERVISOR").is_some() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor binary could not be resolved"
                );
            }
            return;
        };
        let compiler = resolve_executable(C_SPEC.override_var, C_SPEC.binary).unwrap();
        let shell = resolve_executable("CORTEXENV_SHELL", "bash").unwrap();
        let args = wrapper_args(&shell, wrapper_script(&C_SPEC, &compiler));
        let req = request(
            Language::C,
            "#include <stdio.h>\nint main(void) { printf(\"supervised %d\\n\", 40 + 2); return 0; }\n",
        );
        let result = run_child_process(
            &req,
            None,
            Some(supervisor.as_path()),
            None,
            "C",
            |paths, limits| {
                let mut command = build_child_command(
                    shell.into_os_string(),
                    &args,
                    "build",
                    paths,
                    Some(supervisor.as_path()),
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
                command
            },
        )
        .await;
        let result = match result {
            Ok(result) => result,
            Err(SandboxError::Isolation) => {
                if std::env::var_os("CORTEXENV_REQUIRE_SUPERVISOR").is_some() {
                    panic!(
                        "CORTEXENV_REQUIRE_SUPERVISOR is set but supervised C failed with Isolation"
                    );
                }
                eprintln!("skipping supervised test: supervisor isolation unavailable here");
                return;
            }
            Err(error) => panic!("supervised C failed unexpectedly: {error:?}"),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "supervised 42\n", "{result:?}");
        assert!(!result.timed_out);
    }

    #[test]
    fn wrapper_script_chains_compile_and_exec() {
        let script = wrapper_script(&C_SPEC, Path::new("/usr/bin/gcc"));
        assert_eq!(
            script,
            "cat > main.c && '/usr/bin/gcc' -O2 -std=c11 -Wall -Wextra -o prog main.c && exec ./prog"
        );
    }
}
