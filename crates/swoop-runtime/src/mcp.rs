//! `swoop mcp`: Swoop as an MCP server over stdio.
//!
//! Claude Code, Claude Desktop or any other MCP client is the brain and signs in
//! with the person's own account. Swoop supplies eyes and hands: a screenshot
//! with the numbered element list, then click, type, keys, scroll, drag and wait.
//! Each action returns the screen as it is afterwards, so the model sees the
//! result straight away.
//!
//! The safety policy still applies: blocked actions never run, and actions it
//! wants reviewed come back as a request to ask the person first. Screenshots are
//! only sent to the client; the server keeps no image between calls.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use swoop_capture::{CaptureScreen, XcapGrabber};
use swoop_core::{
    Accessibility, Action, Control, CoordMode, ElementList, Executor, Frame, Platform, Policy,
    Screen, UiElement, Verdict,
};
use swoop_input::{spawn_monitor, EnigoExecutor, InputConfig, MonitorConfig};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::{capture_config, policy, Settings};

const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const A11Y_TIMEOUT: Duration = Duration::from_millis(500);
const FOCUS_TIMEOUT: Duration = Duration::from_millis(200);
/// The tools from the agent's own set that make sense for an outside model.
const ACTIONS: &[&str] = &[
    "click",
    "type_text",
    "press_keys",
    "scroll",
    "drag",
    "move_mouse",
    "wait",
];

const INSTRUCTIONS: &str = "Swoop controls this computer's mouse and keyboard. \
Start with `screenshot`. Coordinates are pixels in the latest screenshot. When the \
element list names what you want, pass `element` (its number) instead of x and y: it \
is exact. Every action returns the screen as it is afterwards, so check it before the \
next step. Ask the person before anything hard to undo or that affects other people \
(sending, posting, paying, deleting). If Swoop blocks an action, do not work around \
it. If it asks for the person's OK, ask them in the chat and only then repeat the \
call with \"confirmed\": true.";

