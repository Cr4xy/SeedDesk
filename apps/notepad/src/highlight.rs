//! JSON is stateless per line; most other languages precompute per-line Carries once per revision
//! from the top so row rendering reads only its own line.
//! Uses fast heuristic lexing rather than a full parser (Reel lives in crate::reel, table grammars
//! in crate::grammar).

use std::ops::Range;

use crate::document::{Document, Version};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Syntax {
    #[default]
    Plain,
    Json,
    Markdown,
    Rust,
    Python,
    Toml,
    Shell,
    /// C and C++.
    C,
    Glsl,
    Wgsl,
    Make,
    /// Sections of `name=value`: systemd units, desktop entries.
    Ini,
    /// XML and HTML.
    Xml,
    JavaScript,
    /// TypeScript, and the JSX of either language.
    TypeScript,
    Go,
    Css,
    Scss,
    Sql,
    Diff,
    Lua,
    /// SeedDesk's own demo scripts.
    Footage,
    /// Video Editor's films.
    Reel,
    Yaml,
    /// Settings of no known format.
    Settings,
    /// Files of which only the `#` comments are coloured.
    Comments,
}

const TELLING_LINES: usize = 32;

impl Syntax {
    /// Every kind, as a list to choose from shows them: the ones named in plain words, then the
    /// languages by name.
    pub const ALL: [Self; 26] = [
        Self::Plain,
        Self::Comments,
        Self::Settings,
        Self::C,
        Self::Css,
        Self::Diff,
        Self::Footage,
        Self::Glsl,
        Self::Go,
        Self::Ini,
        Self::JavaScript,
        Self::Json,
        Self::Lua,
        Self::Make,
        Self::Markdown,
        Self::Python,
        Self::Reel,
        Self::Rust,
        Self::Scss,
        Self::Shell,
        Self::Sql,
        Self::Toml,
        Self::TypeScript,
        Self::Wgsl,
        Self::Xml,
        Self::Yaml,
    ];

