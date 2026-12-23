//! Where the form's rows stand in windows of any size, how they scroll by the pixel, and that what
//! is drawn, described and pressed agree about the part of a row that shows.

use super::{Action, App, Key, Row, RowKind, View};
use crate::dropdown::DropdownOption;
use crate::shared::canvas::Canvas;
use crate::shared::controls::CheckBoxStyle;
use crate::shared::date_picker::{Kind, Target, Value};
use crate::shared::geom::Rect;
use crate::shared::localtime::TimeZone;
use crate::shared::scroll_view::Wheel;
use crate::theme;
use seeddesk_ui::appearance::{self, metric, Preferences, Snapshot, TextSize};
use seeddesk_ui::{ButtonState, TextFieldKey, TextFieldModifiers};
use std::sync::mpsc::Receiver;

const PLAIN: TextFieldModifiers = TextFieldModifiers {
    shift: false,
    control: false,
    alt: false,
    logo: false,
};

const SENTENCE: &str =
    "Set the time from the network rather than from the clock this computer keeps while it is off";

/// Puts the default appearance back however a test ends.
struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        appearance::adopt(Snapshot::default());
    }
}

fn wear(text_size: TextSize, high_contrast: bool) {
    appearance::adopt(Snapshot {
        preferences: Preferences {
            text_size,
            high_contrast,
            ..Preferences::default()
        },
        ..Snapshot::default()
    });
}

fn form(rows: Vec<Row>, width: i32, height: i32) -> (App, Receiver<(u64, Action)>) {
    let (mut app, actions) = App::detached(rows);
    app.resized(width, height);
    (app, actions)
}

fn one_of_each() -> Vec<Row> {
    let mut rows = vec![
        Row::group_heading("general", "General"),
        Row::heading("section", "Clock and synchronization"),
        Row::text("reading", "These settings affect the whole computer."),
        Row::warning("warning", SENTENCE),
        Row::check("check", "Use the network's time", true, true),
        Row::choice("near", "Near", true, true)
            .in_group("reach")
            .indented(),
        Row::choice("far", "Far", false, true)
            .in_group("reach")
            .indented(),
        Row::field("name", "Name", "Garden room"),
        Row::picker(
            "when",
            "Date and time",
            "2026-10-14 07:30:00",
            Kind::DateTime { seconds: true },
        ),
        Row::number("interval", "Seconds between checks", 60, (1, 3600), "s"),
        Row::dropdown(
            "program",
            "Opens with",
            vec![
                DropdownOption::new("program:one", "Text Editor"),
                DropdownOption::new("program:two", "Notepad"),
            ],
            Some(1),
            true,
        ),
        Row::button("refresh", "Refresh", true),
        Row::button("long", SENTENCE.repeat(2), true),
    ];
    let mut off = Row::field("off", "Cannot be changed now", "Kept as it is");
    off.enabled = false;
    rows.push(off);
    let mut off = Row::picker("off-when", "Nor this", "2026-10-14", Kind::Date);
    off.enabled = false;
    rows.push(off);
    rows
}

fn buttons(count: usize) -> Vec<Row> {
    (0..count)
        .map(|index| Row::button(format!("row-{index}"), "Continue", true))
        .collect()
}

fn at(app: &App, id: &str) -> (usize, Rect) {
    app.layout()
        .into_iter()
        .find(|(index, _)| app.view.rows[*index].id == id)
        .unwrap_or_else(|| panic!("{id} is in view"))
}

fn centre(area: Rect) -> (f64, f64) {
    (f64::from(area.centre_x()), f64::from(area.centre_y()))
}

fn painted(app: &App) -> Vec<u8> {
    let mut bytes = vec![0_u8; usize::try_from(app.width * app.height * 4).unwrap()];
    crate::paint::frame(&mut Canvas::new(&mut bytes, app.width, app.height, 1), app);
    crate::shared::frame_png::keep(&bytes, app.width, app.height, 1);
    bytes
}

