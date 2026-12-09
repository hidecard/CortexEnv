"""Tests for the CortexEnv Jupyter kernel.

Unit tests exercise ``execute_code`` against a stub CortexEnv API (no
Jupyter needed). ``KernelEndToEndTest`` starts the real kernel through
``jupyter_client`` and executes cells against the same stub — skipped
when ``jupyter_client`` is not installed.

Run with the venv that has ipykernel installed, e.g.::

    PYTHONPATH=integrations/jupyter python -m unittest discover -s integrations/jupyter/tests -v
"""

from __future__ import annotations

import json
import os
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))

from cortexenv_kernel import CortexEnvError, execute_code  # noqa: E402
from cortexenv_kernel.kernel import (  # noqa: E402
    MAX_HISTORY_BYTES,
    MAX_HISTORY_CELLS,
    CortexEnvKernel,
    is_reset_magic,
)

try:
    from jupyter_client import KernelManager  # noqa: F401
except ImportError:  # pragma: no cover - exercised only with jupyter installed
    KernelManager = None


class StubHandler(BaseHTTPRequestHandler):
    """Mimics POST /v1/execute; records the last request for assertions."""

    last_request: dict | None = None

    def log_message(self, *args):  # silence the test server
        pass

    def _send(self, status, payload):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0))
        raw = self.rfile.read(length) if length else b"{}"
        body = json.loads(raw.decode("utf-8")) if raw else {}
        StubHandler.last_request = {
            "path": self.path,
            "headers": dict(self.headers),
            "body": body,
        }
        if self.path != "/v1/execute":
            return self._send(404, {"error": "unknown route in stub"})
        # `in`, not `==`: the kernel replays history, so a failing cell
        # arrives as "earlier cells\nraise SystemExit(3)".
        if "raise SystemExit(3)" in body.get("code", ""):
            return self._send(
                200,
                {
                    "id": "job-fail",
                    "exit_code": 3,
                    "stdout": "",
                    "stderr": "SystemExit: 3\n",
                    "timed_out": False,
                    "duration_ms": 5,
                    "completed_at": "2026-12-09T12:00:00Z",
                },
            )
        if body.get("language") == "javascript":
            return self._send(
                200,
                {
                    "id": "job-js",
                    "exit_code": 0,
                    "stdout": f"ran js: {body['code'].strip()}\n",
                    "stderr": "",
                    "timed_out": False,
                    "duration_ms": 5,
                    "completed_at": "2026-12-09T12:00:00Z",
                },
            )
        return self._send(
            200,
            {
                "id": "job-ok",
                "exit_code": 0,
                "stdout": f"ran: {body['code'].strip()}\n",
                "stderr": "",
                "timed_out": False,
                "duration_ms": 5,
                "completed_at": "2026-12-09T12:00:00Z",
            },
        )


class StubServerMixin:
    server: ThreadingHTTPServer
    thread: threading.Thread
    base_url: str

    @classmethod
    def setUpClass(cls):
        cls.server = ThreadingHTTPServer(("127.0.0.1", 0), StubHandler)
        cls.base_url = f"http://127.0.0.1:{cls.server.server_address[1]}"
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()


class ExecuteCodeTest(StubServerMixin, unittest.TestCase):
    def test_posts_language_and_code_and_api_key(self):
        result = execute_code(self.base_url, "secret-key", "python", "print('hi')")
        self.assertEqual(result["stdout"], "ran: print('hi')\n")
        self.assertEqual(result["exit_code"], 0)
        last = StubHandler.last_request
        assert last is not None
        self.assertEqual(last["path"], "/v1/execute")
        self.assertEqual(last["body"], {"language": "python", "code": "print('hi')"})
        self.assertEqual(last["headers"].get("X-Api-Key"), "secret-key")

    def test_no_api_key_header_when_unset(self):
        execute_code(self.base_url, "", "javascript", "console.log(1)")
        last = StubHandler.last_request
        assert last is not None
        self.assertNotIn("X-Api-Key", last["headers"])
        self.assertEqual(last["body"]["language"], "javascript")

    def test_unreachable_server_raises(self):
        with self.assertRaises(CortexEnvError) as ctx:
            execute_code("http://127.0.0.1:1", "", "python", "x = 1")
        self.assertIn("Cannot reach CortexEnv", str(ctx.exception))

    def test_http_error_raises_with_status(self):
        # The stub 404s any path that is not /v1/execute; exercise it by
        # pointing the client at a base URL whose /v1/execute is unknown.
        with self.assertRaises(CortexEnvError) as ctx:
            execute_code(self.base_url + "/wrong", "", "python", "x = 1")
        self.assertEqual(ctx.exception.status, 404)


