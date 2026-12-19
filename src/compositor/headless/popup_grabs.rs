//! Which menus may take the keyboard with an explicit popup grab: one opened
//! by the latest press its own client received, or one nested in the grab
//! that client already holds. Any other grab is refused, its menu dismissed,
//! and typing keeps reaching the window it was reaching. A popup nested beyond
//! the popup depth limit is dismissed as it is made and never takes the seat.
//! A press counts for the client it actually reached, whichever way it got
//! there: past a menu it closed, kept while a program was starting, or a later
//! finger to the window the first finger touched. A program with no keyboard
//! or pointer of its own hears nothing of those devices' presses.

use super::private_bus::{launch_terminal, start_with_a_terminal};
use super::probe::*;
use super::*;

const MENU: (i32, i32) = (200, 120);
const F10: u32 = 68;

fn start() -> HeadlessSession {
    HeadlessSession::start_default()
}

fn anchor(x: i32, y: i32) -> Rect {
    Rect {
        x,
        y,
        width: 1,
        height: 1,
    }
}

/// Whether `popup` was ever told it holds the keyboard, dismissed since or not.
fn was_given_the_keyboard(client: &Probe, popup: usize) -> bool {
    client
        .state
        .surface_events
        .contains(&ProbeSurfaceEvent::KeyboardEnter(ProbeSurface::Popup(
            popup,
        )))
}

fn holds_the_keyboard(client: &Probe, popup: usize) -> bool {
    !client.state.popups[popup].dismissed && was_given_the_keyboard(client, popup)
}

fn keys_received(client: &Probe) -> Vec<(Option<ProbeSurface>, u32, bool)> {
    client
        .state
        .surface_events
        .iter()
        .filter_map(|event| match event {
            ProbeSurfaceEvent::Key {
                surface,
                key,
                pressed,
            } => Some((*surface, *key, *pressed)),
            _ => None,
        })
        .collect()
}

fn touch_down_at(session: &mut HeadlessSession, slot: u32, at: crate::model::Point) {
    let output = session.layout()[0];
    session.touch_down(
        slot,
        "Virtual-1",
        (
            (at.x - f64::from(output.x)) / f64::from(output.width),
            (at.y - f64::from(output.y)) / f64::from(output.height),
        ),
    );
}

/// A corner of `behind` that neither `front` nor anything reaching `reach`
/// beyond its right and bottom edges covers.
fn uncovered_corner(behind: Rect, front: Rect, reach: (i32, i32)) -> crate::model::Point {
    let covered = |x: i32, y: i32| {
        x >= front.x
            && x < front.x + front.width + reach.0
            && y >= front.y
            && y < front.y + front.height + reach.1
    };
    let (left, top) = (behind.x + 5, behind.y + 5);
    let (right, bottom) = (behind.x + behind.width - 6, behind.y + behind.height - 6);
    let (x, y) = [(left, top), (right, top), (left, bottom), (right, bottom)]
        .into_iter()
        .find(|(x, y)| !covered(*x, *y))
        .expect("the front window covers every corner of the window behind");
    point(f64::from(x), f64::from(y))
}

/// Every serial the seat gave out strictly between `before` and `after`, two
/// presses `client` heard, opens none of the menus of its `window`.
fn assert_unheard_serials_open_no_menu(
    session: &mut HeadlessSession,
    client: &mut Probe,
    window: usize,
    before: u32,
    after: u32,
) {
    let between = after.wrapping_sub(before);
    assert!(
        (2..32).contains(&between),
        "the seat gave out {between} serials around one press"
    );
    for serial in before.wrapping_add(1)..after {
        let menu = client.create_popup_on(
            session,
            ProbeSurface::Window(window),
            anchor(10, 10),
            MENU,
            Some(serial),
        );
        assert!(
            !was_given_the_keyboard(client, menu) && client.state.popups[menu].dismissed,
            "serial {serial}, which the program never heard, opened its menu"
        );
    }
}

