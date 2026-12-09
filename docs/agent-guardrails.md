# Agent Guardrails (Phase 9)

AI-agent runs in CortexEnv are bounded, untrusted, and never final on
the agent's word alone. The guardrails live in `crates/sandbox-agent`
(library) and `crates/sandbox-api/src/approvals.rs` (approval gate),
with a minimal UI surface in `web/src/views/analysis.ts`.

## Budgets — `sandbox-agent/src/budgets.rs`

Every run enforces step / wall-time / model-call / token / repair
budgets (`AgentBudgets`, defaults: 3 steps, 300 s wall, 12 model
calls, 32,000 estimated tokens, 2 repairs). Exhaustion is a terminal
`ReActError::BudgetExhausted` (or `RepairBudgetExhausted`), never a
silent stop. Tokens are estimated at 1 token ≈ 4 characters of model
output plus tool feedback — a guardrail against runaway loops, not a
billing meter. Budgets come from the environment
(`CORTEXENV_AGENT_MAX_STEPS`, `CORTEXENV_AGENT_MAX_WALL_MS`,
`CORTEXENV_AGENT_MAX_MODEL_CALLS`, `CORTEXENV_AGENT_MAX_TOKENS`,
`CORTEXENV_AGENT_MAX_REPAIRS`); a set-but-unparseable variable fails
closed. The step budget is enforced at execution dispatch, so the
agent always gets one final model call after its last execution.

## Untrusted code — `sandbox-agent/src/lib.rs`, `react.rs`

Agent-produced code only ever runs through `RuntimeTool` → the
sandbox `Runtime`, with `NetworkPolicy::Deny` forced on every
request. There is no host-exec path in the agent crate. The
per-request security-mode gate in the runtime still applies.

## Prompt-injection boundary — `sandbox-agent/src/injection.rs`

Execution output is scanned before it re-enters model context.
Output matching a curated pattern list (instruction override,
exfiltration, secret access, tool misuse) is quarantined: replaced by
a marker naming the detected categories. The original output stays on
the job record and in the run's step record — only the model never
sees it. Matching is substring-based (no regex dependency); it is a
guardrail, not a guarantee — novel phrasings can evade it, and a
false positive only withholds that output from the model.

## Tool allowlist — `sandbox-agent/src/tools.rs`

The agent may use exactly three tools: `execute_code`,
`read_artifact`, `read_workspace_file`. Everything else
(`shell`, `network_fetch`, `read_secret`, `delete`, `export`, …) is
denied by default. The ReAct loop checks the allowlist before every
dispatch.

## File policy — `sandbox-agent/src/policy.rs`

Agent file access is limited to the execution workspace.
`WorkspacePolicy` rejects absolute paths, `..` traversal, secret
files (`.env`, `*.pem`, `*.key`, `id_rsa*`, `*secret*`,
`*credential*`, …) and host locations (`/etc`, `/proc`, `/sys`,
`/dev`, `/root`, the Docker socket).

## Network and secrets — default deny

- Network: the agent forces `NetworkPolicy::Deny` on every execution
  request (unit-tested across multi-execution runs). Host-level
  isolation is still incomplete (see README) — the policy is a
  request-level deny, not a kernel guarantee.
- Secrets: `sandbox-agent/src/secrets.rs` redacts Bearer tokens,
  JWT-shaped values, and `password=`/`api_key=`/`secret=`/`token=`
  assignments from the user task *and* from every tool-feedback
  message before the model sees them. Redaction runs on the raw
  output text before JSON serialization (redacting the serialized
  form would let a secret value swallow following lines).

## Destructive-action approval gate — `sandbox-api/src/approvals.rs`

Actions that delete/overwrite/export data or run outside the sandbox
require an explicit user approval record:

- `POST /v1/approvals` — request (body: `action`, `job_id?`,
  `target`, `reason`, `expires_in_secs?`; TTL clamps to 60 s–24 h,
  default 15 min). Returns the pending record.
- `GET /v1/approvals`, `GET /v1/approvals/:id` — list / fetch
  (owner-scoped; Operator+ sees all).
- `POST /v1/approvals/:id/approve`, `POST /v1/approvals/:id/deny` —
  decide a pending record. Expired records are marked expired and
  the decision is refused.
- Approvals are single-use: an enforcement point consumes the record
  with `ApprovalStore::take` (wrong action, wrong job, expired, or
  already-used approvals are rejected).

Enforcement: `DELETE /v1/executions/:id` consumes a `delete_job`
approval from the `X-Approval-Id` header **only when**
`CORTEXENV_REQUIRE_DELETE_APPROVAL=true` (default off, so the Phase 8
history flow keeps working). Unapproved deletes return 403 and are
audit-logged as `approval.blocked`; requests/decisions are logged as
`approval.requested` / `approval.decided`. New metrics:
`cortexenv_approvals_requested_total`,
`cortexenv_approvals_blocked_total`.

Limitations (honest): approvals are in-memory only — a restart drops
pending approvals, which fails closed (the action must be requested
again). The gate is an explicit confirmation step, not segregation of
duties: in this single-node MVP the same principal may request and
approve their own action; the agent has no access to this API and can
never approve anything for itself.

## Error → repair → rerun → final result — `react.rs`

A failed execution (non-zero exit or timeout) may be repaired and
retried, bounded by the repair budget; after that the run ends with
`RepairBudgetExhausted`. Partial results are carried on the outcome
(`AgentOutcome::steps`, one record per execution with success /
quarantined / injection categories, and `partial: true` when any step
failed or a repair was needed) and are never presented as final.

## Reproducibility — `sandbox-agent/src/config.rs`

Model/provider config comes from the environment only:
`CORTEXENV_LLM_BASE_URL`, `CORTEXENV_LLM_API_KEY`,
`CORTEXENV_LLM_MODEL`. A missing variable fails closed; no default
endpoint or placeholder key is ever substituted, and the key is never
logged, serialized, or included in metadata. Every outcome carries
`RunMetadata`: SHA-256 of the (secret-redacted) task prompt, model,
runtime (`sandbox`), template version (`react-v1`), and policy
version (`guardrails-v1`).

## Correctness suite — `sandbox-agent/src/correctness.rs`

Five known-answer CSV tasks (sum, mean, group-by, count+max,
rounded mean) with reference stdlib-only Python. The suite runs
through the agent path in tests, and every outcome checks claimed
numbers against values recomputed from the actual execution stdout
(`label: value` lines): a mismatch produces a hallucination warning
on `AnalysisVerdict`. A result is never final without a user
approval: `AgentOutcome::is_final()` is false until
`approve_final(approval_id)` attaches an approval record, and the
web UI shows results as "Draft — not final" until the user approves
them (Approvals card in the Analysis view).

## What is NOT verified

- No live LLM provider was used: all agent tests use a fake model
  (mock `ChatModel`) and a fake tool, except one test that runs
  Python through the real sandbox runtime. Provider behavior, real
  token counts, and real-model injection resistance are unverified.
- The injection pattern list is heuristic; adversarial prompt
  injection against a real model is not tested.
- The web approval UI was unit-tested and built, but not exercised
  in a real browser (no browser in this VM).
- The approval gate's delete enforcement is off by default; enabling
  it requires the UI (or API client) to request approval first —
  the History view's delete button does not yet do that.
