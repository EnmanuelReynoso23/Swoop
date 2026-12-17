//! Known providers. Swoop is model-agnostic: anything that speaks the Anthropic
//! Messages API or the OpenAI Chat Completions API with tools and images works.

use swoop_core::CoordMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Anthropic,
    OpenAiCompatible,
}

#[derive(Debug, Clone, Copy)]
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: Kind,
    pub base_url: &'static str,
    /// Environment variables checked for an API key, in order.
    pub key_env: &'static [&'static str],
    pub default_model: Option<&'static str>,
    /// Local servers accept any key.
    pub needs_key: bool,
    /// `max_tokens` or `max_completion_tokens`.
    pub max_tokens_field: &'static str,
    /// Supports "Sign in" (OAuth) instead of pasting a key.
    pub oauth: bool,
    pub key_url: Option<&'static str>,
    /// Accepts `stream_options.include_usage` (token counts for traces).
    pub stream_usage: bool,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "anthropic",
        label: "Anthropic (Claude)",
        kind: Kind::Anthropic,
        base_url: "https://api.anthropic.com",
        key_env: &["ANTHROPIC_API_KEY"],
        default_model: Some("claude-sonnet-5-5"),
        needs_key: true,
        max_tokens_field: "max_tokens",
        oauth: false,
        key_url: Some("https://platform.claude.com/settings/keys"),
        stream_usage: false,
    },
    Preset {
        id: "openai",
        label: "OpenAI",
        kind: Kind::OpenAiCompatible,
        base_url: "https://api.openai.com/v1",
        key_env: &["OPENAI_API_KEY"],
        default_model: Some("gpt-6.1-terra"),
        needs_key: true,
        max_tokens_field: "max_completion_tokens",
        oauth: false,
        key_url: Some("https://platform.openai.com/api-keys"),
        stream_usage: true,
    },
    Preset {
        id: "gemini",
        label: "Google Gemini",
        kind: Kind::OpenAiCompatible,
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        key_env: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        default_model: Some("gemini-3.8-flash"),
        needs_key: true,
        max_tokens_field: "max_tokens",
        oauth: false,
        key_url: Some("https://aistudio.google.com/apikey"),
        stream_usage: true,
    },
    Preset {
        id: "openrouter",
        label: "OpenRouter (Claude, GPT, Gemini, Llama, Qwen…)",
        kind: Kind::OpenAiCompatible,
        base_url: "https://openrouter.ai/api/v1",
        key_env: &["OPENROUTER_API_KEY"],
        default_model: None,
        needs_key: true,
        max_tokens_field: "max_tokens",
        oauth: true,
        key_url: Some("https://openrouter.ai/keys"),
        stream_usage: true,
    },
    Preset {
        id: "ollama",
        label: "Ollama (local, free)",
        kind: Kind::OpenAiCompatible,
        base_url: "http://localhost:11434/v1",
        key_env: &[],
        default_model: Some("qwen3-vl:8b"),
        needs_key: false,
        max_tokens_field: "max_tokens",
        oauth: false,
        key_url: None,
        stream_usage: true,
    },
    Preset {
        id: "lmstudio",
        label: "LM Studio (local)",
        kind: Kind::OpenAiCompatible,
        base_url: "http://localhost:1234/v1",
        key_env: &[],
        default_model: None,
        needs_key: false,
        max_tokens_field: "max_tokens",
        oauth: false,
        key_url: None,
        stream_usage: false,
    },
    Preset {
        id: "vllm",
        label: "vLLM / SGLang (self-hosted)",
        kind: Kind::OpenAiCompatible,
        base_url: "http://localhost:8000/v1",
        key_env: &["VLLM_API_KEY"],
        default_model: None,
        needs_key: false,
        max_tokens_field: "max_tokens",
        oauth: false,
        key_url: None,
        stream_usage: true,
    },
    Preset {
        id: "custom",
        label: "Custom OpenAI-compatible endpoint",
        kind: Kind::OpenAiCompatible,
        base_url: "",
        key_env: &["SWOOP_API_KEY"],
        default_model: None,
        needs_key: false,
        max_tokens_field: "max_tokens",
        oauth: false,
        key_url: None,
        stream_usage: false,
    },
];

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id.eq_ignore_ascii_case(id))
}

/// Models trained to point on a 0–1000 grid. Everyone else gets pixels.
pub fn default_coord_mode(model: &str) -> CoordMode {
    let m = model.to_ascii_lowercase();
    let normalized = [
        "gemini", "qwen3-vl", "qwen3vl", "qwen3.5", "ui-tars", "uitars", "gui-owl", "holo",
    ];
    if normalized.iter().any(|n| m.contains(n)) {
        CoordMode::Normalized1000
    } else {
        CoordMode::Pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_up_presets() {
        assert_eq!(preset("Anthropic").unwrap().kind, Kind::Anthropic);
        assert!(preset("nope").is_none());
        assert!(PRESETS.iter().all(|p| p.kind == Kind::Anthropic
            || p.id == "custom"
            || p.base_url.ends_with("/v1")
            || p.id == "gemini"));
    }

    #[test]
    fn picks_coordinate_modes() {
        assert_eq!(
            default_coord_mode("gemini-3.8-flash"),
            CoordMode::Normalized1000
        );
        assert_eq!(default_coord_mode("qwen3-vl:8b"), CoordMode::Normalized1000);
        assert_eq!(
            default_coord_mode("google/gemini-3.8-flash"),
            CoordMode::Normalized1000
        );
        assert_eq!(default_coord_mode("claude-sonnet-5-5"), CoordMode::Pixels);
        assert_eq!(default_coord_mode("gpt-6.1-terra"), CoordMode::Pixels);
    }
}
