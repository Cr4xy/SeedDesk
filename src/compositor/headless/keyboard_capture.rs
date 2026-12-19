//! The ordinary client's capture workflow on the real seat and generation.
//! Protocol events are collected independently of the shared probe inventory.
use super::launches::StandIn;
use super::probe::*;
use super::x_probe::{InputModel, XEvent};
use super::*;
use ::wayland_client::protocol::wl_keyboard;
use smithay::reexports::wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_keyboard_grab_v2::{self, ZwpInputMethodKeyboardGrabV2},
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
};
use smithay::reexports::x11rb::{
    protocol::xproto::{ConnectionExt as _, GrabMode, GrabStatus},
    CURRENT_TIME,
};
use std::sync::{Arc, Mutex};

type CaptureEvents = Arc<Mutex<Vec<bool>>>;
pub(super) type EnterKeys = Arc<Mutex<Vec<Vec<u32>>>>;
type GrabModifiers = Arc<Mutex<Vec<u32>>>;
probe_dispatch!(ZwpInputMethodKeyboardGrabV2, GrabModifiers => |_, _, event, modifiers| {
    if let zwp_input_method_keyboard_grab_v2::Event::Modifiers { mods_depressed, .. } = event {
        modifiers.lock().unwrap().push(mods_depressed);
    }
});
probe_dispatch!(wl_keyboard::WlKeyboard, EnterKeys => |_, _, event, entries| {
    if let wl_keyboard::Event::Enter { keys, .. } = event {
        entries.lock().unwrap().push(
            keys.as_chunks::<4>()
                .0
                .iter()
                .map(|code| u32::from_ne_bytes(*code))
                .collect(),
        );
    }
});
::wayland_client::delegate_noop!(ProbeState: ignore ZwpKeyboardShortcutsInhibitManagerV1);
probe_dispatch!(ZwpKeyboardShortcutsInhibitorV1, CaptureEvents => |_, _, event, events| {
    match event {
        zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => events.lock().unwrap().push(true),
        zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => {
            events.lock().unwrap().push(false)
        }
        _ => unreachable!("version one has only active and inactive"),
    }
});

fn start() -> HeadlessSession {
    HeadlessSession::start_default()
}
pub(super) fn request(
    probe: &Probe,
    window: usize,
) -> (ZwpKeyboardShortcutsInhibitorV1, CaptureEvents) {
    let manager: ZwpKeyboardShortcutsInhibitManagerV1 =
        probe.bind_global("zwp_keyboard_shortcuts_inhibit_manager_v1", 1);
    let events = CaptureEvents::default();
    let inhibitor = manager.inhibit_shortcuts(
        &probe.window_surface(window),
        probe.seat(),
        &probe.handle(),
        events.clone(),
    );
    // Destroying the manager does not destroy its independent inhibitors.
    manager.destroy();
    (inhibitor, events)
}
pub(super) fn fixture() -> (
    HeadlessSession,
    Probe,
    usize,
    u64,
    ZwpKeyboardShortcutsInhibitorV1,
    CaptureEvents,
) {
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    let mut probe = session.connect();
    let window = probe.create_window(&mut session, "Guest", (640, 400), None);
    let id = session.window_id("Guest");
    session.click_window(id);
    let (inhibitor, events) = request(&probe, window);
    session.roundtrip(&mut probe);
    assert!(
        events.lock().unwrap().is_empty(),
        "a request is not local permission"
    );
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    (session, probe, window, id, inhibitor, events)
}
fn toggle(session: &mut HeadlessSession) {
    session.chord(&[keys::LEFT_CTRL, keys::ALT], keys::ESCAPE);
}
pub(super) fn enable(session: &mut HeadlessSession, probe: &mut Probe, events: &CaptureEvents) {
    toggle(session);
    session.roundtrip(probe);
    assert_eq!(
        events.lock().unwrap().last(),
        Some(&true),
        "capture after toggle: facts={:?}, lease={:?}, pending={:?}, focus={:?}, held={:?}",
        session.runtime.wayland.keyboard_delivery.observed,
        session.runtime.wayland.keyboard_delivery.lease,
        session.runtime.wayland.keyboard_delivery.pending,
        session.runtime.wayland.focused_window,
        session.runtime.wayland.keyboard.pressed_keys(),
    );
    assert!(session
        .runtime
        .wayland
        .keyboard_delivery
        .observed
        .active
        .is_some());
}
fn heard(probe: &Probe, code: u32) -> Vec<bool> {
    probe
        .keys()
        .into_iter()
        .filter_map(|(key, down)| (key == code).then_some(down))
        .collect()
}

