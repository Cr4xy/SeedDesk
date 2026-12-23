//! Implements Ctrl+Shift+U Unicode entry directly (no toolkit IM): buffers up to 6 hex digits until
//! Enter/Space so the prefix never reaches the PTY as Ctrl+U line-discard. Digits past the 6th mark
//! it overlong (committing nothing), and Backspace removes the last kept digit and clears the
//! overlong flag.

use crate::keys::{Key, Modifiers};

const MAXIMUM_HEX_DIGITS: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Unhandled,
    Consumed,
    Commit(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnicodeInput {
    digits: Option<String>,
    /// A digit was typed past [`MAXIMUM_HEX_DIGITS`] since the last edit.
    invalid: bool,
}

impl UnicodeInput {
    pub fn key(&mut self, key: Key, modifiers: Modifiers, typed: Option<&str>) -> Outcome {
        if starts_sequence(key, modifiers, typed) {
            self.digits = Some(String::new());
            self.invalid = false;
            return Outcome::Consumed;
        }

        let Some(digits) = self.digits.as_mut() else {
            return Outcome::Unhandled;
        };

        match key {
            Key::Escape => {
                self.cancel();
                Outcome::Consumed
            }
            Key::Backspace if unmodified(modifiers) => {
                if digits.pop().is_none() {
                    self.cancel();
                } else {
                    // Editing the digits corrects an overlong entry: what is
                    // kept is what commits.
                    self.invalid = false;
                }
                Outcome::Consumed
            }
            Key::Enter | Key::KeypadEnter if unmodified(modifiers) => self.commit(),
            Key::Character if unmodified(modifiers) && typed == Some(" ") => self.commit(),
            Key::Character if hexadecimal(modifiers, typed).is_some() => {
                let digit = hexadecimal(modifiers, typed).expect("the guard found one digit");
                if digits.len() < MAXIMUM_HEX_DIGITS {
                    digits.push(digit);
                } else {
                    self.invalid = true;
                }
                Outcome::Consumed
            }
            _ => {
                self.cancel();
                Outcome::Unhandled
            }
        }
    }

    #[must_use]
    pub fn composing(&self) -> bool {
        self.digits.is_some()
    }

    /// Visible preedit string shown at the cursor while composing hex digits
    /// (`u` followed by the kept digits), or `None` when not composing.
    #[must_use]
    pub fn preedit(&self) -> Option<String> {
        self.digits.as_ref().map(|digits| format!("u{digits}"))
    }

    pub fn cancel(&mut self) {
        self.digits = None;
        self.invalid = false;
    }

    fn commit(&mut self) -> Outcome {
        let digits = self.digits.take().unwrap_or_default();
        let invalid = std::mem::take(&mut self.invalid);
        if invalid || digits.is_empty() {
            return Outcome::Consumed;
        }
        u32::from_str_radix(&digits, 16)
            .ok()
            .and_then(char::from_u32)
            .map(|character| Outcome::Commit(character.to_string()))
            .unwrap_or(Outcome::Consumed)
    }
}

fn starts_sequence(key: Key, modifiers: Modifiers, typed: Option<&str>) -> bool {
    key == Key::Character
        && modifiers.control
        && modifiers.shift
        && !modifiers.alt
        && !modifiers.logo
        && typed.is_some_and(|text| text.eq_ignore_ascii_case("u"))
}

fn unmodified(modifiers: Modifiers) -> bool {
    !modifiers.control && !modifiers.alt && !modifiers.logo && !modifiers.shift
}

fn hexadecimal(modifiers: Modifiers, typed: Option<&str>) -> Option<char> {
    if modifiers.control || modifiers.alt || modifiers.logo {
        return None;
    }
    let mut characters = typed?.chars();
    let digit = characters.next()?;
    (characters.next().is_none() && digit.is_ascii_hexdigit()).then_some(digit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain() -> Modifiers {
        Modifiers::default()
    }

    fn prefix() -> Modifiers {
        Modifiers {
            control: true,
            shift: true,
            ..Modifiers::default()
        }
    }

    fn compose(input: &mut UnicodeInput, digits: &str) -> Outcome {
        assert_eq!(
            input.key(Key::Character, prefix(), Some("u")),
            Outcome::Consumed
        );
        for digit in digits.chars() {
            assert_eq!(
                input.key(Key::Character, plain(), Some(&digit.to_string())),
                Outcome::Consumed
            );
        }
        input.key(Key::Enter, plain(), None)
    }

    #[test]
    fn the_linux_prefix_commits_one_utf8_scalar_instead_of_control_u() {
        let mut input = UnicodeInput::default();
        assert_eq!(compose(&mut input, "fc"), Outcome::Commit("ü".to_owned()));
        assert_eq!(
            compose(&mut input, "6771"),
            Outcome::Commit("東".to_owned())
        );
        assert_eq!(
            compose(&mut input, "4eac"),
            Outcome::Commit("京".to_owned())
        );
    }

    #[test]
    fn space_commits_and_backspace_edits_the_bounded_sequence() {
        let mut input = UnicodeInput::default();
        assert_eq!(input.preedit(), None);
        input.key(Key::Character, prefix(), Some("U"));
        assert_eq!(input.preedit().as_deref(), Some("u"));
        input.key(Key::Character, plain(), Some("2"));
        input.key(Key::Character, plain(), Some("0"));
        input.key(Key::Character, plain(), Some("1"));
        assert_eq!(input.preedit().as_deref(), Some("u201"));
        input.key(Key::Backspace, plain(), None);
        assert_eq!(input.preedit().as_deref(), Some("u20"));
        input.key(Key::Character, plain(), Some("3"));
        assert_eq!(input.preedit().as_deref(), Some("u203"));
        assert_eq!(
            input.key(Key::Character, plain(), Some(" ")),
            Outcome::Commit("ȃ".to_owned())
        );
        assert_eq!(input.preedit(), None);
    }

    #[test]
    fn escape_invalid_scalars_and_oversized_values_send_nothing() {
        let mut input = UnicodeInput::default();
        input.key(Key::Character, prefix(), Some("u"));
        assert_eq!(input.key(Key::Escape, plain(), None), Outcome::Consumed);
        assert_eq!(
            input.key(Key::Character, plain(), Some("x")),
            Outcome::Unhandled
        );
        assert_eq!(compose(&mut input, "d800"), Outcome::Consumed);
        assert_eq!(compose(&mut input, "110000"), Outcome::Consumed);
        assert_eq!(compose(&mut input, "1000000"), Outcome::Consumed);
    }

    #[test]
    fn backspace_corrects_an_overlong_entry_and_commits_what_remains() {
        let mut input = UnicodeInput::default();
        input.key(Key::Character, prefix(), Some("u"));
        for digit in ["1", "0", "0", "0", "0", "f", "0", "0"] {
            assert_eq!(
                input.key(Key::Character, plain(), Some(digit)),
                Outcome::Consumed
            );
        }
        // The last two digits were never kept. Backspace removes the last
        // kept one, as always, and the corrected entry commits.
        let mut overlong = input.clone();
        assert_eq!(overlong.key(Key::Enter, plain(), None), Outcome::Consumed);
        assert_eq!(input.key(Key::Backspace, plain(), None), Outcome::Consumed);
        let mut corrected = input.clone();
        assert_eq!(
            corrected.key(Key::Enter, plain(), None),
            Outcome::Commit("\u{10000}".to_owned())
        );
        assert_eq!(
            input.key(Key::Character, plain(), Some("e")),
            Outcome::Consumed
        );
        assert_eq!(
            input.key(Key::Enter, plain(), None),
            Outcome::Commit("\u{10000e}".to_owned())
        );
    }

    #[test]
    fn an_uncorrected_overlong_entry_commits_nothing_and_a_new_prefix_starts_clean() {
        let mut input = UnicodeInput::default();
        assert_eq!(compose(&mut input, "0000041"), Outcome::Consumed);
        assert_eq!(
            input.key(Key::Character, plain(), Some("x")),
            Outcome::Unhandled
        );
        assert_eq!(compose(&mut input, "41"), Outcome::Commit("A".to_owned()));
    }

    #[test]
    fn an_unrelated_shortcut_cancels_composition_and_keeps_its_key() {
        let mut input = UnicodeInput::default();
        input.key(Key::Character, prefix(), Some("u"));
        assert_eq!(
            input.key(Key::Character, prefix(), Some("c")),
            Outcome::Unhandled
        );
        assert_eq!(input.key(Key::Enter, plain(), None), Outcome::Unhandled);
    }
}
