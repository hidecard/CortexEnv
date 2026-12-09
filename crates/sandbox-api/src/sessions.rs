//! Stateful agent sessions (Phase 14).
//!
//! A session is a durable ReAct conversation: the message history and
//! the tool steps, persisted under the data directory
//! (`sessions/<uuid>.json`, atomic tmp+rename+fsync like `JobStore`) so
//! a conversation survives a restart and can be resumed by a later
//! run. With no data directory the store is in-memory only, like the
//! rest of the server in that mode.
//!
//! The record type lives here (not in `sandbox-agent`) because this
//! crate owns the durable store and the HTTP server, and `sandbox-agent`
//! depends on `sandbox-api` — the reverse would be a cargo package
//! cycle. The agent's resume runner (`sandbox-agent::sessions`)
//! converts between this record and the agent's `AgentStep` /
//! `RunMetadata` types; the message type is shared via
//! `sandbox-common::chat`.
//!
//! Sessions are conversation state, not execution authorization: the
//! guardrails (budgets, tool allowlist, network deny, injection
//! boundary) are enforced by the ReAct loop on every run, resumed or
//! not. A session's `status` records the last run's outcome only —
//! `Failed` never blocks resuming with a fresh per-run budget.
//!
//! What is NOT here (documented gap): the HTTP API manages sessions
//! (create/list/get/delete) but has no `run` endpoint — running a
//! session needs the ReAct loop, which lives in `sandbox-agent`, and
//! this package cannot depend on it (package cycle). Runs go through
//! the agent Rust API (`sandbox-agent::sessions::run_in_session`) or
//! the CLI (`cortexenv agent session run`). Exposing run over HTTP
//! needs the ReAct loop in a crate both sides can depend on; see
//! `docs/agent-sessions.md`.

use chrono::{DateTime, Utc};
use dashmap::DashMap;
use sandbox_common::{chat::ChatMessage, Language};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// Current on-disk format version for session files.
pub const SESSION_SCHEMA_VERSION: u32 = 1;

/// One tool execution inside a session, persisted. Mirrors
/// `sandbox-agent::react::AgentStep`; the conversion lives in
/// `sandbox-agent::sessions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStep {
    /// Runtime the code ran on.
    pub language: Language,
    /// Process exit code, if the program finished.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Whether the execution hit its deadline.
    #[serde(default)]
    pub timed_out: bool,
    /// True only for exit code 0 without a timeout.
    #[serde(default)]
    pub success: bool,
    /// Whether the output was quarantined by the injection boundary.
    #[serde(default)]
    pub quarantined: bool,
    /// Injection categories detected in this step's output.
    #[serde(default)]
    pub injection_categories: Vec<String>,
    /// Bounded stdout excerpt (original text, stored for the caller).
    #[serde(default)]
    pub stdout_excerpt: String,
}

/// Last-run outcome of a session (informational only; never gates a resume).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    /// No run has finished yet, or the session was never run.
    #[default]
    Active,
    /// The last run returned a final answer.
    Completed,
    /// The last run ended in an error (e.g. budget exhausted).
    Failed,
}

/// A durable agent conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    /// Stable session identifier.
    pub id: Uuid,
    /// Owning principal, if authenticated.
    #[serde(default)]
    pub owner: Option<String>,
    /// Human-readable title.
    pub title: String,
    /// Last-run outcome (informational only).
    #[serde(default)]
    pub status: SessionStatus,
    /// Conversation history, excluding the system prompt (rebuilt fresh
    /// on every run).
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    /// Tool steps, in order, across all runs in this session.
    #[serde(default)]
    pub steps: Vec<SessionStep>,
    /// Sandbox executions across all runs in this session.
    #[serde(default)]
    pub executions_total: usize,
    /// Model calls across all runs in this session.
    #[serde(default)]
    pub model_calls_total: usize,
    /// Estimated tokens across all runs in this session.
    #[serde(default)]
    pub tokens_estimated_total: usize,
    /// Repair executions across all runs in this session.
    #[serde(default)]
    pub repairs_total: usize,
    /// Final answer of the last successful run, if any.
    #[serde(default)]
    pub last_answer: Option<String>,
    /// Reproducibility metadata of the last successful run, as JSON
    /// (`sandbox-agent::config::RunMetadata`; kept as a value here so
    /// this crate does not depend on the agent).
    #[serde(default)]
    pub last_metadata: Option<serde_json::Value>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last update time.
    pub updated_at: DateTime<Utc>,
}

impl AgentSession {
    /// Create a fresh session. A blank title becomes "Untitled session";
    /// titles are capped at 200 characters.
    pub fn new(owner: Option<String>, title: String) -> Self {
        let title = title.trim();
        let title = if title.is_empty() {
            "Untitled session".to_string()
        } else {
            title.chars().take(200).collect()
        };
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            owner,
            title,
            status: SessionStatus::Active,
            messages: Vec::new(),
            steps: Vec::new(),
            executions_total: 0,
            model_calls_total: 0,
            tokens_estimated_total: 0,
            repairs_total: 0,
            last_answer: None,
            last_metadata: None,
            created_at: now,
            updated_at: now,
        }
    }
}

