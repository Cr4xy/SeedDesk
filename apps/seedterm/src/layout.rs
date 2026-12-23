//! Single layout source of truth shared by painting, pointer routing, and "Point at..." so hit
//! regions match drawn pixels.
//! All coordinates are device pixels; window scale is applied to logical theme metrics once at the
//! top of compute().

use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::dialog;
use seeddesk_app_widgets::find_bar;
use seeddesk_app_widgets::menu;
use seeddesk_app_widgets::status_line;
use seeddesk_app_widgets::tabs::{self, Placement, TabStrip};
use seeddesk_app_widgets::tooltip;

use crate::app::{App, Confirm, ContextMenu, MenuAction};
use crate::font::CellMetrics;
use crate::geom::Rect;
use crate::theme;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dialog {
    /// In logical pixels, which is what draws it.
    pub frame: dialog::Placed,
    /// In buffer pixels, which is what a press and **Point at...** measure
    /// against.
    pub device: dialog::Placed,
}

impl Dialog {
    #[cfg(test)]
    pub fn area(&self) -> Rect {
        self.device.panel
    }

    pub fn keep(&self) -> Rect {
        self.device.buttons.first().copied().unwrap_or(Rect::EMPTY)
    }

    pub fn close(&self) -> Rect {
        self.device.buttons.get(1).copied().unwrap_or(Rect::EMPTY)
    }
}