fn pixel(app: &App, bytes: &mut [u8], x: i32, y: i32) -> u32 {
    Canvas::new(bytes, app.width, app.height, 1).pixel(x, y)
}

fn holds(app: &App, bytes: &mut [u8], area: Rect, colour: u32) -> bool {
    let canvas = Canvas::new(bytes, app.width, app.height, 1);
    (area.y..area.bottom()).any(|y| (area.x..area.right()).any(|x| canvas.pixel(x, y) == colour))
}

#[test]
fn a_very_large_window_keeps_its_scrollbar_at_the_edge_and_its_rows_in_a_readable_column() {
    let (mut app, _actions) = form(one_of_each(), 3840, 2160);
    assert_eq!((app.width, app.height), (3840, 2160));
    let column = app.content_viewport();
    assert_eq!(column.x, app.current_style().side_margin());
    assert_eq!(column.width, metric(740));
    for (index, rect) in app.layout() {
        assert_eq!(rect.intersect(column), rect, "row {index}");
    }
    app.view.notice = Some("The time could not be set.".into());
    let (notice, _) = app.notice_layout().unwrap();
    assert!(
        notice.bottom() > 2160 - metric(20),
        "the notice stands at the bottom"
    );

    app.view.rows.extend(buttons(80));
    let bar = app.scrollbar();
    assert!(bar.is_shown());
    assert!(
        bar.track.x > 3840 - metric(20) && bar.track.right() <= 3840,
        "the scrollbar stands at the window's right edge"
    );
    let (x, y) = (f64::from(bar.track.centre_x()), 2000.0);
    app.pointer_moved(x, y);
    assert!(app.press(x, y));
    assert!(app.scroll.held() && app.scroll.offset() > 0);
    app.release(x, y);
    app.scroll_to_start();

    // Points far beyond the former limits answer for what is there.
    assert!(crate::inspect::payload(&app, 3800.0, 2100.0).is_some());
    let (index, rect) = *app.layout().last().unwrap();
    assert!(rect.bottom() > 1600);
    let shown = app.visible_rect(rect);
    let (x, y) = centre(shown);
    assert_eq!(app.hit(x, y), Some(index));
    assert_eq!(app.hit(f64::from(column.right() + 1), y), None);
}

#[test]
fn every_size_text_size_and_contrast_keeps_rows_boxes_and_scrollbar_apart() {
    let _restore = Restore;
    for (text_size, high_contrast) in [
        (TextSize::default(), false),
        (TextSize::default(), true),
        (TextSize::from_percent(125), false),
        (TextSize::LARGEST, false),
    ] {
        wear(text_size, high_contrast);
        let minimum = (
            theme::minimum_width() as i32,
            theme::minimum_height() as i32,
        );
        for (width, height) in [(1280, 800), (2560, 1600), minimum] {
            let (mut app, _actions) = form(one_of_each(), width, height);
            let extent = app.extent();
            for offset in (0..=extent.furthest())
                .step_by(97)
                .chain([extent.furthest()])
            {
                app.scroll.set(offset, extent);
                let what = format!("{text_size:?} {high_contrast} {width}x{height} at {offset}");
                let (viewport, bar) = (app.content_viewport(), app.scrollbar());
                assert!(
                    viewport.right() + theme::track_gap() <= bar.track.x
                        && bar.track.right() <= width,
                    "{what}"
                );
                assert!(bar.track.width >= metric(8), "{what}");
                let layout = app.layout();
                for pair in layout.windows(2) {
                    assert!(pair[0].1.bottom() < pair[1].1.y, "{what}");
                }
                for (index, rect) in layout {
                    let row = &app.view.rows[index];
                    assert!(
                        rect.x >= viewport.x && rect.right() <= viewport.right(),
                        "{what}: {}",
                        row.id
                    );
                    if row.kind.is_field() || matches!(row.kind, RowKind::Number(_)) {
                        let field = app.field_box(row, rect);
                        assert_eq!(field.intersect(rect), field, "{what}: {}", row.id);
                    }
                }
            }
            app.scroll_to_start();
            painted(&app);
            app.key(Key::End, PLAIN, None);
            painted(&app);
        }
    }
}

