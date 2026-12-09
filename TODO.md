# CortexEnv — MVP-Focused Production TODO Roadmap

This is the authoritative implementation roadmap for **CortexEnv v0.1 Private Analyst**. The MVP target is a trusted internal/private-enterprise single-node deployment with Python and WASM runtimes, default-deny networking, durable jobs/artifacts, and a per-job child supervisor. It is not an unrestricted public sandbox, live-trading system, hardware-control platform, malware laboratory, multi-cloud autoscaler, or broad multi-runtime platform.

## Current repository progress

The repository already contains a Rust workspace, shared execution contracts with fail-closed rejection of unsupported v1 request metadata, WASM and JavaScript adapters, a Python child adapter, cgroup v2 foundations, bounded API admission/history, request IDs, authentication, per-principal quotas, async job ownership, Prometheus metrics, OpenAI-compatible model access, bounded ReAct execution, Docker health checks, and a fail-closed child-hardening foundation for Linux namespaces, `RLIMIT_NOFILE`, `PR_SET_NO_NEW_PRIVS`, and capability clearing.

The child-hardening foundation is now wired into a dedicated runtime supervisor for Python: the `cortexenv-supervisor` helper binary (`crates/sandbox-supervisor`) forks a child into fresh user/mount/PID/network/UTS/IPC namespaces, the parent writes the child's id maps and attaches it to its cgroup before exec, and the grandchild (PID 1 in the new PID namespace) hardens itself with private tmpfs mounts, a minimal `/dev`, a masked `/proc`, a read-only `/usr`, the full rlimit set, `PR_SET_NO_NEW_PRIVS`, capability drop, and a runtime-specific seccomp allowlist (upstream `seccompiler` 0.5; every syscall not listed is denied with `EPERM`). `restricted`/`production` modes now start the service and gate execution per request — Python behind the supervisor only — while `hostile-code` still fails closed during runtime startup. The Python adapter's optional `CORTEXENV_CGROUP_ROOT` path uses the prepared admission lifecycle: cgroup/workspace preparation, stopped-child attach, source-release permit, and cgroup-wide cleanup. WASM/JavaScript isolation (still in-process) and the complete filesystem policy (pivot_root to a minimal rootfs) remain pending.

The runtime now exposes `CORTEXENV_SECURITY_MODE`: `trusted` is development-only, `restricted`/`production` start the service and gate execution per request (Python behind the child supervisor only), and `hostile-code` fails closed during runtime startup. This prevents an operator from accidentally treating the in-process adapters as a production sandbox, but it does not replace the remaining filesystem policy or the independent security review. Linux also has a fail-closed pre-spawn admission coordinator that validates the request, reserves a private workspace, and prepares the cgroup before source release.

Phase 1 test scripts are available under [`scripts/security`](scripts/security/): they run safe unit checks, a forked-child kernel seccomp primitive probe, an opt-in namespace/user-mapping probe, and a read-only cgroup v2 delegated-root preflight. These scripts provide prerequisite evidence only; they do not mark the production supervisor or runtime-specific seccomp profile complete.

