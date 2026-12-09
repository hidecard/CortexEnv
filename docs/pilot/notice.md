# Privacy, retention, and acceptable-use notice (Phase 10)

Trusted pilot notice for CortexEnv v0.1 (Private AI Data Analyst).
By using the pilot you agree to this notice. The pilot lead must give
every pilot user this document before provisioning their key.

## What the service stores about you

- **Your jobs:** the code you submit, its stdout/stderr, and the
  results — stored as one JSON file per job in the server data dir.
- **Your uploads and artifacts:** dataset files you upload and files
  your code produces (charts, tables), stored content-addressed by
  SHA-256.
- **Audit events:** an append-only, hash-chained log
  (`audit/audit.jsonl`) recording who submitted, cancelled, deleted,
  or approved what, and when — including failed logins
  (`auth.login_failed`). Audit entries are secret-redacted before
  storage.
- **Metrics:** aggregate counters (executions, timeouts, durations)
  on `/metrics`, visible only to Operator+ principals. No per-user
  browsing history is kept beyond job ownership.

## Retention and deletion

- Jobs are retained **30 days** (`CORTEXENV_JOB_RETENTION_DAYS`),
  artifacts **30 days** (`CORTEXENV_ARTIFACT_TTL_DAYS`) — these are
  the code defaults in `crates/sandbox-api/src/durable.rs`. The
  operator may shorten them, never lengthen them for the pilot.
- At the end of the pilot, all pilot jobs, uploads, artifacts, and
  the audit log are deleted (the operator keeps only the pilot report
  numbers, which contain no job content).
- **Deletion on request:** any pilot user may ask for their jobs,
  uploads, and artifacts to be deleted at any time. The operator must
  do it within **5 working days** and confirm it to the requester.
  Audit entries that record the fact of a deletion are kept until the
  pilot ends (they contain no job content).
- Backups (`cortexenv backup`) contain the same data and are deleted
  on the same schedule; a backup is never kept longer than the data
  it holds.

## Who can see your data

- Only you (your jobs are owner-checked: another principal gets 404),
  the pilot Operator/Administrator (for support and triage), and the
  pilot lead. There is no external access: the service is behind a
  reverse proxy on a private host, and `/metrics` and `/v1/audit`
  require Operator+/Administrator roles.
- The AI model (if one is configured) receives your task prompt and
  execution output after secret redaction — see
  `docs/agent-guardrails.md`. Your API key is never sent to the model.
- Nothing is shared with third parties, sold, or used for training.

## Acceptable use (pilot)

You **may**:

- Analyse your own data and the provided synthetic datasets.
- Upload real-but-approved datasets (approval first — see
  `pilot-data/README.md`).
- Report bugs, wrong answers, and confusing UI — that is the point of
  the pilot.

You **must not**:

- Upload credentials, API keys, tokens, passwords, or private keys as
  data. The agent redacts secrets from model context, but the file
  would still sit in the workspace.
- Upload data you do not have the right to share (other people's
  personal data, confidential work data without owner approval).
- Try to escape the sandbox, read host files, reach the network from
  inside an execution, probe other users' jobs, or attack the service.
  Escape/traversal attempts are audit-logged; the pilot lead will
  remove your access.
- Use the pilot for anything illegal, or for live trading, medical
  decisions, or safety-critical decisions. Results are drafts until
  approved (Phase 9) and the service is a pilot, not a production
  system.
- Share your API key with anyone. If you think it leaked, tell the
  operator immediately so it can be rotated.

## Honest limits (read before you rely on anything)

- **Restricted mode only:** Python behind the child supervisor;
  WASM/JavaScript are rejected; hostile-code mode refuses to start.
  The isolation boundary is not a certified hostile-code boundary:
  the pivot_root minimal rootfs is unfinished (5 escape tests are
  `#[ignore]`d), cgroup enforcement has no kernel-level evidence in
  this environment, and no independent security review has happened.
  Treat the pilot as **trusted users on a private host**, not as a
  public sandbox.
- No high availability (single node), no live AI-agent HTTP endpoint
  yet (the web chat is a template composer — Phase 9), Parquet
  analysis is not available, and the web UI has not had a browser
  accessibility/E2E pass.
- If the service behaves unexpectedly, stop and report it rather than
  working around it — see `docs/pilot/support.md`.
