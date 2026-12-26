# Redis distributed queue (Phase 30, TODO 389)

Optional replacement for the Phase 29 claim-file coordination.
When `CORTEXENV_REDIS_URL` is set, the API pushes async job ids
to a Redis list and workers claim them from Redis — no shared
filesystem needed for queue/claim coordination.

## How it works

- Keys (prefix `cortexenv`): `cortexenv:queue` (list),
  `cortexenv:processing` (list), `cortexenv:claim:<job-id>`
  (string with lease TTL).
- Submit: API inserts the durable job record, then `RPUSH`es the
  job id. Enqueue failure fails the job closed (503 + record
  marked failed) instead of stranding it queued forever.
  Backpressure counts `LLEN cortexenv:queue` against the same
  queue capacity; an unreachable Redis at submit time is a 503.
- Claim: worker `BLMOVE queue → processing` (atomic — exactly
  one winner, same semantics as claim files), then
  `SET claim:<id> <worker> NX PX <lease>` (default lease 120 s).
  A duplicate enqueue of a job another worker owns is dropped.
- Settle: terminal state → `LREM processing` + owner-checked
  claim delete (compare-and-delete Lua; an expired-lease worker
  cannot delete the new owner's claim). Transient runtime error
  → job returns to the queue for another attempt.
- Reap: workers periodically return processing entries whose
  claim lease expired (worker died mid-job) to the queue. The
  claiming worker re-checks the record state, so re-queueing a
  job that already finished is harmless.
- Startup: the API re-pushes jobs left `Queued` in the store, so
  a Redis flush/restart does not strand them.

Job records and artifacts still live in the shared data
directory; Redis carries queue/claim state only. Workers still
need the data directory (shared volume) for records/artifacts —
what Redis removes is the atomic-`create_new` filesystem
requirement and the polling claim scan.

## Configuration

```sh
# API (implies external-worker mode; unreachable Redis at
# startup is a hard failure, never a silent fallback)
CORTEXENV_REDIS_URL=redis://:password@redis.internal:6379/0 cortexenv-server

# Workers / pool (flag or the same env var)
cortexenv worker --data-dir /shared/cortexenv-data --redis-url redis://redis.internal:6379
cortexenv worker-pool --data-dir /shared/cortexenv-data --redis-url redis://redis.internal:6379
```

URL form: `redis://[:password@]host[:port][/db]`. The client is a
small std-only RESP implementation — plain TCP, no TLS, cluster,
or sentinel. Keep Redis on a private network or behind a TLS
proxy; the password travels in cleartext otherwise. Requires a
Redis with `LMOVE`/`BLMOVE` (6.2+).

## Verification status

Queue semantics are unit-tested against an in-process fake RESP
server implementing exactly the issued commands (claim
exactly-once, requeue, owner-checked release, stale-claim reap,
URL parsing, RESP roundtrip). **Real-Redis execution is
unverified** — the dev VM has no `redis-server`; run one worker
+ API against a real Redis before relying on this in production.
