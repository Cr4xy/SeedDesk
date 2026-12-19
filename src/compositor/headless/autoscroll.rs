//! The middle button scrolls, end to end on a headless session: the broker
//! keeps the press from the program, holds the pointer still for it while the
//! hand moves, delivers the desktop's scroll steps to it as one smooth scroll,
//! and hands it the click back when the press never travelled; the generation
//! decides all of that.
//!
//! The probe is a real Wayland client, so what it records is exactly what any
//! program would be told — and, as much to the point, what it is not.

use super::probe::*;
use super::*;

const DESKTOP: (u16, u16) = (1280, 800);

fn start() -> HeadlessSession {
    HeadlessSession::start_single("Virtual-1", DESKTOP.0, DESKTOP.1)
}

fn buttons(probe: &Probe) -> Vec<(u32, bool)> {
    probe.buttons()
}

fn positions(probe: &Probe, window: usize) -> Vec<(f64, f64)> {
    probe
        .state
        .events
        .iter()
        .filter_map(|event| match event {
            ProbeEvent::PointerAt { window: on, x, y } if *on == window => Some((*x, *y)),
            _ => None,
        })
        .collect()
}

fn hold(session: &HeadlessSession) -> Option<u64> {
    session.runtime.wayland.pointer_hold.map(|hold| hold.window)
}

fn scroll_for(session: &mut HeadlessSession, probe: &mut Probe, by: Duration) {
    session.advance_in_steps(by, Duration::from_millis(8));
    session.roundtrip(probe);
}

fn position_at_first_button(probe: &Probe, window: usize) -> Option<(f64, f64)> {
    probe
        .state
        .events
        .iter()
        .take_while(|event| !matches!(event, ProbeEvent::Button { .. }))
        .filter_map(|event| match event {
            ProbeEvent::PointerAt { window: on, x, y } if *on == window => Some((*x, *y)),
            _ => None,
        })
        .last()
}

fn real_pointer_in(session: &HeadlessSession, id: u64) -> (f64, f64) {
    let rectangle = session.client_rectangle(id);
    let pointer = session.runtime.wayland.physical_pointer.position();
    (
        pointer.x - f64::from(rectangle.x),
        pointer.y - f64::from(rectangle.y),
    )
}

/// Guards middle-click replay: the press is withheld while it might become an autoscroll, then both
/// press and release are delivered at the pointer's current position with zero scroll and no
/// leftover hold.
#[test]
fn a_middle_click_reaches_the_program_where_it_was_made() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("reader", 1));
    let window = probe.create_window(&mut session, "Reader", (800, 600), None);
    let id = session.window_id("Reader");
    session.move_pointer(middle(session.client_rectangle(id)));
    probe.forget_events(&mut session);

    session.middle_button(true);
    session.roundtrip(&mut probe);
    assert_eq!(
        buttons(&probe),
        Vec::new(),
        "a press that may yet become a scroll reached the program"
    );
    assert_eq!(
        hold(&session),
        Some(id),
        "a middle press over a window holds the pointer for it"
    );
    // A hand is never perfectly still, and a click is a click all the same.
    session.move_pointer_by(5.0, -4.0);
    session.middle_button(false);
    session.roundtrip(&mut probe);
    assert_eq!(
        buttons(&probe),
        vec![(MIDDLE_BUTTON, true), (MIDDLE_BUTTON, false)],
        "the middle click did not reach the program it was made over"
    );
    assert_eq!(hold(&session), None, "a middle click left the pointer held");
    assert_eq!(
        position_at_first_button(&probe, window),
        Some(real_pointer_in(&session, id)),
        "the click did not land where the pointer stands"
    );
    scroll_for(&mut session, &mut probe, Duration::from_millis(200));
    assert_eq!(probe.scrolled(), (0.0, 0.0), "a middle click scrolled");

    // A second click is a second click, not the end of a scroll.
    probe.forget_events(&mut session);
    session.middle_button(true);
    session.middle_button(false);
    session.roundtrip(&mut probe);
    assert_eq!(
        buttons(&probe),
        vec![(MIDDLE_BUTTON, true), (MIDDLE_BUTTON, false)]
    );
}

