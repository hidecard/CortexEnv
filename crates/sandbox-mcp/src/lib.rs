//! MCP (Model Context Protocol) stdio server for CortexEnv.
//!
//! The binary reads newline-delimited JSON-RPC 2.0 requests on stdin and
//! writes one JSON-RPC response per line on stdout. It is a thin client of
//! the HTTP v1 API: every tool forwards to the server at `CORTEXENV_BASE_URL`
//! (default `http://127.0.0.1:8080`) with the credentials from
//! `CORTEXENV_API_KEY` (preferred) or `CORTEXENV_JWT`. Authentication,
//! roles, quotas, and tenant isolation are enforced by the API server
//! itself — this process never bypasses them and never executes code
//! directly.
//!
//! Nothing except JSON-RPC responses is written to stdout; diagnostics go
//! to stderr. The protocol version is echoed from the client's
//! `initialize` request when present (the JSON-RPC surface used here is
//! the same across recent MCP versions).
//!
//! Wire facts (source of truth: `docs/openapi-v1.yaml`,
//! `crates/sandbox-api/src/lib.rs`, `web/src/api/client.ts`):
//! - `POST /v1/execute` returns the bare `ExecutionResult`
//!   (`{id, exit_code, stdout, stderr, timed_out, duration_ms,
//!   completed_at, artifacts}`), not the `ExecutionResultV1` envelope.
//! - `POST /v1/execute/async` returns 202 with the bare job UUID as JSON.
//! - `Idempotency-Key` is honored only on `/v1/execute/async`.
//! - Error responses are plain-text bodies with an HTTP status; the
//!   `ErrorEnvelope` object only appears inside `ExecutionResultV1.error`.
//! - `GET /v1/stream` sends `JobStatus` JSON every 100 ms; WebSocket
//!   upgrades cannot carry auth headers from a browser, so this server
//!   exposes polling (`get_execution`) instead of a stream tool.

use serde_json::{json, Map, Value};
use std::time::Duration;

/// Default HTTP timeout for short API calls.
const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// Extra slack on top of a sync execution's own `timeout_ms`.
const EXECUTE_HTTP_SLACK: Duration = Duration::from_secs(30);

/// Resource-limit defaults (mirror `web/src/api/types.ts` DEFAULT_LIMITS).
pub const DEFAULT_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_CPU_QUOTA_MILLIS: u64 = 1_000;
pub const DEFAULT_MEMORY_BYTES: u64 = 256 * 1024 * 1024;
pub const DEFAULT_PROCESS_COUNT: u64 = 32;
pub const DEFAULT_FILE_DESCRIPTORS: u64 = 64;
pub const DEFAULT_OUTPUT_BYTES: u64 = 1024 * 1024;

/// An API failure, mapped from an HTTP status + plain-text body.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    pub retryable: bool,
}

