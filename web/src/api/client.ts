// Versioned CortexEnv API v1 client.
// - Typed requests/responses for the frozen v1 contract.
// - Auth via X-Api-Key or Bearer JWT (credential supplied by the caller;
//   this client never stores anything itself — see src/auth/session.ts).
// - Error mapping for 400/401/403/404/409/429/503 via src/api/errors.ts.
// - No CORS workaround: the page must be served same-origin as the API
//   (Vite dev proxy in development, reverse proxy in deployment).

import { ApiError, errorFromStatus, networkError } from "./errors";
import type {
  ApprovalListResponse,
  ApprovalRecord,
  AuditListResponse,
  DatasetAnalysis,
  DestructiveAction,
  ExecutionRequestV1,
  ExecutionResultV1,
  JobRecord,
  JobStatus,
  ListResponse,
  ResourceLimits,
} from "./types";
import { DEFAULT_LIMITS } from "./types";

export type AuthKind = "api-key" | "jwt";

export interface Auth {
  kind: AuthKind;
  credential: string;
}

export interface ExecuteOptions {
  code: string;
  runtime?: "python" | "javascript" | "wasm" | "shell" | "typescript" | "r" | "julia" | "c" | "cpp" | "go" | "rust";
  mode?: "analyze" | "script";
  limits?: Partial<ResourceLimits>;
  idempotencyKey?: string;
  /** Artifact paths the runtime should collect from the workspace. */
  artifacts?: { path: string; media_type: string }[];
}

export function newExecutionId(): string {
  return crypto.randomUUID();
}

export function buildExecutionRequest(opts: ExecuteOptions): ExecutionRequestV1 {
  return {
    schema_version: "v1",
    id: newExecutionId(),
    runtime: opts.runtime ?? "python",
    runtime_version: null,
    mode: opts.mode ?? "analyze",
    entrypoint: null,
    workspace: null,
    code: opts.code,
    resources: { ...DEFAULT_LIMITS, ...(opts.limits ?? {}) },
    network: "deny",
    artifacts: opts.artifacts ?? [],
    target: "local",
  };
}

const FETCH_TIMEOUT_MS = 30_000;

export class CortexEnvClient {
  baseUrl: string;
  private auth: Auth | null;

  constructor(baseUrl: string, auth: Auth | null) {
    // Empty base URL means same-origin (relative paths) — the supported
    // deployment shape. A full URL is allowed for local testing only.
    this.baseUrl = baseUrl.replace(/\/$/, "");
    this.auth = auth;
  }

  setBaseUrl(baseUrl: string): void {
    this.baseUrl = baseUrl.replace(/\/$/, "");
  }

  setAuth(auth: Auth | null): void {
    this.auth = auth;
  }

  get hasAuth(): boolean {
    return this.auth !== null && this.auth.credential.length > 0;
  }

  private headers(extra: Record<string, string> = {}): Record<string, string> {
    const headers: Record<string, string> = { ...extra };
    if (this.auth) {
      if (this.auth.kind === "api-key") {
        headers["X-Api-Key"] = this.auth.credential;
      } else {
        headers["Authorization"] = `Bearer ${this.auth.credential}`;
      }
    }
    return headers;
  }

  private url(path: string): string {
    return `${this.baseUrl}${path}`;
  }

  /**
   * WebSocket URL for GET /v1/stream?id=... (same origin rules apply).
   * When the client holds a credential it is appended as a `?token=`
   * query parameter (Phase 18): a browser WebSocket cannot send custom
   * headers, so the server accepts the same API-key/JWT credential in
   * the query string and validates it through the same path as header
   * auth. The server never logs the query string (path only), but the
   * token is in the URL: it can appear in browser history and in any
   * proxy that logs full URLs — that is the accepted trade-off for a
   * live stream on an authenticated server; without a credential the
   * parameter is omitted and the stream works only on open servers.
   */
  streamUrl(jobId: string): string {
    const base = this.baseUrl || (typeof window !== "undefined" ? window.location.origin : "http://127.0.0.1:8080");
    const ws = new URL("/v1/stream", base);
    ws.protocol = ws.protocol === "https:" ? "wss:" : "ws:";
    ws.searchParams.set("id", jobId);
    if (this.auth && this.auth.credential.length > 0) {
      ws.searchParams.set("token", this.auth.credential);
    }
    return ws.toString();
  }

