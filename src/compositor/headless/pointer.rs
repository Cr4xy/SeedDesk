//! What a program may ask of the pointer, end to end on a headless session:
//! naming the cursor that stands over it, holding the pointer still and
//! reading the hand instead, and tearing a window off into a drag that is
//! let go over bare desktop; and what a program that stops reading its
//! connection is still told about the pointer.
//!
//! These are the broker's and the generation's halves of the checks the full
//! VM layer's `protocols` case ran with the VM's Wayland probe: the standard
//! extensions offered, a real client binding them, the broker carrying the
//! ask to the generation and the generation answering. The probe here speaks
//! the same protocols and records what it is told, and the pointer is moved by
//! exact amounts rather than by an emulated mouse whose packets the guest may
//! merge, so the hand's motion is compared exactly. What a frame shows — the
//! beam's pixels, the arrow standing still — stays with the VM case.

use super::probe::*;
use super::*;

const DESKTOP: (u16, u16) = (1280, 800);

fn start() -> HeadlessSession {
    HeadlessSession::start_single("Virtual-1", DESKTOP.0, DESKTOP.1)
}

fn pointer(session: &HeadlessSession) -> crate::model::Point {
    session.runtime.wayland.physical_pointer.position()
}

fn cursor(session: &HeadlessSession) -> Vec<CursorSpan> {
    session.runtime.wayland.desktop_appearance.cursor.clone()
}

/// How far a drawn cursor reaches from the pixel the pointer is on, to the
/// left, above, to the right and below: `(left, top, right, bottom)`.
fn reach(cursor: &[CursorSpan]) -> (i32, i32, i32, i32) {
    assert!(!cursor.is_empty(), "the desktop draws no pointer at all");
    cursor.iter().fold(
        (i32::MAX, i32::MAX, i32::MIN, i32::MIN),
        |(left, top, right, bottom), span| {
            (
                left.min(span.dx),
                top.min(span.dy),
                right.max(span.dx + span.width),
                bottom.max(span.dy + span.height),
            )
        },
    )
}

/// Cursor naming happens under a stationary pointer, so the broker must push the update proactively
/// without motion, and leaving the window restores the desktop arrow automatically.
#[test]
fn a_program_names_the_cursor_over_its_window_and_the_desktop_draws_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let resting = cursor(&session);
    let mut probe = session.connect_as(ProbeIdentity::new("text-editor", 1));
    let window = probe.create_window(&mut session, "Editor", (600, 400), None);
    let rectangle = session.client_rectangle(session.window_id("Editor"));
    session.move_pointer(middle(rectangle));
    session.roundtrip(&mut probe);
    assert_eq!(
        cursor(&session),
        resting,
        "the desktop's own arrow is not standing in a window whose program asked for nothing"
    );
    assert!(probe.pointer_at(window).is_some());

    probe.name_cursor(&mut session, ProbeCursorShape::Text);
    session.settle();
    let named = cursor(&session);
    assert_ne!(
        named, resting,
        "the pointer kept the desktop's own arrow after the program under it named the text beam"
    );
    assert_eq!(session.runtime.wayland.pointer_cursor, PointerCursor::Text);
    // One cursor at a time: the beam replaces the arrow rather than standing
    // beside it, so nothing of the drawing reaches as far below the pointer
    // as the arrow's tail does.
    let (_, _, _, arrow_bottom) = reach(&resting);
    let (left, top, right, bottom) = reach(&named);
    assert!(
        bottom < arrow_bottom,
        "the arrow is still drawn beside the named beam: {named:?}"
    );
    // Both cursors name the pixel the pointer is on, and a beam's is its own
    // middle: a hotspot that moved would put every click a program made
    // through this cursor somewhere else.
    assert!(
        left < 0 && right > 0 && top < 0 && bottom > 0,
        "the named beam does not stand around the pixel the pointer is on: {named:?}"
    );
    // Within two pixels, as the frame the VM layer read it off allowed.
    let slack = 2 * crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
    assert!(
        (left + right).abs() <= slack && (top + bottom).abs() <= slack,
        "the named beam's middle stands off the pixel the pointer is on: {named:?}"
    );

    session.move_pointer(point(
        f64::from(rectangle.x + rectangle.width) + 100.0,
        f64::from(rectangle.y) + 20.0,
    ));
    assert_eq!(
        cursor(&session),
        resting,
        "the named cursor stayed after the pointer left the window that named it"
    );
}

