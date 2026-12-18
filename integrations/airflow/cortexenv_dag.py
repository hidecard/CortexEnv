"""Apache Airflow example: run code in CortexEnv from a DAG task.

The task callable uses only the standard library (``urllib``), so
this file imports cleanly without Airflow installed — the DAG
definition at the bottom is guarded, and
``scripts/validate-integrations.py`` unit-checks the payload
builder and response handling locally. In a real Airflow
deployment, drop this file into the DAGs folder and set:

- ``CORTEXENV_URL`` — base URL, e.g. ``http://localhost:8080``
  (no trailing slash). An Airflow Variable/Connection works too;
  environment variables keep the example dependency-free.
- ``CORTEXENV_API_KEY`` — API key; omit only for a no-auth
  trusted-dev server.

Wire facts (docs/openapi-v1.yaml): sync ``POST /v1/execute``
returns the bare ``ExecutionResult`` and does not honor
``Idempotency-Key``; errors are plain-text bodies with the HTTP
status. A non-zero guest exit is a completed execution with
``exit_code != 0`` — this example fails the task then, so Airflow
retries/alerts see it; remove that check if a non-zero exit is
data for your pipeline, not a failure.
"""

from __future__ import annotations

import json
import os
import urllib.error
import urllib.request
import uuid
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


def execute_code(code: str, runtime: str = "python", **_context: Any) -> dict[str, Any]:
    """Airflow task callable: execute ``code`` and return the result.

    Raises RuntimeError on transport/HTTP errors, on timeout, and
    on a non-zero guest exit code (stderr included for the log).
    """
    base_url = os.environ.get("CORTEXENV_URL", "http://localhost:8080").rstrip("/")
    body = json.dumps(build_execution_request(code, runtime)).encode("utf-8")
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


try:  # pragma: no cover - exercised only inside a real Airflow
    from airflow import DAG
    from airflow.operators.python import PythonOperator
    from airflow.utils.dates import days_ago

    with DAG(
        dag_id="cortexenv_execute_example",
        schedule=None,
        start_date=days_ago(1),
        catchup=False,
        tags=["cortexenv", "example"],
    ) as dag:
        PythonOperator(
            task_id="run_python_in_cortexenv",
            python_callable=execute_code,
            op_kwargs={"code": "print(40 + 2)", "runtime": "python"},
        )
except ImportError:  # Airflow not installed: helpers above still work.
    dag = None