  private async request<T>(
    path: string,
    init: RequestInit,
    parse: (res: Response) => Promise<T>,
  ): Promise<T> {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), FETCH_TIMEOUT_MS);
    let res: Response;
    try {
      res = await fetch(this.url(path), {
        ...init,
        headers: this.headers(init.headers as Record<string, string> | undefined),
        signal: controller.signal,
      });
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") {
        throw new ApiError("network", null, "The request timed out.", { retryable: true });
      }
      throw networkError();
    } finally {
      clearTimeout(timer);
    }
    if (!res.ok) {
      throw errorFromStatus(res.status, await res.text());
    }
    return parse(res);
  }

  private async json<T>(path: string, init: RequestInit = {}): Promise<T> {
    return this.request<T>(path, init, (res) => res.json() as Promise<T>);
  }

  // -- health / metadata -------------------------------------------------

  /** GET /health — public, returns the literal text "ok". */
  async health(): Promise<boolean> {
    try {
      const text = await this.request<string>( "/health", { method: "GET" }, (res) => res.text());
      return text.trim() === "ok";
    } catch {
      return false;
    }
  }

  /** GET /metrics — Operator role or above; returns Prometheus text. */
  async metricsText(): Promise<string> {
    return this.request<string>("/metrics", { method: "GET" }, (res) => res.text());
  }

  // -- executions ---------------------------------------------------------

  /** POST /v1/execute — synchronous execution, returns ExecutionResultV1. */
  async execute(opts: ExecuteOptions): Promise<ExecutionResultV1> {
    const req = buildExecutionRequest(opts);
    return this.json<ExecutionResultV1>("/v1/execute", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(req),
    });
  }

  /**
   * POST /v1/execute/async — queue a job. Returns the job id (the server
   * responds 202 with the bare UUID as JSON, not an object).
   */
  async executeAsync(opts: ExecuteOptions): Promise<string> {
    const req = buildExecutionRequest(opts);
    const headers: Record<string, string> = { "Content-Type": "application/json" };
    if (opts.idempotencyKey) headers["Idempotency-Key"] = opts.idempotencyKey;
    return this.json<string>("/v1/execute/async", {
      method: "POST",
      headers,
      body: JSON.stringify(req),
    });
  }

  /** GET /v1/executions/:id — current JobStatus for one job. */
  async getExecution(id: string): Promise<JobStatus> {
    return this.json<JobStatus>(`/v1/executions/${encodeURIComponent(id)}`, {
      method: "GET",
    });
  }

  /** GET /v1/executions?limit=&cursor= — newest-first, cursor-paginated. */
  async listExecutions(limit = 20, cursor?: string | null): Promise<ListResponse> {
    const q = new URLSearchParams({ limit: String(limit) });
    if (cursor) q.set("cursor", cursor);
    return this.json<ListResponse>(`/v1/executions?${q.toString()}`, { method: "GET" });
  }

  /** POST /v1/executions/:id/cancel — returns the updated JobRecord. */
  async cancelExecution(id: string): Promise<JobRecord> {
    return this.json<JobRecord>(`/v1/executions/${encodeURIComponent(id)}/cancel`, {
      method: "POST",
    });
  }

  /** DELETE /v1/executions/:id — terminal jobs only; 204 on success. */
  async deleteExecution(id: string): Promise<void> {
    await this.request<void>(`/v1/executions/${encodeURIComponent(id)}`, { method: "DELETE" }, async () => undefined);
  }

  // -- artifacts -----------------------------------------------------------

  /**
   * POST /v1/executions/:id/artifacts — upload raw bytes for a job.
   * Requires the Developer role. Returns the manifest entry.
   */
  async uploadArtifact(
    jobId: string,
    name: string,
    mediaType: string,
    bytes: Uint8Array,
  ): Promise<{ path: string; media_type: string; size_bytes: number; sha256: string }> {
    return this.request(`/v1/executions/${encodeURIComponent(jobId)}/artifacts`, {
      method: "POST",
      headers: { "X-Artifact-Name": name, "Content-Type": mediaType },
      body: bytes as BodyInit,
    }, (res) => res.json());
  }

  /**
   * POST /v1/datasets/analyze — analyse an uploaded Parquet file
   * (Phase 19, TODO 370). Raw bytes in the body, `X-Dataset-Name`
   * echoes the file name. Returns schema, row counts and sample
   * rows; nothing is persisted. 400 for non-Parquet/corrupt files,
   * 413 past the 10 MB cap.
   */
  async analyzeDataset(name: string, bytes: Uint8Array): Promise<DatasetAnalysis> {
    return this.request("/v1/datasets/analyze", {
      method: "POST",
      headers: { "X-Dataset-Name": name, "Content-Type": "application/vnd.apache.parquet" },
      body: bytes as BodyInit,
    }, (res) => res.json());
  }

  /** GET /v1/artifacts/:sha256 — download artifact bytes + media type. */
  async downloadArtifact(sha256: string): Promise<{ blob: Blob; mediaType: string }> {
    const res = await this.request<Response>(
      `/v1/artifacts/${encodeURIComponent(sha256)}`,
      { method: "GET" },
      async (r) => r,
    );
    const mediaType = res.headers.get("Content-Type") ?? "application/octet-stream";
    return { blob: await res.blob(), mediaType };
  }

  // -- audit ---------------------------------------------------------------

  /** GET /v1/audit?limit=&cursor= — Administrator role only. */
  async listAudit(limit = 20, cursor?: number | null): Promise<AuditListResponse> {
    const q = new URLSearchParams({ limit: String(limit) });
    if (cursor !== null && cursor !== undefined) q.set("cursor", String(cursor));
    return this.json<AuditListResponse>(`/v1/audit?${q.toString()}`, { method: "GET" });
  }

  // -- approvals (Phase 9: destructive-action gate) ----------------------

  /**
   * POST /v1/approvals — request approval for a destructive action.
   * Returns the pending record; it must be approved before the action
   * can run. Approvals expire (default 15 minutes) and are single-use.
   */
  async createApproval(input: {
    action: DestructiveAction;
    jobId?: string;
    target: string;
    reason: string;
    expiresInSecs?: number;
  }): Promise<ApprovalRecord> {
    return this.json<ApprovalRecord>("/v1/approvals", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        action: input.action,
        job_id: input.jobId ?? null,
        target: input.target,
        reason: input.reason,
        expires_in_secs: input.expiresInSecs ?? null,
      }),
    });
  }

  /** GET /v1/approvals — approvals visible to this account. */
  async listApprovals(): Promise<ApprovalListResponse> {
    return this.json<ApprovalListResponse>("/v1/approvals", { method: "GET" });
  }

  /** GET /v1/approvals/:id — one approval record. */
  async getApproval(id: string): Promise<ApprovalRecord> {
    return this.json<ApprovalRecord>(`/v1/approvals/${encodeURIComponent(id)}`, {
      method: "GET",
    });
  }

  /** POST /v1/approvals/:id/approve — approve a pending request. */
  async approveApproval(id: string): Promise<ApprovalRecord> {
    return this.json<ApprovalRecord>(`/v1/approvals/${encodeURIComponent(id)}/approve`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: "{}",
    });
  }

  /** POST /v1/approvals/:id/deny — deny a pending request. */
  async denyApproval(id: string): Promise<ApprovalRecord> {
    return this.json<ApprovalRecord>(`/v1/approvals/${encodeURIComponent(id)}/deny`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: "{}",
    });
  }
}
