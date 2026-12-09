"""Tests for the CortexEnv Python SDK.

Everything runs against an in-process stub HTTP server (``http.server``
in a thread) returning canned responses — no live server needed.
A live smoke test is included but skipped unless
``CORTEXENV_TEST_BASE_URL`` is set.
"""

from __future__ import annotations

import json
import os
import sys
import threading
import unittest
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse

# Allow `python3 -m unittest discover -s sdks/python/tests` from the repo
# root without installing the package: put sdks/python on sys.path.
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

from cortexenv import (
    ArtifactRequest,
    CapacityError,
    ConflictError,
    CortexEnvClient,
    ForbiddenError,
    InvalidRequestError,
    NotFoundError,
    RateLimitedError,
    ResourceLimits,
    TimeoutError,
    UnauthorizedError,
    is_terminal,
)
from cortexenv.errors import CortexEnvError, ServerError, error_from_status

JOB_ID = "11111111-2222-3333-4444-555555555555"
APPROVAL_ID = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
SHA256 = "a" * 64


def _result_body(stdout="hello\n", exit_code=0):
    return {
        "id": JOB_ID,
        "exit_code": exit_code,
        "stdout": stdout,
        "stderr": "",
        "timed_out": False,
        "duration_ms": 12,
        "completed_at": "2026-12-09T10:00:00Z",
        "artifacts": [],
    }


def _job_record(state="completed"):
    return {
        "id": JOB_ID,
        "owner": "alice",
        "state": state,
        "request": {
            "id": JOB_ID,
            "language": "python",
            "code": "print('hi')",
            "limits": {
                "timeout_ms": 60000,
                "cpu_quota_millis": 1000,
                "memory_bytes": 268435456,
                "process_count": 32,
                "file_descriptors": 64,
                "output_bytes": 1048576,
            },
            "network": "deny",
            "artifacts": [],
        },
        "result": _result_body() if state == "completed" else None,
        "error": None,
        "attempts": 1,
        "max_attempts": 3,
        "idempotency_key": None,
        "cancel_requested": False,
        "created_at": "2026-12-09T10:00:00Z",
        "updated_at": "2026-12-09T10:00:01Z",
        "started_at": "2026-12-09T10:00:00Z",
        "finished_at": "2026-12-09T10:00:01Z",
        "queue_wait_ms": 5,
    }


def _approval(status="pending"):
    return {
        "id": APPROVAL_ID,
        "action": "delete_job",
        "job_id": JOB_ID,
        "target": JOB_ID,
        "requested_by": "alice",
        "reason": "cleanup",
        "status": status,
        "created_at": "2026-12-09T10:00:00Z",
        "expires_at": "2026-12-09T10:15:00Z",
        "decided_by": None,
        "decided_at": None,
        "consumed": False,
    }


class Stub:
    """Canned-route stub. ``routes[(method, path)]`` is a callable
    ``fn(request_info) -> (status, content_type, body_bytes)``."""

    def __init__(self):
        self.routes: dict = {}
        self.requests: list[dict] = []

    def add(self, method, path, fn):
        self.routes[(method, path)] = fn

    def json(self, method, path, payload, status=200):
        self.add(method, path, lambda req: (status, "application/json",
                                            json.dumps(payload).encode()))

    def text(self, method, path, payload, status=200):
        self.add(method, path, lambda req: (status, "text/plain",
                                            payload.encode()))


def _make_handler(stub: Stub):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args):  # silence stderr noise
            pass

        def _handle(self, method):
            parsed = urlparse(self.path)
            length = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(length) if length else b""
            info = {
                "method": method,
                "path": parsed.path,
                "query": parsed.query,
                "headers": {k.lower(): v for k, v in self.headers.items()},
                "body": body,
            }
            stub.requests.append(info)
            fn = stub.routes.get((method, parsed.path))
            if fn is None:
                status, ctype, payload = 404, "text/plain", b"not found"
            else:
                status, ctype, payload = fn(info)
            self.send_response(status)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            if method != "HEAD":
                self.wfile.write(payload)

        def do_GET(self):
            self._handle("GET")

        def do_POST(self):
            self._handle("POST")

        def do_DELETE(self):
            self._handle("DELETE")

    return Handler


