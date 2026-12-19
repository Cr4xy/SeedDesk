//! Canonical compositor-keysym-to-widget-key vocabulary so shortcuts (Ctrl+A, Backspace) behave
//! identically across all apps and text fields.
//! Command-key windows (timelines, sliders) treat Space/Plus/Minus as named keys (*_as_command);
//! typing windows read them as Key::Character.

use seeddesk_ui::{TextFieldKey, TextFieldModifiers};
use smithay_client_toolkit::seat::keyboard::{Keysym, Modifiers};
use xkbcommon::xkb;

/// Maps non-ASCII Control/Super chords to the first layout group with ASCII at the key's effective
/// level (no level-1 or US-table fallback).
#[must_use]
pub fn command_keysym(
    state: &xkb::State,
    raw_code: u32,
    active: u32,
    modifiers: TextFieldModifiers,
) -> u32 {
    if !(modifiers.control || modifiers.logo)
        || !Keysym::new(active)
            .key_char()
            .is_some_and(|letter| letter.is_alphabetic() && !letter.is_ascii())
    {
        return active;
    }
    let Some(code) = raw_code.checked_add(8).map(xkb::Keycode::new) else {
        return active;
    };
    let keymap = state.get_keymap();
    let current = state.key_get_layout(code);
    for group in 0..keymap.num_layouts_for_key(code) {
        if group == current {
            continue;
        }
        let level = state.key_get_level(code, group);
        let [symbol] = keymap.key_get_syms_by_level(code, group, level) else {
            continue;
        };
        if symbol
            .key_char()
            .is_some_and(|character| character.is_ascii() && !character.is_control())
        {
            return symbol.raw();
        }
    }
    active
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    F2,
    F5,
    F6,
    /// F8: the key that hands the keyboard to the divider between two panes
    /// ([`crate::split_pane`]), as it does in every toolkit that has one.
    F8,
    /// The Menu key, or Shift+F10: the keyboard's right click.
    Menu,
    /// The space bar, to a window whose commands are keys.
    Space,
    /// `+`, or the `=` beside it, to a window whose commands are keys.
    Plus,
    /// `-`, or the `_` beside it, to a window whose commands are keys.
    Minus,
    Character,
}

