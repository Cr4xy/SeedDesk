//! Read-only Markdown renderer (never modifies underlying text) for common README/note syntax;
//! parsed line-by-line, showing unsupported syntax as plain text.

use std::ops::Range;
use std::sync::Arc;

use crate::content_colours::{self, Inks};
use crate::font::{Face, Fonts};
use crate::highlight::{Carry, Syntax};
use crate::view;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_widgets::theme;
use seeddesk_ui::appearance::Ink;
use seeddesk_ui::text_layout::{fitting_prefix, is_grapheme_boundary, next_grapheme_boundary};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub link: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    /// Where the run leads when it is a link's text: the target written
    /// after its label, or an address written between angle brackets.
    pub destination: Option<Arc<str>>,
}

fn push_text(spans: &mut Vec<Span>, text: &str, style: Style, destination: Option<&Arc<str>>) {
    if text.is_empty() {
        return;
    }
    match spans.last_mut() {
        Some(last)
            if last.style == style
                && last.destination.as_deref() == destination.map(Arc::as_ref) =>
        {
            last.text.push_str(text);
        }
        _ => spans.push(Span {
            text: text.to_owned(),
            style,
            destination: destination.cloned(),
        }),
    }
}

/// Where a link written `[label](target)` leads: its target, without the
/// angle brackets it may be written in or the title that may follow it.
fn destination_of(target: &str) -> &str {
    let target = target.trim();
    if let Some(inside) = target.strip_prefix('<') {
        return inside.split_once('>').map_or(inside, |(inside, _)| inside);
    }
    target.split_whitespace().next().unwrap_or("")
}

pub fn inline(text: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut closes = DelimiterCursor::new(text, b'>');
    let mut spaces = DelimiterCursor::new(text, b' ');
    let ticks = Ticks::new(text);
    inline_into(text, &mut spans, &mut closes, &mut spaces, &ticks);
    spans
}

/// Where every run of backticks in one text starts, by how long it is: code ends at a run exactly
/// as long as the one it began with.
#[derive(Default)]
struct Ticks {
    starts: std::collections::HashMap<usize, Vec<usize>>,
}

impl Ticks {
    fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut ticks = Self::default();
        let mut at = 0;
        while at < bytes.len() {
            let run = bytes[at..].iter().take_while(|byte| **byte == b'`').count();
            if run > 0 {
                ticks.starts.entry(run).or_default().push(at);
            }
            at += run.max(1);
        }
        ticks
    }

    /// The first run of `length` backticks starting inside `range`.
    fn first_in(&self, range: Range<usize>, length: usize) -> Option<usize> {
        let starts = self.starts.get(&length)?;
        let first = starts.partition_point(|start| *start < range.start);
        starts
            .get(first)
            .copied()
            .filter(|start| start + length <= range.end)
    }
}

/// What a run of `*`, `_` or `~` can do where it stands, and what it turned out to do.
struct Run {
    mark: u8,
    /// How many of its marks are not spent on emphasis yet.
    left: usize,
    length: usize,
    opens: bool,
    closes: bool,
    /// The text it stands in: the paragraph, or one link's label. Emphasis never crosses from
    /// one to another.
    within: usize,
    ends: Change,
    begins: Change,
}

/// How many emphases of each kind a run begins or ends.
#[derive(Clone, Copy, Default)]
struct Change {
    bold: usize,
    italic: usize,
    strike: usize,
}

impl Change {
    fn note(&mut self, mark: u8, marks: usize) {
        match (mark, marks) {
            (b'~', _) => self.strike += 1,
            (_, 2) => self.bold += 1,
            _ => self.italic += 1,
        }
    }
}

/// One part of a paragraph, in the order it is read.
enum Part {
    Text(String, Style, Option<Arc<str>>),
    Run(Run, Style, Option<Arc<str>>),
}

/// Pair the runs of each text up as CommonMark does: a run that can close looks back for the
/// nearest one of its kind that can open, and what stood unpaired between the two stays plain. How
/// far back nothing was found is kept, so no run is looked at again and again.
fn pair_emphasis(parts: &mut [Part]) {
    let mut open: std::collections::HashMap<usize, Vec<usize>> = Default::default();
    let mut bottoms: std::collections::HashMap<(usize, u8, bool, usize), usize> =
        Default::default();
    for at in 0..parts.len() {
        let (before, rest) = parts.split_at_mut(at);
        let Part::Run(run, ..) = &mut rest[0] else {
            continue;
        };
        let stack = open.entry(run.within).or_default();
        while run.closes && run.left > 0 {
            let key = (run.within, run.mark, run.opens, run.length % 3);
            let bottom = bottoms.get(&key).copied().unwrap_or(0);
            let searched = stack.partition_point(|index| *index < bottom);
            let found = stack[searched..]
                .iter()
                .rposition(|index| pairs(&before[*index], run));
            let Some(place) = found.map(|place| searched + place) else {
                bottoms.insert(key, at);
                break;
            };
            stack.truncate(place + 1);
            let Part::Run(opener, ..) = &mut before[stack[place]] else {
                break;
            };
            let marks = if run.left >= 2 && opener.left >= 2 {
                2
            } else {
                1
            };
            opener.begins.note(run.mark, marks);
            run.ends.note(run.mark, marks);
            opener.left -= marks;
            run.left -= marks;
            if opener.left == 0 {
                stack.pop();
            }
        }
        if run.opens && run.left > 0 {
            stack.push(at);
        }
    }
}

#[cfg(test)]
thread_local! { static PAIRS_TRIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

/// Whether `closer` can close what `opener` began. Of two runs of which one can do both, the
/// lengths may not add up to a multiple of three unless each is one itself, so `*a**b*` is one
/// emphasis around `a**b`.
fn pairs(opener: &Part, closer: &Run) -> bool {
    #[cfg(test)]
    PAIRS_TRIED.with(|tried| tried.set(tried.get() + 1));
    let Part::Run(opener, ..) = opener else {
        return false;
    };
    opener.mark == closer.mark
        && (!(opener.closes || closer.opens)
            || (opener.length + closer.length) % 3 != 0
            || (opener.length % 3 == 0 && closer.length % 3 == 0))
}

/// Give every part its emphasis, and the marks that made none their place in the text.
fn spell_out(parts: Vec<Part>, spans: &mut Vec<Span>) {
    let mut now = Change::default();
    for part in parts {
        let styled = |now: &Change, style: Style| Style {
            bold: style.bold || now.bold > 0,
            italic: style.italic || now.italic > 0,
            strike: style.strike || now.strike > 0,
            ..style
        };
        match part {
            Part::Text(text, style, destination) => {
                push_text(spans, &text, styled(&now, style), destination.as_ref());
            }
            Part::Run(run, style, destination) => {
                now.bold -= run.ends.bold;
                now.italic -= run.ends.italic;
                now.strike -= run.ends.strike;
                let left = char::from(run.mark).to_string().repeat(run.left);
                push_text(spans, &left, styled(&now, style), destination.as_ref());
                now.bold += run.begins.bold;
                now.italic += run.begins.italic;
                now.strike += run.begins.strike;
            }
        }
    }
}

/// A delimiter's next position, retained across unsuccessful candidates.
/// Every source byte is inspected at most once by each cursor.
struct DelimiterCursor<'a> {
    source: &'a [u8],
    delimiter: u8,
    searched: usize,
    next: Option<usize>,
    #[cfg(test)]
    inspections: usize,
}

impl<'a> DelimiterCursor<'a> {
    fn new(source: &'a str, delimiter: u8) -> Self {
        Self {
            source: source.as_bytes(),
            delimiter,
            searched: 0,
            next: None,
            #[cfg(test)]
            inspections: 0,
        }
    }

    fn at_or_after(&mut self, at: usize) -> Option<usize> {
        if self.next.is_some_and(|next| next >= at) {
            return self.next;
        }
        self.next = None;
        self.searched = self.searched.max(at);
        while self.searched < self.source.len() {
            let position = self.searched;
            self.searched += 1;
            #[cfg(test)]
            {
                self.inspections += 1;
            }
            if self.source[position] == self.delimiter {
                self.next = Some(position);
                break;
            }
        }
        self.next
    }
}

