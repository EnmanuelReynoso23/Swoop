//! # swoop-runtime
//!
//! Builds a running Swoop from [`Settings`]: the agent loop on Tokio, continuous
//! screen capture, real (or dry-run) input, the safety policy and the takeover
//! monitor. The CLI and the desktop app are thin layers on top of [`Runtime`].

pub mod mcp;
mod secret;
pub mod settings;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use swoop_capture::{screen_grabber, CaptureConfig, CaptureScreen};
use swoop_core::testing::RecordingExecutor;
use swoop_core::{
    Agent, AgentConfig, AgentStatus, Control, Executor, Platform, Screen, TaskTrace, Ui,
};
use swoop_input::{
    spawn_monitor, EnigoExecutor, InputConfig, MonitorConfig, MonitorHandle, Signal,
};
use swoop_safety::{Level, RulePolicy};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

pub use settings::{traces_dir, Settings};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Real mouse and keyboard.
    Live,
    /// Sees the real screen, but only shows what it would do.
    DryRun,
}

enum Command {
    NewConversation,
    Reconfigure(Box<Settings>),
    WarmUp,
}

/// Cheap, cloneable handle to a running Swoop.
#[derive(Clone)]
pub struct Handle {
    inbox: UnboundedSender<String>,
    commands: UnboundedSender<Command>,
    control: Arc<Control>,
}

impl Handle {
    /// Give an instruction. While a task runs, this is a live correction.
    pub fn submit(&self, text: impl Into<String>) {
        let text = text.into();
        if !text.trim().is_empty() {
            let _ = self.inbox.send(text);
        }
    }

    /// Stop the current task now.
    pub fn stop(&self) {
        self.control.cancel();
    }

    /// Answer a pending confirmation.
    pub fn decide(&self, approve: bool) -> bool {
        self.control.decide(approve)
    }

    pub fn is_busy(&self) -> bool {
        self.control.is_task_active()
    }

    pub fn new_conversation(&self) {
        let _ = self.commands.send(Command::NewConversation);
    }

    /// A task is likely soon (the HUD opened, a prompt is shown): connect to the
    /// model now so the first request does not wait for DNS, TCP and TLS.
    pub fn warm_up(&self) {
        let _ = self.commands.send(Command::WarmUp);
    }

    /// Apply new settings (provider, model, safety...) from the next task on.
    pub fn reconfigure(&self, settings: Settings) {
        let _ = self.commands.send(Command::Reconfigure(Box::new(settings)));
    }

    pub fn control(&self) -> &Arc<Control> {
        &self.control
    }
}

pub struct Runtime {
    pub handle: Handle,
    /// Problems that did not prevent starting (e.g. no takeover monitor).
    pub warnings: Vec<String>,
    pub model_id: String,
    /// The captured monitor, in the coordinates the mouse uses (for overlays).
    pub monitor: Option<swoop_core::Rect>,
    _monitor: Option<MonitorHandle>,
}

fn agent_config(s: &Settings, coord_mode: swoop_core::CoordMode) -> AgentConfig {
    AgentConfig {
        max_steps: s.max_steps,
        keep_frames: s.keep_frames.max(1),
        settle_timeout: s.settle_timeout(),
        coord_mode,
        max_tokens: s.max_tokens,
        confirm_mode: s.confirm_mode(),
        language: s.language.clone().filter(|l| !l.trim().is_empty()),
        platform: Platform::current(),
        max_history: 60,
        pricing: s.pricing(),
        harness: s.harness(),
    }
}

/// How many trace files to keep; older ones are deleted.
const MAX_TRACE_FILES: usize = 300;