#[test]
fn local_capture_delivers_alt_tab_and_local_release_cannot_be_undone_by_the_client() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, window, id, inhibitor, events) = fixture();
    assert!(
        !guest.advertises("zwp_xwayland_keyboard_grab_manager_v1"),
        "ordinary clients cannot request Xwayland's privileged cooperation"
    );
    let mut other = session.connect();
    other.create_window(&mut session, "Host", (400, 300), None);
    session.raise("Guest");
    enable(&mut session, &mut guest, &events);
    guest.forget_events(&mut session);
    session.chord(&[keys::ALT], keys::TAB);
    session.roundtrip(&mut guest);
    assert_eq!(session.runtime.wayland.focused_window, Some(id));
    assert_eq!(heard(&guest, keys::TAB), [true, false]);
    assert_eq!(heard(&guest, keys::ALT), [true, false]);

    toggle(&mut session);
    session.roundtrip(&mut guest);
    assert_eq!(*events.lock().unwrap(), [true, false]);
    assert!(
        heard(&guest, keys::ESCAPE).is_empty(),
        "the local escape belongs to the desktop"
    );
    inhibitor.destroy();
    session.roundtrip(&mut guest);
    let (_replacement, replacement_events) = request(&guest, window);
    session.roundtrip(&mut guest);
    assert!(replacement_events.lock().unwrap().is_empty());
    session.chord(&[keys::ALT], keys::TAB);
    assert_ne!(
        session.runtime.wayland.focused_window,
        Some(id),
        "released capture must restore host switching"
    );
    session.raise("Guest");
    session.roundtrip(&mut guest);
    assert!(
        replacement_events.lock().unwrap().is_empty(),
        "refocusing must not defeat local release"
    );
    enable(&mut session, &mut guest, &replacement_events);
}

#[test]
fn capture_uses_first_press_last_release_across_keyboards_and_balances_focus_handoff() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, _, _guest_id, _inhibitor, events) = fixture();
    let mut other = session.connect();
    other.create_window(&mut session, "Destination", (400, 300), None);
    let entered = EnterKeys::default();
    let _keyboard = other.seat().get_keyboard(&other.handle(), entered.clone());
    session.roundtrip(&mut other);
    session.raise("Guest");
    session.plug("keyboard-one", &VirtualDevice::keyboard("One"));
    session.plug("keyboard-two", &VirtualDevice::keyboard("Two"));
    enable(&mut session, &mut guest, &events);
    guest.forget_events(&mut session);
    session.key_on("keyboard-one", keys::A, true);
    session.key_on("keyboard-two", keys::A, true);
    session.key_on("keyboard-one", keys::A, true); // hardware duplicate is not a third press
    session.key_on("keyboard-one", keys::A, false);
    session.roundtrip(&mut guest);
    assert_eq!(heard(&guest, keys::A), [true]);
    session.key_on("keyboard-two", keys::A, false);
    session.roundtrip(&mut guest);
    assert_eq!(heard(&guest, keys::A), [true, false]);

    session.unplug("keyboard-one");
    session.roundtrip(&mut guest);
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    enable(&mut session, &mut guest, &events);
    let applied_events = events.lock().unwrap().clone();

    session.key_on("keyboard-two", keys::A, true);
    session.raise("Destination");
    session.roundtrip(&mut guest);
    session.roundtrip(&mut other);
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    assert_eq!(
        *events.lock().unwrap(),
        applied_events,
        "implicit focus loss does not send inactive"
    );
    assert_eq!(heard(&guest, keys::A), [true, false, true, false]);
    assert_eq!(
        entered.lock().unwrap().last(),
        Some(&Vec::new()),
        "the new keyboard enter must not inherit old capture keys"
    );
    session.key_on("keyboard-two", keys::A, false);
    session.roundtrip(&mut other);
    assert!(
        heard(&other, keys::A).is_empty(),
        "a release must not leak to the newly focused window"
    );
    session.tap(keys::A);
    session.roundtrip(&mut other);
    assert_eq!(heard(&other, keys::A), [true, false]);
}

