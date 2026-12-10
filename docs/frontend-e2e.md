# Frontend E2E tests (Phase 16, TODO 307)

Two levels, honestly labelled. Both run against a **live local API
server** (the prebuilt debug binary `target/debug/cortexenv-server`)
plus the **built frontend** served by `vite preview`.

## Levels

| Level | Project | What it proves | Run |
| --- | --- | --- | --- |
| Browser E2E | `chromium` | Real Chromium drives the real UI: sign-in, run Python, history, usage dashboard, export, a11y/responsive checks | `npm run test:e2e:ui` (or full `npm run test:e2e`) |
| API-level E2E | `api` | Same flows at the HTTP level with no browser (Playwright `request` fixture): auth, sync + async execute, history, cancel, delete, approvals, metrics, error paths | `npm run test:e2e:api` |

The API level is the fallback when no browser binary is available in
the VM. It is **not** a relabelled unit test: it starts the real server
and exercises real HTTP end to end. Browser specs are the only ones
that prove the UI works.

## Coverage

- `tests/e2e/login.spec.ts` — bad credential rejected, empty credential
  rejected, valid key lands on Analysis, deep-link redirect to login,
  sign-out clears sessionStorage.
- `tests/e2e/run.spec.ts` — Python run shows stdout in the console and
  the Draft badge; a run whose code raises shows the traceback in
  stderr (the job itself reports "completed" — see below); a run that
  exceeds its timeout reports failed; empty code submits nothing;
  Stop cancels a long-running job.
- `tests/e2e/history.spec.ts` — a completed job appears with its
  output, search filters, export downloads
  `cortexenv-history.json` containing the run, rerun prefills the code.
- `tests/e2e/usage.spec.ts` — jobs-by-state counts after a run; the
  metrics panel renders for this key (Operator role) instead of the
  403 fallback note.
- `tests/e2e/a11y.spec.ts` — static checks that need no human eye:
  `lang`, viewport (no `maximum-scale`), title, skip link, every login
  control labelled, analysis controls labelled, language switch updates
  `<html lang>`, brand title is a real `h1`, no horizontal overflow at
  390 px on login + analysis, artifact images carry `alt`.
- `tests/e2e/upload.spec.ts` — browser upload flow (Phase 17, Parquet
  analysis added Phase 19): CSV upload shows row/column counts +
  preview table, JSON upload the same, Parquet upload is analysed by
  the server (`POST /v1/datasets/analyze`) and shows its columns, row
  count and preview, bad file type and bad-Parquet files rejected with
  an error, remove clears the file. CSV/JSON upload is client-side
  parsing (`web/src/data/files.ts`); Parquet needs the server round-trip.
- `tests/e2e/stream.spec.ts` — live WebSocket streaming (Phase 18):
  a run's terminal status arrives as a real WS frame (tracked via a
  `window.WebSocket` wrapper installed before the app loads — the
  status line shows `(websocket)` while running and a `completed`
  frame is seen on a socket), and closing the socket once mid-run
  reconnects (a second socket opens) and still reaches `completed`.
  The WS authenticates with `?token=` (see below).
- `tests/e2e/api.spec.ts` — health, 401 without/wrong key, sync
  execute, malformed contract → 400, async execute → poll to completed
  → appears in history, non-zero exit recorded as failed with the
  exit code named and the traceback in stderr + delete → 404 after, a job that exceeds its
  timeout reports failed, cancel stops a running job, metrics readable,
  approval request → approve, unknown route → 404.

## How to run

```bash
cd web
npm install            # pulls @playwright/test (devDependency)
npm run test:e2e       # build + api project + one chromium run per spec file
npm run test:e2e:api   # API level only, no browser, no frontend build
npm run test:e2e:ui    # browser level only (single invocation)
```

Requirements:

- Chromium: `npx playwright install chromium chromium-headless-shell`
  (downloads ~260 MB into `~/.cache/ms-playwright`). The download
  stages through `TMPDIR` — if `/tmp` is a small tmpfs, point `TMPDIR`
  at a directory on the big disk first
  (`TMPDIR=$HOME/tmp-pw npx playwright install chromium`).
- The API server binary: `target/debug/cortexenv-server`. Rebuild it
  with `cargo build -p sandbox-api --bin cortexenv-server` once the
  tree compiles; the tests pick it up automatically.
- Nothing may already listen on 127.0.0.1:18080 (API) or 127.0.0.1:4173
  (preview): `reuseExistingServer` is `false` on purpose (see below).
  The test server runs in `trusted` mode with the test-only key
  `e2e-test-key-123` (override with `E2E_API_KEY`) and scratch data in
  `web/tests/e2e/.data` (gitignored; wiped by the run script only when
  you remove it — the server reuses it across invocations).

## The global rate limit shapes the suite (read this)

The API's global limiter is configured in
`crates/sandbox-api/src/lib.rs` as

```rust
GovernorConfigBuilder::default()
    .per_millisecond(100)
    .burst_size(20)
```

