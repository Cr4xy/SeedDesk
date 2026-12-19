//! Single source of truth for widget geometry used by paint, Layout::target hit-testing, and
//! inspect.
//! Sharing these rects prevents paint and hit-test coordinates from drifting apart.

use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::split_pane::{Split, SplitStyle};
use seeddesk_app_widgets::status_line::Style;

use crate::keyboard::app::{App, Target};
use crate::keyboard::geom::Rect;
use crate::keyboard::theme;
use crate::keyboard::widget::WidgetSource;

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const HIT_TEST: WidgetSource = widget_source!(HitTest);
pub const COLUMN_SPLIT: WidgetSource = widget_source!(Definition);

/// The divider between the two columns: the gap the two outlined panels
/// always kept between them, with no line of its own, lit while it is used.
#[must_use]
pub fn divider_style() -> SplitStyle {
    SplitStyle {
        thickness: theme::role_gap(),
        line: None,
        ..SplitStyle::standard()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InUseRow {
    pub at: usize,
    pub area: Rect,
    pub name: Rect,
    /// The smaller line under it: what it is called where XKB expects one, and
    /// whether it is the layout typing at this moment.
    pub note: Rect,
    pub remove: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InUseLayout {
    pub area: Rect,
    pub heading: Rect,
    pub rows: Vec<InUseRow>,
    /// What is said instead of rows when the desktop has answered nothing.
    pub note: Rect,
    pub switch_heading: Rect,
    pub switch: Rect,
    pub compose_heading: Rect,
    pub compose: Rect,
    pub reset: Rect,
    pub input_method_heading: Rect,
    pub input_method: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogueRow {
    /// Which of the matching entries this row is.
    pub at: usize,
    /// Its immutable catalogue identity, independent of filtering and ranking.
    pub entry: usize,
    pub area: Rect,
    pub name: Rect,
    pub code: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogueLayout {
    pub area: Rect,
    pub heading: Rect,
    pub search: Rect,
    pub search_text: Rect,
    pub panel: Rect,
    /// Where the rows are drawn, and the only part of them a press reaches.
    pub rows_area: Rect,
    /// Only the rows that are really on the window.
    pub rows: Vec<CatalogueRow>,
    /// What is said instead of rows when nothing matches.
    pub note: Rect,
    /// The scrollbar down the catalogue's right-hand side, counted in rows,
    /// with nothing to draw or hold while every row fits.
    pub bar: Scrollbar,
    pub extent: Extent,
}

impl CatalogueLayout {
    #[must_use]
    pub fn visible_rows(&self) -> usize {
        if self.rows_area.height < theme::row_height() {
            return 0;
        }
        (self.rows_area.height / theme::row_height()) as usize
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub window: Rect,
    pub header: Rect,
    pub typing_heading: Rect,
    pub typing_name: Rect,
    pub body: Rect,
    pub split: Split,
    pub in_use: InUseLayout,
    pub catalogue: CatalogueLayout,
    pub status: Rect,
}

impl Layout {
    #[must_use]
    pub fn target(&self, x: f64, y: f64) -> Option<Target> {
        if self.catalogue.bar.press(x, y).is_some() {
            return Some(Target::Scrollbar);
        }
        if self.catalogue.search.holds(x, y) {
            return Some(Target::Search);
        }
        if self.catalogue.rows_area.holds(x, y) {
            let row = self
                .catalogue
                .rows
                .iter()
                .find(|row| row.area.holds(x, y))?;
            return Some(Target::Catalogue(row.entry));
        }
        if let Some(row) = self.in_use.rows.iter().find(|row| row.area.holds(x, y)) {
            if row.remove.holds(x, y) {
                return Some(Target::Remove(row.at));
            }
            return Some(Target::InUse(row.at));
        }
        for (area, target) in [
            (self.in_use.switch, Target::Switch),
            (self.in_use.compose, Target::Compose),
            (self.in_use.reset, Target::Reset),
            (self.in_use.input_method, Target::InputMethod),
        ] {
            if area.holds(x, y) {
                return Some(target);
            }
        }
        None
    }
}

#[must_use]
pub fn compute(app: &App) -> Layout {
    let window = Rect::new(0, 0, app.width, app.height);
    let (header, rest) = window.split_top(theme::header_height());
    let (middle, status) = rest.split_bottom(Style::document().height);
    let body = middle.inset(theme::role_padding());

    let head = header.inset_xy(theme::role_padding(), 8);
    let (typing_heading, typing_name) = head.split_top(15);

    // The column of layouts in use keeps the width its divider gives it until
    // the window is too narrow for the list beside it to be a list, and then
    // gives its room up rather than squeezing both.
    let split = app.in_use_split.layout(body, 1, &divider_style());

    Layout {
        window,
        header,
        typing_heading,
        typing_name,
        body,
        split,
        in_use: in_use(app, split.first),
        catalogue: catalogue(app, split.second),
        status,
    }
}

fn in_use(app: &App, area: Rect) -> InUseLayout {
    let (heading, rest) = area.split_top(theme::heading_height());
    let mut rows = Vec::new();
    let mut y = rest.y;
    // The buttons stand at the bottom of the column, so adding a layout moves
    // nothing already on the window.
    let buttons_top = (area.bottom()
        - theme::button_height() * 4
        - theme::role_gap()
        - theme::heading_height() * 3)
        .max(rest.y);
    for at in 0..app.in_use.len() {
        let row = Rect::new(rest.x, y, rest.width, theme::in_use_height());
        if row.bottom() > buttons_top {
            break;
        }
        let inside = row.inset_xy(10, 5);
        let (rest_of_row, remove) = inside.split_right(theme::remove_size());
        let (name, note) = rest_of_row.split_top(18);
        rows.push(InUseRow {
            at,
            area: row,
            name,
            note,
            remove: Rect::new(
                remove.x,
                remove.y + (remove.height - theme::remove_size()) / 2,
                theme::remove_size(),
                theme::remove_size(),
            ),
        });
        y += theme::in_use_height() + theme::role_in_use_gap();
    }
    let note = Rect::new(rest.x, rest.y, rest.width, theme::in_use_height());
    let mut y = buttons_top;
    let mut stack = |gap: i32, height: i32| {
        y += gap;
        let box_ = Rect::new(area.x, y, area.width, height);
        y = box_.bottom();
        box_
    };
    let switch_heading = stack(0, theme::heading_height());
    let switch = stack(0, theme::button_height());
    let compose_heading = stack(0, theme::heading_height());
    let compose = stack(0, theme::button_height());
    let reset = stack(theme::role_gap(), theme::button_height());
    let input_method_heading = stack(0, theme::heading_height());
    let input_method = stack(0, theme::button_height());
    InUseLayout {
        area,
        heading,
        rows,
        note,
        switch_heading,
        switch,
        compose_heading,
        compose,
        reset,
        input_method_heading,
        input_method,
    }
}

fn catalogue(app: &App, area: Rect) -> CatalogueLayout {
    let (heading, rest) = area.split_top(theme::heading_height());
    let (search, rest) = rest.split_top(theme::field_height());
    let panel = Rect::new(
        rest.x,
        rest.y + theme::role_gap(),
        rest.width,
        (rest.height - theme::role_gap()).max(0),
    );
    let inside = panel.inset(1);
    let (rows_area, track) = inside.split_right(theme::role_scrollbar_width().min(inside.width));

    let visible = if rows_area.height < theme::row_height() {
        0
    } else {
        (rows_area.height / theme::row_height()) as usize
    };
    let extent = Extent::new(app.matches.len(), visible);
    let first = app.scroll.within(extent);
    let rows = app
        .matches
        .iter()
        .copied()
        .enumerate()
        .skip(first)
        .take(visible)
        .map(|(at, entry)| {
            let area = Rect::new(
                rows_area.x,
                rows_area.y + ((at - first) as i32) * theme::row_height(),
                rows_area.width,
                theme::row_height(),
            );
            let inside = area.inset_xy(10, 0);
            let (name, code) = inside.split_right(88.min(inside.width / 3));
            CatalogueRow {
                at,
                entry,
                area,
                name,
                code,
            }
        })
        .collect();

    let bar = app.scroll.bar(track, extent);
    CatalogueLayout {
        area,
        heading,
        search,
        search_text: search.inset_xy(theme::role_field_padding(), 0),
        panel,
        rows_area,
        rows,
        note: Rect::new(
            rows_area.x,
            rows_area.y,
            rows_area.width,
            theme::row_height(),
        ),
        bar,
        extent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard::fixture;
    use crate::keyboard::theme;
    use seeddesk_app_widgets::scroll_view::ScrollView;

    #[test]
    fn every_layout_in_use_has_a_row_a_press_can_reach() {
        let mut app = fixture::app();
        app.in_use = fixture::in_use(&app, "de,us", "nodeadkeys,");
        let layout = compute(&app);
        assert_eq!(layout.in_use.rows.len(), 2);
        for row in &layout.in_use.rows {
            let (x, y) = (f64::from(row.area.x + 20), f64::from(row.area.centre_y()));
            assert_eq!(layout.target(x, y), Some(Target::InUse(row.at)));
            let mark = (
                f64::from(row.remove.x + row.remove.width / 2),
                f64::from(row.remove.centre_y()),
            );
            assert_eq!(layout.target(mark.0, mark.1), Some(Target::Remove(row.at)));
        }
    }

    #[test]
    fn the_buttons_under_the_column_are_where_they_are_drawn() {
        let app = fixture::app();
        let layout = compute(&app);
        let at = |area: Rect| layout.target(f64::from(area.x + 10), f64::from(area.centre_y()));
        assert_eq!(at(layout.in_use.switch), Some(Target::Switch));
        assert_eq!(at(layout.in_use.reset), Some(Target::Reset));
        assert_eq!(at(layout.in_use.compose), Some(Target::Compose));
        assert!(
            layout.in_use.switch.bottom() <= layout.in_use.compose_heading.y
                && layout.in_use.compose_heading.bottom() <= layout.in_use.compose.y
                && layout.in_use.compose.bottom() <= layout.in_use.reset.y,
            "the buttons never stand on each other"
        );
        assert_eq!(at(layout.in_use.input_method), Some(Target::InputMethod));
        assert!(
            layout.in_use.reset.bottom() <= layout.in_use.input_method_heading.y
                && layout.in_use.input_method_heading.bottom() <= layout.in_use.input_method.y,
            "the input method stands under the way back, below its own heading"
        );
        assert!(
            layout.in_use.input_method.bottom() <= layout.in_use.area.bottom(),
            "the column holds every button it draws"
        );
    }

    #[test]
    fn a_catalogue_row_is_read_where_it_is_drawn() {
        let app = fixture::app();
        let layout = compute(&app);
        assert!(!layout.catalogue.rows.is_empty());
        for row in &layout.catalogue.rows {
            assert_eq!(
                layout.target(f64::from(row.area.x + 20), f64::from(row.area.centre_y())),
                Some(Target::Catalogue(row.entry))
            );
        }
        assert_eq!(
            layout.target(
                f64::from(layout.catalogue.search.x + 20),
                f64::from(layout.catalogue.search.centre_y())
            ),
            Some(Target::Search)
        );
    }

    #[test]
    fn the_rows_drawn_are_the_rows_scrolled_to() {
        let mut app = fixture::app();
        app.scroll = ScrollView::at(10);
        let layout = compute(&app);
        assert_eq!(layout.catalogue.rows[0].at, 10);
        assert!(
            layout.catalogue.rows.len() <= layout.catalogue.visible_rows(),
            "no row is drawn past the panel it stands in"
        );
    }

    #[test]
    fn the_thumb_stands_where_the_list_is_and_disappears_when_it_all_fits() {
        let mut app = fixture::app();
        let layout = compute(&app);
        let visible = layout.catalogue.visible_rows();
        assert!(
            app.matches.len() > visible,
            "the catalogue is longer than its panel"
        );
        let top = layout.catalogue.bar;
        assert_eq!(top.thumb.y, top.track.y);
        assert!(top.thumb.height > 0 && top.thumb.height < top.track.height);
        app.scroll = ScrollView::at(app.matches.len() - visible);
        let bottom = compute(&app).catalogue.bar;
        assert_eq!(bottom.thumb.bottom(), bottom.track.bottom());
        app.matches.truncate(1);
        app.scroll = ScrollView::new();
        assert!(
            !compute(&app).catalogue.bar.is_shown(),
            "a list that fits has nothing to ride"
        );
    }

    #[test]
    fn a_window_squeezed_narrow_gives_the_column_up_before_the_list() {
        let mut app = fixture::app();
        app.resized(theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
        let layout = compute(&app);
        assert!(
            layout.catalogue.area.width >= theme::in_use_sizes().other_least,
            "the list keeps its width"
        );
        assert!(layout.in_use.area.width > 0);
        assert!(
            layout.catalogue.visible_rows() > 3,
            "and stays a list worth scrolling"
        );
    }

    /// Verifies divider dragging preserves the panel gap and clamps at both columns' minimum
    /// widths.
    #[test]
    fn the_column_is_as_wide_as_its_divider_says() {
        let mut app = fixture::app();
        let drag_grip = |app: &mut App, to_x: f64, at: u32| {
            let placed = compute(app);
            let grip = placed.split.grip;
            let (x, y) = (f64::from(grip.centre_x()), f64::from(grip.centre_y()));
            assert!(app.in_use_split.press(&placed.split, x, y, at).taken);
            app.in_use_split.motion(&placed.split, to_x, y);
            assert!(app.in_use_split.release().taken);
        };
        let before = compute(&app);
        assert_eq!(
            before.catalogue.area.x,
            before.in_use.area.right() + theme::role_gap(),
            "the gap between the two panels is the divider"
        );
        drag_grip(&mut app, f64::from(before.split.grip.centre_x()) + 20.0, 0);
        let after = compute(&app);
        assert_eq!(after.in_use.area.width, before.in_use.area.width + 20);
        assert_eq!(after.catalogue.area.x, before.catalogue.area.x + 20);
        assert_eq!(after.catalogue.area.right(), before.catalogue.area.right());

        drag_grip(&mut app, 5_000.0, 1_000);
        assert_eq!(
            compute(&app).catalogue.area.width,
            theme::in_use_sizes().other_least,
            "the catalogue keeps its least"
        );
        drag_grip(&mut app, -5_000.0, 2_000);
        assert_eq!(compute(&app).in_use.area.width, theme::in_use_sizes().least);
    }

    #[test]
    fn the_bar_along_the_bottom_is_the_shared_height_from_edge_to_edge() {
        let app = fixture::app();
        let layout = compute(&app);
        assert_eq!(layout.status.height, Style::document().height);
        assert_eq!(layout.status.bottom(), layout.window.bottom());
        assert_eq!(
            (layout.status.x, layout.status.width),
            (layout.window.x, layout.window.width)
        );
        assert!(
            layout.body.bottom() <= layout.status.y,
            "nothing on the page stands on the bar"
        );
    }

    #[test]
    fn nothing_is_drawn_outside_the_window_it_was_given() {
        let mut app = fixture::app();
        app.in_use = fixture::in_use(&app, "de,us,fr,es", ",,,");
        for (width, height) in [(660, 420), (820, 580), (1600, 1000)] {
            app.resized(width, height);
            let layout = compute(&app);
            let window = layout.window;
            let mut boxes = vec![
                layout.header,
                layout.typing_name,
                layout.body,
                layout.status,
                layout.in_use.switch,
                layout.in_use.compose,
                layout.in_use.reset,
                layout.catalogue.search,
                layout.catalogue.panel,
                layout.catalogue.bar.track,
            ];
            boxes.extend(layout.in_use.rows.iter().map(|row| row.area));
            boxes.extend(layout.catalogue.rows.iter().map(|row| row.area));
            for area in boxes {
                assert!(
                    area.x >= window.x
                        && area.y >= window.y
                        && area.right() <= window.right()
                        && area.bottom() <= window.bottom(),
                    "{area:?} escapes {window:?} at {width}x{height}"
                );
            }
        }
    }
}
