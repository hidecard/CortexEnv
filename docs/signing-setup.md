# Cosign signing setup — exact steps for Smith (Phase 32)

Checklist item 5 (TODO 270). Detail for `docs/release-pack.md`
§ Signing. **Nothing is signed today. No key exists in this repo,
and none was generated for this doc.** Smith generates the key
offline; the private key never enters the repo or chat.

## 1. Generate the key pair (offline machine)

```bash
# Install cosign: https://docs.sigstore.dev/cosign/system_config/installation/
cosign generate-key-pair
# Produces cosign.key (PRIVATE — back up offline, never commit/share)
# and cosign.pub (public — this one gets committed).
```

Use a strong password when prompted; store it with the private key
backup (password manager / offline media), not in the repo.

## 2. Commit the public key only

- Add `cosign.pub` at repo root via GitHub web UI.
- Record its fingerprint in `docs/release-signing.md`.
- Double-check before committing: `cosign.pub` starts with
  `-----BEGIN PUBLIC KEY-----`. If a file says `PRIVATE KEY`,
  stop — it must never be committed.

## 3. GitHub Actions secrets

Repo → Settings → Secrets and variables → Actions → New secret:

- `COSIGN_PRIVATE_KEY` = full contents of `cosign.key`
- `COSIGN_PASSWORD` = the key password

## 4. Release workflow snippet

Add the release-job snippet from `docs/release-signing.md` to
`.github/workflows/release.yml` via the GitHub web UI (workflow
files are web-UI only in this project). It runs
`scripts/release-checksums.sh` then `scripts/release-sign.sh`,
which signs `SHA256SUMS` once the secrets exist; without them it
prints "signing skipped" and exits 0 (current behavior).

## 5. Prove it (evidence for TODO 270)

```bash
cosign verify-blob --key cosign.pub \
  --signature SHA256SUMS.sig SHA256SUMS
```

Record the signed manifest + verify output; tick TODO 270 only
then. Losing the private key means re-keying and re-signing —
the offline backup in step 1 is the whole safety net.
