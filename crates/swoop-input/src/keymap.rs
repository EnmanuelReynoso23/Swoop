//! The keymap of Swoop's virtual keyboard: a US keyboard with every key at its usual
//! code (apps that look at key codes see the right key). With AltGr the same keys
//! type accented letters and, on demand, any other character. (Keys with made-up
//! codes would be simpler, but Chromium drops what they type.)
//!
//! The compositor tells every app when a keymap changes, so the common characters
//! are there from the start and a change is rare.

/// The XKB mask of Shift.
pub const SHIFT: u32 = 1;
/// The XKB mask of AltGr.
pub const ALT_GR: u32 = 1 << 7;

/// XKB key codes are the kernel's plus 8.
const XKB_OFFSET: u32 = 8;

/// Kernel code of the first key of each row, then plain and shifted characters.
const ROWS: &[(u32, &str, &str)] = &[
    (2, "1234567890-=", "!@#$%^&*()_+"),
    (16, "qwertyuiop[]", "QWERTYUIOP{}"),
    (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
    (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
];

/// Keys that type no visible character, by kernel code.
const SPECIAL: &[(u32, &str)] = &[
    (1, "Escape"),
    (14, "BackSpace"),
    (15, "Tab"),
    (28, "Return"),
    (29, "Control_L"),
    (42, "Shift_L"),
    (56, "Alt_L"),
    (57, "space"),
    (59, "F1"),
    (60, "F2"),
    (61, "F3"),
    (62, "F4"),
    (63, "F5"),
    (64, "F6"),
    (65, "F7"),
    (66, "F8"),
    (67, "F9"),
    (68, "F10"),
    (87, "F11"),
    (88, "F12"),
    (100, "ISO_Level3_Shift"),
    (102, "Home"),
    (103, "Up"),
    (104, "Prior"),
    (105, "Left"),
    (106, "Right"),
    (107, "End"),
    (108, "Down"),
    (109, "Next"),
    (110, "Insert"),
    (111, "Delete"),
    (125, "Super_L"),
];

/// Characters under AltGr from the start.
const COMMON: &str = "áÁéÉíÍóÓúÚüÜñÑ¿¡çÇãÃõÕâÂêÊôÔàÀèÈìÌòÒùÙäÄöÖß°ºª€£«»“”‘’–—…·";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    /// The kernel's key code.
    pub code: u32,
    pub shift: bool,
    pub alt_gr: bool,
}

impl Stroke {
    pub fn plain(code: u32) -> Self {
        Self {
            code,
            shift: false,
            alt_gr: false,
        }
    }
}

/// The keys that type characters: code, plain and shifted.
fn letters() -> impl Iterator<Item = (u32, char, char)> {
    ROWS.iter().flat_map(|(first, low, high)| {
        low.chars()
            .zip(high.chars())
            .enumerate()
            .map(move |(i, (l, h))| (first + i as u32, l, h))
    })
}

/// AltGr alone and with Shift: two places on every key.
fn places() -> usize {
    letters().count() * 2
}

pub struct Keymap {
    /// What AltGr types now, alone and with Shift, key by key.
    extra: Vec<char>,
    /// The next place to reuse once all are taken.
    next: usize,
}

impl Keymap {
    pub fn new() -> Self {
        Self {
            extra: COMMON.chars().collect(),
            next: 0,
        }
    }

    /// How to type `c`, and whether the keymap had to change for it.
    pub fn stroke(&mut self, c: char) -> Option<(Stroke, bool)> {
        let code = match c {
            '\n' => 28,
            '\t' => 15,
            ' ' => 57,
            c if c.is_control() => return None,
            _ => 0,
        };
        if code != 0 {
            return Some((Stroke::plain(code), false));
        }
        if let Some((code, low, _)) = letters().find(|(_, l, h)| *l == c || *h == c) {
            let shift = low != c;
            let stroke = Stroke {
                shift,
                ..Stroke::plain(code)
            };
            return Some((stroke, false));
        }
        let (place, changed) = match self.extra.iter().position(|s| *s == c) {
            Some(i) => (i, false),
            None => (self.assign(c), true),
        };
        let (code, ..) = letters().nth(place / 2)?;
        let stroke = Stroke {
            code,
            shift: place % 2 == 1,
            alt_gr: true,
        };
        Some((stroke, changed))
    }

    fn assign(&mut self, c: char) -> usize {
        if self.extra.len() < places() {
            self.extra.push(c);
            return self.extra.len() - 1;
        }
        // Reuse the places after the common characters, oldest first.
        let fixed = COMMON.chars().count();
        let place = fixed + self.next;
        self.next = (self.next + 1) % (self.extra.len() - fixed);
        self.extra[place] = c;
        place
    }

    /// The keymap in XKB's text format.
    pub fn xkb(&self) -> String {
        let mut keys: Vec<(u32, String)> = SPECIAL
            .iter()
            .map(|(code, name)| (*code, name.to_string()))
            .collect();
        for (i, (code, low, high)) in letters().enumerate() {
            let extra = |n: usize| self.extra.get(i * 2 + n).map(|c| keysym(*c));
            let none = || "NoSymbol".to_string();
            keys.push((
                code,
                format!(
                    "{}, {}, {}, {}",
                    keysym(low),
                    keysym(high),
                    extra(0).unwrap_or_else(none),
                    extra(1).unwrap_or_else(none)
                ),
            ));
        }
        let mut codes = String::new();
        let mut symbols = String::new();
        for (code, names) in &keys {
            codes.push_str(&format!("<K{code}> = {};\n", code + XKB_OFFSET));
            let kind = if names.contains(',') {
                "type = \"FOUR_LEVEL\", "
            } else {
                ""
            };
            symbols.push_str(&format!("key <K{code}> {{ {kind}[ {names} ] }};\n"));
        }
        format!(
            "xkb_keymap {{\n\
             xkb_keycodes \"swoop\" {{\nminimum = 8;\nmaximum = 255;\n{codes}}};\n\
             xkb_types \"swoop\" {{ include \"complete\" }};\n\
             xkb_compatibility \"swoop\" {{ include \"complete\" }};\n\
             xkb_symbols \"swoop\" {{\nname[Group1] = \"Swoop\";\n{symbols}\
             modifier_map Shift {{ <K42> }};\n\
             modifier_map Control {{ <K29> }};\n\
             modifier_map Mod1 {{ <K56> }};\n\
             modifier_map Mod4 {{ <K125> }};\n\
             modifier_map Mod5 {{ <K100> }};\n\
             }};\n}};\n"
        )
    }
}

fn keysym(c: char) -> String {
    if c.is_ascii_alphanumeric() {
        c.to_string()
    } else {
        format!("U{:04X}", c as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(k: &mut Keymap, c: char) -> (u32, bool, bool) {
        let (s, changed) = k.stroke(c).unwrap();
        (s.code, s.shift, changed)
    }

    #[test]
    fn ascii_sits_at_the_usual_keys() {
        let mut k = Keymap::new();
        assert_eq!(typed(&mut k, 'c'), (46, false, false));
        assert_eq!(typed(&mut k, 'C'), (46, true, false));
        assert_eq!(typed(&mut k, '@'), (3, true, false));
        assert_eq!(typed(&mut k, '/'), (53, false, false));
        assert_eq!(typed(&mut k, '`'), (41, false, false));
        assert_eq!(typed(&mut k, '\n'), (28, false, false));
        for c in ' '..='~' {
            assert!(!k.stroke(c).unwrap().1, "{c:?} needs no new keymap");
        }
        assert!(k.stroke('\u{7}').is_none());
    }

    #[test]
    fn no_key_is_defined_twice() {
        let mut k = Keymap::new();
        for c in 'Ā'..'ƀ' {
            k.stroke(c);
        }
        let map = k.xkb();
        let mut codes: Vec<&str> = map.lines().filter(|l| l.starts_with("<K")).collect();
        let all = codes.len();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), all);
    }

    #[test]
    fn other_characters_sit_under_alt_gr() {
        let mut k = Keymap::new();
        let (enye, _) = k.stroke('ñ').unwrap();
        assert!(enye.alt_gr && !enye.shift);
        assert!(COMMON.chars().count() < places());
        let (code, shift, changed) = typed(&mut k, 'ж');
        assert!(changed);
        assert_eq!(typed(&mut k, 'ж'), (code, shift, false));
        assert!(k.xkb().contains("U0436"));
        // Far more than fit: the common ones stay, the newest one works.
        for c in 'Ā'..'ɏ' {
            k.stroke(c);
        }
        assert_eq!(k.extra.len(), places());
        assert!(!typed(&mut k, 'ñ').2);
        assert!(!typed(&mut k, 'Ɏ').2);
    }
}
