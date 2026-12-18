//! Frames and coordinate mapping.
//!
//! The model sees a downscaled image. It answers with coordinates in that image
//! (or on a 0–1000 grid, for models trained that way). We map them back to the
//! OS input coordinate space of the captured monitor, including its offset in a
//! multi-monitor layout and any HiDPI scaling.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use serde::{Deserialize, Serialize};

/// A rectangle in OS input coordinates (what the mouse uses).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x
            && y >= self.y
            && x < self.x + self.width as i32
            && y < self.y + self.height as i32
    }
}

/// How the model expresses coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordMode {
    /// Pixels of the screenshot the model was shown.
    #[default]
    Pixels,
    /// A 0–1000 grid over the screenshot (Gemini, Qwen3-VL and similar models).
    Normalized1000,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn rounded(self) -> (i32, i32) {
        (self.x.round() as i32, self.y.round() as i32)
    }
}

/// One captured screen image, already encoded the way models receive it.
///
/// Frames live only in memory and are dropped as soon as they leave the
/// context window. Nothing is ever written to disk.
#[derive(Clone)]
pub struct Frame {
    /// Monotonic capture counter.
    pub seq: u64,
    /// Size of the (downscaled) image the model sees.
    pub width: u32,
    pub height: u32,
    /// The captured monitor in OS input coordinates.
    pub monitor: Rect,
    pub captured_at: Instant,
    /// Encoded image bytes: JPEG normally, PNG for the naive benchmark harness.
    pub image: Arc<Vec<u8>>,
    /// How long producing this frame took, for traces.
    pub timing: FrameTiming,
    /// The active window's interactive elements, when accessibility is on.
    pub elements: Option<Arc<crate::a11y::ElementList>>,
}

/// Time spent producing a frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameTiming {
    /// Grabbing the raw pixels from the screen.
    pub grab: Duration,
    /// Downscaling and encoding.
    pub encode: Duration,
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("seq", &self.seq)
            .field("size", &(self.width, self.height))
            .field("monitor", &self.monitor)
            .field("image_bytes", &self.image.len())
            .field(
                "elements",
                &self.elements.as_ref().map(|e| e.elements.len()),
            )
            .finish()
    }
}

impl Frame {
    pub fn base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.image.as_slice())
    }

    /// The MIME type of [`Frame::image`], from its first bytes.
    pub fn media_type(&self) -> &'static str {
        if self.image.starts_with(b"\x89PNG") {
            "image/png"
        } else {
            "image/jpeg"
        }
    }

    /// The coordinate range the model should use, for the system prompt.
    pub fn model_extent(&self, mode: CoordMode) -> (u32, u32) {
        match mode {
            CoordMode::Pixels => (self.width, self.height),
            CoordMode::Normalized1000 => (1000, 1000),
        }
    }

    /// Map a point from model space to OS input coordinates.
    pub fn to_screen(&self, p: Point, mode: CoordMode) -> Point {
        let w = self.width.max(1) as f64;
        let h = self.height.max(1) as f64;
        let (ix, iy) = match mode {
            CoordMode::Pixels => (p.x, p.y),
            CoordMode::Normalized1000 => (p.x / 1000.0 * w, p.y / 1000.0 * h),
        };
        let ix = ix.clamp(0.0, w - 1.0);
        let iy = iy.clamp(0.0, h - 1.0);
        let m = self.monitor;
        Point {
            x: m.x as f64 + ix * m.width as f64 / w,
            y: m.y as f64 + iy * m.height as f64 / h,
        }
    }

    /// Inverse of [`Frame::to_screen`].
    pub fn from_screen(&self, p: Point, mode: CoordMode) -> Point {
        let w = self.width.max(1) as f64;
        let h = self.height.max(1) as f64;
        let m = self.monitor;
        let ix = (p.x - m.x as f64) * w / m.width.max(1) as f64;
        let iy = (p.y - m.y as f64) * h / m.height.max(1) as f64;
        match mode {
            CoordMode::Pixels => Point::new(ix, iy),
            CoordMode::Normalized1000 => Point::new(ix / w * 1000.0, iy / h * 1000.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, monitor: Rect) -> Frame {
        Frame {
            seq: 1,
            width: w,
            height: h,
            monitor,
            captured_at: Instant::now(),
            image: Arc::new(vec![]),
            timing: FrameTiming::default(),
            elements: None,
        }
    }

    #[test]
    fn maps_downscaled_pixels_to_screen() {
        // 4K monitor shown to the model at 1280x720.
        let f = frame(
            1280,
            720,
            Rect {
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
            },
        );
        let p = f.to_screen(Point::new(640.0, 360.0), CoordMode::Pixels);
        assert_eq!(p.rounded(), (1920, 1080));
    }

    #[test]
    fn respects_monitor_offset() {
        // Secondary monitor to the left of the primary one.
        let f = frame(
            1280,
            800,
            Rect {
                x: -2560,
                y: 0,
                width: 2560,
                height: 1600,
            },
        );
        let p = f.to_screen(Point::new(0.0, 0.0), CoordMode::Pixels);
        assert_eq!(p.rounded(), (-2560, 0));
        let p = f.to_screen(Point::new(1279.0, 799.0), CoordMode::Pixels);
        assert_eq!(p.rounded(), (-2, 1598));
    }

    #[test]
    fn maps_normalized_grid() {
        let f = frame(
            1280,
            720,
            Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
        );
        let p = f.to_screen(Point::new(500.0, 500.0), CoordMode::Normalized1000);
        assert_eq!(p.rounded(), (960, 540));
    }

    #[test]
    fn clamps_out_of_range_points() {
        let f = frame(
            100,
            100,
            Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
        );
        let p = f.to_screen(Point::new(-50.0, 500.0), CoordMode::Pixels);
        assert_eq!(p.rounded(), (0, 99));
    }

    #[test]
    fn round_trips() {
        let f = frame(
            1280,
            720,
            Rect {
                x: 100,
                y: 50,
                width: 2560,
                height: 1440,
            },
        );
        for mode in [CoordMode::Pixels, CoordMode::Normalized1000] {
            let p = Point::new(321.0, 123.0);
            let back = f.from_screen(f.to_screen(p, mode), mode);
            assert!((back.x - p.x).abs() < 1e-6 && (back.y - p.y).abs() < 1e-6);
        }
    }
}
