//! `swoop`: the command-line front end.
//!
//! ```text
//! swoop "open the calculator and compute 12*34"   # one task
//! swoop                                            # interactive: type instructions, any time
//! swoop --dry-run "..."                            # see the real screen, but don't touch it
//! swoop --timings "..."                            # where every millisecond went
//! swoop trace [file] [--chrome out.json]           # read a saved trace (Perfetto export)
//! swoop doctor | providers | login openrouter | key anthropic | config
//! ```

mod ui;

use std::io::BufRead;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use swoop_core::{CoordMode, TaskOutcome};
use swoop_runtime::{doctor, Mode, Runtime, Settings};
use tokio::sync::mpsc;

use crate::ui::{paint, TerminalUi, TraceOptions, BOLD, DIM, GREEN, RED, YELLOW};

#[derive(Parser)]
#[command(
    name = "swoop",
    version,
    about = "Tell your computer what to do, and watch it happen."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,

    /// The task. Omit it for interactive mode.
    task: Vec<String>,

    /// Model provider: anthropic, openai, gemini, openrouter, ollama, lmstudio, vllm, custom.
    #[arg(long, short = 'p')]
    provider: Option<String>,
    /// Model name (defaults depend on the provider).
    #[arg(long, short = 'm')]
    model: Option<String>,
    /// Base URL for OpenAI-compatible servers.
    #[arg(long)]
    base_url: Option<String>,
    /// Watch the real screen but don't move the mouse or type.
    #[arg(long)]
    dry_run: bool,
    /// Pointer speed in px/s (0 = instant).
    #[arg(long)]
    speed: Option<f64>,
    /// "countdown" (default) or "ask" for sensitive actions.
    #[arg(long)]
    confirm: Option<String>,
    /// "standard" (default) or "strict".
    #[arg(long)]
    safety: Option<String>,
    /// Reply language, e.g. "es".
    #[arg(long)]
    language: Option<String>,
    /// Monitor index (default: primary).
    #[arg(long)]
    monitor: Option<usize>,
    /// Coordinate system: "pixels" or "normalized1000" (normally automatic).
    #[arg(long)]
    coords: Option<String>,
    /// Maximum steps per task.
    #[arg(long)]
    max_steps: Option<u32>,
    /// After each task, print a per-turn timing table.
    #[arg(long)]
    timings: bool,
    /// Save a timing trace of each task (see `swoop trace`).
    #[arg(long)]
    trace: bool,
    /// Verbose logs.
    #[arg(long, short = 'v')]
    verbose: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Check screen capture, input, permissions and the model.
    Doctor,
    /// List supported providers.
    Providers,
    /// Sign in with your account (OAuth). Supported: openrouter.
    Login { provider: String },
    /// Save an API key in the system keychain.
    Key { provider: String },
    /// Show the config file location and current settings.
    Config,
    /// Serve Swoop's screen and input as MCP tools over stdio, for Claude Code,
    /// Claude Desktop or another MCP client: `claude mcp add swoop -- swoop mcp`.
    Mcp,
    /// Show a saved timing trace (the newest one by default).
    Trace {
        /// A trace file; defaults to the newest in the traces folder.
        file: Option<std::path::PathBuf>,
        /// Write it in Chrome trace format, to open at ui.perfetto.dev.
        #[arg(long, value_name = "OUT")]
        chrome: Option<std::path::PathBuf>,
    },
}

fn settings_from(cli: &Cli) -> Result<Settings, String> {
    let mut s = Settings::load()?;
    if let Some(v) = &cli.provider {
        s.provider = v.clone();
    }
    if let Some(v) = &cli.model {
        s.model = Some(v.clone());
    }
    if let Some(v) = &cli.base_url {
        s.base_url = Some(v.clone());
    }
    if let Some(v) = cli.speed {
        s.mouse_speed = v;
    }
    if let Some(v) = &cli.confirm {
        s.confirm = v.clone();
    }
    if let Some(v) = &cli.safety {
        s.safety = v.clone();
    }
    if let Some(v) = &cli.language {
        s.language = Some(v.clone());
    }
    if let Some(v) = cli.monitor {
        s.monitor = Some(v);
    }
    if let Some(v) = cli.max_steps {
        s.max_steps = v;
    }
    if cli.trace {
        s.traces = true;
    }
    if let Some(v) = &cli.coords {
        s.coord_mode = Some(match v.to_ascii_lowercase().as_str() {
            "pixels" | "px" => CoordMode::Pixels,
            "normalized1000" | "normalized" | "norm" => CoordMode::Normalized1000,
            other => return Err(format!("unknown coordinate system {other:?}")),
        });
    }
    Ok(s)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(if cli.verbose {
            "swoop=debug,info"
        } else {
            "warn"
        })
        .with_writer(std::io::stderr)
        .init();

    let settings = match settings_from(&cli) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{}", paint(RED, &format!("error: {e}")));
            return ExitCode::FAILURE;
        }
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async move {
        match cli.command {
            Some(Cmd::Doctor) => cmd_doctor(&settings),
            Some(Cmd::Providers) => cmd_providers(),
            Some(Cmd::Login { provider }) => cmd_login(&provider).await,
            Some(Cmd::Key { provider }) => cmd_key(&provider),
            Some(Cmd::Config) => cmd_config(&settings),
            Some(Cmd::Trace { file, chrome }) => cmd_trace(file, chrome),
            Some(Cmd::Mcp) => match swoop_runtime::mcp::serve(&settings).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("swoop mcp: {e}");
                    ExitCode::FAILURE
                }
            },
            None => {
                let task = cli.task.join(" ");
                let mode = if cli.dry_run {
                    Mode::DryRun
                } else {
                    Mode::Live
                };
                let traces = TraceOptions {
                    table: cli.timings,
                    dir: settings.trace_dir(),
                };
                run(
                    settings,
                    mode,
                    traces,
                    (!task.trim().is_empty()).then_some(task),
                )
                .await
            }
        }
    })
}

