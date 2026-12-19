use super::adapter_tests::event;
use super::*;
use seeddesk_core::desktop_protocol::{
    InputRoutingEvent, KeyInputTarget, ShellTouchChange, ShellTouchEvent,
};

fn state(visible: bool) -> DesktopState {
    reset_onscreen_keyboard();
    reset_direct_input();
    reset_menu_session();
    clear_lock_conversation();
    set_held_key(None);
    let mut state = super::super::tests::desk_state();
    state.keyboard.policy = Some(desktop_policy().keyboard);
    state.input_routing.keyboard_target = Some(KeyInputLease {
        target: KeyInputTarget::Window {
            window: 2,
            client_connection: 12,
        },
        epoch: 1,
        keyboard_epoch: 1,
    });
    for window in &mut state.windows {
        window.client_connection = window.id + 10;
    }
    update_generation_state(&mut state, |g| g.onscreen_keyboard_visible = visible);
    KEYBOARD.with(|runtime| runtime.borrow_mut().model = super::tests::ready());
    event(&mut state, DesktopEvent::StateChanged);
    state
}

fn center(rect: Rect) -> Point {
    Point {
        x: f64::from(rect.x) + f64::from(rect.width) / 2.0,
        y: f64::from(rect.y) + f64::from(rect.height) / 2.0,
    }
}
fn button(state: &mut DesktopState, at: Point, down: bool) -> DesktopAction {
    event(
        state,
        DesktopEvent::PointerButton {
            origin: seeddesk_core::desktop_protocol::PointerButtonOrigin::Native,
            position: at,
            button: PRIMARY_POINTER_BUTTON,
            state: if down {
                DesktopPointerButtonState::Pressed
            } else {
                DesktopPointerButtonState::Released
            },
            source_time: InputTime {
                epoch: 1,
                micros: if down { 100 } else { 200 },
            },
            press_sequence: 0,
            target_window: None,
        },
    )
}
fn leaves(action: &DesktopAction) -> Vec<&DesktopAction> {
    match action {
        DesktopAction::Batch { actions } => actions.iter().flat_map(leaves).collect(),
        action => vec![action],
    }
}
fn keys(action: &DesktopAction) -> Vec<VirtualKeyInput> {
    leaves(action)
        .into_iter()
        .filter_map(|action| match action {
            DesktopAction::InputRouting {
                input: InputRoutingAction::VirtualKey { input },
            } => Some(*input),
            _ => None,
        })
        .collect()
}
fn assert_region(state: &DesktopState, action: &DesktopAction) {
    let policy = leaves(action)
        .into_iter()
        .rev()
        .find_map(|action| match action {
            DesktopAction::ConfigureShellInput { policy } => Some(policy),
            _ => None,
        })
        .expect("this response must publish its changed region");
    let geometry = keyboard_presentation(state).geometry();
    assert_eq!(
        policy
            .regions
            .iter()
            .map(|region| region.rectangle)
            .collect::<Vec<_>>(),
        geometry.panel.into_iter().collect::<Vec<_>>()
    );
    KEYBOARD.with(|runtime| {
        let runtime = runtime.borrow();
        assert_eq!(runtime.geometry, geometry);
        assert_eq!(&runtime.policy, policy);
        for region in &policy.regions {
            assert_eq!(region.epoch, runtime.model.surface_epoch);
        }
    });
}
fn key_rect(state: &DesktopState, code: u32) -> Rect {
    keyboard_presentation(state)
        .panel
        .unwrap()
        .rows
        .iter()
        .flat_map(|(_, keys)| keys)
        .find(|place| place.key.code == code)
        .unwrap()
        .cell
}
fn click(state: &mut DesktopState, rect: Rect) -> DesktopAction {
    button(state, center(rect), true);
    button(state, center(rect), false)
}
fn resize_output(state: &mut DesktopState, width: i32, height: i32) {
    state.outputs[0].width = width;
    state.outputs[0].height = height;
    state.displays[0].mode.width = width;
    state.displays[0].mode.height = height;
    state.displays[0].modes = vec![state.displays[0].mode];
}
fn add_second_output(state: &mut DesktopState) -> Rect {
    let mut output = state.outputs[0];
    output.x = output.right();
    state.outputs.push(output);
    let mut display = state.displays[0].clone();
    display.name = "card0-DP-2".into();
    display.primary = false;
    state.displays.push(display);
    output
}
fn control_rect(state: &DesktopState, action: KeyboardAction) -> Rect {
    keyboard_presentation(state)
        .panel
        .unwrap()
        .controls
        .iter()
        .find(|control| control.action == action)
        .unwrap()
        .cell
}
fn set_generation_lease(state: &mut DesktopState) {
    state.input_routing.keyboard_target = Some(KeyInputLease {
        target: KeyInputTarget::Generation,
        epoch: 2,
        keyboard_epoch: 1,
    });
}

