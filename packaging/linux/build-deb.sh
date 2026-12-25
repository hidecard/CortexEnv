#!/usr/bin/env bash
# Build a Debian package (.deb) for CortexEnv with dpkg-deb directly
# (Phase 28, TODO 408). No cargo-deb required.
#
# Usage:
#   packaging/linux/build-deb.sh [--bin-dir DIR] [--version X.Y.Z]
#                                [--arch amd64] [--out DIR]
#
# Defaults: --bin-dir target/release, --version from Cargo.toml,
# --arch from dpkg, --out target/packages.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIN_DIR="$ROOT/target/release"
VERSION=""
ARCH=""
OUT="$ROOT/target/packages"
BINARIES=(cortexenv cortexenv-server cortexenv-supervisor
          cortexenv-js-helper cortexenv-wasm-helper cortexenv-mcp)

while [ $# -gt 0 ]; do
  case "$1" in
    --bin-dir) BIN_DIR="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --arch) ARCH="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [ -z "$VERSION" ]; then
  VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
fi
if [ -z "$ARCH" ]; then
  ARCH="$(dpkg --print-architecture)"
fi

for bin in "${BINARIES[@]}"; do
  if [ ! -x "$BIN_DIR/$bin" ]; then
    echo "missing binary: $BIN_DIR/$bin (build first: cargo build --release)" >&2
    exit 1
  fi
done

# Stage under $OUT: /tmp may be a small tmpfs, release binaries are not.
mkdir -p "$OUT"
STAGE="$(mktemp -d "$OUT/.stage-XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/DEBIAN" "$STAGE/usr/bin" "$STAGE/usr/share/doc/cortexenv"
# Workspace dirs may carry setgid/restrictive modes; package dirs
# must be plain 0755.
find "$STAGE" -type d -exec chmod 0755 {} +
for bin in "${BINARIES[@]}"; do
  install -m 0755 "$BIN_DIR/$bin" "$STAGE/usr/bin/$bin"
done
install -m 0644 "$ROOT/README.md" "$STAGE/usr/share/doc/cortexenv/README.md"
install -m 0644 "$ROOT/LICENSE" "$STAGE/usr/share/doc/cortexenv/copyright"

cat > "$STAGE/DEBIAN/control" <<EOF
Package: cortexenv
Version: $VERSION
Section: utils
Priority: optional
Architecture: $ARCH
Maintainer: CortexEnv maintainers
Homepage: https://github.com/hidecard/CortexEnv
Description: CortexEnv sandbox engine for AI-generated code execution
 Rust sandbox (Wasmtime + Axum) with supervised Python, JavaScript,
 TypeScript, WASM, Shell, R, Julia, and C/C++/Go/Rust build profiles.
 Includes the cortexenv CLI, cortexenv-server, and helper binaries.
EOF

mkdir -p "$OUT"
DEB="$OUT/cortexenv_${VERSION}_${ARCH}.deb"
dpkg-deb --build --root-owner-group "$STAGE" "$DEB" >/dev/null
echo "$DEB"
