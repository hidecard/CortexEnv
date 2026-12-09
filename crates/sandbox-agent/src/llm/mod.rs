//! Provider-neutral language-model interfaces and provider adapters.

mod openai_compatible;

pub use openai_compatible::OpenAiCompatibleClient;

use async_trait::async_trait;
use thiserror::Error;

/// Chat message types, shared with the durable agent-session record
/// (`sandbox-api::sessions`) via `sandbox-common`.
pub use sandbox_common::chat::{ChatMessage, ChatRole};

/// Errors returned by a language-model provider.
///
/// Error values deliberately omit request URLs, response bodies, and credentials.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LlmError {
    /// Client-side provider configuration is invalid.
    #[error("LLM provider configuration is invalid")]
    InvalidConfiguration,
    /// The request could not be completed.
    #[error("LLM provider request failed")]
    RequestFailed,
    /// The provider rejected the request with an HTTP status.
    #[error("LLM provider returned HTTP status {0}")]
    HttpStatus(u16),
    /// The provider response did not contain usable assistant text.
    #[error("LLM provider returned an invalid response")]
    InvalidResponse,
}

/// Provider-neutral interface for a chat completion model.
#[async_trait]
pub trait ChatModel: Send + Sync {
    /// Return one assistant response for the supplied conversation.
    async fn complete(&self, messages: &[ChatMessage]) -> Result<ChatMessage, LlmError>;
}

#[async_trait]
impl<T> ChatModel for std::sync::Arc<T>
where
    T: ChatModel + ?Sized,
{
    async fn complete(&self, messages: &[ChatMessage]) -> Result<ChatMessage, LlmError> {
        (**self).complete(messages).await
    }
}
