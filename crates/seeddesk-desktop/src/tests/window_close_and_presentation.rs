fn close_key(
    state: DesktopState,
    modifiers: ShortcutModifiers,
) -> (DesktopState, DesktopAction, bool) {
    let state = physical_key_state(state, modifiers);
    let before = state.clone();
    let (state, action, consumed) = press_key(state, modifiers, CLOSE_WINDOW_EVDEV_CODE);
    validate_migration(&before, &state)
        .expect("closing a window from the keyboard must migrate the desktop validly");
    (state, action, consumed)
}

#[test]
fn alt_f4_asks_the_focused_windows_own_client_to_close_it() {
    let state = desk_state();
    assert_eq!(state.focused_window, Some(1));
    let (state, action, consumed) = close_key(state, alt());
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::Close,
        },
        "closing is the client's to do or to refuse, exactly as it is from \
         the title bar and from the bar's own menu"
    );
    assert!(
        consumed,
        "a closing key must never also reach the window it closes"
    );
    assert_eq!(
        state.focused_window,
        Some(1),
        "the window keeps the keyboard until its client really goes"
    );
    assert_eq!(
        state.windows.len(),
        desk_state().windows.len(),
        "the desktop takes no window away itself"
    );
}

#[test]
fn alt_f4_with_a_walk_standing_asks_the_window_the_panel_is_over() {
    let state = tab(desk_state(), alt());
    assert_eq!(walked_to(&state), 2);
    assert_eq!(
        state.focused_window,
        Some(1),
        "the walk has moved nothing yet, which is what makes this worth asking"
    );
    let (state, action, consumed) = close_key(state, alt());
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 2,
            request: WindowRequest::Close,
        },
        "the window lit in front of somebody is the one they mean"
    );
    assert!(consumed);
    assert_eq!(
        walked_to(&state),
        2,
        "the ask is the client's to answer, so the walk stands until it does"
    );
    // And when the client does answer, the walk loses that row exactly as
    // it does for a window that closes mid-walk for any other reason.
    let mut closed = state;
    closed.windows.retain(|window| window.id != 2);
    let closed = migrate_state(closed);
    assert!(
        switcher_state(&closed).is_none(),
        "one window left is nothing to walk"
    );
    assert_eq!(closed.focused_window, Some(1));
}

#[test]
fn alt_f4_on_a_desktop_holding_nothing_reaches_no_client() {
    let mut state = desk_state();
    state.windows.clear();
    state.focused_window = None;
    let (_, action, consumed) = close_key(migrate_state(state), alt());
    assert_eq!(action, DesktopAction::None, "there is nothing to ask");
    assert!(
        consumed,
        "the combination is the desktop's whether or not a window was there \
         for it to be about"
    );
}

#[test]
fn f4_under_every_other_modifier_stays_the_focused_applications_own_key() {
    for modifiers in [MOD_NONE, MOD_ALT_SHIFT, MOD_CTRL_ALT, MOD_SUPER_ALT] {
        let (_, action, consumed) = close_key(desk_state(), modifiers);
        assert_eq!(action, DesktopAction::None);
        assert!(
            !consumed,
            "F4 under {modifiers:?} is the client's own key, and closing \
             nothing is not something a desktop does quietly"
        );
    }
}

#[test]
fn alt_f4_behind_the_curtain_closes_nothing() {
    let mut state = desk_state();
    lock_desktop(&mut state);
    let (state, action, consumed) = close_key(migrate_state(state), alt());
    assert_eq!(
        action,
        DesktopAction::None,
        "a locked machine is one nobody can close a program on"
    );
    assert!(
        consumed,
        "and the key reaches no program standing behind the curtain either"
    );
    assert_eq!(
        state.windows.len(),
        desk_state().windows.len(),
        "the windows a locked session was holding are all still there"
    );
}

fn window_request(state: DesktopState, window: u64, request: WindowStateRequest) -> DesktopState {
    let before = state.clone();
    let answered = drag_event(
        state,
        DesktopEvent::WindowStateRequested { window, request },
    );
    validate_migration(&before, &answered)
        .expect("a window request must migrate the desktop validly");
    answered
}

fn presentation(state: &DesktopState, window: u64) -> WindowPresentation {
    state
        .windows
        .iter()
        .find(|entry| entry.id == window)
        .unwrap_or_else(|| panic!("window {window} must exist"))
        .presentation
}

fn desk_area() -> Rect {
    work_area(desk_shell())
}
