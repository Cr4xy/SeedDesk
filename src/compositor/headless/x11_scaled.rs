//! X11 programs on a scaled desktop, end to end on a headless session.
//!
//! X11 has no way to tell a client that one of its windows stands on a finer
//! display than another, so every X server SeedDesk runs is measured in one
//! whole number of device pixels per desktop pixel — the smallest no display
//! is finer than — and everything the desktop says to it has to be said in
//! that server's own pixels: the size a window is configured to, where a
//! pointer press lands inside it, where a window its program placed itself
//! stands after it was hidden. And a fullscreen program picks its monitor by
//! XRandR's primary output, which only the desktop can name.
//!
//! This is what the full VM layer's arranged desktop (two displays restored
//! at 150 % out of the durable store, in the shutdown case) and its
//! `protocols` case proved with `xlogo`, `xwininfo`, `xev`, `wmctrl` and
//! `seeddesk-wayland-probe --x-randr-primary-output` /
//! `--x-client-placed-window` on the terminal's X server. Here the displays
//! are seeded the same way, the server is the pinned build the broker gives
//! the terminal's launch, and every number is read out of that server by an
//! X program of the test's own.

use super::launches::{HeadlessLaunch, StandIn};
use super::x_probe::*;
use super::*;
use crate::desktop_protocol::LaunchSize;
use smithay::reexports::x11rb::protocol::xproto::{AtomEnum, PropMode};
use smithay::reexports::x11rb::wrapper::ConnectionExt as _;

/// The render scale both displays are arranged at, which an X server can
/// only approximate as a whole number of device pixels per desktop pixel.
const SCALE_PERCENT: u32 = 150;
/// So every X server of this desktop is measured in two.
const DEVICE_SCALE: i32 = 2;

fn displays() -> [VirtualDisplay; 2] {
    [
        VirtualDisplay::new("Virtual-1", 1920, 1200),
        VirtualDisplay::new("Virtual-2", 1920, 1200),
    ]
}

/// Persisted 150%-scaled two-display config with the second display marked primary so
/// primary-output tests cannot pass by picking output 0.
fn arranged_store() -> Vec<u8> {
    let display = |name: &str, x: i32, primary: bool| {
        serde_json::json!({
            "name": name,
            "enabled": true,
            "x": x,
            "y": 0,
            "mode": { "width": 1920, "height": 1200, "refresh_mhz": 60000 },
            "scale_percent": SCALE_PERCENT,
            "primary": primary,
        })
    };
    serde_json::to_vec(&serde_json::json!({
        "schema": 2,
        "displays": [display("Virtual-1", 0, false), display("Virtual-2", 1280, true)],
        "generation": { "hidden_bars": [] },
    }))
    .expect("a store document")
}

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::new(&displays())
            .store(arranged_store())
            .x_servers()
            .application(StandIn::seedterm()),
    )
}

fn in_device_pixels(rectangle: Rect) -> (i32, i32, u32, u32) {
    let device = |logical: i32| logical * DEVICE_SCALE;
    let size = |logical: i32| u32::try_from(device(logical)).expect("a positive size");
    (
        device(rectangle.x),
        device(rectangle.y),
        size(rectangle.width),
        size(rectangle.height),
    )
}

fn open_terminal_server(session: &mut HeadlessSession) -> u32 {
    assert!(
        session
            .displays()
            .iter()
            .all(|display| display.scale_percent == SCALE_PERCENT),
        "the displays were not restored at {SCALE_PERCENT} %: {:?}",
        session.displays()
    );
    let (_launch, _terminal, display) = session.open_terminal();
    let scale = session
        .runtime
        .wayland
        .xwayland
        .iter()
        .find(|instance| instance.display_number == display)
        .expect("the terminal's X server")
        .device_scale;
    assert_eq!(
        scale,
        u32::try_from(DEVICE_SCALE).expect("a positive scale"),
        "an X server on a desktop at {SCALE_PERCENT} % is not measured in the smallest whole \
         number no display is finer than"
    );
    display
}

