//! Reel syntax for Video Editor, an explicit exception to the rule against naming asset-repository
//! apps in SeedDesk.
//! Highlights only lexical form, not library names, so film colours stay stable as the library
//! grows.

use std::ops::Range;

use crate::highlight::{block_comment_end, is_name_start, name_end, number_end, Carry, Token};

type Pieces = Vec<(Range<usize>, Token)>;

/// The language's own words, sorted.
const KEYWORDS: &[&str] = &[
    "and", "during", "else", "film", "fn", "for", "format", "if", "in", "knob", "let", "not", "or",
    "scene",
];

/// Values written as a name: the truths, and the moment and the frame being
/// drawn, whose names no `let` may take. Sorted.
const VALUES: &[&str] = &[
    "aspect", "duration", "false", "film_t", "h", "p", "t", "true", "w",
];

/// The coloured pieces of one line, pushed onto `pieces`, and what the line
/// leaves open. Text ends on its line, so only a comment can stay open.
pub fn line(line: &str, carry: Carry, pieces: &mut Pieces) -> Carry {
    let bytes = line.as_bytes();
    let mut at = 0;
    if let Carry::BlockComment(depth) = carry {
        let (end, open) = block_comment_end(bytes, 0, depth);
        pieces.push((0..end, Token::Comment));
        if open > 0 {
            return Carry::BlockComment(open);
        }
        at = end;
    }
    // For each text whose `{…}` is being read, the braces open within it.
    let mut interpolations: Vec<usize> = Vec::new();
    while at < bytes.len() {
        let byte = bytes[at];
        let next = bytes.get(at + 1).copied();
        match byte {
            b'/' if next == Some(b'/') => {
                pieces.push((at..bytes.len(), Token::Comment));
                break;
            }
            b'/' if next == Some(b'*') => {
                let (end, open) = block_comment_end(bytes, at + 2, 1);
                pieces.push((at..end, Token::Comment));
                if open > 0 {
                    return Carry::BlockComment(open);
                }
                at = end;
            }
            b'"' => at = text(bytes, at, at + 1, &mut interpolations, pieces),
            b'}' if interpolations.last() == Some(&0) => {
                interpolations.pop();
                pieces.push((at..at + 1, Token::Punctuation));
                at = text(bytes, at + 1, at + 1, &mut interpolations, pieces);
            }
            b'{' | b'}' | b'[' | b']' | b',' | b';' => {
                if let Some(depth) = interpolations.last_mut() {
                    match byte {
                        b'{' => *depth += 1,
                        b'}' => *depth -= 1,
                        _ => {}
                    }
                }
                pieces.push((at..at + 1, Token::Punctuation));
                at += 1;
            }
            b'#' => {
                let end = name_end(bytes, at + 1);
                if is_colour(&bytes[at + 1..end]) {
                    pieces.push((at..end, Token::Literal));
                }
                at = end;
            }
            // Both dots of a range, so that `0..5` holds no `.5`.
            b'.' if next == Some(b'.') => at += 2,
            b'0'..=b'9' => at = number(bytes, at, at, pieces),
            b'.' if next.is_some_and(|byte| byte.is_ascii_digit()) => {
                at = number(bytes, at, at + 1, pieces);
            }
            _ if is_name_start(byte) => {
                let end = name_end(bytes, at);
                if let Some(token) = word(line, at..end) {
                    pieces.push((at..end, token));
                }
                at = end;
            }
            _ => at += 1,
        }
    }
    Carry::Nothing
}

/// Text whose colour starts at `start` and whose letters are read from
/// `from`: up to its closing quote, or to just past the `{` of an expression
/// in it, which is then the innermost of `interpolations`.
fn text(
    bytes: &[u8],
    start: usize,
    from: usize,
    interpolations: &mut Vec<usize>,
    pieces: &mut Pieces,
) -> usize {
    let mut at = from;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => {
                pieces.push((start..at + 1, Token::String));
                return at + 1;
            }
            b'{' => {
                pieces.push((start..at, Token::String));
                pieces.push((at..at + 1, Token::Punctuation));
                interpolations.push(0);
                return at + 1;
            }
            _ => at += 1,
        }
    }
    pieces.push((start..bytes.len(), Token::String));
    bytes.len()
}

/// A number starting at `start`, its first digit at `digit`, with its unit:
/// `2.5s`, `40%w`, `50%`, `1920x1080`.
fn number(bytes: &[u8], start: usize, digit: usize, pieces: &mut Pieces) -> usize {
    let mut end = number_end(bytes, digit);
    if bytes.get(end) == Some(&b'%') {
        end = name_end(bytes, end + 1);
    }
    pieces.push((start..end, Token::Number));
    end
}

fn is_colour(digits: &[u8]) -> bool {
    matches!(digits.len(), 3 | 4 | 6 | 8) && digits.iter().all(u8::is_ascii_hexdigit)
}

