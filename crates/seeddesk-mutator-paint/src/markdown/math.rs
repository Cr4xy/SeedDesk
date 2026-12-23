//! Renders TeX math onto a single baseline using Unicode symbols, sub/superscripts (with `^(…)`
//! fallback), and TeX `Class` pair-spacing so formulas copy cleanly without 2D typesetting. Outputs
//! `Piece` runs (text + emphasis) without drawing or measuring, for surrounding markdown to turn
//! into spans.

use super::Emphasis;

/// How deep a formula is followed into its own groups before the rest is taken
/// as the literal text it very probably is.
const MAXIMUM_DEPTH: u8 = 8;

/// Worst-case output expansion factor (3x, leaving margin over 2x spaced single-char operators)
/// used by `super::LayoutBudget`; `render` refuses formulas exceeding it so they fall back to raw
/// TeX source.
pub(super) const EXPANSION: usize = 3;

/// The characters of allowance a formula is given beyond its expansion, so a
/// very short one is not refused over the fences and slashes a fraction or a
/// root adds.
const EXPANSION_ROOM: usize = 32;

/// How a `\\` inside one formula reads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Rows {
    /// Each row on a line of its own: what a displayed formula, a case
    /// distinction and a matrix are written for.
    Broken,
    /// One line. Mathematics standing inside a sentence has no room to break
    /// the sentence in half.
    Joined,
}

/// One rendered formula run (text and emphasis); variables are slanted while everything else is
/// upright so a single face separates identifiers from fences (e.g. `hasTicket(v)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Piece {
    pub text: String,
    pub emphasis: Emphasis,
}

/// The pieces `source` reads as, or `None` when a root degree cannot be drawn
/// faithfully or it draws as more than [`EXPANSION`] says a formula can. A
/// refused formula is left as the text it was written as.
pub(super) fn render(source: &str, rows: Rows) -> Option<Vec<Piece>> {
    let limit = source
        .chars()
        .count()
        .saturating_mul(EXPANSION)
        .saturating_add(EXPANSION_ROOM);
    render_within(source, rows, limit)
}

fn render_within(source: &str, rows: Rows, limit: usize) -> Option<Vec<Piece>> {
    let mut writer = Writer::new(limit, rows, false);
    write_math(&mut Scanner::new(source), Style::default(), 0, &mut writer);
    writer.finish()
}

/// Whether `row` could hold an inline formula at all: the cheap scan that
/// decides whether a row pays [`EXPANSION`] for its layout allowance. A formula
/// between dollar signs needs two of them, so a lone `$PATH` pays nothing.
pub(super) fn may_hold_inline(row: &str) -> bool {
    row.matches('$').nth(1).is_some() || row.contains("\\(") || row.contains("\\[")
}

/// Whether `name` names a LaTeX math environment that opens a displayed
/// formula even when written without surrounding `\[ ... \]` or `$$ ... $$`.
pub(super) fn is_display_environment(name: &str) -> bool {
    let base = name.trim().trim_end_matches('*');
    matches!(
        base,
        "equation"
            | "align"
            | "aligned"
            | "alignat"
            | "gather"
            | "gathered"
            | "multline"
            | "eqnarray"
            | "split"
            | "cases"
            | "dcases"
            | "rcases"
            | "matrix"
            | "pmatrix"
            | "bmatrix"
            | "Bmatrix"
            | "vmatrix"
            | "Vmatrix"
            | "smallmatrix"
            | "psmallmatrix"
            | "bsmallmatrix"
            | "Bsmallmatrix"
            | "vsmallmatrix"
            | "Vsmallmatrix"
            | "array"
    )
}

/// Deliberately stricter than render() so file paths or escaped braces are not misread as TeX.
pub(super) fn is_written_in_tex(source: &str) -> bool {
    let mut rest = source;
    while let Some(at) = rest.find('\\') {
        rest = &rest[at + 1..];
        let end = rest
            .find(|character: char| !character.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        if end > 0 && names_mathematics(&rest[..end]) {
            return true;
        }
        rest = &rest[end..];
    }
    false
}

fn names_mathematics(name: &str) -> bool {
    symbol_command(name).is_some()
        || accent(name).is_some()
        || function_name(name).is_some()
        || matches!(
            name,
            "frac"
                | "dfrac"
                | "tfrac"
                | "cfrac"
                | "binom"
                | "dbinom"
                | "tbinom"
                | "sqrt"
                | "left"
                | "right"
                | "middle"
                | "text"
                | "textrm"
                | "textbf"
                | "textit"
                | "mathrm"
                | "mathbf"
                | "bm"
                | "boldsymbol"
                | "mathit"
                | "mathsf"
                | "mathtt"
                | "mathbb"
                | "mathcal"
                | "mathscr"
                | "mathfrak"
                | "operatorname"
                | "overset"
                | "underset"
                | "stackrel"
                | "overbrace"
                | "underbrace"
                | "xrightarrow"
                | "xleftarrow"
                | "boxed"
                | "cancel"
                | "bcancel"
                | "xcancel"
                | "pmod"
                | "pod"
                | "substack"
                | "not"
                | "begin"
                | "end"
        )
}

/// What kind of thing one piece of a formula is, which together with the piece
/// before it is the whole of TeX's spacing rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Start,
    /// A space the writer asked for, which every automatic one gives way to.
    Spaced,
    Ordinary,
    Binary,
    Relation,
    /// `¬`, `∀`, a leading `-`: an operator that takes what follows it and
    /// hugs it.
    Prefix,
    /// `sin`, `cos`, `log`: a named function, which hugs an opening fence
    /// (`sin(u)`) and stands clear of an unfenced operand (`sin x`).
    Function,
    /// `∑`, `∫`, `∏`, `⋃`: a large operator, which stands clear of its
    /// operand whether fenced or not (`∑ (xᵢ)`).
    BigOp,
    Open,
    Close,
    /// `,`, `;`, `:`: punctuation, which takes the space after it and none
    /// before.
    Punct,
}

/// How the letters of a formula are drawn where it currently is: slanted in
/// ordinary mathematics, upright inside `\text` and `\mathrm`, bold inside
/// `\mathbf`, struck out inside `\cancel`.
#[derive(Clone, Copy)]
struct Style {
    italic: bool,
    bold: bool,
    struck: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            italic: true,
            bold: false,
            struck: false,
        }
    }
}

impl Style {
    fn letters(self) -> Emphasis {
        Emphasis {
            italic: self.italic,
            bold: self.bold,
            struck: self.struck,
            ..Emphasis::default()
        }
    }

    /// How a number, an operator or a fence is drawn: never slanted, since a
    /// slanted `(` is only a crooked `(`.
    fn upright(self) -> Emphasis {
        Emphasis {
            bold: self.bold,
            struck: self.struck,
            ..Emphasis::default()
        }
    }
}

struct Writer {
    pieces: Vec<Piece>,
    previous: Class,
    /// How many things this has been asked to draw, which is what decides
    /// whether a fraction's numerator needs fences around it.
    atoms: usize,
    written: usize,
    limit: usize,
    /// Suppresses automatic spacing in superscripts, fractions, and roots to match cramped notation
    /// (e.g. `∑ᵢ₌₁`) and because Unicode has no super/subscript space characters.
    tight: bool,
    /// How many matrix/array/substack environments are currently open, so a
    /// row break inside an inline or tight matrix keeps its rows distinct.
    matrix_depth: u8,
    rows: Rows,
}

impl Writer {
    fn new(limit: usize, rows: Rows, tight: bool) -> Self {
        Self {
            pieces: Vec::new(),
            previous: Class::Start,
            atoms: 0,
            written: 0,
            limit,
            tight,
            matrix_depth: 0,
            rows,
        }
    }

    /// Creates a sub-writer with the remaining character budget; drawn pieces are re-charged to the
    /// parent on embed, while `Self::charge` propagates budget exhaustion.
    fn part(&self, tight: bool) -> Self {
        Self::new(self.limit.saturating_sub(self.written), self.rows, tight)
    }

    fn spent(&self) -> bool {
        self.written > self.limit
    }

    fn needs_space(&self, class: Class) -> bool {
        if self.tight {
            // Keep space after Function/BigOp before unfenced operands even in tight regions (e.g.
            // (sin x)/(cos x)).
            return matches!(
                (self.previous, class),
                (
                    Class::Function | Class::BigOp,
                    Class::Ordinary | Class::Prefix | Class::Function | Class::BigOp
                ) | (Class::BigOp, Class::Open)
                    | (
                        Class::Ordinary | Class::Close,
                        Class::Function | Class::BigOp
                    )
            );
        }
        match (self.previous, class) {
            (Class::Start | Class::Spaced | Class::Open | Class::Prefix, _) => false,
            (_, Class::Close | Class::Punct) => false,
            (Class::Function, Class::Open) => false,
            (
                Class::Binary | Class::Relation | Class::Function | Class::BigOp | Class::Punct,
                _,
            ) => true,
            (
                _,
                Class::Binary | Class::Relation | Class::Prefix | Class::Function | Class::BigOp,
            ) => true,
            _ => false,
        }
    }

    fn atom(&mut self, text: &str, class: Class, emphasis: Emphasis) {
        if text.is_empty() {
            return;
        }
        let space = self.needs_space(class);
        self.append(text, emphasis, space);
        self.previous = class;
        self.atoms += 1;
    }

    /// Draw `text` against whatever was drawn last, without spacing it or
    /// counting it: what a superscript, a prime and an accent are.
    fn cling(&mut self, text: &str, emphasis: Emphasis) {
        self.append(text, emphasis, false);
    }

    fn append(&mut self, text: &str, emphasis: Emphasis, space: bool) {
        self.written = self
            .written
            .saturating_add(text.chars().count())
            .saturating_add(usize::from(space));
        if self.spent() {
            return;
        }
        let joins = self
            .pieces
            .last()
            .is_some_and(|last| last.emphasis == emphasis);
        if joins {
            let last = self.pieces.last_mut().expect("a piece was just found");
            if space {
                last.text.push(' ');
            }
            last.text.push_str(text);
            return;
        }
        let mut piece = String::with_capacity(text.len() + usize::from(space));
        if space {
            piece.push(' ');
        }
        piece.push_str(text);
        self.pieces.push(Piece {
            text: piece,
            emphasis,
        });
    }

    /// A space the writer asked for, which every automatic one then gives way
    /// to. One at the start of a row is nothing, since there is nothing to its
    /// left for it to hold apart.
    fn gap(&mut self, width: usize) {
        const SPACES: &str = "    ";
        if self.previous == Class::Start || (self.tight && self.matrix_depth == 0) {
            return;
        }
        self.append(
            &SPACES[..width.min(SPACES.len())],
            Emphasis::default(),
            false,
        );
        self.previous = Class::Spaced;
    }

    /// Start the next row of the formula, or simply hold the two apart when
    /// the formula stands inside a sentence.
    fn row_break(&mut self) {
        if self.rows == Rows::Joined || self.tight {
            if self.matrix_depth > 0 {
                self.trim_row_end();
                if self.previous != Class::Start {
                    self.append("; ", Emphasis::default(), false);
                    self.previous = Class::Spaced;
                }
                return;
            }
            self.gap(1);
            return;
        }
        self.trim_row_end();
        if self.pieces.is_empty() {
            return;
        }
        self.append("\n", Emphasis::default(), false);
        self.previous = Class::Start;
    }

    /// Whether nothing stands to the left that a `-` could subtract from, so
    /// the next one is the sign of what follows it rather than an operator
    /// between two things.
    fn opens(&self) -> bool {
        !matches!(self.previous, Class::Ordinary | Class::Close)
    }

