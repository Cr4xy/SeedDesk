//! Sticky and slow keys, end to end on a headless session: Settings turns
//! them on through the desktop's accessibility service, the desktop declares
//! them, and the program being typed into reads what the broker made of the
//! keys.

use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::probe::*;
use super::*;
use serde_json::{json, Value};
use smithay::reexports::wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1;

const TITLE: &str = "Typed into";
/// The Shift bit of the keymap's modifier mask: Shift is its first modifier.
const SHIFT_MASK: u32 = 1;

fn start() -> (HeadlessSession, StartedLaunch) {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display().application(StandIn::settings()),
    );
    session.tap(keys::LEFT_META);
    session.type_text("settings");
    let settings = match session.launch_start_menu_entry("Settings") {
        HeadlessLaunch::Started(launch) if launch.application_id == "settings" => launch,
        other => panic!("the Start menu did not open Settings: {other:?}"),
    };
    (session, settings)
}

fn change(session: &mut HeadlessSession, settings: &StartedLaunch, change: Value) -> Value {
    session.ask_desktop_service(
        settings,
        &json!({"service": "accessibility", "version": 1, "change": change}),
    )
}

fn choose_keyboard(
    session: &mut HeadlessSession,
    settings: &StartedLaunch,
    layout: &str,
    options: &str,
) {
    let answer: Value = session.ask_desktop_service(
        settings,
        &json!({
            "service": "keyboard", "version": 1, "operation": "set",
            "layout": layout, "variant": "", "options": options,
        }),
    );
    assert_eq!(answer["result"], "keyboard", "{answer}");
}

fn typed_into(session: &mut HeadlessSession) -> Probe {
    let mut client = session.connect();
    client.create_window(session, TITLE, (320, 240), None);
    session.roundtrip(&mut client);
    session.raise(TITLE);
    session.roundtrip(&mut client);
    client
}

/// The modifier mask the program held at each press of `key` it was sent
/// since `from`, and how many releases of it it was sent.
fn heard(client: &Probe, from: usize, key: u32) -> (Vec<u32>, usize) {
    let mut depressed = client.state.events[..from]
        .iter()
        .rev()
        .find_map(|event| match event {
            ProbeEvent::Modifiers { depressed, .. } => Some(*depressed),
            _ => None,
        })
        .unwrap_or(0);
    let mut presses = Vec::new();
    let mut releases = 0;
    for event in &client.state.events[from..] {
        match event {
            ProbeEvent::Modifiers { depressed: now, .. } => depressed = *now,
            ProbeEvent::Key {
                key: heard,
                pressed: true,
                ..
            } if *heard == key => presses.push(depressed),
            ProbeEvent::Key {
                key: heard,
                pressed: false,
                ..
            } if *heard == key => releases += 1,
            _ => {}
        }
    }
    (presses, releases)
}

