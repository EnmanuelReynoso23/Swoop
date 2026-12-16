//! The streaming agent loop.
//!
//! One step:
//! 1. Send the history (with only the newest few screenshots) to the model.
//! 2. As the reply streams in, run each tool call **the moment its arguments are
//!    complete**, while the model is still generating. Safety checks, confirmations,
//!    takeover pauses and the stop signal all apply per action.
//! 3. Wait for the screen to *settle* (not a fixed sleep), then attach the new frame
//!    and anything the person said meanwhile, and loop.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde::Serialize;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::{Action, Platform};
use crate::control::Control;
use crate::geometry::{CoordMode, Frame};
use crate::message::{Message, ToolCall, ToolResult};
use crate::prompt::{system_prompt, PromptContext};
use crate::provider::{ModelRequest, Provider, StreamEvent};
use crate::tools::{tool_specs, ToolSpec};
use crate::traits::{
    AgentStatus, ConfirmMode, ConfirmRequest, Executor, Policy, Screen, Ui, Verdict,
};

#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub max_steps: u32,
    pub keep_frames: usize,
    pub settle_timeout: Duration,
    pub coord_mode: CoordMode,
    pub max_tokens: u32,
    pub confirm_mode: ConfirmMode,
    pub language: Option<String>,
    pub platform: Platform,
    /// Conversation messages kept across tasks (trimmed at task boundaries).
    pub max_history: usize,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_steps: 80,
            keep_frames: 2,
            settle_timeout: Duration::from_millis(1500),
            coord_mode: CoordMode::Pixels,
            max_tokens: 2048,
            confirm_mode: ConfirmMode::Countdown(3),
            language: None,
            platform: Platform::current(),
            max_history: 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum TaskOutcome {
    /// The model called `done`.
    Completed(String),
    /// The model answered in text without acting.
    Answered(String),
    Cancelled,
    StepLimit,
    Failed(String),
}

enum CallOutcome {
    Continue(ToolResult),
    Done(String, ToolResult),
    Cancelled(ToolResult),
}

pub struct Agent {
    cfg: AgentConfig,
    provider: Arc<dyn Provider>,
    screen: Arc<dyn Screen>,
    executor: Arc<dyn Executor>,
    policy: Arc<dyn Policy>,
    ui: Arc<dyn Ui>,
    control: Arc<Control>,
    tools: Vec<ToolSpec>,
    history: Vec<Message>,
}

impl Agent {
    pub fn new(
        cfg: AgentConfig,
        provider: Arc<dyn Provider>,
        screen: Arc<dyn Screen>,
        executor: Arc<dyn Executor>,
        policy: Arc<dyn Policy>,
        ui: Arc<dyn Ui>,
        control: Arc<Control>,
    ) -> Self {
        Self {
            cfg,
            provider,
            screen,
            executor,
            policy,
            ui,
            control,
            tools: tool_specs(),
            history: Vec::new(),
        }
    }

