// Shared helpers for the E2E specs. Every UI test uses a fresh browser
// context (fresh sessionStorage), so tests are independent; jobs are
// distinguished by a unique marker printed to stdout.
//
// RATE LIMIT NOTE (server bug, see docs/frontend-e2e.md): the live API's
// global limiter is configured `.per_second(10).burst_size(20)`, but in
// tower_governor 0.4.3 `per_second(n)` sets a *period* of n seconds —
// the effective limit is burst 20, sustained 1 request / 10 s. A whole
// suite therefore drains the bucket. These helpers retry 429s (honouring
// `x-ratelimit-after`) wherever the app does not already tolerate them
// (job polling swallows transient errors; single-shot loads do not), and
// history/usage specs seed their data via the API instead of a UI run
// each. `npm run test:e2e` also starts a fresh server per spec file so
// each file gets a full burst.

import {
  expect,
  type APIRequestContext,
  type APIResponse,
  type Page,
} from "@playwright/test";

export const E2E_API_KEY = process.env.E2E_API_KEY ?? "e2e-test-key-123";
export const E2E_API_URL =
  process.env.E2E_API_URL ?? "http://127.0.0.1:18080";

/** English text the app shows for a 429 (error.rate_limited). */
export const RATE_LIMIT_TEXT = "Too many requests. Please wait a moment and try again.";

/** One refill tick of the server's global limiter (1 req / 10 s). */
const REFILL_WAIT_MS = 11_000;

/** Short unique marker, e.g. `e2e-a1b2c3d4`. Safe to print from Python. */
export function marker(prefix = "e2e"): string {
  return `${prefix}-${Math.random().toString(16).slice(2, 10)}`;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** Seconds to wait after a 429, from the response headers if present. */
export function retryAfterSeconds(res: APIResponse): number {
  const h = res.headers();
  const raw = h["x-ratelimit-after"] ?? h["retry-after"];
  const n = raw ? Number(raw) : NaN;
  return Number.isFinite(n) && n > 0 ? Math.ceil(n) : 10;
}

/**
 * Call the API, retrying 429s (up to 8 times) with the server's own
 * retry-after delay. Other statuses are returned as-is.
 */
export async function apiCall(
  fn: () => Promise<APIResponse>,
  maxRetries = 8,
): Promise<APIResponse> {
  let last: APIResponse | null = null;
  for (let attempt = 0; attempt <= maxRetries; attempt++) {
    const res = await fn();
    last = res;
    if (res.status() !== 429) return res;
    if (attempt === maxRetries) return res;
    await sleep((retryAfterSeconds(res) + 1) * 1000);
  }
  return last as APIResponse;
}

/** Minimal v1 execution request body (mirrors the web client's builder). */
export function executionBody(
  code: string,
  limits: Record<string, unknown> = {},
): Record<string, unknown> {
  return {
    schema_version: "v1",
    id: crypto.randomUUID(),
    runtime: "python",
    runtime_version: null,
    mode: "analyze",
    entrypoint: null,
    workspace: null,
    code,
    resources: {
      timeout_ms: 30_000,
      cpu_quota_millis: 1000,
      memory_bytes: 256 * 1024 * 1024,
      process_count: 32,
      file_descriptors: 64,
      output_bytes: 1024 * 1024,
      ...limits,
    },
    network: "deny",
    artifacts: [],
    target: "local",
  };
}

const KEY_HEADER = { "X-Api-Key": E2E_API_KEY };

/**
 * Create a completed job via the API (async submit + 429-tolerant poll)
 * and return its id. Used to seed history/usage tests without spending
 * a UI run (and its WebSocket attempts) per test.
 */
export async function seedCompletedJob(
  request: APIRequestContext,
  code: string,
): Promise<string> {
  const res = await apiCall(() =>
    request.post(`${E2E_API_URL}/v1/execute/async`, {
      headers: { ...KEY_HEADER, "Content-Type": "application/json" },
      data: executionBody(code),
    }),
  );
  expect(res.status()).toBe(202);
  const jobId = (await res.json()) as string;
  const deadline = Date.now() + 120_000;
  for (;;) {
    const poll = await apiCall(() =>
      request.get(`${E2E_API_URL}/v1/executions/${jobId}`, { headers: KEY_HEADER }),
    );
    expect(poll.status()).toBe(200);
    const body = (await poll.json()) as { status: string; error?: string };
    if (body.status === "completed") return jobId;
    if (body.status === "failed") {
      throw new Error(`seed job ${jobId} failed: ${body.error}`);
    }
    if (Date.now() > deadline) throw new Error(`seed job ${jobId} did not complete`);
    await sleep(1000);
  }
}

/** Sign in with an API key and wait for the Analysis tab to render. */
export async function login(page: Page, key: string = E2E_API_KEY): Promise<void> {
  await page.goto("/#/login");
  await page.locator("#login-cred").fill(key);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.locator(".code-editor")).toBeVisible();
}

/**
 * Like login(), but retries the sign-in when the server rate-limits the
 * credential check (the list call behind sign-in is single-shot in the
 * app, so a 429 would otherwise fail the test).
 */
export async function loginWithRetry(
  page: Page,
  key: string = E2E_API_KEY,
): Promise<void> {
  await page.goto("/#/login");
  for (let attempt = 1; attempt <= 4; attempt++) {
    await page.locator("#login-cred").fill(key);
    await page.getByRole("button", { name: "Sign in" }).click();
    try {
      await expect(page.locator(".code-editor")).toBeVisible({ timeout: 15_000 });
      return;
    } catch {
      const alert = page.locator(".login-card [role='alert']");
      const text = (await alert.textContent()) ?? "";
      if (text.includes("Too many requests") && attempt < 4) {
        await page.waitForTimeout(REFILL_WAIT_MS);
        continue;
      }
      throw new Error(`login failed (attempt ${attempt}): ${text}`);
    }
  }
}

/** Fill the editor and submit; wait for the run to reach `want`. */
async function submitAndWait(
  page: Page,
  code: string,
  want: RegExp,
): Promise<string> {
  const status = page.locator(".run-card .status-line");
  const errorBox = page.locator(".run-card .error-box");
  for (let attempt = 1; attempt <= 3; attempt++) {
    await page.locator(".run-card .btn-primary").click();
    try {
      await expect(status).toHaveText(want, { timeout: 30_000 });
      return (await status.textContent()) ?? "";
    } catch {
      const errText = (await errorBox.textContent()) ?? "";
      if (errText.includes("Too many requests") && attempt < 3) {
        // The submit itself was rate-limited; the job never started.
        await page.waitForTimeout(REFILL_WAIT_MS);
        continue;
      }
      throw new Error(
        `run did not reach ${want} (attempt ${attempt}): ` +
          `status=${(await status.textContent()) ?? ""} error=${errText}`,
      );
    }
  }
  throw new Error("unreachable");
}

/**
 * Fill the code editor and run; wait until the status line reports
 * completion. Returns the status line text.
 */
export async function runCode(page: Page, code: string): Promise<string> {
  await page.locator(".code-editor").fill(code);
  const status = await submitAndWait(page, code, /completed/);
  expect(status).toMatch(/completed in /);
  return status;
}

/** Run code and wait for the run to reach a terminal state (any). */
export async function runCodeToTerminal(page: Page, code: string): Promise<string> {
  await page.locator(".code-editor").fill(code);
  // Terminal states the UI reports: "completed in …" or "failed — …".
  return submitAndWait(page, code, /completed|failed/);
}