/// Save a trace as JSON in `dir` and prune old ones. Returns the file path.
/// Front ends call this from [`Ui::trace`] when [`Settings::traces`] is on.
pub fn save_trace(dir: &Path, trace: &TaskTrace) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{}.json", trace.started_unix_ms));
    let json = serde_json::to_vec_pretty(trace).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .collect()
        })
        .unwrap_or_default();
    if files.len() > MAX_TRACE_FILES {
        files.sort();
        for old in &files[..files.len() - MAX_TRACE_FILES] {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(path)
}

fn policy(s: &Settings) -> Arc<RulePolicy> {
    Arc::new(RulePolicy::new(
        s.safety.parse::<Level>().unwrap_or_default(),
    ))
}

fn capture_config(s: &Settings) -> CaptureConfig {
    CaptureConfig {
        fps: s.fps,
        max_width: s.max_image_width,
        jpeg_quality: s.jpeg_quality,
        settle_threshold: s.settle_threshold,
        png: matches!(s.harness(), swoop_core::Harness::Naive { .. }),
    }
}

impl Runtime {
    /// Start with the real screen. Must be called inside a multi-threaded Tokio runtime.
    pub fn start(settings: &Settings, ui: Arc<dyn Ui>, mode: Mode) -> Result<Runtime, String> {
        let factory = screen_grabber(settings.monitor);
        let rect = CaptureScreen::probe(&factory).map_err(|e| {
            format!(
                "cannot capture the screen: {e}.{}",
                if cfg!(target_os = "macos") {
                    " Allow Swoop in System Settings › Privacy & Security › Screen Recording."
                } else {
                    ""
                }
            )
        })?;
        let screen: Arc<dyn Screen> =
            Arc::new(CaptureScreen::new(capture_config(settings), factory));
        let mut rt = Self::start_with_screen(settings, ui, mode, screen)?;
        rt.monitor = Some(rect);
        Ok(rt)
    }

    /// Start with any screen source (used by tests and the dry-run demo).
    pub fn start_with_screen(
        settings: &Settings,
        ui: Arc<dyn Ui>,
        mode: Mode,
        screen: Arc<dyn Screen>,
    ) -> Result<Runtime, String> {
        let resolved =
            swoop_providers::build(&settings.provider_spec()).map_err(|e| e.to_string())?;
        let control = Control::new();
        let mut warnings = Vec::new();

        let executor: Arc<dyn Executor> = match mode {
            Mode::Live => Arc::new(EnigoExecutor::new(
                InputConfig {
                    mouse_speed: settings.mouse_speed,
                    max_glide: Duration::from_millis(settings.max_glide_ms),
                    typing_delay: Duration::from_millis(settings.typing_delay_ms),
                    repeat_key_gap_ms: settings.repeat_key_gap_ms,
                    ..Default::default()
                },
                control.clone(),
            )),
            Mode::DryRun => Arc::new(RecordingExecutor::default()),
        };

        let monitor = {
            let ui = ui.clone();
            let cfg = MonitorConfig {
                resume_after: Duration::from_millis(settings.takeover_resume_ms),
                ..Default::default()
            };
            match spawn_monitor(control.clone(), cfg, move |signal| match signal {
                Signal::Takeover => ui.status(
                    AgentStatus::Paused,
                    "You have control. Swoop continues when you stop moving the mouse.",
                ),
                Signal::Resume => ui.status(AgentStatus::Thinking, "Resuming"),
                Signal::Stop => ui.status(AgentStatus::Cancelled, "Stopped (Esc Esc)"),
                Signal::Decline | Signal::None => {}
            }) {
                Ok(h) => Some(h),
                Err(e) => {
                    warnings.push(format!(
                        "{e}. Stop with the Stop button or the shortcut instead."
                    ));
                    None
                }
            }
        };

        let mut agent = Agent::new(
            agent_config(settings, resolved.coord_mode),
            resolved.provider.clone(),
            screen,
            executor,
            policy(settings),
            ui.clone(),
            control.clone(),
        );
        let model_id = resolved.provider.id();
        let mut provider = resolved.provider.clone();
        let warm = |p: &Arc<dyn swoop_core::Provider>| {
            let p = p.clone();
            tokio::spawn(async move { p.warm_up().await });
        };
        warm(&provider);

        let (inbox_tx, mut inbox) = unbounded_channel::<String>();
        let (cmd_tx, mut commands) = unbounded_channel::<Command>();
        let ui_for_loop = ui.clone();
        let mut grounder_spec = settings.grounder_spec();
        let mut wants_a11y = settings.accessibility;
        match grounder(grounder_spec.as_ref()) {
            Ok(g) => agent.set_grounder(g),
            Err(e) => warnings.push(e),
        }
        tokio::spawn(async move {
            let mut a11y: Option<Arc<dyn swoop_core::Accessibility>> = None;
            if wants_a11y {
                a11y = accessibility().await;
                agent.set_accessibility(a11y.clone());
            }
            loop {
                tokio::select! {
                    biased;
                    cmd = commands.recv() => match cmd {
                        Some(Command::NewConversation) => agent.clear_history(),
                        Some(Command::Reconfigure(s)) => match swoop_providers::build(&s.provider_spec()) {
                            Ok(r) => {
                                *agent.config_mut() = agent_config(&s, r.coord_mode);
                                provider = r.provider.clone();
                                warm(&provider);
                                agent.set_provider(r.provider, r.coord_mode);
                                agent.set_policy(policy(&s));
                                if s.grounder_spec() != grounder_spec {
                                    grounder_spec = s.grounder_spec();
                                    match grounder(grounder_spec.as_ref()) {
                                        Ok(g) => agent.set_grounder(g),
                                        Err(e) => ui_for_loop.status(AgentStatus::Error, &e),
                                    }
                                }
                                if s.accessibility != wants_a11y {
                                    wants_a11y = s.accessibility;
                                    if wants_a11y && a11y.is_none() {
                                        a11y = accessibility().await;
                                    }
                                    agent.set_accessibility(if wants_a11y { a11y.clone() } else { None });
                                }
                            }
                            Err(e) => ui_for_loop.status(AgentStatus::Error, &e.to_string()),
                        },
                        Some(Command::WarmUp) => warm(&provider),
                        None => break,
                    },
                    msg = inbox.recv() => match msg {
                        Some(text) => { agent.run_task(text, &mut inbox).await; }
                        None => break,
                    },
                }
            }
        });
        ui.status(AgentStatus::Idle, "");

        Ok(Runtime {
            handle: Handle {
                inbox: inbox_tx,
                commands: cmd_tx,
                control,
            },
            warnings,
            model_id,
            monitor: None,
            _monitor: monitor,
        })
    }
}

/// Connect to the accessibility bus; `None` (logged) where there is none.
async fn accessibility() -> Option<Arc<dyn swoop_core::Accessibility>> {
    match swoop_a11y::connect(true).await {
        Ok(a) => Some(a),
        Err(e) => {
            tracing::info!("no element lists: {e}");
            None
        }
    }
}

/// The grounding model from settings; `Ok(None)` when none is set.
fn grounder(
    spec: Option<&swoop_providers::ProviderSpec>,
) -> Result<Option<Arc<dyn swoop_core::Grounder>>, String> {
    spec.map(|s| swoop_providers::build_grounder(s).map_err(|e| format!("grounding model: {e}")))
        .transpose()
}

/// One line of the `doctor` report.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

/// Check everything Swoop needs: screen capture, input, the takeover monitor and the model.
pub fn doctor(settings: &Settings) -> Vec<Check> {
    let mut checks = Vec::new();
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let session = session_check(
            std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
            std::env::var("DISPLAY").ok().as_deref(),
            swoop_hyprland::available(),
        );
        let headless = session.detail.starts_with("no graphical session");
        checks.push(session);
        // Without a screen, the capture and input checks only repeat that.
        if headless {
            checks.push(model_check(settings));
            return checks;
        }
    }
    let factory = screen_grabber(settings.monitor);
    checks.push(match CaptureScreen::probe(&factory) {
        Ok(r) => Check {
            name: "screen capture",
            ok: true,
            detail: format!("{}x{} at ({}, {})", r.width, r.height, r.x, r.y),
        },
        Err(e) => Check {
            name: "screen capture",
            ok: false,
            detail: e,
        },
    });
    checks.push(match swoop_input::probe() {
        Ok(()) => Check {
            name: "mouse & keyboard",
            ok: true,
            detail: "ready".into(),
        },
        Err(e) => Check {
            name: "mouse & keyboard",
            ok: false,
            detail: e,
        },
    });
    let control = Control::new();
    checks.push(
        match spawn_monitor(control, MonitorConfig::default(), |_| {}) {
            Ok(_) => Check {
                name: "takeover & Esc Esc",
                ok: true,
                detail: "ready".into(),
            },
            Err(e) => Check {
                name: "takeover & Esc Esc",
                ok: false,
                detail: e,
            },
        },
    );
    #[cfg(all(unix, not(target_os = "macos")))]
    if !swoop_hyprland::available() {
        checks.push(match swoop_input::x11::X11Typer::connect() {
            Ok(_) => Check {
                name: "fast typing (XTest)",
                ok: true,
                detail: "ready".into(),
            },
            Err(e) => Check {
                name: "fast typing (XTest)",
                ok: false,
                detail: format!("{e} (Swoop falls back to slower typing)"),
            },
        });
    }
    if settings.accessibility {
        checks.push(accessibility_check());
    }
    checks.push(model_check(settings));
    if let Some(spec) = settings.grounder_spec() {
        checks.push(match swoop_providers::build_grounder(&spec) {
            Ok(g) => Check {
                name: "grounding model",
                ok: true,
                detail: g.id(),
            },
            Err(e) => Check {
                name: "grounding model",
                ok: false,
                detail: e.to_string(),
            },
        });
    }
    checks
}

