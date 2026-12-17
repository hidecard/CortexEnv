//! `cortexenv-js-helper`: single-purpose out-of-process JavaScript runner.
//!
//! The API process never runs V8 in-process for supervised executions.
//! Instead it spawns `cortexenv-supervisor`, which forks the child into
//! fresh namespaces, hardens it (mounts, rlimits, `no_new_privs`,
//! capability drop), and execs this helper. This helper then installs
//! its own JavaScript seccomp allowlist as the first thing in `main()`,
//! before reading the request: the supervisor cannot install it before
//! exec, because the JavaScript profile denies `execve` and the exec
//! itself would fail. The helper is deliberately small and single-purpose: it reads one JSON
//! request on stdin, runs one script in a `deno_core` V8 isolate with a
//! wall-clock deadline, and writes one JSON result to stdout. It installs
//! only a small console-capture op and disables the built-in direct-print
//! op; it does not install Deno filesystem, network, or process APIs.
//! The guest script cannot issue syscalls beyond what the helper binary
//! itself needs (the seccomp allowlist covers the helper, including the
//! `clone` calls V8's background threads and the timer thread need).
//!
//! IPC protocol (JSON over stdio):
//!
//! Request (stdin, one JSON object, at most 16 MiB):
//! ```json
//! {"code": "<javascript source>", "timeout_ms": 5000, "output_bytes": 65536}
//! ```
//! With `"typescript": true` the code is TypeScript: the helper
//! transpiles it to JavaScript with `deno_ast` (type-stripping only,
//! no type checking) after installing the seccomp allowlist, so
//! untrusted TypeScript is parsed inside the sandbox, never in the
//! API process. A TypeScript syntax error is a guest failure
//! (`exit_code: 1`, message in `stderr`), like a JS exception.
//!
//! Result (stdout, exactly one JSON object, one line):
//! ```json
//! {"exit_code": 0, "stdout": "", "stderr": "", "timed_out": false, "duration_ms": 12, "error": null}
//! ```
//! * `exit_code` is `0` when the script ran to completion, `1` when it
//!   threw, `null` when it timed out or failed before running — the
//!   detail is in `error`.
//! * `timed_out` is true only when the wall-clock deadline fired.
//! * `stdout`/`stderr` are the bounded console output captured from the
//!   script (each at most `output_bytes`).
//! * The helper's own process exit code is `0` whenever it produced a
//!   result object (even for a guest exception: an exception is a guest
//!   failure, not a helper failure). It exits non-zero only on a usage
//!   or IPC failure (bad request JSON, unreadable stdin, unserializable
//!   result), so the caller can fail closed instead of trusting a
//!   partial result. Diagnostics go to stderr, never stdout, so stdout
//!   stays one parseable JSON object.
//!
//! Timeout: a timer thread terminates V8 execution once the deadline
//! passes (mirroring the in-process adapter's `IsolateHandle` timer),
//! so a looping script is reported as a timeout instead of running
//! until the supervisor kills the process group. The supervisor's
//! `RLIMIT_CPU` remains the outer backstop, and `RLIMIT_AS` is the
//! memory backstop (the isolate itself enforces no memory limit, just
//! like the in-process adapter).
//!
//! The Phase 11 V8 snapshot-init race is guarded here too: production
//! creates exactly one isolate on the main thread, but the unit tests
//! call `execute` concurrently from several test threads in one
//! process. `execute` therefore runs the same one-time warmup as the
//! in-process adapter before creating its isolate (CI run 74 segfaulted
//! in these tests without it).

use deno_core::{op2, JsRuntime, RuntimeOptions};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

/// Maximum request bytes read from stdin (matches the API body cap).
const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;

/// Request the caller writes to the helper's stdin.
#[derive(Debug, Deserialize)]
struct HelperRequest {
    /// JavaScript (or, with `typescript`, TypeScript) source text.
    code: String,
    /// Wall-clock deadline in milliseconds.
    timeout_ms: u64,
    /// Per-stream console-output cap in bytes.
    output_bytes: usize,
    /// Transpile `code` from TypeScript before running it. Defaults
    /// to false so older callers keep working.
    #[serde(default)]
    typescript: bool,
}

