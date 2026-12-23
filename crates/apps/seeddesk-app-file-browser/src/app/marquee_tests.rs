use super::*;
use crate::test_helpers::{control, plain, seeded_app, shift, Directory};
use crate::views::View;

/// A folder of so many files, chosen from in `view`, through the listing model like any local
/// folder or through the rows Trash and network places hand over whole.
fn folder(view: View, files: usize, model: bool) -> (Directory, App) {
    let (directory, mut app) = if model {
        super::super::listing_ui_tests::window(files, 4096)
    } else {
        let names: Vec<String> = (0..files).map(|n| format!("item-{n:05}.txt")).collect();
        let files: Vec<(&str, &[u8])> = names
            .iter()
            .map(|name| (name.as_str(), &b"x"[..]))
            .collect();
        seeded_app("marquee", &[], &files)
    };
    assert_eq!(app.uses_listing_model(), model);
    app.resized(760, 640);
    app.set_view(view);
    app.clear_selection();
    app.set_control_clock_for_test(Instant::now());
    work(&mut app);
    (directory, app)
}

/// Let the worker answer until nothing is asked for any more.
fn work(app: &mut App) {
    super::super::listing_ui_tests::pump_with_visible_work(app, 4000);
}

fn at(app: &mut App, x: i32, y: i32) -> Damage {
    app.move_pointer(f64::from(x), f64::from(y))
}

fn draw(app: &mut App, from: (i32, i32), to: (i32, i32), modifiers: TextFieldModifiers) {
    at(app, from.0, from.1);
    app.press_with_modifiers(modifiers);
    at(app, to.0, to.1);
}

fn chosen(app: &App) -> Vec<usize> {
    (0..app.row_count())
        .filter(|index| app.is_selected(*index))
        .collect()
}

fn drawn(app: &App) -> Vec<usize> {
    (0..app.row_count())
        .filter(|index| app.drawn_selected(*index))
        .collect()
}

/// Where the list is empty below its last entry, and where the box ends on the row `to`.
fn below(app: &App, to: usize) -> ((i32, i32), (i32, i32)) {
    let table = layout::table(app);
    let end = table.row(to);
    (
        (table.body.x + table.body.width / 2, table.body.bottom() - 4),
        (end.x + 10, end.y + end.height / 2),
    )
}

#[test]
fn a_box_replaces_adds_to_or_flips_the_choice_in_lists_of_either_kind() {
    for model in [true, false] {
        for view in [View::List, View::Preview] {
            let (_directory, mut app) = folder(view, 5, model);
            let (from, to) = below(&app, 3);
            app.select(0);
            work(&mut app);

            draw(&mut app, from, to, plain());
            assert!(app.drawing_marquee());
            assert_eq!(drawn(&app), [3, 4], "{view:?}, model {model}");
            assert_eq!(
                chosen(&app),
                [0],
                "nothing is chosen before the button is up"
            );
            app.release(1);
            work(&mut app);
            assert_eq!(chosen(&app), [3, 4]);
            assert_eq!(app.selected, Some(3), "the keys go on from the pointer");

            // Shift adds, and what the box leaves again goes back to how it was.
            let (_, further) = below(&app, 1);
            draw(&mut app, from, further, shift());
            assert_eq!(drawn(&app), [1, 2, 3, 4]);
            let (_, nearer) = below(&app, 2);
            at(&mut app, nearer.0, nearer.1);
            assert_eq!(drawn(&app), [2, 3, 4]);
            app.release(2);
            work(&mut app);
            assert_eq!(chosen(&app), [2, 3, 4]);

            draw(&mut app, from, further, control());
            assert_eq!(drawn(&app), [1]);
            app.release(3);
            work(&mut app);
            assert_eq!(chosen(&app), [1]);

            // What is done to single entries next stands on what the box chose.
            app.toggle_selection(4);
            app.toggle_selection(1);
            work(&mut app);
            assert_eq!(chosen(&app), [4]);
        }
    }
}

