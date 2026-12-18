//! OpenAI Chat Completions API, streamed. Also used for Gemini, OpenRouter,
//! Ollama, LM Studio, vLLM and any other OpenAI-compatible server.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde_json::{json, Value};
use swoop_core::message::{frames_to_keep, Message, OMITTED_FRAME};
use swoop_core::{
    EventStream, ModelRequest, Provider, ProviderError, StreamEvent, ToolCall, Usage,
};

use crate::http::{post_sse, EventDecoder, HttpClient, RequestTimer};

pub struct OpenAiCompatible {
    pub(crate) http: HttpClient,
    pub(crate) preset_id: String,
    pub(crate) base_url: String,
    pub(crate) api_key: Option<String>,
    pub(crate) model: String,
    pub(crate) max_tokens_field: &'static str,
    pub(crate) extra_headers: Vec<(String, String)>,
    /// Ask for token usage at the end of the stream (`stream_options.include_usage`).
    pub(crate) stream_usage: bool,
    pub(crate) reasoning_effort: Option<String>,
}

#[async_trait]
impl Provider for OpenAiCompatible {
    fn id(&self) -> String {
        format!("{}/{}", self.preset_id, self.model)
    }

    async fn warm_up(&self) {
        crate::http::warm_up(&self.http, &self.base_url).await;
    }

    async fn stream(&self, req: ModelRequest<'_>) -> Result<EventStream, ProviderError> {
        let timer = RequestTimer::start(&req);
        let body = self.body(&req);
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let mut headers = self.extra_headers.clone();
        if let Some(key) = self.api_key.as_deref().filter(|k| !k.is_empty()) {
            headers.push(("Authorization".into(), format!("Bearer {key}")));
        }
        post_sse(
            &self.http,
            &url,
            headers,
            body,
            StreamParser::default(),
            timer,
        )
        .await
    }
}

impl OpenAiCompatible {
    fn body(&self, req: &ModelRequest<'_>) -> Value {
        let mut body = request_body(&self.model, self.max_tokens_field, req);
        if self.stream_usage {
            body["stream_options"] = json!({"include_usage": true});
        }
        if let Some(effort) = &self.reasoning_effort {
            body["reasoning_effort"] = json!(effort);
        }
        body
    }
}

fn image_part(frame: &swoop_core::Frame) -> Value {
    json!({
        "type": "image_url",
        "image_url": {"url": format!("data:{};base64,{}", frame.media_type(), frame.base64())}
    })
}

pub fn request_body(model: &str, max_tokens_field: &str, req: &ModelRequest<'_>) -> Value {
    let keep = frames_to_keep(req.messages, req.keep_frames);
    let mut messages = vec![json!({"role": "system", "content": req.system})];

    for (i, m) in req.messages.iter().enumerate() {
        match m {
            Message::User { text, frame } => {
                let mut parts = vec![json!({"type": "text", "text": text})];
                if let Some(f) = frame {
                    parts.push(if keep[i] {
                        image_part(f)
                    } else {
                        json!({"type": "text", "text": OMITTED_FRAME})
                    });
                    if let Some(list) = f.elements.as_ref().filter(|_| keep[i]) {
                        parts.push(json!({"type": "text", "text": list.text}));
                    }
                }
                messages.push(json!({"role": "user", "content": parts}));
            }
            Message::Assistant { text, calls } => {
                let mut msg = json!({"role": "assistant", "content": text});
                if !calls.is_empty() {
                    msg["tool_calls"] = calls
                        .iter()
                        .map(|c| {
                            let mut call = json!({
                                "id": c.id,
                                "type": "function",
                                "function": {"name": c.name, "arguments": c.args.to_string()}
                            });
                            // Back exactly as received: Gemini needs its signatures.
                            if let Some(extra) = &c.extra {
                                call["extra_content"] = extra.clone();
                            }
                            call
                        })
                        .collect();
                }
                messages.push(msg);
            }
            Message::ToolResults {
                results,
                frame,
                note,
            } => {
                for r in results {
                    let content = if r.is_error {
                        format!("error: {}", r.content)
                    } else {
                        r.content.clone()
                    };
                    messages.push(
                        json!({"role": "tool", "tool_call_id": r.call_id, "content": content}),
                    );
                }
                // Most OpenAI-compatible servers only accept images in user messages.
                let mut parts = Vec::new();
                if let Some(n) = note {
                    parts.push(json!({"type": "text", "text": n}));
                }
                if let Some(f) = frame {
                    parts.push(json!({"type": "text", "text": "Screen after your actions:"}));
                    parts.push(if keep[i] {
                        image_part(f)
                    } else {
                        json!({"type": "text", "text": OMITTED_FRAME})
                    });
                    if let Some(list) = f.elements.as_ref().filter(|_| keep[i]) {
                        parts.push(json!({"type": "text", "text": list.text}));
                    }
                }
                if !parts.is_empty() {
                    messages.push(json!({"role": "user", "content": parts}));
                }
            }
        }
    }

    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.parameters}}))
        .collect();

    let mut body = json!({
        "model": model,
        "stream": true,
        "messages": messages,
        "tools": tools,
        "tool_choice": "auto",
    });
    body[max_tokens_field] = json!(req.max_tokens);
    body
}

