//! Controlled protocol schedules retained beside full/protocols' installed
//! witnesses. These use real Wayland and pinned X peers, not installed toolkit
//! processes, physical devices, composed capture or scanout.

use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::probe::*;
use super::x_probe::*;
use super::*;

fn record(session: &HeadlessSession, id: u64) -> &WindowRecord {
    session.window_record(id)
}

fn launch_terminal(session: &mut HeadlessSession) -> StartedLaunch {
    let before = session.launches().len();
    session.chord(&[keys::LEFT_META], keys::Q);
    assert_eq!(session.launches().len(), before + 1);
    match &session.launches()[before] {
        HeadlessLaunch::Started(launch) => {
            assert_eq!(launch.application_id, "seedterm");
            launch.clone()
        }
        launch => panic!("the declared terminal did not launch: {launch:?}"),
    }
}

#[test]
fn a_launch_delayed_until_after_a_desktop_switch_keeps_its_original_desktop() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display().application(StandIn::seedterm()),
    );
    let original_launch = launch_terminal(&mut session);
    let mut original = session.connect_launch(&original_launch);
    original.create_window(&mut session, "Original terminal", (600, 400), None);
    let original_id = session.window_id("Original terminal");

    session.chord(&[keys::LEFT_META], keys::F2);
    assert!(!record(&session, original_id).presentation.shown);
    let delayed_launch = launch_terminal(&mut session);
    assert_ne!(delayed_launch.serial, original_launch.serial);
    assert_ne!(
        delayed_launch.launch_context,
        original_launch.launch_context
    );
    // The client does not even connect until after desktop 1 is restored.
    // Advancing behavior time while it is held cannot manufacture its window.
    session.advance(Duration::from_secs(5));
    assert!(!session.runtime.wayland.windows.iter().any(|window| {
        window.application_instance
            == Some(DesktopApplicationInstance::Launch {
                serial: delayed_launch.serial,
            })
    }));
    session.chord(&[keys::LEFT_META], keys::F1);
    assert!(record(&session, original_id).presentation.shown);
    assert_eq!(session.runtime.wayland.focused_window, Some(original_id));

    let mut delayed = session.connect_launch(&delayed_launch);
    let delayed_window = delayed.create_window(&mut session, "Delayed terminal", (500, 300), None);
    let delayed_id = session.window_id("Delayed terminal");
    let arrived = record(&session, delayed_id);
    assert_eq!(arrived.launch_context, delayed_launch.launch_context);
    assert_eq!(
        arrived.application_instance,
        Some(DesktopApplicationInstance::Launch {
            serial: delayed_launch.serial
        })
    );
    assert!(arrived.mapped && !arrived.presentation.shown);
    assert_eq!(session.runtime.wayland.focused_window, Some(original_id));
    original.forget_events(&mut session);
    delayed.forget_events(&mut session);
    session.tap(keys::L);
    session.roundtrip(&mut original);
    session.roundtrip(&mut delayed);
    assert_eq!(original.keys(), [(keys::L, true), (keys::L, false)]);
    assert!(
        delayed.keys().is_empty(),
        "the late hidden window stole keyboard input"
    );

    session.chord(&[keys::LEFT_META], keys::F2);
    assert!(record(&session, delayed_id).presentation.shown);
    assert!(!record(&session, original_id).presentation.shown);
    assert_eq!(session.runtime.wayland.focused_window, Some(delayed_id));
    original.forget_events(&mut session);
    delayed.forget_events(&mut session);
    session.tap(keys::W);
    session.roundtrip(&mut delayed);
    session.roundtrip(&mut original);
    assert_eq!(delayed.keys(), [(keys::W, true), (keys::W, false)]);
    assert!(original.keys().is_empty());
    delayed.close_window(&mut session, delayed_window);
    assert!(!session
        .runtime
        .wayland
        .windows
        .iter()
        .any(|window| window.id == delayed_id));
    session.chord(&[keys::LEFT_META], keys::F1);
    assert!(record(&session, original_id).presentation.shown);
    assert_eq!(session.runtime.wayland.focused_window, Some(original_id));
    delayed.disconnect(&mut session);
    original.disconnect(&mut session);
}

