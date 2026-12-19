//! Native transport across actual capture objects. Explicit policy answers do
//! not authorize generation-model tokens or claim keyboard GUI/typing coverage.
use super::generations::Bundle;
use super::keyboard_capture::{enable, fixture, EnterKeys};
use super::probe::*;
use super::*;
use crate::desktop_protocol::{
    InputRoutingAction, KeyInputTarget, ShortcutKeyState, VirtualKeyInput, VirtualKeyOrigin,
};

fn input(session: &HeadlessSession, source: u64, code: u32) -> VirtualKeyInput {
    // Read the published fact without manually refreshing it: adoption must
    // have supplied the new lease before the next source can arrive.
    let target = session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target
        .unwrap();
    assert!(matches!(target.target, KeyInputTarget::Window { .. }));
    VirtualKeyInput {
        source,
        origin: VirtualKeyOrigin::Local,
        target,
        code,
        state: ShortcutKeyState::Pressed,
    }
}

fn heard(probe: &Probe, code: u32) -> Vec<bool> {
    probe
        .keys()
        .into_iter()
        .filter_map(|(key, pressed)| (key == code).then_some(pressed))
        .collect()
}

#[test]
fn capture_retirement_preserves_physical_holds_and_balances_each_native_source_once() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, _, _, inhibitor, events) = fixture();
    enable(&mut session, &mut guest, &events);
    guest.forget_events(&mut session);
    let old = input(&session, 1, keys::LEFT_SHIFT);
    let intents = session.runtime.wayland.recent_user_intents.len();
    session
        .runtime
        .headless_virtual_key_policy(old, false)
        .unwrap();
    assert_eq!(session.runtime.wayland.recent_user_intents.len(), intents);
    session.key(keys::LEFT_SHIFT, true);
    session.roundtrip(&mut guest);
    assert_eq!(heard(&guest, keys::LEFT_SHIFT), [true]);

    inhibitor.destroy();
    session.roundtrip(&mut guest);
    assert_eq!(heard(&guest, keys::LEFT_SHIFT), [true, false]);
    assert!(!session
        .runtime
        .virtual_key_source_current(old.source, old.origin, old.target));
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    assert!(session
        .runtime
        .input_routing
        .physical
        .contains(&Keycode::new(keys::LEFT_SHIFT + 8)));

    let fresh = input(&session, 2, keys::LEFT_SHIFT);
    assert_ne!(fresh.target, old.target);
    assert_eq!(fresh.target.target, old.target.target);
    session
        .runtime
        .headless_virtual_key_policy(fresh, false)
        .unwrap();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: old.source })
        .unwrap();
    assert!(session
        .runtime
        .headless_virtual_key_policy(
            VirtualKeyInput {
                state: ShortcutKeyState::Released,
                ..old
            },
            false
        )
        .is_err());
    session.key(keys::LEFT_SHIFT, false);
    session.roundtrip(&mut guest);
    assert_eq!(heard(&guest, keys::LEFT_SHIFT), [true, false, true]);
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    session
        .runtime
        .headless_virtual_key_policy(
            VirtualKeyInput {
                state: ShortcutKeyState::Released,
                ..fresh
            },
            false,
        )
        .unwrap();
    session.roundtrip(&mut guest);
    assert_eq!(heard(&guest, keys::LEFT_SHIFT), [true, false, true, false]);
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
}

#[test]
fn capture_object_removal_retires_an_inflight_virtual_source_without_the_generation() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, _, _, inhibitor, events) = fixture();
    enable(&mut session, &mut guest, &events);
    guest.forget_events(&mut session);
    let old = input(&session, 1, keys::LEFT_SHIFT);
    let stopped = session.stop_generation();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::VirtualKey { input: old })
        .unwrap();
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    inhibitor.destroy();
    session.roundtrip_without_the_generation(&mut guest);
    assert!(!session
        .runtime
        .virtual_key_source_current(old.source, old.origin, old.target));
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    assert!(heard(&guest, keys::LEFT_SHIFT).is_empty());
    let fresh = input(&session, 2, keys::LEFT_SHIFT);
    assert_ne!(fresh.target, old.target);
    drop(stopped);
    session.settle();
    session.roundtrip(&mut guest);
    assert!(
        heard(&guest, keys::LEFT_SHIFT).is_empty(),
        "a late answer cannot revive the captured source"
    );
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
    assert!(session
        .runtime
        .headless_virtual_key_policy(old, false)
        .is_err());
}

