//! Broker and generation contract for attended, service-scoped desktop input.
use super::launches::StandIn;
use super::private_bus::launch_terminal;
use super::probe::{middle, ProbeIdentity, ProbeSurfaceEvent};
use super::reload_services::PORTAL_POLICY_WIRE_VERSION;
use super::*;
use seeddesk_core::input_stream::{self, Configuration, Frame, Input};

const PATH: &str = "/org/freedesktop/portal/desktop/session/1_2/remote";

pub(super) fn input_session() -> (HeadlessSession, launches::StartedLaunch, OwnedFd, u64) {
    let (session, launch, mut inputs) = input_sessions(1);
    let (endpoint, input) = inputs.pop().unwrap();
    (session, launch, endpoint, input)
}

fn input_sessions(
    count: usize,
) -> (
    HeadlessSession,
    launches::StartedLaunch,
    Vec<(OwnedFd, u64)>,
) {
    let (mut session, launch) = input_session_fixture();
    let inputs = input_grants(&mut session, &launch, count);
    (session, launch, inputs)
}

fn input_session_fixture() -> (HeadlessSession, launches::StartedLaunch) {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .broker_effective_uid(unsafe { libc::geteuid() })
            .application(StandIn::seedterm()),
    );
    let launch = launch_terminal(&mut session);
    (session, launch)
}

/// Grants the input-only remote control card as a person does: once it has
/// settled and shows Allow lit beside Cancel, a click on Allow. Return alone
/// grants nothing.
fn click_allow(session: &mut HeadlessSession) {
    session.advance(Duration::from_millis(500));
    let opaque = |rgba: [u8; 4]| {
        session
            .runtime
            .wayland
            .desktop_scene
            .iter()
            .filter(move |element| element.pointer_opaque && element.rgba == rgba)
            .map(|element| element.rectangle)
            .collect::<Vec<_>>()
    };
    // Cancel at rest, and Allow lit on the same row: in the armed colour, or
    // in the hover colour when the pointer already stands on it (a button
    // that cannot be pressed keeps its resting face under the pointer).
    let palette = seeddesk_ui::appearance::theme::shell::ShellPalette::ORIGINAL;
    let cancel = opaque(palette.panel_control.premultiplied());
    let [cancel] = cancel.as_slice() else {
        panic!("the input-only card draws one Cancel: {cancel:?}")
    };
    let mut lit = opaque(palette.button_armed.premultiplied());
    lit.extend(opaque(palette.panel_control_hover.premultiplied()));
    let allow = lit
        .into_iter()
        .find(|rectangle| rectangle.y == cancel.y && rectangle.x > cancel.x)
        .expect("the settled card shows Allow lit beside Cancel");
    let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
    session.click(crate::model::Point {
        x: (f64::from(allow.x) + f64::from(allow.width) / 2.0) / unit,
        y: (f64::from(allow.y) + f64::from(allow.height) / 2.0) / unit,
    });
}

pub(super) fn input_grants(
    session: &mut HeadlessSession,
    launch: &launches::StartedLaunch,
    count: usize,
) -> Vec<(OwnedFd, u64)> {
    let mut approved = Vec::new();
    // Approve all sessions before opening any stream: a real local consent
    // press revokes streams already controlling the desktop.
    for index in 0..count {
        let path = if index == 0 {
            PATH.to_owned()
        } else {
            format!("{PATH}_{index}")
        };
        let calls = [
            serde_json::json!({"operation":"create_remote_session","request_handle":"/org/freedesktop/portal/desktop/request/1_2/create","session_handle":path}),
            serde_json::json!({"operation":"select_devices","request_handle":"/org/freedesktop/portal/desktop/request/1_2/devices","session_handle":path,"devices":3,"persist_mode":2}),
        ];
        for call in calls {
            let reply: serde_json::Value = session.ask_desktop_service(
                launch,
                &serde_json::json!({"version":PORTAL_POLICY_WIRE_VERSION,"call":call}),
            );
            assert_eq!(reply["reply"]["outcome"], "accepted");
        }
        let call = session.call_desktop_service_json(
            launch,
            &serde_json::json!({"version":PORTAL_POLICY_WIRE_VERSION,"call":{"operation":"start","request_handle":"/org/freedesktop/portal/desktop/request/1_2/start","session_handle":path}}),
        );
        assert!(!call.answered(), "an input grant waits for consent");
        click_allow(session);
        let reply: serde_json::Value = session.answer_json(&call);
        let input = reply["reply"]["input"]
            .as_u64()
            .expect("approved input identity");
        approved.push((path, input));
    }
    let mut inputs = Vec::new();
    for (path, input) in approved {
        let (endpoint, broker) = input_stream::pair().unwrap();
        let call = session.call_desktop_service_as_with_descriptor(launch, &serde_json::to_vec(&serde_json::json!({"version":PORTAL_POLICY_WIRE_VERSION,"call":{"operation":"begin_input","session_handle":path,"input":input}})).unwrap(), Some(broker));
        let reply: serde_json::Value = session.answer_json(&call);
        assert_eq!(reply["reply"]["outcome"], "accepted");
        let config = input_stream::receive::<Configuration>(&endpoint)
            .unwrap()
            .unwrap();
        assert_eq!((config.input, config.devices), (input, 3));
        assert_eq!(config.regions, session.layout());
        assert!(config.keymap.contains("xkb_keymap"));
        inputs.push((endpoint, input));
    }
    inputs
}