fn assert_refused(
    session: &mut HeadlessSession,
    menus: &mut Probe,
    popup: usize,
    typist: &mut Probe,
    typist_window: usize,
) {
    let typist_id = session.window_id("Typist");
    // Not even for a moment: the keyboard is never handed to the menu and
    // then taken back, which would already have let it read a key.
    assert!(
        !was_given_the_keyboard(menus, popup),
        "the refused menu was given the keyboard"
    );
    assert!(
        menus.state.popups[popup].dismissed,
        "the menu was not dismissed"
    );
    assert!(!session.runtime.wayland.keyboard.is_grabbed());
    assert!(!session.runtime.wayland.pointer.is_grabbed());
    assert_eq!(session.runtime.wayland.focused_window, Some(typist_id));
    menus.forget_events(session);
    typist.forget_events(session);
    session.tap(keys::L);
    session.roundtrip(typist);
    session.roundtrip(menus);
    assert_eq!(
        keys_received(typist),
        [
            (Some(ProbeSurface::Window(typist_window)), keys::L, true),
            (Some(ProbeSurface::Window(typist_window)), keys::L, false),
        ]
    );
    assert!(keys_received(menus).is_empty());
}

#[test]
fn a_menu_bar_opens_from_its_click_nests_submenus_and_reuses_the_click_after_keys() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("menu-bar", 1));
    let window = client.create_window(&mut session, "Menu bar", (600, 400), None);
    let rectangle = session.client_rectangle(session.window_id("Menu bar"));
    session.click(middle(rectangle));
    session.roundtrip(&mut client);
    let click = client.last_press().expect("the window received its click");
    let file = client.create_popup_on(
        &mut session,
        ProbeSurface::Window(window),
        anchor(10, 10),
        MENU,
        Some(click),
    );
    assert!(holds_the_keyboard(&client, file));
    // A submenu nests in the grab its own menu holds, whatever it names.
    let recent = client.create_popup_on(
        &mut session,
        ProbeSurface::Popup(file),
        anchor(MENU.0 - 1, 20),
        MENU,
        Some(click.wrapping_add(1_000)),
    );
    assert!(holds_the_keyboard(&client, recent));
    client.forget_events(&mut session);
    session.tap(keys::DOWN);
    session.roundtrip(&mut client);
    assert_eq!(
        keys_received(&client),
        [
            (Some(ProbeSurface::Popup(recent)), keys::DOWN, true),
            (Some(ProbeSurface::Popup(recent)), keys::DOWN, false),
        ]
    );
    // The pointer drifts onto the next menu of the bar. GTK 3 closes the open
    // ones and opens that menu naming the click it all began with, after the
    // keys above and however long ago that click was.
    client.close_popup(&mut session, recent);
    client.close_popup(&mut session, file);
    session.advance(Duration::from_secs(60));
    let edit = client.create_popup_on(
        &mut session,
        ProbeSurface::Window(window),
        anchor(80, 10),
        MENU,
        Some(click),
    );
    assert!(holds_the_keyboard(&client, edit));
    assert!(session.runtime.wayland.keyboard.is_grabbed());
    client.disconnect(&mut session);
}

#[test]
fn a_key_opens_a_menu_with_its_press_after_it_came_back_up_or_with_its_release() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("menu-key", 1));
    let window = client.create_window(&mut session, "Menu key", (600, 400), None);
    let rectangle = session.client_rectangle(session.window_id("Menu key"));
    session.click(middle(rectangle));
    session.roundtrip(&mut client);
    let click = client.last_press().expect("the window received its click");
    session.tap(keys::A);
    session.roundtrip(&mut client);
    let press = client.last_key_serial(keys::A, true).expect("a key press");
    let release = client
        .last_key_serial(keys::A, false)
        .expect("a key release");
    assert!(press != click && release != click && press != release);
    // The menu asks with the press, and the key is already back up.
    let menu = client.create_popup_on(
        &mut session,
        ProbeSurface::Window(window),
        anchor(10, 10),
        MENU,
        Some(press),
    );
    assert!(holds_the_keyboard(&client, menu));
    client.close_popup(&mut session, menu);
    let menu = client.create_popup_on(
        &mut session,
        ProbeSurface::Window(window),
        anchor(10, 10),
        MENU,
        Some(release),
    );
    assert!(holds_the_keyboard(&client, menu));
    client.disconnect(&mut session);
}

