use super::*;
use crate::test_helpers::{
    fixture_app, measured_entry, new_chooser, rect_centre, render_pixels, seeded_app, Directory,
};
use seeddesk_app_ui::CursorShape;

#[track_caller]
fn window(name: &str) -> (Directory, App) {
    let (home, mut app) = seeded_app(name, &["folder"], &[("a.txt", b"a"), ("b.txt", b"bb")]);
    app.resized(1000, 600);
    (home, app)
}

fn line(app: &App, divider: usize) -> (f64, f64) {
    rect_centre(app.layout_now().list.table.dividers[divider])
}

fn width(app: &App, column: usize) -> i32 {
    app.layout_now().list.table.spans[column].1
}

/// Take hold of the line after a column and let go of it `by` further on.
fn drag(app: &mut App, divider: usize, by: i32, time: u32) {
    let (x, y) = line(app, divider);
    app.pointer_moved(x, y);
    assert_eq!(app.hovered(), Some(Target::ColumnDivider(divider)));
    assert!(app.press());
    app.pointer_moved(x + f64::from(by), y);
    app.release(time);
}

#[test]
fn a_dragged_line_resizes_the_columns_beside_it_and_a_double_click_puts_them_back() {
    let (_home, mut app) = window("column-drag");
    let (name, size, modified) = (width(&app, 0), width(&app, 1), width(&app, 2));
    let (x, y) = line(&app, 1);
    assert_eq!(app.cursor(), CursorShape::Default);
    app.pointer_moved(x, y);
    assert_eq!(app.cursor(), CursorShape::ColumnResize);
    let order = app.sort;
    app.press();
    assert!(app.pointer_moved(x + 30.0, y));
    assert_eq!(
        (width(&app, 1), width(&app, 2)),
        (size + 30, modified - 30),
        "the two columns beside the line share their width out anew"
    );
    let pixels = render_pixels(&app, true);
    assert!(crate::test_helpers::carries_colour(
        &pixels,
        &app,
        app.layout_now().list.table.dividers[1].inset(-1),
        crate::theme::row_focused(),
    ));
    // However far the pointer runs, each keeps the least it can be, and the
    // pointer keeps its shape beyond the list.
    app.pointer_moved(5.0, 590.0);
    assert_eq!(app.cursor(), CursorShape::ColumnResize);
    assert!(width(&app, 1) > 0 && width(&app, 2) > 0);
    app.pointer_moved(x + 30.0, y);
    app.release(100);
    assert_eq!(app.sort, order, "a line is no heading");
    assert_eq!(width(&app, 1), size + 30);

    // Between the name and the size, only the size has a width of its own.
    drag(&mut app, 0, -50, 2_000);
    assert_eq!(width(&app, 0), name - 50);
    assert_eq!(width(&app, 1), size + 80);

    for time in [10_000, 10_200] {
        drag(&mut app, 1, 0, time);
    }
    assert_eq!(
        (width(&app, 0), width(&app, 1), width(&app, 2)),
        (name, size, modified)
    );
}

#[test]
fn a_chosen_width_is_written_down_when_the_line_is_let_go_of_and_only_then() {
    let (home, mut app) = window("column-kept");
    let file = home.join("state/preferences.json");
    let memory = crate::preferences::Memory::at(&file);
    app.remember_preferences_in(&memory);
    let size = width(&app, 1);

    drag(&mut app, 0, 0, 100);
    memory.finish_for_test();
    assert!(!file.exists(), "a click on a line chooses nothing");

    let (x, y) = line(&app, 0);
    app.pointer_moved(x, y);
    app.press();
    for by in 1..40 {
        app.pointer_moved(x - f64::from(by), y);
    }
    memory.finish_for_test();
    assert!(!file.exists(), "nothing is written while the line moves");
    app.release(2_000);
    memory.finish_for_test();
    let kept = memory.recall();
    assert_eq!(kept.column_width(Column::Size), Some(size + 39));
    assert_eq!(kept.column_width(Column::Modified), None);

    // Another window and a file question open with it.
    let mut next = fixture_app(&home.path);
    next.resized(1000, 600);
    next.remember_preferences_in(&memory);
    assert_eq!(width(&next, 1), size + 39);
    let mut chooser = new_chooser(crate::chooser::Purpose::Open, &home.path);
    chooser.browser.remember_preferences_in(&memory);
    chooser.lay_out(Rect::new(0, 0, 1000, 700));
    assert_eq!(width(&chooser.browser, 1), size + 39);

    for time in [10_000, 10_200] {
        drag(&mut app, 0, 0, time);
    }
    memory.finish_for_test();
    assert_eq!(memory.recall().column_width(Column::Size), None);
    assert_eq!(width(&app, 1), size);
}

#[test]
fn a_file_question_resizes_columns_and_keeps_the_cursor() {
    let home = Directory::new("column-chooser");
    home.write("a.txt", "a");
    let mut chooser = new_chooser(crate::chooser::Purpose::Open, &home.path);
    chooser.lay_out(Rect::new(0, 0, 1000, 700));
    let size = width(&chooser.browser, 1);
    let (x, y) = line(&chooser.browser, 0);
    let at = |by: i32| Some((x as i32 + by, y as i32));
    chooser.pointer_moved(at(0));
    assert_eq!(chooser.cursor(), CursorShape::ColumnResize);
    chooser.press();
    chooser.pointer_moved(at(-25));
    chooser.pointer_moved(Some((x as i32 - 25, 699)));
    assert_eq!(chooser.cursor(), CursorShape::ColumnResize);
    chooser.release(100);
    assert_eq!(width(&chooser.browser, 1), size + 25);
    assert_ne!(chooser.cursor(), CursorShape::ColumnResize);
}

#[test]
fn only_the_list_has_lines_to_drag() {
    let (_home, mut app) = window("column-views");
    for view in [View::Preview, View::Grid] {
        app.set_view(view);
        assert!(app.layout_now().list.table.dividers.is_empty());
    }
}

#[test]
fn the_size_column_holds_a_folder_s_mark_before_the_widest_size() {
    let (home, mut app) = window("column-size");
    let folder = home.join("folder");
    let generation = app.generation().load(std::sync::atomic::Ordering::Relaxed);
    for remembered in [false, true] {
        for bytes in [u64::MAX, 888_800_000_000, 999] {
            let mut measured = measured_entry(folder.clone(), bytes, 1, false, generation);
            measured.remembered = remembered;
            app.folders.insert(folder.clone(), measured);
            let said = app.size_text(app.entry_named("folder"));
            assert!(said.starts_with(if remembered { APPROXIMATELY } else { AT_LEAST }));
            let room = width(&app, 1) - crate::theme::role_padding() * 2;
            assert!(
                app.text.measure(&said, crate::theme::text_size()) <= room,
                "{said} fits"
            );
        }
    }
}
