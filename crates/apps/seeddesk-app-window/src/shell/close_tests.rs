//! Closing a window: a close the app was only asked for changes nothing, an
//! accepted one is seen at once, a closed window leaves the screen before the
//! shell forgets it, and an ending process hands out and opens nothing more.

use super::test::TestWindow;
use super::{Window, WindowId};
use crate::test_harness::{open_app, TestApp};

#[derive(Default)]
struct Closing {
    accepts: bool,
    asked: usize,
    after_accepting: Vec<bool>,
    /// Each window the app heard closing, whether the shell still held it
    /// then, and whether its roles were already gone.
    closed: Vec<(WindowId, bool, bool)>,
}

fn open(accepts: bool) -> TestWindow<TestApp<Closing>> {
    open_app(
        "close-probe",
        Window::new("Close probe", 64, 48),
        TestApp::new(Closing {
            accepts,
            ..Closing::default()
        })
        .on_paint(|_, _, frame| frame.pixels().fill(0x40))
        .on_close_requested(|s, desk, window| {
            s.asked += 1;
            if s.accepts {
                desk.close(window);
                s.after_accepting
                    .push(desk.state(window).is_some_and(|state| state.closing));
            }
        })
        .on_window_closed(|s, desk, window| {
            s.closed.push((
                window,
                desk.state(window).is_some(),
                desk.retired.contains(&window),
            ));
        }),
    )
}

#[test]
fn a_close_the_app_refuses_leaves_the_window_open_and_drawing() {
    let mut test = open(false);
    let window = test.window();
    test.ask_to_close();
    assert_eq!(test.app().asked, 1);
    assert!(test.is_open(window), "only an accepted close closes");
    assert!(test.app().closed.is_empty());
    assert!(test.desk().retired.is_empty());
    let painted = test.painted();
    test.with(|_, desk| desk.redraw(window));
    assert!(test.painted() > painted, "a window still open still draws");
}

#[test]
fn an_accepted_close_is_seen_at_once_and_the_window_leaves_the_screen_before_it_is_forgotten() {
    let mut test = open(true);
    let first = test.window();
    let second = test.with(|_, desk| {
        desk.open(Window::new("Second", 64, 48))
            .expect("a second window")
    });
    test.point_into(second).ask_to_close();
    assert_eq!(
        test.app().after_accepting,
        [true],
        "closing is published inside the callback that accepted it"
    );
    assert_eq!(
        test.app().closed,
        [(second, true, false)],
        "the app hears of the close while the shell still holds the window, before its roles go"
    );
    assert_eq!(
        test.desk().retired,
        [second],
        "its roles went once, before the shell forgot it"
    );
    assert!(test.desk().state(second).is_none());
    assert!(!test.is_open(second));
    assert!(test.is_open(first), "the other window stays");
}

#[test]
fn an_ending_process_closes_every_window_and_opens_or_hands_out_none() {
    let mut test = open(true);
    let first = test.window();
    let desk = &mut test.shell.desk;
    desk.begin_terminal_close();
    assert!(desk.windows.iter().all(|state| state.closing));
    assert!(desk.native_lease(first).is_none());
    assert!(desk.target(first).is_none());
    assert!(
        desk.open(Window::new("Late", 64, 48)).is_err(),
        "no window opens while the app winds down"
    );
}
