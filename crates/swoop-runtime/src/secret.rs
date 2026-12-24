//! `fill_secret`: the person's own password manager types a login into a field.
//!
//! Swoop passes the entry's name and where the field is; the command looks the
//! secret up and types it. Nothing it prints on stdout is read, and only its last
//! error line reaches the model, so the command must never put a secret there.
//! Checking that the page belongs to the entry is the command's job: it alone knows
//! which site each login is for.

use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use swoop_core::Control;
use tokio::process::Command;

const TIMEOUT: Duration = Duration::from_secs(60);
const FIELDS: &[&str] = &["username", "password", "new_password", "code"];
const MAX_ERROR: usize = 200;

#[derive(Debug, PartialEq)]
pub struct Request {
    entry: String,
    field: String,
}

impl Request {
    pub fn parse(args: &Value) -> Result<Self, String> {
        let entry = args["entry"].as_str().unwrap_or("").trim().to_string();
        let field = args["field"].as_str().unwrap_or("").to_string();
        if !FIELDS.contains(&field.as_str()) {
            return Err(format!("field must be one of {FIELDS:?}"));
        }
        // A name like "--export" would be read as an option.
        let clean = entry
            .chars()
            .all(|c| c.is_alphanumeric() || " ._@+()-".contains(c));
        if entry.is_empty() || entry.starts_with('-') || !clean {
            return Err("entry must be the plain name of a saved login".into());
        }
        Ok(Self { entry, field })
    }

    pub fn is_password(&self) -> bool {
        matches!(self.field.as_str(), "password" | "new_password")
    }
}

/// Fill in the command. Arguments stay separate: no shell is involved.
fn command_line(template: &[String], r: &Request, (x, y): (i32, i32)) -> Vec<String> {
    template
        .iter()
        .map(|part| {
            // The entry last, so its text is never taken for a placeholder.
            part.replace("{x}", &x.to_string())
                .replace("{y}", &y.to_string())
                .replace("{field}", &r.field)
                .replace("{entry}", &r.entry)
        })
        .collect()
}

pub async fn run(
    template: &[String],
    r: &Request,
    at: (i32, i32),
    control: &Control,
) -> Result<String, String> {
    let line = command_line(template, r, at);
    let (program, args) = line.split_first().ok_or("no secret_command is set")?;
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot run the password manager command: {e}"))?;
    // Its mouse and keys are ours, not the person taking over. Marked bit by bit, so
    // the person has priority again as soon as it ends.
    let ours = async {
        loop {
            control.mark_agent_input(Duration::from_millis(300), None);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let result = tokio::select! {
        _ = ours => unreachable!("loops until the command ends"),
        out = child.wait_with_output() => out.map_err(|e| e.to_string()),
        _ = control.cancelled() => Err("the person stopped Swoop".into()),
        _ = tokio::time::sleep(TIMEOUT) => Err("the password manager took too long".into()),
    };
    let out = result?;
    if out.status.success() {
        return Ok(format!("done: the {} of {:?} was typed", r.field, r.entry));
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let why: String = stderr
        .lines()
        .rfind(|l| !l.trim().is_empty())
        .unwrap_or("no reason given")
        .chars()
        .take(MAX_ERROR)
        .collect();
    Err(format!("Not done: {why}"))
}

pub fn tool() -> Value {
    json!({
        "name": "fill_secret",
        "description": "Sign in without seeing the password: the person's password manager types a \
            saved username, password or one-time code into the field you point at. new_password is the \
            replacement it has ready while a password is being changed: type it in the new and the \
            repeat fields. Prefer this over \
            type_text for any login, and never ask for a password in the chat. Leave the field \
            empty first. It refuses when the page is not the entry's own site; do not work around \
            that. Returns the screen afterwards.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "entry": {"type": "string", "description": "Name of the saved login"},
                "field": {"type": "string", "enum": FIELDS},
                "element": {"type": "integer", "description": "The field's number in the element list"},
                "x": {"type": "number", "description": "Without element: the field, in screenshot pixels"},
                "y": {"type": "number"}
            },
            "required": ["entry", "field"]
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(entry: &str, field: &str) -> Result<Request, String> {
        Request::parse(&json!({"entry": entry, "field": field}))
    }

    fn sh(script: &str) -> Vec<String> {
        ["sh", "-c", script, "{entry}", "{field}", "{x}"]
            .map(String::from)
            .to_vec()
    }

    #[test]
    fn odd_entries_and_fields_are_refused() {
        assert!(request("My Site", "password").is_ok());
        for bad in ["", "  ", "--export", "a;b", "a\nb", "$(x)", "../db"] {
            assert!(request(bad, "password").is_err(), "{bad:?}");
        }
        assert!(request("site", "notes").is_err());
        assert!(request("site", "new_password").unwrap().is_password());
        assert!(!request("site", "code").unwrap().is_password());
    }

    #[test]
    fn placeholders_are_filled_without_a_shell() {
        let t = ["vault", "put", "{entry}", "{field}", "--at", "{x},{y}"].map(String::from);
        let line = command_line(&t, &request("My Site", "code").unwrap(), (3, 4));
        assert_eq!(line, ["vault", "put", "My Site", "code", "--at", "3,4"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_is_never_passed_on() {
        let c = Control::new();
        c.begin_task();
        let r = request("site", "password").unwrap();
        let ok = run(&sh("echo hunter2"), &r, (1, 2), &c).await.unwrap();
        assert!(!ok.contains("hunter2"));
        let script = "echo hunter2; echo wrong site >&2; exit 1";
        let e = run(&sh(script), &r, (1, 2), &c).await.unwrap_err();
        assert_eq!(e, "Not done: wrong site");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_swoop_stops_the_command() {
        let c = Control::new();
        c.begin_task();
        c.cancel();
        let r = request("site", "password").unwrap();
        let e = run(&sh("sleep 30"), &r, (1, 2), &c).await.unwrap_err();
        assert!(e.contains("stopped"), "{e}");
    }
}
