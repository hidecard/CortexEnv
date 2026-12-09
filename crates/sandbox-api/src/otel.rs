//! OpenTelemetry export (Phase 14).
//!
//! Phase 7 removed the earlier `opentelemetry` / `opentelemetry-otlp`
//! dependencies because they were declared but never used. This module
//! is the real implementation, not a re-add of dead code:
//!
//! - **Traces**: a `tracing-opentelemetry` layer is installed by
//!   [`crate::observability::init_logging`] when
//!   `CORTEXENV_OTLP_ENDPOINT` is set, so the existing `http_request`
//!   spans plus the `execute.sync` / `execute.async` / `job.run` spans
//!   in the handlers are exported as OTLP/HTTP JSON to the collector.
//! - **Metrics**: [`OtelMetrics`] mirrors the Prometheus counters in
//!   [`crate::ApiMetrics`] (same record sites, so the two can never
//!   silently diverge) and is exported by a periodic OTLP reader.
//! - **Disabled by default**: with no endpoint configured, nothing is
//!   exported and the OTel instruments are cheap no-ops; JSON logs and
//!   `/metrics` remain the observability story.
//!
//! Transport choice (matters — the SDK is picky): the OTLP exporter
//! uses the **blocking** reqwest client (`reqwest-blocking-client`,
//! not `reqwest-client`). The thread-based `BatchSpanProcessor` and
//! `PeriodicReader` export from their own plain threads, and the SDK
//! documents async HTTP clients as unsupported there; the async client
//! additionally deadlocks when a span is emitted from a
//! current-thread tokio runtime (its sync `export()` does
//! `futures_executor::block_on` on the runtime's only thread —
//! reproduced in this VM during development). The blocking client
//! works from plain threads and from `tokio::main`.
//!
//! Verification: `otel_export_reaches_local_stub_collector` below spins
//! up a real in-test OTLP receiver (an axum server on 127.0.0.1:0) and
//! asserts a span and a metric actually arrive as OTLP/HTTP JSON. The
//! server binary was additionally smoke-tested against a stub collector
//! (see `docs/observability.md`).

use opentelemetry::{
    global,
    metrics::{Counter, Histogram, Meter, MeterProvider as _},
    trace::{Tracer, TracerProvider as _},
    KeyValue,
};
use opentelemetry_otlp::{MetricExporter, SpanExporter, WithExportConfig};
use opentelemetry_sdk::{
    metrics::{PeriodicReader, SdkMeterProvider},
    trace::{BatchSpanProcessor, SdkTracerProvider, SimpleSpanProcessor},
    Resource,
};
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

/// Environment variable selecting the OTLP/HTTP collector base URL, e.g.
/// `http://localhost:4318`. The exporter appends `/v1/traces` and
/// `/v1/metrics`. Unset (or blank) means OTel export is disabled.
pub const OTLP_ENDPOINT_ENV: &str = "CORTEXENV_OTLP_ENDPOINT";
/// Service name reported on every span and metric.
pub const OTEL_SERVICE_NAME_ENV: &str = "CORTEXENV_OTEL_SERVICE_NAME";
/// Seconds between OTLP metric exports.
pub const OTEL_METRICS_INTERVAL_ENV: &str = "CORTEXENV_OTEL_METRICS_INTERVAL_SECS";
/// Default service name.
pub const DEFAULT_SERVICE_NAME: &str = "cortexenv";
/// Default metric export interval (seconds).
pub const DEFAULT_METRICS_INTERVAL_SECS: u64 = 60;

/// OTel export configuration, from the environment.
#[derive(Debug, Clone)]
pub struct OtelConfig {
    /// Collector base URL (no `/v1/traces` suffix).
    pub endpoint: String,
    /// Service name on spans and metrics.
    pub service_name: String,
    /// Metric export interval.
    pub metrics_interval: Duration,
}

