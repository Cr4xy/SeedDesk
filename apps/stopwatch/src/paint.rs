//! All boxes come from crate::layout so hit-testing, Point at..., and drawing share exact
//! coordinates.
//! The WidgetSource consts here ensure Point at... blames the drawing function rather than the
//! layout module.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::looks;
use seeddesk_app_drawing::text::Align;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::regional;
use seeddesk_app_widgets::controls::{self, ButtonStyle, Look};
use seeddesk_app_widgets::reorder;
use seeddesk_app_widgets::split_pane::SplitStyle;
use seeddesk_app_widgets::status_line::{self, Line, StatusLine, Style};
use seeddesk_app_widgets::table::{self, CellAt, Part, Pointer, RowLook};
use seeddesk_app_widgets::tabs::{self as strip, Accent, TabStyle};
use seeddesk_ui::appearance::skin;
use seeddesk_ui::ButtonState;

use crate::app::{self, App, Tab, Target};
use crate::art;
use crate::format;
use crate::geom::Rect;
use crate::layout::{self, Face, Laps, Layout, Tabs, Tail};
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;

pub const WINDOW_DRAW: WidgetSource = widget_source!(Draw);

/// Where the strip across the top is drawn: the shared tab strip, its mark in
/// the colour of what is showing, and the chime button at its end.
pub const TABS_DRAW: WidgetSource = widget_source!(Draw);

/// WidgetSource for a face tile: active, hovered, or dragged cell ground, swap-target border, and
/// corner close button.
pub const TILE_DRAW: WidgetSource = widget_source!(Draw);

/// WidgetSource for a face's dial ring: track, outer tick marks, progress arc, and lap marks.
pub const DIAL_DRAW: WidgetSource = widget_source!(Draw);

/// Where the big digits are drawn, and the name above them.
pub const FACE_DRAW: WidgetSource = widget_source!(Draw);

/// Where the two lines under the digits are drawn.
pub const NOTE_DRAW: WidgetSource = widget_source!(Draw);

/// Where each of the buttons under the faces is drawn: its face, its edge, and
/// its label.
pub const CONTROL_DRAW: WidgetSource = widget_source!(Draw);

/// WidgetSource for the lap panel, empty placeholder, and row text; the shared table widget draws
/// all surrounding chrome.
pub const LAPS_DRAW: WidgetSource = widget_source!(Draw);

pub fn frame(canvas: &mut Canvas, app: &App) {
    let layout = layout::compute(app);
    let hovered = app.hovered();
    canvas.clear(theme::role_background());
    tabs(canvas, app, &layout.tabs, hovered);
    canvas.clipped(layout.face_view, |canvas| {
        for face in &layout.faces {
            self::face(
                canvas,
                app,
                face,
                if app.tab == Tab::Countdown {
                    app.session.countdowns.len()
                } else {
                    1
                },
                hovered,
            );
        }
    });
    layout
        .grid_bar
        .paint(canvas, seeddesk_app_widgets::scrollbar::Look::standard());
    controls(canvas, app, &layout, hovered);
    match &layout.tail {
        Tail::Laps(laps) => self::laps(canvas, app, laps, hovered),
        Tail::Setter(setter) => {
            setter
                .tree
                .paint(canvas, &app.text, &crate::setter::Face::new(app, hovered));
        }
    }
    status(canvas, app, layout.status);
    if !layout.retry.is_empty() {
        controls::button(
            canvas,
            &app.text,
            layout.retry,
            crate::locale::text("Retry"),
            &ButtonStyle::standard(Look::Plain),
            app.buttons
                .state(&Target::Retry, hovered.as_ref(), app.retry_available()),
        );
    }
    // The divider above the laps, drawn after the panes either side of it
    // because the band that says it is in use lies over both their edges.
    if let Some(split) = layout.split {
        split.paint(canvas, app.laps_split.look(), &SplitStyle::standard());
    }

    if let Some(picker) = app.picker_layout() {
        app.picker.paint(canvas, &app.text, &picker);
    }
    if let Some(question) = app.close_question() {
        question.paint(canvas, &app.text);
    }
}

fn tabs(canvas: &mut Canvas, app: &App, tabs: &Tabs, hovered: Option<Target>) {
    let base = theme::tab_strip();
    let style = TabStyle {
        accent: Accent {
            colour: layout::accent(app),
            ..base.accent
        },
        ..base
    };
    strip::paint(
        canvas,
        &app.text,
        &tabs.strip,
        &app.tab_strip(hovered),
        &style,
        ButtonState::Idle,
    );
    controls::button(
        canvas,
        &app.text,
        tabs.chime,
        app.chime_label(),
        &theme::chip(),
        app.buttons
            .state(&Target::Chime, hovered.as_ref(), app.clock_controls_ready()),
    );
}