#[test]
fn a_scrollbar_appearing_moves_no_row() {
    let (mut app, _actions) = form(one_of_each(), 900, 4000);
    assert!(!app.scrollbar().is_shown());
    let before: Vec<_> = app.layout().into_iter().map(|(_, rect)| rect).collect();
    app.resized(900, 500);
    assert!(app.scrollbar().is_shown());
    for (index, rect) in app.layout() {
        assert_eq!(rect, before[index]);
    }
}

#[test]
fn a_button_is_as_wide_as_its_words_and_a_number_as_its_digits_need() {
    let (app, _actions) = form(one_of_each(), 1280, 4000);
    let column = app.content_width();
    assert_eq!(
        at(&app, "refresh").1.width,
        theme::button_minimum_width(),
        "a short label still makes a button worth aiming at"
    );
    let long = at(&app, "long").1;
    assert_eq!(long.width, column);
    assert!(long.height > theme::line_height() + theme::button_row_extra());

    let label = "Restore the regional defaults";
    let (middling, _actions) = form(vec![Row::button("restore", label, true)], 1280, 800);
    assert_eq!(
        at(&middling, "restore").1.width,
        middling.text.measure(label, theme::body_pixels()) + theme::row_padding() * 2
    );
    assert_eq!(
        middling.label_height(&middling.view.rows[0]),
        theme::line_height(),
        "its words stay on their one line"
    );

    let (index, number) = at(&app, "interval");
    assert_eq!(number.width, column, "its words have the whole column");
    let placed = app.number_layout(&app.view.rows[index], number).unwrap();
    assert_eq!(placed.frame.width, theme::number_width());
    assert_eq!(placed.frame.x, number.x);
    let (_, check) = at(&app, "check");
    assert_eq!(
        check.width, column,
        "an answer is pressed anywhere along it"
    );

    // What is not the button does not press it.
    let (x, y) = (f64::from(at(&app, "refresh").1.right() + 4), {
        f64::from(at(&app, "refresh").1.centre_y())
    });
    assert_eq!(app.hit(x, y), None);
}

#[test]
fn a_row_crossing_an_edge_shows_answers_and_is_described_only_as_far_as_it_shows() {
    let (mut app, actions) = form(buttons(40), 780, 400);
    app.observe_pointer_assistance(true);
    app.scroll_by(0);
    let extent = app.extent();
    app.scroll.set(20, extent);
    let viewport = app.content_viewport();
    let layout = app.layout();
    let (first, whole) = layout[0];
    let shown = app.visible_rect(whole);
    assert_eq!(whole.y, viewport.y - 20);
    assert_eq!(shown.y, viewport.y);
    assert_eq!(shown.height, whole.height - 20);
    let (_, last) = *layout.last().unwrap();
    assert!(
        last.y < viewport.bottom() && last.bottom() > viewport.bottom(),
        "the last row is cut off rather than left out"
    );

    let x = f64::from(whole.centre_x());
    let above = f64::from(viewport.y - 2);
    let inside = f64::from(viewport.y + 1);
    assert_eq!(app.hit(x, above), None);
    assert_eq!(app.hit(x, inside), Some(first));
    assert_eq!(app.hit(x, f64::from(viewport.bottom() + 1)), None);
    assert!(app.pointer_target(x, above).is_none());
    let target = app.pointer_target(x, inside).expect("the part that shows");
    assert_eq!(
        (target.rectangle.y, target.rectangle.height),
        (shown.y, shown.height)
    );
    app.focus = Some("row-0".into());
    let focused = crate::inspect::focus_geometry(&app).unwrap();
    let area = focused.rectangle.expect("part of it shows");
    assert_eq!((area.y, area.height), (shown.y, shown.height));
    let inventory = crate::inspect::inventory(&app, 256);
    let node = inventory
        .nodes
        .iter()
        .find(|node| node.control_id.as_deref() == Some("row-0"))
        .expect("it is in the inventory");
    assert!(seeddesk_app_ui::inventory_is_rect!(node, shown));
    assert_eq!(node.interaction.focused, Some(true));
    assert_eq!(
        crate::inspect::payload(&app, x, above).unwrap().nodes.len(),
        1,
        "only the window is above the rows"
    );

    let ground = (app.current_style().palette)().background;
    let mut bytes = painted(&app);
    assert_eq!(
        pixel(&app, &mut bytes, whole.centre_x(), viewport.y - 1),
        ground
    );
    assert_ne!(pixel(&app, &mut bytes, whole.x + 4, viewport.y), ground);
    assert_eq!(
        pixel(&app, &mut bytes, whole.centre_x(), viewport.bottom()),
        ground
    );

    app.pointer_moved(x, inside);
    app.press(x, inside);
    app.release(x, inside);
    assert!(matches!(
        actions.try_recv(),
        Ok((_, Action::Activate { id, .. })) if id == "row-0"
    ));
}

