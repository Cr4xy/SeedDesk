#[test]
fn late_parenting_follows_workspace_and_minimize_state_without_focus_or_geometry_changes() {
    let mut state = migrate_state(desk_state());
    let parent = state.windows[0].id;
    let geometry = state.windows[0].rectangle;
    state = switch_desktop_with_shortcut(state, 1);
    let mut child = window_at(55, "helper");
    child.arrival = WindowArrival::Opened;
    state.windows.push(child);
    state = migrate_state(state);
    assert_eq!(window_membership(&state, 55).desktop, 1);
    let before = state.windows.iter().find(|w| w.id == 55).unwrap().rectangle;
    let focus = state.focused_window;
    state
        .windows
        .iter_mut()
        .find(|w| w.id == 55)
        .unwrap()
        .parent = Some(parent);
    state = migrate_state(state);
    assert_eq!(active_virtual_desktop(&state), 1);
    assert_eq!(window_membership(&state, 55).desktop, 0);
    assert_eq!(
        state.windows.iter().find(|w| w.id == 55).unwrap().rectangle,
        before
    );
    assert_eq!(
        state
            .windows
            .iter()
            .find(|w| w.id == parent)
            .unwrap()
            .rectangle,
        geometry
    );
    assert_ne!(state.focused_window, Some(55));
    if focus != Some(55) {
        assert_eq!(state.focused_window, focus);
    }
    state = switch_desktop_with_shortcut(state, 0);
    minimize_window(&mut state, parent);
    let mut late = window_at(56, "another-helper");
    late.parent = Some(parent);
    state.windows.push(late);
    state = migrate_state(state);
    assert!(window_membership(&state, 56).minimized);
    assert!(!presentation(&state, 56).shown);
    state
        .windows
        .iter_mut()
        .find(|w| w.id == 56)
        .unwrap()
        .parent = None;
    state = migrate_state(state);
    assert_eq!(window_membership(&state, 56).desktop, 0);
    assert!(window_has_button(&state, 56), "an orphan remains reachable");
}

#[test]
fn modal_client_hints_preserve_unrelated_input_and_cannot_be_changed_by_migration() {
    let mut state = dialog_desk();
    state
        .windows
        .iter_mut()
        .find(|w| w.id == 3)
        .unwrap()
        .client_modal = true;
    let before = state.clone();
    state = migrate_state(state);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
    focus_and_raise(&mut state, 2);
    assert_eq!(state.focused_window, Some(2));
    validate_migration(&before, &state).unwrap();
    let mut forged = state.clone();
    forged
        .windows
        .iter_mut()
        .find(|w| w.id == 3)
        .unwrap()
        .client_modal = false;
    assert!(validate_migration(&state, &forged)
        .unwrap_err()
        .to_string()
        .contains("modal hint"));
}

#[test]
fn parent_stacking_reconciliation_preserves_focus_geometry_and_cycle_order() {
    let mut state = dialog_desk();
    state.windows.swap(0, 2);
    let focus = state.focused_window;
    let rectangles = state
        .windows
        .iter()
        .map(|w| (w.id, w.rectangle))
        .collect::<HashMap<_, _>>();
    settle_parent_stacking(&mut state);
    let order = state.windows.iter().map(|w| w.id).collect::<Vec<_>>();
    assert!(order.iter().position(|id| *id == 1) < order.iter().position(|id| *id == 3));
    assert_eq!(state.focused_window, focus);
    for window in &state.windows {
        assert_eq!(window.rectangle, rectangles[&window.id]);
    }
    focus_and_raise(&mut state, 3);
    assert_eq!(state.focused_window, Some(3));
    assert_eq!(state.windows[state.windows.len() - 2].id, 1);
    assert_eq!(state.windows.last().unwrap().id, 3);
    let stable = state.windows.clone();
    settle_parent_stacking(&mut state);
    assert_eq!(state.windows, stable);
    state.windows.iter_mut().find(|w| w.id == 1).unwrap().parent = Some(3);
    settle_parent_stacking(&mut state);
    let stable = state.windows.clone();
    settle_parent_stacking(&mut state);
    assert_eq!(state.windows, stable);
}
