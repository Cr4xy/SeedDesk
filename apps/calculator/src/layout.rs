//! Single source of truth for window geometry shared by painting, pointer hit-testing, and Point-at
//! so drawn and clickable rects agree.
//! Vertical order is fixed (field, answer, note, stage, keypad); stage takes whatever height the
//! keypad divider leaves.

use crate::geom::Rect;
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::split_pane::{Split, SplitPane};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub window: Rect,
    pub field: Rect,
    pub answer: Rect,
    /// The quieter line under that, for what a search had to say.
    pub note: Rect,
    /// The plot, or the list of what has been worked out.
    pub stage: Rect,
    pub keypad: Rect,
    pub split: Split,
}

pub const DEFINITION: WidgetSource = widget_source!(Definition);

pub const KEYPAD_SPLIT: WidgetSource = widget_source!(Definition);

pub fn of(width: i32, height: i32, keypad: &SplitPane) -> Layout {
    let window = Rect::new(0, 0, width.max(1), height.max(1));
    let inside = window.inset(theme::role_padding());
    let (field, rest) = inside.split_top(theme::field_height());
    let (_, rest) = rest.split_top(theme::role_gap());
    let (answer, rest) = rest.split_top(theme::answer_height());
    let (note, rest) = rest.split_top(theme::note_height());
    let (_, rest) = rest.split_top(theme::role_gap());

    // Keypad keeps its preferred height until the window is too short, then shrinks rather than
    // pushing the stage out of the window (min stage height 1).
    let split = keypad.layout(rest, 1, &theme::keypad_split_style());
    Layout {
        window,
        field,
        answer,
        note,
        stage: split.first,
        keypad: split.second,
        split,
    }
}

pub const HISTORY_ROW_DEFINITION: WidgetSource = widget_source!(Definition);

pub fn history_row(stage: Rect, index: usize) -> Rect {
    let stage = history_area(stage);
    let top = stage.y.saturating_add(
        i32::try_from(index)
            .unwrap_or(i32::MAX / 2)
            .saturating_mul(theme::history_row_height()),
    );
    let row = Rect::new(stage.x, top, stage.width, theme::history_row_height());
    row.intersect(stage)
}

pub const HISTORY_COPY_DEFINITION: WidgetSource = widget_source!(Definition);

/// Square copy button kept on every row to prevent layout shift on hover.
/// Laid out against full history_row_height() even when row is clipped by the stage; callers clip
/// painting and hit-testing to row.
pub fn history_copy(row: Rect) -> Rect {
    let whole = Rect::new(row.x, row.y, row.width, theme::history_row_height());
    whole.split_right(theme::history_row_height()).1
}

/// Splits the remaining row width (left of the copy button) into expression and answer rects.
/// Laid out against full history_row_height() so vertically clipped rows align with whole ones.
pub fn history_words(row: Rect) -> (Rect, Rect) {
    let whole = Rect::new(row.x, row.y, row.width, theme::history_row_height());
    let words = whole
        .split_right(theme::history_row_height())
        .0
        .inset_xy(theme::role_padding(), 0);
    words.split_left(words.width / 2)
}

/// Always reserve the scrollbar strip, so row targets do not move when it appears.
pub fn history_area(stage: Rect) -> Rect {
    stage
        .split_right(seeddesk_app_widgets::table::TableStyle::standard().scrollbar_width)
        .0
}
pub fn history_track(stage: Rect) -> Rect {
    stage
        .split_right(seeddesk_app_widgets::table::TableStyle::standard().scrollbar_width)
        .1
}

pub fn history_rows(stage: Rect) -> usize {
    usize::try_from(
        ((stage.height + theme::history_row_height() - 1) / theme::history_row_height()).max(0),
    )
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{history_row, history_rows, Layout};
    use crate::theme;
    use seeddesk_app_widgets::split_pane::{Kept, Orientation, SplitPane};

    fn keypad() -> SplitPane {
        SplitPane::new(
            "keypad",
            Orientation::Stacked,
            Kept::Second,
            theme::keypad_sizes,
        )
    }

    fn of(width: i32, height: i32) -> Layout {
        super::of(width, height, &keypad())
    }

    #[test]
    fn the_window_is_divided_from_the_top_down_and_nothing_overlaps() {
        for (width, height) in [
            (theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT),
            (380, 320),
            (1920, 1080),
            (2000, 400),
        ] {
            let layout = of(width, height);
            assert!(layout.field.y >= 0);
            assert_eq!(layout.answer.y, layout.field.bottom() + theme::role_gap());
            assert_eq!(layout.note.y, layout.answer.bottom());
            assert!(
                layout.stage.y >= layout.note.bottom(),
                "the stage starts under the note in a {width}x{height} window"
            );
            assert!(layout.keypad.y >= layout.stage.bottom());
            assert!(
                layout.keypad.bottom() <= height - theme::role_padding(),
                "the keypad stays inside a {width}x{height} window"
            );
            assert!(layout.field.width > 0 && layout.keypad.width > 0);
        }
    }

    #[test]
    fn the_divider_gives_the_keypad_its_height() {
        let mut pane = keypad();
        let before = super::of(800, 900, &pane);
        let grip = before.split.grip;
        let (x, y) = (f64::from(grip.centre_x()), f64::from(grip.centre_y()));
        assert!(pane.press(&before.split, x, y, 0).taken);
        pane.motion(&before.split, x, y - 60.0);
        pane.release();
        let after = super::of(800, 900, &pane);
        assert_eq!(after.keypad.height, before.keypad.height + 60);
        assert_eq!(after.stage.height, before.stage.height - 60);
        assert_eq!(after.keypad.y, after.stage.bottom() + theme::role_gap());
        assert_eq!(after.keypad.bottom(), before.keypad.bottom());
    }

    #[test]
    fn a_short_window_gives_the_keypad_up_rather_than_the_plot() {
        let tall = of(800, 900);
        let short = of(800, 380);
        assert!(short.keypad.height < tall.keypad.height);
        assert!(short.keypad.height > 0, "there are still keys to press");
        assert!(short.stage.height >= 0);
    }

    #[test]
    fn the_list_of_past_calculations_fills_the_stage_in_rows() {
        let layout = of(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        let rows = history_rows(layout.stage);
        assert!(rows > 2, "there is room for a few lines");
        assert_eq!(history_row(layout.stage, 0).y, layout.stage.y);
        assert_eq!(
            history_row(layout.stage, 1).y,
            layout.stage.y + theme::history_row_height()
        );
        for index in 0..rows {
            let row = history_row(layout.stage, index);
            assert_eq!(row.intersect(layout.stage), row);
        }
        assert!(
            history_row(layout.stage, 1000).is_empty(),
            "and a line past the stage is no line at all"
        );
    }
}