#[test]
fn show_move_hide_fit_and_lock_publish_the_drawn_region_in_the_same_response() {
    let mut state = state(false);
    let access = keyboard_presentation(&state).access[0].rectangle;
    let shown = click(&mut state, access);
    assert_region(&state, &shown);
    assert!(leaves(&shown).iter().any(|action| matches!(action,
        DesktopAction::InputRouting { input: InputRoutingAction::DescribeKeys { codes, .. } } if !codes.is_empty())));
    let before = keyboard_presentation(&state).panel.unwrap().panel;
    // Moving the output moves the keyboard and its broker region together.
    state.outputs[0].x += 100;
    let moved = event(&mut state, DesktopEvent::StateChanged);
    assert_region(&state, &moved);
    assert_ne!(keyboard_presentation(&state).panel.unwrap().panel, before);
    let output = add_second_output(&mut state);
    state
        .windows
        .iter_mut()
        .find(|window| window.id == 2)
        .unwrap()
        .rectangle
        .x = output.x + 100;
    state.focused_window = Some(2);
    let focused = event(&mut state, DesktopEvent::StateChanged);
    assert_region(&state, &focused);
    assert_eq!(keyboard_presentation(&state).panel.unwrap().output, 1);
    state
        .windows
        .iter_mut()
        .find(|window| window.id == 2)
        .unwrap()
        .rectangle
        .x = state.outputs[0].x + 100;
    event(&mut state, DesktopEvent::StateChanged);
    state.outputs.pop();
    state.displays.pop();
    let hide = control_rect(&state, KeyboardAction::Hide);
    let hidden = click(&mut state, hide);
    assert_region(&state, &hidden);
    assert!(keyboard_presentation(&state).panel.is_none());
    let access = keyboard_presentation(&state).access[0].rectangle;
    click(&mut state, access);
    resize_output(&mut state, 300, 220);
    let small = event(&mut state, DesktopEvent::StateChanged);
    assert_region(&state, &small);
    assert!(keyboard_presentation(&state).view.visible);
    assert!(keyboard_presentation(&state).panel.is_none());
    resize_output(&mut state, 1920, 1080);
    let fitted = event(&mut state, DesktopEvent::StateChanged);
    assert_region(&state, &fitted);
    update_generation_state(&mut state, |g| g.lock = Some(Lock::default()));
    set_generation_lease(&mut state);
    let locked = event(&mut state, DesktopEvent::StateChanged);
    assert_region(&state, &locked);
    assert!(keyboard_presentation(&state)
        .access
        .iter()
        .all(|place| place.lock));
    // In particular, a protected transition must not reset the cached policy
    // before the clearing action can be returned.
    update_generation_state(&mut state, |g| g.onscreen_keyboard_visible = false);
    let hidden = event(&mut state, DesktopEvent::StateChanged);
    assert_region(&state, &hidden);
    clear_lock_conversation();
}

