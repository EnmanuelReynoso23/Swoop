//! # swoop-capture
//!
//! Continuous screen capture. Instead of the classic "act, then ask for a screenshot"
//! loop, a background thread keeps capturing the screen while a task runs, so:
//!
//! * a fresh frame is ready the moment the model needs one, and
//! * after an action, Swoop knows when the screen has **settled** (two consecutive
//!   frames nearly identical) instead of sleeping a fixed time. Fast apps settle in
//!   about 150 ms; slow pages get up to the timeout.
//!
//! Frames stay in memory only. They are downscaled and JPEG-encoded just before
//! being sent, and never written to disk.

#[cfg(all(unix, not(target_os = "macos")))]
mod hyprland;

use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use swoop_core::{Frame, FrameTiming, Rect, Screen};

pub const THUMB_W: u32 = 96;
pub const THUMB_H: u32 = 54;

/// Something that can capture the screen. Created on the capture thread.
pub trait Grabber {
    fn grab(&mut self) -> Result<(RgbaImage, Rect), String>;
}

/// Builds a [`Grabber`] on the capture thread (platform capture handles are often not `Send`).
pub type GrabberFactory = Arc<dyn Fn() -> Result<Box<dyn Grabber>, String> + Send + Sync>;

/// The best way to capture this session's screen: `grim` on Hyprland, `xcap` elsewhere.
/// `index`: position in the monitor list; `None` = the main monitor.
pub fn screen_grabber(index: Option<usize>) -> GrabberFactory {
    #[cfg(all(unix, not(target_os = "macos")))]
    if swoop_hyprland::available() {
        return Arc::new(move || {
            Ok(Box::new(hyprland::GrimGrabber::new(index)?) as Box<dyn Grabber>)
        });
    }
    XcapGrabber::factory(index)
}

/// Captures one monitor with `xcap` (macOS, Windows, Linux X11).
pub struct XcapGrabber {
    monitor: xcap::Monitor,
}

impl XcapGrabber {
    /// `index`: position in the monitor list; `None` = the primary monitor.
    pub fn new(index: Option<usize>) -> Result<Self, String> {
        let monitors = xcap::Monitor::all().map_err(|e| format!("cannot list monitors: {e}"))?;
        if monitors.is_empty() {
            return Err("no monitors found".into());
        }
        let monitor = match index {
            Some(i) => monitors
                .into_iter()
                .nth(i)
                .ok_or_else(|| format!("no monitor #{i}"))?,
            None => {
                let primary = monitors
                    .iter()
                    .position(|m| m.is_primary().unwrap_or(false))
                    .unwrap_or(0);
                monitors.into_iter().nth(primary).expect("non-empty")
            }
        };
        Ok(Self { monitor })
    }

    pub fn factory(index: Option<usize>) -> GrabberFactory {
        Arc::new(move || Ok(Box::new(XcapGrabber::new(index)?) as Box<dyn Grabber>))
    }
}

impl Grabber for XcapGrabber {
    fn grab(&mut self) -> Result<(RgbaImage, Rect), String> {
        let m = &self.monitor;
        let rect = Rect {
            x: m.x().map_err(|e| e.to_string())?,
            y: m.y().map_err(|e| e.to_string())?,
            width: m.width().map_err(|e| e.to_string())?,
            height: m.height().map_err(|e| e.to_string())?,
        };
        let img = m
            .capture_image()
            .map_err(|e| format!("capture failed: {e}"))?;
        Ok((img, rect))
    }
}

/// A raw capture, before downscaling and encoding.
#[derive(Clone)]
struct Raw {
    seq: u64,
    at: Instant,
    /// How long the grab took.
    grab: Duration,
    image: Arc<RgbaImage>,
    monitor: Rect,
    thumb: Arc<Vec<u8>>,
}

