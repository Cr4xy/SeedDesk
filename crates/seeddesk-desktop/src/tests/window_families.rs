/// Desk fixture with a Mutator window, its client's Open dialog in front holding keyboard focus,
/// and a terminal beside them.
fn dialog_desk() -> DesktopState {
    let mut state = desk_state();
    state.windows = vec![
        DesktopWindow {
            launch_context: 0,
            title: "Files".to_owned(),
            ..window_at(1, MUTATOR_APPLICATION_ID)
        },
        DesktopWindow {
            launch_context: 0,
            title: "Terminal".to_owned(),
            ..window_at(2, TERMINAL_APPLICATION_ID)
        },
        DesktopWindow {
            launch_context: 0,
            title: "Open".to_owned(),
            parent: Some(1),
            ..window_at(3, MUTATOR_APPLICATION_ID)
        },
    ];
    state.focused_window = Some(3);
    migrate_state(state)
}

/// That fixture with the terminal typed into and in front, which is where
/// switching away from the dialog's own program leaves it.
fn dialog_desk_from_the_terminal() -> DesktopState {
    let mut state = dialog_desk();
    state.windows.swap(1, 2);
    state.focused_window = Some(2);
    migrate_state(state)
}

/// Clicks the bar button of the place `window` stands for, exactly as the
/// pointer does: onto the chip, then a click on the chip that opened under
/// it.
fn press_the_chip_of(state: DesktopState, window: u64) -> DesktopState {
    let resting = window_button(&state, window);
    let hovered = pointing_at(state, centre_of(resting));
    let chip = window_button(&hovered, window);
    let (pressed, action) = press_in(hovered, chip);
    assert_eq!(
        action,
        DesktopAction::None,
        "switching to a window asks the broker for nothing"
    );
    pressed
}

#[test]
fn a_window_a_program_opened_for_itself_takes_no_place_of_its_own() {
    let state = dialog_desk();
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![1], vec![2]],
        "a dialog stands in the place of the window it belongs to rather than \
         putting a second button for one program on the strip"
    );
    assert_eq!(
        switcher_order(&state),
        vec![1, 2],
        "and is walked to through that window's row rather than carrying one \
         of its own"
    );
    assert!(
        window_has_button(&state, 3),
        "there is still a way back to it, which is that place's own button"
    );
}

#[test]
fn the_chip_of_a_place_wears_the_keyboard_its_dialog_holds() {
    let state = dialog_desk();
    let mut outline = Vec::new();
    push_border(
        &mut outline,
        window_button(&state, 1),
        window_button_focus_edge_rgba(),
    );
    for edge in &outline {
        assert!(
            state.scene.contains(edge),
            "the chip standing for the dialog's own place must wear the edge {edge:?}"
        );
    }
    assert_eq!(
        state
            .scene
            .iter()
            .filter(|element| element.rgba == window_button_focus_edge_rgba())
            .count(),
        outline.len(),
        "and it is the only chip the strip marks, because one program is being \
         typed into"
    );
}

#[test]
fn a_chip_of_several_windows_is_about_the_one_whose_dialog_is_being_answered() {
    let mut state = desk_state();
    state.windows = vec![
        window_at(1, MUTATOR_APPLICATION_ID),
        window_at(2, MUTATOR_APPLICATION_ID),
        DesktopWindow {
            launch_context: 0,
            parent: Some(1),
            ..window_at(3, MUTATOR_APPLICATION_ID)
        },
    ];
    state.focused_window = Some(3);
    let state = migrate_state(state);
    let listed = bar_entries(&state);
    assert_eq!(listed.len(), 1, "one program keeps one place");
    assert_eq!(
        listed[0].windows,
        vec![1, 2],
        "and the dialog is not one of the windows that place lists"
    );
    assert_eq!(
        listed[0].window(),
        Some(1),
        "the chip is about the window whose dialog is being answered rather than \
         the one that happens to stand in front of it"
    );
}

#[test]
fn clicking_a_parent_keeps_its_dialog_above_it() {
    let mut state = dialog_desk();
    state
        .windows
        .iter_mut()
        .find(|window| window.id == 3)
        .expect("the fixture keeps its dialog")
        .rectangle = rect(100, 100, 200, 100);
    let response = handle_request(
        BrokerRequest::Event {
            state,
            event: DesktopEvent::PointerButton {
                origin: seeddesk_core::desktop_protocol::PointerButtonOrigin::Native,
                source_time: test_input_time(),
                press_sequence: test_pointer_sequence(DesktopPointerButtonState::Pressed),

                // An exposed part of the parent, outside the smaller
                // dialog standing over it.
                position: Point { x: 40.0, y: 40.0 },
                button: PRIMARY_POINTER_BUTTON,
                state: DesktopPointerButtonState::Pressed,
                target_window: Some(1),
            },
        },
        &DesktopPolicy::default(),
    );
    let (state, action) = expect_updated(response);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        state.focused_window,
        Some(1),
        "a non-modal child must not keep its parent from taking the keyboard"
    );
    assert_eq!(
        shown_windows(&state),
        vec![2, 1, 3],
        "raising a parent must carry its dialog above it rather than burying the dialog"
    );
}

