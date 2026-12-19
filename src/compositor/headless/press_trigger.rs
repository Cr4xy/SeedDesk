//! A press trigger's primary press is held back from the rest of the desktop:
//! another program's open menu survives it, focus and stacking stay as they
//! were, and only the trigger's own client is told. Everything else about the
//! same point — another button, a withdrawn rectangle — still behaves as an
//! ordinary press, which is what makes the held-back one distinguishable.

use super::probe::*;
use super::*;

const SECONDARY: u32 = 0x111;

/// The desktop as one press could change it: which window has the keyboard,
/// and the order the windows stand in.
fn arrangement(session: &HeadlessSession) -> (Option<u64>, Vec<u64>) {
    (
        session.runtime.wayland.focused_window,
        session
            .runtime
            .wayland
            .windows
            .iter()
            .map(|record| record.id)
            .collect(),
    )
}

fn triggered(probe: &Probe) -> usize {
    probe
        .state
        .events
        .iter()
        .filter(|event| matches!(event, ProbeEvent::PressTriggered { .. }))
        .count()
}

fn buttons(probe: &Probe) -> Vec<(u32, bool)> {
    probe
        .state
        .surface_events
        .iter()
        .filter_map(|event| match event {
            ProbeSurfaceEvent::Button {
                button, pressed, ..
            } => Some((*button, *pressed)),
            _ => None,
        })
        .collect()
}

/// Spawns a full-surface press-trigger window and an explicit-grab menu on separate displays;
/// because new windows center on the pointer's display, separate displays keep both wholly visible
/// regardless of stacking.
fn menu_beside_a_trigger(
    session: &mut HeadlessSession,
) -> (Probe, Probe, usize, crate::model::Point) {
    let layout = session.layout();
    assert_eq!(layout.len(), 2, "the scenario needs two displays");

    session.move_pointer(middle(layout[1]));
    let mut owner = session.connect_as(ProbeIdentity::new("trigger-owner", 1));
    let trigger_window = owner.create_window(session, "Trigger owner", (400, 300), None);
    let trigger = owner.press_trigger(trigger_window);
    trigger.set_region(0, 0, 400, 300);
    session.roundtrip(&mut owner);
    let owner_rectangle = session.client_rectangle(session.window_id("Trigger owner"));

    session.move_pointer(middle(layout[0]));
    let mut menus = session.connect_as(ProbeIdentity::new("menu-owner", 1));
    let window = menus.create_window(session, "Menu owner", (400, 300), None);
    let menus_rectangle = session.client_rectangle(session.window_id("Menu owner"));
    assert!(
        !menus_rectangle.contains(middle(owner_rectangle)),
        "the two windows {menus_rectangle:?} and {owner_rectangle:?} were meant to stand apart"
    );
    session.move_pointer(middle(menus_rectangle));
    menus.forget_events(session);
    session.pointer_button(SECONDARY, true);
    session.roundtrip(&mut menus);
    let press = menus
        .last_press()
        .expect("the menu's window received its actual press serial");
    let popup = menus.create_popup_on(
        session,
        ProbeSurface::Window(window),
        Rect {
            x: menus_rectangle.width / 2,
            y: menus_rectangle.height / 2,
            width: 1,
            height: 1,
        },
        (120, 80),
        Some(press),
    );
    session.pointer_button(SECONDARY, false);
    session.roundtrip(&mut menus);
    assert!(!menus.state.popups[popup].dismissed);
    (owner, menus, popup, middle(owner_rectangle))
}

#[test]
fn a_triggered_press_leaves_another_programs_menu_focus_and_stacking_alone() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1280, 800),
    ]);
    let (mut owner, mut menus, popup, at) = menu_beside_a_trigger(&mut session);
    // The menu holds the pointer grab, so only the seat's own hit test, not
    // where the grab would send the press, can find the trigger here.
    let before = arrangement(&session);
    owner.forget_events(&mut session);
    menus.forget_events(&mut session);

    session.click(at);
    session.roundtrip(&mut owner);
    session.roundtrip(&mut menus);

    assert_eq!(triggered(&owner), 1, "the trigger's client was told once");
    assert!(
        buttons(&owner).is_empty(),
        "the held-back press reached its surface as well: {:?}",
        owner.state.surface_events
    );
    assert!(
        buttons(&menus).is_empty(),
        "the held-back press reached the menu's program: {:?}",
        menus.state.surface_events
    );
    assert!(
        !menus.state.popups[popup].dismissed,
        "the held-back press closed another program's menu"
    );
    assert_eq!(
        arrangement(&session),
        before,
        "the held-back press moved focus or stacking"
    );
    assert!(!owner
        .state
        .surface_events
        .iter()
        .any(|event| matches!(event, ProbeSurfaceEvent::KeyboardEnter(_))));

    // Every other button on the same control is an ordinary press, and an
    // ordinary press outside a grabbing menu's program closes that menu.
    session.secondary_click(at);
    session.roundtrip(&mut owner);
    session.roundtrip(&mut menus);
    assert_eq!(triggered(&owner), 1, "only the primary button is held back");
    assert!(
        menus.state.popups[popup].dismissed,
        "an ordinary press beside a grabbing menu left it open"
    );
    owner.disconnect(&mut session);
    menus.disconnect(&mut session);
}

#[test]
fn a_withdrawn_trigger_lets_the_press_through_as_an_ordinary_one() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let mut owner = session.connect_as(ProbeIdentity::new("trigger-owner", 1));
    let window = owner.create_window(&mut session, "Trigger owner", (400, 300), None);
    let rectangle = session.client_rectangle(session.window_id("Trigger owner"));
    let trigger = owner.press_trigger(window);
    trigger.set_region(0, 0, 200, 150);
    session.roundtrip(&mut owner);
    let inside = crate::model::Point {
        x: f64::from(rectangle.x + 100),
        y: f64::from(rectangle.y + 75),
    };
    let outside = crate::model::Point {
        x: f64::from(rectangle.x + 300),
        y: f64::from(rectangle.y + 225),
    };

    owner.forget_events(&mut session);
    session.click(outside);
    session.roundtrip(&mut owner);
    assert_eq!(
        triggered(&owner),
        0,
        "a press beside the control was held back"
    );
    assert_eq!(buttons(&owner), [(0x110, true), (0x110, false)]);

    owner.forget_events(&mut session);
    session.click(inside);
    session.roundtrip(&mut owner);
    assert_eq!(triggered(&owner), 1);
    assert!(buttons(&owner).is_empty());

    // A rectangle with no area withdraws the control.
    trigger.set_region(0, 0, 0, 0);
    session.roundtrip(&mut owner);
    owner.forget_events(&mut session);
    session.click(inside);
    session.roundtrip(&mut owner);
    assert_eq!(
        triggered(&owner),
        0,
        "a withdrawn trigger still held a press back"
    );
    assert_eq!(buttons(&owner), [(0x110, true), (0x110, false)]);

    // A rectangle whose far edge would overflow is refused the same way.
    trigger.set_region(i32::MAX - 1, 0, 10, 10);
    session.roundtrip(&mut owner);
    owner.forget_events(&mut session);
    session.click(inside);
    session.roundtrip(&mut owner);
    assert_eq!(triggered(&owner), 0);
    trigger.destroy();
    owner.disconnect(&mut session);
}
