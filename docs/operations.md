# Operations (Phase 7)

Single-node, trusted-pilot deployment. Production / hostile-code modes
stay fail-closed (Phase 2); this guide covers the `trusted` and
`restricted` modes only. Do not expose the API directly to the internet
without the reverse proxy below.

## TLS / reverse proxy

Terminate TLS at the proxy; the API listens on `127.0.0.1:8080` only
(`CORTEXENV_BIND`). The proxy is the only public surface and the only
place that may reach `/metrics` (Operator+ auth still applies).

### Caddy (recommended — automatic TLS)

```caddy
cortexenv.example.com {
    reverse_proxy 127.0.0.1:8080
    # /metrics stays behind Operator+ auth; do not add a public bypass.
    log {
        output file /var/log/caddy/cortexenv.log {
            format json
        }
    }
}
```

### nginx

```nginx
server {
    listen 443 ssl;
    server_name cortexenv.example.com;
    ssl_certificate     /etc/letsencrypt/live/cortexenv.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/cortexenv.example.com/privkey.pem;
    client_max_body_size 16m;  # must match MAX_REQUEST_BYTES (16 MiB)

    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host $host;
        proxy_set_header X-Request-Id $request_id;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";  # /v1/stream WebSocket
        proxy_read_timeout 3600s;               # long executions
    }
}
```

- Forward `X-Request-Id` when the client supplied one; otherwise the
  API generates it. Never log `Authorization` headers at the proxy.
- Rate limits exist in-app (10 req/s global + per-principal); add
  proxy-level limiting only as a second layer, never as a replacement.

## Dashboards and alerts

- Prometheus scrapes `/metrics` with an Operator service-account key
  (`Authorization: Bearer <key>`); scrape interval 15s.
- Rules: `monitoring/prometheus-rules.yml`. Dashboard:
  `monitoring/grafana-dashboard.json`.

| Alert | Meaning | First action |
|---|---|---|
| `CortexEnvHighErrorRate` | >5% failed executions over 5m | Check `docs/operations.md` incident runbook; look at JSON logs by `request_id` |
| `CortexEnvIsolationFailures` | Any isolation failure in 5m | Stop admitting `restricted` jobs; check supervisor logs; fail closed |
| `CortexEnvQueueFull` | Queue rejections rising | Check worker heartbeat; scale `CORTEXENV_MAX_CONCURRENT_EXECUTIONS` (≤1024) or add capacity |
| `CortexEnvWorkerStale` | Worker heartbeat >60s old | Restart the server process (graceful shutdown drains in-flight jobs) |
| `CortexEnvHighTimeoutRate` | >10% timeouts over 10m | Check timeouts vs `ResourceLimits.timeout_ms`; look for fork-bomb / exhaustion patterns |
| `CortexEnvAuthFailuresSpike` | Auth failures >20/min | Possible credential leak or scan; rotate keys, check audit `auth.login_failed` |

## Incident response runbook

1. **Triage (5 min).** Confirm scope from the dashboard: error rate,
   isolation failures, queue depth, worker heartbeat. Pull JSON logs
   for the failing `request_id`s (`CORTEXENV_LOG=debug` if needed —
   restart is not required to change the filter; set the env var and
   restart only if the process was started without it).
2. **Contain.** If isolation failures are non-zero: set
   `CORTEXENV_SECURITY_MODE=trusted` is *not* a mitigation — instead
   stop the service (`systemctl stop cortexenv`) so no untrusted code
   runs. If the failure is auth/quota, rotate the API key
   (`CORTEXENV_API_KEY`) and principals file.
3. **Preserve evidence.** Copy the data dir (`CORTEXENV_DATA_DIR`):
   `cortexenv backup --data-dir <dir> --out /var/backups/cortexenv`.
   Copy `audit/audit.jsonl` and verify the hash chain
   (`AuditLog::verify`, exposed via the API test harness). Do not delete
   jobs — retention is 30 days by default.
4. **Recover.** Fix the cause, restart, watch `cold_start_ms`,
   `cortexenv_jobs_stored`, and the worker heartbeat for 10 minutes.
   Re-queueing of orphaned `Queued` jobs happens automatically on
   start (Phase 5).
