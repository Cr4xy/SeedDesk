//! Actual generation owner dispatch, independently of any GUI renderer.
use super::*;
use seeddesk_ui::accessibility::dwell::DwellPhase;

struct ClockGuard;
impl ClockGuard {
    fn start() -> Self {
        DWELL.with(|runtime| *runtime.borrow_mut() = DwellRuntime::default());
        SHELL_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
        let _ = take_bar_button_press();
        TEST_NOW.with(|now| now.set(Some(Duration::ZERO)));
        Self
    }
}
impl Drop for ClockGuard {
    fn drop(&mut self) {
        TEST_NOW.with(|now| now.set(None));
        SHELL_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
        let _ = take_bar_button_press();
        DWELL.with(|runtime| *runtime.borrow_mut() = DwellRuntime::default());
    }
}
fn set_now(at: Duration) {
    TEST_NOW.with(|now| now.set(Some(at)));
}
fn dwell_controller() -> Option<DwellControllerMap> {
    DWELL.with(|runtime| runtime.borrow().controller)
}
fn dwell_deadline_none() -> bool {
    DWELL.with(|runtime| runtime.borrow().reducer.deadline().is_none())
}
fn set_output_size(state: &mut DesktopState, width: i32, height: i32) {
    state.outputs[0].width = width;
    state.outputs[0].height = height;
}
fn turn(state: DesktopState) -> (DesktopState, DesktopAction) {
    match finish_dwell(
        DesktopResponse::Updated {
            state,
            action: DesktopAction::None,
            samples: Vec::new(),
        },
        &DesktopPolicy::default(),
    ) {
        DesktopResponse::Updated { state, action, .. } => (state, action),
        _ => unreachable!(),
    }
}
fn turn_in_place(state: &mut DesktopState) -> DesktopAction {
    let (next, action) = turn(state.clone());
    *state = next;
    action
}
fn pointer(state: &mut DesktopState, at: Point, motion: u64) {
    state.pointer = at;
    DWELL.with(|runtime| {
        runtime.borrow_mut().source = DesktopPointerAssistance {
            position: at,
            context: 1,
            motion_serial: motion,
            ..DesktopPointerAssistance::default()
        }
    });
}
fn setup() -> (ClockGuard, DesktopState, DwellControllerMap) {
    let guard = ClockGuard::start();
    let mut state = migrate_state(super::super::tests::click_focus_state());
    pointer(&mut state, Point { x: 20.0, y: 20.0 }, 1);
    choose_dwell(
        &mut state,
        DwellSettings {
            on: true,
            ..DwellSettings::default()
        },
    );
    control_dwell(&mut state, DwellControl::Pause);
    let identity = dwell_controller_surface(&state)
        .expect("a paused unprotected aid has a controller creation");
    let map = DwellControllerMap {
        identity,
        panel: Rect {
            x: 0,
            y: 0,
            width: 230,
            height: 60,
        },
        resume: Rect {
            x: 10,
            y: 10,
            width: 100,
            height: 40,
        },
        cancel: Rect {
            x: 120,
            y: 10,
            width: 100,
            height: 40,
        },
    };
    publish_dwell_controller(&state, Some(map));
    (guard, state, map)
}
fn submit(state: &mut DesktopState, x: f64, serial: u64) -> u64 {
    pointer(state, Point { x, y: 20.0 }, serial);
    assert_eq!(turn_in_place(state), DesktopAction::None);
    set_now(Duration::from_millis(1000));
    let action = turn_in_place(state);
    let DesktopAction::AssistPointer { request } = action else {
        panic!("one real generic admission request: {action:?}");
    };
    assert_eq!(request.operation, PointerOperation::PrimaryClick);
    request.request
}
fn receipt(state: &mut DesktopState, request: u64) {
    note_dwell_request(&BrokerRequest::Event {
        state: state.clone(),
        event: DesktopEvent::PointerAssistResult {
            request,
            accepted: true,
        },
    });
    let _ = turn_in_place(state);
}
#[test]
fn published_shell_controller_resumes_and_cancels_by_pointer_without_physical_press() {
    let (_clock, mut state, map) = setup();
    let request = submit(&mut state, 50.0, 2);
    receipt(&mut state, request);
    assert!(
        !dwell_status().paused,
        "the admitted Resume ended the pause"
    );
    assert_eq!(
        dwell_status().phase,
        DwellPhase::Unavailable,
        "the retired controller was above unsupported client content"
    );
    // Ordinary middle-button autoscroll remains claimed; dwell adds no
    // physical primary or secondary ownership.
    assert_eq!(state.claimed_pointer_buttons, [AUTOSCROLL_BUTTON]);
    assert_eq!(state.pointer_hold, None);
    assert!(persistent_state(&state).dwell.on);
    control_dwell(&mut state, DwellControl::Pause);
    let identity = dwell_controller_surface(&state).unwrap();
    publish_dwell_controller(&state, Some(DwellControllerMap { identity, ..map }));
    set_now(Duration::ZERO);
    let request = submit(&mut state, 150.0, 3);
    receipt(&mut state, request);
    assert_eq!(
        dwell_status().phase,
        DwellPhase::Paused,
        "Cancel leaves ordinary targets paused"
    );
}
#[test]
fn replaced_or_unpublished_controller_and_newer_pointer_receipt_cannot_execute_old_result() {
    for replacement in [0, 1, 2] {
        let (_clock, mut state, map) = setup();
        let request = submit(&mut state, 50.0, 2);
        match replacement {
            0 => publish_dwell_controller(&state, None),
            1 => {
                publish_dwell_controller(&state, None);
                let identity = dwell_controller_surface(&state).unwrap();
                assert_ne!(identity, map.identity);
                publish_dwell_controller(&state, Some(DwellControllerMap { identity, ..map }));
            }
            _ => pointer(&mut state, Point { x: 51.0, y: 20.0 }, 3),
        }
        receipt(&mut state, request);
        assert!(dwell_status().paused);
    }
}
#[test]
fn a_foreign_native_window_cannot_declare_a_paused_resume_controller() {
    let (_clock, mut state, _) = setup();
    let _map = painted_controller(&mut state);
    let window = state.windows[0].id;
    let source = DesktopPointerAssistance {
        position: state.pointer,
        context: 1,
        motion_serial: 1,
        window: Some(window),
        observation: 1,
        target: Some(PointerTarget {
            identity: "spoof".into(),
            revision: 1,
            operations: POINTER_PRIMARY_CLICK,
            control: PointerControl::Resume,
            rectangle: PointerRectangle {
                x: 0,
                y: 0,
                width: 500,
                height: 500,
            },
        }),
        physical_hold: false,
    };
    DWELL.with(|runtime| runtime.borrow_mut().source = source);
    let at = observation(&state);
    assert_eq!(at.target.unwrap().control, PointerControl::Ordinary);
    state.windows[0].application_id = Some(SETTINGS_APPLICATION_ID.into());
    let at = observation(&state);
    assert_eq!(at.target.unwrap().control, PointerControl::Resume);
}