/// Xcursor.size is published in X server device pixels so toolkits loading their own cursor images
/// match the desktop cursor size instead of drawing tiny cursors.
#[test]
fn an_x_program_on_a_scaled_desktop_is_told_the_cursor_size_in_device_pixels() {
    use crate::desktop_protocol::DesktopXResource;
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let display = open_terminal_server(&mut session);
    let declared = match session
        .runtime
        .wayland
        .desktop_appearance
        .x_resources
        .get("Xcursor.size")
    {
        Some(DesktopXResource::DeviceScaledInteger(size)) => *size,
        other => panic!("the desktop declared no device-scaled cursor size: {other:?}"),
    };
    assert!(declared > 0, "the desktop declared an empty cursor size");
    let mut program = session.x_connect(display);
    let database = program.resource_database(&mut session);
    let sizes: Vec<&str> = database
        .lines()
        .filter_map(|line| line.strip_prefix("Xcursor.size:"))
        .map(str::trim)
        .collect();
    assert_eq!(
        sizes,
        [(declared * DEVICE_SCALE).to_string()],
        "an X program on a desktop at {SCALE_PERCENT} % was not told the cursor size in its \
         server's device pixels: {database:?}"
    );
}

/// Chromium/Steam do not name X11 cursors for compositor substitution and load images from
/// Xcursor.theme in shared HOME, falling back to core cursor font glyphs if missing.
#[test]
fn an_x_program_on_a_scaled_desktop_finds_the_desktops_own_cursor_theme() {
    use crate::desktop_protocol::{DesktopXResource, DesktopXSetting};
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&displays())
            .store(arranged_store())
            .x_servers()
            .application(StandIn::seedterm())
            .capture_logs(),
    );
    let display = open_terminal_server(&mut session);
    // The generation draws the theme off the thread that answers the broker,
    // and says so once the theme is installed and recorded.
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    while !session.captured_logs().contains("x_cursor_theme_installed") {
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the desktop never installed its cursor theme:\n{}",
            session.captured_logs()
        );
        session.turn(Some(Duration::from_millis(10)));
    }
    // Advances scheduled wakes until the next composition publishes the updated Xcursor.theme into
    // desktop_appearance.
    session.advance_through_wakes(Duration::from_secs(1));
    let appearance = &session.runtime.wayland.desktop_appearance;
    let theme = match appearance.x_resources.get("Xcursor.theme") {
        Some(DesktopXResource::String(theme)) => theme.clone(),
        other => panic!("the desktop named no cursor theme: {other:?}"),
    };
    assert!(theme.starts_with("SeedDesk-"), "{theme}");
    assert_eq!(
        appearance.x_settings.get("Gtk/CursorThemeName"),
        Some(&DesktopXSetting::String(theme.clone())),
        "GTK, which Chromium asks first, was not told the same theme"
    );

    let mut program = session.x_connect(display);
    let database = program.resource_database(&mut session);
    let named = format!("Xcursor.theme:\t{theme}");
    assert!(
        database.lines().any(|line| line == named),
        "an X program was not told the desktop's cursor theme: {database:?}"
    );
    let size: u32 = database
        .lines()
        .find_map(|line| line.strip_prefix("Xcursor.size:"))
        .and_then(|size| size.trim().parse().ok())
        .unwrap_or_else(|| panic!("an X program was told no cursor size: {database:?}"));
    let cursors = session
        .directory()
        .join("home/.local/share/icons")
        .join(&theme)
        .join("cursors");
    for name in ["left_ptr", "default", "hand2", "pointer", "xterm", "text"] {
        let file = fs::read(cursors.join(name))
            .unwrap_or_else(|error| panic!("the theme has no {name}: {error}"));
        let word = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
        assert_eq!(&file[..4], b"Xcur", "{name} is not an Xcursor file");
        let sizes: Vec<u32> = (0..word(12) as usize)
            .filter(|index| word(16 + 12 * index) == 0xfffd_0002)
            .map(|index| word(16 + 12 * index + 4))
            .collect();
        assert!(
            sizes.contains(&size),
            "{name} holds images of {sizes:?}, none of the {size} the server states"
        );
    }
}

