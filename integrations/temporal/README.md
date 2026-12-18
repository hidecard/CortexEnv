# Temporal integration (example)

`cortexenv_workflow.py` defines a `CortexEnvExecuteWorkflow` with
one activity (`cortexenv_execute_code`) that executes code
through `POST /v1/execute` using only the standard library.

## Setup

1. `pip install temporalio` in your worker environment.
2. Register the activity and workflow with your worker:

   ```python
   from cortexenv_workflow import CortexEnvExecuteWorkflow, execute_code

   worker = Worker(
       client,
       task_queue="cortexenv",
       workflows=[CortexEnvExecuteWorkflow],
       activities=[execute_code],
   )
   ```

3. Set worker environment variables:
   - `CORTEXENV_URL` — base URL, e.g. `http://localhost:8080`
     (no trailing slash).
   - `CORTEXENV_API_KEY` — API key; omit only for a no-auth
     trusted-dev server.
4. Start the workflow with `ExecuteInput(code=..., runtime=...)`
   (runtimes: `python`, `javascript`, `typescript`, `shell`, `r`,
   `julia`, `c`, `cpp`, `go`, `rust`, `wasm`). The result is the
   bare `ExecutionResult` dict.

Idempotency: Temporal retries activities and sync
`/v1/execute` does not honor `Idempotency-Key`, so a retry
re-executes. Fine for pure computation; for side-effecting code
use `POST /v1/execute/async` with an `Idempotency-Key` derived
from the workflow/activity IDs and poll `GET /v1/executions/{id}`
(see `docs/openapi-v1.yaml` and the module docstring).

Status: example integration. The payload builder and error
handling are unit-checked locally by
`scripts/validate-integrations.py` (the file imports without
`temporalio` installed); not run against a live Temporal server
in this repo's CI.