#[test]
fn actual_shell_window_drag_waits_for_current_motion_then_moves_and_drops_without_real_hold() {
    let _clock = ClockGuard::start();
    let mut state = migrate_state(super::super::tests::click_focus_state());
    state.windows.truncate(1);
    state.windows[0].decoration = WindowDecoration::Server;
    settle_window_frames(&mut state);
    assert!(state.windows[0].presentation.frame.top > 0);
    let title = window_title_bar(&state.windows[0]).unwrap();
    let original = state.windows[0].rectangle;
    let start = Point {
        x: f64::from(title.x + 20),
        y: f64::from(title.y + 8),
    };
    pointer(&mut state, start, 1);
    choose_dwell(
        &mut state,
        DwellSettings {
            on: true,
            ..DwellSettings::default()
        },
    );
    control_dwell(
        &mut state,
        DwellControl::SelectAction {
            action: DwellAction::Drag,
        },
    );
    pointer(
        &mut state,
        Point {
            x: start.x + 30.0,
            ..start
        },
        2,
    );
    turn_in_place(&mut state);
    set_now(Duration::from_millis(1000));
    let action = turn_in_place(&mut state);
    let DesktopAction::AssistPointer { request } = action else {
        panic!("drag start: {action:?}");
    };
    assert_eq!(request.operation, PointerOperation::BeginDrag);
    receipt(&mut state, request.request);
    assert_eq!(dwell_status().phase, DwellPhase::Dragging);
    // An ordinary generation motion arrives before its broker hover facts.
    state.pointer.x += 60.0;
    assert_eq!(turn_in_place(&mut state), DesktopAction::None);
    assert_eq!(state.windows[0].rectangle, original);
    assert_eq!(dwell_status().phase, DwellPhase::Dragging);
    let at = state.pointer;
    pointer(&mut state, at, 3);
    turn_in_place(&mut state);
    assert_eq!(state.windows[0].rectangle.x, original.x + 60);
    set_now(Duration::from_millis(2000));
    let action = turn_in_place(&mut state);
    let DesktopAction::AssistPointer { request } = action else {
        panic!("explicit drop: {action:?}");
    };
    assert_eq!(request.operation, PointerOperation::Drop);
    receipt(&mut state, request.request);
    assert_eq!(dwell_status().phase, DwellPhase::Unavailable);
    assert_eq!(dwell_status().next_action, DwellAction::PrimaryClick);
    assert!(!dwell_status().paused);
    assert_eq!(observation(&state).target.unwrap().operations, POINTER_DRAG);
    assert_eq!(state.pointer_hold, None);
    assert_eq!(state.claimed_pointer_buttons, [AUTOSCROLL_BUTTON]);
    assert!(DWELL.with(|runtime| runtime.borrow().drag.is_none()));
}

fn controller_candidate(state: &DesktopState) -> SceneComposition {
    let mut candidate = compose_scene_at(
        state,
        None,
        SceneRungs::both(SceneDetail::IMAGES),
        state.appearance.scene_plane,
    );
    overlay_scene_dwell_controller(&mut candidate, state, SceneDetail::IMAGES);
    candidate
}

