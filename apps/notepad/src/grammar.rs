//! Table-driven single-pass line highlighter: linear per line with no cross-line lookahead, trading
//! corner-case accuracy for speed. XML, Makefiles, Markdown, and patches use dedicated readers
//! instead.

use std::ops::Range;

use crate::highlight::{
    capitalised, is_name_byte, is_name_start, name_end, number_end, quoted_end, triple_quoted_end,
    Carry, Fence, Syntax, Token,
};

type Pieces = Vec<(Range<usize>, Token)>;

/// What stands between a name and the value it is given.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Keys {
    None,
    /// `name = value`, wherever it stands on the line.
    Equals,
    /// `name=value` with nothing between, as a shell assigns.
    TightEquals,
    /// `name = value`, for the first name of a line alone.
    FirstEquals,
    Colon,
}

/// What a language is made of. The word lists are sorted.
pub struct Grammar {
    line_comments: &'static [&'static str],
    /// A comment starts only at the start of a line or after a blank.
    spaced_comments: bool,
    block_comments: bool,
    quotes: &'static [u8],
    triple_quotes: bool,
    /// Text between backticks runs on to later lines.
    templates: bool,
    /// A backslash between backticks escapes nothing.
    raw_templates: bool,
    /// `[[ … ]]` and `--[[ … ]]` run on to later lines.
    long_brackets: bool,
    /// A backslash inside `'…'` escapes nothing.
    raw_single_quotes: bool,
    /// What a name can hold besides letters, digits and `_`.
    name_bytes: &'static [u8],
    keys: Keys,
    /// A line starting with `[` names a section.
    sections: bool,
    /// `$name` and `${name}`.
    variables: bool,
    /// This byte before a name marks it, at the start of a line when the
    /// flag says so: `#include`, `@group`.
    marker: Option<(u8, bool)>,
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    literals: &'static [&'static str],
    /// A name before `(` is a call, and a capitalised one a type.
    code: bool,
    /// A capitalised name before `(` is a call as well.
    capital_calls: bool,
    /// The words above, which are written small there, count however they are written. How a name
    /// is written then says nothing about it.
    ignore_case: bool,
}

const BASE: Grammar = Grammar {
    line_comments: &["#"],
    spaced_comments: true,
    block_comments: false,
    quotes: b"\"'",
    triple_quotes: false,
    templates: false,
    raw_templates: false,
    long_brackets: false,
    raw_single_quotes: false,
    name_bytes: b"",
    keys: Keys::None,
    sections: false,
    variables: false,
    marker: None,
    keywords: &[],
    types: &[],
    literals: &["false", "true"],
    code: false,
    capital_calls: false,
    ignore_case: false,
};

const BRACES: Grammar = Grammar {
    line_comments: &["//"],
    spaced_comments: false,
    block_comments: true,
    code: true,
    ..BASE
};

static TOML: Grammar = Grammar {
    spaced_comments: false,
    triple_quotes: true,
    raw_single_quotes: true,
    name_bytes: b"-.",
    keys: Keys::Equals,
    sections: true,
    ..BASE
};

static SHELL: Grammar = Grammar {
    raw_single_quotes: true,
    name_bytes: b"-./",
    keys: Keys::TightEquals,
    variables: true,
    keywords: &[
        "break", "case", "continue", "declare", "do", "done", "elif", "else", "esac", "eval",
        "exec", "exit", "export", "fi", "for", "function", "if", "in", "local", "readonly",
        "return", "set", "shift", "source", "then", "trap", "unset", "until", "while",
    ],
    ..BASE
};

static MAKE: Grammar = Grammar {
    name_bytes: b"-./",
    quotes: b"\"",
    variables: true,
    keywords: MAKE_WORDS,
    literals: &[],
    ..BASE
};

const MAKE_WORDS: &[&str] = &[
    "-include", "define", "else", "endef", "endif", "export", "ifdef", "ifeq", "ifndef", "ifneq",
    "include", "override", "sinclude", "unexport", "vpath",
];

static C: Grammar = Grammar {
    marker: Some((b'#', true)),
    keywords: &[
        "alignas",
        "alignof",
        "asm",
        "auto",
        "break",
        "case",
        "catch",
        "class",
        "co_await",
        "co_return",
        "co_yield",
        "concept",
        "const",
        "const_cast",
        "consteval",
        "constexpr",
        "constinit",
        "continue",
        "decltype",
        "default",
        "delete",
        "do",
        "dynamic_cast",
        "else",
        "enum",
        "explicit",
        "extern",
        "final",
        "for",
        "friend",
        "goto",
        "if",
        "inline",
        "mutable",
        "namespace",
        "new",
        "noexcept",
        "operator",
        "override",
        "private",
        "protected",
        "public",
        "register",
        "reinterpret_cast",
        "requires",
        "restrict",
        "return",
        "sizeof",
        "static",
        "static_assert",
        "static_cast",
        "struct",
        "switch",
        "template",
        "this",
        "thread_local",
        "throw",
        "try",
        "typedef",
        "typeid",
        "typename",
        "union",
        "using",
        "virtual",
        "volatile",
        "while",
    ],
    types: &[
        "bool",
        "char",
        "char16_t",
        "char32_t",
        "char8_t",
        "double",
        "float",
        "int",
        "int16_t",
        "int32_t",
        "int64_t",
        "int8_t",
        "intptr_t",
        "long",
        "ptrdiff_t",
        "short",
        "signed",
        "size_t",
        "ssize_t",
        "uint16_t",
        "uint32_t",
        "uint64_t",
        "uint8_t",
        "uintptr_t",
        "unsigned",
        "void",
        "wchar_t",
    ],
    literals: &["false", "nullptr", "true"],
    ..BRACES
};

