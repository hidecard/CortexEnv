// Versioned CortexEnv API v1 client.
// Standalone extraction of web/src/api/client.ts, with the same behavior,
// plus waitFor()/followJob() (polling + optional WebSocket) from
// web/src/api/stream.ts.
//
// Auth via X-Api-Key or Bearer JWT (credential supplied by the caller;
// this client never stores anything itself).
//
// Verified against crates/sandbox-api/src/lib.rs (code wins over the
// OpenAPI doc and the web client where they disagree):
// - POST /v1/execute returns the BARE ExecutionResult
//   {id, exit_code, stdout, stderr, timed_out, duration_ms, completed_at,
//   artifacts} — NOT the ExecutionResultV1 envelope. execute() is typed
//   accordingly.
// - POST /v1/execute/async returns 202 with the BARE UUID as JSON.
// - Idempotency-Key is honored ONLY by /v1/execute/async; the sync
//   handler never reads it, so execute() never sends it.
// - Error responses are plain-text bodies with an HTTP status, not JSON.
// - GET /v1/executions/:id returns JobStatus.
// - network is always sent as "deny": the local JavaScript/Python
//   adapters reject anything else (400).
// - Artifact requests are accepted (up to 16, validated paths); Python
//   artifacts are collected only when the server has a durable store,
//   otherwise they are silently skipped (empty manifest).
// - DELETE /v1/executions/:id may require an approved approval when the
//   server is started with CORTEXENV_REQUIRE_DELETE_APPROVAL: pass
//   approvalId to send X-Approval-Id.
//
// Zero runtime dependencies: global fetch + crypto.randomUUID. Node 24+.
// Only erasable TypeScript syntax is used (no enums, no parameter
// properties), so Node 24 type stripping can run this file directly.

import { ApiError, errorFromStatus, networkError } from "./errors.ts";
import type {
  ApprovalListResponse,
  ApprovalRecord,
  ArtifactManifestEntry,
  AuditListResponse,
  DestructiveAction,
  ExecutionRequestV1,
  ExecutionResult,
  JobRecord,
  JobStatus,
  ListResponse,
  ResourceLimits,
} from "./types.ts";
import { DEFAULT_LIMITS, MAX_ARTIFACTS } from "./types.ts";

export type AuthKind = "api-key" | "jwt";

export interface Auth {
  kind: AuthKind;
  credential: string;
}

export interface ExecuteOptions {
  code: string;
  runtime?: "python" | "javascript" | "wasm";
  mode?: "analyze" | "script";
  /** Execution profile preset (Phase 29); default "standard". */
  profile?: "standard" | "ml_cpu" | "ml_gpu";
  limits?: Partial<ResourceLimits>;
  /** Only honored by executeAsync(); the sync handler ignores it. */
  idempotencyKey?: string;
  /**
   * Artifact paths the runtime should collect from the workspace.
   * Up to 16, relative paths only (no `.`, `..`, absolute, backslash),
   * media_type must look like `type/subtype`. Accepted by the server;
   * Python artifacts are collected only when the server has a durable
   * store, otherwise they are silently skipped.
   */
  artifacts?: { path: string; media_type: string }[];
}

export interface CreateApprovalInput {
  action: DestructiveAction;
  jobId?: string;
  target: string;
  reason: string;
  expiresInSecs?: number;
}

export interface WaitOptions {
  /** Delay between polls. Default 1000 ms. */
  pollIntervalMs?: number;
  /** Give up after this long. Default 300_000 ms. */
  timeoutMs?: number;
}

export interface FollowCallbacks {
  onStatus(status: JobStatus): void;
  onError(error: Error): void;
  /** Called when the transport switches (e.g. "websocket" -> "polling"). */
  onTransport?(transport: "websocket" | "polling"): void;
}

export interface FollowHandle {
  stop(): void;
}

export interface FollowOptions {
  /** Delay between polls when polling. Default 1000 ms. */
  pollIntervalMs?: number;
}

export interface ClientOptions {
  /**
   * Injectable fetch implementation (for tests). Defaults to global fetch.
   * Must behave like fetch: return a Response with ok/status/headers/
   * text()/json()/arrayBuffer().
   */
  fetchImpl?: typeof fetch;
  /** Per-request fetch timeout. Default 30_000 ms. */
  timeoutMs?: number;
}

export function newExecutionId(): string {
  return crypto.randomUUID();
}

function invalidArtifact(message: string): ApiError {
  return new ApiError("invalid_request", null, message, { retryable: false });
}

