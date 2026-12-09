//! Destructive-action approval gate (Phase 9).
//!
//! Actions that delete/overwrite/export data or run outside the
//! sandbox require an explicit user approval record: pending →
//! approved/denied, with an expiry. An unapproved destructive action
//! is blocked and audit-logged.
//!
//! The gate is an explicit confirmation step, not segregation of
//! duties: in this single-node MVP the same principal may request and
//! approve their own action, but the request and the decision are
//! separate, individually audit-logged actions, and the agent has no
//! access to this API at all — it can never approve anything for
//! itself. A future multi-user phase can restrict approval to a
//! second principal.
//!
//! Approvals live in memory only: a restart drops pending approvals,
//! which fails closed (the action must be requested again). An
//! approval is single-use: once consumed by an enforcement point it
//! cannot authorize a second action.

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Default approval lifetime: 15 minutes.
pub const DEFAULT_APPROVAL_TTL_SECS: u64 = 900;
/// Minimum approval lifetime: 1 minute.
pub const MIN_APPROVAL_TTL_SECS: u64 = 60;
/// Maximum approval lifetime: 24 hours.
pub const MAX_APPROVAL_TTL_SECS: u64 = 86_400;

/// A destructive action that needs user approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DestructiveAction {
    /// Delete a job record.
    DeleteJob,
    /// Delete an artifact.
    DeleteArtifact,
    /// Export data out of the service.
    ExportData,
    /// Overwrite a workspace file.
    OverwriteWorkspaceFile,
    /// Run code outside the sandbox.
    RunOutsideSandbox,
    /// Mark an analysis result as final.
    FinalizeResult,
}

impl std::fmt::Display for DestructiveAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::DeleteJob => "delete_job",
            Self::DeleteArtifact => "delete_artifact",
            Self::ExportData => "export_data",
            Self::OverwriteWorkspaceFile => "overwrite_workspace_file",
            Self::RunOutsideSandbox => "run_outside_sandbox",
            Self::FinalizeResult => "finalize_result",
        })
    }
}

/// Lifecycle state of an approval record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    /// Waiting for a decision.
    Pending,
    /// Approved and usable until expiry (single-use).
    Approved,
    /// Denied by the decider.
    Denied,
    /// Lapsed without a decision (or before use).
    Expired,
}

/// One approval record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRecord {
    /// Stable approval id (sent as `X-Approval-Id` to enforcement points).
    pub id: Uuid,
    /// Action this approval authorizes.
    pub action: DestructiveAction,
    /// Related job id, when the action targets one job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<Uuid>,
    /// Human-readable target (job id, file path, export description).
    pub target: String,
    /// Who requested the approval.
    pub requested_by: String,
    /// Why the action is needed.
    pub reason: String,
    /// Current state.
    pub status: ApprovalStatus,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Decision/use deadline.
    pub expires_at: DateTime<Utc>,
    /// Who decided, once decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    /// Decision time, once decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<DateTime<Utc>>,
    /// Whether the approval was already consumed by an enforcement point.
    pub consumed: bool,
}

/// Errors from the approval store.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ApprovalError {
    /// No record with that id.
    #[error("approval not found")]
    NotFound,
    /// The record is not pending (already decided or expired).
    #[error("approval is not pending")]
    NotPending,
    /// The record lapsed without a decision (or before use).
    #[error("approval has expired")]
    Expired,
    /// The approval authorizes a different action.
    #[error("approval authorizes a different action")]
    WrongAction,
    /// The approval targets a different job.
    #[error("approval targets a different job")]
    WrongTarget,
    /// The approval was already consumed.
    #[error("approval was already used")]
    Consumed,
}

/// In-memory approval store.
pub struct ApprovalStore {
    records: DashMap<Uuid, ApprovalRecord>,
}

impl ApprovalStore {
    /// Create an empty store.
    pub fn new() -> Self {
        Self {
            records: DashMap::new(),
        }
    }

