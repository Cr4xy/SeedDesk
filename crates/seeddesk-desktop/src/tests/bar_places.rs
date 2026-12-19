fn logo() -> ShortcutModifiers {
    MOD_SUPER
}

/// Presses Super with one number-row digit, `place` counted the way the
/// caps are printed: 1 is the leftmost place on the strip. Every such
/// combination is the desktop's own, so none of them may reach a client.
fn press_place(state: DesktopState, place: usize) -> (DesktopState, DesktopAction) {
    let (state, action, consumed) = press_key(state, logo(), BAR_PLACE_EVDEV_CODES[place - 1]);
    assert!(
        consumed,
        "Super with a digit is the desktop's, so it never also reaches a client"
    );
    (state, action)
}

fn two_window_place_state() -> DesktopState {
    let mut state = pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]);
    state.windows.push(window_at(3, TERMINAL_APPLICATION_ID));
    let state = migrate_state(state);
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![1, 3], vec![2]],
        "the fixture must stand two windows of one program in one place"
    );
    state
}

#[test]
fn a_number_reaches_the_place_standing_at_it() {
    let state = pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]);
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![1], vec![2]],
        "the fixture must stand one program at each of the first two places"
    );
    assert_eq!(state.focused_window, Some(1));
    let (state, action) = press_place(state, 2);
    assert_eq!(
        action,
        DesktopAction::None,
        "switching to a window starts nothing"
    );
    assert_eq!(
        state.focused_window,
        Some(2),
        "the second number reaches the program standing second"
    );
    let (state, _) = press_place(state, 1);
    assert_eq!(
        state.focused_window,
        Some(1),
        "and the first number reaches the program standing first"
    );
    assert_eq!(
        state.windows.last().map(|window| window.id),
        Some(1),
        "the window it reaches comes to the front, exactly as its button brings it"
    );
}

#[test]
fn a_number_reaches_the_window_of_that_program_the_person_was_last_in() {
    let state = two_window_place_state();
    assert_eq!(state.focused_window, Some(1));
    let (state, _) = press_place(state, 1);
    let left_at = state
        .focused_window
        .expect("a place with windows is reached");
    assert_eq!(
        left_at, 3,
        "the fixture must leave the program at a window other than its first"
    );
    let (state, _) = press_place(state, 2);
    assert_eq!(state.focused_window, Some(2));
    let (state, _) = press_place(state, 1);
    assert_eq!(
        state.focused_window,
        Some(left_at),
        "coming back to a program means coming back to where you were in it"
    );
}

#[test]
fn pressing_a_number_again_walks_the_windows_standing_in_that_place() {
    let state = two_window_place_state();
    let (state, _) = press_place(state, 1);
    let first = state
        .focused_window
        .expect("a place with windows is reached");
    assert!(
        [1, 3].contains(&first),
        "the place holds windows 1 and 3, not {first}"
    );
    let (state, _) = press_place(state, 1);
    let second = state
        .focused_window
        .expect("the walk stays inside the place");
    assert_ne!(
        second, first,
        "a second press walks to the other window of that program"
    );
    let (state, _) = press_place(state, 1);
    assert_eq!(
        state.focused_window,
        Some(first),
        "and past the last window the walk starts over"
    );
}

#[test]
fn a_number_over_a_place_holding_one_window_keeps_that_window() {
    // Unlike bar buttons (which unmaximize or minimize), Super+number only focuses a program, so
    // re-pressing it on a single-window place must not minimize or unfocus it.
    let state = pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]);
    let (state, _) = press_place(state, 2);
    assert_eq!(state.focused_window, Some(2));
    let (state, action) = press_place(state, 2);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        state.focused_window,
        Some(2),
        "a place with one window in it has nothing to walk to"
    );
    assert!(
        window_is_shown(&state, 2),
        "and the window it holds is still on the screen"
    );
}

