//! Timing traces: where every millisecond of a task goes.
//!
//! The agent records a [`TaskTrace`] for each task: a flat list of [`Span`]s on
//! one timeline (capture, request, model, pointer, input, settle…), a summary
//! per model turn, token usage and image bytes. It powers the one-line summary
//! in the CLI, the Speed tab in the app, `swoop-bench`, and Perfetto exports.
//!
//! Traces never contain screenshots, and typed text is reduced to its length.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::action::Action;

/// Token counts reported by the provider for one request (or summed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Prompt tokens, including cached ones.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Prompt tokens served from the provider's cache.
    pub cache_read_tokens: u64,
    /// Prompt tokens written to the provider's cache.
    pub cache_write_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
    }

    /// Keep the larger of each counter. Providers report cumulative usage in
    /// several events per request; this merges them without double counting.
    pub fn merge_max(&mut self, other: &Usage) {
        self.input_tokens = self.input_tokens.max(other.input_tokens);
        self.output_tokens = self.output_tokens.max(other.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.max(other.cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.max(other.cache_write_tokens);
    }

    pub fn total(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }
}

/// How the request went out, reported by the provider as the first stream event.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RequestStats {
    /// Building and serializing the request body (base64 images included).
    pub build: Duration,
    /// From sending the request to receiving the response headers: connection,
    /// upload and the server accepting the request.
    pub headers: Duration,
    pub body_bytes: u64,
    /// Screenshots included in this request and their JPEG size.
    pub images: u32,
    pub image_bytes: u64,
    /// Attempts the provider refused as busy (429, 5xx) before this one, and the
    /// time they and the waits between them took (included in `headers`).
    pub retries: u32,
    pub retry_wait: Duration,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

/// Prices in US dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    /// Cached prompt tokens; defaults to the input price when unknown.
    pub cache_read: Option<f64>,
}

impl Pricing {
    pub fn cost(&self, u: &Usage) -> f64 {
        let cached = u.cache_read_tokens.min(u.input_tokens);
        let fresh = u.input_tokens - cached;
        (fresh as f64 * self.input
            + cached as f64 * self.cache_read.unwrap_or(self.input)
            + u.output_tokens as f64 * self.output)
            / 1_000_000.0
    }
}

/// What a span of time was spent on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Capturing and encoding a screenshot (first frame of a task).
    Capture,
    /// Waiting for the screen to stop changing after actions.
    Settle,
    /// Building the request and waiting for the response headers.
    Request,
    /// Waiting for the model to generate (between stream events).
    Model,
    /// Moving the pointer to the target (the visible glide).
    Pointer,
    /// Clicks, keys, typing and scrolling.
    Input,
    /// A `wait` the model asked for.
    Wait,
    /// Waiting for the person to approve a sensitive action.
    Confirm,
    /// The person took over the mouse.
    Paused,
    /// Reading the active window's elements, past the capture it runs alongside.
    A11y,
    /// Asking the grounding model where a described target is.
    Ground,
}