fn face(canvas: &mut Canvas, app: &App, face: &Face, among: usize, hovered: Option<Target>) {
    // Among several countdowns a face is a tile that is dragged to reorder.
    let _control =
        (app.tab == Tab::Countdown && among > 1).then(seeddesk_app_drawing::shown_text::control);
    // Among several, the countdown the buttons act on stands on its own
    // ground, so a glance says which one Hold would hold. A lone face needs
    // no such ground: there is nothing to tell it from.
    if app.tab == Tab::Countdown && among > 1 {
        let picked = face.index == app.picked;
        let lit = hovered == Some(Target::Tile(face.index))
            || app.face_drag.dragged() == Some(face.index);
        let ground = if picked {
            Some(theme::role_tile_picked())
        } else if lit {
            Some(theme::role_tile_hovered())
        } else {
            None
        };
        if app.face_drag.onto() == Some(face.index) {
            reorder::paint_onto(
                canvas,
                face.card,
                theme::role_radius(),
                ground.unwrap_or(theme::role_tile_hovered()),
            );
        } else if let Some(colour) = ground {
            let plate = looks::widget()
                .rest(looks::colour(colour))
                .corners(looks::rounded(theme::role_radius()));
            looks::paint(canvas, 1.0, |canvas, theme| {
                skin::card(
                    canvas,
                    theme,
                    looks::area(face.card),
                    &plate,
                    skin::State::REST.selected(picked).hovered(lit),
                );
            });
        }
    }

    let accent = layout::face_accent(app, face);
    dial(canvas, app, face, accent);

    if !face.title.is_empty() {
        let title = app.title_of(face.index);
        app.text.draw_in(
            canvas,
            face.title,
            Align::Centre,
            &app.text
                .ellipsize(&title, theme::heading_text_size(), face.title.width),
            theme::heading_text_size(),
            accent,
        );
    }
    app.text.display().draw_in(
        canvas,
        face.clock,
        Align::Left,
        &app.face_text_of(face.index),
        face.size,
        theme::role_text_strong(),
    );
    if !face.note.is_empty() {
        app.text.draw_in(
            canvas,
            face.note,
            Align::Centre,
            &app.text.ellipsize(
                &app.note_of(face.index),
                theme::text_size(),
                face.note.width,
            ),
            theme::text_size(),
            theme::role_text_muted(),
        );
    }
    if !face.detail.is_empty() {
        app.text.draw_in(
            canvas,
            face.detail,
            Align::Centre,
            &app.detail_within_of(face.index, face.detail.width),
            theme::small_text_size(),
            theme::role_text_muted(),
        );
    }
    if !face.remove.is_empty() {
        controls::button(
            canvas,
            &app.text,
            face.remove,
            app::REMOVE,
            &theme::chip(),
            app.buttons.state(
                &Target::Remove(face.index),
                hovered.as_ref(),
                app.clock_controls_ready(),
            ),
        );
    }
}

fn dial(canvas: &mut Canvas, app: &App, face: &Face, accent: u32) {
    art::track(
        canvas,
        face.ring,
        theme::dial_thickness(),
        theme::role_dial_track(),
    );
    if face.ticks {
        art::ticks(
            canvas,
            face.ring,
            theme::dial_thickness(),
            12,
            3,
            (theme::tick_length(), theme::tick_length_strong()),
            (theme::role_dial_tick(), theme::role_dial_tick_strong()),
        );
    }
    art::arc(
        canvas,
        face.ring,
        theme::dial_thickness(),
        0.0,
        layout::sweep_of(app, face),
        accent,
    );
    if app.tab == Tab::Stopwatch {
        let mut cache = app.lap_cache.borrow_mut();
        cache.update(&app.session.stopwatch.laps, face.ring.width);
        for angle in cache.angles() {
            art::mark(
                canvas,
                face.ring,
                theme::dial_thickness(),
                angle,
                theme::LAP_MARK_TURNS,
                theme::role_dial_lap(),
            );
        }
    }
}

fn controls(canvas: &mut Canvas, app: &App, layout: &Layout, hovered: Option<Target>) {
    let accent = layout::accent(app);
    for (index, box_) in layout.controls.iter().enumerate() {
        let target = Target::Control(index);
        let style = if box_.control.primary && box_.control.enabled {
            theme::primary_button(accent)
        } else {
            ButtonStyle::standard(Look::Plain)
        };
        controls::button(
            canvas,
            &app.text,
            box_.area,
            crate::locale::text(box_.control.label),
            &style,
            app.buttons
                .state(&target, hovered.as_ref(), box_.control.enabled),
        );
    }
}

