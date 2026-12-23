//! The list's columns under the person's hand: dragging the line between two headings shares their
//! width out differently, a double click on it gives both their own width back, and what is chosen
//! is written down once the line is let go of.
use super::*;
use crate::preferences::Preferences;
use crate::table::Widths;

/// The columns whose width can be chosen; the name takes what they leave.
const RESIZED: [Column; 5] = [
    Column::Location,
    Column::Size,
    Column::Modified,
    Column::Original,
    Column::Deleted,
];

type Chosen = [Option<i32>; RESIZED.len()];

/// How wide the person made the columns, kept by the column itself rather
/// than by its place: a search shows one more of them than a folder does,
/// and Trash some of its own.
#[derive(Debug, Default)]
pub(crate) struct ColumnWidths {
    chosen: Chosen,
    held: Option<Held>,
}

/// The line a person has hold of.
#[derive(Debug)]
struct Held {
    widths: Widths,
    columns: &'static [Column],
    before: Chosen,
    /// Where it was taken hold of.
    origin: i32,
}

impl ColumnWidths {
    pub(super) fn kept(preferences: &Preferences) -> Self {
        Self {
            chosen: RESIZED.map(|column| preferences.column_width(column)),
            held: None,
        }
    }

    pub(crate) fn width(&self, column: Column) -> Option<i32> {
        let index = RESIZED.iter().position(|each| *each == column)?;
        self.chosen[index]
    }

    fn set(&mut self, column: Column, width: Option<i32>) {
        if let Some(index) = RESIZED.iter().position(|each| *each == column) {
            self.chosen[index] = width;
        }
    }

    pub(crate) const fn held(&self) -> bool {
        self.held.is_some()
    }

    /// The line being moved, by the place of the column before it.
    pub(crate) fn resizing(&self) -> Option<usize> {
        self.held.as_ref()?.widths.resizing()
    }
}

impl App {
    pub const COLUMN_WIDTH_ACTION: WidgetSource = widget_source!(Action);

    /// Whether the pointer is on the line between two columns.
    pub(crate) fn over_column_divider(&self) -> bool {
        matches!(self.hovered(), Some(Target::ColumnDivider(_)))
    }

    pub(super) fn press_column_divider(&mut self, divider: usize) {
        let Some((x, _)) = self.pointer else {
            return;
        };
        let list = layout::compute(self).list;
        let mut widths = Widths::chosen(
            list.active_columns
                .iter()
                .map(|column| self.column_widths.width(*column))
                .collect(),
        );
        if widths.press(&list.table, &list.columns, divider, x) {
            self.column_widths.held = Some(Held {
                widths,
                columns: list.active_columns,
                before: self.column_widths.chosen,
                origin: x,
            });
        }
    }

    /// The held line follows the pointer; answers whether a column changed.
    pub(super) fn drag_column_divider(&mut self) -> bool {
        let Some((x, _)) = self.pointer else {
            return false;
        };
        let columns = layout::compute(self).list.columns;
        let Some(held) = &mut self.column_widths.held else {
            return false;
        };
        // A search that began or ended meanwhile shows other columns, and
        // this line is no longer between the two it was taken between.
        if held.columns.len() != columns.len() || !held.widths.drag(&columns, x) {
            return false;
        }
        let widths: Vec<_> = held
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| (*column, held.widths.width(index)))
            .collect();
        for (column, width) in widths {
            self.column_widths.set(column, width);
        }
        true
    }

    /// Let go of the line. A click that hardly moved it is half of the double
    /// click that gives the two columns beside it their own width back.
    pub(super) fn release_column_divider(&mut self, time: u32) {
        let modifiers = std::mem::take(&mut self.press_modifiers);
        let Some(held) = self.column_widths.held.take() else {
            return;
        };
        let divider = held.widths.resizing().unwrap_or(0);
        let beside: Vec<_> = held.columns.iter().skip(divider).take(2).copied().collect();
        let moved = self.pointer.map_or(0, |(x, _)| (x - held.origin).abs());
        if moved > DOUBLE_CLICK_SLACK {
            self.last_click = None;
        } else if self.was_double_click(time, Target::ColumnDivider(divider), modifiers) {
            for column in &beside {
                self.column_widths.set(*column, None);
            }
        } else if moved == 0 {
            self.column_widths.chosen = held.before;
        }
        // Only what the line lies between was chosen; another column a narrow
        // window squeezed meanwhile keeps its own width in the file.
        let before = ColumnWidths {
            chosen: held.before,
            held: None,
        };
        let changed: Vec<_> = beside
            .into_iter()
            .map(|column| (column, self.column_widths.width(column)))
            .filter(|(column, width)| before.width(*column) != *width)
            .collect();
        if !changed.is_empty() {
            self.remember_preference(move |kept| {
                for (column, width) in changed {
                    kept.set_column_width(column, width);
                }
            });
        }
    }
}

#[cfg(test)]
#[path = "column_flow_tests.rs"]
mod tests;
