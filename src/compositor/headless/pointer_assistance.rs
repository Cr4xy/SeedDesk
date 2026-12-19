//! Actual broker/generation/v6-owner exchange driven only by the manual clock.
//! The probe deliberately defers owner replies; native owner atomicity is
//! exercised separately by the app shell's TestWindow tests.
use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::probe::*;
use super::*;
use crate::desktop_observation::{ObservedInputEvent, ObservedInputKind};
use crate::desktop_protocol::{PointerOperation, PointerTarget};
use seeddesk_ui::accessibility::{
    dwell::{DwellAction, DwellControl, DwellSettings},
    pointer::{PointerRectangle, POINTER_DRAG, POINTER_PRIMARY_CLICK},
    service::{Change, Request},
};

fn start() -> (HeadlessSession, StartedLaunch) {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::settings())
            .application(StandIn::seedterm()),
    );
    session.tap(keys::LEFT_META);
    session.type_text("settings");
    let settings = match session.launch_start_menu_entry("Settings") {
        HeadlessLaunch::Started(launch) => launch,
        other => panic!("Settings launch: {other:?}"),
    };
    session
        .input
        .send(InputMessage::Observed {
            event: ObservedInputEvent {
                source_epoch: 1,
                serial: 1,
                device_incarnation: 1,
                device_serial: 1,
                kernel_device: Some(123),
                kernel_input_id: Some(456),
                source_micros: None,
                kind: ObservedInputKind::DeviceAdded,
            },
            messages: vec![InputMessage::PointerDevices {
                request: None,
                inventory: Default::default(),
                error: None,
            }],
        })
        .unwrap();
    session.settle();
    (session, settings)
}
fn change(session: &mut HeadlessSession, settings: &StartedLaunch, change: Change) {
    let answer: serde_json::Value =
        session.ask_desktop_service(settings, &Request::new(Some(change)));
    assert_eq!(answer["aids"]["dwell"]["on"], true);
}
fn enable(session: &mut HeadlessSession, settings: &StartedLaunch) {
    change(
        session,
        settings,
        Change::Dwell {
            settings: DwellSettings {
                on: true,
                ..DwellSettings::default()
            },
        },
    );
}
fn motion(session: &mut HeadlessSession, at: crate::model::Point, serial: u64) {
    let serial = serial + 1; // DeviceAdded was the first source event.
    let moved = session
        .runtime
        .wayland
        .physical_pointer
        .set_absolute(at.x, at.y);
    session
        .input
        .send(InputMessage::Observed {
            event: ObservedInputEvent {
                source_epoch: 1,
                serial,
                device_incarnation: 1,
                device_serial: serial,
                kernel_device: Some(123),
                kernel_input_id: Some(456),
                source_micros: Some(serial * 1000),
                kind: ObservedInputKind::PointerMotion,
            },
            messages: vec![InputMessage::PointerMoved {
                moved,
                relative: None,
                time: serial as u32,
            }],
        })
        .unwrap();
    session.settle();
}
fn target(revision: u64, identity: &str) -> PointerTarget {
    PointerTarget {
        identity: identity.into(),
        revision,
        rectangle: PointerRectangle {
            x: 0,
            y: 0,
            width: 320,
            height: 240,
        },
        operations: POINTER_PRIMARY_CLICK | POINTER_DRAG,
        control: seeddesk_ui::accessibility::pointer::PointerControl::Ordinary,
    }
}
#[test]
fn dwell_shell_menu_click_uses_the_ordinary_launcher_once_and_needs_new_motion() {
    seeddesk_test_seal::seal_test!();
    let (mut session, settings) = start();
    enable(&mut session, &settings);
    session.tap(keys::LEFT_META);
    session.type_text("seedterm");
    let at = session.start_menu_entry("SeedTerm");
    motion(
        &mut session,
        crate::model::Point {
            x: at.x + 30.0,
            y: at.y,
        },
        1,
    );
    motion(&mut session, at, 2);
    let before = session.launches().len();
    session.advance(Duration::from_millis(1000));
    assert!(
        matches!(&session.launches()[before..],[HeadlessLaunch::Started(launch)] if launch.application_id == "seedterm")
    );
    let launch = session.launches()[before].started().unwrap().clone();
    let mut launched = session.connect_launch(&launch);
    let window = launched.create_window(&mut session, "Dwell launched", (320, 240), None);
    session.roundtrip(&mut launched);
    assert!(
        launched.has_keyboard_enter(window),
        "the ordinary launch window must receive focus despite no physical-response token context"
    );
    session.advance(Duration::from_secs(10));
    assert_eq!(
        session.launches().len(),
        before + 1,
        "an unchanged pointer cannot repeat the launch"
    );
}
#[test]
fn dwell_native_wire_replacement_and_real_hold_retire_only_the_assisted_source() {
    seeddesk_test_seal::seal_test!();
    let (mut session, settings) = start();
    let mut owner = session.connect();
    let window = owner.create_window(&mut session, "Assisted owner", (320, 240), None);
    let rectangle = session.client_rectangle(session.window_id("Assisted owner"));
    session.move_pointer(middle(rectangle));
    assert_eq!(
        owner.observe_pointer_assistance(&mut session, window),
        None,
        "default off observes no owner"
    );
    enable(&mut session, &settings);
    let at = crate::model::Point {
        x: f64::from(rectangle.x + 40),
        y: f64::from(rectangle.y + 40),
    };
    motion(&mut session, at, 1);
    let first = owner
        .observe_pointer_assistance(&mut session, window)
        .unwrap();
    owner.publish_pointer_target(&mut session, window, first, &target(1, "source"));
    motion(
        &mut session,
        crate::model::Point {
            x: at.x + 20.0,
            ..at
        },
        2,
    );
    let current = owner
        .observe_pointer_assistance(&mut session, window)
        .unwrap();
    assert_ne!(first, current);
    owner.publish_pointer_target(&mut session, window, current, &target(1, "source"));
    session.advance(Duration::from_millis(600));
    owner.publish_pointer_target(&mut session, window, current, &target(2, "replacement"));
    session.advance(Duration::from_secs(2));
    session.roundtrip(&mut owner);
    assert!(
        owner.pointer_assistance_actions(window).is_empty(),
        "replacement under a stationary pointer cannot inherit elapsed dwell"
    );
    change(
        &mut session,
        &settings,
        Change::DwellControl {
            control: DwellControl::SelectAction {
                action: DwellAction::Drag,
            },
        },
    );
    motion(
        &mut session,
        crate::model::Point {
            x: at.x + 50.0,
            ..at
        },
        3,
    );
    let token = owner
        .observe_pointer_assistance(&mut session, window)
        .unwrap();
    owner.publish_pointer_target(&mut session, window, token, &target(2, "replacement"));
    session.advance(Duration::from_millis(1000));
    session.roundtrip(&mut owner);
    let admitted = owner
        .pointer_assistance_actions(window)
        .last()
        .unwrap()
        .clone();
    assert_eq!(admitted.operation, PointerOperation::BeginDrag);
    assert_eq!(
        (
            admitted.observation,
            admitted.revision,
            admitted.target.as_str()
        ),
        (token, 2, "replacement")
    );
    owner.answer_pointer_assistance(&mut session, window, admitted.request, true);
    session.button(true);
    session.roundtrip(&mut owner);
    assert_eq!(
        owner
            .pointer_assistance_actions(window)
            .last()
            .unwrap()
            .operation,
        PointerOperation::Cancel
    );
    assert!(session
        .runtime
        .wayland
        .pressed_pointer_buttons
        .contains(&272));
    assert!(!owner
        .pointer_assistance_actions(window)
        .iter()
        .any(|action| action.operation == PointerOperation::Drop));
    // A late start receipt cannot resurrect an already cancelled lease.
    owner.answer_pointer_assistance(&mut session, window, admitted.request, true);
    assert!(session
        .runtime
        .wayland
        .pressed_pointer_buttons
        .contains(&272));
    session.button(false);
    assert!(session.runtime.wayland.pressed_pointer_buttons.is_empty());
}

