//! Fast typing on X11 with XTest.
//!
//! enigo types one key at a time and asks the X server to wait at least 1 ms
//! before every key after one it had to remap (a capital, an accent), which costs
//! about 6 ms per event on Xvfb and caps a mixed sentence at roughly 80
//! characters a second. This typer sends the keys with no server-side delay and
//! waits for the server only once per chunk.
//!
//! How each character is typed:
//! * If the current layout has it on a key, at the base level or with Shift, that
//!   key is pressed (with Shift when needed).
//! * Otherwise its keysym is bound to a spare keycode (one with no symbols),
//!   which works under any layout and group. All bindings a run of text needs are
//!   made before its first key, so the keymap never changes while an app is still
//!   reading keys: an app that sees a mapping change re-reads the *current* map,
//!   and would read a rebound key wrongly. When a text needs more spare keycodes
//!   than the keyboard has, it is split into segments, with a pause between them
//!   before keycodes are reused.
//! * Caps Lock is switched off and the first layout group locked while typing,
//!   and both are restored after, so the text comes out exactly as given.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _, ModMask};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

const NO_SYMBOL: u32 = 0;
const XK_RETURN: u32 = 0xff0d;
const XK_TAB: u32 = 0xff09;
/// How long to give apps to catch up before a spare keycode they may still be
/// reading is bound to another symbol.
const REBIND_PAUSE: Duration = Duration::from_millis(60);
/// Keys sent between two waits for the server (and two takeover marks).
pub const CHUNK: usize = 64;

/// One key press: the keycode and whether Shift is held for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    pub keycode: u8,
    pub shift: bool,
}

/// Keys to bind, then strokes to send. Segments after the first start with a
/// pause.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Segment {
    pub bind: Vec<(u8, u32)>,
    pub strokes: Vec<Stroke>,
}

/// The keysym for a character to type, or `None` for one that cannot be typed.
pub fn keysym_for(c: char) -> Option<u32> {
    match c {
        '\n' => Some(XK_RETURN),
        '\t' => Some(XK_TAB),
        c if c.is_control() => None,
        c => Some(xkeysym::Keysym::from_char(c).raw()).filter(|&k| k != NO_SYMBOL),
    }
}

/// The keyboard as the typer sees it.
#[derive(Debug, Clone, Default)]
pub struct Layout {
    /// Keysym -> key and whether it needs Shift, from the active layout.
    pub lookup: HashMap<u32, Stroke>,
    /// Keycodes with no symbols at all, free to bind.
    pub spare: Vec<u8>,
}

impl Layout {
    /// Build from a core keyboard mapping. `ours` are keycodes this typer bound
    /// (left out of the lookup, tracked separately). With `use_layout` false
    /// (another layout group is active), every character goes through a spare key.
    pub fn from_mapping(
        min_keycode: u8,
        per: usize,
        syms: &[u32],
        ours: &HashSet<u8>,
        has_shift: bool,
        use_layout: bool,
    ) -> Self {
        let mut lookup = HashMap::new();
        let mut spare = Vec::new();
        if per == 0 {
            return Self::default();
        }
        for (i, row) in syms.chunks(per).enumerate() {
            let Ok(kc) = u8::try_from(min_keycode as usize + i) else {
                break;
            };
            if ours.contains(&kc) {
                continue;
            }
            if row.iter().all(|&s| s == NO_SYMBOL) {
                spare.push(kc);
                continue;
            }
            if !use_layout {
                continue;
            }
            // Group 1, level 1 then level 2 (Shift).
            for (level, &s) in row.iter().take(2).enumerate() {
                if s == NO_SYMBOL || (level == 1 && !has_shift) {
                    continue;
                }
                lookup.entry(s).or_insert(Stroke {
                    keycode: kc,
                    shift: level == 1,
                });
            }
        }
        // Prefer an unshifted key for a symbol found at both levels.
        for (i, row) in syms.chunks(per).enumerate() {
            let Ok(kc) = u8::try_from(min_keycode as usize + i) else {
                break;
            };
            if use_layout && !ours.contains(&kc) && row[0] != NO_SYMBOL {
                let e = lookup.get_mut(&row[0]).unwrap();
                if e.shift {
                    *e = Stroke {
                        keycode: kc,
                        shift: false,
                    };
                }
            }
        }
        // Bind from the top: the highest keycodes are the least likely to be keys
        // someone has on their keyboard.
        spare.reverse();
        Self { lookup, spare }
    }
}

