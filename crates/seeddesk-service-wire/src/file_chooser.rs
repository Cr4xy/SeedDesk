//! Renderer-independent file-chooser filter and save-name rules shared by desktop and repository
//! apps. Deliberately excludes directory access and path-grant authority, which each surface
//! enforces separately.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterRule {
    Glob(String),
    /// A media type, optionally with a wildcard subtype such as `image/*`.
    MimeType(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub label: String,
    rules: Vec<FilterRule>,
    /// Kept separate from rules because extensions match ASCII case-insensitively while portal
    /// globs are case-sensitive.
    extensions: Vec<String>,
}

impl Default for Filter {
    fn default() -> Self {
        Self::everything()
    }
}

impl Filter {
    #[must_use]
    pub fn everything() -> Self {
        Self {
            label: "All files".to_owned(),
            rules: Vec::new(),
            extensions: Vec::new(),
        }
    }

    /// A filter made from already validated portal rules.
    #[must_use]
    pub fn from_rules(label: impl Into<String>, rules: Vec<FilterRule>) -> Self {
        Self {
            label: label.into(),
            rules,
            extensions: Vec::new(),
        }
    }

    /// The extension-shaped form repository apps have historically used.
    #[must_use]
    pub fn named_extensions<I, S>(label: impl Into<String>, extensions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let extensions = extensions
            .into_iter()
            .map(|extension| extension.as_ref().trim_start_matches('.').to_lowercase())
            .filter(|extension| !extension.is_empty())
            .collect::<Vec<_>>();
        Self {
            label: label.into(),
            rules: Vec::new(),
            extensions,
        }
    }

    #[must_use]
    pub fn rules(&self) -> &[FilterRule] {
        &self.rules
    }

    #[must_use]
    pub fn offers_everything(&self) -> bool {
        self.rules.is_empty() && self.extensions.is_empty()
    }

    /// Whether `name` satisfies any rule. Directories are intentionally not
    /// represented here: every chooser always offers those for navigation.
    #[must_use]
    pub fn offers_name(&self, name: &[u8]) -> bool {
        self.offers_everything()
            || self.extensions.iter().any(|extension| {
                name.rsplit(|byte| *byte == b'.')
                    .next()
                    .filter(|ending| ending.len() != name.len())
                    .and_then(|ending| std::str::from_utf8(ending).ok())
                    .is_some_and(|ending| ending.to_lowercase() == *extension)
            })
            || self.rules.iter().any(|rule| match rule {
                FilterRule::Glob(pattern) => glob_matches(pattern.as_bytes(), name),
                FilterRule::MimeType(pattern) => mime_matches(pattern, mime_type_for_name(name)),
            })
    }

    /// The first unambiguous `*.extension` rule, used only as a friendly save
    /// suggestion. More expressive globs and MIME rules never invent a suffix.
    #[must_use]
    pub fn default_extension(&self) -> Option<&str> {
        self.extensions.first().map(String::as_str).or_else(|| {
            self.rules.iter().find_map(|rule| {
                let FilterRule::Glob(pattern) = rule else {
                    return None;
                };
                let extension = pattern.strip_prefix("*.")?;
                (!extension.is_empty()
                    && extension
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')))
                .then_some(extension)
            })
        })
    }

    #[must_use]
    pub fn without_its_ending<'a>(&self, name: &'a str) -> &'a str {
        let Some((stem, extension)) = name.rsplit_once('.') else {
            return name;
        };
        let is_offered = self
            .extensions
            .iter()
            .any(|offered| *offered == extension.to_lowercase())
            || self
                .rules
                .iter()
                .filter_map(|rule| match rule {
                    FilterRule::Glob(pattern) => pattern.strip_prefix("*."),
                    FilterRule::MimeType(_) => None,
                })
                .any(|offered| offered.eq_ignore_ascii_case(extension));
        if is_offered {
            stem
        } else {
            name
        }
    }

    /// Adds the filter's simple default suffix when the typed name matches no
    /// rule. This is a suggestion, not validation: a person may still type a
    /// name covered by a more expressive glob or MIME rule.
    #[must_use]
    pub fn ended_the_right_way(&self, name: &str) -> String {
        if name.is_empty() || self.offers_name(name.as_bytes()) {
            return name.to_owned();
        }
        self.default_extension().map_or_else(
            || name.to_owned(),
            |extension| format!("{}.{extension}", name.trim_end_matches('.')),
        )
    }
}

