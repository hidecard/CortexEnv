# Observability (Phase 7)

## Logs — structured JSON

Both binaries (`cortexenv` server and CLI) emit one JSON object per log
line on stdout via `tracing-subscriber` (`sandbox_api::observability::
init_logging`). Filter with `CORTEXENV_LOG` (or `RUST_LOG`), default
`info`. Example:

```json
{"timestamp":"2026-12-09T01:25:24.791Z","level":"INFO","fields":{"message":"http_response","request_id":"aab66ce3-490a-4bf5-ad4b-fc3d9df5f22a","method":"POST","path":"/v1/execute","status":200,"duration_ms":3},"target":"sandbox_api::observability"}
```

- `CORTEXENV_LOG=debug` — per-request spans plus runtime debug logs.
- `CORTEXENV_LOG=sandbox_api=debug,sandbox_runtime=info` — per-crate
  filtering (standard `EnvFilter` syntax).
- Secrets are redacted before logging (`redact.rs`); execution
  stdout/stderr and artifact bytes are never logged.

## Correlation IDs

- Every HTTP response carries `x-request-id` (UUID, set by
  `SetRequestIdLayer`, echoed by `PropagateRequestIdLayer`). Clients
  should send their own `x-request-id` and it is preserved.
- The request middleware logs one `http_request` span and one
  `http_response` line per request with `request_id`, `method`, `path`,
  `status`, `duration_ms`.
- Query strings are never logged — only the path. That is what makes
  the WebSocket `?token=<redacted> auth safe to use (Phase 18): the
  credential cannot appear in server logs even though it travels in
  the stream URL. Never log a stream URL yourself either.
- Execution results carry the same id as `ExecutionResult.id`; async
  jobs are addressed by job id (`/v1/executions/:id`). Join logs →
  metrics → audit by `request_id` / `job_id`.
- Audit events (`GET /v1/audit`, Administrator only) carry `job_id` and
  a hash chain; see `docs/auth-and-audit.md`.

## Metrics — `GET /metrics` (Operator+ only, Phase 6)

Prometheus text format, rendered by `ApiMetrics`. Counters:

| Metric | Meaning |
|---|---|
| `cortexenv_api_requests_total` | HTTP requests through the auth middleware |
| `cortexenv_executions_started_total` / `_completed_total` / `_failed_total` | Execution lifecycle |
| `cortexenv_executions_timed_out_total` | Deadline expiries |
| `cortexenv_executions_resource_killed_total` | Executions terminated by the deadline/resource kill path (equals timeouts: the child process group is killed when the deadline fires) |
| `cortexenv_executions_cancelled_total` / `_retried_total` | Cancel / transient-retry counts |
| `cortexenv_executions_isolation_failed_total` | Isolation setup failures |
| `cortexenv_queue_rejected_total` | Submissions rejected because the queue was full |
| `cortexenv_queue_wait_ms_sum` / `_count` | Queue latency (histogram approximated by sum+count) |
| `cortexenv_execution_duration_ms_sum` / `_count` | Runtime duration |
| `cortexenv_artifacts_uploaded_total` / `_downloaded_total` | Artifact transfers (Phase 7) |
| `cortexenv_audit_events_total` | Audit events appended (Phase 7) |
| `cortexenv_auth_failures_total` | 401 rejections (Phase 7) |
| `cortexenv_retention_jobs_deleted_total` / `_artifacts_deleted_total` | Retention sweep deletions (Phase 7) |
| `cortexenv_approvals_requested_total` | Destructive-action approvals requested (Phase 9) |
| `cortexenv_approvals_blocked_total` | Destructive actions blocked for lack of approval (Phase 9) |

Gauges: `cortexenv_queue_depth`, `cortexenv_worker_heartbeat_age_seconds`,
`cortexenv_jobs_stored`, `cortexenv_jobs_in_flight`,
`cortexenv_cold_start_ms` (process start → router ready; 0 when unset,
set once by the server binary).

## OpenTelemetry export (Phase 14 — wired, verified)

Set `CORTEXENV_OTLP_ENDPOINT` to a collector base URL (for example
`http://127.0.0.1:4318`) and the server exports traces and metrics as
OTLP/HTTP+JSON; without the variable, export is disabled and JSON
logs + Prometheus cover observability. Implementation:
`crates/sandbox-api/src/otel.rs` — `OtelConfig` from the environment
(`CORTEXENV_OTLP_ENDPOINT`, `CORTEXENV_OTEL_SERVICE_NAME` default
`cortexenv`, `CORTEXENV_OTEL_METRICS_INTERVAL_SECS` default 60),
`install_from_env()` installs the tracer/meter providers and the
`tracing-opentelemetry` layer in `init_logging()`; `OtelMetrics`
mirrors every `ApiMetrics` counter as an OTLP counter/histogram
(`cortexenv.api.requests`, `cortexenv.executions.started/completed`,
`cortexenv.execution.duration_ms`, `cortexenv.audit.events`, …).

Spans: `execute.sync` / `execute.async` / `job.run` (with `job_id`,
`language`, `principal` attributes) plus the `http_request` span the
middleware already emitted. The exporter appends the signal paths
(`/v1/traces`, `/v1/metrics`) to the configured base URL itself.

Verification (Phase 14): unit tests in `otel.rs` include
`otel_export_reaches_local_stub_collector` — a real in-test OTLP
receiver asserting span names/attributes, `service.name`, and a
counter value of 1 — and the live server was smoke-tested against a
stub collector on `127.0.0.1:4318`: one `POST /v1/execute` produced
`http_request` + `execute.sync` spans and the `cortexenv.*` metrics
at the stub. Notes: the OTLP exporter uses the blocking reqwest
client (the async client deadlocks under the thread-based
`BatchSpanProcessor` in the current-thread runtime); `shutdown()` is
called from `main.rs` at exit so the batch processor flushes.

## Dashboards and alerts

- `monitoring/prometheus-rules.yml` — alert rules (see below).
- `monitoring/grafana-dashboard.json` — Grafana dashboard sketch
  (import, then point the Prometheus datasource at the `/metrics`
  endpoint through the reverse proxy).
- Operations guide (TLS, runbooks, capacity, SLOs):
  `docs/operations.md`.
