# MCP server (Phase 13)

`cortexenv-mcp` exposes the CortexEnv v1 API as
[Model Context Protocol](https://modelcontextprotocol.io/) tools over
stdio (newline-delimited JSON-RPC 2.0). It is a thin client: it forwards
every tool call to the HTTP API and never executes code itself.
Authentication, roles, quotas, and tenant isolation are enforced by the
API server.

## Running it

```sh
cargo run -p sandbox-mcp --bin cortexenv-mcp
```

Configuration (environment):

| Variable | Meaning | Default |
| --- | --- | --- |
| `CORTEXENV_BASE_URL` | API base URL | `http://127.0.0.1:8080` |
| `CORTEXENV_API_KEY` | API-key credential (preferred when set) | — |
| `CORTEXENV_JWT` | JWT credential (used when no API key is set) | — |

Nothing but JSON-RPC responses is written to stdout; diagnostics go to
stderr. `--help` and `--version` are supported.

Example client configuration (Claude Desktop `mcpServers`):

```json
{
  "mcpServers": {
    "cortexenv": {
      "command": "/path/to/cortexenv-mcp",
      "env": {
        "CORTEXENV_BASE_URL": "http://127.0.0.1:8080",
        "CORTEXENV_API_KEY": "…"
      }
    }
  }
}
```

## Tools

| Tool | Maps to |
| --- | --- |
| `cortexenv_health` | `GET /health` |
| `cortexenv_execute` | `POST /v1/execute` (sync; returns the bare `ExecutionResult`) |
| `cortexenv_execute_async` | `POST /v1/execute/async` (202, bare job UUID; `idempotency_key` supported) |
| `cortexenv_get_execution` | `GET /v1/executions/:id` (poll until terminal) |
| `cortexenv_list_executions` | `GET /v1/executions?limit=&cursor=` |
| `cortexenv_cancel_execution` | `POST /v1/executions/:id/cancel` |
| `cortexenv_delete_execution` | `DELETE /v1/executions/:id` |
| `cortexenv_upload_artifact` | `POST /v1/executions/:id/artifacts` (bytes as `data_base64`) |
| `cortexenv_download_artifact` | `GET /v1/artifacts/:sha256` (bytes as `data_base64`) |
| `cortexenv_list_audit` | `GET /v1/audit` (Administrator only) |
| `cortexenv_create_approval` | `POST /v1/approvals` |
| `cortexenv_approve_approval` | `POST /v1/approvals/:id/approve` |
| `cortexenv_deny_approval` | `POST /v1/approvals/:id/deny` |

`execute`/`execute_async` accept `code`, `runtime` (`python` /
`javascript` / `wasm` / `shell` / `typescript` / `r` / `julia` /
`c` / `cpp` / `go` / `rust`), `mode` (`analyze` / `script`), resource
limits (`timeout_ms`, `cpu_quota_millis`, `memory_bytes`,
`process_count`, `file_descriptors`, `output_bytes` — same defaults as
the web client), and up to 16 `artifacts` (`{path, media_type}`,
relative paths). Network is always `deny`.

There is no stream tool: `GET /v1/stream` sends `JobStatus` JSON over
WebSocket, and WebSocket upgrades cannot carry auth headers from a
browser. MCP clients should poll `cortexenv_get_execution` instead
(the Python and TypeScript SDKs do the same via `wait_for`).

## Errors

- Argument problems (missing/invalid tool arguments, unknown tool)
  are JSON-RPC errors (`-32602`).
- API failures are tool results with `isError: true` and a message
  like `CortexEnv API error: not_found (HTTP 404): execution not found`.
  The error code mapping matches the HTTP statuses (400
  `invalid_request`, 401 `unauthorized`, 403 `forbidden`, 404
  `not_found`, 409 `conflict`, 429 `rate_limited`, 503
  `capacity_unavailable`).

## Tests

```sh
cargo test -p sandbox-mcp
```

16 unit tests (protocol handling, tool schemas, error mapping, stub-API
calls) plus 1 stdio integration test that spawns the real binary
against a stub HTTP server.