    /// What the window calls this kind. A language's own name is the same in every language.
    pub fn name(self) -> &'static str {
        match self {
            Self::Plain => crate::messages::text("Plain text"),
            Self::Comments => crate::messages::text("Comments only"),
            Self::Settings => crate::messages::text("Settings"),
            Self::C => "C / C++",
            Self::Css => "CSS",
            Self::Diff => "Diff",
            Self::Footage => "Footage",
            Self::Glsl => "GLSL",
            Self::Go => "Go",
            Self::Ini => "INI",
            Self::JavaScript => "JavaScript",
            Self::Json => "JSON",
            Self::Lua => "Lua",
            Self::Make => "Makefile",
            Self::Markdown => "Markdown",
            Self::Python => "Python",
            Self::Reel => "Reel",
            Self::Rust => "Rust",
            Self::Scss => "SCSS",
            Self::Shell => "Shell",
            Self::Sql => "SQL",
            Self::Toml => "TOML",
            Self::TypeScript => "TypeScript",
            Self::Wgsl => "WGSL",
            Self::Xml => "XML / HTML",
            Self::Yaml => "YAML",
        }
    }

    pub fn of_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        let lower = lower.rsplit('/').next().unwrap_or("");
        match lower {
            "makefile" | "gnumakefile" => return Self::Make,
            "cargo.lock" | "poetry.lock" | "uv.lock" => return Self::Toml,
            "flake.lock" => return Self::Json,
            ".gitignore" | ".dockerignore" | ".ignore" | ".gitattributes" => return Self::Comments,
            ".editorconfig" | ".gitconfig" | ".gitmodules" => return Self::Ini,
            // What a package runs when it is installed or removed.
            ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | "pkgbuild" | "post" | "pre"
            | "postun" | "preun" | "pre_install" | "post_install" | "pre_upgrade"
            | "post_upgrade" | "pre_remove" | "post_remove" => return Self::Shell,
            _ => {}
        }
        let Some((_, extension)) = lower.rsplit_once('.') else {
            let script = ["preinst", "postinst", "prerm", "postrm"]
                .iter()
                .any(|script| lower.ends_with(script));
            return if script { Self::Shell } else { Self::Plain };
        };
        match extension {
            "json" | "jsonc" | "geojson" | "jsonl" | "ndjson" | "webmanifest" => Self::Json,
            "md" | "markdown" | "mdown" | "mkd" => Self::Markdown,
            "rs" => Self::Rust,
            "py" | "pyw" | "pyi" => Self::Python,
            "toml" => Self::Toml,
            "sh" | "bash" | "zsh" => Self::Shell,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => Self::C,
            "glsl" | "vert" | "frag" | "comp" | "geom" => Self::Glsl,
            "wgsl" => Self::Wgsl,
            "mk" | "mak" => Self::Make,
            "ini" | "service" | "socket" | "target" | "timer" | "mount" | "path" | "slice"
            | "desktop" => Self::Ini,
            "xml" | "policy" | "svg" | "html" | "htm" | "xhtml" => Self::Xml,
            "js" | "mjs" | "cjs" => Self::JavaScript,
            "ts" | "tsx" | "mts" | "cts" | "jsx" => Self::TypeScript,
            "go" => Self::Go,
            "css" => Self::Css,
            "scss" => Self::Scss,
            "sql" => Self::Sql,
            "patch" | "diff" => Self::Diff,
            "lua" => Self::Lua,
            "footage" => Self::Footage,
            "reel" => Self::Reel,
            "yml" | "yaml" => Self::Yaml,
            "conf" | "rules" => Self::Settings,
            _ => Self::Plain,
        }
    }

    /// What starts a comment that runs to the end of its line, for the kinds that have one.
    pub const fn line_comment(self) -> Option<&'static str> {
        Some(match self {
            Self::Rust
            | Self::C
            | Self::Glsl
            | Self::Wgsl
            | Self::JavaScript
            | Self::TypeScript
            | Self::Go
            | Self::Scss
            | Self::Reel => "//",
            Self::Python
            | Self::Toml
            | Self::Shell
            | Self::Make
            | Self::Ini
            | Self::Footage
            | Self::Yaml
            | Self::Settings
            | Self::Comments => "#",
            Self::Lua | Self::Sql => "--",
            Self::Plain | Self::Json | Self::Markdown | Self::Xml | Self::Css | Self::Diff => {
                return None
            }
        })
    }

    pub fn of_document(name: &str, document: &Document) -> Self {
        let named = Self::of_name(name);
        let extension = name.rsplit_once('.').map(|(_, extension)| extension);
        match named {
            Self::Plain => {}
            Self::Settings => {
                let Some(line) = Self::telling_lines(document).next() else {
                    return named;
                };
                return if line.starts_with("polkit.") {
                    Self::JavaScript
                } else if extension != Some("conf") || line.ends_with(['[', '{']) {
                    named
                } else if line.starts_with('[') || line.contains('=') {
                    Self::Ini
                } else {
                    named
                };
            }
            _ => return named,
        }
        if extension.is_some_and(|extension| extension.eq_ignore_ascii_case("txt")) {
            return named;
        }
        if let Some(command) = document.line(0).strip_prefix("#!") {
            return Self::of_interpreter(command);
        }
        // PAM's files are named for the service they are read for.
        let pam = extension.is_none()
            && Self::telling_lines(document).next().is_some_and(|line| {
                let mut words = line.split_ascii_whitespace();
                matches!(
                    words.next().map(|word| word.trim_start_matches('-')),
                    Some("auth" | "account" | "password" | "session")
                ) && words.next().is_some_and(|word| {
                    word.starts_with('[')
                        || matches!(
                            word,
                            "required"
                                | "requisite"
                                | "sufficient"
                                | "optional"
                                | "include"
                                | "substack"
                        )
                })
            });
        if pam {
            Self::Comments
        } else {
            named
        }
    }

    fn telling_lines(document: &Document) -> impl Iterator<Item = &str> {
        (0..document.line_count().min(TELLING_LINES))
            .map(|index| document.line(index).trim())
            .filter(|line| !line.is_empty() && !line.starts_with(['#', ';']))
            .filter(|line| !line.starts_with("//"))
    }

    fn of_interpreter(command: &str) -> Self {
        let mut words = command.split_ascii_whitespace();
        let program = |word: &str| word.rsplit('/').next().unwrap_or("").to_owned();
        let mut name = words.next().map(program).unwrap_or_default();
        if name == "env" {
            name = words
                .find(|word| !word.starts_with('-') && !word.contains('='))
                .map(program)
                .unwrap_or_default();
        }
        match name
            .trim_end_matches(|character: char| character.is_ascii_digit() || character == '.')
        {
            "sh" | "bash" | "dash" | "zsh" | "ksh" => Self::Shell,
            "python" => Self::Python,
            "node" => Self::JavaScript,
            "deno" | "ts-node" | "tsx" => Self::TypeScript,
            "lua" | "luajit" => Self::Lua,
            "make" => Self::Make,
            _ => Self::Plain,
        }
    }

    /// The kind a Markdown code fence's language names, either by its name or
    /// by its files' extension: `rust`, `rs`, `python`, `py`, `json`.
    pub fn of_language(language: &str) -> Self {
        let word = language
            .trim()
            .split(|character: char| character.is_whitespace() || character == ',')
            .next()
            .unwrap_or("")
            .trim_start_matches('{')
            .trim_start_matches('.')
            .to_ascii_lowercase();
        match word.as_str() {
            "rust" => Self::Rust,
            "python" | "python3" | "py3" => Self::Python,
            "shell" | "console" => Self::Shell,
            "c++" => Self::C,
            "make" | "makefile" => Self::Make,
            "javascript" => Self::JavaScript,
            "typescript" => Self::TypeScript,
            "golang" => Self::Go,
            _ => Self::of_name(&format!("x.{word}")),
        }
    }

    pub const fn is_coloured(self) -> bool {
        !matches!(self, Self::Plain)
    }

    const fn carries(self) -> bool {
        matches!(
            self,
            Self::Rust
                | Self::Python
                | Self::Markdown
                | Self::Toml
                | Self::C
                | Self::Glsl
                | Self::Wgsl
                | Self::Xml
                | Self::JavaScript
                | Self::TypeScript
                | Self::Go
                | Self::Css
                | Self::Scss
                | Self::Sql
                | Self::Lua
                | Self::Reel
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Key,
    String,
    Number,
    /// `true`, `false`, `null`, `None` and names written in capitals.
    Literal,
    Punctuation,
    Comment,
    /// Something JSON has no place for.
    Invalid,
    Keyword,
    /// A capitalised name or one of the types a language is built with.
    Type,
    Function,
    /// A macro, an attribute, a decorator or a lifetime.
    Annotation,
}

impl Token {
    /// Every kind of piece, in the order they are declared.
    pub const ALL: [Self; 11] = [
        Self::Key,
        Self::String,
        Self::Number,
        Self::Literal,
        Self::Punctuation,
        Self::Comment,
        Self::Invalid,
        Self::Keyword,
        Self::Type,
        Self::Function,
        Self::Annotation,
    ];
}

/// What a line starts inside. `F` is the Markdown code block around it, which cannot itself hold
/// another: the state kept for a block's own language has [`Never`] there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Carry<F = Fence> {
    #[default]
    Nothing,
    /// A block comment, nested this deep where a language nests them.
    BlockComment(u16),
    /// A Rust string, which a line break does not end.
    String,
    /// A Rust raw string, closed by a quote and this many `#`.
    RawString(u8),
    /// A Python or TOML string closed by three of this quote.
    TripleQuoted(u8),
    Template,
    /// A Lua string or comment, closed by `]]`.
    LongBracket {
        comment: bool,
    },
    Tag,
    Fence(F),
}

/// A Markdown code block, closed by at least `length` of this mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fence {
    pub mark: u8,
    pub length: u8,
    pub syntax: Syntax,
    /// What the block's own language has open.
    pub inside: Carry<Never>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Never {}

impl<F> Carry<F> {
    fn or_fence<G>(self, fence: impl FnOnce(F) -> Carry<G>) -> Carry<G> {
        match self {
            Self::Nothing => Carry::Nothing,
            Self::BlockComment(depth) => Carry::BlockComment(depth),
            Self::String => Carry::String,
            Self::RawString(hashes) => Carry::RawString(hashes),
            Self::TripleQuoted(quote) => Carry::TripleQuoted(quote),
            Self::Template => Carry::Template,
            Self::LongBracket { comment } => Carry::LongBracket { comment },
            Self::Tag => Carry::Tag,
            Self::Fence(inner) => fence(inner),
        }
    }
}

impl Fence {
    /// Colour one line of the block as its own language, and the block as the next line finds it.
    pub fn line(self, line: &str) -> (Vec<(Range<usize>, Token)>, Self) {
        let (pieces, next) = self::line(
            self.syntax,
            line,
            self.inside.or_fence(|never| match never {}),
        );
        let inside = next.or_fence(|_| Carry::Nothing);
        (pieces, Self { inside, ..self })
    }
}

