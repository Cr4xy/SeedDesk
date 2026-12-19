//! An emoji chosen under the Start menu's Emoji heading, typed into the
//! program being typed into, end to end on a headless session: Super+period
//! opens the heading over the program, the search is typed, and Enter sends
//! the chosen emoji. A program with a `zwp_text_input_v3` field receives it
//! as one commit; a program without one receives keys carrying it under a
//! keymap extended with its symbol.

use super::input_method::TextInputEvent;
use super::private_bus::launch_terminal;
use super::probe::*;
use super::*;
use smithay::input::keyboard::xkb;
use smithay_client_toolkit::reexports::protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;

const PERIOD: u32 = 52;

fn session() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::default_display().application(super::launches::StandIn::seedterm()),
    )
}

/// Triggers the party-popper emoji via Super+period, search, and Enter, returning the keyboard
/// lease present when Enter was pressed.
fn pick_party_popper(
    session: &mut HeadlessSession,
) -> Option<crate::desktop_protocol::KeyInputLease> {
    session.chord(&[keys::LEFT_META], PERIOD);
    session.start_menu_entry("Grinning face");
    // Session keymap is German (Y/Z swapped), so the search string must avoid Y and Z.
    session.type_text("popper");
    session.start_menu_entry("Party popper");
    let lease = session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target;
    assert!(
        matches!(
            lease,
            Some(crate::desktop_protocol::KeyInputLease {
                target: crate::desktop_protocol::KeyInputTarget::Window { .. },
                ..
            })
        ),
        "the program's window keeps the keyboard while the emoji are searched: {lease:?}"
    );
    session.tap(keys::ENTER);
    lease
}

fn keys_since(program: &Probe, from: usize) -> Vec<(u32, bool)> {
    program.state.events[from..]
        .iter()
        .filter_map(|event| match event {
            ProbeEvent::Key { key, pressed, .. } => Some((*key, *pressed)),
            _ => None,
        })
        .collect()
}

fn menu_still_open(session: &mut HeadlessSession) -> bool {
    !session
        .inventory()
        .all(|node| node.role == "menu_item")
        .is_empty()
}

#[test]
fn an_emoji_picked_in_start_reaches_the_focused_field_as_one_commit() {
    seeddesk_test_seal::seal_test!();
    let mut session = session();
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    program.create_window(&mut session, "SeedTerm", (940, 620), None);
    session.roundtrip(&mut program);
    let manager: ZwpTextInputManagerV3 = program.bind_global("zwp_text_input_manager_v3", 1);
    let field = manager.get_text_input(program.seat(), &program.handle(), ());
    session.roundtrip(&mut program);
    field.enable();
    field.set_cursor_rectangle(100, 200, 2, 20);
    field.commit();
    session.roundtrip(&mut program);
    let events = program.state.events.len();
    let from = program.state.input_method.text_input.len();

    let lease = pick_party_popper(&mut session);
    session.roundtrip(&mut program);

    let told = &program.state.input_method.text_input[from..];
    let commit = told
        .iter()
        .position(|event| *event == TextInputEvent::Commit(Some("🎉".into())))
        .unwrap_or_else(|| {
            let open = menu_still_open(&mut session);
            let now = session
                .runtime
                .wayland
                .desktop_input_routing
                .keyboard_target;
            panic!(
                "the field was not given the emoji: {told:?}; the lease at Enter was {lease:?} \
                 and is now {now:?}; the menu is still open: {open}"
            )
        });
    assert_eq!(told.get(commit + 1), Some(&TextInputEvent::Done));
    assert!(
        !told.contains(&TextInputEvent::Leave),
        "the menu took the field away from the program: {told:?}"
    );
    // The program sees Super go down and up, as it sees every modifier; the
    // period, the search and Enter were the menu's.
    assert_eq!(
        keys_since(&program, events)
            .into_iter()
            .filter(|(key, _)| *key != keys::LEFT_META)
            .collect::<Vec<_>>(),
        [],
        "the search and Enter were the menu's, never the program's"
    );
}

#[test]
fn a_program_without_a_text_field_receives_the_emoji_as_keys() {
    seeddesk_test_seal::seal_test!();
    let mut session = session();
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    program.create_window(&mut session, "SeedTerm", (940, 620), None);
    session.roundtrip(&mut program);
    let keymaps = program.state.keymaps.len();
    let events = program.state.events.len();

    let lease = pick_party_popper(&mut session);
    session.roundtrip(&mut program);

    let keymap = program.state.keymaps[keymaps..]
        .last()
        .expect("the program was sent a keymap carrying the emoji")
        .clone();
    let after = &program.state.events[events..];
    let keys = keys_since(&program, events)
        .into_iter()
        .filter(|(key, _)| *key != keys::LEFT_META)
        .collect::<Vec<_>>();
    let [(code, true), (up, false)] = keys.as_slice() else {
        panic!(
            "the emoji is one key pressed and released, and no typed search key \
             reached the program: {keys:?} (the lease at Enter was {lease:?})"
        );
    };
    assert_eq!(code, up);
    // Decode the press exactly as the program does: under the keymap it was
    // sent and the modifiers it was told last before the key.
    let press = after
        .iter()
        .position(
            |event| matches!(event, ProbeEvent::Key { key, pressed: true, .. } if key == code),
        )
        .expect("the press is among the program's events");
    let Some(ProbeEvent::Modifiers {
        depressed,
        latched,
        locked,
        group,
    }) = after[..press]
        .iter()
        .rev()
        .find(|event| matches!(event, ProbeEvent::Modifiers { .. }))
    else {
        panic!("the key carrying the emoji was sent under no modifiers");
    };
    assert!(*group > 0, "the emoji stands in an added layout group");
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let compiled = xkb::Keymap::new_from_string(
        &context,
        keymap,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .expect("the program can compile the keymap it was sent");
    let mut state = xkb::State::new(&compiled);
    state.update_mask(*depressed, *latched, *locked, 0, 0, *group);
    assert_eq!(state.key_get_utf8((code + 8).into()), "🎉");
    // The seat's own modifiers come back after it.
    let groups = after
        .iter()
        .filter_map(|event| match event {
            ProbeEvent::Modifiers { group, .. } => Some(*group),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(groups.last(), Some(&0), "{groups:?}");
}