#[test]
fn physical_capture_release_does_not_wait_for_a_stalled_generation() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, _, _, _inhibitor, events) = fixture();
    enable(&mut session, &mut guest, &events);
    session.key(keys::A, true);
    let stopped = session.stop_generation();
    session.key_unanswered(keys::LEFT_CTRL, true);
    session.key_unanswered(keys::ALT, true);
    session.key_unanswered(keys::ESCAPE, true);
    session.roundtrip_without_the_generation(&mut guest);
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    assert_eq!(*events.lock().unwrap(), [true, false]);
    assert_eq!(heard(&guest, keys::A), [true, false]);
    for code in [keys::ESCAPE, keys::ALT, keys::LEFT_CTRL, keys::A] {
        session.key_unanswered(code, false);
    }
    drop(stopped);
    session.settle_input();
    session.roundtrip(&mut guest);
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    assert_eq!(
        *events.lock().unwrap(),
        [true, false],
        "stale generation approval must not revive capture"
    );
}

#[test]
fn lock_and_vt_retire_capture_without_destroying_clients_or_requests() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, _, id, _inhibitor, events) = fixture();
    enable(&mut session, &mut guest, &events);
    session.switch_away(1);
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    session.switch_back();
    session.roundtrip(&mut guest);
    assert_eq!(session.window_id("Guest"), id);
    assert_eq!(
        session
            .runtime
            .wayland
            .keyboard_delivery
            .observed
            .requests
            .len(),
        1
    );
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    enable(&mut session, &mut guest, &events);
    session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    assert_eq!(session.window_id("Guest"), id);
}

#[test]
fn accepted_and_rejected_reload_release_capture_and_preserve_live_protocol_objects() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, _, id, _inhibitor, events) = fixture();
    enable(&mut session, &mut guest, &events);
    let request = session.runtime.wayland.keyboard_delivery.observed.requests[0].id;
    let client = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == id)
        .unwrap()
        .client_connection;
    session.reload_canonical_generation("capture-reload", "capture-apps");
    session.roundtrip(&mut guest);
    assert_eq!(session.window_id("Guest"), id);
    assert_eq!(
        session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|window| window.id == id)
            .unwrap()
            .client_connection,
        client
    );
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.requests[0].id,
        request
    );
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    enable(&mut session, &mut guest, &events);
    session.write_canonical_reference("this is not a bundle identity\n");
    session.press_reload();
    session.roundtrip(&mut guest);
    assert_eq!(session.window_id("Guest"), id);
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.requests[0].id,
        request
    );
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    session.tap(keys::A);
    session.roundtrip(&mut guest);
    assert!(guest.keys().ends_with(&[(keys::A, true), (keys::A, false)]));
}

#[test]
fn isolated_xwayland_active_grabs_share_local_approval_and_cannot_pin_host_focus() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, mut terminal, display) = session.open_terminal();
    let terminal_id = session.window_id("SeedTerm");
    let mut guest = session.x_connect(display);
    let window = guest.create_window(&mut session, "X guest", (480, 320), InputModel::Passive);
    let id = session.window_id("X guest");
    session.click_window(id);
    let status = session.x_call(&mut guest, "an active X keyboard grab", |connection| {
        Ok(connection
            .grab_keyboard(
                false,
                window,
                CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )?
            .reply()?
            .status)
    });
    assert_eq!(status, GrabStatus::SUCCESS);
    session.x_wait(&mut guest, "the Xwayland capture request", |session, _| {
        session
            .runtime
            .wayland
            .keyboard_delivery
            .observed
            .requests
            .iter()
            .any(|request| request.window == id)
    });
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    toggle(&mut session);
    session.x_wait(&mut guest, "locally approved X capture", |session, _| {
        session
            .runtime
            .wayland
            .keyboard_delivery
            .observed
            .active
            .is_some()
    });
    let before = guest.mark();
    session.chord(&[keys::ALT], keys::TAB);
    session.x_wait(&mut guest, "captured X Tab release", |_, guest| {
        guest
            .since(before)
            .iter()
            .any(|event| matches!(event, XEvent::KeyRelease { keycode: 23, .. }))
    });
    assert_eq!(session.runtime.wayland.focused_window, Some(id));
    assert!(guest
        .since(before)
        .iter()
        .any(|event| matches!(event, XEvent::KeyPress { keycode: 23, .. })));
    toggle(&mut session);
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    session.x_call(&mut guest, "recreating the X keyboard grab", |connection| {
        connection.ungrab_keyboard(CURRENT_TIME)?.check()?;
        Ok(connection
            .grab_keyboard(
                false,
                window,
                CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )?
            .reply()?
            .status)
    });
    session.chord(&[keys::ALT], keys::TAB);
    assert_eq!(session.runtime.wayland.focused_window, Some(terminal_id));
    session.roundtrip(&mut terminal);
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    session.tap(keys::A);
    session.roundtrip(&mut terminal);
    assert!(terminal
        .keys()
        .ends_with(&[(keys::A, true), (keys::A, false)]));
}

