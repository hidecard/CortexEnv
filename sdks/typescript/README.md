# @cortexenv/sdk

TypeScript SDK for the CortexEnv Execution API v1 (local node).
Zero runtime dependencies — global `fetch` + `crypto.randomUUID` only.
Node 24+ (runs directly via Node type stripping; only erasable
TypeScript syntax is used — no enums, no parameter properties).

Standalone extraction of `web/src/api/client.ts` (+ `errors.ts`,
`stream.ts`, `types.ts`), with the same behavior except where the Rust
handlers contradict the web client / OpenAPI doc — in those cases the
code wins (see "Verified divergences").

## Install

No build step, no dependencies. Copy `sdks/typescript/` or import it
directly:

```ts
import { CortexEnvClient } from "@cortexenv/sdk";
```

```json
// package.json
{ "type": "module" }
```

```bash
node --test test/client.test.ts   # run the tests (31 tests, all passing)
npm run typecheck                 # typecheck (uses the web workspace's TypeScript)
```

## Quickstart

```ts
import { CortexEnvClient } from "@cortexenv/sdk";

const client = new CortexEnvClient("http://127.0.0.1:8080", {
  kind: "api-key",
  credential: process.env.CORTEXENV_API_KEY ?? "",
});

if (!(await client.health())) throw new Error("server is down");

// Synchronous execution — returns the BARE ExecutionResult.
const result = await client.execute({
  code: "print(2 + 2)",
  runtime: "python",
});
console.log(result.stdout); // "4\n"

// Async: queue, then poll until terminal.
const jobId = await client.executeAsync({
  code: "print(2 + 2)",
  idempotencyKey: "my-job-001",
});
const final = await client.waitFor(jobId, { pollIntervalMs: 1000, timeoutMs: 300_000 });
if (final.status === "completed") console.log(final.result.stdout);
else console.error(final.error);
```

## Auth

Pass credentials in the constructor (or `setAuth()` later); the client
never stores anything itself.

```ts
// API key -> X-Api-Key header
new CortexEnvClient(baseUrl, { kind: "api-key", credential: "…" });
// JWT -> Authorization: Bearer <token>
new CortexEnvClient(baseUrl, { kind: "jwt", credential: "…" });
// No auth (trusted local dev only)
new CortexEnvClient(baseUrl, null);
```

When auth is configured on the server, unauthenticated requests get
401. Roles matter: listing all executions and `/metrics` need
Operator+; `/v1/audit` needs Administrator; artifact upload needs
Developer.

## API

| Method | Endpoint | Returns |
| --- | --- | --- |
| `health()` | `GET /health` | `boolean` (`"ok"` → true; any error → false) |
| `metricsText()` | `GET /metrics` | Prometheus text |
| `execute(opts)` | `POST /v1/execute` | bare `ExecutionResult` |
| `executeAsync(opts)` | `POST /v1/execute/async` | job id `string` (bare UUID) |
| `getExecution(id)` | `GET /v1/executions/:id` | `JobStatus` |
| `listExecutions(limit?, cursor?)` | `GET /v1/executions` | `{ jobs, next_cursor }` |
| `cancelExecution(id)` | `POST /v1/executions/:id/cancel` | updated `JobRecord` |
| `deleteExecution(id, { approvalId }?)` | `DELETE /v1/executions/:id` | `void` (204) |
| `uploadArtifact(jobId, name, mediaType, bytes)` | `POST /v1/executions/:id/artifacts` | manifest entry |
| `downloadArtifact(sha256)` | `GET /v1/artifacts/:sha256` | `{ data: Uint8Array, mediaType }` |
| `listAudit(limit?, cursor?)` | `GET /v1/audit` | `{ events, next_cursor }` |
| `createApproval / listApprovals / getApproval / approveApproval / denyApproval` | `POST/GET /v1/approvals…` | `ApprovalRecord` |
| `waitFor(jobId, { pollIntervalMs?, timeoutMs? })` | polls `GET /v1/executions/:id` | terminal `JobStatus` |
| `followJob(jobId, callbacks, { pollIntervalMs? })` | WS or polling | `FollowHandle` (`stop()`) |
| `streamUrl(jobId)` | — | `ws(s)://…/v1/stream?id=…` |

`ExecuteOptions`: `code` (required), `runtime` (`python` default |
`javascript` | `wasm` | `shell` | `typescript` | `r` | `julia` |
`c` | `cpp` | `go` | `rust`), `mode` (`analyze` default | `script`),
`limits` (partial `ResourceLimits`, merged over `DEFAULT_LIMITS`),
`idempotencyKey` (async only), `artifacts` (see below).

Every request has a 30 s fetch timeout (`timeoutMs` constructor
option). Pass `fetchImpl` in the constructor options to inject a
custom `fetch` (used by the tests).

## Idempotency

`Idempotency-Key` is honored **only** by `POST /v1/execute/async`:
same key + same request → 202 with the same job id; same key +
different request → 409 (`conflict`). The sync handler never reads
the header, so `execute()` never sends it even if `idempotencyKey`
is given.

## Error handling

```ts
import { ApiError } from "@cortexenv/sdk";

try {
  await client.getExecution(id);
} catch (err) {
  if (err instanceof ApiError) {
    console.log(err.kind, err.status, err.retryable, err.serverMessage);
  }
}
```