fn model_check(settings: &Settings) -> Check {
    match swoop_providers::build(&settings.provider_spec()) {
        Ok(r) => Check {
            name: "model",
            ok: true,
            detail: format!("{} ({:?} coordinates)", r.provider.id(), r.coord_mode),
        },
        Err(e) => Check {
            name: "model",
            ok: false,
            detail: e.to_string(),
        },
    }
}

/// Which display server Swoop runs on. Wayland gets the way to full support.
#[cfg(all(unix, not(target_os = "macos")))]
fn session_check(wayland: Option<&str>, display: Option<&str>, hyprland: bool) -> Check {
    let name = "session";
    match (wayland.filter(|w| !w.is_empty()), display.filter(|d| !d.is_empty())) {
        (Some(_), _) if hyprland => Check {
            name,
            ok: true,
            detail: "Wayland (Hyprland)".into(),
        },
        (Some(_), _) => Check {
            name,
            ok: false,
            detail: "Wayland: outside Hyprland, Swoop can only see and control X11 (XWayland) windows for now. \
                     For full control, log out and choose \"Ubuntu on Xorg\" (or \"GNOME on Xorg\", \
                     \"Plasma (X11)\") on the login screen"
                .into(),
        },
        (None, Some(d)) => Check {
            name,
            ok: true,
            detail: format!("X11 ({d})"),
        },
        (None, None) => Check {
            name,
            ok: false,
            detail: "no graphical session: $DISPLAY is not set".into(),
        },
    }
}

