#!/usr/bin/env python3
"""Validate the Phase 27 web framework templates (templates/).

Syntax/structure checks only — the templates have not been run
against live Flask/FastAPI/Express deployments. See
templates/README.md for that caveat.

Checks:
1. Flask and FastAPI templates compile as Python and define the
   /run + /health routes.
2. The Express template passes `node --check` (when node is
   available) and its package.json parses with an express dependency.
3. Every template reads CORTEXENV_URL / CORTEXENV_API_KEY from the
   environment, posts to /v1/execute, and hardcodes no API key.
4. Drift guard: docs/openapi-v1.yaml still documents /v1/execute.

Usage: python3 scripts/validate-templates.py
Exit code 0 = all checks passed.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FAILURES: list[str] = []
CHECKS = 0


def check(label: str, condition: bool, detail: str = "") -> None:
    global CHECKS
    CHECKS += 1
    if condition:
        print(f"ok   {label}")
    else:
        FAILURES.append(label)
        print(f"FAIL {label} {detail}")


def check_template(label: str, path: Path) -> str:
    check(f"{label}: exists", path.is_file())
    text = path.read_text(encoding="utf-8") if path.is_file() else ""
    check(f"{label}: posts to /v1/execute", "/v1/execute" in text)
    check(f"{label}: reads CORTEXENV_URL from env", "CORTEXENV_URL" in text)
    check(f"{label}: reads CORTEXENV_API_KEY from env", "CORTEXENV_API_KEY" in text)
    check(
        f"{label}: no hardcoded API key",
        not re.search(r'(?i)(api_key|apikey)\s*=\s*["\'][^"\']{8,}["\']', text),
    )
    check(f"{label}: /run route", "/run" in text)
    check(f"{label}: /health route", "/health" in text)
    return text


def main() -> int:
    flask = check_template("flask", ROOT / "templates/flask/app.py")
    fastapi = check_template("fastapi", ROOT / "templates/fastapi/app.py")
    express = check_template("express", ROOT / "templates/express/server.js")

    for label, source in [("flask", flask), ("fastapi", fastapi)]:
        try:
            compile(source, f"templates/{label}/app.py", "exec")
            check(f"{label}: python compiles", True)
        except SyntaxError as error:
            check(f"{label}: python compiles", False, str(error))

    package_path = ROOT / "templates/express/package.json"
    try:
        package = json.loads(package_path.read_text(encoding="utf-8"))
        check("express: package.json parses", True)
        check(
            "express: express dependency declared",
            "express" in package.get("dependencies", {}),
        )
    except (OSError, json.JSONDecodeError) as error:
        check("express: package.json parses", False, str(error))

    node = shutil.which("node")
    if node:
        result = subprocess.run(
            [node, "--check", str(ROOT / "templates/express/server.js")],
            capture_output=True,
            text=True,
        )
        check("express: node --check", result.returncode == 0, result.stderr.strip())
    else:
        print("skip express: node --check (node not available)")

    check("templates README exists", (ROOT / "templates/README.md").is_file())
    openapi = (ROOT / "docs/openapi-v1.yaml").read_text(encoding="utf-8")
    check("openapi: /v1/execute documented", "/v1/execute:" in openapi)

    if FAILURES:
        print(f"\nTEMPLATES VALIDATION FAILED: {len(FAILURES)}/{CHECKS} check(s)")
        return 1
    print(f"\nTEMPLATES VALIDATION OK ({CHECKS} checks)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
