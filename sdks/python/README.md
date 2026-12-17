# CortexEnv Python SDK

Stdlib-only Python client for the CortexEnv Execution API v1. No
third-party dependencies — `urllib` only. Python >= 3.10.

## Install

```bash
pip install -e .
```

Or copy the `cortexenv/` package into your project; it has no imports
outside the standard library.

## Quickstart

```python
from cortexenv import CortexEnvClient, ResourceLimits

client = CortexEnvClient("http://127.0.0.1:8080", api_key="...")

# Synchronous execution — returns the bare ExecutionResult.
result = client.execute("print('hello')")
print(result.stdout, result.exit_code, result.duration_ms)

# Async: queue a job, then poll until it finishes.
job_id = client.execute_async("print('hello')")
status = client.wait_for(job_id, poll_interval=1.0, timeout=120.0)
if status.status == "completed":
    print(status.result.stdout)
else:
    print("failed:", status.error)
```

## Auth

Pass **one** credential; the API key takes precedence when both are given.

```python
CortexEnvClient(base_url, api_key="...")   # sends X-Api-Key
CortexEnvClient(base_url, jwt="...")       # sends Authorization: Bearer <JWT>
```

Credentials are only ever placed in request headers. The client never
logs them (or any request/response content).

## Sync vs async — read this first

