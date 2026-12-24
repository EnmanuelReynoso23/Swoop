//! Real input with `enigo`, on a dedicated thread (input handles are not `Send` on
//! every platform, and a single thread keeps events strictly ordered).

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Keyboard, Mouse, Settings};
use swoop_core::{Action, Control, ExecReport, Executor, MouseButton};
use tokio::sync::oneshot;

use crate::{glide_path, to_enigo_key};

/// The pause before pressing the same key twice in a row. LibreOffice (VCL)
/// drops the second of two identical presses that share a millisecond, as if
/// it were auto-repeat: "aa bbb" came out "a b". 1 ms fixes it; 2 ms for
/// margin, paid only on doubled letters (see docs/benchmarks.md).
pub const DEFAULT_REPEAT_KEY_GAP_MS: u32 = 2;
/// Paced typing: the pause after each key, and the least time between two
/// presses of the same key.
const PACED_GAP: Duration = Duration::from_millis(15);
const PACED_REPEAT: Duration = Duration::from_millis(150);

#[derive(Debug, Clone)]
pub struct InputConfig {
    /// Pointer speed in pixels per second. 0 = jump instantly.
    pub mouse_speed: f64,
    /// The longest one pointer move may take (0 = jump instantly).
    pub max_glide: Duration,
    /// Delay between typed characters. 0 = type as fast as the OS accepts.
    pub typing_delay: Duration,
    /// If the real pointer drifts this far from where Swoop put it, the person
    /// has grabbed the mouse: stop and pause.
    pub takeover_px: i32,
    /// X11 only: pause before pressing the same key twice in a row (the second
    /// "l" in "hello"), in milliseconds. Raise it if an app drops doubled letters.
    pub repeat_key_gap_ms: u32,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            mouse_speed: 4000.0,
            max_glide: Duration::from_millis(crate::DEFAULT_MAX_GLIDE_MS),
            typing_delay: Duration::ZERO,
            takeover_px: 24,
            repeat_key_gap_ms: DEFAULT_REPEAT_KEY_GAP_MS,
        }
    }
}

/// Something that moves the mouse and presses keys.
trait Device: Keyboard + Mouse {}
impl<T: Keyboard + Mouse> Device for T {}

/// Open this session's mouse and keyboard, and the fast X11 typer where it applies.
fn open_device(cfg: &InputConfig) -> Result<(Box<dyn Device>, Option<Typer>), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if swoop_hyprland::available() {
        let d = crate::hyprland::HyprlandInput::connect()
            .map_err(|e| format!("cannot control mouse and keyboard: {e}"))?;
        return Ok((Box::new(d), None));
    }
    // enigo asks the X server to wait this long before every mouse button press
    // and release (its default, 12 ms, delayed each click by as much). Text goes
    // through our own XTest typer.
    let settings = Settings {
        linux_delay: 0,
        ..Settings::default()
    };
    let enigo = Enigo::new(&settings).map_err(|e| {
        format!("cannot control mouse and keyboard: {e}. On macOS, allow Swoop in System Settings › Privacy & Security › Accessibility.")
    })?;
    Ok((Box::new(enigo), typer(cfg)))
}

/// Can Swoop control this session's mouse and keyboard? Sends nothing.
pub fn probe() -> Result<(), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if swoop_hyprland::available() {
        return crate::hyprland::HyprlandInput::connect().map(|_| ());
    }
    Enigo::new(&Settings {
        open_prompt_to_get_permissions: false,
        ..Settings::default()
    })
    .map(|_| ())
    .map_err(err)
}

struct Job {
    action: Action,
    reply: oneshot::Sender<Result<ExecReport, String>>,
}

pub struct EnigoExecutor {
    tx: mpsc::Sender<Job>,
}

impl EnigoExecutor {
    pub fn new(cfg: InputConfig, control: Arc<Control>) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("swoop-input".into())
            .spawn(move || {
                let mut device = open_device(&cfg);
                let mut worker_cfg = cfg;
                while let Ok(job) = rx.recv() {
                    let result = match device.as_mut() {
                        Ok((d, typer)) => Worker {
                            enigo: d.as_mut(),
                            typer: typer.as_mut(),
                            cfg: &mut worker_cfg,
                            control: &control,
                            pointer: Duration::ZERO,
                        }
                        .run(&job.action),
                        Err(msg) => Err(msg.clone()),
                    };
                    let _ = job.reply.send(result);
                }
            })
            .expect("spawn input thread");
        Self { tx }
    }
}

#[async_trait]
impl Executor for EnigoExecutor {
    async fn execute(&self, action: &Action) -> Result<ExecReport, String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Job {
                action: action.clone(),
                reply,
            })
            .map_err(|_| "input thread stopped".to_string())?;
        rx.await.map_err(|_| "input thread stopped".to_string())?
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
type Typer = crate::x11::X11Typer;

