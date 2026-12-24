//! Watches the physical mouse and keyboard so the person always wins.
//!
//! The decision logic ([`MonitorLogic`]) is pure and unit-tested. The thread around it
//! polls the real devices at ~100 Hz with `device_query`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use device_query::{DeviceQuery, DeviceState, Keycode};
use swoop_core::Control;

#[derive(Debug, Clone)]
pub struct MonitorConfig {
    /// Physical mouse movement (px) that counts as the person taking over.
    pub takeover_px: i32,
    /// Idle time after which Swoop resumes.
    pub resume_after: Duration,
    /// Two Esc presses within this window stop the task.
    pub double_esc: Duration,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            takeover_px: 20,
            resume_after: Duration::from_millis(2000),
            double_esc: Duration::from_millis(600),
        }
    }
}

/// What the monitor decided after one sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    None,
    Takeover,
    Resume,
    Stop,
    Decline,
}

/// One device sample.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub pointer: (i32, i32),
    pub button_down: bool,
    pub esc_down: bool,
    /// Read from the hardware, so Swoop's own keys cannot be in it.
    pub physical: bool,
    pub at: Instant,
}

pub struct MonitorLogic {
    cfg: MonitorConfig,
    anchor: Option<(i32, i32)>,
    last_user_activity: Option<Instant>,
    esc_was_down: bool,
    last_esc: Option<Instant>,
    button_was_down: bool,
}

impl MonitorLogic {
    pub fn new(cfg: MonitorConfig) -> Self {
        Self {
            cfg,
            anchor: None,
            last_user_activity: None,
            esc_was_down: false,
            last_esc: None,
            button_was_down: false,
        }
    }

    /// Decide, given a sample and the agent's state. Applies the signal to `control`.
    pub fn step(&mut self, s: Sample, control: &Control) -> Signal {
        let synthetic = control.agent_input_active();
        let mut signal = Signal::None;

        // --- Esc: one press declines a confirmation, two stop the task ---------
        let esc_edge = s.esc_down && !self.esc_was_down;
        self.esc_was_down = s.esc_down;
        if esc_edge && (s.physical || !synthetic) {
            if control.decision_pending() {
                control.decide(false);
                self.last_esc = None;
                return Signal::Decline;
            }
            match self.last_esc {
                Some(prev) if s.at.duration_since(prev) <= self.cfg.double_esc => {
                    self.last_esc = None;
                    if control.is_task_active() {
                        control.cancel();
                        return Signal::Stop;
                    }
                }
                _ => self.last_esc = Some(s.at),
            }
        }

        // --- Mouse: the person moving or clicking takes over -------------------
        let click_edge = s.button_down && !self.button_was_down;
        self.button_was_down = s.button_down;
        if !control.is_task_active() || synthetic {
            self.anchor = Some(s.pointer);
            return signal;
        }
        let anchor = *self.anchor.get_or_insert(s.pointer);
        let moved = (s.pointer.0 - anchor.0)
            .abs()
            .max((s.pointer.1 - anchor.1).abs());

        if control.is_paused() {
            if moved > 2 || s.button_down {
                self.anchor = Some(s.pointer);
                self.last_user_activity = Some(s.at);
            } else if self
                .last_user_activity
                .is_none_or(|t| s.at.duration_since(t) >= self.cfg.resume_after)
            {
                control.resume();
                self.last_user_activity = None;
                signal = Signal::Resume;
            }
        } else if moved > self.cfg.takeover_px || click_edge {
            control.pause();
            self.anchor = Some(s.pointer);
            self.last_user_activity = Some(s.at);
            signal = Signal::Takeover;
        }
        signal
    }
}

pub struct MonitorHandle {
    stop: Arc<AtomicBool>,
}

