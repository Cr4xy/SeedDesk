//! What the shell decides without a compositor: how a key is read, how long
//! the loop may wait, what a frame hands its painter, what a drag offers, and
//! what a new layout asks of the windows.

use std::time::Duration;

use seeddesk_app_ui::clipboard::Want;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};

use super::{relayout, shortest, BufferScale, Drag, DropWish, Frame, Key, NoFields, WindowId};
use crate::field_input::Host;
use crate::frames::Damage;
use crate::geom::Rect;
use crate::keys;
use crate::test_harness::{open_app, SingleField, TestApp, TestHost, MONO_8};

fn event(keysym: Keysym, utf8: Option<&str>) -> KeyEvent {
    KeyEvent {
        time: 1,
        raw_code: 28,
        keysym,
        utf8: utf8.map(str::to_owned),
    }
}

fn key(event: &KeyEvent, repeat: bool) -> Key<'_> {
    Key {
        event,
        command: None,
        modifiers: keys::modifiers(Modifiers::default()),
        seat: Modifiers::default(),
        repeat,
    }
}

#[test]
fn a_key_reads_as_every_window_reads_one() {
    let enter = event(Keysym::Return, Some("\r"));
    assert_eq!(key(&enter, false).pressed(), Some((keys::Key::Enter, None)));
    let letter = event(Keysym::a, Some("a"));
    assert_eq!(
        key(&letter, false).pressed(),
        Some((keys::Key::Character, Some("a".to_owned())))
    );
    assert_eq!(key(&letter, false).press().letter, Some('a'));
    let space = event(Keysym::space, Some(" "));
    assert_eq!(
        key(&space, false).pressed(),
        Some((keys::Key::Character, Some(" ".to_owned()))),
        "a space is typed"
    );
    assert_eq!(key(&space, false).press().named, None);
    assert_eq!(
        key(&space, false).press_as_command().named,
        Some(keys::Key::Space),
        "unless the window's commands are keys"
    );
    assert_eq!(key(&letter, false).typed(), Some("a".to_owned()));
    let shift = event(Keysym::Shift_L, None);
    assert_eq!(
        key(&shift, false).pressed(),
        None,
        "a modifier on its own is no key a window acts on"
    );
}

struct CommandProbe {
    field: SingleField,
    undo: usize,
    observed: Vec<(u32, u32, Option<String>, Option<String>)>,
}

fn open_command_probe() -> super::test::TestWindow<TestApp<CommandProbe>> {
    open_app(
        "command-probe",
        super::Window::new("Probe", 200, 40),
        TestApp::new(CommandProbe {
            field: SingleField::new(Rect::new(0, 0, 200, 20), 12.0, &MONO_8).with_text("seed"),
            undo: 0,
            observed: Vec::new(),
        })
        .on_fields(|s, _| TestHost::Single(&mut s.field))
        .on_key(|s, _, _, key| {
            s.observed.push((
                key.keysym(),
                key.command_keysym(),
                key.utf8().map(str::to_owned),
                key.typed(),
            ));
            if crate::commands::Shortcut::letter('z')
                .ctrl()
                .matches(&key.press(), key.command_keysym())
            {
                s.undo += 1;
            }
            false
        }),
    )
}