/// Split `text` into segments of bindings and strokes.
///
/// `bound` (keysym -> keycode, kept between calls) and `free` (spare keycodes
/// not bound) are updated. `recent` holds keycodes typed so recently that an app
/// may still be reading them: they are not rebound without a pause first.
pub fn plan(
    text: &str,
    layout: &Layout,
    bound: &mut HashMap<u32, u8>,
    free: &mut Vec<u8>,
    recent: &mut HashSet<u8>,
) -> Result<Vec<Segment>, String> {
    let mut segs = vec![Segment::default()];
    for c in text.chars() {
        if c == '\r' {
            continue;
        }
        let ks = keysym_for(c).ok_or_else(|| format!("cannot type the character {c:?}"))?;
        let seg = segs.last_mut().unwrap();
        if let Some(&s) = layout.lookup.get(&ks) {
            seg.strokes.push(s);
            continue;
        }
        if let Some(&kc) = bound.get(&ks) {
            recent.insert(kc);
            seg.strokes.push(Stroke {
                keycode: kc,
                shift: false,
            });
            continue;
        }
        let kc = if let Some(kc) = free.pop() {
            kc
        } else {
            // Reuse a key bound earlier that no app can still be reading.
            let reusable = bound
                .iter()
                .filter(|(_, kc)| !recent.contains(kc))
                .map(|(&ks, &kc)| (ks, kc))
                .min_by_key(|&(_, kc)| kc);
            let (old, kc) = match reusable {
                Some(x) => x,
                None => {
                    // Every bound key is in use: pause, then start over.
                    if bound.is_empty() {
                        return Err("no spare key codes to type this character".into());
                    }
                    segs.push(Segment::default());
                    recent.clear();
                    bound
                        .iter()
                        .map(|(&ks, &kc)| (ks, kc))
                        .min_by_key(|&(_, kc)| kc)
                        .unwrap()
                }
            };
            bound.remove(&old);
            kc
        };
        bound.insert(ks, kc);
        recent.insert(kc);
        let seg = segs.last_mut().unwrap();
        seg.bind.push((kc, ks));
        seg.strokes.push(Stroke {
            keycode: kc,
            shift: false,
        });
    }
    Ok(segs)
}

/// An XTest connection that types text.
pub struct X11Typer {
    conn: RustConnection,
    root: xproto::Window,
    xkb: bool,
    /// Keysyms this typer bound, and their keycodes.
    bound: HashMap<u32, u8>,
    recent: HashSet<u8>,
    last_typed: Option<Instant>,
    /// Pause before pressing the same key twice in a row (0 = none).
    pub repeat_gap: Duration,
}

fn x<E: std::fmt::Display>(e: E) -> String {
    format!("X11: {e}")
}

impl X11Typer {
    /// Connect to `$DISPLAY`. Fails without an X server or the XTest extension.
    pub fn connect() -> Result<Self, String> {
        let (conn, screen) = x11rb::connect(None).map_err(x)?;
        let root = conn.setup().roots[screen].root;
        if conn
            .extension_information(x11rb::protocol::xtest::X11_EXTENSION_NAME)
            .map_err(x)?
            .is_none()
        {
            return Err("the X server has no XTest extension".into());
        }
        let xkb = conn
            .xkb_use_extension(1, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.supported);
        Ok(Self {
            conn,
            root,
            xkb,
            bound: HashMap::new(),
            recent: HashSet::new(),
            last_typed: None,
            repeat_gap: Duration::ZERO,
        })
    }

    fn layout(&mut self, shift: bool, use_layout: bool) -> Result<Layout, String> {
        let setup = self.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = self
            .conn
            .get_keyboard_mapping(min, max - min + 1)
            .map_err(x)?
            .reply()
            .map_err(x)?;
        let per = map.keysyms_per_keycode as usize;
        // Forget bindings someone else changed (a layout switch, for one).
        self.bound.retain(|&ks, &mut kc| {
            let i = (kc - min) as usize * per;
            map.keysyms.get(i) == Some(&ks)
        });
        let ours: HashSet<u8> = self.bound.values().copied().collect();
        Ok(Layout::from_mapping(
            min,
            per,
            &map.keysyms,
            &ours,
            shift,
            use_layout,
        ))
    }

    fn fake(&self, kind: u8, keycode: u8) -> Result<(), String> {
        self.conn
            .xtest_fake_input(kind, keycode, 0, self.root, 0, 0, 0)
            .map_err(x)?;
        Ok(())
    }

    fn sync(&self) -> Result<(), String> {
        self.conn.get_input_focus().map_err(x)?.reply().map_err(x)?;
        Ok(())
    }