/// Errors from the session store.
#[derive(Debug)]
pub enum SessionError {
    /// The session does not exist.
    NotFound,
    /// The session already exists.
    AlreadyExists,
    /// Filesystem or serialization failure.
    Io(String),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "session not found"),
            Self::AlreadyExists => write!(f, "session already exists"),
            Self::Io(message) => write!(f, "session store I/O error: {message}"),
        }
    }
}

impl std::error::Error for SessionError {}

/// Persistent session storage. Object-safe so the API state can hold a
/// file-backed or in-memory store behind one pointer.
pub trait SessionStore: Send + Sync {
    /// Insert a fresh session. Errors when the id already exists.
    fn create(&self, session: AgentSession) -> Result<(), SessionError>;
    /// Load one session by id.
    fn get(&self, id: &Uuid) -> Option<AgentSession>;
    /// Overwrite a session (create-or-update).
    fn save(&self, session: &AgentSession) -> Result<(), SessionError>;
    /// Delete a session. Returns false when it did not exist.
    fn delete(&self, id: &Uuid) -> bool;
    /// List sessions newest-first. `None` lists everything (operators);
    /// `Some(owner)` lists only that owner's sessions.
    fn list_for_owner(&self, owner: Option<&str>) -> Vec<AgentSession>;
}

/// In-memory session store.
pub struct MemorySessionStore {
    sessions: DashMap<Uuid, AgentSession>,
}

impl MemorySessionStore {
    /// Create an empty in-memory store.
    pub fn new() -> Self {
        Self {
            sessions: DashMap::new(),
        }
    }
}

impl Default for MemorySessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionStore for MemorySessionStore {
    fn create(&self, session: AgentSession) -> Result<(), SessionError> {
        if self.sessions.contains_key(&session.id) {
            return Err(SessionError::AlreadyExists);
        }
        self.sessions.insert(session.id, session);
        Ok(())
    }

    fn get(&self, id: &Uuid) -> Option<AgentSession> {
        self.sessions.get(id).map(|entry| entry.value().clone())
    }

    fn save(&self, session: &AgentSession) -> Result<(), SessionError> {
        self.sessions.insert(session.id, session.clone());
        Ok(())
    }

    fn delete(&self, id: &Uuid) -> bool {
        self.sessions.remove(id).is_some()
    }

    fn list_for_owner(&self, owner: Option<&str>) -> Vec<AgentSession> {
        let mut sessions: Vec<AgentSession> = self
            .sessions
            .iter()
            .map(|entry| entry.value().clone())
            .filter(|session| match (owner, &session.owner) {
                (None, _) => true,
                (Some(expected), Some(actual)) => expected == actual,
                (Some(_), None) => false,
            })
            .collect();
        sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        sessions
    }
}

/// File-backed session store under `<data-dir>/sessions/`.
pub struct FileSessionStore {
    dir: Option<PathBuf>,
    sessions: DashMap<Uuid, AgentSession>,
}

