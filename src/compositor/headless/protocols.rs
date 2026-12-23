//! What the full VM layer's `protocols` case asserted about the broker and
//! the generation together, end to end on a headless session: a file dragged
//! between two programs carrying its icon with the pointer, a window standing
//! on the rectangle it was given, the ring the window holding the keyboard
//! wears, a window carried across the seam between two displays, the
//! desktop's canonical observation, and the bare desktop's own menu walked
//! with the arrow keys.
//!
//! The VM case read these off a guest's journal and its scanned-out frames,
//! with a real terminal standing in for the program. Here a probe client
//! stands in for each program and says exactly what it asked for, so every
//! check reads the state the broker adopted — the canonical window, the scene
//! the generation declared, the observation the installed controller serves —
//! at exact positions rather than within a pixel tolerance. What a frame shows
//! — the ring and the title bar reaching scanout, a window drawn on both
//! displays, the drag icon's pixels — and what a real launch does stay with
//! the VM case.

use super::probe::*;
use super::*;

const PRIMARY: (u16, u16) = (1280, 800);
const SECOND: (u16, u16) = (1024, 768);

fn one_display() -> HeadlessSession {
    HeadlessSession::start_single("Virtual-1", PRIMARY.0, PRIMARY.1)
}

fn two_displays() -> HeadlessSession {
    HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", PRIMARY.0, PRIMARY.1),
        VirtualDisplay::new("Virtual-2", SECOND.0, SECOND.1),
    ])
}

fn record(session: &HeadlessSession, window: u64) -> &WindowRecord {
    session.window_record(window)
}

/// The rectangle a window stands on as the desktop placed it: its title bar
/// and its client together.
fn outer(session: &HeadlessSession, window: u64) -> Rect {
    record(session, window).rectangle
}

fn work_area(session: &mut HeadlessSession) -> Rect {
    let display = session.layout()[0];
    let inventory = session.inventory();
    let bars = inventory.all(|node| node.role == "bar" && node.label == "Menu bar");
    let bar = bars
        .iter()
        .map(|(_, node)| logical(node))
        .find(|bar| bar.x == display.x)
        .expect("the first display's bar");
    Rect {
        height: bar.y - display.y,
        ..display
    }
}

fn clipped(rectangle: Rect, within: Rect) -> Option<Rect> {
    let x = rectangle.x.max(within.x);
    let y = rectangle.y.max(within.y);
    let right = (rectangle.x + rectangle.width).min(within.x + within.width);
    let bottom = (rectangle.y + rectangle.height).min(within.y + within.height);
    (x < right && y < bottom).then(|| Rect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    })
}

fn overlaps(first: SceneRect, second: SceneRect) -> bool {
    i64::from(first.x) < second.right()
        && i64::from(second.x) < first.right()
        && i64::from(first.y) < second.bottom()
        && i64::from(second.y) < first.bottom()
}

/// Focus ring geometry: 4 bands outside `rectangle` (horizontal bands span the full ring width),
/// each clipped to every display.
fn ring_around(session: &HeadlessSession, rectangle: Rect, reach: i32) -> Vec<SceneRect> {
    let bands = [
        Rect {
            x: rectangle.x - reach,
            y: rectangle.y - reach,
            width: rectangle.width + 2 * reach,
            height: reach,
        },
        Rect {
            x: rectangle.x - reach,
            y: rectangle.y + rectangle.height,
            width: rectangle.width + 2 * reach,
            height: reach,
        },
        Rect {
            x: rectangle.x - reach,
            y: rectangle.y,
            width: reach,
            height: rectangle.height,
        },
        Rect {
            x: rectangle.x + rectangle.width,
            y: rectangle.y,
            width: reach,
            height: rectangle.height,
        },
    ];
    let mut expected = bands
        .iter()
        .flat_map(|band| {
            session
                .layout()
                .into_iter()
                .filter_map(|display| clipped(*band, display))
                .collect::<Vec<_>>()
        })
        .map(SceneRect::from_logical)
        .collect::<Vec<_>>();
    expected.sort_by_key(|rectangle| (rectangle.x, rectangle.y, rectangle.width, rectangle.height));
    expected
}

