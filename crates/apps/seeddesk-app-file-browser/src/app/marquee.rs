//! Choosing entries with a box drawn over the list: a press on its empty part that travels.
//!
//! The box is kept in the list's own coordinates, from the top of the first entry, so that it
//! still spans what has been scrolled past. While it is drawn the choice is only shown as it would
//! be; letting go makes it, in one change, whatever the size of the folder.

use super::*;
use crate::listing_model::{Block, Combine, SelectionChange};
use crate::table::Table;
use std::time::{Duration, Instant};

/// Lines a second the list moves by when the pointer has just left it, and at the most.
const SLOWEST: f64 = 4.0;
const FASTEST: f64 = 80.0;
/// What each further row's height between the pointer and the list adds to that.
const FASTER_PER_ROW: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Marquee {
    /// Where the press went down: in the body from its left edge, and in the content from its top.
    from: (i32, i64),
    pressed: (i32, i32),
    how: Combine,
    /// The press has travelled, so this is a box and no click.
    drawn: bool,
    block: Option<Block>,
    /// When the list was last moved for a pointer beyond its edge.
    scrolled: Option<Instant>,
    /// What is left of a line that has not been moved by yet.
    carry: f64,
}

impl Marquee {
    pub(super) const fn drawn(&self) -> bool {
        self.drawn
    }
}

impl App {
    pub const MARQUEE_ACTION: WidgetSource = widget_source!(Action);

    /// Whether a box can choose entries here: not where a file question takes a single answer.
    pub fn allow_marquee(&mut self, allowed: bool) {
        self.marquee_allowed = allowed;
        if !allowed {
            self.marquee = None;
        }
    }

    /// The primary button went down on the empty part of the list.
    pub(super) fn press_marquee(&mut self, modifiers: TextFieldModifiers) {
        self.marquee = None;
        let Some(pressed) = self.pointer.filter(|_| {
            self.marquee_allowed && self.dialog.is_none() && !self.network.panel_open()
        }) else {
            return;
        };
        let table = layout::table(self);
        self.marquee = Some(Marquee {
            from: in_content(&table, pressed),
            pressed,
            how: if modifiers.control {
                Combine::Toggle
            } else if modifiers.shift {
                Combine::Add
            } else {
                Combine::Only
            },
            drawn: false,
            block: None,
            scrolled: None,
            carry: 0.0,
        });
    }

    /// Whether a box is being drawn now.
    pub fn drawing_marquee(&self) -> bool {
        self.marquee.is_some_and(|marquee| marquee.drawn)
    }

    /// The pointer moved with the button held. Nothing under it is lit or carried meanwhile.
    pub(super) fn draw_marquee(&mut self, at: (i32, i32)) -> Option<Damage> {
        let marquee = self.marquee.as_mut()?;
        self.pointer = Some(at);
        if !marquee.drawn {
            let threshold = theme::role_drag_threshold();
            if (at.0 - marquee.pressed.0).abs() < threshold
                && (at.1 - marquee.pressed.1).abs() < threshold
            {
                return Some(Damage::Nothing);
            }
            marquee.drawn = true;
            self.pressed_empty_list = false;
            self.last_click = None;
            self.focus = Focus::List;
        }
        self.follow_marquee();
        Some(Damage::area(layout::table(self).body))
    }

    /// Work out anew what the box touches, after the pointer or the list moved.
    pub(super) fn follow_marquee(&mut self) {
        let Some(marquee) = self.marquee.filter(|marquee| marquee.drawn) else {
            return;
        };
        let table = layout::table(self);
        let block = self
            .pointer
            .and_then(|at| touched(&table, marquee.from, in_content(&table, at)));
        if let Some(marquee) = &mut self.marquee {
            marquee.block = block;
        }
    }

    /// Where the box is drawn, cut off at the edges of the list.
    pub(crate) fn marquee_box(&self, table: &Table) -> Option<Rect> {
        let marquee = self.marquee.filter(|marquee| marquee.drawn)?;
        let to = in_content(table, self.pointer?);
        let row = i64::from(table.row_height.max(1));
        let top = i64::try_from(table.first)
            .unwrap_or(i64::MAX)
            .saturating_mul(row);
        let body = table.body;
        let down = |y: i64| {
            let within = (y - top).clamp(-1, i64::from(body.height) + 1);
            body.y + i32::try_from(within).unwrap_or(0)
        };
        let (left, right) = (marquee.from.0.min(to.0), marquee.from.0.max(to.0));
        let (upper, lower) = (
            down(marquee.from.1.min(to.1)),
            down(marquee.from.1.max(to.1)),
        );
        Some(Rect::new(
            body.x + left,
            upper,
            (right - left).max(1),
            (lower - upper).max(1),
        ))
    }

    /// Whether a row is drawn as chosen: as it will be once the box is let go of.
    pub(crate) fn drawn_selected(&self, index: usize) -> bool {
        let chosen = self.is_selected(index);
        match self.marquee {
            Some(Marquee {
                drawn: true,
                block,
                how,
                ..
            }) => how.chosen(
                chosen,
                block.is_some_and(|block| block.contains(index as u64)),
            ),
            _ => chosen,
        }
    }