#[test]
fn a_places_button_reaches_the_dialog_standing_in_it() {
    let state = dialog_desk_from_the_terminal();
    assert_eq!(shown_windows(&state), vec![1, 3, 2]);
    let pressed = press_the_chip_of(state, 1);
    assert_eq!(
        pressed.focused_window,
        Some(3),
        "pressing the place's button hands the keyboard to the dialog standing \
         in it, because a dialog on neither list has no other way to be reached"
    );
    assert_eq!(
        shown_windows(&pressed),
        vec![2, 1, 3],
        "and the window that place stands for comes out with it, under its own \
         dialog"
    );
}

#[test]
fn letting_alt_go_on_a_place_lands_on_the_dialog_standing_in_it() {
    let state = dialog_desk_from_the_terminal();
    assert_eq!(
        switcher_order(&state),
        vec![2, 1],
        "the walk starts at the place the keyboard is in"
    );
    let walking = tab(state, alt());
    assert_eq!(
        walked_to(&walking),
        1,
        "one step leaves the terminal for the place behind it"
    );
    let switched = release_alt(walking);
    assert_eq!(
        switched.focused_window,
        Some(3),
        "and letting Alt go lands on the dialog standing in that place"
    );
    assert_eq!(shown_windows(&switched), vec![2, 1, 3]);
}

#[test]
fn the_walk_leaves_a_window_that_becomes_a_dialog_while_it_stands() {
    let mut state = dialog_desk_from_the_terminal();
    state.windows.retain(|window| window.id != 3);
    let state = migrate_state(state);
    let mut walking = tab(state, alt());
    assert_eq!(walked_to(&walking), 1);
    // The Mutator client states, mid-gesture, that its window is a dialog of
    // the terminal.
    let window = walking
        .windows
        .iter_mut()
        .find(|window| window.id == 1)
        .expect("the fixture keeps its Mutator window");
    window.parent = Some(2);
    let settled = migrate_state(walking);
    assert!(
        switcher_state(&settled).is_none(),
        "one place left is nothing to walk"
    );
}

#[test]
fn a_dialog_of_a_dialog_stands_in_the_place_at_the_end_of_the_chain() {
    let mut state = dialog_desk_from_the_terminal();
    state.windows.push(DesktopWindow {
        launch_context: 0,
        title: "Overwrite?".to_owned(),
        parent: Some(3),
        ..window_at(4, MUTATOR_APPLICATION_ID)
    });
    let state = migrate_state(state);
    assert_eq!(
        window_place(&state, 4),
        1,
        "the chain is walked to its end rather than one step up"
    );
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![1], vec![2]],
        "so a dialog's own dialog puts no button on the strip either"
    );
    assert_eq!(switcher_order(&state), vec![2, 1]);
    let pressed = press_the_chip_of(state, 1);
    assert_eq!(
        pressed.focused_window,
        Some(4),
        "and the place's button reaches the end of the chain"
    );
    assert_eq!(
        shown_windows(&pressed),
        vec![2, 1, 3, 4],
        "with the whole of it out in the order it already stood in"
    );
}

#[test]
fn a_place_holding_two_dialogs_brings_both_out_and_lands_on_the_front_one() {
    let mut state = dialog_desk_from_the_terminal();
    state.windows.push(DesktopWindow {
        launch_context: 0,
        title: "Print".to_owned(),
        parent: Some(1),
        ..window_at(4, MUTATOR_APPLICATION_ID)
    });
    let state = migrate_state(state);
    assert_eq!(listed_places(desk_shell(), &state), vec![vec![1], vec![2]]);
    let pressed = press_the_chip_of(state, 1);
    assert_eq!(
        shown_windows(&pressed),
        vec![2, 1, 3, 4],
        "every dialog of the place comes out above the window it belongs to, \
         in the order they were already stacked in"
    );
    assert_eq!(
        pressed.focused_window,
        Some(4),
        "and the one that was in front is the one typed into"
    );
}

#[test]
fn putting_a_place_away_takes_the_dialog_standing_in_it_with_it() {
    let mut state = dialog_desk();
    minimize_window(&mut state, 1);
    assert!(
        !presentation(&state, 1).shown && !presentation(&state, 3).shown,
        "a dialog left on the screen after the window it belongs to was put \
         away is a window with nothing behind it to answer"
    );
    assert_eq!(
        state.focused_window,
        Some(2),
        "and the keyboard moves to what is left on the screen"
    );
    let state = migrate_state(state);
    assert!(
        !presentation(&state, 3).shown,
        "a window reachable through its place's button is not one the desktop \
         has stranded"
    );
    let pressed = press_the_chip_of(state, 1);
    assert!(
        presentation(&pressed, 1).shown && presentation(&pressed, 3).shown,
        "and that button brings the whole place back"
    );
    assert_eq!(pressed.focused_window, Some(3));
}