#[test]
fn configured_commands_reach_native_actions_and_fields_while_literal_russian_stays_russian() {
    use smithay_client_toolkit::seat::keyboard::RawModifiers;
    use xkbcommon::xkb;

    let mut window = open_command_probe();
    window.with(|_, desk| desk.command_keymap_changed(keys::test::US_RU));
    let ctrl = window.with(|_, desk| {
        let state = desk.command_state.as_ref().unwrap();
        1 << state.get_keymap().mod_get_index(xkb::MOD_NAME_CTRL)
    });
    window.with(|_, desk| {
        desk.command_modifiers_changed(
            RawModifiers {
                depressed: ctrl,
                ..RawModifiers::default()
            },
            1,
        );
    });
    let russian = KeyEvent {
        raw_code: 44,
        ..event(Keysym::Cyrillic_ya, Some("я"))
    };
    let held = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    window.seat_key(&russian, held, 1, true, false);
    assert_eq!(window.undo, 1);
    assert_eq!(
        window.observed,
        vec![(
            Keysym::Cyrillic_ya.raw(),
            Keysym::z.raw(),
            Some("я".to_owned()),
            Some("z".to_owned())
        )]
    );

    window.with(|app, desk| {
        app.field.active = true;
        desk.command_modifiers_changed(RawModifiers::default(), 1);
    });
    window.seat_key(&russian, Modifiers::default(), 1, true, false);
    assert_eq!(window.field.text(), "seedя");
    window.with(|_, desk| {
        desk.command_modifiers_changed(
            RawModifiers {
                depressed: ctrl,
                ..RawModifiers::default()
            },
            1,
        );
    });
    window.seat_key(&russian, held, 1, true, false);
    assert_eq!(
        window.field.text(),
        "seed",
        "the actual field consumed Ctrl+Z"
    );
    assert_eq!(window.undo, 1, "field Undo did not fall through to the app");

    // A replacement map retires the old correspondence. There is no per-key
    // cache carrying z into a map that now supplies y at that same key.
    window.with(|app, desk| {
        app.field.active = false;
        desk.command_keymap_changed(&keys::test::US_RU.replace("[z,Z,", "[y,Y,"));
        desk.command_modifiers_changed(
            RawModifiers {
                depressed: ctrl,
                ..RawModifiers::default()
            },
            1,
        );
    });
    window.seat_key(&russian, held, 1, true, false);
    assert_eq!(window.undo, 1);
    assert_eq!(window.observed.last().unwrap().1, Keysym::y.raw());
}

#[test]
fn configured_commands_keep_the_supplied_map_across_keyboard_focus_return() {
    use smithay_client_toolkit::seat::keyboard::RawModifiers;
    use xkbcommon::xkb;

    let mut window = open_command_probe();
    window.with(|_, desk| desk.command_keymap_changed(keys::test::US_RU));
    window.focus(false).focus(true);
    window.with(|_, desk| {
        let state = desk
            .command_state
            .as_ref()
            .expect("focus retains the keymap");
        let ctrl = 1 << state.get_keymap().mod_get_index(xkb::MOD_NAME_CTRL);
        desk.command_modifiers_changed(
            RawModifiers {
                depressed: ctrl,
                ..RawModifiers::default()
            },
            1,
        );
    });
    let russian = KeyEvent {
        raw_code: 44,
        ..event(Keysym::Cyrillic_ya, Some("я"))
    };
    window.seat_key(
        &russian,
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
        1,
        true,
        false,
    );
    assert_eq!(window.undo, 1);
    assert_eq!(window.observed.last().unwrap().1, Keysym::z.raw());
    assert_eq!(window.observed.last().unwrap().2.as_deref(), Some("я"));
}

#[test]
fn enter_and_escape_answer_once_however_long_they_are_held() {
    let enter = event(Keysym::Return, Some("\r"));
    let escape = event(Keysym::Escape, None);
    let backspace = event(Keysym::BackSpace, None);
    let letter = event(Keysym::a, Some("a"));
    assert!(key(&enter, false).acts(), "a press always acts");
    assert!(!key(&enter, true).acts());
    assert!(!key(&escape, true).acts());
    assert!(
        key(&backspace, true).acts(),
        "a held Backspace keeps erasing"
    );
    assert!(key(&letter, true).acts(), "a held letter keeps typing");
}

#[test]
fn the_loop_waits_for_the_soonest_thing_anyone_asked_for() {
    assert_eq!(
        shortest([None, None]),
        None,
        "nothing asked: the bound decides"
    );
    assert_eq!(
        shortest([
            Some(Duration::from_millis(500)),
            None,
            Some(Duration::from_millis(40)),
        ]),
        Some(Duration::from_millis(40))
    );
    assert_eq!(
        shortest([Some(Duration::from_millis(40)), Some(Duration::ZERO)]),
        Some(Duration::ZERO),
        "a window due to be drawn is not waited past"
    );
}

