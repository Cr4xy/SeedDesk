//! A window keeps what a program was told about its focus across a retained
//! switch, end to end on a headless session.
//!
//! Holding Ctrl while Alt and Tab walk the switcher latches the window being
//! left: the keyboard, the pointer and every key and button that follow go to
//! the window walked to, while the window left behind is never told it lost
//! anything. A game running fullscreen keeps believing it has the keyboard,
//! the pointer it holds still, the cursor it hid and the frames it draws; its
//! held movement key and mouse button are let go exactly as if the person had
//! let go of them; and coming back to it is taken as the focus it never lost,
//! not a new one. An ordinary Alt+Tab away, by contrast, does take the focus.
//!
//! This is what the desktop VM layer's `focus-retention` case proved with
//! `seeddesk-wayland-probe` windows — a Wayland game and, on the terminal's
//! managed X server, an X11 one — read here from what each program was told,
//! from its X server and from the broker's own state rather than from the
//! probes' event logs and a screendump of the cursor; the case is retired.

use super::launches::StandIn;
use super::probe::*;
use super::x_probe::*;
use super::*;

const BTN_LEFT: u32 = 0x110;

fn start() -> HeadlessSession {
    HeadlessSession::start_default()
}

/// Simulates switcher navigation (Alt held, plus Ctrl if retain, Tab across shown front-to-back
/// windows, then releasing Ctrl before Alt so the retention latch must hold alone); returns
/// immediately if already focused.
pub(super) fn walk(session: &mut HeadlessSession, window: u64, retain: bool, backward: bool) {
    let mut order = session
        .runtime
        .wayland
        .windows
        .iter()
        .rev()
        .filter(|record| record.mapped && record.presentation.shown)
        .map(|record| record.id)
        .collect::<Vec<_>>();
    if let Some(focused) = session.runtime.wayland.focused_window {
        if let Some(at) = order.iter().position(|id| *id == focused) {
            order.remove(at);
            order.insert(0, focused);
        }
    }
    let mut steps = order
        .iter()
        .position(|id| *id == window)
        .expect("the walk's target is shown");
    if steps == 0 {
        return;
    }
    if backward {
        steps = order.len() - steps;
    }
    let mut modifiers = Vec::new();
    if retain {
        modifiers.push(keys::LEFT_CTRL);
    }
    modifiers.push(keys::ALT);
    if backward {
        modifiers.push(keys::LEFT_SHIFT);
    }
    for modifier in &modifiers {
        session.key(*modifier, true);
    }
    for _ in 0..steps {
        session.tap(keys::TAB);
    }
    for modifier in &modifiers {
        session.key(*modifier, false);
    }
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(window),
        "the walk did not end on the window it walked to"
    );
}

fn count(events: &[ProbeEvent], wanted: impl Fn(&ProbeEvent) -> bool) -> usize {
    events.iter().filter(|event| wanted(event)).count()
}

fn is_keyboard_enter(event: &ProbeEvent) -> bool {
    matches!(event, ProbeEvent::KeyboardEnter { .. })
}

fn is_keyboard_leave(event: &ProbeEvent) -> bool {
    matches!(event, ProbeEvent::KeyboardLeave { .. })
}

fn key(code: u32, pressed: bool) -> impl Fn(&ProbeEvent) -> bool {
    move |event| matches!(event, ProbeEvent::Key { key, pressed: down, .. } if *key == code && *down == pressed)
}

fn locks(events: &[ProbeEvent]) -> (usize, usize) {
    (
        count(events, |event| *event == ProbeEvent::PointerLocked),
        count(events, |event| *event == ProbeEvent::PointerUnlocked),
    )
}

fn cursor(session: &HeadlessSession) -> PointerCursor {
    session.runtime.wayland.pointer_cursor
}