/// OpenAI-style usage; `prompt_tokens` already includes cached tokens.
fn usage(u: &Value) -> Option<Usage> {
    let prompt = u["prompt_tokens"].as_u64()?;
    Some(Usage {
        input_tokens: prompt,
        output_tokens: u["completion_tokens"].as_u64().unwrap_or(0),
        cache_read_tokens: u["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0),
        cache_write_tokens: 0,
    })
}

#[derive(Debug, Default)]
struct PendingTool {
    id: String,
    name: String,
    args: String,
    /// `extra_content` sent with the call (Gemini's thought signature).
    extra: Option<Value>,
    emitted: bool,
}

/// Accumulates streamed tool-call fragments. A call is emitted as soon as its
/// arguments form a complete JSON object, or when the next call starts, so
/// actions start before the reply ends.
#[derive(Default)]
pub struct StreamParser {
    pending: BTreeMap<u64, PendingTool>,
    finished: bool,
    next_auto_id: u64,
}

impl StreamParser {
    fn emit(p: &mut PendingTool, out: &mut Vec<StreamEvent>) {
        if p.emitted || p.name.is_empty() {
            return;
        }
        p.emitted = true;
        let args = if p.args.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&p.args).unwrap_or_else(|_| Value::String(p.args.clone()))
        };
        out.push(StreamEvent::ToolCall(ToolCall {
            id: p.id.clone(),
            name: p.name.clone(),
            args,
            extra: p.extra.clone(),
        }));
    }

    fn flush_all(&mut self, out: &mut Vec<StreamEvent>) {
        for p in self.pending.values_mut() {
            Self::emit(p, out);
        }
    }

    pub fn feed(&mut self, data: &Value) -> Result<Vec<StreamEvent>, ProviderError> {
        let mut out = Vec::new();
        if let Some(err) = data.get("error") {
            let msg = err["message"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| err.to_string());
            return Err(ProviderError::Protocol(msg));
        }
        if let Some(u) = usage(&data["usage"]) {
            out.push(StreamEvent::Usage(u));
        }
        let Some(choices) = data["choices"].as_array() else {
            return Ok(out);
        };
        for choice in choices {
            let delta = &choice["delta"];
            if let Some(t) = delta["content"].as_str() {
                if !t.is_empty() {
                    out.push(StreamEvent::TextDelta(t.to_string()));
                }
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for tc in calls {
                    let id = tc["id"].as_str().filter(|s| !s.is_empty());
                    let index = match tc["index"].as_u64() {
                        Some(i) => i,
                        // Some servers omit `index`: a new id means a new call.
                        None => match (id, self.pending.iter().next_back()) {
                            (Some(id), Some((&i, p))) if p.id == id => i,
                            (_, Some((&i, _))) if id.is_none() => i,
                            (_, last) => last.map(|(&i, _)| i + 1).unwrap_or(0),
                        },
                    };
                    if !self.pending.contains_key(&index) {
                        // A new call starts: every earlier call is complete.
                        for (_, p) in self.pending.range_mut(..index) {
                            Self::emit(p, &mut out);
                        }
                        let id = id.map(str::to_string).unwrap_or_else(|| {
                            self.next_auto_id += 1;
                            format!("call_{}", self.next_auto_id)
                        });
                        self.pending.insert(
                            index,
                            PendingTool {
                                id,
                                ..Default::default()
                            },
                        );
                    }
                    let p = self.pending.get_mut(&index).expect("inserted above");
                    if p.emitted {
                        continue;
                    }
                    if let Some(extra) = tc.get("extra_content").filter(|v| !v.is_null()) {
                        p.extra = Some(extra.clone());
                    }
                    if let Some(name) = tc["function"]["name"].as_str() {
                        if p.name.is_empty() || !p.name.ends_with(name) {
                            p.name.push_str(name);
                        }
                    }
                    match &tc["function"]["arguments"] {
                        Value::String(s) => p.args.push_str(s),
                        // Some servers send arguments as an object.
                        v @ Value::Object(_) => p.args = v.to_string(),
                        _ => {}
                    }
                    if p.args.trim_end().ends_with('}')
                        && serde_json::from_str::<Value>(&p.args).is_ok_and(|v| v.is_object())
                    {
                        Self::emit(p, &mut out);
                    }
                }
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                self.flush_all(&mut out);
                if !self.finished {
                    self.finished = true;
                    out.push(StreamEvent::Finished {
                        stop_reason: Some(reason.to_string()),
                    });
                }
            }
        }
        Ok(out)
    }
}

