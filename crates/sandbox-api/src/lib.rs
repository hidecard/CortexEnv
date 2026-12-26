//! Axum API for synchronous and asynchronous sandbox execution.
#![deny(unsafe_code)]
#![warn(missing_docs)]

/// Destructive-action approval gate (Phase 9).
pub mod approvals;
/// Append-only audit log with a hash chain (Phase 6).
pub mod audit;
/// Principal model, roles, and credential sources (Phase 6).
pub mod auth;
/// Dataset analysis: Parquet schema, row counts, sample rows (Phase 19).
pub mod datasets;
/// Durable job records, artifacts, and data-directory lifecycle (Phase 5).
pub mod durable;
/// Observability: structured JSON logs and request correlation (Phase 7).
pub mod observability;
/// OpenTelemetry OTLP trace/metric export (Phase 14).
pub mod otel;
/// Project model and durable project store (Phase 16).
pub mod projects;
/// Durable daily execution-usage accounting (Phase 14).
pub mod quota;
/// Secret redaction for server logs, audit details, and errors (Phase 6).
pub mod redact;
/// Redis distributed queue (Phase 30, TODO 389).
pub mod redis_queue;
/// Multi-node worker claim protocol (Phase 29).
pub mod worker;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Extension, Path, Query, State,
    },
    http::{header::HeaderName, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
    Json, Router,
};
use dashmap::{mapref::entry::Entry, DashMap};
use jsonwebtoken::{decode, Algorithm, DecodingKey, Validation};
use sandbox_common::{
    contract::{ExecutionRequestV1, JobState},
    ExecutionRequest, ExecutionResult, SandboxError,
};
use sandbox_runtime::Runtime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, Notify, OwnedSemaphorePermit, Semaphore};

use crate::approvals::{ApprovalRecord, ApprovalStore, DestructiveAction};
use crate::audit::{kinds as audit_kinds, AuditLog};
use crate::auth::{key_matches, load_principals_file, JwtClaims, Principal, Role};
use crate::durable::{
    backup_data_dir, restore_data_dir, JobRecord, JobStore, StoreError, DEFAULT_ARTIFACT_TTL_DAYS,
    DEFAULT_JOB_RETENTION_DAYS, SCHEMA_VERSION,
};
use crate::projects::{Project, ProjectStore, MAX_PROJECT_NAME_LEN};
use crate::quota::{configured_daily_limit, DurableQuota};
use sandbox_agent::sessions::{SessionRunError, SessionRunner};
use sandbox_common::sessions::{AgentSession, FileSessionStore, MemorySessionStore, SessionStore};
use subtle::ConstantTimeEq;
use tower_governor::{
    governor::GovernorConfigBuilder, key_extractor::GlobalKeyExtractor, GovernorLayer,
};
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    limit::RequestBodyLimitLayer,
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
};
use uuid::Uuid;

const REQUEST_ID_HEADER: HeaderName = HeaderName::from_static("x-request-id");
const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_MAX_CONCURRENT_EXECUTIONS: usize = 4;
const MAX_CONCURRENT_EXECUTIONS: usize = 1024;
const DEFAULT_MAX_EXECUTIONS_PER_PRINCIPAL: usize = 2;
const MAX_EXECUTIONS_PER_PRINCIPAL: usize = 1024;
const DEFAULT_MAX_EXECUTIONS_PER_ORG: usize = 10;
const DEFAULT_PRINCIPAL_REQUESTS_PER_SECOND: u32 = 5;
const DEFAULT_PRINCIPAL_REQUEST_BURST: u32 = 10;
const MAX_PRINCIPAL_REQUEST_RATE: u32 = 10_000;
const DEFAULT_MAX_PRINCIPAL_BUCKETS: usize = 10_000;
const PRINCIPAL_BUCKET_IDLE_TTL: Duration = Duration::from_secs(600);
const PRINCIPAL_BUCKET_CLEANUP_INTERVAL: Duration = Duration::from_secs(60);
const MAX_PRINCIPAL_ID_BYTES: usize = 256;
const DEFAULT_MAX_STORED_EXECUTIONS: usize = 1_000;
const MAX_STORED_EXECUTIONS: usize = 100_000;
const DEFAULT_JOB_QUEUE_CAPACITY: usize = 128;

/// State shared by API handlers.
#[derive(Clone)]
pub struct AppState {
    /// Runtime dispatcher.
    pub runtime: Arc<Runtime>,
    /// Durable (or in-memory) job store. Replaces the old in-memory-only
    /// `ExecutionStore`: jobs survive a restart when a data directory is
    /// configured.
    pub jobs: Arc<JobStore>,
    /// Bounded job queue feeding the worker dispatcher.
    job_tx: mpsc::Sender<Uuid>,
    /// Jobs waiting in the queue (for metrics and backpressure).
    queue_depth: Arc<AtomicUsize>,
    /// Set when graceful shutdown begins; the submit handler rejects new
    /// jobs while it is set.
    queue_closed: Arc<std::sync::atomic::AtomicBool>,
    /// Abort handles of currently running jobs, for cancellation.
    running: Arc<DashMap<Uuid, tokio::task::AbortHandle>>,
    /// Per-principal execution permits held from submit until completion.
    held_permits: Arc<DashMap<Uuid, PrincipalExecutionPermit>>,
    /// Jobs currently executing (for graceful draining).
    in_flight: Arc<AtomicUsize>,
    /// Notified when the last in-flight job finishes.
    drain_notify: Arc<Notify>,
    /// Optional API key. When set, execution routes require authentication.
    pub api_key: Option<Arc<String>>,
    /// Optional HS256 JWT verification secret.
    pub jwt_secret: Option<Arc<String>>,
    /// Prometheus-compatible process and execution metrics.
    pub metrics: Arc<ApiMetrics>,
    /// Bounds the number of executions admitted at once.
    pub execution_slots: Arc<Semaphore>,
    /// Bounds concurrent executions for each authenticated principal.
    principal_execution_quota: Arc<PrincipalExecutionQuota>,
    /// Durable daily execution-usage accounting (Phase 14). The
    /// concurrency quota above stays in memory by design; this is the
    /// part that survives restarts.
    pub quota_usage: Arc<DurableQuota>,
    /// Daily execution limit per principal (0 = unlimited).
    pub daily_principal_limit: u64,
    /// Daily execution limit per organization (0 = unlimited).
    pub daily_org_limit: u64,
    /// Durable (or in-memory) project store (Phase 16).
    pub projects: Arc<ProjectStore>,
    /// Stateful agent sessions (Phase 14): durable conversation + tool
    /// state. File-backed when a data directory is configured.
    pub sessions: Arc<dyn SessionStore>,
    /// Agent session runner (Phase 15): the ReAct loop behind
    /// `POST /v1/agent/sessions/:id/run`. `None` when no LLM is
    /// configured from the environment — the run endpoint then fails
    /// closed with 503 while session CRUD keeps working.
    pub session_runner: Option<Arc<dyn SessionRunner>>,
    /// Bounds request rate for each authenticated principal.
    principal_request_rate_limiter: Arc<PrincipalRequestRateLimiter>,
    /// Append-only audit log.
    pub audit: Arc<AuditLog>,
    /// Destructive-action approval records (Phase 9). In-memory only:
    /// a restart drops pending approvals, which fails closed.
    pub approvals: Arc<ApprovalStore>,
    /// When true, deleting a job requires an approved approval id in
    /// the `X-Approval-Id` header (`CORTEXENV_REQUIRE_DELETE_APPROVAL`).
    /// Off by default so the Phase 8 history flow keeps working.
    pub require_delete_approval: Arc<std::sync::atomic::AtomicBool>,
    /// When true, guest stdout/stderr and UTF-8 artifact bytes are
    /// secret-redacted before being returned or persisted
    /// (`CORTEXENV_REDACT_GUEST_OUTPUT`, Phase 27). Off by default:
    /// guest output is the user's own program output and stays
    /// byte-faithful unless the operator opts in.
    pub redact_guest_output: Arc<std::sync::atomic::AtomicBool>,
    /// Principals-file API-key entries (key, principal).
    principals: Arc<Vec<(String, Principal)>>,
    /// Principals already seen in this process (for first-login audit).
    seen_principals: Arc<dashmap::DashSet<String>>,
    /// Region this deployment belongs to (Phase 29,
    /// `CORTEXENV_REGION`, default `local`). Stamped on job records
    /// and returned as `x-cortexenv-region` on `/health`.
    pub region: Arc<String>,
    /// When true, async jobs are executed by external worker
    /// processes sharing the data directory, not by this process
    /// (Phase 29, `CORTEXENV_EXTERNAL_WORKERS`).
    pub external_workers: Arc<std::sync::atomic::AtomicBool>,
    /// Async queue capacity, for backpressure in external-worker
    /// mode (queued jobs counted in the store).
    queue_capacity: usize,
    /// Redis distributed queue (Phase 30, `CORTEXENV_REDIS_URL`).
    /// When set, external-worker mode is implied and submitted job
    /// ids are pushed to Redis for workers to claim; `None` keeps
    /// the Phase 29 claim-file coordination.
    pub redis_queue: Option<Arc<std::sync::Mutex<crate::redis_queue::RedisQueue>>>,
}

impl AppState {
    /// Stop accepting new jobs and wait for in-flight jobs to finish, up
    /// to `grace`. Returns true when the drain completed.
    pub async fn shutdown(&self, grace: Duration) -> bool {
        self.close_queue();
        if self.in_flight.load(Ordering::Relaxed) == 0 {
            return true;
        }
        tokio::select! {
            _ = self.drain_notify.notified() => self.in_flight.load(Ordering::Relaxed) == 0,
            _ = tokio::time::sleep(grace) => self.in_flight.load(Ordering::Relaxed) == 0,
        }
    }

    /// Close the job queue to new submissions.
    pub fn close_queue(&self) {
        self.queue_closed.store(true, Ordering::Relaxed);
    }

    /// Append one audit event and count it in the metrics. All audit
    /// writes in handlers go through here so `cortexenv_audit_events_total`
    /// stays in sync with the log (Phase 7). The `server.start` event in
    /// `router_with_options` predates the state in one path and increments
    /// the counter directly instead.
    pub fn record_audit(
        &self,
        actor: &str,
        org: Option<&str>,
        event: &str,
        job_id: Option<Uuid>,
        artifact: Option<&str>,
        detail: Option<String>,
    ) {
        self.audit
            .append(actor, org, event, job_id, artifact, detail);
        self.metrics.record_audit_event();
    }

    /// Redact guest stdout/stderr in place when the operator opted in
    /// (`CORTEXENV_REDACT_GUEST_OUTPUT`, Phase 27). No-op by default so
    /// guest output stays byte-faithful.
    pub fn maybe_redact_result(&self, result: &mut ExecutionResult) {
        if self.redact_guest_output.load(Ordering::Relaxed) {
            result.stdout = crate::redact::redact_secrets(&result.stdout);
            result.stderr = crate::redact::redact_secrets(&result.stderr);
        }
    }

    /// Redact guest artifact bytes when the operator opted in
    /// (Phase 27). UTF-8 artifacts only; binary bytes pass through
    /// unchanged. No-op by default.
    pub fn maybe_redact_artifact(&self, bytes: Vec<u8>) -> Vec<u8> {
        if self.redact_guest_output.load(Ordering::Relaxed) {
            crate::redact::redact_artifact_bytes(bytes)
        } else {
            bytes
        }
    }

    /// Enforce the durable daily quota for one submission (Phase 14).
    /// Anonymous callers (no auth configured) share the `anonymous`
    /// bucket. A replayed idempotent request must call this only after
    /// the idempotency lookup, so replays do not consume quota.
    pub fn check_daily_quota(
        &self,
        principal: Option<&Principal>,
    ) -> Result<(), (StatusCode, String)> {
        let (id, org) = match principal {
            Some(principal) => (principal.id.as_str(), principal.org.as_deref()),
            None => ("anonymous", None),
        };
        self.quota_usage
            .check_and_record(id, org, self.daily_principal_limit, self.daily_org_limit)
            .map_err(|error| (StatusCode::TOO_MANY_REQUESTS, error.message))
    }

    /// Enforce the durable daily quota for one submission under a
    /// project (Phase 16). The principal/org limits and the project's
    /// own daily limit are checked together before any counter moves,
    /// so a rejection on one scope consumes no quota on the others.
    /// A replayed idempotent request must call this only after the
    /// idempotency lookup, so replays do not consume quota.
    pub fn check_daily_quota_for_project(
        &self,
        principal: Option<&Principal>,
        project: &Project,
    ) -> Result<(), (StatusCode, String)> {
        let (id, org) = match principal {
            Some(principal) => (principal.id.as_str(), principal.org.as_deref()),
            None => ("anonymous", None),
        };
        self.quota_usage
            .check_and_record_with_project(
                id,
                org,
                self.daily_principal_limit,
                self.daily_org_limit,
                Some((&project.id.to_string(), project.daily_execution_limit)),
            )
            .map_err(|error| (StatusCode::TOO_MANY_REQUESTS, error.message))
    }

    /// Artifact storage bytes currently attributed to a project
    /// (Phase 16). Used for the storage-limit gate and the quota
    /// endpoint.
    pub fn project_storage_usage_bytes(&self, project_id: &Uuid) -> u64 {
        self.jobs.artifact_bytes_for_project(project_id)
    }

    /// Whether storing `extra_bytes` more under the project would stay
    /// within its storage limit (`0` = unlimited). Returns an error
    /// message when it would exceed the limit.
    pub fn check_project_storage(&self, project: &Project, extra_bytes: u64) -> Result<(), String> {
        if project.storage_limit_bytes == 0 {
            return Ok(());
        }
        let used = self.project_storage_usage_bytes(&project.id);
        let projected = used.saturating_add(extra_bytes);
        if projected > project.storage_limit_bytes {
            return Err(format!(
                "project storage quota exceeded for project `{}` ({used}/{}) bytes used; storing {extra_bytes} more bytes would exceed the limit",
                project.id, project.storage_limit_bytes
            ));
        }
        Ok(())
    }
}

struct PrincipalExecutionQuota {
    limit: usize,
    org_limit: usize,
    active: Mutex<HashMap<String, Arc<Semaphore>>>,
    org_active: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl PrincipalExecutionQuota {
    fn new(limit: usize) -> Self {
        Self::with_org_limit(limit, DEFAULT_MAX_EXECUTIONS_PER_ORG)
    }

    fn with_org_limit(limit: usize, org_limit: usize) -> Self {
        Self {
            limit: limit.clamp(1, MAX_EXECUTIONS_PER_PRINCIPAL),
            org_limit: org_limit.clamp(1, MAX_EXECUTIONS_PER_PRINCIPAL),
            active: Mutex::new(HashMap::new()),
            org_active: Mutex::new(HashMap::new()),
        }
    }

    fn acquire(
        self: &Arc<Self>,
        principal: &str,
        org: Option<&str>,
    ) -> Result<PrincipalExecutionPermit, (StatusCode, String)> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let semaphore = active
            .entry(principal.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(self.limit)))
            .clone();
        let permit = semaphore.clone().try_acquire_owned().map_err(|_| {
            (
                StatusCode::TOO_MANY_REQUESTS,
                "per-principal execution quota is full".into(),
            )
        })?;
        let (org_name, org_semaphore, org_permit) = match org {
            Some(org) => {
                let mut org_active = self
                    .org_active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let org_semaphore = org_active
                    .entry(org.to_owned())
                    .or_insert_with(|| Arc::new(Semaphore::new(self.org_limit)))
                    .clone();
                match org_semaphore.clone().try_acquire_owned() {
                    Ok(org_permit) => (Some(org.to_owned()), Some(org_semaphore), Some(org_permit)),
                    Err(_) => {
                        return Err((
                            StatusCode::TOO_MANY_REQUESTS,
                            "per-organization execution quota is full".into(),
                        ));
                    }
                }
            }
            None => (None, None, None),
        };
        Ok(PrincipalExecutionPermit {
            quota: Arc::clone(self),
            principal: principal.to_owned(),
            semaphore,
            permit: Some(permit),
            org: org_name,
            org_semaphore,
            org_permit,
        })
    }
}

struct PrincipalExecutionPermit {
    quota: Arc<PrincipalExecutionQuota>,
    principal: String,
    semaphore: Arc<Semaphore>,
    permit: Option<OwnedSemaphorePermit>,
    org: Option<String>,
    org_semaphore: Option<Arc<Semaphore>>,
    org_permit: Option<OwnedSemaphorePermit>,
}

impl Drop for PrincipalExecutionPermit {
    fn drop(&mut self) {
        drop(self.permit.take());
        drop(self.org_permit.take());
        let mut active = self
            .quota
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.get(&self.principal).is_some_and(|current| {
            Arc::ptr_eq(current, &self.semaphore) && current.available_permits() == self.quota.limit
        }) {
            active.remove(&self.principal);
        }
        if let (Some(org), Some(org_semaphore)) = (&self.org, &self.org_semaphore) {
            let mut org_active = self
                .quota
                .org_active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if org_active.get(org).is_some_and(|current| {
                Arc::ptr_eq(current, org_semaphore)
                    && current.available_permits() == self.quota.org_limit
            }) {
                org_active.remove(org);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct PrincipalRequestRateConfig {
    requests_per_second: u32,
    burst: u32,
}

struct RequestTokenBucket {
    tokens: f64,
    updated_at: Instant,
    last_seen: Instant,
}

struct PrincipalRequestRateState {
    buckets: HashMap<String, RequestTokenBucket>,
    last_cleanup: Instant,
}

struct PrincipalRequestRateLimiter {
    requests_per_second: u32,
    burst: u32,
    max_principals: usize,
    idle_ttl: Duration,
    cleanup_interval: Duration,
    state: Mutex<PrincipalRequestRateState>,
}

impl PrincipalRequestRateLimiter {
    fn new(
        config: PrincipalRequestRateConfig,
        max_principals: usize,
        idle_ttl: Duration,
        cleanup_interval: Duration,
    ) -> Self {
        let now = Instant::now();
        Self {
            requests_per_second: config
                .requests_per_second
                .clamp(1, MAX_PRINCIPAL_REQUEST_RATE),
            burst: config.burst.clamp(1, MAX_PRINCIPAL_REQUEST_RATE),
            max_principals: max_principals.max(1),
            idle_ttl,
            cleanup_interval,
            state: Mutex::new(PrincipalRequestRateState {
                buckets: HashMap::new(),
                last_cleanup: now,
            }),
        }
    }

    fn check(&self, principal: &str) -> Result<(), u64> {
        self.check_at(principal, Instant::now())
    }

    fn check_at(&self, principal: &str, now: Instant) -> Result<(), u64> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if now.saturating_duration_since(state.last_cleanup) >= self.cleanup_interval {
            state.buckets.retain(|_, bucket| {
                now.saturating_duration_since(bucket.last_seen) < self.idle_ttl
            });
            state.last_cleanup = now;
        }

        if !state.buckets.contains_key(principal) && state.buckets.len() >= self.max_principals {
            return Err(self.idle_ttl.as_secs().max(1));
        }

        let bucket = state
            .buckets
            .entry(principal.to_owned())
            .or_insert_with(|| RequestTokenBucket {
                tokens: f64::from(self.burst),
                updated_at: now,
                last_seen: now,
            });
        let elapsed = now
            .saturating_duration_since(bucket.updated_at)
            .as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * f64::from(self.requests_per_second))
            .min(f64::from(self.burst));
        bucket.updated_at = now;
        bucket.last_seen = now;

        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            let retry_after = ((1.0 - bucket.tokens) / f64::from(self.requests_per_second))
                .ceil()
                .max(1.0) as u64;
            Err(retry_after)
        }
    }
}

/// Convert a durable job record to the public job status shape.
///
/// The single-job GET keeps the legacy `Running`/`Completed`/`Failed`
/// shape for compatibility: queued/starting jobs read as `Running`,
/// cancelled, timed-out and non-zero-exit jobs read as `Failed` with a
/// clear message. The full lifecycle state is available from the record
/// itself (list and cancel endpoints return it).
pub fn job_status(record: &JobRecord) -> JobStatus {
    match record.state {
        JobState::Queued | JobState::Starting | JobState::Running => JobStatus::Running,
        JobState::Completed => match &record.result {
            Some(result) => JobStatus::Completed {
                result: result.clone(),
            },
            None => JobStatus::Failed {
                error: "completed job has no result".into(),
                result: None,
            },
        },
        JobState::Failed => JobStatus::Failed {
            error: record
                .error
                .clone()
                .unwrap_or_else(|| "execution failed".into()),
            result: record.result.clone(),
        },
        JobState::TimedOut => JobStatus::Failed {
            error: "execution timed out".into(),
            result: record.result.clone(),
        },
        JobState::Cancelled => JobStatus::Failed {
            error: "execution was cancelled".into(),
            result: record.result.clone(),
        },
        JobState::Expired => JobStatus::Failed {
            error: "execution expired".into(),
            result: record.result.clone(),
        },
    }
}

/// Whether a job record is in a terminal state (for streaming).
pub fn job_is_terminal(record: &JobRecord) -> bool {
    record.is_terminal()
}

/// Prometheus-compatible API counters and execution timing totals.
#[derive(Debug, Default)]
pub struct ApiMetrics {
    requests_total: AtomicU64,
    executions_started_total: AtomicU64,
    executions_completed_total: AtomicU64,
    executions_failed_total: AtomicU64,
    executions_timed_out_total: AtomicU64,
    executions_cancelled_total: AtomicU64,
    executions_retried_total: AtomicU64,
    executions_isolation_failed_total: AtomicU64,
    queue_rejected_total: AtomicU64,
    queue_wait_ms_sum: AtomicU64,
    queue_wait_ms_count: AtomicU64,
    execution_duration_ms_sum: AtomicU64,
    execution_duration_ms_count: AtomicU64,
    /// Last observed job-queue depth (gauge, updated by the dispatcher).
    queue_depth: AtomicU64,
    /// Last observed worker heartbeat age in seconds (gauge).
    worker_heartbeat_age_seconds: AtomicU64,
    /// Last observed stored-job count (gauge).
    jobs_stored: AtomicU64,
    /// Last observed in-flight execution count (gauge).
    jobs_in_flight: AtomicU64,
    /// Artifacts uploaded through `POST /v1/executions/:id/artifacts`.
    artifacts_uploaded_total: AtomicU64,
    /// Artifacts downloaded through `GET /v1/artifacts/:sha256`.
    artifacts_downloaded_total: AtomicU64,
    /// Audit events appended (Phase 6 log); counts every event, including
    /// `server.start` and auth events.
    audit_events_total: AtomicU64,
    /// Authentication rejections (401) from the auth middleware.
    auth_failures_total: AtomicU64,
    /// Executions terminated by the deadline/resource kill path. This
    /// counts `timed_out` results: the process group is killed when the
    /// deadline fires, so a timeout *is* a resource kill here. There is
    /// no separate OOM signal in `ExecutionResult`.
    executions_resource_killed_total: AtomicU64,
    /// Terminal jobs deleted by retention sweeps (cumulative).
    retention_jobs_deleted_total: AtomicU64,
    /// Expired artifacts deleted by retention sweeps (cumulative).
    retention_artifacts_deleted_total: AtomicU64,
    /// Process cold-start time in milliseconds: binary start to the API
    /// router being ready (set once by `main`; 0 when unset).
    cold_start_ms: AtomicU64,
    /// Destructive-action approvals requested (Phase 9).
    approvals_requested_total: AtomicU64,
    /// Destructive actions blocked for lack of approval (Phase 9).
    approvals_blocked_total: AtomicU64,
}

impl ApiMetrics {
    fn record_request(&self) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_request();
    }
    fn record_started(&self) {
        self.executions_started_total
            .fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_started();
    }
    fn record_result(&self, result: &ExecutionResult) {
        self.execution_duration_ms_sum.fetch_add(
            result.duration_ms.min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
        self.execution_duration_ms_count
            .fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global()
            .record_execution_duration_ms(result.duration_ms.min(u64::MAX as u128) as u64);
        if result.timed_out {
            self.executions_timed_out_total
                .fetch_add(1, Ordering::Relaxed);
            // Deadline expiry kills the child process group (see
            // `executions_resource_killed_total`).
            self.executions_resource_killed_total
                .fetch_add(1, Ordering::Relaxed);
            crate::otel::OtelMetrics::global().record_timed_out();
        } else if result.exit_code.map_or(false, |code| code != 0) {
            // A non-zero exit is a failed execution, not a completed
            // one (Phase 17): the program ran but reported failure.
            // The dispatcher records the same outcome as a Failed job;
            // this branch keeps the counters consistent for the sync
            // path, which has no job record.
            self.executions_failed_total.fetch_add(1, Ordering::Relaxed);
            crate::otel::OtelMetrics::global().record_failed();
        } else {
            self.executions_completed_total
                .fetch_add(1, Ordering::Relaxed);
            crate::otel::OtelMetrics::global().record_completed();
        }
    }
    fn record_failure(&self) {
        self.executions_failed_total.fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_failed();
    }
    fn record_cancelled(&self) {
        self.executions_cancelled_total
            .fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_cancelled();
    }
    fn record_retried(&self) {
        self.executions_retried_total
            .fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_retried();
    }
    fn record_isolation_failure(&self) {
        self.executions_isolation_failed_total
            .fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_isolation_failure();
    }
    fn record_queue_rejected(&self) {
        self.queue_rejected_total.fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_queue_rejected();
    }
    fn record_artifact_uploaded(&self) {
        self.artifacts_uploaded_total
            .fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_artifact_uploaded();
    }
    fn record_artifact_downloaded(&self) {
        self.artifacts_downloaded_total
            .fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_artifact_downloaded();
    }
    fn record_audit_event(&self) {
        self.audit_events_total.fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_audit_event();
    }
    fn record_auth_failure(&self) {
        self.auth_failures_total.fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_auth_failure();
    }
    fn record_retention_swept(&self, jobs: u64, artifacts: u64) {
        self.retention_jobs_deleted_total
            .fetch_add(jobs, Ordering::Relaxed);
        self.retention_artifacts_deleted_total
            .fetch_add(artifacts, Ordering::Relaxed);
    }
    fn record_approval_requested(&self) {
        self.approvals_requested_total
            .fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_approval_requested();
    }
    fn record_approval_blocked(&self) {
        self.approvals_blocked_total.fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_approval_blocked();
    }
    /// Set the cold-start gauge (milliseconds from process start until
    /// the router is ready). Called once by the binary entrypoint.
    pub fn set_cold_start_ms(&self, ms: u64) {
        self.cold_start_ms.store(ms, Ordering::Relaxed);
    }
    fn record_queue_wait_ms(&self, wait_ms: u64) {
        self.queue_wait_ms_sum.fetch_add(wait_ms, Ordering::Relaxed);
        self.queue_wait_ms_count.fetch_add(1, Ordering::Relaxed);
        crate::otel::OtelMetrics::global().record_queue_wait_ms(wait_ms);
    }
    fn set_gauges(&self, queue_depth: u64, heartbeat_age_secs: u64, jobs: u64, in_flight: u64) {
        self.queue_depth.store(queue_depth, Ordering::Relaxed);
        self.worker_heartbeat_age_seconds
            .store(heartbeat_age_secs, Ordering::Relaxed);
        self.jobs_stored.store(jobs, Ordering::Relaxed);
        self.jobs_in_flight.store(in_flight, Ordering::Relaxed);
    }
    fn render(&self) -> String {
        format!(
            "# HELP cortexenv_api_requests_total Total API requests.\n# TYPE cortexenv_api_requests_total counter\ncortexenv_api_requests_total {}\n# HELP cortexenv_executions_started_total Total executions started.\n# TYPE cortexenv_executions_started_total counter\ncortexenv_executions_started_total {}\n# HELP cortexenv_executions_completed_total Total executions completed.\n# TYPE cortexenv_executions_completed_total counter\ncortexenv_executions_completed_total {}\n# HELP cortexenv_executions_failed_total Total executions that failed.\n# TYPE cortexenv_executions_failed_total counter\ncortexenv_executions_failed_total {}\n# HELP cortexenv_executions_timed_out_total Total executions that timed out.\n# TYPE cortexenv_executions_timed_out_total counter\ncortexenv_executions_timed_out_total {}\n# HELP cortexenv_executions_cancelled_total Total executions cancelled.\n# TYPE cortexenv_executions_cancelled_total counter\ncortexenv_executions_cancelled_total {}\n# HELP cortexenv_executions_retried_total Total transient-failure retries.\n# TYPE cortexenv_executions_retried_total counter\ncortexenv_executions_retried_total {}\n# HELP cortexenv_executions_isolation_failed_total Total executions that failed at isolation setup.\n# TYPE cortexenv_executions_isolation_failed_total counter\ncortexenv_executions_isolation_failed_total {}\n# HELP cortexenv_queue_rejected_total Total submissions rejected because the job queue was full.\n# TYPE cortexenv_queue_rejected_total counter\ncortexenv_queue_rejected_total {}\n# HELP cortexenv_queue_wait_ms_sum Sum of queue wait times in milliseconds.\n# TYPE cortexenv_queue_wait_ms_sum counter\ncortexenv_queue_wait_ms_sum {}\n# HELP cortexenv_queue_wait_ms_count Number of queue wait observations.\n# TYPE cortexenv_queue_wait_ms_count counter\ncortexenv_queue_wait_ms_count {}\n# HELP cortexenv_execution_duration_ms_sum Sum of execution durations in milliseconds.\n# TYPE cortexenv_execution_duration_ms_sum counter\ncortexenv_execution_duration_ms_sum {}\n# HELP cortexenv_execution_duration_ms_count Number of completed execution duration observations.\n# TYPE cortexenv_execution_duration_ms_count counter\ncortexenv_execution_duration_ms_count {}\n# HELP cortexenv_queue_depth Jobs waiting in the queue.\n# TYPE cortexenv_queue_depth gauge\ncortexenv_queue_depth {}\n# HELP cortexenv_worker_heartbeat_age_seconds Age of the freshest worker heartbeat.\n# TYPE cortexenv_worker_heartbeat_age_seconds gauge\ncortexenv_worker_heartbeat_age_seconds {}\n# HELP cortexenv_jobs_stored Jobs currently stored.\n# TYPE cortexenv_jobs_stored gauge\ncortexenv_jobs_stored {}\n# HELP cortexenv_jobs_in_flight Jobs currently executing.\n# TYPE cortexenv_jobs_in_flight gauge\ncortexenv_jobs_in_flight {}\n# HELP cortexenv_artifacts_uploaded_total Artifacts uploaded.\n# TYPE cortexenv_artifacts_uploaded_total counter\ncortexenv_artifacts_uploaded_total {}\n# HELP cortexenv_artifacts_downloaded_total Artifacts downloaded.\n# TYPE cortexenv_artifacts_downloaded_total counter\ncortexenv_artifacts_downloaded_total {}\n# HELP cortexenv_audit_events_total Audit events appended.\n# TYPE cortexenv_audit_events_total counter\ncortexenv_audit_events_total {}\n# HELP cortexenv_auth_failures_total Authentication rejections (401).\n# TYPE cortexenv_auth_failures_total counter\ncortexenv_auth_failures_total {}\n# HELP cortexenv_executions_resource_killed_total Executions terminated by the deadline/resource kill path.\n# TYPE cortexenv_executions_resource_killed_total counter\ncortexenv_executions_resource_killed_total {}\n# HELP cortexenv_retention_jobs_deleted_total Terminal jobs deleted by retention sweeps.\n# TYPE cortexenv_retention_jobs_deleted_total counter\ncortexenv_retention_jobs_deleted_total {}\n# HELP cortexenv_retention_artifacts_deleted_total Expired artifacts deleted by retention sweeps.\n# TYPE cortexenv_retention_artifacts_deleted_total counter\ncortexenv_retention_artifacts_deleted_total {}\n# HELP cortexenv_cold_start_ms Process cold-start time in milliseconds (0 when unset).\n# TYPE cortexenv_cold_start_ms gauge\ncortexenv_cold_start_ms {}\n# HELP cortexenv_approvals_requested_total Destructive-action approvals requested.\n# TYPE cortexenv_approvals_requested_total counter\ncortexenv_approvals_requested_total {}\n# HELP cortexenv_approvals_blocked_total Destructive actions blocked for lack of approval.\n# TYPE cortexenv_approvals_blocked_total counter\ncortexenv_approvals_blocked_total {}\n",
            self.requests_total.load(Ordering::Relaxed), self.executions_started_total.load(Ordering::Relaxed), self.executions_completed_total.load(Ordering::Relaxed), self.executions_failed_total.load(Ordering::Relaxed), self.executions_timed_out_total.load(Ordering::Relaxed), self.executions_cancelled_total.load(Ordering::Relaxed), self.executions_retried_total.load(Ordering::Relaxed), self.executions_isolation_failed_total.load(Ordering::Relaxed), self.queue_rejected_total.load(Ordering::Relaxed), self.queue_wait_ms_sum.load(Ordering::Relaxed), self.queue_wait_ms_count.load(Ordering::Relaxed), self.execution_duration_ms_sum.load(Ordering::Relaxed), self.execution_duration_ms_count.load(Ordering::Relaxed), self.queue_depth.load(Ordering::Relaxed), self.worker_heartbeat_age_seconds.load(Ordering::Relaxed), self.jobs_stored.load(Ordering::Relaxed), self.jobs_in_flight.load(Ordering::Relaxed), self.artifacts_uploaded_total.load(Ordering::Relaxed), self.artifacts_downloaded_total.load(Ordering::Relaxed), self.audit_events_total.load(Ordering::Relaxed), self.auth_failures_total.load(Ordering::Relaxed), self.executions_resource_killed_total.load(Ordering::Relaxed), self.retention_jobs_deleted_total.load(Ordering::Relaxed), self.retention_artifacts_deleted_total.load(Ordering::Relaxed), self.cold_start_ms.load(Ordering::Relaxed), self.approvals_requested_total.load(Ordering::Relaxed), self.approvals_blocked_total.load(Ordering::Relaxed)
        )
    }
}
/// State of an asynchronous execution.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum JobStatus {
    /// Execution is queued or running.
    Running,
    /// Execution completed.
    Completed {
        /// Structured execution result.
        result: ExecutionResult,
    },
    /// Execution failed validation or at runtime.
    Failed {
        /// Sanitized failure message.
        error: String,
        /// Structured execution result when one exists (Phase 17):
        /// a non-zero exit keeps its exit code + stderr here so the
        /// single-job GET (and the UI) can show the traceback, and a
        /// timed-out job keeps its partial result. Absent for
        /// cancels and for failures before any result existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<ExecutionResult>,
    },
}
/// Build the API router.
pub fn router(runtime: Arc<Runtime>) -> Router {
    server(runtime).0
}