fn inline_into(
    text: &str,
    spans: &mut Vec<Span>,
    closes: &mut DelimiterCursor<'_>,
    spaces: &mut DelimiterCursor<'_>,
    ticks: &Ticks,
) {
    // Match brackets and target endings once, so depth costs heap space
    // rather than the call stack or repeated scans of the same label.
    let mut brackets = Vec::new();
    let mut links = std::collections::HashMap::new();
    let mut next_end = vec![None; text.len() + 1];
    let mut end = None;
    for (at, byte) in text.bytes().enumerate().rev() {
        if byte == b')' {
            end = Some(at);
        }
        next_end[at] = end;
    }
    // Precompute closing ')' per index accounting for nested parens (e.g. Wikipedia URLs);
    // unbalanced targets still end at the first ')'.
    let mut closing = vec![None; text.len() + 1];
    let mut opened = Vec::new();
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'(' => opened.push(at),
            b')' => {
                if let Some(open) = opened.pop() {
                    closing[open] = Some(at);
                }
            }
            _ => {}
        }
    }
    for (at, byte) in text.bytes().enumerate() {
        if byte == b'[' {
            brackets.push(at);
        }
        if byte == b']' {
            if let Some(open) = brackets.pop() {
                if text.as_bytes().get(at + 1) == Some(&b'(') {
                    if let Some(end) = closing[at + 1].or_else(|| next_end[at + 2]) {
                        links.insert(open, (at, end + 1));
                    }
                }
            }
        }
    }
    let source = text;
    // Push continuations before labels so LIFO work visits source offsets monotonically for
    // DelimiterCursor.
    let mut work = vec![(text, Style::default(), 0, None, 0)];
    let mut parts: Vec<Part> = Vec::new();
    while let Some((text, style, offset, destination, within)) = work.pop() {
        let mut plain = String::new();
        let mut at = 0;
        let add = |parts: &mut Vec<Part>, text: String, style: Style| {
            if !text.is_empty() {
                parts.push(Part::Text(text, style, destination.clone()));
            }
        };
        let flush = |plain: &mut String, parts: &mut Vec<Part>| {
            add(parts, std::mem::take(plain), style);
        };
        while at < text.len() {
            let rest = &text[at..];
            let character = rest.chars().next().unwrap_or(' ');
            // What follows a link is read as a text of its own, right behind the link.
            let before = if at == 0 && offset != within {
                source[..offset].chars().next_back()
            } else {
                text[..at].chars().next_back()
            };
            match character {
                '\\' => {
                    let next = rest[1..].chars().next();
                    if let Some(next) = next.filter(char::is_ascii_punctuation) {
                        plain.push(next);
                        at += 1 + next.len_utf8();
                    } else {
                        plain.push('\\');
                        at += 1;
                    }
                }
                '`' => {
                    let run = rest.chars().take_while(|c| *c == '`').count();
                    let fence = &rest[..run];
                    if let Some(close) = ticks.first_in(offset + at + run..offset + text.len(), run)
                    {
                        flush(&mut plain, &mut parts);
                        let code = &source[offset + at + run..close];
                        let code =
                            if code.len() >= 2 && code.starts_with(' ') && code.ends_with(' ') {
                                &code[1..code.len() - 1]
                            } else {
                                code
                            };
                        add(
                            &mut parts,
                            code.to_owned(),
                            Style {
                                code: true,
                                ..style
                            },
                        );
                        at = close + run - offset;
                    } else {
                        plain.push_str(fence);
                        at += run;
                    }
                }
                '*' | '_' | '~' => {
                    let run = rest.chars().take_while(|c| *c == character).count();
                    let after = rest[run..].chars().next();
                    let blank = |c: Option<char>| c.is_none_or(char::is_whitespace);
                    let inside_word = character == '_'
                        && before.is_some_and(char::is_alphanumeric)
                        && after.is_some_and(char::is_alphanumeric);
                    let (opens, closes) = (!blank(after), !blank(before));
                    // Only two tildes strike words out.
                    if inside_word || !(opens || closes) || (character == '~' && run != 2) {
                        plain.push_str(&rest[..run]);
                    } else {
                        flush(&mut plain, &mut parts);
                        parts.push(Part::Run(
                            Run {
                                mark: character as u8,
                                left: run,
                                length: run,
                                opens,
                                closes,
                                within,
                                ends: Change::default(),
                                begins: Change::default(),
                            },
                            style,
                            destination.clone(),
                        ));
                    }
                    at += run;
                }
                '!' | '[' => {
                    let image = character == '!';
                    let opening = if image { "![" } else { "[" };
                    let bracket = offset + at + opening.len() - 1;
                    if let Some((close, end)) = rest
                        .starts_with(opening)
                        .then(|| links.get(&bracket))
                        .flatten()
                        .copied()
                        .filter(|(_, end)| *end <= offset + text.len())
                    {
                        let label = &source[bracket + 1..close];
                        let consumed = end - offset - at;
                        flush(&mut plain, &mut parts);
                        if image {
                            let alt = if label.trim().is_empty() {
                                "image"
                            } else {
                                label
                            };
                            add(
                                &mut parts,
                                format!("[{alt}]"),
                                Style {
                                    italic: true,
                                    ..style
                                },
                            );
                        } else {
                            work.push((
                                &text[at + consumed..],
                                style,
                                end,
                                destination.clone(),
                                within,
                            ));
                            // A link inside another's label leads where it
                            // says, as the innermost of nested links does.
                            work.push((
                                label,
                                Style {
                                    link: true,
                                    ..style
                                },
                                bracket + 1,
                                Some(Arc::from(destination_of(&source[close + 2..end - 1]))),
                                bracket + 1,
                            ));
                            break;
                        }
                        at += consumed;
                    } else {
                        plain.push(character);
                        at += 1;
                    }
                }
                '<' => {
                    let target = &rest[1..];
                    if target.starts_with("http://")
                        || target.starts_with("https://")
                        || target.starts_with("mailto:")
                    {
                        let start = offset + at + 1;
                        if let Some(close) = closes
                            .at_or_after(start)
                            .filter(|close| *close < offset + text.len())
                            .filter(|close| {
                                spaces.at_or_after(start).is_none_or(|space| space > *close)
                            })
                        {
                            flush(&mut plain, &mut parts);
                            parts.push(Part::Text(
                                source[start..close].to_owned(),
                                Style {
                                    link: true,
                                    ..style
                                },
                                Some(Arc::from(&source[start..close])),
                            ));
                            at = close + 1 - offset;
                            continue;
                        }
                    }
                    plain.push('<');
                    at += 1;
                }
                _ => {
                    plain.push(character);
                    at += character.len_utf8();
                }
            }
        }
        flush(&mut plain, &mut parts);
    }
    pair_emphasis(&mut parts);
    spell_out(parts, spans);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Marker {
    Bullet,
    Number(String),
    Task {
        checked: bool,
        /// Where the `[` of its box stands in the source.
        at: usize,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Centre,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading(u8, Vec<Span>),
    Paragraph(Vec<Span>),
    Item {
        depth: usize,
        marker: Marker,
        spans: Vec<Span>,
    },
    Quote {
        depth: usize,
        spans: Vec<Span>,
    },
    Code {
        language: String,
        lines: Vec<String>,
    },
    Rule,
    Table {
        header: Vec<Vec<Span>>,
        align: Vec<Align>,
        rows: Vec<Vec<Vec<Span>>>,
    },
}

fn leading_columns(line: &str) -> usize {
    let mut column = 0;
    for character in line.chars() {
        match character {
            ' ' => column += 1,
            '\t' => column += 4 - column % 4,
            _ => break,
        }
    }
    column
}

fn fence_of(trimmed: &str) -> Option<&str> {
    let character = trimmed.chars().next()?;
    if character != '`' && character != '~' {
        return None;
    }
    let run = trimmed.chars().take_while(|c| *c == character).count();
    (run >= 3).then(|| &trimmed[..run])
}

fn heading_of(trimmed: &str) -> Option<(u8, &str)> {
    let level = trimmed.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &trimmed[level..];
    if !(rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')) {
        return None;
    }
    let text = rest.trim();
    // Marks closing the heading stand apart from its words: the `#` of `C#` is one of them.
    let open = text.trim_end_matches('#');
    let text = if open.is_empty() || open.ends_with([' ', '\t']) {
        open.trim_end()
    } else {
        text
    };
    Some((u8::try_from(level).unwrap_or(1), text))
}

fn is_rule(trimmed: &str) -> bool {
    let marks: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    marks.len() >= 3 && matches!(marks[0], '-' | '*' | '_') && marks.iter().all(|c| *c == marks[0])
}

/// What a line starting a list's item is marked with, and its words. `at` is where the line's
/// first character that is not blank stands in the source.
fn item_of(trimmed: &str, at: usize) -> Option<(Marker, &str)> {
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(bullet) {
            for (task, checked) in [("[ ] ", false), ("[x] ", true), ("[X] ", true)] {
                if let Some(rest) = rest.strip_prefix(task) {
                    let at = at + bullet.len();
                    return Some((Marker::Task { checked, at }, rest));
                }
            }
            return Some((Marker::Bullet, rest));
        }
    }
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if (1..=9).contains(&digits) {
        let rest = &trimmed[digits..];
        for separator in [". ", ") "] {
            if let Some(text) = rest.strip_prefix(separator) {
                return Some((Marker::Number(trimmed[..=digits].to_owned()), text));
            }
        }
    }
    None
}

/// The cells of one row of a table. A `|` behind a backslash or inside code is part of its cell,
/// where it reads without the backslash.
fn table_cells(line: &str) -> Vec<String> {
    let row = line.trim();
    let bytes = row.as_bytes();
    let ticks = Ticks::new(row);
    let mut cells = vec![String::new()];
    let mut at = 0;
    let mut from = 0;
    // The end of the code being read, whose backslashes escape a `|` and nothing else.
    let mut code = 0;
    let mut closed = false;
    while at < bytes.len() {
        let next = bytes.get(at + 1).copied();
        closed = false;
        match bytes[at] {
            b'\\' if next == Some(b'|') => {
                if let Some(cell) = cells.last_mut() {
                    cell.push_str(&row[from..at]);
                }
                from = at + 1;
                at += 2;
            }
            b'\\' if at >= code && next.is_some_and(|byte| byte.is_ascii_punctuation()) => at += 2,
            b'`' if at >= code => {
                let run = bytes[at..].iter().take_while(|byte| **byte == b'`').count();
                at += run;
                if let Some(close) = ticks.first_in(at..bytes.len(), run) {
                    code = close + run;
                }
            }
            b'`' => at += 1,
            b'|' if at >= code => {
                if let Some(cell) = cells.last_mut() {
                    cell.push_str(&row[from..at]);
                }
                at += 1;
                from = at;
                closed = true;
                cells.push(String::new());
            }
            _ => at += 1,
        }
    }
    if let Some(cell) = cells.last_mut() {
        cell.push_str(&row[from..]);
    }
    if row.starts_with('|') {
        cells.remove(0);
    }
    if closed && cells.len() > 1 {
        cells.pop();
    }
    cells
        .into_iter()
        .map(|cell| cell.trim().to_owned())
        .collect()
}

fn delimiter_row(line: &str) -> Option<Vec<Align>> {
    if !line.contains('-') {
        return None;
    }
    table_cells(line)
        .into_iter()
        .map(|cell| {
            let dashes = cell.trim_matches(':');
            if dashes.is_empty() || !dashes.chars().all(|c| c == '-') {
                return None;
            }
            Some(match (cell.starts_with(':'), cell.ends_with(':')) {
                (true, true) => Align::Centre,
                (false, true) => Align::Right,
                _ => Align::Left,
            })
        })
        .collect()
}

fn starts_block(trimmed: &str) -> bool {
    trimmed.is_empty()
        || fence_of(trimmed).is_some()
        || heading_of(trimmed).is_some()
        || is_rule(trimmed)
        || trimmed.starts_with('>')
        || item_of(trimmed, 0).is_some()
}

#[cfg(test)]
pub fn parse(text: &str) -> Vec<Block> {
    parse_sourced(text)
        .into_iter()
        .map(|(_, block)| block)
        .collect()
}

/// Parse Markdown into blocks paired with their half-open source line ranges.
pub fn parse_sourced(text: &str) -> Vec<(Range<usize>, Block)> {
    let lines: Vec<&str> = text.lines().collect();
    // Every line is a piece of `text`, so where it starts is how far apart the two stand.
    let starts = |line: &str| line.as_ptr() as usize - text.as_ptr() as usize;
    let mut blocks: Vec<(Range<usize>, Block)> = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut opened = 0;
    let flush = |paragraph: &mut Vec<&str>,
                 blocks: &mut Vec<(Range<usize>, Block)>,
                 opened: usize,
                 index: usize| {
        if !paragraph.is_empty() {
            blocks.push((
                opened..index,
                Block::Paragraph(inline(&paragraph.join(" "))),
            ));
            paragraph.clear();
        }
    };
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let indent = leading_columns(line);
        let trimmed = line.trim();

        let first = index;
        if let Some(fence) = fence_of(trimmed).filter(|_| indent < 4) {
            flush(&mut paragraph, &mut blocks, opened, index);
            let language = trimmed[fence.len()..].trim().to_owned();
            let mut code = Vec::new();
            index += 1;
            while index < lines.len() {
                let candidate = lines[index].trim();
                if candidate.starts_with(fence)
                    && candidate
                        .chars()
                        .all(|c| c == fence.chars().next().unwrap_or('`'))
                {
                    index += 1;
                    break;
                }
                code.push(lines[index].to_owned());
                index += 1;
            }
            blocks.push((
                first..index,
                Block::Code {
                    language,
                    lines: code,
                },
            ));
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut paragraph, &mut blocks, opened, index);
            index += 1;
            continue;
        }
        if indent >= 4 && paragraph.is_empty() {
            let mut code = Vec::new();
            while index < lines.len()
                && (leading_columns(lines[index]) >= 4 || lines[index].trim().is_empty())
            {
                code.push(strip_columns(lines[index], 4).to_owned());
                index += 1;
            }
            while code.last().is_some_and(|line| line.trim().is_empty()) {
                code.pop();
            }
            blocks.push((
                first..first + code.len(),
                Block::Code {
                    language: String::new(),
                    lines: code,
                },
            ));
            continue;
        }
        if let Some((level, text)) = heading_of(trimmed) {
            flush(&mut paragraph, &mut blocks, opened, index);
            blocks.push((index..index + 1, Block::Heading(level, inline(text))));
            index += 1;
            continue;
        }
        if !paragraph.is_empty() && !trimmed.is_empty() {
            let level = if trimmed.chars().all(|c| c == '=') {
                Some(1)
            } else if trimmed.chars().all(|c| c == '-') {
                Some(2)
            } else {
                None
            };
            if let Some(level) = level {
                blocks.push((
                    opened..index + 1,
                    Block::Heading(level, inline(&paragraph.join(" "))),
                ));
                paragraph.clear();
                index += 1;
                continue;
            }
        }
        if is_rule(trimmed) {
            flush(&mut paragraph, &mut blocks, opened, index);
            blocks.push((index..index + 1, Block::Rule));
            index += 1;
            continue;
        }
        if trimmed.starts_with('>') {
            flush(&mut paragraph, &mut blocks, opened, index);
            let mut quoted: Vec<String> = Vec::new();
            let mut depth = 0;
            let mut began = index;
            let emit = |quoted: &mut Vec<String>,
                        depth: usize,
                        blocks: &mut Vec<(Range<usize>, Block)>,
                        lines: Range<usize>| {
                if !quoted.is_empty() {
                    blocks.push((
                        lines,
                        Block::Quote {
                            depth,
                            spans: inline(&quoted.join(" ")),
                        },
                    ));
                    quoted.clear();
                }
            };
            while index < lines.len() && lines[index].trim().starts_with('>') {
                let mut rest = lines[index].trim();
                let mut level = 0;
                while let Some(inner) = rest.strip_prefix('>') {
                    level += 1;
                    rest = inner.trim_start();
                }
                if rest.is_empty() || level != depth {
                    emit(&mut quoted, depth, &mut blocks, began..index);
                }
                depth = level;
                if !rest.is_empty() {
                    if quoted.is_empty() {
                        began = index;
                    }
                    quoted.push(rest.to_owned());
                }
                index += 1;
            }
            emit(&mut quoted, depth, &mut blocks, began..index);
            continue;
        }
        if let Some((marker, text)) =
            item_of(trimmed, starts(line) + line.len() - line.trim_start().len())
        {
            flush(&mut paragraph, &mut blocks, opened, index);
            let mut words = vec![text.to_owned()];
            index += 1;
            while index < lines.len() {
                let next = lines[index].trim();
                if starts_block(next) || lines[index].contains('|') && next.starts_with('|') {
                    break;
                }
                words.push(next.to_owned());
                index += 1;
            }
            blocks.push((
                first..index,
                Block::Item {
                    depth: (indent / 2).min(8),
                    marker,
                    spans: inline(&words.join(" ")),
                },
            ));
            continue;
        }
        if trimmed.contains('|') && paragraph.is_empty() {
            if let Some(align) = lines.get(index + 1).and_then(|next| delimiter_row(next)) {
                let read = |line: &str| -> Vec<Vec<Span>> {
                    table_cells(line).iter().map(|cell| inline(cell)).collect()
                };
                let header = read(trimmed);
                let mut rows = Vec::new();
                index += 2;
                while index < lines.len()
                    && lines[index].contains('|')
                    && !lines[index].trim().is_empty()
                {
                    rows.push(read(lines[index]));
                    index += 1;
                }
                blocks.push((
                    first..index,
                    Block::Table {
                        header,
                        align,
                        rows,
                    },
                ));
                continue;
            }
        }
        if paragraph.is_empty() {
            opened = index;
        }
        paragraph.push(trimmed);
        index += 1;
    }
    flush(&mut paragraph, &mut blocks, opened, index);
    blocks
}

