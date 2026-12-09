// Playwright end-to-end tests for the CortexEnv Analyst frontend.
// - The `chromium` project drives the real UI in a headless browser
//   against a live local API server + the built frontend (vite preview).
// - The `api` project drives the same flows at the HTTP level with no
//   browser (Playwright `request` fixture) — the fallback when no
//   browser binary is available; see tests/e2e/api.spec.ts.
// - The API server is the prebuilt debug binary
//   `../target/debug/cortexenv-server` (the working tree does not
//   currently compile — see docs/frontend-e2e.md). Rebuild it with
//   `cargo build -p sandbox-api --bin cortexenv-server` once the tree
//   is green; the tests pick the binary up automatically.
// - Servers are started by Playwright (webServer below), one fresh API
//   server per `playwright test` invocation (fresh rate-limit bucket —
//   see docs/frontend-e2e.md). `reuseExistingServer` is false on
//   purpose: a reused server may already have a drained bucket. Kill
//   any server already on 18080/4173 before running.

import { defineConfig, devices } from "@playwright/test";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");

export const E2E_API_PORT = 18080;
export const E2E_API_URL = `http://127.0.0.1:${E2E_API_PORT}`;
export const E2E_WEB_PORT = 4173;
export const E2E_WEB_URL = `http://127.0.0.1:${E2E_WEB_PORT}`;
// Test-only credential. The server is local-only (127.0.0.1) and the
// data dir is scratch; never use this key outside E2E runs.
export const E2E_API_KEY = process.env.E2E_API_KEY ?? "e2e-test-key-123";

const apiOnly = process.env.E2E_API_ONLY === "1";

const apiServer = {
  command: path.resolve(repoRoot, "target", "debug", "cortexenv-server"),
  url: `${E2E_API_URL}/health`,
  // No reuse: a reused server may already have a drained rate-limit
  // bucket (burst 20, 1 req / 10 s sustained). Each Playwright run gets
  // a fresh server — and a fresh bucket. Kill any server already on
  // 18080/4173 before running.
  reuseExistingServer: false,
  timeout: 30_000,
  env: {
    CORTEXENV_BIND: `127.0.0.1:${E2E_API_PORT}`,
    CORTEXENV_API_KEY: E2E_API_KEY,
    CORTEXENV_SECURITY_MODE: "trusted",
    CORTEXENV_DATA_DIR: path.resolve(__dirname, "tests", "e2e", ".data"),
  },
};

const webServer = apiOnly
  ? [apiServer]
  : [
      apiServer,
      {
        // Direct binary, not `npx`: npx startup is very slow in this VM
        // (registry checks) and Playwright's webServer wait times out.
        // --host 127.0.0.1: `localhost` resolves to ::1 first here, so a
        // bare preview is unreachable on the E2E baseURL (127.0.0.1).
        command: "./node_modules/.bin/vite preview --port 4173 --strictPort --host 127.0.0.1",
        url: E2E_WEB_URL,
        reuseExistingServer: false,
        timeout: 60_000,
        env: { CORTEXENV_API_URL: E2E_API_URL },
      },
    ];

export default defineConfig({
  testDir: "./tests/e2e",
  // 429 retries can wait out several 10 s refill ticks; keep generous.
  timeout: 180_000,
  expect: { timeout: 10_000 },
  fullyParallel: false,
  workers: 1,
  retries: 0,
  reporter: [["list"]],
  use: {
    baseURL: E2E_WEB_URL,
    trace: "on-first-retry",
  },
  projects: [
    {
      name: "chromium",
      testIgnore: /api\.spec\.ts/,
      use: { ...devices["Desktop Chrome"] },
    },
    {
      name: "api",
      testMatch: /api\.spec\.ts/,
    },
  ],
  webServer,
});