/// Decode the client's actual keymap and modifier notifications, rather than
/// assuming where a layout assigns LevelThree or which mask it uses.
fn characters_heard(client: &Probe, from: usize, code: u32) -> Vec<String> {
    use smithay::input::keyboard::xkb;
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let map = xkb::Keymap::new_from_string(
        &context,
        client.state.keymaps.last().unwrap().clone(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    let mut state = xkb::State::new(&map);
    let mut text = Vec::new();
    for (index, event) in client.state.events.iter().enumerate() {
        match event {
            ProbeEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => {
                state.update_mask(*depressed, *latched, *locked, 0, 0, *group);
            }
            ProbeEvent::Key {
                key, pressed: true, ..
            } if index >= from && *key == code => {
                text.push(state.key_get_utf8(Keycode::new(code + 8)));
            }
            _ => {}
        }
    }
    text
}

#[test]
fn sticky_level_three_uses_the_declared_keymap_for_sequential_character_entry() {
    seeddesk_test_seal::seal_test!();
    for (options, modifier) in [("", 100), ("lv3:caps_switch", 58)] {
        let (mut session, settings) = start();
        choose_keyboard(&mut session, &settings, "de", options);
        change(
            &mut session,
            &settings,
            json!({"kind": "sticky_keys", "on": true}),
        );
        let mut client = typed_into(&mut session);
        let from = client.state.events.len();
        session.tap(modifier);
        session.tap(keys::Q);
        session.tap(keys::Q);
        session.roundtrip(&mut client);
        assert_eq!(
            characters_heard(&client, from, keys::Q),
            ["@", "q"],
            "{options}"
        );

        let from = client.state.events.len();
        session.tap(modifier);
        session.tap(modifier);
        session.tap(keys::Q);
        session.roundtrip(&mut client);
        assert_eq!(characters_heard(&client, from, keys::Q), ["q"]);
    }
}

#[test]
fn a_tapped_shift_holds_for_the_next_key_only() {
    seeddesk_test_seal::seal_test!();
    let (mut session, settings) = start();
    let answer = change(
        &mut session,
        &settings,
        json!({"kind": "sticky_keys", "on": true}),
    );
    assert_eq!(answer["aids"]["sticky_keys"], json!(true), "{answer}");
    let mut client = typed_into(&mut session);

    let from = client.state.events.len();
    session.tap(keys::LEFT_SHIFT);
    session.tap(keys::A);
    session.tap(keys::A);
    session.roundtrip(&mut client);
    let (presses, releases) = heard(&client, from, keys::A);
    assert_eq!(presses.len(), 2, "{:?}", &client.state.events[from..]);
    assert_eq!(releases, 2);
    assert_ne!(
        presses[0] & SHIFT_MASK,
        0,
        "the key after the tap is shifted"
    );
    assert_eq!(presses[1] & SHIFT_MASK, 0, "the one after that is not");

    let from = client.state.events.len();
    session.tap(keys::LEFT_SHIFT);
    session.tap(keys::LEFT_SHIFT);
    session.tap(keys::A);
    session.roundtrip(&mut client);
    let (presses, _) = heard(&client, from, keys::A);
    assert_eq!(presses.len(), 1);
    assert_eq!(presses[0] & SHIFT_MASK, 0);

    change(
        &mut session,
        &settings,
        json!({"kind": "sticky_keys", "on": false}),
    );
    let from = client.state.events.len();
    session.tap(keys::LEFT_SHIFT);
    session.tap(keys::A);
    session.roundtrip(&mut client);
    let (presses, _) = heard(&client, from, keys::A);
    assert_eq!(presses, [0]);
}

#[test]
fn with_slow_keys_the_program_hears_only_a_key_held_long_enough() {
    seeddesk_test_seal::seal_test!();
    let (mut session, settings) = start();
    let answer = change(
        &mut session,
        &settings,
        json!({"kind": "slow_keys", "on": true, "delay_ms": 300}),
    );
    assert_eq!(answer["aids"]["slow_keys"], json!(true), "{answer}");
    let mut client = typed_into(&mut session);

    let from = client.state.events.len();
    session.key(keys::A, true);
    session.advance(Duration::from_millis(100));
    session.key(keys::A, false);
    session.advance_through_wakes(Duration::from_millis(500));
    session.roundtrip(&mut client);
    assert_eq!(
        heard(&client, from, keys::A),
        (Vec::new(), 0),
        "a key let go too soon reaches nobody"
    );

    session.key(keys::A, true);
    session.roundtrip(&mut client);
    assert!(heard(&client, from, keys::A).0.is_empty(), "not yet");
    session.advance_through_wakes(Duration::from_millis(400));
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, keys::A).0.len(), 1, "held long enough");
    session.key(keys::A, false);
    session.roundtrip(&mut client);
    assert_eq!(
        heard(&client, from, keys::A).1,
        1,
        "and its release follows"
    );
}

#[test]
fn slow_keys_keep_a_sustained_physical_hold_across_a_rejected_neighbor() {
    seeddesk_test_seal::seal_test!();
    let (mut session, settings) = start();
    change(
        &mut session,
        &settings,
        json!({"kind": "slow_keys", "on": true, "delay_ms": 600}),
    );
    let mut client = typed_into(&mut session);
    let from = client.state.events.len();
    const S: u32 = 31;
    session.key(keys::A, true);
    session.advance_through_wakes(Duration::from_millis(200));
    session.key(S, true);
    session.advance_through_wakes(Duration::from_millis(100));
    session.key(S, false);
    session.advance_through_wakes(Duration::from_millis(300));
    session.roundtrip(&mut client);
    assert_eq!(
        heard(&client, from, keys::A).0.len(),
        1,
        "the sustained hold reaches the client at its own deadline"
    );
    assert_eq!(heard(&client, from, S), (Vec::new(), 0));
    session.key(keys::A, false);
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, keys::A).1, 1);
}