#[test]
fn a_button_taller_than_the_form_stays_in_view_and_can_be_pressed_wherever_it_shows() {
    let (mut app, actions) = form(
        vec![
            Row::text("before", "Read this first"),
            Row::button("tall", SENTENCE.repeat(12), true),
            Row::button("after", "Close", true),
        ],
        400,
        320,
    );
    let room = app.content_viewport().height;
    let (tall, rect) = at(&app, "tall");
    assert!(rect.height > room);
    let extent = app.extent();
    for offset in (0..=extent.furthest()).step_by(40) {
        app.scroll.set(offset, extent);
        let covered: i32 = app
            .layout()
            .iter()
            .map(|(_, rect)| app.visible_rect(*rect).height)
            .sum();
        assert!(
            covered >= room - 2 * theme::row_gap(),
            "{offset}: nothing is left out"
        );
    }
    app.scroll.set(room as usize, extent);
    let (x, y) = centre(app.content_viewport());
    let x = x.min(f64::from(rect.right() - 1));
    assert_eq!(app.hit(x, y), Some(tall));
    app.press(x, y);
    app.release(x, y);
    assert!(matches!(
        actions.try_recv(),
        Ok((_, Action::Activate { id, .. })) if id == "tall"
    ));

    app.busy = None;
    app.focus = None;
    app.scroll_to_start();
    app.key(Key::Tab(false), PLAIN, None);
    assert_eq!(app.focus.as_deref(), Some("tall"));
    assert!(app.shown(tall));
    app.key(Key::Tab(false), PLAIN, None);
    assert_eq!(app.focus.as_deref(), Some("after"));
    let (_, after) = at(&app, "after");
    assert_eq!(app.visible_rect(after), after);
}

#[test]
fn the_keyboard_moves_the_form_only_as_far_as_the_next_row_needs() {
    let mut rows = vec![Row::heading("first", "First")];
    rows.extend(buttons(30));
    rows.insert(16, Row::heading("second", "Second"));
    let (mut app, _actions) = form(rows, 780, 400);
    let mut previous = 0;
    for _ in 0..30 {
        app.key(Key::Tab(false), PLAIN, None);
        let offset = app.scroll.offset();
        let step = theme::heading_row_extra()
            + 2 * theme::line_height()
            + theme::button_row_extra()
            + 3 * theme::row_gap();
        assert!(
            offset >= previous && offset - previous <= step as usize,
            "from {previous} to {offset}"
        );
        previous = offset;
        let (_, rect) = at(&app, &app.focus.clone().unwrap());
        assert_eq!(app.visible_rect(rect), rect, "the row is wholly in view");
    }
    assert!(previous > 0);
    for _ in 0..29 {
        app.key(Key::Tab(true), PLAIN, None);
        let (_, rect) = at(&app, &app.focus.clone().unwrap());
        assert_eq!(app.visible_rect(rect), rect);
    }
    assert_eq!(app.focus.as_deref(), Some("row-0"));
    assert_eq!(
        app.scroll.offset(),
        0,
        "the heading over the first control comes back with it"
    );
    app.scroll_to(3);
    assert_eq!(app.scroll.offset(), 0, "a row in view moves nothing");
}