    /// Propagates sub-writer budget exhaustion: an unexhausted part costs nothing extra here
    /// (pieces are charged when drawn), whereas an exhausted part spends all remaining budget
    /// because its output is incomplete.
    fn charge(&mut self, rendered: &Writer) -> bool {
        if !rendered.spent() {
            return true;
        }
        self.written = self.limit.saturating_add(1);
        false
    }

    fn embed(&mut self, rendered: &Writer, class: Class) {
        if !self.charge(rendered) {
            return;
        }
        let mut pieces = rendered.pieces.iter();
        let Some(first) = pieces.next() else {
            return;
        };
        self.atom(&first.text, class, first.emphasis);
        for piece in pieces {
            self.cling(&piece.text, piece.emphasis);
        }
    }

    /// Counts non-combining base characters so radicals and scripts know whether the operand is one
    /// visual glyph (`â` is 1, `x²` is 2 and needs parentheses).
    fn base_characters(&self) -> usize {
        self.pieces
            .iter()
            .flat_map(|piece| piece.text.chars())
            .filter(|character| !is_combining_mark(*character))
            .count()
    }

    /// The plain text of everything drawn so far, which is what a script is
    /// looked up in Unicode by.
    fn text(&self) -> String {
        self.pieces
            .iter()
            .map(|piece| piece.text.as_str())
            .collect()
    }

    fn trim_row_end(&mut self) {
        while let Some(last) = self.pieces.last_mut() {
            let kept = last.text.trim_end_matches(' ').len();
            if kept == last.text.len() {
                return;
            }
            last.text.truncate(kept);
            if !last.text.is_empty() {
                return;
            }
            self.pieces.pop();
        }
    }

    fn finish(mut self) -> Option<Vec<Piece>> {
        if self.spent() {
            return None;
        }
        self.trim_row_end();
        Some(self.pieces)
    }
}

enum Token<'a> {
    /// A run of letters: one name or variable, drawn as the one thing it is
    /// rather than as the letters TeX would set it from.
    Word(&'a str),
    Number(&'a str),
    /// A `\name` control word, or a `\` and the single character after it.
    /// The backslash is part of it, so an unknown one can be shown as written.
    Command(&'a str),
    /// What stands between one `{` and the `}` that closes it.
    Group(&'a str),
    Symbol(char),
}

/// TeX source, read one piece at a time. Whitespace is nothing here — TeX
/// spaces a formula from what its symbols are, not from where the writer
/// pressed the space bar — so the reader steps over it.
struct Scanner<'a> {
    source: &'a str,
    at: usize,
}

impl<'a> Scanner<'a> {
    fn new(source: &'a str) -> Self {
        Self { source, at: 0 }
    }

    fn skip_space(&mut self) {
        let rest = &self.source[self.at..];
        self.at += rest.len() - rest.trim_start().len();
    }

    fn next_token(&mut self) -> Option<Token<'a>> {
        self.skip_space();
        let rest = self.source.get(self.at..).filter(|rest| !rest.is_empty())?;
        let first = rest.chars().next().expect("the rest is not empty");
        if first.is_alphabetic() {
            let end = rest
                .find(|character: char| !character.is_alphabetic())
                .unwrap_or(rest.len());
            self.at += end;
            return Some(Token::Word(&rest[..end]));
        }
        if first.is_ascii_digit() {
            let end = number_length(rest);
            self.at += end;
            return Some(Token::Number(&rest[..end]));
        }
        if first == '\\' {
            let end = command_length(rest);
            self.at += end;
            return Some(Token::Command(&rest[..end]));
        }
        if first == '{' {
            let (inside, end) = group(rest);
            self.at += end;
            return Some(Token::Group(inside));
        }
        self.at += first.len_utf8();
        Some(Token::Symbol(first))
    }

    /// The source of what a command applies to: a group's contents, or the one
    /// token after it, which is how `\frac12`, `\sqrt\pi`, and `x_\mathrm{max}`
    /// are written.
    fn argument(&mut self) -> &'a str {
        self.argument_within(0)
    }

    fn argument_within(&mut self, depth: u8) -> &'a str {
        self.skip_space();
        let Some(rest) = self.source.get(self.at..).filter(|rest| !rest.is_empty()) else {
            return "";
        };
        if rest.starts_with('{') {
            let (inside, end) = group(rest);
            self.at += end;
            return inside;
        }
        let start = self.at;
        if rest.starts_with('\\') {
            let end = command_length(rest);
            self.at += end;
            if depth < 4 {
                let name = &rest[1..end];
                if let Some((optional_star, optional_bracket, arity)) = command_signature(name) {
                    if optional_star {
                        self.consume_star();
                    }
                    if optional_bracket {
                        self.skip_option();
                    }
                    for _ in 0..arity {
                        self.argument_within(depth + 1);
                    }
                }
            }
            return &self.source[start..self.at];
        }
        let end = rest.chars().next().map_or(0, char::len_utf8);
        self.at += end;
        &rest[..end]
    }

    fn consume_star(&mut self) -> bool {
        self.skip_space();
        if self.source.as_bytes().get(self.at) == Some(&b'*') {
            self.at += 1;
            true
        } else {
            false
        }
    }

    /// Consume `expected` only when it stands immediately next in the source,
    /// without skipping whitespace (for multi-character operators like `:=`).
    fn consume_immediate(&mut self, expected: char) -> bool {
        if self
            .source
            .get(self.at..)
            .is_some_and(|rest| rest.starts_with(expected))
        {
            self.at += expected.len_utf8();
            true
        } else {
            false
        }
    }

    fn peek_nonspace(&self) -> Option<char> {
        self.source.get(self.at..)?.trim_start().chars().next()
    }

    fn skip_option(&mut self) {
        self.skip_space();
        let Some(rest) = self.source.get(self.at..) else {
            return;
        };
        if !rest.starts_with('[') {
            return;
        }
        if let Some(close) = rest.find(']') {
            self.at += close + 1;
        }
    }

    fn option(&mut self) -> Option<&'a str> {
        self.skip_space();
        let rest = self.source.get(self.at..)?.strip_prefix('[')?;
        let close = rest.find(']')?;
        self.at += 1 + close + 1;
        Some(&rest[..close])
    }
}

/// How many bytes of `rest` are one number: digits, and a point that has
/// digits on both sides. A comma is deliberately not one, because `f(1,2)`
/// names two things far more often than `1,2` names one.
fn number_length(rest: &str) -> usize {
    let bytes = rest.as_bytes();
    let mut end = 0;
    while end < bytes.len() {
        if bytes[end].is_ascii_digit() {
            end += 1;
            continue;
        }
        let separates =
            bytes[end] == b'.' && end > 0 && bytes.get(end + 1).is_some_and(u8::is_ascii_digit);
        if !separates {
            break;
        }
        end += 2;
    }
    end
}

/// Returns (optional_star, optional_bracket, required_args) for commands allowed unbraced as
/// arguments.
fn command_signature(name: &str) -> Option<(bool, bool, u8)> {
    if accent(name).is_some() {
        return Some((false, false, 1));
    }
    Some(match name {
        "text" | "textrm" | "textnormal" | "textbf" | "textit" | "textsf" | "texttt" | "textup"
        | "textsl" | "emph" | "mathrm" | "mathbf" | "bm" | "boldsymbol" | "mathit"
        | "mathnormal" | "mathsf" | "mathtt" | "mathbb" | "mathcal" | "mathscr" | "mathfrak"
        | "boxed" | "cancel" | "bcancel" | "xcancel" | "overbrace" | "underbrace" | "substack"
        | "pmod" | "pod" | "mathbin" | "mathrel" | "mathord" | "mathop" | "mathopen"
        | "mathclose" | "mathpunct" => (false, false, 1),
        "operatorname" => (true, false, 1),
        "sqrt" | "xrightarrow" | "xleftarrow" => (false, true, 1),
        "frac" | "dfrac" | "tfrac" | "cfrac" | "binom" | "dbinom" | "tbinom" | "overset"
        | "underset" | "stackrel" | "textcolor" => (false, false, 2),
        _ => return None,
    })
}

/// Whether `character` is a Unicode combining mark emitted by [`accent`] or
/// [`write_not`], so it rides on its base glyph rather than counting as a
/// separate visible character.
fn is_combining_mark(character: char) -> bool {
    matches!(
        character as u32,
        0x0300..=0x036f | 0x20d0..=0x20ff
    )
}

/// Whether `character` is already a small Unicode superscript or subscript
/// character (so an outer accent like `\vec{v_1}` accents the base letter
/// rather than the subscript).
fn is_script_char(character: char) -> bool {
    matches!(
        character,
        '\u{00b9}'
            | '\u{00b2}'
            | '\u{00b3}'
            | '\u{2070}'..='\u{209f}'
            | '\u{1d2c}'..='\u{1d6a}'
            | '\u{02b0}'..='\u{02e4}'
            | '\u{1d9c}'
            | '\u{1da0}'
            | '\u{1dbb}'
            | '\u{2c7c}'
            | '\u{2c7d}'
    )
}

fn is_outer_parenthesized(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'(' || bytes[bytes.len() - 1] != b')' {
        return false;
    }
    let mut depth = 0usize;
    for (index, character) in text.char_indices() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && index + 1 < text.len() {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn command_length(rest: &str) -> usize {
    let after = &rest[1..];
    let letters = after
        .find(|character: char| !character.is_ascii_alphabetic())
        .unwrap_or(after.len());
    if letters > 0 {
        return 1 + letters;
    }
    1 + after.chars().next().map_or(0, char::len_utf8)
}

/// What stands inside the group `rest` opens, and how many bytes of `rest` the
/// whole group spends. A group left unclosed runs to the end, which is the
/// reading that loses nothing.
fn group(rest: &str) -> (&str, usize) {
    let mut depth = 0_usize;
    let mut at = 0;
    while at < rest.len() {
        let character = rest[at..].chars().next().expect("a byte remains");
        match character {
            '\\' => {
                at += command_length(&rest[at..]);
                continue;
            }
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return (&rest[1..at], at + 1);
                }
            }
            _ => {}
        }
        at += character.len_utf8();
    }
    (&rest[1..], rest.len())
}

fn write_math(scanner: &mut Scanner<'_>, style: Style, depth: u8, writer: &mut Writer) {
    while let Some(token) = scanner.next_token() {
        if writer.spent() {
            return;
        }
        match token {
            Token::Word(word) => writer.atom(word, Class::Ordinary, style.letters()),
            Token::Number(number) => writer.atom(number, Class::Ordinary, style.upright()),
            Token::Group(inside) => write_group(inside, style, depth, writer),
            Token::Symbol(character) => write_symbol(character, scanner, style, depth, writer),
            Token::Command(command) => write_command(command, scanner, style, depth, writer),
        }
    }
}

/// Draw one `{ ... }`. A group only holds things together in TeX, so it draws
/// as exactly what is inside it.
fn write_group(inside: &str, style: Style, depth: u8, writer: &mut Writer) {
    if depth >= MAXIMUM_DEPTH {
        writer.atom(inside, Class::Ordinary, style.letters());
        return;
    }
    write_math(&mut Scanner::new(inside), style, depth + 1, writer);
}

fn part(source: &str, style: Style, depth: u8, writer: &Writer, tight: bool) -> Writer {
    let mut rendered = writer.part(tight);
    if depth >= MAXIMUM_DEPTH {
        rendered.atom(source, Class::Ordinary, style.letters());
        return rendered;
    }
    write_math(&mut Scanner::new(source), style, depth + 1, &mut rendered);
    rendered
}

