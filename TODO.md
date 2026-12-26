# CortexEnv — MVP-Focused Production TODO Roadmap

This is the authoritative implementation roadmap for **CortexEnv v0.1 Private Analyst**. The MVP target is a trusted internal/private-enterprise single-node deployment with Python and WASM runtimes, default-deny networking, durable jobs/artifacts, and a per-job child supervisor. It is not an unrestricted public sandbox, live-trading system, hardware-control platform, malware laboratory, multi-cloud autoscaler, or broad multi-runtime platform.

## Current repository progress

The repository already contains a Rust workspace, shared execution contracts with fail-closed rejection of unsupported v1 request metadata, WASM and JavaScript adapters, a Python child adapter, cgroup v2 foundations, bounded API admission/history, request IDs, authentication, per-principal quotas, async job ownership, Prometheus metrics, OpenAI-compatible model access, bounded ReAct execution, Docker health checks, and a fail-closed child-hardening foundation for Linux namespaces, `RLIMIT_NOFILE`, `PR_SET_NO_NEW_PRIVS`, and capability clearing.

The child-hardening foundation is now wired into a dedicated runtime supervisor for Python: the `cortexenv-supervisor` helper binary (`crates/sandbox-supervisor`) forks a child into fresh user/mount/PID/network/UTS/IPC namespaces, the parent writes the child's id maps and attaches it to its cgroup before exec, and the grandchild (PID 1 in the new PID namespace) hardens itself with a pivot_root minimal rootfs (read-only `/usr` bind, private `/tmp` and `/workspace` tmpfs, minimal `/dev`, fresh or masked `/proc`, top-level `/bin`/`/lib`/`/lib64`/`/sbin` links into `/usr`), the full rlimit set, `PR_SET_NO_NEW_PRIVS`, capability drop, and a runtime-specific seccomp allowlist (upstream `seccompiler` 0.5; every syscall not listed is denied with `EPERM`). WASM runs out-of-process behind the same supervisor via the `cortexenv-wasm-helper` binary (`crates/sandbox-wasm-helper`, JSON request/result over stdio, WASM seccomp profile) and is allowed in `restricted` mode; JavaScript runs out-of-process behind the same supervisor via the `cortexenv-js-helper` binary (`crates/sandbox-js-helper`, a `deno_core` isolate in the helper process, JSON request/result over stdio, JS seccomp profile) and is allowed in `restricted` mode. `restricted`/`production` modes now start the service and gate execution per request — Python, WASM, and JavaScript behind the supervisor only — while `hostile-code` still fails closed during runtime startup. The Python adapter's optional `CORTEXENV_CGROUP_ROOT` path uses the prepared admission lifecycle: cgroup/workspace preparation, stopped-child attach, source-release permit, and cgroup-wide cleanup. When the kernel refuses the pivot, the supervisor fails closed in restricted mode (`--require-pivot`, exit 77) and falls back with a warning in trusted mode only.

The runtime now exposes `CORTEXENV_SECURITY_MODE`: `trusted` is development-only, `restricted`/`production` start the service and gate execution per request (Python, WASM, and JavaScript behind the child supervisor only), and `hostile-code` fails closed during runtime startup. This prevents an operator from accidentally treating the in-process adapters as a production sandbox, but it does not replace the remaining filesystem policy or the independent security review. Linux also has a fail-closed pre-spawn admission coordinator that validates the request, reserves a private workspace, and prepares the cgroup before source release.

Phase 1 test scripts are available under [`scripts/security`](scripts/security/): they run safe unit checks, a forked-child kernel seccomp primitive probe, an opt-in namespace/user-mapping probe, and a read-only cgroup v2 delegated-root preflight. These scripts provide prerequisite evidence only; they do not mark the production supervisor or runtime-specific seccomp profile complete.

> ရည်ရွယ်ချက် — Private AI Data Analyst အတွက် လုံခြုံပြီး self-hosted execution platform MVP တစ်ခုကို အရင်ဆုံး production pilot အထိ ပြီးမြောက်စေရန်။
> ပထမဆုံး deployment: **trusted internal / private enterprise single-node**
> ပထမဆုံး runtime: **Python + WASM + JavaScript**
> Network: **deny by default**
> မလုပ်သေးသည့်အရာများ: unrestricted public sandbox, live trading, hardware control, malware lab, multi-cloud autoscaling, runtime/framework အများကြီး။

## Phase 0 — Product Scope, Threat Model, and Release Policy

### Goal ဘာကို လုံခြုံစွာ support လုပ်မလဲ၊ ဘာကို မလုပ်နိုင်သေးဘူးလဲဆိုတာ တိတိကျကျ သတ်မှတ်ရန်။
- [x] ပထမဆုံး product ကို **Private AI Data Analyst** အဖြစ် အတည်ပြုရန်
- [x] ပထမဆုံး user persona သတ်မှတ်ရန် — internal analyst, developer, operator
- [x] Top 5 user workflows ရေးရန်
- [x] Dataset upload
- [x] Natural-language analysis request
- [x] Python analysis execution
- [x] Chart/table/report generation
- [x] Artifact download and history review
- [x] Deployment mode ကို single-node private deployment အဖြစ် သတ်မှတ်ရန်
- [x] Supported runtime ကို Python + WASM အဖြစ် သတ်မှတ်ရန်
- [x] Supported file types သတ်မှတ်ရန် — CSV, JSON, Parquet, PNG, HTML/PDF report
- [x] Unsupported workload များ သတ်မှတ်ရန်
- [x] Unrestricted internet access
- [x] Arbitrary package installation
- [x] Host filesystem access
- [x] Hardware/device access
- [x] Live trading or financial account access
- [x] Active network testing
- [x] Threat model ရေးရန် — malicious code, malicious file, prompt injection, secret leakage, tenant/job crossover
- [x] Security modes သတ်မှတ်ရန် — `trusted`, `restricted`, `hostile-code`
- [x] MVP အတွက် security claim နှင့် limitation များ ရေးရန်
- [x] Data classification, retention, deletion policy သတ်မှတ်ရန်
- [x] Security decision record template ထည့်ရန်
- [x] MVP acceptance criteria ရေးရန်

### Exit gate

- Product scope တစ်မျိုးတည်း အတည်ပြုပြီး
- Threat model နှင့် limitation document ရှိပြီး
- Supported/unsupported workload များ review ပြီး

## Phase 1 — Universal Execution Contract and API Foundation

### Goal Local/remote နောက်ပိုင်း မပြောင်းလဲဘဲ သုံးနိုင်မည့် versioned execution contract တည်ဆောက်ရန်။
- [x] `ExecutionRequest` schema ကို version လုပ်ရန်
- [x] `ExecutionResult` schema ကို version လုပ်ရန်
- [x] `runtime`, `runtime_version`, `mode`, `entrypoint`, `workspace`, `network`, `resources`, `artifacts`, `target` fields ထည့်ရန်
- [x] `target: local | remote` ကို contract ထဲထည့်ပြီး implementation ကို နောက်ပိုင်းခွဲရန်
- [x] `mode: analyze | script | build | test` အနက် MVP အတွက် `analyze` နှင့် `script` သတ်မှတ်ရန်
- [x] Explicit job states သတ်မှတ်ရန်
- [x] queued
- [x] starting
- [x] running
- [x] completed
- [x] failed
- [x] timed_out
- [x] cancelled
- [x] expired
- [x] Stable machine-readable error codes သတ်မှတ်ရန်
- [x] Timeout, CPU, memory, process, disk, output-limit semantics ရေးရန်
- [x] Artifact manifest နှင့် checksum format သတ်မှတ်ရန်
- [x] OpenAPI v1 specification ရေးပြီး freeze လုပ်ရန်
- [x] Compatibility and deprecation policy ရေးရန်
- [x] API contract tests ထည့်ရန်
- [x] Runtime pins, entrypoints, workspace bindings, artifact requests, and remote targets ကို unsupported ဖြစ်လျှင် source execution/queue မလုပ်မီ explicit reject လုပ်ရန်; legacy-shaped requests တွင် v1-only fields ပါလာပါက `schema_version` မရှိဘဲ လက်မခံရန်

### Exit gate

- Schema, error codes, job states, OpenAPI v1 freeze ပြီး
- Client/server contract test အားလုံး pass ဖြစ်ပြီး

## Phase 2 — Secure Child Supervisor and Linux Isolation

