//! Drawing a box over the file list through the real windows: what it repaints, what it tells a
//! screen reader, how it scrolls, and where it is not offered.
use crate::shell::test::TestWindow;
use crate::{shell, Browser, Explorer};
use seeddesk_app_file_browser::frames::Damage;
use seeddesk_app_file_browser::layout;
use seeddesk_app_file_browser::shell::{Application, BTN_LEFT};
use seeddesk_app_file_browser::table::Table;
use seeddesk_app_file_browser::test_support::Directory;
use seeddesk_app_file_browser::views::View;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Own,
    OpenSeveral,
    OpenOne,
}

fn open(kind: Kind, scratch: &Directory) -> TestWindow<Explorer> {
    let mut window = TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new(crate::TITLE, 900, 700),
        |desk, window| {
            if kind == Kind::Own {
                let path = scratch.path.clone();
                return Explorer::fixture_open(desk, window, path.clone(), path).expect("a window");
            }
            let mut answering = crate::chooser_window::answering_for_test(&scratch.path);
            answering.chooser.answer_several(kind == Kind::OpenSeveral);
            crate::finish_fixture_listing(&mut answering.chooser.browser);
            answering.resized(900, 700);
            Explorer::start(desk, window, Browser::Answering(Box::new(answering)))
                .expect("a window")
        },
    );
    window.focus(true).advance(Duration::from_secs(1));
    window
}

fn files(count: usize) -> Directory {
    let scratch = Directory::new("marquee-window");
    for index in 0..count {
        scratch.write(format!("file-{index:03}.txt"), "x");
    }
    scratch
}

fn table(window: &TestWindow<Explorer>) -> Table {
    layout::compute(&window.app().app).list.table
}

fn told(window: &mut TestWindow<Explorer>) -> serde_json::Value {
    let id = window.window();
    window.with(|explorer, desk| {
        seeddesk_app_ui::inventory::semantic(|| {
            serde_json::to_value(explorer.inventory(desk, id, u32::MAX))
                .expect("a description is plain data")
        })
    })
}

#[test]
fn a_box_repaints_the_list_alone_and_is_told_once_when_it_is_let_go_of() {
    let scratch = files(4);
    for kind in [Kind::Own, Kind::OpenSeveral] {
        for view in [View::List, View::Grid] {
            let mut window = open(kind, &scratch);
            let id = window.window();
            window.with(|explorer, desk| {
                explorer.app.set_view(view);
                explorer.app.clear_selection();
                desk.redraw(id);
            });
            window.turn().screen_reader();
            let table = table(&window);
            let first = table.row(1);
            window.move_to(
                f64::from(table.body.right() - 8),
                f64::from(table.body.bottom() - 8),
            );
            window.press(BTN_LEFT);
            let (described, before) = (window.described(), told(&mut window));
            for to in [first.bottom() + 30, first.centre_y()] {
                window.move_to(f64::from(first.centre_x()), f64::from(to));
                let Damage::Area(area) = window.repainted() else {
                    panic!("{kind:?} {view:?}: only the list is drawn anew");
                };
                assert_eq!(area.intersect(table.body), area, "{kind:?} {view:?}");
            }
            assert!(window.app().app.drawing_marquee());
            assert_eq!(
                window.described(),
                described,
                "nothing is read out meanwhile"
            );
            assert_eq!(told(&mut window), before);
            window.release(BTN_LEFT);
            assert!(window.described() > described);
            let app = &window.app().app;
            assert!(app.is_selected(1), "{kind:?} {view:?}");
            assert_ne!(told(&mut window), before, "the choice is told now");
            let shown = window.frame();
            assert!(shown == window.repaint(), "and no edge of the box is left");
        }
    }
}

#[test]
fn a_question_for_one_file_draws_no_box() {
    let scratch = files(3);
    let mut window = open(Kind::OpenOne, &scratch);
    let table = table(&window);
    window.drag(
        (
            f64::from(table.body.centre_x()),
            f64::from(table.body.bottom() - 8),
        ),
        (
            f64::from(table.body.centre_x()),
            f64::from(table.row(0).centre_y()),
        ),
        6,
    );
    let app = &window.app().app;
    assert!(!app.drawing_marquee());
    assert!(app.selection_count() <= 1);
}

#[test]
fn held_beyond_the_edge_the_list_moves_as_far_on_every_display() {
    let scratch = files(300);
    let mut reached = Vec::new();
    for millihertz in [60_000, 165_000] {
        let mut window = open(Kind::Own, &scratch);
        window.set_refresh(Some(millihertz));
        let table = table(&window);
        // Below the last entry, at the end of the folder.
        window.with(|explorer, _| explorer.app.scroll_by(isize::MAX));
        window.turn();
        let end = self::table(&window);
        let last = end.row(299);
        assert!(end.body.bottom() > last.bottom() + 1);
        window.move_to(f64::from(last.x + 40), f64::from(last.bottom() + 1));
        window.press(BTN_LEFT);
        window.move_to(
            f64::from(last.x + 40),
            f64::from(table.body.y - 2 * table.row_height),
        );
        let painted = window.painted();
        window.advance(Duration::from_secs(2));
        let moved = end.first - self::table(&window).first;
        reached.push(moved);
        assert!(
            window.painted() - painted <= moved as u64 + 2,
            "a frame for every line and no more"
        );
        // Nobody wakes the window once the pointer is back inside.
        let inside = self::table(&window).row(self::table(&window).first + 3);
        window.move_to(f64::from(last.x + 40), f64::from(inside.centre_y()));
        let stood = self::table(&window).first;
        window.advance(Duration::from_secs(1));
        assert_eq!(self::table(&window).first, stood);
        window.release(BTN_LEFT);
        assert_eq!(window.app().app.selection_count(), 300 - (stood + 3));
    }
    // Two rows beyond the edge pull at twenty lines a second.
    assert!(
        reached.iter().all(|moved| (39..=41).contains(moved)),
        "{reached:?}"
    );
}
