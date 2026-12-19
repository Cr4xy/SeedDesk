fn layout_memory_state() -> DesktopState {
    let mut state = desk_state();
    let choice = KeyboardChoice {
        layout: "us,ru".into(),
        variant: String::new(),
        options: String::new(),
    };
    state.keyboard.policy = Some(keyboard_policy_for(Some(&choice), None));
    state.keyboard.group_count = 2;
    state.keyboard.group = 0;
    state.keyboard.epoch = 7;
    state.keyboard.map_epoch = 7;
    state.focused_window = Some(1);
    update_persistent_state(&mut state, |persistent| {
        persistent.keyboard = Some(choice);
        persistent.keyboard_layout_mode = KeyboardLayoutMode::PerWindow;
    });
    restored_keyboard(&state);
    restore_keyboard_layout_memory(&mut state);
    state
}

fn layout_memory_observe(state: &mut DesktopState, feedback: bool) -> DesktopAction {
    let observation = KeyboardLayoutObservation::of(state);
    settle_keyboard_layout_memory(state, observation, feedback)
}

fn selected_layout(action: &DesktopAction) -> Option<(u64, u64, u32)> {
    match action {
        DesktopAction::SetKeyboardGroup {
            window,
            epoch,
            group,
        } => Some((*window, *epoch, *group)),
        DesktopAction::Batch { actions } => actions.iter().find_map(selected_layout),
        _ => None,
    }
}

fn layout_memory_two_choices() -> DesktopState {
    let mut state = layout_memory_state();
    state.keyboard.group = 1;
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    state.focused_window = Some(2);
    assert_eq!(
        layout_memory_observe(&mut state, false),
        DesktopAction::None
    );
    state.keyboard.group = 0;
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    state
}

#[test]
fn live_window_layouts_follow_canonical_focus_and_manual_group_changes() {
    let mut state = layout_memory_two_choices();
    let preferences = state.persistent_state.encode();
    state.focused_window = Some(1);
    let (mut state, action) = expect_updated(answered_event(state, DesktopEvent::StateChanged));
    assert_eq!(selected_layout(&action), Some((1, 7, 1)));
    assert!(!asked_the_broker_for_a_keyboard(&action));
    state.keyboard.group = 1;
    let (mut state, action) = expect_updated(answered_event(state, DesktopEvent::KeyboardChanged));
    assert_eq!(selected_layout(&action), None);
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::Ready
    );
    state.focused_window = Some(2);
    assert_eq!(
        selected_layout(&layout_memory_observe(&mut state, false)),
        Some((2, 7, 0))
    );
    assert_eq!(
        state.persistent_state, preferences,
        "focus/group observations never write preferences"
    );

    // Canonical input leases change on each real group toggle, but the
    // accepted map/device identity and both live-window choices stay current.
    let mut toggled = layout_memory_state();
    toggled.keyboard.group = 1;
    toggled.keyboard.epoch += 1;
    assert_eq!(
        layout_memory_observe(&mut toggled, true),
        DesktopAction::None
    );
    toggled.focused_window = Some(2);
    assert_eq!(
        layout_memory_observe(&mut toggled, false),
        DesktopAction::None
    );
    toggled.keyboard.group = 0;
    toggled.keyboard.epoch += 1;
    assert_eq!(
        layout_memory_observe(&mut toggled, true),
        DesktopAction::None
    );
    toggled.focused_window = Some(1);
    assert_eq!(
        selected_layout(&layout_memory_observe(&mut toggled, false)),
        Some((1, 9, 1))
    );
    assert_eq!(toggled.keyboard.map_epoch, 7);
    let memory = serde_json::to_value(&generation_state(&toggled).keyboard_layout_memory).unwrap();
    assert_eq!(memory["groups"]["1"], 1);
    assert_eq!(memory["groups"]["2"], 0);
}

#[test]
fn layout_memory_keeps_native_window_authority_beneath_camera_awareness() {
    let camera = crate::camera::stand_in(one_running_camera());
    reset_camera_awareness();
    reset_camera_awareness_view();
    let mut state = layout_memory_two_choices();
    let preferences = state.persistent_state.encode();
    refresh_scene(&mut state);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::Shell
    );
    assert!(!camera_awareness_layout(&state).indicators.is_empty());
    state.focused_window = Some(1);
    assert_eq!(
        selected_layout(&layout_memory_observe(&mut state, false)),
        Some((1, 7, 1))
    );
    state.keyboard.group = 1;
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::Ready
    );

    open_switcher(&mut state, false);
    assert!(switcher_panel(&state).is_some());
    assert_eq!(
        layout_memory_observe(&mut state, false),
        DesktopAction::None
    );
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::Protected
    );
    assert_eq!(state.persistent_state, preferences);
    drop(camera);
    reset_camera_awareness();
    reset_camera_awareness_view();
}

#[test]
fn rejected_native_group_selection_is_explicit_and_does_not_retry_in_place() {
    let mut state = layout_memory_two_choices();
    state.focused_window = Some(1);
    assert_eq!(
        selected_layout(&layout_memory_observe(&mut state, false)),
        Some((1, 7, 1))
    );
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::Applying
    );
    assert_eq!(
        layout_memory_observe(&mut state, false),
        DesktopAction::None
    );
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::Rejected
    );
    for _ in 0..3 {
        assert_eq!(
            layout_memory_observe(&mut state, false),
            DesktopAction::None
        );
    }
    state.keyboard.group = 1;
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::Ready
    );
}

