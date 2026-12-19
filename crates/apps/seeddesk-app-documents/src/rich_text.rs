//! Models rich text as [`Document`] blocks laid out and painted via [`Layout`] and [`crate::text`].
//! [`Document::from_html`] reads HTML strictly as text and never fetches referenced resources.

mod html;
mod view;

use std::ops::Range;

pub use view::{Face, Findable, Layout, Line, Look, Segment, Shown};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    #[default]
    Body,
    Title,
    Heading,
    Caption,
    Byline,
    /// The part after a mail's `-- ` line, which is its sender's signature.
    Signature,
    /// Something the app says about the text rather than the text itself.
    Note,
    Rule,
    /// One of the document's [`Document::figures`], given a box of its own.
    Picture(usize),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    /// An index into [`Document::links`].
    pub link: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Block {
    pub runs: Vec<Run>,
    pub quote: u8,
    pub style: Style,
}

impl Block {
    #[must_use]
    pub fn line(text: impl Into<String>, style: Style) -> Self {
        Self {
            runs: vec![Run {
                text: text.into(),
                link: None,
            }],
            quote: 0,
            style,
        }
    }

    #[must_use]
    pub fn text(&self) -> String {
        self.runs.iter().map(|run| run.text.as_str()).collect()
    }

    #[must_use]
    pub fn is_blank(&self) -> bool {
        !matches!(self.style, Style::Rule | Style::Picture(_))
            && self.runs.iter().all(|run| run.text.trim().is_empty())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Figure {
    pub address: String,
    pub alt: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    pub blocks: Vec<Block>,
    /// Every web address a run links to, each once.
    pub links: Vec<String>,
    /// Every picture a [`Style::Picture`] block shows, in the order they were
    /// added.
    pub figures: Vec<Figure>,
    /// The text was longer than its reader would take, and the rest of it was
    /// left out.
    pub limited: bool,
    /// Declared language as a BCP 47 tag ([`language_tag`]), from HTML `lang` or
    /// `Content-Language`.
    /// Selects regional Han glyph variants; when absent, falls back to kana, Hangul, or user
    /// preference.
    pub language: Option<String>,
}

impl Document {
    #[must_use]
    pub fn note(text: &str) -> Self {
        Self {
            blocks: vec![Block::line(text, Style::Note)],
            ..Self::default()
        }
    }

    pub fn link_index(&mut self, target: &str) -> usize {
        if let Some(at) = self.links.iter().position(|link| link == target) {
            return at;
        }
        self.links.push(target.to_owned());
        self.links.len() - 1
    }

    /// One line of plain text as a block, with its web addresses made into
    /// links. An address written `www.` leads to its `https://` page.
    pub fn push_text(&mut self, text: &str, quote: u8, style: Style) {
        let text = text.trim_end_matches('\r');
        let mut block = Block {
            runs: Vec::new(),
            quote,
            style,
        };
        let mut rest = text;
        while let Some((start, end)) = find_address(rest) {
            if start > 0 {
                block.runs.push(Run {
                    text: rest[..start].to_owned(),
                    link: None,
                });
            }
            let written = &rest[start..end];
            let link = self.link_index(&address_target(written));
            block.runs.push(Run {
                text: written.to_owned(),
                link: Some(link),
            });
            rest = &rest[end..];
        }
        if !rest.is_empty() || block.runs.is_empty() {
            block.runs.push(Run {
                text: rest.to_owned(),
                link: None,
            });
        }
        self.blocks.push(block);
    }

    pub fn push_picture(&mut self, address: impl Into<String>, alt: impl Into<String>) -> usize {
        let index = self.figures.len();
        self.figures.push(Figure {
            address: address.into(),
            alt: alt.into(),
        });
        self.blocks.push(Block {
            runs: Vec::new(),
            quote: 0,
            style: Style::Picture(index),
        });
        index
    }

    pub fn append(&mut self, other: Self, heading: Option<&str>) {
        let links = self.links.len();
        let figures = self.figures.len();
        if !self.blocks.is_empty() {
            self.blocks.push(Block::default());
        }
        if let Some(heading) = heading {
            self.blocks.push(Block::line(heading, Style::Heading));
        }
        self.links.extend(other.links);
        self.figures.extend(other.figures);
        self.limited |= other.limited;
        // One language stands for the whole text: the first one declared.
        self.language = self.language.take().or(other.language);
        for mut block in other.blocks {
            for run in &mut block.runs {
                run.link = run.link.map(|link| link + links);
            }
            if let Style::Picture(index) = block.style {
                block.style = Style::Picture(index + figures);
            }
            self.blocks.push(block);
        }
    }

    /// Serializes blocks one per line for search and Copy text: quotes prefixed with `> `, rules as
    /// `----`, pictures as alt text.
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for block in &self.blocks {
            if block.quote > 0 {
                out.push_str(&"> ".repeat(usize::from(block.quote)));
            }
            match block.style {
                Style::Rule => out.push_str("----"),
                Style::Picture(index) => {
                    if let Some(figure) = self.figures.get(index).filter(|f| !f.alt.is_empty()) {
                        out.push('[');
                        out.push_str(&figure.alt);
                        out.push(']');
                    }
                }
                _ => out.push_str(&block.text()),
            }
            out.push('\n');
        }
        out
    }

    /// No blank line at the start or the end, and never two in a row.
    pub fn tidy(&mut self) {
        let mut tidied: Vec<Block> = Vec::with_capacity(self.blocks.len());
        for block in std::mem::take(&mut self.blocks) {
            if block.is_blank() && tidied.last().is_none_or(Block::is_blank) {
                continue;
            }
            tidied.push(block);
        }
        while tidied.last().is_some_and(Block::is_blank) {
            tidied.pop();
        }
        self.blocks = tidied;
    }

    pub fn cut_short(&mut self, note: &str) {
        self.tidy();
        self.blocks.push(Block::default());
        self.blocks.push(Block::line(note, Style::Note));
        self.limited = true;
    }
}

/// The first language a `lang` attribute or a `Content-Language` header
/// names, when it is a well-formed BCP 47 tag: letters, digits and hyphens,
/// beginning with a letter, at most 35 bytes.
#[must_use]
pub fn language_tag(value: &str) -> Option<String> {
    let tag = value.split(',').next()?.trim();
    let well_formed = (1..=35).contains(&tag.len())
        && tag.starts_with(|c: char| c.is_ascii_alphabetic())
        && tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !tag.contains("--")
        && !tag.ends_with('-');
    well_formed.then(|| tag.to_owned())
}

/// Finds the byte span of the next `https://`, `http://`, or `www.` address in plain text.
/// Strips trailing sentence punctuation and includes a closing `)` only if an `(` was opened inside
/// the address.
#[must_use]
pub fn find_address(text: &str) -> Option<(usize, usize)> {
    let lower = text.to_ascii_lowercase();
    let mut search = 0;
    loop {
        let candidates = [
            lower[search..].find("https://"),
            lower[search..].find("http://"),
            lower[search..].find("www."),
        ];
        let start = search + candidates.into_iter().flatten().min()?;
        // An address starts at a word boundary, not inside `xwww.` or `ahttp`.
        let boundary = text[..start]
            .chars()
            .next_back()
            .is_none_or(|before| !before.is_alphanumeric() && before != '.' && before != '/');
        let mut end = text[start..]
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '<' | '>' | '"' | '\u{a0}')
            })
            .map_or(text.len(), |at| start + at);
        loop {
            let tail = text[start..end].chars().next_back();
            match tail {
                Some('.' | ',' | ';' | ':' | '!' | '?' | '\'' | ']' | '*') => end -= 1,
                Some(')') => {
                    let opened = text[start..end].matches('(').count();
                    let closed = text[start..end].matches(')').count();
                    if closed > opened {
                        end -= 1;
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        let written = &text[start..end];
        let has_host = written
            .split_once("//")
            .map_or(written.len() > 4, |(_, host)| host.contains('.'));
        if boundary && has_host && end > start {
            return Some((start, end));
        }
        search = start + 1;
        if search >= text.len() {
            return None;
        }
    }
}

/// Max bytes scanned on either side of `at` in [`address_at`]: bounds work on multi-megabyte
/// minified lines while exceeding any real URL.
const ADDRESS_REACH: usize = 4096;

/// The page a web address written in plain text leads to: the address
/// itself, or the `https://` page of one written `www.`.
#[must_use]
pub fn address_target(written: &str) -> String {
    if written
        .get(..4)
        .is_some_and(|start| start.eq_ignore_ascii_case("www."))
    {
        format!("https://{written}")
    } else {
        written.to_owned()
    }
}

/// Scans at most ADDRESS_REACH around at; rejects addresses truncated at the window edge so partial
/// URLs cannot open the wrong target.
#[must_use]
pub fn address_at(text: &str, at: usize) -> Option<(Range<usize>, String)> {
    if at >= text.len() || !text.is_char_boundary(at) {
        return None;
    }
    let mut low = at.saturating_sub(ADDRESS_REACH);
    while !text.is_char_boundary(low) {
        low += 1;
    }
    let mut high = at.saturating_add(ADDRESS_REACH).min(text.len());
    while !text.is_char_boundary(high) {
        high -= 1;
    }
    // The line `at` stands on, as far as it was read, and whether it carries
    // on past what was read at either end.
    let (start, cut_before) = match text[low..at].rfind('\n') {
        Some(newline) => (low + newline + 1, false),
        None => (low, low > 0 && !text[..low].ends_with('\n')),
    };
    let (end, cut_after) = match text[at..high].find('\n') {
        Some(newline) => (at + newline, false),
        None => (high, high < text.len() && !text[high..].starts_with('\n')),
    };
    let mut from = start;
    while let Some((found, past)) = find_address(&text[from..end]) {
        let (found, past) = (from + found, from + past);
        if found > at {
            return None;
        }
        if at < past {
            if (cut_before && found == start) || (cut_after && past == end) {
                return None;
            }
            return Some((found..past, address_target(&text[found..past])));
        }
        from = past;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{address_at, find_address, language_tag, Block, Document, Style};

    #[test]
    fn a_declared_language_is_its_first_well_formed_tag() {
        assert_eq!(language_tag("ja").as_deref(), Some("ja"));
        assert_eq!(language_tag(" zh-Hant-TW ").as_deref(), Some("zh-Hant-TW"));
        assert_eq!(language_tag("ko, en").as_deref(), Some("ko"));
        for refused in [
            "",
            " ",
            "-ja",
            "ja-",
            "j--a",
            "ja_JP",
            "日本語",
            "1ja",
            &"a".repeat(36),
        ] {
            assert_eq!(language_tag(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn appending_keeps_the_first_declared_language() {
        let mut first = Document::note("one");
        let mut second = Document::note("two");
        second.language = Some("ja".into());
        first.append(second.clone(), None);
        assert_eq!(
            first.language.as_deref(),
            Some("ja"),
            "taken when none stood"
        );
        let mut korean = Document::note("three");
        korean.language = Some("ko".into());
        korean.append(second, None);
        assert_eq!(korean.language.as_deref(), Some("ko"));
    }

    #[test]
    fn the_address_written_across_a_place_is_found_with_the_page_it_leads_to() {
        let text = "See https://example.com/a?b=1. Or (WWW.example.org/x) today.\n\
                    https://next.example";
        let at = |needle: &str| text.find(needle).unwrap();
        assert_eq!(
            address_at(text, at("example.com")),
            Some((4..29, "https://example.com/a?b=1".to_owned()))
        );
        assert_eq!(
            address_at(text, at("https")),
            Some((4..29, "https://example.com/a?b=1".to_owned())),
            "its first character"
        );
        assert_eq!(
            address_at(text, at("example.org")),
            Some((35..52, "https://WWW.example.org/x".to_owned()))
        );
        assert_eq!(
            address_at(text, at("next")),
            Some((
                at("https://next")..text.len(),
                "https://next.example".to_owned()
            ))
        );
        for nowhere in [at(". Or"), at("See"), at("today"), at("\n")] {
            assert_eq!(address_at(text, nowhere), None, "at {nowhere}");
        }
        assert_eq!(address_at(text, text.len()), None);
    }

    #[test]
    fn an_address_whose_line_was_not_read_to_its_end_is_not_found() {
        // Far longer than one question reads: the address's tail was never
        // seen, and the part that was would lead somewhere else.
        let long = format!("https://example.com/{}", "a".repeat(10_000));
        assert_eq!(address_at(&long, 5), None);
        let far = format!("{}https://example.com/x then", "word ".repeat(2_000));
        assert_eq!(
            address_at(&far, far.find("example").unwrap()).map(|(_, page)| page),
            Some("https://example.com/x".to_owned())
        );
    }

    #[test]
    fn web_addresses_in_plain_text_become_links() {
        let mut document = Document::default();
        document.push_text(
            "See https://example.com/a?b=1. Or (www.example.org/x) today.",
            0,
            Style::Body,
        );
        let runs = &document.blocks[0].runs;
        assert_eq!(runs[1].text, "https://example.com/a?b=1");
        assert_eq!(runs[1].link, Some(0));
        assert_eq!(runs[3].text, "www.example.org/x");
        assert_eq!(runs[3].link, Some(1));
        assert_eq!(
            document.links,
            ["https://example.com/a?b=1", "https://www.example.org/x"]
        );
    }

    #[test]
    fn an_address_keeps_its_own_parentheses() {
        let text = "https://en.wikipedia.org/wiki/Mail_(protocol)";
        assert_eq!(find_address(text), Some((0, text.len())));
        assert_eq!(find_address("nohttp://x"), None);
        assert_eq!(find_address("http://localhost"), None);
    }

    #[test]
    fn documents_append_with_their_links_and_pictures_renumbered() {
        let mut first = Document::default();
        first.push_text("a https://one.example", 0, Style::Body);
        first.push_picture("https://one.example/a.png", "One");
        let mut second = Document::default();
        second.push_text("b https://two.example", 0, Style::Body);
        second.push_picture("https://two.example/b.png", "");
        second.limited = true;
        first.append(second, Some("Forwarded"));
        assert_eq!(first.links.len(), 2);
        assert_eq!(first.figures.len(), 2);
        assert!(first.limited);
        let last = first.blocks.last().unwrap();
        assert_eq!(last.style, Style::Picture(1));
        assert_eq!(first.blocks[first.blocks.len() - 2].runs[1].link, Some(1));
        assert!(first
            .blocks
            .iter()
            .any(|block| block.style == Style::Heading && block.text() == "Forwarded"));
        let plain = first.plain_text();
        assert!(plain.contains("a https://one.example\n[One]\n"), "{plain}");
        assert!(plain.ends_with("b https://two.example\n\n"), "{plain}");
    }

    #[test]
    fn tidying_leaves_no_blank_line_at_either_end_or_twice() {
        let mut document = Document {
            blocks: vec![
                Block::default(),
                Block::line("one", Style::Body),
                Block::default(),
                Block::line("  ", Style::Body),
                Block::line("", Style::Rule),
                Block::default(),
            ],
            ..Document::default()
        };
        document.tidy();
        let styles: Vec<_> = document.blocks.iter().map(|block| block.style).collect();
        assert_eq!(styles, [Style::Body, Style::Body, Style::Rule]);
        document.cut_short("The rest is too long.");
        assert!(document.limited);
        assert_eq!(document.blocks.last().unwrap().style, Style::Note);
        assert!(document.blocks[document.blocks.len() - 2].is_blank());
        assert!(!Block {
            style: Style::Picture(0),
            ..Block::default()
        }
        .is_blank());
    }
}