#[test]
fn paging_keeps_a_line_and_home_and_end_reach_the_ends() {
    let (mut app, _actions) = form(buttons(60), 780, 400);
    let extent = app.extent();
    app.key(Key::PageDown, PLAIN, None);
    assert_eq!(
        app.scroll.offset(),
        extent.viewport - theme::line_height() as usize
    );
    app.key(Key::PageUp, PLAIN, None);
    assert_eq!(app.scroll.offset(), 0);
    app.key(Key::Field(TextFieldKey::End), PLAIN, None);
    assert_eq!(app.scroll.offset(), extent.furthest());
    let (_, last) = *app.layout().last().unwrap();
    assert_eq!(last.bottom(), app.content_viewport().bottom());
}

#[test]
fn the_thumb_follows_the_pointer_by_the_pixel() {
    let (mut app, _actions) = form(buttons(60), 780, 400);
    let (bar, extent) = (app.scrollbar(), app.extent());
    let x = f64::from(bar.track.x);
    let y = f64::from(bar.thumb.y + 2);
    app.press(x, y);
    assert_eq!(app.scroll.offset(), 0, "taking hold moves nothing");
    let travel = bar.track.height - bar.thumb.height;
    app.pointer_moved(x, y + f64::from(travel / 2));
    let half = app.scroll.offset();
    assert!(half.abs_diff(extent.furthest() / 2) <= extent.furthest() / travel as usize + 1);
    app.pointer_moved(x, y + f64::from(travel));
    assert_eq!(app.scroll.offset(), extent.furthest());
    app.release(x, y);
}

#[test]
fn a_field_or_picker_that_cannot_be_edited_looks_like_the_other_disabled_controls() {
    let mut name = Row::field("name", "Name", "Garden room");
    name.enabled = false;
    let mut when = Row::picker("when", "Starts", "2026-10-14", Kind::Date);
    when.enabled = false;
    let (mut app, _actions) = form(vec![name, when], 780, 400);
    let palette = (app.current_style().palette)();
    let disabled = CheckBoxStyle::standard().disabled_face;
    assert_ne!(disabled, palette.field.face);
    let colours = |app: &App, id: &str| {
        let (index, rect) = at(app, id);
        let row = &app.view.rows[index];
        let label = Rect::new(rect.x, rect.y, rect.width, app.label_height(row));
        (
            label,
            app.field_box(row, rect),
            app.field_text_box(row, rect),
        )
    };
    for enabled in [false, true] {
        for row in &mut app.view.rows {
            row.enabled = enabled;
        }
        let mut bytes = painted(&app);
        for id in ["name", "when"] {
            let (label, area, words) = colours(&app, id);
            assert_eq!(
                pixel(&app, &mut bytes, area.x + 3, area.bottom() - 4),
                if enabled {
                    palette.field.face
                } else {
                    disabled
                },
                "{id} {enabled}"
            );
            for (place, bright, grey) in [
                (label, palette.text, palette.muted),
                (words, palette.field.ink, palette.field.hint),
            ] {
                assert_eq!(holds(&app, &mut bytes, place, bright), enabled, "{id}");
                assert!(enabled || holds(&app, &mut bytes, place, grey), "{id}");
            }
        }
    }
}

#[test]
fn headings_and_warnings_wrap_at_the_size_and_weight_they_are_drawn_in() {
    let _restore = Restore;
    for text_size in [TextSize::default(), TextSize::LARGEST] {
        wear(text_size, false);
        let (app, _actions) = form(
            vec![
                Row::heading("heading", SENTENCE),
                Row::group_heading("group", SENTENCE),
                Row::warning("warning", SENTENCE),
            ],
            400,
            2000,
        );
        for (index, rect) in app.layout() {
            let row = &app.view.rows[index];
            let mut room = rect.width - theme::row_padding() * 2;
            if row.kind == RowKind::Warning {
                room -= theme::choice_inset();
            }
            let lines = app.wrapped_row(row, room);
            assert_eq!(
                app.label_height(row),
                lines.len() as i32 * App::line_of(row),
                "{}: measured as it is drawn",
                row.id
            );
            assert!(lines.len() > 1);
            let pixels = App::words_pixels(row);
            for line in lines {
                let width = if row.kind == RowKind::Warning {
                    app.text.bold().measure(&line, pixels)
                } else {
                    app.text.measure(&line, pixels)
                };
                assert!(width <= room, "{}: {line:?} is cut off", row.id);
            }
        }
        painted(&app);
    }
    assert!(theme::heading_pixels() > 0.0);
}