/**
 * Client-side mirror of ArtifactRequest::validate() in
 * crates/sandbox-common/src/contract/mod.rs. Throws ApiError
 * (kind "invalid_request") on the first bad entry, before any fetch.
 * Mirrors Rust Path::components() semantics: repeated and trailing
 * separators are ignored, and a `.` in the middle is normalized away,
 * so only a leading `.` and any `..` are rejected.
 */
export function validateArtifactRequest(artifact: { path: string; media_type: string }): void {
  const { path, media_type } = artifact;
  if (path.length === 0 || path.length > 256) {
    throw invalidArtifact("artifact path must be non-empty and <= 256 characters");
  }
  if (path.includes("\0") || path.includes("\\")) {
    throw invalidArtifact("artifact path must not contain NUL or backslash");
  }
  if (path.startsWith("/")) {
    throw invalidArtifact("artifact path must be relative");
  }
  const segments = path.split("/");
  if (segments[0] === ".") {
    throw invalidArtifact("artifact path must not contain `.`, `..`, or a root");
  }
  for (const segment of segments) {
    if (segment === "..") {
      throw invalidArtifact("artifact path must not contain `.`, `..`, or a root");
    }
  }
  if (media_type.length === 0 || media_type.length > 128 || !media_type.includes("/")) {
    throw invalidArtifact("artifact media_type must look like `type/subtype`");
  }
}

/** Mirror of ExecutionRequest::validate()'s artifact-count check. */
export function validateArtifactRequests(artifacts: { path: string; media_type: string }[]): void {
  if (artifacts.length > MAX_ARTIFACTS) {
    throw invalidArtifact("at most 16 artifacts may be requested");
  }
  for (const artifact of artifacts) {
    validateArtifactRequest(artifact);
  }
}

export function buildExecutionRequest(opts: ExecuteOptions): ExecutionRequestV1 {
  const artifacts = opts.artifacts ?? [];
  validateArtifactRequests(artifacts);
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
    // The local executor only honors "deny" (JS/Python adapters reject
    // anything else with 400), so the SDK never sends another value.
    network: "deny",
    artifacts,
    target: "local",
    profile: opts.profile ?? "standard",
  };
}

const DEFAULT_FETCH_TIMEOUT_MS = 30_000;
const POLL_INTERVAL_MS = 1000;
const WS_RECONNECT_DELAYS_MS = [500, 1000, 2000, 5000];
const MAX_WS_ATTEMPTS = 4;

export class CortexEnvClient {
  baseUrl: string;
  private auth: Auth | null;
  private fetchImpl: typeof fetch;
  private timeoutMs: number;

