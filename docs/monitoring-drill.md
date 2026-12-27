# Monitoring / alert / runbook drill (Phase 32)

Checklist item 4 (TODO 369) in `docs/beta-gate-checklist.md`.
Local validation is scripted; the live drill still needs the
staging host. **No drill evidence exists yet.**

## Local part (done, repeatable)

```bash
./scripts/monitoring-drill.sh
```

Validates: `monitoring/prometheus-rules.yml` parses, every alert's
`runbook:` reference resolves to a real heading in
`docs/operations.md`, `monitoring/grafana-dashboard.json` parses
with panels, and the operations runbooks exist. Passing this is
necessary, not sufficient — it proves the files line up, not that
alerts fire.

## Live part (staging host)

`./scripts/monitoring-drill.sh --live-steps` prints the sequence:
Prometheus scrape of `/metrics` (Operator+ token) + rule loading,
Grafana import with live panels, one deliberately fired alert
(stop the container), resolve on restart, and a full walk of
`docs/operations.md#incident-response-runbook`.

## Evidence template (record with TODO 369)

- Date (UTC), staging host, commit SHA
- Prometheus rules screenshot/export: all cortexenv groups OK
- Grafana dashboard screenshot with live data (executions + queue)
- Alert fired at: `<timestamp>`; resolved at: `<timestamp>`
- Runbook walk notes: every step wrong/missing, fixes made
- Verdict PASS/FAIL — tick TODO 369 only on PASS with timestamps
