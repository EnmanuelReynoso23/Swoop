//! Fakes for tests and for `--dry-run`: a scripted model, a fake screen,
//! an executor that only records, and a UI that logs.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;

use crate::a11y::{Accessibility, UiElement};
use crate::action::{Action, Annotation};
use crate::agent::TaskOutcome;
use crate::geometry::{Frame, Point, Rect};
use crate::message::{frames_to_keep, Message, ToolCall};
use crate::provider::{EventStream, ModelRequest, Provider, ProviderError, StreamEvent};
use crate::traits::{AgentStatus, ConfirmRequest, ExecReport, Executor, Grounder, Screen, Ui};

/// One step of a scripted model reply.
#[derive(Debug, Clone)]
pub enum ScriptStep {
    Text(String),
    Call(ToolCall),
    Delay(Duration),
    Fail(String),
    /// Any other stream event (usage, request stats).
    Event(StreamEvent),
    /// As a turn's first step: the provider takes this long to answer at all
    /// (a busy server), before any stream exists.
    BeforeHeaders(Duration),
}

pub fn call(id: &str, name: &str, args: Value) -> ScriptStep {
    ScriptStep::Call(ToolCall {
        id: id.into(),
        name: name.into(),
        args,
        extra: None,
    })
}

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub messages: usize,
    pub images: usize,
    pub last_note: Option<String>,
}

/// A model that replays scripted turns, one per request.
pub struct ScriptedProvider {
    turns: Mutex<VecDeque<Vec<ScriptStep>>>,
    requests: Mutex<Vec<RecordedRequest>>,
    emit_times: Arc<Mutex<Vec<Instant>>>,
}

impl ScriptedProvider {
    pub fn new(turns: Vec<Vec<ScriptStep>>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
            requests: Mutex::default(),
            emit_times: Arc::default(),
        }
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    /// When each tool call was emitted.
    pub fn emit_times(&self) -> Vec<Instant> {
        self.emit_times.lock().unwrap().clone()
    }
}

#[async_trait]
impl Provider for ScriptedProvider {
    fn id(&self) -> String {
        "scripted".into()
    }

    async fn stream(&self, req: ModelRequest<'_>) -> Result<EventStream, ProviderError> {
        let keep = frames_to_keep(req.messages, req.keep_frames);
        let last_note = match req.messages.last() {
            Some(Message::ToolResults { note, .. }) => note.clone(),
            Some(Message::User { text, .. }) => Some(text.clone()),
            _ => None,
        };
        self.requests.lock().unwrap().push(RecordedRequest {
            messages: req.messages.len(),
            images: keep.iter().filter(|k| **k).count(),
            last_note,
        });
        let steps = self.turns.lock().unwrap().pop_front().unwrap_or_else(|| {
            vec![ScriptStep::Call(ToolCall {
                id: "end".into(),
                name: "done".into(),
                args: serde_json::json!({"summary": "script finished"}),
                extra: None,
            })]
        });
        let mut steps = VecDeque::from(steps);
        if let Some(ScriptStep::BeforeHeaders(d)) = steps.front() {
            tokio::time::sleep(*d).await;
            steps.pop_front();
        }
        let times = self.emit_times.clone();
        let stream = futures::stream::unfold(steps, move |mut steps| {
            let times = times.clone();
            async move {
                loop {
                    match steps.pop_front()? {
                        ScriptStep::Delay(d) => tokio::time::sleep(d).await,
                        ScriptStep::Text(t) => return Some((Ok(StreamEvent::TextDelta(t)), steps)),
                        ScriptStep::Call(c) => {
                            times.lock().unwrap().push(Instant::now());
                            return Some((Ok(StreamEvent::ToolCall(c)), steps));
                        }
                        ScriptStep::Fail(e) => {
                            return Some((Err(ProviderError::Protocol(e)), steps))
                        }
                        ScriptStep::Event(e) => return Some((Ok(e), steps)),
                        ScriptStep::BeforeHeaders(d) => tokio::time::sleep(d).await,
                    }
                }
            }
        });
        Ok(Box::pin(stream))
    }
}