Error responses are **plain-text bodies with an HTTP status**, not
JSON. Status → kind: 400 `invalid_request`, 401 `unauthorized`,
403 `forbidden`, 404 `not_found`, 409 `conflict`, 429 `rate_limited`
(retryable), 503 `capacity` (retryable — queue full or no free slot),
5xx `server_error`. `err.serverMessage` holds the raw server text;
`err.code` is set only if the body happens to be an error envelope.
`kindFromErrorCode()` maps an `ExecutionResultV1.error.code` to a kind.

## Streaming / polling

`followJob(jobId, { onStatus, onError, onTransport? })` follows a job
until it is terminal. The server sends the `JobStatus` snapshot every
100 ms over `GET /v1/stream?id=…` until terminal — it does **not**
send incremental stdout/stderr, so output appears when the run
finishes.

**WebSocket auth (Phase 18):** a WebSocket cannot send custom
headers, so the client appends its credential as a `?token=<redacted>
query parameter on the stream URL (`streamUrl()`), and the server
validates it through the same API-key/JWT path as header auth. The
server never logs the query string (request log records the path
only) — but the token is in the URL, so never log or share it.
`followJob()` uses the live stream whenever a global `WebSocket`
exists, with up to 4 reconnect attempts, then falls back to polling
`GET /v1/executions/:id` once a second. `waitFor()` always polls.

`JobStatus` collapses states: queued/starting/running all read as
`"running"`; timed_out/cancelled/expired all read as `"failed"` with
a fixed message (`"execution timed out"` / `"execution was
cancelled"` / `"execution expired"`). A non-zero exit also reads as
`"failed"` (Phase 17) with error `"execution exited with code N"`
and the `result` kept, so the traceback survives. If a job disappears
mid-stream the server sends `{"status":"not_found"}`; `followJob()`
maps that to a failed status.

## Artifacts (request-time)

Non-empty artifact requests are **accepted** by the server (the
OpenAPI claim that they are rejected is stale — verified in code).
`execute()` / `executeAsync()` accept up to 16 artifact requests,
client-side validated the same way as the server
(`validateArtifactRequest()` in `client.ts`, mirroring
`ArtifactRequest::validate()`):

- path: relative, non-empty, ≤ 256 chars, no NUL/backslash, no
  leading `.`, no `..`, no root; media_type: `type/subtype`,
  non-empty, ≤ 128 chars. Invalid entries throw `ApiError`
  (`invalid_request`) before any fetch.
- At most 10 MiB collected per artifact (`MAX_ARTIFACT_BYTES`).

Caveat: artifacts are collected only for Python, and only when the
server has a durable store — otherwise the request is accepted but
the manifest comes back empty (sync: staging is skipped silently).
Uploading bytes directly with `uploadArtifact()` (Developer role)
always stores them and returns the manifest entry.

## Limits

`DEFAULT_LIMITS`: timeout 60 s, 1 CPU, 256 MiB, 32 processes,
64 file descriptors, 1 MiB output. Server-validated ranges:
timeout_ms 1..300000, cpu_quota_millis 100..64000, memory_bytes
65536..8 GiB, process_count 1..4096, file_descriptors 1..4096,
output_bytes 1..16 MiB; code non-empty, max 16 MiB. `network` is
always sent as `"deny"`: the local JavaScript/Python adapters reject
anything else (400). `runtime_version`, `entrypoint`, `workspace`
must stay `null` and `target` must be `"local"` — anything else is
rejected as an unsupported feature.

## Verified divergences (code wins)

Verified against `crates/sandbox-api/src/lib.rs`,
`crates/sandbox-common/src/contract/{mod,validation}.rs` and
`crates/sandbox-runtime/src/{javascript,python}.rs`:

1. `POST /v1/execute` returns the **bare `ExecutionResult`**, not the
   `ExecutionResultV1` envelope in the OpenAPI doc / web client
   typing (`lib.rs` `execute`, `Result<Json<ExecutionResult>, …>`).
   `execute()` is typed accordingly; `ExecutionResultV1` is kept in
   `types.ts` for reference only.
2. `GET /v1/executions/:id` returns **`JobStatus`**, not
   `ExecutionResultV1` as the OpenAPI doc claims.
3. The OpenAPI `AsyncAccepted` object `{id, status}` is wrong:
   async returns the **bare UUID** as JSON.
4. **Artifacts are not rejected** — up to 16 validated requests are
   accepted (`ExecutionRequest::validate`, `MAX_ARTIFACTS = 16`);
   sync staging exists in the handler. The OpenAPI "rejected until
   artifact I/O is implemented" note is stale.
5. **Network `loopback` is not honored** — the JS/Python adapters
   reject any `network != deny` with 400.
6. `DELETE /v1/executions/:id` may require an approved approval
   (`X-Approval-Id` header, 403 otherwise) when the server runs with
   `CORTEXENV_REQUIRE_DELETE_APPROVAL` — the web client has no
   support for this; this SDK takes `approvalId`.
7. `DEFAULT_LIMITS` (60 s / 256 MiB, from the web client) differs
   from the Rust `ResourceLimits::default()` (5 s / 128 MiB).

## Tests

```bash
node --test test/client.test.ts   # 31 tests, all passing (stub fetch only)
npm run typecheck                 # tsc --noEmit, clean
```

No live server is needed: every test injects a stub `fetch`.