fn solids_in(session: &HeadlessSession, rgba: [u8; 4]) -> Vec<SceneRect> {
    let mut found = session
        .runtime
        .wayland
        .desktop_scene
        .iter()
        .filter(|element| element.rgba == rgba)
        .map(|element| element.rectangle)
        .collect::<Vec<_>>();
    found.sort_by_key(|rectangle| (rectangle.x, rectangle.y, rectangle.width, rectangle.height));
    found
}

/// Discovers the focus ring's colour and reach (`1..=8`) from its left band; the generation chooses
/// both, and callers only require an exact ring around `rectangle`.
fn ring_colour(session: &HeadlessSession, rectangle: Rect) -> ([u8; 4], i32) {
    for reach in 1..=8 {
        let band = SceneRect::from_logical(Rect {
            x: rectangle.x - reach,
            y: rectangle.y,
            width: reach,
            height: rectangle.height,
        });
        if let Some(element) = session
            .runtime
            .wayland
            .desktop_scene
            .iter()
            .find(|element| element.rectangle == band)
        {
            return (element.rgba, reach);
        }
    }
    panic!(
        "the scene declares no band just left of {rectangle:?}: {:#?}",
        session.runtime.wayland.desktop_scene
    );
}

fn carry_by_title_bar(session: &mut HeadlessSession, window: u64, dx: f64) {
    let rectangle = outer(session, window);
    let from = point(
        f64::from(rectangle.x + rectangle.width / 2),
        f64::from(rectangle.y + 10),
    );
    session.move_pointer(from);
    session.button(true);
    for step in 1..=8 {
        session.move_pointer(point(from.x + dx * f64::from(step) / 8.0, from.y));
    }
    session.button(false);
    assert_eq!(
        outer(session, window).x,
        rectangle.x + dx as i32,
        "the window was not carried by its title bar"
    );
}

#[test]
fn a_dragged_file_carries_its_icon_with_the_pointer_until_the_drop() {
    seeddesk_test_seal::seal_test!();
    dragged_file(false);
}

#[test]
fn a_drag_started_after_the_pointer_stops_reaches_its_target_without_more_motion() {
    seeddesk_test_seal::seal_test!();
    dragged_file(true);
}

#[test]
fn a_drag_ended_before_its_idle_route_does_not_redeliver_the_pointer() {
    seeddesk_test_seal::seal_test!();
    let mut session = one_display();
    let mut files = session.connect_as(ProbeIdentity::new("file-explorer", 1));
    files.create_window(&mut session, "Files", (500, 300), None);
    let rectangle = session.client_rectangle(session.window_id("Files"));
    session.move_pointer(middle(rectangle));
    session.roundtrip(&mut files);
    let delivered = files.state.events.clone();

    // Exercise both lifecycle callbacks before the event loop can run the
    // one-shot routing work, as a drag cancelled during dispatch would do.
    let seat = session.runtime.wayland.seat.clone();
    ClientDndGrabHandler::started(&mut session.runtime.wayland, None, None, seat.clone());
    ClientDndGrabHandler::dropped(&mut session.runtime.wayland, None, false, seat);
    session.roundtrip(&mut files);
    assert_eq!(files.state.events, delivered);
}

