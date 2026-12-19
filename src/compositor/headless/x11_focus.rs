//! A fullscreen X11 program keeps its keyboard straight across Alt+Tab, end
//! to end on a headless session, in each of the three ways ICCCM lets an X
//! window take the keyboard.
//!
//! A game running fullscreen on an application's X server is left with
//! Alt+Tab and taken back the same way, released Alt first or Tab first. It
//! is told it lost the focus exactly once and got it back exactly once,
//! offered it back once when it takes the focus itself; its X server's own
//! focus and the window manager's mark of the active window follow; an
//! Escape pressed while it is behind is the window in front's and never
//! reaches it; and once it is back, its keys arrive whole — no key left held,
//! no Alt still pressed under them, no focus bouncing afterwards.
//!
//! This is what the desktop VM layer's `fullscreen-focus` case proved with
//! `seeddesk-wayland-probe --x-focus` on the terminal's X server, read here
//! from what the program was sent and from its server rather than from the
//! probe's event log; the case is retired.

use super::launches::StandIn;
use super::probe::*;
use super::x_probe::*;
use super::*;

/// X keycodes are the evdev codes plus eight.
const X_ESCAPE: u8 = 9;
const X_W: u8 = 25;
const X_ALT: u8 = 64;
const X_TAB: u8 = 23;
/// The modifier bit Alt holds in an X key event's state.
const X_ALT_MASK: u16 = 8;

/// How many times the program is left and taken back, alternating which key
/// of the switch is let go first.
const EXCHANGES: usize = 6;

fn transitions(events: &[XEvent]) -> Vec<&'static str> {
    events
        .iter()
        .filter_map(|event| match event {
            XEvent::FocusIn { .. } => Some("focus-in"),
            XEvent::FocusOut { .. } => Some("focus-out"),
            _ => None,
        })
        .collect()
}

fn key_edges(events: &[XEvent], keycode: u8) -> Vec<&'static str> {
    events
        .iter()
        .filter_map(|event| match event {
            XEvent::KeyPress { keycode: key, .. } if *key == keycode => Some("press"),
            XEvent::KeyRelease { keycode: key, .. } if *key == keycode => Some("release"),
            _ => None,
        })
        .collect()
}

fn under_alt(events: &[XEvent], keycode: u8) -> bool {
    events.iter().any(|event| match event {
        XEvent::KeyPress {
            keycode: key,
            state,
            ..
        }
        | XEvent::KeyRelease {
            keycode: key,
            state,
            ..
        } => *key == keycode && state & X_ALT_MASK != 0,
        _ => false,
    })
}

fn offers(events: &[XEvent]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, XEvent::TakeFocus { .. }))
        .count()
}

fn alt_tab(session: &mut HeadlessSession, alt_first: bool) {
    session.key(keys::ALT, true);
    session.key(keys::TAB, true);
    let order = if alt_first {
        [keys::ALT, keys::TAB]
    } else {
        [keys::TAB, keys::ALT]
    };
    for key in order {
        session.key(key, false);
    }
}

/// Waits until desktop, X server, and WM mark agree on focus while keeping the window fullscreen.
fn await_focus(
    session: &mut HeadlessSession,
    program: &mut XProbe,
    window: u32,
    id: u64,
    focused: bool,
) {
    session.x_wait(
        program,
        if focused {
            "the fullscreen X program to have the keyboard"
        } else {
            "the fullscreen X program to have lost the keyboard"
        },
        |session, program| {
            let state = program.state(session, window);
            (session.runtime.wayland.focused_window == Some(id)) == focused
                && state.fullscreen
                && state.activated == focused
                && state.input_focus == focused
                && program.active_window(session) == if focused { window } else { 0 }
        },
    );
}

fn escape_pressed(terminal: &Probe) -> usize {
    terminal
        .keys_for(keys::ESCAPE)
        .into_iter()
        .filter(|&pressed| pressed)
        .count()
}