fn strip_columns(line: &str, columns: usize) -> &str {
    let mut column = 0;
    for (offset, character) in line.char_indices() {
        if column >= columns {
            return &line[offset..];
        }
        match character {
            ' ' => column += 1,
            '\t' => column += 4 - column % 4,
            _ => return &line[offset..],
        }
    }
    ""
}

#[derive(Clone, Debug)]
pub struct Piece {
    pub x: i32,
    pub baseline: i32,
    pub width: i32,
    pub text: String,
    pub face: Face,
    pub size: i32,
    pub colour: u32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Which of the page's [`Page::links`] the piece is the text of, when
    /// it is a link's.
    pub link: Option<usize>,
    /// Where this piece's text stands in the page's own text, for every
    /// piece a search can find: everything but a list's bullets and numbers.
    pub at: Option<usize>,
    /// Retained immutable source-byte geometry for hit testing and marks.
    pub layout: Option<std::sync::Arc<seeddesk_ui::text_layout::LineLayout>>,
    /// Original paragraph byte at which this styled segment begins.
    pub layout_origin: usize,
}

impl Piece {
    fn plain(
        x: i32,
        baseline: i32,
        width: i32,
        text: String,
        face: Face,
        size: i32,
        colour: u32,
    ) -> Self {
        Self {
            x,
            baseline,
            width,
            text,
            face,
            size,
            colour,
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            link: None,
            at: None,
            layout: None,
            layout_origin: 0,
        }
    }

    /// The byte offset nearest `x` pixels into the piece, which falls on
    /// whichever side of a character the point is closer to.
    fn byte_at(&self, x: i32) -> usize {
        self.layout.as_ref().map_or(0, |line| {
            line.hit_test(x as f32)
                .byte
                .saturating_sub(self.layout_origin)
        })
    }

    fn holds(&self, x: i32, y: i32) -> bool {
        (self.x..self.x + self.width).contains(&x)
            && (self.baseline - self.size..self.baseline + self.size / 3).contains(&y)
    }
}

/// Something drawn under the text: a code box, a quote's bar, a rule.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub rect: Rect,
    pub colour: u32,
    pub kind: ShapeKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeKind {
    /// Something text stands on.
    Area,
    RoundedArea,
    /// A bar or a rule, which high contrast draws clear of the page however
    /// thick it is.
    Line,
}

/// The box of one item of a task list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Task {
    /// Where it is pressed.
    pub rect: Rect,
    /// Where its `[ ]` or `[x]` starts in the source.
    pub at: usize,
}

/// A whole document laid out at one width, top to bottom, in pixels from the
/// top of the page.
#[derive(Clone, Debug, Default)]
pub struct Page {
    pub shapes: Vec<Shape>,
    pub pieces: Vec<Piece>,
    pub height: i32,
    /// Plain rendered text (Markdown marks stripped), one block, table cell, or code line per line;
    /// searched by find-in-page.
    pub text: String,
    pub links: Vec<Arc<str>>,
    pub tasks: Vec<Task>,
    /// Monotonically non-decreasing (source_line, y_px) anchors mapping source positions to page
    /// coordinates and back.
    anchors: Vec<(usize, i32)>,
}

impl Page {
    /// How far down the page a place in the source is drawn. `line` counts
    /// lines of the source and may fall between two of them.
    pub fn y_of_line(&self, line: f64) -> i32 {
        let after = self
            .anchors
            .partition_point(|&(anchor, _)| (anchor as f64) <= line);
        let Some(&(below, top)) = after.checked_sub(1).and_then(|at| self.anchors.get(at)) else {
            return 0;
        };
        let Some(&(above, bottom)) = self.anchors.get(after) else {
            return top;
        };
        let fraction = (line - below as f64) / (above - below).max(1) as f64;
        top + (f64::from(bottom - top) * fraction).round() as i32
    }

    /// Which line of the source is drawn `y` pixels down the page, as a
    /// fraction where `y` falls inside a block made of several.
    pub fn line_at_y(&self, y: i32) -> f64 {
        let after = self.anchors.partition_point(|&(_, top)| top <= y);
        let Some(&(below, top)) = after.checked_sub(1).and_then(|at| self.anchors.get(at)) else {
            return 0.0;
        };
        let Some(&(above, bottom)) = self.anchors.get(after) else {
            return below as f64;
        };
        let fraction = f64::from(y - top) / f64::from((bottom - top).max(1));
        below as f64 + (above - below) as f64 * fraction
    }

    /// Where in the page's text the first piece at or below `y` stands,
    /// which is where a search starts from when nothing has been found yet.
    pub fn text_at_y(&self, y: i32) -> usize {
        self.pieces
            .iter()
            .filter(|piece| piece.baseline >= y)
            .find_map(|piece| piece.at)
            .unwrap_or(self.text.len())
    }

    /// Text offset nearest (x, y) on the nearest line of words, used to place selection endpoints
    /// on click.
    pub fn offset_at(&self, x: i32, y: i32) -> Option<usize> {
        let findable = || self.pieces.iter().filter(|piece| piece.at.is_some());
        let line = findable()
            .min_by_key(|piece| {
                let top = piece.baseline - piece.size;
                let bottom = piece.baseline + piece.size / 3;
                (top - y).max(y - bottom).max(0)
            })?
            .baseline;
        let mut row: Vec<&Piece> = findable().filter(|piece| piece.baseline == line).collect();
        row.sort_by_key(|piece| piece.x);
        let first = row.first()?;
        let piece = row.iter().rev().find(|piece| x >= piece.x).unwrap_or(first);
        let at = piece.at?;
        Some(at + piece.byte_at(x - piece.x))
    }

    pub fn link_at(&self, x: i32, y: i32) -> Option<&str> {
        let piece = self
            .pieces
            .iter()
            .find(|piece| piece.link.is_some() && piece.holds(x, y))?;
        self.links.get(piece.link?).map(Arc::as_ref)
    }

    /// Where the box of a task under a point is written in the source.
    pub fn task_at(&self, x: i32, y: i32) -> Option<usize> {
        self.tasks
            .iter()
            .find(|task| task.rect.holds(f64::from(x), f64::from(y)))
            .map(|task| task.at)
    }

    /// The full displayed label of the source link under a point, including
    /// styled pieces and blanks. Distinct source links keep distinct indices
    /// even when they lead to the same URL.
    pub fn link_label_at(&self, x: i32, y: i32) -> Option<&str> {
        let index = self
            .pieces
            .iter()
            .find(|piece| piece.link.is_some() && piece.holds(x, y))?
            .link?;
        let mut linked = self.pieces.iter().filter(|piece| piece.link == Some(index));
        let first = linked.next()?;
        let mut range = first.at?..first.at? + first.text.len();
        for piece in linked {
            let at = piece.at?;
            range.start = range.start.min(at);
            range.end = range.end.max(at + piece.text.len());
        }
        self.text.get(range)
    }

    /// The place in the page's text of the character drawn under a point on
    /// the page. Unlike [`Page::offset_at`], which puts a click beside the
    /// nearest word, a point that is on no character stands on none.
    pub fn character_at(&self, x: i32, y: i32) -> Option<usize> {
        let piece = self
            .pieces
            .iter()
            .filter(|piece| piece.at.is_some() && piece.holds(x, y))
            .max_by_key(|piece| piece.x)?;
        let relative = (x - piece.x) as f32;
        let byte = piece
            .layout
            .as_ref()?
            .clusters
            .iter()
            .find(|c| relative >= c.x && relative < c.x + c.width)?
            .source
            .start;
        Some(piece.at? + byte.saturating_sub(piece.layout_origin))
    }

    /// The word around one place in the page's text, or the one character
    /// there when it is not part of a word.
    pub fn word_at(&self, offset: usize) -> Range<usize> {
        let offset = offset.min(self.text.len());
        let wordy = |character: char| character.is_alphanumeric() || character == '_';
        let start = self.text[..offset]
            .char_indices()
            .rev()
            .take_while(|(_, character)| wordy(*character))
            .last()
            .map_or(offset, |(at, _)| at);
        let end = self.text[offset..]
            .char_indices()
            .find(|(_, character)| !wordy(*character))
            .map_or(self.text.len(), |(at, _)| offset + at);
        if start == end {
            let next = self.text[offset..]
                .chars()
                .next()
                .map_or(offset, |character| offset + character.len_utf8());
            return offset..next;
        }
        start..end
    }

    /// The block, table cell or line of code around one place in the page's
    /// text, which is what a third click selects.
    pub fn block_at(&self, offset: usize) -> Range<usize> {
        let offset = offset.min(self.text.len());
        let start = self.text[..offset].rfind('\n').map_or(0, |at| at + 1);
        let end = self.text[offset..]
            .find('\n')
            .map_or(self.text.len(), |at| offset + at);
        start..end
    }

    /// The top and the bottom of where a range of the page's text is drawn,
    /// when any of it is.
    pub fn span_of(&self, range: &Range<usize>) -> Option<(i32, i32)> {
        self.pieces
            .iter()
            .filter(|piece| {
                piece
                    .at
                    .is_some_and(|at| at < range.end && range.start < at + piece.text.len())
            })
            .map(|piece| (piece.baseline - piece.size, piece.baseline + piece.size / 3))
            .reduce(|(top, bottom), (piece_top, piece_bottom)| {
                (top.min(piece_top), bottom.max(piece_bottom))
            })
    }
}

struct Setter<'a> {
    fonts: &'a mut Fonts,
    width: i32,
    body: i32,
    unit: i32,
    page: Page,
    y: i32,
    #[cfg(test)]
    flows: usize,
}

/// Remove only complete space graphemes: a space followed by a combining
/// character belongs to that character's cluster and must remain intact.
fn trim_row_spaces(text: &str, boundaries: &[usize], row: Range<usize>) -> Range<usize> {
    let mut first = boundaries.partition_point(|&at| at < row.start);
    let mut last = boundaries.partition_point(|&at| at < row.end);
    while first < last && &text[boundaries[first]..boundaries[first + 1]] == " " {
        first += 1;
    }
    while first < last && &text[boundaries[last - 1]..boundaries[last]] == " " {
        last -= 1;
    }
    boundaries[first]..boundaries[last]
}

/// The rows one line of code is drawn on in `room`, and how far in every row after the first
/// starts, which is under the line's own first word. A row ends after a blank where it can, and
/// never inside the line's indentation.
fn code_rows(
    text: &str,
    room: f32,
    mut measure: impl FnMut(Range<usize>) -> f32,
) -> (Vec<Range<usize>>, f32) {
    let indent = text.len() - text.trim_start_matches(' ').len();
    let mut hang = None;
    let mut rows = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let hung = if start == 0 {
            0.0
        } else {
            *hang.get_or_insert_with(|| {
                let width = measure(0..indent);
                if width <= room / 2.0 {
                    width
                } else {
                    0.0
                }
            })
        };
        let rest = &text[start..];
        let fit = fitting_prefix(rest, (room - hung).max(1.0), |part| {
            measure(start..start + part.len())
        });
        let fit = if fit == 0 {
            next_grapheme_boundary(rest, 0)
        } else if fit < rest.len() {
            rest[..fit]
                .rfind(' ')
                .map(|blank| blank + 1)
                .filter(|end| start + end > indent && is_grapheme_boundary(rest, *end))
                .unwrap_or(fit)
        } else {
            fit
        };
        rows.push(start..start + fit);
        start += fit;
    }
    if rows.is_empty() {
        rows.push(0..0);
    }
    (rows, hang.unwrap_or(0.0))
}

struct Word {
    text: String,
    style: Style,
    space: bool,
    at: usize,
    link: Option<usize>,
}

