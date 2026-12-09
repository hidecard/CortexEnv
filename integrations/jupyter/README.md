# CortexEnv Jupyter kernel (Phase 15 — 0.1.0)

A Jupyter kernel that executes cells in the CortexEnv sandbox through
the v1 API (`POST /v1/execute`). One cell = one synchronous sandbox
execution; stdout/stderr come back as Jupyter stream messages and a
non-zero exit code becomes an `error` execute reply.

## Stateful cells

The kernel keeps a per-kernel history of successfully executed cell
sources. Each new cell sends the accumulated history + the new cell
as one `POST /v1/execute` call, so variables (and imports) defined in
an earlier cell are visible in later cells:

```python
# cell 1
answer = 41
# cell 2 — the kernel actually sends "answer = 41\nprint(answer + 1)"
print(answer + 1)   # -> 42
```

- A **failing cell is not appended** to the history, so it cannot
  pollute later cells.
- The **`%reset` line magic** (a cell containing only `%reset`)
  clears the history without touching the server; the next cell
  starts from scratch.
- **History cap: 64 cells / 64 KiB total** (UTF-8 source). When the
  next successful cell would exceed either bound, the oldest cells
  are dropped first. A single cell larger than 64 KiB still stays —
  it is only trimmed away by later appends.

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
# needs ipykernel + jupyter_client in a venv, e.g.:
#   python3 -m venv .venv && .venv/bin/pip install ipykernel jupyter_client
PYTHONPATH=integrations/jupyter python -m unittest discover -s integrations/jupyter/tests -v
```

17 tests: `execute_code` posts language/code + `X-API-Key` to
`/v1/execute` (stub server), no key header when unset, unreachable
server and HTTP errors raise `CortexEnvError`, the kernelspec JSON is
valid, two end-to-end tests start the actual kernel through
`jupyter_client` and execute a cell (stdout round-trip) and a failing
cell (`error` reply, `ExecutionError`, stderr stream) — plus 7
history unit tests (replay, failing cell not appended, `%reset`,
cell/byte caps) and 3 stateful end-to-end tests against a stub that
really executes the replayed code in a fresh namespace per request
(variable carries cell 1 → cell 2, failing cell does not pollute,
`%reset` clears).

## Limits (honest)

- **History is replayed, not kept alive.** There is no server-side
  "execute inside a session" API — the kernel re-sends all history
  with every cell. Consequences: side effects re-run on every later
  cell (`x += 1` increments again each time, prints repeat), and a
  long history makes every request bigger (capped at 64 cells /
  64 KiB, oldest dropped first). A true persistent interpreter needs
  that server-side API; this replay is the workaround, not a
  replacement.
- **One language per kernel** (see the table above).
- **No debugger, no completions, no rich display** — `do_execute`
  only; `do_complete`/`do_inspect` are not implemented, and results
  are plain text streams (no `execute_result` mime bundles).
- The kernel needs a reachable API server; without one, cells fail
  with `CortexEnvError` (failing closed, never silently local).
