// Express template: run untrusted code through a CortexEnv server.
//
// Example only (Phase 27, TODO 412) — syntax-checked in local
// validation, not run against a live Express deployment. Copy it as a
// starting point and add your own auth, rate limiting, and validation
// before exposing it.
//
// Environment:
//   CORTEXENV_URL      Base URL of the CortexEnv API
//                      (default http://127.0.0.1:8080)
//   CORTEXENV_API_KEY  API key for the CortexEnv server (if configured)
//
// Run (Node 18+ for global fetch):
//   npm install
//   node server.js

import express from "express";

const app = express();
app.use(express.json({ limit: "1mb" }));

const CORTEXENV_URL = process.env.CORTEXENV_URL ?? "http://127.0.0.1:8080";
const CORTEXENV_API_KEY = process.env.CORTEXENV_API_KEY ?? "";

async function execute(language, code) {
  const headers = { "Content-Type": "application/json" };
  if (CORTEXENV_API_KEY) {
    headers.Authorization = `Bearer ${CORTEXENV_API_KEY}`;
  }
  let response;
  try {
    response = await fetch(`${CORTEXENV_URL}/v1/execute`, {
      method: "POST",
      headers,
      body: JSON.stringify({ language, code }),
      signal: AbortSignal.timeout(60_000),
    });
  } catch (error) {
    return [502, { error: `CortexEnv unreachable: ${error.message}` }];
  }
  const text = await response.text();
  try {
    return [response.status, JSON.parse(text)];
  } catch {
    return [response.status, { error: text }];
  }
}

app.post("/run", async (req, res) => {
  const { language = "python", code = "" } = req.body ?? {};
  if (!code) {
    return res.status(400).json({ error: "code is required" });
  }
  const [status, result] = await execute(language, code);
  return res.status(status).json(result);
});

app.get("/health", (_req, res) => {
  res.json({ status: "ok" });
});

const port = Number(process.env.PORT ?? 3000);
app.listen(port, "127.0.0.1", () => {
  console.log(`template listening on http://127.0.0.1:${port}`);
});
