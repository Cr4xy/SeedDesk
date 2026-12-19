//! The keyboard a demo script types on: which key, and which modifiers held
//! with it, make each character of the layout the script's scene names, and
//! the names of the other keys. The layout's own keymap decides, compiled as
//! the session compiles it, so a German script types umlauts with the keys a
//! German keyboard has them on and `@` with AltGr.

use smithay::input::keyboard::xkb;
use std::collections::BTreeMap;

pub(super) const LEFT_CTRL: u32 = 29;
pub(super) const LEFT_SHIFT: u32 = 42;
pub(super) const ALT: u32 = 56;
/// AltGr, which a layout with a third level reads as its shift.
pub(super) const ALT_GR: u32 = 100;
pub(super) const LEFT_META: u32 = 125;
pub(super) const ENTER: u32 = 28;
const SPACE: u32 = 57;
const TAB: u32 = 15;

pub(super) const DEFAULT_LAYOUT: &str = "us";

/// The last evdev code a keyboard's keys have that a hand types with.
const LAST_KEY: u32 = 255;
/// The key between the left Shift and Y on keyboards of many layouts, which
/// a US keyboard does not have: the last choice for a character typed
/// elsewhere too.
const EXTRA_KEY: u32 = 86;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stroke {
    pub(super) key: u32,
    shift: bool,
    altgr: bool,
}

impl Stroke {
    pub(super) fn modifiers(self) -> Vec<u32> {
        [(self.shift, LEFT_SHIFT), (self.altgr, ALT_GR)]
            .into_iter()
            .filter_map(|(held, code)| held.then_some(code))
            .collect()
    }
}

/// The keyboard layout of a session: the one the machine's host keyboard is
/// pinned to, and what each of its keys types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Keyboard {
    pub(super) layout: String,
    pub(super) variant: String,
    characters: BTreeMap<char, Stroke>,
}

impl Keyboard {
    /// The layout `layout`, as the machine's keymaps name it (`de`), in
    /// `variant` (`nodeadkeys`, or empty for the layout's own).
    pub(super) fn of(layout: &str, variant: &str) -> Result<Self, String> {
        for name in [layout, variant] {
            if !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            {
                return Err(format!("{name:?} is no keyboard layout"));
            }
        }
        if layout.is_empty() {
            return Err("name a keyboard layout, such as `de`".into());
        }
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        // The rules and model every session's keyboard has by default, with
        // no options: what the recorder pins the session's keyboard to.
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "evdev",
            "pc105",
            layout,
            variant,
            Some(String::new()),
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or_else(|| {
            let variant = if variant.is_empty() {
                String::new()
            } else {
                format!(" {variant}")
            };
            format!("the machine has no keyboard layout {layout}{variant}")
        })?;
        Ok(Self {
            layout: layout.to_owned(),
            variant: variant.to_owned(),
            characters: characters(&keymap),
        })
    }

    pub(super) fn typed(&self, character: char) -> Option<Stroke> {
        let plain = |key| {
            Some(Stroke {
                key,
                shift: false,
                altgr: false,
            })
        };
        match character {
            '\n' => plain(ENTER),
            '\t' => plain(TAB),
            ' ' => plain(SPACE),
            other => self.characters.get(&other).copied(),
        }
    }

    /// Resolves a script key name: either a single printable character's layout stroke or a named
    /// key. Keypad keys use xkb names (`kp_8`, `kp_add`) regardless of layout.
    pub(super) fn named(&self, name: &str) -> Option<(u32, Vec<u32>)> {
        let mut characters = name.chars();
        if let (Some(character), None) = (characters.next(), characters.next()) {
            return self
                .typed(character)
                .map(|stroke| (stroke.key, stroke.modifiers()));
        }
        if let Some(key) = name.strip_prefix("kp_").and_then(keypad) {
            return Some((key, Vec::new()));
        }
        if let Some(number) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
            return match number {
                1..=10 => Some(58 + number),
                11 => Some(87),
                12 => Some(88),
                _ => None,
            }
            .map(|key| (key, Vec::new()));
        }
        Some((
            match name {
                "escape" | "esc" => 1,
                "backspace" => 14,
                "tab" => TAB,
                "enter" | "return" => ENTER,
                "space" => SPACE,
                "capslock" => 58,
                "home" => 102,
                "up" => 103,
                "pageup" => 104,
                "left" => 105,
                "right" => 106,
                "end" => 107,
                "down" => 108,
                "pagedown" => 109,
                "insert" => 110,
                "delete" => 111,
                "super" | "meta" => LEFT_META,
                "ctrl" | "control" => LEFT_CTRL,
                "shift" => LEFT_SHIFT,
                "alt" => ALT,
                "altgr" => ALT_GR,
                "print" => 99,
                _ => return None,
            },
            Vec::new(),
        ))
    }
}

