//! `swoop-bench see-click`: how long from "something is on screen" to Swoop clicking it.
//!
//! A red button appears at a random spot. The target app records, with wall-clock
//! times, when it appeared and when it was pressed, so the measurement is taken from
//! outside Swoop. Two modes:
//!
//! * **cold**: the button is already there; from submitting the instruction to the
//!   press.
//! * **reaction**: Swoop is already watching an empty screen; from the button
//!   appearing to the press. This is the "see new information → click" time
//!   OpenAI reports for Skydive.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use swoop_core::TaskTrace;
use swoop_runtime::{Mode as RunMode, Runtime, Settings};

use crate::common::{now_unix, wait_task, BenchUi, Host, Mock, Stats, TargetApp};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Cold,
    Reaction,
}

impl Mode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "cold" => Ok(Mode::Cold),
            "reaction" => Ok(Mode::Reaction),
            other => Err(format!("unknown mode {other:?} (cold or reaction)")),
        }
    }

    fn instruction(self) -> &'static str {
        match self {
            Mode::Cold => "Click the red GO button.",
            Mode::Reaction => {
                "A red GO button will appear somewhere on the screen soon. Watch the \
                 screen and click it as soon as it appears. While it is not there, \
                 wait briefly (0.1 s) and look again."
            }
        }
    }
}