/// Serve MCP on stdin/stdout until the client closes stdin.
pub async fn serve(settings: &Settings) -> Result<(), String> {
    let server = Server::start(settings).await?;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => server.handle(msg).await,
            Err(e) => Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(reply) = reply {
            let mut bytes = serde_json::to_vec(&reply).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            out.write_all(&bytes).await.map_err(|e| e.to_string())?;
            out.flush().await.map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

struct Server {
    screen: Arc<dyn Screen>,
    executor: Arc<dyn Executor>,
    policy: Arc<dyn Policy>,
    a11y: Option<Arc<dyn Accessibility>>,
    control: Arc<Control>,
    platform: Platform,
    settle: Duration,
    /// The latest screenshot's geometry and elements, without its image:
    /// what coordinates and element numbers in the next call refer to.
    last: tokio::sync::Mutex<Option<Frame>>,
    _monitor: Option<swoop_input::MonitorHandle>,
}

impl Server {
    async fn start(s: &Settings) -> Result<Server, String> {
        let factory = XcapGrabber::factory(s.monitor);
        CaptureScreen::probe(&factory).map_err(|e| format!("cannot capture the screen: {e}"))?;
        let screen: Arc<dyn Screen> = Arc::new(CaptureScreen::new(capture_config(s), factory));
        let control = Control::new();
        control.begin_task();
        let executor: Arc<dyn Executor> = Arc::new(EnigoExecutor::new(
            InputConfig {
                mouse_speed: s.mouse_speed,
                max_glide: Duration::from_millis(s.max_glide_ms),
                typing_delay: Duration::from_millis(s.typing_delay_ms),
                repeat_key_gap_ms: s.repeat_key_gap_ms,
                ..Default::default()
            },
            control.clone(),
        ));
        // Esc twice stops Swoop; the next call tells the model.
        let monitor = spawn_monitor(control.clone(), MonitorConfig::default(), |_| {})
            .map_err(|e| tracing::warn!("{e}"))
            .ok();
        let a11y = if s.accessibility {
            swoop_a11y::connect(true)
                .await
                .map_err(|e| tracing::info!("no element lists: {e}"))
                .ok()
        } else {
            None
        };
        Ok(Server {
            screen,
            executor,
            policy: policy(s),
            a11y,
            control,
            platform: Platform::current(),
            settle: s.settle_timeout(),
            last: tokio::sync::Mutex::new(None),
            _monitor: monitor,
        })
    }

    /// Answer one JSON-RPC message; `None` for notifications.
    async fn handle(&self, msg: Value) -> Option<Value> {
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        Some(match method {
            "initialize" => {
                let asked = params["protocolVersion"].as_str().unwrap_or("");
                let version = PROTOCOL_VERSIONS
                    .iter()
                    .find(|v| **v == asked)
                    .unwrap_or(&PROTOCOL_VERSIONS[1]);
                ok(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {"listChanged": false}},
                        "serverInfo": {"name": "swoop", "version": env!("CARGO_PKG_VERSION")},
                        "instructions": INSTRUCTIONS,
                    }),
                )
            }
            "ping" => ok(id, json!({})),
            "tools/list" => ok(id, json!({ "tools": tools() })),
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or("").to_string();
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                ok(id, self.call(&name, args).await)
            }
            "resources/list" => ok(id, json!({"resources": []})),
            "prompts/list" => ok(id, json!({"prompts": []})),
            _ => error(id, -32601, &format!("unknown method {method:?}")),
        })
    }

    async fn call(&self, name: &str, args: Value) -> Value {
        self.screen.set_active(true);
        let result = self.call_inner(name, args).await;
        self.screen.set_active(false);
        match result {
            Ok(content) => json!({"content": content, "isError": false}),
            Err(content) => json!({"content": content, "isError": true}),
        }
    }

    async fn call_inner(&self, name: &str, mut args: Value) -> Result<Vec<Value>, Vec<Value>> {
        if name == "screenshot" {
            return self.look(false, "").await.map_err(text);
        }
        if !ACTIONS.contains(&name) {
            return Err(text(format!("unknown tool {name:?}")));
        }
        if self.control.is_cancelled() {
            self.control.begin_task();
            return Err(text(
                "The person stopped Swoop (Esc twice). Do not continue; ask them what to do.",
            ));
        }
        self.control.resume();

        let frame = match self.last.lock().await.clone() {
            Some(f) => f,
            None => {
                // No screenshot yet: coordinates would mean nothing.
                let mut c = self.look(false, "").await.map_err(text)?;
                c.insert(
                    0,
                    text_block("Took a first screenshot. Look at it, then call again."),
                );
                return Err(c);
            }
        };
        if matches!(name, "click" | "move_mouse" | "scroll") {
            if let Some(id) = args.get("element").and_then(element_id) {
                let Some(e) = frame.elements.as_ref().and_then(|l| l.get(id)) else {
                    return Err(text(format!(
                        "element {id} is not on the latest screen; take a screenshot"
                    )));
                };
                let p = frame.from_screen(e.center(), CoordMode::Pixels);
                args["x"] = json!(p.x);
                args["y"] = json!(p.y);
            }
        }
        let confirmed = args["confirmed"].as_bool().unwrap_or(false);
        let mut action = Action::from_tool_call(name, &args, self.platform)
            .map_err(|e| text(format!("invalid call: {e}")))?
            .map_points(|p| frame.to_screen(p, CoordMode::Pixels));

        if let Action::Wait { seconds } = action {
            tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
            return self
                .look(false, &format!("waited {seconds:.1}s"))
                .await
                .map_err(text);
        }

        let mut verdict = self.policy.assess(&action);
        if let Action::TypeText { paced, .. } = &mut action {
            let focus = self.focus().await;
            // Outside a text field keys are commands: type them at a person's pace.
            *paced = focus.as_ref().is_some_and(|e| !e.editable && !e.password);
            if verdict == Verdict::Allow && focus.is_some_and(|e| e.password) {
                verdict = Verdict::Confirm("it types into a password field".into());
            }
        }
        match verdict {
            Verdict::Allow => {}
            Verdict::Block(reason) => {
                return Err(text(format!(
                    "Blocked by Swoop's safety policy: {reason}. Do not work around this; tell the person."
                )))
            }
            Verdict::Confirm(reason) if !confirmed => {
                return Err(text(format!(
                    "Not done: {} needs the person's OK ({reason}). Ask them in the chat; \
                     if they agree, repeat the call with \"confirmed\": true.",
                    action.describe()
                )))
            }
            Verdict::Confirm(_) => {}
        }

        // The screen before the action, so the result waits for its effect.
        self.screen.mark_before();
        let done = self.executor.execute(&action).await;
        let note = match &done {
            Ok(_) => format!("done: {}", action.describe()),
            Err(e) => format!("failed: {e}"),
        };
        let content = self.look(true, &note).await.map_err(text)?;
        if done.is_err() {
            Err(content)
        } else {
            Ok(content)
        }
    }

    /// Capture the screen (after it settles, with `settle`) and its elements.
    /// Returns the content blocks for the client and keeps the geometry.
    async fn look(&self, settle: bool, note: &str) -> Result<Vec<Value>, String> {
        let capture = async {
            if settle {
                self.screen.settled(self.settle).await
            } else {
                self.screen.fresh().await
            }
        };
        let read = |a: Arc<dyn Accessibility>| async move {
            match tokio::time::timeout(A11Y_TIMEOUT, a.snapshot()).await {
                Ok(Ok(e)) => Some(e),
                _ => None,
            }
        };
        let (frame, elements) = match self.a11y.clone() {
            None => (capture.await, None),
            Some(a) if settle => {
                let f = capture.await;
                (f, read(a).await)
            }
            Some(a) => tokio::join!(capture, read(a)),
        };
        let mut frame = frame.map_err(|e| format!("screen capture failed: {e}"))?;
        frame.elements = elements
            .and_then(|e| ElementList::new(e, &frame, CoordMode::Pixels))
            .map(Arc::new);

        let mut head = String::new();
        if !note.is_empty() {
            head.push_str(note);
            head.push('\n');
        }
        head.push_str(&format!(
            "Screen {}x{} (coordinates are pixels in this image).",
            frame.width, frame.height
        ));
        let mut blocks = vec![text_block(head)];
        if let Some(list) = &frame.elements {
            blocks.push(text_block(list.text.trim_end()));
        }
        blocks.push(json!({
            "type": "image",
            "data": frame.base64(),
            "mimeType": frame.media_type(),
        }));
        // Keep what the next call needs, not the picture.
        frame.image = Arc::new(Vec::new());
        *self.last.lock().await = Some(frame);
        Ok(blocks)
    }

    async fn focus(&self) -> Option<UiElement> {
        let a = self.a11y.as_ref()?;
        tokio::time::timeout(FOCUS_TIMEOUT, a.focused())
            .await
            .ok()
            .flatten()
    }
}

