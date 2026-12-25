# CortexEnv packages (Phase 28, TODO 408)

Packaging for the six release binaries (`cortexenv`,
`cortexenv-server`, `cortexenv-supervisor`, `cortexenv-js-helper`,
`cortexenv-wasm-helper`, `cortexenv-mcp`). Build first:

```bash
cargo build --release
```

## Linux

```bash
# Debian package (dpkg-deb directly, no cargo-deb needed)
packaging/linux/build-deb.sh
sudo apt install ./target/packages/cortexenv_*.deb

# Portable tarball with install.sh
packaging/linux/build-tarball.sh
tar -xzf target/packages/cortexenv-*-linux-x86_64.tar.gz
./cortexenv-*/install.sh /usr/local
```

## macOS

```bash
# Tarball (build on macOS for a macOS binary)
packaging/linux/build-tarball.sh --os macos --arch arm64
```

`macos/homebrew/cortexenv.rb` is a Homebrew formula **template**:
fill in the release URL and SHA-256, then copy it into a tap as
`Formula/cortexenv.rb`.

## Windows

```powershell
cargo build --release
packaging\windows\build-zip.ps1
# Optional installer (requires NSIS):
makensis /DVERSION=0.1.0 packaging\windows\cortexenv.nsi
```

## Verification status (honest)

- `.deb` and Linux tarball: built and inspected in the dev VM from
  real binaries (`dpkg-deb --info/--contents`, tar listing,
  `install.sh` smoke run).
- Windows zip script, NSIS installer, Homebrew formula: **templates,
  not run** — no PowerShell/NSIS/Homebrew in the dev VM. First real
  run happens on those platforms / in CI.
- Packages are unsigned; release signing still needs an
  operator-held key (see `docs/release-signing.md`).

Structural checks: `python3 scripts/validate-packaging.py`.