impl Key {
    /// Swaps Left/Right in RTL layouts (regional::layout_direction) for logical-order controls;
    /// text fields must NOT use this because caret motion is visual.
    #[must_use]
    pub fn logical(self) -> Self {
        if !crate::regional::layout_direction().is_right_to_left() {
            return self;
        }
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            other => other,
        }
    }

    /// Maps an XKB keysym to a named Key (None for typing keys), folding keypad navigation/editing
    /// keys into the same logical Key variants.
    #[must_use]
    pub const fn from_keysym(keysym: u32) -> Option<Self> {
        Some(match keysym {
            0xff52 | 0xff97 => Self::Up,
            0xff54 | 0xff99 => Self::Down,
            0xff51 | 0xff96 => Self::Left,
            0xff53 | 0xff98 => Self::Right,
            0xff55 | 0xff9a => Self::PageUp,
            0xff56 | 0xff9b => Self::PageDown,
            0xff50 | 0xff95 => Self::Home,
            0xff57 | 0xff9c => Self::End,
            0xff0d | 0xff8d => Self::Enter,
            0xff1b => Self::Escape,
            0xff09 | 0xfe20 => Self::Tab,
            0xff08 => Self::Backspace,
            0xffff | 0xff9f => Self::Delete,
            0xffbf => Self::F2,
            0xffc2 => Self::F5,
            0xffc3 => Self::F6,
            0xffc5 => Self::F8,
            0xff67 => Self::Menu,
            _ => return None,
        })
    }

    /// Like Key::from_keysym, plus Space, Plus (+/=/keypad, so zoom works with or without Shift),
    /// and Minus (-/_/keypad) for command-key windows.
    /// Typing windows keep from_keysym/pressed/KeyPress::read so these stay Key::Character in text
    /// fields.
    #[must_use]
    pub const fn from_keysym_as_command(keysym: u32) -> Option<Self> {
        Some(match keysym {
            0x0020 | 0xff80 => Self::Space,
            0x002b | 0x003d | 0xffab => Self::Plus,
            0x002d | 0x005f | 0xffad => Self::Minus,
            _ => return Self::from_keysym(keysym),
        })
    }

    /// [`Key::from_keysym`] for a key pressed with Shift held or not:
    /// Shift+F10 is the menu key of a keyboard without one.
    #[must_use]
    pub const fn from_keysym_shifted(keysym: u32, shift: bool) -> Option<Self> {
        if shift && keysym == 0xffc7 {
            return Some(Self::Menu);
        }
        Self::from_keysym(keysym)
    }

    /// Enter and Escape do not repeat while held so holding them cannot auto-confirm or dismiss a
    /// newly opened prompt.
    #[must_use]
    pub const fn repeats_while_held(self) -> bool {
        !matches!(self, Self::Enter | Self::Escape)
    }

    /// Main-keyboard XKB keysym for self (for test-window input injection; inverse of
    /// from_keysym/from_keysym_as_command, never keypad keysyms).
    /// Key::Character returns the keysym of typed's first char, or NoSymbol if absent.
    #[must_use]
    pub fn keysym(self, typed: Option<&str>) -> u32 {
        match self {
            Self::Up => Keysym::Up,
            Self::Down => Keysym::Down,
            Self::Left => Keysym::Left,
            Self::Right => Keysym::Right,
            Self::PageUp => Keysym::Page_Up,
            Self::PageDown => Keysym::Page_Down,
            Self::Home => Keysym::Home,
            Self::End => Keysym::End,
            Self::Enter => Keysym::Return,
            Self::Escape => Keysym::Escape,
            Self::Tab => Keysym::Tab,
            Self::Backspace => Keysym::BackSpace,
            Self::Delete => Keysym::Delete,
            Self::F2 => Keysym::F2,
            Self::F5 => Keysym::F5,
            Self::F6 => Keysym::F6,
            Self::F8 => Keysym::F8,
            Self::Menu => Keysym::Menu,
            Self::Space => Keysym::space,
            Self::Plus => Keysym::plus,
            Self::Minus => Keysym::minus,
            Self::Character => typed
                .and_then(|typed| typed.chars().next())
                .map_or(Keysym::NoSymbol, Keysym::from_char),
        }
        .raw()
    }
}

#[must_use]
pub const fn modifiers(modifiers: Modifiers) -> TextFieldModifiers {
    TextFieldModifiers {
        shift: modifiers.shift,
        control: modifiers.ctrl,
        alt: modifiers.alt,
        logo: modifiers.logo,
    }
}

/// Reads from keysym under Control because xkb_state_key_get_utf8 applies the control transform
/// (e.g. Ctrl+C -> U+0003).
#[must_use]
pub fn typed_text(
    keysym: u32,
    utf8: Option<&str>,
    modifiers: TextFieldModifiers,
) -> Option<String> {
    if modifiers.control || modifiers.logo {
        return Keysym::new(keysym)
            .key_char()
            .filter(|character| !character.is_control())
            .map(|character| character.to_string());
    }
    utf8.filter(|text| !text.chars().all(char::is_control))
        .map(str::to_owned)
}

/// Decodes a key press into (Key, typed_text), returning None for bare modifiers or unmapped
/// function keys so windows ignore them; maps Shift+F10 to Key::Menu.
#[must_use]
pub fn pressed(
    keysym: u32,
    utf8: Option<&str>,
    modifiers: TextFieldModifiers,
) -> Option<(Key, Option<String>)> {
    let typed = typed_text(keysym, utf8, modifiers);
    let key = Key::from_keysym_shifted(keysym, modifiers.shift).unwrap_or(Key::Character);
    (key != Key::Character || typed.is_some()).then_some((key, typed))
}