/// Pointer lock requires keyboard focus, delivers accelerated and unaccelerated relative motion
/// while keeping pointer position fixed, and unlocks on focus change (warping to the client's
/// cursor hint).
#[test]
fn a_program_holds_the_pointer_and_the_keyboard_takes_it_back() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut game = session.connect_as(ProbeIdentity::new("game", 1));
    let window = game.create_window(&mut session, "Game", (800, 600), None);
    let id = session.window_id("Game");
    let rectangle = session.client_rectangle(id);
    let inside = point(
        f64::from(rectangle.x) + 100.0,
        f64::from(rectangle.y) + 100.0,
    );
    session.click(inside);
    session.roundtrip(&mut game);

    game.forget_events(&mut session);
    session.move_pointer_by(80.0, 60.0);
    session.roundtrip(&mut game);
    let free = relative_travel(&game);
    assert_eq!(free, (80.0, 60.0, 80.0, 60.0));
    let at = game
        .pointer_at(window)
        .expect("the program was told where the pointer is");
    assert_eq!(
        (at.0, at.1),
        (
            inside.x - f64::from(rectangle.x) + 80.0,
            inside.y - f64::from(rectangle.y) + 60.0
        ),
        "the pointer did not move as far as the hand reported"
    );
    let landed = pointer(&session);

    game.lock_pointer(&mut session, window);
    session.settle();
    session.roundtrip(&mut game);
    assert!(
        game.state.events.contains(&ProbeEvent::PointerLocked),
        "the desktop never let the program with the keyboard hold the pointer"
    );

    game.forget_events(&mut session);
    session.move_pointer_by(160.0, 0.0);
    session.move_pointer_by(0.0, 160.0);
    for (dx, dy) in [(37.0, -11.0), (-58.0, 24.0), (5.0, 5.0)] {
        session.move_pointer_by(dx, dy);
    }
    session.roundtrip(&mut game);
    assert_eq!(pointer(&session), landed, "the held pointer moved");
    assert_eq!(
        relative_travel(&game),
        (144.0, 178.0, 144.0, 178.0),
        "the program holding the pointer was not told the whole of the hand's motion"
    );
    assert!(
        game.pointer_at(window).is_none(),
        "the program holding the pointer was still given new positions"
    );

    let hint = (300.0, 200.0);
    game.hint_cursor(&mut session, window, hint);

    // A window that says nothing about what it is does not take the keyboard,
    // so it cannot end the hold by the program's own doing.
    let companion = game.create_window_saying_nothing(&mut session, "Game menu", (300, 200));
    session.roundtrip(&mut game);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(id),
        "the program holding the pointer took the keyboard by opening a window"
    );
    assert!(!game.state.events.contains(&ProbeEvent::PointerUnlocked));

    session.key(keys::ALT, true);
    session.tap(keys::TAB);
    session.key(keys::ALT, false);
    session.roundtrip(&mut game);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(session.window_id("Game menu"))
    );
    assert!(
        game.state.events.contains(&ProbeEvent::PointerUnlocked),
        "the program kept the pointer after the keyboard moved to another window"
    );
    assert_eq!(
        pointer(&session),
        point(
            f64::from(rectangle.x) + hint.0,
            f64::from(rectangle.y) + hint.1
        ),
        "the pointer did not come back where the program said it drew its own cursor"
    );
    let released = pointer(&session);
    session.move_pointer_by(140.0, 90.0);
    assert_eq!(
        pointer(&session),
        point(released.x + 140.0, released.y + 90.0),
        "the pointer does not answer the hand after the hold ended"
    );
    let _ = companion;
}

fn relative_travel(probe: &Probe) -> (f64, f64, f64, f64) {
    probe.relative_motions().into_iter().fold(
        (0.0, 0.0, 0.0, 0.0),
        |sum, (dx, dy, dx_unaccelerated, dy_unaccelerated)| {
            (
                sum.0 + dx,
                sum.1 + dy,
                sum.2 + dx_unaccelerated,
                sum.3 + dy_unaccelerated,
            )
        },
    )
}

