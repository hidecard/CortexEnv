# Authentication, Authorization, Audit, and Quota (Phase 6)

## Identity model

A **principal** is `{ id, org, roles }` (`crates/sandbox-api/src/auth.rs`).
Roles are hierarchical: `User < Developer < Operator < Administrator`.
A principal with a higher role holds all lower roles.

- **User**: submit executions, read/cancel/delete their own jobs, download
  their own artifacts.
- **Developer**: User + upload artifacts to their own jobs.
- **Operator**: Developer + read/list/cancel any job, download any artifact.
- **Administrator**: Operator + delete any job, read the audit log.

## Authentication

Auth is configured when any of these is set; otherwise the API is open
(trusted local dev only).

| Method | Config | Principal |
| --- | --- | --- |
| Static API key | `CORTEXENV_API_KEY`, header `X-Api-Key` | `api-key`, Administrator |
| Principals file | `CORTEXENV_PRINCIPALS_FILE` (JSON `{keys: [{key, id, org, roles}]}`), header `X-Api-Key` | file entry (service accounts) |
| JWT | `CORTEXENV_JWT_SECRET` (≥ 32 bytes), header `Authorization: Bearer <token>` | `jwt:<sub>`, roles from claims |

Credential order: principals-file keys first, then static API key, then JWT.
Keys are compared in constant time. A principals file that fails to parse
fails the server startup (fail closed). JWT requires HS256, non-empty `sub`
(≤ 256 bytes), `exp > 0`; an unknown role in claims fails closed.
`/health` is the only public route; `/metrics` requires authentication
**and** the Operator role. OIDC is not implemented (JWT only).

## Quota

- Per-principal execution quota (default 4, `CORTEXENV_MAX_EXECUTIONS_PER_KEY`),
  held from submit until the job finishes.
- Per-organization execution quota (default 10,
  `CORTEXENV_MAX_EXECUTIONS_PER_ORG`, clamped to the per-principal limit).
- Per-principal request rate limit (default 100 req/s, burst 100;
  `CORTEXENV_PRINCIPAL_RATE_LIMIT` / `CORTEXENV_PRINCIPAL_BURST`).
- All quotas are in-memory; there is no distributed rate limiter yet.

## Ownership / tenant isolation

Jobs and artifacts are owned by the submitting principal. Other principals
see only their own jobs (get/list/cancel/delete/upload/download/stream);
Operators may read/list/cancel any job and download any artifact;
Administrators may additionally delete any job and read the audit log.
Cross-tenant lookups return 404 (not 403) so one tenant cannot probe
another tenant's job existence.

## Audit log

`crates/sandbox-api/src/audit.rs`. Append-only JSONL at
`<data>/audit/audit.jsonl` (fsync per append) when a data dir is configured,
otherwise an in-memory ring of the last 1,000 events. Every event carries
`seq`, `ts`, `actor`, `org`, `event`, `job_id`, `artifact`, redacted
`detail`, `prev_hash`, and `hash` (SHA-256 over `prev_hash` + canonical
event JSON). `verify()` re-checks the whole chain.

Events: `server.start`, `auth.login_failed`, `auth.login_success`,
`execution.submitted`, `execution.completed`, `execution.failed`,
`execution.cancelled`, `execution.deleted`, `artifact.uploaded`,
`artifact.downloaded`. Policy-change events do not exist yet (no
policy-change endpoint).

Read it with `GET /v1/audit?limit=&cursor=` (Administrator only).

## Secret redaction

`crates/sandbox-api/src/redact.rs` redacts Bearer tokens, JWT-shaped
values, and `password=`/`passwd=`/`api_key=`/`api-key=`/`secret=`/`token=`
assignments in server log lines, audit event details, and error messages.
It deliberately does **not** alter execution stdout/stderr or artifact
bytes — those are the user's own program output.