#[test]
fn a_frame_hands_its_painter_what_has_to_be_painted() {
    let mut pixels = vec![0_u8; 40 * 20 * 4];
    let area = Rect::new(2, 3, 4, 5);
    {
        let mut frame = Frame::new(&mut pixels, (40, 20), 2, Damage::Area(area), None);
        assert_eq!(
            frame.logical(),
            (20, 10),
            "the logical size is the buffer's over the scale"
        );
        assert_eq!(frame.repaint(), Damage::Area(area));
        assert!(!frame.is_whole());
        frame.canvas().fill(Rect::new(0, 0, 20, 10), 0xffff_ffff);
    }
    // The canvas is clipped to the damaged box, in buffer pixels at the
    // window's scale.
    let lit = |x: usize, y: usize| pixels[(y * 40 + x) * 4] == 0xff;
    assert!(lit(4, 6), "inside the box, at twice its logical position");
    assert!(lit(11, 15));
    assert!(!lit(3, 6), "left of it");
    assert!(!lit(12, 15), "right of it");
    assert!(!lit(4, 16), "below it");
    let frame = Frame::new(&mut pixels, (40, 20), 2, Damage::Everything, None);
    assert!(frame.is_whole(), "a frame with no box is painted whole");
}

#[test]
fn a_drop_takes_the_best_form_it_is_offered_or_nothing() {
    let offered = vec!["text/plain".to_owned(), "text/uri-list".to_owned()];
    let files = Want::new(&["text/uri-list"], 1024);
    assert_eq!(
        DropWish::copy_of(files, &offered),
        Some(DropWish::copy("text/uri-list"))
    );
    let pictures = Want::new(&["image/png"], 1024);
    assert_eq!(DropWish::copy_of(pictures, &offered), None);
    let moving = DropWish::moving("application/x-tab");
    assert_eq!(moving.actions, super::DndAction::Move);
}

#[test]
fn a_carried_drag_hands_over_exactly_the_form_asked_for() {
    let drag = Drag::new(
        vec![
            ("text/uri-list".to_owned(), b"file:///a\r\n".to_vec()),
            ("text/plain".to_owned(), b"/a".to_vec()),
        ],
        super::DndAction::Copy,
    )
    .icon(32, 32);
    assert_eq!(drag.payload("text/plain"), Some(&b"/a"[..]));
    assert_eq!(drag.payload("text/uri-list"), Some(&b"file:///a\r\n"[..]));
    assert_eq!(drag.payload("image/png"), None, "a form it never offered");
}

#[test]
fn a_window_without_fields_lets_every_key_through() {
    let mut fields = NoFields;
    assert!(fields.text_field().is_none());
    assert!(fields.text_field_mut().is_none());
    assert!(!fields.insert_field_text("typed"));
}

#[test]
fn the_compositor_hears_a_scale_with_the_first_buffer_drawn_at_it() {
    let mut told = BufferScale::new();
    assert_eq!(
        told.announce(1),
        None,
        "a surface is read at one until told otherwise"
    );
    // The window moved to an output twice as dense. Nothing is told until a
    // buffer of the new scale is about to go out, and then exactly once.
    assert_eq!(told.announce(2), Some(2));
    assert_eq!(told.announce(2), None);
    told.attached();
    assert_eq!(
        told.withdraw(),
        None,
        "the buffer attached is the scale the compositor was told"
    );
}

#[test]
fn a_frame_that_never_went_out_leaves_the_attached_buffer_its_own_scale() {
    let mut told = BufferScale::new();
    // Retrying a new-scale GPU frame while an old-scale buffer is still attached must withdraw the
    // scale so the compositor neither misreads the buffer nor refuses a non-divisible size.
    assert_eq!(told.announce(2), Some(2));
    assert_eq!(told.withdraw(), Some(1));
    assert_eq!(told.withdraw(), None, "and only once");
    assert_eq!(told.announce(2), Some(2));
    told.attached();
    assert_eq!(told.withdraw(), None);
}

#[test]
fn a_new_layout_unhovers_the_window_under_the_pointer_and_sizes_every_shown_one_again() {
    let (first, waiting, third) = (
        WindowId::from_serial(0),
        WindowId::from_serial(1),
        WindowId::from_serial(2),
    );
    let windows = [
        (first, true, (640, 480)),
        (waiting, false, (300, 200)),
        (third, true, (800, 600)),
    ];
    assert_eq!(
        relayout(Some(third), &windows),
        (Some(third), vec![(first, (640, 480)), (third, (800, 600))]),
        "a window the compositor has not configured yet is told its size when it is"
    );
    assert_eq!(
        relayout(None, &windows).0,
        None,
        "a pointer over no window leaves none"
    );
    assert_eq!(
        relayout(Some(WindowId::from_serial(7)), &windows).0,
        None,
        "nor does one over a window that has closed"
    );
}