/// Dropping a torn-off tab over bare desktop must deliver the physical drop event before
/// cancelling/finishing; a client told only that nothing accepted the drag snaps the window back.
#[test]
fn a_window_torn_off_into_a_drag_stays_where_it_is_dropped_on_bare_desktop() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut browser = session.connect_as(ProbeIdentity::new("browser", 1));
    let window = browser.create_window(&mut session, "Browser", (500, 400), None);
    let rectangle = session.client_rectangle(session.window_id("Browser"));
    session.move_pointer(middle(rectangle));
    session.button(true);
    session.roundtrip(&mut browser);
    let press = browser.last_press().expect("the press reached the program");

    let carried = browser.create_unmapped_window(&mut session, "Torn-off tab", (240, 180), None);
    let grab = (120, 16);
    browser.start_window_carrying_drag(&mut session, window, press, carried, grab);
    let torn_off = session.window_id("Torn-off tab");

    let drop = point(
        f64::from(rectangle.x + rectangle.width) + 200.0,
        f64::from(rectangle.y) + 150.0,
    );
    for step in 1..=8 {
        let travel = f64::from(step) / 8.0;
        let from = middle(rectangle);
        session.move_pointer(point(
            from.x + (drop.x - from.x) * travel,
            from.y + (drop.y - from.y) * travel,
        ));
    }
    session.button(false);
    session.roundtrip(&mut browser);
    assert_eq!(
        browser.state.data.source_events,
        ["drop-performed", "cancelled"],
        "the drag carrying a window did not end with the drop and then its refusal"
    );
    let standing = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == torn_off)
        .expect("the dropped window is gone");
    assert!(
        standing.shell.alive() && standing.mapped && standing.presentation.shown,
        "the dropped window left nothing of itself on the desktop"
    );
    let placed = standing.client_rectangle();
    assert_eq!(
        (placed.x, placed.y),
        (drop.x as i32 - grab.0, drop.y as i32 - grab.1),
        "the dropped window does not stand where it was let go"
    );
}

/// How many pointers the slow program below holds: its own and this many
/// more. Each motion then reaches it as some fourteen kilobytes, so a few
/// motions fill the part of its socket that replaceable motion may use.
const SLOW_PROGRAM_POINTER_COPIES: u32 = 511;

fn jiggle_then_step(
    session: &mut HeadlessSession,
    from: crate::model::Point,
) -> crate::model::Point {
    for _ in 0..64 {
        session.move_pointer(point(from.x + 2.0, from.y));
        session.move_pointer(from);
    }
    let newest = point(from.x + 12.0, from.y + 7.0);
    session.move_pointer(newest);
    newest
}

#[derive(Debug, Default)]
struct PointerCopyReading {
    positions: usize,
    last: Option<(f64, f64)>,
    presses: Vec<Option<(f64, f64)>>,
}

fn pointer_copy_reading(probe: &Probe) -> Vec<PointerCopyReading> {
    let copies = usize::try_from(SLOW_PROGRAM_POINTER_COPIES).unwrap();
    let mut reading = (0..copies)
        .map(|_| PointerCopyReading::default())
        .collect::<Vec<_>>();
    for (place, told) in &probe.state.pointer_copies {
        let copy = &mut reading[usize::try_from(*place).unwrap()];
        match told {
            ProbePointerCopyEvent::Enter { x, y, .. } | ProbePointerCopyEvent::Motion { x, y } => {
                copy.positions += 1;
                copy.last = Some((*x, *y));
            }
            ProbePointerCopyEvent::Frame => {}
            ProbePointerCopyEvent::Left => copy.last = None,
            ProbePointerCopyEvent::Pressed => copy.presses.push(copy.last),
        }
    }
    reading
}

fn own_pointer_presses(probe: &Probe, window: usize) -> Vec<Option<(f64, f64)>> {
    let mut last = None;
    let mut presses = Vec::new();
    for event in &probe.state.events {
        match event {
            ProbeEvent::PointerAt { window: at, x, y } if *at == window => last = Some((*x, *y)),
            ProbeEvent::PointerLeave { .. } => last = None,
            ProbeEvent::Button { pressed: true, .. } => presses.push(last),
            _ => {}
        }
    }
    presses
}