> ရည်ရွယ်ချက် — Private AI Data Analyst အတွက် လုံခြုံပြီး self-hosted execution platform MVP တစ်ခုကို အရင်ဆုံး production pilot အထိ ပြီးမြောက်စေရန်။
> ပထမဆုံး deployment: **trusted internal / private enterprise single-node**
> ပထမဆုံး runtime: **Python + WASM**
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
- [x] Per-execution child supervisor တည်ဆောက်ရန် — `cortexenv-supervisor` binary (`crates/sandbox-supervisor`); Python only, WASM/JS helper binary + IPC pending
- [x] Prepared execution မှ runtime root, workspace, isolation config ပါသော typed child-launch handoff spec ထုတ်ရန်; Python launch path တွင် supervisor fork/exec ဖြင့် သုံးနေပြီ
- [x] Request validation ကို child spawn မလုပ်မီ အပြီးလုပ်ရန်
- [x] Private per-execution workspace ဖန်တီးရန်
- [x] Source release မလုပ်မီ cgroup v2 ဖန်တီးရန်
- [x] Child PID attach မပြီးမချင်း source-release permit မထုတ်ရန် (lifecycle contract)
- [x] Python adapter optional cgroup path ကို prepared admission lifecycle နှင့် ချိတ်ရန်
- [x] Python-only opt-in native supervisor launcher (`cortexenv-supervisor`) with user/mount/PID/network/IPC/UTS namespaces, capability drop, read-only `/usr`, bounded private tmpfs, rlimits, `no_new_privs`, and the Python seccomp allowlist (replaces the earlier bubblewrap launcher)
- [x] Conditional harmless Python namespace smoke test for namespace IDs, filesystem/tmpfs limits, capability state, workspace writes, and host-loopback separation — now runs behind the native supervisor, not bubblewrap
- The remaining unchecked filesystem-policy (pivot_root minimal rootfs), WASM/JS supervision, and disposable-VM/deployment-evidence items below mean complete child-supervisor enforcement is still not certified; the Python supervisor does not satisfy those release gates.
- [ ] Child နှင့် descendants များကို cgroup ထဲ attach လုပ်ရန် — supervisor တွင် `--cgroup-procs` attach code ပါပြီ၊ သို့သော် ဤ VM တွင် delegated cgroup root မရှိသဖြင့် kernel attach ကို verify မလုပ်နိုင်သေး
- [x] CPU, memory, swap, pids limits ကို cgroup v2 configuration အဖြစ်ရေးရန်; kernel exhaustion evidence — memory/CPU/FD exhaustion ကို rlimit ဖြင့် verify ပြီ၊ swap/pids cgroup evidence မပြီးသေး
- [x] Child-side user namespace နှင့် unprivileged UID/GID mapping primitive ထည့်ရန်; supervisor launch integration ပြီး — parent က child ၏ id maps ကို ရေးသည်၊ smoke test တွင် namespace inode ကွဲပြားကြောင်း verify ပြီ
- [x] Child-side mount namespace ကို private propagation အဖြစ်ပြင်ရန်; supervisor launch integration ပြီး
- [x] PID namespace ထည့်ရန် — supervisor က `CLONE_NEWPID` သုံးသည်၊ smoke test တွင် child PID 1 ဖြစ်ကြောင်း verify ပြီ
- [x] Network namespace ထည့်ရန် — supervisor က `CLONE_NEWNET` သုံးသည်၊ network-deny test တွင် TCP/UDP/DNS/IPv4/IPv6 deny ဖြစ်ကြောင်း verify ပြီ
- [x] Supplied runtime root ကို read-only bind-remount primitive ထည့်ရန်; pivot/chroot minimal root selection မပြီးသေး
- [x] Supplied workspace ကို သီးခြား writable bind mount primitive ထည့်ရန်; full host-root hiding မပြီးသေး
- [ ] Host paths, secrets, Docker socket, application data မ inheritance ဖြစ်စေရန် — pivot_root minimal rootfs လိုသေး; escape tests 4 ခု `#[ignore]` ဖြင့် ထည့်ထားပြီ
- [x] `PR_SET_NO_NEW_PRIVS` သတ်မှတ်ရန် — supervisor harden chain တွင် ပါပြီး၊ supervised test အားလုံး pass ခြင်းက chain အောင်ကြောင်း ပြသည်
- [x] Linux capabilities drop လုပ်ရန် — CapEff 0 နှင့် CapBnd 0 ကို `supervised_capabilities_are_dropped` တွင် verify ပြီ
- [x] Runtime-specific seccomp profile ထည့်ရန် — Python allowlist ကို supervisor launch path တွင် ချိတ်ပြီ; WASM/JS profiles သတ်မှတ်ပြီးသော်လည်း out-of-process path မရှိသေး
- [x] Placeholder `seccompiler` dependency ကို real BPF compiler ဖြင့်အစားထိုးပြီး child-only WASM denylist filter ကို kernel က apply လုပ်ကြောင်း စမ်းသပ်ရန် — ယခု runtime-specific allowlist (Python) ဖြစ်ပြီး supervisor launch path တွင် ချိတ်ပြီ; WASM/JS profiles မချိတ်ရသေး
- [x] Default-deny network policy enforce လုပ်ရန် — network namespace + seccomp `socket` deny; TCP/UDP/DNS/IPv4/IPv6 test pass ပြီ
- [ ] Filesystem access ကို explicit workspace/input/output mount များထဲတွင် ကန့်သတ်ရန် — pivot_root minimal rootfs လိုသေး
- [x] Process-tree cancellation နှင့် descendant cleanup ထည့်ရန် — process-group kill + descendant-killed-on-timeout test pass ပြီ
- [x] cgroup kill support အသုံးပြုရန်; supervisor `--cgroup-procs` attach နှင့် ချိတ်ပြီ၊ သို့သော် ဤ VM တွင် delegated cgroup root မရှိသဖြင့် kernel-level cgroup kill ကို verify မလုပ်နိုင်သေး
- [ ] Stdout/stderr backpressure ထည့်ရန်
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
- [ ] Python environment template သတ်မှတ်ရန်
- [ ] Allowlisted packages ထည့်ရန် — pandas, polars, numpy, matplotlib, scipy လိုအပ်သလောက်
- [x] Package installation ကို default ပိတ်ရန်
- [x] WASM/WASI runtime profile သတ်မှတ်ရန် — core WASM profile; WASI capabilities မပေးသေး
- [x] WASM epoch timeout ထည့်ရန်
- [x] WASM memory limit enforce လုပ်ရန်
- [ ] Per-runtime filesystem/network policy သတ်မှတ်ရန်
- [ ] Per-runtime resource profile သတ်မှတ်ရန်
- [ ] Runtime version pinning ထည့်ရန်
- [x] Runtime capability discovery ထည့်ရန် — `sandbox-runtime::runtime_profiles()` and [`docs/runtime-profiles.md`](docs/runtime-profiles.md)
- [ ] Runtime startup, signal, timeout behavior document လုပ်ရန်
- [ ] Unsupported runtime request ကို clear error ဖြင့် reject လုပ်ရန်

