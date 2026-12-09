# CortexEnv Analyst — web frontend

Private AI Data Analyst MVP web frontend for the CortexEnv v1 API.
Vite + TypeScript, no UI framework. English/Burmese UI.

## Run it

```bash
cd web
npm install
npm run dev        # http://localhost:5173, API proxied to 127.0.0.1:8080
npm test           # vitest unit tests
npm run build      # typecheck + production build into web/dist
npm run preview    # serve the production build (proxy still applies)
```

Start the API first (from the repo root):

```bash
export CORTEXENV_SECURITY_MODE=trusted
cargo run -p sandbox-api --bin cortexenv-server   # 127.0.0.1:8080
```

## How it is deployed

The API sends **no CORS headers**, so a browser page on another origin
cannot call it. Two supported shapes:

1. **Development** — `npm run dev`; Vite proxies `/health`, `/metrics`,
   and `/v1/*` to `http://127.0.0.1:8080` (override with
   `CORTEXENV_API_URL`).
2. **Deployment** — serve the built `web/dist` from the **same origin**
   as the API (e.g. both behind the Caddy/nginx reverse proxy in
   `docs/operations.md`), or set a Server URL on the sign-in page that
   points at a same-origin path. A cross-origin Server URL will be
   blocked by the browser; that is a backend CORS decision, not a
   frontend bug.

## What it does

- **Sign in** — API key (`X-Api-Key`) or JWT (`Bearer`). The credential
  lives in `sessionStorage` only and is forgotten when the tab closes.
  There is no `/v1/me` endpoint, so sign-in is verified with
  `GET /v1/executions` (200 = accepted, 401 = rejected). Roles are not
  exposed by the API; role-gated features (metrics, audit) are attempted
  and degrade to a plain-language note on 403.
- **Organisation / project** — session labels picked at sign-in. The
  server derives the real organisation from the credential, and the API
  has no project model yet (Phase 6 partial), so these are local labels
  until the backend adds org/project endpoints.
- **Workspace + upload** — CSV/JSON/Parquet, max 10 MB each (the server
  artifact cap), validated client-side (CSV/JSON parse, Parquet `PAR1`
  magic bytes). Files stay in memory in this tab.
- **Ask about your data** — the chat composes editable Python from your
  question using the dataset's real columns. This is **template-based**:
  there is no live AI-agent endpoint on the server (the ReAct loop is a
  library, not an HTTP endpoint; the guardrails library is
  `sandbox-agent`). Review the code before running it. Generated code is stdlib-only — no
  pandas/numpy is assumed, because the runtime has no allowlisted
  package profile yet.
- **How data reaches a run** — the v1 contract has no dataset
  upload/mount endpoint, so small CSV/JSON files (≤ 256 KiB) are
  embedded base64 in the generated code, which writes the file into the
  execution workspace before analysing it. Larger files stay
  workspace-local; Parquet is validated and stored but cannot be
  analysed yet (no mount endpoint, no guaranteed Parquet reader).
- **Run / stop / retry / rerun** — async jobs (`POST
  /v1/execute/async`), cancel (`POST /v1/executions/:id/cancel`), retry
  and rerun resubmit the same code as a new job.
- **Live console** — WebSocket `/v1/stream` with polling fallback
  (1 s `GET /v1/executions/:id`). Two honest limits: the server stream
  sends job-status snapshots only, not incremental stdout/stderr, so
  output appears when the run finishes; and a browser WebSocket cannot
  send auth headers, so on an auth-configured server the stream is
  rejected (401) and the app polls instead. Live streaming with auth
  needs a backend WS auth mechanism (query token or cookie).
- **Results** — stdout/stderr, CSV/JSON tables found in stdout,
  artifacts rendered by media type (image/SVG inline, HTML in a
  sandboxed iframe, PDF embedded, text preview, everything downloadable
  via `GET /v1/artifacts/:sha256`). Results are **drafts until you
  approve them**: the Results card shows “Draft — not final” and a
  “Mark result as final” button, which requests a `finalize_result`
  approval; the Approvals card lists pending approvals with
  Approve/Deny buttons, and approving flips the badge to “Final —
  approved” (Phase 9). Approvals expire after 15 minutes by default
  and are single-use.
- **History** — cursor pagination, client-side search/filter, detail
  view, rerun, delete (terminal jobs only), JSON export. Note: when
  the server runs with `CORTEXENV_REQUIRE_DELETE_APPROVAL=true`,
  deleting a job needs an approved `delete_job` approval
  (`X-Approval-Id` header); the History delete button does not
  request one yet, so deletes are rejected with 403 in that mode.
- **Usage** — server metrics (`GET /metrics`, Operator+) plus the
  account's own history counts; documented defaults (4 runs per
  principal, 10 per org) are shown as configuration.
- **My data** — export history as JSON; clear local workspace + sign
  out (removes browser-local files and the session credential only).
- **Errors in plain language** — every API failure is mapped to an
  EN/MM headline (timeout, quota, isolation, auth, capacity…); the raw
  server message stays available under “Details”.
- **Accessibility / responsive** — semantic landmarks, skip link, focus
  rings, `aria-live` status, dark-mode aware, single column under
  900 px.

## What is NOT verified yet

- Visual/accessibility review in a real browser is still open (the
  static pass + in-browser checks in `tests/e2e/a11y.spec.ts` cover
  metadata, labels, `lang` switching and 390 px overflow only).
- Parquet analysis, live stdout streaming, WS auth, and org/project
  endpoints all need backend work (see Phase 9 / later phases).
- The E2E suite runs against the prebuilt debug API binary (the
  working tree did not compile when the tests were written); re-run
  after the next `cargo build`. The suite also exposed a server bug:
  the global rate limiter is effectively burst 20, 1 req / 10 s (see
  `docs/frontend-e2e.md`).

## Tests

`npm test` — 62 Vitest unit tests in 7 files, all passing: the API
client (headers, error mapping, request shape), CSV/JSON/Parquet
validation, the NL→Python composer, i18n completeness (every EN key
exists in MM), session storage rules, metrics parsing, and
result-table extraction. `npm run build` typechecks and builds into
`web/dist`.

`npm run test:e2e` — Playwright end-to-end tests against a live local
API server + the built frontend (see `docs/frontend-e2e.md` for the
full design and the rate-limit caveats): browser UI specs (login,
run, history, usage, a11y) in `tests/e2e/*.spec.ts` under the
`chromium` project, plus HTTP-level specs (`tests/e2e/api.spec.ts`,
project `api`) that run with no browser at all. Shortcuts:
`npm run test:e2e:api` (API level only), `npm run test:e2e:ui`
(browser level only, single invocation).
