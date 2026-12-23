/// The two screens of a side-by-side desktop, the left one 1920x1080 and
/// the right one 1280x1024, so a capture naming the wrong screen cannot
/// pass for the right one.
fn two_screens() -> Vec<Rect> {
    vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1280, 1024)]
}

/// An empty desktop of exactly these screens, with the pointer where the
/// test put it.
pub(crate) fn screen_state(pointer: Point, outputs: &[Rect]) -> DesktopState {
    ProtocolDesktopState {
        schema: DESKTOP_STATE_SCHEMA,
        display_change: DisplayChange::Idle,
        revision: 1,
        repository_catalog_id: String::new(),
        pointer,
        pointer_cursor: PointerCursor::Default,
        active_drag: None,
        displays: displays_for(outputs),
        disabled_displays: Vec::new(),
        outputs: outputs.to_vec(),
        windows: Vec::new(),
        inlays: Vec::new(),
        layer_surfaces: Vec::new(),
        focused_layer_surface: None,
        desktop_tools: Default::default(),
        open_path_links: Vec::new(),
        captures: Vec::new(),
        clipboard_history: Vec::new(),
        service_sockets: Vec::new(),
        application_session_control: Default::default(),
        focused_window: None,
        target_geometry: Default::default(),
        theme_access: None,
        keyboard_hold: None,
        claimed_pointer_buttons: Vec::new(),
        claimed_swipe_fingers: Vec::new(),
        pointer_hold: None,
        pointer_borrowed: false,
        input_access: Default::default(),
        input_routing: Default::default(),
        keyboard_delivery: None,
        keyboard_delivery_state: Default::default(),
        appearance: seeddesk_core::desktop_protocol::DesktopAppearance::default(),
        scene: Vec::new(),
        scene_rasters: Vec::new(),
        scene_id: scene_identity(&[]),
        scene_splice: None,
        scene_raster_splice: None,
        capture_scene: Vec::new(),
        capture_scene_rasters: Vec::new(),
        capture_scene_id: scene_identity(&[]),
        capture_scene_splice: None,
        capture_scene_raster_splice: None,
        capture_scene_plane: ScenePlane::Chrome,
        background: Vec::new(),
        background_rasters: Vec::new(),
        background_id: scene_identity(&[]),
        background_splice: None,
        background_raster_splice: None,
        activity: Default::default(),
        keyboard: Default::default(),
        power: Default::default(),
        idle_inhibitors: Vec::new(),
        remote_input: Vec::new(),
        generation_state: serde_json::Value::Null,
        prepared_executables: Vec::new(),
        background_work_unavailable: None,
        persistent_state: no_automatic_lock_preference(),
        wake_after_micros: None,
    }
    .into()
}

fn key_event(state: DesktopState, key: KeyPress) -> (DesktopState, DesktopAction, bool) {
    let state = physical_key_state(state, key.modifiers);
    let routing = state.input_routing;
    let response = handle_request(
        BrokerRequest::Key {
            state,
            key,
            source: KeyInputSource::Physical,
        },
        &desktop_policy(),
    );
    let (state, action, consumed) = expect_key(response);
    assert_eq!(
        state.input_routing, routing,
        "a physical-key answer preserves the broker's current routing facts"
    );
    let action = apply_test_text_input(&state, action);
    (state, action, consumed)
}

/// Capture migration baselines after this step; delayed-key snapshots bypass this fixture.
fn physical_key_state(mut state: DesktopState, modifiers: ShortcutModifiers) -> DesktopState {
    state.input_routing.modifiers = modifiers;
    state.input_routing.level_three = state.keyboard.other_modifiers;
    state
}

fn press_key(
    state: DesktopState,
    modifiers: ShortcutModifiers,
    evdev_code: u32,
) -> (DesktopState, DesktopAction, bool) {
    key_event(state, key_press(evdev_code).mods(modifiers))
}

/// Holds Super down, the way the broker reports it: the modifier the press
/// itself puts on is already there when the desktop is asked about it.
fn press_super(state: DesktopState) -> (DesktopState, DesktopAction, bool) {
    press_key(state, MOD_SUPER, LEFT_SUPER_EVDEV_CODE)
}

/// Lets Super go again, with the modifier already gone with it.
fn release_super(state: DesktopState) -> (DesktopState, DesktopAction, bool) {
    key_event(state, key_press(LEFT_SUPER_EVDEV_CODE).released())
}

/// Presses and releases Super with nothing in between, which is the whole
/// gesture that works the menu.
fn tap_super(state: DesktopState) -> DesktopState {
    let (state, action, consumed) = press_super(state);
    assert_eq!(action, DesktopAction::None, "holding Super does nothing");
    assert!(!consumed, "Super itself is never taken from a client");
    let (state, action, consumed) = release_super(state);
    assert_eq!(action, DesktopAction::None, "the menu key launches nothing");
    assert!(!consumed, "Super itself is never taken from a client");
    state
}

fn print_key(pointer: Point, outputs: &[Rect], modifiers: ShortcutModifiers) -> DesktopAction {
    let _drafts = no_abandoned_draft();
    press_key(screen_state(pointer, outputs), modifiers, PRINT_EVDEV_CODE).1
}

