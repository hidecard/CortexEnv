//! Multi-node worker claim protocol (Phase 29, TODO 388).
//!
//! Workers sharing one data directory claim queued jobs by
//! atomically creating `claims/<job-id>.claim` (`create_new` /
//! `O_EXCL`): exactly one worker wins, losers move on. The claim
//! file carries the worker id, pid, and claim time for operators.
//!
//! A claim whose job is still `Queued` after the lease expires may
//! be stolen (the claiming worker died before starting). A job
//! already `Starting`/`Running` is never stolen — orphan recovery
//! on API restart owns that case, as before.

use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

/// Default claim lease: a queued job's claim older than this may be
/// stolen by another worker.
pub const DEFAULT_CLAIM_LEASE: Duration = Duration::from_secs(120);

/// Directory holding claim files under a data directory.
pub fn claims_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("claims")
}

/// Claim file path for one job.
pub fn claim_path(data_dir: &Path, job_id: &Uuid) -> PathBuf {
    claims_dir(data_dir).join(format!("{job_id}.claim"))
}

/// Try to claim a job. Returns true when this worker won the claim.
pub fn try_claim(data_dir: &Path, job_id: &Uuid, worker_id: &str) -> bool {
    let dir = claims_dir(data_dir);
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let path = claim_path(data_dir, job_id);
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            let claimed_unix_ms = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let _ = writeln!(
                file,
                "{}",
                serde_json::json!({
                    "worker": worker_id,
                    "pid": std::process::id(),
                    "job_id": job_id.to_string(),
                    "claimed_unix_ms": claimed_unix_ms,
                })
            );
            true
        }
        Err(_) => false,
    }
}

/// Whether an existing claim is older than the lease (by file mtime).
pub fn claim_is_stale(data_dir: &Path, job_id: &Uuid, lease: Duration) -> bool {
    let path = claim_path(data_dir, job_id);
    let Ok(metadata) = std::fs::metadata(&path) else {
        return false;
    };
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    modified.elapsed().map(|age| age > lease).unwrap_or(false)
}

/// Claim a job, stealing a stale claim when the caller has verified
/// the job is still `Queued`. Stealing removes the old claim file
/// and retries the atomic create; a racing stealer can still win,
/// in which case this returns false.
pub fn claim_or_steal_stale(
    data_dir: &Path,
    job_id: &Uuid,
    worker_id: &str,
    lease: Duration,
) -> bool {
    if try_claim(data_dir, job_id, worker_id) {
        return true;
    }
    if claim_is_stale(data_dir, job_id, lease) {
        let _ = std::fs::remove_file(claim_path(data_dir, job_id));
        return try_claim(data_dir, job_id, worker_id);
    }
    false
}

/// Release a claim (job reached a terminal state or was re-queued).
pub fn release_claim(data_dir: &Path, job_id: &Uuid) {
    let _ = std::fs::remove_file(claim_path(data_dir, job_id));
}

/// Release a claim only when `worker_id` still owns it. Guards the
/// retry path: after re-queueing, a new runner may already hold a
/// fresh claim that the old runner must not delete.
pub fn release_claim_if_owner(data_dir: &Path, job_id: &Uuid, worker_id: &str) {
    if claim_owner(data_dir, job_id).as_deref() == Some(worker_id) {
        release_claim(data_dir, job_id);
    }
}

/// Worker id that currently holds a claim, if readable.
pub fn claim_owner(data_dir: &Path, job_id: &Uuid) -> Option<String> {
    let text = std::fs::read_to_string(claim_path(data_dir, job_id)).ok()?;
    let value: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    value.get("worker")?.as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cortexenv-claim-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn exactly_one_worker_wins_a_claim() {
        let dir = temp_dir();
        let job = Uuid::new_v4();
        // Contention: many threads claim the same job at once.
        let winners: Vec<bool> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|i| {
                    let dir = &dir;
                    scope.spawn(move || try_claim(dir, &job, &format!("worker-{i}")))
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(winners.iter().filter(|won| **won).count(), 1);
        assert!(claim_owner(&dir, &job).is_some());
        release_claim(&dir, &job);
        assert!(try_claim(&dir, &job, "worker-next"));
        assert_eq!(claim_owner(&dir, &job).as_deref(), Some("worker-next"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_claim_can_be_stolen_fresh_claim_cannot() {
        let dir = temp_dir();
        let job = Uuid::new_v4();
        assert!(try_claim(&dir, &job, "worker-a"));
        // Fresh claim: not stealable even with a zero-ish lease check
        // against a long lease.
        assert!(!claim_or_steal_stale(
            &dir,
            &job,
            "worker-b",
            Duration::from_secs(3600)
        ));
        assert_eq!(claim_owner(&dir, &job).as_deref(), Some("worker-a"));
        // Expired lease (zero): steal succeeds.
        assert!(claim_or_steal_stale(&dir, &job, "worker-b", Duration::ZERO));
        assert_eq!(claim_owner(&dir, &job).as_deref(), Some("worker-b"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