#[test]
fn every_permanent_physical_escape_keeps_its_broker_meaning_during_capture() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, _, _, _inhibitor, events) = fixture();
    enable(&mut session, &mut guest, &events);
    guest.forget_events(&mut session);
    session.chord(&[keys::LEFT_CTRL, keys::ALT, keys::LEFT_SHIFT], 18);
    session.roundtrip(&mut guest);
    assert!(session.runtime.effects_disabled);
    assert!(heard(&guest, 18).is_empty());
    // The production matcher, rather than a duplicate production shortcut
    // table, owns these VT bindings. Exercise all twelve physical triggers.
    for (vt, code) in (1..=12).zip((59..=68).chain([87, 88])) {
        if session
            .runtime
            .wayland
            .keyboard_delivery
            .observed
            .active
            .is_none()
        {
            enable(&mut session, &mut guest, &events);
        }
        let baseline = session.logged("vt_switch_requested").len();
        session.chord(&[keys::LEFT_CTRL, keys::ALT], code);
        let requests = session.logged("vt_switch_requested");
        assert_eq!(requests.len(), baseline + 1);
        assert_eq!(requests.last().unwrap()["to"], vt);
        // The virtual session does not perform libseat's physical switch.
        // Apply its ordinary pause/activation callbacks after verifying the
        // broker's exact request, as the dedicated VT lifecycle fixture does.
        if vt != compositor_vt() {
            session.switch_away(vt);
        }
        session.switch_back();
        session.roundtrip(&mut guest);
        assert!(heard(&guest, code).is_empty());
    }
}

#[test]
fn duplicate_inhibitors_are_protocol_errors_and_destroyed_clients_leave_no_capture() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, window, _, _inhibitor, events) = fixture();
    enable(&mut session, &mut guest, &events);
    let manager: ZwpKeyboardShortcutsInhibitManagerV1 =
        guest.bind_global("zwp_keyboard_shortcuts_inhibit_manager_v1", 1);
    let _duplicate = manager.inhibit_shortcuts(
        &guest.window_surface(window),
        guest.seat(),
        &guest.handle(),
        CaptureEvents::default(),
    );
    let refusal = session.protocol_refusal(&mut guest);
    assert_eq!(refusal.code, 0);
    guest.disconnect(&mut session);
    session.settle_input();
    assert!(session
        .runtime
        .wayland
        .keyboard_delivery
        .observed
        .requests
        .is_empty());
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn an_admitted_input_method_grab_retires_capture_before_its_initial_modifiers() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .capture_logs()
            .application(StandIn::generation("input-method"))
            .store(
                serde_json::to_vec(&serde_json::json!({
                    "schema": DESKTOP_STORE_SCHEMA, "displays": [],
                    "generation": {"hidden_bars": [], "input_method": {"engine": "fcitx5", "active": true}}
                }))
                .unwrap(),
            ),
    );
    let mut guest = session.connect();
    let window = guest.create_window(&mut session, "Guest", (640, 400), None);
    let id = session.window_id("Guest");
    session.click_window(id);
    // Restore carries no launch action. The ordinary window-arrival event
    // settles the selected engine and starts its authenticated launch.
    let launch = session
        .launches()
        .iter()
        .filter_map(super::launches::HeadlessLaunch::started)
        .find(|launch| launch.application_id == "input-method")
        .unwrap()
        .clone();
    let mut engine = session.connect_launch(&launch);
    let (_inhibitor, events) = request(&guest, window);
    session.roundtrip(&mut guest);
    enable(&mut session, &mut guest, &events);
    guest.forget_events(&mut session);
    session.key(keys::ALT, true);
    session.roundtrip(&mut guest);
    let held_modifiers = session
        .runtime
        .wayland
        .keyboard
        .modifier_state()
        .serialized
        .depressed;
    assert_ne!(held_modifiers, 0);
    // A transport-only virtual cohold must end with capture while the actual
    // physical Alt still reaches the input-method grab's initial modifiers.
    let virtual_hold = crate::desktop_protocol::VirtualKeyInput {
        source: 80,
        origin: crate::desktop_protocol::VirtualKeyOrigin::Local,
        target: session
            .runtime
            .wayland
            .desktop_input_routing
            .keyboard_target
            .unwrap(),
        code: keys::ALT,
        state: ShortcutKeyState::Pressed,
    };
    session
        .runtime
        .headless_virtual_key_policy(virtual_hold, false)
        .unwrap();
    let stopped = session.stop_generation();
    engine.refresh_globals_without_the_generation(&mut session);
    let manager: ZwpInputMethodManagerV2 = engine.bind_global("zwp_input_method_manager_v2", 1);
    let method = manager.get_input_method(engine.seat(), &engine.handle(), ());
    session.roundtrip_without_the_generation(&mut engine);
    let modifiers = GrabModifiers::default();
    let grab = method.grab_keyboard(&engine.handle(), modifiers.clone());
    session.roundtrip_without_the_generation(&mut engine);
    session.roundtrip_without_the_generation(&mut guest);
    assert_eq!(*events.lock().unwrap(), [true, false]);
    assert_eq!(heard(&guest, keys::ALT), [true, false]);
    assert!(!session.runtime.virtual_key_source_current(
        virtual_hold.source,
        virtual_hold.origin,
        virtual_hold.target
    ));
    assert_eq!(modifiers.lock().unwrap().last(), Some(&held_modifiers));
    assert!(
        session
            .runtime
            .wayland
            .keyboard
            .pressed_keys()
            .contains(&Keycode::new(keys::ALT + 8)),
        "capture cleanup must preserve the actual source hold"
    );
    session.key_unanswered(keys::ALT, false);
    // Ordinary releases retain the existing ordered generation queue. The
    // before-grab callback itself was independent of that stopped worker;
    // now let it answer so the actual source release can pass through XKB.
    drop(stopped);
    session.settle_input();
    session.roundtrip(&mut engine);
    assert_eq!(
        modifiers.lock().unwrap().last(),
        Some(&0),
        "the current grab needs the aggregate modifier release without an unpaired keyup: \
         policy={:?}, grabbed={}, raw={:?}, held={:?}",
        session.runtime.wayland.desktop_keyboard.input_method,
        session.runtime.wayland.keyboard.is_grabbed(),
        session.runtime.wayland.keyboard.modifier_state(),
        session.runtime.wayland.keyboard.pressed_keys(),
    );
    grab.release();
    method.destroy();
    session.roundtrip(&mut engine);
    session.settle_input();
}