impl ApiError {
    fn from_status(status: u16, body: String) -> Self {
        let (code, retryable) = match status {
            400 => ("invalid_request", false),
            401 => ("unauthorized", false),
            403 => ("forbidden", false),
            404 => ("not_found", false),
            408 => ("timed_out", true),
            409 => ("conflict", false),
            429 => ("rate_limited", true),
            503 => ("capacity_unavailable", true),
            _ => ("internal", false),
        };
        let message = if body.trim().is_empty() {
            format!("API request failed with HTTP {status}")
        } else {
            body.trim().to_string()
        };
        Self {
            status,
            code,
            message,
            retryable,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (HTTP {}): {}", self.code, self.status, self.message)
    }
}

impl std::error::Error for ApiError {}

/// Minimal base64 (standard alphabet) — avoids a new dependency for the
/// one place artifacts travel as JSON text.
pub fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Decode standard (or URL-safe) base64, tolerating missing padding.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    fn value(byte: u8) -> Result<u8, String> {
        match byte {
            b'A'..=b'Z' => Ok(byte - b'A'),
            b'a'..=b'z' => Ok(byte - b'a' + 26),
            b'0'..=b'9' => Ok(byte - b'0' + 52),
            b'+' | b'-' => Ok(62),
            b'/' | b'_' => Ok(63),
            _ => Err(format!("invalid base64 character: {}", byte as char)),
        }
    }
    let cleaned: Vec<u8> = input.bytes().filter(|b| *b != b'=').collect();
    let mut out = Vec::with_capacity(cleaned.len() * 3 / 4);
    for chunk in cleaned.chunks(4) {
        let mut n: u32 = 0;
        for (i, byte) in chunk.iter().enumerate() {
            n |= (value(*byte)? as u32) << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

/// Thin HTTP client for the CortexEnv v1 API.
#[derive(Debug, Clone)]
pub struct ApiClient {
    base_url: String,
    api_key: Option<String>,
    jwt: Option<String>,
    client: reqwest::Client,
}

impl ApiClient {
    /// Build from the environment: `CORTEXENV_BASE_URL` (default
    /// `http://127.0.0.1:8080`), `CORTEXENV_API_KEY`, `CORTEXENV_JWT`.
    pub fn from_env() -> Self {
        let base_url =
            std::env::var("CORTEXENV_BASE_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into());
        let api_key = std::env::var("CORTEXENV_API_KEY").ok();
        let jwt = std::env::var("CORTEXENV_JWT").ok();
        Self::new(base_url, api_key, jwt)
    }

    pub fn new(base_url: String, api_key: Option<String>, jwt: Option<String>) -> Self {
        let base_url = base_url.trim_end_matches('/').to_string();
        let client = reqwest::Client::builder()
            .timeout(DEFAULT_HTTP_TIMEOUT)
            .build()
            .expect("reqwest client must build");
        Self {
            base_url,
            api_key,
            jwt,
            client,
        }
    }

    fn auth_header(&self) -> Option<(String, String)> {
        if let Some(key) = &self.api_key {
            if !key.is_empty() {
                return Some(("X-Api-Key".into(), key.clone()));
            }
        }
        if let Some(jwt) = &self.jwt {
            if !jwt.is_empty() {
                return Some(("Authorization".into(), format!("Bearer {jwt}")));
            }
        }
        None
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        extra_headers: &[(String, String)],
        timeout: Duration,
    ) -> Result<reqwest::Response, ApiError> {
        let mut req = self
            .client
            .request(method, format!("{}{}", self.base_url, path))
            .timeout(timeout);
        if let Some((name, value)) = self.auth_header() {
            req = req.header(name, value);
        }
        for (name, value) in extra_headers {
            req = req.header(name.as_str(), value.as_str());
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        req.send().await.map_err(|error| ApiError {
            status: 0,
            code: if error.is_timeout() {
                "timed_out"
            } else {
                "internal"
            },
            message: format!("could not reach the CortexEnv API: {error}"),
            retryable: error.is_timeout(),
        })
    }

    async fn request_json(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        extra_headers: &[(String, String)],
        timeout: Duration,
    ) -> Result<Value, ApiError> {
        let response = self
            .request(method, path, body, extra_headers, timeout)
            .await?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(ApiError::from_status(status, text));
        }
        let bytes = response.bytes().await.map_err(|error| ApiError {
            status,
            code: "internal",
            message: format!("could not read the API response: {error}"),
            retryable: false,
        })?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|error| ApiError {
            status,
            code: "internal",
            message: format!("API returned unparseable JSON: {error}"),
            retryable: false,
        })
    }

    async fn request_no_content(
        &self,
        method: reqwest::Method,
        path: &str,
        timeout: Duration,
    ) -> Result<(), ApiError> {
        let response = self.request(method, path, None, &[], timeout).await?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(ApiError::from_status(status, text));
        }
        Ok(())
    }

    /// Build the v1 execution-request body. `runtime_version`,
    /// `entrypoint`, and `workspace` are null (reserved); `network` is
    /// `deny`. Artifact requests are accepted by the server (at most 16,
    /// relative paths, `type/subtype` media types — see
    /// `sandbox-common` validation); they are collected only when the
    /// server has a durable store, otherwise the manifest stays empty.
    pub fn build_execution_request(
        code: &str,
        runtime: &str,
        mode: &str,
        limits: &Map<String, Value>,
        artifacts: &[Value],
    ) -> Result<Value, String> {
        Self::build_execution_request_with_profile(
            code, runtime, mode, limits, artifacts, "standard",
        )
    }

    /// Like [`Self::build_execution_request`] with an execution
    /// profile preset (Phase 29): `standard`, `ml_cpu`, or `ml_gpu`.
    pub fn build_execution_request_with_profile(
        code: &str,
        runtime: &str,
        mode: &str,
        limits: &Map<String, Value>,
        artifacts: &[Value],
        profile: &str,
    ) -> Result<Value, String> {
        if !matches!(profile, "standard" | "ml_cpu" | "ml_gpu") {
            return Err(format!("unsupported profile: {profile}"));
        }
        if artifacts.len() > 16 {
            return Err("at most 16 artifacts may be requested".into());
        }
        for artifact in artifacts {
            let path = artifact.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let media_type = artifact
                .get("media_type")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if path.is_empty() || path.len() > 256 {
                return Err("artifact path must be non-empty and <= 256 characters".into());
            }
            if path.contains('\0')
                || path.contains('\\')
                || std::path::Path::new(path).is_absolute()
            {
                return Err("artifact path must be relative without NUL or backslash".into());
            }
            if path
                .split('/')
                .any(|c| c == "." || c == ".." || c.is_empty())
            {
                return Err("artifact path must not contain `.`, `..`, or empty components".into());
            }
            if media_type.is_empty() || media_type.len() > 128 || !media_type.contains('/') {
                return Err("artifact media_type must look like `type/subtype`".into());
            }
        }
        let get = |key: &str, default: u64| -> u64 {
            limits.get(key).and_then(|v| v.as_u64()).unwrap_or(default)
        };
        Ok(json!({
            "schema_version": "v1",
            "id": uuid::Uuid::new_v4().to_string(),
            "runtime": runtime,
            "runtime_version": null,
            "mode": mode,
            "entrypoint": null,
            "workspace": null,
            "code": code,
            "resources": {
                "timeout_ms": get("timeout_ms", DEFAULT_TIMEOUT_MS),
                "cpu_quota_millis": get("cpu_quota_millis", DEFAULT_CPU_QUOTA_MILLIS),
                "memory_bytes": get("memory_bytes", DEFAULT_MEMORY_BYTES),
                "process_count": get("process_count", DEFAULT_PROCESS_COUNT),
                "file_descriptors": get("file_descriptors", DEFAULT_FILE_DESCRIPTORS),
                "output_bytes": get("output_bytes", DEFAULT_OUTPUT_BYTES),
            },
            "network": "deny",
            "artifacts": artifacts,
            "target": "local",
            "profile": profile,
        }))
    }

    /// POST /v1/execute — returns the bare ExecutionResult.
    pub async fn execute(&self, request: Value) -> Result<Value, ApiError> {
        let timeout_ms = request
            .get("resources")
            .and_then(|r| r.get("timeout_ms"))
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_TIMEOUT_MS);
        let timeout = Duration::from_millis(timeout_ms).saturating_add(EXECUTE_HTTP_SLACK);
        self.request_json(
            reqwest::Method::POST,
            "/v1/execute",
            Some(request),
            &[],
            timeout,
        )
        .await
    }

    /// POST /v1/execute/async — returns the bare job UUID string.
    pub async fn execute_async(
        &self,
        request: Value,
        idempotency_key: Option<&str>,
    ) -> Result<String, ApiError> {
        let mut headers = Vec::new();
        if let Some(key) = idempotency_key {
            if !key.trim().is_empty() {
                headers.push(("Idempotency-Key".to_string(), key.to_string()));
            }
        }
        let value = self
            .request_json(
                reqwest::Method::POST,
                "/v1/execute/async",
                Some(request),
                &headers,
                DEFAULT_HTTP_TIMEOUT,
            )
            .await?;
        value.as_str().map(str::to_string).ok_or_else(|| ApiError {
            status: 200,
            code: "internal",
            message: "async endpoint returned a non-UUID response".into(),
            retryable: false,
        })
    }

    pub async fn get_execution(&self, id: &str) -> Result<Value, ApiError> {
        self.request_json(
            reqwest::Method::GET,
            &format!("/v1/executions/{id}"),
            None,
            &[],
            DEFAULT_HTTP_TIMEOUT,
        )
        .await
    }

    pub async fn list_executions(
        &self,
        limit: u64,
        cursor: Option<&str>,
    ) -> Result<Value, ApiError> {
        let mut path = format!("/v1/executions?limit={limit}");
        if let Some(cursor) = cursor {
            path.push_str(&format!("&cursor={cursor}"));
        }
        self.request_json(reqwest::Method::GET, &path, None, &[], DEFAULT_HTTP_TIMEOUT)
            .await
    }

    pub async fn cancel_execution(&self, id: &str) -> Result<Value, ApiError> {
        self.request_json(
            reqwest::Method::POST,
            &format!("/v1/executions/{id}/cancel"),
            Some(json!({})),
            &[],
            DEFAULT_HTTP_TIMEOUT,
        )
        .await
    }

    pub async fn delete_execution(&self, id: &str) -> Result<(), ApiError> {
        self.request_no_content(
            reqwest::Method::DELETE,
            &format!("/v1/executions/{id}"),
            DEFAULT_HTTP_TIMEOUT,
        )
        .await
    }

    pub async fn upload_artifact(
        &self,
        job_id: &str,
        name: &str,
        media_type: &str,
        bytes: Vec<u8>,
    ) -> Result<Value, ApiError> {
        let response = {
            let mut req = self
                .client
                .request(
                    reqwest::Method::POST,
                    format!("{}/v1/executions/{job_id}/artifacts", self.base_url),
                )
                .timeout(DEFAULT_HTTP_TIMEOUT)
                .header("X-Artifact-Name", name)
                .header("Content-Type", media_type)
                .body(bytes);
            if let Some((header, value)) = self.auth_header() {
                req = req.header(header, value);
            }
            req.send().await.map_err(|error| ApiError {
                status: 0,
                code: "internal",
                message: format!("could not reach the CortexEnv API: {error}"),
                retryable: error.is_timeout(),
            })?
        };
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(ApiError::from_status(status, text));
        }
        let raw = response.bytes().await.map_err(|error| ApiError {
            status,
            code: "internal",
            message: format!("could not read the API response: {error}"),
            retryable: false,
        })?;
        serde_json::from_slice(&raw).map_err(|error| ApiError {
            status,
            code: "internal",
            message: format!("API returned unparseable JSON: {error}"),
            retryable: false,
        })
    }

