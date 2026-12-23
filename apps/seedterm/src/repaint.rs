//! Tracks only high-frequency cursor blinks and program output against `Shown` to avoid full-window
//! 4K repaints; anything not provably confined to the grid repaints the whole window.

use seeddesk_app_drawing::frames::Damage;

use crate::app::{App, Selection};
use crate::geom::Rect;
use crate::grid::Line;
use crate::layout::{self, Layout};
use crate::screen::CursorShape;

/// How far past its own cells a cell's ink may reach: this many cells to
/// either side, and one row up and down. The painter cuts it off there, so
/// repainting that much around a cell always reaches all of it.
const REACH_COLUMNS: i32 = 2;

#[must_use]
pub fn ink_reach(layout: &Layout, area: Rect) -> Rect {
    let (across, down) = (layout.cell.advance * REACH_COLUMNS, layout.cell.height);
    Rect::new(
        area.x - across,
        area.y - down,
        area.width + across * 2,
        area.height + down * 2,
    )
}

/// What is drawn around the grid, as far as a program's output can change it.
#[derive(PartialEq)]
struct Chrome {
    layout: Layout,
    tab: u64,
    /// Every tab's title, whether it rang, and whether it ended.
    tabs: Vec<(String, bool, bool)>,
    first_line: u64,
    total_rows: usize,
    reverse_video: bool,
    focused: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct CursorLook {
    area: Rect,
    shape: CursorShape,
    /// What drawing or not drawing it changes: its cell, and the reach of the
    /// character whose colour a block changes too.
    changes: Rect,
}

pub struct Shown {
    chrome: Chrome,
    rows: Vec<Option<Line>>,
    selection: Option<Selection>,
    cursor: Option<CursorLook>,
}

impl Shown {
    /// The window as it is now, or nothing while something is drawn over the
    /// grid that output moves or changes in ways not told apart here.
    fn of(app: &App) -> Option<Self> {
        let tab = app.tab()?;
        let screen = &tab.screen;
        if app.flash
            || app.confirm.is_some()
            || app.menu.is_some()
            || app.link.is_some()
            || app.tab_hover.shown().is_some()
            || app.search.bar.is_open()
            || app.terminal_preedit().is_some()
            || app.unicode_preedit.is_some()
        {
            return None;
        }
        let layout = layout::compute(app);
        let rows = (0..layout.rows)
            .map(|row| screen.visible_line(row).cloned())
            .collect();
        let cursor = cursor(app, &layout);
        Some(Self {
            chrome: Chrome {
                tab: tab.id,
                tabs: app
                    .tabs
                    .iter()
                    .map(|tab| (tab.title().to_owned(), tab.rang, tab.ended_title.is_some()))
                    .collect(),
                first_line: screen.number_of(screen.first_visible_row()),
                total_rows: screen.total_rows(),
                reverse_video: screen.modes.reverse_video,
                focused: app.focused,
                layout,
            },
            rows,
            selection: app.selection.filter(|selection| !selection.is_empty()),
            cursor,
        })
    }