/// The largest text whose lines are followed from the top for what each one
/// starts inside. Past this every line is coloured as if nothing were open
/// above it, so an edit never costs a read of a text this long or longer.
pub const CARRIED_BYTES: usize = 4 * 1024 * 1024;

/// What each line of one document starts inside, found from the top as far
/// down as has been asked for, for one version of its text.
#[derive(Debug, Default)]
pub struct Carries {
    key: Option<(Version, Syntax, bool)>,
    starts: Vec<Carry>,
    lines: Vec<String>,
    validated: usize,
    inputs: Vec<Carry>,
    #[cfg(test)]
    scans: usize,
}

impl Carries {
    /// Returns how line of document is highlighted (Syntax, Carry).
    /// In patch diffs, lines without an excerpt number are plain metadata/hunk headers and reset
    /// Carry to Nothing because hunks are non-contiguous.
    pub fn at(
        &mut self,
        document: &Document,
        syntax: Syntax,
        line: usize,
        excerpt: Option<&[Option<usize>]>,
    ) -> (Syntax, Carry) {
        let metadata = |index: usize| {
            excerpt.is_some_and(|numbers| numbers.get(index).is_some_and(Option::is_none))
        };
        if metadata(line) {
            return (Syntax::Plain, Carry::Nothing);
        }
        if !syntax.carries() || document.text().len() > CARRIED_BYTES {
            return (syntax, Carry::Nothing);
        }
        let key = (document.version(), syntax, excerpt.is_some());
        if self.key != Some(key) {
            // Captured patch metadata is external to the document, so excerpt mode rebuilds rather
            // than reusing hunks.
            if self.key.is_none_or(|(_, old_syntax, old_excerpt)| {
                old_syntax != syntax || old_excerpt || excerpt.is_some()
            }) {
                self.starts.clear();
                self.starts.push(Carry::Nothing);
                self.lines.clear();
                self.inputs.clear();
            }
            self.starts.truncate(document.line_count() + 1);
            self.lines.truncate(document.line_count());
            self.inputs.truncate(document.line_count());
            self.validated = 0;
            self.key = Some(key);
        }
        let mut pieces = Vec::new();
        while self.validated < line.min(document.line_count().saturating_sub(1)) {
            let index = self.validated;
            let source = document.line(index);
            if self.inputs.get(index) != self.starts.get(index)
                || self.lines.get(index).is_none_or(|old| old != source)
            {
                // A changed line invalidates its successor's state, but an
                // unchanged successor with equal input can retain its result.
                let next = if metadata(index) {
                    Carry::Nothing
                } else {
                    #[cfg(test)]
                    {
                        self.scans += 1;
                    }
                    coloured(syntax, source, self.starts[index], &mut pieces)
                };
                pieces.clear();
                if index < self.lines.len() {
                    self.lines[index] = source.to_owned();
                } else {
                    self.lines.push(source.to_owned());
                }
                if index < self.inputs.len() {
                    self.inputs[index] = self.starts[index];
                } else {
                    self.inputs.push(self.starts[index]);
                }
                if let Some(old_next) = self.starts.get_mut(index + 1) {
                    *old_next = next;
                } else {
                    self.starts.push(next);
                }
            }
            self.validated += 1;
        }
        (syntax, self.starts.get(line).copied().unwrap_or_default())
    }
}

/// Returns ordered token byte-range spans for one line and its outgoing Carry; omitted spans use
/// the plain colour.
pub fn line(syntax: Syntax, line: &str, carry: Carry) -> (Vec<(Range<usize>, Token)>, Carry) {
    let mut pieces = Vec::new();
    let carry = coloured(syntax, line, carry, &mut pieces);
    // An empty line inside an open comment or string colours nothing.
    pieces.retain(|(range, _)| !range.is_empty());
    (pieces, carry)
}

fn coloured(
    syntax: Syntax,
    line: &str,
    carry: Carry,
    pieces: &mut Vec<(Range<usize>, Token)>,
) -> Carry {
    match syntax {
        Syntax::Json => {
            *pieces = json_line(line);
            Carry::Nothing
        }
        Syntax::Rust => rust_line(line, carry, pieces),
        Syntax::Python => python_line(line, carry, pieces),
        Syntax::Reel => crate::reel::line(line, carry, pieces),
        Syntax::Css | Syntax::Scss => crate::css::line(line, carry, syntax == Syntax::Scss, pieces),
        Syntax::Plain => Carry::Nothing,
        _ => crate::grammar::line(syntax, line, carry, pieces),
    }
}

pub fn json_line(line: &str) -> Vec<(Range<usize>, Token)> {
    let bytes = line.as_bytes();
    let mut pieces = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        match byte {
            b' ' | b'\t' | b'\r' => at += 1,
            b'"' => {
                let start = at;
                at += 1;
                while at < bytes.len() {
                    match bytes[at] {
                        b'\\' => at += 2,
                        b'"' => {
                            at += 1;
                            break;
                        }
                        _ => at += 1,
                    }
                }
                let end = at.min(bytes.len());
                let rest = line[end..].trim_start();
                let token = if rest.starts_with(':') {
                    Token::Key
                } else {
                    Token::String
                };
                pieces.push((start..end, token));
                at = end;
            }
            b'{' | b'}' | b'[' | b']' | b':' | b',' => {
                pieces.push((at..at + 1, Token::Punctuation));
                at += 1;
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                pieces.push((at..bytes.len(), Token::Comment));
                at = bytes.len();
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                let end = line[at + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |index| at + 2 + index + 2);
                pieces.push((at..end, Token::Comment));
                at = end;
            }
            b'-' | b'0'..=b'9' => {
                let start = at;
                at += 1;
                while at < bytes.len()
                    && matches!(bytes[at], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                {
                    at += 1;
                }
                pieces.push((start..at, Token::Number));
            }
            _ => {
                let start = at;
                let word_end = line[at..]
                    .find(|character: char| !character.is_ascii_alphanumeric())
                    .map_or(bytes.len(), |index| at + index);
                if word_end > start {
                    let token = match &line[start..word_end] {
                        "true" | "false" | "null" => Token::Literal,
                        _ => Token::Invalid,
                    };
                    pieces.push((start..word_end, token));
                    at = word_end;
                } else {
                    let width = line[at..].chars().next().map_or(1, char::len_utf8);
                    pieces.push((at..at + width, Token::Invalid));
                    at += width;
                }
            }
        }
    }
    pieces
}

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "self", "Self", "static", "struct", "super", "trait", "type", "union", "unsafe",
    "use", "where", "while", "yield",
];

