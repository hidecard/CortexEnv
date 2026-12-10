# Project model and per-project quota (Phase 16)

## What a project is

A project groups principals under one organization for shared work
and shared quota. It is the scope an execution runs under when the
request carries a `project_id`:

- `id` — stable UUID.
- `name` — human-readable, non-empty, at most 256 characters.
- `org` — organization the project belongs to, if any.
- `owner` — the principal id that created the project. The owner
  manages members and may delete the project; the owner is not listed
  in `members`.
- `members` — principal ids plus the role each holds inside the
  project (`user`, `developer`, `operator`, `administrator`). The
  member role is descriptive: membership itself is what grants
  execution under the project. It does not add API capabilities beyond
  the principal's global roles.
- `daily_execution_limit` — daily execution limit (see below).
- `storage_limit_bytes` — storage limit in bytes (see below).
- `created_at` — creation time.

Projects persist in `<data-dir>/projects/<uuid>.json`
(`crates/sandbox-api/src/projects.rs`, `ProjectStore`), one JSON file
per project, written atomically (temp file + rename + fsync) and
reloaded at open — the same pattern as the durable job store and the
quota counters. With no data directory configured the store is
in-memory only.

## Roles

Project management uses the existing hierarchical roles in
`auth.rs` (`Administrator` > `Operator` > `Developer` > `User`):

| Action | Who |
|---|---|
| Create a project | Operator+ (when auth is configured; anyone in open mode) |
| List projects | Operator+ sees all; others see only projects they own or are members of |
| Get a project / its quota | Owner, member, or Operator+; anyone else gets 404 |
| Add / remove a member | Project owner or Operator+ |
| Delete a project | Project owner or Operator+ |
| Execute under a project | Owner, member, or Operator+ |

Visibility follows the job rule: a principal that may not see a
project gets **404, not 403**, so existence does not leak across
tenants. The owner cannot be added as a member (400) or removed (400);
removing a non-member is 404.

## API

- `POST /v1/projects` — create. Body: `{name, org?,
  daily_execution_limit?, storage_limit_bytes?}`. Quota fields
  default to the configured project defaults (below); `0` means
  unlimited for either limit. Returns 201 with the project.
- `GET /v1/projects` — list visible projects, newest first.
- `GET /v1/projects/:id` — one project.
- `DELETE /v1/projects/:id` — delete (204). Jobs that ran under the
  project keep their `project_id`; later executions under the id are
  rejected because the lookup fails.
- `POST /v1/projects/:id/members` — add a member or change a
  member's role. Body: `{principal, role}`.
- `DELETE /v1/projects/:id/members/:principal` — remove a member (204).
- `GET /v1/projects/:id/quota` — usage vs limits:
  `{project_id, project, executions_today, daily_execution_limit,
  storage_bytes_used, storage_limit_bytes}`.
- `PATCH /v1/projects/:id/policy` — change policy (Phase 19, TODO
  236): `{name?, daily_execution_limit?, storage_limit_bytes?}`.
  Owner or Operator+ only (others get 404); at least one field must
  actually change (else 400). Returns the updated project and records
  a `project.policy_changed` audit event with before/after values.

Executions run under a project by adding `project_id` to the
execution request body (sync `POST /v1/execute` and async
`POST /v1/execute/async` accept it alongside the legacy and v1
contract fields). A malformed id is 400; an unknown project — or one
the caller is not a member of — is 404. The job record stores the
project id, so the project's daily counts can be rebuilt from the job
store after a counter-file loss (async jobs only; sync executions live
in the counter file alone, as with principal counts).

## Quota semantics

Two per-project limits, both enforced in the durable counter file
(`quota/usage.json`, extended in Phase 16 with a per-day `projects`
map) and the job/artifact stores:

- **Daily execution limit.** Every admitted sync and async execution
  submitted with the project's id counts once against the project's
  daily (UTC) limit, in addition to the caller's per-principal and
  per-org limits. All three limits are checked together before any
  counter moves, so a rejection on one scope consumes no quota on the
  others. Exceeding the project limit returns **429** with a message
  naming the project. Replayed idempotent async submissions do not
  consume quota twice (the check runs after the idempotency lookup).
  Default: **100 executions/day**. `0` = unlimited.
- **Storage limit.** Counts artifact bytes stored under the project:
  runtime-collected artifacts from the project's jobs plus explicit
  uploads onto the project's jobs (`POST
  /v1/executions/:id/artifacts`). An upload that would push usage past
  the limit is refused with **413**. A runtime-collected artifact that
  would push usage past the limit is not stored (the job itself still
  completes; the manifest entry stays, as it does without a durable
  store at all) and a warning is logged. Deleting the project does not
  delete its artifacts; artifact retention still applies. Default:
  **1 GiB**. `0` = unlimited.

Defaults are overridable per project at creation and via the
environment:

- `CORTEXENV_DEFAULT_PROJECT_DAILY_EXECUTION_LIMIT` (default `100`)
- `CORTEXENV_DEFAULT_PROJECT_STORAGE_LIMIT_BYTES` (default
  `1073741824`)

## Audit

Project create/delete/member add/member remove are audit-logged
(`project.created`, `project.deleted`, `project.member_added`,
`project.member_removed`), and so is every policy change through
`PATCH /v1/projects/:id/policy` (`project.policy_changed`, with
before/after values — Phase 19, TODO 236). Async submissions under a project include
`project=<id>` in the `execution.submitted` audit detail.

## Single-node limits

Like the durable daily quota, the project store and counters are
written by one process: two servers sharing a data directory would
each enforce their own view, and there is no cross-node coordination
or locking across processes. Deploy one API server per data directory
until a shared store exists. Project membership is checked in-process
against the loaded principals; there is no cross-service directory.

## What is NOT implemented

**OIDC federation is NOT implemented.** Authentication is HS256 JWT
(Phase 6: `sub` + `exp`, optional `org`/`roles` claims, verified
against `CORTEXENV_JWT_SECRET`) or API keys (the static
`CORTEXENV_API_KEY` or the principals file). There is no OIDC
discovery, no external identity provider integration, and no
federated login flow — that needs an external IdP, which this
single-node deployment does not have. Do not describe project
membership as federated or OIDC-backed: project members are principal
ids from the existing JWT/API-key identity model.

Also not implemented: per-project concurrency limits (only the daily
execution count and storage bytes are limited), project-scoped API
keys, member invitations, and cross-project artifact sharing.
