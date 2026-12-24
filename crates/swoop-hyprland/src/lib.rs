//! # swoop-hyprland
//!
//! Wayland gives apps no way to ask where the pointer is, which window is active or
//! where it sits. Hyprland answers all three on its request socket (the one
//! `hyprctl` uses). Everything here only reads.
//!
//! Positions are in Hyprland's layout coordinates: logical pixels, after the
//! monitor's scale.

#![cfg(all(unix, not(target_os = "macos")))]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use swoop_core::Rect;

const TIMEOUT: Duration = Duration::from_millis(500);

fn socket() -> Option<PathBuf> {
    let instance = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").filter(|v| !v.is_empty())?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(
        PathBuf::from(runtime)
            .join("hypr")
            .join(instance)
            .join(".socket.sock"),
    )
}

/// Is this a Hyprland session?
pub fn available() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        && socket().is_some_and(|p| p.exists())
}

fn request(what: &str) -> Result<String, String> {
    let path = socket().ok_or("not a Hyprland session")?;
    let ask = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(&path)?;
        s.set_read_timeout(Some(TIMEOUT))?;
        s.set_write_timeout(Some(TIMEOUT))?;
        s.write_all(what.as_bytes())?;
        let mut answer = String::new();
        s.read_to_string(&mut answer)?;
        Ok(answer)
    };
    ask().map_err(|e| format!("Hyprland did not answer {what:?}: {e}"))
}

fn json<T: for<'a> Deserialize<'a>>(what: &str) -> Result<T, String> {
    serde_json::from_str(&request(what)?)
        .map_err(|e| format!("unexpected answer from Hyprland to {what:?}: {e}"))
}

/// The pointer.
pub fn cursor() -> Result<(i32, i32), String> {
    #[derive(Deserialize)]
    struct Pos {
        x: f64,
        y: f64,
    }
    let p: Pos = json("j/cursorpos")?;
    Ok((p.x.round() as i32, p.y.round() as i32))
}

#[derive(Debug, Clone, Deserialize)]
pub struct Monitor {
    pub name: String,
    x: i32,
    y: i32,
    /// Real pixels, before rotation.
    width: u32,
    height: u32,
    scale: f64,
    #[serde(default)]
    transform: u8,
    #[serde(default)]
    pub focused: bool,
}

impl Monitor {
    /// Where the monitor sits in the layout.
    pub fn rect(&self) -> Rect {
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        // Odd transforms are the 90° and 270° rotations.
        let (w, h) = if self.transform % 2 == 1 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        Rect {
            x: self.x,
            y: self.y,
            width: (w as f64 / scale).round() as u32,
            height: (h as f64 / scale).round() as u32,
        }
    }
}

pub fn monitors() -> Result<Vec<Monitor>, String> {
    json("j/monitors")
}

/// The box around all monitors.
pub fn layout(monitors: &[Monitor]) -> Option<Rect> {
    let rects: Vec<Rect> = monitors.iter().map(Monitor::rect).collect();
    let x = rects.iter().map(|r| r.x).min()?;
    let y = rects.iter().map(|r| r.y).min()?;
    let right = rects.iter().map(|r| r.x + r.width as i32).max()?;
    let bottom = rects.iter().map(|r| r.y + r.height as i32).max()?;
    Some(Rect {
        x,
        y,
        width: (right - x) as u32,
        height: (bottom - y) as u32,
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct Window {
    pub pid: i64,
    #[serde(default)]
    pub title: String,
    at: (i32, i32),
    size: (u32, u32),
}

impl Window {
    pub fn rect(&self) -> Rect {
        Rect {
            x: self.at.0,
            y: self.at.1,
            width: self.size.0,
            height: self.size.1,
        }
    }
}

/// The window with the keyboard focus; `None` on an empty workspace.
pub fn active_window() -> Result<Option<Window>, String> {
    let v: serde_json::Value = json("j/activewindow")?;
    if v.get("pid").is_none() {
        return Ok(None);
    }
    serde_json::from_value(v)
        .map(Some)
        .map_err(|e| format!("unexpected window from Hyprland: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(json: &str) -> Monitor {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_scaled_monitor_is_measured_in_logical_pixels() {
        let m = monitor(r#"{"name":"a","x":0,"y":0,"width":1920,"height":1080,"scale":1.5}"#);
        let r = m.rect();
        assert_eq!((r.width, r.height), (1280, 720));
    }

    #[test]
    fn a_rotated_monitor_swaps_its_sides() {
        let m = monitor(
            r#"{"name":"a","x":0,"y":0,"width":1920,"height":1080,"scale":1.0,"transform":1}"#,
        );
        let r = m.rect();
        assert_eq!((r.width, r.height), (1080, 1920));
    }

    #[test]
    fn the_layout_covers_monitors_left_of_the_origin() {
        let all = [
            monitor(r#"{"name":"a","x":0,"y":0,"width":1920,"height":1080,"scale":1.5}"#),
            monitor(r#"{"name":"b","x":-1000,"y":100,"width":1000,"height":800,"scale":1.0}"#),
        ];
        let r = layout(&all).unwrap();
        assert_eq!((r.x, r.y, r.width, r.height), (-1000, 0, 2280, 900));
        assert!(layout(&[]).is_none());
    }
}