### Exit gate

- Python နှင့် WASM တို့အတွက် behavior matrix ပြီး
- Version pinning နှင့် resource/security profile test pass ဖြစ်ပြီး

## Phase 4 — Security Integration and Adversarial Testing

### Goal Security claim တစ်ခုချင်းစီအတွက် automated evidence ရှိစေရန်။
> Hostile-code tests များကို disposable, unprivileged Linux VM သို့မဟုတ် isolated CI runner တွင်သာ run ရန်။
- [x] Conditional benign Python supervisor namespace visibility smoke test ထည့်ရန် (deployment-dependent; not an escape test) — native `cortexenv-supervisor` နောက်တွင် run သည်
- [x] Unprivileged identity test ထည့်ရန် — smoke test တွင် child uid 0 (new user namespace) နှင့် CapEff 0 ဖြစ်ကြောင်း၊ caps test တွင် CapBnd 0 ဖြစ်ကြောင်း verify ပြီ
- [ ] Absolute path escape test ထည့်ရန် — `#[ignore]` ဖြင့် ထည့်ထားပြီ၊ pivot_root minimal rootfs လိုသေး
- [x] Path traversal test ထည့်ရန် — `sandbox-core` test `workspace_rejects_traversal_and_cleans_up`: `safe_path("../outside")` ကို reject လုပ်ပြီး `nested/file.txt` ကို workspace အောက်မှာပဲ ထားကြောင်း verify ပြီ
- [ ] Symlink escape test ထည့်ရန် — `#[ignore]` ဖြင့် ထည့်ထားပြီ၊ pivot_root minimal rootfs လိုသေး
- [x] Mount boundary test ထည့်ရန် — `supervised_mount_boundary_is_enforced`: `/usr` နှင့် `/sys` တွင် write ကို deny လုပ်ပြီး `/workspace` တွင် write ရကြောင်း verify ပြီ
- [ ] Workspace ပြင်ပ read/write test ထည့်ရန် — `#[ignore]` test `ignored_workspace_external_write_requires_pivot_root` ထည့်ထားပြီ၊ pivot_root minimal rootfs လိုသေး
- [ ] Host secret visibility test ထည့်ရန် — `#[ignore]` ဖြင့် ထည့်ထားပြီ၊ pivot_root minimal rootfs လိုသေး
- [ ] Docker socket visibility test ထည့်ရန် — `#[ignore]` ဖြင့် ထည့်ထားပြီ၊ pivot_root minimal rootfs လိုသေး
- [x] Network deny test — TCP, UDP, DNS, IPv4, IPv6 — `supervised_network_is_denied` pass ပြီ (IPv6 socket creation အပါအဝင်)
- [x] Proxy bypass test ထည့်ရန် — `supervised_proxy_env_is_not_inherited`: child env ကို clear လုပ်ထားလို့ (`env_clear`) proxy vars မပါဘူး၊ `PYTHONIOENCODING` သာ ပါတယ်လို့ verify ပြီ
- [x] CPU exhaustion test ထည့်ရန် — `supervised_cpu_exhaustion_times_out` pass ပြီ
- [x] Memory/swap exhaustion test ထည့်ရန် — memory ကို `RLIMIT_AS` ဖြင့် verify ပြီ (`supervised_memory_exhaustion_is_contained`); swap exhaustion ကို delegated cgroup ဖြင့်သာ verify နိုင်ပြီး ဤ VM တွင် မရှိသေး
- [x] Fork bomb/PID exhaustion test ထည့်ရန် — `supervised_fork_bomb_is_contained` pass ပြီ
- [x] File descriptor exhaustion test ထည့်ရန် — `supervised_fd_exhaustion_is_contained` pass ပြီ (RLIMIT_NOFILE 64 → EMFILE)
- [x] Disk/temp-file quota test ထည့်ရန် — `supervised_disk_quota_is_enforced`: `/workspace` tmpfs (64 MiB) ကို 1 MiB files ဖြင့် ဖြည့်ပြီး ENOSPC/EFBIG ဖြစ်ကြောင်း verify ပြီ
- [x] Stdout/stderr flood test ထည့်ရန် — `supervised_output_flood_is_truncated` pass ပြီ
- [ ] Compile/startup/execution/shutdown timeout test ထည့်ရန် — execution timeout ကို CPU exhaustion test တွင် cover ထားသော်လည်း compile/startup/shutdown timeout test သီးခြား မရှိသေး
- [x] Child-only seccomp-BPF primitive test ထည့်ရန် — filter တပ်ထားသော thread တွင် `getpid` ကို deny လုပ်ကြောင်း စစ်ဆေးရန်
- [x] Runtime-specific seccomp deny test ကို dedicated supervisor နှင့် disposable Linux deployment တွင် စမ်းရန် — `supervised_seccomp_denies_mount_and_ptrace` pass ပြီ (mount/ptrace → EPERM); disposable VM evidence မပြီးသေး
- [x] Capability and privilege-escalation test ထည့်ရန် — `supervised_capabilities_are_dropped` pass ပြီ
- [x] Child crash/kill နောက် API process survival test ထည့်ရန် — `supervised_child_crash_does_not_break_runtime` pass ပြီ
- [x] Concurrent execution isolation test ထည့်ရန် — `supervised_concurrent_executions_have_separate_workspaces` pass ပြီ
- [ ] Cross-principal job/result access test ထည့်ရန်
- [ ] Request parser နှင့် runtime adapter fuzz test ထည့်ရန် — adversarial malformed-input tests (`malformed_requests_are_rejected_before_execution`: oversized code → 413, invalid limits, unknown language, malformed JSON, unknown schema version, empty code) ထည့်ထားပြီ; တကယ့် fuzzer (cargo-fuzz, nightly) မရှိသေး
- [x] Dependency audit, SBOM, image scan, secret scan ထည့်ရန် — `cargo-audit` ကို ဒီ VM မှာ install လုပ်လို့ မရဘူး (aws-lc-sys C build fails); အစားထိုး RustSec advisory-DB audit script (`~/workspace/cortexenv-check/.audit/audit.py`) ဖြင့် စစ်ပြီး 2026-12-09: 565 packages, 240 advisories checked, 81 findings (46 distinct); serde_json 1.0.154 → 1.0.157 နှင့် url 2.5.8 → 2.5.9 ကို bump လုပ်ပြီး findings 4 ခု ဖြေရှင်းပြီ; ကျန် wasmtime advisories 70+ မှာ patch မရှိသေးဘူး၊ 2 ခုက wasmtime 28 → 34+/38+ major upgrade လိုတယ် (မလုပ်ရသေး)။ SBOM ကို `docs/sbom.json` တွင် ထုတ်ပြီ၊ audit report ကို `docs/dependency-audit.json` တွင် သိမ်းပြီ။ Secret scan (grep-based): hardcoded secret/private key/token မတွေ့ဘူး၊ `.env` file မရှိဘူး။ Image scan (container) ကို docker မရှိလို့ မလုပ်နိုင်သေး
- [x] Security claim → test → evidence matrix ပြုလုပ်ရန် — `docs/security-evidence-matrix.md` တွင် Phase 2 rows များကို supervisor evidence ဖြင့် update ပြီ (2026-12-09); WASM/JS နှင့် filesystem rows မပြီးသေး
- [x] Add guarded namespace and kernel-seccomp smoke scripts that never submit code to the API.
- [x] Add a read-only cgroup v2 controller/delegated-root preflight to the Phase 1 smoke runner.
- [ ] Run the smoke scripts in the supported disposable Linux VM/CI environment and attach versioned evidence.
- [x] Phase 2 control-by-control evidence matrix ကို child supervisor controls နှင့် ချိတ်ရန်
- [ ] Independent security review ပြုလုပ်ရန်
- [ ] Known limitations နှင့် disclosure policy ထုတ်ပြန်ရန်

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
- [ ] User, organization, project, service account model သတ်မှတ်ရန် (partial: user/org/service-account done in Phase 6 — `Principal { id, org, roles }` + principals file; project model not done)
- [x] API key authentication ထည့်ရန် (Phase 6: static key + principals-file service-account keys, constant-time compare)
- [ ] JWT/OIDC ကို pilot မတိုင်မီ ထည့်ရန် (partial: HS256 JWT done in Phase 6; OIDC not done)
- [x] User, developer, operator, administrator roles သတ်မှတ်ရန် (Phase 6: hierarchical roles in `auth.rs`)
- [x] Role-based authorization ထည့်ရန် (Phase 6: metrics Operator+, upload Developer+, audit read Administrator, delete-any Administrator)
- [ ] Per-user/project/organization quota ထည့်ရန် (partial: per-user + per-org quota done in Phase 6; per-project not done — no project model)
- [ ] Distributed rate limit လိုအပ်ချက် သတ်မှတ်ရန် (in-memory per-principal rate limiter only; no distributed store/requirement yet)
- [x] Job, workspace, file, artifact ownership checks ထည့်ရန် (Phase 6: `job_visible_to` owner-or-Operator+ checks on get/list/cancel/delete/upload/download/stream)
- [x] Audit event schema သတ်မှတ်ရန် (Phase 6: hash-chained JSONL schema in `audit.rs`)
- [ ] Login, execution, download, policy change, deletion event များ audit လုပ်ရန် (partial: login/execution/download/deletion events done in Phase 6; policy-change events not done — no policy-change endpoint)
- [x] Audit log append-only policy သတ်မှတ်ရန် (Phase 6: append-only JSONL with SHA-256 hash chain + `verify()`)
- [ ] Logs, artifacts, stdout/stderr ထဲ secret redaction ထည့်ရန် (partial: server logs, audit details, error messages redacted in Phase 6; execution stdout/stderr and artifact bytes deliberately NOT redacted — user program output)
- [x] Tenant-isolation tests ထည့်ရန် (Phase 6: `tenant_isolation_between_jwt_principals` + audit admin test)
- [x] Data retention and deletion enforcement ထည့်ရန် (Phase 5 retention sweep + Phase 6 delete role gate)

