"""Jupyter kernel that executes cells through the CortexEnv v1 API.

Each cell is one ``POST /v1/execute`` call (sync) against the configured
API server; stdout/stderr come back as Jupyter stream messages and a
non-zero exit code becomes an ``error`` execute reply. The kernel is
single-language per install: ``CORTEXENV_KERNEL_LANGUAGE`` (``python``
by default, ``javascript`` also accepted) fixes the runtime for every
cell, and ``language_info`` follows it so clients highlight correctly.

Stateful cells (Phase 15): the kernel keeps a per-kernel history of
successfully executed cell sources. Each new cell sends the accumulated
history + the new cell as one ``POST /v1/execute`` call, so variables
defined in an earlier cell are visible in later cells. A failing cell
is *not* appended to the history (it must not pollute later cells),
and the ``%reset`` line magic clears the history without touching the
server. History is capped (see :data:`MAX_HISTORY_CELLS` /
:data:`MAX_HISTORY_BYTES`); the oldest cells are dropped first.

Configuration (environment, read at kernel start):
- ``CORTEXENV_BASE_URL`` — API server, default ``http://127.0.0.1:8080``.
- ``CORTEXENV_API_KEY`` — sent as ``X-API-Key`` when set.
- ``CORTEXENV_KERNEL_LANGUAGE`` — ``python`` (default) or ``javascript``.

Honest limits: history is *replayed* on every cell, not kept alive in
a server-side session — so side effects re-run on every later cell
(``x += 1`` increments again each time, prints repeat) and long
histories cost a bigger request each cell. There is no server-side
"execute inside a session" API yet; this replay is the documented
workaround, not a true persistent interpreter.
"""

from __future__ import annotations

import json
import os
import urllib.error
import urllib.request

from ipykernel.kernelbase import Kernel

__all__ = [
    "CortexEnvKernel",
    "CortexEnvError",
    "execute_code",
    "is_reset_magic",
    "MAX_HISTORY_CELLS",
    "MAX_HISTORY_BYTES",
]

_LANGUAGE_INFO = {
    "python": {"name": "python", "mimetype": "text/x-python", "file_extension": ".py"},
    "javascript": {
        "name": "javascript",
        "mimetype": "application/javascript",
        "file_extension": ".js",
    },
}

# History cap: at most this many cells, and at most this many UTF-8
# bytes of source in total. The oldest cells are dropped first when
# either bound would be exceeded. 64 cells / 64 KiB keeps the replayed
# request small while covering a normal notebook session.
MAX_HISTORY_CELLS = 64
MAX_HISTORY_BYTES = 64 * 1024


def is_reset_magic(code: str) -> bool:
    """True when the cell is the ``%reset`` line magic (whole cell)."""
    stripped = code.strip()
    return stripped == "%reset" or stripped.startswith("%reset ") or stripped.startswith("%reset\n")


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
        "via the v1 API. History is replayed each cell, so variables "
        "carry between cells; `%reset` clears the history."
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
        # Sources of successfully executed cells, oldest first.
        # Instance attributes (not just module constants) so tests can
        # shrink the cap without touching global state.
        self.history: list[str] = []
        self.max_history_cells = MAX_HISTORY_CELLS
        self.max_history_bytes = MAX_HISTORY_BYTES

    def _history_bytes(self) -> int:
        return sum(len(cell.encode("utf-8")) for cell in self.history)

    def _append_to_history(self, code: str) -> None:
        """Append a successful cell, dropping the oldest until capped."""
        self.history.append(code)
        while (
            len(self.history) > self.max_history_cells
            or self._history_bytes() > self.max_history_bytes
        ) and len(self.history) > 1:
            self.history.pop(0)
        # A single cell larger than the byte cap still stays: dropping
        # it would silently lose the just-run cell; the next append
        # trims older cells around it.

    def do_execute(self, code, silent, store_history=True, user_expressions=None, allow_stdin=False):
        if not code.strip():
            return {
                "status": "ok",
                "execution_count": self.execution_count,
                "payload": [],
                "user_expressions": {},
            }
        if is_reset_magic(code):
            self.history.clear()
            if not silent:
                self.send_response(
                    self.iopub_socket,
                    "stream",
                    {"name": "stdout", "text": "CortexEnv history cleared.\n"},
                )
            return {
                "status": "ok",
                "execution_count": self.execution_count,
                "payload": [],
                "user_expressions": {},
            }
        combined = "\n".join([*self.history, code])
        try:
            result = execute_code(self.base_url, self.api_key, self.language_name, combined)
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
        # Success only: a failing cell never enters the history, so it
        # cannot pollute later cells.
        self._append_to_history(code)
        return {
            "status": "ok",
            "execution_count": self.execution_count,
            "payload": [],
            "user_expressions": {},
        }