fn laps(canvas: &mut Canvas, app: &App, laps: &Laps, hovered: Option<Target>) {
    canvas.fill(laps.area, theme::role_panel());

    if app.session.stopwatch.laps.is_empty() {
        app.text.draw_in(
            canvas,
            laps.empty,
            Align::Centre,
            crate::locale::text(app::NO_LAPS),
            theme::text_size(),
            theme::role_text_muted(),
        );
        return;
    }

    // The thumb lights while the pointer is anywhere on its track, which is
    // where a press takes hold of it, and while it is held.
    let pointer = Pointer {
        hovered: (hovered == Some(Target::Thumb)).then_some(Part::Thumb),
        pressed: app.scroll.held().then_some(Part::Thumb),
        resizing: None,
    };
    let extremes = app.lap_cache.borrow().extremes();
    let style = theme::laps_table();
    table::paint(
        canvas,
        &app.text,
        &laps.table,
        &layout::lap_columns(),
        &style,
        None,
        pointer,
        |_| RowLook::default(),
        |canvas, cell: &CellAt| {
            let number = laps.number_of(cell.row);
            let Some(lap) = number.checked_sub(1) else {
                return;
            };
            let Some(total) = app.session.stopwatch.laps.get(lap).copied() else {
                return;
            };
            let split = total.saturating_sub(
                lap.checked_sub(1)
                    .and_then(|previous| app.session.stopwatch.laps.get(previous))
                    .copied()
                    .unwrap_or(0),
            );
            let (words, ink) = match cell.column {
                layout::NUMBER_COLUMN => (
                    crate::locale::message("Lap {number}", &[("number", &(number).to_string())]),
                    theme::role_text_muted(),
                ),
                layout::SPLIT_COLUMN => (
                    with_hundredths(split),
                    match extremes {
                        Some((quickest, _)) if quickest == number => theme::role_lap_quickest(),
                        Some((_, slowest)) if slowest == number => theme::role_lap_slowest(),
                        _ => theme::role_text(),
                    },
                ),
                layout::TOTAL_COLUMN => {
                    let total = app.session.stopwatch.laps.get(lap).copied().unwrap_or(0);
                    (with_hundredths(total), theme::role_text_muted())
                }
                _ => return,
            };
            cell.write(canvas, &app.text, &style, &words, ink);
        },
    );
}

/// One length of time as a lap list writes it: the clock and its hundredths,
/// which is the resolution a lap is kept to.
#[must_use]
pub fn with_hundredths(millis: format::Millis) -> String {
    format!(
        "{}{}{}",
        format::clock(millis),
        regional::decimal_mark(),
        format::hundredths(millis)
    )
}

pub fn status_bar(app: &App, area: Rect) -> StatusLine {
    status_line::lay_out(
        &app.text,
        area,
        Line::new(app.status()).keep(layout::compute(app).retry.width),
        &Style::standard(),
    )
}

fn status(canvas: &mut Canvas, app: &App, area: Rect) {
    status_bar(app, area).paint(canvas, &app.text);
}

#[cfg(test)]
mod tests {
    include!("style_gallery.rs");
    use super::{frame, with_hundredths};
    use crate::app::{Action, App, Tab};
    use crate::fixture::{self, Window};
    use crate::format::{MINUTE, SECOND};
    use crate::layout;
    use crate::theme;
    use seeddesk_app_drawing::canvas::Canvas;
    use seeddesk_app_window::shell::BTN_LEFT;

    /// The mark under the tab that is showing, which is a solid block of the
    /// window's colour and so what a test reads that colour from.
    fn tab_mark(area: crate::geom::Rect) -> crate::geom::Rect {
        let thickness = theme::tab_strip().accent.thickness;
        crate::geom::Rect::new(area.x, area.bottom() - thickness, area.width, thickness)
    }

    /// The top-left corner of one face's card, inside the ground a face among
    /// several stands on and clear of everything drawn on it.
    fn ground_corner(card: crate::geom::Rect) -> crate::geom::Rect {
        crate::geom::Rect::new(card.x + 8, card.y + 8, 10, 10)
    }

    /// The top of one ring, just clockwise of twelve: the first place an arc
    /// that has started at all is drawn, in the middle of the stroke.
    fn ring_top(ring: crate::geom::Rect) -> crate::geom::Rect {
        crate::geom::Rect::new(
            ring.x + ring.width / 2 + 3,
            ring.y + 2,
            6,
            theme::dial_thickness() - 4,
        )
    }