#[track_caller]
fn held_capture(action: &DesktopAction) -> (u64, Rect) {
    let [copy, save] = expect_batch_ref(action) else {
        panic!("a snip must fill the clipboard and start saving, not {action:?}");
    };
    let launch = expect_launch(save);
    assert_eq!(launch.application_id, PICTURE_SAVER_APPLICATION_ID);
    assert_eq!(launch.activation_source, LaunchActivationSource::Background);
    assert!(launch
        .parameters
        .get(PICTURE_NAME_PARAMETER)
        .is_some_and(|name| name.starts_with(RECORDING_FILE_PREFIX.as_bytes())));
    let (contents, _) = expect_set_clipboard(copy);
    assert!(validate_clipboard_contents(contents).is_ok());
    assert_eq!(contents.len(), 1);
    assert_eq!(contents[0].mime_types, vec![SCREEN_CAPTURE_MIME_TYPE]);
    let ClipboardSource::HeldDesktopRegion {
        frame,
        region,
        format,
    } = &contents[0].source
    else {
        panic!("a copied screen must crop the Print-time desktop frame");
    };
    assert_ne!(*frame, 0, "a held frame has a real identity");
    assert_eq!(*format, ClipboardImageFormat::Png);
    (*frame, *region)
}

fn captured_region(action: &DesktopAction) -> Rect {
    held_capture(action).1
}

fn snipping_state(pointer: Point, outputs: &[Rect]) -> DesktopState {
    let _drafts = no_abandoned_draft();
    let (state, action, consumed) =
        press_key(screen_state(pointer, outputs), MOD_NONE, PRINT_EVDEV_CODE);
    assert_eq!(
        action,
        DesktopAction::None,
        "opening the tool copies nothing"
    );
    assert!(consumed, "Print is the desktop's key");
    let snip = snip_state(&state).expect("Print opens the snipping tool");
    assert_eq!(snip.outputs, outputs, "Print freezes the whole layout");
    assert_eq!(
        state.appearance.held_desktop_frame,
        Some(HeldDesktopFrame {
            frame: snip.frame,
            presented: true,
        }),
        "Picture mode presents the desktop frame held at Print"
    );
    state
}

fn snip_key(state: DesktopState, evdev_code: u32) -> (DesktopState, DesktopAction) {
    let (state, action, consumed) = press_key(state, MOD_NONE, evdev_code);
    assert!(
        consumed,
        "the open snipping tool keeps every key from the client underneath it"
    );
    (state, action)
}

fn centre_of(box_rectangle: Rect) -> Point {
    center_of(box_rectangle)
}

fn pointer_event(state: DesktopState, event: DesktopEvent) -> (DesktopState, DesktopAction) {
    let (mut state, action) = send_answered_event(state, event);
    let action = apply_test_text_input(&state, action);
    let action = apply_test_tablet_discovery(&mut state, action);
    (state, action)
}

fn inspected_node(label: &str, rectangle: Rect) -> WidgetNode {
    widget_node(
        label,
        "button",
        true,
        rectangle,
        vec![WidgetSource::at(
            build_id(),
            "src/bin/native-app.rs",
            42,
            9,
            WidgetSourcePurpose::Draw,
        )],
    )
}

#[test]
fn a_depth_walked_to_before_the_window_answered_is_the_answers_to_take_back() {
    // Wait for the window's hierarchy reply before walking depth; early Up/Down hits the 2-level
    // placeholder replaced on arrival.
    let (state, action) = pointer_event(
        click_focus_state(),
        DesktopEvent::WidgetPickRequested { picker: 71 },
    );
    assert_eq!(
        action,
        DesktopAction::QueryWidget {
            picker: 71,
            query: 1,
            window: 1,
        }
    );
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .selected,
        1,
        "the two levels the generation owns stand until the window answers"
    );

    let (state, _, consumed) = press_key(state, MOD_NONE, UP_EVDEV_CODE);
    assert!(consumed, "the pick owns every key while it stands");
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .selected,
        0,
        "Up walks the opening guess like any other hierarchy"
    );

    let (state, action) = pointer_event(
        state,
        DesktopEvent::WidgetInspection {
            picker: 71,
            query: 1,
            window: 1,
            inspection: Some(answered_hierarchy()),
        },
    );
    assert_eq!(action, DesktopAction::None);
    let picker = owned_generation_state(&state).widget_picker.unwrap();
    assert_eq!(
        picker.inspection.nodes.len(),
        4,
        "the answer extends the two generation-owned levels"
    );
    assert_eq!(
        picker.selected, 3,
        "the answer selects its own deepest level, walk and all"
    );

    let (state, _, _) = press_key(state, MOD_NONE, DOWN_EVDEV_CODE);
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .selected,
        3,
        "Down at the leaf is a no-op, so it redraws nothing to wait for"
    );
}

/// The hierarchy the pointed window answers a pick with, under the two levels
/// the generation contributes itself.
fn answered_hierarchy() -> WidgetInspection {
    WidgetInspection {
        application_id: "first".to_owned(),
        build_id: "abc123".to_owned(),
        desktop_ancestors: 0,
        nodes: vec![
            inspected_node("Panel", rect(0, 0, 300, 300)),
            inspected_node("Green button", rect(4, 4, 80, 30)),
        ],
    }
}

