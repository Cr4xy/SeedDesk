//! The Start menu's search field, end to end on a headless session: a key
//! held down in it repeats on the schedule the broker announces to every
//! client and stops when it is let go, and what is typed lands where its caret
//! stands.
//!
//! These are what the desktop VM layer's `shell-input` case asserted about the
//! field by counting panel pixels on a scanned-out frame. A field the shell
//! draws has no toolkit timer behind it: the generation is told of the key
//! going down and of the key being let go, and every repetition between the two
//! is a wake-up it has to ask the broker for. Here the real broker and the
//! real generation run on the one clock the test moves, so each repetition is
//! read at the exact instant it falls due, and the field's text, caret and
//! selection are read from the semantic UI inventory instead of from how much
//! of the list below it a frame happened to show.

use super::*;

const BACKSPACE: u32 = 14;
const HOME: u32 = 102;
const END: u32 = 107;
const LEFT_SHIFT: u32 = 42;

fn start() -> HeadlessSession {
    HeadlessSession::start_default()
}

/// What the search field holds: its text, the end a selection was begun from,
/// and where the caret stands, both in characters.
#[derive(Debug, PartialEq, Eq)]
struct Field {
    text: String,
    anchor: usize,
    cursor: usize,
}

fn field(text: &str, anchor: usize, cursor: usize) -> Field {
    Field {
        text: text.to_owned(),
        anchor,
        cursor,
    }
}

/// The search field of the open Start menu, which must hold the keyboard.
fn search_field(session: &mut HeadlessSession) -> Field {
    let inventory = session.inventory();
    let (_, node) = inventory.one("the Start menu's search field", |node| {
        node.role == "text_field" && node.label == "Search programs"
    });
    assert_eq!(
        node.interaction.focused,
        Some(true),
        "the Start menu's search field does not hold the keyboard"
    );
    match &node.value {
        Some(WidgetValue::Text {
            text,
            complete: true,
            selection: Some(selection),
        }) => Field {
            text: text.clone(),
            anchor: selection.anchor,
            cursor: selection.cursor,
        },
        other => panic!("the search field publishes no whole text and caret: {other:?}"),
    }
}

fn listed(session: &mut HeadlessSession) -> Vec<String> {
    let inventory = session.inventory();
    let (menu, _) = inventory.one("the Start menu", |node| {
        node.role == "menu" && node.label == "Start menu"
    });
    inventory
        .all(|node| node.role == "menu_item" && inventory.descends_from(node, menu))
        .into_iter()
        .map(|(_, node)| node.label.clone())
        .collect()
}

fn open_the_start_menu(session: &mut HeadlessSession) {
    session.tap(keys::LEFT_META);
    assert_eq!(
        search_field(session),
        field("", 0, 0),
        "the Start menu opened on something other than an empty query"
    );
}

/// Catalog changes leave rows visible but disabled; the menu helper must wait out their settling
/// interval on the manual clock before launching.
#[test]
fn a_start_menu_entry_waits_for_a_changed_catalog_to_become_usable() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(launches::StandIn::generation("desktop-entry"))
            .home_file(
                ".local/share/applications/baseline-fixture.desktop",
                "[Desktop Entry]\nType=Application\nName=Baseline fixture\nExec=/usr/bin/true\nCategories=Utility;\n",
            ),
    );
    open_the_start_menu(&mut session);
    session.wait_for("the initial catalog's baseline row", |session| {
        listed(session)
            .iter()
            .any(|label| label == "Baseline fixture")
    });
    let entries = session.directory().join("home/.local/share/applications");
    fs::create_dir_all(&entries).unwrap();
    seeddesk_atomic_file::write(
        entries.join("menu-helper-fixture.desktop"),
        b"[Desktop Entry]\nType=Application\nName=Menu helper fixture\nExec=/usr/bin/true\nCategories=Utility;\n",
    )
    .unwrap();
    session.type_text("Menu helper fixture");
    session.wait_for("the changed catalog's disabled row", |session| {
        session
            .ui_inventory()
            .sources
            .iter()
            .flat_map(|source| &source.nodes)
            .any(|node| {
                node.role == "menu_item"
                    && node.label == "Menu helper fixture"
                    && !node.interaction.enabled
            })
    });
    let point = session.start_menu_entry("Menu helper fixture");
    session.click(point);
    assert!(
        matches!(session.launches(), [launches::HeadlessLaunch::Started(launch)] if launch.application_id == "desktop-entry"),
        "the menu helper returned a row before it could be used: {:?}",
        session.launches()
    );
}

