//! # swoop-core
//!
//! The platform-independent heart of Swoop:
//!
//! * [`action`]: the portable action schema the model drives the computer with.
//! * [`geometry`]: frames and the mapping from model coordinates to screen coordinates.
//! * [`control`]: shared, thread-safe signals (stop, pause on user takeover, confirmations).
//! * [`traits`]: the seams (`Provider`, `Screen`, `Executor`, `Policy`, `Ui`) that the
//!   other crates implement.
//! * [`trace`]: timing traces, so every millisecond of a task is accounted for.
//! * [`agent`]: the streaming agent loop. Actions execute the moment each tool call is
//!   complete, while the model is still generating the rest of its answer.
//!
//! Nothing in this crate touches the real screen, mouse or network, so it is fully
//! unit-testable with the fakes in [`testing`].

pub mod a11y;
pub mod action;
pub mod agent;
pub mod control;
pub mod geometry;
pub mod message;
pub mod prompt;
pub mod provider;
pub mod testing;
pub mod tools;
pub mod trace;
pub mod traits;

pub use a11y::{Accessibility, ElementList, UiElement};
pub use action::{Action, Annotation, Key, MouseButton, Platform, Shape};
pub use agent::{Agent, AgentConfig, Harness, TaskOutcome};
pub use control::Control;
pub use geometry::{CoordMode, Frame, FrameTiming, Point, Rect};
pub use message::{Message, ToolCall, ToolResult};
pub use provider::{EventStream, ModelRequest, Provider, ProviderError, StreamEvent};
pub use tools::ToolSpec;
pub use trace::{Pricing, RequestStats, Stage, TaskTrace, Usage};
pub use traits::{
    AgentStatus, ConfirmMode, ConfirmRequest, ExecReport, Executor, Grounder, Policy, Screen, Ui,
    Verdict,
};