    /// Type `text`. `before_chunk` runs before each [`CHUNK`] of keys, with the
    /// number of keys in it (the executor marks them as Swoop's own there).
    pub fn type_text(
        &mut self,
        text: &str,
        mut before_chunk: impl FnMut(usize),
    ) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        let shift_kc = self
            .conn
            .get_modifier_mapping()
            .map_err(x)?
            .reply()
            .map_err(x)?
            .keycodes
            .into_iter()
            .next()
            .filter(|&k| k != 0);
        // Caps Lock off and the first layout group while typing, restored after:
        // the text then comes out as given whatever the keyboard state, and
        // through the layout's own keys rather than scarce spare ones.
        let (locked_group, caps, other_group) = if self.xkb {
            let st = self
                .conn
                .xkb_get_state(xkb::ID::USE_CORE_KBD.into())
                .map_err(x)?
                .reply()
                .map_err(x)?;
            (
                u8::from(st.locked_group),
                u16::from(st.locked_mods) & u16::from(ModMask::LOCK) != 0,
                // A group held or latched by a key, which locking cannot undo.
                st.base_group != 0 || st.latched_group != 0,
            )
        } else {
            (0, false, false)
        };
        let layout = self.layout(shift_kc.is_some(), !other_group)?;
        if self.last_typed.is_some_and(|t| t.elapsed() > REBIND_PAUSE) {
            self.recent.clear();
        }
        let ours: HashSet<u8> = self.bound.values().copied().collect();
        let mut free: Vec<u8> = layout
            .spare
            .iter()
            .copied()
            .filter(|k| !ours.contains(k))
            .collect();
        let segs = plan(text, &layout, &mut self.bound, &mut free, &mut self.recent)?;

        let switch = caps || locked_group != 0;
        if switch {
            self.set_locks(false, 0)?;
        }
        let result = self.send(&segs, shift_kc, &mut before_chunk);
        if switch {
            self.set_locks(caps, locked_group)?;
        }
        self.sync()?;
        self.last_typed = Some(Instant::now());
        result
    }

    fn set_locks(&self, caps: bool, group: u8) -> Result<(), String> {
        let none = ModMask::from(0u16);
        self.conn
            .xkb_latch_lock_state(
                xkb::ID::USE_CORE_KBD.into(),
                ModMask::LOCK,
                if caps { ModMask::LOCK } else { none },
                true,
                xkb::Group::from(group),
                none,
                false,
                0,
            )
            .map_err(x)?;
        Ok(())
    }

    fn send(
        &self,
        segs: &[Segment],
        shift_kc: Option<u8>,
        before_chunk: &mut impl FnMut(usize),
    ) -> Result<(), String> {
        let mut last = None;
        for (i, seg) in segs.iter().enumerate() {
            if i > 0 {
                self.sync()?;
                std::thread::sleep(REBIND_PAUSE);
            }
            for &(kc, ks) in &seg.bind {
                self.conn
                    .change_keyboard_mapping(1, kc, 2, &[ks, ks])
                    .map_err(x)?;
            }
            for chunk in seg.strokes.chunks(CHUNK) {
                before_chunk(chunk.len());
                for s in chunk {
                    if last == Some(s.keycode) && !self.repeat_gap.is_zero() {
                        self.conn.flush().map_err(x)?;
                        std::thread::sleep(self.repeat_gap);
                    }
                    let shift = s.shift.then_some(shift_kc).flatten();
                    if let Some(k) = shift {
                        self.fake(xproto::KEY_PRESS_EVENT, k)?;
                    }
                    self.fake(xproto::KEY_PRESS_EVENT, s.keycode)?;
                    self.fake(xproto::KEY_RELEASE_EVENT, s.keycode)?;
                    if let Some(k) = shift {
                        self.fake(xproto::KEY_RELEASE_EVENT, k)?;
                    }
                    last = Some(s.keycode);
                }
                self.sync()?;
            }
        }
        Ok(())
    }
}

