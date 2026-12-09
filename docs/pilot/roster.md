# Pilot user roster (Phase 10) — TEMPLATE ONLY

No real personal data lives in this file. Copy it to
`docs/pilot/roster.md` (git-ignored? No — keep the template in the repo
and the filled roster **outside** the repo, e.g. in the pilot
operator's private notes) and fill one row per pilot user. The pilot
has **5–10 trusted users**; fewer than 5 gives too little signal, more
than 10 is not a "trusted pilot" any more — that is the external beta,
which needs the release gate in `docs/pilot/release-gate.md` first.

## How to use this file

1. The pilot lead picks the users (colleagues or known collaborators —
   people the operator can reach directly, not strangers).
2. The operator provisions them with
   `scripts/provision-pilot-users.sh --roster <csv> --out config/principals.json`
   (see `docs/pilot/roster.example.csv` for the CSV format).
3. Onboarding status is updated here as each user completes
   `docs/pilot/onboarding.md`.
4. When a user leaves the pilot, the operator removes their key from
   `config/principals.json`, restarts the service, and marks the row
   `offboarded` with the date. Their jobs are deleted on request (see
   `docs/pilot/notice.md`).

## Roster

| Pilot ID | Org | Role | Datasets approved | Onboarding status | Notes |
|---|---|---|---|---|---|
| pilot-01 | _org name_ | User | sales.csv, customers.csv (synthetic) | invited | _pilot lead_ |
| pilot-02 | _org name_ | User | _none yet_ | invited | |
| pilot-03 | _org name_ | Developer | _none yet_ | invited | |
| pilot-04 | _org name_ | User | _none yet_ | invited | |
| pilot-05 | _org name_ | Operator | _none yet_ | invited | _on-call for triage_ |
| pilot-06 | _org name_ | User | _none yet_ | not invited | _reserve_ |
| pilot-07 | _org name_ | User | _none yet_ | not invited | _reserve_ |
| pilot-08 | _org name_ | Administrator | _none yet_ | not invited | _pilot lead / admin_ |

Roles (see `crates/sandbox-api/src/auth.rs`): `User` (submit + read
own jobs), `Developer` (+ artifact uploads), `Operator` (+ cancel/list
any job, read `/metrics`), `Administrator` (+ delete any job, read
`/v1/audit`). Keep exactly **one** Administrator and **one**
Operator in the pilot; everyone else is User (or Developer if they
need uploads).

Onboarding status values: `not invited` → `invited` → `onboarded`
→ `active` → `offboarded`.

## What NEVER goes in this file

- Real names, email addresses, or phone numbers.
- API keys or JWTs (those live only in `config/principals.json`,
  mode `0600`, never committed).
- Real dataset contents or credentials.