    pub fn history(&self) -> &[Message] {
        &self.history
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    pub fn set_provider(&mut self, provider: Arc<dyn Provider>, coord_mode: CoordMode) {
        self.provider = provider;
        self.cfg.coord_mode = coord_mode;
    }

    pub fn set_policy(&mut self, policy: Arc<dyn Policy>) {
        self.policy = policy;
    }

    pub fn config_mut(&mut self) -> &mut AgentConfig {
        &mut self.cfg
    }

    /// Run one instruction to completion. Messages arriving on `inbox` while it runs
    /// are treated as live corrections ("no, the other one").
    pub async fn run_task(
        &mut self,
        instruction: String,
        inbox: &mut UnboundedReceiver<String>,
    ) -> TaskOutcome {
        self.control.begin_task();
        self.screen.set_active(true);
        let outcome = self.run_inner(instruction, inbox).await;
        self.screen.set_active(false);
        self.control.end_task();
        let status = match &outcome {
            TaskOutcome::Completed(_) | TaskOutcome::Answered(_) => AgentStatus::Done,
            TaskOutcome::Cancelled => AgentStatus::Cancelled,
            TaskOutcome::StepLimit | TaskOutcome::Failed(_) => AgentStatus::Error,
        };
        self.ui.status(status, "");
        self.ui.task_finished(&outcome);
        outcome
    }

    async fn run_inner(
        &mut self,
        instruction: String,
        inbox: &mut UnboundedReceiver<String>,
    ) -> TaskOutcome {
        self.trim_history();
        self.ui.status(AgentStatus::Thinking, "");
        let mut frame = match self.screen.fresh().await {
            Ok(f) => f,
            Err(e) => return TaskOutcome::Failed(format!("screen capture failed: {e}")),
        };
        self.history.push(Message::User {
            text: instruction,
            frame: Some(frame.clone()),
        });
        let mut inbox_open = true;

        for _step in 0..self.cfg.max_steps {
            if !self.wait_if_paused().await {
                return TaskOutcome::Cancelled;
            }
            self.ui.status(AgentStatus::Thinking, "");

            let system = self.system_prompt(&frame);
            let request = ModelRequest {
                system: &system,
                messages: &self.history,
                tools: &self.tools,
                max_tokens: self.cfg.max_tokens,
                keep_frames: self.cfg.keep_frames,
            };
            let stream = tokio::select! {
                r = self.provider.stream(request) => r,
                _ = self.control.cancelled() => return TaskOutcome::Cancelled,
            };
            let mut stream = match stream {
                Ok(s) => s,
                Err(e) => return TaskOutcome::Failed(e.to_string()),
            };

            let mut text = String::new();
            let mut calls: Vec<ToolCall> = Vec::new();
            let mut results: Vec<ToolResult> = Vec::new();
            let mut notes: Vec<String> = Vec::new();
            let mut done: Option<String> = None;
            let mut cancelled = false;

            loop {
                let event = tokio::select! {
                    biased;
                    _ = self.control.cancelled() => { cancelled = true; break; }
                    msg = inbox.recv(), if inbox_open => {
                        match msg {
                            // The person changed course: stop this reply and re-plan.
                            Some(m) => { notes.push(m); break; }
                            None => { inbox_open = false; continue; }
                        }
                    }
                    ev = stream.next() => ev,
                };
                match event {
                    None | Some(Ok(StreamEvent::Finished { .. })) => break,
                    Some(Err(e)) => {
                        if calls.is_empty() && text.is_empty() {
                            return TaskOutcome::Failed(e.to_string());
                        }
                        tracing::warn!("stream ended with error: {e}");
                        break;
                    }
                    Some(Ok(StreamEvent::TextDelta(t))) => {
                        self.ui.assistant_text(&t);
                        text.push_str(&t);
                    }
                    Some(Ok(StreamEvent::ToolCall(call))) => {
                        calls.push(call.clone());
                        if done.is_some() {
                            results.push(ToolResult::error(
                                &call.id,
                                "skipped: the task was already marked done",
                            ));
                            continue;
                        }
                        match self.handle_call(&call, &frame).await {
                            CallOutcome::Continue(r) => results.push(r),
                            CallOutcome::Done(summary, r) => {
                                results.push(r);
                                done = Some(summary);
                            }
                            CallOutcome::Cancelled(r) => {
                                results.push(r);
                                cancelled = true;
                                break;
                            }
                        }
                    }
                }
            }
            drop(stream);

            // Every call needs a result, or the next request is invalid.
            for c in &calls {
                if !results.iter().any(|r| r.call_id == c.id) {
                    results.push(ToolResult::error(&c.id, "not executed: interrupted"));
                }
            }
            let had_calls = !calls.is_empty();
            self.history.push(Message::Assistant {
                text: text.clone(),
                calls,
            });

            if cancelled || self.control.is_cancelled() {
                if had_calls {
                    self.history.push(Message::ToolResults {
                        results,
                        frame: None,
                        note: Some("The person stopped this task.".into()),
                    });
                }
                return TaskOutcome::Cancelled;
            }
            if let Some(summary) = done {
                self.history.push(Message::ToolResults {
                    results,
                    frame: None,
                    note: None,
                });
                return TaskOutcome::Completed(if summary.is_empty() { text } else { summary });
            }

            while let Ok(m) = inbox.try_recv() {
                notes.push(m);
            }

            if !had_calls {
                if notes.is_empty() {
                    return TaskOutcome::Answered(text);
                }
                frame = match self.screen.fresh().await {
                    Ok(f) => f,
                    Err(e) => return TaskOutcome::Failed(format!("screen capture failed: {e}")),
                };
                self.history.push(Message::User {
                    text: notes.join("\n"),
                    frame: Some(frame.clone()),
                });
                continue;
            }

            self.ui.status(AgentStatus::Observing, "");
            frame = match self.screen.settled(self.cfg.settle_timeout).await {
                Ok(f) => f,
                Err(e) => return TaskOutcome::Failed(format!("screen capture failed: {e}")),
            };
            let note =
                (!notes.is_empty()).then(|| format!("The person said: {}", notes.join("\n")));
            self.history.push(Message::ToolResults {
                results,
                frame: Some(frame.clone()),
                note,
            });
        }
        TaskOutcome::StepLimit
    }

    async fn handle_call(&self, call: &ToolCall, frame: &Frame) -> CallOutcome {
        let action = match Action::from_tool_call(&call.name, &call.args, self.cfg.platform) {
            Ok(a) => a,
            Err(e) => {
                return CallOutcome::Continue(ToolResult::error(
                    &call.id,
                    format!("invalid call: {e}"),
                ))
            }
        };
        let mode = self.cfg.coord_mode;
        let action = action.map_points(|p| frame.to_screen(p, mode));

        match &action {
            Action::Done { summary } => {
                return CallOutcome::Done(summary.clone(), ToolResult::ok(&call.id, "done"))
            }
            Action::Say { text } => {
                self.ui.say(text);
                return CallOutcome::Continue(ToolResult::ok(&call.id, "shown to the person"));
            }
            Action::Annotate(a) => {
                self.ui.annotate(a);
                return CallOutcome::Continue(ToolResult::ok(&call.id, "drawn"));
            }
            Action::Wait { seconds } => {
                self.ui.status(AgentStatus::Acting, &action.describe());
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs_f64(*seconds)) => {}
                    _ = self.control.cancelled() => return CallOutcome::Cancelled(ToolResult::error(&call.id, "cancelled")),
                }
                return CallOutcome::Continue(ToolResult::ok(
                    &call.id,
                    format!("waited {seconds:.1}s"),
                ));
            }
            _ => {}
        }

