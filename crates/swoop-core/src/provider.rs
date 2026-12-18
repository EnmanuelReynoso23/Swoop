//! The model provider interface.

use std::pin::Pin;

use async_trait::async_trait;
use futures::Stream;

use crate::message::{Message, ToolCall};
use crate::tools::ToolSpec;
use crate::trace::{RequestStats, Usage};

pub struct ModelRequest<'a> {
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    pub max_tokens: u32,
    /// How many of the newest screenshots to include as images.
    pub keep_frames: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    /// Emitted as soon as one tool call's arguments are complete, even while the
    /// model is still generating the next one. This is what lets Swoop act early.
    ToolCall(ToolCall),
    Finished {
        stop_reason: Option<String>,
    },
    /// How the request went out. Providers send it first, before any model output.
    Request(RequestStats),
    /// Token usage so far for this request (cumulative; may arrive more than once,
    /// and may arrive after `Finished`).
    Usage(Usage),
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("network error: {0}")]
    Network(String),
    #[error("unexpected response: {0}")]
    Protocol(String),
    #[error("configuration error: {0}")]
    Config(String),
}

pub type EventStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>;

#[async_trait]
pub trait Provider: Send + Sync {
    /// e.g. `anthropic/claude-sonnet-5-5`.
    fn id(&self) -> String;

    async fn stream(&self, req: ModelRequest<'_>) -> Result<EventStream, ProviderError>;

    /// Open the connection to the model ahead of a task (DNS, TCP, TLS), so the
    /// first request does not pay for it. Best effort: never fails, sends no key.
    async fn warm_up(&self) {}
}