/// One attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trial {
    pub i: usize,
    /// The button was pressed.
    pub ok: bool,
    /// From the instruction (cold) or the button appearing (reaction) to the press.
    pub see_click_ms: Option<f64>,
    /// The whole task, including the model saying it is done.
    pub total_ms: f64,
    pub outcome: String,
    pub turns: usize,
    pub actions: usize,
    pub misses: usize,
    pub first_action_ms: Option<f64>,
    /// Swoop's own time: capture, encoding, request building, input, the loop.
    pub overhead_ms: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub image_bytes: u64,
    pub stages: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Summary {
    pub n: usize,
    pub ok: usize,
    pub see_click_ms: Stats,
    pub total_ms: Stats,
    pub overhead_ms: Stats,
    pub first_action_ms: Stats,
    pub turns_mean: f64,
    pub input_tokens_mean: f64,
    pub output_tokens_mean: f64,
    pub image_kb_mean: f64,
    /// Median time per stage across trials.
    pub stage_p50_ms: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeeClickResult {
    pub kind: String,
    pub version: u32,
    pub unix_time: f64,
    pub host: Host,
    pub model: String,
    pub harness: String,
    pub mode: Mode,
    pub mouse_speed: f64,
    pub trials: Vec<Trial>,
    pub summary: Summary,
}

pub struct Options {
    pub trials: usize,
    pub warmup: usize,
    pub mode: Mode,
    pub mock: bool,
    pub timeout: Duration,
    pub traces: Option<PathBuf>,
    pub seed: u64,
}

fn trial_of(
    i: usize,
    trace: &TaskTrace,
    outcome: String,
    see_click_ms: Option<f64>,
    misses: usize,
) -> Trial {
    let totals = trace.stage_totals();
    let mut stages: BTreeMap<String, f64> = totals
        .iter()
        .map(|(k, v)| (k.to_string(), (v * 10.0).round() / 10.0))
        .collect();
    // Waiting for the model, as the summary line counts it: request + reply.
    let wait =
        totals.get("model").copied().unwrap_or(0.0) + totals.get("request").copied().unwrap_or(0.0);
    stages.insert("model+request".into(), (wait * 10.0).round() / 10.0);
    Trial {
        i,
        ok: see_click_ms.is_some(),
        see_click_ms: see_click_ms.map(|v| (v * 10.0).round() / 10.0),
        total_ms: trace.total_ms,
        outcome,
        turns: trace.turns.len(),
        actions: trace.actions(),
        misses,
        first_action_ms: trace.first_action_ms(),
        overhead_ms: (trace.overhead_ms() * 10.0).round() / 10.0,
        input_tokens: trace.usage.input_tokens,
        output_tokens: trace.usage.output_tokens,
        cached_tokens: trace.usage.cache_read_tokens,
        image_bytes: trace.turns.iter().map(|t| t.image_bytes).sum(),
        stages,
    }
}

pub fn summarize(trials: &[Trial]) -> Summary {
    let ok: Vec<&Trial> = trials.iter().filter(|t| t.ok).collect();
    let col = |f: &dyn Fn(&Trial) -> Option<f64>| -> Vec<f64> {
        ok.iter().filter_map(|t| f(t)).collect()
    };
    let mean = |v: Vec<f64>| {
        if v.is_empty() {
            0.0
        } else {
            v.iter().sum::<f64>() / v.len() as f64
        }
    };
    let mut stage_names: Vec<&String> = ok.iter().flat_map(|t| t.stages.keys()).collect();
    stage_names.sort();
    stage_names.dedup();
    let stage_p50_ms = stage_names
        .into_iter()
        .map(|name| {
            let v: Vec<f64> = ok
                .iter()
                .map(|t| t.stages.get(name).copied().unwrap_or(0.0))
                .collect();
            (name.clone(), Stats::of(&v).p50)
        })
        .collect();
    Summary {
        n: trials.len(),
        ok: ok.len(),
        see_click_ms: Stats::of(&col(&|t| t.see_click_ms)),
        total_ms: Stats::of(&col(&|t| Some(t.total_ms))),
        overhead_ms: Stats::of(&col(&|t| Some(t.overhead_ms))),
        first_action_ms: Stats::of(&col(&|t| t.first_action_ms)),
        turns_mean: mean(col(&|t| Some(t.turns as f64))),
        input_tokens_mean: mean(col(&|t| Some(t.input_tokens as f64))),
        output_tokens_mean: mean(col(&|t| Some(t.output_tokens as f64))),
        image_kb_mean: mean(col(&|t| Some(t.image_bytes as f64 / 1024.0))),
        stage_p50_ms,
    }
}

pub fn run(root: &Path, mut settings: Settings, opts: &Options) -> Result<SeeClickResult, String> {
    let scenario = match opts.mode {
        Mode::Cold => "see_click",
        Mode::Reaction => "reaction",
    };
    let _mock = if opts.mock {
        let mock = Mock::start(root, scenario)?;
        settings.provider = "custom".into();
        settings.base_url = Some(mock.base_url.clone());
        settings.model = Some("mock".into());
        Some(mock)
    } else {
        None
    };
    // Benchmarks measure; they never save traces unless asked.
    settings.traces = false;

    let mut app = TargetApp::start(root)?;
    let (ui, rx) = BenchUi::new();
    let rt = Runtime::start(&settings, ui, RunMode::Live)?;
    for w in &rt.warnings {
        eprintln!("note: {w}");
    }
    let harness = settings.harness().name().to_string();
    eprintln!(
        "see-click ({:?}): {} with the {harness} harness, {} trials",
        opts.mode, rt.model_id, opts.trials
    );

    let mut trials = Vec::new();
    for i in 0..(opts.warmup + opts.trials) {
        let warm = i < opts.warmup;
        let seed = opts.seed + i as u64;
        rt.handle.new_conversation();
        app.send("hide")?;
        app.expect("hidden", Duration::from_secs(5))?;
        let mut shown_at = None;
        if opts.mode == Mode::Cold {
            app.send(&format!("show {seed}"))?;
            shown_at = Some(app.expect("shown", Duration::from_secs(5))?.f64(0));
        }
        // Let the screen show the new state before starting.
        std::thread::sleep(Duration::from_millis(300));
        app.drain();
        let t0 = now_unix();
        rt.handle.submit(opts.mode.instruction());

        let mut scheduled = false;
        let mut send_err = None;
        let result = wait_task(&rx, opts.timeout, |_, name| {
            // Reaction: once Swoop is watching (its first wait), show the button
            // after a short random delay.
            if opts.mode == Mode::Reaction && !scheduled && name.starts_with("wait") {
                scheduled = true;
                let delay = 100 + (seed * 7919) % 600;
                if let Err(e) = app.send(&format!("show_after {delay} {seed}")) {
                    send_err = Some(e);
                }
            }
        });
        if let Some(e) = send_err {
            return Err(e);
        }
        let (outcome, trace) = match result {
            Ok(r) => r,
            Err(e) => {
                rt.handle.stop();
                return Err(format!("trial {i}: {e}"));
            }
        };
        std::thread::sleep(Duration::from_millis(50));
        let events = app.drain();
        if opts.mode == Mode::Reaction {
            shown_at = events.iter().find(|e| e.kind == "shown").map(|e| e.f64(0));
        }
        let click = events.iter().find(|e| e.kind == "click").map(|e| e.f64(0));
        let misses = events.iter().filter(|e| e.kind == "miss").count();
        let reference = match opts.mode {
            Mode::Cold => Some(t0),
            Mode::Reaction => shown_at,
        };
        let see_click_ms = match (click, reference) {
            (Some(c), Some(r)) => Some((c - r) * 1000.0),
            _ => None,
        };
        let trial = trial_of(i, &trace, outcome, see_click_ms, misses);
        eprintln!(
            "  {}{:>2}: {} {} · {}",
            if warm { "warm-up " } else { "trial " },
            i,
            if trial.ok { "✓" } else { "✗" },
            trial
                .see_click_ms
                .map(|v| format!("see→click {v:.0} ms"))
                .unwrap_or_else(|| format!("no click ({})", trial.outcome)),
            trace.summary_line()
        );
        if let Some(dir) = &opts.traces {
            swoop_runtime::save_trace(dir, &trace)?;
        }
        if !warm {
            trials.push(Trial {
                i: i - opts.warmup,
                ..trial
            });
        }
    }
    let summary = summarize(&trials);
    let screen = Some(app.size);
    Ok(SeeClickResult {
        kind: "see_click".into(),
        version: 1,
        unix_time: now_unix(),
        host: Host::detect(screen),
        model: rt.model_id.clone(),
        harness,
        mode: opts.mode,
        mouse_speed: settings.mouse_speed,
        trials,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trial(ok: bool, ms: f64, model: f64) -> Trial {
        Trial {
            i: 0,
            ok,
            see_click_ms: ok.then_some(ms),
            total_ms: ms + 100.0,
            outcome: "completed".into(),
            turns: 1,
            actions: 1,
            misses: 0,
            first_action_ms: Some(ms - 50.0),
            overhead_ms: 40.0,
            input_tokens: 1000,
            output_tokens: 20,
            cached_tokens: 0,
            image_bytes: 2048,
            stages: [("model".to_string(), model)].into_iter().collect(),
        }
    }

    #[test]
    fn summary_counts_only_successful_trials() {
        let s = summarize(&[
            trial(true, 300.0, 200.0),
            trial(true, 500.0, 400.0),
            trial(false, 0.0, 9999.0),
        ]);
        assert_eq!((s.n, s.ok), (3, 2));
        assert_eq!(s.see_click_ms.p50, 300.0);
        assert_eq!(s.see_click_ms.max, 500.0);
        assert_eq!(s.stage_p50_ms["model"], 200.0);
        assert_eq!(s.image_kb_mean, 2.0);
    }
}