#[test]
fn checked_frame_geometry_keeps_real_protocol_bounds_without_a_pixel_ceiling() {
    assert_eq!(
        super::FrameLayout::new((6000, 3200)),
        Some(super::FrameLayout {
            stride: 24_000,
            bytes: 76_800_000
        })
    );
    assert!(super::FrameLayout::new((i32::MAX, 1)).is_none());
    assert!(super::FrameLayout::new((1, i32::MAX)).is_none());
    assert!(super::FrameLayout::new((0, 10)).is_none());
    assert!(super::FrameLayout::new((-1, 10)).is_none());
}

struct FirstImage {
    failing: bool,
    attempts: Vec<std::time::Instant>,
}

#[test]
fn a_window_that_goes_on_with_its_own_work_is_told_what_changed_meanwhile() {
    let mut window = open_app(
        "advancing-probe",
        super::Window::new("Probe", 64, 48).presented(),
        TestApp::new(Vec::new()).on_present(|changes, _, target| {
            changes.push(target.take_changed());
            target.paint(|frame| frame.pixels().fill(0x80));
        }),
    );
    type AdvancingApp = TestApp<Vec<Damage>>;
    let id = window.window();
    assert_eq!(window.app().state, [Damage::Everything], "a first frame");
    let next = |window: &mut super::test::TestWindow<AdvancingApp>,
                ask: &dyn Fn(&mut super::Desk<AdvancingApp>)| {
        window.with(|_, desk| ask(desk));
        window.advance(Duration::from_millis(16));
        window.app_mut().state.pop()
    };
    assert_eq!(
        next(&mut window, &|desk| desk.advance(id)),
        Some(Damage::Nothing),
        "nothing changed while the window went on with its own work"
    );
    let area = Rect::new(4, 6, 10, 8);
    assert_eq!(
        next(&mut window, &|desk| {
            desk.advance(id);
            desk.damage(id, Damage::area(area));
        }),
        Some(Damage::Area(area)),
        "what changed meanwhile is said once"
    );
    assert_eq!(
        next(&mut window, &|desk| desk.advance(id)),
        Some(Damage::Nothing)
    );
    assert_eq!(
        next(&mut window, &|desk| desk.redraw(id)),
        Some(Damage::Everything)
    );
    window.resize(80, 60);
    assert_eq!(window.app().state.last(), Some(&Damage::Everything));
}

struct Fading {
    fade: crate::animation::Transition,
}

impl super::Application for Fading {
    type Fields<'a> = NoFields;

    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        frame.pixels().fill(0x80);
    }

    fn wait(&self, now: std::time::Instant) -> Option<Duration> {
        self.fade.wait(now)
    }

    fn poll(&mut self, desk: &mut super::Desk<Self>, now: std::time::Instant) {
        if self.fade.running(now) {
            desk.redraw_all();
        }
    }
}

#[test]
fn ordinary_windows_wait_for_their_display_callback_before_drawing_again() {
    let mut window = open_app(
        "pacing-probe",
        super::Window::new("Probe", 64, 48),
        Fading {
            fade: crate::animation::Transition::new(
                Duration::from_millis(100),
                crate::animation::Easing::Linear,
            ),
        },
    );
    let now = window.now();
    let before = window.painted();
    let id = window.window();
    window.with(|_, desk| desk.redraw(id));
    let state = &mut window.shell.desk.windows[0];
    assert!(
        !state.can_draw(now),
        "a submitted frame still waits for its callback"
    );
    assert_eq!(
        state.drawing_wait(now),
        None,
        "no timer spins while the callback is pending"
    );
    window.turn();
    assert_eq!(
        window.painted(),
        before + 1,
        "the display callback releases the next frame"
    );
}