/// Conservative, content-independent media type for presentation filtering only (never authority).
/// Unknown names remain `application/octet-stream` and stay reachable via globs or the all-files
/// filter.
#[must_use]
pub fn mime_type_for_name(name: &[u8]) -> &'static str {
    let extension = name
        .rsplit(|byte| *byte == b'.')
        .next()
        .filter(|extension| extension.len() != name.len());
    let Some(extension) = extension else {
        return "application/octet-stream";
    };
    if extension.eq_ignore_ascii_case(b"txt")
        || extension.eq_ignore_ascii_case(b"md")
        || extension.eq_ignore_ascii_case(b"log")
    {
        "text/plain"
    } else if extension.eq_ignore_ascii_case(b"png") {
        "image/png"
    } else if extension.eq_ignore_ascii_case(b"jpg") || extension.eq_ignore_ascii_case(b"jpeg") {
        "image/jpeg"
    } else if extension.eq_ignore_ascii_case(b"gif") {
        "image/gif"
    } else if extension.eq_ignore_ascii_case(b"webp") {
        "image/webp"
    } else if extension.eq_ignore_ascii_case(b"svg") {
        "image/svg+xml"
    } else if extension.eq_ignore_ascii_case(b"pdf") {
        "application/pdf"
    } else if extension.eq_ignore_ascii_case(b"json") {
        "application/json"
    } else if extension.eq_ignore_ascii_case(b"xml") {
        "application/xml"
    } else if extension.eq_ignore_ascii_case(b"csv") {
        "text/csv"
    } else if extension.eq_ignore_ascii_case(b"html") || extension.eq_ignore_ascii_case(b"htm") {
        "text/html"
    } else if extension.eq_ignore_ascii_case(b"mp3") {
        "audio/mpeg"
    } else if extension.eq_ignore_ascii_case(b"wav") {
        "audio/x-wav"
    } else if extension.eq_ignore_ascii_case(b"ogg") {
        "audio/ogg"
    } else if extension.eq_ignore_ascii_case(b"mp4") {
        "video/mp4"
    } else if extension.eq_ignore_ascii_case(b"webm") {
        "video/webm"
    } else if extension.eq_ignore_ascii_case(b"zip") {
        "application/zip"
    } else {
        "application/octet-stream"
    }
}

/// Whether a portal MIME filter uses the registered media-type token grammar
/// and, at most, the standard whole-subtype wildcard (`image/*`).
#[must_use]
pub fn valid_mime_type_pattern(pattern: &str) -> bool {
    let Some((kind, subtype)) = pattern.split_once('/') else {
        return false;
    };
    if subtype.contains('/') || !valid_mime_token(kind) {
        return false;
    }
    subtype == "*" || valid_mime_token(subtype)
}

fn valid_mime_token(token: &str) -> bool {
    let mut bytes = token.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && token.len() <= 127
        && bytes.all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#' | b'$' | b'&' | b'^' | b'_' | b'.' | b'+' | b'-'
                )
        })
}

fn mime_matches(pattern: &str, actual: &str) -> bool {
    pattern.eq_ignore_ascii_case(actual)
        || pattern.strip_suffix("/*").is_some_and(|kind| {
            actual.as_bytes().get(kind.len()) == Some(&b'/')
                && actual[..kind.len()].eq_ignore_ascii_case(kind)
        })
}