    /// The button came up: choose what the box touches.
    pub(super) fn choose_marquee(&mut self, marquee: Marquee) {
        self.note_file_manager_input();
        self.listing_selection = None;
        let Some(block) = marquee.block else {
            if marquee.how == Combine::Only {
                self.clear_selection();
            }
            return;
        };
        self.record_choice();
        let cursor = self.marquee_cursor(&marquee, &block);
        if self.select_listing_model(SelectionChange::Block {
            block,
            how: marquee.how,
            cursor: cursor as u64,
        }) {
            return;
        }
        if marquee.how == Combine::Only {
            self.selected_rows.clear();
        }
        for index in block.runs(self.shown.len() as u64).flatten() {
            let index = index as usize;
            if marquee.how != Combine::Toggle || !self.selected_rows.remove(&index) {
                self.selected_rows.insert(index);
            }
        }
        self.selected = Some(cursor);
        self.selection_anchor = Some(cursor);
    }

    /// The touched entry nearest the pointer, which the keys go on from.
    fn marquee_cursor(&self, marquee: &Marquee, block: &Block) -> usize {
        let to = self
            .pointer
            .map_or(marquee.from, |at| in_content(&layout::table(self), at));
        let end = |(first, last): (u64, u64), forwards: bool| if forwards { last } else { first };
        let index = end(block.lines, to.1 >= marquee.from.1)
            .saturating_mul(block.across.max(1))
            .saturating_add(end(block.columns, to.0 >= marquee.from.0));
        (index as usize).min(self.row_count().saturating_sub(1))
    }

    /// Lines a second the list has to move by for where the pointer is, down being positive.
    fn marquee_pull(&self, table: &Table) -> f64 {
        let Some((_, y)) = self.pointer.filter(|_| self.drawing_marquee()) else {
            return 0.0;
        };
        let body = table.body;
        let beyond = if y < body.y {
            y - body.y
        } else if y >= body.bottom() {
            y - body.bottom() + 1
        } else {
            return 0.0;
        };
        let offset = self.scroll.within(table.extent());
        if (beyond < 0 && offset == 0) || (beyond > 0 && offset >= table.extent().furthest()) {
            return 0.0;
        }
        let rows = f64::from(beyond.abs()) / f64::from(table.row_height.max(1));
        (SLOWEST + rows * FASTER_PER_ROW).min(FASTEST) * f64::from(beyond.signum())
    }

    /// When the list is to be moved next, at the rate of the display showing it.
    pub(super) fn marquee_wait(&self, now: Instant) -> Option<Duration> {
        if !self.drawing_marquee() || self.marquee_pull(&layout::table(self)) == 0.0 {
            return None;
        }
        Some(self.marquee?.scrolled.map_or(Duration::ZERO, |last| {
            (last + crate::animation::frame()).saturating_duration_since(now)
        }))
    }

    /// Move the list on under a box whose pointer stands beyond its edge, by the time that passed
    /// rather than by the count of frames.
    pub fn advance_marquee(&mut self, now: Instant) -> Damage {
        if !self.drawing_marquee() {
            return Damage::Nothing;
        }
        let table = layout::table(self);
        let pull = self.marquee_pull(&table);
        let Some(marquee) = &mut self.marquee else {
            return Damage::Nothing;
        };
        if pull == 0.0 {
            (marquee.scrolled, marquee.carry) = (None, 0.0);
            return Damage::Nothing;
        }
        let Some(last) = marquee.scrolled else {
            marquee.scrolled = Some(now);
            return Damage::Nothing;
        };
        let passed = now.saturating_duration_since(last);
        if passed < crate::animation::frame() {
            return Damage::Nothing;
        }
        marquee.scrolled = Some(now);
        if marquee.carry * pull < 0.0 {
            marquee.carry = 0.0;
        }
        // A window that was not drawn for a while does not leap.
        marquee.carry += pull * passed.min(Duration::from_millis(100)).as_secs_f64();
        let lines = marquee.carry.trunc();
        marquee.carry -= lines;
        if lines == 0.0 || !self.scroll.scroll_by(lines as isize, table.extent()) {
            return Damage::Nothing;
        }
        self.tab_restore = None;
        self.follow_marquee();
        Damage::area(table.area)
    }
}

/// A point of the window in the list's content. Beyond the list's edge it counts as on it: what
/// lies further is reached by moving the list.
fn in_content(table: &Table, at: (i32, i32)) -> (i32, i64) {
    let body = table.body;
    let x = (at.0 - body.x).clamp(0, (body.width - 1).max(0));
    let y = (at.1 - body.y).clamp(0, (body.height - 1).max(0));
    let row = i64::from(table.row_height.max(1));
    let above = i64::try_from(table.first)
        .unwrap_or(i64::MAX)
        .saturating_mul(row);
    (x, above.saturating_add(i64::from(y)))
}

/// The entries whose rows or tiles a box between two points touches.
fn touched(table: &Table, from: (i32, i64), to: (i32, i64)) -> Option<Block> {
    let row = i64::from(table.row_height.max(1));
    let across = table.across.max(1) as u64;
    let last_line = (table.lines() as u64).checked_sub(1)?;
    let lines = (
        u64::try_from(from.1.min(to.1) / row).ok()?,
        u64::try_from(from.1.max(to.1) / row).ok()?.min(last_line),
    );
    let columns = if across == 1 {
        (0, 0)
    } else {
        let tile = table.tile_width.max(1);
        (
            u64::try_from(from.0.min(to.0) / tile).ok()?,
            u64::try_from(from.0.max(to.0) / tile).ok()?.min(across - 1),
        )
    };
    let block = Block {
        lines,
        columns,
        across,
    };
    let count = table.count as u64;
    (lines.0 <= lines.1 && columns.0 <= columns.1 && block.runs(count).next().is_some())
        .then_some(block)
}

#[cfg(test)]
#[path = "marquee_tests.rs"]
mod tests;