#[test]
fn a_fade_is_drawn_at_every_refresh_of_the_display_its_window_is_on() {
    let frames_of_a_fade = |millihertz: Option<u32>| {
        let mut window = open_app(
            "fading-probe",
            super::Window::new("Probe", 64, 48),
            Fading {
                fade: crate::animation::Transition::new(
                    Duration::from_millis(100),
                    crate::animation::Easing::Linear,
                ),
            },
        );
        window.set_refresh(millihertz);
        let before = window.painted();
        window.with(|app, desk| app.fade.start(desk.now()));
        window.advance(Duration::from_millis(100));
        window.painted() - before
    };
    // A display that reports no rate is taken to refresh as the broker
    // takes it, 60 times a second; every other display at its own rate.
    assert_eq!(frames_of_a_fade(None), 6);
    assert_eq!(frames_of_a_fade(Some(60_000)), 6);
    assert_eq!(frames_of_a_fade(Some(144_000)), 15);
    assert_eq!(frames_of_a_fade(Some(30_000)), 3);
}

fn gaps(attempts: &[std::time::Instant]) -> Vec<u128> {
    attempts
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).as_millis())
        .collect()
}

#[test]
fn a_first_image_that_cannot_be_had_is_tried_again_on_the_window_s_own_clock() {
    let mut window = open_app(
        "first-image-probe",
        super::Window::new("Probe", 64, 48).presented(),
        TestApp::new(FirstImage {
            failing: true,
            attempts: Vec::new(),
        })
        .on_present(|s, _, target| {
            s.attempts.push(target.desk().now());
            if s.failing {
                target.retry();
            } else {
                target.paint(|frame| frame.pixels().fill(0x80));
            }
        }),
    );
    assert_eq!(window.app().attempts.len(), 1, "the first frame was tried");
    // Turns that change nothing do not try again before the delay is over,
    // and no frame callback is waited for: the window was never shown.
    window.turn().turn();
    assert_eq!(window.app().attempts.len(), 1);
    window.advance(Duration::from_millis(2000));
    assert_eq!(gaps(&window.app().attempts), [16, 32, 64, 128, 256, 512]);
    window.advance(Duration::from_millis(1000));
    assert_eq!(gaps(&window.app().attempts)[6..], [1000]);

    // A new size starts the delays over, no sooner than 16 ms after the last
    // try, which was long enough ago.
    let tries = window.app().attempts.len();
    window.resize(80, 60);
    assert_eq!(window.app().attempts.len(), tries + 1);
    window.advance(Duration::from_millis(16));
    assert_eq!(gaps(&window.app().attempts)[tries..], [16]);

    // Once an image went out, a retry waits for its frame callback again.
    window.app_mut().failing = false;
    window.advance(Duration::from_millis(32));
    let shown = window.app().attempts.len();
    assert_eq!(window.painted(), 1);
    window.advance(Duration::from_secs(5));
    assert_eq!(
        window.app().attempts.len(),
        shown,
        "a shown window is not redrawn by itself"
    );
}

#[test]
fn window_maximization_starts_requested_and_skips_redundant_requests() {
    let mut maximized = open_app(
        "maximized-probe",
        super::Window::new("Maximized", 64, 48).maximized(),
        TestApp::new(()),
    );
    let id = maximized.window();
    assert!(maximized.maximized());
    assert_eq!(maximized.maximize_requests(), &[true]);

    maximized.with(|_, desk| desk.set_maximized(id, true));
    assert_eq!(maximized.maximize_requests(), &[true]);

    maximized.set_maximized_state(false);
    assert!(!maximized.maximized());
    maximized.with(|_, desk| desk.set_maximized(id, true));
    assert!(maximized.maximized());
    assert_eq!(maximized.maximize_requests(), &[true, true]);

    maximized.with(|_, desk| desk.set_maximized(id, false));
    assert!(!maximized.maximized());
    assert_eq!(maximized.maximize_requests(), &[true, true, false]);

    let mut windowed = open_app(
        "windowed-probe",
        super::Window::new("Windowed", 64, 48),
        TestApp::new(()),
    );
    let windowed_id = windowed.window();
    assert!(!windowed.maximized());
    assert!(windowed.maximize_requests().is_empty());
    windowed.with(|_, desk| desk.set_maximized(windowed_id, false));
    assert!(windowed.maximize_requests().is_empty());
    windowed.with(|_, desk| desk.set_maximized(windowed_id, true));
    assert!(windowed.maximized());
    assert_eq!(windowed.maximize_requests(), &[true]);
}