/// Retained Ctrl+Alt+Tab (both directions) leaves a fullscreen app with focus, held pointer, hidden
/// cursor, and frame delivery while releasing held keys/buttons and isolating subsequent input;
/// returning sends no new enter, whereas plain Alt+Tab takes focus.
#[test]
fn a_retained_switch_leaves_a_fullscreen_program_its_focus_and_lets_go_of_its_held_input() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();

    let mut destination = session.connect_as(ProbeIdentity::new("destination", 1));
    let destination_window =
        destination.create_window(&mut session, "Destination", (640, 400), None);
    let destination_id = session.window_id("Destination");

    let mut game = session.connect_as(ProbeIdentity::new("game", 2));
    let window = game.create_window(&mut session, "Game", (800, 600), None);
    let game_id = session.window_id("Game");
    game.set_fullscreen(&mut session, window);
    game.draw(&mut session, window);
    let display = session.layout()[0];
    assert!(
        game.configure(window).fullscreen,
        "the program asking for the whole display was not given it"
    );
    assert_eq!(session.client_rectangle(game_id), display);
    session.roundtrip(&mut destination);
    assert!(
        !destination.configure(destination_window).fullscreen,
        "the window walked to is not a window"
    );

    for backward in [false, true] {
        walk(&mut session, game_id, false, backward);
        session.roundtrip(&mut game);
        assert!(
            game.state
                .events
                .iter()
                .rev()
                .find(|event| is_keyboard_enter(event) || is_keyboard_leave(event))
                .is_some_and(is_keyboard_enter),
            "walking to the program did not give it the keyboard"
        );

        session.move_pointer(point(
            f64::from(display.x) + 60.0,
            f64::from(display.y) + 80.0,
        ));
        session.roundtrip(&mut game);
        let (held, released) = locks(&game.state.events);
        if held == 0 {
            game.lock_pointer(&mut session, window);
        }
        session.roundtrip(&mut game);
        let (held, released_now) = locks(&game.state.events);
        assert!(
            held > released_now && released_now >= released,
            "the program with the keyboard is not holding the pointer"
        );
        let presses = count(&game.state.events, |event| {
            matches!(
                event,
                ProbeEvent::Button {
                    button: BTN_LEFT,
                    pressed: true,
                    ..
                }
            )
        });
        session.button(true);
        session.roundtrip(&mut game);
        assert!(
            count(&game.state.events, |event| {
                matches!(
                    event,
                    ProbeEvent::Button {
                        button: BTN_LEFT,
                        pressed: true,
                        ..
                    }
                )
            }) > presses,
            "the held mouse button never reached the program"
        );
        let serial = game
            .enter_serial(window)
            .expect("the pointer entered the program's window");
        game.hide_cursor(&mut session, serial);
        assert_eq!(
            cursor(&session),
            PointerCursor::Hidden,
            "the program's own cursor did not hide the desktop's"
        );
        session.key(keys::W, true);
        session.roundtrip(&mut game);
        assert!(
            game.has_key(keys::W, true),
            "the held movement key never reached the program"
        );

        let old_copy = game.pointer_copy_count();
        game.add_pointers(&mut session, 1);
        game.state.pointer_copies.clear();

        let baseline = game.state.events.len();
        let configured = game.state.windows[window].configures.len();
        let frames = game.state.windows[window].frames_done;
        destination.forget_events(&mut session);
        walk(&mut session, destination_id, true, backward);
        session.key(keys::W, false);
        session.button(false);
        session.roundtrip(&mut destination);
        assert!(
            destination
                .state
                .events
                .iter()
                .any(|event| matches!(event, ProbeEvent::KeyboardEnter { .. })),
            "the window walked to was not given the keyboard"
        );

        let late_copy = game.pointer_copy_count();
        game.add_pointers(&mut session, 1);
        assert!(
            !game
                .state
                .pointer_copies
                .iter()
                .any(|(place, event)| *place == late_copy
                    && matches!(event, ProbePointerCopyEvent::Enter { .. })),
            "a retained surface is not currently under the pointer"
        );

        session.tap(keys::X);
        session.move_pointer_by(30.0, 0.0);
        session.roundtrip(&mut destination);
        assert!(
            destination.has_key(keys::X, true),
            "the window walked to never heard the key typed into it"
        );

        // The program behind keeps drawing: it is told of every frame it
        // asks for while it stands behind the window walked to, one a
        // refresh.
        for drawn in 1..=2 {
            game.draw_frame(&mut session, window);
            session.advance_a_frame();
            session.roundtrip(&mut game);
            assert_eq!(
                game.state.windows[window].frames_done,
                frames + drawn,
                "the program behind was not told it could draw its next frame"
            );
        }

        session.roundtrip(&mut game);
        let after = &game.state.events[baseline..];
        assert!(
            after.iter().any(key(keys::W, false)),
            "the program was left holding its movement key: {after:?}"
        );
        assert!(
            game.modifiers()
                .is_some_and(|(depressed, latched, _, _)| depressed == 0 && latched == 0),
            "the program was left believing the switch's modifiers are held: {:?}",
            game.modifiers()
        );
        assert!(
            after.iter().any(|event| matches!(
                event,
                ProbeEvent::Button {
                    button: BTN_LEFT,
                    pressed: false,
                    ..
                }
            )),
            "the program was left holding its mouse button: {after:?}"
        );
        assert!(
            !after.iter().any(|event| matches!(
                event,
                ProbeEvent::KeyboardLeave { .. }
                    | ProbeEvent::PointerLeave { .. }
                    | ProbeEvent::PointerUnlocked
            )),
            "the program was told it lost its focus or its pointer: {after:?}"
        );
        assert!(
            game.state.windows[window].configures[configured..]
                .iter()
                .all(|configure| configure.activated && configure.fullscreen),
            "the program was told it is no longer the active fullscreen window: {:?}",
            &game.state.windows[window].configures[configured..]
        );
        assert!(
            !after.iter().any(key(keys::X, true))
                && !after
                    .iter()
                    .any(|event| matches!(event, ProbeEvent::Relative { .. })),
            "what the person did in the window walked to reached the program: {after:?}"
        );

        // Coming back is the focus it never lost, not a new one.
        let enters = count(&game.state.events, is_keyboard_enter);
        let leaves = count(&game.state.events, is_keyboard_leave);
        walk(&mut session, game_id, false, false);
        session.roundtrip(&mut game);
        let copy_enters = game
            .state
            .pointer_copies
            .iter()
            .filter_map(|(place, event)| match event {
                ProbePointerCopyEvent::Enter {
                    serial: entered,
                    x,
                    y,
                } => Some((*place, *entered, *x, *y)),
                _ => None,
            })
            .collect::<Vec<_>>();
        let (_, position) = session
            .runtime
            .wayland
            .retained_input
            .physical_pointer_position
            .as_ref()
            .unwrap();
        assert_eq!(
            copy_enters,
            [(late_copy, serial, position.x, position.y)],
            "only the resource bound during retention enters on return"
        );
        assert!(!copy_enters.iter().any(|(place, ..)| *place == old_copy));
        game.hide_cursor_from_copy(&mut session, late_copy, serial);
        assert_eq!(cursor(&session), PointerCursor::Hidden);
        let returned = game.state.events.len();
        session.tap(keys::V);
        session.roundtrip(&mut game);
        assert!(
            game.state.events[returned..].iter().any(key(keys::V, true)),
            "the program taken back never heard the key typed into it"
        );
        assert_eq!(
            count(&game.state.events, is_keyboard_leave),
            leaves,
            "coming back told the program it lost the focus on the way"
        );
        assert_eq!(
            count(&game.state.events, is_keyboard_enter),
            enters,
            "coming back gave the program a second enter for the focus it kept"
        );
        assert_eq!(
            cursor(&session),
            PointerCursor::Hidden,
            "the program's hidden cursor was not restored when it was taken back"
        );
        // Its cursor still answers to the enter it was given before the
        // switch, which is the only one it has.
        assert_eq!(game.enter_serial(window), Some(serial));
        for (shape, drawn) in [
            (None, PointerCursor::Default),
            (Some(()), PointerCursor::Hidden),
            (None, PointerCursor::Default),
        ] {
            match shape {
                None => game.set_cursor_shape(&mut session, serial, ProbeCursorShape::Default),
                Some(()) => game.hide_cursor(&mut session, serial),
            }
            assert_eq!(
                cursor(&session),
                drawn,
                "the program's cursor request under its retained enter was not honoured"
            );
        }

        let leaves = count(&game.state.events, is_keyboard_leave);
        walk(&mut session, destination_id, false, backward);
        session.roundtrip(&mut game);
        assert!(
            count(&game.state.events, is_keyboard_leave) > leaves,
            "an ordinary Alt+Tab away left the program believing it has the keyboard"
        );
    }
}

