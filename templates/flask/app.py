"""Flask template: run untrusted code through a CortexEnv server.

Example only (Phase 27, TODO 412) — syntax-checked in CI-less local
validation, not run against a live Flask deployment. Copy it as a
starting point and add your own auth, rate limiting, and validation
before exposing it.

Environment:
    CORTEXENV_URL      Base URL of the CortexEnv API
                       (default http://127.0.0.1:8080)
    CORTEXENV_API_KEY  API key for the CortexEnv server (if configured)

Run:
    pip install flask
    flask --app app run
"""

import json
import os
import urllib.error
import urllib.request

from flask import Flask, jsonify, request

app = Flask(__name__)

CORTEXENV_URL = os.environ.get("CORTEXENV_URL", "http://127.0.0.1:8080")
CORTEXENV_API_KEY = os.environ.get("CORTEXENV_API_KEY", "")


def execute(language: str, code: str) -> tuple[int, dict]:
    """Call POST /v1/execute on the CortexEnv server (stdlib only)."""
    payload = json.dumps({"language": language, "code": code}).encode()
    req = urllib.request.Request(
        f"{CORTEXENV_URL}/v1/execute",
        data=payload,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    if CORTEXENV_API_KEY:
        req.add_header("Authorization", f"Bearer {CORTEXENV_API_KEY}")
    try:
        with urllib.request.urlopen(req, timeout=60) as response:
            return response.status, json.loads(response.read())
    except urllib.error.HTTPError as error:
        return error.code, {"error": error.read().decode(errors="replace")}
    except urllib.error.URLError as error:
        return 502, {"error": f"CortexEnv unreachable: {error.reason}"}


@app.post("/run")
def run_code():
    body = request.get_json(silent=True) or {}
    language = body.get("language", "python")
    code = body.get("code", "")
    if not code:
        return jsonify({"error": "code is required"}), 400
    status, result = execute(language, code)
    return jsonify(result), status


@app.get("/health")
def health():
    return jsonify({"status": "ok"})


if __name__ == "__main__":
    app.run(host="127.0.0.1", port=5000)