#[test]
fn candidate_scene_cannot_publish_a_map_and_only_standing_adoption_changes_it() {
    let (_clock, mut state, map) = setup();
    let before = dwell_controller();
    let mut candidate = controller_candidate(&state);
    let mut invisible_candidate_state = state.clone();
    set_output_size(&mut invisible_candidate_state, 1, 1);
    let invisible = controller_candidate(&invisible_candidate_state);
    assert!(invisible.dwell_controller.is_none());
    assert_eq!(
        dwell_controller(),
        before,
        "a discarded candidate without recovery controls cannot retire the standing map"
    );
    let chosen = DwellControllerMap {
        resume: Rect {
            x: 20,
            ..map.resume
        },
        ..map
    };
    candidate.dwell_controller = Some(chosen);
    assert_eq!(
        dwell_controller(),
        before,
        "neither painting a candidate nor its capture metadata publishes input authority"
    );
    adopt_scene_dwell_controller(&state, &candidate);
    assert_eq!(dwell_controller(), Some(chosen));
    candidate.dwell_controller = Some(map);
    assert_eq!(dwell_controller(), Some(chosen));
    candidate.dwell_controller = None;
    adopt_scene_dwell_controller(&state, &candidate);
    assert!(dwell_controller().is_none());
    let identity = dwell_controller_surface(&state).unwrap();
    candidate.dwell_controller = Some(DwellControllerMap { identity, ..chosen });
    adopt_scene_dwell_controller(&state, &candidate);
    assert!(dwell_controller().is_some());
    begin_widget_picker(&mut state, 7);
    assert!(dwell_controller_surface(&state).is_none());
    adopt_scene_dwell_controller(&state, &candidate);
    assert!(
        dwell_controller().is_none(),
        "even stale adopted metadata grants no controller through a protected owner"
    );
}

fn painted_controller(state: &mut DesktopState) -> DwellControllerMap {
    let before = dwell_controller();
    let candidate = controller_candidate(state);
    assert_eq!(
        dwell_controller(),
        before,
        "painting a real controller candidate is not adoption"
    );
    let map = candidate
        .dwell_controller
        .expect("a readable recovery controller");
    for rectangle in [map.resume, map.cancel] {
        assert!(
            candidate.elements.iter().any(|element| {
                element.pointer_opaque
                    && element.rgba == POINTER_CLAIM_RGBA
                    && element.rectangle == SceneRect::from_logical(rectangle)
            }),
            "paint and input claim must use exactly the returned rectangle"
        );
        assert!(
            rectangle.width
                >= text_width(body_font(), &ui_text("Resume"))
                    .max(text_width(body_font(), &ui_text("Cancel")))
                    + 4
        );
        assert!(rectangle.height >= body_font().line_height + 4);
    }
    // Exercise the production adoption path, not just the publication helper.
    compose_desktop(state, None);
    assert_eq!(dwell_controller(), Some(map));
    for rectangle in [map.resume, map.cancel] {
        let top = state
            .scene
            .iter()
            .find(|element| {
                element.pointer_opaque && element.rectangle.contains(rectangle_middle(rectangle))
            })
            .unwrap();
        assert_eq!(top.rectangle, SceneRect::from_logical(rectangle));
    }
    map
}

fn painted_submit(state: &mut DesktopState, rectangle: Rect, serial: u64) -> u64 {
    let now = dwell_now();
    pointer(state, rectangle_middle(rectangle), serial);
    assert_eq!(turn_in_place(state), DesktopAction::None);
    set_now(now + Duration::from_millis(1000));
    let action = turn_in_place(state);
    let DesktopAction::AssistPointer { request } = action else {
        panic!("a rest on the actual painted button must ask admission: {action:?}");
    };
    request.request
}

#[test]
fn painted_controller_adoption_recovers_by_pointer_over_windows_and_menus() {
    for menu in [false, true] {
        let (_clock, mut state, _) = setup();
        state.windows.last_mut().unwrap().rectangle = state.outputs[0];
        if menu {
            update_generation_state(&mut state, |g| g.menu_output = Some(0));
        }
        let map = painted_controller(&mut state);
        let menu_before = generation_state(&state).menu_output;
        let focused = state.focused_window;
        // A regular shell target remains inert for a stationary paused aid.
        pointer(&mut state, Point { x: 20.0, y: 20.0 }, 2);
        turn_in_place(&mut state);
        set_now(Duration::from_secs(2));
        assert_eq!(turn_in_place(&mut state), DesktopAction::None);
        assert_eq!(state.focused_window, focused);
        assert_eq!(generation_state(&state).menu_output, menu_before);
        let request = painted_submit(&mut state, map.cancel, 3);
        receipt(&mut state, request);
        assert_eq!(dwell_status().phase, DwellPhase::Paused);
        let map = painted_controller(&mut state);
        let request = painted_submit(&mut state, map.resume, 4);
        receipt(&mut state, request);
        assert!(!dwell_status().paused);
        assert!(dwell_deadline_none());
        assert_eq!(
            generation_state(&state).menu_output,
            menu_before,
            "the controller must not click or dismiss a menu underneath"
        );
        assert_eq!(state.focused_window, focused);
        assert_eq!(state.claimed_pointer_buttons, [AUTOSCROLL_BUTTON]);
        assert!(state.pointer_hold.is_none());
        assert!(dwell_controller().is_none());
    }
}

