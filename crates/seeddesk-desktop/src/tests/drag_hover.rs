use super::*;

fn active_drag(id: u64) -> seeddesk_core::desktop_protocol::ActiveDrag {
    seeddesk_core::desktop_protocol::ActiveDrag {
        id: seeddesk_core::desktop_protocol::DesktopDragId(id),
        native_files: true,
    }
}

fn hover_window_button(state: &mut DesktopState, window: u64) {
    state.pointer = centre_of(window_button(state, window));
    settle_bar_open(state);
}

fn settle_hover(state: &mut DesktopState, now: u64) {
    // A composition starts with no requested wake, and policy adds one only
    // while a particular target has a pending deadline.
    state.wake_after_micros = None;
    assert!(settle_task_drag_hover_at(state, now));
}

#[test]
fn a_file_drag_exposes_one_exact_task_after_dwell_and_keeps_it_on_leave() {
    let mut state = grouped_desk();
    minimize_window(&mut state, 4);
    let original = shown_windows(&state);
    state.active_drag = Some(active_drag(10));
    hover_window_button(&mut state, 4);
    settle_hover(&mut state, 100);
    assert_eq!(shown_windows(&state), original);
    let pending = generation_state(&state)
        .task_drag_hover
        .unwrap()
        .pending
        .unwrap();
    assert_eq!(pending.window, 4);
    settle_hover(&mut state, pending.deadline_micros - 1);
    assert!(!window_is_shown(&state, 4));
    settle_hover(&mut state, pending.deadline_micros);
    assert!(window_is_shown(&state, 4));
    assert_eq!(state.focused_window, Some(4));
    assert_eq!(state.windows.last().unwrap().id, 4);
    let order = window_order(&state);
    state.pointer = Point { x: 300.0, y: 300.0 };
    settle_hover(&mut state, pending.deadline_micros + 1);
    assert_eq!(window_order(&state), order);
    assert!(window_is_shown(&state, 4));
    assert_eq!(generation_state(&state).peek, None);
    assert_eq!(state.wake_after_micros, None);
    state.active_drag = None;
    assert!(!settle_task_drag_hover_at(
        &mut state,
        pending.deadline_micros + 2
    ));
    assert!(generation_state(&state).task_drag_hover.is_none());
    assert!(
        window_is_shown(&state, 4),
        "ending a drag never unshows its chosen destination"
    );
}