impl FileSessionStore {
    /// Open (or create) the file-backed store, loading every
    /// `sessions/<uuid>.json`. A corrupt file is skipped with a warning
    /// instead of failing the open — one bad session must not brick the
    /// server.
    pub fn open(dir: &Path) -> Result<Self, SessionError> {
        let sessions_dir = dir.join("sessions");
        fs::create_dir_all(&sessions_dir).map_err(|e| SessionError::Io(e.to_string()))?;
        let store = Self {
            dir: Some(dir.to_path_buf()),
            sessions: DashMap::new(),
        };
        let entries = fs::read_dir(&sessions_dir).map_err(|e| SessionError::Io(e.to_string()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            match fs::read_to_string(&path) {
                Ok(text) => match serde_json::from_str::<AgentSession>(&text) {
                    Ok(session) => {
                        store.sessions.insert(session.id, session);
                    }
                    Err(error) => {
                        tracing::warn!(path = %path.display(), %error, "skipping corrupt session file");
                    }
                },
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "skipping unreadable session file");
                }
            }
        }
        Ok(store)
    }

    /// Create an in-memory-only store (no data directory).
    pub fn new_memory() -> Self {
        Self {
            dir: None,
            sessions: DashMap::new(),
        }
    }

    fn session_path(&self, id: &Uuid) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|dir| dir.join("sessions").join(format!("{id}.json")))
    }

    /// Atomically write one session (tmp file + rename + fsync).
    fn persist(&self, session: &AgentSession) -> Result<(), SessionError> {
        let Some(path) = self.session_path(&session.id) else {
            return Ok(());
        };
        let bytes =
            serde_json::to_vec_pretty(session).map_err(|e| SessionError::Io(e.to_string()))?;
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&tmp, &bytes).map_err(|e| SessionError::Io(e.to_string()))?;
        if let Ok(file) = fs::File::open(&tmp) {
            let _ = file.sync_all();
        }
        fs::rename(&tmp, &path).map_err(|e| SessionError::Io(e.to_string()))?;
        if let Ok(dir) = fs::File::open(path.parent().unwrap()) {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

impl SessionStore for FileSessionStore {
    fn create(&self, session: AgentSession) -> Result<(), SessionError> {
        if self.sessions.contains_key(&session.id) {
            return Err(SessionError::AlreadyExists);
        }
        self.persist(&session)?;
        self.sessions.insert(session.id, session);
        Ok(())
    }

    fn get(&self, id: &Uuid) -> Option<AgentSession> {
        self.sessions.get(id).map(|entry| entry.value().clone())
    }

    fn save(&self, session: &AgentSession) -> Result<(), SessionError> {
        self.persist(session)?;
        self.sessions.insert(session.id, session.clone());
        Ok(())
    }

    fn delete(&self, id: &Uuid) -> bool {
        if let Some(path) = self.session_path(id) {
            let _ = fs::remove_file(path);
        }
        self.sessions.remove(id).is_some()
    }

    fn list_for_owner(&self, owner: Option<&str>) -> Vec<AgentSession> {
        let mut sessions: Vec<AgentSession> = self
            .sessions
            .iter()
            .map(|entry| entry.value().clone())
            .filter(|session| match (owner, &session.owner) {
                (None, _) => true,
                (Some(expected), Some(actual)) => expected == actual,
                (Some(_), None) => false,
            })
            .collect();
        sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        sessions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandbox_common::chat::ChatMessage;

    fn test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cortexenv-sessions-{name}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rich_session(owner: &str) -> AgentSession {
        let mut session = AgentSession::new(Some(owner.to_string()), "Sales analysis".into());
        session
            .messages
            .push(ChatMessage::user("Sum the sales column."));
        session.messages.push(ChatMessage::assistant(
            r#"{"action":"execute","language":"python","code":"print(42)"}"#,
        ));
        session.steps.push(SessionStep {
            language: Language::Python,
            exit_code: Some(0),
            timed_out: false,
            success: true,
            quarantined: false,
            injection_categories: Vec::new(),
            stdout_excerpt: "total: 42\n".to_string(),
        });
        session.executions_total = 1;
        session.model_calls_total = 2;
        session.last_answer = Some("total: 42.".into());
        session
    }

    #[test]
    fn memory_store_crud_and_owner_scoping() {
        let store = MemorySessionStore::new();
        let alice = rich_session("alice");
        let bob = AgentSession::new(Some("bob".to_string()), "Other".into());
        store.create(alice.clone()).unwrap();
        store.create(bob.clone()).unwrap();
        assert!(matches!(
            store.create(alice.clone()),
            Err(SessionError::AlreadyExists)
        ));
        assert_eq!(store.get(&alice.id).unwrap().title, "Sales analysis");
        assert_eq!(store.list_for_owner(None).len(), 2);
        assert_eq!(store.list_for_owner(Some("alice")).len(), 1);
        assert_eq!(store.list_for_owner(Some("nobody")).len(), 0);
        assert!(store.delete(&bob.id));
        assert!(!store.delete(&bob.id));
        assert_eq!(store.list_for_owner(None).len(), 1);
    }

    #[test]
    fn file_store_survives_reopen_with_history_intact() {
        let dir = test_dir("reopen");
        let id;
        {
            let store = FileSessionStore::open(&dir).unwrap();
            let session = rich_session("alice");
            id = session.id;
            store.create(session).unwrap();
        }
        let store = FileSessionStore::open(&dir).unwrap();
        let loaded = store.get(&id).expect("session must survive reopen");
        assert_eq!(loaded.owner.as_deref(), Some("alice"));
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.messages[0].content, "Sum the sales column.");
        assert_eq!(loaded.steps.len(), 1);
        assert_eq!(loaded.steps[0].stdout_excerpt, "total: 42\n");
        assert_eq!(loaded.executions_total, 1);
        assert_eq!(loaded.model_calls_total, 2);
        assert_eq!(loaded.last_answer.as_deref(), Some("total: 42."));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_store_skips_corrupt_files_instead_of_failing_open() {
        let dir = test_dir("corrupt");
        let store = FileSessionStore::open(&dir).unwrap();
        let session = AgentSession::new(Some("alice".to_string()), "Good".into());
        store.create(session).unwrap();
        fs::write(dir.join("sessions").join("deadbeef.json"), "{not json").unwrap();
        let store = FileSessionStore::open(&dir).unwrap();
        assert_eq!(store.list_for_owner(None).len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_json_round_trips() {
        let session = rich_session("alice");
        let json = serde_json::to_string(&session).unwrap();
        let back: AgentSession = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, session.id);
        assert_eq!(back.messages.len(), 2);
        assert_eq!(back.steps[0].language, Language::Python);
    }

    #[test]
    fn blank_title_becomes_untitled_and_long_titles_truncate() {
        let session = AgentSession::new(None, "   ".into());
        assert_eq!(session.title, "Untitled session");
        let long = "x".repeat(500);
        let session = AgentSession::new(None, long);
        assert_eq!(session.title.chars().count(), 200);
    }
}
