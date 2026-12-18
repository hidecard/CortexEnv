# Integrations

Example integrations that call the CortexEnv HTTP API
(`POST /v1/execute`, `X-API-Key` auth; wire contract in
`docs/openapi-v1.yaml`):

| Integration | Path | Shape |
| --- | --- | --- |
| Jupyter kernel | `integrations/jupyter/` | ipykernel `CortexEnvKernel`, stateful cells (Phase 14/15, tested) |
| n8n | `integrations/n8n/` | Importable workflow JSON (Phase 26 example) |
| Apache Airflow | `integrations/airflow/` | DAG + stdlib task callable (Phase 26 example) |
| Temporal | `integrations/temporal/` | Workflow + activity, stdlib HTTP (Phase 26 example) |

The Phase 26 examples are validated locally by
`scripts/validate-integrations.py` (workflow JSON shape, payload
builders, error handling, endpoint/auth drift guard against the
OpenAPI doc). They have not been run against live n8n, Airflow,
or Temporal deployments in this repo's CI — treat them as
starting points, and see each folder's README for setup and
idempotency notes.