5. **Review.** Write the incident down: timeline, `request_id`s,
   root cause, and which alert fired or should have fired. Update the
   rules file if an alert was missing.

## Upgrade / rollback runbook

1. **Before:** `cortexenv backup --data-dir <dir> --out <backup-dir>`
   and record the running version (`/health` + binary `--version`).
   Check `docs/security-evidence-matrix.md` for the release's gates.
2. **Upgrade:** stop the service (graceful shutdown drains in-flight
   jobs up to `CORTEXENV_SHUTDOWN_GRACE_SECS`, default 30s), replace
   the binary, run `cortexenv migrate --data-dir <dir>` to check the
   schema version, start the service.
3. **Verify:** `/health` returns 200, `/metrics` shows
   `cortexenv_cold_start_ms` > 0, one smoke execution succeeds in each
   enabled runtime, audit log appends `server.start`.
4. **Rollback:** stop, restore the previous binary, restore the data
   dir only if the migration changed the schema
   (`cortexenv restore --backup <dir> --data-dir <dir> --force`),
   start, re-verify. Job records are forward-compatible within a
   schema major version; a schema downgrade without restore is not
   supported.
5. **Never** upgrade and change the security mode in the same step.

## Docker image scanning

The CI `docker` job builds the image and scans it with Trivy
(`aquasecurity/trivy-action`, `image-ref: cortexenv:ci`): the build
fails on any known-fixed CRITICAL vulnerability (`ignore-unfixed:
true`, so advisories without a patch are reported but do not fail).
That is the image-scan gate (release-gate item 19). First evidence:
CI run 75 (commit ccc7dfae, 2026-12-11) is the first fully-green run: Ubuntu + Windows tests pass, Docker build + smoke test pass, and the Trivy image scan PASSes with 0 CRITICAL findings (target `cortexenv:ci`, debian 12.15). Before that the scan had never run — the Docker job was
skipped while the Windows/Ubuntu test jobs failed (runs 70–72, 74),
and run 73 died in job setup because the pinned
`aquasecurity/trivy-action@0.24.0` tag does not exist (fixed in
commit `732c330e`, pinned by full commit SHA to v0.36.0).

Locally (a host with Docker; the dev VM has none):

```sh
docker build --tag cortexenv:ci .
trivy image --severity CRITICAL --ignore-unfixed cortexenv:ci
```

If the scan fails, update the base image (`debian:bookworm-slim`) or
the affected package in the `Dockerfile` and rebuild — do not weaken
the severity threshold to make CI green. The image ships the
supervisor and both helper binaries
(`cortexenv-supervisor`, `cortexenv-wasm-helper`,
`cortexenv-js-helper`); a missing helper fails restricted-mode
executions closed, so a scan that only checks the server binary is
not sufficient — Trivy scans the whole image.

## Capacity planning

- One worker slot per concurrent execution
  (`CORTEXENV_MAX_CONCURRENT_EXECUTIONS`, default 4, max 1024).
  Python executions are separate processes; budget ~256 MiB RSS each
  plus the workspace tmpfs (64 MiB) and `/tmp` tmpfs (16 MiB) per job.
- Queue capacity 128 (`CORTEXENV_JOB_QUEUE_CAPACITY`); beyond that
  submissions get 503 + `cortexenv_queue_rejected_total`.
- Data dir: jobs are one JSON file each (~KBs); artifacts are
  content-addressed blobs. Retention defaults: jobs 30 days, artifacts
  30 days (`CORTEXENV_ARTIFACT_TTL_DAYS`, code default in
  `crates/sandbox-api/src/durable.rs`). Size the disk for
  `jobs/day × 30 × avg-job-size + artifacts/day × 7 × avg-size`.
- The audit log grows append-only; rotate it with the backup job and
  verify the hash chain after rotation.

## SLOs (trusted pilot)

| SLO | Target | Measure |
|---|---|---|
| Availability | 99% monthly (pilot) | `/health` uptime from the prober |
| Execution completion | 95% of admitted jobs reach a terminal state within their deadline | `completed / (completed + failed + timed_out)` from `/metrics` |
| Queue latency p95 | < 30s | `queue_wait_ms` sum/count + dispatcher logs |
| Isolation failures | 0 per month | `cortexenv_executions_isolation_failed_total` (any non-zero is a sev-1) |
| Audit integrity | 100% | hash-chain verification on every backup/restore |

