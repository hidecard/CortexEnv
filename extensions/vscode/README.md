# CortexEnv for VS Code (Phase 14 skeleton — 0.1.0)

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

## Tests

`npm test` compiles with `tsc` and runs `test/smoke.mjs`: the
vscode-free client (`src/client.ts`) is exercised against a stub API
in plain Node — 10 checks (execute, async, list/get execution,
session create/list/get/delete, 404 + unreachable-server errors).
The `src/extension.ts` glue (commands, quick picks, status bar) is
not covered by automated tests; exercise it manually with `F5`.

## Limits (honest)

- **Code runs are stateless.** `/v1/execute` runs one snippet in a
  fresh sandbox; a run does not append to an agent session and does
  not share state with the previous run.
- **No agent run from the editor.** There is no HTTP endpoint to *run*
  an agent session yet — the ReAct loop lives in the `sandbox-agent`
  crate, which the API crate cannot depend on (package cycle). Run
  agent sessions from the CLI (`cortexenv agent session run`) and use
  this extension to create/list/show them; see `docs/agent-sessions.md`.
- **Runtimes:** python and javascript only (the runtimes `/v1/execute`
  accepts). TypeScript, shell, and wasm files are not mapped.
- The extension is a skeleton: no tree view, no inline result
  decorations, no debugger integration — those are follow-ups, not
  this phase.