#[test]
fn two_boxes_and_a_click_before_the_worker_answers_add_up() {
    let (_directory, mut app) = folder(View::List, 6, true);
    let (from, to) = below(&app, 3);
    draw(&mut app, from, to, plain());
    app.release(1);
    let (_, to) = below(&app, 1);
    draw(&mut app, from, to, control());
    app.release(2);
    app.toggle_selection(5);
    assert_eq!(chosen(&app), [1, 2, 5], "as shown at once");
    work(&mut app);
    assert_eq!(chosen(&app), [1, 2, 5], "and as the worker made it");
    assert_eq!(app.selection_count(), 3);
    assert_eq!(
        app.selections()
            .map(|entry| entry.name.clone())
            .collect::<Vec<_>>(),
        ["item-00001.txt", "item-00002.txt", "item-00005.txt"]
    );
}

#[test]
fn a_box_over_tiles_takes_only_the_columns_it_touches() {
    let (_directory, app) = folder(View::Grid, 1, true);
    let across = layout::table(&app).across;
    assert!(across >= 3, "{across} tiles side by side");
    // Two full lines and one tile: the rest of the third line is empty.
    let (_directory, mut app) = folder(View::Grid, across * 2 + 1, true);
    let table = layout::table(&app);
    let empty = table.row(across * 3 - 1);
    let end = table.row(across * 2 - 2);
    draw(
        &mut app,
        (empty.centre_x(), empty.y + 20),
        (end.centre_x(), end.bottom() - 4),
        plain(),
    );
    let expected = [across * 2 - 2, across * 2 - 1];
    assert_eq!(drawn(&app), expected);
    app.release(1);
    work(&mut app);
    assert_eq!(chosen(&app), expected);
}

#[test]
fn a_click_still_clears_and_a_dragged_row_is_still_carried() {
    let (_directory, mut app) = folder(View::List, 3, true);
    app.select(1);
    work(&mut app);
    let (from, _) = below(&app, 0);
    draw(&mut app, from, (from.0 + 1, from.1 + 1), plain());
    assert!(!app.drawing_marquee(), "a hand is never quite still");
    app.release(1);
    work(&mut app);
    assert!(chosen(&app).is_empty());

    // With Shift or Ctrl a click on nothing leaves the choice as it is.
    app.select(1);
    work(&mut app);
    draw(&mut app, from, from, control());
    app.release(2);
    work(&mut app);
    assert_eq!(chosen(&app), [1]);

    let row = layout::table(&app).row(1);
    draw(&mut app, (row.x + 20, row.centre_y()), from, plain());
    assert!(app.marquee.is_none() && app.listing.drag.is_some());
}

#[test]
fn escape_and_a_question_take_the_box_away_and_keep_the_choice() {
    let (_directory, mut app) = folder(View::List, 5, true);
    app.select(0);
    work(&mut app);
    let (from, to) = below(&app, 2);
    draw(&mut app, from, to, plain());
    assert!(app.window_key(Key::Escape, plain(), None).0);
    assert!(!app.drawing_marquee());
    app.release(1);
    work(&mut app);
    assert_eq!(chosen(&app), [0]);
    // Nothing is drawn where one answer is taken.
    app.allow_marquee(false);
    draw(&mut app, from, to, plain());
    assert!(!app.drawing_marquee());
    app.release(2);
    work(&mut app);
    assert_eq!(chosen(&app), [0]);
}