pub(super) fn endpoint_closed(fd: &OwnedFd) -> bool {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert!(unsafe { libc::poll(&mut poll, 1, 0) } >= 0);
    poll.revents & libc::POLLHUP != 0
}

#[test]
fn an_idle_input_stream_waits_for_packets_and_closure() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _, endpoint, input) = input_session();
    session.settle();
    assert!(
        !session.runtime.input_streams_need_poll(),
        "an idle stream has real wake sources"
    );
    input_stream::send(
        &endpoint,
        &Frame {
            sequence: 1,
            events: vec![Input::Motion { dx: 4.0, dy: 3.0 }],
        },
    )
    .unwrap();
    assert!(
        seeddesk_wait::ready(
            &session.event_loop,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap(),
        "a packet wakes the event loop"
    );
    let previous = session.runtime.wayland.physical_pointer.position();
    session.turn(Some(Duration::ZERO));
    session.settle();
    assert_ne!(
        session.runtime.wayland.physical_pointer.position(),
        previous
    );
    drop(endpoint);
    assert!(
        seeddesk_wait::ready(
            &session.event_loop,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap(),
        "closure wakes the event loop"
    );
    session.turn(Some(Duration::ZERO));
    session.settle();
    assert!(!session.runtime.input_streams.contains_key(&input));
}

#[test]
fn a_local_press_revokes_control_and_releases_its_modifiers_before_routing() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _, endpoint, input) = input_session();
    input_stream::send(
        &endpoint,
        &Frame {
            sequence: 1,
            events: vec![Input::Key {
                code: 29,
                pressed: true,
            }],
        },
    )
    .unwrap();
    session.runtime.maintain_input_streams();
    session.settle();
    assert!(session.runtime.wayland.keyboard.modifier_state().ctrl);
    session.key(keys::A, true);
    assert!(!session.runtime.input_streams.contains_key(&input));
    assert!(!session.runtime.wayland.keyboard.modifier_state().ctrl);
    assert!(endpoint_closed(&endpoint));
    session.key(keys::A, false);
}

#[test]
fn suspension_and_peer_eof_release_input_without_generation_permission_or_revival() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _, endpoint, input) = input_session();
    input_stream::send(
        &endpoint,
        &Frame {
            sequence: 1,
            events: vec![Input::Key {
                code: 42,
                pressed: true,
            }],
        },
    )
    .unwrap();
    session.runtime.maintain_input_streams();
    session.settle();
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    session.switch_away(1);
    assert!(session.runtime.input_streams.is_empty());
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    assert!(endpoint_closed(&endpoint));
    assert!(!session.runtime.input_streams.contains_key(&input));
    session.switch_back();
    assert!(session.runtime.input_streams.is_empty());
    assert!(endpoint_closed(&endpoint));
    let (mut session, _, endpoint, _) = input_session();
    drop(endpoint);
    session.runtime.maintain_input_streams();
    assert!(session.runtime.input_streams.is_empty());
}

fn inject(session: &mut HeadlessSession, endpoint: &OwnedFd, sequence: &mut u64, event: Input) {
    *sequence += 1;
    input_stream::send(
        endpoint,
        &Frame {
            sequence: *sequence,
            events: vec![event],
        },
    )
    .unwrap();
    session.runtime.maintain_input_streams();
    session.settle();
}

