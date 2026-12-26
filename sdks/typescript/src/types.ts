// Typed shapes for the CortexEnv API v1 contract.
//
// Mirrors web/src/api/types.ts. Source of truth:
// docs/openapi-v1.yaml and crates/sandbox-common/src/contract/mod.rs +
// crates/sandbox-api/src/lib.rs (JobStatus) + crates/sandbox-api/src/durable.rs
// (JobRecord).
//
// Verified divergences between the docs/web client and the Rust handlers
// (lib.rs wins — see README.md "Verified divergences"):
// - POST /v1/execute returns the BARE ExecutionResult, not ExecutionResultV1.
// - GET /v1/executions/:id returns JobStatus, not ExecutionResultV1.
// - Artifact requests are NOT rejected: up to 16 validated requests are
//   accepted; Python artifacts are collected only when the server has a
//   durable store, otherwise they are silently skipped (empty manifest).
// - network "loopback" exists in the contract but the local JavaScript and
//   Python adapters reject anything other than "deny" (400). The client
//   always sends "deny".

export type Runtime = "wasm" | "javascript" | "python" | "shell" | "typescript" | "r" | "julia" | "c" | "cpp" | "go" | "rust";

/**
 * Network policy. The contract also has an allowlist variant, but its wire
 * shape is not a plain string (`{"allowlist": [...]}` in serde) and the
 * local executor does not honor it, so it is not part of this SDK's type.
 * The client always sends "deny".
 */
export type NetworkPolicy = "deny" | "loopback";

export type ExecutionMode = "analyze" | "script";

/**
 * Execution profile preset (Phase 29). ml_cpu/ml_gpu fill in larger
 * resource defaults for fields left at the standard default;
 * ml_gpu additionally requires a GPU device on the host and fails
 * closed when none is detected.
 */
export type ExecutionProfile = "standard" | "ml_cpu" | "ml_gpu";

export type JobState =
  | "queued"
  | "starting"
  | "running"
  | "completed"
  | "failed"
  | "timed_out"
  | "cancelled"
  | "expired";

export type ErrorCode =
  | "invalid_request"
  | "unauthorized"
  | "unsupported"
  | "resource_limit"
  | "timed_out"
  | "isolation_unavailable"
  | "runtime_failure"
  | "not_found"
  | "internal";

export interface ErrorEnvelope {
  code: ErrorCode;
  message: string;
  retryable: boolean;
}

export interface ResourceLimits {
  timeout_ms: number;
  cpu_quota_millis: number;
  memory_bytes: number;
  process_count: number;
  file_descriptors: number;
  output_bytes: number;
}

/**
 * Client-side defaults, mirroring web/src/api/types.ts.
 * NOTE: these differ from the Rust ResourceLimits::default() in
 * crates/sandbox-common/src/lib.rs (timeout 5_000 ms, memory 128 MiB).
 * The server validates whatever limits the client sends; the ranges are
 * timeout_ms 1..300000, cpu_quota_millis 100..64000, memory_bytes
 * 65536..8 GiB, process_count 1..4096, file_descriptors 1..4096,
 * output_bytes 1..16 MiB.
 */
export const DEFAULT_LIMITS: ResourceLimits = {
  timeout_ms: 60_000,
  cpu_quota_millis: 1000,
  memory_bytes: 256 * 1024 * 1024,
  process_count: 32,
  file_descriptors: 64,
  output_bytes: 1024 * 1024,
};

export interface ArtifactRequest {
  path: string;
  media_type: string;
}

/**
 * Server limits from crates/sandbox-common/src/contract/mod.rs:
 * at most 16 artifact requests per execution, at most 10 MiB collected
 * per artifact. ArtifactRequest::validate() additionally requires a
 * relative path (non-empty, <= 256 chars, no NUL/backslash, no `.`,
 * `..`, or root component) and a media_type looking like `type/subtype`
 * (non-empty, <= 128 chars). See validateArtifactRequest() in client.ts.
 */
export const MAX_ARTIFACTS = 16;
export const MAX_ARTIFACT_BYTES = 10 * 1024 * 1024;

export interface ArtifactManifestEntry {
  path: string;
  media_type: string;
  size_bytes: number;
  sha256: string;
}

