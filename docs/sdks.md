# SDKs (Phase 13)

Client libraries for the frozen v1 API (`docs/openapi-v1.yaml`). Both
SDKs are thin wrappers over the HTTP API — no execution happens in the
SDK itself. See each SDK's README for install and usage.

| SDK | Location | Notes |
| --- | --- | --- |
| Python | `sdks/python/` | stdlib only (`urllib`), `unittest` tests |
| TypeScript | `sdks/typescript/` | zero runtime deps (global `fetch`), `node:test` tests |

## Shared behavior

- **Auth:** API key (`X-Api-Key`) or JWT (`Authorization: Bearer …`).
- **Requests:** v1 contract (`schema_version: "v1"`, `runtime`,
  `resources`, …). `runtime_version` / `entrypoint` / `workspace`
  are null (reserved); `target` is `local`; network is `deny`.
- **Sync execute returns the bare `ExecutionResult`** (`{id,
  exit_code, stdout, stderr, timed_out, duration_ms, completed_at,
  artifacts}`) — not the `ExecutionResultV1` envelope. The OpenAPI
  doc used to say otherwise; it was corrected in Phase 13 after
  reading the handler (`crates/sandbox-api/src/lib.rs`).
- **Async execute returns the bare job UUID** (202). Poll
  `get_execution` / `wait_for` until the job is terminal.
- **Idempotency:** `Idempotency-Key` is honored only on
  `POST /v1/execute/async`. Same key + same request returns the same
  job id (202); same key + different request is a 409.
- **Errors:** the API returns plain-text bodies with an HTTP status
  (the `ErrorEnvelope` object only appears inside
  `ExecutionResultV1.error`). SDKs map status → typed errors:
  400 `invalid_request`, 401 `unauthorized`, 403 `forbidden`, 404
  `not_found`, 409 `conflict`, 429 `rate_limited`, 503
  `capacity_unavailable`. 429/503 are retryable.
- **Artifacts:** up to 16 artifact requests per execution (relative
  paths, `type/subtype` media types). They are collected only when
  the server has a durable store; otherwise the manifest stays
  empty. (The OpenAPI doc used to claim non-empty artifact requests
  are rejected; that was wrong — validation accepts them.)
- **Streaming:** `GET /v1/stream` sends `JobStatus` JSON over
  WebSocket. A handshake cannot carry auth headers, so both SDKs
  append the credential as a `?token=<redacted> query parameter on the
  stream URL (`stream_url()` / `streamUrl()`, Phase 18), validated
  server-side through the same API-key/JWT path as header auth and
  never logged. The TypeScript SDK's `followJob()` uses the live
  stream when a global `WebSocket` exists (with reconnect + polling
  fallback); the Python SDK has no WebSocket client (`urllib`), so
  it polls via `wait_for()` and leaves the live stream to the
  caller's own WS client using `stream_url()`.

## The web client's role

`web/src/api/client.ts` is the reference client the SDKs were
extracted from and kept consistent with. It is a browser client;
the SDKs are the standalone equivalents for Python and Node.