#[test]
fn queued_virtual_actions_count_as_input_and_cannot_cross_a_capture_epoch() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, _, _, inhibitor, events) = fixture();
    enable(&mut session, &mut guest, &events);
    guest.forget_events(&mut session);
    let old = input(&session, 1, 58);
    let stopped = session.stop_generation();
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::StateChanged);
    session
        .runtime
        .handle_input_routing(InputRoutingAction::VirtualKey { input: old })
        .unwrap();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: old.source })
        .unwrap();
    assert!(
        session.runtime.desktop_work.keys_queued(),
        "virtual work prevents neutral capture admission too"
    );
    assert!(!session.runtime.wayland.keyboard.modifier_state().caps_lock);
    inhibitor.destroy();
    session.roundtrip_without_the_generation(&mut guest);
    drop(stopped);
    session.settle();
    session.roundtrip(&mut guest);
    assert!(
        !session.runtime.wayland.keyboard.modifier_state().caps_lock,
        "the stale Caps press must be dropped before XKB"
    );
    assert!(heard(&guest, 58).is_empty());
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn capture_adoption_publishes_the_lease_before_the_first_new_virtual_source() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, _, _, _inhibitor, events) = fixture();
    let before = input(&session, 1, keys::A).target;
    enable(&mut session, &mut guest, &events);
    let first = input(&session, 1, keys::A);
    assert_ne!(first.target, before);
    assert_eq!(first.target.target, before.target);
    assert_eq!(first.target.keyboard_epoch, before.keyboard_epoch);
    guest.forget_events(&mut session);
    session
        .runtime
        .headless_virtual_key_policy(first, false)
        .unwrap();
    session.roundtrip(&mut guest);
    assert_eq!(heard(&guest, keys::A), [true]);
    session
        .runtime
        .headless_virtual_key_policy(
            VirtualKeyInput {
                state: ShortcutKeyState::Released,
                ..first
            },
            false,
        )
        .unwrap();
    session.roundtrip(&mut guest);
    assert_eq!(heard(&guest, keys::A), [true, false]);
}

#[test]
fn client_destruction_ends_virtual_delivery_while_stopped_and_keeps_physical_enter_keys() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut guest, _) = session.open_window("Old target", (640, 400));
    session.click_window_titled("Old target");
    let mut next = session.connect();
    let entered = EnterKeys::default();
    let _keyboard = next.seat().get_keyboard(&next.handle(), entered.clone());
    session.roundtrip(&mut next);
    session.key(keys::LEFT_SHIFT, true);
    let shift = input(&session, 1, keys::LEFT_SHIFT);
    let letter = input(&session, 2, keys::A);
    session
        .runtime
        .headless_virtual_key_policy(shift, false)
        .unwrap();
    session
        .runtime
        .headless_virtual_key_policy(letter, false)
        .unwrap();
    session.roundtrip(&mut guest);
    assert_eq!(heard(&guest, keys::LEFT_SHIFT), [true]);
    assert_eq!(heard(&guest, keys::A), [true]);
    let route = session.runtime.wayland.delivery_route();
    let stopped = session.stop_generation();
    drop(guest); // End the real connection; no generation answer is needed.
    session.roundtrip_without_the_generation(&mut next);
    assert_eq!(session.runtime.wayland.delivery_route(), route);
    for old in [shift, letter] {
        assert!(!session
            .runtime
            .virtual_key_source_current(old.source, old.origin, old.target));
    }
    let keyboard = &session.runtime.wayland.keyboard;
    assert!(!keyboard.pressed_keys().contains(&Keycode::new(keys::A + 8)));
    assert!(!keyboard.is_key_forwarded(Keycode::new(keys::A + 8)));
    assert!(keyboard.is_key_forwarded(Keycode::new(keys::LEFT_SHIFT + 8)));
    assert!(keyboard.modifier_state().shift);
    assert!(session
        .runtime
        .input_routing
        .physical
        .contains(&Keycode::new(keys::LEFT_SHIFT + 8)));
    drop(stopped);
    session.settle();
    next.create_window(&mut session, "Next target", (600, 400), None);
    session.click_window_titled("Next target");
    session.roundtrip(&mut next);
    let entries = entered.lock().unwrap();
    let keys_on_enter = entries
        .last()
        .expect("the new focus received a real keyboard Enter");
    assert!(
        !keys_on_enter.contains(&keys::A),
        "an ended virtual key cannot join another focus"
    );
    assert!(
        keys_on_enter.contains(&keys::LEFT_SHIFT),
        "normal physical seat holds follow focus"
    );
    drop(entries);
    session.key(keys::LEFT_SHIFT, false);
    session.roundtrip(&mut next);
    assert_eq!(heard(&next, keys::LEFT_SHIFT), [false]);
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    let fresh = input(&session, 3, keys::A);
    assert_ne!(fresh.target, letter.target);
    session
        .runtime
        .headless_virtual_key_policy(fresh, false)
        .unwrap();
    session
        .runtime
        .headless_virtual_key_policy(
            VirtualKeyInput {
                state: ShortcutKeyState::Released,
                ..fresh
            },
            false,
        )
        .unwrap();
    session.roundtrip(&mut next);
    assert_eq!(heard(&next, keys::A), [true, false]);
}

