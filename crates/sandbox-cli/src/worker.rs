//! Multi-node worker pool + autoscaling (Phase 29, TODO 388/391).
//!
//! `cortexenv worker` claims queued jobs from a shared data
//! directory through the atomic claim protocol in
//! `sandbox_api::worker` and executes them with the same runtime,
//! artifact, redaction, and retry rules as the in-process
//! dispatcher. Any number of workers (same host or shared volume)
//! can run at once; exactly one wins each job.
//!
//! `cortexenv worker-pool` autoscales worker child processes by
//! queued-job depth between `--min` and `--max`.

use anyhow::{Context, Result};
use sandbox_api::durable::JobStore;
use sandbox_api::worker as claim;
use sandbox_common::{contract::JobState, SandboxError};
use sandbox_runtime::Runtime;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

/// Options for `cortexenv worker`.
#[derive(Debug, Clone)]
pub struct WorkerOptions {
    /// Shared data directory.
    pub data_dir: PathBuf,
    /// Worker id (claim owner + heartbeat name).
    pub id: String,
    /// Process until no queued job is claimable, then exit.
    pub once: bool,
    /// Poll interval when idle.
    pub poll_ms: u64,
    /// Jobs executed concurrently by this worker.
    pub concurrency: usize,
}

/// Default worker id: `CORTEXENV_WORKER_ID`, else hostname-pid.
pub fn default_worker_id() -> String {
    if let Ok(id) = std::env::var("CORTEXENV_WORKER_ID") {
        let id = id.trim().to_string();
        if !id.is_empty() {
            return id;
        }
    }
    let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "host".into());
    format!("{host}-{}", std::process::id())
}

