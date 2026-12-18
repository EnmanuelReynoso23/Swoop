//! `swoop-bench ground`: how well a grounding model finds things on screen.
//!
//! In the style of ScreenSpot, but with the truth read live from the
//! accessibility tree instead of a labelled dataset. The GTK app in
//! `bench/apps/a11y_app.py` goes on screen. AT-SPI gives the name, role and exact
//! box of each element. For every named element, the grounder is asked for
//! `the "Save" button`, and a hit is a point inside its box. Nothing is
//! written to disk but the result: no screenshot is kept.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use swoop_capture::{encode_frame, Encoding, Grabber, XcapGrabber};
use swoop_core::{CoordMode, Grounder, Rect, UiElement};
use swoop_providers::ProviderSpec;

use crate::common::{block, now_unix, Host, Mock, Stats, TargetApp};
use crate::micro::Bench;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroundItem {
    pub name: String,
    pub role: String,
    /// The element's box on screen (the truth).
    pub rect: Rect,
    /// Where the grounder pointed, on screen.
    pub point: Option<(f64, f64)>,
    pub hit: bool,
    pub ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroundResult {
    pub kind: String,
    pub version: u32,
    pub unix_time: f64,
    pub host: Host,
    /// e.g. `ollama/qwen3-vl:8b`, or `custom/mock-grounder` for the simulation.
    pub grounder: String,
    pub mock: bool,
    /// The width of the screenshot the grounder saw.
    pub image_width: u32,
    pub n: usize,
    pub hits: usize,
    /// Hits as a share of all asks, 0–1.
    pub accuracy: f64,
    pub latency: Stats,
    pub items: Vec<GroundItem>,
}

pub struct Options {
    /// Ask the simulated grounder of `tests/e2e/mock_model.py`.
    pub mock: bool,
    /// The grounding model to ask (Swoop's `grounder` settings, or with
    /// `main_model` the main provider).
    pub spec: Option<ProviderSpec>,
    /// Asks per element.
    pub rounds: usize,
    /// Screenshot width, as Swoop sends it.
    pub width: u32,
}

/// `micro --a11y`: connecting to the accessibility bus, reading the active
/// window's elements, and asking which one has the keyboard focus.
pub fn a11y_benches(root: &Path, n: usize) -> Result<Vec<Bench>, String> {
    let mut app = TargetApp::start_script(root, "bench/apps/a11y_app.py")?;
    app.send("focus Name")?;
    app.expect("focused", Duration::from_secs(5))?;

    let mut connects = Vec::new();
    let mut a11y = None;
    for _ in 0..n.clamp(1, 5) {
        let t = Instant::now();
        a11y = Some(block(swoop_a11y::connect(true))?);
        connects.push(ms(t.elapsed()));
    }
    let a11y = a11y.ok_or("no connection")?;
    // The first snapshot after enabling accessibility can come back empty while
    // the app builds its tree.
    let mut count = 0;
    for _ in 0..20 {
        count = block(a11y.snapshot())?.len();
        if count > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut snaps = Vec::new();
    for _ in 0..n {
        let t = Instant::now();
        count = block(a11y.snapshot())?.len();
        snaps.push(ms(t.elapsed()));
    }
    let mut focus = Vec::new();
    let mut found = false;
    for _ in 0..n {
        let t = Instant::now();
        found = block(a11y.focused()).is_some_and(|e| e.name == "Name");
        focus.push(ms(t.elapsed()));
    }
    let mut out = vec![
        Bench {
            name: "a11y.connect".into(),
            what: "connect to the accessibility bus (once per session)".into(),
            unit: "ms".into(),
            stats: Stats::of(&connects),
            extra: Default::default(),
        },
        Bench {
            name: "a11y.snapshot".into(),
            what: "list the active window's visible, interactive elements".into(),
            unit: "ms".into(),
            stats: Stats::of(&snaps),
            extra: Default::default(),
        },
        Bench {
            name: "a11y.focused".into(),
            what: "the focused element (checked before typing)".into(),
            unit: "ms".into(),
            stats: Stats::of(&focus),
            extra: Default::default(),
        },
    ];
    out[1].extra.insert("elements".into(), count.into());
    out[2].extra.insert("found".into(), found.into());
    Ok(out)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// What to ask for: the name in quotes, then the role as AT-SPI words it.
pub fn description(e: &UiElement) -> String {
    format!("the \"{}\" {}", e.name, e.role)
}

pub fn run(root: &Path, opts: &Options) -> Result<GroundResult, String> {
    let _app = TargetApp::start_script(root, "bench/apps/a11y_app.py")?;

    // The truth: every named element of the app, from the accessibility tree.
    let a11y = block(swoop_a11y::connect(true))?;
    let mut elements = Vec::new();
    for _ in 0..20 {
        elements = block(a11y.snapshot())?;
        if !elements.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    elements.retain(|e| !e.name.trim().is_empty());
    if elements.is_empty() {
        return Err("the accessibility tree shows no named elements: is AT-SPI running?".into());
    }
    eprintln!("{} named elements on screen", elements.len());

    let mock = if opts.mock {
        Some(Mock::start(root, "elements")?)
    } else {
        None
    };
    let spec = match (&mock, &opts.spec) {
        (Some(m), _) => ProviderSpec {
            preset: "custom".into(),
            model: Some("mock-grounder".into()),
            base_url: Some(m.base_url.clone()),
            ..Default::default()
        },
        (None, Some(s)) => s.clone(),
        (None, None) => {
            return Err(
                "no grounding model: set SWOOP_GROUNDER (see docs/grounder.md), or pass --mock or --main-model"
                    .into(),
            )
        }
    };
    let grounder: Arc<dyn Grounder> =
        swoop_providers::build_grounder(&spec).map_err(|e| e.to_string())?;
    eprintln!("grounder: {}", grounder.id());

    // One screenshot, encoded the way Swoop sends it. It stays in memory.
    let mut grabber = XcapGrabber::new(None)?;
    let (img, monitor) = grabber.grab()?;
    let frame = encode_frame(
        1,
        Instant::now(),
        &img,
        monitor,
        opts.width,
        Encoding::Jpeg(70),
    )?;
    drop(img);

    let mut items = Vec::new();
    for _ in 0..opts.rounds.max(1) {
        for e in &elements {
            let t = Instant::now();
            let got = block(grounder.locate(&frame, &description(e)));
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let (point, error) = match got {
                Ok(p) => {
                    let s = frame.to_screen(p, CoordMode::Pixels);
                    (Some((s.x, s.y)), None)
                }
                Err(err) => (None, Some(err)),
            };
            let hit = point
                .map(|(x, y)| e.rect.contains(x.floor() as i32, y.floor() as i32))
                .unwrap_or(false);
            eprintln!(
                "  {:<5} {:>6.0} ms  {}",
                if hit { "hit" } else { "MISS" },
                ms,
                description(e)
            );
            items.push(GroundItem {
                name: e.name.clone(),
                role: e.role.clone(),
                rect: e.rect,
                point,
                hit,
                ms,
                error,
            });
        }
    }
    let hits = items.iter().filter(|i| i.hit).count();
    let latency: Vec<f64> = items.iter().map(|i| i.ms).collect();
    Ok(GroundResult {
        kind: "ground".into(),
        version: 1,
        unix_time: now_unix(),
        host: Host::detect(Some((monitor.width, monitor.height))),
        grounder: grounder.id(),
        mock: opts.mock,
        image_width: frame.width,
        n: items.len(),
        hits,
        accuracy: hits as f64 / items.len().max(1) as f64,
        latency: Stats::of(&latency),
        items,
    })
}