pub fn answers() -> &'static [dialog::Button<'static>; 2] {
    use seeddesk_app_services::regional::Language;
    use std::sync::OnceLock;
    static CACHE: [OnceLock<[dialog::Button<'static>; 2]>; Language::ALL.len()] =
        [const { OnceLock::new() }; Language::ALL.len()];
    let language = seeddesk_app_services::regional::preferences().language;
    CACHE[language.index()].get_or_init(|| {
        [
            dialog::Button::plain(crate::locale::text("Keep it open")),
            dialog::Button::danger(crate::locale::text("Close it")),
        ]
    })
}

pub fn spec(asked: &Confirm) -> dialog::Spec<'_> {
    dialog::Spec::new(&asked.question, &asked.detail, answers()).width(theme::dialog_width())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Menu {
    pub rows: Vec<menu::Row<MenuAction>>,
    /// In logical pixels, which is what draws it.
    pub frame: menu::Placed,
    /// In buffer pixels, which is what hit-testing and **Point at...** use.
    pub device: menu::Placed,
    pub scale: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub inactive: Vec<Rect>,
    pub window: Rect,
    pub strip: Rect,
    pub tabs: TabStrip,
    pub grid: Rect,
    /// The scrollbar's track, when there is scrollback to reach.
    pub track: Option<Rect>,
    pub thumb: Rect,
    /// The shared find bar along the bottom, while it is open: its strip in
    /// the buffer's pixels and the bar laid out in it in logical ones.
    pub search: Option<find_bar::Placed>,
    pub notice: Option<Rect>,
    pub retry: Option<Rect>,
    /// Target URI tooltip shown on Shift-hover over an explicit `OSC 8` link (anti-spoofing).
    pub link_tooltip: Option<tooltip::Tooltip>,
    /// Full tab title tooltip shown after hovering over a truncated or scrolled-clipped tab.
    pub tab_tooltip: Option<tooltip::Tooltip>,
    pub menu: Option<Menu>,
    pub dialog: Option<Dialog>,
    pub cell: CellMetrics,
    pub columns: usize,
    pub rows: usize,
}

impl Layout {
    /// Which cell of the drawn grid one pointer position stands on, clamped
    /// into the grid so that a drag which leaves the window keeps selecting
    /// the row it left by.
    #[must_use]
    pub fn cell_at(&self, x: f64, y: f64) -> (usize, usize) {
        let column = ((x - f64::from(self.grid.x)) / f64::from(self.cell.advance.max(1))).floor();
        let row = ((y - f64::from(self.grid.y)) / f64::from(self.cell.height.max(1))).floor();
        let column = column.clamp(0.0, self.columns.saturating_sub(1) as f64) as usize;
        let row = row.clamp(0.0, self.rows.saturating_sub(1) as f64) as usize;
        (row, column)
    }

    /// The nearest character boundary, including the boundary after the last
    /// cell. Mouse reports and word lookup still use occupied cells.
    pub fn boundary_at(&self, x: f64, y: f64) -> (usize, usize) {
        let (row, _) = self.cell_at(x, y);
        let column = ((x - f64::from(self.grid.x)) / f64::from(self.cell.advance.max(1)))
            .round()
            .clamp(0.0, self.columns as f64) as usize;
        (row, column)
    }

    #[must_use]
    pub fn cell_box(&self, row: usize, column: usize, width: usize) -> Rect {
        let x = self.grid.x + i32_of(column) * self.cell.advance;
        let y = self.grid.y + i32_of(row) * self.cell.height;
        Rect::new(
            x,
            y,
            self.cell.advance * i32_of(width.max(1)),
            self.cell.height,
        )
    }
}

fn i32_of(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

#[must_use]
pub fn status_style(scale: i32) -> status_line::Style {
    status_line::Style::standard().at_scale(scale)
}

#[must_use]
pub fn retry_room(app: &App) -> i32 {
    let label = seeddesk_app_widgets::theme::button_width(&app.text, crate::locale::text("Retry"));
    seeddesk_ui::appearance::metric(88).max(label) * app.scale.max(1)
}

fn retry_button(line: Rect, room: i32, scale: i32) -> Rect {
    let (_, kept) = line.split_right(room);
    kept.inset_xy(4 * scale, 2 * scale)
}

pub const WINDOW_LAYOUT: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Definition);

#[must_use]
pub fn compute(app: &App) -> Layout {
    let scale = app.scale.max(1);
    let unit = |logical: i32| logical * scale;
    let window = Rect::new(0, 0, app.width.max(1), app.height.max(1));

    let (strip, rest) = window.split_top(unit(theme::tab_strip_height()));
    let (rest, notice) = if app.status.is_empty() {
        (rest, None)
    } else {
        let (rest, line) = rest.split_bottom(status_style(scale).height);
        (rest, Some(line))
    };
    let (rest, search) = if app.search.bar.is_open() {
        let (rest, bar) = rest.split_bottom(unit(find_bar::height()));
        (
            rest,
            Some(find_bar::Placed::new(
                &app.text,
                bar,
                scale,
                &app.search.bar,
            )),
        )
    } else {
        (rest, None)
    };

    let scrollback = app.tab().is_some_and(|tab| tab.screen.maximum_view() > 0);
    // Output may reveal the scrollbar, but must never change the grid.
    let (body, gutter) = rest.split_right(unit(theme::scrollbar_width()));
    let track = scrollback.then_some(gutter);

    let inner = body.inset(unit(theme::role_grid_margin()));
    let cell = app.metrics;
    let columns = usize::try_from(inner.width / cell.advance.max(1))
        .unwrap_or(1)
        .max(1);
    let rows = usize::try_from(inner.height / cell.height.max(1))
        .unwrap_or(1)
        .max(1);
    let grid = Rect::new(
        inner.x,
        inner.y,
        i32_of(columns) * cell.advance,
        i32_of(rows) * cell.height,
    );

    let thumb = track.map_or(Rect::EMPTY, |track| thumb_of(app, track));

    let retry = notice
        .filter(|_| app.retry_offered().is_some())
        .map(|line| retry_button(line, retry_room(app), scale));

    let now = seeddesk_ui::clock::behaviour();
    let mut targets = vec![(crate::app::Control::Grid, grid)];
    if let Some(area) = retry {
        targets.push((crate::app::Control::Retry, area));
    }
    if let Some(bar) = search {
        targets.extend(
            bar.bar
                .parts()
                .into_iter()
                .map(|(part, rect)| (crate::app::Control::Search(part), bar.device(rect))),
        );
    }
    if let Some(track) = track {
        targets.push((crate::app::Control::Scrollbar, track));
    }
    app.moved_controls
        .borrow_mut()
        .observe(notice.is_some(), targets, now);
    let inactive = app
        .moved_controls
        .borrow()
        .inactive_rects(now)
        .copied()
        .collect();
    let tabs = tabs(app, strip, scale);
    let logical_window = Rect::new(
        window.x / scale,
        window.y / scale,
        (window.width / scale).max(1),
        (window.height / scale).max(1),
    );
    let link_tooltip = app
        .link
        .as_ref()
        .filter(|link| link.explicit && app.confirm.is_none() && app.menu.is_none())
        .and_then(|link| {
            let (x, y) = app.pointer?;
            let anchor = tooltip::under_pointer(
                (x / f64::from(scale)).round() as i32,
                (y / f64::from(scale)).round() as i32,
            );
            Some(tooltip::lay_out(
                &app.text,
                &tooltip::Tip::words(&link.address),
                anchor,
                logical_window,
                tooltip::Style::standard(),
            ))
        });
    let tab_tooltip = (link_tooltip.is_none()
        && app.confirm.is_none()
        && app.menu.is_none()
        && app.carried.is_none())
    .then(|| app.tab_hover.shown().copied())
    .flatten()
    .and_then(|id| {
        let index = app.tabs.iter().position(|tab| tab.id == id)?;
        if !tab_title_truncated(app, &tabs, index) {
            return None;
        }
        let slot = tabs.slot(index)?;
        if slot.visible.is_empty() {
            return None;
        }
        let anchor = Rect::new(
            slot.visible.x / scale,
            slot.visible.y / scale,
            (slot.visible.width / scale).max(1),
            (slot.visible.height / scale).max(1),
        );
        Some(tooltip::lay_out(
            &app.text,
            &tooltip::Tip::words(app.tabs[index].title()),
            anchor,
            logical_window,
            tooltip::Style::standard(),
        ))
    });
    Layout {
        inactive,
        window,
        strip,
        tabs,
        grid,
        track,
        thumb,
        search,
        notice,
        retry,
        link_tooltip,
        tab_tooltip,
        menu: app
            .menu
            .as_ref()
            .filter(|_| app.confirm.is_none())
            .map(|open| context_menu(app, open, window, scale)),
        // Overlay only: confirm dialog must not resize the grid or send SIGWINCH before closing.
        dialog: app
            .confirm
            .as_ref()
            .map(|asked| dialog(&app.text, asked, window, scale)),
        cell,
        columns,
        rows,
    }
}

/// Whether the tab at `index` cannot show its whole title in the strip (either
/// because the label had to be ellipsized or because the scrolled strip clips
/// the slot), so a hover tooltip adds information.
#[must_use]
pub fn tab_title_truncated(app: &App, tabs: &TabStrip, index: usize) -> bool {
    let (Some(tab), Some(slot)) = (app.tabs.get(index), tabs.slot(index)) else {
        return false;
    };
    if slot.visible.is_empty() {
        return false;
    }
    if slot.visible.width < slot.area.width {
        return true;
    }
    let scale = app.scale.max(1);
    app.text.set_scale(scale);
    let style = theme::tab_strip(scale);
    let logical_room = slot.label.width.div_euclid(scale);
    app.text
        .measure(tab.title(), style.label_size / scale as f32)
        > logical_room
}

pub const MENU_LAYOUT: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Definition);

fn scale_rect(rect: Rect, scale: i32) -> Rect {
    Rect::new(
        rect.x * scale,
        rect.y * scale,
        rect.width * scale,
        rect.height * scale,
    )
}

fn context_menu(app: &App, open: &ContextMenu, window: Rect, scale: i32) -> Menu {
    let scale = scale.max(1);
    let logical = Rect::new(
        window.x / scale,
        window.y / scale,
        window.width / scale,
        window.height / scale,
    );
    let rows = app.menu_rows(&open.kind);
    let style = menu::MenuStyle::standard();
    let frame = open.viewport.layout(
        &rows,
        menu::Anchor::Point(open.anchor.0, open.anchor.1),
        logical,
        &app.text,
        &style,
    );
    let device = menu::Placed {
        panel: scale_rect(frame.panel, scale),
        rows: frame
            .rows
            .iter()
            .map(|row| scale_rect(*row, scale))
            .collect(),
        bar: if frame.bar.is_shown() {
            seeddesk_app_widgets::scrollbar::Scrollbar::vertical(
                scale_rect(frame.bar.track, scale),
                2,
                1,
                0,
            )
        } else {
            seeddesk_app_widgets::scrollbar::Scrollbar::NONE
        },
    };
    Menu {
        rows,
        frame,
        device,
        scale,
    }
}

pub const DIALOG_LAYOUT: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Definition);

