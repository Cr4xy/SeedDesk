//! A game that draws one picture of a fixed size, given a whole screen.
//!
//! Noita, run by Steam through Proton, states its resolution as both of its
//! window's size bounds and draws that picture into a child window at its
//! main window's top-left corner; a window made larger than the picture shows
//! the picture in a corner and black padding around it. The desktop names
//! that program, gives its main window the screen once, and declares a
//! content fit: the broker shows the picture scaled proportionally into the
//! window over black, and maps the pointer back through the same factor.
//!
//! The pixels here are production GLES composition through the software
//! renderer, read back and compared with the window capture of the same
//! window; the X server is the pinned build the broker gives a launch, at a
//! device scale of two, with a program of the test's own shaped like the game.

use super::probe::*;
use super::x_probe::*;
use super::*;
use crate::desktop_protocol::{ContentScaling, WindowContentFit};

/// The class Steam gives every window of Noita's X server, which a Wayland
/// stand-in declares as its application identity.
const GAME_CLASS: &str = "steam_app_881100";
const GAME_TITLE: &str = "Noita - Build headless";

const RED: [u8; 4] = [183, 31, 49, 255];
const GREEN: [u8; 4] = [23, 179, 61, 255];
const BLUE: [u8; 4] = [41, 79, 211, 255];
const YELLOW: [u8; 4] = [221, 197, 37, 255];
/// What the game pads its window with beyond its picture, made a colour no
/// picture or bar has so that any of it reaching the screen is seen.
const MAGENTA: [u8; 4] = [229, 23, 211, 255];
const BLACK: [u8; 4] = [0, 0, 0, 255];

fn record(session: &HeadlessSession, window: u64) -> &WindowRecord {
    session.window_record(window)
}

fn fitted_on_screen(session: &HeadlessSession, window: u64) -> Option<WindowContentFit> {
    let record = record(session, window);
    (record.presentation.fullscreen && record.content_picture().is_some())
        .then_some(record.presentation.content_fit)
        .flatten()
}

mod pixels {
    use super::*;

    const OUTPUT: &str = "Virtual-1";
    /// The game's buffer, larger than its picture: what a window made larger
    /// than the picture holds.
    const BUFFER: (i32, i32) = (200, 150);
    /// The picture the game states as both of its size bounds.
    const PICTURE: (i32, i32) = (160, 90);
    /// Hidden cursors render 1 lowest-alpha device pixel at the hotspot, excluded from pixel
    /// comparisons.
    const HIDDEN_HOTSPOT: (usize, usize) = (400, 300);