const RUST_PRIMITIVES: &[&str] = &[
    "bool", "char", "str", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64",
    "u128", "usize", "f32", "f64",
];

const PYTHON_KEYWORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
];

/// Whether a byte can stand in a name. Every byte of a character beyond
/// ASCII can, so a name never ends inside a character.
pub const fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

pub const fn is_name_start(byte: u8) -> bool {
    is_name_byte(byte) && !byte.is_ascii_digit()
}

pub fn name_end(bytes: &[u8], from: usize) -> usize {
    bytes[from..]
        .iter()
        .position(|byte| !is_name_byte(*byte))
        .map_or(bytes.len(), |length| from + length)
}

/// Where a quoted string whose text starts at `from` ends, just past its
/// closing quote, and whether that quote is on this line at all.
pub fn quoted_end(bytes: &[u8], from: usize, quote: u8) -> (usize, bool) {
    let mut at = from;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            byte if byte == quote => return (at + 1, true),
            _ => at += 1,
        }
    }
    (bytes.len(), false)
}

pub fn number_end(bytes: &[u8], start: usize) -> usize {
    let radix = bytes[start] == b'0'
        && matches!(
            bytes.get(start + 1),
            Some(b'x' | b'X' | b'o' | b'O' | b'b' | b'B')
        );
    let mut point = false;
    let mut at = start + 1;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte.is_ascii_alphanumeric() || byte == b'_' {
            at += 1;
        } else if byte == b'.'
            && !point
            && !radix
            && bytes.get(at + 1).is_some_and(u8::is_ascii_digit)
        {
            point = true;
            at += 1;
        } else if matches!(byte, b'+' | b'-') && !radix && matches!(bytes[at - 1], b'e' | b'E') {
            at += 1;
        } else {
            break;
        }
    }
    at
}

/// Where a nesting block comment whose text starts at `from` ends, just past
/// its last `*/`, and how deeply it is still open when the line ends first.
pub fn block_comment_end(bytes: &[u8], from: usize, mut depth: u16) -> (usize, u16) {
    let mut at = from;
    while at < bytes.len() {
        match (bytes[at], bytes.get(at + 1)) {
            (b'/', Some(b'*')) => {
                depth = depth.saturating_add(1);
                at += 2;
            }
            (b'*', Some(b'/')) => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return (at, 0);
                }
            }
            _ => at += 1,
        }
    }
    (bytes.len(), depth)
}

fn raw_string_end(bytes: &[u8], from: usize, hashes: u8) -> Option<usize> {
    let hashes = usize::from(hashes);
    (from..bytes.len()).find_map(|at| {
        let closes = bytes[at] == b'"'
            && bytes.len() > at + hashes
            && bytes[at + 1..=at + hashes].iter().all(|byte| *byte == b'#');
        closes.then_some(at + 1 + hashes)
    })
}

/// Where a Rust character literal starting with the quote at `quote` ends,
/// when it is one rather than a lifetime.
fn rust_character_end(line: &str, quote: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    if bytes.get(quote + 1) == Some(&b'\\') {
        let (end, closed) = quoted_end(bytes, quote + 1, b'\'');
        return closed.then_some(end);
    }
    let width = line[quote + 1..].chars().next()?.len_utf8();
    (bytes.get(quote + 1 + width) == Some(&b'\'')).then_some(quote + 2 + width)
}

pub fn capitalised(word: &str) -> Option<Token> {
    if !word.starts_with(|character: char| character.is_ascii_uppercase()) {
        return None;
    }
    let constant = word.len() > 1
        && word
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
    Some(if constant {
        Token::Literal
    } else {
        Token::Type
    })
}

fn rust_line(line: &str, carry: Carry, pieces: &mut Vec<(Range<usize>, Token)>) -> Carry {
    let bytes = line.as_bytes();
    let mut at = 0;
    match carry {
        Carry::BlockComment(depth) => {
            let (end, open) = block_comment_end(bytes, 0, depth);
            pieces.push((0..end, Token::Comment));
            if open > 0 {
                return Carry::BlockComment(open);
            }
            at = end;
        }
        Carry::String => {
            let (end, closed) = quoted_end(bytes, 0, b'"');
            pieces.push((0..end, Token::String));
            if !closed {
                return Carry::String;
            }
            at = end;
        }
        Carry::RawString(hashes) => {
            let Some(end) = raw_string_end(bytes, 0, hashes) else {
                pieces.push((0..bytes.len(), Token::String));
                return carry;
            };
            pieces.push((0..end, Token::String));
            at = end;
        }
        _ => {}
    }
    let mut previous = "";
    while at < bytes.len() {
        let byte = bytes[at];
        let next = bytes.get(at + 1).copied();
        if matches!(byte, b' ' | b'\t' | b'\r') {
            at += 1;
            continue;
        }
        let word = previous;
        previous = "";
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
            b'"' => {
                let (end, closed) = quoted_end(bytes, at + 1, b'"');
                pieces.push((at..end, Token::String));
                if !closed {
                    return Carry::String;
                }
                at = end;
            }
            b'\'' => {
                if let Some(end) = rust_character_end(line, at) {
                    pieces.push((at..end, Token::String));
                    at = end;
                } else if next.is_some_and(is_name_start) {
                    let end = name_end(bytes, at + 1);
                    pieces.push((at..end, Token::Annotation));
                    at = end;
                } else {
                    at += 1;
                }
            }
            b'#' if next == Some(b'[')
                || (next == Some(b'!') && bytes.get(at + 2) == Some(&b'[')) =>
            {
                // An attribute's opening and the path it names; what it is
                // given inside the brackets is coloured as ever.
                let open = if next == Some(b'[') { at + 2 } else { at + 3 };
                let end = open
                    + bytes[open..]
                        .iter()
                        .position(|byte| !is_name_byte(*byte) && *byte != b':')
                        .unwrap_or(bytes.len() - open);
                pieces.push((at..end, Token::Annotation));
                at = end;
            }
            b'0'..=b'9' => {
                let end = number_end(bytes, at);
                pieces.push((at..end, Token::Number));
                at = end;
            }
            _ if is_name_start(byte) => {
                let start = at;
                let end = name_end(bytes, at);
                let name = &line[start..end];
                let after = bytes.get(end).copied();
                at = end;
                // Prefixed literals: b'x', b"…", c"…", r"…", r#"…"#, br#"…"#.
                if name == "b" && after == Some(b'\'') {
                    if let Some(close) = rust_character_end(line, end) {
                        pieces.push((start..close, Token::String));
                        at = close;
                        continue;
                    }
                }
                if matches!(name, "b" | "c") && after == Some(b'"') {
                    let (close, closed) = quoted_end(bytes, end + 1, b'"');
                    pieces.push((start..close, Token::String));
                    if !closed {
                        return Carry::String;
                    }
                    at = close;
                    continue;
                }
                if matches!(name, "r" | "br" | "cr") && matches!(after, Some(b'"' | b'#')) {
                    let hashes = bytes[end..]
                        .iter()
                        .take_while(|byte| **byte == b'#')
                        .count();
                    if bytes.get(end + hashes) == Some(&b'"') {
                        let hashes = u8::try_from(hashes).unwrap_or(u8::MAX);
                        let Some(close) =
                            raw_string_end(bytes, end + usize::from(hashes) + 1, hashes)
                        else {
                            pieces.push((start..bytes.len(), Token::String));
                            return Carry::RawString(hashes);
                        };
                        pieces.push((start..close, Token::String));
                        at = close;
                        continue;
                    }
                    if name == "r"
                        && hashes == 1
                        && bytes.get(end + 1).is_some_and(|b| is_name_start(*b))
                    {
                        // A raw identifier, r#type, is a plain name.
                        at = name_end(bytes, end + 1);
                        continue;
                    }
                }
                if after == Some(b'!') && bytes.get(end + 1) != Some(&b'=') {
                    pieces.push((start..end + 1, Token::Annotation));
                    at = end + 1;
                    continue;
                }
                let token = if RUST_KEYWORDS.contains(&name) {
                    Some(Token::Keyword)
                } else if matches!(name, "true" | "false") {
                    Some(Token::Literal)
                } else if RUST_PRIMITIVES.contains(&name) {
                    Some(Token::Type)
                } else if let Some(token) = capitalised(name) {
                    Some(token)
                } else if word == "fn" || after == Some(b'(') || line[end..].starts_with("::<") {
                    Some(Token::Function)
                } else {
                    None
                };
                if let Some(token) = token {
                    pieces.push((start..end, token));
                }
                previous = name;
            }
            _ => at += 1,
        }
    }
    Carry::Nothing
}

