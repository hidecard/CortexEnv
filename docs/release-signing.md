# Release signing (TODO 270 — pin / sign / scan)

Status: **pin and scan are done; signing is wired but NOT active.** No
CortexEnv release is signed today, and nothing in this repo claims
otherwise. Signing needs an operator-held key, and no key exists yet.

| Piece | Status |
|---|---|
| Pin | Done (Phase 15): `Cargo.lock` committed, dependency versions pinned. |
| Scan | Done (Phase 15 + evidence Phase 24): RustSec advisory-DB audit script, SBOM (`docs/sbom.json`), audit report (`docs/dependency-audit.json`), Trivy step in CI — first scan evidence CI run 75 (commit ccc7dfae, 2026-12-11) is the first fully-green run: Ubuntu + Windows tests pass, Docker build + smoke test pass, and the Trivy image scan PASSes with 0 CRITICAL findings (target `cortexenv:ci`, debian 12.15). |
| Checksums | Done (Phase 16): `scripts/release-checksums.sh` builds the six release binaries, stages them with the SBOM + audit report, and writes a SHA-256 manifest (`SHA256SUMS`) with a verify mode. |
| Sign | **Wired, awaiting a key:** `scripts/release-sign.sh` signs `SHA256SUMS` with cosign (or GPG) when a key is configured and prints `signing skipped: no key configured` and exits 0 when it is not. No key is configured anywhere, so every run today takes the skip path. |

## What is signed, and what is not

- **Signed (once a key exists):** the `SHA256SUMS` manifest of the Linux
  release bundle. The manifest covers the six release binaries
  (`cortexenv`, `cortexenv-server`, `cortexenv-mcp`,
  `cortexenv-supervisor`, `cortexenv-js-helper`,
  `cortexenv-wasm-helper`) plus `sbom.json` and
  `dependency-audit.json`. Signing the manifest transitively covers every
  file listed in it — verify the manifest first, then the signature.
- **NOT signed:** the Windows executable (`cortexenv-windows-x86_64.exe`)
  and the Debian package (`*.deb`) built by the `windows` / `debian` jobs
  in `.github/workflows/release.yml` — they are published as-is and are
  not listed in `SHA256SUMS`. Extending the manifest to cover them is
  open follow-up work (the `release` job would need to hash them into
  `SHA256SUMS` before signing).
- **NOT signed:** the Docker image published to `ghcr.io` by the `docker`
  job. (Cosign image signing would be a separate step.)
- **No release is signed until an operator provides a key.** The
  checksum manifest alone proves integrity against accidental corruption,
  not authenticity — anyone can recompute a SHA-256. Treat an unsigned
  `SHA256SUMS` as "matches the published files", never as "came from the
  project".

## How to run the checksum + sign steps (locally)

```sh
# 1. Regenerate the SBOM + audit report from the current Cargo.lock first
#    if they are stale. The generator is the RustSec advisory-DB audit
#    script (cargo-audit cannot be installed in this VM — see TODO 180);
#    it lives outside this repo at ~/workspace/cortexenv-check/.audit/:
python3 ~/workspace/cortexenv-check/.audit/audit.py \
  --lock Cargo.lock \
  --db ~/workspace/cortexenv-check/.audit/advisory-db \
  --sbom docs/sbom.json --report docs/dependency-audit.json

# 2. Build the release bundle + SHA-256 manifest (refuses a stale SBOM):
./scripts/release-checksums.sh build dist/release

# 3. Verify a bundle later (also works on a downloaded bundle):
./scripts/release-checksums.sh verify dist/release
./scripts/release-checksums.sh checksum dist/release   # rewrite SHA256SUMS

# 4. Sign the manifest (skips gracefully with no key — see below):
./scripts/release-sign.sh dist/release
```

`dist/` is git-ignored; the bundle is a local build artifact, not
committed. `release-checksums.sh build` fails if `docs/sbom.json` does
not list exactly as many packages as `Cargo.lock` — regenerate and commit
the SBOM before tagging a release.

Local-build note: the release build compiles `aws-lc-sys` (large C
sources) and `deno_core`/V8, whose compiler temp files can exhaust a
small `/tmp` (the 512 MB tmpfs in this VM filled up on the first attempt).
If the build fails with "No space left on device" while writing to
`/tmp/cc*.s`, re-run with `TMPDIR` pointed at the home disk, e.g.
`TMPDIR="$PWD/target/tmp-build" ./scripts/release-checksums.sh build`.

