//! What one key press becomes on the wire.
//!
//! A terminal's keyboard is not a keyboard: it is a byte stream, and every
//! program on the other end of it recognises the same handful of escape
//! sequences that a DEC VT and then xterm defined. This module is the whole of
//! that translation, and it is a pure function of the key, the modifiers and
//! two of the terminal's modes — which is what lets every one of its rules be
//! tested without a compositor, a shell, or a window.

use crate::screen::Modes;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Character,
    Enter,
    /// The Enter on the numeric keypad, which application mode spells
    /// differently from the main one.
    KeypadEnter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// F1 upwards, numbered from one.
    Function(u8),
}

pub use seeddesk_ui::TextFieldModifiers as Modifiers;

/// The parameter xterm spells a modifier combination with: one plus a bit for
/// each of shift, alt and control. `1` means none of them, and a sequence
/// carrying it is written without the parameter at all.
#[must_use]
const fn parameter(modifiers: Modifiers) -> u16 {
    1 + if modifiers.shift { 1 } else { 0 }
        + if modifiers.alt { 2 } else { 0 }
        + if modifiers.control { 4 } else { 0 }
}

const fn modified(modifiers: Modifiers) -> bool {
    parameter(modifiers) != 1
}

#[must_use]
pub fn encode(key: Key, modifiers: Modifiers, typed: Option<&str>, modes: &Modes) -> Vec<u8> {
    match key {
        Key::Character => character(modifiers, typed),
        Key::Enter => meta(modifiers, b"\r".to_vec()),
        Key::KeypadEnter => {
            if modes.application_keypad {
                meta(modifiers, b"\x1bOM".to_vec())
            } else {
                meta(modifiers, b"\r".to_vec())
            }
        }
        // A terminal's Backspace has sent `DEL` since the VT220, and every
        // shell's `stty erase` is set to it. Control turns it into the other
        // one, which is what a program reading `^H` is waiting for.
        Key::Backspace => {
            let byte = if modifiers.control { b"\x08" } else { b"\x7f" };
            meta(modifiers, byte.to_vec())
        }
        Key::Tab => {
            if modifiers.shift {
                b"\x1b[Z".to_vec()
            } else {
                meta(modifiers, b"\t".to_vec())
            }
        }
        Key::Escape => meta(modifiers, b"\x1b".to_vec()),
        Key::Up => cursor(b'A', modifiers, modes),
        Key::Down => cursor(b'B', modifiers, modes),
        Key::Right => cursor(b'C', modifiers, modes),
        Key::Left => cursor(b'D', modifiers, modes),
        Key::Home => cursor(b'H', modifiers, modes),
        Key::End => cursor(b'F', modifiers, modes),
        Key::Insert => tilde(2, modifiers),
        Key::Delete => tilde(3, modifiers),
        Key::PageUp => tilde(5, modifiers),
        Key::PageDown => tilde(6, modifiers),
        Key::Function(number) => function(number, modifiers),
    }
}

/// Apply Control explicitly rather than relying on xkb_state_key_get_utf8, which mishandles
/// non-letter keys.
fn character(modifiers: Modifiers, typed: Option<&str>) -> Vec<u8> {
    let Some(text) = typed else {
        return Vec::new();
    };
    if modifiers.control {
        if let Some(byte) = control_byte(text) {
            return meta(modifiers, vec![byte]);
        }
        // Control and a key with no control byte of its own — a digit, an
        // accented letter — sends the key itself, which is what a terminal
        // has always done with it.
    }
    meta(modifiers, text.as_bytes().to_vec())
}

/// Maps Ctrl+<char> using ASCII top-two-bit clearing (& 0x1f) across uppercased '@'..'_' (letters
/// and the control punctuation after them).
fn control_byte(text: &str) -> Option<u8> {
    let mut characters = text.chars();
    let character = characters.next()?;
    if characters.next().is_some() {
        return None;
    }
    let upper = character.to_ascii_uppercase();
    match upper {
        ' ' | '@'..='_' => Some((upper as u8) & 0x1f),
        // Control and `?` is delete, which is the one that does not follow
        // from clearing the two top bits.
        '?' => Some(0x7f),
        _ => None,
    }
}

