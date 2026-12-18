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
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde::Serialize;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::a11y::{Accessibility, ElementList, UiElement};
use crate::action::{Action, Platform};
use crate::control::Control;
use crate::geometry::{CoordMode, Frame, Point};
use crate::message::{Message, ToolCall, ToolResult};
use crate::prompt::{system_prompt, PromptContext};
use crate::provider::{ModelRequest, Provider, StreamEvent};
use crate::tools::{tool_specs, tool_specs_for, ToolSpec};
use crate::trace::{
    action_label, frame_info, CallTrace, FrameInfo, Pricing, Recorder, Stage, TaskTrace,
};
use crate::traits::{
    AgentStatus, ConfirmMode, ConfirmRequest, Executor, Grounder, Policy, Screen, Ui, Verdict,
};

/// How long reading the element list may take before Swoop goes on without it.
const A11Y_TIMEOUT: Duration = Duration::from_millis(300);
/// How long asking which element has the focus may take.
const FOCUS_TIMEOUT: Duration = Duration::from_millis(150);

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
    /// Model prices, to estimate the cost of each task in its trace.
    pub pricing: Option<Pricing>,
    /// How actions and observations are scheduled.
    pub harness: Harness,
}

/// How the agent schedules actions and observations.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Harness {
    /// Run each action the moment it streams in, allow several per turn, and wait
    /// for the screen to settle before the next screenshot.
    #[default]
    Swoop,
    /// A classic computer-use loop, kept only to benchmark against: wait for the
    /// whole reply, run only its first action, then sleep `delay` before the next
    /// screenshot.
    Naive { delay: Duration },
}

impl Harness {
    pub fn name(&self) -> &'static str {
        match self {
            Harness::Swoop => "swoop",
            Harness::Naive { .. } => "naive",
        }
    }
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
            pricing: None,
            harness: Harness::Swoop,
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

impl TaskOutcome {
    /// A short name for traces and logs.
    pub fn kind(&self) -> &'static str {
        match self {
            TaskOutcome::Completed(_) => "completed",
            TaskOutcome::Answered(_) => "answered",
            TaskOutcome::Cancelled => "cancelled",
            TaskOutcome::StepLimit => "step_limit",
            TaskOutcome::Failed(_) => "failed",
        }
    }
}

enum CallOutcome {
    Continue(ToolResult),
    Done(String, ToolResult),
    Cancelled(ToolResult),
}

/// Record a call's result. Returns true when the task must stop now.
fn apply(
    outcome: CallOutcome,
    results: &mut Vec<ToolResult>,
    done: &mut Option<String>,
    cancelled: &mut bool,
) -> bool {
    let (result, stop) = match outcome {
        CallOutcome::Continue(r) => (r, false),
        CallOutcome::Done(summary, r) => {
            *done = Some(summary);
            (r, false)
        }
        CallOutcome::Cancelled(r) => {
            *cancelled = true;
            (r, true)
        }
    };
    results.push(result);
    stop
}

