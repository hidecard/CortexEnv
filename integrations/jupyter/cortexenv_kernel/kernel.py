"""Jupyter kernel that executes cells through the CortexEnv v1 API.

Each cell is one ``POST /v1/execute`` call (sync) against the configured
API server; stdout/stderr come back as Jupyter stream messages and a
non-zero exit code becomes an ``error`` execute reply. The kernel is
single-language per install: ``CORTEXENV_KERNEL_LANGUAGE`` (``python``
by default, ``javascript`` also accepted) fixes the runtime for every
cell, and ``language_info`` follows it so clients highlight correctly.

Configuration (environment, read at kernel start):
- ``CORTEXENV_BASE_URL`` — API server, default ``http://127.0.0.1:8080``.
- ``CORTEXENV_API_KEY`` — sent as ``X-API-Key`` when set.
- ``CORTEXENV_KERNEL_LANGUAGE`` — ``python`` (default) or ``javascript``.

Honest limits: cells are stateless — every cell is a fresh sandbox
execution, so variables do not carry between cells. A stateful kernel
needs a server-side "execute inside a session" API, which does not
exist yet (agent sessions persist conversation/tool state, not code
execution state); that is the documented next step, not this phase.
"""

from __future__ import annotations

import json
import os
import urllib.error
import urllib.request

from ipykernel.kernelbase import Kernel

__all__ = ["CortexEnvKernel", "CortexEnvError", "execute_code"]

_LANGUAGE_INFO = {
    "python": {"name": "python", "mimetype": "text/x-python", "file_extension": ".py"},
    "javascript": {
        "name": "javascript",
        "mimetype": "application/javascript",
        "file_extension": ".js",
    },
}


class CortexEnvError(Exception):
    """Raised when the CortexEnv API call itself fails (HTTP / network)."""

    def __init__(self, message: str, status: int | None = None):
        super().__init__(message)
        self.status = status


def execute_code(base_url: str, api_key: str, language: str, code: str) -> dict:
    """POST one cell to ``/v1/execute`` and return the parsed result dict.

    Pure stdlib (urllib) so it can be tested without Jupyter. Raises
    :class:`CortexEnvError` on HTTP errors and network failures.
    """
    url = base_url.rstrip("/") + "/v1/execute"
    payload = json.dumps({"language": language, "code": code}).encode("utf-8")
    request = urllib.request.Request(url, data=payload, method="POST")
    request.add_header("Content-Type", "application/json")
    if api_key:
        request.add_header("X-API-Key", api_key)
    try:
        with urllib.request.urlopen(request, timeout=300) as response:
            return json.loads(response.read().decode("utf-8"))
    except urllib.error.HTTPError as error:
        detail = error.read().decode("utf-8", "replace")[:300]
        raise CortexEnvError(
            f"CortexEnv POST /v1/execute failed ({error.code}): {detail}", status=error.code
        ) from error
    except urllib.error.URLError as error:
        raise CortexEnvError(f"Cannot reach CortexEnv at {base_url}: {error.reason}") from error


class CortexEnvKernel(Kernel):
    implementation = "CortexEnv"
    implementation_version = "0.1.0"
    language = "python"
    language_version = "3.12"
    language_info = _LANGUAGE_INFO["python"]
    banner = (
        "CortexEnv kernel — cells execute in the CortexEnv sandbox "
        "via the v1 API (stateless: variables do not carry between cells)."
    )

    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        self.base_url = os.environ.get("CORTEXENV_BASE_URL", "http://127.0.0.1:8080")
        self.api_key = os.environ.get("CORTEXENV_API_KEY", "")
        self.language_name = os.environ.get("CORTEXENV_KERNEL_LANGUAGE", "python")
        if self.language_name not in _LANGUAGE_INFO:
            raise ValueError(
                f"CORTEXENV_KERNEL_LANGUAGE must be one of "
                f"{sorted(_LANGUAGE_INFO)}, got {self.language_name!r}"
            )
        self.language = self.language_name
        self.language_info = dict(_LANGUAGE_INFO[self.language_name])

    def do_execute(self, code, silent, store_history=True, user_expressions=None, allow_stdin=False):
        if not code.strip():
            return {
                "status": "ok",
                "execution_count": self.execution_count,
                "payload": [],
                "user_expressions": {},
            }
        try:
            result = execute_code(self.base_url, self.api_key, self.language_name, code)
        except CortexEnvError as error:
            if not silent:
                self.send_response(
                    self.iopub_socket,
                    "stream",
                    {"name": "stderr", "text": f"CortexEnv error: {error}\n"},
                )
            return {
                "status": "error",
                "execution_count": self.execution_count,
                "ename": "CortexEnvError",
                "evalue": str(error),
                "traceback": [],
            }
        if not silent:
            if result.get("stdout"):
                self.send_response(
                    self.iopub_socket, "stream", {"name": "stdout", "text": result["stdout"]}
                )
            if result.get("stderr"):
                self.send_response(
                    self.iopub_socket, "stream", {"name": "stderr", "text": result["stderr"]}
                )
        exit_code = result.get("exit_code", 0)
        if exit_code != 0 or result.get("timed_out"):
            detail = f"exit {exit_code}" + (" (timed out)" if result.get("timed_out") else "")
            return {
                "status": "error",
                "execution_count": self.execution_count,
                "ename": "ExecutionError",
                "evalue": detail,
                "traceback": [result.get("stderr", "").strip()] if result.get("stderr") else [],
            }
        return {
            "status": "ok",
            "execution_count": self.execution_count,
            "payload": [],
            "user_expressions": {},
        }