/// A tiny grayscale fingerprint used to detect change cheaply.
pub fn thumbnail(img: &RgbaImage) -> Vec<u8> {
    let (w, h) = img.dimensions();
    let mut out = Vec::with_capacity((THUMB_W * THUMB_H) as usize);
    if w == 0 || h == 0 {
        return vec![0; (THUMB_W * THUMB_H) as usize];
    }
    for ty in 0..THUMB_H {
        for tx in 0..THUMB_W {
            // Average 4 samples inside each cell.
            let mut sum = 0u32;
            for (fx, fy) in [(1u64, 1u64), (3, 1), (1, 3), (3, 3)] {
                let x = ((tx as u64 * 4 + fx) * w as u64 / (THUMB_W as u64 * 4)).min(w as u64 - 1)
                    as u32;
                let y = ((ty as u64 * 4 + fy) * h as u64 / (THUMB_H as u64 * 4)).min(h as u64 - 1)
                    as u32;
                let p = img.get_pixel(x, y).0;
                sum += (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000;
            }
            out.push((sum / 4) as u8);
        }
    }
    out
}

/// Mean absolute difference (0–255) between two thumbnails.
pub fn diff(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 255.0;
    }
    let total: u64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| (*x as i16 - *y as i16).unsigned_abs() as u64)
        .sum();
    total as f64 / a.len() as f64
}

#[derive(Debug, Clone)]
pub struct CaptureConfig {
    pub fps: f64,
    /// Downscale wider frames to this width. 0 = send the full resolution.
    pub max_width: u32,
    pub jpeg_quality: u8,
    /// Send lossless PNG instead of JPEG (only the naive benchmark harness does).
    pub png: bool,
    /// Mean thumbnail difference below which two frames count as "the same".
    pub settle_threshold: f64,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            fps: 12.0,
            max_width: 1280,
            jpeg_quality: 70,
            png: false,
            settle_threshold: 0.8,
        }
    }
}

struct Shared {
    latest: Mutex<Option<Raw>>,
    new_frame: Condvar,
    active: AtomicBool,
    stop: AtomicBool,
    wake: Condvar,
    wake_lock: Mutex<()>,
    seq: AtomicU64,
    last_error: Mutex<Option<String>>,
    /// Set by `mark_before`, used once by `settled`.
    before: Mutex<Option<(Instant, Arc<RgbaImage>)>>,
}

/// The continuous capturer. Implements [`swoop_core::Screen`].
pub struct CaptureScreen {
    cfg: CaptureConfig,
    shared: Arc<Shared>,
    factory: GrabberFactory,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl CaptureScreen {
    pub fn new(cfg: CaptureConfig, factory: GrabberFactory) -> Self {
        let shared = Arc::new(Shared {
            latest: Mutex::new(None),
            new_frame: Condvar::new(),
            active: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            wake: Condvar::new(),
            wake_lock: Mutex::new(()),
            seq: AtomicU64::new(0),
            last_error: Mutex::new(None),
            before: Mutex::new(None),
        });
        let screen = Self {
            cfg,
            shared,
            factory,
            thread: Mutex::new(None),
        };
        screen.spawn();
        screen
    }

    /// Remember the screen as it is now, before an action, so the next
    /// [`Screen::settled`] waits (a little) for the action's first visible effect
    /// instead of returning the unchanged screen. Only grabs, never encodes.
    pub fn mark_before(&self) -> Result<(), String> {
        let recent = self
            .shared
            .latest
            .lock()
            .unwrap()
            .as_ref()
            .filter(|r| r.at.elapsed() < Duration::from_millis(100))
            .map(|r| r.image.clone());
        let image = match recent {
            Some(i) => i,
            None => self.grab_now()?.image,
        };
        *self.shared.before.lock().unwrap() = Some((Instant::now(), image));
        Ok(())
    }

    /// A close-up of `area` (OS input coordinates) from the current screen at
    /// full resolution, scaled to fit `fit` (width, height) with its aspect
    /// ratio kept, so small text becomes readable. Never stored.
    pub fn zoom(&self, area: Rect, fit: (u32, u32)) -> Result<Frame, String> {
        let recent = self
            .shared
            .latest
            .lock()
            .unwrap()
            .clone()
            .filter(|r| r.at.elapsed() < Duration::from_millis(100));
        let raw = match recent {
            Some(r) => r,
            None => self.grab_now()?,
        };
        let m = raw.monitor;
        let (iw, ih) = raw.image.dimensions();
        // OS coordinates to image pixels (they differ on HiDPI screens).
        let sx = iw as f64 / m.width.max(1) as f64;
        let sy = ih as f64 / m.height.max(1) as f64;
        let x0 = (((area.x - m.x) as f64 * sx).floor().max(0.0) as u32).min(iw - 1);
        let y0 = (((area.y - m.y) as f64 * sy).floor().max(0.0) as u32).min(ih - 1);
        let x1 = ((((area.x - m.x) as f64 + area.width as f64) * sx).ceil() as u32).min(iw);
        let y1 = ((((area.y - m.y) as f64 + area.height as f64) * sy).ceil() as u32).min(ih);
        let (cw, ch) = (x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1));
        let crop = image::imageops::crop_imm(raw.image.as_ref(), x0, y0, cw, ch).to_image();
        let scale = (fit.0 as f64 / cw as f64).min(fit.1 as f64 / ch as f64);
        let (tw, th) = (
            ((cw as f64 * scale).round() as u32).max(1),
            ((ch as f64 * scale).round() as u32).max(1),
        );
        let pixels = downscale(&crop, tw, th)?;
        let img = RgbaImage::from_raw(tw, th, pixels).ok_or("zoom: bad image size")?;
        encode_frame(
            raw.seq,
            raw.at,
            &img,
            area,
            0,
            Encoding::Jpeg(self.cfg.jpeg_quality),
        )
    }