/// Centers the close dialog and clamps it to the window: output scale or larger interface text can
/// exceed minimum window bounds and push buttons off-screen.
fn dialog(text: &Text, asked: &Confirm, window: Rect, scale: i32) -> Dialog {
    let scale = scale.max(1);
    let logical = Rect::new(
        window.x / scale,
        window.y / scale,
        window.width / scale,
        window.height / scale,
    );
    let frame = dialog::layout(
        logical,
        text,
        &spec(asked),
        &dialog::DialogStyle::standard(),
    );
    let device = frame.scaled(scale);
    Dialog { frame, device }
}

/// Tab strip layout source: tabs shrink to a minimum readable width before scrolling, keeping the
/// new-tab button reachable regardless of tab count.
pub const TAB_LAYOUT: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Definition);

fn tabs(app: &App, strip: Rect, scale: i32) -> TabStrip {
    tabs::lay_out(
        &app.text,
        strip,
        &app.strip_tabs(),
        &theme::tab_strip(scale),
        Placement {
            new_tab: true,
            scroll: app.tab_scroll,
            ..Placement::default()
        },
    )
}

pub const SEARCH_LAYOUT: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Definition);

pub const THUMB_LAYOUT: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Definition);

/// Computes the scrollbar thumb; enforces a minimum grabbable height and distributes remaining
/// travel across the shorter track.
fn thumb_of(app: &App, track: Rect) -> Rect {
    bar_of(app, track).thumb
}