/// A screen of fixed size whose frames carry no pixels.
pub struct FakeScreen {
    width: u32,
    height: u32,
    monitor: Rect,
    seq: AtomicU64,
    active: AtomicBool,
}

impl FakeScreen {
    pub fn new(width: u32, height: u32, monitor: Rect) -> Self {
        Self {
            width,
            height,
            monitor,
            seq: AtomicU64::new(0),
            active: AtomicBool::new(false),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    fn frame(&self) -> Frame {
        Frame {
            seq: self.seq.fetch_add(1, Ordering::SeqCst) + 1,
            width: self.width,
            height: self.height,
            monitor: self.monitor,
            captured_at: Instant::now(),
            image: Arc::new(vec![0xFF, 0xD8, 0xFF, 0xD9]),
            timing: Default::default(),
            elements: None,
        }
    }
}

#[async_trait]
impl Screen for FakeScreen {
    async fn fresh(&self) -> Result<Frame, String> {
        Ok(self.frame())
    }

    async fn settled(&self, _timeout: Duration) -> Result<Frame, String> {
        Ok(self.frame())
    }

    fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::SeqCst);
    }
}

/// Records actions instead of performing them.
#[derive(Default)]
pub struct RecordingExecutor {
    log: Mutex<Vec<(Instant, Action)>>,
}

impl RecordingExecutor {
    pub fn actions(&self) -> Vec<Action> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|(_, a)| a.clone())
            .collect()
    }

    pub fn times(&self) -> Vec<Instant> {
        self.log.lock().unwrap().iter().map(|(t, _)| *t).collect()
    }
}

#[async_trait]
impl Executor for RecordingExecutor {
    async fn execute(&self, action: &Action) -> Result<ExecReport, String> {
        self.log
            .lock()
            .unwrap()
            .push((Instant::now(), action.clone()));
        Ok(ExecReport::default())
    }
}

/// Logs UI events as strings.
#[derive(Default)]
pub struct RecordingUi {
    log: Mutex<Vec<String>>,
}

impl RecordingUi {
    pub fn events(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn push(&self, s: String) {
        self.log.lock().unwrap().push(s);
    }
}

impl Ui for RecordingUi {
    fn status(&self, status: AgentStatus, detail: &str) {
        self.push(format!("status: {status:?} {detail}"));
    }
    fn assistant_text(&self, delta: &str) {
        self.push(format!("text: {delta}"));
    }
    fn action(&self, action: &Action) {
        self.push(format!("action: {}", action.describe()));
    }
    fn annotate(&self, a: &Annotation) {
        self.push(format!("annotate: {:?}", a.shape));
    }
    fn say(&self, text: &str) {
        self.push(format!("say: {text}"));
    }
    fn confirm_requested(&self, r: &ConfirmRequest) {
        self.push(format!("confirm: {} ({})", r.action, r.reason));
    }
    fn confirm_resolved(&self, approved: bool) {
        self.push(format!("confirmed: {approved}"));
    }
    fn task_finished(&self, outcome: &TaskOutcome) {
        self.push(format!("finished: {outcome:?}"));
    }
}

/// An accessibility tree that always shows the same elements.
#[derive(Default)]
pub struct FakeAccessibility {
    pub elements: Vec<UiElement>,
    pub focused: Option<UiElement>,
}

#[async_trait]
impl Accessibility for FakeAccessibility {
    async fn snapshot(&self) -> Result<Vec<UiElement>, String> {
        Ok(self.elements.clone())
    }

    async fn focused(&self) -> Option<UiElement> {
        self.focused.clone()
    }
}

/// A grounding model that always answers the same point (frame pixels) and
/// remembers what it was asked.
pub struct FakeGrounder {
    pub at: Point,
    pub asked: Mutex<Vec<String>>,
}

impl FakeGrounder {
    pub fn new(at: Point) -> Self {
        Self {
            at,
            asked: Mutex::default(),
        }
    }
}

#[async_trait]
impl Grounder for FakeGrounder {
    fn id(&self) -> String {
        "fake-grounder".into()
    }

    async fn locate(&self, _frame: &Frame, description: &str) -> Result<Point, String> {
        self.asked.lock().unwrap().push(description.to_string());
        Ok(self.at)
    }
}