fn write_symbol(
    character: char,
    scanner: &mut Scanner<'_>,
    style: Style,
    depth: u8,
    writer: &mut Writer,
) {
    match character {
        '^' => write_script(Script::Above, scanner, style, depth, writer),
        '_' => write_script(Script::Below, scanner, style, depth, writer),
        // A column break inside a matrix or a case distinction, which has no
        // column to line up under here and reads as the gap it is.
        '&' => writer.gap(2),
        '~' => writer.gap(1),
        '\'' => writer.cling("\u{2032}", style.upright()),
        ':' if scanner.consume_immediate('=') => {
            writer.atom(":=", Class::Relation, style.upright());
        }
        '=' if scanner.consume_immediate(':') => {
            writer.atom("=:", Class::Relation, style.upright());
        }
        '|' => {
            let class = if writer.opens() {
                Class::Open
            } else {
                Class::Close
            };
            writer.atom("|", class, style.upright());
        }
        _ => {
            let mut buffer = [0; 4];
            // `a - b` subtracts; the same `-` after a relation, a fence or
            // nothing at all is the sign of what follows it, and hugs it.
            let class = match symbol_class(character) {
                Class::Binary if writer.opens() => Class::Prefix,
                class => class,
            };
            writer.atom(character.encode_utf8(&mut buffer), class, style.upright());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Above,
    Below,
}

/// Renders `^` or `_` scripts using Unicode super/subscript glyphs where every character has one;
/// otherwise falls back to `^`/`_` and parenthesizes multi-character scripts so `x^{q+1}` reads as
/// `x^(q+1)` rather than `x^q+1`.
fn write_script(
    side: Script,
    scanner: &mut Scanner<'_>,
    style: Style,
    depth: u8,
    writer: &mut Writer,
) {
    let argument = scanner.argument();
    cling_script(side, argument, style, depth, writer);
}

fn cling_script(side: Script, argument: &str, style: Style, depth: u8, writer: &mut Writer) {
    if argument.is_empty() {
        return;
    }
    let rendered = part(argument, style, depth, writer, true);
    if !writer.charge(&rendered) || rendered.pieces.is_empty() {
        return;
    }
    let text = rendered.text();
    if side == Script::Above {
        // `90^\circ` is standard LaTeX for degrees, and `f^\prime` /
        // `f^{\prime\prime}` are already superscript glyphs in Unicode.
        if text == "\u{2218}" {
            writer.cling("\u{00b0}", style.upright());
            return;
        }
        if !text.is_empty() && text.chars().all(|character| character == '\u{2032}') {
            writer.cling(&text, style.upright());
            return;
        }
    }
    if let Some(small) = small_characters(&text, side) {
        writer.cling(&small, style.upright());
        return;
    }
    writer.cling(
        if side == Script::Above { "^" } else { "_" },
        style.upright(),
    );
    let fenced = rendered.base_characters() > 1 && !is_outer_parenthesized(&text);
    if fenced {
        writer.cling("(", style.upright());
    }
    for piece in &rendered.pieces {
        writer.cling(&piece.text, piece.emphasis);
    }
    if fenced {
        writer.cling(")", style.upright());
    }
}

fn small_characters(text: &str, side: Script) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    text.chars()
        .map(|character| match side {
            Script::Above => superscript(character),
            Script::Below => subscript(character),
        })
        .collect()
}

fn superscript(character: char) -> Option<char> {
    Some(match character {
        '0' => '\u{2070}',
        '1' => '\u{00b9}',
        '2' => '\u{00b2}',
        '3' => '\u{00b3}',
        '4'..='9' => char::from_u32(0x2074 + u32::from(character) - u32::from('4'))?,
        '+' => '\u{207a}',
        '-' => '\u{207b}',
        '=' => '\u{207c}',
        '(' => '\u{207d}',
        ')' => '\u{207e}',
        'A' => '\u{1d2c}',
        'B' => '\u{1d2e}',
        'D' => '\u{1d30}',
        'E' => '\u{1d31}',
        'G' => '\u{1d33}',
        'H' => '\u{1d34}',
        'I' => '\u{1d35}',
        'J' => '\u{1d36}',
        'K' => '\u{1d37}',
        'L' => '\u{1d38}',
        'M' => '\u{1d39}',
        'N' => '\u{1d3a}',
        'O' => '\u{1d3c}',
        'P' => '\u{1d3e}',
        'R' => '\u{1d3f}',
        'T' => '\u{1d40}',
        'U' => '\u{1d41}',
        'V' => '\u{2c7d}',
        'W' => '\u{1d42}',
        'a' => '\u{1d43}',
        'b' => '\u{1d47}',
        'c' => '\u{1d9c}',
        'd' => '\u{1d48}',
        'e' => '\u{1d49}',
        'f' => '\u{1da0}',
        'g' => '\u{1d4d}',
        'h' => '\u{02b0}',
        'i' => '\u{2071}',
        'j' => '\u{02b2}',
        'k' => '\u{1d4f}',
        'l' => '\u{02e1}',
        'm' => '\u{1d50}',
        'n' => '\u{207f}',
        'o' => '\u{1d52}',
        'p' => '\u{1d56}',
        'r' => '\u{02b3}',
        's' => '\u{02e2}',
        't' => '\u{1d57}',
        'u' => '\u{1d58}',
        'v' => '\u{1d5b}',
        'w' => '\u{02b7}',
        'x' => '\u{02e3}',
        'y' => '\u{02b8}',
        'z' => '\u{1dbb}',
        _ => return None,
    })
}

fn subscript(character: char) -> Option<char> {
    Some(match character {
        '0'..='9' => char::from_u32(0x2080 + u32::from(character) - u32::from('0'))?,
        '+' => '\u{208a}',
        '-' => '\u{208b}',
        '=' => '\u{208c}',
        '(' => '\u{208d}',
        ')' => '\u{208e}',
        'a' => '\u{2090}',
        'e' => '\u{2091}',
        'h' => '\u{2095}',
        'i' => '\u{1d62}',
        'j' => '\u{2c7c}',
        'k' => '\u{2096}',
        'l' => '\u{2097}',
        'm' => '\u{2098}',
        'n' => '\u{2099}',
        'o' => '\u{2092}',
        'p' => '\u{209a}',
        'r' => '\u{1d63}',
        's' => '\u{209b}',
        't' => '\u{209c}',
        'u' => '\u{1d64}',
        'v' => '\u{1d65}',
        'x' => '\u{2093}',
        _ => return None,
    })
}

fn symbol_class(character: char) -> Class {
    match character {
        '+' | '*' | '-' | '\u{2212}' => Class::Binary,
        '=' | '<' | '>' => Class::Relation,
        '(' | '[' => Class::Open,
        ')' | ']' => Class::Close,
        ',' | ';' | ':' => Class::Punct,
        _ => Class::Ordinary,
    }
}

fn write_command(
    command: &str,
    scanner: &mut Scanner<'_>,
    style: Style,
    depth: u8,
    writer: &mut Writer,
) {
    let name = &command[1..];
    match name {
        "\\" | "newline" | "cr" => {
            scanner.skip_option();
            writer.row_break();
        }
        "," | ":" | ";" | " " | "thinspace" | "medspace" | "thickspace" | "enspace" => {
            writer.gap(1);
        }
        "quad" => writer.gap(2),
        "qquad" => writer.gap(4),
        // Sizes, alignment and phantom room: nothing a single line can say.
        "!" | "negthinspace" | "negmedspace" | "negthickspace" | "displaystyle" | "textstyle"
        | "scriptstyle" | "scriptscriptstyle" | "limits" | "nolimits" | "big" | "Big" | "bigg"
        | "Bigg" | "bigl" | "Bigl" | "biggl" | "Biggl" | "bigm" | "Bigm" | "biggm" | "Biggm"
        | "bigr" | "Bigr" | "biggr" | "Biggr" | "notag" | "nonumber" => {}
        "label" | "tag" | "hspace" | "vspace" => {
            scanner.consume_star();
            scanner.argument();
        }
        "phantom" | "hphantom" | "vphantom" | "color" => {
            scanner.argument();
        }
        "textcolor" => {
            scanner.argument();
            write_group(scanner.argument(), style, depth, writer);
        }
        "boxed" => {
            write_group(scanner.argument(), style, depth, writer);
        }
        "cancel" | "bcancel" | "xcancel" => {
            let struck = Style {
                struck: true,
                ..style
            };
            write_group(scanner.argument(), struck, depth, writer);
        }
        "left" | "right" | "middle" => {
            write_fence(scanner.argument(), name, style, writer);
        }
        "frac" | "dfrac" | "tfrac" | "cfrac" => {
            let over = scanner.argument();
            let under = scanner.argument();
            write_fraction(over, under, style, depth, writer);
        }
        "binom" | "dbinom" | "tbinom" => {
            let over = scanner.argument();
            let under = scanner.argument();
            write_binom(over, under, style, depth, writer);
        }
        "sqrt" => {
            let degree = scanner.option().map(str::to_owned);
            let inside = scanner.argument();
            write_root(degree.as_deref(), inside, style, depth, writer);
        }
        "overbrace" | "underbrace" => {
            write_brace_annotation(name == "overbrace", scanner, style, depth, writer);
        }
        "overset" | "stackrel" => {
            write_stack(Script::Above, scanner, style, depth, writer);
        }
        "underset" => {
            write_stack(Script::Below, scanner, style, depth, writer);
        }
        "xrightarrow" | "xleftarrow" => {
            write_extensible_arrow(name == "xrightarrow", scanner, style, depth, writer);
        }
        "not" => {
            write_not(scanner, style, depth, writer);
        }
        "pmod" => {
            write_pmod(scanner.argument(), true, style, depth, writer);
        }
        "pod" => {
            write_pmod(scanner.argument(), false, style, depth, writer);
        }
        "substack" => {
            let inside = scanner.argument();
            writer.matrix_depth = writer.matrix_depth.saturating_add(1);
            write_group(inside, style, depth, writer);
            writer.matrix_depth = writer.matrix_depth.saturating_sub(1);
        }
        "operatorname" => {
            scanner.consume_star();
            let inside = literal(scanner.argument());
            writer.atom(&inside, Class::Function, style.upright());
        }
        "text" | "textrm" | "textnormal" | "textsf" | "texttt" | "textup" => {
            let upright = Style {
                italic: false,
                ..style
            };
            write_text(scanner.argument(), upright, depth, writer);
        }
        "textbf" => {
            let bold = Style {
                italic: false,
                bold: true,
                ..style
            };
            write_text(scanner.argument(), bold, depth, writer);
        }
        "textit" | "textsl" | "emph" => {
            let slanted = Style {
                italic: true,
                ..style
            };
            write_text(scanner.argument(), slanted, depth, writer);
        }
        "mathrm" | "mathsf" | "mathtt" => {
            let upright = Style {
                italic: false,
                ..style
            };
            write_group(scanner.argument(), upright, depth, writer);
        }
        "mathbf" => {
            let bold = Style {
                italic: false,
                bold: true,
                ..style
            };
            write_group(scanner.argument(), bold, depth, writer);
        }
        "bm" | "boldsymbol" => {
            let bold = Style {
                italic: true,
                bold: true,
                ..style
            };
            write_group(scanner.argument(), bold, depth, writer);
        }
        "mathit" | "mathnormal" => {
            let slanted = Style {
                italic: true,
                ..style
            };
            write_group(scanner.argument(), slanted, depth, writer);
        }
        "mathbin" | "mathrel" | "mathord" | "mathop" | "mathopen" | "mathclose" | "mathpunct" => {
            let class = match name {
                "mathbin" => Class::Binary,
                "mathrel" => Class::Relation,
                "mathop" => Class::Function,
                "mathopen" => Class::Open,
                "mathclose" => Class::Close,
                "mathpunct" => Class::Punct,
                _ => Class::Ordinary,
            };
            let rendered = part(scanner.argument(), style, depth, writer, false);
            writer.embed(&rendered, class);
        }
        "mathbb" => {
            let inside = literal(scanner.argument());
            let drawn: String = inside.chars().map(double_struck).collect();
            writer.atom(&drawn, Class::Ordinary, style.upright());
        }
        "mathcal" | "mathscr" | "mathfrak" => {
            let start = scanner.at;
            let inside = literal(scanner.argument());
            let drawn: Option<String> = inside
                .chars()
                .map(|letter| styled_letter(letter, name == "mathfrak"))
                .collect();
            if let Some(drawn) = drawn {
                writer.atom(&drawn, Class::Ordinary, style.upright());
            } else {
                // Preserve the command and argument exactly if its alphabet
                // cannot express a letter, rather than silently changing style.
                writer.atom(
                    &format!("{command}{}", &scanner.source[start..scanner.at]),
                    Class::Ordinary,
                    style.upright(),
                );
            }
        }
        "begin" | "end" => write_environment(name == "begin", scanner, style, writer),
        _ => {
            if let Some(mark) = accent(name) {
                write_accent(mark, scanner.argument(), style, depth, writer);
            } else if let Some((text, class)) = symbol_command(name) {
                writer.atom(text, class, style.upright());
            } else if let Some(function) = function_name(name) {
                writer.atom(function, Class::Function, style.upright());
            } else if let Some((escaped, class)) = escaped_character(name) {
                writer.atom(escaped, class, style.upright());
            } else {
                // Use Class::Function so unknown commands stay spaced clear of adjacent letters.
                writer.atom(command, Class::Function, style.upright());
            }
        }
    }
}

/// Draw the delimiter a `\left`, `\right` or `\middle` names. A `.` names the
/// fence a writer wanted no mark for, and draws as nothing at all.
fn write_fence(argument: &str, role: &str, style: Style, writer: &mut Writer) {
    if argument.is_empty() || argument == "." {
        return;
    }
    let mut buffer = [0; 4];
    let (text, class) = match argument.strip_prefix('\\') {
        Some(name) => symbol_command(name)
            .or_else(|| escaped_character(name))
            .unwrap_or((argument, Class::Ordinary)),
        None => {
            let character = argument.chars().next().expect("the argument is not empty");
            (
                &*character.encode_utf8(&mut buffer),
                symbol_class(character),
            )
        }
    };
    let class = match role {
        "left" => match class {
            Class::Open | Class::Close | Class::Ordinary => Class::Open,
            other => other,
        },
        "right" => match class {
            Class::Open | Class::Close | Class::Ordinary => Class::Close,
            other => other,
        },
        _ => {
            // `\middle|` and `\middle\Vert` in set-builder notation separate
            // the element from its predicate, exactly as `\mid` does.
            if matches!(text, "|" | "\u{2016}" | "/") {
                Class::Relation
            } else {
                class
            }
        }
    };
    writer.atom(text, class, style.upright());
}

/// Draw a binomial coefficient `\binom{n}{k}` as `binom(n, k)`, keeping both
/// arguments distinct and copyable on one baseline.
fn write_binom(over: &str, under: &str, style: Style, depth: u8, writer: &mut Writer) {
    let top = part(over, style, depth, writer, false);
    let bottom = part(under, style, depth, writer, false);
    if !writer.charge(&top) || !writer.charge(&bottom) {
        return;
    }
    writer.atom("binom", Class::Function, style.upright());
    writer.atom("(", Class::Open, style.upright());
    writer.embed(&top, Class::Ordinary);
    writer.atom(",", Class::Punct, style.upright());
    writer.embed(&bottom, Class::Ordinary);
    writer.atom(")", Class::Close, style.upright());
}

/// Draw `\overbrace{expr}^{label}` or `\underbrace{expr}_{label}`: fence a
/// multi-atom expression when a script follows so the annotation applies to
/// the whole expression rather than only its last term.
fn write_brace_annotation(
    above: bool,
    scanner: &mut Scanner<'_>,
    style: Style,
    depth: u8,
    writer: &mut Writer,
) {
    let inside = scanner.argument();
    let rendered = part(inside, style, depth, writer, false);
    let expected = if above { '^' } else { '_' };
    let has_script = scanner.peek_nonspace() == Some(expected);
    write_fenced(
        &rendered,
        has_script && rendered.atoms > 1,
        Class::Ordinary,
        style,
        writer,
    );
    writer.previous = Class::Ordinary;
}

/// Renders `\overset`, `\stackrel`, and `\underset` while preserving the base symbol's spacing
/// `Class` (e.g. `a \overset{!}{=} b` stays `Relation`; `\underset{x \to 0}{\lim}` stays
/// `Function`).
fn write_stack(
    side: Script,
    scanner: &mut Scanner<'_>,
    style: Style,
    depth: u8,
    writer: &mut Writer,
) {
    let annotation = scanner.argument();
    let base = scanner.argument();
    let rendered_base = part(base, style, depth, writer, false);
    let class = if rendered_base.atoms == 1 {
        rendered_base.previous
    } else {
        Class::Ordinary
    };
    writer.embed(&rendered_base, class);
    cling_script(side, annotation, style, depth, writer);
}

fn write_extensible_arrow(
    right: bool,
    scanner: &mut Scanner<'_>,
    style: Style,
    depth: u8,
    writer: &mut Writer,
) {
    let below = scanner.option();
    let above = scanner.argument();
    writer.atom(
        if right { "\u{2192}" } else { "\u{2190}" },
        Class::Relation,
        style.upright(),
    );
    if let Some(below) = below {
        cling_script(Script::Below, below, style, depth, writer);
    }
    if !above.is_empty() {
        cling_script(Script::Above, above, style, depth, writer);
    }
}

fn write_not(scanner: &mut Scanner<'_>, style: Style, depth: u8, writer: &mut Writer) {
    let target = scanner.argument().trim();
    if target.is_empty() {
        writer.atom(r"\not", Class::Prefix, style.upright());
        return;
    }
    let negated = match target {
        "=" => Some(("\u{2260}", Class::Relation)),
        "<" => Some(("\u{226e}", Class::Relation)),
        ">" => Some(("\u{226f}", Class::Relation)),
        r"\in" => Some(("\u{2209}", Class::Relation)),
        r"\ni" => Some(("\u{220c}", Class::Relation)),
        r"\subset" => Some(("\u{2284}", Class::Relation)),
        r"\subseteq" => Some(("\u{2288}", Class::Relation)),
        r"\supset" => Some(("\u{2285}", Class::Relation)),
        r"\supseteq" => Some(("\u{2289}", Class::Relation)),
        r"\equiv" => Some(("\u{2262}", Class::Relation)),
        r"\sim" => Some(("\u{2241}", Class::Relation)),
        r"\simeq" => Some(("\u{2244}", Class::Relation)),
        r"\cong" => Some(("\u{2247}", Class::Relation)),
        r"\approx" => Some(("\u{2249}", Class::Relation)),
        r"\le" | r"\leq" | r"\leqslant" => Some(("\u{2270}", Class::Relation)),
        r"\ge" | r"\geq" | r"\geqslant" => Some(("\u{2271}", Class::Relation)),
        r"\prec" => Some(("\u{2280}", Class::Relation)),
        r"\succ" => Some(("\u{2281}", Class::Relation)),
        r"\preceq" => Some(("\u{22e0}", Class::Relation)),
        r"\succeq" => Some(("\u{22e1}", Class::Relation)),
        r"\mid" | "|" => Some(("\u{2224}", Class::Relation)),
        r"\parallel" => Some(("\u{2226}", Class::Relation)),
        r"\vdash" => Some(("\u{22ac}", Class::Relation)),
        r"\models" | r"\vDash" => Some(("\u{22ad}", Class::Relation)),
        r"\to" | r"\rightarrow" => Some(("\u{219b}", Class::Relation)),
        r"\Rightarrow" | r"\implies" => Some(("\u{21cf}", Class::Relation)),
        r"\leftarrow" | r"\gets" => Some(("\u{219a}", Class::Relation)),
        r"\Leftarrow" | r"\impliedby" => Some(("\u{21cd}", Class::Relation)),
        r"\leftrightarrow" => Some(("\u{21ae}", Class::Relation)),
        r"\Leftrightarrow" | r"\iff" => Some(("\u{21ce}", Class::Relation)),
        r"\exists" => Some(("\u{2204}", Class::Prefix)),
        _ => None,
    };
    if let Some((symbol, class)) = negated {
        writer.atom(symbol, class, style.upright());
        return;
    }
    let rendered = part(target, style, depth, writer, false);
    if !writer.charge(&rendered) {
        return;
    }
    let text = rendered.text();
    if text.is_empty() {
        return;
    }
    let mut chars = text.chars();
    let first = chars.next().expect("non-empty text");
    let mut slashed = String::with_capacity(text.len() + '\u{0338}'.len_utf8());
    slashed.push(first);
    slashed.push('\u{0338}');
    slashed.push_str(chars.as_str());
    let class = if rendered.atoms == 1 {
        rendered.previous
    } else {
        Class::Relation
    };
    writer.atom(&slashed, class, style.upright());
}

/// Draw `\pmod{n}` as `(mod n)` and `\pod{n}` as `(n)`, separated from what
/// precedes it.
fn write_pmod(argument: &str, with_mod: bool, style: Style, depth: u8, writer: &mut Writer) {
    let rendered = part(argument, style, depth, writer, false);
    if !writer.charge(&rendered) {
        return;
    }
    writer.gap(1);
    writer.atom("(", Class::Open, style.upright());
    if with_mod {
        writer.atom("mod", Class::Function, style.upright());
    }
    writer.embed(&rendered, Class::Ordinary);
    writer.atom(")", Class::Close, style.upright());
}

/// Draw text-mode content (`\text{...}`, `\textbf{...}`, `\textit{...}`),
/// preserving spaces and rendering inline `$...$` math embedded inside prose
/// such as `\text{if $x > 0$}`.
fn write_text(argument: &str, text_style: Style, depth: u8, writer: &mut Writer) {
    if !argument.contains('$') || depth >= MAXIMUM_DEPTH {
        let inside = literal(argument);
        writer.atom(&inside, Class::Ordinary, text_style.letters());
        return;
    }
    let mut rest = argument;
    let math_style = Style {
        italic: true,
        bold: text_style.bold,
        struck: text_style.struck,
    };
    while let Some(open) = find_unescaped_dollar(rest) {
        let before = &rest[..open];
        let after_open = &rest[open + 1..];
        let Some(close) = find_unescaped_dollar(after_open) else {
            break;
        };
        if !before.is_empty() {
            let chunk = literal(before);
            let ends_space = chunk.ends_with(char::is_whitespace);
            writer.atom(&chunk, Class::Ordinary, text_style.letters());
            if ends_space {
                writer.previous = Class::Spaced;
            }
        }
        let math_inside = &after_open[..close];
        if !math_inside.is_empty() {
            write_group(math_inside, math_style, depth, writer);
        }
        rest = &after_open[close + 1..];
        if rest.starts_with(char::is_whitespace) {
            writer.previous = Class::Spaced;
        }
    }
    if !rest.is_empty() {
        let chunk = literal(rest);
        writer.atom(&chunk, Class::Ordinary, text_style.letters());
    }
}

fn find_unescaped_dollar(source: &str) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += command_length(&source[index..]);
            continue;
        }
        if bytes[index] == b'$' {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// Renders `over/under` on one line, parenthesizing any side with more than one atom so `(a+b)/c`
/// is not misread as `a+(b/c)`, while leaving single-atom `1/2` and `ab/c` unfenced.
fn write_fraction(over: &str, under: &str, style: Style, depth: u8, writer: &mut Writer) {
    let numerator = part(over, style, depth, writer, true);
    let denominator = part(under, style, depth, writer, true);
    write_fenced(
        &numerator,
        numerator.atoms > 1,
        Class::Ordinary,
        style,
        writer,
    );
    writer.cling("/", style.upright());
    write_fenced(
        &denominator,
        denominator.atoms > 1,
        Class::Ordinary,
        style,
        writer,
    );
    writer.previous = Class::Ordinary;
}

fn write_root(degree: Option<&str>, inside: &str, style: Style, depth: u8, writer: &mut Writer) {
    let radical = match degree.map(str::trim) {
        None | Some("" | "2") => "\u{221a}",
        Some("3") => "\u{221b}",
        Some("4") => "\u{221c}",
        Some(other) => {
            // A degree Unicode has small characters for stands over the sign.
            // Otherwise keep the formula's TeX source: losing the degree would
            // change its meaning to a square root.
            let small = part(other, style, depth, writer, true);
            if !writer.charge(&small) {
                return;
            }
            let Some(small) = small_characters(&small.text(), Script::Above) else {
                // Force fallback to raw TeX source; omitting an unrenderable degree would
                // misrepresent it as a square root.
                writer.written = writer.limit.saturating_add(1);
                return;
            };
            writer.atom(&small, Class::Prefix, style.upright());
            "\u{221a}"
        }
    };
    writer.atom(radical, Class::Prefix, style.upright());
    let rendered = part(inside, style, depth, writer, true);
    // There is no bar over the radicand to say where it stops, so anything
    // longer than a single character is fenced: `√(x²)` cannot be read as the
    // square of a root the way `√x²` can.
    write_fenced(
        &rendered,
        rendered.base_characters() > 1,
        Class::Prefix,
        style,
        writer,
    );
    writer.previous = Class::Ordinary;
}

fn write_fenced(rendered: &Writer, fenced: bool, class: Class, style: Style, writer: &mut Writer) {
    let fenced = fenced && !is_outer_parenthesized(&rendered.text());
    if !fenced {
        writer.embed(rendered, class);
        return;
    }
    if !writer.charge(rendered) {
        return;
    }
    writer.atom("(", class, style.upright());
    for piece in &rendered.pieces {
        writer.cling(&piece.text, piece.emphasis);
    }
    writer.cling(")", style.upright());
}

/// Applies an accent mark to each base character, skipping combining marks and super/subscript
/// glyphs so `\bar{\hat{x}}` and `\vec{v_1}` place the mark over the base letter.
fn write_accent(mark: char, argument: &str, style: Style, depth: u8, writer: &mut Writer) {
    let rendered = part(argument, style, depth, writer, true);
    if !writer.charge(&rendered) || rendered.pieces.is_empty() {
        return;
    }
    let mut first = true;
    for piece in &rendered.pieces {
        let mut accented =
            String::with_capacity(piece.text.len() + piece.text.chars().count() * mark.len_utf8());
        let mut chars = piece.text.chars().peekable();
        while let Some(character) = chars.next() {
            accented.push(character);
            if is_combining_mark(character)
                || is_script_char(character)
                || character.is_whitespace()
            {
                continue;
            }
            while chars.peek().is_some_and(|next| is_combining_mark(*next)) {
                accented.push(chars.next().expect("peeked"));
            }
            accented.push(mark);
        }
        if first {
            writer.atom(&accented, Class::Ordinary, piece.emphasis);
            first = false;
        } else {
            writer.cling(&accented, piece.emphasis);
        }
    }
}

/// Renders `\begin`/`\end` environments as their semantic delimiter only (parens for `pmatrix`,
/// brackets for `bmatrix`, brace for `cases`), relying on `\\` for row breaks.
fn write_environment(opening: bool, scanner: &mut Scanner<'_>, style: Style, writer: &mut Writer) {
    let environment = scanner.argument();
    let environment = environment.trim().trim_end_matches('*');
    if opening {
        // An `array` may carry an optional placement `[t]`/`[b]` before its
        // column specification `{cc}`, and `alignat`/`subarray` carry a
        // specification argument as well.
        scanner.skip_option();
        if matches!(environment, "array" | "alignat" | "subarray") {
            scanner.argument();
            scanner.skip_option();
        }
    }
    let is_matrix = matches!(
        environment,
        "matrix"
            | "pmatrix"
            | "bmatrix"
            | "Bmatrix"
            | "vmatrix"
            | "Vmatrix"
            | "smallmatrix"
            | "psmallmatrix"
            | "bsmallmatrix"
            | "Bsmallmatrix"
            | "vsmallmatrix"
            | "Vsmallmatrix"
            | "array"
    );
    if is_matrix {
        if opening {
            writer.matrix_depth = writer.matrix_depth.saturating_add(1);
        } else {
            writer.matrix_depth = writer.matrix_depth.saturating_sub(1);
        }
    }
    let fences = match environment {
        "pmatrix" | "psmallmatrix" => ("(", ")"),
        "bmatrix" | "bsmallmatrix" => ("[", "]"),
        "Bmatrix" | "Bsmallmatrix" => ("{", "}"),
        "vmatrix" | "vsmallmatrix" => ("|", "|"),
        "Vmatrix" | "Vsmallmatrix" => ("\u{2016}", "\u{2016}"),
        "cases" | "dcases" => ("{", ""),
        "rcases" => ("", "}"),
        _ => return,
    };
    let (text, class) = if opening {
        (fences.0, Class::Open)
    } else {
        (fences.1, Class::Close)
    };
    writer.atom(text, class, style.upright());
}

/// Unescapes `\text`/`\operatorname` content, resolving TeX spacing commands (`\,`, `\;`, `\:`, `\
/// `, `\!`) and escaped characters so they do not appear as stray punctuation.
fn literal(argument: &str) -> String {
    if !argument.contains(['\\', '~']) {
        return argument.to_owned();
    }
    let mut text = String::with_capacity(argument.len());
    let mut rest = argument;
    while let Some(at) = rest.find(['\\', '~']) {
        text.push_str(&rest[..at]);
        let hit = rest.as_bytes()[at];
        if hit == b'~' {
            text.push(' ');
            rest = &rest[at + 1..];
            continue;
        }
        let after = &rest[at + 1..];
        match after.chars().next() {
            Some(',' | ';' | ':' | ' ') => {
                text.push(' ');
                rest = &after[1..];
            }
            Some('!') => {
                rest = &after[1..];
            }
            Some(character @ ('{' | '}' | '$' | '%' | '&' | '#' | '_' | '\\' | '^' | '~')) => {
                text.push(character);
                rest = &after[character.len_utf8()..];
            }
            _ => {
                text.push('\\');
                rest = after;
            }
        }
    }
    text.push_str(rest);
    text
}

/// The letter or digit a `\mathbb` draws as, using Unicode's double-struck
/// alphabets covered by the bundled math face.
fn double_struck(character: char) -> char {
    match character {
        'C' => '\u{2102}',
        'H' => '\u{210d}',
        'N' => '\u{2115}',
        'P' => '\u{2119}',
        'Q' => '\u{211a}',
        'R' => '\u{211d}',
        'Z' => '\u{2124}',
        'A'..='Z' => {
            char::from_u32(0x1d538 + u32::from(character) - u32::from('A')).unwrap_or(character)
        }
        'a'..='z' => {
            char::from_u32(0x1d552 + u32::from(character) - u32::from('a')).unwrap_or(character)
        }
        '0'..='9' => {
            char::from_u32(0x1d7d8 + u32::from(character) - u32::from('0')).unwrap_or(character)
        }
        other => other,
    }
}

fn accent(name: &str) -> Option<char> {
    Some(match name {
        "hat" | "widehat" => '\u{0302}',
        "bar" | "overline" => '\u{0304}',
        "tilde" | "widetilde" => '\u{0303}',
        "vec" | "overrightarrow" => '\u{20d7}',
        "dot" => '\u{0307}',
        "ddot" => '\u{0308}',
        "acute" => '\u{0301}',
        "grave" => '\u{0300}',
        "check" => '\u{030c}',
        "breve" => '\u{0306}',
        "mathring" => '\u{030a}',
        "underline" => '\u{0332}',
        _ => return None,
    })
}

fn function_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "arccos" => "arccos",
        "arccosh" => "arccosh",
        "arccot" => "arccot",
        "arccsc" => "arccsc",
        "arcsec" => "arcsec",
        "arcsin" => "arcsin",
        "arcsinh" => "arcsinh",
        "arctan" => "arctan",
        "arctanh" => "arctanh",
        "arg" => "arg",
        "argmax" => "argmax",
        "argmin" => "argmin",
        "cos" => "cos",
        "cosh" => "cosh",
        "cot" => "cot",
        "coth" => "coth",
        "csc" => "csc",
        "deg" => "deg",
        "det" => "det",
        "dim" => "dim",
        "exp" => "exp",
        "gcd" => "gcd",
        "hom" => "hom",
        "inf" => "inf",
        "ker" => "ker",
        "lcm" => "lcm",
        "lg" => "lg",
        "lim" => "lim",
        "liminf" => "liminf",
        "limsup" => "limsup",
        "ln" => "ln",
        "log" => "log",
        "max" => "max",
        "min" => "min",
        "mod" | "bmod" => "mod",
        "Pr" => "Pr",
        "sec" => "sec",
        "sgn" => "sgn",
        "sin" => "sin",
        "sinh" => "sinh",
        "sup" => "sup",
        "tan" => "tan",
        "tanh" => "tanh",
        _ => return None,
    })
}

