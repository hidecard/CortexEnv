# CortexEnv

**CortexEnv** is a Rust workspace for building an observable execution environment for AI-generated and user-submitted code. Requests are validated first, resource policies are explicit, and language runtimes are exposed through focused adapters. Operating-system isolation is still under development; do not use the current runtimes as a hostile-code security boundary.

> **Current status:** WASM, JavaScript, Python, Shell, TypeScript, R, Julia, and C/C++/Go/Rust build-profile execution adapters are available (Wasmtime 51, `deno_core`, child-process Python, child-process bash, `deno_ast`-transpiled TypeScript on the JavaScript path, child-process `Rscript`/`julia` host interpreters, and Linux build profiles driving host gcc/g++/go/rustc in a build child, then running the built program in a separate run child (Phase 26)), with per-request guest-memory limits, bounded API admission, durable file-backed async jobs, request IDs, API-key/JWT authentication, roles (User/Developer/Operator/Administrator) with hash-chained audit JSONL, per-principal request/concurrency quotas plus a durable daily execution quota, a project model with per-project daily execution and storage quotas (Phase 16; OIDC federation is NOT implemented — auth is HS256 JWT or API keys), Prometheus-compatible metrics, OTLP tracing/metrics export, a provider-neutral chat-model interface with an OpenAI-compatible client, a bounded ReAct code-execution loop with durable stateful agent sessions, Python and TypeScript SDKs, an MCP stdio server, a VS Code extension, a Jupyter kernel, n8n/Airflow/Temporal integration examples (`integrations/`, validated locally, not run against live deployments), a Terraform single-node EC2 example (`deploy/terraform/`, example only, not applied) and Flask/FastAPI/Express web framework templates (`templates/`, examples only), opt-in guest-output secret redaction (`CORTEXENV_REDACT_GUEST_OUTPUT=true`; off by default so guest output stays byte-faithful), local engine lifecycle commands (`cortexenv local start|stop|status|restart`), an offline package/model cache (`cortexenv cache`), OS packages (`packaging/`), local/remote session sync (`cortexenv sync`), a multi-node worker pool with queue-depth autoscaling (`cortexenv worker` / `worker-pool`, atomic claim protocol over the shared data directory; `docs/worker-pool.md`), multi-region/data-residency stamps and strict sync enforcement (`CORTEXENV_REGION`, `docs/multi-region.md`), GPU/ML execution profiles (`ml_cpu`/`ml_gpu`, GPU fail-closed; `docs/gpu-ml-profiles.md`), five vertical lab packs (`labs/`), an optional Redis distributed queue (`CORTEXENV_REDIS_URL`; `docs/redis-queue.md`, real-Redis execution unverified), a Tauri desktop shell (`desktop/`, native build unverified), and the CLI smoke test. On Linux, all eleven runtimes run behind the real child supervisor (`cortexenv-supervisor`) when `CORTEXENV_ENABLE_LINUX_SANDBOX=true`: fresh user/mount/PID/network/UTS/IPC namespaces, a pivot_root minimal rootfs (fail-closed in restricted mode), and runtime-specific seccomp allowlists built with `seccompiler` 0.5; WASM and JavaScript run in out-of-process helpers (`cortexenv-wasm-helper`, `cortexenv-js-helper`). The web frontend (`web/`, Vite+TypeScript) and the trusted-pilot gate (7 gates) are in place. Phase 17 fixed the global rate limiter to a real 10 req/s (it was 1 req/10 s) and made non-zero exits read as `failed` with the exit code + stderr kept; Phase 18 added `?token=<redacted> auth for the WebSocket stream so browsers hold a live stream on authenticated servers, a `.gitlab-ci.yml`, and project-membership audit events. **External beta is NOT passed.** The remaining blockers are an independent security review, cgroup kernel evidence from a disposable VM, and staging-host verification. Image-scan evidence landed 2026-12-11 (CI run 75, Trivy 0 CRITICAL); the current green reference is CI run 156 (Ubuntu + Windows + Docker/Trivy 0 vulnerabilities). Do not treat this as a hostile-code security boundary.
**Recent security progress:** authenticated async jobs are owned by their submitting principal. Status polling, WebSocket streaming, and cross-principal ID collisions do not disclose another principal's job; the static API key intentionally represents one shared principal. Job records are durable (file-backed store) and survive restart; the daily execution quota is durable too (file-backed per-day counters, rebuilt from the job store when the counter file is missing or corrupt). The per-principal request-rate buckets and per-principal concurrency permits remain process-local and reset on restart.

**Product scope and security boundary:** the v0.1 Private Analyst personas, supported/unsupported workloads, top workflows, threat model, security modes, data retention policy, decision-record template, and MVP acceptance criteria are documented in [`docs/product-scope-and-threat-model.md`](docs/product-scope-and-threat-model.md). This document is the product boundary; it does not claim that incomplete isolation controls are production-ready.

**API contract:** the versioned v1 request/result types live in `sandbox-common::contract`; the frozen route description is [`docs/openapi-v1.yaml`](docs/openapi-v1.yaml), and compatibility/deprecation rules are in [`docs/api-compatibility.md`](docs/api-compatibility.md). The local adapter rejects runtime pins, custom entrypoints, workspace bindings, and remote targets rather than silently ignoring unsupported fields; artifact requests (up to 16, path/media-type validated) are accepted. v1-only fields also require an explicit `schema_version: "v1"`.

**Isolation progress:** Linux now has a fail-closed pre-spawn admission coordinator in `sandbox-core`. It validates the request, creates a private per-execution workspace, prepares a cgroup v2 before source may be released to a child, and exposes attach/kill lifecycle operations plus a `ChildLaunchPermit` that cannot be issued before child attachment. The dedicated child supervisor (`cortexenv-supervisor`, `crates/sandbox-supervisor`) forks a child into fresh user/mount/PID/network/UTS/IPC namespaces, the parent writes the child's id maps and attaches it to its cgroup before exec, and the grandchild (PID 1 in the new PID namespace) hardens itself with private tmpfs mounts, a minimal `/dev`, a masked `/proc`, a read-only `/usr`, the full rlimit set, `PR_SET_NO_NEW_PRIVS`, capability drop, and a runtime-specific seccomp allowlist built with upstream `seccompiler` 0.5 (every syscall not listed is denied with `EPERM`). All three runtime profiles (Python, WASM, JavaScript) are wired into the supervised launch path: WASM and JavaScript run in out-of-process helpers behind the supervisor, and the supervisor pivots every runtime into a minimal rootfs. Deployment guarantees remain uncertified — see the external-beta blockers in the status note above.

The control-by-control implementation/evidence boundary is recorded in [`docs/security-evidence-matrix.md`](docs/security-evidence-matrix.md). Simulated cgroup file tests are intentionally not presented as proof of kernel-enforced hostile-code isolation.

The Linux child hardening primitive now maps the launching identity into a fresh user namespace (`setgroups=deny`, `uid_map`, and `gid_map`) before applying the remaining namespace controls. This primitive is fail-closed and is not a claim that every runtime already uses the complete supervisor launch path.

**Recent runtime progress:** WASM deadlines now use a per-execution Wasmtime engine and repeated epoch ticks, preventing a deadline tick during module compilation from leaving an infinite guest loop running and preventing one execution's timeout from interrupting another.

**Recent WASM memory hardening:** Each Wasmtime store now enforces the request's `memory_bytes` limit on linear memory, permits only one instance and one linear memory, and traps when `memory.grow` exceeds the limit. This is a guest-memory bound, not a cap on total process, compiler, or host memory.

**Recent process supervision progress:** On Linux targets with `waitid(WNOWAIT)` support, Python runs in its own process group; timeout and leader exit trigger cleanup before the leader is reaped. If a delegated cgroup root is configured, the Python adapter uses the prepared admission lifecycle: it reserves workspace/cgroup resources, stops the launcher, attaches it, obtains a source-release permit, and uses the admission cgroup for descendant cleanup. The native supervisor path attaches its child to the cgroup itself before exec; complete UID/GID mapping evidence for every deployment remains open. The filesystem policy (pivot_root to a minimal rootfs) is implemented and fail-closed in restricted mode.

**Recent Python supervisor progress:** When explicitly enabled, `CORTEXENV_ENABLE_LINUX_SANDBOX=true` runs Python behind the native `cortexenv-supervisor` helper with user, mount, PID, network, IPC, and UTS namespaces, a read-only `/usr`, private 16 MiB `/tmp` and 64 MiB `/workspace` tmpfs mounts, rlimits, `no_new_privs`, dropped child capabilities, and the Python seccomp allowlist. Conditional tests check namespace identity, capability state, mount flags, tmpfs limits, workspace writes, network/seccomp deny, exhaustion, crash survival, descendant cleanup, and separation from a host loopback listener. The same supervised path now covers WASM and JavaScript too (out-of-process helpers behind the supervisor); it still does not make production-isolation claims.

**Recent Linux resource-control progress:** `ResourceLimits.cpu_quota_millis` defaults to `1000` (one CPU core), accepts 100–64,000 milli-CPUs, and maps to cgroup v2 `cpu.max` with a 100 ms period. `CORTEXENV_CGROUP_ROOT` enables per-execution Python cgroups; missing controller files fail closed before Python source runs. The variable must point to a writable delegated cgroup v2 subtree with the required controllers enabled.

**Next roadmap priorities:** clear the external-beta blockers — independent security review, cgroup kernel evidence from a disposable VM, and staging-host verification (image-scan evidence landed 2026-12-11, CI run 75). Code-doable TODO work is exhausted (276 done / 11 open, all external/owner-gated; see `docs/beta-gate-checklist.md`). Known limitation, not a tracked TODO item: incremental stdout/stderr streaming (the WebSocket sends job-status snapshots only). Worker pool + autoscaling landed in Phase 29; Redis queue + Tauri shell in Phase 30, both with unverified real-Redis/native-build paths. Parquet analysis in the web UI landed in Phase 19 (server endpoint + preview). The stateful Jupyter kernel (cells sharing state through history replay) landed in Phase 15; OIDC federation and release signing are blocked on an external IdP and an operator-held key respectively.

Repository: <https://github.com/hidecard/CortexEnv>

**Step-by-step usage:** start with [`docs/quickstart.md`](docs/quickstart.md) for local setup, trusted development mode, CLI/API examples, async jobs, authentication, Docker, cgroup configuration, isolation smoke tests, and troubleshooting.

**Runtime profiles:** [`docs/runtime-profiles.md`](docs/runtime-profiles.md) documents capability discovery for WASM, JavaScript, and Python, including input formats, timeout/memory behavior, accepted network policy, and the current hostile-code limitation.

## What CortexEnv does

The project accepts an execution request containing a language, program payload, resource limits, and a network policy. The request is validated by `sandbox-common` and `sandbox-core`. The selected runtime then executes the program and returns a structured result containing an ID, exit status, stdout, stderr, timeout state, duration, and completion timestamp.

The runtime supports WebAssembly through Wasmtime, JavaScript through `deno_core`, and Python through a child interpreter process. WASM requests contain hexadecimal module bytes; JavaScript and Python requests contain source text. The CLI is a WASM smoke-test tool plus `agent session` subcommands (create/list/show/run/delete, see `docs/agent-sessions.md`), while the API and Rust runtime dispatcher can execute all eleven runtimes (WASM, JavaScript, TypeScript, Python, Shell, R, Julia, and the C/C++/Go/Rust build profiles). Python requires `python3` (or `python` on Windows); `CORTEXENV_PYTHON` can select another interpreter executable.

## Architecture

```mermaid
flowchart LR
    Client[CLI / HTTP Client / AI Agent] --> Request[ExecutionRequest]
    Request --> Common[sandbox-common\nvalidation + shared types]
    Common --> Core[sandbox-core\nresource checks + isolation plan]
    Core --> Dispatch[sandbox-runtime\nruntime dispatcher]
    Dispatch --> Wasm[Wasmtime\nWASM execution]
    Dispatch --> JS[deno_core\nJavaScript]
    Dispatch --> Py[child process\nPython]
    Wasm --> Result[ExecutionResult]
    Result --> Client
    Agent[sandbox-agent\nbounded ReAct + ExecuteCode] --> Dispatch
    API[sandbox-api\nAxum router] --> Dispatch