class KernelHistoryTest(StubServerMixin, unittest.TestCase):
    """History replay lives in the kernel, not the stub: drive do_execute
    directly (headless kernel, send_response stubbed) and assert what
    the kernel actually POSTs to /v1/execute."""

    def setUp(self):
        self.kernel = CortexEnvKernel()
        self.kernel.base_url = self.base_url
        self.kernel.api_key = ""
        self.kernel.language_name = "python"
        self.streams = []
        self.kernel.send_response = lambda socket, msg_type, content: self.streams.append(
            (msg_type, content)
        )

    def _last_code(self):
        last = StubHandler.last_request
        assert last is not None
        return last["body"]["code"]

    def test_history_replayed_in_next_cell(self):
        self.assertEqual(self.kernel.do_execute("x = 41", False)["status"], "ok")
        self.assertEqual(self._last_code(), "x = 41")
        self.assertEqual(self.kernel.do_execute("print(x + 1)", False)["status"], "ok")
        self.assertEqual(self._last_code(), "x = 41\nprint(x + 1)")
        self.assertEqual(self.kernel.history, ["x = 41", "print(x + 1)"])

    def test_failing_cell_does_not_pollute_history(self):
        self.kernel.do_execute("x = 7", False)
        reply = self.kernel.do_execute("raise SystemExit(3)", False)
        self.assertEqual(reply["status"], "error")
        self.assertEqual(self.kernel.history, ["x = 7"])
        self.kernel.do_execute("print(x)", False)
        self.assertEqual(self._last_code(), "x = 7\nprint(x)")
        self.assertNotIn("SystemExit", self._last_code())

    def test_reset_magic_clears_history_without_api_call(self):
        self.kernel.do_execute("y = 9", False)
        before = StubHandler.last_request
        reply = self.kernel.do_execute("%reset", False)
        self.assertEqual(reply["status"], "ok")
        self.assertEqual(self.kernel.history, [])
        # No new request was sent for the magic itself.
        self.assertIs(StubHandler.last_request, before)
        self.assertEqual(self.streams[-1][1]["text"], "CortexEnv history cleared.\n")
        self.kernel.do_execute("print(1)", False)
        self.assertEqual(self._last_code(), "print(1)")

    def test_reset_magic_variants(self):
        self.assertTrue(is_reset_magic("%reset"))
        self.assertTrue(is_reset_magic("  %reset  \n"))
        self.assertTrue(is_reset_magic("%reset  # start over"))
        self.assertFalse(is_reset_magic("x = %reset"))
        self.assertFalse(is_reset_magic("print('%reset')"))

    def test_history_cell_cap_drops_oldest(self):
        self.kernel.max_history_cells = 2
        for cell in ("a = 1", "b = 2", "c = 3"):
            self.assertEqual(self.kernel.do_execute(cell, False)["status"], "ok")
        self.assertEqual(self.kernel.history, ["b = 2", "c = 3"])
        self.kernel.do_execute("print(c)", False)
        self.assertEqual(self._last_code(), "b = 2\nc = 3\nprint(c)")

    def test_history_byte_cap_drops_oldest(self):
        self.kernel.max_history_bytes = 10
        self.kernel.do_execute("aa = 1", False)  # 6 bytes
        self.kernel.do_execute("bb = 2", False)  # 6 + 6 > 10
        self.assertEqual(self.kernel.history, ["bb = 2"])

    def test_default_caps(self):
        self.assertEqual(MAX_HISTORY_CELLS, 64)
        self.assertEqual(MAX_HISTORY_BYTES, 64 * 1024)
        self.assertEqual(self.kernel.max_history_cells, 64)
        self.assertEqual(self.kernel.max_history_bytes, 64 * 1024)