/// The scrollback's scrollbar on `track`, counted in rows from the top of
/// everything the tab still remembers.
pub fn bar_of(app: &App, track: Rect) -> seeddesk_app_widgets::scrollbar::Scrollbar {
    let Some(tab) = app.tab() else {
        return seeddesk_app_widgets::scrollbar::Scrollbar::NONE;
    };
    let total = tab.screen.total_rows().max(1);
    let visible = tab.screen.rows.min(total);
    let count = |rows: usize| i64::try_from(rows).unwrap_or(i64::MAX);
    seeddesk_app_widgets::scrollbar::Scrollbar::vertical(
        track,
        count(total),
        count(visible),
        count(tab.screen.first_visible_row()),
    )
}

#[cfg(test)]
mod tests {
    use super::{compute, i32_of, status_style};
    use crate::geom::Rect;
    use crate::test_support::{app, ManualClock};
    use crate::theme;

    #[test]
    fn the_grid_is_a_whole_number_of_cells_inside_the_window() {
        let app = app(800, 600);
        let layout = compute(&app);
        assert!(layout.columns > 20 && layout.rows > 10);
        assert_eq!(
            layout.grid.width,
            i32_of(layout.columns) * layout.cell.advance
        );
        assert_eq!(layout.grid.height, i32_of(layout.rows) * layout.cell.height);
        assert!(layout.grid.bottom() <= layout.window.bottom());
        assert!(layout.grid.right() <= layout.window.right());
        assert!(layout.grid.y >= layout.strip.bottom());
    }

    #[test]
    fn a_window_far_too_small_still_measures_one_cell() {
        let app = app(8, 8);
        let layout = compute(&app);
        assert_eq!(layout.columns, 1);
        assert_eq!(layout.rows, 1);
    }

    #[test]
    fn every_tab_stands_on_the_strip_and_leaves_room_for_the_new_tab_button() {
        let mut app = app(800, 600);
        for _ in 0..4 {
            app.open_detached_tab();
        }
        let layout = compute(&app);
        assert_eq!(layout.tabs.slots.len(), 5);
        for slot in &layout.tabs.slots {
            assert_eq!(slot.area.y, layout.strip.y);
            assert_eq!(slot.area.height, layout.strip.height);
            assert!(slot.label.right() <= slot.area.right());
        }
        let last = layout.tabs.slots.last().expect("a tab");
        let new_tab = layout.tabs.new_tab.expect("the new-tab button");
        assert!(new_tab.x >= last.area.right());
        assert!(new_tab.right() <= layout.window.right());
    }

