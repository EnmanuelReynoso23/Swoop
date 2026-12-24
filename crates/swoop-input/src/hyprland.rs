//! Mouse and keyboard on Hyprland, which has no XTest.
//!
//! * The pointer uses the compositor's virtual-pointer protocol.
//! * Keys and text use its virtual-keyboard protocol, with Swoop's own keymap
//!   ([`crate::keymap`]), so what is typed does not depend on the person's layout.
//! * [`EvdevWatch`] reads the physical devices for the takeover monitor. What Swoop
//!   sends never shows up there, so a physical Esc always counts.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use enigo::{Axis, Button, Coordinate, Direction, InputError, InputResult, Key, Keyboard, Mouse};
use rustix::event::{poll, PollFd, PollFlags};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1 as KeyboardManager,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1 as VirtualKeyboard,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1 as PointerManager,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1 as VirtualPointer,
};

use crate::keymap::{Keymap, Stroke, ALT_GR, SHIFT};

/// How far one wheel notch scrolls, as real mice report it.
const NOTCH: f64 = 15.0;

struct State;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: PointerManager);
delegate_noop!(State: VirtualPointer);
delegate_noop!(State: KeyboardManager);
delegate_noop!(State: VirtualKeyboard);

pub struct HyprlandInput {
    queue: EventQueue<State>,
    pointer: VirtualPointer,
    started: Instant,
    keyboard: VirtualKeyboard,
    keymap: Keymap,
    /// Modifiers pressed and not yet released, as an XKB mask.
    held: u32,
}

fn log(e: impl std::fmt::Display) -> InputError {
    tracing::warn!("{e}");
    InputError::Simulate("Hyprland did not take the input (see the log)")
}

impl HyprlandInput {
    pub fn connect() -> Result<Self, String> {
        let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
        let (globals, queue) =
            registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
        let qh = queue.handle();
        let manager: PointerManager = globals
            .bind(&qh, 1..=2, ())
            .map_err(|e| format!("the compositor offers no virtual pointer: {e}"))?;
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|e| e.to_string())?;
        let pointer = manager.create_virtual_pointer(Some(&seat), &qh, ());
        let keyboards: KeyboardManager = globals
            .bind(&qh, 1..=1, ())
            .map_err(|e| format!("the compositor offers no virtual keyboard: {e}"))?;
        let keyboard = keyboards.create_virtual_keyboard(&seat, &qh, ());
        let mut input = Self {
            queue,
            pointer,
            started: Instant::now(),
            keyboard,
            keymap: Keymap::new(),
            held: 0,
        };
        input
            .send_keymap()
            .map_err(|e| format!("the compositor did not take Swoop's keyboard: {e}"))?;
        Ok(input)
    }

    fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    /// Finish the event and wait until the compositor has handled it.
    fn commit(&mut self) -> InputResult<()> {
        self.pointer.frame();
        self.queue.roundtrip(&mut State).map(|_| ()).map_err(log)
    }

    fn sync(&mut self) -> InputResult<()> {
        self.queue.roundtrip(&mut State).map(|_| ()).map_err(log)
    }

    fn send_keymap(&mut self) -> InputResult<()> {
        let mut text = self.keymap.xkb().into_bytes();
        text.push(0);
        let fd = rustix::fs::memfd_create("swoop-keymap", rustix::fs::MemfdFlags::CLOEXEC)
            .map_err(log)?;
        let mut file = File::from(fd);
        file.write_all(&text).map_err(log)?;
        file.rewind().map_err(log)?;
        self.keyboard.keymap(
            wl_keyboard::KeymapFormat::XkbV1.into(),
            file.as_fd(),
            text.len() as u32,
        );
        self.sync()
    }

    fn set_modifiers(&self, mask: u32) {
        self.keyboard.modifiers(mask, 0, 0, 0);
    }

    fn key_event(&self, code: u32, down: bool) {
        let state = if down {
            wl_keyboard::KeyState::Pressed
        } else {
            wl_keyboard::KeyState::Released
        };
        self.keyboard.key(self.time(), code, state.into());
    }

    /// Press and release one key with the held modifiers, and Shift or AltGr if it needs them.
    fn tap(&mut self, s: Stroke) -> InputResult<()> {
        let own = if s.shift { SHIFT } else { 0 } | if s.alt_gr { ALT_GR } else { 0 };
        self.set_modifiers(self.held | own);
        self.key_event(s.code, true);
        self.key_event(s.code, false);
        self.set_modifiers(self.held);
        self.sync()
    }
}

/// The key code and XKB mask of a modifier.
fn modifier(key: Key) -> Option<(u32, u32)> {
    Some(match key {
        Key::Shift => (42, SHIFT),
        Key::Control => (29, 1 << 2),
        Key::Alt => (56, 1 << 3),
        Key::Meta => (125, 1 << 6),
        _ => return None,
    })
}