#[test]
fn first_presented_controls_keys_and_inspection_share_the_usable_cells() {
    let mut state = state(true);
    let symbols = control_rect(&state, KeyboardAction::Layer(KeyboardLayer::Symbols));
    click(&mut state, symbols);
    assert_eq!(keyboard_view(&state).layer, KeyboardLayer::Symbols);
    let rect = key_rect(&state, 30);
    state.pointer = center(rect);
    let inspected = shell_widget_inspection(&state).unwrap();
    let node = inspected.nodes.last().unwrap();
    assert_eq!(node.region, WidgetRegion::logical(rect));
    assert_eq!(
        onscreen_keyboard_control_id(&state, node),
        Some("onscreen-keyboard.key.30".into())
    );
    let down = button(&mut state, center(rect), true);
    assert!(keys(&down)
        .iter()
        .any(|key| key.code == 30 && key.state == ShortcutKeyState::Pressed));
    let outside = Point { x: 1.0, y: 1.0 };
    let up = button(&mut state, outside, false);
    assert!(leaves(&up).iter().any(|action| matches!(
        action,
        DesktopAction::InputRouting {
            input: InputRoutingAction::ReleaseVirtualKeys { .. }
        }
    )));
    assert!(KEYBOARD.with(|runtime| runtime.borrow().model.contacts.is_empty()));
    KEYBOARD.with(|runtime| {
        runtime.borrow_mut().model.labels.get_mut(&30).unwrap().role =
            KeyboardKeyRole::UnsupportedSelector
    });
    assert!(
        !keyboard_view(&state)
            .rows
            .iter()
            .flatten()
            .find(|key| key.code == 30)
            .unwrap()
            .enabled
    );
    let refused = button(&mut state, center(rect), true);
    assert!(keys(&refused).is_empty());
    button(&mut state, center(rect), false);
    assert!(KEYBOARD.with(|runtime| runtime.borrow().pointer.is_empty()));
}

#[test]
fn panel_caption_down_and_up_stay_owned_across_leave_hide_and_other_origins() {
    let mut state = state(true);
    let caption = keyboard_presentation(&state).panel.unwrap().caption;
    state.pointer = center(caption);
    KEYBOARD.with(|runtime| assert_eq!(runtime.borrow().geometry.at(state.pointer, true), None));
    let before = state.focused_window;
    let down = button(&mut state, center(caption), true);
    assert!(keys(&down).is_empty());
    assert_eq!(state.focused_window, before);
    state.pointer = Point { x: 1.0, y: 1.0 };
    assert_eq!(
        keyboard_pointer_button_from(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Released,
            VirtualKeyOrigin::Remote { input: 9 }
        ),
        None
    );
    KEYBOARD.with(|runtime| assert!(runtime.borrow().pointer.contains_key(&None)));
    keyboard_action(&mut state, KeyboardAction::Hide);
    event(&mut state, DesktopEvent::StateChanged);
    assert!(keyboard_pointer_button(
        &mut state,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Released
    )
    .is_some());
    KEYBOARD.with(|runtime| {
        let runtime = runtime.borrow();
        assert!(runtime.pointer.is_empty());
        assert!(runtime.model.contacts.is_empty());
        assert!(runtime.model.latches.is_empty());
        assert_eq!(runtime.model.next_wake(), None);
    });
}

// Ask the real accessibility engine for its confirmed action target, rather
// than manufacturing a target/window id or bypassing the reader's guards.
fn reader_target(
    state: &DesktopState,
    label: &str,
) -> (
    seeddesk_ui::accessibility::Target,
    seeddesk_ui::accessibility::Action,
) {
    use seeddesk_ui::accessibility::{Bridge, Message, Reply, Value, ACCESSIBLE, ROOT};
    fn call(
        bridge: &mut Bridge,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
    ) -> Reply {
        let mut message = Message::call(":1.5", path, interface, member, body);
        message.serial = 1;
        message.sender = Some(":1.9".into());
        bridge.handle(&message)
    }
    let mut bridge = Bridge::new(":1.5", "SeedDesk");
    bridge.update(&reader_windows(state));
    let mut paths = vec![ROOT.to_owned()];
    while let Some(path) = paths.pop() {
        if let Reply::Message(name) = call(
            &mut bridge,
            &path,
            "org.freedesktop.DBus.Properties",
            "Get",
            vec![Value::Str(ACCESSIBLE.into()), Value::Str("Name".into())],
        ) {
            if name.body.first().and_then(Value::as_str) == Some(label) {
                if let Reply::Action(target, action) = call(
                    &mut bridge,
                    &path,
                    "org.a11y.atspi.Action",
                    "DoAction",
                    vec![Value::I32(0)],
                ) {
                    return (target, action);
                }
            }
        }
        if let Reply::Message(children) =
            call(&mut bridge, &path, ACCESSIBLE, "GetChildren", vec![])
        {
            if let Some(children) = children.body.first().and_then(Value::as_items) {
                paths.extend(
                    children
                        .iter()
                        .map(|child| child.as_items().unwrap()[1].as_str().unwrap().to_owned()),
                );
            }
        }
    }
    panic!("reader did not expose pressable {label:?}")
}
fn reader_activate(state: &mut DesktopState, label: &str) -> DesktopAction {
    // A unit fixture holds the response's scene splice, unlike the broker's
    // reconstructed composition. Describe the complete current scene.
    refresh_scene(state);
    let (target, action) = reader_target(state, label);
    let mut actions = Vec::new();
    assert!(reader_press(
        state,
        &mut actions,
        &desktop_policy(),
        &target,
        &action
    ));
    desktop_actions(actions)
}