#[test]
fn a_client_requested_widget_pick_queries_highlights_walks_and_swallow_confirms() {
    let (state, action) = pointer_event(
        click_focus_state(),
        DesktopEvent::WidgetPickRequested { picker: 71 },
    );
    assert_eq!(
        action,
        DesktopAction::QueryWidget {
            picker: 71,
            query: 1,
            window: 1,
        }
    );
    let picker = owned_generation_state(&state)
        .widget_picker
        .expect("the requested picker stands");
    assert_eq!(
        picker.selected, 1,
        "the window fallback is initially deepest"
    );
    assert!(state.outputs.iter().all(|output| {
        state.scene.iter().any(|element| {
            element.pointer_opaque
                && element
                    .rectangle
                    .contains(pt(f64::from(output.x) + 0.5, f64::from(output.y) + 0.5))
        })
    }));
    assert_eq!(state.appearance.cursor, widget_crosshair_cursor());
    assert!(
        state.appearance.scene_plane == ScenePlane::Inspection,
        "the picker must cover popups and client-drawn inlays while keeping hover"
    );

    let answer = WidgetInspection {
        application_id: "first".to_owned(),
        build_id: "abc123".to_owned(),
        desktop_ancestors: 0,
        nodes: vec![
            inspected_node("Panel", rect(0, 0, 300, 300)),
            inspected_node("Green button", rect(4, 4, 80, 30)),
        ],
    };
    let (state, action) = pointer_event(
        state,
        DesktopEvent::WidgetInspection {
            picker: 71,
            query: 1,
            window: 1,
            inspection: Some(answer),
        },
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .selected,
        3
    );

    let (state, action) = pointer_event(state, DesktopEvent::PointerAxis { vertical: -1.0 });
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .selected,
        2
    );
    let (state, action) = pointer_event(
        state,
        pointer_down_event(PRIMARY_POINTER_BUTTON, Point { x: 10.0, y: 10.0 }),
    );
    assert_eq!(action, DesktopAction::None, "the press stays claimed");
    assert!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .confirming
    );
    let (state, action) = pointer_event(
        state,
        pointer_up_event(PRIMARY_POINTER_BUTTON, Point { x: 10.0, y: 10.0 }),
    );
    let DesktopAction::CompleteWidgetPick {
        picker,
        selection: Some(selection),
    } = action
    else {
        panic!("the swallowed confirming press must return a widget selection");
    };
    assert_eq!(picker, 71);
    assert_eq!(selection.selected, 2);
    assert_eq!(selection.inspection.nodes[2].label, "Panel");
    assert!(owned_generation_state(&state).widget_picker.is_none());
    assert!(
        state.appearance.scene_plane == ScenePlane::Chrome,
        "finishing the modal tool restores ordinary popup and inlay ordering"
    );
}

#[test]
fn a_window_process_pick_tracks_the_topmost_window_and_returns_its_canonical_id() {
    let (state, action) = pointer_event(
        click_focus_state(),
        DesktopEvent::WindowProcessPickRequested {
            picker: 72,
            purpose: WindowPickPurpose::FindProcess,
        },
    );
    assert_eq!(
        action,
        DesktopAction::None,
        "a process pick never asks a client to identify itself"
    );
    let picker = owned_generation_state(&state)
        .widget_picker
        .expect("the requested picker stands");
    assert_eq!(picker.purpose, DesktopPickerPurpose::WindowProcess);
    assert_eq!(picker.window, Some(1));
    assert_eq!(picker.inspection.nodes.len(), 2);
    assert_eq!(picker.inspection.nodes[1].label, "Application window");

    // Window 2 stands later in the scene and overlaps window 1 here; the
    // unmapped window after it must never become selectable.
    let (state, action) = pointer_event(state, pointer_motion(150.0, 150.0));
    assert_eq!(action, DesktopAction::None);
    let picker = owned_generation_state(&state).widget_picker.unwrap();
    assert_eq!(picker.window, Some(2));
    assert_eq!(picker.inspection.application_id, "second");

    // Scrolling is hierarchy navigation for Point at..., but a window is
    // one indivisible target for this picker.
    let (state, action) = pointer_event(state, DesktopEvent::PointerAxis { vertical: -1.0 });
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .selected,
        1
    );

    // No intervening motion event: the confirming press's own
    // position must replace the overlapping second window with
    // the first one under this point.
    let (state, action) = pointer_event(
        state,
        pointer_down_event(PRIMARY_POINTER_BUTTON, pt(10.0, 10.0)),
    );
    assert_eq!(action, DesktopAction::None, "the press remains swallowed");
    let (state, action) = pointer_event(
        state,
        pointer_up_event(PRIMARY_POINTER_BUTTON, Point { x: 10.0, y: 10.0 }),
    );
    assert_eq!(
        action,
        DesktopAction::CompleteWindowProcessPick {
            picker: 72,
            window: Some(1),
        }
    );
    assert!(owned_generation_state(&state).widget_picker.is_none());
    assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
}

#[test]
fn a_window_process_pick_refuses_shell_art_and_can_be_cancelled_by_its_client() {
    let mut state = click_focus_state();
    state.pointer = Point { x: 700.0, y: 500.0 };
    let (state, action) = pointer_event(
        state,
        DesktopEvent::WindowProcessPickRequested {
            picker: 73,
            purpose: WindowPickPurpose::FindProcess,
        },
    );
    assert_eq!(action, DesktopAction::None);
    let picker = owned_generation_state(&state).widget_picker.unwrap();
    assert_eq!(picker.purpose, DesktopPickerPurpose::WindowProcess);
    assert_eq!(picker.window, None);
    assert_eq!(picker.inspection.nodes.last().unwrap().role, "background");

    let (state, action) = pointer_event(
        state,
        DesktopEvent::WindowProcessPickCancelled { picker: 73 },
    );
    assert_eq!(action, DesktopAction::None);
    assert!(owned_generation_state(&state).widget_picker.is_none());

    // A stale cancellation for the old process picker cannot dismiss a
    // different client's ordinary widget picker.
    let (state, _) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 74 });
    let (state, action) = pointer_event(
        state,
        DesktopEvent::WindowProcessPickCancelled { picker: 74 },
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .purpose,
        DesktopPickerPurpose::Widget
    );
}

