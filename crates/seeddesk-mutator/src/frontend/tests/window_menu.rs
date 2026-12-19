//! The window's half of contributed menus: real declarations on its Wayland
//! socket and real Activated events reaching its frontend dispatch.

use super::*;
use crate::frontend::headless::HeadlessMutator;

fn expected(switch: &str) -> Vec<(u32, String)> {
    [
        (1, "New chat"),
        (5, "Attach safe diagnostics"),
        (6, "Attach recent SeedDesk logs…"),
        (2, "Merge manager"),
        (4, "Settings"),
        (3, switch),
    ]
    .into_iter()
    .map(|(tag, label)| (tag, label.to_owned()))
    .collect()
}

#[test]
fn a_contributed_archive_pick_switches_the_roster_and_redeclares_the_return_action() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let working = window.store_chat("00000000000000000000000000000201");
    let archived = window.store_chat("00000000000000000000000000000202");
    // The store/host's archive observation is the fixture. Selecting its
    // roster is the actual window action delivered by the desk's tag event.
    window.mutator.chats[archived].chat.archived = true;
    window.mutator.select_chat(working);
    assert_eq!(window.mutator.visible_chats(), [working]);
    let original = expected("Archived chats");
    assert_eq!(
        window.window_menu_declarations(),
        std::slice::from_ref(&original)
    );
    assert_eq!(
        window.window_menu_declarations(),
        std::slice::from_ref(&original),
        "an unchanged UI turn must not redeclare the menu"
    );

    window.pick_window_menu(WindowMenuEntry::SwitchChatList);
    assert!(
        window.mutator.archive_open,
        "the contributed tag must open the archived roster"
    );
    assert_eq!(window.mutator.visible_chats(), [archived]);
    assert_eq!(
        window.mutator.active_chat,
        Some(working),
        "switching the roster preserves the selected conversation"
    );
    let changed = expected("Working chats");
    assert_eq!(
        window.window_menu_declarations(),
        [original.clone(), changed.clone()],
        "the next UI turn must commit the return action's new label"
    );

    window.pick_window_menu(WindowMenuEntry::SwitchChatList);
    assert!(
        !window.mutator.archive_open,
        "the same contributed tag must return to working chats"
    );
    assert_eq!(window.mutator.visible_chats(), [working]);
    assert_eq!(window.mutator.active_chat, Some(working));
    let declarations = vec![original.clone(), changed, original];
    assert_eq!(window.window_menu_declarations(), declarations);
    assert_eq!(
        window.window_menu_declarations(),
        declarations,
        "the completed return action must publish exactly one replacement"
    );
    assert!(
        window.host_request().is_none(),
        "switching lists must not ask a chat host to act"
    );
}
