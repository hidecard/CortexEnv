//! C/C++/Go/Rust build profiles (Phase 25 deferred backlog;
//! separate build/run environments Phase 26, TODO 385).
//!
//! Each profile compiles the submitted single source file with the
//! host toolchain in a **build child**, then runs the resulting
//! program in a separate **run child**: two child processes, two
//! fresh workspaces (two supervisor rootfs in `restricted` mode),
//! and two seccomp profiles (`build` for the compiler child,
//! `native` for the run child). Only the built binary crosses from
//! build to run — collected from the build workspace as an
//! artifact, base64-encoded, and materialized by the run child's
//! wrapper (`base64 -d > prog && chmod +x prog && exec ./prog`) —
//! so the run environment contains neither the source file nor
//! build by-products (Go's caches included), and the compiler is
//! never invoked there. A compile failure surfaces as the
//! compiler's own exit code with its diagnostics on stderr and the
//! program never runs; on success the compiler's stdout/stderr
//! (warnings) precede the program's, preserving the Phase 25
//! observable output. The request deadline covers both stages:
//! the build stage is capped at two thirds of it and the run stage
//! gets whatever remains. The built binary is capped at the
//! artifact limit (10 MiB); a larger program is a clear runtime
//! error. Multi-file projects and dependency fetching remain
//! deferred: C/C++ link only the system libraries, Go builds one
//! file with the standard library, Rust is a single `rustc` file
//! (edition 2021, no Cargo). The program's stdin is consumed by
//! the wrapper, so a built program reading stdin sees EOF.
//!
//! Both wrappers are `bash` (no startup files) behind the native
//! child supervisor in `restricted` mode or directly in `trusted`
//! mode; child environments are cleared except for
//! `PATH=/usr/bin:/bin` and `HOME` in the workspace. The build
//! child additionally gets Go's workspace-local
//! `GOCACHE`/`GOPATH`, `GOPROXY=off`, and `GOTOOLCHAIN=local`, so
//! a build never reaches the network or the host home. Network is
//! deny-only; both profiles deny socket syscalls. The run wrapper
//! needs coreutils `base64` on the host `PATH` (and inside the
//! supervisor rootfs, i.e. under `/usr`, in restricted mode).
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

use crate::child::{
    build_child_command, find_on_path, resolve_executable, run_child_process, ChildPaths,
};
use sandbox_common::{
    contract::ArtifactRequest, ExecutionRequest, ExecutionResult, Language, NetworkPolicy,
    ResourceLimits, SandboxError,
};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    time::Instant,
};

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

/// The build-stage wrapper script: source from stdin to file, then
/// compile. `&&` chaining means a compile failure stops the chain
/// with the compiler's exit code and diagnostics; the built
/// program is NOT exec'd here — it crosses to the run child as a
/// collected artifact (Phase 26 separation).
fn build_script(spec: &BuildSpec, compiler: &Path) -> String {
    let args = spec.compile_args.join(" ");
    format!(
        "cat > {src} && {cc} {args} -o prog {src}",
        src = spec.source_file,
        cc = shell_quote(compiler),
    )
}

/// The run-stage wrapper script: the built binary arrives
/// base64-encoded on stdin, is materialized in the fresh run
/// workspace, and `exec`ed, so the program's exit code and signals
/// are the child's. The source file and compiler never enter this
/// environment.
fn run_script() -> &'static str {
    "base64 -d > prog && chmod +x prog && exec ./prog"
}

/// Standard base64 encoding (with padding, no line wrapping) for
/// carrying the built binary into the run child on stdin. Small
/// and dependency-free; the decode side is coreutils `base64 -d`
/// in the guest wrapper.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        encoded.push(ALPHABET[(triple >> 18) as usize & 63] as char);
        encoded.push(ALPHABET[(triple >> 12) as usize & 63] as char);
        encoded.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 63] as char
        } else {
            '='
        });
    }
    encoded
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