#[test]
fn layout_memory_migrates_live_ids_but_discards_retired_windows_and_new_map_epochs() {
    let mut state = layout_memory_two_choices();
    let encoded = serde_json::to_vec(&state.generation_state).unwrap();
    state.generation_state = serde_json::from_slice(&encoded).unwrap();
    restore_keyboard_layout_memory(&mut state);
    state.focused_window = Some(1);
    assert_eq!(
        selected_layout(&layout_memory_observe(&mut state, false)),
        Some((1, 7, 1))
    );
    state.windows.retain(|window| window.id != 1);
    state.focused_window = Some(2);
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    let memory = serde_json::to_value(&generation_state(&state).keyboard_layout_memory).unwrap();
    assert!(memory["groups"].get("1").is_none());
    state.keyboard.epoch += 1;
    state.keyboard.map_epoch += 1;
    state.keyboard.group_count = 1;
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    state.focused_window = Some(1); // A vanished focus is never a new entry.
    assert_eq!(
        layout_memory_observe(&mut state, false),
        DesktopAction::None
    );
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::NoFocus
    );
    let memory = serde_json::to_value(&generation_state(&state).keyboard_layout_memory).unwrap();
    assert!(memory["groups"].get("1").is_none());
    assert_eq!(memory["groups"]["2"], 0);

    let mut replaced = layout_memory_two_choices();
    replaced.keyboard.epoch += 1;
    replaced.keyboard.map_epoch += 1;
    assert_eq!(
        layout_memory_observe(&mut replaced, true),
        DesktopAction::None
    );
    replaced.focused_window = Some(1);
    assert_eq!(
        layout_memory_observe(&mut replaced, false),
        DesktopAction::None
    );
    let memory = serde_json::to_value(&generation_state(&replaced).keyboard_layout_memory).unwrap();
    assert_eq!(
        memory["groups"]["1"], 0,
        "the old map/device choice was retired"
    );
}

#[test]
fn protected_and_unfocused_input_never_becomes_a_windows_layout_choice() {
    let mut state = layout_memory_two_choices();
    state.focused_window = Some(1);
    begin_widget_picker(&mut state, 7);
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::WidgetPicker
    );
    assert_eq!(
        layout_memory_observe(&mut state, false),
        DesktopAction::None
    );
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::Protected
    );
    state.keyboard.group = 0;
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    finish_widget_picker(&mut state, false);
    assert_eq!(
        selected_layout(&layout_memory_observe(&mut state, false)),
        Some((1, 7, 1))
    );
    state.focused_window = None;
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::NoFocus
    );
    state.keyboard.group_count = 0;
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::NoKeyboard
    );
}

#[test]
fn layout_memory_records_only_accepted_focus_and_keeps_no_login_history() {
    let mut state = layout_memory_two_choices();
    state.focused_window = Some(1);
    let actual = KeyboardLayoutObservation::of(&state);
    state.focused_window = Some(2); // A generation request, not broker fact.
    assert_eq!(
        settle_keyboard_layout_memory(&mut state, actual, false),
        DesktopAction::None
    );
    state.focused_window = Some(1);
    state.keyboard.group = 1;
    let actual = KeyboardLayoutObservation::of(&state);
    state.focused_window = Some(2);
    assert_eq!(
        selected_layout(&settle_keyboard_layout_memory(&mut state, actual, false)),
        Some((2, 7, 0))
    );
    // A native focus refusal keeps the old actual focus and reports failure.
    state.focused_window = Some(1);
    assert_eq!(layout_memory_observe(&mut state, true), DesktopAction::None);
    assert_eq!(
        generation_state(&state).keyboard_layout_memory.status,
        KeyboardLayoutMemoryStatus::Rejected
    );
    let mut fresh = desk_state();
    fresh.keyboard = state.keyboard.clone();
    fresh.keyboard.group = 0;
    fresh.persistent_state = state.persistent_state.clone();
    fresh.focused_window = Some(1);
    restore_keyboard_layout_memory(&mut fresh);
    assert_eq!(
        layout_memory_observe(&mut fresh, false),
        DesktopAction::None,
        "a new login has no prior window choices"
    );
    update_persistent_state(&mut state, |persistent| {
        persistent.keyboard_layout_mode = KeyboardLayoutMode::Global
    });
    assert_eq!(
        layout_memory_observe(&mut state, false),
        DesktopAction::None
    );
    assert_eq!(
        generation_state(&state).keyboard_layout_memory,
        KeyboardLayoutMemory::default()
    );
    assert!(observe_keyboard_layout_memory(&state).is_none());
    let global = desk_state();
    assert_eq!(keyboard_layout_mode(&global), KeyboardLayoutMode::Global);
    assert!(observe_keyboard_layout_memory(&global).is_none());
}

#[test]
fn keyboard_layout_mode_service_is_opt_in_authenticated_and_independent_of_map_choice() {
    let mut state = desk_state();
    let preferences = state.persistent_state.encode();
    for (body, mode) in [
        (br#"{"operation":"query_layout_memory","service":"keyboard","version":1}"#.as_slice(), KeyboardLayoutMode::Global),
        (br#"{"operation":"set_layout_memory","service":"keyboard","version":1,"mode":"per_window"}"#.as_slice(), KeyboardLayoutMode::PerWindow),
    ] {
        let action = keyboard_request(&mut state, body.to_vec());
        assert!(matches!(keyboard_answer(&action), KeyboardServiceReply::LayoutMemory { version: 1, mode: actual, .. } if mode == actual));
        assert!(!asked_the_broker_for_a_keyboard(&action));
    }
    assert_ne!(state.persistent_state, preferences);
    assert_eq!(chosen_keyboard(&state), None);
    let body = br#"{"operation":"set_layout_memory","service":"keyboard","version":1,"mode":"per_application"}"#;
    assert!(matches!(
        keyboard_answer(&keyboard_request(&mut state, body.to_vec())),
        KeyboardServiceReply::Unavailable { .. }
    ));
}
