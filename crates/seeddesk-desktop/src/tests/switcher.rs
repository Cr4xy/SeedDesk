fn alt() -> ShortcutModifiers {
    MOD_ALT
}

fn alt_shift() -> ShortcutModifiers {
    MOD_ALT_SHIFT
}

/// One Alt+Tab, checked against the migration rules the broker applies to
/// every answer, and asserted to have been kept from the focused client.
fn tab(state: DesktopState, modifiers: ShortcutModifiers) -> DesktopState {
    let state = physical_key_state(state, modifiers);
    let before = state.clone();
    let (state, action, consumed) = press_key(state, modifiers, TAB_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed, "a walked Tab must never also reach a client");
    validate_migration(&before, &state).expect("the switcher must survive broker validation");
    state
}

fn release_alt(state: DesktopState) -> DesktopState {
    let state = physical_key_state(state, MOD_NONE);
    let before = state.clone();
    let (state, action, consumed) = key_event(state, key_press(56).released());
    assert_eq!(action, DesktopAction::None);
    assert!(
        !consumed,
        "the modifier must reach the client that saw it go down"
    );
    validate_migration(&before, &state).expect("a finished walk must pass broker validation");
    state
}

fn walked_to(state: &DesktopState) -> u64 {
    let switcher = switcher_state(state).expect("the switcher must be standing");
    switcher.order[switcher.index]
}

fn shown_switcher(state: &DesktopState) -> SwitcherLayout {
    let switcher = switcher_state(state).expect("the switcher must be standing");
    let view =
        switcher_view(state, &switcher).expect("a standing walk resolves against its windows");
    switcher_layout(view.shell, view.slots.len(), view.index, view.first)
        .expect("a full display holds the panel")
}

#[test]
fn alt_tab_stands_over_the_window_behind_the_focused_one_and_switches_on_release() {
    let state = desk_state();
    assert_eq!(state.focused_window, Some(1));
    let walking = tab(state, alt());
    assert_eq!(
        walked_to(&walking),
        2,
        "one step leaves the focused window for the one behind it"
    );
    assert_eq!(
        walking.focused_window,
        Some(1),
        "nothing moves while Alt is still held"
    );
    let switched = release_alt(walking);
    assert!(switcher_state(&switched).is_none());
    assert_eq!(switched.focused_window, Some(2));
    assert_eq!(
        *switched
            .windows
            .last()
            .map(|window| &window.id)
            .expect("the desktop keeps its windows"),
        2,
        "the window switched to must come to the front"
    );
}

#[test]
fn alt_shift_tab_walks_the_stack_the_other_way() {
    let mut state = desk_state();
    state.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    let state = migrate_state(state);
    // Front to back with the focused window first: 1, then 4 and 2 as they
    // stand.
    assert_eq!(switcher_order(&state), vec![1, 4, 2]);
    assert_eq!(walked_to(&tab(state.clone(), alt_shift())), 2);
    assert_eq!(walked_to(&tab(state, alt())), 4);
}

fn independent_switcher_windows() -> DesktopState {
    let mut state = desk_state();
    state.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    for window in &mut state.windows {
        window.client_connection = window.id;
    }
    migrate_state(state)
}

#[test]
fn focus_retention_control_switches_in_both_directions_and_retains_only_the_outgoing_window() {
    for shift in [false, true] {
        let state = independent_switcher_windows();
        let outgoing = state.focused_window.unwrap();
        let walking = tab(
            state,
            ShortcutModifiers {
                ctrl: true,
                shift,
                ..alt()
            },
        );
        assert!(
            walking
                .windows
                .iter()
                .find(|window| window.id == outgoing)
                .unwrap()
                .presentation
                .retain_focus
        );
        let target = walked_to(&walking);
        assert_eq!(target, if shift { 2 } else { 4 });
        let switched = release_alt(walking);
        assert_eq!(switched.focused_window, Some(target));
        let retained = switched
            .windows
            .iter()
            .filter(|window| window.presentation.retain_focus)
            .map(|window| window.id)
            .collect::<Vec<_>>();
        assert_eq!(retained, [outgoing]);
        let before = switched.clone();
        let mut restored = switched;
        reach_window(&mut restored, outgoing);
        let restored = migrate_state(restored);
        validate_migration(&before, &restored).unwrap();
        assert_eq!(restored.focused_window, Some(outgoing));
        assert!(restored
            .windows
            .iter()
            .all(|window| !window.presentation.retain_focus));
        let ordinary = release_alt(tab(restored, alt()));
        assert!(ordinary
            .windows
            .iter()
            .all(|window| !window.presentation.retain_focus));
    }
}

#[test]
fn focus_retention_control_is_latched_but_cancellation_and_wrapping_do_not_retain() {
    let walking = tab(
        independent_switcher_windows(),
        ShortcutModifiers {
            ctrl: true,
            ..alt()
        },
    );
    let (walking, _, _) = key_event(walking, key_press(29).mods(alt()).released());
    assert!(release_alt(walking.clone())
        .windows
        .iter()
        .any(|window| window.presentation.retain_focus));
    let (cancelled, _, _) = press_key(walking.clone(), alt(), ESCAPE_EVDEV_CODE);
    assert!(cancelled
        .windows
        .iter()
        .all(|window| !window.presentation.retain_focus));
    let wrapped = release_alt(tab(tab(walking, alt()), alt()));
    assert_eq!(wrapped.focused_window, Some(1));
    assert!(wrapped
        .windows
        .iter()
        .all(|window| !window.presentation.retain_focus));
}

#[test]
fn focus_retention_survives_migration_and_ends_on_hiding_or_returning_to_its_connection() {
    let retained = release_alt(tab(
        independent_switcher_windows(),
        ShortcutModifiers {
            ctrl: true,
            ..alt()
        },
    ));
    let mut state = migrate_state(retained.clone());
    assert!(
        state
            .windows
            .iter()
            .find(|window| window.id == 1)
            .unwrap()
            .presentation
            .retain_focus
    );
    minimize_window(&mut state, 1);
    settle_retained_focus(&mut state);
    assert!(state
        .windows
        .iter()
        .all(|window| !window.presentation.retain_focus));
    let mut state = retained;
    let focused = state.focused_window;
    state
        .windows
        .iter_mut()
        .find(|window| Some(window.id) == focused)
        .unwrap()
        .client_connection = 1;
    settle_retained_focus(&mut state);
    assert!(state
        .windows
        .iter()
        .all(|window| !window.presentation.retain_focus));
}