#[test]
fn painted_paused_controller_recovers_through_real_source_and_broker_while_menu_targets_stay_inert()
{
    seeddesk_test_seal::seal_test!();
    let (mut session, settings) = start();
    enable(&mut session, &settings);
    session.tap(keys::LEFT_META);
    session.type_text("seedterm");
    let ordinary = session.start_menu_entry("SeedTerm");
    change(
        &mut session,
        &settings,
        Change::DwellControl {
            control: DwellControl::Pause,
        },
    );
    let before = session.launches().len();
    motion(&mut session, ordinary, 1);
    session.advance(Duration::from_secs(2));
    assert_eq!(
        session.launches().len(),
        before,
        "ordinary paused launch rows remain inert"
    );
    for (control, paused, serial) in [("cancel", true, 2), ("resume", false, 3)] {
        let inventory = session.inventory();
        let suffix = format!(":{control}");
        let (_, node) = inventory.one("the actual adopted recovery control", |node| {
            node.control_id
                .as_deref()
                .is_some_and(|id| id.starts_with("dwell:") && id.ends_with(suffix.as_str()))
        });
        let at = centre(node);
        motion(&mut session, at, serial);
        session.advance(Duration::from_secs(1));
        let answer: serde_json::Value = session.ask_desktop_service(&settings, &Request::new(None));
        assert_eq!(answer["aids"]["dwell_status"]["paused"], paused);
        assert_eq!(
            session.launches().len(),
            before,
            "recovery must not activate a menu underneath"
        );
    }
    session.advance(Duration::from_secs(4));
    assert_eq!(
        session.launches().len(),
        before,
        "unchanged pointer cannot click again after Resume"
    );
}
