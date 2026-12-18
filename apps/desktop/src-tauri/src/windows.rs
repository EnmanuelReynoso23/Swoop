//! Swoop's three windows:
//!
//! - `hud`: the command bar. Appears with the shortcut, hides when you submit.
//! - `overlay`: a transparent, click-through layer over the screen that shows the
//!   agent's cursor, annotations, what it says and a Stop button. Excluded from
//!   screen capture on macOS and Windows, so the model never sees it.
//! - `settings`: a normal window.

use std::sync::atomic::Ordering;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::state::AppState;

const HUD_W: f64 = 680.0;
const HUD_H: f64 = 72.0;

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let compositing = compositing_available();
    let hud = WebviewWindowBuilder::new(app, "hud", WebviewUrl::App("hud.html".into()))
        .title("Swoop")
        .inner_size(HUD_W, HUD_H)
        // Undecorated, so nobody can drag its edges; GTK ignores size changes otherwise.
        .resizable(true)
        .decorations(false)
        .transparent(compositing)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible_on_all_workspaces(true)
        .content_protected(true)
        .visible(false)
        .build()?;
    place_hud(&hud);

    let monitor = app.primary_monitor()?;
    let mut overlay =
        WebviewWindowBuilder::new(app, "overlay", WebviewUrl::App("overlay.html".into()))
            .title("Swoop overlay")
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .visible_on_all_workspaces(true)
            .content_protected(true)
            .focusable(false)
            .focused(false)
            .resizable(true)
            .visible(false);
    let full = compositing;
    overlay = match (&monitor, full) {
        (Some(m), true) => {
            let scale = m.scale_factor();
            let (pos, size) = (m.position(), m.size());
            overlay
                .position(pos.x as f64 / scale, pos.y as f64 / scale)
                .inner_size(size.width as f64 / scale, size.height as f64 / scale)
        }
        _ => {
            // No compositor (or no monitor info): a small status window instead of a
            // transparent layer, which would paint the whole screen black.
            let width = 460.0;
            let x = monitor
                .as_ref()
                .map(|m| {
                    m.position().x as f64 / m.scale_factor()
                        + (m.size().width as f64 / m.scale_factor() - width) / 2.0
                })
                .unwrap_or(200.0);
            overlay.position(x, 12.0).inner_size(width, 150.0)
        }
    };
    let overlay = overlay.build()?;
    let full = full && monitor.is_some();
    // On Linux this must wait until the window is shown (tao panics on a window GTK
    // hasn't realized yet); `show_overlay` applies it every time.
    #[cfg(not(target_os = "linux"))]
    if full {
        overlay.set_ignore_cursor_events(true)?;
    }
    #[cfg(target_os = "linux")]
    let _ = &overlay;
    app.state::<AppState>()
        .overlay_full
        .store(full, Ordering::SeqCst);
    Ok(())
}

#[cfg(target_os = "linux")]
fn compositing_available() -> bool {
    // A transparent window needs a compositing window manager on X11.
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return true;
    }
    gtk::gdk::Screen::default().is_none_or(|s| s.is_composited())
}

#[cfg(not(target_os = "linux"))]
fn compositing_available() -> bool {
    true
}

fn place_hud(hud: &WebviewWindow) {
    // Centered horizontally, a quarter of the way down: where the eye already is.
    if let Ok(Some(m)) = hud.primary_monitor() {
        let scale = m.scale_factor();
        let (pos, size) = (m.position(), m.size());
        let w = size.width as f64 / scale;
        let h = size.height as f64 / scale;
        let _ = hud.set_position(tauri::LogicalPosition::new(
            pos.x as f64 / scale + (w - HUD_W) / 2.0,
            pos.y as f64 / scale + h * 0.24,
        ));
    } else {
        let _ = hud.center();
    }
}

pub fn show_hud(app: &AppHandle) {
    if let Some(hud) = app.get_webview_window("hud") {
        let _ = hud.show();
        let _ = hud.set_focus();
        let _ = app.emit_to("hud", "swoop:hud-shown", ());
    }
    // A task is likely in a few seconds: connect to the model meanwhile.
    if let Some(h) = app.state::<AppState>().handle() {
        h.warm_up();
    }
}

pub fn hide_hud(app: &AppHandle) {
    if let Some(hud) = app.get_webview_window("hud") {
        if hud.is_visible().unwrap_or(false) {
            let _ = hud.hide();
            give_focus_back(app);
        }
    }
}