fn redact_enabled() -> bool {
    std::env::var("CORTEXENV_REDACT_GUEST_OUTPUT")
        .map(|value| value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Execute one claimed job to a terminal state (or re-queue on a
/// transient runtime error, mirroring the API dispatcher).
async fn execute_claimed(
    store: Arc<JobStore>,
    runtime: Arc<Runtime>,
    record: sandbox_api::durable::JobRecord,
    worker_id: String,
) {
    let id = record.id;
    let data_dir = store.dir().map(|dir| dir.to_path_buf());
    let release = |store: &JobStore| {
        if let Some(dir) = store.dir() {
            claim::release_claim_if_owner(dir, &id, &worker_id);
        }
    };
    // Re-read: cancellation may have landed after the claim.
    let Some(current) = store.get(&id) else {
        release(&store);
        return;
    };
    if current.state != JobState::Queued {
        release(&store);
        return;
    }
    if current.cancel_requested {
        let _ = store.transition(
            &id,
            JobState::Cancelled,
            None,
            Some("execution was cancelled".into()),
        );
        release(&store);
        return;
    }
    if store
        .transition(&id, JobState::Starting, None, None)
        .is_err()
        || store
            .transition(&id, JobState::Running, None, None)
            .is_err()
    {
        release(&store);
        return;
    }
    let staging = std::env::temp_dir().join(format!("cortexenv-staging-{id}"));
    let outcome = runtime
        .execute_with_artifact_dir(current.request.clone(), Some(&staging))
        .await;
    match outcome {
        Ok(mut result) => {
            if redact_enabled() {
                result.stdout = sandbox_api::redact::redact_secrets(&result.stdout);
                result.stderr = sandbox_api::redact::redact_secrets(&result.stderr);
            }
            for entry in &mut result.artifacts {
                if let Ok(bytes) = std::fs::read(staging.join(&entry.sha256)) {
                    let bytes = if redact_enabled() {
                        sandbox_api::redact::redact_artifact_bytes(bytes)
                    } else {
                        bytes
                    };
                    if let Ok(meta) = store.store_artifact(
                        &bytes,
                        &entry.media_type,
                        current.owner.clone(),
                        Some(id),
                        current.project_id,
                        30,
                    ) {
                        entry.sha256 = meta.sha256;
                        entry.size_bytes = meta.size_bytes;
                    }
                }
            }
            let cancelled = store.get(&id).is_some_and(|record| record.cancel_requested);
            if cancelled {
                let _ = store.transition(
                    &id,
                    JobState::Cancelled,
                    None,
                    Some("execution was cancelled".into()),
                );
            } else if result.timed_out {
                let _ = store.transition(&id, JobState::TimedOut, Some(result), None);
            } else if let Some(code) = result.exit_code.filter(|code| *code != 0) {
                let _ = store.transition(
                    &id,
                    JobState::Failed,
                    Some(result),
                    Some(format!("execution exited with code {code}")),
                );
            } else {
                let _ = store.transition(&id, JobState::Completed, Some(result), None);
            }
        }
        Err(error) => {
            let transient = matches!(error, SandboxError::Isolation | SandboxError::Internal);
            let attempts = store.get(&id).map(|record| record.attempts).unwrap_or(0);
            if transient && attempts < current.max_attempts {
                // Re-queue for another attempt; release the claim so
                // any worker (including this one) can re-claim.
                let _ = store.transition(&id, JobState::Queued, None, None);
            } else {
                let _ = store.transition(
                    &id,
                    JobState::Failed,
                    None,
                    Some(format!("runtime error: {error}")),
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&staging);
    let _ = data_dir;
    release(&store);
}

/// Run the worker loop until `--once` drains the queue or a
/// termination signal arrives (current jobs finish first).
pub async fn run_worker(options: WorkerOptions) -> Result<()> {
    let store = Arc::new(
        JobStore::open_worker(&options.data_dir, 100_000)
            .map_err(|error| anyhow::anyhow!("could not open data directory: {error}"))?,
    );
    let runtime = Arc::new(Runtime::new().context("could not create runtime")?);
    let stopping = Arc::new(AtomicBool::new(false));
    {
        let stopping = Arc::clone(&stopping);
        tokio::spawn(async move {
            wait_for_termination().await;
            stopping.store(true, Ordering::Relaxed);
        });
    }
    println!(
        "worker {} polling {} (concurrency {})",
        options.id,
        options.data_dir.display(),
        options.concurrency.max(1)
    );
    let mut in_flight: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    loop {
        in_flight.retain(|handle| !handle.is_finished());
        store.record_heartbeat(&options.id);
        let mut claimed_any = false;
        if !stopping.load(Ordering::Relaxed) {
            for record in store.queued_oldest_first() {
                if in_flight.len() >= options.concurrency.max(1) {
                    break;
                }
                let won = claim::claim_or_steal_stale(
                    &options.data_dir,
                    &record.id,
                    &options.id,
                    claim::DEFAULT_CLAIM_LEASE,
                );
                if won {
                    claimed_any = true;
                    in_flight.push(tokio::spawn(execute_claimed(
                        Arc::clone(&store),
                        Arc::clone(&runtime),
                        record,
                        options.id.clone(),
                    )));
                }
            }
        }
        if options.once && in_flight.is_empty() && !claimed_any {
            break;
        }
        if stopping.load(Ordering::Relaxed) && in_flight.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(options.poll_ms.max(10))).await;
    }
    for handle in in_flight {
        let _ = handle.await;
    }
    println!("worker {} stopped", options.id);
    Ok(())
}

async fn wait_for_termination() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

// -- autoscaling pool -------------------------------------------------------

/// Desired worker count for a queue depth.
pub fn desired_workers(queued: usize, min: usize, max: usize, jobs_per_worker: usize) -> usize {
    let per = jobs_per_worker.max(1);
    let needed = queued.div_ceil(per);
    needed.clamp(min.max(1), max.max(min.max(1)))
}

/// Scale-down hysteresis: shrink only after consecutive low ticks.
#[derive(Debug)]
pub struct PoolScaler {
    /// Minimum workers.
    pub min: usize,
    /// Maximum workers.
    pub max: usize,
    /// Queued jobs that justify one more worker.
    pub jobs_per_worker: usize,
    /// Consecutive low ticks required before scaling down.
    pub scale_down_ticks: u32,
    low_ticks: u32,
}

impl PoolScaler {
    /// New scaler with the given bounds.
    pub fn new(min: usize, max: usize, jobs_per_worker: usize, scale_down_ticks: u32) -> Self {
        Self {
            min: min.max(1),
            max: max.max(min.max(1)),
            jobs_per_worker: jobs_per_worker.max(1),
            scale_down_ticks: scale_down_ticks.max(1),
            low_ticks: 0,
        }
    }

    /// One reconcile tick: given current workers and queue depth,
    /// return the worker count to move to. Scale up is immediate;
    /// scale down waits for `scale_down_ticks` low readings.
    pub fn tick(&mut self, current: usize, queued: usize) -> usize {
        let desired = desired_workers(queued, self.min, self.max, self.jobs_per_worker);
        if desired >= current {
            self.low_ticks = 0;
            return desired;
        }
        self.low_ticks += 1;
        if self.low_ticks >= self.scale_down_ticks {
            self.low_ticks = 0;
            desired
        } else {
            current
        }
    }
}

/// Count queued jobs by scanning record files (no store open: the
/// pool must not trigger orphan recovery or migration).
pub fn queued_depth(data_dir: &std::path::Path) -> usize {
    let jobs_dir = data_dir.join("jobs");
    let mut count = 0;
    if let Ok(entries) = std::fs::read_dir(&jobs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                        if value.get("state").and_then(|s| s.as_str()) == Some("queued") {
                            count += 1;
                        }
                    }
                }
            }
        }
    }
    count
}

/// Options for `cortexenv worker-pool`.
#[derive(Debug, Clone)]
pub struct PoolOptions {
    /// Shared data directory.
    pub data_dir: PathBuf,
    /// Minimum worker child processes.
    pub min: usize,
    /// Maximum worker child processes.
    pub max: usize,
    /// Queued jobs per additional worker.
    pub jobs_per_worker: usize,
    /// Reconcile interval.
    pub poll_ms: u64,
    /// Consecutive low ticks before scaling down.
    pub scale_down_ticks: u32,
    /// Concurrency passed to each worker child.
    pub concurrency: usize,
}

fn spawn_worker_child(options: &PoolOptions, index: u64) -> Result<tokio::process::Child> {
    let exe = std::env::current_exe().context("could not resolve current executable")?;
    let child = tokio::process::Command::new(exe)
        .arg("worker")
        .arg("--data-dir")
        .arg(&options.data_dir)
        .arg("--id")
        .arg(format!("pool-{}-{index}", std::process::id()))
        .arg("--concurrency")
        .arg(options.concurrency.max(1).to_string())
        .spawn()
        .context("could not spawn worker child")?;
    Ok(child)
}

fn stop_child(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SIGTERM: the worker finishes its current job, then exits.
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        return;
    }
    let _ = child.start_kill();
}