### Goal Untrusted code ကို API process ထဲတွင် မလုပ်ဘဲ fail-closed child supervisor မှတစ်ဆင့် အထီးကျန် run စေရန်။
> `restricted`/`production` mode တွင် server health/metrics စတင်နိုင်သော်လည်း required isolation preflight မအောင်မြင်ပါက execution request အားလုံးကို fail closed လုပ်ရမည်။ `hostile-code` claim သည် independent security review မပြီးမချင်း မရရှိသေးပါ။
- [x] Per-execution child supervisor တည်ဆောက်ရန် — `cortexenv-supervisor` binary (`crates/sandbox-supervisor`); Python + WASM (`cortexenv-wasm-helper` binary + JSON IPC, Phase 11), JS helper binary + IPC still pending
- [x] Prepared execution မှ runtime root, workspace, isolation config ပါသော typed child-launch handoff spec ထုတ်ရန်; Python launch path တွင် supervisor fork/exec ဖြင့် သုံးနေပြီ
- [x] Request validation ကို child spawn မလုပ်မီ အပြီးလုပ်ရန်
- [x] Private per-execution workspace ဖန်တီးရန်
- [x] Source release မလုပ်မီ cgroup v2 ဖန်တီးရန်
- [x] Child PID attach မပြီးမချင်း source-release permit မထုတ်ရန် (lifecycle contract)
- [x] Python adapter optional cgroup path ကို prepared admission lifecycle နှင့် ချိတ်ရန်
- [x] Python-only opt-in native supervisor launcher (`cortexenv-supervisor`) with user/mount/PID/network/IPC/UTS namespaces, capability drop, read-only `/usr`, bounded private tmpfs, rlimits, `no_new_privs`, and the Python seccomp allowlist (replaces the earlier bubblewrap launcher)
- [x] Conditional harmless Python namespace smoke test for namespace IDs, filesystem/tmpfs limits, capability state, workspace writes, and host-loopback separation — now runs behind the native supervisor, not bubblewrap
- The remaining unchecked filesystem-policy items below mean complete child-supervisor enforcement is still not certified; the pivot_root minimal rootfs is implemented (Phase 11) and the 5 escape tests pass un-ignored in this VM, the pivot fallback is fail-closed in restricted mode since Phase 12 (`--require-pivot`, exit 77), and WASM/JS supervision is done (helpers in Phases 11/12); disposable-VM/deployment evidence remains open.
- [ ] Child နှင့် descendants များကို cgroup ထဲ attach လုပ်ရန် — supervisor တွင် `--cgroup-procs` attach code ပါပြီ၊ သို့သော် ဤ VM တွင် delegated cgroup root မရှိသဖြင့် kernel attach ကို verify မလုပ်နိုင်သေး
- [x] CPU, memory, swap, pids limits ကို cgroup v2 configuration အဖြစ်ရေးရန်; kernel exhaustion evidence — memory/CPU/FD exhaustion ကို rlimit ဖြင့် verify ပြီ၊ swap/pids cgroup evidence မပြီးသေး
- [x] Child-side user namespace နှင့် unprivileged UID/GID mapping primitive ထည့်ရန်; supervisor launch integration ပြီး — parent က child ၏ id maps ကို ရေးသည်၊ smoke test တွင် namespace inode ကွဲပြားကြောင်း verify ပြီ
- [x] Child-side mount namespace ကို private propagation အဖြစ်ပြင်ရန်; supervisor launch integration ပြီး
- [x] PID namespace ထည့်ရန် — supervisor က `CLONE_NEWPID` သုံးသည်၊ smoke test တွင် child PID 1 ဖြစ်ကြောင်း verify ပြီ
- [x] Network namespace ထည့်ရန် — supervisor က `CLONE_NEWNET` သုံးသည်၊ network-deny test တွင် TCP/UDP/DNS/IPv4/IPv6 deny ဖြစ်ကြောင်း verify ပြီ
- [x] Supplied runtime root ကို read-only bind-remount primitive ထည့်ရန်; pivot/chroot minimal root selection မပြီးသေး
- [x] Supplied workspace ကို သီးခြား writable bind mount primitive ထည့်ရန်; full host-root hiding မပြီးသေး
- [x] Host paths, secrets, Docker socket, application data မ inheritance ဖြစ်စေရန် — pivot_root minimal rootfs implemented (Phase 11): the old host root is detached after the pivot, so host paths are not visible at all; escape tests pass un-ignored in this VM. Fallback when the kernel refuses the pivot still warns-and-continues (fail-closed gap, see readiness gate).
- [x] `PR_SET_NO_NEW_PRIVS` သတ်မှတ်ရန် — supervisor harden chain တွင် ပါပြီး၊ supervised test အားလုံး pass ခြင်းက chain အောင်ကြောင်း ပြသည်
- [x] Linux capabilities drop လုပ်ရန် — CapEff 0 နှင့် CapBnd 0 ကို `supervised_capabilities_are_dropped` တွင် verify ပြီ
- [x] Runtime-specific seccomp profile ထည့်ရန် — Python allowlist ကို supervisor launch path တွင် ချိတ်ပြီ; WASM allowlist (base + thread creation for the helper's epoch timer) ကို `--seccomp-profile wasm` ဖြင့် supervisor launch path တွင် ချိတ်ပြီ (Phase 11); JS profile သတ်မှတ်ပြီးသော်လည်း out-of-process path မရှိသေး
- [x] Placeholder `seccompiler` dependency ကို real BPF compiler ဖြင့်အစားထိုးပြီး child-only WASM denylist filter ကို kernel က apply လုပ်ကြောင်း စမ်းသပ်ရန် — ယခု runtime-specific allowlist (Python) ဖြစ်ပြီး supervisor launch path တွင် ချိတ်ပြီ; WASM/JS profiles မချိတ်ရသေး
- [x] Default-deny network policy enforce လုပ်ရန် — network namespace + seccomp `socket` deny; TCP/UDP/DNS/IPv4/IPv6 test pass ပြီ
- [x] Filesystem access ကို explicit workspace/input/output mount များထဲတွင် ကန့်သတ်ရန် — pivot_root minimal rootfs (Phase 11): only `/usr` (read-only), `/workspace` + `/tmp` tmpfs, minimal `/dev`, `/proc`, `/sys`, `/etc` exist in the new root; escape tests pass un-ignored in this VM.
- [x] Process-tree cancellation နှင့် descendant cleanup ထည့်ရန် — process-group kill + descendant-killed-on-timeout test pass ပြီ
- [x] cgroup kill support အသုံးပြုရန်; supervisor `--cgroup-procs` attach နှင့် ချိတ်ပြီ၊ သို့သော် ဤ VM တွင် delegated cgroup root မရှိသဖြင့် kernel-level cgroup kill ကို verify မလုပ်နိုင်သေး
- [x] Stdout/stderr backpressure ထည့်ရန် — Phase 15: Python drain stops reading a stream after `output_bytes + 1 MiB` (`OUTPUT_FLOOD_MARGIN_BYTES` in `crates/sandbox-runtime/src/python.rs`), so a flooding child blocks on the OS pipe instead of the API copying/discarding forever; capture stays bounded, finite floods still complete truncated, execution still ends at its deadline. Unit test `drain_stream_stops_after_flood_margin` pins the bound. WASM/JS were already bounded (helper stdout cap / `OutputCapture` limit).
- [x] Output size cap ထည့်ရန် — adapter က output stream တစ်ခုချင်းစီကို truncate လုပ်သည်; `supervised_output_flood_is_truncated` တွင် verify ပြီ
- [x] Required isolation control မရှိပါက fail closed လုပ်ရန် — supervisor binary မရှိလျှင် `SandboxError::Isolation`၊ supervisor exit 77 ကို `Isolation` အဖြစ် map လုပ်သည်၊ restricted mode တွင် supervisor မပါဘဲ Python ကို reject လုပ်သည်
- [x] Trusted-development mode နှင့် restricted/production mode ခွဲထားရန်

### Exit gate

- [x] Supervisor မပါဘဲ explicit restricted/production/hostile-code mode မ run နိုင်ရန်
- [x] Isolation control ပျက်ပါက request ကို block လုပ်ရန် — `Runtime::execute` တွင် per-request gate ရှိပြီး supervisor failure ကို `SandboxError::Isolation` အဖြစ် ပြန်သည်
- [x] API process crash မဖြစ်ဘဲ child failure ကို handle လုပ်နိုင်ရန် — `supervised_child_crash_does_not_break_runtime` test pass ပြီ

## Phase 3 — Python and WASM Runtime Profiles

### Goal Runtime နှစ်ခုကိုသာ security profile ပြည့်စုံစွာ ထောက်ပံ့ရန်။
> လက်ရှိ WASM timeout/memory နှင့် Python child-process cleanup သည် baseline implementation ဖြစ်ပြီး full security profile မဟုတ်ပါ။ Phase 2 isolation ပြီးမှ runtime profile complete ဟု သတ်မှတ်မည်။
- [x] Python runtime startup command သတ်မှတ်ရန်
- [x] Python process-group cleanup ထည့်ရန်
- [x] Python environment template သတ်မှတ်ရန် — Phase 15: `PythonEnvTemplate` (`crates/sandbox-runtime/src/python_env.rs`, `CORTEXENV_PYTHON_ENV_TEMPLATE` TOML file or default), wired into the Python launch path (interpreter + `-I -S -` args + env passthrough after `env_clear`); invalid templates fail closed. Example `deploy/python-env.toml.example`, docs `docs/python-environment.md`.
- [x] Allowlisted packages ထည့်ရန် — pandas, polars, numpy, matplotlib, scipy လိုအပ်သလောက် — Phase 15: `allowlisted_packages` in the Python environment template (default stdlib-only; the five data packages are in the example template and parsed by test). The template documents availability; packages are installed into the image by the operator, imports of anything not installed fail with `ModuleNotFoundError`, and `pip install` cannot work (isolated mode, cleared env, no network).
- [x] Package installation ကို default ပိတ်ရန်
- [x] WASM/WASI runtime profile သတ်မှတ်ရန် — core WASM profile; WASI capabilities မပေးသေး
- [x] WASM epoch timeout ထည့်ရန်
- [x] WASM memory limit enforce လုပ်ရန်
- [x] Per-runtime filesystem/network policy သတ်မှတ်ရန် — Phase 15: `RuntimeProfile.filesystem_policy` per runtime (WASM: no filesystem, WASI preopens nothing; JS: no filesystem/file ops; Python: supervised ephemeral /workspace + /tmp tmpfs, /usr read-only) + `network: deny` for all three. See `docs/runtime-profiles.md`.
- [x] Per-runtime resource profile သတ်မှတ်ရန် — Phase 15: `RuntimeProfile.default_limits` per runtime (`Runtime::default_limits(language)`), pinned by test against `ResourceLimits::default()` (WASM/JS `process_count: 1` — guests spawn no OS processes). See `docs/runtime-profiles.md`.
- [x] Runtime version pinning ထည့်ရန် — Phase 15: `RuntimeProfile.pinned_version` (wasmtime 51.0.1, deno_core 0.338.0, python3 system interpreter), pinned by test `pinned_adapter_versions_match_cargo_lock` against `Cargo.lock`. See `docs/runtime-profiles.md`.
- [x] Runtime capability discovery ထည့်ရန် — `sandbox-runtime::runtime_profiles()` and [`docs/runtime-profiles.md`](docs/runtime-profiles.md)
- [x] Runtime startup, signal, timeout behavior document လုပ်ရန် — Phase 15: "Runtime startup, signal, and timeout behavior" section in `docs/runtime-profiles.md` (engine validation, V8 warmup, Python per-execution start, process-group kill, deadline kill semantics, flood behavior).
- [x] Unsupported runtime request ကို clear error ဖြင့် reject လုပ်ရန် — Phase 15: unknown runtime already returned 400; test now pins that the v1 error names the supported runtimes (wasm, javascript, python) in the message (`malformed_requests_are_rejected_before_execution`).

### Exit gate

- Python နှင့် WASM တို့အတွက် behavior matrix ပြီး
- Version pinning နှင့် resource/security profile test pass ဖြစ်ပြီး

## Phase 4 — Security Integration and Adversarial Testing

### Goal Security claim တစ်ခုချင်းစီအတွက် automated evidence ရှိစေရန်။
> Hostile-code tests များကို disposable, unprivileged Linux VM သို့မဟုတ် isolated CI runner တွင်သာ run ရန်။
- [x] Conditional benign Python supervisor namespace visibility smoke test ထည့်ရန် (deployment-dependent; not an escape test) — native `cortexenv-supervisor` နောက်တွင် run သည်
- [x] Unprivileged identity test ထည့်ရန် — smoke test တွင် child uid 0 (new user namespace) နှင့် CapEff 0 ဖြစ်ကြောင်း၊ caps test တွင် CapBnd 0 ဖြစ်ကြောင်း verify ပြီ
- [x] Absolute path escape test ထည့်ရန် — pivot_root minimal rootfs (Phase 11) ဖြင့် pass ဖြစ်ပြီ၊ `#[ignore]` ဖြုတ်ပြီ
- [x] Path traversal test ထည့်ရန် — `sandbox-core` test `workspace_rejects_traversal_and_cleans_up`: `safe_path("../outside")` ကို reject လုပ်ပြီး `nested/file.txt` ကို workspace အောက်မှာပဲ ထားကြောင်း verify ပြီ
- [x] Symlink escape test ထည့်ရန် — pivot_root minimal rootfs (Phase 11) ဖြင့် pass ဖြစ်ပြီ၊ `#[ignore]` ဖြုတ်ပြီ
- [x] Mount boundary test ထည့်ရန် — `supervised_mount_boundary_is_enforced`: `/usr` နှင့် `/sys` တွင် write ကို deny လုပ်ပြီး `/workspace` တွင် write ရကြောင်း verify ပြီ
- [x] Workspace ပြင်ပ read/write test ထည့်ရန် — pivot_root minimal rootfs (Phase 11) ဖြင့် pass ဖြစ်ပြီ၊ `#[ignore]` ဖြုတ်ပြီ (note: `/tmp` သည် sandbox အတွင်း private tmpfs ဖြစ်လို့ probe က host working directory အောက်က path ကို သုံးသည်)
- [x] Host secret visibility test ထည့်ရန် — pivot_root minimal rootfs (Phase 11) ဖြင့် pass ဖြစ်ပြီ၊ `#[ignore]` ဖြုတ်ပြီ
- [x] Docker socket visibility test ထည့်ရန် — pivot_root minimal rootfs (Phase 11) ဖြင့် pass ဖြစ်ပြီ၊ `#[ignore]` ဖြုတ်ပြီ
- [x] Network deny test — TCP, UDP, DNS, IPv4, IPv6 — `supervised_network_is_denied` pass ပြီ (IPv6 socket creation အပါအဝင်)
- [x] Proxy bypass test ထည့်ရန် — `supervised_proxy_env_is_not_inherited`: child env ကို clear လုပ်ထားလို့ (`env_clear`) proxy vars မပါဘူး၊ `PYTHONIOENCODING` သာ ပါတယ်လို့ verify ပြီ
- [x] CPU exhaustion test ထည့်ရန် — `supervised_cpu_exhaustion_times_out` pass ပြီ
- [x] Memory/swap exhaustion test ထည့်ရန် — memory ကို `RLIMIT_AS` ဖြင့် verify ပြီ (`supervised_memory_exhaustion_is_contained`); swap exhaustion ကို delegated cgroup ဖြင့်သာ verify နိုင်ပြီး ဤ VM တွင် မရှိသေး
- [x] Fork bomb/PID exhaustion test ထည့်ရန် — `supervised_fork_bomb_is_contained` pass ပြီ
- [x] File descriptor exhaustion test ထည့်ရန် — `supervised_fd_exhaustion_is_contained` pass ပြီ (RLIMIT_NOFILE 64 → EMFILE)
- [x] Disk/temp-file quota test ထည့်ရန် — `supervised_disk_quota_is_enforced`: `/workspace` tmpfs (64 MiB) ကို 1 MiB files ဖြင့် ဖြည့်ပြီး ENOSPC/EFBIG ဖြစ်ကြောင်း verify ပြီ
- [x] Stdout/stderr flood test ထည့်ရန် — `supervised_output_flood_is_truncated` pass ပြီ
- [x] Compile/startup/execution/shutdown timeout test ထည့်ရန် — Phase 13: `server_becomes_healthy_within_deadline`, `shutdown_drains_in_flight_job`, `shutdown_grace_expiry_reports_not_drained` (sandbox-api), `wasm_slow_compile_with_tiny_timeout_reports_timed_out` + control + `python_sleep_past_timeout_reports_timed_out_quickly` (sandbox-runtime) — all pass, pilot gate 7/7
- [x] Child-only seccomp-BPF primitive test ထည့်ရန် — filter တပ်ထားသော thread တွင် `getpid` ကို deny လုပ်ကြောင်း စစ်ဆေးရန်
- [x] Runtime-specific seccomp deny test ကို dedicated supervisor နှင့် disposable Linux deployment တွင် စမ်းရန် — `supervised_seccomp_denies_mount_and_ptrace` pass ပြီ (mount/ptrace → EPERM); disposable VM evidence မပြီးသေး
- [x] Capability and privilege-escalation test ထည့်ရန် — `supervised_capabilities_are_dropped` pass ပြီ
- [x] Child crash/kill နောက် API process survival test ထည့်ရန် — `supervised_child_crash_does_not_break_runtime` pass ပြီ
- [x] Concurrent execution isolation test ထည့်ရန် — `supervised_concurrent_executions_have_separate_workspaces` pass ပြီ
- [x] Cross-principal job/result access test ထည့်ရန် — Phase 12: `tenant_isolation_between_jwt_principals` တိုးချဲ့ပြီး — Bob (user) က Alice (developer) ရဲ့ job ကို GET/list/DELETE/cancel လုပ်လို့မရ (404/403), artifact download လည်း မရ (404); Carol (operator) က download လုပ်လို့ရ (200, bytes verified)။ JWT principals အတွက် cover ဖြစ်; API-key principals က `job_visible_to` လမ်းကြောင်းတူပဲ သုံးတယ်
- [x] Request parser နှင့် runtime adapter fuzz test ထည့်ရန် — Phase 12: seeded deterministic fuzz tests (fixed-seed xorshift, replayable) — contract input 256 ခု (random bytes + mutated valid requests) က parser/validator ကို panic မဖြစ်စေ၊ random WASM module 64 ခု safely reject ဖြစ်၊ random JS source 16 ခု deadline အတွင်း normal result ပြန်။ cargo-fuzz/nightly campaign က optional follow-up အဖြစ် ကျန်သေး
- [x] Dependency audit, SBOM, image scan, secret scan ထည့်ရန် — `cargo-audit` ကို ဒီ VM မှာ install လုပ်လို့ မရဘူး (aws-lc-sys C build fails); အစားထိုး RustSec advisory-DB audit script (`~/workspace/cortexenv-check/.audit/audit.py`) ဖြင့် စစ်ပြီး 2026-12-09 (Phase 11): audit script bug ပြင်ပြီး (multi-line `patched` array ကို parse မလုပ်မိလို့ findings အမှားများနေ) — true findings 69 (wasmtime 57) ကနေ wasmtime 28.0.1/24.0.13 → 51.0.1 major upgrade + unused wasi-common ဖြုတ်ပြီး findings 7 ခု (wasmtime 0) ကျန်ပြီ; ကျန် 7 ခုလုံး unmaintained crates (adler, bincode, chrono, paste, zbus_names, zvariant, zvariant_derive) — patch မရှိ၊ transitive only။ 511 packages, 236 advisories checked။ SBOM ကို `docs/sbom.json` တွင် ထုတ်ပြီ၊ audit report ကို `docs/dependency-audit.json` တွင် သိမ်းပြီ။ Secret scan (grep-based): hardcoded secret/private key/token မတွေ့ဘူး၊ `.env` file မရှိဘူး။ Image scan (container): Phase 24 evidence — CI run 75 (commit ccc7dfae, 2026-12-11) is the first fully-green run: Ubuntu + Windows tests pass, Docker build + smoke test pass, and the Trivy image scan PASSes with 0 CRITICAL findings (target `cortexenv:ci`, debian 12.15); Trivy had never run before run 75 (Docker job skipped on Windows/Ubuntu failures in runs 70–74, then the `aquasecurity/trivy-action@0.24.0` pin was a nonexistent tag, fixed in 732c330e to the v0.36.0 commit SHA)
- [x] Security claim → test → evidence matrix ပြုလုပ်ရန် — `docs/security-evidence-matrix.md` တွင် Phase 2 rows များကို supervisor evidence ဖြင့် update ပြီ (2026-12-09); WASM/JS နှင့် filesystem rows မပြီးသေး
- [x] Add guarded namespace and kernel-seccomp smoke scripts that never submit code to the API.
- [x] Add a read-only cgroup v2 controller/delegated-root preflight to the Phase 1 smoke runner.
- [ ] Run the smoke scripts in the supported disposable Linux VM/CI environment and attach versioned evidence.
- [x] Phase 2 control-by-control evidence matrix ကို child supervisor controls နှင့် ချိတ်ရန်
- [ ] Independent security review ပြုလုပ်ရန်
- [x] Known limitations နှင့် disclosure policy ထုတ်ပြန်ရန် — docs/pilot/notice.md (honest limits) + docs/pilot/release-gate.md (PASS/FAIL per item) (Phase 10)

### Exit gate

- Critical isolation test များ အားလုံး pass ဖြစ်ပြီး
- Known critical/high findings မကျန်ရှိဘဲ
- Security reviewer sign-off ရရှိပြီး

## Phase 5 — Reliable Job API and Durable Storage

### Goal Restart ပြီးနောက် jobs, artifacts, audit information မပျောက်စေရန်။
- [x] Queue နှင့် execution worker ကို ခွဲရန် — bounded mpsc queue (`CORTEXENV_JOB_QUEUE_CAPACITY`, default 128) + dispatcher task + worker tasks (execution-slot semaphore)
- [x] Durable job records ထည့်ရန် — `crates/sandbox-api/src/durable.rs` `JobStore`: `jobs/<uuid>.json` atomic tmp+rename+fsync, `CORTEXENV_DATA_DIR` ဖြင့် ဖွင့်၊ မရှိရင် in-memory mode
- [x] Explicit state transition validation ထည့်ရန် — `transition_allowed()` + `StoreError::IllegalTransition`; Queued → Starting → Running → Completed/Failed/TimedOut/Cancelled, retry အတွက် Running/Starting → Queued သာ ခွင့်ပြု
- [x] Job cancellation API ထည့်ရန် — `POST /v1/executions/:id/cancel` (Queued/Starting → Cancelled တိုက်ရိုက်, Running → abort)
- [x] Supervisor cancellation path ချိတ်ရန် — inner task AbortHandle; abort လုပ်ရင် Python child က `kill_on_drop` + process-group guard ဖြင့် သေ (worker က Cancelled အဖြစ် finalize လုပ်)
- [x] Idempotency key ထည့်ရန် — `Idempotency-Key` header; same key + same request (id မပါ) → same job id, different request → 409; file-backed + in-memory map
- [x] Safe retry behavior သတ်မှတ်ရန် — transient failures (`Isolation`/`Internal`) သာ retry, max 3 attempts, 100ms × attempts backoff; user-code failures ဘယ်တော့မှ retry မလုပ်
- [x] Queue backpressure ထည့်ရန် — bounded channel + `try_send`; ပြည့်ရင် 503 `job queue is full` (+ `cortexenv_queue_rejected_total` metric)
- [x] Orphan-job recovery ထည့်ရန် — open လုပ်ချိန် Running/Starting → Failed (`interrupted by service restart`); Queued jobs ကို ပြန် enqueue
- [x] Worker heartbeat ထည့်ရန် — `workers/heartbeat-dispatcher.json` (5s interval) + `cortexenv_worker_heartbeat_age_seconds` metric
- [x] Graceful draining ထည့်ရန် — `AppState::shutdown()` (queue ပိတ် + in-flight jobs ကို grace period အထိ စောင့်)၊ main.rs က SIGTERM/SIGINT ကို ဖမ်း (`CORTEXENV_SHUTDOWN_GRACE_SECS`, default 30)
- [x] PostgreSQL သို့မဟုတ် equivalent durable database ထည့်ရန် — file-backed durable store (single-node equivalent; Postgres ကို ဒီ VM မှာ မရနိုင်ဘူး — migration ကို future option အဖြစ် မှတ်ထား)
- [x] Object storage ထည့်ရန် — content-addressed artifact store (`artifacts/<sha256>`, filesystem object store, single-node equivalent)
- [x] Artifact metadata, checksum, expiry ထည့်ရန် — `ArtifactMeta` (sha256, size, media_type, owner, job_id, created_at, expires_at); runtime က Python workspace မှ requested artifacts ကို စုဆောင်း (exit 0 သာ, 10 MiB cap)
- [x] Execution history pagination ထည့်ရန် — `GET /v1/executions?limit=&cursor=` (newest-first, owner-scoped)
- [x] Retention and deletion worker ထည့်ရန် — hourly sweeper (terminal jobs > retention days, expired artifacts) + `DELETE /v1/executions/:id` (terminal jobs သာ)
- [x] Backup and restore procedure ရေးရန် — `docs/durable-jobs.md` + CLI `cortexenv backup/restore/migrate/jobs`
- [x] Restore drill တကယ် run ရန် — durable test `backup_restore_round_trip_and_checksum_verification` + CLI smoke (migrate → backup → restore → jobs)
- [x] Database migration rollback test ထည့်ရန် — `migration_v1_to_v2_and_rollback_via_backup`: v1 record ကို v2 သို့ migrate လုပ်ပြီး pre-migration backup မှ restore လုပ်ရင် v1 ပြန်ရ

### Exit gate

- Service restart နောက် job/result/artifact မပျောက်ရန်
- Cancel, retry, timeout, recovery flow အားလုံး test pass ဖြစ်ရန်
- Backup restore test အောင်မြင်ရန်

## Phase 6 — Authentication, Authorization, Audit, and Quota

### Goal User/job/organization data များကို မှန်ကန်စွာ ခွဲခြားထိန်းချုပ်ရန်။
- [x] User, organization, project, service account model သတ်မှတ်ရန် (Phase 16: project model done — `Project { id, name, org, owner, members, daily_execution_limit, storage_limit_bytes, created_at }` + durable `ProjectStore` (`projects/<uuid>.json`, atomic tmp+rename+fsync), CRUD + member management + `GET /v1/projects/:id/quota` via `crates/sandbox-api/src/projects.rs`; user/org/service-account done in Phase 6)
- [x] API key authentication ထည့်ရန် (Phase 6: static key + principals-file service-account keys, constant-time compare)
- [ ] JWT/OIDC ကို pilot မတိုင်မီ ထည့်ရန် (partial: HS256 JWT done in Phase 6; OIDC still BLOCKED in Phase 16 — needs an external IdP; no OIDC discovery, provider integration, or federated login exists. Auth remains HS256 JWT + API keys; see docs/projects.md. Do not claim OIDC as working.)
- [x] User, developer, operator, administrator roles သတ်မှတ်ရန် (Phase 6: hierarchical roles in `auth.rs`)
- [x] Role-based authorization ထည့်ရန် (Phase 6: metrics Operator+, upload Developer+, audit read Administrator, delete-any Administrator)
- [x] Per-user/project/organization quota ထည့်ရန် (Phase 16: per-project done — daily execution limit enforced on sync/async execute via `project_id` (429 when exceeded, checked together with principal/org limits before any counter moves), storage limit enforced on artifact uploads (413) and runtime-collected artifacts (skipped + warned), `GET /v1/projects/:id/quota` shows usage vs limits, per-project counters in `quota/usage.json` rebuilt from the job store; per-user + per-org done in Phase 6, daily quota durable in Phase 14; still single-node only)
- [x] Distributed rate limit လိုအပ်ချက် သတ်မှတ်ရန် — Phase 15: requirements defined in `docs/distributed-rate-limit.md` (single enforcement point, fail-closed on store loss, ≤10 ms p99, atomic check-and-record, durability, tenant scoping; Redis/Postgres/leader options undecided). No distributed store implemented.
- [x] Job, workspace, file, artifact ownership checks ထည့်ရန် (Phase 6: `job_visible_to` owner-or-Operator+ checks on get/list/cancel/delete/upload/download/stream)
- [x] Audit event schema သတ်မှတ်ရန် (Phase 6: hash-chained JSONL schema in `audit.rs`)
- [x] Login, execution, download, policy change, deletion event များ audit လုပ်ရန် (DONE Phase 19: general policy-change endpoint `PATCH /v1/projects/:id/policy` (owner or Operator+ only, at least one field must change, 400 otherwise) records `project.policy_changed` with before/after values, pinned by test `project_policy_changes_are_audited`; membership events were already done in Phase 18. OpenAPI + docs/projects.md updated.)
- [x] Audit log append-only policy သတ်မှတ်ရန် (Phase 6: append-only JSONL with SHA-256 hash chain + `verify()`)
- [x] Logs, artifacts, stdout/stderr ထဲ secret redaction ထည့်ရန် — server logs, audit details, error messages always redacted (Phase 6); Phase 27 completes the item with opt-in guest-output redaction: `CORTEXENV_REDACT_GUEST_OUTPUT=true` secret-redacts guest stdout/stderr and UTF-8 artifact bytes before return/persistence (sync + async paths, manifest sha/size patched to the stored bytes; binary artifacts never altered). Default OFF so guest output stays byte-faithful unless the operator opts in — see docs/safe-defaults.md
- [x] Tenant-isolation tests ထည့်ရန် (Phase 6: `tenant_isolation_between_jwt_principals` + audit admin test)
- [x] Data retention and deletion enforcement ထည့်ရန် (Phase 5 retention sweep + Phase 6 delete role gate)

### Exit gate

- User A က User B ၏ job/file/artifact/log မမြင်နိုင်ရန်
- Audit event များ ပြန်စစ်နိုင်ရန်
- Quota နှင့် authorization test pass ဖြစ်ရန်

## Phase 7 — Observability and Operations

### Goal Production pilot ကို စောင့်ကြည့်၊ ပြန်လည်ပြုပြင်၊ incident ဖြေရှင်းနိုင်ရန်။
- [x] Structured JSON logs ထည့်ရန် — `sandbox_api::observability::init_logging` (JSON via tracing-subscriber, `CORTEXENV_LOG`/`RUST_LOG`, default `info`); Phase 7.
- [x] Request, execution, job, tenant, trace correlation ID ထည့်ရန် — `x-request-id` on every response, `http_request` span + `http_response` log line per request, execution/job ids join logs, metrics, and audit; Phase 7.
- [x] OpenTelemetry traces ထည့်ရန် — Phase 14: real OTLP/HTTP+JSON export (`crates/sandbox-api/src/otel.rs`, `CORTEXENV_OTLP_ENDPOINT`, spans `execute.sync`/`execute.async`/`job.run` + `http_request`, OTLP counters/histograms mirroring `ApiMetrics`); verified against a local stub collector in tests and a live server smoke test.
- [x] Metrics ထည့်ရန် — see sub-items; Phase 7 added artifact upload/download, audit-event, auth-failure, resource-kill, retention, and cold-start counters; Phase 7.
- [x] Queue latency — `cortexenv_queue_wait_ms_sum/count` + `cortexenv_queue_depth`; Phase 5/7.
- [x] Cold start — `cortexenv_cold_start_ms` gauge, set by the server binary (process start to router ready); Phase 7.
- [x] Runtime duration — `cortexenv_execution_duration_ms_sum/count`; Phase 5/7.
- [x] Timeout count — `cortexenv_executions_timed_out_total`; Phase 5/7.
- [x] Isolation failure — `cortexenv_executions_isolation_failed_total`; Phase 2/7.
- [x] Resource kill — `cortexenv_executions_resource_killed_total` (deadline kill path; equals timeouts); Phase 7.
- [x] Artifact upload/download — `cortexenv_artifacts_uploaded_total` / `_downloaded_total`; Phase 7.
- [x] Error rate — `cortexenv_executions_failed_total` + `cortexenv_api_requests_total`; alert `CortexEnvHighErrorRate`; Phase 7.
- [x] Metrics endpoint ကို private/authenticated လုပ်ရန် — Operator+ only since Phase 6; Phase 7 adds the metric coverage around it.
- [x] Dashboards ထည့်ရန် — `monitoring/grafana-dashboard.json` (5 panels); Phase 7. Import-only; not run against live Prometheus.
- [x] Alert rules ထည့်ရန် — `monitoring/prometheus-rules.yml` (6 alerts); Phase 7. Parse-checked only.
- [x] Startup configuration validation ထည့်ရန် — security mode is rejected before the API runtime starts when the supervisor is unavailable.
- [x] Safe defaults သတ်မှတ်ရန် — Phase 15: `docs/safe-defaults.md` pins every default (mode, network deny, pip off, output/timeout/memory caps, queue bounds, open-auth dev default, audit always-on, metrics Operator+, LLM unconfigured, delete approval opt-in) with the tests that assert each row; `resource_limit_defaults_are_pinned` added in `sandbox-common`.
- [x] Step-by-step local/API/Docker/security-smoke usage guide ရေးရန် — [`docs/quickstart.md`](docs/quickstart.md)
- [x] TLS/reverse proxy deployment guide ရေးရန် — `docs/operations.md` (Caddy + nginx); Phase 7. Not tested end-to-end in this VM.
- [ ] Release artifacts pin/sign/scan လုပ်ရန် — pin: `Cargo.lock` committed, versions pinned in profiles (Phase 15); scan: RustSec audit script + SBOM (`docs/dependency-audit.json`, `docs/sbom.json`) + Trivy CI step (commit 7b0de3e; pin fixed 732c330e; first scan evidence: CI run 75 (commit ccc7dfae, 2026-12-11) is the first fully-green run: Ubuntu + Windows tests pass, Docker build + smoke test pass, and the Trivy image scan PASSes with 0 CRITICAL findings (target `cortexenv:ci`, debian 12.15)). Sign: still open — needs an operator-held signing key; no release is signed. What IS wired (Phase 16, PUSHED to main in commit 40260c27): `scripts/release-checksums.sh` (build/checksum/verify; bundle = 6 release binaries + sbom.json + dependency-audit.json + SHA256SUMS, refuses a stale SBOM — verified on real release build 2026-12-09, 29m19s, verify 8/8 OK, tamper detected) + `scripts/release-sign.sh` (cosign/GPG when a key is configured, else prints "signing skipped: no key configured" and exits 0 — skip path verified) + `docs/release-signing.md` (operator key setup, CI snippet for the `release` job in `.github/workflows/release.yml` — must be added via GitHub web UI, snapshot push rejects workflow files). SBOM regenerated 2026-12-09 from current Cargo.lock (527 pkgs, same 7 known unmaintained findings) and IS on main since 40260c27. Still needs: operator generates a cosign key pair, commits cosign.pub, stores COSIGN_PRIVATE_KEY as a GitHub secret, and the CI snippet added via web UI.
- [x] Incident response runbook ရေးရန် — `docs/operations.md`; Phase 7. Not drilled.
- [x] Upgrade/rollback runbook ရေးရန် — `docs/operations.md`; Phase 7. Not drilled.
- [x] Capacity planning guide ရေးရန် — `docs/operations.md`; Phase 7.
- [x] SLO သတ်မှတ်ရန် — availability, completion, latency, isolation failure — pilot SLO table in `docs/operations.md`; Phase 7.

### Exit gate

- Operator တစ်ယောက်က dashboard နှင့် logs ဖြင့် failure ကို ရှာနိုင်ရန်
- Incident, rollback, restore procedure များ လက်တွေ့စမ်းပြီးဖြစ်ရန်

## Phase 8 — Private AI Data Analyst MVP Web Application

### Goal Login မှ result/export အထိ user workflow တစ်ခုလုံး အဆုံးမှအဆုံး ပြီးစီးရန်။
- [x] Web frontend project ဖန်တီးရန်
- [x] Versioned CortexEnv API client ထည့်ရန်
- [x] Login/logout/session management ထည့်ရန်
- [x] Organization/project selection ထည့်ရန်
- [x] Workspace creation ထည့်ရန်
- [x] CSV/JSON/Parquet upload ထည့်ရန်
- [x] File size/type validation ထည့်ရန်
- [x] Python analysis workspace ထည့်ရန်
- [x] Natural-language AI chat interface ထည့်ရန်
- [x] File attachment နှင့် tool/execution activity ပြရန်
- [x] Run, stop, cancel, retry, rerun controls ထည့်ရန်
- [x] Live stdout/stderr console ထည့်ရန်
- [x] WebSocket reconnect နှင့် polling fallback ထည့်ရန်
- [x] Table result rendering ထည့်ရန်
- [x] Chart/image result rendering ထည့်ရန်
- [x] HTML/PDF report artifact rendering ထည့်ရန်
- [x] Artifact download ထည့်ရန်
- [x] Execution history, search, filter, pagination ထည့်ရန်
- [x] Timeout/resource/isolation error ကို user နားလည်အောင် ပြရန်
- [x] User/team usage and quota dashboard ထည့်ရန်
- [x] Data deletion/export control ထည့်ရန်
- [x] English/Burmese localization ထည့်ရန်
- [x] Accessibility နှင့် responsive layout စစ်ရန် — Phase 16: static pass done (lang, viewport, skip link, focus rings, labelled controls, alt text, breakpoints) + in-browser checks in `web/tests/e2e/a11y.spec.ts` (7 passed, incl. 390 px no-overflow + `lang` switching); 2 cheap fixes landed (`<html lang>` follows locale, brand is a real `h1`). Human visual/keyboard/screen-reader pass still open (see `docs/frontend-e2e.md`).
- [x] Frontend unit/integration/E2E tests ထည့်ရန် — unit: `web/` npm test 63 passed (Phase 18 re-verified); E2E: real browser E2E (`npm run test:e2e`, 39 passed: login 6, run 5, history 4, usage 2, a11y 7, upload 3, live WS stream + reconnect 2, API-level 10) against a live local API server + built frontend; docs in `docs/frontend-e2e.md`. The debug server binary is built from the current working tree; the old rate-limiter bug (burst 20, 1 req/10 s) was fixed in Phase 17 (real 10 req/s now).

### Exit gate

- Test user တစ်ယောက်သည် login → upload → ask → execute → view → download workflow ကို အောင်မြင်စွာ ပြီးစီးနိုင်ရန်

## Phase 9 — AI Agent Guardrails and Data-Analysis Quality

### Goal AI agent က ပြင်ပ data, tools, secrets များကို မထိန်းချုပ်နိုင်ဘဲ ပြန်လည်ပြင်ဆင်နိုင်သော analysis workflow တည်ဆောက်ရန်။
- [x] Agent step/time/token/execution budgets ထည့်ရန် — `sandbox-agent/src/budgets.rs` + ReAct loop: step/wall-time/model-call/token/repair budgets, exhaustion is a terminal error (Phase 9)
- [x] AI-generated code ကို untrusted input အဖြစ် သတ်မှတ်ရန် — `RuntimeTool` → sandbox `Runtime` only, `NetworkPolicy::Deny` forced, no host-exec path (Phase 9)
- [x] Execution output မှ prompt injection boundary ထည့်ရန် — `sandbox-agent/src/injection.rs`: scan + quarantine marker before output re-enters model context, injection-sample tests (Phase 9)
- [x] Tool allowlist ထည့်ရန် — `sandbox-agent/src/tools.rs`: only execute_code / read_artifact / read_workspace_file, deny-by-default, checked before dispatch (Phase 9)
- [x] File read/write policy ထည့်ရန် — `sandbox-agent/src/policy.rs`: workspace-only, no host paths/secrets/Docker socket (Phase 9)
- [x] External network request ကို default ပိတ်ရန် — ReAct loop forces `NetworkPolicy::Deny` on every agent request, multi-execution test (Phase 9)
- [x] Secret access ကို default ပိတ်ရန် — `sandbox-agent/src/secrets.rs`: task + tool feedback redacted before the model sees them (Phase 9)
- [x] Destructive action approval gate ထည့်ရန် — `sandbox-api/src/approvals.rs` + `POST/GET /v1/approvals`, approve/deny endpoints, single-use + expiry, `DELETE` gate behind `CORTEXENV_REQUIRE_DELETE_APPROVAL`, web Approvals card (Phase 9)
- [x] Error → repair → rerun → final result flow ထည့်ရန် — bounded repair attempts in the ReAct loop, `RepairBudgetExhausted` terminal error (Phase 9)
- [x] Partial result behavior သတ်မှတ်ရန် — `AgentOutcome::steps` + `partial` flag: what completed and what failed, never presented as final (Phase 9)
- [x] Model/provider config ကို secret မ hard-code ဘဲ ထည့်ရန် — `sandbox-agent/src/config.rs`: `CORTEXENV_LLM_*` env only, fails closed when missing (Phase 9)
- [x] AI result reproducibility metadata ထည့်ရန် — `RunMetadata` on every outcome: prompt SHA-256, model, runtime, template/policy versions (Phase 9)
- [x] Prompt, model, runtime, template, policy version မှတ်တမ်းတင်ရန် — `RunMetadata` (`react-v1` / `guardrails-v1`) (Phase 9)
- [x] Data-analysis correctness sample suite ထည့်ရန် — `sandbox-agent/src/correctness.rs`: 5 known-answer CSV tasks run through the agent path (Phase 9)
- [x] Hallucinated result warning ထည့်ရန် — `AnalysisVerdict`: claimed numbers checked against values recomputed from execution stdout (Phase 9)
- [x] User approval မရှိဘဲ result ကို final အဖြစ် မတင်ရန် — `AgentOutcome::is_final()` false until `approve_final(approval_id)`; web UI shows Draft until approved (Phase 9)
- [x] Stateful agent sessions ထည့်ရန် — Phase 14: ReAct conversation/tool state persists across runs (`sandbox-agent/src/sessions.rs` + `sandbox-api/src/sessions.rs`, file-backed `sessions/<uuid>.json`, `POST/GET /v1/agent/sessions`, `GET/DELETE /v1/agent/sessions/:id`, CLI `cortexenv agent session ...`); HTTP run endpoint added in Phase 15 (`POST /v1/agent/sessions/:id/run`, package cycle fixed by moving the session store to `sandbox-common`; see `docs/agent-sessions.md`)..

### Exit gate

- Common analysis tasks အတွက် success rate သတ်မှတ်ချက် ပြည့်မီရန်
- Prompt injection နှင့် unsafe tool-call tests pass ဖြစ်ရန်

## Phase 10 — Trusted Pilot and Release Gate

### Goal Controlled users နှင့် production-like private environment တွင် pilot လုပ်ရန်။
- [x] Pilot environment သီးခြားတည်ဆောက်ရန် — docker-compose.pilot.yml + pilot.env.example + deploy/Caddyfile.pilot; compose parses (PyYAML), bring-up steps documented; live bring-up on a staging host still pending (no Docker in this VM) (Phase 10)
- [ ] 5–10 trusted users ရွေးရန် — OPEN: roster template + provisioning script ready (6 example principals tested); real users must be selected by the operator (Phase 10)
- [x] Sample datasets နှင့် real-but-approved datasets ပြင်ဆင်ရန် — pilot-data/sales.csv + customers.csv (synthetic, known answers verified) + onboarding rules for real datasets (Phase 10)
- [x] Onboarding guide ရေးရန် — docs/pilot/onboarding.md (Phase 10)
- [x] Privacy, retention, acceptable-use notice ထုတ်ပြန်ရန် — docs/pilot/notice.md; retention corrected to code defaults (jobs 30d, artifacts 30d) (Phase 10)
- [x] Support and issue-triage process သတ်မှတ်ရန် — docs/pilot/support.md (Phase 10)
- [x] Pilot metrics စုရန် — scripts/pilot-metrics.sh (JobStore + feedback file; verified on real gate data + synthetic data) (Phase 10)
- [x] Task success rate — exit_code == 0 / terminal jobs (66.7% on gate data: 2/3) (Phase 10)
- [x] Completion rate — terminal / admitted (100% on gate data: 3/3) (Phase 10)
- [x] Median/p95 latency — execution duration + queue wait (gate data: median 31 ms / p95 50 ms; queue wait 2 ms) (Phase 10)
- [x] Timeout rate — timed_out / terminal (0% on gate data) (Phase 10)
- [x] Failure recovery rate — retried jobs ending exit 0 / retried jobs (gate data: n/a, no retried jobs; verified on synthetic data: 1/1) (Phase 10)
- [x] Cost per successful task — wall-clock proxy at operator-set rate (gate data: $0.000001/task at $0.10/CPU-hour) (Phase 10)
- [ ] User satisfaction — OPEN: collector ready in scripts/pilot-metrics.sh; no feedback yet (no pilot users, no pilot-data/feedback.jsonl) (Phase 10)
- [x] Security regression suite ကို pilot release မတိုင်မီ run ရန် — scripts/pilot-gate.sh 7/7 PASS (G2 191 passed/0 failed/7 ignored; G3 adversarial 26 passed, no vacuous supervisor skips) (Phase 10)
- [x] Backup/restore ကို pilot data ဖြင့် verify လုပ်ရန် — G4/G5: 3 pilot jobs + 8 audit events + 1 artifact survived; audit chain OK on original + restored (Phase 10)
- [x] Pilot blockers ပြင်ရန် — gate found 4 supervised-test failures (signal reporting, artifact copy-back, 2 test-expectation fixes) + 2 gate-script bugs + retention doc inconsistency (7 vs 30 days); all code-doable ones fixed in this VM (Phase 10)
- [x] Operating procedures update လုပ်ရန် — docs/operations.md pilot procedures section (bring-up, provisioning, metrics cadence, backup schedule, incidents, teardown) (Phase 10)
- [ ] External beta မလုပ်မီ security release gate pass ဖြစ်ကြောင်း အတည်ပြုရန် — OPEN: gate is red by design; see docs/pilot/release-gate.md items 13–25 (pivot_root, cgroup evidence, wasmtime, independent review, V8 segfault, staging verification) (Phase 10)

### End-user readiness gate
- [x] Security mode နှင့် deployment assumptions ရှင်းလင်းပြီး — security.rs fail-closed modes + pilot compose (restricted) + docs (Phase 10)
- [x] Required isolation controls မရှိပါက fail closed ဖြစ်ပြီး — Phase 12: pivot-refused က restricted mode မှာ fail closed ဖြစ် (`--require-pivot`, exit 77 → `SandboxError::Isolation`); procfs-mask နဲ့ root-read-only degradations က warning ပဲ ကျန်သေး (proc mask က host proc files ကို hide လုပ်တယ်၊ root_readonly က restricted mode မရောက်တဲ့ legacy layout မှာပဲ သက်ရောက်တယ်)
- [x] Security integration tests pass ဖြစ်ပြီး — Phase 12: non-ignored tests pass in this VM (G2 226, G3 35 with CORTEXENV_REQUIRE_SUPERVISOR=1 so no vacuous skips), 5 escape tests pass un-ignored, cross-principal test + fuzzer done; disposable-VM/staging evidence still missing (separate items 22/25)
- [x] API v1, schema, SDK contract versioned ဖြစ်ပြီး — Phase 13: API v1 frozen + JobStore schema v2, Python + TypeScript SDKs exist under `sdks/` (both 31 tests passing) and MCP server under `crates/sandbox-mcp/`; OpenAPI corrected to the real wire shapes (bare ExecutionResult sync, bare UUID async, artifacts accepted)
- [x] Jobs, files, artifacts, audit events restart ပြီးနောက် survive ဖြစ်ပြီး — Phase 5 durable store + G4/G5 round-trip proof (Phase 10)
- [x] Backup/restore tested ဖြစ်ပြီး — G4/G5 on pilot data (Phase 10)
- [ ] Monitoring, alerts, runbooks ပြီးပြီး — OPEN: written (Phase 7) but not evaluated against live Prometheus and not drilled on a staging host (Phase 10)
- [x] GUI တွင် login, upload, execution, output, history, export ပြည့်စုံပြီး — DONE Phase 19: Parquet analysis gap closed — server endpoint `POST /v1/datasets/analyze` (`parquet` crate 60.2.0 Row API, schema + row counts + 5 sample rows, 10 MB cap, 400/413, nothing persisted) + web UI auto-analysis on upload with columns/row count/preview table + E2E test (`web/tests/e2e/upload.spec.ts`, 4/4 incl. new Parquet test; full E2E 40/40). Known limit, NOT part of this item: code generation for Parquet datasets is still unavailable — the Python runtime has no Parquet reader, so the composer still needs CSV/JSON (dedicated `chat.parquetNoCodegen` message); preview/analysis works. (Earlier: Phase 16 + 17 + 18 — browser E2E covers login, execution, output, history, export; WS auth done Phase 18.)
- [x] Error/reconnect behavior tested ဖြစ်ပြီး — DONE (Phase 18): error paths browser + API E2E covered (bad credential, timeout, cancel, rate-limit, 404/400/401); WS reconnect NOW browser-tested — `?token=` query auth lets the browser hold a live WS, and `web/tests/e2e/stream.spec.ts` proves it streams the terminal status as a real WS frame and that closing the socket once mid-run reconnects (second socket opens, WS_RECONNECT_DELAYS_MS/MAX_WS_ATTEMPTS) and still reaches `completed`
- [x] Privacy, retention, deletion, acceptable-use policy ထုတ်ပြန်ပြီး — docs/pilot/notice.md (Phase 10)
- [x] Installation/upgrade documentation ပြီးပြီး — quickstart + operations upgrade runbook + pilot bring-up docs (Phase 10; staging-host install not yet exercised)
- [ ] Reference product trusted pilot အောင်မြင်ပြီး — OPEN: pilot has not run yet; gate passes in this VM but must be re-run on the staging host first (Phase 10)
- [x] Limitations ကို README/product documentation တွင် ရိုးသားစွာ ဖော်ပြပြီး — README + docs/pilot/notice.md + docs/pilot/release-gate.md (Phase 10)

# Deferred Backlog — MVP ပြီးမှသာ စဉ်းစားရန်

## Runtime expansion
- [x] JavaScript/TypeScript — JavaScript since Phase 11/12 (`deno_core` out-of-process helper); TypeScript Phase 24: `Language::TypeScript`, transpiled with `deno_ast` 0.54.0 (type-stripping only, NO type checking — like `deno run` without `--check`; a wrong annotation still runs, proven by test) and executed on the exact JavaScript path. Supervised: transpilation happens inside `cortexenv-js-helper` behind the JavaScript seccomp allowlist (`typescript: true` in the helper request), so untrusted TS is never parsed in the API process; trusted in-process path transpiles in the adapter. TS syntax error = guest failure exit 1 with the parse message on stderr. Wired into contract enum, runtime profile (5 profiles, pinned_version locked to Cargo.lock by test), restricted-mode allowlist, OpenAPI, web/TS/Python SDK types, MCP enums, agent prompt, README, `docs/runtime-profiles.md`; 6 new tests (3 helper + 3 runtime); workspace 330 passed, pilot gate 7/7. Note: `deno_ast` 0.47 does not compile against current serde (`serde::__private` removed) — 0.54.0 is the pinned version
- [x] Shell/Bash — Phase 20: `Language::Shell` (`crates/sandbox-common`), `crates/sandbox-runtime/src/shell.rs` (`bash --noprofile --norc -s` on stdin, `CORTEXENV_SHELL` override, non-bash shells get plain `-s`, cleared env except `PATH=/usr/bin:/bin`), Shell seccomp allowlist (`crates/sandbox-core/src/linux/seccomp.rs`, Python's set as a separate named profile), supervisor `--seccomp-profile shell` pre-exec, `restricted` mode allows Shell, shared child machinery extracted to `crates/sandbox-runtime/src/child.rs` (Python + Shell share one runner); 9 new runtime tests incl. supervised echo/pipes/substitution, `/dev/tcp` EPERM denial, restricted-mode dispatch, artifact collection; wired into openapi, web/TS/Python SDKs, MCP server, agent prompt, README, `docs/runtime-profiles.md`; workspace 319 passed, pilot gate 7/7
- [x] R/Julia — Phase 25: `Language::R`/`Language::Julia`, `crates/sandbox-runtime/src/interpreted.rs` (`Rscript --vanilla -` / `julia --startup-file=no --history-file=no -`, source on stdin, no startup files, cleared env except `PATH=/usr/bin:/bin` + workspace `HOME`, Julia depot in workspace + `JULIA_NUM_THREADS=1`), R/Julia seccomp allowlists (Python set as separate named profiles), supervisor `--seccomp-profile r|julia` pre-exec, `restricted` mode allows both. Host interpreter, NOT bundled: `CORTEXENV_RSCRIPT`/`CORTEXENV_JULIA` override or PATH search; missing interpreter = clear runtime error naming install/override (exercised in this VM + CI, where neither is installed — real-path branch runs automatically where they exist); restricted mode additionally needs the interpreter under `/usr`. Profiles: R 10 s/512 MiB, Julia 30 s/2 GiB defaults. Wired into contract enum, runtime profiles (11), restricted allowlist, OpenAPI, web/TS/Python SDK types, MCP enums, agent prompt, README, `docs/runtime-profiles.md`
- [x] C/C++/Rust/Go build profiles — Phase 25: `Language::C`/`Cpp`/`Go`/`Rust`, `crates/sandbox-runtime/src/build.rs` (bash compile-and-run wrapper: source from stdin to `main.c`/`main.cpp`/`main.go`/`main.rs`, host gcc `-O2 -std=c11` / g++ `-O2 -std=c++17` / single-file `go build` stdlib-only `GOPROXY=off` workspace `GOCACHE`/`GOPATH` / single-file `rustc --edition=2021 -O` no Cargo, then `exec ./prog`; compile failure = compiler exit code + diagnostics; one deadline covers compile+run; separate build env still deferred below), Build seccomp allowlist, supervisor `--seccomp-profile build` pre-exec, `restricted` mode allows all four. Linux-only (clear error elsewhere); host toolchain NOT bundled (`CORTEXENV_CC`/`CXX`/`GO`/`RUSTC` override; missing compiler = clear error; restricted needs toolchain under `/usr` — home rustup/`/usr/local/go` fail in rootfs, Go cold cache may exceed 64 MiB workspace tmpfs). Proven here: C/C++/Rust compile+run real, C behind supervisor real, Go missing-compiler branch (no Go in VM; real branch runs on CI Ubuntu). Defaults 30 s/1 GiB/128 procs/256 fds. Same wiring surfaces as R/Julia. Also fixed: executable resolution must not canonicalize (rustc→rustup symlink argv0 dispatch) and a pre-existing test env race (RwLock read/write guards on dispatch tests). Workspace 342 passed, pilot gate 7/7
- [x] Notebook execution — Phase 14/15: `integrations/jupyter/` ipykernel `CortexEnvKernel`, cells via `POST /v1/execute`, stateful cells (history replay, 64 cells / 64 KiB cap, `%reset`); 17 tests incl. 2 real-kernel end-to-end + live cell against the real server
- [x] Separate build environment and run environment — Phase 26: build profiles now compile in a build child (`build` seccomp profile, source + compiler + Go caches) and run in a separate run child (fresh workspace/rootfs, new `native` seccomp profile in `sandbox-core`, supervisor `--seccomp-profile native`, no source file, no compiler environment); only the built binary crosses (artifact collection into staging, base64 over stdin, 10 MiB artifact cap, coreutils `base64` required). One request deadline covers both stages (build capped at 2/3, run gets the remainder); compile failure = compiler exit code + diagnostics, nothing runs; compiler warnings precede program output; requested artifacts collect from the RUN workspace. Proven here: C/C++/Rust compile+run, C in restricted mode behind supervisor with `source=absent` in the run rootfs, trusted separation proof, run-workspace artifact collection; Go missing-compiler branch (real branch on CI Ubuntu)

## Deployment expansion
- [x] Multi-node worker pool — Phase 29: `cortexenv worker` claims queued jobs from the shared data directory via atomic claim files (`claims/<job-id>.claim`, create-new; exactly one winner, stale-claim steal for still-queued jobs after 120 s lease, never steal Running), `JobStore::open_worker` (no orphan recovery/migration), cross-process visibility (get read-through + list refresh), API `CORTEXENV_EXTERNAL_WORKERS=true` mode (store-counted backpressure, dispatcher claims through the same protocol in mixed mode), worker heartbeat/cancel/redaction/artifact/retry parity, CLI binary added to the Docker image, `deploy/kubernetes/worker-deployment.yaml`; docs/worker-pool.md. Live-proven: API external mode + 2 racing workers, 6 jobs exactly-once (attempts=1). Shared-volume coordination (RWX needed multi-node; shipped PVC is RWO) — Redis/distributed queue (389) remains open; not applied to a real cluster
- [x] Redis and distributed queue — Phase 30: `CORTEXENV_REDIS_URL` switches queue/claim coordination from claim files to Redis (`crates/sandbox-api/src/redis_queue.rs`, std-only RESP client, no new dependency): API RPUSHes job ids (enqueue failure fails job closed 503, LLEN backpressure, startup re-push of queued jobs, unreachable Redis at startup is a hard failure), workers claim via atomic BLMOVE queue→processing + SET NX PX lease (exactly-one-winner, duplicate enqueue dropped), owner-checked claim delete (Lua compare-and-delete), transient requeue, stale-claim reap; `cortexenv worker|worker-pool --redis-url` (pool depth via LLEN, children claim via Redis); docs/redis-queue.md. Job records/artifacts still in shared data dir — Redis carries queue/claim state only; plain TCP, no TLS/cluster/sentinel. Verified: 4 unit tests vs in-process fake RESP server (claim exactly-once, requeue, owner release, reap, URL/RESP parsing); REAL-REDIS execution UNVERIFIED (no redis-server in dev VM)
- [x] Kubernetes/Helm — Phase 20: `deploy/kubernetes/` (Namespace, ConfigMap, Secret templates, PVC 10Gi RWO, ServiceAccount with no Role, Deployment 1 replica Recreate uid 10001 non-root read-only-rootfs drop-ALL, ClusterIP Service, TLS Ingress, default-deny NetworkPolicy, PDB) + `deploy/helm/cortexenv/` chart (same objects, values for image/host/secrets/persistence/resources) + `scripts/validate-k8s.sh` (PyYAML parse + structural checks, secret-placeholder check, `helm lint`, `helm template` default + custom values) + `docs/kubernetes.md`; validated in VM (helm 3.17.3), NOT applied to a real cluster yet
- [x] Autoscaling — Phase 29: `cortexenv worker-pool --min/--max/--jobs-per-worker` scales worker child processes by queued depth (immediate scale-up, scale-down hysteresis ticks, SIGTERM graceful finish-current-job) + `deploy/kubernetes/hpa.yaml` (worker Deployment CPU 70%, 1–8 replicas, 300 s scale-down stabilization; queue-depth HPA needs a custom-metrics adapter, noted in manifest); validate-k8s.sh extended. Live-proven: pool 1→3 under 8-job backlog, scaled back down, 8/8 completed. HPA not applied to a real cluster
- [x] Terraform examples — Phase 27: `deploy/terraform/` single-node AWS EC2 example (Debian 12, Docker image via user_data, encrypted EBS data volume chowned to container uid 10001, security group restricted to `allowed_cidr_blocks` placeholder CIDR, IMDSv2 required, `api_key` variable sensitive with no default) + `scripts/validate-terraform.py` structural checks (23 checks: required blocks, balanced braces, no hardcoded secrets); EXAMPLE ONLY — not applied to a real AWS account, no terraform binary in the dev VM so no `terraform validate`/`plan` evidence
- [x] Multi-region/data residency — Phase 29: `CORTEXENV_REGION` (default `local`) stamped on async job records + `x-cortexenv-region` header on `/health`; `CORTEXENV_RESIDENCY=strict` makes `cortexenv sync push|pull` refuse cross-region copies (missing region header fails closed); docs/multi-region.md (one independent deployment per region, no cross-region job movement/replication/global quota). Unit + live-smoke verified (header + stamp); not verified on a real multi-region cloud deployment

## Developer integrations
- [x] Python SDK — Phase 13: `sdks/python/`, stdlib-only, 31 tests (30 pass, 1 skipped live smoke)
- [x] TypeScript SDK — Phase 13: `sdks/typescript/`, zero runtime deps, 31 tests passing + tsc clean
- [x] MCP server — Phase 13: `crates/sandbox-mcp/`, stdio, 13 tools, 16 unit + 1 integration tests passing
- [x] VS Code extension — Phase 14: `extensions/vscode/` (0.1.0, run file/selection sync+async, recent executions, agent session create/list/show, status bar; `tsc` clean, client smoke test 10/10 vs stub API)
- [x] Jupyter integration — Phase 14: `integrations/jupyter/` (0.1.0, ipykernel `CortexEnvKernel`, cells via `POST /v1/execute`, kernelspec; 7 tests incl. 2 real-kernel end-to-end via jupyter_client + live cell against the real server); Phase 15: stateful cells (history replay, 64 cells / 64 KiB cap, `%reset`; 17 tests incl. stateful e2e — see README)
- [x] GitHub Actions/GitLab CI — Phase 18: GitHub Actions CI already existed (`.github/workflows/ci.yml`); GitLab CI added as `.gitlab-ci.yml` (fmt check, `cargo test --workspace`, web `npm test` + build, release-checksums build + verify, Docker + Trivy). YAML parses (validated locally); UNTESTED against a real GitLab runner — see the file header, no runner evidence yet.
- [x] n8n/Airflow/Temporal integrations — Phase 26 example integrations: `integrations/n8n/` importable workflow JSON (Manual Trigger → Code node building `ExecutionRequestV1` → HTTP `POST /v1/execute` with `X-API-Key`), `integrations/airflow/` DAG + stdlib task callable, `integrations/temporal/` workflow + activity (stdlib HTTP, idempotency caveat documented: sync execute does not honor `Idempotency-Key`), `integrations/README.md` index. Validated locally by `scripts/validate-integrations.py` (workflow shape/wiring, payload keys, stubbed-HTTP success/error/timeout/non-zero-exit handling, OpenAPI drift guard); NOT run against live n8n/Airflow/Temporal deployments — examples, not certified integrations

## Desktop/offline
- [x] Tauri desktop app — Phase 30: `desktop/` Tauri 2 shell hosting the existing web UI (`web/dist` via beforeBuildCommand, Vite devUrl), engine lifecycle commands (engine_start/stop/status) shelling to `cortexenv local …` (CORTEXENV_BIN > sibling > PATH, per-user app-data dir), API CORS grant for Tauri webview origins only (preflight bypasses auth; other origins get no grant; unit-tested), CSP limited to local API http/ws, capabilities core:default only, icons, excluded from root workspace (webview libs absent in CI/VM); `scripts/validate-desktop.py` 31/31 (JSON/TOML, config, paths, CSP). NATIVE BUILD UNVERIFIED — not compiled/run on any desktop OS yet (no webkit2gtk in dev VM), bundles unsigned (signing owner-gated)
- [x] Local engine lifecycle — Phase 27: `cortexenv local start|stop|status|restart` in `crates/sandbox-cli/src/local.rs` (detached `cortexenv-server` spawn, sibling/PATH/`--server-bin`/`CORTEXENV_SERVER_BIN` resolution, pidfile + `server.log` in the data dir, `/health` wait on start, SIGTERM graceful-drain stop on Unix / taskkill on Windows, stale-pidfile handling, status non-zero exit when not running; config from operator env, only bind/data-dir set for the child); unit tests + live start/status/restart/stop verification in the dev VM
- [x] Offline package/model cache — Phase 28: `cortexenv cache add|list|verify|prune|path|export` (`crates/sandbox-cli/src/cache.rs`, content-addressed `objects/<sha256>` + atomic `index.json`, dedupe, verify rehashes and fails on missing/corrupt, prune evicts oldest + unreferenced objects, export materializes a wheelhouse by kind; cache dir `--cache-dir` > `CORTEXENV_CACHE_DIR` > `<data-dir>/cache`). Operator-side by design: guest still cannot `pip install` (isolated mode/no network); cache feeds image builds + local model files. 5 CLI tests; docs/offline-cache.md
- [x] Windows/macOS/Linux packages — Phase 28: `packaging/` for all six binaries: Linux `.deb` via dpkg-deb directly (`packaging/linux/build-deb.sh`, no cargo-deb) + portable tarball with install.sh (`build-tarball.sh`, linux/macos), Windows zip script (`packaging/windows/build-zip.ps1`) + NSIS installer template (`cortexenv.nsi`), macOS Homebrew formula template (`packaging/macos/homebrew/cortexenv.rb`), `scripts/validate-packaging.py` 44 checks. `.deb` (85 MB) + tarball (119 MB) built and inspected in the dev VM from stripped debug binaries (dpkg-deb --info/--contents); Windows/macOS artifacts are TEMPLATES, not run (no PowerShell/NSIS/Homebrew in VM); packages unsigned (signing key still owner-gated)
- [x] Local/remote synchronization — Phase 28: `cortexenv sync push|pull` (`crates/sandbox-cli/src/sync.rs`) copies agent sessions between a local data dir and a remote API preserving ids/history; new `POST /v1/agent/sessions/import` forces ownership to the caller and 409s on existing id (push never overwrites, import cannot forge owner); pull skips existing local ids unless `--force`; credentials `--api-key`/`CORTEXENV_API_KEY` or `--token`/`CORTEXENV_TOKEN`. Session-scoped by design (jobs/artifacts/projects stay node-local). 2 CLI stub-API tests + 2 API import tests; OpenAPI + docs/agent-sessions.md updated

## Advanced domain profiles
- [x] Web framework templates — Phase 27: `templates/` Flask (`flask/app.py`), FastAPI (`fastapi/app.py`), Express (`express/server.js` + package.json) starter apps exposing `POST /run` backed by CortexEnv `POST /v1/execute`, env-configured URL/API key, stdlib/fetch HTTP only; validated by `scripts/validate-templates.py` (28 checks: python compile, `node --check`, env usage, no hardcoded key, OpenAPI drift guard); EXAMPLES ONLY — not run against live framework deployments
- [x] GPU/ML profiles — Phase 29: `profile: standard|ml_cpu|ml_gpu` on legacy + v1 contract, Python/TS SDKs, MCP tools, OpenAPI; ml_cpu defaults 120 s/2 GiB/4 CPU, ml_gpu 300 s/4 GiB (explicit limits always win); ml_gpu fails closed before guest code when no GPU device is detected (`CORTEXENV_GPU_DEVICE` authoritative, else `/dev/nvidia0`/`nvidia-smi`), never silent CPU fallback; docs/gpu-ml-profiles.md. Verified: ml_cpu execution + ml_gpu fail-closed (dev VM/CI have no GPU — real GPU execution UNVERIFIED; restricted rootfs does not expose GPU devices yet, trusted-mode profile)
- [x] Cybersecurity lab — Phase 29: `labs/cybersecurity/` defensive-only pack (password entropy/verdict, SHA-256, auth-log brute-force detection) + exercises; stdlib-only, runs in CortexEnv Python
- [x] IoT/device gateway — Phase 29: `labs/iot-gateway/` simulated sensor telemetry, gateway aggregation, threshold alerts, store-and-forward batching + exercises; simulation only, no real device/network
- [x] Robotics simulation — Phase 29: `labs/robotics/` 2-link arm forward kinematics + PID joint controller on a simulated plant + exercises; pure simulation
- [x] Agriculture analytics — Phase 29: `labs/agriculture/` soil-moisture water balance, threshold irrigation scheduling, teaching-model yield estimate + exercises; illustrative numbers, not agronomy advice
- [x] Finance simulation — Phase 29: `labs/finance/` synthetic-price returns/volatility/Sharpe/max-drawdown + exercises; simulation only, no live data/trading, not financial advice. All five labs validated by `scripts/validate-labs.py` (30 checks: files, stdlib-only imports, real run + LAB OK marker); labs/README.md index
- [ ] Live hardware or live trading — separate approved product only

# Recommended first release definition **CortexEnv v0.1 Private Analyst**
- Single-node private deployment
- Python + WASM only
- CSV/JSON/Parquet input
- pandas/Polars/NumPy/Matplotlib profile
- Default-deny network
- Per-job child supervisor
- cgroup + namespace + seccomp isolation
- Durable jobs and artifacts
- Login, upload, execute, live output, report download
- Audit log and usage quota
- Trusted pilot only
- No unrestricted public hostile-code claim