    #[test]
    fn a_window_that_has_just_opened_draws_its_face_its_buttons_and_its_bottom_line() {
        let mut app = fixture::window(fixture::app("paint-opening"));
        let layout = layout::compute(&app);
        let frame = app.repaint();
        let face = layout.faces[0];
        assert!(
            frame.count_other_than(face.clock, theme::role_background()) > 0,
            "the digits are drawn"
        );
        assert!(
            frame.count_other_than(face.ring, theme::role_background()) > 0,
            "and the ring round them"
        );
        assert!(
            face.title.is_empty(),
            "the stopwatch has no name over its digits"
        );
        for control in &layout.controls {
            assert!(
                frame.count_other_than(control.area, theme::role_background()) > 0,
                "{}",
                control.control.label
            );
        }
        assert!(frame.count_other_than(layout.status, theme::role_background()) > 0);
        assert!(
            frame.count_other_than(
                layout.laps().expect("a list").empty,
                theme::role_background()
            ) > 0,
            "and the list says it is empty rather than being blank"
        );
    }

    #[test]
    fn the_clock_a_countdown_is_set_in_stands_over_the_window_beside_its_line() {
        let mut app = fixture::app("paint-picker");
        app.tab = Tab::Countdown;
        app.field.set("5:00");
        assert!(app.open_picker());
        let mut window = fixture::window(app);
        let picked = window.picker_layout().expect("the clock is open");
        let field = layout::compute(&window)
            .setter()
            .expect("the settings")
            .field();
        assert!(
            picked.placed.panel.y >= field.bottom() || picked.placed.panel.bottom() <= field.y,
            "it stands beside its line rather than over it"
        );
        let frame = window.repaint();
        let minutes = picked
            .segment(seeddesk_app_widgets::date_picker::Unit::Minutes)
            .expect("the minutes")
            .value;
        assert!(
            frame.count(minutes, seeddesk_app_widgets::theme::role_field()) > 0,
            "each part of the clock stands in a field's box"
        );
        assert!(
            frame.count_other_than(
                seeddesk_app_widgets::date_picker::button(field),
                theme::role_background()
            ) > 0,
            "the button that opened it is drawn at the end of the line"
        );
    }

    #[test]
    fn the_ring_is_the_colour_of_whatever_the_clock_is_doing() {
        let mut app = fixture::window(fixture::app("paint-colour"));
        let ring = layout::compute(&app).faces[0].ring;
        let probe = crate::geom::Rect::new(
            ring.right() - theme::dial_thickness() - 2,
            ring.centre_y() - 2,
            theme::dial_thickness() + 2,
            4,
        );

        app.session.stopwatch.start(0);
        app.now = 20 * SECOND;
        assert!(
            app.repaint().count(probe, theme::role_running()) > 0,
            "a running clock is drawn in the running colour"
        );

        app.session.stopwatch.stop(20 * SECOND);
        assert!(
            app.repaint().count(probe, theme::role_stopped()) > 0,
            "and a stopped one is not"
        );
    }

    #[test]
    fn a_countdown_turns_amber_in_its_last_minute_and_red_once_it_has_run_out() {
        let mut app = fixture::window(fixture::app("paint-countdown-colour"));
        app.tab = Tab::Countdown;
        app.run_countdown(5 * MINUTE);
        let probe = tab_mark(layout::compute(&app).tabs.of(Tab::Countdown));

        app.now = 60_000;
        assert!(app.repaint().count(probe, theme::role_pending()) > 0);

        app.now = 4 * MINUTE + 30 * SECOND;
        assert!(app.repaint().count(probe, theme::role_closing()) > 0);

        crate::fixture::advance(&mut app, 5 * MINUTE + 1);
        assert!(app.repaint().count(probe, theme::role_rung()) > 0);
    }

    #[test]
    fn the_countdowns_face_names_it_and_says_when_it_began() {
        let mut app = fixture::window(fixture::app("paint-countdown-lines"));
        app.tab = Tab::Countdown;
        app.now = 3_600_000;
        app.run_countdown(5 * MINUTE);
        let face = layout::compute(&app).faces[0];
        let frame = app.repaint();
        assert!(
            frame.count_other_than(face.title, theme::role_background()) > 0,
            "the name is drawn"
        );
        assert!(
            frame.count_other_than(face.note, theme::role_background()) > 0,
            "and what it is of"
        );
        assert!(
            frame.count_other_than(face.detail, theme::role_background()) > 0,
            "and when it began"
        );
    }