fn virtual_press(
    session: &mut HeadlessSession,
    source: u64,
    origin: crate::desktop_protocol::VirtualKeyOrigin,
    code: u32,
) -> crate::desktop_protocol::VirtualKeyInput {
    session.runtime.refresh_input_routing();
    let target = session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target
        .unwrap();
    assert!(matches!(
        target.target,
        crate::desktop_protocol::KeyInputTarget::Window { .. }
    ));
    crate::desktop_protocol::VirtualKeyInput {
        source,
        origin,
        target,
        code,
        state: ShortcutKeyState::Pressed,
    }
}

fn input_target(session: &mut HeadlessSession, title: &str) -> super::probe::Probe {
    let mut probe = session.connect_as(ProbeIdentity::new("calculator", 19));
    probe.create_window(session, title, (400, 300), None);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(session.window_id(title))
    );
    probe.forget_events(session);
    probe
}

#[test]
fn remote_revocation_releases_only_its_direct_and_virtual_sources() {
    use crate::desktop_protocol::{InputRoutingAction, KeyInputSource, VirtualKeyOrigin};
    seeddesk_test_seal::seal_test!();
    let (mut session, launch, endpoint, input) = input_session();
    let mut probe = input_target(&mut session, "Source union");
    let intents = session.runtime.wayland.recent_user_intents.len();
    let local = virtual_press(&mut session, 1, VirtualKeyOrigin::Local, 42);
    let remote = virtual_press(&mut session, 2, VirtualKeyOrigin::Remote { input }, 42);
    // Explicit native-policy answers test source transport, without minting
    // model tokens or claiming keyboard presentation coverage.
    session
        .runtime
        .headless_virtual_key_policy(local, false)
        .unwrap();
    let mut sequence = 0;
    inject(
        &mut session,
        &endpoint,
        &mut sequence,
        Input::Key {
            code: 42,
            pressed: true,
        },
    );
    session
        .runtime
        .headless_virtual_key_policy(remote, false)
        .unwrap();
    assert!(session
        .runtime
        .headless_virtual_key_policy(
            crate::desktop_protocol::VirtualKeyInput {
                origin: VirtualKeyOrigin::Local,
                ..remote
            },
            false
        )
        .is_err());
    assert!(!session
        .runtime
        .key_input_source_current(KeyInputSource::Remote { input: u64::MAX }));
    assert!(session.runtime.input_routing.physical.is_empty());
    session.roundtrip(&mut probe);
    assert_eq!(probe.keys(), [(42, true)]);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Modal,
        "the active grant indicator stands above clients"
    );
    let active_inventory = session.inventory();
    let stop_label = format!(
        "Stop desktop keyboard/mouse control for {}",
        launch.application_id
    );
    let (_, stop) = active_inventory.one("the active remote-control Stop", |node| {
        node.role == "button" && node.label == stop_label
    });
    assert!(stop.interaction.enabled && stop.interaction.supports_press);
    let stop_id = stop
        .control_id
        .clone()
        .expect("an exact retained share identity");
    assert!(stop_id.starts_with("portal-share-stop:"));
    assert!(stop.sources.iter().any(|source| {
        source.file.ends_with("desktop/portal_share_semantics.rs")
            && source.purpose == crate::widget_inspection::WidgetSourcePurpose::Action
    }));
    assert!(session
        .runtime
        .virtual_key_source_current(local.source, local.origin, local.target));

    session.runtime.stop_input_stream(input);
    assert!(
        session
            .runtime
            .virtual_key_source_current(local.source, local.origin, local.target),
        "synchronous grant retirement must preserve the unrelated local source"
    );
    session.settle();
    session.roundtrip(&mut probe);
    assert_eq!(
        session
            .runtime
            .wayland
            .desktop_input_routing
            .keyboard_target,
        Some(local.target),
        "the native target must survive the remote origin ending"
    );
    let retired_inventory = session.inventory();
    assert!(
        retired_inventory
            .all(|node| node.control_id.as_deref() == Some(stop_id.as_str()))
            .is_empty(),
        "ending this grant removes its exact retained Stop identity"
    );
    assert!(
        retired_inventory
            .all(|node| node.role == "button" && node.label == stop_label)
            .is_empty(),
        "ending the last grant removes its remote-control indicator"
    );
    assert!(matches!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Chrome | ScenePlane::Modal
    ));
    if session.runtime.wayland.desktop_appearance.scene_plane == ScenePlane::Modal {
        retired_inventory.one("the remaining truthful Camera status", |node| {
            node.role == "panel"
                && node.label == "Camera use cannot be checked"
                && node
                    .sources
                    .iter()
                    .any(|source| source.file.ends_with("desktop/camera_awareness_ui.rs"))
        });
    }
    assert!(endpoint_closed(&endpoint));
    assert!(!session
        .runtime
        .key_input_source_current(KeyInputSource::Remote { input }));
    assert!(!session.runtime.virtual_key_source_current(
        remote.source,
        remote.origin,
        remote.target
    ));
    assert!(session
        .runtime
        .virtual_key_source_current(local.source, local.origin, local.target));
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    assert_eq!(probe.keys(), [(42, true)]);
    assert!(session
        .runtime
        .headless_virtual_key_policy(remote, false)
        .is_err());
    assert_eq!(session.runtime.wayland.recent_user_intents.len(), intents);
    session
        .runtime
        .headless_virtual_key_policy(
            crate::desktop_protocol::VirtualKeyInput {
                state: ShortcutKeyState::Released,
                ..local
            },
            false,
        )
        .unwrap();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys {
            source: local.source,
        })
        .unwrap();
    session.roundtrip(&mut probe);
    assert_eq!(probe.keys(), [(42, true), (42, false)]);
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn two_remote_grants_own_their_processed_and_native_coholds_independently() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _, inputs) = input_sessions(2);
    let [(first, first_id), (second, second_id)]: [(OwnedFd, u64); 2] = inputs
        .try_into()
        .unwrap_or_else(|_| panic!("two approved streams"));
    assert_ne!(first_id, second_id);
    let mut probe = input_target(&mut session, "Grant union");
    let mut first_sequence = 0;
    let mut second_sequence = 0;
    inject(
        &mut session,
        &first,
        &mut first_sequence,
        Input::Key {
            code: 42,
            pressed: true,
        },
    );
    inject(
        &mut session,
        &second,
        &mut second_sequence,
        Input::Key {
            code: 42,
            pressed: true,
        },
    );
    inject(
        &mut session,
        &first,
        &mut first_sequence,
        Input::Key {
            code: 42,
            pressed: false,
        },
    );
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    assert_eq!(probe.keys(), [(42, true)]);
    session.runtime.stop_input_stream(first_id);
    session.settle();
    session.roundtrip(&mut probe);
    assert!(session.runtime.input_stream_current(second_id));
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    assert_eq!(probe.keys(), [(42, true)]);
    session.runtime.stop_input_stream(second_id);
    session.settle();
    session.roundtrip(&mut probe);
    assert_eq!(probe.keys(), [(42, true), (42, false)]);
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn physical_holds_before_a_grant_survive_real_remote_transport_and_revocation() {
    seeddesk_test_seal::seal_test!();
    let (mut session, launch) = input_session_fixture();
    let mut probe = input_target(&mut session, "Physical cohold");
    session.key(42, true);
    session.roundtrip(&mut probe);
    assert_eq!(probe.keys(), [(42, true)]);
    let (endpoint, input) = input_grants(&mut session, &launch, 1).pop().unwrap();
    let mut sequence = 0;
    inject(
        &mut session,
        &endpoint,
        &mut sequence,
        Input::Key {
            code: 42,
            pressed: true,
        },
    );
    inject(
        &mut session,
        &endpoint,
        &mut sequence,
        Input::Key {
            code: keys::Q,
            pressed: true,
        },
    );
    session.roundtrip(&mut probe);
    assert_eq!(probe.keys(), [(42, true), (keys::Q, true)]);
    assert!(session
        .runtime
        .input_routing
        .physical
        .contains(&Keycode::new(50)));
    session.runtime.stop_input_stream(input);
    session.settle();
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    assert_eq!(
        probe.keys(),
        [(42, true), (keys::Q, true), (keys::Q, false)]
    );
    session.key(42, false);
    session.roundtrip(&mut probe);
    assert_eq!(
        probe.keys(),
        [(42, true), (keys::Q, true), (keys::Q, false), (42, false)]
    );
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn revoked_queued_remote_and_virtual_keys_never_reenter_xkb() {
    use crate::desktop_protocol::{InputRoutingAction, VirtualKeyOrigin};
    seeddesk_test_seal::seal_test!();
    let (mut session, _, _endpoint, input) = input_session();
    let mut probe = input_target(&mut session, "Queued grant");
    let key = virtual_press(&mut session, 1, VirtualKeyOrigin::Remote { input }, 58);
    let stopped = session.stop_generation();
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::StateChanged);
    session
        .runtime
        .handle_input_routing(InputRoutingAction::VirtualKey { input: key })
        .unwrap();
    // The direct stream queues this same source-tagged work after frame
    // validation. Exercise the broker's dequeue fence without a fake answer.
    session
        .runtime
        .queue_desktop_work(DesktopWork::Key(QueuedKey {
            physical_modifiers: None,
            delivery: session.runtime.wayland.delivery_route(),
            remote: Some(input),
            keycode: Keycode::new(66),
            state: KeyState::Pressed,
            time: 0,
            press_sequence: 0,
            early: None,
            permanent: None,
            epoch: session.runtime.desktop_work.key_epoch,
        }));
    session.runtime.stop_input_stream(input);
    drop(stopped);
    session.settle();
    session.roundtrip(&mut probe);
    assert!(!session.runtime.wayland.keyboard.modifier_state().caps_lock);
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
    assert!(probe.keys().is_empty());
    assert!(session
        .runtime
        .headless_virtual_key_policy(key, false)
        .is_err());
}