/// Key-press representation for windows with letter shortcuts or tools (drawing tools, editors),
/// exposing named key, layout-independent letter, and typed text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyPress {
    /// Named non-character key, never Key::Character (use letter/text for those); Space, Plus, and
    /// Minus are populated only by KeyPress::read_as_command.
    pub named: Option<Key>,
    /// The letter the key stands for, lower-cased, whatever the modifiers
    /// are. It is the keysym's rather than the text's, because Control and C
    /// type a control character and never the letter C.
    pub letter: Option<char>,
    pub text: Option<String>,
    pub modifiers: TextFieldModifiers,
}

impl KeyPress {
    #[must_use]
    pub fn read(keysym: u32, utf8: Option<&str>, modifiers: TextFieldModifiers) -> Self {
        Self {
            named: Key::from_keysym_shifted(keysym, modifiers.shift),
            letter: Keysym::new(keysym)
                .key_char()
                .map(|letter| letter.to_ascii_lowercase()),
            text: utf8.map(str::to_owned),
            modifiers,
        }
    }

    /// Like KeyPress::read, but populates named for Space/Plus/Minus via
    /// Key::from_keysym_as_command while keeping typed text in text for any inner field.
    #[must_use]
    pub fn read_as_command(keysym: u32, utf8: Option<&str>, modifiers: TextFieldModifiers) -> Self {
        let press = Self::read(keysym, utf8, modifiers);
        Self {
            named: press.named.or(Key::from_keysym_as_command(keysym)),
            ..press
        }
    }

    /// Converts self for typing consumers (fields, file panels), mapping Space/Plus/Minus/None to
    /// Key::Character even if read via read_as_command.
    #[must_use]
    pub fn typing(&self) -> (Key, Option<&str>) {
        let key = match self.named {
            Some(Key::Space | Key::Plus | Key::Minus) | None => Key::Character,
            Some(key) => key,
        };
        (key, self.text.as_deref())
    }
}

/// Maps a Key and typed text to TextFieldKey; letter commands (Ctrl+A/C/X/V) are forwarded
/// unconditionally so seeddesk-ui decides modifier validity.
pub fn text_field_key(
    key: Key,
    text: Option<&str>,
    modifiers: TextFieldModifiers,
) -> Option<TextFieldKey> {
    Some(match key {
        Key::Left => TextFieldKey::Left,
        Key::Right => TextFieldKey::Right,
        Key::Home => TextFieldKey::Home,
        Key::End => TextFieldKey::End,
        Key::Backspace => TextFieldKey::Backspace,
        Key::Delete => TextFieldKey::Delete,
        Key::Character if modifiers.control => match text?.to_lowercase().as_str() {
            "a" => TextFieldKey::SelectAll,
            "c" => TextFieldKey::Copy,
            "x" => TextFieldKey::Cut,
            "v" => TextFieldKey::Paste,
            "z" => TextFieldKey::Undo,
            "y" => TextFieldKey::Redo,
            "u" => TextFieldKey::Clear,
            _ => return None,
        },
        _ => return None,
    })
}

/// Declared XKB input for consumer regressions; no host layout or locale files.
#[cfg(any(test, feature = "test-support"))]
pub mod test {
    /// Consumer tests use the same pinned XKB dependency to drive the declared
    /// maps below, without adding a runtime dependency to each application.
    pub use xkbcommon::xkb;