/// One stage's wrapper command: `bash` (or `sh`) running `script`
/// behind the supervisor with the stage's seccomp profile, or
/// directly in trusted mode. The environment is cleared except for
/// `PATH` and workspace `HOME`; the build stage additionally gets
/// the toolchain variables its compiler needs (rustup proxy home,
/// Go's workspace caches with the network off). The run stage
/// deliberately gets none of those: no compiler environment leaks
/// into the run environment.
#[allow(clippy::too_many_arguments)]
fn stage_command(
    shell: &Path,
    script: String,
    seccomp_profile: &'static str,
    language: Language,
    build_stage: bool,
    supervisor: Option<&Path>,
    paths: &ChildPaths,
    limits: &ResourceLimits,
) -> tokio::process::Command {
    let args = wrapper_args(shell, script);
    let mut command = build_child_command(
        shell.as_os_str().to_os_string(),
        &args,
        seccomp_profile,
        paths,
        supervisor,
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
    if build_stage && language == Language::Rust {
        // A rustup-proxy `rustc` (~/.cargo/bin/rustc) finds its
        // toolchain through RUSTUP_HOME or $HOME/.rustup; the
        // cleared env + workspace HOME would strand it (reproduced
        // Phase 25: the proxy printed rustup usage instead of
        // compiling). Pass the host RUSTUP_HOME through when it
        // exists. Supervised mode still needs a /usr rustc: the
        // host home is not in the rootfs.
        if let Some(rustup_home) = host_rustup_home() {
            command.env("RUSTUP_HOME", rustup_home);
        }
    }
    if build_stage && language == Language::Go {
        command
            .env("GOCACHE", paths.workspace_path.join(".gocache"))
            .env("GOPATH", paths.workspace_path.join(".gopath"))
            .env("GOPROXY", "off")
            .env("GOTOOLCHAIN", "local")
            .env("CGO_ENABLED", "0");
    }
    command
}

/// Whether coreutils `base64` resolves on the host `PATH`. The run
/// wrapper invokes it by bare name (`PATH=/usr/bin:/bin` in both
/// children), so this is a presence check with a clear error
/// instead of a guest `command not found` at run time.
fn base64_available() -> bool {
    let search_path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&search_path).collect();
    find_on_path(std::ffi::OsStr::new("base64"), &dirs).is_some()
}