/// The code of a key that types no character.
fn special(key: Key) -> Option<u32> {
    Some(match key {
        Key::Escape => 1,
        Key::Backspace => 14,
        Key::Tab => 15,
        Key::Return => 28,
        Key::Space => 57,
        Key::F1 => 59,
        Key::F2 => 60,
        Key::F3 => 61,
        Key::F4 => 62,
        Key::F5 => 63,
        Key::F6 => 64,
        Key::F7 => 65,
        Key::F8 => 66,
        Key::F9 => 67,
        Key::F10 => 68,
        Key::F11 => 87,
        Key::F12 => 88,
        Key::Home => 102,
        Key::UpArrow => 103,
        Key::PageUp => 104,
        Key::LeftArrow => 105,
        Key::RightArrow => 106,
        Key::End => 107,
        Key::DownArrow => 108,
        Key::PageDown => 109,
        Key::Insert => 110,
        Key::Delete => 111,
        _ => return None,
    })
}

impl Keyboard for HyprlandInput {
    fn fast_text(&mut self, text: &str) -> InputResult<Option<()>> {
        for c in text.chars().filter(|c| *c != '\r') {
            self.key(Key::Unicode(c), Direction::Click)?;
        }
        Ok(Some(()))
    }

    fn key(&mut self, key: Key, direction: Direction) -> InputResult<()> {
        if let Some((code, mask)) = modifier(key) {
            if direction != Direction::Release {
                self.held |= mask;
                self.key_event(code, true);
                self.set_modifiers(self.held);
            }
            if direction != Direction::Press {
                self.held &= !mask;
                self.key_event(code, false);
                self.set_modifiers(self.held);
            }
            return self.sync();
        }
        if direction != Direction::Click {
            return Err(InputError::InvalidInput("only modifiers can be held down"));
        }
        let stroke = match (special(key), key) {
            (Some(code), _) => Stroke::plain(code),
            (None, Key::Unicode(c)) => {
                let (stroke, changed) = self
                    .keymap
                    .stroke(c)
                    .ok_or(InputError::InvalidInput("a character no key can type"))?;
                if changed {
                    self.send_keymap()?;
                }
                stroke
            }
            _ => return Err(InputError::InvalidInput("a key Swoop cannot press here")),
        };
        self.tap(stroke)
    }

    fn raw(&mut self, _: u16, _: Direction) -> InputResult<()> {
        Err(InputError::InvalidInput("raw key codes are not used here"))
    }
}

impl Mouse for HyprlandInput {
    fn button(&mut self, button: Button, direction: Direction) -> InputResult<()> {
        // Linux button codes (input-event-codes.h).
        let code = match button {
            Button::Left => 0x110,
            Button::Right => 0x111,
            Button::Middle => 0x112,
            _ => return Err(InputError::InvalidInput("unsupported mouse button")),
        };
        if direction != Direction::Release {
            self.pointer
                .button(self.time(), code, wl_pointer::ButtonState::Pressed);
            self.commit()?;
        }
        if direction == Direction::Click {
            std::thread::sleep(Duration::from_millis(12));
        }
        if direction != Direction::Press {
            self.pointer
                .button(self.time(), code, wl_pointer::ButtonState::Released);
            self.commit()?;
        }
        Ok(())
    }

    fn move_mouse(&mut self, x: i32, y: i32, coordinate: Coordinate) -> InputResult<()> {
        if coordinate == Coordinate::Rel {
            self.pointer.motion(self.time(), x.into(), y.into());
            return self.commit();
        }
        let area = swoop_hyprland::monitors()
            .map(|m| swoop_hyprland::layout(&m))
            .map_err(log)?
            .ok_or(InputError::Simulate("no monitors found"))?;
        let along = |v: i32, start: i32, len: u32| (v - start).clamp(0, len as i32 - 1) as u32;
        self.pointer.motion_absolute(
            self.time(),
            along(x, area.x, area.width),
            along(y, area.y, area.height),
            area.width,
            area.height,
        );
        self.commit()
    }

    fn scroll(&mut self, length: i32, axis: Axis) -> InputResult<()> {
        let axis = match axis {
            Axis::Vertical => wl_pointer::Axis::VerticalScroll,
            Axis::Horizontal => wl_pointer::Axis::HorizontalScroll,
        };
        let step = length.signum();
        for _ in 0..length.abs() {
            self.pointer.axis_source(wl_pointer::AxisSource::Wheel);
            self.pointer
                .axis_discrete(self.time(), axis, NOTCH * step as f64, step);
            self.commit()?;
            std::thread::sleep(Duration::from_millis(8));
        }
        Ok(())
    }

    fn main_display(&self) -> InputResult<(i32, i32)> {
        let all = swoop_hyprland::monitors().map_err(log)?;
        all.first()
            .map(|m| (m.rect().width as i32, m.rect().height as i32))
            .ok_or(InputError::Simulate("no monitors found"))
    }