#[test]
fn a_touch_opens_a_menu_with_its_touch_down() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("menu-touch", 1));
    let window = client.create_window(&mut session, "Menu touch", (600, 400), None);
    let at = middle(session.client_rectangle(session.window_id("Menu touch")));
    touch_down_at(&mut session, 1, at);
    session.roundtrip(&mut client);
    let touch = client
        .last_touch_down()
        .expect("the window received the touch");
    session.touch_up(1);
    session.roundtrip(&mut client);
    let menu = client.create_popup_on(
        &mut session,
        ProbeSurface::Window(window),
        anchor(10, 10),
        MENU,
        Some(touch),
    );
    assert!(holds_the_keyboard(&client, menu));
    client.disconnect(&mut session);
}

/// Touch gestures bind all fingers to the first finger's window, so only that window (not the one
/// physically under the second finger) receives the second touch serial and may grab a popup with
/// it.
#[test]
fn a_second_finger_counts_for_the_window_the_first_finger_touched() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut behind = session.connect_as(ProbeIdentity::new("behind", 1));
    let behind_window = behind.create_window(&mut session, "Behind", (1000, 600), None);
    let mut front = session.connect_as(ProbeIdentity::new("front", 2));
    let front_window = front.create_window(&mut session, "Front", (300, 200), None);
    session.raise("Front");
    let front_rectangle = session.client_rectangle(session.window_id("Front"));
    let behind_rectangle = session.client_rectangle(session.window_id("Behind"));
    let corner = uncovered_corner(behind_rectangle, front_rectangle, (0, 0));

    touch_down_at(&mut session, 1, middle(front_rectangle));
    session.roundtrip(&mut front);
    let first = front
        .last_touch_down()
        .expect("the front window received the first finger");
    assert_eq!(
        session
            .runtime
            .wayland
            .touch_focus_at(corner)
            .map(|(surface, _)| surface),
        Some(session.window_surface("Behind")),
        "the second finger would not land on the window behind"
    );
    touch_down_at(&mut session, 2, corner);
    session.roundtrip(&mut front);
    session.roundtrip(&mut behind);
    let second = front
        .last_touch_down()
        .expect("the front window received a touch");
    assert_ne!(
        second, first,
        "the second finger did not reach the window the first one touched"
    );
    assert!(
        behind.last_touch_down().is_none(),
        "the window under the second finger heard it"
    );
    session.touch_up(2);
    session.touch_up(1);
    session.roundtrip(&mut front);
    session.roundtrip(&mut behind);

    let refused = behind.create_popup_on(
        &mut session,
        ProbeSurface::Window(behind_window),
        anchor(10, 10),
        MENU,
        Some(second),
    );
    assert!(
        !was_given_the_keyboard(&behind, refused) && behind.state.popups[refused].dismissed,
        "the window under the second finger opened its menu with it"
    );
    let menu = front.create_popup_on(
        &mut session,
        ProbeSurface::Window(front_window),
        anchor(10, 10),
        MENU,
        Some(second),
    );
    assert!(
        holds_the_keyboard(&front, menu),
        "the window the second finger reached could not open its menu with it"
    );
    behind.disconnect(&mut session);
    front.disconnect(&mut session);
}

#[test]
fn a_key_a_program_without_a_keyboard_never_heard_opens_no_menu() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("keyless", 1));
    let window = client.create_window(&mut session, "Keyless", (600, 400), None);
    client.release_keyboard(&mut session);
    let at = middle(session.client_rectangle(session.window_id("Keyless")));
    session.click(at);
    session.roundtrip(&mut client);
    let before = client.last_press().expect("the window received its click");
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(session.window_id("Keyless"))
    );
    session.tap(F10);
    session.click(at);
    session.roundtrip(&mut client);
    let after = client
        .last_press()
        .expect("the window received its second click");
    assert!(keys_received(&client).is_empty());
    assert_unheard_serials_open_no_menu(&mut session, &mut client, window, before, after);
    let menu = client.create_popup_on(
        &mut session,
        ProbeSurface::Window(window),
        anchor(10, 10),
        MENU,
        Some(after),
    );
    assert!(!client.state.popups[menu].dismissed);
    assert!(session.runtime.wayland.keyboard.is_grabbed());
    client.disconnect(&mut session);
}