/// Execute a build profile in separate build and run environments
/// (Phase 26, TODO 385), collecting requested artifacts from the
/// RUN workspace into `artifact_dir` (same rules as Python).
///
/// Stage 1 (build child, `build` seccomp profile): compile the
/// source; the built `prog` is collected into a private staging
/// directory through the ordinary artifact mechanism, so its size
/// is capped at the artifact limit and it only crosses on a clean
/// compile. Stage 2 (run child, `native` seccomp profile, fresh
/// workspace/rootfs): materialize `prog` from base64 on stdin and
/// exec it. The request deadline covers both stages.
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
    if !base64_available() {
        return Err(SandboxError::Runtime(
            "build profiles need coreutils `base64` on PATH to carry the built program into the run environment"
                .into(),
        ));
    }

    let cgroup_root = std::env::var_os("CORTEXENV_CGROUP_ROOT").map(PathBuf::from);
    let use_linux_namespaces = crate::child::configured_linux_sandbox()?;
    let supervisor = if use_linux_namespaces {
        Some(crate::child::resolve_supervisor_binary().ok_or(SandboxError::Isolation)?)
    } else {
        None
    };
    let language = request.language;
    let started = Instant::now();
    let total_timeout_ms = request.limits.timeout_ms;

    // Stage 1: compile in the build environment. The build stage
    // is capped at two thirds of the deadline so a slow compile
    // cannot starve the run stage entirely; a fast compile leaves
    // the run stage more than the remaining third.
    let staging = std::env::temp_dir().join(format!(
        "cortexenv-build-{}-{}",
        std::process::id(),
        request.id
    ));
    std::fs::create_dir_all(&staging).map_err(|error| {
        SandboxError::Runtime(format!("could not create build staging directory: {error}"))
    })?;
    let mut build_request = request.clone();
    build_request.limits.timeout_ms = (total_timeout_ms * 2 / 3).max(1);
    build_request.artifacts = vec![ArtifactRequest {
        path: "prog".into(),
        media_type: "application/octet-stream".into(),
    }];
    let build_shell = shell.clone();
    let build_supervisor = supervisor.clone();
    let build_script_text = build_script(spec, &compiler);
    let build_result = run_child_process(
        &build_request,
        cgroup_root.as_deref(),
        supervisor.as_deref(),
        Some(&staging),
        spec.name,
        |paths, limits| {
            stage_command(
                &build_shell,
                build_script_text,
                "build",
                language,
                true,
                build_supervisor.as_deref(),
                paths,
                limits,
            )
        },
    )
    .await;
    let build_result = match build_result {
        Ok(result) => result,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(error);
        }
    };
    if build_result.timed_out || build_result.exit_code != Some(0) {
        // Compile failure (or build timeout): the compiler's exit
        // code and diagnostics are the result; nothing runs.
        let _ = std::fs::remove_dir_all(&staging);
        return Ok(build_result);
    }
    let Some(prog_entry) = build_result.artifacts.first() else {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(SandboxError::Runtime(format!(
            "the {} build produced no collectable program (missing, or larger than the {} MiB transfer limit)",
            spec.name,
            ArtifactRequest::MAX_ARTIFACT_BYTES / (1024 * 1024)
        )));
    };
    let prog_bytes = std::fs::read(staging.join(&prog_entry.sha256));
    let _ = std::fs::remove_dir_all(&staging);
    let prog_bytes = prog_bytes.map_err(|error| {
        SandboxError::Runtime(format!("could not read the built program: {error}"))
    })?;

    // Stage 2: run in a separate environment with whatever is
    // left of the request deadline.
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let remaining_ms = total_timeout_ms.saturating_sub(elapsed_ms);
    if remaining_ms == 0 {
        return Ok(ExecutionResult {
            exit_code: None,
            timed_out: true,
            duration_ms: started.elapsed().as_millis(),
            ..build_result
        });
    }
    let mut run_request = request.clone();
    run_request.code = base64_encode(&prog_bytes);
    run_request.limits.timeout_ms = remaining_ms;
    let run_supervisor = supervisor.clone();
    let mut run_result = run_child_process(
        &run_request,
        cgroup_root.as_deref(),
        supervisor.as_deref(),
        artifact_dir,
        spec.name,
        |paths, limits| {
            stage_command(
                &shell,
                run_script().to_string(),
                "native",
                language,
                false,
                run_supervisor.as_deref(),
                paths,
                limits,
            )
        },
    )
    .await?;
    // Compiler output (warnings) precedes program output, as in
    // the Phase 25 single-child shape; each stream stays within
    // the request output cap.
    let output_limit = request.limits.output_bytes;
    run_result.stdout = merge_output(&build_result.stdout, &run_result.stdout, output_limit);
    run_result.stderr = merge_output(&build_result.stderr, &run_result.stderr, output_limit);
    run_result.duration_ms = started.elapsed().as_millis();
    Ok(run_result)
}