/// Configures X windows in device pixels below the title bar so clients allocate native-density
/// buffers rather than upscaled ones.
#[test]
fn an_x_window_on_a_scaled_desktop_is_configured_in_its_servers_device_pixels() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let display = open_terminal_server(&mut session);
    let mut program = session.x_connect(display);
    let window = program.create_window(&mut session, "Scaled X", (320, 320), InputModel::Passive);
    let client = session.client_rectangle(session.window_id("Scaled X"));
    let expected = in_device_pixels(client);
    let mut measured = None;
    session.x_wait(
        &mut program,
        "the X window's configure in device pixels",
        |session, program| {
            measured = Some(program.root_rectangle(session, window));
            measured == Some(expected)
        },
    );
    assert_eq!(
        measured,
        Some(expected),
        "the X server does not hold the {client:?} client rectangle times {DEVICE_SCALE}"
    );
}

/// XRandR's primary output matches the configured second primary display and is published before
/// the first X client connects.
#[test]
fn the_x_servers_primary_output_is_the_desktops_primary_display() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let display = open_terminal_server(&mut session);
    let primary = session
        .displays()
        .into_iter()
        .find(|display| display.primary)
        .expect("the desktop has a primary display")
        .name;
    assert_eq!(
        primary, "Virtual-2",
        "the store's primary display was not restored"
    );
    let mut program = session.x_connect(display);
    assert_eq!(
        program.primary_output(&mut session).as_deref(),
        Some("Virtual-2"),
        "an X program choosing a monitor for its fullscreen window is not told the desktop's \
         primary display"
    );
}

/// Both the X window's input region and pointer coordinates must be translated into server device
/// pixels so lower-right clicks on scaled fullscreen windows hit.
#[test]
fn a_press_at_the_lower_right_of_a_scaled_fullscreen_x_window_reaches_it_where_it_was_made() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let display = open_terminal_server(&mut session);
    let mut game = session.x_connect(display);
    let window = game.create_window(&mut session, "Scaled game", (640, 480), InputModel::Passive);
    game.request_fullscreen(&mut session, window);
    let layout = session.layout();
    let mut covered = None;
    session.x_wait(
        &mut game,
        "the X window to cover one display",
        |session, game| {
            let rectangle = game.root_rectangle(session, window);
            covered = layout
                .iter()
                .copied()
                .find(|output| in_device_pixels(*output) == rectangle);
            game.state(session, window).fullscreen && covered.is_some()
        },
    );
    let output = covered.expect("the fullscreen window covers a display");

    // X geometry arrives before Xwayland commits the resized Wayland surface (and needs display
    // refreshes for frame callbacks), so wait for a post-resize frame before clicking.
    let game_id = session.window_id("Scaled game");
    let colour = 0x0030_a060;
    game.fill(&mut session, window, colour);
    session.x_wait(
        &mut game,
        "the fullscreen X frame to reach the desktop at its configured size",
        |session, _| {
            session.advance_a_frame();
            let surface = session
                .runtime
                .wayland
                .windows
                .iter()
                .find(|record| record.id == game_id)
                .and_then(|record| record.surface())
                .expect("the fullscreen X window has a surface");
            session.window_colour(game_id) == Some(colour)
                && bbox_from_surface_tree(&surface, (0, 0)).size
                    == (output.width, output.height).into()
        },
    );

    let (x, y) = (output.width * 4 / 5, output.height * 4 / 5);
    let mark = game.mark();
    session.click(crate::model::Point {
        x: f64::from(output.x + x),
        y: f64::from(output.y + y),
    });
    let expected = (
        i16::try_from(x * DEVICE_SCALE).expect("a position on the screen"),
        i16::try_from(y * DEVICE_SCALE).expect("a position on the screen"),
    );
    session.x_wait(&mut game, "the press to reach the X program", |_, game| {
        game.since(mark)
            .iter()
            .any(|event| matches!(event, XEvent::ButtonRelease { window: released, .. } if *released == window))
    });
    let clicks = game
        .since(mark)
        .iter()
        .filter_map(|event| match event {
            XEvent::ButtonPress {
                window: pressed,
                button,
                at,
            } if *pressed == window => Some(("press", *button, *at)),
            XEvent::ButtonRelease {
                window: released,
                button,
                at,
            } if *released == window => Some(("release", *button, *at)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        clicks,
        [("press", 1, expected), ("release", 1, expected)],
        "a press at {x},{y} of a display at {SCALE_PERCENT} % did not reach the fullscreen X \
         program once, at {expected:?} of its device pixels"
    );
}

/// Self-placed X menus do not resend unchanged coordinates after hiding; reparenting to root on a
/// scaled desktop must restate the window's scaled geometry instead of desktop pixels.
#[test]
fn a_window_its_program_placed_is_shown_again_where_its_program_put_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let display = open_terminal_server(&mut session);
    let mut program = session.x_connect(display);
    // Even coordinates, so they stand on the desktop's own grid exactly.
    let requested = (400, 300);
    let menu = program.create_placed_window(&mut session, requested, (240, 160));
    let position = |session: &mut HeadlessSession, program: &mut XProbe| {
        let (x, y, _, _) = program.root_rectangle(session, menu);
        (x, y)
    };

    program.map(&mut session, menu);
    let first_shown = position(&mut session, &mut program);

    let mark = program.mark();
    program.unmap(&mut session, menu);
    session.x_wait(
        &mut program,
        "the window manager to put the hidden window back on the root",
        |_, program| {
            program
                .since(mark)
                .contains(&XEvent::Reparent { window: menu })
        },
    );
    let while_hidden = position(&mut session, &mut program);

    program.map(&mut session, menu);
    let shown_again = position(&mut session, &mut program);

    let requested = (i32::from(requested.0), i32::from(requested.1));
    assert_eq!(
        (first_shown, while_hidden, shown_again),
        (requested, requested, requested),
        "a menu placed at {requested:?} was shown at {first_shown:?}, stood at {while_hidden:?} \
         while hidden, and was shown again at {shown_again:?}"
    );
}

