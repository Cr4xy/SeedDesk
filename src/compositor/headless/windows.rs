//! What the desktop does with windows, end to end on a headless session: a
//! program's own maximize and minimize controls, a title bar it draws handing
//! a press to the desktop as a move, the arrow-key ladder, the window
//! switcher, the keyboard following a window opened over another and back,
//! the menu a program's bar place opens, and windows kept on the virtual
//! desktop they belong to.
//!
//! These are the broker's and the generation's halves of what the full VM
//! layer's `mutator-shell` case exercised with a live Mutator and SeedTerm,
//! and of the window checks its `protocols` case ran with real terminals and
//! the VM's Wayland probe. Here a probe client stands in for each program and
//! says exactly what it asked for, so every step is asserted on what the
//! program was told — its configure, its keyboard, its pointer — and on the
//! desktop the broker adopted, rather than on the log lines and frames a
//! guest's programs left behind. What a frame shows, and what a real launch
//! or a real toolkit does, stays with the VM cases.

use super::probe::*;
use super::*;

const DESKTOP: (u16, u16) = (1280, 800);

fn start() -> HeadlessSession {
    HeadlessSession::start_single("Virtual-1", DESKTOP.0, DESKTOP.1)
}

fn size(rectangle: Rect) -> (i32, i32) {
    (rectangle.width, rectangle.height)
}

fn work_area(session: &mut HeadlessSession) -> Rect {
    let display = session.layout()[0];
    let inventory = session.inventory();
    let bar = logical(
        inventory
            .one("the bar", |node| {
                node.role == "bar" && node.label == "Menu bar"
            })
            .1,
    );
    Rect {
        height: bar.y - display.y,
        ..display
    }
}

fn bar_stands(session: &mut HeadlessSession) -> bool {
    !session
        .inventory()
        .all(|node| node.role == "bar" && node.label == "Menu bar")
        .is_empty()
}

fn bar_place(session: &mut HeadlessSession, label: &str) -> crate::model::Point {
    let inventory = session.inventory();
    centre(
        inventory
            .one(label, |node| {
                node.role == "window_button" && node.label == label
            })
            .1,
    )
}

fn record(session: &HeadlessSession, window: u64) -> &WindowRecord {
    session.window_record(window)
}

fn focused(session: &HeadlessSession) -> Option<u64> {
    session.runtime.wayland.focused_window
}

fn heard_the_pointer(probe: &Probe, window: usize) -> bool {
    probe.state.events.iter().any(|event| {
        matches!(
            event,
            ProbeEvent::PointerEnter { window: heard, .. }
            | ProbeEvent::PointerAt { window: heard, .. }
                if *heard == window
        )
    })
}

#[test]
fn a_programs_own_controls_maximize_put_away_and_bring_back_its_window() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut mutator = session.connect_as(ProbeIdentity::new("mutator", 1));
    let window = mutator.create_window_drawn_by(
        &mut session,
        "Mutator",
        (900, 600),
        ProbeDecorations::Program,
    );
    let id = session.window_id("Mutator");
    let floating = session.client_rectangle(id);
    let work = work_area(&mut session);
    assert_ne!(
        size(floating),
        size(work),
        "the window already fills the work area, so maximizing it proves nothing"
    );

    mutator.maximize(&mut session, window);
    let told = mutator.configure(window);
    assert_eq!(
        (told.width, told.height, told.maximized),
        (work.width, work.height, true),
        "the maximize control was not answered with the work area"
    );
    mutator.draw(&mut session, window);
    assert_eq!(session.client_rectangle(id), work);

    mutator.minimize(&mut session, window);
    session.roundtrip(&mut mutator);
    assert!(
        record(&session, id).mapped && !record(&session, id).presentation.shown,
        "minimizing unmapped the window or left it on the screen"
    );
    assert_ne!(
        focused(&session),
        Some(id),
        "a window put away kept the keyboard"
    );
    assert!(!mutator.configure(window).activated);
    assert!(!mutator.state.windows[window].close_requested);

    let place = bar_place(&mut session, "Mutator window");
    session.click(place);
    session.roundtrip(&mut mutator);
    assert!(
        record(&session, id).presentation.shown && session.in_front(id),
        "its place on the bar did not bring the window back in front"
    );
    assert_eq!(focused(&session), Some(id));
    assert!(mutator.has_keyboard(window));
    let told = mutator.configure(window);
    assert!(
        told.activated && told.maximized,
        "the window came back as something else: {told:?}"
    );

    mutator.unmaximize(&mut session, window);
    let told = mutator.configure(window);
    assert_eq!(
        (told.width, told.height, told.maximized),
        (floating.width, floating.height, false),
        "the maximized window was not handed back the size it was maximized from"
    );
    mutator.draw(&mut session, window);
    assert_eq!(session.client_rectangle(id), floating);
}