```

### Execution flow

1. A client creates an `ExecutionRequest` with a UUID, language, source/module payload, resource limits, and network policy.
2. `sandbox-common` rejects empty or oversized code and validates timeout, CPU quota, memory, process, file-descriptor, and output ceilings.
3. `sandbox-core` validates and records an explicit isolation plan. `network: deny` is enforced by a network namespace only when the supervisor is enabled (`CORTEXENV_ENABLE_LINUX_SANDBOX=true`); otherwise host-level network isolation is not enforced. The supervised path covers all four runtimes.
4. `sandbox-runtime` dispatches to the selected runtime. WASM bytes are supplied as hexadecimal text; JavaScript and Python are supplied as source text.
5. The runtime captures bounded output and returns a structured `ExecutionResult`. Wasmtime enforces guest linear-memory growth against `memory_bytes`; Python CPU, memory, swap, and process ceilings are applied only when `CORTEXENV_CGROUP_ROOT` points to a writable delegated cgroup v2 subtree. The opt-in supervisor pivots every runtime into a minimal rootfs (read-only `/usr`, bounded private tmpfs locations) with the old host root detached; when the kernel refuses the pivot, restricted mode fails closed (exit 77) instead of falling back. Total process memory remains uncapped without cgroups. In-process (unsupervised) execution has no OS memory/process limits.
6. The API or CLI serializes the result as JSON for the caller.

## Workspace layout

| Component | Responsibility |
| --- | --- |
| `sandbox-common` | Shared request/result/configuration types, errors, language and network policy enums, and bounded resource validation. |
| `sandbox-core` | Execution validation, tracing hook, fail-closed isolation plan, cgroup v2 CPU/memory/swap/PID controls, and per-execution temporary workspaces with traversal-safe path resolution. |
| `sandbox-runtime` | Runtime dispatch for Wasmtime with per-store memory/deadline limits, `deno_core` JavaScript, and Python child execution with Linux process-group supervision plus the native supervisor (namespaces, seccomp allowlist) and cgroup v2 attachment. |
| `sandbox-api` | Axum router and server with `GET /health`, synchronous `POST /v1/execute`, asynchronous `POST /v1/execute/async`, job list/get/cancel/delete, artifact upload/download, audit, approvals, and WebSocket streaming (`GET /v1/stream`). |
| `sandbox-agent` | Provider-neutral `ExecuteCode` and `ChatModel` traits, an OpenAI-compatible chat-completions client, and a bounded ReAct execution loop. |
| `sandbox-cli` | Local command-line runner, distributed as the `cortexenv` executable. |
| `sandbox-supervisor` | Dedicated per-execution Linux child supervisor (`cortexenv-supervisor` binary) for all eleven runtimes. |
| `sandbox-wasm-helper` | Out-of-process WASM runner (`cortexenv-wasm-helper` binary) behind the supervisor. |
| `sandbox-js-helper` | Out-of-process JavaScript runner (`cortexenv-js-helper` binary) behind the supervisor. |
| `sandbox-mcp` | MCP stdio server (`cortexenv-mcp` binary) exposing the v1 API as tools. |
| `CortexEnv` root crate | Workspace marker and project metadata. |

## SDKs and MCP server

Client libraries for the v1 API live under `sdks/` (see `docs/sdks.md`):

- **Python** (`sdks/python/`, stdlib only): `pip install -e sdks/python`,
  then `CortexEnvClient(base_url, api_key=…)`.
- **TypeScript** (`sdks/typescript/`, zero runtime deps): see
  `sdks/typescript/README.md`.

Both expose `execute` / `execute_async` / `get_execution` /
`list_executions` / `cancel` / `delete`, artifact upload/download,
audit, and approvals, with typed errors and idempotency keys on async
submit. Sync execute returns the bare `ExecutionResult`; async
returns the bare job UUID — see `docs/sdks.md` for the exact wire
facts (the OpenAPI doc used to disagree; it was corrected in
Phase 13).

The **MCP server** (`crates/sandbox-mcp/`, `docs/mcp.md`) exposes the
same API as 13 tools over stdio:

```sh
CORTEXENV_BASE_URL=http://127.0.0.1:8080 CORTEXENV_API_KEY=… cargo run -p sandbox-mcp --bin cortexenv-mcp
```

## Language-model client

`sandbox-agent` defines a provider-neutral `ChatModel` trait and ships an OpenAI Chat Completions-compatible HTTP client. Configure the API key in the host application rather than hard-coding it; for example:

```rust
use sandbox_agent::{
    llm::OpenAiCompatibleClient,
    react::{ReActAgent, ReActConfig},
    Runtime, RuntimeTool,
};
use std::sync::Arc;

