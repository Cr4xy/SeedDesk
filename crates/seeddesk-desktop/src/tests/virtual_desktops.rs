fn desktop_shortcut_modifiers() -> ShortcutModifiers {
    MOD_SUPER
}

fn switch_desktop_with_shortcut(state: DesktopState, desktop: usize) -> DesktopState {
    let state = physical_key_state(state, desktop_shortcut_modifiers());
    let before = state.clone();
    let (state, action, consumed) = press_key(
        state,
        desktop_shortcut_modifiers(),
        DESKTOP_EVDEV_CODES[desktop],
    );
    assert_eq!(action, DesktopAction::None);
    assert!(consumed, "Super+F{} belongs to the desktop", desktop + 1);
    validate_migration(&before, &state).expect("a desktop switch must be a valid migration");
    assert_eq!(active_virtual_desktop(&state), desktop);
    state
}

/// The same desktop with every display switching together, the way a person
/// who unticked "Each display switches its own desktop" has it.
fn switching_together(mut state: DesktopState) -> DesktopState {
    set_desktop_switching(&mut state, DesktopSwitching::Together);
    migrate_state(state)
}

fn window_membership(state: &DesktopState, window: u64) -> VirtualDesktopWindow {
    *generation_state(state)
        .desktops
        .windows
        .get(&window)
        .unwrap_or_else(|| panic!("window {window} must have a desktop"))
}

#[test]
fn a_session_begins_on_desktop_one_and_every_output_switches_together() {
    let state = switching_together(two_desk_state());
    assert_eq!(active_virtual_desktop(&state), 0);
    assert!(presentation(&state, 1).shown && presentation(&state, 2).shown);

    let state = switch_desktop_with_shortcut(state, 1);
    assert_eq!(state.focused_window, None, "an empty desktop has no focus");
    assert!(
        state
            .windows
            .iter()
            .all(|window| !window.presentation.shown),
        "none of desktop 1's windows are rendered on desktop 2"
    );
    assert!(
        bar_entries(&state)
            .iter()
            .all(|entry| entry.windows.is_empty()),
        "desktop 2's bars list none of desktop 1's windows"
    );

    let composed = compose_scene(&state, None, SceneDetail::FULL);
    for output in &state.outputs {
        let buttons = virtual_desktop_buttons(shell(*output), ORIGINAL_DESKTOP_COUNT);
        assert_eq!(buttons.len(), ORIGINAL_DESKTOP_COUNT);
        for (desktop, rectangle) in buttons {
            let expected = if desktop == 1 {
                button_armed_rgba()
            } else {
                desktop_button_rgba()
            };
            assert!(
                composed.elements.iter().any(|element| {
                    element.rectangle == SceneRect::from_logical(rectangle)
                        && element.rgba == expected
                }),
                "output {output:?} must draw desktop {} in its shared active state",
                desktop + 1
            );
        }
    }

    let state = switch_desktop_with_shortcut(state, 0);
    assert!(presentation(&state, 1).shown && presentation(&state, 2).shown);
    assert_eq!(state.focused_window, Some(1));
}

#[test]
fn every_super_function_key_selects_the_desktop_with_its_number() {
    for desktop in 0..ORIGINAL_DESKTOP_COUNT {
        let state = switch_desktop_with_shortcut(desk_state(), desktop);
        assert_eq!(active_virtual_desktop(&state), desktop);
    }
}

#[test]
fn a_delayed_launch_stays_with_the_desktop_where_it_was_requested() {
    let catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620)]);
    let mut state = switch_desktop_with_shortcut(desk_state(), 1);
    state.repository_catalog_id.clone_from(&catalog.identity);
    let (state, action, consumed) =
        press_key(state, desktop_shortcut_modifiers(), TERMINAL_EVDEV_CODE);
    assert!(consumed);
    let DesktopAction::LaunchApplication { launch_context, .. } = action else {
        panic!("Super+Q must launch SeedTerm");
    };
    assert_eq!(
        virtual_desktop_from_launch_context(launch_context),
        Some(1),
        "the launch carries desktop 2 even if its first window appears later"
    );
    assert_ne!(
        launch_context,
        virtual_desktop_launch_context(1),
        "and a serial of its own beside it, so two launches from one desktop stay two"
    );

    let mut state = switch_desktop_with_shortcut(state, 0);
    let mut delayed = window_at(4, SEEDTERM_APPLICATION_ID);
    delayed.launch_context = launch_context;
    state.windows.push(delayed);
    // A newly mapped window ordinarily arrives with broker focus. It may not
    // steal input when the desktop it belongs to is not visible.
    state.focused_window = Some(4);
    let state = migrate_state(state);
    assert_eq!(window_membership(&state, 4).desktop, 1);
    assert!(!presentation(&state, 4).shown);
    assert_eq!(state.focused_window, Some(1));
    assert!(!bar_entries(&state)
        .iter()
        .any(|entry| entry.windows.contains(&4)));

    let state = switch_desktop_with_shortcut(state, 1);
    assert!(presentation(&state, 4).shown);
    assert_eq!(state.focused_window, Some(4));
    assert_eq!(switcher_order(&state), vec![4]);
    assert!(bar_entries(&state)
        .iter()
        .any(|entry| entry.windows.contains(&4)));
    assert!(!presentation(&state, 1).shown && !presentation(&state, 2).shown);
}