fn dragged_file(late_start: bool) {
    let mut session = one_display();
    let mut files = session.connect_as(ProbeIdentity::new("file-explorer", 1));
    let files_window = files.create_window(&mut session, "Files", (500, 300), None);
    let files_id = session.window_id("Files");
    carry_by_title_bar(&mut session, files_id, -320.0);
    let mut target = session.connect_as(ProbeIdentity::new("text-editor", 2));
    let target_window = target.create_window(&mut session, "Editor", (500, 300), None);
    let target_id = session.window_id("Editor");
    carry_by_title_bar(&mut session, target_id, 320.0);
    let source_rectangle = session.client_rectangle(files_id);
    let target_rectangle = session.client_rectangle(target_id);
    assert!(
        source_rectangle.x + source_rectangle.width <= target_rectangle.x,
        "the two programs do not stand side by side: {source_rectangle:?} and {target_rectangle:?}"
    );
    assert!(
        session.runtime.wayland.client_dnd_icon_snapshot().is_none(),
        "a drag icon stands before anything was dragged"
    );

    session.move_pointer(middle(source_rectangle));
    session.button(true);
    session.roundtrip(&mut files);
    let press = files
        .last_press()
        .expect("the press reached the file manager");
    let icon = (48, 48);
    let payload = b"file:///tmp/seeddesk-dnd%20payload.txt\n";
    // Reproduce an application starting its drag only after the pointer has
    // already reached the destination. No further physical motion follows.
    if late_start {
        session.move_pointer(middle(target_rectangle));
        // A previous drag's idle may still be queued when this one starts.
        // It must use only the current route and must not duplicate delivery.
        let seat = session.runtime.wayland.seat.clone();
        ClientDndGrabHandler::started(&mut session.runtime.wayland, None, None, seat.clone());
        ClientDndGrabHandler::dropped(&mut session.runtime.wayland, None, false, seat);
    }
    files.start_drag_with_icon(&mut session, files_window, press, payload, icon);
    assert!(
        session.runtime.wayland.active_drag.is_some(),
        "the press on the file manager began no drag"
    );
    assert!(
        session.runtime.wayland.client_dnd_icon.is_some(),
        "the drag began without the icon its source gave it"
    );
    for step in 1..=if late_start { 0 } else { 6 } {
        let travel = f64::from(step) / 6.0;
        let from = middle(source_rectangle);
        let to = middle(target_rectangle);
        let at = point(
            (from.x + (to.x - from.x) * travel).round(),
            (from.y + (to.y - from.y) * travel).round(),
        );
        session.move_pointer(at);
        let shown = session
            .runtime
            .wayland
            .client_dnd_icon_snapshot()
            .expect("the drag shows no icon while it is carried");
        let origin = dnd_icon_origin(at);
        assert_eq!(
            shown.rectangle,
            Rect {
                x: origin.x,
                y: origin.y,
                width: icon.0,
                height: icon.1,
            },
            "the drag icon does not follow the pointer to {at:?}"
        );
    }
    session.roundtrip(&mut target);
    assert_eq!(target.state.data.drag_entered, Some(target_window));
    assert_eq!(target.state.data.drag_enters, 1);
    target.accept_drag(&mut session, 0);
    session.roundtrip(&mut files);
    assert_eq!(files.state.data.source_action, Some(1), "negotiated Copy");

    let delivered = (
        target.state.data.drag_enters,
        target.state.data.drag_motions,
    );
    for _ in 0..8 {
        session
            .runtime
            .wayland
            .synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
        session.roundtrip(&mut target);
    }
    assert_eq!(
        (
            target.state.data.drag_enters,
            target.state.data.drag_motions
        ),
        delivered,
        "a stationary drag must not repeat enter or motion on synchronization"
    );

    session.button(false);
    session.roundtrip(&mut target);
    assert!(target.state.data.dropped, "the release dropped nothing");
    assert_eq!(target.receive_drop(&mut session, &mut files), payload);
    session.roundtrip(&mut files);
    assert!(files.state.data.source_finished);
    assert!(
        session.runtime.wayland.client_dnd_icon_snapshot().is_none(),
        "the drag icon stayed on the desktop after the drop"
    );
}