struct ShapedWord {
    word: usize,
    range: Range<usize>,
    line: std::sync::Arc<seeddesk_ui::text_layout::LineLayout>,
}
fn shape_words(
    fonts: &Fonts,
    paragraph: &seeddesk_ui::text_layout::Paragraph,
    range: Range<usize>,
    words: &[Word],
    base: usize,
    size: i32,
    code: bool,
) -> Vec<ShapedWord> {
    let geometry = fonts.paragraph_line(
        if code { Face::Mono } else { Face::Sans },
        size,
        paragraph,
        range,
    );
    let mut segments: Vec<(usize, u8, Range<usize>)> = Vec::new();
    for cluster in &geometry.clusters {
        let at = base + cluster.source.start;
        let index = words
            .partition_point(|word| word.at + word.text.len() <= at)
            .min(words.len().saturating_sub(1));
        if let Some((previous, level, range)) = segments.last_mut() {
            if *previous == index
                && *level == cluster.level
                && (range.end == cluster.source.start || range.start == cluster.source.end)
            {
                range.start = range.start.min(cluster.source.start);
                range.end = range.end.max(cluster.source.end);
                continue;
            }
        }
        segments.push((index, cluster.level, cluster.source.clone()));
    }
    segments
        .into_iter()
        .map(|(word, _, range)| {
            let (face, pixels) = if code {
                (Face::Mono, size)
            } else {
                face_of(words[word].style, size)
            };
            let line = fonts.paragraph_line(face, pixels, paragraph, range.clone());
            ShapedWord { word, range, line }
        })
        .collect()
}

/// Split spans into alternating words and plain-space runs with resolved styles and link
/// destinations.
fn words_of(spans: &[Span], base: Style) -> Vec<(String, Style, bool, Option<&Arc<str>>)> {
    let mut words = Vec::new();
    for span in spans {
        let style = Style {
            bold: span.style.bold || base.bold,
            italic: span.style.italic || base.italic,
            ..span.style
        };
        let destination = span.destination.as_ref();
        let mut current = String::new();
        let mut space = false;
        for character in span.text.chars() {
            let blank = character.is_whitespace();
            if !current.is_empty() && blank != space {
                words.push((std::mem::take(&mut current), style, space, destination));
            }
            space = blank;
            current.push(if blank { ' ' } else { character });
        }
        if !current.is_empty() {
            words.push((current, style, space, destination));
        }
    }
    words
}

fn face_of(style: Style, size: i32) -> (Face, i32) {
    if style.code {
        (Face::Mono, (size * 9 / 10).max(1))
    } else {
        (Face::Sans, size)
    }
}

/// Share `room` pixels out between a table's columns: each first gets its
/// floor, and what is left goes to each by how much more than that it wants.
fn share(room: i32, floors: &[i32], wants: &[i32]) -> Vec<i32> {
    let left = i64::from(room) - floors.iter().copied().map(i64::from).sum::<i64>();
    let wanted: i64 = floors
        .iter()
        .zip(wants)
        .map(|(floor, want)| i64::from(*want) - i64::from(*floor))
        .sum();
    floors
        .iter()
        .zip(wants)
        .map(|(floor, want)| {
            let more = (i64::from(*want) - i64::from(*floor)) * left.max(0) / wanted.max(1);
            floor.saturating_add(i32::try_from(more).unwrap_or(i32::MAX))
        })
        .collect()
}

impl Setter<'_> {
    fn push_shape(&mut self, rect: Rect, colour: u32, kind: ShapeKind) {
        self.page.shapes.push(Shape { rect, colour, kind });
    }

    /// Say that `line` of the source is drawn from here down.
    fn mark(&mut self, line: usize) {
        let y = self.y;
        match self.page.anchors.last_mut() {
            // A block that drew nothing takes the place of the one before it.
            Some(last) if last.0 == line && last.1 <= y => last.1 = y,
            Some(last) if last.0 > line || last.1 > y => {}
            _ => self.page.anchors.push((line, y)),
        }
    }

    /// Return the last link index if it matches destination (words of one link arrive
    /// consecutively), else push a new entry in O(1).
    fn link(&mut self, destination: &Arc<str>) -> usize {
        let links = &mut self.page.links;
        if links
            .last()
            .is_none_or(|last| !Arc::ptr_eq(last, destination))
        {
            links.push(destination.clone());
        }
        links.len() - 1
    }

    fn break_text(&mut self) {
        if !self.page.text.is_empty() && !self.page.text.ends_with('\n') {
            self.page.text.push('\n');
        }
    }

    fn measure(&mut self, face: Face, size: i32, text: &str) -> i32 {
        self.fonts.choose(Some(face));
        let width = self.fonts.text_width(size, text);
        self.fonts.choose(None);
        width
    }

    fn line_metrics(&mut self, face: Face, size: i32) -> (i32, i32) {
        self.fonts.choose(Some(face));
        let metrics = self.fonts.metrics(size);
        self.fonts.choose(None);
        (metrics.ascent, metrics.height)
    }

    fn word_width(&mut self, text: &str, style: Style, size: i32) -> i32 {
        let (face, word_size) = face_of(style, size);
        let width = self.measure(face, word_size, text);
        if style.bold && !style.code {
            width.saturating_add(1)
        } else {
            width
        }
    }

    /// Flow runs of text into lines between `left` and `right`, each line
    /// leaning to `align`, starting at the current height, and move the
    /// height past them.
    #[allow(clippy::too_many_arguments)]
    fn flow(
        &mut self,
        spans: &[Span],
        left: i32,
        right: i32,
        align: Align,
        size: i32,
        colour: u32,
        base: Style,
        hang: i32,
    ) {
        #[cfg(test)]
        {
            self.flows += 1;
        }
        self.break_text();
        let words: Vec<Word> = words_of(spans, base)
            .into_iter()
            .map(|(text, style, space, destination)| {
                let at = self.page.text.len();
                self.page.text.push_str(&text);
                let link = destination.map(|destination| self.link(destination));
                Word {
                    text,
                    style,
                    space,
                    at,
                    link,
                }
            })
            .collect();
        self.break_text();

        let paragraph_start = words.first().map_or(self.page.text.len(), |word| word.at);
        let paragraph_end = words
            .last()
            .map_or(paragraph_start, |word| word.at + word.text.len());
        let paragraph = self.fonts.paragraph(std::sync::Arc::from(
            &self.page.text[paragraph_start..paragraph_end],
        ));
        let (body_ascent, body_height) = self.line_metrics(Face::Sans, size);
        let part_width = |part: &ShapedWord| {
            let word = &words[part.word];
            part.line.width
                + if word.style.bold && !word.space {
                    1.0
                } else {
                    0.0
                }
        };
        let rows = paragraph.wrap_ranges((right - left).max(1) as f32, |range| {
            let indent = if range.start == 0 { 0 } else { hang };
            shape_words(
                self.fonts,
                &paragraph,
                range,
                &words,
                paragraph_start,
                size,
                false,
            )
            .iter()
            .map(part_width)
            .sum::<f32>()
                + indent as f32
        });
        for (index, row) in rows.into_iter().enumerate() {
            let trimmed = trim_row_spaces(paragraph.text(), paragraph.grapheme_boundaries(), row);
            let (start, end) = (trimmed.start, trimmed.end);
            let parts = if start < end {
                shape_words(
                    self.fonts,
                    &paragraph,
                    start..end,
                    &words,
                    paragraph_start,
                    size,
                    false,
                )
            } else {
                Vec::new()
            };
            let width: f32 = parts.iter().map(part_width).sum();
            let indent = if index == 0 { 0 } else { hang };
            let shift = match align {
                Align::Left => 0,
                Align::Centre => (right - left - indent - width.ceil() as i32) / 2,
                Align::Right => right - left - indent - width.ceil() as i32,
            }
            .max(0);
            let mut pen = (left + indent + shift) as f32;
            let baseline = self.y + body_ascent;
            for part in parts {
                let width = part_width(&part);
                let word = &words[part.word];
                let code = word.style.code;
                let (face, piece_size) = face_of(word.style, size);
                let x = pen.round() as i32;
                let colour = if code {
                    content_colours::code_text()
                } else if word.style.link {
                    content_colours::link()
                } else {
                    colour
                };
                if code && !word.space {
                    self.push_shape(
                        Rect::new(
                            x - self.unit * 2,
                            self.y + self.unit,
                            width.ceil() as i32 + self.unit * 4,
                            body_height - self.unit,
                        ),
                        content_colours::code_box(),
                        ShapeKind::RoundedArea,
                    );
                }
                self.page.pieces.push(Piece {
                    x,
                    baseline,
                    width: width.round() as i32,
                    text: paragraph.text()[part.range.clone()].to_owned(),
                    face,
                    size: piece_size,
                    colour,
                    bold: word.style.bold,
                    italic: word.style.italic && !code,
                    underline: word.style.link,
                    strike: word.style.strike,
                    link: word.link,
                    at: Some(paragraph_start + part.range.start),
                    layout_origin: part.range.start,
                    layout: Some(part.line),
                });
                pen += width;
            }
            self.y += body_height;
        }
    }

    fn gap(&mut self, fraction_of_body: i32) {
        self.y += self.body * fraction_of_body / 10;
    }

    fn block(&mut self, block: &Block, lines: Range<usize>) {
        let unit = self.unit;
        let first = lines.start;
        match block {
            Block::Heading(level, spans) => {
                let size = match level {
                    1 => self.body * 19 / 10,
                    2 => self.body * 15 / 10,
                    3 => self.body * 5 / 4,
                    4 => self.body * 11 / 10,
                    _ => self.body,
                };
                let colour = if *level >= 6 {
                    theme::role_text_muted()
                } else {
                    theme::role_text()
                };
                self.gap(if *level <= 2 { 6 } else { 4 });
                self.mark(first);
                self.flow(
                    spans,
                    0,
                    self.width,
                    Align::Left,
                    size,
                    colour,
                    Style {
                        bold: true,
                        ..Style::default()
                    },
                    0,
                );
                if *level <= 2 {
                    self.y += unit * 3;
                    self.push_shape(
                        Rect::new(0, self.y, self.width, unit),
                        content_colours::rule(),
                        ShapeKind::Line,
                    );
                    self.y += unit;
                }
                self.gap(7);
            }
            Block::Paragraph(spans) => {
                self.mark(first);
                self.flow(
                    spans,
                    0,
                    self.width,
                    Align::Left,
                    self.body,
                    theme::role_text(),
                    Style::default(),
                    0,
                );
                self.gap(6);
            }
            Block::Item {
                depth,
                marker,
                spans,
            } => {
                let step = self.measure(Face::Sans, self.body, "MM");
                let left = step * i32::try_from(*depth).unwrap_or(0);
                let (ascent, height) = self.line_metrics(Face::Sans, self.body);
                let label = match marker {
                    Marker::Bullet => if *depth % 2 == 0 { "•" } else { "◦" }.to_owned(),
                    Marker::Number(number) => number.clone(),
                    Marker::Task { checked: true, .. } => "☑".to_owned(),
                    Marker::Task { checked: false, .. } => "☐".to_owned(),
                };
                let label_width = self.measure(Face::Sans, self.body, &label);
                let text_left = left + label_width.max(step) + unit * 4;
                self.mark(first);
                let label_left = text_left - label_width - unit * 6;
                if let Marker::Task { at, .. } = marker {
                    // All of the room up to the words, which are no part of it.
                    self.page.tasks.push(Task {
                        rect: Rect::new(
                            label_left - unit * 4,
                            self.y,
                            text_left - label_left + unit * 3,
                            height,
                        ),
                        at: *at,
                    });
                }
                self.page.pieces.push(Piece::plain(
                    label_left,
                    self.y + ascent,
                    label_width,
                    label,
                    Face::Sans,
                    self.body,
                    theme::role_text_muted(),
                ));
                let done = matches!(marker, Marker::Task { checked: true, .. });
                self.flow(
                    spans,
                    text_left,
                    self.width,
                    Align::Left,
                    self.body,
                    if done {
                        theme::role_text_muted()
                    } else {
                        theme::role_text()
                    },
                    Style::default(),
                    0,
                );
                self.gap(2);
            }
            Block::Quote { depth, spans } => {
                let step = unit * 14;
                let top = self.y;
                self.mark(first);
                let left = step * i32::try_from((*depth).max(1)).unwrap_or(1);
                self.gap(1);
                self.flow(
                    spans,
                    left,
                    self.width,
                    Align::Left,
                    self.body,
                    theme::role_text_muted(),
                    Style::default(),
                    0,
                );
                self.gap(1);
                for level in 0..(*depth).max(1) {
                    let x = step * i32::try_from(level).unwrap_or(0) + unit * 2;
                    self.push_shape(
                        Rect::new(x, top, unit * 3, self.y - top),
                        content_colours::quote_bar(),
                        ShapeKind::Line,
                    );
                }
                self.gap(5);
            }
            Block::Code {
                language,
                lines: code,
            } => {
                let size = (self.body * 9 / 10).max(1);
                let (ascent, height) = self.line_metrics(Face::Mono, size);
                let pad = unit * 8;
                let top = self.y;
                self.mark(first);
                // A fenced block's code starts on the line after its fence.
                let fenced = usize::from(lines.len() > code.len());
                self.break_text();
                // The box is drawn under its text, so it goes in first and is made as tall as
                // the code once that is laid out.
                let shading = self.page.shapes.len();
                self.push_shape(
                    Rect::new(0, top, self.width, 0),
                    content_colours::code_box(),
                    ShapeKind::RoundedArea,
                );
                let room = (self.width - pad * 2).max(1) as f32;
                self.y = top + pad;
                let syntax = Syntax::of_language(language);
                let inks = Inks::on(content_colours::code_box());
                let mut carry = Carry::Nothing;
                for (index, line) in code.iter().enumerate() {
                    self.mark(first + fenced + index);
                    let expanded = view::expanded_line(line);
                    let base = self.page.text.len();
                    self.page.text.push_str(&expanded);
                    self.page.text.push('\n');
                    let runs: Vec<(Range<usize>, u32)> = if syntax.is_coloured() {
                        let (pieces, next) = crate::highlight::line(syntax, &expanded, carry);
                        carry = next;
                        coloured_runs(&expanded, pieces, &inks)
                    } else {
                        vec![(0..expanded.len(), theme::role_text())]
                    };
                    let words = runs
                        .iter()
                        .map(|(range, _)| Word {
                            text: expanded[range.clone()].to_owned(),
                            style: Style::default(),
                            space: false,
                            at: base + range.start,
                            link: None,
                        })
                        .collect::<Vec<_>>();
                    let paragraph = self
                        .fonts
                        .paragraph(std::sync::Arc::from(expanded.as_str()));
                    let (rows, hang) = code_rows(&expanded, room, |range| {
                        self.fonts
                            .paragraph_line(Face::Mono, size, &paragraph, range)
                            .width
                    });
                    for row in rows {
                        let baseline = self.y + ascent;
                        let mut pen = pad as f32 + if row.start == 0 { 0.0 } else { hang };
                        let parts =
                            shape_words(self.fonts, &paragraph, row, &words, base, size, true);
                        for part in parts {
                            let colour = runs[part.word].1;
                            let width = part.line.width;
                            self.page.pieces.push(Piece {
                                at: Some(base + part.range.start),
                                layout_origin: part.range.start,
                                layout: Some(part.line),
                                ..Piece::plain(
                                    pen.round() as i32,
                                    baseline,
                                    width.round() as i32,
                                    expanded[part.range.clone()].to_owned(),
                                    Face::Mono,
                                    size,
                                    colour,
                                )
                            });
                            pen += width;
                        }
                        if expanded.is_empty() {
                            self.page.pieces.push(Piece {
                                at: Some(base),
                                layout: Some(self.fonts.paragraph_line(
                                    Face::Mono,
                                    size,
                                    &paragraph,
                                    0..0,
                                )),
                                ..Piece::plain(
                                    pad,
                                    baseline,
                                    0,
                                    String::new(),
                                    Face::Mono,
                                    size,
                                    theme::role_text(),
                                )
                            });
                        }
                        self.y += height;
                    }
                }
                if code.is_empty() {
                    self.y += height;
                }
                self.y += pad;
                self.page.shapes[shading].rect.height = self.y - top;
                self.gap(6);
            }
            Block::Rule => {
                self.gap(4);
                self.mark(first);
                self.push_shape(
                    Rect::new(0, self.y, self.width, unit * 2),
                    content_colours::rule(),
                    ShapeKind::Line,
                );
                self.y += unit * 2;
                self.gap(8);
            }
            Block::Table {
                header,
                align,
                rows,
            } => self.table(header, align, rows, first),
        }
    }

    fn table(
        &mut self,
        header: &[Vec<Span>],
        align: &[Align],
        rows: &[Vec<Vec<Span>>],
        first: usize,
    ) {
        let unit = self.unit;
        let columns = header
            .len()
            .max(rows.iter().map(Vec::len).max().unwrap_or(0))
            .max(1);
        let pad = unit * 8;
        let header_style = Style {
            bold: true,
            ..Style::default()
        };
        // How wide each column would be with every cell on one line, and
        // how wide its longest word is, each measured as the cell's text
        // will be set.
        let mut natural = vec![unit * 24; columns];
        let mut least = vec![unit * 24; columns];
        for (row_index, row) in std::iter::once(header)
            .chain(rows.iter().map(Vec::as_slice))
            .enumerate()
        {
            let base = if row_index == 0 {
                header_style
            } else {
                Style::default()
            };
            for (column, cell) in row.iter().enumerate().take(columns) {
                let (mut line, mut longest) = (0_i32, 0);
                for (text, style, space, _) in words_of(cell, base) {
                    let width = self.word_width(&text, style, self.body);
                    line = line.saturating_add(width);
                    if !space {
                        longest = longest.max(width);
                    }
                }
                natural[column] = natural[column].max(line.saturating_add(pad * 2));
                least[column] = least[column].max(longest.saturating_add(pad * 2));
            }
        }
        let sum = |widths: &[i32]| widths.iter().copied().map(i64::from).sum::<i64>();
        let room = self.width;
        // When natural widths overflow the page, preserve each column's longest word (least) and
        // distribute remaining room; if least also overflows, share proportionally and wrap
        // mid-word.
        let widths: Vec<i32> = if sum(&natural) <= i64::from(room) {
            natural
        } else if sum(&least) <= i64::from(room) {
            share(room, &least, &natural)
        } else {
            let fair = room / i32::try_from(columns).unwrap_or(i32::MAX);
            let floors: Vec<i32> = least.iter().map(|width| (*width).min(fair)).collect();
            share(room, &floors, &least)
        };
        let top = self.y;
        let table_width: i32 = widths.iter().sum();
        // The header's shading is drawn under its text, so it goes in first
        // and is made as tall as the header once that is laid out.
        let shading = self.page.shapes.len();
        self.push_shape(
            Rect::new(0, top, table_width, 0),
            content_colours::table_head(),
            ShapeKind::Area,
        );
        let mut edges = vec![top];
        for (row_index, row) in std::iter::once(header)
            .chain(rows.iter().map(Vec::as_slice))
            .enumerate()
        {
            let row_top = self.y;
            // The header is the table's first line, and its rows follow the
            // line of dashes under it.
            self.mark(first + row_index + usize::from(row_index > 0));
            let base = if row_index == 0 {
                header_style
            } else {
                Style::default()
            };
            let (_, body_height) = self.line_metrics(Face::Sans, self.body);
            let mut bottom = row_top + pad / 2 + body_height;
            let mut x = 0;
            // Missing cells are empty; visiting them would make a wide
            // header followed by short rows cost rows × header columns.
            for (column, width) in widths.iter().take(row.len()).enumerate() {
                self.y = row_top + pad / 2;
                self.flow(
                    row.get(column).map_or(&[][..], Vec::as_slice),
                    x + pad,
                    x + width - pad,
                    align.get(column).copied().unwrap_or_default(),
                    self.body,
                    theme::role_text(),
                    base,
                    0,
                );
                bottom = bottom.max(self.y);
                x += width;
            }
            self.y = bottom + pad / 2;
            if row_index == 0 {
                self.page.shapes[shading].rect.height = self.y - top;
            }
            edges.push(self.y);
        }
        let bottom = self.y;
        for y in edges {
            self.push_shape(
                Rect::new(0, y, table_width, unit),
                content_colours::rule(),
                ShapeKind::Line,
            );
        }
        let mut x = 0;
        for width in std::iter::once(&0).chain(widths.iter()) {
            x += width;
            self.push_shape(
                Rect::new(x.min(table_width - unit), top, unit, bottom - top + unit),
                content_colours::rule(),
                ShapeKind::Line,
            );
        }
        self.y = bottom + unit;
        self.gap(6);
    }
}

