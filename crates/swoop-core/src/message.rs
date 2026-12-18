//! Provider-neutral conversation history.

use serde_json::Value;

use crate::geometry::Frame;

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
    /// Provider data that came with the call and must go back with it, as is
    /// (Gemini's `extra_content` with its thought signature, for one).
    pub extra: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub call_id: String,
    pub content: String,
    pub is_error: bool,
}

impl ToolResult {
    pub fn ok(call_id: &str, content: impl Into<String>) -> Self {
        Self {
            call_id: call_id.into(),
            content: content.into(),
            is_error: false,
        }
    }

    pub fn error(call_id: &str, content: impl Into<String>) -> Self {
        Self {
            call_id: call_id.into(),
            content: content.into(),
            is_error: true,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    /// Something the person said or typed, with the screen at that moment.
    User { text: String, frame: Option<Frame> },
    /// The model's reply: text and the tool calls it made.
    Assistant { text: String, calls: Vec<ToolCall> },
    /// Results for every call of the previous assistant message, then the new screen.
    /// `note` carries anything the person said while the actions were running.
    ToolResults {
        results: Vec<ToolResult>,
        frame: Option<Frame>,
        note: Option<String>,
    },
}

impl Message {
    pub fn frame(&self) -> Option<&Frame> {
        match self {
            Message::User { frame, .. } | Message::ToolResults { frame, .. } => frame.as_ref(),
            Message::Assistant { .. } => None,
        }
    }

    pub fn is_user_turn(&self) -> bool {
        matches!(self, Message::User { .. })
    }
}

/// Which messages keep their screenshot: only the newest `keep` frames are sent,
/// older ones are replaced by a short placeholder. This keeps requests small and fast.
pub fn frames_to_keep(messages: &[Message], keep: usize) -> Vec<bool> {
    let mut flags = vec![false; messages.len()];
    let mut remaining = keep;
    for (i, m) in messages.iter().enumerate().rev() {
        if remaining == 0 {
            break;
        }
        if m.frame().is_some() {
            flags[i] = true;
            remaining -= 1;
        }
    }
    flags
}

/// How many screenshots a request will include, and their total JPEG bytes.
pub fn kept_images(messages: &[Message], keep: usize) -> (u32, u64) {
    let flags = frames_to_keep(messages, keep);
    messages
        .iter()
        .zip(flags)
        .filter(|(_, k)| *k)
        .filter_map(|(m, _)| m.frame())
        .fold((0, 0), |(n, b), f| (n + 1, b + f.image.len() as u64))
}

/// Placeholder text used where an old screenshot was dropped.
pub const OMITTED_FRAME: &str = "[older screenshot omitted]";
