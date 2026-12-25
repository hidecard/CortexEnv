#!/usr/bin/env python3
"""Structural validation for packaging/ (Phase 28, TODO 408).

Checks that every packaging script/template exists, names all six
binaries, carries no hardcoded secrets, and that the shell scripts
parse (`bash -n`). This is a structural check only: the Windows and
macOS artifacts are templates until run on those platforms.
"""

import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
BINARIES = [
    "cortexenv",
    "cortexenv-server",
    "cortexenv-supervisor",
    "cortexenv-js-helper",
    "cortexenv-wasm-helper",
    "cortexenv-mcp",
]

checks = 0
failures = []


def check(condition, message):
    global checks
    checks += 1
    if not condition:
        failures.append(message)


def read(rel):
    path = ROOT / rel
    check(path.exists(), f"missing {rel}")
    return path.read_text() if path.exists() else ""


deb = read("packaging/linux/build-deb.sh")
tarball = read("packaging/linux/build-tarball.sh")
zip_ps1 = read("packaging/windows/build-zip.ps1")
nsi = read("packaging/windows/cortexenv.nsi")
formula = read("packaging/macos/homebrew/cortexenv.rb")
readme = read("packaging/README.md")

for name, text in [
    ("build-deb.sh", deb),
    ("build-tarball.sh", tarball),
    ("build-zip.ps1", zip_ps1),
    ("cortexenv.nsi", nsi),
]:
    for binary in BINARIES:
        check(binary in text, f"{name} does not mention {binary}")
    check("api_key" not in text.lower() or "CORTEXENV_API_KEY" in text,
          f"{name} may hardcode a secret")

check("dpkg-deb --build" in deb, "build-deb.sh must use dpkg-deb --build")
check("DEBIAN/control" in deb or "DEBIAN" in deb, "build-deb.sh writes control")
check("install.sh" in tarball, "build-tarball.sh ships install.sh")
check("Compress-Archive" in zip_ps1, "build-zip.ps1 uses Compress-Archive")
check("WriteUninstaller" in nsi, "cortexenv.nsi writes an uninstaller")
check("class Cortexenv < Formula" in formula, "formula class present")
check("sha256" in formula, "formula has sha256 placeholder")
check("not run" in readme, "packaging README states honest verification status")

for script in ["packaging/linux/build-deb.sh", "packaging/linux/build-tarball.sh"]:
    result = subprocess.run(
        ["bash", "-n", str(ROOT / script)], capture_output=True, text=True
    )
    check(result.returncode == 0, f"{script} fails bash -n: {result.stderr}")

if failures:
    for failure in failures:
        print(f"FAIL: {failure}")
    print(f"packaging validation: {checks - len(failures)}/{checks} checks OK")
    sys.exit(1)
print(f"packaging validation: {checks}/{checks} checks OK")
