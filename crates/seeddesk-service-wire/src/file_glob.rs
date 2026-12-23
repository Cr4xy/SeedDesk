//! The filename-glob grammar of portal filters and of the MIME database: `*`, `?`, bracket classes,
//! ranges, negation, and backslash escapes, matched without allocating or recursing.

/// Whether `text` as a whole fits the pattern. Only the last star ever takes
/// more: what an earlier one could take, the later one can take as well.
pub(crate) fn matches(tokens: &[Token], text: &[u8]) -> bool {
    let (mut token, mut at) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while at < text.len() {
        match tokens.get(token) {
            Some(Token::Star) => {
                star = Some((token, at));
                token += 1;
            }
            Some(one) if one.matches(text[at]) => {
                token += 1;
                at += 1;
            }
            _ => {
                let Some((from, taken)) = star else {
                    return false;
                };
                star = Some((from, taken + 1));
                token = from + 1;
                at = taken + 1;
            }
        }
    }
    tokens[token..]
        .iter()
        .all(|token| matches!(token, Token::Star))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Token {
    Star,
    Any,
    Literal(u8),
    Class {
        inverted: bool,
        ranges: Vec<(u8, u8)>,
    },
}

impl Token {
    fn matches(&self, byte: u8) -> bool {
        match self {
            Self::Star => true,
            Self::Any => true,
            Self::Literal(literal) => *literal == byte,
            Self::Class { inverted, ranges } => {
                let contained = ranges
                    .iter()
                    .any(|(first, last)| (*first..=*last).contains(&byte));
                contained != *inverted
            }
        }
    }
}

pub(crate) fn tokens(pattern: &[u8]) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < pattern.len() {
        match pattern[index] {
            b'*' => {
                if !matches!(tokens.last(), Some(Token::Star)) {
                    tokens.push(Token::Star);
                }
                index += 1;
            }
            b'?' => {
                tokens.push(Token::Any);
                index += 1;
            }
            b'\\' if index + 1 < pattern.len() => {
                tokens.push(Token::Literal(pattern[index + 1]));
                index += 2;
            }
            b'[' => {
                if let Some((token, consumed)) = bracket_token(&pattern[index + 1..]) {
                    tokens.push(token);
                    index += consumed + 1;
                } else {
                    tokens.push(Token::Literal(b'['));
                    index += 1;
                }
            }
            literal => {
                tokens.push(Token::Literal(literal));
                index += 1;
            }
        }
    }
    tokens
}

fn bracket_token(rest: &[u8]) -> Option<(Token, usize)> {
    let close = rest.iter().position(|byte| *byte == b']')?;
    if close == 0 {
        return None;
    }
    let body = &rest[..close];
    let (inverted, body) = match body.first() {
        Some(b'!' | b'^') => (true, &body[1..]),
        _ => (false, body),
    };
    if body.is_empty() {
        return None;
    }
    let mut ranges = Vec::new();
    let mut index = 0;
    while index < body.len() {
        if index + 2 < body.len() && body[index + 1] == b'-' {
            let first = body[index];
            let last = body[index + 2];
            ranges.push((first.min(last), first.max(last)));
            index += 3;
        } else {
            ranges.push((body[index], body[index]));
            index += 1;
        }
    }
    Some((Token::Class { inverted, ranges }, close + 1))
}

/// The one ending every name fitting `pattern` has, without its first dot and
/// lower-cased: `tar.gz` for `*.tar.gz`, and `png` for the `*.[pP][nN][gG]` a
/// toolkit writes to mean either case.
pub(crate) fn ending(pattern: &str) -> Option<String> {
    let mut tokens = tokens(pattern.as_bytes()).into_iter();
    if tokens.next() != Some(Token::Star) || tokens.next() != Some(Token::Literal(b'.')) {
        return None;
    }
    let bytes = tokens
        .map(|token| match token {
            Token::Literal(byte) => Some(byte),
            Token::Class {
                inverted: false,
                ranges,
            } => {
                let letter = ranges.first()?.0.to_ascii_lowercase();
                ranges
                    .iter()
                    .all(|(first, last)| first == last && first.to_ascii_lowercase() == letter)
                    .then_some(letter)
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let ending = String::from_utf8(bytes).ok()?;
    let speakable = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|letter| letter.is_alphanumeric() || matches!(letter, '_' | '-' | '+'))
    };
    ending
        .split('.')
        .all(speakable)
        .then(|| ending.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::{ending, matches, tokens};

    #[test]
    fn globs_match_whole_names_without_losing_a_later_chance() {
        for (pattern, name, fits) in [
            ("*.tar.gz", "a.tar.tar.gz", true),
            ("*.tar.gz", "a.tar.gz.txt", false),
            ("a*b*c", "aXbXbYc", true),
            ("a*b*c", "aXbXbY", false),
            ("*", "", true),
            ("", "", true),
            ("", "a", false),
            ("?", "", false),
            ("**x**", "x", true),
            ("[!a-c]*", "d", true),
            ("[!a-c]*", "b", false),
            ("\\*.txt", "*.txt", true),
            ("\\*.txt", "a.txt", false),
            ("[", "[", true),
        ] {
            assert_eq!(
                matches(&tokens(pattern.as_bytes()), name.as_bytes()),
                fits,
                "{pattern} against {name}"
            );
        }
    }

    #[test]
    fn only_a_pattern_with_one_ending_has_one() {
        for (pattern, expected) in [
            ("*.png", Some("png")),
            ("*.PNG", Some("png")),
            ("*.tar.gz", Some("tar.gz")),
            ("*.[pP][nN][gG]", Some("png")),
            ("*.[tT][aA][rR].[gG][zZ]", Some("tar.gz")),
            ("*.ÄBC", Some("äbc")),
            ("*.jp[eg]", None),
            ("*.[0-9]", None),
            ("*.*", None),
            ("*", None),
            ("*.", None),
            ("*.a..b", None),
            ("readme.txt", None),
        ] {
            assert_eq!(ending(pattern).as_deref(), expected, "{pattern}");
        }
    }
}