/// Build the API router and return the shared state (for graceful shutdown).
pub fn server(runtime: Arc<Runtime>) -> (Router, Arc<AppState>) {
    router_with_auth_config_and_state(
        runtime,
        std::env::var("CORTEXENV_API_KEY").ok(),
        std::env::var("CORTEXENV_JWT_SECRET").ok(),
        configured_max_concurrent_executions(),
    )
}

/// Build the API router with an explicit optional API key.
pub fn router_with_api_key(runtime: Arc<Runtime>, api_key: Option<String>) -> Router {
    router_with_auth_config(
        runtime,
        api_key,
        None,
        configured_max_concurrent_executions(),
    )
}

/// Build the API router with a durable data directory.
///
/// Jobs, results, and artifacts are persisted under `data_dir`
/// (`CORTEXENV_DATA_DIR` when using [`router`]). Returns the router and
/// the shared state so the server can drain in-flight jobs on shutdown.
pub fn server_with_data_dir(
    runtime: Arc<Runtime>,
    api_key: Option<String>,
    jwt_secret: Option<String>,
    max_concurrent_executions: usize,
    data_dir: &std::path::Path,
) -> (Router, Arc<AppState>) {
    router_with_options(
        runtime,
        api_key,
        jwt_secret,
        max_concurrent_executions,
        configured_max_executions_per_principal(),
        configured_principal_request_rate(),
        Some(data_dir.to_path_buf()),
        configured_job_queue_capacity(),
    )
}

/// Build the API router with an explicit job-queue capacity (for tests and
/// operators that need a small queue). The store is in-memory.
pub fn router_with_queue_capacity(
    runtime: Arc<Runtime>,
    api_key: Option<String>,
    jwt_secret: Option<String>,
    max_concurrent_executions: usize,
    queue_capacity: usize,
) -> Router {
    router_with_options(
        runtime,
        api_key,
        jwt_secret,
        max_concurrent_executions,
        configured_max_executions_per_principal(),
        configured_principal_request_rate(),
        None,
        queue_capacity,
    )
    .0
}

fn configured_data_dir() -> Option<PathBuf> {
    std::env::var("CORTEXENV_DATA_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
}

/// Region name for this deployment (Phase 29). Operator-chosen
/// string; defaults to `local`.
pub fn configured_region() -> String {
    std::env::var("CORTEXENV_REGION")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "local".into())
}

fn configured_job_queue_capacity() -> usize {
    std::env::var("CORTEXENV_JOB_QUEUE_CAPACITY")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=10_000).contains(value))
        .unwrap_or(DEFAULT_JOB_QUEUE_CAPACITY)
}

fn configured_retention_days() -> u64 {
    std::env::var("CORTEXENV_JOB_RETENTION_DAYS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (1..=3650).contains(value))
        .unwrap_or(DEFAULT_JOB_RETENTION_DAYS)
}

fn configured_artifact_ttl_days() -> u64 {
    std::env::var("CORTEXENV_ARTIFACT_TTL_DAYS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (1..=3650).contains(value))
        .unwrap_or(DEFAULT_ARTIFACT_TTL_DAYS)
}

fn configured_max_concurrent_executions() -> usize {
    std::env::var("CORTEXENV_MAX_CONCURRENT_EXECUTIONS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=MAX_CONCURRENT_EXECUTIONS).contains(value))
        .unwrap_or(DEFAULT_MAX_CONCURRENT_EXECUTIONS)
}

fn configured_max_executions_per_org() -> usize {
    std::env::var("CORTEXENV_MAX_EXECUTIONS_PER_ORG")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=MAX_EXECUTIONS_PER_PRINCIPAL).contains(value))
        .unwrap_or(DEFAULT_MAX_EXECUTIONS_PER_ORG)
}

fn configured_max_executions_per_principal() -> usize {
    std::env::var("CORTEXENV_MAX_EXECUTIONS_PER_KEY")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=MAX_EXECUTIONS_PER_PRINCIPAL).contains(value))
        .unwrap_or(DEFAULT_MAX_EXECUTIONS_PER_PRINCIPAL)
}

fn configured_principal_request_rate() -> PrincipalRequestRateConfig {
    let read_limit = |name: &str, default| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|value| (1..=MAX_PRINCIPAL_REQUEST_RATE).contains(value))
            .unwrap_or(default)
    };
    PrincipalRequestRateConfig {
        requests_per_second: read_limit(
            "CORTEXENV_PER_KEY_REQUESTS_PER_SECOND",
            DEFAULT_PRINCIPAL_REQUESTS_PER_SECOND,
        ),
        burst: read_limit(
            "CORTEXENV_PER_KEY_REQUEST_BURST",
            DEFAULT_PRINCIPAL_REQUEST_BURST,
        ),
    }
}

/// Build the API router with explicit authentication and execution capacity.
///
/// The capacity is clamped to `1..=1024`. Requests arriving while every slot
/// is occupied are rejected with `503 Service Unavailable` rather than being
/// spawned into an unbounded background queue.
pub fn router_with_config(
    runtime: Arc<Runtime>,
    api_key: Option<String>,
    max_concurrent_executions: usize,
) -> Router {
    router_with_auth_config(runtime, api_key, None, max_concurrent_executions)
}

/// Build the API router with optional API-key/JWT authentication and capacity.
///
/// JWTs must use HS256, include a non-empty `sub` claim and a valid `exp` claim;
/// the verification secret must contain at least 32 bytes.
pub fn router_with_auth_config(
    runtime: Arc<Runtime>,
    api_key: Option<String>,
    jwt_secret: Option<String>,
    max_concurrent_executions: usize,
) -> Router {
    router_with_auth_config_and_state(runtime, api_key, jwt_secret, max_concurrent_executions).0
}

/// Like [`router_with_auth_config`] but also returns the shared state.
pub fn router_with_auth_config_and_state(
    runtime: Arc<Runtime>,
    api_key: Option<String>,
    jwt_secret: Option<String>,
    max_concurrent_executions: usize,
) -> (Router, Arc<AppState>) {
    router_with_options(
        runtime,
        api_key,
        jwt_secret,
        max_concurrent_executions,
        configured_max_executions_per_principal(),
        configured_principal_request_rate(),
        configured_data_dir(),
        configured_job_queue_capacity(),
    )
}

fn router_with_auth_and_quota(
    runtime: Arc<Runtime>,
    api_key: Option<String>,
    jwt_secret: Option<String>,
    max_concurrent_executions: usize,
    max_executions_per_principal: usize,
    principal_request_rate: PrincipalRequestRateConfig,
) -> Router {
    router_with_options(
        runtime,
        api_key,
        jwt_secret,
        max_concurrent_executions,
        max_executions_per_principal,
        principal_request_rate,
        configured_data_dir(),
        configured_job_queue_capacity(),
    )
    .0
}

#[allow(clippy::too_many_arguments)]
fn router_with_options(
    runtime: Arc<Runtime>,
    api_key: Option<String>,
    jwt_secret: Option<String>,
    max_concurrent_executions: usize,
    max_executions_per_principal: usize,
    principal_request_rate: PrincipalRequestRateConfig,
    data_dir: Option<PathBuf>,
    queue_capacity: usize,
) -> (Router, Arc<AppState>) {
    let api_key = api_key.filter(|secret| !secret.trim().is_empty());
    let jwt_secret = jwt_secret.filter(|secret| !secret.trim().is_empty());
    let max_stored_executions = std::env::var("CORTEXENV_MAX_STORED_EXECUTIONS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=MAX_STORED_EXECUTIONS).contains(value))
        .unwrap_or(DEFAULT_MAX_STORED_EXECUTIONS);
    if jwt_secret
        .as_ref()
        .is_some_and(|secret| secret.as_bytes().len() < 32)
    {
        tracing::error!(
            "CORTEXENV_JWT_SECRET must contain at least 32 bytes; JWT authentication will reject all tokens"
        );
    }
    let jobs = match &data_dir {
        Some(dir) => match JobStore::open(dir, max_stored_executions) {
            Ok(store) => Arc::new(store),
            Err(error) => {
                tracing::error!(%error, data_dir = %dir.display(), "durable job store failed to open; failing closed");
                panic!("durable job store failed to open: {error}");
            }
        },
        None => Arc::new(JobStore::new_memory(max_stored_executions)),
    };
    let audit = match &data_dir {
        Some(dir) => Arc::new(AuditLog::open(dir)),
        None => Arc::new(AuditLog::new_memory()),
    };
    // Durable daily usage accounting (Phase 14): file-backed when a
    // data directory is configured, in-memory otherwise. A corrupt or
    // missing counter file rebuilds principal counts from the job
    // store; opening it must not fail the server start for a quota
    // problem, so a failure here fails closed like the job store.
    let quota_usage = match &data_dir {
        Some(dir) => match DurableQuota::open(dir, &jobs) {
            Ok(quota) => Arc::new(quota),
            Err(error) => {
                tracing::error!(%error, data_dir = %dir.display(), "durable quota store failed to open; failing closed");
                panic!("durable quota store failed to open: {error}");
            }
        },
        None => Arc::new(DurableQuota::new_memory()),
    };
    let daily_principal_limit =
        configured_daily_limit("CORTEXENV_DAILY_EXECUTION_LIMIT_PER_PRINCIPAL");
    let daily_org_limit = configured_daily_limit("CORTEXENV_DAILY_EXECUTION_LIMIT_PER_ORG");
    // Project store (Phase 16): file-backed when a data directory is
    // configured, in-memory otherwise. A failure here fails closed
    // like the job store.
    let projects = match &data_dir {
        Some(dir) => match ProjectStore::open(dir) {
            Ok(store) => Arc::new(store),
            Err(error) => {
                tracing::error!(%error, data_dir = %dir.display(), "project store failed to open; failing closed");
                panic!("project store failed to open: {error}");
            }
        },
        None => Arc::new(ProjectStore::new_memory()),
    };
    // Stateful agent sessions (Phase 14): file-backed when a data
    // directory is configured, in-memory otherwise.
    let sessions: Arc<dyn SessionStore> = match &data_dir {
        Some(dir) => match FileSessionStore::open(dir) {
            Ok(store) => Arc::new(store),
            Err(error) => {
                tracing::error!(%error, data_dir = %dir.display(), "session store failed to open; failing closed");
                panic!("session store failed to open: {error}");
            }
        },
        None => Arc::new(MemorySessionStore::new()),
    };
    let principals: Arc<Vec<(String, Principal)>> =
        match std::env::var("CORTEXENV_PRINCIPALS_FILE").ok() {
            Some(path) => match load_principals_file(std::path::Path::new(&path)) {
                Ok(entries) => Arc::new(entries),
                Err(error) => {
                    tracing::error!(%error, "principals file failed to load; failing closed");
                    panic!("principals file failed to load: {error}");
                }
            },
            None => Arc::new(Vec::new()),
        };
    let (job_tx, job_rx) = mpsc::channel::<Uuid>(queue_capacity.clamp(1, 10_000));
    // Agent session runner (Phase 15): the ReAct loop, wired only when
    // an LLM is configured from the environment
    // (`CORTEXENV_LLM_BASE_URL` / `CORTEXENV_LLM_API_KEY` /
    // `CORTEXENV_LLM_MODEL`). No configuration means the run endpoint
    // fails closed with 503; session CRUD is unaffected. The runner
    // executes code through the same sandboxed runtime as the CLI
    // (`RuntimeTool`), bounded by the agent budgets, not the daily
    // execution quota.
    let session_runner: Option<Arc<dyn SessionRunner>> =
        match sandbox_agent::config::ModelConfig::from_env() {
            Ok(config) => match sandbox_agent::llm::OpenAiCompatibleClient::from_config(&config) {
                Ok(model) => Some(Arc::new(sandbox_agent::react::ReActAgent::new(
                    model,
                    sandbox_agent::RuntimeTool::new(Arc::clone(&runtime)),
                    sandbox_agent::react::ReActConfig::default().with_model(config.model.clone()),
                ))),
                Err(error) => {
                    tracing::warn!(%error, "agent LLM client could not be built; session runs will return 503");
                    None
                }
            },
            Err(_) => {
                tracing::info!(
                    "agent LLM is not configured (CORTEXENV_LLM_*); session runs will return 503"
                );
                None
            }
        };
    // Redis distributed queue (Phase 30): CORTEXENV_REDIS_URL
    // implies external-worker mode; a configured-but-unreachable
    // Redis fails closed at startup instead of silently falling
    // back to claim files.
    let redis_queue = crate::redis_queue::redis_url_from_env().map(|url| {
        let queue = crate::redis_queue::RedisQueue::connect(&url)
            .unwrap_or_else(|error| panic!("CORTEXENV_REDIS_URL is set but unusable: {error}"));
        Arc::new(std::sync::Mutex::new(queue))
    });
    let state = AppState {
        runtime,
        jobs: Arc::clone(&jobs),
        job_tx,
        queue_depth: Arc::new(AtomicUsize::new(0)),
        queue_closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        running: Arc::new(DashMap::new()),
        held_permits: Arc::new(DashMap::new()),
        in_flight: Arc::new(AtomicUsize::new(0)),
        drain_notify: Arc::new(Notify::new()),
        api_key: api_key.map(Arc::new),
        jwt_secret: jwt_secret.map(Arc::new),
        metrics: Arc::new(ApiMetrics::default()),
        execution_slots: Arc::new(Semaphore::new(
            max_concurrent_executions.clamp(1, MAX_CONCURRENT_EXECUTIONS),
        )),
        principal_execution_quota: Arc::new(PrincipalExecutionQuota::with_org_limit(
            max_executions_per_principal,
            configured_max_executions_per_org(),
        )),
        quota_usage,
        daily_principal_limit,
        daily_org_limit,
        projects,
        sessions,
        session_runner,
        principal_request_rate_limiter: Arc::new(PrincipalRequestRateLimiter::new(
            principal_request_rate,
            DEFAULT_MAX_PRINCIPAL_BUCKETS,
            PRINCIPAL_BUCKET_IDLE_TTL,
            PRINCIPAL_BUCKET_CLEANUP_INTERVAL,
        )),
        audit: Arc::clone(&audit),
        approvals: Arc::new(ApprovalStore::new()),
        require_delete_approval: Arc::new(std::sync::atomic::AtomicBool::new(
            std::env::var("CORTEXENV_REQUIRE_DELETE_APPROVAL")
                .map(|value| value.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
        )),
        redact_guest_output: Arc::new(std::sync::atomic::AtomicBool::new(
            std::env::var("CORTEXENV_REDACT_GUEST_OUTPUT")
                .map(|value| value.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
        )),
        principals,
        seen_principals: Arc::new(dashmap::DashSet::new()),
        region: Arc::new(configured_region()),
        external_workers: Arc::new(std::sync::atomic::AtomicBool::new(
            redis_queue.is_some()
                || std::env::var("CORTEXENV_EXTERNAL_WORKERS")
                    .map(|value| value.eq_ignore_ascii_case("true"))
                    .unwrap_or(false),
        )),
        queue_capacity: queue_capacity.clamp(1, 10_000),
        redis_queue,
    };
    let state = Arc::new(state);
    audit.append(
        "system",
        None,
        audit_kinds::SERVER_START,
        None,
        None,
        Some(format!(
            "data_dir={} api_key={} jwt={} principals_file_entries={} max_concurrent={}",
            data_dir
                .as_ref()
                .map(|dir| dir.display().to_string())
                .unwrap_or_else(|| "-".into()),
            state.api_key.is_some(),
            state.jwt_secret.is_some(),
            state.principals.len(),
            max_concurrent_executions,
        )),
    );
    state.metrics.record_audit_event();
    spawn_job_dispatcher(Arc::clone(&state), job_rx);
    if data_dir.is_some() {
        spawn_retention_sweeper(Arc::clone(&state));
        // External workers poll the store themselves; re-enqueueing
        // into this process would double-dispatch (claims would
        // still prevent double execution, but pointlessly). With
        // Redis (Phase 30), queued jobs are (re-)pushed so a Redis
        // flush/restart does not strand them; duplicate entries are
        // settled by the claim lease + record-state check.
        if state.redis_queue.is_some() {
            requeue_queued_jobs_to_redis(&state);
        } else if !state.external_workers.load(Ordering::Relaxed) {
            requeue_queued_jobs(&state);
        }
    }
    router_from_state(state)
}

/// Build the router (routes + middleware) around an already-built
/// state. Tests use this to inject a fake agent session runner;
/// production goes through `router_with_options`.
fn router_from_state(state: Arc<AppState>) -> (Router, Arc<AppState>) {
    // tower_governor 0.4.3's `per_second(n)` sets the *period* to n
    // seconds — one token per n seconds — not n requests per second
    // (verified against the crate source: `per_second` assigns
    // `period = Duration::from_secs(seconds)`). The old
    // `.per_second(10)` was really 1 request / 10 s sustained, burst
    // 20. 10 req/s sustained is one token per 100 ms; burst stays 20.
    let rate_limit = GovernorConfigBuilder::default()
        .per_millisecond(100)
        .burst_size(20)
        .key_extractor(GlobalKeyExtractor)
        .finish()
        .expect("valid rate-limit configuration");
    let app = Router::new()
        .route("/health", get(health))
        .route("/metrics", get(metrics))
        .route("/v1/quota", get(get_quota))
        .route("/v1/projects", post(create_project).get(list_projects))
        .route("/v1/projects/:id", get(get_project).delete(delete_project))
        .route("/v1/projects/:id/members", post(add_project_member))
        .route(
            "/v1/projects/:id/members/:principal",
            delete(remove_project_member),
        )
        .route("/v1/projects/:id/quota", get(get_project_quota))
        .route("/v1/projects/:id/policy", patch(update_project_policy))
        .route("/v1/datasets/analyze", post(analyze_dataset))
        .route("/v1/execute", post(execute))
        .route("/v1/execute/async", post(execute_async))
        .route("/v1/executions", get(list_executions))
        .route("/v1/executions/:id", get(get_execution))
        .route("/v1/executions/:id", delete(delete_execution))
        .route("/v1/executions/:id/cancel", post(cancel_execution))
        .route("/v1/executions/:id/artifacts", post(upload_artifact))
        .route("/v1/artifacts/:sha256", get(download_artifact))
        .route("/v1/audit", get(list_audit))
        .route("/v1/approvals", post(create_approval).get(list_approvals))
        .route("/v1/approvals/:id", get(get_approval))
        .route("/v1/approvals/:id/approve", post(approve_approval))
        .route("/v1/approvals/:id/deny", post(deny_approval))
        .route(
            "/v1/agent/sessions",
            post(create_agent_session).get(list_agent_sessions),
        )
        .route("/v1/agent/sessions/import", post(import_agent_session))
        .route(
            "/v1/agent/sessions/:id",
            get(get_agent_session).delete(delete_agent_session),
        )
        .route("/v1/agent/sessions/:id/run", post(run_agent_session))
        .route("/v1/stream", get(stream))
        .layer(RequestBodyLimitLayer::new(MAX_REQUEST_BYTES))
        // Trace middleware runs inside the request-id layers (earlier
        // .layer() calls are inner, so they execute after the id is set)
        // and logs one JSON line per request with its correlation id.
        .layer(middleware::from_fn(crate::observability::trace_requests))
        .layer(PropagateRequestIdLayer::new(REQUEST_ID_HEADER.clone()))
        .layer(SetRequestIdLayer::new(
            REQUEST_ID_HEADER.clone(),
            MakeRequestUuid,
        ))
        .layer(GovernorLayer {
            config: Arc::new(rate_limit),
        })
        .layer(middleware::from_fn_with_state(
            (*state).clone(),
            authenticate,
        ))
        // Desktop (Tauri, Phase 30) CORS: only the Tauri webview
        // origins may call the API cross-origin; browsers on other
        // origins still get no CORS grant. Outermost layer so
        // preflight OPTIONS bypasses auth and rate limiting.
        .layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::list([
                    "tauri://localhost".parse().unwrap(),
                    "http://tauri.localhost".parse().unwrap(),
                    "https://tauri.localhost".parse().unwrap(),
                ]))
                .allow_methods([
                    axum::http::Method::GET,
                    axum::http::Method::POST,
                    axum::http::Method::PATCH,
                    axum::http::Method::DELETE,
                ])
                .allow_headers([
                    axum::http::header::AUTHORIZATION,
                    axum::http::header::CONTENT_TYPE,
                    HeaderName::from_static("idempotency-key"),
                    HeaderName::from_static("x-api-key"),
                ]),
        )
        .with_state((*state).clone());
    (app, state)
}

/// Re-enqueue jobs that were left `Queued` by a previous process (orphan
/// recovery left them queued; the queue channel itself is not durable).
fn requeue_queued_jobs(state: &Arc<AppState>) {
    let (queued, _) = state.jobs.list(None, 100_000, None);
    for record in queued {
        if record.state == JobState::Queued {
            state.queue_depth.fetch_add(1, Ordering::Relaxed);
            if state.job_tx.try_send(record.id).is_err() {
                state.queue_depth.fetch_sub(1, Ordering::Relaxed);
                tracing::warn!(job_id = %record.id, "queued job could not be re-enqueued after restart");
            }
        }
    }
}

/// Push jobs left `Queued` by a previous process onto the Redis
/// queue (Phase 30 startup recovery).
fn requeue_queued_jobs_to_redis(state: &Arc<AppState>) {
    let Some(queue) = &state.redis_queue else {
        return;
    };
    let (queued, _) = state.jobs.list(None, 100_000, None);
    let mut queue = queue.lock().unwrap();
    for record in queued {
        if record.state == JobState::Queued {
            if let Err(error) = queue.enqueue(&record.id) {
                tracing::warn!(job_id = %record.id, %error, "queued job could not be pushed to redis after restart");
            }
        }
    }
}

/// Spawn the job dispatcher: dequeues job ids, spawns one worker task per
/// job (bounded by the execution-slot semaphore inside `run_job`), and
/// records a worker heartbeat every five seconds.
fn spawn_job_dispatcher(state: Arc<AppState>, mut rx: mpsc::Receiver<Uuid>) {
    tokio::spawn(async move {
        let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                Some(id) = rx.recv() => {
                    state.queue_depth.fetch_sub(1, Ordering::Relaxed);
                    let worker_state = Arc::clone(&state);
                    tokio::spawn(async move {
                        run_job(worker_state, id).await;
                    });
                }
                _ = heartbeat.tick() => {
                    state.jobs.record_heartbeat("dispatcher");
                    state.metrics.set_gauges(
                        state.queue_depth.load(Ordering::Relaxed) as u64,
                        state.jobs.heartbeat_age_secs().unwrap_or(0),
                        state.jobs.len() as u64,
                        state.in_flight.load(Ordering::Relaxed) as u64,
                    );
                }
                else => break,
            }
        }
    });
}