fn cmd_doctor(settings: &Settings) -> ExitCode {
    println!("{}", paint(BOLD, "Swoop doctor"));
    let mut all_ok = true;
    for c in doctor(settings) {
        all_ok &= c.ok;
        let mark = if c.ok {
            paint(GREEN, "✓")
        } else {
            paint(RED, "✗")
        };
        println!("  {mark} {:<20} {}", c.name, c.detail);
    }
    if all_ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn cmd_providers() -> ExitCode {
    println!("{}", paint(BOLD, "Providers"));
    for p in swoop_providers::PRESETS {
        let model = p.default_model.unwrap_or("(set --model)");
        let auth = if p.oauth {
            "sign in or API key"
        } else if p.needs_key {
            "API key"
        } else {
            "no key needed"
        };
        let ready = if swoop_providers::resolve_key(p, None).is_some() || !p.needs_key {
            paint(GREEN, "ready")
        } else {
            paint(DIM, "not set up")
        };
        println!(
            "  {:<11} {:<48} {:<22} {:<18} {ready}",
            p.id, p.label, model, auth
        );
    }
    ExitCode::SUCCESS
}

async fn cmd_login(provider: &str) -> ExitCode {
    if !provider.eq_ignore_ascii_case("openrouter") {
        eprintln!(
            "Sign-in is available for: openrouter (one login for Claude, GPT, Gemini and more).\n\
             For {provider}, save an API key with `swoop key {provider}`."
        );
        return ExitCode::FAILURE;
    }
    println!("Opening your browser to sign in to OpenRouter…");
    let result = swoop_providers::auth::openrouter_login(|url| {
        if open::that(url).is_err() {
            println!("Open this link to continue:\n  {url}");
        }
        Ok(())
    })
    .await;
    match result {
        Ok(key) => {
            match swoop_providers::auth::store_key("openrouter", &key) {
                Ok(()) => {
                    println!(
                        "{} Signed in. Your key is saved in the system keychain.",
                        paint(GREEN, "✓")
                    );
                    println!("Pick a model, for example:\n  swoop -p openrouter -m google/gemini-3.8-flash");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{} {e}", paint(YELLOW, "!"));
                    eprintln!("Set it in your environment instead: OPENROUTER_API_KEY=<the key from openrouter.ai/keys>");
                    ExitCode::FAILURE
                }
            }
        }
        Err(e) => {
            eprintln!("{}", paint(RED, &format!("sign-in failed: {e}")));
            ExitCode::FAILURE
        }
    }
}

fn cmd_key(provider: &str) -> ExitCode {
    let Some(p) = swoop_providers::preset(provider) else {
        eprintln!("unknown provider {provider:?}");
        return ExitCode::FAILURE;
    };
    if let Some(url) = p.key_url {
        println!("Get a key at {url}");
    }
    let key = match rpassword::prompt_password(format!("Paste your {} API key (hidden): ", p.label))
    {
        Ok(k) if !k.trim().is_empty() => k.trim().to_string(),
        _ => {
            eprintln!("no key entered");
            return ExitCode::FAILURE;
        }
    };
    match swoop_providers::auth::store_key(p.id, &key) {
        Ok(()) => {
            println!("{} Saved in the system keychain.", paint(GREEN, "✓"));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint(RED, "✗"));
            if let Some(env) = p.key_env.first() {
                eprintln!("Set {env} in your environment instead.");
            }
            ExitCode::FAILURE
        }
    }
}

