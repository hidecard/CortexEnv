//! Durable job records, artifacts, and data-directory lifecycle.
//!
//! Phase 5 replaces the in-memory-only async job store with a file-backed
//! store so jobs, results, and artifacts survive a service restart. The
//! layout under the data directory (`CORTEXENV_DATA_DIR`) is:
//!
//! ```text
//! schema.json                  {"schema_version": 2}
//! jobs/<uuid>.json             one JobRecord per job (atomic tmp+rename)
//! idempotency/<sha256>.json    {"job_id", "request_hash"}
//! artifacts/<sha256>           content-addressed artifact bytes
//! artifacts/<sha256>.json      artifact metadata (owner, expiry)
//! workers/heartbeat-<n>.json   worker heartbeat timestamps
//! claims/<uuid>.claim          worker job claims (Phase 29)
//! backups/pre-migration-<ts>/  full copy taken before a schema migration
//! audit/audit.jsonl            append-only audit log (Phase 6)
//! ```
//!
//! With no data directory configured the store keeps everything in memory
//! and behaves like the previous in-memory store (existing tests use this
//! mode). Durability is best-effort on filesystems that do not support
//! `fsync` on directories; the record write itself is atomic (tmp file +
//! rename) on every platform.

use chrono::{DateTime, Utc};
use dashmap::DashMap;
use sandbox_common::{
    contract::{ArtifactManifestEntry, JobState},
    ExecutionRequest, ExecutionResult,
};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// Unique tmp path for an atomic tmp+rename write (Phase 17).
///
/// The old `tmp-{pid}` name was shared by every concurrent persist of
/// the same file: two threads writing it raced, and the loser's
/// `rename` failed with ENOENT — surfaced as a 500 on cancel, because
/// the rate-limiter fix let the cancel land while the worker was still
/// persisting the job's first transitions. A process-wide counter
/// makes every tmp name unique, so concurrent persists can only
/// last-writer-win, never fail. Used by the job, idempotency,
/// project, and quota stores.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn unique_tmp_path(path: &Path) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("tmp-{}-{n}", std::process::id()))
}

/// Current on-disk schema version.
pub const SCHEMA_VERSION: u32 = 2;
/// Schema version of records written before Phase 5 added attempts/artifacts.
pub const SCHEMA_VERSION_V1: u32 = 1;
/// Maximum artifact bytes stored per artifact (matches the runtime cap).
pub const MAX_ARTIFACT_BYTES: u64 = 10 * 1024 * 1024;
/// Default job retention for terminal jobs, in days.
pub const DEFAULT_JOB_RETENTION_DAYS: u64 = 30;
/// Default artifact time-to-live, in days.
pub const DEFAULT_ARTIFACT_TTL_DAYS: u64 = 30;

/// One durable job record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    /// Stable job identifier (also the execution request id).
    pub id: Uuid,
    /// Owning principal (`jwt:<sub>` or `api-key`), if authenticated.
    #[serde(default)]
    pub owner: Option<String>,
    /// Project the job ran under, if any (Phase 16). Used to rebuild
    /// per-project daily counts and to attribute artifact storage.
    #[serde(default)]
    pub project_id: Option<Uuid>,
    /// Lifecycle state.
    pub state: JobState,
    /// Original execution request (needed for retry and re-queue).
    pub request: ExecutionRequest,
    /// Result once the job completed or timed out.
    #[serde(default)]
    pub result: Option<ExecutionResult>,
    /// Sanitized failure message once the job failed.
    #[serde(default)]
    pub error: Option<String>,
    /// Attempts used so far (1-based once started).
    #[serde(default)]
    pub attempts: u32,
    /// Maximum attempts for transient (infrastructure) failures.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    /// Client idempotency key, if one was supplied.
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Whether cancellation was requested while the job was running.
    #[serde(default)]
    pub cancel_requested: bool,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last state-change time.
    pub updated_at: DateTime<Utc>,
    /// First start time.
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    /// Terminal-state time.
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
    /// Queue wait in milliseconds (enqueue to first start).
    #[serde(default)]
    pub queue_wait_ms: Option<u64>,
    /// Region that accepted the job (Phase 29, `CORTEXENV_REGION`).
    /// `None` for records written before Phase 29.
    #[serde(default)]
    pub region: Option<String>,
}

fn default_max_attempts() -> u32 {
    3
}

impl JobRecord {
    /// Create a fresh queued record.
    pub fn new_queued(
        id: Uuid,
        owner: Option<String>,
        request: ExecutionRequest,
        idempotency_key: Option<String>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id,
            owner,
            project_id: None,
            state: JobState::Queued,
            request,
            result: None,
            error: None,
            attempts: 0,
            max_attempts: default_max_attempts(),
            idempotency_key,
            cancel_requested: false,
            created_at: now,
            updated_at: now,
            started_at: None,
            finished_at: None,
            queue_wait_ms: None,
            region: None,
        }
    }

    /// Whether the job is in a terminal state.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.state,
            JobState::Completed
                | JobState::Failed
                | JobState::TimedOut
                | JobState::Cancelled
                | JobState::Expired
        )
    }
}

/// Whether a state transition is legal.
pub fn transition_allowed(from: JobState, to: JobState) -> bool {
    use JobState::*;
    matches!(
        (from, to),
        (Queued, Starting)
            | (Queued, Cancelled)
            | (Queued, Expired)
            | (Starting, Running)
            | (Starting, Failed)
            | (Starting, TimedOut)
            | (Starting, Cancelled)
            | (Running, Completed)
            | (Running, Failed)
            | (Running, TimedOut)
            | (Running, Cancelled)
            // Retry: a transient failure returns the job to the queue.
            | (Running, Queued)
            | (Starting, Queued)
    )
}