#[test]
fn a_window_process_pick_treats_desktop_title_bar_chrome_as_its_window() {
    let state = framed_state();
    let bar = framed_bar(&state);
    let (state, _) = pointer_event(
        state,
        DesktopEvent::PointerMotion {
            position: centre_of(bar),
        },
    );
    let (state, action) = pointer_event(
        state,
        DesktopEvent::WindowProcessPickRequested {
            picker: 75,
            purpose: WindowPickPurpose::FindProcess,
        },
    );
    assert_eq!(action, DesktopAction::None);
    let picker = owned_generation_state(&state).widget_picker.unwrap();
    assert_eq!(picker.window, Some(1));
    assert_eq!(picker.inspection.nodes.len(), 2);
    assert_eq!(picker.inspection.nodes[1].role, "window");
}

/// Pointer caption reflects the caller (Task Manager process find, Mutator Take Over, or Point
/// at... widget walk); guards against Take Over showing Task Manager's text.
#[test]
fn each_window_pick_purpose_tells_the_person_what_clicking_does() {
    use seeddesk_locale::Language;

    let caption = |state: &DesktopState| {
        let picker = owned_generation_state(state)
            .widget_picker
            .expect("the requested picker stands");
        let label = picker.inspection.nodes[picker.selected].label.clone();
        (
            picker.purpose,
            picker.window,
            widget_picker_caption(&picker, &label, false),
        )
    };
    for (language, purposes) in [
        (
            Language::English,
            [
                (
                    WindowPickPurpose::FindProcess,
                    DesktopPickerPurpose::WindowProcess,
                    "Click this window to find its process · Esc cancels",
                ),
                (
                    WindowPickPurpose::AgentControl,
                    DesktopPickerPurpose::WindowControl,
                    "Click this window to let the chat control it · Esc cancels",
                ),
            ],
        ),
        (
            Language::German,
            [
                (
                    WindowPickPurpose::FindProcess,
                    DesktopPickerPurpose::WindowProcess,
                    "Fenster anklicken, um den Prozess zu finden · Esc bricht ab",
                ),
                (
                    WindowPickPurpose::AgentControl,
                    DesktopPickerPurpose::WindowControl,
                    "Fenster anklicken, damit der Chat es steuern kann · Esc bricht ab",
                ),
            ],
        ),
    ] {
        for (picker, (purpose, held, over_window)) in (80..).zip(purposes) {
            let mut state = click_focus_state();
            update_persistent_state(&mut state, |p| p.locale.language = language);
            refresh_locale(&state);
            let (state, action) = pointer_event(
                state,
                DesktopEvent::WindowProcessPickRequested { picker, purpose },
            );
            assert_eq!(action, DesktopAction::None);
            assert_eq!(caption(&state), (held, Some(1), over_window.to_owned()));

            // Over shell art there is no window to click yet; that hint is
            // the same whoever asked.
            let (state, _) = pointer_event(state, pointer_motion(700.0, 500.0));
            let (_, window, away) = caption(&state);
            assert_eq!(window, None);
            assert_eq!(
                away,
                ui_static("Point at a window · Esc cancels"),
                "{purpose:?} over shell art"
            );

            // Whoever asked, the pick ends the same way with the window.
            let (state, _) = pointer_event(state, pointer_motion(10.0, 10.0));
            let (state, _) = pointer_event(
                state,
                pointer_down_event(PRIMARY_POINTER_BUTTON, pt(10.0, 10.0)),
            );
            let (_, action) = pointer_event(
                state,
                pointer_up_event(PRIMARY_POINTER_BUTTON, Point { x: 10.0, y: 10.0 }),
            );
            assert_eq!(
                action,
                DesktopAction::CompleteWindowProcessPick {
                    picker,
                    window: Some(1),
                }
            );
        }
    }

    // Point at... names the widget under the pointer, not a window pick's
    // instruction.
    let mut state = click_focus_state();
    update_persistent_state(&mut state, |p| p.locale.language = Language::English);
    refresh_locale(&state);
    let (state, _) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 90 });
    let (purpose, _, shown) = caption(&state);
    assert_eq!(purpose, DesktopPickerPurpose::Widget);
    assert_eq!(shown, "Application window · 2 / 2 · wheel or ↑↓");
}

#[test]
fn a_right_press_leaves_the_widget_pick_the_way_escape_does() {
    let (state, _) = pointer_event(
        click_focus_state(),
        DesktopEvent::WidgetPickRequested { picker: 91 },
    );
    // With the confirming button already held: the hand that has gone down
    // on the wrong widget has to be able to leave without lifting first,
    // so the other button ends the pick even from inside a confirmation.
    let (state, action) = pointer_event(
        state,
        pointer_down_event(PRIMARY_POINTER_BUTTON, Point { x: 10.0, y: 10.0 }),
    );
    assert_eq!(action, DesktopAction::None);
    assert!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .confirming
    );

    let (mut state, action) = pointer_event(
        state,
        pointer_down_event(SECONDARY_POINTER_BUTTON, Point { x: 10.0, y: 10.0 }),
    );
    assert_eq!(
        action,
        DesktopAction::CompleteWidgetPick {
            picker: 91,
            selection: None,
        },
        "the right press ends the pick and points the client at nothing"
    );
    assert!(owned_generation_state(&state).widget_picker.is_none());
    assert_ne!(state.appearance.cursor, widget_crosshair_cursor());
    assert!(
        state.appearance.scene_plane == ScenePlane::Chrome,
        "cancelling the modal tool restores ordinary popup and inlay ordering"
    );

    // Both buttons still have a release to come, and each is the tail of a
    // click the pick has already answered. Neither may complete it again.
    for button in [SECONDARY_POINTER_BUTTON, PRIMARY_POINTER_BUTTON] {
        let (next, action) =
            pointer_event(state, pointer_up_event(button, Point { x: 10.0, y: 10.0 }));
        assert_eq!(action, DesktopAction::None);
        assert!(owned_generation_state(&next).widget_picker.is_none());
        state = next;
    }
}

