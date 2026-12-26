//! Durable daily execution-usage accounting (Phase 14).
//!
//! The per-principal / per-organization *concurrency* quota
//! (`PrincipalExecutionQuota` in `lib.rs`) stays in memory by design:
//! its permits are held by live tasks, and a restart interrupts the
//! jobs anyway, so there is nothing to restore. What was lost on
//! restart was *usage* accounting — how many executions a principal or
//! organization submitted today — because those counters lived only in
//! memory. This module persists them in the data directory
//! (`quota/usage.json`, atomic tmp+rename+fsync, the same pattern as
//! `JobStore::persist`) and enforces configurable daily limits
//! (`CORTEXENV_DAILY_EXECUTION_LIMIT_PER_PRINCIPAL` /
//! `CORTEXENV_DAILY_EXECUTION_LIMIT_PER_ORG`; `0` means unlimited, the
//! default, so existing deployments are unaffected).
//!
//! The counter file is the primary source: it covers both sync
//! executions (which never create a job record) and async submissions.
//! Principal counts can additionally be rebuilt from the durable
//! [`JobStore`] — `rebuild_from_jobs` recounts today's jobs per owner —
//! and that rebuild runs automatically when the counter file is missing
//! or unreadable. Organization counts cannot be rebuilt from jobs:
//! `JobRecord` stores the owner but not the org, so a lost counter file
//! restarts org counts at zero while principal counts recover. That is
//! documented, not hidden. Project counts (Phase 16) *are* rebuilt:
//! `JobRecord` stores the project id when a job ran under a project,
//! so a lost counter file recovers today's per-project counts for async
//! jobs (sync executions under a project live in the counter file
//! alone, like sync principal counts).
//!
//! **Single-node only.** The file is written by one process; two
//! servers sharing a data directory would each enforce their own
//! counts, and there is no cross-node coordination. A distributed quota
//! needs a shared store (Redis/Postgres) — deliberately out of scope
//! for the single-node MVP (see `docs/quota.md`).

use crate::durable::{JobStore, StoreError};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// Current on-disk format version for `quota/usage.json`.
pub const QUOTA_SCHEMA_VERSION: u32 = 1;
/// Days of usage history kept in the counter file (today + yesterday).
const QUOTA_KEEP_DAYS: usize = 2;

/// Per-day submission counts, keyed by principal id / org name /
/// project id.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DayUsage {
    #[serde(default)]
    principals: HashMap<String, u64>,
    #[serde(default)]
    orgs: HashMap<String, u64>,
    /// Executions submitted under a project id (Phase 16). Keyed by
    /// the project's UUID string.
    #[serde(default)]
    projects: HashMap<String, u64>,
}

/// On-disk counter file.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct UsageFile {
    version: u32,
    #[serde(default)]
    days: HashMap<String, DayUsage>,
}

impl Default for UsageFile {
    fn default() -> Self {
        Self {
            version: QUOTA_SCHEMA_VERSION,
            days: HashMap::new(),
        }
    }
}

/// Error returned when a daily limit is exceeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaExceeded {
    /// Human-readable reason (safe to return to the caller).
    pub message: String,
}

impl std::fmt::Display for QuotaExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for QuotaExceeded {}

/// Durable (or in-memory) daily execution-usage accounting.
pub struct DurableQuota {
    dir: Option<PathBuf>,
    state: Mutex<UsageFile>,
}

impl DurableQuota {
    /// Open (or create) the file-backed counter store under `dir`.
    /// A missing counter file is a fresh start: counts rebuild silently
    /// from today's jobs in `jobs` (principal counts only — see the
    /// module docs). An unreadable or corrupt file warns and rebuilds
    /// the same way instead of failing the server start.
    pub fn open(dir: &Path, jobs: &JobStore) -> Result<Self, StoreError> {
        fs::create_dir_all(dir.join("quota")).map_err(|e| StoreError::Io(e.to_string()))?;
        let quota = Self {
            dir: Some(dir.to_path_buf()),
            state: Mutex::new(UsageFile::default()),
        };
        let file_exists = quota
            .quota_path()
            .map(|path| path.exists())
            .unwrap_or(false);
        if file_exists {
            if let Err(error) = quota.load_from_disk() {
                tracing::warn!(
                    %error,
                    "quota counter file unreadable; rebuilding principal counts from the job store"
                );
                quota.rebuild_from_jobs(jobs);
                quota.persist()?;
            }
        } else {
            quota.rebuild_from_jobs(jobs);
            quota.persist()?;
        }
        quota.prune_and_persist();
        Ok(quota)
    }