#[test]
fn a_window_a_program_opens_for_itself_lands_on_the_active_desktop() {
    // The broker attaches the program's initial launch_context (desktop 1) to every window it ever
    // opens, so later self-opened windows (WindowArrival::Opened) must land on the active desktop
    // instead.
    let mut state = switch_desktop_with_shortcut(desk_state(), 2);
    let mut opened = window_at(4, SEEDTERM_APPLICATION_ID);
    opened.launch_context = virtual_desktop_launch_context(0);
    opened.arrival = WindowArrival::Opened;
    state.windows.push(opened);
    state.focused_window = Some(4);
    let state = migrate_state(state);
    assert_eq!(window_membership(&state, 4).desktop, 2);
    assert!(presentation(&state, 4).shown);
    assert_eq!(state.focused_window, Some(4));
    assert!(bar_entries(&state)
        .iter()
        .any(|entry| entry.windows.contains(&4)));

    // Once joined, the window stays with the desktop it arrived on rather
    // than with the desktop its program was started on.
    let state = switch_desktop_with_shortcut(state, 0);
    assert!(!presentation(&state, 4).shown);
    assert_ne!(state.focused_window, Some(4));
    assert!(!bar_entries(&state)
        .iter()
        .any(|entry| entry.windows.contains(&4)));
    let state = switch_desktop_with_shortcut(state, 2);
    assert!(presentation(&state, 4).shown);
    assert_eq!(state.focused_window, Some(4));
}

#[test]
fn a_parent_and_dialog_arriving_together_share_the_parents_desktop() {
    let mut state = desk_state();
    let mut parent = window_at(4, MUTATOR_APPLICATION_ID);
    parent.launch_context = virtual_desktop_launch_context(2);
    let mut dialog = window_at(5, MUTATOR_APPLICATION_ID);
    dialog.parent = Some(4);
    // Deliberately disagree with the parent and put the child first. Parent
    // ownership, not stacking order or the child's context, decides.
    dialog.launch_context = virtual_desktop_launch_context(0);
    // A dialog is what its program opened for itself, which on its own would
    // send it to the active desktop; the declared parent outranks that too.
    dialog.arrival = WindowArrival::Opened;
    state.windows.splice(0..0, [dialog, parent]);
    state.focused_window = Some(5);

    let state = migrate_state(state);
    assert_eq!(window_membership(&state, 4).desktop, 2);
    assert_eq!(window_membership(&state, 5).desktop, 2);
    assert!(!presentation(&state, 4).shown && !presentation(&state, 5).shown);
    assert_eq!(state.focused_window, Some(1));

    let state = switch_desktop_with_shortcut(state, 2);
    assert!(presentation(&state, 4).shown && presentation(&state, 5).shown);
    assert_eq!(
        switcher_order(&state),
        vec![4],
        "a dialog remains part of its parent's one window-management place"
    );
}

#[test]
fn focus_and_minimize_state_are_independent_on_each_desktop() {
    let mut state = desk_state();
    focus_and_raise(&mut state, 2);
    let state = migrate_state(state);
    assert_eq!(state.focused_window, Some(2));

    let mut state = switch_desktop_with_shortcut(state, 1);
    let mut second_desktop_window = window_at(4, MUTATOR_APPLICATION_ID);
    second_desktop_window.launch_context = virtual_desktop_launch_context(1);
    state.windows.push(second_desktop_window);
    state.focused_window = Some(4);
    let state = migrate_state(state);
    assert_eq!(state.focused_window, Some(4));

    let state = switch_desktop_with_shortcut(state, 0);
    assert_eq!(state.focused_window, Some(2));
    let state = window_request(state, 1, WindowStateRequest::Minimize);
    assert!(window_membership(&state, 1).minimized);
    assert!(presentation(&state, 1).minimized);
    assert!(!presentation(&state, 1).shown);

    let state = switch_desktop_with_shortcut(state, 1);
    assert_eq!(state.focused_window, Some(4));
    assert!(presentation(&state, 1).minimized);
    assert!(!presentation(&state, 2).shown && !presentation(&state, 2).minimized);
    assert!(presentation(&state, 4).shown);
    let state = switch_desktop_with_shortcut(state, 0);
    assert_eq!(state.focused_window, Some(2));
    assert!(
        !presentation(&state, 1).shown && window_membership(&state, 1).minimized,
        "desktop 1 remembers its own minimized window"
    );
    assert!(!presentation(&state, 4).shown);
    assert!(!presentation(&state, 4).minimized);
    let mut state = migrate_state(state);
    assert!(presentation(&state, 1).minimized);
    reach_window(&mut state, 1);
    assert!(presentation(&state, 1).shown && !presentation(&state, 1).minimized);
}

