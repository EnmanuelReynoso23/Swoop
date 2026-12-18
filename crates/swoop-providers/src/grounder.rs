//! A grounding model: a small vision model that answers *where* something is.
//!
//! The main model describes the target ("the Save button in the dialog") and the
//! grounder, typically running on the person's own GPU (Ollama, vLLM, llama.cpp
//! server), returns the point. Any OpenAI-compatible chat endpoint works; the
//! reply is read leniently, since every grounding model words it differently.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use swoop_core::{CoordMode, Frame, Grounder, Point, ProviderError};

use crate::http::{status_error, truncate, HttpClient};

pub struct OpenAiGrounder {
    pub(crate) http: HttpClient,
    pub(crate) preset_id: String,
    pub(crate) base_url: String,
    pub(crate) api_key: Option<String>,
    pub(crate) model: String,
    pub(crate) coord_mode: CoordMode,
}

const TIMEOUT: Duration = Duration::from_secs(30);

impl OpenAiGrounder {
    fn prompt(&self, frame: &Frame, description: &str) -> String {
        let space = match self.coord_mode {
            CoordMode::Normalized1000 => {
                "on a 0-1000 grid over the image ((0,0) top-left, (1000,1000) bottom-right)"
                    .to_string()
            }
            CoordMode::Pixels => format!(
                "in pixels of this {}x{} image ((0,0) is the top-left corner)",
                frame.width, frame.height
            ),
        };
        format!(
            "Find this on the screenshot: {description}\n\
             Answer with only the point to click, as (x, y), {space}."
        )
    }

    pub(crate) fn body(&self, frame: &Frame, description: &str) -> Value {
        json!({
            "model": self.model,
            "stream": false,
            "temperature": 0,
            "max_tokens": 64,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": format!("data:{};base64,{}", frame.media_type(), frame.base64())}},
                    {"type": "text", "text": self.prompt(frame, description)}
                ]
            }]
        })
    }
}

#[async_trait]
impl Grounder for OpenAiGrounder {
    fn id(&self) -> String {
        format!("{}/{}", self.preset_id, self.model)
    }

    async fn locate(&self, frame: &Frame, description: &str) -> Result<Point, String> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let mut req = self
            .http
            .inner()
            .post(&url)
            .timeout(TIMEOUT)
            .json(&self.body(frame, description));
        if let Some(key) = self.api_key.as_deref().filter(|k| !k.is_empty()) {
            req = req.bearer_auth(key);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| e.to_string())?;
        if status >= 400 {
            return Err(status_error(status, &text).to_string());
        }
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| ProviderError::Protocol(format!("{e}: {}", truncate(&text, 200))))
            .map_err(|e| e.to_string())?;
        let answer = value["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or_default();
        let (x, y) = parse_point(answer)
            .ok_or_else(|| format!("no point in the answer {:?}", truncate(answer, 120)))?;
        Ok(to_frame_pixels(x, y, frame, self.coord_mode))
    }
}

/// Map the model's numbers to the frame's pixels. Fractions (both ≤ 1) are taken
/// as such whatever the model's usual grid.
pub fn to_frame_pixels(x: f64, y: f64, frame: &Frame, mode: CoordMode) -> Point {
    let (w, h) = (frame.width as f64, frame.height as f64);
    let (px, py) = if x <= 1.0 && y <= 1.0 && (x.fract() != 0.0 || y.fract() != 0.0) {
        (x * w, y * h)
    } else {
        match mode {
            CoordMode::Pixels => (x, y),
            CoordMode::Normalized1000 => (x / 1000.0 * w, y / 1000.0 * h),
        }
    };
    Point::new(px.clamp(0.0, w - 1.0), py.clamp(0.0, h - 1.0))
}

