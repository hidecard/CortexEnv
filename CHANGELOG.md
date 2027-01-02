# Changelog

All notable changes to CortexEnv. Versions follow the workspace
`Cargo.toml` version. **No release has been published yet** — the
current version in tree is `0.1.0`; `0.2.0` below is a draft for the
first tagged release (see `docs/release-pack.md`). External beta is
NOT passed; see `docs/beta-gate-checklist.md`.

## Unreleased — draft 0.2.0 (Phases 24–33, 2026-12-17 → 2027-01-02)

### Added
- TypeScript runtime: `deno_ast` transpile (type-stripping only, no
  type checking) inside the supervised JS helper (Phase 24).
- R and Julia runtimes via host interpreters, own seccomp profiles
  (Phase 25). Host interpreter not bundled.
- C/C++/Go/Rust build profiles; compile and run in separate
  environments — the run child never sees source or compiler
  (Phases 25–26). Toolchains not bundled.
- n8n / Airflow / Temporal integration examples (Phase 26, examples
  only, not run against live deployments).
- Opt-in guest-output secret redaction
  (`CORTEXENV_REDACT_GUEST_OUTPUT=true`; default off, byte-faithful)
  (Phase 27).
- Local engine lifecycle: `cortexenv local start|stop|status|restart`
  (Phase 27).
- Terraform single-node EC2 example and Flask/FastAPI/Express
  templates (Phase 27, examples only).
- Offline package/model cache: `cortexenv cache
  add|list|verify|prune|path|export` (Phase 28).
- OS packages: Linux `.deb` + tarball (built and inspected);
  Windows zip/NSIS and macOS Homebrew templates (Phase 28, unsigned).
- Local/remote session sync: `cortexenv sync push|pull` with
  owner-forced import (Phase 28).
- Multi-node worker pool with atomic claim protocol and
  exactly-once execution; queue-depth autoscaling
  (`cortexenv worker` / `worker-pool`) and Kubernetes HPA
  (Phase 29).
- Multi-region stamps and strict data-residency sync enforcement
  (Phase 29).
- GPU/ML execution profiles `ml_cpu` / `ml_gpu` (GPU fail-closed
  when no device; real GPU execution unverified) (Phase 29).
- Five vertical lab packs under `labs/` (Phase 29).
- Optional Redis distributed queue (`CORTEXENV_REDIS_URL`, std-only
  RESP client; real-Redis execution unverified) (Phase 30).
- Tauri desktop shell under `desktop/` (native build unverified,
  unsigned) (Phase 30).

### Added (beta-gate preparation, Phases 31–32 — preparation, not evidence)
- Beta-gate owner checklist, evidence index, draft v0.2.0 release
  pack (Phase 31); staging runbook + bring-up script, monitoring
  drill, signing setup, OIDC design, pilot invite pack, reviewer
  outreach (Phase 32). External beta is still NOT passed.

### Fixed
- Dependency audit refresh (Phase 33, RustSec DB 2027-01-01):
  Wasmtime 51.0.1 → 51.0.2 (RUSTSEC-2026-0691/0692/0693), zbus
  5.19.0 → 5.19.3 and zvariant 5.15.1 → 5.15.3 (RUSTSEC-2026-0724/
  0740/0752/0741). Remaining findings: the same 7 unmaintained
  transitive crates, no patched versions. SBOM + audit report
  regenerated (`docs/sbom.json`, `docs/dependency-audit.json`).
- Stale docs (Phase 33): image-scan evidence no longer listed as an
  open blocker (landed 2026-12-11, CI run 75); quickstart security
  modes + rustc ≥ 1.97 requirement; README runtime count.
- `scripts/validate-k8s.sh` now fails clearly (exit 2) when `helm`
  is missing instead of a bare `command not found`.
- `scripts/pilot-gate.sh` checks rustc ≥ 1.97 up front with a clear
  message. Descendant-kill timeout test rewritten as a heartbeat
  test (fixed-sleep race flaked under parallel load, Phase 33).
- Windows R/Julia test assertions tolerate trailing space in real
  interpreter output; runtime stays byte-faithful (Phase 25 fix).
- Supervisor descendant-kill timing flake: poll-to-deadline instead
  of a fixed 500 ms budget (Phase 26).

### Evidence
- CI fully green incl. Docker + Trivy (0 vulnerabilities) at
  `f6910ff`, run 156. First Trivy evidence: run 75 (2026-12-11).
- Cargo 379 passed / 0 failed / 1 ignored; pilot gate 7/7.
- TODO 276 done / 11 open — remaining items are external/owner-gated.

## 0.1.0 — in tree, never tagged or published (Phases 2–23)

- Real Linux child supervisor: user/mount/PID/network/UTS/IPC
  namespaces, pivot_root minimal rootfs (fail-closed in restricted
  mode), runtime seccomp allowlists, rlimits, capability drop.
- Python, JavaScript (out-of-process V8 helper), WASM (out-of-process
  Wasmtime helper), Shell runtimes, all supervised in restricted mode.
- Durable file-backed async jobs, artifacts, idempotency, quotas,
  projects, roles, HS256 JWT + API-key auth, hash-chained audit log.
- Web frontend, Python/TypeScript SDKs, MCP server, VS Code
  extension skeleton, Jupyter kernel, agent guardrails, OTLP export.
- Kubernetes/Helm manifests, GitLab CI file (no runner evidence),
  Parquet dataset analysis, WebSocket token auth.
- Release checksum/SBOM scaffolding (`scripts/release-checksums.sh`,
  `scripts/release-sign.sh`); signing still needs an operator key.
