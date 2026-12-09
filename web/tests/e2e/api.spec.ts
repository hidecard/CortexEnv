// HTTP-level E2E: the same flows the UI drives, exercised with no
// browser at all (Playwright `request` fixture). This is the suite that
// still runs when no browser binary is available in the VM — run it
// with `npm run test:e2e:api`.
// Level honestly labelled: API-level E2E (live server, real HTTP),
// not browser E2E. Browser coverage lives in login/run/history/
// usage/a11y.spec.ts (project `chromium`).
//
// RATE LIMIT NOTE: the server's global limiter is burst 20, sustained
// 1 req / 10 s (see docs/frontend-e2e.md), so every call here goes
// through `apiCall`, which retries 429s honouring `x-ratelimit-after`.
import { expect, test, type APIRequestContext } from "@playwright/test";
import {
  E2E_API_KEY,
  E2E_API_URL,
  apiCall,
  executionBody,
  marker,
} from "./helpers";

const KEY_HEADER = { "X-Api-Key": E2E_API_KEY };
const JSON_HEADERS = { ...KEY_HEADER, "Content-Type": "application/json" };

async function pollJob(
  request: APIRequestContext,
  id: string,
  want: string,
  timeoutMs = 120_000,
): Promise<Record<string, unknown>> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const res = await apiCall(() =>
      request.get(`${E2E_API_URL}/v1/executions/${id}`, { headers: KEY_HEADER }),
    );
    expect(res.status()).toBe(200);
    const body = (await res.json()) as Record<string, unknown>;
    if (body.status === want) return body;
    if (body.status === "failed" && want !== "failed") {
      throw new Error(`job ${id} failed: ${JSON.stringify(body.error)}`);
    }
    if (Date.now() > deadline) throw new Error(`job ${id} did not reach ${want}`);
    await new Promise((r) => setTimeout(r, 1000));
  }
}

test("health is ok and the API requires auth", async ({ request }) => {
  const health = await apiCall(() => request.get(`${E2E_API_URL}/health`));
  expect(health.status()).toBe(200);
  expect((await health.text()).trim()).toBe("ok");

  const noKey = await apiCall(() =>
    request.get(`${E2E_API_URL}/v1/executions?limit=1`),
  );
  expect(noKey.status()).toBe(401);
  const badKey = await apiCall(() =>
    request.get(`${E2E_API_URL}/v1/executions?limit=1`, {
      headers: { "X-Api-Key": "wrong-key" },
    }),
  );
  expect(badKey.status()).toBe(401);
  const ok = await apiCall(() =>
    request.get(`${E2E_API_URL}/v1/executions?limit=1`, { headers: KEY_HEADER }),
  );
  expect(ok.status()).toBe(200);
  const body = (await ok.json()) as { jobs: unknown[]; next_cursor: unknown };
  expect(Array.isArray(body.jobs)).toBe(true);
});

test("sync execute runs Python and returns stdout", async ({ request }) => {
  const m = marker("sync");
  const res = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/execute`, {
      headers: JSON_HEADERS,
      data: executionBody(`print("sync ${m}")`),
    }),
  );
  expect(res.status()).toBe(200);
  const body = (await res.json()) as {
    exit_code: number;
    stdout: string;
    stderr: string;
    timed_out: boolean;
  };
  expect(body.exit_code).toBe(0);
  expect(body.timed_out).toBe(false);
  expect(body.stdout).toContain(`sync ${m}`);
});

test("sync execute rejects a malformed v1 contract", async ({ request }) => {
  const bad = executionBody('print("x")');
  bad.runtime = "cobol";
  const res = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/execute`, {
      headers: JSON_HEADERS,
      data: bad,
    }),
  );
  expect(res.status()).toBe(400);
});

