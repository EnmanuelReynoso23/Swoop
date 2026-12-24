//! Settings: defaults → `config.toml` → `SWOOP_*` environment variables → command line.
//!
//! API keys are never stored here. They live in the OS keychain or in environment
//! variables.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use swoop_core::{ConfirmMode, CoordMode, Harness, Pricing};
use swoop_providers::ProviderSpec;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    // Model
    pub provider: String,
    pub model: Option<String>,
    pub base_url: Option<String>,
    /// Override the coordinate system (normally picked from the model name).
    pub coord_mode: Option<CoordMode>,
    /// How hard a reasoning model thinks: "minimal", "low", "medium" or "high".
    /// Empty: the model's default. Lower is faster.
    pub reasoning_effort: String,
    pub max_tokens: u32,
    pub max_steps: u32,
    pub keep_frames: usize,
    /// Reply language, e.g. "es". Empty: the person's own language.
    pub language: Option<String>,

    // Vision
    /// Read the active window's elements (AT-SPI on Linux) and send them with
    /// every screenshot, so the model can click by element. Also lets Swoop
    /// confirm before it types into a password field.
    pub accessibility: bool,
    /// A grounding model that turns "the Save button" into a point: a preset id
    /// (`ollama`, `custom`, ...). Empty: off.
    pub grounder: String,
    /// The grounding model, e.g. `qwen3-vl:8b`. Empty: the preset's default.
    pub grounder_model: Option<String>,
    /// The grounding server's URL. Empty: the preset's.
    pub grounder_url: Option<String>,
    pub fps: f64,
    pub max_image_width: u32,
    pub jpeg_quality: u8,
    pub settle_timeout_ms: u64,
    pub settle_threshold: f64,
    /// Monitor index; empty = primary.
    pub monitor: Option<usize>,

    // Control
    /// Pointer speed in px/s (0 = instant).
    pub mouse_speed: f64,
    /// The longest one pointer move may take, in ms (0 = jump instantly). Raise it
    /// with a low `mouse_speed` to follow every move.
    pub max_glide_ms: u64,
    pub typing_delay_ms: u64,
    /// X11: pause before pressing the same key twice in a row, for apps that drop
    /// fast repeats (0 = none).
    pub repeat_key_gap_ms: u32,

    // Safety
    /// "standard" or "strict".
    pub safety: String,
    /// "countdown" (pause, then go unless stopped) or "ask" (wait for approval).
    pub confirm: String,
    pub confirm_seconds: u64,
    pub takeover_resume_ms: u64,
    /// A password manager command that types a saved login into the field under
    /// {x},{y} (`swoop mcp` then offers `fill_secret`). A list: the program and its
    /// arguments, with {entry}, {field} (username, password, new_password or code), {x} and {y}.
    /// The command must never print the secret. Empty: off.
    pub secret_command: Vec<String>,

    // UI
    pub hotkey: String,
    pub overlay_color: String,
    pub overlay_text_color: String,

    // Measurement
    /// Save a timing trace of every task (JSON, no screenshots, no typed text).
    pub traces: bool,
    /// Model prices in US$ per million tokens, to show the cost of each task.
    /// Prices change often: copy them from your provider's pricing page.
    pub price_input_per_mtok: Option<f64>,
    pub price_output_per_mtok: Option<f64>,
    pub price_cached_per_mtok: Option<f64>,
    /// "swoop" (default), or "naive": a classic loop kept only for benchmarks
    /// (whole reply first, one action per turn, a fixed 1 s sleep, PNG frames).
    pub harness: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: "anthropic".into(),
            model: None,
            base_url: None,
            coord_mode: None,
            reasoning_effort: String::new(),
            max_tokens: 2048,
            max_steps: 80,
            keep_frames: 2,
            language: None,
            accessibility: true,
            grounder: String::new(),
            grounder_model: None,
            grounder_url: None,
            fps: 12.0,
            max_image_width: 1280,
            jpeg_quality: 70,
            settle_timeout_ms: 1500,
            settle_threshold: 0.8,
            monitor: None,
            mouse_speed: 4000.0,
            max_glide_ms: swoop_input::DEFAULT_MAX_GLIDE_MS,
            typing_delay_ms: 0,
            repeat_key_gap_ms: swoop_input::DEFAULT_REPEAT_KEY_GAP_MS,
            safety: "standard".into(),
            confirm: "countdown".into(),
            confirm_seconds: 3,
            takeover_resume_ms: 2000,
            secret_command: Vec::new(),
            hotkey: "CommandOrControl+Shift+Space".into(),
            overlay_color: "#3b82f6".into(),
            overlay_text_color: "#ffffff".into(),
            traces: false,
            price_input_per_mtok: None,
            price_output_per_mtok: None,
            price_cached_per_mtok: None,
            harness: "swoop".into(),
        }
    }
}

pub fn config_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("dev", "swoop", "Swoop").map(|d| d.config_dir().to_path_buf())
}

pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("config.toml"))
}

/// Where task traces are saved (e.g. `~/.local/share/swoop/traces` on Linux).
pub fn traces_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("dev", "swoop", "Swoop").map(|d| d.data_dir().join("traces"))
}

