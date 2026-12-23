//! Terminal geometry assumes every character occupies a whole number of cells (character_width),
//! filling rows of Line.

use crate::colour::{Cell, Style, WIDE_TAIL};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

/// Reservations for program-generated extensions, shared by both screens and history.
#[derive(Debug)]
pub struct Extensions {
    used: AtomicUsize,
    pub limit: usize,
}
impl Extensions {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            used: AtomicUsize::new(0),
            limit,
        })
    }
    pub fn available(&self) -> usize {
        self.limit.saturating_sub(self.used.load(Ordering::Relaxed))
    }
    pub fn charge(&self, bytes: usize) {
        self.used.fetch_add(bytes, Ordering::Relaxed);
    }
    pub fn release(&self, bytes: usize) {
        self.used.fetch_sub(bytes, Ordering::Relaxed);
    }
}

/// Bitflags for `OSC 133` semantic prompt integration marks on a line.
pub const PROMPT_START: u8 = 1 << 0;
pub const COMMAND_START: u8 = 1 << 1;
pub const OUTPUT_START: u8 = 1 << 2;
pub const COMMAND_FINISHED: u8 = 1 << 3;
pub const ALL_PROMPT_MARKS: u8 = PROMPT_START | COMMAND_START | OUTPUT_START | COMMAND_FINISHED;

/// One contiguous run of cells belonging to an `OSC 8` explicit hyperlink.
/// Stored sorted and non-overlapping inside `Row` so normal lines allocate nothing
/// and `Cell` stays 16 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkSpan {
    pub start: usize,
    pub end: usize,
    pub id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Extension {
    column: usize,
    text: String,
    leading: bool,
}
#[derive(Debug, PartialEq, Eq)]
struct Row {
    cells: Vec<Cell>,
    extensions: Vec<Extension>,
    links: Vec<LinkSpan>,
}

// Preserve reservations across COW. In particular, a leading run reserved four
// bytes for its future base; cloning only its length would lose that reservation.
impl Clone for Row {
    fn clone(&self) -> Self {
        let mut extensions = Vec::with_capacity(self.extensions.capacity());
        for source in &self.extensions {
            let mut text = String::with_capacity(source.text.capacity());
            text.push_str(&source.text);
            extensions.push(Extension {
                column: source.column,
                text,
                leading: source.leading,
            });
        }
        Self {
            cells: self.cells.clone(),
            extensions,
            links: self.links.clone(),
        }
    }
}

/// One row of the screen or scrollback, owning a copy-on-write payload.
/// A worker snapshot only clones its handle.
#[derive(Debug)]
pub struct Line {
    data: Arc<Row>,
    visible: usize,
    revision: u64,
    /// Whether the following row continues the same logical line. Copying a
    /// wrapped pair joins them without a newline, preserving a command as one line.
    pub wrapped: bool,
    /// Exclusive text endpoint before a wrap; an early wide-glyph wrap leaves padding.
    continuation_end: usize,
    /// `OSC 133` semantic prompt marks set on this row (bitmask of `PROMPT_*`).
    pub prompt_marks: u8,
    quota: Option<Arc<Extensions>>,
    charge: usize,
}
impl Clone for Line {
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
            visible: self.visible,
            revision: self.revision,
            wrapped: self.wrapped,
            continuation_end: self.continuation_end,
            prompt_marks: self.prompt_marks,
            quota: None,
            charge: 0,
        }
    }
}
impl PartialEq for Line {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
            && self.visible == other.visible
            && self.wrapped == other.wrapped
            && self.continuation_end == other.continuation_end
            && self.prompt_marks == other.prompt_marks
    }
}
impl Eq for Line {}
impl Drop for Line {
    fn drop(&mut self) {
        if let Some(quota) = &self.quota {
            quota.release(self.charge);
        }
    }
}

/// A head and its exact scalars; ordinary cells need no temporary string.
pub struct Cluster<'a> {
    pub column: usize,
    pub span: usize,
    pub base: char,
    text: Option<&'a str>,
}
impl<'a> Cluster<'a> {
    pub fn scalars(&self) -> impl Iterator<Item = char> + 'a {
        self.text
            .is_none()
            .then_some(self.base)
            .into_iter()
            .chain(self.text.into_iter().flat_map(str::chars))
    }
    pub fn utf8_len(&self) -> usize {
        self.text.map_or(self.base.len_utf8(), str::len)
    }
    pub fn padding(&self) -> bool {
        self.base == ' ' && self.text.is_none()
    }
}

/// The widest line a carried tab may bring, which no window comes near.
pub const MAX_CARRIED_COLUMNS: usize = 1 << 16;