impl OtelConfig {
    /// Read configuration from the environment. Returns `None` when no
    /// endpoint is configured (OTel stays disabled) or when the endpoint
    /// is not an `http(s)` URL (fail closed: no export rather than a
    /// broken exporter that drops data silently).
    pub fn from_env() -> Option<Self> {
        let endpoint = std::env::var(OTLP_ENDPOINT_ENV).ok()?;
        let endpoint = endpoint.trim().to_string();
        if endpoint.is_empty()
            || !(endpoint.starts_with("http://") || endpoint.starts_with("https://"))
        {
            return None;
        }
        let service_name = std::env::var(OTEL_SERVICE_NAME_ENV)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_SERVICE_NAME.to_string());
        let metrics_interval = std::env::var(OTEL_METRICS_INTERVAL_ENV)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|secs| (1..=3600).contains(secs))
            .map(Duration::from_secs)
            .unwrap_or_else(|| Duration::from_secs(DEFAULT_METRICS_INTERVAL_SECS));
        Some(Self {
            endpoint,
            service_name,
            metrics_interval,
        })
    }
}

/// Which span processor backs the tracer provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessorKind {
    /// Production: batching processor on the tokio runtime.
    Batch,
    /// Tests: synchronous processor, so `force_flush` is deterministic.
    Simple,
}

/// Owns the OTel SDK providers. Keep alive for the process lifetime:
/// dropping a provider shuts down its exporter.
pub struct OtelHandle {
    tracer_provider: SdkTracerProvider,
    meter_provider: SdkMeterProvider,
}

impl OtelHandle {
    /// Build with the production batch span processor and the configured
    /// metric export interval. Must be called inside a tokio runtime
    /// (the batch processor spawns on it).
    pub fn from_config(config: &OtelConfig) -> Result<Self, String> {
        Self::build(config, ProcessorKind::Batch)
    }

    /// Test constructor: synchronous span processor and a 100 ms metric
    /// interval, so a test can flush and assert deterministically.
    pub fn for_test(config: &OtelConfig) -> Result<Self, String> {
        Self::build(
            &OtelConfig {
                metrics_interval: Duration::from_millis(100),
                ..config.clone()
            },
            ProcessorKind::Simple,
        )
    }

    fn build(config: &OtelConfig, processor: ProcessorKind) -> Result<Self, String> {
        let resource = Resource::builder()
            .with_service_name(config.service_name.clone())
            .build();
        // NOTE: a programmatically-supplied endpoint is used as-is by
        // the OTLP exporter — the `/v1/traces` / `/v1/metrics` signal
        // paths are appended only for env-var/default endpoints. The
        // base URL in config carries no path, so append them here.
        let base = config.endpoint.trim_end_matches('/');
        let span_exporter = SpanExporter::builder()
            .with_http()
            .with_endpoint(format!("{base}/v1/traces"))
            .with_timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| format!("OTLP span exporter: {error}"))?;
        let tracer_provider = match processor {
            ProcessorKind::Batch => SdkTracerProvider::builder()
                .with_resource(resource.clone())
                .with_span_processor(BatchSpanProcessor::builder(span_exporter).build())
                .build(),
            ProcessorKind::Simple => SdkTracerProvider::builder()
                .with_resource(resource.clone())
                .with_span_processor(SimpleSpanProcessor::new(span_exporter))
                .build(),
        };
        let metric_exporter = MetricExporter::builder()
            .with_http()
            .with_endpoint(format!("{base}/v1/metrics"))
            .with_timeout(Duration::from_secs(10))
            .build()
            .map_err(|error| format!("OTLP metric exporter: {error}"))?;
        let reader = PeriodicReader::builder(metric_exporter)
            .with_interval(config.metrics_interval)
            .build();
        let meter_provider = SdkMeterProvider::builder()
            .with_resource(resource)
            .with_reader(reader)
            .build();
        Ok(Self {
            tracer_provider,
            meter_provider,
        })
    }

    /// Tracer for the `tracing-opentelemetry` layer.
    pub fn layer_tracer(&self) -> opentelemetry_sdk::trace::Tracer {
        self.tracer_provider.tracer("cortexenv")
    }

    /// Meter for ad-hoc instruments (tests use this; production metrics
    /// go through [`OtelMetrics::global`]).
    pub fn meter(&self, name: &'static str) -> Meter {
        self.meter_provider.meter(name)
    }

    /// Tracer for ad-hoc spans (tests use this).
    pub fn tracer(&self, name: &'static str) -> opentelemetry_sdk::trace::Tracer {
        self.tracer_provider.tracer(name)
    }

    /// Flush pending spans and metrics. Best-effort: errors are ignored
    /// because export failure must never break execution.
    pub fn force_flush(&self) {
        use opentelemetry::trace::TracerProvider as _;
        let _ = self.tracer_provider.force_flush();
        let _ = self.meter_provider.force_flush();
    }

    /// Shut both providers down (flushes first). Called once at exit.
    pub fn shutdown(&self) {
        use opentelemetry::trace::TracerProvider as _;
        let _ = self.tracer_provider.shutdown();
        let _ = self.meter_provider.shutdown();
    }
}

