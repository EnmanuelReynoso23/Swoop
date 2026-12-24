//! `swoop mcp`: Swoop as an MCP server over stdio.
//!
//! Claude Code, Claude Desktop or any other MCP client is the brain and signs in
//! with the person's own account. Swoop supplies eyes and hands: a screenshot
//! with the numbered element list, then click, type, keys, scroll, drag and wait.
//! Each action returns the screen as it is afterwards, so the model sees the
//! result straight away.
//!
//! `batch` runs several actions in one call and returns the screen once, so a
//! model that knows its next steps saves round trips; `zoom` shows part of the
//! screen at full resolution. Both follow Claude's own computer-use toolset.
//!
//! Speaks MCP 2026-07-28 (stateless: `server/discover` and per-request `_meta`)
//! and the earlier versions with `initialize`.
//!
//! The safety policy still applies: blocked actions never run, and actions it
//! wants reviewed come back as a request to ask the person first. Screenshots are
//! only sent to the client; the server keeps no image between calls.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use swoop_capture::{screen_grabber, CaptureScreen};
use swoop_core::{
    Accessibility, Action, Control, CoordMode, ElementList, Executor, Frame, Platform, Point,
    Policy, Rect, Screen, UiElement, Verdict,
};
use swoop_input::{spawn_monitor, EnigoExecutor, InputConfig, MonitorConfig};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::secret;
use crate::{capture_config, policy, Settings};

const PROTOCOL_VERSIONS: &[&str] = &[
    "2026-07-28",
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];
/// The first version without `initialize`: every request names its version.
const STATELESS: &str = "2026-07-28";
/// What `initialize` answers when the client asks for a version we lack.
const LEGACY_DEFAULT: &str = "2025-06-18";
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
/// The tool list never changes while the server runs.
const LIST_TTL_MS: u64 = 3_600_000;
const MAX_BATCH: usize = 20;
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
next step. When you already know several steps (click a field, type, press enter), \
send them in one `batch` call. Use `zoom` to read small text. If Enter does not \
confirm a dialog, click its button. Ask the person before anything hard to undo or that affects other people \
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
    capture: Arc<CaptureScreen>,
    screen: Arc<dyn Screen>,
    executor: Arc<dyn Executor>,
    policy: Arc<dyn Policy>,
    a11y: Option<Arc<dyn Accessibility>>,
    control: Arc<Control>,
    platform: Platform,
    settle: Duration,
    /// The password manager command behind `fill_secret`; empty when not set up.
    secret_command: Vec<String>,
    /// The latest screenshot's geometry and elements, without its image:
    /// what coordinates and element numbers in the next call refer to.
    last: tokio::sync::Mutex<Option<Frame>>,
    _monitor: Option<swoop_input::MonitorHandle>,
}