/// A code line split into the runs its coloured `pieces` and the plain text
/// between them make, as byte ranges.
fn coloured_runs(
    line: &str,
    pieces: Vec<(Range<usize>, crate::highlight::Token)>,
    inks: &Inks,
) -> Vec<(Range<usize>, u32)> {
    let mut runs = Vec::new();
    let mut at = 0;
    for (range, token) in pieces {
        if range.start > at {
            runs.push((at..range.start, inks.of(None)));
        }
        runs.push((range.clone(), inks.of(Some(token))));
        at = range.end;
    }
    if at < line.len() {
        runs.push((at..line.len(), inks.of(None)));
    }
    runs
}

/// The allocator's smallest block, which every allocation takes at least.
const SMALLEST_BLOCK: u64 = 32;

/// Worst-case memory bound for [`lay_out`] (~550 bytes/byte assuming 1-char words, 1 Word,
/// 1 Piece, and LineLayout per char, plus lines rows, page.text, and largest paragraph scratch,
/// with SMALLEST_BLOCK min per alloc).
/// Too high rejects Render early; too low risks swapping.
pub fn page_bytes(text_len: u64, lines: u64) -> u64 {
    use seeddesk_ui::text_layout::{CaretStop, Cluster, LineLayout, PositionedGlyph};
    use std::mem::size_of;
    let block = |bytes: usize| (bytes as u64).max(SMALLEST_BLOCK);
    let word = size_of::<Word>() as u64 + SMALLEST_BLOCK;
    // The Arc's two counts beside the layout, then its three vectors.
    let layout = block(2 * size_of::<usize>() + size_of::<LineLayout>())
        + block(size_of::<PositionedGlyph>())
        + block(size_of::<Cluster>())
        + block(2 * size_of::<CaretStop>());
    let piece = size_of::<Piece>() as u64 + SMALLEST_BLOCK + layout;
    let paragraph = crate::editor::layout_bytes(text_len, text_len, false).paragraph();
    text_len
        .saturating_mul(word + piece + 2)
        .saturating_add(lines.saturating_mul(piece))
        .saturating_add(paragraph)
}

/// Lay a Markdown text out for a page `width` pixels wide, with its body text
/// at `body` pixels and `scale` device pixels to the logical one.
pub fn lay_out(text: &str, fonts: &mut Fonts, width: i32, body: i32, scale: i32) -> Page {
    let mut setter = Setter {
        fonts,
        width: width.max(1),
        body: body.max(1),
        unit: scale.max(1),
        page: Page::default(),
        y: 0,
        #[cfg(test)]
        flows: 0,
    };
    setter.mark(0);
    for (lines, block) in parse_sourced(text) {
        let end = lines.end;
        setter.block(&block, lines);
        setter.break_text();
        setter.mark(end);
    }
    // Where every character of a findable piece stands, measured once here
    // so a click and a wash need no face to ask.
    let Setter { fonts, page, .. } = &mut setter;
    for piece in page
        .pieces
        .iter_mut()
        .filter(|piece| piece.layout.is_none())
    {
        fonts.choose(Some(piece.face));
        let layout = fonts.layout(piece.size, &piece.text);
        piece.layout = Some(layout);
    }
    setter.fonts.choose(None);
    setter.page.height = setter.y;
    setter.page
}

impl Page {
    /// What this page keeps of what [`page_bytes`] counts: its pieces with
    /// their texts and layouts, and its own text, each allocation at least
    /// the smallest block.
    #[cfg(test)]
    pub fn kept_bytes(&self) -> u64 {
        use seeddesk_ui::text_layout::{CaretStop, Cluster, LineLayout, PositionedGlyph};
        use std::mem::size_of;
        let block = |bytes: usize| (bytes as u64).max(SMALLEST_BLOCK);
        let pieces: u64 = self
            .pieces
            .iter()
            .map(|piece| {
                block(piece.text.capacity())
                    + piece.layout.as_ref().map_or(0, |line| {
                        block(2 * size_of::<usize>() + size_of::<LineLayout>())
                            + block(line.glyphs.capacity() * size_of::<PositionedGlyph>())
                            + block(line.clusters.capacity() * size_of::<Cluster>())
                            + block(line.carets.capacity() * size_of::<CaretStop>())
                    })
            })
            .sum();
        (self.pieces.capacity() * size_of::<Piece>()) as u64 + pieces + self.text.capacity() as u64
    }
}

#[derive(Clone, Copy, Default)]
pub struct Marks<'a> {
    /// Every place found, in the order they stand in the text.
    pub found: &'a [Range<usize>],
    pub colour: u32,
    /// What is selected, drawn over what was found in a colour of its own.
    pub selected: Option<(&'a Range<usize>, u32)>,
}

