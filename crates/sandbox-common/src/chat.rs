//! Chat messages exchanged with a language model (Phase 14).
//!
//! Moved here from `sandbox-agent::llm` so the durable agent-session
//! record (`sandbox-api::sessions`) and the agent can share one message
//! type without a package cycle (`sandbox-agent` depends on
//! `sandbox-api`, so the API crate cannot depend on the agent's types).
//! The agent re-exports these from `sandbox_agent::llm`, so existing
//! `crate::llm::ChatMessage` paths keep working.

use serde::{Deserialize, Serialize};

/// Role of a message in a chat conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    /// Instruction supplied by the application.
    System,
    /// Input supplied by the user or an execution tool.
    User,
    /// Text produced by the language model.
    Assistant,
}

/// A single text message exchanged with a chat model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Message speaker.
    pub role: ChatRole,
    /// Verbatim message text.
    pub content: String,
}

impl ChatMessage {
    /// Construct a system instruction.
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
        }
    }

    /// Construct a user or tool-result message.
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
        }
    }

    /// Construct an assistant message.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_messages_use_openai_compatible_role_names() {
        let message = ChatMessage::assistant("answer");
        let encoded = serde_json::to_value(&message).unwrap();
        assert_eq!(encoded["role"], "assistant");
        assert_eq!(encoded["content"], "answer");
        assert_eq!(
            serde_json::from_value::<ChatMessage>(encoded).unwrap(),
            message
        );
    }
}
