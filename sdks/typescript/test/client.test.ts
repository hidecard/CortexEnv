// Tests for @cortexenv/sdk — node:test + node:assert, stub fetch only.
// Run: node --test test/client.test.ts   (Node 24 type stripping, no build)
// No live server is needed; the WebSocket transport is covered via
// streamUrl() + a FakeWebSocket in the followJob test (a live WS server
// is out of scope here).
import test from "node:test";
import assert from "node:assert/strict";
import { TextDecoder, TextEncoder } from "node:util";

import {
  ApiError,
  CortexEnvClient,
  DEFAULT_LIMITS,
  buildExecutionRequest,
  errorFromStatus,
  isTerminalState,
  kindFromErrorCode,
  networkError,
  validateArtifactRequest,
} from "../src/index.ts";
import type { JobStatus } from "../src/index.ts";

const UUID = "550e8400-e29b-41d4-a716-446655440000";
const JOB_ID = "123e4567-e89b-12d3-a456-426614174000";

// -- stub fetch ------------------------------------------------------------

interface CapturedRequest {
  url: string;
  method: string;
  headers: Record<string, string>;
  body: unknown;
}

class StubResponse {
  readonly ok: boolean;
  readonly status: number;
  readonly headers: { get(name: string): string | null };
  private bodyText: string;

  constructor(status: number, bodyText: string, contentType = "application/json") {
    this.status = status;
    this.ok = status >= 200 && status < 300;
    this.bodyText = bodyText;
    const map = new Map<string, string>();
    if (contentType) map.set("content-type", contentType);
    this.headers = {
      get(name: string): string | null {
        return map.get(name.toLowerCase()) ?? null;
      },
    };
  }

  async text(): Promise<string> {
    return this.bodyText;
  }

  async json(): Promise<unknown> {
    return JSON.parse(this.bodyText);
  }

  async arrayBuffer(): Promise<ArrayBuffer> {
    const bytes = new TextEncoder().encode(this.bodyText);
    return bytes.buffer as ArrayBuffer;
  }
}

type Handler = (req: CapturedRequest) => StubResponse;

function makeClient(handler: Handler, auth: { kind: "api-key" | "jwt"; credential: string } | null = null) {
  const requests: CapturedRequest[] = [];
  const fetchImpl = (async (input: unknown, init?: Record<string, unknown>) => {
    const url = String(input);
    const headers = (init?.headers as Record<string, string> | undefined) ?? {};
    const req: CapturedRequest = {
      url,
      method: (init?.method as string | undefined) ?? "GET",
      headers: { ...headers },
      body: init?.body,
    };
    requests.push(req);
    return handler(req) as unknown as Response;
  }) as unknown as typeof fetch;
  const client = new CortexEnvClient("http://127.0.0.1:8080", auth, { fetchImpl, timeoutMs: 5000 });
  return { client, requests };
}

function jsonResponse(body: unknown, status = 200): StubResponse {
  return new StubResponse(status, JSON.stringify(body));
}

function textResponse(body: string, status = 200, contentType = "text/plain"): StubResponse {
  return new StubResponse(status, body, contentType);
}

const SAMPLE_RESULT = {
  id: JOB_ID,
  exit_code: 0,
  stdout: "hello\n",
  stderr: "",
  timed_out: false,
  duration_ms: 12,
  completed_at: "2026-12-09T10:00:00Z",
  artifacts: [],
};

function jobRecord(state = "completed"): Record<string, unknown> {
  return {
    id: JOB_ID,
    owner: "alice",
    state,
    request: {
      id: JOB_ID,
      language: "python",
      code: "print(1)",
      limits: DEFAULT_LIMITS,
      network: "deny",
      artifacts: [],
    },
    result: state === "completed" ? SAMPLE_RESULT : null,
    error: null,
    attempts: 1,
    max_attempts: 3,
    idempotency_key: null,
    cancel_requested: false,
    created_at: "2026-12-09T10:00:00Z",
    updated_at: "2026-12-09T10:00:00Z",
    started_at: "2026-12-09T10:00:00Z",
    finished_at: "2026-12-09T10:00:00Z",
    queue_wait_ms: 3,
  };
}