    fn location(&self) -> InputResult<(i32, i32)> {
        swoop_hyprland::cursor().map_err(log)
    }
}

/// The physical keyboards and mice, read from `/dev/input`. Only Esc and the mouse
/// buttons are looked at; every other key is dropped as it is read.
pub struct EvdevWatch {
    devices: Vec<File>,
    scanned: Instant,
    pub esc_down: bool,
    pub button_down: bool,
}

const EV_KEY: u16 = 1;
const KEY_ESC: u16 = 1;
/// `struct input_event` on 64-bit Linux: a 16-byte time, type, code, value.
const EVENT_SIZE: usize = 24;
const RESCAN: Duration = Duration::from_secs(5);

impl EvdevWatch {
    pub fn open() -> Result<Self, String> {
        let devices = open_devices();
        if devices.is_empty() {
            return Err(
                "cannot watch the mouse and keyboard: on Wayland that needs the \"input\" group \
                 (sudo usermod -aG input $USER, then log in again)"
                    .into(),
            );
        }
        Ok(Self {
            devices,
            scanned: Instant::now(),
            esc_down: false,
            button_down: false,
        })
    }

    /// Wait up to `timeout` for the person to do something and note it.
    /// Returns every change of (Esc, button) seen, so a quick tap is not lost.
    pub fn wait(&mut self, timeout: Duration) -> Vec<(bool, bool)> {
        if self.scanned.elapsed() > RESCAN {
            // A keyboard may have been plugged in or woken up.
            self.devices = open_devices();
            self.scanned = Instant::now();
        }
        let mut fds: Vec<PollFd> = self
            .devices
            .iter()
            .map(|d| PollFd::new(d, PollFlags::IN))
            .collect();
        let limit = rustix::event::Timespec {
            tv_sec: timeout.as_secs() as i64,
            tv_nsec: timeout.subsec_nanos().into(),
        };
        if poll(&mut fds, Some(&limit)).is_err() {
            std::thread::sleep(timeout.min(Duration::from_millis(10)));
            return Vec::new();
        }
        let ready: Vec<PollFlags> = fds.iter().map(|f| f.revents()).collect();
        drop(fds);
        let mut changes = Vec::new();
        let mut buf = [0u8; EVENT_SIZE * 64];
        let mut gone = false;
        for (mut dev, flags) in self.devices.iter().zip(ready) {
            gone |= flags.intersects(PollFlags::ERR | PollFlags::HUP);
            if !flags.contains(PollFlags::IN) {
                continue;
            }
            while let Ok(n) = dev.read(&mut buf) {
                for (code, down) in keys(&buf[..n]) {
                    match code {
                        KEY_ESC => self.esc_down = down,
                        0x110..=0x112 => self.button_down = down,
                        _ => continue,
                    }
                    changes.push((self.esc_down, self.button_down));
                }
                if n < buf.len() {
                    break;
                }
            }
        }
        if gone {
            self.devices = open_devices();
            // Without devices `poll` returns at once if all are gone: do not spin.
            std::thread::sleep(Duration::from_millis(50));
        }
        changes
    }
}

/// Key presses and releases in raw events (auto-repeat left out).
fn keys(raw: &[u8]) -> impl Iterator<Item = (u16, bool)> + '_ {
    raw.chunks_exact(EVENT_SIZE).filter_map(|e| {
        let kind = u16::from_ne_bytes([e[16], e[17]]);
        let code = u16::from_ne_bytes([e[18], e[19]]);
        let value = i32::from_ne_bytes([e[20], e[21], e[22], e[23]]);
        (kind == EV_KEY && value != 2).then_some((code, value == 1))
    })
}

fn open_devices() -> Vec<File> {
    let Ok(dir) = std::fs::read_dir("/dev/input") else {
        return Vec::new();
    };
    dir.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("event"))
        .filter_map(|e| {
            OpenOptions::new()
                .read(true)
                .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
                .open(e.path())
                .ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_key_changes_are_read_from_raw_events() {
        let event = |kind: u16, code: u16, value: i32| {
            let mut e = vec![0u8; 16];
            e.extend(kind.to_ne_bytes());
            e.extend(code.to_ne_bytes());
            e.extend(value.to_ne_bytes());
            e
        };
        let raw = [
            event(1, KEY_ESC, 1),
            event(1, KEY_ESC, 2), // auto-repeat
            event(2, 0, 5),       // mouse motion
            event(1, KEY_ESC, 0),
            event(1, 0x110, 1),
        ]
        .concat();
        let seen: Vec<_> = keys(&raw).collect();
        assert_eq!(seen, [(KEY_ESC, true), (KEY_ESC, false), (0x110, true)]);
    }
}
