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
- `tests/e2e/api.spec.ts` — health, 401 without/wrong key, sync
  execute, malformed contract → 400, async execute → poll to completed
  → appears in history, non-zero exit recorded as completed with the
  traceback in stderr + delete → 404 after, a job that exceeds its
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
  tree compiles; the tests pick it up automatically. The working tree
  did **not** compile when these tests were written (E0382 in
  `crates/sandbox-api/src/lib.rs`, another agent's in-flight edit), so
  the suite runs against the prebuilt debug binary from 2026-12-09.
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
    .per_second(10)
    .burst_size(20)
```

but in tower_governor 0.4.3 `per_second(n)` sets a **period of n
seconds**, not n requests per second: `finish()` builds
`Quota::with_period(10s).allow_burst(20)`. Measured on the live
server (fresh process): burst 20, then **1 request per 10 s**
sustained — 22/30 requests succeed at 1 req/s, 429s with body
`Too Many Requests! Wait for 4s` and `x-ratelimit-after`. The
per-principal limiter (5/s, burst 10) is *not* the one firing; the
429s come from the global governor, which also throttles `/health`.

This is a **server bug, not a test artifact** (TODO: fix the call to
`.per_millisecond(100)` for 10/s, or build the `governor::Quota`
directly; `docs/security-testing.md` already has a rate-limit test
item). Consequences for the suite, all deliberate:

- One fresh server (fresh 20-token burst) per spec file:
  `test:e2e` runs the api project, then one chromium invocation per
  spec file. A single invocation for the whole suite would drain the
  bucket mid-run.
- History/usage specs seed their job via the API (`seedCompletedJob`
  in `tests/e2e/helpers.ts`) instead of a UI run per test.
- Every API call in `api.spec.ts` goes through `apiCall`, which
  retries 429s honouring `x-ratelimit-after` (up to 8 times).
- UI login/run helpers retry a rate-limited submit/sign-in once the
  bucket refills (~11 s). Job polling needs no retry: `followJob`
  already swallows transient poll errors.
- Unauthenticated requests (bad key → 401, WS upgrade → 401) are
  rejected by the auth layer *before* the governor, so they cost no
  tokens. Authenticated requests all cost one.

If the limiter is ever fixed to a real 10/s, the retries become
no-ops and the per-file split can be dropped back to a single
`playwright test` invocation.

## Non-zero exits are "completed", not "failed" (server behaviour)

The async dispatcher (`crates/sandbox-api/src/lib.rs`,
`spawn_job_dispatcher`) transitions a job to `Completed` whenever
the run returns `Ok(result)` and is not cancelled/timed out —
**`exit_code` is never checked**. A script that raises
(`exit_code: 1`, traceback in `result.stderr`) is therefore a
`completed` job; only infrastructure errors, timeouts and cancels
reach `Failed`/`TimedOut`/`Cancelled`. The UI shows the same thing
("completed in …" + traceback in the console). The specs assert this
real behaviour (`api.spec.ts` exit-1 test, `run.spec.ts` raise test)
and cover the genuine `Failed` path with a timeout test instead.
Whether `exit_code != 0` *should* mean `Failed` is a server-side
product decision — flagged here, not changed by these tests.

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

## What is still NOT covered

- File upload / chat composer flows in the browser (CSV upload,
  template composition) — unit-tested only.
- Live WebSocket streaming with auth (the browser cannot send auth
  headers, so the app polls; the 429-tolerant polling path *is*
  covered by the run specs).
- Parquet analysis, org/project endpoints, multi-user / multi-key
  behaviour.
- The E2E server is the prebuilt debug binary, not the current tree
  (tree does not compile — see above). Re-run the suite after the
  next `cargo build` to cover current server code.