#[test]
fn file_drag_group_rows_commit_exposure_without_restoring_an_old_peek() {
    let mut state = peeking_at(1);
    assert!(generation_state(&state).peek.is_some());
    state.active_drag = Some(active_drag(11));
    state.pointer = centre_of(list_row(&state, 2));
    settle_hover(&mut state, 1_000);
    assert_eq!(generation_state(&state).peek, None);
    let pending = generation_state(&state)
        .task_drag_hover
        .unwrap()
        .pending
        .unwrap();
    assert_eq!(pending.window, 2);
    settle_hover(&mut state, pending.deadline_micros);
    assert_eq!(state.focused_window, Some(2));
    assert!(window_is_shown(&state, 2));
    state.pointer = Point { x: 600.0, y: 400.0 };
    settle_hover(&mut state, pending.deadline_micros + 1);
    assert_eq!(state.focused_window, Some(2));
    assert!(window_is_shown(&state, 2));
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn file_drag_target_changes_coalesce_and_each_new_drag_restarts_the_deadline() {
    let mut state = grouped_desk();
    state.active_drag = Some(active_drag(12));
    hover_window_button(&mut state, 4);
    settle_hover(&mut state, 0);
    settle_hover(&mut state, 100);
    let first = generation_state(&state)
        .task_drag_hover
        .unwrap()
        .pending
        .unwrap();
    assert_eq!(first.deadline_micros, TASK_DRAG_DWELL_MICROS);
    // Moving off a target cancels its timer even while the chip stays open.
    state.pointer = Point { x: 700.0, y: 400.0 };
    settle_hover(&mut state, 200);
    assert_eq!(
        generation_state(&state).task_drag_hover.unwrap().pending,
        None
    );
    hover_window_button(&mut state, 4);
    settle_hover(&mut state, 300);
    assert_eq!(
        generation_state(&state)
            .task_drag_hover
            .unwrap()
            .pending
            .unwrap()
            .deadline_micros,
        300 + TASK_DRAG_DWELL_MICROS
    );
    state.active_drag = Some(active_drag(13));
    settle_hover(&mut state, 400);
    let next = generation_state(&state).task_drag_hover.unwrap();
    assert_eq!(next.drag, active_drag(13).id);
    assert_eq!(
        next.pending.unwrap().deadline_micros,
        400 + TASK_DRAG_DWELL_MICROS
    );
    assert_eq!(next.exposed, None);
    state.pointer = centre_of(grouped_chip(&state));
    settle_bar_open(&mut state);
    state.pointer = centre_of(list_row(&state, 1));
    settle_hover(&mut state, 500);
    let first_row = generation_state(&state)
        .task_drag_hover
        .unwrap()
        .pending
        .unwrap();
    state.pointer = centre_of(list_row(&state, 2));
    settle_hover(&mut state, 600);
    let second_row = generation_state(&state)
        .task_drag_hover
        .unwrap()
        .pending
        .unwrap();
    assert_eq!(second_row.window, 2);
    assert_eq!(second_row.deadline_micros, 600 + TASK_DRAG_DWELL_MICROS);
    settle_hover(&mut state, first_row.deadline_micros);
    assert_eq!(
        generation_state(&state).task_drag_hover.unwrap().exposed,
        None
    );
    settle_hover(&mut state, second_row.deadline_micros);
    assert_eq!(
        generation_state(&state).task_drag_hover.unwrap().exposed,
        Some(2)
    );
}

#[test]
fn a_vanished_drag_destination_cancels_without_selecting_a_replacement() {
    let mut state = grouped_desk();
    state.active_drag = Some(active_drag(14));
    hover_window_button(&mut state, 4);
    settle_hover(&mut state, 0);
    state.windows.retain(|window| window.id != 4);
    // Keep the same pointer coordinates: a departed stable slot cannot become
    // whichever other window later occupies its position.
    settle_hover(&mut state, TASK_DRAG_DWELL_MICROS);
    let hover = generation_state(&state).task_drag_hover.unwrap();
    assert_eq!(hover.pending, None);
    assert_eq!(hover.exposed, None);
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn ordinary_hover_and_unknown_drag_offers_never_gain_file_exposure_policy() {
    let mut state = grouped_desk();
    hover_window_button(&mut state, 4);
    let before = window_order(&state);
    assert!(!settle_task_drag_hover_at(&mut state, 0));
    state.active_drag = Some(seeddesk_core::desktop_protocol::ActiveDrag {
        native_files: false,
        ..active_drag(15)
    });
    assert!(!settle_task_drag_hover_at(&mut state, u64::MAX));
    assert_eq!(window_order(&state), before);
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(generation_state(&state).task_drag_hover, None);
}

fn move_hover_pointer(state: DesktopState, id: u64, x: f64) -> DesktopState {
    event(
        state,
        DesktopEvent::WindowMoveRequested {
            window: 1,
            button: 272,
            move_origin: None,
            grab_offset: Some(Point { x, y: 10.0 }),
            drag_id: Some(active_drag(id).id),
        },
    )
    .0
}

#[test]
fn an_old_drag_end_cannot_retire_a_newer_move_of_the_same_window_and_button() {
    let mut state = click_focus_state();
    state.active_drag = Some(active_drag(20));
    state = move_hover_pointer(state, 20, 12.0);
    assert_eq!(
        generation_state(&state).drag.unwrap().drag_id,
        Some(active_drag(20).id)
    );
    state.active_drag = Some(active_drag(21));
    state = move_hover_pointer(state, 21, 34.0);
    let newer = generation_state(&state).drag.unwrap();
    assert_eq!(newer.offset_x, 34.0);
    state = event(
        state,
        DesktopEvent::DragStateChanged {
            drag: active_drag(20),
            active: false,
            dropped_window: None,
        },
    )
    .0;
    assert_eq!(generation_state(&state).drag, Some(newer));
    state.active_drag = None;
    state = event(
        state,
        DesktopEvent::DragStateChanged {
            drag: active_drag(21),
            active: false,
            dropped_window: None,
        },
    )
    .0;
    assert_eq!(generation_state(&state).drag, None);
}

#[test]
fn drag_resynchronization_retires_only_its_own_move_and_restore_keeps_live_truth() {
    let mut state = click_focus_state();
    state.active_drag = Some(active_drag(30));
    state = move_hover_pointer(state, 30, 12.0);
    state.active_drag = None;
    state = event(state, DesktopEvent::StateChanged).0;
    assert_eq!(generation_state(&state).drag, None);
    // An ordinary title-bar move is independent of the ended data drag.
    begin_window_drag(&mut state, 1, 272, None, None);
    state = event(
        state,
        DesktopEvent::DragStateChanged {
            drag: active_drag(30),
            active: false,
            dropped_window: None,
        },
    )
    .0;
    assert!(generation_state(&state).drag.is_some());
    state.active_drag = Some(active_drag(31));
    state = move_hover_pointer(state, 31, 14.0);
    let DesktopResponse::Restored {
        state: mut restored,
        ..
    } = handle_request(
        BrokerRequest::Restore {
            state,
            repository_catalog: None,
        },
        &DesktopPolicy::default(),
    )
    else {
        panic!("restore must preserve canonical drag truth");
    };
    assert_eq!(restored.active_drag, Some(active_drag(31)));
    assert!(
        generation_state(&restored).drag.is_none(),
        "broker must rearm the live attachment"
    );
    restored = move_hover_pointer(restored, 31, 14.0);
    assert_eq!(
        generation_state(&restored).drag.unwrap().drag_id,
        Some(active_drag(31).id)
    );
    restored = move_hover_pointer(restored, 30, 99.0);
    assert_eq!(
        generation_state(&restored).drag.unwrap().offset_x,
        14.0,
        "an old move cannot replace the live one"
    );
}

#[test]
fn an_accepted_drop_focuses_and_raises_the_receiving_window() {
    let mut state = grouped_desk();
    focus_and_raise(&mut state, 1);
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(state.windows.last().unwrap().id, 1);
    state.active_drag = None;
    let state = event(
        state,
        DesktopEvent::DragStateChanged {
            drag: active_drag(40),
            active: false,
            dropped_window: Some(4),
        },
    )
    .0;
    assert_eq!(state.focused_window, Some(4));
    assert_eq!(state.windows.last().unwrap().id, 4);
}

#[test]
fn a_refused_cancelled_or_superseded_drag_end_leaves_focus_unchanged() {
    let mut state = grouped_desk();
    let order = window_order(&state);
    state.active_drag = None;
    state = event(
        state,
        DesktopEvent::DragStateChanged {
            drag: active_drag(41),
            active: false,
            dropped_window: None,
        },
    )
    .0;
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(window_order(&state), order);

    // An active notification never focuses a drop target.
    state.active_drag = Some(active_drag(42));
    state = event(
        state,
        DesktopEvent::DragStateChanged {
            drag: active_drag(42),
            active: true,
            dropped_window: Some(4),
        },
    )
    .0;
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(window_order(&state), order);

    // A stale drag end arriving after a newer drag began never steals focus.
    state = event(
        state,
        DesktopEvent::DragStateChanged {
            drag: active_drag(41),
            active: false,
            dropped_window: Some(4),
        },
    )
    .0;
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(window_order(&state), order);
}

#[test]
fn protected_layers_and_non_focusable_targets_never_steal_focus_on_drop() {
    // Locked desktop refuses focus changes.
    let mut locked = grouped_desk();
    update_generation_state(&mut locked, |generation| {
        generation.lock = Some(Lock::default());
    });
    locked.focused_window = None;
    let locked_order = window_order(&locked);
    let locked = event(
        locked,
        DesktopEvent::DragStateChanged {
            drag: active_drag(50),
            active: false,
            dropped_window: Some(4),
        },
    )
    .0;
    assert_eq!(locked.focused_window, None);
    assert_eq!(window_order(&locked), locked_order);

    // An open Start menu keeps focus untouched.
    let mut menu_open = grouped_desk();
    update_generation_state(&mut menu_open, |generation| {
        generation.menu_output = Some(0);
    });
    let menu_order = window_order(&menu_open);
    let menu_open = event(
        menu_open,
        DesktopEvent::DragStateChanged {
            drag: active_drag(51),
            active: false,
            dropped_window: Some(4),
        },
    )
    .0;
    assert_eq!(menu_open.focused_window, Some(1));
    assert_eq!(window_order(&menu_open), menu_order);

    // Minimized window is not unminimized or focused by a stale drop event.
    let mut minimized = grouped_desk();
    minimize_window(&mut minimized, 4);
    let minimized = event(
        minimized,
        DesktopEvent::DragStateChanged {
            drag: active_drag(52),
            active: false,
            dropped_window: Some(4),
        },
    )
    .0;
    assert_eq!(minimized.focused_window, Some(1));
    assert!(!window_is_shown(&minimized, 4));

    // A camera inset never takes focus on drop.
    let mut camera = grouped_desk();
    focus_and_raise(&mut camera, 1);
    camera
        .windows
        .iter_mut()
        .find(|window| window.id == 4)
        .unwrap()
        .application_id = Some(CAMERA_APPLICATION_ID.to_owned());
    let camera = event(
        camera,
        DesktopEvent::DragStateChanged {
            drag: active_drag(53),
            active: false,
            dropped_window: Some(4),
        },
    )
    .0;
    assert_eq!(camera.focused_window, Some(1));

    // A desktop-owned window (such as a settling file question) never takes
    // focus or raises on drop.
    let mut desktop_owned = grouped_desk();
    focus_and_raise(&mut desktop_owned, 1);
    desktop_owned
        .windows
        .iter_mut()
        .find(|window| window.id == 4)
        .unwrap()
        .presentation
        .pointer_input = WindowPointerInput::Desktop;
    let desktop_owned_order = window_order(&desktop_owned);
    focus_drag_drop_target(&mut desktop_owned, 4);
    assert_eq!(desktop_owned.focused_window, Some(1));
    assert_eq!(window_order(&desktop_owned), desktop_owned_order);

    // An active peek is retired without reverting focus away from the dropped window.
    let mut peeking = peeking_at(1);
    assert!(generation_state(&peeking).peek.is_some());
    peeking.pointer = Point { x: 600.0, y: 400.0 };
    let peeking = event(
        peeking,
        DesktopEvent::DragStateChanged {
            drag: active_drag(54),
            active: false,
            dropped_window: Some(1),
        },
    )
    .0;
    assert_eq!(generation_state(&peeking).peek, None);
    assert_eq!(peeking.focused_window, Some(1));
    assert!(window_is_shown(&peeking, 1));
}
