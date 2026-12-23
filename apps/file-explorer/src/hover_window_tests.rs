//! What a moving pointer repaints in File Explorer's own window and in the one that answers
//! another program's file question, and that it tells a screen reader nothing.
use crate::shell::test::TestWindow;
use crate::{shell, Browser, Explorer};
use seeddesk_app_file_browser::canvas::Canvas;
use seeddesk_app_file_browser::frames::Damage;
use seeddesk_app_file_browser::geom::Rect;
use seeddesk_app_file_browser::layout;
use seeddesk_app_file_browser::shell::{Application, WindowId};
use seeddesk_app_file_browser::test_support::Directory;
use std::time::Duration;

fn files() -> Directory {
    let scratch = Directory::new("hover-window");
    for name in ["alpha.txt", "beta.txt", "gamma.txt", "delta.txt"] {
        scratch.write(name, "x");
    }
    scratch
}

fn own(scratch: &Directory) -> TestWindow<Explorer> {
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new(crate::TITLE, 900, 700),
        |desk, window| {
            Explorer::fixture_open(desk, window, scratch.path.clone(), scratch.path.clone())
                .expect("a window")
        },
    )
}

fn answering(scratch: &Directory) -> TestWindow<Explorer> {
    let mut answering = crate::chooser_window::answering_for_test(&scratch.path);
    crate::finish_fixture_listing(&mut answering.chooser.browser);
    answering.resized(900, 700);
    TestWindow::open(
        seeddesk_app_ui::this_application!(),
        shell::Window::new("Open", 900, 700),
        |desk, window| {
            Explorer::start(desk, window, Browser::Answering(Box::new(answering)))
                .expect("a window")
        },
    )
}

fn rows(window: &TestWindow<Explorer>) -> Vec<Rect> {
    layout::compute(&window.app().app)
        .list
        .rows
        .iter()
        .map(|(row, _)| *row)
        .collect()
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
fn in_both_windows_a_pointer_repaints_the_rows_it_crosses_and_says_nothing() {
    let scratch = files();
    for open in [own, answering] {
        let mut window = open(&scratch);
        // A window that has just appeared takes no input for a moment.
        window.focus(true).advance(Duration::from_secs(1));
        window.screen_reader();
        let rows = rows(&window);
        assert!(rows.len() >= 4);
        let covers = |area: Damage, row: Rect| match area {
            Damage::Area(area) => row.intersect(area) == row,
            _ => false,
        };
        window.hover(rows[1]);
        let (described, before) = (window.described(), told(&mut window));
        window.hover(rows[2]);
        let crossed = window.repainted();
        assert!(covers(crossed, rows[1]) && covers(crossed, rows[2]));
        assert!(!covers(crossed, rows[0]) && !covers(crossed, rows[3]));

        window.leave();
        let left = window.repainted();
        assert!(
            covers(left, rows[2]) && !covers(left, rows[1]),
            "leaving puts out the one row that was lit: {left:?}"
        );
        assert_eq!(told(&mut window), before);
        assert_eq!(window.described(), described, "nothing new is read out");
        let shown = window.frame();
        assert!(shown == window.repaint(), "and nothing lit is left behind");
    }
}

#[test]
fn the_shell_alone_paints_the_command_buttons() {
    let scratch = files();
    for open in [own, answering] {
        let mut window = open(&scratch);
        window.repaint();
        let buttons = |window: &TestWindow<Explorer>| {
            window
                .shown_lines()
                .iter()
                .filter(|(line, _)| line == "Actions")
                .count()
        };
        assert_eq!(buttons(&window), 1, "one set of buttons, painted once");
        // With a question in front the shell keeps its toolbar back, and the
        // buttons behind the question are the browser's own to paint.
        let id: WindowId = window.window();
        window.with(|explorer, desk| {
            explorer.app.window_command(
                seeddesk_app_file_browser::app::ContextMenuAction::NewFolder as u32,
            );
            desk.redraw(id);
        });
        window.turn();
        assert!(window.app().app.dialog.is_some());
        assert!(window.app().command_toolbar(id).is_none());
        assert_eq!(buttons(&window), 1, "and they stay while it stands");
    }
}

#[test]
fn a_browser_in_no_shell_paints_its_own_buttons() {
    let scratch = files();
    let window = own(&scratch);
    let mut browser = crate::browser(
        seeddesk_app_file_browser::text::Text::new().unwrap(),
        scratch.path.clone(),
        scratch.path.clone(),
        &crate::Kept::default(),
    );
    browser.resized(900, 700);
    let paint = |browser: &seeddesk_app_file_browser::app::App| {
        let mut bytes = vec![0; 900 * 700 * 4];
        seeddesk_app_file_browser::paint::frame(&mut Canvas::new(&mut bytes, 900, 700, 1), browser);
        bytes
    };
    let with = paint(&browser);
    browser.host_paints_commands = true;
    assert!(with != paint(&browser));
    assert!(window.app().app.host_paints_commands);
}