        match self.policy.assess(&action) {
            Verdict::Allow => {}
            Verdict::Block(reason) => {
                return CallOutcome::Continue(ToolResult::error(
                    &call.id,
                    format!("Blocked by Swoop's safety policy: {reason}. Do not work around this; tell the person."),
                ));
            }
            Verdict::Confirm(reason) => match self.confirm(&action, reason).await {
                Some(true) => {}
                Some(false) => {
                    return CallOutcome::Continue(ToolResult::error(
                        &call.id,
                        "The person declined this action. Do not retry it; ask them what to do instead.",
                    ));
                }
                None => return CallOutcome::Cancelled(ToolResult::error(&call.id, "cancelled")),
            },
        }

        if !self.wait_if_paused().await {
            return CallOutcome::Cancelled(ToolResult::error(&call.id, "cancelled"));
        }

        self.ui.status(AgentStatus::Acting, &action.describe());
        self.ui.action(&action);
        tokio::select! {
            r = self.executor.execute(&action) => match r {
                Ok(()) => CallOutcome::Continue(ToolResult::ok(&call.id, "ok")),
                Err(e) => CallOutcome::Continue(ToolResult::error(&call.id, format!("failed: {e}"))),
            },
            _ = self.control.cancelled() => CallOutcome::Cancelled(ToolResult::error(&call.id, "cancelled")),
        }
    }

    /// `Some(approved)`, or `None` if the task was cancelled while waiting.
    async fn confirm(&self, action: &Action, reason: String) -> Option<bool> {
        let request = ConfirmRequest {
            action: action.describe(),
            reason,
            mode: self.cfg.confirm_mode,
            at: action.pointer_target().map(|p| p.rounded()),
        };
        let mut decision = self.control.begin_decision();
        self.ui.status(AgentStatus::Confirming, &request.action);
        self.ui.confirm_requested(&request);
        let approved = match self.cfg.confirm_mode {
            ConfirmMode::Countdown(secs) => tokio::select! {
                r = &mut decision => r.unwrap_or(false),
                _ = tokio::time::sleep(Duration::from_secs(secs)) => {
                    // Time is up and nobody objected: close the decision and go ahead.
                    self.control.decide(true);
                    true
                }
            },
            ConfirmMode::Ask => decision.await.unwrap_or(false),
        };
        self.ui.confirm_resolved(approved);
        if self.control.is_cancelled() {
            None
        } else {
            Some(approved)
        }
    }

    async fn wait_if_paused(&self) -> bool {
        if self.control.is_cancelled() {
            return false;
        }
        if self.control.is_paused() {
            self.ui.status(
                AgentStatus::Paused,
                "You have control. Swoop continues when you stop moving the mouse.",
            );
            if !self.control.wait_while_paused().await {
                return false;
            }
            self.ui.status(AgentStatus::Thinking, "");
        }
        true
    }

    fn system_prompt(&self, frame: &Frame) -> String {
        system_prompt(&PromptContext {
            platform: self.cfg.platform,
            coord_mode: self.cfg.coord_mode,
            extent: frame.model_extent(self.cfg.coord_mode),
            language: self.cfg.language.as_deref(),
        })
    }

    /// Drop the oldest tasks once the history gets long. Cuts only at the start of a
    /// person's turn, so tool calls and their results are never separated.
    fn trim_history(&mut self) {
        let max = self.cfg.max_history.max(1);
        if self.history.len() <= max {
            return;
        }
        let start = self.history.len() - max;
        match self
            .history
            .iter()
            .skip(start)
            .position(Message::is_user_turn)
        {
            Some(offset) => {
                self.history.drain(..start + offset);
            }
            None => self.history.clear(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{Point, Rect};
    use crate::testing::*;
    use crate::traits::AllowAll;
    use serde_json::json;
    use std::time::Instant;
    use tokio::sync::mpsc::unbounded_channel;

    struct Rig {
        provider: Arc<ScriptedProvider>,
        executor: Arc<RecordingExecutor>,
        ui: Arc<RecordingUi>,
        control: Arc<Control>,
        agent: Agent,
    }

    fn rig(turns: Vec<Vec<ScriptStep>>, policy: Arc<dyn Policy>, cfg: AgentConfig) -> Rig {
        let provider = Arc::new(ScriptedProvider::new(turns));
        let screen = Arc::new(FakeScreen::new(
            1280,
            720,
            Rect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
            },
        ));
        let executor = Arc::new(RecordingExecutor::default());
        let ui = Arc::new(RecordingUi::default());
        let control = Control::new();
        let agent = Agent::new(
            cfg,
            provider.clone(),
            screen,
            executor.clone(),
            policy,
            ui.clone(),
            control.clone(),
        );
        Rig {
            provider,
            executor,
            ui,
            control,
            agent,
        }
    }

    fn cfg() -> AgentConfig {
        AgentConfig {
            platform: Platform::Linux,
            settle_timeout: Duration::from_millis(10),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn runs_actions_with_screen_coordinates_and_completes() {
        let mut r = rig(
            vec![
                vec![
                    call("1", "click", json!({"x": 640, "y": 360})),
                    call("2", "type_text", json!({"text": "hola"})),
                ],
                vec![call("3", "done", json!({"summary": "listo"}))],
            ],
            Arc::new(AllowAll),
            cfg(),
        );
        let (_tx, mut rx) = unbounded_channel();
        let out = r.agent.run_task("escribe hola".into(), &mut rx).await;
        assert_eq!(out, TaskOutcome::Completed("listo".into()));

        let actions = r.executor.actions();
        assert_eq!(actions.len(), 2);
        assert!(
            matches!(&actions[0], Action::Click { at, .. } if *at == Point::new(1280.0, 720.0))
        );
        assert!(matches!(&actions[1], Action::TypeText { text, .. } if text == "hola"));

        // User, Assistant, ToolResults(with frame), Assistant, ToolResults
        let h = r.agent.history();
        assert_eq!(h.len(), 5);
        assert!(
            matches!(&h[2], Message::ToolResults { frame: Some(_), results, .. } if results.len() == 2)
        );
        assert!(!r.control.is_task_active());
        assert!(r
            .ui
            .events()
            .iter()
            .any(|e| e == "finished: Completed(\"listo\")"));
    }

    #[tokio::test]
    async fn acts_before_the_reply_finishes_streaming() {
        let mut r = rig(
            vec![
                vec![
                    call("1", "click", json!({"x": 1, "y": 1})),
                    ScriptStep::Delay(Duration::from_millis(150)),
                    call("2", "click", json!({"x": 2, "y": 2})),
                ],
                vec![call("3", "done", json!({"summary": ""}))],
            ],
            Arc::new(AllowAll),
            cfg(),
        );
        let (_tx, mut rx) = unbounded_channel();
        r.agent.run_task("go".into(), &mut rx).await;
        let times = r.executor.times();
        let emitted = r.provider.emit_times();
        assert_eq!(times.len(), 2);
        // First action ran before the second tool call was even generated.
        assert!(times[0] < emitted[1], "{times:?} vs {emitted:?}");
    }

    #[tokio::test]
    async fn sends_only_the_newest_frames() {
        let mut r = rig(
            vec![
                vec![call("1", "click", json!({"x": 1, "y": 1}))],
                vec![call("2", "click", json!({"x": 1, "y": 1}))],
                vec![call("3", "click", json!({"x": 1, "y": 1}))],
                vec![call("4", "done", json!({"summary": "ok"}))],
            ],
            Arc::new(AllowAll),
            AgentConfig {
                keep_frames: 2,
                ..cfg()
            },
        );
        let (_tx, mut rx) = unbounded_channel();
        r.agent.run_task("go".into(), &mut rx).await;
        let reqs = r.provider.requests();
        assert_eq!(reqs.len(), 4);
        assert!(reqs.iter().all(|q| q.images <= 2));
        assert_eq!(reqs[3].images, 2);
    }

    #[tokio::test]
    async fn invalid_calls_are_reported_back_to_the_model() {
        let mut r = rig(
            vec![
                vec![call("1", "click", json!({"x": 5}))],
                vec![call("2", "done", json!({"summary": "ok"}))],
            ],
            Arc::new(AllowAll),
            cfg(),
        );
        let (_tx, mut rx) = unbounded_channel();
        let out = r.agent.run_task("go".into(), &mut rx).await;
        assert_eq!(out, TaskOutcome::Completed("ok".into()));
        assert!(r.executor.actions().is_empty());
        let Message::ToolResults { results, .. } = &r.agent.history()[2] else {
            panic!()
        };
        assert!(results[0].is_error && results[0].content.contains("invalid call"));
    }

    #[tokio::test]
    async fn text_only_reply_is_an_answer() {
        let mut r = rig(
            vec![vec![ScriptStep::Text("Son las 3".into())]],
            Arc::new(AllowAll),
            cfg(),
        );
        let (_tx, mut rx) = unbounded_channel();
        let out = r.agent.run_task("¿qué hora es?".into(), &mut rx).await;
        assert_eq!(out, TaskOutcome::Answered("Son las 3".into()));
    }

    struct BlockTyping;
    impl Policy for BlockTyping {
        fn assess(&self, a: &Action) -> Verdict {
            match a {
                Action::TypeText { .. } => Verdict::Block("no typing".into()),
                Action::PressKeys { .. } => Verdict::Confirm("sends".into()),
                _ => Verdict::Allow,
            }
        }
    }

    #[tokio::test]
    async fn blocked_actions_never_run() {
        let mut r = rig(
            vec![
                vec![call("1", "type_text", json!({"text": "rm -rf /"}))],
                vec![call("2", "done", json!({"summary": "no"}))],
            ],
            Arc::new(BlockTyping),
            cfg(),
        );
        let (_tx, mut rx) = unbounded_channel();
        r.agent.run_task("go".into(), &mut rx).await;
        assert!(r.executor.actions().is_empty());
        let Message::ToolResults { results, .. } = &r.agent.history()[2] else {
            panic!()
        };
        assert!(results[0].content.contains("Blocked"));
    }

    #[tokio::test]
    async fn declined_confirmation_skips_the_action() {
        let mut r = rig(
            vec![
                vec![call("1", "press_keys", json!({"keys": "enter"}))],
                vec![call("2", "done", json!({"summary": "ok"}))],
            ],
            Arc::new(BlockTyping),
            AgentConfig {
                confirm_mode: ConfirmMode::Ask,
                ..cfg()
            },
        );
        let control = r.control.clone();
        let denier = tokio::spawn(async move {
            while !control.decision_pending() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            control.decide(false);
        });
        let (_tx, mut rx) = unbounded_channel();
        r.agent.run_task("go".into(), &mut rx).await;
        denier.await.unwrap();
        assert!(r.executor.actions().is_empty());
        let Message::ToolResults { results, .. } = &r.agent.history()[2] else {
            panic!()
        };
        assert!(results[0].content.contains("declined"));
        assert!(r
            .ui
            .events()
            .iter()
            .any(|e| e.starts_with("confirm: press enter")));
    }

    #[tokio::test]
    async fn countdown_runs_the_action_when_nobody_objects() {
        let mut r = rig(
            vec![
                vec![call("1", "press_keys", json!({"keys": "enter"}))],
                vec![call("2", "done", json!({"summary": "ok"}))],
            ],
            Arc::new(BlockTyping),
            AgentConfig {
                confirm_mode: ConfirmMode::Countdown(0),
                ..cfg()
            },
        );
        let (_tx, mut rx) = unbounded_channel();
        r.agent.run_task("go".into(), &mut rx).await;
        assert_eq!(r.executor.actions().len(), 1);
        assert!(!r.control.decision_pending());
    }

    #[tokio::test]
    async fn stop_cancels_mid_reply_and_keeps_history_valid() {
        let mut r = rig(
            vec![vec![
                call("1", "click", json!({"x": 1, "y": 1})),
                ScriptStep::Delay(Duration::from_millis(300)),
                call("2", "click", json!({"x": 2, "y": 2})),
            ]],
            Arc::new(AllowAll),
            cfg(),
        );
        let control = r.control.clone();
        let executor = r.executor.clone();
        tokio::spawn(async move {
            while executor.actions().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            control.cancel();
        });
        let (_tx, mut rx) = unbounded_channel();
        let started = Instant::now();
        let out = r.agent.run_task("go".into(), &mut rx).await;
        assert_eq!(out, TaskOutcome::Cancelled);
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "stop must be immediate"
        );
        assert_eq!(r.executor.actions().len(), 1);
        let h = r.agent.history();
        let Message::Assistant { calls, .. } = &h[1] else {
            panic!()
        };
        let Message::ToolResults { results, .. } = &h[2] else {
            panic!()
        };
        assert_eq!(calls.len(), results.len());
    }

    #[tokio::test]
    async fn new_instruction_interrupts_and_replans() {
        let mut r = rig(
            vec![
                vec![
                    call("1", "click", json!({"x": 1, "y": 1})),
                    ScriptStep::Delay(Duration::from_millis(300)),
                    call("2", "click", json!({"x": 2, "y": 2})),
                ],
                vec![call("3", "done", json!({"summary": "ok"}))],
            ],
            Arc::new(AllowAll),
            cfg(),
        );
        let (tx, mut rx) = unbounded_channel();
        let executor = r.executor.clone();
        tokio::spawn(async move {
            while executor.actions().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tx.send("no, el otro botón".to_string()).unwrap();
        });
        let out = r.agent.run_task("go".into(), &mut rx).await;
        assert_eq!(out, TaskOutcome::Completed("ok".into()));
        assert_eq!(
            r.executor.actions().len(),
            1,
            "the rest of the old plan is dropped"
        );
        let reqs = r.provider.requests();
        assert!(reqs[1]
            .last_note
            .as_deref()
            .unwrap()
            .contains("no, el otro botón"));
    }

    #[tokio::test]
    async fn takeover_pauses_until_resume() {
        let mut r = rig(
            vec![
                vec![
                    ScriptStep::Delay(Duration::from_millis(50)),
                    call("1", "click", json!({"x": 1, "y": 1})),
                ],
                vec![call("2", "done", json!({"summary": "ok"}))],
            ],
            Arc::new(AllowAll),
            cfg(),
        );
        let control = r.control.clone();
        let executor = r.executor.clone();
        let provider = r.provider.clone();
        let watcher = tokio::spawn(async move {
            // Pause as soon as the model starts streaming.
            while provider.requests().is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            control.pause();
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(
                executor.actions().is_empty(),
                "no input while the person has control"
            );
            control.resume();
        });
        let (_tx, mut rx) = unbounded_channel();
        let out = r.agent.run_task("go".into(), &mut rx).await;
        watcher.await.unwrap();
        assert_eq!(out, TaskOutcome::Completed("ok".into()));
        assert_eq!(r.executor.actions().len(), 1);
    }

    #[tokio::test]
    async fn history_is_trimmed_at_task_boundaries() {
        let turns = (0..6)
            .map(|i| vec![call(&i.to_string(), "done", json!({"summary": "ok"}))])
            .collect();
        let mut r = rig(
            turns,
            Arc::new(AllowAll),
            AgentConfig {
                max_history: 4,
                ..cfg()
            },
        );
        let (_tx, mut rx) = unbounded_channel();
        for _ in 0..6 {
            r.agent.run_task("go".into(), &mut rx).await;
        }
        let h = r.agent.history();
        assert!(h.len() <= 4 + 3);
        assert!(h[0].is_user_turn());
    }
}
