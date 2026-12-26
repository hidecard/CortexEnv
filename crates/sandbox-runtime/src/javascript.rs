//! JavaScript (and TypeScript, transpiled) execution with a
//! deliberately minimal `deno_core` runtime.
//!
//! TypeScript requests are transpiled to JavaScript with `deno_ast`
//! (type-stripping only — no type checking, like `deno run` without
//! `--check`) and then run through the exact same isolate/helper path
//! as JavaScript. In the supervised path the transpilation happens
//! inside `cortexenv-js-helper`, behind the JavaScript seccomp
//! allowlist, so untrusted TypeScript is never parsed in the API
//! process; only the trusted in-process path transpiles here.
//!
//! This runtime installs only a small console-capture op and disables the
//! built-in direct-print op; it does not install Deno filesystem, network, or
//! process APIs. V8 execution is terminated at the wall-clock deadline, but
//! this is not OS-level isolation and this adapter does not enforce the
//! request's memory, process-count, or descriptor limits.
//! Promise/event-loop work is not driven after the source script returns.
use deno_core::{op2, JsRuntime, RuntimeOptions};
use sandbox_common::{ExecutionRequest, ExecutionResult, NetworkPolicy, SandboxError};
use serde::{Deserialize, Serialize};
/// `Path`/`PathBuf` are only used by the Linux-gated supervised path
/// (helper resolution); gating the import keeps the Windows build
/// warning-free (Phase 20, CI run 48542147341).
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
use std::path::{Path, PathBuf};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};
use tokio::{sync::oneshot, time::sleep};

/// One-time V8/snapshot initialization.
///
/// Creating two `deno_core` isolates concurrently on threads that have
/// never created one segfaults (SIGSEGV) in this VM — reproduced with
/// bare isolates, no adapter involved. Creating one isolate first (on
/// any thread) makes later concurrent creation safe: the fault is a
/// one-time lazy initialization race in the V8 snapshot/platform setup,
/// not in concurrent execution itself. This `Once` forces that first
/// creation, under a lock, before any execution's own isolate is built.
/// Without it, concurrent JavaScript executions crash the process; with
/// it, the previously-ignored `concurrent_javascript_busy_loops` test
/// passes. See `concurrent_isolates_are_safe_after_one_time_init`.
static JS_RUNTIME_INIT: std::sync::Once = std::sync::Once::new();

/// Create and drop one throwaway isolate so the V8 platform and the
/// shared snapshot are initialized exactly once, before any concurrent
/// isolate creation can race on them.
fn ensure_js_initialized() {
    JS_RUNTIME_INIT.call_once(|| {
        let mut warmup = JsRuntime::new(RuntimeOptions::default());
        let _ = warmup.execute_script("<sandbox-init>", "1;");
    });
}

#[derive(Clone)]
struct OutputCapture {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    limit: usize,
}

impl OutputCapture {
    fn new(limit: usize) -> Self {
        Self {
            stdout: Vec::new(),
            stderr: Vec::new(),
            limit,
        }
    }