impl Settings {
    /// Load from the config file (if any) and apply environment overrides.
    pub fn load() -> Result<Self, String> {
        let mut s = match config_path() {
            Some(p) if p.is_file() => Self::from_toml(
                &std::fs::read_to_string(&p)
                    .map_err(|e| format!("cannot read {}: {e}", p.display()))?,
            )
            .map_err(|e| format!("{}: {e}", p.display()))?,
            _ => Self::default(),
        };
        s.apply_env(|k| std::env::var(k).ok());
        Ok(s)
    }

    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).unwrap_or_default()
    }

    pub fn save(&self) -> Result<PathBuf, String> {
        let path = config_path().ok_or("no config directory on this system")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&path, self.to_toml()).map_err(|e| e.to_string())?;
        Ok(path)
    }

    pub fn apply_env(&mut self, get: impl Fn(&str) -> Option<String>) {
        let get = |k: &str| get(k).filter(|v| !v.trim().is_empty());
        if let Some(v) = get("SWOOP_PROVIDER") {
            self.provider = v;
        }
        if let Some(v) = get("SWOOP_MODEL") {
            self.model = Some(v);
        }
        if let Some(v) = get("SWOOP_BASE_URL") {
            self.base_url = Some(v);
        }
        if let Some(v) = get("SWOOP_LANGUAGE") {
            self.language = Some(v);
        }
        if let Some(v) = get("SWOOP_SAFETY") {
            self.safety = v;
        }
        if let Some(v) = get("SWOOP_CONFIRM") {
            self.confirm = v;
        }
        if let Some(v) = get("SWOOP_MOUSE_SPEED").and_then(|v| v.parse().ok()) {
            self.mouse_speed = v;
        }
        if let Some(v) = get("SWOOP_REASONING_EFFORT") {
            self.reasoning_effort = v;
        }
        if let Some(v) = get("SWOOP_ACCESSIBILITY") {
            self.accessibility = !matches!(v.trim(), "0" | "false" | "no" | "off");
        }
        if let Some(v) = get("SWOOP_GROUNDER") {
            self.grounder = v;
        }
        if let Some(v) = get("SWOOP_GROUNDER_MODEL") {
            self.grounder_model = Some(v);
        }
        if let Some(v) = get("SWOOP_GROUNDER_URL") {
            self.grounder_url = Some(v);
        }
        if let Some(v) = get("SWOOP_HARNESS") {
            self.harness = v;
        }
        if let Some(v) = get("SWOOP_TRACES") {
            self.traces = matches!(v.trim(), "1" | "true" | "yes" | "on");
        }
    }

    /// The agent loop to use. Anything but "naive" is Swoop's own.
    pub fn harness(&self) -> Harness {
        if self.harness.trim().eq_ignore_ascii_case("naive") {
            Harness::Naive {
                delay: Duration::from_secs(1),
            }
        } else {
            Harness::Swoop
        }
    }

    /// Where to save traces, when they are on.
    pub fn trace_dir(&self) -> Option<PathBuf> {
        self.traces.then(traces_dir).flatten()
    }

    /// Prices for cost estimates, if the person set them.
    pub fn pricing(&self) -> Option<Pricing> {
        match (self.price_input_per_mtok, self.price_output_per_mtok) {
            (Some(input), Some(output)) if input >= 0.0 && output >= 0.0 => Some(Pricing {
                input,
                output,
                cache_read: self.price_cached_per_mtok.filter(|p| *p >= 0.0),
            }),
            _ => None,
        }
    }

    pub fn provider_spec(&self) -> ProviderSpec {
        ProviderSpec {
            preset: self.provider.clone(),
            model: self.model.clone(),
            base_url: self.base_url.clone(),
            api_key: None,
            coord_mode: self.coord_mode,
            reasoning_effort: Some(self.reasoning_effort.clone()).filter(|e| !e.trim().is_empty()),
        }
    }

    /// The grounding model's settings, when one is chosen.
    pub fn grounder_spec(&self) -> Option<ProviderSpec> {
        let preset = self.grounder.trim();
        (!preset.is_empty()).then(|| ProviderSpec {
            preset: preset.to_string(),
            model: self.grounder_model.clone().filter(|m| !m.trim().is_empty()),
            base_url: self.grounder_url.clone().filter(|u| !u.trim().is_empty()),
            ..Default::default()
        })
    }

    pub fn confirm_mode(&self) -> ConfirmMode {
        if self.confirm.eq_ignore_ascii_case("ask") {
            ConfirmMode::Ask
        } else {
            ConfirmMode::Countdown(self.confirm_seconds)
        }
    }

    pub fn settle_timeout(&self) -> Duration {
        Duration::from_millis(self.settle_timeout_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_toml_and_fills_defaults() {
        let s = Settings::from_toml("provider = \"ollama\"\nmouse_speed = 0.0\n").unwrap();
        assert_eq!(s.provider, "ollama");
        assert_eq!(s.mouse_speed, 0.0);
        assert_eq!(s.fps, 12.0);
        let back = Settings::from_toml(&s.to_toml()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn env_overrides_file() {
        let mut s = Settings::default();
        s.apply_env(|k| match k {
            "SWOOP_PROVIDER" => Some("gemini".into()),
            "SWOOP_MOUSE_SPEED" => Some("1200".into()),
            "SWOOP_MODEL" => Some("  ".into()),
            _ => None,
        });
        assert_eq!(s.provider, "gemini");
        assert_eq!(s.mouse_speed, 1200.0);
        assert_eq!(s.model, None, "blank values are ignored");
    }

    #[test]
    fn pricing_needs_both_prices() {
        let mut s = Settings::default();
        assert!(s.pricing().is_none());
        s.price_input_per_mtok = Some(1.5);
        assert!(s.pricing().is_none());
        s.price_output_per_mtok = Some(7.5);
        let p = s.pricing().unwrap();
        assert_eq!((p.input, p.output, p.cache_read), (1.5, 7.5, None));
    }

    #[test]
    fn confirm_modes() {
        let mut s = Settings::default();
        assert_eq!(s.confirm_mode(), ConfirmMode::Countdown(3));
        s.confirm = "ask".into();
        assert_eq!(s.confirm_mode(), ConfirmMode::Ask);
    }
}
