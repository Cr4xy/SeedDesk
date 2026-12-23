//! Single source of truth for window geometry, shared by [`crate::pages::bluetooth::paint`],
//! [`Layout::target`], and [`crate::pages::bluetooth::inspect`] so controls cannot be drawn in one
//! box and hit-tested in another.

use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::scroll_view::Extent;
use seeddesk_app_widgets::scrollbar::Scrollbar;
use seeddesk_app_widgets::status_line::Style;
use seeddesk_app_widgets::switch;

use crate::pages::bluetooth::app::{App, Row, Target};
use crate::pages::bluetooth::geom::Rect;
use crate::pages::bluetooth::model::State;
use crate::pages::bluetooth::theme;
use crate::pages::bluetooth::widget::WidgetSource;

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeadingLayout {
    pub state: State,
    pub area: Rect,
    pub label: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceRowLayout {
    /// Which of the devices on the window this row is.
    pub at: usize,
    /// The whole row, which is what a press lands in.
    pub area: Rect,
    /// The dot that says how this device is standing.
    pub mark: Rect,
    pub name: Rect,
    pub detail: Rect,
    pub state: Rect,
    pub battery: Rect,
    pub signal: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListLayout {
    pub area: Rect,
    /// Where the rows are drawn, and the only part of them a press reaches.
    pub rows_area: Rect,
    /// Only the headings that are really on the window.
    pub headings: Vec<HeadingLayout>,
    /// Only the devices that are really on the window.
    pub rows: Vec<DeviceRowLayout>,
    /// What is said instead of rows when there are none to say.
    pub note: Rect,
    /// The scrollbar down the list's right-hand side, with nothing to draw or
    /// hold while every row fits.
    pub bar: Scrollbar,
    /// How tall every row together is and how much of it the list shows, in
    /// the pixels it scrolls by.
    pub extent: Extent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderLayout {
    pub files: Rect,
    pub area: Rect,
    pub title: Rect,
    pub adapter: Rect,
    pub power: Rect,
    pub power_busy: Rect,
    /// The button that moves to the next radio, on a machine with more than
    /// one. Empty on every other machine.
    pub next_adapter: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolbarLayout {
    pub area: Rect,
    pub search: Rect,
    /// Where the mark that turns while something is happening is drawn. It
    /// keeps its room whether or not anything is, so nothing on the strip
    /// moves when a search starts.
    pub working: Rect,
    pub filter: Rect,
    /// Where the text inside the filter is drawn, and where a caret placed by
    /// the pointer is measured against.
    pub filter_text: Rect,
    /// The whole line the box to tick sits on, which is what a press lands in.
    pub unnamed: Rect,
    pub unnamed_mark: Rect,
    pub unnamed_label: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionsLayout {
    pub area: Rect,
    pub connect: Rect,
    pub connect_busy: Rect,
    pub remember: Rect,
    pub forget: Rect,
    /// The whole line the box to tick sits on.
    pub trust: Rect,
    pub trust_mark: Rect,
    pub trust_label: Rect,
    pub trust_busy: Rect,
    /// What the buttons are about, said at the end of the strip.
    pub about: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub window: Rect,
    pub header: HeaderLayout,
    pub toolbar: ToolbarLayout,
    pub list: ListLayout,
    pub actions: ActionsLayout,
    pub status: Rect,
}

impl Layout {
    /// Fixed interactive controls in hit-test order, shared with inventory probing.
    pub(super) fn controls(&self) -> [(Target, Rect); 10] {
        [
            (Target::Files, self.header.files),
            (Target::Power, self.header.power),
            (Target::Adapter, self.header.next_adapter),
            (Target::Search, self.toolbar.search),
            (Target::Filter, self.toolbar.filter),
            (Target::Unnamed, self.toolbar.unnamed),
            (Target::Connect, self.actions.connect),
            (Target::Remember, self.actions.remember),
            (Target::Forget, self.actions.forget),
            (Target::Trust, self.actions.trust),
        ]
    }

    /// What is drawn at one point, if it is something that can be pressed.
    #[must_use]
    pub fn target(&self, x: f64, y: f64) -> Option<Target> {
        if self.list.rows_area.holds(x, y) {
            return self
                .list
                .rows
                .iter()
                .find(|row| row.area.holds(x, y))
                .map(|row| Target::Row(row.at));
        }
        self.controls()
            .into_iter()
            .find_map(|(target, area)| area.holds(x, y).then_some(target))
    }
}

/// Cursor splitting horizontal slices off a strip without re-threading `rest`.
struct Strip(Rect);
impl Strip {
    fn left(&mut self, width: i32) -> Rect {
        let (part, rest) = self.0.split_left(width);
        self.0 = rest;
        part
    }
    fn right(&mut self, width: i32) -> Rect {
        let (rest, part) = self.0.split_right(width);
        self.0 = rest;
        part
    }
    fn gap_left(&mut self, gap: i32) {
        self.left(gap);
    }
    fn gap_right(&mut self, gap: i32) {
        self.right(gap);
    }
}

#[must_use]
pub fn compute(app: &App) -> Layout {
    let window = Rect::new(0, 0, app.width, app.height);
    let (header_area, rest) = window.split_top(theme::header_height());
    let (toolbar_area, rest) = rest.split_top(theme::toolbar_height());
    let (rest, status) = rest.split_bottom(Style::document().height);
    let (rest, actions_area) = rest.split_bottom(theme::actions_height());
    let body = rest.inset(theme::role_padding());

    Layout {
        window,
        header: header(app, header_area),
        toolbar: toolbar(toolbar_area),
        list: list(app, body),
        actions: actions(actions_area),
        status,
    }
}

fn header(app: &App, area: Rect) -> HeaderLayout {
    let label_size = seeddesk_app_widgets::controls::ButtonStyle::standard(
        seeddesk_app_widgets::controls::Look::Plain,
    )
    .label_size;
    let mut s = Strip(area.inset_xy(theme::role_padding(), 0));
    let power = s.right(switch::width(
        &app.text,
        crate::service_locale::text(crate::pages::bluetooth::paint::POWER),
        theme::button_height(),
    ));
    s.gap_right(theme::role_gap() / 2);
    let power_busy = s.right(theme::spinner_size());
    let next_adapter = if app.can_change_adapter() {
        s.gap_right(theme::role_gap());
        let label_width = app
            .text
            .measure(&super::paint::next_adapter_label(app), label_size)
            + theme::role_gap() * 2;
        let next = s.right(theme::adapter_width().max(label_width));
        if next.is_empty() {
            Rect::EMPTY
        } else {
            centred_button(next, theme::button_height())
        }
    } else {
        Rect::EMPTY
    };
    s.gap_right(theme::role_gap());
    let files =
        s.right(app.text.measure(super::exchange::label(), label_size) + theme::role_gap() * 4);
    s.gap_right(theme::role_gap());
    // The title and which radio it is about share the left of the strip, one
    // line above the other, so a machine with two radios never has to be
    // guessed at.
    let (title, adapter) = s.0.split_top(s.0.height / 2);
    HeaderLayout {
        files: centred_button(files, theme::button_height()),
        area,
        title,
        adapter,
        power: centred_button(power, theme::button_height()),
        power_busy: busy_mark(power_busy),
        next_adapter,
    }
}

fn toolbar(area: Rect) -> ToolbarLayout {
    let mut s = Strip(area.inset_xy(theme::role_padding(), 0));
    let search = s.left(theme::search_width());
    s.gap_left(theme::role_gap());
    let working = s.left(theme::spinner_size());
    s.gap_left(theme::role_gap());
    let filter = centred_button(s.left(theme::filter_width()), theme::field_height());
    s.gap_left(theme::role_gap());
    let (unnamed, unnamed_mark, unnamed_label) = tick_box(s.0, i32::MAX);
    ToolbarLayout {
        area,
        search: centred_button(search, theme::button_height()),
        working: Rect::centred_in(working, theme::spinner_size(), theme::spinner_size()),
        filter,
        filter_text: filter.inset_xy(theme::role_field_padding(), 0),
        unnamed,
        unnamed_mark,
        unnamed_label,
    }
}

fn actions(area: Rect) -> ActionsLayout {
    let mut s = Strip(area.inset_xy(theme::role_padding(), 0));
    let connect = s.left(theme::action_width());
    s.gap_left(theme::role_gap() / 2);
    let connect_busy = s.left(theme::spinner_size());
    s.gap_left(theme::role_gap() / 2);
    let remember = s.left(theme::action_width());
    s.gap_left(theme::role_gap());
    let forget = s.left(theme::forget_width());
    s.gap_left(theme::role_gap() * 2);
    // The words beside this one are capped so that what the buttons are about
    // still has room to be said at the end of the strip.
    let (trust, trust_mark, trust_label) = tick_box(s.0, TRUST_LABEL_WIDTH);
    let (busy, _) =
        right_of(s.0, trust_label.right(), theme::role_gap() / 2).split_left(theme::spinner_size());
    let about = right_of(s.0, busy.right(), theme::role_gap());
    ActionsLayout {
        area,
        connect: centred_button(connect, theme::button_height()),
        connect_busy: busy_mark(connect_busy),
        remember: centred_button(remember, theme::button_height()),
        forget: centred_button(forget, theme::button_height()),
        trust,
        trust_mark,
        trust_label,
        trust_busy: busy_mark(busy),
        about,
    }
}

const TRUST_LABEL_WIDTH: i32 = 168;

/// Returns `(whole_line, mark, label)`. Pressing the label counts as pressing the box, and the mark
/// clamps to `area.width` so squeezed windows never overflow their edge.
fn tick_box(area: Rect, most_label: i32) -> (Rect, Rect, Rect) {
    let size = area.width.clamp(0, theme::check_size());
    let mark = Rect::new(area.x, area.centre_y() - size / 2, size, size);
    let room = right_of(area, mark.right(), theme::role_gap() / 2);
    let label = Rect::new(
        room.x,
        area.y,
        room.width.min(most_label.max(0)),
        area.height,
    );
    let line = Rect::new(mark.x, mark.y, label.right() - mark.x, mark.height);
    (line, mark, label)
}

/// Returns the room right of `from + gap` inside `area`, clamping `x` to `area.right()` so squeezed
/// windows leave an empty box at the strip edge instead of outside the window.
fn right_of(area: Rect, from: i32, gap: i32) -> Rect {
    let x = (from + gap).min(area.right());
    Rect::new(x, area.y, (area.right() - x).max(0), area.height)
}

fn list(app: &App, area: Rect) -> ListLayout {
    let rows = app.rows();
    let content_height = rows.iter().map(|row| row.height()).sum::<i32>();
    let inner = area.inset(1);
    // Keep the gutter even when no scrollbar is needed, so a device found by
    // a search never moves what the rows show sideways.
    let (rows_area, track) = inner.split_right(theme::role_scrollbar_width());

    let mut headings = Vec::new();
    let mut placed = Vec::new();
    let extent = Extent::pixels(content_height, rows_area.height);
    let mut top = -i32::try_from(app.scroll.within(extent)).unwrap_or(0);
    for row in rows {
        let height = row.height();
        let box_ = Rect::new(rows_area.x, rows_area.y + top, rows_area.width, height);
        top += height;
        // Only what is really on the window is placed. A press cannot land on
        // a row that was scrolled past, and an inspection must not report one
        // either.
        if box_.bottom() <= rows_area.y || box_.y >= rows_area.bottom() {
            continue;
        }
        match row {
            Row::Heading(state) => headings.push(HeadingLayout {
                state,
                area: box_,
                label: box_.inset_xy(theme::role_gap(), 0),
            }),
            Row::Device(at) => placed.push(device_row(at, box_)),
        }
    }

    let bar = app.scroll.bar(track, extent);

    ListLayout {
        area,
        rows_area,
        headings,
        rows: placed,
        note: Rect::new(
            inner.x,
            inner.y + inner.height / 3,
            inner.width,
            theme::row_height(),
        ),
        bar,
        extent,
    }
}

fn device_row(at: usize, area: Rect) -> DeviceRowLayout {
    let mut s = Strip(area.inset_xy(theme::role_gap(), 6));
    let mark_column = s.left(theme::mark_column());
    let signal = s.right(theme::signal_width());
    s.gap_right(theme::role_gap());
    let state = s.right(theme::state_width());
    let battery = s.right(theme::battery_width());
    let (name, detail) = s.0.split_top(s.0.height / 2 + 2);
    DeviceRowLayout {
        at,
        area,
        mark: Rect::centred_in(mark_column, theme::mark_size(), theme::mark_size()),
        name,
        detail,
        state,
        battery,
        signal: Rect::centred_in(signal, theme::signal_width(), theme::signal_height()),
    }
}

fn busy_mark(area: Rect) -> Rect {
    let size = theme::spinner_size()
        .min(area.width)
        .min(area.height)
        .max(0);
    Rect::centred_in(area, size, size)
}

fn centred_button(area: Rect, height: i32) -> Rect {
    Rect::new(
        area.x,
        area.centre_y() - height / 2,
        area.width.max(0),
        height,
    )
}

#[cfg(test)]
mod tests {
    use super::{compute, Layout, Style};
    use crate::pages::bluetooth::app::Target;
    use crate::pages::bluetooth::geom::Rect;
    use crate::pages::bluetooth::{fixture, theme};
    use seeddesk_app_widgets::scroll_view::ScrollView;
    use seeddesk_settings_ui::test_support::rect_centre;

    fn hit(layout: &Layout, area: Rect) -> Option<Target> {
        let (x, y) = rect_centre(area);
        layout.target(x, y)
    }

    #[test]
    fn every_strip_takes_its_own_height_and_the_list_takes_the_rest() {
        let layout = compute(&fixture::app());
        assert_eq!(layout.window, Rect::new(0, 0, 900, 600));
        assert_eq!(layout.header.area.height, theme::header_height());
        assert_eq!(layout.toolbar.area.height, theme::toolbar_height());
        assert_eq!(layout.actions.area.height, theme::actions_height());
        assert_eq!(layout.status.height, Style::document().height);
        assert_eq!(layout.status.bottom(), layout.window.bottom());
        assert_eq!(
            layout.list.area.bottom() + theme::role_padding(),
            layout.actions.area.y
        );
    }

    #[test]
    fn every_control_is_found_where_it_is_drawn() {
        let layout = compute(&fixture::app());
        for (area, expected) in [
            (layout.header.power, Some(Target::Power)),
            (layout.toolbar.search, Some(Target::Search)),
            (layout.toolbar.filter, Some(Target::Filter)),
            (layout.toolbar.unnamed, Some(Target::Unnamed)),
            (layout.actions.connect, Some(Target::Connect)),
            (layout.actions.remember, Some(Target::Remember)),
            (layout.actions.forget, Some(Target::Forget)),
            (layout.actions.trust, Some(Target::Trust)),
            (layout.list.rows[0].area, Some(Target::Row(0))),
            (layout.list.headings[0].area, None),
        ] {
            assert_eq!(hit(&layout, area), expected);
        }
        assert_eq!(layout.target(-1.0, -1.0), None);
    }

    #[test]
    fn devices_a_search_finds_move_nothing_on_a_row_sideways() {
        let few = compute(&fixture::app()).list;
        let many = compute(&fixture::crowded(60)).list;
        assert!(!few.bar.is_shown() && many.bar.is_shown());
        assert_eq!(few.rows_area, many.rows_area);
        assert_eq!(few.rows[0].area.width, many.rows[0].area.width);
        assert_eq!(few.rows[0].signal.x, many.rows[0].signal.x);
    }

    #[test]
    fn the_words_beside_a_box_to_tick_press_the_box() {
        let layout = compute(&fixture::app());
        assert_eq!(
            hit(&layout, layout.toolbar.unnamed_label),
            Some(Target::Unnamed)
        );
        assert_eq!(
            hit(&layout, layout.actions.trust_label),
            Some(Target::Trust)
        );
    }

    #[test]
    fn a_machine_with_one_radio_draws_no_way_to_change_which() {
        let mut app = fixture::app();
        assert!(compute(&app).header.next_adapter.is_empty());
        fixture::add_second_adapter(&mut app, "");
        let layout = compute(&app);
        assert!(!layout.header.next_adapter.is_empty());
        assert_eq!(
            hit(&layout, layout.header.next_adapter),
            Some(Target::Adapter)
        );
        assert!(
            layout.header.next_adapter.right() < layout.header.power.x,
            "the radio button sits before the switch it belongs to"
        );
    }

    #[test]
    fn only_the_rows_really_on_the_window_are_placed() {
        let mut app = fixture::crowded(40);
        let all = compute(&app).list.rows.len();
        assert!(all < 40, "a 600-pixel window cannot show forty rows");
        app.scroll = ScrollView::at(usize::try_from(20 * theme::row_height()).unwrap());
        let layout = compute(&app);
        assert!(layout.list.rows.iter().all(|row| row.at > 0));
        for row in &layout.list.rows {
            assert!(row.area.bottom() > layout.list.rows_area.y);
            assert!(row.area.y < layout.list.rows_area.bottom());
        }
    }

    #[test]
    fn the_scrollbar_appears_only_when_there_is_more_than_fits() {
        let app = fixture::app();
        let layout = compute(&app);
        assert!(!layout.list.bar.is_shown());
        assert!(layout.list.bar.thumb.is_empty());

        let app = fixture::crowded(40);
        let layout = compute(&app);
        assert!(!layout.list.bar.track.is_empty());
        assert!(!layout.list.bar.thumb.is_empty());
        assert!(layout.list.bar.thumb.height <= layout.list.bar.track.height);
        assert_eq!(layout.list.rows_area.right(), layout.list.bar.track.x);
    }

    #[test]
    fn the_smallest_window_still_holds_every_strip() {
        let needed_across = theme::role_padding() * 2
            + theme::action_width() * 2
            + theme::forget_width()
            + theme::role_gap() * 5
            + theme::check_size()
            + theme::spinner_size() * 2;
        let toolbar_across = theme::role_padding() * 2
            + theme::search_width()
            + theme::spinner_size()
            + theme::filter_width()
            + theme::role_gap() * 3
            + theme::check_size();
        assert!(theme::MINIMUM_WIDTH as i32 >= needed_across.max(toolbar_across));

        let needed_down = theme::header_height()
            + theme::toolbar_height()
            + theme::actions_height()
            + Style::document().height
            + theme::role_padding() * 2
            + theme::section_height()
            + theme::row_height();
        assert!(theme::MINIMUM_HEIGHT as i32 >= needed_down);

        let mut app = fixture::app();
        app.resized(theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
        let layout = compute(&app);
        assert!(!layout.list.rows.is_empty(), "one device still fits");
        assert!(layout.actions.forget.width > 0);
        assert!(layout.actions.trust.width > 0);
    }

    #[test]
    fn nothing_is_laid_out_beyond_the_window() {
        let mut app = fixture::app();
        // The last two are below the minimum this window asks for, which is a
        // request rather than a promise: a compositor may still hand it less.
        for (width, height) in [(700, 400), (900, 600), (1600, 1200), (320, 200), (240, 160)] {
            app.resized(width, height);
            let layout = compute(&app);
            let window = layout.window;
            for area in [
                layout.header.power,
                layout.toolbar.search,
                layout.toolbar.filter,
                layout.actions.connect,
                layout.actions.forget,
                layout.status,
                layout.list.area,
                layout.toolbar.unnamed,
                layout.toolbar.unnamed_mark,
                layout.toolbar.unnamed_label,
                layout.actions.trust,
                layout.actions.trust_mark,
                layout.actions.trust_label,
                layout.actions.trust_busy,
                layout.actions.connect_busy,
                layout.header.power_busy,
                layout.actions.about,
            ] {
                assert!(area.x >= 0 && area.y >= 0, "{area:?} at {width}x{height}");
                assert!(area.right() <= window.right(), "{area:?}");
                assert!(area.bottom() <= window.bottom(), "{area:?}");
            }
        }
    }
}