static GLSL: Grammar = Grammar {
    marker: Some((b'#', true)),
    quotes: b"",
    keywords: &[
        "attribute",
        "break",
        "buffer",
        "case",
        "centroid",
        "coherent",
        "const",
        "continue",
        "default",
        "discard",
        "do",
        "else",
        "flat",
        "for",
        "highp",
        "if",
        "in",
        "inout",
        "invariant",
        "layout",
        "lowp",
        "mediump",
        "noperspective",
        "out",
        "precise",
        "precision",
        "readonly",
        "return",
        "sample",
        "shared",
        "smooth",
        "struct",
        "switch",
        "uniform",
        "varying",
        "volatile",
        "while",
        "writeonly",
    ],
    types: &[
        "bool",
        "bvec2",
        "bvec3",
        "bvec4",
        "double",
        "dvec2",
        "dvec3",
        "dvec4",
        "float",
        "int",
        "ivec2",
        "ivec3",
        "ivec4",
        "mat2",
        "mat3",
        "mat4",
        "sampler2D",
        "sampler3D",
        "samplerCube",
        "samplerExternalOES",
        "uint",
        "uvec2",
        "uvec3",
        "uvec4",
        "vec2",
        "vec3",
        "vec4",
        "void",
    ],
    ..BRACES
};

static WGSL: Grammar = Grammar {
    marker: Some((b'@', false)),
    quotes: b"",
    keywords: &[
        "alias",
        "break",
        "case",
        "const",
        "const_assert",
        "continue",
        "continuing",
        "default",
        "diagnostic",
        "discard",
        "else",
        "enable",
        "fn",
        "for",
        "if",
        "let",
        "loop",
        "override",
        "requires",
        "return",
        "struct",
        "switch",
        "var",
        "while",
    ],
    types: &[
        "array",
        "atomic",
        "bool",
        "f16",
        "f32",
        "i32",
        "mat2x2",
        "mat3x3",
        "mat4x4",
        "ptr",
        "sampler",
        "texture_2d",
        "u32",
        "vec2",
        "vec2f",
        "vec2i",
        "vec2u",
        "vec3",
        "vec3f",
        "vec3i",
        "vec3u",
        "vec4",
        "vec4f",
        "vec4i",
        "vec4u",
    ],
    ..BRACES
};

const JAVASCRIPT: Grammar = Grammar {
    templates: true,
    name_bytes: b"$",
    marker: Some((b'@', false)),
    keywords: &[
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "debugger",
        "default",
        "delete",
        "do",
        "else",
        "export",
        "extends",
        "finally",
        "for",
        "function",
        "get",
        "if",
        "import",
        "in",
        "instanceof",
        "let",
        "new",
        "of",
        "return",
        "set",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "try",
        "typeof",
        "var",
        "void",
        "while",
        "with",
        "yield",
    ],
    literals: &["Infinity", "NaN", "false", "null", "true", "undefined"],
    ..BRACES
};

/// JavaScript's words and the ones TypeScript adds to them.
static TYPESCRIPT: Grammar = Grammar {
    keywords: &[
        "abstract",
        "accessor",
        "as",
        "asserts",
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "debugger",
        "declare",
        "default",
        "delete",
        "do",
        "else",
        "enum",
        "export",
        "extends",
        "finally",
        "for",
        "from",
        "function",
        "get",
        "if",
        "implements",
        "import",
        "in",
        "infer",
        "instanceof",
        "interface",
        "is",
        "keyof",
        "let",
        "module",
        "namespace",
        "new",
        "of",
        "out",
        "override",
        "private",
        "protected",
        "public",
        "readonly",
        "return",
        "satisfies",
        "set",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "try",
        "type",
        "typeof",
        "unique",
        "using",
        "var",
        "void",
        "while",
        "with",
        "yield",
    ],
    types: &[
        "any", "bigint", "boolean", "never", "number", "object", "string", "symbol", "unknown",
    ],
    ..JAVASCRIPT
};

static GO: Grammar = Grammar {
    templates: true,
    raw_templates: true,
    capital_calls: true,
    keywords: &[
        "break",
        "case",
        "chan",
        "const",
        "continue",
        "default",
        "defer",
        "else",
        "fallthrough",
        "for",
        "func",
        "go",
        "goto",
        "if",
        "import",
        "interface",
        "map",
        "package",
        "range",
        "return",
        "select",
        "struct",
        "switch",
        "type",
        "var",
    ],
    types: &[
        "any",
        "bool",
        "byte",
        "comparable",
        "complex128",
        "complex64",
        "error",
        "float32",
        "float64",
        "int",
        "int16",
        "int32",
        "int64",
        "int8",
        "rune",
        "string",
        "uint",
        "uint16",
        "uint32",
        "uint64",
        "uint8",
        "uintptr",
    ],
    literals: &["false", "iota", "nil", "true"],
    ..BRACES
};

/// The words most databases share. A backslash in a string is a character like any other, as the
/// standard has it.
static SQL: Grammar = Grammar {
    line_comments: &["--"],
    quotes: b"\"'`",
    raw_single_quotes: true,
    marker: Some((b'@', false)),
    ignore_case: true,
    keywords: &[
        "add",
        "all",
        "alter",
        "analyze",
        "and",
        "any",
        "as",
        "asc",
        "begin",
        "between",
        "by",
        "cascade",
        "case",
        "cast",
        "check",
        "collate",
        "column",
        "commit",
        "conflict",
        "constraint",
        "create",
        "cross",
        "current",
        "database",
        "declare",
        "default",
        "delete",
        "desc",
        "distinct",
        "do",
        "drop",
        "each",
        "else",
        "end",
        "escape",
        "except",
        "exec",
        "execute",
        "exists",
        "explain",
        "fetch",
        "first",
        "following",
        "for",
        "foreign",
        "from",
        "full",
        "function",
        "grant",
        "group",
        "having",
        "if",
        "ignore",
        "ilike",
        "in",
        "index",
        "inner",
        "insert",
        "instead",
        "intersect",
        "into",
        "is",
        "isnull",
        "join",
        "key",
        "language",
        "last",
        "lateral",
        "left",
        "like",
        "limit",
        "loop",
        "materialized",
        "merge",
        "natural",
        "no",
        "not",
        "nothing",
        "notnull",
        "nulls",
        "of",
        "offset",
        "on",
        "only",
        "or",
        "order",
        "outer",
        "over",
        "partition",
        "preceding",
        "primary",
        "procedure",
        "recursive",
        "references",
        "rename",
        "replace",
        "restrict",
        "return",
        "returning",
        "returns",
        "revoke",
        "right",
        "rollback",
        "row",
        "rows",
        "savepoint",
        "schema",
        "select",
        "sequence",
        "set",
        "similar",
        "some",
        "table",
        "temp",
        "temporary",
        "then",
        "to",
        "transaction",
        "trigger",
        "truncate",
        "unbounded",
        "union",
        "unique",
        "update",
        "using",
        "values",
        "view",
        "when",
        "where",
        "window",
        "with",
        "without",
    ],
    types: &[
        "bigint",
        "binary",
        "bit",
        "blob",
        "boolean",
        "bytea",
        "char",
        "character",
        "date",
        "datetime",
        "decimal",
        "double",
        "float",
        "int",
        "integer",
        "interval",
        "json",
        "jsonb",
        "money",
        "nchar",
        "numeric",
        "nvarchar",
        "precision",
        "real",
        "serial",
        "smallint",
        "text",
        "time",
        "timestamp",
        "timestamptz",
        "tinyint",
        "uuid",
        "varbinary",
        "varchar",
        "varying",
    ],
    literals: &["false", "null", "true"],
    ..BRACES
};

