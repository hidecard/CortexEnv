# Apache Airflow integration (example)

`cortexenv_dag.py` defines one DAG (`cortexenv_execute_example`)
with a `PythonOperator` task that executes code through
`POST /v1/execute` using only the standard library.

## Setup

1. Copy `cortexenv_dag.py` into your Airflow DAGs folder.
2. Set environment variables for the Airflow worker:
   - `CORTEXENV_URL` — base URL, e.g. `http://localhost:8080`
     (no trailing slash).
   - `CORTEXENV_API_KEY` — API key; omit only for a no-auth
     trusted-dev server.
3. Trigger the DAG manually, or copy `execute_code` /
   `build_execution_request` into your own DAG and pass
   `code`/`runtime` via `op_kwargs` (runtimes: `python`,
   `javascript`, `typescript`, `shell`, `r`, `julia`, `c`, `cpp`,
   `go`, `rust`, `wasm`).

Behavior: the task returns the bare `ExecutionResult` dict
(XCom-friendly) and fails on HTTP errors, timeout, or a non-zero
guest exit code (stderr in the exception). Sync `/v1/execute`
does not honor `Idempotency-Key`; for retry-safe queueing use
`POST /v1/execute/async` + poll `GET /v1/executions/{id}` (see
`docs/openapi-v1.yaml`).

Status: example integration. The payload builder and error
handling are unit-checked locally by
`scripts/validate-integrations.py` (the file imports without
Airflow installed); not run against a live Airflow scheduler in
this repo's CI.