/// Holds 512 pointers (tens of KiB per motion) to hit the 1/4-socket (64 KiB max) coalescing
/// threshold; because Wayland buttons carry no coordinates, the newest position must flush before
/// any click even under backlog.
#[test]
fn a_program_that_stops_reading_is_kept_and_told_the_newest_position_before_each_click() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::single("Virtual-1", DESKTOP.0, DESKTOP.1).capture_logs(),
    );
    let mut slow = session.connect();
    slow.add_pointers(&mut session, SLOW_PROGRAM_POINTER_COPIES);
    let window = slow.create_window(&mut session, "Slow reader", (320, 240), None);
    let rectangle = session.client_rectangle(session.window_id("Slow reader"));
    let resting = middle(rectangle);
    session.move_pointer(resting);
    session.roundtrip(&mut slow);
    let local =
        |at: crate::model::Point| (at.x - f64::from(rectangle.x), at.y - f64::from(rectangle.y));
    assert_eq!(slow.pointer_at(window), Some(local(resting)));
    let pressure_before = session.logged("wayland_client_backpressure").len();
    let relief_before = session.logged("wayland_client_backpressure_relieved").len();
    let disconnects_before = session
        .logged("wayland_client_backpressure_disconnect")
        .len();

    // The program reads only when the test pumps it, so from here until the
    // next round trip it reads nothing at all.
    slow.forget_events(&mut session);
    slow.state.pointer_copies.clear();
    let newest = jiggle_then_step(&mut session, resting);
    assert!(
        session.logged("wayland_client_backpressure")[pressure_before..]
            .iter()
            .any(|record| record["message"]
                .as_str()
                .is_some_and(|message| message.starts_with("retaining replaceable pointer motion"))),
        "the desktop never began keeping only the newest motion for the program that stopped reading"
    );

    // The program catches up and nothing moves or clicks: the newest position
    // still reaches it, on the desktop's own accord.
    session.roundtrip(&mut slow);
    assert_eq!(
        slow.pointer_at(window),
        Some(local(newest)),
        "the program that caught up was never told where the pointer finally stopped"
    );
    for (place, copy) in pointer_copy_reading(&slow).iter().enumerate() {
        assert!(
            copy.positions < 129,
            "pointer {place} was told all {} positions: nothing was coalesced",
            copy.positions
        );
        assert_eq!(
            copy.last,
            Some(local(newest)),
            "pointer {place} of the program that caught up was never told where the pointer finally stopped"
        );
    }
    assert!(
        session.logged("wayland_client_backpressure_relieved").len() > relief_before,
        "the program's catching up was not recorded as relief"
    );

    session.button(true);
    session.button(false);
    session.roundtrip(&mut slow);
    assert_eq!(
        own_pointer_presses(&slow, window),
        vec![Some(local(newest))],
        "the program's click was not placed where the pointer stopped"
    );
    for (place, copy) in pointer_copy_reading(&slow).iter().enumerate() {
        assert_eq!(
            copy.presses,
            vec![Some(local(newest))],
            "pointer {place} was told a click somewhere else than where the pointer stopped"
        );
    }

    // Again, but the click comes while the program is still behind: the
    // newest position has to be sent ahead of it.
    slow.forget_events(&mut session);
    slow.state.pointer_copies.clear();
    let pressure_before = session.logged("wayland_client_backpressure").len();
    let newest = jiggle_then_step(&mut session, newest);
    session.button(true);
    session.button(false);
    assert!(
        session.logged("wayland_client_backpressure")[pressure_before..]
            .iter()
            .any(|record| {
                record["message"].as_str().is_some_and(|message| {
                    message.starts_with("retaining replaceable pointer motion")
                })
            }),
        "the second burst never filled the program's socket far enough to coalesce"
    );
    session.roundtrip(&mut slow);
    assert_eq!(
        own_pointer_presses(&slow, window),
        vec![Some(local(newest))],
        "a click made while the program was behind was not placed where the pointer stopped"
    );
    for (place, copy) in pointer_copy_reading(&slow).iter().enumerate() {
        assert!(
            copy.positions < 129,
            "pointer {place} was told all {} positions: nothing was coalesced",
            copy.positions
        );
        assert_eq!(
            copy.presses,
            vec![Some(local(newest))],
            "pointer {place} was told a click made while the program was behind somewhere \
             else than where the pointer stopped"
        );
    }
    assert_eq!(
        session
            .logged("wayland_client_backpressure_disconnect")
            .len(),
        disconnects_before,
        "the desktop dropped the program that stopped reading"
    );
}

