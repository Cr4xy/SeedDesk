#[test]
fn reference_layers_preserve_focus_family_order_and_fullscreen_priority() {
    let mut state = dialog_desk();
    state.focused_window = Some(2);
    let rectangles = state
        .windows
        .iter()
        .map(|window| (window.id, window.rectangle))
        .collect::<BTreeMap<_, _>>();
    set_window_keep_above(&mut state, 3, true);
    assert_eq!(state.focused_window, Some(2));
    for member in [1, 3] {
        assert!(window_membership(&state, member).keep_above);
    }
    focus_and_raise(&mut state, 2);
    assert_eq!(window_order(&state), vec![2, 1, 3]);
    assert_eq!(
        state.focused_window,
        Some(2),
        "keep-above never takes keyboard activation"
    );
    for window in &state.windows {
        assert_eq!(window.rectangle, rectangles[&window.id]);
    }
    fullscreen_window(&mut state, 2);
    assert_eq!(
        window_order(&state),
        vec![1, 3, 2],
        "fullscreen is above the reference layer"
    );
    unfullscreen_window(&mut state, 2);
    assert_eq!(window_order(&state), vec![2, 1, 3]);
    state.windows.push(DesktopWindow {
        title: "Second reference".into(),
        ..window_at(4, TERMINAL_APPLICATION_ID)
    });
    let mut state = migrate_state(state);
    set_window_keep_above(&mut state, 4, true);
    focus_and_raise(&mut state, 1);
    assert_eq!(
        window_order(&state),
        vec![2, 4, 1, 3],
        "raising within a layer keeps the whole family together"
    );
}

#[test]
fn switching_from_fullscreen_exposes_the_normal_typing_target_with_reference_windows() {
    let mut state = dialog_desk();
    state.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    state.windows.push(DesktopWindow {
        parent: Some(2),
        client_modal: true,
        ..window_at(5, TERMINAL_APPLICATION_ID)
    });
    let mut state = migrate_state(state);
    set_window_keep_above(&mut state, 1, true);
    fullscreen_window(&mut state, 2);
    focus_and_raise(&mut state, 5);
    assert_eq!(
        window_order(&state),
        vec![4, 1, 3, 2, 5],
        "the active fullscreen family and its modal child stand above the reference family"
    );

    let walking = tab(tab(state, alt()), alt());
    assert_eq!(walked_to(&walking), 4);
    assert_eq!(
        walking.focused_window,
        Some(5),
        "walking does not switch before Alt is released"
    );
    let state = release_alt(walking);
    assert_eq!(state.focused_window, Some(4));
    assert_eq!(window_order(&state), vec![2, 5, 4, 1, 3], "the deliberate switch exposes the normal window above the outgoing fullscreen family while preserving the reference layer");
    let (state, action, consumed) = press_key(state, MOD_NONE, 30);
    assert_eq!(action, DesktopAction::None);
    assert!(
        !consumed,
        "ordinary typing is forwarded to the selected client"
    );
    assert_eq!(state.focused_window, Some(4));

    let walking = tab(tab(state, alt()), alt());
    assert_eq!(walked_to(&walking), 2);
    let state = release_alt(walking);
    assert_eq!(
        state.focused_window,
        Some(5),
        "returning to the fullscreen family restores its modal typing target"
    );
    assert_eq!(window_order(&state), vec![4, 1, 3, 2, 5]);
}

#[test]
fn background_fullscreen_cannot_promote_itself_above_the_reference_or_typing_window() {
    let mut state = dialog_desk();
    state.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    let mut state = migrate_state(state);
    set_window_keep_above(&mut state, 1, true);
    focus_and_raise(&mut state, 4);
    let order = window_order(&state);
    assert_eq!(order, vec![2, 4, 1, 3]);
    let state = window_request(state, 2, WindowStateRequest::Fullscreen);
    assert!(presentation(&state, 2).fullscreen);
    assert_eq!(state.focused_window, Some(4));
    assert_eq!(
        window_order(&state),
        order,
        "a background client's fullscreen request has no activation or layer authority"
    );
    let mut state = state;
    fullscreen_window(&mut state, 2);
    assert_eq!(
        state.focused_window,
        Some(2),
        "the user's own fullscreen action still activates"
    );
    assert_eq!(window_order(&state), vec![4, 1, 3, 2]);
}

