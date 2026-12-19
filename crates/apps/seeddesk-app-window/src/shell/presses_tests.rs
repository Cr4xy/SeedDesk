use super::{PressId, PressUnasked, PressesAre};
use crate::shell::test::TestWindow;
use crate::shell::{PointerEvent, PointerEventKind, Touch, Unoffered, Window, BTN_LEFT};
use crate::test_harness::{open_app, TestApp};
use smithay_client_toolkit::seat::keyboard::Keysym;

#[derive(Default)]
struct Asking {
    asked: Vec<Result<PressId, PressUnasked>>,
    told: Vec<(PressId, bool)>,
}

fn window() -> TestWindow<TestApp<Asking>> {
    open_app(
        "asking-fixture",
        Window::new("Asking", 200, 100),
        TestApp::new(Asking::default())
            .on_pointer(|s, desk, window, event| {
                if matches!(event.kind, PointerEventKind::Press { .. }) {
                    s.asked.push(desk.ask_press_origin(window));
                }
                false
            })
            .on_key(|s, desk, window, _| {
                s.asked.push(desk.ask_press_origin(window));
                false
            })
            .on_press_origin(|s, _, _, press, persons| s.told.push((press, persons))),
    )
}

#[test]
fn each_kind_of_press_is_asked_about_and_answered_once() {
    let mut window = window();
    window.move_to(20.0, 20.0).press(BTN_LEFT).release(BTN_LEFT);
    window.key_down(Keysym::space).key_up(Keysym::space);
    window
        .touch(Touch::Down {
            id: 1,
            serial: 900,
            time: 0,
            position: (30.0, 30.0),
        })
        .touch(Touch::Frame)
        .touch(Touch::Up {
            id: 1,
            serial: 901,
            time: 1,
        });
    let app = window.app();
    let asked: Vec<PressId> = app.asked.iter().map(|asked| asked.unwrap()).collect();
    assert_eq!(asked.len(), 3);
    assert_eq!(
        asked[2],
        PressId(900),
        "a touch is asked about by its own serial"
    );
    assert_eq!(
        app.told,
        asked.iter().map(|press| (*press, true)).collect::<Vec<_>>()
    );
}

#[test]
fn somebody_elses_press_is_told_so_and_an_unanswered_one_is_told_nothing() {
    let mut window = window();
    window.presses_are(PressesAre::SomebodyElses);
    window.move_to(20.0, 20.0).press(BTN_LEFT).release(BTN_LEFT);
    assert_eq!(window.app().told.len(), 1);
    assert!(!window.app().told[0].1);
    window.presses_are(PressesAre::Unanswered);
    window.press(BTN_LEFT).release(BTN_LEFT);
    assert_eq!(window.app().told.len(), 1);
    window.presses_are(PressesAre::ThePersons);
    assert_eq!(window.app().told.len(), 2, "and is, once it is answered");
}

#[test]
fn an_older_desktop_is_not_asked() {
    let mut window = window();
    window.presses_are(PressesAre::Unoffered);
    window.move_to(20.0, 20.0).press(BTN_LEFT).release(BTN_LEFT);
    assert_eq!(
        window.app().asked,
        [Err(PressUnasked::Unoffered(Unoffered::OlderSeedDesk))]
    );
    assert!(window.app().told.is_empty());
}

#[test]
fn what_is_no_press_of_the_seat_cannot_be_asked_about() {
    let mut window = window();
    // The person has just pressed, so there is a genuine serial to borrow.
    window.move_to(20.0, 20.0).press(BTN_LEFT).release(BTN_LEFT);
    window.with(|app, desk| {
        let window = desk.windows[0].id;
        app.asked.push(desk.ask_press_origin(window));
    });
    let id = window.window();
    let shell = &mut window.shell;
    // As an app call or a screen reader presses.
    shell.pointer_event(
        id,
        &PointerEvent {
            position: (20.0, 20.0),
            kind: PointerEventKind::Press {
                time: 0,
                button: BTN_LEFT,
                serial: 0,
            },
        },
    );
    assert_eq!(
        window.app().asked[1..],
        [Err(PressUnasked::NotAPress), Err(PressUnasked::NotAPress)]
    );
    // A repeat of a held key is no press either.
    window.with(|app, _| app.asked.clear());
    let event = smithay_client_toolkit::seat::keyboard::KeyEvent {
        time: 5,
        raw_code: 57,
        keysym: Keysym::space,
        utf8: None,
    };
    window.seat_key(&event, crate::shell::test::NONE, 0, true, true);
    assert_eq!(window.app().asked, [Err(PressUnasked::NotAPress)]);
}

#[test]
fn an_answer_nobody_asked_for_is_nothing() {
    let mut window = window();
    let id = window.window();
    window.shell.press_answered(id, 4, true);
    assert!(window.app().told.is_empty());
}