/// Unknown apps keep their X size under fractional scaling and derive standard window menu actions
/// from their declared WM_CLASS rather than their launch parent.
#[test]
fn an_unknown_menu_program_keeps_its_x_size_and_only_its_declared_actions() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&displays())
            .store(arranged_store())
            .x_servers()
            .application(StandIn::generation("desktop-entry"))
            .home_file(
                ".local/share/applications/org.seeddesk.Boxcheck.desktop",
                "[Desktop Entry]\nType=Application\nName=Boxcheck\nExec=/usr/bin/true --boxcheck\nTerminal=false\nCategories=Utility;\nStartupWMClass=Boxcheck\nActions=mark-action;\n[Desktop Action mark-action]\nName=Mark Action\nExec=/usr/bin/true --mark-action\n",
            ),
    );
    session.tap(keys::LEFT_META);
    session.type_text("Boxcheck");
    let item = session.start_menu_entry("Boxcheck");
    session.click(item);
    let [HeadlessLaunch::Started(launch)] = session.launches() else {
        panic!(
            "the menu did not make exactly one declared launch: {:?}",
            session.launches()
        );
    };
    let launch = launch.clone();
    assert_eq!(launch.size, LaunchSize::Program);
    assert_eq!(
        launch.parameters["command"],
        b"exec '/usr/bin/true' '--boxcheck'"
    );
    let display = session.x_display(&launch);
    let mut program = session.x_connect(display);
    let requested = (420, 280);
    let window = program.create_window(&mut session, "Boxcheck", requested, InputModel::Passive);
    let mut rectangle = None;
    session.x_wait(
        &mut program,
        "the program's placed X geometry",
        |session, program| {
            let canonical = session.client_rectangle(session.window_id("Boxcheck"));
            let measured = program.root_rectangle(session, window);
            rectangle = Some(measured);
            measured == in_device_pixels(canonical)
                && (measured.2, measured.3) == (u32::from(requested.0), u32::from(requested.1))
        },
    );
    assert_eq!(rectangle.map(|r| (r.2, r.3)), Some((420, 280)));

    let canonical = session.window_id("Boxcheck");
    let button_on_output = |session: &mut HeadlessSession| {
        assert_eq!(session.window_id("Boxcheck"), canonical);
        let inventory = session.inventory();
        let (output, _) = inventory.one("the retained second output", |node| {
            node.role == "output" && node.control_id.as_deref() == Some("output:Virtual-2")
        });
        centre(
            inventory
                .one("Boxcheck's button on the second output", |node| {
                    node.role == "window_button"
                        && node.label == "Boxcheck window"
                        && inventory.descends_from(node, output)
                })
                .1,
        )
    };
    let button = button_on_output(&mut session);
    session.secondary_click(button);
    let anonymous = session.inventory();
    assert!(
        anonymous
            .all(|node| node.role == "menu_item" && node.label == "Mark Action")
            .is_empty(),
        "the silent client inherited another program's desktop actions"
    );
    anonymous.one("the anonymous window's Close", |node| {
        node.role == "menu_item" && node.label == "Close"
    });
    // Window menus use their bar button's secondary press as a toggle.
    // Escape belongs to other shell menus, so prove this one closed before
    // changing the client's declaration and opening it again.
    session.secondary_click(button);
    assert!(session
        .inventory()
        .all(|node| node.role == "menu_item" && node.label == "Close")
        .is_empty());

    session.x_call(&mut program, "the client's declared class", |connection| {
        connection
            .change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                b"boxcheck\0Boxcheck\0",
            )?
            .check()?;
        Ok(())
    });
    session.wait_for("the broker to publish the declared X class", |session| {
        session.runtime.wayland.windows.iter().any(|record| {
            record.id == session.window_id("Boxcheck") && record.shell.client_app_id() == "Boxcheck"
        })
    });
    let button = button_on_output(&mut session);
    session.secondary_click(button);
    let inventory = session.inventory();
    let (_, action) = inventory.one("the declared action", |node| {
        node.role == "menu_item" && node.label == "Mark Action"
    });
    let (_, close) = inventory.one("the shell's Close", |node| {
        node.role == "menu_item" && node.label == "Close"
    });
    assert!(centre(action).y < centre(close).y);
    session.click(centre(action));
    let [_, HeadlessLaunch::Started(action)] = session.launches() else {
        panic!(
            "the action did not make exactly one additional launch: {:?}",
            session.launches()
        );
    };
    assert_eq!(action.application_id, "desktop-entry");
    assert_eq!(
        action.parameters["command"],
        b"exec '/usr/bin/true' '--mark-action'"
    );
    assert_eq!(
        program.root_rectangle(&mut session, window),
        rectangle.unwrap(),
        "executing a desktop action resized or moved the original program"
    );
}