    fn push(&mut self, stream: &str, text: &str) {
        let destination = match stream {
            "stdout" => &mut self.stdout,
            "stderr" => &mut self.stderr,
            _ => return,
        };
        let remaining = self.limit.saturating_sub(destination.len());
        let mut count = text.len().min(remaining);
        while !text.is_char_boundary(count) {
            count -= 1;
        }
        destination.extend_from_slice(&text.as_bytes()[..count]);
    }

    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

#[op2(fast)]
fn op_capture_output(
    #[state] output: &mut OutputCapture,
    #[string] stream: &str,
    #[string] text: &str,
) {
    output.push(stream, text);
}

deno_core::extension!(sandbox_javascript, ops = [op_capture_output]);

/// Transpile TypeScript source to JavaScript (type-stripping only, no
/// type checking). The helper binary carries an identical copy: it
/// deliberately does not depend on this crate.
pub(crate) fn transpile_typescript(source: &str) -> Result<String, String> {
    let parsed = deno_ast::parse_module(deno_ast::ParseParams {
        specifier: deno_ast::ModuleSpecifier::parse("file:///sandbox.ts")
            .expect("static specifier parses"),
        text: source.into(),
        media_type: deno_ast::MediaType::TypeScript,
        capture_tokens: false,
        scope_analysis: false,
        maybe_syntax: None,
    })
    .map_err(|error| format!("TypeScript parse error: {error}"))?;
    let transpiled = parsed
        .transpile(
            &deno_ast::TranspileOptions::default(),
            &deno_ast::TranspileModuleOptions::default(),
            &deno_ast::EmitOptions {
                source_map: deno_ast::SourceMapOption::None,
                ..Default::default()
            },
        )
        .map_err(|error| format!("TypeScript transpile error: {error}"))?;
    Ok(transpiled.into_source().text)
}

/// Execute JavaScript (or transpiled TypeScript) source in a
/// `deno_core` V8 isolate.
///
/// The caller is expected to validate the request before dispatch. This
/// function validates it as well so it remains safe when used directly.
pub(crate) async fn execute(request: &ExecutionRequest) -> Result<ExecutionResult, SandboxError> {
    request.validate()?;
    if request.network != NetworkPolicy::Deny {
        return Err(SandboxError::InvalidRequest(
            "the JavaScript adapter only accepts network: deny until network isolation is available"
                .into(),
        ));
    }
    let started = Instant::now();
    let timeout = request.limits.timeout();
    let mut request = request.clone();
    if request.language == sandbox_common::Language::TypeScript {
        match transpile_typescript(&request.code) {
            Ok(javascript) => request.code = javascript,
            // A TypeScript syntax error is a guest failure (exit 1),
            // exactly like a JavaScript syntax error from the isolate.
            Err(message) => {
                return Ok(ExecutionResult {
                    id: request.id,
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: format!("{message}\n"),
                    timed_out: false,
                    duration_ms: started.elapsed().as_millis(),
                    completed_at: chrono::Utc::now(),
                    artifacts: Vec::new(),
                });
            }
        }
    }
    let timed_out = Arc::new(AtomicBool::new(false));
    let timer_timed_out = Arc::clone(&timed_out);
    let (handle_tx, handle_rx) = oneshot::channel::<deno_core::v8::IsolateHandle>();

    // A timeout around the JoinHandle alone would leave synchronous JavaScript
    // running in the blocking pool. Instead, request V8 termination and always
    // join that worker before returning.
    let timer = tokio::spawn(async move {
        sleep(timeout).await;
        if let Ok(isolate_handle) = handle_rx.await {
            timer_timed_out.store(true, Ordering::Release);
            let _ = isolate_handle.terminate_execution();
        }
    });

    let worker_timed_out = Arc::clone(&timed_out);
    let worker = tokio::task::spawn_blocking(move || {
        execute_sync(&request, started, handle_tx, worker_timed_out)
    });
    let result = worker
        .await
        .map_err(|error| SandboxError::Runtime(error.to_string()))?;
    timer.abort();
    result
}

/// Result object the JS helper writes to stdout (mirrors
/// `sandbox-js-helper::HelperResult`; kept in sync by the supervised
/// tests, not shared code — the helper is a separate binary).
#[derive(Debug, Deserialize)]
struct HelperResult {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
    #[allow(dead_code)]
    duration_ms: u128,
    error: Option<String>,
}

/// Request object written to the JS helper's stdin.
#[derive(Debug, Serialize)]
struct HelperRequest {
    code: String,
    timeout_ms: u64,
    output_bytes: usize,
    /// Transpile `code` from TypeScript inside the helper (behind the
    /// JavaScript seccomp allowlist) before running it.
    typescript: bool,
}

/// Supervisor + helper paths for the out-of-process JavaScript path,
/// when the Linux sandbox is enabled and both binaries can be located.
/// `None` means the supervised path is unavailable and the caller must
/// fail closed (restricted mode) or fall back to the in-process adapter
/// (trusted mode only).
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) fn supervised_paths() -> Option<(PathBuf, PathBuf)> {
    if !crate::child::linux_supervisor_enabled() {
        return None;
    }
    let supervisor = crate::child::supervisor_binary()?;
    let helper = resolve_js_helper_binary(&supervisor)?;
    Some((supervisor, helper))
}

/// Whether the supervised JavaScript path is available for `restricted` mode.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) fn supervised_available() -> bool {
    supervised_paths().is_some()
}

#[cfg(not(all(target_os = "linux", not(target_env = "uclibc"))))]
pub(crate) fn supervised_available() -> bool {
    false
}