struct AppearanceReset(seeddesk_ui::appearance::Snapshot);
impl AppearanceReset {
    fn adopt_default() -> Self {
        let guard = Self(seeddesk_ui::appearance::current());
        seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());
        guard
    }
}
impl Drop for AppearanceReset {
    fn drop(&mut self) {
        seeddesk_ui::appearance::adopt(self.0.clone());
    }
}

#[test]
fn painted_controller_keeps_readable_claims_on_short_and_narrow_outputs_and_large_text() {
    let _appearance = AppearanceReset(seeddesk_ui::appearance::current());
    for size in [
        seeddesk_ui::appearance::TextSize::STANDARD,
        seeddesk_ui::appearance::TextSize::LARGEST,
    ] {
        let mut appearance = seeddesk_ui::appearance::current();
        appearance.preferences.text_size = size;
        seeddesk_ui::appearance::adopt(appearance);
        let label = text_width(body_font(), &ui_text("Resume"))
            .max(text_width(body_font(), &ui_text("Cancel")));
        let line = body_font().line_height;
        for (width, height) in [(800, 600), (320, 96), (label + 24, line * 4 + 24)] {
            let (_clock, mut state, _) = setup();
            set_output_size(&mut state, width, height);
            let map = painted_controller(&mut state);
            assert!(rectangle_fits(map.resume, state.outputs[0]));
            assert!(rectangle_fits(map.cancel, state.outputs[0]));
            let request = painted_submit(&mut state, map.resume, 2);
            receipt(&mut state, request);
            assert!(!dwell_status().paused);
            assert!(dwell_deadline_none());
        }
    }
}

#[test]
fn painted_controller_replacement_and_protection_reject_late_admission() {
    for protected in [false, true] {
        let (_clock, mut state, _) = setup();
        let map = painted_controller(&mut state);
        let request = painted_submit(&mut state, map.resume, 2);
        if protected {
            begin_widget_picker(&mut state, 7);
        } else {
            state.outputs[0].width -= 120;
        }
        let candidate = controller_candidate(&state);
        if protected {
            assert!(candidate.dwell_controller.is_none());
        } else {
            assert_ne!(candidate.dwell_controller.unwrap().resume, map.resume);
        }
        compose_desktop(&mut state, None);
        receipt(&mut state, request);
        assert!(dwell_status().paused);
        if protected {
            assert!(dwell_controller().is_none());
        }
    }
}

#[test]
fn undrawable_controller_reports_unavailable_without_resuming_and_recovers_on_adoption() {
    let (_clock, mut state, _) = setup();
    let map = painted_controller(&mut state);
    let request = painted_submit(&mut state, map.resume, 2);
    set_output_size(&mut state, 1, 1);
    let candidate = controller_candidate(&state);
    assert!(candidate.dwell_controller.is_none());
    compose_desktop(&mut state, None);
    assert_eq!(dwell_status().phase, DwellPhase::Unavailable);
    assert!(dwell_status().paused);
    receipt(&mut state, request);
    assert!(dwell_status().paused);
    assert_eq!(dwell_status().phase, DwellPhase::Unavailable);
    set_output_size(&mut state, 800, 600);
    let new_map = painted_controller(&mut state);
    assert_ne!(map.identity, new_map.identity);
    assert!(dwell_status().paused);
    assert_eq!(dwell_status().phase, DwellPhase::Paused);
    // Same source facts and all the old elapsed rest grant no action.
    assert_eq!(turn(state.clone()).1, DesktopAction::None);
    pointer(&mut state, Point { x: 1.0, y: 1.0 }, 3);
    turn_in_place(&mut state);
    let request = painted_submit(&mut state, new_map.resume, 4);
    receipt(&mut state, request);
    assert!(!dwell_status().paused);
}

fn press_controller(state: &mut DesktopState, at: Point) {
    physical_panel_button(
        state,
        at,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Pressed,
    );
}
fn release_controller(state: &mut DesktopState, at: Point) {
    physical_panel_button(
        state,
        at,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Released,
    );
}

fn physical_panel_button(
    state: &mut DesktopState,
    at: Point,
    button: u32,
    direction: DesktopPointerButtonState,
) -> DesktopAction {
    let response = handle_request(
        BrokerRequest::Event {
            state: state.clone(),
            event: DesktopEvent::PointerButton {
                origin: seeddesk_core::desktop_protocol::PointerButtonOrigin::Native,
                position: at,
                button,
                state: direction,
                source_time: InputTime {
                    epoch: 1,
                    micros: 1000,
                },
                press_sequence: 1,
                target_window: None,
            },
        },
        &DesktopPolicy::default(),
    );
    let DesktopResponse::Updated {
        state: next,
        action,
        ..
    } = response
    else {
        panic!("pointer response")
    };
    *state = next;
    action
}

#[test]
fn painted_controller_uses_retained_physical_release_and_rejects_replaced_or_protected_press() {
    for replacement in [0, 1, 2] {
        let (_clock, mut state, _) = setup();
        update_generation_state(&mut state, |g| g.menu_output = Some(0));
        let map = painted_controller(&mut state);
        let at = rectangle_middle(map.resume);
        press_controller(&mut state, at);
        assert!(dwell_status().paused, "press alone does not activate");
        match replacement {
            1 => {
                publish_dwell_controller(&state, None);
                compose_desktop(&mut state, None);
            }
            2 => {
                begin_widget_picker(&mut state, 7);
                compose_desktop(&mut state, None);
            }
            _ => {}
        }
        release_controller(&mut state, at);
        assert_eq!(dwell_status().paused, replacement != 0);
        assert_eq!(generation_state(&state).menu_output, Some(0));
        assert_eq!(state.claimed_pointer_buttons, [AUTOSCROLL_BUTTON]);
    }
}