/// An untravelled title-bar move press on a maximized window leaves it filling the work area; on a
/// floating window the compositor owns the drag and suppresses client pointer events until button
/// release.
#[test]
fn a_title_bar_a_program_draws_hands_its_press_to_the_desktop_as_a_move() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut mutator = session.connect_as(ProbeIdentity::new("mutator", 1));
    let window = mutator.create_window_drawn_by(
        &mut session,
        "Mutator",
        (700, 500),
        ProbeDecorations::Program,
    );
    let id = session.window_id("Mutator");
    let floating = session.client_rectangle(id);
    let work = work_area(&mut session);
    mutator.maximize(&mut session, window);
    mutator.draw(&mut session, window);
    let maximized = mutator.state.windows[window].configures.len();

    session.move_pointer(point(f64::from(work.x) + 300.0, f64::from(work.y) + 10.0));
    session.button(true);
    session.roundtrip(&mut mutator);
    let press = mutator.last_press().expect("the press reached the program");
    mutator.begin_move(&mut session, window, press);
    session.advance(Duration::from_millis(500));
    session.button(false);
    session.roundtrip(&mut mutator);
    assert_eq!(
        session.client_rectangle(id),
        work,
        "one press on a maximized window's title bar took it off the work area"
    );
    assert_eq!(
        mutator.state.windows[window].configures.len(),
        maximized,
        "one press that never travelled told the maximized window something new"
    );

    mutator.unmaximize(&mut session, window);
    mutator.draw(&mut session, window);
    assert_eq!(session.client_rectangle(id), floating);

    let grab = point(f64::from(floating.x) + 200.0, f64::from(floating.y) + 10.0);
    session.move_pointer(grab);
    session.button(true);
    session.roundtrip(&mut mutator);
    let press = mutator.last_press().expect("the press reached the program");
    mutator.forget_events(&mut session);
    mutator.begin_move(&mut session, window, press);
    assert!(
        mutator
            .state
            .events
            .contains(&ProbeEvent::PointerLeave { window }),
        "the window whose program asked to be moved kept the pointer it had given up"
    );
    mutator.forget_events(&mut session);
    for step in 1..=10 {
        let travel = f64::from(step) / 10.0;
        session.move_pointer(point(grab.x + 150.0 * travel, grab.y + 80.0 * travel));
    }
    session.roundtrip(&mut mutator);
    assert_eq!(
        session.client_rectangle(id),
        Rect {
            x: floating.x + 150,
            y: floating.y + 80,
            ..floating
        },
        "the carried window did not travel exactly as far as the pointer"
    );
    assert!(
        !heard_the_pointer(&mutator, window),
        "the window the desktop was carrying was told about the pointer: {:?}",
        mutator.state.events
    );
    session.button(false);
    session.roundtrip(&mut mutator);
    assert!(
        heard_the_pointer(&mutator, window),
        "the window the desktop had carried never heard the pointer again"
    );
}