#[test]
fn an_arbitrary_widget_region_leaves_exactly_its_disjoint_spans_unveiled() {
    let region = WidgetRegion {
        spans: vec![
            seeddesk_core::widget_inspection::WidgetSpan::logical(rect(1, 1, 2, 2)),
            seeddesk_core::widget_inspection::WidgetSpan::logical(rect(7, 6, 2, 3)),
        ],
    };
    let output = rect(0, 0, 10, 10);
    let veil = widget_veil_rectangles(&region, output).expect("a small region is exact");
    let veiled = |point| veil.iter().any(|rectangle| rectangle.contains(point));
    assert!(!veiled(Point { x: 1.5, y: 1.5 }));
    assert!(!veiled(Point { x: 8.0, y: 7.0 }));
    assert!(veiled(Point { x: 5.0, y: 5.0 }));
    assert!(veiled(Point { x: 0.5, y: 9.5 }));
}

#[test]
fn leaving_a_client_leaf_requeries_instead_of_sticking_to_its_parent_region() {
    let (state, _) = pointer_event(
        click_focus_state(),
        DesktopEvent::WidgetPickRequested { picker: 81 },
    );
    let answer = WidgetInspection {
        application_id: "first".to_owned(),
        build_id: "abc123".to_owned(),
        desktop_ancestors: 0,
        nodes: vec![
            inspected_node("Panel", rect(0, 0, 300, 300)),
            inspected_node("Small button", rect(4, 4, 40, 20)),
        ],
    };
    let (state, _) = pointer_event(
        state,
        DesktopEvent::WidgetInspection {
            picker: 81,
            query: 1,
            window: 1,
            inspection: Some(answer),
        },
    );
    let (state, action) = pointer_event(state, pointer_motion(90.0, 90.0));
    assert_eq!(
        action,
        DesktopAction::QueryWidget {
            picker: 81,
            query: 2,
            window: 1,
        }
    );
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .inspection
            .nodes
            .len(),
        2,
        "the current output/window fallback replaces the stale client leaf while the new answer is pending"
    );
}

fn client_answer(nodes: Vec<WidgetNode>) -> WidgetInspection {
    WidgetInspection {
        application_id: "first".to_owned(),
        build_id: "abc123".to_owned(),
        desktop_ancestors: 0,
        nodes,
    }
}

fn whole_window_panel() -> WidgetNode {
    inspected_node("Panel", rect(0, 0, 300, 300))
}

/// A client's deepest node at one point may be a container with children elsewhere, so motion
/// inside it must re-query while keeping the standing answer instead of falling back to the bare
/// window.
#[test]
fn motion_inside_a_client_leaf_asks_again_without_dropping_the_standing_answer() {
    let (state, _) = pointer_event(
        click_focus_state(),
        DesktopEvent::WidgetPickRequested { picker: 91 },
    );
    let (state, _) = pointer_event(
        state,
        DesktopEvent::WidgetInspection {
            picker: 91,
            query: 1,
            window: 1,
            inspection: Some(client_answer(vec![whole_window_panel()])),
        },
    );
    let standing = owned_generation_state(&state)
        .widget_picker
        .expect("the pick stands")
        .inspection;
    assert_eq!(standing.nodes.len(), 3);
    let (state, action) = pointer_event(state, pointer_motion(90.0, 90.0));
    assert_eq!(
        action,
        DesktopAction::QueryWidget {
            picker: 91,
            query: 2,
            window: 1,
        },
        "a point inside the answered container is still a point nobody has answered for"
    );
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .inspection,
        standing,
        "the answer that still covers the pointer stays up until the next one arrives"
    );
    let (state, _) = pointer_event(
        state,
        DesktopEvent::WidgetInspection {
            picker: 91,
            query: 2,
            window: 1,
            inspection: Some(client_answer(vec![
                whole_window_panel(),
                inspected_node("Deep button", rect(80, 80, 40, 20)),
            ])),
        },
    );
    let picker = owned_generation_state(&state).widget_picker.unwrap();
    assert_eq!(picker.inspection.nodes[3].label, "Deep button");
    assert_eq!(picker.selected, 3);
}

/// A window that answered nothing at all leaves a leaf covering the whole
/// window, and pinning the pick to it would make every point inside that
/// window unreachable until the pointer left it altogether.
#[test]
fn a_window_that_answered_nothing_is_asked_again_on_the_next_motion() {
    let (state, action) = pointer_event(
        click_focus_state(),
        DesktopEvent::WidgetPickRequested { picker: 101 },
    );
    assert_eq!(
        action,
        DesktopAction::QueryWidget {
            picker: 101,
            query: 1,
            window: 1,
        }
    );
    let (state, action) = pointer_event(
        state,
        DesktopEvent::WidgetInspection {
            picker: 101,
            query: 1,
            window: 1,
            inspection: None,
        },
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .inspection
            .nodes
            .len(),
        2,
        "an unanswered window is described by the generation's own two levels"
    );
    let (state, action) = pointer_event(state, pointer_motion(90.0, 90.0));
    assert_eq!(
        action,
        DesktopAction::QueryWidget {
            picker: 101,
            query: 2,
            window: 1,
        },
        "moving inside a window that could not answer must ask it again"
    );
    let (state, _) = pointer_event(
        state,
        DesktopEvent::WidgetInspection {
            picker: 101,
            query: 2,
            window: 1,
            inspection: Some(client_answer(vec![inspected_node(
                "Recovered button",
                rect(80, 80, 40, 40),
            )])),
        },
    );
    let picker = owned_generation_state(&state).widget_picker.unwrap();
    assert_eq!(picker.inspection.nodes[2].label, "Recovered button");
    assert_eq!(picker.selected, 2);
}