    /// Check that capture works at all (permissions, display). Captures one frame.
    pub fn probe(factory: &GrabberFactory) -> Result<Rect, String> {
        let mut g = factory()?;
        g.grab().map(|(_, r)| r)
    }

    fn interval(&self) -> Duration {
        Duration::from_secs_f64(1.0 / self.cfg.fps.clamp(0.5, 60.0))
    }

    fn spawn(&self) {
        let shared = self.shared.clone();
        let factory = self.factory.clone();
        let interval = self.interval();
        let handle = thread::Builder::new()
            .name("swoop-capture".into())
            .spawn(move || {
                let mut grabber: Option<Box<dyn Grabber>> = None;
                while !shared.stop.load(Ordering::SeqCst) {
                    if !shared.active.load(Ordering::SeqCst) {
                        let guard = shared.wake_lock.lock().unwrap();
                        let _ = shared
                            .wake
                            .wait_timeout(guard, Duration::from_millis(250))
                            .unwrap();
                        continue;
                    }
                    let started = Instant::now();
                    if grabber.is_none() {
                        match factory() {
                            Ok(g) => grabber = Some(g),
                            Err(e) => {
                                *shared.last_error.lock().unwrap() = Some(e);
                                thread::sleep(Duration::from_millis(500));
                                continue;
                            }
                        }
                    }
                    let grab_start = Instant::now();
                    match grabber.as_mut().expect("set above").grab() {
                        Ok((img, monitor)) => {
                            let raw = Raw {
                                seq: shared.seq.fetch_add(1, Ordering::SeqCst) + 1,
                                at: Instant::now(),
                                grab: grab_start.elapsed(),
                                thumb: Arc::new(thumbnail(&img)),
                                image: Arc::new(img),
                                monitor,
                            };
                            *shared.latest.lock().unwrap() = Some(raw);
                            shared.new_frame.notify_all();
                            *shared.last_error.lock().unwrap() = None;
                        }
                        Err(e) => {
                            tracing::warn!("capture error: {e}");
                            *shared.last_error.lock().unwrap() = Some(e);
                            grabber = None; // monitor layout may have changed
                        }
                    }
                    if let Some(rest) = interval.checked_sub(started.elapsed()) {
                        thread::sleep(rest);
                    }
                }
            })
            .expect("spawn capture thread");
        *self.thread.lock().unwrap() = Some(handle);
    }