/// Focus retention must track keyboard focus rather than the latch: if the latched client opens a
/// second window, claiming two keyboard targets causes the broker to reject the entire response.
#[test]
fn focus_retention_ends_when_the_latched_client_opens_a_second_window_mid_walk() {
    let mut state = independent_switcher_windows();
    let outgoing = state.focused_window.expect("a window holds the keyboard");
    let window = state
        .windows
        .iter_mut()
        .find(|window| window.id == outgoing)
        .expect("the focused window stands");
    window.client_app_id = "org.example.Browser".to_owned();
    window.client_connection = 7;
    let mut walking = tab(
        state,
        ShortcutModifiers {
            ctrl: true,
            ..alt()
        },
    );
    assert!(walking
        .windows
        .iter()
        .any(|window| window.id == outgoing && window.presentation.retain_focus));
    walking.windows.push(DesktopWindow {
        arrival: WindowArrival::Opened,
        client_app_id: "org.example.Browser".to_owned(),
        client_connection: 7,
        ..window_at(5, "browser")
    });
    let before = walking.clone();
    let arrived = window_event(
        walking,
        DesktopEvent::WindowArrived {
            window: 5,
            desktop_initiated: false,
        },
    );
    assert_eq!(
        arrived.focused_window,
        Some(5),
        "a second window of the program in use still takes the keyboard"
    );
    validate_migration(&before, &arrived)
        .expect("a sibling taking the keyboard must not cost the whole answer");
    assert!(
        arrived
            .windows
            .iter()
            .all(|window| !window.presentation.retain_focus),
        "the connection now holding the keyboard retains nothing"
    );
}

#[test]
fn focus_retention_control_switching_within_one_connection_uses_ordinary_focus() {
    let mut state = independent_switcher_windows();
    for window in &mut state.windows {
        window.client_connection = 7;
    }
    let switched = release_alt(tab(
        state,
        ShortcutModifiers {
            ctrl: true,
            ..alt()
        },
    ));
    assert_eq!(switched.focused_window, Some(4));
    assert!(switched
        .windows
        .iter()
        .all(|window| !window.presentation.retain_focus));
}

#[test]
fn holding_alt_and_tabbing_walks_every_window_and_comes_back() {
    let mut state = desk_state();
    state.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    let mut state = migrate_state(state);
    let order = switcher_order(&state);
    let mut walked = Vec::new();
    for _ in 0..order.len() {
        state = tab(state, alt());
        walked.push(walked_to(&state));
    }
    assert_eq!(
        walked,
        vec![order[1], order[2], order[0]],
        "the walk visits every window once and wraps back to where it began"
    );
}

#[test]
fn escape_takes_the_switcher_away_without_switching() {
    let state = tab(desk_state(), alt());
    assert_eq!(walked_to(&state), 2);
    let (state, action, consumed) = press_key(state, alt(), ESCAPE_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed, "a cancelled walk keeps its key from the client");
    assert!(switcher_state(&state).is_none());
    assert_eq!(
        state.focused_window,
        Some(1),
        "a cancelled walk leaves the keyboard exactly where it was"
    );
    let state = release_alt(state);
    assert_eq!(state.focused_window, Some(1));
}

#[test]
fn a_desktop_with_nothing_to_switch_to_opens_no_switcher() {
    let mut state = desk_state();
    state.windows.retain(|window| window.id == 1);
    let state = tab(migrate_state(state), alt());
    assert!(
        switcher_state(&state).is_none(),
        "one window is not something to switch between"
    );
}

#[test]
fn switching_to_a_window_the_desktop_put_away_brings_it_back() {
    let mut state = desk_state();
    minimize_window(&mut state, 2);
    let state = migrate_state(state);
    assert!(!window_is_shown(&state, 2), "the fixture must put 2 away");
    let state = release_alt(tab(state, alt()));
    assert_eq!(state.focused_window, Some(2));
    assert!(
        window_is_shown(&state, 2),
        "switching to a window is how a person asks for it back"
    );
}

#[test]
fn a_window_that_closes_mid_walk_leaves_the_walk() {
    let mut state = desk_state();
    state.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    let state = tab(migrate_state(state), alt());
    let standing_over = walked_to(&state);
    let mut state = state;
    state.windows.retain(|window| window.id != standing_over);
    let state = migrate_state(state);
    assert!(
        !switcher_state(&state)
            .expect("two windows are left to walk")
            .order
            .contains(&standing_over),
        "a window that is gone is not one the walk can still land on"
    );
    let state = release_alt(state);
    assert_ne!(state.focused_window, Some(standing_over));
}

#[test]
fn the_last_window_but_one_closing_takes_the_switcher_away_without_switching() {
    let state = tab(desk_state(), alt());
    assert_eq!(walked_to(&state), 2);
    let mut state = state;
    state.windows.retain(|window| window.id != 2);
    let state = migrate_state(state);
    assert!(
        switcher_state(&state).is_none(),
        "one window left is nothing to walk"
    );
    assert_eq!(
        release_alt(state).focused_window,
        Some(1),
        "a walk that ran out of windows switches to none of them"
    );
}

#[test]
fn a_reload_takes_the_switcher_away() {
    let state = tab(desk_state(), alt());
    let row = shown_switcher(&state).rows[1].row;
    let (state, _) = pointer_down_at(state, f64::from(row.x + 4), f64::from(row.y + 4));
    assert!(switcher_presentation_protected());
    assert!(switcher_state(&state).is_some());
    let restored = restore_state(state.clone());
    assert!(
        switcher_state(&restored).is_none(),
        "the generation waiting for that Alt to come up is the one being replaced"
    );
    assert_eq!(restored.focused_window, Some(1));
    assert!(
        !switcher_presentation_protected(),
        "reload retains no captured press or hover"
    );
    SHELL_BUTTONS.with(|buttons| assert!(buttons.borrow().armed().is_none()));
}

#[test]
fn a_curtained_desktop_walks_nothing() {
    let mut state = desk_state();
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Lock::default())
    });
    let state = tab(migrate_state(state), alt());
    assert!(switcher_state(&state).is_none());
    let mut standing = tab(desk_state(), alt());
    update_generation_state(&mut standing, |generation| {
        generation.lock = Some(Lock::default())
    });
    assert!(switcher_state(&migrate_state(standing)).is_none());
}