#[test]
fn arrival_activation_and_desktop_switch_settle_the_new_fullscreen_focus_layer() {
    let mut state = dialog_desk();
    set_window_keep_above(&mut state, 1, true);
    fullscreen_window(&mut state, 2);
    // The broker appends a desktop-initiated foreground arrival. Its focus
    // must retire the old fullscreen priority without changing family order.
    state.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    let mut state = drag_event(
        state,
        DesktopEvent::WindowArrived {
            window: 4,
            desktop_initiated: true,
        },
    );
    assert_eq!(state.focused_window, Some(4));
    assert_eq!(window_order(&state), vec![2, 4, 1, 3]);

    fullscreen_window(&mut state, 2);
    state.windows.push(DesktopWindow {
        mapped: false,
        ..window_at(6, TERMINAL_APPLICATION_ID)
    });
    state = drag_event(state, DesktopEvent::WindowActivationRequested { window: 6 });
    assert_eq!(state.focused_window, Some(6));
    assert_eq!(window_order(&state), vec![4, 2, 6, 1, 3], "activation before first map retires fullscreen priority while retaining ordinary family order");

    move_window_to_desktop(&mut state, 4, 1);
    switch_virtual_desktop(&mut state, 1);
    assert_eq!(state.focused_window, Some(4));
    switch_virtual_desktop(&mut state, 0);
    set_window_all_desktops(&mut state, 1, true);
    fullscreen_window(&mut state, 2);
    switch_virtual_desktop(&mut state, 1);
    assert_eq!(state.focused_window, Some(4));
    assert!(!presentation(&state, 2).shown);
    assert!(presentation(&state, 1).shown && presentation(&state, 3).shown);
    switch_virtual_desktop(&mut state, 0);
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(
        state.windows.last().unwrap().id,
        2,
        "remembered active fullscreen focus returns above the shared reference family"
    );
}

#[test]
fn all_desktops_share_one_family_and_minimize_globally_then_unshare_here() {
    let mut state = dialog_desk();
    set_window_all_desktops(&mut state, 3, true);
    let ids = state
        .windows
        .iter()
        .map(|window| window.id)
        .collect::<BTreeSet<_>>();
    for desktop in 0..VIRTUAL_DESKTOP_COUNT {
        switch_virtual_desktop(&mut state, desktop);
        for member in [1, 3] {
            assert!(presentation(&state, member).shown);
            assert!(window_membership(&state, member).all_desktops);
        }
        assert!(bar_entries(&state)
            .iter()
            .any(|entry| entry.windows.contains(&1)));
        assert_eq!(
            state
                .windows
                .iter()
                .map(|window| window.id)
                .collect::<BTreeSet<_>>(),
            ids
        );
        validate_virtual_desktops(&generation_state(&state)).unwrap();
    }
    minimize_window(&mut state, 1);
    switch_virtual_desktop(&mut state, 1);
    assert!(!presentation(&state, 1).shown && !presentation(&state, 3).shown);
    state = drag_event(state, DesktopEvent::WindowActivationRequested { window: 1 });
    assert_eq!(
        active_virtual_desktop(&state),
        1,
        "a valid activation stays on the current shared desktop"
    );
    assert!(presentation(&state, 1).shown && presentation(&state, 3).shown);
    set_window_all_desktops(&mut state, 1, false);
    for member in [1, 3] {
        let membership = window_membership(&state, member);
        assert!(!membership.all_desktops);
        assert_eq!(membership.desktop, 1);
    }
    validate_virtual_desktops(&generation_state(&state)).unwrap();
    switch_virtual_desktop(&mut state, 0);
    assert!(!presentation(&state, 1).shown && !presentation(&state, 3).shown);
}

#[test]
fn explicit_desktop_moves_clear_sharing_even_when_naming_its_home() {
    let mut state = dialog_desk();
    set_window_all_desktops(&mut state, 1, true);
    move_window_to_desktop(&mut state, 3, 0);
    for member in [1, 3] {
        assert!(!window_membership(&state, member).all_desktops);
    }
    switch_virtual_desktop(&mut state, 1);
    assert!(!presentation(&state, 1).shown && !presentation(&state, 3).shown);
    switch_virtual_desktop(&mut state, 0);
    set_window_all_desktops(&mut state, 1, true);
    move_window_to_desktop(&mut state, 1, 2);
    for member in [1, 3] {
        assert_eq!(window_membership(&state, member).desktop, 2);
        assert!(!window_membership(&state, member).all_desktops);
        assert!(!presentation(&state, member).shown);
    }
}