    /// The picture in four quadrants of their own colour, at the buffer's
    /// top-left corner, and padding everywhere else.
    fn game_frame() -> Vec<u8> {
        let (width, height) = BUFFER;
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let colour = if x >= PICTURE.0 || y >= PICTURE.1 {
                    MAGENTA
                } else {
                    match (x < PICTURE.0 / 2, y < PICTURE.1 / 2) {
                        (true, true) => RED,
                        (false, true) => GREEN,
                        (true, false) => BLUE,
                        (false, false) => YELLOW,
                    }
                };
                pixels.extend_from_slice(&colour);
            }
        }
        pixels
    }

    fn start() -> (HeadlessSession, Probe, usize, u64, Probe, usize) {
        let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
        let mut game = session.connect();
        let window =
            game.create_fixed_picture_window(&mut session, GAME_TITLE, GAME_CLASS, BUFFER, PICTURE);
        game.draw_rgba(&mut session, window, &game_frame());
        let id = session.window_id(GAME_TITLE);
        session.settle();
        let game_record = record(&session, id);
        assert!(
            game_record.presentation.content_fit.is_some(),
            "the generation declared no fit for the game: limits {:?}, identity {:?}",
            game_record.shell.size_limits(),
            game_record.shell.client_app_id()
        );
        session.click(middle(session.client_rectangle(id)));
        session.wait_for("the game to take its screen", |session| {
            fitted_on_screen(session, id).is_some()
        });
        // A window standing behind the game, so that a press the game's black
        // bars swallow could be seen reaching somewhere it must not. It opens
        // while the game holds the keyboard, so it waits behind the game.
        let mut behind = session.connect();
        let behind_window = behind.create_window_saying_nothing(&mut session, "Behind", (700, 500));
        session.settle();
        assert!(
            session.in_front(id),
            "a window that opened while the game held the keyboard covered the game"
        );
        (session, game, window, id, behind, behind_window)
    }

    /// Verifies quadrant placement, black letterbox bars, zero padding leak, and capture parity; an
    /// isolated session has no camera warning overlay atop the game.
    #[test]
    fn a_fitted_picture_fills_its_screen_proportionally_over_black_and_captures_as_shown() {
        seeddesk_test_seal::seal_test!();
        let (mut session, mut game, window, id, _behind, _) = start();
        assert_eq!(
            fitted_on_screen(&session, id),
            Some(WindowContentFit {
                client: None,
                source: Rect {
                    x: 0,
                    y: 0,
                    width: PICTURE.0,
                    height: PICTURE.1,
                },
                scaling: ContentScaling::Pixelated,
            })
        );
        let layout = session.layout();
        assert_eq!(record(&session, id).rectangle, layout[0]);
        assert_eq!(
            game.buffer_size(window),
            BUFFER,
            "the game was told a size instead of keeping its own"
        );
        // The picture is 160 by 90, so on an 800 by 600 screen it is shown
        // five times over: 800 by 450, from row 75 to row 525.
        session.move_pointer(point(400.0, 300.0));
        session.roundtrip(&mut game);
        let serial = game
            .enter_serial(window)
            .expect("the pointer entered the game");
        game.hide_cursor(&mut session, serial);
        let frame = session.render_output(OUTPUT);
        for (x, y, expected) in [
            (100, 150, RED),
            (700, 150, GREEN),
            (100, 450, BLUE),
            (700, 450, YELLOW),
            (2, 77, RED),
            (797, 522, YELLOW),
            (400, 2, BLACK),
            (400, 74, BLACK),
            (400, 526, BLACK),
            (2, 597, BLACK),
        ] {
            assert_eq!(
                frame.pixel(x, y),
                expected,
                "the screen at {x},{y} is not where the fitted picture or its bars belong"
            );
        }
        assert!(
            frame
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel != MAGENTA),
            "the game's padding was shown instead of cut away"
        );

        let region = session.client_rectangle(id);
        let (width, height, captured) = session
            .runtime
            .window_capture_pixels(id, region)
            .expect("capture the fitted window");
        assert_eq!((width, height), (800, 600));
        assert_eq!(captured.len(), 800 * 600 * 4);
        let incorrect_capture =
            captured
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .find(|(index, pixel)| {
                    let (x, y) = (index % 800, index / 800);
                    let expected = if !(75..525).contains(&y) {
                        BLACK
                    } else {
                        match (x < 400, y < 300) {
                            (true, true) => RED,
                            (false, true) => GREEN,
                            (true, false) => BLUE,
                            (false, false) => YELLOW,
                        }
                    };
                    **pixel != expected
                });
        assert!(
            incorrect_capture.is_none(),
            "every captured pixel must be the fitted picture or a black bar, \
             first wrong pixel {incorrect_capture:?}"
        );
        let differing = captured
            .as_chunks::<4>()
            .0
            .iter()
            .zip(frame.pixels.as_chunks::<4>().0)
            .enumerate()
            // Capture uses a separate render pass through the same non-blending filter so ordinary
            // pixels match identically; only the screen draws the hidden cursor's hotspot pixel.
            .filter(|(index, (captured, shown))| {
                let (x, y) = (index % 800, index / 800);
                (x, y) != HIDDEN_HOTSPOT && captured[..3] != shown[..3]
            })
            .map(|(index, (captured, shown))| {
                (index % 800, index / 800, captured.to_vec(), shown.to_vec())
            })
            .collect::<Vec<_>>();
        assert!(
            differing.is_empty(),
            "the window's capture is not the picture the screen shows at {} pixels, first {:?}",
            differing.len(),
            differing.first()
        );
    }

    /// Matches Windows nearest-neighbor scaling: every covered screen pixel equals its picture
    /// pixel with no blending across quadrant seams or with padding past the picture edge.
    #[test]
    fn a_pixelated_picture_shows_each_of_its_own_pixels_as_a_solid_block() {
        seeddesk_test_seal::seal_test!();
        let (mut session, mut game, window, _id, _behind, _) = start();
        session.move_pointer(point(400.0, 300.0));
        session.roundtrip(&mut game);
        let serial = game
            .enter_serial(window)
            .expect("the pointer entered the game");
        game.hide_cursor(&mut session, serial);
        let frame = session.render_output(OUTPUT);
        let picture = game_frame();
        // Five screen pixels to one of the picture's, from row 75 down, but
        // for the hidden cursor's one pixel on the hotspot.
        let blended = (75..525_u32)
            .flat_map(|y| (0..800_u32).map(move |x| (x, y)))
            .filter(|&(x, y)| (x as usize, y as usize) != HIDDEN_HOTSPOT)
            .filter(|&(x, y)| {
                let (column, row) = (x / 5, (y - 75) / 5);
                let at = ((row * BUFFER.0 as u32 + column) * 4) as usize;
                frame.pixel(x, y)[..] != picture[at..at + 4]
            })
            .collect::<Vec<_>>();
        assert!(
            blended.is_empty(),
            "{} screen pixels are not the picture's pixel beneath them, first at {:?}",
            blended.len(),
            blended.first()
        );
    }

    /// Dragging with a held button (e.g., carrying an item) tracks the shown pointer throughout and
    /// stays grabbed onto the black bars, matching X server drag semantics outside a window.
    #[test]
    fn a_press_held_across_a_fitted_picture_is_heard_where_the_pointer_is_shown() {
        seeddesk_test_seal::seal_test!();
        let (mut session, mut game, window, _id, _behind, _) = start();
        session.move_pointer(point(400.0, 300.0));
        session.roundtrip(&mut game);
        let serial = game.enter_serial(window).unwrap();
        game.forget_events(&mut session);
        game.add_pointers(&mut session, 1);
        assert_eq!(
            game.state.pointer_copies,
            [
                (
                    0,
                    ProbePointerCopyEvent::Enter {
                        serial,
                        x: 80.0,
                        y: 45.0
                    }
                ),
                (0, ProbePointerCopyEvent::Frame),
            ],
            "late binding uses the fitted picture's own pixels"
        );
        session.button(true);
        session.roundtrip(&mut game);
        assert!(game.last_press().is_some(), "the press reached the game");
        for (desktop, surface) in [
            ((500.0, 350.0), (100.0, 55.0)),
            ((5.0, 80.0), (1.0, 1.0)),
            ((795.0, 520.0), (159.0, 89.0)),
            ((400.0, 30.0), (80.0, -9.0)),
            ((250.0, 400.0), (50.0, 65.0)),
        ] {
            session.move_pointer(point(desktop.0, desktop.1));
            session.roundtrip(&mut game);
            assert_eq!(
                game.pointer_at(window),
                Some(surface),
                "the held press carried to {desktop:?} of the screen did not reach the game at \
                 {surface:?}"
            );
        }
        session.button(false);
        session.roundtrip(&mut game);
        assert!(
            game.state
                .events
                .iter()
                .any(|event| matches!(event, ProbeEvent::Button { pressed: false, .. })),
            "the release did not reach the game"
        );
        assert_eq!(
            game.pointer_at(window),
            Some((50.0, 65.0)),
            "the game heard the release somewhere else than where it was made"
        );
    }

    /// Pointer position and relative motion scale into the game's units; black bars belong to the
    /// game window so clicks there reach neither the game nor windows behind it.
    #[test]
    fn the_pointer_reaches_a_fitted_picture_where_it_is_shown_and_its_bars_reach_nothing() {
        seeddesk_test_seal::seal_test!();
        let (mut session, mut game, window, id, mut behind, behind_window) = start();
        for (desktop, surface) in [
            ((400.0, 300.0), (80.0, 45.0)),
            ((0.0, 75.0), (0.0, 0.0)),
            ((10.0, 520.0), (2.0, 89.0)),
            ((795.0, 80.0), (159.0, 1.0)),
        ] {
            session.move_pointer(point(desktop.0, desktop.1));
            session.roundtrip(&mut game);
            assert_eq!(
                game.pointer_at(window),
                Some(surface),
                "the pointer at {desktop:?} of the screen did not reach the game at {surface:?}"
            );
        }

        session.move_pointer(point(400.0, 300.0));
        session.roundtrip(&mut game);
        game.forget_events(&mut session);
        session.move_pointer_by(50.0, -25.0);
        session.roundtrip(&mut game);
        let travel = game
            .state
            .events
            .iter()
            .fold((0.0, 0.0), |sum, event| match event {
                ProbeEvent::Relative {
                    dx_unaccelerated,
                    dy_unaccelerated,
                    ..
                } => (sum.0 + dx_unaccelerated, sum.1 + dy_unaccelerated),
                _ => sum,
            });
        assert_eq!(
            travel,
            (10.0, -5.0),
            "the game heard the hand's motion at the desktop's scale rather than its own"
        );

        game.forget_events(&mut session);
        behind.forget_events(&mut session);
        session.click(point(400.0, 30.0));
        session.click(point(400.0, 570.0));
        session.roundtrip(&mut game);
        session.roundtrip(&mut behind);
        assert!(
            game.state
                .events
                .contains(&ProbeEvent::PointerLeave { window }),
            "the bars are not the game's picture, so the pointer left it"
        );
        assert!(
            game.last_press().is_none() && behind.last_press().is_none(),
            "a press on a fitted picture's black bars reached a program"
        );
        assert_eq!(session.runtime.wayland.focused_window, Some(id));
        session.click(point(400.0, 300.0));
        session.roundtrip(&mut game);
        assert!(game.last_press().is_some());
        let _ = behind_window;
    }
}