#[test]
fn inhibitor_lifetime_follows_the_logical_seat_and_not_one_registry_binding() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut guest = session.connect();
    let window = guest.create_window(&mut session, "Seat guest", (500, 400), None);
    let id = session.window_id("Seat guest");
    session.click_window(id);
    let alias: ::wayland_client::protocol::wl_seat::WlSeat = guest.bind_global("wl_seat", 5);
    let manager: ZwpKeyboardShortcutsInhibitManagerV1 =
        guest.bind_global("zwp_keyboard_shortcuts_inhibit_manager_v1", 1);
    let events = CaptureEvents::default();
    let _inhibitor = manager.inhibit_shortcuts(
        &guest.window_surface(window),
        &alias,
        &guest.handle(),
        events.clone(),
    );
    alias.release();
    manager.destroy();
    session.roundtrip(&mut guest);
    enable(&mut session, &mut guest, &events);
}

#[test]
fn capture_consent_retires_remote_grants_before_a_local_enable() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_core::input_stream::{self, Frame, Input};
    let (mut session, _, endpoint, input) = super::remote_input::input_session();
    let mut probe = session.connect();
    let window = probe.create_window(&mut session, "Guest", (640, 400), None);
    input_stream::send(
        &endpoint,
        &Frame {
            sequence: 1,
            events: vec![Input::Key {
                code: keys::LEFT_CTRL,
                pressed: true,
            }],
        },
    )
    .unwrap();
    session.runtime.maintain_input_streams();
    session.settle();
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.keyboard.modifier_state().ctrl);
    assert!(session.runtime.input_streams.contains_key(&input));
    let (_inhibitor, events) = request(&probe, window);
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.input_access.local_only);
    assert!(session.runtime.input_streams.is_empty());
    assert!(!session.runtime.wayland.keyboard.modifier_state().ctrl);
    assert_eq!(
        probe.keys(),
        vec![(keys::LEFT_CTRL, true), (keys::LEFT_CTRL, false)]
    );
    assert!(events.lock().unwrap().is_empty());
    enable(&mut session, &mut probe, &events);
    assert!(!session.runtime.wayland.input_access.local_only);
    toggle(&mut session);
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.input_access.local_only);
    assert_eq!(events.lock().unwrap().last(), Some(&false));
}