#[test]
fn sticky_control_survives_a_slow_rejected_brush_until_an_accepted_command_stroke() {
    seeddesk_test_seal::seal_test!();
    const Z: u32 = 44;
    let (mut session, settings) = start();
    choose_keyboard(&mut session, &settings, "us", "");
    change(
        &mut session,
        &settings,
        json!({"kind": "sticky_keys", "on": true}),
    );
    change(
        &mut session,
        &settings,
        json!({"kind": "slow_keys", "on": true, "delay_ms": 600}),
    );
    let mut client = typed_into(&mut session);
    let from = client.state.events.len();
    session.tap(29);
    session.key(keys::A, true);
    session.advance_through_wakes(Duration::from_millis(100));
    session.key(keys::A, false);
    session.advance_through_wakes(Duration::from_millis(600));
    assert_eq!(heard(&client, from, keys::A), (Vec::new(), 0));
    session.key(Z, true);
    session.advance_through_wakes(Duration::from_millis(600));
    session.key(Z, false);
    session.key(Z, true);
    session.advance_through_wakes(Duration::from_millis(600));
    session.key(Z, false);
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, keys::A), (Vec::new(), 0));
    let (presses, releases) = heard(&client, from, Z);
    assert_eq!(presses.len(), 2);
    assert_ne!(
        presses[0] & 4,
        0,
        "the first accepted Z retains Control for Undo"
    );
    assert_eq!(presses[1] & 4, 0, "that accepted stroke consumed the latch");
    assert_eq!(releases, 2);
}

#[test]
fn sticky_level_three_survives_a_slow_rejected_brush_until_accepted_text() {
    seeddesk_test_seal::seal_test!();
    let (mut session, settings) = start();
    choose_keyboard(&mut session, &settings, "de", "");
    change(
        &mut session,
        &settings,
        json!({"kind": "sticky_keys", "on": true}),
    );
    change(
        &mut session,
        &settings,
        json!({"kind": "slow_keys", "on": true, "delay_ms": 600}),
    );
    let mut client = typed_into(&mut session);
    let from = client.state.events.len();
    session.tap(100);
    session.key(keys::A, true);
    session.advance_through_wakes(Duration::from_millis(100));
    session.key(keys::A, false);
    for _ in 0..2 {
        session.key(keys::Q, true);
        session.advance_through_wakes(Duration::from_millis(600));
        session.key(keys::Q, false);
    }
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, keys::A), (Vec::new(), 0));
    assert_eq!(characters_heard(&client, from, keys::Q), ["@", "q"]);
}

#[test]
fn sticky_control_survives_a_bounce_rejected_stroke() {
    seeddesk_test_seal::seal_test!();
    const Z: u32 = 44;
    let (mut session, settings) = start();
    choose_keyboard(&mut session, &settings, "us", "");
    change(
        &mut session,
        &settings,
        json!({"kind": "bounce_keys", "on": true, "delay_ms": 500}),
    );
    change(
        &mut session,
        &settings,
        json!({"kind": "bounce_behavior", "behavior": "each_key"}),
    );
    change(
        &mut session,
        &settings,
        json!({"kind": "sticky_keys", "on": true}),
    );
    let mut client = typed_into(&mut session);
    session.tap(keys::A);
    session.roundtrip(&mut client);
    let from = client.state.events.len();
    session.tap(29);
    session.advance_through_wakes(Duration::from_millis(100));
    session.tap(keys::A);
    session.tap(Z);
    session.advance_through_wakes(Duration::from_millis(600));
    session.tap(Z);
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, keys::A), (Vec::new(), 0));
    let (presses, _) = heard(&client, from, Z);
    assert_eq!(presses.len(), 2);
    assert_ne!(presses[0] & 4, 0);
    assert_eq!(presses[1] & 4, 0);
}

#[test]
fn stale_acceptance_and_delivery_cannot_borrow_a_new_same_code_hold_or_latch() {
    seeddesk_test_seal::seal_test!();
    const Z: u32 = 44;
    let (mut session, settings) = start();
    choose_keyboard(&mut session, &settings, "us", "");
    change(
        &mut session,
        &settings,
        json!({"kind": "sticky_keys", "on": true}),
    );
    change(
        &mut session,
        &settings,
        json!({"kind": "slow_keys", "on": true, "delay_ms": 600}),
    );
    let mut client = typed_into(&mut session);
    session.tap(29);
    session.key(keys::A, true);
    let old = session.runtime.test_key_press_serial(keys::A).unwrap();
    session.advance_through_wakes(Duration::from_millis(100));
    session.key(keys::A, false);
    // Retire and replace the latch as well as the physical same-code stroke.
    session.tap(29);
    session.tap(29);
    let from = client.state.events.len();
    session.key(keys::A, true);
    let new = session.runtime.test_key_press_serial(keys::A).unwrap();
    assert_ne!(old, new);
    session.runtime.accept_key(keys::A, old);
    session.runtime.accept_key(keys::A, 0);
    session.runtime.deliver_held_key(keys::A, old);
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, keys::A), (Vec::new(), 0));
    session.key(keys::A, false);
    session.key(Z, true);
    session.advance_through_wakes(Duration::from_millis(600));
    session.key(Z, false);
    session.roundtrip(&mut client);
    let (presses, _) = heard(&client, from, Z);
    assert_eq!(presses.len(), 1);
    assert_ne!(
        presses[0] & 4,
        0,
        "neither stale acknowledgement consumed the newer latch"
    );
}

