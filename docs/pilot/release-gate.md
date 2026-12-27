# External-beta security release gate (Phase 10)

> Phase 31: owner actions to clear this gate are in `docs/beta-gate-checklist.md`; claim → evidence map in `docs/beta-evidence-index.md`.

**Status: NOT PASSED — external beta is blocked.** This gate is the
check that must pass before CortexEnv may be offered to users outside
the trusted pilot (strangers, public signup, hostile-code claims).
Each item is marked **PASS / FAIL / N/A** against real evidence from
this repo and from `scripts/pilot-gate.sh`. Nothing here is marked
passed on the basis of "it should work".

> The trusted pilot (≤ 10 known users, private host, restricted mode)
> is a different, smaller gate: see `docs/pilot/release-gate.md`'s
> sibling `docs/operations.md` (pilot procedures) and the pilot-gate
> results in `PHASE10.md`. The pilot may run while this external-beta
> gate is red; the external beta may not.

## Verdict

| Item | Result | Evidence |
|---|---|---|
| 1. Real child supervisor runs Python behind namespaces + seccomp in restricted mode | PASS | `scripts/pilot-gate.sh` G7: restricted-mode Python job completed behind `cortexenv-supervisor` (this VM). 15 supervised runtime tests pass with the supervisor resolvable (G3). |
| 2. Signal-death reporting matches the unsupervised path | PASS | Phase 10 fix: supervisor dies by the same signal (`die_by_signal`); `supervised_child_crash_does_not_break_runtime` passes; verified directly: `os.abort()` under the supervisor → returncode −11 (died by signal). |
| 3. Artifacts survive supervised execution | PASS | Phase 10 fix: supervisor copies `/workspace` back to the host dir (bounded, symlinks skipped); `supervised_python_collects_requested_workspace_artifacts` passes; verified directly with the binary. |
| 4. Adversarial suite passes (non-ignored) | PASS | G3: 26 passed, no vacuous skips (the gate exports `CORTEXENV_SUPERVISOR` so the supervised tests really run). Full suite G2: 210 passed, 0 failed, 1 ignored (Phase 11; was 191/7). |
| 5. Backup/restore round-trip on pilot data | PASS | G4: 3 real pilot jobs (2 exit 0, 1 exit 1 — see note below) + 1 artifact survived backup → restore; G5: audit chain verifies on original + restored dirs with events present. |
| 6. Audit chain integrity | PASS | G5 + `cortexenv audit-verify` (new Phase 10 CLI subcommand). |
| 7. Auth model: roles, per-principal quotas, tenant isolation | PASS* | Roles + principals file + per-principal quotas + audit (Phase 6); tenant-isolation test passes. *See item 13: the cross-principal job-access test is still open. |
| 8. `/metrics` is Operator+ only | PASS | Phase 6/7; pilot compose keeps Caddy from bypassing it. |
| 9. TLS / reverse-proxy deployment exists | PASS* | `docker-compose.pilot.yml` + `deploy/Caddyfile.pilot` (parses; not run — no Docker in this VM). *Not verified live on a staging host. |
| 10. Durable jobs/artifacts/audit survive restart | PASS | Phase 5 + G4/G5 evidence above. |
| 11. Retention / deletion enforced | PASS* | 30-day job + artifact retention (code defaults); deletion on request is a manual operator process (`docs/pilot/notice.md`). *No automated deletion drill has been run. |
| 12. Limitations honestly disclosed | PASS | `docs/pilot/notice.md` + README + this gate. Phase 4 disclosure item ticked in Phase 10. |
| 13. Cross-principal job/result access test | PASS | Phase 12: `tenant_isolation_between_jwt_principals` extended — Bob (user) cannot GET, list, DELETE, or cancel Alice's (developer) job (404/403), cannot download her artifact (404), while Carol (operator) can download it (200, bytes verified). Covers JWT principals; API-key principals share the same `job_visible_to` path. |
| 14. Escape / traversal / symlink / host-secret / Docker-socket tests | PASS | Phase 11: the 5 tests are un-ignored and pass in this VM behind the pivot_root minimal rootfs. Caveat (Phase 12): the pivot is now fail-closed in restricted mode (`--require-pivot`, exit 77 → `SandboxError::Isolation`); the procfs-mask and `/` remount degradations still warn-and-continue — the proc mask hides host proc files rather than leaking them, and root_readonly only matters in the legacy layout which restricted mode no longer reaches. |
| 15. Filesystem policy complete (pivot_root minimal rootfs) | PASS* | Phase 11: implemented — the supervisor assembles a minimal rootfs (read-only `/usr`, private `/tmp` + `/workspace` tmpfs, minimal `/dev`, fresh/masked `/proc`, `/usr` top-level links) and pivots into it; the old host root is detached. Phase 12: the pivot fallback is fail-closed in restricted mode (`--require-pivot`). *Disposable-VM evidence (item 22) is still missing. |
| 16. Cgroup kernel enforcement evidence | FAIL | Unit-level only. No kernel-enforced cgroup evidence from a disposable VM/CI run; swap/pids exhaustion evidence missing. |
| 17. WASM/JS out-of-process supervisor | PASS | Phase 12: JavaScript is done — `cortexenv-js-helper` (deno_core isolate in the helper process, JSON IPC, deadline + limits, JS seccomp profile) behind the supervisor, allowed in restricted mode. Proven for real: the gate exports `CORTEXENV_REQUIRE_SUPERVISOR=1`, which panics on any silent skip — and the proof round found and fixed two real bugs the earlier vacuous passes had hidden: (1) the supervisor installed the WASM/JS seccomp profile before exec, but those profiles deny `execve`, so no helper could ever exec (exit 77) — helpers now install their own profile right after exec, before running guest code; (2) V8 reserves ~1 TiB virtual at isolate creation, so `RLIMIT_AS` is floored to 2 TiB for the JS profile (virtual guard only; cgroup bounds RSS). Test-binary resolution fixed too (binaries live under `target/debug/build/<crate>/<hash>/out/`, not `deps/`), and dispatch tests now restore env vars instead of removing them. WASM supervised execution was broken the same way and is fixed by the same changes. |
| 18. V8 concurrent-isolate segfault | PASS | Phase 11: root-caused to a one-time V8 snapshot-init race (bare isolates on two threads segfault; one warmup isolate first makes concurrent creation safe) and fixed with a `Once` warmup in the JS adapter. The concurrent test is un-ignored and passes; a regression test pins the warmup. `deno_core` upgrade (0.338 → 0.414 latest) remains an optional follow-up, not done. |
| 19. Dependency audit: wasmtime major upgrade | PASS* | Phase 11: wasmtime 28.0.1/24.0.13 → 51.0.1, unused wasi-common removed; the audit script's multi-line `patched` parsing bug was fixed (old "81/72 findings" were inflated). True findings 69 → 7, wasmtime 57 → 0. Phase 12: Trivy scan step added to the CI `docker` job (fail on known-fixed CRITICAL, `ignore-unfixed: true`) and documented in `docs/operations.md`; the Dockerfile now ships both helper binaries. *First scan evidence landed 2026-12-11: CI run 75 (commit ccc7dfae, 2026-12-11) is the first fully-green run: Ubuntu + Windows tests pass, Docker build + smoke test pass, and the Trivy image scan PASSes with 0 CRITICAL findings (target `cortexenv:ci`, debian 12.15). The scan had never run before (Docker job skipped in runs 70–72/74; run 73 failed in setup on the nonexistent `trivy-action@0.24.0` pin, fixed in `732c330e`). |
| 20. Fuzzing (request parser + runtime adapters) | PASS* | Phase 12: seeded deterministic fuzz tests (fixed-seed xorshift, replayable) — 256 contract inputs (random bytes + mutated valid requests) never panic the parser/validator, 64 random WASM modules are rejected safely, 16 random JS sources return a normal result within their deadline. *These are deterministic stand-ins, not a cargo-fuzz/nightly campaign; a real fuzzer remains an optional follow-up. |
| 21. Compile/startup/shutdown timeout tests | PASS | Phase 13: `server_becomes_healthy_within_deadline` (10 s poll deadline), `shutdown_drains_in_flight_job` (2 s job, shutdown waits ~2 s), `shutdown_grace_expiry_reports_not_drained` (30 s job, 200 ms grace → not drained, then cancelled), `wasm_slow_compile_with_tiny_timeout_reports_timed_out` (1 000-function module, 25 ms timeout → timed_out) + generous-timeout control, `python_sleep_past_timeout_reports_timed_out_quickly` (30 s sleep, 500 ms timeout → timed_out in 0.5 s). All pass; TODO 172 ticked. |
| 22. Security smoke scripts run in a disposable Linux VM/CI with versioned evidence | FAIL | TODO Phase 4 item open; evidence so far is this VM only. |
| 23. Independent security review | FAIL | Not done. No reviewer, no date. |
| 24. Release artifacts pinned / signed / scanned | N/A | No release has been cut from this tree; pinning/signing/scanning belongs to the release process, not the pilot. Must be done before any public release. |
| 25. Staging-host verification (restricted mode + TLS + backup drill on the real host) | FAIL | The pilot gate passes in this VM, but the staging host is a different kernel/container setup. G7 must be re-run on the staging host before users are invited. |