/// The broker hands back only a click a hand made and it kept: a desktop
/// naming one it never kept, or one it already handed back, gets nothing
/// delivered.
#[test]
fn the_broker_hands_back_only_a_click_it_kept() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("reader", 1));
    probe.create_window(&mut session, "Reader", (600, 400), None);
    let id = session.window_id("Reader");
    session.move_pointer(middle(session.client_rectangle(id)));
    probe.forget_events(&mut session);

    session
        .runtime
        .wayland
        .return_pointer_click(id, MIDDLE_BUTTON);
    session.roundtrip(&mut probe);
    assert_eq!(
        buttons(&probe),
        Vec::new(),
        "the broker delivered a click nobody made"
    );

    session.middle_button(true);
    session.middle_button(false);
    session.roundtrip(&mut probe);
    assert_eq!(
        buttons(&probe).len(),
        2,
        "the kept click was not handed back"
    );
    session
        .runtime
        .wayland
        .return_pointer_click(id, MIDDLE_BUTTON);
    session.roundtrip(&mut probe);
    assert_eq!(
        buttons(&probe).len(),
        2,
        "the broker handed the same click back twice"
    );
}

/// Guards held middle-button autoscroll: withholds button/motion events (no paste), sends
/// continuous pixel steps outside the dead zone (down/right positive, speed-scaled), and restores
/// real pointer position on release with no click.
#[test]
fn a_held_middle_button_scrolls_the_window_towards_the_pointer() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("reader", 1));
    let window = probe.create_window(&mut session, "Reader", (800, 600), None);
    let id = session.window_id("Reader");
    let anchor = middle(session.client_rectangle(id));
    session.move_pointer(anchor);
    probe.forget_events(&mut session);

    session.middle_button(true);
    session.roundtrip(&mut probe);
    assert_eq!(
        hold(&session),
        Some(id),
        "a middle press over a window holds the pointer for it"
    );

    // Inside the dead zone nothing scrolls, however long the hand rests there.
    session.move_pointer_by(6.0, -6.0);
    scroll_for(&mut session, &mut probe, Duration::from_millis(200));
    assert_eq!(
        probe.scrolled(),
        (0.0, 0.0),
        "the window scrolled with the pointer resting on its anchor"
    );

    session.move_pointer_by(-6.0, 156.0);
    scroll_for(&mut session, &mut probe, Duration::from_millis(200));
    assert_eq!(
        positions(&probe, window),
        Vec::new(),
        "the program was told the pointer moved while the desktop held it still"
    );
    let (sideways, down) = probe.scrolled();
    assert_eq!(
        sideways, 0.0,
        "a pointer straight below the anchor scrolled sideways"
    );
    // 138 px past 12 px dead zone scrolls at 138*6 + 138^2/40 = 1304.1 px/s; lower bound allows one
    // initial tick lag.
    assert!(
        (200.0..=262.0).contains(&down),
        "150 pixels below the anchor scrolled {down} pixels down in a fifth of a second"
    );
    assert!(
        probe
            .state
            .events
            .contains(&ProbeEvent::ScrollSource { continuous: true }),
        "the scroll did not arrive as a continuous one: {:?}",
        probe.state.events
    );
    assert!(
        !probe
            .state
            .events
            .contains(&ProbeEvent::ScrollSource { continuous: false }),
        "the scroll arrived as something other than a continuous one"
    );

    // Further away is faster, and up and to the left is negative. The
    // pointer stays inside the window, so letting go below can say where.
    probe.forget_events(&mut session);
    session.move_pointer_by(-300.0, -400.0);
    scroll_for(&mut session, &mut probe, Duration::from_millis(200));
    let (left, up) = probe.scrolled();
    assert!(
        left < 0.0 && up < 0.0,
        "a pointer above and left of the anchor scrolled ({left}, {up})"
    );
    assert!(
        -up > down,
        "250 pixels above the anchor scrolled no faster than 150 below: {up} against {down}"
    );

    probe.forget_events(&mut session);
    session.middle_button(false);
    session.roundtrip(&mut probe);
    assert_eq!(
        buttons(&probe),
        Vec::new(),
        "letting go of a scroll handed the program a click"
    );
    assert_eq!(
        hold(&session),
        None,
        "letting go of a scroll left the pointer held"
    );
    assert_eq!(
        positions(&probe, window).last().copied(),
        Some(real_pointer_in(&session, id)),
        "letting go did not tell the program where the pointer really stands"
    );
    scroll_for(&mut session, &mut probe, Duration::from_millis(200));
    assert_eq!(
        probe.scrolled(),
        (0.0, 0.0),
        "the window went on scrolling after the button came up"
    );

    session.button(true);
    session.button(false);
    session.roundtrip(&mut probe);
    assert_eq!(buttons(&probe), vec![(0x110, true), (0x110, false)]);
}