static LUA: Grammar = Grammar {
    line_comments: &["--"],
    spaced_comments: false,
    long_brackets: true,
    keywords: &[
        "and", "break", "do", "else", "elseif", "end", "for", "function", "goto", "if", "in",
        "local", "not", "or", "repeat", "return", "then", "until", "while",
    ],
    literals: &["false", "nil", "true"],
    code: true,
    ..BASE
};

static INI: Grammar = Grammar {
    line_comments: &["#", ";"],
    quotes: b"\"",
    name_bytes: b"-./",
    keys: Keys::FirstEquals,
    sections: true,
    literals: &["false", "no", "off", "on", "true", "yes"],
    ..BASE
};

static YAML: Grammar = Grammar {
    name_bytes: b"-./",
    keys: Keys::Colon,
    literals: &[
        "False", "True", "false", "no", "null", "off", "on", "true", "yes", "~",
    ],
    ..BASE
};

static FOOTAGE: Grammar = Grammar {
    quotes: b"\"",
    name_bytes: b"-",
    keywords: &[
        "app",
        "appearance",
        "ask",
        "chat",
        "click",
        "control",
        "display",
        "double-click",
        "drag",
        "file",
        "glide",
        "high-contrast",
        "key",
        "keyboard",
        "lead-in",
        "mark",
        "middle-click",
        "move",
        "new-chat",
        "open",
        "pointer",
        "press",
        "progress",
        "reduced-motion",
        "release",
        "reply",
        "right-click",
        "seed",
        "text-size",
        "theme",
        "type",
        "wait",
        "window",
    ],
    literals: &["hidden", "off", "on", "shown"],
    ..BASE
};

/// Settings in no one format: comments, strings and numbers.
static SETTINGS: Grammar = Grammar {
    quotes: b"\"",
    name_bytes: b"-./",
    ..BASE
};

/// Files of which only the comments are worth telling apart.
static COMMENTS: Grammar = Grammar {
    quotes: b"",
    literals: &[],
    ..BASE
};

fn grammar(syntax: Syntax) -> Option<&'static Grammar> {
    Some(match syntax {
        Syntax::Toml => &TOML,
        Syntax::Shell => &SHELL,
        Syntax::C => &C,
        Syntax::Glsl => &GLSL,
        Syntax::Wgsl => &WGSL,
        Syntax::JavaScript => &JAVASCRIPT,
        Syntax::TypeScript => &TYPESCRIPT,
        Syntax::Go => &GO,
        Syntax::Sql => &SQL,
        Syntax::Lua => &LUA,
        Syntax::Ini => &INI,
        Syntax::Yaml => &YAML,
        Syntax::Footage => &FOOTAGE,
        Syntax::Settings => &SETTINGS,
        Syntax::Comments => &COMMENTS,
        _ => return None,
    })
}

pub fn line(syntax: Syntax, line: &str, carry: Carry, pieces: &mut Pieces) -> Carry {
    match syntax {
        Syntax::Make => make_line(line, pieces),
        Syntax::Xml => return xml_line(line, carry, pieces),
        Syntax::Markdown => return markdown_line(line, carry, pieces),
        Syntax::Diff => diff_line(line, pieces),
        _ => {
            if let Some(grammar) = grammar(syntax) {
                return scan(grammar, line, 0, carry, pieces);
            }
        }
    }
    Carry::Nothing
}

fn find(line: &str, from: usize, closing: &str) -> Option<usize> {
    line[from..]
        .find(closing)
        .map(|index| from + index + closing.len())
}

fn indent_of(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t'))
        .unwrap_or(bytes.len())
}

fn run(
    pieces: &mut Pieces,
    start: usize,
    end: Option<usize>,
    length: usize,
    token: Token,
    open: Carry,
) -> Result<usize, Carry> {
    pieces.push((start..end.unwrap_or(length), token));
    end.ok_or(open)
}

/// Where text between backticks whose first character stands at `from` ends on this line.
fn template_end(grammar: &Grammar, line: &str, from: usize) -> Option<usize> {
    if grammar.raw_templates {
        find(line, from, "`")
    } else {
        closed(quoted_end(line.as_bytes(), from, b'`'))
    }
}

/// Whether a backslash inside a string of these quotes escapes what follows it.
fn escapes(grammar: &Grammar, quote: u8) -> bool {
    !(grammar.raw_single_quotes && quote == b'\'')
}

fn resume(
    grammar: &Grammar,
    line: &str,
    carry: Carry,
    pieces: &mut Pieces,
) -> Result<usize, Carry> {
    let bytes = line.as_bytes();
    let (end, token) = match carry {
        Carry::BlockComment(_) => (find(line, 0, "*/"), Token::Comment),
        Carry::TripleQuoted(quote) => (
            triple_quoted_end(bytes, 0, quote, escapes(grammar, quote)),
            Token::String,
        ),
        Carry::Template => (template_end(grammar, line, 0), Token::String),
        Carry::LongBracket { comment: true } => (find(line, 0, "]]"), Token::Comment),
        Carry::LongBracket { comment: false } => (find(line, 0, "]]"), Token::String),
        _ => return Ok(0),
    };
    run(pieces, 0, end, bytes.len(), token, carry)
}

fn closed((end, closed): (usize, bool)) -> Option<usize> {
    closed.then_some(end)
}

fn scan(grammar: &Grammar, line: &str, from: usize, carry: Carry, pieces: &mut Pieces) -> Carry {
    match scan_pieces(grammar, line, from, carry, pieces) {
        Ok(()) => Carry::Nothing,
        Err(open) => open,
    }
}