/// Where a string closed by three of `quote` ends, when it does on this line. `escapes` says
/// whether a backslash keeps the character after it from closing the string.
pub fn triple_quoted_end(bytes: &[u8], from: usize, quote: u8, escapes: bool) -> Option<usize> {
    let mut at = from;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if escapes => at += 2,
            byte if byte == quote && bytes[at..].starts_with(&[quote; 3]) => return Some(at + 3),
            _ => at += 1,
        }
    }
    None
}

/// Highlights a Python string from prefix start and quote open; returns Ok(end) if closed on this
/// line or Err(Carry) if a triple-quoted string stays open.
///
/// A raw string ends where an ordinary one does: its backslashes stay in the text, and yet a quote
/// behind an odd number of them does not close it, so `r"\\"` is whole and `r"\"` is still open.
fn python_string(
    bytes: &[u8],
    start: usize,
    open: usize,
    pieces: &mut Vec<(Range<usize>, Token)>,
) -> Result<usize, Carry> {
    let quote = bytes[open];
    if bytes[open..].starts_with(&[quote; 3]) {
        let Some(end) = triple_quoted_end(bytes, open + 3, quote, true) else {
            pieces.push((start..bytes.len(), Token::String));
            return Err(Carry::TripleQuoted(quote));
        };
        pieces.push((start..end, Token::String));
        Ok(end)
    } else {
        // A one-quote string a line break cuts off stops there.
        let (end, _) = quoted_end(bytes, open + 1, quote);
        pieces.push((start..end, Token::String));
        Ok(end)
    }
}

/// Whether a name right before a quote belongs to the string, in either case: `r`, `b`, `u`, `f`
/// or `t` alone, or `r` together with one of `b`, `f` and `t`, in either order.
fn is_python_prefix(name: &str) -> bool {
    let lower = |byte: u8| byte.to_ascii_lowercase();
    match *name.as_bytes() {
        [one] => matches!(lower(one), b'r' | b'b' | b'u' | b'f' | b't'),
        [one, two] => {
            let pair = (lower(one), lower(two));
            matches!(
                pair,
                (b'r', b'b' | b'f' | b't') | (b'b' | b'f' | b't', b'r')
            )
        }
        _ => false,
    }
}

fn python_line(line: &str, carry: Carry, pieces: &mut Vec<(Range<usize>, Token)>) -> Carry {
    let bytes = line.as_bytes();
    let mut at = 0;
    if let Carry::TripleQuoted(quote) = carry {
        let Some(end) = triple_quoted_end(bytes, 0, quote, true) else {
            pieces.push((0..bytes.len(), Token::String));
            return carry;
        };
        pieces.push((0..end, Token::String));
        at = end;
    }
    let indent = bytes
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t'))
        .unwrap_or(bytes.len());
    // A soft keyword, `match` or `case`, opens a block: its line ends in a colon.
    let opens_block = line.trim_end().ends_with(':');
    let mut previous = "";
    while at < bytes.len() {
        let byte = bytes[at];
        if matches!(byte, b' ' | b'\t' | b'\r') {
            at += 1;
            continue;
        }
        let word = previous;
        previous = "";
        match byte {
            b'#' => {
                pieces.push((at..bytes.len(), Token::Comment));
                break;
            }
            b'"' | b'\'' => match python_string(bytes, at, at, pieces) {
                Ok(end) => at = end,
                Err(carry) => return carry,
            },
            b'@' if at == indent => {
                let end = at
                    + 1
                    + bytes[at + 1..]
                        .iter()
                        .position(|byte| !is_name_byte(*byte) && *byte != b'.')
                        .unwrap_or(bytes.len() - at - 1);
                pieces.push((at..end, Token::Annotation));
                at = end;
            }
            b'0'..=b'9' => {
                let end = number_end(bytes, at);
                pieces.push((at..end, Token::Number));
                at = end;
            }
            _ if is_name_start(byte) => {
                let start = at;
                let end = name_end(bytes, at);
                let name = &line[start..end];
                let after = bytes.get(end).copied();
                at = end;
                if is_python_prefix(name) && matches!(after, Some(b'"' | b'\'')) {
                    match python_string(bytes, start, end, pieces) {
                        Ok(close) => at = close,
                        Err(carry) => return carry,
                    }
                    continue;
                }
                let token = if PYTHON_KEYWORDS.contains(&name)
                    || (matches!(name, "match" | "case") && start == indent && opens_block)
                {
                    Some(Token::Keyword)
                } else if matches!(name, "True" | "False" | "None") {
                    Some(Token::Literal)
                } else if word == "class" {
                    Some(Token::Type)
                } else if let Some(token) = capitalised(name) {
                    Some(token)
                } else if word == "def" || after == Some(b'(') {
                    Some(Token::Function)
                } else {
                    None
                };
                if let Some(token) = token {
                    pieces.push((start..end, token));
                }
                previous = name;
            }
            _ => at += 1,
        }
    }
    Carry::Nothing
}