These are pilot targets, not production guarantees: hostile-code mode
is still fail-closed and no independent security review has happened.

## Pilot procedures (Phase 10)

The trusted pilot runs the deployment in `docker-compose.pilot.yml`
(restricted mode, Caddy TLS proxy). The full pilot pack lives in
`docs/pilot/` (roster, onboarding, notice, support, release gate).

### Bring-up (staging host)

```sh
cp pilot.env.example pilot.env        # fill in secrets; never commit pilot.env
./scripts/provision-pilot-users.sh --roster roster.csv --out config/principals.json
docker compose -f docker-compose.pilot.yml --env-file pilot.env up -d --build
curl -s http://127.0.0.1:8080/health  # from inside the host, or via the Caddy URL
```

Preconditions: Docker + Compose on the host; the host/container must
allow unprivileged user namespaces or restricted-mode Python fails
closed. Verify on the host with `./scripts/pilot-gate.sh` — G7 is the
restricted-mode check and must pass there before users are invited.
The web frontend needs `cd web && npm run build` first (Caddy serves
`./web/dist`); if `dist/` is absent the API still works but `/` is a
503.

### Provisioning and offboarding users

- Roster: `docs/pilot/roster.md` (template; the filled roster lives
  outside the repo — no real personal data in git).
- Provision: `scripts/provision-pilot-users.sh --roster <csv> --out
  config/principals.json` (mode 0600, never committed). Hand each key
  to its user on a private channel. The script refuses to overwrite an
  existing file without `--force` and validates roles
  (`user/developer/operator/administrator`).
- Offboard: remove the key from `config/principals.json`, restart the
  service, mark the roster row `offboarded` with the date, delete the
  user's jobs/artifacts on request within 5 working days.

### Pilot metrics (weekly)

```sh
./scripts/pilot-metrics.sh --data-dir /var/lib/cortexenv
# with live /metrics cross-check (Operator+ token):
CORTEXENV_PILOT_METRICS_TOKEN=<token> ./scripts/pilot-metrics.sh \
    --data-dir /var/lib/cortexenv \
    --metrics-url http://127.0.0.1:8080/metrics
```

The report is computed from the durable JobStore and the feedback
file (`pilot-data/feedback.jsonl`): task success rate, completion
rate, median/p95 latency, timeout rate, failure recovery rate, cost
per successful task (wall-clock proxy at the operator's
`--cost-per-cpu-hour` rate), and user satisfaction (mean 1–5 rating;
"no feedback yet" when there is none). Compare against the pilot SLOs
above; a week below 95% completion or any isolation failure is a
pilot-blocker discussion, not a silent retry.

### Backup schedule (pilot)

- Daily: `cortexenv backup --data-dir /var/lib/cortexenv --out
  /var/backups/cortexenv` (cron on the host; keep 7 days of backups,
  never longer than the data they hold).
- Before every upgrade and before any restore: back up first.
- After every backup and every restore: `cortexenv audit-verify
  --data-dir <dir>` — the hash chain must verify and contain events.
- Monthly (or before the pilot ends): full restore drill onto a
  scratch host, verified with `./scripts/pilot-gate.sh` (G4/G5 cover
  the round-trip on pilot-shaped data).

### Pilot incident handling

Follow the incident runbook above, plus:

- Sev-1 (service down or suspected escape): stop the service first,
  preserve the data dir, tell the pilot lead the same day.
- A wrong answer is a Sev-3 support item (`docs/pilot/support.md`),
  not an incident — but add the case to the correctness suite
  (`crates/sandbox-agent/src/correctness.rs`) so it is test-covered.
- Never change the security mode and upgrade in the same step; never
  widen the user set past 10 during the pilot (that is the external
  beta, gated by `docs/pilot/release-gate.md`).

### Pilot end / teardown

1. Tell users the end date a week ahead; export their history JSON
   from the web UI if they ask.
2. Stop the service; take a final backup, verify it, then delete the
   data volume, the backups, and the Caddy data (pilot data must not
   outlive the pilot).
3. Revoke all pilot keys (delete `config/principals.json`).
4. Keep only the pilot report numbers (no job content) and the pilot
   log of support items.
