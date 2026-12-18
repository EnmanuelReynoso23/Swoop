//! `swoop-bench micro`: each stage of Swoop's own pipeline, timed on its own.
//!
//! Screen grab, thumbnail and difference (settle detection), encoding for the
//! model, and the input path measured from outside: from Swoop sending a click or
//! text until the target app receives it.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use swoop_capture::{diff, downscale, encode_frame, thumbnail, Encoding, Grabber, XcapGrabber};
use swoop_core::{Action, Control, Executor, MouseButton, Point};
use swoop_input::{EnigoExecutor, InputConfig, DEFAULT_REPEAT_KEY_GAP_MS};

use crate::common::{block, now_unix, Host, Stats, TargetApp};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bench {
    /// e.g. "capture.grab".
    pub name: String,
    pub what: String,
    /// Unit of the stats: "ms", or "chars/s" for typing.
    pub unit: String,
    pub stats: Stats,
    /// Anything else worth keeping (bytes per frame, correctness...).
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicroResult {
    pub kind: String,
    pub version: u32,
    pub unix_time: f64,
    pub host: Host,
    pub benches: Vec<Bench>,
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn bench(name: &str, what: &str, unit: &str, samples: &[f64]) -> Bench {
    Bench {
        name: name.into(),
        what: what.into(),
        unit: unit.into(),
        stats: Stats::of(samples),
        extra: Default::default(),
    }
}

fn time_n(n: usize, mut f: impl FnMut()) -> Vec<f64> {
    f(); // warm up
    (0..n)
        .map(|_| {
            let t = Instant::now();
            f();
            ms(t.elapsed())
        })
        .collect()
}

pub struct MicroOptions {
    pub frames: usize,
    pub clicks: usize,
    /// Skip the input benches (they move the real mouse).
    pub no_input: bool,
    /// The X server key gaps to time clicking and typing with (see
    /// `InputConfig::repeat_key_gap_ms`); the first is reported under the
    /// plain bench names, the others get an `@<n>ms` suffix.
    pub key_gaps: Vec<u32>,
    /// Also time the accessibility tree.
    pub a11y: bool,
}

pub fn run(root: &Path, opts: &MicroOptions) -> Result<MicroResult, String> {
    let mut benches = Vec::new();

    // The target app gives the screen something realistic to capture.
    let mut app = if opts.no_input {
        None
    } else {
        Some(TargetApp::start(root)?)
    };
    if let Some(app) = app.as_mut() {
        app.send("show 7")?;
        app.expect("shown", Duration::from_secs(5))?;
    }

    let mut grabber = XcapGrabber::new(None)?;
    let mut img = None;
    let mut grabs = Vec::new();
    let mut size = (0, 0);
    for i in 0..=opts.frames {
        let t = Instant::now();
        let (frame, _rect) = grabber.grab()?;
        if i > 0 {
            grabs.push(ms(t.elapsed()));
        }
        size = frame.dimensions();
        img = Some(frame);
    }
    let img = img.ok_or("no frame")?;
    eprintln!("captured {}x{}", size.0, size.1);
    let mut b = bench(
        "capture.grab",
        "grab one full frame of the screen (xcap)",
        "ms",
        &grabs,
    );
    b.extra.insert("width".into(), size.0.into());
    b.extra.insert("height".into(), size.1.into());
    benches.push(b);

    let mut thumb_a = Vec::new();
    let samples = time_n(opts.frames, || thumb_a = thumbnail(&img));
    benches.push(bench(
        "settle.thumbnail",
        "grayscale thumbnail used to detect changes",
        "ms",
        &samples,
    ));
    let thumb_b = thumb_a.clone();
    let samples = time_n(opts.frames, || {
        std::hint::black_box(diff(&thumb_a, &thumb_b));
    });
    benches.push(bench(
        "settle.diff",
        "compare two thumbnails",
        "ms",
        &samples,
    ));

    let monitor = swoop_core::Rect {
        x: 0,
        y: 0,
        width: size.0,
        height: size.1,
    };
    let nh = (size.1 as u64 * 1280 / size.0.max(1) as u64) as u32;
    let samples = time_n(opts.frames, || {
        std::hint::black_box(downscale(&img, 1280, nh).unwrap());
    });
    benches.push(bench(
        "encode.downscale_1280",
        "downscale to 1280 px only (part of the next line)",
        "ms",
        &samples,
    ));
    for (name, what, width, encoding) in [
        (
            "encode.jpeg_1280",
            "downscale to 1280 px and encode JPEG q70 (Swoop)",
            1280,
            Encoding::Jpeg(70),
        ),
        (
            "encode.png_full",
            "encode the full frame as PNG (naive harness)",
            0,
            Encoding::Png,
        ),
    ] {
        let mut bytes = 0;
        let n = if matches!(encoding, Encoding::Png) {
            opts.frames.min(10)
        } else {
            opts.frames
        };
        let samples = time_n(n, || {
            let f = encode_frame(1, Instant::now(), &img, monitor, width, encoding).unwrap();
            bytes = f.image.len();
        });
        let mut b = bench(name, what, "ms", &samples);
        b.extra.insert("bytes".into(), bytes.into());
        benches.push(b);
    }

    if let Some(app) = app.as_mut() {
        let gaps = if opts.key_gaps.is_empty() {
            vec![DEFAULT_REPEAT_KEY_GAP_MS]
        } else {
            opts.key_gaps.clone()
        };
        for (i, gap) in gaps.iter().enumerate() {
            let suffix = if i == 0 {
                String::new()
            } else {
                format!("@{gap}ms")
            };
            benches.extend(input_benches(app, opts.clicks, *gap, &suffix)?);
        }
    }

    // Close the Tk app first: the accessibility benches bring up their own.
    drop(app);
    if opts.a11y {
        benches.extend(crate::ground::a11y_benches(root, opts.frames)?);
    }

    Ok(MicroResult {
        kind: "micro".into(),
        version: 1,
        unix_time: now_unix(),
        host: Host::detect(Some(size)),
        benches,
    })
}

fn click(at: (f64, f64)) -> Action {
    Action::Click {
        at: Point::new(at.0, at.1),
        button: MouseButton::Left,
        clicks: 1,
        modifiers: vec![],
        sensitive: false,
    }
}

fn input_benches(
    app: &mut TargetApp,
    clicks: usize,
    gap: u32,
    suffix: &str,
) -> Result<Vec<Bench>, String> {
    let control = Control::new();
    let exec = Arc::new(EnigoExecutor::new(
        InputConfig {
            mouse_speed: 0.0,
            repeat_key_gap_ms: gap,
            ..Default::default()
        },
        control.clone(),
    ));
    let mut out = Vec::new();

    // Click: from asking the executor to the app seeing the press.
    let mut lat = Vec::new();
    let mut missed = 0;
    for i in 0..clicks {
        app.send(&format!("show {}", 100 + i))?;
        let shown = app.expect("shown", Duration::from_secs(5))?;
        std::thread::sleep(Duration::from_millis(60));
        app.drain();
        let t0 = now_unix();
        block(exec.execute(&click((shown.f64(1), shown.f64(2)))))
            .map_err(|e| format!("click failed: {e}"))?;
        match app.expect("click", Duration::from_secs(3)) {
            Ok(ev) => lat.push((ev.f64(0) - t0) * 1000.0),
            Err(_) => missed += 1,
        }
    }
    let mut b = bench(
        &format!("input.click{suffix}"),
        "click: from Swoop's executor to the app receiving the press",
        "ms",
        &lat,
    );
    b.extra.insert("missed".into(), missed.into());
    b.extra.insert("key_gap_ms".into(), gap.into());
    out.push(b);

    // Typing: characters per second until the app holds the exact text.
    let texts = [
        (
            "input.type_ascii",
            "type 200 ASCII characters",
            "The quick brown fox jumps over the lazy dog 0123456789. ".repeat(4)[..200].to_string(),
        ),
        (
            "input.type_spanish",
            "type 60 characters of Spanish with accents",
            "¿Qué tal, señora Muñoz? Él comió acá: café, piñón y jamón. ".to_string(),
        ),
        (
            "input.type_doubled",
            "type 60 characters full of doubled letters and symbols",
            "Mississippi bookkeeper: 1100 llamas, 2 coffee (50% off) €9.99".to_string(),
        ),
    ];
    for (name, what, text) in texts {
        app.send("hide")?;
        app.send("entry")?;
        let entry = app.expect("entry", Duration::from_secs(5))?;
        block(exec.execute(&click((entry.f64(0), entry.f64(1)))))
            .map_err(|e| format!("click failed: {e}"))?;
        std::thread::sleep(Duration::from_millis(100));
        let chars = text.chars().count();
        let t0 = Instant::now();
        block(exec.execute(&Action::TypeText {
            text: text.clone(),
            sensitive: false,
            paced: false,
        }))
        .map_err(|e| format!("typing failed: {e}"))?;
        let sent = t0.elapsed();
        // Poll the field until it holds the whole text (or give up).
        let mut got = String::new();
        let mut done_at = None;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            app.send("text?")?;
            let ev = app.expect("text", Duration::from_secs(3))?;
            got = serde_json::from_str(&ev.fields[0]).unwrap_or_default();
            if got.chars().count() >= chars {
                done_at = Some(t0.elapsed());
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let took = done_at.unwrap_or(t0.elapsed());
        let rate = chars as f64 / took.as_secs_f64();
        let mut b = bench(&format!("{name}{suffix}"), what, "chars/s", &[rate]);
        b.extra.insert("key_gap_ms".into(), gap.into());
        b.extra.insert("chars".into(), chars.into());
        b.extra.insert("ms".into(), ms(took).round().into());
        b.extra
            .insert("executor_ms".into(), ms(sent).round().into());
        b.extra.insert("exact".into(), (got == text).into());
        if got != text {
            // Benchmark text, never a user's: safe to keep for diagnosis.
            b.extra.insert("got".into(), got.clone().into());
        }
        out.push(b);
    }
    app.send("hide")?;
    Ok(out)
}
