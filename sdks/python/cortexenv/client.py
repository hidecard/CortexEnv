"""Synchronous Python client for the CortexEnv Execution API v1.

Stdlib only (``urllib``). Mirrors ``web/src/api/client.ts``.

Auth: ``X-Api-Key`` header OR ``Authorization: Bearer <JWT>``. Credentials
are only ever placed in request headers — this module never logs them (or
any request/response content).

Notes verified against ``crates/sandbox-api/src/lib.rs``:
- ``POST /v1/execute`` returns the bare ``ExecutionResult`` (not the
  ``ExecutionResultV1`` envelope the OpenAPI file claims) and does NOT
  honor ``Idempotency-Key`` — only ``POST /v1/execute/async`` does.
- ``POST /v1/execute/async`` returns 202 with the BARE UUID as the JSON
  body, not an object.
- Error responses are plain-text bodies with an HTTP status.
- ``GET /v1/executions/:id`` returns a ``JobStatus`` (running /
  completed / failed), not a ``JobRecord``.
- ``DELETE /v1/executions/:id`` returns 204 and only works for terminal
  jobs (otherwise 409). When ``CORTEXENV_REQUIRE_DELETE_APPROVAL`` is
  set server-side, pass ``approval_id`` (``X-Approval-Id`` header).
- ``GET /v1/stream`` is a WebSocket that sends a ``JobStatus`` JSON
  every 100 ms until terminal. ``urllib`` cannot speak WebSocket, so
  this SDK provides :meth:`stream_url` (build the ws/wss URL for your
  own WebSocket client — it appends ``?token=`` when a credential is
  configured, since a handshake cannot carry auth headers) and
  :meth:`wait_for` (HTTP polling fallback).
"""

from __future__ import annotations

import json
import socket
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

from . import errors
from .errors import CortexEnvError, NetworkError, TimeoutError
from .types import (
    ApprovalListResponse,
    ApprovalRecord,
    ArtifactManifestEntry,
    ArtifactRequest,
    AuditListResponse,
    ExecutionResult,
    JobRecord,
    JobStatus,
    ListResponse,
    ResourceLimits,
    build_execution_request,
)

__all__ = ["CortexEnvClient"]


