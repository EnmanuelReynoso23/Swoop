//! Shared HTTP + SSE plumbing.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use futures::{Stream, StreamExt};
use serde_json::Value;
use swoop_core::message::kept_images;
use swoop_core::{EventStream, ModelRequest, ProviderError, RequestStats, StreamEvent};

use crate::sse::SseParser;

#[derive(Clone)]
pub struct HttpClient {
    inner: reqwest::Client,
}

impl HttpClient {
    pub fn new() -> Result<Self, ProviderError> {
        let inner = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(120))
            .user_agent(concat!("Swoop/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| ProviderError::Config(format!("HTTP client: {e}")))?;
        Ok(Self { inner })
    }

    pub fn inner(&self) -> &reqwest::Client {
        &self.inner
    }
}

/// Decodes one SSE `data:` payload into Swoop events.
pub trait EventDecoder: Send + 'static {
    fn decode(&mut self, data: &str) -> Result<Vec<StreamEvent>, ProviderError>;
    /// Called once at the end of the stream to flush anything pending.
    fn finish(&mut self) -> Vec<StreamEvent> {
        Vec::new()
    }
}

impl<F> EventDecoder for F
where
    F: FnMut(Value) -> Result<Vec<StreamEvent>, ProviderError> + Send + 'static,
{
    fn decode(&mut self, data: &str) -> Result<Vec<StreamEvent>, ProviderError> {
        let value: Value = serde_json::from_str(data).map_err(|e| {
            ProviderError::Protocol(format!("bad JSON in stream: {e}: {}", truncate(data, 200)))
        })?;
        self(value)
    }
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

pub fn status_error(status: u16, body: &str) -> ProviderError {
    // Prefer the provider's own error message when the body is JSON.
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .or_else(|| v["error"].as_str())
                .or_else(|| v["message"].as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| truncate(body.trim(), 600));
    match status {
        401 | 403 => ProviderError::Auth(message),
        _ => ProviderError::Http {
            status,
            body: message,
        },
    }
}

/// Measures a request from the moment the provider starts building it.
pub struct RequestTimer {
    started: Instant,
    images: u32,
    image_bytes: u64,
}

impl RequestTimer {
    pub fn start(req: &ModelRequest<'_>) -> Self {
        let (images, image_bytes) = kept_images(req.messages, req.keep_frames);
        Self {
            started: Instant::now(),
            images,
            image_bytes,
        }
    }
}

/// POST a JSON body and decode the SSE response into an [`EventStream`].
/// The stream starts with a [`StreamEvent::Request`] describing how the request went.
pub async fn post_sse<D: EventDecoder>(
    http: &HttpClient,
    url: &str,
    headers: Vec<(String, String)>,
    body: Value,
    decoder: D,
    timer: RequestTimer,
) -> Result<EventStream, ProviderError> {
    let bytes = serde_json::to_vec(&body)
        .map_err(|e| ProviderError::Protocol(format!("cannot encode request: {e}")))?;
    drop(body);
    let body_bytes = bytes.len() as u64;
    let sent = Instant::now();
    let mut request = http
        .inner
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(bytes);
    for (k, v) in headers {
        request = request.header(k, v);
    }
    let response = request
        .send()
        .await
        .map_err(|e| ProviderError::Network(describe(&e)))?;
    let stats = RequestStats {
        build: sent - timer.started,
        headers: sent.elapsed(),
        body_bytes,
        images: timer.images,
        image_bytes: timer.image_bytes,
    };
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        return Err(status_error(status.as_u16(), &text));
    }
    let first = futures::stream::once(async move { Ok(StreamEvent::Request(stats)) });
    Ok(Box::pin(
        first.chain(decode_sse(response.bytes_stream(), decoder)),
    ))
}