#[test]
fn reader_activates_actual_access_layer_key_and_hide_without_physical_facts() {
    let mut state = state(false);
    let pointer = state.pointer;
    let activity = state.activity;
    let source_time = pointer_source_time();
    let label = keyboard_presentation(&state).access_label().to_owned();
    let shown = reader_activate(&mut state, &label);
    assert_region(&state, &shown);
    let label = keyboard_view(&state).symbols_label;
    reader_activate(&mut state, &label);
    assert_eq!(keyboard_view(&state).layer, KeyboardLayer::Symbols);
    let label = keyboard_view(&state)
        .rows
        .iter()
        .flatten()
        .find(|key| key.code == 30)
        .unwrap()
        .label
        .clone();
    let typed = reader_activate(&mut state, &label);
    let typed_keys: Vec<_> = keys(&typed)
        .into_iter()
        .filter(|key| key.code == 30)
        .collect();
    assert_eq!(typed_keys.len(), 2);
    assert_eq!(typed_keys[0].state, ShortcutKeyState::Pressed);
    assert_eq!(typed_keys[1].state, ShortcutKeyState::Released);
    assert_eq!(typed_keys[0].source, typed_keys[1].source);
    assert_eq!(typed_keys[0].origin, VirtualKeyOrigin::Local);
    let label = keyboard_view(&state).hide_label;
    let hidden = reader_activate(&mut state, &label);
    assert_region(&state, &hidden);
    assert_eq!(state.pointer, pointer);
    assert_eq!(state.activity, activity);
    assert_eq!(pointer_source_time(), source_time);
    assert!(KEYBOARD.with(|runtime| runtime.borrow().model.contacts.is_empty()));
}

