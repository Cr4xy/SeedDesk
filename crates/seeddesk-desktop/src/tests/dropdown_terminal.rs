const DROPDOWN: u64 = 70;

fn tap_dropdown_key(state: DesktopState) -> (DesktopState, DesktopAction) {
    let (state, action, consumed) = press_key(
        state,
        desktop_shortcut_modifiers(),
        DROPDOWN_TERMINAL_EVDEV_CODE,
    );
    assert!(consumed, "Super and the key below Escape are the desktop's");
    let (state, _, _) = key_event(
        state,
        key_press(DROPDOWN_TERMINAL_EVDEV_CODE)
            .mods(desktop_shortcut_modifiers())
            .released(),
    );
    (state, action)
}

fn dropdown_strip(state: &DesktopState, share: u32) -> Rect {
    dropdown_rectangle(shell_outputs(state)[0], share)
}

fn dropdown_desk(catalog: &HeldCatalog) -> (DesktopState, u64) {
    let mut state = migrate_state(click_focus_state());
    state.repository_catalog_id.clone_from(&catalog.identity);
    let focused = state
        .focused_window
        .expect("the fixture desktop has a window holding the keyboard");
    let (state, action) = tap_dropdown_key(state);
    let DesktopAction::LaunchApplication {
        application_id,
        launch_context,
        service_context,
        rectangle,
        size,
        ..
    } = action
    else {
        panic!("the first press starts SeedTerm: {action:?}");
    };
    // Use the broker's admission check before supplying a window. Otherwise
    // these tests could pass for a launch the broker would reject, leaving
    // only an empty placeholder with no shell or window to hide.
    assert!(
        seeddesk_core::desktop_protocol::valid_application_service_context(&service_context),
        "the broker must accept the drop-down's launch context"
    );
    assert_eq!(application_id, SEEDTERM_APPLICATION_ID);
    assert_eq!(size, LaunchSize::Desktop, "the desktop decides its size");
    assert_eq!(
        rectangle,
        dropdown_strip(&state, DEFAULT_DROPDOWN_SHARE),
        "it opens across the top of the work area"
    );
    assert_eq!(
        generation_state(&state).dropdown_terminal.launch,
        Some(launch_context)
    );
    // SeedTerm asks for its catalog size and wants a title bar drawn for it,
    // as it does on any other launch.
    let window = DesktopWindow {
        decoration: WindowDecoration::Server,
        client_size: Some(WindowSize {
            width: 940,
            height: 620,
        }),
        ..window_of_launch(DROPDOWN, launch_context, rectangle, true)
    };
    (arrive(state, window), focused)
}

#[test]
fn the_dropdown_terminal_opens_across_the_top_on_every_desktop_without_a_button() {
    let catalog = type_ahead_terminal();
    let (state, _) = dropdown_desk(&catalog);
    let state = migrate_state(state);

    assert_eq!(dropdown_window(&state), Some(DROPDOWN));
    assert_eq!(
        window_rectangle(&state, DROPDOWN),
        dropdown_strip(&state, DEFAULT_DROPDOWN_SHARE),
        "it stands across the top, not where SeedTerm's own size would put it"
    );
    assert_eq!(
        state.focused_window,
        Some(DROPDOWN),
        "and holds the keyboard"
    );
    let membership = window_membership(&state, DROPDOWN);
    assert!(membership.keep_above && membership.all_desktops);
    assert_eq!(
        presentation(&state, DROPDOWN).frame,
        WindowFrame::NONE,
        "it wears no title bar"
    );
    assert!(
        !bar_window_order(&state).contains(&DROPDOWN),
        "the bar has no button for it"
    );
    assert!(
        !switcher_order(&state).contains(&DROPDOWN),
        "and Alt+Tab does not walk to it"
    );

    let state = switch_desktop_with_shortcut(state, 2);
    assert!(
        presentation(&state, DROPDOWN).shown,
        "it is the same terminal on every desktop"
    );
}