mod x11 {
    use super::*;

    /// Two displays at 150 %, so the game's X server is measured in two
    /// device pixels per desktop pixel.
    const SCALE_PERCENT: u32 = 150;
    const DEVICE_SCALE: i32 = 2;
    /// The game's window and the picture inside it, in its server's pixels,
    /// exactly as observed: 1286 by 752 holding a 1280 by 720 child.
    const OUTER: (u16, u16) = (1286, 752);
    const PICTURE: (u16, u16) = (1280, 720);

    fn start() -> HeadlessSession {
        let display = |name: &str, x: i32| {
            serde_json::json!({
                "name": name,
                "enabled": true,
                "x": x,
                "y": 0,
                "mode": { "width": 1920, "height": 1200, "refresh_mhz": 60000 },
                "scale_percent": SCALE_PERCENT,
                "primary": x == 0,
            })
        };
        let store = serde_json::to_vec(&serde_json::json!({
            "schema": 2,
            "displays": [display("Virtual-1", 0), display("Virtual-2", 1280)],
            "generation": { "hidden_bars": [] },
        }))
        .expect("a store document");
        HeadlessSession::start_with(
            HeadlessStart::new(&[
                VirtualDisplay::new("Virtual-1", 1920, 1200),
                VirtualDisplay::new("Virtual-2", 1920, 1200),
            ])
            .store(store)
            .x_servers()
            .application(super::super::launches::StandIn::seedterm()),
        )
    }