#[cfg(test)]
mod tests {
    use super::{json_line, Carries, Carry, Syntax, Token};

    #[test]
    fn the_kind_of_a_file_is_read_from_its_name() {
        assert_eq!(Syntax::of_name("package.json"), Syntax::Json);
        assert_eq!(Syntax::of_name("SETTINGS.JSONC"), Syntax::Json);
        assert_eq!(Syntax::of_name("README.md"), Syntax::Markdown);
        assert_eq!(Syntax::of_name("notes.txt"), Syntax::Plain);
        assert_eq!(Syntax::of_name("main.rs"), Syntax::Rust);
        assert_eq!(Syntax::of_name("setup.py"), Syntax::Python);
        assert_eq!(Syntax::of_name("stubs.pyi"), Syntax::Python);
        assert_eq!(
            Syntax::of_name("json"),
            Syntax::Plain,
            "no extension at all"
        );
        for (name, syntax) in [
            ("Cargo.toml", Syntax::Toml),
            ("Cargo.lock", Syntax::Toml),
            ("run.sh", Syntax::Shell),
            ("kernel-postinst", Syntax::Shell),
            ("src/main.cpp", Syntax::C),
            ("blur.frag", Syntax::Glsl),
            ("blur.wgsl", Syntax::Wgsl),
            ("src/Makefile", Syntax::Make),
            ("app.mk", Syntax::Make),
            ("seeddesk.service", Syntax::Ini),
            ("shell.xml", Syntax::Xml),
            ("a.policy", Syntax::Xml),
            ("a.js", Syntax::JavaScript),
            ("a.patch", Syntax::Diff),
            ("a.lua", Syntax::Lua),
            ("a.footage", Syntax::Footage),
            ("Film.REEL", Syntax::Reel),
            ("a.yml", Syntax::Yaml),
            (".gitignore", Syntax::Comments),
            ("a.ts", Syntax::TypeScript),
            ("a.TSX", Syntax::TypeScript),
            ("a.mts", Syntax::TypeScript),
            ("a.cts", Syntax::TypeScript),
            ("a.jsx", Syntax::TypeScript),
            ("main.go", Syntax::Go),
            ("a.css", Syntax::Css),
            ("a.scss", Syntax::Scss),
            ("a.sql", Syntax::Sql),
        ] {
            assert_eq!(Syntax::of_name(name), syntax, "{name}");
        }
    }

    #[test]
    fn a_name_that_does_not_say_leaves_it_to_the_first_lines() {
        for (name, text, syntax) in [
            ("login", "#!/usr/bin/python3 -I\n", Syntax::Python),
            ("run", "#!/usr/bin/env -S bash -e\n", Syntax::Shell),
            ("notes.txt", "#!/bin/sh\n", Syntax::Plain),
            ("notes", "account of the day\n", Syntax::Plain),
            ("unlock", "# a\n\nauth requisite x.so\n", Syntax::Comments),
            ("a.rules", "// a\npolkit.addRule(\n", Syntax::JavaScript),
            ("b.rules", "ACTION==\"add\"\n", Syntax::Settings),
            ("a.conf", "# a\n[Unit]\n", Syntax::Ini),
            ("b.conf", "kernel.x = 1\n", Syntax::Ini),
            ("c.conf", "access.rules = [\n", Syntax::Settings),
            ("d.conf", "", Syntax::Settings),
        ] {
            let document = crate::document::Document::new(text, crate::document::LineEnding::Lf);
            assert_eq!(Syntax::of_document(name, &document), syntax, "{name}");
        }
    }

    fn tokens(line: &str) -> Vec<(&str, Token)> {
        json_line(line)
            .into_iter()
            .map(|(range, token)| (&line[range], token))
            .collect()
    }