impl Stage {
    pub const ALL: [Stage; 11] = [
        Stage::Capture,
        Stage::Settle,
        Stage::Request,
        Stage::Model,
        Stage::Pointer,
        Stage::Input,
        Stage::Wait,
        Stage::Confirm,
        Stage::Paused,
        Stage::A11y,
        Stage::Ground,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Stage::Capture => "capture",
            Stage::Settle => "settle",
            Stage::Request => "request",
            Stage::Model => "model",
            Stage::Pointer => "pointer",
            Stage::Input => "input",
            Stage::Wait => "wait",
            Stage::Confirm => "confirm",
            Stage::Paused => "paused",
            Stage::A11y => "a11y",
            Stage::Ground => "ground",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Span {
    pub stage: Stage,
    /// Milliseconds since the task started.
    pub start_ms: f64,
    pub dur_ms: f64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// The model turn this span belongs to (0-based).
    pub turn: u32,
}

/// The screenshot that went into a turn's request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameInfo {
    /// Time the agent waited for it (fresh capture, or settle after actions).
    pub wait_ms: f64,
    /// Raw screen grab and JPEG encode inside that wait.
    pub grab_ms: f64,
    pub encode_ms: f64,
    pub width: u32,
    pub height: u32,
    pub image_bytes: u64,
    /// `fresh` or `settle`.
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallTrace {
    pub name: String,
    /// When its arguments were complete, in ms since the turn's request started.
    pub ready_ms: f64,
    /// Time spent handling it (safety, confirmation, pointer, input).
    pub handle_ms: f64,
    pub ok: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnTrace {
    pub index: u32,
    /// When this turn's observation (screenshot) started, in ms since the task started.
    pub start_ms: f64,
    /// When the model request started, in ms since the task started.
    pub request_start_ms: f64,
    pub frame: FrameInfo,
    pub build_ms: f64,
    pub headers_ms: f64,
    pub body_bytes: u64,
    pub images: u32,
    pub image_bytes: u64,
    /// Requests the provider refused as busy before one went through, and the time
    /// lost to them (part of `headers_ms`).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub retries: u32,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub retry_wait_ms: f64,
    /// Request start → first text or tool-call event (time to first token).
    pub ttft_ms: Option<f64>,
    /// Request start → first complete tool call.
    pub first_call_ms: Option<f64>,
    /// Request start → end of the stream.
    pub stream_ms: f64,
    pub usage: Usage,
    pub calls: Vec<CallTrace>,
}

/// Everything measured about one task.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskTrace {
    pub version: u32,
    pub id: String,
    pub started_unix_ms: u64,
    pub model: String,
    /// Length of the instruction; the text itself is never stored.
    pub instruction_chars: usize,
    pub outcome: String,
    pub total_ms: f64,
    pub turns: Vec<TurnTrace>,
    pub spans: Vec<Span>,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
}

pub const TRACE_VERSION: u32 = 1;

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

impl TaskTrace {
    /// Tool calls that did something (`done` only ends the task).
    pub fn actions(&self) -> usize {
        self.turns
            .iter()
            .flat_map(|t| &t.calls)
            .filter(|c| c.name != "done")
            .count()
    }

    /// From the start of the task to the moment the first action was ready to run
    /// (its arguments complete): how fast Swoop goes from "see" to "act".
    pub fn first_action_ms(&self) -> Option<f64> {
        self.turns.iter().find_map(|t| {
            t.calls
                .iter()
                .find(|c| c.name != "done")
                .map(|c| t.request_start_ms + c.ready_ms)
        })
    }

    /// Total milliseconds per stage, plus `other` for time no stage covers
    /// (Swoop's own bookkeeping between stages).
    pub fn stage_totals(&self) -> BTreeMap<&'static str, f64> {
        let mut out: BTreeMap<&'static str, f64> = BTreeMap::new();
        for s in &self.spans {
            *out.entry(s.stage.name()).or_default() += s.dur_ms;
        }
        let covered: f64 = out.values().sum();
        out.insert("other", (self.total_ms - covered).max(0.0));
        out
    }

    /// Time that is Swoop's own doing: everything except waiting for the model,
    /// the apps (settle), the person (confirm, takeover) and deliberate waits or
    /// pointer animation.
    pub fn overhead_ms(&self) -> f64 {
        let t = self.stage_totals();
        let get = |k: &str| t.get(k).copied().unwrap_or(0.0);
        let build: f64 = self.turns.iter().map(|t| t.build_ms).sum();
        get("capture") + get("a11y") + get("input") + get("other") + build
    }

    /// One line for the end of a task, e.g.
    /// `3.2 s · 2 turns · 5 actions · model 2.1 s · settle 0.6 s · 4.1k tokens · $0.0031`.
    pub fn summary_line(&self) -> String {
        let t = self.stage_totals();
        let get = |k: &str| t.get(k).copied().unwrap_or(0.0);
        let mut s = format!(
            "{} · {} turn{} · {} action{} · model {}",
            secs(self.total_ms),
            self.turns.len(),
            plural(self.turns.len()),
            self.actions(),
            plural(self.actions()),
            secs(get("model") + get("request")),
        );
        for (k, label) in [
            ("settle", "settle"),
            ("pointer", "pointer"),
            ("confirm", "confirm"),
        ] {
            if get(k) >= 50.0 {
                let _ = write!(s, " · {label} {}", secs(get(k)));
            }
        }
        let _ = write!(s, " · Swoop {}", secs(self.overhead_ms()));
        let retries: u32 = self.turns.iter().map(|t| t.retries).sum();
        if retries > 0 {
            let wait: f64 = self.turns.iter().map(|t| t.retry_wait_ms).sum();
            let _ = write!(
                s,
                " · provider busy: {retries} retr{} ({} of the model time)",
                if retries == 1 { "y" } else { "ies" },
                secs(wait)
            );
        }
        if self.usage.total() > 0 {
            let _ = write!(s, " · {} tokens", tokens(self.usage.total()));
        }
        if let Some(c) = self.cost_usd {
            let _ = write!(s, " · ${c:.4}");
        }
        s
    }

    /// A per-turn table for `--timings`.
    pub fn table(&self) -> String {
        let mut s = String::from(
            "turn  frame  build  headers  ttft  1st-call  stream  calls  in-tok  out-tok  img-KB\n",
        );
        for t in &self.turns {
            let _ = writeln!(
                s,
                "{:>4}  {:>5}  {:>5}  {:>7}  {:>4}  {:>8}  {:>6}  {:>5}  {:>6}  {:>7}  {:>6}",
                t.index + 1,
                ms_str(t.frame.wait_ms),
                ms_str(t.build_ms),
                ms_str(t.headers_ms),
                t.ttft_ms.map(ms_str).unwrap_or_else(|| "-".into()),
                t.first_call_ms.map(ms_str).unwrap_or_else(|| "-".into()),
                ms_str(t.stream_ms),
                t.calls.len(),
                t.usage.input_tokens,
                t.usage.output_tokens,
                t.image_bytes / 1024,
            );
        }
        let totals = self.stage_totals();
        let parts: Vec<String> = totals
            .iter()
            .filter(|(_, v)| **v >= 0.5)
            .map(|(k, v)| format!("{k} {}", ms_str(*v)))
            .collect();
        let _ = writeln!(s, "stages (ms): {}", parts.join(" · "));
        s
    }

    /// Chrome trace-event JSON. Open it at <https://ui.perfetto.dev> or `chrome://tracing`.
    pub fn to_chrome_trace(&self) -> Value {
        let mut events = vec![json!({
            "name": "process_name", "ph": "M", "pid": 1,
            "args": {"name": format!("Swoop task {} ({})", self.id, self.model)}
        })];
        let lane = |stage: Stage| -> u32 {
            match stage {
                Stage::Capture | Stage::Settle | Stage::A11y => 1,
                Stage::Request | Stage::Model | Stage::Ground => 2,
                Stage::Pointer | Stage::Input | Stage::Wait => 3,
                Stage::Confirm | Stage::Paused => 4,
            }
        };
        for (tid, name) in [(1, "screen"), (2, "model"), (3, "input"), (4, "person")] {
            events.push(json!({"name": "thread_name", "ph": "M", "pid": 1, "tid": tid, "args": {"name": name}}));
        }
        events.push(json!({
            "name": "task", "cat": "task", "ph": "X", "pid": 1, "tid": 0,
            "ts": 0, "dur": self.total_ms * 1000.0,
            "args": {"outcome": self.outcome, "turns": self.turns.len()}
        }));
        for s in &self.spans {
            let name = if s.label.is_empty() {
                s.stage.name().to_string()
            } else {
                format!("{}: {}", s.stage.name(), s.label)
            };
            events.push(json!({
                "name": name, "cat": s.stage.name(), "ph": "X", "pid": 1, "tid": lane(s.stage),
                "ts": s.start_ms * 1000.0, "dur": s.dur_ms * 1000.0, "args": {"turn": s.turn + 1}
            }));
        }
        for t in &self.turns {
            for c in &t.calls {
                let ready = t.request_start_ms + c.ready_ms;
                events.push(json!({
                    "name": format!("ready: {}", c.name), "ph": "i", "s": "t", "pid": 1, "tid": 2,
                    "ts": ready * 1000.0
                }));
            }
        }
        json!({"traceEvents": events, "displayTimeUnit": "ms"})
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

fn secs(ms: f64) -> String {
    if ms < 1000.0 {
        format!("{ms:.0} ms")
    } else {
        format!("{:.1} s", ms / 1000.0)
    }
}

fn ms_str(v: f64) -> String {
    format!("{v:.0}")
}

fn tokens(n: u64) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

/// A label for an action that never includes typed text.
pub fn action_label(action: &Action) -> String {
    match action {
        Action::TypeText { text, .. } => format!("type {} chars", text.chars().count()),
        other => other.describe(),
    }
}

/// Builds a [`TaskTrace`] while the agent runs.
pub struct Recorder {
    t0: Instant,
    trace: TaskTrace,
    turn: u32,
}

impl Recorder {
    pub fn start(model: String, instruction_chars: usize) -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            t0: Instant::now(),
            trace: TaskTrace {
                version: TRACE_VERSION,
                id: format!("{:x}", now.as_millis()),
                started_unix_ms: now.as_millis() as u64,
                model,
                instruction_chars,
                ..Default::default()
            },
            turn: 0,
        }
    }

    pub fn since_start(&self, at: Instant) -> f64 {
        ms(at.saturating_duration_since(self.t0))
    }

    pub fn span(&mut self, stage: Stage, start: Instant, end: Instant, label: impl Into<String>) {
        let dur = end.saturating_duration_since(start);
        let label = label.into();
        // Empty, unlabeled spans carry no information.
        if dur.is_zero() && label.is_empty() {
            return;
        }
        self.trace.spans.push(Span {
            stage,
            start_ms: self.since_start(start),
            dur_ms: ms(dur),
            label,
            turn: self.turn,
        });
    }

    /// Start a new model turn whose observation (screenshot) began at `observe_start`.
    pub fn begin_turn(&mut self, observe_start: Instant, frame: FrameInfo) {
        let index = self.trace.turns.len() as u32;
        self.turn = index;
        self.trace.turns.push(TurnTrace {
            index,
            start_ms: self.since_start(observe_start),
            frame,
            ..Default::default()
        });
    }

    pub fn turn_mut(&mut self) -> Option<&mut TurnTrace> {
        self.trace.turns.last_mut()
    }

    pub fn finish(mut self, outcome: String, pricing: Option<Pricing>) -> TaskTrace {
        self.trace.total_ms = ms(self.t0.elapsed());
        self.trace.outcome = outcome;
        let mut usage = Usage::default();
        for t in &self.trace.turns {
            usage.add(&t.usage);
        }
        self.trace.usage = usage;
        self.trace.cost_usd = pricing
            .filter(|_| usage.total() > 0)
            .map(|p| p.cost(&usage));
        self.trace
    }
}

/// Frame details for a trace, from a captured frame and how long the agent waited.
pub fn frame_info(frame: &crate::geometry::Frame, waited: Duration, kind: &str) -> FrameInfo {
    FrameInfo {
        wait_ms: ms(waited),
        grab_ms: ms(frame.timing.grab),
        encode_ms: ms(frame.timing.encode),
        width: frame.width,
        height: frame.height,
        image_bytes: frame.image.len() as u64,
        kind: kind.to_string(),
    }
}

/// Percentile (0–100) of a set of samples, by nearest rank. `None` when empty.
pub fn percentile(samples: &[f64], p: f64) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let mut v: Vec<f64> = samples.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let rank = ((p / 100.0) * v.len() as f64).ceil().max(1.0) as usize;
    Some(v[rank.min(v.len()) - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace() -> TaskTrace {
        let mut r = Recorder::start("test/model".into(), 12);
        let t0 = r.t0;
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        r.begin_turn(at(0), FrameInfo::default());
        r.span(Stage::Capture, at(0), at(20), "");
        r.span(Stage::Request, at(20), at(120), "");
        r.span(Stage::Model, at(120), at(900), "");
        r.span(Stage::Pointer, at(900), at(1000), "click (1, 2)");
        r.span(Stage::Input, at(1000), at(1010), "click (1, 2)");
        r.span(Stage::Settle, at(1010), at(1300), "");
        if let Some(t) = r.turn_mut() {
            t.build_ms = 5.0;
            t.usage = Usage {
                input_tokens: 2000,
                output_tokens: 100,
                cache_read_tokens: 1000,
                cache_write_tokens: 0,
            };
            t.calls.push(CallTrace {
                name: "click".into(),
                ready_ms: 700.0,
                handle_ms: 110.0,
                ok: true,
            });
        }
        let mut t = r.finish(
            "completed".into(),
            Some(Pricing {
                input: 1.0,
                output: 4.0,
                cache_read: Some(0.1),
            }),
        );
        t.total_ms = 1400.0;
        t
    }

    #[test]
    fn totals_cover_the_whole_task() {
        let t = trace();
        let totals = t.stage_totals();
        assert_eq!(totals["model"], 780.0);
        assert_eq!(totals["other"], 100.0);
        let sum: f64 = totals.values().sum();
        assert!((sum - t.total_ms).abs() < 1e-6);
        // capture 20 + input 10 + other 100 + build 5
        assert!((t.overhead_ms() - 135.0).abs() < 1e-6);
    }

    #[test]
    fn cost_counts_cached_tokens_at_their_price() {
        let t = trace();
        // 1000 fresh × $1 + 1000 cached × $0.1 + 100 out × $4, per million.
        let expected = (1000.0 + 100.0 + 400.0) / 1_000_000.0;
        assert!((t.cost_usd.unwrap() - expected).abs() < 1e-12);
    }

    #[test]
    fn summary_and_exports() {
        let t = trace();
        let line = t.summary_line();
        assert!(
            line.starts_with("1.4 s · 1 turn · 1 action · model 880 ms"),
            "{line}"
        );
        assert!(line.contains("settle 290 ms"), "{line}");
        assert!(line.contains("2.1k tokens"), "{line}");
        let chrome = t.to_chrome_trace();
        let events = chrome["traceEvents"].as_array().unwrap();
        assert!(events.iter().any(|e| e["name"] == "pointer: click (1, 2)"));
        assert!(t.table().contains("stages (ms):"));
        let json = serde_json::to_string(&t).unwrap();
        let back: TaskTrace = serde_json::from_str(&json).unwrap();
        assert_eq!(back, t);
    }

    #[test]
    fn labels_never_contain_typed_text() {
        let a = Action::TypeText {
            text: "my secret".into(),
            sensitive: true,
            paced: false,
        };
        assert_eq!(action_label(&a), "type 9 chars");
    }

    #[test]
    fn percentiles() {
        let v = [5.0, 1.0, 3.0, 2.0, 4.0];
        assert_eq!(percentile(&v, 50.0), Some(3.0));
        assert_eq!(percentile(&v, 95.0), Some(5.0));
        assert_eq!(percentile(&v, 0.0), Some(1.0));
        assert_eq!(percentile(&[], 50.0), None);
    }
}