fn slow_sticky_capture() -> (HeadlessSession, Probe, ZwpKeyboardShortcutsInhibitorV1) {
    let (mut session, settings) = start();
    choose_keyboard(&mut session, &settings, "us", "");
    change(
        &mut session,
        &settings,
        json!({"kind": "sticky_keys", "on": true}),
    );
    let mut client = typed_into(&mut session);
    let (inhibitor, events) = super::keyboard_capture::request(&client, 0);
    session.roundtrip(&mut client);
    session.chord(&[keys::LEFT_CTRL, keys::ALT], keys::ESCAPE);
    session.roundtrip(&mut client);
    assert_eq!(events.lock().unwrap().last(), Some(&true));
    assert!(session
        .runtime
        .wayland
        .keyboard_delivery
        .observed
        .active
        .is_some());
    change(
        &mut session,
        &settings,
        json!({"kind": "slow_keys", "on": true, "delay_ms": 600}),
    );
    session.tap(keys::LEFT_SHIFT);
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    (session, client, inhibitor)
}

#[test]
fn same_focus_route_retirement_keeps_queued_rejections_from_consuming_a_sticky_latch() {
    seeddesk_test_seal::seal_test!();
    const B: u32 = 48;
    const Z: u32 = 44;
    let (mut session, mut client, inhibitor) = slow_sticky_capture();
    let focus = session.runtime.wayland.focused_window;
    let keyboard_epoch = session.runtime.wayland.desktop_keyboard.epoch;
    let group = session.runtime.wayland.desktop_keyboard.group;
    let route = session.runtime.wayland.delivery_route();
    assert!(!session.runtime.wayland.input_access.local_only);
    let from = client.state.events.len();
    let held = session.runtime.hold_desktop_answer_after_key_for_test(B);
    session.key_unanswered(B, true);
    session.turn_until("B's real generation request to be held", |_| {
        held.press_serial().is_some()
    });
    let old = session.runtime.test_key_press_serial(B).unwrap();
    assert_eq!(held.press_serial(), Some(old));
    // B's real answer is unread; A must stay queued with the old route, before XKB.
    session.await_unread_answer();
    session.key_unanswered(keys::A, true);
    assert_eq!(session.runtime.test_key_press_serial(keys::A), None);
    assert_eq!(held.press_serial(), Some(old));
    inhibitor.destroy();
    session.roundtrip_without_the_generation(&mut client);
    assert_eq!(session.runtime.wayland.focused_window, focus);
    assert_eq!(
        session.runtime.wayland.desktop_keyboard.epoch,
        keyboard_epoch
    );
    assert_eq!(session.runtime.wayland.desktop_keyboard.group, group);
    assert_ne!(session.runtime.wayland.delivery_route(), route);
    assert!(!session.runtime.wayland.input_access.local_only);
    drop(held);
    session.await_desktop_answers();
    assert_eq!(session.runtime.test_key_press_serial(B), None);
    assert_eq!(session.runtime.test_key_press_serial(keys::A), None);
    session.runtime.accept_key(B, old);
    session.runtime.deliver_held_key(B, old);
    session.key(B, false);
    session.key(keys::A, false);
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, B), (Vec::new(), 0));
    assert_eq!(heard(&client, from, keys::A), (Vec::new(), 0));
    assert!(
        session.runtime.wayland.keyboard.modifier_state().shift,
        "neither the stale answer nor the quarantined queued press admitted a latch consumer"
    );
    // A fresh stroke under the unchanged replacement route still counts.
    session.key(Z, true);
    session.advance_through_wakes(Duration::from_millis(600));
    session.key(Z, false);
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, Z), (vec![SHIFT_MASK], 1));
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
}