#[test]
fn a_popup_opened_under_a_held_press_does_not_receive_its_roots_release() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut client = session.connect_as(ProbeIdentity::new("popup-probe", 1));
    let window = client.create_window(&mut session, "Popup root", (600, 400), None);
    let id = session.window_id("Popup root");
    let rectangle = session.client_rectangle(id);
    let at = middle(rectangle);
    session.move_pointer(at);
    client.forget_events(&mut session);
    session.pointer_button(SECONDARY_BUTTON, true);
    session.roundtrip(&mut client);
    let press = client
        .last_press()
        .expect("the root received its actual press serial");
    let popup = client.create_popup_on(
        &mut session,
        ProbeSurface::Window(window),
        Rect {
            x: rectangle.width / 2 - 10,
            y: rectangle.height / 2 - 10,
            width: 1,
            height: 1,
        },
        (220, 140),
        Some(press),
    );
    assert!(client
        .state
        .surface_events
        .contains(&ProbeSurfaceEvent::KeyboardEnter(ProbeSurface::Popup(
            popup
        ))));
    let (x, y, width, height) = client.state.popups[popup].placed.unwrap();
    let popup_rectangle = Rect {
        x: rectangle.x + x,
        y: rectangle.y + y,
        width,
        height,
    };
    let tremor_at = crate::model::Point {
        x: at.x + 1.0,
        y: at.y,
    };
    assert!(
        popup_rectangle.contains(at) && popup_rectangle.contains(tremor_at),
        "the popup must cover both the press and tremor points: {popup_rectangle:?}, {at:?}, {tremor_at:?}"
    );
    // A configured/mapped popup and elapsed behavior time are not a release.
    session.advance(Duration::from_secs(2));
    assert!(!client
        .state
        .surface_events
        .iter()
        .any(|event| matches!(event, ProbeSurfaceEvent::Relative { .. })));
    let before_tremor = client.state.surface_events.len();
    session.move_pointer_by(1.0, 0.0);
    session.roundtrip(&mut client);
    // The overlay keeps the absolute pointer route where the press began.
    // Its relative-pointer callback still delivers the hand's actual tremor
    // to that root, before the release; no absolute motion is owed here.
    let relative = client.state.surface_events[before_tremor..]
        .iter()
        .filter(|event| matches!(event, ProbeSurfaceEvent::Relative { .. }))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        relative,
        [ProbeSurfaceEvent::Relative {
            surface: Some(ProbeSurface::Window(window)),
            dx: 1.0,
            dy: 0.0,
            dx_unaccelerated: 1.0,
            dy_unaccelerated: 0.0,
        }],
        "the root did not consume the exact tremor before release: {:?}",
        client.state.surface_events
    );
    assert!(
        !client.state.surface_events.iter().any(|event| matches!(
            event,
            ProbeSurfaceEvent::PointerLeave(ProbeSurface::Window(received)) if *received == window
        )),
        "the held press left its root: {:?}",
        client.state.surface_events
    );
    assert!(!client
        .state
        .surface_events
        .iter()
        .any(|event| matches!(event, ProbeSurfaceEvent::Button { pressed: false, .. })));
    session.pointer_button(SECONDARY_BUTTON, false);
    session.roundtrip(&mut client);
    let buttons = client
        .state
        .surface_events
        .iter()
        .filter_map(|event| match event {
            ProbeSurfaceEvent::Button {
                surface,
                button,
                pressed,
                ..
            } => Some((*surface, *button, *pressed)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        buttons,
        [
            (Some(ProbeSurface::Window(window)), SECONDARY_BUTTON, true),
            (Some(ProbeSurface::Window(window)), SECONDARY_BUTTON, false),
        ]
    );
    assert!(!client.state.popups[popup].dismissed);

    client.forget_events(&mut session);
    session.tap(keys::ESCAPE);
    session.roundtrip(&mut client);
    let keys = client
        .state
        .surface_events
        .iter()
        .filter_map(|event| match event {
            ProbeSurfaceEvent::Key {
                surface,
                key,
                pressed,
            } => Some((*surface, *key, *pressed)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            (Some(ProbeSurface::Popup(popup)), keys::ESCAPE, true),
            (Some(ProbeSurface::Popup(popup)), keys::ESCAPE, false),
        ]
    );
    // Closing is the client's response to the received Escape, not a broker
    // shortcut or an assumption that absence means the key was consumed.
    client.close_popup(&mut session, popup);
    client.forget_events(&mut session);
    session.tap(keys::L);
    session.roundtrip(&mut client);
    assert!(client
        .state
        .surface_events
        .contains(&ProbeSurfaceEvent::Key {
            surface: Some(ProbeSurface::Window(window)),
            key: keys::L,
            pressed: true,
        }));
    assert!(client
        .state
        .surface_events
        .contains(&ProbeSurfaceEvent::Key {
            surface: Some(ProbeSurface::Window(window)),
            key: keys::L,
            pressed: false,
        }));
    client.disconnect(&mut session);
}

#[test]
fn a_nested_popup_is_constrained_in_its_parents_coordinates() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let output = session.layout()[0];
    let mut client = session.connect_as(ProbeIdentity::new("popup-probe", 1));
    let window = client.create_window(&mut session, "Nested popup root", (600, 400), None);
    let root = session.client_rectangle(session.window_id("Nested popup root"));
    let popup = client.create_popup(
        &mut session,
        window,
        Rect {
            x: root.width - 10,
            y: 80,
            width: 1,
            height: 1,
        },
        (220, 140),
    );
    let (parent_x, parent_y, parent_width, _) = client.state.popups[popup].placed.unwrap();
    let submenu_width = 700;
    // It fits on the output but cannot fit to the right of its parent. A
    // root-relative constraint accidentally reused for this parent is wrong.
    assert!(root.x + parent_x + parent_width + submenu_width > output.x + output.width);
    let submenu = client.create_popup_on(
        &mut session,
        ProbeSurface::Popup(popup),
        Rect {
            x: parent_width - 1,
            y: 20,
            width: 1,
            height: 1,
        },
        (submenu_width, 160),
        None,
    );
    let (x, y, width, height) = client.state.popups[submenu].placed.unwrap();
    assert_eq!((width, height), (submenu_width, 160));
    let left = root.x + parent_x + x;
    let top = root.y + parent_y + y;
    assert!(
        left >= output.x && left + width <= output.x + output.width,
        "the nested popup escaped horizontally: {left}..{} on {output:?}",
        left + width
    );
    assert!(
        top >= output.y && top + height <= output.y + output.height,
        "the nested popup escaped vertically: {top}..{} on {output:?}",
        top + height
    );
    client.close_popup(&mut session, submenu);
    assert!(
        !client.state.popups[popup].dismissed,
        "closing a submenu dismissed its parent"
    );
    client.close_popup(&mut session, popup);
    client.disconnect(&mut session);
}

#[test]
fn two_x_servers_keep_each_windows_identity_and_committed_buffer() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (first_launch, first_terminal, first_display) =
        session.open_terminal_titled("First terminal");
    let (second_launch, second_terminal, second_display) =
        session.open_terminal_titled("Second terminal");
    assert_ne!(first_display, second_display);
    let mut first = session.x_connect(first_display);
    let mut second = session.x_connect(second_display);
    let a = first.create_window(
        &mut session,
        "First X peer",
        (320, 240),
        InputModel::Passive,
    );
    let b = second.create_window(
        &mut session,
        "Second X peer",
        (320, 240),
        InputModel::Passive,
    );
    let a_id = session.window_id("First X peer");
    let b_id = session.window_id("Second X peer");
    for (id, launch) in [(a_id, &first_launch), (b_id, &second_launch)] {
        assert!(record(&session, id).presented());
        assert_eq!(
            record(&session, id).application_instance,
            Some(DesktopApplicationInstance::Launch {
                serial: launch.serial
            })
        );
        assert_eq!(record(&session, id).launch_context, launch.launch_context);
    }
    // Both peers have completed Map, but neither has produced its expected
    // buffer. Even the first peer's completed paint cannot finish the second.
    assert_ne!(session.window_colour(a_id), Some(0x00e0_1020));
    assert_ne!(session.window_colour(b_id), Some(0x0010_c040));
    first.fill(&mut session, a, 0x00e0_1020);
    session.wait_for("the first X peer to finish its held paint", |session| {
        // Xwayland may spend the current frame callback on its initial background, so advance
        // frames until the buffer arrives.
        session.advance_a_frame();
        assert!(record(session, a_id).presented());
        assert!(record(session, b_id).presented());
        session.window_colour(a_id) == Some(0x00e0_1020)
    });
    assert_ne!(session.window_colour(b_id), Some(0x0010_c040));
    second.fill(&mut session, b, 0x0010_c040);
    session.wait_for(
        "both exact X windows to commit their own colours",
        |session| {
            session.advance_a_frame();
            session.window_colour(a_id) == Some(0x00e0_1020)
                && session.window_colour(b_id) == Some(0x0010_c040)
        },
    );
    let a_before = session
        .window_buffer_commit(a_id)
        .expect("the first X peer committed");
    assert!(
        session.window_buffer_commit(b_id).is_some(),
        "the second X peer committed no buffer"
    );
    // A successful X request or another server's paint cannot supply the
    // requested window's new buffer. Wait for this exact changed colour/commit.
    first.fill(&mut session, a, 0x0020_30e0);
    session.wait_for("the first X peer's replacement buffer", |session| {
        session.advance_a_frame();
        session.window_colour(a_id) == Some(0x0020_30e0)
            && session
                .window_buffer_commit(a_id)
                .is_some_and(|commit| commit != a_before)
    });
    assert_eq!(session.window_colour(b_id), Some(0x0010_c040));
    first.destroy(&mut session, a);
    session.wait_for("only the first X peer to retire", |session| {
        !session
            .runtime
            .wayland
            .windows
            .iter()
            .any(|window| window.id == a_id)
    });
    assert!(record(&session, b_id).mapped);
    second.fill(&mut session, b, 0x00a0_2080);
    session.wait_for(
        "the surviving X peer to commit after the other retired",
        |session| {
            session.advance_a_frame();
            session.window_colour(b_id) == Some(0x00a0_2080)
        },
    );
    second.destroy(&mut session, b);
    session.wait_for("the second X peer to retire", |session| {
        !session
            .runtime
            .wayland
            .windows
            .iter()
            .any(|window| window.id == b_id)
    });
    first_terminal.disconnect(&mut session);
    second_terminal.disconnect(&mut session);
}

