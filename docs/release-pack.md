# Release pack — draft v0.2.0 (Phase 31)

**Draft only. No tag, no GitHub Release, nothing published.**
Current version in tree (`Cargo.toml`): `0.1.0`, never tagged.
Proposed first release: **v0.2.0** (Phases 24–30 are a large feature
step over the 0.1.0 tree; owner may choose `v0.1.0` instead — the
draft below works either way, change the number before pasting).
External beta is NOT passed; a release does not change that. Owner
actions: `docs/beta-gate-checklist.md`.

## Release notes draft

CortexEnv is a fail-closed Rust sandbox engine for running
AI-generated / user-submitted code: Wasmtime + Axum API, real Linux
child supervisor (namespaces, pivot_root minimal rootfs, seccomp
allowlists), durable async jobs, roles + HS256 JWT/API-key auth,
hash-chained audit log, web frontend, Python/TypeScript SDKs, MCP
server.

Highlights since the 0.1.0 tree (Phases 24–30): eleven runtimes
(Python, JavaScript, TypeScript, WASM, Shell, R, Julia, C, C++, Go,
Rust) with separate build/run environments; multi-node worker pool
with exactly-once claims and queue-depth autoscaling; optional Redis
distributed queue; multi-region/data-residency enforcement; GPU/ML
execution profiles (fail-closed without a GPU); opt-in guest-output
secret redaction; offline package/model cache; OS packages; local
lifecycle CLI + session sync; Tauri desktop shell; five vertical lab
packs. Full list: `CHANGELOG.md`.

Honest limits: external beta NOT passed (independent security
review, cgroup kernel evidence, staging verification, OIDC, signing
key, pilot users outstanding — `docs/beta-gate-checklist.md`).
Real-Redis execution, Tauri native build, and real GPU execution are
unverified. Do not treat this as a hostile-code security boundary
yet.

Verification at draft time: cargo 379 passed / 0 failed / 1 ignored;
pilot gate 7/7; CI run 156 (`f6910ff`) Ubuntu + Windows + Docker +
Trivy (0 vulnerabilities) green. Phase 33 re-verification
(2027-01-02): full local sweep re-run; dependency audit refreshed
against the 2027-01-01 RustSec DB — Wasmtime bumped 51.0.1 → 51.0.2
and zbus/zvariant patch-bumped for new advisories, leaving the same
7 unmaintained transitive findings; SBOM/audit regenerated. See
`CHANGELOG.md`.

## GitHub Release body draft (paste-ready)

```markdown
## CortexEnv v0.2.0

Fail-closed Rust sandbox engine for AI-generated code execution —
Wasmtime + Axum, real Linux child supervisor (namespaces, pivot_root
minimal rootfs, seccomp), durable async jobs, roles + JWT/API-key
auth, hash-chained audit log, web UI, Python/TypeScript SDKs, MCP
server.

### Highlights
- 11 runtimes: Python, JavaScript, TypeScript, WASM, Shell, R, Julia,
  C, C++, Go, Rust — separate build/run environments
- Multi-node worker pool, exactly-once claims, queue-depth
  autoscaling, optional Redis queue
- Multi-region/data-residency enforcement, GPU/ML profiles
  (fail-closed without a GPU)
- Opt-in guest-output secret redaction, offline package/model cache,
  OS packages, local lifecycle CLI, session sync, Tauri desktop shell

### Verify your download
`SHA256SUMS` covers every asset. Check with:
`sha256sum --check SHA256SUMS`
SBOM: `sbom.json` (603 packages, matches Cargo.lock).
Dependency audit: `dependency-audit.json` (7 unmaintained-crate
notices, no patched-version vulnerabilities).

### Status — read before use
External beta is NOT passed. Independent security review, cgroup
kernel evidence, staging verification, OIDC federation, and pilot
users are still outstanding. Real-Redis, Tauri native build, and GPU
execution are unverified. Not yet a hostile-code security boundary.
See docs/beta-gate-checklist.md and docs/beta-evidence-index.md.
```

## Checksums / SBOM (Phase 31 run)

- SBOM regenerated 2026-12-27 from current `Cargo.lock`:
  `docs/sbom.json` lists **603 packages = Cargo.lock 603** (was stale
  at 527). `docs/dependency-audit.json`: 603 packages, 560 distinct
  crates, 241 advisories checked, **7 findings — all
  unmaintained-crate notices** (adler, bincode, chrono, paste,
  zbus_names, zvariant, zvariant_derive), none with a patched
  version available.
- Release bundle: `release-checksums.sh` SBOM-freshness check passes
  (603 = 603); `checksum` + `verify` modes run Phase 31 on a staged
  bundle (6 binaries + `sbom.json` + `dependency-audit.json`):
  SHA256SUMS written (8 entries), verify **8/8 OK**;
  `release-sign.sh` skip path verified (exit 0, bundle UNSIGNED).
  A full `--release` bundle build was started Phase 31 but not
  completed in that session (shared-CPU build time); it must be run
  to completion at tag time — the script path itself was proven on a
  real release build in Phase 16 (verify 8/8, tamper detected).

Regenerate before any real tag (SBOM must match the lockfile at tag
time; `release-checksums.sh build` refuses a stale SBOM):

```sh
python3 ~/workspace/cortexenv-check/.audit/audit.py \
  --lock Cargo.lock \
  --db ~/workspace/cortexenv-check/.audit/advisory-db \
  --sbom docs/sbom.json --report docs/dependency-audit.json
TMPDIR="$PWD/target/tmp-build" ./scripts/release-checksums.sh build dist/release
./scripts/release-checksums.sh verify dist/release
```

## Signing (when Smith provides a key — TODO 270)

Nothing is signed today; `scripts/release-sign.sh` prints
"signing skipped: no key configured" and exits 0. To sign:

1. Generate a cosign key pair **offline** (`cosign generate-key-pair`),
   back the private key up offline. Never commit it, never paste it
   into chat.
2. Commit only `cosign.pub` to the repo.
3. Add GitHub Actions secrets `COSIGN_PRIVATE_KEY` (and
   `COSIGN_PASSWORD` if encrypted) in repo Settings → Secrets.
4. Add the release-job snippet from `docs/release-signing.md` to
   `.github/workflows/release.yml` via the GitHub web UI (workflow
   files cannot go through the snapshot/API route).
5. Local check: `COSIGN_PRIVATE_KEY=... ./scripts/release-sign.sh
   dist/release` produces `SHA256SUMS.sig` (+ `.pem`) and verifies
   when `COSIGN_PUBLIC_KEY` is set. GPG alternative:
   `GPG_KEY_ID=<key> ./scripts/release-sign.sh dist/release`
   produces `SHA256SUMS.asc`.
6. Record the key fingerprint in `docs/release-signing.md`, tick
   TODO 270 with the signed-manifest evidence.

## Tagging (owner only, not done here)

Per README "Distributable binaries": pushing a `v*` tag triggers
`.github/workflows/release.yml` (Windows `.exe` + Debian package to a
GitHub Release). Before tagging: bump version in `Cargo.toml` files
to the chosen release version, regenerate SBOM, re-run pilot gate,
then tag. This pack deliberately creates no tag and no release.