#[test]
fn revoked_in_flight_remote_key_cannot_deliver_an_old_policy_answer() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _, endpoint, input) = input_session();
    let mut probe = input_target(&mut session, "Late grant");
    let stopped = session.stop_generation();
    input_stream::send(
        &endpoint,
        &Frame {
            sequence: 1,
            events: vec![Input::Key {
                code: 42,
                pressed: true,
            }],
        },
    )
    .unwrap();
    session.runtime.maintain_input_streams();
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    session.runtime.stop_input_stream(input);
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    drop(stopped);
    session.settle();
    session.roundtrip(&mut probe);
    assert!(
        probe.keys().is_empty(),
        "a policy answer cannot revive its removed grant"
    );
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn revoking_a_consumed_remote_modifier_updates_an_independent_native_hold() {
    use crate::desktop_protocol::{VirtualKeyInput, VirtualKeyOrigin};
    seeddesk_test_seal::seal_test!();
    let (mut session, _, _endpoint, input) = input_session();
    let mut probe = input_target(&mut session, "Modifier delivery");
    let modifier = virtual_press(&mut session, 1, VirtualKeyOrigin::Remote { input }, 42);
    let letter = virtual_press(&mut session, 2, VirtualKeyOrigin::Local, 30);
    // A consumed remote modifier owns XKB state without an eligible native
    // key. The allowed ordinary source still publishes the accepted modifiers.
    session
        .runtime
        .headless_virtual_key_policy(modifier, true)
        .unwrap();
    session
        .runtime
        .headless_virtual_key_policy(letter, false)
        .unwrap();
    session.roundtrip(&mut probe);
    assert_eq!(probe.keys(), [(30, true)]);
    assert_ne!(probe.modifiers().unwrap().0 & 1, 0);
    assert!(session.runtime.virtual_key_source_current(
        letter.source,
        letter.origin,
        letter.target
    ));
    session.runtime.stop_input_stream(input);
    assert!(
        session
            .runtime
            .virtual_key_source_current(letter.source, letter.origin, letter.target),
        "synchronous modifier retirement must preserve the independent native source"
    );
    session.settle();
    session.roundtrip(&mut probe);
    assert_eq!(
        session
            .runtime
            .wayland
            .desktop_input_routing
            .keyboard_target,
        Some(letter.target),
        "the native target must survive the consumed remote modifier ending"
    );
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    assert_eq!(
        probe.modifiers().unwrap().0 & 1,
        0,
        "modifier-only retirement must reach the still-held native source"
    );
    assert_eq!(probe.keys(), [(30, true)]);
    session
        .runtime
        .headless_virtual_key_policy(
            VirtualKeyInput {
                state: ShortcutKeyState::Released,
                ..letter
            },
            false,
        )
        .unwrap();
    session.roundtrip(&mut probe);
    assert_eq!(probe.keys(), [(30, true), (30, false)]);
}