class KernelSpecTest(unittest.TestCase):
    def test_kernelspec_is_valid(self):
        spec_path = os.path.join(
            os.path.dirname(__file__), "..", "cortexenv_kernel", "kernelspec", "kernel.json"
        )
        with open(spec_path, encoding="utf-8") as handle:
            spec = json.load(handle)
        self.assertEqual(spec["display_name"], "CortexEnv")
        self.assertEqual(spec["language"], "python")
        self.assertIn("{connection_file}", spec["argv"])
        self.assertIn("cortexenv_kernel", spec["argv"])
        self.assertIn("CORTEXENV_BASE_URL", spec["env"])


class KernelSessionMixin:
    """Helpers to start the real kernel via jupyter_client and execute
    cells. Plain mixin (not a TestCase) so discovery does not collect
    it; the two end-to-end classes below supply the stub server."""

    def _start_kernel(self):
        """Start one kernel; returns (km, kc, cleanup). Caller must call
        cleanup() (stops channels, shuts the kernel down, restores env).
        """
        import tempfile

        spec_dir = tempfile.mkdtemp(prefix="cx-kernelspec-")
        spec = {
            "argv": [sys.executable, "-m", "cortexenv_kernel", "-f", "{connection_file}"],
            "display_name": "CortexEnv",
            "language": "python",
            "env": {"CORTEXENV_BASE_URL": self.base_url},
        }
        kernel_dir = os.path.join(spec_dir, "kernels", "cortexenv")
        os.makedirs(kernel_dir)
        with open(os.path.join(kernel_dir, "kernel.json"), "w", encoding="utf-8") as handle:
            json.dump(spec, handle)
        env = dict(os.environ)
        env["PYTHONPATH"] = os.path.join(os.path.dirname(__file__), "..")
        # KernelSpecManager reads JUPYTER_PATH from the manager's own
        # environment, not the kernel's — set it (and restore after).
        old_jupyter_path = os.environ.get("JUPYTER_PATH")
        os.environ["JUPYTER_PATH"] = spec_dir
        km = KernelManager(kernel_name="cortexenv")
        kc = None

        def cleanup():
            if kc is not None:
                kc.stop_channels()
            km.shutdown_kernel(now=True)
            if old_jupyter_path is None:
                os.environ.pop("JUPYTER_PATH", None)
            else:
                os.environ["JUPYTER_PATH"] = old_jupyter_path

        km.start_kernel(env=env)
        kc = km.blocking_client()
        kc.start_channels()
        kc.wait_for_ready(timeout=30)
        return km, kc, cleanup

    def _exec(self, kc, code):
        """Execute one cell on a running client; returns (streams, reply)."""
        msg_id = kc.execute(code)
        streams = []
        while True:
            msg = kc.get_iopub_msg(timeout=15)
            if msg["header"]["msg_type"] == "stream":
                streams.append((msg["content"]["name"], msg["content"]["text"]))
            elif msg["header"]["msg_type"] == "status" and msg["content"]["execution_state"] == "idle":
                break
        # The shell channel can deliver unrelated replies first (e.g. a
        # kernel_info_reply from startup); drain until the execute_reply
        # for this cell arrives.
        while True:
            reply = kc.get_shell_msg(timeout=15)
            if (
                reply["header"]["msg_type"] == "execute_reply"
                and reply["parent_header"].get("msg_id") == msg_id
            ):
                break
        self.assertEqual(reply["header"]["msg_type"], "execute_reply")
        self.assertEqual(reply["parent_header"]["msg_id"], msg_id)
        return streams, reply["content"]

    def _run_cell(self, code):
        km, kc, cleanup = self._start_kernel()
        try:
            return self._exec(kc, code)
        finally:
            cleanup()


@unittest.skipIf(KernelManager is None, "jupyter_client is not installed")
class KernelEndToEndTest(StubServerMixin, KernelSessionMixin, unittest.TestCase):
    """Start the real kernel via jupyter_client and execute cells
    against the echo stub."""

    def test_cell_stdout_round_trip(self):
        streams, reply = self._run_cell("print('hello from kernel')")
        self.assertEqual(reply["status"], "ok")
        self.assertEqual(streams, [("stdout", "ran: print('hello from kernel')\n")])

    def test_failing_cell_is_error_reply(self):
        streams, reply = self._run_cell("raise SystemExit(3)")
        self.assertEqual(reply["status"], "error")
        self.assertEqual(reply["ename"], "ExecutionError")
        self.assertIn("exit 3", reply["evalue"])
        self.assertEqual(streams, [("stderr", "SystemExit: 3\n")])