fn scan_pieces(
    grammar: &Grammar,
    line: &str,
    from: usize,
    carry: Carry,
    pieces: &mut Pieces,
) -> Result<(), Carry> {
    let bytes = line.as_bytes();
    let length = bytes.len();
    let indent = indent_of(bytes);
    let mut at = resume(grammar, line, carry, pieces)?.max(from);
    if grammar.sections && carry == Carry::Nothing && bytes.get(indent) == Some(&b'[') && at == 0 {
        at = line.rfind(']').map_or(length, |index| index + 1);
        // A comment after the section can hold a bracket of its own.
        if let Some(comment) = line[..at].find(" #") {
            at = comment;
        }
        // A TOML array continued over lines is no section.
        if indent == 0 || !grammar.triple_quotes {
            pieces.push((indent..at, Token::Type));
        } else {
            at = 0;
        }
    }
    let mut first = true;
    while at < length {
        let byte = bytes[at];
        let next = bytes.get(at + 1).copied();
        let before = at.checked_sub(1).map(|index| bytes[index]);
        if matches!(byte, b' ' | b'\t' | b'\r') {
            at += 1;
            continue;
        }
        let leading = std::mem::replace(&mut first, false);
        if grammar.long_brackets && line[at..].starts_with("--[[") {
            let open = Carry::LongBracket { comment: true };
            at = run(
                pieces,
                at,
                find(line, at + 4, "]]"),
                length,
                Token::Comment,
                open,
            )?;
        } else if grammar.long_brackets && byte == b'[' && next == Some(b'[') {
            let open = Carry::LongBracket { comment: false };
            at = run(
                pieces,
                at,
                find(line, at + 2, "]]"),
                length,
                Token::String,
                open,
            )?;
        } else if grammar
            .line_comments
            .iter()
            .any(|comment| bytes[at..].starts_with(comment.as_bytes()))
            && (!grammar.spaced_comments
                || before.is_none_or(|byte| matches!(byte, b' ' | b'\t')))
            // Only `#` can also start a comment within a line of settings.
            && (byte != b';' || at == indent)
        {
            pieces.push((at..length, Token::Comment));
            return Ok(());
        } else if grammar.block_comments && byte == b'/' && next == Some(b'*') {
            let open = Carry::BlockComment(1);
            at = run(
                pieces,
                at,
                find(line, at + 2, "*/"),
                length,
                Token::Comment,
                open,
            )?;
        } else if grammar.templates && byte == b'`' {
            let end = template_end(grammar, line, at + 1);
            at = run(pieces, at, end, length, Token::String, Carry::Template)?;
        } else if grammar.quotes.contains(&byte)
            // `1'000` and the apostrophe of a word open nothing. SQL writes neither, and puts a
            // letter before a string of another kind: `E'…'`.
            && (grammar.ignore_case || !(byte == b'\'' && before.is_some_and(is_name_byte)))
        {
            if grammar.triple_quotes && bytes[at..].starts_with(&[byte; 3]) {
                let end = triple_quoted_end(bytes, at + 3, byte, escapes(grammar, byte));
                at = run(
                    pieces,
                    at,
                    end,
                    length,
                    Token::String,
                    Carry::TripleQuoted(byte),
                )?;
                continue;
            }
            let end = if escapes(grammar, byte) {
                quoted_end(bytes, at + 1, byte).0
            } else {
                find(line, at + 1, "'").unwrap_or(length)
            };
            let token = if is_key(grammar, bytes, at, end, leading) {
                Token::Key
            } else {
                Token::String
            };
            pieces.push((at..end, token));
            at = end;
        } else if grammar.variables && byte == b'$' {
            let end = variable_end(line, at);
            pieces.push((at..end, Token::Annotation));
            at = end;
        } else if grammar
            .marker
            .is_some_and(|(marker, leads)| marker == byte && (!leads || at == indent))
        {
            let blank = indent_of(&bytes[at + 1..]);
            let end = name_end(bytes, at + 1 + blank);
            pieces.push((at..end, Token::Annotation));
            at = end;
        } else if byte.is_ascii_digit() {
            let end = number_end(bytes, at);
            pieces.push((at..end, Token::Number));
            at = end;
        } else if is_name_start(byte)
            || (grammar.name_bytes.contains(&byte) && (byte != b'-' || grammar.variables))
        {
            // A dash starts a command's option; elsewhere a list's item.
            let end = at
                + bytes[at..]
                    .iter()
                    .position(|byte| !is_name_byte(*byte) && !grammar.name_bytes.contains(byte))
                    .unwrap_or(length - at);
            if let Some(token) = word(grammar, line, at..end, leading) {
                pieces.push((at..end, token));
            }
            at = end;
        } else {
            if matches!(byte, b'{' | b'}' | b'[' | b']' | b',' | b';') {
                pieces.push((at..at + 1, Token::Punctuation));
            } else if grammar.keys == Keys::Colon && byte == b'-' {
                // What follows a list's dash can still be a name.
                first = leading;
            }
            at += 1;
        }
    }
    Ok(())
}

fn is_key(grammar: &Grammar, bytes: &[u8], start: usize, end: usize, leading: bool) -> bool {
    let blank = indent_of(&bytes[end..]);
    let follows = bytes.get(end + blank).copied();
    let after = bytes.get(end + blank + 1).copied();
    match grammar.keys {
        Keys::None => false,
        Keys::Equals => follows == Some(b'='),
        Keys::FirstEquals => leading && follows == Some(b'='),
        Keys::TightEquals => {
            blank == 0
                && follows == Some(b'=')
                && bytes[start] != b'-'
                && (start == 0 || matches!(bytes[start - 1], b' ' | b'\t' | b';'))
        }
        Keys::Colon => {
            blank == 0
                && follows == Some(b':')
                && after.is_none_or(|byte| matches!(byte, b' ' | b'\t' | b'\r'))
        }
    }
}

/// Whether one of a grammar's sorted word lists holds `name`.
fn lists(grammar: &Grammar, words: &[&str], name: &str) -> bool {
    words
        .binary_search_by(|word| {
            if grammar.ignore_case {
                word.bytes()
                    .cmp(name.bytes().map(|byte| byte.to_ascii_lowercase()))
            } else {
                (*word).cmp(name)
            }
        })
        .is_ok()
}

