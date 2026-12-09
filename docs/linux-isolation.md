# Linux isolation boundary

CortexEnv still executes WASM and JavaScript in the API process. On supported Linux targets, Python runs behind the dedicated child supervisor binary `cortexenv-supervisor` when `CORTEXENV_ENABLE_LINUX_SANDBOX=true`. The supervisor forks a child into fresh user, mount, PID, network, IPC, and UTS namespaces; the parent writes the child's id maps and attaches it to its cgroup before it can exec anything; the grandchild (PID 1 in the new PID namespace) hardens itself — private 16 MiB `/tmp` and 64 MiB `/workspace` tmpfs mounts, a minimal `/dev`, `/proc` masked to `/proc/self` where a fresh procfs mount is refused, `/usr` bind-remounted read-only, rlimits (`RLIMIT_AS`/`RLIMIT_CPU`/`RLIMIT_NPROC`/`RLIMIT_FSIZE`/`RLIMIT_CORE`/`RLIMIT_NOFILE`), `PR_SET_NO_NEW_PRIVS`, all capabilities dropped, and the Python seccomp allowlist — then execs the interpreter. No host workspace path is mounted into the namespace. This mode fails closed if the supervisor binary is missing or the host/container disallows namespace setup; it never retries as an unrestricted Python process. Without this opt-in, Python's `network: deny` value is not enforced by the host.

Setting `CORTEXENV_CGROUP_ROOT` separately opts Python into a delegated cgroup v2 subtree. With the supervisor, the supervisor itself attaches its child to `cgroup.procs` before exec, so CPU, memory, swap, and process-count limits are written before source execution. Without the supervisor, the legacy path still uses a trusted shell launcher that stops itself, the parent observes that stop and attaches its PID to the cgroup, then resumes it so it can `exec` the configured launcher and Python can read user source. Timeout/exit cleanup uses the process group and, when available, `cgroup.kill` to include descendants that changed process group. Without the cgroup setting, those resource ceilings are not host-enforced; without `cgroup.kill`, a descendant that escaped its process group may survive. WASM/JavaScript do not yet use a child supervisor. The API must not call `unshare`, change the server's cgroups, or install a process-wide seccomp filter from an HTTP handler, because those operations would affect the API server itself.

## Implemented foundation

On Linux, `sandbox-core::linux` provides a fail-closed cgroup v2 controller manager:

- `CgroupV2::create` creates a per-execution cgroup only below a mount exposing `cgroup.controllers`.
- `memory.max` is set to the requested memory ceiling.
- `memory.swap.max` is set to `0`.
- `pids.max` is set to the requested process ceiling.
- `cpu.max` is set from `cpu_quota_millis` using a 100 ms period (`1000` milli-CPUs equals one CPU core).
- `attach_pid` writes the child PID to `cgroup.procs`.
- The Python adapter only enables cgroup-backed execution when `CORTEXENV_CGROUP_ROOT` is explicitly set; it now obtains a `ChildSupervisor::prepare` admission, waits for a trusted launcher to stop, attaches the launcher through `PreparedExecution::attach_child`, obtains `ChildLaunchPermit`, then sends `SIGCONT` before user code is read.
- `CgroupV2::kill_all` writes `1` to `cgroup.kill` when available, and drop cleanup waits briefly for `cgroup.events` to report `populated 0` before removing the group.
- `PreparedExecution::attach_child` attaches the future supervisor PID to the admitted cgroup before source release, while `PreparedExecution::kill_children` provides the parent-side cgroup-wide cancellation hook.
- `PreparedExecution::release_source` returns a `ChildLaunchPermit` only after a non-zero child PID has been attached; the future supervisor must hold this permit before writing source or starting the runtime.
- `PreparedExecution::launch_spec` returns a typed per-execution handoff containing the private workspace, an existing runtime root, and the child-only isolation configuration. It does not fork, exec, release source, or claim that the isolation controls have already run.
- Missing cgroup v2 support or an unwritable controller causes `SandboxError::Isolation`; it never silently falls back to an unrestricted execution.
- On supported Linux targets, the Python adapter uses a distinct process group and kills same-group descendants on timeout and leader exit before reaping the leader. This is best-effort process cleanup, not a containment boundary; a descendant may escape the group.
- With `CORTEXENV_ENABLE_LINUX_SANDBOX=true`, Python is launched through the native `cortexenv-supervisor` helper with user/mount/PID/network/IPC/UTS namespaces, id maps written by the supervisor parent, cgroup attach before exec, a minimal `/dev`, private 16 MiB `/tmp` and 64 MiB `/workspace` tmpfs mounts, a read-only `/usr`, rlimits, `no_new_privs`, dropped capabilities, and the Python seccomp allowlist. Conditional tests check namespace identities, capability state, mount/workspace behavior, network deny, seccomp deny, and separation from a host loopback listener.
- Supervisor and cgroup settings are independent. When both are enabled, the supervisor attaches its child to the cgroup before exec; cgroup cleanup can cover descendants that leave the process group only when `cgroup.kill` exists. When only the cgroup setting is enabled, the legacy stopped shell launcher is attached before the interpreter starts.