/// Guards that pressing another button while middle is held ends autoscroll and delivers neither
/// the other click (swallowed by the hold) nor the middle click.
#[test]
fn a_click_during_a_held_middle_button_reaches_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("reader", 1));
    probe.create_window(&mut session, "Reader", (600, 400), None);
    let id = session.window_id("Reader");
    session.move_pointer(middle(session.client_rectangle(id)));
    probe.forget_events(&mut session);

    for travel in [0.0, 100.0] {
        session.middle_button(true);
        session.move_pointer_by(0.0, travel);
        session.button(true);
        assert_eq!(
            hold(&session),
            None,
            "the other press left the pointer held"
        );
        session.button(false);
        session.middle_button(false);
        session.move_pointer_by(0.0, -travel);
        session.roundtrip(&mut probe);
        assert_eq!(
            buttons(&probe),
            Vec::new(),
            "a click during a middle press {travel} pixels long reached the program"
        );
    }
}

/// Guards middle-drag autoscroll: scrolls until release (swallowing the release), and dragging
/// outside the window preserves pointer focus until release, when pointer-leave is sent.
#[test]
fn a_middle_drag_scrolls_until_the_button_comes_up() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("reader", 1));
    let window = probe.create_window(&mut session, "Reader", (600, 400), None);
    let id = session.window_id("Reader");
    session.move_pointer(middle(session.client_rectangle(id)));
    probe.forget_events(&mut session);

    session.middle_button(true);
    session.move_pointer_by(100.0, 0.0);
    scroll_for(&mut session, &mut probe, Duration::from_millis(100));
    let (right, _) = probe.scrolled();
    assert!(
        right > 0.0,
        "dragging right with the middle button held scrolled {right}"
    );

    // Below the window, and further: still the window's scroll.
    session.move_pointer_by(0.0, 300.0);
    scroll_for(&mut session, &mut probe, Duration::from_millis(100));
    let left_window = |probe: &Probe| {
        probe
            .state
            .events
            .contains(&ProbeEvent::PointerLeave { window })
    };
    assert!(
        !left_window(&probe),
        "the program was told the pointer left while the drag still held it"
    );
    let (_, down) = probe.scrolled();
    assert!(down > 0.0, "a drag below the window scrolled {down}");

    session.middle_button(false);
    session.roundtrip(&mut probe);
    assert_eq!(
        hold(&session),
        None,
        "letting go of a drag left the pointer held"
    );
    assert!(
        left_window(&probe),
        "letting go outside the window did not tell the program the pointer left"
    );
    probe.forget_events(&mut session);
    scroll_for(&mut session, &mut probe, Duration::from_millis(100));
    assert_eq!(
        probe.scrolled(),
        (0.0, 0.0),
        "the window went on scrolling after the drag was let go"
    );
    assert_eq!(buttons(&probe), Vec::new());
}

/// Escape ends a scroll the way letting go does, and the program being
/// scrolled never hears the key: it never saw the scroll begin. The button
/// coming up afterwards is no click either.
#[test]
fn escape_ends_a_middle_button_scroll() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("reader", 1));
    let window = probe.create_window(&mut session, "Reader", (600, 400), None);
    let id = session.window_id("Reader");
    let anchor = middle(session.client_rectangle(id));
    session.click(anchor);
    session.roundtrip(&mut probe);
    assert!(
        probe
            .state
            .events
            .contains(&ProbeEvent::KeyboardEnter { window }),
        "the program a click focused does not hold the keyboard"
    );
    session.middle_button(true);
    session.move_pointer_by(0.0, 100.0);
    assert_eq!(
        hold(&session),
        Some(id),
        "Escape must end an actual held scroll"
    );
    probe.forget_events(&mut session);

    session.tap(1);
    session.roundtrip(&mut probe);
    assert_eq!(hold(&session), None, "Escape left the pointer held");
    assert!(
        !probe
            .keys()
            .iter()
            .any(|(key, pressed)| *key == 1 && *pressed),
        "the program heard the Escape that ended the scroll"
    );
    session.middle_button(false);
    session.roundtrip(&mut probe);
    assert_eq!(
        buttons(&probe),
        Vec::new(),
        "the button coming up after Escape handed the program a click"
    );
    probe.forget_events(&mut session);
    scroll_for(&mut session, &mut probe, Duration::from_millis(100));
    assert_eq!(probe.scrolled(), (0.0, 0.0));
}

/// The bar and the empty desktop are this desktop's own, and a middle click
/// on them starts nothing: only a program's window is scrolled.
#[test]
fn a_middle_click_beside_every_window_scrolls_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut probe = session.connect_as(ProbeIdentity::new("reader", 1));
    probe.create_window(&mut session, "Reader", (300, 200), None);
    let rectangle = session.client_rectangle(session.window_id("Reader"));
    session.move_pointer(crate::model::Point {
        x: f64::from(rectangle.x + rectangle.width) + 150.0,
        y: f64::from(rectangle.y) + 20.0,
    });
    session.middle_button(true);
    session.middle_button(false);
    assert_eq!(
        hold(&session),
        None,
        "a middle click on bare desktop held the pointer"
    );
}
