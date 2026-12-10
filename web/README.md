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
  server derives the real organisation from the credential, and the
  API has a project model since Phase 16 (`GET/POST /v1/projects`,
  member management, per-project daily execution + storage quotas,
  `GET /v1/projects/:id/quota` — see `docs/projects.md`); the web UI
  does not yet call the project endpoints, so the picker is still
  local labels until it is wired up.
- **Workspace + upload** — CSV/JSON/Parquet, max 10 MB each (the server
  artifact cap), validated client-side (CSV/JSON parse, Parquet `PAR1`
  magic bytes). Files stay in memory in this tab. Parquet files are
  analysed by the server (`POST /v1/datasets/analyze`, Phase 19) for
  columns, row count and preview rows right after upload.
- **Ask about your data** — the chat composes editable Python from your
  question using the dataset's real columns. This is **template-based**:
  the server does have a live agent endpoint now (`POST
  /v1/agent/sessions/:id/run`, Phase 15 — see
  `docs/agent-sessions.md`), but the web chat is not wired to it yet
  and still composes from templates (the guardrails library is
  `sandbox-agent`). Review the code before running it. Generated code
  may use the allowlisted data packages (pandas, polars, numpy,
  matplotlib, scipy — Phase 15 Python environment template,
  `docs/python-environment.md`; the operator installs them into the
  image, stdlib-only otherwise).
- **How data reaches a run** — the v1 contract has no dataset
  upload/mount endpoint, so small CSV/JSON files (≤ 256 KiB) are
  embedded base64 in the generated code, which writes the file into the
  execution workspace before analysing it. Larger files stay
  workspace-local; Parquet can be previewed here (server analysis,
  Phase 19) but cannot be embedded into generated code — the Python
  runtime has no Parquet reader, so code generation still needs CSV
  or JSON.
- **Run / stop / retry / rerun** — async jobs (`POST
  /v1/execute/async`), cancel (`POST /v1/executions/:id/cancel`), retry
  and rerun resubmit the same code as a new job.
- **Live console** — WebSocket `/v1/stream` with polling fallback
  (1 s `GET /v1/executions/:id`). Two honest limits: the server stream
  sends job-status snapshots only, not incremental stdout/stderr, so
  output appears when the run finishes; and the client authenticates
  the socket with a `?token=<redacted> query parameter (Phase 18 — the
  server validates it through the same API-key/JWT path as header
  auth and never logs it), with reconnect (up to 4 attempts) and
  polling fallback when the upgrade is still rejected. Live streaming
  with auth is browser-tested (`tests/e2e/stream.spec.ts`).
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
- Live incremental stdout streaming still needs backend work; WS auth
  and the org/project endpoints are done (Phase 18 / Phase 16) — the
  web UI just does not call the project endpoints yet. Parquet analysis
  landed in Phase 19 (server endpoint + web UI preview).
- The E2E suite runs against the debug API binary built from the
  current working tree (`../target/debug/cortexenv-server`, started
  by Playwright per invocation). The suite used to expose a server
  bug — the global rate limiter was effectively burst 20, 1 req /
  10 s — fixed in Phase 17 (real 10 req/s now); see
  `docs/frontend-e2e.md`.

## Tests

`npm test` — 63 Vitest unit tests in 7 files, all passing: the API
client (headers, error mapping, request shape, `streamUrl` token),
CSV/JSON/Parquet validation, the NL→Python composer, i18n
completeness (every EN key exists in MM), session storage rules,
metrics parsing, and result-table extraction. `npm run build`
typechecks and builds into `web/dist`.

`npm run test:e2e` — 39 Playwright end-to-end tests, all passing,
against a live local API server + the built frontend (see
`docs/frontend-e2e.md`): browser UI specs (login 6, run 5, history 4,
usage 2, a11y 7, upload 3, live WS stream + reconnect 2) in
`tests/e2e/*.spec.ts` under the `chromium` project, plus HTTP-level
specs (`tests/e2e/api.spec.ts`, project `api`, 10 tests) that run with
no browser at all. Shortcuts: `npm run test:e2e:api` (API level only),
`npm run test:e2e:ui` (browser level only, single invocation).