  constructor(baseUrl: string, auth: Auth | null = null, options: ClientOptions = {}) {
    // Empty base URL means same-origin (relative paths) — the supported
    // deployment shape for the web UI. A full URL is allowed for local
    // testing / non-browser use.
    this.baseUrl = baseUrl.replace(/\/$/, "");
    this.auth = auth;
    this.fetchImpl = options.fetchImpl ?? fetch;
    this.timeoutMs = options.timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS;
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
   * With no base URL there is no browser origin in Node, so it defaults
   * to http://127.0.0.1:8080. When the client holds a credential it is
   * appended as a `?token=<redacted> query parameter (Phase 18, same as the
   * web client): a WebSocket cannot send custom headers, so the server
   * accepts the same API-key/JWT credential in the query string and
   * validates it through the same path as header auth. The server
   * never logs the query string (path only), but the token is in the
   * URL — it can appear in proxy logs, so never log or share this URL.
   */
  streamUrl(jobId: string): string {
    const base = this.baseUrl || "http://127.0.0.1:8080";
    const ws = new URL("/v1/stream", base);
    ws.protocol = ws.protocol === "https:" ? "wss:" : "ws:";
    ws.searchParams.set("id", jobId);
    if (this.hasAuth) {
      ws.searchParams.set("token", this.auth!.credential);
    }
    return ws.toString();
  }

  private async request<T>(
    path: string,
    init: RequestInit,
    parse: (res: Response) => Promise<T>,
  ): Promise<T> {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), this.timeoutMs);
    let res: Response;
    try {
      res = await this.fetchImpl(this.url(path), {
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
      const text = await this.request<string>("/health", { method: "GET" }, (res) => res.text());
      return text.trim() === "ok";
    } catch {
      return false;
    }
  }

  /**
   * GET /metrics — Prometheus text. Operator role or above when auth is
   * configured; public when no auth is configured.
   */
  async metricsText(): Promise<string> {
    return this.request<string>("/metrics", { method: "GET" }, (res) => res.text());
  }

  // -- executions ---------------------------------------------------------

  /**
   * POST /v1/execute — synchronous execution. Returns the BARE
   * ExecutionResult (lib.rs: `Json<ExecutionResult>`), NOT the
   * ExecutionResultV1 envelope the OpenAPI doc claims.
   * Does NOT honor Idempotency-Key (the sync handler never reads it).
   */
  async execute(opts: ExecuteOptions): Promise<ExecutionResult> {
    const req = buildExecutionRequest(opts);
    return this.json<ExecutionResult>("/v1/execute", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(req),
    });
  }

  /**
   * POST /v1/execute/async — queue a job. Returns the job id (the server
   * responds 202 with the bare UUID as JSON, not an object). Honors
   * Idempotency-Key: same key + same request -> 202 with the same job id;
   * same key + different request -> 409.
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

  /**
   * POST /v1/executions/:id/cancel — returns the updated JobRecord.
   * Queued/starting jobs transition to cancelled; a running job only has
   * cancellation requested (the returned record may still read running —
   * poll until it reports failed/cancelled); terminal jobs fail with 409.
   */
  async cancelExecution(id: string): Promise<JobRecord> {
    return this.json<JobRecord>(`/v1/executions/${encodeURIComponent(id)}/cancel`, {
      method: "POST",
    });
  }

  /**
   * DELETE /v1/executions/:id — terminal jobs only; 204 on success.
   * When the server runs with CORTEXENV_REQUIRE_DELETE_APPROVAL, pass
   * approvalId (an approved `delete_job` approval for this job id); it is
   * sent as the X-Approval-Id header, otherwise the server answers 403.
   */
  async deleteExecution(id: string, opts: { approvalId?: string } = {}): Promise<void> {
    const headers: Record<string, string> = {};
    if (opts.approvalId) headers["X-Approval-Id"] = opts.approvalId;
    await this.request<void>(
      `/v1/executions/${encodeURIComponent(id)}`,
      { method: "DELETE", headers },
      async () => undefined,
    );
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
  ): Promise<ArtifactManifestEntry> {
    return this.request(
      `/v1/executions/${encodeURIComponent(jobId)}/artifacts`,
      {
        method: "POST",
        headers: { "X-Artifact-Name": name, "Content-Type": mediaType },
        body: bytes as BodyInit,
      },
      (res) => res.json() as Promise<ArtifactManifestEntry>,
    );
  }

  /** GET /v1/artifacts/:sha256 — download artifact bytes + media type. */
  async downloadArtifact(sha256: string): Promise<{ data: Uint8Array; mediaType: string }> {
    const res = await this.request<Response>(
      `/v1/artifacts/${encodeURIComponent(sha256)}`,
      { method: "GET" },
      async (r) => r,
    );
    const mediaType = res.headers.get("Content-Type") ?? "application/octet-stream";
    return { data: new Uint8Array(await res.arrayBuffer()), mediaType };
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
   * Returns the pending record (201); it must be approved before the
   * action can run. Approvals expire (default 15 minutes) and are
   * single-use.
   */
  async createApproval(input: CreateApprovalInput): Promise<ApprovalRecord> {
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

  // -- waiting / following -------------------------------------------------

  /**
   * Poll GET /v1/executions/:id until the job reports a terminal
   * JobStatus (completed/failed) or the timeout expires. Resolves with
   * the terminal status; rejects with an ApiError (kind "timed_out") on
   * timeout, or the fetch ApiError (e.g. not_found) if polling fails.
   */
  async waitFor(jobId: string, opts: WaitOptions = {}): Promise<JobStatus> {
    const pollIntervalMs = opts.pollIntervalMs ?? POLL_INTERVAL_MS;
    const timeoutMs = opts.timeoutMs ?? 300_000;
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const status = await this.getExecution(jobId);
      if (status.status !== "running") return status;
      if (Date.now() >= deadline) {
        throw new ApiError("timed_out", null, `Timed out waiting for job ${jobId}.`, {
          retryable: false,
        });
      }
      await new Promise((resolve) => setTimeout(resolve, pollIntervalMs));
    }
  }

  /**
   * Follow a job with live updates. Same contract as the standalone
   * followJob() below.
   */
  followJob(jobId: string, cb: FollowCallbacks, opts: FollowOptions = {}): FollowHandle {
    return followJob(this, jobId, cb, opts);
  }
}

// -- live following --------------------------------------------------------
//
// The server stream sends the JobStatus JSON snapshot every 100 ms until
// the job is terminal — it does NOT send incremental stdout/stderr, so
// output appears when the run finishes.
//
// Auth (Phase 18): the server accepts the credential as a `?token=<redacted>
// query parameter on GET /v1/stream, validated through the same path
// as header auth, so a WebSocket CAN authenticate now —
// `streamUrl()` appends the token when the client holds a credential
// and `followJob()` uses the live stream. The server never logs the
// query string (request log records the path only), but the token is
// in the URL: it can appear in proxy logs, so never log or share the
// stream URL. When the upgrade is still rejected (bad credential,
// wrong job owner) the client falls back to polling
// GET /v1/executions/:id once a second (after up to 4 WS reconnect
// attempts).
//
// In Node, the WebSocket path is used only when a global WebSocket exists;
// otherwise polling is used. Default transport is polling only when
// there is no WebSocket implementation in the environment.

export function followJob(
  client: CortexEnvClient,
  jobId: string,
  cb: FollowCallbacks,
  opts: FollowOptions = {},
): FollowHandle {
  const pollIntervalMs = opts.pollIntervalMs ?? POLL_INTERVAL_MS;
  let stopped = false;
  let ws: WebSocket | null = null;
  let pollTimer: ReturnType<typeof setInterval> | null = null;
  let wsAttempts = 0;
  let finished = false;

  function finish(status: JobStatus): void {
    if (finished) return;
    finished = true;
    stopTransports();
    cb.onStatus(status);
  }

  function stopTransports(): void {
    if (ws) {
      try {
        ws.close();
      } catch {
        // ignore
      }
      ws = null;
    }
    if (pollTimer !== null) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
  }

  function handleStatus(status: JobStatus): void {
    if (status.status === "running") {
      cb.onStatus(status);
      return;
    }
    finish(status);
  }

  async function pollOnce(): Promise<void> {
    if (stopped || finished) return;
    try {
      const status = await client.getExecution(jobId);
      handleStatus(status);
    } catch (err) {
      if (err instanceof ApiError && err.status === 404) {
        finish({ status: "failed", error: "execution not found" });
      }
      // Transient poll errors are swallowed; the next tick retries.
    }
  }

  function startPolling(): void {
    if (pollTimer !== null || stopped || finished) return;
    cb.onTransport?.("polling");
    void pollOnce();
    pollTimer = setInterval(() => void pollOnce(), pollIntervalMs);
  }

  function connectWs(): void {
    if (stopped || finished) return;
    // No global WebSocket -> polling from the start. Auth is no longer
    // a reason to skip the socket: streamUrl() carries the credential
    // as ?token= (Phase 18).
    if (typeof WebSocket === "undefined") {
      startPolling();
      return;
    }
    wsAttempts += 1;
    let socket: WebSocket;
    try {
      socket = new WebSocket(client.streamUrl(jobId));
    } catch {
      startPolling();
      return;
    }
    ws = socket;
    cb.onTransport?.("websocket");
    socket.onmessage = (event: MessageEvent) => {
      try {
        const parsed: unknown = JSON.parse(String(event.data));
        if (parsed && typeof parsed === "object" && "status" in parsed) {
          const status = (parsed as { status: string }).status;
          if (status === "not_found") {
            // Extra server frame (lib.rs stream_execution): the job
            // disappeared mid-stream. Not part of the JobStatus union.
            finish({ status: "failed", error: "execution not found" });
            return;
          }
          handleStatus(parsed as JobStatus);
        }
      } catch {
        // Ignore malformed frames; polling will correct the state.
      }
    };
    socket.onerror = () => {
      // A 401 upgrade rejection surfaces here as an error with no detail.
      // Fall through to close handling.
    };
    socket.onclose = () => {
      ws = null;
      if (stopped || finished) return;
      if (wsAttempts < MAX_WS_ATTEMPTS) {
        const delay = WS_RECONNECT_DELAYS_MS[Math.min(wsAttempts - 1, WS_RECONNECT_DELAYS_MS.length - 1)] ?? 5000;
        setTimeout(() => {
          if (!stopped && !finished) connectWs();
        }, delay);
      } else {
        startPolling();
      }
    };
  }

  connectWs();

  return {
    stop(): void {
      stopped = true;
      stopTransports();
    },
  };
}
