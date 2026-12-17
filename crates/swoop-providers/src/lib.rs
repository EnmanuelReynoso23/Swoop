//! # swoop-providers
//!
//! Streaming model providers for Swoop.
//!
//! * [`anthropic`]: the Anthropic Messages API (Claude).
//! * [`openai`]: the OpenAI Chat Completions API. This one adapter covers OpenAI, Google Gemini
//!   (through its OpenAI-compatible endpoint), OpenRouter, Ollama, LM Studio, vLLM and any
//!   other compatible server.
//!
//! Both emit each tool call the moment its arguments are complete, so the agent can act
//! while the model is still writing.

pub mod anthropic;
pub mod auth;
pub mod http;
pub mod openai;
pub mod presets;
pub mod sse;

use std::sync::Arc;

use swoop_core::{CoordMode, Provider, ProviderError};

pub use presets::{default_coord_mode, preset, Kind, Preset, PRESETS};

/// What the person chose in settings or on the command line.
#[derive(Debug, Clone, Default)]
pub struct ProviderSpec {
    pub preset: String,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub coord_mode: Option<CoordMode>,
}

pub struct ResolvedProvider {
    pub provider: Arc<dyn Provider>,
    pub preset: &'static Preset,
    pub model: String,
    pub coord_mode: CoordMode,
}

/// API key lookup order: explicit value → environment variables → OS keychain.
pub fn resolve_key(p: &Preset, explicit: Option<&str>) -> Option<String> {
    if let Some(k) = explicit.filter(|k| !k.trim().is_empty()) {
        return Some(k.trim().to_string());
    }
    for var in p.key_env {
        if let Ok(v) = std::env::var(var) {
            if !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    auth::stored_key(p.id)
}

pub fn build(spec: &ProviderSpec) -> Result<ResolvedProvider, ProviderError> {
    let p = preset(&spec.preset).ok_or_else(|| {
        let ids: Vec<_> = PRESETS.iter().map(|p| p.id).collect();
        ProviderError::Config(format!(
            "unknown provider {:?}; choose one of: {}",
            spec.preset,
            ids.join(", ")
        ))
    })?;
    let model = spec
        .model
        .clone()
        .filter(|m| !m.trim().is_empty())
        .or_else(|| p.default_model.map(str::to_string))
        .ok_or_else(|| {
            let example = match p.id {
                "openrouter" => " (for example anthropic/claude-sonnet-5.5 or google/gemini-3.8-flash; see openrouter.ai/models)",
                _ => "",
            };
            ProviderError::Config(format!("{} needs a model name: set it in Settings or pass --model{example}", p.label))
        })?;
    let base_url = spec
        .base_url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| p.base_url.to_string());
    if base_url.is_empty() {
        return Err(ProviderError::Config(
            "the custom provider needs a base URL (--base-url)".into(),
        ));
    }
    let key = resolve_key(p, spec.api_key.as_deref());
    if p.needs_key && key.is_none() {
        let mut hint = String::new();
        if let Some(env) = p.key_env.first() {
            hint.push_str(&format!(
                " Set {env}, or save a key with `swoop key {}`.",
                p.id
            ));
        }
        if p.oauth {
            hint.push_str(&format!(" Or sign in with `swoop login {}`.", p.id));
        }
        if let Some(url) = p.key_url {
            hint.push_str(&format!(" Get a key at {url}"));
        }
        return Err(ProviderError::Auth(format!(
            "no API key for {}.{hint}",
            p.label
        )));
    }
    let coord_mode = spec
        .coord_mode
        .unwrap_or_else(|| default_coord_mode(&model));
    let http = http::HttpClient::new()?;

    let provider: Arc<dyn Provider> = match p.kind {
        Kind::Anthropic => Arc::new(anthropic::Anthropic {
            http,
            base_url,
            api_key: key.unwrap_or_default(),
            model: model.clone(),
        }),
        Kind::OpenAiCompatible => {
            let mut extra_headers = Vec::new();
            if p.id == "openrouter" {
                extra_headers.push((
                    "HTTP-Referer".to_string(),
                    "https://github.com/EnmanuelReynoso23/Swoop".to_string(),
                ));
                extra_headers.push(("X-Title".to_string(), "Swoop".to_string()));
            }
            Arc::new(openai::OpenAiCompatible {
                http,
                preset_id: p.id.to_string(),
                base_url,
                api_key: key,
                model: model.clone(),
                max_tokens_field: p.max_tokens_field,
                extra_headers,
                stream_usage: p.stream_usage,
            })
        }
    };
    Ok(ResolvedProvider {
        provider,
        preset: p,
        model,
        coord_mode,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_local_providers_without_keys() {
        let r = build(&ProviderSpec {
            preset: "ollama".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(r.model, "qwen3-vl:8b");
        assert_eq!(r.coord_mode, CoordMode::Normalized1000);
        assert_eq!(r.provider.id(), "ollama/qwen3-vl:8b");
    }

    #[test]
    fn explains_missing_pieces() {
        let err = build(&ProviderSpec {
            preset: "openrouter".into(),
            ..Default::default()
        })
        .err()
        .unwrap();
        assert!(err.to_string().contains("model name"));
        let err = build(&ProviderSpec {
            preset: "custom".into(),
            model: Some("m".into()),
            ..Default::default()
        })
        .err()
        .unwrap();
        assert!(err.to_string().contains("base URL"));
        let err = build(&ProviderSpec {
            preset: "nope".into(),
            ..Default::default()
        })
        .err()
        .unwrap();
        assert!(err.to_string().contains("anthropic"));
    }

    #[test]
    fn explicit_key_and_overrides_win() {
        let r = build(&ProviderSpec {
            preset: "anthropic".into(),
            api_key: Some("sk-test".into()),
            coord_mode: Some(CoordMode::Normalized1000),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(r.model, "claude-sonnet-5-5");
        assert_eq!(r.coord_mode, CoordMode::Normalized1000);
    }
}