### Exit gate

- User A က User B ၏ job/file/artifact/log မမြင်နိုင်ရန်
- Audit event များ ပြန်စစ်နိုင်ရန်
- Quota နှင့် authorization test pass ဖြစ်ရန်

## Phase 7 — Observability and Operations

### Goal Production pilot ကို စောင့်ကြည့်၊ ပြန်လည်ပြုပြင်၊ incident ဖြေရှင်းနိုင်ရန်။
- [ ] Structured JSON logs ထည့်ရန်
- [ ] Request, execution, job, tenant, trace correlation ID ထည့်ရန်
- [ ] OpenTelemetry traces ထည့်ရန်
- [ ] Metrics ထည့်ရန်
- [ ] Queue latency
- [ ] Cold start
- [ ] Runtime duration
- [ ] Timeout count
- [ ] Isolation failure
- [ ] Resource kill
- [ ] Artifact upload/download
- [ ] Error rate
- [ ] Metrics endpoint ကို private/authenticated လုပ်ရန်
- [ ] Dashboards ထည့်ရန်
- [ ] Alert rules ထည့်ရန်
- [x] Startup configuration validation ထည့်ရန် — security mode is rejected before the API runtime starts when the supervisor is unavailable.
- [ ] Safe defaults သတ်မှတ်ရန်
- [x] Step-by-step local/API/Docker/security-smoke usage guide ရေးရန် — [`docs/quickstart.md`](docs/quickstart.md)
- [ ] TLS/reverse proxy deployment guide ရေးရန်
- [ ] Release artifacts pin/sign/scan လုပ်ရန်
- [ ] Incident response runbook ရေးရန်
- [ ] Upgrade/rollback runbook ရေးရန်
- [ ] Capacity planning guide ရေးရန်
- [ ] SLO သတ်မှတ်ရန် — availability, completion, latency, isolation failure