/// Errors from the durable store.
#[derive(Debug)]
pub enum StoreError {
    /// The job does not exist.
    NotFound,
    /// The transition is not legal from the current state.
    IllegalTransition {
        /// Current state.
        from: JobState,
        /// Requested state.
        to: JobState,
    },
    /// The job already exists.
    AlreadyExists,
    /// Filesystem or serialization failure.
    Io(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "job not found"),
            Self::IllegalTransition { from, to } => {
                write!(f, "illegal job transition {from:?} -> {to:?}")
            }
            Self::AlreadyExists => write!(f, "job already exists"),
            Self::Io(message) => write!(f, "job store I/O error: {message}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Idempotency-key lookup entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct IdempotencyEntry {
    job_id: Uuid,
    request_hash: String,
}

/// Artifact metadata stored next to the content-addressed bytes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactMeta {
    /// SHA-256 of the bytes; also the file name under `artifacts/`.
    pub sha256: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// Media type supplied by the client or the runtime.
    pub media_type: String,
    /// Owning principal, if authenticated.
    #[serde(default)]
    pub owner: Option<String>,
    /// Job that produced the artifact, if any.
    #[serde(default)]
    pub job_id: Option<Uuid>,
    /// Project the artifact is attributed to, if the producing job ran
    /// under a project (Phase 16). Sums to the project's storage usage.
    #[serde(default)]
    pub project_id: Option<Uuid>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Expiry time (retention sweep deletes at or after this).
    pub expires_at: DateTime<Utc>,
}

/// Durable (or in-memory) job store.
///
/// All mutations update the in-memory map first and then persist the
/// affected record; a crash between the two is repaired at open time by
/// orphan recovery (jobs left `Running`/`Starting` become `Failed` with an
/// "interrupted by service restart" error, jobs left `Queued` are re-queued
/// by the caller).
pub struct JobStore {
    dir: Option<PathBuf>,
    jobs: DashMap<Uuid, JobRecord>,
    completed_order: Mutex<VecDeque<Uuid>>,
    max_completed: usize,
    /// Artifact bytes kept in memory when no data directory is configured.
    memory_artifacts: DashMap<String, (ArtifactMeta, Vec<u8>)>,
    /// Idempotency entries kept in memory when no data directory is set.
    memory_idempotency: DashMap<String, IdempotencyEntry>,
}

impl JobStore {
    /// Open (or create) a file-backed store, running orphan recovery and
    /// schema migration. A missing data directory is created.
    pub fn open(dir: &Path, max_completed: usize) -> Result<Self, StoreError> {
        fs::create_dir_all(dir.join("jobs")).map_err(|e| StoreError::Io(e.to_string()))?;
        fs::create_dir_all(dir.join("idempotency")).map_err(|e| StoreError::Io(e.to_string()))?;
        fs::create_dir_all(dir.join("artifacts")).map_err(|e| StoreError::Io(e.to_string()))?;
        fs::create_dir_all(dir.join("workers")).map_err(|e| StoreError::Io(e.to_string()))?;
        fs::create_dir_all(dir.join("claims")).map_err(|e| StoreError::Io(e.to_string()))?;
        let store = Self {
            dir: Some(dir.to_path_buf()),
            jobs: DashMap::new(),
            completed_order: Mutex::new(VecDeque::new()),
            max_completed: max_completed.clamp(1, 100_000),
            memory_artifacts: DashMap::new(),
            memory_idempotency: DashMap::new(),
        };
        store.migrate_if_needed()?;
        store.load_jobs()?;
        store.recover_orphans()?;
        Ok(store)
    }

    /// Open a store as an external worker (Phase 29): loads records
    /// but runs NO orphan recovery and NO migration — the API node
    /// owns those, and a worker opening the store must never mark
    /// another worker's Running job as interrupted.
    pub fn open_worker(dir: &Path, max_completed: usize) -> Result<Self, StoreError> {
        fs::create_dir_all(dir.join("jobs")).map_err(|e| StoreError::Io(e.to_string()))?;
        fs::create_dir_all(dir.join("idempotency")).map_err(|e| StoreError::Io(e.to_string()))?;
        fs::create_dir_all(dir.join("artifacts")).map_err(|e| StoreError::Io(e.to_string()))?;
        fs::create_dir_all(dir.join("workers")).map_err(|e| StoreError::Io(e.to_string()))?;
        fs::create_dir_all(dir.join("claims")).map_err(|e| StoreError::Io(e.to_string()))?;
        let store = Self {
            dir: Some(dir.to_path_buf()),
            jobs: DashMap::new(),
            completed_order: Mutex::new(VecDeque::new()),
            max_completed: max_completed.clamp(1, 100_000),
            memory_artifacts: DashMap::new(),
            memory_idempotency: DashMap::new(),
        };
        store.load_jobs()?;
        Ok(store)
    }

    /// Create an in-memory-only store (no data directory).
    pub fn new_memory(max_completed: usize) -> Self {
        Self {
            dir: None,
            jobs: DashMap::new(),
            completed_order: Mutex::new(VecDeque::new()),
            max_completed: max_completed.clamp(1, 100_000),
            memory_artifacts: DashMap::new(),
            memory_idempotency: DashMap::new(),
        }
    }