#[test]
fn tab_without_alt_stays_the_focused_applications_own_key() {
    for modifiers in [MOD_NONE, MOD_CTRL, MOD_SUPER_ALT] {
        let (state, action, consumed) = press_key(desk_state(), modifiers, TAB_EVDEV_CODE);
        assert_eq!(action, DesktopAction::None);
        assert!(!consumed, "Tab under {modifiers:?} belongs to the client");
        assert!(switcher_state(&state).is_none());
    }
}

#[test]
fn a_standing_walk_leaves_every_key_it_is_not_made_of_to_the_client() {
    let state = tab(desk_state(), alt());
    let (state, action, consumed) = press_key(state, alt(), TERMINAL_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(
        !consumed,
        "the switcher owns Tab and Escape, and swallows nothing else"
    );
    assert!(
        switcher_state(&state).is_some(),
        "a key the walk does not answer leaves the walk standing"
    );
}

#[test]
fn releasing_one_alt_while_the_other_is_held_keeps_the_walk_standing() {
    let state = tab(desk_state(), alt());
    let (state, _, _) = key_event(
        state,
        // The remaining Alt still reads as held, which is the only
        // thing the walk asks about.
        key_press(56).mods(alt()).released(),
    );
    assert!(switcher_state(&state).is_some());
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(release_alt(state).focused_window, Some(2));
}

#[test]
fn the_switcher_panel_stands_in_the_middle_of_its_screen() {
    let state = tab(desk_state(), alt());
    let layout = shown_switcher(&state);
    let output = desk_output();
    assert_eq!(
        layout.panel.x + layout.panel.width / 2,
        output.x + output.width / 2
    );
    assert_eq!(
        layout.panel.y + layout.panel.height / 2,
        output.y + output.height / 2
    );
    assert!(
        state.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(layout.panel)
                && element.rgba == switcher_rgba()
                && element.pointer_opaque
        }),
        "the panel must stand on the screen and claim the pointer over it"
    );
    for row in &layout.rows {
        assert!(
            rectangle_fits(row.row, layout.panel)
                && rectangle_fits(row.icon, layout.panel)
                && rectangle_fits(row.title, layout.panel),
            "a row, its mark and its title must stay inside the plate"
        );
        assert!(
            row.title.x >= row.icon.right(),
            "the title stands beside the mark rather than over it"
        );
    }
    for pair in layout.rows.windows(2) {
        assert!(
            pair[1].row.y >= pair[0].row.bottom(),
            "one row stands under the next rather than over it"
        );
    }
}

fn two_screen_desk(pointer: Point) -> DesktopState {
    let mut state = desk_state();
    state.outputs = two_screens();
    rehome_displays(&mut state);
    state.pointer = pointer;
    let state = migrate_state(state);
    assert_eq!(
        state.focused_window,
        Some(1),
        "the keyboard is on the left screen's window"
    );
    state
}

#[test]
fn the_switcher_stands_on_the_screen_the_pointer_is_on() {
    let right = two_screens()[1];
    let state = tab(
        two_screen_desk(pt(f64::from(right.x) + 200.0, 500.0)),
        alt(),
    );
    let switcher = switcher_state(&state).expect("the switcher must be standing");
    assert_eq!(
        switcher.output, 1,
        "the panel stands on the screen holding the mouse, not the one holding the keyboard"
    );
    let layout = shown_switcher(&state);
    assert_eq!(
        layout.panel.x + layout.panel.width / 2,
        right.x + right.width / 2,
        "and stands in the middle of that screen"
    );
    assert_eq!(
        layout.panel.y + layout.panel.height / 2,
        right.y + right.height / 2
    );
    let left = tab(two_screen_desk(Point { x: 40.0, y: 40.0 }), alt());
    assert_eq!(
        switcher_state(&left)
            .expect("the switcher must be standing")
            .output,
        0,
        "and follows the mouse back to the other screen"
    );
}