## Operator setup: providing the signing key

Cosign is the primary method. One-time setup by the release operator:

```sh
# 1. Generate a key pair (do this on a trusted machine, not in CI).
cosign generate-key-pair
#    -> cosign.key (PRIVATE — never commit, never share) + cosign.pub

# 2. Commit the PUBLIC key so anyone can verify signatures:
git add cosign.pub && git commit -m "Add cosign public key for release signing"

# 3. Store the PRIVATE key as a GitHub Actions secret:
#    Repository -> Settings -> Secrets and variables -> Actions -> New secret
#    Name:  COSIGN_PRIVATE_KEY
#    Value: the full contents of cosign.key
#    (If the key is password-protected, add a second secret COSIGN_PASSWORD
#    with the password.)
```

GPG alternative: import the operator's release key and set
`GPG_KEY_ID` to its key id; `release-sign.sh` then produces a detached
armored signature `SHA256SUMS.asc` and verifies it with `gpg --verify`.
Cosign is preferred because the public key can live in the repo and CI
needs no keyring import.

Key rules:

- The private key is **never** committed, **never** printed by the
  scripts, and **never** typed into chat. It travels only as a GitHub
  Actions secret (or a local file the operator controls).
- If the key is lost or compromised, generate a new pair, replace
  `cosign.pub`, rotate the secret, and note the rotation date here.
  Old signatures verify against the old public key only.
- No key material is invented by any script in this repo.

## CI wiring (to be added via the GitHub web UI)

The signing step is **not** in any workflow file yet. Snapshot pushes
cannot create or modify files under `.github/workflows/` (the GitHub API
rejects workflow files from that path), so the snippet below must be
added through the GitHub web UI to the `release` job in
`.github/workflows/release.yml` (after the artifact-download steps, before
"Publish release"). The `files: release-assets/*` glob in the publish
step then picks up `SHA256SUMS` (and `SHA256SUMS.sig` /
`SHA256SUMS.pem` when a signature was produced) as release assets
automatically.

```yaml
      - name: Check out repository
        uses: actions/checkout@v4

      - name: Install Rust stable
        uses: dtolnay/rust-toolchain@stable

      - name: Install cosign
        uses: sigstore/cosign-installer@v3

      - name: Build Linux release bundle + checksums
        run: ./scripts/release-checksums.sh build release-assets

      # Signs release-assets/SHA256SUMS when the COSIGN_PRIVATE_KEY secret
      # is configured; prints "signing skipped: no key configured" and
      # exits 0 otherwise, so releases keep publishing unsigned until an
      # operator provides a key. COSIGN_PUBLIC_KEY is the committed
      # cosign.pub (path), used for the post-sign verification step.
      - name: Sign checksum manifest (skips gracefully without a key)
        env:
          COSIGN_PRIVATE_KEY: ${{ secrets.COSIGN_PRIVATE_KEY }}
          COSIGN_PASSWORD: ${{ secrets.COSIGN_PASSWORD }}
          COSIGN_PUBLIC_KEY: cosign.pub
        run: ./scripts/release-sign.sh release-assets
```

Notes on the snippet:

- It runs unconditionally — no `if: secrets...` guard — because the
  skip-gracefully behavior lives in `release-sign.sh` itself. An empty
  secret is treated the same as an absent one.
- `cosign-installer` runs even without a key so the step is identical in
  the signed and unsigned cases; the installer adds no key material.
- The `release` job already needs `contents: write` for the publish
  step; signing needs no extra permission.
- Until the snippet is added via the web UI, tagged releases publish
  exactly as before: Windows exe + Debian package, no manifest, no
  signature.

## Verifying a signed release (for users)

```sh
# 1. Check the files against the manifest:
sha256sum --check SHA256SUMS

# 2. Check the signature against the project's public key (cosign.pub
#    from the repo, or the release assets):
cosign verify-blob --key cosign.pub \
  --signature SHA256SUMS.sig --certificate SHA256SUMS.pem SHA256SUMS

# GPG-signed releases instead carry SHA256SUMS.asc:
gpg --verify SHA256SUMS.asc SHA256SUMS
```

If step 1 fails, the files do not match the manifest — do not use them.
If step 2 fails (or no signature file is attached to the release), the
bundle is unsigned: the files may still match the manifest, but nothing
proves they came from the project.
