//! The tools Swoop exposes to the model.
//!
//! The schemas are flat and simple on purpose, so that small local models can
//! call them reliably. The coordinate system is explained in the system prompt.

use serde::Serialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments.
    pub parameters: Value,
}

fn tool(name: &str, description: &str, parameters: Value) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        parameters,
    }
}

const SENSITIVE: &str = "true if this action is hard to undo or affects other people \
    (sending a message or email, posting, paying, buying, deleting permanently, submitting a form)";

/// All the tools, in the order they are offered, without a grounding model.
pub fn tool_specs() -> Vec<ToolSpec> {
    tool_specs_for(false)
}

/// All the tools. With `grounder`, pointing tools also take a `target`
/// description that a grounding model turns into coordinates.
pub fn tool_specs_for(grounder: bool) -> Vec<ToolSpec> {
    let xy = |extra: Value| {
        let mut props = json!({
            "x": {"type": "number", "description": "X coordinate in the latest screenshot"},
            "y": {"type": "number", "description": "Y coordinate in the latest screenshot"},
            "element": {"type": "integer", "description": "instead of x and y: the number of an element from the latest element list (exact)"}
        });
        if grounder {
            props["target"] = json!({"type": "string", "description": "instead of x and y: what to point at, e.g. \"the blue Save button in the dialog\""});
        }
        if let (Some(p), Some(e)) = (props.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        props
    };
    vec![
        tool(
            "click",
            "Click at a point. Use clicks=2 to double-click, button=right for context menus.",
            json!({
                "type": "object",
                "properties": xy(json!({
                    "button": {"type": "string", "enum": ["left", "right", "middle"]},
                    "clicks": {"type": "integer", "minimum": 1, "maximum": 3},
                    "modifiers": {"type": "array", "items": {"type": "string"}, "description": "keys held while clicking, e.g. [\"shift\"]"},
                    "sensitive": {"type": "boolean", "description": SENSITIVE}
                })),
                "required": []
            }),
        ),
        tool(
            "type_text",
            "Type text at the current keyboard focus. Click the field first if it is not focused.",
            json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                    "sensitive": {"type": "boolean", "description": SENSITIVE}
                },
                "required": ["text"]
            }),
        ),
        tool(
            "press_keys",
            "Press a key or shortcut, e.g. \"enter\", \"ctrl+c\", \"cmd+shift+t\", \"mod+s\" (mod = cmd on macOS, ctrl elsewhere).",
            json!({
                "type": "object",
                "properties": {
                    "keys": {"type": "string"},
                    "sensitive": {"type": "boolean", "description": SENSITIVE}
                },
                "required": ["keys"]
            }),
        ),
        tool(
            "scroll",
            "Scroll at a point.",
            json!({
                "type": "object",
                "properties": xy(json!({
                    "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                    "amount": {"type": "integer", "minimum": 1, "maximum": 50, "description": "wheel notches, default 3"}
                })),
                "required": ["direction"]
            }),
        ),
        tool(
            "drag",
            "Press the left button at one point, move to another and release.",
            json!({
                "type": "object",
                "properties": {
                    "from_x": {"type": "number"}, "from_y": {"type": "number"},
                    "to_x": {"type": "number"}, "to_y": {"type": "number"}
                },
                "required": ["from_x", "from_y", "to_x", "to_y"]
            }),
        ),
        tool(
            "move_mouse",
            "Move the pointer without clicking (e.g. to reveal a tooltip or menu).",
            json!({"type": "object", "properties": xy(json!({})), "required": []}),
        ),
        tool(
            "wait",
            "Wait for something slow (a page or app loading). The screen is re-checked afterwards.",
            json!({
                "type": "object",
                "properties": {"seconds": {"type": "number", "minimum": 0, "maximum": 30}},
                "required": ["seconds"]
            }),
        ),
        tool(
            "annotate",
            "Draw on top of the screen to show or teach the user something. Does not click. \
             circle: x,y is the center. box: x,y to x2,y2. arrow: from x,y to x2,y2. \
             text: a label at x,y. clear: remove all drawings.",
            json!({
                "type": "object",
                "properties": {
                    "shape": {"type": "string", "enum": ["circle", "box", "arrow", "text", "clear"]},
                    "x": {"type": "number"}, "y": {"type": "number"},
                    "x2": {"type": "number"}, "y2": {"type": "number"},
                    "text": {"type": "string"},
                    "color": {"type": "string", "description": "CSS color, e.g. \"#ff3b30\""}
                },
                "required": ["shape"]
            }),
        ),
        tool(
            "say",
            "Show a short message to the user on screen. Use it to explain, ask a question, or report progress.",
            json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"]
            }),
        ),
        tool(
            "done",
            "Call when the task is complete, or when you cannot continue. Summarize the result in one sentence.",
            json!({
                "type": "object",
                "properties": {"summary": {"type": "string"}},
                "required": ["summary"]
            }),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Action, Platform};

    #[test]
    fn pointing_tools_take_an_element_and_a_target_only_with_a_grounder() {
        let names = ["click", "move_mouse", "scroll"];
        for (grounder, specs) in [(false, tool_specs()), (true, tool_specs_for(true))] {
            for s in specs.iter().filter(|s| names.contains(&s.name.as_str())) {
                assert!(s.parameters["properties"].get("element").is_some());
                assert_eq!(s.parameters["properties"].get("target").is_some(), grounder);
            }
        }
    }

    #[test]
    fn every_tool_parses_from_its_required_args() {
        for spec in tool_specs() {
            let mut args = serde_json::Map::new();
            for req in spec.parameters["required"].as_array().unwrap() {
                let name = req.as_str().unwrap();
                let ty = spec.parameters["properties"][name]["type"]
                    .as_str()
                    .unwrap();
                let v = match (spec.name.as_str(), name, ty) {
                    (_, "shape", _) => json!("circle"),
                    (_, "direction", _) => json!("down"),
                    ("press_keys", _, _) => json!("ctrl+c"),
                    (_, _, "string") => json!("hello"),
                    _ => json!(10),
                };
                args.insert(name.to_string(), v);
            }
            if spec.parameters["properties"].get("element").is_some() || spec.name == "annotate" {
                args.insert("x".into(), json!(1));
                args.insert("y".into(), json!(1));
            }
            let parsed = Action::from_tool_call(&spec.name, &Value::Object(args), Platform::Linux);
            assert!(parsed.is_ok(), "{}: {:?}", spec.name, parsed);
        }
    }
}
