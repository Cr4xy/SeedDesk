//! An application's own X server, end to end on a headless session: the
//! terminal's launch is given the pinned server through the broker's own
//! path, the broker becomes its window manager and says its name there, and
//! a window an X program of the launch maps is the launch's window, with the
//! keyboard. The harness supplies the server and account-process stand-ins;
//! installed launches use the fixed spawner.

use super::launches::StandIn;
use super::probe::ProbeSurface;
use super::x_probe::*;
use super::*;
use smithay::reexports::x11rb::protocol::xproto::ConnectionExt as _;

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .x_servers()
            .application(StandIn::seedterm()),
    )
}

/// Verifies launch-scoped Xwayland ownership: WM uses the generation-chosen name, a child X window
/// arrives as a further window of the launch (after the terminal's own), and receives server focus
/// plus WM active-window state.
#[test]
fn a_launch_is_given_its_own_x_server_and_an_x_window_it_maps_is_that_launchs() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (launch, _terminal, display) = session.open_terminal();
    assert!(launch.x_server);

    let mut program = session.x_connect(display);
    let expected = session
        .runtime
        .wayland
        .desktop
        .manifest
        .policy
        .x_window_manager_name
        .clone()
        .expect("the generation names its X window manager");
    assert_eq!(
        program.window_manager_name(&mut session),
        expected,
        "the window manager did not say the name the generation chose for it"
    );

    let window = program.create_window(&mut session, "X program", (480, 320), InputModel::Passive);
    let id = session.window_id("X program");
    let record = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == id)
        .expect("the X window is the desktop's");
    assert_eq!(record.application.as_deref(), Some("seedterm"));
    assert_eq!(
        record.application_instance,
        Some(DesktopApplicationInstance::Launch {
            serial: launch.serial
        }),
        "the X window did not arrive as the launch whose server it is on"
    );
    assert_eq!(record.launch_context, launch.launch_context);
    assert_eq!(
        record.arrival,
        WindowArrival::Opened,
        "an X window of a launch whose own window already stands took the launch's place again"
    );
    // With no display scaling, X server coordinates match desktop pixels 1:1 so the window sits on
    // `client_rectangle` (see `x11_scaled.rs` for scaled layouts).
    let client = session.client_rectangle(id);
    let expected = (
        client.x,
        client.y,
        u32::try_from(client.width).expect("a positive width"),
        u32::try_from(client.height).expect("a positive height"),
    );
    session.x_wait(
        &mut program,
        "the X window's configure",
        |session, program| program.root_rectangle(session, window) == expected,
    );
    session.x_wait(
        &mut program,
        "the X window to have the keyboard",
        |session, program| {
            let state = program.state(session, window);
            session.runtime.wayland.focused_window == Some(id)
                && state.input_focus
                && state.activated
        },
    );
}

