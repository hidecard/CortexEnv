//! `cortexenv-wasm-helper`: single-purpose out-of-process WASM runner.
//!
//! The API process never runs Wasmtime in-process for supervised
//! executions. Instead it spawns `cortexenv-supervisor`, which forks the
//! child into fresh namespaces, hardens it (mounts, rlimits,
//! `no_new_privs`, capability drop), and execs this helper. This helper
//! then installs its own WASM seccomp allowlist as the first thing in
//! `main()`, before reading the request: the supervisor cannot install
//! it before exec, because the WASM profile denies `execve` and the exec
//! itself would fail. The helper is deliberately small and single-purpose: it
//! reads one JSON request on stdin, runs one WASM module with an epoch
//! deadline and a linear-memory limit, and writes one JSON result to
//! stdout. It has no WASI, no filesystem access beyond stdin/stdout, and
//! no network; the guest module cannot issue syscalls at all.
//!
//! IPC protocol (JSON over stdio):
//!
//! Request (stdin, one JSON object, at most 16 MiB):
//! ```json
//! {"code_hex": "<hex-encoded WASM module>", "memory_bytes": 134217728, "timeout_ms": 5000}
//! ```
//!
//! Result (stdout, exactly one JSON object, one line):
//! ```json
//! {"exit_code": 0, "timed_out": false, "duration_ms": 12, "error": null}
//! ```
//! * `exit_code` is `0` when the module's `_start` (or a module with no
//!   `_start`) ran to completion; `null` when it trapped, timed out, or
//!   failed to compile/instantiate — the detail is in `error`.
//! * `timed_out` is true only when the epoch deadline fired.
//! * The helper's own process exit code is `0` whenever it produced a
//!   result object (even for a guest trap: a trap is a guest failure,
//!   not a helper failure). It exits non-zero only on a usage or IPC
//!   failure (bad request JSON, unreadable stdin, unserializable
//!   result), so the caller can fail closed instead of trusting a
//!   partial result. Diagnostics go to stderr, never stdout, so stdout
//!   stays one parseable JSON object.
//!
//! Timeout: a timer thread increments the engine epoch once the
//! deadline passes (then every 10 ms, mirroring the in-process
//! adapter's timer), so a guest that loops forever traps on the epoch
//! deadline instead of running until the supervisor kills the process
//! group. The supervisor's `RLIMIT_CPU` remains the outer backstop.

use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use wasmtime::{Engine, Instance, Module, Store, StoreLimitsBuilder};

/// Maximum request bytes read from stdin (matches the API body cap).
const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;

/// Request the caller writes to the helper's stdin.
#[derive(Debug, Deserialize)]
struct HelperRequest {
    /// Hex-encoded WASM module bytes.
    code_hex: String,
    /// Guest linear-memory ceiling in bytes.
    memory_bytes: u64,
    /// Wall-clock deadline in milliseconds.
    timeout_ms: u64,
}

/// Result the helper writes to stdout.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct HelperResult {
    /// `0` when the module ran to completion, else `null`.
    exit_code: Option<i32>,
    /// True only when the epoch deadline fired.
    timed_out: bool,
    /// Helper-side wall-clock time in milliseconds.
    duration_ms: u128,
    /// Guest trap / compile / instantiation failure, else `null`.
    error: Option<String>,
}

fn fail(message: &str) -> ! {
    eprintln!("cortexenv-wasm-helper: {message}");
    std::process::exit(2);
}

/// Run one module synchronously: compile, instantiate with store limits,
/// call `_start` when present, and report the outcome.
fn execute(request: &HelperRequest) -> HelperResult {
    let started = Instant::now();
    let timed_out = Arc::new(AtomicBool::new(false));
    let mut config = wasmtime::Config::new();
    config.epoch_interruption(true);
    let engine = match Engine::new(&config) {
        Ok(engine) => engine,
        Err(error) => {
            return HelperResult {
                exit_code: None,
                timed_out: false,
                duration_ms: started.elapsed().as_millis(),
                error: Some(format!("could not create Wasmtime engine: {error}")),
            };
        }
    };

    // Epoch timer: after the deadline, keep advancing the engine epoch
    // so the store cannot miss its one deadline tick (module validation
    // and compilation can outlast short deadlines).
    let timer_engine = engine.clone();
    let timer_timed_out = Arc::clone(&timed_out);
    let timeout = Duration::from_millis(request.timeout_ms);
    let timer = std::thread::spawn(move || {
        std::thread::sleep(timeout);
        timer_timed_out.store(true, Ordering::Release);
        loop {
            timer_engine.increment_epoch();
            std::thread::sleep(Duration::from_millis(10));
        }
    });

    let result = execute_inner(&engine, request, started, &timed_out);
    // The timer thread is detached on purpose: the process exits right
    // after printing the result, which ends the thread with it. Dropping
    // the JoinHandle without joining is the intended shutdown here.
    drop(timer);
    result
}

