# Stateful agent sessions (Phase 14)

A session persists a ReAct agent's conversation history and tool
steps across runs, so a later run resumes where the previous one left
off instead of starting from a bare task.

## Storage

`crates/sandbox-api/src/sessions.rs` — `AgentSession` (`id`, `owner`,
`title`, `status`, `messages`, `steps`, `executions_total`,
`model_calls_total`, `tokens_total`, `last_answer`, `last_metadata`,
`created_at`, `updated_at`) and `SessionStore`. The server uses
`FileSessionStore` under `<data-dir>/sessions/<uuid>.json` (atomic
writes; a corrupt file is skipped with a warning, not a crash) when a
data directory is configured, otherwise `MemorySessionStore`.
`ChatMessage`/`ChatRole` live in `sandbox-common/src/chat.rs` so the
API and agent crates share the type without a package cycle.

`crates/sandbox-agent/src/sessions.rs` — `run_in_session` loads a
session, resumes the ReAct loop with its prior messages/steps
(`react.rs::run_resuming`), and persists the result, including
partial progress when a run fails. Budgets are fresh per run; the
counters (`executions_total`, `model_calls_total`, `tokens_total`)
are cumulative across runs. `AgentStep` is now
Serialize/Deserialize so steps round-trip through JSON.

## HTTP API

| Method | Route | Notes |
|---|---|---|
| `POST` | `/v1/agent/sessions` | Body `{"title": "..."}` (optional); `201` + full session. |
| `GET` | `/v1/agent/sessions` | Owner-scoped list (Operators see all). |
| `GET` | `/v1/agent/sessions/{id}` | Full session incl. messages + steps. |
| `DELETE` | `/v1/agent/sessions/{id}` | `204`. |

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

## Honest gap: no HTTP run endpoint

There is deliberately no `POST /v1/agent/sessions/{id}/run`. The
server package cannot depend on the agent package — that would be a
cargo package cycle (`sandbox-agent` already depends on
`sandbox-api`). Runs go through the agent Rust API
(`sandbox_agent::sessions::run_in_session`) or the CLI. Exposing a
run over HTTP needs the ReAct loop in a crate both sides can depend
on; that refactor is a follow-up, not this phase. The VS Code
extension therefore offers session create/list/show, not agent runs.

## Tests

`sandbox-agent`: 5 session tests (resume appends messages, steps
persist across runs, failure keeps partial progress, cumulative
counters, corrupt file skipped). `sandbox-api`: 5 `sessions.rs` unit
tests + 2 HTTP tests (create/list/get/delete round-trip, owner
scoping 404). CLI session commands were verified end-to-end against
a temp data dir (create/list/show/delete; run fails closed without
LLM env).