/// Verifies the title bar, client surface, configured size, hit testing, and resize bands all
/// derive from one rectangle with no coordinate mismatch.
#[test]
fn a_window_stands_on_the_rectangle_it_was_given() {
    seeddesk_test_seal::seal_test!();
    let mut session = one_display();
    let mut terminal = session.connect_as(ProbeIdentity::new("seedterm", 1));
    let window = terminal.create_window(&mut session, "Terminal", (600, 400), None);
    let id = session.window_id("Terminal");
    let rectangle = outer(&session, id);
    let client = session.client_rectangle(id);
    let display = session.layout()[0];

    assert!(
        clipped(rectangle, display) == Some(rectangle),
        "the window's {rectangle:?} does not stand inside the display {display:?}"
    );
    let title_bar = client.y - rectangle.y;
    assert!(
        title_bar > 0
            && client.x == rectangle.x
            && client.width == rectangle.width
            && client.y + client.height == rectangle.y + rectangle.height,
        "the client {client:?} is not the window's {rectangle:?} below one title bar"
    );
    assert_eq!(
        (client.width, client.height),
        (600, 400),
        "the client does not have the size the program drew"
    );
    let told = terminal.configure(window);
    assert!(
        (told.width, told.height) == (0, 0) || (told.width, told.height) == (600, 400),
        "the program was told a size it does not stand at: {told:?}"
    );
    let origin = record(&session, id).surface_origin();
    assert_eq!(
        (origin.x, origin.y),
        (client.x, client.y),
        "the client surface does not start below the title bar on the window's rectangle"
    );
    let strip = SceneRect::from_logical(Rect {
        height: title_bar,
        ..rectangle
    });
    assert!(
        session
            .runtime
            .wayland
            .desktop_scene
            .iter()
            .any(|element| element.pointer_opaque && element.rectangle == strip),
        "the generation declares no title bar across the top of {rectangle:?}"
    );

    for (x, y) in [(0, 0), (client.width - 1, client.height - 1)] {
        terminal.forget_events(&mut session);
        session.move_pointer(point(f64::from(client.x + x), f64::from(client.y + y)));
        session.roundtrip(&mut terminal);
        assert_eq!(
            terminal.pointer_at(window),
            Some((f64::from(x), f64::from(y))),
            "a pointer aimed at the client's pixel {x},{y} did not land there"
        );
    }
    terminal.forget_events(&mut session);
    session.move_pointer(point(
        f64::from(client.x + client.width / 2),
        f64::from(client.y - 1),
    ));
    session.roundtrip(&mut terminal);
    assert_eq!(
        terminal.pointer_at(window),
        None,
        "the client was told of a pointer standing on the title bar above it"
    );
}

#[test]
fn the_focused_window_wears_a_ring_just_outside_it_and_none_filling_its_screen() {
    seeddesk_test_seal::seal_test!();
    let mut session = one_display();
    let mut terminal = session.connect_as(ProbeIdentity::new("seedterm", 1));
    let window = terminal.create_window(&mut session, "Terminal", (600, 400), None);
    let id = session.click_window_titled("Terminal");
    session.roundtrip(&mut terminal);
    assert_eq!(session.runtime.wayland.focused_window, Some(id));
    let floating = outer(&session, id);
    let (rgba, reach) = ring_colour(&session, floating);
    let ring = |session: &HeadlessSession| solids_in(session, rgba);

    assert_eq!(
        ring(&session),
        ring_around(&session, floating, reach),
        "the focused window does not wear exactly a ring just outside {floating:?}"
    );
    let inside = SceneRect::from_logical(floating);
    assert!(
        ring(&session).iter().all(|band| !overlaps(*band, inside)),
        "the ring covers a pixel of the window it is drawn around"
    );

    let work = work_area(&mut session);
    let arrange = |session: &mut HeadlessSession, terminal: &mut Probe, arrow| {
        session.chord(&[keys::LEFT_META], arrow);
        session.roundtrip(terminal);
        terminal.draw(session, window);
    };

    arrange(&mut session, &mut terminal, keys::UP);
    assert_eq!(
        outer(&session, id),
        work,
        "Super and Up did not fill the work area"
    );
    assert!(terminal.configure(window).maximized);
    assert_eq!(
        ring(&session),
        Vec::<SceneRect>::new(),
        "a window filling its screen still wears a ring"
    );

    arrange(&mut session, &mut terminal, keys::DOWN);
    assert_eq!(outer(&session, id), floating);
    assert_eq!(
        ring(&session),
        ring_around(&session, floating, reach),
        "the ring did not come back around the released window"
    );

    arrange(&mut session, &mut terminal, keys::RIGHT);
    arrange(&mut session, &mut terminal, keys::DOWN);
    let quarter = Rect {
        x: work.x + work.width / 2,
        y: work.y + work.height / 2,
        width: work.width - work.width / 2,
        height: work.height - work.height / 2,
    };
    assert_eq!(
        outer(&session, id),
        quarter,
        "Super, Right and Down did not give the lower right quarter"
    );
    assert_eq!(
        ring(&session),
        ring_around(&session, quarter, reach),
        "the ring did not follow the window into {quarter:?}"
    );

    arrange(&mut session, &mut terminal, keys::DOWN);
    assert_eq!(
        outer(&session, id),
        floating,
        "the window did not come back to the rectangle it was arranged from"
    );
    assert_eq!(ring(&session), ring_around(&session, floating, reach));
}