    /// The US/Russian command keys, including explicit Shift/Lock/LevelThree
    /// types. Tests can change the symbols or keycodes to exercise other
    /// configured maps without inheriting a distribution's XKB data.
    pub const US_RU: &str = r#"
        xkb_keymap {
            xkb_keycodes {
                minimum = 8; maximum = 255;
                <UNDO> = 52; <COPY> = 54; <OTHER> = 29; <DEAD> = 48; <BRKT> = 34;
                <SHIFT> = 50; <CTRL> = 37; <LOGO> = 133; <LEVEL3> = 108;
            };
            xkb_types {
                type "ONE_LEVEL" { modifiers = None; map[None] = Level1; };
                type "COMMAND" {
                    modifiers = Shift+Lock+Mod5;
                    map[None] = Level1; map[Shift] = Level2;
                    map[Lock] = Level2; map[Shift+Lock] = Level1;
                    map[Mod5] = Level3; map[Shift+Mod5] = Level4;
                    map[Lock+Mod5] = Level4; map[Shift+Lock+Mod5] = Level3;
                };
            };
            xkb_compatibility { };
            xkb_symbols {
                name[Group1] = "Declared US"; name[Group2] = "Declared Russian";
                key <UNDO> {
                    type = "COMMAND",
                    symbols[Group1] = [z,Z,adiaeresis,Adiaeresis],
                    symbols[Group2] = [Cyrillic_ya,Cyrillic_YA,Cyrillic_io,Cyrillic_IO]
                };
                key <COPY> {
                    type = "COMMAND",
                    symbols[Group1] = [c,C,d,D],
                    symbols[Group2] = [Cyrillic_es,Cyrillic_ES,Cyrillic_de,Cyrillic_DE]
                };
                key <OTHER> { [q], [w] };
                key <DEAD> { [dead_acute], [dead_acute] };
                key <BRKT> { [bracketleft], [Cyrillic_ha] };
                key <SHIFT> { [Shift_L] }; modifier_map Shift { <SHIFT> };
                key <CTRL> { [Control_L] }; modifier_map Control { <CTRL> };
                key <LOGO> { [Super_L] }; modifier_map Mod4 { <LOGO> };
                key <LEVEL3> { [ISO_Level3_Shift] }; modifier_map Mod5 { <LEVEL3> };
            };
        };
    "#;
}

#[cfg(test)]
mod tests {
    use super::{modifiers, pressed, text_field_key, typed_text, Key, KeyPress};
    use crate::test_harness::{MOD_ALT, MOD_CTRL, MOD_LOGO, MOD_PLAIN, MOD_SHIFT};
    use seeddesk_ui::TextFieldModifiers;
    use smithay_client_toolkit::seat::keyboard::{Keysym, Modifiers};

    fn plain() -> TextFieldModifiers {
        MOD_PLAIN
    }

    #[test]
    fn left_and_right_trade_places_only_while_the_layout_is_right_to_left() {
        use crate::regional::{with_layout_direction, LayoutDirection::RightToLeft};
        let keys = || [Key::Left, Key::Right, Key::Up, Key::Home].map(Key::logical);
        assert_eq!(keys(), [Key::Left, Key::Right, Key::Up, Key::Home]);
        assert_eq!(
            with_layout_direction(RightToLeft, keys),
            [Key::Right, Key::Left, Key::Up, Key::Home]
        );
    }

    fn control() -> TextFieldModifiers {
        MOD_CTRL
    }