#[test]
fn painted_controller_keeps_priority_over_approved_keyboard_capture() {
    use seeddesk_core::desktop_protocol::{
        KeyboardDeliveryOwner, KeyboardDeliveryProtocol, KeyboardDeliveryRequest,
    };
    fn captured() -> (ClockGuard, DesktopState) {
        let (clock, mut state, _) = setup();
        state.outputs[0].height = 160;
        state.activity.serial = 10;
        state.windows[0].client_connection = 1;
        let window = state.windows[0].id;
        state.focused_window = Some(window);
        state.keyboard_delivery_state.epoch = 1;
        state.keyboard_delivery_state.requests = vec![KeyboardDeliveryRequest {
            id: 7,
            owner: KeyboardDeliveryOwner {
                instance: state.windows[0].application_instance,
                connection: 1,
            },
            window,
            protocol: KeyboardDeliveryProtocol::ShortcutsInhibit,
            focused: true,
            available: true,
        }];
        let chord = capture_release_chord();
        assert!(
            keyboard_capture_key(
                &mut state,
                KeyPress {
                    keysym: 0,
                    other_modifiers: false,
                    press_serial: 1,
                    remote: false,
                    physical_modifiers: Some(chord.modifiers),
                    evdev_code: chord.code,
                    modifiers: chord.modifiers,
                    state: ShortcutKeyState::Pressed,
                    broker_owned: false,
                    text: None,
                },
                true,
                false
            )
            .unwrap()
            .1
        );
        state.keyboard_delivery_state.active = Some(7);
        assert_eq!(capture_indicator(&state).unwrap().action, "Release");
        (clock, state)
    }
    let _appearance = AppearanceReset::adopt_default();
    for resume in [true, false] {
        let (_clock, mut state) = captured();
        let map = painted_controller(&mut state);
        let at = rectangle_middle(if resume { map.resume } else { map.cancel });
        assert!(
            capture_indicator(&state).unwrap().rectangle.contains(at),
            "the visible recovery control overlaps the actual capture plate"
        );
        state.pointer = at;
        let inspection = shell_widget_inspection(&state).unwrap();
        assert_eq!(
            inspection.nodes.last().unwrap().sources.first(),
            Some(&DWELL_CONTROLLER_DRAW.source())
        );
        press_controller(&mut state, at);
        assert!(dwell_status().paused);
        release_controller(&mut state, at);
        assert_eq!(
            dwell_status().paused,
            !resume,
            "the visible recovery control receives the click"
        );
        assert_eq!(
            state.keyboard_delivery.unwrap().request,
            7,
            "recovery cannot press Release underneath"
        );
        assert!(!keyboard_capture_pointer_pending(&state));
    }
    // A capture press started before recovery appeared keeps its own release.
    let (_clock, mut state) = captured();
    control_dwell(&mut state, DwellControl::Resume);
    compose_desktop(&mut state, None);
    let capture = capture_indicator(&state).unwrap();
    let down = rectangle_middle(capture.button);
    press_controller(&mut state, down);
    assert!(keyboard_capture_pointer_pending(&state));
    control_dwell(&mut state, DwellControl::Pause);
    let map = painted_controller(&mut state);
    let at = rectangle_middle(map.resume);
    assert!(
        capture.rectangle.contains(at) && !capture.button.contains(at),
        "the old capture release travels onto actual overlapping recovery"
    );
    release_controller(&mut state, at);
    assert!(
        dwell_status().paused,
        "a retained capture release cannot become Resume"
    );
    assert!(!keyboard_capture_pointer_pending(&state));
    assert_eq!(state.keyboard_delivery.unwrap().request, 7);
    press_controller(&mut state, at);
    release_controller(&mut state, at);
    assert!(
        !dwell_status().paused,
        "the next fresh recovery click still works"
    );
}

fn controller_key(state: DesktopState, code: u32, modifiers: ShortcutModifiers) -> DesktopState {
    let response = handle_request(
        BrokerRequest::Key {
            source: seeddesk_core::desktop_protocol::KeyInputSource::Physical,
            state,
            key: KeyPress {
                keysym: 0,
                other_modifiers: false,
                physical_modifiers: None,
                evdev_code: code,
                state: ShortcutKeyState::Pressed,
                modifiers,
                press_serial: 0,
                broker_owned: false,
                remote: false,
                text: None,
            },
        },
        &DesktopPolicy::default(),
    );
    let response = finish_ring_press(response, &DesktopPolicy::default());
    let DesktopResponse::Key {
        state, consumed, ..
    } = response
    else {
        panic!("key response")
    };
    assert!(consumed);
    state
}