#[test]
fn same_focus_route_retirement_rejects_slow_delivery_and_retained_activation() {
    seeddesk_test_seal::seal_test!();
    use super::input_receipts::{acknowledge_activation, event, send};
    use crate::desktop_observation::ObservedInputKind;
    const Z: u32 = 44;
    let (mut session, mut client, inhibitor) = slow_sticky_capture();
    send(
        &session,
        event(1, ObservedInputKind::DeviceAdded),
        InputMessage::PointerDevices {
            request: None,
            inventory: Default::default(),
            error: None,
        },
    );
    session.runtime.apply_input();
    session.await_desktop_answers();
    let key = |code, state, time| InputMessage::Key {
        device: HEADLESS_KEYBOARD.into(),
        key: Keycode::new(code + 8),
        state,
        time,
        press_sequence: 0,
    };
    let from = client.state.events.len();
    send(
        &session,
        event(2, ObservedInputKind::Key),
        key(keys::A, KeyState::Pressed, 2),
    );
    session.runtime.apply_input();
    session.await_desktop_answers();
    let old = session.runtime.test_key_press_serial(keys::A).unwrap();
    let focus = session.runtime.wayland.focused_window;
    let keyboard_epoch = session.runtime.wayland.desktop_keyboard.epoch;
    let group = session.runtime.wayland.desktop_keyboard.group;
    let route = session.runtime.wayland.delivery_route();
    assert_eq!(heard(&client, from, keys::A), (Vec::new(), 0));
    let stopped = session.stop_generation();
    inhibitor.destroy();
    session.roundtrip_without_the_generation(&mut client);
    assert_eq!(session.runtime.wayland.focused_window, focus);
    assert_eq!(
        session.runtime.wayland.desktop_keyboard.epoch,
        keyboard_epoch
    );
    assert_eq!(session.runtime.wayland.desktop_keyboard.group, group);
    assert_ne!(session.runtime.wayland.delivery_route(), route);
    assert!(!session.runtime.wayland.input_access.local_only);
    assert!(
        !acknowledge_activation(&mut session, keys::A, old),
        "AcceptKey cannot admit physical evidence from the retired route"
    );
    session.runtime.deliver_held_key(keys::A, old);
    session.roundtrip_without_the_generation(&mut client);
    assert_eq!(heard(&client, from, keys::A), (Vec::new(), 0));
    send(
        &session,
        event(3, ObservedInputKind::Key),
        key(keys::A, KeyState::Released, 3),
    );
    session.runtime.apply_input();
    drop(stopped);
    session.await_desktop_answers();
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    // Retain a fresh, still-Slow observed stroke on the current route.
    send(
        &session,
        event(4, ObservedInputKind::Key),
        key(Z, KeyState::Pressed, 4),
    );
    session.runtime.apply_input();
    session.await_desktop_answers();
    let fresh = session.runtime.test_key_press_serial(Z).unwrap();
    let route = session.runtime.wayland.delivery_route();
    let stopped = session.stop_generation();
    // Reach the real Slow deadline without letting its queued Wake answer yet.
    session.clock.advance(Duration::from_millis(600));
    assert!(acknowledge_activation(&mut session, Z, fresh));
    assert!(
        !acknowledge_activation(&mut session, Z, fresh),
        "the exact physical evidence is single-use"
    );
    session.runtime.deliver_held_key(Z, fresh);
    session.roundtrip_without_the_generation(&mut client);
    assert_eq!(session.runtime.wayland.delivery_route(), route);
    assert_eq!(heard(&client, from, Z), (vec![SHIFT_MASK], 0));
    send(
        &session,
        event(5, ObservedInputKind::Key),
        key(Z, KeyState::Released, 5),
    );
    session.runtime.apply_input();
    drop(stopped);
    session.await_desktop_answers();
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, keys::A), (Vec::new(), 0));
    assert_eq!(heard(&client, from, Z), (vec![SHIFT_MASK], 1));
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
}

#[test]
fn sticky_latches_retire_when_their_focus_map_or_protection_context_ends() {
    seeddesk_test_seal::seal_test!();
    for boundary in 0..3 {
        let (mut session, settings) = start();
        change(
            &mut session,
            &settings,
            json!({"kind": "sticky_keys", "on": true}),
        );
        let mut client = typed_into(&mut session);
        session.tap(keys::LEFT_SHIFT);
        match boundary {
            0 => {
                let mut other = session.connect();
                other.create_window(&mut session, "New aid focus", (300, 200), None);
                session.raise("New aid focus");
                session.raise(TITLE);
            }
            1 => choose_keyboard(&mut session, &settings, "us", ""),
            _ => session.runtime.drop_queued_keys(),
        }
        let from = client.state.events.len();
        session.tap(keys::A);
        session.roundtrip(&mut client);
        let (presses, _) = heard(&client, from, keys::A);
        assert_eq!(presses.len(), 1);
        assert_eq!(
            presses[0] & SHIFT_MASK,
            0,
            "boundary {boundary} retires the latch"
        );
    }
}

