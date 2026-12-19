//! An X11 window's content fills its frame, whatever window gravity its
//! program chose, end to end on a headless session.
//!
//! The window manager puts every managed X window into a frame of its own and
//! moves and resizes that frame. An X server moves a child whose parent is
//! resized by the child's window gravity: one of static gravity, as
//! LibreOffice gives its windows, keeps its place on the screen, so inside a
//! frame moved and resized in one request it slides out by as much as the
//! frame moved, and the desktop shows the empty frame. The window manager has
//! to put it back.
//!
//! Every position here is read out of the pinned Xwayland the broker gives
//! the terminal's launch.

use super::launches::StandIn;
use super::x_probe::*;
use super::*;
use smithay::reexports::x11rb::protocol::xproto::{Gravity, Window};

const TITLE: &str = "Gravity";

struct Program {
    session: HeadlessSession,
    x: XProbe,
    window: Window,
    gravity: Gravity,
}

impl Program {
    /// Opens a window as tall as the display, which the desktop has to both
    /// move and shrink to place it. It is narrower, as one covering the
    /// display would count as maximized already.
    fn open(gravity: Gravity) -> Self {
        let mut session = HeadlessSession::start_with(
            HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1600, 1000)])
                .x_servers()
                .application(StandIn::seedterm()),
        );
        let (_launch, _terminal, display) = session.open_terminal();
        let mut x = session.x_connect(display);
        let window = x.create_window_with_gravity(&mut session, TITLE, (700, 1000), gravity);
        let mut program = Self {
            session,
            x,
            window,
            gravity,
        };
        let opened = program.placed_since(0, "opened");
        assert!(
            (opened.x, opened.y) != (0, 0) && (opened.width, opened.height) != (700, 1000),
            "the desktop did not move and resize the opened window: {opened:?}"
        );
        program
    }

    fn client_rectangle(&self) -> Rect {
        self.session.client_rectangle(self.session.window_id(TITLE))
    }

    /// Waits until the program was told where the desktop placed its window,
    /// and checks that its content stands there. The window manager tells it
    /// after both the frame and the window were configured, so nothing read
    /// afterwards is halfway through a placement.
    fn placed_since(&mut self, mark: usize, what: &str) -> Rect {
        let Self {
            session,
            x,
            window,
            gravity,
        } = self;
        let (window, gravity) = (*window, *gravity);
        let on_screen = |session: &HeadlessSession| {
            let client = session.client_rectangle(session.window_id(TITLE));
            let size = |length: i32| u32::try_from(length).expect("a positive size");
            (client.x, client.y, size(client.width), size(client.height))
        };
        session.x_wait(
            x,
            "the program to be told where its window stands",
            |session, x| {
                x.configures[mark..].last()
                    == Some(&XConfigure {
                        window,
                        by_manager: true,
                        rectangle: on_screen(session),
                    })
            },
        );
        let expected = on_screen(session);
        let (content, frame) = x.in_frame(session, window);
        assert_eq!(
            frame, expected,
            "{what} with gravity {gravity:?}, the frame is not where the desktop placed the window"
        );
        assert_eq!(
            content,
            (0, 0, expected.2, expected.3),
            "{what} with gravity {gravity:?}, the content does not fill its frame"
        );
        for told in &x.configures[mark..] {
            assert!(
                told.by_manager || (told.rectangle.0, told.rectangle.1) == (0, 0),
                "{what} with gravity {gravity:?}, the program was told its window left its \
                 frame's corner: {:?}",
                &x.configures[mark..]
            );
        }
        self.client_rectangle()
    }

    /// Presses Super with `arrow`, which has to move and resize the window.
    fn arrange(&mut self, arrow: u32, what: &str) -> Rect {
        let before = self.client_rectangle();
        let mark = self.x.configures.len();
        self.session.chord(&[keys::LEFT_META], arrow);
        let after = self.placed_since(mark, what);
        assert!(
            (after.x, after.y) != (before.x, before.y)
                && (after.width, after.height) != (before.width, before.height),
            "{what} did not both move and resize the window: {before:?} to {after:?}"
        );
        after
    }

    fn maximize_and_restore(&mut self) {
        let floating = self.client_rectangle();
        self.arrange(keys::UP, "maximized");
        let restored = self.arrange(keys::DOWN, "restored");
        assert_eq!(restored, floating, "the window was not restored");
    }
}

fn content_stays_in_its_frame(gravity: Gravity) {
    let mut program = Program::open(gravity);
    program.maximize_and_restore();
    program.arrange(keys::RIGHT, "moved and resized together");

    // The program asks for a place and size of its own.
    let mark = program.x.configures.len();
    program
        .x
        .move_and_resize(&mut program.session, program.window, (40, 60), (500, 300));
    program.placed_since(mark, "asked to stand elsewhere");

    // Hidden by its program it loses its frame, and shown again it gets
    // another.
    let frame = program.x.window_frame(&mut program.session, program.window);
    program.x.unmap(&mut program.session, program.window);
    program
        .session
        .wait_for("the hidden window to leave the desktop", |session| {
            !placed(session, TITLE)
        });
    let mark = program.x.configures.len();
    program.x.map(&mut program.session, program.window);
    program
        .session
        .wait_for("the window to be back on the desktop", |session| {
            placed(session, TITLE)
        });
    program.placed_since(mark, "shown again");
    assert_ne!(
        program.x.window_frame(&mut program.session, program.window),
        frame,
        "the window shown again kept its old frame"
    );
}

#[test]
fn an_x_window_of_static_gravity_fills_its_frame_wherever_it_is_placed() {
    seeddesk_test_seal::seal_test!();
    content_stays_in_its_frame(Gravity::STATIC);
}

#[test]
fn an_x_window_of_ordinary_gravity_fills_its_frame_wherever_it_is_placed() {
    seeddesk_test_seal::seal_test!();
    content_stays_in_its_frame(Gravity::NORTH_WEST);
}

/// A server moves a child of any gravity but the upper left one when its
/// parent is resized, not only one of static gravity.
#[test]
fn an_x_window_of_lower_right_gravity_fills_its_frame_wherever_it_is_placed() {
    seeddesk_test_seal::seal_test!();
    content_stays_in_its_frame(Gravity::SOUTH_EAST);
}

#[test]
fn an_x_window_that_turns_static_after_it_was_shown_still_fills_its_frame() {
    seeddesk_test_seal::seal_test!();
    let mut program = Program::open(Gravity::NORTH_WEST);
    program
        .x
        .set_gravity(&mut program.session, program.window, Gravity::STATIC);
    program.gravity = Gravity::STATIC;
    program.maximize_and_restore();
}
