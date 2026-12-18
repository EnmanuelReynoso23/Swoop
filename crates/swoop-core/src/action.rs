//! The portable action schema.
//!
//! Every model, cloud or local, drives the computer through the same small set of
//! tools (see [`crate::tools`]). Tool-call arguments are parsed leniently, because
//! smaller models often send numbers as strings or use slightly different names.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::geometry::Point;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    MacOs,
    Windows,
    Linux,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(target_os = "windows") {
            Platform::Windows
        } else {
            Platform::Linux
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Platform::MacOs => "macOS",
            Platform::Windows => "Windows",
            Platform::Linux => "Linux",
        }
    }

    /// The key used for app shortcuts (copy, paste, save...).
    pub fn primary_modifier(self) -> Key {
        match self {
            Platform::MacOs => Key::Meta,
            _ => Key::Ctrl,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

/// A platform-neutral key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Key {
    Ctrl,
    Alt,
    Shift,
    /// Command on macOS, Windows key on Windows, Super on Linux.
    Meta,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    F(u8),
    Char(char),
}

impl Key {
    pub fn is_modifier(self) -> bool {
        matches!(self, Key::Ctrl | Key::Alt | Key::Shift | Key::Meta)
    }

    /// Parse one key name. Accepts the many spellings models use.
    pub fn parse(name: &str, platform: Platform) -> Option<Key> {
        let raw = name.trim();
        if raw.chars().count() == 1 {
            return raw.chars().next().map(Key::Char);
        }
        let n = raw.to_ascii_lowercase().replace([' ', '_', '-'], "");
        let key = match n.as_str() {
            "ctrl" | "control" | "ctl" | "lctrl" | "rctrl" => Key::Ctrl,
            "alt" | "option" | "opt" | "lalt" | "ralt" | "altgr" => Key::Alt,
            "shift" | "lshift" | "rshift" => Key::Shift,
            "cmd" | "command" | "meta" | "super" | "win" | "windows" | "lwin" | "rwin" | "os" => {
                Key::Meta
            }
            "mod" | "primary" | "cmdorctrl" | "commandorcontrol" | "ctrlorcmd" => {
                platform.primary_modifier()
            }
            "enter" | "return" | "ret" | "kpenter" => Key::Enter,
            "esc" | "escape" => Key::Escape,
            "tab" => Key::Tab,
            "backspace" | "back" | "bksp" => Key::Backspace,
            "delete" | "del" | "forwarddelete" => Key::Delete,
            "space" | "spacebar" => Key::Space,
            "up" | "arrowup" | "uparrow" => Key::Up,
            "down" | "arrowdown" | "downarrow" => Key::Down,
            "left" | "arrowleft" | "leftarrow" => Key::Left,
            "right" | "arrowright" | "rightarrow" => Key::Right,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" | "pgup" | "prior" => Key::PageUp,
            "pagedown" | "pgdn" | "pgdown" | "next" => Key::PageDown,
            "insert" | "ins" => Key::Insert,
            "plus" => Key::Char('+'),
            "minus" => Key::Char('-'),
            "comma" => Key::Char(','),
            "period" | "dot" => Key::Char('.'),
            "slash" => Key::Char('/'),
            "backslash" => Key::Char('\\'),
            "semicolon" => Key::Char(';'),
            "quote" | "apostrophe" => Key::Char('\''),
            "backquote" | "grave" | "backtick" => Key::Char('`'),
            "equal" | "equals" => Key::Char('='),
            _ => {
                if let Some(num) = n.strip_prefix('f') {
                    if let Ok(k) = num.parse::<u8>() {
                        if (1..=24).contains(&k) {
                            return Some(Key::F(k));
                        }
                    }
                }
                return None;
            }
        };
        Some(key)
    }
}

/// Parse a key combination such as `"ctrl+shift+t"`, `"cmd+space"`, `"Return"` or `"ctrl++"`.
pub fn parse_combo(input: &str, platform: Platform) -> Result<Vec<Key>, String> {
    let s = input.trim();
    if s.is_empty() {
        return Err("empty key combination".into());
    }
    let (body, trailing_plus) = if s.len() > 1 && s.ends_with("++") {
        (&s[..s.len() - 2], true)
    } else {
        (s, false)
    };
    let parts: Vec<&str> = if body.contains('+') {
        body.split('+').collect()
    } else if body.chars().count() > 1 && body.contains(' ') {
        body.split_whitespace().collect()
    } else {
        vec![body]
    };
    let mut keys = Vec::new();
    for part in parts {
        if part.trim().is_empty() {
            continue;
        }
        let key = Key::parse(part, platform).ok_or_else(|| format!("unknown key {part:?}"))?;
        keys.push(key);
    }
    if trailing_plus {
        keys.push(Key::Char('+'));
    }
    if keys.is_empty() {
        return Err(format!("no keys in {input:?}"));
    }
    // With modifiers held, letters are matched case-insensitively by every OS.
    if keys.len() > 1 {
        for k in keys.iter_mut() {
            if let Key::Char(c) = k {
                *k = Key::Char(c.to_ascii_lowercase());
            }
        }
    }
    Ok(keys)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    Circle,
    Box,
    Arrow,
    Text,
    Clear,
}

/// Something Swoop draws on top of the screen to show or teach.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    pub shape: Shape,
    pub at: Point,
    /// Box: bottom-right corner. Arrow: the tip. Circle: a point on the rim.
    pub to: Option<Point>,
    pub text: Option<String>,
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Click {
        at: Point,
        button: MouseButton,
        clicks: u8,
        modifiers: Vec<Key>,
        sensitive: bool,
    },
    MoveMouse {
        to: Point,
    },
    Drag {
        from: Point,
        to: Point,
    },
    TypeText {
        text: String,
        sensitive: bool,
        /// Type one key at a time at a person's pace: the focus is not a text
        /// field, so each key is a command (a calculator's buttons) and an app may
        /// drop one that repeats too fast.
        paced: bool,
    },
    PressKeys {
        keys: Vec<Key>,
        label: String,
        sensitive: bool,
    },
    Scroll {
        at: Point,
        dx: i32,
        dy: i32,
    },
    Wait {
        seconds: f64,
    },
    Annotate(Annotation),
    Say {
        text: String,
    },
    Done {
        summary: String,
    },
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn get_num(args: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| args.get(*k).and_then(number))
}