    #[test]
    fn a_member_name_is_told_apart_from_a_string_value() {
        assert_eq!(
            tokens(r#"  "name" : "Notepad","#),
            vec![
                ("\"name\"", Token::Key),
                (":", Token::Punctuation),
                ("\"Notepad\"", Token::String),
                (",", Token::Punctuation),
            ]
        );
    }

    #[test]
    fn numbers_literals_and_escapes_are_each_their_own_piece() {
        assert_eq!(
            tokens(r#"[-1.5e3, true, null, "a \"quoted\" word"]"#),
            vec![
                ("[", Token::Punctuation),
                ("-1.5e3", Token::Number),
                (",", Token::Punctuation),
                ("true", Token::Literal),
                (",", Token::Punctuation),
                ("null", Token::Literal),
                (",", Token::Punctuation),
                ("\"a \\\"quoted\\\" word\"", Token::String),
                ("]", Token::Punctuation),
            ]
        );
    }

    #[test]
    fn what_json_has_no_place_for_is_marked_and_comments_are_allowed() {
        assert_eq!(
            tokens("  undefined // why"),
            vec![("undefined", Token::Invalid), ("// why", Token::Comment)]
        );
        assert_eq!(
            tokens(r#""open string"#),
            vec![("\"open string", Token::String)],
            "a string cut off by the end of the line stops there"
        );
        assert_eq!(tokens("ä"), vec![("ä", Token::Invalid)]);
    }

    #[test]
    fn a_code_fence_names_its_language_or_its_extension() {
        assert_eq!(Syntax::of_language("rust"), Syntax::Rust);
        assert_eq!(Syntax::of_language("rust,ignore"), Syntax::Rust);
        assert_eq!(Syntax::of_language(" Python "), Syntax::Python);
        assert_eq!(Syntax::of_language("py"), Syntax::Python);
        assert_eq!(Syntax::of_language("json"), Syntax::Json);
        assert_eq!(Syntax::of_language("sh"), Syntax::Shell);
        assert_eq!(Syntax::of_language("toml"), Syntax::Toml);
        assert_eq!(Syntax::of_language("text"), Syntax::Plain);
        for (language, syntax) in [
            ("ts", Syntax::TypeScript),
            ("typescript", Syntax::TypeScript),
            ("tsx", Syntax::TypeScript),
            ("jsx", Syntax::TypeScript),
            ("go", Syntax::Go),
            ("golang", Syntax::Go),
            ("css", Syntax::Css),
            ("scss", Syntax::Scss),
            ("SQL", Syntax::Sql),
        ] {
            assert_eq!(Syntax::of_language(language), syntax, "{language}");
        }
        assert_eq!(Syntax::of_language(""), Syntax::Plain);
    }

    use crate::test_support::highlight_pieces as carried;

    fn code(syntax: Syntax, text: &str) -> (Vec<(&str, Token)>, Carry) {
        carried(syntax, text, Carry::Nothing)
    }

    #[test]
    fn rust_words_types_and_calls_are_told_apart() {
        assert_eq!(
            code(Syntax::Rust, "pub fn main() -> Result<Vec<u8>, Error> {"),
            (
                vec![
                    ("pub", Token::Keyword),
                    ("fn", Token::Keyword),
                    ("main", Token::Function),
                    ("Result", Token::Type),
                    ("Vec", Token::Type),
                    ("u8", Token::Type),
                    ("Error", Token::Type),
                ],
                Carry::Nothing
            )
        );
        assert_eq!(
            code(
                Syntax::Rust,
                "let total = items.iter().sum::<u32>() + MAX_ITEMS;"
            )
            .0,
            vec![
                ("let", Token::Keyword),
                ("iter", Token::Function),
                ("sum", Token::Function),
                ("u32", Token::Type),
                ("MAX_ITEMS", Token::Literal),
            ]
        );
    }

    #[test]
    fn rust_literals_macros_attributes_and_lifetimes_are_coloured() {
        assert_eq!(
            code(
                Syntax::Rust,
                r#"let (a, b, n) = (b'x', '\'', 1_000u32 + 0xff - 1.5e-3); println!("{n}"); // done"#
            )
            .0,
            vec![
                ("let", Token::Keyword),
                ("b'x'", Token::String),
                ("'\\''", Token::String),
                ("1_000u32", Token::Number),
                ("0xff", Token::Number),
                ("1.5e-3", Token::Number),
                ("println!", Token::Annotation),
                ("\"{n}\"", Token::String),
                ("// done", Token::Comment),
            ]
        );
        assert_eq!(
            code(
                Syntax::Rust,
                "#[derive(Debug)] struct View<'a> { text: &'a str, at: 'é' }"
            )
            .0,
            vec![
                ("#[derive", Token::Annotation),
                ("Debug", Token::Type),
                ("struct", Token::Keyword),
                ("View", Token::Type),
                ("'a", Token::Annotation),
                ("'a", Token::Annotation),
                ("str", Token::Type),
                ("'é'", Token::String),
            ]
        );
        assert_eq!(
            code(
                Syntax::Rust,
                r##"let r#type = r#"a "quoted" word"#; if a != b {}"##
            )
            .0,
            vec![
                ("let", Token::Keyword),
                (r##"r#"a "quoted" word"#"##, Token::String),
                ("if", Token::Keyword),
            ],
            "a raw identifier is a plain name, and != is no macro"
        );
    }

    #[test]
    fn a_rust_comment_or_string_can_run_on_to_later_lines() {
        assert_eq!(
            code(Syntax::Rust, "let a = 1; /* outer /* inner */ still"),
            (
                vec![
                    ("let", Token::Keyword),
                    ("1", Token::Number),
                    ("/* outer /* inner */ still", Token::Comment),
                ],
                Carry::BlockComment(1)
            )
        );
        assert_eq!(
            carried(
                Syntax::Rust,
                "fn in comment */ fn after()",
                Carry::BlockComment(1)
            ),
            (
                vec![
                    ("fn in comment */", Token::Comment),
                    ("fn", Token::Keyword),
                    ("after", Token::Function),
                ],
                Carry::Nothing
            )
        );
        assert_eq!(
            code(Syntax::Rust, r#"let text = "first line"#),
            (
                vec![("let", Token::Keyword), ("\"first line", Token::String)],
                Carry::String
            )
        );
        assert_eq!(
            carried(Syntax::Rust, r#"second \" line"; x"#, Carry::String).0,
            vec![(r#"second \" line""#, Token::String)]
        );
        assert_eq!(
            carried(Syntax::Rust, "", Carry::BlockComment(2)),
            (vec![], Carry::BlockComment(2)),
            "an empty line inside a comment colours nothing and keeps it open"
        );
        assert_eq!(
            code(Syntax::Rust, r###"let text = r##"opens"###).1,
            Carry::RawString(2)
        );
        assert_eq!(
            carried(
                Syntax::Rust,
                r###"not "# yet"## + 1"###,
                Carry::RawString(2)
            )
            .0,
            vec![
                (r###"not "# yet"##"###, Token::String),
                ("1", Token::Number)
            ]
        );
    }

    #[test]
    fn python_words_definitions_and_decorators_are_coloured() {
        assert_eq!(
            code(Syntax::Python, "    @functools.cache"),
            (
                vec![("@functools.cache", Token::Annotation)],
                Carry::Nothing
            )
        );
        assert_eq!(
            code(
                Syntax::Python,
                "def greet(name: str = None) -> Greeting:  # hi"
            )
            .0,
            vec![
                ("def", Token::Keyword),
                ("greet", Token::Function),
                ("None", Token::Literal),
                ("Greeting", Token::Type),
                ("# hi", Token::Comment),
            ]
        );
        assert_eq!(
            code(Syntax::Python, "class base(object): pass").0,
            vec![
                ("class", Token::Keyword),
                ("base", Token::Type),
                ("pass", Token::Keyword),
            ]
        );
        assert_eq!(
            code(
                Syntax::Python,
                r#"x = f"{a!r}" + rb'\x00' + 0x1F + 3.5j if a @ b else 'it\'s'"#
            )
            .0,
            vec![
                (r#"f"{a!r}""#, Token::String),
                (r"rb'\x00'", Token::String),
                ("0x1F", Token::Number),
                ("3.5j", Token::Number),
                ("if", Token::Keyword),
                ("else", Token::Keyword),
                (r"'it\'s'", Token::String),
            ]
        );
        assert_eq!(
            code(Syntax::Python, "match command:").0,
            vec![("match", Token::Keyword)],
            "a soft keyword opening a block"
        );
        assert_eq!(
            code(Syntax::Python, "match = re.match(text)").0,
            vec![("match", Token::Function)],
            "the same word as an ordinary name"
        );
    }

    #[test]
    fn a_raw_python_string_ends_at_the_quote_an_even_number_of_backslashes_stands_before() {
        for prefix in ["r", "R", "rb", "bR", "Br", "fr", "rF"] {
            for (text, whole) in [
                (r#""\\""#, true),
                (r#""foo\\""#, true),
                (r"'\\\\'", true),
                (r#""a\"b""#, true),
                (r#""foo\" + 1"#, false),
                (r"'\\\' + 1", false),
                (r#""""a\\""""#, true),
                (r#""""a\""""#, false),
            ] {
                let line = format!("{prefix}{text}");
                let (found, open) = code(Syntax::Python, &line);
                assert_eq!(found, [(line.as_str(), Token::String)], "{line}");
                let triple = text.starts_with("\"\"\"");
                assert_eq!(open == Carry::Nothing, whole || !triple, "{line}");
                let after = format!("{line} if");
                let closed = code(Syntax::Python, &after).0.len() == 2;
                assert_eq!(closed, whole, "{after}");
            }
        }
        assert_eq!(
            code(Syntax::Python, "bar'x'").0,
            [("'x'", Token::String)],
            "a name that is no prefix stays a name"
        );
    }

    #[test]
    fn every_syntax_has_a_name_of_its_own_and_is_listed_once() {
        let mut names: Vec<&str> = Syntax::ALL.iter().map(|syntax| syntax.name()).collect();
        assert_eq!(names[0], "Plain text");
        assert!(names[3..].is_sorted_by_key(|name| name.to_ascii_lowercase()));
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), Syntax::ALL.len());
    }

    #[test]
    fn a_python_triple_quoted_string_runs_on_to_its_closing_quotes() {
        assert_eq!(
            code(Syntax::Python, r#"    """Greet someone, if asked."#),
            (
                vec![(r#""""Greet someone, if asked."#, Token::String)],
                Carry::TripleQuoted(b'"')
            )
        );
        assert_eq!(
            carried(
                Syntax::Python,
                "    for while # not code",
                Carry::TripleQuoted(b'"')
            ),
            (
                vec![("    for while # not code", Token::String)],
                Carry::TripleQuoted(b'"')
            )
        );
        assert_eq!(
            carried(
                Syntax::Python,
                r#"''' still """ + str(1)"#,
                Carry::TripleQuoted(b'"')
            ),
            (
                vec![
                    (r#"''' still """"#, Token::String),
                    ("str", Token::Function),
                    ("1", Token::Number),
                ],
                Carry::Nothing
            )
        );
        assert_eq!(
            code(Syntax::Python, "x = '''one line''' or 'cut off").0,
            vec![
                ("'''one line'''", Token::String),
                ("or", Token::Keyword),
                ("'cut off", Token::String),
            ]
        );
    }

    #[test]
    fn what_each_line_starts_inside_is_followed_from_the_top_for_each_version() {
        let mut document = crate::document::Document::new(
            "def f():\n    \"\"\"Doc\n    more\n    \"\"\"\n    return 1\n",
            crate::document::LineEnding::Lf,
        );
        let mut carries = Carries::default();
        assert_eq!(
            carries.at(&document, Syntax::Python, 4, None).1,
            Carry::Nothing
        );
        assert_eq!(
            carries.at(&document, Syntax::Python, 2, None).1,
            Carry::TripleQuoted(b'"')
        );
        assert_eq!(
            carries.at(&document, Syntax::Python, 3, None).1,
            Carry::TripleQuoted(b'"')
        );
        assert_eq!(
            carries.at(&document, Syntax::Python, 99, None).1,
            Carry::Nothing
        );
        assert_eq!(
            carries.at(&document, Syntax::Plain, 2, None).1,
            Carry::Nothing,
            "plain text carries nothing"
        );

        document.place_caret(0, false);
        document.insert("'''\n");
        assert_eq!(
            carries.at(&document, Syntax::Python, 1, None).1,
            Carry::TripleQuoted(b'\''),
            "an edit is followed from the top again"
        );
    }

    #[test]
    fn a_patch_s_metadata_is_plain_and_each_hunk_starts_with_nothing_open() {
        let document = crate::document::Document::new(
            "diff --git a/x.py b/x.py\n@@ -1,2 +1,2 @@\n\"\"\"open\n@@ -9 +9 @@\nif done:",
            crate::document::LineEnding::Lf,
        );
        let numbers = [None, None, Some(1), None, Some(9)];
        let mut carries = Carries::default();
        assert_eq!(
            carries.at(&document, Syntax::Python, 0, Some(&numbers)),
            (Syntax::Plain, Carry::Nothing),
            "the patch's metadata"
        );
        assert_eq!(
            carries.at(&document, Syntax::Python, 3, Some(&numbers)),
            (Syntax::Plain, Carry::Nothing),
            "a hunk header, though a string the hunk above opened is still open"
        );
        assert_eq!(
            carries.at(&document, Syntax::Python, 4, Some(&numbers)),
            (Syntax::Python, Carry::Nothing),
            "the next hunk's code"
        );
        assert_eq!(
            carries.at(&document, Syntax::Python, 4, None),
            (Syntax::Python, Carry::TripleQuoted(b'"')),
            "the same text read as one file"
        );
    }
}

#[cfg(test)]
mod incremental_tests {
    use super::*;
    #[test]
    fn a_plain_edit_reuses_later_states_but_changed_comments_propagate() {
        let mut document = Document::new(
            &"fn sample() {}\n".repeat(2048),
            crate::document::LineEnding::Lf,
        );
        let mut cached = Carries::default();
        cached.at(&document, Syntax::Rust, 2048, None);
        assert_eq!(cached.scans, 2048);
        document.insert(" ");
        cached.at(&document, Syntax::Rust, 2048, None);
        assert_eq!(cached.scans, 2049);
        document.insert("/*");
        assert_eq!(
            cached.at(&document, Syntax::Rust, 2048, None).1,
            Carry::BlockComment(1)
        );
        assert_eq!(cached.starts, {
            let mut fresh = Carries::default();
            fresh.at(&document, Syntax::Rust, 2048, None);
            fresh.starts
        });
        assert!(document.undo());
        assert_eq!(
            cached.at(&document, Syntax::Rust, 2048, None).1,
            Carry::Nothing
        );
        document.insert("\n");
        let mut fresh = Carries::default();
        assert_eq!(
            cached.at(&document, Syntax::Rust, 2049, None),
            fresh.at(&document, Syntax::Rust, 2049, None)
        );
    }
}