#[test]
fn injected_keys_and_buttons_reach_a_real_client_without_physical_intent() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _, endpoint, input) = input_session();
    let mut probe = session.connect_as(ProbeIdentity::new("calculator", 19));
    probe.create_window(&mut session, "Remote target", (400, 300), None);
    let window = session.window_id("Remote target");
    assert_eq!(session.runtime.wayland.focused_window, Some(window));
    probe.forget_events(&mut session);
    let intents = session.runtime.wayland.recent_user_intents.len();
    let point = middle(session.client_rectangle(window));
    let mut sequence = 0;
    inject(
        &mut session,
        &endpoint,
        &mut sequence,
        Input::Absolute {
            x: point.x,
            y: point.y,
        },
    );
    for pressed in [true, false] {
        inject(
            &mut session,
            &endpoint,
            &mut sequence,
            Input::Key { code: 30, pressed },
        );
        inject(
            &mut session,
            &endpoint,
            &mut sequence,
            Input::Button {
                button: 272,
                pressed,
            },
        );
    }
    session.roundtrip(&mut probe);
    assert_eq!(probe.keys(), vec![(30, true), (30, false)]);
    for pressed in [true, false] {
        assert!(probe
            .state
            .surface_events
            .iter()
            .any(|event| matches!(event,
            ProbeSurfaceEvent::Button { button: 272, pressed: down, .. } if *down == pressed)));
    }
    assert_eq!(
        session.runtime.wayland.recent_user_intents.len(),
        intents,
        "remote serials must not authorize physical user intent"
    );
    assert!(session.runtime.wayland.pressed_pointer_buttons.is_empty());
    inject(
        &mut session,
        &endpoint,
        &mut sequence,
        Input::Key {
            code: 29,
            pressed: true,
        },
    );
    inject(
        &mut session,
        &endpoint,
        &mut sequence,
        Input::Button {
            button: 272,
            pressed: true,
        },
    );
    session.runtime.stop_input_stream(input);
    session.settle();
    session.roundtrip(&mut probe);
    assert_eq!(
        probe.keys(),
        vec![(30, true), (30, false), (29, true), (29, false)]
    );
    assert!(!session.runtime.wayland.keyboard.modifier_state().ctrl);
    assert!(session.runtime.wayland.pressed_pointer_buttons.is_empty());
    assert!(endpoint_closed(&endpoint));
}