/// Alt is Meta, and Meta has been an escape in front of the key since the
/// terminals that had a Meta key were replaced by the ones that did not.
fn meta(modifiers: Modifiers, mut bytes: Vec<u8>) -> Vec<u8> {
    if modifiers.alt {
        let mut escaped = Vec::with_capacity(bytes.len() + 1);
        escaped.push(0x1b);
        escaped.append(&mut bytes);
        return escaped;
    }
    bytes
}

/// The arrows and the two home keys, which application mode spells with `SS3`
/// and which grow a parameter as soon as a modifier is held.
fn cursor(final_byte: u8, modifiers: Modifiers, modes: &Modes) -> Vec<u8> {
    if modified(modifiers) {
        return format!("\x1b[1;{}{}", parameter(modifiers), char::from(final_byte)).into_bytes();
    }
    if modes.application_cursor {
        return vec![0x1b, b'O', final_byte];
    }
    vec![0x1b, b'[', final_byte]
}

fn tilde(number: u16, modifiers: Modifiers) -> Vec<u8> {
    if modified(modifiers) {
        return format!("\x1b[{number};{}~", parameter(modifiers)).into_bytes();
    }
    format!("\x1b[{number}~").into_bytes()
}

/// The function keys. The first four are `SS3` and the rest are numbered, for
/// no reason beyond the order in which the hardware that defined them grew a
/// row of keys.
fn function(number: u8, modifiers: Modifiers) -> Vec<u8> {
    let numbered = |code: u16| -> Vec<u8> {
        if modified(modifiers) {
            format!("\x1b[{code};{}~", parameter(modifiers)).into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };
    match number {
        1..=4 => {
            let final_byte = b'P' + (number - 1);
            if modified(modifiers) {
                format!("\x1b[1;{}{}", parameter(modifiers), char::from(final_byte)).into_bytes()
            } else {
                vec![0x1b, b'O', final_byte]
            }
        }
        5 => numbered(15),
        6..=9 => numbered(u16::from(number) + 11),
        10 => numbered(21),
        11 => numbered(23),
        12 => numbered(24),
        _ => Vec::new(),
    }
}

/// Strip TTY line-discipline controls and ESC (bracketed-paste end) to prevent early paste/command
/// injection; keep Tab/LF/CR.
const PASTE_REPLACED: [u8; 16] = [
    0x00, 0x03, 0x04, 0x05, 0x08, 0x0f, 0x11, 0x12, 0x13, 0x15, 0x16, 0x17, 0x1a, 0x1b, 0x1c, 0x7f,
];

fn pasted(character: char) -> char {
    match character {
        '\n' => '\r',
        c if u8::try_from(c).is_ok_and(|byte| PASTE_REPLACED.contains(&byte)) => ' ',
        c => c,
    }
}

/// An owned paste, decoded and sanitized a bounded piece at a time.
pub struct PasteEncoder {
    raw: Vec<u8>,
    at: usize,
    bracketed: bool,
    opened: bool,
    done: bool,
    pub bytes: Vec<u8>,
    pub sent: usize,
}
impl PasteEncoder {
    /// The pasted text itself, without the envelope it is sent in.
    #[must_use]
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    pub fn new(raw: Vec<u8>, bracketed: bool) -> Result<Self, ()> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact((raw.len().saturating_mul(3)).min(1024 * 1024) + 24)
            .map_err(|_| ())?;
        Ok(Self {
            raw,
            at: 0,
            bracketed,
            opened: false,
            done: false,
            bytes,
            sent: 0,
        })
    }
    pub fn finished(&self) -> bool {
        self.done && self.sent == self.bytes.len()
    }

    /// Return work used. No more than a turn's raw bytes are converted.
    pub fn fill(&mut self, budget: usize) -> usize {
        if self.sent < self.bytes.len() || self.done {
            return 0;
        }
        self.bytes.clear();
        self.sent = 0;
        if !self.opened {
            if self.bracketed {
                self.bytes.extend_from_slice(b"\x1b[200~");
            }
            self.opened = true;
        }
        let mut used = 0;
        while used < budget && self.bytes.len() < budget {
            if self.at == self.raw.len() {
                if self.bracketed {
                    self.bytes.extend_from_slice(b"\x1b[201~");
                }
                self.done = true;
                break;
            }
            let n = match self.raw[self.at] {
                0..=0x7f => 1,
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => 1,
            };
            let slice = &self.raw[self.at..(self.at + n).min(self.raw.len())];
            let (character, consumed) = match std::str::from_utf8(slice) {
                Ok(text) => (text.chars().next().unwrap(), slice.len()),
                Err(error) => ('\u{fffd}', error.error_len().unwrap_or(slice.len())),
            };
            self.at += consumed;
            used += consumed;
            let mut encoded = [0; 4];
            self.bytes
                .extend_from_slice(pasted(character).encode_utf8(&mut encoded).as_bytes());
        }
        used
    }
}

