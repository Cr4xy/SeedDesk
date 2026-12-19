//! Which of two X11 windows of one server a press reaches, end to end on a
//! headless session.
//!
//! An application that opens a second X11 window — a shop program and the
//! game it starts, a launcher and the program it launched — puts both
//! windows on the one X server the desktop gave that application. The
//! desktop decides which of them the pointer is over from its own stacking
//! order; their server decides which of them a press belongs to from its
//! own. Both answers have to agree, and only a desktop that restates its
//! order to that server makes them.
//!
//! This is what the desktop VM layer's `x11-stacking` case proved with two
//! `xev` programs on the terminal's X server, read here from what each
//! program was sent and from the server's own stacking order rather than
//! from the programs' logs; the case is retired.

use super::launches::StandIn;
use super::x_probe::*;
use super::*;

const X_PRIMARY_BUTTON: u8 = 1;

/// A press has to land well inside what it aims at, so a region narrower
/// than this in either direction is not one to aim at.
const SMALLEST_PRESSABLE_EDGE: i32 = 24;

fn presses(events: &[XEvent], window: u32) -> usize {
    events
        .iter()
        .filter(|event| {
            matches!(event, XEvent::ButtonPress { window: pressed, button, .. }
                if *pressed == window && *button == X_PRIMARY_BUTTON)
        })
        .count()
}

/// Returns exposed margins of behind around front, ordering left/right/bottom before the top strip
/// occupied by the desktop title bar.
fn exposed_regions(behind: Rect, front: Rect) -> Vec<(i32, i32, i32, i32)> {
    let (left, top, right, bottom) = (
        behind.x,
        behind.y,
        behind.x + behind.width,
        behind.y + behind.height,
    );
    vec![
        (left, top, front.x.min(right), bottom),
        ((front.x + front.width).max(left), top, right, bottom),
        (left, (front.y + front.height).max(top), right, bottom),
        (left, top, right, front.y.min(bottom)),
    ]
}

fn point(region: (i32, i32, i32, i32)) -> crate::model::Point {
    crate::model::Point {
        x: f64::from(region.0 + region.2) / 2.0,
        y: f64::from(region.1 + region.3) / 2.0,
    }
}

/// Raising an X window on the desktop must update the X server's stacking order so overlapping
/// clicks reach the frontmost desktop window rather than the last-mapped X window.
#[test]
fn a_press_where_two_x_windows_stand_reaches_the_one_the_desktop_shows_in_front() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1600, 1000)])
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, _terminal, display) = session.open_terminal();

    let mut behind_program = session.x_connect(display);
    let behind = behind_program.create_window(
        &mut session,
        "Stacking behind",
        (900, 600),
        InputModel::Passive,
    );
    let mut front_program = session.x_connect(display);
    let front = front_program.create_window(
        &mut session,
        "Stacking front",
        (320, 220),
        InputModel::Passive,
    );
    let behind_id = session.window_id("Stacking behind");
    let front_id = session.window_id("Stacking front");
    assert!(
        session.in_front(front_id),
        "the window opened last is not the one the desktop shows in front"
    );
    assert_eq!(
        behind_program.stacking(&mut session, &[behind, front]),
        [behind, front],
        "the server does not stack the window opened last on top"
    );

    let behind_rectangle = session.client_rectangle(behind_id);
    let front_rectangle = session.client_rectangle(front_id);
    let shared = (
        behind_rectangle.x.max(front_rectangle.x),
        behind_rectangle.y.max(front_rectangle.y),
        (behind_rectangle.x + behind_rectangle.width)
            .min(front_rectangle.x + front_rectangle.width),
        (behind_rectangle.y + behind_rectangle.height)
            .min(front_rectangle.y + front_rectangle.height),
    );
    assert!(
        shared.0 < shared.2 && shared.1 < shared.3,
        "the two X windows do not overlap: {behind_rectangle:?} and {front_rectangle:?}"
    );
    let exposed = exposed_regions(behind_rectangle, front_rectangle)
        .into_iter()
        .find(|region| {
            region.2 - region.0 >= SMALLEST_PRESSABLE_EDGE
                && region.3 - region.1 >= SMALLEST_PRESSABLE_EDGE
        })
        .unwrap_or_else(|| {
            panic!("the window in front covers the whole window behind it: {behind_rectangle:?} and {front_rectangle:?}")
        });

    session.click(point(exposed));
    session.x_wait(
        &mut behind_program,
        "the press on the margin to reach the window behind",
        |_, program| presses(&program.events, behind) == 1,
    );
    assert!(
        session.in_front(behind_id),
        "pressing the window behind did not bring it to the front"
    );
    assert_eq!(
        behind_program.stacking(&mut session, &[behind, front]),
        [front, behind],
        "the desktop did not restate its order to the windows' server"
    );

    front_program.sync(&mut session);
    let before = (
        presses(&behind_program.events, behind),
        presses(&front_program.events, front),
    );
    session.click(point(shared));
    let mut after = before;
    session.x_wait(
        &mut behind_program,
        "the press where both windows stand to reach one of them",
        |session, program| {
            front_program.sync(session);
            after = (
                presses(&program.events, behind),
                presses(&front_program.events, front),
            );
            after != before
        },
    );
    assert_eq!(
        (after.0 - before.0, after.1 - before.1),
        (1, 0),
        "the press where both windows stand reached the raised window and the window it stands \
         over this many times each: the server's own order must name the window the desktop \
         draws in front"
    );
}

/// Step one turn at a time without settle(), checking the exact turn that shows the window.
#[test]
fn a_new_x_window_is_stated_in_front_by_the_answer_that_shows_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1600, 1000)])
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, _terminal, display) = session.open_terminal();
    let mut behind_program = session.x_connect(display);
    let behind = behind_program.create_window(
        &mut session,
        "Stated behind",
        (900, 600),
        InputModel::Passive,
    );
    let mut front_program = session.x_connect(display);
    let front = front_program.map_window(
        &mut session,
        "Stated front",
        (320, 220),
        InputModel::Passive,
    );
    session.turn_until("the desktop to show the new X window", |session| {
        placed(session, "Stated front")
    });
    let stated = session
        .runtime
        .wayland
        .xwayland
        .iter()
        .find(|server| server.display_number == display)
        .expect("the terminal's X server")
        .stacking
        .clone();
    assert_eq!(
        stated,
        [front, behind],
        "the answer that showed the new window told its server this order, front to back"
    );
    assert!(
        session.in_front(session.window_id("Stated front")),
        "the window opened last is not the one the desktop shows in front"
    );
}

/// Guards against a race where X11 confirms DestroyWindow before telling the broker, which caused a
/// fitted game to miss the first click after an adjacent window closed.
#[test]
fn a_destroyed_x_window_is_gone_from_the_desktop_once_destroy_returns() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1600, 1000)])
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, _terminal, display) = session.open_terminal();
    let mut program = session.x_connect(display);
    let window = program.create_window(&mut session, "Going away", (300, 200), InputModel::Passive);
    let id = session.window_id("Going away");
    program.destroy(&mut session, window);
    assert!(
        !session
            .runtime
            .wayland
            .windows
            .iter()
            .any(|record| record.id == id && record.mapped && record.shell.alive()),
        "the destroyed window still stands on the desktop"
    );
}
