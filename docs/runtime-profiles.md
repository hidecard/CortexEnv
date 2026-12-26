# Runtime Profiles and Capability Discovery

`sandbox-runtime` exposes static capability profiles for the currently registered adapters through `runtime_profiles()` and `Runtime::profile(language)`. These profiles describe what the adapter can do today; they are not a hostile-code security certification.

## Current profiles

| Language | Adapter | Pinned version | Input | Child process | Timeout | Runtime-local memory limit | Filesystem policy | Default limits | Accepted network policy | Hostile-code boundary |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `wasm` | Wasmtime 51 (out-of-process `cortexenv-wasm-helper` when the Linux supervisor is enabled; in-process in trusted mode) | wasmtime 51.0.1 (locked in `Cargo.lock`; a test pins the profile string to the lockfile) | Hexadecimal module bytes | Yes | Yes, per-execution epoch deadline | Yes, guest linear memory | No filesystem: WASI preopens nothing, no host paths visible | `ResourceLimits::default()` except `process_count: 1` (guests spawn no OS processes) | `deny` | No |
| `javascript` | `deno_core` (out-of-process `cortexenv-js-helper` when the Linux supervisor is enabled; in-process in trusted mode) | deno_core 0.338.0 (locked in `Cargo.lock`; a test pins the profile string to the lockfile) | UTF-8 source text | Yes | Yes, deadline/interrupt behavior | No hard RSS limit; RLIMIT_AS floored to 2 TiB for V8's virtual reservations when supervised (cgroup bounds RSS where configured); no OS memory limit in-process | No filesystem: no host paths visible, no file ops exposed | `ResourceLimits::default()` except `process_count: 1` | `deny` | No |
| `python` | `python3` | python3 (system interpreter; see `docs/python-environment.md`) | UTF-8 source text | Yes | Yes, supervised child deadline | Yes when optional cgroup v2 is configured | Supervised: ephemeral `/workspace` (64 MiB) + `/tmp` (16 MiB) tmpfs only, `/usr` read-only; trusted mode: host cwd, no host paths beyond it | `ResourceLimits::default()` (5 s timeout, 128 MiB memory, 32 processes, 64 fds, 1 MiB output per stream) | `deny` | No |
| `shell` | `bash` (`CORTEXENV_SHELL` override; `--noprofile --norc -s`, source on stdin; on Windows resolved to Git Bash — `PATH` first, then the standard Git for Windows locations, never the WSL launcher in System32) | bash (system shell; NOT pinned in `Cargo.lock` — the profile string is the interpreter selector, like Python) | UTF-8 source text | Yes | Yes, supervised child deadline | Yes when optional cgroup v2 is configured | Same as Python: supervised ephemeral `/workspace` + `/tmp` tmpfs, `/usr` read-only; trusted mode host cwd | `ResourceLimits::default()` (same as Python) | `deny` | No |
| `typescript` | `deno_ast` transpile (type-stripping only, NO type checking) + `deno_core` (out-of-process `cortexenv-js-helper` when the Linux supervisor is enabled — transpilation happens inside the helper behind the JavaScript seccomp allowlist; in-process in trusted mode) | deno_ast 0.54.0 (locked in `Cargo.lock`; a test pins the profile string to the lockfile) | UTF-8 source text | Yes | Yes, deadline/interrupt behavior | No hard RSS limit; same as JavaScript | No filesystem: no host paths visible, no file ops exposed | `ResourceLimits::default()` except `process_count: 1` | `deny` | No |
| `r` | `Rscript` (`CORTEXENV_RSCRIPT` override; `--vanilla -`, source on stdin, no startup files; host install, NOT bundled — missing interpreter is a clear runtime error) | Rscript (system interpreter; selector, like Python) | UTF-8 source text | Yes | Yes, supervised child deadline | Yes when optional cgroup v2 is configured | Same as Python | 10 s timeout, 512 MiB memory, 32 processes, 64 fds, 1 MiB output | `deny` | No |
| `julia` | `julia` (`CORTEXENV_JULIA` override; `--startup-file=no --history-file=no -`, source on stdin; depot inside the workspace, `JULIA_NUM_THREADS=1`; host install, NOT bundled) | julia (system interpreter; selector) | UTF-8 source text | Yes | Yes, supervised child deadline | Yes when optional cgroup v2 is configured | Same as Python | 30 s timeout, 2 GiB memory, 32 processes, 64 fds, 1 MiB output | `deny` | No |
| `c` | `gcc` build profile (`CORTEXENV_CC` override; separate build/run children (Phase 26): build child compiles `main.c` with `gcc -O2 -std=c11 -Wall -Wextra -o prog` behind the `build` seccomp profile, run child materializes `prog` from base64 stdin and `exec`s it behind the `native` profile in a fresh workspace with no source file; Linux-only) | gcc (system compiler; selector) | UTF-8 source text | Yes | Yes, one request deadline covers both stages (build capped at 2/3) | Yes when optional cgroup v2 is configured | Same as Python | 30 s timeout, 1 GiB memory, 128 processes, 256 fds, 1 MiB output | `deny` | No |
| `cpp` | `g++` build profile (`CORTEXENV_CXX` override; `main.cpp`, `-O2 -std=c++17 -Wall -Wextra`; Linux-only) | g++ (system compiler; selector) | UTF-8 source text | Yes | Yes, compile + run stages | Yes when optional cgroup v2 is configured | Same as Python | Same as `c` | `deny` | No |
| `go` | `go` build profile (`CORTEXENV_GO` override; single-file `go build`, stdlib only, `GOPROXY=off`, `GOTOOLCHAIN=local`, workspace-local `GOCACHE`/`GOPATH`; Linux-only) | go (system toolchain; selector) | UTF-8 source text | Yes | Yes, compile + run stages | Yes when optional cgroup v2 is configured | Same as Python | Same as `c` | `deny` | No |
| `rust` | `rustc` build profile (`CORTEXENV_RUSTC` override; single file, `--edition=2021 -O`, no Cargo/crates; Linux-only) | rustc (system compiler; selector) | UTF-8 source text | Yes | Yes, compile + run stages | Yes when optional cgroup v2 is configured | Same as Python | Same as `c` | `deny` | No |

