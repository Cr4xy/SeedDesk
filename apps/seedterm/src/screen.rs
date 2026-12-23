//! Escape-sequence semantics (grid, cursor, modes, scrollback) kept free of compositor, PTY, and
//! font dependencies so terminal rules are unit-tested directly.

use seeddesk_app_drawing::widget_source;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::colour::{Attributes, Cell, Colour, Style};
use crate::grid::{
    character_width, wide_tail, Extensions, Line, COMMAND_FINISHED, COMMAND_START, OUTPUT_START,
    PROMPT_START,
};
use crate::parser::{Handler, OscTerminator, Parameters, Parser};

/// Kitty keyboard protocol Level 1: disambiguate Escape, modified Enter/Tab/Backspace,
/// and Ctrl/Alt/Super chords via `CSI u`.
pub const KITTY_DISAMBIGUATE: u8 = 1 << 0;
const MAX_KITTY_STACK: usize = 16;

/// Bounded count of live interned `OSC 8` hyperlinks per screen so hostile output cannot grow
/// memory without bound.
const MAX_SCREEN_LINKS: usize = 4096;
const MAX_OSC8_URI_CHARS: usize = 2048;
const MAX_OSC8_ID_CHARS: usize = 256;
const MAX_OSC7_BYTES: usize = 4096;

/// One interned `OSC 8` hyperlink destination owned by `Screen`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkTarget {
    pub uri: String,
    pub id: Option<String>,
}

/// How many lines of scrollback are kept. Beyond this the oldest line is
/// dropped, because a window that never forgets is a window that eventually
/// takes the machine's memory.
pub const SCROLLBACK_LIMIT: usize = 10_000;
fn next_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The most bytes of answers held for the program while it is not reading. A
/// program that asks for the cursor position a million times and reads none of
/// the replies must not grow this window without bound.
const MAX_REPLY_BYTES: usize = 64 * 1024;

/// The shape the cursor is drawn as, which `DECSCUSR` chooses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseTracking {
    /// The program is not watching; the pointer belongs to the window, and
    /// dragging selects text.
    #[default]
    Off,
    /// Presses and releases only.
    Buttons,
    /// Presses, releases, and motion while a button is held.
    Drag,
    /// Every motion, held or not.
    Motion,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseEncoding {
    /// The original encoding, one byte per field, which cannot name a column
    /// past 223.
    #[default]
    Legacy,
    /// The unambiguous decimal form every current program asks for.
    Sgr,
}

/// Which alphabet a byte in the ASCII range stands for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Charset {
    #[default]
    Ascii,
    /// DEC's line-drawing set, which is how every curses program before
    /// Unicode drew a box, and how many still do.
    Graphics,
}

#[derive(Clone, Copy, Debug)]
pub struct Modes {
    /// `DECAWM`: a character written in the last column moves to the next row
    /// instead of overwriting.
    pub wrap: bool,
    /// `DECOM`: row 1 is the top of the scrolling region rather than of the
    /// screen.
    pub origin: bool,
    /// `IRM`: a written character pushes the rest of the line right.
    pub insert: bool,
    /// `LNM`: a line feed also returns the carriage.
    pub newline: bool,
    /// `DECTCEM`: whether the cursor is drawn at all.
    pub cursor_visible: bool,
    pub cursor_blinks: bool,
    pub cursor_shape: CursorShape,
    /// `DECCKM`: the arrow keys send `SS3` rather than `CSI`.
    pub application_cursor: bool,
    pub application_keypad: bool,
    /// `DECSCNM`: the whole screen is drawn the other way round.
    pub reverse_video: bool,
    /// Pasted text is wrapped in markers, so a program can tell a paste from
    /// typing and refuse to run it.
    pub bracketed_paste: bool,
    /// Tracked as separate flags so disabling one mode leaves any other enabled mode active.
    pub mouse_buttons: bool,
    pub mouse_drag: bool,
    pub mouse_motion: bool,
    pub mouse_encoding: MouseEncoding,
    pub focus_events: bool,
    pub alternate: bool,
    /// `DEC 2026`: buffer repaints until the program finishes an atomic frame update.
    pub synchronized_output: bool,
    /// Active top-of-stack Kitty keyboard flags for the current screen.
    pub kitty_keyboard: u8,
    /// Xterm `modifyOtherKeys` level (`0`, `1`, or `2`).
    pub modify_other_keys: u8,
}

impl Modes {
    /// How much of the mouse the program is watching, which is the most
    /// detailed of the modes it switched on.
    #[must_use]
    pub const fn mouse(&self) -> MouseTracking {
        if self.mouse_motion {
            MouseTracking::Motion
        } else if self.mouse_drag {
            MouseTracking::Drag
        } else if self.mouse_buttons {
            MouseTracking::Buttons
        } else {
            MouseTracking::Off
        }
    }
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            wrap: true,
            origin: false,
            insert: false,
            newline: false,
            cursor_visible: true,
            cursor_blinks: true,
            cursor_shape: CursorShape::Block,
            application_cursor: false,
            application_keypad: false,
            reverse_video: false,
            bracketed_paste: false,
            mouse_buttons: false,
            mouse_drag: false,
            mouse_motion: false,
            mouse_encoding: MouseEncoding::Legacy,
            focus_events: false,
            alternate: false,
            synchronized_output: false,
            kitty_keyboard: 0,
            modify_other_keys: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Cursor {
    row: usize,
    column: usize,
    style: Style,
    charsets: [Charset; 2],
    active: usize,
    /// Set once a character has filled the last column. The move to the next
    /// row happens when the *next* character arrives, which is what lets a
    /// program write the bottom-right cell without scrolling the screen.
    pending_wrap: bool,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            row: 0,
            column: 0,
            style: Style::PLAIN,
            charsets: [Charset::Ascii; 2],
            active: 0,
            pending_wrap: false,
        }
    }
}

/// Hidden primary geometry is needed even by modes that do not restore its cursor.
struct StoredScreen {
    lines: Vec<Line>,
    cursor: Cursor,
    cursor_saved: bool,
}

#[derive(Default)]
struct RowTransform {
    removed_top: usize,
    inserted_top: usize,
    retained_rows: usize,
}

impl RowTransform {
    fn apply(&self, marker: Option<(usize, usize)>) -> Option<(usize, usize)> {
        let (row, column) = marker?;
        let row = row.checked_sub(self.removed_top)?;
        (row < self.retained_rows).then_some((row + self.inserted_top, column))
    }
}

pub const CELL_DEFINITION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Definition);

/// One position in everything the window holds, scrollback included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    /// Counted from the oldest line still kept, so it stays meaningful while
    /// the screen scrolls under it.
    pub row: usize,
    pub column: usize,
}

/// Exceptional output loss, consumed by the owning tab's status line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    ExtensionsRefused,
}

pub struct Screen {
    pub columns: usize,
    pub rows: usize,
    epoch: u64,
    revision: u64,
    lines: Vec<Line>,
    scrollback: VecDeque<Line>,
    /// The primary screen, kept while the alternate one is showing.
    stored: Option<StoredScreen>,
    cursor: Cursor,
    saved: Cursor,
    /// The cursor of whichever screen is not showing.
    saved_other: Cursor,
    /// Per-screen Kitty keyboard protocol flag stacks (primary and alternate stay independent).
    kitty_stack: Vec<u8>,
    kitty_stack_other: Vec<u8>,
    /// The scrolling region, as inclusive row indices.
    top: usize,
    bottom: usize,
    tabs: Vec<bool>,
    pub modes: Modes,
    pub title: Option<String>,
    /// Current working directory last reported by the shell via `OSC 7`.
    pub cwd: Option<PathBuf>,
    /// Interned `OSC 8` hyperlink targets keyed by non-zero span IDs stored on lines.
    links: BTreeMap<u32, LinkTarget>,
    next_link_id: u32,
    active_link: u32,
    /// How far up the scrollback the view is: zero is the live screen.
    pub view: usize,
    /// A reader can hold the live edge without first scrolling upwards.
    reading_hold: bool,
    /// Count of lines evicted from scrollback; selections and search hits address lines as dropped
    /// + index so references remain valid after eviction.
    dropped: u64,
    /// The last character printed, which `REP` repeats.
    last_printed: Option<char>,
    repeat_unit: String,
    extension_quota: std::sync::Arc<Extensions>,
    extension_notice: bool,
    extension_refused: bool,
    attachment: Option<(usize, usize)>,
    prefix: Option<(usize, usize)>,
    reply: Vec<u8>,
    /// Set when the program rang the bell, and taken by whoever answers it.
    pub bell: bool,
    pub dirty: bool,
    parser: Parser,
    feed_work: usize,
}

impl Screen {
    #[must_use]
    pub fn new(columns: usize, rows: usize) -> Self {
        let columns = columns.max(1);
        let rows = rows.max(1);
        Self {
            columns,
            rows,
            epoch: next_epoch(),
            revision: 0,
            lines: vec![Line::blank(columns); rows],
            scrollback: VecDeque::new(),
            stored: None,
            cursor: Cursor::default(),
            saved: Cursor::default(),
            saved_other: Cursor::default(),
            kitty_stack: Vec::new(),
            kitty_stack_other: Vec::new(),
            top: 0,
            bottom: rows - 1,
            tabs: default_tabs(columns),
            modes: Modes::default(),
            title: None,
            cwd: None,
            links: BTreeMap::new(),
            next_link_id: 1,
            active_link: 0,
            view: 0,
            reading_hold: false,
            dropped: 0,
            last_printed: None,
            repeat_unit: String::new(),
            extension_quota: Extensions::new(16 * 1024 * 1024),
            extension_notice: false,
            extension_refused: false,
            attachment: None,
            prefix: None,
            reply: Vec::new(),
            bell: false,
            dirty: true,
            parser: Parser::new(),
            feed_work: 0,
        }
    }

    pub fn identity(&self) -> (u64, u64) {
        (self.epoch, self.revision)
    }

    #[cfg(test)]
    pub fn feed(&mut self, bytes: &[u8]) {
        self.feed_within(bytes, usize::MAX);
    }

    /// Stop between bytes when the turn's work is spent. A REP finishes whole.
    /// Answers the exact byte prefix consumed and work used: bytes, REP cells
    /// and the bulk edits charged by [`Self::charge_cells`].
    pub fn feed_within(&mut self, bytes: &[u8], budget: usize) -> (usize, usize) {
        let mut parser = std::mem::take(&mut self.parser);
        self.feed_work = 0;
        let mut consumed = 0;
        for byte in bytes {
            if self.feed_work >= budget {
                break;
            }
            self.feed_work = self.feed_work.saturating_add(1);
            parser.advance(self, std::slice::from_ref(byte));
            consumed += 1;
        }
        self.parser = parser;
        // Conservatively invalidate once for every nonempty consumed feed. Parser-only
        // changes can affect later text; view, focus and blinking never do.
        if consumed > 0 {
            self.revision = self.revision.wrapping_add(1);
        }
        (consumed, self.feed_work)
    }

    pub fn take_extension_notice(&mut self) -> Option<Notice> {
        std::mem::take(&mut self.extension_notice).then_some(Notice::ExtensionsRefused)
    }

    fn clear_repeat(&mut self) {
        self.extension_quota.release(self.repeat_unit.capacity());
        self.repeat_unit = String::new();
    }

    fn preceding_column(&self) -> Option<usize> {
        let previous = if self.cursor.pending_wrap {
            Some(self.cursor.column)
        } else {
            self.cursor.column.checked_sub(1)
        };
        previous.map(|column| {
            if self.lines[self.cursor.row].cell(column).is_wide_tail() {
                column.saturating_sub(1)
            } else {
                column
            }
        })
    }

    fn mark(&mut self, character: char) {
        let row = self.cursor.row;
        let previous = self.preceding_column();
        let previous = previous.filter(|&column| {
            self.attachment == Some((row, column))
                || (!self.lines[row].leading(column) && !self.lines[row].cluster(column).padding())
        });
        let (column, leading) = if self.prefix == Some((row, self.cursor.column)) {
            (self.cursor.column, true)
        } else {
            previous.map_or((self.cursor.column, true), |column| (column, false))
        };
        let old_capacity = self.repeat_unit.capacity();
        let existing = if leading && !self.lines[row].leading(column) {
            0
        } else {
            self.lines[row].cluster(column).utf8_len()
        };
        let size = existing.saturating_add(character.len_utf8());
        let reservation = size + if leading { 4 } else { 0 };
        let mut repeat = String::new();
        if reservation > 1024
            || reservation.saturating_sub(old_capacity) > self.extension_quota.available()
            || repeat.try_reserve_exact(reservation).is_err()
        {
            self.refuse_extension();
            return;
        }
        if existing > 0 {
            // Combining marks copy the full cluster here and in the line, so charge existing length
            // to prevent quadratic budget bypass.
            self.charge_cells(existing);
            repeat.extend(self.lines[row].cluster(column).scalars());
        }
        repeat.push(character);
        if repeat.capacity() > old_capacity {
            self.extension_quota
                .charge(repeat.capacity() - old_capacity);
        }
        let quota = self.extension_quota.clone();
        if !self
            .line_mut(row)
            .append_mark(column, character, leading, &quota)
        {
            if repeat.capacity() > old_capacity {
                quota.release(repeat.capacity() - old_capacity);
            }
            self.refuse_extension();
            return;
        }
        if old_capacity > repeat.capacity() {
            quota.release(old_capacity - repeat.capacity());
        }
        self.repeat_unit = repeat;
        if leading {
            self.prefix = Some((row, column));
            self.last_printed = None;
        } else {
            self.last_printed = Some(self.lines[row].cell(column).character);
        }
        self.extension_refused = false;
        self.dirty = true;
    }
    fn refuse_extension(&mut self) {
        if !self.extension_refused {
            self.extension_notice = true;
            self.extension_refused = true;
        }
    }