#[test]
fn the_switcher_lists_every_window_and_lights_the_one_it_stands_over() {
    let mut state = desk_state();
    state.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    let state = tab(migrate_state(state), alt());
    let switcher = switcher_state(&state).expect("the switcher must be standing");
    let layout = shown_switcher(&state);
    assert_eq!(
        layout.rows.len(),
        switcher.order.len(),
        "a screen with room for them lists every window the walk steps through"
    );
    assert_eq!(
        layout.first, 0,
        "a list that fits starts at the window the walk starts at"
    );
    let lit = state
        .scene
        .iter()
        .filter(|element| {
            element.rgba == switcher_selected_rgba() && element.rectangle.fits(layout.panel)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        lit.len(),
        1,
        "exactly one row is the one letting Alt go would land on"
    );
    assert_eq!(
        lit[0].rectangle,
        SceneRect::from_logical(layout.rows[switcher.index].row),
        "the lit row must be the one the walk is standing over"
    );
    let stepped = tab(state, alt());
    let after = shown_switcher(&stepped);
    assert_eq!(
        after.rows.len(),
        layout.rows.len(),
        "stepping the walk does not reshuffle what is listed"
    );
    assert!(
        stepped.scene.iter().any(|element| {
            element.rgba == switcher_selected_rgba()
                && element.rectangle
                    == SceneRect::from_logical(
                        after.rows[switcher_state(&stepped)
                            .expect("the walk is still standing")
                            .index]
                            .row,
                    )
        }),
        "one step on lights the next row down"
    );
}

/// A walk of three windows: the focused one, then the two behind it, which
/// is the shortest list with a row the walk does not open on.
fn walking_three() -> DesktopState {
    let mut state = desk_state();
    state.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    let state = tab(migrate_state(state), alt());
    assert_eq!(switcher_order(&state), vec![1, 4, 2]);
    assert_eq!(walked_to(&state), 4, "one Tab opens one step down the list");
    state
}

fn move_pointer(state: DesktopState, position: Point) -> DesktopState {
    let (state, action) = pointer_event(state, DesktopEvent::PointerMotion { position });
    assert_eq!(action, DesktopAction::None, "moving invokes nothing");
    state
}

#[test]
fn the_pointer_stands_the_walk_on_the_row_it_moves_over() {
    let state = walking_three();
    let layout = shown_switcher(&state);
    let state = move_pointer(state, centre_of(layout.rows[2].row));
    assert_eq!(
        walked_to(&state),
        2,
        "the row the pointer moved onto is the row the walk stands on"
    );
    assert_eq!(
        state.focused_window,
        Some(1),
        "pointing at a window is choosing it, not switching to it yet"
    );
    assert!(
        state.scene.iter().any(|element| {
            element.rgba == switcher_selected_rgba()
                && element.rectangle == SceneRect::from_logical(layout.rows[2].row)
        }),
        "the lit row must follow the pointer, so the list says what Alt would land on"
    );
    // Tab carries on from where the pointer left the walk rather than from
    // where the keyboard last had it: there is one walk, not two.
    assert_eq!(walked_to(&tab(state.clone(), alt())), 1);
    assert_eq!(
        release_alt(state).focused_window,
        Some(2),
        "letting Alt go lands on the window the pointer chose"
    );
}

#[test]
fn the_pointer_beside_the_rows_leaves_the_walk_where_it_is() {
    let state = walking_three();
    let layout = shown_switcher(&state);
    for position in [
        // The plate's own padding, above the first row.
        pt(
            f64::from(layout.panel.x + layout.panel.width / 2),
            f64::from(layout.panel.y) + 1.0,
        ),
        Point { x: 12.0, y: 12.0 },
    ] {
        let state = move_pointer(state.clone(), position);
        assert_eq!(
            walked_to(&state),
            4,
            "only a row the pointer stands on moves the walk"
        );
        assert!(switcher_state(&state).is_some(), "and none of it ends one");
    }
}

#[test]
fn a_press_on_a_listed_window_switches_to_it_without_waiting_for_alt() {
    for button in [RESIZE_BUTTON, CONTEXT_MENU_BUTTON] {
        let state = walking_three();
        let layout = shown_switcher(&state);
        // Pressed without moving there first, so the press alone is what
        // names the window: the panel may well open under the pointer.
        let target = centre_of(layout.rows[2].row);
        let (state, action) = press_button_at(state, target.x, target.y, button);
        assert_eq!(action, DesktopAction::None);
        assert!(
            switcher_state(&state).is_none(),
            "pressing a row is the choice the walk was standing open for"
        );
        assert_eq!(state.focused_window, Some(2));
        assert_eq!(
            state.windows.last().map(|window| window.id),
            Some(2),
            "the window pressed for comes to the front, exactly as a walked one does"
        );
        assert_eq!(
            release_alt(state).focused_window,
            Some(2),
            "and the Alt still held has nothing left to switch to"
        );
    }
}

#[test]
fn a_press_on_the_plate_beside_the_rows_chooses_nothing_and_keeps_the_panel() {
    let state = walking_three();
    let layout = shown_switcher(&state);
    let (state, action) = pointer_down_at(
        state,
        f64::from(layout.panel.x + layout.panel.width / 2),
        f64::from(layout.panel.y) + 1.0,
    );
    assert_eq!(action, DesktopAction::None);
    assert!(
        switcher_state(&state).is_some(),
        "the panel keeps the clicks it claims rather than answering them"
    );
    assert_eq!(walked_to(&state), 4);
    assert_eq!(state.focused_window, Some(1));
}

#[test]
fn a_press_away_from_the_panel_ends_the_walk_and_still_means_what_it_meant() {
    let state = walking_three();
    let button = menu_button_rect(shell(desk_output()));
    let (state, action) = press_at(state, f64::from(button.x) + 2.0, f64::from(button.y) + 2.0);
    assert_eq!(action, DesktopAction::None);
    assert!(
        switcher_state(&state).is_none(),
        "a press somewhere else says the walk is over"
    );
    assert_eq!(
        state.focused_window,
        Some(1),
        "and chooses nothing from the list, exactly as Escape does"
    );
    assert!(
        open_menu_output(&state).is_some(),
        "the press still worked the button it landed on"
    );
    assert_eq!(release_alt(state).focused_window, Some(1));
}

#[test]
fn a_walk_too_long_for_its_screen_scrolls_as_it_steps_and_not_under_the_pointer() {
    let mut state = desk_state();
    for id in 4..12 {
        state.windows.push(window_at(id, TERMINAL_APPLICATION_ID));
    }
    state.outputs = vec![rect(0, 0, 1920, switcher_screen_height(3))];
    rehome_displays(&mut state);
    let mut state = tab(migrate_state(state), alt());
    let listed = || {
        switcher_state(&state)
            .expect("the walk is standing")
            .order
            .len()
    };
    assert!(listed() > 3, "the fixture must outrun its own screen");
    assert_eq!(shown_switcher(&state).rows.len(), 3);
    assert_eq!(
        shown_switcher(&state).first,
        0,
        "a walk one step in shows the start of its list"
    );
    for step in 2..6 {
        state = tab(state, alt());
        let layout = shown_switcher(&state);
        let index = switcher_state(&state).expect("the walk is standing").index;
        assert_eq!(index, step);
        assert_eq!(layout.first, step.saturating_sub(2));
        assert!((layout.first..layout.first + 3).contains(&index));
    }
    // The pointer picks any row it can see without the list moving under
    // it, which is the whole reason the run is the walk's own.
    let layout = shown_switcher(&state);
    let run = layout.first;
    for (row, entry) in layout.rows.iter().enumerate().take(3) {
        let state = move_pointer(state.clone(), centre_of(entry.row));
        let after = shown_switcher(&state);
        assert_eq!(
            after.first, run,
            "standing on a listed row must not scroll the list"
        );
        assert_eq!(
            walked_to(&state),
            switcher_state(&state).expect("the walk is standing").order[run + row],
            "and must stand the walk on the very window that row names"
        );
    }
}

#[test]
fn the_switcher_shows_every_listed_window_by_its_own_title_and_mark() {
    let mut state = desk_state();
    for window in &mut state.windows {
        window.application_id = Some(TERMINAL_APPLICATION_ID.to_owned());
    }
    state.windows[1].title = "seeddesk@seed: ~/projects".to_owned();
    let state = tab(migrate_state(state), alt());
    let switcher = switcher_state(&state).expect("the switcher must be standing");
    let view = switcher_view(&state, &switcher).expect("a standing walk has its windows");
    let slot = &view.slots[view.index];
    let window = state
        .windows
        .iter()
        .find(|window| window.id == slot.window)
        .unwrap();
    assert_eq!(slot.title.as_ref(), "seeddesk@seed: ~/projects");
    assert_eq!(slot.mark, WindowMark::Art(WindowIcon::Terminal));
    assert_eq!(window.id, 2);
    assert_eq!(&*switcher_title(window), "seeddesk@seed: ~/projects");
    assert_eq!(window_mark(window), WindowMark::Art(WindowIcon::Terminal));
    let layout = shown_switcher(&state);
    for row in &layout.rows {
        // Checks title bounds across both cached-image and coverage-run paths; glyph images include
        // the first letter's left bearing (absent from runs) but must still fit within row.title.
        let reserved = SceneRect::from_logical(row.title);
        assert!(
            state.scene.iter().any(|element| {
                element.rgba == text_rgba() && element.rectangle.fits(row.title)
            }) || state.scene_rasters.iter().any(|raster| {
                raster.rectangle.fits(row.row)
                    && i64::from(raster.rectangle.x) < reserved.right()
                    && raster.rectangle.right() > i64::from(reserved.x)
                    && i64::from(raster.rectangle.y) < reserved.bottom()
                    && raster.rectangle.bottom() > i64::from(reserved.y)
            }),
            "every listed window's title must be drawn in the room reserved for it"
        );
        assert!(
            state.scene.iter().any(|element| {
                element.rgba == switcher_icon_rgba() && element.rectangle.fits(row.icon)
            }),
            "every listed window's mark must be drawn inside its own box"
        );
    }
}

#[test]
fn a_window_its_client_has_not_named_is_shown_as_its_application() {
    let mut window = window_at(7, TERMINAL_APPLICATION_ID);
    assert_eq!(switcher_title(&window), window_label(&window));
    // Whitespace is not a name either: a client that sets one is saying
    // nothing, and the switcher would draw an empty plate.
    window.title = "   ".to_owned();
    assert_eq!(switcher_title(&window), window_label(&window));
    window.title = "  Reader  ".to_owned();
    assert_eq!(
        &*switcher_title(&window),
        "Reader",
        "a title is drawn without the padding a client wrapped it in"
    );
}

#[test]
fn every_application_this_desktop_launches_has_a_mark_of_its_own() {
    let mut unmanaged = window_at(1, TERMINAL_APPLICATION_ID);
    unmanaged.application_id = None;
    assert_eq!(window_mark(&unmanaged), WindowMark::Art(WindowIcon::Plain));
    assert_eq!(
        window_mark(&window_at(2, "some-program-nothing-here-launches")),
        WindowMark::Art(WindowIcon::Plain)
    );
    for entry in OWN_APPLICATIONS {
        assert_ne!(
            window_mark(&window_at(3, entry.application_id)),
            WindowMark::Art(WindowIcon::Plain),
            "the desktop launches {}, so the switcher must know its mark",
            entry.application_id
        );
    }
}

#[test]
fn every_patch_icon_stays_inside_the_box_the_switcher_reserves() {
    for patches in [TERMINAL_ICON_RECTS, GENERIC_ICON_RECTS] {
        assert!(!patches.is_empty());
        for (x, y, width, height) in patches.iter().copied() {
            assert!(
                width > 0 && height > 0,
                "an invisible patch is one the broker would refuse"
            );
            assert!(
                x >= 0
                    && y >= 0
                    && x + width <= switcher_icon_width()
                    && y + height <= switcher_icon_height(),
                "patch {:?} reaches outside the icon box",
                (x, y, width, height)
            );
        }
    }
}

#[test]
fn the_switchers_seed_mark_is_sampled_at_the_size_it_is_drawn() {
    let mut state = desk_state();
    for window in &mut state.windows {
        window.application_id = Some(MUTATOR_APPLICATION_ID.to_owned());
    }
    let state = tab(migrate_state(state), alt());
    let layout = shown_switcher(&state);
    let mark = state
        .scene
        .iter()
        .filter(|element| {
            is_sprout_run(element.rgba) && element.rectangle.fits(layout.rows[0].icon)
        })
        .collect::<Vec<_>>();
    assert!(
        mark.iter().any(|element| element.rgba == seed_rgba()),
        "the enlarged mark must still reach full coverage"
    );
    assert!(
        mark.iter().any(|element| element.rgba != seed_rgba()),
        "the enlarged mark must be re-sampled with anti-aliased edges, not magnified"
    );
    assert!(
        mark.len()
            > state
                .scene
                .iter()
                .filter(|element| is_sprout_run(element.rgba)
                    && element.rectangle.fits(seed_icon_rect(shell(desk_output()))))
                .count(),
        "the switcher's mark is larger than the Menu button's, so it takes more runs"
    );
}

#[test]
fn a_screen_too_small_for_a_panel_still_switches() {
    let mut state = desk_state();
    state.outputs = vec![rect(
        0,
        0,
        switcher_min_width() + switcher_margin() * 2 - 1,
        480,
    )];
    rehome_displays(&mut state);
    let state = migrate_state(state);
    assert!(
        switcher_layout(shell(state.outputs[0]), 2, 0, 0).is_none(),
        "the fixture must leave no room for a panel worth drawing"
    );
    let state = tab(state, alt());
    assert!(switcher_state(&state).is_some());
    assert_eq!(
        state.appearance.scene_plane,
        ScenePlane::Chrome,
        "a walk drawing no panel has nothing to hold over the clients"
    );
    assert_eq!(release_alt(state).focused_window, Some(2));
}

fn switcher_screen(height: i32) -> ShellOutput {
    shell(rect(0, 0, 1920, height))
}

fn switcher_screen_height(rows: i32) -> i32 {
    switcher_margin() * 2
        + switcher_padding() * 2
        + rows * switcher_row_height()
        + (rows - 1) * switcher_row_gap()
}

#[test]
fn a_screen_with_no_room_for_one_row_carries_no_panel() {
    assert!(
        switcher_layout(switcher_screen(switcher_screen_height(1) - 1), 3, 0, 0).is_none(),
        "a screen that cannot hold one row holds no list"
    );
    let layout = switcher_layout(
        switcher_screen(switcher_screen_height(1)),
        3,
        2,
        switcher_run(0, 2, 1, 3),
    )
    .expect("a screen that holds one row lists one");
    assert_eq!(layout.rows.len(), 1);
    assert_eq!(
        layout.first, 2,
        "the one row there is room for is the one the walk is standing over"
    );
}

#[test]
fn a_screen_too_short_for_every_window_lists_one_run_of_it_at_a_time() {
    let screen = switcher_screen(switcher_screen_height(3));
    for index in 0..9 {
        for first in 0..9 {
            let layout = switcher_layout(screen, 9, index, switcher_run(first, index, 3, 9))
                .expect("three rows are worth drawing here");
            assert_eq!(
                layout.rows.len(),
                3,
                "a screen holding three rows lists three of the nine windows"
            );
            assert!(
                rectangle_fits(layout.panel, screen.rectangle),
                "the panel must stay on the screen it stands on"
            );
            assert!(
                (layout.first..layout.first + layout.rows.len()).contains(&index),
                "the window letting Alt go would land on must be one of the rows drawn"
            );
            assert!(
                layout.first + layout.rows.len() <= 9,
                "the list must not run off the end of the walk"
            );
        }
    }
    assert_eq!(
        switcher_layout(screen, 9, 4, switcher_run(3, 4, 3, 9))
            .expect("a walk in the middle is listed")
            .first,
        3,
        "a run already holding the walked window is the run that stays"
    );
    assert_eq!(
        switcher_layout(screen, 9, 2, switcher_run(3, 2, 3, 9))
            .expect("a walk before its run is listed")
            .first,
        2,
        "a walk above its run brings the run up to it"
    );
    assert_eq!(
        switcher_layout(screen, 9, 8, switcher_run(3, 8, 3, 9))
            .expect("a walk past its run is listed")
            .first,
        6,
        "a walk below its run brings the run down to it"
    );
}

#[test]
fn stepping_scrolls_a_list_too_long_for_its_screen_and_the_pointer_does_not() {
    let listed = 3;
    let count = 9;
    assert_eq!(
        switcher_run(0, 1, listed, count),
        0,
        "a walk inside the run it is showing leaves that run alone"
    );
    assert_eq!(
        switcher_run(0, 3, listed, count),
        1,
        "stepping past the bottom of the run scrolls it by the one row that takes"
    );
    assert_eq!(
        switcher_run(4, 3, listed, count),
        3,
        "stepping above the top of the run scrolls it up by the same one row"
    );
    assert_eq!(
        switcher_run(0, 8, listed, count),
        6,
        "wrapping to the end of the walk shows the end of the list"
    );
    assert_eq!(
        switcher_run(6, 0, listed, count),
        0,
        "and wrapping back to its start shows the start"
    );
    for index in 3..6 {
        assert_eq!(
            switcher_run(3, index, listed, count),
            3,
            "every row of a standing run is one the pointer can pick without moving it"
        );
    }
    assert_eq!(
        switcher_run(8, 6, listed, count),
        6,
        "a run left past the end of a shortened list is pulled back onto it"
    );
    assert_eq!(
        switcher_run(2, 0, 0, count),
        0,
        "and a screen listing nothing at all shows no run of it"
    );
}

/// A 4K screen at 200%, the shape a standing walk is most expensive on,
/// holding enough named windows for the panel to list a screenful of art.
fn walking_desktop() -> DesktopState {
    let mut state = scaled_desktop(200);
    state.windows = SWITCHER_WALK_TITLES
        .iter()
        .enumerate()
        .map(|(offset, title)| {
            let id = offset as u64 + 1;
            let mut window = window_at(id, "notepad");
            window.title = (*title).to_owned();
            window.rectangle = rect(80, 80, 900, 600);
            window
        })
        .collect();
    state.focused_window = Some(1);
    tab(migrate_state(state), alt())
}

/// Window titles of the length a person's own desktop carries, so the panel
/// lists the art a real walk lists rather than a handful of letters.
const SWITCHER_WALK_TITLES: [&str; 7] = [
    "Mutator — chat 19",
    "SeedTerm — ~/projects/SeedDesk",
    "Notepad — plan.md",
    "File Explorer — Downloads",
    "Task Manager",
    "Calculator",
    "Paint — untitled",
];

/// Pointer motion repaints both crossed rows; at 200% scale, titles as coverage runs emit hundreds
/// of draw calls and drop below half refresh rate, whereas cached title images stay one textured
/// quad per row. See [`SceneDetail::draws_labels_as_images`].
#[test]
fn a_standing_walk_holds_next_to_no_coverage_runs_to_repaint() {
    let mut state = walking_desktop();
    refresh_scene(&mut state);
    let layout = shown_switcher(&state);
    let within = |row: Rect, rectangle: SceneRect| {
        let standing = SceneRect::from_logical(row);
        rectangle.x >= standing.x
            && rectangle.y >= standing.y
            && rectangle.right() <= standing.right()
            && rectangle.bottom() <= standing.bottom()
    };
    let listed = |composed: &SceneComposition| {
        layout
            .rows
            .iter()
            .map(|row| {
                composed
                    .elements
                    .iter()
                    .filter(|element| within(row.row, element.rectangle))
                    .count()
            })
            .sum::<usize>()
    };

    // The composition the desktop settled on is the images one: this is the
    // display the repair is for, and a desktop that quietly took a lower rung
    // would pass every assertion below by drawing less.
    let images = compose_scene(&state, None, SceneDetail::IMAGES);
    assert_eq!(state.scene.len(), images.elements.len());
    for row in &layout.rows {
        let placed = images
            .rasters
            .iter()
            .filter(|raster| within(row.row, raster.rectangle))
            .count();
        assert!(
            placed >= 1,
            "every listed window names itself with one image rather than \
             coverage runs"
        );
    }

    // And the rung under it draws those same rows out of the runs it always
    // did, so a desktop whose images no longer fit loses nothing but speed.
    let runs = compose_scene(&state, None, SceneDetail::FULL);
    let (drawn, redrawn) = (listed(&images), listed(&runs));
    assert!(
        redrawn > 1_000,
        "this panel must be one whose listed windows really are a thousand \
         runs, not {redrawn}"
    );
    assert!(
        drawn * 20 < redrawn,
        "the panel still holds {drawn} rectangles a walk's own repaint would \
         draw one by one, against {redrawn} on the rung below it"
    );
}

/// Row hover must only swap the background plate; changing title text color on hover would rebuild
/// and re-upload two glyph images per pointer crossing.
#[test]
fn the_pointer_crossing_a_switcher_row_changes_only_its_plate() {
    let mut resting = walking_desktop();
    refresh_scene(&mut resting);
    let layout = shown_switcher(&resting);
    let before = compose_scene(&resting, None, SceneDetail::IMAGES).rasters_as_protocol();
    for row in layout.rows.iter().skip(1) {
        let mut moved = resting.clone();
        moved.pointer = pt(
            f64::from(row.row.x + row.row.width / 2),
            f64::from(row.row.y + row.row.height / 2),
        );
        assert!(
            note_switcher_pointer(&mut moved),
            "the panel answers a pointer standing on one of its rows"
        );
        refresh_scene(&mut moved);
        let after = compose_scene(&moved, None, SceneDetail::IMAGES).rasters_as_protocol();
        assert_eq!(
            before, after,
            "a pointer crossing a row neither replaces a listed window's image \
             nor moves one along the composition"
        );
    }
}

/// Popups and X11 splashes of a frontmost window sit above the chrome rung; keeping the active
/// switcher on the modal rung (screen and recordings) prevents a mid-walk window from covering it.
#[test]
fn a_window_opening_mid_walk_never_stands_over_the_switcher() {
    let resting = desk_state();
    assert_eq!(
        resting.appearance.scene_plane,
        ScenePlane::Chrome,
        "the fixture must start on the rung a program's popups stand over"
    );
    let mut walking = tab(resting, alt());
    assert_eq!(
        walking.appearance.scene_plane,
        ScenePlane::Modal,
        "the panel must stand over every client surface, popups included"
    );
    assert_eq!(
        walking.capture_scene_plane,
        ScenePlane::Modal,
        "a recording must show the panel where the screen does"
    );
    walking.windows.push(DesktopWindow {
        arrival: WindowArrival::Opened,
        client_app_id: "org.example.Browser".to_owned(),
        client_connection: 9,
        ..window_at(5, "browser")
    });
    let before = walking.clone();
    let arrived = window_event(
        walking,
        DesktopEvent::WindowArrived {
            window: 5,
            desktop_initiated: false,
        },
    );
    validate_migration(&before, &arrived)
        .expect("a window opening mid-walk must pass broker validation");
    assert_eq!(
        walked_to(&arrived),
        2,
        "the walk stays on the window it was standing over"
    );
    let layout = shown_switcher(&arrived);
    assert!(
        arrived.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(layout.panel)
                && element.rgba == switcher_rgba()
        }),
        "the panel must still be drawn after the window arrived"
    );
    assert_eq!(
        arrived.appearance.scene_plane,
        ScenePlane::Modal,
        "the window that just opened must not be able to cover the panel"
    );
    assert_eq!(arrived.capture_scene_plane, ScenePlane::Modal);
    let switched = release_alt(arrived);
    assert!(switcher_state(&switched).is_none());
    assert_eq!(
        switched.appearance.scene_plane,
        ScenePlane::Chrome,
        "a finished walk hands popups and menus their place over the shell back"
    );
    assert_eq!(switched.capture_scene_plane, ScenePlane::Chrome);
}