fn fullscreen_focus_exchange(model: InputModel) {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, mut terminal, display) = session.open_terminal();
    let terminal_id = session.window_id("SeedTerm");
    let mut program = session.x_connect(display);
    let window = program.create_window(&mut session, "Fullscreen focus probe", (480, 320), model);
    let id = session.window_id("Fullscreen focus probe");
    program.request_fullscreen(&mut session, window);
    await_focus(&mut session, &mut program, window, id, true);
    assert_eq!(
        session.client_rectangle(id),
        session.layout()[0],
        "the program asking for the whole display was not given it"
    );

    // Mapping may repair a window's first focus on the way, so what follows
    // is read from the moment a key has reached the program.
    let ready = program.mark();
    session.tap(keys::ESCAPE);
    session.x_wait(
        &mut program,
        "Escape to reach the fullscreen X program",
        |_, program| key_edges(program.since(ready), X_ESCAPE) == ["press", "release"],
    );
    let mut baseline = program.mark();

    for exchange in 0..EXCHANGES {
        let alt_first = exchange % 2 == 1;
        alt_tab(&mut session, alt_first);
        await_focus(&mut session, &mut program, window, id, false);
        assert_eq!(
            session.runtime.wayland.focused_window,
            Some(terminal_id),
            "Alt+Tab did not walk to the terminal"
        );
        let away = program.mark();
        assert_eq!(
            transitions(program.since(baseline)),
            ["focus-out"],
            "{model:?}: the program was not told exactly once that it lost the keyboard: {:?}",
            program.since(baseline)
        );

        let escapes = escape_pressed(&terminal);
        session.tap(keys::ESCAPE);
        session.roundtrip(&mut terminal);
        assert_eq!(
            escape_pressed(&terminal),
            escapes + 1,
            "the Escape pressed while the program was behind did not reach the terminal"
        );

        alt_tab(&mut session, alt_first);
        await_focus(&mut session, &mut program, window, id, true);
        let returned = program.mark();
        let incoming = program.since(away);
        assert_eq!(
            transitions(incoming),
            ["focus-in"],
            "{model:?}: the program was not told exactly once that it has the keyboard again: {incoming:?}"
        );
        assert!(
            key_edges(incoming, X_ESCAPE).is_empty(),
            "{model:?}: the Escape pressed while the program was behind reached it: {incoming:?}"
        );
        assert_eq!(
            offers(incoming),
            usize::from(model != InputModel::Passive),
            "{model:?}: the program was not offered the keyboard as its input model asks: {incoming:?}"
        );

        // Tapping W and Escape after refocusing serves as an X server ordering barrier proving no
        // earlier keys leaked while unfocused.
        session.tap(keys::W);
        session.tap(keys::ESCAPE);
        session.x_wait(
            &mut program,
            "a key and Escape to reach the refocused X program",
            |_, program| {
                key_edges(program.since(returned), X_ESCAPE) == ["press", "release"]
                    && key_edges(program.since(returned), X_W) == ["press", "release"]
            },
        );
        program.sync(&mut session);
        let settled = program.since(returned);
        assert!(
            transitions(settled).is_empty()
                && key_edges(settled, X_ESCAPE) == ["press", "release"]
                && key_edges(settled, X_W) == ["press", "release"]
                && !under_alt(settled, X_ESCAPE)
                && !under_alt(settled, X_W),
            "{model:?}: the refocused program was left a key held or its focus bounced: {settled:?}"
        );
        for (name, keycode) in [("Escape", X_ESCAPE), ("Alt", X_ALT), ("Tab", X_TAB)] {
            assert!(
                !program.key_held(&mut session, keycode),
                "{model:?}: the program's server still holds {name} down"
            );
        }
        baseline = program.mark();
    }
}

#[test]
fn a_fullscreen_x_program_given_the_keyboard_keeps_it_straight_across_alt_tab() {
    seeddesk_test_seal::seal_test!();
    fullscreen_focus_exchange(InputModel::Passive);
}

#[test]
fn a_fullscreen_x_program_given_and_offered_the_keyboard_keeps_it_straight_across_alt_tab() {
    seeddesk_test_seal::seal_test!();
    fullscreen_focus_exchange(InputModel::Local);
}

#[test]
fn a_fullscreen_x_program_that_takes_the_keyboard_itself_keeps_it_straight_across_alt_tab() {
    seeddesk_test_seal::seal_test!();
    fullscreen_focus_exchange(InputModel::Global);
}