#[test]
fn the_dropdown_key_puts_it_away_and_brings_it_back_without_restarting_it() {
    let catalog = type_ahead_terminal();
    let (state, before) = dropdown_desk(&catalog);

    let (state, action) = tap_dropdown_key(state);
    assert_eq!(
        action,
        DesktopAction::None,
        "putting it away starts nothing"
    );
    assert!(!presentation(&state, DROPDOWN).shown);
    assert!(
        state.windows.iter().any(|window| window.id == DROPDOWN),
        "out of sight its shell keeps running"
    );
    assert_eq!(
        state.focused_window,
        Some(before),
        "the keyboard goes back to the window that had it"
    );

    let (state, action) = tap_dropdown_key(state);
    assert_eq!(
        action,
        DesktopAction::None,
        "bringing it back starts nothing"
    );
    assert!(presentation(&state, DROPDOWN).shown);
    assert_eq!(state.focused_window, Some(DROPDOWN));
    assert_eq!(dropdown_window(&state), Some(DROPDOWN));
}

#[test]
fn a_click_elsewhere_leaves_the_dropdown_standing_and_the_key_takes_the_keyboard_back() {
    let catalog = type_ahead_terminal();
    let (mut state, other) = dropdown_desk(&catalog);
    focus_and_raise(&mut state, other);
    let state = migrate_state(state);
    assert!(
        presentation(&state, DROPDOWN).shown,
        "only its key puts it away"
    );

    let (state, _) = tap_dropdown_key(state);
    assert!(presentation(&state, DROPDOWN).shown);
    assert_eq!(
        state.focused_window,
        Some(DROPDOWN),
        "the key brings it to the keyboard rather than putting it away"
    );

    let (state, _) = tap_dropdown_key(state);
    assert!(!presentation(&state, DROPDOWN).shown);
    assert_eq!(state.focused_window, Some(other));
}

#[test]
fn the_dropdown_keeps_the_height_it_was_dragged_to() {
    let catalog = type_ahead_terminal();
    let (mut state, _) = dropdown_desk(&catalog);
    let area = work_area(shell_outputs(&state)[0]);
    let index = state
        .windows
        .iter()
        .position(|window| window.id == DROPDOWN)
        .expect("the drop-down is there");
    let dragged = area.height * 3 / 4;
    state.windows[index].rectangle.height = dragged;
    let share =
        u32::try_from((dragged * 10_000 + area.height / 2) / area.height).expect("a share fits");

    let (state, action) = tap_dropdown_key(state);
    assert_eq!(
        action,
        DesktopAction::SavePersistentState { request: None },
        "the new height is kept across sessions"
    );
    assert_eq!(
        persistent_state(&state).dropdown_terminal_height,
        Some(share)
    );

    let (state, action) = tap_dropdown_key(state);
    assert_eq!(
        action,
        DesktopAction::None,
        "an unchanged height is not saved again"
    );
    assert_eq!(
        window_rectangle(&state, DROPDOWN),
        Rect {
            height: dragged,
            ..dropdown_strip(&state, share)
        },
        "it comes back exactly as tall as it was left"
    );
}

#[test]
fn only_the_dropdown_launch_becomes_the_dropdown_and_a_closed_one_starts_afresh() {
    let catalog = type_ahead_terminal();
    let (state, _) = dropdown_desk(&catalog);

    let (state, action, _) = press_key(state, desktop_shortcut_modifiers(), TERMINAL_EVDEV_CODE);
    let DesktopAction::LaunchApplication {
        launch_context,
        rectangle,
        ..
    } = action
    else {
        panic!("Super+Q starts SeedTerm: {action:?}");
    };
    let state = arrive(state, window_of_launch(71, launch_context, rectangle, true));
    assert_eq!(dropdown_window(&state), Some(DROPDOWN));
    assert!(bar_window_order(&state).contains(&71));

    let mut state = state;
    state.windows.retain(|window| window.id != DROPDOWN);
    let state = migrate_state(state);
    assert_eq!(dropdown_window(&state), None);
    let (_, action) = tap_dropdown_key(state);
    assert!(
        matches!(action, DesktopAction::LaunchApplication { .. }),
        "a press with no drop-down starts one: {action:?}"
    );
}