#[test]
fn super_and_the_arrow_keys_arrange_the_focused_window() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut mutator = session.connect_as(ProbeIdentity::new("mutator", 1));
    let window = mutator.create_window_drawn_by(
        &mut session,
        "Mutator",
        (900, 600),
        ProbeDecorations::Program,
    );
    let id = session.window_id("Mutator");
    let floating = session.client_rectangle(id);
    session.click(middle(floating));
    session.roundtrip(&mut mutator);
    assert!(mutator.has_keyboard(window));
    let work = work_area(&mut session);
    let screen = session.layout()[0];

    for (arrow, wanted, maximized, fullscreen, bar) in [
        (
            keys::LEFT,
            (work.width / 2, work.height),
            false,
            false,
            true,
        ),
        (
            keys::UP,
            (work.width / 2, work.height / 2),
            false,
            false,
            true,
        ),
        (keys::UP, size(work), true, false, true),
        (keys::UP, size(screen), false, true, false),
        (keys::DOWN, size(work), true, false, true),
        (keys::DOWN, size(floating), false, false, true),
    ] {
        session.chord(&[keys::LEFT_META], arrow);
        session.roundtrip(&mut mutator);
        let told = mutator.configure(window);
        assert_eq!(
            ((told.width, told.height), told.maximized, told.fullscreen),
            (wanted, maximized, fullscreen),
            "Super and arrow {arrow} told the window {told:?}"
        );
        mutator.draw(&mut session, window);
        assert_eq!(
            bar_stands(&mut session),
            bar,
            "the bar {} a window given the whole screen",
            if bar {
                "stayed away after"
            } else {
                "stood across"
            }
        );
    }
    assert_eq!(
        session.client_rectangle(id),
        floating,
        "the window was not handed back the rectangle it was arranged from"
    );
}

#[test]
fn alt_and_tab_walk_the_windows_and_switch_on_release() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut mutator = session.connect_as(ProbeIdentity::new("mutator", 1));
    let mutator_window = mutator.create_window_drawn_by(
        &mut session,
        "Mutator",
        (900, 600),
        ProbeDecorations::Program,
    );
    let mutator_id = session.click_window_titled("Mutator");
    let mut terminal = session.connect_as(ProbeIdentity::new("seedterm", 2));
    let terminal_window = terminal.create_window(&mut session, "Terminal", (600, 400), None);
    let terminal_id = session.window_id("Terminal");
    session.raise("Terminal");
    session.click_window(terminal_id);
    session.roundtrip(&mut terminal);
    session.roundtrip(&mut mutator);
    assert!(terminal.has_keyboard(terminal_window));
    assert!(!mutator.has_keyboard(mutator_window));

    for (walked, walked_probe, walked_window) in [
        (mutator_id, &mut mutator, mutator_window),
        (terminal_id, &mut terminal, terminal_window),
    ] {
        walked_probe.forget_events(&mut session);
        let before = focused(&session);
        session.key(keys::ALT, true);
        session.tap(keys::TAB);
        let inventory = session.inventory();
        assert_eq!(
            inventory
                .all(|node| node.role == "panel" && node.label == "Window switcher")
                .len(),
            1,
            "holding Alt and tapping Tab drew no window switcher"
        );
        session.roundtrip(walked_probe);
        assert_eq!(
            focused(&session),
            before,
            "the switcher moved the keyboard while Alt was still held"
        );
        assert!(!walked_probe.has_keyboard(walked_window));
        session.key(keys::ALT, false);
        session.roundtrip(walked_probe);
        assert_eq!(
            focused(&session),
            Some(walked),
            "letting Alt go did not switch"
        );
        assert!(walked_probe.has_keyboard(walked_window));
        assert!(session.in_front(walked), "the walked window was not raised");
        let inventory = session.inventory();
        assert!(
            inventory
                .all(|node| node.role == "panel" && node.label == "Window switcher")
                .is_empty(),
            "the switcher stayed after the walk ended"
        );
    }
}

