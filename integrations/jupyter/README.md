# CortexEnv Jupyter kernel (Phase 14 starting point — 0.1.0)

A Jupyter kernel that executes cells in the CortexEnv sandbox through
the v1 API (`POST /v1/execute`). One cell = one synchronous sandbox
execution; stdout/stderr come back as Jupyter stream messages and a
non-zero exit code becomes an `error` execute reply.

## Install

```sh
# from the CortexEnv repo root, in the Python that has Jupyter:
pip install -e integrations/jupyter

# register the kernelspec (edit CORTEXENV_BASE_URL to your server first):
jupyter kernelspec install --user integrations/jupyter/cortexenv_kernel/kernelspec \
    --name cortexenv
```

The kernelspec runs `python -m cortexenv_kernel`; it must be installed
in the same Python environment that runs Jupyter. Configuration is by
environment, read when the kernel starts:

| Variable | Default | Meaning |
|---|---|---|
| `CORTEXENV_BASE_URL` | `http://127.0.0.1:8080` | CortexEnv API server |
| `CORTEXENV_API_KEY` | _(empty)_ | Sent as the `X-API-Key` header |
| `CORTEXENV_KERNEL_LANGUAGE` | `python` | `python` or `javascript` — the runtime for every cell in this kernel |

For a JavaScript kernel, install a second kernelspec with
`CORTEXENV_KERNEL_LANGUAGE=javascript` in its `env` and
`"language": "javascript"`.

## Tests

```sh
# needs ipykernel + jupyter_client (the venv used in Phase 14 has them):
PYTHONPATH=integrations/jupyter python -m unittest discover -s integrations/jupyter/tests -v
```

6 tests: `execute_code` posts language/code + `X-API-Key` to
`/v1/execute` (stub server), no key header when unset, unreachable
server and HTTP errors raise `CortexEnvError`, the kernelspec JSON is
valid, and — the real proof — two end-to-end tests start the actual
kernel through `jupyter_client` and execute a cell (stdout round-trip)
and a failing cell (`error` reply, `ExecutionError`, stderr stream).

## Limits (honest)

- **Stateless cells.** Every cell is a fresh `/v1/execute` call, so
  variables, imports, and files do not carry between cells. A stateful
  kernel needs a server-side "execute inside a session" API, which
  does not exist yet — agent sessions persist conversation/tool state,
  not code execution state. That is the next step, not this phase.
- **One language per kernel** (see the table above).
- **No debugger, no completions, no rich display** — `do_execute`
  only; `do_complete`/`do_inspect` are not implemented, and results
  are plain text streams (no `execute_result` mime bundles).
- The kernel needs a reachable API server; without one, cells fail
  with `CortexEnvError` (failing closed, never silently local).