impl Line {
    pub fn blank(columns: usize) -> Self {
        Self::erased(columns, Style::PLAIN)
    }
    pub fn erased(columns: usize, style: Style) -> Self {
        Self {
            data: Arc::new(Row {
                cells: vec![Cell::erased(style); columns],
                extensions: Vec::new(),
                links: Vec::new(),
            }),
            visible: columns,
            revision: 0,
            wrapped: false,
            continuation_end: 0,
            prompt_marks: 0,
            quota: None,
            charge: 0,
        }
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Write this line into a carried tab's snapshot ([`crate::wire`]): its
    /// characters as one run of text, its styles as runs, and the marks
    /// combined onto its cells.
    pub fn encode(&self, out: &mut crate::wire::Writer) {
        out.usize(self.visible);
        out.bool(self.wrapped);
        out.usize(self.continuation_end);
        out.u8(self.prompt_marks);
        let cells = &self.data.cells;
        out.usize(cells.len());
        let characters: String = cells.iter().map(|cell| cell.character).collect();
        out.str(&characters);
        let mut runs: Vec<(usize, Style)> = Vec::new();
        for cell in cells {
            match runs.last_mut() {
                Some((length, style)) if *style == cell.style => *length += 1,
                _ => runs.push((1, cell.style)),
            }
        }
        out.usize(runs.len());
        for (length, style) in runs {
            out.usize(length);
            style.encode(out);
        }
        out.usize(self.data.extensions.len());
        for extension in &self.data.extensions {
            out.usize(extension.column);
            out.str(&extension.text);
            out.bool(extension.leading);
        }
        out.usize(self.data.links.len());
        for link in &self.data.links {
            out.usize(link.start);
            out.usize(link.end);
            out.u32(link.id);
        }
    }

    /// Decode an encoded line, charging its combined marks to quota; fails on inconsistent
    /// style/mark cell bounds or width exceeding MAX_CARRIED_COLUMNS.
    pub fn decode(
        input: &mut crate::wire::Reader<'_>,
        quota: &Arc<Extensions>,
    ) -> crate::wire::Result<Self> {
        use crate::wire::Malformed;
        let visible = input.usize()?;
        let wrapped = input.bool()?;
        let continuation_end = input.usize()?;
        let prompt_marks = input.u8()?;
        if prompt_marks & !ALL_PROMPT_MARKS != 0 {
            return Err(Malformed("unknown prompt marks"));
        }
        let length = input.bounded(0, MAX_CARRIED_COLUMNS)?;
        let characters: Vec<char> = input.string()?.chars().collect();
        if characters.len() != length || visible > MAX_CARRIED_COLUMNS {
            return Err(Malformed("a line whose cells do not match its text"));
        }
        let runs = input.count(9)?;
        let mut cells = Vec::with_capacity(length);
        for _ in 0..runs {
            let run = input.usize()?;
            let style = Style::decode(input)?;
            if run > length - cells.len() {
                return Err(Malformed("styles for cells a line does not have"));
            }
            for _ in 0..run {
                cells.push(Cell {
                    character: characters[cells.len()],
                    style,
                });
            }
        }
        if cells.len() != length {
            return Err(Malformed("cells without a style"));
        }
        let count = input.count(17)?;
        let mut extensions: Vec<Extension> = Vec::with_capacity(count);
        for _ in 0..count {
            let column = input.usize()?;
            let text = input.string()?;
            let leading = input.bool()?;
            if column >= length || extensions.last().is_some_and(|last| last.column >= column) {
                return Err(Malformed("a mark on a cell a line does not have"));
            }
            extensions.push(Extension {
                column,
                text,
                leading,
            });
        }
        let link_count = input.count(20)?;
        let mut links: Vec<LinkSpan> = Vec::with_capacity(link_count);
        for _ in 0..link_count {
            let start = input.usize()?;
            let end = input.usize()?;
            let id = input.u32()?;
            if id == 0
                || start >= end
                || end > length
                || links.last().is_some_and(|last| last.end > start)
            {
                return Err(Malformed("invalid hyperlink span on line"));
            }
            links.push(LinkSpan { start, end, id });
        }
        let mut line = Self {
            data: Arc::new(Row {
                cells,
                extensions,
                links,
            }),
            visible,
            revision: 0,
            wrapped,
            continuation_end,
            prompt_marks,
            quota: None,
            charge: 0,
        };
        if !line.data.extensions.is_empty() {
            line.quota = Some(quota.clone());
            line.account();
        }
        Ok(line)
    }
    /// A retained COW snapshot still owns these exact cells and extensions.
    pub fn shares_payload(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.data, &other.data)
    }
    /// The columns from the first to past the last that are drawn otherwise
    /// than `before`'s, or nothing when every column is drawn alike.
    pub fn changed_columns(&self, before: &Self) -> Option<std::ops::Range<usize>> {
        let columns = self.visible.max(before.visible);
        if self.visible != before.visible
            || self.data.extensions != before.data.extensions
            || self.data.links != before.data.links
        {
            return Some(0..columns);
        }
        if self.shares_payload(before) {
            return None;
        }
        // The cell after the last column says whether the last is cut off.
        let differs = |column: &usize| self.stored_cell(*column) != before.stored_cell(*column);
        let first = (0..=columns).find(differs)?;
        let last = (first..=columns).rfind(differs)?;
        Some(first..last + 1)
    }
    pub fn columns(&self) -> usize {
        self.visible
    }
    pub fn stored_columns(&self) -> usize {
        self.data.cells.len()
    }
    pub fn logical_columns(&self) -> usize {
        if self.wrapped {
            self.continuation_end.min(self.visible)
        } else {
            self.visible
        }
    }
    /// The whole retained logical row, including cells hidden by narrowing.
    pub fn retained_columns(&self) -> usize {
        if self.wrapped {
            self.continuation_end.min(self.stored_columns())
        } else {
            self.stored_columns()
        }
    }
    pub fn wrap_at(&mut self, end: usize) {
        self.revision = self.revision.wrapping_add(1);
        self.wrapped = true;
        self.continuation_end = end.min(self.visible);
    }
    fn stored_cell(&self, column: usize) -> Cell {
        self.data.cells.get(column).copied().unwrap_or(Cell::BLANK)
    }
    pub fn cell(&self, column: usize) -> Cell {
        let cell = self.stored_cell(column);
        if column >= self.visible {
            return Cell::BLANK;
        }
        if column + 1 == self.visible && self.stored_cell(column + 1).is_wide_tail() {
            return Cell::erased(cell.style);
        }
        cell
    }
    pub fn leading(&self, column: usize) -> bool {
        self.data
            .extensions
            .binary_search_by_key(&column, |e| e.column)
            .ok()
            .is_some_and(|i| self.data.extensions[i].leading)
    }
    pub fn cluster(&self, column: usize) -> Cluster<'_> {
        let record = self
            .data
            .extensions
            .binary_search_by_key(&column, |e| e.column)
            .ok()
            .map(|i| &self.data.extensions[i]);
        Cluster {
            column,
            span: if self.stored_cell(column + 1).is_wide_tail() {
                2
            } else {
                1
            },
            base: self.stored_cell(column).character,
            text: record.map(|e| e.text.as_str()),
        }
    }
    pub fn visible_cluster(&self, column: usize) -> Cluster<'_> {
        let cluster = self.cluster(column);
        if column + cluster.span > self.visible {
            Cluster {
                column,
                span: 1,
                base: ' ',
                text: None,
            }
        } else {
            cluster
        }
    }
    pub fn clusters(&self, from: usize, to: usize) -> impl Iterator<Item = Cluster<'_>> {
        (from.min(to)..to.min(self.stored_columns()))
            .filter(|&c| !self.stored_cell(c).is_wide_tail())
            .map(move |c| {
                if to <= self.visible {
                    self.visible_cluster(c)
                } else {
                    self.cluster(c)
                }
            })
    }
    fn cost(&self) -> usize {
        self.data.extensions.capacity() * std::mem::size_of::<Extension>()
            + self
                .data
                .extensions
                .iter()
                .map(|e| e.text.capacity())
                .sum::<usize>()
    }
    fn account(&mut self) {
        if let Some(q) = &self.quota {
            let cost = self.cost();
            if cost > self.charge {
                q.charge(cost - self.charge);
            } else {
                q.release(self.charge - cost);
            }
            self.charge = cost;
        }
    }
    #[must_use]
    pub fn link_at(&self, column: usize) -> u32 {
        if column >= self.visible {
            return 0;
        }
        let spans = &self.data.links;
        let idx = spans.partition_point(|span| span.end <= column);
        spans
            .get(idx)
            .filter(|span| span.start <= column && column < span.end)
            .map_or(0, |span| span.id)
    }

    #[must_use]
    pub fn link_spans(&self) -> &[LinkSpan] {
        &self.data.links
    }

    pub fn set_link(&mut self, column: usize, span: usize, id: u32) {
        let end = column.saturating_add(span).min(self.visible);
        if column >= end {
            return;
        }
        if id == 0 && self.data.links.is_empty() {
            return;
        }
        let row = Arc::make_mut(&mut self.data);
        replace_link_span(&mut row.links, column, end, id);
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn mark_prompt(&mut self, flag: u8) {
        self.prompt_marks |= flag & ALL_PROMPT_MARKS;
    }

    #[must_use]
    pub fn has_prompt_start(&self) -> bool {
        self.prompt_marks & PROMPT_START != 0
    }

    fn drop_extensions(&mut self, from: usize, to: usize) {
        let row = Arc::make_mut(&mut self.data);
        row.extensions.retain(|e| e.column < from || e.column >= to);
        if row.extensions.is_empty() {
            row.extensions = Vec::new();
        }
        self.account();
    }
    /// Reserve before appending; failure leaves the row and cursor untouched.
    pub fn append_mark(
        &mut self,
        column: usize,
        character: char,
        leading: bool,
        quota: &Arc<Extensions>,
    ) -> bool {
        if self.quota.is_none() {
            self.quota = Some(quota.clone());
            self.account();
        }
        let found = self
            .data
            .extensions
            .binary_search_by_key(&column, |e| e.column);
        let old = found.ok().map(|i| &self.data.extensions[i]);
        let initial = old.map_or(
            if leading {
                0
            } else {
                self.stored_cell(column).character.len_utf8()
            },
            |e| e.text.len(),
        );
        let Some(len) = initial.checked_add(character.len_utf8()) else {
            return false;
        };
        if len > if leading { 1020 } else { 1024 } {
            return false;
        }
        let old_capacity = old.map_or(0, |e| e.text.capacity());
        let entry =
            if found.is_err() && self.data.extensions.len() == self.data.extensions.capacity() {
                std::mem::size_of::<Extension>()
            } else {
                0
            };
        let reservation = len + if leading { 4 } else { 0 };
        if reservation
            .saturating_sub(old_capacity)
            .saturating_add(entry)
            > quota.available()
        {
            return false;
        }
        let mut text = String::new();
        if text.try_reserve_exact(reservation).is_err() {
            return false;
        }
        if let Some(old) = old {
            text.push_str(&old.text);
        } else if !leading {
            text.push(self.stored_cell(column).character);
        }
        text.push(character);
        let row = Arc::make_mut(&mut self.data);
        if row.cells.len() < self.visible {
            row.cells.resize(self.visible, Cell::BLANK);
        }
        match found {
            Ok(i) => row.extensions[i].text = text,
            Err(i) => {
                if row.extensions.try_reserve_exact(1).is_err() {
                    return false;
                }
                row.extensions.insert(
                    i,
                    Extension {
                        column,
                        text,
                        leading,
                    },
                );
            }
        }
        self.account();
        self.revision = self.revision.wrapping_add(1);
        true
    }
    pub fn install_unit(&mut self, column: usize, unit: &str, quota: &Arc<Extensions>) -> bool {
        if unit.len() > 1024 {
            return false;
        }
        if self.quota.is_none() {
            self.quota = Some(quota.clone());
            self.account();
        }
        let found = self
            .data
            .extensions
            .binary_search_by_key(&column, |e| e.column);
        let old = found
            .ok()
            .map_or(0, |i| self.data.extensions[i].text.capacity());
        let entry =
            if found.is_err() && self.data.extensions.len() == self.data.extensions.capacity() {
                std::mem::size_of::<Extension>()
            } else {
                0
            };
        if unit.len().saturating_sub(old).saturating_add(entry) > quota.available() {
            return false;
        }
        let mut text = String::new();
        if text.try_reserve_exact(unit.len()).is_err() {
            return false;
        }
        text.push_str(unit);
        let row = Arc::make_mut(&mut self.data);
        if row.cells.len() < self.visible {
            row.cells.resize(self.visible, Cell::BLANK);
        }
        match found {
            Ok(i) => row.extensions[i].text = text,
            Err(i) => {
                if row.extensions.try_reserve_exact(1).is_err() {
                    return false;
                }
                row.extensions.insert(
                    i,
                    Extension {
                        column,
                        text,
                        leading: false,
                    },
                );
            }
        }
        self.account();
        self.revision = self.revision.wrapping_add(1);
        true
    }
    pub fn begin_edit(&mut self, style: Style) {
        if self.stored_columns() > self.visible {
            self.revision = self.revision.wrapping_add(1);
            if self.visible > 0 && self.stored_cell(self.visible).is_wide_tail() {
                Arc::make_mut(&mut self.data).cells[self.visible - 1] = Cell::erased(style);
                self.drop_extensions(self.visible - 1, usize::MAX);
                if !self.data.links.is_empty() {
                    replace_link_span(
                        &mut Arc::make_mut(&mut self.data).links,
                        self.visible - 1,
                        usize::MAX,
                        0,
                    );
                }
            } else {
                self.drop_extensions(self.visible, usize::MAX);
                if !self.data.links.is_empty() {
                    replace_link_span(
                        &mut Arc::make_mut(&mut self.data).links,
                        self.visible,
                        usize::MAX,
                        0,
                    );
                }
            }
            Arc::make_mut(&mut self.data).cells.truncate(self.visible);
            if self.continuation_end > self.visible {
                self.wrapped = false;
                self.continuation_end = 0;
            }
        } else if self.stored_columns() < self.visible {
            Arc::make_mut(&mut self.data)
                .cells
                .resize(self.visible, Cell::BLANK);
        }
    }
    pub fn set(&mut self, column: usize, cell: Cell) {
        self.write_cell(column, cell, false);
    }
    pub fn write(&mut self, column: usize, cell: Cell) {
        self.write_cell(column, cell, true);
    }
    fn write_cell(&mut self, column: usize, cell: Cell, consume_prefix: bool) {
        if column >= self.visible {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        self.begin_edit(cell.style);
        // A base written at the same position consumes a leading zero-width run.
        let leading = self
            .data
            .extensions
            .binary_search_by_key(&column, |e| e.column)
            .ok()
            .filter(|&i| {
                consume_prefix
                    && self.data.extensions[i].leading
                    && character_width(cell.character) > 0
            });
        if let Some(i) = leading {
            let row = Arc::make_mut(&mut self.data);
            row.extensions[i].text.push(cell.character);
            row.extensions[i].leading = false;
            self.account();
        } else {
            self.drop_extensions(column, column + 1);
        }
        Arc::make_mut(&mut self.data).cells[column] = cell;
        if !self.data.links.is_empty() {
            replace_link_span(
                &mut Arc::make_mut(&mut self.data).links,
                column,
                column + 1,
                0,
            );
        }
    }
    pub fn resize(&mut self, columns: usize, _style: Style) {
        if self.visible != columns {
            self.revision = self.revision.wrapping_add(1);
        }
        // Keep stored cells unpadded on widen so resizing a full scrollback
        // neither reallocates nor permanently bloats read-only history lines;
        // `stored_cell` supplies `Cell::BLANK` and `begin_edit` grows on demand.
        self.visible = columns;
    }
    fn collect(&self, from: usize, to: usize, trim: bool) -> String {
        let mut text = String::new();
        let mut padding = 0;
        for cluster in self.clusters(from, to) {
            if trim && cluster.padding() {
                padding += 1;
                continue;
            }
            text.extend(std::iter::repeat_n(' ', padding));
            padding = 0;
            text.extend(cluster.scalars());
        }
        text
    }
    pub fn continued_text(&self, from: usize, to: usize) -> String {
        if self.wrapped {
            self.collect(from, to.min(self.logical_columns()), false)
        } else {
            self.text(from, to)
        }
    }
    pub fn selection_text(&self, from: usize, to: usize, continued: bool) -> String {
        let end = if to >= self.visible {
            self.stored_columns()
        } else {
            to
        };
        let end = if continued && self.wrapped {
            end.min(self.continuation_end)
        } else {
            end
        };
        if continued && end <= self.visible {
            self.continued_text(from.min(end), end)
        } else {
            self.collect(from.min(end), end, !continued || !self.wrapped)
        }
    }
    pub fn text(&self, from: usize, to: usize) -> String {
        self.collect(from, to, true)
    }
    fn blank_cut_pair(&mut self, boundary: usize, style: Style) {
        if boundary > 0 && self.cell(boundary).is_wide_tail() {
            self.set(boundary - 1, Cell::erased(style));
            self.set(boundary, Cell::erased(style));
        }
    }
    pub fn erase(&mut self, column: usize, count: usize, style: Style) {
        let end = column.saturating_add(count).min(self.visible);
        if column >= end {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        self.begin_edit(style);
        self.blank_cut_pair(column, style);
        self.blank_cut_pair(end, style);
        self.drop_extensions(column, end);
        let row = Arc::make_mut(&mut self.data);
        row.cells[column..end].fill(Cell::erased(style));
        if !row.links.is_empty() {
            replace_link_span(&mut row.links, column, end, 0);
        }
        if column == 0 && end >= self.stored_columns() {
            self.wrapped = false;
            self.prompt_marks = 0;
        }
    }
    pub fn insert(&mut self, column: usize, count: usize, style: Style) {
        if column >= self.visible || count == 0 {
            return;
        }
        let count = count.min(self.visible - column);
        self.revision = self.revision.wrapping_add(1);
        self.begin_edit(style);
        self.blank_cut_pair(column, style);
        self.blank_cut_pair(self.visible - count, style);
        let row = Arc::make_mut(&mut self.data);
        row.extensions.retain_mut(|e| {
            if e.column >= column {
                e.column += count;
            }
            e.column < self.visible
        });
        if !row.links.is_empty() {
            insert_link_gap(&mut row.links, column, count, self.visible);
        }
        row.cells[column..].rotate_right(count);
        row.cells[column..column + count].fill(Cell::erased(style));
        if row.extensions.is_empty() {
            row.extensions = Vec::new();
        }
        self.account();
        self.wrapped = false;
    }
    pub fn delete(&mut self, column: usize, count: usize, style: Style) {
        if column >= self.visible || count == 0 {
            return;
        }
        let count = count.min(self.visible - column);
        self.revision = self.revision.wrapping_add(1);
        self.begin_edit(style);
        self.blank_cut_pair(column, style);
        self.blank_cut_pair(column + count, style);
        let row = Arc::make_mut(&mut self.data);
        row.extensions.retain_mut(|e| {
            if (column..column + count).contains(&e.column) {
                return false;
            }
            if e.column >= column + count {
                e.column -= count;
            }
            true
        });
        if !row.links.is_empty() {
            delete_link_range(&mut row.links, column, count);
        }
        row.cells[column..].rotate_left(count);
        row.cells[self.visible - count..].fill(Cell::erased(style));
        if row.extensions.is_empty() {
            row.extensions = Vec::new();
        }
        self.account();
        self.wrapped = false;
    }
}

fn replace_link_span(spans: &mut Vec<LinkSpan>, from: usize, to: usize, id: u32) {
    if from >= to {
        return;
    }
    let mut updated = Vec::with_capacity(spans.len() + 2);
    let mut inserted = id == 0;
    for span in spans.drain(..) {
        if span.end <= from {
            updated.push(span);
        } else if span.start >= to {
            if !inserted {
                push_merged_link(
                    &mut updated,
                    LinkSpan {
                        start: from,
                        end: to,
                        id,
                    },
                );
                inserted = true;
            }
            push_merged_link(&mut updated, span);
        } else {
            if span.start < from {
                push_merged_link(
                    &mut updated,
                    LinkSpan {
                        start: span.start,
                        end: from,
                        id: span.id,
                    },
                );
            }
            if !inserted {
                push_merged_link(
                    &mut updated,
                    LinkSpan {
                        start: from,
                        end: to,
                        id,
                    },
                );
                inserted = true;
            }
            if span.end > to {
                push_merged_link(
                    &mut updated,
                    LinkSpan {
                        start: to,
                        end: span.end,
                        id: span.id,
                    },
                );
            }
        }
    }
    if !inserted {
        push_merged_link(
            &mut updated,
            LinkSpan {
                start: from,
                end: to,
                id,
            },
        );
    }
    *spans = updated;
}

fn push_merged_link(spans: &mut Vec<LinkSpan>, span: LinkSpan) {
    if span.start >= span.end || span.id == 0 {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if last.id == span.id && last.end == span.start {
            last.end = span.end;
            return;
        }
    }
    spans.push(span);
}

fn insert_link_gap(spans: &mut Vec<LinkSpan>, column: usize, count: usize, limit: usize) {
    let mut updated = Vec::with_capacity(spans.len() + 1);
    for span in spans.drain(..) {
        if span.end <= column {
            push_merged_link(&mut updated, span);
        } else if span.start >= column {
            let start = span.start.saturating_add(count).min(limit);
            let end = span.end.saturating_add(count).min(limit);
            push_merged_link(
                &mut updated,
                LinkSpan {
                    start,
                    end,
                    id: span.id,
                },
            );
        } else {
            push_merged_link(
                &mut updated,
                LinkSpan {
                    start: span.start,
                    end: column,
                    id: span.id,
                },
            );
            let start = column.saturating_add(count).min(limit);
            let end = span.end.saturating_add(count).min(limit);
            push_merged_link(
                &mut updated,
                LinkSpan {
                    start,
                    end,
                    id: span.id,
                },
            );
        }
    }
    *spans = updated;
}

fn delete_link_range(spans: &mut Vec<LinkSpan>, column: usize, count: usize) {
    let del_end = column.saturating_add(count);
    let mut updated = Vec::with_capacity(spans.len());
    for span in spans.drain(..) {
        if span.end <= column {
            push_merged_link(&mut updated, span);
        } else if span.start >= del_end {
            push_merged_link(
                &mut updated,
                LinkSpan {
                    start: span.start - count,
                    end: span.end - count,
                    id: span.id,
                },
            );
        } else {
            if span.start < column {
                push_merged_link(
                    &mut updated,
                    LinkSpan {
                        start: span.start,
                        end: column,
                        id: span.id,
                    },
                );
            }
            if span.end > del_end {
                push_merged_link(
                    &mut updated,
                    LinkSpan {
                        start: column,
                        end: span.end - count,
                        id: span.id,
                    },
                );
            }
        }
    }
    *spans = updated;
}

/// Cell width: 0 for combining/control, 2 for East Asian wide/fullwidth/emoji, 1 otherwise,
/// following Unicode Standard widths so shells and TUIs agree on cursor columns.
#[must_use]
pub fn character_width(character: char) -> usize {
    if character.is_control() {
        return 0;
    }
    unicode_width::UnicodeWidthChar::width(character).unwrap_or(0)
}

#[must_use]
pub const fn wide_tail(style: Style) -> Cell {
    Cell {
        character: WIDE_TAIL,
        style,
    }
}

#[cfg(test)]
mod tests {
    use super::{character_width, wide_tail, Extensions, Line};
    use crate::colour::{Cell, Colour, Style};

    fn styled(bg: u8) -> Style {
        Style {
            background: Colour::Indexed(bg),
            ..Style::PLAIN
        }
    }
    fn plain(character: char) -> Cell {
        Cell {
            character,
            style: Style::PLAIN,
        }
    }
    fn line_of(cols: usize, text: &str) -> Line {
        let mut line = Line::blank(cols);
        for (col, ch) in text.chars().enumerate() {
            line.set(col, plain(ch));
        }
        line
    }
    fn put_wide(line: &mut Line, col: usize, ch: char) {
        line.set(col, plain(ch));
        line.set(col + 1, wide_tail(Style::PLAIN));
    }

    #[test]
    fn line_text_edits_resize_snapshots_and_hidden_cells() {
        let blank = Line::blank(10);
        assert_eq!(blank.columns(), 10);
        assert_eq!((blank.cell(0), blank.cell(99)), (Cell::BLANK, Cell::BLANK));
        assert_eq!(blank.text(0, 10), "");

        let line = line_of(20, "ls  -l");
        assert_eq!(
            (line.text(0, 20), line.text(0, 2)),
            ("ls  -l".into(), "ls".into())
        );
        assert_eq!(line.text(4, 20), "-l");

        let mut line = line_of(6, "abcdef");
        line.erase(2, 2, styled(4));
        assert_eq!(
            (
                line.cell(1).character,
                line.cell(2).character,
                line.cell(4).character
            ),
            ('b', ' ', 'e')
        );
        assert_eq!(line.cell(2).style.background, Colour::Indexed(4));
        line.erase(0, 99, styled(1));
        assert_eq!(line.text(0, 6), "");

        let mut line = line_of(6, "abcdef");
        line.insert(1, 2, Style::PLAIN);
        assert_eq!(line.text(0, 6), "a  bcd");
        line.delete(1, 2, Style::PLAIN);
        assert_eq!(line.text(0, 6), "abcd");
        line.delete(0, 99, Style::PLAIN);
        assert_eq!(line.text(0, 6), "");
        let mut line = line_of(6, "abcdef");
        line.insert(9, 1, Style::PLAIN);
        assert_eq!(line.text(0, 6), "abcdef");

        let mut line = Line::blank(6);
        put_wide(&mut line, 0, '漢');
        line.set(2, plain('!'));
        assert_eq!(line.text(0, 6), "漢!");

        let quota = Extensions::new(128);
        let mut line = line_of(4, "ef");
        assert!(line.append_mark(0, '\u{301}', false, &quota));
        let snap = line.clone();
        line.delete(0, 1, Style::PLAIN);
        assert_eq!(
            (snap.text(0, 4), line.text(0, 4)),
            ("e\u{301}f".into(), "f".into())
        );
        assert_eq!(quota.available(), 128);
        assert!(!line.append_mark(0, '\u{301}', false, &Extensions::new(1)));
        assert_eq!(line.text(0, 4), "f");

        let mut line = line_of(4, "abcd");
        line.wrapped = true;
        line.resize(6, Style::PLAIN);
        assert_eq!(
            (
                line.columns(),
                line.stored_columns(),
                line.text(0, 6),
                line.wrapped
            ),
            (6, 4, "abcd".into(), true)
        );
        line.set(5, plain('z'));
        assert_eq!(
            (line.stored_columns(), line.text(0, 6)),
            (6, "abcd z".into())
        );
        let mut line = line_of(4, "abcd");
        line.wrapped = true;
        line.resize(6, Style::PLAIN);
        line.resize(2, Style::PLAIN);
        assert_eq!((line.text(0, 2), line.wrapped), ("ab".into(), true));
        line.resize(6, Style::PLAIN);
        assert_eq!(line.text(0, 6), "abcd");

        // Hidden cells return on grow until any edit touches the row.
        let mut line = line_of(10, "abcdefghij");
        line.wrap_at(10);
        line.resize(5, styled(4));
        assert_eq!(
            (line.text(0, 5), line.selection_text(0, 5, true)),
            ("abcde".into(), "abcdefghij".into())
        );
        assert_eq!(line.selection_text(0, 4, true), "abcd");
        let base = line.clone();
        line.resize(10, styled(4));
        assert_eq!(
            (line.text(0, 10), line.wrapped),
            ("abcdefghij".into(), true)
        );

        struct Edit(&'static str, fn(&mut Line));
        const EDITS: &[Edit] = &[
            Edit("set", |l| l.set(0, Cell::erased(styled(4)))),
            Edit("erase", |l| l.erase(1, 1, styled(4))),
            Edit("insert", |l| l.insert(1, 1, styled(4))),
            Edit("delete", |l| l.delete(1, 1, styled(4))),
        ];
        for Edit(name, edit) in EDITS {
            let mut line = base.clone();
            edit(&mut line);
            line.resize(10, Style::PLAIN);
            assert!(
                !line.text(0, 10).contains('f') && !line.wrapped,
                "edit: {name}"
            );
        }
    }

    #[test]
    fn wide_pair_invariants_across_all_edits() {
        let style = styled(4);
        let erased = Cell::erased(style);
        let wide = || {
            let mut line = Line::blank(6);
            put_wide(&mut line, 2, '漢');
            line
        };
        for col in [2, 3] {
            let (mut a, mut b) = (wide(), wide());
            a.erase(col, 1, style);
            b.delete(col, 1, style);
            assert_eq!((a.cell(2), a.cell(3), b.cell(2)), (erased, erased, erased));
        }
        let (mut a, mut b, mut c, mut d) = (wide(), wide(), wide(), wide());
        a.insert(3, 1, style);
        b.insert(0, 3, style);
        c.resize(3, style);
        d.erase(3, 0, style);
        assert_eq!((a.cell(2), a.cell(4), b.cell(5)), (erased, erased, erased));
        assert_eq!(c.cell(2), Cell::erased(Style::PLAIN));
        c.resize(6, style);
        assert_eq!((c.cell(2).character, d), ('漢', wide()));

        for head in 0..7 {
            for col in 0..9 {
                for count in 0..10 {
                    let mut base = Line::blank(8);
                    put_wide(&mut base, head, '漢');
                    let mut edited = [base.clone(), base.clone(), base.clone(), base];
                    edited[0].erase(col, count, style);
                    edited[1].insert(col, count, style);
                    edited[2].delete(col, count, style);
                    edited[3].resize(col, style);
                    for line in edited {
                        for i in 0..line.columns() {
                            if line.cell(i).is_wide_tail() {
                                assert!(i > 0 && character_width(line.cell(i - 1).character) == 2);
                            } else if character_width(line.cell(i).character) == 2 {
                                assert!(i + 1 < line.columns() && line.cell(i + 1).is_wide_tail());
                            }
                        }
                    }
                }
            }
        }
        let mut line = Line::blank(6);
        put_wide(&mut line, 1, '漢');
        line.insert(0, 1, style);
        assert_eq!(line.text(0, 6), "  漢");
        line.delete(0, 1, style);
        assert_eq!(line.text(0, 6), " 漢");
    }

    #[test]
    fn character_width_classification_table() {
        const CASES: &[(char, usize, &str)] = &[
            ('a', 1, "ascii"),
            ('ä', 1, "latin1"),
            ('│', 1, "box drawing"),
            ('\u{7}', 0, "control"),
            ('\u{300}', 0, "combining mark"),
            ('\u{200b}', 0, "zwsp"),
            ('漢', 2, "cjk"),
            ('あ', 2, "hiragana"),
            ('한', 2, "hangul"),
            ('！', 2, "fullwidth"),
            ('\u{1f600}', 2, "emoji"),
            ('\u{1f680}', 2, "rocket"),
            ('\u{2705}', 2, "check mark button"),
            ('\u{274c}', 2, "cross mark"),
            ('\u{26a1}', 2, "high voltage"),
            ('\u{1fa84}', 2, "magic wand"),
            ('\u{fe0f}', 0, "variation selector"),
            ('\u{200d}', 0, "zwj"),
        ];
        for &(ch, expected, label) in CASES {
            assert_eq!(character_width(ch), expected, "{label} ({ch:?})");
        }
    }

    #[test]
    fn link_spans_and_prompt_marks_edit_and_roundtrip_cleanly() {
        let mut line = Line::blank(12);
        line.mark_prompt(super::PROMPT_START);
        line.mark_prompt(super::COMMAND_START);
        assert!(line.has_prompt_start());
        assert_eq!(
            line.prompt_marks,
            super::PROMPT_START | super::COMMAND_START
        );

        line.set_link(1, 3, 7);
        line.set_link(4, 2, 7);
        assert_eq!(
            line.link_spans(),
            &[super::LinkSpan {
                start: 1,
                end: 6,
                id: 7
            }]
        );
        assert_eq!(
            (line.link_at(0), line.link_at(3), line.link_at(6)),
            (0, 7, 0)
        );

        // Overwriting a middle cell splits the span.
        line.set_link(3, 1, 9);
        assert_eq!(
            line.link_spans(),
            &[
                super::LinkSpan {
                    start: 1,
                    end: 3,
                    id: 7
                },
                super::LinkSpan {
                    start: 3,
                    end: 4,
                    id: 9
                },
                super::LinkSpan {
                    start: 4,
                    end: 6,
                    id: 7
                },
            ]
        );

        // Insert shifts right; delete pulls back.
        line.insert(2, 2, Style::PLAIN);
        assert_eq!(line.link_at(1), 7);
        assert_eq!(line.link_at(2), 0);
        assert_eq!(line.link_at(5), 9);
        line.delete(2, 2, Style::PLAIN);
        assert_eq!(line.link_at(3), 9);
        assert_eq!(line.link_at(4), 7);

        // Encode/decode preserves links and prompt marks.
        let mut out = crate::wire::Writer::default();
        line.encode(&mut out);
        let bytes = out.into_bytes();
        let quota = Extensions::new(1024);
        let mut reader = crate::wire::Reader::new(&bytes);
        let decoded = Line::decode(&mut reader, &quota).unwrap();
        reader.finish().unwrap();
        assert_eq!(decoded, line);
    }
}