fn execute_inner(
    engine: &Engine,
    request: &HelperRequest,
    started: Instant,
    timed_out: &AtomicBool,
) -> HelperResult {
    let error_result = |message: String| HelperResult {
        exit_code: None,
        timed_out: timed_out.load(Ordering::Acquire),
        duration_ms: started.elapsed().as_millis(),
        error: Some(message),
    };
    let bytes = match hex_decode(&request.code_hex) {
        Ok(bytes) => bytes,
        Err(_) => return error_result("WASM code must be hex-encoded bytes".into()),
    };
    let module = match Module::new(engine, bytes) {
        Ok(module) => module,
        Err(error) => return error_result(format!("could not compile WASM module: {error}")),
    };
    let memory_limit = match usize::try_from(request.memory_bytes) {
        Ok(limit) => limit,
        Err(_) => {
            return error_result("WASM memory limit exceeds this platform's address size".into())
        }
    };
    let store_limits = StoreLimitsBuilder::new()
        .memory_size(memory_limit)
        .instances(1)
        .memories(1)
        .trap_on_grow_failure(true)
        .build();
    let mut store = Store::new(engine, store_limits);
    store.limiter(|limits| limits);
    store.set_epoch_deadline(1);
    let instance = match Instance::new(&mut store, &module, &[]) {
        Ok(instance) => instance,
        Err(error) => {
            return error_result(format!("could not instantiate WASM module: {error}"));
        }
    };
    if let Ok(start) = instance.get_typed_func::<(), ()>(&mut store, "_start") {
        if let Err(error) = start.call(&mut store, ()) {
            // An epoch-deadline trap reports as a timeout, not a trap.
            if timed_out.load(Ordering::Acquire) {
                return HelperResult {
                    exit_code: None,
                    timed_out: true,
                    duration_ms: started.elapsed().as_millis(),
                    error: Some("execution timed out".into()),
                };
            }
            return error_result(format!("WASM execution trapped: {error}"));
        }
    }
    HelperResult {
        exit_code: Some(0),
        timed_out: false,
        duration_ms: started.elapsed().as_millis(),
        error: None,
    }
}

/// Hex-decode without pulling in a hex crate (this binary stays small).
fn hex_decode(hex: &str) -> Result<Vec<u8>, ()> {
    let bytes = hex.as_bytes();
    if bytes.len() % 2 != 0 {
        return Err(());
    }
    let nibble = |byte: u8| match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(()),
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        out.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
    }
    Ok(out)
}

fn main() {
    // Install this helper's seccomp allowlist FIRST, before reading the
    // request or touching the runtime. The supervisor cannot install it
    // before exec: the WASM profile denies `execve`, so installing it
    // first would make the exec itself fail (EPERM, supervisor exit
    // 77). Installing here — right after exec, before any guest code
    // runs — is the same filter the supervisor would have installed.
    // A failure fails closed: never run a guest module unfiltered.
    // Seccomp is Linux-only: on other targets this helper refuses to
    // run at all rather than executing a guest module unfiltered (the
    // runtime never invokes the helper off Linux).
    #[cfg(target_os = "linux")]
    if let Err(error) =
        sandbox_core::linux::apply_seccomp_profile(sandbox_core::linux::SeccompProfile::Wasm)
    {
        fail(&format!(
            "could not install WASM seccomp profile: {error:?}"
        ));
    }
    #[cfg(not(target_os = "linux"))]
    fail("cortexenv-wasm-helper: linux only — seccomp is unavailable here");
    let mut input = Vec::new();
    let mut stdin = std::io::stdin().lock();
    // Read stdin fully but bounded: a request larger than the cap is a
    // caller bug, not a guest module worth running.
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
    if request.timeout_ms == 0 || request.memory_bytes == 0 {
        fail("timeout_ms and memory_bytes must be positive");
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

    /// Minimal module with a `_start` that returns immediately.
    const EMPTY_START: &str = concat!(
        "0061736d01000000",
        "010401600000",
        "03020100",
        "070a01065f73746172740000",
        "0a040102000b"
    );

    fn request(code_hex: &str, memory_bytes: u64, timeout_ms: u64) -> HelperRequest {
        HelperRequest {
            code_hex: code_hex.into(),
            memory_bytes,
            timeout_ms,
        }
    }

    #[test]
    fn empty_module_exits_zero() {
        let result = execute(&request(EMPTY_START, 65_536, 5_000));
        assert_eq!(result.exit_code, Some(0));
        assert!(!result.timed_out);
        assert!(result.error.is_none());
    }

    #[test]
    fn memory_growth_beyond_limit_is_a_trapped_error_not_a_timeout() {
        // One-page memory with a `_start` that tries to grow it by one more page.
        let grow_beyond_limit = concat!(
            "0061736d01000000",
            "010401600000",
            "03020100",
            "0503010001",
            "070a0106065f73746172740000",
            "0a09010700410140001a0b"
        );
        let result = execute(&request(grow_beyond_limit, 65_536, 5_000));
        assert_eq!(result.exit_code, None);
        assert!(!result.timed_out);
        assert!(result.error.is_some(), "{result:?}");
    }

    #[test]
    fn infinite_loop_is_reported_as_timeout() {
        let infinite_loop = concat!(
            "0061736d01000000",
            "010401600000",
            "03020100",
            "070a01065f73746172740000",
            "0a0901070003400c000b0b"
        );
        let result = execute(&request(infinite_loop, 65_536, 25));
        assert!(result.timed_out, "{result:?}");
        assert_eq!(result.exit_code, None);
    }

    #[test]
    fn invalid_hex_is_an_error_not_a_crash() {
        let result = execute(&request("not-hex!!", 65_536, 5_000));
        assert_eq!(result.exit_code, None);
        assert!(!result.timed_out);
        assert!(result.error.is_some());
    }

    #[test]
    fn result_round_trips_through_json() {
        let result = execute(&request(EMPTY_START, 65_536, 5_000));
        let line = serde_json::to_string(&result).unwrap();
        let parsed: HelperResult = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed, result);
    }
}