fn catalog_fixture_session() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(launches::StandIn::repository(
                "catalog-fixture", "Catalog fixture", (640, 400),
            ))
            .application(launches::StandIn::repository(
                "catalog-alternate", "Catalog alternate", (640, 400),
            ))
            .home_file(
                ".local/share/applications/baseline-fixture.desktop",
                "[Desktop Entry]\nType=Application\nName=Baseline fixture\nExec=/usr/bin/true\nCategories=Utility;\n",
            ),
    )
}

fn change_catalog(session: &HeadlessSession, name: &str) {
    let entries = session.directory().join("home/.local/share/applications");
    seeddesk_atomic_file::write(
        entries.join(format!("{name}.desktop")),
        format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/usr/bin/true\nCategories=Utility;\n").as_bytes(),
    ).unwrap();
}

#[test]
fn a_start_menu_launch_rechecks_a_catalog_that_changes_after_readiness() {
    seeddesk_test_seal::seal_test!();
    submitted_start_launch(false);
}

#[test]
fn another_catalog_change_preserves_the_submitted_start_row_identity() {
    seeddesk_test_seal::seal_test!();
    submitted_start_launch(true);
}

fn submitted_start_launch(second_change: bool) {
    let mut session = catalog_fixture_session();
    open_the_start_menu(&mut session);
    // A system row establishes that the initial asynchronous scan completed.
    session.start_menu_entry("Baseline fixture");
    session.type_text("Catalog fixture");
    session.start_menu_entry("Catalog fixture");
    change_catalog(&session, "First unrelated entry");
    session.tap(keys::ENTER);
    assert!(
        session.launches().is_empty(),
        "a changed catalog must keep its activation inactive while settling"
    );
    session.advance_through_wakes(Duration::from_millis(250));
    assert!(
        session.launches().is_empty(),
        "settling must not launch early"
    );
    if second_change {
        change_catalog(&session, "Second unrelated entry");
        // Moving only the caret discovers the second change without
        // superseding the submitted query or its standing program.
        session.tap(keys::LEFT);
        assert!(session.launches().is_empty());
    }
    session.advance_through_wakes(Duration::from_secs(1));
    assert!(
        matches!(session.launches(), [launches::HeadlessLaunch::Started(launch)]
            if launch.application_id == "catalog-fixture"),
        "the submitted row's identity must survive catalog changes: {:?}",
        session.launches()
    );
    session.advance_through_wakes(Duration::from_secs(1));
    assert_eq!(
        session.launches().len(),
        1,
        "the deferred Enter launches exactly once"
    );
}

#[test]
fn changing_a_start_menu_query_cancels_its_submitted_enter() {
    seeddesk_test_seal::seal_test!();
    cancel_submitted_start_launch(false);
}

#[test]
fn changing_a_start_menu_selection_cancels_its_submitted_enter() {
    seeddesk_test_seal::seal_test!();
    cancel_submitted_start_launch(true);
}

fn cancel_submitted_start_launch(selection_change: bool) {
    let mut session = catalog_fixture_session();
    open_the_start_menu(&mut session);
    session.start_menu_entry("Baseline fixture");
    session.type_text("Catalog");
    session.start_menu_entry("Catalog fixture");
    assert_eq!(
        listed(&mut session).len(),
        2,
        "navigation has a different row to choose"
    );
    change_catalog(&session, "Unrelated entry during cancellation");
    session.tap(keys::ENTER);
    assert!(session.launches().is_empty());
    if selection_change {
        session.tap(keys::DOWN);
        assert_eq!(search_field(&mut session).text, "Catalog");
    } else {
        session.type_text("x");
        assert_eq!(search_field(&mut session).text, "Catalogx");
    }
    session.advance_through_wakes(Duration::from_secs(2));
    assert!(
        session.launches().is_empty(),
        "a query or standing row changed after submission must cancel its remembered Enter"
    );
    let _ = search_field(&mut session);
}