/// Result the helper writes to stdout.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct HelperResult {
    /// `0` on success, `1` on script exception, `null` on timeout or
    /// pre-run failure.
    exit_code: Option<i32>,
    /// Bounded console stdout captured from the script.
    stdout: String,
    /// Bounded console stderr captured from the script.
    stderr: String,
    /// True only when the wall-clock deadline fired.
    timed_out: bool,
    /// Helper-side wall-clock time in milliseconds.
    duration_ms: u128,
    /// Bootstrap / setup failure, else `null` (a script exception is
    /// reported via `exit_code: 1` and the message in `stderr`).
    error: Option<String>,
}

fn fail(message: &str) -> ! {
    eprintln!("cortexenv-js-helper: {message}");
    std::process::exit(2);
}

/// Bounded console-output capture.
///
/// Duplicated from the in-process adapter (`sandbox-runtime`, which the
/// helper deliberately does not depend on — this binary stays small and
/// single-purpose, mirroring how the WASM helper duplicates its hex
/// decoder instead of sharing code with the runtime).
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

/// Console bootstrap installed before the guest script: replaces
/// `globalThis.console` with capture-only methods, exactly like the
/// in-process adapter.
const CONSOLE_BOOTSTRAP: &str = r#"
    globalThis.console = Object.freeze({
      log: (...values) => Deno.core.ops.op_capture_output("stdout", values.map(String).join(" ") + "\n"),
      info: (...values) => Deno.core.ops.op_capture_output("stdout", values.map(String).join(" ") + "\n"),
      debug: (...values) => Deno.core.ops.op_capture_output("stdout", values.map(String).join(" ") + "\n"),
      warn: (...values) => Deno.core.ops.op_capture_output("stderr", values.map(String).join(" ") + "\n"),
      error: (...values) => Deno.core.ops.op_capture_output("stderr", values.map(String).join(" ") + "\n")
    });
    "#;

/// One-time V8/snapshot initialization, mirroring the in-process
/// adapter (`sandbox-runtime::javascript::JS_RUNTIME_INIT`).
///
/// Creating two `deno_core` isolates concurrently on threads that have
/// never created one segfaults (SIGSEGV): a one-time lazy
/// initialization race in the V8 snapshot/platform setup. Production
/// runs one isolate on the main thread, but the unit tests call
/// `execute` from parallel test threads, and CI run 74 crashed exactly
/// there. Forcing one throwaway isolate first, under a lock, makes
/// later concurrent creation safe.
static JS_RUNTIME_INIT: std::sync::Once = std::sync::Once::new();

fn ensure_js_initialized() {
    JS_RUNTIME_INIT.call_once(|| {
        let mut warmup = JsRuntime::new(RuntimeOptions::default());
        let _ = warmup.execute_script("<sandbox-init>", "1;");
    });
}

