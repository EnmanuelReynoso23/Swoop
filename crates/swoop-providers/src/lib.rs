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
pub mod grounder;
pub mod http;
pub mod openai;
pub mod presets;
pub mod sse;

use std::sync::Arc;

use swoop_core::{CoordMode, Grounder, Provider, ProviderError};

pub use presets::{default_coord_mode, preset, Kind, Preset, PRESETS};

/// What the person chose in settings or on the command line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProviderSpec {
    pub preset: String,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub coord_mode: Option<CoordMode>,
    /// How hard a reasoning model thinks before answering ("minimal", "low",
    /// "medium", "high"); `None` leaves the model's default. Sent as
    /// `reasoning_effort` to OpenAI-compatible APIs (Gemini maps it to its
    /// thinking level).
    pub reasoning_effort: Option<String>,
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

/// A grounding model from a preset (`ollama`, `custom`, any OpenAI-compatible
/// one). The model defaults to the preset's, e.g. `qwen3-vl:8b` for Ollama.
pub fn build_grounder(spec: &ProviderSpec) -> Result<Arc<dyn Grounder>, ProviderError> {
    let r = build(spec)?;
    if r.preset.kind != Kind::OpenAiCompatible {
        return Err(ProviderError::Config(format!(
            "{} cannot be a grounding model: it needs an OpenAI-compatible server (Ollama, vLLM, llama.cpp)",
            r.preset.label
        )));
    }
    let base_url = spec
        .base_url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| r.preset.base_url.to_string());
    Ok(Arc::new(grounder::OpenAiGrounder {
        http: http::HttpClient::new()?,
        preset_id: r.preset.id.to_string(),
        base_url,
        api_key: resolve_key(r.preset, spec.api_key.as_deref()),
        model: r.model,
        coord_mode: r.coord_mode,
    }))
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
                reasoning_effort: spec
                    .reasoning_effort
                    .as_deref()
                    .map(str::trim)
                    .filter(|e| !e.is_empty())
                    .map(str::to_string),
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

    #[tokio::test]
    async fn warm_up_connects_to_the_model_host_without_sending_the_key() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        for preset in ["gemini", "anthropic"] {
            let r = build(&ProviderSpec {
                preset: preset.into(),
                base_url: Some(format!("http://{addr}/v1beta")),
                api_key: Some("not-a-real-key-123".into()),
                ..Default::default()
            })
            .unwrap();
            let warming = tokio::spawn(async move { r.provider.warm_up().await });
            let (mut sock, _) =
                tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
                    .await
                    .expect("warm-up never connected")
                    .unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0, "connection closed early");
                got.extend_from_slice(&buf[..n]);
            }
            let head = String::from_utf8_lossy(&got);
            assert!(head.starts_with("HEAD /v1beta "), "{preset}: {head}");
            assert!(!head.contains("not-a-real-key"), "{preset} sent the key");
            sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            warming.await.unwrap();
        }
    }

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
