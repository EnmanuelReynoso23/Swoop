//! Anthropic Messages API (Claude), streamed.

use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::{json, Value};
use swoop_core::message::{frames_to_keep, Message, OMITTED_FRAME};
use swoop_core::{
    EventStream, ModelRequest, Provider, ProviderError, StreamEvent, ToolCall, ToolSpec, Usage,
};

use crate::http::{post_sse, HttpClient, RequestTimer};

pub struct Anthropic {
    pub(crate) http: HttpClient,
    pub(crate) base_url: String,
    pub(crate) api_key: String,
    pub(crate) model: String,
}

#[async_trait]
impl Provider for Anthropic {
    fn id(&self) -> String {
        format!("anthropic/{}", self.model)
    }

    async fn warm_up(&self) {
        crate::http::warm_up(&self.http, &self.base_url).await;
    }

    async fn stream(&self, req: ModelRequest<'_>) -> Result<EventStream, ProviderError> {
        let timer = RequestTimer::start(&req);
        let body = request_body(&self.model, &req);
        let url = format!("{}/v1/messages", self.base_url.trim_end_matches('/'));
        let headers = vec![
            ("x-api-key".to_string(), self.api_key.clone()),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
        ];
        let mut parser = StreamParser::default();
        post_sse(
            &self.http,
            &url,
            headers,
            body,
            move |ev| parser.feed(&ev),
            timer,
        )
        .await
    }
}

fn image_block(frame: &swoop_core::Frame) -> Value {
    json!({
        "type": "image",
        "source": {"type": "base64", "media_type": frame.media_type(), "data": frame.base64()}
    })
}

/// Build the request body. Pure, so it is unit-tested without a network.
pub fn request_body(model: &str, req: &ModelRequest<'_>) -> Value {
    let keep = frames_to_keep(req.messages, req.keep_frames);
    let mut messages: Vec<Value> = Vec::new();

    for (i, m) in req.messages.iter().enumerate() {
        let (role, content) = match m {
            Message::User { text, frame } => {
                let mut c = Vec::new();
                if let Some(f) = frame {
                    c.push(if keep[i] {
                        image_block(f)
                    } else {
                        json!({"type": "text", "text": OMITTED_FRAME})
                    });
                    if let Some(list) = f.elements.as_ref().filter(|_| keep[i]) {
                        c.push(json!({"type": "text", "text": list.text}));
                    }
                }
                c.push(json!({"type": "text", "text": text}));
                ("user", c)
            }
            Message::Assistant { text, calls } => {
                let mut c = Vec::new();
                if !text.trim().is_empty() {
                    c.push(json!({"type": "text", "text": text}));
                }
                for call in calls {
                    let input = if call.args.is_object() {
                        call.args.clone()
                    } else {
                        json!({})
                    };
                    c.push(json!({"type": "tool_use", "id": call.id, "name": call.name, "input": input}));
                }
                if c.is_empty() {
                    c.push(json!({"type": "text", "text": "…"}));
                }
                ("assistant", c)
            }
            Message::ToolResults {
                results,
                frame,
                note,
            } => {
                let mut c: Vec<Value> = results
                    .iter()
                    .map(|r| {
                        json!({
                            "type": "tool_result",
                            "tool_use_id": r.call_id,
                            "content": r.content,
                            "is_error": r.is_error,
                        })
                    })
                    .collect();
                if let Some(f) = frame {
                    c.push(if keep[i] {
                        image_block(f)
                    } else {
                        json!({"type": "text", "text": OMITTED_FRAME})
                    });
                    if let Some(list) = f.elements.as_ref().filter(|_| keep[i]) {
                        c.push(json!({"type": "text", "text": list.text}));
                    }
                }
                if let Some(n) = note {
                    c.push(json!({"type": "text", "text": n}));
                }
                ("user", c)
            }
        };
        // The API requires alternating roles: merge consecutive same-role turns.
        match messages.last_mut() {
            Some(last) if last["role"] == role => {
                last["content"]
                    .as_array_mut()
                    .expect("content array")
                    .extend(content);
            }
            _ => messages.push(json!({"role": role, "content": content})),
        }
    }

    let mut tools: Vec<Value> = req.tools.iter().map(tool_json).collect();
    if let Some(last) = tools.last_mut() {
        last["cache_control"] = json!({"type": "ephemeral"});
    }

    json!({
        "model": model,
        "max_tokens": req.max_tokens,
        "stream": true,
        "system": [{"type": "text", "text": req.system, "cache_control": {"type": "ephemeral"}}],
        "tools": tools,
        "messages": messages,
    })
}