#[test]
fn a_click_a_program_without_a_pointer_never_heard_opens_no_menu() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("pointerless", 1));
    let window = client.create_window(&mut session, "Pointerless", (600, 400), None);
    client.release_pointer(&mut session);
    let at = middle(session.client_rectangle(session.window_id("Pointerless")));
    session.tap(keys::A);
    session.roundtrip(&mut client);
    let before = client
        .last_key_serial(keys::A, false)
        .expect("the window received its key");
    session.click(at);
    session.tap(keys::L);
    session.roundtrip(&mut client);
    let after = client
        .last_key_serial(keys::L, true)
        .expect("the window received its second key");
    assert!(client.last_press().is_none(), "the program heard the click");
    assert_unheard_serials_open_no_menu(&mut session, &mut client, window, before, after);
    let menu = client.create_popup_on(
        &mut session,
        ProbeSurface::Window(window),
        anchor(10, 10),
        MENU,
        Some(after),
    );
    assert!(holds_the_keyboard(&client, menu));
    client.disconnect(&mut session);
}

#[test]
fn a_background_client_naming_a_serial_of_its_choice_cannot_take_the_keyboard() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut menus = session.connect_as(ProbeIdentity::new("background", 1));
    let background = menus.create_window(&mut session, "Background", (400, 300), None);
    let mut typist = session.connect_as(ProbeIdentity::new("typist", 2));
    let typist_window = typist.create_window(&mut session, "Typist", (400, 300), None);
    session.raise("Typist");
    session.tap(keys::A);
    session.roundtrip(&mut typist);
    let typed = typist.last_key_serial(keys::A, false).expect("typing");
    for serial in [1, typed.wrapping_add(1), u32::MAX] {
        let popup = menus.create_popup_on(
            &mut session,
            ProbeSurface::Window(background),
            anchor(10, 10),
            MENU,
            Some(serial),
        );
        assert_refused(&mut session, &mut menus, popup, &mut typist, typist_window);
    }
    menus.disconnect(&mut session);
    typist.disconnect(&mut session);
}

#[test]
fn a_press_delivered_to_another_client_opens_no_menu() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut menus = session.connect_as(ProbeIdentity::new("background", 1));
    let background = menus.create_window(&mut session, "Background", (400, 300), None);
    let mut typist = session.connect_as(ProbeIdentity::new("typist", 2));
    let typist_window = typist.create_window(&mut session, "Typist", (400, 300), None);
    session.raise("Typist");
    let rectangle = session.client_rectangle(session.window_id("Typist"));
    session.click(middle(rectangle));
    session.tap(keys::A);
    session.roundtrip(&mut typist);
    let foreign = [
        typist.last_press().expect("the typist's click"),
        typist.last_key_serial(keys::A, true).expect("a key press"),
        typist
            .last_key_serial(keys::A, false)
            .expect("a key release"),
    ];
    for serial in foreign {
        let popup = menus.create_popup_on(
            &mut session,
            ProbeSurface::Window(background),
            anchor(10, 10),
            MENU,
            Some(serial),
        );
        assert_refused(&mut session, &mut menus, popup, &mut typist, typist_window);
    }
    let menu = typist.create_popup_on(
        &mut session,
        ProbeSurface::Window(typist_window),
        anchor(10, 10),
        MENU,
        Some(foreign[0]),
    );
    assert!(holds_the_keyboard(&typist, menu));
    menus.disconnect(&mut session);
    typist.disconnect(&mut session);
}