fn get_str<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| args.get(*k).and_then(Value::as_str))
}

fn get_bool(args: &Value, key: &str) -> bool {
    match args.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => matches!(s.to_ascii_lowercase().as_str(), "true" | "yes" | "1"),
        _ => false,
    }
}

/// A point from `x`/`y`, or from a `[x, y]` array under `array_key`.
fn get_point(args: &Value, xk: &[&str], yk: &[&str], array_key: &str) -> Result<Point, String> {
    if let (Some(x), Some(y)) = (get_num(args, xk), get_num(args, yk)) {
        return Ok(Point::new(x, y));
    }
    if let Some(Value::Array(a)) = args.get(array_key) {
        if a.len() >= 2 {
            if let (Some(x), Some(y)) = (number(&a[0]), number(&a[1])) {
                return Ok(Point::new(x, y));
            }
        }
    }
    Err(format!("missing coordinates `{}`/`{}`", xk[0], yk[0]))
}

impl Action {
    /// Build an action from a tool call. Errors are sent back to the model verbatim
    /// so it can correct itself.
    pub fn from_tool_call(name: &str, args: &Value, platform: Platform) -> Result<Action, String> {
        let empty = Value::Object(Default::default());
        let args = if args.is_null() { &empty } else { args };
        match name {
            "click" => {
                let at = get_point(args, &["x"], &["y"], "coordinate")?;
                let button = match get_str(args, &["button"])
                    .unwrap_or("left")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "left" => MouseButton::Left,
                    "right" => MouseButton::Right,
                    "middle" => MouseButton::Middle,
                    other => return Err(format!("unknown button {other:?}")),
                };
                let clicks = get_num(args, &["clicks"]).unwrap_or(1.0).clamp(1.0, 3.0) as u8;
                let modifiers = match args.get("modifiers") {
                    Some(Value::Array(items)) => items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|m| {
                            Key::parse(m, platform).ok_or_else(|| format!("unknown modifier {m:?}"))
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                    Some(Value::String(s)) if !s.is_empty() => parse_combo(s, platform)?,
                    _ => vec![],
                };
                Ok(Action::Click {
                    at,
                    button,
                    clicks,
                    modifiers,
                    sensitive: get_bool(args, "sensitive"),
                })
            }
            "double_click" => {
                let at = get_point(args, &["x"], &["y"], "coordinate")?;
                Ok(Action::Click {
                    at,
                    button: MouseButton::Left,
                    clicks: 2,
                    modifiers: vec![],
                    sensitive: get_bool(args, "sensitive"),
                })
            }
            "move_mouse" => Ok(Action::MoveMouse {
                to: get_point(args, &["x"], &["y"], "coordinate")?,
            }),
            "drag" => Ok(Action::Drag {
                from: get_point(args, &["from_x", "x"], &["from_y", "y"], "from")?,
                to: get_point(args, &["to_x"], &["to_y"], "to")?,
            }),
            "type_text" => {
                let text = get_str(args, &["text"]).ok_or("missing `text`")?;
                Ok(Action::TypeText {
                    text: text.to_string(),
                    sensitive: get_bool(args, "sensitive"),
                    paced: false,
                })
            }
            "press_keys" => {
                let label = match args.get("keys") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(a)) => a
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("+"),
                    _ => get_str(args, &["key", "combo"])
                        .ok_or("missing `keys`")?
                        .to_string(),
                };
                let keys = parse_combo(&label, platform)?;
                Ok(Action::PressKeys {
                    keys,
                    label,
                    sensitive: get_bool(args, "sensitive"),
                })
            }
            "scroll" => {
                let at = get_point(args, &["x"], &["y"], "coordinate")?;
                let amount = get_num(args, &["amount"]).unwrap_or(3.0).clamp(1.0, 50.0) as i32;
                let (dx, dy) = match get_str(args, &["direction"])
                    .unwrap_or("down")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "down" => (0, amount),
                    "up" => (0, -amount),
                    "right" => (amount, 0),
                    "left" => (-amount, 0),
                    other => return Err(format!("unknown scroll direction {other:?}")),
                };
                Ok(Action::Scroll { at, dx, dy })
            }
            "wait" => Ok(Action::Wait {
                seconds: get_num(args, &["seconds"]).unwrap_or(1.0).clamp(0.0, 30.0),
            }),
            "annotate" => {
                let shape = match get_str(args, &["shape"])
                    .unwrap_or("circle")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "circle" => Shape::Circle,
                    "box" | "rect" | "rectangle" => Shape::Box,
                    "arrow" => Shape::Arrow,
                    "text" | "label" => Shape::Text,
                    "clear" => Shape::Clear,
                    other => return Err(format!("unknown shape {other:?}")),
                };
                let at = if shape == Shape::Clear {
                    Point::new(0.0, 0.0)
                } else {
                    get_point(args, &["x"], &["y"], "coordinate")?
                };
                let to = get_point(args, &["x2", "to_x"], &["y2", "to_y"], "to").ok();
                if matches!(shape, Shape::Box | Shape::Arrow) && to.is_none() {
                    return Err("box and arrow need `x2`/`y2`".into());
                }
                Ok(Action::Annotate(Annotation {
                    shape,
                    at,
                    to,
                    text: get_str(args, &["text", "label"]).map(str::to_string),
                    color: get_str(args, &["color"]).map(str::to_string),
                }))
            }
            "say" => Ok(Action::Say {
                text: get_str(args, &["text", "message"])
                    .ok_or("missing `text`")?
                    .to_string(),
            }),
            "done" => Ok(Action::Done {
                summary: get_str(args, &["summary", "text", "message"])
                    .unwrap_or("")
                    .to_string(),
            }),
            other => Err(format!("unknown tool {other:?}")),
        }
    }

    /// Apply a coordinate transform to every point in the action.
    pub fn map_points(self, f: impl Fn(Point) -> Point) -> Action {
        match self {
            Action::Click {
                at,
                button,
                clicks,
                modifiers,
                sensitive,
            } => Action::Click {
                at: f(at),
                button,
                clicks,
                modifiers,
                sensitive,
            },
            Action::MoveMouse { to } => Action::MoveMouse { to: f(to) },
            Action::Drag { from, to } => Action::Drag {
                from: f(from),
                to: f(to),
            },
            Action::Scroll { at, dx, dy } => Action::Scroll { at: f(at), dx, dy },
            Action::Annotate(mut a) => {
                if a.shape != Shape::Clear {
                    a.at = f(a.at);
                    a.to = a.to.map(&f);
                }
                Action::Annotate(a)
            }
            other => other,
        }
    }

    /// Does this action send input to the computer (as opposed to talking or drawing)?
    pub fn is_input(&self) -> bool {
        matches!(
            self,
            Action::Click { .. }
                | Action::MoveMouse { .. }
                | Action::Drag { .. }
                | Action::TypeText { .. }
                | Action::PressKeys { .. }
                | Action::Scroll { .. }
        )
    }

    /// Where the pointer ends up, if the action moves it.
    pub fn pointer_target(&self) -> Option<Point> {
        match self {
            Action::Click { at, .. } | Action::Scroll { at, .. } => Some(*at),
            Action::MoveMouse { to } | Action::Drag { to, .. } => Some(*to),
            _ => None,
        }
    }

    pub fn model_flagged_sensitive(&self) -> bool {
        match self {
            Action::Click { sensitive, .. }
            | Action::TypeText { sensitive, .. }
            | Action::PressKeys { sensitive, .. } => *sensitive,
            _ => false,
        }
    }

    /// A short, human-readable description for the UI and logs.
    pub fn describe(&self) -> String {
        fn pt(p: &Point) -> String {
            format!("({:.0}, {:.0})", p.x, p.y)
        }
        match self {
            Action::Click {
                at,
                button,
                clicks,
                modifiers,
                ..
            } => {
                let kind = match (clicks, button) {
                    (2, MouseButton::Left) => "double-click".to_string(),
                    (3, MouseButton::Left) => "triple-click".to_string(),
                    (_, MouseButton::Left) => "click".to_string(),
                    (_, MouseButton::Right) => "right-click".to_string(),
                    (_, MouseButton::Middle) => "middle-click".to_string(),
                };
                if modifiers.is_empty() {
                    format!("{kind} {}", pt(at))
                } else {
                    format!("{kind} {} with {modifiers:?}", pt(at))
                }
            }
            Action::MoveMouse { to } => format!("move to {}", pt(to)),
            Action::Drag { from, to } => format!("drag {} → {}", pt(from), pt(to)),
            Action::TypeText { text, .. } => {
                let shown: String = text.chars().take(60).collect();
                let more = if text.chars().count() > 60 { "…" } else { "" };
                format!("type {shown:?}{more}")
            }
            Action::PressKeys { label, .. } => format!("press {label}"),
            Action::Scroll { at, dx, dy } => format!("scroll ({dx}, {dy}) at {}", pt(at)),
            Action::Wait { seconds } => format!("wait {seconds:.1}s"),
            Action::Annotate(a) => format!("draw {:?}", a.shape).to_lowercase(),
            Action::Say { text } => format!("say {text:?}"),
            Action::Done { .. } => "done".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const P: Platform = Platform::Linux;

    #[test]
    fn parses_combos() {
        assert_eq!(
            parse_combo("ctrl+shift+T", P).unwrap(),
            vec![Key::Ctrl, Key::Shift, Key::Char('t')]
        );
        assert_eq!(parse_combo("Return", P).unwrap(), vec![Key::Enter]);
        assert_eq!(
            parse_combo("ctrl++", P).unwrap(),
            vec![Key::Ctrl, Key::Char('+')]
        );
        assert_eq!(
            parse_combo("cmd space", P).unwrap(),
            vec![Key::Meta, Key::Space]
        );
        assert_eq!(parse_combo("F5", P).unwrap(), vec![Key::F(5)]);
        assert_eq!(parse_combo("A", P).unwrap(), vec![Key::Char('A')]);
        assert!(parse_combo("ctrl+hyper", P).is_err());
    }

    #[test]
    fn primary_modifier_follows_platform() {
        assert_eq!(parse_combo("mod+c", Platform::MacOs).unwrap()[0], Key::Meta);
        assert_eq!(
            parse_combo("mod+c", Platform::Windows).unwrap()[0],
            Key::Ctrl
        );
    }

    #[test]
    fn parses_click_leniently() {
        let a = Action::from_tool_call("click", &json!({"x": "10", "y": 20.5, "clicks": 2}), P)
            .unwrap();
        assert_eq!(
            a,
            Action::Click {
                at: Point::new(10.0, 20.5),
                button: MouseButton::Left,
                clicks: 2,
                modifiers: vec![],
                sensitive: false
            }
        );
        let a = Action::from_tool_call(
            "click",
            &json!({"coordinate": [5, 6], "modifiers": ["shift"]}),
            P,
        )
        .unwrap();
        assert!(matches!(a, Action::Click { modifiers, .. } if modifiers == vec![Key::Shift]));
        assert!(Action::from_tool_call("click", &json!({"x": 1}), P).is_err());
    }

    #[test]
    fn parses_other_tools() {
        let a = Action::from_tool_call(
            "press_keys",
            &json!({"keys": ["ctrl", "s"], "sensitive": true}),
            P,
        )
        .unwrap();
        assert_eq!(
            a,
            Action::PressKeys {
                keys: vec![Key::Ctrl, Key::Char('s')],
                label: "ctrl+s".into(),
                sensitive: true
            }
        );
        let a = Action::from_tool_call(
            "scroll",
            &json!({"x": 1, "y": 2, "direction": "up", "amount": 5}),
            P,
        )
        .unwrap();
        assert_eq!(
            a,
            Action::Scroll {
                at: Point::new(1.0, 2.0),
                dx: 0,
                dy: -5
            }
        );
        let a = Action::from_tool_call(
            "drag",
            &json!({"from_x": 1, "from_y": 2, "to_x": 3, "to_y": 4}),
            P,
        )
        .unwrap();
        assert_eq!(
            a,
            Action::Drag {
                from: Point::new(1.0, 2.0),
                to: Point::new(3.0, 4.0)
            }
        );
        assert!(
            Action::from_tool_call("annotate", &json!({"shape": "box", "x": 1, "y": 1}), P)
                .is_err()
        );
        assert!(matches!(
            Action::from_tool_call("annotate", &json!({"shape": "clear"}), P).unwrap(),
            Action::Annotate(Annotation {
                shape: Shape::Clear,
                ..
            })
        ));
        assert!(Action::from_tool_call("teleport", &json!({}), P).is_err());
        assert_eq!(
            Action::from_tool_call("done", &Value::Null, P).unwrap(),
            Action::Done {
                summary: String::new()
            }
        );
    }

    #[test]
    fn maps_points() {
        let a = Action::Drag {
            from: Point::new(1.0, 1.0),
            to: Point::new(2.0, 2.0),
        };
        let b = a.map_points(|p| Point::new(p.x * 10.0, p.y * 10.0));
        assert_eq!(
            b,
            Action::Drag {
                from: Point::new(10.0, 10.0),
                to: Point::new(20.0, 20.0)
            }
        );
    }
}
