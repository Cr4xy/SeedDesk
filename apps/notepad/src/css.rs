//! Colours one line of CSS or SCSS. Whether a name is a property or part of a selector is told by
//! what its part of the line ends in, which is looked for once for every part, so a line is read
//! in one pass.

use std::ops::Range;

use crate::highlight::{is_name_byte, is_name_start, number_end, quoted_end, Carry, Token};

type Pieces = Vec<(Range<usize>, Token)>;

/// The words up to the next `;`, `{` or `}`, and which of them that is.
#[derive(Clone, Copy, Default)]
struct Part {
    end: usize,
    closes: Option<u8>,
}

impl Part {
    fn at(bytes: &[u8], from: usize) -> Self {
        let mut at = from;
        while at < bytes.len() {
            match bytes[at] {
                // `#{…}` stands for text and ends nothing.
                b'#' if bytes.get(at + 1) == Some(&b'{') => {
                    at = bytes[at..]
                        .iter()
                        .position(|byte| *byte == b'}')
                        .map_or(bytes.len(), |close| at + close + 1);
                }
                closes @ (b';' | b'{' | b'}') => {
                    return Self {
                        end: at,
                        closes: Some(closes),
                    }
                }
                _ => at += 1,
            }
        }
        Self {
            end: bytes.len(),
            closes: None,
        }
    }
}

fn name_end(bytes: &[u8], from: usize) -> usize {
    bytes[from..]
        .iter()
        .position(|byte| !is_name_byte(*byte) && *byte != b'-')
        .map_or(bytes.len(), |length| from + length)
}

/// Whether the name ending at `end` is a property given a value: `color: red`, and never the
/// `a:hover` of a selector.
fn is_property(bytes: &[u8], end: usize, part: Part) -> bool {
    let blank = bytes[end..]
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t'))
        .unwrap_or(bytes.len() - end);
    if bytes.get(end + blank) != Some(&b':') {
        return false;
    }
    match bytes.get(end + blank + 1) {
        None | Some(b' ' | b'\t' | b'\r') => true,
        Some(b':') => false,
        Some(next) => matches!(part.closes, Some(b';' | b'}')) || !is_name_start(*next),
    }
}

fn is_colour(name: &[u8]) -> bool {
    matches!(name.len(), 3 | 4 | 6 | 8) && name.iter().all(u8::is_ascii_hexdigit)
}