#[test]
fn a_box_drawn_past_the_edge_scrolls_by_time_and_keeps_what_it_passed() {
    for model in [true, false] {
        for frame in [Duration::from_micros(16_667), Duration::from_micros(6_061)] {
            let (_directory, mut app) = folder(View::List, 200, model);
            let table = layout::table(&app);
            app.scroll.set(table.extent().furthest(), table.extent());
            work(&mut app);
            // The list is full, so its empty part is made by the end of the last page.
            let table = layout::table(&app);
            let last = table.row(app.row_count() - 1);
            let from = (last.x + 30, last.bottom() + 1);
            assert!(table.body.holds(f64::from(from.0), f64::from(from.1)));
            let above = (from.0, table.body.y - table.row_height);
            draw(&mut app, from, above, plain());
            let first = table.first;
            assert_eq!(drawn(&app).first(), None.or(Some(&first)));

            let mut now = app.control_now();
            let began = now;
            let mut frames = 0;
            while app.scroll.offset() > 20 {
                let wait = app.marquee_wait(now).expect("the pointer still pulls");
                assert!(wait <= frame.max(crate::animation::frame()));
                now += wait.max(frame);
                app.advance_marquee(now);
                frames += 1;
                assert!(frames < 10_000);
            }
            work(&mut app);
            // One row beyond the edge pulls at twelve lines a second whatever the display does.
            let expected = (first - 20) as f64 / 12.0;
            let took = now.duration_since(began).as_secs_f64();
            assert!((took - expected).abs() < 0.2, "{took} s, not {expected} s");

            // Back inside, the list stands still, and everything passed is in the box.
            let table = layout::table(&app);
            let row = table.row(table.first + 2);
            at(&mut app, from.0, row.centre_y());
            assert_eq!(app.marquee_wait(now), None);
            let top = table.first + 2;
            app.release(1);
            work(&mut app);
            assert_eq!(app.selection_count(), 200 - top, "model {model}");
            assert!(app.is_selected(top) && !app.is_selected(top - 1));
        }
    }
}

#[test]
fn the_list_stops_at_its_ends_and_the_wheel_moves_under_the_box() {
    let (_directory, mut app) = folder(View::List, 40, true);
    let table = layout::table(&app);
    app.scroll.set(table.extent().furthest(), table.extent());
    work(&mut app);
    let table = layout::table(&app);
    let last = table.row(39);
    let from = (last.x + 30, last.bottom() + 1);
    draw(&mut app, from, (from.0, table.body.bottom() + 50), plain());
    let now = app.control_now();
    assert_eq!(app.marquee_wait(now), None, "there is nothing further down");
    let inside = table.row(table.first + 1);
    at(&mut app, from.0, inside.centre_y());
    let before = drawn(&app).len();
    app.scroll_wheel(crate::scroll_view::Wheel::notches(-1));
    work(&mut app);
    assert_eq!(
        drawn(&app).len() + app.row_count().saturating_sub(40),
        before + app.view.wheel_rows() as usize
    );
}

#[test]
fn the_box_stands_out_in_every_view_with_and_without_high_contrast() {
    use crate::test_helpers::{pixel_at, render_pixels};
    use seeddesk_ui::appearance::{self, contrast_ratio};
    let channels = |colour: u32| {
        let [_, red, green, blue] = colour.to_be_bytes();
        [red, green, blue]
    };
    let before = appearance::current();
    for high_contrast in [false, true] {
        let mut snapshot = before.clone();
        snapshot.preferences.high_contrast = high_contrast;
        appearance::adopt(snapshot);
        for view in [View::List, View::Grid] {
            let (_directory, mut app) = folder(view, 7, true);
            let table = layout::table(&app);
            let end = table.row(if view == View::Grid { 1 } else { 3 });
            draw(
                &mut app,
                (table.body.right() - 6, table.body.bottom() - 6),
                (end.x + 12, end.y + 6),
                plain(),
            );
            let area = app.marquee_box(&table).unwrap();
            assert!(table.body.holds(f64::from(area.x), f64::from(area.y)));
            let pixels = render_pixels(&app, true);
            let at = |x: i32, y: i32| channels(pixel_at(&pixels, &app, x, y));
            // The left edge, against the ground beside it, over an entry and over nothing.
            let touched = table.row(if view == View::Grid { 1 } else { 4 });
            for y in [touched.centre_y(), area.bottom() - 12] {
                let ratio = contrast_ratio(at(area.x, y), at(area.x - 3, y));
                assert!(ratio >= 3.0, "{view:?}, {high_contrast}: {ratio} at {y}");
                assert_ne!(at(area.x + 8, y), at(area.x, y), "what is inside is seen");
            }
        }
    }
    appearance::adopt(before);
}
