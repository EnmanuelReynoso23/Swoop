use enigo::Key as EKey;
use swoop_core::Key;

pub fn to_enigo_key(key: Key) -> Result<EKey, String> {
    Ok(match key {
        Key::Ctrl => EKey::Control,
        Key::Alt => EKey::Alt,
        Key::Shift => EKey::Shift,
        Key::Meta => EKey::Meta,
        Key::Enter => EKey::Return,
        Key::Escape => EKey::Escape,
        Key::Tab => EKey::Tab,
        Key::Backspace => EKey::Backspace,
        Key::Delete => EKey::Delete,
        Key::Space => EKey::Space,
        Key::Up => EKey::UpArrow,
        Key::Down => EKey::DownArrow,
        Key::Left => EKey::LeftArrow,
        Key::Right => EKey::RightArrow,
        Key::Home => EKey::Home,
        Key::End => EKey::End,
        Key::PageUp => EKey::PageUp,
        Key::PageDown => EKey::PageDown,
        #[cfg(not(target_os = "macos"))]
        Key::Insert => EKey::Insert,
        #[cfg(target_os = "macos")]
        Key::Insert => return Err("there is no Insert key on macOS".into()),
        Key::F(n) => match n {
            1 => EKey::F1,
            2 => EKey::F2,
            3 => EKey::F3,
            4 => EKey::F4,
            5 => EKey::F5,
            6 => EKey::F6,
            7 => EKey::F7,
            8 => EKey::F8,
            9 => EKey::F9,
            10 => EKey::F10,
            11 => EKey::F11,
            12 => EKey::F12,
            _ => return Err(format!("F{n} is not supported")),
        },
        Key::Char(c) => EKey::Unicode(c),
    })
}