/// Asking on every motion must not undo a deliberate walk up the chain:
/// the same answer coming back for a hand that only trembled leaves the
/// chosen depth exactly where the wheel put it.
#[test]
fn a_walked_up_depth_survives_the_same_answer_arriving_again() {
    let (state, _) = pointer_event(
        click_focus_state(),
        DesktopEvent::WidgetPickRequested { picker: 111 },
    );
    let answer = client_answer(vec![
        whole_window_panel(),
        inspected_node("Small button", rect(4, 4, 40, 20)),
    ]);
    let (state, _) = pointer_event(
        state,
        DesktopEvent::WidgetInspection {
            picker: 111,
            query: 1,
            window: 1,
            inspection: Some(answer.clone()),
        },
    );
    let (state, _) = pointer_event(state, DesktopEvent::PointerAxis { vertical: -1.0 });
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .selected,
        2
    );
    let (state, action) = pointer_event(state, pointer_motion(12.0, 12.0));
    assert_eq!(
        action,
        DesktopAction::QueryWidget {
            picker: 111,
            query: 2,
            window: 1,
        }
    );
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .selected,
        2,
        "the walk survives the question"
    );
    let (state, _) = pointer_event(
        state,
        DesktopEvent::WidgetInspection {
            picker: 111,
            query: 2,
            window: 1,
            inspection: Some(answer),
        },
    );
    assert_eq!(
        owned_generation_state(&state)
            .widget_picker
            .unwrap()
            .selected,
        2,
        "the walk survives the identical answer"
    );
}

/// Starts one pick with the pointer at `at` and returns the hierarchy the
/// desktop reported for it, having proved that no client was asked about a
/// point the shell answers for itself.
fn shell_hierarchy_at(state: &DesktopState, at: Point) -> WidgetInspection {
    let (state, _) = pointer_event(state.clone(), DesktopEvent::PointerMotion { position: at });
    let (state, action) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 121 });
    assert_eq!(
        action,
        DesktopAction::None,
        "what the shell drew itself is answered without asking a client"
    );
    let picker = owned_generation_state(&state)
        .widget_picker
        .expect("the requested pick stands");
    assert_eq!(picker.window, None, "no window owns a shell hierarchy");
    assert_eq!(
        picker.selected,
        picker.inspection.nodes.len() - 1,
        "a fresh pick starts at the deepest level reported"
    );
    validate_widget_inspection(&picker.inspection)
        .expect("the shell's own hierarchy must be one the pick can keep");
    assert_eq!(
        picker.inspection.desktop_ancestors,
        picker.inspection.nodes.len(),
        "every level of a shell hierarchy is the generation's own"
    );
    assert_eq!(picker.inspection.application_id, "seeddesk-desktop");
    picker.inspection
}

fn hierarchy_labels(inspection: &WidgetInspection) -> Vec<String> {
    inspection
        .nodes
        .iter()
        .map(|node| node.label.clone())
        .collect()
}

/// Desktop-drawn SSD title bars lie outside the client surface, so inspection must answer from the
/// desktop shell rather than querying the client provider and reporting only the bare window.
#[test]
fn pointing_at_a_title_bar_reaches_the_chrome_the_desktop_drew_on_it() {
    let state = framed_state();
    let bar = framed_bar(&state);
    let inspection = shell_hierarchy_at(
        &state,
        pt(
            f64::from(bar.x + title_bar_padding() + 4),
            f64::from(bar.y + bar.height / 2),
        ),
    );
    assert_eq!(
        hierarchy_labels(&inspection),
        [
            "Desktop output",
            "Application window",
            "Window title bar",
            "Report"
        ],
        "the strip stands on the window it belongs to, and its name stands on the strip"
    );
    assert_eq!(
        inspection.nodes[1].region,
        WidgetRegion::logical(state.windows[0].rectangle),
        "walking up from a window's chrome reaches the same window level a \
         client hierarchy is extended with"
    );
    assert_eq!(inspection.nodes[2].region, WidgetRegion::logical(bar));
    assert!(
        inspection.nodes[2].interactive,
        "the strip is what carries and raises its window"
    );
    assert!(!inspection.nodes[3].interactive, "a name is not a control");
    assert_eq!(inspection.nodes[3].role, "label");
}