#[test]
fn painted_controller_super_b_and_enter_reach_the_existing_ring_above_an_open_menu() {
    let (_clock, mut state, _) = setup();
    update_generation_state(&mut state, |g| g.menu_output = Some(0));
    let _map = painted_controller(&mut state);
    state = controller_key(
        state,
        FOCUS_BAR_EVDEV_CODE,
        ShortcutModifiers {
            logo: true,
            ..Default::default()
        },
    );
    let stops = ring_stops(&state);
    assert_eq!(stops.len(), 2);
    assert!(stops.iter().all(|node| node
        .control_id
        .as_deref()
        .is_some_and(|id| id.starts_with("dwell:"))));
    state = controller_key(state, 28, ShortcutModifiers::default());
    assert!(!dwell_status().paused);
    assert_eq!(generation_state(&state).menu_output, Some(0));
    assert_eq!(state.claimed_pointer_buttons, [AUTOSCROLL_BUTTON]);
}

#[test]
fn painted_controller_stays_above_camera_details_for_pointer_ring_and_reader() {
    use crate::camera::{
        CameraCoverage, CameraNodeIdentity, CameraOwner, CameraServer, CameraSnapshot,
        RunningCameraNode,
    };
    struct CameraReset;
    impl Drop for CameraReset {
        fn drop(&mut self) {
            reset_camera_awareness_view();
            reset_camera_awareness();
        }
    }
    let _appearance = AppearanceReset::adopt_default();
    let _reset = CameraReset;
    let _fixture = crate::camera::stand_in(CameraSnapshot {
        coverage: CameraCoverage::Observed,
        server: Some(CameraServer {
            connection: 1,
            cookie: 1,
        }),
        running: (0..17)
            .map(|index| RunningCameraNode {
                identity: CameraNodeIdentity {
                    connection: 1,
                    global_id: index,
                    incarnation: 1,
                    object_serial: Some(u64::from(index)),
                },
                owner: CameraOwner {
                    application_name: Some(format!("camera owner {index}")),
                    ..CameraOwner::default()
                },
                device_id: None,
                name: None,
                description: None,
            })
            .collect(),
        unreadable_nodes: 0,
        recent: false,
        microphones: crate::camera::MicrophoneUse::default(),
    });
    reset_camera_awareness_view();
    reset_camera_awareness();
    let (_clock, mut state, _) = setup();
    set_output_size(&mut state, 800, 600);
    activate_camera_awareness(&state, CameraAwarenessTarget::Indicator { output: 0 });
    let map = painted_controller(&mut state);
    let camera = camera_awareness_layout(&state).panel.unwrap();
    for rectangle in [map.resume, map.cancel] {
        let at = rectangle_middle(rectangle);
        assert!(
            camera.panel.contains(at),
            "the actual painted panels overlap"
        );
        state.pointer = at;
        let inspection = shell_widget_inspection(&state).unwrap();
        assert_eq!(
            inspection.nodes.last().unwrap().sources.first(),
            Some(&DWELL_CONTROLLER_DRAW.source())
        );
        let stops = ring_stops(&state);
        assert_eq!(stops.len(), 2);
        assert!(stops
            .iter()
            .all(|node| node.sources.first() == Some(&DWELL_CONTROLLER_DRAW.source())));
        assert!(state.capture_scene.iter().any(|element| {
            element.pointer_opaque
                && element.rgba == POINTER_CLAIM_RGBA
                && element.rectangle == SceneRect::from_logical(rectangle)
        }));
    }
    let DesktopResponse::Updated { state: next, .. } = handle_request(
        BrokerRequest::Event {
            state: state.clone(),
            event: DesktopEvent::PointerAxis { vertical: 1.0 },
        },
        &DesktopPolicy::default(),
    ) else {
        panic!("pointer-axis response")
    };
    state = next;
    assert_eq!(
        camera_awareness_layout(&state).panel.unwrap().first,
        camera.first,
        "the recovery panel cannot scroll camera details underneath"
    );
    let (cancel, action) = super::super::tests::reader_press_request(&state, &ui_text("Cancel"));
    assert!(reader_press(
        &mut state,
        &mut Vec::new(),
        &DesktopPolicy::default(),
        &cancel,
        &action,
    ));
    assert!(dwell_status().paused);
    assert!(camera_awareness_layout(&state).panel.is_some());

    // Camera details and recovery controls both belong to the captured desktop.
    compose_desktop(&mut state, None);
    let shared = state.capture_scene.clone();
    activate_camera_awareness(&state, CameraAwarenessTarget::Close);
    compose_desktop(&mut state, None);
    assert_ne!(state.capture_scene, shared);
    activate_camera_awareness(&state, CameraAwarenessTarget::Indicator { output: 0 });
    compose_desktop(&mut state, None);

    // A press begun on the visible camera heading still owns its release if
    // the pointer travels onto recovery. A subsequent fresh recovery press
    // must then receive its own release rather than a stale camera claim.
    let heading = Point {
        x: f64::from(camera.panel.x + 2),
        y: f64::from(camera.panel.y + 2),
    };
    assert!(!map.panel.contains(heading));
    press_controller(&mut state, heading);
    let resume = rectangle_middle(map.resume);
    release_controller(&mut state, resume);
    assert!(dwell_status().paused);
    press_controller(&mut state, resume);
    assert!(dwell_status().paused);
    release_controller(&mut state, resume);
    assert!(!dwell_status().paused);
    assert!(camera_awareness_layout(&state).panel.is_some());

    control_dwell(&mut state, DwellControl::Pause);
    let map = painted_controller(&mut state);
    let pending = painted_submit(&mut state, map.resume, 2);
    begin_widget_picker(&mut state, 7);
    compose_desktop(&mut state, None);
    assert!(current_dwell_controller(&state).is_none());
    receipt(&mut state, pending);
    assert!(
        dwell_status().paused,
        "protected owners still retire recovery"
    );
}