    /// Request approval for a destructive action. The TTL is clamped to
    /// 60s..=24h (default 15 minutes when unset).
    pub fn request(
        &self,
        requested_by: &str,
        action: DestructiveAction,
        job_id: Option<Uuid>,
        target: impl Into<String>,
        reason: impl Into<String>,
        expires_in_secs: Option<u64>,
    ) -> ApprovalRecord {
        let now = Utc::now();
        let ttl = expires_in_secs
            .unwrap_or(DEFAULT_APPROVAL_TTL_SECS)
            .clamp(MIN_APPROVAL_TTL_SECS, MAX_APPROVAL_TTL_SECS);
        let record = ApprovalRecord {
            id: Uuid::new_v4(),
            action,
            job_id,
            target: target.into(),
            requested_by: requested_by.to_string(),
            reason: reason.into(),
            status: ApprovalStatus::Pending,
            created_at: now,
            expires_at: now + ChronoDuration::seconds(ttl as i64),
            decided_by: None,
            decided_at: None,
            consumed: false,
        };
        self.records.insert(record.id, record.clone());
        record
    }

    /// Fetch one record.
    pub fn get(&self, id: &Uuid) -> Option<ApprovalRecord> {
        self.records.get(id).map(|entry| entry.clone())
    }

    /// All records, newest first.
    pub fn list(&self) -> Vec<ApprovalRecord> {
        let mut records: Vec<ApprovalRecord> =
            self.records.iter().map(|entry| entry.clone()).collect();
        records.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        records
    }

    /// Decide a pending approval. An expired pending record is marked
    /// expired and the decision is refused.
    pub fn decide(
        &self,
        id: &Uuid,
        approve: bool,
        decided_by: &str,
    ) -> Result<ApprovalRecord, ApprovalError> {
        let mut entry = self.records.get_mut(id).ok_or(ApprovalError::NotFound)?;
        if entry.status != ApprovalStatus::Pending {
            return Err(ApprovalError::NotPending);
        }
        if Utc::now() > entry.expires_at {
            entry.status = ApprovalStatus::Expired;
            return Err(ApprovalError::Expired);
        }
        entry.status = if approve {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Denied
        };
        entry.decided_by = Some(decided_by.to_string());
        entry.decided_at = Some(Utc::now());
        Ok(entry.clone())
    }

    /// Validate an approval for an enforcement point and consume it
    /// (single-use). Fails when the record is missing, not approved,
    /// expired, already used, or authorizes a different action/job.
    pub fn take(
        &self,
        id: &Uuid,
        action: DestructiveAction,
        job_id: Option<Uuid>,
    ) -> Result<ApprovalRecord, ApprovalError> {
        let mut entry = self.records.get_mut(id).ok_or(ApprovalError::NotFound)?;
        if entry.status != ApprovalStatus::Approved {
            if entry.status == ApprovalStatus::Pending && Utc::now() > entry.expires_at {
                entry.status = ApprovalStatus::Expired;
                return Err(ApprovalError::Expired);
            }
            return Err(ApprovalError::NotPending);
        }
        if Utc::now() > entry.expires_at {
            entry.status = ApprovalStatus::Expired;
            return Err(ApprovalError::Expired);
        }
        if entry.consumed {
            return Err(ApprovalError::Consumed);
        }
        if entry.action != action {
            return Err(ApprovalError::WrongAction);
        }
        if entry.job_id != job_id {
            return Err(ApprovalError::WrongTarget);
        }
        entry.consumed = true;
        Ok(entry.clone())
    }

    /// Mark pending records past their deadline as expired. Returns the
    /// number of records expired.
    pub fn sweep_expired(&self) -> usize {
        let now = Utc::now();
        let mut count = 0;
        for mut entry in self.records.iter_mut() {
            if entry.status == ApprovalStatus::Pending && now > entry.expires_at {
                entry.status = ApprovalStatus::Expired;
                count += 1;
            }
        }
        count
    }

    /// Number of records held.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether the store holds no records.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

impl Default for ApprovalStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> Uuid {
        Uuid::new_v4()
    }

    #[test]
    fn request_starts_pending_with_clamped_ttl() {
        let store = ApprovalStore::new();
        let record = store.request(
            "alice",
            DestructiveAction::DeleteJob,
            Some(job()),
            "job-1",
            "no longer needed",
            None,
        );
        assert_eq!(record.status, ApprovalStatus::Pending);
        assert!(!record.consumed);
        assert_eq!(
            (record.expires_at - record.created_at).num_seconds(),
            DEFAULT_APPROVAL_TTL_SECS as i64
        );
        // TTL clamps to the 60s..=24h range.
        let short = store.request(
            "alice",
            DestructiveAction::ExportData,
            None,
            "csv",
            "x",
            Some(5),
        );
        assert_eq!(
            (short.expires_at - short.created_at).num_seconds(),
            MIN_APPROVAL_TTL_SECS as i64
        );
        let long = store.request(
            "alice",
            DestructiveAction::ExportData,
            None,
            "csv",
            "x",
            Some(999_999),
        );
        assert_eq!(
            (long.expires_at - long.created_at).num_seconds(),
            MAX_APPROVAL_TTL_SECS as i64
        );
    }