class StatefulStubHandler(BaseHTTPRequestHandler):
    """Mimics POST /v1/execute by *really* executing the posted code —
    in a **fresh** namespace per request, exactly like the stateless
    sandbox. State comes only from the history the kernel replays in
    the request, which is what these tests prove. Proves end-to-end
    that a variable defined in cell 1 is readable in cell 2."""

    last_request: dict | None = None

    def log_message(self, *args):  # silence the test server
        pass

    def _send(self, status, payload):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        import contextlib
        import io
        import traceback

        length = int(self.headers.get("Content-Length", 0))
        raw = self.rfile.read(length) if length else b"{}"
        body = json.loads(raw.decode("utf-8")) if raw else {}
        StatefulStubHandler.last_request = {
            "path": self.path,
            "headers": dict(self.headers),
            "body": body,
        }
        if self.path != "/v1/execute":
            return self._send(404, {"error": "unknown route in stub"})
        out, err = io.StringIO(), io.StringIO()
        exit_code = 0
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                # Fresh namespace per request: the sandbox is stateless,
                # so only the replayed history can define names.
                exec(body.get("code", ""), {})
            except BaseException:
                exit_code = 1
                err.write(traceback.format_exc(limit=1))
        self._send(
            200,
            {
                "id": "job-stateful",
                "exit_code": exit_code,
                "stdout": out.getvalue(),
                "stderr": err.getvalue(),
                "timed_out": False,
                "duration_ms": 5,
                "completed_at": "2026-12-09T12:00:00Z",
            },
        )


class StatefulStubServerMixin:
    server: ThreadingHTTPServer
    thread: threading.Thread
    base_url: str

    @classmethod
    def setUpClass(cls):
        cls.server = ThreadingHTTPServer(("127.0.0.1", 0), StatefulStubHandler)
        cls.base_url = f"http://127.0.0.1:{cls.server.server_address[1]}"
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def setUp(self):
        StatefulStubHandler.last_request = None


@unittest.skipIf(KernelManager is None, "jupyter_client is not installed")
class StatefulKernelEndToEndTest(StatefulStubServerMixin, KernelSessionMixin, unittest.TestCase):
    """Same kernel, several cells in one session, against a stub that
    really executes the replayed history."""

    def test_variable_defined_in_cell_1_is_readable_in_cell_2(self):
        km, kc, cleanup = self._start_kernel()
        try:
            streams, reply = self._exec(kc, "answer = 41")
            self.assertEqual(reply["status"], "ok")
            streams, reply = self._exec(kc, "print(answer + 1)")
            self.assertEqual(reply["status"], "ok")
            self.assertEqual(streams, [("stdout", "42\n")])
            # The kernel replayed cell 1 in the cell-2 request.
            last = StatefulStubHandler.last_request
            assert last is not None
            self.assertEqual(last["body"]["code"], "answer = 41\nprint(answer + 1)")
        finally:
            cleanup()

    def test_failing_cell_does_not_pollute_later_cells(self):
        km, kc, cleanup = self._start_kernel()
        try:
            streams, reply = self._exec(kc, "x = 7")
            self.assertEqual(reply["status"], "ok")
            streams, reply = self._exec(kc, "raise ValueError('boom')")
            self.assertEqual(reply["status"], "error")
            streams, reply = self._exec(kc, "print(x)")
            self.assertEqual(reply["status"], "ok")
            self.assertEqual(streams, [("stdout", "7\n")])
            last = StatefulStubHandler.last_request
            assert last is not None
            self.assertEqual(last["body"]["code"], "x = 7\nprint(x)")
            self.assertNotIn("ValueError", last["body"]["code"])
        finally:
            cleanup()

    def test_reset_magic_clears_history_end_to_end(self):
        km, kc, cleanup = self._start_kernel()
        try:
            streams, reply = self._exec(kc, "y = 9")
            self.assertEqual(reply["status"], "ok")
            streams, reply = self._exec(kc, "%reset")
            self.assertEqual(reply["status"], "ok")
            self.assertEqual(streams, [("stdout", "CortexEnv history cleared.\n")])
            streams, reply = self._exec(kc, "print(y)")
            self.assertEqual(reply["status"], "error")
            last = StatefulStubHandler.last_request
            assert last is not None
            self.assertEqual(last["body"]["code"], "print(y)")
        finally:
            cleanup()


if __name__ == "__main__":
    unittest.main()
