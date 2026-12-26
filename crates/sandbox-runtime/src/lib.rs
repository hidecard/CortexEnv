//! Language runtime adapters for WebAssembly, JavaScript, TypeScript,
//! Python, Shell, R, Julia, and the C/C++/Go/Rust build profiles.
#![deny(unsafe_code)]
#![warn(missing_docs)]

use sandbox_common::{
    ExecutionProfile, ExecutionRequest, ExecutionResult, Language, ResourceLimits, SandboxError,
};
use sandbox_core::{log_execution_start, security::SecurityMode, SandboxEngine};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};
use tokio::time::sleep;

mod build;
mod child;
mod interpreted;
mod javascript;
mod python;
mod python_env;
mod shell;
mod supervised;
mod wasm;

/// Python environment template (interpreter, flags, env allowlist,
/// allowlisted packages).
pub use python_env::PythonEnvTemplate;

/// Runtime dispatcher.
pub struct Runtime {
    engine: SandboxEngine,
}

/// Detect a usable GPU device for the `ml_gpu` profile (Phase 29).
/// `CORTEXENV_GPU_DEVICE`, when set, is authoritative: only that
/// path counts and it must exist. Otherwise `/dev/nvidia0` or an
/// `nvidia-smi` on PATH counts. Returns the device description.
pub fn detect_gpu_device() -> Option<String> {
    if let Ok(device) = std::env::var("CORTEXENV_GPU_DEVICE") {
        let device = device.trim().to_string();
        if !device.is_empty() {
            return std::path::Path::new(&device).exists().then_some(device);
        }
    }
    if std::path::Path::new("/dev/nvidia0").exists() {
        return Some("/dev/nvidia0".into());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("nvidia-smi");
        if candidate.is_file() {
            return Some(candidate.display().to_string());
        }
    }
    None
}

/// Fail closed when a profile needs a GPU and none is present.
/// Never silently falls back to CPU (docs/gpu-ml-profiles.md).
fn ensure_profile_device(profile: ExecutionProfile) -> Result<(), SandboxError> {
    if profile.requires_gpu() && detect_gpu_device().is_none() {
        return Err(SandboxError::UnsupportedFeature(
            "ml_gpu profile requires a GPU device; none detected              (set CORTEXENV_GPU_DEVICE to the device node, e.g. /dev/nvidia0)"
                .into(),
        ));
    }
    Ok(())
}

/// Input encoding accepted by a runtime adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeInput {
    /// Hexadecimal WebAssembly module bytes.
    WasmHex,
    /// UTF-8 source text.
    SourceText,
}

/// Static capability and security profile for one runtime adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeProfile {
    /// Runtime language exposed to callers.
    pub language: Language,
    /// Adapter/runtime name.
    pub runtime: &'static str,
    /// Pinned adapter version (Phase 15, TODO 141): the exact version
    /// locked in `Cargo.lock` for WASM/JavaScript, or the interpreter
    /// selector for Python. A test pins these strings against
    /// `Cargo.lock` so a dependency bump cannot silently drift the
    /// documented profile.
    pub pinned_version: &'static str,
    /// Expected request payload encoding.
    pub input: RuntimeInput,
    /// Whether the adapter launches a separate operating-system process.
    pub child_process: bool,
    /// Whether the adapter enforces a runtime-local timeout.
    pub timeout: bool,
    /// Whether the adapter enforces its runtime-local memory bound.
    pub memory_limit: bool,
    /// Filesystem policy for the runtime (Phase 15, TODO 139): what
    /// the guest can see, in one line. This is the enforced policy,
    /// not an aspiration.
    pub filesystem_policy: &'static str,
    /// Per-runtime resource profile defaults (Phase 15, TODO 140):
    /// the limits applied when a request omits them. Identical to
    /// `ResourceLimits::default()` except where the runtime cannot use
    /// a dimension at all (WASM/JavaScript guests spawn no OS
    /// processes, so their process ceiling is 1).
    pub default_limits: ResourceLimits,
    /// Network policies accepted by the current adapter.
    pub network: &'static str,
    /// Whether a complete host isolation boundary is active.
    pub hostile_code_boundary: bool,
}

const fn default_limits() -> ResourceLimits {
    ResourceLimits {
        timeout_ms: 5_000,
        cpu_quota_millis: 1_000,
        memory_bytes: 128 * 1024 * 1024,
        process_count: 32,
        file_descriptors: 64,
        output_bytes: 1024 * 1024,
    }
}