fn newest_trace() -> Result<std::path::PathBuf, String> {
    let dir = swoop_runtime::traces_dir().ok_or("no data directory on this system")?;
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .map_err(|_| {
            format!(
                "no traces yet in {}. Run a task with --trace, or set traces = true in the config.",
                dir.display()
            )
        })?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    files
        .pop()
        .ok_or_else(|| format!("no traces yet in {}", dir.display()))
}

fn cmd_trace(file: Option<std::path::PathBuf>, chrome: Option<std::path::PathBuf>) -> ExitCode {
    let result = (|| -> Result<(), String> {
        let path = match file {
            Some(f) => f,
            None => newest_trace()?,
        };
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let trace: swoop_core::TaskTrace =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("{} {}", paint(DIM, "trace:"), path.display());
        println!(
            "{} · {} · {}",
            trace.model,
            trace.outcome,
            trace.summary_line()
        );
        print!("{}", trace.table());
        if let Some(out) = chrome {
            let json = serde_json::to_vec(&trace.to_chrome_trace()).map_err(|e| e.to_string())?;
            std::fs::write(&out, json).map_err(|e| format!("{}: {e}", out.display()))?;
            println!(
                "{} wrote {} — open it at https://ui.perfetto.dev",
                paint(GREEN, "✓"),
                out.display()
            );
        }
        Ok(())
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", paint(RED, &format!("error: {e}")));
            ExitCode::FAILURE
        }
    }
}

fn cmd_config(settings: &Settings) -> ExitCode {
    match swoop_runtime::settings::config_path() {
        Some(p) => println!("{} {}", paint(DIM, "config file:"), p.display()),
        None => println!("no config directory on this system"),
    }
    println!("{}", settings.to_toml());
    ExitCode::SUCCESS
}

/// Lines typed by the person, read on a plain thread (stdin is blocking).
fn spawn_stdin() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(l) => {
                    if tx.send(l).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    rx
}

async fn run(
    settings: Settings,
    mode: Mode,
    traces: TraceOptions,
    task: Option<String>,
) -> ExitCode {
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<TaskOutcome>();
    let ui = Arc::new(TerminalUi::new(done_tx, traces));
    let runtime = match Runtime::start(&settings, ui.clone(), mode) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{}", paint(RED, &format!("error: {e}")));
            eprintln!("Run `swoop doctor` to check your setup.");
            return ExitCode::FAILURE;
        }
    };
    for w in &runtime.warnings {
        eprintln!("{} {w}", paint(YELLOW, "!"));
    }
    let handle = runtime.handle.clone();
    let dry = if mode == Mode::DryRun {
        " · dry run (no input)"
    } else {
        ""
    };
    eprintln!(
        "{} {}",
        paint(BOLD, "Swoop"),
        paint(
            DIM,
            &format!(
                "· {}{dry} · Esc Esc or Ctrl+C stops · move the mouse to take over",
                runtime.model_id
            )
        ),
    );

    let one_shot = task.is_some();
    match task {
        Some(t) => handle.submit(t),
        None => {
            eprintln!(
                "{}",
                paint(
                    DIM,
                    "Type an instruction (anytime, even while Swoop works). /stop, /new, /quit."
                )
            );
            ui.prompt();
        }
    }

    let mut lines = Some(spawn_stdin());
    let mut exit = ExitCode::SUCCESS;
    loop {
        tokio::select! {
            outcome = done_rx.recv() => {
                let Some(outcome) = outcome else { break };
                if one_shot {
                    exit = match outcome {
                        TaskOutcome::Completed(_) | TaskOutcome::Answered(_) => ExitCode::SUCCESS,
                        _ => ExitCode::FAILURE,
                    };
                    break;
                }
                ui.prompt();
            }
            line = async {
                match lines.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(line) = line else {
                    // stdin closed: in one-shot mode keep waiting for the task.
                    if one_shot { lines = None; continue; }
                    break;
                };
                let text = line.trim();
                if handle.control().decision_pending() {
                    let yes = matches!(text.to_ascii_lowercase().as_str(), "y" | "yes" | "s" | "si" | "sí" | "");
                    handle.decide(yes);
                    continue;
                }
                match text {
                    "" => { if !handle.is_busy() { ui.prompt(); } }
                    "/quit" | "/exit" | "/q" => { handle.stop(); break; }
                    "/stop" => handle.stop(),
                    "/new" => { handle.new_conversation(); eprintln!("{}", paint(DIM, "New conversation.")); ui.prompt(); }
                    _ => handle.submit(text),
                }
            }
            _ = tokio::signal::ctrl_c() => {
                if handle.is_busy() {
                    handle.stop();
                    if one_shot { exit = ExitCode::FAILURE; }
                } else {
                    break;
                }
            }
        }
    }
    exit
}