/// Because the modal rung leaves pointer focus on the underlying window, the shell must force an
/// arrow cursor over the switcher panel and restore the app's cursor once outside.
#[test]
fn the_pointer_on_the_switcher_wears_the_arrow_whatever_the_program_under_it_asked_for() {
    let mut state = walking_three();
    state.pointer_cursor = PointerCursor::Text;
    let layout = shown_switcher(&state);
    let on_panel = move_pointer(state.clone(), centre_of(layout.rows[1].row));
    let grid = OutputGrid::under(&on_panel, on_panel.pointer);
    assert_eq!(
        on_panel.appearance.cursor,
        cursor_spans(grid, cursor_growth(&on_panel), PointerCursor::Default),
        "a pointer on the panel must not wear the text beam of the program under it"
    );
    assert_eq!(
        on_panel.appearance.cursor_presentation,
        CursorPresentation::Generation
    );
    let off_panel = move_pointer(state, Point { x: 200.0, y: 150.0 });
    let grid = OutputGrid::under(&off_panel, off_panel.pointer);
    assert_eq!(
        off_panel.appearance.cursor,
        cursor_spans(grid, cursor_growth(&off_panel), PointerCursor::Text),
        "off the panel the program's own cursor is drawn again"
    );
}

#[test]
fn switcher_slots_hold_when_another_window_closes_under_the_pointer() {
    for button in [PRIMARY_POINTER_BUTTON, CONTEXT_MENU_BUTTON] {
        let mut state = desk_state();
        state
            .windows
            .iter_mut()
            .find(|window| window.id == 3)
            .unwrap()
            .mapped = true;
        state.windows.push(window_at(4, "fourth"));
        let state = tab(state, alt());
        let layout = shown_switcher(&state);
        let aimed = switcher_state(&state).unwrap().order[2];
        let row = layout.rows[2].row;
        let point = pt(
            f64::from(row.x + row.width / 2),
            f64::from(row.y + row.height / 2),
        );
        let mut state = drag_event(state, DesktopEvent::PointerMotion { position: point });
        let removed = switcher_state(&state).unwrap().order[0];
        state.windows.retain(|window| window.id != removed);
        if state.focused_window == Some(removed) {
            state.focused_window = None;
        }
        let state = migrate_state(state);
        assert_eq!(
            shown_switcher(&state)
                .rows
                .iter()
                .map(|row| row.row)
                .collect::<Vec<_>>(),
            layout.rows.iter().map(|row| row.row).collect::<Vec<_>>()
        );
        assert_eq!(
            switcher_target_at(&state, &switcher_state(&state).unwrap()),
            Some(SwitcherTarget::Window(aimed))
        );
        let (state, action) = press_button_at(state, point.x, point.y, button);
        assert_eq!(action, DesktopAction::None);
        assert_eq!(state.focused_window, Some(aimed));
    }
}