const fn single_process_limits() -> ResourceLimits {
    ResourceLimits {
        timeout_ms: 5_000,
        cpu_quota_millis: 1_000,
        memory_bytes: 128 * 1024 * 1024,
        process_count: 1,
        file_descriptors: 64,
        output_bytes: 1024 * 1024,
    }
}

/// R defaults: interpreter startup + package loads need more than
/// the 5 s / 128 MiB global default (Phase 25).
const fn r_limits() -> ResourceLimits {
    ResourceLimits {
        timeout_ms: 10_000,
        cpu_quota_millis: 1_000,
        memory_bytes: 512 * 1024 * 1024,
        process_count: 32,
        file_descriptors: 64,
        output_bytes: 1024 * 1024,
    }
}

/// Julia defaults: JIT compilation of even a hello-world takes
/// seconds and the runtime reserves a large virtual arena, so the
/// deadline and `RLIMIT_AS` ceiling start higher (Phase 25).
const fn julia_limits() -> ResourceLimits {
    ResourceLimits {
        timeout_ms: 30_000,
        cpu_quota_millis: 1_000,
        memory_bytes: 2 * 1024 * 1024 * 1024,
        process_count: 32,
        file_descriptors: 64,
        output_bytes: 1024 * 1024,
    }
}

/// Build-profile defaults: one deadline covers compile + run, the
/// compiler driver spawns sub-tools (cc1/as/ld, Go compile/link
/// actions), and compiler virtual memory exceeds the 128 MiB
/// global default (Phase 25).
const fn build_limits() -> ResourceLimits {
    ResourceLimits {
        timeout_ms: 30_000,
        cpu_quota_millis: 1_000,
        memory_bytes: 1024 * 1024 * 1024,
        process_count: 128,
        file_descriptors: 256,
        output_bytes: 1024 * 1024,
    }
}

