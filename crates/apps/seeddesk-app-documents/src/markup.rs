//! Forgiving stream tokenizer (not a DOM parser) for wild HTML/XML: unquoted attrs, bare `&` and
//! `<`, CDATA, conditional comments, and raw `</script>`/`</style>`.
//! Lower-cases tag/attribute names while preserving namespace prefixes verbatim (`dc:date`,
//! `content:encoded`, `table:table-cell`) even when declarations disagree.

use std::borrow::Cow;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token<'a> {
    Open {
        name: String,
        attributes: Vec<(String, String)>,
        closed: bool,
    },
    Close {
        name: String,
    },
    /// Text between tags, entities already read. CDATA sections and the
    /// insides of HTML scripts and styles arrive exactly as they were written.
    Text(Cow<'a, str>),
}

impl Token<'_> {
    /// The value of one attribute of an opening tag, entities already read.
    #[must_use]
    pub fn attribute(&self, wanted: &str) -> Option<&str> {
        match self {
            Self::Open { attributes, .. } => attribute(attributes, wanted),
            _ => None,
        }
    }
}

#[must_use]
pub fn attribute<'a>(attributes: &'a [(String, String)], wanted: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(name, _)| name == wanted)
        .map(|(_, value)| value.as_str())
}

pub struct Tokens<'a> {
    source: &'a str,
    position: usize,
    /// Whether this is HTML, whose `<script>` and `<style>` hold text that is
    /// not markup and end only at their own closing tag.
    html: bool,
    close_empty: bool,
    owed: Option<String>,
    /// The element whose raw text comes next, when the last tag opened one.
    raw: Option<&'static str>,
}

impl<'a> Tokens<'a> {
    #[must_use]
    pub const fn xml(source: &'a str) -> Self {
        Self {
            source,
            position: 0,
            html: false,
            close_empty: false,
            owed: None,
            raw: None,
        }
    }

    #[must_use]
    pub const fn html(source: &'a str) -> Self {
        Self {
            source,
            position: 0,
            html: true,
            close_empty: false,
            owed: None,
            raw: None,
        }
    }

    /// Answer an element written `<name/>` with a [`Token::Close`] right
    /// after its [`Token::Open`], so that a reader keeping track of what is
    /// open sees every element it was told about end.
    #[must_use]
    pub fn closing_empty_elements(mut self) -> Self {
        self.close_empty = true;
        self
    }

