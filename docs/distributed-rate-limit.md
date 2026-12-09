# Distributed rate limiting — requirements (Phase 15)

Status: requirements defined; no distributed store is implemented.
Today the per-principal request-rate limiter and the concurrency
permits are in-memory per API process (`PrincipalRequestRateLimiter`,
`PrincipalExecutionQuota`), and the durable daily execution quota is
file-backed per data directory (`DurableQuota`). Two API servers
sharing one data directory would each enforce their own counts (last
writer wins on the quota file). This document states what a
distributed implementation must satisfy, so the choice of store is a
deliberate decision, not an accident.

## Requirements

1. **Single enforcement point per principal.** A principal's request
   rate, concurrent executions, and daily execution count must be
   enforced once across all API processes, not once per process.
2. **Fail-closed on store loss.** If the shared store is unreachable,
   new executions are rejected (503) rather than admitted without a
   limit. Health/metrics may keep serving; execution must not.
3. **Bounded latency.** A quota check must add at most ~10 ms p99 to
   request handling; a slow store must not serialize the hot path.
   Local caching is allowed only with a TTL shorter than the refill
   interval, and a stale cache must never admit over the limit.
4. **Atomic check-and-record.** The daily count increment and the
   limit check must be one atomic operation (no check-then-set race
   between two processes admitting the same last slot).
5. **Durability matching today's file store.** Daily counts survive
   a process restart (they do today via `usage.json`); a distributed
   store must not regress that. Per-request token buckets may be
   memory-only only if the store loss rule (2) still holds.
6. **Tenant scoping.** Limits are per principal and per org, as
   today (`CORTEXENV_DAILY_EXECUTION_LIMIT_PER_PRINCIPAL` /
   `_ORG`); a project dimension needs the project model first
   (TODO 227).
7. **No new secrets in the hot path.** Store credentials come from
   the environment/secret store only, never from request data.

## Options (not decided)

- **Redis** (INCR + TTL for daily buckets, token bucket via Lua):
  simplest atomic check-and-record; adds an external dependency and
  a failover story.
- **Postgres** (advisory lock or `INSERT ... ON CONFLICT` upsert):
  fits if a relational store already exists for jobs; higher latency
  than Redis, needs connection pooling.
- **Shared leader counter** (one process owns counting, others ask
  it): no new store, but a single point of failure and an extra hop.

## Non-goals

- Cross-region rate limiting (see the multi-region deferred item).
- Per-project quotas before the project model exists.
- Changing the local in-memory limiter's semantics; the distributed
  store replaces its backend, not its API.
