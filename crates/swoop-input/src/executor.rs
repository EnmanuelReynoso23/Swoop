//! Real input with `enigo`, on a dedicated thread (input handles are not `Send` on
//! every platform, and a single thread keeps events strictly ordered).

use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Keyboard, Mouse, Settings};
use swoop_core::{Action, Control, ExecReport, Executor, MouseButton};
use tokio::sync::oneshot;

use crate::{glide_path, to_enigo_key};

#[derive(Debug, Clone)]
pub struct InputConfig {
    /// Pointer speed in pixels per second. 0 = jump instantly.
    pub mouse_speed: f64,
    /// Delay between typed characters. 0 = type as fast as the OS accepts.
    pub typing_delay: Duration,
    /// If the real pointer drifts this far from where Swoop put it, the person
    /// has grabbed the mouse: stop and pause.
    pub takeover_px: i32,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            mouse_speed: 4000.0,
            typing_delay: Duration::ZERO,
            takeover_px: 24,
        }
    }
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
                let mut enigo = Enigo::new(&Settings::default()).map_err(|e| {
                    format!("cannot control mouse and keyboard: {e}. On macOS, allow Swoop in System Settings › Privacy & Security › Accessibility.")
                });
                let mut worker_cfg = cfg;
                while let Ok(job) = rx.recv() {
                    let result = match enigo.as_mut() {
                        Ok(e) => Worker { enigo: e, cfg: &mut worker_cfg, control: &control, pointer: Duration::ZERO }.run(&job.action),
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

struct Worker<'a> {
    enigo: &'a mut Enigo,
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
                // Drag a bit slower so apps register the motion.
                let saved = self.cfg.mouse_speed;
                if saved <= 0.0 || saved > 1500.0 {
                    self.cfg.mouse_speed = 1500.0;
                }
                let moved = self.glide(to.rounded());
                self.cfg.mouse_speed = saved;
                thread::sleep(Duration::from_millis(60));
                self.enigo
                    .button(Button::Left, Direction::Release)
                    .map_err(err)?;
                moved
            }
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
        let (points, dt) = glide_path(from, to, self.cfg.mouse_speed);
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

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        let lines: Vec<&str> = text.split('\n').collect();
        for (i, line) in lines.iter().enumerate() {
            let line = line.trim_end_matches('\r');
            if !line.is_empty() {
                if self.cfg.typing_delay.is_zero() {
                    // Chunk long text so the takeover monitor keeps seeing it as ours.
                    let chars: Vec<char> = line.chars().collect();
                    for chunk in chars.chunks(64) {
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