#[test]
fn switcher_slots_disable_a_departed_window_and_skip_it_without_compacting() {
    let mut state = desk_state();
    state
        .windows
        .iter_mut()
        .find(|window| window.id == 3)
        .unwrap()
        .mapped = true;
    let state = tab(state, alt());
    let layout = shown_switcher(&state);
    let row = layout.rows[1].row;
    let point = pt(
        f64::from(row.x + row.width / 2),
        f64::from(row.y + row.height / 2),
    );
    let mut state = drag_event(state, DesktopEvent::PointerMotion { position: point });
    let departed = walked_to(&state);
    state.windows.retain(|window| window.id != departed);
    let mut state = migrate_state(state);
    assert_eq!(switcher_state(&state).unwrap().order.len(), 3);
    assert_ne!(walked_to(&state), departed);
    assert_eq!(
        switcher_target_at(&state, &switcher_state(&state).unwrap()),
        Some(SwitcherTarget::Plate)
    );
    assert!(
        !shell_widget_inspection(&state)
            .unwrap()
            .nodes
            .last()
            .unwrap()
            .interactive
    );
    let switcher = switcher_state(&state).unwrap();
    let view = switcher_view(&state, &switcher).unwrap();
    assert!(!view.available[1]);
    let mut solids = Vec::new();
    let mut rasters = Vec::new();
    push_switcher(
        &mut SceneLayers {
            solids: &mut solids,
            rasters: &mut rasters,
            images: false,
        },
        OutputGrid::of(&state, view.output),
        &view,
        SceneDetail::FULL,
    );
    assert!(solids
        .iter()
        .any(|element| element.rgba == switcher_icon_rgba().map(|channel| channel / 2)));
    for button in [PRIMARY_POINTER_BUTTON, CONTEXT_MENU_BUTTON] {
        let before = state.focused_window;
        let (next, action) = press_button_at(state, point.x, point.y, button);
        assert_eq!(action, DesktopAction::None);
        assert_eq!(next.focused_window, before);
        assert!(switcher_state(&next).is_some());
        state = next;
    }
    state = tab(state, alt());
    assert_eq!(switcher_state(&state).unwrap().order.len(), 3);
    assert_ne!(walked_to(&state), departed);
    let focused = state.focused_window;
    state.windows.retain(|window| Some(window.id) == focused);
    state = migrate_state(state);
    assert!(
        switcher_state(&state).is_some(),
        "one live window keeps the held panel's unavailable slots"
    );
    state.windows.clear();
    state.focused_window = None;
    assert!(
        switcher_state(&migrate_state(state)).is_none(),
        "no live window closes the panel"
    );
}

