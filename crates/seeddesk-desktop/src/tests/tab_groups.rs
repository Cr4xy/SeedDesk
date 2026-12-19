fn tab_key(state: DesktopState, code: u32, shift: bool) -> DesktopState {
    let modifiers = ShortcutModifiers {
        logo: true,
        shift,
        ..MOD_NONE
    };
    let state = physical_key_state(state, modifiers);
    let before = state.clone();
    let (state, action, consumed) = press_key(state, modifiers, code);
    assert!(consumed, "the desktop answers Super with key {code}");
    assert_eq!(action, DesktopAction::None);
    let (state, _, _) = key_event(state, key_press(code).mods(modifiers).released());
    validate_migration(&before, &state).expect("a tab key is a valid migration");
    validate_private_state(&state).unwrap();
    state
}

fn two_windows_apart() -> DesktopState {
    let mut state = desk_state();
    for window in &mut state.windows {
        if window.id == 2 {
            window.rectangle = rect(700, 300, 500, 400);
        }
    }
    state.focused_window = Some(2);
    migrate_state(state)
}

fn group_of(state: &DesktopState, window: u64) -> Option<TabGroup> {
    generation_state(state)
        .tab_groups
        .iter()
        .find(|group| group.windows.contains(&window))
        .cloned()
}

fn tab_place_of(state: &DesktopState, window: u64) -> Rect {
    state
        .windows
        .iter()
        .find(|entry| entry.id == window)
        .unwrap()
        .rectangle
}

#[test]
fn super_g_makes_the_focused_window_a_tab_of_the_one_used_before() {
    let state = tab_key(two_windows_apart(), TAB_GROUP_EVDEV_CODE, false);
    let group = group_of(&state, 2).expect("the two windows are one group");
    assert_eq!(group.windows, vec![1, 2]);
    assert_eq!(group.front, 2);
    assert_eq!(
        tab_place_of(&state, 2),
        tab_place_of(&state, 1),
        "one place"
    );
    assert!(presentation(&state, 2).shown && !presentation(&state, 1).shown);
    assert!(
        !window_membership(&state, 1).minimized,
        "behind is not minimized"
    );
    assert_eq!(state.focused_window, Some(2));
    for window in [1, 2] {
        assert!(bar_entries(&state)
            .iter()
            .any(|entry| entry.windows.contains(&window)));
    }
    let front = state.windows.iter().find(|entry| entry.id == 2).unwrap();
    assert_eq!(
        tab_rects(&state, front)
            .iter()
            .map(|(window, _)| *window)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(front.presentation.frame.top, title_bar_height());
}

#[test]
fn super_tab_and_a_tab_press_bring_the_other_tab_forward() {
    let state = tab_key(two_windows_apart(), TAB_GROUP_EVDEV_CODE, false);
    let state = tab_key(state, TAB_EVDEV_CODE, false);
    assert_eq!(group_of(&state, 1).unwrap().front, 1);
    assert!(presentation(&state, 1).shown && !presentation(&state, 2).shown);
    assert_eq!(state.focused_window, Some(1));
    let state = tab_key(state, TAB_EVDEV_CODE, true);
    assert_eq!(group_of(&state, 1).unwrap().front, 2);

    let front = state
        .windows
        .iter()
        .find(|entry| entry.id == 2)
        .unwrap()
        .clone();
    let (_, tab) = tab_rects(&state, &front)
        .into_iter()
        .find(|(window, _)| *window == 1)
        .unwrap();
    let (state, action) = press_button_at(
        state,
        f64::from(tab.x + tab.width / 2),
        f64::from(tab.y + tab.height / 2),
        PRIMARY_POINTER_BUTTON,
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(group_of(&state, 1).unwrap().front, 1);
    assert!(presentation(&state, 1).shown);
}

#[test]
fn reaching_a_hidden_tab_from_the_bar_brings_it_forward() {
    let mut state = tab_key(two_windows_apart(), TAB_GROUP_EVDEV_CODE, false);
    reach_window(&mut state, 1);
    let state = migrate_state(state);
    assert_eq!(group_of(&state, 1).unwrap().front, 1);
    assert!(presentation(&state, 1).shown && !presentation(&state, 2).shown);
}

#[test]
fn a_tab_taken_out_stands_beside_its_group_and_a_group_of_one_ends() {
    let state = tab_key(two_windows_apart(), TAB_GROUP_EVDEV_CODE, false);
    let place = tab_place_of(&state, 2);
    let state = tab_key(state, TAB_GROUP_EVDEV_CODE, false);
    assert!(generation_state(&state).tab_groups.is_empty());
    assert!(presentation(&state, 1).shown && presentation(&state, 2).shown);
    assert_ne!(tab_place_of(&state, 2), place, "it visibly leaves");
    assert_eq!(state.focused_window, Some(2));
}

#[test]
fn a_closed_tab_leaves_its_group_and_the_other_comes_forward() {
    let mut state = tab_key(two_windows_apart(), TAB_GROUP_EVDEV_CODE, false);
    state.windows.retain(|window| window.id != 2);
    let state = migrate_state(state);
    assert!(generation_state(&state).tab_groups.is_empty());
    assert!(presentation(&state, 1).shown);
}

#[test]
fn a_tab_group_on_a_split_desktop_takes_one_tile() {
    let mut state = two_windows_apart();
    set_desktop_arrangement(&mut state, 0, DesktopArrangement::Split);
    let state = migrate_state(state);
    let tiled = |state: &DesktopState| {
        generation_state(state)
            .tiles
            .iter()
            .map(|tree| {
                let mut windows = Vec::new();
                tree.root.windows(&mut windows);
                windows
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(tiled(&state).concat().len(), 2);
    let state = tab_key(state, TAB_GROUP_EVDEV_CODE, false);
    assert_eq!(
        tiled(&state),
        vec![vec![2]],
        "the group fills the screen alone"
    );
    let state = tab_key(state, TAB_EVDEV_CODE, false);
    assert_eq!(
        tiled(&state),
        vec![vec![1]],
        "the tab in front takes the tile"
    );
    assert_eq!(tab_place_of(&state, 1), tab_place_of(&state, 2));
}
