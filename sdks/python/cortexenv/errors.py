"""Typed errors for the CortexEnv API v1 client.

Mirrors ``web/src/api/errors.ts``: the server's handlers return
``(StatusCode, String)`` — plain-text bodies with an HTTP status — NOT a
JSON ErrorEnvelope. The envelope object only appears inside
``ExecutionResultV1.error``. ``error_from_status`` therefore accepts a
plain-text body, and also tolerates a JSON envelope if one ever shows up
(the web client does the same).
"""

from __future__ import annotations

__all__ = [
    "CortexEnvError",
    "InvalidRequestError",
    "UnauthorizedError",
    "ForbiddenError",
    "NotFoundError",
    "ConflictError",
    "RateLimitedError",
    "CapacityError",
    "TimeoutError",
    "ServerError",
    "NetworkError",
    "error_from_status",
]


class CortexEnvError(Exception):
    """Base error for all CortexEnv API failures.

    Attributes:
        status: HTTP status code, or ``None`` for client-side failures
            (network / timeout) where no response was received.
        code: machine-readable error code from an ErrorEnvelope, if the
            server sent one; otherwise ``None``.
        message: human-readable message (the raw server text for HTTP
            errors, never a headline translation).
        retryable: whether retrying the same request later may succeed.
    """

    def __init__(
        self,
        message: str,
        *,
        status: int | None = None,
        code: str | None = None,
        retryable: bool = False,
    ) -> None:
        super().__init__(message)
        self.message = message
        self.status = status
        self.code = code
        self.retryable = retryable

    def __str__(self) -> str:  # pragma: no cover - trivial
        if self.status is not None:
            return f"[{self.status}] {self.message}"
        return self.message


class InvalidRequestError(CortexEnvError):
    """400 — request validation failed (bad shape, limits, or an
    unsupported v1 field such as ``runtime_version`` / ``workspace`` /
    ``target: remote``)."""


class UnauthorizedError(CortexEnvError):
    """401 — missing, rejected, or expired credential."""


class ForbiddenError(CortexEnvError):
    """403 — the principal's role does not allow this operation
    (e.g. audit without Administrator, metrics without Operator)."""


class NotFoundError(CortexEnvError):
    """404 — the job / artifact / approval is not visible to this
    principal (the server deliberately does not distinguish "missing"
    from "not yours")."""


class ConflictError(CortexEnvError):
    """409 — idempotency key reused with a different request, execution
    ID already exists, or an illegal job transition (e.g. deleting a
    non-terminal job, cancelling a finished job)."""


class RateLimitedError(CortexEnvError):
    """429 — request or principal quota exhausted. Retryable."""

    def __init__(self, message: str, **kwargs) -> None:
        kwargs.setdefault("retryable", True)
        super().__init__(message, **kwargs)


class CapacityError(CortexEnvError):
    """503 — no free execution slot / job queue full. Retryable."""

    def __init__(self, message: str, **kwargs) -> None:
        kwargs.setdefault("retryable", True)
        super().__init__(message, **kwargs)


class TimeoutError(CortexEnvError):
    """408 — the server reports the execution timed out
    (``SandboxError::Timeout`` in ``crates/sandbox-api/src/lib.rs``,
    ``client_safe_error``). Also raised client-side when the HTTP
    request itself exceeds the configured socket timeout; in that case
    ``status`` is ``None`` and the job may still be running server-side.
    """


class ServerError(CortexEnvError):
    """5xx (other than 503) — the server had a problem; nothing was run."""


class NetworkError(CortexEnvError):
    """Client-side transport failure: could not reach the server at all
    (connection refused, DNS failure, ...). Retryable."""

    def __init__(self, message: str, **kwargs) -> None:
        kwargs.setdefault("retryable", True)
        super().__init__(message, **kwargs)


_STATUS_TO_ERROR: dict[int, type[CortexEnvError]] = {
    400: InvalidRequestError,
    401: UnauthorizedError,
    403: ForbiddenError,
    404: NotFoundError,
    409: ConflictError,
    429: RateLimitedError,
    503: CapacityError,
    408: TimeoutError,
}


def error_from_status(status: int, body_text: str) -> CortexEnvError:
    """Map an HTTP status + raw body to a typed error.

    Mirrors ``errorFromStatus`` in ``web/src/api/errors.ts``: the body is
    usually plain text; if it happens to parse as a JSON object with
    ``code`` / ``message`` / ``retryable`` fields it is treated as an
    ErrorEnvelope.
    """
    code: str | None = None
    server_message: str | None = None
    retryable = False
    retryable_present = False
    text = (body_text or "").strip()
    if text:
        try:
            import json

            parsed = json.loads(text)
            if isinstance(parsed, dict):
                if isinstance(parsed.get("code"), str):
                    code = parsed["code"]
                if isinstance(parsed.get("message"), str):
                    server_message = parsed["message"]
                if isinstance(parsed.get("retryable"), bool):
                    retryable = parsed["retryable"]
                    retryable_present = True
            elif isinstance(parsed, str):
                server_message = parsed
        except ValueError:
            server_message = text
    message = server_message or text or f"Unexpected response ({status})."
    # 429/503 are retryable unless the envelope explicitly says otherwise.
    if not retryable_present and status in (429, 503):
        retryable = True

    cls = _STATUS_TO_ERROR.get(status)
    if cls is not None:
        return cls(message, status=status, code=code, retryable=retryable)
    if status >= 500:
        return ServerError(message, status=status, code=code, retryable=False)
    return CortexEnvError(message, status=status, code=code, retryable=retryable)