The server's sync handler (`POST /v1/execute`, `lib.rs` line 1403)
returns `Json<ExecutionResult>` — the **bare inner result**
`{id, exit_code, stdout, stderr, timed_out, duration_ms, completed_at,
artifacts}` — **not** the `ExecutionResultV1` envelope
`{schema_version, state, result, error, artifacts}` that the OpenAPI
doc (and the web client's `execute()` typing) claims. The code wins:
`client.execute()` parses and returns the bare `ExecutionResult`.

`POST /v1/execute/async` returns **202 with the bare UUID as the JSON
body** (not an object); `client.execute_async()` returns that UUID string.

`GET /v1/executions/:id` returns a `JobStatus`:
`{"status": "running"}` for queued/starting/running jobs,
`{"status": "completed", "result": ...}`, or
`{"status": "failed", "error": "..."}`. Timed-out, cancelled and
expired jobs all surface as `failed` with the messages
"execution timed out" / "execution was cancelled" / "execution expired".
A non-zero exit also surfaces as `failed` (Phase 17) with error
`"execution exited with code N"` and the `result` kept on the status
(exit code + stdout/stderr), so the traceback is not lost.

## Idempotency

`Idempotency-Key` is honored **only** on `POST /v1/execute/async`:
same key + same request → 202 with the same job id; same key +
different request → 409 `ConflictError`. The sync endpoint does not
read the header at all, so `execute()` takes no idempotency key.

```python
job_id = client.execute_async(code, idempotency_key="run-2026-12-09-001")
```

## Error handling

Error responses are **plain-text bodies with an HTTP status** (handlers
return `(StatusCode, String)`), not a JSON envelope. The envelope object
only appears inside `ExecutionResultV1.error`. Statuses map to typed
exceptions (all subclasses of `CortexEnvError`, with `.status`,
`.code`, `.message`, `.retryable`):

| Status | Exception | Retryable |
| ------ | --------- | --------- |
| 400 | `InvalidRequestError` | no |
| 401 | `UnauthorizedError` | no |
| 403 | `ForbiddenError` | no |
| 404 | `NotFoundError` | no |
| 409 | `ConflictError` | no |
| 408 | `TimeoutError` (server: execution timed out) | no |
| 429 | `RateLimitedError` | yes |
| 503 | `CapacityError` (no slot / queue full) | yes |
| other 5xx | `ServerError` | no |

Client-side failures: `TimeoutError` (socket timeout — the job may
still be running server-side) and `NetworkError` (server unreachable,
retryable).

```python
from cortexenv import CortexEnvError, NotFoundError, RateLimitedError

try:
    status = client.get_execution(job_id)
except NotFoundError:
    print("no such job, or it is not yours")  # server does not distinguish
except RateLimitedError as e:
    print("back off and retry:", e)
except CortexEnvError as e:
    print(e.status, e.message)
```

## Streaming / polling

`GET /v1/stream?id=...` is a WebSocket that sends a `JobStatus` JSON
every 100 ms until the job is terminal, then closes. `urllib` cannot
speak WebSocket, so this SDK gives you two options:

- `client.stream_url(job_id)` — builds the `ws://` / `wss://` URL for
  your own WebSocket client (http → ws, https → wss). When the client
  holds a credential it is appended as a `?token=<redacted> query
  parameter (Phase 18): a handshake cannot carry auth headers, so the
  server accepts the same API-key/JWT credential in the query string
  and validates it through the same path as header auth. The server
  never logs the query string — but the token is in the URL, so never
  log or share it.
- `client.wait_for(job_id, poll_interval=1.0, timeout=...)` — HTTP
  polling fallback. Raises `TimeoutError` if the timeout elapses (the
  job keeps running).

## Limits and defaults

`ResourceLimits` defaults match the web client's `DEFAULT_LIMITS`
(timeout 60 s, 1 CPU, 256 MiB, 32 processes, 64 fds, 1 MiB output).
Ranges are validated client-side before sending:

- `timeout_ms` 1–300000, `cpu_quota_millis` 100–64000,
  `memory_bytes` 65536–8 GiB, `process_count` 1–4096,
  `file_descriptors` 1–4096, `output_bytes` 1–16 MiB.
- Code must be non-empty and ≤ 16 MiB; `runtime` is one of `wasm`,
  `javascript`, `python`, `shell`, `typescript`, `r`, `julia`,
  `c`, `cpp`, `go`, `rust`; `runtime_version`, `entrypoint` and
  `workspace` must stay `null` and `target` stays `"local"` — the
  server rejects non-null / `remote` values with 400.
- `network` defaults to `"deny"`. `"loopback"` is a valid wire value;
  the local executor only enforces `deny`, so send `deny` unless you
  know the node enforces loopback. (`"allowlist"` is not a plain
  string on the wire — it serializes as `{"allowlist": [...]}` — so
  this SDK does not accept it as a string.)

**Artifact requests:** contrary to the OpenAPI description, the server
does NOT reject non-empty artifact requests — `ExecutionRequest::validate`
accepts up to 16, validating each path (relative, no `.`/`..`, ≤ 256
chars) and media type (`type/subtype`). You may pass them to
`execute()` / `execute_async()` as `ArtifactRequest(path, media_type)`
(the sync handler stages collection when a durable store exists);
they default to `[]`.

## Other endpoints

```python
client.health()                          # GET /health -> bool ("ok")
client.metrics_text()                    # GET /metrics, Operator+ -> str
client.list_executions(limit=20, cursor=None)  # {jobs, next_cursor}
client.cancel_execution(job_id)          # -> JobRecord
client.delete_execution(job_id)          # 204; terminal jobs only
client.delete_execution(job_id, approval_id="...")  # X-Approval-Id gate
client.upload_artifact(job_id, "report.csv", "text/csv", b"...")
client.download_artifact(sha256)         # -> (bytes, media_type)
client.list_audit(limit=20, cursor=None) # Administrator only; numeric cursor
client.create_approval("delete_job", target, reason, job_id=...)
client.list_approvals() / get_approval(id)
client.approve_approval(id) / client.deny_approval(id)
```

`delete_execution` on a non-terminal job is a 409; deleting someone
else's job is 403 (Administrator only). Cancelling a terminal job is a
409; cancelling a running job returns the current record and the worker
finalizes it to `failed` with error `"execution was cancelled"` (only a
queued/starting cancel reaches `cancelled` — the contract pinned by
`async_job_cancel_queued_then_running` in the API tests).

## Tests

```bash
python3 -m unittest discover -s sdks/python/tests -v   # stub server only: 32 tests, 31 pass, 1 skipped
CORTEXENV_TEST_BASE_URL=http://127.0.0.1:8080 python3 -m unittest discover -s sdks/python/tests -v
```

The skipped test is the live smoke test — it runs only when
`CORTEXENV_TEST_BASE_URL` points at a real server.