    #[test]
    fn every_countdown_is_drawn_at_once_each_in_its_own_colour_on_its_own_ground() {
        let mut app = fixture::window(fixture::app("paint-tiles"));
        app.tab = Tab::Countdown;
        app.now = 0;
        crate::fixture::rename(&mut app, 0, "Pasta".to_owned());
        app.run_countdown(10 * MINUTE);
        app.add_countdown();
        app.focus = None;
        app.now = 60_000;
        let layout = layout::compute(&app);
        assert_eq!(layout.faces.len(), 2);
        let frame = app.repaint();
        assert_eq!(app.picked, 1);
        assert!(
            frame.count(
                ground_corner(layout.faces[1].card),
                theme::role_tile_picked()
            ) > 0,
            "the one the buttons act on stands on its own ground"
        );
        assert_eq!(
            frame.count(
                ground_corner(layout.faces[0].card),
                theme::role_tile_picked()
            ),
            0
        );
        assert!(
            frame.count(ring_top(layout.faces[0].ring), theme::role_pending()) > 0,
            "the running one's ring is drawn in its colour"
        );
        assert_eq!(
            frame.count(ring_top(layout.faces[1].ring), theme::role_pending()),
            0,
            "and the idle one's is not"
        );
        for face in &layout.faces {
            assert!(frame.count_other_than(face.clock, theme::role_background()) > 0);
            assert!(
                frame.count_other_than(face.title, theme::role_background()) > 0,
                "each face is named"
            );
            assert!(
                frame.count_other_than(face.remove, theme::role_background()) > 0,
                "and can be taken away"
            );
        }

        app.pick(0);
        let frame = app.repaint();
        assert!(
            frame.count(
                ground_corner(layout.faces[0].card),
                theme::role_tile_picked()
            ) > 0
        );
        assert_eq!(
            frame.count(
                ground_corner(layout.faces[1].card),
                theme::role_tile_picked()
            ),
            0
        );
    }

    #[test]
    fn a_face_being_dragged_shows_which_countdown_it_would_swap_places_with() {
        use seeddesk_app_window::shell::CursorShape;

        let mut app = fixture::app("paint-swap");
        app.tab = Tab::Countdown;
        crate::fixture::rename(&mut app, 0, "Pasta".to_owned());
        app.add_countdown();
        crate::fixture::rename(&mut app, 1, "Tea".to_owned());
        app.add_countdown();
        app.pick(2);
        let mut window = fixture::window(app);
        let layout = layout::compute(&window);
        let (held, onto) = (layout.faces[0], layout.faces[1]);
        // The middle of a card's top edge, clear of the dial and of the
        // button in its corner.
        let edge =
            |card: crate::geom::Rect| crate::geom::Rect::new(card.centre_x() - 5, card.y, 10, 2);
        let accent = seeddesk_app_widgets::tabs::accent();

        window.hover(held.clock).press(BTN_LEFT).hover(onto.clock);
        assert_eq!(window.cursor(), CursorShape::Grabbing);
        let frame = window.repaint();
        assert!(
            frame.count(edge(onto.card), accent) > 0,
            "the face it would land on is edged"
        );
        assert_eq!(frame.count(edge(held.card), accent), 0);
        assert!(
            frame.count(ground_corner(held.card), theme::role_tile_hovered()) > 0,
            "the one in hand stands on ground of its own"
        );

        window.release(BTN_LEFT);
        assert_eq!(window.app.timer_of(1).name, "Pasta");
        assert_ne!(window.cursor(), CursorShape::Grabbing);
        assert_eq!(
            window.repaint().count(edge(onto.card), accent),
            0,
            "and stops saying so once it has landed"
        );
    }

    #[test]
    fn a_lone_countdown_stands_on_no_ground_of_its_own() {
        let mut app = fixture::window(fixture::app("paint-lone-tile"));
        app.tab = Tab::Countdown;
        let layout = layout::compute(&app);
        assert_eq!(layout.faces.len(), 1);
        assert_eq!(
            app.repaint().count(
                ground_corner(layout.faces[0].card),
                theme::role_tile_picked()
            ),
            0,
            "there is nothing to tell it from"
        );
    }

    #[test]
    fn every_lap_leaves_a_mark_on_the_ring_where_it_fell() {
        let mut bare = fixture::window(fixture::app("paint-no-laps"));
        let mut lapped = fixture::window(fixture::lapped("paint-laps", 6));
        let ring = layout::compute(&lapped).faces[0].ring;
        assert!(
            lapped.repaint().count(ring, theme::role_dial_lap())
                > bare.repaint().count(ring, theme::role_dial_lap()),
            "six laps put six marks on the ring that a clean one has not"
        );
    }