pub fn paint(
    page: &Page,
    fonts: &mut Fonts,
    canvas: &mut Canvas,
    area: Rect,
    scroll: i32,
    marks: Marks,
) {
    let origin_y = area.y - scroll;
    let visible = |top: i32, bottom: i32| bottom >= area.y && top <= area.bottom();
    canvas.clipped(area, |canvas| {
        for shape in &page.shapes {
            let rect = Rect::new(
                area.x + shape.rect.x,
                origin_y + shape.rect.y,
                shape.rect.width,
                shape.rect.height,
            );
            if !visible(rect.y, rect.bottom()) {
                continue;
            }
            match shape.kind {
                ShapeKind::Area => canvas.fill(rect, shape.colour),
                ShapeKind::RoundedArea => {
                    canvas.fill_rounded(rect, (rect.height / 4).min(6), shape.colour);
                }
                ShapeKind::Line => {
                    canvas.inked(Ink::Edge, |canvas| canvas.fill(rect, shape.colour));
                }
            }
        }
        for piece in &page.pieces {
            let baseline = origin_y + piece.baseline;
            if !visible(baseline - piece.size * 2, baseline + piece.size) {
                continue;
            }
            fonts.choose(Some(piece.face));
            let x = area.x + piece.x;
            if let Some(at) = piece.at {
                let end = at + piece.text.len();
                let metrics = fonts.metrics(piece.size);
                let first = marks.found.partition_point(|range| range.end <= at);
                let found = marks.found[first..]
                    .iter()
                    .take_while(|range| range.start < end)
                    .map(|range| (range, marks.colour));
                for (range, colour) in found.chain(marks.selected) {
                    if range.end <= at || range.start >= end {
                        continue;
                    }
                    if let Some(line) = &piece.layout {
                        for rect in line.selection_rectangles(
                            range.start.max(at) - at + piece.layout_origin
                                ..range.end.min(end) - at + piece.layout_origin,
                        ) {
                            canvas.fill(
                                Rect::new(
                                    x + rect.x.floor() as i32,
                                    baseline - metrics.ascent,
                                    rect.width.ceil() as i32,
                                    metrics.height,
                                ),
                                colour,
                            );
                        }
                    }
                }
            }
            if let Some(line) = &piece.layout {
                fonts.draw_layout(
                    canvas,
                    x,
                    baseline,
                    piece.size,
                    piece.colour,
                    line,
                    piece.bold,
                    piece.italic,
                );
            }
            let thickness = (piece.size / 14).max(1);
            if piece.underline && !piece.text.trim().is_empty() {
                canvas.fill(
                    Rect::new(x, baseline + thickness * 2, piece.width, thickness),
                    piece.colour,
                );
            }
            if piece.strike && !piece.text.trim().is_empty() {
                canvas.fill(
                    Rect::new(x, baseline - piece.size * 3 / 10, piece.width, thickness),
                    piece.colour,
                );
            }
        }
        fonts.choose(None);
    });
}

#[cfg(test)]
mod tests {
    use super::{inline, lay_out, paint, parse, parse_sourced, Align, Block, Marker, Span, Style};
    use super::{trim_row_spaces, Arc, Page, Setter};
    use crate::font::{Face, Fonts};
    use seeddesk_app_drawing::canvas::Canvas;
    use seeddesk_app_drawing::geom::Rect;

    #[test]
    fn a_page_keeps_at_most_its_estimate() {
        let mut fonts = Fonts::load().unwrap();
        let text = "a ".repeat(2048);
        let page = lay_out(&text, &mut fonts, 600, 15, 1);
        let estimate = super::page_bytes(text.len() as u64, 1);
        assert!(
            page.kept_bytes() <= estimate,
            "keeps {}, estimated {estimate}",
            page.kept_bytes()
        );
    }

    #[test]
    fn json_code_measurements_grow_linearly_at_every_page_width() {
        let mut fonts = Fonts::load().unwrap();
        for count in [1024, 2048] {
            let code = format!("[{}]", vec!["0"; count].join(","));
            for width in [120, 600] {
                fonts.take_advance_count();
                let page = lay_out(&format!("```json\n{code}\n```"), &mut fonts, width, 15, 1);
                let advances = fonts.take_advance_count();
                assert!(
                    advances <= 3 * code.len() + 32,
                    "{advances} advances for {} characters",
                    code.len()
                );
                assert_eq!(page.text.trim_end(), code);
            }
        }
    }

    #[test]
    fn json_code_runs_match_prefix_geometry_and_text_positions() {
        let mut fonts = Fonts::load().unwrap();
        let lines = [
            r#"  {"é\u0301": [0, 1], "escaped": "a\"b"}  "#,
            "\t[0, true, nope] \t",
            "",
            "[0,1]",
        ];
        let source = format!("```json\n{}\n```", lines.join("\n"));
        // Wide enough for every line to be drawn on one row.
        for width in [400, 600] {
            let page = lay_out(&source, &mut fonts, width, 15, 1);
            let mut base = 0;
            for line in lines {
                let expanded = crate::view::expanded_line(line);
                let runs = super::coloured_runs(
                    &expanded,
                    crate::highlight::json_line(&expanded),
                    &super::Inks::on(super::content_colours::code_box()),
                );
                let mut covered = 0;
                for (range, colour) in runs {
                    assert_eq!(range.start, covered);
                    covered = range.end;
                    let piece = page
                        .pieces
                        .iter()
                        .find(|piece| piece.at == Some(base + range.start))
                        .unwrap();
                    fonts.choose(Some(Face::Mono));
                    let prefix = fonts.text_width(piece.size, &expanded[..range.start]);
                    let measured = fonts.text_width(piece.size, &expanded[range.clone()]);
                    fonts.choose(None);
                    assert_eq!(piece.x, 8 + prefix);
                    assert_eq!(piece.width, measured);
                    assert_eq!(piece.colour, colour);
                    assert_eq!(piece.text, expanded[range]);
                    if !piece.text.is_empty() && piece.width > 0 {
                        let y = piece.baseline - 1;
                        assert_eq!(page.offset_at(piece.x, y), piece.at);
                        assert_eq!(page.character_at(piece.x, y), piece.at);
                    }
                }
                assert_eq!(covered, expanded.len());
                base += expanded.len() + 1;
            }
        }
    }

    #[test]
    fn rust_and_python_code_blocks_are_coloured_across_their_lines() {
        use crate::content_colours::token_colour;
        use crate::highlight::Token;
        let mut fonts = Fonts::load().unwrap();
        let page = lay_out(
            "```python\n\"\"\"Doc\nif done\n\"\"\"\ndef f(): pass\n```",
            &mut fonts,
            600,
            15,
            1,
        );
        let colour_of = |text: &str| {
            page.pieces
                .iter()
                .find(|piece| piece.text == text)
                .map(|piece| piece.colour)
        };
        assert_eq!(
            colour_of("if done"),
            Some(token_colour(Token::String)),
            "a line inside the docstring"
        );
        assert_eq!(colour_of("def"), Some(token_colour(Token::Keyword)));
        assert_eq!(colour_of("f"), Some(token_colour(Token::Function)));

        let page = lay_out("```rust\nfn main() {}\n```", &mut fonts, 600, 15, 1);
        assert!(page
            .pieces
            .iter()
            .any(|piece| piece.text == "fn" && piece.colour == token_colour(Token::Keyword)));
    }

    fn plain(text: &str) -> Span {
        Span {
            text: text.to_owned(),
            style: Style::default(),
            destination: None,
        }
    }

    fn styled(text: &str, style: Style) -> Span {
        Span {
            text: text.to_owned(),
            style,
            destination: None,
        }
    }

    fn linked(text: &str, destination: &str) -> Span {
        Span {
            text: text.to_owned(),
            style: Style {
                link: true,
                ..Style::default()
            },
            destination: Some(Arc::from(destination)),
        }
    }

    #[test]
    fn emphasis_code_and_links_are_their_own_runs() {
        let bold = Style {
            bold: true,
            ..Style::default()
        };
        let italic = Style {
            italic: true,
            ..Style::default()
        };
        let code = Style {
            code: true,
            ..Style::default()
        };
        assert_eq!(
            inline("a **bold** and *soft* `x*y` [site](https://e.org) end"),
            vec![
                plain("a "),
                styled("bold", bold),
                plain(" and "),
                styled("soft", italic),
                plain(" "),
                styled("x*y", code),
                plain(" "),
                linked("site", "https://e.org"),
                plain(" end"),
            ]
        );
    }

    #[test]
    fn code_ends_at_a_run_exactly_as_long_as_the_one_it_began_with() {
        let code = Style {
            code: true,
            ..Style::default()
        };
        assert_eq!(inline("a `x``y"), vec![plain("a `x``y")]);
        assert_eq!(
            inline("a ``x```y``z"),
            vec![plain("a "), styled("x```y", code), plain("z")]
        );
        assert_eq!(
            inline("`a``b` ``"),
            vec![styled("a``b", code), plain(" ``")]
        );
        assert_eq!(
            inline("`` a ` b `` tail"),
            vec![styled("a ` b", code), plain(" tail")]
        );
        assert_eq!(inline(r"\``a``"), vec![plain("``a``")]);
        assert_eq!(
            inline("[`a``b](u)`c"),
            vec![linked("`a``b", "u"), plain("`c")]
        );
    }

    #[test]
    fn marks_that_pair_with_nothing_stay_in_the_text() {
        let bold = Style {
            bold: true,
            ..Style::default()
        };
        let italic = Style {
            italic: true,
            ..Style::default()
        };
        for text in [
            "*foo *bar",
            "**foo **bar",
            "a *x**y",
            "a ~~x~~~y",
            "a ~x~ y",
            "*foo `a*` bar",
            "_foo bar",
        ] {
            let read = inline(text);
            assert!(
                read.iter().all(|span| span.style
                    == Style {
                        code: span.style.code,
                        ..Style::default()
                    }),
                "{text}: {read:?}"
            );
            let words: String = read.iter().map(|span| span.text.as_str()).collect();
            assert_eq!(words, text.replace('`', ""));
        }
        assert_eq!(
            inline("*foo *bar*"),
            vec![plain("*foo "), styled("bar", italic)]
        );
        assert_eq!(
            inline("a **x***y"),
            vec![plain("a "), styled("x", bold), plain("*y")]
        );
        assert_eq!(
            inline("*a **b** c*"),
            vec![
                styled("a ", italic),
                styled(
                    "b",
                    Style {
                        bold: true,
                        ..italic
                    }
                ),
                styled(" c", italic),
            ]
        );
        assert_eq!(
            inline("***a***"),
            vec![styled(
                "a",
                Style {
                    bold: true,
                    ..italic
                }
            )]
        );
        assert_eq!(inline("[*a](u)*b"), vec![linked("*a", "u"), plain("*b")]);
        assert_eq!(
            inline("*[a](u)* b"),
            vec![
                Span {
                    style: Style {
                        italic: true,
                        ..linked("a", "u").style
                    },
                    ..linked("a", "u")
                },
                plain(" b")
            ],
            "marks right behind a link close what stands before it"
        );
    }

    #[test]
    fn marks_that_pair_with_nothing_are_looked_at_a_bounded_number_of_times() {
        for part in ["*a ", "a* ", "*a _b ", "a** b* ", "**a *b_ ", "*a** "] {
            for count in [256, 4096] {
                super::PAIRS_TRIED.with(|tried| tried.set(0));
                inline(&part.repeat(count));
                let tried = super::PAIRS_TRIED.with(std::cell::Cell::get);
                assert!(tried <= 24 * count, "{part:?} {count} times: {tried}");
            }
        }
        for delimiter in ['`', '*', '_', '~'] {
            let mut text = String::from("prefix ");
            for length in (4..260).rev() {
                text.extend(std::iter::repeat_n(delimiter, length));
                text.push_str("a ");
            }
            assert_eq!(inline(&text), vec![plain(&text)]);
        }
    }

    #[test]
    fn a_heading_loses_only_the_marks_that_close_it() {
        for (line, words) in [
            ("# C#", "C#"),
            ("# C# #", "C#"),
            ("## Title ##", "Title"),
            ("## Title\t####", "Title"),
            ("# a#b##", "a#b##"),
            ("# #", ""),
            ("###", ""),
        ] {
            let blocks = parse(line);
            let [Block::Heading(_, spans)] = blocks.as_slice() else {
                panic!("{line}: {blocks:?}")
            };
            let read: String = spans.iter().map(|span| span.text.as_str()).collect();
            assert_eq!(read, words, "{line}");
        }
    }