class StubTestCase(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.stub = Stub()
        cls.server = ThreadingHTTPServer(
            ("127.0.0.1", 0), _make_handler(cls.stub)
        )
        cls.thread = threading.Thread(
            target=cls.server.serve_forever, daemon=True
        )
        cls.thread.start()
        cls.base_url = f"http://127.0.0.1:{cls.server.server_address[1]}"

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def setUp(self):
        self.stub.routes.clear()
        self.stub.requests.clear()
        self.client = CortexEnvClient(self.base_url, api_key="test-key")

    # -- request shape ------------------------------------------------------

    def test_execute_request_shape_and_bare_result(self):
        # Sync execute returns the BARE ExecutionResult (lib.rs line 1403),
        # not the ExecutionResultV1 envelope the OpenAPI doc claims.
        self.stub.json("POST", "/v1/execute", _result_body())
        result = self.client.execute("print('hi')")
        self.assertEqual(result.id, JOB_ID)
        self.assertEqual(result.stdout, "hello\n")
        self.assertEqual(result.exit_code, 0)
        self.assertFalse(result.timed_out)

        req = self.stub.requests[0]
        body = json.loads(req["body"])
        self.assertEqual(body["schema_version"], "v1")
        uuid.UUID(body["id"])  # must be a valid uuid
        self.assertEqual(body["runtime"], "python")
        self.assertEqual(body["mode"], "analyze")
        self.assertIsNone(body["runtime_version"])
        self.assertIsNone(body["entrypoint"])
        self.assertIsNone(body["workspace"])
        self.assertEqual(body["code"], "print('hi')")
        self.assertEqual(body["network"], "deny")
        self.assertEqual(body["artifacts"], [])
        self.assertEqual(body["target"], "local")
        self.assertEqual(
            body["resources"],
            {
                "timeout_ms": 60000,
                "cpu_quota_millis": 1000,
                "memory_bytes": 268435456,
                "process_count": 32,
                "file_descriptors": 64,
                "output_bytes": 1048576,
            },
        )
        # Sync execute does NOT honor Idempotency-Key (no such header sent).
        self.assertNotIn("idempotency-key", req["headers"])
        self.assertEqual(req["headers"]["content-type"], "application/json")

    def test_execute_with_custom_limits_and_runtime(self):
        self.stub.json("POST", "/v1/execute", _result_body())
        self.client.execute(
            "1+1",
            runtime="javascript",
            mode="script",
            limits=ResourceLimits(timeout_ms=5000, memory_bytes=64 * 1024 * 1024),
            network="loopback",
        )
        body = json.loads(self.stub.requests[0]["body"])
        self.assertEqual(body["runtime"], "javascript")
        self.assertEqual(body["mode"], "script")
        self.assertEqual(body["resources"]["timeout_ms"], 5000)
        self.assertEqual(body["resources"]["memory_bytes"], 64 * 1024 * 1024)
        self.assertEqual(body["network"], "loopback")

    def test_execute_rejects_empty_code_client_side(self):
        with self.assertRaises(ValueError):
            self.client.execute("")

    def test_resource_limits_validation(self):
        with self.assertRaises(ValueError):
            ResourceLimits(timeout_ms=0).validate()
        with self.assertRaises(ValueError):
            ResourceLimits(cpu_quota_millis=50).validate()
        with self.assertRaises(ValueError):
            ResourceLimits(memory_bytes=1024).validate()
        with self.assertRaises(ValueError):
            ResourceLimits(output_bytes=17 * 1024 * 1024).validate()

    def test_artifact_request_validation(self):
        ArtifactRequest("report.csv", "text/csv").validate()
        for bad_path in ("../escape.csv", "/absolute.csv", "a/../b.csv",
                         "", "a\\b.csv", "a/./b.csv"):
            with self.assertRaises(ValueError, msg=bad_path):
                ArtifactRequest(bad_path, "text/csv").validate()
        with self.assertRaises(ValueError):
            ArtifactRequest("report.csv", "not-a-media-type").validate()

    # -- auth -----------------------------------------------------------------

    def test_api_key_header_sent(self):
        self.stub.json("POST", "/v1/execute", _result_body())
        self.client.execute("x=1")
        headers = self.stub.requests[0]["headers"]
        self.assertEqual(headers["x-api-key"], "test-key")
        self.assertNotIn("authorization", headers)

    def test_bearer_header_sent_when_no_api_key(self):
        self.stub.json("POST", "/v1/execute", _result_body())
        client = CortexEnvClient(self.base_url, jwt="jwt-token")
        client.execute("x=1")
        headers = self.stub.requests[0]["headers"]
        self.assertEqual(headers["authorization"], "Bearer jwt-token")
        self.assertNotIn("x-api-key", headers)

    # -- async / idempotency ---------------------------------------------------

    def test_execute_async_returns_bare_uuid(self):
        self.stub.text(
            "POST", "/v1/execute/async", json.dumps(JOB_ID), status=202
        )
        job_id = self.client.execute_async("print(1)")
        self.assertEqual(job_id, JOB_ID)

    def test_execute_async_sends_idempotency_key(self):
        self.stub.text(
            "POST", "/v1/execute/async", json.dumps(JOB_ID), status=202
        )
        self.client.execute_async("print(1)", idempotency_key="key-123")
        headers = self.stub.requests[0]["headers"]
        self.assertEqual(headers["idempotency-key"], "key-123")

    def test_execute_async_no_idempotency_key_when_not_given(self):
        self.stub.text(
            "POST", "/v1/execute/async", json.dumps(JOB_ID), status=202
        )
        self.client.execute_async("print(1)")
        self.assertNotIn("idempotency-key", self.stub.requests[0]["headers"])

    # -- errors -----------------------------------------------------------------

    def test_error_mapping_plain_text_bodies(self):
        cases = [
            (400, InvalidRequestError, False),
            (401, UnauthorizedError, False),
            (403, ForbiddenError, False),
            (404, NotFoundError, False),
            (409, ConflictError, False),
            (429, RateLimitedError, True),
            (503, CapacityError, True),
        ]
        for status, exc_cls, retryable in cases:
            with self.subTest(status=status):
                self.stub.routes.clear()
                self.stub.text("GET", "/v1/executions/nope",
                               "plain text error body", status=status)
                with self.assertRaises(exc_cls) as ctx:
                    self.client.get_execution("nope")
                self.assertEqual(ctx.exception.status, status)
                self.assertEqual(ctx.exception.message, "plain text error body")
                self.assertEqual(ctx.exception.retryable, retryable)

    def test_error_mapping_408_timeout(self):
        self.stub.text("GET", "/v1/executions/nope",
                       "execution timed out", status=408)
        with self.assertRaises(TimeoutError) as ctx:
            self.client.get_execution("nope")
        self.assertEqual(ctx.exception.status, 408)

    def test_error_mapping_500_server_error(self):
        self.stub.text("GET", "/v1/executions/nope",
                       "resource limits could not be applied", status=500)
        with self.assertRaises(ServerError):
            self.client.get_execution("nope")

    def test_error_from_status_parses_json_envelope(self):
        err = error_from_status(
            400,
            json.dumps({"code": "invalid_request", "message": "bad limits",
                        "retryable": False}),
        )
        self.assertIsInstance(err, InvalidRequestError)
        self.assertEqual(err.code, "invalid_request")
        self.assertEqual(err.message, "bad limits")

    def test_error_from_status_unknown_status(self):
        err = error_from_status(418, "teapot")
        self.assertIsInstance(err, CortexEnvError)
        self.assertEqual(err.status, 418)

    # -- job status / polling -----------------------------------------------------

    def test_get_execution_completed_and_failed(self):
        self.stub.json("GET", f"/v1/executions/{JOB_ID}",
                       {"status": "completed", "result": _result_body()})
        status = self.client.get_execution(JOB_ID)
        self.assertEqual(status.status, "completed")
        self.assertTrue(status.is_terminal)
        self.assertEqual(status.result.stdout, "hello\n")

        self.stub.routes.clear()
        self.stub.json("GET", f"/v1/executions/{JOB_ID}",
                       {"status": "failed", "error": "execution timed out"})
        status = self.client.get_execution(JOB_ID)
        self.assertEqual(status.status, "failed")
        self.assertEqual(status.error, "execution timed out")
        self.assertTrue(status.is_terminal)

    def test_wait_for_polls_until_completed(self):
        calls = {"n": 0}

        def handler(req):
            calls["n"] += 1
            if calls["n"] < 3:
                return 200, "application/json", json.dumps(
                    {"status": "running"}).encode()
            return 200, "application/json", json.dumps(
                {"status": "completed", "result": _result_body()}).encode()

        self.stub.add("GET", f"/v1/executions/{JOB_ID}", handler)
        status = self.client.wait_for(JOB_ID, poll_interval=0.01)
        self.assertEqual(status.status, "completed")
        self.assertEqual(calls["n"], 3)

    def test_wait_for_timeout_raises(self):
        self.stub.json("GET", f"/v1/executions/{JOB_ID}",
                       {"status": "running"})
        with self.assertRaises(TimeoutError):
            self.client.wait_for(JOB_ID, poll_interval=0.01, timeout=0.05)

    # -- list / cancel / delete ---------------------------------------------------

    def test_list_executions_pagination(self):
        seen_queries = []

        def handler(req):
            seen_queries.append(req["query"])
            if "cursor=abc" in req["query"]:
                return 200, "application/json", json.dumps(
                    {"jobs": [_job_record()], "next_cursor": None}).encode()
            return 200, "application/json", json.dumps(
                {"jobs": [_job_record()], "next_cursor": "abc"}).encode()

        self.stub.add("GET", "/v1/executions", handler)
        page1 = self.client.list_executions(limit=20)
        self.assertEqual(len(page1.jobs), 1)
        self.assertEqual(page1.next_cursor, "abc")
        self.assertEqual(page1.jobs[0].state, "completed")
        self.assertTrue(page1.jobs[0].is_terminal)
        page2 = self.client.list_executions(limit=20, cursor=page1.next_cursor)
        self.assertIsNone(page2.next_cursor)
        self.assertIn("limit=20", seen_queries[0])
        self.assertIn("cursor=abc", seen_queries[1])

    def test_cancel_execution_returns_job_record(self):
        self.stub.json("POST", f"/v1/executions/{JOB_ID}/cancel",
                       _job_record(state="cancelled"))
        record = self.client.cancel_execution(JOB_ID)
        self.assertEqual(record.state, "cancelled")
        self.assertTrue(is_terminal(record.state))

    def test_delete_execution_204(self):
        self.stub.add("DELETE", f"/v1/executions/{JOB_ID}",
                      lambda req: (204, "text/plain", b""))
        self.assertIsNone(self.client.delete_execution(JOB_ID))

    def test_delete_execution_sends_approval_id(self):
        def handler(req):
            self.assertEqual(req["headers"].get("x-approval-id"), APPROVAL_ID)
            return 204, "text/plain", b""

        self.stub.add("DELETE", f"/v1/executions/{JOB_ID}", handler)
        self.client.delete_execution(JOB_ID, approval_id=APPROVAL_ID)

    # -- artifacts ------------------------------------------------------------------

    def test_upload_artifact_headers_and_manifest(self):
        manifest = {
            "path": "report.csv",
            "media_type": "text/csv",
            "size_bytes": 5,
            "sha256": SHA256,
        }
        self.stub.json(
            "POST", f"/v1/executions/{JOB_ID}/artifacts", manifest, status=201
        )
        entry = self.client.upload_artifact(
            JOB_ID, "report.csv", "text/csv", b"a,b\n1,2"
        )
        self.assertEqual(entry.sha256, SHA256)
        self.assertEqual(entry.size_bytes, 5)
        req = self.stub.requests[0]
        self.assertEqual(req["headers"]["x-artifact-name"], "report.csv")
        self.assertEqual(req["headers"]["content-type"], "text/csv")
        self.assertEqual(req["body"], b"a,b\n1,2")

    def test_download_artifact_bytes_and_media_type(self):
        self.stub.add(
            "GET", f"/v1/artifacts/{SHA256}",
            lambda req: (200, "text/csv", b"a,b\n1,2"),
        )
        data, media_type = self.client.download_artifact(SHA256)
        self.assertEqual(data, b"a,b\n1,2")
        self.assertEqual(media_type, "text/csv")

    # -- audit / approvals -----------------------------------------------------------

    def test_list_audit_numeric_cursor(self):
        self.stub.json("GET", "/v1/audit", {
            "events": [{
                "seq": 7, "ts": "2026-12-09T10:00:00Z", "actor": "alice",
                "org": None, "event": "execution.completed", "job_id": JOB_ID,
                "artifact": None, "detail": None,
                "prev_hash": "00", "hash": "ff",
            }],
            "next_cursor": 8,
        })
        page = self.client.list_audit(limit=20)
        self.assertEqual(len(page.events), 1)
        self.assertEqual(page.events[0].seq, 7)
        self.assertEqual(page.next_cursor, 8)
        self.client.list_audit(limit=5, cursor=8)
        self.assertIn("cursor=8", self.stub.requests[-1]["query"])

    def test_approvals_crud(self):
        self.stub.json("POST", "/v1/approvals", _approval(), status=201)
        record = self.client.create_approval(
            "delete_job", JOB_ID, "cleanup", job_id=JOB_ID
        )
        self.assertEqual(record.id, APPROVAL_ID)
        self.assertEqual(record.action, "delete_job")
        self.assertEqual(record.status, "pending")
        body = json.loads(self.stub.requests[0]["body"])
        self.assertEqual(body["action"], "delete_job")
        self.assertEqual(body["job_id"], JOB_ID)

        self.stub.routes.clear()
        self.stub.json("GET", "/v1/approvals",
                       {"approvals": [_approval()]})
        records = self.client.list_approvals()
        self.assertEqual(len(records), 1)

        self.stub.routes.clear()
        self.stub.json("GET", f"/v1/approvals/{APPROVAL_ID}", _approval())
        self.assertEqual(
            self.client.get_approval(APPROVAL_ID).id, APPROVAL_ID
        )

        self.stub.routes.clear()
        self.stub.json(
            "POST", f"/v1/approvals/{APPROVAL_ID}/approve",
            _approval(status="approved"),
        )
        self.assertEqual(
            self.client.approve_approval(APPROVAL_ID).status, "approved"
        )

        self.stub.routes.clear()
        self.stub.json(
            "POST", f"/v1/approvals/{APPROVAL_ID}/deny",
            _approval(status="denied"),
        )
        self.assertEqual(
            self.client.deny_approval(APPROVAL_ID).status, "denied"
        )

    # -- health / metrics / stream url -------------------------------------------------

    def test_health_ok_and_failure(self):
        self.stub.text("GET", "/health", "ok")
        self.assertTrue(self.client.health())
        self.stub.routes.clear()
        self.stub.text("GET", "/health", "boom", status=500)
        self.assertFalse(self.client.health())

    def test_health_false_when_unreachable(self):
        dead = CortexEnvClient("http://127.0.0.1:1", timeout=1.0)
        self.assertFalse(dead.health())

    def test_metrics_text(self):
        self.stub.text("GET", "/metrics", "# HELP x\ncortexenv_api_requests_total 3\n")
        self.assertIn("cortexenv_api_requests_total 3",
                      self.client.metrics_text())

    def test_stream_url_scheme_conversion(self):
        self.assertEqual(
            CortexEnvClient("http://127.0.0.1:8080").stream_url(JOB_ID),
            f"ws://127.0.0.1:8080/v1/stream?id={JOB_ID}",
        )
        self.assertEqual(
            CortexEnvClient("https://example.test:8443/").stream_url(JOB_ID),
            f"wss://example.test:8443/v1/stream?id={JOB_ID}",
        )

    def test_stream_url_appends_token_when_auth_configured(self):
        # Phase 18: the WS handshake cannot carry headers, so the
        # credential travels as ?token= (api_key wins over jwt).
        self.assertEqual(
            CortexEnvClient("http://127.0.0.1:8080", api_key="secret-key").stream_url(JOB_ID),
            f"ws://127.0.0.1:8080/v1/stream?id={JOB_ID}&token=secret-key",
        )
        self.assertEqual(
            CortexEnvClient("http://127.0.0.1:8080", jwt="jwt-token").stream_url(JOB_ID),
            f"ws://127.0.0.1:8080/v1/stream?id={JOB_ID}&token=jwt-token",
        )
        self.assertEqual(
            CortexEnvClient("http://127.0.0.1:8080", api_key="k", jwt="j").stream_url(JOB_ID),
            f"ws://127.0.0.1:8080/v1/stream?id={JOB_ID}&token=k",
        )


@unittest.skipUnless(
    os.environ.get("CORTEXENV_TEST_BASE_URL"),
    "live smoke test needs CORTEXENV_TEST_BASE_URL",
)
class LiveSmokeTest(unittest.TestCase):
    """Optional smoke test against a real server (never required)."""

    def test_live_health_and_sync_execute(self):
        client = CortexEnvClient(
            os.environ["CORTEXENV_TEST_BASE_URL"],
            api_key=os.environ.get("CORTEXENV_TEST_API_KEY"),
            timeout=60.0,
        )
        self.assertTrue(client.health())
        result = client.execute("print('smoke')")
        self.assertEqual(result.stdout.strip(), "smoke")
        self.assertFalse(result.timed_out)


if __name__ == "__main__":
    unittest.main()
