//! The keyboard chosen on Settings' keyboard page, end to end on a headless
//! session:
//! the desktop's `keyboard` service over the broker's application-service
//! relay, the broker compiling the keyboard the generation then declares, and
//! every program's `wl_keyboard` being handed that keymap.
//!
//! This is what the desktop VM layer's `services` case proved with a real
//! Keyboard Control, typing a search into it and reading the session's keymap
//! back with the public Wayland probe. Here the test speaks the keyboard
//! page's half of the conversation for a launch of Settings, and a probe — an
//! ordinary program with no standing in any of that — reads the keymap it is
//! sent. What the page offers and which layout list it asks for (a chosen
//! layout in front of the ones in use) are its own tests' (the keyboard page's
//! `a_chosen_layout_is_asked_for_and_becomes_the_one_typed_on`).

use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::private_bus::launch_terminal;
use super::probe::*;
use super::*;
use serde_json::{json, Value};
use smithay::input::keyboard::xkb;

const SETTINGS: &str = "settings";

fn layouts(keymap: &str) -> Vec<String> {
    // The wire map is the claim. Ask XKB what its groups mean rather than
    // depending on how a particular library release spells group indices.
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let map = xkb::Keymap::new_from_string(
        &context,
        keymap.to_owned(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("the keymap the client received compiles");
    (0..map.num_layouts())
        .map(|group| map.layout_get_name(group).to_owned())
        .collect()
}

#[test]
fn layout_names_follow_compiled_group_order_for_symbolic_and_numeric_indices() {
    seeddesk_test_seal::seal_test!();
    for (first, second) in [("Group1", "Group2"), ("1", "2")] {
        let map = format!(
            r#"xkb_keymap {{
                xkb_keycodes "fixture" {{ minimum=8; maximum=9; <AA01>=9; }};
                xkb_types "fixture" {{ type "ONE_LEVEL" {{ modifiers=None; level_name[Level1]="Any"; }}; }};
                xkb_compatibility "fixture" {{}};
                xkb_symbols "fixture" {{
                    name[{first}]="German"; name[{second}]="Spanish";
                    key <AA01> {{ type="ONE_LEVEL", symbols[Group1]=[a], symbols[Group2]=[b] }};
                }};
            }};"#
        );
        assert_eq!(layouts(&map), ["German", "Spanish"]);
    }
}

fn typed_on(probe: &Probe) -> Vec<String> {
    layouts(
        probe
            .state
            .keymaps
            .last()
            .expect("the program's keyboard was sent a keymap"),
    )
}

fn keyboard(session: &mut HeadlessSession, launch: &StartedLaunch, request: Value) -> Value {
    session.ask_desktop_service(launch, &request)
}

fn stored_keyboard(session: &HeadlessSession) -> Value {
    session
        .stored()
        .and_then(|stored| stored.pointer("/generation/keyboard").cloned())
        .unwrap_or(Value::Null)
}

/// Verifies Settings layout changes send the compiled keymap (chosen layout first, existing layout
/// retained), resetting to default forgets the choice, and non-Settings callers are refused.
#[test]
fn a_layout_chosen_in_settings_reaches_every_programs_keyboard_and_is_kept() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::settings()),
    );
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    program.create_window(&mut session, "SeedTerm", (940, 620), None);
    session.roundtrip(&mut program);
    assert_eq!(
        typed_on(&program),
        ["German"],
        "the session did not start on the keyboard the desktop declares"
    );

    session.tap(keys::LEFT_META);
    // The session types on the German keyboard the desktop declares, which
    // puts Y where a US keyboard has Z; the query is typed without either.
    session.type_text("settings");
    let control = match session.launch_start_menu_entry("Settings") {
        HeadlessLaunch::Started(launch) if launch.application_id == SETTINGS => launch,
        other => panic!("the Start menu did not open Settings: {other:?}"),
    };

    let asked = keyboard(
        &mut session,
        &control,
        json!({"operation": "query", "service": "keyboard", "version": 1}),
    );
    assert_eq!(
        (&asked["result"], &asked["layout"], &asked["chosen"]),
        (&json!("keyboard"), &json!("de"), &json!(false)),
        "the desktop described its keyboard as {asked}"
    );

    let keymaps = program.state.keymaps.len();
    let refused = keyboard(
        &mut session,
        &terminal,
        json!({"operation": "set", "service": "keyboard", "version": 1,
               "layout": "es,de", "variant": ",", "options": ""}),
    );
    assert_ne!(
        refused.get("result"),
        Some(&json!("keyboard")),
        "a program that is not Settings was answered about the keyboard: {refused}"
    );
    session.roundtrip(&mut program);
    assert_eq!(
        program.state.keymaps.len(),
        keymaps,
        "a program that is not Settings changed the keyboard"
    );
    assert_eq!(stored_keyboard(&session), Value::Null);

    let chosen = keyboard(
        &mut session,
        &control,
        json!({"operation": "set", "service": "keyboard", "version": 1,
               "layout": "es,de", "variant": ",", "options": ""}),
    );
    assert_eq!(
        (&chosen["layout"], &chosen["chosen"]),
        (&json!("es,de"), &json!(true)),
        "{chosen}"
    );
    session.roundtrip(&mut program);
    assert_eq!(
        typed_on(&program),
        ["Spanish", "German"],
        "the program was not sent the chosen layout in front of the one in use"
    );
    // The answer does not wait for the disk: the store's writer installs the
    // choice on a thread of its own, so it is read back once it has changed.
    session.wait_for("the choice to reach the store", |session| {
        stored_keyboard(session) != Value::Null
    });
    assert_eq!(
        stored_keyboard(&session),
        json!({"layout": "es,de", "variant": ",", "options": ""}),
        "the choice was not kept"
    );

    let reset = keyboard(
        &mut session,
        &control,
        json!({"operation": "reset", "service": "keyboard", "version": 1}),
    );
    assert_eq!(
        (&reset["layout"], &reset["chosen"]),
        (&json!("de"), &json!(false)),
        "{reset}"
    );
    session.roundtrip(&mut program);
    assert_eq!(
        typed_on(&program),
        ["German"],
        "the program was not given the desktop's own keyboard back"
    );
    session.wait_for("the withdrawal to reach the store", |session| {
        stored_keyboard(session) != json!({"layout": "es,de", "variant": ",", "options": ""})
    });
    assert_eq!(
        stored_keyboard(&session),
        Value::Null,
        "the withdrawn choice was kept"
    );
}

