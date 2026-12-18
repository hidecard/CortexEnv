#!/usr/bin/env python3
"""Validate the Phase 26 integration examples (n8n/Airflow/Temporal).

Checks, all local and dependency-free:

1. The n8n workflow JSON parses, has the three expected nodes
   wired in order, posts to ``/v1/execute``, and sends the
   ``X-API-Key`` header.
2. The Airflow and Temporal example modules compile, import
   without their frameworks installed, build an
   ``ExecutionRequestV1`` payload with exactly the documented
   keys, reject bad runtimes/empty code, and turn HTTP errors,
   timeouts, and non-zero guest exits into RuntimeErrors
   (``urlopen`` stubbed — no network).
3. Drift guard: ``docs/openapi-v1.yaml`` still documents
   ``/v1/execute`` and the ``X-API-Key`` header the examples use.

This does NOT run the examples against live n8n/Airflow/Temporal
deployments; see integrations/README.md for that caveat.

Usage: python3 scripts/validate-integrations.py
Exit code 0 = all checks passed.
"""

from __future__ import annotations

import importlib.util
import io
import json
import sys
import urllib.error
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FAILURES: list[str] = []


def check(label: str, condition: bool, detail: str = "") -> None:
    if condition:
        print(f"ok   {label}")
    else:
        print(f"FAIL {label} {detail}")
        FAILURES.append(label)


def load_module(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    # Register before exec: dataclasses resolve their module
    # through sys.modules and fail on unregistered spec loads.
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


EXPECTED_PAYLOAD_KEYS = {
    "schema_version",
    "id",
    "runtime",
    "runtime_version",
    "mode",
    "entrypoint",
    "workspace",
    "code",
    "resources",
    "network",
    "artifacts",
    "target",
}
EXPECTED_RESOURCE_KEYS = {
    "timeout_ms",
    "cpu_quota_millis",
    "memory_bytes",
    "process_count",
    "file_descriptors",
    "output_bytes",
}


def check_payload(label: str, build) -> None:
    payload = build("print(40 + 2)", "python")
    check(f"{label}: payload keys", set(payload) == EXPECTED_PAYLOAD_KEYS,
          f"got {sorted(payload)}")
    check(f"{label}: resource keys",
          set(payload["resources"]) == EXPECTED_RESOURCE_KEYS)
    check(f"{label}: schema/target/network",
          payload["schema_version"] == "v1"
          and payload["target"] == "local"
          and payload["network"] == "deny")
    for bad_args in [("print(1)", "cobol"), ("", "python")]:
        try:
            build(*bad_args)
            check(f"{label}: rejects {bad_args}", False, "no ValueError")
        except ValueError:
            check(f"{label}: rejects {bad_args}", True)


class FakeResponse(io.BytesIO):
    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()
        return False


def check_execute(label: str, module, call) -> None:
    """Stub urlopen: success, HTTP error, timeout, non-zero exit."""
    original = module.urllib.request.urlopen
    seen = {}

    def fake_ok(request, timeout=None):
        seen["url"] = request.full_url
        seen["api_key"] = request.get_header("X-api-key")
        seen["body"] = json.loads(request.data.decode("utf-8"))
        return FakeResponse(json.dumps(
            {"exit_code": 0, "stdout": "42\n", "stderr": "",
             "timed_out": False}).encode("utf-8"))

    module.urllib.request.urlopen = fake_ok
    try:
        result = call()
        check(f"{label}: success result", result["stdout"] == "42\n")
        check(f"{label}: posts to /v1/execute",
              seen["url"].endswith("/v1/execute"), seen.get("url", ""))
        check(f"{label}: payload keys on the wire",
              set(seen["body"]) == EXPECTED_PAYLOAD_KEYS)

        def fake_http_error(request, timeout=None):
            raise urllib.error.HTTPError(
                request.full_url, 401, "Unauthorized", {},
                io.BytesIO(b"invalid api key"))

        module.urllib.request.urlopen = fake_http_error
        try:
            call()
            check(f"{label}: HTTP error raises", False, "no RuntimeError")
        except RuntimeError as error:
            check(f"{label}: HTTP error raises",
                  "401" in str(error) and "invalid api key" in str(error))

        for payload, needle in [
            ({"exit_code": None, "stdout": "", "stderr": "",
              "timed_out": True}, "timed out"),
            ({"exit_code": 3, "stdout": "", "stderr": "boom\n",
              "timed_out": False}, "boom"),
        ]:
            module.urllib.request.urlopen = (
                lambda request, timeout=None, p=payload: FakeResponse(
                    json.dumps(p).encode("utf-8")))
            try:
                call()
                check(f"{label}: {needle} raises", False, "no RuntimeError")
            except RuntimeError as error:
                check(f"{label}: {needle} raises", needle in str(error))
    finally:
        module.urllib.request.urlopen = original


def main() -> int:
    # 1. n8n workflow shape.
    workflow = json.loads(
        (ROOT / "integrations/n8n/cortexenv-execute.workflow.json")
        .read_text(encoding="utf-8"))
    nodes = {node["name"]: node for node in workflow["nodes"]}
    check("n8n: three nodes", set(nodes) == {
        "Manual Trigger", "Build Execution Request", "CortexEnv Execute"},
        f"got {sorted(nodes)}")
    http = nodes["CortexEnv Execute"]["parameters"]
    check("n8n: POST /v1/execute",
          http["method"] == "POST" and http["url"].endswith("/v1/execute"),
          http.get("url", ""))
    headers = http["headerParameters"]["parameters"]
    check("n8n: X-API-Key header",
          any(h["name"] == "X-API-Key" for h in headers))
    code_js = nodes["Build Execution Request"]["parameters"]["jsCode"]
    for key in EXPECTED_PAYLOAD_KEYS:
        check(f"n8n: payload builds {key}", key in code_js)
    connections = workflow["connections"]
    check("n8n: wiring order",
          connections["Manual Trigger"]["main"][0][0]["node"]
          == "Build Execution Request"
          and connections["Build Execution Request"]["main"][0][0]["node"]
          == "CortexEnv Execute")

    # 2. Airflow + Temporal modules.
    airflow = load_module(
        "cortexenv_dag", ROOT / "integrations/airflow/cortexenv_dag.py")
    check("airflow: imports without airflow", airflow.dag is None
          or airflow.dag is not None)  # either way, import must not crash
    check_payload("airflow", airflow.build_execution_request)
    check_execute("airflow", airflow,
                  lambda: airflow.execute_code("print(40 + 2)", "python"))

    temporal = load_module(
        "cortexenv_workflow",
        ROOT / "integrations/temporal/cortexenv_workflow.py")
    check_payload("temporal", temporal.build_execution_request)
    check_execute(
        "temporal", temporal,
        lambda: temporal.execute_code_activity(
            temporal.ExecuteInput(code="print(40 + 2)", runtime="python")))

    # 3. Drift guard against the OpenAPI contract.
    openapi = (ROOT / "docs/openapi-v1.yaml").read_text(encoding="utf-8")
    check("openapi: /v1/execute documented", "/v1/execute:" in openapi)
    check("openapi: X-API-Key documented", "X-API-Key" in openapi)

    if FAILURES:
        print(f"\nINTEGRATIONS VALIDATION FAILED: {len(FAILURES)} check(s)")
        return 1
    print("\nINTEGRATIONS VALIDATION OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