    fn presses(
        session: &mut HeadlessSession,
        game: &mut XProbe,
        child: u32,
        at: crate::model::Point,
    ) -> Vec<(bool, (i16, i16))> {
        let mark = game.mark();
        session.click(at);
        session.x_wait(game, "the press to reach the game", |_, game| {
            game.since(mark).iter().any(
                |event| matches!(event, XEvent::ButtonRelease { window, .. } if *window == child),
            )
        });
        game.since(mark)
            .iter()
            .filter_map(|event| match event {
                XEvent::ButtonPress { window, at, .. } if *window == child => Some((true, *at)),
                XEvent::ButtonRelease { window, at, .. } if *window == child => Some((false, *at)),
                _ => None,
            })
            .collect()
    }

    /// The X11 game keeps its own window size across fullscreen, resolution changes, leaving
    /// fullscreen, and a replaced generation while hits land on its child pixels (and bars hit
    /// nothing); another window on the same X server configures normally.
    #[test]
    fn a_fixed_picture_x_game_is_fitted_and_pressed_where_it_is_shown() {
        seeddesk_test_seal::seal_test!();
        let mut session = start();
        let (_launch, _terminal, display) = session.open_terminal();
        let mut game = session.x_connect(display);
        let windows =
            game.create_fixed_picture_window(&mut session, GAME_TITLE, GAME_CLASS, OUTER, PICTURE);
        let (outer, child) = windows;
        let id = session.window_id(GAME_TITLE);
        // Drain setup click before taking baseline: X11 geometry replies can outrace Xwayland
        // Wayland-input reads.
        let focus = middle(session.client_rectangle(id));
        assert_eq!(presses(&mut session, &mut game, child, focus).len(), 2);
        let mut screen = None;
        session.x_wait(&mut game, "the game to take its screen", |session, game| {
            screen = fitted_on_screen(session, id)
                .filter(|_| record(session, id).presentation.fullscreen)
                .map(|_| record(session, id).rectangle);
            screen.is_some_and(|screen| {
                let (x, y, _, _) = game.root_rectangle(session, outer);
                (x, y) == (screen.x * DEVICE_SCALE, (screen.y + 40) * DEVICE_SCALE)
            })
        });
        let screen = screen.expect("the game holds a screen");
        // Must not set fullscreen/maximized: Wine/Noita treats it as cover-the-screen and breaks
        // fitting.
        let told = game.state(&mut session, outer);
        assert!(
            !told.fullscreen && !told.maximized,
            "the game was told it is fullscreen or maximized: {told:?}"
        );
        assert!(session.layout().contains(&screen));
        assert_eq!(
            fitted_on_screen(&session, id).map(|fit| fit.source),
            Some(Rect {
                x: 0,
                y: 0,
                width: 640,
                height: 360,
            }),
            "the picture is not the size the game states, in desktop pixels"
        );

        // The game's root window keeps its own size (never configured to screen, so its picture
        // stays 1280x720) and sits 40 desktop px from the top because 640x360 logical doubles to
        // 1280x720 on a 1280x800 screen.
        let (x, y, width, height) = game.root_rectangle(&mut session, outer);
        assert_eq!(
            (width, height),
            (u32::from(OUTER.0), u32::from(OUTER.1)),
            "the game was resized to its screen"
        );
        assert_eq!(
            (x, y),
            (screen.x * DEVICE_SCALE, (screen.y + 40) * DEVICE_SCALE),
            "the game does not stand where its picture is shown"
        );

        let corner =
            |dx: f64, dy: f64| point(f64::from(screen.x) + dx, f64::from(screen.y) + 40.0 + dy);
        for (at, expected) in [
            (corner(640.0, 360.0), (640, 360)),
            (corner(1.0, 1.0), (1, 1)),
            (corner(1279.0, 719.0), (1279, 719)),
        ] {
            assert_eq!(
                presses(&mut session, &mut game, child, at),
                [(true, expected), (false, expected)],
                "a press at {at:?} did not reach the game's picture at {expected:?}"
            );
        }
        // The bars are the game's window and reach nothing: the next press,
        // on the picture, is the only one the game hears.
        let mark = game.mark();
        session.click(corner(640.0, -20.0));
        assert_eq!(
            presses(&mut session, &mut game, child, corner(10.0, 10.0)),
            [(true, (10, 10)), (false, (10, 10))]
        );
        assert!(
            !game.since(mark).iter().any(|event| matches!(
                event,
                XEvent::ButtonPress { at, .. } if at.1 < 0
            )),
            "a press on the bar above the picture reached the game"
        );

        // Another resolution: the game states 1920 by 1080 and asks for its
        // window to grow, which is given rather than restated, and the
        // picture is fitted at the new size.
        game.switch_resolution(&mut session, windows, (1926, 1112), (1920, 1080));
        session.x_wait(
            &mut game,
            "the game's new resolution to be fitted",
            |session, game| {
                let (_, _, width, height) = game.root_rectangle(session, outer);
                (width, height) == (1926, 1112)
                    && fitted_on_screen(session, id).map(|fit| fit.source.width) == Some(960)
            },
        );
        assert_eq!(
            presses(&mut session, &mut game, child, corner(640.0, 360.0)),
            [(true, (960, 540)), (false, (960, 540))],
            "the middle of the picture is not the middle of the new resolution"
        );

        // An ordinary window of the same server keeps being configured to
        // the desktop's own rectangle, in device pixels.
        let mut plain = session.x_connect(display);
        let other = plain.create_window(
            &mut session,
            "Plain beside",
            (300, 200),
            InputModel::Passive,
        );
        let client = session.client_rectangle(session.window_id("Plain beside"));
        session.x_wait(
            &mut plain,
            "the ordinary window's configure",
            |session, plain| {
                plain.root_rectangle(session, other)
                    == (
                        client.x * DEVICE_SCALE,
                        client.y * DEVICE_SCALE,
                        (client.width * DEVICE_SCALE) as u32,
                        (client.height * DEVICE_SCALE) as u32,
                    )
            },
        );
        plain.destroy(&mut session, other);

        // Out of fullscreen, the game keeps its picture fitted in its own smaller window and is not
        // re-given the screen by subsequent state changes or a replaced generation.
        assert_eq!(
            presses(&mut session, &mut game, child, corner(640.0, 360.0)).len(),
            2
        );
        session.wait_for("the game to hold the keyboard again", |session| {
            session.runtime.wayland.focused_window == Some(id)
        });
        session.chord(&[keys::LEFT_META], keys::DOWN);
        session.x_wait(
            &mut game,
            "the game to leave its screen",
            |session, game| {
                !game.state(session, outer).fullscreen
                    && !record(session, id).presentation.fullscreen
            },
        );
        assert!(record(&session, id).content_picture().is_some());
        let (_, _, width, height) = game.root_rectangle(&mut session, outer);
        assert_eq!((width, height), (1926, 1112));

        // Maximized, the picture fills the larger window, and the game is
        // told neither that nor any other size.
        session.chord(&[keys::LEFT_META], keys::UP);
        session.x_wait(&mut game, "the game to be maximized", |session, game| {
            let shown = record(session, id);
            let (maximized, fitted) = (
                shown.presentation.maximized,
                shown.content_picture().is_some(),
            );
            let corner = shown.surface_origin();
            let (x, y, _, _) = game.root_rectangle(session, outer);
            maximized && fitted && (x, y) == (corner.x * DEVICE_SCALE, corner.y * DEVICE_SCALE)
        });
        let told = game.state(&mut session, outer);
        assert!(
            !told.fullscreen && !told.maximized,
            "the maximized game was told it is: {told:?}"
        );
        assert_eq!(game.root_rectangle(&mut session, outer).2, 1926);
        let picture = record(&session, id).content_picture().unwrap();
        let shown = point(
            picture.x + picture.width / 2.0,
            picture.y + picture.height / 2.0,
        );
        let (pressed, _) = presses(&mut session, &mut game, child, shown)[0];
        assert!(pressed);

        let generation = session.generation_process_id();
        let candidate = session.stage_generation(super::super::generations::Bundle {
            desktop: "fitted-reload",
            applications: "first",
        });
        session.select_canonical(&candidate);
        session.press_reload();
        assert_ne!(session.generation_process_id(), generation);
        session.settle();
        assert!(
            !record(&session, id).presentation.fullscreen,
            "a replaced generation gave the game its screen again"
        );
        assert!(record(&session, id).content_picture().is_some());
        assert_eq!(game.root_rectangle(&mut session, outer).2, 1926);
    }
}