/** Wire shape of POST /v1/execute and POST /v1/execute/async. */
export interface ExecutionRequestV1 {
  schema_version: "v1";
  id: string;
  runtime: Runtime;
  runtime_version: null;
  mode: ExecutionMode;
  entrypoint: null;
  workspace: null;
  code: string;
  resources: ResourceLimits;
  network: NetworkPolicy;
  artifacts: ArtifactRequest[];
  target: "local";
  profile: ExecutionProfile;
}

export interface ExecutionResult {
  id: string;
  exit_code: number | null;
  stdout: string;
  stderr: string;
  timed_out: boolean;
  duration_ms: number;
  completed_at: string;
  artifacts: ArtifactManifestEntry[];
}

/**
 * Versioned result envelope from the contract
 * (crates/sandbox-common/src/contract/mod.rs). No handler currently
 * returns this shape: POST /v1/execute returns the bare ExecutionResult
 * and GET /v1/executions/:id returns JobStatus. Kept for completeness
 * and for callers that parse the documented envelope.
 */
export interface ExecutionResultV1 {
  schema_version: "v1";
  state: JobState;
  result: ExecutionResult | null;
  error: ErrorEnvelope | null;
  artifacts: ArtifactManifestEntry[];
}

/**
 * Current state of one async job (GET /v1/executions/:id, WS /v1/stream).
 * The server collapses states: queued/starting/running all read as
 * "running"; timed_out/cancelled/expired all read as failed with a fixed
 * message ("execution timed out" / "execution was cancelled" /
 * "execution expired"). Since Phase 17 a non-zero exit also reads as
 * failed ("execution exited with code N") and the failed shape keeps the
 * result (exit code + stderr) when one exists. The stream may
 * additionally send {"status":"not_found"} when the job disappears; that
 * frame is not part of this union and followJob() maps it to a failed
 * status.
 */
export type JobStatus =
  | { status: "running" }
  | { status: "completed"; result: ExecutionResult }
  | { status: "failed"; error: string; result?: ExecutionResult };

export interface JobRequest {
  id: string;
  language: Runtime;
  code: string;
  limits: ResourceLimits;
  network: NetworkPolicy | string;
  artifacts: ArtifactRequest[];
  profile?: ExecutionProfile;
}

export interface JobRecord {
  id: string;
  owner: string | null;
  state: JobState;
  request: JobRequest;
  result: ExecutionResult | null;
  error: string | null;
  attempts: number;
  max_attempts: number;
  idempotency_key: string | null;
  cancel_requested: boolean;
  created_at: string;
  updated_at: string;
  started_at: string | null;
  finished_at: string | null;
  queue_wait_ms: number | null;
  /** Region that accepted the job (Phase 29); null on older records. */
  region?: string | null;
}

export interface ListResponse {
  jobs: JobRecord[];
  next_cursor: string | null;
}

export interface AuditEvent {
  seq: number;
  ts: string;
  actor: string;
  org: string | null;
  event: string;
  job_id: string | null;
  artifact: string | null;
  detail: string | null;
  prev_hash: string;
  hash: string;
}

export interface AuditListResponse {
  events: AuditEvent[];
  next_cursor: number | null;
}

/** Destructive actions that need a user approval (Phase 9). */
export type DestructiveAction =
  | "delete_job"
  | "delete_artifact"
  | "export_data"
  | "overwrite_workspace_file"
  | "run_outside_sandbox"
  | "finalize_result";

export type ApprovalStatus = "pending" | "approved" | "denied" | "expired";

export interface ApprovalRecord {
  id: string;
  action: DestructiveAction;
  job_id: string | null;
  target: string;
  requested_by: string;
  reason: string;
  status: ApprovalStatus;
  created_at: string;
  expires_at: string;
  decided_by: string | null;
  decided_at: string | null;
  consumed: boolean;
}

export interface ApprovalListResponse {
  approvals: ApprovalRecord[];
}

/** Terminal states: the job will not change again. */
export const TERMINAL_STATES: ReadonlySet<JobState> = new Set([
  "completed",
  "failed",
  "timed_out",
  "cancelled",
  "expired",
]);

export function isTerminalState(state: JobState): boolean {
  return TERMINAL_STATES.has(state);
}