#[test]
fn a_popup_beyond_the_depth_limit_is_dismissed_and_never_takes_the_keyboard() {
    seeddesk_test_seal::seal_test!();
    // The limit Smithay's xdg shell applies, counting popups from the window.
    const LIMIT: usize = 256;
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("deep-menus", 1));
    let window = client.create_window(&mut session, "Deep menus", (600, 400), None);
    let rectangle = session.client_rectangle(session.window_id("Deep menus"));
    session.click(middle(rectangle));
    session.roundtrip(&mut client);
    let click = client.last_press().expect("the window received its click");
    let chain = client.open_popup_chain(&mut session, ProbeSurface::Window(window), LIMIT + 1);
    let dismissed = chain
        .iter()
        .filter(|popup| client.state.popups[**popup].dismissed)
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(dismissed, [chain[LIMIT]]);
    client.grab_popup(&mut session, chain[LIMIT], click);
    assert!(
        !was_given_the_keyboard(&client, chain[LIMIT]),
        "the popup beyond the limit was given the keyboard"
    );
    assert!(!session.runtime.wayland.keyboard.is_grabbed());
    client.forget_events(&mut session);
    session.tap(keys::L);
    session.roundtrip(&mut client);
    assert_eq!(
        keys_received(&client),
        [
            (Some(ProbeSurface::Window(window)), keys::L, true),
            (Some(ProbeSurface::Window(window)), keys::L, false),
        ]
    );
    client.grab_popup(&mut session, chain[LIMIT - 1], click);
    assert!(holds_the_keyboard(&client, chain[LIMIT - 1]));
    client.disconnect(&mut session);
    assert!(session.broker_running());
}

/// Refusing an invalid grab on an open menu dismisses it and unwinds its grab to the parent menu
/// (or window, freeing seat grabs); a popup later parented to a dismissed menu nests in no grab.
#[test]
fn a_repeated_grab_naming_no_press_ends_the_grab_its_dismissed_menu_held() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("regrab", 1));
    let window = client.create_window(&mut session, "Regrab", (600, 400), None);
    let rectangle = session.client_rectangle(session.window_id("Regrab"));
    session.click(middle(rectangle));
    session.roundtrip(&mut client);
    let click = client.last_press().expect("the window received its click");
    let invented = click.wrapping_add(1_000);
    let file = client.create_popup_on(
        &mut session,
        ProbeSurface::Window(window),
        anchor(10, 10),
        MENU,
        Some(click),
    );
    let recent = client.create_popup_on(
        &mut session,
        ProbeSurface::Popup(file),
        anchor(MENU.0 - 1, 20),
        MENU,
        Some(click),
    );
    assert!(holds_the_keyboard(&client, recent));

    client.grab_popup(&mut session, recent, invented);
    assert!(client.state.popups[recent].dismissed);
    assert!(!client.state.popups[file].dismissed);
    assert!(session.runtime.wayland.keyboard.is_grabbed());
    client.forget_events(&mut session);
    session.tap(keys::DOWN);
    session.roundtrip(&mut client);
    assert_eq!(
        keys_received(&client),
        [
            (Some(ProbeSurface::Popup(file)), keys::DOWN, true),
            (Some(ProbeSurface::Popup(file)), keys::DOWN, false),
        ],
        "keys did not go back to the menu the dismissed one nested in"
    );

    client.grab_popup(&mut session, file, invented);
    assert!(client.state.popups[file].dismissed);
    assert!(!session.runtime.wayland.keyboard.is_grabbed());
    assert!(!session.runtime.wayland.pointer.is_grabbed());
    client.forget_events(&mut session);
    session.tap(keys::L);
    session.roundtrip(&mut client);
    assert_eq!(
        keys_received(&client),
        [
            (Some(ProbeSurface::Window(window)), keys::L, true),
            (Some(ProbeSurface::Window(window)), keys::L, false),
        ],
        "keys did not go back to the window once its menus were dismissed"
    );

    let orphan = client.create_popup_on(
        &mut session,
        ProbeSurface::Popup(file),
        anchor(10, 20),
        MENU,
        Some(invented),
    );
    assert!(
        !was_given_the_keyboard(&client, orphan),
        "a menu nested in a dismissed menu took the keyboard"
    );
    assert!(client.state.popups[orphan].dismissed);
    assert!(!session.runtime.wayland.keyboard.is_grabbed());
    client.disconnect(&mut session);
    assert!(session.broker_running());
}