/// Fast typing on X11; elsewhere (and without an X server) enigo types.
#[cfg(all(unix, not(target_os = "macos")))]
fn typer(cfg: &InputConfig) -> Option<Typer> {
    std::env::var_os("DISPLAY")?;
    match Typer::connect() {
        Ok(mut t) => {
            t.repeat_gap = Duration::from_millis(cfg.repeat_key_gap_ms.into());
            Some(t)
        }
        Err(e) => {
            tracing::warn!("fast X11 typing unavailable, using enigo: {e}");
            None
        }
    }
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
enum Typer {}

#[cfg(not(all(unix, not(target_os = "macos"))))]
impl Typer {
    fn type_text(&mut self, _: &str, _: impl FnMut(usize)) -> Result<(), String> {
        match *self {}
    }
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn typer(_: &InputConfig) -> Option<Typer> {
    None
}

struct Worker<'a> {
    enigo: &'a mut dyn Device,
    typer: Option<&'a mut Typer>,
    cfg: &'a mut InputConfig,
    control: &'a Control,
    /// Time spent gliding the pointer in this action.
    pointer: Duration,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Worker<'_> {
    fn run(&mut self, action: &Action) -> Result<ExecReport, String> {
        let started = Instant::now();
        self.perform(action)?;
        let total = started.elapsed();
        Ok(ExecReport {
            pointer: self.pointer.min(total),
            input: total.saturating_sub(self.pointer),
        })
    }

    fn perform(&mut self, action: &Action) -> Result<(), String> {
        // Tell the monitor this input is ours, not the person's.
        self.control
            .mark_agent_input(Duration::from_millis(300), None);
        match action {
            Action::MoveMouse { to } => self.glide(to.rounded()),
            Action::Click {
                at,
                button,
                clicks,
                modifiers,
                ..
            } => {
                self.glide(at.rounded())?;
                let mods: Vec<_> = modifiers
                    .iter()
                    .map(|k| to_enigo_key(*k))
                    .collect::<Result<_, _>>()?;
                for m in &mods {
                    self.enigo.key(*m, Direction::Press).map_err(err)?;
                }
                let b = match button {
                    MouseButton::Left => Button::Left,
                    MouseButton::Right => Button::Right,
                    MouseButton::Middle => Button::Middle,
                };
                let mut result = Ok(());
                for _ in 0..(*clicks).max(1) {
                    self.control
                        .mark_agent_input(Duration::from_millis(200), None);
                    if let Err(e) = self.enigo.button(b, Direction::Click) {
                        result = Err(err(e));
                        break;
                    }
                }
                for m in mods.iter().rev() {
                    let _ = self.enigo.key(*m, Direction::Release);
                }
                result
            }
            Action::Drag { from, to } => {
                self.glide(from.rounded())?;
                self.enigo
                    .button(Button::Left, Direction::Press)
                    .map_err(err)?;
                thread::sleep(Duration::from_millis(60));
                // Drag a bit slower, and longer than a plain move may take, so
                // apps register the motion.
                let saved = (self.cfg.mouse_speed, self.cfg.max_glide);
                if saved.0 <= 0.0 || saved.0 > 1500.0 {
                    self.cfg.mouse_speed = 1500.0;
                }
                self.cfg.max_glide = saved.1.max(Duration::from_millis(800));
                let moved = self.glide(to.rounded());
                (self.cfg.mouse_speed, self.cfg.max_glide) = saved;
                thread::sleep(Duration::from_millis(60));
                self.enigo
                    .button(Button::Left, Direction::Release)
                    .map_err(err)?;
                moved
            }
            Action::TypeText {
                text, paced: true, ..
            } => self.type_paced(text),
            Action::TypeText { text, .. } => self.type_text(text),
            Action::PressKeys { keys, .. } => {
                let mapped: Vec<_> = keys
                    .iter()
                    .map(|k| (k.is_modifier(), to_enigo_key(*k)))
                    .collect();
                let mut mods = Vec::new();
                let mut main = Vec::new();
                for (is_mod, k) in mapped {
                    let k = k?;
                    if is_mod {
                        mods.push(k)
                    } else {
                        main.push(k)
                    }
                }
                if main.is_empty() {
                    // Just a modifier, e.g. "shift": tap it.
                    for k in &mods {
                        self.enigo.key(*k, Direction::Click).map_err(err)?;
                    }
                    return Ok(());
                }
                self.control
                    .mark_agent_input(Duration::from_millis(300), None);
                for m in &mods {
                    self.enigo.key(*m, Direction::Press).map_err(err)?;
                }
                let mut result = Ok(());
                for k in &main {
                    if let Err(e) = self.enigo.key(*k, Direction::Click) {
                        result = Err(err(e));
                        break;
                    }
                }
                for m in mods.iter().rev() {
                    let _ = self.enigo.key(*m, Direction::Release);
                }
                result
            }
            Action::Scroll { at, dx, dy } => {
                self.glide(at.rounded())?;
                self.control
                    .mark_agent_input(Duration::from_millis(300), None);
                if *dy != 0 {
                    self.enigo.scroll(*dy, Axis::Vertical).map_err(err)?;
                }
                if *dx != 0 {
                    self.enigo.scroll(*dx, Axis::Horizontal).map_err(err)?;
                }
                Ok(())
            }
            // Handled by the agent, never sent here.
            Action::Wait { .. }
            | Action::Annotate(_)
            | Action::Say { .. }
            | Action::Done { .. } => Ok(()),
        }
    }

    /// Move the pointer smoothly, stopping if the person grabs the mouse.
    fn glide(&mut self, to: (i32, i32)) -> Result<(), String> {
        let started = Instant::now();
        let result = self.glide_inner(to);
        self.pointer += started.elapsed();
        result
    }

    fn glide_inner(&mut self, to: (i32, i32)) -> Result<(), String> {
        let from = self.enigo.location().unwrap_or(to);
        let (points, dt) = glide_path(from, to, self.cfg.mouse_speed, self.cfg.max_glide);
        let mut expected = from;
        for (i, p) in points.iter().enumerate() {
            if i > 0 {
                if let Ok(actual) = self.enigo.location() {
                    let drift = (actual.0 - expected.0)
                        .abs()
                        .max((actual.1 - expected.1).abs());
                    if drift > self.cfg.takeover_px {
                        self.control.pause();
                        return Err("the person moved the mouse, so Swoop paused".into());
                    }
                }
            }
            self.control
                .mark_agent_input(dt + Duration::from_millis(200), Some(*p));
            self.enigo
                .move_mouse(p.0, p.1, Coordinate::Abs)
                .map_err(err)?;
            expected = *p;
            if !dt.is_zero() {
                thread::sleep(dt);
            }
        }
        self.control
            .mark_agent_input(Duration::from_millis(150), Some(to));
        Ok(())
    }

    /// One key at a time, like a person pressing buttons: a key waits until
    /// [`PACED_REPEAT`] after its last press (apps such as calculators ignore a
    /// button pressed again while it is still drawn pressed).
    fn type_paced(&mut self, text: &str) -> Result<(), String> {
        let mut last: HashMap<char, Instant> = HashMap::new();
        for c in text.chars() {
            if let Some(t) = last.get(&c) {
                let since = t.elapsed();
                if since < PACED_REPEAT {
                    thread::sleep(PACED_REPEAT - since);
                }
            }
            self.control
                .mark_agent_input(PACED_GAP + Duration::from_millis(200), None);
            let one = c.to_string();
            match self.typer.as_deref_mut() {
                Some(t) => t.type_text(&one, |_| {})?,
                None if c == '\n' => self
                    .enigo
                    .key(enigo::Key::Return, Direction::Click)
                    .map_err(err)?,
                None => self.enigo.text(&one).map_err(err)?,
            }
            last.insert(c, Instant::now());
            thread::sleep(PACED_GAP);
        }
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        if let Some(t) = self.typer.as_deref_mut() {
            let control = self.control;
            if self.cfg.typing_delay.is_zero() {
                // Mark each chunk as ours so the takeover monitor ignores it.
                return t.type_text(text, |n| {
                    control.mark_agent_input(Duration::from_millis(400 + 2 * n as u64), None)
                });
            }
            for c in text.chars() {
                control.mark_agent_input(self.cfg.typing_delay + Duration::from_millis(200), None);
                t.type_text(&c.to_string(), |_| {})?;
                thread::sleep(self.cfg.typing_delay);
            }
            return Ok(());
        }
        let lines: Vec<&str> = text.split('\n').collect();
        for (i, line) in lines.iter().enumerate() {
            let line = line.trim_end_matches('\r');
            if !line.is_empty() {
                if self.cfg.typing_delay.is_zero() {
                    // Chunk long text so the takeover monitor keeps seeing it as ours.
                    let chars: Vec<char> = line.chars().collect();
                    for chunk in chars.chunks(64) {
                        if self.control.is_cancelled() {
                            return Err("the person stopped Swoop".into());
                        }
                        let s: String = chunk.iter().collect();
                        self.control.mark_agent_input(
                            Duration::from_millis(400 + 15 * s.len() as u64),
                            None,
                        );
                        self.enigo.text(&s).map_err(err)?;
                    }
                } else {
                    for c in line.chars() {
                        self.control.mark_agent_input(
                            self.cfg.typing_delay + Duration::from_millis(200),
                            None,
                        );
                        self.enigo.text(&c.to_string()).map_err(err)?;
                        thread::sleep(self.cfg.typing_delay);
                    }
                }
            }
            if i + 1 < lines.len() {
                self.control
                    .mark_agent_input(Duration::from_millis(200), None);
                self.enigo
                    .key(enigo::Key::Return, Direction::Click)
                    .map_err(err)?;
            }
        }
        Ok(())
    }
}