### Exit gate

- Operator တစ်ယောက်က dashboard နှင့် logs ဖြင့် failure ကို ရှာနိုင်ရန်
- Incident, rollback, restore procedure များ လက်တွေ့စမ်းပြီးဖြစ်ရန်

## Phase 8 — Private AI Data Analyst MVP Web Application

### Goal Login မှ result/export အထိ user workflow တစ်ခုလုံး အဆုံးမှအဆုံး ပြီးစီးရန်။
- [ ] Web frontend project ဖန်တီးရန်
- [ ] Versioned CortexEnv API client ထည့်ရန်
- [ ] Login/logout/session management ထည့်ရန်
- [ ] Organization/project selection ထည့်ရန်
- [ ] Workspace creation ထည့်ရန်
- [ ] CSV/JSON/Parquet upload ထည့်ရန်
- [ ] File size/type validation ထည့်ရန်
- [ ] Python analysis workspace ထည့်ရန်
- [ ] Natural-language AI chat interface ထည့်ရန်
- [ ] File attachment နှင့် tool/execution activity ပြရန်
- [ ] Run, stop, cancel, retry, rerun controls ထည့်ရန်
- [ ] Live stdout/stderr console ထည့်ရန်
- [ ] WebSocket reconnect နှင့် polling fallback ထည့်ရန်
- [ ] Table result rendering ထည့်ရန်
- [ ] Chart/image result rendering ထည့်ရန်
- [ ] HTML/PDF report artifact rendering ထည့်ရန်
- [ ] Artifact download ထည့်ရန်
- [ ] Execution history, search, filter, pagination ထည့်ရန်
- [ ] Timeout/resource/isolation error ကို user နားလည်အောင် ပြရန်
- [ ] User/team usage and quota dashboard ထည့်ရန်
- [ ] Data deletion/export control ထည့်ရန်
- [ ] English/Burmese localization ထည့်ရန်
- [ ] Accessibility နှင့် responsive layout စစ်ရန်
- [ ] Frontend unit/integration/E2E tests ထည့်ရန်