/// Spawn the hourly retention sweeper (durable stores only).
fn spawn_retention_sweeper(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3600));
        loop {
            interval.tick().await;
            let (jobs, artifacts) = state
                .jobs
                .sweep(configured_retention_days(), configured_artifact_ttl_days());
            state
                .metrics
                .record_retention_swept(jobs as u64, artifacts as u64);
            if jobs > 0 || artifacts > 0 {
                tracing::info!(jobs, artifacts, "retention sweep deleted stale records");
            }
        }
    });
}

/// RAII guard: counts one in-flight job and notifies the drain waiter when
/// the last one finishes.
struct InFlightGuard {
    state: Arc<AppState>,
}

impl InFlightGuard {
    fn new(state: &Arc<AppState>) -> Self {
        state.in_flight.fetch_add(1, Ordering::Relaxed);
        Self {
            state: Arc::clone(state),
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.state.in_flight.fetch_sub(1, Ordering::Relaxed) == 1 {
            self.state.drain_notify.notify_waiters();
        }
    }
}

/// Claim-then-run wrapper (Phase 29): when a data directory is
/// configured, the in-process dispatcher claims through the same
/// atomic claim protocol as external workers, so mixed mode can
/// never double-execute. Losing the claim means another worker
/// owns the job.
async fn run_job(state: Arc<AppState>, id: Uuid) {
    let claim = state.jobs.dir().map(|dir| {
        let worker_id = format!("api-{}", std::process::id());
        let won = crate::worker::claim_or_steal_stale(
            dir,
            &id,
            &worker_id,
            crate::worker::DEFAULT_CLAIM_LEASE,
        );
        (dir.to_path_buf(), worker_id, won)
    });
    if let Some((_, _, false)) = &claim {
        return;
    }
    run_job_claimed(state, id).await;
    if let Some((dir, worker_id, true)) = &claim {
        crate::worker::release_claim_if_owner(dir, &id, worker_id);
    }
}

/// Execute one queued job: state transitions, artifact staging, transient
/// retry (isolation/internal errors only, up to `max_attempts`), and
/// cancellation via the inner task's abort handle.
async fn run_job_claimed(state: Arc<AppState>, id: Uuid) {
    // OTel: exported when CORTEXENV_OTLP_ENDPOINT is set (see otel.rs).
    // The span covers queue-to-terminal lifecycle; `owner` is filled in
    // once the record is loaded below.
    let job_span = tracing::info_span!(
        "job.run",
        job_id = %id,
        owner = tracing::field::Empty,
    );
    let _job_span_guard = job_span.enter();
    let _guard = InFlightGuard::new(&state);
    // The principal permit is held from submit until the job finishes.
    let _principal_permit = state.held_permits.remove(&id).map(|(_, permit)| permit);
    // Bound concurrent runs; tasks park here when every slot is busy.
    let _slot = match state.execution_slots.clone().acquire_owned().await {
        Ok(permit) => permit,
        Err(_) => return, // semaphore closed during shutdown
    };
    let Some(record) = state.jobs.get(&id) else {
        return;
    };
    job_span.record("owner", record.owner.as_deref().unwrap_or("anonymous"));
    if record.state != JobState::Queued {
        return;
    }
    if record.cancel_requested {
        let _ = state.jobs.transition(
            &id,
            JobState::Cancelled,
            None,
            Some("execution was cancelled".into()),
        );
        state.metrics.record_cancelled();
        return;
    }
    if state
        .jobs
        .transition(&id, JobState::Starting, None, None)
        .is_err()
    {
        return;
    }
    if state
        .jobs
        .transition(&id, JobState::Running, None, None)
        .is_err()
    {
        return;
    }
    state.metrics.record_started();
    if let Some(wait_ms) = state.jobs.get(&id).and_then(|r| r.queue_wait_ms) {
        state.metrics.record_queue_wait_ms(wait_ms);
    }
    let request = record.request.clone();
    let owner = record.owner.clone();
    // Phase 16: the job's project (if any) attributes its runtime
    // artifacts and gates them against the project storage limit.
    let project_id = record.project_id;
    let project = project_id.and_then(|id| state.projects.get(&id));
    let staging = std::env::temp_dir().join(format!("cortexenv-staging-{id}"));
    let staging_cleanup = staging.clone();
    let runtime = Arc::clone(&state.runtime);
    let inner = tokio::spawn(async move {
        runtime
            .execute_with_artifact_dir(request, Some(&staging))
            .await
    });
    state.running.insert(id, inner.abort_handle());
    let outcome = inner.await;
    state.running.remove(&id);
    match outcome {
        Ok(Ok(mut exec_result)) => {
            // Phase 27: opt-in guest-output redaction, applied before
            // the result or its artifacts are persisted.
            state.maybe_redact_result(&mut exec_result);
            for entry in &mut exec_result.artifacts {
                if let Ok(bytes) = std::fs::read(staging_cleanup.join(&entry.sha256)) {
                    let bytes = state.maybe_redact_artifact(bytes);
                    // Phase 16: a runtime-collected artifact that would
                    // push the project past its storage limit is not
                    // stored (the job itself still completes).
                    if let Some(project) = &project {
                        if let Err(reason) =
                            state.check_project_storage(project, bytes.len() as u64)
                        {
                            tracing::warn!(job_id = %id, project_id = %project.id, %reason, "skipping artifact over the project storage limit");
                            continue;
                        }
                    }
                    if let Ok(meta) = state.jobs.store_artifact(
                        &bytes,
                        &entry.media_type,
                        owner.clone(),
                        Some(id),
                        project_id,
                        configured_artifact_ttl_days(),
                    ) {
                        // Phase 27: redaction may have changed the bytes;
                        // the manifest must name what was actually stored.
                        entry.sha256 = meta.sha256;
                        entry.size_bytes = meta.size_bytes;
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&staging_cleanup);
            state.metrics.record_result(&exec_result);
            let cancelled = state
                .jobs
                .get(&id)
                .is_some_and(|record| record.cancel_requested);
            if cancelled {
                let _ = state.jobs.transition(
                    &id,
                    JobState::Cancelled,
                    None,
                    Some("execution was cancelled".into()),
                );
                state.metrics.record_cancelled();
                state.record_audit(
                    &record.owner.clone().unwrap_or_else(|| "anonymous".into()),
                    None,
                    audit_kinds::EXECUTION_CANCELLED,
                    Some(id),
                    None,
                    None,
                );
            } else if exec_result.timed_out {
                let _ = state
                    .jobs
                    .transition(&id, JobState::TimedOut, Some(exec_result), None);
                state.record_audit(
                    &record.owner.clone().unwrap_or_else(|| "anonymous".into()),
                    None,
                    audit_kinds::EXECUTION_FAILED,
                    Some(id),
                    None,
                    Some("execution timed out".into()),
                );
            } else if let Some(code) = exec_result.exit_code.filter(|code| *code != 0) {
                // A non-zero exit is a failed job, not a completed one
                // (Phase 17): the result (exit code + stderr) is kept
                // on the record so list/detail callers still see it,
                // and the error names the exit code. Metrics were
                // already counted by `record_result` above, so no
                // second `record_failure` here.
                let _ = state.jobs.transition(
                    &id,
                    JobState::Failed,
                    Some(exec_result),
                    Some(format!("execution exited with code {code}")),
                );
                state.record_audit(
                    &record.owner.clone().unwrap_or_else(|| "anonymous".into()),
                    None,
                    audit_kinds::EXECUTION_FAILED,
                    Some(id),
                    None,
                    Some(format!("execution exited with code {code}")),
                );
            } else {
                let _ = state
                    .jobs
                    .transition(&id, JobState::Completed, Some(exec_result), None);
                state.record_audit(
                    &record.owner.clone().unwrap_or_else(|| "anonymous".into()),
                    None,
                    audit_kinds::EXECUTION_COMPLETED,
                    Some(id),
                    None,
                    None,
                );
            }
        }
        Ok(Err(error)) => {
            let _ = std::fs::remove_dir_all(&staging_cleanup);
            let transient = matches!(error, SandboxError::Isolation | SandboxError::Internal);
            if transient {
                state.metrics.record_isolation_failure();
            }
            let Some(record) = state.jobs.get(&id) else {
                return;
            };
            if transient && record.attempts < record.max_attempts {
                // Safe retry: only infrastructure failures are retried, never
                // user-code failures. The job returns to the queue after a
                // short backoff.
                state.metrics.record_retried();
                if state
                    .jobs
                    .transition(&id, JobState::Queued, None, None)
                    .is_ok()
                {
                    // Release our claim before anyone re-claims the
                    // retried job (Phase 29).
                    if let Some(dir) = state.jobs.dir() {
                        crate::worker::release_claim_if_owner(
                            dir,
                            &id,
                            &format!("api-{}", std::process::id()),
                        );
                    }
                    if !state.external_workers.load(Ordering::Relaxed) {
                        let backoff = Duration::from_millis(100 * record.attempts.max(1) as u64);
                        let retry_state = Arc::clone(&state);
                        tokio::spawn(async move {
                            tokio::time::sleep(backoff).await;
                            retry_state.queue_depth.fetch_add(1, Ordering::Relaxed);
                            if retry_state.job_tx.send(id).await.is_err() {
                                retry_state.queue_depth.fetch_sub(1, Ordering::Relaxed);
                            }
                        });
                    }
                }
            } else {
                state.metrics.record_failure();
                let _ = state.jobs.transition(
                    &id,
                    JobState::Failed,
                    None,
                    Some(client_safe_error(&error).1),
                );
                state.record_audit(
                    &record.owner.clone().unwrap_or_else(|| "anonymous".into()),
                    None,
                    audit_kinds::EXECUTION_FAILED,
                    Some(id),
                    None,
                    None,
                );
            }
        }
        Err(join_error) if join_error.is_cancelled() => {
            let _ = std::fs::remove_dir_all(&staging_cleanup);
            let _ = state.jobs.transition(
                &id,
                JobState::Cancelled,
                None,
                Some("execution was cancelled".into()),
            );
            state.metrics.record_cancelled();
            state.record_audit(
                &state
                    .jobs
                    .get(&id)
                    .and_then(|record| record.owner.clone())
                    .unwrap_or_else(|| "anonymous".into()),
                None,
                audit_kinds::EXECUTION_CANCELLED,
                Some(id),
                None,
                None,
            );
        }
        Err(join_error) => {
            let _ = std::fs::remove_dir_all(&staging_cleanup);
            state.metrics.record_failure();
            let _ = state.jobs.transition(
                &id,
                JobState::Failed,
                None,
                Some(format!("worker task failed: {join_error}")),
            );
        }
    }
}

async fn authenticate(
    State(state): State<AppState>,
    mut request: Request<axum::body::Body>,
    next: Next,
) -> Response {
    state.metrics.record_request();
    // Only /health is public. /metrics requires Operator+ when auth is
    // configured (enforced in the handler); without auth it stays public.
    let exempt = matches!(request.uri().path(), "/health");
    let auth_configured =
        state.api_key.is_some() || state.jwt_secret.is_some() || !state.principals.is_empty();
    // A browser WebSocket cannot send custom headers, so `GET
    // /v1/stream` also accepts the credential as a `?token=` query
    // parameter (Phase 18). It is validated through exactly the same
    // API-key/JWT path as the header credentials below — no new auth
    // scheme — and only on this route. The token value is never logged:
    // the request logger records the path only (see
    // `observability::request_log_path`), and the failure audit below
    // records method + path only.
    let query_token = if request.uri().path() == "/v1/stream" {
        stream_query_token(request.uri())
    } else {
        None
    };
    let principal = if exempt || !auth_configured {
        None
    } else {
        let bearer = request
            .headers()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "));
        let header_key = request
            .headers()
            .get("x-api-key")
            .and_then(|value| value.to_str().ok());
        // Header credentials win; the query token is the fallback for
        // header-less WebSocket upgrades.
        let bearer = bearer.or(query_token.as_deref());
        principal_for_credentials(&state, bearer, header_key)
    };

    if auth_configured && !exempt && principal.is_none() {
        state.metrics.record_auth_failure();
        state.record_audit(
            "anonymous",
            None,
            audit_kinds::AUTH_LOGIN_FAILED,
            None,
            None,
            Some(format!("{} {}", request.method(), request.uri().path())),
        );
        return (
            StatusCode::UNAUTHORIZED,
            [("www-authenticate", "Bearer")],
            "unauthorized",
        )
            .into_response();
    }

    if !exempt {
        if let Some(principal) = principal.as_ref() {
            if state.seen_principals.insert(principal.id.clone()) {
                state.record_audit(
                    &principal.id,
                    principal.org.as_deref(),
                    audit_kinds::AUTH_LOGIN_SUCCESS,
                    None,
                    None,
                    None,
                );
            }
            if let Err(retry_after) = state.principal_request_rate_limiter.check(&principal.id) {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", retry_after.to_string())],
                    "per-key request rate limit exceeded",
                )
                    .into_response();
            }
        }
    }

    request.extensions_mut().insert(principal);
    next.run(request).await
}

/// Validate one credential against every configured source, in order:
/// principals-file keys (service accounts), then the static API key
/// (administrator), then HS256 JWT. Shared by the header path and the
/// `/v1/stream` query-token path in [`authenticate`] so both go through
/// exactly the same validation.
fn principal_for_credentials(
    state: &AppState,
    bearer: Option<&str>,
    header_key: Option<&str>,
) -> Option<Principal> {
    // Principals-file keys first (service accounts), then the static
    // API key (administrator), then JWT.
    let mut found: Option<Principal> = None;
    for candidate in [bearer, header_key].into_iter().flatten() {
        if let Some((_, principal)) = state
            .principals
            .iter()
            .find(|(key, _)| key_matches(candidate, key))
        {
            found = Some(principal.clone());
            break;
        }
    }
    match found {
        Some(principal) => Some(principal),
        None => {
            let api_key_matches = state.api_key.as_ref().is_some_and(|expected| {
                [bearer, header_key]
                    .into_iter()
                    .flatten()
                    .any(|candidate| key_matches(candidate, expected.as_str()))
            });
            if api_key_matches {
                Some(Principal::new(
                    "api-key".into(),
                    None,
                    vec![Role::Administrator],
                ))
            } else {
                bearer
                    .and_then(|token| {
                        state
                            .jwt_secret
                            .as_ref()
                            .and_then(|secret| jwt_principal(token, secret))
                    })
                    .and_then(|result| result.ok())
            }
        }
    }
}

/// Extract the `token` query parameter from a request URI, percent-decoded.
/// Returns `None` when the parameter is absent or empty. The returned
/// value is a credential: callers must never log it (see [`authenticate`]).
fn stream_query_token(uri: &axum::http::Uri) -> Option<String> {
    let query = uri.query()?;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if key != "token" {
            continue;
        }
        let decoded = percent_decode(value);
        return if decoded.is_empty() {
            None
        } else {
            Some(decoded)
        };
    }
    None
}

/// Minimal percent-decoding for a query value (`%XX` hex escapes and `+`
/// as a space). Invalid escapes are passed through unchanged rather than
/// failing the request — an undecodable token simply will not validate.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decode and validate a JWT into a principal. Fails closed on an unknown
/// role, an empty subject, or an over-long subject.
fn jwt_principal(token: &str, secret: &str) -> Option<Result<Principal, String>> {
    if token.len() > 8 * 1024 || secret.as_bytes().len() < 32 {
        return None;
    }
    let validation = Validation::new(Algorithm::HS256);
    let data = decode::<JwtClaims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .ok()?;
    if data.claims.sub.trim().is_empty()
        || data.claims.sub.len() > MAX_PRINCIPAL_ID_BYTES
        || data.claims.exp == 0
    {
        return None;
    }
    Some(data.claims.to_principal())
}

async fn health(State(state): State<AppState>) -> Response {
    // Body stays "ok" for existing probes; the region rides in a
    // header so sync tooling can enforce data residency (Phase 29).
    let mut response = "ok".into_response();
    if let Ok(value) = axum::http::HeaderValue::from_str(&state.region) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-cortexenv-region"), value);
    }
    response
}

async fn metrics(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
) -> Response {
    let auth_configured =
        state.api_key.is_some() || state.jwt_secret.is_some() || !state.principals.is_empty();
    if auth_configured
        && !principal
            .as_ref()
            .is_some_and(|p| p.has_role(Role::Operator))
    {
        return (StatusCode::FORBIDDEN, "metrics require the operator role").into_response();
    }
    (
        [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
        state.metrics.render(),
    )
        .into_response()
}

/// Today's durable execution usage for the caller (Phase 14).
/// Anonymous callers (no auth configured) see the `anonymous` bucket.
/// Limits are `0` when unlimited.
async fn get_quota(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
) -> Json<serde_json::Value> {
    let (id, org) = match principal.as_ref() {
        Some(principal) => (principal.id.clone(), principal.org.clone()),
        None => ("anonymous".to_string(), None),
    };
    let (executions_today, executions_today_org) =
        state.quota_usage.counts_today(&id, org.as_deref());
    Json(serde_json::json!({
        "principal": id,
        "org": org,
        "executions_today": executions_today,
        "executions_today_org": executions_today_org,
        "daily_limit_per_principal": state.daily_principal_limit,
        "daily_limit_per_org": state.daily_org_limit,
    }))
}

/// Load a project only when the caller may see it (Phase 16).
/// Operators (and above) see every project; other principals see
/// only projects they own or are members of. Anyone else gets `None`
/// (the handler turns it into 404, not 403, so existence does not
/// leak across tenants). In open mode (no auth configured) everything
/// is visible.
fn project_visible_to(
    state: &AppState,
    id: &Uuid,
    principal: Option<&Principal>,
) -> Option<Project> {
    let project = state.projects.get(id)?;
    let visible = match principal {
        None => true,
        Some(principal) => principal.has_role(Role::Operator) || project.is_member(&principal.id),
    };
    visible.then_some(project)
}

/// Extract an optional `project_id` from an execution request payload
/// and resolve it to a project the caller may run under (Phase 16).
/// A missing field means "no project" (`Ok(None)`); a malformed id
/// is 400; an unknown project — or one the caller is not a member of
/// and cannot see as Operator+ — is 404.
fn resolve_execution_project(
    state: &AppState,
    payload: &Value,
    principal: Option<&Principal>,
) -> Result<Option<Project>, (StatusCode, String)> {
    let Some(raw) = payload.get("project_id") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let id_text = raw.as_str().ok_or((
        StatusCode::BAD_REQUEST,
        "project_id must be a UUID string".to_string(),
    ))?;
    let id = Uuid::parse_str(id_text).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "project_id must be a UUID string".to_string(),
        )
    })?;
    project_visible_to(state, &id, principal)
        .map(Some)
        .ok_or((StatusCode::NOT_FOUND, "project not found".to_string()))
}

/// Create a project (Phase 16). Requires the Operator role when auth
/// is configured; in open mode anyone may create one. The caller
/// becomes the owner. Quota fields default to the configured
/// project defaults (`CORTEXENV_DEFAULT_PROJECT_DAILY_EXECUTION_LIMIT`
/// / `CORTEXENV_DEFAULT_PROJECT_STORAGE_LIMIT_BYTES`); `0` means
/// unlimited for either limit.
async fn create_project(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Project>), (StatusCode, String)> {
    if principal
        .as_ref()
        .is_some_and(|p| !p.has_role(Role::Operator))
    {
        return Err((
            StatusCode::FORBIDDEN,
            "project creation requires the operator role".into(),
        ));
    }
    let name = payload
        .get("name")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "project name must not be empty".into(),
        ));
    }
    if name.len() > MAX_PROJECT_NAME_LEN {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("project name exceeds {MAX_PROJECT_NAME_LEN} characters"),
        ));
    }
    let org = payload
        .get("org")
        .and_then(|value| value.as_str())
        .map(str::to_string);
    let mut project = Project::new(
        Uuid::new_v4(),
        name,
        org,
        principal
            .as_ref()
            .map(|principal| principal.id.clone())
            .unwrap_or_else(|| "anonymous".into()),
    );
    if let Some(limit) = payload.get("daily_execution_limit") {
        project.daily_execution_limit = limit.as_u64().ok_or((
            StatusCode::BAD_REQUEST,
            "daily_execution_limit must be a non-negative integer".to_string(),
        ))?;
    }
    if let Some(limit) = payload.get("storage_limit_bytes") {
        project.storage_limit_bytes = limit.as_u64().ok_or((
            StatusCode::BAD_REQUEST,
            "storage_limit_bytes must be a non-negative integer".to_string(),
        ))?;
    }
    state
        .projects
        .create(project.clone())
        .map_err(store_error)?;
    state.record_audit(
        &audit_actor(principal.as_ref()),
        principal.as_ref().and_then(|p| p.org.as_deref()),
        audit_kinds::PROJECT_CREATED,
        None,
        None,
        Some(format!("project={} name={}", project.id, project.name)),
    );
    Ok((StatusCode::CREATED, Json(project)))
}

/// List projects visible to the caller (Phase 16). Operators list
/// every project; other principals list only projects they own or are
/// members of. In open mode everything is listed.
async fn list_projects(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
) -> Json<Vec<Project>> {
    let scope = match principal.as_ref() {
        Some(p) if p.has_role(Role::Operator) => None,
        Some(p) => Some(p.id.as_str()),
        None => None,
    };
    Json(state.projects.list(scope))
}