    #[test]
    fn approve_then_take_consumes_single_use() {
        let store = ApprovalStore::new();
        let job_id = job();
        let record = store.request(
            "alice",
            DestructiveAction::DeleteJob,
            Some(job_id),
            "job-1",
            "cleanup",
            None,
        );
        // Pending approvals cannot authorize anything.
        assert!(matches!(
            store.take(&record.id, DestructiveAction::DeleteJob, Some(job_id)),
            Err(ApprovalError::NotPending)
        ));
        let decided = store.decide(&record.id, true, "alice").unwrap();
        assert_eq!(decided.status, ApprovalStatus::Approved);
        assert_eq!(decided.decided_by.as_deref(), Some("alice"));
        // Double decision is refused.
        assert!(matches!(
            store.decide(&record.id, false, "alice"),
            Err(ApprovalError::NotPending)
        ));
        let used = store
            .take(&record.id, DestructiveAction::DeleteJob, Some(job_id))
            .unwrap();
        assert!(used.consumed);
        // Single-use: the second enforcement is blocked.
        assert!(matches!(
            store.take(&record.id, DestructiveAction::DeleteJob, Some(job_id)),
            Err(ApprovalError::Consumed)
        ));
    }

    #[test]
    fn deny_blocks_use_and_wrong_action_or_job_is_rejected() {
        let store = ApprovalStore::new();
        let job_id = job();
        let denied = store.request(
            "alice",
            DestructiveAction::DeleteJob,
            Some(job_id),
            "job-1",
            "cleanup",
            None,
        );
        store.decide(&denied.id, false, "alice").unwrap();
        assert!(matches!(
            store.take(&denied.id, DestructiveAction::DeleteJob, Some(job_id)),
            Err(ApprovalError::NotPending)
        ));

        let record = store.request(
            "alice",
            DestructiveAction::DeleteJob,
            Some(job_id),
            "job-1",
            "cleanup",
            None,
        );
        store.decide(&record.id, true, "alice").unwrap();
        assert!(matches!(
            store.take(&record.id, DestructiveAction::ExportData, Some(job_id)),
            Err(ApprovalError::WrongAction)
        ));
        assert!(matches!(
            store.take(&record.id, DestructiveAction::DeleteJob, Some(job())),
            Err(ApprovalError::WrongTarget)
        ));
        assert!(matches!(
            store.take(&Uuid::new_v4(), DestructiveAction::DeleteJob, Some(job_id)),
            Err(ApprovalError::NotFound)
        ));
    }

    #[test]
    fn expired_pending_records_are_marked_on_decide_and_sweep() {
        let store = ApprovalStore::new();
        let record = store.request(
            "alice",
            DestructiveAction::ExportData,
            None,
            "csv",
            "x",
            Some(60),
        );
        // Force expiry by editing the stored record (test-only shortcut).
        {
            let mut entry = store.records.get_mut(&record.id).unwrap();
            entry.expires_at = Utc::now() - ChronoDuration::seconds(1);
        }
        assert!(matches!(
            store.decide(&record.id, true, "alice"),
            Err(ApprovalError::Expired)
        ));
        assert_eq!(
            store.get(&record.id).unwrap().status,
            ApprovalStatus::Expired
        );

        let second = store.request(
            "alice",
            DestructiveAction::ExportData,
            None,
            "csv",
            "x",
            Some(60),
        );
        {
            let mut entry = store.records.get_mut(&second.id).unwrap();
            entry.expires_at = Utc::now() - ChronoDuration::seconds(1);
        }
        assert_eq!(store.sweep_expired(), 1);
        assert_eq!(
            store.get(&second.id).unwrap().status,
            ApprovalStatus::Expired
        );
        assert_eq!(store.sweep_expired(), 0);
    }

    #[test]
    fn list_is_newest_first() {
        let store = ApprovalStore::new();
        let first = store.request("alice", DestructiveAction::ExportData, None, "a", "x", None);
        let second = store.request("alice", DestructiveAction::ExportData, None, "b", "x", None);
        let listed = store.list();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, second.id);
        assert_eq!(listed[1].id, first.id);
    }
}
