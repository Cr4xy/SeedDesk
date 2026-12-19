//! Parses HTML strictly as local text without fetching remote images, stylesheets, or tracking
//! pixels.
//! Uses picture alt text, drops hidden newsletter preheaders and zero-width padding, and preserves
//! basic block structure.

use super::{Block, Document, Run, Style};
use crate::markup::{self, Token, Tokens};

impl Document {
    /// Read all visible HTML text. The second argument is retained for older
    /// apps and imposes no byte cap. Tokenization is incremental; readers wrap
    /// large documents with [`super::Layout::wrap_async`] off their window thread.
    #[must_use]
    pub fn from_html(html: &str, _former_limit: usize) -> Self {
        let mut reader = HtmlReader::default();
        for token in Tokens::html(html) {
            match token {
                Token::Open {
                    name,
                    attributes,
                    closed,
                } => reader.open(&name, &attributes, closed),
                Token::Close { name } => reader.close(&name),
                Token::Text(text) => reader.text(&text),
            }
        }
        reader.finish_block(false);
        reader.document.tidy();
        reader.document
    }
}

#[derive(Clone, Debug, Default)]
struct Open {
    name: String,
    link: Option<usize>,
    /// How many items an `<ol>` has numbered so far; `None` for everything
    /// else.
    counter: Option<usize>,
}

#[derive(Default)]
struct HtmlReader {
    document: Document,
    /// Open element stack (outermost first); closing an ancestor auto-closes unclosed inner tags
    /// (such as `<p>` or unclosed hidden elements).
    stack: Vec<Open>,
    /// Where on the stack a hidden element sits, while inside one.
    hidden_at: Option<usize>,
    runs: Vec<Run>,
    /// A space is owed before the next word.
    space: bool,
    /// A blank line is owed before the next block.
    blank: bool,
}

const NEVER_SHOWN: &[&str] = &[
    "head", "style", "script", "title", "template", "svg", "object", "iframe", "select", "xml",
];

/// Elements that start a new line, and whether they leave a blank one.
fn block_spacing(name: &str) -> Option<bool> {
    Some(match name {
        "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "ul" | "ol" | "dl"
        | "pre" | "table" | "figure" => true,
        "div" | "section" | "article" | "header" | "footer" | "main" | "nav" | "aside"
        | "address" | "center" | "figcaption" | "dt" | "dd" | "form" | "fieldset" | "tr" | "td"
        | "th" | "tbody" | "thead" | "tfoot" | "caption" | "li" | "body" | "html" => false,
        _ => return None,
    })
}

impl HtmlReader {
    fn open(&mut self, name: &str, attributes: &[(String, String)], closed: bool) {
        let void = markup::is_void(name);
        if self.hidden_at.is_some() {
            if !void && !closed {
                self.stack.push(Open {
                    name: name.to_owned(),
                    ..Open::default()
                });
            }
            return;
        }
        if NEVER_SHOWN.contains(&name) || markup::hidden(attributes) {
            if !void && !closed {
                self.hidden_at = Some(self.stack.len());
                self.stack.push(Open {
                    name: name.to_owned(),
                    ..Open::default()
                });
            }
            return;
        }
        let attribute = |wanted: &str| markup::attribute(attributes, wanted);
        // The language the document declares: the first `lang` before its
        // first word, on `<html>`, `<body>` or a mail's wrapping element.
        if self.document.language.is_none()
            && self.document.blocks.is_empty()
            && self.runs.is_empty()
        {
            self.document.language = attribute("lang")
                .or_else(|| attribute("xml:lang"))
                .and_then(super::language_tag);
        }
        match name {
            "br" => {
                self.finish_block(true);
                return;
            }
            "hr" => {
                self.finish_block(false);
                let quote = self.quote();
                self.document.blocks.push(Block {
                    runs: Vec::new(),
                    quote,
                    style: Style::Rule,
                });
                return;
            }
            "img" => {
                if let Some(alt) = attribute("alt") {
                    let alt = markup::collapse(alt);
                    if !alt.is_empty() {
                        self.word(&format!("[{alt}]"));
                    }
                }
                return;
            }
            _ => {}
        }
        if let Some(blank) = block_spacing(name) {
            self.finish_block(false);
            self.blank |= blank;
        }
        let mut open = Open {
            name: name.to_owned(),
            ..Open::default()
        };
        match name {
            "a" => {
                open.link = attribute("href")
                    .map(str::trim)
                    .filter(|href| {
                        let lower = href.to_ascii_lowercase();
                        (lower.starts_with("https://") || lower.starts_with("http://"))
                            && !href.contains(char::is_whitespace)
                    })
                    .map(|href| self.document.link_index(href));
            }
            "ol" => open.counter = Some(0),
            "li" => {
                let depth = self
                    .stack
                    .iter()
                    .filter(|open| open.name == "ul" || open.name == "ol")
                    .count();
                let marker = match self
                    .stack
                    .iter_mut()
                    .rev()
                    .find(|open| open.name == "ul" || open.name == "ol")
                {
                    Some(Open {
                        counter: Some(counter),
                        ..
                    }) => {
                        *counter += 1;
                        format!("{counter}. ")
                    }
                    _ => "\u{2022} ".to_owned(),
                };
                let indent = "   ".repeat(depth.saturating_sub(1));
                self.runs.push(Run {
                    text: format!("{indent}{marker}"),
                    link: None,
                });
            }
            _ => {}
        }
        if !void && !closed {
            self.stack.push(open);
        }
    }