#[test]
fn the_keyboard_follows_a_window_opened_over_another_and_comes_back() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut mutator = session.connect_as(ProbeIdentity::new("mutator", 1));
    // A wide, short Mutator under a narrower, taller terminal: the terminal
    // stands across the Mutator's top edge, and leaves both its ends exposed.
    let mutator_window = mutator.create_window_drawn_by(
        &mut session,
        "Mutator",
        (1000, 300),
        ProbeDecorations::Program,
    );
    let mutator_id = session.window_id("Mutator");
    let below = session.client_rectangle(mutator_id);
    session.click(middle(below));
    session.roundtrip(&mut mutator);
    assert!(mutator.has_keyboard(mutator_window));

    session.click(middle(below));
    session.roundtrip(&mut mutator);
    let press = mutator.last_press().expect("the press reached the Mutator");
    let token = mutator.activation_token(&mut session, mutator_window, press);
    let mut terminal = session.connect_as(ProbeIdentity::new("seedterm", 2));
    let terminal_window =
        terminal.create_unmapped_window(&mut session, "Terminal", (500, 400), None);
    terminal.activate(&mut session, terminal_window, &token);
    terminal.draw(&mut session, terminal_window);
    session.roundtrip(&mut mutator);
    let terminal_id = session.window_id("Terminal");
    assert!(
        terminal.has_keyboard(terminal_window) && terminal.configure(terminal_window).activated,
        "the covering terminal did not take both activation and the keyboard"
    );
    assert!(!mutator.has_keyboard(mutator_window) && !mutator.configure(mutator_window).activated);
    terminal.forget_events(&mut session);
    session.tap(keys::L);
    session.roundtrip(&mut terminal);
    session.roundtrip(&mut mutator);
    assert_eq!(terminal.keys(), [(keys::L, true), (keys::L, false)]);
    assert!(
        !mutator.keys().contains(&(keys::L, true)),
        "a key reached the window the terminal took the keyboard from"
    );

    let covering = session.client_rectangle(terminal_id);
    let exposed = point(f64::from(below.x) + 40.0, middle(below).y);
    assert!(
        f64::from(covering.x) > exposed.x + 40.0,
        "the terminal {covering:?} covers the end of the Mutator the check presses at {exposed:?}"
    );
    mutator.forget_events(&mut session);
    session.click(exposed);
    session.roundtrip(&mut mutator);
    session.roundtrip(&mut terminal);
    assert!(
        mutator.last_press().is_some(),
        "the press on the exposed strip never reached the Mutator"
    );
    assert!(
        mutator.has_keyboard(mutator_window) && mutator.configure(mutator_window).activated,
        "the press on the exposed Mutator did not hand back activation and the keyboard"
    );
    assert!(!terminal.has_keyboard(terminal_window));
    assert!(
        session.in_front(mutator_id),
        "the refocused Mutator was not raised over the terminal that covered it"
    );

    let title_bar = point(middle(covering).x, f64::from(covering.y) - 10.0);
    assert!(
        title_bar.y < f64::from(below.y),
        "the terminal's title bar at {title_bar:?} is not above the Mutator's top edge {}",
        below.y
    );
    session.click(title_bar);
    session.roundtrip(&mut terminal);
    session.roundtrip(&mut mutator);
    assert!(
        terminal.has_keyboard(terminal_window) && terminal.configure(terminal_window).activated,
        "a press on the covering terminal's title bar did not take the keyboard back"
    );
    assert!(!mutator.has_keyboard(mutator_window) && !mutator.configure(mutator_window).activated);

    terminal.close_window(&mut session, terminal_window);
    terminal.disconnect(&mut session);
    session.roundtrip(&mut mutator);
    assert!(
        mutator.has_keyboard(mutator_window) && mutator.configure(mutator_window).activated,
        "closing the covering terminal did not return the keyboard to the Mutator"
    );
    assert_eq!(focused(&session), Some(mutator_id));
}

/// Closing a grouped bar button's windows sends one close request per client response until none
/// remain.
#[test]
fn a_bar_place_standing_for_several_windows_closes_every_one_of_them() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut files = session.connect_as(ProbeIdentity::new("file-explorer", 1));
    let first = files.create_window_of(&mut session, "Files", "Files", (600, 400));
    let second = files.create_window_of(&mut session, "More files", "Files", (500, 300));
    session.roundtrip(&mut files);
    let place = bar_place(&mut session, "Files window");

    session.secondary_click(place);
    let inventory = session.inventory();
    let (menu, _) = inventory.one("the bar place's menu", |node| node.role == "menu");
    let (_, close_all) = inventory.one("the entry closing every window", |node| {
        node.role == "menu_item" && node.label == "Close all" && inventory.descends_from(node, menu)
    });
    let close_all = centre(close_all);
    session.click(close_all);
    session.roundtrip(&mut files);
    let asked = |files: &Probe| {
        [first, second]
            .into_iter()
            .filter(|window| files.state.windows[*window].close_requested)
            .collect::<Vec<_>>()
    };
    let first_asked = asked(&files);
    // A responsiveness probe may supply another genuine generation answer
    // before this client round trip ends. The generation queue tests pin one
    // ask per answer; here each original must receive exactly one real ask.
    assert!(
        !first_asked.is_empty(),
        "the selected group was never asked to close"
    );
    files.close_window(&mut session, first_asked[0]);
    session.roundtrip(&mut files);
    let both = asked(&files);
    assert_eq!(
        both.len(),
        2,
        "the window left after the first answer was never asked to close"
    );
    assert_eq!(files.state.windows[first].close_requests, 1);
    assert_eq!(files.state.windows[second].close_requests, 1);
    let last = *both
        .iter()
        .find(|window| **window != first_asked[0])
        .unwrap();
    files.close_window(&mut session, last);
    assert!(
        session
            .runtime
            .wayland
            .windows
            .iter()
            .all(|record| !record.shell.alive()),
        "a window of the program is still standing"
    );
}

