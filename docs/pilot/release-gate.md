# External-beta security release gate (Phase 10)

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
| 4. Adversarial suite passes (non-ignored) | PASS | G3: 26 passed, no vacuous skips (the gate exports `CORTEXENV_SUPERVISOR` so the supervised tests really run). Full suite G2: 191 passed, 0 failed, 7 ignored. |
| 5. Backup/restore round-trip on pilot data | PASS | G4: 3 real pilot jobs (2 exit 0, 1 exit 1 — see note below) + 1 artifact survived backup → restore; G5: audit chain verifies on original + restored dirs with events present. |
| 6. Audit chain integrity | PASS | G5 + `cortexenv audit-verify` (new Phase 10 CLI subcommand). |
| 7. Auth model: roles, per-principal quotas, tenant isolation | PASS* | Roles + principals file + per-principal quotas + audit (Phase 6); tenant-isolation test passes. *See item 13: the cross-principal job-access test is still open. |
| 8. `/metrics` is Operator+ only | PASS | Phase 6/7; pilot compose keeps Caddy from bypassing it. |
| 9. TLS / reverse-proxy deployment exists | PASS* | `docker-compose.pilot.yml` + `deploy/Caddyfile.pilot` (parses; not run — no Docker in this VM). *Not verified live on a staging host. |
| 10. Durable jobs/artifacts/audit survive restart | PASS | Phase 5 + G4/G5 evidence above. |
| 11. Retention / deletion enforced | PASS* | 30-day job + artifact retention (code defaults); deletion on request is a manual operator process (`docs/pilot/notice.md`). *No automated deletion drill has been run. |
| 12. Limitations honestly disclosed | PASS | `docs/pilot/notice.md` + README + this gate. Phase 4 disclosure item ticked in Phase 10. |
| 13. Cross-principal job/result access test | FAIL | TODO Phase 4 item still open: no dedicated test that principal A cannot read principal B's job/artifacts (tenant-isolation test covers JWT principals at the API layer only). |
| 14. Escape / traversal / symlink / host-secret / Docker-socket tests | FAIL | 5 tests `#[ignore]`d, pending the pivot_root minimal rootfs (Phase 2). The supervisor warns and continues when it cannot mount a fresh procfs or remount `/` read-only in this VM — degraded, not fail-closed, for those two mounts. |
| 15. Filesystem policy complete (pivot_root minimal rootfs) | FAIL | Not implemented. Host paths outside the private mounts remain visible read-only through `/` until pivot_root lands (`docs/linux-isolation.md`). |
| 16. Cgroup kernel enforcement evidence | FAIL | Unit-level only. No kernel-enforced cgroup evidence from a disposable VM/CI run; swap/pids exhaustion evidence missing. |
| 17. WASM/JS out-of-process supervisor | FAIL | WASM and JavaScript still run in-process; restricted mode rejects them. No supervisor helper with IPC for those runtimes. |
| 18. V8 concurrent-isolate segfault | FAIL | Pre-existing `deno_core` fault; 1 test `#[ignore]`d. Concurrent JS execution can segfault the process. |
| 19. Dependency audit: wasmtime major upgrade | FAIL | wasmtime 28 → 34+/38+ still pending; 72 audit findings remain (Phase 4). serde_json/url RustSec issues were fixed (Phase: cargo update). No Docker image build + scan in this VM. |
| 20. Fuzzing (request parser + runtime adapters) | FAIL | Only curated malformed-input tests exist; no cargo-fuzz / nightly fuzzer. |
| 21. Compile/startup/shutdown timeout tests | FAIL | TODO Phase 4 item open; only execution timeout is covered (CPU-exhaustion test). |
| 22. Security smoke scripts run in a disposable Linux VM/CI with versioned evidence | FAIL | TODO Phase 4 item open; evidence so far is this VM only. |
| 23. Independent security review | FAIL | Not done. No reviewer, no date. |
| 24. Release artifacts pinned / signed / scanned | N/A | No release has been cut from this tree; pinning/signing/scanning belongs to the release process, not the pilot. Must be done before any public release. |
| 25. Staging-host verification (restricted mode + TLS + backup drill on the real host) | FAIL | The pilot gate passes in this VM, but the staging host is a different kernel/container setup. G7 must be re-run on the staging host before users are invited. |

## What blocks external beta (in order)

1. **Pivot_root minimal rootfs + the 5 ignored escape tests** (items
   14–15). Until host paths are unreachable, the filesystem policy is
   "read-only visibility", not isolation.
2. **Independent security review** (item 23) — no external beta
   without a second pair of eyes on the boundary.
3. **Cgroup kernel enforcement evidence** (item 16) — needs a
   disposable VM/CI run with versioned evidence.
4. **wasmtime major upgrade + image scan** (item 19).
5. **WASM/JS out-of-process supervisor** (item 17) — or the beta
   stays Python-only by explicit, enforced policy.
6. **V8 segfault** (item 18) — or JS stays disabled in the beta.
7. Items 13, 20, 21, 22, 25 — test-coverage and staging gaps that
   must close before the beta, in that order.

## What does NOT block the trusted pilot

Items 1–12 pass (with the noted caveats). The pilot's risk is bounded
by: ≤ 10 known users, private host, restricted mode (Python only),
default-deny network, no public signup, manual approval for real
datasets, and deletion on request. The pilot must still re-run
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
