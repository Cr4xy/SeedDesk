/// Presses and lets go of Super+S, or Super+Shift+S when `send`, as a person
/// does: each acts once for each fresh press.
fn tap_scratchpad_key(state: DesktopState, send: bool) -> DesktopState {
    let modifiers = ShortcutModifiers {
        logo: true,
        shift: send,
        ..MOD_NONE
    };
    let state = physical_key_state(state, modifiers);
    let before = state.clone();
    let (state, action, consumed) = press_key(state, modifiers, SCRATCHPAD_EVDEV_CODE);
    assert!(consumed, "Super+S and Super+Shift+S are the desktop's");
    assert_eq!(action, DesktopAction::None);
    let (state, _, _) = key_event(
        state,
        key_press(SCRATCHPAD_EVDEV_CODE).mods(modifiers).released(),
    );
    validate_migration(&before, &state).expect("a scratchpad key is a valid migration");
    validate_private_state(&state).unwrap();
    state
}

fn scratchpad_windows(state: &DesktopState) -> Vec<u64> {
    generation_state(state)
        .scratchpad
        .windows
        .iter()
        .map(|entry| entry.window)
        .collect()
}

fn focused_on(window: u64) -> DesktopState {
    let mut state = desk_state();
    state.focused_window = Some(window);
    migrate_state(state)
}

#[test]
fn a_window_sent_to_the_scratchpad_leaves_the_bar_and_comes_back_on_its_key() {
    let state = tap_scratchpad_key(focused_on(2), true);
    assert_eq!(scratchpad_windows(&state), vec![2]);
    assert!(!presentation(&state, 2).shown, "it goes out of sight");
    assert_ne!(state.focused_window, Some(2));
    assert!(!bar_entries(&state)
        .iter()
        .any(|entry| entry.windows.contains(&2)));
    assert!(!switcher_order(&state).contains(&2));
    let membership = window_membership(&state, 2);
    assert!(membership.all_desktops && membership.keep_above);

    let state = switch_desktop_with_shortcut(state, 2);
    let state = tap_scratchpad_key(state, false);
    assert!(presentation(&state, 2).shown, "Super+S brings it out here");
    assert_eq!(state.focused_window, Some(2));

    let state = tap_scratchpad_key(state, false);
    assert!(!presentation(&state, 2).shown);
    assert_ne!(state.focused_window, Some(2));
}

#[test]
fn the_scratchpad_brings_its_windows_out_in_turn() {
    let state = tap_scratchpad_key(focused_on(1), true);
    let mut state = state;
    state.focused_window = Some(2);
    let state = tap_scratchpad_key(migrate_state(state), true);
    assert_eq!(scratchpad_windows(&state), vec![1, 2]);

    let state = tap_scratchpad_key(state, false);
    assert!(presentation(&state, 1).shown && !presentation(&state, 2).shown);
    let state = tap_scratchpad_key(state, false);
    assert!(!presentation(&state, 1).shown);
    let state = tap_scratchpad_key(state, false);
    assert!(!presentation(&state, 1).shown && presentation(&state, 2).shown);
    assert_eq!(state.focused_window, Some(2));
    let state = tap_scratchpad_key(state, false);
    let state = tap_scratchpad_key(state, false);
    assert!(presentation(&state, 1).shown, "the turn comes round again");
}

#[test]
fn taking_a_window_out_of_the_scratchpad_gives_back_its_desktop_and_layers() {
    let state = tap_scratchpad_key(focused_on(2), true);
    let state = switch_desktop_with_shortcut(state, 1);
    let state = tap_scratchpad_key(state, false);
    assert_eq!(state.focused_window, Some(2));
    let state = tap_scratchpad_key(state, true);
    assert!(scratchpad_windows(&state).is_empty());
    let membership = window_membership(&state, 2);
    assert_eq!(
        membership.desktop, 1,
        "it joins the desktop it was taken out on"
    );
    assert!(!membership.all_desktops && !membership.keep_above);
    assert!(presentation(&state, 2).shown);
    assert!(bar_entries(&state)
        .iter()
        .any(|entry| entry.windows.contains(&2)));
}

#[test]
fn the_window_menu_sends_to_the_scratchpad_and_a_closed_window_leaves_it() {
    let mut state = focused_on(2);
    let items = compose_window_menu_items(&state, &BarTarget::Window(2), None);
    assert!(items.iter().any(|item| matches!(
        item,
        WindowMenuItem::Row {
            action: WindowMenuAction::SetScratchpad { enabled: true },
            ..
        }
    )));
    send_to_scratchpad(&mut state, 2);
    let mut state = migrate_state(state);
    let items = compose_window_menu_items(&state, &BarTarget::Window(2), None);
    assert!(items.iter().any(|item| matches!(
        item,
        WindowMenuItem::Row {
            action: WindowMenuAction::SetScratchpad { enabled: false },
            ..
        }
    )));
    state.windows.retain(|window| window.id != 2);
    let state = migrate_state(state);
    assert!(scratchpad_windows(&state).is_empty());
    assert_eq!(generation_state(&state).scratchpad, Scratchpad::default());
}

#[test]
fn an_empty_scratchpad_key_changes_nothing() {
    let state = focused_on(1);
    let after = tap_scratchpad_key(state.clone(), false);
    assert_eq!(after.focused_window, state.focused_window);
    assert_eq!(after.windows, state.windows);
}

#[test]
fn a_scratchpad_windows_title_bar_offers_its_menu_and_the_way_out() {
    let state = framed_state();
    let state = tap_scratchpad_key(state, true);
    assert_eq!(scratchpad_windows(&state), vec![1]);
    let state = tap_scratchpad_key(state, false);
    assert!(presentation(&state, 1).shown);
    let (x, y) = strip_point(framed_bar(&state));
    let (state, action) = press_button_at(state, x, y, CONTEXT_MENU_BUTTON);
    assert_eq!(action, DesktopAction::None);
    let menu = window_menu_state(&state).expect("the secondary button opened the menu");
    assert_eq!(menu.target, BarTarget::Window(1));
    let items = compose_window_menu_items(&state, &menu.target, None);
    assert!(items.iter().any(|item| matches!(
        item,
        WindowMenuItem::Row {
            action: WindowMenuAction::SetScratchpad { enabled: false },
            ..
        }
    )));
    let mut state = state;
    take_out_of_scratchpad(&mut state, 1);
    let state = migrate_state(state);
    assert!(scratchpad_windows(&state).is_empty());
    assert!(presentation(&state, 1).shown);
}