    #[test]
    fn the_quickest_and_the_slowest_lap_are_the_two_that_are_coloured() {
        let mut app = fixture::window(fixture::app("paint-extremes"));
        app.act(Action::StartStop);
        for at in [1_000, 9_000, 12_000] {
            app.now = at;
            app.act(Action::Lap);
        }
        assert_eq!(app.session.stopwatch.extremes(), Some((1, 2)));
        let layout = layout::compute(&app);
        let laps = layout.laps().expect("a list");
        let frame = app.repaint();
        let row_of = |number: usize| laps.table.cell(layout::SPLIT_COLUMN, laps.row_of(number));
        assert!(frame.count(row_of(1), theme::role_lap_quickest()) > 0);
        assert!(frame.count(row_of(2), theme::role_lap_slowest()) > 0);
        assert_eq!(frame.count(row_of(3), theme::role_lap_quickest()), 0);
        assert_eq!(frame.count(row_of(3), theme::role_lap_slowest()), 0);
    }

    #[test]
    fn the_lap_list_is_the_shared_table_standing_on_this_windows_panel() {
        let mut app = fixture::window(fixture::lapped("paint-lap-table", 5));
        let layout = layout::compute(&app);
        let laps = layout.laps().expect("a list");
        let frame = app.repaint();
        let corner = |area: crate::geom::Rect| frame.at(area.x + 1, area.y + 1);
        assert_eq!(
            corner(laps.table.header),
            seeddesk_app_widgets::theme::role_chrome(),
            "the headings stand on the common strip"
        );
        for heading in &laps.table.headings {
            let all = usize::try_from(heading.width * heading.height).expect("a heading");
            assert!(
                frame.count(*heading, seeddesk_app_widgets::theme::role_chrome()) < all,
                "each heading is written"
            );
        }
        assert_eq!(
            corner(laps.table.row(0)),
            theme::role_panel(),
            "the newest lap"
        );
        assert_eq!(
            corner(laps.table.row(1)),
            theme::role_lap_alternate(),
            "every other row a step out of the panel"
        );
        assert_eq!(corner(laps.table.row(2)), theme::role_panel());
        for column in [
            layout::NUMBER_COLUMN,
            layout::SPLIT_COLUMN,
            layout::TOTAL_COLUMN,
        ] {
            let cell = laps.table.cell(column, laps.table.row(0));
            let all = usize::try_from(cell.width * cell.height).expect("a cell");
            assert!(
                frame.count(cell, theme::role_panel()) < all,
                "something is written in column {column}"
            );
        }
    }

    #[test]
    fn the_thumb_is_lit_while_the_pointer_is_on_its_track_or_holds_it() {
        let mut app = fixture::window(fixture::lapped("paint-thumb", 60));
        let bar = layout::compute(&app).laps().expect("a list").table.bar;
        assert!(bar.is_shown());
        let thumb = |app: &mut Window| {
            let bar = layout::compute(app).laps().expect("a list").table.bar;
            app.repaint().at(bar.thumb.centre_x(), bar.thumb.y + 2)
        };
        let resting = seeddesk_app_widgets::scrollbar::Look::standard().thumb;
        let lit = seeddesk_app_widgets::scrollbar::Look::standard()
            .lit()
            .thumb;
        assert_ne!(resting, lit);
        assert_eq!(thumb(&mut app), resting, "nothing is pointing at it");

        // Anywhere on the track, which is where a press takes hold of it.
        let below = (
            f64::from(bar.track.centre_x()),
            f64::from(bar.track.bottom() - 2),
        );
        app.move_to(below.0, below.1);
        assert_eq!(thumb(&mut app), lit, "the pointer is on its track");

        app.move_to(f64::from(bar.thumb.centre_x()), f64::from(bar.thumb.y + 2))
            .press(BTN_LEFT)
            .move_to(f64::from(bar.track.x) - 200.0, f64::from(bar.thumb.y + 2));
        assert!(app.scroll.held());
        assert_eq!(thumb(&mut app), lit, "held, wherever the pointer went");

        app.release(BTN_LEFT);
        assert_eq!(thumb(&mut app), resting, "let go and pointed away from");
    }