#[test]
fn switcher_slots_keep_a_press_after_exit_and_apply_only_the_newest_order() {
    let mut state = desk_state();
    state
        .windows
        .iter_mut()
        .find(|window| window.id == 3)
        .unwrap()
        .mapped = true;
    state.windows.push(window_at(4, "four"));
    state.windows.push(window_at(5, "five"));
    let state = tab(state, alt());
    let row = shown_switcher(&state).rows[1].row;
    let point = pt(
        f64::from(row.x + row.width / 2),
        f64::from(row.y + row.height / 2),
    );
    let (state, action) = pointer_down_at(state, point.x, point.y);
    assert_eq!(action, DesktopAction::None);
    let original = switcher_state(&state).unwrap().order;
    let mut state = drag_event(state, pointer_motion(5.0, 5.0));
    state.windows.retain(|window| window.id != 3);
    state = migrate_state(state);
    assert_eq!(switcher_state(&state).unwrap().order, original);
    state.windows.retain(|window| window.id != 4);
    state = migrate_state(state);
    assert_eq!(switcher_state(&state).unwrap().order, original);
    let state = release_at(state, 5.0, 5.0);
    let order = switcher_state(&state).unwrap().order;
    assert_eq!(
        order,
        original
            .into_iter()
            .filter(|id| ![3, 4].contains(id))
            .collect::<Vec<_>>()
    );
}