Phase 25 (R/Julia + C/C++/Go/Rust build profiles): R and Julia are
host interpreters, not bundled — resolution is the override variable
or a `PATH` search, and a missing interpreter/compiler is a clear
runtime error naming the remedy, never a fallback to another
language. In `restricted` mode the interpreter/compiler must live
under `/usr` (the supervisor rootfs binds only `/usr` read-only):
distro packages satisfy this; a home-directory rustup, a
`/usr/local/go` install, or a user-local Julia does not and fails
inside the rootfs. Build profiles compile and run in separate
environments (Phase 26, TODO 385): a build child (compiler, source
file, `build` seccomp profile) and a run child (fresh workspace,
`native` seccomp profile, no source file and no compiler
environment), with only the built binary crossing between them
(collected as an artifact, base64 over stdin, capped at the 10 MiB
artifact limit). One request deadline covers both stages — the
build stage is capped at two thirds of it and the run stage gets
the remainder. A compile failure is the compiler's exit code with
its diagnostics on stderr and nothing runs; on success compiler
warnings precede the program's output. The built program's stdin
is consumed by the wrapper, so it reads EOF. The run wrapper needs
coreutils `base64` on the host `PATH` (under `/usr` in restricted
mode). Go's cold build cache may exceed the
64 MiB supervised workspace tmpfs. Build profiles are Linux-only in
this phase; other platforms get a clear runtime error.

The per-runtime defaults are exposed as data: `Runtime::default_limits(language)`
returns the profile's `default_limits`, and `RuntimeProfile` also carries
`pinned_version` and `filesystem_policy`. A request that omits `limits`
gets `ResourceLimits::default()` from the API layer; the profile defaults
document the same values per runtime (with the process-count exception
above) so callers can show them without guessing.

## Runtime startup, signal, and timeout behavior (Phase 15)

Startup: the WASM engine is validated once at `Runtime::new()` (a bad
Wasmtime configuration fails the server start, not the first request).
The JavaScript isolate is warmed once (`JS_RUNTIME_INIT`) because V8's
one-time snapshot init races under concurrent isolate creation. Python
starts a fresh interpreter per execution (`python3 -I -S -`, source on
stdin, cleared environment); the interpreter path comes from the
environment template (`docs/python-environment.md`). Shell starts a
fresh `bash --noprofile --norc -s` per execution (source on stdin,
cleared environment except `PATH=/usr/bin:/bin`, no startup files
sourced); `CORTEXENV_SHELL` overrides the binary, and a non-bash shell
gets plain `-s` because `--noprofile`/`--norc` are bash-only. On
Windows the binary is resolved, not taken as a bare `bash`: `PATH`
first (skipping the WSL launcher in System32 — WSL has no
distribution on the CI runners), then the standard Git for Windows
locations, derived from `git.exe` on `PATH` or `ProgramFiles`
(`C:\Program Files\Git\bin\bash.exe`,
`C:\Program Files\Git\usr\bin\bash.exe`); if no usable shell is
found the spawn reports the clear `could not start Shell` error
instead of running WSL. Shell
shares Python's child machinery (`crates/sandbox-runtime/src/child.rs`)
and the Shell seccomp allowlist (Python's syscall set as a separate
named profile, so it can diverge later); `/dev/tcp` and `socket` are
denied, proven by `shell_supervised_tcp_connect_is_denied`.