pub fn line(line: &str, carry: Carry, scss: bool, pieces: &mut Pieces) -> Carry {
    let bytes = line.as_bytes();
    let length = bytes.len();
    let comment_end = |from: usize| line[from..].find("*/").map(|index| from + index + 2);
    let mut at = 0;
    if matches!(carry, Carry::BlockComment(_)) {
        let end = comment_end(0);
        pieces.push((0..end.unwrap_or(length), Token::Comment));
        let Some(end) = end else {
            return carry;
        };
        at = end;
    }
    let mut part = Part::default();
    // Whether what is read is a property's value, or what follows an at-rule.
    let (mut value, mut rule) = (false, false);
    while at < length {
        if at >= part.end {
            part = Part::at(bytes, at);
        }
        let byte = bytes[at];
        let next = bytes.get(at + 1).copied();
        let before = at.checked_sub(1).map(|index| bytes[index]);
        let start = at;
        let token = match byte {
            b'/' if next == Some(b'*') => {
                let Some(end) = comment_end(at + 2) else {
                    pieces.push((at..length, Token::Comment));
                    return Carry::BlockComment(1);
                };
                at = end;
                Token::Comment
            }
            // `url(//host/…)` holds no comment, and is read whole below.
            b'/' if scss && next == Some(b'/') => {
                at = length;
                Token::Comment
            }
            b'"' | b'\'' => {
                at = quoted_end(bytes, at + 1, byte).0;
                Token::String
            }
            b'\\' => {
                at += 1 + line[at + 1..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
            b';' | b'{' | b'}' => {
                (value, rule) = (false, false);
                at += 1;
                Token::Punctuation
            }
            b',' => {
                at += 1;
                Token::Punctuation
            }
            b'#' if next == Some(b'{') => {
                at += 2;
                Token::Punctuation
            }
            b'#' => {
                at = name_end(bytes, at + 1);
                if is_colour(&bytes[start + 1..at]) && (value || part.closes != Some(b'{')) {
                    Token::Number
                } else if value || at == start + 1 {
                    continue;
                } else {
                    Token::Type
                }
            }
            b'@' => {
                at = name_end(bytes, at + 1);
                rule = true;
                Token::Keyword
            }
            b'$' if scss => {
                at = name_end(bytes, at + 1);
                if !value && is_property(bytes, at, part) {
                    value = true;
                    Token::Key
                } else {
                    Token::Annotation
                }
            }
            b'!' if next.is_some_and(is_name_start) => {
                at = name_end(bytes, at + 1);
                Token::Keyword
            }
            b'0'..=b'9' | b'.' if byte != b'.' || next.is_some_and(|n| n.is_ascii_digit()) => {
                at = number_end(bytes, at + usize::from(byte == b'.'));
                at += usize::from(bytes.get(at) == Some(&b'%'));
                Token::Number
            }
            b'.' if !value && !rule && next.is_some_and(|n| is_name_start(n) || n == b'-') => {
                at = name_end(bytes, at + 1);
                Token::Type
            }
            b':' if !value && !rule => {
                at += 1 + usize::from(next == Some(b':'));
                if !bytes.get(at).is_some_and(|n| is_name_start(*n)) {
                    continue;
                }
                at = name_end(bytes, at);
                Token::Annotation
            }
            _ if is_name_start(byte)
                || (byte == b'-' && next.is_some_and(|n| is_name_start(n) || n == b'-')) =>
            {
                at = name_end(bytes, at);
                let called = bytes.get(at) == Some(&b'(');
                if called && line[start..at].eq_ignore_ascii_case("url") {
                    pieces.push((start..at, Token::Function));
                    let open = at + 1;
                    at = line[open..].find(')').map_or(length, |index| open + index);
                    pieces.push((open..at, Token::String));
                    continue;
                }
                if called {
                    Token::Function
                } else if !value && is_property(bytes, at, part) {
                    value = true;
                    Token::Key
                } else if before == Some(b'[') {
                    Token::Key
                } else if !value && !rule && part.closes == Some(b'{') {
                    Token::Keyword
                } else {
                    continue;
                }
            }
            _ => {
                at += 1;
                continue;
            }
        };
        pieces.push((start..at, token));
    }
    Carry::Nothing
}

#[cfg(test)]
mod tests {
    use crate::highlight::{Carry, Syntax, Token};
    use crate::test_support::{highlight_of as of, highlight_pieces as pieces};
    use Token::{Annotation, Comment, Function, Key, Keyword, Number, String, Type};

    #[test]
    fn selectors_properties_and_values_are_told_apart() {
        assert_eq!(
            of(
                Syntax::Css,
                "a:hover, .card > #fff[type=\"x\"]::before { color: #fff; margin:-0.5em 10% }"
            ),
            [
                ("a", Keyword),
                (":hover", Annotation),
                (".card", Type),
                ("#fff", Type),
                ("type", Key),
                ("\"x\"", String),
                ("::before", Annotation),
                ("color", Key),
                ("#fff", Number),
                ("margin", Key),
                ("0.5em", Number),
                ("10%", Number),
            ]
        );
        assert_eq!(
            of(
                Syntax::Css,
                "@media (min-width: 40rem) and print { --gap:4px; }"
            ),
            [
                ("@media", Keyword),
                ("min-width", Key),
                ("40rem", Number),
                ("--gap", Key),
                ("4px", Number),
            ]
        );
        assert_eq!(
            of(
                Syntax::Css,
                "  background: url(https://a.example/x;y.png) rgb(1 2 3) !important;"
            ),
            [
                ("background", Key),
                ("url", Function),
                ("https://a.example/x;y.png", String),
                ("rgb", Function),
                ("1", Number),
                ("2", Number),
                ("3", Number),
                ("!important", Keyword),
            ]
        );
        assert_eq!(
            of(Syntax::Css, "a:hover,"),
            [(":hover", Annotation)],
            "a selector carried on below is not given a value"
        );
    }

    #[test]
    fn only_scss_has_comments_to_the_end_of_the_line_and_variables() {
        assert_eq!(
            of(Syntax::Scss, "$gap: 2px; // why"),
            [("$gap", Key), ("2px", Number), ("// why", Comment)]
        );
        assert_eq!(
            of(Syntax::Scss, "width: calc(100% - #{$gap});"),
            [
                ("width", Key),
                ("calc", Function),
                ("100%", Number),
                ("$gap", Annotation),
            ]
        );
        assert!(!of(Syntax::Css, "a { } // why")
            .iter()
            .any(|(_, token)| *token == Comment));
        assert_eq!(Syntax::Css.line_comment(), None);
        assert_eq!(Syntax::Scss.line_comment(), Some("//"));
    }

    #[test]
    fn a_comment_runs_on_to_later_lines() {
        let (_, open) = pieces(Syntax::Css, "a { /* one", Carry::Nothing);
        assert_eq!(open, Carry::BlockComment(1));
        assert_eq!(
            pieces(Syntax::Css, "two */ top: 0", open).0,
            [("two */", Comment), ("top", Key), ("0", Number)]
        );
    }
}