fn escaped_character(name: &str) -> Option<(&'static str, Class)> {
    Some(match name {
        "{" => ("{", Class::Open),
        "}" => ("}", Class::Close),
        "$" => ("$", Class::Ordinary),
        "%" => ("%", Class::Ordinary),
        "&" => ("&", Class::Ordinary),
        "#" => ("#", Class::Ordinary),
        "_" => ("_", Class::Ordinary),
        "|" => ("\u{2016}", Class::Ordinary),
        _ => return None,
    })
}

fn symbol_command(name: &str) -> Option<(&'static str, Class)> {
    Some(match name {
        "alpha" => ("\u{3b1}", Class::Ordinary),
        "beta" => ("\u{3b2}", Class::Ordinary),
        "gamma" => ("\u{3b3}", Class::Ordinary),
        "delta" => ("\u{3b4}", Class::Ordinary),
        "epsilon" | "varepsilon" => ("\u{3b5}", Class::Ordinary),
        "zeta" => ("\u{3b6}", Class::Ordinary),
        "eta" => ("\u{3b7}", Class::Ordinary),
        "theta" => ("\u{3b8}", Class::Ordinary),
        "vartheta" => ("\u{3d1}", Class::Ordinary),
        "iota" => ("\u{3b9}", Class::Ordinary),
        "kappa" => ("\u{3ba}", Class::Ordinary),
        "varkappa" => ("\u{3f0}", Class::Ordinary),
        "lambda" => ("\u{3bb}", Class::Ordinary),
        "mu" => ("\u{3bc}", Class::Ordinary),
        "nu" => ("\u{3bd}", Class::Ordinary),
        "xi" => ("\u{3be}", Class::Ordinary),
        "pi" => ("\u{3c0}", Class::Ordinary),
        "varpi" => ("\u{3d6}", Class::Ordinary),
        "rho" => ("\u{3c1}", Class::Ordinary),
        "varrho" => ("\u{3f1}", Class::Ordinary),
        "sigma" => ("\u{3c3}", Class::Ordinary),
        "varsigma" => ("\u{3c2}", Class::Ordinary),
        "tau" => ("\u{3c4}", Class::Ordinary),
        "upsilon" => ("\u{3c5}", Class::Ordinary),
        "phi" => ("\u{3d5}", Class::Ordinary),
        "varphi" => ("\u{3c6}", Class::Ordinary),
        "chi" => ("\u{3c7}", Class::Ordinary),
        "psi" => ("\u{3c8}", Class::Ordinary),
        "omega" => ("\u{3c9}", Class::Ordinary),
        "Gamma" => ("\u{393}", Class::Ordinary),
        "Delta" => ("\u{394}", Class::Ordinary),
        "Theta" => ("\u{398}", Class::Ordinary),
        "Lambda" => ("\u{39b}", Class::Ordinary),
        "Xi" => ("\u{39e}", Class::Ordinary),
        "Pi" => ("\u{3a0}", Class::Ordinary),
        "Sigma" => ("\u{3a3}", Class::Ordinary),
        "Upsilon" => ("\u{3a5}", Class::Ordinary),
        "Phi" => ("\u{3a6}", Class::Ordinary),
        "Psi" => ("\u{3a8}", Class::Ordinary),
        "Omega" => ("\u{3a9}", Class::Ordinary),

        "land" | "wedge" => ("\u{2227}", Class::Binary),
        "lor" | "vee" => ("\u{2228}", Class::Binary),
        "lnot" | "neg" => ("\u{ac}", Class::Prefix),
        "forall" => ("\u{2200}", Class::Prefix),
        "exists" => ("\u{2203}", Class::Prefix),
        "nexists" => ("\u{2204}", Class::Prefix),
        "top" => ("\u{22a4}", Class::Ordinary),
        "bot" => ("\u{22a5}", Class::Ordinary),
        "vdash" => ("\u{22a2}", Class::Relation),
        "nvdash" => ("\u{22ac}", Class::Relation),
        "dashv" => ("\u{22a3}", Class::Relation),
        "models" | "vDash" => ("\u{22a8}", Class::Relation),
        "nvDash" => ("\u{22ad}", Class::Relation),
        "Vdash" => ("\u{22a9}", Class::Relation),
        "therefore" => ("\u{2234}", Class::Relation),
        "because" => ("\u{2235}", Class::Relation),

        "in" => ("\u{2208}", Class::Relation),
        "notin" => ("\u{2209}", Class::Relation),
        "ni" => ("\u{220b}", Class::Relation),
        "subset" => ("\u{2282}", Class::Relation),
        "subseteq" => ("\u{2286}", Class::Relation),
        "subsetneq" => ("\u{228a}", Class::Relation),
        "nsubseteq" => ("\u{2288}", Class::Relation),
        "supset" => ("\u{2283}", Class::Relation),
        "supseteq" => ("\u{2287}", Class::Relation),
        "supsetneq" => ("\u{228b}", Class::Relation),
        "nsupseteq" => ("\u{2289}", Class::Relation),
        "sqsubset" => ("\u{228f}", Class::Relation),
        "sqsubseteq" => ("\u{2291}", Class::Relation),
        "sqsupset" => ("\u{2290}", Class::Relation),
        "sqsupseteq" => ("\u{2292}", Class::Relation),
        "cup" => ("\u{222a}", Class::Binary),
        "cap" => ("\u{2229}", Class::Binary),
        "sqcup" => ("\u{2294}", Class::Binary),
        "sqcap" => ("\u{2293}", Class::Binary),
        "uplus" => ("\u{228e}", Class::Binary),
        "setminus" | "smallsetminus" => ("\u{2216}", Class::Binary),
        "emptyset" | "varnothing" => ("\u{2205}", Class::Ordinary),
        "complement" => ("\u{2201}", Class::Ordinary),
        "bigcup" => ("\u{22c3}", Class::BigOp),
        "bigcap" => ("\u{22c2}", Class::BigOp),
        "bigvee" => ("\u{22c1}", Class::BigOp),
        "bigwedge" => ("\u{22c0}", Class::BigOp),
        "bigsqcup" => ("\u{2a06}", Class::BigOp),
        "biguplus" => ("\u{2a04}", Class::BigOp),

        "to" | "rightarrow" => ("\u{2192}", Class::Relation),
        "gets" | "leftarrow" => ("\u{2190}", Class::Relation),
        "leftrightarrow" => ("\u{2194}", Class::Relation),
        "longrightarrow" => ("\u{27f6}", Class::Relation),
        "longleftarrow" => ("\u{27f5}", Class::Relation),
        "longleftrightarrow" => ("\u{27f7}", Class::Relation),
        "Rightarrow" => ("\u{21d2}", Class::Relation),
        "Leftarrow" => ("\u{21d0}", Class::Relation),
        "Leftrightarrow" => ("\u{21d4}", Class::Relation),
        "implies" | "Longrightarrow" => ("\u{27f9}", Class::Relation),
        "impliedby" | "Longleftarrow" => ("\u{27f8}", Class::Relation),
        "iff" | "Longleftrightarrow" => ("\u{27fa}", Class::Relation),
        "mapsto" => ("\u{21a6}", Class::Relation),
        "longmapsto" => ("\u{27fc}", Class::Relation),
        "hookrightarrow" => ("\u{21aa}", Class::Relation),
        "hookleftarrow" => ("\u{21a9}", Class::Relation),
        "twoheadrightarrow" => ("\u{21a0}", Class::Relation),
        "rightleftharpoons" => ("\u{21cc}", Class::Relation),
        "leadsto" | "rightsquigarrow" => ("\u{21dd}", Class::Relation),
        "nrightarrow" => ("\u{219b}", Class::Relation),
        "nRightarrow" => ("\u{21cf}", Class::Relation),
        "nleftarrow" => ("\u{219a}", Class::Relation),
        "nLeftarrow" => ("\u{21cd}", Class::Relation),
        "nleftrightarrow" => ("\u{21ae}", Class::Relation),
        "nLeftrightarrow" => ("\u{21ce}", Class::Relation),
        "uparrow" => ("\u{2191}", Class::Ordinary),
        "downarrow" => ("\u{2193}", Class::Ordinary),
        "updownarrow" => ("\u{2195}", Class::Ordinary),
        "Uparrow" => ("\u{21d1}", Class::Ordinary),
        "Downarrow" => ("\u{21d3}", Class::Ordinary),
        "Updownarrow" => ("\u{21d5}", Class::Ordinary),
        "nearrow" => ("\u{2197}", Class::Relation),
        "searrow" => ("\u{2198}", Class::Relation),
        "swarrow" => ("\u{2199}", Class::Relation),
        "nwarrow" => ("\u{2196}", Class::Relation),

        "le" | "leq" => ("\u{2264}", Class::Relation),
        "ge" | "geq" => ("\u{2265}", Class::Relation),
        "leqslant" => ("\u{2a7d}", Class::Relation),
        "geqslant" => ("\u{2a7e}", Class::Relation),
        "nless" => ("\u{226e}", Class::Relation),
        "ngtr" => ("\u{226f}", Class::Relation),
        "nleq" => ("\u{2270}", Class::Relation),
        "ngeq" => ("\u{2271}", Class::Relation),
        "lesssim" => ("\u{2272}", Class::Relation),
        "gtrsim" => ("\u{2273}", Class::Relation),
        "ne" | "neq" => ("\u{2260}", Class::Relation),
        "approx" => ("\u{2248}", Class::Relation),
        "napprox" => ("\u{2249}", Class::Relation),
        "equiv" => ("\u{2261}", Class::Relation),
        "nequiv" => ("\u{2262}", Class::Relation),
        "sim" => ("\u{223c}", Class::Relation),
        "nsim" => ("\u{2241}", Class::Relation),
        "simeq" => ("\u{2243}", Class::Relation),
        "nsimeq" => ("\u{2244}", Class::Relation),
        "cong" => ("\u{2245}", Class::Relation),
        "ncong" => ("\u{2247}", Class::Relation),
        "propto" => ("\u{221d}", Class::Relation),
        "ll" => ("\u{226a}", Class::Relation),
        "gg" => ("\u{226b}", Class::Relation),
        "prec" => ("\u{227a}", Class::Relation),
        "succ" => ("\u{227b}", Class::Relation),
        "preceq" => ("\u{2aaf}", Class::Relation),
        "succeq" => ("\u{2ab0}", Class::Relation),
        "nprec" => ("\u{2280}", Class::Relation),
        "nsucc" => ("\u{2281}", Class::Relation),
        "doteq" => ("\u{2250}", Class::Relation),
        "triangleq" => ("\u{225c}", Class::Relation),
        "coloneqq" => ("\u{2254}", Class::Relation),
        "eqqcolon" => ("\u{2255}", Class::Relation),
        "asymp" => ("\u{224d}", Class::Relation),
        "perp" => ("\u{22a5}", Class::Relation),
        "parallel" => ("\u{2225}", Class::Relation),
        "nparallel" => ("\u{2226}", Class::Relation),
        "bowtie" => ("\u{22c8}", Class::Relation),
        "smile" => ("\u{2323}", Class::Relation),
        "frown" => ("\u{2322}", Class::Relation),
        "mid" => ("|", Class::Relation),
        "vert" => ("|", Class::Ordinary),
        "lvert" => ("|", Class::Open),
        "rvert" => ("|", Class::Close),
        "Vert" => ("\u{2016}", Class::Ordinary),
        "lVert" => ("\u{2016}", Class::Open),
        "rVert" => ("\u{2016}", Class::Close),
        "nmid" => ("\u{2224}", Class::Relation),
        "colon" => (":", Class::Punct),

        "times" => ("\u{d7}", Class::Binary),
        "cdot" => ("\u{22c5}", Class::Binary),
        "div" => ("\u{f7}", Class::Binary),
        "pm" => ("\u{b1}", Class::Binary),
        "mp" => ("\u{2213}", Class::Binary),
        "ast" => ("\u{2217}", Class::Binary),
        "star" => ("\u{22c6}", Class::Binary),
        "circ" => ("\u{2218}", Class::Binary),
        "bullet" => ("\u{2219}", Class::Binary),
        "oplus" => ("\u{2295}", Class::Binary),
        "ominus" => ("\u{2296}", Class::Binary),
        "otimes" => ("\u{2297}", Class::Binary),
        "odot" => ("\u{2299}", Class::Binary),
        "boxplus" => ("\u{229e}", Class::Binary),
        "boxminus" => ("\u{229f}", Class::Binary),
        "boxtimes" => ("\u{22a0}", Class::Binary),
        "triangle" | "bigtriangleup" => ("\u{25b3}", Class::Binary),
        "bigtriangledown" => ("\u{25bd}", Class::Binary),
        "triangledown" => ("\u{25bf}", Class::Binary),
        "triangleleft" => ("\u{25c3}", Class::Binary),
        "triangleright" => ("\u{25b9}", Class::Binary),
        "diamond" => ("\u{22c4}", Class::Binary),
        "wr" => ("\u{2240}", Class::Binary),
        "amalg" => ("\u{2a3f}", Class::Binary),
        "ltimes" => ("\u{22c9}", Class::Binary),
        "rtimes" => ("\u{22ca}", Class::Binary),
        "sum" => ("\u{2211}", Class::BigOp),
        "prod" => ("\u{220f}", Class::BigOp),
        "coprod" => ("\u{2210}", Class::BigOp),
        "int" => ("\u{222b}", Class::BigOp),
        "iint" => ("\u{222c}", Class::BigOp),
        "iiint" => ("\u{222d}", Class::BigOp),
        "iiiint" => ("\u{2a0c}", Class::BigOp),
        "oint" => ("\u{222e}", Class::BigOp),
        "oiint" => ("\u{222f}", Class::BigOp),
        "bigoplus" => ("\u{2a01}", Class::BigOp),
        "bigotimes" => ("\u{2a02}", Class::BigOp),
        "bigodot" => ("\u{2a00}", Class::BigOp),
        "partial" => ("\u{2202}", Class::Ordinary),
        "nabla" => ("\u{2207}", Class::Ordinary),
        "surd" => ("\u{221a}", Class::Prefix),

        "infty" => ("\u{221e}", Class::Ordinary),
        "aleph" => ("\u{2135}", Class::Ordinary),
        "hbar" | "hslash" => ("\u{210f}", Class::Ordinary),
        "ell" => ("\u{2113}", Class::Ordinary),
        "imath" => ("\u{131}", Class::Ordinary),
        "jmath" => ("\u{237}", Class::Ordinary),
        "Re" => ("\u{211c}", Class::Ordinary),
        "Im" => ("\u{2111}", Class::Ordinary),
        "wp" => ("\u{2118}", Class::Ordinary),
        "angle" => ("\u{2220}", Class::Ordinary),
        "measuredangle" => ("\u{2221}", Class::Ordinary),
        "sphericalangle" => ("\u{2222}", Class::Ordinary),
        "degree" => ("\u{b0}", Class::Ordinary),
        "prime" => ("\u{2032}", Class::Ordinary),
        "dagger" => ("\u{2020}", Class::Ordinary),
        "ddagger" => ("\u{2021}", Class::Ordinary),
        "checkmark" => ("\u{2713}", Class::Ordinary),
        "clubsuit" => ("\u{2663}", Class::Ordinary),
        "diamondsuit" => ("\u{2662}", Class::Ordinary),
        "heartsuit" => ("\u{2661}", Class::Ordinary),
        "spadesuit" => ("\u{2660}", Class::Ordinary),
        "flat" => ("\u{266d}", Class::Ordinary),
        "natural" => ("\u{266e}", Class::Ordinary),
        "sharp" => ("\u{266f}", Class::Ordinary),
        "backslash" => ("\\", Class::Ordinary),
        "square" | "blacksquare" | "qed" => ("\u{220e}", Class::Ordinary),
        "ldots" | "dots" | "dotsc" | "dotso" => ("\u{2026}", Class::Ordinary),
        "cdots" | "dotsb" | "dotsm" | "dotsi" => ("\u{22ef}", Class::Ordinary),
        "vdots" => ("\u{22ee}", Class::Ordinary),
        "ddots" => ("\u{22f1}", Class::Ordinary),

        "langle" => ("\u{27e8}", Class::Open),
        "rangle" => ("\u{27e9}", Class::Close),
        "lceil" => ("\u{2308}", Class::Open),
        "rceil" => ("\u{2309}", Class::Close),
        "lfloor" => ("\u{230a}", Class::Open),
        "rfloor" => ("\u{230b}", Class::Close),
        "llbracket" => ("\u{27e6}", Class::Open),
        "rrbracket" => ("\u{27e7}", Class::Close),
        "ulcorner" => ("\u{231c}", Class::Open),
        "urcorner" => ("\u{231d}", Class::Close),
        "llcorner" => ("\u{231e}", Class::Open),
        "lrcorner" => ("\u{231f}", Class::Close),
        "lbrace" => ("{", Class::Open),
        "rbrace" => ("}", Class::Close),
        "lbrack" => ("[", Class::Open),
        "rbrack" => ("]", Class::Close),
        _ => return None,
    })
}