#[test]
fn a_fullscreen_x_client_iconifying_on_focus_loss_gets_normal_state_before_focus_and_draws_again() {
    seeddesk_test_seal::seal_test!();
    restore_fullscreen(InputModel::Local);
}

#[test]
fn a_restored_globally_active_x_client_draws_and_hears_hover_and_the_first_click() {
    seeddesk_test_seal::seal_test!();
    restore_fullscreen(InputModel::Global);
}

fn restore_fullscreen(model: InputModel) {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, _terminal, display) = session.open_terminal();
    let terminal = session.window_id("SeedTerm");
    let mut program = session.x_connect(display);
    let window = program.create_window(&mut session, "Iconifying game", (640, 480), model);
    let id = session.window_id("Iconifying game");
    program.request_fullscreen(&mut session, window);
    await_focus(&mut session, &mut program, window, id, true);
    let surface = session.window_surface("Iconifying game");
    assert_eq!(program.wm_state(&mut session, window), Some([1, 0]));

    // A different desktop also withholds the window. It must not put an
    // otherwise running client into IconicState.
    let baseline = program.mark();
    session.chord(&[keys::LEFT_META], keys::F2);
    await_focus(&mut session, &mut program, window, id, false);
    assert!(!session.window_record(id).presentation.shown);
    assert!(!program.state(&mut session, window).hidden);
    assert_eq!(program.wm_state(&mut session, window), Some([1, 0]));
    session.chord(&[keys::LEFT_META], keys::F1);
    await_focus(&mut session, &mut program, window, id, true);
    let changed = XEvent::WmStateChanged { window };
    assert!(!program.since(baseline).contains(&changed));

    program.await_placed_on_server(&mut session, window, id);
    let rectangle = program.root_rectangle(&mut session, window);
    let drawing = program.drawing_window(&mut session, window);
    let monitor_request = program.mark();
    let sequence = program.request_monitors(&mut session, window, [0; 4]);
    session.x_wait(
        &mut program,
        "a fresh confirmation of the unchanged fullscreen geometry",
        |_, program| {
            program
                .since(monitor_request)
                .iter()
                .any(|event| event.configured_after(window, sequence) == Some(rectangle))
        },
    );

    program.watch_activation(&mut session);
    let leaving = program.mark();
    alt_tab(&mut session, false);
    await_focus(&mut session, &mut program, window, id, false);
    assert_eq!(transitions(program.since(leaving)), ["focus-out"]);
    assert_eq!(session.runtime.wayland.focused_window, Some(terminal));
    assert!(!program.since(leaving).contains(&changed));

    // Like XIconifyWindow in response to FocusOut. A client waiting for
    // this reply can ignore both forms of focus delivery until it arrives.
    let request = program.mark();
    program.request_minimize(&mut session, window);
    session.x_wait(
        &mut program,
        "the desktop and X server to confirm minimization",
        |session, program| {
            session.advance_a_frame();
            !session.window_record(id).presentation.shown
                && program.since(request).contains(&changed)
        },
    );
    assert_eq!(program.wm_state(&mut session, window), Some([3, 0]));
    assert!(session.window_record(id).mapped);
    assert_eq!(session.runtime.wayland.focused_window, Some(terminal));
    let away = program.state(&mut session, window);
    assert!(
        away.hidden && away.fullscreen && !away.input_focus && !away.activated,
        "{away:?}"
    );
    assert_eq!(session.window_surface("Iconifying game"), surface);

    program.resize_drawing(&mut session, drawing, (1, 1));
    assert_eq!(program.root_rectangle(&mut session, drawing), (0, 0, 1, 1));
    let returning = program.mark();
    alt_tab(&mut session, true);
    await_focus(&mut session, &mut program, window, id, true);
    session.x_wait(
        &mut program,
        "the restored client's keyboard offer",
        |_, program| offers(program.since(returning)) > 0,
    );
    let incoming = program.since(returning);
    assert_eq!(
        incoming
            .iter()
            .filter(|event| **event == XEvent::ActiveWindowChanged)
            .count(),
        1,
        "{incoming:?}"
    );
    let delivery = incoming
        .iter()
        .filter(|event| {
            matches!(
                event,
                XEvent::WmStateChanged { .. }
                    | XEvent::FocusIn { .. }
                    | XEvent::FocusOut { .. }
                    | XEvent::TakeFocus { .. }
            )
        })
        .collect::<Vec<_>>();
    let entered = XEvent::FocusIn { window };
    let offered = XEvent::TakeFocus { window };
    let expected = if model == InputModel::Global {
        [&changed, &offered, &entered]
    } else {
        [&changed, &entered, &offered]
    };
    assert_eq!(delivery, expected);
    assert_eq!(program.wm_state(&mut session, window), Some([1, 0]));
    assert!(!program.state(&mut session, window).hidden);
    assert!(program.viewable(&mut session, window));
    assert_eq!(session.window_surface("Iconifying game"), surface);
    assert_eq!(session.client_rectangle(id), session.layout()[0]);
    let returned = program.mark();
    // Only after the protocol replies can a restoring client expand its
    // drawing child. The second frame also needs Xwayland's next callback.
    program.resize_drawing(&mut session, drawing, (rectangle.2, rectangle.3));
    for colour in [0x00d0_3020, 0x0020_c060] {
        program.fill(&mut session, drawing, colour);
        session.wait_for("a new frame from the restored X game", |session| {
            session.advance_a_frame();
            session.window_colour(id) == Some(colour)
        });
    }
    session.enable_software_rendering();
    let picture = |session: &mut HeadlessSession| {
        assert_eq!(session.window_surface("Iconifying game"), surface);
        assert_eq!(
            session.render_output("Virtual-1").pixel(320, 200),
            [0x20, 0xc0, 0x60, 255]
        );
    };
    picture(&mut session);
    let at = (410, 260);
    let hover = program.mark();
    session.move_pointer(point(f64::from(at.0), f64::from(at.1)));
    session.x_wait(&mut program, "hover before any click", |_, program| {
        program.since(hover).contains(&XEvent::Motion {
            window: drawing,
            at,
        })
    });
    let click = program.mark();
    for pressed in [true, false] {
        session.button(pressed);
        picture(&mut session);
    }
    session.x_wait(
        &mut program,
        "the first release on the drawing child",
        |_, program| {
            program.since(click).contains(&XEvent::ButtonRelease {
                window: drawing,
                button: 1,
                at,
            })
        },
    );
    // A subsequent key also fences pointer delivery on Xwayland's seat.
    session.tap(keys::W);
    session.x_wait(
        &mut program,
        "a key to reach the restored X game",
        |_, program| key_edges(program.since(returned), X_W) == ["press", "release"],
    );
    program.sync(&mut session);
    let events = program.since(returned);
    let buttons = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                XEvent::ButtonPress { .. } | XEvent::ButtonRelease { .. }
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        buttons,
        [
            &XEvent::ButtonPress {
                window: drawing,
                button: 1,
                at
            },
            &XEvent::ButtonRelease {
                window: drawing,
                button: 1,
                at
            },
        ]
    );
    assert!(
        transitions(events).is_empty()
            && offers(events) == 0
            && !events.contains(&changed)
            && !events.contains(&XEvent::ActiveWindowChanged),
        "{events:?}"
    );
    assert_eq!(program.active_window(&mut session), window);
    assert_eq!(program.root_rectangle(&mut session, drawing), rectangle);
    picture(&mut session);
}