/// Verifies dragging across a display seam splits the ring and title bar across both outputs
/// without notifying the client, and dragging back restores the exact origin.
#[test]
fn a_window_carried_past_a_displays_edge_stands_on_both_displays() {
    seeddesk_test_seal::seal_test!();
    let mut session = two_displays();
    let layout = session.layout();
    let (first, second) = (layout[0], layout[1]);
    assert_eq!(
        second.x,
        first.x + first.width,
        "the second display does not stand right of the first"
    );
    let mut terminal = session.connect_as(ProbeIdentity::new("seedterm", 1));
    let window = terminal.create_window(&mut session, "Terminal", (600, 400), None);
    let id = session.click_window_titled("Terminal");
    session.roundtrip(&mut terminal);
    assert_eq!(session.runtime.wayland.focused_window, Some(id));
    let standing = outer(&session, id);
    let title_bar = session.client_rectangle(id).y - standing.y;
    assert_eq!(
        clipped(standing, first),
        Some(standing),
        "the window does not begin wholly on the first display"
    );
    let configures = terminal.state.windows[window].configures.len();

    let grab = point(
        f64::from(standing.x + standing.width / 2),
        f64::from(standing.y + title_bar / 2),
    );
    session.move_pointer(grab);
    session.button(true);
    let edge = f64::from(first.x + first.width);
    let destination = point(edge - 40.0, grab.y);
    for step in 1..=12 {
        let travel = f64::from(step) / 12.0;
        session.move_pointer(point(
            (grab.x + (destination.x - grab.x) * travel).round(),
            grab.y,
        ));
    }
    session.roundtrip(&mut terminal);
    let carried = outer(&session, id);
    assert_eq!(
        carried,
        Rect {
            x: standing.x + (destination.x - grab.x) as i32,
            ..standing
        },
        "the carried window did not travel exactly as far as the pointer"
    );
    let on_first =
        clipped(carried, first).expect("nothing of the window is left on the first display");
    let on_second =
        clipped(carried, second).expect("nothing of the window reached the second display");
    assert!(
        on_first.width + on_second.width == carried.width && on_second.width > 64,
        "the window does not stand across the seam: {on_first:?} and {on_second:?}"
    );
    assert!(
        record(&session, id).mapped && record(&session, id).presentation.shown,
        "the window standing across the seam is not shown"
    );
    let (rgba, reach) = ring_colour(&session, carried);
    let ring = solids_in(&session, rgba);
    assert_eq!(
        ring,
        ring_around(&session, carried, reach),
        "the ring is not drawn around the window on each display it reaches"
    );
    let second_scene = SceneRect::from_logical(second);
    assert!(
        ring.iter().any(|band| overlaps(*band, second_scene)),
        "nothing of the ring is drawn on the second display"
    );
    for piece in [on_first, on_second] {
        let strip = SceneRect::from_logical(Rect {
            height: title_bar,
            ..piece
        });
        assert!(
            session
                .runtime
                .wayland
                .desktop_scene
                .iter()
                .any(|element| element.pointer_opaque
                    && element.rectangle.x == strip.x
                    && element.rectangle.y == strip.y
                    && element.rectangle.height == strip.height),
            "no title bar is drawn where the window stands at {piece:?}"
        );
    }
    let observed = session.runtime.desktop_observation();
    let seen = observed
        .windows
        .iter()
        .find(|seen| seen.id == id)
        .expect("the carried window is observed");
    assert_eq!(seen.geometry, carried);
    assert!(
        matches!(seen.output, Some(0 | 1)),
        "the carried window is named on no display: {seen:?}"
    );

    for step in 1..=12 {
        let travel = f64::from(step) / 12.0;
        session.move_pointer(point(
            (destination.x + (grab.x - destination.x) * travel).round(),
            grab.y,
        ));
    }
    session.button(false);
    session.roundtrip(&mut terminal);
    assert_eq!(
        outer(&session, id),
        standing,
        "the window let go where it was taken did not stand where it was"
    );
    assert_eq!(
        terminal.state.windows[window].configures.len(),
        configures,
        "carrying the window told its program something"
    );
}