async fn run_agent() -> Result<(), Box<dyn std::error::Error>> {
    let model = OpenAiCompatibleClient::new(
        "https://api.openai.com/v1",
        std::env::var("CORTEXENV_LLM_API_KEY")?,
        "your-model-name",
    )?;
    let agent = ReActAgent::new(
        model,
        RuntimeTool::new(Arc::new(Runtime::default())),
        ReActConfig::default(),
    );
    let outcome = agent.run("Write and run a short Python greeting.").await?;
    println!("{}", outcome.answer);
    Ok(())
}
```

The adapter returns plain assistant text. `ReActAgent` interprets strict JSON `execute`/`final` actions, uses `ExecuteCode`, and can perform at most 10 sandbox executions per run (3 by default). Generated requests use the configured ceilings and `network: deny` policy; execution output is passed back as bounded, explicitly untrusted feedback. **The host does not yet enforce complete OS-level network/resource isolation, so this agent is not a security boundary for hostile code.** Stateful sessions persist conversation and tool state across runs (see `docs/agent-sessions.md`) and can be run over HTTP (`POST /v1/agent/sessions/:id/run`, Phase 15), including an end-to-end run test with the real ReAct loop. Use an HTTPS endpoint for remote providers; HTTP is useful only for trusted local development endpoints.

## Requirements

- Rust stable and Cargo
- Python 3 is required only to execute Python requests; select a non-default interpreter with `CORTEXENV_PYTHON`
- Bubblewrap is no longer used. Unprivileged user namespaces are required for the opt-in Linux supervisor path (`CORTEXENV_ENABLE_LINUX_SANDBOX=true`); the host/container must allow them.
- A Linux environment is required for the supervisor/seccomp path; it is target-gated off on other platforms.
- No system OpenSSL development package is required for the current HTTP client configuration; `reqwest` uses `rustls-tls`

Install Rust if needed:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
```