#[test]
fn x11_urgency_reaches_existing_attention_without_changing_focus() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_, mut terminal, display) = session.open_terminal();
    let terminal_id = session.window_id("SeedTerm");
    let mut program = session.x_connect(display);
    let window = program.create_window(
        &mut session,
        "Urgency probe",
        (400, 300),
        InputModel::Passive,
    );
    let id = session.window_id("Urgency probe");
    // Establish a cleared baseline through the actual foreground action.
    session.click_window(id);
    program.sync(&mut session);
    alt_tab(&mut session, false);
    session.roundtrip(&mut terminal);
    assert!(!session.generation_state()["attention_windows"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(id)));
    program.set_urgent(&mut session, window, true);
    session.x_wait(
        &mut program,
        "the X11 urgency attention mark",
        |session, _| {
            session.generation_state()["attention_windows"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!(id))
        },
    );
    assert_eq!(session.runtime.wayland.focused_window, Some(terminal_id));
    alt_tab(&mut session, false);
    program.sync(&mut session);
    assert!(!session.generation_state()["attention_windows"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(id)));
    program.set_urgent(&mut session, window, false);
    session.roundtrip(&mut terminal);
    assert_eq!(session.runtime.wayland.focused_window, Some(id));
}

#[test]
fn the_active_x_window_follows_the_client_that_takes_focus() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, _terminal, display) = session.open_terminal();
    let mut program = session.x_connect(display);
    program.accept_focus = false;
    let window =
        program.create_window(&mut session, "Taking focus", (640, 480), InputModel::Global);
    let id = session.window_id("Taking focus");
    session.x_wait(&mut program, "a keyboard offer", |_, program| {
        offers(&program.events) > 0
    });
    program.sync_manager(&mut session, window, id);
    assert!(!program.state(&mut session, window).input_focus);
    assert_eq!(
        program.active_window(&mut session),
        0,
        "an offer is not acceptance"
    );

    // Taking focus on a child names the managed client, including when
    // input subsequently moves between it and the child.
    let child = program.drawing_window(&mut session, window);
    for target in [child, window, child, 0, window] {
        program.take_focus(&mut session, target);
        program.sync_manager(&mut session, window, id);
        assert_eq!(
            program.active_window(&mut session),
            if target == 0 { 0 } else { window }
        );
    }
    alt_tab(&mut session, false);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(session.window_id("SeedTerm"))
    );
    let activate = program.intern_all(&mut session, &["_NET_ACTIVE_WINDOW"])[0];
    program.send_raw_client_message(&mut session, window, activate);
    program.take_focus(&mut session, window);
    program.sync_manager(&mut session, window, id);
    assert_eq!(
        program.active_window(&mut session),
        0,
        "a late client response cannot activate a background window"
    );
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(session.window_id("SeedTerm"))
    );
}