    /// Wait until the capture thread publishes a frame captured after `after`, or
    /// until `deadline`. Never captures by itself.
    fn frame_after(&self, after: Instant, deadline: Instant) -> Option<Raw> {
        let mut latest = self.shared.latest.lock().unwrap();
        loop {
            if let Some(raw) = latest.as_ref() {
                if raw.at > after {
                    return Some(raw.clone());
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            latest = self
                .shared
                .new_frame
                .wait_timeout(latest, deadline - now)
                .unwrap()
                .0;
        }
    }

    /// Wait for a frame captured after `after`, up to `timeout`. If the thread is not
    /// producing (inactive or failing), capture one directly.
    fn wait_newer(&self, after: Instant, timeout: Duration) -> Result<Raw, String> {
        match self.frame_after(after, Instant::now() + timeout) {
            Some(raw) => Ok(raw),
            None => self.grab_now(),
        }
    }

    fn grab_now(&self) -> Result<Raw, String> {
        if let Some(e) = self.shared.last_error.lock().unwrap().clone() {
            if !self.shared.active.load(Ordering::SeqCst) {
                tracing::debug!("previous capture error: {e}");
            }
        }
        let mut g = (self.factory)()?;
        let grab_start = Instant::now();
        let (img, monitor) = g.grab()?;
        let raw = Raw {
            seq: self.shared.seq.fetch_add(1, Ordering::SeqCst) + 1,
            at: Instant::now(),
            grab: grab_start.elapsed(),
            thumb: Arc::new(thumbnail(&img)),
            image: Arc::new(img),
            monitor,
        };
        *self.shared.latest.lock().unwrap() = Some(raw.clone());
        Ok(raw)
    }

    fn encode(&self, raw: &Raw) -> Result<Frame, String> {
        let mut frame = encode_frame(
            raw.seq,
            raw.at,
            &raw.image,
            raw.monitor,
            self.cfg.max_width,
            if self.cfg.png {
                Encoding::Png
            } else {
                Encoding::Jpeg(self.cfg.jpeg_quality)
            },
        )?;
        frame.timing.grab = raw.grab;
        Ok(frame)
    }

    fn fresh_blocking(&self) -> Result<Frame, String> {
        let raw = self.wait_newer(
            Instant::now(),
            self.interval() * 3 + Duration::from_millis(300),
        )?;
        self.encode(&raw)
    }

    fn settled_blocking(&self, timeout: Duration) -> Result<Frame, String> {
        // The screen from just before the action, if the caller marked it.
        let entry = Instant::now();
        let before = self
            .shared
            .before
            .lock()
            .unwrap()
            .take()
            .filter(|(at, _)| entry.saturating_duration_since(*at) < BEFORE_MAX_AGE)
            .map(|(_, image)| image);
        // Give the app a moment to react to the input before judging.
        thread::sleep(Duration::from_millis(60));
        let deadline = Instant::now() + timeout;
        // While nothing has changed since the action, keep watching this long:
        // a dialog or menu can take most of a second to appear.
        let quiet_until = (entry + QUIET_WAIT).min(deadline);
        let threshold = self.cfg.settle_threshold;
        let step = self.interval() * 3 + Duration::from_millis(300);
        let mut prev = self.wait_newer(Instant::now(), step.min(timeout))?;
        // Any pixel counts: a moved selection or one typed digit is a change,
        // though too small for the thumbnail.
        let differs = |r: &Raw| {
            before
                .as_ref()
                .is_none_or(|b| b.as_raw() != r.image.as_raw())
        };
        // When the action's first effect showed up, and since when the screen
        // has been still.
        let mut changed_at = differs(&prev).then_some(prev.at);
        let mut still_since = prev.at;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let until = deadline.min(now + step);
            let cur = match self.frame_after(prev.at, until) {
                Some(cur) => cur,
                // Out of time: the newest frame we have is the answer. No extra
                // capture here, so a timeout costs exactly the timeout.
                None if until >= deadline => break,
                // The thread stalled for a whole step: capture directly.
                None => self.grab_now()?,
            };
            if changed_at.is_none() && differs(&cur) {
                changed_at = Some(cur.at);
                still_since = cur.at;
            }
            let still = diff(&prev.thumb, &cur.thumb) <= threshold;
            if !still {
                still_since = cur.at;
            }
            // An app that took a while to react is busy: LibreOffice shows a
            // dialog's frame first and draws its contents a moment later. Then
            // wait for a longer stillness.
            let slow =
                changed_at.is_some_and(|t| t.saturating_duration_since(entry) >= SLOW_REACTION);
            let long_enough = !slow || cur.at.saturating_duration_since(still_since) >= SLOW_STILL;
            if still && long_enough && (changed_at.is_some() || Instant::now() >= quiet_until) {
                return self.encode(&cur);
            }
            prev = cur;
        }
        self.encode(&prev)
    }
}

/// A baseline from [`CaptureScreen::mark_before`] older than this is ignored.
const BEFORE_MAX_AGE: Duration = Duration::from_secs(30);
/// How long `settled` waits for an action's first visible effect.
const QUIET_WAIT: Duration = Duration::from_millis(900);
/// An action whose first effect shows up this late hit a busy app...
const SLOW_REACTION: Duration = Duration::from_millis(250);
/// ...so its screen must then stay still this long before it counts as settled.
const SLOW_STILL: Duration = Duration::from_millis(250);

/// How a frame is encoded for the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// JPEG at this quality (10–100).
    Jpeg(u8),
    /// Lossless PNG: large and slow, used only to benchmark a naive harness.
    Png,
}