#[test]
fn a_virtual_desktop_shows_and_focuses_only_its_own_windows() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut first = session.connect_as(ProbeIdentity::new("seedterm", 1));
    let first_window = first.create_window(&mut session, "Terminal", (600, 400), None);
    let first_id = session.click_window_titled("Terminal");
    session.roundtrip(&mut first);
    assert!(first.has_keyboard(first_window));

    session.chord(&[keys::LEFT_META], keys::F2);
    session.roundtrip(&mut first);
    assert!(
        record(&session, first_id).mapped && !record(&session, first_id).presentation.shown,
        "desktop 2 still shows desktop 1's window"
    );
    assert_ne!(focused(&session), Some(first_id));
    assert!(!first.has_keyboard(first_window));

    let mut second = session.connect_as(ProbeIdentity::new("seedterm", 2));
    let second_window = second.create_window(&mut session, "Second terminal", (500, 300), None);
    let second_id = session.click_window_titled("Second terminal");
    session.roundtrip(&mut second);
    assert!(second.has_keyboard(second_window));

    for (desktop, shown, hidden) in [
        (keys::F1, (&mut first, first_window, first_id), second_id),
        (keys::F2, (&mut second, second_window, second_id), first_id),
    ] {
        session.chord(&[keys::LEFT_META], desktop);
        let (probe, window, id) = shown;
        session.roundtrip(probe);
        assert!(
            record(&session, id).presentation.shown && !record(&session, hidden).presentation.shown,
            "a desktop showed a window of the other one"
        );
        assert_eq!(
            focused(&session),
            Some(id),
            "a desktop did not restore its own focused window"
        );
        assert!(probe.has_keyboard(window));
        probe.forget_events(&mut session);
        session.tap(keys::L);
        session.roundtrip(probe);
        assert_eq!(
            probe.keys(),
            [(keys::L, true), (keys::L, false)],
            "a key did not reach the focused window of the desktop shown"
        );
    }
    first.forget_events(&mut session);

    session.chord(&[keys::ALT], keys::F4);
    session.roundtrip(&mut second);
    assert!(second.state.windows[second_window].close_requested);
    second.close_window(&mut session, second_window);
    session.roundtrip(&mut first);
    assert!(
        !first.state.windows[first_window].close_requested,
        "closing desktop 2's window asked desktop 1's to close too"
    );
    assert!(
        !first.keys().contains(&(keys::F4, true)),
        "a key typed on desktop 2 reached desktop 1's window"
    );
    session.chord(&[keys::LEFT_META], keys::F1);
    session.roundtrip(&mut first);
    assert!(record(&session, first_id).presentation.shown);
    assert_eq!(focused(&session), Some(first_id));
    assert!(first.has_keyboard(first_window));
}

