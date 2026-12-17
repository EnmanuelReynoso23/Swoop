//! Terminal rendering of what Swoop is doing.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use swoop_core::{
    Action, AgentStatus, Annotation, ConfirmMode, ConfirmRequest, TaskOutcome, TaskTrace, Ui,
};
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

/// What to show and keep about each task's timings.
#[derive(Default)]
pub struct TraceOptions {
    /// Print the per-turn table after each task.
    pub table: bool,
    /// Save each trace as JSON here.
    pub dir: Option<PathBuf>,
}

pub struct TerminalUi {
    finished: UnboundedSender<TaskOutcome>,
    mid_text: AtomicBool,
    outcome: Mutex<Option<TaskOutcome>>,
    traces: TraceOptions,
}

impl TerminalUi {
    pub fn new(finished: UnboundedSender<TaskOutcome>, traces: TraceOptions) -> Self {
        Self {
            finished,
            mid_text: AtomicBool::new(false),
            outcome: Mutex::new(None),
            traces,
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
        // Reported once the trace has been printed (see `trace`).
        *self.outcome.lock().unwrap() = Some(outcome.clone());
    }

    fn trace(&self, trace: &TaskTrace) {
        self.line(paint(DIM, &format!("⏱  {}", trace.summary_line())));
        if self.traces.table {
            for l in trace.table().lines() {
                eprintln!("{}", paint(DIM, &format!("   {l}")));
            }
        }
        if let Some(dir) = &self.traces.dir {
            match swoop_runtime::save_trace(dir, trace) {
                Ok(p) => eprintln!("{}", paint(DIM, &format!("   trace: {}", p.display()))),
                Err(e) => eprintln!("{}", paint(YELLOW, &format!("   cannot save trace: {e}"))),
            }
        }
        if let Some(outcome) = self.outcome.lock().unwrap().take() {
            let _ = self.finished.send(outcome);
        }
    }
}