#[test]
fn a_secondary_click_past_an_open_menu_opens_the_clicked_windows_menu() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut behind = session.connect_as(ProbeIdentity::new("behind", 1));
    let behind_window = behind.create_window(&mut session, "Behind", (1000, 600), None);
    let mut front = session.connect_as(ProbeIdentity::new("front", 2));
    let front_window = front.create_window(&mut session, "Front", (300, 200), None);
    session.raise("Front");
    let front_rectangle = session.client_rectangle(session.window_id("Front"));
    session.click(middle(front_rectangle));
    session.roundtrip(&mut front);
    let click = front
        .last_press()
        .expect("the front window received its click");
    let menu = front.create_popup_on(
        &mut session,
        ProbeSurface::Window(front_window),
        anchor(10, 10),
        MENU,
        Some(click),
    );
    assert!(holds_the_keyboard(&front, menu));

    let behind_rectangle = session.client_rectangle(session.window_id("Behind"));
    let corner = uncovered_corner(behind_rectangle, front_rectangle, MENU);
    behind.forget_events(&mut session);
    session.secondary_click(corner);
    session.roundtrip(&mut front);
    session.roundtrip(&mut behind);
    assert!(
        front.state.popups[menu].dismissed,
        "the click did not close the open menu"
    );
    let press = behind
        .last_press()
        .expect("the click did not reach the window it was made on");
    let context = behind.create_popup_on(
        &mut session,
        ProbeSurface::Window(behind_window),
        anchor(
            corner.x as i32 - behind_rectangle.x,
            corner.y as i32 - behind_rectangle.y,
        ),
        MENU,
        Some(press),
    );
    assert!(
        holds_the_keyboard(&behind, context),
        "the clicked window's menu was refused"
    );
    front.disconnect(&mut session);
    behind.disconnect(&mut session);
}

#[test]
fn a_menu_key_kept_while_a_program_starts_opens_its_menu_once_handed_over() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_with_a_terminal();
    let terminal = launch_terminal(&mut session);
    assert!(
        session
            .runtime
            .wayland
            .desktop_snapshot()
            .keyboard_hold
            .is_some(),
        "the desktop kept no keys for the starting program"
    );
    session.tap(F10);
    session.settle();
    assert!(
        session.runtime.wayland.keyboard_hold.is_holding(),
        "the hold ended before the program's window arrived"
    );
    let mut program = session.connect_launch(&terminal);
    let window = program.create_window(&mut session, "SeedTerm", (940, 620), None);
    session.settle();
    session.advance_a_frame();
    session.settle();
    session.roundtrip(&mut program);
    let id = session.window_id("SeedTerm");
    let record = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == id)
        .expect("the program's window");
    let (presented, arrival, launch_context) =
        (record.presented(), record.arrival, record.launch_context);
    assert!(
        program.keys().contains(&(F10, true)),
        "the kept key was not handed to the program's window: still holding {}, \
         declared {:?}, focused {:?} (the window is {id}), presented {presented}, \
         arrival {arrival:?}, launch context {launch_context:?}",
        session.runtime.wayland.keyboard_hold.is_holding(),
        session.runtime.wayland.desktop_snapshot().keyboard_hold,
        session.runtime.wayland.focused_window,
    );
    let press = program.last_key_serial(F10, true).expect("the kept press");
    let menu = program.create_popup_on(
        &mut session,
        ProbeSurface::Window(window),
        anchor(10, 10),
        MENU,
        Some(press),
    );
    assert!(
        holds_the_keyboard(&program, menu),
        "the menu the kept key opened was refused"
    );
    program.disconnect(&mut session);
}