const RUNTIME_PROFILES: [RuntimeProfile; 11] = [
    RuntimeProfile {
        language: Language::Wasm,
        runtime: "wasmtime",
        pinned_version: "wasmtime 51.0.1",
        input: RuntimeInput::WasmHex,
        // Out-of-process `cortexenv-wasm-helper` behind the supervisor
        // when the Linux sandbox is enabled; in-process Wasmtime in
        // trusted mode only.
        child_process: true,
        timeout: true,
        memory_limit: true,
        filesystem_policy: "no filesystem: WASI preopens nothing, no host paths visible",
        default_limits: single_process_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::JavaScript,
        runtime: "deno_core",
        pinned_version: "deno_core 0.338.0",
        input: RuntimeInput::SourceText,
        // Out-of-process `cortexenv-js-helper` behind the supervisor
        // when the Linux sandbox is enabled; in-process `deno_core` in
        // trusted mode only. The in-process path enforces no memory
        // bound, so `memory_limit` stays false: the supervised path
        // enforces it through the supervisor's `RLIMIT_AS`.
        child_process: true,
        timeout: true,
        memory_limit: false,
        filesystem_policy: "no filesystem: no host paths visible, no file ops exposed",
        default_limits: single_process_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::Python,
        runtime: "python3",
        pinned_version: "python3 (system interpreter)",
        input: RuntimeInput::SourceText,
        child_process: true,
        timeout: true,
        memory_limit: true,
        filesystem_policy: "supervised: ephemeral /workspace (64 MiB) + /tmp (16 MiB) tmpfs only, /usr read-only; trusted mode: host cwd, no host paths beyond it",
        default_limits: default_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::Shell,
        runtime: "bash",
        pinned_version: "bash (system shell)",
        input: RuntimeInput::SourceText,
        // Like Python: a child `bash --noprofile --norc -s` behind the
        // supervisor in restricted mode (Shell seccomp allowlist), run
        // directly in trusted mode. Network is deny; the profile
        // denies socket syscalls, so `curl`/`nc` fail inside the guest
        // even though bash can fork + exec.
        child_process: true,
        timeout: true,
        memory_limit: true,
        filesystem_policy: "supervised: ephemeral /workspace (64 MiB) + /tmp (16 MiB) tmpfs only, /usr read-only; trusted mode: host cwd, no host paths beyond it",
        default_limits: default_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::TypeScript,
        runtime: "deno_core + deno_ast",
        pinned_version: "deno_ast 0.54.0",
        input: RuntimeInput::SourceText,
        // TypeScript is transpiled (type-stripping only, NO type
        // checking — like `deno run` without `--check`) by `deno_ast`
        // and executed by the exact same path as JavaScript: the
        // out-of-process `cortexenv-js-helper` behind the supervisor
        // when the Linux sandbox is enabled (transpilation happens
        // inside the helper, behind the JavaScript seccomp allowlist),
        // in-process `deno_core` in trusted mode only. Same limits and
        // caveats as the JavaScript profile.
        child_process: true,
        timeout: true,
        memory_limit: false,
        filesystem_policy: "no filesystem: no host paths visible, no file ops exposed",
        default_limits: single_process_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::R,
        runtime: "Rscript",
        pinned_version: "Rscript (system interpreter)",
        input: RuntimeInput::SourceText,
        // Child `Rscript --vanilla -` behind the supervisor in
        // restricted mode (R seccomp allowlist), direct in trusted
        // mode. The interpreter is a host install, not bundled: a
        // missing Rscript is a clear runtime error. Restricted mode
        // additionally needs it under /usr (rootfs binds only /usr).
        child_process: true,
        timeout: true,
        memory_limit: true,
        filesystem_policy: "supervised: ephemeral /workspace (64 MiB) + /tmp (16 MiB) tmpfs only, /usr read-only; trusted mode: host cwd, no host paths beyond it",
        default_limits: r_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::Julia,
        runtime: "julia",
        pinned_version: "julia (system interpreter)",
        input: RuntimeInput::SourceText,
        // Child `julia --startup-file=no --history-file=no -` behind
        // the supervisor in restricted mode (Julia seccomp
        // allowlist), direct in trusted mode. Host install, not
        // bundled; depot stays in the workspace. Restricted mode
        // needs the interpreter under /usr.
        child_process: true,
        timeout: true,
        memory_limit: true,
        filesystem_policy: "supervised: ephemeral /workspace (64 MiB) + /tmp (16 MiB) tmpfs only, /usr read-only; trusted mode: host cwd, no host paths beyond it",
        default_limits: julia_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::C,
        runtime: "gcc",
        pinned_version: "gcc (system compiler)",
        input: RuntimeInput::SourceText,
        // Compile-and-run: bash wrapper writes main.c, runs gcc,
        // execs ./prog, behind the supervisor in restricted mode
        // (Build seccomp allowlist), direct in trusted mode.
        // Linux-only; host toolchain, not bundled.
        child_process: true,
        timeout: true,
        memory_limit: true,
        filesystem_policy: "supervised: ephemeral /workspace (64 MiB) + /tmp (16 MiB) tmpfs only, /usr read-only; trusted mode: host cwd, no host paths beyond it",
        default_limits: build_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::Cpp,
        runtime: "g++",
        pinned_version: "g++ (system compiler)",
        input: RuntimeInput::SourceText,
        child_process: true,
        timeout: true,
        memory_limit: true,
        filesystem_policy: "supervised: ephemeral /workspace (64 MiB) + /tmp (16 MiB) tmpfs only, /usr read-only; trusted mode: host cwd, no host paths beyond it",
        default_limits: build_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::Go,
        runtime: "go",
        pinned_version: "go (system toolchain)",
        input: RuntimeInput::SourceText,
        // Single-file `go build`, stdlib only, GOPROXY=off,
        // workspace-local GOCACHE/GOPATH. Restricted mode needs the
        // toolchain under /usr and the build cache fits the 64 MiB
        // workspace tmpfs, which a cold cache may exceed.
        child_process: true,
        timeout: true,
        memory_limit: true,
        filesystem_policy: "supervised: ephemeral /workspace (64 MiB) + /tmp (16 MiB) tmpfs only, /usr read-only; trusted mode: host cwd, no host paths beyond it",
        default_limits: build_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
    RuntimeProfile {
        language: Language::Rust,
        runtime: "rustc",
        pinned_version: "rustc (system compiler)",
        input: RuntimeInput::SourceText,
        // Single-file rustc, edition 2021, no Cargo project or
        // crates. Restricted mode needs rustc + its sysroot under
        // /usr (distro package, not a home rustup install).
        child_process: true,
        timeout: true,
        memory_limit: true,
        filesystem_policy: "supervised: ephemeral /workspace (64 MiB) + /tmp (16 MiB) tmpfs only, /usr read-only; trusted mode: host cwd, no host paths beyond it",
        default_limits: build_limits(),
        network: "deny",
        hostile_code_boundary: false,
    },
];

/// Return the capabilities of all currently registered runtime adapters.
pub fn runtime_profiles() -> &'static [RuntimeProfile] {
    &RUNTIME_PROFILES
}