#[test]
fn a_late_pointer_receives_enter_before_a_button_without_another_motion() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut editor = session.connect();
    editor.add_pointers(&mut session, 1);
    assert!(
        editor.state.pointer_copies.is_empty(),
        "there is no focus to enter"
    );
    let window = editor.create_window(&mut session, "Late pointer", (500, 300), None);
    let id = session.window_id("Late pointer");
    let rect = session.client_rectangle(id);
    session.move_pointer(point(f64::from(rect.x) + 20.0, f64::from(rect.y) + 30.0));
    session.roundtrip(&mut editor);
    let serial = editor.enter_serial(window).unwrap();
    let old_enters = editor
        .state
        .events
        .iter()
        .filter(|event| matches!(event, ProbeEvent::PointerEnter { .. }))
        .count();
    editor.state.pointer_copies.clear();
    let mut foreign = session.connect();
    foreign.add_pointers(&mut session, 1);
    assert!(
        foreign.state.pointer_copies.is_empty(),
        "another client's focus cannot initialize this resource"
    );
    editor.add_pointers(&mut session, 1);
    assert_eq!(
        editor.state.pointer_copies,
        [
            (
                1,
                ProbePointerCopyEvent::Enter {
                    serial,
                    x: 20.0,
                    y: 30.0
                }
            ),
            (1, ProbePointerCopyEvent::Frame),
        ]
    );
    session.button(true);
    session.button(false);
    session.roundtrip(&mut editor);
    assert!(editor
        .state
        .pointer_copies
        .contains(&(1, ProbePointerCopyEvent::Pressed)));
    assert_eq!(
        editor
            .state
            .events
            .iter()
            .filter(|event| matches!(event, ProbeEvent::PointerEnter { .. }))
            .count(),
        old_enters
    );
    editor.hide_cursor_from_copy(&mut session, 1, serial);
    assert_eq!(
        session.runtime.wayland.pointer_cursor,
        crate::desktop_protocol::PointerCursor::Hidden
    );
    editor.set_cursor_shape(&mut session, serial, ProbeCursorShape::Default);
    assert_eq!(
        session.runtime.wayland.pointer_cursor,
        crate::desktop_protocol::PointerCursor::Default
    );
    editor.state.pointer_copies.clear();
    session.move_pointer_by(1.0, 0.0);
    session.roundtrip(&mut editor);
    assert!(!editor
        .state
        .pointer_copies
        .iter()
        .any(|(_, event)| matches!(event, ProbePointerCopyEvent::Enter { .. })));
}