pub fn toggle_hud(app: &AppHandle) {
    match app.get_webview_window("hud") {
        Some(hud) if hud.is_visible().unwrap_or(false) => hide_hud(app),
        Some(_) => show_hud(app),
        None => {}
    }
}

/// Return the keyboard to the app the person was using before the command bar.
fn give_focus_back(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        // An accessory app keeps focus after its window hides; hiding the app hands
        // it back. That also hides the overlay, so show it again if it was up.
        let _ = app.hide();
        if app
            .state::<AppState>()
            .overlay_visible
            .load(Ordering::SeqCst)
        {
            if let Some(o) = app.get_webview_window("overlay") {
                let _ = o.show();
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

pub fn show_overlay(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.overlay_visible.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(o) = app.get_webview_window("overlay") {
        let _ = o.show();
        if state.overlay_full.load(Ordering::SeqCst) {
            let _ = o.set_ignore_cursor_events(true);
        }
    }
}

pub fn hide_overlay(app: &AppHandle) {
    let state = app.state::<AppState>();
    state.overlay_visible.store(false, Ordering::SeqCst);
    state.interactive.lock().unwrap().clear();
    if let Some(o) = app.get_webview_window("overlay") {
        let _ = o.hide();
    }
    let _ = app.emit("swoop:overlay-hidden", ());
}

/// Without a compositor the overlay is a small solid window. If Swoop is about to
/// click under it, move it to the other end of the screen.
pub fn dodge_compact_overlay(app: &AppHandle, x: f64, y: f64) {
    if app.state::<AppState>().overlay_full.load(Ordering::SeqCst) {
        return;
    }
    let Some(o) = app.get_webview_window("overlay") else {
        return;
    };
    let (Ok(pos), Ok(size), Ok(Some(m))) =
        (o.outer_position(), o.outer_size(), o.current_monitor())
    else {
        return;
    };
    // Compact mode only happens on X11, where mouse coordinates are physical pixels.
    let margin = 40.0;
    let inside = x >= pos.x as f64 - margin
        && x <= (pos.x + size.width as i32) as f64 + margin
        && y >= pos.y as f64 - margin
        && y <= (pos.y + size.height as i32) as f64 + margin;
    if !inside {
        return;
    }
    let top = m.position().y + 12;
    let bottom = m.position().y + m.size().height as i32 - size.height as i32 - 60;
    let new_y = if pos.y <= top + 4 { bottom } else { top };
    let _ = o.set_position(tauri::PhysicalPosition::new(pos.x, new_y));
}

pub fn open_settings(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        return;
    }
    match WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("settings.html".into()))
        .title("Swoop")
        .inner_size(720.0, 780.0)
        .min_inner_size(560.0, 480.0)
        .center()
        .build()
    {
        Ok(w) => {
            let _ = w.set_focus();
        }
        Err(e) => tracing::error!("cannot open settings: {e}"),
    }
}

/// The overlay lets every click through, except on its own buttons. Watch where
/// the pointer is and switch that on and off. Never while Swoop moves the mouse.
pub fn spawn_region_watcher(app: AppHandle) {
    std::thread::Builder::new()
        .name("swoop-overlay-regions".into())
        .spawn(move || {
            let mut ignoring = true;
            loop {
                std::thread::sleep(Duration::from_millis(40));
                let state = app.state::<AppState>();
                if !state.overlay_full.load(Ordering::SeqCst) {
                    continue;
                }
                let Some(overlay) = app.get_webview_window("overlay") else {
                    continue;
                };
                if !state.overlay_visible.load(Ordering::SeqCst) {
                    ignoring = true;
                    continue;
                }
                let rects = state.interactive.lock().unwrap().clone();
                let agent_moving = state
                    .handle()
                    .is_some_and(|h| h.control().agent_input_active());
                let inside = !agent_moving
                    && !rects.is_empty()
                    && match (
                        app.cursor_position(),
                        overlay.outer_position(),
                        overlay.scale_factor(),
                    ) {
                        (Ok(c), Ok(o), Ok(s)) => {
                            let (x, y) = ((c.x - o.x as f64) / s, (c.y - o.y as f64) / s);
                            rects.iter().any(|r| r.contains(x, y))
                        }
                        _ => false,
                    };
                if inside == ignoring {
                    ignoring = !inside;
                    let _ = overlay.set_ignore_cursor_events(ignoring);
                }
            }
        })
        .expect("spawn overlay watcher");
}