    #[test]
    fn the_open_tab_wears_the_mark_and_the_other_one_does_not() {
        let mut app = fixture::window(fixture::app("paint-tabs"));
        let layout = layout::compute(&app);
        let frame = app.repaint();
        let stopwatch = tab_mark(layout.tabs.of(Tab::Stopwatch));
        let countdown = tab_mark(layout.tabs.of(Tab::Countdown));
        assert!(frame.count(stopwatch, theme::role_stopped()) > 0);
        assert_eq!(frame.count(countdown, theme::role_stopped()), 0);

        app.show(Tab::Countdown);
        let frame = app.repaint();
        assert!(frame.count(countdown, theme::role_stopped()) > 0);
        assert_eq!(frame.count(stopwatch, theme::role_stopped()), 0);
    }

    #[test]
    fn a_refusal_is_drawn_in_the_colour_a_refusal_is_drawn_in() {
        let mut app = fixture::window(fixture::app("paint-refusal"));
        app.tab = Tab::Countdown;
        app.field.set("whenever");
        app.act(Action::Countdown);
        let status = layout::compute(&app).status;
        let refusal = seeddesk_app_widgets::status_line::Inks::standard().trouble;
        assert!(app.repaint().count(status, refusal) > 0);
    }

    fn paint_into(bytes: &mut [u8], app: &App, scale: i32, damage: Option<crate::geom::Rect>) {
        let width = app.width * scale;
        let height = app.height * scale;
        let mut canvas = match damage {
            Some(area) => Canvas::damaged(bytes, width, height, scale, area),
            None => Canvas::new(bytes, width, height, scale),
        };
        frame(&mut canvas, app);
    }

    #[track_caller]
    fn assert_damaged_ticks_match_whole(app: &mut App, scale: i32, start: u64, steps: u64) -> bool {
        app.text.set_scale(scale);
        app.now = start;
        let width = app.width * scale;
        let height = app.height * scale;
        let mut whole = vec![0_u8; (width * height * 4) as usize];
        paint_into(&mut whole, app, scale, None);
        let mut damaged = whole.clone();
        let mut changed = false;
        for step in 1..=steps {
            app.now = start + step * 100;
            let dials = layout::compute(app).dials();
            paint_into(&mut whole, app, scale, None);
            changed |= whole != damaged;
            paint_into(&mut damaged, app, scale, Some(dials));
            assert_eq!(
                whole, damaged,
                "at {scale}x, tick {step}: painting {dials:?} left a different window \
                 from painting all of it"
            );
        }
        changed
    }

    #[test]
    fn a_tick_painted_into_its_own_box_is_the_frame_the_whole_window_would_be() {
        // Verifies the compositor damage invariant: a running clock declares only the dials box as
        // damaged on a tick, so damage-clipped painting at 1x and 2x scale must match a full-window
        // paint.
        for scale in [1, 2] {
            let mut app = fixture::lapped("paint-damage", 7);
            app.resized(720, 420);
            app.session.stopwatch.start(0);
            assert_damaged_ticks_match_whole(&mut app, scale, 21_300, 12);
        }
    }

    #[test]
    fn a_countdown_tick_painted_into_its_own_box_is_the_whole_frame_too() {
        // Several faces at once, where the damaged box is the one box round
        // all of their dials.
        let mut app = fixture::app("paint-damage-countdown");
        app.tab = Tab::Countdown;
        for _ in 1..4 {
            app.add_countdown();
        }
        app.resized(760, 460);
        for index in 0..app.session.countdowns.len() {
            app.pick(index);
            app.act(crate::app::Action::Countdown);
        }
        assert!(app
            .session
            .countdowns
            .iter()
            .all(|timer| timer.countdown.is_running()));
        assert!(
            assert_damaged_ticks_match_whole(&mut app, 2, 4_000, 12),
            "a running countdown tick changes the frame"
        );
    }

    #[test]
    fn the_whole_window_is_drawn_at_the_screens_own_resolution() {
        let mut app = fixture::window(fixture::lapped("paint-scale", 3));
        let single = app.repaint();
        let double = app.set_scale(2).repaint();
        let layout = layout::compute(&app);
        let ring = layout.faces[0].ring;
        // The same logical pixel is the same colour at either scale, which is
        // what says the window was laid out in logical pixels and drawn in the
        // buffer's own rather than stretched into them.
        for (x, y) in [
            (2, 2),
            (ring.centre_y(), ring.y + 1),
            (layout.status.x + 1, layout.status.centre_y()),
        ] {
            assert_eq!(single.at(x, y), double.at(x, y), "at {x},{y}");
        }
        assert!(double.pixels.len() == single.pixels.len() * 4);
    }