## Build and test

From the repository root:

```bash
cargo fmt --all -- --check
cargo test --workspace
```

Current results (Phase 30, Linux VM): **379 passed, 0 failed, 1 ignored** across the workspace (incl. `sandbox-runtime` 97 with the R/Julia + separate build/run-environment + ML-profile tests, `sandbox-api` 121 with the guest-output redaction, session-import, worker-claim, external-worker, Redis-queue (fake RESP server), and Tauri-CORS tests, `sandbox-cli` 16 local-lifecycle/cache/sync/worker-pool tests, `sandbox-js-helper` 9 with the TypeScript transpile tests, `sandbox-mcp` 16 unit + 1 integration, `sandbox-supervisor` 8, `sandbox-wasm-helper` 5). CI run 75 (2026-12-11) was the first fully-green run; current reference CI run 156 is green (Ubuntu + Windows, Docker build/smoke, Trivy 0 vulnerabilities). The workspace tests cover API/security modes, request/resource validation, cgroup admission primitives, runtime deadlines/output limits, compile/startup/shutdown timeouts, agent behavior, and agent-session runs over HTTP, plus the Phase 16 project model (store persistence/membership/quota) and its HTTP endpoints (CRUD, member management, role enforcement, 404/429 paths, storage-limit uploads), the Phase 17 rate-limiter + non-zero-exit fixes, and the Phase 18 WebSocket `?token=<redacted> auth + project-membership audit events. On Linux, conditional supervisor tests check namespace IDs, zero child capabilities, read-only `/usr`, bounded private tmpfs, workspace writes, network/seccomp deny, exhaustion, crash survival, descendant cleanup, and host-loopback separation; they skip when the supervisor binary or rootless namespaces are unavailable. Documentation tests run for all crates.

Other suites:

```bash
cd web && npm test                 # 63 Vitest tests, all passing
cd web && npm run test:e2e         # 39 Playwright tests, all passing (login, run, history, usage, a11y, upload, live WS stream + reconnect)
cd sdks/python && python3 -m unittest discover -s tests -v   # 32 tests: 31 pass, 1 skipped (live smoke)
cd sdks/typescript && npm test     # 31 tests, all passing; npm run typecheck is clean
cd extensions/vscode && npm test   # tsc clean + 13 smoke + 15 glue checks (stubbed vscode API)
cd integrations/jupyter && python -m unittest discover -s tests  # 17 tests, incl. real-kernel stateful-cell e2e
bash scripts/pilot-gate.sh         # 7 gates for the trusted pilot (fmt, full suite, adversarial subset, backup/restore, audit-chain verify, web, restricted-mode run)
```

## Docker usage

The repository includes a multi-stage, non-root Docker image for the API server. Build and run it locally:

```bash
docker build -t cortexenv:local .
docker run --rm --name cortexenv \
  --publish 8080:8080 \
  --cap-drop=ALL \
  --security-opt=no-new-privileges \
  cortexenv:local
