//! Fixed Unicode 17 list (`Bidi_Control`, `Default_Ignorable_Code_Point`, `Cf`, `Zl`, `Zp`,
//! excluding `char::is_control`) shared by File Explorer, desktop, and device services.
//! Ensures untrusted names render identically everywhere without invisible characters,
//! bidi-override spoofing, or hidden line breaks; `shorten` avoids splitting escapes.

use std::{borrow::Cow, fmt::Write};

/// Whether `character` is invisible, changes the direction of the text
/// around it or breaks its line, so a view of untrusted text should show it by name.
#[must_use]
pub const fn is_hidden(character: char) -> bool {
    matches!(
        character,
        // Bidi_Control.
        '\u{61C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            // Default_Ignorable_Code_Point.
            | '\u{AD}'
            | '\u{34F}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200D}'
            | '\u{2060}'..='\u{2065}'
            | '\u{206A}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
            // The remaining format characters (Cf).
            | '\u{600}'..='\u{605}'
            | '\u{6DD}'
            | '\u{70F}'
            | '\u{890}'..='\u{891}'
            | '\u{8E2}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            // The line separator, at which text layout breaks a row, and the
            // paragraph separator, after which the rest of a line has a
            // direction of its own.
            | '\u{2028}'..='\u{2029}'
    )
}

/// Render `text` on one line by writing every hidden (`is_hidden`) and control character as
/// `\u{...}`.
/// Prevents bidi overrides from reversing filenames (e.g. `cat-\u{202e}gnp.jar`), invisible
/// spoofing, and line breaks hiding trailing text.
#[must_use]
pub fn on_one_line(text: &str) -> Cow<'_, str> {
    let named = |character: char| character.is_control() || is_hidden(character);
    if !text.chars().any(named) {
        return Cow::Borrowed(text);
    }
    let mut shown = String::with_capacity(text.len() + 16);
    for character in text.chars() {
        if named(character) {
            write!(shown, "{}", character.escape_unicode()).expect("writing to a string");
        } else {
            shown.push(character);
        }
    }
    Cow::Owned(shown)
}

/// Return the longest prefix of `shown` within `max_chars` without splitting a `\u{…}` escape
/// (backslash, `u{`, 1–6 hex digits, `}`).
/// Literal `\u{…}` sequences in input follow the same atomic rule; the caller appends `…`.
#[must_use]
pub fn shorten(shown: &str, max_chars: usize) -> &str {
    let mut kept = 0;
    let mut end = 0;
    while end < shown.len() {
        let rest = &shown[end..];
        let (bytes, chars) = match named_piece(rest) {
            // A named character is ASCII throughout: one byte per character.
            Some(length) => (length, length),
            None => (rest.chars().next().map_or(1, char::len_utf8), 1),
        };
        if kept + chars > max_chars {
            break;
        }
        kept += chars;
        end += bytes;
    }
    &shown[..end]
}

fn named_piece(text: &str) -> Option<usize> {
    let digits = text.strip_prefix("\\u{")?;
    let count = digits
        .bytes()
        .take(7)
        .take_while(u8::is_ascii_hexdigit)
        .count();
    ((1..=6).contains(&count) && digits.as_bytes().get(count) == Some(&b'}')).then_some(count + 4)
}

#[cfg(test)]
mod tests {
    use super::{is_hidden, on_one_line, shorten};
    use std::borrow::Cow;

    #[test]
    fn a_name_is_shown_with_its_hidden_and_control_characters_named() {
        assert_eq!(
            on_one_line("cute-cat-\u{202E}gnp.jar"),
            "cute-cat-\\u{202e}gnp.jar"
        );
        assert_eq!(
            on_one_line("a\u{200B}b\nc\rd\te"),
            "a\\u{200b}b\\u{a}c\\u{d}d\\u{9}e"
        );
        assert_eq!(on_one_line("\u{E0041}"), "\\u{e0041}");
        assert_eq!(
            on_one_line("a\u{2029}ע.txt\u{2028}b"),
            "a\\u{2029}ע.txt\\u{2028}b"
        );
    }

    #[test]
    fn a_shortened_view_keeps_or_drops_each_named_character_whole() {
        assert_eq!(shorten("ab\\u{202e}cd", 5), "ab");
        assert_eq!(shorten("ab\\u{202e}cd", 10), "ab\\u{202e}");
        assert_eq!(shorten("ab\\u{202e}cd", 11), "ab\\u{202e}c");
        assert_eq!(shorten("שלום", 2), "של");
        assert_eq!(shorten("שלום", 4), "שלום");
        assert_eq!(shorten("ab\\u{202e}cd", 12), "ab\\u{202e}cd");
        assert_eq!(shorten("", 0), "");
        // A backslash that starts no named character is one character.
        assert_eq!(shorten("a\\u{x}b", 3), "a\\u");
        assert_eq!(shorten("a\\u{1234567}", 4), "a\\u{");
    }

    #[test]
    fn an_ordinary_name_is_shown_as_it_is() {
        for name in [
            "notes.txt",
            "Ünïcödé.pdf",
            "שלום.txt",
            "日本語",
            "a b\u{A0}c",
        ] {
            assert!(matches!(on_one_line(name), Cow::Borrowed(shown) if shown == name));
        }
    }

    #[test]
    fn direction_changes_and_invisible_characters_are_hidden() {
        for character in [
            '\u{202E}',  // right-to-left override
            '\u{2066}',  // left-to-right isolate
            '\u{200F}',  // right-to-left mark
            '\u{61C}',   // Arabic letter mark
            '\u{200B}',  // zero-width space
            '\u{200C}',  // zero-width non-joiner
            '\u{200D}',  // zero-width joiner
            '\u{2060}',  // word joiner
            '\u{2064}',  // invisible plus
            '\u{2065}',  // unassigned, yet default ignorable
            '\u{AD}',    // soft hyphen
            '\u{FEFF}',  // byte-order mark
            '\u{FE0F}',  // variation selector 16
            '\u{E0041}', // tag Latin capital letter A
            '\u{E01EF}', // variation selector 256
            '\u{E0FFF}', // the end of the default ignorable block
            '\u{3164}',  // Hangul filler
            '\u{FFF9}',  // interlinear annotation anchor
            '\u{600}',   // Arabic number sign
            '\u{13430}', // Egyptian hieroglyph vertical joiner
            '\u{2028}',  // line separator
            '\u{2029}',  // paragraph separator
        ] {
            assert!(is_hidden(character), "U+{:04X}", u32::from(character));
        }
    }

    #[test]
    fn letters_spaces_marks_and_symbols_are_shown_as_they_are() {
        for character in [
            'a',
            'é',
            'ß',
            'ж',
            'ע',
            'ع',
            '中',
            'ㅎ',
            ' ',
            '\u{A0}',
            '\u{301}',
            '😀',
            '€',
            '\u{FFFC}',
            '\u{FFFD}',
            '\u{1BCA4}',
            '\u{E1000}',
            '\u{606}',
        ] {
            assert!(!is_hidden(character), "U+{:04X}", u32::from(character));
        }
    }

    #[test]
    fn control_characters_are_left_to_char_is_control() {
        for character in ['\0', '\n', '\u{7F}', '\u{85}'] {
            assert!(!is_hidden(character));
        }
    }
}