#[test]
fn shell_focuslessness_does_not_erase_the_window_a_desktop_returns_to() {
    let mut state = desk_state();
    focus_and_raise(&mut state, 2);
    let mut state = migrate_state(state);
    assert_eq!(state.focused_window, Some(2));

    // A focus-taking shell surface can temporarily leave no client focused.
    // Switching closes that surface, so returning must still restore the
    // desktop's last client rather than replacing its memory with `None`.
    state.focused_window = None;
    let state = switch_desktop_with_shortcut(state, 1);
    let state = switch_desktop_with_shortcut(state, 0);
    assert_eq!(state.focused_window, Some(2));
}

#[test]
fn the_bar_indicator_is_clickable_and_exposes_named_buttons() {
    let state = desk_state();
    let third = virtual_desktop_buttons(shell(desk_output()), ORIGINAL_DESKTOP_COUNT)[2].1;
    let inspection = shell_hierarchy_at(&state, centre_of(third));
    let node = inspection.nodes.last().expect("the button is inspected");
    assert_eq!(node.label, "Desktop 3");
    assert_eq!(node.role, "button");
    assert!(node.interactive);
    assert_eq!(node.region, WidgetRegion::logical(third));

    let (state, action) = press_in(state, third);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(active_virtual_desktop(&state), 2);
}

#[test]
fn only_an_unmodified_super_function_key_switches_desktops() {
    for modifiers in [MOD_NONE, MOD_SUPER_CTRL, MOD_SUPER_ALT] {
        let (state, action, consumed) = press_key(desk_state(), modifiers, DESKTOP_EVDEV_CODES[1]);
        assert_eq!(action, DesktopAction::None);
        assert!(!consumed, "{modifiers:?}+F2 remains the application's key");
        assert_eq!(active_virtual_desktop(&state), 0);
    }
}

#[test]
fn virtual_desktop_state_rejects_cross_desktop_references() {
    let mut generation = GenerationState::default();
    generation.desktops.initialized = true;
    generation.desktops.windows.insert(
        7,
        VirtualDesktopWindow {
            desktop: 0,
            minimized: false,
            ..VirtualDesktopWindow::default()
        },
    );
    generation.desktops.bar_orders[1].push(7);
    assert!(validate_virtual_desktops(&generation).is_err());

    generation.desktops.bar_orders[1].clear();
    generation.desktops.focuses[1] = Some(7);
    assert!(validate_virtual_desktops(&generation).is_err());
}

#[test]
fn super_shift_function_keys_send_the_focused_window_without_switching_desktops() {
    for (desktop, &code) in DESKTOP_EVDEV_CODES
        .iter()
        .take(ORIGINAL_DESKTOP_COUNT)
        .enumerate()
    {
        let modifiers = MOD_SUPER_SHIFT;
        let before = physical_key_state(desk_state(), modifiers);
        let focused = before.focused_window.expect("the fixture has focus");
        let (state, action, consumed) = press_key(before.clone(), modifiers, code);
        assert!(consumed);
        assert_eq!(action, DesktopAction::None);
        assert_eq!(active_virtual_desktop(&state), 0);
        assert_eq!(window_membership(&state, focused).desktop, desktop as u8);
        assert_eq!(presentation(&state, focused).shown, desktop == 0);
        assert_eq!(state.windows.len(), before.windows.len());
        validate_migration(&before, &state).unwrap();
        validate_private_state(&state).unwrap();
    }
}