#[test]
fn synthesized_key_preserves_independent_mouse_touch_pen_sources_and_modal_refusal() {
    let mut state = state(true);
    let mouse_rect = key_rect(&state, 30);
    let mouse = keys(&button(&mut state, center(mouse_rect), true))[0];
    let touch_rect = key_rect(&state, 31);
    let region = KEYBOARD.with(|runtime| ShellInputTarget::Region {
        id: 0x4f534b,
        epoch: runtime.borrow().model.surface_epoch,
    });
    let touch = receive_input_routing(
        &mut state,
        InputRoutingEvent::Touch {
            input: ShellTouchEvent {
                device: 7,
                target: region,
                time: InputTime {
                    epoch: 1,
                    micros: 300,
                },
                change: ShellTouchChange::Down {
                    contact: 0,
                    position: center(touch_rect),
                },
                press_sequence: None,
            },
        },
    );
    let touch = keys(&touch)[0];
    use seeddesk_core::desktop_protocol::{
        DesktopTabletChange, DesktopTabletEvent, TabletToolAxes,
    };
    let pen_rect = key_rect(&state, 33);
    for (micros, change) in [
        (
            400,
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(center(pen_rect)),
                    ..Default::default()
                },
            },
        ),
        (500, DesktopTabletChange::Tip { down: true }),
    ] {
        receive_input_routing(
            &mut state,
            InputRoutingEvent::Tablet {
                target: region,
                input: Box::new(DesktopTabletEvent {
                    device: 8,
                    tool: 1,
                    time: InputTime { epoch: 1, micros },
                    change,
                    press_sequence: None,
                }),
            },
        );
    }
    let pen = KEYBOARD.with(|runtime| {
        runtime
            .borrow()
            .model
            .contacts
            .values()
            .find(|held| held.code == 33)
            .unwrap()
            .source
    });
    let synth_rect = key_rect(&state, 32);
    let pointer = state.pointer;
    let mut actions = Vec::new();
    assert!(synthesized_click(
        &mut state,
        &mut actions,
        &desktop_policy(),
        center(synth_rect)
    ));
    let actions = desktop_actions(actions);
    let synthesized = keys(&actions)
        .into_iter()
        .find(|key| key.code == 32)
        .unwrap();
    assert_ne!(synthesized.source, mouse.source);
    assert_ne!(synthesized.source, touch.source);
    KEYBOARD.with(|runtime| {
        let runtime = runtime.borrow();
        assert_eq!(runtime.model.contacts.len(), 3);
        for source in [mouse.source, touch.source, pen] {
            assert!(runtime.model.contacts.values().any(|h| h.source == source));
        }
        assert_eq!(runtime.pen_started.len(), 1);
        assert!(runtime.pointer.contains_key(&None));
        assert_eq!(runtime.touch_started.len(), 1);
    });
    assert_eq!(state.pointer, pointer);
    let (target, action) = reader_target(&state, &keyboard_view(&state).hide_label);
    begin_widget_picker(&mut state, 99);
    let mut refused = Vec::new();
    assert!(!reader_press(
        &mut state,
        &mut refused,
        &desktop_policy(),
        &target,
        &action
    ));
    assert!(refused.is_empty());
    assert_eq!(
        keyboard_synthesized_activation(&mut state, center(synth_rect)),
        Some(DesktopAction::None)
    );
    assert!(KEYBOARD.with(|runtime| runtime.borrow().model.contacts.len() == 3));
    event(&mut state, DesktopEvent::StateChanged);
    assert!(KEYBOARD.with(|runtime| runtime.borrow().model.contacts.is_empty()));
    assert!(keyboard_pointer_button(
        &mut state,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Released
    )
    .is_some());
}

#[test]
fn synthesized_activation_keeps_remote_and_virtual_origin_and_refuses_unknown_sources() {
    let mut state = state(true);
    let rect = key_rect(&state, 30);
    for input in [9, 10] {
        let action = with_key_source(ShortcutInputSource::Remote(input), || {
            keyboard_synthesized_activation(&mut state, center(rect)).unwrap()
        });
        assert!(keys(&action)
            .iter()
            .all(|key| key.origin == VirtualKeyOrigin::Remote { input }));
        let source = keys(&action)[0].source;
        let nested = with_virtual_source(source, || {
            keyboard_synthesized_activation(&mut state, center(rect)).unwrap()
        });
        assert!(!keys(&nested).is_empty());
        assert!(keys(&nested)
            .iter()
            .all(|key| key.origin == VirtualKeyOrigin::Remote { input }));
    }
    let refused = with_virtual_source(u64::MAX, || {
        keyboard_synthesized_activation(&mut state, center(rect)).unwrap()
    });
    assert!(keys(&refused).is_empty());
    update_generation_state(&mut state, |g| g.lock = Some(Lock::default()));
    let refused = with_key_source(ShortcutInputSource::Remote(9), || {
        keyboard_synthesized_activation(&mut state, center(rect)).unwrap()
    });
    assert!(keys(&refused).is_empty());
    clear_lock_conversation();
}