/// The repeat schedule the broker announces to every Wayland client with the
/// keymap: the delay before the first repetition and the interval after it.
fn announced_repeat(session: &HeadlessSession) -> (Duration, Duration) {
    let (delay_millis, rate_hz) = session.runtime.wayland.keyboard_repeat;
    assert!(rate_hz > 0, "the desktop announces no key repeat at all");
    (
        Duration::from_millis(u64::try_from(delay_millis).expect("a positive repeat delay")),
        Duration::from_micros(1_000_000 / u64::try_from(rate_hz).expect("a positive repeat rate")),
    )
}

const MILLISECOND: Duration = Duration::from_millis(1);

/// Shortest wake-up granted by the broker (`MIN_DESKTOP_WAKE_MICROS`); a repeat is delivered at the
/// first wake-up >= due time, and an earlier wake-up can push the next one back by at least this
/// floor.
const SHORTEST_WAKE: Duration =
    Duration::from_micros(crate::desktop_protocol::MIN_DESKTOP_WAKE_MICROS);

/// Moves the clock to `at` past `since`, a millisecond at a time, the way a
/// live session is woken for every wake-up the desktop asks for.
fn advance_to(session: &mut HeadlessSession, since: &mut Duration, at: Duration) {
    assert!(at >= *since, "the scenario's clock would run backwards");
    session.advance_in_steps(at - *since, MILLISECOND);
    *since = at;
}

#[test]
fn a_backspace_held_in_the_start_menu_search_repeats_until_it_is_let_go() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (delay, interval) = announced_repeat(&session);
    open_the_start_menu(&mut session);
    let everything = listed(&mut session);
    assert!(
        !everything.is_empty(),
        "the Start menu lists nothing on an empty query"
    );

    session.type_text("qqqq");
    assert_eq!(search_field(&mut session), field("qqqq", 4, 4));
    assert_eq!(
        listed(&mut session),
        Vec::<String>::new(),
        "a query no program answers left programs listed"
    );

    // Time since the press, which is what every repetition is measured from.
    let mut held = Duration::ZERO;
    session.key(BACKSPACE, true);
    assert_eq!(
        search_field(&mut session),
        field("qqq", 3, 3),
        "pressing Backspace did not erase exactly one character"
    );
    for (repetition, due) in [(1, delay), (2, delay + interval), (3, delay + interval * 2)] {
        let before = 4 - repetition;
        let text = "q".repeat(before);
        advance_to(&mut session, &mut held, due - MILLISECOND);
        assert_eq!(
            search_field(&mut session),
            field(&text, before, before),
            "repetition {repetition} of the held Backspace came before it was due {due:?} \
             after the press, on the {delay:?} delay and {interval:?} interval the broker \
             announces"
        );
        advance_to(&mut session, &mut held, due + SHORTEST_WAKE);
        let text = "q".repeat(before - 1);
        assert_eq!(
            search_field(&mut session),
            field(&text, before - 1, before - 1),
            "repetition {repetition} of the held Backspace had not come {:?} after it was due \
             {due:?} after the press",
            SHORTEST_WAKE
        );
    }
    session.key(BACKSPACE, false);
    assert_eq!(search_field(&mut session), field("", 0, 0));
    assert_eq!(
        listed(&mut session),
        everything,
        "erasing the query did not bring the whole list back"
    );

    // Let go, the repeat is over: a desktop still repeating the Backspace
    // nobody holds would eat every letter typed after it.
    session.type_text("qqqq");
    session.advance_in_steps(delay + interval * 8, MILLISECOND);
    assert_eq!(
        search_field(&mut session),
        field("qqqq", 4, 4),
        "what was typed after the keys were let go did not stay as typed: a released key went on repeating"
    );

    let mut held = Duration::ZERO;
    session.key(BACKSPACE, true);
    advance_to(&mut session, &mut held, delay + SHORTEST_WAKE);
    session.key(BACKSPACE, false);
    assert_eq!(search_field(&mut session), field("qq", 2, 2));
    session.advance_in_steps(delay + interval * 8, MILLISECOND);
    assert_eq!(
        search_field(&mut session),
        field("qq", 2, 2),
        "the search field went on erasing a Backspace nobody was holding"
    );
}