#[test]
fn activation_tracks_one_managed_client_per_x_server() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_, _terminal, display) = session.open_terminal_titled("First terminal");
    let (_, _other_terminal, other_display) = session.open_terminal_titled("Other terminal");
    assert_ne!(display, other_display);
    let mut first = session.x_connect(display);
    let mut other = session.x_connect(other_display);
    let a = first.create_window(
        &mut session,
        "First client",
        (480, 320),
        InputModel::Passive,
    );
    let b = first.create_window(&mut session, "Second client", (400, 300), InputModel::Local);
    // The second launch is in use. Merely opening windows on the
    // first server gives it no claim on the keyboard.
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(session.window_id("Other terminal"))
    );
    assert_eq!(first.active_window(&mut session), 0);
    assert_eq!(other.active_window(&mut session), 0);
    let c = other.create_window(&mut session, "Other server", (320, 240), InputModel::Global);

    for (title, client, peer) in [
        ("Other server", 0, c),
        ("Second client", b, 0),
        ("First client", a, 0),
        ("Other server", 0, c),
    ] {
        let id = session.window_id(title);
        super::focus_retention::walk(&mut session, id, false, false);
        session.x_wait(
            &mut first,
            "the first server's active client",
            |session, program| {
                program.active_window(session) == client
                    && program.state(session, a).input_focus == (client == a)
                    && program.state(session, b).input_focus == (client == b)
            },
        );
        session.x_wait(
            &mut other,
            "the other server's active client",
            |session, program| {
                program.active_window(session) == peer
                    && program.state(session, c).input_focus == (peer == c)
            },
        );
        assert_eq!(session.runtime.wayland.focused_window, Some(id));
    }

    let silent = other.create_window(&mut session, "No keyboard", (320, 240), InputModel::NoInput);
    let id = session.window_id("No keyboard");
    other.sync_manager(&mut session, silent, id);
    assert_eq!(session.runtime.wayland.focused_window, Some(id));
    assert!(!other.state(&mut session, silent).input_focus);
    assert!(!other.events.contains(&XEvent::TakeFocus { window: silent }));
    assert_eq!(other.active_window(&mut session), 0);
}