#[test]
fn reference_flags_migrate_and_follow_live_parent_changes_without_replacing_windows() {
    let legacy: VirtualDesktopWindow =
        serde_json::from_value(serde_json::json!({"desktop":0,"minimized":false})).unwrap();
    assert!(!legacy.keep_above && !legacy.all_desktops);
    let mut state = dialog_desk();
    set_window_keep_above(&mut state, 1, true);
    set_window_all_desktops(&mut state, 1, true);
    let mut state = migrate_state(state);
    state.windows.push(DesktopWindow {
        parent: Some(1),
        title: "Late child".into(),
        ..window_at(4, MUTATOR_APPLICATION_ID)
    });
    state = drag_event(state, DesktopEvent::StateChanged);
    assert!(window_membership(&state, 4).keep_above && window_membership(&state, 4).all_desktops);
    let focused = state.focused_window;
    let geometry = window_rectangle(&state, 4);
    state
        .windows
        .iter_mut()
        .find(|window| window.id == 4)
        .unwrap()
        .parent = Some(2);
    state = drag_event(state, DesktopEvent::StateChanged);
    assert!(!window_membership(&state, 4).keep_above && !window_membership(&state, 4).all_desktops);
    assert_eq!(state.focused_window, focused);
    assert_eq!(window_rectangle(&state, 4), geometry);
    state.windows.retain(|window| ![1, 3].contains(&window.id));
    let state = migrate_state(state);
    assert!(!generation_state(&state).desktops.windows.contains_key(&1));
    assert!(!generation_state(&state).desktops.windows.contains_key(&3));
}

#[test]
fn reference_menu_actions_dispatch_to_the_held_family_without_activation() {
    for action in [
        WindowMenuAction::SetKeepAbove { enabled: true },
        WindowMenuAction::SetAllDesktops { enabled: true },
    ] {
        let state = dialog_desk();
        let (mut state, _) = right_press_in(state.clone(), window_button(&state, 1));
        let focus = state.focused_window;
        // GUI row construction is owned separately; exercise the existing
        // selected-target action consumer through a held real window menu.
        let mut layout = shown_menu(&state);
        layout.rows[0].action = action;
        state.pointer = center_of(layout.rows[0].rectangle);
        assert_eq!(
            handle_window_menu_press(&mut state, &layout),
            DesktopAction::None
        );
        assert_eq!(state.focused_window, focus);
        let settings = reference_window_settings(&state, 3).unwrap();
        assert_eq!(
            settings.keep_above,
            matches!(action, WindowMenuAction::SetKeepAbove { .. })
        );
        assert_eq!(
            settings.all_desktops,
            matches!(action, WindowMenuAction::SetAllDesktops { .. })
        );
        assert!(reference_window_settings(&state, 999).is_none());
        lock_desktop(&mut state);
        assert!(reference_window_settings(&state, 1).is_none());
    }
}

#[test]
fn leaving_fullscreen_for_a_drag_keeps_the_target_when_its_layer_changes() {
    let mut state = dialog_desk();
    set_window_keep_above(&mut state, 1, true);
    let reference = window_rectangle(&state, 3);
    fullscreen_window(&mut state, 2);
    let filled = window_rectangle(&state, 2);
    assert_eq!(state.windows.last().unwrap().id, 2);
    let grab = pt(f64::from(filled.x + 100), f64::from(filled.y + 20));
    state.pointer = grab;
    assert!(take_arranged_window_off_its_slot(
        &mut state,
        2,
        PRIMARY_POINTER_BUTTON,
        grab
    ));
    assert_eq!(window_order(&state), vec![2, 1, 3]);
    assert_eq!(
        window_rectangle(&state, 3),
        reference,
        "the reference window is never resized or moved by another window's drag"
    );
    assert_ne!(window_rectangle(&state, 2), filled);
    assert!(!presentation(&state, 2).fullscreen);
}