fn word(grammar: &Grammar, line: &str, range: Range<usize>, leading: bool) -> Option<Token> {
    let bytes = line.as_bytes();
    let name = &line[range.clone()];
    if is_key(grammar, bytes, range.start, range.end, leading) {
        return Some(Token::Key);
    }
    if lists(grammar, grammar.keywords, name) {
        return Some(Token::Keyword);
    }
    if lists(grammar, grammar.literals, name) {
        return Some(Token::Literal);
    }
    if lists(grammar, grammar.types, name) {
        return Some(Token::Type);
    }
    if !grammar.code {
        // A shell function is written like a call of nothing.
        return (grammar.variables && line[range.end..].starts_with("()"))
            .then_some(Token::Function);
    }
    let call = (bytes.get(range.end) == Some(&b'(')).then_some(Token::Function);
    if grammar.ignore_case {
        return call;
    }
    if grammar.capital_calls {
        return call.or_else(|| capitalised(name));
    }
    capitalised(name).or(call)
}

/// Where the variable whose `$` stands at `at` ends: `$x`, `${x}`, `$(X)`,
/// `$@`, or the opening of `$(a command`.
fn variable_end(line: &str, at: usize) -> usize {
    let bytes = line.as_bytes();
    match bytes.get(at + 1) {
        Some(b'{') => find(line, at + 2, "}").unwrap_or(bytes.len()),
        Some(b'(') => {
            let end = name_end(bytes, at + 2);
            end + usize::from(bytes.get(end) == Some(&b')') && end > at + 2)
        }
        Some(byte) if is_name_start(*byte) => name_end(bytes, at + 1),
        Some(byte) if byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\'') => at + 2,
        _ => at + 1,
    }
}

fn make_line(line: &str, pieces: &mut Pieces) {
    let first = line.split([' ', '\t', '(']).next().unwrap_or("");
    let mut from = 0;
    if !line.starts_with(['\t', ' ', '#', '$']) && MAKE_WORDS.binary_search(&first).is_err() {
        if let Some(index) = line.find([':', '=', '#']) {
            let assigns = line[index..].trim_start_matches(':').starts_with('=');
            let head = line[..index].trim_end_matches(['?', '+', '!', ' ', '\t']);
            if !line[index..].starts_with('#') {
                let token = if assigns { Token::Key } else { Token::Function };
                pieces.push((0..head.len(), token));
                from = index + 1;
            }
        }
    }
    scan(&MAKE, line, from, Carry::Nothing, pieces);
}

fn diff_line(line: &str, pieces: &mut Pieces) {
    let token = match line.as_bytes().first() {
        Some(b'@') => Token::Function,
        Some(b'+') if !line.starts_with("+++ ") => Token::String,
        Some(b'-') if !line.starts_with("--- ") => Token::Keyword,
        None | Some(b' ') => return,
        _ if line.starts_with("+++ ")
            || line.starts_with("--- ")
            || line.starts_with("diff ")
            || line.starts_with("index ") =>
        {
            Token::Key
        }
        _ => Token::Comment,
    };
    pieces.push((0..line.len(), token));
}

fn xml_line(line: &str, carry: Carry, pieces: &mut Pieces) -> Carry {
    match xml_pieces(line, carry, pieces) {
        Ok(()) => Carry::Nothing,
        Err(open) => open,
    }
}

fn xml_pieces(line: &str, carry: Carry, pieces: &mut Pieces) -> Result<(), Carry> {
    let bytes = line.as_bytes();
    let length = bytes.len();
    let mut at = 0;
    let mut tag = carry == Carry::Tag;
    if matches!(carry, Carry::BlockComment(_)) {
        at = run(
            pieces,
            0,
            find(line, 0, "-->"),
            length,
            Token::Comment,
            carry,
        )?;
    }
    while at < length {
        let byte = bytes[at];
        if !tag {
            if bytes[at..].starts_with(b"<!--") {
                let end = find(line, at + 4, "-->");
                at = run(
                    pieces,
                    at,
                    end,
                    length,
                    Token::Comment,
                    Carry::BlockComment(1),
                )?;
            } else if bytes[at..].starts_with(b"<!") || bytes[at..].starts_with(b"<?") {
                let end = find(line, at, ">").unwrap_or(length);
                pieces.push((at..end, Token::Annotation));
                at = end;
            } else if byte == b'<' {
                let name = at + 1 + usize::from(bytes.get(at + 1) == Some(&b'/'));
                let end = xml_name_end(bytes, name);
                pieces.push((at..end, Token::Keyword));
                tag = end > name;
                at = end;
            } else if byte == b'&' {
                let end = name_end(
                    bytes,
                    at + 1 + usize::from(bytes.get(at + 1) == Some(&b'#')),
                );
                if bytes.get(end) == Some(&b';') {
                    pieces.push((at..end + 1, Token::Literal));
                    at = end + 1;
                } else {
                    at += 1;
                }
            } else {
                at += 1;
            }
        } else if matches!(byte, b'"' | b'\'') {
            let end = bytes[at + 1..]
                .iter()
                .position(|other| *other == byte)
                .map_or(length, |index| at + index + 2);
            pieces.push((at..end, Token::String));
            at = end;
        } else if byte == b'>' {
            pieces.push((at..at + 1, Token::Keyword));
            tag = false;
            at += 1;
        } else if is_name_start(byte) {
            let end = xml_name_end(bytes, at);
            pieces.push((at..end, Token::Key));
            at = end;
        } else {
            at += 1;
        }
    }
    if tag {
        Err(Carry::Tag)
    } else {
        Ok(())
    }
}

fn xml_name_end(bytes: &[u8], from: usize) -> usize {
    bytes[from..]
        .iter()
        .position(|byte| !is_name_byte(*byte) && !matches!(byte, b'-' | b':' | b'.'))
        .map_or(bytes.len(), |length| from + length)
}