#[test]
fn a_number_brings_back_a_window_the_desktop_had_put_away() {
    let mut state = pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]);
    minimize_window(&mut state, 1);
    let state = migrate_state(state);
    assert!(
        !window_is_shown(&state, 1),
        "the fixture must put the first program's window away"
    );
    assert_ne!(state.focused_window, Some(1));
    let (state, action) = press_place(state, 1);
    assert_eq!(
        action,
        DesktopAction::None,
        "a window that exists is not started again"
    );
    assert!(
        window_is_shown(&state, 1),
        "the number is the way back to a window the desktop was withholding"
    );
    assert_eq!(state.focused_window, Some(1));
}

#[test]
fn a_number_over_a_program_that_is_not_running_starts_it() {
    let (_catalog, state, _seedterm_pin) = pinned_seedterm_state();
    let closed = without_window(&state, 1);
    assert_eq!(
        listed_buttons(desk_shell(), &closed),
        vec![None, Some(2)],
        "the fixture must leave the pinned program standing with nothing running"
    );
    let (state, action) = press_place(closed.clone(), 1);
    assert_eq!(
        action,
        expected_launch(
            SEEDTERM_APPLICATION_ID,
            centered_in_work_area(desk_shell(), 940, 620)
        )
        .without_image()
        .with_launch_context(launch_context(0, 1)),
        "the number starts the program its place stands for, on the screen the pointer is on"
    );
    assert_eq!(
        state.focused_window, None,
        "no window is switched to, because the one this starts does not exist yet: the \
         frame standing where it will open takes the keyboard out of the window that had it"
    );
    assert_eq!(
        generation_state(&state).launches.waiting.len(),
        1,
        "and that frame is what the launch is answered with"
    );
}

#[test]
fn a_number_past_the_end_of_the_strip_reaches_nothing_and_no_client() {
    let state = pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]);
    let places = listed_places(desk_shell(), &state).len();
    assert!(places < BAR_PLACE_EVDEV_CODES.len());
    // Settled first: the very first key of a fixture composes the scene
    // the generation states, and only a key landing on that settled
    // desktop can be asked to leave it exactly as it was.
    let (settled, _) = press_place(state, 1);
    for place in places + 1..=BAR_PLACE_EVDEV_CODES.len() {
        let (after, action) = press_place(settled.clone(), place);
        assert_eq!(action, DesktopAction::None);
        assert_eq!(
            after, settled,
            "number {place} stands over no place, so it changes nothing"
        );
    }
}

#[test]
fn a_number_under_the_wrong_modifiers_belongs_to_the_application() {
    let state = pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]);
    let (settled, _) = press_place(state, 1);
    for modifiers in [
        MOD_NONE,
        MOD_SHIFT,
        MOD_CTRL,
        // Super with another modifier is that combination rather than this
        // one, and an application may well have its own meaning for it.
        MOD_SUPER_SHIFT,
        MOD_SUPER_CTRL,
        MOD_SUPER_ALT,
    ] {
        let before = physical_key_state(settled.clone(), modifiers);
        let (after, action, consumed) =
            press_key(before.clone(), modifiers, BAR_PLACE_EVDEV_CODES[1]);
        assert_eq!(action, DesktopAction::None);
        assert!(
            !consumed,
            "a digit under {modifiers:?} must reach the focused application"
        );
        assert_eq!(
            after, before,
            "a digit under {modifiers:?} restated the desktop"
        );
    }
}

#[test]
fn a_number_ends_the_super_tap_it_was_pressed_inside() {
    // The menu key and the modifier of this shortcut are the same key, and
    // which of the two it was can only be read on the release.
    let (state, _, _) = press_super(pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]));
    let (state, _) = press_place(state, 2);
    assert_eq!(state.focused_window, Some(2));
    let (state, action, consumed) = release_super(state);
    assert_eq!(action, DesktopAction::None);
    assert!(!consumed);
    assert!(
        open_menu_output(&state).is_none(),
        "Super with a digit is that combination, not the menu key"
    );
}