/// Locate the `cortexenv-js-helper` binary (see
/// `crate::supervised::resolve_helper_binary` for the search order).
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
fn resolve_js_helper_binary(supervisor: &Path) -> Option<PathBuf> {
    crate::supervised::resolve_helper_binary(
        supervisor,
        "CORTEXENV_JS_HELPER",
        "cortexenv-js-helper",
    )
}

/// Execute a JavaScript request out-of-process: the supervisor forks the
/// helper into fresh namespaces behind the JavaScript seccomp allowlist,
/// the helper runs the script in a `deno_core` isolate and returns one
/// JSON result on stdout. The spawn/drain/timeout/group-kill sequence
/// lives in `crate::supervised::run_supervised`; this function only
/// maps the helper's result object onto an `ExecutionResult`.
///
/// The helper's deadline timer is the request timeout; the runtime only
/// kills the supervisor process group after the timeout plus slack, so
/// a looping script is normally reported as a structured timeout by the
/// helper itself. A supervisor exit 77 (isolation unavailable before
/// exec) fails closed as `SandboxError::Isolation`; a script exception
/// is `exit_code: 1`, exactly like the in-process adapter.
#[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
pub(crate) async fn execute_javascript_supervised(
    request: &ExecutionRequest,
    supervisor: &Path,
    helper: &Path,
) -> Result<ExecutionResult, SandboxError> {
    use crate::supervised::SupervisedRun;

    let started = Instant::now();
    let limits = request.limits.clone();
    let helper_request = HelperRequest {
        code: request.code.clone(),
        timeout_ms: limits.timeout_ms,
        output_bytes: limits.output_bytes,
        typescript: request.language == sandbox_common::Language::TypeScript,
    };
    let helper_input = serde_json::to_string(&helper_request).map_err(|error| {
        SandboxError::Runtime(format!("could not encode JavaScript request: {error}"))
    })?;
    // The helper's result JSON carries both console streams, each
    // bounded by `output_bytes`, plus JSON overhead.
    let stdout_cap = limits
        .output_bytes
        .saturating_mul(2)
        .saturating_add(64 * 1024);
    let run = crate::supervised::run_supervised(
        request,
        supervisor,
        helper,
        "javascript",
        helper_input,
        stdout_cap,
    )
    .await?;
    let (stdout_bytes, stderr) = match run {
        SupervisedRun::TimedOut => {
            // Outer timeout: the helper never reported (hung past its own
            // deadline). The group is dead; report a timeout.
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
        SupervisedRun::Finished { stdout, stderr, .. } => (stdout, stderr),
    };
    let helper_result: HelperResult = serde_json::from_slice(&stdout_bytes).map_err(|error| {
        SandboxError::Runtime(format!(
            "JavaScript helper returned unparseable output: {error}; stdout: {}",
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
            stdout: helper_result.stdout,
            stderr: helper_result.stderr,
            timed_out: true,
            duration_ms: started.elapsed().as_millis(),
            completed_at: chrono::Utc::now(),
            artifacts: Vec::new(),
        });
    }
    if let Some(error) = helper_result.error {
        return Err(SandboxError::Runtime(error));
    }
    // The supervisor's stderr is helper diagnostics; the guest's own
    // stderr travels inside the result object.
    let _ = stderr;
    Ok(ExecutionResult {
        id: request.id,
        exit_code: helper_result.exit_code,
        stdout: helper_result.stdout,
        stderr: helper_result.stderr,
        timed_out: false,
        duration_ms: started.elapsed().as_millis(),
        completed_at: chrono::Utc::now(),
        artifacts: Vec::new(),
    })
}

fn execute_sync(
    request: &ExecutionRequest,
    started: Instant,
    handle_tx: oneshot::Sender<deno_core::v8::IsolateHandle>,
    timed_out: Arc<AtomicBool>,
) -> Result<ExecutionResult, SandboxError> {
    let mut extension = sandbox_javascript::init_ops_and_esm();
    extension.middleware_fn = Some(Box::new(|op| match op.name {
        "op_print" => op.disable(),
        _ => op,
    }));
    // Initialize the V8 platform/snapshot once (see JS_RUNTIME_INIT):
    // the first isolate creation must not race with another thread's.
    ensure_js_initialized();
    let mut runtime = JsRuntime::new(RuntimeOptions {
        extensions: vec![extension],
        ..Default::default()
    });
    runtime
        .op_state()
        .borrow_mut()
        .put(OutputCapture::new(request.limits.output_bytes));

    let isolate_handle = runtime.v8_isolate().thread_safe_handle();
    // If the async caller disappeared, there is no deadline request to service.
    let _ = handle_tx.send(isolate_handle);

    let bootstrap_result = runtime.execute_script(
        "<sandbox-console>",
        r#"
            globalThis.console = Object.freeze({
              log: (...values) => Deno.core.ops.op_capture_output("stdout", values.map(String).join(" ") + "\n"),
              info: (...values) => Deno.core.ops.op_capture_output("stdout", values.map(String).join(" ") + "\n"),
              debug: (...values) => Deno.core.ops.op_capture_output("stdout", values.map(String).join(" ") + "\n"),
              warn: (...values) => Deno.core.ops.op_capture_output("stderr", values.map(String).join(" ") + "\n"),
              error: (...values) => Deno.core.ops.op_capture_output("stderr", values.map(String).join(" ") + "\n")
            });
            "#,
    );

    let script_result = match bootstrap_result {
        Ok(_) if !timed_out.load(Ordering::Acquire) => {
            Some(runtime.execute_script("<sandbox-script>", request.code.clone()))
        }
        Ok(_) => None,
        Err(_) if timed_out.load(Ordering::Acquire) => None,
        Err(error) => return Err(SandboxError::Runtime(error.to_string())),
    };
    let did_time_out = timed_out.load(Ordering::Acquire);
    let mut output = runtime
        .op_state()
        .borrow()
        .borrow::<OutputCapture>()
        .clone();
    if did_time_out {
        output.push("stderr", "execution timed out\n");
    }
    let (exit_code, stderr) = if did_time_out {
        (None, output.stderr())
    } else {
        match script_result.expect("non-timeout execution must have a script result") {
            Ok(_) => (Some(0), output.stderr()),
            Err(error) => {
                output.push("stderr", &format!("{error}\n"));
                (Some(1), output.stderr())
            }
        }
    };

    Ok(ExecutionResult {
        id: request.id,
        exit_code,
        stdout: output.stdout(),
        stderr,
        timed_out: did_time_out,
        duration_ms: started.elapsed().as_millis(),
        completed_at: chrono::Utc::now(),
        artifacts: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_common::{Language, NetworkPolicy, ResourceLimits};

    fn request(code: &str, timeout_ms: u64) -> ExecutionRequest {
        ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language: Language::JavaScript,
            code: code.into(),
            limits: ResourceLimits {
                timeout_ms,
                output_bytes: 32,
                ..Default::default()
            },
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
            profile: Default::default(),
        }
    }

    fn ts_request(code: &str) -> ExecutionRequest {
        ExecutionRequest {
            language: Language::TypeScript,
            ..request(code, 1_000)
        }
    }

    #[tokio::test]
    async fn executes_typescript_after_transpiling() {
        let _env_guard = crate::child::env_read_lock();
        let result = execute(&ts_request(
            "interface Point { x: number; y: number }\n\
             const p: Point = { x: 40, y: 2 };\n\
             const add = (a: number, b: number): number => a + b;\n\
             console.log(add(p.x, p.y));",
        ))
        .await
        .unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "42\n");
        assert!(result.stderr.is_empty());
    }

    #[tokio::test]
    async fn typescript_syntax_error_is_exit_one() {
        let _env_guard = crate::child::env_read_lock();
        let result = execute(&ts_request("const x: = 3;")).await.unwrap();
        assert_eq!(result.exit_code, Some(1), "{result:?}");
        assert!(result.stderr.contains("TypeScript"), "{}", result.stderr);
        assert!(!result.timed_out);
    }

    #[test]
    fn transpile_strips_types_without_source_map() {
        let js = transpile_typescript("const n: number = 1; console.log(n);").unwrap();
        assert!(!js.contains(": number"), "{js}");
        assert!(!js.contains("sourceMappingURL"), "{js}");
        assert!(transpile_typescript("const x: = 3;").is_err());
    }

    #[tokio::test]
    async fn executes_javascript_and_captures_bounded_console_output() {
        let _env_guard = crate::child::env_read_lock();
        let result = execute(&request(
            "try { Deno.core.print('uncapped'); } catch (_) {} console.log('hello', 'world');",
            1_000,
        ))
        .await
        .unwrap();

        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout, "hello world\n");
        assert!(result.stderr.is_empty());
        assert!(!result.timed_out);
        assert!(result.duration_ms < 1_000);

        let bounded = execute(&request(
            "console.log('012345678901234567890123456789012345');",
            1_000,
        ))
        .await
        .unwrap();
        assert_eq!(bounded.stdout.len(), 32);
    }

    /// Regression: two concurrent 1s JS busy loops (the shape of the API
    /// quota test). Used to segfault (SIGSEGV) on concurrent isolate
    /// creation — a one-time V8 snapshot-init race. Fixed by the
    /// `JS_RUNTIME_INIT` warmup in `execute_sync` (see
    /// `concurrent_isolates_are_safe_after_one_time_init`); this test
    /// pins that fix.
    #[tokio::test]
    async fn concurrent_javascript_busy_loops() {
        let _env_guard = crate::child::env_read_lock();
        for _ in 0..3 {
            let code = "const until = Date.now() + 1000; while (Date.now() < until) {}";
            let req_a = request(code, 5_000);
            let req_b = request(code, 5_000);
            let (a, b) = tokio::join!(execute(&req_a), execute(&req_b));
            assert_eq!(a.unwrap().exit_code, Some(0));
            assert_eq!(b.unwrap().exit_code, Some(0));
        }
    }

    #[tokio::test]
    async fn javascript_exception_is_reported_as_failure() {
        let _env_guard = crate::child::env_read_lock();
        let result = execute(&request(
            "console.log('before'); throw new Error('broken');",
            1_000,
        ))
        .await
        .unwrap();

        assert_eq!(result.exit_code, Some(1));
        assert_eq!(result.stdout, "before\n");
        assert!(result.stderr.contains("broken"), "{}", result.stderr);
        assert!(!result.timed_out);
    }

    #[tokio::test]
    async fn infinite_loop_is_terminated_at_deadline() {
        let _env_guard = crate::child::env_read_lock();
        let result = execute(&request("for (;;) {}", 25)).await.unwrap();

        assert!(result.timed_out);
        assert_eq!(result.exit_code, None);
        assert!(result.stderr.contains("execution timed out"));
        assert!(result.duration_ms < 2_000, "worker did not stop promptly");
    }

    #[tokio::test]
    async fn rejects_network_policies_it_cannot_enforce() {
        let _env_guard = crate::child::env_read_lock();
        let mut request = request("console.log('should not run');", 1_000);
        request.network = NetworkPolicy::Loopback;
        let error = execute(&request).await.unwrap_err();
        assert!(matches!(error, SandboxError::InvalidRequest(_)));
    }

    /// Regression for the V8 init race (see `JS_RUNTIME_INIT`): the
    /// one-time warmup runs first (through the same `Once` every
    /// execution path uses — a bare warmup here could itself race a
    /// parallel test's first isolate), then two isolates are created
    /// concurrently. Without the warmup this segfaults; with it the
    /// pair is safe.
    #[test]
    fn concurrent_isolates_are_safe_after_one_time_init() {
        ensure_js_initialized();
        let run = || {
            let mut runtime = JsRuntime::new(RuntimeOptions::default());
            runtime.execute_script("<repro>", "1 + 1;").unwrap();
        };
        let a = std::thread::spawn(run);
        let b = std::thread::spawn(run);
        a.join().unwrap();
        b.join().unwrap();
    }

    /// Resolve supervisor + helper for tests, bypassing the
    /// `CORTEXENV_ENABLE_LINUX_SANDBOX` gate the way the Python
    /// supervised tests do (they pass the supervisor path explicitly).
    /// Returns `None` when either binary cannot be located.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    fn test_supervised_paths() -> Option<(PathBuf, PathBuf)> {
        let supervisor = crate::child::supervisor_binary()?;
        let helper = resolve_js_helper_binary(&supervisor)?;
        Some((supervisor, helper))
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

    /// Run JavaScript behind the supervisor when the binaries exist;
    /// skip (do not fail) where they or the kernel feature are unavailable.
    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    async fn supervised(
        code: &str,
        limits: ResourceLimits,
    ) -> Option<Result<ExecutionResult, SandboxError>> {
        let Some((supervisor, helper)) = test_supervised_paths() else {
            if require_supervisor() {
                panic!(
                    "CORTEXENV_REQUIRE_SUPERVISOR is set but the supervisor/helper binaries could not be resolved"
                );
            }
            return None;
        };
        let request = ExecutionRequest {
            id: uuid::Uuid::new_v4(),
            language: Language::JavaScript,
            code: code.into(),
            limits,
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
            profile: Default::default(),
        };
        match execute_javascript_supervised(&request, &supervisor, &helper).await {
            Ok(result) => Some(Ok(result)),
            Err(SandboxError::Isolation) => {
                if require_supervisor() {
                    panic!(
                        "CORTEXENV_REQUIRE_SUPERVISOR is set but supervised execution failed with Isolation"
                    );
                }
                eprintln!("skipping supervised test: supervisor isolation unavailable here");
                None
            }
            Err(error) => Some(Err(error)),
        }
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_javascript_executes_and_captures_output() {
        let _env_guard = crate::child::env_read_lock();
        let Some(result) =
            supervised("console.log('hello', 'world');", ResourceLimits::default()).await
        else {
            return;
        };
        let result = result.unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "hello world\n");
        assert!(!result.timed_out);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_javascript_exception_is_exit_one() {
        let _env_guard = crate::child::env_read_lock();
        let Some(result) = supervised(
            "console.log('before'); throw new Error('broken');",
            ResourceLimits::default(),
        )
        .await
        else {
            return;
        };
        let result = result.unwrap();
        assert_eq!(result.exit_code, Some(1), "{result:?}");
        assert_eq!(result.stdout, "before\n");
        assert!(result.stderr.contains("broken"), "{result:?}");
        assert!(!result.timed_out);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[tokio::test]
    async fn supervised_javascript_infinite_loop_times_out() {
        let _env_guard = crate::child::env_read_lock();
        let mut limits = ResourceLimits::default();
        limits.timeout_ms = 25;
        let Some(result) = supervised("for (;;) {}", limits).await else {
            return;
        };
        let result = result.unwrap();
        assert!(result.timed_out, "{result:?}");
        assert_eq!(result.exit_code, None);
    }

    #[cfg(all(target_os = "linux", not(target_env = "uclibc")))]
    #[test]
    fn helper_resolution_fails_closed_on_an_explicit_bad_path() {
        let saved = std::env::var_os("CORTEXENV_JS_HELPER");
        std::env::set_var(
            "CORTEXENV_JS_HELPER",
            "/definitely/missing/cortexenv-js-helper",
        );
        let supervisor = PathBuf::from("/tmp/cortexenv-supervisor");
        assert!(resolve_js_helper_binary(&supervisor).is_none());
        match saved {
            Some(value) => std::env::set_var("CORTEXENV_JS_HELPER", value),
            None => std::env::remove_var("CORTEXENV_JS_HELPER"),
        }
    }

    /// Deterministic xorshift64* PRNG (fixed seed, no extra dependency).
    fn next_random(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Seeded fuzz test: random source text must never panic the
    /// JavaScript adapter. Each input either runs (exit 0), throws
    /// (exit 1), or times out at the short deadline — all through the
    /// normal result channel. A panic, a hang past the deadline, or a
    /// process abort fails the test.
    #[tokio::test]
    async fn fuzz_random_source_is_rejected_or_timed_out() {
        let _env_guard = crate::child::env_read_lock();
        let mut state = 0x5EED_F00D_DEAD_BEEF_u64;
        for _ in 0..16 {
            let len = (next_random(&mut state) % 201) as usize;
            let code: String = (0..len)
                .map(|_| {
                    // Printable ASCII: exercises the parser, string
                    // handling, and statement parsing.
                    ((next_random(&mut state) % 95) as u8 + 32) as char
                })
                .collect();
            let result = execute(&request(&code, 25)).await;
            assert!(
                result.is_ok(),
                "random source must return a result, not fail the adapter: {code:?}"
            );
            let result = result.unwrap();
            assert!(
                result.exit_code == Some(0) || result.exit_code == Some(1) || result.timed_out,
                "unexpected outcome for random source: {result:?}"
            );
            assert!(
                result.duration_ms < 2_000,
                "random source ran past its deadline: {result:?}"
            );
        }
    }
}