impl Drop for MonitorHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Start watching the devices. `on_signal` is called (from the monitor thread)
/// whenever something happens, e.g. to update the UI.
pub fn spawn_monitor<F>(
    control: Arc<Control>,
    cfg: MonitorConfig,
    on_signal: F,
) -> Result<MonitorHandle, String>
where
    F: Fn(Signal) + Send + 'static,
{
    #[cfg(all(unix, not(target_os = "macos")))]
    if swoop_hyprland::available() {
        return spawn_evdev_monitor(control, cfg, on_signal);
    }
    // Probe on this thread so failures are reported to the caller.
    if DeviceState::checked_new().is_none() {
        return Err(
            "cannot watch the mouse and keyboard (no display, or missing Accessibility permission)"
                .into(),
        );
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    thread::Builder::new()
        .name("swoop-monitor".into())
        .spawn(move || {
            let Some(state) = DeviceState::checked_new() else {
                return;
            };
            let mut logic = MonitorLogic::new(cfg);
            while !stop2.load(Ordering::SeqCst) {
                let mouse = state.get_mouse();
                let esc_down = state.get_keys().contains(&Keycode::Escape);
                let sample = Sample {
                    pointer: mouse.coords,
                    button_down: mouse.button_pressed.iter().any(|b| *b),
                    esc_down,
                    physical: false,
                    at: Instant::now(),
                };
                let signal = logic.step(sample, &control);
                if signal != Signal::None {
                    on_signal(signal);
                }
                thread::sleep(Duration::from_millis(10));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(MonitorHandle { stop })
}

/// The same on Hyprland: the devices come from the kernel and the pointer from the
/// compositor. Sleeps until the person touches something.
#[cfg(all(unix, not(target_os = "macos")))]
fn spawn_evdev_monitor<F>(
    control: Arc<Control>,
    cfg: MonitorConfig,
    on_signal: F,
) -> Result<MonitorHandle, String>
where
    F: Fn(Signal) + Send + 'static,
{
    let mut watch = crate::hyprland::EvdevWatch::open()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    thread::Builder::new()
        .name("swoop-monitor".into())
        .spawn(move || {
            let mut logic = MonitorLogic::new(cfg);
            while !stop2.load(Ordering::SeqCst) {
                // Swoop moving the pointer, or waiting to resume, needs a close look.
                let busy = control.agent_input_active() || control.is_paused();
                let wait = Duration::from_millis(if busy { 20 } else { 250 });
                let mut changes = watch.wait(wait);
                changes.push((watch.esc_down, watch.button_down));
                let Ok(pointer) = swoop_hyprland::cursor() else {
                    thread::sleep(Duration::from_millis(250));
                    continue;
                };
                // A fast mouse sends up to 1000 events per second: take them in groups.
                thread::sleep(Duration::from_millis(8));
                for (esc_down, button_down) in changes {
                    let sample = Sample {
                        pointer,
                        button_down,
                        esc_down,
                        physical: true,
                        at: Instant::now(),
                    };
                    let signal = logic.step(sample, &control);
                    if signal != Signal::None {
                        on_signal(signal);
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(MonitorHandle { stop })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Clock(Instant);
    impl Clock {
        fn at(&self, ms: u64) -> Instant {
            self.0 + Duration::from_millis(ms)
        }
    }

    fn sample(p: (i32, i32), at: Instant) -> Sample {
        Sample {
            pointer: p,
            button_down: false,
            esc_down: false,
            physical: false,
            at,
        }
    }

    #[test]
    fn mouse_movement_pauses_then_resumes_after_idle() {
        let c = Control::new();
        c.begin_task();
        let clock = Clock(Instant::now());
        let mut m = MonitorLogic::new(MonitorConfig::default());
        assert_eq!(m.step(sample((100, 100), clock.at(0)), &c), Signal::None);
        assert_eq!(
            m.step(sample((105, 100), clock.at(10)), &c),
            Signal::None,
            "small jitter is ignored"
        );
        assert_eq!(
            m.step(sample((150, 100), clock.at(20)), &c),
            Signal::Takeover
        );
        assert!(c.is_paused());
        assert_eq!(
            m.step(sample((300, 100), clock.at(500)), &c),
            Signal::None,
            "still moving"
        );
        assert_eq!(
            m.step(sample((300, 100), clock.at(1500)), &c),
            Signal::None,
            "not idle long enough"
        );
        assert_eq!(
            m.step(sample((300, 100), clock.at(2600)), &c),
            Signal::Resume
        );
        assert!(!c.is_paused());
    }

    #[test]
    fn swoops_own_movement_is_not_a_takeover() {
        let c = Control::new();
        c.begin_task();
        let clock = Clock(Instant::now());
        let mut m = MonitorLogic::new(MonitorConfig::default());
        m.step(sample((0, 0), clock.at(0)), &c);
        c.mark_agent_input(Duration::from_millis(500), Some((800, 600)));
        assert_eq!(m.step(sample((800, 600), clock.at(10)), &c), Signal::None);
        assert!(!c.is_paused());
    }

    #[test]
    fn a_click_takes_over() {
        let c = Control::new();
        c.begin_task();
        let clock = Clock(Instant::now());
        let mut m = MonitorLogic::new(MonitorConfig::default());
        m.step(sample((10, 10), clock.at(0)), &c);
        let s = Sample {
            button_down: true,
            ..sample((10, 10), clock.at(10))
        };
        assert_eq!(m.step(s, &c), Signal::Takeover);
    }

    #[test]
    fn double_esc_stops_single_esc_declines() {
        let c = Control::new();
        c.begin_task();
        let clock = Clock(Instant::now());
        let mut m = MonitorLogic::new(MonitorConfig::default());
        let esc = |down: bool, ms: u64| Sample {
            esc_down: down,
            physical: false,
            ..sample((0, 0), clock.at(ms))
        };

        // A pending confirmation: one Esc declines it.
        let _rx = c.begin_decision();
        assert_eq!(m.step(esc(true, 0), &c), Signal::Decline);
        assert!(!c.decision_pending());
        m.step(esc(false, 50), &c);

        // Two presses far apart do nothing; two close together stop.
        assert_eq!(m.step(esc(true, 1000), &c), Signal::None);
        m.step(esc(false, 1050), &c);
        assert_eq!(m.step(esc(true, 2000), &c), Signal::None);
        m.step(esc(false, 2100), &c);
        assert_eq!(m.step(esc(true, 2300), &c), Signal::Stop);
        assert!(c.is_cancelled());
    }

    #[test]
    fn nothing_happens_without_a_task() {
        let c = Control::new();
        let clock = Clock(Instant::now());
        let mut m = MonitorLogic::new(MonitorConfig::default());
        m.step(sample((0, 0), clock.at(0)), &c);
        assert_eq!(m.step(sample((500, 500), clock.at(10)), &c), Signal::None);
        assert!(!c.is_paused());
    }
}
