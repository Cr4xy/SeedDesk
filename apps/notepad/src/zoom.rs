//! How large this window draws the text it shows: the editor, its line numbers and a rendered
//! Markdown page. The window's own words keep the size the person chose for the whole desktop.

use super::{App, Command, Layout, ScrollView, Tab};
use seeddesk_app_widgets::scroll_view::{Wheel, WheelAccumulator};

const SMALLEST: i32 = 8;
const LARGEST: i32 = 64;
/// The sizes zooming steps through, in logical pixels.
const SIZES: [i32; 22] = [
    SMALLEST, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 27, 30, 34, 38, 43, 48, 53, 58,
    LARGEST,
];
/// How far a touchpad moves for one step, in pixels: what it moves for one wheel notch.
const STROKE: f64 = 15.0;

#[derive(Default)]
pub(super) struct Zoom {
    /// How much larger than usual the text is, in logical pixels.
    larger: i32,
    wheel: WheelAccumulator,
    /// What to keep in view once the window is measured at the new size.
    held: Option<Held>,
}

struct Held {
    /// The text at the top of the window, when the new size breaks its lines elsewhere.
    top: Option<usize>,
    caret: bool,
}

impl App {
    /// The size the text is drawn at, in logical pixels.
    pub fn editor_text_size(&self) -> i32 {
        (usual() + self.zoom.larger).clamp(SMALLEST, LARGEST)
    }

    pub(super) fn zoom_enabled(&self, command: Command) -> bool {
        let size = self.editor_text_size();
        match command {
            Command::ZoomIn => size < LARGEST,
            Command::ZoomOut => size > SMALLEST,
            _ => self.zoom.larger != 0,
        }
    }

    pub(super) fn zoom_text(&mut self, command: Command) {
        let size = self.editor_text_size();
        let next = match command {
            Command::ZoomIn => SIZES.into_iter().find(|step| *step > size),
            Command::ZoomOut => SIZES.into_iter().rev().find(|step| *step < size),
            _ => Some(usual()),
        };
        let Some(next) = next else {
            return;
        };
        self.zoom.larger = next - usual();
        if self.editor_text_size() == size {
            return;
        }
        if self.zoom.held.is_none() {
            let top = self.scroll_row.offset();
            let row = if self.reference_has_focus() {
                self.reference_caret_row().map(|(row, _)| row)
            } else {
                self.active_tab()
                    .map(|tab| tab.row_of(tab.document.caret()))
            };
            self.zoom.held = Some(Held {
                top: self
                    .active_tab()
                    .filter(|tab| self.wrapping() && top < tab.row_count())
                    .map(|tab| tab.row_start(top)),
                caret: row.is_some_and(|row| (top..top + self.viewport_rows).contains(&row)),
            });
        }
        self.redraw = true;
    }

    /// Whether the wheel with **Ctrl** held zooms at a point: over the text, when no panel stands
    /// in front of it.
    pub(crate) fn zooms_at(&self, layout: &Layout, x: f64, y: f64) -> bool {
        !self.panel_open() && self.picture().is_none() && layout.editor.holds(x, y)
    }

    /// A turn of the wheel with **Ctrl** held, over the text.
    pub(crate) fn zoom_wheel(&mut self, wheel: Wheel) {
        let steps = self.zoom.wheel.distance(wheel, 1, STROKE);
        let command = if steps < 0 {
            Command::ZoomIn
        } else {
            Command::ZoomOut
        };
        for _ in 0..steps.unsigned_abs().min(SIZES.len()) {
            self.zoom_text(command);
        }
    }

    /// Once the window is measured at a new size, keep in view what was in view before. Answers
    /// whether that scrolled anything, so the window is measured once more.
    pub(crate) fn settle_zoom(&mut self) -> bool {
        let Some(held) = self.zoom.held.take() else {
            return false;
        };
        if self.active_tab().is_none_or(Tab::rendering) {
            // A rendered page keeps its own place when it is laid out again.
            return false;
        }
        let before = (self.scroll_row.offset(), self.scroll_column.offset());
        if let Some((tab, top)) = self.active_tab().zip(held.top) {
            self.scroll_row = ScrollView::at(tab.row_of(top));
        }
        self.clamp_scroll();
        if held.caret {
            self.ensure_caret_visible();
        }
        before != (self.scroll_row.offset(), self.scroll_column.offset())
    }
}

fn usual() -> i32 {
    seeddesk_ui::appearance::metric(15)
}
