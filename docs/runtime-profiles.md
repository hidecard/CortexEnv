# Runtime Profiles and Capability Discovery

`sandbox-runtime` exposes static capability profiles for the currently registered adapters through `runtime_profiles()` and `Runtime::profile(language)`. These profiles describe what the adapter can do today; they are not a hostile-code security certification.

## Current profiles

| Language | Adapter | Input | Child process | Timeout | Runtime-local memory limit | Accepted network policy | Hostile-code boundary |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `wasm` | Wasmtime 51 (out-of-process `cortexenv-wasm-helper` when the Linux supervisor is enabled; in-process in trusted mode) | Hexadecimal module bytes | Yes | Yes, per-execution epoch deadline | Yes, guest linear memory | `deny` | No |
| `javascript` | `deno_core` (out-of-process `cortexenv-js-helper` when the Linux supervisor is enabled; in-process in trusted mode) | UTF-8 source text | Yes | Yes, deadline/interrupt behavior | No hard RSS limit; RLIMIT_AS floored to 2 TiB for V8's virtual reservations when supervised (cgroup bounds RSS where configured); no OS memory limit in-process | `deny` | No |
| `python` | `python3` | UTF-8 source text | Yes | Yes, supervised child deadline | Yes when optional cgroup v2 is configured | `deny` | No |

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

`CORTEXENV_SECURITY_MODE=trusted` permits the current adapters for trusted development. `restricted` and `production` start the service but gate execution per request: only Python and WASM behind the child supervisor may run. `hostile-code` fails during runtime startup because the profiles currently report no complete hostile-code boundary.