Signals: a Python child gets its own process group (`process_group(0)`)
in the legacy path, or is PID 1 of its PID namespace behind the
supervisor; on timeout or cancellation the whole group is killed
(`kill_on_drop(true)` + process-group kill), and descendants die with
it (proven by `supervised_descendant_is_killed_on_timeout`). There is
no graceful-shutdown handshake with guest code: a deadline kill is a
kill, and the result reports `timed_out: true` with `exit_code: null`.

Timeouts: every execution is wrapped in `tokio::time::timeout` at the
request's `timeout_ms` (default 5 s, per-runtime default in the profile
above). WASM additionally enforces an epoch deadline inside the engine,
so a module that ignores the outer kill still stops; JavaScript uses
the isolate interrupt. Output flooding does not extend the deadline:
stdout/stderr drains are bounded by `output_bytes` per stream, and
once a stream delivers `output_bytes + 1 MiB` the drain stops reading
it, so the child blocks on the OS pipe instead of the API copying its
output until the deadline (see `OUTPUT_FLOOD_MARGIN_BYTES` in
`crates/sandbox-runtime/src/python.rs`).

Python uses `-I -S -`, clears the child environment, and uses a process group. Setting `CORTEXENV_ENABLE_LINUX_SANDBOX=true` runs Python behind the native `cortexenv-supervisor` helper: user/mount/PID/network/IPC/UTS namespaces, id maps written by the supervisor parent, cgroup attach before exec, a pivot_root minimal rootfs (read-only `/usr`, private tmpfs at `/tmp` (16 MiB) and `/workspace` (64 MiB), a minimal `/dev`, `/proc` masked to `/proc/self` where a fresh procfs mount is refused), rlimits, `no_new_privs`, dropped capabilities, and the Python seccomp allowlist; setup failure has no unrestricted fallback. WASM runs behind the same supervisor via the `cortexenv-wasm-helper` binary (one JSON request on stdin, one JSON result on stdout; WASM seccomp allowlist; the helper is bind-mounted to `/cortexenv-runtime` inside the new root). JavaScript runs behind the same supervisor via the `cortexenv-js-helper` binary (one JSON request on stdin, one JSON result on stdout; `deno_core` isolate in the helper process; JavaScript seccomp allowlist; the helper is bind-mounted to `/cortexenv-runtime` inside the new root); in trusted mode without the supervisor it falls back to the in-process isolate. The namespace `/workspace` is ephemeral and does not mount host input/output artifacts. When `CORTEXENV_CGROUP_ROOT` points to a writable delegated cgroup v2 subtree, the supervisor attaches its child to the cgroup before exec; without the supervisor, the legacy path separately uses the prepared admission lifecycle: workspace/cgroup creation, stopped-launcher attach, source-release permit, and cgroup cleanup.

## Rust discovery API

```rust
use sandbox_common::Language;
use sandbox_runtime::{runtime_profiles, Runtime};

let all = runtime_profiles();
let python = Runtime::profile(Language::Python).expect("Python is registered");
assert!(python.child_process);
assert_eq!(python.network, "deny");
```

The profile fields intentionally expose limitations such as `hostile_code_boundary: false`. Callers must not infer that `network: deny` blocks host networking unless the optional supervisor is enabled. The mode is partial: deployment-matrix verification remains incomplete, and the pivot fallback is fail-closed in restricted mode only (trusted mode warns-and-continues); the pivot_root filesystem policy, the Python, WASM, and JavaScript seccomp allowlists, and the Python/WASM/JS supervisors are implemented.

## Security-mode interaction

`CORTEXENV_SECURITY_MODE=trusted` permits the current adapters for trusted development. `restricted` and `production` start the service but gate execution per request: only the registered adapters behind the child supervisor may run (Python, WASM, JavaScript, TypeScript, Shell, R, Julia, and the C/C++/Go/Rust build profiles), each with its named seccomp allowlist. `hostile-code` fails during runtime startup because the profiles currently report no complete hostile-code boundary.

## Execution profile presets (Phase 29)

Separate from the per-language capability profiles above, a
request may carry `profile: standard | ml_cpu | ml_gpu`
(`docs/gpu-ml-profiles.md`). `ml_cpu`/`ml_gpu` fill in larger
resource defaults for fields left at the standard default
(explicit limits win); `ml_gpu` additionally requires a GPU
device on the host and fails closed without one.