/// Bounded dynamic-programming matcher for the filename-glob grammar used by
/// portal filters. `*`, `?`, bracket classes, ranges, negation, and backslash
/// escapes are supported without recursive backtracking.
fn glob_matches(pattern: &[u8], text: &[u8]) -> bool {
    let tokens = glob_tokens(pattern);
    let mut previous = vec![false; text.len() + 1];
    previous[0] = true;
    for token in tokens {
        let mut next = vec![false; text.len() + 1];
        match token {
            GlobToken::Star => {
                next[0] = previous[0];
                for index in 1..=text.len() {
                    next[index] = previous[index] || next[index - 1];
                }
            }
            token => {
                for index in 1..=text.len() {
                    next[index] = previous[index - 1] && token.matches(text[index - 1]);
                }
            }
        }
        previous = next;
    }
    previous[text.len()]
}

enum GlobToken {
    Star,
    Any,
    Literal(u8),
    Class {
        inverted: bool,
        ranges: Vec<(u8, u8)>,
    },
}

impl GlobToken {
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

fn glob_tokens(pattern: &[u8]) -> Vec<GlobToken> {
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < pattern.len() {
        match pattern[index] {
            b'*' => {
                if !matches!(tokens.last(), Some(GlobToken::Star)) {
                    tokens.push(GlobToken::Star);
                }
                index += 1;
            }
            b'?' => {
                tokens.push(GlobToken::Any);
                index += 1;
            }
            b'\\' if index + 1 < pattern.len() => {
                tokens.push(GlobToken::Literal(pattern[index + 1]));
                index += 2;
            }
            b'[' => {
                if let Some((token, consumed)) = bracket_token(&pattern[index + 1..]) {
                    tokens.push(token);
                    index += consumed + 1;
                } else {
                    tokens.push(GlobToken::Literal(b'['));
                    index += 1;
                }
            }
            literal => {
                tokens.push(GlobToken::Literal(literal));
                index += 1;
            }
        }
    }
    tokens
}

fn bracket_token(rest: &[u8]) -> Option<(GlobToken, usize)> {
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
    Some((GlobToken::Class { inverted, ranges }, close + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_globs_and_media_types_select_names() {
        let pictures = Filter::from_rules(
            "Pictures",
            vec![
                FilterRule::Glob("holiday-??.[pP][nN][gG]".to_owned()),
                FilterRule::MimeType("image/jpeg".to_owned()),
            ],
        );
        assert!(pictures.offers_name(b"holiday-24.PNG"));
        assert!(pictures.offers_name(b"portrait.jpg"));
        assert!(!pictures.offers_name(b"notes.txt"));
    }

    #[test]
    fn wildcard_media_types_cover_their_kind_only() {
        let audio = Filter::from_rules("Audio", vec![FilterRule::MimeType("audio/*".to_owned())]);
        assert!(audio.offers_name(b"song.mp3"));
        assert!(!audio.offers_name(b"clip.mp4"));
    }

    #[test]
    fn portal_mime_patterns_accept_registered_tokens_and_only_subtype_wildcards() {
        assert!(valid_mime_type_pattern("image/*"));
        assert!(valid_mime_type_pattern("application/vnd.example_item+json"));
        assert!(!valid_mime_type_pattern("*/png"));
        assert!(!valid_mime_type_pattern("image/p*"));
        assert!(!valid_mime_type_pattern("image/png; charset=utf-8"));
    }

    #[test]
    fn a_simple_filter_supplies_and_replaces_its_extension() {
        let pictures = Filter::named_extensions("Pictures", ["png", ".jpg"]);
        assert_eq!(pictures.default_extension(), Some("png"));
        assert!(pictures.offers_name(b"HOLIDAY.PNG"));
        assert_eq!(pictures.ended_the_right_way("holiday"), "holiday.png");
        assert_eq!(pictures.ended_the_right_way("holiday.jpg"), "holiday.jpg");
        assert_eq!(pictures.without_its_ending("holiday.PNG"), "holiday");

        let drawings = Filter::named_extensions("Drawings", ["ÄBC"]);
        assert!(drawings.offers_name("plan.äbc".as_bytes()));
        assert_eq!(drawings.without_its_ending("plan.ÄBC"), "plan");
    }
}