    #[test]
    fn a_strip_too_full_for_every_tab_scrolls_and_still_shows_the_one_in_front() {
        let mut app = app(400, 300);
        for _ in 0..12 {
            app.open_detached_tab();
        }
        let layout = compute(&app);
        let narrowest = theme::tab_minimum_width() * app.scale.max(1);
        assert!(layout
            .tabs
            .slots
            .iter()
            .all(|slot| slot.area.width >= narrowest));
        assert!(layout.tabs.travel > 0, "the strip scrolls");
        let front = layout.tabs.slot(app.active).expect("the tab in front");
        assert_eq!(front.visible, front.area, "{front:?}");
        let new_tab = layout.tabs.new_tab.expect("the new-tab button");
        assert!(new_tab.right() <= layout.window.right());
    }

    #[test]
    fn the_scrollbar_appears_only_when_there_is_scrollback_to_reach() {
        let mut app = app(800, 600);
        assert!(compute(&app).track.is_none());
        let before = compute(&app);
        for _ in 0..80 {
            app.tab_mut().expect("a tab").screen.feed(b"line\r\n");
        }
        let layout = compute(&app);
        let track = layout.track.expect("a track");
        assert_eq!(track.right(), layout.window.right());
        assert!(layout.grid.right() <= track.x);
        assert_eq!(
            (layout.grid, layout.columns, layout.rows),
            (before.grid, before.columns, before.rows)
        );
        assert_eq!(app.tab().unwrap().screen.columns, before.columns);
        assert!(layout.thumb.height >= 1);
        assert!(layout.thumb.y >= track.y);
        assert!(layout.thumb.bottom() <= track.bottom());
    }

    #[test]
    fn the_thumb_stands_where_the_view_is() {
        let mut app = app(800, 600);
        for _ in 0..500 {
            app.tab_mut().expect("a tab").screen.feed(b"line\r\n");
        }
        let bottom = compute(&app).thumb;
        app.tab_mut().expect("a tab").screen.scroll_view(10_000);
        let top = compute(&app).thumb;
        assert!(top.y < bottom.y, "scrolling up did not move the thumb up");
        assert_eq!(top.y, compute(&app).track.expect("a track").y);
    }

    #[test]
    fn the_search_bar_takes_a_strip_off_the_bottom() {
        let mut app = app(800, 600);
        let without = compute(&app).grid.height;
        app.open_search();
        let layout = compute(&app);
        let bar = layout.search.expect("a search bar");
        assert_eq!(bar.area.bottom(), layout.window.bottom());
        assert!(layout.grid.bottom() <= bar.area.y);
        assert!(layout.grid.height < without);
        let parts = &bar.bar;
        assert!(parts.query.area.right() <= parts.earlier.x);
        assert!(parts.earlier.right() <= parts.later.x);
        assert!(parts.later.right() <= parts.close.x);
        assert!(bar.device(parts.close).right() <= bar.area.right());
        assert!(
            parts.match_case.is_some() && parts.whole_word.is_some(),
            "the terminal find bar offers match-case and whole-word toggles"
        );
    }

    #[test]
    fn a_notice_takes_the_line_below_the_search_bar() {
        let mut app = app(800, 600);
        app.open_search();
        app.report("Something went wrong");
        let layout = compute(&app);
        let notice = layout.notice.expect("a notice");
        let bar = layout.search.expect("a search bar");
        assert_eq!(notice.bottom(), layout.window.bottom());
        assert_eq!(bar.area.bottom(), notice.y);
        assert_eq!(notice.height, status_style(app.scale).height);
    }

    #[test]
    fn a_question_stands_inside_the_window_and_leaves_the_grid_where_it_was() {
        for (width, height) in [
            (800, 600),
            (
                i32::try_from(theme::MINIMUM_WIDTH).expect("a window width"),
                i32::try_from(theme::MINIMUM_HEIGHT).expect("a window height"),
            ),
        ] {
            let mut app = app(width, height);
            let before = compute(&app);
            assert!(before.dialog.is_none());
            app.tabs[0].pretend_running = Some("cargo".to_owned());
            app.request_close_window();
            let layout = compute(&app);
            let dialog = layout.dialog.clone().expect("a question");
            assert_eq!(
                (layout.grid, layout.columns, layout.rows),
                (before.grid, before.columns, before.rows),
                "the question resized the terminal behind it"
            );
            for area in [
                dialog.area(),
                dialog.device.title,
                dialog.device.message,
                dialog.keep(),
                dialog.close(),
            ] {
                assert_eq!(
                    area.intersect(layout.window),
                    area,
                    "{area:?} left the {width}x{height} window"
                );
            }
            for answer in [dialog.keep(), dialog.close()] {
                assert_eq!(
                    answer.intersect(dialog.area()),
                    answer,
                    "an answer left the panel it is drawn on"
                );
                assert!(
                    answer.width > 0 && answer.height > 0,
                    "an answer has no room"
                );
            }
            assert!(
                dialog.keep().right() <= dialog.close().x,
                "the two answers overlap"
            );
        }
    }