/// Every inspection level must name the code that actually draws it rather than the hierarchy
/// builder, so reports point to the painter instead of the widget description.
#[test]
fn every_level_names_the_code_that_really_draws_it() {
    let drawn_at = |inspection: &WidgetInspection, index: usize| {
        inspection.nodes[index]
            .sources
            .iter()
            .find(|source| source.purpose == WidgetSourcePurpose::Draw)
            .unwrap_or_else(|| panic!("level {index} says where it is drawn"))
            .clone()
    };

    let state = framed_state();
    let bar = framed_bar(&state);
    let inspection = shell_hierarchy_at(
        &state,
        pt(
            f64::from(bar.x + title_bar_padding() + 4),
            f64::from(bar.y + bar.height / 2),
        ),
    );
    assert_eq!(drawn_at(&inspection, 0), OUTPUT_DRAW.source());
    assert_eq!(drawn_at(&inspection, 1), WINDOW_DRAW.source());
    assert_eq!(drawn_at(&inspection, 2), TITLE_BAR_DRAW.source());
    assert_eq!(drawn_at(&inspection, 3), TITLE_BAR_DRAW.source());
    assert_eq!(
        inspection.nodes[2]
            .sources
            .iter()
            .find(|source| source.purpose == WidgetSourcePurpose::HitTest)
            .expect("the strip says where it is found")
            .clone(),
        TITLE_BAR_HIT_TEST.source(),
        "and the hit test is the one a press really runs"
    );

    let mut desk = desk_state();
    let readout = bar_status(desk_shell())
        .frame_rate
        .expect("a full width bar shows a readout");
    desk.pointer = centre_of(readout);
    let bar_inspection =
        shell_widget_inspection(&desk).expect("the shell owns every part of its own bar");
    let last = bar_inspection.nodes.len() - 1;
    assert_eq!(drawn_at(&bar_inspection, last), BAR_DRAW.source());

    // Whatever the pointer is over, no level may answer that it is drawn
    // where this hierarchy is built: that line is the hit test, and a draw
    // site equal to it is the description claiming to be the painter.
    for inspection in [&inspection, &bar_inspection] {
        for node in &inspection.nodes {
            let drawn = node
                .sources
                .iter()
                .find(|source| source.purpose == WidgetSourcePurpose::Draw);
            let found = node
                .sources
                .iter()
                .find(|source| source.purpose == WidgetSourcePurpose::HitTest);
            if let (Some(drawn), Some(found)) = (drawn, found) {
                assert_ne!(
                    (drawn.file.as_str(), drawn.line),
                    (found.file.as_str(), found.line),
                    "{} is described where it is drawn",
                    node.label
                );
            }
        }
    }
}

/// The middle control does one of two opposite things, and the inspector
/// takes its name from the mark actually drawn so the two cannot drift.
#[test]
fn each_title_bar_control_is_named_by_the_mark_it_shows() {
    let restored = framed_state();
    let mut maximized = framed_state();
    maximize_window(&mut maximized, 1);
    let maximized = migrate_state(maximized);
    for (state, control, name) in [
        (&restored, TitleControl::Minimize, "Minimize"),
        (&restored, TitleControl::Maximize, "Maximize"),
        (&restored, TitleControl::Close, "Close"),
        (&maximized, TitleControl::Maximize, "Restore"),
    ] {
        let inspection = shell_hierarchy_at(state, centre_of(framed_control(state, control)));
        let leaf = inspection.nodes.last().expect("a hierarchy has a leaf");
        assert_eq!(leaf.label, name);
        assert_eq!(leaf.role, "button");
        assert!(leaf.interactive);
        assert_eq!(
            leaf.region,
            WidgetRegion::logical(framed_control(state, control))
        );
        assert_eq!(
            inspection.nodes[inspection.nodes.len() - 2].label,
            "Window title bar",
            "a control stands inside the strip that carries it"
        );
    }
}

/// The picker highlights exactly what the region names, and a strip another
/// window covers is drawn as what is left of it. Reporting the whole strip
/// would light up rows standing behind the window in front of them.
#[test]
fn a_partly_covered_title_bar_reports_only_what_is_left_of_it() {
    let mut state = framed_state();
    let bar = framed_bar(&state);
    let mut cover = state.windows[0].clone();
    cover.id = 2;
    cover.application_id = Some("second".to_owned());
    cover.decoration = WindowDecoration::Client;
    cover.title = String::new();
    cover.rectangle = rect(bar.x + bar.width / 2, bar.y - 20, bar.width, 300);
    state.windows.push(cover);
    let state = migrate_state(state);
    let inspection = shell_hierarchy_at(
        &state,
        pt(
            f64::from(bar.x + title_bar_padding() + 4),
            f64::from(bar.y + bar.height / 2),
        ),
    );
    let strip = &inspection.nodes[2];
    assert_eq!(strip.label, "Window title bar");
    assert_eq!(
        strip.region,
        WidgetRegion::logical(Rect {
            width: bar.width / 2,
            ..bar
        }),
        "the covered half of the strip is neither drawn nor highlighted"
    );
    assert!(strip
        .region
        .contains(pt(f64::from(bar.x + 4), f64::from(bar.y + 1))));
    assert!(!strip
        .region
        .contains(pt(f64::from(bar.right() - 4), f64::from(bar.y + 1))));
}

/// A window title is a client's own string, bounded in bytes and in nothing
/// else. A hierarchy carrying one raw would be refused as invalid, and the
/// pick reading it taken down — so renaming a window would cancel a pick.
#[test]
fn a_window_named_past_the_label_bound_still_leaves_a_pick_standing() {
    let mut state = framed_state();
    state.windows[0].title = format!(
        "{}\u{7}{}",
        "n".repeat(MAX_WIDGET_LABEL_CHARS),
        "past the bound"
    );
    let state = migrate_state(state);
    let bar = framed_bar(&state);
    let inspection = shell_hierarchy_at(
        &state,
        pt(
            f64::from(bar.x + title_bar_padding() + 4),
            f64::from(bar.y + bar.height / 2),
        ),
    );
    let name = &inspection.nodes[3].label;
    assert_eq!(name.chars().count(), MAX_WIDGET_LABEL_CHARS);
    assert!(!name.chars().any(char::is_control));
}