fn selected_layout(session: &HeadlessSession) -> &str {
    &session
        .runtime
        .wayland
        .desktop_keyboard
        .policy
        .as_ref()
        .unwrap()
        .layout
}

fn physical_us_password(session: &mut HeadlessSession) {
    // Y and Z, then ! and ?: physical positions differ on German keyboards.
    session.tap(21);
    session.tap(44);
    session.chord(&[42], 2);
    session.chord(&[42], 53);
}

fn first_password_uses_us(saved: bool) {
    let mut start = HeadlessStart::default_display()
        .host_keyboard(if saved { "de" } else { "us" }, "", "")
        .passphrase("yz!?");
    if saved {
        start = start.store(
            serde_json::to_vec(&json!({"schema":2,"displays":[],"generation":{
                "hidden_bars":[],"pinned":[],"full_window_buttons":false,
                "keyboard":{"layout":"us","variant":"","options":""}
            }}))
            .unwrap(),
        );
    }
    let mut session = HeadlessSession::start_with(start);
    assert_eq!(
        selected_layout(&session),
        "us",
        "wrong layout before the first input"
    );
    for reload in [false, true] {
        session.chord(&[keys::LEFT_META], keys::L);
        if reload {
            session.reload_canonical_generation("keyboard", "keyboard");
        }
        assert_eq!(selected_layout(&session), "us");
        physical_us_password(&mut session);
        session.tap(keys::ENTER);
        session.wait_for("physical US keys to unlock", |session| {
            !session.runtime.wayland.desktop_appearance.lock_screen
        });
        session.advance(Duration::from_secs(1));
    }
}

#[test]
fn the_host_default_reaches_the_first_password_key() {
    seeddesk_test_seal::seal_test!();
    first_password_uses_us(false);
}

#[test]
fn the_saved_choice_reaches_the_first_password_key() {
    seeddesk_test_seal::seal_test!();
    first_password_uses_us(true);
}

#[test]
fn the_lock_screen_chooser_recovers_without_changing_the_saved_keyboard() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .host_keyboard("de", "", "")
            .passphrase("yz!?"),
    );
    let mut program = session.connect();
    program.create_window(&mut session, "Behind the curtain", (640, 480), None);
    session.chord(&[keys::LEFT_META], keys::L);
    session.advance(Duration::from_millis(500));
    program.forget_events(&mut session);
    // Start an answer using the wrong layout. Changing the layout must clear it.
    session.tap(21);
    session.tap(67); // F9 opens the same chooser the visible button does.
    let node = session
        .ui_inventory()
        .sources
        .into_iter()
        .flat_map(|source| source.nodes)
        .find(|node| node.label == "Use US keyboard")
        .expect("the lock screen offers a US recovery keyboard");
    session.click(super::centre(&node));
    assert_eq!(selected_layout(&session), "us");
    assert_eq!(stored_keyboard(&session), Value::Null);
    session.wait_for("the cancelled credential check to finish", |session| {
        session.runtime.authentication.password().active.is_none()
    });
    session.advance(Duration::from_secs(1));
    physical_us_password(&mut session);
    session.tap(keys::ENTER);
    session.wait_for("the recovered keyboard to unlock", |session| {
        !session.runtime.wayland.desktop_appearance.lock_screen
    });
    assert_eq!(
        selected_layout(&session),
        "de",
        "recovery changed the desktop preference"
    );
    session.roundtrip(&mut program);
    assert!(
        program.keys().is_empty(),
        "password or chooser keys reached a program"
    );
}

#[test]
fn a_console_only_host_default_reaches_clients_and_the_first_lock_password() {
    seeddesk_test_seal::seal_test!();
    let host = tempfile::tempdir().unwrap();
    for (path, contents) in [
        ("etc/vconsole.conf", "KEYMAP=fixture-console\n"),
        (
            "usr/share/systemd/kbd-model-map",
            "fixture-console de pc105 - -\n",
        ),
    ] {
        let path = host.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, contents).unwrap();
    }
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .host_keyboard_root(host.path())
            .passphrase("zy"),
    );
    let mut program = session.connect();
    program.create_window(&mut session, "Console default", (600, 400), None);
    session.roundtrip(&mut program);
    assert_eq!(typed_on(&program), ["German"]);
    for reload in [false, true] {
        if reload {
            session.reload_canonical_generation("console-default", "console-default");
        }
        assert_eq!(selected_layout(&session), "de");
        session.chord(&[keys::LEFT_META], keys::L);
        program.forget_events(&mut session);
        session.tap(21); // Physical Y is Z on the selected German map.
        session.tap(44); // Physical Z is Y.
        session.tap(keys::ENTER);
        session.wait_for("the console default to unlock", |session| {
            !session.runtime.wayland.desktop_appearance.lock_screen
        });
        session.roundtrip(&mut program);
        assert!(
            program.keys().is_empty(),
            "password keys escaped the curtain"
        );
        assert_eq!(typed_on(&program), ["German"]);
        session.advance(Duration::from_secs(1));
    }
}