fn levels(session: &HeadlessSession, event: &str) -> Vec<String> {
    session
        .logged(event)
        .iter()
        .map(|line| line["level"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Popups exceeding per-launch MAX_LAUNCH_SHELL_SURFACES are dismissed without taking the keyboard
/// while keeping the client connected, existing menus functional, and other launches unaffected.
#[test]
fn a_menu_over_the_launch_limit_is_dismissed_and_never_takes_the_keyboard() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    let mut client = session.connect_as(ProbeIdentity::new("many-menus", 1));
    let window = client.create_window(&mut session, "Many menus", (600, 400), None);
    let rectangle = session.client_rectangle(session.window_id("Many menus"));
    session.click(middle(rectangle));
    session.roundtrip(&mut client);
    let click = client.last_press().expect("the window received its click");

    let menus = client.open_sibling_popups(
        &mut session,
        ProbeSurface::Window(window),
        MAX_LAUNCH_SHELL_SURFACES,
    );
    let refused = menus[MAX_LAUNCH_SHELL_SURFACES - 1];
    let dismissed = menus
        .iter()
        .filter(|popup| client.state.popups[**popup].dismissed)
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(dismissed, [refused]);
    assert_eq!(
        levels(&session, "xdg_popup_over_launch_limit"),
        ["DEBUG"],
        "a refused menu is written at debug only"
    );
    client.grab_popup(&mut session, refused, click);
    assert!(
        !was_given_the_keyboard(&client, refused),
        "the menu over the limit was given the keyboard"
    );
    assert!(!session.runtime.wayland.keyboard.is_grabbed());

    client.grab_popup(&mut session, menus[0], click);
    assert!(holds_the_keyboard(&client, menus[0]));
    let mut bystander = session.connect_as(ProbeIdentity::new("bystander", 2));
    let other = bystander.create_window(&mut session, "Bystander", (300, 200), None);
    bystander.maximize(&mut session, other);
    assert!(bystander.configure(other).maximized);
    client.disconnect(&mut session);
    assert!(session.broker_running());
}

/// Windows exceeding per-launch MAX_LAUNCH_SHELL_SURFACES terminate only the requesting connection
/// with wl_display.no_memory (logged once at warn, then debug), leaving holding connections intact.
#[test]
fn a_window_over_the_launch_limit_ends_its_connection() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().capture_logs());
    let identity = || ProbeIdentity::new("many-windows", 1);
    let mut holder = session.connect_as(identity());
    let window = holder.create_window(&mut session, "Many windows", (600, 400), None);
    let menus = holder.open_sibling_popups(
        &mut session,
        ProbeSurface::Window(window),
        MAX_LAUNCH_SHELL_SURFACES - 1,
    );
    assert!(
        menus
            .iter()
            .all(|popup| !holder.state.popups[*popup].dismissed),
        "a menu within the limit was dismissed"
    );

    for level in ["WARN", "DEBUG"] {
        let mut asking = session.connect_as(identity());
        asking.request_toplevel();
        let refusal = session.protocol_refusal(&mut asking);
        assert_eq!(
            (refusal.object_interface.as_str(), refusal.code),
            ("wl_display", 2),
            "the window over the limit was not refused: {refusal:?}"
        );
        assert_eq!(
            levels(&session, "wayland_window_over_launch_limit")
                .last()
                .map(String::as_str),
            Some(level)
        );
        drop(asking);
    }
    assert_eq!(
        levels(&session, "wayland_window_over_launch_limit").len(),
        2
    );

    // The count leaves out the window being created: one menu fewer, and
    // the launch's next window is its 1,024th.
    holder.close_popup(&mut session, menus[0]);
    let mut asking = session.connect_as(identity());
    asking.create_window(&mut session, "One more", (300, 200), None);
    session.roundtrip(&mut holder);
    assert!(session.broker_running());
    assert!(session
        .logged("desktop_event_flood_disconnected")
        .is_empty());
}