#[test]
fn moving_a_dialog_carries_its_whole_canonical_family_and_preserves_window_state() {
    let mut state = desk_state();
    for (id, parent) in [
        (4, None),
        (5, Some(4)),
        (6, Some(5)),
        (7, Some(4)),
        (8, None),
    ] {
        let mut window = window_at(id, MUTATOR_APPLICATION_ID);
        window.parent = parent;
        window.mapped = id != 6;
        window.presentation.maximized = id == 4;
        window.presentation.fullscreen = id == 5;
        state.windows.push(window);
    }
    let mut destination = window_at(9, MUTATOR_APPLICATION_ID);
    destination.launch_context = virtual_desktop_launch_context(1);
    state.windows.push(destination);
    state.focused_window = Some(5);
    let mut state = migrate_state(state);
    update_generation_state(&mut state, |generation| {
        generation.bar_order = vec![4, 2, 1, 8];
        generation.desktops.focuses[1] = Some(9);
        generation.desktops.bar_orders[1] = vec![9];
    });
    // Let the new family's bar entry commit before minimizing its sibling:
    // recovery restores a hidden arrival that has no displayed way back yet.
    minimize_window(&mut state, 7);
    assert!(
        window_membership(&state, 7).minimized,
        "the fixture has a minimized sibling before the move"
    );
    let before = state.clone();
    move_window_to_desktop(&mut state, 5, 1);
    assert_eq!(active_virtual_desktop(&state), 0);
    assert_eq!(state.focused_window, Some(8));
    for id in [4, 5, 6, 7] {
        assert_eq!(window_membership(&state, id).desktop, 1);
        assert!(!presentation(&state, id).shown);
    }
    assert!(window_membership(&state, 7).minimized);
    assert!(!window_membership(&state, 4).minimized);
    assert_eq!(
        window_membership(&state, 8).desktop,
        0,
        "a separate window of the same app stays"
    );
    let desktops = &generation_state(&state).desktops;
    assert_eq!(desktops.bar_orders[0], [2, 1, 8]);
    assert_eq!(desktops.bar_orders[1], [9, 4]);
    assert_eq!(desktops.focuses[1], Some(9));
    for (old, new) in before.windows.iter().zip(&state.windows) {
        assert_eq!(old.id, new.id);
        assert_eq!(old.rectangle, new.rectangle);
        assert_eq!(old.mapped, new.mapped);
        assert_eq!(old.application_id, new.application_id);
        assert_eq!(old.presentation.maximized, new.presentation.maximized);
        assert_eq!(old.presentation.fullscreen, new.presentation.fullscreen);
    }
    validate_private_state(&state).unwrap();
    validate_migration(&before, &state).unwrap();
    let mut reloaded = migrate_state(state.clone());
    assert_eq!(
        generation_state(&state).desktops,
        generation_state(&reloaded).desktops
    );
    let mut child = window_at(10, MUTATOR_APPLICATION_ID);
    child.parent = Some(4);
    child.arrival = WindowArrival::Opened;
    reloaded.windows.push(child);
    let reloaded = migrate_state(reloaded);
    assert_eq!(window_membership(&reloaded, 10).desktop, 1);
    let visited = switch_desktop_with_shortcut(reloaded, 1);
    assert!(presentation(&visited, 4).shown && presentation(&visited, 5).shown);
    assert!(!presentation(&visited, 7).shown);
    assert_eq!(visited.focused_window, Some(9));
}

#[test]
fn a_minimized_windows_menu_sends_it_without_restoring_or_switching() {
    let state = window_request(desk_state(), 1, WindowStateRequest::Minimize);
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let menu = shown_menu(&state);
    let (state, action) = press_in(state, menu_row(&menu, "Move to desktop 2"));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(active_virtual_desktop(&state), 0);
    assert!(window_membership(&state, 1).minimized);
    assert_eq!(window_membership(&state, 1).desktop, 1);
    assert!(!presentation(&state, 1).shown);
    assert!(window_menu_state(&state).is_none());
    let state = switch_desktop_with_shortcut(state, 1);
    assert!(!presentation(&state, 1).shown);
    assert!(bar_entries(&state)
        .iter()
        .any(|entry| entry.windows.contains(&1)));
}

#[test]
fn desktop_moves_ignore_missing_targets_invalid_desktops_and_locked_sessions() {
    let state = desk_state();
    for (target, desktop) in [(999, 1), (1, VIRTUAL_DESKTOP_COUNT), (1, 0)] {
        let mut moved = state.clone();
        move_window_to_desktop(&mut moved, target, desktop);
        assert_eq!(moved, state);
    }
    let (locked, _, _) = press_key(state, desktop_shortcut_modifiers(), LOCK_EVDEV_CODE);
    let mut moved = locked.clone();
    move_window_to_desktop(&mut moved, 1, 1);
    assert_eq!(moved, locked);
    let mut cyclic = desk_state();
    cyclic.windows[0].parent = Some(2);
    cyclic.windows[1].parent = Some(1);
    move_window_to_desktop(&mut cyclic, 1, 1);
    assert_eq!(window_membership(&cyclic, 1).desktop, 1);
    assert_eq!(window_membership(&cyclic, 2).desktop, 1);
    validate_private_state(&cyclic).unwrap();
}

/// Desktop 2 has a minimized window, another waiting candidate, and a window
/// it remembers using. Desktop 1 remains in use on both outputs.
fn desktop_attention_state() -> DesktopState {
    let mut state = switching_together(two_desk_state());
    for id in [4, 7, 9] {
        let mut window = window_at(id, &format!("desktop-attention-{id}"));
        window.launch_context = virtual_desktop_launch_context(1);
        window.presentation.minimized = id == 4;
        window.presentation.shown = !window.presentation.minimized;
        state.windows.push(window);
    }
    let state = migrate_state(state);
    let state = switch_desktop_with_shortcut(state, 1);
    assert_eq!(state.focused_window, Some(9));
    switch_desktop_with_shortcut(state, 0)
}