    /// Take whatever the terminal owes the program: cursor reports, device
    /// attributes, mouse events.
    pub fn take_reply(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.reply)
    }

    /// Queue one answer for the program, dropping it when the program is not
    /// reading what it asked for.
    pub fn reply(&mut self, bytes: &[u8]) {
        if self.reply.len().saturating_add(bytes.len()) <= MAX_REPLY_BYTES {
            self.reply.extend_from_slice(bytes);
        }
    }

    /// One line named the way a selection names it: counted from the first
    /// line the window ever held, so the name outlives the scrollback limit.
    #[must_use]
    pub const fn number_of(&self, row: usize) -> u64 {
        self.dropped + row as u64
    }

    #[must_use]
    pub fn row_of(&self, number: u64) -> Option<usize> {
        let row = usize::try_from(number.checked_sub(self.dropped)?).ok()?;
        (row < self.total_rows()).then_some(row)
    }

    #[must_use]
    pub fn total_rows(&self) -> usize {
        self.scrollback.len() + self.rows
    }

    #[must_use]
    pub fn maximum_view(&self) -> usize {
        self.scrollback.len()
    }

    #[must_use]
    pub fn line(&self, row: usize) -> Option<&Line> {
        if row < self.scrollback.len() {
            self.scrollback.get(row)
        } else {
            self.lines.get(row - self.scrollback.len())
        }
    }

    #[must_use]
    pub fn visible_line(&self, row: usize) -> Option<&Line> {
        self.line(self.first_visible_row() + row)
    }

    #[must_use]
    pub fn first_visible_row(&self) -> usize {
        self.scrollback.len() - self.view.min(self.scrollback.len())
    }

    #[must_use]
    pub fn cursor_position(&self) -> Position {
        Position {
            row: self.scrollback.len() + self.cursor.row,
            column: self.cursor.column,
        }
    }

    /// Move the view by `lines`, upwards for a positive number. Answers
    /// whether it moved at all.
    pub fn scroll_view(&mut self, lines: isize) -> bool {
        let maximum = isize::try_from(self.maximum_view()).unwrap_or(isize::MAX);
        let current = isize::try_from(self.view).unwrap_or(0);
        // Saturating: `scroll_view(isize::MAX)` is how the window asks to go
        // as far up as there is, and adding that to where it already is would
        // overflow rather than answer the top.
        let wanted = current.saturating_add(lines).clamp(0, maximum);
        let wanted = usize::try_from(wanted).unwrap_or(0);
        if wanted == self.view {
            return false;
        }
        self.view = wanted;
        self.dirty = true;
        true
    }

    pub fn scroll_to_bottom(&mut self) -> bool {
        let held = std::mem::replace(&mut self.reading_hold, false);
        let moved = self.scroll_view(-isize::try_from(self.view).unwrap_or(isize::MAX));
        self.dirty |= held;
        moved || held
    }

    pub fn anchor_view(&mut self) {
        if !self.modes.alternate {
            self.reading_hold = true;
        }
    }

    pub fn following(&self) -> bool {
        self.view == 0 && !self.reading_hold
    }

    #[must_use]
    pub const fn at_bottom(&self) -> bool {
        self.view == 0
    }

    /// Resize to columns by rows without reflowing lines: narrowing hides line tails
    /// non-destructively and widening restores them, avoiding reflow disagreements with full-screen
    /// programs.
    pub fn resize(&mut self, columns: usize, rows: usize) {
        let columns = columns.max(1);
        let rows = rows.max(1);
        if columns == self.columns && rows == self.rows {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        let old_column = self.cursor.column;
        let was_wrapping = self.cursor.pending_wrap;
        if columns != self.columns {
            for line in &mut self.lines {
                line.resize(columns, Style::PLAIN);
            }
            for line in &mut self.scrollback {
                line.resize(columns, Style::PLAIN);
            }
            if let Some(stored) = self.stored.as_mut() {
                for line in &mut stored.lines {
                    line.resize(columns, Style::PLAIN);
                }
            }
            self.tabs = default_tabs(columns);
            self.columns = columns;
        }
        if rows != self.rows {
            self.resize_rows(rows);
        }
        self.top = 0;
        self.bottom = self.rows - 1;
        self.cursor.row = self.cursor.row.min(self.rows - 1);
        self.cursor.column = self.cursor.column.min(self.columns - 1);
        self.cursor.pending_wrap = false;
        if let Some(stored) = self.stored.as_mut() {
            stored.cursor.column = stored.cursor.column.min(self.columns - 1);
            stored.cursor.pending_wrap = false;
            if stored.cursor_saved {
                self.saved_other = stored.cursor;
            }
        }
        // A marker follows its retained cell, never a clamped replacement cell.
        let same_column = old_column == self.cursor.column;
        self.prefix = self.prefix.filter(|&(row, column)| {
            same_column
                && !was_wrapping
                && (row, column) == (self.cursor.row, self.cursor.column)
                && self.lines[row].leading(column)
        });
        let previous = self.preceding_column();
        self.attachment = self.attachment.filter(|&(row, column)| {
            same_column
                && row == self.cursor.row
                && previous == Some(column)
                && column + self.lines[row].cluster(column).span <= self.columns
        });
        self.view = self.view.min(self.maximum_view());
        self.dirty = true;
    }

    fn resize_rows(&mut self, rows: usize) {
        let mut lines = std::mem::take(&mut self.lines);
        let mut cursor = self.cursor;
        let transform = self.resize_buffer(&mut lines, &mut cursor, rows, !self.modes.alternate);
        self.lines = lines;
        self.cursor = cursor;
        self.prefix = transform.apply(self.prefix);
        self.attachment = transform.apply(self.attachment);
        if let Some(mut stored) = self.stored.take() {
            self.resize_buffer(&mut stored.lines, &mut stored.cursor, rows, true);
            self.stored = Some(stored);
        }
        self.rows = rows;
    }

    fn resize_buffer(
        &mut self,
        lines: &mut Vec<Line>,
        cursor: &mut Cursor,
        rows: usize,
        primary: bool,
    ) -> RowTransform {
        let mut transform = RowTransform::default();
        let track_view = primary && !self.modes.alternate;
        while lines.len() > rows {
            // Shrinking takes lines off whichever end keeps the cursor on
            // screen: off the bottom while there is nothing written there, and
            // off the top — into the scrollback — once there is not.
            if cursor.row + 1 < lines.len() {
                lines.pop();
            } else {
                let line = lines.remove(0);
                // Only the primary screen keeps what leaves the top. A full
                // screen program's own drawing is not printed output.
                if primary {
                    self.retain_scrollback(line, track_view);
                }
                cursor.row = cursor.row.saturating_sub(1);
                transform.removed_top += 1;
            }
        }
        transform.retained_rows = lines.len();
        while lines.len() < rows {
            // Growing pulls back what scrolled off, which is what makes
            // dragging a window taller show the command that was just run.
            if !primary {
                lines.push(Line::blank(self.columns));
            } else if let Some(line) = self.scrollback.pop_back() {
                lines.insert(0, line);
                cursor.row += 1;
                transform.inserted_top += 1;
                if track_view && self.view > 0 {
                    self.view -= 1;
                }
            } else {
                lines.push(Line::blank(self.columns));
            }
        }
        cursor.row = cursor.row.min(rows - 1);
        transform
    }

    const fn limits(&self) -> (usize, usize) {
        if self.modes.origin {
            (self.top, self.bottom)
        } else {
            (0, self.rows - 1)
        }
    }

    fn goto(&mut self, row: usize, column: usize) {
        let (first, last) = self.limits();
        self.cursor.row = (first + row).min(last);
        self.cursor.column = column.min(self.columns - 1);
        self.cursor.pending_wrap = false;
        self.dirty = true;
    }

    fn move_up(&mut self, count: usize) {
        // A cursor already inside the region stops at its top; one above it
        // stops at the top of the screen.
        let limit = if self.cursor.row >= self.top {
            self.top
        } else {
            0
        };
        self.cursor.row = self.cursor.row.saturating_sub(count).max(limit);
        self.cursor.pending_wrap = false;
        self.dirty = true;
    }

    fn move_down(&mut self, count: usize) {
        let limit = if self.cursor.row <= self.bottom {
            self.bottom
        } else {
            self.rows - 1
        };
        self.cursor.row = (self.cursor.row + count).min(limit);
        self.cursor.pending_wrap = false;
        self.dirty = true;
    }

    fn move_left(&mut self, count: usize) {
        self.cursor.column = self.cursor.column.saturating_sub(count);
        self.cursor.pending_wrap = false;
        self.dirty = true;
    }

    fn move_right(&mut self, count: usize) {
        self.cursor.column = (self.cursor.column + count).min(self.columns - 1);
        self.cursor.pending_wrap = false;
        self.dirty = true;
    }

    fn line_mut(&mut self, row: usize) -> &mut Line {
        let columns = self.columns;
        self.lines
            .get_mut(row)
            .unwrap_or_else(|| unreachable!("row {row} is outside a screen of {columns} columns"))
    }

    fn put(&mut self, character: char, width: usize) {
        self.attachment = None;
        if self.cursor.pending_wrap && self.modes.wrap {
            let end = self.columns;
            self.line_mut(self.cursor.row).wrap_at(end);
            self.cursor.column = 0;
            self.linefeed_only();
        }
        self.cursor.pending_wrap = false;

        // A double-width character never straddles the right edge: it moves
        // to the next row whole, leaving the last column blank.
        if width == 2 && self.cursor.column + 1 >= self.columns {
            if self.modes.wrap {
                let end = self.cursor.column;
                self.line_mut(self.cursor.row).wrap_at(end);
                self.cursor.column = 0;
                self.linefeed_only();
            } else {
                return;
            }
        }

        let style = self.cursor.style;
        let column = self.cursor.column;
        let row = self.cursor.row;
        if self.modes.insert {
            self.line_mut(row).insert(column, width, style);
        }
        self.line_mut(row).begin_edit(style);
        // Writing over the head or the tail of a double-width character
        // leaves the other half orphaned, so it is blanked with it.
        self.clear_wide_neighbour(row, column);
        if width == 2 {
            self.clear_wide_neighbour(row, column + 1);
        }
        let prefix = self.prefix == Some((row, column));
        if prefix {
            self.line_mut(row).write(column, Cell { character, style });
        } else {
            self.line_mut(row).set(column, Cell { character, style });
        }
        self.prefix = None;
        if width == 2 {
            self.line_mut(row).set(column + 1, wide_tail(style));
        }
        if self.active_link != 0 {
            let id = self.active_link;
            self.line_mut(row).set_link(column, width, id);
        }

        if column + width >= self.columns {
            self.cursor.column = self.columns - 1;
            self.cursor.pending_wrap = true;
        } else {
            self.cursor.column = column + width;
        }
        if prefix {
            self.repeat_unit.push(character);
        } else {
            self.clear_repeat();
        }
        self.last_printed = Some(character);
        self.attachment = Some((row, column));
        self.dirty = true;
    }

    fn clear_wide_neighbour(&mut self, row: usize, column: usize) {
        let style = self.cursor.style;
        let line = self.line_mut(row);
        if line.cell(column).is_wide_tail() && column > 0 {
            line.set(column - 1, Cell::erased(style));
        }
        if column + 1 < line.columns() && line.cell(column + 1).is_wide_tail() {
            line.set(column + 1, Cell::erased(style));
        }
    }

    fn push_scrollback(&mut self, line: Line) {
        self.retain_scrollback(line, true);
    }

    fn retain_scrollback(&mut self, line: Line, track_view: bool) {
        if self.scrollback.len() == SCROLLBACK_LIMIT {
            self.scrollback.pop_front();
            self.dropped += 1;
        }
        self.scrollback.push_back(line);
        if track_view && (self.view > 0 || self.reading_hold) {
            // Somebody is reading the scrollback. Keep the same text under
            // their eyes rather than sliding it up out of them.
            self.view = (self.view + 1).min(self.maximum_view());
        }
    }

    /// Charge bulk cell edits at 1/8 of a byte's work unit so repeated erase, fill, or scroll
    /// sequences cannot exhaust CPU within a tiny byte budget and freeze the window.
    fn charge_cells(&mut self, cells: usize) {
        self.feed_work = self.feed_work.saturating_add(cells / 8);
    }

    /// Charge moving `count` lines of the region at once: each moves the rows
    /// below it and makes a fresh line. One line at a time is what a line feed
    /// does, which costs what the byte that asked for it does.
    fn charge_scroll(&mut self, count: usize) {
        if count > 1 {
            self.feed_work = self
                .feed_work
                .saturating_add(count.saturating_mul(self.columns / 8 + self.rows));
        }
    }

    fn scroll_up(&mut self, count: usize) {
        let count = count.min(self.bottom - self.top + 1);
        self.charge_scroll(count);
        let style = self.cursor.style;
        for _ in 0..count {
            let line = self.lines.remove(self.top);
            // Only the primary screen keeps what scrolls off, and only when
            // the region really is the top of it: a program scrolling the
            // middle of the screen is drawing, not printing.
            if self.top == 0 && !self.modes.alternate {
                self.push_scrollback(line);
            }
            self.lines
                .insert(self.bottom, Line::erased(self.columns, style));
        }
        self.dirty = true;
    }

    fn scroll_down(&mut self, count: usize) {
        let count = count.min(self.bottom - self.top + 1);
        self.charge_scroll(count);
        let style = self.cursor.style;
        for _ in 0..count {
            self.lines.remove(self.bottom);
            self.lines
                .insert(self.top, Line::erased(self.columns, style));
        }
        self.dirty = true;
    }

    fn linefeed_only(&mut self) {
        if self.cursor.row == self.bottom {
            self.scroll_up(1);
        } else if self.cursor.row + 1 < self.rows {
            self.cursor.row += 1;
        }
        self.cursor.pending_wrap = false;
        self.dirty = true;
    }

    fn linefeed(&mut self) {
        self.linefeed_only();
        if self.modes.newline {
            self.cursor.column = 0;
        }
    }

    fn reverse_index(&mut self) {
        if self.cursor.row == self.top {
            self.scroll_down(1);
        } else {
            self.cursor.row = self.cursor.row.saturating_sub(1);
        }
        self.cursor.pending_wrap = false;
        self.dirty = true;
    }

    fn erase_in_display(&mut self, mode: u16) {
        let style = self.cursor.style;
        let (row, column) = (self.cursor.row, self.cursor.column);
        let columns = self.columns;
        match mode {
            0 => {
                self.charge_cells(columns - column.min(columns) + (self.rows - row - 1) * columns);
                self.line_mut(row).erase(column, columns, style);
                for index in row + 1..self.rows {
                    self.line_mut(index).erase(0, columns, style);
                }
            }
            1 => {
                self.charge_cells(row * columns + column + 1);
                for index in 0..row {
                    self.line_mut(index).erase(0, columns, style);
                }
                self.line_mut(row).erase(0, column + 1, style);
            }
            2 => {
                self.charge_cells(self.rows * columns);
                for index in 0..self.rows {
                    self.line_mut(index).erase(0, columns, style);
                }
            }
            3 => {
                self.dropped += self.scrollback.len() as u64;
                self.scrollback.clear();
                self.view = 0;
                self.reading_hold = false;
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn erase_in_line(&mut self, mode: u16) {
        let style = self.cursor.style;
        let (row, column) = (self.cursor.row, self.cursor.column);
        let columns = self.columns;
        let line = self.line_mut(row);
        match mode {
            0 => line.erase(column, columns, style),
            1 => line.erase(0, column + 1, style),
            2 => line.erase(0, columns, style),
            _ => {}
        }
        self.dirty = true;
    }

    fn forward_tab(&mut self, count: usize) {
        for _ in 0..count.max(1) {
            if self.cursor.column == self.columns - 1 {
                break;
            }
            let mut column = self.cursor.column + 1;
            while column < self.columns && !self.tabs.get(column).copied().unwrap_or(false) {
                column += 1;
            }
            self.cursor.column = column.min(self.columns - 1);
        }
        self.cursor.pending_wrap = false;
        self.dirty = true;
    }

    fn backward_tab(&mut self, count: usize) {
        for _ in 0..count.max(1) {
            if self.cursor.column == 0 {
                break;
            }
            let mut column = self.cursor.column;
            while column > 0 {
                column -= 1;
                if self.tabs.get(column).copied().unwrap_or(false) {
                    break;
                }
            }
            self.cursor.column = column;
        }
        self.cursor.pending_wrap = false;
        self.dirty = true;
    }

    fn use_alternate(&mut self, alternate: bool, save_cursor: bool, clear: bool) {
        if alternate == self.modes.alternate {
            if alternate && clear {
                self.erase_in_display(2);
            }
            return;
        }
        self.reading_hold = false;
        self.active_link = 0;
        self.epoch = next_epoch();
        self.attachment = None;
        self.prefix = None;
        if alternate {
            // Entering keeps the cursor where it is and only remembers it, so
            // that leaving can put it back on the line the program was on.
            if save_cursor {
                self.saved_other = self.cursor;
            }
            self.charge_cells(self.rows * self.columns);
            let stored =
                std::mem::replace(&mut self.lines, vec![Line::blank(self.columns); self.rows]);
            self.stored = Some(StoredScreen {
                lines: stored,
                cursor: self.cursor,
                cursor_saved: save_cursor,
            });
            self.modes.alternate = true;
            self.view = 0;
            self.kitty_stack_other = std::mem::take(&mut self.kitty_stack);
            self.modes.kitty_keyboard = 0;
        } else {
            if let Some(stored) = self.stored.take() {
                self.lines = stored.lines;
            }
            self.modes.alternate = false;
            self.kitty_stack = std::mem::take(&mut self.kitty_stack_other);
            self.modes.kitty_keyboard = self.kitty_stack.last().copied().unwrap_or(0);
            if save_cursor {
                self.cursor = self.saved_other;
                self.cursor.row = self.cursor.row.min(self.rows - 1);
                self.cursor.column = self.cursor.column.min(self.columns - 1);
            }
        }
        self.top = 0;
        self.bottom = self.rows - 1;
        self.dirty = true;
    }

    fn set_mode(&mut self, private: bool, mode: u16, on: bool) {
        if !private {
            match mode {
                4 => self.modes.insert = on,
                20 => self.modes.newline = on,
                _ => {}
            }
            return;
        }
        match mode {
            1 => self.modes.application_cursor = on,
            // `DECCOLM` really changes the column count, which a windowed
            // terminal cannot do. What every terminal keeps of it is the
            // clear and the reset of the region, which programs rely on.
            3 => {
                self.top = 0;
                self.bottom = self.rows - 1;
                self.erase_in_display(2);
                self.goto(0, 0);
            }
            5 => {
                self.modes.reverse_video = on;
                self.dirty = true;
            }
            6 => {
                self.modes.origin = on;
                self.goto(0, 0);
            }
            7 => self.modes.wrap = on,
            12 => self.modes.cursor_blinks = on,
            25 => {
                self.modes.cursor_visible = on;
                self.dirty = true;
            }
            47 => self.use_alternate(on, false, false),
            1000 => self.modes.mouse_buttons = on,
            1002 => self.modes.mouse_drag = on,
            1003 => self.modes.mouse_motion = on,
            1004 => self.modes.focus_events = on,
            1006 => {
                self.modes.mouse_encoding = if on {
                    MouseEncoding::Sgr
                } else {
                    MouseEncoding::Legacy
                }
            }
            1047 => self.use_alternate(on, false, true),
            1048 => {
                if on {
                    self.saved = self.cursor;
                } else {
                    self.restore_cursor();
                }
            }
            1049 => self.use_alternate(on, true, true),
            2004 => self.modes.bracketed_paste = on,
            2026 => self.modes.synchronized_output = on,
            _ => {}
        }
    }

    fn restore_cursor(&mut self) {
        self.cursor = self.saved;
        self.cursor.row = self.cursor.row.min(self.rows - 1);
        self.cursor.column = self.cursor.column.min(self.columns - 1);
        self.dirty = true;
    }

    /// `DECSTR`: put every mode back without clearing what is on the screen.
    fn soft_reset(&mut self) {
        self.reading_hold = false;
        self.modes.insert = false;
        self.modes.origin = false;
        self.modes.wrap = true;
        self.modes.cursor_visible = true;
        self.modes.application_cursor = false;
        self.modes.application_keypad = false;
        self.modes.synchronized_output = false;
        self.modes.modify_other_keys = 0;
        self.kitty_stack.clear();
        self.modes.kitty_keyboard = 0;
        self.active_link = 0;
        self.top = 0;
        self.bottom = self.rows - 1;
        self.cursor.style = Style::PLAIN;
        self.cursor.charsets = [Charset::Ascii; 2];
        self.cursor.active = 0;
        self.saved = Cursor::default();
        self.goto(0, 0);
    }

    #[must_use]
    pub fn link_target(&self, id: u32) -> Option<&LinkTarget> {
        if id == 0 {
            return None;
        }
        self.links.get(&id)
    }

    fn gc_links(&mut self) {
        let mut live = HashSet::new();
        if self.active_link != 0 {
            live.insert(self.active_link);
        }
        for line in self
            .lines
            .iter()
            .chain(self.scrollback.iter())
            .chain(self.stored.iter().flat_map(|s| s.lines.iter()))
        {
            for span in line.link_spans() {
                live.insert(span.id);
            }
        }
        self.links.retain(|id, _| live.contains(id));
    }

    fn intern_link(&mut self, uri: String, id: Option<String>) -> u32 {
        if let Some((&existing, _)) = self
            .links
            .iter()
            .find(|(_, target)| target.uri == uri && target.id == id)
        {
            return existing;
        }
        if self.links.len() >= MAX_SCREEN_LINKS {
            self.gc_links();
            if self.links.len() >= MAX_SCREEN_LINKS {
                return 0;
            }
        }
        loop {
            let candidate = self.next_link_id;
            self.next_link_id = self.next_link_id.wrapping_add(1).max(1);
            if candidate != 0 && !self.links.contains_key(&candidate) {
                self.links.insert(candidate, LinkTarget { uri, id });
                return candidate;
            }
        }
    }

    /// Jump the viewport so the previous `OSC 133 ; A` prompt starts at the top of the screen.
    pub fn jump_previous_prompt(&mut self) -> bool {
        if self.modes.alternate {
            return false;
        }
        let current = self.first_visible_row();
        let Some(target) = (0..current)
            .rev()
            .find(|&row| self.line(row).is_some_and(Line::has_prompt_start))
        else {
            return false;
        };
        self.jump_to_first_visible(target)
    }

    /// Jump the viewport down to the next `OSC 133 ; A` prompt (or the live bottom if none below).
    pub fn jump_next_prompt(&mut self) -> bool {
        if self.modes.alternate {
            return false;
        }
        let current = self.first_visible_row();
        let max_top = self.maximum_view();
        if let Some(target) = ((current + 1)..self.total_rows())
            .find(|&row| self.line(row).is_some_and(Line::has_prompt_start))
        {
            return self.jump_to_first_visible(target.min(max_top));
        }
        self.scroll_to_bottom()
    }

    fn jump_to_first_visible(&mut self, target: usize) -> bool {
        let max_top = self.maximum_view();
        let desired_view = max_top.saturating_sub(target.min(max_top));
        let delta =
            isize::try_from(desired_view).unwrap_or(0) - isize::try_from(self.view).unwrap_or(0);
        self.scroll_view(delta)
    }

    /// Deliberate display recovery. Keep both buffers, their history and the
    /// current alternate-screen membership. This never changes child termios.
    pub fn reset_display(&mut self) {
        let alternate = self.modes.alternate;
        let view = self.view;
        let held = self.reading_hold;
        self.soft_reset();
        self.kitty_stack_other.clear();
        self.modes = Modes {
            alternate,
            ..Modes::default()
        };
        self.view = view;
        self.reading_hold = held;
        self.parser = crate::parser::Parser::default();
        self.reply.clear();
        self.dirty = true;
    }

    /// `RIS`: everything as it was when the window opened.
    fn hard_reset(&mut self) {
        let columns = self.columns;
        let rows = self.rows;
        // Keep the window title across RIS (reset targets terminal state, not tab naming), and
        // leave the parser untouched because this runs from inside it.
        let title = self.title.take();
        // Keep dropped climbing across RIS so existing selection/search line numbers never alias
        // new lines.
        let dropped = self.dropped + (self.scrollback.len() + self.rows) as u64;
        // Scheduler work belongs to the current feed, not resettable terminal state.
        let feed_work = self.feed_work;
        self.clear_repeat();
        *self = Self::new(columns, rows);
        self.title = title;
        self.dropped = dropped;
        self.feed_work = feed_work;
        self.charge_cells(rows * columns);
    }

    fn select_graphic_rendition(&mut self, parameters: &Parameters) {
        if parameters.is_empty() {
            self.cursor.style = Style::PLAIN;
            return;
        }
        let mut index = 0;
        while index < parameters.len() {
            let parameter = parameters.parameter(index);
            let value = parameters.get(index, 0);
            match value {
                0 => self.cursor.style = Style::PLAIN,
                1 => self.cursor.style.attributes.insert(Attributes::BOLD),
                2 => self.cursor.style.attributes.insert(Attributes::DIM),
                3 => self.cursor.style.attributes.insert(Attributes::ITALIC),
                // Colon subparameter `4:0` turns underline off; `4` and `4:1..=5`
                // turn it on (all drawn with SeedTerm's single underline rule).
                4 => match parameter.and_then(|parameter| parameter.part(1)) {
                    Some(0) => self.cursor.style.attributes.remove(Attributes::UNDERLINE),
                    None | Some(1..=5) => {
                        self.cursor.style.attributes.insert(Attributes::UNDERLINE)
                    }
                    _ => {}
                },
                21 => self.cursor.style.attributes.insert(Attributes::UNDERLINE),
                5 | 6 => self.cursor.style.attributes.insert(Attributes::BLINK),
                7 => self.cursor.style.attributes.insert(Attributes::REVERSE),
                8 => self.cursor.style.attributes.insert(Attributes::HIDDEN),
                9 => self
                    .cursor
                    .style
                    .attributes
                    .insert(Attributes::STRIKETHROUGH),
                22 => {
                    self.cursor.style.attributes.remove(Attributes::BOLD);
                    self.cursor.style.attributes.remove(Attributes::DIM);
                }
                23 => self.cursor.style.attributes.remove(Attributes::ITALIC),
                24 => self.cursor.style.attributes.remove(Attributes::UNDERLINE),
                25 => self.cursor.style.attributes.remove(Attributes::BLINK),
                27 => self.cursor.style.attributes.remove(Attributes::REVERSE),
                28 => self.cursor.style.attributes.remove(Attributes::HIDDEN),
                29 => self
                    .cursor
                    .style
                    .attributes
                    .remove(Attributes::STRIKETHROUGH),
                30..=37 => {
                    self.cursor.style.foreground = Colour::Indexed(index_of(value - 30));
                }
                38 => {
                    let (colour, used) = extended_colour(parameters, index, parameter);
                    if let Some(colour) = colour {
                        self.cursor.style.foreground = colour;
                    }
                    index += used;
                }
                39 => self.cursor.style.foreground = Colour::Default,
                40..=47 => {
                    self.cursor.style.background = Colour::Indexed(index_of(value - 40));
                }
                48 => {
                    let (colour, used) = extended_colour(parameters, index, parameter);
                    if let Some(colour) = colour {
                        self.cursor.style.background = colour;
                    }
                    index += used;
                }
                49 => self.cursor.style.background = Colour::Default,
                // Consume underline colour arguments (both `58:2:...` and `58;2;r;g;b`)
                // so their numeric components are never parsed as separate SGR attributes.
                58 => {
                    let (_, used) = extended_colour(parameters, index, parameter);
                    index += used;
                }
                59 => {}
                90..=97 => {
                    self.cursor.style.foreground = Colour::Indexed(index_of(value - 90) + 8);
                }
                100..=107 => {
                    self.cursor.style.background = Colour::Indexed(index_of(value - 100) + 8);
                }
                _ => {}
            }
            index += 1;
        }
    }
}

/// A colour number that has already been narrowed to 0-7 by its match arm.
fn index_of(value: u16) -> u8 {
    u8::try_from(value).unwrap_or(0)
}

/// Parse SGR 38/48 extended colours in both colon (`38:2::r:g:b`) and semicolon (`38;2;r;g;b`)
/// forms, returning the colour and how many extra parameters were consumed.
fn extended_colour(
    parameters: &Parameters,
    index: usize,
    parameter: Option<&crate::parser::Parameter>,
) -> (Option<Colour>, usize) {
    if let Some(parameter) = parameter.filter(|parameter| parameter.parts() > 1) {
        // The colon form. `38:2::r:g:b` carries an empty colour space between
        // the 2 and the red, and `38:2:r:g:b` does not; both occur.
        return match parameter.part(1) {
            Some(5) => (
                parameter.part(2).map(|value| Colour::Indexed(byte(value))),
                0,
            ),
            Some(2) => {
                let parts = parameter.parts();
                let first = if parts >= 6 { 3 } else { 2 };
                let red = parameter.part(first);
                let green = parameter.part(first + 1);
                let blue = parameter.part(first + 2);
                match (red, green, blue) {
                    (Some(red), Some(green), Some(blue)) => {
                        (Some(Colour::Rgb(byte(red), byte(green), byte(blue))), 0)
                    }
                    _ => (None, 0),
                }
            }
            _ => (None, 0),
        };
    }
    match parameters.get(index + 1, 0) {
        5 => (Some(Colour::Indexed(byte(parameters.get(index + 2, 0)))), 2),
        2 => (
            Some(Colour::Rgb(
                byte(parameters.get(index + 2, 0)),
                byte(parameters.get(index + 3, 0)),
                byte(parameters.get(index + 4, 0)),
            )),
            4,
        ),
        _ => (None, 1),
    }
}

fn byte(value: u16) -> u8 {
    u8::try_from(value.min(255)).unwrap_or(0)
}

fn default_tabs(columns: usize) -> Vec<bool> {
    (0..columns)
        .map(|column| column % 8 == 0 && column > 0)
        .collect()
}

/// DEC's line-drawing set: what `ESC ( 0` makes of the ASCII range.
fn graphic(character: char) -> char {
    match character {
        '_' => ' ',
        '`' => '\u{25c6}', // black diamond
        'a' => '\u{2592}', // medium shade
        'b' => '\u{2409}', // symbol for horizontal tab
        'c' => '\u{240c}', // symbol for form feed
        'd' => '\u{240d}', // symbol for carriage return
        'e' => '\u{240a}', // symbol for line feed
        'f' => '\u{00b0}', // degree
        'g' => '\u{00b1}', // plus-minus
        'h' => '\u{2424}', // symbol for newline
        'i' => '\u{240b}', // symbol for vertical tab
        'j' => '\u{2518}',
        'k' => '\u{2510}',
        'l' => '\u{250c}',
        'm' => '\u{2514}',
        'n' => '\u{253c}',
        'o' => '\u{23ba}', // horizontal scan line 1
        'p' => '\u{23bb}',
        'q' => '\u{2500}',
        'r' => '\u{23bc}',
        's' => '\u{23bd}',
        't' => '\u{251c}',
        'u' => '\u{2524}',
        'v' => '\u{2534}',
        'w' => '\u{252c}',
        'x' => '\u{2502}',
        'y' => '\u{2264}',
        'z' => '\u{2265}',
        '{' => '\u{03c0}',
        '|' => '\u{2260}',
        '}' => '\u{00a3}',
        '~' => '\u{00b7}',
        _ => character,
    }
}

impl Handler for Screen {
    fn print(&mut self, character: char) {
        let character = if self.cursor.charsets[self.cursor.active] == Charset::Graphics {
            graphic(character)
        } else {
            character
        };
        let width = character_width(character);
        if width == 0 {
            if !character.is_control() {
                self.mark(character);
            }
            return;
        }
        self.put(character, width);
    }

    fn execute(&mut self, byte: u8) {
        self.attachment = None;
        self.prefix = None;
        match byte {
            0x07 => self.bell = true,
            0x08 => {
                if self.cursor.pending_wrap {
                    self.cursor.pending_wrap = false;
                } else {
                    self.move_left(1);
                }
            }
            0x09 => self.forward_tab(1),
            0x0a..=0x0c => self.linefeed(),
            0x0d => {
                self.cursor.column = 0;
                self.cursor.pending_wrap = false;
                self.dirty = true;
            }
            0x0e => self.cursor.active = 1,
            0x0f => self.cursor.active = 0,
            _ => {}
        }
    }

    fn escape(&mut self, intermediates: &[u8], byte: u8) {
        self.attachment = None;
        self.prefix = None;
        match (intermediates, byte) {
            ([], b'7') => self.saved = self.cursor,
            ([], b'8') => self.restore_cursor(),
            ([], b'D') => self.linefeed_only(),
            ([], b'E') => {
                self.linefeed_only();
                self.cursor.column = 0;
            }
            ([], b'H') => {
                let column = self.cursor.column;
                if let Some(stop) = self.tabs.get_mut(column) {
                    *stop = true;
                }
            }
            ([], b'M') => self.reverse_index(),
            ([], b'c') => self.hard_reset(),
            ([], b'=') => self.modes.application_keypad = true,
            ([], b'>') => self.modes.application_keypad = false,
            // `ESC ( X` and `ESC ) X` name what G0 and G1 stand for. Only the
            // line-drawing set differs from ASCII here; the national sets are
            // answered as ASCII, which is what they are on a UTF-8 terminal.
            ([b'('], byte) => self.cursor.charsets[0] = charset_of(byte),
            ([b')'], byte) => self.cursor.charsets[1] = charset_of(byte),
            // `DECALN`: fill the screen with E, which is how a program checks
            // that the terminal is the size it thinks.
            ([b'#'], b'8') => {
                // A whole cell write each, the same as printing it.
                self.feed_work = self
                    .feed_work
                    .saturating_add(self.rows.saturating_mul(self.columns));
                for row in 0..self.rows {
                    for column in 0..self.columns {
                        self.line_mut(row).set(
                            column,
                            Cell {
                                character: 'E',
                                style: Style::PLAIN,
                            },
                        );
                    }
                }
                self.goto(0, 0);
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn control(
        &mut self,
        parameters: &Parameters,
        private: Option<u8>,
        intermediates: &[u8],
        byte: u8,
    ) {
        if byte != b'm' {
            self.attachment = None;
            self.prefix = None;
        }
        let first = |default: u16| usize::from(parameters.get(0, default).max(1));
        match (private, intermediates, byte) {
            (None, [], b'@') => {
                let count = first(1);
                let (row, column, style) = (self.cursor.row, self.cursor.column, self.cursor.style);
                self.line_mut(row).insert(column, count, style);
                self.dirty = true;
            }
            (None, [], b'A') => self.move_up(first(1)),
            (None, [], b'B' | b'e') => self.move_down(first(1)),
            (None, [], b'C' | b'a') => self.move_right(first(1)),
            (None, [], b'D') => self.move_left(first(1)),
            (None, [], b'E') => {
                self.move_down(first(1));
                self.cursor.column = 0;
            }
            (None, [], b'F') => {
                self.move_up(first(1));
                self.cursor.column = 0;
            }
            (None, [], b'G' | b'`') => {
                let column = first(1) - 1;
                self.cursor.column = column.min(self.columns - 1);
                self.cursor.pending_wrap = false;
                self.dirty = true;
            }
            (None, [], b'H' | b'f') => {
                let row = first(1) - 1;
                let column = usize::from(parameters.get(1, 1).max(1)) - 1;
                self.goto(row, column);
            }
            (None, [], b'I') => self.forward_tab(first(1)),
            (None, [], b'J') => self.erase_in_display(parameters.get(0, 0)),
            (None, [], b'K') => self.erase_in_line(parameters.get(0, 0)),
            (None, [], b'L') => {
                if (self.top..=self.bottom).contains(&self.cursor.row) {
                    let saved = self.top;
                    self.top = self.cursor.row;
                    self.scroll_down(first(1));
                    self.top = saved;
                }
            }
            (None, [], b'M') => {
                if (self.top..=self.bottom).contains(&self.cursor.row) {
                    let saved = self.top;
                    self.top = self.cursor.row;
                    self.scroll_up(first(1));
                    self.top = saved;
                }
            }
            (None, [], b'P') => {
                let count = first(1);
                let (row, column, style) = (self.cursor.row, self.cursor.column, self.cursor.style);
                self.line_mut(row).delete(column, count, style);
                self.dirty = true;
            }
            (None, [], b'S') => self.scroll_up(first(1)),
            (None, [], b'T') => self.scroll_down(first(1)),
            (None, [], b'X') => {
                let count = first(1);
                let (row, column, style) = (self.cursor.row, self.cursor.column, self.cursor.style);
                self.line_mut(row).erase(column, count, style);
                self.dirty = true;
            }
            (None, [], b'Z') => self.backward_tab(first(1)),
            (None, [], b'b') => {
                if let Some(character) = self.last_printed {
                    let width = character_width(character);
                    let marks = self.repeat_unit.clone();
                    if width > 0 {
                        for _ in 0..first(1) {
                            self.put(character, width);
                            if let Some((row, column)) =
                                self.attachment.filter(|_| !marks.is_empty())
                            {
                                let quota = self.extension_quota.clone();
                                let mut unit = String::new();
                                if marks.len() > quota.available()
                                    || unit.try_reserve_exact(marks.len()).is_err()
                                {
                                    self.refuse_extension();
                                } else {
                                    unit.push_str(&marks);
                                    quota.charge(unit.capacity());
                                    if self.line_mut(row).install_unit(column, &marks, &quota) {
                                        self.repeat_unit = unit;
                                        self.extension_refused = false;
                                    } else {
                                        quota.release(unit.capacity());
                                        self.refuse_extension();
                                    }
                                }
                            }
                            self.feed_work = self.feed_work.saturating_add(width + marks.len());
                        }
                    }
                }
            }
            (None, [], b'd') => {
                let row = first(1) - 1;
                let (top, bottom) = self.limits();
                self.cursor.row = (top + row).min(bottom);
                self.cursor.pending_wrap = false;
                self.dirty = true;
            }
            (None, [], b'g') => match parameters.get(0, 0) {
                0 => {
                    let column = self.cursor.column;
                    if let Some(stop) = self.tabs.get_mut(column) {
                        *stop = false;
                    }
                }
                3 => self.tabs.iter_mut().for_each(|stop| *stop = false),
                _ => {}
            },
            (marker, [], b'h' | b'l') => {
                let on = byte == b'h';
                let private = marker == Some(b'?');
                for index in 0..parameters.len().max(1) {
                    self.set_mode(private, parameters.get(index, 0), on);
                }
            }
            (None, [], b'm') => self.select_graphic_rendition(parameters),
            // Xterm `XTMODKEYS` (`CSI > 4 ; Ps m` / `CSI ? 4 m`).
            (Some(b'>'), [], b'm') => {
                if parameters.is_empty() || parameters.get(0, 0) == 4 {
                    self.modes.modify_other_keys = match parameters.get(1, 0) {
                        1 => 1,
                        2 => 2,
                        _ => 0,
                    };
                }
            }
            (Some(b'?'), [], b'm') => {
                if parameters.get(0, 0) == 4 {
                    let answer = format!("\x1b[>4;{}m", self.modes.modify_other_keys);
                    self.reply(answer.as_bytes());
                }
            }
            // Kitty keyboard protocol: query (`?`), push (`>`), pop (`<`), set (`=`).
            (Some(b'?'), [], b'u') => {
                let answer = format!("\x1b[?{}u", self.modes.kitty_keyboard);
                self.reply(answer.as_bytes());
            }
            (Some(b'>'), [], b'u') => {
                let flags = u8::try_from(parameters.get(0, 0)).unwrap_or(0) & KITTY_DISAMBIGUATE;
                if self.kitty_stack.len() == MAX_KITTY_STACK {
                    self.kitty_stack.remove(0);
                }
                self.kitty_stack.push(flags);
                self.modes.kitty_keyboard = flags;
            }
            (Some(b'<'), [], b'u') => {
                let count = first(1);
                let keep = self.kitty_stack.len().saturating_sub(count);
                self.kitty_stack.truncate(keep);
                self.modes.kitty_keyboard = self.kitty_stack.last().copied().unwrap_or(0);
            }
            (Some(b'='), [], b'u') => {
                let flags = u8::try_from(parameters.get(0, 0)).unwrap_or(0) & KITTY_DISAMBIGUATE;
                let mode = parameters.get(1, 1);
                match mode {
                    1 => {
                        if let Some(top) = self.kitty_stack.last_mut() {
                            *top = flags;
                        } else {
                            self.kitty_stack.push(flags);
                        }
                    }
                    2 => {
                        if let Some(top) = self.kitty_stack.last_mut() {
                            *top |= flags;
                        } else {
                            self.kitty_stack.push(flags);
                        }
                    }
                    3 => {
                        if let Some(top) = self.kitty_stack.last_mut() {
                            *top &= !flags;
                        } else {
                            self.kitty_stack.push(0);
                        }
                    }
                    _ => {}
                }
                self.modes.kitty_keyboard = self.kitty_stack.last().copied().unwrap_or(0);
            }
            // `DECRQM`: report whether a private or ANSI mode is set (1), reset (2), or unknown (0).
            (Some(b'?'), [b'$'], b'p') => {
                let mode = parameters.get(0, 0);
                let state = match mode {
                    1 => Some(self.modes.application_cursor),
                    5 => Some(self.modes.reverse_video),
                    6 => Some(self.modes.origin),
                    7 => Some(self.modes.wrap),
                    12 => Some(self.modes.cursor_blinks),
                    25 => Some(self.modes.cursor_visible),
                    47 | 1047 | 1049 => Some(self.modes.alternate),
                    1000 => Some(self.modes.mouse_buttons),
                    1002 => Some(self.modes.mouse_drag),
                    1003 => Some(self.modes.mouse_motion),
                    1004 => Some(self.modes.focus_events),
                    1006 => Some(self.modes.mouse_encoding == MouseEncoding::Sgr),
                    2004 => Some(self.modes.bracketed_paste),
                    2026 => Some(self.modes.synchronized_output),
                    _ => None,
                };
                let code = match state {
                    Some(true) => 1,
                    Some(false) => 2,
                    None => 0,
                };
                let answer = format!("\x1b[?{mode};{code}$y");
                self.reply(answer.as_bytes());
            }
            (None, [b'$'], b'p') => {
                let mode = parameters.get(0, 0);
                let state = match mode {
                    4 => Some(self.modes.insert),
                    20 => Some(self.modes.newline),
                    _ => None,
                };
                let code = match state {
                    Some(true) => 1,
                    Some(false) => 2,
                    None => 0,
                };
                let answer = format!("\x1b[{mode};{code}$y");
                self.reply(answer.as_bytes());
            }
            (None, [], b'n') => match parameters.get(0, 0) {
                5 => self.reply(b"\x1b[0n"),
                6 => {
                    let (top, _) = self.limits();
                    let row = self.cursor.row.saturating_sub(top) + 1;
                    let column = self.cursor.column + 1;
                    let answer = format!("\x1b[{row};{column}R");
                    self.reply(answer.as_bytes());
                }
                _ => {}
            },
            (None, [], b'r') => {
                let top = first(1) - 1;
                let bottom = usize::from(parameters.get(1, 0))
                    .checked_sub(1)
                    .unwrap_or(self.rows - 1);
                let bottom = bottom.min(self.rows - 1);
                if top < bottom {
                    self.top = top;
                    self.bottom = bottom;
                    self.goto(0, 0);
                }
            }
            (None, [], b's') => self.saved = self.cursor,
            (None, [], b'u') => self.restore_cursor(),
            // A primary device attributes request. SeedTerm answers as a VT220
            // that can do colour, because that is what it implements.
            (None, [], b'c') => self.reply(b"\x1b[?62;22c"),
            (Some(b'>'), [], b'c') => self.reply(b"\x1b[>0;100;0c"),
            (None, [b'!'], b'p') => self.soft_reset(),
            (None, [b' '], b'q') => {
                let (shape, blinks) = match parameters.get(0, 1) {
                    0 | 1 => (CursorShape::Block, true),
                    2 => (CursorShape::Block, false),
                    3 => (CursorShape::Underline, true),
                    4 => (CursorShape::Underline, false),
                    5 => (CursorShape::Bar, true),
                    _ => (CursorShape::Bar, false),
                };
                self.modes.cursor_shape = shape;
                self.modes.cursor_blinks = blinks;
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn command(&mut self, parts: &[&[u8]], terminator: OscTerminator) {
        let Some(number) = parts.first() else {
            return;
        };
        match *number {
            // 0 sets both the window title and the icon name; 1 the icon name
            // alone, which this window has no separate place for; 2 the title.
            b"0" | b"1" | b"2" => {
                let Some(text) = parts.get(1) else {
                    return;
                };
                let text = String::from_utf8_lossy(text);
                let title: String = text
                    .chars()
                    .filter(|character| !character.is_control())
                    .take(256)
                    .collect();
                self.title = (!title.is_empty()).then_some(title);
            }
            // `OSC 7 ; file://<host>/<percent-encoded-path>`: shell working directory.
            b"7" => {
                let Some(body) = parts.get(1) else {
                    return;
                };
                if let Some(path) = parse_osc7_cwd(body) {
                    self.cwd = Some(path);
                }
            }
            // `OSC 8 ; params ; uri`: explicit hyperlinks (strictly http/https).
            b"8" => {
                let Some(body) = parts.get(1) else {
                    self.active_link = 0;
                    return;
                };
                let mut split = body.splitn(2, |&byte| byte == b';');
                let params = split.next().unwrap_or_default();
                let uri = split.next().unwrap_or_default();
                if uri.is_empty() {
                    self.active_link = 0;
                } else if let Some((validated, id)) = parse_osc8(params, uri) {
                    self.active_link = self.intern_link(validated, id);
                } else {
                    self.active_link = 0;
                }
            }
            // Dynamic colour queries (`OSC 10 ; ?` foreground, `OSC 11 ; ?` background).
            b"10" | b"11" if parts.get(1) == Some(&b"?".as_slice()) => {
                let palette = crate::theme::palette();
                let (code, argb) = if *number == b"10" {
                    (10, palette.foreground)
                } else {
                    (11, palette.background)
                };
                let channel = |shift: u32| u16::from(((argb >> shift) & 0xff) as u8) * 0x0101;
                let mut answer = format!(
                    "\x1b]{code};rgb:{:04x}/{:04x}/{:04x}",
                    channel(16),
                    channel(8),
                    channel(0)
                )
                .into_bytes();
                answer.extend_from_slice(terminator.bytes());
                self.reply(&answer);
            }
            // `OSC 133 ; A|B|C|D [; ...]`: FinalTerm semantic prompt marks.
            b"133" => {
                let Some(body) = parts.get(1) else {
                    return;
                };
                let kind = body.split(|&byte| byte == b';').next().unwrap_or_default();
                let flag = match kind {
                    b"A" => PROMPT_START,
                    b"B" => COMMAND_START,
                    b"C" => OUTPUT_START,
                    b"D" => COMMAND_FINISHED,
                    _ => 0,
                };
                if flag != 0 {
                    let row = self.cursor.row;
                    self.line_mut(row).mark_prompt(flag);
                }
            }
            _ => {}
        }
    }
}

fn local_hostname() -> &'static str {
    static HOST: OnceLock<String> = OnceLock::new();
    HOST.get_or_init(|| {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|text| text.trim().to_owned())
            .unwrap_or_default()
    })
}

fn parse_osc7_cwd(raw: &[u8]) -> Option<PathBuf> {
    if raw.is_empty() || raw.len() > MAX_OSC7_BYTES {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?;
    if text.chars().any(char::is_control) {
        return None;
    }
    let prefix = text.get(..7)?;
    if !prefix.eq_ignore_ascii_case("file://") {
        return None;
    }
    let rest = &text[7..];
    let slash = rest.find('/')?;
    let host = &rest[..slash];
    let local = local_hostname();
    let host_ok = host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || (!local.is_empty() && host.eq_ignore_ascii_case(local));
    if !host_ok {
        return None;
    }
    let encoded_path = &rest[slash..];
    let decoded = percent_decode_path(encoded_path.as_bytes())?;
    if decoded.contains(&0) {
        return None;
    }
    let path_str = String::from_utf8(decoded).ok()?;
    let path = PathBuf::from(path_str);
    path.is_absolute().then_some(path)
}

fn percent_decode_path(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_nibble(*bytes.get(i + 1)?)?;
            let lo = hex_nibble(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_osc8(params: &[u8], uri_bytes: &[u8]) -> Option<(String, Option<String>)> {
    let uri = std::str::from_utf8(uri_bytes).ok()?;
    if uri.is_empty()
        || uri.chars().count() > MAX_OSC8_URI_CHARS
        || uri.chars().any(char::is_control)
    {
        return None;
    }
    let scheme_len = if uri
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        8
    } else if uri
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        7
    } else {
        return None;
    };
    let after_scheme = &uri[scheme_len..];
    let host = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return None;
    }
    let mut id = None;
    if let Ok(params_str) = std::str::from_utf8(params) {
        for pair in params_str.split(':') {
            if let Some(value) = pair.strip_prefix("id=") {
                if !value.is_empty()
                    && value.chars().count() <= MAX_OSC8_ID_CHARS
                    && !value.chars().any(char::is_control)
                {
                    id = Some(value.to_owned());
                }
            }
        }
    }
    Some((uri.to_owned(), id))
}

fn charset_of(byte: u8) -> Charset {
    if byte == b'0' {
        Charset::Graphics
    } else {
        Charset::Ascii
    }
}

/// Wire version byte for carried-tab screens; bump on format changes so mismatched SeedTerm
/// versions reject rather than misread.
const CARRIED_SCREEN_VERSION: u8 = 3;

const MAX_CARRIED_ROWS: usize = 1 << 14;

impl Cursor {
    fn encode(&self, out: &mut crate::wire::Writer) {
        out.usize(self.row);
        out.usize(self.column);
        self.style.encode(out);
        for charset in self.charsets {
            out.bool(charset == Charset::Graphics);
        }
        out.usize(self.active);
        out.bool(self.pending_wrap);
    }

    fn decode(
        input: &mut crate::wire::Reader<'_>,
        columns: usize,
        rows: usize,
    ) -> crate::wire::Result<Self> {
        let row = input.usize()?;
        let column = input.usize()?;
        let style = Style::decode(input)?;
        let mut charsets = [Charset::Ascii; 2];
        for charset in &mut charsets {
            if input.bool()? {
                *charset = Charset::Graphics;
            }
        }
        let active = input.usize()?;
        let pending_wrap = input.bool()?;
        if row >= rows || column > columns || active > 1 {
            return Err(crate::wire::Malformed("a cursor off the screen"));
        }
        Ok(Self {
            row,
            column,
            style,
            charsets,
            active,
            pending_wrap,
        })
    }
}

impl Modes {
    fn encode(&self, out: &mut crate::wire::Writer) {
        for flag in [
            self.wrap,
            self.origin,
            self.insert,
            self.newline,
            self.cursor_visible,
            self.cursor_blinks,
            self.application_cursor,
            self.application_keypad,
            self.reverse_video,
            self.bracketed_paste,
            self.mouse_buttons,
            self.mouse_drag,
            self.mouse_motion,
            self.focus_events,
            self.alternate,
            self.synchronized_output,
        ] {
            out.bool(flag);
        }
        out.u8(match self.cursor_shape {
            CursorShape::Block => 0,
            CursorShape::Underline => 1,
            CursorShape::Bar => 2,
        });
        out.bool(self.mouse_encoding == MouseEncoding::Sgr);
        out.u8(self.kitty_keyboard);
        out.u8(self.modify_other_keys);
    }

    fn decode(input: &mut crate::wire::Reader<'_>) -> crate::wire::Result<Self> {
        let mut flags = [false; 16];
        for flag in &mut flags {
            *flag = input.bool()?;
        }
        let [wrap, origin, insert, newline, cursor_visible, cursor_blinks, application_cursor, application_keypad, reverse_video, bracketed_paste, mouse_buttons, mouse_drag, mouse_motion, focus_events, alternate, synchronized_output] =
            flags;
        let cursor_shape = match input.u8()? {
            0 => CursorShape::Block,
            1 => CursorShape::Underline,
            2 => CursorShape::Bar,
            _ => return Err(crate::wire::Malformed("a cursor shape there is none of")),
        };
        let mouse_encoding = if input.bool()? {
            MouseEncoding::Sgr
        } else {
            MouseEncoding::Legacy
        };
        let kitty_keyboard = input.u8()?;
        if kitty_keyboard & !KITTY_DISAMBIGUATE != 0 {
            return Err(crate::wire::Malformed("unknown keyboard protocol flags"));
        }
        let modify_other_keys = input.u8()?;
        if modify_other_keys > 2 {
            return Err(crate::wire::Malformed("an unknown modifyOtherKeys level"));
        }
        Ok(Self {
            wrap,
            origin,
            insert,
            newline,
            cursor_visible,
            cursor_blinks,
            cursor_shape,
            application_cursor,
            application_keypad,
            reverse_video,
            bracketed_paste,
            mouse_buttons,
            mouse_drag,
            mouse_motion,
            mouse_encoding,
            focus_events,
            alternate,
            synchronized_output,
            kitty_keyboard,
            modify_other_keys,
        })
    }
}

fn encode_marker(out: &mut crate::wire::Writer, marker: Option<(usize, usize)>) {
    out.option(marker, |out, (row, column)| {
        out.usize(row);
        out.usize(column);
    });
}

fn decode_marker(
    input: &mut crate::wire::Reader<'_>,
    rows: usize,
) -> crate::wire::Result<Option<(usize, usize)>> {
    let marker = input.option(|input| Ok((input.usize()?, input.usize()?)))?;
    if marker.is_some_and(|(row, _)| row >= rows) {
        return Err(crate::wire::Malformed("a mark off the screen"));
    }
    Ok(marker)
}

fn decode_lines(
    input: &mut crate::wire::Reader<'_>,
    count: usize,
    quota: &std::sync::Arc<Extensions>,
) -> crate::wire::Result<Vec<Line>> {
    let mut lines = Vec::with_capacity(count);
    for _ in 0..count {
        lines.push(Line::decode(input, quota)?);
    }
    Ok(lines)
}

/// Zero-copy tab-transfer snapshot via Line's CoW payload; taken on the draw thread while
/// O(scrollback) encoding runs on the sender thread.
pub struct ScreenSnapshot {
    columns: usize,
    rows: usize,
    /// Everything but the lines, already written.
    meta: Vec<u8>,
    lines: Vec<Line>,
    scrollback: Vec<Line>,
    stored: Option<Vec<Line>>,
}

impl ScreenSnapshot {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = crate::wire::Writer::default();
        out.u8(CARRIED_SCREEN_VERSION);
        out.usize(self.columns);
        out.usize(self.rows);
        out.bytes(&self.meta);
        for line in &self.lines {
            line.encode(&mut out);
        }
        out.usize(self.scrollback.len());
        for line in &self.scrollback {
            line.encode(&mut out);
        }
        out.option(self.stored.as_ref(), |out, stored| {
            out.usize(stored.len());
            for line in stored {
                line.encode(out);
            }
        });
        out.into_bytes()
    }
}

impl Screen {
    /// Capture full terminal state—screen, scrollback, hidden primary screen, modes, and in-flight
    /// parser position—for lossless tab transfer via Self::decode.
    #[must_use]
    pub fn snapshot(&self) -> ScreenSnapshot {
        let mut out = crate::wire::Writer::default();
        out.option(self.stored.as_ref(), |out, stored| {
            stored.cursor.encode(out);
            out.bool(stored.cursor_saved);
        });
        self.cursor.encode(&mut out);
        self.saved.encode(&mut out);
        self.saved_other.encode(&mut out);
        out.usize(self.top);
        out.usize(self.bottom);
        out.usize(self.tabs.len());
        for stop in &self.tabs {
            out.bool(*stop);
        }
        self.modes.encode(&mut out);
        out.option(self.title.as_deref(), crate::wire::Writer::str);
        out.usize(self.view);
        out.bool(self.reading_hold);
        out.u64(self.dropped);
        out.option(self.last_printed, crate::wire::Writer::char);
        out.str(&self.repeat_unit);
        encode_marker(&mut out, self.attachment);
        encode_marker(&mut out, self.prefix);
        out.bytes(&self.reply);
        out.bytes(&self.kitty_stack);
        out.bytes(&self.kitty_stack_other);
        out.option(
            self.cwd.as_deref().and_then(|p| p.to_str()),
            crate::wire::Writer::str,
        );
        out.usize(self.links.len());
        for (&id, target) in &self.links {
            out.u32(id);
            out.str(&target.uri);
            out.option(target.id.as_deref(), crate::wire::Writer::str);
        }
        out.u32(self.active_link);
        self.parser.encode(&mut out);
        ScreenSnapshot {
            columns: self.columns,
            rows: self.rows,
            meta: out.into_bytes(),
            lines: self.lines.clone(),
            scrollback: self.scrollback.iter().cloned().collect(),
            stored: self.stored.as_ref().map(|stored| stored.lines.clone()),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        self.snapshot().encode()
    }

    /// Decode a transferred screen with a fresh local identity (preventing stale draw confusion)
    /// and fresh extension quota pre-charged for its marks; errors on version mismatch or invalid
    /// data.
    pub fn decode(bytes: &[u8]) -> crate::wire::Result<Self> {
        use crate::wire::Malformed;
        let mut input = crate::wire::Reader::new(bytes);
        if input.u8()? != CARRIED_SCREEN_VERSION {
            return Err(Malformed(
                "written by a SeedTerm that writes screens differently",
            ));
        }
        let columns = input.usize()?;
        let rows = input.usize()?;
        if columns == 0
            || columns > crate::grid::MAX_CARRIED_COLUMNS
            || rows == 0
            || rows > MAX_CARRIED_ROWS
        {
            return Err(Malformed("a screen of no size, or of an impossible one"));
        }
        let mut screen = Self::new(columns, rows);
        let mut meta = crate::wire::Reader::new(input.bytes()?);
        let stored =
            meta.option(|meta| Ok((Cursor::decode(meta, columns, rows)?, meta.bool()?)))?;
        screen.cursor = Cursor::decode(&mut meta, columns, rows)?;
        screen.saved = Cursor::decode(&mut meta, columns, rows)?;
        screen.saved_other = Cursor::decode(&mut meta, columns, rows)?;
        screen.top = meta.usize()?;
        screen.bottom = meta.usize()?;
        if screen.top > screen.bottom || screen.bottom >= rows {
            return Err(Malformed("a scrolling region off the screen"));
        }
        let stops = meta.count(1)?;
        if stops != columns {
            return Err(Malformed("tab stops for another width"));
        }
        screen.tabs = (0..stops)
            .map(|_| meta.bool())
            .collect::<crate::wire::Result<_>>()?;
        screen.modes = Modes::decode(&mut meta)?;
        screen.title = meta.option(crate::wire::Reader::string)?;
        let view = meta.usize()?;
        screen.reading_hold = meta.bool()?;
        screen.dropped = meta.u64()?;
        screen.last_printed = meta.option(crate::wire::Reader::char)?;
        let repeat = meta.string()?;
        if repeat.len() > 1024 {
            return Err(Malformed("a repeated character longer than is kept"));
        }
        screen.attachment = decode_marker(&mut meta, rows)?;
        screen.prefix = decode_marker(&mut meta, rows)?;
        let reply = meta.bytes()?;
        if reply.len() > MAX_REPLY_BYTES {
            return Err(Malformed("more answers than are held"));
        }
        screen.reply = reply.to_vec();
        let kitty_stack = meta.bytes()?;
        let kitty_stack_other = meta.bytes()?;
        if kitty_stack.len() > MAX_KITTY_STACK
            || kitty_stack_other.len() > MAX_KITTY_STACK
            || kitty_stack
                .iter()
                .chain(kitty_stack_other)
                .any(|&flags| flags & !KITTY_DISAMBIGUATE != 0)
        {
            return Err(Malformed("an invalid keyboard protocol stack"));
        }
        if screen.modes.kitty_keyboard != kitty_stack.last().copied().unwrap_or(0) {
            return Err(Malformed("keyboard protocol flags do not match stack"));
        }
        screen.kitty_stack = kitty_stack.to_vec();
        screen.kitty_stack_other = kitty_stack_other.to_vec();
        screen.cwd = match meta.option(crate::wire::Reader::string)? {
            Some(path) => {
                let path = PathBuf::from(path);
                if !path.is_absolute() {
                    return Err(Malformed("a relative working directory"));
                }
                Some(path)
            }
            None => None,
        };
        let link_count = meta.bounded(12, MAX_SCREEN_LINKS)?;
        let mut max_link_id = 0_u32;
        for _ in 0..link_count {
            let id = meta.u32()?;
            let uri = meta.string()?;
            let link_id = meta.option(crate::wire::Reader::string)?;
            if id == 0
                || screen.links.contains_key(&id)
                || parse_osc8(&[], uri.as_bytes()).is_none()
            {
                return Err(Malformed("an invalid carried hyperlink target"));
            }
            if let Some(ref value) = link_id {
                if value.is_empty()
                    || value.chars().count() > MAX_OSC8_ID_CHARS
                    || value.chars().any(char::is_control)
                {
                    return Err(Malformed("an invalid carried hyperlink id"));
                }
            }
            max_link_id = max_link_id.max(id);
            screen.links.insert(id, LinkTarget { uri, id: link_id });
        }
        let active_link = meta.u32()?;
        if active_link != 0 && !screen.links.contains_key(&active_link) {
            return Err(Malformed("active hyperlink missing from table"));
        }
        screen.active_link = active_link;
        screen.next_link_id = max_link_id.wrapping_add(1).max(1);
        screen.parser = Parser::decode(&mut meta)?;
        meta.finish()?;

        let quota = screen.extension_quota.clone();
        screen.lines = decode_lines(&mut input, rows, &quota)?;
        let kept = input.bounded(1, SCROLLBACK_LIMIT)?;
        screen.scrollback = decode_lines(&mut input, kept, &quota)?.into();
        let hidden = input.option(|input| {
            let count = input.usize()?;
            if count != rows {
                return Err(Malformed("a hidden screen of another height"));
            }
            decode_lines(input, count, &quota)
        })?;
        input.finish()?;
        for line in screen
            .lines
            .iter()
            .chain(screen.scrollback.iter())
            .chain(hidden.iter().flatten())
        {
            if line
                .link_spans()
                .iter()
                .any(|span| !screen.links.contains_key(&span.id))
            {
                return Err(Malformed("line references unknown hyperlink id"));
            }
        }
        screen.stored = match (stored, hidden) {
            (Some((cursor, cursor_saved)), Some(lines)) => Some(StoredScreen {
                lines,
                cursor,
                cursor_saved,
            }),
            (None, None) => None,
            _ => return Err(Malformed("a hidden screen without its cursor")),
        };
        if screen.modes.alternate != screen.stored.is_some() {
            return Err(Malformed("an alternate screen without the screen it hides"));
        }
        screen.view = view.min(screen.scrollback.len());
        screen.extension_quota.charge(repeat.capacity());
        screen.repeat_unit = repeat;
        screen.dirty = true;
        Ok(screen)
    }
}

#[cfg(test)]
mod tests {
    use super::{CursorShape, MouseTracking, Position, Screen, SCROLLBACK_LIMIT};
    use crate::colour::{Attributes, Colour};

    fn terminal(cols: usize, rows: usize) -> Screen {
        Screen::new(cols, rows)
    }
    fn feed(screen: &mut Screen, text: &str) {
        screen.feed(text.as_bytes());
    }
    fn run(cols: usize, rows: usize, text: &str) -> Screen {
        let mut s = Screen::new(cols, rows);
        s.feed(text.as_bytes());
        s
    }
    fn row(screen: &Screen, index: usize) -> String {
        screen
            .visible_line(index)
            .map(|l| l.text(0, l.columns()))
            .unwrap_or_default()
    }
    fn rows(screen: &Screen) -> Vec<String> {
        (0..screen.rows).map(|i| row(screen, i)).collect()
    }
    fn assert_same_screen(a: &Screen, b: &Screen) {
        assert_eq!((&a.lines, &a.scrollback), (&b.lines, &b.scrollback));
        assert_eq!(
            (a.cursor_position(), a.cursor.style),
            (b.cursor_position(), b.cursor.style)
        );
    }

    #[test]
    fn budgeted_feed_resets_rep_and_work_charges() {
        let mut s = run(4, 2, "\x1b[?7lab界\u{301}");
        let before = s.lines.clone();
        assert_eq!(row(&s, 0), "ab界\u{301}");
        feed(&mut s, "\x1b[b");
        assert_eq!(s.lines, before);
        let s = run(4, 2, "\x1b[?7l界\u{301}\x1b[2b");
        assert_eq!(
            (row(&s, 0), s.line(1).unwrap().text(0, 4)),
            ("界\u{301}界\u{301}".into(), "".into())
        );

        // Budgeted feed holds exact suffix after REP and preserves parser state.
        let bytes = "é\x1b[90b\x1b[31m東tail".as_bytes();
        let whole = run(10, 4, "é\x1b[90b\x1b[31m東tail");
        for split in 0..=bytes.len() {
            let mut sliced = terminal(10, 4);
            for piece in [&bytes[..split], &bytes[split..]] {
                let mut offset = 0;
                while offset < piece.len() {
                    let (n, work) = sliced.feed_within(&piece[offset..], 8);
                    assert!(n > 0 && work <= 98);
                    offset += n;
                }
            }
            assert_same_screen(&sliced, &whole);
        }
        let mut sliced = terminal(10, 4);
        assert_eq!(sliced.feed_within(b"a\x1b[90b\x1b[31mz", 8), (6, 96));
        assert_eq!(sliced.cursor.style, crate::colour::Style::PLAIN);

        // Resets preserve charged bytes across budget and parser boundaries.
        let bytes = b"\x1bc\x1bc\x1bc\x1bc";
        for split in 0..=bytes.len() {
            for budget in 1..=bytes.len() + 1 {
                let mut s = terminal(4, 2);
                for piece in [&bytes[..split], &bytes[split..]] {
                    assert_eq!(s.feed_within(piece, 0), (0, 0));
                    let mut off = 0;
                    while off < piece.len() {
                        let (n, work) = s.feed_within(&piece[off..], budget);
                        let resets = piece[off..off + n].iter().filter(|&&b| b == b'c').count();
                        assert!(n > 0 && n <= budget && work == n + resets && work <= budget + 1);
                        off += n;
                    }
                }
                assert_eq!((s.dropped, rows(&s)), (8, vec!["".into(), "".into()]));
            }
        }

        // Resets keep REP charges and resume exact Unicode suffix.
        let text = "é\x1b[90b\x1bc\x1bc\x1b[31m東\x1b[2b\u{301}tail";
        let (bytes, whole) = (text.as_bytes(), run(10, 4, text));
        for split in 0..=bytes.len() {
            for budget in [1, 2, 7, bytes.len() + 100] {
                let (mut s, mut total) = (terminal(10, 4), 0);
                for piece in [&bytes[..split], &bytes[split..]] {
                    let mut off = 0;
                    while off < piece.len() {
                        let (n, work) = s.feed_within(&piece[off..], budget);
                        assert!(n > 0 && n <= budget && work >= n && work <= budget + 95);
                        off += n;
                        total += work;
                    }
                }
                assert_eq!(total, bytes.len() + 90 + 4 + 10);
                assert_same_screen(&s, &whole);
                assert_eq!(
                    (s.dropped, &s.repeat_unit),
                    (whole.dropped, &whole.repeat_unit)
                );
            }
        }

        // Bulk edits charge by cells touched; stacked marks charge copies; ordinary text charges bytes.
        const BULK: &[&str] = &[
            "\x1b[2J",
            "\x1b[J",
            "\x1b[H\x1b[J",
            "\x1b[24;80H\x1b[1J",
            "\x1b#8",
            "\x1b[24S",
            "\x1b[24T",
            "\x1b[24L",
            "\x1b[24M",
            "\x1bc",
            "\x1b[?1049h\x1b[?1049l",
            "\x1b[?3h",
        ];
        for &seq in BULK {
            let stream = seq.repeat(4000 / seq.len());
            let (n, work) = terminal(80, 24).feed_within(stream.as_bytes(), 2000);
            assert!(
                n > 0 && work >= 2000 && n * 2 <= 2000 && work <= 2000 + 80 * 24 + seq.len(),
                "{seq:?}"
            );
        }
        let stacked = format!("e{}", "\u{301}".repeat(500)).repeat(8);
        let (n, work) = terminal(80, 24).feed_within(stacked.as_bytes(), 20_000);
        assert!(n > 0 && work >= 20_000 && n * 2 <= 20_000);
        for stream in [
            "e\u{301}a\u{300}\u{323} ".repeat(400),
            "a line of ordinary output\r\n\x1b[K\x1b[3X".repeat(200),
        ] {
            assert_eq!(
                terminal(80, 24).feed_within(stream.as_bytes(), 2000),
                (2000, 2000)
            );
        }
    }

    #[test]
    fn ansi_editing_cursor_wrap_tabs_charset_and_reset_table() {
        struct C(
            &'static str,
            (usize, usize),
            &'static str,
            &'static [&'static str],
            Option<(usize, usize)>,
        );
        const CASES: &[C] = &[
            C(
                "text cursor",
                (10, 3),
                "abc",
                &["abc", "", ""],
                Some((0, 3)),
            ),
            C("cr and lf", (10, 3), "ab\rc\nd", &["cb", " d", ""], None),
            C(
                "pending wrap",
                (4, 3),
                "abcd",
                &["abcd", "", ""],
                Some((0, 3)),
            ),
            C("wrap next char", (4, 3), "abcde", &["abcd", "e", ""], None),
            C(
                "bs cancels wrap",
                (4, 3),
                "abcd\u{8}X",
                &["abcX", "", ""],
                None,
            ),
            C(
                "autowrap off",
                (4, 3),
                "\x1b[?7labcdefg",
                &["abcg", "", ""],
                None,
            ),
            C(
                "tabs & back-tab",
                (20, 2),
                "a\tb\tc\x1b[2Z",
                &["a       b       c", ""],
                Some((0, 8)),
            ),
            C(
                "cleared tabs",
                (20, 2),
                "\x1b[3ga\tb",
                &["a                  b", ""],
                Some((0, 19)),
            ),
            C(
                "custom tab",
                (20, 2),
                "\x1b[3g\x1b[5G\x1bH\x1b[1G\tX",
                &["    X", ""],
                Some((0, 5)),
            ),
            C(
                "cursor move",
                (10, 4),
                "\x1b[2;5H",
                &["", "", "", ""],
                Some((1, 4)),
            ),
            C(
                "clamp max",
                (10, 4),
                "\x1b[99;99H",
                &["", "", "", ""],
                Some((3, 9)),
            ),
            C(
                "clamp min",
                (10, 4),
                "\x1b[99;99H\x1b[99A\x1b[99D",
                &["", "", "", ""],
                Some((0, 0)),
            ),
            C(
                "EL 0",
                (10, 2),
                "abcdefghij\x1b[1;5H\x1b[0K",
                &["abcd", ""],
                None,
            ),
            C(
                "EL 1",
                (10, 2),
                "abcdefghij\x1b[1;5H\x1b[1K",
                &["     fghij", ""],
                None,
            ),
            C("EL 2", (10, 2), "abcdefghij\x1b[2K", &["", ""], None),
            C(
                "ED 0",
                (4, 3),
                "aaaa\r\nbbbb\r\ncccc\x1b[2;3H\x1b[0J",
                &["aaaa", "bb", ""],
                None,
            ),
            C(
                "ED 2",
                (4, 3),
                "aaaa\r\nbbbb\r\ncccc\x1b[2J",
                &["", "", ""],
                None,
            ),
            C(
                "ICH",
                (8, 1),
                "abcdefgh\x1b[1;3H\x1b[2@",
                &["ab  cdef"],
                None,
            ),
            C(
                "DCH",
                (8, 1),
                "abcdefgh\x1b[1;3H\x1b[2@\x1b[2P",
                &["abcdef"],
                None,
            ),
            C(
                "ECH",
                (8, 1),
                "abcdefgh\x1b[1;3H\x1b[2@\x1b[2P\x1b[1;2H\x1b[3X",
                &["a   ef"],
                None,
            ),
            C(
                "IL",
                (4, 4),
                "aaaa\r\nbbbb\r\ncccc\r\ndddd\x1b[2;1H\x1b[1L",
                &["aaaa", "", "bbbb", "cccc"],
                None,
            ),
            C(
                "DL",
                (4, 4),
                "aaaa\r\nbbbb\r\ncccc\r\ndddd\x1b[2;1H\x1b[1L\x1b[2;1H\x1b[2M",
                &["aaaa", "cccc", "", ""],
                None,
            ),
            C(
                "origin",
                (6, 6),
                "\x1b[3;5r\x1b[?6h\x1b[1;1HX\x1b[9;1HY",
                &["", "", "X", "", "Y", ""],
                None,
            ),
            C(
                "RI down",
                (4, 3),
                "aaa\r\nbbb\r\nccc\x1b[1;1H\x1bM",
                &["", "aaa", "bbb"],
                None,
            ),
            C(
                "DECSC/RC",
                (10, 4),
                "\x1b[3;7H\x1b7\x1b[1;1H\x1b8",
                &["", "", "", ""],
                Some((2, 6)),
            ),
            C(
                "CSI s/u",
                (10, 4),
                "\x1b[2;3H\x1b[s\x1b[1;1H\x1b[u",
                &["", "", "", ""],
                Some((1, 2)),
            ),
            C(
                "DEC G0",
                (6, 1),
                "\x1b(0lqk\x1b(Bx",
                &["\u{250c}\u{2500}\u{2510}x"],
                None,
            ),
            C("SO/SI G1", (6, 1), "\x1b)0\x0eq\x0fq", &["\u{2500}q"], None),
            C("REP", (10, 1), "-\x1b[4b", &["-----"], None),
            C(
                "wide wrap",
                (4, 2),
                "a\u{6f22}\u{5b57}",
                &["a\u{6f22}", "\u{5b57}"],
                None,
            ),
            C("wide over", (6, 1), "\u{6f22}!\x1b[1;1HX", &["X !"], None),
            C(
                "comb col",
                (6, 1),
                "e\u{301}f",
                &["e\u{301}f"],
                Some((0, 2)),
            ),
            C(
                "IRM",
                (8, 1),
                "abcdef\x1b[1;1H\x1b[4hXY",
                &["XYabcdef"],
                None,
            ),
            C("DECALN", (4, 2), "\x1b#8", &["EEEE", "EEEE"], None),
            C("LF no LNM", (8, 3), "ab\nc", &["ab", "  c", ""], None),
            C("LF LNM", (8, 3), "\x1b[20hab\nc", &["ab", "c", ""], None),
        ];
        for &C(name, (cols, h), input, exp, cur) in CASES {
            let s = run(cols, h, input);
            assert_eq!(rows(&s), exp, "rows for {name}");
            if let Some((r, column)) = cur {
                assert_eq!(
                    s.cursor_position(),
                    Position { row: r, column },
                    "cursor for {name}"
                );
            }
        }
        assert!(run(4, 3, "abcde").line(0).unwrap().wrapped);
        let ris = run(8, 3, "\x1b]0;named\x07\x1b[31mtext\x1b[?7l\x1b[2;4r\x1bc");
        assert_eq!((rows(&ris), ris.modes.wrap), (vec!["".into(); 3], true));
        assert_eq!(
            (ris.title.as_deref(), ris.cursor_position()),
            (Some("named"), Position { row: 0, column: 0 })
        );
        let soft = run(8, 3, "keep\x1b[?7l\x1b[!p");
        assert_eq!((row(&soft, 0), soft.modes.wrap), ("keep".into(), true));

        // Counted forward/backward tabs and saturated margin edge cases.
        const TABS: &[(&str, usize)] = &[
            ("\x1b[I", 8),
            ("\x1b[0I", 8),
            ("\x1b[2I", 16),
            ("\x1b[65535I", 19),
            ("\x1b[20G\x1b[Z", 16),
            ("\x1b[20G\x1b[0Z", 16),
            ("\x1b[20G\x1b[2Z", 8),
            ("\x1b[20G\x1b[65535Z", 0),
            ("\x1b[3g\x1b[4G\x1bH\x1b[12G\x1bH\r\x1b[2I", 11),
            ("\x1b[3g\x1b[4G\x1bH\x1b[12G\x1bH\x1b[20G\x1b[2Z", 3),
            ("\x1b[3g\x1b[65535I", 19),
            ("\x1b[3g\x1b[20G\x1b[65535Z", 0),
        ];
        for &(seq, col) in TABS {
            let s = run(20, 2, seq);
            assert_eq!(
                (s.cursor.column, s.cursor.pending_wrap, s.dirty),
                (col, false, true),
                "{seq:?}"
            );
        }
        for cols in [1, 20] {
            let mut s = terminal(cols, 2);
            (s.cursor.column, s.cursor.pending_wrap, s.dirty) = (cols - 1, true, false);
            s.forward_tab(usize::MAX);
            assert_eq!(
                (s.cursor.column, s.cursor.pending_wrap, s.dirty),
                (cols - 1, false, true)
            );
            s.backward_tab(usize::MAX);
            assert_eq!(s.cursor.column, 0);
            (s.cursor.pending_wrap, s.dirty) = (true, false);
            s.backward_tab(0);
            assert!(!s.cursor.pending_wrap && s.dirty);
        }
    }

    #[test]
    fn sgr_colours_attributes_modes_titles_replies_and_noise() {
        let s = run(20, 1, "\x1b[31ma\x1b[38;5;123mb\x1b[38;2;10;20;30mc\x1b[38:2::40:50:60md\x1b[38:5:9me\x1b[48;5;4m\x1b[102mf\x1b[0mg");
        let line = s.line(0).unwrap();
        for (col, fg) in [
            (0, Colour::Indexed(1)),
            (1, Colour::Indexed(123)),
            (2, Colour::Rgb(10, 20, 30)),
            (3, Colour::Rgb(40, 50, 60)),
            (4, Colour::Indexed(9)),
            (6, Colour::Default),
        ] {
            assert_eq!(line.cell(col).style.foreground, fg, "col {col}");
        }
        assert_eq!(
            (line.cell(5).style.background, line.cell(6).style.background),
            (Colour::Indexed(10), Colour::Default)
        );

        let s = run(20, 1, "\x1b[1;3;4ma\x1b[22mb\x1b[24mc");
        let a = |c, flag| s.line(0).unwrap().cell(c).style.attributes.holds(flag);
        assert!(a(0, Attributes::BOLD) && a(0, Attributes::ITALIC) && a(0, Attributes::UNDERLINE));
        assert!(
            !a(1, Attributes::BOLD) && a(1, Attributes::ITALIC) && !a(2, Attributes::UNDERLINE)
        );
        assert_eq!(
            run(6, 2, "\x1b[41m\x1b[2J")
                .line(0)
                .unwrap()
                .cell(3)
                .style
                .background,
            Colour::Indexed(1)
        );

        let mut s = run(10, 1, "\x1b]0;A shell\x07");
        assert_eq!(s.title.as_deref(), Some("A shell"));
        for term in ["\x07", "\x1b\\"] {
            for cmd in [0, 1, 2] {
                feed(&mut s, &format!("\x1b]{cmd};build;test{term}"));
                assert_eq!(s.title.as_deref(), Some("build;test"));
            }
        }
        feed(&mut s, "\x1b]2;\x07");
        assert_eq!(s.title, None);

        const REPLIES: &[((usize, usize), &str, &[u8])] = &[
            ((20, 5), "\x1b[3;7H\x1b[6n", b"\x1b[3;7R"),
            ((20, 5), "\x1b[5n", b"\x1b[0n"),
            ((20, 8), "\x1b[3;6r\x1b[?6h\x1b[1;1H\x1b[6n", b"\x1b[1;1R"),
            ((10, 2), "\x1b[c", b"\x1b[?62;22c"),
            ((10, 2), "\x1b[>c", b"\x1b[>0;100;0c"),
        ];
        for &((cols, h), input, expected) in REPLIES {
            let mut s = run(cols, h, input);
            assert_eq!(s.take_reply(), expected, "{input:?}");
            assert!(s.take_reply().is_empty());
        }
        let mut capped = terminal(10, 2);
        for _ in 0..20_000 {
            feed(&mut capped, "\x1b[6n");
        }
        assert!(capped.take_reply().len() <= 64 * 1024);

        let mut s = terminal(8, 2);
        assert!(!s.bell);
        feed(
            &mut s,
            "\x07\x1b[?25l\x1b[?1h\x1b[?2004h\x1b[?1000h\x1b[?1006h",
        );
        assert!(
            s.bell
                && !s.modes.cursor_visible
                && s.modes.application_cursor
                && s.modes.bracketed_paste
        );
        assert_eq!(s.modes.mouse(), MouseTracking::Buttons);
        feed(&mut s, "\x1b[?1002h");
        assert_eq!(s.modes.mouse(), MouseTracking::Drag);
        feed(&mut s, "\x1b[?1002l\x1b[?25h");
        assert_eq!(
            (s.modes.mouse(), s.modes.cursor_visible),
            (MouseTracking::Buttons, true)
        );
        feed(&mut s, "\x1b[5 q");
        assert_eq!(
            (s.modes.cursor_shape, s.modes.cursor_blinks),
            (CursorShape::Bar, true)
        );
        feed(&mut s, "\x1b[2 q");
        assert_eq!(
            (s.modes.cursor_shape, s.modes.cursor_blinks),
            (CursorShape::Block, false)
        );

        let mut noisy = terminal(20, 6);
        const NOISE: &[&[u8]] = &[
            b"\x1b[",
            b"999999999999;9999m",
            b"\x1b[?99999h",
            b"\xff\xfe",
            b"\x1b]",
            b"52;c;",
            b"\x07",
            b"\x1b#9",
            b"\x1b[6;3r",
            b"\x1b[99;99H",
            b"\x1bP+q\x1b\\",
            b"\x1b_z\x1b\\",
            b"\x1b[38;2;m",
            b"\x1b[m",
        ];
        for _ in 0..50 {
            for piece in NOISE {
                noisy.feed(piece);
            }
        }
        assert_eq!(noisy.rows, 6);
        assert!((0..noisy.rows).all(|i| noisy.visible_line(i).unwrap().columns() == noisy.columns));
        assert!(noisy.cursor_position().column < noisy.columns);
    }

    #[test]
    fn unicode_clusters_prefixes_attachments_and_extension_quota() {
        let text = "cafe\u{301}\u{308}.txt";
        for split in 0..=text.len() {
            let mut s = terminal(12, 2);
            s.feed(&text.as_bytes()[..split]);
            s.feed(&text.as_bytes()[split..]);
            assert_eq!((row(&s, 0), s.cursor_position().column), (text.into(), 8));
            s.resize(3, 2);
            s.resize(12, 2);
            assert_eq!(row(&s, 0), text);
        }
        let mut s = run(10, 2, "e\u{301}\x1b[2b");
        for (seq, exp) in [
            ("", "e\u{301}e\u{301}e\u{301}"),
            ("\x1b[1;1H\x1b[P", "e\u{301}e\u{301}"),
            ("\x1b[@", " e\u{301}e\u{301}"),
            ("\x1b[2J", ""),
        ] {
            feed(&mut s, seq);
            assert_eq!(row(&s, 0), exp);
        }
        assert_eq!(rows(&run(2, 2, "漢\u{301}x")), ["漢\u{301}", "x"]);
        assert_eq!(
            rows(&run(10, 2, "\u{301}e\r\n\u{308}f")),
            ["\u{301}e", "\u{308}f"]
        );

        let mut s = run(10, 2, "\u{301}");
        let (snap, avail) = (s.lines[0].clone(), s.extension_quota.available());
        feed(&mut s, "e\x1b[2b");
        assert_eq!(
            (snap.text(0, 10), row(&s, 0)),
            ("\u{301}".into(), "\u{301}e\u{301}e\u{301}e".into())
        );
        assert!(s.extension_quota.available() < avail);
        assert_eq!(row(&run(10, 2, "\u{301}\x1b[C\x1b[Dx"), 0), "x");

        // Unicode prefixes follow history recovery & keep snapshot/repeat text.
        for (cols, height) in [(10, 3), (10, 5), (6, 6)] {
            for base in ["e", "界"] {
                let mut s = run(10, 2, "one\r\ntwo\r\nthree\r\nfour\r\n\u{301}\u{308}");
                let (snap, avail) = (s.lines[1].clone(), s.extension_quota.available());
                s.resize(cols, height);
                let target = s.cursor.row;
                assert_eq!(
                    (s.prefix, s.extension_quota.available()),
                    (Some((target, 0)), avail)
                );
                feed(&mut s, base);
                let cluster = format!("\u{301}\u{308}{base}");
                assert_eq!(
                    (s.lines[target].text(0, cols), &s.repeat_unit),
                    (cluster.clone(), &cluster)
                );
                assert_eq!(
                    (s.prefix, snap.text(0, 10)),
                    (None, "\u{301}\u{308}".into())
                );
                feed(&mut s, "\x1b[b");
                assert_eq!(s.lines[target].text(0, cols), cluster.repeat(2));
                assert!(
                    s.extension_quota.available() < avail && s.take_extension_notice().is_none()
                );
            }
        }

        // Attachments follow growth and cursor-relative shrinking; resize retires clamped targets.
        for base in [" ", "e", "界"] {
            let mut s = run(10, 2, "old\r\nnew\r\n");
            feed(&mut s, base);
            s.resize(10, 4);
            assert_eq!(s.attachment, Some((2, 0)));
            feed(&mut s, "\u{301}");
            let exp = format!("{base}\u{301}");
            assert_eq!(
                (s.lines[2].text(0, 10), s.prefix, s.repeat_unit),
                (exp.clone(), None, exp)
            );
        }
        for r in [0, 1, 2] {
            let mut s = run(10, 3, &format!("A\r\nB\r\nC\x1b[{};1H\x1b[K\u{301}", r + 1));
            s.resize(10, 1);
            assert_eq!(s.prefix, Some((0, 0)));
            feed(&mut s, "e");
            assert_eq!(s.lines[0].text(0, 10), "\u{301}e");
        }
        let mut s = run(6, 2, "\x1b[6G\u{301}");
        s.resize(3, 3);
        assert!(s.prefix.is_none() && s.attachment.is_none());
        s.resize(6, 3);
        feed(&mut s, "x");
        assert_eq!(s.lines[0].cluster(2).scalars().collect::<String>(), "x");
        assert!(s.lines[0].leading(5));

        let mut s = run(4, 2, "abcd");
        s.resize(8, 3);
        assert!(s.attachment.is_none() && !s.cursor.pending_wrap);
        feed(&mut s, "\u{301}");
        assert_eq!(s.lines[0].text(0, 8), "abc\u{301}d");

        let mut s = run(4, 2, "ab界");
        s.resize(8, 3);
        assert_eq!(s.attachment, Some((0, 2)));
        feed(&mut s, "\u{301}");
        assert_eq!(s.lines[0].text(0, 8), "ab界\u{301}");

        // Extension quota release on erase and notice re-arming only after success.
        let mut s = terminal(8, 2);
        std::sync::Arc::get_mut(&mut s.extension_quota)
            .unwrap()
            .limit = 128;
        feed(&mut s, &format!("e{}", "\u{301}".repeat(80)));
        assert_eq!(
            s.take_extension_notice(),
            Some(super::Notice::ExtensionsRefused)
        );
        assert_eq!(s.take_extension_notice(), None);
        let (before, cur) = (row(&s, 0), s.cursor_position());
        feed(&mut s, "\u{301}");
        assert_eq!(
            (row(&s, 0), s.cursor_position(), s.take_extension_notice()),
            (before, cur, None)
        );
        feed(&mut s, "\x1b[2J\x1b[He\u{308}");
        assert_eq!(row(&s, 0), "e\u{308}");
        feed(&mut s, &"\u{301}".repeat(80));
        assert_eq!(
            s.take_extension_notice(),
            Some(super::Notice::ExtensionsRefused)
        );
        feed(&mut s, "\x1b[2J");
        s.clear_repeat();
        assert_eq!(s.extension_quota.available(), 128);
    }

    #[test]
    fn alternate_screen_scrollback_limits_and_reading_holds() {
        let s = run(4, 2, "one\r\ntwo\r\nthree\r\n");
        assert!(s.maximum_view() >= 2 && s.line(0).map(|l| l.text(0, 4)).as_deref() == Some("one"));
        let s = run(4, 4, "\x1b[2;4r\x1b[4;1Ha\nb\nc\nd");
        assert_eq!((s.maximum_view(), row(&s, 0)), (0, "".into()));

        let mut s = run(6, 2, "hello\r\nthere\x1b[?1049h");
        assert_eq!(rows(&s), ["", ""]);
        feed(&mut s, "\x1b[1;1Hfull\x1b[?1049l");
        assert_eq!(rows(&s), ["hello", "there"]);
        assert_eq!(s.cursor_position(), Position { row: 1, column: 5 });

        let mut s = run(4, 2, &format!("\x1b[?1049h{}", "line\r\n".repeat(10)));
        assert_eq!(s.maximum_view(), 0);
        feed(&mut s, "\x1b[?1049l");
        assert_eq!(s.maximum_view(), 0);

        let s = run(4, 2, &"x\r\n".repeat(SCROLLBACK_LIMIT + 100));
        assert_eq!(
            (s.maximum_view(), s.total_rows()),
            (SCROLLBACK_LIMIT, SCROLLBACK_LIMIT + 2)
        );

        let mut s = terminal(6, 3);
        for i in 0..20 {
            feed(&mut s, &format!("line{i}\r\n"));
        }
        s.scroll_view(5);
        let standing = row(&s, 0);
        assert!(!s.at_bottom());
        feed(&mut s, "more\r\nmore\r\n");
        assert_eq!(row(&s, 0), standing);
        s.scroll_view(isize::MAX);
        assert_eq!(s.view, s.maximum_view());
        s.scroll_view(isize::MIN);
        assert!(s.at_bottom());
        s.scroll_view(10);
        feed(&mut s, "\x1b[3J");
        assert_eq!((s.maximum_view(), s.at_bottom()), (0, true));

        // Output at scrollback limit preserves reader lines and pins top to oldest retained line.
        let fill_limit = || {
            let mut s = terminal(16, 3);
            for i in 0..SCROLLBACK_LIMIT + 100 {
                feed(&mut s, &format!("line{i}\r\n"));
            }
            s
        };
        for view in [1, 5] {
            let mut s = fill_limit();
            s.scroll_view(view);
            let (standing, number) = (rows(&s), s.number_of(s.first_visible_row()));
            for i in 0..10 {
                feed(&mut s, &format!("more{i}\r\n"));
                assert!(
                    !s.at_bottom()
                        && rows(&s) == standing
                        && s.number_of(s.first_visible_row()) == number,
                    "view {view}"
                );
            }
        }
        let mut s = fill_limit();
        s.scroll_view(isize::MAX);
        for _ in 0..10 {
            let (next_oldest, number) = (row(&s, 1), s.number_of(s.first_visible_row()));
            feed(&mut s, "more\r\n");
            assert_eq!((s.view, s.first_visible_row()), (SCROLLBACK_LIMIT, 0));
            assert_eq!(
                (row(&s, 0), s.number_of(s.first_visible_row())),
                (next_oldest, number + 1)
            );
        }

        // Live-edge reading hold survives output/resize/bottom scroll and resets on terminal reset.
        let mut s = run(12, 3, "one\r\ntwo\r\nthree");
        s.anchor_view();
        let standing = rows(&s);
        feed(&mut s, "\r\nfour\r\nfive");
        assert_eq!(rows(&s), standing);
        s.resize(12, 8);
        assert_eq!((s.view, s.following()), (0, false));
        s.scroll_view(isize::MIN);
        assert!(!s.following());
        feed(&mut s, "\r\nsix\r\nseven\r\neight\r\nnine");
        assert!(!s.following() && s.scroll_to_bottom() && s.following());
        for reset in ["\x1b[3J", "\x1bc", "\x1b[!p", "\x1b[?1049h\x1b[?1049l"] {
            let mut s = terminal(12, 3);
            assert!(s.following());
            s.anchor_view();
            assert!(!s.following());
            feed(&mut s, reset);
            assert!(s.following(), "{reset:?}");
        }
    }

    #[test]
    fn resizing_hidden_history_and_primary_across_alternate_modes() {
        let mut s = run(10, 2, "one\r\ntwo\r\nthree\r\nfour");
        assert_eq!(rows(&s), ["three", "four"]);
        s.resize(10, 4);
        assert_eq!(rows(&s), ["one", "two", "three", "four"]);
        s.resize(10, 2);
        assert_eq!(rows(&s), ["three", "four"]);

        let mut s = run(10, 2, "abcdefghij");
        s.resize(5, 2);
        assert_eq!(
            (row(&s, 0), s.columns, s.cursor_position().column),
            ("abcde".into(), 5, 4)
        );
        s.resize(10, 2);
        assert_eq!(row(&s, 0), "abcdefghij");

        let mut s = run(10, 2, "abcdefghij\r\nsecond\r\nthird");
        s.resize(5, 2);
        s.resize(10, 2);
        assert_eq!(s.line(0).unwrap().text(0, 10), "abcdefghij");
        feed(&mut s, "\x1b[?1049h");
        s.resize(5, 2);
        s.resize(10, 2);
        feed(&mut s, "\x1b[?1049l");
        assert_eq!(row(&s, 0), "second");

        // Hidden primary resize matches active primary across modes 47, 1047, 1049.
        let plans: [&[(usize, usize)]; 3] = [
            &[(10, 2)],
            &[(5, 2), (10, 4), (7, 1), (10, 3)],
            &[(5, 3), (10, 3)],
        ];
        for mode in [47, 1047, 1049] {
            for r in [0, 1, 2] {
                for sizes in plans {
                    let seed = format!("Aaaa\r\nBbbb\r\nCccc\x1b[{};3H", r + 1);
                    let (mut reference, mut s) = (run(10, 3, &seed), run(10, 3, &seed));
                    let snap = s.lines[2].clone();
                    feed(
                        &mut s,
                        &format!("\x1b[?{mode}h\x1b[Halt\r\ndrawing\x1b[?{mode}h"),
                    );
                    for &(c, h) in sizes {
                        reference.resize(c, h);
                        s.resize(c, h);
                    }
                    let alt_cursor = s.cursor;
                    feed(&mut s, &format!("\x1b[?{mode}l"));
                    assert_eq!(
                        (&s.lines, &s.scrollback, s.dropped),
                        (&reference.lines, &reference.scrollback, reference.dropped),
                        "mode {mode} row {r}"
                    );
                    let exp = if mode == 1049 {
                        reference.cursor
                    } else {
                        alt_cursor
                    };
                    assert_eq!(
                        (s.cursor.row, s.cursor.column, s.cursor.pending_wrap),
                        (exp.row, exp.column, exp.pending_wrap)
                    );
                    assert_eq!(snap.text(0, 10), "Cccc");
                }
            }
        }
        let mut s = run(10, 3, "A\r\nB\r\nC\x1b[?1049h");
        s.resize(10, 2);
        feed(&mut s, "\x1b[?1049l");
        assert_eq!(
            (
                rows(&s),
                s.scrollback.front().unwrap().text(0, 10),
                s.cursor.row
            ),
            (vec!["B".into(), "C".into()], "A".into(), 1)
        );

        // Eviction at scrollback limit never keeps alternate drawing.
        let bulk = format!("{}A\r\nB\r\nC", "old\r\n".repeat(SCROLLBACK_LIMIT));
        let (mut reference, mut s) = (run(4, 3, &bulk), run(4, 3, &bulk));
        let dropped = s.dropped;
        feed(&mut s, "\x1b[?1049h\x1b[Halt\r\nalt\r\nalt\r\nalt");
        reference.resize(4, 1);
        s.resize(4, 1);
        assert_eq!(
            (s.view, s.dropped, s.scrollback.len()),
            (0, dropped + 2, SCROLLBACK_LIMIT)
        );
        feed(&mut s, "\x1b[?1049l");
        assert_eq!(
            (rows(&s), &s.scrollback, &s.lines),
            (vec!["C".into()], &reference.scrollback, &reference.lines)
        );
        s.resize(4, 3);
        assert_eq!(rows(&s), ["A", "B", "C"]);
    }

    #[test]
    fn carried_screen_roundtrips_and_rejects_damage() {
        let mut screen = run(20, 4, "\x1b]2;carried title\x07");
        for n in 0..30 {
            feed(
                &mut screen,
                &format!("line {n} \x1b[31;1mred\x1b[0m e\u{301}\r\n"),
            );
        }
        feed(&mut screen, "\x1b]7;file://localhost/tmp/carried\x07\x1b]133;A\x07\x1b]8;id=doc;https://example.com/carried\x1b\\doc\x1b]8;;\x1b\\ 東京 \x1b[38;2;1;2;3mrgb\x1b[>1u\x1b[?1049h\x1b[>1u\x1b[>4;2m\x1b[?2004h\x1b[?2026h\x1b[?1000h\x1b[?1006h\x1b[2;3r\x1b[5 qalternate\x1b[3");
        let bytes = screen.encode();

        let mut carried = Screen::decode(&bytes).expect("valid encoded screen");
        assert_eq!(carried.encode(), bytes);
        assert_ne!(carried.identity(), screen.identity());
        assert_eq!(carried.title.as_deref(), Some("carried title"));
        assert!(
            carried.modes.alternate
                && carried.modes.bracketed_paste
                && carried.modes.synchronized_output
                && carried.modes.kitty_keyboard == super::KITTY_DISAMBIGUATE
                && carried.modes.modify_other_keys == 2
        );
        assert_eq!(
            (carried.modes.mouse(), carried.modes.cursor_shape),
            (MouseTracking::Buttons, CursorShape::Bar)
        );
        assert_eq!(carried.maximum_view(), screen.maximum_view());
        for more in ["2mX", "\x1b[?1049l", "more é\r\n"] {
            feed(&mut screen, more);
            feed(&mut carried, more);
            assert_eq!(carried.encode(), screen.encode());
        }
        for r in 0..screen.rows {
            assert_eq!(
                carried.line(r).unwrap().text(0, 20),
                screen.line(r).unwrap().text(0, 20)
            );
        }

        for end in 0..bytes.len() {
            assert!(Screen::decode(&bytes[..end]).is_err(), "truncated at {end}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(Screen::decode(&longer).is_err());
        let mut other = bytes;
        other[0] = other[0].wrapping_add(1);
        assert!(Screen::decode(&other).is_err());
    }

    #[test]
    fn sgr_subparameter_underline_and_underline_colour_do_not_corrupt_style() {
        let s = run(
            20,
            1,
            "\x1b[32;4:3ma\x1b[4:0mb\x1b[4:1mc\x1b[58;2;255;0;0md\x1b[58:2::10:20:30me\x1b[58;5;196mf\x1b[59mg",
        );
        let line = s.line(0).unwrap();
        let has = |col, flag| line.cell(col).style.attributes.holds(flag);
        assert!(has(0, Attributes::UNDERLINE), "4:3 enables underline");
        assert!(!has(1, Attributes::UNDERLINE), "4:0 disables underline");
        assert!(has(2, Attributes::UNDERLINE), "4:1 enables underline");
        for col in 3..=6 {
            assert_eq!(
                line.cell(col).style.foreground,
                Colour::Indexed(2),
                "58/59 must preserve foreground colour at col {col}"
            );
            assert!(
                has(col, Attributes::UNDERLINE) && !has(col, Attributes::DIM),
                "58/59 must not reset style or toggle DIM at col {col}"
            );
        }
    }

    #[test]
    fn kitty_keyboard_modify_other_keys_decrqm_sync_output_and_osc_colours() {
        let mut s = terminal(20, 4);
        feed(&mut s, "\x1b[?u");
        assert_eq!(s.take_reply(), b"\x1b[?0u");
        feed(&mut s, "\x1b[>1u\x1b[?u");
        assert_eq!(s.modes.kitty_keyboard, super::KITTY_DISAMBIGUATE);
        assert_eq!(s.take_reply(), b"\x1b[?1u");
        // Alternate screen keeps an independent stack.
        feed(&mut s, "\x1b[?1049h\x1b[?u");
        assert_eq!(s.modes.kitty_keyboard, 0);
        assert_eq!(s.take_reply(), b"\x1b[?0u");
        feed(&mut s, "\x1b[=1;1u\x1b[?u");
        assert_eq!(s.take_reply(), b"\x1b[?1u");
        feed(&mut s, "\x1b[=1;3u\x1b[?u");
        assert_eq!(s.take_reply(), b"\x1b[?0u");
        feed(&mut s, "\x1b[?1049l\x1b[?u");
        assert_eq!(s.take_reply(), b"\x1b[?1u");
        feed(&mut s, "\x1b[<u\x1b[?u");
        assert_eq!(s.take_reply(), b"\x1b[?0u");

        // Stack is bounded and latest push wins.
        for _ in 0..32 {
            feed(&mut s, "\x1b[>1u");
        }
        assert_eq!(s.kitty_stack.len(), super::MAX_KITTY_STACK);
        feed(&mut s, "\x1b[!p");
        assert_eq!(s.modes.kitty_keyboard, 0);

        // modifyOtherKeys set & query.
        feed(&mut s, "\x1b[>4;2m\x1b[?4m");
        assert_eq!(s.modes.modify_other_keys, 2);
        assert_eq!(s.take_reply(), b"\x1b[>4;2m");
        feed(&mut s, "\x1b[>4;0m\x1b[?4m");
        assert_eq!(s.take_reply(), b"\x1b[>4;0m");

        // Synchronized output + DECRQM.
        feed(&mut s, "\x1b[?2026$p");
        assert_eq!(s.take_reply(), b"\x1b[?2026;2$y");
        feed(&mut s, "\x1b[?2026h\x1b[?2026$p\x1b[?9999$p\x1b[4$p");
        assert!(s.modes.synchronized_output);
        assert_eq!(s.take_reply(), b"\x1b[?2026;1$y\x1b[?9999;0$y\x1b[4;2$y");
        s.reset_display();
        assert!(!s.modes.synchronized_output);

        // OSC 10 / 11 dynamic colour queries preserve caller's terminator.
        let palette = crate::theme::palette();
        let hex = |argb: u32| {
            let ch = |shift: u32| u16::from(((argb >> shift) & 0xff) as u8) * 0x0101;
            format!("rgb:{:04x}/{:04x}/{:04x}", ch(16), ch(8), ch(0))
        };
        feed(&mut s, "\x1b]10;?\x07");
        assert_eq!(
            s.take_reply(),
            format!("\x1b]10;{}\x07", hex(palette.foreground)).into_bytes()
        );
        feed(&mut s, "\x1b]11;?\x1b\\");
        assert_eq!(
            s.take_reply(),
            format!("\x1b]11;{}\x1b\\", hex(palette.background)).into_bytes()
        );
    }

    #[test]
    fn osc8_osc7_and_osc133_validation_and_prompt_navigation() {
        let mut s = terminal(40, 4);

        // OSC 7 accepts localhost, empty host, percent-encoded paths, and ignores remote/invalid.
        feed(&mut s, "\x1b]7;file://localhost/tmp/my%20dir\x07");
        assert_eq!(s.cwd.as_deref(), Some(std::path::Path::new("/tmp/my dir")));
        feed(&mut s, "\x1b]7;file:///var/log\x1b\\");
        assert_eq!(s.cwd.as_deref(), Some(std::path::Path::new("/var/log")));
        feed(&mut s, "\x1b]7;file://remote.example.com/etc\x07");
        assert_eq!(
            s.cwd.as_deref(),
            Some(std::path::Path::new("/var/log")),
            "remote host OSC 7 must be ignored"
        );
        feed(&mut s, "\x1b]7;file://localhost/tmp/bad%00path\x07");
        assert_eq!(s.cwd.as_deref(), Some(std::path::Path::new("/var/log")));

        // OSC 8 accepts http/https with optional id and rejects unsafe schemes.
        feed(
            &mut s,
            "\x1b]8;id=k1;https://example.com/docs\x1b\\docs\x1b]8;;\x1b\\ \x1b]8;;file:///etc/passwd\x07bad\x1b]8;;\x07 \x1b]8;;javascript:alert(1)\x07js\x1b]8;;\x07",
        );
        let line0 = s.visible_line(0).unwrap();
        let id = line0.link_at(0);
        assert_ne!(id, 0);
        assert_eq!(line0.link_at(3), id);
        assert_eq!(line0.link_at(4), 0);
        assert_eq!(line0.link_at(5), 0, "file:// OSC 8 must be rejected");
        assert_eq!(line0.link_at(9), 0, "javascript: OSC 8 must be rejected");
        let target = s.link_target(id).unwrap();
        assert_eq!(target.uri, "https://example.com/docs");
        assert_eq!(target.id.as_deref(), Some("k1"));

        // OSC 133 marks prompts and jumps between them across scrollback.
        let mut p = terminal(20, 3);
        for i in 0..4 {
            feed(&mut p, &format!("\x1b]133;A\x07$ cmd{i}\x1b]133;B\x07\r\n"));
            feed(
                &mut p,
                &format!("\x1b]133;C\x07out{i}-1\r\nout{i}-2\r\n\x1b]133;D;0\x07"),
            );
        }
        assert!(p.at_bottom());
        assert!(p.jump_previous_prompt());
        let first_jump = p.first_visible_row();
        assert!(p.line(first_jump).unwrap().has_prompt_start());
        assert!(p.jump_previous_prompt());
        let second_jump = p.first_visible_row();
        assert!(second_jump < first_jump);
        assert!(p.line(second_jump).unwrap().has_prompt_start());
        assert!(p.jump_next_prompt());
        assert_eq!(p.first_visible_row(), first_jump);
    }
}