#[test]
fn a_dialog_opening_and_closing_leaves_the_remembered_strip_order_alone() {
    let mut state = dialog_desk();
    state.windows.retain(|window| window.id != 3);
    let mut state = migrate_state(state);
    update_generation_state(&mut state, |generation| {
        generation.bar_order = vec![2, 1];
    });
    let placed = listed_places(desk_shell(), &state);
    assert_eq!(
        placed,
        vec![vec![2], vec![1]],
        "the fixture must stand the strip in an order a drag left it in"
    );

    let mut opened = state.clone();
    opened.windows.push(DesktopWindow {
        launch_context: 0,
        title: "Open".to_owned(),
        parent: Some(1),
        ..window_at(3, MUTATOR_APPLICATION_ID)
    });
    let mut opened = migrate_state(opened);
    assert_eq!(
        listed_places(desk_shell(), &opened),
        placed,
        "a dialog opening puts no button on the strip and moves none of them"
    );
    // A drag remembers the strip afresh while the dialog stands, which is
    // the moment a place could be dropped from the strip's memory.
    materialize_bar_order(&mut opened);

    let mut closed = opened.clone();
    closed.windows.retain(|window| window.id != 3);
    let closed = migrate_state(closed);
    assert_eq!(
        listed_places(desk_shell(), &closed),
        placed,
        "and closing it leaves every place exactly where it stood"
    );
    assert_eq!(
        owned_generation_state(&closed).bar_order,
        vec![2, 1],
        "with nothing of the dialog left in the strip's memory"
    );
}

#[test]
fn a_dialog_whose_parent_is_gone_takes_a_place_of_its_own() {
    let mut state = dialog_desk();
    state.windows.retain(|window| window.id != 1);
    let state = migrate_state(state);
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![2], vec![3]],
        "a parent no window answers to leaves its child standing for itself"
    );
    assert_eq!(switcher_order(&state), vec![3, 2]);
}

#[test]
fn a_window_naming_a_parent_that_names_it_back_still_stands_on_the_strip() {
    let mut state = desk_state();
    state.windows = vec![
        DesktopWindow {
            launch_context: 0,
            parent: Some(2),
            ..window_at(1, MUTATOR_APPLICATION_ID)
        },
        DesktopWindow {
            launch_context: 0,
            parent: Some(1),
            ..window_at(2, TERMINAL_APPLICATION_ID)
        },
    ];
    state.focused_window = Some(1);
    let state = migrate_state(state);
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![1], vec![2]],
        "a ring of declared parents has no end to walk to, and a window standing \
         for nothing at all would be a window nothing reaches"
    );
    assert_eq!(switcher_order(&state), vec![1, 2]);
}

#[test]
fn activation_restores_a_minimized_family_here_but_not_on_another_desktop() {
    let mut state = dialog_desk();
    minimize_window(&mut state, 1);
    let state = drag_event(state, DesktopEvent::WindowActivationRequested { window: 1 });
    assert!(presentation(&state, 1).shown && presentation(&state, 3).shown);
    assert!(!window_membership(&state, 1).minimized && !window_membership(&state, 3).minimized);
    assert_eq!(state.focused_window, Some(3));
    let mut state = state;
    minimize_window(&mut state, 1);
    move_window_to_desktop(&mut state, 1, 1);
    let focused = state.focused_window;
    let state = drag_event(state, DesktopEvent::WindowActivationRequested { window: 1 });
    assert_eq!(state.focused_window, focused);
    assert!(window_membership(&state, 1).minimized && window_membership(&state, 3).minimized);
    assert!(!presentation(&state, 1).shown && !presentation(&state, 3).shown);
}

#[test]
fn attention_requests_do_not_activate_and_focus_clears_the_existing_mark() {
    let mut state = dialog_desk();
    let focused = state.focused_window;
    let order = window_order(&state);
    state = drag_event(state, DesktopEvent::WindowAttentionRequested { window: 2 });
    assert!(generation_state(&state).attention_windows.contains(&2));
    assert_eq!(state.focused_window, focused);
    assert_eq!(window_order(&state), order);
    state = drag_event(
        state,
        DesktopEvent::WindowAttentionRequested { window: 999 },
    );
    assert!(!generation_state(&state).attention_windows.contains(&999));
    reach_window(&mut state, 2);
    settle_window_attention(&mut state);
    assert!(!generation_state(&state).attention_windows.contains(&2));
}