#[test]
fn an_open_list_or_picker_has_the_pointer_and_nothing_behind_it_lights_up() {
    let options = (0..6)
        .map(|index| DropdownOption::new(format!("program:{index}"), format!("Program {index}")))
        .collect();
    let (mut app, _actions) = form(
        vec![
            Row::dropdown("program", "Opens with", options, Some(0), true),
            Row::check("one", "One", false, true),
            Row::check("two", "Two", false, true),
            Row::check("three", "Three", false, true),
            Row::picker(
                "when",
                "Date and time",
                "2026-10-14 07:30:00",
                Kind::DateTime { seconds: true },
            ),
            Row::number("copies", "Copies", 5, (1, 9), ""),
        ],
        780,
        700,
    );
    let (index, rect) = at(&app, "program");
    let field = app.dropdown_field(index, rect).unwrap();
    let hovered = |app: &mut App, (x, y): (f64, f64)| {
        app.pointer_moved(x, y);
        app.hovered_button_state()
    };
    assert_eq!(
        hovered(&mut app, centre(field)),
        Some(ButtonState::Hovered),
        "a dropdown is pressed like a button"
    );
    let (_, check) = at(&app, "two");
    assert_eq!(hovered(&mut app, centre(check)), Some(ButtonState::Hovered));

    assert!(app.open_dropdown_at("program"));
    let list = app.open_dropdown().unwrap().2;
    let option = crate::shared::combobox::option(&list, 2).unwrap();
    assert_eq!(
        hovered(&mut app, centre(option)),
        Some(ButtonState::Hovered)
    );
    for row in app.view.rows.clone() {
        assert_ne!(app.state(&row), ButtonState::Hovered, "{}", row.id);
    }
    let beside = app
        .layout()
        .into_iter()
        .map(|(_, rect)| centre(rect))
        .find(|(x, y)| !Rect::from(list.frame).holds(*x, *y))
        .expect("a row beside the list");
    assert_eq!(
        hovered(&mut app, beside),
        None,
        "off the list a press only closes it"
    );
    app.key(Key::Escape, PLAIN, None);

    let (index, rect) = at(&app, "when");
    let button = app.picker_button(index, rect).unwrap();
    assert_eq!(
        hovered(&mut app, centre(button)),
        Some(ButtonState::Hovered)
    );
    let words = app.field_text_box(&app.view.rows[index], rect);
    assert_eq!(hovered(&mut app, centre(words)), None, "a line is typed in");
    let (index, rect) = at(&app, "copies");
    let arrows = app.number_layout(&app.view.rows[index], rect).unwrap();
    assert_eq!(
        hovered(&mut app, centre(arrows.up)),
        Some(ButtonState::Hovered)
    );
    assert_eq!(hovered(&mut app, centre(arrows.content)), None);

    assert!(app.open_picker_at("when", Value::now(&TimeZone::local())));
    let (_, layout) = app.open_picker().unwrap();
    let today = layout.area(Target::Today).unwrap();
    assert_eq!(hovered(&mut app, centre(today)), Some(ButtonState::Hovered));
    for row in app.view.rows.clone() {
        assert_ne!(app.state(&row), ButtonState::Hovered, "{}", row.id);
    }
}

