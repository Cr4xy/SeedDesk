//! Painter, pointer hit-testing, and "Point at..." inspection all read one computed layout so boxes
//! never disagree.
//! Stacking from both ends inwards gives remaining growth space to the clock faces.

use seeddesk_app_drawing::text::Align;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::split_pane::{Split, SplitStyle};
use seeddesk_app_widgets::status_line;
use seeddesk_app_widgets::table::{self, Column, Headings, Rows, Table};
use seeddesk_app_widgets::tabs::{self as strip, Placement, TabStrip};

use crate::app::{self, App, Control, Tab};
use crate::format;
#[cfg(test)]
use crate::format::Millis;
use crate::geom::Rect;
use crate::model::{Countdown, Moment};
pub use crate::setter::Setter;
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;

pub const DEFINITION: WidgetSource = widget_source!(Definition);

pub const LAPS_SPLIT: WidgetSource = widget_source!(Definition);

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub window: Rect,
    pub tabs: Tabs,
    /// One face on the stopwatch, and one for every countdown there is.
    pub faces: Vec<Face>,
    pub face_view: Rect,
    pub grid_extent: seeddesk_app_widgets::scroll_view::Extent,
    pub grid_bar: seeddesk_app_widgets::scrollbar::Scrollbar,
    pub grid_columns: usize,
    pub grid_row_height: usize,
    pub controls: Vec<ControlBox>,
    pub tail: Tail,
    pub status: Rect,
    /// Width reserved at the right of the status bar for Retry so status words
    /// never shift when a failure makes Retry appear.
    pub retry_reserve: i32,
    pub retry: Rect,
    /// Present on the stopwatch above the laps list; None on countdowns because settings fit their
    /// content height with no movable divider.
    pub split: Option<Split>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tabs {
    pub strip: TabStrip,
    pub chime: Rect,
}