    fn close(&mut self, name: &str) {
        let Some(at) = self.stack.iter().rposition(|open| open.name == name) else {
            // A closing tag for nothing that is open, which mail is full of.
            if name == "p" && self.hidden_at.is_none() {
                self.finish_block(false);
                self.blank = true;
            }
            return;
        };
        if self.hidden_at.is_none() {
            if let Some(blank) = block_spacing(name) {
                self.finish_block(false);
                self.blank |= blank;
            }
        }
        self.stack.truncate(at);
        if self
            .hidden_at
            .is_some_and(|hidden| hidden >= self.stack.len())
        {
            self.hidden_at = None;
        }
    }

    fn text(&mut self, text: &str) {
        if self.hidden_at.is_some() {
            return;
        }
        if self.stack.iter().any(|open| open.name == "pre") {
            let mut lines = text.split('\n').peekable();
            while let Some(line) = lines.next() {
                let line = strip_invisible(line);
                if !line.is_empty() {
                    self.push(&line);
                }
                if lines.peek().is_some() {
                    self.finish_block(true);
                }
            }
            return;
        }
        for piece in text.split(|character: char| character.is_whitespace()) {
            let piece = strip_invisible(piece);
            if piece.is_empty() {
                if !self.runs.is_empty() {
                    self.space = true;
                }
                continue;
            }
            self.word(&piece);
            self.space = true;
        }
        if !text.ends_with(char::is_whitespace) {
            self.space = false;
        }
    }

    /// Attaches the pending space to whichever side is not a link so underlines stay on link words.
    fn word(&mut self, word: &str) {
        let link = self.link();
        if self.space {
            if let Some(last) = self.runs.last_mut() {
                if last.link == link || last.link.is_none() {
                    last.text.push(' ');
                } else {
                    self.runs.push(Run {
                        text: " ".to_owned(),
                        link,
                    });
                }
            }
        }
        self.space = false;
        self.push(word);
    }

    fn link(&self) -> Option<usize> {
        self.stack.iter().rev().find_map(|open| open.link)
    }

    fn push(&mut self, text: &str) {
        let link = self.link();
        match self.runs.last_mut() {
            Some(run) if run.link == link => run.text.push_str(text),
            _ => self.runs.push(Run {
                text: text.to_owned(),
                link,
            }),
        }
    }

    fn quote(&self) -> u8 {
        let depth = self
            .stack
            .iter()
            .filter(|open| open.name == "blockquote")
            .count();
        u8::try_from(depth.min(8)).unwrap_or(8)
    }

