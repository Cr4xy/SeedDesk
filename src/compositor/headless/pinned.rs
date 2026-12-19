//! A program pinned to the bar, end to end on a headless session.
//!
//! The choice is made in the menu the generation draws for a window's place
//! on the bar, written to the broker's durable store, and outlives every
//! window of the program: once the last one is closed its place stays on the
//! bar, and pressing it starts the program again — as this desktop starts
//! it, through its own launch. Giving the place back takes it out of the
//! store and off the bar once nothing of the program is left.
//!
//! This is what the full VM layer's `mutator-shell` case proved with the real
//! File Explorer, reading the chip off scanout and the launch out of the
//! journal. Here the program is the terminal stand-in, whose window declares
//! the catalogued identity a real terminal declares, the press is the
//! person's, the choice is read out of the durable store, the chip out of the
//! semantic UI inventory, and the launch where the broker records it.

use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::probe::*;
use super::*;

fn start() -> HeadlessSession {
    HeadlessSession::start_with(HeadlessStart::default_display().application(StandIn::seedterm()))
}

fn started(session: &HeadlessSession) -> Vec<StartedLaunch> {
    session
        .launches()
        .iter()
        .filter_map(HeadlessLaunch::started)
        .cloned()
        .collect()
}

fn stored_pins(session: &HeadlessSession) -> Vec<serde_json::Value> {
    session
        .stored()
        .and_then(|stored| stored["generation"]["pinned"].as_array().cloned())
        .unwrap_or_default()
}

/// Every bar button of `role`: `window_button` for a place standing for a
/// window, `pinned_program_button` for a pinned program nothing of runs.
fn bar_buttons(session: &mut HeadlessSession, role: &str) -> Vec<crate::model::Point> {
    let inventory = session.inventory();
    inventory
        .all(|node| node.role == role)
        .into_iter()
        .map(|(_, node)| centre(node))
        .collect()
}

fn pick_from_bar_menu(session: &mut HeadlessSession, label: &str) {
    let places = bar_buttons(session, "window_button");
    assert_eq!(
        places.len(),
        1,
        "the bar does not carry exactly the terminal's place"
    );
    session.secondary_click(places[0]);
    let inventory = session.inventory();
    let (menu, _) = inventory.one("the bar place's menu", |node| node.role == "menu");
    let (_, entry) = inventory.one(label, |node| {
        node.role == "menu_item" && node.label == label && inventory.descends_from(node, menu)
    });
    let entry = centre(entry);
    session.click(entry);
}

/// Closes the terminal's window from its bar menu, as the person does, and
/// ends its program once the window was asked to close.
fn close_from_bar_menu(session: &mut HeadlessSession, mut terminal: Probe, window: usize) {
    pick_from_bar_menu(session, "Close");
    session.roundtrip(&mut terminal);
    assert!(
        terminal.state.windows[window].close_requested,
        "the menu's Close asked the terminal nothing"
    );
    terminal.close_window(session, window);
    terminal.disconnect(session);
}

#[test]
fn a_program_pinned_to_the_bar_outlives_its_windows_and_its_place_starts_it_again() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    assert!(stored_pins(&session).is_empty());
    assert!(bar_buttons(&mut session, "pinned_program_button").is_empty());

    let display = session.layout()[0];
    session.move_pointer(middle(display));
    session.chord(&[keys::LEFT_META], keys::Q);
    let first = started(&session)
        .pop()
        .expect("Super+Q launched the terminal");
    let mut terminal = session.connect_launch(&first);
    let window = terminal.create_window_declaring(&mut session, "SeedTerm", "seedterm", (940, 620));

    pick_from_bar_menu(&mut session, "Pin");
    session.wait_for("the pinned program to reach the store", |session| {
        !stored_pins(session).is_empty()
    });
    let pins = stored_pins(&session);
    assert_eq!(
        pins.len(),
        1,
        "the menu's Pin kept {pins:?} rather than the one program it was opened on"
    );
    close_from_bar_menu(&mut session, terminal, window);
    assert!(
        bar_buttons(&mut session, "window_button").is_empty(),
        "the terminal's window is still on the bar"
    );
    let chips = bar_buttons(&mut session, "pinned_program_button");
    assert_eq!(
        chips.len(),
        1,
        "the pinned program left no place of its own on the bar once its window closed"
    );

    session.click(chips[0]);
    let launches = started(&session);
    assert_eq!(
        launches.len(),
        2,
        "pressing the pinned program's place started {:?}",
        session.launches()
    );
    let again = launches[1].clone();
    assert_eq!(again.application_id, "seedterm");
    assert_ne!(again.serial, first.serial);
    assert!(
        again.desktop_initiated,
        "the place's launch was not the desktop's own"
    );
    let mut terminal = session.connect_launch(&again);
    let window = terminal.create_window_declaring(&mut session, "SeedTerm", "seedterm", (940, 620));
    let id = session.window_id("SeedTerm");
    let record = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == id)
        .expect("the terminal's window");
    assert_eq!(
        record.application_instance,
        Some(DesktopApplicationInstance::Launch {
            serial: again.serial
        }),
        "the window that came back is not the launch the pinned place started"
    );
    assert_eq!(
        bar_buttons(&mut session, "pinned_program_button").len(),
        1,
        "the resting pointer keeps the pinned place's displayed launch action"
    );
    assert!(bar_buttons(&mut session, "window_button").is_empty());
    session.move_pointer(middle(display));
    assert!(
        bar_buttons(&mut session, "pinned_program_button").is_empty(),
        "leaving the strip reveals the window that the pinned place started"
    );
    assert_eq!(bar_buttons(&mut session, "window_button").len(), 1);

    pick_from_bar_menu(&mut session, "Unpin");
    session.wait_for("the unpinned program to leave the store", |session| {
        stored_pins(session).is_empty()
    });
    assert!(
        stored_pins(&session).is_empty(),
        "the store still pins {:?} after the entry that unpins it",
        stored_pins(&session)
    );
    close_from_bar_menu(&mut session, terminal, window);
    assert!(bar_buttons(&mut session, "window_button").is_empty());
    assert!(
        bar_buttons(&mut session, "pinned_program_button").is_empty(),
        "a place for a program nothing pins is still on the bar"
    );
}