/// The switcher names its rows with the same client strings, and answers
/// for them from the same hierarchy.
#[test]
fn a_switcher_row_for_a_wildly_named_window_stays_a_bounded_label() {
    let mut state = desk_state();
    state.windows.retain(|window| window.mapped);
    for window in &mut state.windows {
        window.title = format!("{}\u{7}", "n".repeat(MAX_WIDGET_LABEL_CHARS * 2));
    }
    let mut state = migrate_state(state);
    open_switcher(&mut state, false);
    let state = migrate_state(state);
    let switcher = owned_generation_state(&state)
        .switcher
        .expect("two windows open a walk");
    let view = switcher_view(&state, &switcher).expect("the walk has a panel");
    let layout = switcher_layout(view.shell, view.slots.len(), view.index, view.first)
        .expect("the panel has rows");
    let row = layout.rows[0].row;
    let inspection = shell_hierarchy_at(&state, centre_of(row));
    let name = inspection
        .nodes
        .last()
        .expect("the row under the pointer is the leaf");
    assert_eq!(name.role, "list_item");
    assert_eq!(name.label.chars().count(), MAX_WIDGET_LABEL_CHARS);
    assert!(!name.label.chars().any(char::is_control));
}

/// Bar chip labels combine an untrusted byte-bounded client title or app identity with a shell
/// word, so the whole combined string—not just the client part—must be clamped to the label bound.
#[test]
fn a_bar_chip_for_a_wildly_named_window_stays_a_bounded_label() {
    let mut state = desk_state();
    state.windows[0].title = format!("{}\u{7}", "n".repeat(MAX_WIDGET_LABEL_CHARS * 2));
    let state = migrate_state(state);
    let id = state.windows[0].id;
    let inspection = shell_hierarchy_at(&state, centre_of(window_button(&state, id)));
    let name = inspection
        .nodes
        .last()
        .expect("the chip under the pointer is the leaf");
    assert_eq!(name.role, "window_button");
    assert_eq!(name.label.chars().count(), MAX_WIDGET_LABEL_CHARS);
    assert!(!name.label.chars().any(char::is_control));
}

/// What the user reads on the bar, for the window this desktop knows
/// nothing else about: the strip draws that window's own title and the pick
/// reports the chip under exactly that name.
#[test]
fn a_bar_chip_for_a_window_no_program_is_known_for_carries_its_title() {
    let mut state = desk_state();
    state.windows[0].title = "Reader".to_owned();
    let state = migrate_state(state);
    let id = state.windows[0].id;
    // Read off a strip kept full, which is the setting that draws every
    // chip's name rather than only the name of the chip under the pointer.
    let chip = window_buttons(desk_shell(), &bar_entries(&state), None, true)
        .into_iter()
        .find(|button| button.entry.window() == Some(id))
        .expect("the titled window must carry a bar button");
    assert_eq!(&*chip.entry.label, "Reader");
    assert_eq!(
        window_button_content(&chip).label,
        "Reader",
        "a chip draws the name it carries"
    );
    let inspection = shell_hierarchy_at(&state, centre_of(window_button(&state, id)));
    let name = inspection
        .nodes
        .last()
        .expect("the chip under the pointer is the leaf");
    assert_eq!(name.role, "window_button");
    assert_eq!(name.label, "Reader window");
}

#[test]
fn the_switcher_is_inspected_above_settings_and_settings_stays_reachable_outside_it() {
    let mut state = open_settings_panel(desk_state());
    state.windows.retain(|window| window.mapped);
    assert_eq!(state.windows.len(), 2);
    for window in &mut state.windows {
        window.title = format!("Window {}", window.id);
    }
    open_switcher(&mut state, false);
    let switcher = switcher_state(&state).unwrap();
    let view = switcher_view(&state, &switcher).unwrap();
    let layout = switcher_layout(view.shell, view.slots.len(), view.index, view.first).unwrap();
    let row = layout.rows[0].row;
    let inspection = shell_hierarchy_at(&state, centre_of(row));
    assert_eq!(inspection.nodes[1].label, "Window switcher");
    let leaf = inspection.nodes.last().unwrap();
    assert_eq!(leaf.role, "list_item");
    assert_eq!(leaf.label, view.slots[layout.first].title.as_ref());
    assert_eq!(leaf.sources.first(), Some(&SWITCHER_DRAW.source()));
    let (_, output) = settings_output(&state).unwrap();
    let settings = settings_layout(output).unwrap().panel;
    let outside = [
        pt(f64::from(settings.x + 1), f64::from(settings.y + 1)),
        pt(
            f64::from(settings.right() - 1),
            f64::from(settings.bottom() - 1),
        ),
    ]
    .into_iter()
    .find(|point| settings.contains(*point) && !layout.panel.contains(*point))
    .expect("Settings has a point outside the switcher");
    let inspection = shell_hierarchy_at(&state, outside);
    assert_eq!(inspection.nodes[1].label, "Displays & Power");
}

#[test]
fn physical_key_fixture_preserves_current_broker_facts_and_rejects_answer_mutation() {
    let mut initial = desk_state();
    initial.keyboard.other_modifiers = true;
    initial.input_routing.keyboard_target = Some(seeddesk_core::desktop_protocol::KeyInputLease {
        target: seeddesk_core::desktop_protocol::KeyInputTarget::Generation,
        epoch: 7,
        keyboard_epoch: 3,
    });
    initial.input_routing.level_five = true;
    let modifiers = desktop_shortcut_modifiers();
    let before = physical_key_state(initial.clone(), modifiers);
    assert_eq!(
        before.input_routing.keyboard_target,
        initial.input_routing.keyboard_target
    );
    assert!(before.input_routing.level_three && before.input_routing.level_five);
    assert_eq!(before.input_routing.modifiers, modifiers);
    let (after, _, _) = press_key(before.clone(), modifiers, DESKTOP_EVDEV_CODES[1]);
    assert_eq!(after.input_routing, before.input_routing);
    validate_migration(&before, &after).unwrap();
    let mut forged = after;
    forged.input_routing.modifiers = MOD_NONE;
    assert!(validate_migration(&before, &forged)
        .unwrap_err()
        .to_string()
        .contains("broker-owned input routing"));
}
