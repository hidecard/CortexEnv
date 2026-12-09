#!/usr/bin/env bash
# Release artifact checksums (Phase 16, TODO 270 — pin/sign/scan, "sign" part
# is wired separately in scripts/release-sign.sh).
#
# Builds the six release binaries, stages them together with the SBOM and
# the dependency-audit report into a release bundle directory, and writes a
# SHA-256 manifest (SHA256SUMS) covering every file in the bundle. A verify
# mode re-checks the manifest against the files on disk.
#
#   ./scripts/release-checksums.sh build [OUTDIR]     # default OUTDIR: dist/release
#   ./scripts/release-checksums.sh checksum [DIR]     # (re)write SHA256SUMS for DIR
#   ./scripts/release-checksums.sh verify [DIR]       # sha256sum --check SHA256SUMS
#
# The bundle is:
#   cortexenv cortexenv-server cortexenv-mcp cortexenv-supervisor
#   cortexenv-js-helper cortexenv-wasm-helper
#   sbom.json dependency-audit.json SHA256SUMS
#
# SBOM freshness: the SBOM is generated from Cargo.lock by the RustSec
# advisory-DB audit script (outside this repo — see docs/release-signing.md).
# build/checksum refuse to bundle a stale SBOM: the package count in
# docs/sbom.json must match the package count in Cargo.lock. Regenerate the
# SBOM first (docs/release-signing.md) and commit it before tagging a
# release; do not ship a manifest over a stale SBOM.
#
# Nothing here signs anything and nothing here pushes to GitHub. Signing is
# scripts/release-sign.sh, which skips gracefully when no key is configured.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

# Release binaries, in the order they appear in the manifest.
BINARIES=(
    cortexenv
    cortexenv-server
    cortexenv-mcp
    cortexenv-supervisor
    cortexenv-js-helper
    cortexenv-wasm-helper
)
# SBOM + audit report, staged into the bundle under these names.
SBOM_SRC="docs/sbom.json"
AUDIT_SRC="docs/dependency-audit.json"
MANIFEST="SHA256SUMS"

usage() {
    echo "usage: $0 {build [OUTDIR]|checksum [DIR]|verify [DIR]}" >&2
    echo "  build    cargo build --release the six binaries, stage bundle, write SHA256SUMS" >&2
    echo "  checksum (re)write SHA256SUMS for an existing bundle directory" >&2
    echo "  verify   sha256sum --check SHA256SUMS in a bundle directory" >&2
    exit 2
}

# Count [[package]] entries in Cargo.lock.
lock_package_count() {
    grep -c '^\[\[package\]\]' Cargo.lock
}

# Count packages listed in docs/sbom.json (SPDX "packages" array).
sbom_package_count() {
    python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))["packages"]))' "$SBOM_SRC"
}

check_sbom_fresh() {
    if [ ! -f "$SBOM_SRC" ]; then
        echo "ERROR: $SBOM_SRC is missing — regenerate it before building a release bundle." >&2
        echo "  See docs/release-signing.md (audit.py --sbom docs/sbom.json --report docs/dependency-audit.json)." >&2
        exit 1
    fi
    if [ ! -f "$AUDIT_SRC" ]; then
        echo "ERROR: $AUDIT_SRC is missing — regenerate it together with the SBOM." >&2
        echo "  See docs/release-signing.md." >&2
        exit 1
    fi
    local lock_n sbom_n
    lock_n="$(lock_package_count)"
    sbom_n="$(sbom_package_count)"
    if [ "$lock_n" != "$sbom_n" ]; then
        echo "ERROR: stale SBOM: Cargo.lock lists $lock_n packages but $SBOM_SRC lists $sbom_n." >&2
        echo "  Regenerate the SBOM + audit report from the current Cargo.lock and commit them," >&2
        echo "  then re-run this script. See docs/release-signing.md." >&2
        exit 1
    fi
    echo "SBOM fresh: $sbom_n packages match Cargo.lock ($lock_n)."
}

# Write SHA256SUMS in $1 (bundle dir) over the binaries + SBOM + audit report.
write_manifest() {
    local dir="$1"
    local missing=0
    for bin in "${BINARIES[@]}"; do
        if [ ! -f "$dir/$bin" ]; then
            echo "ERROR: bundle is missing binary $dir/$bin" >&2
            missing=1
        fi
    done
    for f in sbom.json dependency-audit.json; do
        if [ ! -f "$dir/$f" ]; then
            echo "ERROR: bundle is missing $dir/$f" >&2
            missing=1
        fi
    done
    [ "$missing" -eq 0 ] || exit 1
    (cd "$dir" && sha256sum "${BINARIES[@]}" sbom.json dependency-audit.json | LC_ALL=C sort -k2 > "$MANIFEST")
    echo "wrote $dir/$MANIFEST ($(wc -l < "$dir/$MANIFEST") entries):"
    cat "$dir/$MANIFEST"
}

cmd_build() {
    local out="${1:-dist/release}"
    check_sbom_fresh
    echo "building release binaries (cargo build --release --bins)..."
    cargo build --release \
        -p sandbox-cli --bin cortexenv \
        -p sandbox-api --bin cortexenv-server \
        -p sandbox-mcp --bin cortexenv-mcp \
        -p sandbox-supervisor --bin cortexenv-supervisor \
        -p sandbox-js-helper --bin cortexenv-js-helper \
        -p sandbox-wasm-helper --bin cortexenv-wasm-helper
    mkdir -p "$out"
    for bin in "${BINARIES[@]}"; do
        cp "target/release/$bin" "$out/$bin"
    done
    cp "$SBOM_SRC" "$out/sbom.json"
    cp "$AUDIT_SRC" "$out/dependency-audit.json"
    write_manifest "$out"
    echo "release bundle staged in $out"
}

cmd_checksum() {
    local dir="${1:-dist/release}"
    [ -d "$dir" ] || { echo "ERROR: no such directory: $dir" >&2; exit 1; }
    check_sbom_fresh
    write_manifest "$dir"
}

cmd_verify() {
    local dir="${1:-dist/release}"
    [ -f "$dir/$MANIFEST" ] || { echo "ERROR: no manifest: $dir/$MANIFEST" >&2; exit 1; }
    (cd "$dir" && sha256sum --check "$MANIFEST")
}

case "${1:-}" in
    build)    shift; cmd_build "$@" ;;
    checksum) shift; cmd_checksum "$@" ;;
    verify)   shift; cmd_verify "$@" ;;
    *)        usage ;;
esac