/// Open a connection to `url`'s host ahead of time (DNS, TCP, TLS), so the first
/// real request does not pay for it. Errors are ignored: this is only a hint.
pub async fn warm_up(http: &HttpClient, url: &str) {
    let started = Instant::now();
    let result = http
        .inner
        .head(url)
        .timeout(Duration::from_secs(5))
        .send()
        .await;
    tracing::debug!(
        "warm-up {url}: {} in {:?}",
        match &result {
            Ok(r) => r.status().to_string(),
            Err(e) => e.to_string(),
        },
        started.elapsed()
    );
}

fn describe(e: &reqwest::Error) -> String {
    let mut s = e.to_string();
    let mut src = std::error::Error::source(e);
    while let Some(inner) = src {
        s.push_str(": ");
        s.push_str(&inner.to_string());
        src = inner.source();
    }
    s
}

struct DecodeState<S, D> {
    bytes: S,
    sse: SseParser,
    decoder: D,
    queue: VecDeque<Result<StreamEvent, ProviderError>>,
    done: bool,
}

impl<S, D: EventDecoder> DecodeState<S, D> {
    fn push_data(&mut self, data: &str) {
        if data.trim() == "[DONE]" {
            let flushed = self.decoder.finish();
            self.queue.extend(flushed.into_iter().map(Ok));
            return;
        }
        match self.decoder.decode(data) {
            Ok(events) => self.queue.extend(events.into_iter().map(Ok)),
            Err(e) => {
                self.queue.push_back(Err(e));
                self.done = true;
            }
        }
    }
}

/// Generic over the byte stream so tests can feed canned chunks.
pub fn decode_sse<S, B, E, D>(
    bytes: S,
    decoder: D,
) -> impl Stream<Item = Result<StreamEvent, ProviderError>> + Send
where
    S: Stream<Item = Result<B, E>> + Send + Unpin + 'static,
    B: AsRef<[u8]>,
    E: std::fmt::Display,
    D: EventDecoder,
{
    let state = DecodeState {
        bytes,
        sse: SseParser::default(),
        decoder,
        queue: VecDeque::new(),
        done: false,
    };
    futures::stream::unfold(state, |mut st| async move {
        loop {
            if let Some(ev) = st.queue.pop_front() {
                return Some((ev, st));
            }
            if st.done {
                return None;
            }
            match st.bytes.next().await {
                Some(Ok(chunk)) => {
                    for e in st.sse.feed(chunk.as_ref()) {
                        st.push_data(&e.data);
                        if st.done {
                            break;
                        }
                    }
                }
                Some(Err(e)) => {
                    st.queue
                        .push_back(Err(ProviderError::Network(e.to_string())));
                    st.done = true;
                }
                None => {
                    for e in st.sse.finish() {
                        st.push_data(&e.data);
                    }
                    let flushed = st.decoder.finish();
                    st.queue.extend(flushed.into_iter().map(Ok));
                    st.done = true;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn decodes_chunks_into_events() {
        let chunks: Vec<Result<&[u8], String>> = vec![
            Ok(b"data: {\"t\":\"a\"}\n\ndata: {\"t\""),
            Ok(b":\"b\"}\n\ndata: [DONE]\n\n"),
        ];
        let decoder = |v: Value| {
            Ok(vec![StreamEvent::TextDelta(
                v["t"].as_str().unwrap().to_string(),
            )])
        };
        let events: Vec<_> = decode_sse(futures::stream::iter(chunks), decoder)
            .collect()
            .await;
        let texts: Vec<_> = events
            .into_iter()
            .map(|e| match e.unwrap() {
                StreamEvent::TextDelta(t) => t,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(texts, vec!["a", "b"]);
    }

    #[test]
    fn maps_http_errors() {
        let e = status_error(
            401,
            &json!({"error": {"message": "invalid x-api-key"}}).to_string(),
        );
        assert!(matches!(e, ProviderError::Auth(m) if m == "invalid x-api-key"));
        let e = status_error(429, "slow down");
        assert!(matches!(e, ProviderError::Http { status: 429, body } if body == "slow down"));
    }
}
