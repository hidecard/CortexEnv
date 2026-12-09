#!/usr/bin/env bash
# Release signing (Phase 16, TODO 270 — pin/sign/scan).
#
# Signs the SHA-256 manifest (SHA256SUMS) of a release bundle produced by
# scripts/release-checksums.sh. The signing key is operator-held: this
# script NEVER generates, invents, or embeds a key, and it NEVER claims a
# release is signed when it is not.
#
#   ./scripts/release-sign.sh [DIR]        # default DIR: dist/release
#
# Key configuration (checked in this order; first match wins):
#   1. cosign — COSIGN_PRIVATE_KEY set (key contents, as cosign expects it)
#      and the `cosign` binary installed. Signs SHA256SUMS with
#      `cosign sign-blob`, producing SHA256SUMS.sig (+ SHA256SUMS.pem).
#      COSIGN_PASSWORD supplies the key password when the key is encrypted.
#      If COSIGN_PUBLIC_KEY is also set, the signature is verified right
#      after signing with `cosign verify-blob`.
#   2. GPG — GPG_KEY_ID set and `gpg` installed. Produces a detached
#      armored signature SHA256SUMS.asc
#      (`gpg --detach-sign --armor --local-user "$GPG_KEY_ID"`).
#   3. Neither configured -> prints "signing skipped: no key configured"
#      and exits 0. This is the normal state until an operator provides a
#      key; CI runs this step unconditionally and relies on the skip.
#
# In CI the key arrives as a GitHub Actions secret (see
# docs/release-signing.md); it is never committed and never printed here.
# The key material itself is passed to cosign/gpg only through their own
# environment/argument handling — this script never echoes it.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

DIR="${1:-dist/release}"
MANIFEST="SHA256SUMS"

if [ ! -f "$DIR/$MANIFEST" ]; then
    echo "ERROR: no manifest: $DIR/$MANIFEST — run scripts/release-checksums.sh first." >&2
    exit 1
fi

sign_with_cosign() {
    echo "signing $DIR/$MANIFEST with cosign..."
    (cd "$DIR" && cosign sign-blob --yes \
        --key env://COSIGN_PRIVATE_KEY \
        --output-signature "$MANIFEST.sig" \
        --output-certificate "$MANIFEST.pem" \
        "$MANIFEST")
    echo "signed: $DIR/$MANIFEST.sig (+ $DIR/$MANIFEST.pem)"
    if [ -n "${COSIGN_PUBLIC_KEY:-}" ] && [ -f "$COSIGN_PUBLIC_KEY" ]; then
        echo "verifying signature with the provided public key..."
        (cd "$DIR" && cosign verify-blob \
            --key "$COSIGN_PUBLIC_KEY" \
            --signature "$MANIFEST.sig" \
            --certificate "$MANIFEST.pem" \
            "$MANIFEST")
        echo "signature verified."
    else
        echo "note: no usable COSIGN_PUBLIC_KEY set (or file not found), skipping post-sign verification."
    fi
}

sign_with_gpg() {
    echo "signing $DIR/$MANIFEST with GPG key $GPG_KEY_ID..."
    (cd "$DIR" && gpg --batch --yes --detach-sign --armor \
        --local-user "$GPG_KEY_ID" \
        --output "$MANIFEST.asc" "$MANIFEST")
    echo "signed: $DIR/$MANIFEST.asc"
    echo "verifying signature..."
    (cd "$DIR" && gpg --verify "$MANIFEST.asc" "$MANIFEST")
    echo "signature verified."
}

if [ -n "${COSIGN_PRIVATE_KEY:-}" ]; then
    if command -v cosign >/dev/null 2>&1; then
        sign_with_cosign
        exit 0
    fi
    echo "WARNING: COSIGN_PRIVATE_KEY is set but cosign is not installed; falling through to GPG check." >&2
fi

if [ -n "${GPG_KEY_ID:-}" ]; then
    if command -v gpg >/dev/null 2>&1; then
        sign_with_gpg
        exit 0
    fi
    echo "WARNING: GPG_KEY_ID is set but gpg is not installed." >&2
fi

echo "signing skipped: no key configured"
echo "  To sign a release, an operator must provide a key (cosign COSIGN_PRIVATE_KEY"
echo "  or GPG GPG_KEY_ID). See docs/release-signing.md. No signature was produced"
echo "  and this release bundle is UNSIGNED."
exit 0
