"""Wire types for the CortexEnv API v1.

Source of truth: ``docs/openapi-v1.yaml``,
``web/src/api/types.ts``, and ``crates/sandbox-api/src/lib.rs``
(``JobStatus`` / ``JobRecord``) plus
``crates/sandbox-common/src/contract/`` (validation ranges).

Two facts the code establishes that differ from the OpenAPI prose:
1. ``POST /v1/execute`` (sync) returns the bare ``ExecutionResult``
   (``Json<ExecutionResult>`` in ``lib.rs``), NOT the
   ``ExecutionResultV1`` envelope the OpenAPI file claims.
2. Non-empty artifact *requests* are NOT rejected by the server:
   ``ExecutionRequest::validate`` allows up to 16, validating each
   path / media type (see ``ArtifactRequest.validate`` below, which
   mirrors the server rules). The sync handler even stages artifact
   collection when a durable store exists. The OpenAPI description
   saying they are rejected is stale.
"""

from __future__ import annotations

import uuid
from dataclasses import dataclass, field
from typing import Any

__all__ = [
    "DEFAULT_TIMEOUT_MS",
    "DEFAULT_CPU_QUOTA_MILLIS",
    "DEFAULT_MEMORY_BYTES",
    "DEFAULT_PROCESS_COUNT",
    "DEFAULT_FILE_DESCRIPTORS",
    "DEFAULT_OUTPUT_BYTES",
    "MAX_CODE_BYTES",
    "MAX_ARTIFACTS",
    "RUNTIMES",
    "NETWORK_POLICIES",
    "MODES",
    "PROFILES",
    "JOB_STATES",
    "TERMINAL_STATES",
    "DESTRUCTIVE_ACTIONS",
    "APPROVAL_STATUSES",
    "is_terminal",
    "ResourceLimits",
    "ArtifactRequest",
    "ExecutionRequest",
    "build_execution_request",
    "ErrorEnvelope",
    "ExecutionResult",
    "ExecutionResultV1",
    "JobStatus",
    "JobRecord",
    "ArtifactManifestEntry",
    "AuditEvent",
    "ApprovalRecord",
    "ListResponse",
    "AuditListResponse",
    "ApprovalListResponse",
]

# -- defaults (DEFAULT_LIMITS in web/src/api/types.ts) --------------------
DEFAULT_TIMEOUT_MS = 60_000
DEFAULT_CPU_QUOTA_MILLIS = 1_000
DEFAULT_MEMORY_BYTES = 256 * 1024 * 1024
DEFAULT_PROCESS_COUNT = 32
DEFAULT_FILE_DESCRIPTORS = 64
DEFAULT_OUTPUT_BYTES = 1024 * 1024

MAX_CODE_BYTES = 16 * 1024 * 1024
MAX_ARTIFACTS = 16  # ArtifactRequest::MAX_ARTIFACTS

RUNTIMES = frozenset({"wasm", "javascript", "python", "shell", "typescript", "r", "julia", "c", "cpp", "go", "rust"})
# Wire form: "deny" | "loopback" are unit variants. "allowlist" is NOT a
# plain string on the wire — it serializes as {"allowlist": [...]} — so
# this SDK only accepts the two string forms (see README).
NETWORK_POLICIES = frozenset({"deny", "loopback"})
MODES = frozenset({"analyze", "script"})
# Execution profile presets (Phase 29): ml_cpu/ml_gpu fill in larger
# resource defaults; ml_gpu requires a GPU device on the host.
PROFILES = frozenset({"standard", "ml_cpu", "ml_gpu"})

JOB_STATES = frozenset(
    {
        "queued",
        "starting",
        "running",
        "completed",
        "failed",
        "timed_out",
        "cancelled",
        "expired",
    }
)

TERMINAL_STATES = frozenset(
    {"completed", "failed", "timed_out", "cancelled", "expired"}
)


def is_terminal(state: str) -> bool:
    """True when a job in ``state`` will not change again."""
    return state in TERMINAL_STATES


DESTRUCTIVE_ACTIONS = frozenset(
    {
        "delete_job",
        "delete_artifact",
        "export_data",
        "overwrite_workspace_file",
        "run_outside_sandbox",
        "finalize_result",
    }
)

APPROVAL_STATUSES = frozenset({"pending", "approved", "denied", "expired"})


# -- request types ---------------------------------------------------------