#[test]
fn a_dropdown_with_no_answers_is_disabled_everywhere() {
    let (mut app, _actions) = form(
        vec![
            Row::dropdown("printer", "Printer", Vec::new(), None, true)
                .with_placeholder("No printers"),
            Row::button("refresh", "Refresh", true),
        ],
        780,
        400,
    );
    let (index, rect) = at(&app, "printer");
    let field = app.dropdown_field(index, rect).unwrap();
    assert!(!app.enabled(&app.view.rows[index]));
    assert!(!app.dropdown_look(index, field).enabled);
    let command = app
        .command_table()
        .commands
        .into_iter()
        .find(|entry| entry.name == "Choose Printer")
        .expect("the row's command");
    assert!(!command.enabled);
    assert!(!app.run_table_command(command.action));
    let (x, y) = centre(field);
    app.pointer_moved(x, y);
    assert_eq!(app.hovered_button_state(), Some(ButtonState::Disabled));
    app.press(x, y);
    assert!(app.dropdown.is_none());
    app.key(Key::Tab(false), PLAIN, None);
    assert_eq!(app.focus.as_deref(), Some("refresh"), "Tab passes it");
    painted(&app);
}

#[test]
fn a_list_opens_from_its_whole_field_when_the_forms_edge_cut_it_off() {
    let mut rows = buttons(12);
    rows.push(Row::dropdown(
        "program",
        "Opens with",
        vec![DropdownOption::new("program:one", "Text Editor")],
        None,
        true,
    ));
    rows.extend(buttons(12).into_iter().map(|mut row| {
        row.id.push_str("-after");
        row
    }));
    let (mut app, _actions) = form(rows, 780, 400);
    let start = app.measurements().rows[12].start;
    let room = app.content_viewport().height;
    let extent = app.extent();
    // Its words show and its field does not.
    let offset = start + theme::line_height() - room;
    app.scroll.set(offset as usize, extent);
    let (index, rect) = at(&app, "program");
    let field = app.dropdown_field(index, rect).unwrap();
    assert!(app.visible_rect(field).is_empty());
    let (x, y) = (f64::from(rect.x + 4), f64::from(rect.y + 4));
    app.press(x, y);
    assert!(app.open_dropdown().is_some());
    let (index, rect) = at(&app, "program");
    let field = app.dropdown_field(index, rect).unwrap();
    assert_eq!(app.visible_rect(field), field);
}

#[test]
fn a_press_in_a_field_places_the_caret_under_the_pointer_at_any_text_size() {
    let _restore = Restore;
    for text_size in [TextSize::default(), TextSize::LARGEST] {
        wear(text_size, false);
        let (mut app, _actions) = form(
            vec![Row::field("name", "Name", "Garden room").indented()],
            900,
            400,
        );
        let (index, rect) = at(&app, "name");
        let words = app.field_text_box(&app.view.rows[index], rect);
        app.fields.get_mut("name").unwrap().place_caret(0, false);
        for caret in [6, 0, 11, 3] {
            let x = words.x
                + app
                    .text
                    .caret_offset("Garden room", theme::body_pixels(), caret);
            app.press(f64::from(x), f64::from(words.centre_y()));
            assert_eq!(app.fields["name"].caret(), caret, "{text_size:?}");
        }
    }
}

#[test]
fn a_row_that_moved_by_less_than_its_height_is_still_where_it_is_hit() {
    let (mut app, _actions) = form(buttons(40), 780, 400);
    for pixels in [7.0, 13.0, 29.0, -11.0] {
        app.wheel(Wheel::pixels(pixels));
        for (index, rect) in app.layout() {
            let shown = app.visible_rect(rect);
            for y in [shown.y, shown.bottom() - 1] {
                assert_eq!(
                    app.hit(f64::from(shown.x), f64::from(y)),
                    Some(index),
                    "{pixels}"
                );
            }
        }
    }
    // A reply that changes nothing above keeps the form where it was scrolled.
    let offset = app.scroll.offset();
    let mut rows = buttons(40);
    rows[39].label = "Finish".into();
    app.rebuild_presentation(
        View {
            title: app.view.title.clone(),
            rows,
            notice: None,
        },
        None,
    );
    assert_eq!(app.scroll.offset(), offset);
}