    /// End the block being gathered. `forced` ends it even when it holds
    /// nothing, which is what two `<br>` in a row are for.
    fn finish_block(&mut self, forced: bool) {
        let has_text = self.runs.iter().any(|run| !run.text.trim().is_empty());
        if !has_text && !forced {
            self.runs.clear();
            self.space = false;
            return;
        }
        if has_text && self.blank {
            self.document.blocks.push(Block::default());
        }
        self.blank = false;
        let heading = self
            .stack
            .iter()
            .any(|open| matches!(open.name.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6"));
        let preformatted = self.stack.iter().any(|open| open.name == "pre");
        let mut runs = std::mem::take(&mut self.runs);
        if let Some(first) = runs.first_mut().filter(|_| !preformatted) {
            let trimmed = first.text.trim_start_matches(' ').to_owned();
            first.text = trimmed;
        }
        if let Some(last) = runs.last_mut() {
            let trimmed = last.text.trim_end().to_owned();
            last.text = trimmed;
        }
        runs.retain(|run| !run.text.is_empty());
        self.document.blocks.push(Block {
            runs,
            quote: self.quote(),
            style: if heading { Style::Heading } else { Style::Body },
        });
        self.space = false;
    }
}

/// A word without disposable formatting characters, retaining semantic joiners.
fn strip_invisible(text: &str) -> String {
    text.chars()
        .filter(|character| !markup::is_invisible(*character))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::{Document, Layout, Look, Style};
    use crate::find_bar::{occurrences, Options};
    use crate::text::Text;

    const LIMIT: usize = 600_000;

    fn texts(document: &Document) -> Vec<String> {
        document.blocks.iter().map(super::Block::text).collect()
    }

    #[test]
    fn html_paragraphs_breaks_and_lists_become_blocks() {
        let document = Document::from_html(
            "<html><head><title>T</title><style>p{}</style></head><body>\
             <p>First   paragraph\nwraps.</p><p>Second<br>line</p>\
             <ul><li>one</li><li>two</li></ul><ol><li>a</li><li>b</li></ol></body></html>",
            LIMIT,
        );
        assert_eq!(
            texts(&document),
            [
                "First paragraph wraps.",
                "",
                "Second",
                "line",
                "",
                "\u{2022} one",
                "\u{2022} two",
                "",
                "1. a",
                "2. b"
            ]
        );
        assert!(!document.limited);
    }

    #[test]
    fn html_links_become_runs_that_lead_somewhere() {
        let document = Document::from_html(
            "<p>Read <a href=\"https://example.com/post\">the <b>post</b></a> or \
             <a href=\"javascript:alert(1)\">this</a>.</p>",
            LIMIT,
        );
        let runs = &document.blocks[0].runs;
        assert_eq!(runs[0].text, "Read ");
        assert_eq!(runs[1].text, "the post");
        assert_eq!(runs[1].link, Some(0));
        assert_eq!(runs[2].text, " or this.");
        assert_eq!(runs[2].link, None);
        assert_eq!(document.links, ["https://example.com/post"]);
    }

    #[test]
    fn the_language_html_declares_before_its_first_word_reaches_the_layout() {
        for (html, expected) in [
            (
                "<html lang='ja'><body><p>直す</p></body></html>",
                Some("ja"),
            ),
            (
                "<html><head><title>x</title></head><body lang=\"zh-TW\">直</body></html>",
                Some("zh-TW"),
            ),
            ("<div lang='ko'><p>直</p></div>", Some("ko")),
            ("<html xml:lang='ja'><p>直</p></html>", Some("ja")),
            // A language stated after the text began is a passage's, not
            // the document's.
            ("<p>直</p><p lang='ja'>す</p>", None),
            ("<html lang='日本語'><p>直</p></html>", None),
            ("<p>直</p>", None),
        ] {
            let document = Document::from_html(html, usize::MAX);
            assert_eq!(document.language.as_deref(), expected, "{html}");
            let text = Text::new().unwrap();
            let layout = Layout::wrap(&text, &document, 400, &Look::standard());
            assert_eq!(layout.language.as_deref(), expected, "{html}");
        }
    }

    #[test]
    fn hidden_html_stays_hidden() {
        let document = Document::from_html(
            "<div style=\"display: none; max-height:0\">Preview text&zwnj;&nbsp;&zwnj;&zwj;</div>\
             <span hidden>also hidden</span><p>Visible</p>",
            LIMIT,
        );
        assert_eq!(texts(&document), ["Visible"]);
        assert_eq!(document.plain_text(), "Visible\n");
    }

    #[test]
    fn semantic_joiners_survive_html_copy_and_search() {
        let persian = "می\u{200c}روم";
        let emoji = "👩\u{200d}🔬";
        let words = format!("{persian} {emoji}");
        let text = Text::new().expect("the shared font");
        let look = Look::standard();
        for (html, expected) in [
            (format!("<p>{words}</p>"), words.clone()),
            (format!("<pre>{words}</pre>"), words.clone()),
            ("<p>می&zwnj;روم 👩&zwj;🔬</p>".to_owned(), words.clone()),
            (format!("<img alt=\"{words}\">"), format!("[{words}]")),
        ] {
            let document = Document::from_html(&html, LIMIT);
            assert_eq!(texts(&document), std::slice::from_ref(&expected));
            assert_eq!(document.plain_text(), format!("{expected}\n"));
            let layout = Layout::wrap(&text, &document, 800, &look);
            let findable = layout.findable();
            assert_eq!(findable.text, expected);
            for needle in [persian, emoji] {
                let found = occurrences(&findable.text, needle, Options::default());
                assert_eq!(found.len(), 1);
                assert_eq!(&findable.text[found[0].clone()], needle);
            }
        }
    }

    #[test]
    fn script_end_tag_prefixes_never_expose_script_strings_or_links() {
        let document = Document::from_html(
            "<div><script>var s='</scripture></div><a href=\"https://example.invalid/\">visible</a>';</script></div><p>actual</p>",
            LIMIT,
        );
        assert_eq!(texts(&document), ["actual"]);
        assert!(document.links.is_empty());
    }

    #[test]
    fn an_unclosed_hidden_element_ends_with_its_parent() {
        let document = Document::from_html(
            "<td><span style=\"display:none\">gone</td><td>kept</td>",
            LIMIT,
        );
        assert_eq!(texts(&document), ["kept"]);
    }

    #[test]
    fn pictures_show_their_alternative_text_and_nothing_is_fetched() {
        let document = Document::from_html(
            "<p><img src=\"https://tracker.example/p.gif\" alt=\"\">\
             <a href=\"https://shop.example\"><img src=\"logo.png\" alt=\"Shop logo\"></a></p>",
            LIMIT,
        );
        assert_eq!(texts(&document), ["[Shop logo]"]);
        assert_eq!(document.blocks[0].runs[0].link, Some(0));
        assert!(document.figures.is_empty());
    }

    #[test]
    fn long_image_descriptions_wrap_and_remain_available_to_copy_and_search() {
        let alt = format!(
            "{}end of description",
            "A detailed chart description. ".repeat(8)
        );
        assert!(alt.chars().count() > 120);
        let document = Document::from_html(
            &format!(
                "<p><a href=\"https://example.com/chart\"><img src=\"https://example.com/chart.png\" alt=\"  {alt}  \n\"></a>\
                 <img hidden alt=\"Hidden description\"><img alt=\" \t\n \"></p>"
            ),
            LIMIT,
        );
        let expected = format!("[{alt}]");
        assert_eq!(document.blocks[0].runs.len(), 1);
        assert_eq!(document.blocks[0].runs[0].text, expected);
        assert_eq!(document.blocks[0].runs[0].link, Some(0));
        assert_eq!(document.plain_text(), format!("{expected}\n"));
        assert!(document.figures.is_empty());
        let text = Text::new().expect("the shared font");
        let layout = Layout::wrap(&text, &document, 160, &Look::standard());
        assert!(layout.lines.len() > 1);
        let findable = layout.findable();
        assert_eq!(findable.text, expected);
        let found = occurrences(&findable.text, "end of description", Options::default());
        assert_eq!(found.len(), 1);
        assert_eq!(&findable.text[found[0].clone()], "end of description");
        assert!(layout
            .lines
            .iter()
            .flat_map(|line| &line.segments)
            .all(|segment| segment.link == Some(0)));
    }

    #[test]
    fn blockquotes_are_quote_depth_and_headings_are_headings() {
        let document = Document::from_html(
            "<h2>Title</h2><blockquote><p>quoted</p><blockquote>deeper</blockquote></blockquote>\
             <pre>line one\n  line two</pre><hr>",
            LIMIT,
        );
        assert_eq!(document.blocks[0].style, Style::Heading);
        assert_eq!(document.blocks[0].text(), "Title");
        let quoted = document
            .blocks
            .iter()
            .find(|block| block.text() == "quoted")
            .unwrap();
        assert_eq!(quoted.quote, 1);
        let deeper = document
            .blocks
            .iter()
            .find(|block| block.text() == "deeper")
            .unwrap();
        assert_eq!(deeper.quote, 2);
        assert!(texts(&document).contains(&"  line two".to_owned()));
        assert_eq!(document.blocks.last().unwrap().style, Style::Rule);
    }

    #[test]
    fn a_large_page_and_one_large_token_are_kept_in_full() {
        let html = "<p>word word word word</p>".repeat(100);
        let document = Document::from_html(&html, 200);
        assert!(!document.limited);
        assert_eq!(
            document
                .blocks
                .iter()
                .filter(|block| !block.is_blank())
                .count(),
            100
        );
        let text = "x".repeat(600_001);
        let document = Document::from_html(&format!("<p>{text}</p><p>last</p>"), 200);
        assert_eq!(document.blocks[0].text(), text);
        assert_eq!(document.blocks.last().unwrap().text(), "last");
        assert!(!document.limited);
    }
}