/// With no mouse button held, a retained Ctrl+Alt+Tab opening the Modal switcher over a centered
/// locked pointer gives the Modal panel seat pointer focus while the game gets no keyboard leave,
/// pointer leave, or pointer unlock.
#[test]
fn a_retained_switch_over_a_centered_locked_pointer_takes_seat_focus_without_notifying_the_game() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();

    let mut destination = session.connect_as(ProbeIdentity::new("destination", 1));
    let _destination_window =
        destination.create_window(&mut session, "Destination", (640, 400), None);
    let destination_id = session.window_id("Destination");

    let mut game = session.connect_as(ProbeIdentity::new("game", 2));
    let window = game.create_window(&mut session, "Game", (800, 600), None);
    let game_id = session.window_id("Game");
    game.set_fullscreen(&mut session, window);
    game.draw(&mut session, window);
    let display = session.layout()[0];
    assert!(game.configure(window).fullscreen);
    assert_eq!(session.client_rectangle(game_id), display);

    walk(&mut session, game_id, false, false);
    session.roundtrip(&mut game);
    assert!(
        game.state
            .events
            .iter()
            .rev()
            .find(|event| is_keyboard_enter(event) || is_keyboard_leave(event))
            .is_some_and(is_keyboard_enter),
        "walking to the game must give it keyboard focus"
    );

    // Put the pointer in the middle of the display where the switcher panel
    // opens, lock it, and leave every mouse button released so the Modal panel
    // can take pointer focus when it appears.
    session.move_pointer(point(
        f64::from(display.x) + f64::from(display.width) / 2.0,
        f64::from(display.y) + f64::from(display.height) / 2.0,
    ));
    session.roundtrip(&mut game);
    game.lock_pointer(&mut session, window);
    session.roundtrip(&mut game);
    let (held, released) = locks(&game.state.events);
    assert!(
        held > released,
        "the game must hold the pointer before the retained switch"
    );
    assert!(
        session.runtime.wayland.pointer.current_focus().is_some(),
        "the game must currently hold seat pointer focus"
    );

    let baseline = game.state.events.len();
    destination.forget_events(&mut session);

    session.key(keys::LEFT_CTRL, true);
    session.key(keys::ALT, true);
    session.tap(keys::TAB);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Modal,
        "the open switcher stands on the Modal plane"
    );
    assert!(
        session.runtime.wayland.pointer.current_focus().is_none(),
        "the Modal switcher panel over the centered pointer must take seat pointer focus"
    );

    session.key(keys::LEFT_CTRL, false);
    session.key(keys::ALT, false);
    session.roundtrip(&mut destination);
    session.roundtrip(&mut game);

    assert_eq!(session.runtime.wayland.focused_window, Some(destination_id));
    assert!(
        destination
            .state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::KeyboardEnter { .. })),
        "the window walked to must receive keyboard focus"
    );
    let game_after = &game.state.events[baseline..];
    assert!(
        game_after.iter().all(|event| !matches!(
            event,
            ProbeEvent::KeyboardLeave { .. }
                | ProbeEvent::PointerLeave { .. }
                | ProbeEvent::PointerUnlocked
        )),
        "the retained game must receive no KeyboardLeave, PointerLeave, or PointerUnlocked: {game_after:?}"
    );
}

