//! Append-only audit log with a hash chain (Phase 6).
//!
//! Events are JSON lines under `<data>/audit/audit.jsonl` (or an in-memory
//! ring buffer when no data directory is configured). Every entry carries
//! the SHA-256 of the previous entry's hash, so deleting or editing an
//! entry breaks `verify()`. Appends fsync the file; the log is never
//! truncated or rewritten by the service.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

/// Audit event kinds recorded by the service.
pub mod kinds {
    /// The server started (includes the deployed policy summary).
    pub const SERVER_START: &str = "server.start";
    /// An authentication attempt was rejected.
    pub const AUTH_LOGIN_FAILED: &str = "auth.login_failed";
    /// A principal authenticated for the first time in this process.
    pub const AUTH_LOGIN_SUCCESS: &str = "auth.login_success";
    /// An async job was submitted.
    pub const EXECUTION_SUBMITTED: &str = "execution.submitted";
    /// A job completed.
    pub const EXECUTION_COMPLETED: &str = "execution.completed";
    /// A job failed (runtime or infrastructure).
    pub const EXECUTION_FAILED: &str = "execution.failed";
    /// A job was cancelled.
    pub const EXECUTION_CANCELLED: &str = "execution.cancelled";
    /// A job record was deleted.
    pub const EXECUTION_DELETED: &str = "execution.deleted";
    /// An artifact was uploaded.
    pub const ARTIFACT_UPLOADED: &str = "artifact.uploaded";
    /// An artifact was downloaded.
    pub const ARTIFACT_DOWNLOADED: &str = "artifact.downloaded";
    /// A destructive-action approval was requested.
    pub const APPROVAL_REQUESTED: &str = "approval.requested";
    /// A destructive-action approval was decided (approved/denied).
    pub const APPROVAL_DECIDED: &str = "approval.decided";
    /// A destructive action was blocked for lack of approval.
    pub const APPROVAL_BLOCKED: &str = "approval.blocked";
    /// An agent session run completed over HTTP (Phase 15).
    pub const AGENT_SESSION_RUN: &str = "agent.session.run";
    /// A project was created (Phase 16).
    pub const PROJECT_CREATED: &str = "project.created";
    /// A project was deleted (Phase 16).
    pub const PROJECT_DELETED: &str = "project.deleted";
    /// A project member was added or had their role changed (Phase 16).
    pub const PROJECT_MEMBER_ADDED: &str = "project.member_added";
    /// A project member was removed (Phase 16).
    pub const PROJECT_MEMBER_REMOVED: &str = "project.member_removed";
    /// A project's policy was changed through the policy endpoint
    /// (Phase 19): name or quota limits, with before/after values
    /// in the event details.
    pub const PROJECT_POLICY_CHANGED: &str = "project.policy_changed";
}

/// One audit event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    /// Monotonic sequence number (per log).
    pub seq: u64,
    /// Event time.
    pub ts: DateTime<Utc>,
    /// Acting principal id, or `anonymous`.
    pub actor: String,
    /// Acting principal's organization, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    /// Event kind (see [`kinds`]).
    pub event: String,
    /// Related job id, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<Uuid>,
    /// Related artifact SHA-256, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
    /// Free-form detail (secret-redacted before storage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// SHA-256 of the previous entry's hash (`"genesis"` for the first).
    pub prev_hash: String,
    /// SHA-256 of this entry (prev_hash + canonical event JSON).
    pub hash: String,
}

/// Append-only audit log.
pub struct AuditLog {
    path: Option<PathBuf>,
    memory: Mutex<VecDeque<AuditEvent>>,
    last_hash: Mutex<String>,
    next_seq: Mutex<u64>,
}

impl AuditLog {
    /// Open the audit log under a data directory (creates `audit/`).
    pub fn open(data_dir: &Path) -> Self {
        let dir = data_dir.join("audit");
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("audit.jsonl");
        let log = Self {
            path: Some(path),
            memory: Mutex::new(VecDeque::new()),
            last_hash: Mutex::new("genesis".into()),
            next_seq: Mutex::new(0),
        };
        log.load_existing();
        log
    }

    /// Create an in-memory-only audit log (bounded to 1,000 events).
    pub fn new_memory() -> Self {
        Self {
            path: None,
            memory: Mutex::new(VecDeque::new()),
            last_hash: Mutex::new("genesis".into()),
            next_seq: Mutex::new(0),
        }
    }

    fn load_existing(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let Ok(text) = fs::read_to_string(path) else {
            return;
        };
        let mut memory = self
            .memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut last_hash = self
            .last_hash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next_seq = self
            .next_seq
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for line in text.lines() {
            if let Ok(event) = serde_json::from_str::<AuditEvent>(line) {
                *last_hash = event.hash.clone();
                *next_seq = event.seq + 1;
                memory.push_back(event);
            }
        }
    }