@dataclass(frozen=True)
class ResourceLimits:
    """Per-execution resource ceilings (``ResourceLimits`` in the contract).

    Defaults are ``DEFAULT_LIMITS`` from the web client. Ranges are
    enforced client-side to match ``ResourceLimits::validate`` in
    ``crates/sandbox-common/src/lib.rs``.
    """

    timeout_ms: int = DEFAULT_TIMEOUT_MS
    cpu_quota_millis: int = DEFAULT_CPU_QUOTA_MILLIS
    memory_bytes: int = DEFAULT_MEMORY_BYTES
    process_count: int = DEFAULT_PROCESS_COUNT
    file_descriptors: int = DEFAULT_FILE_DESCRIPTORS
    output_bytes: int = DEFAULT_OUTPUT_BYTES

    def validate(self) -> None:
        if not 1 <= self.timeout_ms <= 300_000:
            raise ValueError("timeout_ms must be between 1 and 300000")
        if not 100 <= self.cpu_quota_millis <= 64_000:
            raise ValueError("cpu_quota_millis must be between 100 and 64000")
        if not 65_536 <= self.memory_bytes <= 8 * 1024 * 1024 * 1024:
            raise ValueError("memory_bytes is outside the supported range")
        if not 1 <= self.process_count <= 4096:
            raise ValueError("process_count must be between 1 and 4096")
        if not 1 <= self.file_descriptors <= 4096:
            raise ValueError("file_descriptors must be between 1 and 4096")
        if not 1 <= self.output_bytes <= 16 * 1024 * 1024:
            raise ValueError("output_bytes must be between 1 and 16777216")

    def to_dict(self) -> dict[str, int]:
        self.validate()
        return {
            "timeout_ms": self.timeout_ms,
            "cpu_quota_millis": self.cpu_quota_millis,
            "memory_bytes": self.memory_bytes,
            "process_count": self.process_count,
            "file_descriptors": self.file_descriptors,
            "output_bytes": self.output_bytes,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ResourceLimits":
        return cls(
            timeout_ms=data["timeout_ms"],
            cpu_quota_millis=data["cpu_quota_millis"],
            memory_bytes=data["memory_bytes"],
            process_count=data["process_count"],
            file_descriptors=data["file_descriptors"],
            output_bytes=data["output_bytes"],
        )


@dataclass(frozen=True)
class ArtifactRequest:
    """An output artifact the runtime should collect from the workspace.

    Validation mirrors ``ArtifactRequest::validate`` in
    ``crates/sandbox-common/src/contract/mod.rs``: relative path, no
    ``.`` / ``..`` / root components, no NUL or backslash, <= 256 chars;
    media type must look like ``type/subtype`` (<= 128 chars).
    """

    path: str
    media_type: str

    def validate(self) -> None:
        if not self.path or len(self.path) > 256:
            raise ValueError("artifact path must be non-empty and <= 256 characters")
        if "\x00" in self.path or "\\" in self.path:
            raise ValueError("artifact path must not contain NUL or backslash")
        if self.path.startswith("/"):
            raise ValueError("artifact path must be relative")
        # Mirrors Rust Path::components: only Normal components are allowed.
        if any(part in (".", "..") for part in self.path.split("/")):
            raise ValueError("artifact path must not contain `.` or `..` components")
        if (
            not self.media_type
            or len(self.media_type) > 128
            or "/" not in self.media_type
        ):
            raise ValueError("artifact media_type must look like `type/subtype`")

    def to_dict(self) -> dict[str, str]:
        self.validate()
        return {"path": self.path, "media_type": self.media_type}


@dataclass(frozen=True)
class ExecutionRequest:
    """The ``ExecutionRequestV1`` wire shape for POST /v1/execute(|/async)."""

    id: str
    runtime: str
    code: str
    resources: ResourceLimits = field(default_factory=ResourceLimits)
    mode: str = "analyze"
    network: str = "deny"
    artifacts: tuple[ArtifactRequest, ...] = ()
    profile: str = "standard"

    def validate(self) -> None:
        if self.runtime not in RUNTIMES:
            raise ValueError(f"runtime must be one of {sorted(RUNTIMES)}")
        if self.mode not in MODES:
            raise ValueError(f"mode must be one of {sorted(MODES)}")
        if self.profile not in PROFILES:
            raise ValueError(f"profile must be one of {sorted(PROFILES)}")
        if self.network not in NETWORK_POLICIES:
            raise ValueError(f"network must be one of {sorted(NETWORK_POLICIES)}")
        if not self.code or len(self.code.encode("utf-8")) > MAX_CODE_BYTES:
            raise ValueError("code must be non-empty and <= 16 MiB")
        if len(self.artifacts) > MAX_ARTIFACTS:
            raise ValueError(f"at most {MAX_ARTIFACTS} artifacts may be requested")
        self.resources.validate()
        for artifact in self.artifacts:
            artifact.validate()

    def to_dict(self) -> dict[str, Any]:
        self.validate()
        return {
            "schema_version": "v1",
            "id": self.id,
            "runtime": self.runtime,
            "runtime_version": None,
            "mode": self.mode,
            "entrypoint": None,
            "workspace": None,
            "code": self.code,
            "resources": self.resources.to_dict(),
            "network": self.network,
            "artifacts": [a.to_dict() for a in self.artifacts],
            "target": "local",
            "profile": self.profile,
        }


def build_execution_request(
    code: str,
    *,
    runtime: str = "python",
    mode: str = "analyze",
    limits: ResourceLimits | None = None,
    network: str = "deny",
    artifacts: list[ArtifactRequest] | None = None,
    request_id: str | None = None,
    profile: str = "standard",
) -> dict[str, Any]:
    """Build the JSON body for POST /v1/execute(|/async).

    Mirrors ``buildExecutionRequest`` in ``web/src/api/client.ts``: a fresh
    ``uuid4`` id per request, ``runtime_version`` / ``entrypoint`` /
    ``workspace`` null (non-null values are rejected by the server),
    ``target: "local"`` (``remote`` is rejected).
    """
    request = ExecutionRequest(
        id=request_id or str(uuid.uuid4()),
        runtime=runtime,
        code=code,
        resources=limits or ResourceLimits(),
        mode=mode,
        network=network,
        artifacts=tuple(artifacts or ()),
        profile=profile,
    )
    return request.to_dict()


# -- response types --------------------------------------------------------


@dataclass(frozen=True)
class ErrorEnvelope:
    code: str
    message: str
    retryable: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any] | None) -> "ErrorEnvelope | None":
        if data is None:
            return None
        return cls(
            code=data["code"], message=data["message"], retryable=data["retryable"]
        )