#[test]
fn primary_output_publication_is_idempotent_and_real_changes_are_read_back() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .x_servers()
            .application(StandIn::seedterm())
            .capture_logs(),
    );
    let (_launch, _terminal, display) = session.open_terminal();
    let output = session
        .runtime
        .virtual_outputs
        .values()
        .next()
        .expect("the connected display")
        .output
        .clone();
    let unknown = Output::new("Not-Connected".into(), output.physical_properties());
    let mut program = session.x_connect(display);
    assert_eq!(program.primary_output(&mut session), Some(output.name()));
    session.settle();
    let before = session.logged("xwayland_primary_output_unpublished").len();
    {
        let instance = session
            .runtime
            .wayland
            .xwayland
            .iter_mut()
            .find(|instance| instance.display_number == display)
            .unwrap();
        // Reproduce the unchanged library defect without the spawner: the
        // requested, connected output is already primary but is refused.
        assert!(matches!(
            instance
                .xwm
                .as_mut()
                .unwrap()
                .set_randr_primary_output(Some(&output)),
            Err(smithay::xwayland::xwm::PrimaryOutputError::OutputUnknown)
        ));
        publish_x_randr_primary_output(instance, Some(&unknown));
    }
    let historical = session.logged("xwayland_primary_output_unpublished").len();
    assert_eq!(
        historical,
        before + 1,
        "an unknown output was silently accepted"
    );
    // A synchronized baseline includes the deliberately injected failure.
    program.sync(&mut session);
    let baseline = session.logged("xwayland_primary_output_unpublished").len();
    for expected in [Some(&output), Some(&output), None, None, Some(&output)] {
        let instance = session
            .runtime
            .wayland
            .xwayland
            .iter_mut()
            .find(|instance| instance.display_number == display)
            .unwrap();
        publish_x_randr_primary_output(instance, expected);
        // Same-connection readback proves a changed selection was flushed.
        assert_eq!(
            instance
                .xwm
                .as_mut()
                .unwrap()
                .get_randr_primary_output()
                .unwrap(),
            expected.map(Output::name)
        );
        assert_eq!(
            session.logged("xwayland_primary_output_unpublished").len(),
            baseline
        );
    }
    assert_eq!(program.primary_output(&mut session), Some(output.name()));
    let instance = session
        .runtime
        .wayland
        .xwayland
        .iter_mut()
        .find(|instance| instance.display_number == display)
        .unwrap();
    publish_x_randr_primary_output(instance, Some(&unknown));
    assert_eq!(
        session.logged("xwayland_primary_output_unpublished").len(),
        baseline + 1
    );
}

fn start_capturing_logs() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .x_servers()
            .application(StandIn::seedterm())
            .capture_logs(),
    )
}