impl Server {
    async fn start(s: &Settings) -> Result<Server, String> {
        let factory = screen_grabber(s.monitor);
        CaptureScreen::probe(&factory).map_err(|e| format!("cannot capture the screen: {e}"))?;
        let capture = Arc::new(CaptureScreen::new(capture_config(s), factory));
        let screen: Arc<dyn Screen> = capture.clone();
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
            capture,
            screen,
            executor,
            policy: policy(s),
            a11y,
            control,
            platform: Platform::current(),
            settle: s.settle_timeout(),
            secret_command: s.secret_command.clone(),
            last: tokio::sync::Mutex::new(None),
            _monitor: monitor,
        })
    }

    /// Answer one JSON-RPC message; `None` for notifications.
    async fn handle(&self, msg: Value) -> Option<Value> {
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        // Since 2026-07-28 each request carries its protocol version.
        let asked = params["_meta"][VERSION_KEY].as_str();
        if let Some(v) = asked {
            if !PROTOCOL_VERSIONS.contains(&v) {
                return Some(json!({"jsonrpc": "2.0", "id": id, "error": {
                    "code": -32022,
                    "message": format!("unsupported protocol version {v:?}"),
                    "data": {"supported": PROTOCOL_VERSIONS, "requested": v},
                }}));
            }
        }
        let stateless = asked == Some(STATELESS) || method == "server/discover";
        let mut reply = match method {
            "initialize" => {
                let asked = params["protocolVersion"].as_str().unwrap_or("");
                let version = PROTOCOL_VERSIONS
                    .iter()
                    .find(|v| **v == asked)
                    .unwrap_or(&LEGACY_DEFAULT);
                ok(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": capabilities(),
                        "serverInfo": server_info(),
                        "instructions": INSTRUCTIONS,
                    }),
                )
            }
            "server/discover" => ok(
                id,
                json!({
                    "supportedVersions": PROTOCOL_VERSIONS,
                    "capabilities": capabilities(),
                    "instructions": INSTRUCTIONS,
                    "ttlMs": LIST_TTL_MS,
                    "cacheScope": "public",
                }),
            ),
            "ping" => ok(id, json!({})),
            "tools/list" => ok(
                id,
                json!({ "tools": tools(!self.secret_command.is_empty()) }),
            ),
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or("").to_string();
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                ok(id, self.call(&name, args).await)
            }
            "resources/list" => ok(id, json!({"resources": []})),
            "prompts/list" => ok(id, json!({"prompts": []})),
            _ => error(id, -32601, &format!("unknown method {method:?}")),
        };
        if let Some(result) = reply.get_mut("result").filter(|_| stateless) {
            result["resultType"] = json!("complete");
            result["_meta"] = json!({"io.modelcontextprotocol/serverInfo": server_info()});
            if matches!(method, "tools/list" | "resources/list" | "prompts/list") {
                result["ttlMs"] = json!(LIST_TTL_MS);
                result["cacheScope"] = json!("public");
            }
        }
        Some(reply)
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

    async fn call_inner(&self, name: &str, args: Value) -> Result<Vec<Value>, Vec<Value>> {
        if name == "screenshot" {
            return self.look(false, "").await.map_err(text);
        }
        let known = match name {
            "zoom" | "batch" => true,
            "fill_secret" => !self.secret_command.is_empty(),
            _ => ACTIONS.contains(&name),
        };
        if !known {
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
        match name {
            "zoom" => self.zoom(&frame, &args).map_err(text),
            "batch" => self.batch(&frame, &args).await,
            "fill_secret" => {
                let done = self.fill_secret(&args, &frame).await;
                let failed = done.is_err();
                let note = done.unwrap_or_else(|e| e);
                let content = self.look(true, &note).await.map_err(text)?;
                if failed {
                    Err(content)
                } else {
                    Ok(content)
                }
            }
            _ => {
                let action = self.prepare(name, args, &frame).await.map_err(text)?;
                let done = self.run(&action).await;
                let note = match &done {
                    Ok(n) | Err(n) => n.clone(),
                };
                let content = self.look(true, &note).await.map_err(text)?;
                if done.is_err() {
                    Err(content)
                } else {
                    Ok(content)
                }
            }
        }
    }

    /// Turn a tool call into an action in screen coordinates and check it with
    /// the safety policy. `Err` says why it will not run.
    async fn prepare(&self, name: &str, mut args: Value, frame: &Frame) -> Result<Action, String> {
        if !ACTIONS.contains(&name) {
            return Err(format!("unknown tool {name:?}"));
        }
        if matches!(name, "click" | "move_mouse" | "scroll") {
            if let Some(id) = args.get("element").and_then(element_id) {
                let Some(e) = frame.elements.as_ref().and_then(|l| l.get(id)) else {
                    return Err(format!(
                        "element {id} is not on the latest screen; take a screenshot"
                    ));
                };
                let p = frame.from_screen(e.center(), CoordMode::Pixels);
                args["x"] = json!(p.x);
                args["y"] = json!(p.y);
            }
        }
        let confirmed = args["confirmed"].as_bool().unwrap_or(false);
        let mut action = Action::from_tool_call(name, &args, self.platform)
            .map_err(|e| format!("invalid call: {e}"))?
            .map_points(|p| frame.to_screen(p, CoordMode::Pixels));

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
            Verdict::Allow => Ok(action),
            Verdict::Block(reason) => Err(format!(
                "Blocked by Swoop's safety policy: {reason}. Do not work around this; tell the person."
            )),
            Verdict::Confirm(reason) if !confirmed => Err(format!(
                "Not done: {} needs the person's OK ({reason}). Ask them in the chat; \
                 if they agree, repeat the call with \"confirmed\": true.",
                action.describe()
            )),
            Verdict::Confirm(_) => Ok(action),
        }
    }

    /// Have the password manager type a saved login into a field. The secret goes
    /// from it to the field: Swoop and the model never see it.
    async fn fill_secret(&self, args: &Value, frame: &Frame) -> Result<String, String> {
        let request = secret::Request::parse(args)?;
        let list = frame.elements.as_deref();
        let at = match args.get("element").and_then(element_id) {
            Some(id) => list
                .and_then(|l| l.get(id))
                .ok_or_else(|| {
                    format!("element {id} is not on the latest screen; take a screenshot")
                })?
                .center(),
            None => match (args["x"].as_f64(), args["y"].as_f64()) {
                (Some(x), Some(y)) => frame.to_screen(Point::new(x, y), CoordMode::Pixels),
                _ => return Err("fill_secret needs the field: element, or x and y".into()),
            },
        };
        let (x, y) = at.rounded();
        // Typed anywhere else, a password would be readable on the screen.
        if request.is_password()
            && list.is_some_and(|l| {
                !l.elements
                    .iter()
                    .any(|e| e.password && e.rect.contains(x, y))
            })
        {
            return Err("Not done: that is not a password field.".into());
        }
        self.screen.mark_before();
        secret::run(&self.secret_command, &request, (x, y), &self.control).await
    }

    /// Do one prepared action. The text says what happened.
    async fn run(&self, action: &Action) -> Result<String, String> {
        if let Action::Wait { seconds } = action {
            tokio::time::sleep(Duration::from_secs_f64(*seconds)).await;
            return Ok(format!("waited {seconds:.1}s"));
        }
        // The screen before the action, so the next look waits for its effect.
        self.screen.mark_before();
        match self.executor.execute(action).await {
            Ok(_) => Ok(format!("done: {}", action.describe())),
            Err(e) => Err(format!("failed: {e}")),
        }
    }

    /// Several actions in order, the screen once at the end. Stops at the first
    /// one that fails, is blocked or needs the person's OK.
    async fn batch(&self, frame: &Frame, args: &Value) -> Result<Vec<Value>, Vec<Value>> {
        let steps = args["actions"].as_array().cloned().unwrap_or_default();
        if steps.is_empty() || steps.len() > MAX_BATCH {
            return Err(text(format!(
                "batch needs 1 to {MAX_BATCH} actions in \"actions\""
            )));
        }
        let mut notes = Vec::new();
        let mut failed = false;
        for (i, step) in steps.iter().enumerate() {
            if failed {
                notes.push(format!("{}. not run: an earlier action failed", i + 1));
                continue;
            }
            let (name, step_args) = batch_step(step);
            if i > 0 {
                // Let the previous action land before the next one aims.
                if let Err(e) = self.screen.settled(self.settle).await {
                    tracing::debug!("settle between batch actions: {e}");
                }
                if self.control.is_cancelled() {
                    notes.push(format!("{}. not run: the person stopped Swoop", i + 1));
                    failed = true;
                    continue;
                }
            }
            let result = match self.prepare(&name, step_args, frame).await {
                Ok(action) => self.run(&action).await,
                Err(e) => Err(e),
            };
            match result {
                Ok(n) => notes.push(format!("{}. {n}", i + 1)),
                Err(e) => {
                    notes.push(format!("{}. {e}", i + 1));
                    failed = true;
                }
            }
        }
        let content = self.look(true, &notes.join("\n")).await.map_err(text)?;
        if failed {
            Err(content)
        } else {
            Ok(content)
        }
    }

    /// Part of the screen at full resolution. Coordinates stay those of the
    /// latest screenshot.
    fn zoom(&self, frame: &Frame, args: &Value) -> Result<Vec<Value>, String> {
        let r: Vec<f64> = args["region"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        let [x0, y0, x1, y1] = r[..] else {
            return Err("zoom needs \"region\": [x0, y0, x1, y1] in screenshot pixels".into());
        };
        let a = frame.to_screen(Point::new(x0.min(x1), y0.min(y1)), CoordMode::Pixels);
        let b = frame.to_screen(Point::new(x0.max(x1), y0.max(y1)), CoordMode::Pixels);
        let area = Rect {
            x: a.x.floor() as i32,
            y: a.y.floor() as i32,
            width: ((b.x - a.x).ceil() as u32).max(8),
            height: ((b.y - a.y).ceil() as u32).max(8),
        };
        let zoomed = self.capture.zoom(area, (frame.width, frame.height))?;
        Ok(vec![
            text_block(format!(
                "Zoomed into ({x0:.0},{y0:.0})-({x1:.0},{y1:.0}) of the screenshot, shown at {}x{}. \
                 Coordinates for actions are still pixels in the full screenshot.",
                zoomed.width, zoomed.height
            )),
            json!({"type": "image", "data": zoomed.base64(), "mimeType": zoomed.media_type()}),
        ])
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
fn tools(secrets: bool) -> Vec<Value> {
    let mut list = vec![json!({
        "name": "screenshot",
        "description": "See the screen now: an image plus, when the app exposes it, a numbered list \
            of the interactive elements (click one with `element`). Actions already return the \
            new screen, so call this first and when you need a fresh look.",
        "inputSchema": {"type": "object", "properties": {}},
        "annotations": {"readOnlyHint": true},
    })];
    list.push(json!({
        "name": "zoom",
        "description": "See part of the screen at full resolution, to read small text or check a \
            detail. region is [x0, y0, x1, y1]: top-left and bottom-right corners in the latest \
            screenshot. Coordinates for actions stay those of the full screenshot.",
        "inputSchema": {
            "type": "object",
            "properties": {"region": {
                "type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4,
                "description": "[x0, y0, x1, y1] in screenshot pixels"
            }},
            "required": ["region"]
        },
        "annotations": {"readOnlyHint": true},
    }));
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
    list.push(json!({
        "name": "batch",
        "description": "Run several actions in order in one call and get the screen once, at the end: \
            e.g. click a field, type, press enter. Each item is {\"tool\": one of the action tools, \
            plus that tool's arguments}. Coordinates and element numbers all refer to the latest \
            screenshot. Stops at the first action that fails or needs the person's OK. Only batch \
            steps whose targets you can already see.",
        "inputSchema": {
            "type": "object",
            "properties": {"actions": {
                "type": "array", "minItems": 1, "maxItems": MAX_BATCH,
                "items": {
                    "type": "object",
                    "properties": {"tool": {"type": "string", "enum": ACTIONS}},
                    "required": ["tool"]
                }
            }},
            "required": ["actions"]
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false},
    }));
    if secrets {
        list.push(secret::tool());
    }
    list
}

/// One `batch` item: `{"tool": "click", "x": 1, ...}`, or the same with the
/// arguments under `arguments`/`args`, or `name` instead of `tool`.
fn batch_step(step: &Value) -> (String, Value) {
    let name = step["tool"]
        .as_str()
        .or(step["name"].as_str())
        .unwrap_or("")
        .to_string();
    let args = step
        .get("arguments")
        .or(step.get("args"))
        .filter(|a| a.is_object())
        .cloned()
        .unwrap_or_else(|| step.clone());
    (name, args)
}

fn capabilities() -> Value {
    json!({"tools": {"listChanged": false}})
}

fn server_info() -> Value {
    json!({"name": "swoop", "version": env!("CARGO_PKG_VERSION")})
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
        let names: Vec<String> = tools(false)
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names[0], "screenshot");
        for a in ACTIONS {
            assert!(names.iter().any(|n| n == a), "{a} missing");
        }
        assert!(!names.iter().any(|n| n == "done" || n == "say"));
        let click = tools(false)
            .into_iter()
            .find(|t| t["name"] == "click")
            .unwrap();
        assert!(click["inputSchema"]["properties"]["element"].is_object());
        assert!(click["inputSchema"]["properties"]["confirmed"].is_object());
        assert!(names.iter().any(|n| n == "zoom"));
        assert!(names.iter().any(|n| n == "batch"));
    }

    #[test]
    fn batch_items_take_arguments_inline_or_nested() {
        let (n, a) = batch_step(&json!({"tool": "click", "x": 3, "y": 4}));
        assert_eq!((n.as_str(), a["x"].as_i64()), ("click", Some(3)));
        let (n, a) = batch_step(&json!({"name": "type_text", "arguments": {"text": "hi"}}));
        assert_eq!((n.as_str(), a["text"].as_str()), ("type_text", Some("hi")));
    }
}