#[test]
fn fullscreen_monitor_requests_confirm_the_current_x_root_rectangle() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    // Use the launch's own placement on the right display. A frame-local
    // (0, 0) would be indistinguishable from root coordinates on the left.
    let right = session
        .layout()
        .into_iter()
        .find(|output| output.x > 0)
        .unwrap();
    session.move_pointer(super::probe::middle(right));
    session.chord(&[keys::LEFT_META], keys::Q);
    let [HeadlessLaunch::Started(launch)] = session.launches() else {
        panic!("expected a launch on the second display");
    };
    let display = session.x_display(&launch.clone());
    let mut program = session.x_connect(display);
    let window = program.create_window(
        &mut session,
        "Monitor edges",
        (640, 480),
        InputModel::Global,
    );
    let id = session.window_id("Monitor edges");
    program.request_fullscreen(&mut session, window);
    session.x_wait(&mut program, "fullscreen placement", |session, program| {
        program.state(session, window).fullscreen
            && session.layout().contains(&session.client_rectangle(id))
    });
    program.await_placed_on_server(&mut session, window, id);
    let expected = program.root_rectangle(&mut session, window);
    assert_eq!(expected, in_device_pixels(right));
    for edges in [[0; 4], [0, 1, 0, 1]] {
        let mark = program.mark();
        let request = program.request_monitors(&mut session, window, edges);
        program.sync_manager(&mut session, window, id);
        let replies = program
            .since(mark)
            .iter()
            .filter_map(|event| event.configured_after(window, request))
            .collect::<Vec<_>>();
        assert_eq!(
            replies,
            [expected],
            "monitor request {edges:?} at {request}: {:?}",
            program.since(mark)
        );
        assert_eq!(program.root_rectangle(&mut session, window), expected);
    }
}