/// An element number as models send it: `12`, `"12"` or `"[12]"`.
fn element_id(v: &serde_json::Value) -> Option<u32> {
    match v {
        serde_json::Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        serde_json::Value::String(s) => s.trim().trim_matches(['[', ']', '#']).parse().ok(),
        _ => None,
    }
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
    last_trace: Option<TaskTrace>,
    a11y: Option<Arc<dyn Accessibility>>,
    grounder: Option<Arc<dyn Grounder>>,
    /// The screen was marked before this turn's first action.
    marked: std::sync::atomic::AtomicBool,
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
            last_trace: None,
            a11y: None,
            grounder: None,
            marked: Default::default(),
        }
    }

    /// Send the active window's elements with every screenshot, and confirm
    /// before typing into a password field.
    pub fn set_accessibility(&mut self, a11y: Option<Arc<dyn Accessibility>>) {
        self.a11y = a11y;
    }

    /// Let the model point at things by description (`target`), resolved by a
    /// grounding model.
    pub fn set_grounder(&mut self, grounder: Option<Arc<dyn Grounder>>) {
        self.tools = tool_specs_for(grounder.is_some());
        self.grounder = grounder;
    }

    pub fn history(&self) -> &[Message] {
        &self.history
    }

    /// The trace of the most recent task.
    pub fn last_trace(&self) -> Option<&TaskTrace> {
        self.last_trace.as_ref()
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
        let mut rec = Recorder::start(self.provider.id(), instruction.chars().count());
        let outcome = self.run_inner(instruction, inbox, &mut rec).await;
        self.screen.set_active(false);
        self.control.end_task();
        let trace = rec.finish(outcome.kind().to_string(), self.cfg.pricing);
        let status = match &outcome {
            TaskOutcome::Completed(_) | TaskOutcome::Answered(_) => AgentStatus::Done,
            TaskOutcome::Cancelled => AgentStatus::Cancelled,
            TaskOutcome::StepLimit | TaskOutcome::Failed(_) => AgentStatus::Error,
        };
        self.ui.status(status, "");
        self.ui.task_finished(&outcome);
        tracing::debug!("task trace: {}", trace.summary_line());
        self.ui.trace(&trace);
        self.last_trace = Some(trace);
        outcome
    }

    async fn run_inner(
        &mut self,
        instruction: String,
        inbox: &mut UnboundedReceiver<String>,
        rec: &mut Recorder,
    ) -> TaskOutcome {
        self.trim_history();
        self.ui.status(AgentStatus::Thinking, "");
        let (mut frame, mut observed) = match self.observe(rec, false).await {
            Ok(f) => f,
            Err(e) => return TaskOutcome::Failed(e),
        };
        self.history.push(Message::User {
            text: instruction,
            frame: Some(frame.clone()),
        });
        let mut inbox_open = true;

        for _step in 0..self.cfg.max_steps {
            if !self.wait_if_paused(rec).await {
                return TaskOutcome::Cancelled;
            }
            self.ui.status(AgentStatus::Thinking, "");
            rec.begin_turn(observed.0, std::mem::take(&mut observed.1));
            let request_start = Instant::now();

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
                _ = self.control.cancelled() => {
                    // Still waiting for the model: count it as such, not as Swoop's.
                    rec.span(Stage::Request, request_start, Instant::now(), "cancelled");
                    return TaskOutcome::Cancelled;
                }
            };
            let headers_at = Instant::now();
            rec.span(Stage::Request, request_start, headers_at, "");
            let since_request = |at: Instant| (at - request_start).as_secs_f64() * 1000.0;
            let request_start_ms = rec.since_start(request_start);
            if let Some(t) = rec.turn_mut() {
                t.request_start_ms = request_start_ms;
                t.headers_ms = since_request(headers_at);
            }
            let mut stream = match stream {
                Ok(s) => s,
                Err(e) => return TaskOutcome::Failed(e.to_string()),
            };
            // Start of the current stretch of waiting for the model.
            let mut model_wait = headers_at;
            let mut finished = false;

            let mut text = String::new();
            let mut calls: Vec<ToolCall> = Vec::new();
            let mut results: Vec<ToolResult> = Vec::new();
            let mut notes: Vec<String> = Vec::new();
            let mut done: Option<String> = None;
            let mut cancelled = false;
            let naive = matches!(self.cfg.harness, Harness::Naive { .. });
            // Naive harness: calls wait here until the reply is complete.
            let mut deferred: Vec<(ToolCall, f64)> = Vec::new();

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
                let got = Instant::now();
                match event {
                    None => break,
                    Some(Ok(StreamEvent::Finished { .. })) => {
                        finished = true;
                        break;
                    }
                    Some(Ok(StreamEvent::Request(stats))) => {
                        if let Some(t) = rec.turn_mut() {
                            t.build_ms = stats.build.as_secs_f64() * 1000.0;
                            t.headers_ms = (stats.build + stats.headers).as_secs_f64() * 1000.0;
                            t.body_bytes = stats.body_bytes;
                            t.images = stats.images;
                            t.image_bytes = stats.image_bytes;
                            t.retries = stats.retries;
                            t.retry_wait_ms = stats.retry_wait.as_secs_f64() * 1000.0;
                        }
                    }
                    Some(Ok(StreamEvent::Usage(u))) => {
                        if let Some(t) = rec.turn_mut() {
                            t.usage.merge_max(&u);
                        }
                    }
                    Some(Err(e)) => {
                        if calls.is_empty() && text.is_empty() {
                            return TaskOutcome::Failed(e.to_string());
                        }
                        tracing::warn!("stream ended with error: {e}");
                        break;
                    }
                    Some(Ok(StreamEvent::TextDelta(t))) => {
                        if let Some(turn) = rec.turn_mut() {
                            turn.ttft_ms.get_or_insert(since_request(got));
                        }
                        self.ui.assistant_text(&t);
                        text.push_str(&t);
                    }
                    Some(Ok(StreamEvent::ToolCall(call))) => {
                        rec.span(Stage::Model, model_wait, got, "");
                        if let Some(turn) = rec.turn_mut() {
                            turn.ttft_ms.get_or_insert(since_request(got));
                            turn.first_call_ms.get_or_insert(since_request(got));
                        }
                        calls.push(call.clone());
                        if naive {
                            deferred.push((call, since_request(got)));
                            model_wait = got;
                            continue;
                        }
                        if done.is_some() {
                            results.push(ToolResult::error(
                                &call.id,
                                "skipped: the task was already marked done",
                            ));
                            model_wait = Instant::now();
                            continue;
                        }
                        let outcome = self.run_call(&call, &frame, rec, since_request(got)).await;
                        let stop = apply(outcome, &mut results, &mut done, &mut cancelled);
                        model_wait = Instant::now();
                        if stop {
                            break;
                        }
                    }
                }
            }
            if finished {
                // Some providers report token usage just after the final event.
                let _ = tokio::time::timeout(Duration::from_millis(150), async {
                    while let Some(Ok(ev)) = stream.next().await {
                        if let StreamEvent::Usage(u) = ev {
                            if let Some(t) = rec.turn_mut() {
                                t.usage.merge_max(&u);
                            }
                        }
                    }
                })
                .await;
            }
            let stream_end = Instant::now();
            rec.span(Stage::Model, model_wait, stream_end, "");
            if let Some(t) = rec.turn_mut() {
                t.stream_ms = since_request(stream_end);
            }
            drop(stream);

            // Naive harness: only now run the first call; the rest are skipped.
            for (i, (call, ready_ms)) in deferred.into_iter().enumerate() {
                if i > 0 || cancelled || done.is_some() || self.control.is_cancelled() {
                    results.push(ToolResult::error(
                        &call.id,
                        "skipped: this harness runs one action per turn",
                    ));
                    continue;
                }
                let outcome = self.run_call(&call, &frame, rec, ready_ms).await;
                apply(outcome, &mut results, &mut done, &mut cancelled);
            }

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
                (frame, observed) = match self.observe(rec, false).await {
                    Ok(f) => f,
                    Err(e) => return TaskOutcome::Failed(e),
                };
                self.history.push(Message::User {
                    text: notes.join("\n"),
                    frame: Some(frame.clone()),
                });
                continue;
            }

            self.ui.status(AgentStatus::Observing, "");
            let settle = match self.cfg.harness {
                Harness::Swoop => true,
                Harness::Naive { delay } => {
                    let start = Instant::now();
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = self.control.cancelled() => return TaskOutcome::Cancelled,
                    }
                    rec.span(Stage::Settle, start, Instant::now(), "fixed delay");
                    false
                }
            };
            (frame, observed) = match self.observe(rec, settle).await {
                Ok(f) => f,
                Err(e) => return TaskOutcome::Failed(e),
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

    /// Take the screenshot for the next turn: a fresh one, or once the screen has
    /// settled after actions. Returns the frame and when the observation started.
    async fn observe(
        &self,
        rec: &mut Recorder,
        settle: bool,
    ) -> Result<(Frame, (Instant, FrameInfo)), String> {
        self.marked
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let start = Instant::now();
        let capture = async {
            let f = if settle {
                self.screen.settled(self.cfg.settle_timeout).await
            } else {
                self.screen.fresh().await
            };
            (f, Instant::now())
        };
        let read_elements = |a11y: Arc<dyn Accessibility>| async move {
            let e = tokio::time::timeout(A11Y_TIMEOUT, a11y.snapshot()).await;
            let e = match e {
                Ok(Ok(e)) => Some(e),
                Ok(Err(err)) => {
                    tracing::debug!("no element list: {err}");
                    None
                }
                Err(_) => {
                    tracing::debug!("no element list: took over {A11Y_TIMEOUT:?}");
                    None
                }
            };
            (e, Instant::now())
        };
        let ((frame, end), elements) = match self.a11y.clone() {
            None => (capture.await, None),
            // After actions the elements must be read once the screen has settled.
            Some(a) if settle => {
                let c = capture.await;
                (c, Some(read_elements(a).await))
            }
            // A fresh look: read them while the screenshot is taken.
            Some(a) => {
                let (c, e) = tokio::join!(capture, read_elements(a));
                (c, Some(e))
            }
        };
        let mut frame = frame.map_err(|e| format!("screen capture failed: {e}"))?;
        let (stage, kind) = if settle {
            (Stage::Settle, "settle")
        } else {
            (Stage::Capture, "fresh")
        };
        rec.span(stage, start, end, "");
        let mut done = end;
        if let Some((list, at)) = elements {
            if at > end {
                rec.span(Stage::A11y, end, at, "");
                done = at;
            }
            frame.elements = list
                .and_then(|l| ElementList::new(l, &frame, self.cfg.coord_mode))
                .map(Arc::new);
        }
        let info = frame_info(&frame, done - start, kind);
        Ok((frame, (start, info)))
    }

    /// Turn `element` (a number from the element list) or `target` (a description,
    /// with a grounding model) into `x`/`y`. `None`: the call needs no change.
    async fn resolve_target(
        &self,
        call: &ToolCall,
        frame: &Frame,
        rec: &mut Recorder,
    ) -> Result<Option<serde_json::Value>, String> {
        if !matches!(call.name.as_str(), "click" | "move_mouse" | "scroll") {
            return Ok(None);
        }
        let mode = self.cfg.coord_mode;
        let args = &call.args;
        let with = |p: Point| {
            let mut a = args.clone();
            a["x"] = serde_json::json!(p.x);
            a["y"] = serde_json::json!(p.y);
            Some(a)
        };
        if let Some(id) = args.get("element").and_then(element_id) {
            let list = frame
                .elements
                .as_ref()
                .ok_or("there is no element list for this screen: use x and y".to_string())?;
            let e = list
                .get(id)
                .ok_or_else(|| format!("element {id} is not on the latest screen"))?;
            return Ok(with(frame.from_screen(e.center(), mode)));
        }
        let has_xy = (args.get("x").is_some() && args.get("y").is_some())
            || args.get("coordinate").is_some();
        let target = args
            .get("target")
            .and_then(serde_json::Value::as_str)
            .filter(|t| !t.trim().is_empty());
        let (Some(target), false) = (target, has_xy) else {
            return Ok(None);
        };
        let grounder = self
            .grounder
            .as_ref()
            .ok_or("no grounding model is set up: use x and y or an element".to_string())?;
        let start = Instant::now();
        let found = tokio::select! {
            r = grounder.locate(frame, target) => r,
            _ = self.control.cancelled() => Err("cancelled".to_string()),
        };
        rec.span(Stage::Ground, start, Instant::now(), "");
        let px = found.map_err(|e| format!("could not find {target:?}: {e}"))?;
        Ok(with(
            frame.from_screen(frame.to_screen(px, CoordMode::Pixels), mode),
        ))
    }

    /// Whether `text` is something the person wrote in this conversation.
    fn person_wrote(&self, text: &str) -> bool {
        let text = text.trim();
        !text.is_empty()
            && self.history.iter().any(|m| match m {
                Message::User { text: t, .. } => t.contains(text),
                Message::ToolResults { note: Some(n), .. } => n.contains(text),
                _ => false,
            })
    }

    /// The element with the keyboard focus, if the accessibility tree says.
    async fn focus(&self) -> Option<UiElement> {
        let a11y = self.a11y.as_ref()?;
        tokio::time::timeout(FOCUS_TIMEOUT, a11y.focused())
            .await
            .ok()
            .flatten()
    }

    /// Run one tool call and add it to the turn's trace.
    async fn run_call(
        &self,
        call: &ToolCall,
        frame: &Frame,
        rec: &mut Recorder,
        ready_ms: f64,
    ) -> CallOutcome {
        let start = Instant::now();
        let outcome = self.handle_call(call, frame, rec).await;
        let ok = match &outcome {
            CallOutcome::Continue(r) | CallOutcome::Done(_, r) | CallOutcome::Cancelled(r) => {
                !r.is_error
            }
        };
        if let Some(turn) = rec.turn_mut() {
            turn.calls.push(CallTrace {
                name: call.name.clone(),
                ready_ms,
                handle_ms: start.elapsed().as_secs_f64() * 1000.0,
                ok,
            });
        }
        outcome
    }

    async fn handle_call(&self, call: &ToolCall, frame: &Frame, rec: &mut Recorder) -> CallOutcome {
        let resolved = match self.resolve_target(call, frame, rec).await {
            Ok(r) => r,
            Err(e) => return CallOutcome::Continue(ToolResult::error(&call.id, e)),
        };
        let args = resolved.as_ref().unwrap_or(&call.args);
        let action = match Action::from_tool_call(&call.name, args, self.cfg.platform) {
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
                let start = Instant::now();
                let cancelled = tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs_f64(*seconds)) => false,
                    _ = self.control.cancelled() => true,
                };
                rec.span(Stage::Wait, start, Instant::now(), "");
                if cancelled {
                    return CallOutcome::Cancelled(ToolResult::error(&call.id, "cancelled"));
                }
                return CallOutcome::Continue(ToolResult::ok(
                    &call.id,
                    format!("waited {seconds:.1}s"),
                ));
            }
            _ => {}
        }

        let mut action = action;
        let mut verdict = self.policy.assess(&action);
        if let Action::TypeText { text, paced, .. } = &mut action {
            let focus = self.focus().await;
            // Keys typed outside a text field are commands: type them at a
            // person's pace so the app sees every one.
            *paced = focus.as_ref().is_some_and(|e| !e.editable && !e.password);
            if verdict == Verdict::Allow
                && focus.is_some_and(|e| e.password)
                && !self.person_wrote(text)
            {
                verdict = Verdict::Confirm("types into a password field".into());
            }
        }
        match verdict {
            Verdict::Allow => {}
            Verdict::Block(reason) => {
                return CallOutcome::Continue(ToolResult::error(
                    &call.id,
                    format!("Blocked by Swoop's safety policy: {reason}. Do not work around this; tell the person."),
                ));
            }
            Verdict::Confirm(reason) => {
                let start = Instant::now();
                let decision = self.confirm(&action, reason).await;
                rec.span(Stage::Confirm, start, Instant::now(), action_label(&action));
                match decision {
                    Some(true) => {}
                    Some(false) => {
                        return CallOutcome::Continue(ToolResult::error(
                        &call.id,
                        "The person declined this action. Do not retry it; ask them what to do instead.",
                    ));
                    }
                    None => {
                        return CallOutcome::Cancelled(ToolResult::error(&call.id, "cancelled"))
                    }
                }
            }
        }

        if !self.wait_if_paused(rec).await {
            return CallOutcome::Cancelled(ToolResult::error(&call.id, "cancelled"));
        }

        self.ui.status(AgentStatus::Acting, &action.describe());
        self.ui.action(&action);
        let label = action_label(&action);
        let start = Instant::now();
        let result = tokio::select! {
            r = async {
                if !self.marked.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    self.screen.mark_before();
                }
                self.executor.execute(&action).await
            } => Some(r),
            _ = self.control.cancelled() => None,
        };
        let end = Instant::now();
        let pointer = match &result {
            Some(Ok(report)) => report.pointer.min(end - start),
            _ => Duration::ZERO,
        };
        if !pointer.is_zero() {
            rec.span(Stage::Pointer, start, start + pointer, label.clone());
        }
        rec.span(Stage::Input, start + pointer, end, label);
        match result {
            Some(Ok(_)) => CallOutcome::Continue(ToolResult::ok(&call.id, "ok")),
            Some(Err(e)) => {
                CallOutcome::Continue(ToolResult::error(&call.id, format!("failed: {e}")))
            }
            None => CallOutcome::Cancelled(ToolResult::error(&call.id, "cancelled")),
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

    async fn wait_if_paused(&self, rec: &mut Recorder) -> bool {
        if self.control.is_cancelled() {
            return false;
        }
        if self.control.is_paused() {
            self.ui.status(
                AgentStatus::Paused,
                "You have control. Swoop continues when you stop moving the mouse.",
            );
            let start = Instant::now();
            let resumed = self.control.wait_while_paused().await;
            rec.span(Stage::Paused, start, Instant::now(), "");
            if !resumed {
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
            grounder: self.grounder.is_some(),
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
    use crate::geometry::Rect;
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

    fn element(name: &str, role: &str, rect: (i32, i32, u32, u32)) -> UiElement {
        UiElement {
            id: 0,
            role: role.into(),
            name: name.into(),
            rect: Rect {
                x: rect.0,
                y: rect.1,
                width: rect.2,
                height: rect.3,
            },
            focused: false,
            password: false,
            editable: false,
        }
    }

    #[tokio::test]
    async fn clicks_an_element_by_its_number() {
        let mut r = rig(
            vec![
                vec![
                    call("1", "click", json!({"element": 2})),
                    call("2", "click", json!({"element": "[9]"})),
                ],
                vec![call("3", "done", json!({"summary": "ok"}))],
            ],
            Arc::new(AllowAll),
            cfg(),
        );
        r.agent.set_accessibility(Some(Arc::new(FakeAccessibility {
            elements: vec![
                element("Open", "push button", (0, 0, 100, 40)),
                element("Save", "push button", (1000, 600, 200, 80)),
            ],
            focused: None,
        })));
        let (_tx, mut rx) = unbounded_channel();
        r.agent.run_task("save".into(), &mut rx).await;

        // The center of "Save", in screen coordinates.
        let actions = r.executor.actions();
        assert_eq!(actions.len(), 1);
        assert!(
            matches!(&actions[0], Action::Click { at, .. } if at.rounded() == (1100, 640)),
            "{actions:?}"
        );
        let h = r.agent.history();
        let Message::User { frame: Some(f), .. } = &h[0] else {
            panic!()
        };
        let list = f
            .elements
            .as_ref()
            .expect("the first frame carries the elements");
        assert!(list
            .text
            .contains("[2] push button \"Save\" at (550,320) 100x40"));
        let Message::ToolResults { results, .. } = &h[2] else {
            panic!()
        };
        assert!(results[1]
            .content
            .contains("element 9 is not on the latest screen"));
    }

    #[tokio::test]
    async fn a_grounder_turns_a_description_into_a_click() {
        let mut r = rig(
            vec![
                vec![
                    call("1", "click", json!({"target": "the Save button"})),
                    call("2", "click", json!({"target": "ignored", "x": 10, "y": 20})),
                ],
                vec![call("3", "done", json!({"summary": "ok"}))],
            ],
            Arc::new(AllowAll),
            cfg(),
        );
        let grounder = Arc::new(FakeGrounder::new(Point::new(100.0, 50.0)));
        r.agent.set_grounder(Some(grounder.clone()));
        assert!(r
            .agent
            .tools
            .iter()
            .any(|t| t.parameters["properties"].get("target").is_some()));
        let (_tx, mut rx) = unbounded_channel();
        r.agent.run_task("save".into(), &mut rx).await;

        let actions = r.executor.actions();
        assert!(matches!(&actions[0], Action::Click { at, .. } if at.rounded() == (200, 100)));
        // Coordinates win over a description.
        assert!(matches!(&actions[1], Action::Click { at, .. } if at.rounded() == (20, 40)));
        assert_eq!(*grounder.asked.lock().unwrap(), vec!["the Save button"]);
        let trace = r.agent.last_trace().unwrap();
        assert!(trace.spans.iter().any(|s| s.stage == Stage::Ground));
    }

    #[tokio::test]
    async fn typing_into_a_password_field_needs_the_persons_ok() {
        let mut field = element("Password", "password text", (10, 10, 200, 30));
        field.password = true;
        field.focused = true;
        for (instruction, asks) in [("log in", true), ("log in, my password is s3cret!", false)] {
            let mut r = rig(
                vec![
                    vec![call("1", "type_text", json!({"text": "s3cret!"}))],
                    vec![call("2", "done", json!({"summary": "ok"}))],
                ],
                Arc::new(AllowAll),
                AgentConfig {
                    confirm_mode: ConfirmMode::Ask,
                    ..cfg()
                },
            );
            r.agent.set_accessibility(Some(Arc::new(FakeAccessibility {
                elements: vec![field.clone()],
                focused: Some(field.clone()),
            })));
            let control = r.control.clone();
            let denier = tokio::spawn(async move {
                for _ in 0..40 {
                    if control.decision_pending() {
                        control.decide(false);
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
            let (_tx, mut rx) = unbounded_channel();
            r.agent.run_task(instruction.into(), &mut rx).await;
            denier.await.unwrap();
            let asked =
                r.ui.events()
                    .iter()
                    .any(|e| e.contains("types into a password field"));
            assert_eq!(asked, asks, "{instruction}");
            assert_eq!(r.executor.actions().is_empty(), asks, "{instruction}");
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
    async fn naive_harness_waits_for_the_reply_and_runs_one_action_per_turn() {
        let mut c = cfg();
        c.harness = Harness::Naive {
            delay: Duration::from_millis(120),
        };
        let mut r = rig(
            vec![
                vec![
                    call("1", "click", json!({"x": 1, "y": 1})),
                    ScriptStep::Delay(Duration::from_millis(100)),
                    call("2", "click", json!({"x": 2, "y": 2})),
                ],
                vec![call("3", "done", json!({"summary": "ok"}))],
            ],
            Arc::new(AllowAll),
            c,
        );
        let (_tx, mut rx) = unbounded_channel();
        let started = Instant::now();
        let out = r.agent.run_task("go".into(), &mut rx).await;
        assert_eq!(out, TaskOutcome::Completed("ok".into()));
        let times = r.executor.times();
        let emitted = r.provider.emit_times();
        assert_eq!(times.len(), 1, "only the first action runs");
        assert!(times[0] >= emitted[1], "ran only after the whole reply");
        assert!(started.elapsed() >= Duration::from_millis(220));
        match &r.agent.history()[2] {
            Message::ToolResults { results, .. } => {
                assert!(!results[0].is_error);
                assert!(results[1].is_error, "second call skipped");
            }
            other => panic!("{other:?}"),
        }
        let t = r.agent.last_trace().unwrap();
        assert_eq!(t.turns[1].frame.kind, "fresh", "no settle detection");
        assert!(t
            .spans
            .iter()
            .any(|s| s.label == "fixed delay" && s.dur_ms >= 119.0));
    }

    #[tokio::test]
    async fn records_a_trace_of_every_stage() {
        use crate::trace::{RequestStats, Usage};
        let mut c = cfg();
        c.pricing = Some(Pricing {
            input: 1.0,
            output: 2.0,
            cache_read: None,
        });
        let mut r = rig(
            vec![
                vec![
                    ScriptStep::Event(StreamEvent::Request(RequestStats {
                        build: Duration::from_millis(2),
                        headers: Duration::from_millis(30),
                        body_bytes: 5000,
                        images: 1,
                        image_bytes: 4000,
                        ..Default::default()
                    })),
                    ScriptStep::Delay(Duration::from_millis(80)),
                    ScriptStep::Text("ok".into()),
                    ScriptStep::Delay(Duration::from_millis(40)),
                    call("1", "type_text", json!({"text": "secret words"})),
                    call("2", "wait", json!({"seconds": 0.05})),
                    ScriptStep::Event(StreamEvent::Finished { stop_reason: None }),
                    // Arrives after the final event, like OpenAI's usage chunk.
                    ScriptStep::Event(StreamEvent::Usage(Usage {
                        input_tokens: 1000,
                        output_tokens: 50,
                        ..Default::default()
                    })),
                ],
                vec![call("3", "done", json!({"summary": "ok"}))],
            ],
            Arc::new(AllowAll),
            c,
        );
        let (_tx, mut rx) = unbounded_channel();
        r.agent.run_task("type it".into(), &mut rx).await;
        let t = r.agent.last_trace().expect("trace").clone();

        assert_eq!(t.outcome, "completed");
        assert_eq!(t.instruction_chars, 7);
        assert_eq!(t.turns.len(), 2);
        let first = &t.turns[0];
        assert_eq!(first.frame.kind, "fresh");
        assert_eq!(t.turns[1].frame.kind, "settle");
        assert_eq!(
            (first.images, first.image_bytes, first.body_bytes),
            (1, 4000, 5000)
        );
        assert!(first.ttft_ms.unwrap() >= 80.0, "{first:?}");
        assert!(first.first_call_ms.unwrap() >= 120.0, "{first:?}");
        assert_eq!(first.calls.len(), 2);
        assert_eq!(
            first.usage.input_tokens, 1000,
            "usage after Finished is kept"
        );
        assert_eq!(t.usage.output_tokens, 50);
        assert!((t.cost_usd.unwrap() - 0.0011).abs() < 1e-9);

        let totals = t.stage_totals();
        assert!(totals["model"] >= 120.0, "{totals:?}");
        assert!(totals["wait"] >= 50.0, "{totals:?}");
        assert!(totals.contains_key("settle"));
        let sum: f64 = totals.values().sum();
        assert!((sum - t.total_ms).abs() < 0.01, "stages cover the task");
        // Typed text never lands in a trace.
        let json = serde_json::to_string(&t).unwrap();
        assert!(!json.contains("secret"), "{json}");
        assert!(json.contains("type 12 chars"));
        assert!(r.ui.events().iter().any(|e| e.starts_with("finished:")));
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
    async fn a_stop_while_the_model_has_not_answered_counts_as_model_time() {
        let mut r = rig(
            vec![vec![ScriptStep::BeforeHeaders(Duration::from_secs(10))]],
            Arc::new(AllowAll),
            cfg(),
        );
        let control = r.control.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            control.cancel();
        });
        let (_tx, mut rx) = unbounded_channel();
        assert_eq!(
            r.agent.run_task("go".into(), &mut rx).await,
            TaskOutcome::Cancelled
        );
        let t = r.agent.last_trace().expect("trace");
        let totals = t.stage_totals();
        assert!(totals["request"] >= 140.0, "{totals:?}");
        assert!(t.overhead_ms() < 50.0, "not Swoop's time: {totals:?}");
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
