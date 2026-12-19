fn autoscroll_event(state: DesktopState, event: DesktopEvent) -> (DesktopState, DesktopAction) {
    let before = state.clone();
    let response = handle_request(
        BrokerRequest::Event { state, event },
        &DesktopPolicy::default(),
    );
    let (state, action) = expect_updated(response);
    validate_migration(&before, &state).expect("the broker accepts the answer");
    (state, action)
}

fn autoscroll_button_answer(
    state: DesktopState,
    button: u32,
    pressed: bool,
    target_window: Option<u64>,
) -> (DesktopState, DesktopAction) {
    let button_state = if pressed {
        DesktopPointerButtonState::Pressed
    } else {
        DesktopPointerButtonState::Released
    };
    let position = state.pointer;
    autoscroll_event(
        state,
        pointer_button_on(button, position, button_state, target_window),
    )
}

fn autoscroll_button(
    state: DesktopState,
    button: u32,
    pressed: bool,
    target_window: Option<u64>,
) -> DesktopState {
    autoscroll_button_answer(state, button, pressed, target_window).0
}

fn autoscroll_move(state: DesktopState, x: f64, y: f64) -> DesktopState {
    autoscroll_event(state, pointer_motion(x, y)).0
}

fn autoscroll_wake(state: DesktopState, elapsed_micros: u64) -> (DesktopState, DesktopAction) {
    autoscroll_event(state, DesktopEvent::Wake { elapsed_micros })
}

fn over_the_window() -> DesktopState {
    autoscroll_move(arrangement_state(), 500.0, 400.0)
}

fn scroll_step(action: &DesktopAction) -> Option<(u64, f64, f64)> {
    match action {
        DesktopAction::ScrollWindow {
            window,
            horizontal,
            vertical,
        } => Some((*window, *horizontal, *vertical)),
        DesktopAction::Batch { actions } => actions.iter().find_map(scroll_step),
        _ => None,
    }
}

fn click_returned(action: &DesktopAction) -> Option<(u64, u32)> {
    match action {
        DesktopAction::ReturnPointerClick { window, button } => Some((*window, *button)),
        DesktopAction::Batch { actions } => actions.iter().find_map(click_returned),
        _ => None,
    }
}

fn anchor_drawn(state: &DesktopState) -> bool {
    let mut elements = Vec::new();
    push_autoscroll_anchor(&mut elements, state);
    !elements.is_empty()
}

#[test]
fn the_desktop_keeps_the_middle_button_for_itself_on_every_answer() {
    let state = over_the_window();
    assert_eq!(state.claimed_pointer_buttons, vec![AUTOSCROLL_BUTTON]);
    assert_eq!(
        state.pointer_hold, None,
        "nothing holds the pointer before a press"
    );
}

#[test]
fn scrolling_speed_rises_with_distance_and_rests_inside_the_dead_zone() {
    assert_eq!(autoscroll_speed(0.0), 0.0);
    assert_eq!(autoscroll_speed(AUTOSCROLL_DEAD_ZONE), 0.0);
    assert_eq!(autoscroll_speed(-AUTOSCROLL_DEAD_ZONE), 0.0);
    let near = autoscroll_speed(40.0);
    let far = autoscroll_speed(200.0);
    assert!(near > 0.0 && far > near * 4.0, "{near} then {far}");
    assert_eq!(
        autoscroll_speed(-200.0),
        -far,
        "up and left mirror down and right"
    );
    assert_eq!(autoscroll_speed(100_000.0), AUTOSCROLL_MAX_SPEED);
}

#[test]
fn the_arrow_points_the_way_the_window_is_carried() {
    assert_eq!(autoscroll_heading(1.0, 0.0), 0, "right");
    assert_eq!(autoscroll_heading(1.0, 1.0), 1, "down and right");
    assert_eq!(autoscroll_heading(0.0, 1.0), 2, "down");
    assert_eq!(autoscroll_heading(-1.0, 0.0), 4, "left");
    assert_eq!(autoscroll_heading(0.0, -1.0), 6, "up");
    assert_eq!(autoscroll_heading(1.0, -0.2), 0, "nearly right is right");
}

