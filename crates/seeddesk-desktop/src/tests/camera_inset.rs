/// The window the inset's launch opens in these tests.
const INSET: u64 = 80;

fn camera_catalog() -> HeldCatalog {
    hold_catalog(vec![catalog_app(CAMERA_APPLICATION_ID, 320, 360)])
}

fn camera_shortcut_modifiers() -> ShortcutModifiers {
    MOD_SUPER_ALT
}

fn tap_camera_key(state: DesktopState, code: u32) -> (DesktopState, DesktopAction) {
    let (state, action, consumed) = press_key(state, camera_shortcut_modifiers(), code);
    assert!(consumed, "Super+Alt with {code} is the desktop's");
    let (state, _, _) = key_event(
        state,
        key_press(code).mods(camera_shortcut_modifiers()).released(),
    );
    (state, action)
}

fn camera_window(context: u64, rectangle: Rect) -> DesktopWindow {
    DesktopWindow {
        application_id: Some(CAMERA_APPLICATION_ID.to_owned()),
        client_app_id: CAMERA_APPLICATION_ID.to_owned(),
        decoration: WindowDecoration::Server,
        ..window_of_launch(INSET, context, rectangle, true)
    }
}

fn camera_launch(action: &DesktopAction) -> (u64, Rect) {
    let launches = match action {
        DesktopAction::Batch { actions } => actions.iter().collect::<Vec<_>>(),
        action => vec![action],
    };
    launches
        .into_iter()
        .find_map(|action| match action {
            DesktopAction::LaunchApplication {
                application_id,
                launch_context,
                service_context,
                rectangle,
                size,
                ..
            } if application_id == CAMERA_APPLICATION_ID => {
                assert!(
                    seeddesk_core::desktop_protocol::valid_application_service_context(
                        service_context
                    ),
                    "the broker must accept the inset's launch context"
                );
                assert_eq!(*size, LaunchSize::Desktop, "the desktop decides its size");
                Some((*launch_context, *rectangle))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("the Camera app is started: {action:?}"))
}

fn mirror_desk(catalog: &HeldCatalog) -> (DesktopState, u64) {
    let mut state = migrate_state(click_focus_state());
    state.repository_catalog_id.clone_from(&catalog.identity);
    let focused = state
        .focused_window
        .expect("the fixture desktop has a window holding the keyboard");
    let (state, action) = tap_camera_key(state, CAMERA_INSET_EVDEV_CODE);
    let (context, rectangle) = camera_launch(&action);
    let area = work_area(shell_outputs(&state)[0]);
    assert_eq!(
        rectangle,
        camera_inset_rectangle(
            area,
            CameraInsetSize::Medium,
            CameraInsetCorner::BottomRight
        ),
        "it opens in the bottom-right corner of the screen at the middle size"
    );
    assert_eq!(generation_state(&state).camera_inset.launch, Some(context));
    // A launch frame standing there first would be recorded and take the
    // keyboard the inset is never given.
    assert!(generation_state(&state).launches.waiting.is_empty());
    // The program asks for a size of its own, as any other launch does.
    let window = DesktopWindow {
        client_size: Some(WindowSize {
            width: 320,
            height: 360,
        }),
        ..camera_window(context, rectangle)
    };
    (migrate_state(arrive(state, window)), focused)
}

fn primary_button(
    state: DesktopState,
    position: Point,
    pressed: DesktopPointerButtonState,
    button: u32,
) -> (DesktopState, DesktopAction) {
    pointer_event(
        state,
        DesktopEvent::PointerButton {
            origin: seeddesk_core::desktop_protocol::PointerButtonOrigin::Native,
            source_time: test_input_time(),
            press_sequence: test_pointer_sequence(pressed),
            position,
            button,
            state: pressed,
            // The pointer is held over the inset, so the broker may resolve
            // no window at all for the press.
            target_window: None,
        },
    )
}

fn middle_of(rectangle: Rect) -> Point {
    pt(
        f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
        f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
    )
}

#[test]
fn camera_inset_sizes_take_a_share_of_the_area_they_are_anchored_to() {
    let screen = rect(0, 0, 1920, 1080);
    assert_eq!(
        camera_inset_extent(screen, CameraInsetSize::Small),
        (172, 194)
    );
    assert_eq!(
        camera_inset_extent(screen, CameraInsetSize::Medium),
        (240, 270)
    );
    assert_eq!(
        camera_inset_extent(screen, CameraInsetSize::Large),
        (324, 365)
    );
    let tall = Rect {
        height: 2160,
        width: 3840,
        ..screen
    };
    assert_eq!(
        camera_inset_extent(tall, CameraInsetSize::Medium),
        (480, 540)
    );
    // A narrow region caps the height the sizes are taken from, so even the
    // largest fits inside it and the three stay distinct.
    let narrow = Rect {
        width: 300,
        height: 1000,
        ..screen
    };
    let sizes = [
        CameraInsetSize::Small,
        CameraInsetSize::Medium,
        CameraInsetSize::Large,
    ]
    .map(|size| camera_inset_extent(narrow, size));
    assert!(sizes[0].0 < sizes[1].0 && sizes[1].0 < sizes[2].0);
    assert!(sizes[2].0 <= narrow.width - 2 * CAMERA_INSET_MARGIN);
    let rectangle = camera_inset_rectangle(
        screen,
        CameraInsetSize::Medium,
        CameraInsetCorner::BottomRight,
    );
    assert_eq!(
        (rectangle.right(), rectangle.bottom()),
        (1920 - CAMERA_INSET_MARGIN, 1080 - CAMERA_INSET_MARGIN)
    );
    let rectangle =
        camera_inset_rectangle(screen, CameraInsetSize::Medium, CameraInsetCorner::TopLeft);
    assert_eq!(
        (rectangle.x, rectangle.y),
        (CAMERA_INSET_MARGIN, CAMERA_INSET_MARGIN)
    );
}

#[test]
fn the_camera_inset_stands_above_every_desktop_and_never_takes_the_keyboard() {
    let catalog = camera_catalog();
    let (state, focused) = mirror_desk(&catalog);
    let area = work_area(shell_outputs(&state)[0]);

    assert_eq!(camera_inset_window(&state), Some(INSET));
    assert_eq!(
        window_rectangle(&state, INSET),
        camera_inset_rectangle(
            area,
            CameraInsetSize::Medium,
            CameraInsetCorner::BottomRight
        ),
        "it stands in its corner, not where its program's own size would put it"
    );
    assert_eq!(
        state.focused_window,
        Some(focused),
        "the keyboard stays where it was"
    );
    assert!(
        owned_generation_state(&state).attention_windows.is_empty(),
        "and it asks for none"
    );
    let membership = window_membership(&state, INSET);
    assert!(membership.keep_above && membership.all_desktops);
    assert_eq!(
        state.windows.last().map(|window| window.id),
        Some(INSET),
        "it stands above the other windows"
    );
    assert_eq!(
        presentation(&state, INSET).frame,
        WindowFrame::NONE,
        "it wears no title bar"
    );
    assert!(!bar_window_order(&state).contains(&INSET));
    assert!(!switcher_order(&state).contains(&INSET));
    assert_eq!(
        presentation(&state, INSET).pointer_input,
        WindowPointerInput::Desktop,
        "its program never hears the pointer over the inset"
    );
    assert_eq!(
        presentation(&state, focused).pointer_input,
        WindowPointerInput::Application,
        "unrelated windows keep application pointer ownership"
    );
    assert_eq!(
        state.pointer_hold, None,
        "a standing inset must not install a global pointer hold"
    );
    assert!(!window_may_hold_focus(&state, INSET));

    let middle = middle_of(window_rectangle(&state, INSET));
    let (state, _) = pointer_event(state, DesktopEvent::PointerMotion { position: middle });
    let (state, _) = primary_button(
        state,
        middle,
        DesktopPointerButtonState::Pressed,
        PRIMARY_POINTER_BUTTON,
    );
    assert_eq!(state.focused_window, Some(focused));
    assert_eq!(
        state.pointer_hold,
        Some(PointerHold { window: INSET }),
        "an active inset drag holds the pointer until release"
    );
    let (state, _) = primary_button(
        state,
        middle,
        DesktopPointerButtonState::Released,
        PRIMARY_POINTER_BUTTON,
    );
    assert_eq!(
        state.pointer_hold, None,
        "releasing the inset ends the drag pointer hold"
    );
    assert_eq!(
        window_rectangle(&state, INSET),
        camera_inset_rectangle(
            area,
            CameraInsetSize::Medium,
            CameraInsetCorner::BottomRight
        ),
        "a click carries it nowhere"
    );

    let state = switch_desktop_with_shortcut(state, 2);
    assert!(
        presentation(&state, INSET).shown,
        "it is the same picture on every desktop"
    );
    assert_ne!(state.focused_window, Some(INSET));
}

#[test]
fn a_dragged_inset_snaps_into_the_nearest_corner_and_is_kept_there() {
    let catalog = camera_catalog();
    let (state, _) = mirror_desk(&catalog);
    let area = work_area(shell_outputs(&state)[0]);
    let start = middle_of(window_rectangle(&state, INSET));
    let (state, _) = pointer_event(state, DesktopEvent::PointerMotion { position: start });
    let (state, _) = primary_button(
        state,
        start,
        DesktopPointerButtonState::Pressed,
        PRIMARY_POINTER_BUTTON,
    );
    let drop = Point { x: 300.0, y: 150.0 };
    let (state, _) = pointer_event(state, DesktopEvent::PointerMotion { position: drop });
    let (state, action) = primary_button(
        state,
        drop,
        DesktopPointerButtonState::Released,
        PRIMARY_POINTER_BUTTON,
    );
    let top_left =
        camera_inset_rectangle(area, CameraInsetSize::Medium, CameraInsetCorner::TopLeft);
    assert_eq!(window_rectangle(&state, INSET), top_left);
    assert_eq!(
        persistent_state(&state).camera_inset_corner,
        Some(CameraInsetCorner::TopLeft)
    );
    assert!(
        matches!(action, DesktopAction::SavePersistentState { request: None }),
        "the corner is kept for next time: {action:?}"
    );
    assert!(generation_state(&state).drag.is_none());

    let mut state = state;
    state.windows.retain(|window| window.id != INSET);
    let state = migrate_state(state);
    let (_, action) = tap_camera_key(state, CAMERA_INSET_EVDEV_CODE);
    assert_eq!(camera_launch(&action).1, top_left);
}

#[test]
fn the_inset_key_closes_the_standing_inset_and_its_sizes_step_and_stop() {
    let catalog = camera_catalog();
    let (state, _) = mirror_desk(&catalog);
    let area = work_area(shell_outputs(&state)[0]);
    let at = |size| camera_inset_rectangle(area, size, CameraInsetCorner::BottomRight);

    let (state, action) = tap_camera_key(state, CAMERA_LARGER_EVDEV_CODE);
    assert!(matches!(
        action,
        DesktopAction::SavePersistentState { request: None }
    ));
    assert_eq!(window_rectangle(&state, INSET), at(CameraInsetSize::Large));
    let (state, action) = tap_camera_key(state, CAMERA_LARGER_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None, "large is the largest");
    let (state, _) = tap_camera_key(state, CAMERA_SMALLER_EVDEV_CODE);
    let (state, _) = tap_camera_key(state, CAMERA_SMALLER_EVDEV_CODE);
    assert_eq!(window_rectangle(&state, INSET), at(CameraInsetSize::Small));
    let (state, action) = tap_camera_key(state, CAMERA_SMALLER_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None, "small is the smallest");
    assert_eq!(
        persistent_state(&state).camera_inset_size,
        Some(CameraInsetSize::Small)
    );

    // Its secondary button opens its own short menu: the sizes it can still
    // step to and closing, nothing about arranging a window.
    let middle = middle_of(window_rectangle(&state, INSET));
    let (state, _) = pointer_event(state, DesktopEvent::PointerMotion { position: middle });
    let (state, _) = primary_button(
        state,
        middle,
        DesktopPointerButtonState::Pressed,
        CONTEXT_MENU_BUTTON,
    );
    let menu = window_menu_state(&state).expect("the secondary button opens the inset's menu");
    let actions = window_menu_items(&state, &menu)
        .into_iter()
        .filter_map(|item| match item {
            WindowMenuItem::Row { action, .. } => Some(action),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actions,
        vec![WindowMenuAction::CameraLarger, WindowMenuAction::Close]
    );

    let (_, action) = tap_camera_key(state, CAMERA_INSET_EVDEV_CODE);
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: INSET,
            request: WindowRequest::Close,
        },
        "the key that showed it asks it to close"
    );
}

fn camera_snipping_state(catalog: &HeldCatalog, camera: bool) -> DesktopState {
    a_session_home_is_standing();
    let mut state = migrate_state(screen_state(Point { x: 12.0, y: 200.0 }, &two_screens()));
    state.repository_catalog_id.clone_from(&catalog.identity);
    if camera {
        camera_backend_observed(
            &mut state,
            seeddesk_core::camera_portal::CameraBackendStatus::Ready,
            1,
        );
    }
    let _drafts = no_abandoned_draft();
    let (state, action, consumed) = press_key(state, MOD_NONE, PRINT_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    let (state, _) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
    state
}

#[test]
fn camera_is_offered_beside_the_sounds_only_when_a_camera_is_there() {
    let catalog = camera_catalog();
    let state = camera_snipping_state(&catalog, false);
    let snip = snip_state(&state).expect("the tool stands open");
    let layout = snip_layout(&state, &snip).expect("the toolbar has room");
    assert_eq!(
        layout
            .recording
            .as_ref()
            .and_then(|recording| recording.camera),
        None,
        "no camera, no Camera button"
    );
    let (state, _) = snip_key(state, SNIP_CAMERA_EVDEV_CODE);
    assert!(!snip_state(&state).unwrap().camera, "and C chooses nothing");

    let state = camera_snipping_state(&catalog, true);
    let snip = snip_state(&state).unwrap();
    let recording = snip_layout(&state, &snip)
        .and_then(|layout| layout.recording)
        .expect("recording rows");
    let camera = recording.camera.expect("a camera stands beside the sounds");
    assert_eq!(camera.y, recording.microphone.y, "on the same row");
    assert!(recording.system.right() <= camera.x);
    assert!(!snip.camera, "like the sounds, it starts off");
    let (state, _) = snip_key(state, SNIP_CAMERA_EVDEV_CODE);
    assert!(snip_state(&state).unwrap().camera);
    let (state, _) = snip_press(state, middle_of(camera));
    assert!(
        !snip_state(&state).unwrap().camera,
        "its button takes it out again"
    );
}

#[test]
fn recording_with_the_camera_opens_the_inset_in_the_recorded_corner_and_its_end_closes_it() {
    let catalog = camera_catalog();
    let outputs = two_screens();
    let state = camera_snipping_state(&catalog, true);
    let (state, _) = snip_key(state, SNIP_CAMERA_EVDEV_CODE);
    let from = Point { x: 400.0, y: 300.0 };
    let to = pt(1400.0, 900.0);
    let (state, action) = snip_drag(state, from, to);
    let actions = expect_batch_ref(&action);
    let Some(DesktopAction::StartDesktopCapture {
        capture, source, ..
    }) = actions.first().cloned()
    else {
        panic!("the recording starts first: {action:?}");
    };
    let region = source.initial_region();
    let (context, rectangle) = camera_launch(&action);
    assert_eq!(
        rectangle,
        camera_inset_rectangle(
            region,
            CameraInsetSize::Medium,
            CameraInsetCorner::BottomRight
        ),
        "the inset stands in the recorded area's own corner"
    );
    assert!(region.contains(pt(f64::from(rectangle.x), f64::from(rectangle.y))));
    let state = migrate_state(arrive(state, camera_window(context, rectangle)));
    assert_eq!(window_rectangle(&state, INSET), rectangle);
    assert_eq!(
        generation_state(&state).camera_inset.recording,
        Some(CameraInsetRecording {
            capture,
            opened: true
        })
    );

    let (state, action, _) = press_key(state, MOD_NONE, PRINT_EVDEV_CODE);
    assert_eq!(action, DesktopAction::StopDesktopCapture { capture });
    let (state, action) = recording_completed_event(
        state,
        capture_ended_event(capture, 30, DesktopCaptureOutcome::Completed),
    );
    let asked = |action: &DesktopAction| match action {
        DesktopAction::Batch { actions } => actions.iter().any(|action| {
            *action
                == DesktopAction::RequestWindow {
                    window: INSET,
                    request: WindowRequest::Close,
                }
        }),
        action => {
            *action
                == DesktopAction::RequestWindow {
                    window: INSET,
                    request: WindowRequest::Close,
                }
        }
    };
    let mut state = state;
    let mut closed = asked(&action);
    // The ask may travel on the next round trip, as a chip's "Close all" does.
    for _ in 0..3 {
        if closed {
            break;
        }
        let (next, action) = pointer_event(state, pointer_motion(10.0, 10.0));
        state = next;
        closed = asked(&action);
    }
    assert!(closed, "the inset the recording opened closes with it");
    assert_eq!(generation_state(&state).camera_inset.recording, None);
    let _ = outputs;
}

#[test]
fn a_window_recording_with_the_camera_records_the_windows_area_of_the_screen() {
    let catalog = camera_catalog();
    let state = camera_snipping_state(&catalog, true);
    let mut state = state;
    state.windows.push(DesktopWindow {
        rectangle: rect(200, 150, 900, 600),
        ..window_at(5, "editor")
    });
    let state = migrate_state(state);
    let (state, _) = snip_key(state, SNIP_CAMERA_EVDEV_CODE);
    let (state, _) = snip_key(state, DIGIT_TWO_EVDEV_CODE);
    let window = state
        .windows
        .iter()
        .find(|window| window.id == 5)
        .map(|window| window.rectangle)
        .unwrap();
    let (state, _) = pointer_event(
        state,
        DesktopEvent::PointerMotion {
            position: middle_of(window),
        },
    );
    let (_, action) = snip_press(state, middle_of(window));
    let actions = expect_batch_ref(&action);
    let Some(DesktopAction::StartDesktopCapture { source, .. }) = actions.first() else {
        panic!("the recording starts first: {action:?}");
    };
    assert!(
        matches!(source, DesktopCaptureSource::DesktopRegion { .. }),
        "the inset over the window has to be in the file: {source:?}"
    );
    camera_launch(&action);
}