    #[test]
    fn a_button_nothing_can_be_done_with_is_drawn_as_one() {
        let mut app = fixture::window(fixture::app("paint-disabled"));
        let layout = layout::compute(&app);
        let lap = layout
            .controls
            .iter()
            .find(|box_| box_.control.label == crate::app::LAP)
            .expect("the lap button");
        assert!(!lap.control.enabled);
        assert!(app.repaint().count(lap.area, theme::role_button_disabled()) > 0);
    }

    #[test]
    fn the_button_enter_presses_wears_the_windows_colour_until_it_cannot_be_pressed() {
        let mut app = fixture::window(fixture::app("paint-primary"));
        let primary = |app: &App| {
            layout::compute(app)
                .controls
                .into_iter()
                .find(|box_| box_.control.primary)
                .expect("the button Enter presses")
        };
        let resting = |accent: u32| {
            seeddesk_app_drawing::canvas::mix(0xff00_0000, accent, theme::PRIMARY_IDLE)
        };
        let start = primary(&app);
        assert!(start.control.enabled);
        assert!(
            app.repaint()
                .count(start.area, resting(theme::role_stopped()))
                > 0,
            "a stopped clock's button is in the stopped colour"
        );
        app.session.stopwatch.start(0);
        app.now = 20 * SECOND;
        assert!(
            app.repaint()
                .count(start.area, resting(theme::role_running()))
                > 0,
            "and a running clock's in the running colour"
        );

        app.tab = Tab::Countdown;
        app.session.countdowns[0].set = 0;
        app.field.set("");
        let start = primary(&app);
        assert!(!start.control.enabled, "a countdown with nothing to run");
        let frame = app.repaint();
        assert!(
            frame.count(start.area, theme::role_button_disabled()) > 0,
            "switched off, it is drawn as every switched-off button is"
        );
        assert_eq!(
            frame.count(start.area, resting(layout::accent(&app))),
            0,
            "and wears none of the window's colour"
        );
    }

    /// Paint one of the states below, which are the ones worth looking at
    /// for somebody working on how this window looks rather than on what it
    /// does. Like every frame these tests paint, it is written as a PNG when
    /// a directory is named for pictures:
    ///
    /// ```sh
    /// SEEDDESK_APP_FRAME_DIR=.artifacts/frames/stopwatch make -C apps/stopwatch unit
    /// ```
    fn painted_whole(app: App) {
        let frame = fixture::window(app).set_scale(2).repaint();
        assert!(
            frame.pixels.iter().any(|byte| *byte != 0),
            "the window drew itself"
        );
    }

    #[test]
    fn a_running_stopwatch_with_laps_is_painted_whole() {
        let mut app = fixture::lapped("dump-stopwatch", 9);
        app.now = 38_600;
        app.session.stopwatch.start(app.now);
        painted_whole(app);
    }

    #[test]
    fn three_countdowns_are_painted_whole() {
        let mut app = fixture::app("dump-countdown");
        app.tab = Tab::Countdown;
        app.now = 3_600_000 * 19 + 9 * 60_000;
        crate::fixture::rename(&mut app, 0, "Pasta".to_owned());
        app.run_countdown(105 * MINUTE);
        app.add_countdown();
        crate::fixture::rename(&mut app, 1, "Green tea".to_owned());
        app.run_countdown(3 * MINUTE);
        app.add_countdown();
        crate::fixture::rename(&mut app, 2, "Eggs".to_owned());
        app.focus = None;
        app.pick(0);
        app.now += 3 * MINUTE + 12_340;
        let now = app.now;
        crate::fixture::advance(&mut app, now);
        app.said.clear();
        painted_whole(app);
    }

    #[test]
    fn a_crowd_of_countdowns_is_painted_whole() {
        let mut app = fixture::app("dump-crowd");
        app.tab = Tab::Countdown;
        app.now = 3_600_000 * 19 + 9 * 60_000;
        for (index, name) in [
            "Pasta",
            "Green tea",
            "Eggs",
            "Laundry",
            "Bread",
            "Call back",
        ]
        .iter()
        .enumerate()
        {
            if index > 0 {
                app.add_countdown();
            }
            crate::fixture::rename(&mut app, index, (*name).to_owned());
            app.run_countdown(MINUTE * (index as u64 + 1) * 7);
        }
        app.focus = None;
        app.pick(2);
        app.now += 5 * MINUTE;
        app.said.clear();
        painted_whole(app);
    }

    #[test]
    fn a_lap_is_written_to_the_hundredth_it_was_taken_at() {
        assert_eq!(with_hundredths(4_250), "00:04.25");
        assert_eq!(with_hundredths(0), "00:00.00");
        assert_eq!(with_hundredths(3_600_000 + 1_230), "1:00:01.23");
    }
}