/// On the Chrome plane while a microphone recording is active, a program's
/// popup fitted over the whole display cannot cover the bar's microphone
/// notice, and a small popup lying wholly beneath the copy still receives
/// `presented` (never `discarded`) whether or not a recording runs.
#[test]
fn a_popup_over_the_bar_cannot_cover_the_microphone_notice_and_stays_presented() {
    seeddesk_test_seal::seal_test!();
    use super::sound_server::SoundServer;
    use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_positioner;

    const OUTPUT: &str = "Virtual-1";
    let server = SoundServer::start("Headless output", 40);
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let (mut client, window) = session.open_window("Popup probe", (360, 260));
    session.move_pointer(point(40.0, 40.0));
    let recording = server.start_recording();
    let mic_button = session.wait_for_recording_notice();
    assert!(
        mic_button.width > 0 && mic_button.height > 0,
        "microphone button has real bounds: {mic_button:?}"
    );
    let baseline = session.render_output(OUTPUT);

    // Open a popup with slide+resize adjustment that covers the whole display,
    // including the bar and the microphone button.
    let big_popup = client.create_popup_with_adjustment(
        &mut session,
        window,
        anchor(0, 0),
        (900, 700),
        xdg_positioner::ConstraintAdjustment::SlideX
            | xdg_positioner::ConstraintAdjustment::SlideY
            | xdg_positioner::ConstraintAdjustment::ResizeX
            | xdg_positioner::ConstraintAdjustment::ResizeY,
    );
    let size = client.state.popups[big_popup].size;
    assert!(
        size.0 >= 700 && size.1 >= 550,
        "popup fills display: {size:?}"
    );
    let cyan: [u8; 4] = [0, 255, 255, 255]; // theme-ratchet: content
    client.draw_popup_rgba(
        &mut session,
        big_popup,
        &cyan.repeat((size.0 * size.1) as usize),
    );
    let with_popup = session.render_output(OUTPUT);
    // The popup covers the bar beside the microphone notice...
    let beside_x = (mic_button.x - 10).max(0) as u32;
    let beside_y = (mic_button.y + mic_button.height / 2) as u32;
    assert_eq!(
        with_popup.pixel(beside_x, beside_y),
        [0, 255, 255, 255], // theme-ratchet: content
        "popup covers the bar beside the microphone notice"
    );
    // ...but every pixel of the microphone notice stays identical to baseline.
    for y in mic_button.y..mic_button.bottom() {
        for x in mic_button.x..mic_button.right() {
            assert_eq!(
                with_popup.pixel(x as u32, y as u32),
                baseline.pixel(x as u32, y as u32),
                "microphone notice pixel ({x}, {y}) changed under popup"
            );
        }
    }
    client.close_popup(&mut session, big_popup);

    // A small popup lying wholly beneath the microphone copy receives
    // `presented`, never `discarded`, both with and without the recording.
    let window_rect = session.client_rectangle(session.window_id("Popup probe"));
    let small_size = (
        (mic_button.width - 6).max(4),
        (mic_button.height - 6).max(4),
    );
    let anchor_x = mic_button.x + 3 - window_rect.x;
    let anchor_y = mic_button.y + 3 - window_rect.y;
    let small_popup = client.create_popup_with_adjustment(
        &mut session,
        window,
        anchor(anchor_x, anchor_y),
        small_size,
        xdg_positioner::ConstraintAdjustment::empty(),
    );
    let small_surface = client.state.popups[small_popup].surface.clone();
    let green: [u8; 4] = [0, 200, 80, 255]; // theme-ratchet: content
    client.state.events.clear();
    client.presentation_feedback(&small_surface, 101);
    client.draw_popup_rgba(
        &mut session,
        small_popup,
        &green.repeat((small_size.0 * small_size.1) as usize),
    );
    session.render_output(OUTPUT);
    session.roundtrip(&mut client);
    assert!(
        client.state.events.contains(&ProbeEvent::Presented(101))
            && !client.state.events.contains(&ProbeEvent::Discarded(101)),
        "small popup under microphone copy must be presented while recording: {:?}",
        client.state.events
    );

    server.stop_recording(recording);
    session.wait_for("microphone foreground copy to clear", |session| {
        session.advance(Duration::from_millis(50));
        session
            .runtime
            .wayland
            .desktop_appearance
            .foreground
            .is_empty()
    });
    client.state.events.clear();
    client.presentation_feedback(&small_surface, 102);
    let yellow: [u8; 4] = [200, 200, 0, 255]; // theme-ratchet: content
    client.draw_popup_rgba(
        &mut session,
        small_popup,
        &yellow.repeat((small_size.0 * small_size.1) as usize),
    );
    session.render_output(OUTPUT);
    session.roundtrip(&mut client);
    assert!(
        client.state.events.contains(&ProbeEvent::Presented(102))
            && !client.state.events.contains(&ProbeEvent::Discarded(102)),
        "small popup must also be presented without recording: {:?}",
        client.state.events
    );
}