impl Drop for X11Typer {
    fn drop(&mut self) {
        if self.bound.is_empty() {
            return;
        }
        // Let apps read the last keys before their symbols go away.
        std::thread::sleep(REBIND_PAUSE);
        for &kc in self.bound.values() {
            let _ = self
                .conn
                .change_keyboard_mapping(1, kc, 2, &[NO_SYMBOL, NO_SYMBOL]);
        }
        let _ = self.sync();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A US-like layout: keycodes 10.. hold [lower, upper] pairs, plus Return,
    /// Tab and space; `spare` keycodes at the top have no symbols.
    fn us(spare: usize) -> (u8, usize, Vec<u32>) {
        let mut syms = vec![];
        for c in 'a'..='z' {
            syms.extend([c as u32, c.to_ascii_uppercase() as u32]);
        }
        for (a, b) in [('1', '!'), ('2', '@'), ('.', '>'), (',', '<'), ('?', '/')] {
            syms.extend([a as u32, b as u32]);
        }
        syms.extend([
            ' ' as u32, NO_SYMBOL, XK_RETURN, NO_SYMBOL, XK_TAB, NO_SYMBOL,
        ]);
        syms.extend(std::iter::repeat_n(NO_SYMBOL, spare * 2));
        (10, 2, syms)
    }

    /// Replay segments on a simulated keymap and read back the text.
    fn replay(segs: &[Segment], min: u8, per: usize, syms: &mut [u32]) -> String {
        let mut out = String::new();
        for seg in segs {
            for &(kc, ks) in &seg.bind {
                let i = (kc - min) as usize * per;
                syms[i] = ks;
                syms[i + 1] = ks;
            }
            for s in &seg.strokes {
                let i = (s.keycode - min) as usize * per + s.shift as usize;
                let ks = syms[i];
                out.push(match ks {
                    XK_RETURN => '\n',
                    XK_TAB => '\t',
                    ks => xkeysym::Keysym::new(ks).key_char().unwrap(),
                });
            }
        }
        out
    }

    fn layout(min: u8, per: usize, syms: &[u32], bound: &HashMap<u32, u8>) -> Layout {
        let ours = bound.values().copied().collect();
        Layout::from_mapping(min, per, syms, &ours, true, true)
    }

    #[test]
    fn layout_keys_use_shift_and_others_get_spare_keys() {
        let (min, per, syms) = us(4);
        let (mut bound, mut recent) = (HashMap::new(), HashSet::new());
        let l = layout(min, per, &syms, &bound);
        let mut free = l.spare.clone();
        let segs = plan("Hé!", &l, &mut bound, &mut free, &mut recent).unwrap();
        assert_eq!(segs.len(), 1);
        let s = &segs[0].strokes;
        assert!(s[0].shift && !s[1].shift && s[2].shift);
        assert_eq!(segs[0].bind.len(), 1, "only é needs a spare key");
        assert_eq!(bound.len(), 1);
    }

    #[test]
    fn a_symbol_bound_once_is_reused() {
        let (min, per, syms) = us(4);
        let (mut bound, mut recent) = (HashMap::new(), HashSet::new());
        let l = layout(min, per, &syms, &bound);
        let mut free = l.spare.clone();
        let segs = plan("ééé ñ é", &l, &mut bound, &mut free, &mut recent).unwrap();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].bind.len(), 2);
    }

    #[test]
    fn control_characters_are_refused_but_newlines_and_tabs_type() {
        let (min, per, syms) = us(1);
        let (mut bound, mut recent) = (HashMap::new(), HashSet::new());
        let l = layout(min, per, &syms, &bound);
        let mut free = l.spare.clone();
        assert!(plan("a\u{7}", &l, &mut bound, &mut free, &mut recent).is_err());
        let segs = plan("a\r\n\tb", &l, &mut bound, &mut free, &mut recent).unwrap();
        assert_eq!(segs[0].strokes.len(), 4);
    }

    #[test]
    fn replays_exactly_with_few_spare_keys() {
        let text = "¿Qué tal, señora Muñoz? Él comió acá: café, piñón y jamón.\n\
                    Ça va? Ünïcödé ✓ — 日本語 OK! Grüße aus Köln.";
        for spare in [1, 2, 3, 8, 64] {
            let (min, per, mut syms) = us(spare);
            let (mut bound, mut recent) = (HashMap::new(), HashSet::new());
            // Several calls in a row, as a task would make.
            for part in [text, "más café", text] {
                let l = layout(min, per, &syms, &bound);
                let ours: HashSet<u8> = bound.values().copied().collect();
                let mut free: Vec<u8> = l
                    .spare
                    .iter()
                    .copied()
                    .filter(|k| !ours.contains(k))
                    .collect();
                let segs = plan(part, &l, &mut bound, &mut free, &mut recent).unwrap();
                assert_eq!(replay(&segs, min, per, &mut syms), part, "spare={spare}");
                // Within a segment no key is bound twice, and no key typed in it is
                // rebound later in the same segment.
                for seg in &segs {
                    let keys: HashSet<u8> = seg.bind.iter().map(|b| b.0).collect();
                    assert_eq!(keys.len(), seg.bind.len(), "spare={spare}");
                }
                assert!(bound.len() <= spare);
            }
        }
    }

    #[test]
    fn plenty_of_spare_keys_means_one_segment() {
        let (min, per, syms) = us(64);
        let (mut bound, mut recent) = (HashMap::new(), HashSet::new());
        let l = layout(min, per, &syms, &bound);
        let mut free = l.spare.clone();
        let segs = plan(
            "ñandú, pingüino, Ñoño",
            &l,
            &mut bound,
            &mut free,
            &mut recent,
        )
        .unwrap();
        assert_eq!(segs.len(), 1);
    }

    #[test]
    fn another_group_types_everything_through_spare_keys() {
        let (min, per, syms) = us(64);
        let l = Layout::from_mapping(min, per, &syms, &HashSet::new(), true, false);
        assert!(l.lookup.is_empty());
        assert_eq!(l.spare.len(), 64);
    }
}