    pub async fn download_artifact(&self, sha256: &str) -> Result<(Vec<u8>, String), ApiError> {
        let response = self
            .request(
                reqwest::Method::GET,
                &format!("/v1/artifacts/{sha256}"),
                None,
                &[],
                DEFAULT_HTTP_TIMEOUT,
            )
            .await?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(ApiError::from_status(status, text));
        }
        let media_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = response.bytes().await.map_err(|error| ApiError {
            status,
            code: "internal",
            message: format!("could not read the artifact bytes: {error}"),
            retryable: false,
        })?;
        Ok((bytes.to_vec(), media_type))
    }

    pub async fn list_audit(&self, limit: u64, cursor: Option<u64>) -> Result<Value, ApiError> {
        let mut path = format!("/v1/audit?limit={limit}");
        if let Some(cursor) = cursor {
            path.push_str(&format!("&cursor={cursor}"));
        }
        self.request_json(reqwest::Method::GET, &path, None, &[], DEFAULT_HTTP_TIMEOUT)
            .await
    }

    pub async fn health(&self) -> Result<bool, ApiError> {
        let response = self
            .request(
                reqwest::Method::GET,
                "/health",
                None,
                &[],
                DEFAULT_HTTP_TIMEOUT,
            )
            .await?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(ApiError::from_status(status, text));
        }
        let text = response.text().await.map_err(|error| ApiError {
            status,
            code: "internal",
            message: format!("could not read the health response: {error}"),
            retryable: false,
        })?;
        Ok(text.trim() == "ok")
    }

    pub async fn create_approval(&self, body: Value) -> Result<Value, ApiError> {
        self.request_json(
            reqwest::Method::POST,
            "/v1/approvals",
            Some(body),
            &[],
            DEFAULT_HTTP_TIMEOUT,
        )
        .await
    }

    pub async fn approve_approval(&self, id: &str) -> Result<Value, ApiError> {
        self.request_json(
            reqwest::Method::POST,
            &format!("/v1/approvals/{id}/approve"),
            Some(json!({})),
            &[],
            DEFAULT_HTTP_TIMEOUT,
        )
        .await
    }

    pub async fn deny_approval(&self, id: &str) -> Result<Value, ApiError> {
        self.request_json(
            reqwest::Method::POST,
            &format!("/v1/approvals/{id}/deny"),
            Some(json!({})),
            &[],
            DEFAULT_HTTP_TIMEOUT,
        )
        .await
    }
}

/// One MCP tool definition.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ToolDefinition {
    pub name: &'static str,
    pub description: &'static str,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// All tools this server exposes, in `tools/list` order.