/// Adopted Xwayland (XWaylandClientData over an internal socketpair, not ClientState) and other
/// broker-inserted socketpair clients get the same enlarged send buffer, pointer coalescing, and
/// backpressure telemetry.
#[test]
fn a_stalled_xwayland_client_gets_send_buffer_motion_coalescing_and_telemetry() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::single("Virtual-1", DESKTOP.0, DESKTOP.1).capture_logs(),
    );

    let (reference_left, _reference_right) =
        UnixStream::pair().expect("create reference socketpair");
    let expected_send_buffer = configure_wayland_socket_send_buffer(reference_left.as_raw_fd())
        .expect("measure enlarged Wayland send buffer on this host");

    let mut xwayland_socket = None;
    let prepared = XWayland::prepare_with_launcher(
        1,
        Vec::new(),
        Vec::<(String, String)>::new(),
        Stdio::null(),
        Stdio::null(),
        initialize_x11_frame_clocks,
        |_, descriptors| {
            xwayland_socket = Some(UnixStream::from(descriptors.wayland.try_clone_to_owned()?));
            Ok(smithay::xwayland::XWaylandProcess::new(|| {
                Ok(ExitStatus::from_raw(0))
            }))
        },
    )
    .expect("prepare Xwayland socketpair");
    let (xwayland_server, xwayland_client) = prepared
        .adopt(&session.runtime.wayland.display_handle)
        .expect("adopt Xwayland connection");
    assert!(
        xwayland_client.get_data::<XWaylandClientData>().is_some()
            && xwayland_client.get_data::<ClientState>().is_none(),
        "adopted Xwayland must carry XWaylandClientData, not ClientState"
    );
    let xwayland_fd = client_socket_fd(
        &session.runtime.wayland.display_handle,
        &xwayland_client.id(),
    )
    .expect("resolve Xwayland socket fd");
    assert_eq!(
        wayland_socket_queue(xwayland_fd)
            .expect("inspect Xwayland send buffer")
            .send_buffer_bytes,
        expected_send_buffer,
        "adopted Xwayland did not automatically receive the enlarged Wayland send buffer"
    );
    assert!(
        backpressure_for_client(
            &session.runtime.wayland.client_backpressure,
            &session.runtime.wayland.display_handle,
            &xwayland_client.id(),
        )
        .is_some(),
        "adopted Xwayland was not registered in the backpressure registry"
    );
    const FAKE_XWAYLAND_PID: u32 = 54321;
    session
        .runtime
        .wayland
        .set_client_diagnostic_pid(&xwayland_client.id(), FAKE_XWAYLAND_PID);

    // Other broker-inserted socketpair clients (the silent X server fixture
    // and launch helpers like the X drag bridge) go through the same display
    // creation hook and get the enlarged send buffer and registry entry too.
    let silent_dir = tempfile::tempdir().expect("create silent X server tempdir");
    let (_silent_display, _silent_peer) = session
        .runtime
        .hold_a_launch_on_a_silent_x_server_at(silent_dir.path(), 77)
        .expect("connect silent X server");
    let silent_client = session
        .runtime
        .wayland
        .xwayland
        .iter()
        .find(|instance| instance.display_number == 77)
        .expect("silent X server recorded")
        .client
        .id();
    let silent_fd = client_socket_fd(&session.runtime.wayland.display_handle, &silent_client)
        .expect("resolve silent X server socket fd");
    assert_eq!(
        wayland_socket_queue(silent_fd)
            .expect("inspect silent X server send buffer")
            .send_buffer_bytes,
        expected_send_buffer,
        "silent X server socketpair did not receive the enlarged Wayland send buffer"
    );
    assert!(
        backpressure_for_client(
            &session.runtime.wayland.client_backpressure,
            &session.runtime.wayland.display_handle,
            &silent_client,
        )
        .is_some(),
        "silent X server was not registered in the backpressure registry"
    );
    session.runtime.stop_silent_x_server_keeping_its_entry(77);
    session.runtime.retire_stopped_silent_x_server(77);

    let mut xwayland = session.connect_stream(xwayland_socket.unwrap());
    xwayland.add_pointers(&mut session, SLOW_PROGRAM_POINTER_COPIES);
    xwayland.add_relative_pointers(&mut session);
    let window = xwayland.create_window(&mut session, "Xwayland Client", (400, 300), None);
    let rectangle = session.client_rectangle(session.window_id("Xwayland Client"));
    let resting = middle(rectangle);
    session.click(resting);
    session.roundtrip(&mut xwayland);
    let local =
        |at: crate::model::Point| (at.x - f64::from(rectangle.x), at.y - f64::from(rectangle.y));
    assert_eq!(xwayland.pointer_at(window), Some(local(resting)));

    let pressure_before = session.logged("wayland_client_backpressure").len();
    let relief_before = session.logged("wayland_client_backpressure_relieved").len();
    let disconnects_before = session
        .logged("wayland_client_backpressure_disconnect")
        .len();
    xwayland.forget_events(&mut session);
    xwayland.state.pointer_copies.clear();
    let newest = jiggle_then_step(&mut session, resting);
    let pressure_logs = &session.logged("wayland_client_backpressure")[pressure_before..];
    assert!(
        pressure_logs.iter().any(|record| {
            record["pid"].as_i64() == Some(i64::from(FAKE_XWAYLAND_PID))
                && record["message"]
                    .as_str()
                    .is_some_and(|msg| msg.starts_with("retaining replaceable pointer motion"))
        }),
        "stalled Xwayland did not log backpressure motion coalescing with its PID: {pressure_logs:?}"
    );
    session.roundtrip(&mut xwayland);
    assert_eq!(
        xwayland.pointer_at(window),
        Some(local(newest)),
        "Xwayland did not receive the newest position on catch-up"
    );
    for (place, copy) in pointer_copy_reading(&xwayland).iter().enumerate() {
        assert!(
            copy.positions < 129,
            "Xwayland pointer {place} was told all {} positions: nothing was coalesced",
            copy.positions
        );
        assert_eq!(copy.last, Some(local(newest)));
    }
    assert!(
        session.logged("wayland_client_backpressure_relieved").len() > relief_before,
        "Xwayland backpressure relief was not recorded"
    );
    session.button(true);
    session.button(false);
    session.roundtrip(&mut xwayland);
    assert_eq!(
        own_pointer_presses(&xwayland, window),
        vec![Some(local(newest))]
    );

    // 2. Relative pointer motion under a locked pointer also coalesces
    // additively under backpressure without losing any hand travel.
    xwayland.lock_pointer(&mut session, window);
    session.settle();
    session.roundtrip(&mut xwayland);
    assert!(
        xwayland.state.events.contains(&ProbeEvent::PointerLocked),
        "Xwayland pointer lock was not granted"
    );
    xwayland.forget_events(&mut session);
    let pressure_before = session.logged("wayland_client_backpressure").len();
    let relief_before = session.logged("wayland_client_backpressure_relieved").len();
    let mut expected_dx = 0.0;
    let mut expected_dy = 0.0;
    for step in 0..128 {
        let dx = if step % 2 == 0 { 3.0 } else { -1.0 };
        let dy = if step % 3 == 0 { 2.0 } else { -0.5 };
        expected_dx += dx;
        expected_dy += dy;
        session.move_pointer_by(dx, dy);
    }
    assert!(
        session.logged("wayland_client_backpressure")[pressure_before..]
            .iter()
            .any(|record| record["pid"].as_i64() == Some(i64::from(FAKE_XWAYLAND_PID))),
        "locked-pointer relative motion on stalled Xwayland never triggered backpressure coalescing"
    );
    session.roundtrip(&mut xwayland);
    let delivered_relatives = xwayland.relative_motions();
    assert!(
        delivered_relatives.len() < 128,
        "all {} relative motions reached stalled Xwayland without coalescing",
        delivered_relatives.len()
    );
    let travel = relative_travel(&xwayland);
    assert!(
        (travel.0 - expected_dx).abs() < 1e-3
            && (travel.1 - expected_dy).abs() < 1e-3
            && (travel.2 - expected_dx).abs() < 1e-3
            && (travel.3 - expected_dy).abs() < 1e-3,
        "coalesced relative motion lost travel: expected ({expected_dx}, {expected_dy}), got {travel:?}"
    );
    assert!(
        session.logged("wayland_client_backpressure_relieved").len() > relief_before,
        "locked-pointer backpressure relief was not recorded"
    );
    assert_eq!(
        session
            .logged("wayland_client_backpressure_disconnect")
            .len(),
        disconnects_before,
        "stalled Xwayland was unexpectedly disconnected during recovery"
    );

    for _ in 0..64 {
        session.move_pointer_by(4.0, -2.0);
    }
    drop(xwayland_server);
    assert!(
        session.logged("wayland_client_backpressure_disconnect")[disconnects_before..]
            .iter()
            .any(|record| record["pid"].as_i64() == Some(i64::from(FAKE_XWAYLAND_PID))),
        "disconnecting a backpressured Xwayland did not log wayland_client_backpressure_disconnect"
    );
    assert!(
        !session
            .runtime
            .wayland
            .client_backpressure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&xwayland_fd),
        "disconnected Xwayland fd remained in WaylandState::client_backpressure"
    );
    drop(xwayland);
}
