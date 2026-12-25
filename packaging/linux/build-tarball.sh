#!/usr/bin/env bash
# Build a portable tarball (.tar.gz) for CortexEnv on Linux or macOS
# (Phase 28, TODO 408). The tarball contains bin/, an install.sh that
# copies the binaries into a prefix, README.md, and LICENSE.
#
# Usage:
#   packaging/linux/build-tarball.sh [--bin-dir DIR] [--version X.Y.Z]
#                                    [--os linux|macos] [--arch x86_64|arm64]
#                                    [--out DIR]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIN_DIR="$ROOT/target/release"
VERSION=""
OS="linux"
ARCH="x86_64"
OUT="$ROOT/target/packages"
BINARIES=(cortexenv cortexenv-server cortexenv-supervisor
          cortexenv-js-helper cortexenv-wasm-helper cortexenv-mcp)

while [ $# -gt 0 ]; do
  case "$1" in
    --bin-dir) BIN_DIR="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --os) OS="$2"; shift 2 ;;
    --arch) ARCH="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

case "$OS" in
  linux|macos) ;;
  *) echo "--os must be linux or macos" >&2; exit 2 ;;
esac
if [ -z "$VERSION" ]; then
  VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
fi
for bin in "${BINARIES[@]}"; do
  if [ ! -x "$BIN_DIR/$bin" ]; then
    echo "missing binary: $BIN_DIR/$bin (build first: cargo build --release)" >&2
    exit 1
  fi
done

NAME="cortexenv-${VERSION}-${OS}-${ARCH}"
# Stage under $OUT: /tmp may be a small tmpfs, release binaries are not.
mkdir -p "$OUT"
STAGE="$(mktemp -d "$OUT/.stage-XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/$NAME/bin"
for bin in "${BINARIES[@]}"; do
  install -m 0755 "$BIN_DIR/$bin" "$STAGE/$NAME/bin/$bin"
done
install -m 0644 "$ROOT/README.md" "$STAGE/$NAME/README.md"
install -m 0644 "$ROOT/LICENSE" "$STAGE/$NAME/LICENSE"
cat > "$STAGE/$NAME/install.sh" <<'EOF'
#!/usr/bin/env bash
# Install CortexEnv binaries into a prefix (default /usr/local).
set -euo pipefail
PREFIX="${1:-/usr/local}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
mkdir -p "$PREFIX/bin"
for bin in "$HERE"/bin/*; do
  install -m 0755 "$bin" "$PREFIX/bin/$(basename "$bin")"
done
echo "installed CortexEnv to $PREFIX/bin"
EOF
chmod 0755 "$STAGE/$NAME/install.sh"

mkdir -p "$OUT"
TARBALL="$OUT/${NAME}.tar.gz"
tar -czf "$TARBALL" -C "$STAGE" "$NAME"
echo "$TARBALL"
