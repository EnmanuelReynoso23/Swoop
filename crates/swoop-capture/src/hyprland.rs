//! Screen capture on Hyprland with `grim`.
//!
//! `xcap` goes through the desktop portal on Wayland, which asks the person each
//! time and passes the picture through a file. `grim` uses the compositor's own
//! protocol and writes to a pipe, so frames still never touch the disk.

use std::process::{Command, Stdio};

use image::RgbaImage;
use swoop_core::Rect;
use swoop_hyprland::{monitors, Monitor};

use crate::Grabber;

pub struct GrimGrabber {
    index: Option<usize>,
}

impl GrimGrabber {
    /// `index`: position in Hyprland's monitor list; `None` = the focused monitor.
    pub fn new(index: Option<usize>) -> Result<Self, String> {
        let g = Self { index };
        g.monitor()?;
        Ok(g)
    }

    /// Asked for every frame: the focus, scale or layout may have changed.
    fn monitor(&self) -> Result<Monitor, String> {
        let mut all = monitors()?;
        let i = match self.index {
            Some(i) if i < all.len() => i,
            Some(i) => return Err(format!("no monitor #{i}")),
            None => all.iter().position(|m| m.focused).unwrap_or(0),
        };
        if all.is_empty() {
            return Err("no monitors found".into());
        }
        Ok(all.swap_remove(i))
    }
}

impl Grabber for GrimGrabber {
    fn grab(&mut self) -> Result<(RgbaImage, Rect), String> {
        let m = self.monitor()?;
        let out = Command::new("grim")
            .args(["-t", "ppm", "-o", &m.name, "-"])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run grim (install the grim package): {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "capture failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok((parse_ppm(&out.stdout)?, m.rect()))
    }
}

/// Binary PPM with 8 bits per channel, as grim writes it.
fn parse_ppm(data: &[u8]) -> Result<RgbaImage, String> {
    let bad = || "grim returned an image Swoop cannot read".to_string();
    let mut fields = [0u32; 3];
    let mut rest = data.strip_prefix(b"P6").ok_or_else(bad)?;
    for f in &mut fields {
        let start = rest
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .ok_or_else(bad)?;
        rest = &rest[start..];
        let end = rest
            .iter()
            .position(|b| b.is_ascii_whitespace())
            .ok_or_else(bad)?;
        *f = std::str::from_utf8(&rest[..end])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(bad)?;
        rest = &rest[end..];
    }
    let [w, h, max] = fields;
    // One whitespace byte separates the header from the pixels.
    let rgb = rest.get(1..).ok_or_else(bad)?;
    if max != 255 || w == 0 || h == 0 || rgb.len() as u64 != w as u64 * h as u64 * 3 {
        return Err(bad());
    }
    let mut rgba = Vec::with_capacity(rgb.len() / 3 * 4);
    for p in rgb.chunks_exact(3) {
        rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
    }
    RgbaImage::from_raw(w, h, rgba).ok_or_else(bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_grim_output() {
        let img = parse_ppm(b"P6\n2 1\n255\n\x01\x02\x03\n\x0b\x0c").unwrap();
        assert_eq!(img.dimensions(), (2, 1));
        assert_eq!(img.get_pixel(0, 0).0, [1, 2, 3, 255]);
        // A pixel that looks like whitespace is still a pixel.
        assert_eq!(img.get_pixel(1, 0).0, [10, 11, 12, 255]);
    }

    #[test]
    fn rejects_truncated_or_foreign_data() {
        for d in [
            &b"P6\n2 1\n255\n\x01\x02"[..],
            b"P6 2",
            b"P6",
            b"",
            b"\x89PNG",
        ] {
            assert!(parse_ppm(d).is_err());
        }
    }
}