impl Tabs {
    #[cfg(test)]
    #[must_use]
    pub fn of(&self, tab: Tab) -> Rect {
        self.strip
            .slot(tab.index())
            .map_or(Rect::EMPTY, |slot| slot.visible)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    /// Which countdown this is the face of. The stopwatch's face is the only
    /// one on its tab and says zero.
    pub index: usize,
    /// The room this face was given, which is the whole of it on the
    /// stopwatch and one cell of a grid on the countdowns.
    pub cell: Rect,
    /// Square backdrop behind the dial; highlights the selected countdown when multiple exist and
    /// anchors its remove button.
    pub card: Rect,
    pub dial: Rect,
    /// The ring itself, which runs inside the marks around it when there are
    /// any.
    pub ring: Rect,
    /// Whether the marks round the ring are drawn. A small dial has no room
    /// for them, and at that size they are noise rather than a clock face.
    pub ticks: bool,
    /// The line above the digits naming which countdown they are of. Empty
    /// on the stopwatch, and on a dial too small to fit it.
    pub title: Rect,
    pub clock: Rect,
    /// The height they are drawn at, which shrinks so that the digits always
    /// stand inside the ring rather than across it.
    pub size: f32,
    /// The line under the digits saying what they are of, and the one under
    /// that saying when the countdown began and when it ends. Either is
    /// empty when the dial has no room for it.
    pub note: Rect,
    pub detail: Rect,
    /// The button in the cell's corner that takes this countdown away. Empty
    /// on the stopwatch.
    pub remove: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlBox {
    pub control: Control,
    pub area: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tail {
    Laps(Box<Laps>),
    Setter(Box<Setter>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Laps {
    pub area: Rect,
    /// The table of laps, newest first, under its three headings, with the
    /// scrollbar beside the rows that is not there at all while every lap
    /// fits. It scrolls by whole laps.
    pub table: Table,
    pub empty: Rect,
}

pub const NUMBER_COLUMN: usize = 0;
pub const SPLIT_COLUMN: usize = 1;
pub const TOTAL_COLUMN: usize = 2;

/// Time columns split remaining width after the lap number; headings never sort because laps stay
/// in capture order.
#[must_use]
pub fn lap_columns() -> [Column<'static>; 3] {
    [
        Column::fixed(
            crate::locale::text(app::LAP_HEADING),
            theme::lap_number_width(),
            theme::lap_number_minimum(),
        )
        .aligned(Align::Left)
        .unsorted(),
        Column::fill(
            crate::locale::text(app::SPLIT_HEADING),
            theme::lap_time_minimum(),
        )
        .aligned(Align::Right)
        .unsorted(),
        Column::fill(
            crate::locale::text(app::TOTAL_HEADING),
            theme::lap_time_minimum(),
        )
        .aligned(Align::Right)
        .unsorted(),
    ]
}

impl Laps {
    /// 1-based lap number at row index. Newest-first keeps the just-recorded lap visible instead of
    /// off the bottom of a long list.
    #[must_use]
    pub const fn number_of(&self, index: usize) -> usize {
        self.table.count.saturating_sub(index)
    }

    /// Where one lap, counting from one, stands in the table.
    #[cfg(test)]
    #[must_use]
    pub fn row_of(&self, number: usize) -> Rect {
        self.table.row(self.table.count.saturating_sub(number))
    }
}

impl Layout {
    #[must_use]
    pub fn laps(&self) -> Option<&Laps> {
        match &self.tail {
            Tail::Laps(laps) => Some(laps.as_ref()),
            Tail::Setter(_) => None,
        }
    }

    #[must_use]
    pub fn setter(&self) -> Option<&Setter> {
        match &self.tail {
            Tail::Setter(setter) => Some(setter.as_ref()),
            Tail::Laps(_) => None,
        }
    }

    #[must_use]
    pub fn face_at(&self, x: f64, y: f64) -> Option<&Face> {
        self.face_view
            .holds(x, y)
            .then(|| self.faces.iter().find(|face| face.cell.holds(x, y)))
            .flatten()
    }

    /// The one box every dial is inside, which is everything that moves on a
    /// steady tick.
    #[must_use]
    pub fn dials(&self) -> Rect {
        let mut dials = self.faces.iter().map(|face| face.dial);
        let Some(first) = dials.next() else {
            return Rect::EMPTY;
        };
        dials.fold(first, |whole, dial| {
            let x = whole.x.min(dial.x);
            let y = whole.y.min(dial.y);
            Rect::new(
                x,
                y,
                whole.right().max(dial.right()) - x,
                whole.bottom().max(dial.bottom()) - y,
            )
        })
    }
}

#[must_use]
pub fn compute(app: &App) -> Layout {
    let window = Rect::new(0, 0, app.width.max(1), app.height.max(1));
    let (body, status) = window.split_bottom(status_line::Style::standard().height);
    let (tabs_area, body) = body.split_top(theme::tab_height());
    // Laps share window growth via their split while countdown settings keep fixed content height;
    // both yield space before squeezing faces out of a short window.
    let (upper, tail_area, split) = match app.tab {
        Tab::Stopwatch => {
            let split = app.laps_split.layout(body, 1, &SplitStyle::standard());
            (split.first, split.second, Some(split))
        }
        Tab::Countdown => {
            let available = (body.height - theme::control_row_height()).max(0);
            let tail_height = Setter::height(app, body.width)
                .min((available - theme::FACE_MINIMUM).max(theme::TAIL_MINIMUM))
                .min(body.height);
            let (upper, tail_area) = body.split_bottom(tail_height);
            (upper, tail_area, None)
        }
    };
    let (face_area, controls_area) = upper.split_bottom(theme::control_row_height());

    let (face_view, grid_track) = if app.tab == Tab::Countdown {
        face_area.split_right(seeddesk_app_widgets::theme::role_scrollbar_width())
    } else {
        (face_area, Rect::EMPTY)
    };
    let count = app.session.countdowns.len().max(1);
    let (columns, row_height) = grid_geometry(face_view, count);
    let rows = count.div_ceil(columns);
    let extent = seeddesk_app_widgets::scroll_view::Extent::new(
        rows.saturating_mul(row_height),
        usize::try_from(face_view.height.max(0)).unwrap_or(0),
    );
    let offset = app.grid_scroll.offset().min(extent.furthest());
    let faces = if app.tab == Tab::Stopwatch {
        vec![face(app, 0, face_area, 1)]
    } else {
        let first_row = offset / row_height;
        let visible_rows = extent.viewport.div_ceil(row_height).saturating_add(1);
        let last_row = first_row.saturating_add(visible_rows).min(rows);
        let cell_width = face_view.width / i32::try_from(columns).unwrap_or(1);
        let mut faces = Vec::new();
        for row in first_row..last_row {
            let start = row.saturating_mul(columns);
            let end = start.saturating_add(columns).min(count);
            let in_row = end - start;
            let left = face_view.x
                + (face_view.width - cell_width * i32::try_from(in_row).unwrap_or(1)) / 2;
            let relative = row
                .saturating_mul(row_height)
                .saturating_sub(first_row.saturating_mul(row_height));
            let y = i64::from(face_view.y) + i64::try_from(relative).unwrap_or(i64::MAX)
                - i64::try_from(offset % row_height).unwrap_or(0);
            for index in start..end {
                let cell = Rect::new(
                    left + cell_width * i32::try_from(index - start).unwrap_or(0),
                    i32::try_from(y).unwrap_or(i32::MAX),
                    cell_width,
                    i32::try_from(row_height).unwrap_or(i32::MAX),
                );
                if !cell.intersect(face_view).is_empty() {
                    faces.push(face(app, index, cell, count));
                }
            }
        }
        faces
    };

    let retry_reserve = if app.view.is_some() {
        (app.text
            .measure(crate::locale::text("Retry"), theme::text_size())
            + 24)
            .min(status.width)
    } else {
        0
    };
    let retry = if app.retry_visible() && retry_reserve > 0 {
        status.split_right(retry_reserve).1
    } else {
        Rect::EMPTY
    };

    Layout {
        window,
        tabs: tabs(app, tabs_area),
        faces,
        face_view,
        grid_extent: if app.tab == Tab::Countdown {
            extent
        } else {
            Default::default()
        },
        grid_bar: app.grid_scroll.bar(grid_track, extent),
        grid_columns: columns,
        grid_row_height: row_height,
        controls: controls(app, controls_area),
        tail: match app.tab {
            Tab::Stopwatch => Tail::Laps(Box::new(laps(app, tail_area))),
            Tab::Countdown => Tail::Setter(Box::new(Setter::new(app, tail_area))),
        },
        retry_reserve,
        retry,
        status,
        split,
    }
}

fn tabs(app: &App, area: Rect) -> Tabs {
    let chime_width = (seeddesk_app_widgets::controls::check_box_width(
        &app.text,
        app.chime_label(),
        theme::button_height(),
    ) + theme::role_gap() * 2)
        .min(area.width);
    let (_, end) = area.split_right(chime_width);
    let strip = strip::lay_out(
        &app.text,
        area,
        &app.tab_strip(None),
        &theme::tab_strip(),
        Placement {
            trailing: end.width,
            ..Placement::default()
        },
    );
    Tabs {
        strip,
        // The chime check box keeps clear of the strip's edges rather than
        // filling its height.
        chime: end.inset_xy(
            theme::role_gap(),
            (area.height - theme::button_height()) / 2,
        ),
    }
}

/// Splits area into count cells by choosing the column count with the least oblong cells (ties
/// favor fewer columns, e.g. 2x2 over 3+1), centering any partial last row.
#[must_use]
#[cfg(test)]
pub fn grid(count: usize, area: Rect) -> Vec<Rect> {
    let count = count.max(1);
    let (columns, row_height) = grid_geometry(area, count);
    let cell_width = area.width / i32::try_from(columns).unwrap_or(1).max(1);
    let cell_height = i32::try_from(row_height).unwrap_or(i32::MAX);
    let rows = count.div_ceil(columns);
    (0..count)
        .map(|index| {
            let row = index / columns;
            let column = index % columns;
            let in_this_row = if row + 1 == rows {
                count - row * columns
            } else {
                columns
            };
            let row_width = cell_width * i32::try_from(in_this_row).unwrap_or(1);
            let left = area.x + (area.width - row_width) / 2;
            Rect::new(
                left + cell_width * i32::try_from(column).unwrap_or(0),
                area.y + cell_height * i32::try_from(row).unwrap_or(0),
                cell_width,
                cell_height,
            )
        })
        .collect()
}

// Keep the existing compact grid while readable cells fit. Geometry for a
// larger collection depends only on the capacity of this viewport; it never
// builds an offscreen face or scans every timer to lay the window out.
fn grid_geometry(area: Rect, count: usize) -> (usize, usize) {
    let minimum = theme::FACE_MINIMUM.max(1);
    let across = usize::try_from((area.width / minimum).max(1)).unwrap_or(1);
    let down = usize::try_from((area.height / minimum).max(1)).unwrap_or(1);
    let shown = count.max(1).min(across.saturating_mul(down));
    let mut columns = 1;
    let mut best = 0;
    for candidate in 1..=shown.min(across) {
        let rows = shown.div_ceil(candidate);
        let width = area.width / i32::try_from(candidate).unwrap_or(1).max(1);
        let height = area.height / i32::try_from(rows).unwrap_or(1).max(1);
        let side = width.min(height);
        if side > best {
            columns = candidate;
            best = side;
        }
    }
    let visible_rows = shown.div_ceil(columns).max(1);
    let height = usize::try_from(area.height.max(0)).unwrap_or(0) / visible_rows;
    (columns, height.max(usize::try_from(minimum).unwrap_or(1)))
}

fn face(app: &App, index: usize, cell: Rect, among: usize) -> Face {
    let alone = among <= 1;
    // A lone face uses a wider margin with a minimum dial size; multiple faces pack tighter and
    // clamp to their cell so dials never overlap neighbors.
    let margin = if alone {
        theme::dial_margin()
    } else {
        theme::tile_margin()
    };
    let least = if alone { theme::DIAL_MINIMUM } else { 1 };
    let side = (cell.width.min(cell.height) - margin * 2).max(least);
    let dial = Rect::centred_in(cell, side, side);
    let ticks = side >= theme::ticks_from();
    let ring = dial.inset(if ticks {
        theme::dial_inset()
    } else {
        theme::tile_ring_inset()
    });
    // The card keeps half the tile margin clear of the cell's edge, so that
    // two cards side by side have a strip of window between them.
    let pad = margin - theme::tile_margin() / 2;
    let card =
        Rect::new(dial.x - pad, dial.y - pad, side + pad * 2, side + pad * 2).intersect(cell);
    let remove = if app.tab == Tab::Countdown {
        Rect::new(
            card.right() - theme::tile_margin() / 2 - theme::remove_width(),
            card.y + theme::tile_margin() / 2,
            theme::remove_width(),
            theme::remove_height(),
        )
        .intersect(cell)
    } else {
        Rect::EMPTY
    };

    // Shrinks digit font size to fit inside the ring's inner width rather than overlapping the arc
    // (e.g. 1:02:03 is 1.5x wider than 02:03).
    let room = (f64::from(ring.width - theme::dial_thickness() * 2).max(1.0)
        * f64::from(theme::FACE_SHARE)) as f32;
    let clock_text = app.face_text_of(index);
    let fitted = |available: f32, size: f32| {
        let wanted = app.text.display().measure(&clock_text, size);
        let shrink = if wanted > 0 {
            (available / wanted as f32).min(1.0)
        } else {
            1.0
        };
        (size * shrink).max(theme::face_minimum_size())
    };

    // Stacks title, digits, note, and detail inside the ring using chord widths at each line's
    // y-position, dropping outermost lines first when cramped.
    // Digits are re-measured against their final stack chord once placement is settled.
    let countdown = app.tab == Tab::Countdown;
    let mut show_title = countdown;
    let mut show_note = true;
    let mut show_detail = countdown;
    loop {
        let lines = i32::from(show_title) + i32::from(show_note) + i32::from(show_detail);
        let stack_top = |clock_line: i32| {
            dial.y + (dial.height - theme::note_height() * lines - clock_line) / 2
        };
        let title_height = if show_title { theme::note_height() } else { 0 };
        let mut size = fitted(room, theme::face_size());
        let clock_line = app.text.display().line_height(size);
        let band = chord(ring, stack_top(clock_line) + title_height, clock_line);
        size = fitted(band.width as f32, size);
        let clock_width = app.text.display().measure(&clock_text, size);
        let clock_line = app.text.display().line_height(size);
        let top = stack_top(clock_line);
        let title = if show_title {
            chord(ring, top, theme::note_height())
        } else {
            Rect::EMPTY
        };
        let clock = Rect::new(
            dial.x + (dial.width - clock_width) / 2,
            top + title_height,
            clock_width,
            clock_line,
        );
        let note = if show_note {
            chord(ring, clock.bottom(), theme::note_height())
        } else {
            Rect::EMPTY
        };
        let detail = if show_detail {
            let under = if show_note {
                note.bottom()
            } else {
                clock.bottom()
            };
            chord(ring, under, theme::note_height())
        } else {
            Rect::EMPTY
        };
        if show_detail && detail.width < theme::LINE_MINIMUM {
            show_detail = false;
            continue;
        }
        if show_title && title.width < theme::LINE_MINIMUM {
            show_title = false;
            continue;
        }
        if show_note && note.width < theme::LINE_MINIMUM {
            show_note = false;
            continue;
        }
        return Face {
            index,
            cell,
            card,
            dial,
            ring,
            ticks,
            title,
            clock,
            size,
            note,
            detail,
            remove,
        };
    }
}

/// Widest box of height at top fitting inside the ring's inner circle, measured at whichever edge
/// is further from center and inset slightly; empty if past the hole.
fn chord(ring: Rect, top: i32, height: i32) -> Rect {
    let inner = f64::from(ring.width.min(ring.height)) / 2.0 - f64::from(theme::dial_thickness());
    let centre_x = f64::from(ring.x) + f64::from(ring.width) / 2.0;
    let centre_y = f64::from(ring.y) + f64::from(ring.height) / 2.0;
    let furthest = (centre_y - f64::from(top))
        .abs()
        .max((f64::from(top + height) - centre_y).abs());
    let half = (inner * inner - furthest * furthest).max(0.0).sqrt() * f64::from(theme::FACE_SHARE);
    let width = (half * 2.0).floor() as i32;
    Rect::new((centre_x - half).ceil() as i32, top, width.max(0), height)
}

fn controls(app: &App, area: Rect) -> Vec<ControlBox> {
    let controls = app.controls();
    if controls.is_empty() {
        return Vec::new();
    }
    let count = i32::try_from(controls.len()).unwrap_or(1);
    let width =
        theme::control_width().min((area.width - theme::role_gap() * (count + 1)) / count.max(1));
    let width = width.max(1);
    let together = width * count + theme::role_gap() * (count - 1);
    let mut x = area.x + (area.width - together) / 2;
    let y = area.y + (area.height - theme::control_height()) / 2;
    controls
        .into_iter()
        .map(|control| {
            let box_ = ControlBox {
                control,
                area: Rect::new(x, y, width, theme::control_height()),
            };
            x += width + theme::role_gap();
            box_
        })
        .collect()
}

fn laps(app: &App, area: Rect) -> Laps {
    let inner = area.inset_xy(theme::role_padding(), 0);
    let style = theme::laps_table();
    let table = table::lay_out(
        &app.text,
        inner,
        &lap_columns(),
        Rows::new(app.session.stopwatch.laps.len()),
        app.scroll,
        &style,
        Headings::Columns,
    );
    Laps {
        area,
        // An empty list has no headings over it, only the line saying how to
        // take a lap, in the middle of the room the rows would have.
        empty: table.body,
        table,
    }
}

/// Dial progress in clockwise turns from top: stopwatch sweeps one turn per minute, while
/// countdowns show elapsed fraction (nearly full = nearly finished).
#[must_use]
pub fn sweep_of(app: &App, face: &Face) -> f64 {
    match app.tab {
        Tab::Stopwatch => {
            let elapsed = app.session.stopwatch.elapsed_at(app.now);
            (elapsed % format::MINUTE) as f64 / format::MINUTE as f64
        }
        Tab::Countdown => app.countdown_of(face.index).progress_at(app.now),
    }
}

#[must_use]
#[cfg(test)]
pub fn lap_turn(total: Millis) -> f64 {
    (total % format::MINUTE) as f64 / format::MINUTE as f64
}

/// Single source of truth for the active state color (stopwatch or selected countdown) so ring,
/// title, and action buttons always agree.
#[must_use]
pub fn accent(app: &App) -> u32 {
    match app.tab {
        Tab::Stopwatch => {
            if app.session.stopwatch.is_running() {
                theme::role_running()
            } else {
                theme::role_stopped()
            }
        }
        Tab::Countdown => accent_of(app.countdown(), app.now),
    }
}

/// The colour one face is drawn in: the stopwatch's, or its own countdown's.
#[must_use]
pub fn face_accent(app: &App, face: &Face) -> u32 {
    match app.tab {
        Tab::Stopwatch => accent(app),
        Tab::Countdown => accent_of(app.countdown_of(face.index), app.now),
    }
}

#[must_use]
pub fn accent_of(countdown: Countdown, now: Moment) -> u32 {
    if !countdown.is_set() {
        theme::role_stopped()
    } else if countdown.is_ringing() {
        theme::role_rung()
    } else if countdown.remaining_at(now) <= theme::CLOSING_AT_MILLIS {
        theme::role_closing()
    } else if countdown.is_running() {
        theme::role_pending()
    } else {
        theme::role_pending_deep()
    }
}

#[cfg(test)]
mod tests {
    use super::{compute, grid, lap_turn, sweep_of, Tail};
    use crate::app::Tab;
    use crate::fixture;
    use crate::format::{MINUTE, SECOND};
    use crate::geom::Rect;
    use crate::theme;
    use seeddesk_app_widgets::scroll_view::ScrollView;

    #[test]
    fn every_band_of_the_window_takes_its_own_room_and_no_more() {
        let app = fixture::app("layout-bands");
        let layout = compute(&app);
        assert_eq!(
            layout.window,
            crate::geom::Rect::new(0, 0, app.width, app.height)
        );
        assert_eq!(layout.tabs.strip.area.y, 0);
        assert_eq!(layout.tabs.strip.area.height, theme::tab_height());
        assert_eq!(layout.status.bottom(), layout.window.bottom());
        assert_eq!(
            layout.status.height,
            seeddesk_app_widgets::theme::status_height()
        );
        let tail = match &layout.tail {
            Tail::Laps(laps) => laps.area,
            Tail::Setter(setter) => setter.area,
        };
        assert_eq!(tail.bottom(), layout.status.y);
        assert_eq!(layout.faces.len(), 1);
        assert!(layout.faces[0].cell.bottom() <= tail.y);
        assert!(
            layout.faces[0].dial.width >= theme::DIAL_MINIMUM,
            "the face is never smaller than a dial"
        );
        assert!(layout.faces[0].ticks);
        assert!(layout.faces[0].remove.is_empty());
    }

    #[test]
    fn the_face_is_what_grows_when_the_window_does() {
        let mut app = fixture::app("layout-growth");
        let small = compute(&app).faces[0].dial.width;
        app.resized(1400, 1000);
        let large = compute(&app).faces[0].dial.width;
        assert!(large > small, "{large} is no larger than {small}");
    }

    #[test]
    fn a_short_window_gives_the_panel_back_rather_than_losing_the_face() {
        let mut app = fixture::app("layout-short");
        app.resized(560, 420);
        let layout = compute(&app);
        let laps = layout.laps().expect("the lap list");
        assert!(laps.area.height >= theme::TAIL_MINIMUM);
        assert!(laps.area.height < theme::TAIL_MAXIMUM);
        let face = layout.faces[0];
        assert!(!face.dial.is_empty());
        assert!(face.dial.bottom() <= face.cell.bottom() + theme::dial_margin());
    }

    #[test]
    fn the_name_the_digits_and_the_lines_under_them_stack_inside_the_ring() {
        let mut app = fixture::app("layout-face");
        app.tab = Tab::Countdown;
        let face = compute(&app).faces[0];
        assert_eq!(face.clock.y, face.title.bottom());
        assert_eq!(face.note.y, face.clock.bottom());
        assert_eq!(face.detail.y, face.note.bottom());
        assert!(
            (face.title.width - face.detail.width).abs() <= 2,
            "the top and the bottom of the stack are the same distance from the middle"
        );
        assert!(
            face.note.width > face.detail.width,
            "and the line nearer the middle has more room across"
        );
        assert!(face.clock.width > 0 && face.title.width > 0 && face.detail.width > 0);
        let inner = f64::from(face.ring.width) / 2.0 - f64::from(theme::dial_thickness());
        let centre_x = f64::from(face.ring.x) + f64::from(face.ring.width) / 2.0;
        let centre_y = f64::from(face.ring.y) + f64::from(face.ring.height) / 2.0;
        for line in [face.title, face.clock, face.note, face.detail] {
            for (x, y) in [
                (line.x, line.y),
                (line.right(), line.y),
                (line.x, line.bottom()),
                (line.right(), line.bottom()),
            ] {
                let distance = (f64::from(x) - centre_x).hypot(f64::from(y) - centre_y);
                assert!(
                    distance < inner,
                    "a corner of {line:?} is {distance} from the middle, on the ring"
                );
            }
        }
    }

    #[test]
    fn the_stopwatchs_face_has_no_name_and_no_second_line() {
        let app = fixture::app("layout-stopwatch-face");
        let face = compute(&app).faces[0];
        assert!(face.title.is_empty());
        assert!(face.detail.is_empty());
        assert!(!face.note.is_empty());
        assert_eq!(face.note.y, face.clock.bottom());
        let above = face.clock.y - face.dial.y;
        let below = face.dial.bottom() - face.note.bottom();
        assert!(
            (above - below).abs() <= 1,
            "the digits and their line are centred: {above} above, {below} below"
        );
    }

    #[test]
    fn each_tab_puts_its_own_thing_in_the_panel_at_the_bottom() {
        let mut app = fixture::app("layout-tabs");
        assert!(compute(&app).laps().is_some());
        app.tab = Tab::Countdown;
        let layout = compute(&app);
        assert!(layout.laps().is_none());
        let setter = layout.setter().expect("the countdown's settings");
        let chips: Vec<Rect> = (0..crate::app::PRESETS.len())
            .map(|index| setter.chip(index))
            .collect();
        assert!(chips.iter().all(|chip| !chip.is_empty()));
        assert!(setter.field().width > 0);
        assert!(setter.name_field().width > 0);
        assert!(
            setter.name_field().right() <= setter.field().x,
            "the name is typed to the left of the length"
        );
        assert!(
            chips.windows(2).all(|pair| pair[0].y <= pair[1].y),
            "the chips run left to right and then down"
        );
        assert_eq!(layout.faces.len(), 1);
        let face = layout.faces[0];
        assert!(!face.remove.is_empty(), "even a lone countdown can go");
        assert_eq!(face.remove.intersect(face.card), face.remove);
        assert_eq!(face.dial.intersect(face.card), face.dial);
        assert_eq!(face.card.intersect(face.cell), face.card);
        assert!(
            face.remove.right() < face.card.right() && face.remove.y > face.card.y,
            "in the corner of its card"
        );
    }

    #[test]
    fn a_grid_gives_every_face_the_largest_cell_it_can_and_centres_a_short_last_row() {
        let area = Rect::new(0, 0, 800, 400);
        assert_eq!(grid(1, area), vec![area]);
        let two = grid(2, area);
        assert_eq!(two[0], Rect::new(0, 0, 400, 400), "side by side");
        assert_eq!(two[1], Rect::new(400, 0, 400, 400));
        let four = grid(4, area);
        assert_eq!(four.len(), 4);
        assert_eq!(
            four[3],
            Rect::new(400, 200, 400, 200),
            "four fill two rows of two, not three and one"
        );
        let three = grid(3, area);
        assert_eq!(
            three[0].width, 266,
            "three across, since that leaves the largest dial"
        );
        assert_eq!(three[0].y, three[2].y);
        let five = grid(5, area);
        assert_eq!(five[0].y, five[2].y, "three on the first row");
        assert_eq!(five[3].y, five[4].y, "two on the second");
        assert_eq!(
            five[3].x,
            (800 - 2 * five[3].width) / 2,
            "which stand in the middle"
        );
        for cells in [&two, &three, &four, &five] {
            for (index, a) in cells.iter().enumerate() {
                for b in &cells[index + 1..] {
                    assert!(a.intersect(*b).is_empty(), "{a:?} and {b:?} overlap");
                }
            }
        }
    }

    #[test]
    fn every_countdown_has_a_face_of_its_own_and_they_share_the_room() {
        let mut app = fixture::app("layout-tiles");
        app.tab = Tab::Countdown;
        let alone = compute(&app).faces[0];
        app.add_countdown();
        app.focus = None;
        let two = compute(&app);
        assert_eq!(two.faces.len(), 2);
        assert_eq!(two.faces[0].index, 0);
        assert_eq!(two.faces[1].index, 1);
        assert_eq!(two.faces[0].cell.y, two.faces[1].cell.y, "side by side");
        assert!(two.faces[0].cell.right() <= two.faces[1].cell.x);
        assert!(
            two.faces[0].dial.width > alone.dial.width / 2,
            "two side by side in a wide window are each nearly as large as one alone"
        );
        app.add_countdown();
        app.add_countdown();
        app.focus = None;
        let four = compute(&app);
        assert_eq!(four.faces.len(), 4);
        assert_eq!(four.faces[0].cell.y, four.faces[1].cell.y);
        assert_eq!(four.faces[2].cell.y, four.faces[3].cell.y);
        assert!(
            four.faces[2].cell.y > four.faces[0].cell.y,
            "two rows of two"
        );
        assert!(four.faces[0].dial.width < alone.dial.width);
        assert!(four.faces[0].dial.width < two.faces[0].dial.width);
        for face in &two.faces {
            assert_eq!(face.dial.intersect(face.cell), face.dial, "inside its cell");
            assert!(face.title.width > 0, "and still named");
            assert!(face.detail.width > 0, "with room for its start and end");
            assert!(!face.remove.is_empty());
        }
        assert_eq!(
            two.face_at(
                f64::from(two.faces[1].cell.x) + 2.0,
                f64::from(two.faces[1].cell.y) + 2.0
            )
            .map(|face| face.index),
            Some(1)
        );

        for _ in 0..100 {
            app.add_countdown();
        }
        let full = compute(&app);
        assert!(full.faces.len() < app.session.countdowns.len());
        for face in &full.faces {
            assert_eq!(face.dial.intersect(face.cell), face.dial);

            assert!(face.clock.width > 0, "the digits always stand");
            assert!(
                face.title.width >= theme::LINE_MINIMUM || face.title.is_empty(),
                "a line is either worth drawing or left out"
            );
        }
        for (index, a) in full.faces.iter().enumerate() {
            for b in &full.faces[index + 1..] {
                assert!(a.cell.intersect(b.cell).is_empty());
            }
        }
    }

    #[test]
    fn what_moves_on_a_tick_is_the_box_round_every_dial() {
        let mut app = fixture::app("layout-dials");
        assert_eq!(compute(&app).dials(), compute(&app).faces[0].dial);
        app.tab = Tab::Countdown;
        app.add_countdown();
        app.add_countdown();
        app.focus = None;
        let layout = compute(&app);
        let dials = layout.dials();
        for face in &layout.faces {
            assert_eq!(face.dial.intersect(dials), face.dial, "{:?}", face.dial);
        }
        assert!(
            dials.width > layout.faces[0].dial.width,
            "wider than any one"
        );
    }

    #[test]
    fn the_newest_lap_is_the_one_at_the_top_of_the_list() {
        let app = fixture::lapped("layout-laps", 4);
        let laps = compute(&app).laps().expect("a list").clone();
        let table = &laps.table;
        assert_eq!(table.drawn(), 0..4, "every lap is in sight");
        assert_eq!(laps.number_of(0), 4);
        assert_eq!(laps.number_of(1), 3);
        assert_eq!(table.row(0).y, table.body.y, "the newest on top");
        assert_eq!(laps.row_of(4), table.row(0));
        assert!(!table.bar.is_shown(), "four laps fit without a scrollbar");
        assert_eq!(table.row_height, theme::lap_row_height());
        assert_eq!(
            table.headings[super::NUMBER_COLUMN].width,
            theme::lap_number_width(),
            "the lap's name keeps its width"
        );
        assert!(
            (table.headings[super::SPLIT_COLUMN].width - table.headings[super::TOTAL_COLUMN].width)
                .abs()
                <= 1,
            "and the two lengths of time share the rest"
        );
        assert_eq!(
            table.area,
            laps.area.inset_xy(theme::role_padding(), 0),
            "standing in its panel, clear of the panel's edges"
        );
    }

    #[test]
    fn a_list_longer_than_its_room_gets_a_thumb_that_rides_where_it_is() {
        let mut app = fixture::lapped("layout-scroll", 60);
        let top = compute(&app).laps().expect("a list").table.bar;
        assert!(top.is_shown());
        assert_eq!(top.thumb.y, top.track.y, "at the top to start with");
        assert!(top.thumb.height >= seeddesk_app_widgets::scrollbar::MINIMUM_THUMB);

        app.scroll = ScrollView::at(40);
        let down = compute(&app).laps().expect("a list").clone();
        assert!(down.table.bar.thumb.y > top.thumb.y);
        assert!(down.table.bar.thumb.bottom() <= down.table.bar.track.bottom());
        assert_eq!(down.table.first, 40);
        assert_eq!(down.number_of(down.table.drawn().start), 60 - 40);
    }

    #[test]
    fn an_empty_list_keeps_the_room_its_rows_would_have_for_its_one_line() {
        let app = fixture::app("layout-no-laps");
        let laps = compute(&app).laps().expect("a list").clone();
        assert_eq!(laps.table.count, 0);
        assert!(!laps.table.bar.is_shown());
        assert_eq!(laps.empty, laps.table.body);
        assert_eq!(laps.empty.bottom(), laps.area.bottom());
    }

    #[test]
    fn the_stopwatchs_ring_goes_round_once_a_minute() {
        let mut app = fixture::app("layout-sweep");
        app.session.stopwatch.start(0);
        app.now = 15 * SECOND;
        let face = compute(&app).faces[0];
        assert!((sweep_of(&app, &face) - 0.25).abs() < 1e-9);
        app.now = 75 * SECOND;
        assert!(
            (sweep_of(&app, &face) - 0.25).abs() < 1e-9,
            "a minute and a quarter is a quarter of the way round again"
        );
        assert!((lap_turn(30 * SECOND) - 0.5).abs() < 1e-9);
        assert!((lap_turn(MINUTE) - 0.0).abs() < 1e-9);
    }

    #[test]
    fn each_countdowns_ring_is_its_own() {
        let mut app = fixture::app("layout-sweeps");
        app.tab = Tab::Countdown;
        app.now = 0;
        app.run_countdown(MINUTE);
        app.add_countdown();
        app.run_countdown(4 * MINUTE);
        app.now = 30_000;
        let layout = compute(&app);
        assert!((sweep_of(&app, &layout.faces[0]) - 0.5).abs() < 1e-9);
        assert!((sweep_of(&app, &layout.faces[1]) - 0.125).abs() < 1e-9);
    }
}

#[cfg(test)]
mod divider {
    use seeddesk_app_widgets::keys::Key;
    use seeddesk_app_widgets::split_pane::Memory;
    use seeddesk_app_window::shell::{PointerEventKind, BTN_LEFT};

    use super::compute;
    use crate::app::{App, Tab};
    use crate::fixture;
    use crate::theme;

    fn press(time: u32) -> PointerEventKind {
        PointerEventKind::Press {
            time,
            button: BTN_LEFT,
            serial: 1,
        }
    }

    fn motion() -> PointerEventKind {
        PointerEventKind::Motion { time: 0 }
    }

    fn release() -> PointerEventKind {
        PointerEventKind::Release {
            time: 0,
            button: BTN_LEFT,
            serial: 2,
        }
    }

    #[track_caller]
    fn drag(app: &mut App, from: (f64, f64), to: (f64, f64), time: u32) {
        assert!(app.divider_pointer(from, &press(time)).taken, "the grip");
        assert!(app.divider_pointer(to, &motion()).taken);
        assert!(app.divider_pointer(to, &release()).taken);
    }

    #[track_caller]
    fn grip(app: &App) -> (f64, f64) {
        compute(app)
            .split
            .expect("the stopwatch's divider")
            .grip
            .middle()
    }

    #[test]
    fn the_laps_list_is_as_tall_as_its_divider_says() {
        let mut app = fixture::lapped("divider-laps", 30);
        let before = compute(&app);
        let split = before.split.expect("the stopwatch's divider");
        let laps = before.laps().expect("the lap list").area;
        assert_eq!(laps, split.second);
        assert_eq!(split.divider.bottom(), laps.y);
        assert!(before.controls[0].area.bottom() <= split.divider.y);

        let (x, y) = grip(&app);
        drag(&mut app, (x, y), (x, y - 50.0), 0);
        let after = compute(&app);
        assert_eq!(
            after.laps().expect("the lap list").area.height,
            laps.height + 50
        );
        assert!(
            after.faces[0].dial.width < before.faces[0].dial.width,
            "the face gives the room"
        );

        let (x, y) = grip(&app);
        drag(&mut app, (x, y), (x, -5000.0), 1000);
        assert_eq!(
            compute(&app).faces[0].cell.height,
            theme::FACE_MINIMUM,
            "the face keeps its least above the buttons"
        );
        let (x, y) = grip(&app);
        drag(&mut app, (x, y), (x, 5000.0), 2000);
        assert_eq!(
            compute(&app).laps().expect("the lap list").area.height,
            theme::TAIL_MINIMUM,
            "and the list keeps its own"
        );
    }

    #[test]
    fn the_countdowns_settings_have_no_divider() {
        let mut app = fixture::app("divider-countdown");
        app.tab = Tab::Countdown;
        let layout = compute(&app);
        assert!(layout.split.is_none());
        let setter = layout.setter().expect("the countdown's settings").area;
        let edge = (f64::from(setter.centre_x()), f64::from(setter.y));
        assert!(!app.divider_pointer(edge, &press(0)).taken);
        assert!(!app.divider_key(Key::F8, false));
        assert!(!app.laps_split.has_keys());
    }

    /// Also guards that growing the laps list clamps scroll offset so it is not left past the end,
    /// and Escape restores the prior divider position.
    #[test]
    fn f8_hands_the_divider_the_keys_and_the_arrows_move_it() {
        let mut app = fixture::lapped("divider-keys", 40);
        assert!(!app.divider_key(Key::Up, false), "it has no keys yet");
        assert!(app.divider_key(Key::F8, false));
        assert!(app.laps_split.has_keys());
        let before = compute(&app).laps().expect("the lap list").area.height;
        assert!(app.divider_key(Key::Up, false), "up makes the list taller");
        assert!(compute(&app).laps().expect("the lap list").area.height > before);

        app.scroll_by(1000);
        assert!(app.divider_key(Key::Home, false), "as tall as it goes");
        let laps = compute(&app).laps().expect("the lap list").clone();
        assert_eq!(
            app.scroll.offset(),
            40 - laps.table.visible,
            "a taller list is never scrolled past its end"
        );

        assert!(app.divider_key(Key::Escape, false));
        assert!(!app.laps_split.has_keys());
        assert_eq!(app.laps_split.chosen(), None, "back where it was");
    }

    #[test]
    fn a_press_on_the_divider_while_the_alarm_sounds_only_silences_it() {
        let mut app = fixture::lapped("divider-alarm", 3);
        crate::fixture::ring(&mut app);
        let at = grip(&app);
        assert!(!app.divider_pointer(at, &press(0)).taken);
        assert!(!app.laps_split.is_held());
        assert!(!app.divider_key(Key::F8, false));
        app.pointer_moved(at.0, at.1);
        assert!(app.press());
        assert!(!crate::fixture::ringing(&mut app));
    }

    #[test]
    fn the_divider_opens_where_it_was_left() {
        let memory =
            Memory::at(crate::store::scratch_directory("divider-memory-panes").join("panes.json"));
        let mut app = fixture::app("divider-memory");
        app.laps_split = app.laps_split.clone().remembered_in(&memory);
        let (x, y) = grip(&app);
        drag(&mut app, (x, y), (x, y - 40.0), 0);
        let left = compute(&app).laps().expect("the lap list").area.height;
        assert_eq!(memory.recall("laps"), Some(left));

        let mut again = fixture::app("divider-memory-again");
        again.laps_split = again.laps_split.clone().remembered_in(&memory);
        assert_eq!(
            compute(&again).laps().expect("the lap list").area.height,
            left
        );
    }
}