#[test]
fn switcher_slots_ignore_arrivals_and_focus_changes_during_a_keyboard_gesture() {
    let mut state = desk_state();
    state
        .windows
        .iter_mut()
        .find(|window| window.id == 3)
        .unwrap()
        .mapped = true;
    state.pointer = Point { x: 5.0, y: 5.0 };
    let mut state = tab(state, alt());
    let original = switcher_state(&state).unwrap().order;
    let rectangles = shown_switcher(&state)
        .rows
        .iter()
        .map(|row| row.row)
        .collect::<Vec<_>>();
    state.windows.push(window_at(4, "arriving"));
    state.focused_window = Some(4);
    state.windows.reverse();
    state = migrate_state(state);
    assert_eq!(switcher_state(&state).unwrap().order, original);
    assert_eq!(
        shown_switcher(&state)
            .rows
            .iter()
            .map(|row| row.row)
            .collect::<Vec<_>>(),
        rectangles
    );
    state = tab(state, alt());
    assert_eq!(switcher_state(&state).unwrap().order, original);
    assert!(!switcher_state(&state).unwrap().order.contains(&4));
}

#[test]
fn switcher_slots_never_redirect_a_press_between_equal_titles_after_keyboard_scroll() {
    let mut state = desk_state();
    state.windows = (1..=30)
        .rev()
        .map(|id| {
            let mut window = window_at(id, "same-title-app");
            window.title = "same title".to_owned();
            window
        })
        .collect();
    state.focused_window = Some(1);
    let state = tab(state, alt());
    let layout = shown_switcher(&state);
    let row = layout.rows[0].row;
    let point = pt(
        f64::from(row.x + row.width / 2),
        f64::from(row.y + row.height / 2),
    );
    let (state, _) = pointer_down_at(state, point.x, point.y);
    let state = tab(tab(state, alt_shift()), alt_shift());
    assert!(switcher_state(&state).unwrap().first > 0);
    let state = release_at(state, point.x, point.y);
    assert_eq!(state.focused_window, Some(1));
    assert!(
        switcher_state(&state).is_some(),
        "the replacement row never receives the old press"
    );
}

#[test]
fn switcher_slots_close_on_escape_lock_or_output_loss_and_retire_the_press() {
    for ending in 0..3 {
        let state = tab(desk_state(), alt());
        let row = shown_switcher(&state).rows[1].row;
        let point = pt(f64::from(row.x + 4), f64::from(row.y + 4));
        let (mut state, _) = pointer_down_at(state, point.x, point.y);
        assert!(switcher_presentation_protected());
        match ending {
            0 => state = press_key(state, alt(), 1).0,
            1 => {
                update_generation_state(&mut state, |generation| {
                    generation.lock = Some(Lock::default())
                });
                state = migrate_state(state);
            }
            _ => {
                state.outputs.clear();
                state.displays.clear();
                state = migrate_state(state);
            }
        }
        assert!(switcher_state(&state).is_none());
        assert!(!switcher_presentation_protected());
        SHELL_BUTTONS.with(|buttons| assert!(buttons.borrow().armed().is_none()));
        let focus_after_cancellation = state.focused_window;
        let state = release_at(state, point.x, point.y);
        assert_eq!(
            state.focused_window, focus_after_cancellation,
            "no abandoned switcher press takes focus"
        );
    }
}