/// Get one project (Phase 16). A principal that may not see it gets
/// 404, not 403.
async fn get_project(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<Json<Project>, (StatusCode, String)> {
    project_visible_to(&state, &id, principal.as_ref())
        .map(Json)
        .ok_or((StatusCode::NOT_FOUND, "project not found".to_string()))
}

/// Delete a project (Phase 16). The project owner or an Operator+
/// principal may delete it; anyone else gets 404. Jobs that ran under
/// the project keep their `project_id`, but later executions under the
/// id are rejected because the lookup fails.
async fn delete_project(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<StatusCode, (StatusCode, String)> {
    let project = project_visible_to(&state, &id, principal.as_ref())
        .ok_or((StatusCode::NOT_FOUND, "project not found".to_string()))?;
    let allowed = match principal.as_ref() {
        None => true,
        Some(p) => p.has_role(Role::Operator) || project.owner == p.id,
    };
    if !allowed {
        return Err((StatusCode::NOT_FOUND, "project not found".to_string()));
    }
    state.projects.delete(&id).map_err(store_error)?;
    state.record_audit(
        &audit_actor(principal.as_ref()),
        principal.as_ref().and_then(|p| p.org.as_deref()),
        audit_kinds::PROJECT_DELETED,
        None,
        None,
        Some(format!("project={id} name={}", project.name)),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Add a member to a project, or change an existing member's role
/// (Phase 16). The project owner or an Operator+ principal may manage
/// members; anyone else gets 404. The owner cannot be added as a
/// member (400).
async fn add_project_member(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
    Json(payload): Json<Value>,
) -> Result<Json<Project>, (StatusCode, String)> {
    let mut project = project_visible_to(&state, &id, principal.as_ref())
        .ok_or((StatusCode::NOT_FOUND, "project not found".to_string()))?;
    let allowed = match principal.as_ref() {
        None => true,
        Some(p) => p.has_role(Role::Operator) || project.owner == p.id,
    };
    if !allowed {
        return Err((StatusCode::NOT_FOUND, "project not found".to_string()));
    }
    let member_id = payload
        .get("principal")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if member_id.is_empty() || member_id.len() > MAX_PRINCIPAL_ID_BYTES {
        return Err((
            StatusCode::BAD_REQUEST,
            "member principal must be a non-empty id".into(),
        ));
    }
    let role_name = payload
        .get("role")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    let role = Role::parse(role_name).ok_or((
        StatusCode::BAD_REQUEST,
        format!("unknown role `{role_name}`"),
    ))?;
    if !project.add_member(member_id.clone(), role) {
        return Err((
            StatusCode::BAD_REQUEST,
            "the project owner cannot be added as a member".into(),
        ));
    }
    state.projects.update(&project).map_err(store_error)?;
    state.record_audit(
        &audit_actor(principal.as_ref()),
        principal.as_ref().and_then(|p| p.org.as_deref()),
        audit_kinds::PROJECT_MEMBER_ADDED,
        None,
        None,
        Some(format!("project={id} member={member_id} role={role}")),
    );
    Ok(Json(project))
}

/// Remove a member from a project (Phase 16). The project owner or
/// an Operator+ principal may manage members; anyone else gets 404.
/// The owner cannot be removed (400); removing a non-member is 404.
async fn remove_project_member(
    State(state): State<AppState>,
    Path((id, member_id)): Path<(Uuid, String)>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<StatusCode, (StatusCode, String)> {
    let mut project = project_visible_to(&state, &id, principal.as_ref())
        .ok_or((StatusCode::NOT_FOUND, "project not found".to_string()))?;
    let allowed = match principal.as_ref() {
        None => true,
        Some(p) => p.has_role(Role::Operator) || project.owner == p.id,
    };
    if !allowed {
        return Err((StatusCode::NOT_FOUND, "project not found".to_string()));
    }
    if project.owner == member_id {
        return Err((
            StatusCode::BAD_REQUEST,
            "the project owner cannot be removed".into(),
        ));
    }
    if !project.remove_member(&member_id) {
        return Err((
            StatusCode::NOT_FOUND,
            "project member not found".to_string(),
        ));
    }
    state.projects.update(&project).map_err(store_error)?;
    state.record_audit(
        &audit_actor(principal.as_ref()),
        principal.as_ref().and_then(|p| p.org.as_deref()),
        audit_kinds::PROJECT_MEMBER_REMOVED,
        None,
        None,
        Some(format!("project={id} member={member_id}")),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Change a project's policy (Phase 19): its display name and its
/// quota limits. This is the general policy-change endpoint TODO 236
/// was waiting for — every authorization-policy mutation (membership
/// changes since Phase 16, policy changes here) is recorded as an
/// audit event with the acting principal and the before/after values.
/// Only the project owner or an Operator+ principal may change
/// policy; anyone else gets 404, so existence does not leak across
/// tenants. At least one field must be present, otherwise 400.
async fn update_project_policy(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
    Json(payload): Json<Value>,
) -> Result<Json<Project>, (StatusCode, String)> {
    let mut project = project_visible_to(&state, &id, principal.as_ref())
        .ok_or((StatusCode::NOT_FOUND, "project not found".to_string()))?;
    let allowed = match principal.as_ref() {
        None => true,
        Some(p) => p.has_role(Role::Operator) || project.owner == p.id,
    };
    if !allowed {
        return Err((StatusCode::NOT_FOUND, "project not found".to_string()));
    }
    let mut changes: Vec<String> = Vec::new();
    if let Some(name) = payload.get("name") {
        let name = name
            .as_str()
            .ok_or((StatusCode::BAD_REQUEST, "name must be a string".to_string()))?;
        let name = name.trim();
        if name.is_empty() || name.len() > MAX_PROJECT_NAME_LEN {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("name must be 1..={MAX_PROJECT_NAME_LEN} characters"),
            ));
        }
        if name != project.name {
            changes.push(format!("name: {} -> {name}", project.name));
            project.name = name.to_string();
        }
    }
    if let Some(limit) = payload.get("daily_execution_limit") {
        let limit = limit.as_u64().ok_or((
            StatusCode::BAD_REQUEST,
            "daily_execution_limit must be a non-negative integer".to_string(),
        ))?;
        if limit != project.daily_execution_limit {
            changes.push(format!(
                "daily_execution_limit: {} -> {limit}",
                project.daily_execution_limit
            ));
            project.daily_execution_limit = limit;
        }
    }
    if let Some(limit) = payload.get("storage_limit_bytes") {
        let limit = limit.as_u64().ok_or((
            StatusCode::BAD_REQUEST,
            "storage_limit_bytes must be a non-negative integer".to_string(),
        ))?;
        if limit != project.storage_limit_bytes {
            changes.push(format!(
                "storage_limit_bytes: {} -> {limit}",
                project.storage_limit_bytes
            ));
            project.storage_limit_bytes = limit;
        }
    }
    if changes.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "at least one policy field (name, daily_execution_limit, storage_limit_bytes) must change".to_string(),
        ));
    }
    state.projects.update(&project).map_err(store_error)?;
    state.record_audit(
        &audit_actor(principal.as_ref()),
        principal.as_ref().and_then(|p| p.org.as_deref()),
        audit_kinds::PROJECT_POLICY_CHANGED,
        None,
        None,
        Some(format!("project={id} {}", changes.join("; "))),
    );
    Ok(Json(project))
}

/// Today's usage vs limits for one project (Phase 16). Same
/// visibility as get: a principal that may not see the project gets
/// 404. Limits are `0` when unlimited.
async fn get_project_quota(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let project = project_visible_to(&state, &id, principal.as_ref())
        .ok_or((StatusCode::NOT_FOUND, "project not found".to_string()))?;
    let executions_today = state
        .quota_usage
        .project_count_today(&project.id.to_string());
    let storage_bytes_used = state.project_storage_usage_bytes(&project.id);
    Ok(Json(serde_json::json!({
        "project_id": project.id,
        "project": project.name,
        "executions_today": executions_today,
        "daily_execution_limit": project.daily_execution_limit,
        "storage_bytes_used": storage_bytes_used,
        "storage_limit_bytes": project.storage_limit_bytes,
    })))
}

/// Analyse an uploaded Parquet file (Phase 19, TODO 370): schema,
/// row counts and sample rows, without persisting anything. The body
/// is the raw file bytes (10 MB cap, matching the web UI); the
/// optional `X-Dataset-Name` header is echoed in the response. Not a
/// Parquet file (or a truncated/corrupt one) is 400; oversize is 413.
/// Analysis is read-only, so no role gate beyond authentication —
/// unlike artifact uploads, nothing is stored.
async fn analyze_dataset(
    State(_state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<crate::datasets::DatasetAnalysis>, (StatusCode, String)> {
    if body.len() > crate::datasets::MAX_DATASET_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "dataset exceeds the {} byte analysis cap",
                crate::datasets::MAX_DATASET_BYTES
            ),
        ));
    }
    let name = headers
        .get("X-Dataset-Name")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    crate::datasets::analyze_parquet(&body, name)
        .map(Json)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))
}

/// Create an agent session (Phase 14). The session starts empty; runs
/// happen through `POST /v1/agent/sessions/:id/run` (Phase 15), the
/// agent Rust API, or the CLI (`cortexenv agent session run`).
async fn create_agent_session(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<AgentSession>), (StatusCode, String)> {
    let title = payload
        .get("title")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    let owner = principal.as_ref().map(|principal| principal.id.clone());
    let session = AgentSession::new(owner, title);
    state
        .sessions
        .create(session.clone())
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    Ok((StatusCode::CREATED, Json(session)))
}

/// Import a full agent session (Phase 28, local/remote sync). The
/// session id and history are preserved so `cortexenv sync push` is
/// idempotent by id: re-importing an existing id is 409, never an
/// overwrite. Ownership is forced to the calling principal — an
/// import cannot forge another tenant's owner. In open mode (no auth
/// configured) the imported owner is kept as sent.
async fn import_agent_session(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
    Json(mut session): Json<AgentSession>,
) -> Result<(StatusCode, Json<AgentSession>), (StatusCode, String)> {
    if let Some(principal) = &principal {
        session.owner = Some(principal.id.clone());
    }
    if state.sessions.get(&session.id).is_some() {
        return Err((StatusCode::CONFLICT, "session already exists".to_string()));
    }
    state
        .sessions
        .create(session.clone())
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    Ok((StatusCode::CREATED, Json(session)))
}

/// List agent sessions, owner-scoped (Phase 14). Operators see every
/// session; other principals see only their own. In open mode (no auth
/// configured) everything is visible.
async fn list_agent_sessions(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
) -> Json<Vec<AgentSession>> {
    let owner = match principal.as_ref() {
        Some(principal) if principal.has_role(Role::Operator) => None,
        Some(principal) => Some(principal.id.clone()),
        None => None,
    };
    Json(state.sessions.list_for_owner(owner.as_deref()))
}

/// Get one agent session (Phase 14). A principal that may not see the
/// session gets 404, not 403, so existence does not leak across tenants.
async fn get_agent_session(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<Json<AgentSession>, (StatusCode, String)> {
    let session = state
        .sessions
        .get(&id)
        .ok_or((StatusCode::NOT_FOUND, "session not found".to_string()))?;
    let visible = principal
        .as_ref()
        .map(|principal| principal.can_see(session.owner.as_deref()))
        .unwrap_or(true);
    if !visible {
        return Err((StatusCode::NOT_FOUND, "session not found".to_string()));
    }
    Ok(Json(session))
}

/// Delete one agent session (Phase 14). Same visibility rule as get.
async fn delete_agent_session(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<StatusCode, (StatusCode, String)> {
    let session = state
        .sessions
        .get(&id)
        .ok_or((StatusCode::NOT_FOUND, "session not found".to_string()))?;
    let visible = principal
        .as_ref()
        .map(|principal| principal.can_see(session.owner.as_deref()))
        .unwrap_or(true);
    if !visible {
        return Err((StatusCode::NOT_FOUND, "session not found".to_string()));
    }
    state.sessions.delete(&id);
    Ok(StatusCode::NO_CONTENT)
}

/// Run one task inside an agent session (Phase 15).
///
/// The ReAct loop resumes the session's conversation history and tool
/// steps, then persists the updated session — including partial
/// progress when the run fails. The same visibility rule as get: a
/// principal that may not see the session gets 404, not 403.
///
/// - 400: the task is empty or larger than 16 KiB.
/// - 404: unknown session, or another principal's session.
/// - 422: the run failed (budget exhausted, model/tool error). The
///   session was still persisted with `Failed` status and the new
///   messages/steps, so it can be resumed again.
/// - 503: no LLM is configured from the environment
///   (`CORTEXENV_LLM_*`); session CRUD is unaffected.
///
/// Executions inside a run are bounded by the agent budgets, not the
/// durable daily quota, and run through the same sandboxed runtime as
/// the CLI. The run itself is audit-logged.
async fn run_agent_session(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let session = state
        .sessions
        .get(&id)
        .ok_or((StatusCode::NOT_FOUND, "session not found".to_string()))?;
    let visible = principal
        .as_ref()
        .map(|principal| principal.can_see(session.owner.as_deref()))
        .unwrap_or(true);
    if !visible {
        return Err((StatusCode::NOT_FOUND, "session not found".to_string()));
    }
    let task = payload
        .get("task")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if task.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "task must not be empty".to_string(),
        ));
    }
    if task.len() > 16 * 1024 {
        return Err((StatusCode::BAD_REQUEST, "task exceeds 16 KiB".to_string()));
    }
    let runner = state.session_runner.clone().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "agent LLM is not configured (CORTEXENV_LLM_*)".to_string(),
    ))?;
    let outcome = runner
        .run(&*state.sessions, id, &task)
        .await
        .map_err(|error| match error {
            SessionRunError::NotFound => (StatusCode::NOT_FOUND, "session not found".to_string()),
            SessionRunError::Store(message) => (StatusCode::INTERNAL_SERVER_ERROR, message),
            SessionRunError::React(error) => (StatusCode::UNPROCESSABLE_ENTITY, error.to_string()),
        })?;
    let session = state.sessions.get(&id).ok_or((
        StatusCode::INTERNAL_SERVER_ERROR,
        "session disappeared after run".to_string(),
    ))?;
    state.record_audit(
        principal
            .as_ref()
            .map(|principal| principal.id.as_str())
            .unwrap_or("anonymous"),
        principal
            .as_ref()
            .and_then(|principal| principal.org.as_deref()),
        audit_kinds::AGENT_SESSION_RUN,
        Some(id),
        None,
        Some(format!(
            "iterations={} model_calls={} tokens_estimated={} partial={}",
            outcome.iterations, outcome.model_calls, outcome.tokens_estimated, outcome.partial
        )),
    );
    Ok(Json(serde_json::json!({
        "session": session,
        "answer": outcome.answer,
        "iterations": outcome.iterations,
        "repairs": outcome.repairs,
        "model_calls": outcome.model_calls,
        "tokens_estimated": outcome.tokens_estimated,
        "partial": outcome.partial,
        "is_final": outcome.is_final(),
    })))
}

async fn execute(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
    Json(payload): Json<Value>,
) -> Result<Json<ExecutionResult>, (StatusCode, String)> {
    let request = parse_execution_request(payload.clone())?;
    // OTel: exported when CORTEXENV_OTLP_ENDPOINT is set (see otel.rs);
    // otherwise this span only feeds the JSON logs. `enter()` (not
    // `entered()`) keeps the handler future `Send` for axum, matching
    // the `trace_requests` middleware.
    let execute_span = tracing::info_span!(
        "execute.sync",
        job_id = %request.id,
        language = %request.language,
        principal = principal.as_ref().map(|p| p.id.as_str()).unwrap_or("anonymous"),
    );
    let _execute_span_guard = execute_span.enter();
    // Phase 16: a `project_id` in the payload runs the job under that
    // project (membership-checked, 404 when invisible) and counts it
    // against the project's daily execution limit (429 when exceeded).
    let project = resolve_execution_project(&state, &payload, principal.as_ref())?;
    match &project {
        Some(project) => state.check_daily_quota_for_project(principal.as_ref(), project)?,
        None => state.check_daily_quota(principal.as_ref())?,
    };
    let _principal_permit = acquire_principal_execution_slot(&state, principal.as_ref())?;
    let _permit = acquire_execution_slot(&state)?;
    state.metrics.record_started();
    let started = Instant::now();
    let request_id = request.id;
    // Artifact collection for synchronous executions needs a durable store
    // to keep the bytes; without one the artifact requests are skipped and
    // the manifest stays empty.
    let staging = if !request.artifacts.is_empty() && state.jobs.dir().is_some() {
        Some(std::env::temp_dir().join(format!("cortexenv-sync-staging-{request_id}")))
    } else {
        None
    };
    let mut result = state
        .runtime
        .execute_with_artifact_dir(request, staging.as_deref())
        .await
        .map_err(|error| {
            tracing::warn!(request_id = %request_id, error = %crate::redact::redact_secrets(&error.to_string()), "sandbox execution failed");
            client_safe_error(&error)
        });
    // Phase 27: opt-in guest-output redaction before return/persist.
    if let Ok(result) = &mut result {
        state.maybe_redact_result(result);
    }
    if let Ok(result) = &mut result {
        if let Some(staging) = staging {
            for entry in &mut result.artifacts {
                if let Ok(bytes) = std::fs::read(staging.join(&entry.sha256)) {
                    let bytes = state.maybe_redact_artifact(bytes);
                    // Phase 16: a runtime-collected artifact that would
                    // push the project past its storage limit is not
                    // stored (the execution itself still succeeds; the
                    // manifest entry stays, as it does without a durable
                    // store at all).
                    if let Some(project) = &project {
                        if let Err(reason) =
                            state.check_project_storage(project, bytes.len() as u64)
                        {
                            tracing::warn!(request_id = %request_id, project_id = %project.id, %reason, "skipping artifact over the project storage limit");
                            continue;
                        }
                    }
                    if let Ok(meta) = state.jobs.store_artifact(
                        &bytes,
                        &entry.media_type,
                        principal.as_ref().map(|p| p.id.clone()),
                        None,
                        project.as_ref().map(|project| project.id),
                        configured_artifact_ttl_days(),
                    ) {
                        // Phase 27: manifest names what was stored.
                        entry.sha256 = meta.sha256;
                        entry.size_bytes = meta.size_bytes;
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&staging);
        }
    }
    match &result {
        Ok(result) => {
            state.metrics.record_result(result);
            state.record_audit(
                &audit_actor(principal.as_ref()),
                principal.as_ref().and_then(|p| p.org.as_deref()),
                audit_kinds::EXECUTION_COMPLETED,
                Some(request_id),
                None,
                Some(format!(
                    "exit_code={:?} duration_ms={}",
                    result.exit_code, result.duration_ms
                )),
            );
        }
        Err(_) => {
            state.metrics.record_failure();
            state
                .metrics
                .execution_duration_ms_sum
                .fetch_add(started.elapsed().as_millis() as u64, Ordering::Relaxed);
            state
                .metrics
                .execution_duration_ms_count
                .fetch_add(1, Ordering::Relaxed);
            state.record_audit(
                &audit_actor(principal.as_ref()),
                principal.as_ref().and_then(|p| p.org.as_deref()),
                audit_kinds::EXECUTION_FAILED,
                Some(request_id),
                None,
                None,
            );
        }
    }
    result.map(Json)
}
async fn execute_async(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<Value>,
) -> Result<(StatusCode, Json<Uuid>), (StatusCode, String)> {
    let request = parse_execution_request(payload.clone())?;
    request
        .validate()
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    // OTel: exported when CORTEXENV_OTLP_ENDPOINT is set (see otel.rs).
    // `enter()` (not `entered()`) keeps the handler future `Send`.
    let execute_span = tracing::info_span!(
        "execute.async",
        job_id = %request.id,
        language = %request.language,
        principal = principal.as_ref().map(|p| p.id.as_str()).unwrap_or("anonymous"),
    );
    let _execute_span_guard = execute_span.enter();
    if state.queue_closed.load(Ordering::Relaxed) {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "server is shutting down".into(),
        ));
    }
    let owner = principal.as_ref().map(|principal| principal.id.clone());
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .filter(|key| !key.trim().is_empty())
        .map(str::to_string);
    if let Some(key) = &idempotency_key {
        if let Some((job_id, same)) = state.jobs.idempotency_lookup(key, &request) {
            if same {
                return Ok((StatusCode::ACCEPTED, Json(job_id)));
            }
            return Err((
                StatusCode::CONFLICT,
                "idempotency key already used with a different request".into(),
            ));
        }
    }
    // Durable daily quota (Phase 14). Checked after the idempotency
    // lookup so a replayed key returns the same job without consuming
    // another unit of quota.
    // Phase 16: a `project_id` in the payload runs the job under that
    // project (membership-checked, 404 when invisible) and counts it
    // against the project's daily execution limit (429 when exceeded).
    let project = resolve_execution_project(&state, &payload, principal.as_ref())?;
    match &project {
        Some(project) => state.check_daily_quota_for_project(principal.as_ref(), project)?,
        None => state.check_daily_quota(principal.as_ref())?,
    };
    // External-worker backpressure (Phase 29): reject before
    // inserting when the store already holds a full queue. With
    // Redis (Phase 30) the list depth is the queue depth; an
    // unreachable Redis fails closed with 503.
    if state.external_workers.load(Ordering::Relaxed) {
        let depth = match &state.redis_queue {
            Some(queue) => match queue.lock().unwrap().depth() {
                Ok(depth) => depth,
                Err(error) => {
                    return Err((
                        StatusCode::SERVICE_UNAVAILABLE,
                        format!("job queue unavailable: {error}"),
                    ));
                }
            },
            None => state.jobs.queued_count(),
        };
        if depth >= state.queue_capacity {
            state.metrics.record_queue_rejected();
            return Err((StatusCode::SERVICE_UNAVAILABLE, "job queue is full".into()));
        }
    }
    let principal_permit = acquire_principal_execution_slot(&state, principal.as_ref())?;
    let id = request.id;
    let mut record =
        JobRecord::new_queued(id, owner.clone(), request.clone(), idempotency_key.clone());
    record.project_id = project.as_ref().map(|project| project.id);
    record.region = Some(state.region.as_ref().clone());
    match state.jobs.insert_queued(record) {
        Ok(true) => {}
        Ok(false) => {
            return if state.jobs.get_for_owner(&id, owner.as_deref()).is_some() {
                Err((StatusCode::CONFLICT, "execution ID already exists".into()))
            } else {
                Err((StatusCode::NOT_FOUND, "execution not found".into()))
            };
        }
        Err(error) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("job store error: {error}"),
            ));
        }
    }
    if let Some(key) = &idempotency_key {
        let _ = state.jobs.idempotency_record(key, id, &request);
    }
    // The principal permit is held until the worker finishes the job.
    if let Some(permit) = principal_permit {
        state.held_permits.insert(id, permit);
    }
    // External-worker mode (Phase 29): workers poll the store, so
    // there is no channel send; backpressure counts queued jobs in
    // the store against the same capacity. With Redis (Phase 30)
    // the job id is pushed for workers to claim; an enqueue failure
    // fails the job closed instead of stranding it queued forever.
    if state.external_workers.load(Ordering::Relaxed) {
        if let Some(queue) = &state.redis_queue {
            if let Err(error) = queue.lock().unwrap().enqueue(&id) {
                let _ = state.jobs.transition(
                    &id,
                    JobState::Failed,
                    None,
                    Some(format!("job queue unavailable: {error}")),
                );
                state.held_permits.remove(&id);
                return Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("job queue unavailable: {error}"),
                ));
            }
        }
        state.record_audit(
            &audit_actor(principal.as_ref()),
            principal.as_ref().and_then(|p| p.org.as_deref()),
            audit_kinds::EXECUTION_SUBMITTED,
            Some(id),
            None,
            Some(format!(
                "language={} external_workers=true",
                request.language
            )),
        );
        return Ok((StatusCode::ACCEPTED, Json(id)));
    }
    // Bounded queue: a full queue fails fast with 503 instead of growing
    // without bound.
    state.queue_depth.fetch_add(1, Ordering::Relaxed);
    match state.job_tx.try_send(id) {
        Ok(()) => {
            state.record_audit(
                &audit_actor(principal.as_ref()),
                principal.as_ref().and_then(|p| p.org.as_deref()),
                audit_kinds::EXECUTION_SUBMITTED,
                Some(id),
                None,
                Some(match &project {
                    Some(project) => {
                        format!("language={} project={}", request.language, project.id)
                    }
                    None => format!("language={}", request.language),
                }),
            );
            Ok((StatusCode::ACCEPTED, Json(id)))
        }
        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
            state.queue_depth.fetch_sub(1, Ordering::Relaxed);
            state.held_permits.remove(&id);
            state.metrics.record_queue_rejected();
            Err((StatusCode::SERVICE_UNAVAILABLE, "job queue is full".into()))
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
            state.queue_depth.fetch_sub(1, Ordering::Relaxed);
            state.held_permits.remove(&id);
            Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "job queue is unavailable".into(),
            ))
        }
    }
}

fn parse_execution_request(payload: Value) -> Result<ExecutionRequest, (StatusCode, String)> {
    if payload.get("schema_version").is_some() {
        let request: ExecutionRequestV1 = serde_json::from_value(payload).map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid request: could not decode API v1 contract: {error}"),
            )
        })?;
        request
            .into_execution_request()
            .map_err(|error| match error {
                SandboxError::UnsupportedFeature(feature) => (
                    StatusCode::BAD_REQUEST,
                    format!("unsupported request feature: {feature}"),
                ),
                error => (StatusCode::BAD_REQUEST, format!("invalid request: {error}")),
            })
    } else {
        const VERSIONED_ONLY_FIELDS: [&str; 7] = [
            "runtime",
            "runtime_version",
            "mode",
            "entrypoint",
            "workspace",
            "resources",
            "target",
        ];
        if let Some(field) = VERSIONED_ONLY_FIELDS
            .iter()
            .find(|field| payload.get(**field).is_some())
        {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("versioned field `{field}` requires schema_version: v1"),
            ));
        }
        let request: ExecutionRequest = serde_json::from_value(payload).map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid request: could not decode legacy contract: {error}"),
            )
        })?;
        request
            .validate()
            .map_err(|error| (StatusCode::BAD_REQUEST, format!("invalid request: {error}")))?;
        Ok(request)
    }
}

fn client_safe_error(error: &SandboxError) -> (StatusCode, String) {
    match error {
        SandboxError::InvalidRequest(message) => (
            StatusCode::BAD_REQUEST,
            format!("invalid request: {message}"),
        ),
        SandboxError::UnsupportedLanguage(language) => (
            StatusCode::BAD_REQUEST,
            format!("unsupported language: {language}"),
        ),
        SandboxError::UnsupportedFeature(feature) => (
            StatusCode::BAD_REQUEST,
            format!("unsupported request feature: {feature}"),
        ),
        SandboxError::ResourceLimit(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "resource limits could not be applied".into(),
        ),
        SandboxError::Timeout => (StatusCode::REQUEST_TIMEOUT, "execution timed out".into()),
        SandboxError::Runtime(_) => (
            StatusCode::BAD_REQUEST,
            "the program could not be compiled or executed".into(),
        ),
        SandboxError::Isolation | SandboxError::Internal => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "execution failed due to a server error".into(),
        ),
    }
}

fn acquire_execution_slot(state: &AppState) -> Result<OwnedSemaphorePermit, (StatusCode, String)> {
    state
        .execution_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "execution capacity is full".into(),
            )
        })
}

fn acquire_principal_execution_slot(
    state: &AppState,
    principal: Option<&Principal>,
) -> Result<Option<PrincipalExecutionPermit>, (StatusCode, String)> {
    principal
        .map(|principal| {
            state
                .principal_execution_quota
                .acquire(&principal.id, principal.org.as_deref())
        })
        .transpose()
}