#[test]
fn compatible_reload_keeps_the_capability_and_replayed_frames_revoke_it() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _, endpoint, input) = input_session();
    let candidate = session.stage_generation(super::generations::Bundle {
        desktop: "remote-reload",
        applications: "same",
    });
    let reply = session.activate_bundle(&candidate);
    assert_eq!(reply["status"], "activated", "{reply}");
    assert!(session.runtime.input_streams.contains_key(&input));
    let frame = Frame {
        sequence: 1,
        events: vec![Input::Key {
            code: 42,
            pressed: true,
        }],
    };
    input_stream::send(&endpoint, &frame).unwrap();
    session.runtime.maintain_input_streams();
    session.settle();
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    input_stream::send(&endpoint, &frame).unwrap();
    session.runtime.maintain_input_streams();
    session.settle();
    assert!(endpoint_closed(&endpoint));
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    assert!(session.runtime.input_streams.is_empty());
}

#[test]
fn emulated_input_cannot_take_the_brokers_vt_or_reload_shortcuts() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _, endpoint, input) = input_session();
    let mut sequence = 0;
    // Ctrl+Alt+F1 and Super+W are permanently reserved to the physical seat.
    for chord in [vec![29, 56, 59], vec![125, 17]] {
        for &code in &chord {
            inject(
                &mut session,
                &endpoint,
                &mut sequence,
                Input::Key {
                    code,
                    pressed: true,
                },
            );
        }
        for &code in chord.iter().rev() {
            inject(
                &mut session,
                &endpoint,
                &mut sequence,
                Input::Key {
                    code,
                    pressed: false,
                },
            );
        }
    }
    assert!(session.runtime.reload_pending.is_none());
    assert!(session.runtime.reload_preparing.is_none());
    assert!(!session.runtime.input_suspended);
    assert!(session.runtime.input_streams.contains_key(&input));
}