```

The container listens on `0.0.0.0:8080`, includes a Docker health check, and uses `/tmp` for temporary execution workspaces. For the easiest local setup, use Compose:

```bash
docker compose up --build
curl http://127.0.0.1:8080/health
docker compose down
```

#### Optional Python supervisor mode

The runtime image includes the `cortexenv-supervisor` helper next to the server binary. On a Linux host/container that allows unprivileged user namespaces, enable the supervised path explicitly:

```bash
CORTEXENV_ENABLE_LINUX_SANDBOX=true docker compose up --build
```

Namespace setup failure stops execution; there is no unrestricted fallback. The mode creates user/mount/PID/network/IPC/UTS namespaces, remounts the sandbox root read-only, provides 16 MiB `/tmp` and 64 MiB `/workspace` tmpfs mounts, installs the runtime seccomp allowlist, and drops child capabilities. It does not expose the host workspace, and is not certified for hostile multi-tenant workloads. `CORTEXENV_CGROUP_ROOT` is a separate setting for delegated cgroup limits. Do not grant broad capabilities or host mounts to work around a failed namespace preflight.

Run the same health smoke test used by CI after building the image:

```bash
bash scripts/docker-smoke-test.sh
```

If Rust and Docker CLI are not installed on the host, run the smoke test from the included Docker test environment. It uses the host Docker daemon through `/var/run/docker.sock`, builds the image, starts a temporary container, checks `/health`, and removes the container automatically:

```bash
docker compose -f docker-compose.smoke.yml run --rm smoke-test
```

This setup is intended for Linux, macOS Docker Desktop, and Linux containers through WSL2. The Docker daemon must be running. Mounting the Docker socket gives the test environment permission to create containers, so use it only with this trusted repository. On Docker Desktop, enable Linux containers before running the command.

Tagged releases publish `ghcr.io/hidecard/cortexenv:<tag>` and `ghcr.io/hidecard/cortexenv:latest`. The image is intended for the API server; the CLI executable remains available separately for local WASM smoke tests.

### Phase 1 Linux isolation smoke tests

The repository includes guarded probes for the Phase 1 namespace and seccomp prerequisites. They never submit code to the API. Run them only as an unprivileged user inside a disposable Linux VM or isolated CI runner; the namespace probe creates user, mount, PID, network, UTS, and IPC namespaces in a child process, and the seccomp probe installs strict seccomp only in its forked child:

```bash
# Safe unit checks plus kernel probes. The command returns 77 when the host
# or container refuses an optional kernel feature, rather than treating it as
# a successful production-isolation result.
bash scripts/security/run-phase1-smoke.sh

# Opt in to the namespace probe after reviewing the safety rules:
CORTEXENV_RUN_ISOLATION_SMOKE=1 bash scripts/security/phase1-isolation-smoke.sh

python3 scripts/security/seccomp-kernel-smoke.py

# Check the cgroup v2 controllers and delegated limit files. This is read-only.
CORTEXENV_RUN_ISOLATION_SMOKE=1 bash scripts/security/cgroup-v2-smoke.sh
```

These scripts verify kernel primitives and the fail-closed foundation only. They do **not** prove that runtime-specific seccomp profiles, UID/GID mapping, mounts, cgroup attachment, network policy, or the production child supervisor are active. See [`docs/security-testing.md`](docs/security-testing.md) before running them.

## CLI usage

The `cortexenv` CLI takes a file containing hexadecimal WASM bytes. This minimal empty module is enough to verify loading and execution:

```bash
printf '0061736d01000000' > /tmp/empty.wasm.hex
cargo run -p sandbox-cli --bin cortexenv -- --file /tmp/empty.wasm.hex
```

Expected output is JSON similar to:

```json
{
  "id": "...",
  "exit_code": 0,
  "stdout": "",
  "stderr": "",
  "timed_out": false,
  "duration_ms": 1,
  "completed_at": "2026-11-09T15:57:54Z"
}
```

The CLI supports a custom timeout:

```bash
cargo run -p sandbox-cli --bin cortexenv -- --file /tmp/empty.wasm.hex --timeout-ms 1000
```

Other subcommands: `local start|stop|status|restart` (local engine
lifecycle), `agent session-*` (stateful agent sessions),
`cache add|list|verify|prune|path|export` (offline package/model
cache, see `docs/offline-cache.md`), `sync push|pull` (copy agent
sessions between a local data directory and a remote API), and
`backup`/`restore`/`migrate`/`jobs`/`audit-verify` for durable data.
Run `cortexenv --help` for the full list.

## API usage

`sandbox-api` exposes both a router and the `cortexenv-server` binary. Start the server with `cargo run -p sandbox-api --bin cortexenv-server`; it binds to `127.0.0.1:8080` by default, or to the `CORTEXENV_BIND` environment variable. Ctrl-C triggers graceful shutdown. The available routes are:

- `GET /health` returns `ok`.
- `POST /v1/execute` accepts a JSON `ExecutionRequest` and returns an `ExecutionResult`, `400` for invalid input, `429` when the authenticated principal's execution quota is full, or `503` when all global execution slots are occupied.
- `POST /v1/execute/async` validates the request, returns `202 Accepted` with the request UUID, and runs the job in the background; reusing your own ID returns `409`, IDs belonging to another authenticated principal return `404`, per-principal quota exhaustion returns `429`, and full global capacity returns `503`.
- `GET /v1/executions/:id` returns `running`, `completed`, or `failed` status from the durable job store (queued/starting/running read as `running`; timed-out, cancelled, and expired jobs read as `failed`); unknown IDs and jobs owned by another authenticated principal both return `404`, and authenticated-principal rate-limit hits return `429`.
- `GET /v1/executions` lists the caller's jobs (cursor pagination); `POST /v1/executions/:id/cancel` cancels a job; `DELETE /v1/executions/:id` deletes a terminal job (may require an approved approval when `CORTEXENV_REQUIRE_DELETE_APPROVAL=true`).
- `POST /v1/executions/:id/artifacts` uploads an artifact (Developer+); `GET /v1/artifacts/:sha256` downloads one.
- `GET /v1/audit` lists audit events (Administrator); `GET/POST /v1/approvals` and `/v1/approvals/:id/approve|deny` manage destructive-action approvals.
- `GET /v1/stream?id=<uuid>` upgrades to WebSocket and streams the caller's job status until it is `completed` or `failed`; unknown or other-principal jobs return `404` before the upgrade, and authenticated-principal rate-limit hits return `429`. Browsers cannot send auth headers on a WebSocket handshake, so the stream also accepts the credential as a `?token=<redacted> query parameter (Phase 18), validated through the same API-key/JWT path as header auth; the server never logs the query string (request log records the path only).
- `GET /metrics` returns Prometheus text-format request, execution outcome, timeout, and duration counters. It is public only when no auth is configured; with auth configured it requires Operator+.