fn levels(session: &HeadlessSession, event: &str) -> Vec<String> {
    session
        .logged(event)
        .iter()
        .map(|line| line["level"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn tracked_x_menu(session: &HeadlessSession, display: u32, window: u32, drawn: bool) -> bool {
    session
        .runtime
        .wayland
        .xwayland
        .iter()
        .filter(|instance| instance.display_number == display)
        .flat_map(|instance| &instance.override_redirect)
        .any(|menu| menu.window_id() == window && (!drawn || menu.wl_surface().is_some()))
}

/// X11 windows/menus share `MAX_LAUNCH_SHELL_SURFACES` with the launch's Wayland surfaces:
/// over-limit X surfaces stay hidden, freeing a slot admits the next, and hiding/destroying a
/// refused X menu costs no quota.
#[test]
fn x_windows_and_menus_over_the_launch_limit_are_never_shown() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_capturing_logs();
    let (_launch, mut terminal, display) = session.open_terminal();
    let menus = terminal.open_sibling_popups(
        &mut session,
        ProbeSurface::Window(0),
        MAX_LAUNCH_SHELL_SURFACES - 1,
    );
    assert!(menus
        .iter()
        .all(|menu| !terminal.state.popups[*menu].dismissed));
    let mut program = session.x_connect(display);

    // Each refusal is decided before the next step: the map request reached
    // the window manager, which says so only through its line.
    let titles = ["Refused one", "Refused two"];
    let mut refused = Vec::new();
    for (count, title) in titles.iter().enumerate() {
        refused.push(program.map_window(&mut session, title, (200, 100), InputModel::Passive));
        session.wait_for("the X window over the limit to be refused", |session| {
            session.logged("x11_window_over_launch_limit").len() == count + 1
        });
    }
    assert_eq!(
        levels(&session, "x11_window_over_launch_limit"),
        ["WARN", "DEBUG"]
    );
    let refused_menu = program.create_placed_window(&mut session, (10, 10), (50, 50));
    program.map(&mut session, refused_menu);
    session.wait_for("the X menu over the limit to be refused", |session| {
        !session.logged("x11_menu_over_launch_limit").is_empty()
    });
    assert_eq!(levels(&session, "x11_menu_over_launch_limit"), ["DEBUG"]);
    assert!(!tracked_x_menu(&session, display, refused_menu, false));

    // One menu fewer, and the launch's next X window is placed. The window
    // manager's requests reach the server in order, so a frame mapped for a
    // refused window would have been mapped before this one's.
    terminal.close_popup(&mut session, menus[0]);
    program.create_window(&mut session, "Admitted", (200, 100), InputModel::Passive);
    for (window, title) in refused.iter().zip(titles) {
        assert!(!placed(&session, title), "{title} was placed");
        assert!(
            !program.viewable(&mut session, *window),
            "{title} is viewable"
        );
        assert!(
            !program.has_wm_state(&mut session, *window),
            "{title} has WM_STATE"
        );
    }

    terminal.close_popup(&mut session, menus[1]);
    let admitted_menu = program.create_placed_window(&mut session, (20, 20), (50, 50));
    program.map(&mut session, admitted_menu);
    session.wait_for("the admitted X menu to stand with its surface", |session| {
        tracked_x_menu(session, display, admitted_menu, true)
    });
    assert!(!tracked_x_menu(&session, display, refused_menu, false));
    let over = terminal.open_sibling_popups(&mut session, ProbeSurface::Window(0), 1);
    assert!(
        terminal.state.popups[over[0]].dismissed,
        "a Wayland menu past an X menu at the limit was kept"
    );

    // The server reports the unmap, the destroy and the second unmap in that
    // order on its one connection, and the broker handles them in order, so
    // once the admitted menu is gone the refused one's events were handled.
    let before = session.runtime.wayland.forget_controlled_popup_runs;
    program.unmap(&mut session, refused_menu);
    program.destroy(&mut session, refused_menu);
    program.unmap(&mut session, admitted_menu);
    session.wait_for("the admitted X menu to be let go", |session| {
        !tracked_x_menu(session, display, admitted_menu, false)
    });
    assert_eq!(
        session.runtime.wayland.forget_controlled_popup_runs,
        before + 1,
        "the refused X menu walked the session's menus when it went"
    );
    assert!(!session
        .runtime
        .wayland
        .notes_window_popup_origin(refused_menu));
    assert!(!session
        .runtime
        .wayland
        .notes_window_popup_origin(admitted_menu));
}

/// XWM caps tracked top-level windows at 4,096: overflow stays unmapped/unplaced (first refusal at
/// warn, then debug), destroying one frees a slot, and subsequent clients still get served.
#[test]
fn an_x_window_past_the_tracking_limit_is_never_managed() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_capturing_logs();
    let (_launch, _terminal, display) = session.open_terminal();
    let mut program = session.x_connect(display);
    let mut windows = program.create_unmapped_windows(&mut session, 4096);
    let past = program.create_unmapped_windows(&mut session, 2);
    session.x_call(
        &mut program,
        "a window past the limit mapped",
        |connection| {
            connection.map_window(past[0])?.check()?;
            Ok(())
        },
    );
    // The server may hold windows of its own the manager tracks besides the
    // program's, so the refusals may begin before the program's last windows.
    session.wait_for("the windows past the limit to be refused", |session| {
        session.logged("xwm_window_over_tracking_limit").len() >= 2
    });
    let refusals = levels(&session, "xwm_window_over_tracking_limit");
    assert_eq!(refusals[0], "WARN", "{refusals:?}");
    assert!(
        refusals[1..].iter().all(|level| level == "DEBUG"),
        "{refusals:?}"
    );

    // One window fewer, and the program's next window is managed. Its
    // requests reach the window manager in order, so the refused window's
    // map request was handled before this one is placed.
    program.destroy_all(&mut session, &windows[..1]);
    let within = program.create_window(&mut session, "Within", (200, 100), InputModel::Passive);
    assert!(!program.viewable(&mut session, past[0]));
    assert!(!session
        .runtime
        .wayland
        .windows
        .iter()
        .any(|record| matches!(&record.shell, WindowShell::X11(surface) if surface.window_id() == past[0])));

    windows.remove(0);
    windows.extend(past);
    windows.push(within);
    // Every window is gone before the program leaves, so the server serves
    // the next program only once the first has ended.
    program.destroy_all(&mut session, &windows);
    drop(program);
    let mut second = session.x_connect(display);
    second.create_window(
        &mut session,
        "Second program",
        (200, 100),
        InputModel::Passive,
    );
}
