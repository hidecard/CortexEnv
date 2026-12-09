# Support and issue-triage process (Phase 10)

Trusted pilot support. The pilot has one operator (roster role
`Operator`) and one pilot lead (`Administrator`); pilot users report
to them, not to a public tracker.

## How to report a problem

Send the operator a message with:

1. **What you were trying to do** (one sentence).
2. **What happened instead** (one sentence; paste the error text).
3. **Job id** (from History — the UUID) and **time** (with timezone).
4. **Dataset** (synthetic `sales.csv` / `customers.csv`, or the approved
   real dataset name — never paste dataset contents).
5. **Screenshot** if the UI is involved.

Do **not** include your API key, passwords, or dataset contents in a
report. If the bug involves a secret, say "involves a credential" and
let the operator handle it privately.

## Severity and response targets (pilot, business hours)

| Severity | Meaning | First response | Example |
|---|---|---|---|
| Sev-1 | Service down, or an isolation failure / suspected escape | 1 hour | `/health` fails; `cortexenv_executions_isolation_failed_total` > 0; a job reads a host file |
| Sev-2 | A pilot user is blocked from working | 4 hours | Login 401 for a provisioned user; all Python jobs fail |
| Sev-3 | Wrong answer or misleading result | 1 working day | Agent total does not match the known answer (4345.00) |
| Sev-4 | Cosmetic / question / docs | 3 working days | Unclear label; onboarding step confusing |

## Triage steps (operator)

1. **Reproduce or confirm.** Pull the job record
   (`cortexenv jobs --data-dir <dir>`), the JSON logs by `request_id`,
   and the audit events for the job id (`GET /v1/audit`). Note the
   severity.
2. **Sev-1 isolation issue: stop the service first**
   (`systemctl stop cortexenv` or `docker compose ... stop`), preserve
   the data dir (`cortexenv backup`), then investigate. Do not keep
   serving while an escape is suspected.
3. **Decide:** pilot bug (fix or workaround), upstream limitation
   (record it in the pilot log with the docs reference), or user
   error (re-onboard the user on that step).
4. **Fix or work around.** Code fixes go through the normal flow
   (test + report, no direct push to main during the pilot freeze —
   see `docs/operations.md`). A workaround (e.g. "use CSV, not
   Parquet") is recorded in the pilot log and in onboarding if it
   affects all users.
5. **Close the loop.** Tell the reporter what happened and what
   changed. If it was a wrong answer (Sev-3), add the case to the
   correctness suite (`crates/sandbox-agent/src/correctness.rs`) so it
   is covered by tests next time.
6. **Log it.** Every report gets one line in the pilot log (kept by
   the pilot lead, outside the repo): date, reporter pilot-id,
   severity, job id, outcome, fix/workaround. The weekly pilot
   metrics run (`scripts/pilot-metrics.sh`) counts open Sev-1/Sev-2
   items as pilot blockers.

## Escalation

- Operator cannot fix it in a day → pilot lead.
- Sev-1, or any suspected data leak → pilot lead immediately, and the
  affected user is told the same day.
- Anything that needs a security decision (new dataset approval,
  changing the security mode, widening the user set) → pilot lead
  decides; the decision is written down, never verbal-only.

## What support does NOT cover

- Writing your analysis for you (the operator can help with the tool,
  not with your data's meaning).
- Recovering a deleted job (deletes are permanent; retention is
  30 days, then the sweeper removes terminal jobs).
- New features during the pilot (collect them as requests for after
  the pilot; the pilot freezes scope).