    fn rest(&self) -> &'a str {
        &self.source[self.position..]
    }

    fn skip_past(&mut self, end: &str) {
        match self.rest().find(end) {
            Some(at) => self.position += at + end.len(),
            None => self.position = self.source.len(),
        }
    }

    fn raw_text(&mut self, element: &str) -> Token<'a> {
        let rest = self.rest();
        let closing = format!("</{element}");
        let bytes = rest.as_bytes();
        let end = bytes
            .windows(closing.len())
            .enumerate()
            .find_map(|(at, candidate)| {
                (candidate.eq_ignore_ascii_case(closing.as_bytes())
                    && matches!(
                        bytes.get(at + closing.len()),
                        Some(b'\t' | b'\n' | b'\x0c' | b'\r' | b' ' | b'/' | b'>')
                    ))
                .then_some(at)
            })
            .unwrap_or(rest.len());
        self.position += end;
        Token::Text(Cow::Borrowed(&rest[..end]))
    }

    fn open_tag(&mut self) -> Token<'a> {
        let rest = self.rest();
        let bytes = rest.as_bytes();
        let mut at = 1;
        while at < bytes.len() && is_name_byte(bytes[at]) {
            at += 1;
        }
        let name = rest[1..at].to_ascii_lowercase();
        let mut attributes = Vec::new();
        let mut taken = BTreeSet::new();
        let mut closed = false;
        loop {
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            if at >= bytes.len() {
                break;
            }
            match bytes[at] {
                b'>' => {
                    at += 1;
                    break;
                }
                b'/' => {
                    at += 1;
                    if bytes.get(at) == Some(&b'>') {
                        closed = true;
                        at += 1;
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            let start = at;
            while at < bytes.len()
                && !bytes[at].is_ascii_whitespace()
                && !matches!(bytes[at], b'=' | b'>' | b'/')
            {
                at += 1;
            }
            let attribute = rest[start..at].to_ascii_lowercase();
            if at == start {
                // A stray character that begins nothing; step over it.
                at += 1;
                continue;
            }
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            let first = taken.insert(attribute.clone());
            let mut value = String::new();
            if bytes.get(at) == Some(&b'=') {
                at += 1;
                while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                    at += 1;
                }
                match bytes.get(at) {
                    Some(quote @ (b'"' | b'\'')) => {
                        let opened = at + 1;
                        let end = rest[opened..]
                            .find(char::from(*quote))
                            .map_or(rest.len(), |end| opened + end);
                        if first {
                            value = decode_entities(&rest[opened..end]).into_owned();
                        }
                        at = (end + 1).min(rest.len());
                    }
                    Some(_) => {
                        let start = at;
                        while at < bytes.len()
                            && !bytes[at].is_ascii_whitespace()
                            && bytes[at] != b'>'
                        {
                            at += 1;
                        }
                        if first {
                            value = decode_entities(&rest[start..at]).into_owned();
                        }
                    }
                    None => {}
                }
            }
            if first {
                attributes.push((attribute, value));
            }
        }
        self.position += at.min(rest.len());
        if self.html && !closed {
            self.raw = match name.as_str() {
                "script" => Some("script"),
                "style" => Some("style"),
                "textarea" => Some("textarea"),
                "title" => Some("title"),
                _ => None,
            };
        }
        if closed && self.close_empty {
            self.owed = Some(name.clone());
        }
        Token::Open {
            name,
            attributes,
            closed,
        }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        if let Some(name) = self.owed.take() {
            return Some(Token::Close { name });
        }
        if let Some(element) = self.raw.take() {
            let raw = self.raw_text(element);
            if !matches!(&raw, Token::Text(text) if text.is_empty()) {
                // A title's text is ordinary text with entities; a script's is
                // not text at all and is handed over exactly as written.
                if element == "title" || element == "textarea" {
                    if let Token::Text(text) = raw {
                        return Some(Token::Text(decode_entities_owned(text)));
                    }
                }
                return Some(raw);
            }
        }
        loop {
            let rest = self.rest();
            if rest.is_empty() {
                return None;
            }
            if !rest.starts_with('<') {
                let end = rest.find('<').unwrap_or(rest.len());
                self.position += end;
                return Some(Token::Text(decode_entities(&rest[..end])));
            }
            if rest.starts_with("<!--") {
                self.skip_past("-->");
                continue;
            }
            if let Some(inside) = rest.strip_prefix("<![CDATA[") {
                let end = inside.find("]]>").unwrap_or(inside.len());
                self.position += 9 + end + if end < inside.len() { 3 } else { 0 };
                return Some(Token::Text(Cow::Borrowed(&inside[..end])));
            }
            if rest.starts_with("<!") {
                self.skip_past(">");
                continue;
            }
            if rest.starts_with("<?") {
                self.skip_past("?>");
                continue;
            }
            if let Some(after) = rest.strip_prefix("</") {
                let length = after.bytes().take_while(|byte| is_name_byte(*byte)).count();
                if length == 0 {
                    self.position += 2;
                    return Some(Token::Text(Cow::Borrowed("</")));
                }
                let name = after[..length].to_ascii_lowercase();
                self.skip_past(">");
                return Some(Token::Close { name });
            }
            if rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
                return Some(self.open_tag());
            }
            // A `<` that begins no tag is text, as in a headline saying that
            // profits were < expected.
            self.position += 1;
            return Some(Token::Text(Cow::Borrowed("<")));
        }
    }
}

const fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-' | b'.')
}

fn decode_entities_owned(text: Cow<'_, str>) -> Cow<'_, str> {
    match text {
        Cow::Borrowed(text) => decode_entities(text),
        Cow::Owned(text) => Cow::Owned(decode_entities(&text).into_owned()),
    }
}

/// C1 numeric references decode as windows-1252 for legacy compatibility; unknown '&' stays
/// literal.
#[must_use]
pub fn decode_entities(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        decoded.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest[1..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '#'))
            .map_or(rest.len(), |end| end + 1);
        let name = &rest[1..end];
        let terminated = rest[end..].starts_with(';');
        match reference(name) {
            Some(character) if terminated || !name.starts_with('#') || name.len() > 2 => {
                decoded.push(character);
                rest = &rest[end + usize::from(terminated)..];
            }
            _ => {
                decoded.push('&');
                rest = &rest[1..];
            }
        }
    }
    decoded.push_str(rest);
    Cow::Owned(decoded)
}

fn reference(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let value = if let Some(hex) = number.strip_prefix(['x', 'X']) {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            number.parse::<u32>().ok()?
        };
        return Some(match value {
            0 => '\u{FFFD}',
            0x80..=0x9F => {
                let bytes = [u8::try_from(value).ok()?];
                crate::charset::decode(&bytes, Some("windows-1252"))
                    .chars()
                    .next()?
            }
            _ => char::from_u32(value).unwrap_or('\u{FFFD}'),
        });
    }
    NAMED
        .iter()
        .find(|(entity, _)| *entity == name)
        .map(|(_, character)| *character)
}

/// Curated subset of the ~2000 HTML named character references (beyond XML's 5) covering Latin
/// letters and typography found in headlines and messages.
const NAMED: &[(&str, char)] = &[
    ("amp", '&'),
    ("lt", '<'),
    ("gt", '>'),
    ("quot", '"'),
    ("apos", '\''),
    ("nbsp", '\u{A0}'),
    ("shy", '\u{AD}'),
    ("ndash", '\u{2013}'),
    ("mdash", '\u{2014}'),
    ("hellip", '\u{2026}'),
    ("lsquo", '\u{2018}'),
    ("rsquo", '\u{2019}'),
    ("sbquo", '\u{201A}'),
    ("ldquo", '\u{201C}'),
    ("rdquo", '\u{201D}'),
    ("bdquo", '\u{201E}'),
    ("laquo", '\u{AB}'),
    ("raquo", '\u{BB}'),
    ("lsaquo", '\u{2039}'),
    ("rsaquo", '\u{203A}'),
    ("bull", '\u{2022}'),
    ("middot", '\u{B7}'),
    ("euro", '\u{20AC}'),
    ("pound", '\u{A3}'),
    ("yen", '\u{A5}'),
    ("cent", '\u{A2}'),
    ("copy", '\u{A9}'),
    ("reg", '\u{AE}'),
    ("trade", '\u{2122}'),
    ("deg", '\u{B0}'),
    ("sect", '\u{A7}'),
    ("para", '\u{B6}'),
    ("times", '\u{D7}'),
    ("divide", '\u{F7}'),
    ("plusmn", '\u{B1}'),
    ("frac12", '\u{BD}'),
    ("frac14", '\u{BC}'),
    ("frac34", '\u{BE}'),
    ("iexcl", '\u{A1}'),
    ("iquest", '\u{BF}'),
    ("prime", '\u{2032}'),
    ("Prime", '\u{2033}'),
    ("zwj", '\u{200D}'),
    ("zwnj", '\u{200C}'),
    ("thinsp", '\u{2009}'),
    ("ensp", '\u{2002}'),
    ("emsp", '\u{2003}'),
    ("auml", 'ä'),
    ("ouml", 'ö'),
    ("uuml", 'ü'),
    ("Auml", 'Ä'),
    ("Ouml", 'Ö'),
    ("Uuml", 'Ü'),
    ("szlig", 'ß'),
    ("aacute", 'á'),
    ("eacute", 'é'),
    ("iacute", 'í'),
    ("oacute", 'ó'),
    ("uacute", 'ú'),
    ("yacute", 'ý'),
    ("Aacute", 'Á'),
    ("Eacute", 'É'),
    ("Iacute", 'Í'),
    ("Oacute", 'Ó'),
    ("Uacute", 'Ú'),
    ("agrave", 'à'),
    ("egrave", 'è'),
    ("igrave", 'ì'),
    ("ograve", 'ò'),
    ("ugrave", 'ù'),
    ("Agrave", 'À'),
    ("Egrave", 'È'),
    ("Ograve", 'Ò'),
    ("acirc", 'â'),
    ("ecirc", 'ê'),
    ("icirc", 'î'),
    ("ocirc", 'ô'),
    ("ucirc", 'û'),
    ("Acirc", 'Â'),
    ("Ecirc", 'Ê'),
    ("Ocirc", 'Ô'),
    ("atilde", 'ã'),
    ("otilde", 'õ'),
    ("ntilde", 'ñ'),
    ("Ntilde", 'Ñ'),
    ("Atilde", 'Ã'),
    ("Otilde", 'Õ'),
    ("ccedil", 'ç'),
    ("Ccedil", 'Ç'),
    ("euml", 'ë'),
    ("iuml", 'ï'),
    ("yuml", 'ÿ'),
    ("Euml", 'Ë'),
    ("Iuml", 'Ï'),
    ("aring", 'å'),
    ("Aring", 'Å'),
    ("aelig", 'æ'),
    ("AElig", 'Æ'),
    ("oslash", 'ø'),
    ("Oslash", 'Ø'),
    ("oelig", 'œ'),
    ("OElig", 'Œ'),
    ("scaron", 'š'),
    ("Scaron", 'Š'),
    ("zcaron", 'ž'),
    ("Zcaron", 'Ž'),
    ("eth", 'ð'),
    ("thorn", 'þ'),
];