## What blocks external beta (in order)

1. **Independent security review** (item 23) — no external beta
   without a second pair of eyes on the boundary.
2. **Cgroup kernel enforcement evidence** (item 16) — needs a
   disposable VM/CI run with versioned evidence.
3. Items 21, 22, 25 — test-coverage and staging gaps that must close
   before the beta, in that order.

## What does NOT block the trusted pilot

Items 1–12 pass (with the noted caveats). The pilot's risk is bounded
by: ≤ 10 known users, private host, restricted mode (Python + WASM +
JavaScript, all behind the child supervisor), default-deny network, no
public signup, manual approval for real datasets, and deletion on
request. The pilot must still re-run
`scripts/pilot-gate.sh` on the staging host (item 25) before inviting
users.

## Notes (not gate items, recorded so nobody is surprised)

- **"Completed" does not mean "succeeded".** `JobState::Completed`
  (and `executions_completed_total`) mean "the execution ran to
  completion", whatever the exit code: a Python job that raises
  (exit 1) is recorded `Completed` with `result.exit_code == 1`
  (`Failed` is reserved for infrastructure failures, which are the
  only retryable ones). The pilot metrics script judges success on
  `result.exit_code == 0` and reports non-zero-exit completions
  separately; the pilot-gate G4 job asserts exit codes `[0, 0, 1]`
  for this reason. Changing the worker mapping is a contract change
  for after the pilot, not a pilot fix.
- **The supervised tests used to skip silently.** `supervised_*`
  tests return early when the supervisor binary cannot be resolved,
  so a green suite did not prove the supervisor ran. The pilot gate
  exports `CORTEXENV_SUPERVISOR` and fails G3 if any test prints
  "skipping supervised test". Found in Phase 10; 4 of those tests
  then failed for real and were fixed (signal propagation,
  artifact copy-back, 2 test-expectation corrections — see
  `PHASE10.md`).
- **PID 1 signal immunity.** The supervised runtime is PID 1 in its
  namespace, and the kernel ignores asynchronous fatal signals sent
  to a namespace init (even SIGKILL from its own children). A
  supervised program that raises a signal on itself does not die
  (except via glibc `abort()`'s escalation, which dies by SIGSEGV).
  Synchronous faults (a real segfault) still kill it. The supervisor
  now propagates genuine signal deaths; self-signalled "crashes"
  that PID 1 ignores remain a known fidelity gap.