/// Security/privacy invariant: `desktop_observation` exposes only broker-owned state bound to one
/// session and binary set, excluding untrusted client-chosen titles and app IDs.
#[test]
fn the_desktop_observation_is_versioned_bounded_and_content_free() {
    seeddesk_test_seal::seal_test!();
    let mut session = two_displays();
    let mut terminal = session.connect_as(ProbeIdentity::new("seedterm", 7));
    terminal.create_window(&mut session, "Terminal private title", (600, 400), None);
    let terminal_id = session.click_window_titled("Terminal private title");
    // A window is stood on the pointer, so this one opens on the second
    // display.
    session.move_pointer(middle(session.layout()[1]));
    let mut stranger = session.connect();
    stranger.create_window(&mut session, "Stranger private title", (300, 200), None);
    let stranger_id = session.window_id("Stranger private title");

    let observed = session.runtime.desktop_observation();
    assert_eq!(
        observed.schema,
        crate::desktop_observation::DESKTOP_OBSERVATION_SCHEMA
    );
    assert_eq!(observed.sequence, session.runtime.wayland.state_revision);
    assert_eq!(
        observed.scene_revision,
        Some(session.runtime.wayland.desktop_scene_revision)
    );
    assert_eq!(observed.session_id, session.session_id());
    assert_eq!(observed.broker_build_id, crate::build_id());
    assert_eq!(
        observed.desktop_build_id,
        session.runtime.wayland.desktop.manifest.build_id
    );
    assert!(observed.complete());
    assert_eq!(observed.windows_total, observed.windows.len());
    assert_eq!(observed.launches_total, observed.launches.len());

    let layout = session.layout();
    assert_eq!(observed.outputs.len(), layout.len());
    for (index, (output, rectangle)) in observed.outputs.iter().zip(&layout).enumerate() {
        assert_eq!(output.index, u32::try_from(index).unwrap());
        assert_eq!(output.geometry, *rectangle);
        assert!(!output.name.is_empty() && output.scale_percent > 0);
        assert_eq!(output.primary, index == 0);
        assert!(
            output.rendering.as_ref().unwrap().completed.is_none(),
            "virtual frame callbacks cannot claim that an output drew or scanned out pixels"
        );
    }

    assert_eq!(observed.windows.len(), 2);
    let window = |id: u64| {
        observed
            .windows
            .iter()
            .find(|window| window.id == id)
            .unwrap_or_else(|| panic!("window {id} is not observed"))
    };
    let seen = window(terminal_id);
    assert_eq!(seen.application_id.as_deref(), Some("seedterm"));
    assert_eq!(seen.launch_serial, Some(7));
    assert!(seen.mapped && seen.shown && seen.focused);
    assert!(!seen.maximized && !seen.fullscreen);
    assert_eq!(seen.geometry, outer(&session, terminal_id));
    assert_eq!(seen.output, Some(0));
    let stranger_seen = window(stranger_id);
    assert_eq!(
        stranger_seen.application_id, None,
        "a program nobody launched was given an application identity"
    );
    assert_eq!(stranger_seen.launch_serial, None);
    assert!(stranger_seen.mapped && stranger_seen.shown && !stranger_seen.focused);
    assert_eq!(stranger_seen.geometry, outer(&session, stranger_id));
    assert_eq!(stranger_seen.output, Some(1));

    let launch = observed
        .launches
        .iter()
        .find(|launch| launch.serial == 7)
        .expect("the terminal's launch is enumerated");
    assert_eq!(launch.application_id, "seedterm");
    assert_eq!(
        launch.process, None,
        "a launch with no process of its own named one"
    );

    let text = serde_json::to_string(&observed).expect("the observation serializes");
    for leaked in ["private title", "org.seeddesk.", "\"title\"", "\"label\""] {
        assert!(
            !text.contains(leaked),
            "the observation carries {leaked:?}, which a program said about itself: {text}"
        );
    }

    session.click_window(stranger_id);
    let moved = session.runtime.desktop_observation();
    assert!(moved.sequence > observed.sequence);
    assert!(
        !moved
            .windows
            .iter()
            .find(|w| w.id == terminal_id)
            .unwrap()
            .focused
    );
    assert!(
        moved
            .windows
            .iter()
            .find(|w| w.id == stranger_id)
            .unwrap()
            .focused
    );
}