    fn command_state(map: &str) -> xkbcommon::xkb::State {
        use xkbcommon::xkb;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(
            &context,
            map.to_owned(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("the declared keymap compiles");
        xkb::State::new(&keymap)
    }

    fn mask(state: &xkbcommon::xkb::State, name: &str) -> u32 {
        1 << state.get_keymap().mod_get_index(name)
    }

    #[test]
    fn configured_russian_commands_use_the_alternate_group_without_switching_text() {
        use xkbcommon::xkb;
        let mut state = command_state(super::test::US_RU);
        let ctrl = mask(&state, xkb::MOD_NAME_CTRL);
        state.update_mask(ctrl, 0, 0, 0, 0, 1);
        for (name, active, latin) in [
            ("UNDO", Keysym::Cyrillic_ya, Keysym::z),
            ("COPY", Keysym::Cyrillic_es, Keysym::c),
            ("BRKT", Keysym::Cyrillic_ha, Keysym::bracketleft),
        ] {
            let code = state.get_keymap().key_by_name(name).unwrap();
            assert_eq!(state.key_get_one_sym(code), active);
            let utf8 = state.key_get_utf8(code);
            let command = super::command_keysym(&state, code.raw() - 8, active.raw(), control());
            assert_eq!(command, latin.raw());
            let press = KeyPress::read(command, Some(&utf8), control());
            assert!(crate::commands::Shortcut::letter(latin.key_char().unwrap())
                .ctrl()
                .matches(&press, command));
            assert_eq!(press.text.as_deref(), Some(utf8.as_str()));
            assert_eq!(state.key_get_one_sym(code), active);
            assert_eq!(state.key_get_utf8(code), utf8);
            assert_eq!(state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE), 1);
        }
    }

    #[test]
    fn command_levels_follow_shift_caps_and_level_three_in_the_configured_map() {
        use xkbcommon::xkb;
        let mut state = command_state(super::test::US_RU);
        let ctrl = mask(&state, xkb::MOD_NAME_CTRL);
        let shift = mask(&state, xkb::MOD_NAME_SHIFT);
        let caps = mask(&state, xkb::MOD_NAME_CAPS);
        let level3 = mask(&state, "Mod5");
        for (depressed, latched, locked, name, expected) in [
            (ctrl | shift, 0, 0, "UNDO", Keysym::Z),
            (ctrl, shift, 0, "UNDO", Keysym::Z),
            (ctrl, 0, caps, "UNDO", Keysym::Z),
            (ctrl | shift, 0, caps, "UNDO", Keysym::z),
            (ctrl | level3, 0, 0, "COPY", Keysym::d),
            (ctrl | level3 | shift, 0, 0, "COPY", Keysym::D),
            // This level has no ASCII command; never substitute level one.
            (ctrl | level3, 0, 0, "UNDO", Keysym::Cyrillic_io),
        ] {
            state.update_mask(depressed, latched, locked, 0, 0, 1);
            let code = state.get_keymap().key_by_name(name).unwrap();
            let active = state.key_get_one_sym(code);
            assert_eq!(
                super::command_keysym(&state, code.raw() - 8, active.raw(), control()),
                expected.raw(),
                "{name}: depressed={depressed}, latched={latched}, locked={locked}"
            );
        }
    }

    #[test]
    fn commands_follow_remapped_keys_and_leave_plain_alt_ascii_and_dead_keys_alone() {
        use xkbcommon::xkb;
        let map = super::test::US_RU
            .replace("<UNDO> = 52", "<UNDO> = 70")
            .replace("[z,Z,", "[y,Y,");
        let mut state = command_state(&map);
        state.update_mask(mask(&state, xkb::MOD_NAME_CTRL), 0, 0, 0, 0, 1);
        let code = state.get_keymap().key_by_name("UNDO").unwrap();
        let active = state.key_get_one_sym(code).raw();
        assert_eq!(
            super::command_keysym(&state, 62, active, control()),
            Keysym::y.raw()
        );
        for modifiers in [plain(), MOD_ALT] {
            assert_eq!(super::command_keysym(&state, 62, active, modifiers), active);
        }
        let logo = MOD_LOGO;
        assert_eq!(
            super::command_keysym(&state, 62, active, logo),
            Keysym::y.raw()
        );
        for name in ["OTHER", "DEAD"] {
            let code = state.get_keymap().key_by_name(name).unwrap();
            let active = state.key_get_one_sym(code).raw();
            assert_eq!(
                super::command_keysym(&state, code.raw() - 8, active, control()),
                active
            );
        }
        assert_eq!(
            super::command_keysym(&state, u32::MAX, active, control()),
            active
        );
        let only_russian = super::test::US_RU.replace(
            "[z,Z,adiaeresis,Adiaeresis]",
            "[Cyrillic_ya,Cyrillic_YA,Cyrillic_io,Cyrillic_IO]",
        );
        let mut state = command_state(&only_russian);
        state.update_mask(mask(&state, xkb::MOD_NAME_CTRL), 0, 0, 0, 0, 1);
        assert_eq!(super::command_keysym(&state, 44, active, control()), active);
    }

    #[test]
    fn a_window_and_a_text_field_read_every_editing_keysym_alike() {
        // Guards parity between field_input::key and Key::from_keysym + text_field_key across
        // 0xfe00..=0xffff so window-drawn and shared fields never diverge.
        let plain = TextFieldModifiers::default();
        for keysym in 0xfe00..=0xffff {
            let Some(field) = crate::field_input::key(keysym, plain) else {
                continue;
            };
            let key = Key::from_keysym(keysym)
                .unwrap_or_else(|| panic!("keysym {keysym:#x} edits a field but is no key"));
            assert_eq!(
                text_field_key(key, None, plain),
                Some(field),
                "keysym {keysym:#x}"
            );
        }
    }

    #[test]
    fn the_keys_a_window_answers_and_a_letter_that_is_only_typed() {
        assert_eq!(Key::from_keysym(0xff0d), Some(Key::Enter));
        assert_eq!(Key::from_keysym(0xff8d), Some(Key::Enter), "keypad Enter");
        assert_eq!(Key::from_keysym(0xfe20), Some(Key::Tab), "Shift+Tab");
        assert_eq!(Key::from_keysym(0xff1b), Some(Key::Escape));
        assert_eq!(Key::from_keysym(0xff97), Some(Key::Up), "keypad Up");
        assert_eq!(Key::from_keysym(0xffc2), Some(Key::F5));
        assert_eq!(Key::from_keysym(0xffc3), Some(Key::F6));
        assert_eq!(Key::from_keysym(0xffc5), Some(Key::F8));
        assert_eq!(Key::from_keysym(u32::from('a')), None);
        assert_eq!(Key::from_keysym(u32::from('+')), None);
    }

    #[test]
    fn space_plus_and_minus_are_keys_only_to_a_window_whose_commands_are_keys() {
        for (keysyms, key) in [
            (&[Keysym::space, Keysym::KP_Space][..], Key::Space),
            (&[Keysym::plus, Keysym::equal, Keysym::KP_Add], Key::Plus),
            (
                &[Keysym::minus, Keysym::underscore, Keysym::KP_Subtract],
                Key::Minus,
            ),
        ] {
            for &keysym in keysyms {
                assert_eq!(
                    Key::from_keysym_as_command(keysym.raw()),
                    Some(key),
                    "{keysym:?}"
                );
                assert_eq!(Key::from_keysym(keysym.raw()), None, "{keysym:?}");
            }
            assert_eq!(Key::from_keysym_as_command(key.keysym(None)), Some(key));
        }
        assert_eq!(
            pressed(Keysym::space.raw(), Some(" "), plain()),
            Some((Key::Character, Some(" ".to_owned()))),
            "a space typed into a field stays a space"
        );
        assert_eq!(
            KeyPress::read(Keysym::plus.raw(), Some("+"), plain()).named,
            None
        );
        assert_eq!(
            Key::from_keysym_as_command(Keysym::KP_Up.raw()),
            Some(Key::Up)
        );
        assert_eq!(Key::from_keysym_as_command(u32::from('a')), None);
    }

    #[test]
    fn a_press_read_as_a_command_still_types_what_it_types() {
        let space = KeyPress::read_as_command(Keysym::space.raw(), Some(" "), plain());
        assert_eq!(space.named, Some(Key::Space));
        assert_eq!(space.text.as_deref(), Some(" "));
        assert_eq!(space.typing(), (Key::Character, Some(" ")));
        let shift = MOD_SHIFT;
        assert_eq!(
            KeyPress::read_as_command(Keysym::F10.raw(), None, shift).named,
            Some(Key::Menu),
            "Shift+F10 is still the keyboard's right click"
        );
        let up = KeyPress::read_as_command(Keysym::KP_Up.raw(), None, plain());
        assert_eq!(up.typing(), (Key::Up, None));
        let letter = KeyPress::read_as_command(Keysym::q.raw(), Some("q"), plain());
        assert_eq!(letter.named, None);
        assert_eq!(letter.typing(), (Key::Character, Some("q")));
    }

    #[test]
    fn the_keyboards_right_click_is_the_menu_key_or_shift_f10() {
        assert_eq!(Key::from_keysym(0xff67), Some(Key::Menu));
        assert_eq!(Key::from_keysym_shifted(0xff67, false), Some(Key::Menu));
        assert_eq!(Key::from_keysym_shifted(0xffc7, true), Some(Key::Menu));
        assert_eq!(Key::from_keysym_shifted(0xffc7, false), None, "F10 alone");
        assert_eq!(Key::from_keysym(0xffc7), None);
        assert_eq!(
            Key::from_keysym_shifted(0xff52, true),
            Some(Key::Up),
            "Shift changes no other key"
        );
        assert_eq!(Key::from_keysym_shifted(u32::from(b'a'), true), None);
    }

    #[test]
    fn the_seats_modifiers_cross_as_the_same_modifiers() {
        let all = Modifiers {
            ctrl: true,
            alt: true,
            shift: true,
            logo: true,
            caps_lock: true,
            num_lock: true,
        };
        assert_eq!(
            modifiers(all),
            TextFieldModifiers {
                shift: true,
                control: true,
                alt: true,
                logo: true,
            }
        );
        assert_eq!(modifiers(Modifiers::default()), plain());
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert!(modifiers(shift).shift && !modifiers(shift).control);
    }

    #[test]
    fn a_plain_key_types_what_the_compositors_keymap_says_it_does() {
        // A German layout and a compose sequence: whatever the keymap made of
        // the key is what is typed, not what the keysym looks like.
        assert_eq!(
            typed_text(Keysym::a.raw(), Some("ä"), plain()).as_deref(),
            Some("ä")
        );
        assert_eq!(
            typed_text(Keysym::odiaeresis.raw(), Some("ö"), plain()).as_deref(),
            Some("ö")
        );
        assert_eq!(
            typed_text(Keysym::KP_Separator.raw(), Some(","), plain()).as_deref(),
            Some(",")
        );
        assert_eq!(
            typed_text(Keysym::space.raw(), Some(" "), plain()).as_deref(),
            Some(" ")
        );
    }

    #[test]
    fn a_key_that_types_nothing_types_nothing() {
        assert_eq!(typed_text(Keysym::Return.raw(), Some("\r"), plain()), None);
        assert_eq!(
            typed_text(Keysym::Escape.raw(), Some("\u{1b}"), plain()),
            None
        );
        assert_eq!(typed_text(Keysym::Shift_L.raw(), None, plain()), None);
        assert_eq!(
            typed_text(Keysym::Return.raw(), Some("\r"), control()),
            None
        );
    }

    #[test]
    fn a_shortcut_is_read_from_the_keysym_rather_than_the_control_character() {
        // This is what libxkbcommon really answers for Control and a letter,
        // and reading it as text would leave every shortcut dead.
        assert_eq!(
            typed_text(Keysym::v.raw(), Some("\u{16}"), control()).as_deref(),
            Some("v")
        );
        assert_eq!(
            typed_text(Keysym::h.raw(), Some("\u{8}"), control()).as_deref(),
            Some("h")
        );
        assert_eq!(
            typed_text(Keysym::N.raw(), Some("\u{e}"), control()).as_deref(),
            Some("N"),
            "and the shift that made it a capital is left for the window to fold"
        );
        assert_eq!(
            typed_text(Keysym::space.raw(), Some(" "), control()).as_deref(),
            Some(" ")
        );
        let logo = MOD_LOGO;
        assert_eq!(
            typed_text(Keysym::f.raw(), Some("\u{6}"), logo).as_deref(),
            Some("f")
        );
    }

    #[test]
    fn a_key_going_down_is_a_key_a_letter_or_nothing() {
        assert_eq!(
            pressed(Keysym::Return.raw(), Some("\r"), plain()),
            Some((Key::Enter, None))
        );
        assert_eq!(
            pressed(Keysym::KP_Up.raw(), None, plain()),
            Some((Key::Up, None))
        );
        assert_eq!(
            pressed(Keysym::b.raw(), Some("b"), plain()),
            Some((Key::Character, Some("b".to_owned())))
        );
        assert_eq!(
            pressed(Keysym::c.raw(), Some("\u{3}"), control()),
            Some((Key::Character, Some("c".to_owned())))
        );
        assert_eq!(pressed(Keysym::Control_L.raw(), None, control()), None);
        assert_eq!(pressed(Keysym::F10.raw(), None, plain()), None);
        let shift = MOD_SHIFT;
        assert_eq!(
            pressed(Keysym::F10.raw(), None, shift),
            Some((Key::Menu, None)),
            "Shift+F10 is the keyboard's right click"
        );
    }

    #[test]
    fn a_press_carries_its_key_its_letter_and_what_it_types() {
        let press = KeyPress::read(Keysym::c.raw(), Some("\u{3}"), control());
        assert_eq!(press.named, None, "a letter is no named key");
        assert_eq!(press.letter, Some('c'), "Control types a control character");
        assert_eq!(press.text.as_deref(), Some("\u{3}"));
        assert_eq!(press.modifiers, control());
        let shift = MOD_SHIFT;
        let capital = KeyPress::read(Keysym::A.raw(), Some("A"), shift);
        assert_eq!(capital.letter, Some('a'), "the letter is lower-cased");
        assert_eq!(capital.text.as_deref(), Some("A"));
        let enter = KeyPress::read(Keysym::KP_Enter.raw(), Some("\r"), plain());
        assert_eq!(enter.named, Some(Key::Enter));
        assert_eq!(
            KeyPress::read(Keysym::F10.raw(), None, shift).named,
            Some(Key::Menu)
        );
        assert_eq!(
            KeyPress::read(Keysym::Shift_L.raw(), None, shift),
            KeyPress {
                modifiers: shift,
                ..KeyPress::default()
            }
        );
    }

    #[test]
    fn a_held_key_types_and_walks_but_never_answers_twice() {
        for answering in [Keysym::Return, Keysym::KP_Enter, Keysym::Escape] {
            let key = Key::from_keysym(answering.raw()).expect("a key a window knows");
            assert!(!key.repeats_while_held(), "{key:?} answered again");
        }
        for walking in [
            Keysym::Up,
            Keysym::Down,
            Keysym::Page_Down,
            Keysym::BackSpace,
            Keysym::Delete,
            Keysym::Tab,
        ] {
            let key = Key::from_keysym(walking.raw()).expect("a key a window knows");
            assert!(key.repeats_while_held(), "{key:?} stopped repeating");
        }
        assert!(Key::Character.repeats_while_held());
    }

    #[test]
    fn a_test_window_presses_every_key_with_a_keysym_that_reads_back_as_it() {
        // Verifies Key::keysym round-trips through from_keysym for every key (including Menu),
        // replacing brittle per-window keysym tables in test windows.
        let mut seen = 0;
        for keysym in 0xfe00..=0xffff {
            let Some(key) = Key::from_keysym(keysym) else {
                continue;
            };
            seen += 1;
            assert_eq!(
                Key::from_keysym(key.keysym(None)),
                Some(key),
                "keysym {keysym:#x}"
            );
        }
        assert!(seen > 16, "only {seen} keysyms read as keys");
        assert_eq!(Key::Menu.keysym(None), Keysym::Menu.raw());
        assert_eq!(Key::Character.keysym(Some("ü")), Keysym::udiaeresis.raw());
        assert_eq!(Key::Character.keysym(Some("B")), Keysym::B.raw());
        assert_eq!(Key::Character.keysym(Some("文")), 0x0100_6587);
        assert_eq!(Key::Character.keysym(None), Keysym::NoSymbol.raw());
    }
}
