# Durable quota accounting (Phase 14)

## What is durable now

The **daily execution quota** survives restarts. Usage is stored in
`<data-dir>/quota/usage.json` (`crates/sandbox-api/src/quota.rs`,
`DurableQuota`): per-day UTC buckets, one counter per principal and
one per org, written atomically (temp file + rename + fsync) under a
single lock. Every admitted sync/async execution records one count
(`check_and_record`, checked in `execute` after request parsing and in
`execute_async` after the idempotency lookup, so replaying an async
submission does not consume quota twice).

- `GET /v1/quota` returns today's counts and the configured limits for
  the caller: `{principal, org, executions_today,
  executions_today_org, daily_limit_per_principal, daily_limit_per_org}`.
  Anonymous callers (no auth configured) see the `anonymous` bucket.
- Limits: `CORTEXENV_DAILY_EXECUTION_LIMIT_PER_PRINCIPAL` and
  `CORTEXENV_DAILY_EXECUTION_LIMIT_PER_ORG` (default `0` = unlimited).
  Exceeding a limit returns `429` with `Retry-After`.
- Recovery: a missing counter file rebuilds silently from today's jobs
  in the durable `JobStore` (principal counts only — a `JobRecord`
  stores its owner but no org, so org counts rebuild as 0 and resume
  from new executions). A corrupt file warns and rebuilds the same
  way instead of failing the server start. Pruning keeps today and
  yesterday only.

## Per-project daily quota (Phase 16)

Projects (`docs/projects.md`) have their own daily execution limit,
counted in the same counter file: each day bucket also carries a
`projects` map keyed by project UUID string. Every admitted sync/async
execution submitted with a `project_id` counts once against the
project's limit, in addition to the caller's per-principal and
per-org limits; all three are checked together before any counter
moves, so a rejection on one scope consumes no quota on the others.
Exceeding the project limit returns `429` naming the project.

- `GET /v1/projects/:id/quota` returns the project's usage vs limits:
  `{project_id, project, executions_today, daily_execution_limit,
  storage_bytes_used, storage_limit_bytes}`.
- Project counts rebuild from the job store like principal counts
  (`JobRecord` stores the project id), so a lost counter file recovers
  today's per-project counts for async jobs. Sync executions under a
  project live in the counter file alone, as with principal counts.

The project storage limit is enforced separately (see
`docs/projects.md`): artifact bytes attributed to the project, uploads
refused with `413` when they would exceed it.

- **Per-principal request-rate token buckets** (`auth.rs`) — short-lived
  burst control; losing them on restart only briefly loosens the rate
  limit, and rebuilding them from disk would add write amplification
  per request.
- **Per-principal/org concurrency permits** — permits are held by live
  tasks; a restart interrupts the jobs anyway, so there is nothing to
  restore.

## What is still single-node only

Two servers sharing one data directory would each enforce their own
counts: both read/write the same `usage.json`, but there is no locking
across processes and no cross-node coordination — the last writer wins
and counts can be lost or double-counted under concurrent writes.
True distributed accounting needs a shared store (Redis, a database,
or a leader-elected counter) and is not done; the durable file is the
single-node step toward it. Deploy one API server per data directory
until then.

## Tests

`quota.rs` unit tests (7: record/rebuild/prune/corrupt-file/limits)
plus one HTTP test (limit 1: second sync execute → `429`,
`/v1/quota` shows 1). See `PHASE14.md` in the workspace for the full
Phase 14 report.