/// Downscale RGBA pixels with a SIMD bilinear filter (averages every source pixel,
/// so thin text stays readable).
pub fn downscale(img: &RgbaImage, width: u32, height: u32) -> Result<Vec<u8>, String> {
    use fast_image_resize::{images::Image, images::ImageRef, FilterType, PixelType};
    use fast_image_resize::{ResizeAlg, ResizeOptions, Resizer};
    let (w, h) = img.dimensions();
    let src = ImageRef::new(w, h, img.as_raw(), PixelType::U8x4).map_err(|e| e.to_string())?;
    let mut dst = Image::new(width, height, PixelType::U8x4);
    Resizer::new()
        .resize(
            &src,
            &mut dst,
            &ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear)),
        )
        .map_err(|e| format!("downscaling failed: {e}"))?;
    Ok(dst.into_vec())
}

/// Downscale to `max_width` (0 = keep the full size) and encode.
pub fn encode_frame(
    seq: u64,
    at: Instant,
    img: &RgbaImage,
    monitor: Rect,
    max_width: u32,
    encoding: Encoding,
) -> Result<Frame, String> {
    let started = Instant::now();
    let (w, h) = img.dimensions();
    let scaled;
    let (sw, sh, rgba): (u32, u32, &[u8]) = if max_width > 0 && w > max_width {
        let nh = ((h as u64 * max_width as u64) / w as u64).max(1) as u32;
        scaled = downscale(img, max_width, nh)?;
        (max_width, nh, &scaled)
    } else {
        (w, h, img.as_raw())
    };
    let mut buf = Vec::with_capacity((sw * sh / 4) as usize);
    match encoding {
        Encoding::Jpeg(quality) => {
            let (ew, eh) = (
                u16::try_from(sw).map_err(|_| "frame too wide for JPEG".to_string())?,
                u16::try_from(sh).map_err(|_| "frame too tall for JPEG".to_string())?,
            );
            jpeg_encoder::Encoder::new(&mut buf, quality.clamp(10, 100))
                .encode(rgba, ew, eh, jpeg_encoder::ColorType::Rgba)
                .map_err(|e| format!("JPEG encoding failed: {e}"))?
        }
        Encoding::Png => {
            let rgb: Vec<u8> = rgba
                .chunks_exact(4)
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            PngEncoder::new(Cursor::new(&mut buf))
                .write_image(&rgb, sw, sh, ExtendedColorType::Rgb8)
                .map_err(|e| format!("PNG encoding failed: {e}"))?
        }
    }
    Ok(Frame {
        seq,
        width: sw,
        height: sh,
        monitor,
        captured_at: at,
        image: Arc::new(buf),
        timing: FrameTiming {
            grab: Duration::ZERO,
            encode: started.elapsed(),
        },
        elements: None,
    })
}

