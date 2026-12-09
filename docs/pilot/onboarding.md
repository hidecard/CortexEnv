# Pilot onboarding guide (Phase 10)

For the pilot lead / operator. A pilot user should be running their
first analysis within 30 minutes of receiving their key.

## 1. Before you invite anyone

- [ ] The pilot deployment is up (`docker-compose.pilot.yml`, restricted
      mode) and `/health` returns 200 — see `docs/operations.md`
      (pilot procedures).
- [ ] The user is on the roster (`docs/pilot/roster.md`) with a role.
      Default role is `User`; give `Developer` only if they need to
      upload artifacts, `Operator`/`Administrator` to exactly one
      person each.
- [ ] Their key is provisioned
      (`scripts/provision-pilot-users.sh`) and handed over on a
      private channel. Never post a key in a group chat, ticket, or
      screenshot.
- [ ] They have read `docs/pilot/notice.md` (privacy, retention,
      acceptable use). Point them at it explicitly — "by using the
      pilot you agree to the notice" is the deal.

## 2. First login (5 minutes)

1. Open the pilot URL (from the pilot lead; TLS via Caddy).
2. Log in with the API key: **Login → API key → paste the key**.
   The key stays in the browser session only (sessionStorage); closing
   the tab signs out.
3. If login fails with 401: the key is wrong or the account is not
   provisioned — do not retry more than 3 times, tell the operator
   (repeated 401s are visible in the audit log as `auth.login_failed`
   and in the `CortexEnvAuthFailuresSpike` alert).

## 3. First analysis (15 minutes, synthetic data)

Use the sample datasets in `pilot-data/` first — they have known
answers, so the user can tell whether the tool is right.

1. **My data → Upload** `pilot-data/sales.csv` (or use the small-file
   path: the chat composer embeds files ≤ 256 KiB in the generated
   code; larger files stay workspace-local — see `web/README.md`).
2. **Analysis → ask** "Total revenue from sales.csv?" — the expected
   answer is **4345.00** (see `pilot-data/README.md`).
3. Review the generated Python **before** running it; edit if needed.
4. **Run** → watch the console → check the result table.
5. Try one more: "Revenue by region?" (North 1050 / South 1420 /
   East 900 / West 975).
6. **History** shows the runs; **Export** downloads the history as JSON.

If an answer does not match the known answer, that is a pilot finding,
not a user error: report it (see `docs/pilot/support.md`) with the
job id from History.

## 4. Real data (only after the synthetic run works)

- A real dataset needs written approval first — see
  `pilot-data/README.md` ("Onboarding a real-but-approved dataset").
- Strip unneeded personal columns before upload; never upload secrets
  or credentials as a "dataset".
- Parquet files can be uploaded and validated but **cannot be
  analysed yet** (no Parquet reader in the Python profile) — use
  CSV/JSON for the pilot.

## 5. What the pilot user should know

- Results are **drafts until approved**: the web UI shows
  "Draft — not final" until a `finalize_result` approval is granted
  (Phase 9). Do not act on an unapproved result.
- Destructive actions (deleting a job) need an approval; ask the
  operator if a delete is blocked with 403.
- The pilot runs in **restricted mode**: only Python runs, behind the
  child supervisor; WASM/JavaScript requests are rejected. The
  network is default-deny inside executions.
- The service is a **single node** with no high availability: if it
  is down, wait and tell the operator — do not hammer retry.
- Give feedback: after each task, the operator will ask for a 1–5
  rating (see `pilot-data/README.md`, feedback file). Honest low
  scores are the most useful pilot data.
- At the end of the pilot (or on request) your jobs, uploads, and
  artifacts are deleted — see `docs/pilot/notice.md`.

## 6. Offboarding

When a user leaves: operator removes their key from
`config/principals.json`, restarts the service, marks the roster row
`offboarded` with the date, and deletes their jobs/artifacts on
request (within 5 working days, confirmed to the user).