fn assert_desktop_attention(state: &DesktopState, desktop: usize, lit: bool, waiting: bool) {
    let composed = compose_scene(state, None, SceneDetail::FULL);
    let inventory = shell_ui_inventory(state);
    let label = if lit {
        format!("Desktop {}: attention lit", desktop + 1)
    } else if waiting {
        format!("Desktop {}: attention waiting", desktop + 1)
    } else {
        format!("Desktop {}", desktop + 1)
    };
    for output in &state.outputs {
        let rectangle = virtual_desktop_buttons(shell(*output), ORIGINAL_DESKTOP_COUNT)[desktop].1;
        let rgba = if lit {
            window_attention_rgba()
        } else if desktop == active_virtual_desktop(state) {
            button_armed_rgba()
        } else if rectangle.contains(state.pointer) {
            button_hover_rgba()
        } else {
            desktop_button_rgba()
        };
        assert!(composed.elements.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(rectangle) && element.rgba == rgba
        }));
        let inspection = shell_hierarchy_at(state, centre_of(rectangle));
        let node = inspection.nodes.last().unwrap();
        assert_eq!(node.label, label);
        assert_eq!(node.region, WidgetRegion::logical(rectangle));
        assert!(
            node.interactive,
            "colour changes never disable a desktop button"
        );
        assert!(
            inventory.nodes.iter().any(|node| {
                node.label == label
                    && node.region == WidgetRegion::logical(rectangle)
                    && node.interaction.enabled
                    && node.interaction.supports_press
            }),
            "the inventory must report the drawn attention state on every output"
        );
    }
}

#[test]
fn activation_on_another_desktop_flashes_without_switching_and_clicking_reaches_it() {
    let state = desktop_attention_state();
    let before = state.clone();
    let state = window_event(state, DesktopEvent::WindowActivationRequested { window: 4 });
    validate_migration(&before, &state).unwrap();
    assert_eq!(active_virtual_desktop(&state), 0);
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(
        state.windows, before.windows,
        "activation elsewhere neither restores nor raises"
    );
    assert_eq!(generation_state(&state).attention_windows, vec![4]);
    assert!(window_membership(&state, 4).minimized);
    assert_desktop_attention(&state, 0, false, false);
    assert_desktop_attention(&state, 1, true, true);
    assert!(state
        .wake_after_micros
        .is_some_and(|wait| wait <= ATTENTION_FLASH_HALF_MICROS));

    let state = woken_after(state, ATTENTION_FLASH_HALF_MICROS);
    assert_desktop_attention(&state, 1, false, true);
    let state = woken_after(state, ATTENTION_FLASH_HALF_MICROS);
    assert_desktop_attention(&state, 1, true, true);
    let state = woken_after(state, ATTENTION_FLASH_MICROS);
    assert_desktop_attention(&state, 1, true, true);
    let state = woken_after(state, ATTENTION_FLASH_HALF_MICROS);
    assert_desktop_attention(&state, 1, true, true);

    let button = virtual_desktop_buttons(shell(state.outputs[1]), ORIGINAL_DESKTOP_COUNT)[1].1;
    let (state, action) = press_in(state, button);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(active_virtual_desktop(&state), 1);
    assert_eq!(state.focused_window, Some(4));
    assert_eq!(state.windows.last().map(|window| window.id), Some(4));
    assert!(presentation(&state, 4).shown);
    assert!(!window_membership(&state, 4).minimized);
    assert!(generation_state(&state).attention_windows.is_empty());
    assert!(generation_state(&state).attention_flash.is_empty());
    assert_desktop_attention(&state, 1, false, false);
}

#[test]
fn entering_a_desktop_reaches_the_latest_request_after_flashing_and_reload() {
    let state = desktop_attention_state();
    let state = window_event(state, DesktopEvent::WindowActivationRequested { window: 4 });
    let state = window_event(state, DesktopEvent::WindowActivationRequested { window: 7 });
    let state = woken_after(state, ATTENTION_FLASH_MICROS);
    // Repeat 4 after both flash ages have stopped advancing. Request order,
    // rather than window ID or flash age, must still decide which one wins.
    let state = window_event(state, DesktopEvent::WindowActivationRequested { window: 4 });
    assert_eq!(generation_state(&state).attention_windows, vec![7, 4]);
    let state = migrate_state(state);
    assert_desktop_attention(&state, 1, true, true);
    for keyboard in [false, true] {
        let state = if keyboard {
            switch_desktop_with_shortcut(state.clone(), 1)
        } else {
            let button =
                virtual_desktop_buttons(shell(state.outputs[0]), ORIGINAL_DESKTOP_COUNT)[1].1;
            press_in(state.clone(), button).0
        };
        assert_eq!(state.focused_window, Some(4));
        assert_eq!(state.windows.last().map(|window| window.id), Some(4));
        assert_eq!(generation_state(&state).attention_windows, vec![7]);
        assert_desktop_attention(&state, 1, false, true);
        let state = window_event(state, DesktopEvent::WindowActivationRequested { window: 7 });
        assert_eq!(state.focused_window, Some(7));
        assert!(generation_state(&state).attention_windows.is_empty());
        assert_desktop_attention(&state, 1, false, false);
    }
}