#[test]
fn reader_response_wrapper_finishes_remote_and_closed_virtual_ring_access() {
    for kind in [
        "remote-key",
        "virtual-window-key",
        "virtual-generation-event",
    ] {
        let mut state = state(true);
        if kind == "virtual-generation-event" {
            set_generation_lease(&mut state);
            event(&mut state, DesktopEvent::StateChanged);
        }
        let rect = key_rect(&state, RETURN_EVDEV_CODE);
        let minted = with_key_source(ShortcutInputSource::Remote(9), || {
            keyboard_synthesized_activation(&mut state, center(rect)).unwrap()
        });
        let input = keys(&minted)
            .into_iter()
            .find(|key| key.code == RETURN_EVDEV_CODE)
            .unwrap();
        refresh_scene(&mut state);
        begin_shell_focus(&mut state);
        let stops = ring_stops(&state);
        let index = stops
            .iter()
            .position(|node| {
                node.region
                    == WidgetRegion::logical(keyboard_presentation(&state).access[0].rectangle)
            })
            .expect("the real keyboard access button belongs to the ordinary bar ring");
        update_generation_state(&mut state, |g| {
            let focus = g.shell_focus.as_mut().unwrap();
            focus.index = index;
            focus.outline = widget_region_bounds(&stops[index].region);
            // Placed by its place and outline alone, which a press trusts
            // only while that control still stands exactly there.
            focus.target = None;
        });
        let key = KeyPress {
            press_serial: 0,
            physical_modifiers: None,
            remote: true,
            evdev_code: RETURN_EVDEV_CODE,
            state: ShortcutKeyState::Pressed,
            modifiers: ShortcutModifiers::default(),
            other_modifiers: false,
            keysym: 0xff0d,
            text: None,
            broker_owned: false,
        };
        let request = if kind == "virtual-generation-event" {
            BrokerRequest::Event {
                state,
                event: DesktopEvent::InputRouting {
                    input: InputRoutingEvent::VirtualKey {
                        source: input.source,
                        origin: input.origin,
                        target: input.target,
                        key,
                    },
                },
            }
        } else {
            BrokerRequest::Key {
                state,
                key,
                source: if kind == "remote-key" {
                    KeyInputSource::Remote { input: 9 }
                } else {
                    KeyInputSource::Virtual {
                        source: input.source,
                        origin: input.origin,
                        target: input.target,
                    }
                },
            }
        };
        let response = answer_with_reader(request, &desktop_policy());
        let state = match response {
            DesktopResponse::Key { state, .. } | DesktopResponse::Updated { state, .. } => state,
            other => panic!("ordinary ring response: {other:?}"),
        };
        assert!(
            generation_state(&state).onscreen_keyboard_visible == (kind == "virtual-window-key"),
            "{kind}: admitted generation keys activate the ring; window deliveries retain their captured destination"
        );
        assert_eq!(current_key_source(), ShortcutInputSource::Physical);
    }
}

#[test]
fn generation_repeat_keeps_its_deadline_after_composition_without_a_geometry_wake() {
    let mut state = state(true);
    set_generation_lease(&mut state);
    event(&mut state, DesktopEvent::StateChanged);
    let rect = key_rect(&state, 30);
    button(&mut state, center(rect), true);
    let until = KEYBOARD
        .with(|runtime| runtime.borrow().model.next_wake())
        .unwrap();
    assert!(state.wake_after_micros.is_some_and(|wake| wake <= until));
    button(&mut state, center(rect), false);
    assert_eq!(
        KEYBOARD.with(|runtime| runtime.borrow().model.next_wake()),
        None
    );
}

#[test]
fn multioutput_access_controls_have_unique_stable_ids_in_complete_inventory() {
    let mut state = state(true);
    add_second_output(&mut state);
    let mut identities = None;
    for _ in 0..2 {
        refresh_scene(&mut state);
        let inventory = shell_ui_inventory(&state);
        assert!(
            inventory.nodes_complete,
            "actual keyboard inventory must be complete"
        );
        seeddesk_core::widget_inspection::validate_widget_inventory_payload(&inventory).unwrap();
        let controls: BTreeSet<_> = inventory
            .nodes
            .iter()
            .filter_map(|node| node.control_id.as_ref())
            .filter(|id| id.ends_with(":onscreen-keyboard.access"))
            .cloned()
            .collect();
        let expected: BTreeSet<_> = state
            .displays
            .iter()
            .map(|display| format!("output:{}:onscreen-keyboard.access", display.name))
            .collect();
        assert_eq!(controls, expected);
        if let Some(old) = &identities {
            assert_eq!(&controls, old);
        }
        identities = Some(controls);
        for display in &state.displays {
            let scope = inventory
                .nodes
                .iter()
                .find(|node| node.control_id == Some(format!("output:{}", display.name)))
                .unwrap();
            assert!(matches!(
                &scope.value,
                Some(WidgetValue::Scope {
                    complete: true,
                    modal: None,
                    ..
                })
            ));
        }
        state.outputs.swap(0, 1);
        state.displays.swap(0, 1);
    }
}