/// Transpile TypeScript source to JavaScript (type-stripping only, no
/// type checking). Identical copy of
/// `sandbox-runtime::javascript::transpile_typescript`: this binary
/// deliberately does not depend on that crate.
fn transpile_typescript(source: &str) -> Result<String, String> {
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

/// Run one script synchronously and report the outcome.
fn execute(request: &HelperRequest) -> HelperResult {
    ensure_js_initialized();
    let started = Instant::now();
    // TypeScript is transpiled here, inside the sandbox (the seccomp
    // allowlist is already installed by `main`), never in the API
    // process. A syntax error is a guest failure, like a JS exception.
    let code;
    let code = if request.typescript {
        match transpile_typescript(&request.code) {
            Ok(javascript) => {
                code = javascript;
                &code
            }
            Err(message) => {
                return HelperResult {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: format!("{message}\n"),
                    timed_out: false,
                    duration_ms: started.elapsed().as_millis(),
                    error: None,
                };
            }
        }
    } else {
        &request.code
    };
    let timed_out = Arc::new(AtomicBool::new(false));

    let mut extension = sandbox_javascript::init_ops_and_esm();
    extension.middleware_fn = Some(Box::new(|op| match op.name {
        "op_print" => op.disable(),
        _ => op,
    }));
    let mut runtime = JsRuntime::new(RuntimeOptions {
        extensions: vec![extension],
        ..Default::default()
    });
    runtime
        .op_state()
        .borrow_mut()
        .put(OutputCapture::new(request.output_bytes));

    // Deadline: a timer thread terminates V8 execution once the deadline
    // passes. The thread is detached on purpose: the process exits right
    // after printing the result, which ends the thread with it.
    let timer_timed_out = Arc::clone(&timed_out);
    let timeout = Duration::from_millis(request.timeout_ms);
    let handle = runtime.v8_isolate().thread_safe_handle();
    std::thread::spawn(move || {
        std::thread::sleep(timeout);
        timer_timed_out.store(true, Ordering::Release);
        let _ = handle.terminate_execution();
    });

    let finish = |runtime: &mut JsRuntime,
                  exit_code: Option<i32>,
                  error: Option<String>,
                  started: Instant,
                  timed_out: &AtomicBool| {
        let mut output = runtime
            .op_state()
            .borrow()
            .borrow::<OutputCapture>()
            .clone();
        if timed_out.load(Ordering::Acquire) {
            output.push("stderr", "execution timed out\n");
        }
        HelperResult {
            exit_code,
            stdout: output.stdout(),
            stderr: output.stderr(),
            timed_out: timed_out.load(Ordering::Acquire),
            duration_ms: started.elapsed().as_millis(),
            error,
        }
    };

    if let Err(error) = runtime.execute_script("<sandbox-console>", CONSOLE_BOOTSTRAP) {
        if timed_out.load(Ordering::Acquire) {
            return finish(&mut runtime, None, None, started, &timed_out);
        }
        return finish(
            &mut runtime,
            None,
            Some(format!("could not install console bootstrap: {error}")),
            started,
            &timed_out,
        );
    }
    if timed_out.load(Ordering::Acquire) {
        return finish(&mut runtime, None, None, started, &timed_out);
    }
    match runtime.execute_script("<sandbox-script>", code.clone()) {
        Ok(_) => finish(&mut runtime, Some(0), None, started, &timed_out),
        Err(error) => {
            if timed_out.load(Ordering::Acquire) {
                return finish(&mut runtime, None, None, started, &timed_out);
            }
            let mut output = runtime
                .op_state()
                .borrow()
                .borrow::<OutputCapture>()
                .clone();
            output.push("stderr", &format!("{error}\n"));
            HelperResult {
                exit_code: Some(1),
                stdout: output.stdout(),
                stderr: output.stderr(),
                timed_out: false,
                duration_ms: started.elapsed().as_millis(),
                error: None,
            }
        }
    }
}

fn main() {
    // Install this helper's seccomp allowlist FIRST, before reading the
    // request or touching the runtime. The supervisor cannot install it
    // before exec: the JavaScript profile denies `execve`, so installing
    // it first would make the exec itself fail (EPERM, supervisor exit
    // 77). Installing here — right after exec, before any guest code
    // runs — is the same filter the supervisor would have installed.
    // A failure fails closed: never run a guest script unfiltered.
    // Seccomp is Linux-only: on other targets this helper refuses to
    // run at all rather than executing a guest script unfiltered (the
    // runtime never invokes the helper off Linux).
    #[cfg(target_os = "linux")]
    if let Err(error) =
        sandbox_core::linux::apply_seccomp_profile(sandbox_core::linux::SeccompProfile::JavaScript)
    {
        fail(&format!(
            "could not install JavaScript seccomp profile: {error:?}"
        ));
    }
    #[cfg(not(target_os = "linux"))]
    fail("cortexenv-js-helper: linux only — seccomp is unavailable here");
    let mut input = Vec::new();
    let mut stdin = std::io::stdin().lock();
    // Read stdin fully but bounded: a request larger than the cap is a
    // caller bug, not a guest script worth running.
    let mut chunk = [0_u8; 8192];
    loop {
        match stdin.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                if input.len() + count > MAX_REQUEST_BYTES {
                    fail("request exceeds 16 MiB");
                }
                input.extend_from_slice(&chunk[..count]);
            }
            Err(error) => fail(&format!("could not read request: {error}")),
        }
    }
    let request: HelperRequest = match serde_json::from_slice(&input) {
        Ok(request) => request,
        Err(error) => fail(&format!("invalid request JSON: {error}")),
    };
    if request.timeout_ms == 0 || request.output_bytes == 0 {
        fail("timeout_ms and output_bytes must be positive");
    }
    let result = execute(&request);
    let mut stdout = std::io::stdout().lock();
    let line = match serde_json::to_string(&result) {
        Ok(line) => line,
        Err(error) => fail(&format!("could not serialize result: {error}")),
    };
    if stdout.write_all(line.as_bytes()).is_err() || stdout.write_all(b"\n").is_err() {
        fail("could not write result");
    }
    if stdout.flush().is_err() {
        fail("could not flush result");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(code: &str, timeout_ms: u64, output_bytes: usize) -> HelperRequest {
        HelperRequest {
            code: code.into(),
            timeout_ms,
            output_bytes,
            typescript: false,
        }
    }

    fn ts_request(code: &str) -> HelperRequest {
        HelperRequest {
            typescript: true,
            ..request(code, 5_000, 1_024)
        }
    }

    #[test]
    fn trivial_script_exits_zero_and_captures_console_output() {
        let result = execute(&request("console.log('hello', 'world');", 5_000, 1_024));
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout, "hello world\n");
        assert!(result.stderr.is_empty());
        assert!(!result.timed_out);
        assert!(result.error.is_none());
    }

    #[test]
    fn exception_is_exit_one_with_the_message_on_stderr() {
        let result = execute(&request(
            "console.log('before'); throw new Error('broken');",
            5_000,
            1_024,
        ));
        assert_eq!(result.exit_code, Some(1));
        assert_eq!(result.stdout, "before\n");
        assert!(result.stderr.contains("broken"), "{}", result.stderr);
        assert!(!result.timed_out);
    }

    #[test]
    fn console_output_is_bounded_per_stream() {
        let result = execute(&request(
            "console.log('012345678901234567890123456789012345');",
            5_000,
            32,
        ));
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout.len(), 32);
    }

    #[test]
    fn infinite_loop_is_reported_as_timeout() {
        let result = execute(&request("for (;;) {}", 25, 1_024));
        assert!(result.timed_out, "{result:?}");
        assert_eq!(result.exit_code, None);
        assert!(result.stderr.contains("execution timed out"));
        assert!(result.duration_ms < 2_000, "worker did not stop promptly");
    }

    /// Regression (CI run 74): parallel test threads calling `execute`
    /// concurrently segfaulted on first isolate creation. The
    /// `JS_RUNTIME_INIT` warmup in `execute` must make this safe.
    #[test]
    fn concurrent_execute_calls_are_safe() {
        let handles: Vec<_> = (0..4)
            .map(|_| std::thread::spawn(|| execute(&request("console.log('x');", 5_000, 1_024))))
            .collect();
        for handle in handles {
            let result = handle.join().unwrap();
            assert_eq!(result.exit_code, Some(0));
            assert_eq!(result.stdout, "x\n");
        }
    }

    #[test]
    fn typescript_is_transpiled_and_runs() {
        let result = execute(&ts_request(
            "interface Point { x: number; y: number }\n\
             const p: Point = { x: 40, y: 2 };\n\
             const add = (a: number, b: number): number => a + b;\n\
             enum Bump { One = 1 }\n\
             console.log(add(p.x, p.y) + Bump.One - 1);",
        ));
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "42\n");
    }

    #[test]
    fn typescript_syntax_error_is_exit_one() {
        let result = execute(&ts_request("const x: = 3;"));
        assert_eq!(result.exit_code, Some(1), "{result:?}");
        assert!(result.stderr.contains("TypeScript"), "{}", result.stderr);
        assert!(!result.timed_out);
    }

    #[test]
    fn typescript_type_errors_are_not_checked() {
        // Transpilation strips types without checking them (like
        // `deno run` without `--check`): a wrong annotation still runs.
        let result = execute(&ts_request(
            "const n: number = 'not a number' as unknown as number; console.log(typeof n);",
        ));
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert_eq!(result.stdout, "string\n");
    }

    #[test]
    fn result_round_trips_through_json() {
        let result = execute(&request("console.log('x');", 5_000, 1_024));
        let line = serde_json::to_string(&result).unwrap();
        let parsed: HelperResult = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed, result);
    }
}
