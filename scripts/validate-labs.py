#!/usr/bin/env python3
"""Validate the vertical lab packs (Phase 29).

For each lab under labs/: README + lab.py exist, lab.py compiles,
runs with the system python3, exits 0, and prints its
`LAB OK <name>` marker. Also checks the labs index lists every lab
and that no lab imports anything outside the standard library
allowlist (labs must run inside CortexEnv's Python runtime).
"""
import ast
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LABS = ["cybersecurity", "iot-gateway", "robotics", "agriculture", "finance"]
ALLOWED_IMPORTS = {
    "ast", "collections", "dataclasses", "hashlib", "math", "random",
    "re", "statistics",
}

checks = 0


def check(condition: bool, message: str) -> None:
    global checks
    checks += 1
    if not condition:
        print(f"FAIL: {message}")
        sys.exit(1)
    print(f"  ok {message}")


index = (ROOT / "labs" / "README.md").read_text()
for lab in LABS:
    lab_dir = ROOT / "labs" / lab
    check((lab_dir / "README.md").is_file(), f"{lab}: README.md exists")
    check((lab_dir / "lab.py").is_file(), f"{lab}: lab.py exists")
    check(lab in index, f"{lab}: listed in labs/README.md")
    source = (lab_dir / "lab.py").read_text()
    tree = ast.parse(source)
    imports = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            imports.update(alias.name.split(".")[0] for alias in node.names)
        elif isinstance(node, ast.ImportFrom) and node.module:
            imports.add(node.module.split(".")[0])
    check(imports <= ALLOWED_IMPORTS,
          f"{lab}: stdlib-only imports {sorted(imports)}")
    proc = subprocess.run(
        [sys.executable, str(lab_dir / "lab.py")],
        capture_output=True, text=True, timeout=60,
    )
    check(proc.returncode == 0, f"{lab}: exits 0 (stderr: {proc.stderr.strip()[:200]})")
    check(f"LAB OK {lab}" in proc.stdout, f"{lab}: prints LAB OK marker")

print(f"LABS VALIDATION OK ({checks} checks)")