    #[test]
    fn a_bar_inside_code_or_behind_a_backslash_stays_in_its_cell() {
        for (row, cells) in [
            (r"| `a | b` | c \| d |", vec!["`a | b`", "c | d"]),
            (r"| `a \| b` | c |", vec!["`a | b`", "c"]),
            (r"a | b\|", vec!["a", "b|"]),
            (r"| a \\| b |", vec![r"a \\", "b"]),
            ("| `a | b |", vec!["`a", "b"]),
            (r"| \`a | b` |", vec![r"\`a", "b`"]),
            ("| ``a ` | b`` | c |", vec!["``a ` | b``", "c"]),
            ("| é | |", vec!["é", ""]),
            ("|", vec![""]),
        ] {
            assert_eq!(super::table_cells(row), cells, "{row}");
        }
        let mut fonts = Fonts::load().unwrap();
        let page = lay_out(
            "| x | y |\n|---|---|\n| `a | b` | c \\| d |\n",
            &mut fonts,
            600,
            15,
            1,
        );
        assert_eq!(page.text, "x\ny\na | b\nc | d\n");
    }

    #[test]
    fn long_code_lines_wrap_inside_their_box_and_stay_one_line_of_text() {
        use crate::highlight::Token;
        let inks = super::Inks::on(super::content_colours::code_box());
        let mut fonts = Fonts::load().unwrap();
        let words = "word ".repeat(40);
        let line = format!("    let text = \"{words}\"; // {}", "x".repeat(300));
        let source = format!("```rust\n{line}\nfn f() {{}}\n```\n");
        for width in [120, 300, 600] {
            let page = lay_out(&source, &mut fonts, width, 15, 1);
            assert_eq!(page.text, format!("{line}\nfn f() {{}}\n"));
            let long: Vec<_> = page
                .pieces
                .iter()
                .filter(|piece| piece.at.is_some_and(|at| at < line.len()))
                .collect();
            let drawn: String = long.iter().map(|piece| piece.text.as_str()).collect();
            assert_eq!(drawn, line, "every character is drawn once");
            for piece in &page.pieces {
                assert!(
                    piece.x >= 8 && piece.x + piece.width <= width - 8 + 1,
                    "{piece:?} leaves its box at {width}"
                );
            }
            let mut rows: Vec<i32> = long.iter().map(|piece| piece.baseline).collect();
            rows.dedup();
            assert!(rows.len() > 2 && rows.is_sorted());
            for piece in &long {
                let at = piece.at.unwrap();
                let quoted = line.find('"').unwrap()..=line.rfind('"').unwrap();
                if quoted.contains(&at) {
                    assert_eq!(piece.colour, inks.of(Some(Token::String)));
                } else if at >= line.find("//").unwrap() {
                    assert_eq!(piece.colour, inks.of(Some(Token::Comment)));
                }
            }
            let shade = page.shapes[0].rect;
            let last = page.pieces.last().unwrap();
            assert!(last.text.ends_with('}') && last.baseline > *rows.last().unwrap());
            assert!(shade.y <= rows[0] - 10 && shade.bottom() > last.baseline);
            assert_eq!(page.block_at(line.len() / 2), 0..line.len());
        }
        // A continued row starts under the line's own first word.
        let page = lay_out(&source, &mut fonts, 600, 15, 1);
        let first = page
            .pieces
            .iter()
            .find(|piece| piece.text == "let")
            .unwrap();
        let next = page
            .pieces
            .iter()
            .find(|piece| piece.baseline > first.baseline)
            .unwrap();
        assert_eq!(first.x, next.x);
    }

    #[test]
    fn a_task_s_box_knows_where_it_is_written() {
        let mut fonts = Fonts::load().unwrap();
        let text = "é\n\n* [ ] one [x] two\n  - [X] **three**\r\n+ [x] four\n- [y] five\n";
        let page = lay_out(text, &mut fonts, 600, 15, 1);
        let read: Vec<&str> = page
            .tasks
            .iter()
            .map(|task| &text[task.at..task.at + 3])
            .collect();
        assert_eq!(read, ["[ ]", "[X]", "[x]"]);
        for task in &page.tasks {
            let (x, y) = task.rect.middle();
            assert_eq!(page.task_at(x as i32, y as i32), Some(task.at));
            assert_eq!(page.task_at(x as i32, task.rect.bottom() + 1), None);
        }
        let box_of = |label: &str| {
            page.pieces
                .iter()
                .find(|piece| piece.text == label)
                .expect("drawn")
        };
        let (ticked, first) = (box_of("☑"), box_of("☐"));
        assert!(page.tasks[0]
            .rect
            .holds(f64::from(first.x), f64::from(first.baseline)));
        assert!(page.tasks[1]
            .rect
            .holds(f64::from(ticked.x), f64::from(ticked.baseline)));
        let words = box_of("one");
        assert_eq!(page.task_at(words.x + 1, words.baseline), None);
    }

    #[test]
    fn autolinks_and_link_labels_keep_their_spans() {
        assert_eq!(
            inline("<http://a> <https://b> <mailto:c>"),
            vec![
                linked("http://a", "http://a"),
                plain(" "),
                linked("https://b", "https://b"),
                plain(" "),
                linked("mailto:c", "mailto:c")
            ]
        );
        assert_eq!(
            inline("<https://has space>"),
            vec![plain("<https://has space>")]
        );
        // Only ASCII spaces disqualify a target, as before.
        assert_eq!(
            inline("<https://has\ttab>"),
            vec![linked("https://has\ttab", "https://has\ttab")]
        );
        assert_eq!(
            inline("[<https://unclosed](url) >"),
            vec![linked("<https://unclosed", "url"), plain(" >")]
        );
        assert_eq!(
            inline("[first [<https://a>](a)](b) <http://c>"),
            vec![
                linked("first ", "b"),
                linked("https://a", "https://a"),
                plain(" "),
                linked("http://c", "http://c")
            ]
        );
        assert_eq!(inline(r"\<https://a>"), vec![plain("<https://a>")]);
    }

    #[test]
    fn malformed_autolinks_inspect_delimiters_only_linearly() {
        for size in [100, 10_000] {
            for text in [
                "<".repeat(size),
                format!("{}>", "<".repeat(size)),
                "<https://".repeat(size),
                format!("{} >", "<https://".repeat(size)),
            ] {
                let mut closes = super::DelimiterCursor::new(&text, b'>');
                let mut spaces = super::DelimiterCursor::new(&text, b' ');
                let mut spans = Vec::new();
                let ticks = super::Ticks::new(&text);
                super::inline_into(&text, &mut spans, &mut closes, &mut spaces, &ticks);
                assert_eq!(spans, vec![plain(&text)]);
                assert!(closes.inspections + spaces.inspections <= 2 * text.len());
            }
            let text = format!("{}>", "<https://".repeat(size));
            let address = &text[1..text.len() - 1];
            assert_eq!(inline(&text), vec![linked(address, address)]);
        }
    }

    #[test]
    fn a_link_leads_to_the_whole_of_its_target_and_nothing_more() {
        assert_eq!(
            inline("[a](<https://e.org/x y>)"),
            vec![linked("a", "https://e.org/x y")]
        );
        assert_eq!(
            inline(r#"[a](https://e.org "The title")"#),
            vec![linked("a", "https://e.org")]
        );
        assert_eq!(
            inline("[Mail](https://en.wikipedia.org/wiki/Mail_(protocol)) after"),
            vec![
                linked("Mail", "https://en.wikipedia.org/wiki/Mail_(protocol)"),
                plain(" after")
            ]
        );
        assert_eq!(inline("[a](x (y) z"), vec![linked("a", "x"), plain(" z")]);
        assert_eq!(
            inline("[a](x)[b](y)"),
            vec![linked("a", "x"), linked("b", "y")]
        );
        assert_eq!(
            inline("[![build](badge.svg) `main`](https://ci.example)"),
            vec![
                Span {
                    text: "[build]".to_owned(),
                    style: Style {
                        link: true,
                        italic: true,
                        ..Style::default()
                    },
                    destination: Some(Arc::from("https://ci.example")),
                },
                linked(" ", "https://ci.example"),
                Span {
                    text: "main".to_owned(),
                    style: Style {
                        link: true,
                        code: true,
                        ..Style::default()
                    },
                    destination: Some(Arc::from("https://ci.example")),
                },
            ]
        );
    }

    #[test]
    fn a_point_on_a_link_finds_where_it_leads_and_a_point_beside_it_nothing() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let page = lay_out(
            "Read [the whole site](https://e.org/a) or https://bare.example now.\n",
            &mut fonts,
            2000,
            15,
            1,
        );
        let middle = |word: &str| {
            let piece = page
                .pieces
                .iter()
                .find(|piece| piece.text == word)
                .expect("the word is drawn");
            (piece.x + piece.width / 2, piece.baseline - piece.size / 3)
        };
        for word in ["the", "whole", "site"] {
            let (x, y) = middle(word);
            assert_eq!(page.link_at(x, y), Some("https://e.org/a"), "{word}");
        }
        let space = page
            .pieces
            .iter()
            .find(|piece| piece.text == " " && piece.link.is_some())
            .expect("the spaces of the link's text are drawn");
        assert_eq!(
            page.link_at(space.x + space.width / 2, space.baseline - 2),
            Some("https://e.org/a")
        );
        let (x, y) = middle("Read");
        assert_eq!(page.link_at(x, y), None);
        // An address written in the words is a character of the page's text,
        // which is where the address is read from.
        let (x, y) = middle("https://bare.example");
        let at = page.character_at(x, y).expect("a character");
        let address = page.text.find("https://bare.example").expect("in the text");
        assert!(
            (address..address + "https://bare.example".len()).contains(&at),
            "{at}"
        );
        let (_, y) = middle("now.");
        assert_eq!(page.character_at(1990, y), None);
        assert_eq!(page.link_at(x, y + 200), None);
        assert_eq!(page.character_at(x, y + 200), None);
    }

    #[test]
    fn a_lone_star_or_an_underscore_inside_a_word_is_just_a_character() {
        assert_eq!(inline("2 * 3 = 6"), vec![plain("2 * 3 = 6")]);
        assert_eq!(inline("snake_case_name"), vec![plain("snake_case_name")]);
        assert_eq!(inline(r"\*not\*"), vec![plain("*not*")]);
    }

    #[test]
    fn a_document_is_read_into_its_blocks() {
        let blocks = parse(
            "# Title\n\nSome *text*\ncarried on.\n\n- one\n  - two\n1. first\n- [x] done\n\n> quoted\n\n```json\n{\"a\": 1}\n```\n\n---\n\n| A | B |\n|:--|--:|\n| 1 | 2 |\n\nUnder\n=====\n",
        );
        assert!(matches!(&blocks[0], Block::Heading(1, spans) if spans == &vec![plain("Title")]));
        assert!(matches!(&blocks[1], Block::Paragraph(spans) if spans.len() == 3));
        assert!(matches!(
            &blocks[2],
            Block::Item {
                depth: 0,
                marker: Marker::Bullet,
                ..
            }
        ));
        assert!(matches!(&blocks[3], Block::Item { depth: 1, .. }));
        assert!(
            matches!(&blocks[4], Block::Item { marker: Marker::Number(number), .. } if number == "1.")
        );
        assert!(matches!(
            &blocks[5],
            Block::Item {
                marker: Marker::Task { checked: true, .. },
                ..
            }
        ));
        assert!(matches!(&blocks[6], Block::Quote { depth: 1, .. }));
        assert!(
            matches!(&blocks[7], Block::Code { language, lines } if language == "json" && lines.len() == 1)
        );
        assert!(matches!(&blocks[8], Block::Rule));
        assert!(
            matches!(&blocks[9], Block::Table { align, rows, .. } if align == &vec![Align::Left, Align::Right] && rows.len() == 1)
        );
        assert!(matches!(&blocks[10], Block::Heading(1, _)));
        assert_eq!(blocks.len(), 11);
    }

