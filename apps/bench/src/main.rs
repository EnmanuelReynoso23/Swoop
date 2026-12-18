//! # swoop-bench
//!
//! Reproducible speed benchmarks for Swoop on a real (or virtual) X11 screen.
//!
//! ```text
//! swoop-bench micro                              # each pipeline stage on its own
//! swoop-bench see-click --mock                   # see → click, Swoop's own floor
//! swoop-bench see-click --mock --harness naive   # the same with a classic loop
//! swoop-bench see-click --mode reaction          # new thing on screen → click
//! swoop-bench tasks --self-test                  # check the task checkers
//! swoop-bench tasks                              # SwoopBench-Linux with your model
//! swoop-bench ground --mock                      # how well a grounder finds things
//! swoop-bench report bench/results/*.json        # Markdown tables
//! swoop-bench compare bench/baseline.json new.json
//! ```
//!
//! The model comes from Swoop's normal settings (`SWOOP_PROVIDER`, `SWOOP_MODEL`...).
//! The benchmarks move the real mouse: run them on a virtual display (see
//! `bench/run.sh`) or leave the computer alone while they run.

mod common;
mod ground;
mod micro;
mod report;
mod see_click;
mod tasks;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use swoop_runtime::Settings;

#[derive(Parser)]
#[command(name = "swoop-bench", version, about = "Speed benchmarks for Swoop")]
struct Cli {
    /// The Swoop repository (to find the helper apps). Defaults to this checkout.
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Time each stage of the pipeline: capture, settle detection, encoding, input.
    Micro {
        #[arg(long, default_value_t = 30)]
        frames: usize,
        #[arg(long, default_value_t = 20)]
        clicks: usize,
        /// Skip the benches that move the mouse and type.
        #[arg(long)]
        no_input: bool,
        /// X server key gaps (ms) to time clicking and typing with, e.g.
        /// `12,2,0`. Defaults to Swoop's own setting.
        #[arg(long, value_delimiter = ',')]
        key_gaps: Vec<u32>,
        /// Also time the accessibility tree (AT-SPI): needs a session bus and
        /// GTK 3 for Python (`bench/run.sh` starts the bus).
        #[arg(long)]
        a11y: bool,
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
    /// How often a grounding model points inside the element it was asked for,
    /// with the truth read from the accessibility tree. See docs/grounder.md.
    Ground {
        /// Ask the simulated grounder: checks the benchmark itself.
        #[arg(long)]
        mock: bool,
        /// Ask Swoop's main model instead of the grounding model (it must speak
        /// the OpenAI API: Gemini, OpenAI, OpenRouter, Ollama...).
        #[arg(long)]
        main_model: bool,
        /// How many times to ask for each element.
        #[arg(long, default_value_t = 1)]
        rounds: usize,
        /// Width of the screenshot, as Swoop sends it.
        #[arg(long, default_value_t = 1280)]
        width: u32,
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
    /// Time from a button being on screen to Swoop clicking it.
    SeeClick {
        #[arg(long, default_value_t = 30)]
        trials: usize,
        /// Untimed trials first (connection set-up, caches).
        #[arg(long, default_value_t = 1)]
        warmup: usize,
        /// cold (from the instruction) or reaction (from the button appearing).
        #[arg(long, default_value = "cold")]
        mode: String,
        /// Use the simulated model: measures Swoop's own floor.
        #[arg(long)]
        mock: bool,
        /// swoop, or naive: a classic loop with the same model, to compare.
        /// `swoop,naive` runs both, taking turns trial by trial, and writes one
        /// file for each (`-o r.json` gives r-swoop.json and r-naive.json).
        #[arg(long)]
        harness: Option<String>,
        /// Pointer speed in px/s (0 = jump). Defaults to your setting.
        #[arg(long)]
        mouse_speed: Option<f64>,
        #[arg(long, default_value_t = 120)]
        timeout_s: u64,
        /// Save each trial's full trace in this folder.
        #[arg(long)]
        traces: Option<PathBuf>,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Pause between trials in ms, to stay under a provider's rate limit
        /// (free tiers allow a few requests a minute).
        #[arg(long, default_value_t = 0)]
        pause_ms: u64,
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
    /// SwoopBench-Linux: real tasks in real apps, checked automatically.
    Tasks {
        /// Only tasks whose id contains this.
        #[arg(long)]
        filter: Option<String>,
        /// Check every task's set-up and checker with its scripted solution
        /// instead of a model.
        #[arg(long)]
        self_test: bool,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        traces: Option<PathBuf>,
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
    /// Turn result files into Markdown tables.
    Report {
        files: Vec<PathBuf>,
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
    /// Fail if Swoop's own time got slower than a baseline see-click result.
    Compare {
        baseline: PathBuf,
        result: PathBuf,
        /// Allowed slowdown of the p50 overhead, in percent.
        #[arg(long, default_value_t = 25.0)]
        max_regression: f64,
        /// Extra milliseconds allowed on top, for noisy machines.
        #[arg(long, default_value_t = 15.0)]
        slack_ms: f64,
    },
}

fn settings(harness: &Option<String>, mouse_speed: Option<f64>) -> Result<Settings, String> {
    let mut s = Settings::load()?;
    if let Some(h) = harness {
        if !matches!(h.as_str(), "swoop" | "naive") {
            return Err(format!("unknown harness {h:?} (swoop or naive)"));
        }
        s.harness = h.clone();
    }
    if let Some(v) = mouse_speed {
        s.mouse_speed = v;
    }
    Ok(s)
}

fn save_or_print(out: &Option<PathBuf>, value: &impl serde::Serialize) -> Result<(), String> {
    match out {
        Some(path) => {
            common::write_json(path, value)?;
            eprintln!("wrote {}", path.display());
        }
        None => println!(
            "{}",
            serde_json::to_string_pretty(value).map_err(|e| e.to_string())?
        ),
    }
    Ok(())
}

fn run(cli: Cli) -> Result<(), String> {
    let root = common::repo_root(cli.root.as_deref());
    match cli.cmd {
        Cmd::Micro {
            frames,
            clicks,
            no_input,
            key_gaps,
            a11y,
            out,
        } => {
            let r = micro::run(
                &root,
                &micro::MicroOptions {
                    frames,
                    clicks,
                    no_input,
                    key_gaps,
                    a11y,
                },
            )?;
            eprint!("{}", report::micro_table(&r));
            save_or_print(&out, &r)
        }
        Cmd::SeeClick {
            trials,
            warmup,
            mode,
            mock,
            harness,
            mouse_speed,
            timeout_s,
            traces,
            seed,
            pause_ms,
            out,
        } => {
            // "swoop,naive": both loops, taking turns trial by trial.
            let harnesses: Vec<String> = harness
                .as_deref()
                .unwrap_or("")
                .split(',')
                .map(|h| h.trim().to_string())
                .filter(|h| !h.is_empty())
                .collect();
            for h in &harnesses {
                if !matches!(h.as_str(), "swoop" | "naive") {
                    return Err(format!("unknown harness {h:?} (swoop or naive)"));
                }
            }
            let s = settings(&None, mouse_speed)?;
            let harnesses = if harnesses.is_empty() {
                vec![s.harness.clone()]
            } else {
                harnesses
            };
            let results = see_click::run(
                &root,
                s,
                &harnesses,
                &see_click::Options {
                    trials,
                    warmup,
                    mode: see_click::Mode::parse(&mode)?,
                    mock,
                    timeout: Duration::from_secs(timeout_s),
                    traces,
                    seed,
                    pause: Duration::from_millis(pause_ms),
                },
            )?;
            eprint!(
                "{}",
                report::see_click_table(&results.iter().collect::<Vec<_>>())
            );
            if results.len() == 1 {
                return save_or_print(&out, &results[0]);
            }
            for r in &results {
                // One file per loop: results.json -> results-swoop.json, ...
                let out = out.as_ref().map(|p| {
                    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
                    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy()));
                    p.with_file_name(format!("{stem}-{}{}", r.harness, ext.unwrap_or_default()))
                });
                save_or_print(&out, r)?;
            }
            Ok(())
        }
        Cmd::Tasks {
            filter,
            self_test,
            harness,
            traces,
            out,
        } => {
            let s = settings(&harness, None)?;
            let r = tasks::run(
                &root,
                s,
                &tasks::Options {
                    filter,
                    self_test,
                    traces,
                },
            )?;
            eprint!("{}", report::tasks_table(&r));
            let failed = r.summary.n - r.summary.ok;
            save_or_print(&out, &r)?;
            if self_test && failed > 0 {
                return Err(format!("{failed} task(s) failed their self-test"));
            }
            Ok(())
        }
        Cmd::Ground {
            mock,
            main_model,
            rounds,
            width,
            out,
        } => {
            let s = Settings::load()?;
            let spec = if main_model {
                Some(s.provider_spec())
            } else {
                s.grounder_spec()
            };
            let r = ground::run(
                &root,
                &ground::Options {
                    mock,
                    spec,
                    rounds,
                    width,
                },
            )?;
            eprint!("{}", report::ground_table(&[&r]));
            save_or_print(&out, &r)
        }
        Cmd::Report { files, out } => {
            let md = report::from_files(&files)?;
            match out {
                Some(p) => std::fs::write(&p, md).map_err(|e| format!("{}: {e}", p.display())),
                None => {
                    print!("{md}");
                    Ok(())
                }
            }
        }
        Cmd::Compare {
            baseline,
            result,
            max_regression,
            slack_ms,
        } => report::compare(&baseline, &result, max_regression, slack_ms),
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    // The benchmarks drive Swoop from this thread and block on its reports, so they
    // run next to the Tokio workers rather than on one.
    let _guard = rt.enter();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