pub fn tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "cortexenv_health",
            description: "Check that the CortexEnv API is alive (GET /health). No arguments.",
            input_schema: schema(json!({}), &[]),
        },
        ToolDefinition {
            name: "cortexenv_execute",
            description: "Execute code synchronously and return the execution result (stdout, stderr, exit code, timed_out). Code runs inside the CortexEnv sandbox; network is denied.",
            input_schema: schema(
                json!({
                    "code": {"type": "string", "description": "Source code (Python/JavaScript/Shell) or hex-encoded WASM module bytes"},
                    "runtime": {"type": "string", "enum": ["python", "javascript", "wasm", "shell", "typescript", "r", "julia", "c", "cpp", "go", "rust"], "default": "python"},
                    "mode": {"type": "string", "enum": ["analyze", "script"], "default": "analyze"},
                    "profile": {"type": "string", "enum": ["standard", "ml_cpu", "ml_gpu"], "default": "standard", "description": "Execution profile preset; ml_gpu requires a GPU device on the host and fails closed without one"},
                    "timeout_ms": {"type": "integer", "minimum": 1, "maximum": 300000, "default": 60000},
                    "cpu_quota_millis": {"type": "integer", "minimum": 100, "maximum": 64000, "default": 1000},
                    "memory_bytes": {"type": "integer", "minimum": 65536, "maximum": 8589934592i64, "default": 268435456},
                    "process_count": {"type": "integer", "minimum": 1, "maximum": 4096, "default": 32},
                    "file_descriptors": {"type": "integer", "minimum": 1, "maximum": 4096, "default": 64},
                    "output_bytes": {"type": "integer", "minimum": 1, "maximum": 16777216, "default": 1048576},
                    "artifacts": {"type": "array", "maxItems": 16, "items": {"type": "object", "properties": {"path": {"type": "string"}, "media_type": {"type": "string"}}, "required": ["path", "media_type"]}, "description": "Workspace files to collect (relative paths, at most 16); collected only when the server has a durable store"}
                }),
                &["code"],
            ),
        },
        ToolDefinition {
            name: "cortexenv_execute_async",
            description: "Queue code for asynchronous execution and return the job id. Poll cortexenv_get_execution until the job is terminal. Accepts an optional idempotency_key: repeating the same key with the same request returns the same job id; the same key with a different request is a conflict.",
            input_schema: schema(
                json!({
                    "code": {"type": "string"},
                    "runtime": {"type": "string", "enum": ["python", "javascript", "wasm", "shell", "typescript", "r", "julia", "c", "cpp", "go", "rust"], "default": "python"},
                    "mode": {"type": "string", "enum": ["analyze", "script"], "default": "analyze"},
                    "profile": {"type": "string", "enum": ["standard", "ml_cpu", "ml_gpu"], "default": "standard", "description": "Execution profile preset; ml_gpu requires a GPU device on the host and fails closed without one"},
                    "timeout_ms": {"type": "integer", "minimum": 1, "maximum": 300000, "default": 60000},
                    "cpu_quota_millis": {"type": "integer", "minimum": 100, "maximum": 64000, "default": 1000},
                    "memory_bytes": {"type": "integer", "minimum": 65536, "maximum": 8589934592i64, "default": 268435456},
                    "process_count": {"type": "integer", "minimum": 1, "maximum": 4096, "default": 32},
                    "file_descriptors": {"type": "integer", "minimum": 1, "maximum": 4096, "default": 64},
                    "output_bytes": {"type": "integer", "minimum": 1, "maximum": 16777216, "default": 1048576},
                    "artifacts": {"type": "array", "maxItems": 16, "items": {"type": "object", "properties": {"path": {"type": "string"}, "media_type": {"type": "string"}}, "required": ["path", "media_type"]}, "description": "Workspace files to collect (relative paths, at most 16); collected only when the server has a durable store"},
                    "idempotency_key": {"type": "string", "description": "Client-supplied idempotency key"}
                }),
                &["code"],
            ),
        },
        ToolDefinition {
            name: "cortexenv_get_execution",
            description: "Read the current status of one async job ({status: running} or {status: completed, result} or {status: failed, error}).",
            input_schema: schema(json!({"id": {"type": "string", "description": "Job UUID"}}), &["id"]),
        },
        ToolDefinition {
            name: "cortexenv_list_executions",
            description: "List executions newest-first, cursor-paginated. Operators list every job; other principals list only their own.",
            input_schema: schema(
                json!({
                    "limit": {"type": "integer", "minimum": 1, "default": 20},
                    "cursor": {"type": "string", "description": "Opaque pagination cursor from a previous response"}
                }),
                &[],
            ),
        },
        ToolDefinition {
            name: "cortexenv_cancel_execution",
            description: "Cancel a queued or running job. Returns the updated job record.",
            input_schema: schema(json!({"id": {"type": "string", "description": "Job UUID"}}), &["id"]),
        },
        ToolDefinition {
            name: "cortexenv_delete_execution",
            description: "Delete a terminal job (204). Deleting another principal's job requires the Administrator role, and may require a delete_job approval when the server is configured for it.",
            input_schema: schema(json!({"id": {"type": "string", "description": "Job UUID"}}), &["id"]),
        },
        ToolDefinition {
            name: "cortexenv_upload_artifact",
            description: "Upload raw bytes as an artifact of a job. Requires the Developer role. Data is base64-encoded in the arguments.",
            input_schema: schema(
                json!({
                    "job_id": {"type": "string"},
                    "name": {"type": "string", "description": "Artifact file name"},
                    "media_type": {"type": "string", "description": "e.g. text/csv"},
                    "data_base64": {"type": "string", "description": "Artifact bytes, base64-encoded"}
                }),
                &["job_id", "name", "media_type", "data_base64"],
            ),
        },
        ToolDefinition {
            name: "cortexenv_download_artifact",
            description: "Download an artifact by its SHA-256. Returns media type, size, and base64-encoded bytes.",
            input_schema: schema(json!({"sha256": {"type": "string", "description": "Hex SHA-256 of the artifact"}}), &["sha256"]),
        },
        ToolDefinition {
            name: "cortexenv_list_audit",
            description: "List audit events (Administrator role only), newest-first, cursor-paginated.",
            input_schema: schema(
                json!({
                    "limit": {"type": "integer", "minimum": 1, "default": 20},
                    "cursor": {"type": "integer", "description": "Audit sequence cursor from a previous response"}
                }),
                &[],
            ),
        },
        ToolDefinition {
            name: "cortexenv_create_approval",
            description: "Request approval for a destructive action (delete_job, delete_artifact, export_data, overwrite_workspace_file, run_outside_sandbox, finalize_result). Approvals expire (default 15 minutes) and are single-use.",
            input_schema: schema(
                json!({
                    "action": {"type": "string", "enum": ["delete_job", "delete_artifact", "export_data", "overwrite_workspace_file", "run_outside_sandbox", "finalize_result"]},
                    "target": {"type": "string", "description": "What the action applies to (job id, path, …)"},
                    "reason": {"type": "string"},
                    "job_id": {"type": "string", "description": "Related job UUID, if any"},
                    "expires_in_secs": {"type": "integer", "minimum": 1}
                }),
                &["action", "target", "reason"],
            ),
        },
        ToolDefinition {
            name: "cortexenv_approve_approval",
            description: "Approve a pending approval request.",
            input_schema: schema(json!({"id": {"type": "string", "description": "Approval UUID"}}), &["id"]),
        },
        ToolDefinition {
            name: "cortexenv_deny_approval",
            description: "Deny a pending approval request.",
            input_schema: schema(json!({"id": {"type": "string", "description": "Approval UUID"}}), &["id"]),
        },
    ]
}