    #[test]
    fn a_laid_out_page_keeps_inside_its_width_and_grows_downwards() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let text = "# Heading\n\n".to_owned() + &"word ".repeat(200) + "\n\n```\ncode\n```\n";
        let page = lay_out(&text, &mut fonts, 300, 15, 1);
        assert!(page.height > 15 * 10, "two hundred words took many lines");
        for piece in &page.pieces {
            assert!(
                piece.x >= 0 && piece.x + piece.width <= 300 + 1,
                "{piece:?} runs off the page"
            );
        }
        let mut last = 0;
        for piece in page.pieces.iter().filter(|piece| piece.text == "word") {
            assert!(
                piece.baseline >= last,
                "the words run down the page in order"
            );
            last = piece.baseline;
        }
        let narrow = lay_out("averyveryverylongwordthatcannotfit", &mut fonts, 60, 15, 1);
        assert!(
            narrow
                .pieces
                .iter()
                .all(|piece| piece.x + piece.width <= 61),
            "a word wider than the page is cut to fit it"
        );
    }

    #[test]
    fn a_cell_wider_than_its_column_is_carried_on_below_in_linear_measurement_work() {
        let mut fonts = Fonts::load().expect("the embedded faces are fonts");
        for pattern in ["Wi", "é\u{301}界\u{10fffd}"] {
            let cell = pattern.repeat(4096);
            let source = format!("| {cell} |\n|---|\n| {cell} |\n");
            for repeats in [7, 19] {
                let expected = pattern.repeat(repeats);
                fonts.choose(Some(Face::Sans));
                let room = fonts.text_width(15, &expected);
                assert!(fonts.advance(15, pattern.chars().next().unwrap()) > 0);
                fonts.choose(None);
                fonts.take_advance_count();

                // 8px horizontal padding per side leaves room px for the single column, wrapping
                // its long word identically in header and body.
                let page = lay_out(&source, &mut fonts, room + 16, 15, 1);
                let advances = fonts.take_advance_count();
                assert_eq!(
                    page.text,
                    format!("{cell}\n{cell}\n"),
                    "selection retains the whole cells"
                );
                let boundaries = seeddesk_ui::text_layout::grapheme_boundaries(&cell);
                for start in [0, cell.len() + 1] {
                    let drawn = page
                        .pieces
                        .iter()
                        .filter(|piece| {
                            piece
                                .at
                                .is_some_and(|at| at >= start && at < start + cell.len())
                        })
                        .collect::<Vec<_>>();
                    assert!(drawn.len() > 1, "the long word wraps");
                    assert_eq!(
                        drawn
                            .iter()
                            .map(|piece| piece.text.as_str())
                            .collect::<String>(),
                        cell,
                        "all source bytes survive wrapping"
                    );
                    for piece in &drawn {
                        let from = piece.at.unwrap() - start;
                        assert!(
                            boundaries.contains(&from)
                                && boundaries.contains(&(from + piece.text.len())),
                            "styles never split a grapheme"
                        );
                        assert!(
                            piece.x >= 8 && piece.x + piece.width <= room + 9,
                            "{piece:?} exceeds its measured cell"
                        );
                    }
                    assert!(drawn
                        .windows(2)
                        .all(|pair| pair[0].baseline < pair[1].baseline));
                }
                let characters = 2 * cell.chars().count();
                assert!(
                    advances <= 4 * characters,
                    "{advances} advances: the column's width, the line flow, cutting the word \
                     and the cursor stops each measure every character once"
                );
            }
        }
    }

    #[test]
    fn long_table_cells_wrap_inside_their_columns_and_their_rows_grow_to_hold_them() {
        let mut fonts = Fonts::load().expect("the embedded faces are fonts");
        let source = "| Action | Evidence and limits |\n| --- | --- |\n\
            | **Upgrade the example widget library 3.4.1 to a reviewed 3.4.2 or later release.** \
            | The [12 March upstream advisory](https://example.invalid/widgets/advisories/2026-03.html) \
            lists twelve fixes for versions before 3.4.2, including a crash on a malformed \
            settings file. The example recipe pins 3.4.1. Which versions are affected is \
            verified; the twelve crashes were not each reproduced. See the [release \
            notes](https://example.invalid/widgets/3.4.2.html). |\n\
            | **Make the example widget library print every name it can read.** \
            | `Widget::parse(\"\")` accepts an empty name, but printing the widget it \
            returns panics. The panic happens while an ordinary message is written, so \
            turning the logging down does not avoid it. |\n";
        let width = 900;
        let page = lay_out(source, &mut fonts, width, 15, 1);

        let cells: Vec<std::ops::Range<usize>> = page
            .text
            .split_inclusive('\n')
            .scan(0, |at, line| {
                let start = *at;
                *at += line.len();
                Some(start..start + line.trim_end_matches('\n').len())
            })
            .collect();
        assert_eq!(cells.len(), 6, "{:?}", page.text);
        let drawn_in = |cell: &std::ops::Range<usize>| -> Vec<&super::Piece> {
            page.pieces
                .iter()
                .filter(|piece| piece.at.is_some_and(|at| cell.contains(&at)))
                .collect()
        };

        let mut covered = vec![false; page.text.len()];
        for piece in &page.pieces {
            let at = piece.at.expect("a table has no bullets");
            covered[at..at + piece.text.len()].fill(true);
            assert!(
                piece.x >= 0 && piece.x + piece.width <= width,
                "{piece:?} runs off the page"
            );
        }
        for (at, character) in page.text.char_indices() {
            assert!(
                covered[at] || character.is_whitespace(),
                "{character:?} at {at} of the page's text is drawn"
            );
        }

        let column = |index: usize| {
            cells
                .iter()
                .skip(index)
                .step_by(2)
                .flat_map(&drawn_in)
                .collect::<Vec<_>>()
        };
        let first_right = column(0)
            .iter()
            .map(|piece| piece.x + piece.width)
            .max()
            .expect("the first column is drawn");
        let second_left = column(1)
            .iter()
            .map(|piece| piece.x)
            .min()
            .expect("the second column is drawn");
        assert!(
            first_right < second_left,
            "the columns keep apart: {first_right} against {second_left}"
        );

        let baselines = |cell: &std::ops::Range<usize>| {
            let mut lines: Vec<i32> = drawn_in(cell).iter().map(|piece| piece.baseline).collect();
            lines.sort_unstable();
            lines.dedup();
            lines
        };
        for cell in &cells[2..] {
            assert!(
                baselines(cell).len() > 1,
                "{:?} wraps",
                &page.text[cell.clone()]
            );
        }
        let rows: Vec<(i32, i32)> = cells
            .chunks(2)
            .map(|row| {
                let lines: Vec<i32> = row.iter().flat_map(&baselines).collect();
                (
                    *lines.iter().min().expect("drawn"),
                    *lines.iter().max().expect("drawn"),
                )
            })
            .collect();
        for pair in rows.windows(2) {
            assert!(pair[0].1 < pair[1].0, "rows keep apart: {rows:?}");
        }
        assert!(
            page.height > rows[2].1,
            "the page holds the table's last line"
        );

        assert!(page
            .pieces
            .iter()
            .any(|piece| piece.underline && piece.text == "advisory"));
        assert!(page
            .pieces
            .iter()
            .any(|piece| piece.face == Face::Mono && piece.text.contains("Widget::parse")));

        let height = page.height + 16;
        let mut bytes = vec![0; usize::try_from(width * height * 4).expect("a small picture")];
        {
            let mut canvas = Canvas::new(&mut bytes, width, height, 1);
            canvas.fill(
                Rect::new(0, 0, width, height),
                crate::view::EDITOR_BACKGROUND,
            );
            paint(
                &page,
                &mut fonts,
                &mut canvas,
                Rect::new(0, 0, width, height),
                0,
                super::Marks::default(),
            );
        }
        seeddesk_app_media::frame_png::keep(&bytes, width, height, 1);
    }

    #[test]
    fn every_block_knows_the_lines_it_was_read_from() {
        let text = "# Title\n\nOne\ntwo\n\n- item\n  more\n\n```\ncode\n```\n> quote\n\n| a |\n|---|\n| 1 |\n";
        let lines: Vec<_> = parse_sourced(text)
            .into_iter()
            .map(|(lines, _)| (lines.start, lines.end))
            .collect();
        assert_eq!(
            lines,
            vec![(0, 1), (2, 4), (5, 7), (8, 11), (11, 12), (13, 16)]
        );
        let setext: Vec<_> = parse_sourced("Some\ntitle\n===\nAfter")
            .into_iter()
            .map(|(lines, _)| (lines.start, lines.end))
            .collect();
        assert_eq!(setext, vec![(0, 3), (3, 4)]);
    }

    #[test]
    fn a_line_of_the_source_is_found_on_the_page_and_back() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let mut text = String::new();
        for section in 0..30 {
            text.push_str(&format!("## Part{section}\n\n"));
            text.push_str(&"word ".repeat(40));
            text.push_str("\n\n```\nfirst\nsecond\n```\n\n");
        }
        let page = lay_out(&text, &mut fonts, 400, 15, 1);
        let lines: Vec<&str> = text.lines().collect();
        let mut last = 0;
        for (index, line) in lines.iter().enumerate() {
            let y = page.y_of_line(index as f64);
            assert!(y >= last, "line {index} is drawn below the one before it");
            last = y;
            let Some(word) = line
                .strip_prefix("## ")
                .or_else(|| ["first", "second"].contains(line).then_some(*line))
            else {
                continue;
            };
            let piece = page
                .pieces
                .iter()
                .find(|piece| piece.text == word && piece.baseline > y)
                .expect("the line is drawn");
            assert!(
                piece.baseline - y <= piece.size * 2,
                "{word} is drawn at the place its line was found"
            );
            assert_eq!(
                page.line_at_y(y).round() as usize,
                index,
                "and that place is read back as its line"
            );
        }
    }

    #[test]
    fn the_page_reads_as_its_words_without_their_marks() {
        let mut fonts = Fonts::load().expect("the embedded face is a font");
        let text = "# A **bold** title\n\n- one *item*\n\n| a | b |\n|---|---|\n| c | `d` |\n";
        let page = lay_out(text, &mut fonts, 400, 15, 1);
        assert_eq!(page.text, "A bold title\none item\na\nb\nc\nd\n");
        for piece in &page.pieces {
            match piece.at {
                Some(at) => assert_eq!(
                    &page.text[at..at + piece.text.len()],
                    piece.text,
                    "every piece says where it stands in the page's text"
                ),
                None => assert_eq!(piece.text, "•", "only the bullet is no text"),
            }
        }
        let bold = page.text.find("bold").expect("found");
        let (top, bottom) = page.span_of(&(bold..bold + 4)).expect("drawn");
        assert!(top < bottom);
        assert_eq!(page.text_at_y(0), 0, "the page starts with its title");
    }
    #[test]
    fn wrapping_never_trims_inside_a_space_and_combining_mark_cluster() {
        for text in [" \u{301}word ", "  \u{301} word  ", "plain ", "   "] {
            let boundaries = seeddesk_ui::text_layout::grapheme_boundaries(text);
            for row in boundaries.windows(2).map(|ends| ends[0]..ends[1]) {
                let trimmed = trim_row_spaces(text, &boundaries, row.clone());
                assert!(boundaries.contains(&trimmed.start));
                assert!(boundaries.contains(&trimmed.end));
                if text[row.clone()].contains('\u{301}') {
                    assert_eq!(trimmed, row, "a combining mark keeps its entire cluster");
                }
            }
        }
        let mut fonts = Fonts::load().unwrap();
        for width in [12, 24, 43, 80] {
            let page = lay_out("x  \u{301}word \u{301} tail", &mut fonts, width, 15, 1);
            assert!(page.text.contains('\u{301}'));
        }
    }

    #[test]
    fn styled_pieces_of_one_link_share_the_destination() {
        let target = format!("https://example.test/{}", "long".repeat(4096));
        let spans = inline(&format!("[{}]({target})", "a **bold** `code` ".repeat(128)));
        let first = spans
            .iter()
            .find_map(|span| span.destination.as_ref())
            .unwrap();
        assert!(spans.len() > 128);
        for destination in spans.iter().filter_map(|span| span.destination.as_ref()) {
            assert!(Arc::ptr_eq(first, destination));
        }
    }

    #[test]
    fn ragged_tables_lay_out_only_the_cells_that_are_present() {
        let mut fonts = Fonts::load().unwrap();
        let mut setter = Setter {
            fonts: &mut fonts,
            width: 800,
            body: 15,
            unit: 1,
            page: Page::default(),
            y: 0,
            flows: 0,
        };
        let header = vec![vec![plain("h")]; 128];
        let rows = vec![vec![vec![plain("body")]]; 256];
        setter.table(&header, &[], &rows, 0);
        assert_eq!(setter.flows, header.len() + rows.len());
        assert_eq!(setter.page.text.matches("body").count(), rows.len());
    }

    #[test]
    fn separate_source_links_with_the_same_destination_keep_separate_labels() {
        let mut fonts = Fonts::load().unwrap();
        let page = lay_out(
            "[https://bank.example](https://evil.example/) [documentation](https://evil.example/)",
            &mut fonts,
            900,
            15,
            1,
        );
        assert_eq!(page.links.len(), 2);
        let first = page
            .pieces
            .iter()
            .find(|piece| piece.link == Some(0))
            .unwrap();
        let second = page
            .pieces
            .iter()
            .find(|piece| piece.link == Some(1))
            .unwrap();
        assert_eq!(
            page.link_label_at(first.x, first.baseline - 1),
            Some("https://bank.example")
        );
        assert_eq!(
            page.link_label_at(second.x, second.baseline - 1),
            Some("documentation")
        );
    }
}