#[test]
fn reaching_settings_from_the_status_bar_preserves_another_windows_attention() {
    let (_catalog, catalog_state) = control_state();
    let mut state = desktop_attention_state();
    state.repository_catalog_id = catalog_state.repository_catalog_id.clone();
    state
        .windows
        .iter_mut()
        .find(|window| window.id == 9)
        .unwrap()
        .application_id = Some(SETTINGS_APPLICATION_ID.to_owned());
    let state = window_event(state, DesktopEvent::WindowActivationRequested { window: 4 });
    assert_desktop_attention(&state, 1, true, true);
    ordinary_status(&state);
    let (state, action) = press_status_button(state, SystemButton::Audio);
    assert!(launched(&action).is_empty());
    assert_eq!(active_virtual_desktop(&state), 1);
    assert_eq!(state.focused_window, Some(9));
    assert_eq!(generation_state(&state).attention_windows, vec![4]);
    assert!(window_membership(&state, 4).minimized);
    assert!(!presentation(&state, 4).shown);
    assert_desktop_attention(&state, 1, false, true);
    // The active button retains its active colour; leaving reveals the
    // waiting desktop's orange button again, with the same waiting window.
    let state = switch_desktop_with_shortcut(state, 0);
    assert_desktop_attention(&state, 1, true, true);
    let state = switch_desktop_with_shortcut(state, 1);
    assert_eq!(state.focused_window, Some(4));
    assert!(generation_state(&state).attention_windows.is_empty());
}

#[test]
fn an_arrival_requesting_attention_on_another_desktop_lights_its_button() {
    let mut state = desktop_attention_state();
    let mut window = arriving_window(11, WindowArrival::Launched, None);
    window.launch_context = virtual_desktop_launch_context(1);
    state.windows.push(window);
    let state = window_event(
        state,
        DesktopEvent::WindowArrived {
            window: 11,
            desktop_initiated: false,
        },
    );
    assert_eq!(active_virtual_desktop(&state), 0);
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(generation_state(&state).attention_windows, vec![11]);
    assert!(!presentation(&state, 11).shown);
    assert_desktop_attention(&state, 1, true, true);
    let state = switch_desktop_with_shortcut(state, 1);
    assert_eq!(state.focused_window, Some(11));
    assert!(generation_state(&state).attention_windows.is_empty());
    assert_desktop_attention(&state, 1, false, false);
}

#[test]
fn activation_on_the_active_desktop_still_restores_and_focuses_immediately() {
    let state = switch_desktop_with_shortcut(desktop_attention_state(), 1);
    assert!(!presentation(&state, 4).shown);
    assert!(presentation(&state, 4).minimized);
    let state = window_event(state, DesktopEvent::WindowActivationRequested { window: 4 });
    assert_eq!(active_virtual_desktop(&state), 1);
    assert_eq!(state.focused_window, Some(4));
    assert_eq!(state.windows.last().map(|window| window.id), Some(4));
    assert!(presentation(&state, 4).shown);
    assert!(!presentation(&state, 4).minimized);
    assert!(!window_membership(&state, 4).minimized);
    assert!(generation_state(&state).attention_windows.is_empty());
    assert_desktop_attention(&state, 1, false, false);
}

#[test]
fn an_activated_window_on_another_desktop_can_wait_before_its_first_frame() {
    let mut state = desktop_attention_state();
    state
        .windows
        .iter_mut()
        .find(|window| window.id == 7)
        .unwrap()
        .mapped = false;
    let state = window_event(state, DesktopEvent::WindowActivationRequested { window: 7 });
    assert_eq!(active_virtual_desktop(&state), 0);
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(generation_state(&state).attention_windows, vec![7]);
    assert_desktop_attention(&state, 1, true, true);
    let state = switch_desktop_with_shortcut(state, 1);
    assert_eq!(state.focused_window, Some(7));
    assert_eq!(state.windows.last().map(|window| window.id), Some(7));
    assert!(generation_state(&state).attention_windows.is_empty());
    assert_desktop_attention(&state, 1, false, false);
}