/// A line of Markdown's own characters. A fenced block's lines are coloured
/// as the language its fence names, which can leave something open from one to the next.
fn markdown_line(line: &str, carry: Carry, pieces: &mut Pieces) -> Carry {
    let bytes = line.as_bytes();
    let indent = indent_of(bytes);
    let text = &line[indent..];
    let mark = text.bytes().next().unwrap_or(0);
    let run = text.bytes().take_while(|byte| *byte == mark).count();
    let fence = matches!(mark, b'`' | b'~') && run >= 3;
    if let Carry::Fence(open) = carry {
        if fence
            && mark == open.mark
            && run >= usize::from(open.length)
            && text[run..].trim().is_empty()
        {
            pieces.push((indent..bytes.len(), Token::Punctuation));
            return Carry::Nothing;
        }
        if open.syntax == Syntax::Markdown {
            return carry;
        }
        let (found, next) = open.line(line);
        pieces.extend(found);
        return Carry::Fence(next);
    }
    // Code between backticks on one line is no fence.
    if fence && !(mark == b'`' && text[run..].contains('`')) {
        pieces.push((indent..indent + run, Token::Punctuation));
        pieces.push((indent + run..bytes.len(), Token::Annotation));
        return Carry::Fence(Fence {
            mark,
            length: u8::try_from(run).unwrap_or(u8::MAX),
            syntax: Syntax::of_language(&text[run..]),
            inside: Carry::Nothing,
        });
    }
    if mark == b'#' && run <= 6 && matches!(text.as_bytes().get(run), None | Some(b' ')) {
        pieces.push((indent..bytes.len(), Token::Function));
        return Carry::Nothing;
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let marker = match mark {
        b'>' => 1,
        b'-' | b'*' | b'+' if text[1..].starts_with(' ') => 1,
        _ if digits > 0 && text[digits..].starts_with(". ") => digits + 1,
        _ => 0,
    };
    pieces.push((indent..indent + marker, Token::Literal));
    markdown_words(line, indent + marker, pieces);
    Carry::Nothing
}

/// Code, strong words and links. Once one kind's closing is not found on the
/// line it is not looked for again, so a line is read in one pass.
fn markdown_words(line: &str, from: usize, pieces: &mut Pieces) {
    let bytes = line.as_bytes();
    let (mut code, mut strong, mut link) = (true, true, true);
    let mut at = from;
    while at < bytes.len() {
        let rest = &bytes[at..];
        let (seek, opening, closing, token) = if rest[0] == b'\\' {
            at += 2;
            continue;
        } else if rest[0] == b'`' {
            (&mut code, 1, "`", Token::String)
        } else if rest.starts_with(b"**") {
            (&mut strong, 2, "**", Token::Type)
        } else if rest[0] == b'[' {
            (&mut link, 1, "](", Token::Key)
        } else {
            at += 1;
            continue;
        };
        let end = if *seek {
            find(line, at + opening, closing)
        } else {
            None
        };
        let Some(mut end) = end else {
            *seek = false;
            at += opening;
            continue;
        };
        if token == Token::Key {
            end = find(line, end, ")").unwrap_or(bytes.len());
        }
        pieces.push((at..end, token));
        at = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{highlight_of as of, highlight_pieces as pieces};

    #[test]
    fn the_word_lists_are_sorted_so_a_word_is_found_in_them() {
        for syntax in Syntax::ALL {
            let Some(grammar) = grammar(syntax) else {
                continue;
            };
            for list in [grammar.keywords, grammar.types, grammar.literals] {
                assert!(list.is_sorted(), "{syntax:?}: {list:?}");
            }
        }
        assert!(MAKE_WORDS.is_sorted());
    }

    #[test]
    fn any_text_at_all_is_read_without_cutting_a_character() {
        let parts = [
            "é", "\\", "\"", "'", "`", "```", "[[", "]]", "--[[", "/*", "*/", "<", "<!--", "</",
            ">", "&#", "&é;", "$", "${", "$(", "$é", "#", "@", "**", "[", "](", "=", ":", " ",
            "\t", "a", "1", "-", ";", "\"\"\"", "", "中", "'''", "{", "}", "url(", "!", ".", ")",
        ];
        for syntax in Syntax::ALL {
            let mut carry = Carry::Nothing;
            for one in parts {
                for two in parts {
                    for three in parts {
                        let text = format!("{one}{two}{three}");
                        pieces(syntax, &text, Carry::Nothing);
                        carry = pieces(syntax, &text, carry).1;
                    }
                }
            }
        }
    }

    #[test]
    fn toml_is_coloured() {
        use Token::{Comment, Key, Literal, Number, String, Type};
        assert_eq!(
            of(Syntax::Toml, "[a.b] # c"),
            [("[a.b]", Type), ("# c", Comment)]
        );
        assert_eq!(
            of(Syntax::Toml, "x = { path = 'a\\', n = 1, t = true }"),
            [
                ("x", Key),
                ("path", Key),
                ("'a\\'", String),
                ("n", Key),
                ("1", Number),
                ("t", Key),
                ("true", Literal),
            ]
        );
        let (_, open) = pieces(Syntax::Toml, "x = \"\"\"one", Carry::Nothing);
        assert_eq!(open, Carry::TripleQuoted(b'"'));
        assert_eq!(
            pieces(Syntax::Toml, "two\"\"\" # c", open).0,
            [("two\"\"\"", String), ("# c", Comment)]
        );
    }

    #[test]
    fn shell_is_coloured() {
        use Token::{Annotation, Comment, Function, Key, Keyword, String};
        assert_eq!(
            of(Syntax::Shell, "if X=\"a\" run $y ${z#q}; then # c"),
            [
                ("if", Keyword),
                ("X", Key),
                ("\"a\"", String),
                ("$y", Annotation),
                ("${z#q}", Annotation),
                ("then", Keyword),
                ("# c", Comment),
            ]
        );
        assert_eq!(of(Syntax::Shell, "go() {"), [("go", Function)]);
        assert_eq!(of(Syntax::Shell, "a#b /if/in --for=x"), []);
    }

    #[test]
    fn makefiles_are_coloured() {
        use Token::{Annotation, Comment, Function, Key, Keyword};
        assert_eq!(
            of(Syntax::Make, "all: $(OBJ) # c"),
            [("all", Function), ("$(OBJ)", Annotation), ("# c", Comment)]
        );
        assert_eq!(of(Syntax::Make, "X ?= y"), [("X", Key)]);
        assert_eq!(of(Syntax::Make, "X := y"), [("X", Key)]);
        assert_eq!(
            of(Syntax::Make, "ifeq ($(X),)"),
            [("ifeq", Keyword), ("$(X)", Annotation)]
        );
        assert_eq!(of(Syntax::Make, "\tcc $@ a:b"), [("$@", Annotation)]);
    }

    #[test]
    fn code_written_like_c_is_coloured() {
        use Token::{Annotation, Comment, Function, Keyword, Literal, Number, String, Type};
        assert_eq!(
            of(Syntax::C, "#include \"a.h\" // c"),
            [
                ("#include", Annotation),
                ("\"a.h\"", String),
                ("// c", Comment)
            ]
        );
        assert_eq!(
            of(Syntax::C, "static int run(Foo x) { return MAX + 10'00; }"),
            [
                ("static", Keyword),
                ("int", Type),
                ("run", Function),
                ("Foo", Type),
                ("return", Keyword),
                ("MAX", Literal),
                ("10", Number),
                ("00", Number),
            ]
        );
        let (_, open) = pieces(Syntax::C, "a /* b", Carry::Nothing);
        assert_eq!(
            pieces(Syntax::C, "int */ int", open),
            (vec![("int */", Comment), ("int", Type)], Carry::Nothing)
        );
        assert_eq!(
            of(Syntax::Glsl, "uniform vec4 c;"),
            [("uniform", Keyword), ("vec4", Type)]
        );
        assert_eq!(
            of(Syntax::Wgsl, "@vertex fn go() -> vec4f"),
            [
                ("@vertex", Annotation),
                ("fn", Keyword),
                ("go", Function),
                ("vec4f", Type),
            ]
        );
        let (found, open) = pieces(Syntax::JavaScript, "let a = `x", Carry::Nothing);
        assert_eq!(found, [("let", Keyword), ("`x", String)]);
        assert_eq!(
            pieces(Syntax::JavaScript, "y` + null", open).0,
            [("y`", String), ("null", Literal)]
        );
    }

    #[test]
    fn typescript_adds_its_words_to_javascript_s() {
        use Token::{Annotation, Comment, Function, Keyword, Literal, String, Type};
        assert_eq!(
            of(
                Syntax::TypeScript,
                "export abstract class Box<T> implements Open { private readonly x: unknown = null; } // c"
            ),
            [
                ("export", Keyword),
                ("abstract", Keyword),
                ("class", Keyword),
                ("Box", Type),
                ("T", Type),
                ("implements", Keyword),
                ("Open", Type),
                ("private", Keyword),
                ("readonly", Keyword),
                ("unknown", Type),
                ("null", Literal),
                ("// c", Comment),
            ]
        );
        assert_eq!(
            of(
                Syntax::TypeScript,
                "@wired() type Keys = keyof any satisfies never"
            ),
            [
                ("@wired", Annotation),
                ("type", Keyword),
                ("Keys", Type),
                ("keyof", Keyword),
                ("any", Type),
                ("satisfies", Keyword),
                ("never", Type),
            ]
        );
        let (found, open) = pieces(Syntax::TypeScript, "f(`a ${b}", Carry::Nothing);
        assert_eq!(found, [("f", Function), ("`a ${b}", String)]);
        assert_eq!(open, Carry::Template);
        assert_eq!(
            of(Syntax::JavaScript, "interface"),
            [],
            "JavaScript has no such word"
        );
    }

    #[test]
    fn go_is_coloured() {
        use Token::{Comment, Function, Keyword, Literal, Number, String, Type};
        assert_eq!(
            of(
                Syntax::Go,
                "func (s *Server) Run(n int) error { return fmt.Errorf(\"x\", nil, '\\'', 1) } // c"
            ),
            [
                ("func", Keyword),
                ("Server", Type),
                ("Run", Function),
                ("int", Type),
                ("error", Type),
                ("return", Keyword),
                ("Errorf", Function),
                ("\"x\"", String),
                ("nil", Literal),
                ("'\\''", String),
                ("1", Number),
                ("// c", Comment),
            ]
        );
        assert_eq!(
            of(Syntax::Go, r"a := `\` + iota"),
            [(r"`\`", String), ("iota", Literal)],
            "a backslash between backticks is one character"
        );
        let (_, open) = pieces(Syntax::Go, "a := `one", Carry::Nothing);
        assert_eq!(
            pieces(Syntax::Go, r"two \` + nil", open).0,
            [(r"two \`", String), ("nil", Literal)]
        );
        let (_, open) = pieces(Syntax::Go, "/* a", Carry::Nothing);
        assert_eq!(open, Carry::BlockComment(1));
    }

    #[test]
    fn sql_s_words_count_however_they_are_written() {
        use Token::{Comment, Function, Keyword, Literal, Number, String, Type};
        for (select, from, null) in [("SELECT", "FROM", "NULL"), ("select", "From", "null")] {
            assert_eq!(
                of(
                    Syntax::Sql,
                    &format!("{select} count(id), 'it''s \\' {from} Users {null} -- c")
                ),
                [
                    (select, Keyword),
                    ("count", Function),
                    ("'it'", String),
                    ("'s \\'", String),
                    (from, Keyword),
                    (null, Literal),
                    ("-- c", Comment),
                ]
            );
        }
        assert_eq!(
            of(
                Syntax::Sql,
                "CREATE TABLE t (id INTEGER PRIMARY KEY, n VARCHAR(20));"
            ),
            [
                ("CREATE", Keyword),
                ("TABLE", Keyword),
                ("INTEGER", Type),
                ("PRIMARY", Keyword),
                ("KEY", Keyword),
                ("VARCHAR", Type),
                ("20", Number),
            ]
        );
        assert_eq!(
            of(Syntax::Sql, "E'a b' || x"),
            [("'a b'", String)],
            "a letter before a quote names the kind of string"
        );
        let (_, open) = pieces(Syntax::Sql, "/* a", Carry::Nothing);
        assert_eq!(
            pieces(Syntax::Sql, "b */ END", open).0,
            [("b */", Comment), ("END", Keyword)]
        );
    }

    #[test]
    fn a_toml_string_in_three_single_quotes_takes_backslashes_as_they_are() {
        use Token::{Comment, Key, String};
        let (found, open) = pieces(Syntax::Toml, r"x = '''C:\''' # c", Carry::Nothing);
        assert_eq!(
            found,
            [("x", Key), (r"'''C:\'''", String), ("# c", Comment)]
        );
        assert_eq!(open, Carry::Nothing);
        let (_, open) = pieces(Syntax::Toml, "x = '''", Carry::Nothing);
        assert_eq!(open, Carry::TripleQuoted(b'\''));
        assert_eq!(
            pieces(Syntax::Toml, r"C:\''' # c", open),
            (vec![(r"C:\'''", String), ("# c", Comment)], Carry::Nothing)
        );
        assert_eq!(
            pieces(Syntax::Toml, r#"x = """a\""""#, Carry::Nothing).1,
            Carry::TripleQuoted(b'"'),
            "in three double quotes a backslash escapes"
        );
    }

    #[test]
    fn a_fenced_block_keeps_what_its_language_has_open_from_line_to_line() {
        use Token::{Comment, Keyword, String};
        for (language, lines, inside, after) in [
            ("rust", ["/* one", "let two", "*/ let a"], Comment, "let"),
            ("rust", ["r#\"one", "let \"two", "\"# let a"], String, "let"),
            (
                "python",
                ["\"\"\"one", "if two", "\"\"\" if a"],
                String,
                "if",
            ),
            ("js", ["`one", "let two", "` let a"], String, "let"),
            ("css", ["/* one", "two", "*/ @media"], Comment, "@media"),
        ] {
            let mut open = pieces(Syntax::Markdown, &format!("~~~{language}"), Carry::Nothing).1;
            for (index, line) in lines.into_iter().enumerate() {
                let (found, next) = pieces(Syntax::Markdown, line, open);
                open = next;
                if index == 1 {
                    assert_eq!(found, [(line, inside)], "{language}");
                } else if index == 2 {
                    assert_eq!(found[0].1, inside, "{language}");
                    assert_eq!(found[1], (after, Keyword), "{language}");
                }
            }
            assert_eq!(
                pieces(Syntax::Markdown, "~~~", open).1,
                Carry::Nothing,
                "{language}"
            );
        }
        let open = pieces(Syntax::Markdown, "```rust", Carry::Nothing).1;
        let open = pieces(Syntax::Markdown, "/* never closed", open).1;
        let (found, open) = pieces(Syntax::Markdown, "```", open);
        assert_eq!(found, [("```", Token::Punctuation)]);
        assert_eq!(open, Carry::Nothing, "the fence ends whatever it held");
    }

    #[test]
    fn lua_is_coloured() {
        use Token::{Comment, Function, Keyword, Literal};
        assert_eq!(
            of(Syntax::Lua, "local x = f(nil) -- c"),
            [
                ("local", Keyword),
                ("f", Function),
                ("nil", Literal),
                ("-- c", Comment),
            ]
        );
        let (_, open) = pieces(Syntax::Lua, "--[[ a", Carry::Nothing);
        assert_eq!(
            pieces(Syntax::Lua, "b ]] end", open).0,
            [("b ]]", Comment), ("end", Keyword)]
        );
    }

    #[test]
    fn settings_are_coloured() {
        use Token::{Comment, Key, Keyword, Literal, Number, String, Type};
        assert_eq!(of(Syntax::Ini, "[Unit]"), [("[Unit]", Type)]);
        assert_eq!(
            of(Syntax::Ini, "After=it's a=b yes"),
            [("After", Key), ("yes", Literal)]
        );
        assert_eq!(of(Syntax::Ini, "; c"), [("; c", Comment)]);
        assert_eq!(
            of(Syntax::Yaml, "- run: \"a\" # c"),
            [("run", Key), ("\"a\"", String), ("# c", Comment)]
        );
        assert_eq!(of(Syntax::Yaml, "url: http://x"), [("url", Key)]);
        assert_eq!(
            of(Syntax::Footage, "wait 600ms"),
            [("wait", Keyword), ("600ms", Number)]
        );
        assert_eq!(
            of(Syntax::Settings, "A==\"x\", B=1"),
            [("\"x\"", String), ("1", Number)]
        );
        assert_eq!(of(Syntax::Comments, "# c"), [("# c", Comment)]);
        assert_eq!(of(Syntax::Comments, "*.o \"x\""), []);
    }

    #[test]
    fn xml_is_coloured() {
        use Token::{Annotation, Comment, Key, Keyword, Literal, String};
        assert_eq!(
            of(Syntax::Xml, "<a b=\"c\">d &amp;</a>"),
            [
                ("<a", Keyword),
                ("b", Key),
                ("\"c\"", String),
                (">", Keyword),
                ("&amp;", Literal),
                ("</a", Keyword),
                (">", Keyword),
            ]
        );
        assert_eq!(of(Syntax::Xml, "<?xml?>"), [("<?xml?>", Annotation)]);
        let (_, open) = pieces(Syntax::Xml, "<a", Carry::Nothing);
        assert_eq!(
            pieces(Syntax::Xml, "b='c'> d", open),
            (
                vec![("b", Key), ("'c'", String), (">", Keyword)],
                Carry::Nothing
            )
        );
        let (_, open) = pieces(Syntax::Xml, "<!-- a", Carry::Nothing);
        assert_eq!(pieces(Syntax::Xml, "b --> c", open).0, [("b -->", Comment)]);
    }

    #[test]
    fn patches_are_coloured() {
        use Token::{Function, Key, Keyword, String};
        assert_eq!(of(Syntax::Diff, "--- a/x"), [("--- a/x", Key)]);
        assert_eq!(of(Syntax::Diff, "@@ -1 +1 @@"), [("@@ -1 +1 @@", Function)]);
        assert_eq!(of(Syntax::Diff, "-old"), [("-old", Keyword)]);
        assert_eq!(of(Syntax::Diff, "+new"), [("+new", String)]);
        assert_eq!(of(Syntax::Diff, " same"), []);
    }

    #[test]
    fn markdown_s_own_characters_are_coloured() {
        use Token::{Function, Key, Literal, String, Type};
        assert_eq!(of(Syntax::Markdown, "## Title"), [("## Title", Function)]);
        assert_eq!(
            of(Syntax::Markdown, "- a `b` **c** [d](e) ` f"),
            [
                ("-", Literal),
                ("`b`", String),
                ("**c**", Type),
                ("[d](e)", Key),
            ]
        );
        let (_, open) = pieces(Syntax::Markdown, "```sh", Carry::Nothing);
        let (found, open) = pieces(Syntax::Markdown, "# c", open);
        assert_eq!(found, [("# c", Token::Comment)]);
        let (_, open) = pieces(Syntax::Markdown, "```", open);
        assert_eq!(open, Carry::Nothing);
    }
}