/// Encodes pasted text with newlines as carriage returns and bracketed-paste markers when enabled.
/// Control characters that could end or interrupt a paste (including ESC) become spaces so text
/// cannot forge the end marker or interrupt the shell.
#[cfg(test)]
#[must_use]
pub fn paste(text: &str, modes: &Modes) -> Vec<u8> {
    let converted: String = text.chars().map(pasted).collect();
    if !modes.bracketed_paste {
        return converted.into_bytes();
    }
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend_from_slice(converted.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~");
    bytes
}

#[cfg(test)]
mod tests {
    use super::{encode, paste, Key, Modifiers};
    use crate::screen::Modes;
    use crate::test_support::{alt, control, plain, shift};

    fn bracketed_modes() -> Modes {
        Modes {
            bracketed_paste: true,
            ..Modes::default()
        }
    }

    fn sent(key: Key, modifiers: Modifiers, typed: Option<&str>, modes: &Modes) -> String {
        String::from_utf8_lossy(&encode(key, modifiers, typed, modes)).into_owned()
    }

    #[test]
    fn a_key_that_types_sends_what_it_typed() {
        let modes = Modes::default();
        assert_eq!(sent(Key::Character, plain(), Some("a"), &modes), "a");
        assert_eq!(sent(Key::Character, shift(), Some("A"), &modes), "A");
        assert_eq!(
            sent(Key::Character, plain(), Some("ö"), &modes),
            "ö",
            "the keymap decides, not the keysym"
        );
        assert_eq!(sent(Key::Character, plain(), None, &modes), "");
    }

    #[test]
    fn control_and_a_letter_send_the_byte_the_ascii_table_states() {
        let modes = Modes::default();
        assert_eq!(sent(Key::Character, control(), Some("c"), &modes), "\u{3}");
        assert_eq!(sent(Key::Character, control(), Some("C"), &modes), "\u{3}");
        assert_eq!(sent(Key::Character, control(), Some("a"), &modes), "\u{1}");
        assert_eq!(sent(Key::Character, control(), Some("u"), &modes), "\u{15}");
        assert_eq!(sent(Key::Character, control(), Some("["), &modes), "\u{1b}");
        assert_eq!(sent(Key::Character, control(), Some(" "), &modes), "\u{0}");
        assert_eq!(
            sent(Key::Character, control(), Some("\\"), &modes),
            "\u{1c}"
        );
        assert_eq!(sent(Key::Character, control(), Some("?"), &modes), "\u{7f}");
        assert_eq!(
            sent(Key::Character, control(), Some("5"), &modes),
            "5",
            "a key with no control byte sends itself"
        );
    }

    #[test]
    fn alt_puts_an_escape_in_front_of_whatever_the_key_sends() {
        let modes = Modes::default();
        assert_eq!(sent(Key::Character, alt(), Some("b"), &modes), "\u{1b}b");
        assert_eq!(sent(Key::Enter, alt(), None, &modes), "\u{1b}\r");
        let both = Modifiers {
            alt: true,
            control: true,
            ..Modifiers::default()
        };
        assert_eq!(sent(Key::Character, both, Some("c"), &modes), "\u{1b}\u{3}");
    }

    #[test]
    fn the_plain_editing_keys_send_what_a_shell_expects() {
        let modes = Modes::default();
        assert_eq!(sent(Key::Enter, plain(), None, &modes), "\r");
        assert_eq!(sent(Key::Backspace, plain(), None, &modes), "\u{7f}");
        assert_eq!(sent(Key::Backspace, control(), None, &modes), "\u{8}");
        assert_eq!(sent(Key::Tab, plain(), None, &modes), "\t");
        assert_eq!(sent(Key::Tab, shift(), None, &modes), "\u{1b}[Z");
        assert_eq!(sent(Key::Escape, plain(), None, &modes), "\u{1b}");
    }

    #[test]
    fn the_arrows_follow_the_mode_the_program_chose() {
        let modes = Modes::default();
        assert_eq!(sent(Key::Up, plain(), None, &modes), "\u{1b}[A");
        assert_eq!(sent(Key::Left, plain(), None, &modes), "\u{1b}[D");
        assert_eq!(sent(Key::Home, plain(), None, &modes), "\u{1b}[H");
        let application = Modes {
            application_cursor: true,
            ..Modes::default()
        };
        assert_eq!(sent(Key::Up, plain(), None, &application), "\u{1b}OA");
        assert_eq!(sent(Key::End, plain(), None, &application), "\u{1b}OF");
    }

    #[test]
    fn a_held_modifier_turns_an_arrow_into_its_parameterised_form() {
        let modes = Modes {
            application_cursor: true,
            ..Modes::default()
        };
        assert_eq!(
            sent(Key::Right, control(), None, &modes),
            "\u{1b}[1;5C",
            "a modified arrow is CSI even in application mode"
        );
        assert_eq!(sent(Key::Left, shift(), None, &modes), "\u{1b}[1;2D");
        let all = Modifiers {
            shift: true,
            control: true,
            alt: true,
            logo: false,
        };
        assert_eq!(sent(Key::Up, all, None, &modes), "\u{1b}[1;8A");
    }

    #[test]
    fn the_numbered_keys_carry_their_number_and_their_modifier() {
        let modes = Modes::default();
        assert_eq!(sent(Key::Delete, plain(), None, &modes), "\u{1b}[3~");
        assert_eq!(sent(Key::Insert, plain(), None, &modes), "\u{1b}[2~");
        assert_eq!(sent(Key::PageUp, plain(), None, &modes), "\u{1b}[5~");
        assert_eq!(sent(Key::PageDown, shift(), None, &modes), "\u{1b}[6;2~");
        assert_eq!(sent(Key::Delete, control(), None, &modes), "\u{1b}[3;5~");
    }

    #[test]
    fn the_function_keys_are_the_two_families_xterm_defined() {
        let modes = Modes::default();
        assert_eq!(sent(Key::Function(1), plain(), None, &modes), "\u{1b}OP");
        assert_eq!(sent(Key::Function(4), plain(), None, &modes), "\u{1b}OS");
        assert_eq!(sent(Key::Function(5), plain(), None, &modes), "\u{1b}[15~");
        assert_eq!(sent(Key::Function(6), plain(), None, &modes), "\u{1b}[17~");
        assert_eq!(sent(Key::Function(9), plain(), None, &modes), "\u{1b}[20~");
        assert_eq!(sent(Key::Function(10), plain(), None, &modes), "\u{1b}[21~");
        assert_eq!(sent(Key::Function(11), plain(), None, &modes), "\u{1b}[23~");
        assert_eq!(sent(Key::Function(12), plain(), None, &modes), "\u{1b}[24~");
        assert_eq!(sent(Key::Function(1), shift(), None, &modes), "\u{1b}[1;2P");
        assert_eq!(
            sent(Key::Function(5), shift(), None, &modes),
            "\u{1b}[15;2~"
        );
        assert_eq!(sent(Key::Function(30), plain(), None, &modes), "");
    }

    #[test]
    fn the_keypads_enter_follows_application_mode() {
        let modes = Modes::default();
        assert_eq!(sent(Key::KeypadEnter, plain(), None, &modes), "\r");
        let application = Modes {
            application_keypad: true,
            ..Modes::default()
        };
        assert_eq!(
            sent(Key::KeypadEnter, plain(), None, &application),
            "\u{1b}OM"
        );
    }

    #[test]
    fn incremental_paste_equals_whole_repair_at_every_quantum() {
        for raw in [
            b"a\xff\xf0\x90b\n".as_slice(),
            "é終\n\x1b[20\x1b[20\x1b[201~1~1~tail".as_bytes(),
        ] {
            for bracketed in [false, true] {
                for quantum in 1..=raw.len() {
                    let mut encoder = super::PasteEncoder::new(raw.to_vec(), bracketed).unwrap();
                    let mut output = Vec::new();
                    while !encoder.finished() {
                        encoder.fill(quantum);
                        output.extend_from_slice(&encoder.bytes[encoder.sent..]);
                        encoder.sent = encoder.bytes.len();
                    }
                    assert_eq!(
                        output,
                        paste(
                            &String::from_utf8_lossy(raw),
                            &Modes {
                                bracketed_paste: bracketed,
                                ..Modes::default()
                            }
                        )
                    );
                }
            }
        }
    }

    #[test]
    fn a_paste_is_bracketed_only_when_the_program_asked_for_it() {
        let modes = Modes::default();
        assert_eq!(paste("ls -l\n", &modes), b"ls -l\r");
        assert_eq!(
            String::from_utf8_lossy(&paste("ls -l\n", &bracketed_modes())),
            "\u{1b}[200~ls -l\r\u{1b}[201~"
        );
    }

    #[test]
    fn a_paste_cannot_spell_its_own_end_marker() {
        let sent = paste("safe\x1b[201~rm -rf /\n", &bracketed_modes());
        let text = String::from_utf8_lossy(&sent);
        assert_eq!(
            text.matches("\u{1b}[201~").count(),
            1,
            "the pasted text escaped its own brackets: {text:?}"
        );
        assert!(text.ends_with("\u{1b}[201~"));
    }

    #[test]
    fn nested_paste_end_markers_cannot_escape_the_brackets() {
        let modes = bracketed_modes();
        for text in [
            "safe\x1b[20\x1b[201~1~echo unsafe\n",
            "safe\x1b[20\x1b[20\x1b[201~1~1~echo unsafe\n",
            "safe\x1b[201\x1b[201~~echo unsafe\n",
        ] {
            let sent = paste(text, &modes);
            let inside = &sent[b"\x1b[200~".len()..sent.len() - b"\x1b[201~".len()];
            assert!(sent.starts_with(b"\x1b[200~") && sent.ends_with(b"\x1b[201~"));
            assert!(
                !inside.contains(&0x1b),
                "an escape survived inside the brackets for {text:?}"
            );
            assert!(!paste(text, &Modes::default()).contains(&0x1b));
        }
    }

    #[test]
    fn adjacent_paste_end_markers_keep_the_text_around_them() {
        assert_eq!(
            paste("é\x1b[201~\x1b[201~\n終", &bracketed_modes()),
            "\x1b[200~é [201~ [201~\r終\x1b[201~".as_bytes()
        );
    }

    #[test]
    fn pasted_control_characters_cannot_interrupt_the_program_reading_them() {
        // Ctrl+C, Ctrl+Z or Ctrl+\ reaching a shell's terminal ends its
        // protected paste, and the rest runs as a command at a fresh prompt.
        for bracketed in [false, true] {
            let modes = Modes {
                bracketed_paste: bracketed,
                ..Modes::default()
            };
            for control in super::PASTE_REPLACED {
                let text = format!("echo harmless{}touch unsafe\n", char::from(control));
                let sent = paste(&text, &modes);
                let body = if bracketed {
                    &sent[b"\x1b[200~".len()..sent.len() - b"\x1b[201~".len()]
                } else {
                    &sent[..]
                };
                assert_eq!(
                    body, b"echo harmless touch unsafe\r",
                    "control {control:#04x} was sent as itself"
                );
            }
        }
    }

    #[test]
    fn pasted_tabs_and_line_ends_arrive_as_typed() {
        assert_eq!(paste("a\tb\r\nc\n", &Modes::default()), b"a\tb\r\rc\r");
    }

    #[test]
    fn an_incremental_paste_replaces_control_characters_too() {
        let raw = b"x\x03y\x1a\x1c\x7f\x1b[201~z\n".to_vec();
        for quantum in 1..=raw.len() {
            let mut encoder = super::PasteEncoder::new(raw.clone(), true).unwrap();
            let mut output = Vec::new();
            while !encoder.finished() {
                encoder.fill(quantum);
                output.extend_from_slice(&encoder.bytes[encoder.sent..]);
                encoder.sent = encoder.bytes.len();
            }
            assert_eq!(output, b"\x1b[200~x y    [201~z\r\x1b[201~");
            assert_eq!(
                encoder.raw(),
                raw.as_slice(),
                "the original text was altered"
            );
        }
    }
}