@dataclass(frozen=True)
class ArtifactManifestEntry:
    path: str
    media_type: str
    size_bytes: int
    sha256: str

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ArtifactManifestEntry":
        return cls(
            path=data["path"],
            media_type=data["media_type"],
            size_bytes=data["size_bytes"],
            sha256=data["sha256"],
        )


@dataclass(frozen=True)
class ExecutionResult:
    """The bare result returned by sync POST /v1/execute.

    NOTE: this is what the server actually returns (``Json<ExecutionResult>``
    in ``lib.rs``), even though the OpenAPI file documents an
    ``ExecutionResultV1`` envelope here.
    """

    id: str
    exit_code: int | None
    stdout: str
    stderr: str
    timed_out: bool
    duration_ms: int
    completed_at: str
    artifacts: tuple[ArtifactManifestEntry, ...] = ()

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ExecutionResult":
        return cls(
            id=data["id"],
            exit_code=data.get("exit_code"),
            stdout=data.get("stdout", ""),
            stderr=data.get("stderr", ""),
            timed_out=data.get("timed_out", False),
            duration_ms=data.get("duration_ms", 0),
            completed_at=data.get("completed_at", ""),
            artifacts=tuple(
                ArtifactManifestEntry.from_dict(a)
                for a in data.get("artifacts") or []
            ),
        )


@dataclass(frozen=True)
class ExecutionResultV1:
    """The versioned envelope (``ExecutionResultV1`` in the OpenAPI file).

    Kept for completeness: the error envelope only ever appears inside
    this shape, and async jobs surface their outcome as ``JobStatus``,
    not this envelope. The sync endpoint does NOT return this shape.
    """

    schema_version: str
    state: str
    result: ExecutionResult | None
    error: ErrorEnvelope | None
    artifacts: tuple[ArtifactManifestEntry, ...] = ()

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ExecutionResultV1":
        result = data.get("result")
        return cls(
            schema_version=data.get("schema_version", "v1"),
            state=data["state"],
            result=ExecutionResult.from_dict(result) if result else None,
            error=ErrorEnvelope.from_dict(data.get("error")),
            artifacts=tuple(
                ArtifactManifestEntry.from_dict(a)
                for a in data.get("artifacts") or []
            ),
        )


