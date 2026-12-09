//! Stateful agent sessions: resume a ReAct run from a persisted
//! session (Phase 14).
//!
//! A session is a durable conversation — message history plus tool
//! steps — stored by `sandbox_common::sessions` (file-backed under the
//! data directory, in-memory otherwise). [`run_in_session`] loads the
//! session, resumes the ReAct loop from its history via
//! [`ReActAgent::run_resuming`], and persists the updated session,
//! including partial progress when the run fails: a budget error keeps
//! the conversation and the steps, only the outcome is the error, and
//! the session can be resumed again with a fresh per-run budget.
//!
//! Guardrails are enforced by the ReAct loop on every run, resumed or
//! not — budgets, the tool allowlist, network deny, and the injection
//! boundary do not depend on session state, so a stored conversation
//! cannot smuggle a tool or a secret past them. The task text is
//! secret-redacted before it enters model context on every run, as in
//! a fresh run.

use crate::{
    llm::ChatModel,
    react::{AgentOutcome, AgentStep, ReActAgent, ReActError},
    ExecuteCode,
};
use async_trait::async_trait;
use sandbox_common::sessions::{AgentSession, SessionStatus, SessionStep, SessionStore};
use uuid::Uuid;

/// Errors from running a task inside a session.
#[derive(Debug, thiserror::Error)]
pub enum SessionRunError {
    /// The session id does not exist in the store.
    #[error("session not found")]
    NotFound,
    /// The session could not be persisted.
    #[error("session store error: {0}")]
    Store(String),
    /// The ReAct run itself failed (budget, invalid action, model/tool
    /// error). The session was still persisted with partial progress.
    #[error(transparent)]
    React(#[from] ReActError),
}

/// Convert a persisted step back to the agent's step type.
pub fn session_step_to_agent(step: &SessionStep) -> AgentStep {
    AgentStep {
        language: step.language,
        exit_code: step.exit_code,
        timed_out: step.timed_out,
        success: step.success,
        quarantined: step.quarantined,
        injection_categories: step.injection_categories.clone(),
        stdout_excerpt: step.stdout_excerpt.clone(),
    }
}

/// Convert an agent step to its persisted form.
pub fn agent_step_to_session(step: &AgentStep) -> SessionStep {
    SessionStep {
        language: step.language,
        exit_code: step.exit_code,
        timed_out: step.timed_out,
        success: step.success,
        quarantined: step.quarantined,
        injection_categories: step.injection_categories.clone(),
        stdout_excerpt: step.stdout_excerpt.clone(),
    }
}

/// Run one task inside a persisted session, resuming its conversation
/// history and tool steps, then persist the updated session.
///
/// On success the session records the final answer, the run metadata,
/// and the cumulative budget totals. On failure the session still
/// records the new messages, steps, and totals, and its status becomes
/// `Failed` — resuming it later starts a fresh per-run budget, so a
/// budget error is recoverable by continuing the conversation.
pub async fn run_in_session<M, T>(
    agent: &ReActAgent<M, T>,
    store: &dyn SessionStore,
    session_id: Uuid,
    task: &str,
) -> Result<AgentOutcome, SessionRunError>
where
    M: ChatModel,
    T: ExecuteCode,
{
    let mut session = store.get(&session_id).ok_or(SessionRunError::NotFound)?;
    let prior_step_count = session.steps.len();
    let prior_steps: Vec<AgentStep> = session.steps.iter().map(session_step_to_agent).collect();
    let (result, messages, steps, totals) = agent
        .run_resuming(task, session.messages.clone(), prior_steps)
        .await;
    session.messages = messages;
    session.steps = steps.iter().map(agent_step_to_session).collect();
    session.executions_total += steps.len().saturating_sub(prior_step_count);
    session.model_calls_total += totals.model_calls;
    session.tokens_estimated_total += totals.tokens_estimated;
    session.repairs_total += totals.repairs;
    match &result {
        Ok(outcome) => {
            session.status = SessionStatus::Completed;
            session.last_answer = Some(outcome.answer.clone());
            session.last_metadata = serde_json::to_value(&outcome.metadata).ok();
        }
        Err(_) => {
            session.status = SessionStatus::Failed;
        }
    }
    session.updated_at = chrono::Utc::now();
    store
        .save(&session)
        .map_err(|error| SessionRunError::Store(error.to_string()))?;
    result.map_err(SessionRunError::React)
}

/// Load a session for display (no run). Convenience wrapper so callers
/// do not need the store trait in scope for the common case.
pub fn load_session(store: &dyn SessionStore, session_id: Uuid) -> Option<AgentSession> {
    store.get(&session_id)
}

/// Object-safe runner for one task inside a persisted session (Phase 15).
///
/// This is what the HTTP API holds: the server can depend on the agent
/// crate (the package cycle is broken because the session store types
/// live in `sandbox-common`), but a generic `ReActAgent<M, T>` cannot
/// sit in `AppState` directly. Any `ReActAgent` is a `SessionRunner`;
/// tests inject fakes through the same trait.
#[async_trait]
pub trait SessionRunner: Send + Sync {
    /// Run one task inside the session, resuming its history and
    /// persisting the updated session (see [`run_in_session`]).
    async fn run(
        &self,
        store: &dyn SessionStore,
        session_id: Uuid,
        task: &str,
    ) -> Result<AgentOutcome, SessionRunError>;
}

#[async_trait]
impl<M, T> SessionRunner for ReActAgent<M, T>
where
    M: ChatModel,
    T: ExecuteCode,
{
    async fn run(
        &self,
        store: &dyn SessionStore,
        session_id: Uuid,
        task: &str,
    ) -> Result<AgentOutcome, SessionRunError> {
        run_in_session(self, store, session_id, task).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        llm::{ChatMessage, ChatRole, LlmError},
        react::ReActConfig,
    };
    use async_trait::async_trait;
    use chrono::Utc;
    use sandbox_common::sessions::{FileSessionStore, MemorySessionStore};
    use sandbox_common::{ExecutionRequest, ExecutionResult, Language, SandboxError};
    use std::{
        collections::VecDeque,
        fs,
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    struct MockModel {
        replies: Mutex<VecDeque<ChatMessage>>,
        conversations: Mutex<Vec<Vec<ChatMessage>>>,
    }

    impl MockModel {
        fn new(replies: impl IntoIterator<Item = ChatMessage>) -> Self {
            Self {
                replies: Mutex::new(replies.into_iter().collect()),
                conversations: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl ChatModel for MockModel {
        async fn complete(&self, messages: &[ChatMessage]) -> Result<ChatMessage, LlmError> {
            self.conversations.lock().unwrap().push(messages.to_vec());
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(LlmError::InvalidResponse)
        }
    }

    struct MockTool {
        results: Mutex<VecDeque<ExecutionResult>>,
    }

    impl MockTool {
        fn new(results: impl IntoIterator<Item = ExecutionResult>) -> Self {
            Self {
                results: Mutex::new(results.into_iter().collect()),
            }
        }
    }

    #[async_trait]
    impl ExecuteCode for MockTool {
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

    fn execution_result(stdout: &str) -> ExecutionResult {
        ExecutionResult {
            id: Uuid::new_v4(),
            exit_code: Some(0),
            stdout: stdout.into(),
            stderr: String::new(),
            timed_out: false,
            duration_ms: 7,
            completed_at: Utc::now(),
            artifacts: Vec::new(),
        }
    }

    fn action(content: &str) -> ChatMessage {
        ChatMessage::assistant(content)
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cortexenv-agent-sessions-{name}-{}",
            Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn resume_sees_prior_conversation_and_steps() {
        let store = MemorySessionStore::new();
        let session = AgentSession::new(Some("alice".to_string()), "Sales".into());
        let id = session.id;
        store.create(session).unwrap();

        // Run 1: execute once, then a final answer.
        let model = Arc::new(MockModel::new([
            action(r#"{"action":"execute","language":"python","code":"print('total: 42')"}"#),
            action(r#"{"action":"final","answer":"total: 42."}"#),
        ]));
        let tool = MockTool::new([execution_result("total: 42\n")]);
        let agent = ReActAgent::new(Arc::clone(&model), tool, ReActConfig::new(2).unwrap());
        let outcome = run_in_session(&agent, &store, id, "Sum the sales column.")
            .await
            .unwrap();
        assert_eq!(outcome.answer, "total: 42.");
        assert_eq!(outcome.iterations, 1);

        let saved = store.get(&id).unwrap();
        assert_eq!(saved.status, SessionStatus::Completed);
        assert_eq!(saved.last_answer.as_deref(), Some("total: 42."));
        assert_eq!(saved.steps.len(), 1);
        assert_eq!(saved.executions_total, 1);
        assert_eq!(saved.model_calls_total, 2);
        assert!(saved.last_metadata.is_some());

        // Run 2: a new task in the same session. The model must see the
        // first run's conversation (task + final answer) before the new task.
        let model2 = Arc::new(MockModel::new([action(
            r#"{"action":"final","answer":"The earlier total was 42."}"#,
        )]));
        let tool2 = MockTool::new([]);
        let agent2 = ReActAgent::new(Arc::clone(&model2), tool2, ReActConfig::new(2).unwrap());
        let outcome2 = run_in_session(&agent2, &store, id, "What was the earlier total?")
            .await
            .unwrap();
        assert_eq!(outcome2.answer, "The earlier total was 42.");
        let first_call = &model2.conversations.lock().unwrap()[0];
        let joined: Vec<&str> = first_call.iter().map(|m| m.content.as_str()).collect();
        assert!(
            joined.iter().any(|c| c.contains("Sum the sales column.")),
            "resumed run must see the first task: {joined:?}"
        );
        assert!(
            joined.iter().any(|c| c.contains("total: 42.")),
            "resumed run must see the first final answer: {joined:?}"
        );
        assert!(
            joined
                .iter()
                .any(|c| c.contains("What was the earlier total?")),
            "resumed run must see the new task: {joined:?}"
        );
        // The system prompt is rebuilt, not stored: exactly one system message.
        assert_eq!(
            first_call
                .iter()
                .filter(|m| m.role == ChatRole::System)
                .count(),
            1
        );
        let saved = store.get(&id).unwrap();
        assert_eq!(saved.steps.len(), 1, "no new execution in run 2");
        assert_eq!(saved.executions_total, 1);
        assert_eq!(saved.model_calls_total, 3, "2 calls in run 1 + 1 in run 2");
    }

    #[tokio::test]
    async fn failed_run_preserves_partial_progress_and_resumes() {
        let store = MemorySessionStore::new();
        let session = AgentSession::new(Some("alice".to_string()), "Fix me".into());
        let id = session.id;
        store.create(session).unwrap();

        // Run 1: max 1 iteration, but the model asks for a second
        // execution — the run fails with IterationLimitExceeded after
        // one successful step.
        let model = MockModel::new([
            action(r#"{"action":"execute","language":"python","code":"print(1)"}"#),
            action(r#"{"action":"execute","language":"python","code":"print(2)"}"#),
        ]);
        let tool = MockTool::new([execution_result("1\n")]);
        let agent = ReActAgent::new(model, tool, ReActConfig::new(1).unwrap());
        let error = run_in_session(&agent, &store, id, "Print twice.")
            .await
            .expect_err("second execution must exceed the iteration cap");
        assert!(matches!(
            error,
            SessionRunError::React(ReActError::IterationLimitExceeded { .. })
        ));

        // The failed run is still persisted: step + status + task.
        let saved = store.get(&id).unwrap();
        assert_eq!(saved.status, SessionStatus::Failed);
        assert_eq!(saved.steps.len(), 1);
        assert_eq!(saved.executions_total, 1);
        assert!(saved
            .messages
            .iter()
            .any(|m| m.content.contains("Print twice.")));

        // Run 2 resumes with a fresh budget and completes.
        let model2 = MockModel::new([action(r#"{"action":"final","answer":"Recovered: 1."}"#)]);
        let tool2 = MockTool::new([]);
        let agent2 = ReActAgent::new(model2, tool2, ReActConfig::new(1).unwrap());
        let outcome = run_in_session(&agent2, &store, id, "Summarize what happened.")
            .await
            .unwrap();
        assert_eq!(outcome.answer, "Recovered: 1.");
        let saved = store.get(&id).unwrap();
        assert_eq!(saved.status, SessionStatus::Completed);
    }

    #[tokio::test]
    async fn session_survives_store_reopen_across_runs() {
        let dir = test_dir("reopen");
        let id;
        {
            let store = FileSessionStore::open(&dir).unwrap();
            let session = AgentSession::new(Some("alice".to_string()), "Durable".into());
            id = session.id;
            store.create(session).unwrap();
            let model = MockModel::new([
                action(r#"{"action":"execute","language":"python","code":"print('x')"}"#),
                action(r#"{"action":"final","answer":"x done."}"#),
            ]);
            let tool = MockTool::new([execution_result("x\n")]);
            let agent = ReActAgent::new(model, tool, ReActConfig::new(2).unwrap());
            run_in_session(&agent, &store, id, "Do x.").await.unwrap();
        }
        // Reopen the store in a "new process" and resume.
        let store = FileSessionStore::open(&dir).unwrap();
        let loaded = store.get(&id).expect("session must survive reopen");
        assert_eq!(
            loaded.messages.len(),
            4,
            "task + action + feedback + final, system prompt excluded"
        );
        assert_eq!(loaded.steps.len(), 1);
        let model = MockModel::new([action(r#"{"action":"final","answer":"Still x."}"#)]);
        let tool = MockTool::new([]);
        let agent = ReActAgent::new(model, tool, ReActConfig::new(2).unwrap());
        let outcome = run_in_session(&agent, &store, id, "Confirm x.")
            .await
            .unwrap();
        assert_eq!(outcome.answer, "Still x.");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn run_in_unknown_session_is_not_found() {
        let store = MemorySessionStore::new();
        let model = MockModel::new([]);
        let tool = MockTool::new([]);
        let agent = ReActAgent::new(model, tool, ReActConfig::default());
        let error = run_in_session(&agent, &store, Uuid::new_v4(), "Hello?")
            .await
            .expect_err("unknown session must fail");
        assert!(matches!(error, SessionRunError::NotFound));
    }

    #[test]
    fn step_conversion_round_trips() {
        let agent_step = AgentStep {
            language: Language::Python,
            exit_code: Some(1),
            timed_out: false,
            success: false,
            quarantined: true,
            injection_categories: vec!["instruction".to_string()],
            stdout_excerpt: "boom\n".to_string(),
        };
        let stored = agent_step_to_session(&agent_step);
        let back = session_step_to_agent(&stored);
        assert_eq!(back.language, Language::Python);
        assert_eq!(back.exit_code, Some(1));
        assert!(!back.success);
        assert!(back.quarantined);
        assert_eq!(back.injection_categories, vec!["instruction".to_string()]);
        assert_eq!(back.stdout_excerpt, "boom\n");
    }
}