async fn get_execution(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<Json<JobStatus>, StatusCode> {
    job_visible_to(&state, &id, principal.as_ref())
        .map(|record| Json(job_status(&record)))
        .ok_or(StatusCode::NOT_FOUND)
}

/// Paginated execution history (newest first, owner-scoped).
#[derive(Debug, Deserialize)]
struct ListQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}

#[derive(Debug, Serialize)]
struct ListResponse {
    jobs: Vec<JobRecord>,
    next_cursor: Option<String>,
}

async fn list_executions(
    State(state): State<AppState>,
    Query(query): Query<ListQuery>,
    Extension(principal): Extension<Option<Principal>>,
) -> Json<ListResponse> {
    // Operators (and above) list every job; other principals list only
    // their own.
    let owner = match principal.as_ref() {
        Some(p) if p.has_role(Role::Operator) => None,
        Some(p) => Some(p.id.as_str()),
        None => None,
    };
    let (jobs, next_cursor) =
        state
            .jobs
            .list(owner, query.limit.unwrap_or(20), query.cursor.as_deref());
    Json(ListResponse { jobs, next_cursor })
}

async fn cancel_execution(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<Json<JobRecord>, (StatusCode, String)> {
    let Some(record) = job_visible_to(&state, &id, principal.as_ref()) else {
        return Err((StatusCode::NOT_FOUND, "execution not found".into()));
    };
    match record.state {
        JobState::Queued | JobState::Starting => {
            state.jobs.request_cancel(&id).map_err(store_error)?;
            match state.jobs.transition(
                &id,
                JobState::Cancelled,
                None,
                Some("execution was cancelled".into()),
            ) {
                Ok(record) => {
                    state.held_permits.remove(&id);
                    state.metrics.record_cancelled();
                    state.record_audit(
                        &audit_actor(principal.as_ref()),
                        principal.as_ref().and_then(|p| p.org.as_deref()),
                        audit_kinds::EXECUTION_CANCELLED,
                        Some(id),
                        None,
                        None,
                    );
                    Ok(Json(record))
                }
                Err(error) => Err(store_error(error)),
            }
        }
        JobState::Running => {
            state.jobs.request_cancel(&id).map_err(store_error)?;
            if let Some(handle) = state.running.get(&id) {
                handle.abort();
            }
            // The worker finalizes the record to Cancelled when the aborted
            // task unwinds; return the current record.
            Ok(Json(state.jobs.get(&id).ok_or((
                StatusCode::NOT_FOUND,
                "execution not found".into(),
            ))?))
        }
        _ => Err((
            StatusCode::CONFLICT,
            format!(
                "cannot cancel a {} job",
                format!("{:?}", record.state).to_lowercase()
            ),
        )),
    }
}

async fn delete_execution(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
    headers: axum::http::HeaderMap,
) -> Result<StatusCode, (StatusCode, String)> {
    // Deleting someone else's job requires the Administrator role.
    let visible = job_visible_to(&state, &id, principal.as_ref());
    let Some(record) = visible else {
        return Err((StatusCode::NOT_FOUND, "execution not found".into()));
    };
    let is_owner = record.owner.as_deref() == principal.as_ref().map(|p| p.id.as_str());
    let is_admin = principal
        .as_ref()
        .is_some_and(|p| p.has_role(Role::Administrator));
    if !is_owner && !is_admin {
        return Err((
            StatusCode::FORBIDDEN,
            "cannot delete another principal's job".into(),
        ));
    }
    // Approval gate (Phase 9): when CORTEXENV_REQUIRE_DELETE_APPROVAL
    // is set, deleting a job consumes a single-use approved approval
    // for `delete_job` on this job id. Unapproved deletes are blocked
    // and audit-logged.
    if state.require_delete_approval.load(Ordering::Relaxed) {
        let approval_id = headers
            .get("x-approval-id")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| Uuid::parse_str(value).ok());
        let usable = approval_id.is_some_and(|approval| {
            state
                .approvals
                .take(&approval, DestructiveAction::DeleteJob, Some(id))
                .is_ok()
        });
        if !usable {
            state.metrics.record_approval_blocked();
            state.record_audit(
                &audit_actor(principal.as_ref()),
                principal.as_ref().and_then(|p| p.org.as_deref()),
                audit_kinds::APPROVAL_BLOCKED,
                Some(id),
                None,
                Some("delete_job requires an approved approval (X-Approval-Id)".into()),
            );
            return Err((
                StatusCode::FORBIDDEN,
                "deleting a job requires an approved approval (X-Approval-Id)".into(),
            ));
        }
    }
    match state.jobs.delete(&id) {
        Ok(()) => {
            state.record_audit(
                &audit_actor(principal.as_ref()),
                principal.as_ref().and_then(|p| p.org.as_deref()),
                audit_kinds::EXECUTION_DELETED,
                Some(id),
                None,
                None,
            );
            Ok(StatusCode::NO_CONTENT)
        }
        Err(StoreError::IllegalTransition { .. }) => Err((
            StatusCode::CONFLICT,
            "only terminal jobs can be deleted".into(),
        )),
        Err(error) => Err(store_error(error)),
    }
}

fn store_error(error: StoreError) -> (StatusCode, String) {
    match error {
        StoreError::NotFound => (StatusCode::NOT_FOUND, "execution not found".into()),
        StoreError::AlreadyExists => (StatusCode::CONFLICT, "execution ID already exists".into()),
        StoreError::IllegalTransition { from, to } => (
            StatusCode::CONFLICT,
            format!("illegal job transition {from:?} -> {to:?}"),
        ),
        StoreError::Io(message) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("job store error: {message}"),
        ),
    }
}

/// Load a job record visible to the principal: operators (and above) see
/// every job; other principals see only their own.
fn job_visible_to(state: &AppState, id: &Uuid, principal: Option<&Principal>) -> Option<JobRecord> {
    match principal {
        Some(p) if p.has_role(Role::Operator) => state.jobs.get(id),
        Some(p) => state.jobs.get_for_owner(id, Some(&p.id)),
        None => state.jobs.get_for_owner(id, None),
    }
}

/// Actor id for audit events.
fn audit_actor(principal: Option<&Principal>) -> String {
    principal
        .map(|p| p.id.clone())
        .unwrap_or_else(|| "anonymous".into())
}

/// Paginated audit log (Administrator only).
#[derive(Debug, Deserialize)]
struct AuditQuery {
    limit: Option<usize>,
    cursor: Option<u64>,
}

#[derive(Debug, Serialize)]
struct AuditListResponse {
    events: Vec<crate::audit::AuditEvent>,
    next_cursor: Option<u64>,
}

async fn list_audit(
    State(state): State<AppState>,
    Query(query): Query<AuditQuery>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<Json<AuditListResponse>, StatusCode> {
    if !principal
        .as_ref()
        .is_some_and(|p| p.has_role(Role::Administrator))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let (events, next_cursor) = state.audit.read(query.limit.unwrap_or(20), query.cursor);
    Ok(Json(AuditListResponse {
        events,
        next_cursor,
    }))
}

/// Request approval for a destructive action (Phase 9).
#[derive(Debug, Deserialize)]
struct CreateApprovalRequest {
    action: DestructiveAction,
    #[serde(default)]
    job_id: Option<Uuid>,
    target: String,
    reason: String,
    #[serde(default)]
    expires_in_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
struct ApprovalListResponse {
    approvals: Vec<ApprovalRecord>,
}

async fn create_approval(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
    Json(body): Json<CreateApprovalRequest>,
) -> Result<(StatusCode, Json<ApprovalRecord>), (StatusCode, String)> {
    if body.target.trim().is_empty() || body.reason.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "approval target and reason are required".into(),
        ));
    }
    let record = state.approvals.request(
        &audit_actor(principal.as_ref()),
        body.action,
        body.job_id,
        body.target,
        body.reason,
        body.expires_in_secs,
    );
    state.metrics.record_approval_requested();
    state.record_audit(
        &audit_actor(principal.as_ref()),
        principal.as_ref().and_then(|p| p.org.as_deref()),
        audit_kinds::APPROVAL_REQUESTED,
        body.job_id,
        None,
        Some(format!("action={} id={}", record.action, record.id)),
    );
    Ok((StatusCode::CREATED, Json(record)))
}

/// One approval record visible to the principal: operators (and above)
/// see every record; other principals see only their own requests.
/// Without authentication configured, every record is visible.
fn approval_visible_to(
    state: &AppState,
    id: &Uuid,
    principal: Option<&Principal>,
) -> Option<ApprovalRecord> {
    let record = state.approvals.get(id)?;
    match principal {
        Some(p) if p.has_role(Role::Operator) => Some(record),
        Some(p) => (record.requested_by == p.id).then_some(record),
        None => Some(record),
    }
}

async fn list_approvals(
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
) -> Json<ApprovalListResponse> {
    let approvals = state
        .approvals
        .list()
        .into_iter()
        .filter(|record| match principal.as_ref() {
            Some(p) if p.has_role(Role::Operator) => true,
            Some(p) => record.requested_by == p.id,
            None => true,
        })
        .collect();
    Json(ApprovalListResponse { approvals })
}