    /// Create an in-memory-only store (no data directory). Counts are
    /// lost on restart — the same mode the whole server runs in without
    /// `CORTEXENV_DATA_DIR`.
    pub fn new_memory() -> Self {
        Self {
            dir: None,
            state: Mutex::new(UsageFile::default()),
        }
    }

    fn quota_path(&self) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|dir| dir.join("quota").join("usage.json"))
    }

    /// Today's UTC date (`YYYY-MM-DD`), the bucket key for all counts.
    pub fn today() -> String {
        Utc::now().format("%Y-%m-%d").to_string()
    }

    fn load_from_disk(&self) -> Result<(), StoreError> {
        let Some(path) = self.quota_path() else {
            return Ok(());
        };
        if !path.exists() {
            return Err(StoreError::Io("quota counter file does not exist".into()));
        }
        let text = fs::read_to_string(&path).map_err(|e| StoreError::Io(e.to_string()))?;
        let file: UsageFile =
            serde_json::from_str(&text).map_err(|e| StoreError::Io(e.to_string()))?;
        if file.version != QUOTA_SCHEMA_VERSION {
            return Err(StoreError::Io(format!(
                "unsupported quota schema version {}",
                file.version
            )));
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *state = file;
        Ok(())
    }

    /// Atomically write the counter file (tmp + rename + fsync).
    fn persist(&self) -> Result<(), StoreError> {
        let Some(path) = self.quota_path() else {
            return Ok(());
        };
        let bytes = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            serde_json::to_vec_pretty(&*state).map_err(|e| StoreError::Io(e.to_string()))?
        };
        let tmp = crate::durable::unique_tmp_path(&path);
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

    /// Drop buckets older than today/yesterday, persisting the result.
    /// Best-effort: a persist failure here is logged, not fatal.
    fn prune_and_persist(&self) {
        let keep: Vec<String> = (0..QUOTA_KEEP_DAYS as i64)
            .map(|back| {
                (Utc::now() - chrono::Duration::days(back))
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .collect();
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.days.retain(|day, _| keep.contains(day));
        }
        if let Err(error) = self.persist() {
            tracing::warn!(%error, "quota pruning could not persist");
        }
    }

    /// Rebuild today's principal counts from the durable job store.
    /// Async jobs only — sync executions never create a job record, so
    /// their counts live in the counter file alone. Org counts are not
    /// rebuilt (jobs do not store the org). Project counts *are*
    /// rebuilt: `JobRecord` stores the project id when a job ran under
    /// a project (Phase 16).
    pub fn rebuild_from_jobs(&self, jobs: &JobStore) {
        let today = Self::today();
        let mut counts: HashMap<String, u64> = HashMap::new();
        let mut project_counts: HashMap<String, u64> = HashMap::new();
        let mut cursor: Option<String> = None;
        loop {
            let (page, next) = jobs.list(None, 100, cursor.as_deref());
            for record in &page {
                if record.created_at.format("%Y-%m-%d").to_string() == today {
                    if let Some(owner) = &record.owner {
                        *counts.entry(owner.clone()).or_insert(0) += 1;
                    }
                    if let Some(project_id) = record.project_id {
                        *project_counts.entry(project_id.to_string()).or_insert(0) += 1;
                    }
                }
            }
            match next {
                Some(next_cursor) => cursor = Some(next_cursor),
                None => break,
            }
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let day = state.days.entry(today).or_default();
        day.principals = counts;
        day.projects = project_counts;
    }

    /// Today's counts for a principal and (when given) its org.
    /// Returns `(principal_count, org_count)`; the org count is 0 when
    /// no org is given.
    pub fn counts_today(&self, principal: &str, org: Option<&str>) -> (u64, u64) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let day = match state.days.get(&Self::today()) {
            Some(day) => day,
            None => return (0, 0),
        };
        let principal_count = day.principals.get(principal).copied().unwrap_or(0);
        let org_count = match org {
            Some(org) => day.orgs.get(org).copied().unwrap_or(0),
            None => 0,
        };
        (principal_count, org_count)
    }

    /// Today's execution count for one project id (0 when none).
    pub fn project_count_today(&self, project_id: &str) -> u64 {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .days
            .get(&Self::today())
            .and_then(|day| day.projects.get(project_id))
            .copied()
            .unwrap_or(0)
    }

    /// Check both daily limits (`0` = unlimited) without recording.
    pub fn check(
        &self,
        principal: &str,
        org: Option<&str>,
        principal_limit: u64,
        org_limit: u64,
    ) -> Result<(), QuotaExceeded> {
        let (principal_count, org_count) = self.counts_today(principal, org);
        if principal_limit > 0 && principal_count >= principal_limit {
            return Err(QuotaExceeded {
                message: format!(
                    "daily execution quota exceeded for principal `{principal}` ({principal_count}/{principal_limit} today)"
                ),
            });
        }
        if let Some(org) = org {
            if org_limit > 0 && org_count >= org_limit {
                return Err(QuotaExceeded {
                    message: format!(
                        "daily execution quota exceeded for organization `{org}` ({org_count}/{org_limit} today)"
                    ),
                });
            }
        }
        Ok(())
    }

    /// Record one submission for a principal and (when given) its org.
    /// Persists the counter file; a persist failure is returned so the
    /// caller can fail the admission rather than admit uncounted work.
    pub fn record(&self, principal: &str, org: Option<&str>) -> Result<(), StoreError> {
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let day = state.days.entry(Self::today()).or_default();
            *day.principals.entry(principal.to_string()).or_insert(0) += 1;
            if let Some(org) = org {
                *day.orgs.entry(org.to_string()).or_insert(0) += 1;
            }
        }
        self.persist()
    }

    /// Check both limits and, when they pass, record the submission.
    /// The check and the increment share one lock hold, so two
    /// concurrent admissions cannot both pass on the same last slot;
    /// the persist afterwards re-locks to serialize the file write.
    pub fn check_and_record(
        &self,
        principal: &str,
        org: Option<&str>,
        principal_limit: u64,
        org_limit: u64,
    ) -> Result<(), QuotaExceeded> {
        self.check_and_record_with_project(principal, org, principal_limit, org_limit, None)
    }

    /// Like [`check_and_record`], plus an optional per-project daily
    /// limit (Phase 16): `project` is `(project_id, daily_limit)`.
    /// All three limits are checked before any counter is incremented,
    /// so a project-limit rejection does not consume principal/org
    /// quota, and vice versa.
    pub fn check_and_record_with_project(
        &self,
        principal: &str,
        org: Option<&str>,
        principal_limit: u64,
        org_limit: u64,
        project: Option<(&str, u64)>,
    ) -> Result<(), QuotaExceeded> {
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let today = Self::today();
            let day = state.days.get(&today);
            let principal_count = day
                .and_then(|day| day.principals.get(principal))
                .copied()
                .unwrap_or(0);
            let org_count = org
                .and_then(|org| day.and_then(|day| day.orgs.get(org)).copied())
                .unwrap_or(0);
            let project_count = project
                .and_then(|(id, _)| day.and_then(|day| day.projects.get(id)).copied())
                .unwrap_or(0);
            if principal_limit > 0 && principal_count >= principal_limit {
                return Err(QuotaExceeded {
                    message: format!(
                        "daily execution quota exceeded for principal `{principal}` ({principal_count}/{principal_limit} today)"
                    ),
                });
            }
            if let Some(org) = org {
                if org_limit > 0 && org_count >= org_limit {
                    return Err(QuotaExceeded {
                        message: format!(
                            "daily execution quota exceeded for organization `{org}` ({org_count}/{org_limit} today)"
                        ),
                    });
                }
            }
            if let Some((project_id, project_limit)) = project {
                if project_limit > 0 && project_count >= project_limit {
                    return Err(QuotaExceeded {
                        message: format!(
                            "daily execution quota exceeded for project `{project_id}` ({project_count}/{project_limit} today)"
                        ),
                    });
                }
            }
            let day = state.days.entry(today).or_default();
            *day.principals.entry(principal.to_string()).or_insert(0) += 1;
            if let Some(org) = org {
                *day.orgs.entry(org.to_string()).or_insert(0) += 1;
            }
            if let Some((project_id, _)) = project {
                *day.projects.entry(project_id.to_string()).or_insert(0) += 1;
            }
        }
        self.persist().map_err(|_| QuotaExceeded {
            message: "daily execution quota could not be recorded".into(),
        })
    }
}

