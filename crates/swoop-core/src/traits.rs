//! The seams between the agent and the outside world.

use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;

use crate::action::{Action, Annotation};
use crate::agent::TaskOutcome;
use crate::geometry::{Frame, Point};
use crate::trace::TaskTrace;

/// Source of screen frames.
#[async_trait]
pub trait Screen: Send + Sync {
    /// A frame captured now (or within a few milliseconds).
    async fn fresh(&self) -> Result<Frame, String>;

    /// Wait until the screen stops changing (or `timeout`), then return the frame.
    async fn settled(&self, timeout: Duration) -> Result<Frame, String>;

    /// Capture only runs while a task is active, to save CPU and protect privacy.
    fn set_active(&self, _active: bool) {}

    /// Remember the screen before an action, so the next [`Screen::settled`] can
    /// wait briefly for the action's first visible effect (a dialog that takes
    /// most of a second to open) instead of returning the unchanged screen.
    fn mark_before(&self) {}
}

/// A small vision model that finds a described target on a screenshot, so the
/// main model can say *what* to click and leave *where* to it.
#[async_trait]
pub trait Grounder: Send + Sync {
    /// e.g. `ollama/qwen3-vl:8b`.
    fn id(&self) -> String;
    /// Where `description` is in `frame`, in the frame's own pixels.
    async fn locate(&self, frame: &Frame, description: &str) -> Result<Point, String>;
}

/// Where an action's execution time went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecReport {
    /// Moving the pointer to the target (the visible glide).
    pub pointer: Duration,
    /// Pressing buttons and keys, typing, scrolling.
    pub input: Duration,
}

/// Performs input. Coordinates are already in OS input space.
#[async_trait]
pub trait Executor: Send + Sync {
    async fn execute(&self, action: &Action) -> Result<ExecReport, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Pause and let the person review the action first.
    Confirm(String),
    /// Never do this.
    Block(String),
}

/// Decides whether an action may run. See the `swoop-safety` crate.
pub trait Policy: Send + Sync {
    fn assess(&self, action: &Action) -> Verdict;
}

/// Allows everything. Only for tests.
pub struct AllowAll;

impl Policy for AllowAll {
    fn assess(&self, _action: &Action) -> Verdict {
        Verdict::Allow
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", content = "seconds", rename_all = "snake_case")]
pub enum ConfirmMode {
    /// Show the action and run it after a few seconds unless the person cancels.
    Countdown(u64),
    /// Wait for explicit approval.
    Ask,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfirmRequest {
    pub action: String,
    pub reason: String,
    pub mode: ConfirmMode,
    /// Where the action will happen on screen, if anywhere.
    pub at: Option<(i32, i32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Idle,
    Thinking,
    Acting,
    Observing,
    Paused,
    Confirming,
    Done,
    Cancelled,
    Error,
}

/// Everything the person sees. Implementations must be cheap and non-blocking
/// (e.g. forward events to a UI thread).
pub trait Ui: Send + Sync {
    fn status(&self, status: AgentStatus, detail: &str);
    fn assistant_text(&self, delta: &str);
    /// An input action about to run, in screen coordinates.
    fn action(&self, action: &Action);
    /// A drawing request, in screen coordinates.
    fn annotate(&self, annotation: &Annotation);
    fn say(&self, text: &str);
    fn confirm_requested(&self, request: &ConfirmRequest);
    fn confirm_resolved(&self, approved: bool);
    fn task_finished(&self, outcome: &TaskOutcome);
    /// Timings and token usage of the task that just finished. Called right after
    /// [`Ui::task_finished`].
    fn trace(&self, _trace: &TaskTrace) {}
}