/// The evdev code of the keypad key xkb names `KP_<name>`.
fn keypad(name: &str) -> Option<u32> {
    Some(match name {
        "7" => 71,
        "8" => 72,
        "9" => 73,
        "subtract" => 74,
        "4" => 75,
        "5" => 76,
        "6" => 77,
        "add" => 78,
        "1" => 79,
        "2" => 80,
        "3" => 81,
        "0" => 82,
        "decimal" => 83,
        "enter" => 96,
        "divide" => 98,
        "multiply" => 55,
        _ => return None,
    })
}

/// Every character one key press makes on `keymap`, by the fewest modifiers
/// held, then by the key that comes first on the keyboard.
fn characters(keymap: &xkb::Keymap) -> BTreeMap<char, Stroke> {
    let mask = |name: &str| {
        let index = keymap.mod_get_index(name);
        if index < 32 {
            1_u32 << index
        } else {
            0
        }
    };
    let (shift, altgr) = (mask("Shift"), mask(xkb::MOD_NAME_ISO_LEVEL3_SHIFT));
    // Only a keymap whose right Alt is its AltGr has a third level a hand
    // reaches.
    let reaches_third = {
        let mut state = xkb::State::new(keymap);
        state.update_key(xkb::Keycode::new(ALT_GR + 8), xkb::KeyDirection::Down);
        altgr != 0 && state.serialize_mods(xkb::STATE_MODS_EFFECTIVE) & altgr != 0
    };
    let mut found: BTreeMap<char, ((bool, usize, u32), Stroke)> = BTreeMap::new();
    for (shifted, third) in [(false, false), (true, false), (false, true), (true, true)] {
        if third && !reaches_third {
            continue;
        }
        let mut state = xkb::State::new(keymap);
        let held = if shifted { shift } else { 0 };
        let third_held = if third { altgr } else { 0 };
        state.update_mask(held | third_held, 0, 0, 0, 0, 0);
        for key in 1..=LAST_KEY {
            // The keypad types digits only with Num Lock on, and a hand
            // typing text uses the rows.
            if matches!(key, 55 | 71..=83 | 96 | 98 | 117 | 118 | 121) {
                continue;
            }
            let text = state.key_get_utf8(xkb::Keycode::new(key + 8));
            let mut typed = text.chars();
            let (Some(character), None) = (typed.next(), typed.next()) else {
                continue;
            };
            if character.is_control() {
                continue;
            }
            let rank = (
                key == EXTRA_KEY,
                usize::from(shifted) + usize::from(third),
                key,
            );
            let stroke = Stroke {
                key,
                shift: shifted,
                altgr: third,
            };
            match found.get(&character) {
                Some((known, _)) if *known <= rank => {}
                _ => {
                    found.insert(character, (rank, stroke));
                }
            }
        }
    }
    found
        .into_iter()
        .map(|(character, (_, stroke))| (character, stroke))
        .collect()
}

/// The name a key of a chord has in the sidecar: what the script calls it.
pub(super) fn modifier_name(code: u32) -> &'static str {
    match code {
        LEFT_CTRL => "ctrl",
        LEFT_SHIFT => "shift",
        ALT => "alt",
        ALT_GR => "altgr",
        LEFT_META => "super",
        _ => "other",
    }
}

pub(super) fn character_name(character: char) -> String {
    match character {
        ' ' => "space".into(),
        '\n' => "enter".into(),
        '\t' => "tab".into(),
        other => other.to_string(),
    }
}
