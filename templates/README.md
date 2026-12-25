# Web framework templates

Starter templates that expose a `POST /run` endpoint backed by a
CortexEnv server's `POST /v1/execute` (Phase 27, TODO 412).

**Examples only.** Each template is syntax-checked by
`scripts/validate-templates.py`; none has been run against a live
Flask/FastAPI/Express deployment with a real CortexEnv server in this
environment. Add your own authentication, rate limiting, request-size
limits, and language allowlisting before exposing any of them — as
written, anyone who can reach `/run` can execute code in your sandbox
quota.

| Template | File | Run |
| --- | --- | --- |
| Flask | `flask/app.py` | `pip install flask && flask --app app run` |
| FastAPI | `fastapi/app.py` | `pip install fastapi uvicorn && uvicorn app:app` |
| Express | `express/server.js` | `npm install && node server.js` |

All three read the same environment:

- `CORTEXENV_URL` — CortexEnv API base URL (default
  `http://127.0.0.1:8080`)
- `CORTEXENV_API_KEY` — CortexEnv API key, sent as a Bearer token when
  set. Never hardcode it in the template.

Request/response shape:

```bash
curl -X POST localhost:5000/run \
  -H 'Content-Type: application/json' \
  -d '{"language": "python", "code": "print(1 + 1)"}'
# → the CortexEnv ExecutionResult JSON (stdout, stderr, exit_code, …)
```

For a typed client instead of raw HTTP, use the Python/TypeScript SDKs
in `sdks/`.
