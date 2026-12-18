//! Named on-screen elements from the accessibility tree (AT-SPI on Linux).
//!
//! With every screenshot the model also gets a short list of the interactive
//! elements in the active window: role, name and exact position. It can then click
//! `element: 12` instead of guessing pixels, and Swoop knows when the keyboard focus
//! is in a password field.

use async_trait::async_trait;
use serde::Serialize;

use crate::geometry::{CoordMode, Frame, Point, Rect};

/// One element, in OS input coordinates.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UiElement {
    /// Position in the list; what the model passes as `element`.
    pub id: u32,
    /// The accessibility role as AT-SPI names it, e.g. "button", "text", "link".
    pub role: String,
    /// The accessible name (a button's label). Never a password field's content.
    pub name: String,
    pub rect: Rect,
    pub focused: bool,
    pub password: bool,
    /// Takes typed text (an entry or document). Keys typed elsewhere act as
    /// commands, so Swoop types them at a person's pace.
    pub editable: bool,
}

impl UiElement {
    pub fn center(&self) -> Point {
        Point::new(
            self.rect.x as f64 + self.rect.width as f64 / 2.0,
            self.rect.y as f64 + self.rect.height as f64 / 2.0,
        )
    }
}

/// Reads what is on screen as elements.
#[async_trait]
pub trait Accessibility: Send + Sync {
    /// The interactive, visible elements of the active window, numbered from 1.
    async fn snapshot(&self) -> Result<Vec<UiElement>, String>;
    /// The element with the keyboard focus, if the active app says.
    async fn focused(&self) -> Option<UiElement>;
}

/// The most elements sent with one screenshot.
pub const MAX_ELEMENTS: usize = 150;
const MAX_NAME: usize = 60;

/// A frame's elements and the text the model reads, in the model's coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementList {
    pub elements: Vec<UiElement>,
    pub text: String,
}

impl ElementList {
    /// Keep the elements inside the captured monitor (at most [`MAX_ELEMENTS`]),
    /// number them from 1 and write one line per element.
    pub fn new(elements: Vec<UiElement>, frame: &Frame, mode: CoordMode) -> Option<ElementList> {
        let m = frame.monitor;
        let mut kept: Vec<UiElement> = elements
            .into_iter()
            .filter(|e| e.rect.width > 0 && e.rect.height > 0)
            .filter(|e| {
                let c = e.center();
                m.contains(c.x as i32, c.y as i32)
            })
            .take(MAX_ELEMENTS)
            .collect();
        if kept.is_empty() {
            return None;
        }
        let (sx, sy) = match mode {
            CoordMode::Pixels => (
                frame.width as f64 / m.width.max(1) as f64,
                frame.height as f64 / m.height.max(1) as f64,
            ),
            CoordMode::Normalized1000 => (
                1000.0 / m.width.max(1) as f64,
                1000.0 / m.height.max(1) as f64,
            ),
        };
        let mut text = String::from(
            "Elements on screen (click one with `element`: its number; it is exact):\n",
        );
        for (i, e) in kept.iter_mut().enumerate() {
            e.id = i as u32 + 1;
            let c = frame.from_screen(e.center(), mode);
            let name = short(&e.name);
            let mut flags = String::new();
            if e.focused {
                flags.push_str(" focused");
            }
            if e.password {
                flags.push_str(" password");
            }
            text.push_str(&format!(
                "[{}] {} {:?} at ({:.0},{:.0}) {:.0}x{:.0}{}\n",
                e.id,
                e.role,
                name,
                c.x,
                c.y,
                e.rect.width as f64 * sx,
                e.rect.height as f64 * sy,
                flags
            ));
        }
        Some(ElementList {
            elements: kept,
            text,
        })
    }

    pub fn get(&self, id: u32) -> Option<&UiElement> {
        self.elements.iter().find(|e| e.id == id)
    }
}

fn short(name: &str) -> String {
    let one_line: String = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= MAX_NAME {
        one_line
    } else {
        let mut s: String = one_line.chars().take(MAX_NAME - 1).collect();
        s.push('…');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::FrameTiming;
    use std::sync::Arc;
    use std::time::Instant;

    pub(crate) fn frame() -> Frame {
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
            image: Arc::new(vec![]),
            timing: FrameTiming::default(),
            elements: None,
        }
    }

    fn el(name: &str, x: i32, y: i32) -> UiElement {
        UiElement {
            id: 0,
            role: "push button".into(),
            name: name.into(),
            rect: Rect {
                x,
                y,
                width: 90,
                height: 30,
            },
            focused: false,
            password: false,
            editable: false,
        }
    }

    #[test]
    fn lists_elements_in_the_models_coordinates() {
        let mut pw = el("Password", 300, 300);
        pw.role = "password text".into();
        pw.password = true;
        pw.focused = true;
        let list = ElementList::new(
            vec![el("Save", 900, 525), pw, el("Off screen", 5000, 10)],
            &frame(),
            CoordMode::Pixels,
        )
        .unwrap();
        assert_eq!(list.elements.len(), 2);
        assert!(list
            .text
            .contains("[1] push button \"Save\" at (630,360) 60x20\n"));
        assert!(list
            .text
            .contains("[2] password text \"Password\" at (230,210) 60x20 focused password\n"));
        assert_eq!(list.get(2).unwrap().name, "Password");
        let grid = ElementList::new(
            vec![el("Save", 900, 525)],
            &frame(),
            CoordMode::Normalized1000,
        )
        .unwrap();
        assert!(grid.text.contains("at (492,500) 47x28"), "{}", grid.text);
    }

    #[test]
    fn caps_the_list_and_shortens_names() {
        let many: Vec<_> = (0..400).map(|i| el(&"x".repeat(100), i, 10)).collect();
        let list = ElementList::new(many, &frame(), CoordMode::Pixels).unwrap();
        assert_eq!(list.elements.len(), MAX_ELEMENTS);
        assert!(list.text.contains(&format!("\"{}…\"", "x".repeat(59))));
        assert!(ElementList::new(vec![], &frame(), CoordMode::Pixels).is_none());
    }
}
