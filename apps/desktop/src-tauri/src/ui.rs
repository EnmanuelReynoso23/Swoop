//! Sends what the agent is doing to Swoop's windows as events.

use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;
use swoop_core::{Action, AgentStatus, Annotation, ConfirmRequest, TaskOutcome, TaskTrace, Ui};
use tauri::{AppHandle, Emitter, Manager};

use crate::state::{AppState, TraceSummary, RECENT_TRACES};
use crate::windows;

pub struct TauriUi {
    app: AppHandle,
}

impl TauriUi {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }

    fn emit(&self, event: &str, payload: impl serde::Serialize + Clone) {
        if let Err(e) = self.app.emit(event, payload) {
            tracing::debug!("could not send {event}: {e}");
        }
    }
}

impl Ui for TauriUi {
    fn status(&self, status: AgentStatus, detail: &str) {
        let state = self.app.state::<AppState>();
        {
            let mut live = state.live.lock().unwrap();
            live.status = status;
            live.detail = detail.to_string();
        }
        if !matches!(
            status,
            AgentStatus::Idle | AgentStatus::Done | AgentStatus::Cancelled | AgentStatus::Error
        ) {
            state.overlay_gen.fetch_add(1, Ordering::SeqCst);
            windows::show_overlay(&self.app);
        }
        self.emit(
            "swoop:status",
            json!({ "status": status, "detail": detail }),
        );
    }

    fn assistant_text(&self, delta: &str) {
        self.emit("swoop:text", delta.to_string());
    }

    fn action(&self, action: &Action) {
        if let Some(p) = action.pointer_target() {
            windows::dodge_compact_overlay(&self.app, p.x, p.y);
        }
        self.emit(
            "swoop:action",
            json!({
                "description": action.describe(),
                "target": action.pointer_target(),
                "action": action,
            }),
        );
    }

    fn annotate(&self, annotation: &Annotation) {
        windows::show_overlay(&self.app);
        self.emit("swoop:annotate", annotation.clone());
    }

    fn say(&self, text: &str) {
        windows::show_overlay(&self.app);
        self.emit("swoop:say", text.to_string());
    }

    fn confirm_requested(&self, request: &ConfirmRequest) {
        windows::show_overlay(&self.app);
        self.emit("swoop:confirm", request.clone());
    }

    fn confirm_resolved(&self, approved: bool) {
        self.emit("swoop:confirm-resolved", approved);
    }

    fn task_finished(&self, outcome: &TaskOutcome) {
        tracing::info!("task finished: {outcome:?}");
        self.emit("swoop:finished", outcome.clone());
        // Leave the result up for a moment (longer when there is something to read),
        // then clear the screen unless another task has started meanwhile.
        let linger = match outcome {
            TaskOutcome::Completed(_) | TaskOutcome::Cancelled => Duration::from_millis(2600),
            _ => Duration::from_secs(20),
        };
        let app = self.app.clone();
        let generation = app.state::<AppState>().overlay_gen.load(Ordering::SeqCst);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(linger).await;
            let state = app.state::<AppState>();
            if state.overlay_gen.load(Ordering::SeqCst) == generation && !state.is_busy() {
                windows::hide_overlay(&app);
            }
        });
    }

    fn trace(&self, trace: &TaskTrace) {
        tracing::info!("timings: {}", trace.summary_line());
        let state = self.app.state::<AppState>();
        {
            let mut recent = state.traces.lock().unwrap();
            recent.push_back(trace.clone());
            while recent.len() > RECENT_TRACES {
                recent.pop_front();
            }
        }
        self.emit("swoop:trace", TraceSummary::from(trace));
        let dir = state.settings.lock().unwrap().trace_dir();
        if let Some(dir) = dir {
            let trace = trace.clone();
            std::thread::spawn(move || {
                if let Err(e) = swoop_runtime::save_trace(&dir, &trace) {
                    tracing::warn!("cannot save trace: {e}");
                }
            });
        }
    }
}