/// X keycodes are the evdev codes plus eight.
fn x_key(evdev: u32) -> u8 {
    u8::try_from(evdev + 8).expect("a key on the X keyboard")
}

fn x_count(events: &[XEvent], wanted: impl Fn(&XEvent) -> bool) -> usize {
    events.iter().filter(|event| wanted(event)).count()
}

fn is_x_focus_in(event: &XEvent) -> bool {
    matches!(event, XEvent::FocusIn { .. })
}

fn is_x_focus_out(event: &XEvent) -> bool {
    matches!(event, XEvent::FocusOut { .. })
}

fn x_press(keycode: u8) -> impl Fn(&XEvent) -> bool {
    move |event| matches!(event, XEvent::KeyPress { keycode: key, .. } if *key == keycode)
}

fn x_release(keycode: u8) -> impl Fn(&XEvent) -> bool {
    move |event| matches!(event, XEvent::KeyRelease { keycode: key, .. } if *key == keycode)
}

/// Retained Ctrl+Alt+Tab (both directions) leaves a fullscreen X11 app with X server focus, WM
/// active-window mark, pointer, and frame delivery while releasing its held key and isolating
/// subsequent input; returning sends no new FocusIn, whereas plain Alt+Tab takes focus.
#[test]
fn a_retained_switch_leaves_a_fullscreen_x_program_its_focus_and_lets_go_of_its_held_key() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .x_servers()
            .application(StandIn::seedterm()),
    );

    let mut destination = session.connect_as(ProbeIdentity::new("destination", 1));
    destination.create_window(&mut session, "Destination", (640, 400), None);
    let destination_id = session.window_id("Destination");

    // The terminal, whose X server the game runs on: one more window for
    // the switcher to cross, as in the VM case.
    let (_launch, _terminal, display) = session.open_terminal();
    let mut program = session.x_connect(display);
    let window = program.create_window(&mut session, "X game", (800, 600), InputModel::Passive);
    program.watch_activation(&mut session);
    let game_id = session.window_id("X game");
    program.request_fullscreen(&mut session, window);
    session.x_wait(
        &mut program,
        "the X game to be given the whole display",
        |session, program| {
            program.state(session, window).fullscreen
                && session.client_rectangle(game_id) == session.layout()[0]
        },
    );

    for (round, backward) in [(0_u32, false), (1, true)] {
        walk(&mut session, game_id, false, backward);
        session.x_wait(
            &mut program,
            "the X game to have the keyboard",
            |session, program| {
                let state = program.state(session, window);
                state.input_focus && state.activated && program.active_window(session) == window
            },
        );

        let display = session.layout()[0];
        session.move_pointer(point(
            f64::from(display.x) + 60.0,
            f64::from(display.y) + 80.0,
        ));
        session.x_wait(
            &mut program,
            "the pointer to be over the X game",
            |_, program| {
                x_count(&program.events, |event| {
                    matches!(event, XEvent::Enter { .. })
                }) > x_count(&program.events, |event| {
                    matches!(event, XEvent::Leave { .. })
                })
            },
        );
        let presses = x_count(&program.events, x_press(x_key(keys::W)));
        session.key(keys::W, true);
        session.x_wait(
            &mut program,
            "the held key to reach the X game",
            |_, program| x_count(&program.events, x_press(x_key(keys::W))) > presses,
        );

        let baseline = program.mark();
        destination.forget_events(&mut session);
        walk(&mut session, destination_id, true, backward);
        session.key(keys::W, false);
        session.roundtrip(&mut destination);
        assert!(
            destination
                .state
                .events
                .iter()
                .any(|event| matches!(event, ProbeEvent::KeyboardEnter { .. })),
            "the window walked to was not given the keyboard"
        );

        session.tap(keys::X);
        session.move_pointer_by(30.0, 0.0);
        session.roundtrip(&mut destination);
        assert!(
            destination.has_key(keys::X, true),
            "the window walked to never heard the key typed into it"
        );

        // The program behind keeps drawing: each frame it draws reaches the
        // desktop, which it can only once it was told the one before was
        // shown.
        for colour in [0x0000_aa11 + round, 0x0011_00aa + round] {
            program.fill(&mut session, window, colour);
            session.advance_a_frame();
            session.x_wait(
                &mut program,
                "the X game's next frame to reach the desktop",
                |session, _| session.window_colour(game_id) == Some(colour),
            );
        }

        // The key typed into the window walked to is the barrier: its X
        // events, had any reached the program, would stand after everything
        // the switch sent it.
        program.sync(&mut session);
        let after = program.since(baseline).to_vec();
        assert!(
            after.iter().any(x_release(x_key(keys::W))),
            "the X game was left holding its movement key: {after:?}"
        );
        assert!(
            !after
                .iter()
                .any(|event| matches!(event, XEvent::FocusOut { .. } | XEvent::Leave { .. })),
            "the X game was told it lost its focus or its pointer: {after:?}"
        );
        assert!(
            !after.iter().any(x_press(x_key(keys::X))),
            "what the person typed into the window walked to reached the X game: {after:?}"
        );
        let state = program.state(&mut session, window);
        assert!(
            state.input_focus && state.activated && state.fullscreen && !state.hidden,
            "the X game's server or window manager no longer says it has the keyboard: {state:?}"
        );
        assert_eq!(program.active_window(&mut session), window);
        assert!(!after.contains(&XEvent::ActiveWindowChanged));
        assert!(!after.contains(&XEvent::WmStateChanged { window }));
        assert_eq!(program.wm_state(&mut session, window), Some([1, 0]));

        // Coming back is the focus it never lost, not a new one.
        let enters = x_count(&program.events, is_x_focus_in);
        let leaves = x_count(&program.events, is_x_focus_out);
        let typed = x_count(&program.events, x_press(x_key(keys::V)));
        walk(&mut session, game_id, false, false);
        session.tap(keys::V);
        session.x_wait(
            &mut program,
            "the key typed after coming back to reach the X game",
            |_, program| x_count(&program.events, x_press(x_key(keys::V))) > typed,
        );
        assert_eq!(
            x_count(&program.events, is_x_focus_out),
            leaves,
            "coming back told the X game it lost the focus on the way"
        );
        assert_eq!(
            x_count(&program.events, is_x_focus_in),
            enters,
            "coming back gave the X game a second focus for the focus it kept"
        );

        let leaves = x_count(&program.events, is_x_focus_out);
        walk(&mut session, destination_id, false, backward);
        session.x_wait(
            &mut program,
            "an ordinary Alt+Tab to take the X game's focus",
            |session, program| {
                let state = program.state(session, window);
                x_count(&program.events, is_x_focus_out) > leaves
                    && !state.input_focus
                    && !state.activated
                    && program.active_window(session) == 0
            },
        );
    }
}
