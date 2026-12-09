//! Observability helpers (Phase 7): structured JSON logs, request
//! correlation, and the OpenTelemetry decision.
//!
//! Logging is JSON on stdout via `tracing-subscriber` so an operator can
//! grep one line per event and join it to a request with `request_id`.
//! OpenTelemetry is deliberately **not** wired: the `opentelemetry` /
//! `opentelemetry-otlp` workspace dependencies were dead (zero usages) and
//! wiring OTLP would pull in `opentelemetry_sdk` + a gRPC transport with no
//! collector available in this environment to verify against. They were
//! removed from the workspace (see `docs/observability.md`); re-add them
//! when a collector endpoint exists and the export can be tested
//! end-to-end. Until then, JSON logs plus the Prometheus `/metrics`
//! endpoint are the observability story.

use axum::{
    http::{Request, StatusCode},
    middleware::Next,
    response::Response,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Whether the global JSON subscriber has been installed by this process.
static LOGGING_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Install the global structured-JSON log subscriber.
///
/// Filter comes from `CORTEXENV_LOG`, falling back to `RUST_LOG`, falling
/// back to `info`. Returns `true` when this call installed the subscriber,
/// `false` when one was already installed (e.g. by a test harness).
/// Never panics: a second install attempt is a no-op.
pub fn init_logging() -> bool {
    if LOGGING_INSTALLED.swap(true, Ordering::SeqCst) {
        return false;
    }
    let filter = std::env::var("CORTEXENV_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .unwrap_or_else(|_| "info".to_string());
    let installed = tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .with_target(true)
        .with_current_span(true)
        .try_init()
        .is_ok();
    if !installed {
        // Another subscriber was already set (tests do this); keep the
        // flag so later calls stay cheap no-ops.
        LOGGING_INSTALLED.store(true, Ordering::SeqCst);
    }
    installed
}

/// Name of the request-correlation header (shared with the tower-http
/// `SetRequestIdLayer` in [`crate::server`]).
pub const REQUEST_ID_HEADER_NAME: &str = "x-request-id";

/// Middleware: one `http_request` span per request, carrying the
/// correlation id, method, and path, plus a completion log line with the
/// status code and latency. The span is created from the `x-request-id`
/// header set by `SetRequestIdLayer`; when the header is absent (unit
/// tests calling the middleware directly) the id is reported as `unknown`
/// instead of inventing a second identifier.
pub async fn trace_requests(request: Request<axum::body::Body>, next: Next) -> Response {
    let request_id = request
        .headers()
        .get(REQUEST_ID_HEADER_NAME)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("unknown")
        .to_string();
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let started = Instant::now();
    let span = tracing::info_span!(
        "http_request",
        request_id = %request_id,
        method = %method,
        path = %path,
    );
    let response = {
        let _guard = span.enter();
        next.run(request).await
    };
    let status = response.status();
    let duration_ms = started.elapsed().as_millis() as u64;
    tracing::info!(
        request_id = %request_id,
        method = %method,
        path = %path,
        status = status.as_u16(),
        duration_ms,
        "http_response"
    );
    response
}

/// The status code returned when the metrics endpoint rejects a caller is
/// part of the public contract; keep it in one place for the docs.
pub const METRICS_FORBIDDEN: StatusCode = StatusCode::FORBIDDEN;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn init_logging_is_idempotent_and_never_panics() {
        // Either this call installs the subscriber or an earlier test did;
        // both outcomes are fine, the point is no panic and a bool.
        let _ = init_logging();
        let _ = init_logging();
    }

    #[test]
    fn json_subscriber_emits_request_id_field() {
        // Build a JSON subscriber writing into a buffer and emit one
        // event inside a span carrying request_id; the rendered line
        // must be valid JSON and contain the correlation id.
        #[derive(Clone)]
        struct VecWriter(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for VecWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = VecWriter(Arc::clone(&buffer));
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .with_current_span(true)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("http_request", request_id = %"req-123");
            let _guard = span.enter();
            tracing::info!("http_response");
        });
        let line = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        assert!(!line.trim().is_empty(), "expected one JSON log line");
        let value: serde_json::Value =
            serde_json::from_str(line.trim()).expect("log line must be valid JSON");
        assert_eq!(value["span"]["request_id"], "req-123");
        assert_eq!(value["fields"]["message"], "http_response");
    }
}
