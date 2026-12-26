#!/usr/bin/env python3
"""Validate the Tauri desktop scaffold (Phase 30, TODO 405).

Checks what can be checked without platform webview libraries:
JSON/TOML validity, required tauri.conf.json fields, referenced
paths (frontendDist, icons, capabilities), CSP connect sources for
the local API, package.json scripts, and the root workspace
exclude. The native build itself is unverified (see
desktop/README.md).
"""

import json
import pathlib
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
DESKTOP = ROOT / "desktop"
SRC_TAURI = DESKTOP / "src-tauri"

checks = 0
failures = []


def check(name, ok):
    global checks
    checks += 1
    if not ok:
        failures.append(name)


def load_json(path):
    try:
        return json.loads(path.read_text())
    except Exception as error:  # noqa: BLE001 - report and continue
        check(f"{path.relative_to(ROOT)} is valid JSON ({error})", False)
        return {}


conf = load_json(SRC_TAURI / "tauri.conf.json")
check("tauri.conf.json productName", conf.get("productName") == "CortexEnv")
check("tauri.conf.json identifier", bool(conf.get("identifier")))
check("tauri.conf.json version", bool(conf.get("version")))
build = conf.get("build", {})
frontend_dist = (SRC_TAURI / build.get("frontendDist", "")).resolve()
check("frontendDist resolves to web/dist", frontend_dist == (ROOT / "web" / "dist").resolve())
check("devUrl is the Vite dev server", build.get("devUrl") == "http://127.0.0.1:5173")
check("beforeBuildCommand builds web", "web" in build.get("beforeBuildCommand", ""))
windows = conf.get("app", {}).get("windows", [])
check("one main window configured", len(windows) == 1 and windows[0].get("title") == "CortexEnv")
csp = conf.get("app", {}).get("security", {}).get("csp", "")
check("CSP allows local API http", "http://127.0.0.1:*" in csp)
check("CSP allows local API ws", "ws://127.0.0.1:*" in csp)
check("CSP default-src self", "default-src 'self'" in csp)
for icon in conf.get("bundle", {}).get("icon", []):
    check(f"icon exists: {icon}", (SRC_TAURI / icon).is_file())

capability = load_json(SRC_TAURI / "capabilities" / "default.json")
check("capability identifier default", capability.get("identifier") == "default")
check("capability windows main", capability.get("windows") == ["main"])
check("capability core:default only", capability.get("permissions") == ["core:default"])

package = load_json(DESKTOP / "package.json")
check("package.json tauri cli devDep", "@tauri-apps/cli" in package.get("devDependencies", {}))
check("package.json build script", package.get("scripts", {}).get("build") == "tauri build")

try:
    cargo = tomllib.loads((SRC_TAURI / "Cargo.toml").read_text())
    check("src-tauri Cargo.toml parses", True)
except Exception as error:  # noqa: BLE001
    cargo = {}
    check(f"src-tauri Cargo.toml parses ({error})", False)
check("desktop package name", cargo.get("package", {}).get("name") == "cortexenv-desktop")
check("tauri 2 dependency", str(cargo.get("dependencies", {}).get("tauri", {})).find("2") >= 0)
check("own empty workspace table", cargo.get("workspace") == {})

root_cargo = tomllib.loads((ROOT / "Cargo.toml").read_text())
check(
    "root workspace excludes desktop",
    "desktop/src-tauri" in root_cargo.get("workspace", {}).get("exclude", []),
)
check(
    "desktop not a workspace member",
    "desktop/src-tauri" not in root_cargo.get("workspace", {}).get("members", []),
)

lib_rs = (SRC_TAURI / "src" / "lib.rs").read_text()
for command in ("engine_start", "engine_stop", "engine_status"):
    check(f"lib.rs defines {command}", f"fn {command}" in lib_rs)
check("lib.rs shells to cortexenv local", '"local"' in lib_rs)
check("main.rs runs lib", "cortexenv_desktop_lib::run()" in (SRC_TAURI / "src" / "main.rs").read_text())
check("build.rs runs tauri_build", "tauri_build::build()" in (SRC_TAURI / "build.rs").read_text())
check("desktop README present", (DESKTOP / "README.md").is_file())

if failures:
    print(f"validate-desktop: {checks - len(failures)}/{checks} OK, FAILURES:")
    for failure in failures:
        print(f"  - {failure}")
    sys.exit(1)
print(f"validate-desktop: {checks}/{checks} OK")