    /// Data directory, if this store is durable.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    fn jobs_dir(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join("jobs"))
    }

    fn job_path(&self, id: &Uuid) -> Option<PathBuf> {
        self.jobs_dir().map(|dir| dir.join(format!("{id}.json")))
    }

    /// Atomically write one job record (tmp file + rename + fsync).
    fn persist(&self, record: &JobRecord) -> Result<(), StoreError> {
        let Some(path) = self.job_path(&record.id) else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(record).map_err(|e| StoreError::Io(e.to_string()))?;
        let tmp = unique_tmp_path(&path);
        fs::write(&tmp, &bytes).map_err(|e| StoreError::Io(e.to_string()))?;
        if let Ok(file) = fs::File::open(&tmp) {
            let _ = file.sync_all();
        }
        fs::rename(&tmp, &path).map_err(|e| StoreError::Io(e.to_string()))?;
        if let Ok(dir) = fs::File::open(path.parent().unwrap()) {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    fn delete_persisted(&self, id: &Uuid) {
        if let Some(path) = self.job_path(id) {
            let _ = fs::remove_file(path);
        }
    }

    /// Insert a fresh queued job. Returns false when the id already exists.
    pub fn insert_queued(&self, record: JobRecord) -> Result<bool, StoreError> {
        if self.jobs.contains_key(&record.id) {
            return Ok(false);
        }
        self.persist(&record)?;
        self.jobs.insert(record.id, record);
        Ok(true)
    }

    /// Load one record by id. Durable stores read through to disk
    /// (Phase 29) so transitions made by another process — an
    /// external worker claiming and finishing the job — are visible
    /// without restarting this process. The on-disk record wins;
    /// a missing/unreadable file falls back to the cached copy.
    pub fn get(&self, id: &Uuid) -> Option<JobRecord> {
        if let Some(path) = self.job_path(id) {
            if let Some(record) = fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<JobRecord>(&text).ok())
            {
                self.jobs.insert(record.id, record.clone());
                return Some(record);
            }
        }
        self.jobs.get(id).map(|entry| entry.value().clone())
    }

    /// Reload every job record from disk into the in-memory map
    /// (Phase 29 multi-node workers). Disk wins over the cache;
    /// records deleted by another process are left cached (they are
    /// terminal and retention-owned). Returns records loaded.
    /// No-op for in-memory stores.
    pub fn refresh_from_disk(&self) -> usize {
        let Some(dir) = self.jobs_dir() else {
            return 0;
        };
        let mut loaded = 0;
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "json") {
                    if let Some(record) = fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| serde_json::from_str::<JobRecord>(&text).ok())
                    {
                        self.jobs.insert(record.id, record);
                        loaded += 1;
                    }
                }
            }
        }
        loaded
    }

    /// Queued jobs oldest-first, after a disk refresh. External
    /// workers poll this and claim through `crate::worker`.
    pub fn queued_oldest_first(&self) -> Vec<JobRecord> {
        self.refresh_from_disk();
        let mut queued: Vec<JobRecord> = self
            .jobs
            .iter()
            .map(|entry| entry.value().clone())
            .filter(|record| record.state == JobState::Queued)
            .collect();
        queued.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        queued
    }

    /// Number of queued jobs, after a disk refresh. Used for
    /// queue-capacity backpressure in external-worker mode.
    pub fn queued_count(&self) -> usize {
        self.queued_oldest_first().len()
    }

    /// Load one record only when it belongs to the given owner.
    pub fn get_for_owner(&self, id: &Uuid, owner: Option<&str>) -> Option<JobRecord> {
        self.get(id).filter(|record| match (owner, &record.owner) {
            (None, _) => true,
            (Some(expected), Some(actual)) => expected == actual,
            (Some(_), None) => false,
        })
    }

    /// Apply a legal state transition, persisting the new record.
    pub fn transition(
        &self,
        id: &Uuid,
        to: JobState,
        result: Option<ExecutionResult>,
        error: Option<String>,
    ) -> Result<JobRecord, StoreError> {
        // Phase 29: another process may have moved this job; base
        // the legality check on the on-disk record, not a stale cache.
        let _ = self.get(id);
        let mut entry = self.jobs.get_mut(id).ok_or(StoreError::NotFound)?;
        let from = entry.state;
        if !transition_allowed(from, to) {
            return Err(StoreError::IllegalTransition { from, to });
        }
        let now = Utc::now();
        entry.state = to;
        entry.updated_at = now;
        match to {
            JobState::Starting => {
                entry.started_at = Some(now);
                entry.queue_wait_ms = Some(
                    now.signed_duration_since(entry.created_at)
                        .num_milliseconds()
                        .max(0) as u64,
                );
                entry.attempts += 1;
            }
            JobState::Completed | JobState::Failed | JobState::TimedOut | JobState::Cancelled => {
                entry.finished_at = Some(now);
            }
            _ => {}
        }
        if result.is_some() {
            entry.result = result;
        }
        if error.is_some() {
            entry.error = error;
        }
        if to == JobState::Queued {
            // Retry: clear the terminal bookkeeping of the failed attempt.
            entry.finished_at = None;
            entry.error = None;
        }
        let record = entry.value().clone();
        drop(entry);
        self.persist(&record)?;
        if record.is_terminal() {
            self.note_completed(record.id);
        }
        Ok(record)
    }

    /// Mark cancellation requested (does not change state by itself).
    pub fn request_cancel(&self, id: &Uuid) -> Result<JobRecord, StoreError> {
        // Phase 29: never clobber a terminal record written by an
        // external worker with a stale cached copy.
        if let Some(current) = self.get(id) {
            if current.is_terminal() {
                return Ok(current);
            }
        }
        let mut entry = self.jobs.get_mut(id).ok_or(StoreError::NotFound)?;
        entry.cancel_requested = true;
        entry.updated_at = Utc::now();
        let record = entry.value().clone();
        drop(entry);
        self.persist(&record)?;
        Ok(record)
    }

    /// Delete a job record (and its file). Terminal jobs only.
    pub fn delete(&self, id: &Uuid) -> Result<(), StoreError> {
        let record = self.get(id).ok_or(StoreError::NotFound)?;
        if !record.is_terminal() {
            return Err(StoreError::IllegalTransition {
                from: record.state,
                to: JobState::Expired,
            });
        }
        self.jobs.remove(id);
        self.delete_persisted(id);
        Ok(())
    }

    /// List jobs newest-first, owner-scoped. `cursor` is the id of the last
    /// job of the previous page; returns the next page and its cursor.
    pub fn list(
        &self,
        owner: Option<&str>,
        limit: usize,
        cursor: Option<&str>,
    ) -> (Vec<JobRecord>, Option<String>) {
        // Phase 29: pick up jobs submitted/finished by other
        // processes sharing this data directory.
        self.refresh_from_disk();
        let limit = limit.clamp(1, 100);
        let mut records: Vec<JobRecord> = self
            .jobs
            .iter()
            .map(|entry| entry.value().clone())
            .filter(|record| match (owner, &record.owner) {
                (None, _) => true,
                (Some(expected), Some(actual)) => expected == actual,
                (Some(_), None) => false,
            })
            .collect();
        records.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        let start = match cursor.and_then(|c| Uuid::parse_str(c).ok()) {
            Some(cursor_id) => records
                .iter()
                .position(|record| record.id == cursor_id)
                .map(|pos| pos + 1)
                .unwrap_or(0),
            None => 0,
        };
        let page: Vec<JobRecord> = records.iter().skip(start).take(limit).cloned().collect();
        let next_cursor = if start + page.len() < records.len() {
            page.last().map(|record| record.id.to_string())
        } else {
            None
        };
        (page, next_cursor)
    }

    /// Number of jobs currently stored.
    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    /// Whether the store holds no jobs.
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    fn note_completed(&self, id: Uuid) {
        let mut order = self
            .completed_order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        order.push_back(id);
        while order.len() > self.max_completed {
            if let Some(expired_id) = order.pop_front() {
                let is_completed = self
                    .jobs
                    .get(&expired_id)
                    .is_some_and(|entry| entry.value().is_terminal());
                if is_completed {
                    self.jobs.remove(&expired_id);
                    self.delete_persisted(&expired_id);
                }
            }
        }
    }

    fn load_jobs(&self) -> Result<(), StoreError> {
        let Some(dir) = self.jobs_dir() else {
            return Ok(());
        };
        let entries = fs::read_dir(&dir).map_err(|e| StoreError::Io(e.to_string()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                match fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<JobRecord>(&text).ok())
                {
                    Some(record) => {
                        self.jobs.insert(record.id, record);
                    }
                    None => {
                        tracing::warn!(path = %path.display(), "skipping unreadable job record");
                    }
                }
            }
        }
        Ok(())
    }

    fn recover_orphans(&self) -> Result<(), StoreError> {
        let mut orphaned = Vec::new();
        for entry in self.jobs.iter() {
            let record = entry.value();
            if matches!(record.state, JobState::Running | JobState::Starting) {
                orphaned.push(record.id);
            }
        }
        for id in orphaned {
            let _ = self.transition(
                &id,
                JobState::Failed,
                None,
                Some("interrupted by service restart".into()),
            );
        }
        Ok(())
    }

    // -- idempotency -------------------------------------------------------

    fn idempotency_path(&self, key_hash: &str) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|dir| dir.join("idempotency").join(format!("{key_hash}.json")))
    }

    /// Hash a client idempotency key for use as a file name.
    pub fn idempotency_hash(key: &str) -> String {
        let mut hasher = sha2::Sha256::new();
        hasher.update(key.as_bytes());
        hex::encode(hasher.finalize())
    }

    /// Hash a request for idempotency comparison.
    ///
    /// The request id is excluded: legacy clients do not supply one, so
    /// each parse mints a fresh id, and two identical submissions must
    /// still hash identically.
    pub fn request_hash(request: &ExecutionRequest) -> String {
        let mut hasher = sha2::Sha256::new();
        let canonical = serde_json::json!({
            "language": request.language,
            "code": request.code,
            "limits": request.limits,
            "network": request.network,
            "artifacts": request.artifacts,
        });
        if let Ok(bytes) = serde_json::to_vec(&canonical) {
            hasher.update(bytes);
        }
        hex::encode(hasher.finalize())
    }

    /// Look up a previous job for an idempotency key.
    /// Returns the job id and whether the stored request matches.
    pub fn idempotency_lookup(
        &self,
        key: &str,
        request: &ExecutionRequest,
    ) -> Option<(Uuid, bool)> {
        let hash = Self::idempotency_hash(key);
        if self.dir.is_none() {
            let entry = self.memory_idempotency.get(&hash)?;
            return Some((
                entry.job_id,
                entry.request_hash == Self::request_hash(request),
            ));
        }
        let Some(path) = self.idempotency_path(&hash) else {
            return None;
        };
        let entry: IdempotencyEntry = fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())?;
        Some((
            entry.job_id,
            entry.request_hash == Self::request_hash(request),
        ))
    }

    /// Record an idempotency key for a job.
    pub fn idempotency_record(
        &self,
        key: &str,
        job_id: Uuid,
        request: &ExecutionRequest,
    ) -> Result<(), StoreError> {
        let entry = IdempotencyEntry {
            job_id,
            request_hash: Self::request_hash(request),
        };
        if self.dir.is_none() {
            self.memory_idempotency
                .insert(Self::idempotency_hash(key), entry);
            return Ok(());
        }
        let Some(path) = self.idempotency_path(&Self::idempotency_hash(key)) else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(&entry).map_err(|e| StoreError::Io(e.to_string()))?;
        let tmp = unique_tmp_path(&path);
        fs::write(&tmp, &bytes).map_err(|e| StoreError::Io(e.to_string()))?;
        fs::rename(&tmp, &path).map_err(|e| StoreError::Io(e.to_string()))?;
        Ok(())
    }

    // -- artifacts ---------------------------------------------------------

    fn artifact_path(&self, sha256: &str) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|dir| dir.join("artifacts").join(sha256))
    }

    fn artifact_meta_path(&self, sha256: &str) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|dir| dir.join("artifacts").join(format!("{sha256}.json")))
    }

    /// Store artifact bytes content-addressed by SHA-256.
    pub fn store_artifact(
        &self,
        bytes: &[u8],
        media_type: &str,
        owner: Option<String>,
        job_id: Option<Uuid>,
        project_id: Option<Uuid>,
        ttl_days: u64,
    ) -> Result<ArtifactMeta, StoreError> {
        if bytes.len() as u64 > MAX_ARTIFACT_BYTES {
            return Err(StoreError::Io("artifact exceeds 10 MiB".into()));
        }
        let mut hasher = sha2::Sha256::new();
        hasher.update(bytes);
        let sha256 = hex::encode(hasher.finalize());
        let now = Utc::now();
        let meta = ArtifactMeta {
            sha256: sha256.clone(),
            size_bytes: bytes.len() as u64,
            media_type: media_type.to_string(),
            owner,
            job_id,
            project_id,
            created_at: now,
            expires_at: now + chrono::Duration::days(ttl_days as i64),
        };
        if let Some(path) = self.artifact_path(&sha256) {
            if !path.exists() {
                fs::write(&path, bytes).map_err(|e| StoreError::Io(e.to_string()))?;
            }
        }
        if let Some(meta_path) = self.artifact_meta_path(&sha256) {
            let bytes =
                serde_json::to_vec_pretty(&meta).map_err(|e| StoreError::Io(e.to_string()))?;
            fs::write(&meta_path, &bytes).map_err(|e| StoreError::Io(e.to_string()))?;
        }
        if self.dir.is_none() {
            // In-memory mode keeps the bytes too (bounded: oldest entries
            // are dropped past 1,000 artifacts).
            self.memory_artifacts
                .insert(sha256.clone(), (meta.clone(), bytes.to_vec()));
            while self.memory_artifacts.len() > 1_000 {
                if let Some(entry) = self.memory_artifacts.iter().next() {
                    let key = entry.key().clone();
                    drop(entry);
                    self.memory_artifacts.remove(&key);
                } else {
                    break;
                }
            }
        }
        Ok(meta)
    }

    /// Read artifact bytes and metadata, owner-checked.
    pub fn get_artifact(
        &self,
        sha256: &str,
        owner: Option<&str>,
    ) -> Option<(ArtifactMeta, Vec<u8>)> {
        if self.dir.is_none() {
            let entry = self.memory_artifacts.get(sha256)?;
            let (meta, bytes) = entry.value();
            return artifact_owner_ok(meta, owner).then(|| (meta.clone(), bytes.clone()));
        }
        let meta_path = self.artifact_meta_path(sha256)?;
        let meta: ArtifactMeta = fs::read_to_string(meta_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())?;
        if !artifact_owner_ok(&meta, owner) {
            return None;
        }
        let bytes = fs::read(self.artifact_path(sha256)?).ok()?;
        Some((meta, bytes))
    }

    /// Delete one artifact (bytes + metadata).
    pub fn delete_artifact(&self, sha256: &str) {
        self.memory_artifacts.remove(sha256);
        if let Some(path) = self.artifact_path(sha256) {
            let _ = fs::remove_file(path);
        }
        if let Some(path) = self.artifact_meta_path(sha256) {
            let _ = fs::remove_file(path);
        }
    }

    /// Total artifact bytes attributed to one project (Phase 16).
    /// Sums `ArtifactMeta.size_bytes` where `project_id` matches, in
    /// both in-memory and file-backed modes. Used for the project's
    /// storage usage in `GET /v1/projects/:id/quota` and for the
    /// storage-limit gate on uploads.
    pub fn artifact_bytes_for_project(&self, project_id: &Uuid) -> u64 {
        let mut total: u64 = 0;
        for entry in self.memory_artifacts.iter() {
            if entry.value().0.project_id == Some(*project_id) {
                total += entry.value().0.size_bytes;
            }
        }
        if let Some(dir) = self.dir.as_ref().map(|dir| dir.join("artifacts")) {
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| ext == "json") {
                        if let Ok(text) = fs::read_to_string(&path) {
                            if let Ok(meta) = serde_json::from_str::<ArtifactMeta>(&text) {
                                if meta.project_id == Some(*project_id) {
                                    total += meta.size_bytes;
                                }
                            }
                        }
                    }
                }
            }
        }
        total
    }

    /// Delete terminal jobs older than `retention_days` and artifacts past
    /// their expiry. Returns `(jobs_deleted, artifacts_deleted)`.
    pub fn sweep(&self, retention_days: u64, artifact_ttl_days: u64) -> (usize, usize) {
        let _ = artifact_ttl_days;
        let now = Utc::now();
        let cutoff = now - chrono::Duration::days(retention_days as i64);
        let mut jobs_deleted = 0;
        let stale: Vec<Uuid> = self
            .jobs
            .iter()
            .filter(|entry| {
                let record = entry.value();
                record.is_terminal() && record.finished_at.is_some_and(|finished| finished < cutoff)
            })
            .map(|entry| *entry.key())
            .collect();
        for id in stale {
            if self.delete(&id).is_ok() {
                jobs_deleted += 1;
            }
        }
        let mut artifacts_deleted = 0;
        let expired_memory: Vec<String> = self
            .memory_artifacts
            .iter()
            .filter(|entry| entry.value().0.expires_at <= now)
            .map(|entry| entry.key().clone())
            .collect();
        for key in expired_memory {
            self.memory_artifacts.remove(&key);
            artifacts_deleted += 1;
        }
        if let Some(dir) = self.dir.as_ref().map(|dir| dir.join("artifacts")) {
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| ext == "json") {
                        if let Ok(text) = fs::read_to_string(&path) {
                            if let Ok(meta) = serde_json::from_str::<ArtifactMeta>(&text) {
                                if meta.expires_at <= now {
                                    self.delete_artifact(&meta.sha256);
                                    artifacts_deleted += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        (jobs_deleted, artifacts_deleted)
    }

    // -- worker heartbeat --------------------------------------------------

    /// Record a worker heartbeat (in-memory timestamp + file).
    pub fn record_heartbeat(&self, worker: &str) {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if let Some(dir) = self.dir.as_ref().map(|dir| dir.join("workers")) {
            let path = dir.join(format!("heartbeat-{worker}.json"));
            let _ = fs::write(
                &path,
                serde_json::json!({"worker": worker, "last_heartbeat_unix_ms": now_unix})
                    .to_string(),
            );
        }
        let _ = now_unix;
    }

    /// Age of the freshest worker heartbeat, in seconds (None if none).
    pub fn heartbeat_age_secs(&self) -> Option<u64> {
        let Some(dir) = self.dir.as_ref().map(|dir| dir.join("workers")) else {
            return None;
        };
        let mut freshest: Option<u64> = None;
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if let Ok(text) = fs::read_to_string(entry.path()) {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                        if let Some(ms) =
                            value.get("last_heartbeat_unix_ms").and_then(|v| v.as_u64())
                        {
                            freshest = Some(freshest.map_or(ms, |best| best.max(ms)));
                        }
                    }
                }
            }
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        freshest.map(|ms| now_ms.saturating_sub(ms) / 1000)
    }

    // -- schema migration --------------------------------------------------

    fn schema_path(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join("schema.json"))
    }

    /// Read the on-disk schema version (missing file means v1).
    pub fn schema_version(&self) -> u32 {
        let Some(path) = self.schema_path() else {
            return SCHEMA_VERSION;
        };
        fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|value| value.get("schema_version")?.as_u64())
            .map(|v| v as u32)
            .unwrap_or(SCHEMA_VERSION_V1)
    }

    fn write_schema(&self, version: u32) -> Result<(), StoreError> {
        let Some(path) = self.schema_path() else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(&serde_json::json!({"schema_version": version}))
            .map_err(|e| StoreError::Io(e.to_string()))?;
        fs::write(&path, &bytes).map_err(|e| StoreError::Io(e.to_string()))?;
        Ok(())
    }

    /// Migrate a v1 data directory to the current schema, taking a full
    /// backup first (rollback restores that backup). A fresh directory with
    /// no schema file and no jobs is initialized directly at the current
    /// schema without a backup.
    pub fn migrate_if_needed(&self) -> Result<(), StoreError> {
        let Some(dir) = self.dir.clone() else {
            return Ok(());
        };
        let version = self.schema_version();
        if version > SCHEMA_VERSION {
            return Err(StoreError::Io(format!(
                "data directory schema v{version} is newer than supported v{SCHEMA_VERSION}"
            )));
        }
        if version == SCHEMA_VERSION {
            return Ok(());
        }
        let has_schema_file = self.schema_path().is_some_and(|path| path.exists());
        let has_jobs = fs::read_dir(dir.join("jobs"))
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false);
        if !has_schema_file && !has_jobs {
            return self.write_schema(SCHEMA_VERSION);
        }
        let backup = backup_data_dir(&dir, &dir.join("backups"))?;
        tracing::info!(backup = %backup.display(), "took pre-migration backup");
        // v1 records parse with serde defaults for the new fields; rewrite
        // every job file so the new fields are materialized on disk.
        if let Ok(entries) = fs::read_dir(dir.join("jobs")) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "json") {
                    if let Ok(text) = fs::read_to_string(&path) {
                        if let Ok(record) = serde_json::from_str::<JobRecord>(&text) {
                            let bytes = serde_json::to_vec_pretty(&record)
                                .map_err(|e| StoreError::Io(e.to_string()))?;
                            fs::write(&path, &bytes).map_err(|e| StoreError::Io(e.to_string()))?;
                        }
                    }
                }
            }
        }
        self.write_schema(SCHEMA_VERSION)?;
        Ok(())
    }
}