/// Parse a daily-limit env var: a positive integer, or `0` (unlimited)
/// when unset, blank, or unparsable.
pub fn configured_daily_limit(var: &str) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::durable::JobRecord;
    use sandbox_common::{ExecutionRequest, Language, NetworkPolicy, ResourceLimits};
    use uuid::Uuid;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cortexenv-quota-{name}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn job_for(owner: &str) -> JobRecord {
        let request = ExecutionRequest {
            id: Uuid::new_v4(),
            language: Language::Python,
            code: "print(1)".to_string(),
            limits: ResourceLimits::default(),
            network: NetworkPolicy::Deny,
            artifacts: Vec::new(),
            profile: Default::default(),
        };
        JobRecord::new_queued(Uuid::new_v4(), Some(owner.to_string()), request, None)
    }

    #[test]
    fn daily_limits_are_enforced_per_principal_and_org() {
        let quota = DurableQuota::new_memory();
        assert!(quota.check("alice", Some("org-1"), 2, 2).is_ok());
        quota.record("alice", Some("org-1")).unwrap();
        quota.record("alice", Some("org-1")).unwrap();
        assert_eq!(quota.counts_today("alice", Some("org-1")), (2, 2));
        assert!(quota.check("alice", Some("org-1"), 2, 2).is_err());
        // Another principal in the same org is blocked by the org limit,
        // and a principal in another org is unaffected.
        assert!(quota.check("bob", Some("org-1"), 2, 2).is_err());
        assert!(quota.check("carol", Some("org-2"), 2, 2).is_ok());
        // Zero means unlimited.
        assert!(quota.check("alice", Some("org-1"), 0, 0).is_ok());
    }

    #[test]
    fn check_and_record_rejects_once_the_limit_is_reached() {
        let quota = DurableQuota::new_memory();
        assert!(quota.check_and_record("alice", None, 1, 0).is_ok());
        let error = quota
            .check_and_record("alice", None, 1, 0)
            .expect_err("second admission must exceed the limit of 1");
        assert!(error.message.contains("alice"));
        assert_eq!(quota.counts_today("alice", None), (1, 0));
    }

    #[test]
    fn usage_survives_reopen() {
        let dir = test_dir("reopen");
        let jobs = JobStore::open(&dir, 1000).unwrap();
        {
            let quota = DurableQuota::open(&dir, &jobs).unwrap();
            quota.record("alice", Some("org-1")).unwrap();
            quota.record("alice", Some("org-1")).unwrap();
            quota.record("bob", None).unwrap();
        }
        let jobs = JobStore::open(&dir, 1000).unwrap();
        let quota = DurableQuota::open(&dir, &jobs).unwrap();
        assert_eq!(quota.counts_today("alice", Some("org-1")), (2, 2));
        assert_eq!(quota.counts_today("bob", None), (1, 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rebuild_from_jobs_recovers_principal_counts() {
        let dir = test_dir("rebuild");
        let jobs = JobStore::open(&dir, 1000).unwrap();
        jobs.insert_queued(job_for("alice")).unwrap();
        jobs.insert_queued(job_for("alice")).unwrap();
        jobs.insert_queued(job_for("bob")).unwrap();
        // No counter file yet: open rebuilds from the job store.
        let quota = DurableQuota::open(&dir, &jobs).unwrap();
        assert_eq!(quota.counts_today("alice", None), (2, 0));
        assert_eq!(quota.counts_today("bob", None), (1, 0));
        // Org counts cannot be rebuilt from jobs (no org on JobRecord).
        assert_eq!(quota.counts_today("alice", Some("org-1")), (2, 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_days_are_pruned_on_open() {
        let dir = test_dir("prune");
        let jobs = JobStore::open(&dir, 1000).unwrap();
        let quota = DurableQuota::open(&dir, &jobs).unwrap();
        {
            let mut state = quota
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.days.insert(
                "2020-01-01".to_string(),
                DayUsage {
                    principals: HashMap::from([("old".to_string(), 9)]),
                    orgs: HashMap::new(),
                    projects: HashMap::new(),
                },
            );
        }
        quota.persist().unwrap();
        drop(quota);
        let jobs = JobStore::open(&dir, 1000).unwrap();
        let quota = DurableQuota::open(&dir, &jobs).unwrap();
        let state = quota
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!state.days.contains_key("2020-01-01"));
        // At most today's (possibly empty, from the rebuild) entry may remain.
        assert!(state.days.len() <= 1);
        drop(state);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_counter_file_rebuilds_from_jobs_instead_of_failing() {
        let dir = test_dir("corrupt");
        let jobs = JobStore::open(&dir, 1000).unwrap();
        jobs.insert_queued(job_for("alice")).unwrap();
        fs::create_dir_all(dir.join("quota")).unwrap();
        fs::write(dir.join("quota").join("usage.json"), "{not json").unwrap();
        let quota = DurableQuota::open(&dir, &jobs).unwrap();
        assert_eq!(quota.counts_today("alice", None), (1, 0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_daily_limit_is_enforced_without_consuming_other_quotas() {
        let quota = DurableQuota::new_memory();
        // Limit 1 for the project: first admission passes and counts
        // against all three buckets.
        assert!(quota
            .check_and_record_with_project("alice", Some("org-1"), 10, 10, Some(("proj-1", 1)))
            .is_ok());
        assert_eq!(quota.project_count_today("proj-1"), 1);
        assert_eq!(quota.counts_today("alice", Some("org-1")), (1, 1));
        // Second admission under the same project is rejected, and the
        // rejection consumed no principal/org quota.
        let error = quota
            .check_and_record_with_project("alice", Some("org-1"), 10, 10, Some(("proj-1", 1)))
            .expect_err("second admission must exceed the project limit of 1");
        assert!(error.message.contains("proj-1"));
        assert_eq!(quota.counts_today("alice", Some("org-1")), (1, 1));
        // Another project is unaffected; unlimited (0) admits freely.
        assert!(quota
            .check_and_record_with_project("alice", Some("org-1"), 10, 10, Some(("proj-2", 1)))
            .is_ok());
        assert!(quota
            .check_and_record_with_project("alice", Some("org-1"), 10, 10, Some(("proj-1", 0)))
            .is_ok());
        assert_eq!(quota.project_count_today("proj-1"), 2);
    }

    #[test]
    fn project_counts_rebuild_from_jobs_and_survive_reopen() {
        let dir = test_dir("project-rebuild");
        let jobs = JobStore::open(&dir, 1000).unwrap();
        let mut job = job_for("alice");
        job.project_id = Some(Uuid::new_v4());
        let project_id = job.project_id.unwrap();
        jobs.insert_queued(job).unwrap();
        jobs.insert_queued(job_for("bob")).unwrap();
        // No counter file yet: open rebuilds principal AND project counts.
        let quota = DurableQuota::open(&dir, &jobs).unwrap();
        assert_eq!(quota.project_count_today(&project_id.to_string()), 1);
        assert_eq!(quota.counts_today("alice", None), (1, 0));
        // A sync-style record under the project persists across reopen.
        quota
            .check_and_record_with_project("carol", None, 0, 0, Some((&project_id.to_string(), 10)))
            .unwrap();
        drop(quota);
        let jobs = JobStore::open(&dir, 1000).unwrap();
        let quota = DurableQuota::open(&dir, &jobs).unwrap();
        assert_eq!(quota.project_count_today(&project_id.to_string()), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn configured_daily_limit_parses() {
        std::env::remove_var("CORTEXENV_TEST_DAILY_LIMIT");
        assert_eq!(configured_daily_limit("CORTEXENV_TEST_DAILY_LIMIT"), 0);
        std::env::set_var("CORTEXENV_TEST_DAILY_LIMIT", "25");
        assert_eq!(configured_daily_limit("CORTEXENV_TEST_DAILY_LIMIT"), 25);
        std::env::set_var("CORTEXENV_TEST_DAILY_LIMIT", "bogus");
        assert_eq!(configured_daily_limit("CORTEXENV_TEST_DAILY_LIMIT"), 0);
        std::env::remove_var("CORTEXENV_TEST_DAILY_LIMIT");
    }
}