// -- request shape -----------------------------------------------------------

test("buildExecutionRequest: defaults mirror the web client", () => {
  const req = buildExecutionRequest({ code: "print(1)" });
  assert.equal(req.schema_version, "v1");
  assert.match(req.id, /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
  assert.equal(req.runtime, "python");
  assert.equal(req.runtime_version, null);
  assert.equal(req.mode, "analyze");
  assert.equal(req.entrypoint, null);
  assert.equal(req.workspace, null);
  assert.equal(req.code, "print(1)");
  assert.deepEqual(req.resources, DEFAULT_LIMITS);
  assert.equal(req.network, "deny");
  assert.deepEqual(req.artifacts, []);
  assert.equal(req.target, "local");
});

test("buildExecutionRequest: overrides merge over DEFAULT_LIMITS", () => {
  const req = buildExecutionRequest({
    code: "print(1)",
    runtime: "javascript",
    mode: "script",
    limits: { timeout_ms: 5000 },
    artifacts: [{ path: "out.csv", media_type: "text/csv" }],
  });
  assert.equal(req.runtime, "javascript");
  assert.equal(req.mode, "script");
  assert.equal(req.resources.timeout_ms, 5000);
  assert.equal(req.resources.cpu_quota_millis, DEFAULT_LIMITS.cpu_quota_millis);
  assert.equal(req.resources.memory_bytes, DEFAULT_LIMITS.memory_bytes);
  assert.deepEqual(req.artifacts, [{ path: "out.csv", media_type: "text/csv" }]);
});

test("validateArtifactRequest: mirrors the server's path/media-type rules", () => {
  // Valid: relative single-file paths, type/subtype media types.
  validateArtifactRequest({ path: "report.csv", media_type: "text/csv" });
  validateArtifactRequest({ path: "out/nested/file.png", media_type: "image/png" });

  // The exact bad paths from the Rust validation tests.
  const badPaths = ["../escape.csv", "/absolute.csv", "a/../b.csv", "", "a\\b.csv", "./escape.csv"];
  for (const path of badPaths) {
    assert.throws(
      () => validateArtifactRequest({ path, media_type: "text/csv" }),
      (err: unknown) => {
        assert.ok(err instanceof ApiError);
        assert.equal(err.kind, "invalid_request");
        return true;
      },
      `path=${JSON.stringify(path)}`,
    );
  }
  assert.throws(
    () => validateArtifactRequest({ path: "report.csv", media_type: "not-a-media-type" }),
    (err: unknown) => err instanceof ApiError && err.kind === "invalid_request",
  );
  assert.throws(
    () => validateArtifactRequest({ path: "x".repeat(257), media_type: "text/csv" }),
    (err: unknown) => err instanceof ApiError && err.kind === "invalid_request",
  );
});

test("buildExecutionRequest: rejects more than 16 artifact requests", () => {
  const artifacts = Array.from({ length: 17 }, (_, i) => ({
    path: `out-${i}.csv`,
    media_type: "text/csv",
  }));
  assert.throws(
    () => buildExecutionRequest({ code: "print(1)", artifacts }),
    (err: unknown) => {
      assert.ok(err instanceof ApiError);
      assert.equal(err.kind, "invalid_request");
      assert.match(err.message, /at most 16 artifacts/);
      return true;
    },
  );
  // Exactly 16 is accepted.
  const req = buildExecutionRequest({ code: "print(1)", artifacts: artifacts.slice(0, 16) });
  assert.equal(req.artifacts.length, 16);
});

test("execute: an invalid artifact request throws before any fetch", async () => {
  const { client, requests } = makeClient(() => jsonResponse(SAMPLE_RESULT));
  await assert.rejects(
    () => client.execute({ code: "print(1)", artifacts: [{ path: "../escape.csv", media_type: "text/csv" }] }),
    (err: unknown) => err instanceof ApiError && err.kind === "invalid_request",
  );
  assert.equal(requests.length, 0);
});

// -- sync execute: bare ExecutionResult --------------------------------------

test("execute: posts JSON with X-Api-Key and returns the BARE ExecutionResult", async () => {
  const { client, requests } = makeClient(() => jsonResponse(SAMPLE_RESULT), {
    kind: "api-key",
    credential: "secret-key",
  });
  const result = await client.execute({ code: "print('hi')" });
  assert.equal(result.id, JOB_ID);
  assert.equal(result.exit_code, 0);
  assert.equal(result.stdout, "hello\n");
  assert.equal(result.timed_out, false);
  // No envelope fields on the bare result.
  assert.equal("schema_version" in result, false);
  assert.equal("state" in result, false);
  assert.equal(requests.length, 1);
  const req = requests[0] as CapturedRequest;
  assert.equal(req.url, "http://127.0.0.1:8080/v1/execute");
  assert.equal(req.method, "POST");
  assert.equal(req.headers["X-Api-Key"], "secret-key");
  assert.equal(req.headers["Content-Type"], "application/json");
  const body = JSON.parse(String(req.body)) as Record<string, unknown>;
  assert.equal(body.schema_version, "v1");
  assert.equal(body.code, "print('hi')");
  assert.equal(body.network, "deny");
});

test("execute: uses Bearer auth for JWT and never sends Idempotency-Key", async () => {
  const { client, requests } = makeClient(() => jsonResponse(SAMPLE_RESULT), {
    kind: "jwt",
    credential: "jwt-token",
  });
  await client.execute({ code: "print(1)", idempotencyKey: "key-1" });
  const req = requests[0] as CapturedRequest;
  assert.equal(req.headers["Authorization"], "Bearer jwt-token");
  assert.equal("X-Api-Key" in req.headers, false);
  assert.equal("Idempotency-Key" in req.headers, false);
});

test("execute: sends no auth headers when unauthenticated", async () => {
  const { client, requests } = makeClient(() => jsonResponse(SAMPLE_RESULT));
  assert.equal(client.hasAuth, false);
  await client.execute({ code: "print(1)" });
  const req = requests[0] as CapturedRequest;
  assert.equal("X-Api-Key" in req.headers, false);
  assert.equal("Authorization" in req.headers, false);
});

// -- async execute: bare UUID + idempotency ----------------------------------

test("executeAsync: returns the bare UUID string and sends Idempotency-Key", async () => {
  const { client, requests } = makeClient(() => jsonResponse(UUID, 202));
  const id = await client.executeAsync({ code: "print(1)", idempotencyKey: "idem-123" });
  assert.equal(typeof id, "string");
  assert.equal(id, UUID);
  const req = requests[0] as CapturedRequest;
  assert.equal(req.url, "http://127.0.0.1:8080/v1/execute/async");
  assert.equal(req.method, "POST");
  assert.equal(req.headers["Idempotency-Key"], "idem-123");
});

test("executeAsync: omits Idempotency-Key when none is given", async () => {
  const { client, requests } = makeClient(() => jsonResponse(UUID, 202));
  await client.executeAsync({ code: "print(1)" });
  assert.equal("Idempotency-Key" in (requests[0] as CapturedRequest).headers, false);
});

// -- error mapping (plain-text bodies) -----------------------------------------

test("error mapping: status -> kind, retryable, plain-text serverMessage", async () => {
  const cases: Array<{
    status: number;
    kind: string;
    retryable: boolean;
  }> = [
    { status: 400, kind: "invalid_request", retryable: false },
    { status: 401, kind: "unauthorized", retryable: false },
    { status: 403, kind: "forbidden", retryable: false },
    { status: 404, kind: "not_found", retryable: false },
    { status: 409, kind: "conflict", retryable: false },
    { status: 429, kind: "rate_limited", retryable: true },
    { status: 503, kind: "capacity", retryable: true },
    { status: 500, kind: "server_error", retryable: false },
  ];
  for (const c of cases) {
    const { client } = makeClient(() => textResponse("plain failure text", c.status));
    await assert.rejects(
      () => client.getExecution(JOB_ID),
      (err: unknown) => {
        assert.ok(err instanceof ApiError);
        assert.equal(err.kind, c.kind);
        assert.equal(err.status, c.status);
        assert.equal(err.retryable, c.retryable);
        assert.equal(err.serverMessage, "plain failure text");
        return true;
      },
    );
  }
});

test("errorFromStatus: parses a JSON envelope body when present", () => {
  const err = errorFromStatus(
    400,
    JSON.stringify({ code: "invalid_request", message: "bad code", retryable: false }),
  );
  assert.equal(err.kind, "invalid_request");
  assert.equal(err.code, "invalid_request");
  assert.equal(err.serverMessage, "bad code");
  assert.equal(err.message, "bad code");
});

test("errorFromStatus: 503 mentioning the queue is still capacity + retryable", () => {
  const err = errorFromStatus(503, "job queue is full");
  assert.equal(err.kind, "capacity");
  assert.equal(err.retryable, true);
});

test("kindFromErrorCode + networkError", () => {
  assert.equal(kindFromErrorCode("resource_limit"), "quota_exceeded");
  assert.equal(kindFromErrorCode("timed_out"), "timed_out");
  assert.equal(kindFromErrorCode("internal"), "server_error");
  assert.equal(kindFromErrorCode(undefined), "unknown");
  const err = networkError();
  assert.equal(err.kind, "network");
  assert.equal(err.status, null);
  assert.equal(err.retryable, true);
});

// -- health / metrics ----------------------------------------------------------

test("health: true on 'ok', false on error status or network failure", async () => {
  const ok = makeClient(() => textResponse("ok"));
  assert.equal(await ok.client.health(), true);
  const bad = makeClient(() => textResponse("boom", 500));
  assert.equal(await bad.client.health(), false);

  const throwingFetch = (async () => {
    throw new Error("down");
  }) as unknown as typeof fetch;
  const down = new CortexEnvClient("http://127.0.0.1:8080", null, { fetchImpl: throwingFetch });
  assert.equal(await down.health(), false);
});

test("metricsText: returns Prometheus text; 403 maps to forbidden", async () => {
  const { client } = makeClient(() => textResponse("# HELP x\ncortexenv_jobs_stored 0\n"));
  const text = await client.metricsText();
  assert.match(text, /cortexenv_jobs_stored 0/);
  const forbidden = makeClient(() => textResponse("metrics require the operator role", 403));
  await assert.rejects(() => forbidden.client.metricsText(), (err: unknown) => {
    assert.ok(err instanceof ApiError);
    assert.equal(err.kind, "forbidden");
    return true;
  });
});

// -- executions ------------------------------------------------------------------

test("getExecution: returns JobStatus", async () => {
  const { client, requests } = makeClient(() =>
    jsonResponse({ status: "completed", result: SAMPLE_RESULT }),
  );
  const status = await client.getExecution(JOB_ID);
  assert.equal(status.status, "completed");
  if (status.status === "completed") assert.equal(status.result.stdout, "hello\n");
  assert.equal((requests[0] as CapturedRequest).url, `http://127.0.0.1:8080/v1/executions/${JOB_ID}`);
});

test("listExecutions: limit + cursor query params and next_cursor", async () => {
  const { client, requests } = makeClient(() =>
    jsonResponse({ jobs: [jobRecord()], next_cursor: "cursor-9" }),
  );
  const page = await client.listExecutions(10, "cursor-1");
  assert.equal(page.jobs.length, 1);
  assert.equal(page.next_cursor, "cursor-9");
  const url = (requests[0] as CapturedRequest).url;
  assert.match(url, /\/v1\/executions\?limit=10&cursor=cursor-1/);
  const { client: c2, requests: r2 } = makeClient(() => jsonResponse({ jobs: [], next_cursor: null }));
  await c2.listExecutions();
  assert.match((r2[0] as CapturedRequest).url, /limit=20/);
  assert.doesNotMatch((r2[0] as CapturedRequest).url, /cursor=/);
});

test("cancelExecution: returns the updated JobRecord", async () => {
  const { client, requests } = makeClient(() => jsonResponse(jobRecord("cancelled")));
  const record = await client.cancelExecution(JOB_ID);
  assert.equal(record.id, JOB_ID);
  assert.equal(record.state, "cancelled");
  assert.equal((requests[0] as CapturedRequest).url, `http://127.0.0.1:8080/v1/executions/${JOB_ID}/cancel`);
  assert.equal((requests[0] as CapturedRequest).method, "POST");
});

test("deleteExecution: 204 resolves; approvalId sends X-Approval-Id", async () => {
  const { client, requests } = makeClient(() => new StubResponse(204, "", ""));
  await client.deleteExecution(JOB_ID);
  assert.equal((requests[0] as CapturedRequest).method, "DELETE");
  assert.equal("X-Approval-Id" in (requests[0] as CapturedRequest).headers, false);

  const gated = makeClient(() => new StubResponse(204, "", ""));
  await gated.client.deleteExecution(JOB_ID, { approvalId: UUID });
  assert.equal((gated.requests[0] as CapturedRequest).headers["X-Approval-Id"], UUID);
});

// -- artifacts ---------------------------------------------------------------------

test("uploadArtifact: headers + raw body, returns the manifest entry", async () => {
  const entry = { path: "out.csv", media_type: "text/csv", size_bytes: 5, sha256: "a".repeat(64) };
  const { client, requests } = makeClient(() => jsonResponse(entry, 201));
  const bytes = new TextEncoder().encode("a,b\n1,2");
  const got = await client.uploadArtifact(JOB_ID, "out.csv", "text/csv", bytes);
  assert.deepEqual(got, entry);
  const req = requests[0] as CapturedRequest;
  assert.equal(req.url, `http://127.0.0.1:8080/v1/executions/${JOB_ID}/artifacts`);
  assert.equal(req.headers["X-Artifact-Name"], "out.csv");
  assert.equal(req.headers["Content-Type"], "text/csv");
  assert.deepEqual(req.body, bytes);
});

test("downloadArtifact: returns Uint8Array bytes + media type", async () => {
  const { client } = makeClient(() => textResponse("a,b\n1,2", 200, "text/csv"));
  const { data, mediaType } = await client.downloadArtifact("a".repeat(64));
  assert.equal(mediaType, "text/csv");
  assert.equal(new TextDecoder().decode(data), "a,b\n1,2");
  assert.ok(data instanceof Uint8Array);
});

// -- audit ---------------------------------------------------------------------------

test("listAudit: limit + numeric cursor query params", async () => {
  const { client, requests } = makeClient(() => jsonResponse({ events: [], next_cursor: null }));
  const page = await client.listAudit(5, 42);
  assert.deepEqual(page.events, []);
  assert.match((requests[0] as CapturedRequest).url, /\/v1\/audit\?limit=5&cursor=42/);
});

// -- approvals --------------------------------------------------------------------------

test("approvals: create/list/get/approve/deny wire shapes", async () => {
  const record = {
    id: UUID,
    action: "delete_job",
    job_id: JOB_ID,
    target: JOB_ID,
    requested_by: "alice",
    reason: "cleanup",
    status: "pending",
    created_at: "2026-12-09T10:00:00Z",
    expires_at: "2026-12-09T10:15:00Z",
    decided_by: null,
    decided_at: null,
    consumed: false,
  };
  const { client, requests } = makeClient((req) => {
    if (req.method === "POST" && req.url.endsWith("/v1/approvals")) return jsonResponse(record, 201);
    if (req.method === "GET" && req.url.endsWith("/v1/approvals")) {
      return jsonResponse({ approvals: [record] });
    }
    return jsonResponse(record);
  });
  const created = await client.createApproval({ action: "delete_job", jobId: JOB_ID, target: JOB_ID, reason: "cleanup" });
  assert.equal(created.id, UUID);
  assert.equal(created.status, "pending");
  const createBody = JSON.parse(String((requests[0] as CapturedRequest).body)) as Record<string, unknown>;
  assert.equal(createBody.action, "delete_job");
  assert.equal(createBody.job_id, JOB_ID);
  assert.equal(createBody.expires_in_secs, null);

  const listed = await client.listApprovals();
  assert.equal((listed as { approvals: unknown[] }).approvals.length, 1);
  const one = await client.getApproval(UUID);
  assert.equal(one.id, UUID);
  const approved = await client.approveApproval(UUID);
  assert.equal(approved.id, UUID);
  const approveReq = requests[requests.length - 1] as CapturedRequest;
  assert.match(approveReq.url, /\/v1\/approvals\/.+\/approve$/);
  assert.equal(String(approveReq.body), "{}");
  await client.denyApproval(UUID);
  const denyReq = requests[requests.length - 1] as CapturedRequest;
  assert.match(denyReq.url, /\/v1\/approvals\/.+\/deny$/);
});

// -- waitFor / followJob ------------------------------------------------------------

test("waitFor: polls until a terminal status", async () => {
  const statuses: JobStatus[] = [
    { status: "running" },
    { status: "running" },
    { status: "completed", result: SAMPLE_RESULT },
  ];
  let calls = 0;
  const { client } = makeClient(() => jsonResponse(statuses[Math.min(calls++, statuses.length - 1)]));
  const status = await client.waitFor(JOB_ID, { pollIntervalMs: 5, timeoutMs: 5000 });
  assert.equal(status.status, "completed");
  assert.equal(calls, 3);
});

test("waitFor: rejects with timed_out ApiError after the timeout", async () => {
  const { client } = makeClient(() => jsonResponse({ status: "running" }));
  await assert.rejects(() => client.waitFor(JOB_ID, { pollIntervalMs: 5, timeoutMs: 20 }), (err: unknown) => {
    assert.ok(err instanceof ApiError);
    assert.equal(err.kind, "timed_out");
    return true;
  });
});

test("followJob: with auth configured it uses the WebSocket with ?token= and reports transport", async () => {
  // Fake WebSocket: records the URL and delivers one terminal frame,
  // like the real server stream. Restored afterwards so other tests
  // see the real global WebSocket (or none).
  const RealWebSocket = (globalThis as Record<string, unknown>).WebSocket;
  class FakeWebSocket {
    static lastUrl: string | null = null;
    onmessage: ((event: { data: string }) => void) | null = null;
    onerror: (() => void) | null = null;
    onclose: (() => void) | null = null;
    constructor(url: string) {
      FakeWebSocket.lastUrl = url;
      queueMicrotask(() => {
        this.onmessage?.({ data: JSON.stringify({ status: "completed", result: SAMPLE_RESULT }) });
      });
    }
    close(): void {
      /* no-op */
    }
  }
  (globalThis as Record<string, unknown>).WebSocket = FakeWebSocket;
  try {
    const { client } = makeClient(() => jsonResponse({ status: "completed", result: SAMPLE_RESULT }), {
      kind: "api-key",
      credential: "secret-key",
    });
    const seen: JobStatus[] = [];
    const transports: string[] = [];
    await new Promise<void>((resolve) => {
      client.followJob(
        JOB_ID,
        {
          onStatus: (s) => {
            seen.push(s);
            if (s.status === "completed") resolve();
          },
          onError: () => undefined,
          onTransport: (t) => transports.push(t),
        },
        { pollIntervalMs: 5 },
      );
    });
    assert.deepEqual(transports, ["websocket"]);
    assert.equal(seen.length, 1);
    assert.equal(seen[0]?.status, "completed");
    assert.ok(FakeWebSocket.lastUrl?.includes(`id=${JOB_ID}`));
    assert.ok(FakeWebSocket.lastUrl?.includes("token=secret-key"));
  } finally {
    (globalThis as Record<string, unknown>).WebSocket = RealWebSocket;
  }
});

test("followJob: a 404 while polling finishes as failed 'execution not found'", async () => {
  // No global WebSocket in this test, so followJob polls immediately
  // (no WS retry delays). Restored afterwards.
  const RealWebSocket = (globalThis as Record<string, unknown>).WebSocket;
  (globalThis as Record<string, unknown>).WebSocket = undefined;
  try {
    const { client } = makeClient(() => textResponse("execution not found", 404), {
      kind: "api-key",
      credential: "secret-key",
    });
    const finalStatus = await new Promise<JobStatus>((resolve) => {
      client.followJob(
        JOB_ID,
        {
          onStatus: (s) => {
            if (s.status !== "running") resolve(s);
          },
          onError: () => undefined,
        },
        { pollIntervalMs: 5 },
      );
    });
    assert.equal(finalStatus.status, "failed");
    if (finalStatus.status === "failed") assert.equal(finalStatus.error, "execution not found");
  } finally {
    (globalThis as Record<string, unknown>).WebSocket = RealWebSocket;
  }
});

// -- streamUrl / terminal states ------------------------------------------------------

test("streamUrl: http->ws, https->wss, with ?id= (and ?token= when auth is configured)", () => {
  const http = new CortexEnvClient("http://127.0.0.1:8080", null);
  assert.equal(http.streamUrl(JOB_ID), `ws://127.0.0.1:8080/v1/stream?id=${JOB_ID}`);
  const https = new CortexEnvClient("https://example.test:8443/", null);
  assert.equal(https.streamUrl(JOB_ID), `wss://example.test:8443/v1/stream?id=${JOB_ID}`);
  const def = new CortexEnvClient("", null);
  assert.equal(def.streamUrl(JOB_ID), `ws://127.0.0.1:8080/v1/stream?id=${JOB_ID}`);
  const authed = new CortexEnvClient("http://127.0.0.1:8080", { kind: "api-key", credential: "secret-key" });
  assert.equal(
    authed.streamUrl(JOB_ID),
    `ws://127.0.0.1:8080/v1/stream?id=${JOB_ID}&token=secret-key`,
  );
});

test("isTerminalState: completed/failed/timed_out/cancelled/expired are terminal", () => {
  for (const s of ["completed", "failed", "timed_out", "cancelled", "expired"] as const) {
    assert.equal(isTerminalState(s), true);
  }
  for (const s of ["queued", "starting", "running"] as const) {
    assert.equal(isTerminalState(s), false);
  }
});

test("setBaseUrl / setAuth update the client", async () => {
  const { client, requests } = makeClient(() => jsonResponse({ status: "running" }));
  client.setBaseUrl("http://localhost:9090/");
  client.setAuth({ kind: "api-key", credential: "k2" });
  assert.equal(client.hasAuth, true);
  await client.getExecution(JOB_ID);
  assert.equal((requests[0] as CapturedRequest).url, `http://localhost:9090/v1/executions/${JOB_ID}`);
  assert.equal((requests[0] as CapturedRequest).headers["X-Api-Key"], "k2");
  client.setAuth(null);
  assert.equal(client.hasAuth, false);
});