#[test]
fn a_local_only_route_revokes_queued_pointer_input_before_policy_answers() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _, endpoint, _) = input_session();
    let mut sequence = 0;
    inject(
        &mut session,
        &endpoint,
        &mut sequence,
        Input::Key {
            code: 29,
            pressed: true,
        },
    );
    let before = session.runtime.wayland.physical_pointer.position();
    input_stream::send(
        &endpoint,
        &Frame {
            sequence: 2,
            events: vec![
                Input::Motion {
                    dx: 100.0,
                    dy: 100.0,
                },
                Input::Button {
                    button: 272,
                    pressed: true,
                },
            ],
        },
    )
    .unwrap();
    // This is the generation's published protected-route policy edge. Teardown
    // must happen synchronously, before the generation answers its ended event.
    let access = session.runtime.wayland.input_access;
    session
        .runtime
        .adopt_input_access(crate::desktop_protocol::InputAccess {
            local_only: true,
            ..access
        });
    assert!(session.runtime.input_streams.is_empty());
    assert!(!session.runtime.wayland.keyboard.modifier_state().ctrl);
    assert!(endpoint_closed(&endpoint));
    session.runtime.maintain_input_streams();
    assert_eq!(session.runtime.wayland.physical_pointer.position(), before);
    assert!(session.runtime.wayland.pressed_pointer_buttons.is_empty());
    session.runtime.adopt_input_access(access);
    session.runtime.maintain_input_streams();
    assert!(
        session.runtime.input_streams.is_empty(),
        "lifting protection cannot revive an old grant"
    );
}