    /// Append an event. The detail is secret-redacted before storage.
    pub fn append(
        &self,
        actor: &str,
        org: Option<&str>,
        event: &str,
        job_id: Option<Uuid>,
        artifact: Option<&str>,
        detail: Option<String>,
    ) {
        let detail = detail.map(|text| crate::redact::redact_secrets(&text));
        let mut last_hash = self
            .last_hash
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next_seq = self
            .next_seq
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut entry = AuditEvent {
            seq: *next_seq,
            ts: Utc::now(),
            actor: actor.to_string(),
            org: org.map(str::to_string),
            event: event.to_string(),
            job_id,
            artifact: artifact.map(str::to_string),
            detail,
            prev_hash: last_hash.clone(),
            hash: String::new(),
        };
        entry.hash = Self::hash_entry(&entry);
        *last_hash = entry.hash.clone();
        *next_seq += 1;
        if let Some(path) = &self.path {
            if let Ok(line) = serde_json::to_string(&entry) {
                use std::io::Write;
                if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(file, "{line}");
                    let _ = file.sync_all();
                }
            }
        }
        let mut memory = self
            .memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        memory.push_back(entry);
        while memory.len() > 1_000 {
            memory.pop_front();
        }
    }

    /// Hash one entry (prev_hash + canonical JSON of the other fields).
    fn hash_entry(entry: &AuditEvent) -> String {
        let mut hasher = sha2::Sha256::new();
        hasher.update(entry.prev_hash.as_bytes());
        let canonical = serde_json::json!({
            "seq": entry.seq,
            "ts": entry.ts,
            "actor": entry.actor,
            "org": entry.org,
            "event": entry.event,
            "job_id": entry.job_id,
            "artifact": entry.artifact,
            "detail": entry.detail,
        });
        if let Ok(bytes) = serde_json::to_vec(&canonical) {
            hasher.update(bytes);
        }
        hex::encode(hasher.finalize())
    }

    /// Read events newest-first, paginated by sequence cursor.
    pub fn read(&self, limit: usize, after_seq: Option<u64>) -> (Vec<AuditEvent>, Option<u64>) {
        let memory = self
            .memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut events: Vec<AuditEvent> = memory.iter().rev().cloned().collect();
        if let Some(after) = after_seq {
            events.retain(|event| event.seq < after);
        }
        let page: Vec<AuditEvent> = events.into_iter().take(limit.clamp(1, 100)).collect();
        let next = page.last().map(|event| event.seq);
        (page, next)
    }

    /// Number of events held in memory.
    pub fn len(&self) -> usize {
        self.memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Whether the log holds no events.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Verify the hash chain of the on-disk log (or the in-memory log when
    /// no data directory is configured). Returns false on any gap, edit,
    /// or deletion.
    pub fn verify(&self) -> bool {
        let events: Vec<AuditEvent> = match &self.path {
            Some(path) => match fs::read_to_string(path) {
                Ok(text) => text
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .collect(),
                Err(_) => return self.memory_verify(),
            },
            None => return self.memory_verify(),
        };
        let mut prev = "genesis".to_string();
        let mut seq = 0u64;
        for event in &events {
            if event.seq != seq || event.prev_hash != prev {
                return false;
            }
            if Self::hash_entry(event) != event.hash {
                return false;
            }
            prev = event.hash.clone();
            seq += 1;
        }
        true
    }

    fn memory_verify(&self) -> bool {
        let memory = self
            .memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut prev = "genesis".to_string();
        let mut seq = 0u64;
        for event in memory.iter() {
            if event.seq != seq || event.prev_hash != prev {
                return false;
            }
            if Self::hash_entry(event) != event.hash {
                return false;
            }
            prev = event.hash.clone();
            seq += 1;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_chain_verifies_and_detects_tampering() {
        let dir = std::env::temp_dir().join(format!("cortexenv-audit-{}", Uuid::new_v4()));
        let log = AuditLog::open(&dir);
        log.append(
            "alice",
            Some("org-1"),
            kinds::EXECUTION_SUBMITTED,
            Some(Uuid::new_v4()),
            None,
            Some("print(1)".into()),
        );
        log.append(
            "alice",
            Some("org-1"),
            kinds::EXECUTION_COMPLETED,
            None,
            None,
            None,
        );
        log.append(
            "bob",
            None,
            kinds::AUTH_LOGIN_FAILED,
            None,
            None,
            Some("bad token".into()),
        );
        assert_eq!(log.len(), 3);
        assert!(log.verify());
        let (page, cursor) = log.read(2, None);
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].event, kinds::AUTH_LOGIN_FAILED);
        assert!(cursor.is_some());
        let (page2, _) = log.read(2, cursor);
        assert_eq!(page2.len(), 1);
        // Tamper with the on-disk log: verification must fail.
        let path = dir.join("audit").join("audit.jsonl");
        let mut text = fs::read_to_string(&path).unwrap();
        text = text.replacen("alice", "mallory", 1);
        fs::write(&path, text).unwrap();
        assert!(!log.verify());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_log_survives_reopen() {
        let dir = std::env::temp_dir().join(format!("cortexenv-audit-{}", Uuid::new_v4()));
        {
            let log = AuditLog::open(&dir);
            log.append("alice", None, kinds::EXECUTION_SUBMITTED, None, None, None);
        }
        let log = AuditLog::open(&dir);
        assert_eq!(log.len(), 1);
        assert!(log.verify());
        log.append("alice", None, kinds::EXECUTION_COMPLETED, None, None, None);
        assert_eq!(log.len(), 2);
        assert!(log.verify());
        let _ = fs::remove_dir_all(&dir);
    }
}