/// Build-stage output followed by run-stage output, truncated to
/// the request output cap on a char boundary.
fn merge_output(build: &str, run: &str, limit: usize) -> String {
    let mut merged = String::with_capacity(build.len() + run.len());
    merged.push_str(build);
    merged.push_str(run);
    if merged.len() > limit {
        let mut end = limit;
        while !merged.is_char_boundary(end) {
            end -= 1;
        }
        merged.truncate(end);
    }
    merged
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
            profile: Default::default(),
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

    /// Save the supervisor-related env vars so a test that sets
    /// them can restore (not remove) them afterwards (same pattern
    /// as shell.rs: removing a var the operator exported poisons
    /// every later test in this process).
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

    /// C compiles in the build child and runs in the separate run
    /// child, both behind the native supervisor in `restricted`
    /// mode (gcc lives under `/usr`, inside the rootfs; the run
    /// workspace tmpfs allows exec). The program also proves the
    /// separation inside the rootfs: the source file from the
    /// build environment is absent in the run environment. Skips
    /// where the supervisor/kernel is unavailable, unless
    /// `CORTEXENV_REQUIRE_SUPERVISOR` demands it.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn c_compiles_and_runs_behind_supervisor() {
        let _env_guard = crate::child::env_write_lock();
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
        let saved = save_supervisor_env();
        std::env::set_var("CORTEXENV_SECURITY_MODE", "restricted");
        std::env::set_var("CORTEXENV_ENABLE_LINUX_SANDBOX", "true");
        std::env::set_var("CORTEXENV_SUPERVISOR", &supervisor);
        let result = crate::Runtime::default()
            .execute(request(
                Language::C,
                "#include <stdio.h>\n#include <unistd.h>\nint main(void) { printf(\"supervised %d source=%s\\n\", 40 + 2, access(\"main.c\", F_OK) == 0 ? \"present\" : \"absent\"); return 0; }\n",
            ))
            .await;
        restore_supervisor_env(saved);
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
        assert_eq!(result.stdout, "supervised 42 source=absent\n", "{result:?}");
        assert!(!result.timed_out);
    }

    /// Phase 26 separation proof (trusted path): the built program
    /// runs in a fresh workspace where the source file does not
    /// exist — only `prog` crossed from the build environment.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn c_run_environment_has_no_source_file() {
        let _env_guard = crate::child::env_read_lock();
        if !compiler_available(Language::C) {
            return;
        }
        let result = crate::Runtime::default()
            .execute(request(
                Language::C,
                "#include <stdio.h>\n#include <unistd.h>\nint main(void) { printf(\"source=%s prog=%s\\n\", access(\"main.c\", F_OK) == 0 ? \"present\" : \"absent\", access(\"prog\", F_OK) == 0 ? \"present\" : \"absent\"); return 0; }\n",
            ))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "source=absent prog=present\n", "{result:?}");
    }

    /// Requested artifacts are collected from the RUN workspace:
    /// a file the built program writes is returned, proving the
    /// run stage (not the build stage) owns artifact collection.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn c_artifact_is_collected_from_run_workspace() {
        let _env_guard = crate::child::env_read_lock();
        if !compiler_available(Language::C) {
            return;
        }
        let artifact_dir = std::env::temp_dir().join(format!(
            "cortexenv-build-artifacts-{}",
            uuid::Uuid::new_v4()
        ));
        let mut req = request(
            Language::C,
            "#include <stdio.h>\nint main(void) { FILE *f = fopen(\"report.txt\", \"w\"); fputs(\"from-run\\n\", f); fclose(f); return 0; }\n",
        );
        req.artifacts.push(ArtifactRequest {
            path: "report.txt".into(),
            media_type: "text/plain".into(),
        });
        let result = execute_with_artifact_dir(&req, Some(&artifact_dir))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.artifacts.len(), 1, "{result:?}");
        assert_eq!(result.artifacts[0].path, "report.txt");
        let bytes = std::fs::read(artifact_dir.join(&result.artifacts[0].sha256)).unwrap();
        assert_eq!(bytes, b"from-run\n");
        let _ = std::fs::remove_dir_all(&artifact_dir);
    }

    #[test]
    fn build_and_run_scripts_are_separate_stages() {
        // Build stage compiles only — it must not exec the program.
        let script = build_script(&C_SPEC, Path::new("/usr/bin/gcc"));
        assert_eq!(
            script,
            "cat > main.c && '/usr/bin/gcc' -O2 -std=c11 -Wall -Wextra -o prog main.c"
        );
        // Run stage materializes the binary from stdin and execs
        // it — no source file, no compiler invocation.
        assert_eq!(
            run_script(),
            "base64 -d > prog && chmod +x prog && exec ./prog"
        );
    }

    #[test]
    fn base64_encode_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xff, 0x00, 0x7f]), "/wB/");
    }
}
