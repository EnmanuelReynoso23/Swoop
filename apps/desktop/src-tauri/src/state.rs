//! App state and the lifecycle of the Swoop runtime.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use swoop_core::{AgentStatus, Rect};
use swoop_runtime::{Handle, Mode, Runtime, Settings};
use tauri::{AppHandle, Emitter, Manager};

use crate::ui::TauriUi;

/// A rectangle in the overlay window's CSS pixels.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct CssRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl CssRect {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x <= self.x + self.width && y <= self.y + self.height
    }
}

/// What the overlay should show right now, for a window that (re)loads mid-task.
#[derive(Debug, Clone, Serialize)]
pub struct Live {
    pub instruction: String,
    pub status: AgentStatus,
    pub detail: String,
    pub busy: bool,
}

pub struct AppState {
    pub settings: Mutex<Settings>,
    runtime: Mutex<Option<Runtime>>,
    error: Mutex<Option<String>>,
    pub hotkey_error: Mutex<Option<String>>,
    /// Parts of the overlay that take clicks (the Stop and Allow buttons).
    pub interactive: Mutex<Vec<CssRect>>,
    /// The overlay covers the whole screen (needs a compositor on Linux).
    pub overlay_full: AtomicBool,
    pub overlay_visible: AtomicBool,
    /// Bumped on every sign of activity, so a stale auto-hide never hides a new task.
    pub overlay_gen: AtomicU64,
    pub live: Mutex<Live>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub ready: bool,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    pub model: String,
    pub busy: bool,
    pub monitor: Option<Rect>,
    pub overlay_full: bool,
    pub settings: Settings,
    pub platform: &'static str,
    pub config_path: Option<String>,
}

impl AppState {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings: Mutex::new(settings),
            runtime: Mutex::new(None),
            error: Mutex::new(None),
            hotkey_error: Mutex::new(None),
            interactive: Mutex::new(Vec::new()),
            overlay_full: AtomicBool::new(true),
            overlay_visible: AtomicBool::new(false),
            overlay_gen: AtomicU64::new(0),
            live: Mutex::new(Live {
                instruction: String::new(),
                status: AgentStatus::Idle,
                detail: String::new(),
                busy: false,
            }),
        }
    }

    pub fn handle(&self) -> Option<Handle> {
        self.runtime
            .lock()
            .unwrap()
            .as_ref()
            .map(|r| r.handle.clone())
    }

    pub fn live(&self) -> Live {
        let mut live = self.live.lock().unwrap().clone();
        live.busy = self.is_busy();
        live
    }

    pub fn is_busy(&self) -> bool {
        self.handle().is_some_and(|h| h.is_busy())
    }

    pub fn snapshot(&self) -> Snapshot {
        let rt = self.runtime.lock().unwrap();
        let mut warnings = rt.as_ref().map(|r| r.warnings.clone()).unwrap_or_default();
        if let Some(e) = self.hotkey_error.lock().unwrap().clone() {
            warnings.push(e);
        }
        Snapshot {
            ready: rt.is_some(),
            error: self.error.lock().unwrap().clone(),
            warnings,
            model: rt.as_ref().map(|r| r.model_id.clone()).unwrap_or_default(),
            busy: rt.as_ref().is_some_and(|r| r.handle.is_busy()),
            monitor: rt.as_ref().and_then(|r| r.monitor),
            overlay_full: self.overlay_full.load(Ordering::SeqCst),
            settings: self.settings.lock().unwrap().clone(),
            platform: match swoop_core::Platform::current() {
                swoop_core::Platform::MacOs => "macos",
                swoop_core::Platform::Windows => "windows",
                swoop_core::Platform::Linux => "linux",
            },
            config_path: swoop_runtime::settings::config_path().map(|p| p.display().to_string()),
        }
    }
}

/// (Re)start the runtime with the current settings. Must run inside the async runtime.
pub fn start_runtime(app: &AppHandle) {
    let state = app.state::<AppState>();
    let settings = state.settings.lock().unwrap().clone();
    // Drop the old runtime first so its input and monitor threads stop.
    state.runtime.lock().unwrap().take();
    let ui = Arc::new(TauriUi::new(app.clone()));
    match Runtime::start(&settings, ui, Mode::Live) {
        Ok(rt) => {
            for w in &rt.warnings {
                tracing::warn!("{w}");
            }
            tracing::info!("Swoop ready with {}", rt.model_id);
            *state.error.lock().unwrap() = None;
            *state.runtime.lock().unwrap() = Some(rt);
        }
        Err(e) => {
            tracing::warn!("not ready: {e}");
            *state.error.lock().unwrap() = Some(e);
        }
    }
    emit_state(app);
}

pub fn emit_state(app: &AppHandle) {
    let snap = app.state::<AppState>().snapshot();
    let _ = app.emit("swoop:state", snap);
}