/// Middle-click released inside the dead zone returns the click and disarms; single-click latching
/// autoscroll is intentionally unsupported.
#[test]
fn a_middle_click_goes_back_to_its_program_and_scrolls_nothing() {
    let resting = over_the_window();
    let state = autoscroll_button(resting.clone(), AUTOSCROLL_BUTTON, true, Some(1));
    assert_eq!(
        state.pointer_hold,
        Some(PointerHold { window: 1 }),
        "a press over a window holds the pointer for it until it is a click or a scroll"
    );
    assert!(
        !anchor_drawn(&state),
        "a press that may be a click drew an anchor"
    );
    assert_eq!(
        state.appearance.cursor, resting.appearance.cursor,
        "a press that may be a click took the program's cursor away"
    );
    // A hand is never perfectly still.
    let state = autoscroll_move(state, 505.0, 395.0);
    let (_, action) = autoscroll_wake(state.clone(), 20_000);
    assert_eq!(
        scroll_step(&action),
        None,
        "a pointer inside the dead zone scrolled"
    );
    let (state, action) = autoscroll_button_answer(state, AUTOSCROLL_BUTTON, false, Some(1));
    assert_eq!(
        click_returned(&action),
        Some((1, AUTOSCROLL_BUTTON)),
        "the click was not handed back to the program it was made over"
    );
    assert_eq!(autoscroll_state(&state), None);
    assert_eq!(state.pointer_hold, None);
    assert!(generation_state(&state).autoscroll_releases.is_empty());

    let state = autoscroll_move(state, 500.0, 600.0);
    assert_eq!(
        autoscroll_state(&state),
        None,
        "pointing after a click scrolls"
    );
    let (_, action) = autoscroll_wake(state, 20_000);
    assert_eq!(scroll_step(&action), None);
}

#[test]
fn a_middle_drag_scrolls_towards_the_pointer_until_the_button_comes_up() {
    let state = autoscroll_button(over_the_window(), AUTOSCROLL_BUTTON, true, Some(1));
    let anchor = autoscroll_state(&state)
        .expect("a press starts a gesture")
        .anchor;
    assert_eq!(anchor, Point { x: 500.0, y: 400.0 });
    let (state, action) = autoscroll_wake(state, 20_000);
    assert_eq!(
        scroll_step(&action),
        None,
        "a pointer on its anchor scrolled"
    );

    let state = autoscroll_move(state, 500.0, 500.0);
    assert!(
        state
            .wake_after_micros
            .is_some_and(|wake| wake <= AUTOSCROLL_TICK_MICROS),
        "a scroll under way asks to be stepped every tick"
    );
    // As much time as really passed, up to the longest step.
    let (state, action) = autoscroll_wake(state, 20_000);
    let (window, horizontal, vertical) = scroll_step(&action).expect("a wake-up scrolls");
    assert_eq!((window, horizontal), (1, 0.0));
    assert_eq!(vertical, autoscroll_speed(100.0) * 0.02);
    let (state, action) = autoscroll_wake(state, 1_000_000);
    assert_eq!(
        scroll_step(&action).map(|(_, _, vertical)| vertical),
        Some(autoscroll_speed(100.0) * AUTOSCROLL_MAX_STEP_MICROS as f64 / 1_000_000.0)
    );
    let state = autoscroll_move(state, 420.0, 400.0);
    let (state, action) = autoscroll_wake(state, 8_000);
    let (_, horizontal, _) = scroll_step(&action).expect("a drag scrolls while held");
    assert!(horizontal < 0.0, "a drag to the left scrolled {horizontal}");

    let (state, action) = autoscroll_button_answer(state, AUTOSCROLL_BUTTON, false, Some(1));
    assert_eq!(
        click_returned(&action),
        None,
        "letting go of a drag clicked"
    );
    assert_eq!(autoscroll_state(&state), None);
    assert_eq!(state.pointer_hold, None);
    assert!(generation_state(&state).autoscroll_releases.is_empty());
    let (_, action) = autoscroll_wake(state, 20_000);
    assert_eq!(scroll_step(&action), None);
}

#[test]
fn a_drag_brought_back_to_its_anchor_is_no_click() {
    let state = autoscroll_button(over_the_window(), AUTOSCROLL_BUTTON, true, Some(1));
    let state = autoscroll_move(state, 500.0, 520.0);
    let state = autoscroll_move(state, 500.0, 400.0);
    let (state, action) = autoscroll_button_answer(state, AUTOSCROLL_BUTTON, false, Some(1));
    assert_eq!(click_returned(&action), None);
    assert_eq!(autoscroll_state(&state), None);
}