/// Connect to the accessibility bus and count the active window's elements.
fn accessibility_check() -> Check {
    let name = "screen elements";
    let probe = std::thread::spawn(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), async {
                let a = swoop_a11y::connect(false).await?;
                // No window to read (or one without elements) is fine here.
                Ok::<_, String>(a.snapshot().await.map(|e| e.len()).unwrap_or(0))
            })
            .await
            .map_err(|_| "the accessibility bus did not answer".to_string())?
        })
    })
    .join()
    .unwrap_or_else(|_| Err("the accessibility check crashed".into()));
    match probe {
        Ok(n) if n > 0 => Check {
            name,
            ok: true,
            detail: format!("ready: {n} elements in the active window (AT-SPI)"),
        },
        Ok(_) => Check {
            name,
            ok: true,
            detail: "connected; the active window lists no elements (Swoop then works from pixels)"
                .into(),
        },
        Err(e) => Check {
            name,
            ok: false,
            detail: format!(
                "{e}. Swoop works from pixels without it; install at-spi2-core to click elements exactly"
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use swoop_core::testing::{FakeScreen, RecordingUi};
    use swoop_core::Rect;

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn the_doctor_explains_wayland() {
        assert!(session_check(None, Some(":0"), false).ok);
        let w = session_check(Some("wayland-0"), Some(":0"), false);
        assert!(!w.ok && w.detail.contains("Xorg"), "{}", w.detail);
        assert!(session_check(Some("wayland-1"), Some(":0"), true).ok);
        assert!(!session_check(None, None, false).ok);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn starts_and_reports_provider_errors_on_reconfigure() {
        let settings = Settings {
            provider: "ollama".into(),
            ..Default::default()
        };
        let ui = Arc::new(RecordingUi::default());
        let screen = Arc::new(FakeScreen::new(
            100,
            100,
            Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
        ));
        let rt = Runtime::start_with_screen(&settings, ui.clone(), Mode::DryRun, screen).unwrap();
        assert_eq!(rt.model_id, "ollama/qwen3-vl:8b");
        rt.handle.reconfigure(Settings {
            provider: "nope".into(),
            ..Default::default()
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !ui.events().iter().any(|e| e.contains("unknown provider")) {
            assert!(std::time::Instant::now() < deadline, "{:?}", ui.events());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn saves_traces_and_keeps_only_the_newest() {
        let dir = std::env::temp_dir().join(format!("swoop-traces-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for i in 0..(MAX_TRACE_FILES as u64 + 3) {
            let t = TaskTrace {
                started_unix_ms: 1_000_000 + i,
                ..Default::default()
            };
            save_trace(&dir, &t).unwrap();
        }
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names.len(), MAX_TRACE_FILES);
        assert_eq!(names[0], "1000003.json", "oldest ones pruned");
        let back: TaskTrace =
            serde_json::from_slice(&std::fs::read(dir.join("1000003.json")).unwrap()).unwrap();
        assert_eq!(back.started_unix_ms, 1_000_003);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_to_start_without_a_model() {
        let settings = Settings {
            provider: "openrouter".into(),
            ..Default::default()
        };
        let ui = Arc::new(RecordingUi::default());
        let screen = Arc::new(FakeScreen::new(
            1,
            1,
            Rect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
        ));
        let err = Runtime::start_with_screen(&settings, ui, Mode::DryRun, screen)
            .err()
            .unwrap();
        assert!(err.contains("model"));
    }
}