#[test]
fn switching_away_retires_the_popup_chain_but_same_root_keeps_nested_input() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut client = session.connect_as(ProbeIdentity::new("popup-switch", 703));
    let next = client.create_window(&mut session, "Next typing target", (500, 350), None);
    let root = client.create_window(&mut session, "Menu owner", (600, 400), None);
    let root_id = session.window_id("Menu owner");
    let next_id = session.window_id("Next typing target");
    let rectangle = session.client_rectangle(root_id);
    session.click(middle(rectangle));
    session.pointer_button(SECONDARY_BUTTON, true);
    session.roundtrip(&mut client);
    let serial = client.last_press().unwrap();
    let popup = client.create_popup_on(
        &mut session,
        ProbeSurface::Window(root),
        Rect {
            x: rectangle.width / 2,
            y: rectangle.height / 2,
            width: 1,
            height: 1,
        },
        (220, 140),
        Some(serial),
    );
    session.pointer_button(SECONDARY_BUTTON, false);
    session.roundtrip(&mut client);
    let nested = client.create_popup_on(
        &mut session,
        ProbeSurface::Popup(popup),
        Rect {
            x: 20,
            y: 20,
            width: 1,
            height: 1,
        },
        (100, 80),
        Some(serial),
    );
    assert!(session.runtime.wayland.keyboard.is_grabbed());
    client.forget_events(&mut session);
    // Re-applying the selected root must not turn a nested menu's keys into
    // toplevel input. This is the same synchronization every scene uses.
    session
        .runtime
        .wayland
        .synchronize_window_focus(Some(root_id));
    session.tap(keys::ESCAPE);
    session.roundtrip(&mut client);
    assert!(!client.state.popups[popup].dismissed && !client.state.popups[nested].dismissed);
    assert!(client
        .state
        .surface_events
        .contains(&ProbeSurfaceEvent::Key {
            surface: Some(ProbeSurface::Popup(nested)),
            key: keys::ESCAPE,
            pressed: true,
        }));
    // The actual desktop shortcut completes the switch, rather than a test
    // assigning canonical focus in place of the person's action.
    session.chord(&[keys::ALT], keys::TAB);
    session.roundtrip(&mut client);
    assert_eq!(session.runtime.wayland.focused_window, Some(next_id));
    assert!(client.state.popups[popup].dismissed && client.state.popups[nested].dismissed);
    assert!(!session.runtime.wayland.keyboard.is_grabbed());
    assert!(!session.runtime.wayland.pointer.is_grabbed());
    client.forget_events(&mut session);
    session.tap(keys::ESCAPE);
    session.roundtrip(&mut client);
    assert_eq!(
        client
            .state
            .surface_events
            .iter()
            .filter_map(|event| match event {
                ProbeSurfaceEvent::Key {
                    surface,
                    key: keys::ESCAPE,
                    pressed,
                } => Some((*surface, *pressed)),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec![
            (Some(ProbeSurface::Window(next)), true),
            (Some(ProbeSurface::Window(next)), false),
        ]
    );
    // Delayed client destruction cannot return focus to the retired owner.
    client.close_popup(&mut session, nested);
    client.close_popup(&mut session, popup);
    assert_eq!(session.runtime.wayland.focused_window, Some(next_id));
}
