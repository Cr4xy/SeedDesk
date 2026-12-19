//! The actual broker input drain and deferred generation exchange, separately.
//!
//! The broker never waits for the generation's answer, so these scenarios do
//! wherever they read a receipt that only the answer can settle.
use super::*;
use crate::desktop_observation::{ObservedInputEvent, ObservedInputGeneration, ObservedInputKind};
use crate::model::Point;

pub(super) fn event(serial: u64, kind: ObservedInputKind) -> ObservedInputEvent {
    ObservedInputEvent {
        source_epoch: 1,
        serial,
        device_incarnation: 1,
        device_serial: serial,
        kernel_device: Some(123),
        kernel_input_id: Some(456),
        source_micros: (kind != ObservedInputKind::DeviceAdded).then_some(serial * 1000),
        kind,
    }
}

pub(super) fn send(session: &HeadlessSession, event: ObservedInputEvent, message: InputMessage) {
    session
        .input
        .send(InputMessage::Observed {
            event,
            messages: vec![message],
        })
        .unwrap();
}

fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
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
    assert_eq!(
        session
            .runtime
            .input_consumption
            .watermark()
            .unwrap()
            .serial,
        1
    );
    session
}

/// Use the actual action arm, including exact still-held stroke validation.
pub(super) fn acknowledge_activation(
    session: &mut HeadlessSession,
    code: u32,
    serial: u64,
) -> bool {
    activation_context(session, code, serial)
        .into_evidence()
        .is_some()
}

pub(super) fn activation_context(
    session: &mut HeadlessSession,
    code: u32,
    serial: u64,
) -> super::super::runtime_events::ResponseActivationContext {
    use super::super::runtime_events::ResponseActivationContext;
    let action = DesktopAction::AcceptKey {
        evdev_code: code,
        press_serial: serial,
    };
    let before = session.runtime.wayland.desktop_snapshot();
    let mut preferences =
        PreparedPreferenceWrite::prepare(&action, &before.persistent_state).unwrap();
    let mut executables =
        PreparedExecutableResponse::prepare(&action, &before.prepared_executables).unwrap();
    let mut context = ResponseActivationContext::default();
    session.runtime.handle_desktop_action_in_context(
        action,
        &mut preferences,
        &mut executables,
        &mut context,
    );
    context
}

#[test]
fn shell_activation_requires_a_physical_exact_accepted_stroke_and_retires_queued_releases() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.tap(keys::LEFT_META);
    let stopped = session.stop_generation();
    let key = |code, state, time| InputMessage::Key {
        device: HEADLESS_KEYBOARD.into(),
        key: Keycode::new(code + 8),
        state,
        time,
        press_sequence: 0,
    };
    send(
        &session,
        event(2, ObservedInputKind::Key),
        key(keys::A, KeyState::Pressed, 2),
    );
    session.runtime.apply_input();
    let serial = session.runtime.test_key_press_serial(keys::A).unwrap();
    assert!(
        !acknowledge_activation(&mut session, keys::A, serial.wrapping_add(1)),
        "an unverified returned serial has no authority"
    );
    assert!(
        acknowledge_activation(&mut session, keys::A, serial),
        "the original observed stroke may be admitted with Sticky disabled"
    );
    assert!(
        !acknowledge_activation(&mut session, keys::A, serial),
        "acceptance takes original evidence once"
    );
    drop(stopped);
    session.await_desktop_answers();
    session.key(keys::A, false);

    let stopped = session.stop_generation();
    send(
        &session,
        event(3, ObservedInputKind::Key),
        key(48, KeyState::Pressed, 3),
    );
    session.runtime.apply_input();
    let old = session.runtime.test_key_press_serial(48).unwrap();
    send(
        &session,
        event(4, ObservedInputKind::Key),
        key(48, KeyState::Released, 4),
    );
    send(
        &session,
        event(5, ObservedInputKind::Key),
        key(48, KeyState::Pressed, 5),
    );
    session.runtime.apply_input();
    assert!(
        !acknowledge_activation(&mut session, 48, old),
        "the old queued hold cannot borrow a later same-code physical press"
    );
    drop(stopped);
    session.await_desktop_answers();
    session.key(48, false);

    let stopped = session.stop_generation();
    session.input.send(key(46, KeyState::Pressed, 6)).unwrap();
    session.runtime.apply_input();
    let synthetic = session.runtime.test_key_press_serial(46).unwrap();
    assert!(
        !acknowledge_activation(&mut session, 46, synthetic),
        "an unwrapped synthetic key never acquires a physical receipt"
    );
    drop(stopped);
    session.await_desktop_answers();
    session.key(46, false);
}

fn queue_motion(session: &mut HeadlessSession) {
    let moved = session
        .runtime
        .model
        .set_pointer_absolute(320.0, 200.0)
        .unwrap();
    send(
        session,
        event(2, ObservedInputKind::PointerMotion),
        InputMessage::PointerMoved {
            moved: Some(moved),
            relative: None,
            time: 2,
        },
    );
}