#[test]
fn a_slow_rejected_escape_keeps_the_drag_until_a_fresh_escape_is_accepted() {
    seeddesk_test_seal::seal_test!();
    let (mut session, settings) = start();
    change(
        &mut session,
        &settings,
        json!({"kind": "slow_keys", "on": true, "delay_ms": 600}),
    );
    let mut source = session.connect();
    let sw = source.create_window(&mut session, "Aid drag source", (1000, 200), None);
    let mut target = session.connect();
    target.create_window(&mut session, "Aid drag target", (300, 600), None);
    session.raise("Aid drag target");
    let sr = session.client_rectangle(session.window_id("Aid drag source"));
    let tr = session.client_rectangle(session.window_id("Aid drag target"));
    session.move_pointer(crate::model::Point {
        x: f64::from(sr.x) + 24.0,
        y: f64::from(sr.y) + 24.0,
    });
    session.button(true);
    session.roundtrip(&mut source);
    let press = source
        .last_press()
        .expect("the physical press reached the drag source");
    source.start_drag(&mut session, sw, press, b"file:///accepted-escape\n");
    session.move_pointer(crate::model::Point {
        x: f64::from(tr.x) + 24.0,
        y: f64::from(tr.bottom()) - 24.0,
    });
    session.roundtrip(&mut target);
    target.accept_drag(&mut session, 0);
    assert!(session.runtime.wayland.active_drag.is_some());
    session.key(keys::ESCAPE, true);
    session.advance_through_wakes(Duration::from_millis(100));
    session.key(keys::ESCAPE, false);
    session.advance_through_wakes(Duration::from_millis(600));
    assert!(
        session.runtime.wayland.active_drag.is_some(),
        "an early rejected Escape cancels nothing"
    );
    session.key(keys::ESCAPE, true);
    assert!(
        session.runtime.wayland.active_drag.is_some(),
        "a pending Escape cancels nothing"
    );
    session.advance_through_wakes(Duration::from_millis(600));
    session.roundtrip(&mut source);
    session.roundtrip(&mut target);
    assert!(session.runtime.wayland.active_drag.is_none());
    assert!(source.state.data.source_cancelled);
    assert!(!source.state.data.source_dropped && !source.state.data.source_finished);
    assert!(!target.state.data.dropped);
    assert_eq!(
        session.runtime.wayland.pressed_pointer_buttons,
        [272],
        "accepted cancellation never releases the physical button"
    );
    session.key(keys::ESCAPE, false);
    session.button(false);
    session.roundtrip(&mut source);
    session.roundtrip(&mut target);
    assert!(!target.state.data.dropped && !source.state.data.source_dropped);
}