/// The installed handle, if OTel was enabled at startup.
static INSTALLED: OnceLock<Arc<OtelHandle>> = OnceLock::new();

/// Build the OTel providers from the environment, install them as the
/// global tracer/meter providers, and remember the handle. Returns the
/// handle and config, or `None` when no endpoint is configured or the
/// exporters fail to build (export stays disabled; JSON logs +
/// Prometheus still work). Callers log the outcome: this runs while
/// `init_logging` is still building the subscriber, so `tracing!`
/// calls here would be dropped.
pub fn install_from_env() -> Option<(Arc<OtelHandle>, OtelConfig)> {
    let config = OtelConfig::from_env()?;
    match OtelHandle::from_config(&config) {
        Ok(handle) => {
            let handle = Arc::new(handle);
            global::set_tracer_provider(handle.tracer_provider.clone());
            global::set_meter_provider(handle.meter_provider.clone());
            let _ = INSTALLED.set(Arc::clone(&handle));
            Some((handle, config))
        }
        Err(error) => {
            eprintln!(
                "OpenTelemetry OTLP export failed to start ({error}); continuing with JSON logs + Prometheus only"
            );
            None
        }
    }
}

/// The handle installed by [`install_from_env`], if any.
pub fn installed() -> Option<Arc<OtelHandle>> {
    INSTALLED.get().cloned()
}

/// Flush and shut down the installed providers, if any. Called once by
/// the server binary at exit.
pub fn shutdown() {
    if let Some(handle) = installed() {
        handle.shutdown();
    }
}

/// OTel instruments mirroring the Prometheus counters in
/// [`crate::ApiMetrics`]. Built lazily from the global meter on first
/// use — in production that is after `install_from_env` has set the
/// global providers, so the instruments export; with OTel disabled they
/// are no-ops. Call sites live in the same `ApiMetrics::record_*`
/// methods as the Prometheus increments, so the two exporters cannot
/// silently diverge.
pub struct OtelMetrics {
    api_requests: Counter<u64>,
    executions_started: Counter<u64>,
    executions_completed: Counter<u64>,
    executions_failed: Counter<u64>,
    executions_timed_out: Counter<u64>,
    executions_cancelled: Counter<u64>,
    executions_retried: Counter<u64>,
    executions_isolation_failed: Counter<u64>,
    queue_rejected: Counter<u64>,
    artifacts_uploaded: Counter<u64>,
    artifacts_downloaded: Counter<u64>,
    audit_events: Counter<u64>,
    auth_failures: Counter<u64>,
    approvals_requested: Counter<u64>,
    approvals_blocked: Counter<u64>,
    execution_duration_ms: Histogram<u64>,
    queue_wait_ms: Histogram<u64>,
}