fn word(line: &str, range: Range<usize>) -> Option<Token> {
    let name = &line[range.clone()];
    let before = &line[..range.start];
    let after = &line[range.end..];
    let called = after.starts_with('(');
    // `.during(…)` is a method and `tip.w` a part, whatever they are named.
    if before.ends_with('.') && !before.ends_with("..") {
        return called.then_some(Token::Function);
    }
    if KEYWORDS.binary_search(&name).is_ok() {
        return Some(Token::Keyword);
    }
    // The argument of a call, a parameter's default or a film's field.
    if after.trim_start_matches([' ', '\t']).starts_with(':') {
        return Some(Token::Key);
    }
    if called || (name == "group" && after.trim_start_matches([' ', '\t']).starts_with('{')) {
        return Some(Token::Function);
    }
    VALUES
        .binary_search(&name)
        .is_ok()
        .then_some(Token::Literal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlight::Syntax;
    use crate::test_support::{highlight_of, highlight_pieces};

    fn pieces(text: &str, carry: Carry) -> (Vec<(&str, Token)>, Carry) {
        highlight_pieces(Syntax::Reel, text, carry)
    }

    /// What `line` holds, without the punctuation.
    fn of(text: &str) -> Vec<(&str, Token)> {
        highlight_of(Syntax::Reel, text)
    }

    #[test]
    fn the_word_lists_are_sorted_so_a_word_is_found_in_them() {
        assert!(KEYWORDS.is_sorted());
        assert!(VALUES.is_sorted());
    }

    #[test]
    fn declarations_are_coloured() {
        use Token::{Comment, Function, Key, Keyword, Literal, Number};
        assert_eq!(
            of("film { size: 1920x1080, rate: 29.97fps, background: #05060f } // c"),
            [
                ("film", Keyword),
                ("size", Key),
                ("1920x1080", Number),
                ("rate", Key),
                ("29.97fps", Number),
                ("background", Key),
                ("#05060f", Literal),
                ("// c", Comment),
            ]
        );
        assert_eq!(
            of("scene intro(4s, enter: dissolve(0.5s)) {"),
            [
                ("scene", Keyword),
                ("intro", Function),
                ("4s", Number),
                ("enter", Key),
                ("dissolve", Function),
                ("0.5s", Number),
            ]
        );
        assert_eq!(
            of("knob glow = .6 in 0...9"),
            [
                ("knob", Keyword),
                (".6", Number),
                ("in", Keyword),
                ("0", Number),
                (".9", Number),
            ]
        );
    }

    #[test]
    fn a_name_after_a_dot_is_a_method_or_a_part() {
        use Token::{Function, Key, Keyword, Literal, Number};
        assert_eq!(
            of("  .during(0s..duration).at(x: tip.w, y: 45%h)"),
            [
                ("during", Function),
                ("0s", Number),
                ("duration", Literal),
                ("at", Function),
                ("x", Key),
                ("y", Key),
                ("45%h", Number),
            ]
        );
        assert_eq!(
            of("during 50%..1 { group {"),
            [
                ("during", Keyword),
                ("50%", Number),
                ("1", Number),
                ("group", Function),
            ]
        );
    }

    #[test]
    fn only_a_colour_s_number_of_digits_is_a_colour() {
        use Token::Literal;
        assert_eq!(
            of("#fff #fffc #7c5cff #7c5cffcc"),
            [
                ("#fff", Literal),
                ("#fffc", Literal),
                ("#7c5cff", Literal),
                ("#7c5cffcc", Literal),
            ]
        );
        assert_eq!(of("#12345 #xyz #"), []);
    }

    #[test]
    fn an_expression_in_text_is_coloured_as_code() {
        use Token::{Function, Literal, Number, Punctuation, String};
        assert_eq!(
            pieces(r#""a {f({ 1 }, "b{t}")}\{\"" 2"#, Carry::Nothing).0,
            [
                ("\"a ", String),
                ("{", Punctuation),
                ("f", Function),
                ("{", Punctuation),
                ("1", Number),
                ("}", Punctuation),
                (",", Punctuation),
                ("\"b", String),
                ("{", Punctuation),
                ("t", Literal),
                ("}", Punctuation),
                ("\"", String),
                ("}", Punctuation),
                ("\\{\\\"\"", String),
                ("2", Number),
            ]
        );
        // Text never closed ends with its line.
        assert_eq!(
            pieces("\"a {t", Carry::Nothing),
            (
                vec![("\"a ", String), ("{", Punctuation), ("t", Literal)],
                Carry::Nothing
            )
        );
        assert_eq!(
            pieces("\"a \\", Carry::Nothing),
            (vec![("\"a \\", String)], Carry::Nothing)
        );
    }

    #[test]
    fn comments_nest_and_run_on() {
        use Token::{Comment, Keyword};
        let (_, open) = pieces("a /* b /* c */", Carry::Nothing);
        assert_eq!(open, Carry::BlockComment(1));
        assert_eq!(
            pieces("d */ let", open),
            (vec![("d */", Comment), ("let", Keyword)], Carry::Nothing)
        );
    }
}
