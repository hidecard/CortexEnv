// Typed shapes for the CortexEnv API v1 contract.
// Source of truth: docs/openapi-v1.yaml and
// crates/sandbox-common/src/contract/mod.rs + crates/sandbox-api/src/lib.rs
// (JobStatus) + crates/sandbox-api/src/durable.rs (JobRecord).

export type Runtime = "wasm" | "javascript" | "python" | "shell" | "typescript" | "r" | "julia" | "c" | "cpp" | "go" | "rust";
export type NetworkPolicy = "deny" | "loopback";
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
  mode: "analyze" | "script";
  entrypoint: null;
  workspace: null;
  code: string;
  resources: ResourceLimits;
  network: NetworkPolicy;
  artifacts: ArtifactRequest[];
  target: "local";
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

export interface ExecutionResultV1 {
  schema_version: "v1";
  state: JobState;
  result: ExecutionResult | null;
  error: ErrorEnvelope | null;
  artifacts: ArtifactManifestEntry[];
}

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

/** One column of a Parquet schema, from POST /v1/datasets/analyze (Phase 19). */
export interface DatasetAnalysisColumn {
  name: string;
  physical_type: string;
  logical_type?: string | null;
}

/** Parquet analysis result, from POST /v1/datasets/analyze (Phase 19). */
export interface DatasetAnalysis {
  format: "parquet";
  name?: string | null;
  size_bytes: number;
  num_rows: number;
  num_row_groups: number;
  columns: DatasetAnalysisColumn[];
  sample_rows: Record<string, unknown>[];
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