/// Another button pressed while the middle one is down ends the gesture, and
/// both are the desktop's: the broker kept the second press from the program
/// too, and the middle press is no longer a click on its own.
#[test]
fn another_button_ends_a_held_press_and_nothing_goes_back() {
    let state = autoscroll_button(over_the_window(), AUTOSCROLL_BUTTON, true, Some(1));
    let state = autoscroll_button(state, PRIMARY_POINTER_BUTTON, true, Some(1));
    assert_eq!(autoscroll_state(&state), None, "the other press ended it");
    assert_eq!(state.pointer_hold, None);
    let (state, action) = autoscroll_button_answer(state, PRIMARY_POINTER_BUTTON, false, Some(1));
    assert_eq!(click_returned(&action), None);
    let (state, action) = autoscroll_button_answer(state, AUTOSCROLL_BUTTON, false, Some(1));
    assert_eq!(click_returned(&action), None, "a chord handed back a click");
    assert!(generation_state(&state).autoscroll_releases.is_empty());
}

#[test]
fn escape_ends_a_scroll_and_is_kept_from_the_window() {
    let state = autoscroll_button(over_the_window(), AUTOSCROLL_BUTTON, true, Some(1));
    let state = autoscroll_move(state, 500.0, 500.0);
    let (state, _, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(
        consumed,
        "the window heard the Escape that ended its scroll"
    );
    assert_eq!(autoscroll_state(&state), None);
    assert_eq!(state.pointer_hold, None);
    let (_, action) = autoscroll_button_answer(state, AUTOSCROLL_BUTTON, false, Some(1));
    assert_eq!(click_returned(&action), None);
}

/// Before the pointer travels, nothing of a scroll shows, so nothing of one
/// answers the keyboard either: Escape is the program's, and the click still
/// goes back to it.
#[test]
fn escape_before_the_pointer_travels_is_the_programs() {
    let state = autoscroll_button(over_the_window(), AUTOSCROLL_BUTTON, true, Some(1));
    let (state, _, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(
        !consumed,
        "an Escape with no scroll showing was kept from the program"
    );
    let (_, action) = autoscroll_button_answer(state, AUTOSCROLL_BUTTON, false, Some(1));
    assert_eq!(click_returned(&action), Some((1, AUTOSCROLL_BUTTON)));
}

#[test]
fn a_middle_click_on_this_desktops_own_surfaces_scrolls_nothing() {
    let state = autoscroll_button(over_the_window(), AUTOSCROLL_BUTTON, true, None);
    let (state, action) = autoscroll_button_answer(state, AUTOSCROLL_BUTTON, false, None);
    assert_eq!(autoscroll_state(&state), None);
    assert_eq!(state.pointer_hold, None);
    assert_eq!(click_returned(&action), None);
}

/// Camera indicators keep their own regions without taking an unrelated
/// window's pointer gesture; an actual switcher still defers that gesture.
#[test]
fn autoscroll_uses_the_point_owner_beneath_camera_awareness() {
    let camera = crate::camera::stand_in(one_running_camera());
    reset_camera_awareness();
    reset_camera_awareness_view();
    let state = over_the_window();
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    assert_eq!(
        InteractionRoute::of(&state).pointer(),
        InteractionOwner::Shell
    );
    assert!(!camera_awareness_claims(&state, state.pointer));
    let held = autoscroll_button(state, AUTOSCROLL_BUTTON, true, Some(1));
    assert_eq!(held.pointer_hold, Some(PointerHold { window: 1 }));
    let (mut state, action) = autoscroll_button_answer(held, AUTOSCROLL_BUTTON, false, Some(1));
    assert_eq!(click_returned(&action), Some((1, AUTOSCROLL_BUTTON)));
    assert_eq!(state.pointer_hold, None);

    // A modal panel keeps hover on the underlying native window. Neither
    // its plate nor its background may therefore start that window's scroll.
    state.windows[0].rectangle = state.outputs[0];
    activate_camera_awareness(&state, CameraAwarenessTarget::Indicator { output: 0 });
    refresh_scene(&mut state);
    let layout = camera_awareness_layout(&state);
    for area in [layout.indicators[0].rectangle, layout.panel.unwrap().panel] {
        let pointer = pt(
            f64::from(area.x) + f64::from(area.width) / 2.0,
            f64::from(area.y) + f64::from(area.height) / 2.0,
        );
        assert!(state.windows[0].rectangle.contains(pointer));
        state.pointer = pointer;
        assert!(camera_awareness_claims(&state, pointer));
        let held = autoscroll_button(state, AUTOSCROLL_BUTTON, true, Some(1));
        assert_eq!(held.pointer_hold, None);
        assert_eq!(autoscroll_state(&held), None);
        let (released, action) = autoscroll_button_answer(held, AUTOSCROLL_BUTTON, false, Some(1));
        assert_eq!(click_returned(&action), None);
        state = released;
    }
    let mut switching = desk_state();
    open_switcher(&mut switching, false);
    assert!(switcher_panel(&switching).is_some());
    assert!(!begin_autoscroll(
        &mut switching,
        Some(1),
        AUTOSCROLL_BUTTON
    ));
    drop(camera);
    reset_camera_awareness();
    reset_camera_awareness_view();
}

#[test]
fn a_middle_press_beside_an_open_menu_puts_it_away() {
    let state = open_menu(click_focus_state());
    let window = state.windows[0].rectangle;
    let menu = menu_panel_rect(shell(output()));
    let beside = (window.y..window.bottom())
        .step_by(10)
        .flat_map(|y| (window.x..window.right()).step_by(10).map(move |x| (x, y)))
        .map(|(x, y)| Point {
            x: f64::from(x) + 0.5,
            y: f64::from(y) + 0.5,
        })
        .find(|point| !menu.contains(*point))
        .expect("the menu leaves some of the window uncovered");
    let state = autoscroll_move(state, beside.x, beside.y);
    assert!(generation_state(&state).menu_output.is_some());
    let state = autoscroll_button(state, AUTOSCROLL_BUTTON, true, Some(1));
    assert_eq!(generation_state(&state).menu_output, None);
    assert_eq!(state.pointer_hold, Some(PointerHold { window: 1 }));
}

/// Broker refuses pointer holds for unshown windows or behind the lock screen and drops holds on
/// session leave; pending clicks and active scrolls both end immediately and never return the click
/// on later release.
#[test]
fn a_held_press_ends_with_its_window_and_behind_the_lock() {
    let pressed = autoscroll_button(over_the_window(), AUTOSCROLL_BUTTON, true, Some(1));

    let (suspended, _) = autoscroll_event(pressed.clone(), DesktopEvent::SessionSuspending);
    assert_eq!(autoscroll_state(&suspended), None);
    assert_eq!(suspended.pointer_hold, None);

    let mut gone = pressed.clone();
    gone.windows[0].mapped = false;
    let (gone, _) = autoscroll_event(gone, DesktopEvent::StateChanged);
    assert_eq!(autoscroll_state(&gone), None);
    assert_eq!(gone.pointer_hold, None);
    let (_, action) = autoscroll_button_answer(gone, AUTOSCROLL_BUTTON, false, Some(1));
    assert_eq!(click_returned(&action), None);

    let mut locked = pressed;
    locked.power.lock_required = true;
    let (locked, _) = autoscroll_event(locked, DesktopEvent::StateChanged);
    assert_eq!(autoscroll_state(&locked), None);
    assert_eq!(locked.pointer_hold, None);
}

#[test]
fn a_scrolling_pointer_wears_its_direction_and_the_anchor_stands_drawn() {
    let resting = over_the_window();
    let state = autoscroll_button(resting.clone(), AUTOSCROLL_BUTTON, true, Some(1));
    let down = autoscroll_move(state, 500.0, 600.0);
    assert!(anchor_drawn(&down), "the anchor is not drawn");
    assert_ne!(down.appearance.cursor, resting.appearance.cursor);
    let right = autoscroll_move(down.clone(), 700.0, 400.0);
    assert_ne!(right.appearance.cursor, down.appearance.cursor);
    let home = autoscroll_move(right.clone(), 500.0, 400.0);
    assert!(anchor_drawn(&home));
    assert_ne!(home.appearance.cursor, right.appearance.cursor);
    assert_ne!(home.appearance.cursor, resting.appearance.cursor);
}