/// Whether an artifact is visible to the requesting principal.
fn artifact_owner_ok(meta: &ArtifactMeta, owner: Option<&str>) -> bool {
    match (owner, &meta.owner) {
        (None, _) => true,
        (Some(expected), Some(actual)) => expected == actual,
        (Some(_), None) => false,
    }
}

/// Copy a directory tree recursively (used by backup/restore).
fn copy_dir_recursive(from: &Path, to: &Path) -> Result<(), StoreError> {
    fs::create_dir_all(to).map_err(|e| StoreError::Io(e.to_string()))?;
    for entry in fs::read_dir(from).map_err(|e| StoreError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| StoreError::Io(e.to_string()))?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let file_type = entry
            .file_type()
            .map_err(|e| StoreError::Io(e.to_string()))?;
        if file_type.is_dir() {
            // Never copy a backup directory into itself.
            if entry.file_name() == "backups" {
                continue;
            }
            copy_dir_recursive(&src, &dst)?;
        } else if file_type.is_file() {
            fs::copy(&src, &dst).map_err(|e| StoreError::Io(e.to_string()))?;
        }
    }
    Ok(())
}

/// Take a full backup of a data directory into `backups/<name>/` and write
/// a manifest with a SHA-256 per file. Returns the backup directory.
pub fn backup_data_dir(data_dir: &Path, backups_root: &Path) -> Result<PathBuf, StoreError> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup = backups_root.join(format!("backup-{stamp}"));
    copy_dir_recursive(data_dir, &backup)?;
    let mut manifest = Vec::new();
    collect_manifest(&backup, &backup, &mut manifest)?;
    let manifest_bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|e| StoreError::Io(e.to_string()))?;
    fs::write(backup.join("manifest.json"), &manifest_bytes)
        .map_err(|e| StoreError::Io(e.to_string()))?;
    Ok(backup)
}

