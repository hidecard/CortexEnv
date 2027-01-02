# Beta evidence index (Phase 31)

One map for an external reviewer: each beta-gate claim, the evidence
that exists today, and the evidence still missing. **External beta is
NOT passed.** Detail lives in `docs/security-evidence-matrix.md`
(per-control) and `docs/pilot/release-gate.md` (the 25-item gate);
owner actions live in `docs/beta-gate-checklist.md`.

State at writing: main `f6910ff` (Phase 30), cargo 379 passed /
0 failed / 1 ignored, pilot gate 7/7, TODO 276 done / 11 open
(all 11 external/owner-gated). Phase 33 (2027-01-02) re-verified
locally and refreshed the dependency audit (Wasmtime 51.0.2;
7 unmaintained findings remain) — see `CHANGELOG.md`. That does not
change any missing-evidence row below.

## Claims with evidence

| Claim | Evidence | Where |
|---|---|---|
| Workspace tests pass (379/0/1) | Local `cargo test --workspace`, default parallelism; CI Ubuntu + Windows green | CI run 156 (`f6910ff`); README status |
| Docker image builds, health smoke passes, 0 known vulns | Docker job + Trivy scan 0 vulnerabilities | CI run 156; first Trivy evidence CI run 75 (`ccc7dfae`, 2026-12-11) |
| Restricted-mode execution behind real supervisor (namespaces, pivot_root rootfs, seccomp, capability drop) | Pilot gate G7 + supervised tests with `CORTEXENV_REQUIRE_SUPERVISOR=1` (no vacuous skips) | `scripts/pilot-gate.sh`; release-gate items 1, 14, 15, 17 |
| Adversarial suite (escape, network deny, exhaustion, fork-bomb, crash survival) | Gate G3 adversarial subset, non-ignored | release-gate items 4, 14; evidence matrix |
| Cross-principal tenant isolation | `tenant_isolation_between_jwt_principals` (404/403 matrix, artifact bytes) | release-gate item 13 |
| Durable jobs/artifacts/audit survive restart; backup/restore | Gate G4/G5; `cortexenv audit-verify` chain OK | release-gate items 5, 6, 10 |
| Dependency audit + SBOM match the lockfile | `docs/sbom.json` regenerated Phase 31: 603 packages = `Cargo.lock` 603; `docs/dependency-audit.json`: 7 findings, all unmaintained-crate notices, no patched-version vulnerabilities | `docs/release-signing.md` regeneration steps |
| Release bundle checksums | `scripts/release-checksums.sh build` + `verify` (6 binaries + SBOM + audit + SHA256SUMS); refuses stale SBOM | Phase 31 run recorded in `docs/release-pack.md` |
| Worker pool exactly-once, autoscaling, sync, cache, redaction | Live smokes in Phases 27–29 (6/6 exactly-once, pool 1→3, push/pull, cache verify, redaction on/off) | `docs/worker-pool.md`, `docs/offline-cache.md`, README |

## Claims WITHOUT sufficient evidence (the beta blockers)

| Claim | What exists | What's missing | Checklist item |
|---|---|---|---|
| Cgroup limits kernel-enforced | Attach code (`--cgroup-procs`), file-write unit tests | Kernel attach + memory/pids exhaustion on a VM with delegated cgroup root | 2 (TODO 99) |
| Security smoke scripts pass in disposable VM/CI | Pass in dev VM only | Versioned evidence from disposable VM/CI | 3 (TODO 184) |
| Staging deployment works (restricted + TLS + backup drill) | Compose/Caddy files parse; gate 7/7 in dev VM | Gate re-run + TLS on real staging host | 1 (TODO 374) |
| Monitoring/alerts/runbooks work live | Rules/dashboard parse-checked; runbooks written | Live Prometheus evaluation + drill | 4 (TODO 369) |
| Releases are signed | `scripts/release-sign.sh` wired (cosign/GPG), skip path verified | Operator key, `cosign.pub`, CI secret, signed manifest | 5 (TODO 270) |
| OIDC federation | HS256 JWT + API keys only | External IdP + implementation + login test | 6 (TODO 229) |
| Real users succeed | Provisioning + metrics tooling ready, tested on synthetic/example data | 5–10 trusted users, real feedback | 7–8 (TODO 343, 355) |
| Independent review | This index + evidence matrix + gate doc | External reviewer report + finding dispositions | 9 (TODO 186) |
| Redis queue works against real Redis | Std-only RESP client, fake-RESP tests (Phase 30) | Real `redis-server` run | Not a gate item; noted honestly |
| Tauri desktop app builds/runs | Scaffold + validate-desktop 31/31 (Phase 30) | Native build on a desktop OS (webkit2gtk) | Not a gate item; unsigned |
| GPU execution | `ml_gpu` fail-closed without GPU (live 400) | Real GPU run | Not a gate item |
| GitLab CI passes | `.gitlab-ci.yml` YAML-valid (Phase 18) | Real GitLab runner run | Not a gate item |

## How a reviewer should audit fast

1. Read `docs/pilot/release-gate.md` verdict table (25 items).
2. Spot-check PASS items against CI run 156 and `scripts/pilot-gate.sh`.
3. Treat every row in the second table above as unproven until the
   named evidence is captured and linked from the gate doc.
4. Known fidelity gaps are recorded in the gate doc notes (PID 1
   signal immunity, "completed" ≠ exit 0, supervised-test skip
   history) — check fixes there first.
