# Stateful agent sessions (Phase 14)

A session persists a ReAct agent's conversation history and tool
steps across runs, so a later run resumes where the previous one left
off instead of starting from a bare task.

## Storage

`crates/sandbox-common/src/sessions.rs` — `AgentSession` (`id`, `owner`,
`title`, `status`, `messages`, `steps`, `executions_total`,
`model_calls_total`, `tokens_estimated_total`, `repairs_total`,
`last_answer`, `last_metadata`, `created_at`, `updated_at`) and
`SessionStore`. The record type moved here from `sandbox-api` in
Phase 15 so both the API server and the agent can depend on it
without a package cycle. The server uses
`FileSessionStore` under `<data-dir>/sessions/<uuid>.json` (atomic
writes; a corrupt file is skipped with a warning, not a crash) when a
data directory is configured, otherwise `MemorySessionStore`.
`ChatMessage`/`ChatRole` live in `sandbox-common/src/chat.rs` so the
API and agent crates share the type without a package cycle.

`crates/sandbox-agent/src/sessions.rs` — `run_in_session` loads a
session, resumes the ReAct loop with its prior messages/steps
(`react.rs::run_resuming`), and persists the result, including
partial progress when a run fails. Budgets are fresh per run; the
counters (`executions_total`, `model_calls_total`,
`tokens_estimated_total`, `repairs_total`)
are cumulative across runs. `AgentStep` is now
Serialize/Deserialize so steps round-trip through JSON.

## HTTP API

| Method | Route | Notes |
|---|---|---|
| `POST` | `/v1/agent/sessions` | Body `{"title": "..."}` (optional); `201` + full session. |
| `POST` | `/v1/agent/sessions/import` | Full session JSON (Phase 28 sync); id/history preserved, owner forced to caller, existing id `409`. |
| `GET` | `/v1/agent/sessions` | Owner-scoped list (Operators see all). |
| `GET` | `/v1/agent/sessions/{id}` | Full session incl. messages + steps. |
| `DELETE` | `/v1/agent/sessions/{id}` | `204`. |
| `POST` | `/v1/agent/sessions/{id}/run` | Run one task in the session (Phase 15, see below). |

Owner scoping: a principal that may not see a session gets `404`,
not `403`, so session existence does not leak across tenants. In
open mode (no auth configured) everything is visible.

## CLI

`sandbox-cli` gained an `agent` subcommand
(`crates/sandbox-cli`, depends on `sandbox-agent`):

```sh
cortexenv agent session create --title "Sales chat"   # prints the id
cortexenv agent session list
cortexenv agent session show <id>
cortexenv agent session run <id> --task "Analyse sales.csv"
cortexenv agent session delete <id>
```

`session run` uses `ModelConfig::from_env` + `OpenAiCompatibleClient`
and fails closed when no LLM is configured
(`CORTEXENV_LLM_BASE_URL` unset). The data directory defaults to the
server's and can be overridden with `--data-dir`.

## HTTP run endpoint (Phase 15)

`POST /v1/agent/sessions/{id}/run` with body `{"task": "..."}` runs
one task inside the session over HTTP. The ReAct loop resumes the
session's conversation history and tool steps, then persists the
updated session — including partial progress when the run fails.

The Phase 14 gap is closed: the session record/store types moved
from `sandbox-api` to `sandbox-common/src/sessions.rs`, so
`sandbox-agent` no longer depends on `sandbox-api` and the API server
can depend on the agent. The server holds the loop behind an
object-safe `sandbox_agent::sessions::SessionRunner` trait
(`AppState.session_runner`); any `ReActAgent` is a runner, and tests
inject fakes through the same trait.

- `200` — `{"session", "answer", "iterations", "repairs",
  "model_calls", "tokens_estimated", "partial", "is_final"}`; the
  session in the response is the persisted post-run state.
- `400` — the task is empty or larger than 16 KiB.
- `404` — unknown session, or another principal's session.
- `422` — the run failed (budget exhausted, model/tool error). The
  session was still persisted with `Failed` status and the new
  messages/steps, so it can be resumed again with a fresh budget.
- `503` — no LLM is configured from the environment
  (`CORTEXENV_LLM_BASE_URL` / `CORTEXENV_LLM_API_KEY` /
  `CORTEXENV_LLM_MODEL`); session CRUD is unaffected. The server logs
  this once at startup instead of failing to start.

Executions inside a run are bounded by the agent budgets, not the
durable daily quota, and run through the same sandboxed runtime as
the CLI (`RuntimeTool`). The run itself is audit-logged as
`agent.session.run`. The VS Code extension can now offer a Run
Session command (see `extensions/vscode/README.md`).

## Tests

`sandbox-agent`: 5 session tests (resume appends messages, steps
persist across runs, failure keeps partial progress, cumulative
counters, corrupt file skipped). `sandbox-common`: 5 `sessions.rs`
unit tests (store CRUD + owner scoping, reopen with history intact,
corrupt file skipped, JSON round-trip, title rules).
`sandbox-api`: 2 HTTP tests (create/list/get/delete round-trip,
owner scoping 404) + 5 run-endpoint tests (503 without a runner,
task/session validation, injected-runner persistence + audit event,
end-to-end with the real ReAct loop incl. 422 partial persistence,
run owner scoping). CLI session commands were verified end-to-end against
a temp data dir (create/list/show/delete; run fails closed without
LLM env).

## Local/remote synchronization (Phase 28)

`cortexenv sync push|pull` copies sessions between a local data
directory and a remote CortexEnv API, preserving ids and history:

```sh
# Local -> remote (never overwrites; existing ids are skipped)
cortexenv sync push --data-dir cortexenv-data \
  --url https://cortex.example.com --api-key "$CORTEXENV_API_KEY"

# Remote -> local (--force overwrites local copies of the same id)
cortexenv sync pull --data-dir cortexenv-data \
  --url https://cortex.example.com
```

Credentials: `--api-key` / `CORTEXENV_API_KEY` (sent as `X-API-Key`)
or `--token` / `CORTEXENV_TOKEN` (Bearer). Push uses
`POST /v1/agent/sessions/import`, which forces ownership to the
calling principal and answers `409` for an existing id, so an import
cannot forge another tenant's owner or clobber remote state. Sync is
session-scoped by design: jobs, artifacts, and projects stay on the
node that produced them (backup/restore covers whole-directory
moves). Tests: 2 CLI sync tests against a stub API (push/pull
round-trip idempotent, `--force` overwrite) + 2 API import tests
(id preserved + 409 on re-import, ownership forced to caller).