/// Unicode has one script alphabet shared by mathcal and mathscr.
fn styled_letter(letter: char, fraktur: bool) -> Option<char> {
    const SCRIPT: &str = "𝒜ℬ𝒞𝒟ℰℱ𝒢ℋℐ𝒥𝒦ℒℳ𝒩𝒪𝒫𝒬ℛ𝒮𝒯𝒰𝒱𝒲𝒳𝒴𝒵𝒶𝒷𝒸𝒹ℯ𝒻ℊ𝒽𝒾𝒿𝓀𝓁𝓂𝓃ℴ𝓅𝓆𝓇𝓈𝓉𝓊𝓋𝓌𝓍𝓎𝓏";
    const FRAKTUR: &str = "𝔄𝔅ℭ𝔇𝔈𝔉𝔊ℌℑ𝔍𝔎𝔏𝔐𝔑𝔒𝔓𝔔ℜ𝔖𝔗𝔘𝔙𝔚𝔛𝔜ℨ𝔞𝔟𝔠𝔡𝔢𝔣𝔤𝔥𝔦𝔧𝔨𝔩𝔪𝔫𝔬𝔭𝔮𝔯𝔰𝔱𝔲𝔳𝔴𝔵𝔶𝔷";
    let index = match letter {
        'A'..='Z' => letter as usize - 'A' as usize,
        'a'..='z' => 26 + letter as usize - 'a' as usize,
        _ if !letter.is_alphabetic() => return Some(letter),
        _ => return None,
    };
    (if fraktur { FRAKTUR } else { SCRIPT }).chars().nth(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(source: &str) -> String {
        render(source, Rows::Broken)
            .expect("the formula draws within its allowance")
            .iter()
            .map(|piece| piece.text.as_str())
            .collect()
    }

    #[test]
    fn script_and_fraktur_letters_keep_their_style_and_copy_the_drawn_symbols() {
        let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let script = drawn(&format!("\\mathcal{{{alphabet}}}"));
        assert_eq!(script, drawn(&format!("\\mathscr{{{alphabet}}}")));
        assert!(script.contains("𝒩𝒪"));
        let fraktur = drawn(&format!("\\mathfrak{{{alphabet}}}"));
        assert!(fraktur.contains('𝔤'));
        assert!(fraktur.contains('ℭ'));
        let font = crate::test_support::test_font();
        for letter in script.chars().chain(fraktur.chars()) {
            assert_ne!(font.glyph(letter).1, 0, "bundled faces must draw {letter}");
        }
        assert_eq!(drawn(r"\mathcal{α}"), r"\mathcal{α}");
        assert_eq!(drawn(r"\mathfrak{Ж}"), r"\mathfrak{Ж}");
        assert_eq!(drawn(r"\mathbb{N}"), "ℕ");
    }

    fn slanted(source: &str) -> Vec<(String, bool)> {
        render(source, Rows::Broken)
            .expect("the formula draws within its allowance")
            .into_iter()
            .map(|piece| (piece.text, piece.emphasis.italic))
            .collect()
    }

    #[test]
    fn what_a_symbol_is_decides_the_space_around_it() {
        assert_eq!(drawn("a=b+c"), "a = b + c", "operators are held apart");
        assert_eq!(drawn("f(x)"), "f(x)", "and a fence is not");
        assert_eq!(
            drawn("f(x,y)"),
            "f(x, y)",
            "a comma takes the space after it"
        );
        assert_eq!(drawn("-x"), "-x", "a leading sign hugs what it signs");
        assert_eq!(
            drawn("a-b"),
            "a - b",
            "the same mark between two things subtracts"
        );
        assert_eq!(
            drawn("a=-b"),
            "a = -b",
            "and after a relation it signs again"
        );
        assert_eq!(
            drawn(r"\neg a"),
            "\u{ac}a",
            "a negation hugs what it negates"
        );
        assert_eq!(drawn(r"\sin x"), "sin x", "a named operator stands clear");
        assert_eq!(drawn(r"n \le m"), "n \u{2264} m");
    }

    #[test]
    fn a_name_is_slanted_and_everything_around_it_is_not() {
        assert_eq!(
            slanted("hasTicket(v)"),
            vec![
                ("hasTicket".to_owned(), true),
                ("(".to_owned(), false),
                ("v".to_owned(), true),
                (")".to_owned(), false),
            ],
            "a name reads as a name rather than as one word with the fence"
        );
        assert_eq!(
            slanted(r"\text{if } x"),
            vec![("if ".to_owned(), false), ("x".to_owned(), true)],
            "and words written as words stand upright"
        );
    }

    #[test]
    fn a_fraction_and_a_root_read_on_the_one_line_there_is() {
        assert_eq!(drawn(r"\frac{1}{2}"), "1/2");
        assert_eq!(
            drawn(r"\frac{a+b}{c}"),
            "(a+b)/c",
            "a numerator of more than one thing is fenced, so it cannot be misread"
        );
        assert_eq!(drawn(r"\sqrt{2}"), "\u{221a}2");
        assert_eq!(drawn(r"\sqrt{a+b}"), "\u{221a}(a+b)");
        assert_eq!(
            drawn(r"\sqrt{x^2}"),
            "\u{221a}(x\u{b2})",
            "a radical with no bar over it must say where it stops"
        );
        assert_eq!(drawn(r"\sqrt[3]{x}"), "\u{221b}x");
        assert_eq!(drawn(r"\sqrt[5]{x}"), "\u{2075}\u{221a}x");
    }

    #[test]
    fn a_root_with_an_undrawable_degree_leaves_the_formula_as_source() {
        for source in [
            r"\sqrt[q]{x}",
            r"\sqrt[\alpha]{x}",
            r"\sqrt[3q]{x}",
            r"\frac{1}{\sqrt[q]{x}}",
        ] {
            for rows in [Rows::Joined, Rows::Broken] {
                assert!(render(source, rows).is_none(), "{source}");
            }
        }
        assert_eq!(drawn(r"\sqrt[3]{x}"), "\u{221b}x");
        assert_eq!(drawn(r"\sqrt{x}"), "\u{221a}x");
    }

    #[test]
    fn a_script_is_small_where_unicode_has_it_and_named_where_it_does_not() {
        assert_eq!(drawn("x^2"), "x\u{b2}");
        assert_eq!(drawn("x_i"), "x\u{1d62}");
        assert_eq!(
            drawn(r"\sum_{i=1}^{n}"),
            "\u{2211}\u{1d62}\u{208c}\u{2081}\u{207f}"
        );
        assert_eq!(
            drawn("x^{q+1}"),
            "x^(q+1)",
            "a script Unicode cannot draw small says so instead of lying about it"
        );
        assert_eq!(drawn("x^q"), "x^q", "and one thing needs no fence");
    }

    #[test]
    fn an_environment_keeps_the_fence_it_means_and_its_rows() {
        assert_eq!(
            drawn(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}"),
            "(a  b\nc  d)",
            "the parentheses of a pmatrix are the notation, its columns are not"
        );
        assert_eq!(
            render(r"a \\ b", Rows::Joined)
                .expect("the formula draws within its allowance")
                .iter()
                .map(|piece| piece.text.as_str())
                .collect::<String>(),
            "a b",
            "a formula inside a sentence has no room to break the sentence"
        );
    }

    #[test]
    fn a_command_nothing_here_knows_is_shown_as_it_was_written() {
        assert_eq!(
            drawn(r"a \unknowable b"),
            r"a \unknowable b",
            "hiding it would claim the formula says something it does not"
        );
    }

    #[test]
    fn a_group_is_only_read_so_deep() {
        let nested = format!("{}x{}", "{".repeat(64), "}".repeat(64));
        assert!(
            drawn(&nested).contains('x'),
            "what is past the last level read is still shown"
        );
    }

    #[test]
    fn a_formula_never_draws_as_more_than_its_allowance() {
        for source in [
            r"admitted(v)=hasTicket(v)\land\neg\left(isBanned(v)\lor isLate(v)\right)",
            &"=".repeat(400),
            &"&".repeat(400),
            &"a&".repeat(200),
            &"a=".repeat(200),
            &"+=".repeat(200),
            &r"\qquad".repeat(60),
            &"~".repeat(400),
            r"\frac{-b \pm \sqrt{b^2-4ac}}{2a}",
            r"\begin{cases} x & \text{if } x > 0 \\ -x & \text{otherwise} \end{cases}",
            r"\sum_{i=1}^{n} \alpha_i \cdot \beta_i \le \frac{a+b}{c}",
        ] {
            let drawn: usize = render(source, Rows::Broken)
                .expect("none of these reaches the allowance")
                .iter()
                .map(|piece| piece.text.chars().count())
                .sum();
            let allowed = source.chars().count() * EXPANSION + EXPANSION_ROOM;
            assert!(
                drawn <= allowed,
                "{source:?} draws as {drawn} characters where the layout allowance projected {allowed}"
            );
        }
    }

    #[test]
    fn a_formula_past_its_allowance_is_left_as_the_text_it_was_written_as() {
        assert!(
            render_within("a=b+c=d+e", Rows::Broken, 4).is_none(),
            "half a formula is worse than the source it was written as"
        );
        assert!(render_within("a=b+c=d+e", Rows::Broken, 64).is_some());
    }

    fn joined(source: &str) -> String {
        render(source, Rows::Joined)
            .expect("the formula draws within its allowance")
            .iter()
            .map(|piece| piece.text.as_str())
            .collect()
    }

    #[test]
    fn named_functions_hug_parentheses_and_stay_spaced_in_tight_regions() {
        assert_eq!(drawn(r"\sin(u)"), "sin(u)");
        assert_eq!(drawn(r"\cos(u)"), "cos(u)");
        assert_eq!(drawn(r"\tan(u)"), "tan(u)");
        assert_eq!(drawn(r"\sin^2(u)"), "sin\u{b2}(u)");
        assert_eq!(drawn(r"\sin x"), "sin x");
        assert_eq!(
            drawn(r"\sum_{i=1}^{n} (x_i)"),
            "\u{2211}\u{1d62}\u{208c}\u{2081}\u{207f} (x\u{1d62})"
        );
        assert_eq!(drawn(r"\frac{\sin x}{\cos x}"), "(sin x)/(cos x)");
        assert_eq!(drawn(r"\frac{\ln x}{x}"), "(ln x)/x");
        assert_eq!(drawn(r"\sqrt{\sin x}"), "\u{221a}(sin x)");
        assert_eq!(drawn(r"e^{\sin x}"), "e^(sin x)");
        assert_eq!(drawn(r"\frac{1}{a \bmod b}"), "1/(a mod b)");
    }

    #[test]
    fn style_wrappers_parse_math_and_text_preserves_spacing_and_embedded_math() {
        let bold_alpha = render(r"\boldsymbol{\alpha}", Rows::Broken).unwrap();
        assert_eq!(bold_alpha.len(), 1);
        assert_eq!(bold_alpha[0].text, "\u{3b1}");
        assert!(bold_alpha[0].emphasis.bold);

        let bold_nabla = render(r"\bm{\nabla} f", Rows::Broken).unwrap();
        assert_eq!(
            bold_nabla
                .iter()
                .map(|piece| (
                    piece.text.as_str(),
                    piece.emphasis.bold,
                    piece.emphasis.italic
                ))
                .collect::<Vec<_>>(),
            vec![("\u{2207}", true, false), ("f", false, true)]
        );

        assert_eq!(drawn(r"\mathbf{x_i}"), "x\u{1d62}");
        assert_eq!(drawn(r"\mathrm{H_2O}"), "H\u{2082}O");
        assert_eq!(drawn(r"\operatorname{arg\,min}"), "arg min");
        assert_eq!(
            drawn(r"\operatorname*{arg\,min}_x f(x)"),
            "arg min\u{2093} f(x)"
        );
        assert_eq!(drawn(r"\operatorname{sgn} x"), "sgn x");
        assert_eq!(drawn(r"\text{falls $x > 0$}"), "falls x > 0");
        assert_eq!(drawn(r"\text{costs \$5}"), "costs $5");

        let struck = render(r"\cancel{x}", Rows::Broken).unwrap();
        assert_eq!(struck[0].text, "x");
        assert!(struck[0].emphasis.struck);

        assert_eq!(drawn(r"\textcolor{red}{x}"), "x");
        assert_eq!(drawn(r"\boxed{x = 42}"), "x = 42");
        assert_eq!(drawn(r"x = y \tag*{1}"), "x = y");
        assert_eq!(drawn(r"a \hspace*{1em} b"), "ab");
    }

    #[test]
    fn unbraced_command_scripts_special_superscripts_and_parentheses_avoid_corruption() {
        assert_eq!(drawn(r"x_\mathrm{max}"), "x\u{2098}\u{2090}\u{2093}");
        assert_eq!(drawn(r"x_\text{in}"), "x\u{1d62}\u{2099}");
        assert_eq!(drawn(r"x^\hat{a}"), "x^a\u{302}");
        assert_eq!(drawn(r"e^\frac{1}{2}"), "e^(1/2)");
        assert_eq!(drawn(r"90^\circ"), "90\u{b0}");
        assert_eq!(drawn(r"f^\prime"), "f\u{2032}");
        assert_eq!(drawn(r"f^{\prime\prime}"), "f\u{2032}\u{2032}");
        assert_eq!(drawn(r"A^T"), "A\u{1d40}");
        assert_eq!(drawn(r"M^H"), "M\u{1d34}");
        assert_eq!(drawn(r"\sqrt[N]{x}"), "\u{1d3a}\u{221a}x");
        assert_eq!(drawn(r"\frac{(a+b)}{(c+d)}"), "(a+b)/(c+d)");
        assert_eq!(drawn(r"\frac{(a+b)+(c+d)}{2}"), "((a+b)+(c+d))/2");
        assert_eq!(drawn(r"\sqrt{(x+1)}"), "\u{221a}(x+1)");
        assert_eq!(drawn(r"e^{(i\pi)}"), "e^(i\u{3c0})");
    }

    #[test]
    fn structural_commands_negations_and_extended_symbols_render_cleanly() {
        assert_eq!(drawn(r"\binom{12}{3}"), "binom(12, 3)");
        assert_eq!(drawn(r"\underbrace{a+b}_{n}"), "(a + b)\u{2099}");
        assert_eq!(drawn(r"\overbrace{x+y}^{k}"), "(x + y)\u{1d4f}");
        assert_eq!(drawn(r"a \overset{!}{=} b"), "a =^! b");
        assert_eq!(
            drawn(r"a \stackrel{\text{def}}{=} b"),
            "a =\u{1d48}\u{1d49}\u{1da0} b"
        );
        assert_eq!(drawn(r"a \stackrel{\text{eq}}{=} b"), "a =^(eq) b");
        assert_eq!(
            drawn(r"\underset{x \to 0}{\lim} f(x)"),
            "lim_(x\u{2192}0) f(x)"
        );
        assert_eq!(drawn(r"A \xrightarrow{f} B"), "A \u{2192}\u{1da0} B");
        assert_eq!(
            drawn(r"x_n \xrightarrow[n \to \infty]{} x"),
            "x\u{2099} \u{2192}_(n\u{2192}\u{221e}) x"
        );
        assert_eq!(drawn(r"x \not\in A"), "x \u{2209} A");
        assert_eq!(drawn(r"a \not= b"), "a \u{2260} b");
        assert_eq!(drawn(r"A \not\subset B"), "A \u{2284} B");
        assert_eq!(drawn(r"a \equiv b \pmod{n}"), "a \u{2261} b (mod n)");
        assert_eq!(drawn(r"a \equiv b \pod{n}"), "a \u{2261} b (n)");
        assert_eq!(drawn(r"f(x) := x^2"), "f(x) := x\u{b2}");
        assert_eq!(drawn(r"f(x) \coloneqq x^2"), "f(x) \u{2254} x\u{b2}");
        assert_eq!(drawn(r"\phi \neq \varphi"), "\u{3d5} \u{2260} \u{3c6}");
        assert_eq!(
            drawn(r"x \leqslant y \geqslant z"),
            "x \u{2a7d} y \u{2a7e} z"
        );
        assert_eq!(
            drawn(r"\mathbb{EFK1}"),
            "\u{1d53c}\u{1d53d}\u{1d542}\u{1d7d9}"
        );
    }

    #[test]
    fn fences_inline_matrices_array_options_and_nested_accents_render_cleanly() {
        assert_eq!(drawn(r"\{-1, 0, 1\}"), "{-1, 0, 1}");
        assert_eq!(drawn(r"\{\neg a\}"), "{\u{ac}a}");
        assert_eq!(drawn(r"|-x|"), "|-x|");
        assert_eq!(drawn(r"\lvert -x \rvert"), "|-x|");
        assert_eq!(
            drawn(r"\left\{x \in \mathbb{R} \middle| x > 0\right\}"),
            "{x \u{2208} \u{211d} | x > 0}"
        );
        assert_eq!(
            joined(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}"),
            "(a  b; c  d)"
        );
        assert_eq!(
            drawn(r"\frac{\begin{pmatrix} a \\ b \end{pmatrix}}{2}"),
            "(a; b)/2"
        );
        assert_eq!(
            drawn(r"\begin{array}[t]{cc} a & b \\ c & d \end{array}"),
            "a  b\nc  d"
        );
        assert_eq!(
            drawn(r"\sum_{\substack{i=1 \\ j=2}}"),
            "\u{2211}_(i=1; j=2)"
        );
        assert_eq!(drawn(r"\bar{\hat{x}}"), "x\u{302}\u{304}");
        assert_eq!(drawn(r"\vec{v_1}"), "v\u{20d7}\u{2081}");
        assert_eq!(drawn(r"\hat{\imath}"), "\u{131}\u{302}");
    }

    #[test]
    fn bundled_fonts_draw_all_double_struck_superscript_and_extended_math_glyphs() {
        let font = crate::test_support::test_font();
        let samples = [
            drawn(r"\mathbb{ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789}"),
            drawn(r"x^{ABDEGHIJKLMNOPRTUVW}"),
            drawn(
                r"\leqslant \geqslant \coloneqq \eqqcolon \longrightarrow \Longrightarrow \Longleftrightarrow \hookrightarrow \longmapsto \iiint \bigvee \bigwedge \bigoplus \bigotimes \imath \jmath \llbracket \rrbracket \not\in \not\subset \not\approx",
            ),
        ];
        for sample in &samples {
            for character in sample
                .chars()
                .filter(|character| !character.is_whitespace())
            {
                assert_ne!(
                    font.glyph(character).1,
                    0,
                    "bundled faces must draw U+{:04X} ({character})",
                    character as u32
                );
            }
        }
    }
}