#[test]
fn mouse_keys_move_the_pointer_and_click_with_the_keypad() {
    seeddesk_test_seal::seal_test!();
    const KP6: u32 = 77;
    const KP5: u32 = 76;
    let (mut session, settings) = start();
    let answer = change(
        &mut session,
        &settings,
        json!({"kind": "mouse_keys", "on": true}),
    );
    assert_eq!(answer["aids"]["mouse_keys"], json!(true), "{answer}");
    let mut client = typed_into(&mut session);
    let content = session.client_rectangle(session.window_id(TITLE));
    session.move_pointer(crate::model::Point {
        x: f64::from(content.x) + 20.0,
        y: f64::from(content.y) + 20.0,
    });
    let from = client.state.events.len();
    let before = session.runtime.model.pointer();

    session.key(KP6, true);
    session.advance_through_wakes(Duration::from_millis(300));
    session.key(KP6, false);
    let after = session.runtime.model.pointer();
    assert!(
        after.x > before.x + 10.0,
        "held 6 moves it right: {before:?} → {after:?}"
    );
    assert_eq!(after.y, before.y);
    assert!(
        after.x < f64::from(content.right()),
        "still over the window: {after:?} in {content:?}"
    );

    let intents = session.runtime.wayland.recent_user_intents.len();
    session.tap(KP5);
    session.roundtrip(&mut client);
    assert_eq!(
        session.runtime.wayland.recent_user_intents.len(),
        intents,
        "a synthesized pointer click must not manufacture physical intent"
    );
    assert_eq!(
        session
            .runtime
            .wayland
            .held_pointer_presses
            .inferred_origin(PRIMARY_BUTTON),
        None
    );
    let events = &client.state.events[from..];
    let clicks = |pressed| {
        events
            .iter()
            .filter(|event| {
                matches!(event, ProbeEvent::Button { button: 272, pressed: was, .. } if *was == pressed)
            })
            .count()
    };
    assert_eq!(
        (clicks(true), clicks(false)),
        (1, 1),
        "5 clicked once: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProbeEvent::Key { key: KP5 | KP6, .. })),
        "the program never heard the keypad"
    );

    // The same logical button can also be held by a native source. A
    // MouseKeys click must neither replace nor release its physical receipt.
    session.button(true);
    let native = session
        .runtime
        .wayland
        .held_pointer_presses
        .inferred_origin(PRIMARY_BUTTON);
    assert!(native.is_some());
    let intents = session.runtime.wayland.recent_user_intents.len();
    session.tap(KP5);
    assert_eq!(
        session
            .runtime
            .wayland
            .held_pointer_presses
            .inferred_origin(PRIMARY_BUTTON),
        native
    );
    assert_eq!(session.runtime.wayland.recent_user_intents.len(), intents);
    session.button(false);
    assert_eq!(
        session
            .runtime
            .wayland
            .held_pointer_presses
            .inferred_origin(PRIMARY_BUTTON),
        None
    );
}

/// MouseKeys consent checks judge a keypad click by its key-press time, not delayed desktop
/// delivery: a key pressed before Allow was enabled cannot answer even if delivered afterward.
#[test]
fn a_keypad_click_is_judged_by_when_its_key_was_pressed() {
    seeddesk_test_seal::seal_test!();
    const KP5: u32 = 76;
    let (mut session, settings) = start();
    change(
        &mut session,
        &settings,
        json!({"kind": "mouse_keys", "on": true}),
    );
    let (_tracker, question) = super::desktop_tools::ask_for_the_window_list(&mut session, 900);
    let asked = |session: &HeadlessSession| {
        session
            .runtime
            .wayland
            .desktop_tools
            .state()
            .requests
            .iter()
            .any(|request| request.id == question)
    };
    assert!(asked(&session));
    let allow = session
        .ui_inventory()
        .sources
        .into_iter()
        .flat_map(|source| source.nodes)
        .find(|node| node.label == "Allow while it runs")
        .expect("the question's Allow");
    session.move_pointer(centre(&allow));
    assert!(asked(&session));

    // The wake-up that ends the settling is what the stopped generation is
    // handed; the key arrives while it is outstanding.
    let stopped = session.stop_generation();
    session.clock().advance(Duration::from_secs(1));
    session.turn_until("the settling's wake-up to be handed over", |session| {
        !session.runtime.desktop_work_idle()
    });
    session.key_unanswered(KP5, true);
    drop(stopped);
    session.settle();
    session.key(KP5, false);
    assert!(
        asked(&session),
        "a keypad key pressed before Allow was shown enabled answered"
    );
    session.tap(KP5);
    session.settle();
    assert!(
        !asked(&session),
        "a keypad key pressed after Allow was shown enabled did not answer"
    );
}

#[test]
fn sticky_modifiers_follow_queued_transitions_instead_of_future_holds() {
    seeddesk_test_seal::seal_test!();
    let (mut session, settings) = start();
    change(
        &mut session,
        &settings,
        json!({"kind": "sticky_keys", "on": true}),
    );
    let mut client = typed_into(&mut session);
    for shift in [keys::LEFT_SHIFT, 54] {
        let from = client.state.events.len();
        let stopped = session.stop_generation();
        // Queue behind an outstanding request, then keep A physically down
        // while the earlier modifier tap is replayed.
        session.key_unanswered(48, true);
        session.key_unanswered(48, false);
        session.key_unanswered(shift, true);
        session.key_unanswered(shift, false);
        session.key_unanswered(keys::A, true);
        drop(stopped);
        session.roundtrip(&mut client);
        session.key(keys::A, false);
        session.tap(keys::A);
        session.roundtrip(&mut client);
        let (presses, releases) = heard(&client, from, keys::A);
        assert_eq!(presses.len(), 2);
        assert_eq!(releases, 2);
        assert_ne!(presses[0] & SHIFT_MASK, 0);
        assert_eq!(presses[1] & SHIFT_MASK, 0);

        let from = client.state.events.len();
        let stopped = session.stop_generation();
        session.key_unanswered(48, true);
        session.key_unanswered(48, false);
        session.key_unanswered(keys::A, true);
        session.key_unanswered(shift, true);
        session.key_unanswered(keys::A, false);
        session.key_unanswered(shift, false);
        drop(stopped);
        session.roundtrip(&mut client);
        session.tap(keys::A);
        session.roundtrip(&mut client);
        assert_eq!(heard(&client, from, keys::A), (vec![0, 0], 2));
    }
}

