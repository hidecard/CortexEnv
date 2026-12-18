# n8n integration (example)

`cortexenv-execute.workflow.json` is an importable n8n workflow:
Manual Trigger → Code node (builds one `ExecutionRequestV1` body) →
HTTP Request node (`POST /v1/execute`).

## Setup

1. In n8n: **Workflows → Import from File**, choose
   `cortexenv-execute.workflow.json`.
2. Set environment variables for the n8n process (or replace the
   expressions with n8n credentials):
   - `CORTEXENV_URL` — base URL of the CortexEnv server, e.g.
     `http://localhost:8080` (no trailing slash).
   - `CORTEXENV_API_KEY` — an API key for the server. Omit the
     header only when the server runs without auth (trusted dev).
3. Edit the Code node to change `runtime` (`python`, `javascript`,
   `typescript`, `shell`, `r`, `julia`, `c`, `cpp`, `go`, `rust`,
   `wasm`) and `code`, or feed them from an earlier node.
4. Execute the workflow. The HTTP node output is the bare
   `ExecutionResult` (`exit_code`, `stdout`, `stderr`, `timed_out`,
   `duration_ms`, `artifacts`).

Notes:

- Sync `/v1/execute` does not honor `Idempotency-Key`. For
  retry-safe queueing use `POST /v1/execute/async` (202, bare job
  UUID) plus polling `GET /v1/executions/{id}`; see
  `docs/openapi-v1.yaml`.
- Error responses are plain-text bodies with the HTTP status
  (400/401/429/503), not JSON envelopes.

Status: example integration, validated locally by
`scripts/validate-integrations.py` (JSON shape, endpoint, auth
header). Not run against a live n8n instance in this repo's CI.