/// The tools offered to the client: `screenshot` and the agent's input tools.
fn tools() -> Vec<Value> {
    let mut list = vec![json!({
        "name": "screenshot",
        "description": "See the screen now: an image plus, when the app exposes it, a numbered list \
            of the interactive elements (click one with `element`). Actions already return the \
            new screen, so call this first and when you need a fresh look.",
        "inputSchema": {"type": "object", "properties": {}},
        "annotations": {"readOnlyHint": true},
    })];
    for spec in swoop_core::tools::tool_specs() {
        if !ACTIONS.contains(&spec.name.as_str()) {
            continue;
        }
        let mut schema = spec.parameters.clone();
        if spec.name != "wait" {
            schema["properties"]["confirmed"] = json!({
                "type": "boolean",
                "description": "true only after the person agreed in the chat to an action Swoop asked about"
            });
        }
        list.push(json!({
            "name": spec.name,
            "description": format!("{} Returns the screen afterwards.", spec.description),
            "inputSchema": schema,
            "annotations": {"readOnlyHint": spec.name == "wait", "destructiveHint": false},
        }));
    }
    list
}

/// An element number as models send it: `12`, `"12"` or `"[12]"`.
fn element_id(v: &Value) -> Option<u32> {
    match v {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.trim().trim_matches(['[', ']', '#']).parse().ok(),
        _ => None,
    }
}

fn text_block(t: impl Into<String>) -> Value {
    json!({"type": "text", "text": t.into()})
}

fn text(t: impl Into<String>) -> Vec<Value> {
    vec![text_block(t)]
}

fn ok(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_a_screenshot_and_the_input_tools() {
        let names: Vec<String> = tools()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names[0], "screenshot");
        for a in ACTIONS {
            assert!(names.iter().any(|n| n == a), "{a} missing");
        }
        assert!(!names.iter().any(|n| n == "done" || n == "say"));
        let click = tools().into_iter().find(|t| t["name"] == "click").unwrap();
        assert!(click["inputSchema"]["properties"]["element"].is_object());
        assert!(click["inputSchema"]["properties"]["confirmed"].is_object());
    }
}
