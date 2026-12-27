# Staging runbook (Phase 32)

One flow for checklist item 1 (TODO 374, gate item 25) in
`docs/beta-gate-checklist.md`. Everything below already existed;
this wires it into a single sequence with preflight checks and an
evidence template. **No staging evidence exists yet** — it exists
only after this runbook is executed on a real staging host and the
evidence block is recorded.

## Prerequisites (Smith)

- One Linux staging host (VPS/spare machine) with Docker + Compose.
- A DNS name pointing at it (for Caddy automatic TLS), or accept
  HTTP-only on a private network and record that honestly.
- Roster of pilot users ready (`docs/pilot/roster.md`).

## Sequence

```bash
git clone https://github.com/hidecard/CortexEnv.git && cd CortexEnv
cp pilot.env.example pilot.env          # fill secrets; NEVER commit pilot.env
cp docs/pilot/roster.example.csv roster.csv   # edit: 5-10 pilot users
./scripts/provision-pilot-users.sh --roster roster.csv --out config/principals.json
(cd web && npm ci && npm run build)
./scripts/staging-bringup.sh --preflight     # must print PREFLIGHT PASS
./scripts/staging-bringup.sh                 # compose up + /health wait
curl -sf https://$CORTEXENV_PILOT_HOST/health
./scripts/pilot-gate.sh                      # must print 7/7 ON THIS HOST
```

Then prove the pilot path end to end through the public endpoint:
submit one restricted-mode Python job with a pilot API key, confirm
it completes behind the supervisor, and run one backup/restore
drill (`docs/operations.md` pilot procedures).

Preview without changing anything:
`./scripts/staging-bringup.sh --dry-run` prints every command.

## Evidence template

`./scripts/staging-bringup.sh --evidence` prints this block filled
with date/kernel/commit; paste the completed block into
`docs/pilot/release-gate.md` item 25 and tick TODO 374's staging
part only on PASS:

- Date (UTC), host/provider/region, kernel, commit SHA
- Full `scripts/pilot-gate.sh` output (7/7)
- TLS `/health` curl output + HTTP status
- Restricted Python job via public endpoint (job id + result)
- Backup drill output
- Verdict PASS/FAIL

## Failure notes

- Restricted job fails closed with Isolation: host/container must
  allow unprivileged user namespaces (see compose file header).
- `web/dist` absent: Caddy serves 503 for `/`, API still works —
  build the frontend, do not record UI evidence until it serves.
- `/metrics` stays behind Operator+ auth; never add a public bypass
  to make monitoring easier.