/// The launch in front of the person, whose group the broker names for the
/// Test Worker Pool, is the one whose window the generation gave the
/// keyboard, and none while a program nobody launched holds it.
#[test]
fn the_launch_in_front_is_the_one_holding_the_keyboard() {
    seeddesk_test_seal::seal_test!();
    let mut session = two_displays();
    let mut terminal = session.connect_as(ProbeIdentity::new("seedterm", 7));
    terminal.create_window(&mut session, "Terminal", (600, 400), None);
    let terminal_id = session.click_window_titled("Terminal");
    assert_eq!(session.runtime.wayland.focused_window, Some(terminal_id));
    assert_eq!(session.runtime.front_launch(), Some(7));

    session.move_pointer(middle(session.layout()[1]));
    let (_stranger, _) = session.open_window("Stranger", (300, 200));
    let stranger_id = session.click_window_titled("Stranger");
    assert_eq!(session.runtime.wayland.focused_window, Some(stranger_id));
    assert_eq!(session.runtime.front_launch(), None);

    session.click_window(terminal_id);
    assert_eq!(session.runtime.front_launch(), Some(7));
}

const DESKTOP_MENU: [&str; 6] = [
    "New Folder",
    "New File",
    "Open Terminal Here",
    "Open Desktop Folder",
    "Change background",
    "Displays & Power",
];

fn desktop_menu_rows(session: &mut HeadlessSession) -> Vec<String> {
    let inventory = session.inventory();
    let mut rows = inventory
        .all(|node| node.role == "menu_item" && DESKTOP_MENU.contains(&node.label.as_str()))
        .into_iter()
        .map(|(_, node)| (logical(node).y, node.label.clone()))
        .collect::<Vec<_>>();
    rows.sort();
    rows.into_iter().map(|(_, label)| label).collect()
}

fn settings_panel(session: &mut HeadlessSession) -> bool {
    !session
        .inventory()
        .all(|node| node.role == "panel" && node.label == "Displays & Power")
        .is_empty()
}

/// Verifies desktop menu open/Escape/Enter and that arrow keys skip menu separators (the 6th Down
/// lands on the 6th row).
#[test]
fn the_desktop_menu_is_walked_with_the_arrow_keys_and_acts_on_the_row_it_stands_on() {
    seeddesk_test_seal::seal_test!();
    let mut session = one_display();
    let display = session.layout()[0];
    let bare = point(
        f64::from(display.x + display.width - 80),
        f64::from(display.y + 100),
    );
    assert_eq!(desktop_menu_rows(&mut session), Vec::<String>::new());

    session.secondary_click(bare);
    assert_eq!(
        desktop_menu_rows(&mut session),
        DESKTOP_MENU,
        "a secondary press on the bare desktop did not open its menu with every row in order"
    );
    session.tap(keys::ESCAPE);
    assert_eq!(
        desktop_menu_rows(&mut session),
        Vec::<String>::new(),
        "Escape left the desktop menu standing"
    );
    assert!(!settings_panel(&mut session));

    session.secondary_click(bare);
    for _ in 0..DESKTOP_MENU.len() {
        session.tap(keys::DOWN);
    }
    assert_eq!(
        desktop_menu_rows(&mut session),
        DESKTOP_MENU,
        "walking the rows put the desktop menu away"
    );
    session.tap(keys::ENTER);
    assert_eq!(
        desktop_menu_rows(&mut session),
        Vec::<String>::new(),
        "the desktop menu stayed standing after its row acted"
    );
    assert!(
        settings_panel(&mut session),
        "the sixth Down did not stand on Displays & Power, or Enter did not open it"
    );
}