async fn get_approval(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<Json<ApprovalRecord>, StatusCode> {
    approval_visible_to(&state, &id, principal.as_ref())
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn decide_approval(
    state: &AppState,
    principal: Option<&Principal>,
    id: Uuid,
    approve: bool,
) -> Result<Json<ApprovalRecord>, (StatusCode, String)> {
    let Some(record) = approval_visible_to(state, &id, principal) else {
        return Err((StatusCode::NOT_FOUND, "approval not found".into()));
    };
    match state
        .approvals
        .decide(&id, approve, &audit_actor(principal))
    {
        Ok(decided) => {
            state.record_audit(
                &audit_actor(principal),
                principal.and_then(|p| p.org.as_deref()),
                audit_kinds::APPROVAL_DECIDED,
                record.job_id,
                None,
                Some(format!(
                    "action={} id={} decision={}",
                    record.action,
                    id,
                    if approve { "approved" } else { "denied" }
                )),
            );
            Ok(Json(decided))
        }
        Err(error) => Err((StatusCode::CONFLICT, error.to_string())),
    }
}

async fn approve_approval(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<Json<ApprovalRecord>, (StatusCode, String)> {
    decide_approval(&state, principal.as_ref(), id, true).await
}

async fn deny_approval(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<Json<ApprovalRecord>, (StatusCode, String)> {
    decide_approval(&state, principal.as_ref(), id, false).await
}

/// Upload an artifact for a job (raw bytes; `X-Artifact-Name` is the
/// workspace-relative path, `Content-Type` the media type).
async fn upload_artifact(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Extension(principal): Extension<Option<Principal>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<
    (
        StatusCode,
        Json<sandbox_common::contract::ArtifactManifestEntry>,
    ),
    (StatusCode, String),
> {
    // Artifact uploads require the Developer role and a job the principal
    // owns (or Operator+ for any job).
    if principal
        .as_ref()
        .is_some_and(|p| !p.has_role(Role::Developer))
    {
        return Err((
            StatusCode::FORBIDDEN,
            "artifact uploads require the developer role".into(),
        ));
    }
    let Some(job) = job_visible_to(&state, &id, principal.as_ref()) else {
        return Err((StatusCode::NOT_FOUND, "execution not found".into()));
    };
    let name = headers
        .get("x-artifact-name")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("artifact.bin")
        .to_string();
    let media_type = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let request = sandbox_common::contract::ArtifactRequest {
        path: name,
        media_type: media_type.clone(),
    };
    request
        .validate()
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    // Phase 16: an upload onto a job that ran under a project counts
    // against that project's storage limit (413 when it would exceed
    // it) and is attributed to the project.
    let project = job
        .project_id
        .and_then(|project_id| state.projects.get(&project_id));
    if let Some(project) = &project {
        if let Err(reason) = state.check_project_storage(project, body.len() as u64) {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, reason));
        }
    }
    let meta = state
        .jobs
        .store_artifact(
            &body,
            &media_type,
            job.owner.clone(),
            Some(id),
            project.as_ref().map(|project| project.id),
            configured_artifact_ttl_days(),
        )
        .map_err(store_error)?;
    state.record_audit(
        &audit_actor(principal.as_ref()),
        principal.as_ref().and_then(|p| p.org.as_deref()),
        audit_kinds::ARTIFACT_UPLOADED,
        Some(id),
        Some(&meta.sha256),
        Some(format!("{} bytes, {}", meta.size_bytes, meta.media_type)),
    );
    state.metrics.record_artifact_uploaded();
    Ok((
        StatusCode::CREATED,
        Json(sandbox_common::contract::ArtifactManifestEntry {
            path: request.path,
            media_type,
            size_bytes: meta.size_bytes,
            sha256: meta.sha256,
        }),
    ))
}

/// Download an artifact by SHA-256 (owner-checked).
async fn download_artifact(
    State(state): State<AppState>,
    Path(sha256): Path<String>,
    Extension(principal): Extension<Option<Principal>>,
) -> Result<
    (
        StatusCode,
        [(axum::http::HeaderName, String); 2],
        axum::body::Bytes,
    ),
    StatusCode,
> {
    // Operators (and above) may download any artifact; others only their own.
    let owner = match principal.as_ref() {
        Some(p) if p.has_role(Role::Operator) => None,
        Some(p) => Some(p.id.as_str()),
        None => None,
    };
    let Some((meta, bytes)) = state.jobs.get_artifact(&sha256, owner) else {
        return Err(StatusCode::NOT_FOUND);
    };
    state.record_audit(
        &audit_actor(principal.as_ref()),
        principal.as_ref().and_then(|p| p.org.as_deref()),
        audit_kinds::ARTIFACT_DOWNLOADED,
        meta.job_id,
        Some(&meta.sha256),
        None,
    );
    state.metrics.record_artifact_downloaded();
    Ok((
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, meta.media_type.clone()),
            (
                axum::http::header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", meta.sha256),
            ),
        ],
        axum::body::Bytes::from(bytes),
    ))
}

#[derive(Debug, Deserialize)]
struct StreamQuery {
    id: Uuid,
    /// Optional credential for browser WebSocket upgrades, which cannot
    /// send custom headers (Phase 18). Validated by the `authenticate`
    /// middleware through the same API-key/JWT path as header auth; the
    /// handler itself never reads it, and it is never logged.
    #[serde(default)]
    token: Option<String>,
}

async fn stream(
    ws: WebSocketUpgrade,
    Query(query): Query<StreamQuery>,
    State(state): State<AppState>,
    Extension(principal): Extension<Option<Principal>>,
) -> impl axum::response::IntoResponse {
    // `query.token` is intentionally unused here: authentication already
    // happened in the middleware, which set `principal` from the header
    // credential or the query token. The field exists only so the query
    // string parses (and so the token is never mistaken for a job id).
    let _ = &query.token;
    let owner = principal.as_ref().map(|p| p.id.clone());
    if job_visible_to(&state, &query.id, principal.as_ref()).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    ws.on_upgrade(move |socket| stream_execution(socket, state, query.id, owner))
}

async fn stream_execution(mut socket: WebSocket, state: AppState, id: Uuid, owner: Option<String>) {
    loop {
        let Some(record) = state.jobs.get_for_owner(&id, owner.as_deref()) else {
            let _ = socket
                .send(Message::Text(
                    r#"{"status":"not_found"}"#.to_string().into(),
                ))
                .await;
            let _ = socket.close().await;
            return;
        };
        let status = job_status(&record);
        let terminal = record.is_terminal();
        let payload = match serde_json::to_string(&status) {
            Ok(payload) => payload,
            Err(_) => return,
        };
        if socket.send(Message::Text(payload.into())).await.is_err() {
            return;
        }
        if terminal {
            let _ = socket.close().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_route_returns_request_id() {
        let app = router(Arc::new(Runtime::default()));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().contains_key(REQUEST_ID_HEADER));
    }

    #[tokio::test]
    async fn cors_grants_tauri_origins_only() {
        // Phase 30 desktop: Tauri webview origins get a CORS grant
        // (incl. preflight without auth); other origins get none.
        let app = router(Arc::new(Runtime::default()));
        let preflight = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("OPTIONS")
                    .uri("/v1/execute")
                    .header("origin", "tauri://localhost")
                    .header("access-control-request-method", "POST")
                    .header("access-control-request-headers", "x-api-key, content-type")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(preflight.status(), StatusCode::OK);
        assert_eq!(
            preflight
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            "tauri://localhost"
        );
        let foreign = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .header("origin", "https://evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            !foreign
                .headers()
                .contains_key("access-control-allow-origin"),
            "non-Tauri origins must not receive a CORS grant"
        );
    }

    #[tokio::test]
    async fn global_rate_limiter_allows_ten_requests_per_second() {
        // Phase 17 regression test. The global governor is burst 20,
        // sustained 10 req/s. The old config `.per_second(10)` was
        // really 1 req / 10 s (tower_governor 0.4.3's `per_second(n)`
        // sets a *period* of n seconds), so a burst drained the bucket
        // and nothing refilled for 10 s. This test discriminates the
        // two configs: after exhausting the burst, 1.1 s must refill
        // ~11 tokens (10 req/s) — with the old config it refills none.
        let app = router(Arc::new(Runtime::default()));
        let health = || {
            app.clone().oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
        };
        let mut ok = 0;
        let mut limited = 0;
        for _ in 0..30 {
            match health().await.unwrap().status() {
                StatusCode::OK => ok += 1,
                StatusCode::TOO_MANY_REQUESTS => limited += 1,
                other => panic!("unexpected /health status {other}"),
            }
        }
        // Burst is 20: a 30-request burst must exhaust it and 429.
        assert!(
            limited >= 3,
            "burst of 30 must hit the limiter: ok={ok} limited={limited}"
        );
        assert!(
            ok >= 15,
            "burst of 20 must be honoured: ok={ok} limited={limited}"
        );
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let mut refilled = 0;
        for _ in 0..10 {
            if health().await.unwrap().status() == StatusCode::OK {
                refilled += 1;
            }
        }
        assert_eq!(
            refilled, 10,
            "10 req/s must refill ~11 tokens in 1.1 s (old 1 req / 10 s config refills 0)"
        );
    }

    #[test]
    fn metrics_render_includes_phase7_counters() {
        // New Phase 7 counters start at zero and render in Prometheus
        // format; exercise every record path and check the values move.
        let metrics = ApiMetrics::default();
        let rendered = metrics.render();
        for name in [
            "cortexenv_artifacts_uploaded_total",
            "cortexenv_artifacts_downloaded_total",
            "cortexenv_audit_events_total",
            "cortexenv_auth_failures_total",
            "cortexenv_executions_resource_killed_total",
            "cortexenv_retention_jobs_deleted_total",
            "cortexenv_retention_artifacts_deleted_total",
            "cortexenv_cold_start_ms",
        ] {
            assert!(rendered.contains(name), "missing metric {name}");
            assert!(
                rendered.contains(&format!("{name} 0")),
                "metric {name} should start at 0"
            );
        }
        metrics.record_artifact_uploaded();
        metrics.record_artifact_uploaded();
        metrics.record_artifact_downloaded();
        metrics.record_audit_event();
        metrics.record_auth_failure();
        metrics.record_retention_swept(3, 2);
        metrics.set_cold_start_ms(42);
        let rendered = metrics.render();
        assert!(rendered.contains("cortexenv_artifacts_uploaded_total 2"));
        assert!(rendered.contains("cortexenv_artifacts_downloaded_total 1"));
        assert!(rendered.contains("cortexenv_audit_events_total 1"));
        assert!(rendered.contains("cortexenv_auth_failures_total 1"));
        assert!(rendered.contains("cortexenv_retention_jobs_deleted_total 3"));
        assert!(rendered.contains("cortexenv_retention_artifacts_deleted_total 2"));
        assert!(rendered.contains("cortexenv_cold_start_ms 42"));
    }

    #[test]
    fn timed_out_executions_count_as_resource_kills() {
        // The deadline kill path is the resource-kill signal: a timed-out
        // result must increment both the timeout and the kill counters.
        let metrics = ApiMetrics::default();
        let mut result = sandbox_common::ExecutionResult {
            id: Uuid::new_v4(),
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: true,
            duration_ms: 1,
            completed_at: chrono::Utc::now(),
            artifacts: Vec::new(),
        };
        metrics.record_result(&result);
        let rendered = metrics.render();
        assert!(rendered.contains("cortexenv_executions_timed_out_total 1"));
        assert!(rendered.contains("cortexenv_executions_resource_killed_total 1"));
        result.timed_out = false;
        metrics.record_result(&result);
        let rendered = metrics.render();
        assert!(rendered.contains("cortexenv_executions_completed_total 1"));
        assert!(rendered.contains("cortexenv_executions_resource_killed_total 1"));
    }

    #[test]
    fn nonzero_exit_counts_as_failed_not_completed() {
        // Phase 17: a non-zero exit is a failed execution. The
        // counters must agree with the job state (Failed), not count
        // the run as completed.
        let metrics = ApiMetrics::default();
        let result = sandbox_common::ExecutionResult {
            id: Uuid::new_v4(),
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "Traceback (most recent call last):\nRuntimeError: boom\n".into(),
            timed_out: false,
            duration_ms: 3,
            completed_at: chrono::Utc::now(),
            artifacts: Vec::new(),
        };
        metrics.record_result(&result);
        let rendered = metrics.render();
        assert!(rendered.contains("cortexenv_executions_failed_total 1"));
        assert!(rendered.contains("cortexenv_executions_completed_total 0"));
        // Exit 0 still counts as completed.
        let mut ok = result.clone();
        ok.exit_code = Some(0);
        metrics.record_result(&ok);
        let rendered = metrics.render();
        assert!(rendered.contains("cortexenv_executions_completed_total 1"));
        assert!(rendered.contains("cortexenv_executions_failed_total 1"));
    }

    #[tokio::test]
    async fn async_route_rejects_invalid_requests_before_queueing() {
        let app = router(Arc::new(Runtime::default()));
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/execute/async")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"language":"wasm","code":""}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn v1_contract_request_is_accepted_by_sync_route() {
        let app = router(Arc::new(Runtime::default()));
        let body = serde_json::json!({
            "schema_version": "v1",
            "id": Uuid::new_v4(),
            "runtime": "wasm",
            "mode": "script",
            "code": "0061736d01000000",
            "resources": sandbox_common::ResourceLimits::default(),
            "network": "deny",
            "artifacts": [],
            "target": "local"
        })
        .to_string();
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/execute")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn v1_contract_rejects_remote_target_before_queueing() {
        let app = router(Arc::new(Runtime::default()));
        let body = serde_json::json!({
            "schema_version": "v1",
            "id": Uuid::new_v4(),
            "runtime": "wasm",
            "code": "0061736d01000000",
            "resources": sandbox_common::ResourceLimits::default(),
            "network": "deny",
            "target": "remote"
        })
        .to_string();
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/execute/async")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn v1_contract_rejects_unimplemented_fields_instead_of_ignoring_them() {
        let app = router(Arc::new(Runtime::default()));
        let base = serde_json::json!({
            "schema_version": "v1",
            "id": Uuid::new_v4(),
            "runtime": "python",
            "mode": "script",
            "code": "print('must not run')",
            "resources": sandbox_common::ResourceLimits::default(),
            "network": "deny",
            "target": "local"
        });
        let unsupported_fields = [
            ("runtime_version", serde_json::json!("python3.12")),
            ("entrypoint", serde_json::json!("main.py")),
            ("workspace", serde_json::json!({ "id": "workspace-1" })),
        ];

        for (field, value) in unsupported_fields {
            let mut body = base.clone();
            body[field] = value;
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/v1/execute/async")
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "field={field}");
            let message = String::from_utf8(
                axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap();
            assert!(message.contains("unsupported request feature"), "{message}");
        }
    }

    #[tokio::test]
    async fn legacy_contract_rejects_versioned_fields_without_schema_version() {
        let app = router(Arc::new(Runtime::default()));
        let base = serde_json::json!({
            "id": Uuid::new_v4(),
            "language": "python",
            "code": "print('must not run')"
        });
        let versioned_fields = [
            ("runtime", serde_json::json!("python")),
            ("runtime_version", serde_json::json!("python3.12")),
            ("mode", serde_json::json!("script")),
            ("entrypoint", serde_json::json!("main.py")),
            ("workspace", serde_json::json!({ "id": "workspace-1" })),
            (
                "resources",
                serde_json::to_value(sandbox_common::ResourceLimits::default()).unwrap(),
            ),
            ("target", serde_json::json!("local")),
        ];

        for (field, value) in versioned_fields {
            let mut body = base.clone();
            body[field] = value;
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/v1/execute")
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "field={field}");
        }
    }

    #[tokio::test]
    async fn async_route_rejects_duplicate_execution_ids() {
        let app = router(Arc::new(Runtime::default()));
        let id = Uuid::new_v4();
        let body = serde_json::json!({
            "id": id,
            "language": "wasm",
            "code": "0061736d01000000"
        })
        .to_string();
        let request = || {
            Request::builder()
                .method("POST")
                .uri("/v1/execute/async")
                .header("content-type", "application/json")
                .body(Body::from(body.clone()))
                .unwrap()
        };

        let first = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(first.status(), StatusCode::ACCEPTED);
        let second = app.oneshot(request()).await.unwrap();
        assert_eq!(second.status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn exhausted_execution_slots_fail_closed() {
        let (_job_tx, _job_rx) = mpsc::channel::<Uuid>(8);
        let state = AppState {
            runtime: Arc::new(Runtime::default()),
            jobs: Arc::new(JobStore::new_memory(1)),
            job_tx: _job_tx,
            queue_depth: Arc::new(AtomicUsize::new(0)),
            queue_closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            running: Arc::new(DashMap::new()),
            held_permits: Arc::new(DashMap::new()),
            in_flight: Arc::new(AtomicUsize::new(0)),
            drain_notify: Arc::new(Notify::new()),
            api_key: None,
            jwt_secret: None,
            metrics: Arc::new(ApiMetrics::default()),
            execution_slots: Arc::new(Semaphore::new(1)),
            principal_execution_quota: Arc::new(PrincipalExecutionQuota::new(1)),
            quota_usage: Arc::new(DurableQuota::new_memory()),
            daily_principal_limit: 0,
            daily_org_limit: 0,
            projects: Arc::new(ProjectStore::new_memory()),
            sessions: Arc::new(MemorySessionStore::new()),
            session_runner: None,
            principal_request_rate_limiter: Arc::new(PrincipalRequestRateLimiter::new(
                PrincipalRequestRateConfig {
                    requests_per_second: 10,
                    burst: 10,
                },
                10,
                Duration::from_secs(60),
                Duration::from_secs(1),
            )),
            audit: Arc::new(AuditLog::new_memory()),
            approvals: Arc::new(ApprovalStore::new()),
            require_delete_approval: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            redact_guest_output: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            principals: Arc::new(Vec::new()),
            seen_principals: Arc::new(dashmap::DashSet::new()),
            region: Arc::new("local".into()),
            external_workers: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            queue_capacity: 128,
            redis_queue: None,
        };
        let _permit = acquire_execution_slot(&state).unwrap();
        let error = acquire_execution_slot(&state).unwrap_err();
        assert_eq!(error.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.1, "execution capacity is full");
    }

    #[tokio::test]
    async fn durable_daily_quota_limits_sync_executions_and_reports_usage() {
        // Direct-state test (no env mutation): limit 1 per principal.
        let (_job_tx, _job_rx) = mpsc::channel::<Uuid>(8);
        let state = AppState {
            runtime: Arc::new(Runtime::default()),
            jobs: Arc::new(JobStore::new_memory(10)),
            job_tx: _job_tx,
            queue_depth: Arc::new(AtomicUsize::new(0)),
            queue_closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            running: Arc::new(DashMap::new()),
            held_permits: Arc::new(DashMap::new()),
            in_flight: Arc::new(AtomicUsize::new(0)),
            drain_notify: Arc::new(Notify::new()),
            api_key: None,
            jwt_secret: None,
            metrics: Arc::new(ApiMetrics::default()),
            execution_slots: Arc::new(Semaphore::new(4)),
            principal_execution_quota: Arc::new(PrincipalExecutionQuota::new(10)),
            quota_usage: Arc::new(DurableQuota::new_memory()),
            daily_principal_limit: 1,
            daily_org_limit: 0,
            projects: Arc::new(ProjectStore::new_memory()),
            sessions: Arc::new(MemorySessionStore::new()),
            session_runner: None,
            principal_request_rate_limiter: Arc::new(PrincipalRequestRateLimiter::new(
                PrincipalRequestRateConfig {
                    requests_per_second: 100,
                    burst: 100,
                },
                10,
                Duration::from_secs(60),
                Duration::from_secs(1),
            )),
            audit: Arc::new(AuditLog::new_memory()),
            approvals: Arc::new(ApprovalStore::new()),
            require_delete_approval: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            redact_guest_output: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            principals: Arc::new(Vec::new()),
            seen_principals: Arc::new(dashmap::DashSet::new()),
            region: Arc::new("local".into()),
            external_workers: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            queue_capacity: 128,
            redis_queue: None,
        };
        let first = execute(
            State(state.clone()),
            Extension(None),
            Json(python_body("print('quota-one')")),
        )
        .await;
        assert!(first.is_ok(), "first execution within the limit must run");
        let second = execute(
            State(state.clone()),
            Extension(None),
            Json(python_body("print('quota-two')")),
        )
        .await;
        let error = second.expect_err("second execution must exceed the daily limit");
        assert_eq!(error.0, StatusCode::TOO_MANY_REQUESTS);
        assert!(error.1.contains("daily execution quota exceeded"));
        let usage = get_quota(State(state), Extension(None)).await;
        assert_eq!(usage.0["principal"], "anonymous");
        assert_eq!(usage.0["executions_today"], 1);
        assert_eq!(usage.0["daily_limit_per_principal"], 1);
    }

    #[test]
    fn principal_execution_quota_isolated_and_reclaims_idle_entries() {
        let quota = Arc::new(PrincipalExecutionQuota::new(1));
        let alice = quota.acquire("alice", None).unwrap();
        let rejected = match quota.acquire("alice", None) {
            Err(error) => error,
            Ok(_) => panic!("same-principal request must be rejected at quota"),
        };
        assert_eq!(rejected.0, StatusCode::TOO_MANY_REQUESTS);
        assert!(quota.acquire("bob", None).is_ok());

        drop(alice);
        assert!(!quota
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key("alice"));
        assert!(quota.acquire("alice", None).is_ok());
    }

    #[test]
    fn principal_rate_limiter_refills_isolates_and_reclaims_bounded_buckets() {
        let limiter = PrincipalRequestRateLimiter::new(
            PrincipalRequestRateConfig {
                requests_per_second: 1,
                burst: 1,
            },
            1,
            Duration::from_secs(10),
            Duration::from_secs(1),
        );
        let start = Instant::now();

        assert!(limiter.check_at("alice", start).is_ok());
        assert_eq!(limiter.check_at("alice", start), Err(1));
        assert_eq!(limiter.check_at("bob", start), Err(10));
        assert!(limiter
            .check_at("alice", start + Duration::from_secs(1))
            .is_ok());
        assert!(limiter
            .check_at("bob", start + Duration::from_secs(12))
            .is_ok());
    }

    #[test]
    fn execution_store_evicts_oldest_completed_and_keeps_running_jobs() {
        let store = JobStore::new_memory(2);
        let active = JobRecord::new_queued(
            Uuid::new_v4(),
            None,
            ExecutionRequest {
                id: Uuid::new_v4(),
                language: sandbox_common::Language::Python,
                code: "print(1)".into(),
                limits: Default::default(),
                network: Default::default(),
                artifacts: Vec::new(),
                profile: Default::default(),
            },
            None,
        );
        let active_id = active.id;
        assert!(store.insert_queued(active).unwrap());
        store
            .transition(&active_id, JobState::Starting, None, None)
            .unwrap();
        store
            .transition(&active_id, JobState::Running, None, None)
            .unwrap();

        let mut completed_ids = Vec::new();
        for _ in 0..3 {
            let id = Uuid::new_v4();
            let rec = JobRecord::new_queued(
                id,
                None,
                ExecutionRequest {
                    id,
                    language: sandbox_common::Language::Python,
                    code: "print(1)".into(),
                    limits: Default::default(),
                    network: Default::default(),
                    artifacts: Vec::new(),
                    profile: Default::default(),
                },
                None,
            );
            completed_ids.push(id);
            assert!(store.insert_queued(rec).unwrap());
            store
                .transition(&id, JobState::Starting, None, None)
                .unwrap();
            store
                .transition(&id, JobState::Running, None, None)
                .unwrap();
            store
                .transition(&id, JobState::Failed, None, Some("test failure".into()))
                .unwrap();
        }

        assert!(matches!(
            store.get(&active_id).map(|r| job_status(&r)),
            Some(JobStatus::Running)
        ));
        assert!(store.get(&completed_ids[0]).is_none());
        assert!(store.get(&completed_ids[1]).is_some());
        assert!(store.get(&completed_ids[2]).is_some());
        assert!(!store
            .insert_queued(JobRecord::new_queued(
                completed_ids[2],
                None,
                ExecutionRequest {
                    id: completed_ids[2],
                    language: sandbox_common::Language::Python,
                    code: "print(1)".into(),
                    limits: Default::default(),
                    network: Default::default(),
                    artifacts: Vec::new(),
                    profile: Default::default(),
                },
                None,
            ))
            .unwrap());
    }

    #[test]
    fn execution_store_hides_jobs_from_other_owners() {
        let store = JobStore::new_memory(2);
        let id = Uuid::new_v4();
        let rec = JobRecord::new_queued(
            id,
            Some("alice".into()),
            ExecutionRequest {
                id,
                language: sandbox_common::Language::Python,
                code: "print(1)".into(),
                limits: Default::default(),
                network: Default::default(),
                artifacts: Vec::new(),
                profile: Default::default(),
            },
            None,
        );
        assert!(store.insert_queued(rec).unwrap());

        assert!(matches!(store.get_for_owner(&id, Some("alice")), Some(_)));
        assert!(store.get_for_owner(&id, Some("bob")).is_none());
        assert!(matches!(
            store.get(&id).map(|r| job_status(&r)),
            Some(JobStatus::Running)
        ));
    }

    #[tokio::test]
    async fn runtime_errors_do_not_leak_internal_details() {
        let app = router(Arc::new(Runtime::default()));
        let request = ExecutionRequest {
            id: Uuid::new_v4(),
            language: sandbox_common::Language::Wasm,
            code: "00".into(),
            limits: Default::default(),
            network: Default::default(),
            artifacts: Vec::new(),
            profile: Default::default(),
        };
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/execute")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&request).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let message = String::from_utf8(body.to_vec()).unwrap();
        assert!(message.contains("the program could not be compiled or executed"));
        assert!(!message.contains("failed to parse"));
    }

    #[test]
    fn internal_error_messages_are_generic_but_client_validation_stays_actionable() {
        let (status, message) = client_safe_error(&SandboxError::Runtime(
            "host path /srv/private/cortexenv".into(),
        ));
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(message, "the program could not be compiled or executed");
        assert!(!message.contains("/srv/private"));

        let (status, message) = client_safe_error(&SandboxError::InvalidRequest(
            "timeout_ms must be between 1 and 300000".into(),
        ));
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            message,
            "invalid request: timeout_ms must be between 1 and 300000"
        );
    }

    #[tokio::test]
    async fn stream_requires_an_execution_id() {
        let app = router(Arc::new(Runtime::default()));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/stream")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn stream_accepts_query_token_and_streams_job_status() {
        // Phase 18: a browser WebSocket cannot send custom headers, so
        // GET /v1/stream?id=...&token=<credential> must authenticate
        // through the same API-key path as header auth, upgrade, and
        // stream JobStatus frames until the job is terminal. An invalid
        // token (or none) is rejected with the existing unauthenticated
        // behaviour (401), and no audit detail may contain a token value.
        use futures_util::StreamExt;
        use tokio_tungstenite::connect_async;

        let api_key = "test-api-key-123";
        let (app, state) = router_with_auth_config_and_state(
            Arc::new(Runtime::default()),
            Some(api_key.into()),
            None,
            4,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let serve_app = app.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, serve_app).await;
        });
        let (status, id) =
            submit_async_as(app.clone(), python_body("print('hello ws')"), api_key).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.expect("async submit must return a job id");

        // Valid query token: upgrade succeeds and frames stream until
        // the job reaches a terminal status.
        let url = format!("ws://{addr}/v1/stream?id={id}&token={api_key}");
        let (mut ws, _) = connect_async(&url)
            .await
            .expect("valid ?token= must upgrade the WebSocket");
        let mut terminal: Option<String> = None;
        for _ in 0..200 {
            let msg = tokio::time::timeout(Duration::from_secs(15), ws.next())
                .await
                .expect("stream must keep sending frames")
                .expect("stream must not end before the terminal status")
                .expect("stream frames must be readable");
            if let tokio_tungstenite::tungstenite::Message::Text(text) = msg {
                let value: serde_json::Value =
                    serde_json::from_str(&text).expect("stream frames are JobStatus JSON");
                let status = value["status"].as_str().unwrap_or("").to_string();
                if status == "completed" || status == "failed" {
                    terminal = Some(status);
                    break;
                }
            }
        }
        assert_eq!(
            terminal.as_deref(),
            Some("completed"),
            "stream must reach the terminal completed status"
        );
        let _ = ws.close(None).await;

        // A header credential still upgrades too (the old path is kept).
        let request = axum::http::Request::builder()
            .uri(format!("ws://{addr}/v1/stream?id={id}"))
            .header("host", addr.to_string())
            .header("authorization", format!("Bearer {api_key}"))
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .body(())
            .unwrap();
        let (mut ws, _) = tokio_tungstenite::connect_async(request)
            .await
            .expect("header auth must still upgrade the WebSocket");
        let first = tokio::time::timeout(Duration::from_secs(15), ws.next())
            .await
            .expect("header-auth stream must send a frame")
            .expect("header-auth stream must not end immediately")
            .expect("header-auth stream frames must be readable");
        assert!(
            matches!(first, tokio_tungstenite::tungstenite::Message::Text(_)),
            "header-auth stream must send a JobStatus text frame"
        );
        let _ = ws.close(None).await;

        // Invalid token: the upgrade is rejected, 401 like any other
        // unauthenticated request (existing convention, no new status).
        let err = connect_async(format!("ws://{addr}/v1/stream?id={id}&token=wrong-token"))
            .await
            .expect_err("invalid ?token= must not upgrade");
        assert!(
            matches!(
                &err,
                tokio_tungstenite::tungstenite::Error::Http(response)
                    if response.status() == StatusCode::UNAUTHORIZED
            ),
            "invalid token must fail the handshake with 401, got {err:?}"
        );

        // No credential at all: same 401 rejection.
        let err = connect_async(format!("ws://{addr}/v1/stream?id={id}"))
            .await
            .expect_err("no credential must not upgrade");
        assert!(
            matches!(
                &err,
                tokio_tungstenite::tungstenite::Error::Http(response)
                    if response.status() == StatusCode::UNAUTHORIZED
            ),
            "missing credential must fail the handshake with 401, got {err:?}"
        );

        // No audit detail recorded anywhere may contain a token value:
        // the failure audit records method + path only, and the
        // request logger records the path only.
        let (events, _) = state.audit.read(100, None);
        assert!(
            !events.is_empty(),
            "the rejected upgrades must have produced audit events"
        );
        for event in &events {
            if let Some(detail) = &event.detail {
                assert!(
                    !detail.contains(api_key),
                    "audit detail must not contain the valid token: {detail}"
                );
                assert!(
                    !detail.contains("wrong-token"),
                    "audit detail must not contain the invalid token: {detail}"
                );
            }
        }
    }

    #[tokio::test]
    async fn configured_api_key_protects_execution_routes() {
        let app = router_with_api_key(Arc::new(Runtime::default()), Some("secret".into()));
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/executions/invalid")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/executions/{}", Uuid::new_v4()))
                    .header("authorization", "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn blank_auth_secrets_do_not_enable_empty_credential_authentication() {
        let app = router_with_auth_config(
            Arc::new(Runtime::default()),
            Some("   ".into()),
            Some(String::new()),
            1,
        );
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/executions/{}", Uuid::new_v4()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn jwt_auth_requires_hs256_subject_and_unexpired_expiry() {
        #[derive(Serialize)]
        struct Claims<'a> {
            sub: &'a str,
            exp: u64,
        }

        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let token = |exp| {
            jsonwebtoken::encode(
                &jsonwebtoken::Header::new(Algorithm::HS256),
                &Claims { sub: "tester", exp },
                &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
            )
            .unwrap()
        };
        assert_eq!(
            jwt_principal(&token(now + 3600), secret)
                .and_then(|result| result.ok())
                .map(|principal| principal.id),
            Some("jwt:tester".into())
        );
        let oversized_subject = "x".repeat(MAX_PRINCIPAL_ID_BYTES + 1);
        let oversized_token = jsonwebtoken::encode(
            &jsonwebtoken::Header::new(Algorithm::HS256),
            &Claims {
                sub: &oversized_subject,
                exp: now + 3600,
            },
            &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
        )
        .unwrap();
        assert!(jwt_principal(&oversized_token, secret).is_none());
        let app =
            router_with_auth_config(Arc::new(Runtime::default()), None, Some(secret.into()), 1);
        let job_path = format!("/v1/executions/{}", Uuid::new_v4());

        let valid = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&job_path)
                    .header("authorization", format!("Bearer {}", token(now + 3600)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(valid.status(), StatusCode::NOT_FOUND);

        let expired = app
            .oneshot(
                Request::builder()
                    .uri(&job_path)
                    .header("authorization", format!("Bearer {}", token(now - 3600)))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(expired.status(), StatusCode::UNAUTHORIZED);
        assert!(jwt_principal(&token(now + 3600), "too-short").is_none());
    }

    #[tokio::test]
    async fn request_rate_limit_is_per_jwt_subject_and_returns_retry_after() {
        #[derive(Serialize)]
        struct Claims<'a> {
            sub: &'a str,
            exp: u64,
        }

        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let token = |sub: &str| {
            jsonwebtoken::encode(
                &jsonwebtoken::Header::new(Algorithm::HS256),
                &Claims {
                    sub,
                    exp: now + 3600,
                },
                &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
            )
            .unwrap()
        };
        let app = router_with_auth_and_quota(
            Arc::new(Runtime::default()),
            None,
            Some(secret.into()),
            4,
            4,
            PrincipalRequestRateConfig {
                requests_per_second: 1,
                burst: 1,
            },
        );
        let request = |sub: &str| {
            Request::builder()
                .uri(format!("/v1/executions/{}", Uuid::new_v4()))
                .header("authorization", format!("Bearer {}", token(sub)))
                .body(Body::empty())
                .unwrap()
        };

        let first = app.clone().oneshot(request("alice")).await.unwrap();
        assert_eq!(first.status(), StatusCode::NOT_FOUND);
        let limited = app.clone().oneshot(request("alice")).await.unwrap();
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(limited.headers()["retry-after"], "1");
        let different_principal = app.oneshot(request("bob")).await.unwrap();
        assert_eq!(different_principal.status(), StatusCode::NOT_FOUND);
    }

    /// Helper: mint a JWT for a subject with optional roles.
    fn mint_jwt(sub: &str, roles: &[&str], secret: &str) -> String {
        #[derive(Serialize)]
        struct Claims<'a> {
            sub: &'a str,
            exp: u64,
            roles: Vec<&'a str>,
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        jsonwebtoken::encode(
            &jsonwebtoken::Header::new(Algorithm::HS256),
            &Claims {
                sub,
                exp: now + 3600,
                roles: roles.to_vec(),
            },
            &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
        )
        .unwrap()
    }

    async fn submit_async_as(
        app: Router,
        body: serde_json::Value,
        token: &str,
    ) -> (StatusCode, Option<Uuid>) {
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/execute/async")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let id = serde_json::from_slice::<Uuid>(&bytes).ok();
        (status, id)
    }

    async fn get_job_as(app: Router, id: Uuid, token: &str) -> (StatusCode, serde_json::Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/executions/{id}"))
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value =
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    async fn list_jobs_as(app: Router, token: &str) -> (StatusCode, serde_json::Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/executions?limit=100")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value =
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    #[tokio::test]
    async fn tenant_isolation_between_jwt_principals() {
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        // Alice is a developer so she can upload artifacts for her job;
        // Bob is a plain user; Carol is an operator.
        let alice = mint_jwt("alice", &["developer"], secret);
        let bob = mint_jwt("bob", &[], secret);
        let carol = mint_jwt("carol", &["operator"], secret);
        let app =
            router_with_auth_config(Arc::new(Runtime::default()), None, Some(secret.into()), 4);
        let (status, id) =
            submit_async_as(app.clone(), python_body("print('alice')"), &alice).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.expect("job id");

        // Bob (another user) cannot see Alice's job.
        let (status, _) = get_job_as(app.clone(), id, &bob).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // Bob's list does not contain Alice's job.
        let (status, list) = list_jobs_as(app.clone(), &bob).await;
        assert_eq!(status, StatusCode::OK);
        let jobs = list["jobs"].as_array().unwrap();
        assert!(jobs
            .iter()
            .all(|job| job["id"].as_str() != Some(&id.to_string())));
        // Carol (operator) can see Alice's job.
        let (status, value) = get_job_as(app.clone(), id, &carol).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["status"].as_str(), Some("running"));
        // Carol's list contains Alice's job.
        let (status, list) = list_jobs_as(app.clone(), &carol).await;
        assert_eq!(status, StatusCode::OK);
        let jobs = list["jobs"].as_array().unwrap();
        assert!(jobs
            .iter()
            .any(|job| job["id"].as_str() == Some(&id.to_string())));
        // Bob cannot delete Alice's job (not found, not forbidden: no
        // cross-tenant existence leak).
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/v1/executions/{id}"))
                    .header("authorization", format!("Bearer {bob}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        // Carol (operator, not administrator) cannot delete it either.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/v1/executions/{id}"))
                    .header("authorization", format!("Bearer {carol}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        // Bob cannot cancel Alice's job either (not found, not
        // forbidden: no cross-tenant existence leak).
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{id}/cancel"))
                    .header("authorization", format!("Bearer {bob}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        // Alice uploads an artifact for her (completed) job; Bob cannot
        // download it, while Carol (operator) can. (`wait_for_status`
        // uses the unauthenticated `get_job` helper, which this
        // auth-configured router rejects with 401, so poll with Alice's
        // token here instead.)
        let mut completed = false;
        for _ in 0..100 {
            let (status, value) = get_job_as(app.clone(), id, &alice).await;
            assert_eq!(status, StatusCode::OK);
            if value.get("status").and_then(|s| s.as_str()) == Some("completed") {
                completed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(completed, "Alice's job did not complete");
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{id}/artifacts"))
                    .header("authorization", format!("Bearer {alice}"))
                    .header("x-artifact-name", "notes.txt")
                    .header("content-type", "text/plain")
                    .body(Body::from("hello artifact"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let entry: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let sha256 = entry["sha256"].as_str().unwrap().to_string();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/artifacts/{sha256}"))
                    .header("authorization", format!("Bearer {bob}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/artifacts/{sha256}"))
                    .header("authorization", format!("Bearer {carol}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"hello artifact");
    }

    #[tokio::test]
    async fn audit_log_requires_administrator_and_records_submissions() {
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let alice = mint_jwt("alice", &[], secret);
        let admin = mint_jwt("admin", &["administrator"], secret);
        let app =
            router_with_auth_config(Arc::new(Runtime::default()), None, Some(secret.into()), 4);
        let (status, _) = submit_async_as(app.clone(), python_body("print('audit')"), &alice).await;
        assert_eq!(status, StatusCode::ACCEPTED);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/audit?limit=50")
                    .header("authorization", format!("Bearer {alice}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/audit?limit=50")
                    .header("authorization", format!("Bearer {admin}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let events = value["events"].as_array().unwrap();
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "execution.submitted"
                    && event["actor"] == "jwt:alice"),
            "{value}"
        );
        // Audit chain is hash-linked: every event carries a hash.
        assert!(events.iter().all(|event| event["hash"].is_string()));
    }

    async fn session_request(
        app: Router,
        method: &str,
        uri: String,
        token: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
            None => request.body(Body::empty()).unwrap(),
        };
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value =
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    #[tokio::test]
    async fn agent_sessions_crud_round_trip() {
        let app = router(Arc::new(Runtime::default()));
        let (status, created) = session_request(
            app.clone(),
            "POST",
            "/v1/agent/sessions".to_string(),
            None,
            Some(serde_json::json!({"title": "Sales chat"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = created["id"].as_str().expect("session id").to_string();
        assert_eq!(created["title"], "Sales chat");
        assert_eq!(created["status"], "active");
        assert_eq!(created["messages"].as_array().unwrap().len(), 0);

        let (status, fetched) = session_request(
            app.clone(),
            "GET",
            format!("/v1/agent/sessions/{id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fetched["id"], id);

        let (status, list) = session_request(
            app.clone(),
            "GET",
            "/v1/agent/sessions".to_string(),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(list
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == id));

        let (status, _) = session_request(
            app.clone(),
            "DELETE",
            format!("/v1/agent/sessions/{id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = session_request(
            app.clone(),
            "GET",
            format!("/v1/agent/sessions/{id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn agent_session_import_preserves_id_and_conflicts_on_reimport() {
        let app = router(Arc::new(Runtime::default()));
        let mut session =
            AgentSession::new(Some("local-user".to_string()), "Synced chat".to_string());
        session.executions_total = 3;
        let payload = serde_json::to_value(&session).unwrap();
        let (status, imported) = session_request(
            app.clone(),
            "POST",
            "/v1/agent/sessions/import".to_string(),
            None,
            Some(payload.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(imported["id"], session.id.to_string());
        assert_eq!(imported["executions_total"], 3);
        // Re-import of the same id is a conflict, never an overwrite.
        let (status, _) = session_request(
            app.clone(),
            "POST",
            "/v1/agent/sessions/import".to_string(),
            None,
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn agent_session_import_forces_caller_ownership() {
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let alice = mint_jwt("alice", &["developer"], secret);
        let bob = mint_jwt("bob", &[], secret);
        let app =
            router_with_auth_config(Arc::new(Runtime::default()), None, Some(secret.into()), 4);
        // Alice imports a session claiming bob as owner; the server
        // must rewrite ownership to alice.
        let session = AgentSession::new(Some("bob".to_string()), "Forged owner".to_string());
        let payload = serde_json::to_value(&session).unwrap();
        let (status, imported) = session_request(
            app.clone(),
            "POST",
            "/v1/agent/sessions/import".to_string(),
            Some(&alice),
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(imported["owner"], "jwt:alice");
        // Bob cannot see it.
        let (status, _) = session_request(
            app.clone(),
            "GET",
            format!("/v1/agent/sessions/{}", session.id),
            Some(&bob),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn agent_sessions_are_owner_scoped_between_jwt_principals() {
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let alice = mint_jwt("alice", &["developer"], secret);
        let bob = mint_jwt("bob", &[], secret);
        let carol = mint_jwt("carol", &["operator"], secret);
        let app =
            router_with_auth_config(Arc::new(Runtime::default()), None, Some(secret.into()), 4);
        let (status, created) = session_request(
            app.clone(),
            "POST",
            "/v1/agent/sessions".to_string(),
            Some(&alice),
            Some(serde_json::json!({"title": "Alice chat"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["owner"], "jwt:alice");

        // Bob cannot see Alice's session (404, not 403: no existence leak).
        let (status, _) = session_request(
            app.clone(),
            "GET",
            format!("/v1/agent/sessions/{id}"),
            Some(&bob),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, list) = session_request(
            app.clone(),
            "GET",
            "/v1/agent/sessions".to_string(),
            Some(&bob),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(list.as_array().unwrap().is_empty());
        let (status, _) = session_request(
            app.clone(),
            "DELETE",
            format!("/v1/agent/sessions/{id}"),
            Some(&bob),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Carol (operator) can see and delete it.
        let (status, fetched) = session_request(
            app.clone(),
            "GET",
            format!("/v1/agent/sessions/{id}"),
            Some(&carol),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fetched["id"], id);
        let (status, _) = session_request(
            app.clone(),
            "DELETE",
            format!("/v1/agent/sessions/{id}"),
            Some(&carol),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    /// Build a test `AppState` with an injectable agent session runner
    /// (Phase 15). `None` means no LLM is configured (run → 503).
    fn run_test_state(
        runner: Option<Arc<dyn SessionRunner>>,
        jwt_secret: Option<String>,
    ) -> AppState {
        let (_job_tx, _job_rx) = mpsc::channel::<Uuid>(8);
        AppState {
            runtime: Arc::new(Runtime::default()),
            jobs: Arc::new(JobStore::new_memory(10)),
            job_tx: _job_tx,
            queue_depth: Arc::new(AtomicUsize::new(0)),
            queue_closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            running: Arc::new(DashMap::new()),
            held_permits: Arc::new(DashMap::new()),
            in_flight: Arc::new(AtomicUsize::new(0)),
            drain_notify: Arc::new(Notify::new()),
            api_key: None,
            jwt_secret: jwt_secret.map(Arc::new),
            metrics: Arc::new(ApiMetrics::default()),
            execution_slots: Arc::new(Semaphore::new(4)),
            principal_execution_quota: Arc::new(PrincipalExecutionQuota::new(10)),
            quota_usage: Arc::new(DurableQuota::new_memory()),
            daily_principal_limit: 0,
            daily_org_limit: 0,
            projects: Arc::new(ProjectStore::new_memory()),
            sessions: Arc::new(MemorySessionStore::new()),
            session_runner: runner,
            principal_request_rate_limiter: Arc::new(PrincipalRequestRateLimiter::new(
                PrincipalRequestRateConfig {
                    requests_per_second: 100,
                    burst: 100,
                },
                10,
                Duration::from_secs(60),
                Duration::from_secs(1),
            )),
            audit: Arc::new(AuditLog::new_memory()),
            approvals: Arc::new(ApprovalStore::new()),
            require_delete_approval: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            redact_guest_output: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            principals: Arc::new(Vec::new()),
            seen_principals: Arc::new(dashmap::DashSet::new()),
            region: Arc::new("local".into()),
            external_workers: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            queue_capacity: 128,
            redis_queue: None,
        }
    }

    /// A `SessionRunner` that never touches a model: it records the task
    /// in the session and answers with a canned string. It pins the HTTP
    /// layer (auth, validation, persistence, response shape) without the
    /// ReAct loop; the real loop is covered by the end-to-end test below.
    struct FakeRunner {
        answer: String,
    }

    #[async_trait::async_trait]
    impl SessionRunner for FakeRunner {
        async fn run(
            &self,
            store: &dyn SessionStore,
            session_id: Uuid,
            task: &str,
        ) -> Result<sandbox_agent::react::AgentOutcome, SessionRunError> {
            let mut session = store.get(&session_id).ok_or(SessionRunError::NotFound)?;
            session
                .messages
                .push(sandbox_common::chat::ChatMessage::user(task));
            session.status = sandbox_common::sessions::SessionStatus::Completed;
            session.last_answer = Some(self.answer.clone());
            session.updated_at = chrono::Utc::now();
            store
                .save(&session)
                .map_err(|error| SessionRunError::Store(error.to_string()))?;
            Ok(sandbox_agent::react::AgentOutcome {
                answer: self.answer.clone(),
                iterations: 0,
                last_execution: None,
                steps: Vec::new(),
                repairs: 0,
                model_calls: 1,
                tokens_estimated: 10,
                partial: false,
                metadata: sandbox_agent::config::RunMetadata::for_task(task, "fake"),
                verdict: sandbox_agent::correctness::AnalysisVerdict::from_answer(
                    &self.answer,
                    None,
                ),
                final_approval: None,
            })
        }
    }

    /// Canned chat model for the real-loop end-to-end test.
    struct MockModel {
        replies: std::sync::Mutex<std::collections::VecDeque<sandbox_agent::llm::ChatMessage>>,
    }

    #[async_trait::async_trait]
    impl sandbox_agent::llm::ChatModel for MockModel {
        async fn complete(
            &self,
            _messages: &[sandbox_agent::llm::ChatMessage],
        ) -> Result<sandbox_agent::llm::ChatMessage, sandbox_agent::llm::LlmError> {
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(sandbox_agent::llm::LlmError::InvalidResponse)
        }
    }

    /// Canned execution tool for the real-loop end-to-end test.
    struct MockTool {
        results: std::sync::Mutex<std::collections::VecDeque<ExecutionResult>>,
    }

    #[async_trait::async_trait]
    impl sandbox_agent::ExecuteCode for MockTool {
        async fn execute(
            &self,
            _request: ExecutionRequest,
        ) -> Result<ExecutionResult, SandboxError> {
            self.results
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(SandboxError::Internal)
        }
    }

    #[tokio::test]
    async fn agent_session_run_without_runner_is_503_and_leaves_session_intact() {
        // Deterministic without env: the state is built directly with no
        // runner, so CORTEXENV_LLM_* cannot change the outcome.
        let state = run_test_state(None, None);
        let (app, _) = router_from_state(Arc::new(state));
        let (status, created) = session_request(
            app.clone(),
            "POST",
            "/v1/agent/sessions".to_string(),
            None,
            Some(serde_json::json!({"title": "No LLM"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = created["id"].as_str().unwrap().to_string();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/agent/sessions/{id}/run"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({"task": "Say hi."}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            text.contains("not configured"),
            "503 must say the LLM is not configured: {text}"
        );
        // The session is untouched by the failed run.
        let (status, fetched) = session_request(
            app.clone(),
            "GET",
            format!("/v1/agent/sessions/{id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fetched["status"], "active");
    }

    #[tokio::test]
    async fn agent_session_run_validates_task_and_session() {
        let state = run_test_state(Some(Arc::new(FakeRunner { answer: "x".into() })), None);
        let (app, _) = router_from_state(Arc::new(state));
        // Unknown session → 404.
        let (status, _) = session_request(
            app.clone(),
            "POST",
            format!("/v1/agent/sessions/{}/run", Uuid::new_v4()),
            None,
            Some(serde_json::json!({"task": "hi"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, created) = session_request(
            app.clone(),
            "POST",
            "/v1/agent/sessions".to_string(),
            None,
            Some(serde_json::json!({"title": "Validation"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = created["id"].as_str().unwrap().to_string();
        // Empty task → 400.
        let (status, _) = session_request(
            app.clone(),
            "POST",
            format!("/v1/agent/sessions/{id}/run"),
            None,
            Some(serde_json::json!({"task": "   "})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Oversize task → 400.
        let (status, _) = session_request(
            app.clone(),
            "POST",
            format!("/v1/agent/sessions/{id}/run"),
            None,
            Some(serde_json::json!({"task": "x".repeat(17 * 1024)})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn agent_session_run_executes_via_injected_runner_and_persists() {
        let state = run_test_state(
            Some(Arc::new(FakeRunner {
                answer: "fake answer.".into(),
            })),
            None,
        );
        let (app, state) = router_from_state(Arc::new(state));
        let (status, created) = session_request(
            app.clone(),
            "POST",
            "/v1/agent/sessions".to_string(),
            None,
            Some(serde_json::json!({"title": "Runner test"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = created["id"].as_str().unwrap().to_string();
        let (status, ran) = session_request(
            app.clone(),
            "POST",
            format!("/v1/agent/sessions/{id}/run"),
            None,
            Some(serde_json::json!({"task": "Do the thing."})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ran["answer"], "fake answer.");
        assert_eq!(ran["iterations"], 0);
        assert_eq!(ran["model_calls"], 1);
        assert_eq!(ran["is_final"], false);
        assert_eq!(ran["session"]["status"], "completed");
        assert_eq!(ran["session"]["last_answer"], "fake answer.");
        assert!(
            ran["session"]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["content"].as_str().unwrap().contains("Do the thing.")),
            "run must persist the task in the session: {ran}"
        );
        // GET shows the persisted state, and the run was audit-logged.
        let (status, fetched) = session_request(
            app.clone(),
            "GET",
            format!("/v1/agent/sessions/{id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fetched["status"], "completed");
        assert_eq!(fetched["last_answer"], "fake answer.");
        let (events, _) = state.audit.read(100, None);
        assert!(
            events
                .iter()
                .any(|event| event.event == audit_kinds::AGENT_SESSION_RUN),
            "run must append an agent.session.run audit event"
        );
    }

    #[tokio::test]
    async fn agent_session_run_end_to_end_with_real_react_loop() {
        let model = MockModel {
            replies: std::sync::Mutex::new(std::collections::VecDeque::from([
                sandbox_agent::llm::ChatMessage::assistant(
                    r#"{"action":"execute","language":"python","code":"print('total: 42')"}"#,
                ),
                sandbox_agent::llm::ChatMessage::assistant(
                    r#"{"action":"final","answer":"total: 42."}"#,
                ),
            ])),
        };
        let tool = MockTool {
            results: std::sync::Mutex::new(std::collections::VecDeque::from([ExecutionResult {
                id: Uuid::new_v4(),
                exit_code: Some(0),
                stdout: "total: 42\n".into(),
                stderr: String::new(),
                timed_out: false,
                duration_ms: 7,
                completed_at: chrono::Utc::now(),
                artifacts: Vec::new(),
            }])),
        };
        let agent = sandbox_agent::react::ReActAgent::new(
            model,
            tool,
            sandbox_agent::react::ReActConfig::new(2).unwrap(),
        );
        let state = run_test_state(Some(Arc::new(agent)), None);
        let (app, _) = router_from_state(Arc::new(state));
        let (status, created) = session_request(
            app.clone(),
            "POST",
            "/v1/agent/sessions".to_string(),
            None,
            Some(serde_json::json!({"title": "Real loop"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = created["id"].as_str().unwrap().to_string();
        let (status, ran) = session_request(
            app.clone(),
            "POST",
            format!("/v1/agent/sessions/{id}/run"),
            None,
            Some(serde_json::json!({"task": "Sum the sales column."})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ran["answer"], "total: 42.");
        assert_eq!(ran["iterations"], 1);
        assert_eq!(ran["session"]["status"], "completed");
        assert_eq!(ran["session"]["steps"].as_array().unwrap().len(), 1);
        assert_eq!(ran["session"]["executions_total"], 1);
        assert_eq!(ran["session"]["model_calls_total"], 2);
        // A second run with the mock model exhausted fails with 422 — and
        // the session keeps the first run's progress with Failed status.
        let (status, _) = session_request(
            app.clone(),
            "POST",
            format!("/v1/agent/sessions/{id}/run"),
            None,
            Some(serde_json::json!({"task": "Again?"})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let (status, fetched) = session_request(
            app.clone(),
            "GET",
            format!("/v1/agent/sessions/{id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fetched["status"], "failed");
        assert_eq!(fetched["steps"].as_array().unwrap().len(), 1);
        assert_eq!(fetched["executions_total"], 1);
    }

    #[tokio::test]
    async fn agent_session_run_is_owner_scoped_between_jwt_principals() {
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let alice = mint_jwt("alice", &["developer"], secret);
        let bob = mint_jwt("bob", &[], secret);
        let state = run_test_state(
            Some(Arc::new(FakeRunner {
                answer: "alice only".into(),
            })),
            Some(secret.to_string()),
        );
        let (app, _) = router_from_state(Arc::new(state));
        let (status, created) = session_request(
            app.clone(),
            "POST",
            "/v1/agent/sessions".to_string(),
            Some(&alice),
            Some(serde_json::json!({"title": "Alice"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = created["id"].as_str().unwrap().to_string();
        // Bob cannot run Alice's session (404, not 403).
        let (status, _) = session_request(
            app.clone(),
            "POST",
            format!("/v1/agent/sessions/{id}/run"),
            Some(&bob),
            Some(serde_json::json!({"task": "hi"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // Alice can.
        let (status, ran) = session_request(
            app.clone(),
            "POST",
            format!("/v1/agent/sessions/{id}/run"),
            Some(&alice),
            Some(serde_json::json!({"task": "hi"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ran["answer"], "alice only");
    }

    #[tokio::test]
    async fn async_execution_quota_is_per_jwt_subject_and_releases_on_completion() {
        #[derive(Serialize)]
        struct Claims<'a> {
            sub: &'a str,
            exp: u64,
        }

        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let token = |sub: &str| {
            jsonwebtoken::encode(
                &jsonwebtoken::Header::new(Algorithm::HS256),
                &Claims {
                    sub,
                    exp: now + 3600,
                },
                &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
            )
            .unwrap()
        };
        let app = router_with_auth_and_quota(
            Arc::new(Runtime::default()),
            None,
            Some(secret.into()),
            4,
            1,
            PrincipalRequestRateConfig {
                requests_per_second: 100,
                burst: 100,
            },
        );
        // Python sleep jobs, not JS busy loops: two concurrent V8 isolates
        // segfault (SIGSEGV) in this VM — a pre-existing deno_core fault
        // (see `concurrent_javascript_busy_loops` in sandbox-runtime).
        // The quota logic does not depend on the language.
        let long_script = "import time; time.sleep(1)";
        let request = |sub: &str, code: &str| {
            let request = ExecutionRequest {
                id: Uuid::new_v4(),
                language: sandbox_common::Language::Python,
                code: code.into(),
                limits: sandbox_common::ResourceLimits {
                    timeout_ms: 5000,
                    ..Default::default()
                },
                network: sandbox_common::NetworkPolicy::Deny,
                artifacts: Vec::new(),
                profile: Default::default(),
            };
            Request::builder()
                .method("POST")
                .uri("/v1/execute/async")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {}", token(sub)))
                .body(Body::from(serde_json::to_vec(&request).unwrap()))
                .unwrap()
        };

        let first = app
            .clone()
            .oneshot(request("alice", long_script))
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::ACCEPTED);

        let same_principal = app
            .clone()
            .oneshot(request("alice", "print('must be rejected')"))
            .await
            .unwrap();
        assert_eq!(same_principal.status(), StatusCode::TOO_MANY_REQUESTS);

        let different_principal = app
            .clone()
            .oneshot(request("bob", long_script))
            .await
            .unwrap();
        assert_eq!(different_principal.status(), StatusCode::ACCEPTED);

        tokio::time::sleep(Duration::from_millis(1500)).await;
        let after_completion = app
            .oneshot(request("alice", "print('slot reclaimed')"))
            .await
            .unwrap();
        assert_eq!(after_completion.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn metrics_route_requires_operator_role_when_auth_is_configured() {
        let app = router_with_api_key(Arc::new(Runtime::default()), Some("secret".into()));
        // No credentials: the auth middleware rejects before the handler.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        // API key authenticates as Administrator, which includes Operator.
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .header("x-api-key", "secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()["content-type"],
            "text/plain; version=0.0.4; charset=utf-8"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(String::from_utf8(body.to_vec())
            .unwrap()
            .contains("cortexenv_api_requests_total"));
    }

    #[tokio::test]
    async fn metrics_route_rejects_plain_user_jwt() {
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let user = mint_jwt("mallory", &[], secret);
        let app =
            router_with_auth_config(Arc::new(Runtime::default()), None, Some(secret.into()), 4);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .header("authorization", format!("Bearer {user}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    async fn post_json(app: Router, uri: &str, body: String) -> StatusCode {
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
    }

    #[tokio::test]
    async fn malformed_requests_are_rejected_before_execution() {
        let app = router(Arc::new(Runtime::default()));
        // Oversized code (> 16 MiB) is rejected by the request-body limit
        // before the handler runs.
        let oversized = "x".repeat(16 * 1024 * 1024 + 1);
        let body = serde_json::json!({"language": "python", "code": oversized}).to_string();
        assert_eq!(
            post_json(app.clone(), "/v1/execute", body).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        // Invalid resource limits.
        let mut limits = sandbox_common::ResourceLimits::default();
        limits.timeout_ms = 0;
        let body = serde_json::json!({"language": "python", "code": "print(1)", "limits": limits})
            .to_string();
        assert_eq!(
            post_json(app.clone(), "/v1/execute", body).await,
            StatusCode::BAD_REQUEST
        );
        // Unknown language.
        let body = serde_json::json!({"language": "ruby", "code": "puts 1"}).to_string();
        assert_eq!(
            post_json(app.clone(), "/v1/execute", body).await,
            StatusCode::BAD_REQUEST
        );
        // Unknown language, v1 contract: the error names the supported
        // runtimes instead of a bare 400 (Phase 15, TODO 144).
        let body = serde_json::json!({
            "schema_version": "v1",
            "id": Uuid::new_v4(),
            "runtime": "ruby",
            "code": "puts 1",
            "target": "local"
        })
        .to_string();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/execute")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let text = String::from_utf8(
            axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        for runtime in [
            "wasm",
            "javascript",
            "python",
            "shell",
            "typescript",
            "r",
            "julia",
            "c",
            "cpp",
            "go",
            "rust",
        ] {
            assert!(
                text.contains(runtime),
                "unknown-runtime error must name supported runtimes: {text}"
            );
        }
        // Malformed JSON.
        let status = post_json(app.clone(), "/v1/execute", "{not json".into()).await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
            "unexpected status: {status}"
        );
        // Unknown v1 schema version.
        let body = serde_json::json!({
            "schema_version": "v2",
            "id": Uuid::new_v4(),
            "runtime": "python",
            "code": "print(1)",
            "target": "local"
        })
        .to_string();
        assert_eq!(
            post_json(app.clone(), "/v1/execute", body).await,
            StatusCode::BAD_REQUEST
        );
        // Empty code.
        let body = serde_json::json!({"language": "python", "code": ""}).to_string();
        assert_eq!(
            post_json(app, "/v1/execute", body).await,
            StatusCode::BAD_REQUEST
        );
    }

    async fn submit_async(
        app: Router,
        body: serde_json::Value,
        idempotency_key: Option<&str>,
    ) -> (StatusCode, Option<Uuid>) {
        let mut request = Request::builder()
            .method("POST")
            .uri("/v1/execute/async")
            .header("content-type", "application/json");
        if let Some(key) = idempotency_key {
            request = request.header("idempotency-key", key);
        }
        let response = app
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let id = serde_json::from_slice::<Uuid>(&bytes).ok();
        (status, id)
    }

    async fn get_job(app: Router, id: Uuid) -> (StatusCode, serde_json::Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/executions/{id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value =
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    /// Wait until the worker task for a submitted job has actually
    /// started (`AppState::in_flight > 0`). This is NOT the same as the
    /// API status "running": the API maps Queued/Starting/Running all
    /// to "running" (lib.rs:394), so a status poll can return before
    /// the worker holds its `InFlightGuard` — and `shutdown()` would
    /// then report drained immediately. Shutdown tests must gate on
    /// this counter, the same signal `shutdown()` itself reads.
    async fn wait_for_in_flight(state: &Arc<AppState>, attempts: u32) {
        for _ in 0..attempts {
            if state.in_flight.load(Ordering::Relaxed) > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("job never entered the in-flight set");
    }

    async fn wait_for_status(
        app: Router,
        id: Uuid,
        wanted: &str,
        attempts: u32,
    ) -> serde_json::Value {
        // Polls at 4 req/s: the global governor allows 10 req/s with a
        // burst of 20, and polling at exactly the refill rate (10/s) is
        // flaky under GCRA jitter. A 429 is treated as "not yet" rather
        // than a failure — the job state is what this helper pins.
        for _ in 0..attempts {
            let (status, value) = get_job(app.clone(), id).await;
            if status == StatusCode::TOO_MANY_REQUESTS {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            assert_eq!(status, StatusCode::OK);
            if value.get("status").and_then(|s| s.as_str()) == Some(wanted) {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("job {id} did not reach status {wanted}");
    }

    /// Wait until a job reaches a status, as one JWT principal.
    /// Same polling contract as `wait_for_status`, with an
    /// authorization header (open-mode polling would get 401 when
    /// auth is configured).
    async fn wait_for_status_as(
        app: Router,
        id: Uuid,
        wanted: &str,
        attempts: u32,
        token: &str,
    ) -> serde_json::Value {
        for _ in 0..attempts {
            let (status, value) = get_job_as(app.clone(), id, token).await;
            if status == StatusCode::TOO_MANY_REQUESTS {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            assert_eq!(status, StatusCode::OK);
            if value.get("status").and_then(|s| s.as_str()) == Some(wanted) {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("job {id} did not reach status {wanted}");
    }

    fn python_body(code: &str) -> serde_json::Value {
        serde_json::json!({"language": "python", "code": code})
    }

    #[tokio::test]
    async fn async_job_completes_end_to_end() {
        let app = router(Arc::new(Runtime::default()));
        let (status, id) = submit_async(app.clone(), python_body("print('hello')"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.expect("job id");
        let value = wait_for_status(app.clone(), id, "completed", 100).await;
        assert_eq!(
            value["result"]["stdout"].as_str().unwrap(),
            "hello\n",
            "{value}"
        );
    }

    #[tokio::test]
    async fn health_reports_region_header() {
        // Phase 29: /health body stays "ok"; region rides in a header.
        let app = router(Arc::new(Runtime::default()));
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let region = response
            .headers()
            .get("x-cortexenv-region")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        assert!(!region.is_empty(), "region header must be present");
    }

    #[tokio::test]
    async fn external_worker_mode_queues_for_claim_and_sees_completion() {
        // Phase 29: with external workers on, this process does not
        // execute the job; a second store instance (the worker)
        // claims and completes it, and the API reads the result
        // through disk.
        let dir = std::env::temp_dir().join(format!("cortexenv-ext-{}", Uuid::new_v4()));
        let (app, state) = server_with_data_dir(Arc::new(Runtime::default()), None, None, 4, &dir);
        state.external_workers.store(true, Ordering::Relaxed);
        let (status, id) = submit_async(app.clone(), python_body("print('ext')"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.expect("job id");
        // Give a (buggy) in-process dispatcher a chance to run it.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let record = state.jobs.get(&id).expect("job record");
        assert_eq!(record.state, JobState::Queued, "API must not execute it");
        assert!(record.region.is_some(), "region stamp must be set");

        // Simulate the external worker process.
        let worker_store = JobStore::open_worker(&dir, 100).unwrap();
        assert!(crate::worker::try_claim(&dir, &id, "worker-test"));
        worker_store
            .transition(&id, JobState::Starting, None, None)
            .unwrap();
        worker_store
            .transition(&id, JobState::Running, None, None)
            .unwrap();
        worker_store
            .transition(
                &id,
                JobState::Completed,
                Some(ExecutionResult {
                    id,
                    exit_code: Some(0),
                    stdout: "ext\n".into(),
                    stderr: String::new(),
                    timed_out: false,
                    duration_ms: 1,
                    completed_at: chrono::Utc::now(),
                    artifacts: Vec::new(),
                }),
                None,
            )
            .unwrap();
        crate::worker::release_claim(&dir, &id);

        let value = wait_for_status(app.clone(), id, "completed", 20).await;
        assert_eq!(value["status"], "completed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn guest_output_redaction_is_opt_in() {
        // Phase 27 (TODO 238): guest stdout/stderr stay byte-faithful by
        // default; with CORTEXENV_REDACT_GUEST_OUTPUT on, secrets in
        // guest output are redacted before the result is returned.
        let code =
            "import sys; print('api_key=supersecret123'); print('token=abc123', file=sys.stderr)";

        let state = run_test_state(None, None);
        let (app, _) = router_from_state(Arc::new(state));
        let (status, value) = post_json_value(app, "/v1/execute", python_body(code)).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["stdout"], "api_key=supersecret123\n", "{value}");
        assert_eq!(value["stderr"], "token=abc123\n", "{value}");

        let state = run_test_state(None, None);
        state.redact_guest_output.store(true, Ordering::Relaxed);
        let (app, _) = router_from_state(Arc::new(state));
        let (status, value) = post_json_value(app, "/v1/execute", python_body(code)).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["stdout"], "api_key=[REDACTED]\n", "{value}");
        assert_eq!(value["stderr"], "token=[REDACTED]\n", "{value}");
    }

    #[tokio::test]
    async fn async_job_nonzero_exit_reports_failed() {
        // Phase 17 regression test: a program that exits non-zero is a
        // failed job, not a completed one. The exit code and stderr are
        // preserved on the record, and the single-job GET names the
        // exit code in its error.
        let app = router(Arc::new(Runtime::default()));
        let (status, id) = submit_async(
            app.clone(),
            python_body("raise RuntimeError(\"boom\")"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.expect("job id");
        let value = wait_for_status(app.clone(), id, "failed", 100).await;
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("execution exited with code 1"),
            "{value}"
        );
        // Phase 17: the failed shape keeps the result, so the single-job
        // GET exposes the exit code and the traceback directly.
        assert_eq!(value["result"]["exit_code"].as_i64().unwrap(), 1);
        assert!(
            value["result"]["stderr"]
                .as_str()
                .unwrap()
                .contains("RuntimeError"),
            "{value}"
        );
        // The list endpoint returns the full record: state failed,
        // result kept with the exit code and the traceback.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/executions?limit=100")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let page: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let record = page["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"].as_str() == Some(&id.to_string()))
            .expect("failed job must be listed");
        assert_eq!(record["state"].as_str().unwrap(), "failed");
        assert_eq!(record["result"]["exit_code"].as_i64().unwrap(), 1);
        assert!(
            record["result"]["stderr"]
                .as_str()
                .unwrap()
                .contains("RuntimeError"),
            "{record}"
        );
        assert!(
            record["error"]
                .as_str()
                .unwrap()
                .contains("execution exited with code 1"),
            "{record}"
        );
    }

    async fn wait_for_started(app: Router, wanted: u64, attempts: u32) {
        for _ in 0..attempts {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/metrics")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let text = String::from_utf8(body.to_vec()).unwrap();
            let line = format!("cortexenv_executions_started_total {wanted}");
            if text.lines().any(|l| l == line) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("executions_started_total did not reach {wanted}");
    }

    #[tokio::test]
    async fn async_job_cancel_queued_then_running() {
        let app = router_with_queue_capacity(Arc::new(Runtime::default()), None, None, 1, 2);
        let (status, slow_id) = submit_async(
            app.clone(),
            serde_json::json!({"language": "python", "code": "import time; time.sleep(10)", "limits": {"timeout_ms": 30000, "cpu_quota_millis": 1000, "memory_bytes": 134217728, "process_count": 32, "file_descriptors": 64, "output_bytes": 1048576}}),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let slow_id = slow_id.unwrap();
        // Wait until the slow job is actually running (queue drained).
        wait_for_started(app.clone(), 1, 50).await;
        let (status, queued_id) =
            submit_async(app.clone(), python_body("print('queued')"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let queued_id = queued_id.unwrap();
        // Cancel the queued job.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{queued_id}/cancel"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = wait_for_status(app.clone(), queued_id, "failed", 50).await;
        assert!(
            value["error"].as_str().unwrap().contains("cancelled"),
            "{value}"
        );
        // Cancel the running job too.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{slow_id}/cancel"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value = wait_for_status(app.clone(), slow_id, "failed", 50).await;
        assert!(
            value["error"].as_str().unwrap().contains("cancelled"),
            "{value}"
        );
    }

    #[tokio::test]
    async fn async_idempotency_key_returns_same_job() {
        let app = router(Arc::new(Runtime::default()));
        let body = python_body("print('once')");
        let (status, first) = submit_async(app.clone(), body.clone(), Some("key-1")).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let first = first.unwrap();
        let (status, second) = submit_async(app.clone(), body.clone(), Some("key-1")).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(second, Some(first));
        let (status, _) = submit_async(
            app.clone(),
            python_body("print('different')"),
            Some("key-1"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn queue_full_rejects_with_503() {
        // Deterministic backpressure test: build a state whose single-slot
        // queue is pre-filled and whose receiver is never polled, so the
        // submit handler's try_send must fail with 503.
        let (job_tx, _rx) = mpsc::channel::<Uuid>(1);
        job_tx.try_send(Uuid::new_v4()).unwrap();
        let state = AppState {
            runtime: Arc::new(Runtime::default()),
            jobs: Arc::new(JobStore::new_memory(10)),
            job_tx,
            queue_depth: Arc::new(AtomicUsize::new(1)),
            queue_closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            running: Arc::new(DashMap::new()),
            held_permits: Arc::new(DashMap::new()),
            in_flight: Arc::new(AtomicUsize::new(0)),
            drain_notify: Arc::new(Notify::new()),
            api_key: None,
            jwt_secret: None,
            metrics: Arc::new(ApiMetrics::default()),
            execution_slots: Arc::new(Semaphore::new(1)),
            principal_execution_quota: Arc::new(PrincipalExecutionQuota::new(10)),
            quota_usage: Arc::new(DurableQuota::new_memory()),
            daily_principal_limit: 0,
            daily_org_limit: 0,
            projects: Arc::new(ProjectStore::new_memory()),
            sessions: Arc::new(MemorySessionStore::new()),
            session_runner: None,
            principal_request_rate_limiter: Arc::new(PrincipalRequestRateLimiter::new(
                PrincipalRequestRateConfig {
                    requests_per_second: 100,
                    burst: 100,
                },
                10,
                Duration::from_secs(60),
                Duration::from_secs(1),
            )),
            audit: Arc::new(AuditLog::new_memory()),
            approvals: Arc::new(ApprovalStore::new()),
            require_delete_approval: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            redact_guest_output: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            principals: Arc::new(Vec::new()),
            seen_principals: Arc::new(dashmap::DashSet::new()),
            region: Arc::new("local".into()),
            external_workers: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            queue_capacity: 128,
            redis_queue: None,
        };
        let result = execute_async(
            State(state),
            Extension(None),
            axum::http::HeaderMap::new(),
            Json(python_body("print('queued')")),
        )
        .await;
        let error = result.expect_err("full queue must reject the submission");
        assert_eq!(error.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.1, "job queue is full");
    }

    #[tokio::test]
    async fn list_executions_paginates() {
        let app = router(Arc::new(Runtime::default()));
        let mut ids = Vec::new();
        for i in 0..3 {
            let (status, id) =
                submit_async(app.clone(), python_body(&format!("print({i})")), None).await;
            assert_eq!(status, StatusCode::ACCEPTED);
            ids.push(id.unwrap());
        }
        for id in &ids {
            wait_for_status(app.clone(), *id, "completed", 100).await;
        }
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/executions?limit=2")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let page1: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(page1["jobs"].as_array().unwrap().len(), 2);
        let cursor = page1["next_cursor"].as_str().unwrap().to_string();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/executions?limit=2&cursor={cursor}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let page2: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(page2["jobs"].as_array().unwrap().len(), 1);
        assert!(page2["next_cursor"].is_null());
    }

    #[tokio::test]
    async fn artifact_upload_download_round_trip() {
        let app = router(Arc::new(Runtime::default()));
        let (status, id) = submit_async(app.clone(), python_body("print('ok')"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.unwrap();
        wait_for_status(app.clone(), id, "completed", 100).await;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{id}/artifacts"))
                    .header("x-artifact-name", "notes.txt")
                    .header("content-type", "text/plain")
                    .body(Body::from("hello artifact"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let entry: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let sha256 = entry["sha256"].as_str().unwrap().to_string();
        assert_eq!(entry["size_bytes"], 14);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/artifacts/{sha256}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"hello artifact");
    }

    #[tokio::test]
    async fn durable_jobs_survive_router_rebuild() {
        let dir = std::env::temp_dir().join(format!("cortexenv-api-{}", Uuid::new_v4()));
        let (app, _state) = server_with_data_dir(Arc::new(Runtime::default()), None, None, 4, &dir);
        let (status, id) = submit_async(app.clone(), python_body("print('durable')"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.unwrap();
        wait_for_status(app.clone(), id, "completed", 100).await;
        drop(app);
        drop(_state);
        let (app2, _state2) =
            server_with_data_dir(Arc::new(Runtime::default()), None, None, 4, &dir);
        let (status, value) = get_job(app2, id).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["status"], "completed");
        assert_eq!(value["result"]["stdout"], "durable\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sync_execute_collects_requested_artifacts() {
        let dir = std::env::temp_dir().join(format!("cortexenv-api-{}", Uuid::new_v4()));
        let (app, _state) = server_with_data_dir(Arc::new(Runtime::default()), None, None, 4, &dir);
        let body = serde_json::json!({
            "schema_version": "v1",
            "id": Uuid::new_v4(),
            "runtime": "python",
            // Binary mode on purpose (Phase 21): Python text mode
            // translates `\n` to `\r\n` when writing on Windows, which
            // is unrelated to artifact collection; binary mode keeps
            // the asserted bytes identical on every platform. Artifact
            // bytes are user data and stay byte-faithful.
            "code": "open('report.csv', 'wb').write(b'a,b\\n1,2\\n')",
            "artifacts": [{"path": "report.csv", "media_type": "text/csv"}],
            "target": "local"
        });
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/execute")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let result: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(result["artifacts"].as_array().unwrap().len(), 1);
        let sha256 = result["artifacts"][0]["sha256"]
            .as_str()
            .unwrap()
            .to_string();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/artifacts/{sha256}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"a,b\n1,2\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn delete_execution_removes_terminal_job() {
        let app = router(Arc::new(Runtime::default()));
        let (status, id) = submit_async(app.clone(), python_body("print('bye')"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.unwrap();
        wait_for_status(app.clone(), id, "completed", 100).await;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/v1/executions/{id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let (status, _) = get_job(app, id).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    async fn post_json_value(
        app: Router,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value =
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    #[tokio::test]
    async fn approval_lifecycle_request_approve_list_get_deny() {
        let app = router(Arc::new(Runtime::default()));
        let (status, created) = post_json_value(
            app.clone(),
            "/v1/approvals",
            serde_json::json!({
                "action": "finalize_result",
                "target": "job-abc",
                "reason": "numbers verified against execution output"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["status"], "pending");
        assert_eq!(created["action"], "finalize_result");
        let id = created["id"].as_str().unwrap().to_string();

        let (status, listed) = post_json_value(
            app.clone(),
            "/v1/approvals",
            serde_json::json!({
                "action": "export_data", "target": "sales.csv", "reason": "share with team"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let export_id = listed["id"].as_str().unwrap().to_string();

        // Approve the first, deny the second.
        let (status, approved) = post_json_value(
            app.clone(),
            &format!("/v1/approvals/{id}/approve"),
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{approved}");
        assert_eq!(approved["status"], "approved");
        assert!(approved["decided_by"].is_string());
        // A decided approval cannot be decided again.
        let (status, _) = post_json_value(
            app.clone(),
            &format!("/v1/approvals/{id}/deny"),
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, denied) = post_json_value(
            app.clone(),
            &format!("/v1/approvals/{export_id}/deny"),
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{denied}");
        assert_eq!(denied["status"], "denied");

        // List shows both, newest first.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/approvals")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let list: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(list["approvals"].as_array().unwrap().len(), 2);

        // Missing target/reason is rejected.
        let (status, _) = post_json_value(
            app.clone(),
            "/v1/approvals",
            serde_json::json!({"action": "delete_job", "target": "", "reason": "x"}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Unknown approval id is 404.
        let (status, _) = post_json_value(
            app.clone(),
            &format!("/v1/approvals/{}/approve", Uuid::new_v4()),
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn delete_gate_blocks_without_approval_and_allows_with_it() {
        let (app, state) = server(Arc::new(Runtime::default()));
        state.require_delete_approval.store(true, Ordering::Relaxed);
        let (status, id) = submit_async(app.clone(), python_body("print('bye')"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.unwrap();
        wait_for_status(app.clone(), id, "completed", 100).await;

        // No approval header: blocked + counted.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/v1/executions/{id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        // Approval for the wrong job: still blocked.
        let (status, wrong) = post_json_value(
            app.clone(),
            "/v1/approvals",
            serde_json::json!({
                "action": "delete_job",
                "job_id": Uuid::new_v4(),
                "target": format!("job {id}"),
                "reason": "cleanup"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let wrong_id = wrong["id"].as_str().unwrap();
        let (status, _) = post_json_value(
            app.clone(),
            &format!("/v1/approvals/{wrong_id}/approve"),
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/v1/executions/{id}"))
                    .header("x-approval-id", wrong_id)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);

        // Correct approval: delete succeeds, and the approval is spent.
        let (status, record) = post_json_value(
            app.clone(),
            "/v1/approvals",
            serde_json::json!({
                "action": "delete_job",
                "job_id": id,
                "target": format!("job {id}"),
                "reason": "cleanup"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let approval_id = record["id"].as_str().unwrap().to_string();
        let (status, _) = post_json_value(
            app.clone(),
            &format!("/v1/approvals/{approval_id}/approve"),
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/v1/executions/{id}"))
                    .header("x-approval-id", approval_id)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let (status, _) = get_job(app, id).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// TODO 172 — startup timeout: a freshly built server must answer
    /// /health on a real listener within the deadline. (Startup has no
    /// configured deadline in main.rs — bind + router build is fast and
    /// this test pins that it stays fast; a hang here fails the test
    /// via the 10 s poll deadline instead of hanging the suite.)
    #[tokio::test]
    async fn server_becomes_healthy_within_deadline() {
        let (app, _state) = server(Arc::new(Runtime::default()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let serve = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = reqwest::Client::new();
        let started = std::time::Instant::now();
        let deadline = Duration::from_secs(10);
        loop {
            if let Ok(response) = client.get(format!("http://{addr}/health")).send().await {
                if response.status().is_success() {
                    assert_eq!(response.text().await.unwrap().trim(), "ok");
                    break;
                }
            }
            assert!(
                started.elapsed() < deadline,
                "server did not become healthy within 10 s"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            started.elapsed() < deadline,
            "health became ready only after the deadline"
        );
        serve.abort();
    }

    /// TODO 172 — shutdown drain: a 2 s in-flight job finishes and
    /// `AppState::shutdown` reports drained within the grace period.
    /// The elapsed-time assertion is the point: without it the test
    /// would pass even if `shutdown` returned instantly (the job
    /// completes on its own ~2 s later). `shutdown` must take ~2 s
    /// because it waited for the job.
    #[tokio::test]
    async fn shutdown_drains_in_flight_job() {
        let (app, state) = server(Arc::new(Runtime::default()));
        let (status, id) =
            submit_async(app.clone(), python_body("import time\ntime.sleep(2)"), None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.expect("job id");
        wait_for_in_flight(&state, 100).await;
        let started = std::time::Instant::now();
        let drained = state.shutdown(Duration::from_secs(10)).await;
        assert!(drained, "shutdown should drain a 2 s job within 10 s");
        assert!(
            started.elapsed() >= Duration::from_millis(1000),
            "shutdown returned in {:?}, it did not wait for the 2 s job",
            started.elapsed()
        );
        let value = wait_for_status(app.clone(), id, "completed", 100).await;
        assert_eq!(value["status"], "completed");
    }

    /// TODO 172 — shutdown grace expiry: a 30 s in-flight job is still
    /// running when a 200 ms grace period expires, so `shutdown`
    /// reports not-drained. The job is cancelled afterwards so no stray
    /// child outlives the test.
    #[tokio::test]
    async fn shutdown_grace_expiry_reports_not_drained() {
        let (app, state) = server(Arc::new(Runtime::default()));
        let (status, id) = submit_async(
            app.clone(),
            python_body("import time\ntime.sleep(30)"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let id = id.expect("job id");
        wait_for_in_flight(&state, 100).await;
        let drained = state.shutdown(Duration::from_millis(200)).await;
        assert!(
            !drained,
            "shutdown with 200 ms grace must report a 30 s job as not drained"
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{id}/cancel"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        // Cancelling a running job lands in "failed" with "cancelled"
        // in the error — the established contract pinned by
        // async_job_cancel_queued_then_running (the abort kills the
        // child; only a Queued/Starting cancel reaches "cancelled").
        let value = wait_for_status(app.clone(), id, "failed", 150).await;
        assert!(
            value["error"].as_str().unwrap().contains("cancelled"),
            "{value}"
        );
    }

    /// One HTTP call with an optional JWT, returning status + parsed body.
    async fn authed_request(
        app: Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
            None => request.body(Body::empty()).unwrap(),
        };
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value =
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or(serde_json::Value::Null);
        (status, value)
    }

    #[tokio::test]
    async fn projects_crud_round_trip() {
        let app = router(Arc::new(Runtime::default()));
        // Empty name is rejected.
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            "/v1/projects",
            None,
            Some(serde_json::json!({"name": "  "})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Create with defaults: daily limit 100, storage 1 GiB.
        let (status, created) = authed_request(
            app.clone(),
            "POST",
            "/v1/projects",
            None,
            Some(serde_json::json!({"name": "alpha", "org": "org-1"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["name"], "alpha");
        assert_eq!(created["org"], "org-1");
        assert_eq!(created["owner"], "anonymous");
        assert_eq!(created["daily_execution_limit"], 100);
        assert_eq!(created["storage_limit_bytes"], 1024 * 1024 * 1024);
        assert_eq!(created["members"].as_array().unwrap().len(), 0);
        let id = created["id"].as_str().unwrap().to_string();

        let (status, got) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(got["id"], id);
        let (status, listed) = authed_request(app.clone(), "GET", "/v1/projects", None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed.as_array().unwrap().len(), 1);
        // Unknown project is 404.
        let (status, _) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{}", Uuid::new_v4()),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // Delete, then it is gone.
        let (status, _) = authed_request(
            app.clone(),
            "DELETE",
            &format!("/v1/projects/{id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{id}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn project_members_are_managed_by_owner_or_operator() {
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let operator = mint_jwt("op", &["operator"], secret);
        let alice = mint_jwt("alice", &["developer"], secret);
        let bob = mint_jwt("bob", &[], secret);
        let app =
            router_with_auth_config(Arc::new(Runtime::default()), None, Some(secret.into()), 4);
        // A plain user cannot create a project.
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            "/v1/projects",
            Some(&bob),
            Some(serde_json::json!({"name": "nope"})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // The operator creates one (owner jwt:op).
        let (status, created) = authed_request(
            app.clone(),
            "POST",
            "/v1/projects",
            Some(&operator),
            Some(serde_json::json!({"name": "alpha"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["owner"], "jwt:op");
        // A non-member cannot see it; a member can.
        let (status, _) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{id}"),
            Some(&bob),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // Unknown role is rejected.
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            &format!("/v1/projects/{id}/members"),
            Some(&operator),
            Some(serde_json::json!({"principal": "jwt:alice", "role": "wizard"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // The owner cannot be added as a member.
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            &format!("/v1/projects/{id}/members"),
            Some(&operator),
            Some(serde_json::json!({"principal": "jwt:op", "role": "user"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Add Alice as a developer member.
        let (status, updated) = authed_request(
            app.clone(),
            "POST",
            &format!("/v1/projects/{id}/members"),
            Some(&operator),
            Some(serde_json::json!({"principal": "jwt:alice", "role": "developer"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["members"].as_array().unwrap().len(), 1);
        assert_eq!(updated["members"][0]["principal"], "jwt:alice");
        assert_eq!(updated["members"][0]["role"], "developer");
        // Alice can now see the project; Bob still cannot.
        let (status, _) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{id}"),
            Some(&alice),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{id}"),
            Some(&bob),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // A member who is not the owner cannot manage members.
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            &format!("/v1/projects/{id}/members"),
            Some(&alice),
            Some(serde_json::json!({"principal": "jwt:bob", "role": "user"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // The owner cannot be removed; removing Alice works, twice fails.
        let (status, _) = authed_request(
            app.clone(),
            "DELETE",
            &format!("/v1/projects/{id}/members/jwt:op"),
            Some(&operator),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = authed_request(
            app.clone(),
            "DELETE",
            &format!("/v1/projects/{id}/members/jwt:alice"),
            Some(&operator),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = authed_request(
            app.clone(),
            "DELETE",
            &format!("/v1/projects/{id}/members/jwt:alice"),
            Some(&operator),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn project_membership_changes_are_audited() {
        // Phase 18 (TODO 236): project membership is an authorization-
        // policy change, and its mutation endpoints already record audit
        // events (Phase 16 wired them); this test pins that the events
        // actually land in the hash-chained log with the acting
        // principal. Project create/delete are covered too — they were
        // already audited as well, so nothing is duplicated here.
        // There is still no general policy-change endpoint, so general
        // policy-change events remain unaudited (see TODO 236).
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let operator = mint_jwt("op", &["operator"], secret);
        let (app, state) = router_with_auth_config_and_state(
            Arc::new(Runtime::default()),
            None,
            Some(secret.into()),
            4,
        );
        let (status, created) = authed_request(
            app.clone(),
            "POST",
            "/v1/projects",
            Some(&operator),
            Some(serde_json::json!({"name": "audited"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_string();
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            &format!("/v1/projects/{id}/members"),
            Some(&operator),
            Some(serde_json::json!({"principal": "jwt:alice", "role": "developer"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = authed_request(
            app.clone(),
            "DELETE",
            &format!("/v1/projects/{id}/members/jwt:alice"),
            Some(&operator),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = authed_request(
            app.clone(),
            "DELETE",
            &format!("/v1/projects/{id}"),
            Some(&operator),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let (events, _) = state.audit.read(100, None);
        assert!(state.audit.verify(), "audit hash chain must verify");
        let find = |kind: &str| {
            events
                .iter()
                .find(|event| event.event == kind)
                .unwrap_or_else(|| {
                    panic!(
                        "missing audit event {kind}; got {:?}",
                        events.iter().map(|e| &e.event).collect::<Vec<_>>()
                    )
                })
        };
        for kind in [
            crate::audit::kinds::PROJECT_CREATED,
            crate::audit::kinds::PROJECT_MEMBER_ADDED,
            crate::audit::kinds::PROJECT_MEMBER_REMOVED,
            crate::audit::kinds::PROJECT_DELETED,
        ] {
            let event = find(kind);
            assert_eq!(event.actor, "jwt:op", "acting principal must be recorded");
            let detail = event.detail.as_deref().unwrap_or("");
            assert!(
                detail.contains(&id),
                "{kind} detail must name the project: {detail}"
            );
        }
        let added = find(crate::audit::kinds::PROJECT_MEMBER_ADDED);
        assert!(
            added.detail.as_deref().unwrap_or("").contains("jwt:alice"),
            "member-added detail must name the member: {:?}",
            added.detail
        );
        let removed = find(crate::audit::kinds::PROJECT_MEMBER_REMOVED);
        assert!(
            removed
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("jwt:alice"),
            "member-removed detail must name the member: {:?}",
            removed.detail
        );
    }

    #[tokio::test]
    async fn project_policy_changes_are_audited() {
        // Phase 19 (TODO 236): the general policy-change endpoint
        // `PATCH /v1/projects/:id/policy` closes the last gap in the
        // audit item — every authorization-policy mutation (membership
        // since Phase 16, policy here) lands in the hash-chained log
        // with the acting principal and before/after values.
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let operator = mint_jwt("op", &["operator"], secret);
        let alice = mint_jwt("alice", &["developer"], secret);
        let (app, state) = router_with_auth_config_and_state(
            Arc::new(Runtime::default()),
            None,
            Some(secret.into()),
            4,
        );
        let (status, created) = authed_request(
            app.clone(),
            "POST",
            "/v1/projects",
            Some(&operator),
            Some(serde_json::json!({"name": "policy-test"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_string();
        // A member who is not the owner cannot change policy: 404,
        // and no audit event is recorded for the denied attempt.
        let (status, _) = authed_request(
            app.clone(),
            "PATCH",
            &format!("/v1/projects/{id}/policy"),
            Some(&alice),
            Some(serde_json::json!({"daily_execution_limit": 5})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // An empty change is 400.
        let (status, _) = authed_request(
            app.clone(),
            "PATCH",
            &format!("/v1/projects/{id}/policy"),
            Some(&operator),
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // A no-op value (same limit) is 400 too — nothing changed.
        let (status, _) = authed_request(
            app.clone(),
            "PATCH",
            &format!("/v1/projects/{id}/policy"),
            Some(&operator),
            Some(serde_json::json!({"daily_execution_limit": 100})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // The owner/operator change lands: name + both limits.
        let (status, updated) = authed_request(
            app.clone(),
            "PATCH",
            &format!("/v1/projects/{id}/policy"),
            Some(&operator),
            Some(serde_json::json!({
                "name": "renamed",
                "daily_execution_limit": 5,
                "storage_limit_bytes": 1024,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["name"], "renamed");
        assert_eq!(updated["daily_execution_limit"], 5);
        assert_eq!(updated["storage_limit_bytes"], 1024);

        let (events, _) = state.audit.read(100, None);
        assert!(state.audit.verify(), "audit hash chain must verify");
        let changed = events
            .iter()
            .find(|event| event.event == crate::audit::kinds::PROJECT_POLICY_CHANGED)
            .expect("missing project.policy_changed audit event");
        assert_eq!(changed.actor, "jwt:op");
        let detail = changed.detail.as_deref().unwrap_or("");
        assert!(detail.contains(&id), "detail must name the project");
        assert!(
            detail.contains("daily_execution_limit: 100 -> 5"),
            "detail must show the before/after limit: {detail}"
        );
        assert!(
            detail.contains("name: policy-test -> renamed"),
            "detail must show the before/after name: {detail}"
        );
    }

    #[tokio::test]
    async fn project_daily_quota_enforced_on_sync_and_async_execute() {
        let app = router(Arc::new(Runtime::default()));
        let (status, created) = authed_request(
            app.clone(),
            "POST",
            "/v1/projects",
            None,
            Some(serde_json::json!({"name": "limited", "daily_execution_limit": 1})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_string();
        let mut body = python_body("print('one')");
        body["project_id"] = serde_json::json!(id);
        // First sync execution under the project runs.
        let (status, _) =
            authed_request(app.clone(), "POST", "/v1/execute", None, Some(body.clone())).await;
        assert_eq!(status, StatusCode::OK);
        // Second sync execution hits the project daily limit: 429.
        let (status, value) =
            authed_request(app.clone(), "POST", "/v1/execute", None, Some(body.clone())).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{value}");
        // The project quota endpoint reports usage vs limit.
        let (status, quota) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{id}/quota"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(quota["executions_today"], 1);
        assert_eq!(quota["daily_execution_limit"], 1);
        assert_eq!(quota["storage_bytes_used"], 0);
        // Async submission under the exhausted project is also 429.
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            "/v1/execute/async",
            None,
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        // Unknown project is 404; malformed project id is 400.
        let mut unknown = python_body("print('x')");
        unknown["project_id"] = serde_json::json!(Uuid::new_v4().to_string());
        let (status, _) =
            authed_request(app.clone(), "POST", "/v1/execute", None, Some(unknown)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let mut malformed = python_body("print('x')");
        malformed["project_id"] = serde_json::json!("not-a-uuid");
        let (status, _) =
            authed_request(app.clone(), "POST", "/v1/execute", None, Some(malformed)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn project_membership_gates_execution_and_quota() {
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let operator = mint_jwt("op", &["operator"], secret);
        let alice = mint_jwt("alice", &["developer"], secret);
        let bob = mint_jwt("bob", &[], secret);
        let app =
            router_with_auth_config(Arc::new(Runtime::default()), None, Some(secret.into()), 4);
        let (status, created) = authed_request(
            app.clone(),
            "POST",
            "/v1/projects",
            Some(&operator),
            Some(serde_json::json!({"name": "alpha"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_string();
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            &format!("/v1/projects/{id}/members"),
            Some(&operator),
            Some(serde_json::json!({"principal": "jwt:alice", "role": "developer"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let mut body = python_body("print('member run')");
        body["project_id"] = serde_json::json!(id);
        // Alice (member) runs under the project; Bob (non-member) gets 404.
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            "/v1/execute",
            Some(&alice),
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            "/v1/execute",
            Some(&bob),
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // Bob cannot read the project quota either; Alice can, and it
        // shows her one execution.
        let (status, _) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{id}/quota"),
            Some(&bob),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, quota) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{id}/quota"),
            Some(&alice),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(quota["executions_today"], 1);
        assert_eq!(quota["daily_execution_limit"], 100);
    }

    #[tokio::test]
    async fn project_storage_limit_gates_uploads_and_reports_usage() {
        let secret = "cortexenv-test-secret-that-is-at-least-32-bytes";
        let operator = mint_jwt("op", &["operator"], secret);
        let alice = mint_jwt("alice", &["developer"], secret);
        let app =
            router_with_auth_config(Arc::new(Runtime::default()), None, Some(secret.into()), 4);
        let (status, created) = authed_request(
            app.clone(),
            "POST",
            "/v1/projects",
            Some(&operator),
            Some(serde_json::json!({
                "name": "tiny",
                "daily_execution_limit": 0,
                "storage_limit_bytes": 10
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created["id"].as_str().unwrap().to_string();
        let (status, _) = authed_request(
            app.clone(),
            "POST",
            &format!("/v1/projects/{id}/members"),
            Some(&operator),
            Some(serde_json::json!({"principal": "jwt:alice", "role": "developer"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // Run one async job under the project.
        let mut body = python_body("print('ok')");
        body["project_id"] = serde_json::json!(id);
        let (status, job_id) = submit_async_as(app.clone(), body, &alice).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let job_id = job_id.expect("job id");
        wait_for_status_as(app.clone(), job_id, "completed", 100, &alice).await;
        // A 5-byte upload fits; the quota endpoint reports 5 bytes used.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{job_id}/artifacts"))
                    .header("authorization", format!("Bearer {alice}"))
                    .header("x-artifact-name", "a.txt")
                    .header("content-type", "text/plain")
                    .body(Body::from("12345"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let (status, quota) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{id}/quota"),
            Some(&alice),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(quota["storage_bytes_used"], 5);
        assert_eq!(quota["storage_limit_bytes"], 10);
        assert_eq!(quota["executions_today"], 1);
        // A further 6 bytes would exceed the 10-byte limit: 413, and
        // usage is unchanged.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{job_id}/artifacts"))
                    .header("authorization", format!("Bearer {alice}"))
                    .header("x-artifact-name", "b.txt")
                    .header("content-type", "text/plain")
                    .body(Body::from("123456"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let (status, quota) = authed_request(
            app.clone(),
            "GET",
            &format!("/v1/projects/{id}/quota"),
            Some(&alice),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(quota["storage_bytes_used"], 5);
    }
}