fn tool_text(text: String, is_error: bool) -> Value {
    json!({
        "content": [{"type": "text", "text": text}],
        "isError": is_error,
    })
}

fn tool_json(value: Value) -> Value {
    tool_text(
        serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
        false,
    )
}

fn tool_api_error(error: &ApiError) -> Value {
    tool_text(format!("CortexEnv API error: {error}"), true)
}

fn arg_string<'a>(args: &'a Map<String, Value>, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing or invalid required string argument: {name}"))
}

fn arg_u64(args: &Map<String, Value>, name: &str, default: u64) -> Result<u64, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_u64()
            .ok_or_else(|| format!("argument {name} must be a non-negative integer")),
    }
}

fn limits_map(args: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut limits = Map::new();
    for (key, default) in [
        ("timeout_ms", DEFAULT_TIMEOUT_MS),
        ("cpu_quota_millis", DEFAULT_CPU_QUOTA_MILLIS),
        ("memory_bytes", DEFAULT_MEMORY_BYTES),
        ("process_count", DEFAULT_PROCESS_COUNT),
        ("file_descriptors", DEFAULT_FILE_DESCRIPTORS),
        ("output_bytes", DEFAULT_OUTPUT_BYTES),
    ] {
        limits.insert(key.to_string(), json!(arg_u64(args, key, default)?));
    }
    Ok(limits)
}

fn runtime_arg(args: &Map<String, Value>) -> Result<&str, String> {
    match args.get("runtime") {
        None | Some(Value::Null) => Ok("python"),
        Some(value) => {
            let runtime = value
                .as_str()
                .ok_or_else(|| "argument runtime must be a string".to_string())?;
            match runtime {
                "python" | "javascript" | "wasm" | "shell" | "typescript" | "r" | "julia" | "c"
                | "cpp" | "go" | "rust" => Ok(runtime),
                _ => Err(format!("unsupported runtime: {runtime}")),
            }
        }
    }
}

fn profile_arg(args: &Map<String, Value>) -> Result<&str, String> {
    match args.get("profile") {
        None | Some(Value::Null) => Ok("standard"),
        Some(value) => {
            let profile = value
                .as_str()
                .ok_or_else(|| "argument profile must be a string".to_string())?;
            match profile {
                "standard" | "ml_cpu" | "ml_gpu" => Ok(profile),
                _ => Err(format!("unsupported profile: {profile}")),
            }
        }
    }
}

fn mode_arg(args: &Map<String, Value>) -> Result<&str, String> {
    match args.get("mode") {
        None | Some(Value::Null) => Ok("analyze"),
        Some(value) => {
            let mode = value
                .as_str()
                .ok_or_else(|| "argument mode must be a string".to_string())?;
            match mode {
                "analyze" | "script" => Ok(mode),
                _ => Err(format!("unsupported mode: {mode}")),
            }
        }
    }
}

/// The MCP server: dispatches JSON-RPC requests to the HTTP API.
pub struct McpServer {
    client: ApiClient,
}

impl McpServer {
    pub fn new(client: ApiClient) -> Self {
        Self { client }
    }