/// The point in a grounding model's answer: `(x, y)`, `[x, y]`, `{"x": .., "y": ..}`,
/// `<point>x y</point>`, `click(start_box='(x,y)')`, or a box `[x1, y1, x2, y2]`
/// (its center).
pub fn parse_point(answer: &str) -> Option<(f64, f64)> {
    let start = answer.find('{');
    if let Some(obj) = start.and_then(|s| {
        let end = answer[s..].find('}')?;
        serde_json::from_str::<Value>(&answer[s..=s + end]).ok()
    }) {
        if let (Some(x), Some(y)) = (num(&obj["x"]), num(&obj["y"])) {
            return Some((x, y));
        }
    }
    let nums = numbers(answer);
    let boxed = answer.to_ascii_lowercase().contains("box") || first_group_len(answer) == Some(4);
    match nums.as_slice() {
        [x1, y1, x2, y2, ..] if boxed => Some(((x1 + x2) / 2.0, (y1 + y2) / 2.0)),
        [x, y, ..] => Some((*x, *y)),
        _ => None,
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Every number in `s`, in order (signs and decimals included).
fn numbers(s: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in s.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() || (c == '.' && !cur.is_empty()) || (c == '-' && cur.is_empty()) {
            cur.push(c);
        } else {
            if let Ok(v) = cur.trim_end_matches('.').parse::<f64>() {
                out.push(v);
            }
            cur.clear();
        }
    }
    out
}

/// How many numbers the first `(...)` or `[...]` group holds.
fn first_group_len(s: &str) -> Option<usize> {
    let open = s.find(['(', '['])?;
    let close = s[open..].find([')', ']'])? + open;
    Some(numbers(&s[open..close]).len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;
    use swoop_core::Rect;

    fn frame() -> Frame {
        Frame {
            seq: 1,
            width: 1280,
            height: 720,
            monitor: Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            captured_at: Instant::now(),
            image: Arc::new(vec![0xFF, 0xD8]),
            timing: Default::default(),
            elements: None,
        }
    }

    #[test]
    fn reads_the_point_however_the_model_writes_it() {
        for (answer, want) in [
            ("(640, 360)", (640.0, 360.0)),
            ("The button is at [12,34].", (12.0, 34.0)),
            ("{\"x\": 5, \"y\": \"6\"}", (5.0, 6.0)),
            ("<point>500 250</point>", (500.0, 250.0)),
            ("click(start_box='(101,202)')", (101.0, 202.0)),
            ("[100, 200, 300, 400]", (200.0, 300.0)),
            ("bbox: 10 20 30 40", (20.0, 30.0)),
            ("(0.25, 0.5)", (0.25, 0.5)),
        ] {
            assert_eq!(parse_point(answer), Some(want), "{answer}");
        }
        assert_eq!(parse_point("I can't see it"), None);
    }

    #[test]
    fn maps_grids_and_fractions_to_frame_pixels() {
        let f = frame();
        let p = to_frame_pixels(500.0, 500.0, &f, CoordMode::Normalized1000);
        assert_eq!(p.rounded(), (640, 360));
        let p = to_frame_pixels(0.25, 0.5, &f, CoordMode::Pixels);
        assert_eq!(p.rounded(), (320, 360));
        let p = to_frame_pixels(5000.0, -3.0, &f, CoordMode::Pixels);
        assert_eq!(p.rounded(), (1279, 0));
    }

    #[tokio::test]
    async fn asks_an_openai_compatible_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            let mut buf = vec![0u8; 65536];
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len: usize = text
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap())
                        })
                        .unwrap_or(0);
                    if got.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let body = r#"{"choices":[{"message":{"content":"(250, 500)"}}]}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&got).to_string()
        });
        let g = OpenAiGrounder {
            http: HttpClient::new().unwrap(),
            preset_id: "ollama".into(),
            base_url: format!("http://{addr}/v1"),
            api_key: None,
            model: "qwen3-vl:8b".into(),
            coord_mode: CoordMode::Normalized1000,
        };
        let p = g.locate(&frame(), "the Save button").await.unwrap();
        assert_eq!(p.rounded(), (320, 360));
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /v1/chat/completions"));
        assert!(request.contains("the Save button"));
        assert!(request.contains("0-1000 grid"));
        assert_eq!(g.id(), "ollama/qwen3-vl:8b");
    }
}
