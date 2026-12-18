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
        // Google's OpenAI-compatible endpoint wraps the error in an array.
        .map(|v| match v {
            Value::Array(mut a) if !a.is_empty() => a.swap_remove(0),
            v => v,
        })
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
    let mut retries = 0;
    let mut retry_wait = Duration::ZERO;
    let response = loop {
        let attempt = Instant::now();
        let mut request = http
            .inner
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(bytes.clone());
        for (k, v) in &headers {
            request = request.header(k, v);
        }
        let response = request
            .send()
            .await
            .map_err(|e| ProviderError::Network(describe(&e)))?;
        let status = response.status();
        if status.is_success() {
            break response;
        }
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = response.text().await.unwrap_or_default();
        match retry_delay(
            status.as_u16(),
            retry_after.as_deref(),
            &text,
            retries,
            retry_wait,
        ) {
            Some(wait) => {
                tracing::warn!(
                    "{status} from the model provider, retrying in {} ms",
                    wait.as_millis()
                );
                tokio::time::sleep(wait).await;
                retries += 1;
                retry_wait += attempt.elapsed();
            }
            None => return Err(status_error(status.as_u16(), &text)),
        }
    };
    drop(bytes);
    let stats = RequestStats {
        build: sent - timer.started,
        headers: sent.elapsed(),
        body_bytes,
        images: timer.images,
        image_bytes: timer.image_bytes,
        retries,
        retry_wait,
    };
    let first = futures::stream::once(async move { Ok(StreamEvent::Request(stats)) });
    Ok(Box::pin(
        first.chain(decode_sse(response.bytes_stream(), decoder)),
    ))
}

/// Retries for a provider that is busy, at most.
const MAX_RETRIES: u32 = 2;
/// Never spend longer than this on retries: past it, a person waiting for an
/// action is better served by the error.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(10);

/// How long to wait before retrying a refused request, or `None` to give up.
///
/// Only "busy" answers are retried: 429 (rate limit), 500, 502, 503, 504 and 529
/// (overloaded). The provider's own hint wins (`Retry-After` in seconds, or a
/// Google-style `"retryDelay": "3s"` in the body) unless it is too long;
/// otherwise 0.5 s, then 1.5 s.
pub fn retry_delay(
    status: u16,
    retry_after: Option<&str>,
    body: &str,
    retries: u32,
    spent: Duration,
) -> Option<Duration> {
    if !matches!(status, 429 | 500 | 502 | 503 | 504 | 529) || retries >= MAX_RETRIES {
        return None;
    }
    let hinted = retry_after
        .and_then(|v| v.trim().parse::<f64>().ok())
        .or_else(|| {
            let at = body.find("\"retryDelay\"")?;
            let rest = &body[at + 12..];
            let start = rest.find('"')? + 1;
            let end = start + rest[start..].find('"')?;
            rest[start..end].trim_end_matches('s').parse::<f64>().ok()
        })
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64);
    let wait = hinted.unwrap_or(match retries {
        0 => Duration::from_millis(500),
        _ => Duration::from_millis(1500),
    });
    (spent + wait <= MAX_RETRY_WAIT).then_some(wait)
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
        let google = r#"[{"error": {"code": 429, "message": "You exceeded your current quota. Please retry in 37s.", "status": "RESOURCE_EXHAUSTED"}}]"#;
        let e = status_error(429, google);
        assert!(
            matches!(e, ProviderError::Http { status: 429, body } if body.ends_with("retry in 37s."))
        );
    }

    #[test]
    fn retries_only_busy_answers_and_within_bounds() {
        let z = Duration::ZERO;
        assert_eq!(retry_delay(400, None, "", 0, z), None);
        assert_eq!(retry_delay(401, None, "", 0, z), None);
        assert_eq!(
            retry_delay(503, None, "", 0, z),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            retry_delay(503, None, "", 1, z),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(
            retry_delay(503, None, "", 2, z),
            None,
            "at most two retries"
        );
        assert_eq!(
            retry_delay(429, Some("3"), "", 0, z),
            Some(Duration::from_secs(3))
        );
        let google = r#"{"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"2s"}]}}"#;
        assert_eq!(
            retry_delay(429, None, google, 0, z),
            Some(Duration::from_secs(2))
        );
        // A hint longer than the budget gives up at once.
        assert_eq!(retry_delay(429, Some("40"), "", 0, z), None);
        assert_eq!(retry_delay(503, None, "", 1, Duration::from_secs(9)), None);
    }

    /// A one-shot HTTP server: answers each connection with the next response.
    async fn serve(responses: Vec<String>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            for r in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 65536];
                let mut got = Vec::new();
                // Read the headers and the body (Content-Length).
                loop {
                    let n = sock.read(&mut buf).await.unwrap();
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got);
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if got.len() >= end + 4 + len {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                sock.write_all(r.as_bytes()).await.unwrap();
                sock.shutdown().await.ok();
            }
        });
        format!("http://{addr}/v1/chat")
    }

    fn reply(status: &str, extra: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn a_busy_provider_is_retried_and_the_retry_is_recorded() {
        let url = serve(vec![
            reply(
                "503 Service Unavailable",
                "Content-Type: application/json\r\n",
                r#"{"error":{"message":"busy"}}"#,
            ),
            reply(
                "200 OK",
                "Content-Type: text/event-stream\r\n",
                "data: {\"t\":\"hi\"}\n\ndata: [DONE]\n\n",
            ),
        ])
        .await;
        let http = HttpClient::new().unwrap();
        let req = ModelRequest {
            system: "",
            messages: &[],
            tools: &[],
            max_tokens: 10,
            keep_frames: 0,
        };
        let decoder = |v: Value| {
            Ok(vec![StreamEvent::TextDelta(
                v["t"].as_str().unwrap().to_string(),
            )])
        };
        let stream = post_sse(
            &http,
            &url,
            vec![],
            json!({}),
            decoder,
            RequestTimer::start(&req),
        )
        .await
        .unwrap();
        let events: Vec<_> = stream.collect().await;
        match &events[0] {
            Ok(StreamEvent::Request(stats)) => {
                assert_eq!(stats.retries, 1);
                assert!(stats.retry_wait >= Duration::from_millis(500));
                assert!(stats.headers >= stats.retry_wait);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(&events[1], Ok(StreamEvent::TextDelta(t)) if t == "hi"));
    }

    #[tokio::test]
    async fn a_client_error_is_not_retried() {
        let url = serve(vec![reply(
            "400 Bad Request",
            "",
            r#"{"error":{"message":"bad model"}}"#,
        )])
        .await;
        let http = HttpClient::new().unwrap();
        let req = ModelRequest {
            system: "",
            messages: &[],
            tools: &[],
            max_tokens: 10,
            keep_frames: 0,
        };
        let r = post_sse(
            &http,
            &url,
            vec![],
            json!({}),
            |_: Value| Ok(vec![]),
            RequestTimer::start(&req),
        )
        .await;
        assert!(matches!(r, Err(ProviderError::Http { status: 400, body }) if body == "bad model"));
    }
}
