# Durable Jobs, Queue, and Artifacts (Phase 5)

Async executions are durable jobs, not in-memory entries. When
`CORTEXENV_DATA_DIR` is set, jobs, results, and artifacts survive a service
restart. Without it the API runs in memory-only mode (same API, no
persistence).

## Data directory layout

```text
<data dir>/
  schema.json                  {"schema_version": 2}
  jobs/<uuid>.json             one JobRecord per job
  idempotency/<sha256>.json    {"job_id", "request_hash"}
  artifacts/<sha256>           content-addressed artifact bytes
  artifacts/<sha256>.json      artifact metadata (owner, expiry)
  workers/heartbeat-<n>.json   worker heartbeat timestamps
  backups/pre-migration-<ts>/  full copy taken before a schema migration
  audit/audit.jsonl            append-only audit log (Phase 6)
```

Job records are written atomically (tmp file + rename + fsync). The store
is a single-node file-backed equivalent of a durable database; a PostgreSQL
migration is a future option, not a requirement for the current deployment.

## Lifecycle

```
Queued -> Starting -> Running -> Completed | Failed | TimedOut | Cancelled
Queued -> Cancelled
Running/Starting -> Queued   (transient-failure retry only)
```

Transitions are validated (`transition_allowed`); illegal transitions return
`409 Conflict`. Terminal states: `Completed`, `Failed`, `TimedOut`,
`Cancelled`, `Expired`.

## Queue and workers

- `POST /v1/execute/async` inserts a `Queued` record and enqueues the job id
  on a bounded channel (`CORTEXENV_JOB_QUEUE_CAPACITY`, default 128). A full
  queue fails fast with `503 job queue is full`.
- A dispatcher task dequeues ids and spawns one worker task per job; workers
  are bounded by the execution-slot semaphore
  (`CORTEXENV_MAX_CONCURRENT_EXECUTIONS`).
- The per-principal execution permit is held from submit until the job
  finishes, so queued jobs count against the principal quota.
- Workers record a heartbeat every 5 seconds
  (`workers/heartbeat-dispatcher.json`).

## Cancellation

`POST /v1/executions/:id/cancel`

- Queued/Starting: transitions directly to `Cancelled`.
- Running: marks `cancel_requested` and aborts the inner execution task; the
  Python child is killed by `kill_on_drop` plus the process-group guard, and
  the worker finalizes the job as `Cancelled`.

## Idempotency

`Idempotency-Key: <key>` on `POST /v1/execute/async`:

- Same key + same request (language/code/limits/network/artifacts; the
  request id is excluded because legacy clients do not supply one) returns
  the original job id with `202`.
- Same key + different request returns `409`.

## Retry

Only infrastructure failures are retried: `Isolation` and `Internal` errors,
up to 3 attempts, with a 100 ms × attempt backoff. User-code failures
(non-zero exit, compile errors, timeouts) are terminal and are never retried.

## Artifacts

- Runtime collection (Python only): the request's `artifacts` list names
  workspace-relative files. On exit 0 the runtime copies each file (max
  10 MiB) to a staging directory content-addressed by SHA-256 and returns
  the manifest (path, media type, size, sha256). Missing, oversized, or
  escaping paths are skipped.
- `POST /v1/executions/:id/artifacts` uploads raw bytes
  (`X-Artifact-Name`, `Content-Type`); returns `201` with the manifest entry.
- `GET /v1/artifacts/:sha256` downloads bytes (owner-checked).
- Artifacts expire after `CORTEXENV_ARTIFACT_TTL_DAYS` (default 30).

## History and retention

- `GET /v1/executions?limit=&cursor=` — newest-first, owner-scoped,
  cursor pagination (limit 1–100, default 20).
- `DELETE /v1/executions/:id` — terminal jobs only (`409` otherwise).
- An hourly sweeper deletes terminal jobs older than
  `CORTEXENV_JOB_RETENTION_DAYS` (default 30) and expired artifacts.

## Orphan recovery

On open, jobs left `Running`/`Starting` by a previous process become
`Failed` with `interrupted by service restart`; jobs left `Queued` are
re-enqueued.

## Graceful draining

On SIGTERM/SIGINT the server stops the HTTP listener, closes the queue to
new submissions, and waits for in-flight jobs up to
`CORTEXENV_SHUTDOWN_GRACE_SECS` (default 30) before exiting.

## Backup, restore, migration

```bash
cortexenv backup --data-dir ./data --out ./backups
# -> ./backups/backup-<unix-ts>/ (full copy + manifest.json with SHA-256 per file)

cortexenv restore --backup ./backups/backup-<ts> --data-dir ./data
# verifies every manifest checksum first; refuses a non-empty destination
# unless --force is given

cortexenv migrate --data-dir ./data
# migrates the schema (takes a pre-migration backup first); rollback is a
# restore of that backup

cortexenv jobs --data-dir ./data [--limit 20]
```

Migration v1 → v2 adds `attempts`, `max_attempts`, `cancel_requested`, and
`queue_wait_ms` to job records (v1 files parse with serde defaults; the
migration rewrites them with the fields materialized). A data directory
with a schema newer than the binary supports fails closed at open time.