### Exit gate

- Test user တစ်ယောက်သည် login → upload → ask → execute → view → download workflow ကို အောင်မြင်စွာ ပြီးစီးနိုင်ရန်

## Phase 9 — AI Agent Guardrails and Data-Analysis Quality

### Goal AI agent က ပြင်ပ data, tools, secrets များကို မထိန်းချုပ်နိုင်ဘဲ ပြန်လည်ပြင်ဆင်နိုင်သော analysis workflow တည်ဆောက်ရန်။
- [ ] Agent step/time/token/execution budgets ထည့်ရန်
- [ ] AI-generated code ကို untrusted input အဖြစ် သတ်မှတ်ရန်
- [ ] Execution output မှ prompt injection boundary ထည့်ရန်
- [ ] Tool allowlist ထည့်ရန်
- [ ] File read/write policy ထည့်ရန်
- [ ] External network request ကို default ပိတ်ရန်
- [ ] Secret access ကို default ပိတ်ရန်
- [ ] Destructive action approval gate ထည့်ရန်
- [ ] Error → repair → rerun → final result flow ထည့်ရန်
- [ ] Partial result behavior သတ်မှတ်ရန်
- [ ] Model/provider config ကို secret မ hard-code ဘဲ ထည့်ရန်
- [ ] AI result reproducibility metadata ထည့်ရန်
- [ ] Prompt, model, runtime, template, policy version မှတ်တမ်းတင်ရန်
- [ ] Data-analysis correctness sample suite ထည့်ရန်
- [ ] Hallucinated result warning ထည့်ရန်
- [ ] User approval မရှိဘဲ result ကို final အဖြစ် မတင်ရန်