class CortexEnvClient:
    """Client for one CortexEnv node.

    Args:
        base_url: e.g. ``"http://127.0.0.1:8080"``. A trailing slash is
            stripped. An empty string means same-origin relative paths
            (only useful behind a reverse proxy; ``stream_url`` then
            falls back to ``http://127.0.0.1:8080`` like the web client).
        api_key: API key sent as ``X-Api-Key``. Takes precedence over
            ``jwt`` when both are given (only one auth header is sent).
        jwt: JWT sent as ``Authorization: Bearer <jwt>``.
        timeout: default socket timeout in seconds for each request
            (30.0, matching the web client's ``FETCH_TIMEOUT_MS``).
    """

    def __init__(
        self,
        base_url: str,
        *,
        api_key: str | None = None,
        jwt: str | None = None,
        timeout: float = 30.0,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.api_key = api_key
        self.jwt = jwt
        self.timeout = timeout

    # -- internals ---------------------------------------------------------

    def _headers(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        headers: dict[str, str] = dict(extra or {})
        if self.api_key:
            headers["X-Api-Key"] = self.api_key
        elif self.jwt:
            headers["Authorization"] = f"Bearer {self.jwt}"
        return headers

    def _request(
        self,
        method: str,
        path: str,
        *,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
    ) -> tuple[int, bytes, dict[str, str]]:
        """One raw HTTP round-trip.

        Returns ``(status, body_bytes, headers)``. Raises typed
        :class:`~cortexenv.errors.CortexEnvError` on HTTP error status,
        :class:`~cortexenv.errors.TimeoutError` on socket timeout, and
        :class:`~cortexenv.errors.NetworkError` when the server cannot
        be reached at all.
        """
        url = f"{self.base_url}{path}"
        request = urllib.request.Request(
            url,
            data=body,
            headers=self._headers(headers),
            method=method,
        )
        try:
            with urllib.request.urlopen(
                request, timeout=self.timeout if timeout is None else timeout
            ) as response:
                raw_headers = {k.lower(): v for k, v in response.headers.items()}
                return response.status, response.read(), raw_headers
        except urllib.error.HTTPError as exc:
            body_text = exc.read().decode("utf-8", "replace")
            raise errors.error_from_status(exc.code, body_text) from None
        except socket.timeout as exc:  # socket.timeout is builtin TimeoutError
            raise TimeoutError(
                "The request timed out.", retryable=True
            ) from exc
        except urllib.error.URLError as exc:
            raise NetworkError(
                f"Could not reach the CortexEnv server at {self.base_url}: "
                f"{exc.reason}"
            ) from exc
        except OSError as exc:
            raise NetworkError(
                f"Could not reach the CortexEnv server at {self.base_url}: {exc}"
            ) from exc

    def _json(
        self,
        method: str,
        path: str,
        *,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
        timeout: float | None = None,
    ) -> Any:
        status, raw, _ = self._request(
            method, path, body=body, headers=headers, timeout=timeout
        )
        if status == 204 or not raw:
            return None
        try:
            return json.loads(raw.decode("utf-8"))
        except ValueError as exc:
            raise CortexEnvError(
                f"Server returned non-JSON body (status {status}).",
                status=status,
            ) from exc

    def _json_body(self, payload: dict[str, Any]) -> tuple[bytes, dict[str, str]]:
        return (
            json.dumps(payload).encode("utf-8"),
            {"Content-Type": "application/json"},
        )

    # -- health / metrics --------------------------------------------------

    def health(self) -> bool:
        """GET /health — public; True when the body is the literal text
        ``"ok"``. Returns False (never raises) on any failure, like the
        web client."""
        try:
            status, raw, _ = self._request("GET", "/health")
            return status == 200 and raw.decode("utf-8", "replace").strip() == "ok"
        except CortexEnvError:
            return False

    def metrics_text(self) -> str:
        """GET /metrics — Operator role or above; Prometheus text."""
        _, raw, _ = self._request("GET", "/metrics")
        return raw.decode("utf-8", "replace")

    # -- executions ---------------------------------------------------------

    def execute(
        self,
        code: str,
        *,
        runtime: str = "python",
        mode: str = "analyze",
        limits: ResourceLimits | None = None,
        network: str = "deny",
        artifacts: list[ArtifactRequest] | None = None,
        request_id: str | None = None,
        timeout: float | None = None,
        profile: str = "standard",
    ) -> ExecutionResult:
        """POST /v1/execute — run synchronously, return ``ExecutionResult``.

        ``timeout`` here is the *client-side* HTTP timeout (seconds); the
        execution deadline is ``limits.timeout_ms``. Note: the sync
        endpoint does NOT honor ``Idempotency-Key`` — use
        :meth:`execute_async` for idempotent submissions.
        """
        payload = build_execution_request(
            code,
            runtime=runtime,
            mode=mode,
            limits=limits,
            network=network,
            artifacts=artifacts,
            request_id=request_id,
            profile=profile,
        )
        body, headers = self._json_body(payload)
        data = self._json("POST", "/v1/execute", body=body, headers=headers,
                          timeout=timeout)
        return ExecutionResult.from_dict(data)

    def execute_async(
        self,
        code: str,
        *,
        runtime: str = "python",
        mode: str = "analyze",
        limits: ResourceLimits | None = None,
        network: str = "deny",
        artifacts: list[ArtifactRequest] | None = None,
        request_id: str | None = None,
        idempotency_key: str | None = None,
        timeout: float | None = None,
        profile: str = "standard",
    ) -> str:
        """POST /v1/execute/async — queue a job, return its job id.

        The server answers 202 with the BARE UUID as the JSON body.
        ``Idempotency-Key`` is honored here: same key + same request
        returns the same job id (202); same key + different request
        returns 409.
        """
        payload = build_execution_request(
            code,
            runtime=runtime,
            mode=mode,
            limits=limits,
            network=network,
            artifacts=artifacts,
            request_id=request_id,
            profile=profile,
        )
        body, headers = self._json_body(payload)
        if idempotency_key:
            headers["Idempotency-Key"] = idempotency_key
        data = self._json(
            "POST", "/v1/execute/async", body=body, headers=headers,
            timeout=timeout,
        )
        if isinstance(data, str):
            return data
        if isinstance(data, dict) and isinstance(data.get("id"), str):
            return data["id"]
        raise CortexEnvError(
            f"Unexpected async response: {data!r}", status=202
        )

    def get_execution(self, job_id: str) -> JobStatus:
        """GET /v1/executions/:id — current ``JobStatus`` for one job."""
        data = self._json(
            "GET", f"/v1/executions/{urllib.parse.quote(job_id, safe='')}"
        )
        return JobStatus.from_dict(data)

    def list_executions(
        self, limit: int = 20, cursor: str | None = None
    ) -> ListResponse:
        """GET /v1/executions?limit=&cursor= — newest-first, paginated.

        Operators list all jobs; other principals list only their own.
        Pass the returned ``next_cursor`` back as ``cursor`` for the
        next page (``None`` means no more pages).
        """
        query = {"limit": str(limit)}
        if cursor:
            query["cursor"] = cursor
        data = self._json(
            "GET", "/v1/executions?" + urllib.parse.urlencode(query)
        )
        return ListResponse.from_dict(data)

    def cancel_execution(self, job_id: str) -> JobRecord:
        """POST /v1/executions/:id/cancel — returns the updated record.

        For a running job the server returns the current record; the
        worker finalizes it to ``cancelled``. Cancelling a terminal job
        is a 409.
        """
        data = self._json(
            "POST",
            f"/v1/executions/{urllib.parse.quote(job_id, safe='')}/cancel",
        )
        return JobRecord.from_dict(data)

    def delete_execution(
        self, job_id: str, *, approval_id: str | None = None
    ) -> None:
        """DELETE /v1/executions/:id — 204 on success, terminal jobs only.

        ``approval_id`` sends the ``X-Approval-Id`` header, required
        when the server has ``CORTEXENV_REQUIRE_DELETE_APPROVAL`` set.
        """
        headers: dict[str, str] = {}
        if approval_id:
            headers["X-Approval-Id"] = approval_id
        self._request(
            "DELETE",
            f"/v1/executions/{urllib.parse.quote(job_id, safe='')}",
            headers=headers,
        )

    # -- artifacts -----------------------------------------------------------

    def upload_artifact(
        self, job_id: str, name: str, media_type: str, data: bytes
    ) -> ArtifactManifestEntry:
        """POST /v1/executions/:id/artifacts — upload raw bytes.

        Developer role required. Sends the raw bytes with the
        ``X-Artifact-Name`` header and ``Content-Type: <media_type>``.
        Returns the manifest entry (201). ``data`` is ``bytes``.
        """
        status, raw, _ = self._request(
            "POST",
            f"/v1/executions/{urllib.parse.quote(job_id, safe='')}/artifacts",
            body=data,
            headers={"X-Artifact-Name": name, "Content-Type": media_type},
        )
        _ = status  # 201 on success; errors raise in _request
        return ArtifactManifestEntry.from_dict(
            json.loads(raw.decode("utf-8"))
        )

    def download_artifact(self, sha256: str) -> tuple[bytes, str]:
        """GET /v1/artifacts/:sha256 — returns ``(bytes, media_type)``."""
        _, raw, headers = self._request(
            "GET", f"/v1/artifacts/{urllib.parse.quote(sha256, safe='')}"
        )
        media_type = headers.get("content-type", "application/octet-stream")
        return raw, media_type

    # -- audit ---------------------------------------------------------------

    def list_audit(
        self, limit: int = 20, cursor: int | None = None
    ) -> AuditListResponse:
        """GET /v1/audit?limit=&cursor= — Administrator role only.

        ``cursor`` is the numeric audit sequence (``next_cursor`` from
        the previous page).
        """
        query = {"limit": str(limit)}
        if cursor is not None:
            query["cursor"] = str(cursor)
        data = self._json("GET", "/v1/audit?" + urllib.parse.urlencode(query))
        return AuditListResponse.from_dict(data)

    # -- approvals -----------------------------------------------------------

    def create_approval(
        self,
        action: str,
        target: str,
        reason: str,
        *,
        job_id: str | None = None,
        expires_in_secs: int | None = None,
    ) -> ApprovalRecord:
        """POST /v1/approvals — request approval for a destructive action.

        Returns the pending record (201). Approvals expire (default
        15 minutes server-side) and are single-use.
        """
        payload: dict[str, Any] = {
            "action": action,
            "job_id": job_id,
            "target": target,
            "reason": reason,
            "expires_in_secs": expires_in_secs,
        }
        body, headers = self._json_body(payload)
        data = self._json("POST", "/v1/approvals", body=body, headers=headers)
        return ApprovalRecord.from_dict(data)

    def list_approvals(self) -> list[ApprovalRecord]:
        """GET /v1/approvals — approvals visible to this account."""
        data = self._json("GET", "/v1/approvals")
        return list(ApprovalListResponse.from_dict(data).approvals)

    def get_approval(self, approval_id: str) -> ApprovalRecord:
        """GET /v1/approvals/:id — one approval record."""
        data = self._json(
            "GET", f"/v1/approvals/{urllib.parse.quote(approval_id, safe='')}"
        )
        return ApprovalRecord.from_dict(data)

    def approve_approval(self, approval_id: str) -> ApprovalRecord:
        """POST /v1/approvals/:id/approve."""
        body, headers = self._json_body({})
        data = self._json(
            "POST",
            f"/v1/approvals/{urllib.parse.quote(approval_id, safe='')}/approve",
            body=body,
            headers=headers,
        )
        return ApprovalRecord.from_dict(data)

    def deny_approval(self, approval_id: str) -> ApprovalRecord:
        """POST /v1/approvals/:id/deny."""
        body, headers = self._json_body({})
        data = self._json(
            "POST",
            f"/v1/approvals/{urllib.parse.quote(approval_id, safe='')}/deny",
            body=body,
            headers=headers,
        )
        return ApprovalRecord.from_dict(data)

    # -- streaming / polling -------------------------------------------------

    def stream_url(self, job_id: str) -> str:
        """WebSocket URL for GET /v1/stream?id=... (ws:// or wss://).

        Same conversion as the web client: http -> ws, https -> wss.
        When the client holds a credential it is appended as a
        ``?token=`` query parameter (Phase 18, same as the web
        client): a WebSocket handshake cannot carry auth headers, so
        the server accepts the same API-key/JWT credential in the
        query string and validates it through the same path as header
        auth. The server never logs the query string (path only), but
        the token is in the URL — never log or share it.
        """
        base = self.base_url or "http://127.0.0.1:8080"
        parsed = urllib.parse.urlparse(base)
        scheme = "wss" if parsed.scheme == "https" else "ws"
        netloc = parsed.netloc or parsed.path
        params = {"id": job_id}
        credential = self.api_key or self.jwt
        if credential:
            params["token"] = credential
        query = urllib.parse.urlencode(params)
        return urllib.parse.urlunparse((scheme, netloc, "/v1/stream", "", query, ""))

    def wait_for(
        self,
        job_id: str,
        *,
        poll_interval: float = 1.0,
        timeout: float | None = None,
    ) -> JobStatus:
        """Poll GET /v1/executions/:id until the job is terminal.

        Returns the terminal ``JobStatus`` (``completed`` with
        ``result`` or ``failed`` with ``error``). Raises
        :class:`~cortexenv.errors.TimeoutError` if ``timeout`` seconds
        elapse first (the job keeps running server-side), and
        ``NotFoundError`` if the job is not visible to this principal.
        """
        deadline = None if timeout is None else time.monotonic() + timeout
        while True:
            status = self.get_execution(job_id)
            if status.is_terminal:
                return status
            if deadline is not None and time.monotonic() >= deadline:
                raise TimeoutError(
                    f"Timed out waiting for execution {job_id}.",
                    retryable=True,
                )
            sleep_for = poll_interval
            if deadline is not None:
                sleep_for = min(sleep_for, max(0.0, deadline - time.monotonic()))
            if sleep_for > 0:
                time.sleep(sleep_for)
