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
        if body.get("code", "").strip() == "raise SystemExit(3)":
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


@unittest.skipIf(KernelManager is None, "jupyter_client is not installed")
class KernelEndToEndTest(StubServerMixin, unittest.TestCase):
    """Start the real kernel via jupyter_client and execute cells."""

    def _run_cell(self, code):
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
        try:
            km.start_kernel(env=env)
            kc = km.blocking_client()
            kc.start_channels()
            kc.wait_for_ready(timeout=30)
            msg_id = kc.execute(code)
            streams = []
            reply = None
            while True:
                msg = kc.get_iopub_msg(timeout=15)
                if msg["header"]["msg_type"] == "stream":
                    streams.append((msg["content"]["name"], msg["content"]["text"]))
                elif msg["header"]["msg_type"] == "status" and msg["content"]["execution_state"] == "idle":
                    break
            reply = kc.get_shell_msg(timeout=15)
            self.assertEqual(reply["header"]["msg_type"], "execute_reply")
            self.assertEqual(reply["parent_header"]["msg_id"], msg_id)
            return streams, reply["content"]
        finally:
            if kc is not None:
                kc.stop_channels()
            km.shutdown_kernel(now=True)
            if old_jupyter_path is None:
                os.environ.pop("JUPYTER_PATH", None)
            else:
                os.environ["JUPYTER_PATH"] = old_jupyter_path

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


if __name__ == "__main__":
    unittest.main()
