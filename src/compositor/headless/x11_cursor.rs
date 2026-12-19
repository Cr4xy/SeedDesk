//! What an X11 program asks the pointer to look like, end to end on a
//! headless session.
//!
//! An X11 toolkit names its cursors through XFixes — a hand over a link, a
//! beam over text — while upstream Xwayland hands a compositor only a
//! cursor's pixels. SeedDesk's pinned X server translates a standard name
//! into the Wayland cursor-shape protocol (`scripts/xwayland-cursor-shapes.patch`),
//! so the desktop draws its own hand; a cursor no name describes still
//! reaches the desktop as the surface of pixels it is, through the ordinary
//! `wl_pointer.set_cursor` path, and is presented at its hotspot.
//!
//! This is what the full VM layer's `protocols` case proved with a Python
//! Xlib program on the terminal's X server, reading the hand and the green
//! square off scanout. Here the program is an X program of the test's own on
//! the server the broker gave the terminal's launch, and the answer is read
//! where the broker keeps it: the cursor the generation was asked to draw,
//! and the client surface it presents instead.

use super::launches::StandIn;
use super::probe::*;
use super::x_probe::*;
use super::*;

const GREEN: u32 = 0x00_ff00;
const BLUE: u32 = 0x00_00ff;
/// Both cursors are sixteen pixels square, their hotspot in the middle.
const HOTSPOT: i32 = 7;

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .x_servers()
            .application(StandIn::seedterm()),
    )
}

fn cursor(session: &HeadlessSession) -> Vec<CursorSpan> {
    session.runtime.wayland.desktop_appearance.cursor.clone()
}

fn drawn_surface(session: &HeadlessSession) -> Option<(Rect, Option<u32>)> {
    let snapshot = session
        .runtime
        .wayland
        .visible_client_cursor_surface_snapshot()?;
    Some((snapshot.rectangle, surface_colour(&snapshot.surface)))
}

#[test]
fn an_x_programs_named_cursor_is_drawn_by_the_desktop_and_an_unnamed_one_as_its_own_pixels() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_launch, _terminal, display) = session.open_terminal();
    let mut program = session.x_connect(display);
    let window = program.create_window(
        &mut session,
        "X cursor probe",
        (360, 260),
        InputModel::Passive,
    );
    let id = session.window_id("X cursor probe");
    program.await_placed_on_server(&mut session, window, id);
    let client = session.client_rectangle(id);
    let resting_point = middle(client);
    session.move_pointer(resting_point);
    program.sync(&mut session);
    session.settle();
    // The X server shows a window's cursor only once it places the pointer
    // in that window, which it learns from the desktop in its own time: a
    // cursor defined before then is shown at no later moment, because the
    // pointer does not move again.
    session.x_wait(
        &mut program,
        "the X server to place the pointer in the window",
        |session, program| program.pointer_inside(session, window),
    );
    let resting = cursor(&session);
    assert_ne!(
        session.runtime.wayland.pointer_cursor,
        PointerCursor::Pointer,
        "the pointer was a hand before the X program asked for one"
    );
    assert!(
        drawn_surface(&session).is_none_or(|(_, colour)| colour != Some(GREEN)),
        "the pointer was the program's own green square before it made one"
    );

    // The hand, named the way Xcursor names a themed cursor it loaded. Its
    // own pixels are blue, which is what the desktop must not draw.
    program.define_cursor(&mut session, window, BLUE, Some("hand2"));
    session.wait_for("the named hand to reach the desktop", |session| {
        session.runtime.wayland.pointer_cursor == PointerCursor::Pointer
    });
    assert_ne!(
        cursor(&session),
        resting,
        "the desktop kept drawing the cursor the pointer had before the X program named the hand"
    );
    assert!(
        drawn_surface(&session).is_none(),
        "the desktop drew the X program's own pixels for a cursor it named"
    );

    program.define_cursor(&mut session, window, GREEN, None);
    session.wait_for(
        "the unnamed cursor's pixels to reach the desktop",
        |session| drawn_surface(session).is_some_and(|(_, colour)| colour == Some(GREEN)),
    );
    assert_eq!(
        session.runtime.wayland.pointer_cursor,
        PointerCursor::ClientSurface
    );
    let (rectangle, _) = drawn_surface(&session).expect("the program's cursor is drawn");
    // The pointer is on a whole pixel, and the square stands around it at
    // exactly its hotspot.
    let pointer = session.runtime.wayland.physical_pointer.position();
    #[allow(clippy::cast_possible_truncation)]
    let (x, y) = (pointer.x as i32, pointer.y as i32);
    assert_eq!(
        rectangle,
        Rect {
            x: x - HOTSPOT,
            y: y - HOTSPOT,
            width: 16,
            height: 16,
        },
        "the X program's own cursor is not drawn around the pixel the pointer is on"
    );
}