impl EventDecoder for StreamParser {
    fn decode(&mut self, data: &str) -> Result<Vec<StreamEvent>, ProviderError> {
        let value: Value = serde_json::from_str(data)
            .map_err(|e| ProviderError::Protocol(format!("bad JSON in stream: {e}")))?;
        self.feed(&value)
    }

    fn finish(&mut self) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        self.flush_all(&mut out);
        if !self.finished {
            self.finished = true;
            out.push(StreamEvent::Finished { stop_reason: None });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;
    use swoop_core::message::ToolResult;
    use swoop_core::{tools::tool_specs, Frame, Rect};

    fn chunk(delta: Value) -> Value {
        json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]})
    }

    fn calls(events: &[StreamEvent]) -> Vec<ToolCall> {
        events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolCall(c) => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn emits_each_call_as_soon_as_its_json_closes() {
        let mut p = StreamParser::default();
        let e1 = p.feed(&chunk(json!({"tool_calls": [{"index": 0, "id": "a", "type": "function", "function": {"name": "click", "arguments": ""}}]}))).unwrap();
        assert!(calls(&e1).is_empty());
        let e2 = p
            .feed(&chunk(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"x\": 1, "}}]}),
            ))
            .unwrap();
        assert!(calls(&e2).is_empty());
        let e3 = p
            .feed(&chunk(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"y\": 2}"}}]}),
            ))
            .unwrap();
        assert_eq!(
            calls(&e3),
            vec![ToolCall {
                id: "a".into(),
                name: "click".into(),
                args: json!({"x": 1, "y": 2}),
                extra: None,
            }]
        );
        let e4 = p.feed(&chunk(json!({"tool_calls": [{"index": 1, "id": "b", "function": {"name": "done", "arguments": "{\"summary\":\"ok\"}"}}]}))).unwrap();
        assert_eq!(calls(&e4).len(), 1);
        let end = p
            .feed(&json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}))
            .unwrap();
        assert_eq!(
            end,
            vec![StreamEvent::Finished {
                stop_reason: Some("tool_calls".into())
            }]
        );
        assert_eq!(p.finish(), vec![], "nothing emitted twice");
    }

    #[test]
    fn handles_servers_without_index_or_with_object_arguments() {
        let mut p = StreamParser::default();
        let mut out = p.feed(&chunk(json!({"content": "ok", "tool_calls": [{"id": "x", "function": {"name": "wait", "arguments": {"seconds": 1}}}]}))).unwrap();
        out.extend(p.feed(&chunk(json!({"tool_calls": [{"id": "y", "function": {"name": "say", "arguments": "{\"text\":\"hi\"}"}}]}))).unwrap());
        out.extend(p.finish());
        let c = calls(&out);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].args, json!({"seconds": 1}));
        assert_eq!(c[1].id, "y");
        assert_eq!(out[0], StreamEvent::TextDelta("ok".into()));
    }

    #[test]
    fn flushes_incomplete_json_at_end() {
        let mut p = StreamParser::default();
        p.feed(&chunk(json!({"tool_calls": [{"index": 0, "function": {"name": "click", "arguments": "{\"x\": 1"}}]}))).unwrap();
        let out = p.finish();
        let c = calls(&out);
        assert_eq!(c.len(), 1);
        assert!(
            c[0].args.is_string(),
            "invalid JSON is passed through so the model gets an error"
        );
        assert!(c[0].id.starts_with("call_"));
    }

    #[test]
    fn reads_usage_from_the_final_chunk() {
        let mut p = StreamParser::default();
        let out = p
            .feed(
                &json!({"choices": [], "usage": {"prompt_tokens": 1200, "completion_tokens": 30,
                "prompt_tokens_details": {"cached_tokens": 1000}}}),
            )
            .unwrap();
        assert_eq!(
            out,
            vec![StreamEvent::Usage(Usage {
                input_tokens: 1200,
                output_tokens: 30,
                cache_read_tokens: 1000,
                cache_write_tokens: 0,
            })]
        );
        // Some servers omit `choices` entirely in the usage chunk.
        let out = p
            .feed(&json!({"usage": {"prompt_tokens": 5, "completion_tokens": 1}}))
            .unwrap();
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn builds_body_with_images_in_user_messages() {
        let frame = Frame {
            seq: 1,
            width: 4,
            height: 4,
            monitor: Rect {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
            },
            captured_at: Instant::now(),
            image: Arc::new(vec![9]),
            timing: Default::default(),
            elements: None,
        };
        let messages = vec![
            Message::User {
                text: "hola".into(),
                frame: Some(frame.clone()),
            },
            Message::Assistant {
                text: String::new(),
                calls: vec![ToolCall {
                    id: "a".into(),
                    name: "click".into(),
                    args: json!({"x": 1, "y": 1}),
                    extra: None,
                }],
            },
            Message::ToolResults {
                results: vec![ToolResult::error("a", "boom")],
                frame: Some(frame),
                note: Some("The person said: no".into()),
            },
        ];
        let tools = tool_specs();
        let req = ModelRequest {
            system: "sys",
            messages: &messages,
            tools: &tools,
            max_tokens: 50,
            keep_frames: 1,
        };
        let body = request_body("gpt-x", "max_completion_tokens", &req);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["content"][1]["text"], OMITTED_FRAME);
        assert_eq!(
            msgs[2]["tool_calls"][0]["function"]["arguments"],
            "{\"x\":1,\"y\":1}"
        );
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["content"], "error: boom");
        assert_eq!(msgs[4]["role"], "user");
        assert!(msgs[4]["content"][2]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,"));
        assert_eq!(body["max_completion_tokens"], 50);
        assert_eq!(body["tools"][0]["type"], "function");
    }

    #[test]
    fn reasoning_effort_is_sent_only_when_set() {
        let req = ModelRequest {
            system: "s",
            messages: &[],
            tools: &[],
            max_tokens: 10,
            keep_frames: 0,
        };
        for (effort, sent) in [(Some(" low "), Some("low")), (Some(""), None), (None, None)] {
            let r = crate::build(&crate::ProviderSpec {
                preset: "gemini".into(),
                api_key: Some("k".into()),
                reasoning_effort: effort.map(str::to_string),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(r.provider.id(), "gemini/gemini-3.8-flash");
            let p = OpenAiCompatible {
                http: HttpClient::new().unwrap(),
                preset_id: "gemini".into(),
                base_url: String::new(),
                api_key: None,
                model: "m".into(),
                max_tokens_field: "max_tokens",
                extra_headers: vec![],
                stream_usage: false,
                reasoning_effort: effort
                    .map(str::trim)
                    .filter(|e| !e.is_empty())
                    .map(str::to_string),
            };
            assert_eq!(p.body(&req)["reasoning_effort"].as_str(), sent);
        }
    }

    #[test]
    fn thought_signatures_go_back_with_their_calls() {
        let mut p = StreamParser::default();
        let sig = json!({"google": {"thought_signature": "c2lnbmF0dXJl"}});
        let out = p
            .feed(&chunk(
                json!({"tool_calls": [{"index": 0, "id": "a", "type": "function",
                "extra_content": sig,
                "function": {"name": "click", "arguments": "{\"x\": 1, \"y\": 2}"}}]}),
            ))
            .unwrap();
        let call = calls(&out).remove(0);
        assert_eq!(call.extra.as_ref(), Some(&sig));
        let msgs = [Message::Assistant {
            text: String::new(),
            calls: vec![call],
        }];
        let req = ModelRequest {
            system: "s",
            messages: &msgs,
            tools: &[],
            max_tokens: 10,
            keep_frames: 1,
        };
        let body = request_body("m", "max_tokens", &req);
        let sent = &body["messages"][1]["tool_calls"][0];
        assert_eq!(sent["extra_content"], sig);
        // Calls without provider data send none.
        let mut plain = StreamParser::default();
        let out = plain
            .feed(&chunk(json!({"tool_calls": [{"index": 0, "id": "b", "function": {"name": "done", "arguments": "{}"}}]})))
            .unwrap();
        assert_eq!(calls(&out)[0].extra, None);
    }
}