#[test]
fn physical_source_queue_and_broker_routing_do_not_certify_deferred_generation() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    queue_motion(&mut session);
    // Sending on the actual input channel is earlier than the broker drain.
    assert_eq!(
        session
            .runtime
            .input_consumption
            .watermark()
            .unwrap()
            .serial,
        1
    );
    session.runtime.apply_input();
    let observed = session.runtime.desktop_observation().input.unwrap();
    assert!(observed.events[1].broker_routed);
    assert_eq!(
        observed.events[1].generation,
        ObservedInputGeneration::Pending
    );
    assert_eq!(observed.settled.unwrap().serial, 1);
    // Manual behavior time can move arbitrarily without pretending the held
    // generation work finished. There is no wall-clock sleep in this proof.
    session.clock.advance(Duration::from_secs(10));
    assert_eq!(
        session
            .runtime
            .input_consumption
            .watermark()
            .unwrap()
            .serial,
        1
    );
    session.runtime.flush_pending_desktop_motion();
    assert_eq!(
        session
            .runtime
            .input_consumption
            .watermark()
            .unwrap()
            .serial,
        1
    );
    session.await_desktop_answers();
    let observed = session.runtime.desktop_observation().input.unwrap();
    assert_eq!(
        observed.events[1].generation,
        ObservedInputGeneration::Applied
    );
    assert_eq!(observed.settled.unwrap().serial, 2);
    assert_eq!(
        session.runtime.wayland.pointer_positions.generation,
        Point { x: 320.0, y: 200.0 }
    );
}

#[test]
fn failed_generation_flush_cannot_publish_a_settled_input_receipt() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    queue_motion(&mut session);
    session.runtime.apply_input();
    session.expect_generation_failures();
    // End this exact owned worker; its successful process cleanup is separate
    // from the pending exchange, which must fail instead of minting evidence.
    session.runtime.wayland.desktop.stop();
    session.runtime.flush_pending_desktop_motion();
    assert!(session.runtime.wayland.desktop_error.is_some());
    let observed = session.runtime.desktop_observation().input.unwrap();
    assert_eq!(
        observed.events[1].generation,
        ObservedInputGeneration::Failed
    );
    assert_eq!(observed.settled.unwrap().serial, 1);
}

#[test]
fn a_key_receipt_is_published_after_the_real_keyboard_route_changes_the_seat() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    send(
        &session,
        event(2, ObservedInputKind::Key),
        InputMessage::Key {
            device: HEADLESS_KEYBOARD.to_owned(),
            key: Keycode::new(58 + 8),
            state: KeyState::Pressed,
            time: 2,
            press_sequence: 0,
        },
    );
    assert!(!session.runtime.wayland.keyboard.modifier_state().caps_lock);
    assert_eq!(
        session
            .runtime
            .input_consumption
            .watermark()
            .unwrap()
            .serial,
        1
    );
    session.runtime.apply_input();
    // The keymap has taken the key at once; its receipt waits until the
    // generation has answered for it.
    assert!(session.runtime.wayland.keyboard.modifier_state().caps_lock);
    assert_eq!(
        session
            .runtime
            .input_consumption
            .watermark()
            .unwrap()
            .serial,
        1
    );
    session.await_desktop_answers();
    assert_eq!(
        session
            .runtime
            .input_consumption
            .watermark()
            .unwrap()
            .serial,
        2
    );
    send(
        &session,
        event(3, ObservedInputKind::DeviceRemoved),
        InputMessage::DeviceRemoved {
            device: HEADLESS_KEYBOARD.to_owned(),
            keyboard: true,
        },
    );
    session.runtime.apply_input();
    session.await_desktop_answers();
    assert!(!session.runtime.pressed_keys.contains_key(HEADLESS_KEYBOARD));
    assert_eq!(
        session
            .runtime
            .input_consumption
            .watermark()
            .unwrap()
            .serial,
        3
    );
}

#[test]
fn nonkeyboard_removal_receipt_covers_its_inventory_exchange() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.expect_generation_failures();
    session.runtime.wayland.desktop.stop();
    session
        .input
        .send(InputMessage::Observed {
            event: event(2, ObservedInputKind::DeviceRemoved),
            messages: vec![
                InputMessage::PointerDevices {
                    request: None,
                    inventory: Default::default(),
                    error: None,
                },
                InputMessage::DeviceRemoved {
                    device: "pointer".to_owned(),
                    keyboard: false,
                },
            ],
        })
        .unwrap();
    session.runtime.apply_input();
    let observed = session.runtime.desktop_observation().input.unwrap();
    assert!(observed.events[1].broker_routed);
    assert_eq!(
        observed.events[1].generation,
        ObservedInputGeneration::Failed
    );
    assert_eq!(observed.settled.unwrap().serial, 1);
}

#[test]
fn wake_motion_cannot_hide_a_failed_power_generation_exchange() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{DisplayPower, PowerOperation};

    let mut session = start();
    session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    session
        .runtime
        .handle_power_operation(PowerOperation::Display {
            request: 1,
            power: DisplayPower::Off,
        });
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::Off
    );
    session.expect_generation_failures();
    session.runtime.wayland.desktop.stop();
    queue_motion(&mut session);
    session.runtime.apply_input();
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::On
    );
    // Wake policy consumed this motion before the ordinary motion batch. Its
    // actual failed PowerChanged response must survive the empty final flush.
    let observed = session.runtime.desktop_observation().input.unwrap();
    assert!(observed.events[1].broker_routed);
    assert_eq!(
        observed.events[1].generation,
        ObservedInputGeneration::Failed
    );
    assert_eq!(observed.settled.unwrap().serial, 1);
}