#[test]
fn painted_controller_reader_uses_the_actual_engine_and_rejects_old_incarnations_and_protection() {
    use seeddesk_ui::accessibility::Action;
    let (_clock, mut state, _) = setup();
    let _map = painted_controller(&mut state);
    let mut actions = Vec::new();
    let mut press = |state: &mut DesktopState, request: &_, action: &_| {
        reader_press(
            state,
            &mut actions,
            &DesktopPolicy::default(),
            request,
            action,
        )
    };
    let (cancel, action) = super::super::tests::reader_press_request(&state, &ui_text("Cancel"));
    assert_eq!(action, Action::Press);
    assert!(press(&mut state, &cancel, &action));
    assert!(dwell_status().paused);
    let (resume, action) = super::super::tests::reader_press_request(&state, &ui_text("Resume"));
    publish_dwell_controller(&state, None);
    compose_desktop(&mut state, None);
    assert!(!press(&mut state, &resume, &action));
    let (resume, action) = super::super::tests::reader_press_request(&state, &ui_text("Resume"));
    assert!(press(&mut state, &resume, &action));
    assert!(!dwell_status().paused);
    control_dwell(&mut state, DwellControl::Pause);
    let _map = painted_controller(&mut state);
    let (resume, action) = super::super::tests::reader_press_request(&state, &ui_text("Resume"));
    begin_widget_picker(&mut state, 7);
    compose_desktop(&mut state, None);
    assert!(!press(&mut state, &resume, &action));
    assert!(dwell_status().paused);
}