    #[test]
    fn a_pointer_lands_on_the_cell_it_is_over_and_never_outside_the_grid() {
        let app = app(800, 600);
        let layout = compute(&app);
        let origin = layout.cell_at(f64::from(layout.grid.x), f64::from(layout.grid.y));
        assert_eq!(origin, (0, 0));
        let inside = layout.cell_at(
            f64::from(layout.grid.x + layout.cell.advance * 3) + 0.5,
            f64::from(layout.grid.y + layout.cell.height * 2) + 0.5,
        );
        assert_eq!(inside, (2, 3));
        let far = layout.cell_at(10_000.0, 10_000.0);
        assert_eq!(far, (layout.rows - 1, layout.columns - 1));
        let before = layout.cell_at(-500.0, -500.0);
        assert_eq!(before, (0, 0));
    }

    #[test]
    fn a_cell_box_is_where_that_cell_was_drawn() {
        let app = app(800, 600);
        let layout = compute(&app);
        let area = layout.cell_box(2, 3, 1);
        assert_eq!(
            area,
            Rect::new(
                layout.grid.x + layout.cell.advance * 3,
                layout.grid.y + layout.cell.height * 2,
                layout.cell.advance,
                layout.cell.height,
            )
        );
        assert_eq!(layout.cell_box(0, 0, 2).width, layout.cell.advance * 2);
    }

    #[test]
    fn the_whole_window_grows_with_the_output_scale() {
        let mut app = app(800, 600);
        let one = compute(&app);
        app.rescaled(2);
        app.resized(1600, 1200);
        let two = compute(&app);
        assert_eq!(two.strip.height, one.strip.height * 2);
        // Not exactly equal: a cell is a whole number of buffer pixels, and
        // rounding one cell up is a smaller error when there are twice as many
        // pixels to round in. The same window is the same window, though.
        let columns = (two.columns as i32 - one.columns as i32).abs();
        let rows = (two.rows as i32 - one.rows as i32).abs();
        assert!(columns <= 4, "{} against {}", two.columns, one.columns);
        assert!(rows <= 2, "{} against {}", two.rows, one.rows);
        assert!(two.cell.advance > one.cell.advance);
        assert_eq!(theme::tab_strip_height() * 2, two.strip.height);
    }
    #[test]
    fn a_late_failure_resizes_the_screen_and_guards_moved_find_controls() {
        let Some(environment) =
            seeddesk_app_storage::test_support::isolated_test("terminal-notice-layout")
        else {
            return;
        };
        ManualClock::install(&environment, seeddesk_ui::clock::behaviour());
        for (width, height) in [(800, 600), (400, 300)] {
            let mut app = app(width, height);
            app.open_search();
            let before = compute(&app);
            app.report("Paste failed");
            let after = compute(&app);
            assert_ne!(before.search.unwrap().area, after.search.unwrap().area);
            assert_eq!(app.tab().unwrap().screen.rows, after.rows);
            assert_eq!(app.tab().unwrap().screen.columns, after.columns);
            let close = crate::app::Control::Search(seeddesk_app_widgets::find_bar::Part::Close);
            let now = seeddesk_ui::clock::behaviour();
            assert!(!app.moved_controls.borrow().enabled(&close, now));
            assert!(seeddesk_app_widgets::field_input::Host::text_field(&app).is_some());
            let search = after.search.unwrap();
            let (cx, cy) = search.device(search.bar.close).middle();
            assert!(after.inactive.iter().any(|rect| rect.holds(cx, cy)));
            assert!(app
                .moved_controls
                .borrow_mut()
                .expire(now + seeddesk_ui::appearance::TARGET_SETTLE));
            assert!(compute(&app).inactive.is_empty());
            assert!(seeddesk_app_widgets::field_input::Host::text_field(&app).is_some());
        }
    }
}