/// The generation claims 3- and 4-finger swipes from the broker to switch desktops on a full swipe
/// left, or leaves the desktop unchanged if the swipe is cancelled.
#[test]
fn a_claimed_three_finger_swipe_switches_to_the_next_desktop() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut first = session.connect_as(ProbeIdentity::new("seedterm", 1));
    let first_window = first.create_window(&mut session, "Terminal", (600, 400), None);
    let first_id = session.click_window_titled("Terminal");
    session.roundtrip(&mut first);
    assert!(first.has_keyboard(first_window));
    assert_eq!(session.runtime.wayland.claimed_swipe_fingers, [3, 4]);

    let swipe = |session: &mut HeadlessSession, cancelled: bool| {
        let (time, _) = session.input_time();
        session.inject(InputMessage::GestureSwipeBegin { fingers: 3, time });
        for _ in 0..10 {
            let (time, _) = session.input_time();
            session.inject(InputMessage::GestureSwipeUpdate {
                delta: point(-40.0, 0.0),
                time,
            });
        }
        let (time, _) = session.input_time();
        session.inject(InputMessage::GestureSwipeEnd { cancelled, time });
        session.advance_through_wakes(Duration::from_secs(1));
    };
    swipe(&mut session, true);
    session.roundtrip(&mut first);
    assert!(
        record(&session, first_id).presentation.shown,
        "a given-up swipe switched desktops"
    );
    assert_eq!(focused(&session), Some(first_id));
    assert!(!session.runtime.wayland.desktop_swipe);

    swipe(&mut session, false);
    session.roundtrip(&mut first);
    assert!(
        record(&session, first_id).mapped && !record(&session, first_id).presentation.shown,
        "the swipe did not bring in the next desktop"
    );
    assert_ne!(focused(&session), Some(first_id));
    assert!(!first.has_keyboard(first_window));
}

/// Moving is desktop policy, not a client close/relaunch. The same connection
/// and canonical windows survive hiding, a real worker replacement, and return.
#[test]
fn moving_a_window_family_keeps_its_clients_and_membership_across_reload() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut app = session.connect_as(ProbeIdentity::new("seedterm", 1));
    let independent = app.create_window(&mut session, "Independent", (450, 300), None);
    let independent_id = session.window_id("Independent");
    let parent = app.create_window(&mut session, "Parent", (600, 400), None);
    let parent_id = session.window_id("Parent");
    let dialog = app.create_window(&mut session, "Dialog", (300, 200), Some(parent));
    let dialog_id = session.click_window_titled("Dialog");
    session.roundtrip(&mut app);
    assert!(app.has_keyboard(dialog));
    let geometry = [
        (parent_id, record(&session, parent_id).rectangle),
        (dialog_id, record(&session, dialog_id).rectangle),
    ];
    let connection = record(&session, parent_id).client_connection;
    let count = session.runtime.wayland.windows.len();

    session.chord(&[keys::LEFT_META, keys::LEFT_SHIFT], keys::F2);
    session.roundtrip(&mut app);
    for (id, rectangle) in geometry {
        let window = record(&session, id);
        assert!(window.mapped && !window.presentation.shown);
        assert_eq!(window.rectangle, rectangle);
        assert_eq!(window.client_connection, connection);
    }
    assert!(record(&session, independent_id).presentation.shown);
    assert_eq!(focused(&session), Some(independent_id));
    assert!(app.has_keyboard(independent));
    assert!(
        !app.state.windows[parent].close_requested && !app.state.windows[dialog].close_requested
    );
    app.forget_events(&mut session);
    session.tap(keys::L);
    session.roundtrip(&mut app);
    assert_eq!(app.keys(), [(keys::L, true), (keys::L, false)]);

    let old_worker = session.generation_process_id();
    let candidate = session.reload_canonical_generation("workspace-move", "workspace-move");
    session.roundtrip(&mut app);
    assert_ne!(session.generation_process_id(), old_worker);
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_eq!(session.runtime.wayland.windows.len(), count);
    assert!(record(&session, independent_id).presentation.shown);
    assert!(!record(&session, parent_id).presentation.shown);
    assert!(!record(&session, dialog_id).presentation.shown);

    session.chord(&[keys::LEFT_META], keys::F2);
    session.roundtrip(&mut app);
    assert!(!record(&session, independent_id).presentation.shown);
    for (id, rectangle) in geometry {
        assert!(record(&session, id).presentation.shown);
        assert_eq!(record(&session, id).rectangle, rectangle);
        assert_eq!(record(&session, id).client_connection, connection);
    }
    assert!(app.has_keyboard(dialog));
    app.forget_events(&mut session);
    session.tap(keys::L);
    session.roundtrip(&mut app);
    assert_eq!(app.keys(), [(keys::L, true), (keys::L, false)]);
}