impl OtelMetrics {
    fn new(meter: &Meter) -> Self {
        let counter = |name: &'static str, description: &'static str| {
            meter
                .u64_counter(name)
                .with_description(description)
                .build()
        };
        Self {
            api_requests: counter("cortexenv.api.requests", "Total API requests."),
            executions_started: counter(
                "cortexenv.executions.started",
                "Total executions started.",
            ),
            executions_completed: counter(
                "cortexenv.executions.completed",
                "Total executions completed.",
            ),
            executions_failed: counter(
                "cortexenv.executions.failed",
                "Total executions that failed.",
            ),
            executions_timed_out: counter(
                "cortexenv.executions.timed_out",
                "Total executions that timed out.",
            ),
            executions_cancelled: counter(
                "cortexenv.executions.cancelled",
                "Total executions cancelled.",
            ),
            executions_retried: counter(
                "cortexenv.executions.retried",
                "Total transient-failure retries.",
            ),
            executions_isolation_failed: counter(
                "cortexenv.executions.isolation_failed",
                "Total executions that failed at isolation setup.",
            ),
            queue_rejected: counter(
                "cortexenv.queue.rejected",
                "Submissions rejected because the job queue was full.",
            ),
            artifacts_uploaded: counter("cortexenv.artifacts.uploaded", "Artifacts uploaded."),
            artifacts_downloaded: counter(
                "cortexenv.artifacts.downloaded",
                "Artifacts downloaded.",
            ),
            audit_events: counter("cortexenv.audit.events", "Audit events appended."),
            auth_failures: counter("cortexenv.auth.failures", "Authentication rejections."),
            approvals_requested: counter(
                "cortexenv.approvals.requested",
                "Destructive-action approvals requested.",
            ),
            approvals_blocked: counter(
                "cortexenv.approvals.blocked",
                "Destructive actions blocked for lack of approval.",
            ),
            execution_duration_ms: meter
                .u64_histogram("cortexenv.execution.duration_ms")
                .with_description("Execution duration in milliseconds.")
                .with_unit("ms")
                .build(),
            queue_wait_ms: meter
                .u64_histogram("cortexenv.queue.wait_ms")
                .with_description("Queue wait in milliseconds.")
                .with_unit("ms")
                .build(),
        }
    }