@dataclass(frozen=True)
class JobStatus:
    """GET /v1/executions/:id and WebSocket /v1/stream payload.

    ``status`` is ``"running"`` (covers queued/starting/running),
    ``"completed"`` (with ``result``), or ``"failed"`` (with ``error``).
    The server maps timed_out / cancelled / expired jobs to
    ``failed`` with the messages "execution timed out",
    "execution was cancelled", "execution expired". Since Phase 17 a
    non-zero exit is also ``failed`` ("execution exited with code N")
    and the failed shape keeps the ``result`` (exit code + stderr)
    when one exists, so callers can read the traceback from the
    single-job GET.
    """

    status: str
    result: ExecutionResult | None = None
    error: str | None = None

    @property
    def is_terminal(self) -> bool:
        return self.status in ("completed", "failed")

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "JobStatus":
        result = data.get("result")
        return cls(
            status=data["status"],
            result=ExecutionResult.from_dict(result) if result else None,
            error=data.get("error"),
        )


@dataclass(frozen=True)
class JobRecord:
    """One row of GET /v1/executions (list) / cancel responses."""

    id: str
    owner: str | None
    state: str
    request: dict[str, Any]
    result: ExecutionResult | None
    error: str | None
    attempts: int
    max_attempts: int
    idempotency_key: str | None
    cancel_requested: bool
    created_at: str
    updated_at: str
    started_at: str | None
    finished_at: str | None
    queue_wait_ms: int | None

    @property
    def is_terminal(self) -> bool:
        return is_terminal(self.state)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "JobRecord":
        result = data.get("result")
        return cls(
            id=data["id"],
            owner=data.get("owner"),
            state=data["state"],
            request=data.get("request") or {},
            result=ExecutionResult.from_dict(result) if result else None,
            error=data.get("error"),
            attempts=data.get("attempts", 0),
            max_attempts=data.get("max_attempts", 0),
            idempotency_key=data.get("idempotency_key"),
            cancel_requested=data.get("cancel_requested", False),
            created_at=data.get("created_at", ""),
            updated_at=data.get("updated_at", ""),
            started_at=data.get("started_at"),
            finished_at=data.get("finished_at"),
            queue_wait_ms=data.get("queue_wait_ms"),
        )


@dataclass(frozen=True)
class AuditEvent:
    seq: int
    ts: str
    actor: str
    org: str | None
    event: str
    job_id: str | None
    artifact: str | None
    detail: str | None
    prev_hash: str
    hash: str

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "AuditEvent":
        return cls(
            seq=data["seq"],
            ts=data["ts"],
            actor=data["actor"],
            org=data.get("org"),
            event=data["event"],
            job_id=data.get("job_id"),
            artifact=data.get("artifact"),
            detail=data.get("detail"),
            prev_hash=data.get("prev_hash", ""),
            hash=data.get("hash", ""),
        )


@dataclass(frozen=True)
class ApprovalRecord:
    id: str
    action: str
    job_id: str | None
    target: str
    requested_by: str
    reason: str
    status: str
    created_at: str
    expires_at: str
    decided_by: str | None
    decided_at: str | None
    consumed: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ApprovalRecord":
        return cls(
            id=data["id"],
            action=data["action"],
            job_id=data.get("job_id"),
            target=data["target"],
            requested_by=data["requested_by"],
            reason=data["reason"],
            status=data["status"],
            created_at=data.get("created_at", ""),
            expires_at=data.get("expires_at", ""),
            decided_by=data.get("decided_by"),
            decided_at=data.get("decided_at"),
            consumed=data.get("consumed", False),
        )


@dataclass(frozen=True)
class ListResponse:
    jobs: tuple[JobRecord, ...]
    next_cursor: str | None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ListResponse":
        return cls(
            jobs=tuple(JobRecord.from_dict(j) for j in data.get("jobs") or []),
            next_cursor=data.get("next_cursor"),
        )


@dataclass(frozen=True)
class AuditListResponse:
    events: tuple[AuditEvent, ...]
    next_cursor: int | None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "AuditListResponse":
        return cls(
            events=tuple(AuditEvent.from_dict(e) for e in data.get("events") or []),
            next_cursor=data.get("next_cursor"),
        )


@dataclass(frozen=True)
class ApprovalListResponse:
    approvals: tuple[ApprovalRecord, ...]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "ApprovalListResponse":
        return cls(
            approvals=tuple(
                ApprovalRecord.from_dict(a) for a in data.get("approvals") or []
            ),
        )