#[test]
fn precommit_presentation_requests_survive_first_map_and_are_consumed_once() {
    seeddesk_test_seal::seal_test!();
    use WindowStateRequest::{Fullscreen, Maximize, Unfullscreen, Unmaximize};
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("initial-state-probe", 701));
    for (title, requests, maximized, fullscreen) in [
        ("Initial maximized", vec![Maximize], true, false),
        ("Initial fullscreen", vec![Fullscreen], false, true),
        ("Initial both", vec![Maximize, Fullscreen], false, true),
        (
            "Initial cancellations",
            vec![Maximize, Fullscreen, Unmaximize, Unfullscreen],
            false,
            false,
        ),
    ] {
        let window = client.create_window_with_initial_requests(&mut session, title, &requests);
        let id = session.window_id(title);
        let told = client.configure(window);
        assert_eq!(
            (told.maximized, told.fullscreen),
            (maximized, fullscreen),
            "{title}"
        );
        assert!(
            !record(&session, id).initial_maximized && !record(&session, id).initial_fullscreen
        );
        if requests == [Maximize, Fullscreen] {
            client.unset_fullscreen(&mut session, window);
            assert!(
                client.configure(window).maximized,
                "fullscreen remembers the initial maximize request"
            );
        }
        client.unset_fullscreen(&mut session, window);
        client.unmaximize(&mut session, window);
        client.draw(&mut session, window);
        let told = client.configure(window);
        assert!(
            !told.fullscreen && !told.maximized,
            "another buffer cannot replay a consumed initial request"
        );
    }
}

#[test]
fn a_background_fullscreen_client_does_not_take_the_keyboard() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("background-fullscreen", 702));
    let background =
        client.create_window(&mut session, "Background presentation", (400, 300), None);
    let foreground = client.create_window(&mut session, "Typing recipient", (420, 320), None);
    let foreground_id = session.click_window_titled("Typing recipient");
    session.roundtrip(&mut client);
    assert_eq!(session.runtime.wayland.focused_window, Some(foreground_id));
    client.forget_events(&mut session);
    client.set_fullscreen(&mut session, background);
    assert!(client.configure(background).fullscreen);
    assert_eq!(session.runtime.wayland.focused_window, Some(foreground_id));
    session.tap(keys::ESCAPE);
    session.roundtrip(&mut client);
    assert!(
        client.state.surface_events.iter().any(|event| matches!(event,
        ProbeSurfaceEvent::Key { surface: Some(ProbeSurface::Window(window)), key: keys::ESCAPE, pressed: true } if *window == foreground))
    );
    assert!(!client.state.surface_events.iter().any(|event| matches!(event,
        ProbeSurfaceEvent::Key { surface: Some(ProbeSurface::Window(window)), key: keys::ESCAPE, .. } if *window == background)));
}

#[test]
fn activating_and_maximizing_a_minimized_window_in_one_dispatch_maximizes_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut mutator = session.connect_as(ProbeIdentity::new("mutator", 703));
    let mutator_window = mutator.create_window_drawn_by(
        &mut session,
        "Mutator",
        (900, 600),
        ProbeDecorations::Program,
    );
    let mutator_id = session.window_id("Mutator");
    let mut notepad = session.connect_as(ProbeIdentity::new("notepad", 704));
    let notepad_window = notepad.create_window_drawn_by(
        &mut session,
        "Notepad — Mutator (Temporary window)",
        (960, 680),
        ProbeDecorations::Desktop,
    );
    let notepad_id = session.window_id("Notepad — Mutator (Temporary window)");
    assert!(!record(&session, notepad_id).presentation.maximized);

    notepad.minimize(&mut session, notepad_window);
    assert!(!record(&session, notepad_id).presentation.shown);

    let mutator_area = session.client_rectangle(mutator_id);
    session.click(middle(mutator_area));
    session.roundtrip(&mut mutator);
    let press = mutator.last_press().expect("the press reached the Mutator");
    let token = mutator.activation_token(&mut session, mutator_window, press);

    notepad.activate_and_maximize(&mut session, notepad_window, &token);
    let told = notepad.configure(notepad_window);
    assert!(record(&session, notepad_id).presentation.shown);
    assert!(record(&session, notepad_id).presentation.maximized);
    assert!(told.activated);
    assert!(told.maximized);
    assert_eq!(session.runtime.wayland.focused_window, Some(notepad_id));
}