/// Run the autoscaling pool until a termination signal; children
/// are stopped (SIGTERM) before the pool exits.
pub async fn run_pool(options: PoolOptions) -> Result<()> {
    let mut scaler = PoolScaler::new(
        options.min,
        options.max,
        options.jobs_per_worker,
        options.scale_down_ticks,
    );
    let mut children: Vec<tokio::process::Child> = Vec::new();
    let mut next_index: u64 = 0;
    let stopping = Arc::new(AtomicBool::new(false));
    {
        let stopping = Arc::clone(&stopping);
        tokio::spawn(async move {
            wait_for_termination().await;
            stopping.store(true, Ordering::Relaxed);
        });
    }
    println!(
        "worker-pool {} min={} max={} jobs-per-worker={}",
        options.data_dir.display(),
        scaler.min,
        scaler.max,
        scaler.jobs_per_worker
    );
    loop {
        // Reap exited children.
        let mut alive = Vec::new();
        for mut child in children.drain(..) {
            match child.try_wait() {
                Ok(Some(_)) => {}
                _ => alive.push(child),
            }
        }
        children = alive;
        if stopping.load(Ordering::Relaxed) {
            break;
        }
        let queued = queued_depth(&options.data_dir);
        let target = scaler.tick(children.len(), queued);
        while children.len() < target {
            next_index += 1;
            children.push(spawn_worker_child(&options, next_index)?);
            println!(
                "worker-pool scaled up to {} (queued {queued})",
                children.len()
            );
        }
        while children.len() > target {
            if let Some(mut child) = children.pop() {
                stop_child(&mut child);
                println!(
                    "worker-pool scaled down to {} (queued {queued})",
                    children.len()
                );
                tokio::spawn(async move {
                    let _ = child.wait().await;
                });
            }
        }
        tokio::time::sleep(Duration::from_millis(options.poll_ms.max(50))).await;
    }
    for child in &mut children {
        stop_child(child);
    }
    for mut child in children {
        let _ = tokio::time::timeout(Duration::from_secs(30), child.wait()).await;
    }
    println!("worker-pool stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desired_workers_clamps_to_bounds() {
        assert_eq!(desired_workers(0, 1, 4, 2), 1);
        assert_eq!(desired_workers(1, 1, 4, 2), 1);
        assert_eq!(desired_workers(3, 1, 4, 2), 2);
        assert_eq!(desired_workers(100, 1, 4, 2), 4);
        assert_eq!(desired_workers(0, 2, 4, 2), 2);
    }

    #[test]
    fn scaler_scales_up_immediately_and_down_after_hysteresis() {
        let mut scaler = PoolScaler::new(1, 4, 2, 3);
        assert_eq!(scaler.tick(1, 8), 4, "scale up is immediate");
        assert_eq!(scaler.tick(4, 0), 4, "first low tick holds");
        assert_eq!(scaler.tick(4, 0), 4, "second low tick holds");
        assert_eq!(scaler.tick(4, 0), 1, "third low tick scales down");
        // A busy tick resets the hysteresis counter.
        assert_eq!(scaler.tick(1, 8), 4);
        assert_eq!(scaler.tick(4, 0), 4);
        assert_eq!(scaler.tick(4, 8), 4);
        assert_eq!(scaler.tick(4, 0), 4);
        assert_eq!(scaler.tick(4, 0), 4);
        assert_eq!(scaler.tick(4, 0), 1);
    }

    #[test]
    fn queued_depth_counts_only_queued_records() {
        let dir =
            std::env::temp_dir().join(format!("cortexenv-pool-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("jobs")).unwrap();
        std::fs::write(dir.join("jobs/a.json"), r#"{"state":"queued"}"#).unwrap();
        std::fs::write(dir.join("jobs/b.json"), r#"{"state":"running"}"#).unwrap();
        std::fs::write(dir.join("jobs/c.json"), r#"{"state":"queued"}"#).unwrap();
        assert_eq!(queued_depth(&dir), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
