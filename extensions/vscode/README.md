# CortexEnv for VS Code (Phase 15 — 0.1.0)

Run code in the CortexEnv sandbox and manage agent sessions without
leaving VS Code. The extension talks to the CortexEnv v1 HTTP API
(`docs/openapi-v1.yaml`); it does not bundle a server.

## Setup

1. Start a CortexEnv API server (see `docs/quickstart.md`).
2. In VS Code, set `cortexenv.baseUrl` (default `http://127.0.0.1:8080`)
   and, if the server requires one, `cortexenv.apiKey` (sent as the
   `X-API-Key` header).
3. Run `npm install && npm run compile` in this directory to build
   `out/`, then launch the extension (`F5` in VS Code) or package it
   with `vsce`.

## Commands

| Command | What it does |
|---|---|
| CortexEnv: Run Current File | POST the open file to `/v1/execute` (sync); stdout/stderr + exit code land in the **CortexEnv** output channel. Language comes from the file extension (`.py` → python, `.js`/`.mjs`/`.cjs` → javascript) or the `cortexenv.defaultLanguage` fallback. |
| CortexEnv: Run Current File (Async) | POST to `/v1/execute/async`, then polls `/v1/executions/{id}` (2 s interval, 5 min cap) and shows the result. |
| CortexEnv: Run Selection | Run the selection (or the whole file when nothing is selected). |
| CortexEnv: Show Recent Executions | GET `/v1/executions` (20 latest), pick one to re-display. |
| CortexEnv: Create Agent Session | POST `/v1/agent/sessions` (optional title); becomes the active session, shown in the status bar. |
| CortexEnv: List Agent Sessions | GET `/v1/agent/sessions`; picking one makes it active and shows its history. |
| CortexEnv: Show Active Agent Session | GET `/v1/agent/sessions/{id}` for the active session (or pick one). |
| CortexEnv: Clear Active Agent Session | Forget the active session (server-side session is untouched). |
| CortexEnv: Run Task in Active Agent Session | Prompt for a task, POST it to `/v1/agent/sessions/{id}/run` for the active session; the answer + iteration/repair/model-call/token stats land in the **CortexEnv** output channel. Needs an active session first (create or list one). |

## Tests

`npm test` compiles with `tsc` and runs two suites against a stub API
in plain Node — no VS Code needed:

- `test/smoke.mjs` — the vscode-free client (`src/client.ts`): 13
  checks (execute, async, list/get execution, session
  create/list/get/delete, `runSession` + its 404/503 errors, 404 +
  unreachable-server errors).
- `test/glue.mjs` — the `src/extension.ts` glue: the `vscode` module
  is stubbed (via a `Module._load` patch), the real compiled extension
  is loaded, `activate()` is called with a stub context, and the
  registered commands are driven end to end: 15 checks (all 9 commands
  registered; run-file sync with python/`.js` language mapping;
  run-selection runs only the selection; async flow polls running →
  completed; session create/list/show + status bar; `runSession`
  posts the task and shows answer + stats; no-editor / no-active-
  session warnings; unreachable-server, 404, and 503 errors surface as
  readable messages instead of crashing).

## Limits (honest)

- **Code runs are stateless.** `/v1/execute` runs one snippet in a
  fresh sandbox; a run does not append to an agent session and does
  not share state with the previous run.
- **Agent runs need a configured LLM.** `POST /v1/agent/sessions/{id}/run`
  answers 503 when the server has no agent LLM configured; the
  extension surfaces that as a readable error. Agent runs are also
  bound to the session's owner: a 404 means unknown session or a
  session owned by someone else, and a 422 means the run itself
  failed.
- **Runtimes:** python and javascript only (the extension maps `.py`
  / `.js` files; the API itself also accepts wasm, but there is no
  file-extension mapping for it). TypeScript and shell files are not
  mapped.
- The extension is a skeleton: no tree view, no inline result
  decorations, no debugger integration — those are follow-ups, not
  this phase.