#[test]
fn capture_reload_waits_for_physical_release_and_retires_virtual_delivery() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut guest, _, id, _inhibitor, events) = fixture();
    enable(&mut session, &mut guest, &events);
    guest.forget_events(&mut session);
    session.key(keys::A, true);
    let letter = input(&session, 1, keys::A);
    let shift = input(&session, 2, keys::LEFT_SHIFT);
    session
        .runtime
        .headless_virtual_key_policy(letter, false)
        .unwrap();
    session
        .runtime
        .headless_virtual_key_policy(shift, false)
        .unwrap();
    let accepted = session.stage_generation(Bundle {
        desktop: "source-capture-reload",
        applications: "source-capture-apps",
    });
    session.select_canonical(&accepted);
    let generation = session.generation_process_id();
    // The public reload deliberately waits for every physical key to be up.
    // Observe source teardown at the armed boundary before completing it.
    session.chord(&[keys::LEFT_META], keys::W);
    session.roundtrip(&mut guest);
    assert!(session.runtime.reload_pending.is_some());
    assert!(session.runtime.reload_preparing.is_none());
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(session.window_id("Guest"), id);
    assert_eq!(
        session.runtime.wayland.keyboard_delivery.observed.active,
        None
    );
    for old in [letter, shift] {
        assert!(!session
            .runtime
            .virtual_key_source_current(old.source, old.origin, old.target));
    }
    assert_eq!(heard(&guest, keys::A), [true, false]);
    assert_eq!(heard(&guest, keys::LEFT_SHIFT), [true, false]);
    assert!(session
        .runtime
        .pressed_keys
        .values()
        .any(|keys| keys.contains(&Keycode::new(keys::A + 8))));
    assert!(session
        .runtime
        .input_routing
        .physical
        .contains(&Keycode::new(keys::A + 8)));
    assert!(session
        .runtime
        .wayland
        .keyboard
        .pressed_keys()
        .contains(&Keycode::new(keys::A + 8)));
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    assert!(!session
        .runtime
        .wayland
        .keyboard
        .is_key_forwarded(Keycode::new(keys::A + 8)));
    let fresh = input(&session, 3, keys::A);
    assert_ne!(fresh.target, letter.target);
    session
        .runtime
        .headless_virtual_key_policy(fresh, false)
        .unwrap();
    session.roundtrip(&mut guest);
    assert_eq!(heard(&guest, keys::A), [true, false, true]);
    // This physical release permits the actual generation replacement, which
    // retires the newly admitted virtual source at its own lifecycle boundary.
    session.key(keys::A, false);
    session.wait_for_reload();
    session.roundtrip(&mut guest);
    assert_ne!(session.generation_process_id(), generation);
    assert_eq!(heard(&guest, keys::A), [true, false, true, false]);
    assert!(!session
        .runtime
        .virtual_key_source_current(fresh.source, fresh.origin, fresh.target));
    assert!(!session
        .runtime
        .input_routing
        .physical
        .contains(&Keycode::new(keys::A + 8)));
    assert!(session.runtime.pressed_keys.values().all(HashSet::is_empty));
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
    let after_reload = input(&session, 4, keys::A);
    assert_ne!(after_reload.target, fresh.target);
    session
        .runtime
        .headless_virtual_key_policy(after_reload, false)
        .unwrap();
    session
        .runtime
        .headless_virtual_key_policy(
            VirtualKeyInput {
                state: ShortcutKeyState::Released,
                ..after_reload
            },
            false,
        )
        .unwrap();
    session.roundtrip(&mut guest);
    assert_eq!(
        heard(&guest, keys::A),
        [true, false, true, false, true, false]
    );
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}
