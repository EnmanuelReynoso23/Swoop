//! Terminal rendering of what Swoop is doing.

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use swoop_core::{Action, AgentStatus, Annotation, ConfirmMode, ConfirmRequest, TaskOutcome, Ui};
use tokio::sync::mpsc::UnboundedSender;

pub const BOLD: &str = "1";
pub const DIM: &str = "2";
pub const RED: &str = "31";
pub const GREEN: &str = "32";
pub const YELLOW: &str = "33";
pub const BLUE: &str = "34";
pub const CYAN: &str = "36";

pub fn paint(code: &str, text: &str) -> String {
    if std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

pub struct TerminalUi {
    finished: UnboundedSender<TaskOutcome>,
    mid_text: AtomicBool,
}

impl TerminalUi {
    pub fn new(finished: UnboundedSender<TaskOutcome>) -> Self {
        Self {
            finished,
            mid_text: AtomicBool::new(false),
        }
    }

    pub fn prompt(&self) {
        eprint!("{} ", paint(CYAN, "›"));
        let _ = std::io::stderr().flush();
    }

    /// End a streamed text line before printing something else.
    fn break_text(&self) {
        if self.mid_text.swap(false, Ordering::SeqCst) {
            eprintln!();
        }
    }

    fn line(&self, s: String) {
        self.break_text();
        eprintln!("{s}");
    }
}

impl Ui for TerminalUi {
    fn status(&self, status: AgentStatus, detail: &str) {
        match status {
            AgentStatus::Paused => self.line(paint(YELLOW, &format!("⏸  {detail}"))),
            AgentStatus::Cancelled if !detail.is_empty() => {
                self.line(paint(YELLOW, &format!("■  {detail}")))
            }
            AgentStatus::Error if !detail.is_empty() => {
                self.line(paint(RED, &format!("✗  {detail}")))
            }
            _ => {}
        }
    }

    fn assistant_text(&self, delta: &str) {
        if !self.mid_text.swap(true, Ordering::SeqCst) {
            eprint!("{} ", paint(DIM, "…"));
        }
        eprint!("{}", paint(DIM, delta));
        let _ = std::io::stderr().flush();
    }

    fn action(&self, action: &Action) {
        self.line(format!("{} {}", paint(BLUE, "▸"), action.describe()));
    }

    fn annotate(&self, a: &Annotation) {
        let label = a
            .text
            .as_deref()
            .map(|t| format!(" “{t}”"))
            .unwrap_or_default();
        self.line(format!(
            "{} {:?} at ({:.0}, {:.0}){label}",
            paint(CYAN, "✎"),
            a.shape,
            a.at.x,
            a.at.y
        ));
    }

    fn say(&self, text: &str) {
        self.line(format!("{} {}", paint(CYAN, "💬"), paint(BOLD, text)));
    }

    fn confirm_requested(&self, r: &ConfirmRequest) {
        let how = match r.mode {
            ConfirmMode::Countdown(s) => format!("runs in {s}s · Esc or `n` + Enter to cancel"),
            ConfirmMode::Ask => "approve? [Y/n]".to_string(),
        };
        self.line(paint(
            YELLOW,
            &format!("⚠  {} — {} · {how}", r.action, r.reason),
        ));
    }

    fn confirm_resolved(&self, approved: bool) {
        if !approved {
            self.line(paint(YELLOW, "   cancelled"));
        }
    }

    fn task_finished(&self, outcome: &TaskOutcome) {
        match outcome {
            TaskOutcome::Completed(s) => self.line(format!("{} {}", paint(GREEN, "✓"), s)),
            TaskOutcome::Answered(_) => self.break_text(),
            TaskOutcome::Cancelled => self.line(paint(YELLOW, "■ stopped")),
            TaskOutcome::StepLimit => self.line(paint(YELLOW, "■ step limit reached")),
            TaskOutcome::Failed(e) => self.line(paint(RED, &format!("✗ {e}"))),
        }
        let _ = self.finished.send(outcome.clone());
    }
}
