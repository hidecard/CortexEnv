# Multi-node worker pool + autoscaling (Phase 29)

TODO 388 (multi-node worker pool) and 391 (autoscaling).

## Model

The durable data directory is the coordination point. The API
server accepts jobs and persists them as `jobs/<uuid>.json`;
workers claim and execute them:

- **Claim protocol** — claiming a job atomically creates
  `claims/<job-id>.claim` (`create_new`, i.e. `O_EXCL`) containing
  the worker id, pid, and timestamp. Exactly one worker wins;
  losers move to the next queued job. The claim is removed when
  the job reaches a terminal state (or is re-queued for retry).
- **Stale claims** — if a worker dies after claiming but before
  starting, the job is still `Queued` with an old claim file.
  After the claim lease (default 120 s) another worker may steal
  the claim. A job already `Running` is never stolen; orphan
  recovery on API restart marks it failed, as before.
- **Cross-process visibility** — `JobStore::get` reads through to
  disk and `list` refreshes from disk, so the API sees worker
  transitions and workers see newly submitted jobs without a
  shared in-memory state.

## Running workers

```bash
# API node: accept jobs, do not execute them locally
CORTEXENV_DATA_DIR=/data CORTEXENV_EXTERNAL_WORKERS=true cortexenv-server

# Each worker node (same /data, shared volume):
cortexenv worker --data-dir /data --concurrency 2
# worker id: --id, else CORTEXENV_WORKER_ID, else hostname-pid
```

Mixed mode (API also executing) is safe — the API dispatcher
claims through the same protocol — but wastes API CPU, so prefer
`CORTEXENV_EXTERNAL_WORKERS=true` once workers run. In external
mode the queue-capacity backpressure counts queued jobs in the
store instead of the in-process channel.

Workers heartbeat into `workers/heartbeat-<id>.json`, honor
cancellation requested before start, apply the opt-in guest-output
redaction (`CORTEXENV_REDACT_GUEST_OUTPUT`), store artifacts, and
retry transient runtime errors up to the job's `max_attempts`,
mirroring the in-process dispatcher.

## Autoscaling

Single host — queue-depth scaling of worker child processes:

```bash
cortexenv worker-pool --data-dir /data --min 1 --max 4 --jobs-per-worker 2
```

The pool reconciles every `--poll-ms` (default 500): desired
workers = clamp(ceil(queued / jobs-per-worker), min, max). Scale
up is immediate; scale down waits `--scale-down-ticks` (default
10) consecutive low readings, then stops the newest workers
(SIGTERM; a worker finishes its current job first). Children are
the same binary re-executed as `cortexenv worker`.

Kubernetes — `deploy/kubernetes/worker-deployment.yaml` +
`hpa.yaml` scale worker replicas on CPU (70% target, 1–8
replicas, 300 s scale-down stabilization). Queue-depth HPA needs
a custom-metrics adapter over `cortexenv_queue_depth`; the
manifest notes where to swap the metric.

## Storage requirement (read this)

Every API and worker process must see the **same** data
directory, and `create_new` must be atomic on that filesystem
(true for local disk and NFSv4 with `O_EXCL` support; verify your
file storage). The shipped Kubernetes PVC is ReadWriteOnce —
multi-attach only on a single node. True multi-node needs a
ReadWriteMany volume for records/artifacts. Since Phase 30 the
queue/claim coordination itself can move to Redis
(`CORTEXENV_REDIS_URL`, `--redis-url`; see docs/redis-queue.md),
which removes the atomic-`create_new` filesystem requirement;
records and artifacts still live in the shared data directory.

## Verified

- Claim protocol unit tests: exactly one winner under contention,
  stale-claim steal only for queued jobs, release/re-claim.
- Two worker processes + API in external mode executed submitted
  jobs exactly once (live smoke, Phase 29 report).
- `worker-pool` scaled 1 → 3 under a queued backlog and back
  down after drain (live smoke).
- Kubernetes manifests pass `scripts/validate-k8s.sh`; **not**
  applied to a real cluster (no cluster in the dev VM).