fn collect_manifest(
    root: &Path,
    dir: &Path,
    out: &mut Vec<serde_json::Value>,
) -> Result<(), StoreError> {
    for entry in fs::read_dir(dir).map_err(|e| StoreError::Io(e.to_string()))? {
        let entry = entry.map_err(|e| StoreError::Io(e.to_string()))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|e| StoreError::Io(e.to_string()))?;
        if file_type.is_dir() {
            collect_manifest(root, &path, out)?;
        } else if file_type.is_file() && entry.file_name() != "manifest.json" {
            let bytes = fs::read(&path).map_err(|e| StoreError::Io(e.to_string()))?;
            let mut hasher = sha2::Sha256::new();
            hasher.update(&bytes);
            out.push(serde_json::json!({
                "path": path.strip_prefix(root).unwrap_or(&path).to_string_lossy(),
                "sha256": hex::encode(hasher.finalize()),
                "size_bytes": bytes.len(),
            }));
        }
    }
    Ok(())
}

/// Verify a backup manifest and restore it over a data directory.
/// The destination must be empty (or missing) unless `force` is set.
pub fn restore_data_dir(backup_dir: &Path, data_dir: &Path, force: bool) -> Result<(), StoreError> {
    let manifest_path = backup_dir.join("manifest.json");
    let manifest: Vec<serde_json::Value> = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or_else(|| StoreError::Io("backup manifest missing or unreadable".into()))?;
    for item in &manifest {
        let rel = item
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| StoreError::Io("backup manifest entry missing path".into()))?;
        let expected = item
            .get("sha256")
            .and_then(|v| v.as_str())
            .ok_or_else(|| StoreError::Io("backup manifest entry missing sha256".into()))?;
        let bytes = fs::read(backup_dir.join(rel)).map_err(|e| StoreError::Io(e.to_string()))?;
        let mut hasher = sha2::Sha256::new();
        hasher.update(&bytes);
        if hex::encode(hasher.finalize()) != expected {
            return Err(StoreError::Io(format!(
                "backup file {rel} failed checksum verification"
            )));
        }
    }
    if data_dir.exists() {
        let non_empty = fs::read_dir(data_dir)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false);
        if non_empty && !force {
            return Err(StoreError::Io(
                "data directory is not empty; pass --force to overwrite".into(),
            ));
        }
        if non_empty {
            fs::remove_dir_all(data_dir).map_err(|e| StoreError::Io(e.to_string()))?;
        }
    }
    copy_dir_recursive(backup_dir, data_dir)?;
    // The manifest itself is backup metadata, not store data.
    let _ = fs::remove_file(data_dir.join("manifest.json"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_common::{Language, NetworkPolicy, ResourceLimits};

    fn temp_data_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cortexenv-store-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn request(code: &str) -> ExecutionRequest {
        ExecutionRequest {
            id: Uuid::new_v4(),
            language: Language::Python,
            code: code.into(),
            limits: ResourceLimits::default(),
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
            profile: Default::default(),
        }
    }

    fn record(code: &str) -> JobRecord {
        let req = request(code);
        JobRecord::new_queued(req.id, Some("alice".into()), req, None)
    }

    #[test]
    fn state_machine_rejects_illegal_transitions() {
        let store = JobStore::new_memory(10);
        let rec = record("print(1)");
        let id = rec.id;
        assert!(store.insert_queued(rec).unwrap());
        assert!(matches!(
            store.transition(&id, JobState::Completed, None, None),
            Err(StoreError::IllegalTransition { .. })
        ));
        store
            .transition(&id, JobState::Starting, None, None)
            .unwrap();
        store
            .transition(&id, JobState::Running, None, None)
            .unwrap();
        let done = store
            .transition(&id, JobState::Completed, None, None)
            .unwrap();
        assert_eq!(done.state, JobState::Completed);
        assert!(done.finished_at.is_some());
        assert!(matches!(
            store.transition(&id, JobState::Queued, None, None),
            Err(StoreError::IllegalTransition { .. })
        ));
    }

    #[test]
    fn concurrent_persists_of_one_job_never_fail() {
        // Phase 17: the old shared `tmp-{pid}` name made concurrent
        // persists of one job race — the loser's rename failed with
        // ENOENT and cancel returned 500 (the rate-limiter fix let the
        // cancel land while the worker was still persisting the job's
        // first transitions, which is why E2E only saw it then).
        // Every persist now uses a unique tmp name, so hammering
        // request_cancel (which persists) from many threads must never
        // error, and the persisted file must carry the cancel flag.
        let dir = temp_data_dir();
        let store = std::sync::Arc::new(JobStore::open(&dir, 10).unwrap());
        let rec = record("print(1)");
        let id = rec.id;
        assert!(store.insert_queued(rec).unwrap());
        let mut handles = Vec::new();
        for _ in 0..16 {
            let store = std::sync::Arc::clone(&store);
            handles.push(std::thread::spawn(move || {
                for _ in 0..25 {
                    store.request_cancel(&id).unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let reopened = JobStore::open(&dir, 10).unwrap();
        let persisted = reopened.get(&id).expect("job must survive");
        assert!(persisted.cancel_requested);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn jobs_survive_reopen_and_orphans_are_marked_failed() {
        let dir = temp_data_dir();
        let queued_id;
        let running_id;
        {
            let store = JobStore::open(&dir, 10).unwrap();
            let queued = record("print('queued')");
            queued_id = queued.id;
            store.insert_queued(queued).unwrap();
            let running = record("print('running')");
            running_id = running.id;
            store.insert_queued(running).unwrap();
            store
                .transition(&running_id, JobState::Starting, None, None)
                .unwrap();
            store
                .transition(&running_id, JobState::Running, None, None)
                .unwrap();
            assert!(dir.join("jobs").join(format!("{queued_id}.json")).exists());
        }
        let store = JobStore::open(&dir, 10).unwrap();
        assert_eq!(store.len(), 2);
        let queued = store.get(&queued_id).unwrap();
        assert_eq!(queued.state, JobState::Queued);
        let running = store.get(&running_id).unwrap();
        assert_eq!(running.state, JobState::Failed);
        assert!(running
            .error
            .as_deref()
            .unwrap()
            .contains("interrupted by service restart"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn idempotency_returns_the_same_job_for_the_same_request() {
        let dir = temp_data_dir();
        let store = JobStore::open(&dir, 10).unwrap();
        let req = request("print(1)");
        let id = req.id;
        let rec = JobRecord::new_queued(id, None, req.clone(), Some("key-1".into()));
        store.insert_queued(rec).unwrap();
        store.idempotency_record("key-1", id, &req).unwrap();
        let (found, same) = store.idempotency_lookup("key-1", &req).unwrap();
        assert_eq!(found, id);
        assert!(same);
        let other = request("print(2)");
        let (_, same) = store.idempotency_lookup("key-1", &other).unwrap();
        assert!(!same);
        assert!(store.idempotency_lookup("no-such-key", &req).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn artifacts_round_trip_content_addressed_and_owner_checked() {
        let dir = temp_data_dir();
        let store = JobStore::open(&dir, 10).unwrap();
        let meta = store
            .store_artifact(b"hello", "text/plain", Some("alice".into()), None, None, 30)
            .unwrap();
        assert_eq!(meta.size_bytes, 5);
        let (got_meta, bytes) = store.get_artifact(&meta.sha256, Some("alice")).unwrap();
        assert_eq!(bytes, b"hello");
        assert_eq!(got_meta.sha256, meta.sha256);
        assert!(store.get_artifact(&meta.sha256, Some("bob")).is_none());
        store.delete_artifact(&meta.sha256);
        assert!(store.get_artifact(&meta.sha256, None).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_id_on_jobs_and_artifact_storage_accounting() {
        let dir = temp_data_dir();
        let store = JobStore::open(&dir, 10).unwrap();
        let project_id = Uuid::new_v4();
        let mut rec = record("print('project')");
        rec.project_id = Some(project_id);
        store.insert_queued(rec).unwrap();
        let meta = store
            .store_artifact(
                b"12345",
                "text/plain",
                Some("alice".into()),
                None,
                Some(project_id),
                30,
            )
            .unwrap();
        assert_eq!(meta.project_id, Some(project_id));
        store
            .store_artifact(
                b"12",
                "text/plain",
                Some("alice".into()),
                None,
                Some(project_id),
                30,
            )
            .unwrap();
        store
            .store_artifact(b"1234567", "text/plain", Some("bob".into()), None, None, 30)
            .unwrap();
        assert_eq!(store.artifact_bytes_for_project(&project_id), 7);
        assert_eq!(store.artifact_bytes_for_project(&Uuid::new_v4()), 0);
        // The job record keeps its project id across reopen.
        drop(store);
        let store = JobStore::open(&dir, 10).unwrap();
        let (page, _) = store.list(None, 10, None);
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].project_id, Some(project_id));
        assert_eq!(store.artifact_bytes_for_project(&project_id), 7);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_sweep_deletes_only_stale_terminal_jobs() {
        let dir = temp_data_dir();
        let store = JobStore::open(&dir, 10).unwrap();
        let old = record("print('old')");
        let old_id = old.id;
        store.insert_queued(old).unwrap();
        store
            .transition(&old_id, JobState::Starting, None, None)
            .unwrap();
        store
            .transition(&old_id, JobState::Running, None, None)
            .unwrap();
        store
            .transition(&old_id, JobState::Completed, None, None)
            .unwrap();
        // Backdate the finished job past the retention cutoff.
        {
            let mut entry = store.jobs.get_mut(&old_id).unwrap();
            entry.finished_at = Some(Utc::now() - chrono::Duration::days(40));
        }
        let fresh = record("print('fresh')");
        let fresh_id = fresh.id;
        store.insert_queued(fresh).unwrap();
        let (jobs, _) = store.sweep(30, 30);
        assert_eq!(jobs, 1);
        assert!(store.get(&old_id).is_none());
        assert!(store.get(&fresh_id).is_some());
        assert!(!dir.join("jobs").join(format!("{old_id}.json")).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_restore_round_trip_and_checksum_verification() {
        let dir = temp_data_dir();
        let backups_root = temp_data_dir();
        let store = JobStore::open(&dir, 10).unwrap();
        let rec = record("print('backup')");
        let id = rec.id;
        store.insert_queued(rec).unwrap();
        let backup = backup_data_dir(&dir, &backups_root).unwrap();
        assert!(backup.join("manifest.json").exists());
        // Restore into an empty directory works.
        let restored_dir = temp_data_dir();
        restore_data_dir(&backup, &restored_dir, false).unwrap();
        let restored = JobStore::open(&restored_dir, 10).unwrap();
        assert_eq!(restored.len(), 1);
        assert!(restored.get(&id).is_some());
        // Restore refuses a non-empty destination without --force.
        assert!(restore_data_dir(&backup, &dir, false).is_err());
        assert!(restore_data_dir(&backup, &dir, true).is_ok());
        // Tamper with a backup file: verification must fail.
        let tampered = backup_data_dir(&dir, &backups_root).unwrap();
        let job_file = tampered.join("jobs").join(format!("{id}.json"));
        fs::write(&job_file, b"tampered").unwrap();
        let wiped = temp_data_dir();
        assert!(restore_data_dir(&tampered, &wiped, false).is_err());
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&backups_root);
        let _ = fs::remove_dir_all(&restored_dir);
        let _ = fs::remove_dir_all(&wiped);
    }

    #[test]
    fn second_store_instance_sees_first_instances_jobs() {
        // Phase 29 multi-node: API process and worker process each
        // hold a JobStore over the same directory.
        let dir = temp_data_dir();
        let api = JobStore::open(&dir, 100).unwrap();
        let worker = JobStore::open(&dir, 100).unwrap();
        let rec = record("print(1)");
        let id = rec.id;
        assert!(api.insert_queued(rec).unwrap());
        // Worker sees the queued job without reopening.
        let queued = worker.queued_oldest_first();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].id, id);
        // Worker transitions; API reads the new state through disk.
        worker
            .transition(&id, JobState::Starting, None, None)
            .unwrap();
        worker
            .transition(&id, JobState::Running, None, None)
            .unwrap();
        worker
            .transition(&id, JobState::Completed, None, None)
            .unwrap();
        assert_eq!(api.get(&id).unwrap().state, JobState::Completed);
        assert_eq!(api.queued_count(), 0);
        // Cancel after completion does not clobber the terminal record.
        let after = api.request_cancel(&id).unwrap();
        assert_eq!(after.state, JobState::Completed);
        assert!(!after.cancel_requested);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_v1_to_v2_and_rollback_via_backup() {
        let dir = temp_data_dir();
        fs::create_dir_all(dir.join("jobs")).unwrap();
        // Hand-write a v1 job record (no attempts/max_attempts fields).
        let id = Uuid::new_v4();
        let v1 = serde_json::json!({
            "id": id,
            "owner": "alice",
            "state": "queued",
            "request": {
                "id": id,
                "language": "python",
                "code": "print(1)",
                "limits": ResourceLimits::default(),
                "network": "deny",
                "artifacts": []
            },
            "result": null,
            "error": null,
            "created_at": Utc::now(),
            "updated_at": Utc::now()
        });
        fs::write(
            dir.join("jobs").join(format!("{id}.json")),
            serde_json::to_vec_pretty(&v1).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("schema.json"),
            serde_json::to_vec_pretty(&serde_json::json!({"schema_version": 1})).unwrap(),
        )
        .unwrap();
        let store = JobStore::open(&dir, 10).unwrap();
        assert_eq!(store.schema_version(), SCHEMA_VERSION);
        let rec = store.get(&id).unwrap();
        assert_eq!(rec.attempts, 0);
        assert_eq!(rec.max_attempts, 3);
        // Roll back by restoring the pre-migration backup.
        let backup = fs::read_dir(dir.join("backups"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.is_dir())
            .expect("pre-migration backup exists");
        let rolled_back = temp_data_dir();
        restore_data_dir(&backup, &rolled_back, false).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &fs::read_to_string(rolled_back.join("schema.json")).unwrap()
            )
            .unwrap()["schema_version"],
            1
        );
        let original: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(rolled_back.join("jobs").join(format!("{id}.json"))).unwrap(),
        )
        .unwrap();
        assert!(original.get("attempts").is_none());
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&rolled_back);
    }

    #[test]
    fn list_paginates_newest_first_with_cursor() {
        let store = JobStore::new_memory(100);
        let mut ids = Vec::new();
        for i in 0..5 {
            let rec = record(&format!("print({i})"));
            ids.push(rec.id);
            store.insert_queued(rec).unwrap();
        }
        let (page1, cursor1) = store.list(None, 2, None);
        assert_eq!(page1.len(), 2);
        let cursor1 = cursor1.expect("more pages");
        let (page2, cursor2) = store.list(None, 2, Some(&cursor1));
        assert_eq!(page2.len(), 2);
        let cursor2 = cursor2.expect("more pages");
        let (page3, cursor3) = store.list(None, 2, Some(&cursor2));
        assert_eq!(page3.len(), 1);
        assert!(cursor3.is_none());
        let seen: Vec<Uuid> = page1
            .iter()
            .chain(page2.iter())
            .chain(page3.iter())
            .map(|r| r.id)
            .collect();
        assert_eq!(seen.len(), 5);
        for id in ids {
            assert!(seen.contains(&id));
        }
    }

    #[test]
    fn completed_jobs_evict_oldest_first() {
        let store = JobStore::new_memory(2);
        let mut ids = Vec::new();
        for i in 0..3 {
            let rec = record(&format!("print({i})"));
            let id = rec.id;
            ids.push(id);
            store.insert_queued(rec).unwrap();
            store
                .transition(&id, JobState::Starting, None, None)
                .unwrap();
            store
                .transition(&id, JobState::Running, None, None)
                .unwrap();
            store
                .transition(&id, JobState::Completed, None, None)
                .unwrap();
        }
        assert!(store.get(&ids[0]).is_none());
        assert!(store.get(&ids[1]).is_some());
        assert!(store.get(&ids[2]).is_some());
    }
}