#[test]
fn a_closed_waiting_window_leaves_no_desktop_light_or_focus_target() {
    let state = desktop_attention_state();
    let mut state = window_event(state, DesktopEvent::WindowActivationRequested { window: 4 });
    state.windows.retain(|window| window.id != 4);
    let state = migrate_state(state);
    assert!(generation_state(&state).attention_windows.is_empty());
    assert_desktop_attention(&state, 1, false, false);
    let state = switch_desktop_with_shortcut(state, 1);
    assert_eq!(state.focused_window, Some(9));
}

#[test]
fn attention_order_reads_legacy_arrays_and_rejects_duplicate_windows() {
    let mut encoded = serde_json::to_value(GenerationState::default()).unwrap();
    encoded["attention_windows"] = serde_json::json!([4, 7]);
    let generation: GenerationState = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(generation.attention_windows, vec![4, 7]);
    validate_foreground(&generation).unwrap();
    encoded["attention_windows"] = serde_json::json!([4, 4]);
    let generation: GenerationState = serde_json::from_value(encoded).unwrap();
    assert!(validate_foreground(&generation).is_err());
}

/// Two side-by-side displays each switching their own desktop, with window 1
/// on the left display and window 2 on the right.
fn two_display_desktops() -> DesktopState {
    let mut state = two_desk_state();
    assert_eq!(desktop_switching(&state), DesktopSwitching::Separately);
    let window = state
        .windows
        .iter_mut()
        .find(|window| window.id == 2)
        .expect("the fixture has window 2");
    window.rectangle.x = 2_000;
    let state = migrate_state(state);
    assert!(presentation(&state, 1).shown && presentation(&state, 2).shown);
    state
}

fn armed_desktop_on(state: &DesktopState, output: usize) -> usize {
    let composed = compose_scene(state, None, SceneDetail::FULL);
    let buttons = virtual_desktop_buttons(shell(state.outputs[output]), desktop_count(state));
    let armed = buttons
        .iter()
        .filter(|(_, rectangle)| {
            composed.elements.iter().any(|element| {
                element.rectangle == SceneRect::from_logical(*rectangle)
                    && element.rgba == button_armed_rgba()
            })
        })
        .map(|(desktop, _)| *desktop)
        .collect::<Vec<_>>();
    assert_eq!(
        armed.len(),
        1,
        "one desktop button is armed on each display"
    );
    armed[0]
}

#[test]
fn each_display_switches_its_own_desktop() {
    let state = two_display_desktops();
    let before = state.clone();
    let button = virtual_desktop_buttons(shell(state.outputs[1]), ORIGINAL_DESKTOP_COUNT)[1].1;
    let (state, action) = press_in(state, button);
    assert_eq!(action, DesktopAction::None);
    validate_migration(&before, &state).unwrap();
    validate_private_state(&state).unwrap();
    assert!(
        presentation(&state, 1).shown,
        "the left display keeps showing its desktop"
    );
    assert!(
        !presentation(&state, 2).shown,
        "the right display's desktop 1 window is out of sight on its desktop 2"
    );
    assert_eq!(armed_desktop_on(&state, 0), 0);
    assert_eq!(armed_desktop_on(&state, 1), 1);
    assert_eq!(
        active_virtual_desktop(&state),
        1,
        "the right display is current"
    );
    assert!(bar_entries(&state)
        .iter()
        .any(|entry| entry.windows.contains(&1)));
    assert!(!bar_entries(&state)
        .iter()
        .any(|entry| entry.windows.contains(&2)));

    // The desktop key works on the display the person just switched.
    let state = switch_desktop_with_shortcut(state, 0);
    assert!(presentation(&state, 1).shown && presentation(&state, 2).shown);
    assert_eq!(armed_desktop_on(&state, 0), 0);
    assert_eq!(armed_desktop_on(&state, 1), 0);
}

#[test]
fn a_desktop_key_switches_the_display_holding_the_keyboard() {
    let mut state = two_display_desktops();
    state.focused_window = Some(2);
    let state = migrate_state(state);
    let state = switch_desktop_with_shortcut(state, 2);
    assert!(presentation(&state, 1).shown);
    assert!(!presentation(&state, 2).shown);
    assert_eq!(armed_desktop_on(&state, 0), 0);
    assert_eq!(armed_desktop_on(&state, 1), 2);
    assert_eq!(
        state.focused_window, None,
        "the right display's desktop 3 is empty"
    );
}

#[test]
fn a_window_carried_to_another_display_joins_the_desktop_shown_there() {
    let state = two_display_desktops();
    let button = virtual_desktop_buttons(shell(state.outputs[1]), ORIGINAL_DESKTOP_COUNT)[3].1;
    let (mut state, _) = press_in(state, button);
    let before = state.clone();
    let window = state
        .windows
        .iter_mut()
        .find(|window| window.id == 1)
        .unwrap();
    window.rectangle.x = 2_100;
    let state = migrate_state(state);
    validate_migration(&before, &state).unwrap();
    assert_eq!(window_membership(&state, 1).desktop, 3);
    assert!(
        presentation(&state, 1).shown,
        "carrying it across never hides it"
    );

    // It now belongs to the right display's desktop 4, not the left's 1.
    let button = virtual_desktop_buttons(shell(state.outputs[1]), ORIGINAL_DESKTOP_COUNT)[0].1;
    let (state, _) = press_in(state, button);
    assert!(!presentation(&state, 1).shown);
    assert!(presentation(&state, 2).shown);
}