#[must_use]
pub fn is_void(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// Checks hidden, display:none, visibility:hidden, mso-hide:all, clipped 0-height; ignores
/// aria-hidden.
#[must_use]
pub fn hidden(attributes: &[(String, String)]) -> bool {
    attributes.iter().any(|(name, value)| match name.as_str() {
        "hidden" => true,
        "style" => style_hides(value),
        _ => false,
    })
}

fn style_hides(style: &str) -> bool {
    let mut no_height = false;
    let mut clipped = false;
    for declaration in style.split(';') {
        let Some((property, value)) = declaration.split_once(':') else {
            continue;
        };
        let property = property.trim().to_ascii_lowercase();
        let value: String = value
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        let value = value.strip_suffix("!important").unwrap_or(&value);
        match (property.as_str(), value) {
            ("display", "none") | ("visibility", "hidden") | ("mso-hide", "all") => return true,
            ("max-height", length) => no_height = is_zero_length(length),
            ("overflow", "hidden") => clipped = true,
            _ => {}
        }
    }
    no_height && clipped
}

fn is_zero_length(length: &str) -> bool {
    let number = length.trim_end_matches(|character: char| character.is_ascii_alphabetic());
    number.parse::<f64>().is_ok_and(|value| value == 0.0)
}

/// The readable text of a piece of HTML: what a browser would show of a
/// description or a headline that came with tags in it, on one line.
#[must_use]
pub fn plain_text(html: &str) -> String {
    if !html.contains('<') && !html.contains('&') {
        return collapse(html);
    }
    let mut text = String::with_capacity(html.len());
    let mut hidden = 0_usize;
    for token in Tokens::html(html) {
        match token {
            Token::Open { name, closed, .. } => {
                if matches!(name.as_str(), "script" | "style") && !closed {
                    hidden += 1;
                } else if is_block(&name) {
                    text.push(' ');
                }
            }
            Token::Close { name } => {
                if matches!(name.as_str(), "script" | "style") {
                    hidden = hidden.saturating_sub(1);
                } else if is_block(&name) {
                    text.push(' ');
                }
            }
            Token::Text(part) if hidden == 0 => text.push_str(&part),
            Token::Text(_) => {}
        }
    }
    collapse(&text)
}

/// Whether an element separates the words on either side of it.
fn is_block(name: &str) -> bool {
    matches!(
        name,
        "br" | "p"
            | "div"
            | "li"
            | "ul"
            | "ol"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "tr"
            | "td"
            | "th"
            | "table"
            | "blockquote"
            | "figure"
            | "figcaption"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "img"
            | "hr"
    )
}

/// Omits zero-width formatting chars while keeping ZWNJ and ZWJ for scripts and emoji.
#[must_use]
pub const fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{AD}' | '\u{34F}' | '\u{200B}' | '\u{2060}' | '\u{FEFF}'
    )
}

