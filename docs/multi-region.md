# Multi-region / data residency (Phase 29)

TODO 393.

## Model

Each CortexEnv deployment belongs to one region and keeps its
data there. There is no cross-region job movement: a job runs on
the node (or worker pool) that accepted it, and its record,
artifacts, and audit log stay in that region's data directory.

- `CORTEXENV_REGION` names the deployment's region (default
  `local`). It is stamped onto every async job record
  (`region` field) and returned as the `x-cortexenv-region`
  response header on `GET /health`, so clients and tooling can
  verify where they are talking to without authentication.
- `CORTEXENV_RESIDENCY=strict` turns residency into an enforced
  rule for synchronization: `cortexenv sync push|pull` reads the
  remote region from `/health` and refuses to copy sessions when
  it differs from the local `CORTEXENV_REGION`. With residency
  unset/off, sync behaves as before (Phase 28).

```bash
# Region A node
CORTEXENV_REGION=ap-southeast-1 CORTEXENV_RESIDENCY=strict cortexenv-server

# Operator sync that must stay inside the region
CORTEXENV_REGION=ap-southeast-1 CORTEXENV_RESIDENCY=strict \
  cortexenv sync push --data-dir /data --url https://a.example.com
# -> refuses if the remote reports a different region
```

## Deployment shape

Run one independent deployment per region (own data directory /
volume, own API keys or principals file, own worker pool — see
`docs/worker-pool.md`). Route users to their region at DNS or
the load balancer. Backups (`cortexenv backup`) are
region-local artifacts; restoring a backup into another region
is an operator decision the tooling does not make for you —
under `strict` residency, do not do it for regulated data.

## Limits

- Residency enforcement covers session sync and job stamping.
  It is not a network egress firewall: guest network policy
  (deny by default) and your cloud network controls remain the
  enforcement for execution traffic.
- No active-active replication, no cross-region failover, no
  global quota — daily quotas are per deployment. Those need the
  distributed-queue work (TODO 389) and remain open.
- Region names are operator-chosen strings; CortexEnv does not
  validate them against a cloud provider's region list.

## Verified

- Unit tests: region header on `/health`, job record region
  stamp, strict-residency sync refusal against a stub remote
  reporting a different region, same-region sync allowed.
- Not verified against a real multi-region cloud deployment
  (no cloud account in the dev VM) — the Terraform example
  (`deploy/terraform/`) is single-node and would be instantiated
  once per region.
