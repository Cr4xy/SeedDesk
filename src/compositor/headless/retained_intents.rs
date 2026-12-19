//! Original physical input reaches production retained-intent dispatch. Launches
//! here are recorded stand-ins; this does not claim a client/toolkit handoff.
use super::super::runtime_events::ResponseActivationContext;
use super::*;
use crate::desktop_observation::ObservedInputKind;
use crate::desktop_protocol::DesktopIntentId;

fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 800, 600)]).application(
            launches::StandIn::repository("intent-target", "Intent target", (300, 200)),
        ),
    );
    input_receipts::send(
        &session,
        input_receipts::event(1, ObservedInputKind::DeviceAdded),
        InputMessage::PointerDevices {
            request: None,
            inventory: Default::default(),
            error: None,
        },
    );
    session.runtime.apply_input();
    session.await_desktop_answers();
    session.tap(keys::LEFT_META);
    session
}

fn apply(
    session: &mut HeadlessSession,
    action: DesktopAction,
    context: &mut ResponseActivationContext,
) {
    let before = session.runtime.wayland.desktop_snapshot();
    let mut preferences =
        PreparedPreferenceWrite::prepare(&action, &before.persistent_state).unwrap();
    let mut executables =
        PreparedExecutableResponse::prepare(&action, &before.prepared_executables).unwrap();
    session.runtime.handle_desktop_action_in_context(
        action,
        &mut preferences,
        &mut executables,
        context,
    );
}

fn retain(
    session: &mut HeadlessSession,
    context: &mut ResponseActivationContext,
) -> Option<DesktopIntentId> {
    let before = session.runtime.retained_desktop_intents.references();
    apply(
        session,
        DesktopAction::RetainDesktopIntent { request: 7 },
        context,
    );
    session
        .runtime
        .retained_desktop_intents
        .references()
        .into_iter()
        .find(|id| !before.contains(id))
}

fn physical_context(
    session: &mut HeadlessSession,
    serial: u64,
    code: u32,
) -> ResponseActivationContext {
    input_receipts::send(
        session,
        input_receipts::event(serial, ObservedInputKind::Key),
        InputMessage::Key {
            device: HEADLESS_KEYBOARD.into(),
            key: Keycode::new(code + 8),
            state: KeyState::Pressed,
            time: serial as u32,
            press_sequence: 0,
        },
    );
    session.runtime.apply_input();
    let press = session.runtime.test_key_press_serial(code).unwrap();
    input_receipts::activation_context(session, code, press)
}

fn redeem(session: &mut HeadlessSession, intent: DesktopIntentId) {
    apply(
        session,
        DesktopAction::WithDesktopIntent {
            intent,
            operation: Box::new(DesktopAction::LaunchApplication {
                application_id: "intent-target".into(),
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: 300,
                    height: 200,
                },
                size: LaunchSize::Program,
                parameters: BTreeMap::new(),
                kept_open_paths: Vec::new(),
                activation_target: LaunchActivationTarget::RegisteredApplication,
                activation_source: LaunchActivationSource::Desktop,
                clipboard_without_focus: false,
                desktop_tools: false,
                launch_context: 0,
                service_context: BTreeMap::new(),
                required_executable: None,
                image_declaration: None,
            }),
        },
        &mut ResponseActivationContext::default(),
    );
}

#[test]
fn retained_intent_uses_exact_physical_input_once_without_worker_or_synthetic_authority() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let stopped = session.stop_generation();
    let mut context = physical_context(&mut session, 2, keys::A);
    assert!(retain(&mut session, &mut ResponseActivationContext::default()).is_none());
    let intent = retain(&mut session, &mut context).expect("original admitted local stroke");
    assert!(retain(&mut session, &mut context).is_none());
    let serial = session.runtime.test_key_press_serial(keys::A).unwrap();
    let mut replay = input_receipts::activation_context(&mut session, keys::A, serial);
    assert!(
        retain(&mut session, &mut replay).is_none(),
        "same held stroke cannot grant twice"
    );
    // The callbacks queued above must drain before a different key can enter
    // XKB. Resuming the same generation does not create another local gesture.
    drop(stopped);
    session.await_desktop_answers();
    session.key(keys::A, false);
    let stopped = session.stop_generation();
    session
        .input
        .send(InputMessage::Key {
            device: HEADLESS_KEYBOARD.into(),
            key: Keycode::new(48 + 8),
            state: KeyState::Pressed,
            time: 3,
            press_sequence: 0,
        })
        .unwrap();
    session.runtime.apply_input();
    let serial = session.runtime.test_key_press_serial(48).unwrap();
    let mut synthetic = input_receipts::activation_context(&mut session, 48, serial);
    assert!(retain(&mut session, &mut synthetic).is_none());
    redeem(&mut session, DesktopIntentId::allocate());
    assert!(session.launches().is_empty());
    redeem(&mut session, intent);
    assert_eq!(session.launches().len(), 1);
    let launched = session.launches()[0].started().unwrap();
    assert!(launched.desktop_initiated && launched.activation_token.is_some());
    redeem(&mut session, intent);
    assert_eq!(session.launches().len(), 1);
    drop(stopped);
    session.await_desktop_answers();
}

#[test]
fn retained_intent_rejects_lock_epoch_and_original_expiry_without_launching() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    for (index, change) in [0, 1, 2].into_iter().enumerate() {
        let stopped = session.stop_generation();
        let code = 30 + index as u32;
        let mut context = physical_context(&mut session, 2 + index as u64, code);
        let intent = retain(&mut session, &mut context).unwrap();
        let epoch = session.runtime.desktop_work.key_epoch;
        match change {
            0 => session.runtime.input_suspended = true,
            1 => session.runtime.desktop_work.key_epoch += 1,
            _ => session.clock.advance(XDG_ACTIVATION_TOKEN_TTL),
        }
        redeem(&mut session, intent);
        assert!(session.launches().is_empty());
        session.runtime.input_suspended = false;
        session.runtime.desktop_work.key_epoch = epoch;
        redeem(&mut session, intent);
        assert!(
            session.launches().is_empty(),
            "refusal cannot become valid after recovery"
        );
        drop(stopped);
        session.await_desktop_answers();
        session.key(code, false);
    }
}

#[test]
fn retained_intent_cannot_cross_an_actual_generation_replacement() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let stopped = session.stop_generation();
    let mut context = physical_context(&mut session, 2, keys::A);
    let intent = retain(&mut session, &mut context).unwrap();
    let old_worker = session.runtime.wayland.desktop.worker_identity().unwrap();
    drop(stopped);
    session.await_desktop_answers();
    session.key(keys::A, false);
    let candidate = session.stage_generation(generations::Bundle {
        desktop: "retained-intent-replacement",
        applications: "retained-intent-replacement",
    });
    session.select_canonical(&candidate);
    session.press_reload();
    assert_ne!(
        session.runtime.wayland.desktop.worker_identity(),
        Some(old_worker)
    );
    redeem(&mut session, intent);
    assert!(session.launches().is_empty());
}