#[test]
fn a_question_ends_remote_control_and_its_video_together() {
    seeddesk_test_seal::seal_test!();
    use super::reload_services::{approve_only_monitor, begin_stream, policy_answer, policy_call};
    use serde_json::json;

    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .broker_effective_uid(unsafe { libc::geteuid() })
            .application(StandIn::seedterm())
            .capture_logs(),
    );
    session.enable_virtual_capture();
    let launch = launch_terminal(&mut session);
    for call in [
        json!({"operation": "create_remote_session", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/create", "session_handle": PATH}),
        json!({"operation": "select_devices", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/devices", "session_handle": PATH, "devices": 3, "persist_mode": 0}),
        json!({"operation": "select_sources", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/select", "session_handle": PATH, "source_types": 1, "multiple": false, "cursor_mode": 1, "persist_mode": 0}),
    ] {
        let pending = policy_call(&mut session, &launch, call);
        assert_eq!(
            policy_answer(&mut session, &pending),
            json!({"outcome": "accepted"})
        );
    }
    let start = policy_call(
        &mut session,
        &launch,
        json!({"operation": "start", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/start", "session_handle": PATH}),
    );
    approve_only_monitor(&mut session);
    let approved = policy_answer(&mut session, &start);
    assert_eq!(approved["outcome"], "remote_approved", "{approved}");
    let input = approved["input"]
        .as_u64()
        .expect("approved remote input identity");
    let capture = approved["capture"]["capture"]
        .as_u64()
        .expect("approved remote video identity");

    let (_video_reader, video_writer) =
        std::os::unix::net::UnixStream::pair().expect("the portal's capture descriptor");
    let begun_stream = begin_stream(&mut session, &launch, PATH, capture, video_writer.into());
    assert_eq!(
        policy_answer(&mut session, &begun_stream)["outcome"],
        "stream_started"
    );
    let (input_endpoint, input_broker) = input_stream::pair().unwrap();
    let begun_input = session.call_desktop_service_as_with_descriptor(
        &launch,
        &serde_json::to_vec(&json!({
            "version": PORTAL_POLICY_WIRE_VERSION,
            "call": {"operation": "begin_input", "session_handle": PATH, "input": input}
        }))
        .unwrap(),
        Some(input_broker),
    );
    let input_reply: serde_json::Value = session.answer_json(&begun_input);
    assert_eq!(input_reply["reply"]["outcome"], "accepted");
    let _config = input_stream::receive::<Configuration>(&input_endpoint)
        .unwrap()
        .unwrap();
    assert_eq!(session.runtime.capture_streams.len(), 1);
    assert!(session.runtime.input_streams.contains_key(&input));

    let question = policy_call(
        &mut session,
        &launch,
        json!({"operation": "screenshot", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/shot", "interactive": true, "target": 1}),
    );
    assert!(!question.answered());
    session.settle();
    assert!(session.runtime.input_streams.is_empty());
    let closing = session.logged("capture_stream_closing");
    assert!(
        closing.iter().any(|entry| entry["capture"] == capture),
        "a named stop during a question must close the remote session's video stream: {closing:?}"
    );
    assert_eq!(session.generation_state()["portal_sessions"], json!([]));
    session.wait_for("remote assistance video stream ended", |session| {
        session.runtime.capture_streams.is_empty()
    });
}

#[test]
fn a_color_question_revokes_existing_input_before_any_local_confirmation() {
    seeddesk_test_seal::seal_test!();
    let (mut session, launch, endpoint, input) = input_session();
    let mut sequence = 0;
    inject(
        &mut session,
        &endpoint,
        &mut sequence,
        Input::Key {
            code: 29,
            pressed: true,
        },
    );
    assert!(session.runtime.wayland.keyboard.modifier_state().ctrl);
    assert!(session.runtime.input_streams.contains_key(&input));
    let handle = "/org/freedesktop/portal/desktop/request/1_2/color";
    let call = session.call_desktop_service_json(
        &launch,
        &serde_json::json!({
            "version":PORTAL_POLICY_WIRE_VERSION,"call":{"operation":"pick_color","request_handle":handle,"parent_window":""}
        }),
    );
    assert!(
        !call.answered(),
        "the question grants no color before local confirmation"
    );
    assert!(session.runtime.wayland.input_access.local_only);
    assert!(!session.runtime.input_streams.contains_key(&input));
    assert!(!session.runtime.wayland.keyboard.modifier_state().ctrl);
    assert!(endpoint_closed(&endpoint));
    let reply: serde_json::Value = session.ask_desktop_service(
        &launch,
        &serde_json::json!({
            "version":PORTAL_POLICY_WIRE_VERSION,"call":{"operation":"cancel_request","request_handle":handle}
        }),
    );
    assert_eq!(reply["reply"]["outcome"], "accepted");
    let reply: serde_json::Value = session.answer_json(&call);
    assert_eq!(reply["reply"]["outcome"], "refused");
    assert_eq!(reply["reply"]["reason"], "cancelled");
    session.settle();
    assert!(!session.runtime.input_streams.contains_key(&input));
    assert!(
        endpoint_closed(&endpoint),
        "cancelling the question never reopens remote authority"
    );
}

#[test]
fn withdrawn_print_proposal_restores_policy_before_the_next_event() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _, endpoint, input) = input_session();
    let mut probe = input_target(&mut session, "Withdrawn capture");
    session.enable_virtual_capture();
    let generation = session.generation_process_id();
    let stopped = session.stop_generation();
    input_stream::send(
        &endpoint,
        &Frame {
            sequence: 1,
            events: vec![Input::Key {
                code: 99,
                pressed: true,
            }],
        },
    )
    .unwrap();
    session.runtime.maintain_input_streams();
    assert!(!session.runtime.desktop_work_idle());
    drop(stopped);
    // The worker has proposed its snipping state, but the broker has not read
    // the answer. Revocation stays synchronous and prevents that adoption.
    session.await_unread_answer();
    session.runtime.stop_input_stream(input);
    session.settle();
    session.roundtrip(&mut probe);
    assert!(
        session.runtime.wayland.desktop_error.is_none(),
        "{:?}",
        session.runtime.wayland.desktop_error
    );
    assert_eq!(session.generation_process_id(), generation);
    assert!(session.runtime.held_desktop.is_none());
    assert!(
        probe.keys().is_empty(),
        "withdrawn Print must never reach the client"
    );
    let state = session.generation_state();
    assert!(state.is_object());
    assert!(state["snip"].is_null());
    assert!(endpoint_closed(&endpoint));
    session.tap(99);
    assert!(
        session.runtime.held_desktop.is_some(),
        "the next local Print must still work"
    );
    session.tap(keys::ESCAPE);
    assert!(session.runtime.held_desktop.is_none());
    assert!(session.runtime.wayland.desktop_error.is_none());
    assert_eq!(session.generation_process_id(), generation);
}