/// One line: every run of whitespace, line break and control character made
/// into one space, and every [invisible](is_invisible) character left out.
#[must_use]
pub fn collapse(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    let mut space = false;
    for character in text.chars() {
        if is_invisible(character) {
            continue;
        }
        if character.is_whitespace() || character.is_control() {
            space = !line.is_empty();
            continue;
        }
        if space {
            line.push(' ');
            space = false;
        }
        line.push(character);
    }
    line
}

/// At most `limit` characters of `text`, cut at a word where one is near, and
/// an ellipsis saying it was cut.
#[must_use]
pub fn shortened(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let cut: String = text.chars().take(limit).collect();
    let at_word = cut
        .rfind(' ')
        .filter(|at| *at > cut.len() * 2 / 3)
        .unwrap_or(cut.len());
    let mut shortened = cut[..at_word].trim_end().to_owned();
    shortened.push('\u{2026}');
    shortened
}

#[cfg(test)]
mod tests {
    use super::{collapse, decode_entities, hidden, plain_text, shortened, Token, Tokens};

    fn names(tokens: Tokens<'_>) -> Vec<String> {
        tokens
            .map(|token| match token {
                Token::Open { name, closed, .. } => {
                    format!("<{name}{}>", if closed { "/" } else { "" })
                }
                Token::Close { name } => format!("</{name}>"),
                Token::Text(text) => text.into_owned(),
            })
            .collect()
    }

    #[test]
    fn a_feed_is_its_tags_and_its_text_in_order() {
        let feed = "<?xml version=\"1.0\"?><!-- made by hand --><rss><channel>\
<item><Title>One &amp; two</Title><dc:date>2026</dc:date><link/></item></channel></rss>";
        assert_eq!(
            names(Tokens::xml(feed)),
            [
                "<rss>",
                "<channel>",
                "<item>",
                "<title>",
                "One & two",
                "</title>",
                "<dc:date>",
                "2026",
                "</dc:date>",
                "<link/>",
                "</item>",
                "</channel>",
                "</rss>"
            ]
        );
    }

    #[test]
    fn an_element_that_closes_itself_can_be_answered_as_closed() {
        let sheet =
            "<table:table-row><table:table-cell office:value=\"1\"/><text:s/></table:table-row>";
        assert_eq!(
            names(Tokens::xml(sheet).closing_empty_elements()),
            [
                "<table:table-row>",
                "<table:table-cell/>",
                "</table:table-cell>",
                "<text:s/>",
                "</text:s>",
                "</table:table-row>"
            ]
        );
    }

    #[test]
    fn cdata_arrives_exactly_as_it_was_written() {
        let feed = "<description><![CDATA[<p>Tom &amp; Jerry</p>]]></description>";
        assert_eq!(
            names(Tokens::xml(feed)),
            ["<description>", "<p>Tom &amp; Jerry</p>", "</description>"]
        );
    }