#[test]
fn switching_together_again_brings_every_display_to_one_desktop() {
    let state = two_display_desktops();
    let button = virtual_desktop_buttons(shell(state.outputs[1]), ORIGINAL_DESKTOP_COUNT)[1].1;
    let (state, _) = press_in(state, button);
    let mut state = state;
    let before = state.clone();
    activate_bar_menu(&mut state, BarMenuAction::SeparateDisplays);
    let state = migrate_state(state);
    validate_migration(&before, &state).unwrap();
    assert_eq!(desktop_switching(&state), DesktopSwitching::Together);
    assert_eq!(armed_desktop_on(&state, 0), 1);
    assert_eq!(armed_desktop_on(&state, 1), 1);
    assert!(!presentation(&state, 1).shown && !presentation(&state, 2).shown);
    assert_eq!(
        persistent_state(&state).desktop_switching,
        DesktopSwitching::Together
    );
}

#[test]
fn a_person_may_keep_up_to_ten_desktops_and_remove_them_again() {
    let mut state = desk_state();
    for _ in ORIGINAL_DESKTOP_COUNT..VIRTUAL_DESKTOP_COUNT + 2 {
        activate_bar_menu(&mut state, BarMenuAction::AddDesktop);
    }
    let state = migrate_state(state);
    assert_eq!(desktop_count(&state), VIRTUAL_DESKTOP_COUNT);
    assert_eq!(
        virtual_desktop_buttons(shell(desk_output()), desktop_count(&state)).len(),
        VIRTUAL_DESKTOP_COUNT
    );
    assert_eq!(shell_outputs(&state)[0].desktops, VIRTUAL_DESKTOP_COUNT);
    assert!(catalogue(&state)
        .iter()
        .any(|action| action.id == "desktop-10"));

    let focused = state.focused_window.expect("the fixture has focus");
    let modifiers = MOD_SUPER_SHIFT;
    let state = physical_key_state(state, modifiers);
    let (state, _, consumed) = press_key(state, modifiers, DESKTOP_EVDEV_CODES[9]);
    assert!(consumed);
    assert_eq!(window_membership(&state, focused).desktop, 9);
    let state = switch_desktop_with_shortcut(state, 9);
    assert!(presentation(&state, focused).shown);
    let encoded = serde_json::to_value(&generation_state(&state).desktops).unwrap();
    assert_eq!(encoded["focuses"].as_array().unwrap().len(), 10);

    // Taking desktops away puts their windows on the last one left.
    let mut state = state;
    for _ in 0..6 {
        activate_bar_menu(&mut state, BarMenuAction::RemoveDesktop);
    }
    let state = migrate_state(state);
    validate_private_state(&state).unwrap();
    assert_eq!(desktop_count(&state), ORIGINAL_DESKTOP_COUNT);
    assert_eq!(persistent_state(&state).desktop_count, None);
    assert_eq!(window_membership(&state, focused).desktop, 3);
    assert_eq!(active_virtual_desktop(&state), 3);
    assert!(presentation(&state, focused).shown);
    assert!(!catalogue(&state)
        .iter()
        .any(|action| action.id == "desktop-5"));
    let encoded = serde_json::to_value(&generation_state(&state).desktops).unwrap();
    assert_eq!(
        encoded["focuses"].as_array().unwrap().len(),
        ORIGINAL_DESKTOP_COUNT,
        "a session using four desktops writes what a four-desktop generation reads"
    );
}

#[test]
fn added_desktops_keep_their_arrangement_beside_the_first_four() {
    let mut state = desk_state();
    for _ in 0..2 {
        activate_bar_menu(&mut state, BarMenuAction::AddDesktop);
    }
    set_desktop_arrangement(&mut state, 5, DesktopArrangement::Split);
    let state = migrate_state(state);
    assert_eq!(desktop_arrangement(&state, 5), DesktopArrangement::Split);
    assert_eq!(desktop_arrangement(&state, 4), DesktopArrangement::Free);
    let encoded = serde_json::to_value(&*persistent_state(&state)).unwrap();
    assert_eq!(
        encoded["desktop_arrangements"].as_array().unwrap().len(),
        ORIGINAL_DESKTOP_COUNT
    );
    assert_eq!(
        encoded["more_desktop_arrangements"],
        serde_json::json!(["free", "split"])
    );
    assert_eq!(encoded["desktop_count"], serde_json::json!(6));
}