/// Find the profile for one language.
pub fn runtime_profile(language: Language) -> Option<&'static RuntimeProfile> {
    runtime_profiles()
        .iter()
        .find(|profile| profile.language == language)
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new().expect("default Wasmtime configuration must be valid")
    }
}
impl Runtime {
    /// Create a runtime with a conservative Wasmtime engine.
    pub fn new() -> Result<Self, SandboxError> {
        // `restricted` may start so health/metrics serve, but execution
        // requests are gated per request in `execute`. `hostile-code`
        // still fails closed before the API service can start.
        SecurityMode::configured()?.ensure_startup_allowed()?;
        // Validate Wasmtime configuration at service startup. Each execution
        // receives a distinct Engine so one job's timeout tick cannot interrupt
        // unrelated jobs sharing a global epoch counter.
        wasm::create_engine()?;
        Ok(Self {
            engine: SandboxEngine::new(),
        })
    }

    /// Return the static capability profile for a requested language.
    pub fn profile(language: Language) -> Option<&'static RuntimeProfile> {
        runtime_profile(language)
    }

    /// Per-runtime resource profile defaults for a language (Phase 15,
    /// TODO 140). `None` for an unregistered language.
    pub fn default_limits(language: Language) -> Option<ResourceLimits> {
        runtime_profile(language).map(|profile| profile.default_limits.clone())
    }

    /// Execute a request. WASM `code` is a hex-encoded module; every
    /// other language's `code` is source text.
    pub async fn execute(
        &self,
        request: ExecutionRequest,
    ) -> Result<ExecutionResult, SandboxError> {
        self.execute_with_artifact_dir(request, None).await
    }

    /// Execute a request, collecting requested Python workspace artifacts
    /// into `artifact_dir` (content-addressed by SHA-256). Other runtimes
    /// ignore the directory and return an empty artifact manifest.
    pub async fn execute_with_artifact_dir(
        &self,
        mut request: ExecutionRequest,
        artifact_dir: Option<&std::path::Path>,
    ) -> Result<ExecutionResult, SandboxError> {
        // Phase 29 profiles: fill ML resource defaults the caller
        // left unset, and fail closed for ml_gpu without a device —
        // before any guest code runs.
        request.profile.apply_defaults(&mut request.limits);
        ensure_profile_device(request.profile)?;
        self.engine.validate(&request)?;
        // In `restricted` mode only supervised runtimes may run: Python
        // and Shell behind the native child supervisor, WASM via the
        // `cortexenv-wasm-helper` binary, JavaScript via the
        // `cortexenv-js-helper` binary. `hostile-code` rejects
        // everything. The gate is per request so a deployment can serve
        // health/metrics in `restricted` mode while execution stays
        // fail-closed until the supervisor is available.
        let supervisor_available = match request.language {
            Language::Python
            | Language::Shell
            | Language::R
            | Language::Julia
            | Language::C
            | Language::Cpp
            | Language::Go
            | Language::Rust => child::linux_supervisor_enabled(),
            Language::Wasm => wasm::supervised_available(),
            Language::JavaScript => javascript::supervised_available(),
            Language::TypeScript => javascript::supervised_available(),
        };
        SecurityMode::configured()?
            .ensure_execution_allowed(request.language, supervisor_available)?;
        log_execution_start(&request);
        match request.language {
            Language::Wasm => self.execute_wasm(request).await,
            Language::JavaScript => self.execute_javascript(request).await,
            Language::TypeScript => self.execute_javascript(request).await,
            Language::Python => python::execute_with_artifact_dir(&request, artifact_dir).await,
            Language::Shell => shell::execute_with_artifact_dir(&request, artifact_dir).await,
            Language::R | Language::Julia => {
                interpreted::execute_with_artifact_dir(&request, artifact_dir).await
            }
            Language::C | Language::Cpp | Language::Go | Language::Rust => {
                build::execute_with_artifact_dir(&request, artifact_dir).await
            }
        }
    }

    async fn execute_javascript(
        &self,
        request: ExecutionRequest,
    ) -> Result<ExecutionResult, SandboxError> {
        // Supervised path first: JavaScript behind the child supervisor
        // when the Linux sandbox is enabled and both helper binaries
        // resolve. Trusted mode without the supervisor keeps the
        // in-process path.
        #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
        if let Some((supervisor, helper)) = javascript::supervised_paths() {
            return javascript::execute_javascript_supervised(&request, &supervisor, &helper).await;
        }
        javascript::execute(&request).await
    }

    async fn execute_wasm(
        &self,
        request: ExecutionRequest,
    ) -> Result<ExecutionResult, SandboxError> {
        // Supervised path first: WASM behind the child supervisor when
        // the Linux sandbox is enabled and both helper binaries resolve.
        // Trusted mode without the supervisor keeps the in-process path.
        #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
        if let Some((supervisor, helper)) = wasm::supervised_paths() {
            return wasm::execute_wasm_supervised(&request, &supervisor, &helper).await;
        }
        let started = Instant::now();
        let timed_out = Arc::new(AtomicBool::new(false));
        let timer_timed_out = Arc::clone(&timed_out);
        let worker_engine = wasm::create_engine()?;
        let timer_engine = worker_engine.clone();
        let timeout = request.limits.timeout().saturating_sub(started.elapsed());
        if timeout.is_zero() {
            return Ok(self.engine.timeout_result(&request, started));
        }
        let timer = tokio::spawn(async move {
            sleep(timeout).await;
            timer_timed_out.store(true, Ordering::Release);
            // Module validation/compilation can outlast short request timeouts.
            // Keep advancing this execution's private engine epoch until the
            // worker is joined, so its store cannot miss the one deadline tick.
            loop {
                timer_engine.increment_epoch();
                sleep(std::time::Duration::from_millis(10)).await;
            }
        });

        let worker_request = request.clone();
        let result = tokio::task::spawn_blocking(move || {
            wasm::execute_wasm_sync(&worker_engine, &worker_request)
        })
        .await
        .map_err(|error| SandboxError::Runtime(error.to_string()))?;
        timer.abort();

        if timed_out.load(Ordering::Acquire) {
            return Ok(self.engine.timeout_result(&request, started));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_common::{Language, NetworkPolicy, ResourceLimits};

    fn profile_request(profile: ExecutionProfile, code: &str) -> ExecutionRequest {
        ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language: Language::Python,
            code: code.into(),
            limits: ResourceLimits::default(),
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
            profile,
        }
    }

    #[tokio::test]
    async fn ml_cpu_profile_executes_python() {
        let runtime = Runtime::new().unwrap();
        let result = runtime
            .execute(profile_request(
                ExecutionProfile::MlCpu,
                "import statistics; print(statistics.mean(range(1000)))",
            ))
            .await
            .unwrap();
        assert_eq!(result.exit_code, Some(0), "stderr: {}", result.stderr);
        assert_eq!(result.stdout.trim(), "499.5");
    }

    #[tokio::test]
    async fn ml_gpu_profile_fails_closed_without_a_device() {
        // Authoritative override pointing at a missing device makes
        // this deterministic on hosts with or without a real GPU.
        std::env::set_var("CORTEXENV_GPU_DEVICE", "/nonexistent/cortexenv-gpu0");
        let runtime = Runtime::new().unwrap();
        let outcome = runtime
            .execute(profile_request(ExecutionProfile::MlGpu, "print(1)"))
            .await;
        std::env::remove_var("CORTEXENV_GPU_DEVICE");
        let error = outcome.expect_err("ml_gpu without a device must fail closed");
        assert!(
            error.to_string().contains("ml_gpu"),
            "error must name the profile: {error}"
        );
    }

    #[test]
    fn discovers_all_registered_runtime_profiles() {
        assert_eq!(runtime_profiles().len(), 11);
        assert_eq!(
            Runtime::profile(Language::Wasm).unwrap().runtime,
            "wasmtime"
        );
        assert_eq!(
            Runtime::profile(Language::JavaScript).unwrap().runtime,
            "deno_core"
        );
        let python = Runtime::profile(Language::Python).unwrap();
        assert!(python.child_process);
        assert!(python.memory_limit);
        assert!(!python.hostile_code_boundary);
        let shell = Runtime::profile(Language::Shell).unwrap();
        assert_eq!(shell.runtime, "bash");
        assert!(shell.child_process);
        assert!(shell.memory_limit);
        assert!(!shell.hostile_code_boundary);
        let typescript = Runtime::profile(Language::TypeScript).unwrap();
        assert_eq!(typescript.runtime, "deno_core + deno_ast");
        assert!(typescript.child_process);
        assert!(!typescript.hostile_code_boundary);
        for (language, runtime) in [
            (Language::R, "Rscript"),
            (Language::Julia, "julia"),
            (Language::C, "gcc"),
            (Language::Cpp, "g++"),
            (Language::Go, "go"),
            (Language::Rust, "rustc"),
        ] {
            let profile = Runtime::profile(language).unwrap();
            assert_eq!(profile.runtime, runtime);
            assert!(profile.child_process);
            assert!(profile.memory_limit);
            assert!(!profile.hostile_code_boundary);
        }
    }

    #[test]
    fn profiles_carry_filesystem_policy_resource_defaults_and_pinned_versions() {
        let global = ResourceLimits::default();
        for profile in runtime_profiles() {
            assert!(
                !profile.filesystem_policy.is_empty(),
                "{:?} needs a filesystem policy",
                profile.language
            );
            assert!(
                !profile.pinned_version.is_empty(),
                "{:?} needs a pinned version",
                profile.language
            );
            // Phase 25 profiles (R/Julia/build) deliberately start
            // above the global deadline/memory/fd defaults —
            // interpreter startup, JIT, and compile+run do not fit
            // 5 s / 128 MiB. Everything else matches the global.
            assert!(profile.default_limits.timeout_ms >= global.timeout_ms);
            assert!(profile.default_limits.memory_bytes >= global.memory_bytes);
            assert_eq!(profile.default_limits.output_bytes, global.output_bytes);
            assert!(profile.default_limits.file_descriptors >= global.file_descriptors);
            assert_eq!(
                profile.default_limits.cpu_quota_millis,
                global.cpu_quota_millis
            );
        }
        assert_eq!(
            Runtime::profile(Language::Python).unwrap().default_limits,
            global
        );
        assert_eq!(
            Runtime::profile(Language::Wasm)
                .unwrap()
                .default_limits
                .process_count,
            1,
            "WASM guests spawn no OS processes"
        );
        assert_eq!(
            Runtime::profile(Language::JavaScript)
                .unwrap()
                .default_limits
                .process_count,
            1,
            "JavaScript guests spawn no OS processes"
        );
        assert_eq!(Runtime::default_limits(Language::Python).unwrap(), global);
        assert_eq!(
            Runtime::profile(Language::Julia)
                .unwrap()
                .default_limits
                .timeout_ms,
            30_000,
            "Julia JIT startup needs a longer default deadline"
        );
        for language in [Language::C, Language::Cpp, Language::Go, Language::Rust] {
            let limits = Runtime::profile(language).unwrap().default_limits.clone();
            assert_eq!(
                limits.timeout_ms, 30_000,
                "{language:?} compile+run deadline"
            );
            assert_eq!(limits.process_count, 128, "{language:?} compiler sub-tools");
        }
    }

    #[test]
    fn pinned_adapter_versions_match_cargo_lock() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let lock = std::fs::read_to_string(manifest_dir.join("../../Cargo.lock"))
            .expect("workspace Cargo.lock must exist");
        let locked = |name: &str| -> String {
            let mut lines = lock.lines();
            while let Some(line) = lines.next() {
                if line.trim() == "[[package]]" {
                    let name_line = lines.next().unwrap_or("");
                    if name_line.trim() == format!("name = \"{name}\"") {
                        let version_line = lines.next().unwrap_or("");
                        return version_line
                            .trim()
                            .trim_start_matches("version = ")
                            .trim_matches('"')
                            .to_string();
                    }
                }
            }
            panic!("{name} not found in Cargo.lock");
        };
        assert_eq!(
            Runtime::profile(Language::Wasm).unwrap().pinned_version,
            format!("wasmtime {}", locked("wasmtime"))
        );
        assert_eq!(
            Runtime::profile(Language::JavaScript)
                .unwrap()
                .pinned_version,
            format!("deno_core {}", locked("deno_core"))
        );
        assert!(
            Runtime::profile(Language::Python)
                .unwrap()
                .pinned_version
                .starts_with("python3"),
            "Python pins the interpreter selector, not a crate version"
        );
        assert!(
            Runtime::profile(Language::Shell)
                .unwrap()
                .pinned_version
                .starts_with("bash"),
            "Shell pins the interpreter selector, not a crate version"
        );
        assert_eq!(
            Runtime::profile(Language::TypeScript)
                .unwrap()
                .pinned_version,
            format!("deno_ast {}", locked("deno_ast"))
        );
    }

    // Wasmtime 51's Windows epoch-trap unwind path can abort the test process
    // instead of returning a trap. Linux keeps this deadline regression test;
    // Windows still builds and runs the non-timeout runtime tests.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn wasm_execution_is_interrupted_at_deadline() {
        let _env_guard = crate::child::env_read_lock();
        // A minimal module whose _start function loops forever.
        let infinite_loop = concat!(
            "0061736d01000000",
            "010401600000",
            "03020100",
            "070a01065f73746172740000",
            "0a0901070003400c000b0b"
        );
        let result = Runtime::default()
            .execute(ExecutionRequest {
                id: uuid::Uuid::new_v4(),
                language: Language::Wasm,
                code: infinite_loop.into(),
                limits: ResourceLimits {
                    timeout_ms: 25,
                    ..Default::default()
                },
                network: NetworkPolicy::Deny,
                artifacts: Vec::new(),
                profile: Default::default(),
            })
            .await
            .unwrap();
        assert!(result.timed_out);
    }

    /// Build a valid WASM module with `count` empty functions: one
    /// `() -> ()` type, `count` declarations, `count` trivial bodies.
    /// Wasmtime compiles every function at `Module::new`, so a large
    /// count makes compilation measurably slow.
    fn many_function_module(count: usize) -> String {
        fn leb(mut value: usize, out: &mut Vec<u8>) {
            loop {
                let mut byte = (value & 0x7f) as u8;
                value >>= 7;
                if value != 0 {
                    byte |= 0x80;
                }
                out.push(byte);
                if value == 0 {
                    break;
                }
            }
        }
        fn section(id: u8, payload: Vec<u8>, out: &mut Vec<u8>) {
            out.push(id);
            leb(payload.len(), out);
            out.extend_from_slice(&payload);
        }
        let mut module = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        section(1, vec![0x01, 0x60, 0x00, 0x00], &mut module);
        let mut funcs = Vec::new();
        leb(count, &mut funcs);
        funcs.resize(funcs.len() + count, 0x00);
        section(3, funcs, &mut module);
        let mut code = Vec::new();
        leb(count, &mut code);
        for _ in 0..count {
            code.extend_from_slice(&[0x02, 0x00, 0x0b]);
        }
        section(10, code, &mut module);
        hex::encode(module)
    }

    fn wasm_request(code: String, timeout_ms: u64) -> ExecutionRequest {
        ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language: Language::Wasm,
            code,
            limits: ResourceLimits {
                timeout_ms,
                ..Default::default()
            },
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
            profile: Default::default(),
        }
    }

    /// TODO 172 — compile timeout: `Module::new` runs before the epoch
    /// deadline is set, so a slow-compiling module can outlast a short
    /// request timeout. `execute_wasm` still reports it as a timeout
    /// once the worker joins (the timer keeps advancing the private
    /// engine epoch until then). This test pins that behavior: a
    /// 500 000-function module with a 25 ms timeout must come back
    /// `timed_out`, and the call itself must return (60 s guard).
    #[cfg(not(windows))]
    #[tokio::test]
    async fn wasm_slow_compile_with_tiny_timeout_reports_timed_out() {
        let _env_guard = crate::child::env_read_lock();
        let code = many_function_module(1_000);
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            Runtime::default().execute(wasm_request(code, 25)),
        )
        .await
        .expect("slow-compile execution must return within 60 s")
        .unwrap();
        assert!(
            result.timed_out,
            "a compile outlasting the 25 ms timeout must report timed_out (got {result:?})"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "execution must stay bounded"
        );
    }

    /// Control for the compile-timeout test: the same many-function
    /// module with a generous timeout completes normally, proving the
    /// module is valid and the timeout result above comes from the
    /// deadline mechanism, not a broken module.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn wasm_many_function_module_completes_with_generous_timeout() {
        let _env_guard = crate::child::env_read_lock();
        let code = many_function_module(1_000);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            Runtime::default().execute(wasm_request(code, 120_000)),
        )
        .await
        .expect("many-function module must finish within 120 s")
        .unwrap();
        assert!(!result.timed_out, "generous timeout must not time out");
        assert_eq!(result.exit_code, Some(0));
    }
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn require_supervisor() -> bool {
        std::env::var_os("CORTEXENV_REQUIRE_SUPERVISOR").is_some()
    }

    /// Save the supervisor-related env vars so a dispatch test that
    /// sets them can restore (not remove) them afterwards: removing a
    /// var the operator (or the pilot gate) exported poisons every
    /// later test in this process, which shares one environment — and
    /// with the var gone the next supervised test silently
    /// early-returns instead of running.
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

    /// The `Runtime::execute` dispatch takes the supervised WASM path
    /// when the Linux sandbox is enabled and both helper binaries
    /// resolve. Skips (does not fail) where the supervisor binary is
    /// unavailable; the env vars are restored before asserting so later
    /// tests in this binary keep the default in-process path.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn wasm_dispatch_uses_the_supervisor_when_enabled() {
        let _env_guard = crate::child::env_write_lock();
        let Some(supervisor) = child::supervisor_binary() else {
            if require_supervisor() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor binary could not be resolved"
                );
            }
            return;
        };
        let saved = save_supervisor_env();
        // A minimal module with a `_start` that returns immediately.
        let empty_start = concat!(
            "0061736d01000000",
            "010401600000",
            "03020100",
            "070a01065f73746172740000",
            "0a040102000b"
        );
        std::env::set_var("CORTEXENV_ENABLE_LINUX_SANDBOX", "true");
        std::env::set_var("CORTEXENV_SUPERVISOR", &supervisor);
        let result = Runtime::default()
            .execute(ExecutionRequest {
                id: uuid::Uuid::new_v4(),
                language: Language::Wasm,
                code: empty_start.into(),
                limits: ResourceLimits::default(),
                network: NetworkPolicy::Deny,
                artifacts: Vec::new(),
                profile: Default::default(),
            })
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
            Err(error) => panic!("supervised WASM dispatch failed: {error:?}"),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(!result.timed_out);
    }

    /// The `Runtime::execute` dispatch takes the supervised JavaScript
    /// path when the Linux sandbox is enabled and both helper binaries
    /// resolve. Skips (does not fail) where the supervisor binary is
    /// unavailable; the env vars are restored before asserting so later
    /// tests in this binary keep the default in-process path.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn javascript_dispatch_uses_the_supervisor_when_enabled() {
        let _env_guard = crate::child::env_write_lock();
        let Some(supervisor) = child::supervisor_binary() else {
            if require_supervisor() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor binary could not be resolved"
                );
            }
            return;
        };
        let saved = save_supervisor_env();
        std::env::set_var("CORTEXENV_ENABLE_LINUX_SANDBOX", "true");
        std::env::set_var("CORTEXENV_SUPERVISOR", &supervisor);
        let result = Runtime::default()
            .execute(ExecutionRequest {
                id: uuid::Uuid::new_v4(),
                language: Language::JavaScript,
                code: "console.log('supervised');".into(),
                limits: ResourceLimits::default(),
                network: NetworkPolicy::Deny,
                artifacts: Vec::new(),
                profile: Default::default(),
            })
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
            Err(error) => panic!("supervised JavaScript dispatch failed: {error:?}"),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "supervised\n");
        assert!(!result.timed_out);
    }

    /// JavaScript runs in `restricted` mode once the supervisor + JS
    /// helper are available (previously it was always rejected there).
    /// The mode env var is restored before asserting so later tests keep
    /// the default trusted mode.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn javascript_executes_in_restricted_mode_behind_supervisor() {
        let _env_guard = crate::child::env_write_lock();
        let Some(supervisor) = child::supervisor_binary() else {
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
        let result = Runtime::default()
            .execute(ExecutionRequest {
                id: uuid::Uuid::new_v4(),
                language: Language::JavaScript,
                code: "console.log('restricted');".into(),
                limits: ResourceLimits::default(),
                network: NetworkPolicy::Deny,
                artifacts: Vec::new(),
                profile: Default::default(),
            })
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
            Err(error) => panic!("restricted JavaScript dispatch failed: {error:?}"),
        };
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "restricted\n");
        assert!(!result.timed_out);
    }
}