    /// What has to be painted of a window showing this to show `next`, in
    /// device pixels.
    fn damage_to(&self, next: &Self) -> Damage {
        if self.chrome != next.chrome || self.rows.len() != next.rows.len() {
            return Damage::Everything;
        }
        let layout = &next.chrome.layout;
        let mut changed = Rect::EMPTY;
        for (row, (old, new)) in self.rows.iter().zip(&next.rows).enumerate() {
            let columns = match (old, new) {
                (Some(old), Some(new)) => new.changed_columns(old),
                (None, None) => None,
                _ => Some(0..layout.columns),
            };
            if let Some(columns) = columns {
                // A double-width character and its tail are drawn as one,
                // whichever of the two changed.
                let first = columns.start.saturating_sub(1).min(layout.columns);
                let end = (columns.end + 1).min(layout.columns);
                let area = layout.cell_box(row, first, end.saturating_sub(first));
                changed = changed.union(ink_reach(layout, area));
            }
        }
        if self.selection != next.selection {
            changed = changed.union(selection_damage(
                self.selection,
                next.selection,
                next.chrome.first_line,
                layout,
            ));
        }
        if self.cursor != next.cursor {
            for cursor in self.cursor.iter().chain(&next.cursor) {
                changed = changed.union(cursor.changes);
            }
        }
        Damage::area(changed.intersect(layout.grid))
    }
}

fn selected_columns(
    selection: Option<Selection>,
    line: u64,
    columns: usize,
) -> Option<std::ops::Range<usize>> {
    let selection = selection?;
    let (start, end) = selection.ends();
    if line < start.line || line > end.line {
        return None;
    }
    let from = if line == start.line {
        start.column.min(columns)
    } else {
        0
    };
    let to = if line == end.line {
        end.column.min(columns)
    } else {
        columns
    };
    (from < to).then_some(from..to)
}

fn selection_damage(
    old: Option<Selection>,
    new: Option<Selection>,
    first_line: u64,
    layout: &Layout,
) -> Rect {
    let mut changed = Rect::EMPTY;
    for row in 0..layout.rows {
        let line = first_line + row as u64;
        let a = selected_columns(old, line, layout.columns);
        let b = selected_columns(new, line, layout.columns);
        if a == b {
            continue;
        }
        let range = match (a, b) {
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (Some(a), Some(b)) => {
                if a.start == b.start {
                    a.end.min(b.end)..a.end.max(b.end)
                } else if a.end == b.end {
                    a.start.min(b.start)..a.start.max(b.start)
                } else {
                    a.start.min(b.start)..a.end.max(b.end)
                }
            }
            (None, None) => continue,
        };
        if range.start < range.end {
            let first = range.start.saturating_sub(1).min(layout.columns);
            let end = (range.end + 1).min(layout.columns);
            let area = layout.cell_box(row, first, end.saturating_sub(first));
            changed = changed.union(ink_reach(layout, area));
        }
    }
    changed
}

fn cursor(app: &App, layout: &Layout) -> Option<CursorLook> {
    let screen = &app.tab()?.screen;
    if !(screen.modes.cursor_visible && screen.at_bottom()) || (app.focused && !app.cursor_on) {
        return None;
    }
    let position = screen.cursor_position();
    let row = position.row.checked_sub(screen.first_visible_row())?;
    if row >= layout.rows {
        return None;
    }
    let line = screen.visible_line(row);
    let is_tail = |column| line.is_some_and(|line| line.cell(column).is_wide_tail());
    let column = if position.column > 0 && is_tail(position.column) {
        position.column - 1
    } else {
        position.column
    };
    let width = if is_tail(column + 1) { 2 } else { 1 };
    let area = layout.cell_box(row, column, width);
    let shape = screen.modes.cursor_shape;
    let blank = line.is_none_or(|line| line.visible_cluster(column).padding());
    let recolours = app.focused && shape == CursorShape::Block && !blank;
    Some(CursorLook {
        area,
        shape,
        changes: if recolours {
            ink_reach(layout, area)
        } else {
            area
        },
    })
}

impl App {
    /// The part of the window that changed since it last said so, in device
    /// pixels: what is to be painted, and nothing more of the change after.
    pub fn take_damage(&mut self) -> Damage {
        if self.redraw {
            // Compared with nothing, the next change is the whole window too,
            // unless it is painted first ([`App::painted`]).
            self.output_changed = false;
            self.told = None;
            return Damage::Everything;
        }
        if !std::mem::take(&mut self.output_changed) {
            return Damage::Nothing;
        }
        let next = Shown::of(self);
        let damage = match (&self.told, &next) {
            (Some(told), Some(next)) => told.damage_to(next),
            _ => Damage::Everything,
        };
        self.told = next;
        damage
    }

    pub fn painted(&mut self, whole: bool) {
        // With nothing to count from, all of it was said to change, so every
        // frame is painted whole before it is shown: what this one shows is
        // what the next change is counted from.
        if whole && self.told.is_none() {
            self.redraw = false;
            self.told = Shown::of(self);
        }
        // Output nobody was told of yet is in this frame and no other.
        if self.output_changed {
            self.redraw = true;
        }
    }
}