### Exit gate

- Common analysis tasks အတွက် success rate သတ်မှတ်ချက် ပြည့်မီရန်
- Prompt injection နှင့် unsafe tool-call tests pass ဖြစ်ရန်

## Phase 10 — Trusted Pilot and Release Gate

### Goal Controlled users နှင့် production-like private environment တွင် pilot လုပ်ရန်။
- [ ] Pilot environment သီးခြားတည်ဆောက်ရန်
- [ ] 5–10 trusted users ရွေးရန်
- [ ] Sample datasets နှင့် real-but-approved datasets ပြင်ဆင်ရန်
- [ ] Onboarding guide ရေးရန်
- [ ] Privacy, retention, acceptable-use notice ထုတ်ပြန်ရန်
- [ ] Support and issue-triage process သတ်မှတ်ရန်
- [ ] Pilot metrics စုရန်
- [ ] Task success rate
- [ ] Completion rate
- [ ] Median/p95 latency
- [ ] Timeout rate
- [ ] Failure recovery rate
- [ ] Cost per successful task
- [ ] User satisfaction
- [ ] Security regression suite ကို pilot release မတိုင်မီ run ရန်
- [ ] Backup/restore ကို pilot data ဖြင့် verify လုပ်ရန်
- [ ] Pilot blockers ပြင်ရန်
- [ ] Operating procedures update လုပ်ရန်
- [ ] External beta မလုပ်မီ security release gate pass ဖြစ်ကြောင်း အတည်ပြုရန်

### End-user readiness gate
- [ ] Security mode နှင့် deployment assumptions ရှင်းလင်းပြီး
- [ ] Required isolation controls မရှိပါက fail closed ဖြစ်ပြီး
- [ ] Security integration tests pass ဖြစ်ပြီး
- [ ] API v1, schema, SDK contract versioned ဖြစ်ပြီး
- [ ] Jobs, files, artifacts, audit events restart ပြီးနောက် survive ဖြစ်ပြီး
- [ ] Backup/restore tested ဖြစ်ပြီး
- [ ] Monitoring, alerts, runbooks ပြီးပြီး
- [ ] GUI တွင် login, upload, execution, output, history, export ပြည့်စုံပြီး
- [ ] Error/reconnect behavior tested ဖြစ်ပြီး
- [ ] Privacy, retention, deletion, acceptable-use policy ထုတ်ပြန်ပြီး
- [ ] Installation/upgrade documentation ပြီးပြီး
- [ ] Reference product trusted pilot အောင်မြင်ပြီး
- [ ] Limitations ကို README/product documentation တွင် ရိုးသားစွာ ဖော်ပြပြီး

# Deferred Backlog — MVP ပြီးမှသာ စဉ်းစားရန်

## Runtime expansion
- [ ] JavaScript/TypeScript
- [ ] Shell/Bash
- [ ] R/Julia
- [ ] C/C++/Rust/Go build profiles
- [ ] Notebook execution
- [ ] Separate build environment and run environment

## Deployment expansion
- [ ] Multi-node worker pool
- [ ] Redis and distributed queue
- [ ] Kubernetes/Helm
- [ ] Autoscaling
- [ ] Terraform examples
- [ ] Multi-region/data residency

## Developer integrations
- [ ] Python SDK
- [ ] TypeScript SDK
- [ ] MCP server
- [ ] VS Code extension
- [ ] Jupyter integration
- [ ] GitHub Actions/GitLab CI
- [ ] n8n/Airflow/Temporal integrations

## Desktop/offline
- [ ] Tauri desktop app
- [ ] Local engine lifecycle
- [ ] Offline package/model cache
- [ ] Windows/macOS/Linux packages
- [ ] Local/remote synchronization

## Advanced domain profiles
- [ ] Web framework templates
- [ ] GPU/ML profiles
- [ ] Cybersecurity lab
- [ ] IoT/device gateway
- [ ] Robotics simulation
- [ ] Agriculture analytics
- [ ] Finance simulation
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
