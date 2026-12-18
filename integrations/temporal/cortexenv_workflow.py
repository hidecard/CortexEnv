"""Temporal example: run code in CortexEnv from a workflow activity.

The activity uses only the standard library (``urllib``) and is a
plain function, so this file imports cleanly without
``temporalio`` installed — the workflow/activity registration at
the bottom is guarded, and ``scripts/validate-integrations.py``
unit-checks the payload builder and response handling locally.

Configuration (worker environment):

- ``CORTEXENV_URL`` — base URL, e.g. ``http://localhost:8080``
  (no trailing slash).
- ``CORTEXENV_API_KEY`` — API key; omit only for a no-auth
  trusted-dev server.

Idempotency note: Temporal retries activities, and sync
``POST /v1/execute`` does NOT honor ``Idempotency-Key`` — a retry
re-executes the code. That is fine for pure computation; for
side-effecting code, switch the activity to
``POST /v1/execute/async`` with an ``Idempotency-Key`` derived
from the workflow/activity IDs, then poll
``GET /v1/executions/{id}`` (see ``docs/openapi-v1.yaml``).
"""

from __future__ import annotations

import json
import os
import urllib.error
import urllib.request
import uuid
from dataclasses import dataclass
from typing import Any

RUNTIMES = {
    "wasm",
    "javascript",
    "python",
    "shell",
    "typescript",
    "r",
    "julia",
    "c",
    "cpp",
    "go",
    "rust",
}


@dataclass
class ExecuteInput:
    code: str
    runtime: str = "python"


def build_execution_request(code: str, runtime: str = "python") -> dict[str, Any]:
    """Build one ExecutionRequestV1 body for POST /v1/execute."""
    if runtime not in RUNTIMES:
        raise ValueError(f"runtime must be one of {sorted(RUNTIMES)}")
    if not code:
        raise ValueError("code must be non-empty")
    return {
        "schema_version": "v1",
        "id": str(uuid.uuid4()),
        "runtime": runtime,
        "runtime_version": None,
        "mode": "analyze",
        "entrypoint": None,
        "workspace": None,
        "code": code,
        "resources": {
            "timeout_ms": 30_000,
            "cpu_quota_millis": 1000,
            "memory_bytes": 512 * 1024 * 1024,
            "process_count": 64,
            "file_descriptors": 256,
            "output_bytes": 1024 * 1024,
        },
        "network": "deny",
        "artifacts": [],
        "target": "local",
    }


def execute_code_activity(input: ExecuteInput) -> dict[str, Any]:
    """Temporal activity: execute code, return the bare result.

    Raises RuntimeError on transport/HTTP errors, on timeout, and
    on a non-zero guest exit code — Temporal's retry policy then
    decides what happens next.
    """
    base_url = os.environ.get("CORTEXENV_URL", "http://localhost:8080").rstrip("/")
    body = json.dumps(
        build_execution_request(input.code, input.runtime)
    ).encode("utf-8")
    request = urllib.request.Request(
        f"{base_url}/v1/execute",
        data=body,
        method="POST",
        headers={"Content-Type": "application/json"},
    )
    api_key = os.environ.get("CORTEXENV_API_KEY")
    if api_key:
        request.add_header("X-API-Key", api_key)
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            result = json.loads(response.read().decode("utf-8"))
    except urllib.error.HTTPError as error:
        detail = error.read().decode("utf-8", "replace")
        raise RuntimeError(f"CortexEnv HTTP {error.code}: {detail}") from error
    if result.get("timed_out"):
        raise RuntimeError(f"CortexEnv execution timed out: {result}")
    if result.get("exit_code") != 0:
        raise RuntimeError(
            f"CortexEnv guest exited {result.get('exit_code')}: "
            f"{result.get('stderr', '')}"
        )
    return result


try:  # pragma: no cover - exercised only with temporalio installed
    from datetime import timedelta

    from temporalio import activity, workflow

    execute_code = activity.defn(name="cortexenv_execute_code")(
        execute_code_activity
    )

    @workflow.defn(name="CortexEnvExecuteWorkflow")
    class CortexEnvExecuteWorkflow:
        @workflow.run
        async def run(self, input: ExecuteInput) -> dict[str, Any]:
            return await workflow.execute_activity(
                execute_code,
                input,
                start_to_close_timeout=timedelta(seconds=90),
            )

except ImportError:  # temporalio not installed: helpers still work.
    execute_code = execute_code_activity
    CortexEnvExecuteWorkflow = None