— burst 20, sustained **10 requests per second**. This was a bug
until Phase 17: the old `.per_second(10)` in tower_governor 0.4.3
set a **period of 10 seconds**, not 10 requests per second
(`finish()` built `Quota::with_period(10s).allow_burst(20)`), so the
live server allowed burst 20 then 1 request per 10 s sustained.
Phase 17 fixed the call to `.per_millisecond(100)` (verified against
the crate source) and added a Rust regression test
(`global_rate_limiter_allows_ten_requests_per_second`: a 30-request
burst 429s, then 1.1 s refills ~11 tokens). The per-principal
limiter (5/s, burst 10) is separate and was never the one firing;
the 429s come from the global governor, which also throttles
`/health`.

The suite is still shaped conservatively around the limiter, which
is now mostly belt-and-braces:

- One fresh server (fresh 20-token burst) per spec file:
  `test:e2e` runs the api project, then one chromium invocation per
  spec file. This is no longer strictly required at 10 req/s, but
  kept — it also isolates the specs from each other.
- History/usage specs seed their job via the API (`seedCompletedJob`
  in `tests/e2e/helpers.ts`) instead of a UI run per test.
- Every API call in `api.spec.ts` goes through `apiCall`, which
  retries 429s honouring `x-ratelimit-after` (up to 8 times).
- UI login/run helpers retry a rate-limited submit/sign-in once the
  bucket refills (~2 s at 10 req/s). Job polling needs no retry:
  `followJob` already swallows transient poll errors.
- Unauthenticated requests (bad key → 401, WS upgrade → 401) are
  rejected by the auth layer *before* the governor, so they cost no
  tokens. Authenticated requests all cost one.

## Non-zero exits are "failed" (fixed in Phase 17)

The async dispatcher (`crates/sandbox-api/src/lib.rs`,
`spawn_job_dispatcher`) used to transition a job to `Completed`
whenever the run returned `Ok(result)` and was not
cancelled/timed out — **`exit_code` was never checked**, so a script
that raised (`exit_code: 1`, traceback in `result.stderr`) was a
`completed` job. Phase 17 fixed the mapping: a non-zero exit now
transitions to `Failed` with the error `execution exited with code
N`, the result (exit code + stderr) is kept on the record, and the
`failed` shape of the single-job GET carries that result, so the UI
still renders the traceback in the console. `record_result` counts
a non-zero exit as a failed execution in the metrics too (not
completed). The specs assert the new behaviour (`api.spec.ts` exit-1
test, `run.spec.ts` raise test); Rust regression tests
(`async_job_nonzero_exit_reports_failed`,
`nonzero_exit_counts_as_failed_not_completed`) pin the mapping and
the counters. The sync path returns the bare `ExecutionResult` and
is unchanged — its `exit_code` was always visible.

## Static a11y / responsive pass (TODO 306)

Done without a browser, 2026-12-09:

- Verified in source + built HTML: `lang="en"`, viewport meta
  (no zoom blocking), skip link, `:focus-visible` rings,
  `aria-live` status/console, `role="alert"` errors, labelled form
  controls on every view, `alt` on artifact images
  (`renderArtifact` sets `alt=entry.path`), `prefers-reduced-motion`,
  dark-mode palette, single column under 900 px, wrapping header /
  toolbars / run controls, horizontal-scroll containers for tables
  and console output.
- Fixed (cheap, real): `<html lang>` now follows the language
  switcher (`I18n.setLocale` + constructor, `web/src/i18n.ts`) —
  before, switching to Burmese left `lang="en"`; and the brand title
  is now a real `h1` (`web/src/main.ts`, `web/src/styles.css`) —
  before, the page had no `h1` at all.
- Still needs a real browser pass (not done here): keyboard-only
  walkthrough, screen-reader announcement order, colour-contrast
  measurement at 360 px, and dark-mode rendering of SVG diagrams
  (the diagram-text fix of 2026-12-09 changed fills; a visual check
  is still open).

## WebSocket auth via `?token=` (fixed in Phase 18)

A browser WebSocket cannot send custom headers, so with auth
configured the `/v1/stream` upgrade used to be rejected (401) and
the app always fell back to polling. Phase 18 accepts an optional
`token` query parameter on `GET /v1/stream` (`crates/sandbox-api/src/lib.rs`,
`authenticate` + `stream_query_token`): it is validated through the
exact same API-key/JWT path as the `Authorization` / `X-Api-Key`
headers — no new auth scheme — and the resulting principal is used
for the existing `job_visible_to` check. An invalid or missing
credential is still rejected with the existing 401; a valid token
for a job the principal may not see still returns 404.

Security trade-off, stated honestly: a credential in a URL can
appear in browser history and in any proxy that logs full request
URLs — that is a client-side concern the server cannot fix, and the
reason the header path stays preferred everywhere headers are
possible. What the server does guarantee: its own request log never
records the query string (`observability::request_log_path` returns
the path only, pinned by a test), and the auth-failure audit event
records method + path only (pinned by the Rust WS test, which
asserts no audit detail contains either the valid or the invalid
token value). The frontend appends the token only when it holds a
credential (`CortexEnvClient.streamUrl`); the polling fallback is
kept for upgrades that are still rejected.

## What is still NOT covered

- Org/project endpoints, multi-user / multi-key behaviour. (Parquet
  analysis is covered since Phase 19; code generation for Parquet
  datasets is still unavailable — the Python runtime has no Parquet
  reader.)