impl Drop for CaptureScreen {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        if let Some(h) = self.thread.lock().unwrap().take() {
            let _ = h.join();
        }
    }
}

#[async_trait]
impl Screen for CaptureScreen {
    async fn fresh(&self) -> Result<Frame, String> {
        tokio::task::block_in_place(|| self.fresh_blocking())
    }

    async fn settled(&self, timeout: Duration) -> Result<Frame, String> {
        tokio::task::block_in_place(|| self.settled_blocking(timeout))
    }

    fn mark_before(&self) {
        if let Err(e) = tokio::task::block_in_place(|| CaptureScreen::mark_before(self)) {
            tracing::debug!("no baseline before the action: {e}");
        }
    }

    fn set_active(&self, active: bool) {
        self.shared.active.store(active, Ordering::SeqCst);
        if !active {
            // Drop the last frame: nothing lingers in memory between tasks.
            *self.shared.latest.lock().unwrap() = None;
        }
        self.shared.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// Produces frames that change for the first `changing` grabs, then stay still.
    struct ScriptGrabber {
        n: Arc<AtomicU64>,
        changing: u64,
    }

    impl Grabber for ScriptGrabber {
        fn grab(&mut self) -> Result<(RgbaImage, Rect), String> {
            let n = self.n.fetch_add(1, Ordering::SeqCst);
            let shade = if n < self.changing {
                (n * 40 % 255) as u8
            } else {
                200
            };
            // Small frames: the tests check the settle logic, not encoder speed, and
            // must stay reliable on slow CI runners with unoptimized builds.
            let img = RgbaImage::from_pixel(320, 180, Rgba([shade, shade, shade, 255]));
            Ok((
                img,
                Rect {
                    x: 0,
                    y: 0,
                    width: 320,
                    height: 180,
                },
            ))
        }
    }

    fn screen(changing: u64) -> (CaptureScreen, Arc<AtomicU64>) {
        let n = Arc::new(AtomicU64::new(0));
        let n2 = n.clone();
        let factory: GrabberFactory = Arc::new(move || {
            Ok(Box::new(ScriptGrabber {
                n: n2.clone(),
                changing,
            }) as Box<dyn Grabber>)
        });
        let cfg = CaptureConfig {
            fps: 50.0,
            ..Default::default()
        };
        (CaptureScreen::new(cfg, factory), n)
    }

    #[test]
    fn thumbnails_and_diffs() {
        let a = RgbaImage::from_pixel(200, 100, Rgba([0, 0, 0, 255]));
        let b = RgbaImage::from_pixel(200, 100, Rgba([255, 255, 255, 255]));
        let (ta, tb) = (thumbnail(&a), thumbnail(&b));
        assert_eq!(ta.len(), (THUMB_W * THUMB_H) as usize);
        assert_eq!(diff(&ta, &ta), 0.0);
        assert!(diff(&ta, &tb) > 250.0);
    }

    #[test]
    fn encodes_downscaled_jpeg() {
        let img = RgbaImage::from_pixel(3840, 2160, Rgba([10, 20, 30, 255]));
        let f = encode_frame(
            1,
            Instant::now(),
            &img,
            Rect {
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
            },
            1280,
            Encoding::Jpeg(70),
        )
        .unwrap();
        assert_eq!((f.width, f.height), (1280, 720));
        assert_eq!(&f.image[..2], &[0xFF, 0xD8], "JPEG magic");
        assert_eq!(f.media_type(), "image/jpeg");
        let decoded = image::load_from_memory(&f.image).unwrap();
        assert_eq!(decoded.width(), 1280);
    }

    #[test]
    fn encodes_full_size_png() {
        let img = RgbaImage::from_pixel(640, 360, Rgba([10, 20, 30, 255]));
        let monitor = Rect {
            x: 0,
            y: 0,
            width: 640,
            height: 360,
        };
        let f = encode_frame(1, Instant::now(), &img, monitor, 0, Encoding::Png).unwrap();
        assert_eq!((f.width, f.height), (640, 360), "0 keeps the full size");
        assert_eq!(f.media_type(), "image/png");
        let decoded = image::load_from_memory(&f.image).unwrap().to_rgb8();
        assert_eq!(decoded.get_pixel(5, 5).0, [10, 20, 30], "lossless");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fresh_works_when_inactive_and_active() {
        let (s, _) = screen(0);
        let f = s.fresh().await.unwrap();
        assert_eq!(f.width, 320);
        s.set_active(true);
        let f2 = s.fresh().await.unwrap();
        assert!(f2.seq > f.seq);
        s.set_active(false);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn settles_once_the_screen_stops_changing() {
        let (s, n) = screen(6);
        s.set_active(true);
        let started = Instant::now();
        let timeout = Duration::from_secs(5);
        let f = s.settled(timeout).await.unwrap();
        assert!(
            n.load(Ordering::SeqCst) >= 6,
            "waited through the changing frames"
        );
        // Six changing frames at 50 fps take ~150 ms; anything well under the
        // timeout proves it returned on stability, not by giving up.
        assert!(
            started.elapsed() < timeout - Duration::from_secs(2),
            "returned as soon as stable, took {:?}",
            started.elapsed()
        );
        let img = image::load_from_memory(&f.image).unwrap().to_rgb8();
        assert!(
            img.get_pixel(10, 10).0[0] > 190,
            "the settled frame is the stable one"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn settle_waits_for_a_late_change() {
        // Static for the first 20 grabs (~400 ms at 50 fps), then one change:
        // like a dialog that takes a while to open after a key press.
        let n = Arc::new(AtomicU64::new(0));
        let n2 = n.clone();
        let factory: GrabberFactory =
            Arc::new(move || Ok(Box::new(LateGrabber { n: n2.clone() }) as Box<dyn Grabber>));
        let cfg = CaptureConfig {
            fps: 50.0,
            ..Default::default()
        };
        let s = CaptureScreen::new(cfg, factory);
        s.set_active(true);
        s.mark_before().unwrap();
        let f = s.settled(Duration::from_secs(3)).await.unwrap();
        let img = image::load_from_memory(&f.image).unwrap().to_rgb8();
        assert!(img.get_pixel(10, 10).0[0] > 190, "saw the late change");
    }

    struct LateGrabber {
        n: Arc<AtomicU64>,
    }

    impl Grabber for LateGrabber {
        fn grab(&mut self) -> Result<(RgbaImage, Rect), String> {
            let i = self.n.fetch_add(1, Ordering::SeqCst);
            let v = if i < 20 { 20 } else { 230 };
            Ok((
                RgbaImage::from_pixel(320, 180, Rgba([v, v, v, 255])),
                Rect {
                    x: 0,
                    y: 0,
                    width: 320,
                    height: 180,
                },
            ))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn settle_gives_up_at_timeout_on_constant_change() {
        let (s, n) = screen(u64::MAX);
        s.set_active(true);
        let started = Instant::now();
        let f = s.settled(Duration::from_millis(300)).await.unwrap();
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(300), "{took:?}");
        // Generous upper bound: shared CI runners can stall, but it must not keep
        // waiting for stability that never comes.
        assert!(took < Duration::from_millis(1800), "{took:?}");
        assert!(
            n.load(Ordering::SeqCst) >= 3,
            "kept capturing while waiting"
        );
        assert!(
            f.seq >= 2,
            "returned a frame from the wait, not the first one"
        );
    }
}