test("async execute completes and appears in history", async ({ request }) => {
  const m = marker("async");
  const res = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/execute/async`, {
      headers: JSON_HEADERS,
      data: executionBody(`print("async ${m}")`),
    }),
  );
  expect(res.status()).toBe(202);
  const jobId = (await res.json()) as string;
  expect(typeof jobId).toBe("string");

  const done = await pollJob(request, jobId, "completed");
  const result = done.result as { stdout: string; exit_code: number };
  expect(result.exit_code).toBe(0);
  expect(result.stdout).toContain(`async ${m}`);

  const list = await apiCall(() =>
    request.get(`${E2E_API_URL}/v1/executions?limit=100`, { headers: KEY_HEADER }),
  );
  const { jobs } = (await list.json()) as {
    jobs: { id: string; state: string }[];
  };
  const found = jobs.find((j) => j.id === jobId);
  expect(found?.state).toBe("completed");
});

test("async execute records a non-zero exit as failed, traceback in stderr", async ({ request }) => {
  const m = marker("fail");
  const res = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/execute/async`, {
      headers: JSON_HEADERS,
      data: executionBody(`raise RuntimeError("boom ${m}")`),
    }),
  );
  expect(res.status()).toBe(202);
  const jobId = (await res.json()) as string;
  // Phase 17: a non-zero exit is a failed job — the error names the
  // exit code, and the failed shape keeps the result (exit code +
  // traceback) so the UI can still show it.
  const done = await pollJob(request, jobId, "failed");
  expect(done.error).toContain("execution exited with code 1");
  const result = done.result as { exit_code: number; stdout: string; stderr: string };
  expect(result.exit_code).toBe(1);
  expect(result.stderr).toContain(`boom ${m}`);

  const del = await apiCall(() =>
    request.delete(`${E2E_API_URL}/v1/executions/${jobId}`, { headers: KEY_HEADER }),
  );
  expect(del.status()).toBe(204);
  const gone = await apiCall(() =>
    request.get(`${E2E_API_URL}/v1/executions/${jobId}`, { headers: KEY_HEADER }),
  );
  expect(gone.status()).toBe(404);
});

test("a job that exceeds its timeout reports failed", async ({ request }) => {
  const res = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/execute/async`, {
      headers: JSON_HEADERS,
      data: executionBody("import time\ntime.sleep(30)", { timeout_ms: 5_000 }),
    }),
  );
  expect(res.status()).toBe(202);
  const jobId = (await res.json()) as string;
  const done = await pollJob(request, jobId, "failed");
  expect(String(done.error ?? "").toLowerCase()).toContain("timed out");
});

test("cancel stops a running job", async ({ request }) => {
  const res = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/execute/async`, {
      headers: JSON_HEADERS,
      data: executionBody("import time\ntime.sleep(60)"),
    }),
  );
  expect(res.status()).toBe(202);
  const jobId = (await res.json()) as string;
  // The single-job GET maps queued/starting/running to status "running",
  // and cancelled to status "failed" with error "execution was cancelled"
  // (see job_status in the API crate) — so poll for that failed shape.
  const cancel = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/executions/${jobId}/cancel`, {
      headers: KEY_HEADER,
    }),
  );
  expect(cancel.status()).toBe(200);
  const deadline = Date.now() + 120_000;
  for (;;) {
    const poll = await apiCall(() =>
      request.get(`${E2E_API_URL}/v1/executions/${jobId}`, { headers: KEY_HEADER }),
    );
    expect(poll.status()).toBe(200);
    const body = (await poll.json()) as { status: string; error?: string };
    if (body.status === "failed" && (body.error ?? "").includes("cancelled")) return;
    if (body.status === "completed") {
      throw new Error(`job ${jobId} completed before cancel took effect`);
    }
    if (Date.now() > deadline) {
      throw new Error(`job ${jobId} was not cancelled in time: ${JSON.stringify(body)}`);
    }
    await new Promise((r) => setTimeout(r, 1000));
  }
});

test("metrics are readable with this key", async ({ request }) => {
  const res = await apiCall(() =>
    request.get(`${E2E_API_URL}/metrics`, { headers: KEY_HEADER }),
  );
  expect(res.status()).toBe(200);
  expect(await res.text()).toContain("cortexenv_");
});

test("approval flow: request then approve a finalize_result", async ({ request }) => {
  const m = marker("appr");
  const run = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/execute/async`, {
      headers: JSON_HEADERS,
      data: executionBody(`print("approval ${m}")`),
    }),
  );
  expect(run.status()).toBe(202);
  const jobId = (await run.json()) as string;
  await pollJob(request, jobId, "completed");

  const created = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/approvals`, {
      headers: JSON_HEADERS,
      data: {
        action: "finalize_result",
        job_id: jobId,
        target: `job ${jobId.slice(0, 8)}`,
        reason: "e2e approval check",
        expires_in_secs: null,
      },
    }),
  );
  expect(created.status()).toBe(201);
  const record = (await created.json()) as { id: string; status: string };
  expect(record.status).toBe("pending");

  const approved = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/approvals/${record.id}/approve`, {
      headers: JSON_HEADERS,
      data: {},
    }),
  );
  expect(approved.status()).toBe(200);
  const after = (await approved.json()) as { status: string };
  expect(after.status).toBe("approved");
});

test("unknown routes and methods fail closed", async ({ request }) => {
  const res = await apiCall(() =>
    request.get(`${E2E_API_URL}/v1/definitely-not-a-route`, { headers: KEY_HEADER }),
  );
  expect(res.status()).toBe(404);
});