fn tool_json(t: &ToolSpec) -> Value {
    json!({"name": t.name, "description": t.description, "input_schema": t.parameters})
}

/// Anthropic counts cached prompt tokens separately from `input_tokens`;
/// Swoop's [`Usage::input_tokens`] includes them.
fn usage(u: &Value) -> Option<Usage> {
    if !u.is_object() {
        return None;
    }
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    let cache_read = n("cache_read_input_tokens");
    let cache_write = n("cache_creation_input_tokens");
    Some(Usage {
        input_tokens: n("input_tokens") + cache_read + cache_write,
        output_tokens: n("output_tokens"),
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
    })
}

struct PendingTool {
    id: String,
    name: String,
    json: String,
}

/// Turns Anthropic stream events into Swoop events. A tool call is emitted the
/// moment its content block closes, while later blocks are still streaming.
#[derive(Default)]
pub struct StreamParser {
    pending: HashMap<u64, PendingTool>,
    stop_reason: Option<String>,
}

impl StreamParser {
    pub fn feed(&mut self, data: &Value) -> Result<Vec<StreamEvent>, ProviderError> {
        let mut out = Vec::new();
        match data["type"].as_str().unwrap_or_default() {
            "message_start" => {
                if let Some(u) = usage(&data["message"]["usage"]) {
                    out.push(StreamEvent::Usage(u));
                }
            }
            "content_block_start" => {
                let block = &data["content_block"];
                if block["type"] == "tool_use" {
                    let index = data["index"].as_u64().unwrap_or(0);
                    let initial = match &block["input"] {
                        Value::Object(o) if !o.is_empty() => block["input"].to_string(),
                        _ => String::new(),
                    };
                    self.pending.insert(
                        index,
                        PendingTool {
                            id: block["id"].as_str().unwrap_or_default().to_string(),
                            name: block["name"].as_str().unwrap_or_default().to_string(),
                            json: initial,
                        },
                    );
                }
            }
            "content_block_delta" => {
                let delta = &data["delta"];
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        if let Some(t) = delta["text"].as_str() {
                            if !t.is_empty() {
                                out.push(StreamEvent::TextDelta(t.to_string()));
                            }
                        }
                    }
                    "input_json_delta" => {
                        let index = data["index"].as_u64().unwrap_or(0);
                        if let (Some(p), Some(part)) =
                            (self.pending.get_mut(&index), delta["partial_json"].as_str())
                        {
                            p.json.push_str(part);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = data["index"].as_u64().unwrap_or(0);
                if let Some(p) = self.pending.remove(&index) {
                    let args = if p.json.trim().is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(&p.json).unwrap_or(Value::String(p.json))
                    };
                    out.push(StreamEvent::ToolCall(ToolCall {
                        id: p.id,
                        name: p.name,
                        args,
                        extra: None,
                    }));
                }
            }
            "message_delta" => {
                if let Some(r) = data["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(r.to_string());
                }
                if let Some(u) = usage(&data["usage"]) {
                    out.push(StreamEvent::Usage(u));
                }
            }
            "message_stop" => out.push(StreamEvent::Finished {
                stop_reason: self.stop_reason.take(),
            }),
            "error" => {
                let msg = data["error"]["message"].as_str().unwrap_or("unknown error");
                let kind = data["error"]["type"].as_str().unwrap_or("error");
                return Err(ProviderError::Protocol(format!("{kind}: {msg}")));
            }
            _ => {}
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;
    use swoop_core::message::ToolResult;
    use swoop_core::{tools::tool_specs, Frame, Rect};

    fn frame() -> Frame {
        Frame {
            seq: 1,
            width: 10,
            height: 10,
            monitor: Rect {
                x: 0,
                y: 0,
                width: 10,
                height: 10,
            },
            captured_at: Instant::now(),
            image: Arc::new(vec![1, 2, 3]),
            timing: Default::default(),
            elements: None,
        }
    }

    #[test]
    fn builds_alternating_messages_with_recent_images_only() {
        let call = ToolCall {
            id: "t1".into(),
            name: "click".into(),
            args: json!({"x": 1, "y": 2}),
            extra: None,
        };
        let messages = vec![
            Message::User {
                text: "hola".into(),
                frame: Some(frame()),
            },
            Message::Assistant {
                text: String::new(),
                calls: vec![call],
            },
            Message::ToolResults {
                results: vec![ToolResult::ok("t1", "ok")],
                frame: None,
                note: Some("stopped".into()),
            },
            Message::User {
                text: "otra".into(),
                frame: Some(frame()),
            },
        ];
        let tools = tool_specs();
        let req = ModelRequest {
            system: "sys",
            messages: &messages,
            tools: &tools,
            max_tokens: 100,
            keep_frames: 1,
        };
        let body = request_body("claude-x", &req);
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3, "tool results + next user turn merged");
        assert_eq!(
            msgs[0]["content"][0]["type"], "text",
            "old frame replaced by placeholder"
        );
        assert_eq!(msgs[1]["content"][0]["type"], "tool_use");
        let last = msgs[2]["content"].as_array().unwrap();
        assert_eq!(last[0]["type"], "tool_result");
        assert!(last.iter().any(|b| b["type"] == "image"));
        assert_eq!(
            body["tools"].as_array().unwrap().last().unwrap()["cache_control"]["type"],
            "ephemeral"
        );
        assert_eq!(body["stream"], true);
    }

    #[test]
    fn emits_tool_calls_as_their_blocks_close() {
        let events = [
            json!({"type": "message_start", "message": {}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Voy"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "a", "name": "click", "input": {}}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"x\": 1"}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": ", \"y\": 2}"}}),
            json!({"type": "content_block_stop", "index": 1}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "b", "name": "done", "input": {}}}),
            json!({"type": "content_block_stop", "index": 2}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}),
            json!({"type": "message_stop"}),
        ];
        let mut p = StreamParser::default();
        let mut out = Vec::new();
        let mut first_call_at = None;
        for (i, e) in events.iter().enumerate() {
            let evs = p.feed(e).unwrap();
            if first_call_at.is_none() && evs.iter().any(|e| matches!(e, StreamEvent::ToolCall(_)))
            {
                first_call_at = Some(i);
            }
            out.extend(evs);
        }
        assert_eq!(
            first_call_at,
            Some(7),
            "emitted at its own block stop, before the next block"
        );
        assert_eq!(
            out,
            vec![
                StreamEvent::TextDelta("Voy".into()),
                StreamEvent::ToolCall(ToolCall {
                    id: "a".into(),
                    name: "click".into(),
                    args: json!({"x": 1, "y": 2}),
                    extra: None,
                }),
                StreamEvent::ToolCall(ToolCall {
                    id: "b".into(),
                    name: "done".into(),
                    args: json!({}),
                    extra: None,
                }),
                StreamEvent::Finished {
                    stop_reason: Some("tool_use".into())
                },
            ]
        );
    }

    #[test]
    fn surfaces_stream_errors() {
        let mut p = StreamParser::default();
        let err = p.feed(&json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}));
        assert!(err.unwrap_err().to_string().contains("overloaded_error"));
    }

    #[test]
    fn reports_usage_including_cached_tokens() {
        let mut p = StreamParser::default();
        let start = p
            .feed(&json!({"type": "message_start", "message": {"usage": {
                "input_tokens": 50, "cache_read_input_tokens": 3000,
                "cache_creation_input_tokens": 200, "output_tokens": 1}}}))
            .unwrap();
        assert_eq!(
            start,
            vec![StreamEvent::Usage(Usage {
                input_tokens: 3250,
                output_tokens: 1,
                cache_read_tokens: 3000,
                cache_write_tokens: 200,
            })]
        );
        let delta = p
            .feed(&json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 42}}))
            .unwrap();
        assert!(matches!(&delta[0], StreamEvent::Usage(u) if u.output_tokens == 42));
    }
}