Every response includes an `x-request-id` UUID for correlation. Requests larger than 16 MiB are rejected before JSON parsing. A global governor rate limit allows 10 requests per second with a burst of 20. When authentication is enabled, every non-exempt request is also subject to an in-memory token bucket keyed by the validated JWT `sub` or the shared static API key: `CORTEXENV_PER_KEY_REQUESTS_PER_SECOND` defaults to `5`, and `CORTEXENV_PER_KEY_REQUEST_BURST` defaults to `10` (each accepts `1`–`10000`). Per-principal rate-limit responses include `Retry-After`. The per-principal bucket map is capped at 10,000 identities; request-triggered cleanup reclaims identities idle for 10 minutes, and unknown identities are temporarily rejected when the cap is full. These limits are process-local and reset on restart, so they are not durable or distributed quotas.

Execution is bounded globally by `CORTEXENV_MAX_CONCURRENT_EXECUTIONS` (default `4`, accepted range `1`–`1024`) and, when authentication is enabled, per authenticated principal by `CORTEXENV_MAX_EXECUTIONS_PER_KEY` (default `2`, accepted range `1`–`1024`). Exceeding the per-principal execution quota returns `429 Too Many Requests`; exhausting total server capacity returns `503 Service Unavailable`. Reusing your own ID already in the async result store returns `409 Conflict` rather than overwriting the existing job; another principal's ID remains hidden with `404`.

Execution responses return actionable request-validation messages and sanitized runtime/server errors. Detailed runtime failures are recorded in server logs with the execution ID; host paths and internal engine diagnostics are not returned to clients.

Completed async results are kept in the durable file-backed job store. `CORTEXENV_MAX_STORED_EXECUTIONS` sets the retained completed-job limit (default `1000`, accepted range `1`–`100000`); when full, the oldest completed result is evicted. Running jobs are never evicted.

Set a non-blank `CORTEXENV_API_KEY` to protect execution routes with a static key, or a non-blank `CORTEXENV_JWT_SECRET` to enable JWT bearer authentication; empty/whitespace values are treated as unset. JWTs must use HS256, include a non-empty `sub` claim of at most 256 bytes and an unexpired `exp` claim, and the secret must be at least 32 bytes. If both settings are present, either valid credential is accepted. A configured but too-short JWT secret fails closed and rejects JWTs. `GET /health` remains public for container health checks. JWT quotas are keyed by the validated `sub`; the single configured static API key has its own shared quota identity. Clients can authenticate with either `Authorization: Bearer <key-or-token>` or `x-api-key: <static-key>`:

```bash
CORTEXENV_API_KEY=change-me cargo run -p sandbox-api --bin cortexenv-server
curl -H 'Authorization: Bearer change-me' http://127.0.0.1:8080/v1/executions/<execution-id>
```

Async jobs are associated with the authenticated principal that submitted them. JWT subjects can only retrieve or stream their own jobs; the shared static API key is one shared principal. Requests for another principal's job return `404` to avoid revealing whether the job exists. Job ownership is durable (stored with the job record); the daily execution quota is durable too (file-backed per-day counters, Phase 14). The concurrent execution/request-rate quotas are still process-local and in-memory — they reset on restart and are not distributed or durable.

The `/metrics` endpoint requires Operator+ when authentication is configured (public only without auth). It exports `cortexenv_api_requests_total`, execution outcome counters, and duration sum/count values. Keep the metrics port private or put it behind an authenticated reverse proxy when exposing the service outside a trusted network.

For example, after receiving an ID from `/v1/execute/async`, connect with a WebSocket client:

```bash
websocat "ws://127.0.0.1:8080/v1/stream?id=<execution-id>"
```

A request shape is:

```json
{
  "language": "wasm",
  "code": "0061736d01000000",
  "limits": {
    "timeout_ms": 5000,
    "memory_bytes": 134217728,
    "process_count": 32,
    "file_descriptors": 64,
    "output_bytes": 1048576
  },
  "network": "deny"
}
```