#[test]
fn clearing_sticky_shift_keeps_an_ordered_second_modifier_and_device_holds() {
    seeddesk_test_seal::seal_test!();
    let (mut session, settings) = start();
    change(
        &mut session,
        &settings,
        json!({"kind": "sticky_keys", "on": true}),
    );
    session.plug("event-aid-1", &VirtualDevice::keyboard("Aid 1"));
    session.plug("event-aid-2", &VirtualDevice::keyboard("Aid 2"));
    let mut client = typed_into(&mut session);
    for ctrl in [29, 97] {
        session.tap(keys::LEFT_SHIFT);
        let from = client.state.events.len();
        let stopped = session.stop_generation();
        session.key_unanswered_on("event-aid-1", keys::A, true);
        session.key_unanswered_on("event-aid-2", ctrl, true);
        session.key_unanswered_on("event-aid-1", keys::A, false);
        session.key_unanswered_on("event-aid-2", ctrl, false);
        drop(stopped);
        session.roundtrip(&mut client);
        let mut modifiers = 0;
        let mut released = false;
        for event in &client.state.events[from..] {
            match event {
                ProbeEvent::Modifiers { depressed, .. } => modifiers = *depressed,
                ProbeEvent::Key {
                    key,
                    pressed: false,
                    ..
                } if *key == keys::A => {
                    assert_ne!(
                        modifiers & 4,
                        0,
                        "Control is still ordered down at A release"
                    );
                    released = true;
                }
                _ => {}
            }
        }
        assert!(released);
        session.tap(keys::A);
        session.roundtrip(&mut client);
        assert_eq!(heard(&client, from, keys::A).0, [SHIFT_MASK, 0]);
    }

    // Replacing a keymap keeps the same ordered keyboard handle.
    let from = client.state.events.len();
    let stopped = session.stop_generation();
    session.key_unanswered(48, true);
    session.key_unanswered(48, false);
    session.key_unanswered(keys::LEFT_SHIFT, true);
    session.key_unanswered(keys::LEFT_SHIFT, false);
    session.key_unanswered(keys::A, true);
    let mut policy = session
        .runtime
        .wayland
        .desktop_keyboard
        .policy
        .clone()
        .unwrap();
    policy.layout = "us".into();
    session.runtime.apply_keyboard(&policy).unwrap();
    drop(stopped);
    session.roundtrip(&mut client);
    session.key(keys::A, false);
    session.tap(keys::A);
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, keys::A).0, [SHIFT_MASK, 0]);

    // The protection boundary discards the queued gesture before replay.
    let from = client.state.events.len();
    let stopped = session.stop_generation();
    session.key_unanswered(48, true);
    session.key_unanswered(48, false);
    session.key_unanswered(keys::LEFT_SHIFT, true);
    session.key_unanswered(keys::LEFT_SHIFT, false);
    session.key_unanswered(keys::A, true);
    session.key_unanswered(keys::A, false);
    session.runtime.drop_queued_keys();
    drop(stopped);
    session.roundtrip(&mut client);
    assert!(heard(&client, from, keys::A).0.is_empty());
    session.tap(keys::A);
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, keys::A).0, [0]);

    change(
        &mut session,
        &settings,
        json!({"kind": "sticky_keys", "on": false}),
    );
    let from = client.state.events.len();
    let stopped = session.stop_generation();
    session.key_unanswered(48, true);
    session.key_unanswered(48, false);
    session.key_unanswered(keys::LEFT_SHIFT, true);
    session.key_unanswered(keys::LEFT_SHIFT, false);
    session.key_unanswered(keys::A, true);
    drop(stopped);
    session.roundtrip(&mut client);
    session.key(keys::A, false);
    session.roundtrip(&mut client);
    assert_eq!(heard(&client, from, keys::A).0, [0]);
}