    #[test]
    fn attributes_are_read_however_they_are_quoted() {
        let page = "<a href=/news/one.html data-x='a \"b\"' hidden title=\"x &amp; y\">";
        let token = Tokens::html(page).next().expect("a tag");
        assert_eq!(token.attribute("href"), Some("/news/one.html"));
        assert_eq!(token.attribute("data-x"), Some("a \"b\""));
        assert_eq!(token.attribute("hidden"), Some(""));
        assert_eq!(token.attribute("title"), Some("x & y"));
        assert_eq!(token.attribute("missing"), None);
        let link = Tokens::html("<LINK REL=\"alternate\" HREF=\"/feed\"/>")
            .next()
            .expect("a tag");
        assert!(matches!(&link, Token::Open { name, closed: true, .. } if name == "link"));
        assert_eq!(link.attribute("rel"), Some("alternate"));
    }

    #[test]
    fn a_script_is_not_markup_until_it_ends() {
        let page = "<script>if (a < b && c > d) { x = '<a href=\"/no\">'; }</script><a href=\"/yes\">Yes</a>";
        let tokens: Vec<_> = Tokens::html(page).collect();
        assert!(matches!(&tokens[1], Token::Text(text) if text.contains("'<a href")));
        assert!(matches!(&tokens[2], Token::Close { name } if name == "script"));
        assert_eq!(tokens[3].attribute("href"), Some("/yes"));
        let title: Vec<_> = Tokens::html("<title>A &amp; <b>B</title>").collect();
        assert!(matches!(&title[1], Token::Text(text) if text == "A & <b>B"));
    }

    #[test]
    fn raw_html_only_ends_at_a_complete_element_name() {
        for (element, prefix) in [
            ("script", "scripture"),
            ("style", "style-extra"),
            ("title", "titlex"),
            ("textarea", "textarea:other"),
        ] {
            for delimiter in [">", "\t>", "\n>", "\x0c>", "\r>", " >", "/>"] {
                let raw = format!("kept</{prefix}><b>still raw</b>");
                let page = format!(
                    "<{element}>{raw}</{}{delimiter}<p>actual</p>",
                    element.to_ascii_uppercase()
                );
                let tokens: Vec<_> = Tokens::html(&page).collect();
                assert!(matches!(&tokens[1], Token::Text(text) if text == &raw));
                assert!(matches!(&tokens[2], Token::Close { name } if name == element));
            }
            for raw in [
                format!("kept</{prefix}><b>still raw</b>"),
                format!("kept</{element}"),
            ] {
                let page = format!("<{element}>{raw}");
                let tokens: Vec<_> = Tokens::html(&page).collect();
                assert_eq!(tokens.len(), 2);
                assert!(matches!(&tokens[1], Token::Text(text) if text == &raw));
            }
        }
    }

    #[test]
    fn a_lone_angle_bracket_is_text() {
        assert_eq!(
            names(Tokens::xml("<t>profits < expected</t>")),
            ["<t>", "profits ", "<", " expected", "</t>"]
        );
        assert_eq!(names(Tokens::xml("a </ b")), ["a ", "</", " b"]);
    }

    #[test]
    fn a_document_that_stops_in_the_middle_stops_rather_than_running_on() {
        assert_eq!(names(Tokens::xml("<a><b")), ["<a>", "<b>"]);
        assert_eq!(names(Tokens::xml("<a><!-- unfinished")), ["<a>"]);
        assert_eq!(
            names(Tokens::xml("<a>text without an end")),
            ["<a>", "text without an end"]
        );
        let unfinished: Vec<_> = Tokens::xml("<a attribute=\"unfinished").collect();
        assert_eq!(unfinished.len(), 1);
        assert_eq!(unfinished[0].attribute("attribute"), Some("unfinished"));
        assert_eq!(names(Tokens::xml("")), Vec::<String>::new());
    }