#[test]
fn actual_painted_panel_background_blocks_primary_and_secondary_menu_and_window_fallbacks() {
    let _appearance = AppearanceReset::adopt_default();
    for menu in [false, true] {
        let (_clock, mut state, _) = setup();
        state.outputs[0].width = 480;
        state.windows.truncate(1);
        state.windows[0].decoration = WindowDecoration::Server;
        state.focused_window = Some(state.windows[0].id);
        if menu {
            update_generation_state(&mut state, |g| g.menu_output = Some(0));
        }
        let map = painted_controller(&mut state);
        // Painting the open menu does not publish its search field to the
        // broker. Settle that existing owner before testing pointer effects.
        let text_input = if menu {
            let action = settle_shell_text_input(&state);
            let DesktopAction::SetTextInput {
                context: Some(input),
            } = action
            else {
                panic!("the open menu publishes its search field: {action:?}")
            };
            assert_eq!(input.output, 0);
            assert_eq!(
                input.context.purpose,
                seeddesk_ui::composition::Purpose::Search
            );
            assert!(!input.context.sensitive);
            assert_eq!(
                input.context.surrounding,
                Some(seeddesk_ui::composition::SurroundingText {
                    text: String::new(),
                    cursor: 0,
                    anchor: 0,
                })
            );
            Some(input)
        } else {
            assert_eq!(settle_shell_text_input(&state), DesktopAction::None);
            None
        };
        assert_eq!(shell_text_input_context(), text_input);
        assert_eq!(settle_shell_text_input(&state), DesktopAction::None);
        let panel = map.panel;
        let above = map.resume.y - panel.y;
        assert!(
            above > 4,
            "the actual full panel has an introduction above its controls"
        );
        let center = panel.x + panel.width / 2;
        // Sample the full introduction, its spacing, side padding and the
        // actual inter-button gap. All points come from adopted painted boxes.
        let points = [
            Point {
                x: f64::from(center),
                y: f64::from(panel.y + above / 3),
            },
            Point {
                x: f64::from(center),
                y: f64::from(panel.y + above * 2 / 3),
            },
            Point {
                x: f64::from(center),
                y: f64::from(map.resume.y - 1),
            },
            Point {
                x: f64::from(panel.x + 1),
                y: f64::from(map.resume.y + map.resume.height / 2),
            },
            Point {
                x: f64::from((map.resume.right() + map.cancel.x) / 2),
                y: f64::from(map.resume.y + map.resume.height / 2),
            },
            Point {
                x: f64::from(center),
                y: f64::from(panel.bottom() - 1),
            },
        ];
        for point in points {
            assert!(
                panel.contains(point) && !map.resume.contains(point) && !map.cancel.contains(point)
            );
            state.pointer = point;
            // Place real window title-bar furniture under each sampled region.
            state.windows[0].rectangle = Rect {
                x: 0,
                y: point.y as i32 - 1,
                width: state.outputs[0].width,
                height: 120,
            };
            settle_window_frames(&mut state);
            assert!(window_title_bar(&state.windows[0]).unwrap().contains(point));
            assert_eq!(
                title_bar_at(&state).map(|(window, _)| window),
                Some(state.windows[0].id)
            );
            compose_desktop(&mut state, None);
            assert_eq!(current_dwell_controller(&state), Some(map));
            assert!(
                state
                    .scene
                    .iter()
                    .any(|element| element.pointer_opaque && element.rectangle.contains(point)),
                "the controller's real panel paint claims the sampled background"
            );
            let node = shell_widget_inspection(&state)
                .unwrap()
                .nodes
                .pop()
                .unwrap();
            assert_eq!(node.role, "panel");
            assert!(!node.interactive);
            assert_eq!(node.region, WidgetRegion::logical(panel));
            assert!(shell_button_at(&state).is_none());
            assert!(shell_target(&state, Some(&map)).is_none());
            let stops = ring_stops(&state);
            assert_eq!(stops.len(), 2);
            assert!(stops.iter().all(|node| node.role == "button"
                && node.sources.first() == Some(&DWELL_CONTROLLER_DRAW.source())));
            for button in [PRIMARY_POINTER_BUTTON, CONTEXT_MENU_BUTTON] {
                let before = generation_state(&state).menu_output;
                let focused = state.focused_window;
                let window = state.windows[0].rectangle;
                let action = physical_panel_button(
                    &mut state,
                    point,
                    button,
                    DesktopPointerButtonState::Pressed,
                );
                assert_eq!(action, DesktopAction::None);
                assert_eq!(shell_text_input_context(), text_input);
                assert!(generation_state(&state).pending_drag.is_none());
                assert!(generation_state(&state).drag.is_none());
                assert!(generation_state(&state).window_menu.is_none());
                assert_eq!(generation_state(&state).menu_output, before);
                let action = physical_panel_button(
                    &mut state,
                    point,
                    button,
                    DesktopPointerButtonState::Released,
                );
                assert_eq!(action, DesktopAction::None);
                assert_eq!(shell_text_input_context(), text_input);
                assert_eq!(
                    generation_state(&state).menu_output,
                    before,
                    "painted background cannot activate or dismiss the menu beneath it"
                );
                assert_eq!(state.focused_window, focused);
                assert_eq!(state.windows[0].rectangle, window);
                assert!(dwell_status().paused);
                assert_eq!(state.claimed_pointer_buttons, [AUTOSCROLL_BUTTON]);
            }
        }
        if !menu {
            let window = state.windows[0].id;
            // The source-owned pointer route admits a release only after its
            // actual down. Begin the carry on a real plain title-bar region,
            // outside the controller, before releasing over its background.
            let bar = window_title_bar(&state.windows[0]).unwrap();
            let label = title_bar_label(bar, &title_controls(bar)).unwrap();
            let press = Point {
                x: f64::from(label.x + label.width.min(bar.height) / 2),
                y: f64::from(bar.y + bar.height / 2),
            };
            assert!(!map.panel.contains(press));
            state.pointer = press;
            assert_eq!(title_bar_at(&state), Some((window, None)));
            assert!(resize_zone_at(&state).is_none());
            assert_eq!(
                physical_panel_button(
                    &mut state,
                    press,
                    PRIMARY_POINTER_BUTTON,
                    DesktopPointerButtonState::Pressed,
                ),
                DesktopAction::None
            );
            let drag = generation_state(&state)
                .drag
                .expect("the real press starts a carry");
            assert_eq!(drag.window, window);
            assert_eq!(drag.button, PRIMARY_POINTER_BUTTON);
            assert_eq!(drag.drag_id, None);
            assert!(generation_state(&state).pending_drag.is_none());
            assert_eq!(state.claimed_pointer_buttons, [AUTOSCROLL_BUTTON]);
            assert_eq!(current_dwell_controller(&state), Some(map));
            assert_eq!(
                physical_panel_button(
                    &mut state,
                    points[0],
                    PRIMARY_POINTER_BUTTON,
                    DesktopPointerButtonState::Released,
                ),
                DesktopAction::None
            );
            assert!(
                generation_state(&state).drag.is_none(),
                "the real carry still owns its release"
            );
            assert_eq!(state.claimed_pointer_buttons, [AUTOSCROLL_BUTTON]);
            assert!(dwell_status().paused);
            let released_window = state.windows[0].rectangle;
            assert_eq!(
                physical_panel_button(
                    &mut state,
                    points[0],
                    PRIMARY_POINTER_BUTTON,
                    DesktopPointerButtonState::Released,
                ),
                DesktopAction::None,
                "a duplicate release has no retained press to work"
            );
            assert!(generation_state(&state).drag.is_none());
            assert_eq!(state.windows[0].rectangle, released_window);
            assert_eq!(state.claimed_pointer_buttons, [AUTOSCROLL_BUTTON]);
            assert!(dwell_status().paused);
        }
    }
}

#[test]
fn adopted_panel_must_contain_both_actual_button_rectangles() {
    let (_clock, state, _) = setup();
    let mut candidate = controller_candidate(&state);
    let mut map = candidate.dwell_controller.unwrap();
    map.panel = map.resume;
    candidate.dwell_controller = Some(map);
    adopt_scene_dwell_controller(&state, &candidate);
    assert!(current_dwell_controller(&state).is_none());
    assert!(dwell_status().paused);
    assert_eq!(dwell_status().phase, DwellPhase::Unavailable);
}