    /// Handle one raw input line. Returns `None` for notifications
    /// (no reply) and `Some(serialized JSON-RPC response)` otherwise.
    /// Invalid JSON gets a -32700 parse error with a null id.
    pub async fn handle_line(&self, line: &str) -> Option<String> {
        let value: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => {
                return Some(
                    json!({"jsonrpc": "2.0", "id": null,
                        "error": {"code": -32700, "message": "Parse error"}})
                    .to_string(),
                );
            }
        };
        self.handle_value(&value).await
    }

    async fn handle_value(&self, value: &Value) -> Option<String> {
        let id = value.get("id").cloned();
        let method = value.get("method").and_then(|m| m.as_str());
        // A message with no method is not a request we can answer.
        let Some(method) = method else {
            return None;
        };
        // Notifications (no id) never get a reply.
        if id.is_none() {
            return None;
        }
        let id = id.unwrap();
        let result = self.dispatch(method, value.get("params")).await;
        let response = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": code, "message": message}}),
        };
        Some(response.to_string())
    }

    /// Dispatch a method. `Ok` is a result value; `Err` is a
    /// JSON-RPC (code, message) error. Tool-level API failures are
    /// returned as `Ok` with `isError: true` content, per MCP.
    async fn dispatch(&self, method: &str, params: Option<&Value>) -> Result<Value, (i64, String)> {
        match method {
            "initialize" => {
                let protocol_version = params
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("2025-03-26")
                    .to_string();
                Ok(json!({
                    "protocolVersion": protocol_version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "cortexenv-mcp", "version": "0.1.0"},
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({
                "tools": tool_definitions(),
            })),
            "tools/call" => {
                let params = params
                    .and_then(|p| p.as_object())
                    .ok_or((-32602, "tools/call requires an object params".to_string()))?;
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or((-32602, "tools/call requires a string name".to_string()))?;
                let args = params
                    .get("arguments")
                    .and_then(|v| v.as_object())
                    .cloned()
                    .unwrap_or_default();
                self.call_tool(name, args).await
            }
            _ => Err((-32601, format!("Method not found: {method}"))),
        }
    }

    /// Run one tool. Argument errors are JSON-RPC -32602; API failures
    /// are `isError: true` tool results.
    pub async fn call_tool(
        &self,
        name: &str,
        args: Map<String, Value>,
    ) -> Result<Value, (i64, String)> {
        let invalid = |message: String| (-32602, message);
        let run = async {
            match name {
                "cortexenv_health" => match self.client.health().await {
                    Ok(ok) => Ok(tool_json(json!({"ok": ok}))),
                    Err(error) => Ok(tool_api_error(&error)),
                },
                "cortexenv_execute" | "cortexenv_execute_async" => {
                    let code = arg_string(&args, "code").map_err(invalid)?;
                    let runtime = runtime_arg(&args).map_err(invalid)?;
                    let mode = mode_arg(&args).map_err(invalid)?;
                    let profile = profile_arg(&args).map_err(invalid)?;
                    let limits = limits_map(&args).map_err(invalid)?;
                    let artifacts: Vec<Value> = args
                        .get("artifacts")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let request = ApiClient::build_execution_request_with_profile(
                        code, runtime, mode, &limits, &artifacts, profile,
                    )
                    .map_err(invalid)?;
                    if name == "cortexenv_execute_async" {
                        let key = args.get("idempotency_key").and_then(|v| v.as_str());
                        match self.client.execute_async(request, key).await {
                            Ok(job_id) => Ok(tool_json(json!({"job_id": job_id}))),
                            Err(error) => Ok(tool_api_error(&error)),
                        }
                    } else {
                        match self.client.execute(request).await {
                            Ok(result) => Ok(tool_json(result)),
                            Err(error) => Ok(tool_api_error(&error)),
                        }
                    }
                }
                "cortexenv_get_execution" => {
                    let id = arg_string(&args, "id").map_err(invalid)?;
                    match self.client.get_execution(id).await {
                        Ok(result) => Ok(tool_json(result)),
                        Err(error) => Ok(tool_api_error(&error)),
                    }
                }
                "cortexenv_list_executions" => {
                    let limit = arg_u64(&args, "limit", 20).map_err(invalid)?;
                    let cursor = args.get("cursor").and_then(|v| v.as_str());
                    match self.client.list_executions(limit, cursor).await {
                        Ok(result) => Ok(tool_json(result)),
                        Err(error) => Ok(tool_api_error(&error)),
                    }
                }
                "cortexenv_cancel_execution" => {
                    let id = arg_string(&args, "id").map_err(invalid)?;
                    match self.client.cancel_execution(id).await {
                        Ok(result) => Ok(tool_json(result)),
                        Err(error) => Ok(tool_api_error(&error)),
                    }
                }
                "cortexenv_delete_execution" => {
                    let id = arg_string(&args, "id").map_err(invalid)?;
                    match self.client.delete_execution(id).await {
                        Ok(()) => Ok(tool_json(json!({"deleted": true, "id": id}))),
                        Err(error) => Ok(tool_api_error(&error)),
                    }
                }
                "cortexenv_upload_artifact" => {
                    let job_id = arg_string(&args, "job_id").map_err(invalid)?;
                    let name_arg = arg_string(&args, "name").map_err(invalid)?;
                    let media_type = arg_string(&args, "media_type").map_err(invalid)?;
                    let data_b64 = arg_string(&args, "data_base64").map_err(invalid)?;
                    let bytes = base64_decode(data_b64).map_err(invalid)?;
                    match self
                        .client
                        .upload_artifact(job_id, name_arg, media_type, bytes)
                        .await
                    {
                        Ok(result) => Ok(tool_json(result)),
                        Err(error) => Ok(tool_api_error(&error)),
                    }
                }
                "cortexenv_download_artifact" => {
                    let sha256 = arg_string(&args, "sha256").map_err(invalid)?;
                    match self.client.download_artifact(sha256).await {
                        Ok((bytes, media_type)) => Ok(tool_json(json!({
                            "sha256": sha256,
                            "media_type": media_type,
                            "size_bytes": bytes.len(),
                            "data_base64": base64_encode(&bytes),
                        }))),
                        Err(error) => Ok(tool_api_error(&error)),
                    }
                }
                "cortexenv_list_audit" => {
                    let limit = arg_u64(&args, "limit", 20).map_err(invalid)?;
                    let cursor = args.get("cursor").and_then(|v| v.as_u64());
                    match self.client.list_audit(limit, cursor).await {
                        Ok(result) => Ok(tool_json(result)),
                        Err(error) => Ok(tool_api_error(&error)),
                    }
                }
                "cortexenv_create_approval" => {
                    let action = arg_string(&args, "action").map_err(invalid)?;
                    let target = arg_string(&args, "target").map_err(invalid)?;
                    let reason = arg_string(&args, "reason").map_err(invalid)?;
                    let body = json!({
                        "action": action,
                        "target": target,
                        "reason": reason,
                        "job_id": args.get("job_id").cloned().unwrap_or(Value::Null),
                        "expires_in_secs": args.get("expires_in_secs").cloned().unwrap_or(Value::Null),
                    });
                    match self.client.create_approval(body).await {
                        Ok(result) => Ok(tool_json(result)),
                        Err(error) => Ok(tool_api_error(&error)),
                    }
                }
                "cortexenv_approve_approval" => {
                    let id = arg_string(&args, "id").map_err(invalid)?;
                    match self.client.approve_approval(id).await {
                        Ok(result) => Ok(tool_json(result)),
                        Err(error) => Ok(tool_api_error(&error)),
                    }
                }
                "cortexenv_deny_approval" => {
                    let id = arg_string(&args, "id").map_err(invalid)?;
                    match self.client.deny_approval(id).await {
                        Ok(result) => Ok(tool_json(result)),
                        Err(error) => Ok(tool_api_error(&error)),
                    }
                }
                _ => Err((-32602, format!("Unknown tool: {name}"))),
            }
        };
        run.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_server() -> McpServer {
        // Unreachable base URL: tools/list, ping, initialize, and
        // argument validation never touch the network.
        McpServer::new(ApiClient::new("http://127.0.0.1:1".into(), None, None))
    }

    async fn handle(server: &McpServer, line: &str) -> Value {
        let reply = server
            .handle_line(line)
            .await
            .expect("a request must get a reply");
        serde_json::from_str(&reply).expect("reply must be valid JSON")
    }

    #[tokio::test]
    async fn initialize_echoes_client_protocol_version() {
        let server = test_server();
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#,
        )
        .await;
        assert_eq!(reply["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(reply["result"]["serverInfo"]["name"], "cortexenv-mcp");
        assert_eq!(reply["id"], 1);
    }

    #[tokio::test]
    async fn initialize_defaults_protocol_version() {
        let server = test_server();
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":"x","method":"initialize","params":{}}"#,
        )
        .await;
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
    }

    #[tokio::test]
    async fn tools_list_has_all_tools_with_schemas() {
        let server = test_server();
        let reply = handle(&server, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).await;
        let tools = reply["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 13);
        for tool in tools {
            assert!(tool["name"].as_str().is_some_and(|n| !n.is_empty()));
            assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["inputSchema"]["properties"].is_object());
            assert!(tool["inputSchema"]["required"].is_array());
        }
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for expected in [
            "cortexenv_health",
            "cortexenv_execute",
            "cortexenv_execute_async",
            "cortexenv_get_execution",
            "cortexenv_list_executions",
            "cortexenv_cancel_execution",
            "cortexenv_delete_execution",
            "cortexenv_upload_artifact",
            "cortexenv_download_artifact",
            "cortexenv_list_audit",
            "cortexenv_create_approval",
            "cortexenv_approve_approval",
            "cortexenv_deny_approval",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }
    }

    #[tokio::test]
    async fn ping_returns_empty_result() {
        let server = test_server();
        let reply = handle(&server, r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#).await;
        assert_eq!(reply["result"], json!({}));
    }

    #[tokio::test]
    async fn unknown_method_returns_method_not_found() {
        let server = test_server();
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":4,"method":"resources/list"}"#,
        )
        .await;
        assert_eq!(reply["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn notification_gets_no_reply() {
        let server = test_server();
        assert!(server
            .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await
            .is_none());
    }

    #[tokio::test]
    async fn invalid_json_returns_parse_error() {
        let server = test_server();
        let reply = server
            .handle_line("{not json")
            .await
            .expect("parse error must get a reply");
        let value: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(value["error"]["code"], -32700);
        assert!(value["id"].is_null());
    }

    #[tokio::test]
    async fn call_unknown_tool_returns_invalid_params() {
        let server = test_server();
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"nope","arguments":{}}}"#,
        )
        .await;
        assert_eq!(reply["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn call_execute_without_code_returns_invalid_params() {
        let server = test_server();
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"cortexenv_execute","arguments":{"runtime":"python"}}}"#,
        )
        .await;
        assert_eq!(reply["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn call_execute_with_bad_runtime_returns_invalid_params() {
        let server = test_server();
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"cortexenv_execute","arguments":{"code":"print(1)","runtime":"ruby"}}}"#,
        )
        .await;
        assert_eq!(reply["error"]["code"], -32602);
    }

    #[test]
    fn base64_roundtrip() {
        for data in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"hello world",
            &[0, 1, 2, 255, 254],
        ] {
            let encoded = base64_encode(data);
            assert_eq!(base64_decode(&encoded).unwrap(), data);
        }
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_decode("Zm9v").unwrap(), b"foo");
        assert_eq!(base64_decode("Zm9").unwrap(), b"fo"); // missing padding tolerated
        assert!(base64_decode("!!!").is_err());
    }

    #[test]
    fn api_error_mapping_matches_status_codes() {
        assert_eq!(
            ApiError::from_status(400, "x".into()).code,
            "invalid_request"
        );
        assert_eq!(ApiError::from_status(401, "x".into()).code, "unauthorized");
        assert_eq!(ApiError::from_status(403, "x".into()).code, "forbidden");
        assert_eq!(ApiError::from_status(404, "x".into()).code, "not_found");
        assert_eq!(ApiError::from_status(409, "x".into()).code, "conflict");
        assert!(ApiError::from_status(429, "x".into()).retryable);
        assert!(ApiError::from_status(503, "x".into()).retryable);
        assert!(!ApiError::from_status(400, "x".into()).retryable);
    }

    #[test]
    fn execution_request_uses_v1_contract_and_defaults() {
        let request =
            ApiClient::build_execution_request("print(1)", "python", "analyze", &Map::new(), &[])
                .unwrap();
        assert_eq!(request["schema_version"], "v1");
        assert_eq!(request["runtime"], "python");
        assert_eq!(request["runtime_version"], Value::Null);
        assert_eq!(request["workspace"], Value::Null);
        assert_eq!(request["network"], "deny");
        assert_eq!(request["artifacts"], json!([]));
        assert_eq!(request["target"], "local");
        assert_eq!(request["resources"]["timeout_ms"], DEFAULT_TIMEOUT_MS);
        assert_eq!(request["resources"]["memory_bytes"], DEFAULT_MEMORY_BYTES);
        assert!(request["id"].as_str().is_some_and(|id| id.len() == 36));
    }

    #[test]
    fn execution_request_validates_artifacts_like_the_server() {
        let ok = ApiClient::build_execution_request(
            "print(1)",
            "python",
            "analyze",
            &Map::new(),
            &[json!({"path": "report.csv", "media_type": "text/csv"})],
        )
        .unwrap();
        assert_eq!(ok["artifacts"][0]["path"], "report.csv");
        // Absolute path, traversal, bad media type, and >16 are rejected.
        for bad in [
            json!({"path": "/etc/passwd", "media_type": "text/plain"}),
            json!({"path": "../escape.csv", "media_type": "text/csv"}),
            json!({"path": "a.csv", "media_type": "text"}),
        ] {
            assert!(ApiClient::build_execution_request(
                "print(1)",
                "python",
                "analyze",
                &Map::new(),
                &[bad]
            )
            .is_err());
        }
        let many: Vec<Value> = (0..17)
            .map(|i| json!({"path": format!("f{i}.csv"), "media_type": "text/csv"}))
            .collect();
        assert!(ApiClient::build_execution_request(
            "print(1)",
            "python",
            "analyze",
            &Map::new(),
            &many
        )
        .is_err());
    }

    // -- stub-API integration tests -------------------------------------

    /// Minimal canned API server for tool tests: only the routes the
    /// tools under test call.
    async fn stub_server() -> String {
        use axum::{
            routing::{get, post},
            Json, Router,
        };
        async fn execute() -> Json<Value> {
            Json(json!({
                "id": "11111111-1111-4111-8111-111111111111",
                "exit_code": 0,
                "stdout": "hello\n",
                "stderr": "",
                "timed_out": false,
                "duration_ms": 12,
                "completed_at": "2026-12-09T00:00:00Z",
                "artifacts": []
            }))
        }
        async fn execute_async() -> (axum::http::StatusCode, Json<Value>) {
            (
                axum::http::StatusCode::ACCEPTED,
                Json(json!("22222222-2222-4222-8222-222222222222")),
            )
        }
        async fn get_execution() -> Json<Value> {
            Json(json!({"status": "completed", "result": {"stdout": "hello\n"}}))
        }
        async fn list_executions() -> Json<Value> {
            Json(json!({"jobs": [], "next_cursor": null}))
        }
        async fn health() -> &'static str {
            "ok"
        }
        async fn missing() -> (axum::http::StatusCode, String) {
            (
                axum::http::StatusCode::NOT_FOUND,
                "execution not found".into(),
            )
        }
        let app = Router::new()
            .route("/health", get(health))
            .route("/v1/execute", post(execute))
            .route("/v1/execute/async", post(execute_async))
            .route(
                "/v1/executions/:id",
                get(get_execution).delete(|_: axum::extract::Path<String>| async {
                    axum::http::StatusCode::NO_CONTENT
                }),
            )
            .route("/v1/executions", get(list_executions))
            .route("/v1/missing", get(missing));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn tools_call_the_api_end_to_end_against_stub() {
        let base_url = stub_server().await;
        let server = McpServer::new(ApiClient::new(base_url, None, None));

        // health
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"cortexenv_health","arguments":{}}}"#,
        )
        .await;
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("\"ok\": true"), "{text}");

        // sync execute returns the bare ExecutionResult text
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"cortexenv_execute","arguments":{"code":"print('hello')"}}}"#,
        )
        .await;
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["stdout"], "hello\n");
        assert_eq!(parsed["exit_code"], 0);
        assert_eq!(reply["result"]["isError"], false);

        // async execute returns the bare UUID
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"cortexenv_execute_async","arguments":{"code":"print(1)","idempotency_key":"k-1"}}}"#,
        )
        .await;
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["job_id"], "22222222-2222-4222-8222-222222222222");

        // get + list
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"cortexenv_get_execution","arguments":{"id":"22222222-2222-4222-8222-222222222222"}}}"#,
        )
        .await;
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("\"completed\""), "{text}");
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"cortexenv_list_executions","arguments":{"limit":5}}}"#,
        )
        .await;
        assert_eq!(reply["result"]["isError"], false);

        // delete (204)
        let reply = handle(
            &server,
            r#"{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"cortexenv_delete_execution","arguments":{"id":"22222222-2222-4222-8222-222222222222"}}}"#,
        )
        .await;
        assert_eq!(reply["result"]["isError"], false);
    }

    #[tokio::test]
    async fn api_404_becomes_is_error_tool_result() {
        let base_url = stub_server().await;
        let server = McpServer::new(ApiClient::new(base_url, None, None));
        // Point get_execution at a route the stub answers 404 for by
        // calling the client directly against /v1/missing.
        let error = server
            .client
            .request_json(
                reqwest::Method::GET,
                "/v1/missing",
                None,
                &[],
                DEFAULT_HTTP_TIMEOUT,
            )
            .await
            .expect_err("stub returns 404");
        assert_eq!(error.code, "not_found");
        assert!(!error.retryable);
    }
}