    /// Process-wide instruments (no-ops until a provider is installed).
    pub fn global() -> &'static OtelMetrics {
        static METRICS: OnceLock<OtelMetrics> = OnceLock::new();
        METRICS.get_or_init(|| Self::new(&global::meter("cortexenv")))
    }

    pub fn record_request(&self) {
        self.api_requests.add(1, &[]);
    }
    pub fn record_started(&self) {
        self.executions_started.add(1, &[]);
    }
    pub fn record_completed(&self) {
        self.executions_completed.add(1, &[]);
    }
    pub fn record_failed(&self) {
        self.executions_failed.add(1, &[]);
    }
    pub fn record_timed_out(&self) {
        self.executions_timed_out.add(1, &[]);
    }
    pub fn record_cancelled(&self) {
        self.executions_cancelled.add(1, &[]);
    }
    pub fn record_retried(&self) {
        self.executions_retried.add(1, &[]);
    }
    pub fn record_isolation_failure(&self) {
        self.executions_isolation_failed.add(1, &[]);
    }
    pub fn record_queue_rejected(&self) {
        self.queue_rejected.add(1, &[]);
    }
    pub fn record_artifact_uploaded(&self) {
        self.artifacts_uploaded.add(1, &[]);
    }
    pub fn record_artifact_downloaded(&self) {
        self.artifacts_downloaded.add(1, &[]);
    }
    pub fn record_audit_event(&self) {
        self.audit_events.add(1, &[]);
    }
    pub fn record_auth_failure(&self) {
        self.auth_failures.add(1, &[]);
    }
    pub fn record_approval_requested(&self) {
        self.approvals_requested.add(1, &[]);
    }
    pub fn record_approval_blocked(&self) {
        self.approvals_blocked.add(1, &[]);
    }
    pub fn record_execution_duration_ms(&self, ms: u64) {
        self.execution_duration_ms.record(ms, &[]);
    }
    pub fn record_queue_wait_ms(&self, ms: u64) {
        self.queue_wait_ms.record(ms, &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Router};
    use opentelemetry::trace::TraceContextExt;
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    /// A minimal OTLP/HTTP collector stub: records the raw JSON bodies
    /// posted to `/v1/traces` and `/v1/metrics` and answers 200 with an
    /// empty protobuf-JSON success body.
    struct StubCollector {
        addr: std::net::SocketAddr,
        traces: Arc<Mutex<Vec<serde_json::Value>>>,
        metrics: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    impl StubCollector {
        async fn start() -> Self {
            let traces = Arc::new(Mutex::new(Vec::new()));
            let metrics = Arc::new(Mutex::new(Vec::new()));
            let traces_route = Arc::clone(&traces);
            let metrics_route = Arc::clone(&metrics);
            let app = Router::new()
                .route(
                    "/v1/traces",
                    post(
                        move |axum::Json(body): axum::Json<serde_json::Value>| async move {
                            traces_route.lock().unwrap().push(body);
                            "{}"
                        },
                    ),
                )
                .route(
                    "/v1/metrics",
                    post(
                        move |axum::Json(body): axum::Json<serde_json::Value>| async move {
                            metrics_route.lock().unwrap().push(body);
                            "{}"
                        },
                    ),
                );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Self {
                addr,
                traces,
                metrics,
            }
        }

        fn endpoint(&self) -> String {
            format!("http://{}", self.addr)
        }
    }

    fn find_span<'a>(body: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
        let empty: &[serde_json::Value] = &[];
        let as_slice = |value: &'a serde_json::Value| -> &'a [serde_json::Value] {
            value.as_array().map(|v| v.as_slice()).unwrap_or(empty)
        };
        as_slice(&body["resourceSpans"])
            .iter()
            .flat_map(|rs| as_slice(&rs["scopeSpans"]))
            .flat_map(|ss| as_slice(&ss["spans"]))
            .find(|span| span["name"].as_str() == Some(name))
    }

    fn find_metric<'a>(body: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
        let empty: &[serde_json::Value] = &[];
        let as_slice = |value: &'a serde_json::Value| -> &'a [serde_json::Value] {
            value.as_array().map(|v| v.as_slice()).unwrap_or(empty)
        };
        as_slice(&body["resourceMetrics"])
            .iter()
            .flat_map(|rm| as_slice(&rm["scopeMetrics"]))
            .flat_map(|sm| as_slice(&sm["metrics"]))
            .find(|metric| metric["name"].as_str() == Some(name))
    }

    #[tokio::test]
    async fn otel_export_reaches_local_stub_collector() {
        let stub = StubCollector::start().await;
        let config = OtelConfig {
            endpoint: stub.endpoint(),
            service_name: "cortexenv-test".to_string(),
            metrics_interval: Duration::from_millis(100),
        };
        let handle = Arc::new(OtelHandle::for_test(&config).expect("test handle must build"));

        // The OTLP exporter uses the blocking reqwest client, which the
        // SDK documents as usable only from a non-tokio thread: emit the
        // span and the metric (and flush) from `spawn_blocking`. Emitting
        // from the tokio test thread deadlocks (block_on on the runtime's
        // only thread); the batch processor's own export thread has the
        // same plain-thread shape in production.
        let emitter = Arc::clone(&handle);
        tokio::task::spawn_blocking(move || {
            // One span with attributes, via the handle's own tracer.
            let tracer = emitter.tracer("cortexenv-test");
            tracer.in_span("test.execute", |cx| {
                cx.span().set_attribute(KeyValue::new("job_id", "job-123"));
                cx.span().set_attribute(KeyValue::new("language", "python"));
            });

            // One counter observation, via the handle's own meter.
            let meter = emitter.meter("cortexenv-test");
            let counter = meter
                .u64_counter("cortexenv.test.executions")
                .with_description("Test counter.")
                .build();
            counter.add(1, &[KeyValue::new("outcome", "completed")]);

            emitter.force_flush();
        })
        .await
        .unwrap();
        // The periodic reader exports on its own schedule too; poll
        // briefly for both payloads rather than assuming one flush.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let got_traces = !stub.traces.lock().unwrap().is_empty();
            let got_metrics = !stub.metrics.lock().unwrap().is_empty();
            if (got_traces && got_metrics) || std::time::Instant::now() > deadline {
                assert!(got_traces, "stub collector received no /v1/traces payload");
                assert!(
                    got_metrics,
                    "stub collector received no /v1/metrics payload"
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let traces = stub.traces.lock().unwrap().clone();
        let span = traces
            .iter()
            .find_map(|body| find_span(body, "test.execute"))
            .expect("exported span test.execute must reach the stub");
        let attributes = span["attributes"].as_array().cloned().unwrap_or_default();
        let job_id = attributes.iter().find(|attr| attr["key"] == "job_id");
        assert_eq!(
            job_id.and_then(|attr| attr["value"]["stringValue"].as_str()),
            Some("job-123"),
            "span must carry the job_id attribute: {span}"
        );
        // The service name rides on the resource inside each
        // resourceSpan, not on the span or the top level.
        let resource_attrs = traces[0]["resourceSpans"][0]["resource"]["attributes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            resource_attrs
                .iter()
                .any(|attr| attr["key"] == "service.name"
                    && attr["value"]["stringValue"] == "cortexenv-test"),
            "resource must carry service.name=cortexenv-test: {}",
            traces[0]["resourceSpans"][0]["resource"]
        );

        let metrics = stub.metrics.lock().unwrap().clone();
        let metric = metrics
            .iter()
            .find_map(|body| find_metric(body, "cortexenv.test.executions"))
            .expect("exported counter must reach the stub");
        let points = metric["sum"]["dataPoints"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            points.first().and_then(|point| point["asInt"].as_str()),
            Some("1"),
            "counter data point must be 1: {metric}"
        );
        handle.shutdown();
    }

    #[test]
    fn otel_config_from_env_parses_and_rejects() {
        // Save/restore so other tests never see our values.
        let saved_endpoint = std::env::var(OTLP_ENDPOINT_ENV).ok();
        let saved_service = std::env::var(OTEL_SERVICE_NAME_ENV).ok();
        let saved_interval = std::env::var(OTEL_METRICS_INTERVAL_ENV).ok();
        let restore = |saved: &Option<String>, name: &str| match saved {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        };
        std::env::remove_var(OTLP_ENDPOINT_ENV);
        assert!(
            OtelConfig::from_env().is_none(),
            "no endpoint means disabled"
        );
        std::env::set_var(OTLP_ENDPOINT_ENV, "not-a-url");
        assert!(
            OtelConfig::from_env().is_none(),
            "non-http endpoint is rejected"
        );
        std::env::set_var(OTLP_ENDPOINT_ENV, "http://localhost:4318");
        std::env::set_var(OTEL_SERVICE_NAME_ENV, "svc");
        std::env::set_var(OTEL_METRICS_INTERVAL_ENV, "5");
        let config = OtelConfig::from_env().expect("valid endpoint configures OTel");
        assert_eq!(config.endpoint, "http://localhost:4318");
        assert_eq!(config.service_name, "svc");
        assert_eq!(config.metrics_interval, Duration::from_secs(5));
        std::env::set_var(OTEL_METRICS_INTERVAL_ENV, "bogus");
        assert_eq!(
            OtelConfig::from_env().unwrap().metrics_interval,
            Duration::from_secs(DEFAULT_METRICS_INTERVAL_SECS),
            "bad interval falls back to the default"
        );
        restore(&saved_endpoint, OTLP_ENDPOINT_ENV);
        restore(&saved_service, OTEL_SERVICE_NAME_ENV);
        restore(&saved_interval, OTEL_METRICS_INTERVAL_ENV);
    }

    #[test]
    fn otel_metrics_are_noop_without_a_provider() {
        // No provider is installed in this test process; recording must
        // not panic and must not allocate a real exporter.
        let metrics = OtelMetrics::global();
        metrics.record_started();
        metrics.record_execution_duration_ms(42);
    }
}