`linux::isolation_plan` also records the intended child namespace set (user, mount, PID, network, UTS, and IPC), network-deny policy, and runtime seccomp profile selection without changing the current process.

## Child-hardening foundation

`sandbox-core::linux::apply_child_isolation` is the child-only hardening entry point. It validates resource limits, creates the user namespace and maps the launching identity through `setgroups=deny`, `uid_map`, and `gid_map`, requests the mount/PID/network/UTS/IPC namespaces, applies the full rlimit set (`RLIMIT_AS`, `RLIMIT_CPU`, `RLIMIT_NPROC`, `RLIMIT_FSIZE`, `RLIMIT_CORE`, `RLIMIT_NOFILE`), sets `PR_SET_NO_NEW_PRIVS`, clears the bounding set first and then ambient, effective, permitted, and inheritable capabilities (the order matters: dropping from the bounding set needs `CAP_SETPCAP` in the effective set), then installs the configured seccomp profile when required. `prepare_supervisor_mounts` additionally makes `/` private, mounts private `/tmp` and `/workspace` tmpfs mounts, hides `/sys` behind a tmpfs, builds a minimal `/dev`, mounts a fresh procfs for the child's PID namespace (masking `/proc` to `/proc/self` where the environment refuses a procfs mount), and bind-remounts the runtime directory read-only. These helpers are not called from the API process and do not launch a runtime; the `cortexenv-supervisor` helper binary drives them from a forked child, with the parent writing the id maps (a child writing its own `uid_map` fails with EPERM when the supervisor itself already runs inside a user namespace).

The placeholder dependency has been replaced with upstream `seccompiler` 0.5, and the profiles are now allowlists: every syscall not listed is denied with `EPERM`. The Python profile (the only one installed by a launch path) allows plain file I/O, memory management, signals, clocks, identity reads, and process-spawning syscalls, and denies network, mount/namespace, module-loading, `ptrace`, `bpf`, `io_uring`, keyring, and identity-changing syscalls. WASM and JavaScript profiles are defined for future out-of-process helpers and are currently unused. Installation applies to the calling thread, so the entry point must run in a dedicated single-threaded child before runtime startup. Pivoting to a minimal root, complete filesystem policy, and parent-side lifecycle supervision remain required before production use.

## Production safety gate

`CORTEXENV_SECURITY_MODE` controls whether the current adapters may run. `trusted` is the backwards-compatible development default. `restricted` (and `production`, which maps to it) now starts the service so health/metrics serve, but execution is gated per request: only Python behind the native child supervisor may run, and only when `CORTEXENV_ENABLE_LINUX_SANDBOX=true` and the `cortexenv-supervisor` helper is available; WASM and JavaScript are rejected because they still run in-process. `hostile-code` still causes `Runtime::new` to fail with `SandboxError::Isolation` before the API service can start. Production deployments must set `CORTEXENV_SECURITY_MODE=restricted`; changing the value to `trusted` is an explicit decision to run only trusted local code and is not a hostile-code security boundary.

## Required child-supervisor sequence

1. Validate the request and create a private execution workspace.
2. Create the cgroup and write the CPU, memory, swap, and PID limits.
3. Build a validated `ChildLaunchSpec` for the runtime root, workspace, and isolation configuration.
4. Spawn the dedicated child supervisor.
5. In the child, create user/mount/PID/network/UTS/IPC namespaces and map an unprivileged UID/GID.
6. Mount a minimal read-only root with a writable temporary workspace.
7. Set `PR_SET_NO_NEW_PRIVS`, apply the runtime-specific seccomp-BPF profile, and drop capabilities.
8. Attach the child PID to `cgroup.procs` before starting the runtime.
9. Supervise output, deadline, exit status, and cleanup from the parent.

The Python supervisor implements the sequence above except step 6: instead of a minimal read-only root it uses private tmpfs mounts, a read-only `/usr`, and a read-only `/` remount where the environment allows it. Steps 5–9 for WASM/JavaScript, and the pivot to a minimal root for Python, remain pending in `TODO.md`. Until those controls are validated together, do not treat CortexEnv as a hostile-code security boundary.