/// Regression: a due wake-up sent before a delayed release must not fake a held key.
#[test]
fn a_letter_tapped_while_the_desktop_is_late_is_typed_once() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (delay, interval) = announced_repeat(&session);
    open_the_start_menu(&mut session);

    // A letter held just short of its repeat delay leaves the desktop a
    // wake-up that comes due the moment the delay is over.
    session.key(keys::X, true);
    session.advance_in_steps(delay - MILLISECOND, MILLISECOND);
    assert_eq!(search_field(&mut session), field("x", 1, 1));
    assert!(
        session.runtime.desktop_wake.is_some(),
        "the held letter left the desktop no wake-up to come due"
    );

    // The next letter goes down while the generation is not answering, the
    // wake-up comes due behind its press, and the letter is let go behind
    // the wake-up.
    let stopped = session.stop_generation();
    session.key_unanswered(keys::Q, true);
    session.clock().advance(MILLISECOND);
    session.turn_until("the due wake-up to wait for the generation", |session| {
        session.runtime.desktop_wake.is_none()
    });
    session.key_unanswered(keys::Q, false);

    // The generation answers the press, and its answer is read only after
    // the time a repetition of the letter needs has passed.
    drop(stopped);
    session.await_unread_answer();
    session.clock().advance(delay + interval * 4);
    session.settle();
    session.key(keys::X, false);
    assert_eq!(
        search_field(&mut session),
        field("xq", 2, 2),
        "a letter tapped while the desktop was late answering its press repeated: the \
         wake-up that came due between its press and its release was answered first"
    );
}

/// Verifies caret-aware editing and that the menu list (which holds only the Mutator in a default
/// headless session) stays in sync with the search field.
#[test]
fn the_start_menu_search_is_edited_where_its_caret_stands() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    open_the_start_menu(&mut session);
    let everything = listed(&mut session);
    assert_eq!(
        everything,
        ["Mutator"],
        "a headless session's Start menu lists something other than its one program"
    );

    session.type_text("mutatr");
    assert_eq!(search_field(&mut session), field("mutatr", 6, 6));
    assert_eq!(
        listed(&mut session),
        Vec::<String>::new(),
        "a query with a letter left out still answered a program"
    );

    session.tap(keys::LEFT);
    assert_eq!(
        search_field(&mut session),
        field("mutatr", 5, 5),
        "Left did not carry the caret back one character"
    );
    session.type_text("o");
    assert_eq!(
        search_field(&mut session),
        field("mutator", 6, 6),
        "the letter typed after Left did not land between the t and the r"
    );
    assert_eq!(
        listed(&mut session),
        everything,
        "the corrected query does not answer the program it names"
    );

    session.tap(END);
    assert_eq!(
        search_field(&mut session),
        field("mutator", 7, 7),
        "End did not carry the caret to the end of the line"
    );
    session.chord(&[LEFT_SHIFT], HOME);
    assert_eq!(
        search_field(&mut session),
        field("mutator", 7, 0),
        "Shift+Home did not select back to the start of the line"
    );
    session.tap(BACKSPACE);
    assert_eq!(
        search_field(&mut session),
        field("", 0, 0),
        "Backspace did not take the whole selection"
    );
    assert_eq!(
        listed(&mut session),
        everything,
        "emptying the query did not bring the whole list back"
    );
}