The `id` field is generated automatically when omitted. The language values are `wasm`, `javascript`, `python`, `shell`, `typescript`, `r`, `julia`, `c`, `cpp`, `go`, and `rust`; all are executable through the runtime/API. `code` is hexadecimal for WASM and source text for the rest. R/Julia need the host interpreter installed (`CORTEXENV_RSCRIPT`/`CORTEXENV_JULIA` override; a missing interpreter is a clear runtime error, and restricted mode needs it under `/usr`). The C/C++/Go/Rust build profiles are Linux-only with separate build and run environments (Phase 26: compile in a build child behind the `build` seccomp profile, run in a fresh run child behind the `native` profile with no source file; one request deadline covers both stages; single file, stdlib/system libraries only, no dependency fetching; `CORTEXENV_CC`/`CORTEXENV_CXX`/`CORTEXENV_GO`/`CORTEXENV_RUSTC` override the compiler; a compile failure returns the compiler's exit code and diagnostics). TypeScript is transpiled with `deno_ast` (type-stripping only, no type checking) and run through the same `deno_core` isolate/helper path as JavaScript; in restricted mode the transpilation happens inside the supervised JS helper, never in the API process. `output_bytes` caps stdout and stderr separately and is limited to 16 MiB per stream. Python execution requires an installed interpreter. The adapters do not yet provide an OS-level hostile-code boundary.

For example, JavaScript and Python source can be submitted through the same execution endpoint:

```bash
curl -sS http://127.0.0.1:8080/v1/execute \
  -H 'content-type: application/json' \
  -d '{"language":"javascript","code":"console.log(\u0027hello from JS\u0027)"}'

curl -sS http://127.0.0.1:8080/v1/execute \
  -H 'content-type: application/json' \
  -d '{"language":"python","code":"print(\u0027hello from Python\u0027)"}'
```

## GitHub Actions CI

Every push to `main` and every pull request targeting `main` runs [`.github/workflows/ci.yml`](.github/workflows/ci.yml) on both Ubuntu and Windows, plus a Docker job that builds the image, runs its `/health` smoke test, and scans it with Trivy (fail on known-fixed CRITICAL). CI run 75 (commit `ccc7dfae`, 2026-12-11) is the first fully-green run — Ubuntu, Windows, Docker, and the Trivy scan (0 CRITICAL findings) all pass. A GitLab CI mirror exists as [`.gitlab-ci.yml`](.gitlab-ci.yml) (fmt check, workspace tests, web tests + build, release checksums, Docker + Trivy) — its YAML is validated locally but it has never run on a real GitLab runner.

Both Ubuntu and Windows jobs run the complete workspace test. Linux-only isolation dependencies are target-gated, so Windows validates the full cross-platform build as well as the release `cortexenv.exe` executable. The Windows job also uploads that executable as a workflow artifact; OS-level isolation remains a Linux-only hardening path.

To run the same checks locally on Windows PowerShell after installing Rust stable and Visual Studio C++ Build Tools:

```powershell
cargo fmt --all -- --check
cargo build -p sandbox-cli --bin cortexenv --release
cargo test --workspace
```

## Distributable binaries

The CLI binary is named `cortexenv`. GitHub Actions builds a Windows executable and a Debian package whenever a version tag such as `v0.1.0` is pushed. The release workflow is [`.github/workflows/release.yml`](.github/workflows/release.yml) and publishes the artifacts to a GitHub Release for version tags.

Local packaging for all six binaries (Linux `.deb` + tarball,
Windows zip/NSIS, macOS tarball/Homebrew formula template) lives in
[`packaging/`](packaging/README.md); the `.deb` and tarball are built
and inspected in the dev VM, the Windows/macOS artifacts are
templates until run on those platforms.

### Build the Windows `.exe`

On Windows PowerShell:

```powershell
cargo build -p sandbox-cli --bin cortexenv --release
```

The executable is created at:

```text
target\release\cortexenv.exe
```

Run it with a hex-encoded WASM module:

```powershell
.\target\release\cortexenv.exe --file .\empty.wasm.hex
```

### Build the Linux `.deb`

On Debian/Ubuntu or WSL2 Ubuntu:

```bash
cargo install cargo-deb --locked
cargo build -p sandbox-cli --bin cortexenv --release
cargo deb -p sandbox-cli --no-build
```

The package is written to `target/debian/` and installs the command as `/usr/bin/cortexenv`. Install it with:

```bash
sudo apt install ./target/debian/cortexenv_*.deb
cortexenv --help
```

To publish both artifacts automatically, create and push a version tag:

```bash
git tag v0.1.0
git push origin v0.1.0
```

The tag workflow builds `cortexenv-windows-x86_64.exe`, builds the Debian `amd64` package, publishes the Docker image to GHCR, and creates a GitHub Release with the Windows and Debian files attached. On ordinary pushes and pull requests, the CI workflow builds the Docker image and runs its `/health` smoke test; Windows CI uploads the `.exe` as a downloadable workflow artifact.

To download the Windows executable from GitHub Actions, open the successful `Rust CI` or tagged release workflow run and download the `cortexenv-windows-x86_64` artifact. In PowerShell:

```powershell
.\cortexenv-windows-x86_64.exe --file .\empty.wasm.hex
```

## Security model and limitations

CortexEnv intentionally does not claim to be a production hostile-code boundary yet. The following controls **are implemented** in the supervised path (`CORTEXENV_ENABLE_LINUX_SANDBOX=true`, restricted mode): PID, mount, network, UTS, IPC, and user namespaces; cgroup CPU, memory, process, and file-descriptor enforcement (when `CORTEXENV_CGROUP_ROOT` is configured); runtime seccomp allowlists and capability dropping; pivot_root filesystem isolation; process-tree supervision with OS-enforced kill/resource guarantees; per-key quotas and tenant isolation via roles and job ownership. What is still missing before production use:

- independent security review
- cgroup kernel evidence from a disposable VM (this VM has no cgroup controllers)
- staging-host verification, including the restricted-mode run on real deployment hardware
- distributed quota accounting: the daily execution quota is durable and file-backed (Phase 14), but there is no cross-node coordination — per-principal request/concurrency buckets remain process-local, and two servers sharing one data directory would last-writer-win
- incremental stdout/stderr streaming (the WebSocket sends job-status snapshots only; output appears when the run finishes)

The [security testing checklist](docs/security-testing.md) separates current automated checks from tests blocked on the child supervisor. It is a testing plan, not penetration-test certification.

JavaScript and TypeScript run behind the out-of-process `cortexenv-js-helper` (TypeScript is transpiled inside the helper, so untrusted TS is never parsed in the API process) (a `deno_core` isolate in the helper process) when the Linux supervisor is enabled, and in an in-process V8 isolate with a minimal console-only op set otherwise; the V8 deadline can terminate synchronous script execution, but OS memory/process limits are not enforced in-process. WASM runs behind the out-of-process `cortexenv-wasm-helper` the same way. Python runs as a direct child with isolated interpreter startup, a temporary working directory, cleared inherited environment, a deadline, and bounded captured output when unsupervised; behind the supervisor it runs in namespaces with seccomp and a minimal rootfs. Unsupervised, Python can still access files and network available to the service account and can spawn descendants that are not killed with the parent. Do not execute hostile or untrusted code outside restricted mode.

The runtime now has an explicit `CORTEXENV_SECURITY_MODE` gate. `trusted` (the backwards-compatible development default) permits the current adapters; `hostile-code` fails closed during `Runtime::new` before the API listener can start, while `restricted` and `production` start the service and gate execution per request (all eleven runtimes only behind the child supervisor, each with its named seccomp allowlist), with an execute-time check as defense in depth. Production deployments must set `CORTEXENV_SECURITY_MODE=restricted` rather than relying on the development default.

Never execute untrusted hostile code with elevated privileges. Treat the current `IsolationPlan` as a design boundary and validation layer, not as proof that the operating-system isolation controls are already active on a given host — run the pilot gate and the disposable-VM evidence checks on the deployment host first.

## Development roadmap

The authoritative roadmap is tracked in [`TODO.md`](TODO.md). It preserves completed repository work and adds the supplied five-phase plan: Phase 1 security and durable infrastructure; Phase 2 language adapters and toolchains; Phase 3 files, artifacts, stateful sessions, and GPU support; Phase 4 IoT/network controls and ARM64 edge builds; and Phase 5 long-running engineering and agricultural workloads.

The child-supervisor gate is done: the real Linux supervisor creates the required namespaces, applies cgroup limits before source execution, configures seccomp and capabilities, mounts a minimal filesystem via pivot_root, supervises the complete child cgroup, and is covered by conditional integration tests plus the pilot gate (G7). What remains is evidence, not the mechanism: independent security review, cgroup kernel evidence, and staging-host verification (image-scan evidence landed 2026-12-11, CI run 75) — the external-beta blockers listed in the status note above.

The [Linux isolation boundary](docs/linux-isolation.md) documents the implemented cgroup v2 foundation, child-hardening gate, Python process supervision, required supervisor sequence, and explicit reasons the current runtimes must not receive hostile workloads. The [security testing checklist](docs/security-testing.md) distinguishes safe automated tests from checks that must run only inside a disposable VM.

Code-doable TODO work is exhausted (276 done / 11 open, all external/owner-gated). The [beta-gate owner checklist](docs/beta-gate-checklist.md) lists exactly what the owner/external parties must do, in order; the [beta evidence index](docs/beta-evidence-index.md) maps each gate claim to existing and missing evidence for a reviewer; the [release pack](docs/release-pack.md) holds draft v0.2.0 release notes, a paste-ready GitHub Release body, and signing steps (draft only — no tag or release published; see [`CHANGELOG.md`](CHANGELOG.md)). Phase 32 added the prep pack for those owner steps — [staging runbook](docs/staging-runbook.md), [monitoring drill](docs/monitoring-drill.md), [signing setup](docs/signing-setup.md), [OIDC design](docs/oidc-design.md), [pilot invite pack](docs/pilot/invite-pack.md), [reviewer outreach](docs/reviewer-outreach.md) — preparation only, not evidence. External beta is NOT passed.

## License

MIT. See [`LICENSE`](LICENSE).

## Contributing

Contributions are welcome, especially improvements to runtime adapters, resource controls, security evidence, and documentation. Before opening a pull request:

1. Read the relevant design and security notes in `docs/`.
2. Keep changes scoped to one behavior or documentation topic.
3. Run `cargo fmt --all -- --check` and `cargo test --workspace` locally.
4. For runtime or isolation changes, also run the applicable smoke test from `scripts/` and explain any environment-dependent skip.
5. Describe the user-visible behavior, security boundary, and tests in the pull request body.

Please do not describe the current runtime as a complete hostile-code sandbox. Isolation controls are still under development; proposals that strengthen the fail-closed boundary and add reproducible evidence are especially useful.

> **Phase 33 (current; external beta NOT passed):** optional Redis distributed queue (`CORTEXENV_REDIS_URL`; real-Redis execution unverified) and Tauri desktop shell (`desktop/`; native build unverified) landed on Phase 29's worker pool/autoscaling. Workspace tests: **379 passed, 0 failed, 1 ignored**. CI run 156 (Ubuntu + Windows + Docker/Trivy, 0 vulnerabilities) is green. **External beta is NOT passed** — independent security review, cgroup kernel evidence from a disposable VM, and staging-host verification remain. Do not use as a hostile-code security boundary.