    #[test]
    fn references_are_read_and_unknown_ones_kept() {
        assert_eq!(decode_entities("Caf&eacute; &amp; Bar"), "Café & Bar");
        assert_eq!(
            decode_entities("&#8222;Zitat&#8220;"),
            "\u{201E}Zitat\u{201C}"
        );
        assert_eq!(decode_entities("&#x2014;"), "\u{2014}");
        assert_eq!(
            decode_entities("&#150;"),
            "\u{2013}",
            "read as windows-1252"
        );
        assert_eq!(decode_entities("AT&T and R&D"), "AT&T and R&D");
        assert_eq!(decode_entities("&unknown; &"), "&unknown; &");
        assert_eq!(decode_entities("&#0;"), "\u{FFFD}");
        assert_eq!(decode_entities("M&uuml;nchen"), "München");
    }

    fn style(value: &str) -> Vec<(String, String)> {
        vec![("style".to_owned(), value.to_owned())]
    }

    /// A newsletter's preheader is hidden in every way mail programs honour,
    /// and a style that merely mentions those words hides nothing.
    #[test]
    fn what_an_element_says_about_itself_can_hide_it() {
        assert!(hidden(&style("display: none; max-height:0")));
        assert!(hidden(&style("DISPLAY:NONE !important")));
        assert!(hidden(&style("visibility:hidden")));
        assert!(hidden(&style("mso-hide:all;font-size:0")));
        assert!(hidden(&style("max-height: 0px; overflow: hidden")));
        assert!(hidden(&[("hidden".to_owned(), String::new())]));
        assert!(!hidden(&style("max-height:0.5em; overflow:hidden")));
        assert!(!hidden(&style("max-height:0")));
        assert!(!hidden(&style("display:block")));
        assert!(!hidden(&[("aria-hidden".to_owned(), "true".to_owned())]));
    }

    #[test]
    fn html_in_a_description_becomes_its_words() {
        assert_eq!(
            plain_text("<p>First <b>bold</b> line.</p><p>Second&nbsp;line</p><script>x()</script>"),
            "First bold line. Second line"
        );
        assert_eq!(plain_text("plain   text\n here"), "plain text here");
        assert_eq!(plain_text("<img src=\"x.jpg\">Caption"), "Caption");
    }

    #[test]
    fn whitespace_becomes_single_spaces_and_characters_that_hide_disappear() {
        assert_eq!(collapse("  a\t\tb\n\nc  "), "a b c");
        assert_eq!(collapse("Bundes\u{AD}tag"), "Bundestag");
        assert_eq!(
            collapse("Preview\u{200B}\u{A0}\u{2060}\u{34F}text"),
            "Preview text"
        );
    }

    #[test]
    fn a_long_text_is_cut_at_a_word() {
        assert_eq!(shortened("short", 10), "short");
        assert_eq!(
            shortened("The quick brown fox jumps over", 22),
            "The quick brown fox\u{2026}"
        );
        assert_eq!(shortened("abcdefghij", 5), "abcde\u{2026}");
    }
}

#[cfg(test)]
mod attribute_regressions {
    use super::{Token, Tokens};
    #[test]
    fn many_attributes_keep_first_normalised_occurrence_and_order() {
        let mut html = String::from("<p Z='first&amp;value' z='ignored' ");
        for index in 0..10_000 {
            html.push_str(&format!("a{index}='{index}' A{index}='duplicate&amp;' "));
        }
        html.push('>');
        let Some(Token::Open { attributes, .. }) = Tokens::html(&html).next() else {
            panic!("a tag");
        };
        assert_eq!(attributes.len(), 10_001);
        assert_eq!(attributes[0], ("z".into(), "first&value".into()));
        for (index, attribute) in attributes[1..].iter().enumerate() {
            assert_eq!(attribute, &(format!("a{index}"), index.to_string()));
        }
    }
}
