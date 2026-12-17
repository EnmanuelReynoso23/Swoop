//! Credentials: API keys in the OS keychain, and "Sign in" flows (OAuth + PKCE).
//!
//! Only official sign-in flows are implemented. Today that is OpenRouter, which
//! gives access to Claude, GPT, Gemini, Llama, Qwen and more with one login.
//! (Anthropic does not allow Claude.ai subscription logins in third-party apps,
//! so Claude is used with an API key or through OpenRouter.)

use std::time::Duration;

use base64::Engine;
use rand::Rng;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use swoop_core::ProviderError;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::http::{status_error, HttpClient};

pub const KEYCHAIN_SERVICE: &str = "dev.swoop.app";

/// How long a keychain read may take. A locked or misconfigured Secret Service
/// can block for a long time (or forever, waiting on an unlock prompt nobody
/// sees); Swoop must still start.
const KEYCHAIN_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Read an API key saved in the OS keychain (macOS Keychain, Windows Credential
/// Manager, Secret Service on Linux). Returns `None` if absent, unavailable, or
/// if the keychain does not answer within a few seconds.
pub fn stored_key(preset_id: &str) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let id = preset_id.to_string();
    std::thread::Builder::new()
        .name("swoop-keychain".into())
        .spawn(move || {
            let key = keyring::Entry::new(KEYCHAIN_SERVICE, &id)
                .ok()
                .and_then(|e| e.get_password().ok())
                .filter(|k| !k.is_empty());
            let _ = tx.send(key);
        })
        .ok()?;
    match rx.recv_timeout(KEYCHAIN_READ_TIMEOUT) {
        Ok(key) => key,
        Err(_) => {
            tracing::warn!(
                "the system keychain did not answer within {KEYCHAIN_READ_TIMEOUT:?}; \
                 continuing without a stored key for {preset_id}"
            );
            None
        }
    }
}

pub fn store_key(preset_id: &str, key: &str) -> Result<(), String> {
    keyring::Entry::new(KEYCHAIN_SERVICE, preset_id)
        .and_then(|e| e.set_password(key))
        .map_err(|e| format!("could not save to the system keychain: {e}"))
}

pub fn delete_key(preset_id: &str) -> Result<(), String> {
    keyring::Entry::new(KEYCHAIN_SERVICE, preset_id)
        .and_then(|e| e.delete_credential())
        .map_err(|e| e.to_string())
}

pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn new() -> Self {
        let verifier: String = rand::rng()
            .sample_iter(rand::distr::Alphanumeric)
            .take(64)
            .map(char::from)
            .collect();
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        Self {
            verifier,
            challenge,
        }
    }
}

impl Default for Pkce {
    fn default() -> Self {
        Self::new()
    }
}

pub fn openrouter_auth_url(callback_url: &str, challenge: &str) -> String {
    format!(
        "https://openrouter.ai/auth?callback_url={}&code_challenge={challenge}&code_challenge_method=S256",
        percent_encode(callback_url)
    )
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(
                    std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"),
                    16,
                ) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Extract a query parameter from an HTTP request line like `GET /cb?code=x HTTP/1.1`.
pub fn query_param(request_line: &str, name: &str) -> Option<String> {
    let target = request_line.split_whitespace().nth(1)?;
    let query = target.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        (k == name).then(|| percent_decode(v))
    })
}

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>Swoop</title>\
<body style=\"font-family:system-ui;display:grid;place-items:center;height:100vh;margin:0;background:#0b1020;color:#fff\">\
<div style=\"text-align:center\"><h1>Swoop ✓</h1><p>Connected. You can close this tab and go back to Swoop.</p>\
<p>Conectado. Puedes cerrar esta pestaña y volver a Swoop.</p></div>";

/// Sign in with OpenRouter. Opens the browser through `open_url`, waits for the
/// redirect on a local port, and exchanges the code for a key owned by the person.
pub async fn openrouter_login<F>(open_url: F) -> Result<String, ProviderError>
where
    F: FnOnce(&str) -> Result<(), String>,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
        ProviderError::Config(format!("could not open a local port for sign-in: {e}"))
    })?;
    let port = listener
        .local_addr()
        .map_err(|e| ProviderError::Config(e.to_string()))?
        .port();
    let pkce = Pkce::new();
    let url = openrouter_auth_url(
        &format!("http://localhost:{port}/callback"),
        &pkce.challenge,
    );
    open_url(&url).map_err(ProviderError::Config)?;

    let code = tokio::time::timeout(Duration::from_secs(300), async {
        loop {
            let (mut sock, _) = listener.accept().await.map_err(|e| ProviderError::Network(e.to_string()))?;
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let line = request.lines().next().unwrap_or_default().to_string();
            if let Some(code) = query_param(&line, "code") {
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{DONE_PAGE}",
                    DONE_PAGE.len()
                );
                let _ = sock.write_all(response.as_bytes()).await;
                return Ok::<_, ProviderError>(code);
            }
            // Favicon or a stray request: answer and keep waiting.
            let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        }
    })
    .await
    .map_err(|_| ProviderError::Auth("sign-in timed out after 5 minutes".into()))??;

    let http = HttpClient::new()?;
    let response = http
        .inner()
        .post("https://openrouter.ai/api/v1/auth/keys")
        .json(
            &json!({"code": code, "code_verifier": pkce.verifier, "code_challenge_method": "S256"}),
        )
        .send()
        .await
        .map_err(|e| ProviderError::Network(e.to_string()))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &body));
    }
    let value: Value =
        serde_json::from_str(&body).map_err(|e| ProviderError::Protocol(e.to_string()))?;
    value["key"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| ProviderError::Protocol("OpenRouter did not return a key".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_s256_of_verifier() {
        let p = Pkce::new();
        assert_eq!(p.verifier.len(), 64);
        let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(p.verifier.as_bytes()));
        assert_eq!(p.challenge, expected);
        assert!(!p.challenge.contains('='));
    }

    #[test]
    fn builds_auth_url_and_parses_callback() {
        let url = openrouter_auth_url("http://localhost:4567/callback", "abc");
        assert!(url.starts_with(
            "https://openrouter.ai/auth?callback_url=http%3A%2F%2Flocalhost%3A4567%2Fcallback"
        ));
        assert!(url.ends_with("code_challenge=abc&code_challenge_method=S256"));
        assert_eq!(
            query_param("GET /callback?code=a%2Bb&x=1 HTTP/1.1", "code").as_deref(),
            Some("a+b")
        );
        assert_eq!(query_param("GET /favicon.ico HTTP/1.1", "code"), None);
    }

    #[tokio::test]
    async fn local_callback_server_captures_the_code() {
        // Simulate the browser redirect against the real listener, without the exchange step.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = tokio::spawn(async move {
            let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            s.write_all(b"GET /callback?code=xyz HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();
        });
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 1024];
        let n = sock.read(&mut buf).await.unwrap();
        let line = String::from_utf8_lossy(&buf[..n])
            .lines()
            .next()
            .unwrap()
            .to_string();
        assert_eq!(query_param(&line, "code").as_deref(), Some("xyz"));
        client.await.unwrap();
    }
}
