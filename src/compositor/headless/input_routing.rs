//! Source continuity through the real broker, generation, XKB and client socket.
use super::input_probe::InputAdmission;
use super::probe::*;
use super::*;
use crate::desktop_protocol::*;
use crate::model::Point;

fn start() -> HeadlessSession {
    HeadlessSession::start_default()
}
fn lease(session: &mut HeadlessSession) -> KeyInputLease {
    session.runtime.refresh_input_routing();
    session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target
        .unwrap()
}
fn virtual_key(
    session: &mut HeadlessSession,
    source: u64,
    target: KeyInputLease,
    code: u32,
    pressed: bool,
) -> Result<()> {
    let input = VirtualKeyInput {
        source,
        origin: VirtualKeyOrigin::Local,
        target,
        code,
        state: if pressed {
            ShortcutKeyState::Pressed
        } else {
            ShortcutKeyState::Released
        },
    };
    if matches!(target.target, KeyInputTarget::Window { .. }) {
        // These probes test broker/native source delivery under an explicit
        // policy answer. Only the generation model may authorize real OSK
        // callbacks; inventing its pending tokens here would mask that guard.
        session.runtime.headless_virtual_key_policy(input, false)
    } else {
        session
            .runtime
            .handle_input_routing(InputRoutingAction::VirtualKey { input })
    }
}

#[test]
fn virtual_sources_preserve_physical_modifiers_and_stale_leases_fail_closed() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_client, _) = session.open_window("Typing target", (600, 400));
    session.click_window_titled("Typing target");
    session.key(42, true);
    session.settle_input();
    let target = lease(&mut session);
    virtual_key(&mut session, 1, target, 42, true).unwrap();
    virtual_key(&mut session, 2, target, 42, true).unwrap();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 1 })
        .unwrap();
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 2 })
        .unwrap();
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    session.key(42, false);
    session.settle_input();
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    virtual_key(&mut session, 3, target, 30, true).unwrap();
    session.runtime.retire_virtual_input();
    session.runtime.refresh_input_routing();
    assert!(virtual_key(&mut session, 3, target, 30, false).is_err());
    assert!(virtual_key(&mut session, 4, target, 30, true).is_err());
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    let current = lease(&mut session);
    assert!(session
        .runtime
        .handle_input_routing(InputRoutingAction::VirtualKey {
            input: VirtualKeyInput {
                source: 5,
                origin: VirtualKeyOrigin::Remote { input: 9 },
                target: current,
                code: 30,
                state: ShortcutKeyState::Pressed
            }
        })
        .is_err());
}

#[test]
fn virtual_window_keys_are_forwarded_once_and_source_cleanup_releases_the_client() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, _) = session.open_window("Native typing", (600, 400));
    session.click_window_titled("Native typing");
    client.forget_events(&mut session);
    let target = lease(&mut session);
    assert!(matches!(target.target, KeyInputTarget::Window { .. }));
    virtual_key(&mut session, 1, target, 30, true).unwrap();
    virtual_key(&mut session, 1, target, 30, true).unwrap();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 1 })
        .unwrap();
    session.roundtrip(&mut client);
    assert_eq!(client.keys_for(30), [true, false]);
}

#[test]
fn two_touch_devices_capture_independent_contacts_and_removal_cannot_retarget_them() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let first = VirtualDevice::touch("Touch one");
    let second = VirtualDevice::touch("Touch two");
    session.plug("touch-one", &first);
    session.plug("touch-two", &second);
    let (mut client, window) = session.open_window("Touch capture", (600, 400));
    let position = session.window_center_titled("Touch capture");
    // Connections use the seat's shared monotonic allocator: read the exact
    // inventory through the input thread rather than inventing device IDs.
    let reading = session.virtual_seat();
    let first = reading.connections["touch-one"];
    let second = reading.connections["touch-two"];
    let (time, source_time) = session.input_time();
    let messages = [first, second]
        .into_iter()
        .flat_map(|device| {
            [
                InputMessage::TouchSource {
                    device,
                    time: source_time,
                    input: Box::new(InputMessage::TouchDown {
                        slot: Some(0).into(),
                        position,
                        time,
                        press_sequence: session.runtime.wayland.physical_activity.number_press(),
                    }),
                },
                InputMessage::TouchSource {
                    device,
                    time: source_time,
                    input: Box::new(InputMessage::TouchFrame),
                },
            ]
        })
        .collect();
    session.inject_frame(messages);
    session.roundtrip(&mut client);
    let contacts = client.touch_downs_for(window);
    assert_eq!(contacts.len(), 2);
    assert_ne!(contacts[0], contacts[1]);
    client.forget_events(&mut session);
    session.unplug("touch-one");
    session.roundtrip(&mut client);
    assert!(client.state.events.contains(&ProbeEvent::TouchCancel));
    client.forget_events(&mut session);
    session.inject_frame(vec![
        InputMessage::TouchSource {
            device: second,
            time: source_time,
            input: Box::new(InputMessage::TouchUp {
                slot: Some(0).into(),
                time,
            }),
        },
        InputMessage::TouchSource {
            device: second,
            time: source_time,
            input: Box::new(InputMessage::TouchFrame),
        },
    ]);
    session.roundtrip(&mut client);
    assert!(!client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::TouchUp { .. })));
}

fn tools(session: &mut HeadlessSession) -> (u64, Vec<DesktopTabletTool>) {
    session.plug("pen-device", &VirtualDevice::tablet("Test pen sensor"));
    use smithay::backend::input::{
        TabletToolCapabilities as Caps, TabletToolDescriptor, TabletToolType,
    };
    let device = session.runtime.tablets.inventory.devices[0].device;
    for tool in 1..=3 {
        let actual = session.runtime.input.register_virtual_tablet_tool(
            device,
            TabletToolDescriptor {
                tool_type: if tool == 3 {
                    TabletToolType::Eraser
                } else {
                    TabletToolType::Pen
                },
                hardware_serial: if tool == 3 { 0x1234_5678_9abc_def0 } else { 0 },
                hardware_id_wacom: if tool == 3 { 0x8765_4321_fedc_ba98 } else { 0 },
                capabilities: Caps::PRESSURE
                    | Caps::DISTANCE
                    | Caps::TILT
                    | Caps::ROTATION
                    | Caps::SLIDER
                    | Caps::WHEEL,
            },
            tool == 3,
        );
        assert_eq!(actual, tool);
    }
    session.settle_input();
    let tools = session.runtime.tablets.inventory.tools.clone();
    assert_eq!(tools.len(), 3);
    (device, tools)
}
fn tablet(
    session: &mut HeadlessSession,
    device: u64,
    tool: u64,
    changes: Vec<DesktopTabletChange>,
) {
    let (_, time) = session.input_time();
    let messages = changes
        .into_iter()
        .map(|change| InputMessage::TabletTool {
            input: DesktopTabletEvent {
                device,
                tool,
                time,
                change,
                // Numbered as the input thread numbers a press it receives.
                press_sequence: matches!(
                    change,
                    DesktopTabletChange::Tip { down: true }
                        | DesktopTabletChange::Button {
                            state: DesktopPointerButtonState::Pressed,
                            ..
                        }
                )
                .then(|| session.runtime.wayland.physical_activity.number_press()),
            },
            output: None,
        })
        .collect();
    session.inject_frame(messages);
}
fn normalized(session: &HeadlessSession, position: Point) -> Point {
    let bounds = session.runtime.wayland.physical_pointer.bounds().unwrap();
    Point {
        x: (position.x - f64::from(bounds.x)) / f64::from(bounds.width),
        y: (position.y - f64::from(bounds.y)) / f64::from(bounds.height),
    }
}

#[test]
fn tablet_late_binding_keeps_two_zero_identity_pens_distinct_and_preserves_full_metadata() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (device, _) = tools(&mut session);
    let mut native = session.connect();
    native.create_window(&mut session, "Pen metadata", (600, 400), None);
    native.bind_tablets(&mut session);
    let events = &native.state.tablet_probe.events;
    assert!(events
        .iter()
        .any(|(_, event)| *event == TabletProbeChange::TabletId(0x1234, 0x5678)));
    let zero = events
        .iter()
        .filter_map(|(tool, event)| (*event == TabletProbeChange::Serial(0)).then_some(*tool))
        .collect::<Vec<_>>();
    assert_eq!(zero.len(), 2);
    assert_ne!(zero[0], zero[1]);
    assert!(events.iter().any(|(_, event)| *event == TabletProbeChange::Type(
        u32::from(smithay::reexports::wayland_protocols::wp::tablet::zv2::client::zwp_tablet_tool_v2::Type::Eraser)
    )));
    assert!(events
        .iter()
        .any(|(_, event)| *event == TabletProbeChange::Serial(0x1234_5678_9abc_def0)));
    assert!(events
        .iter()
        .any(|(_, event)| *event == TabletProbeChange::Hardware(0x8765_4321_fedc_ba98)));
    native.state.tablet_probe.events.clear();
    let mut inventory = session.runtime.tablets.inventory.clone();
    inventory.serial += 1;
    inventory.tools.retain(|tool| tool.tool != 1);
    session.inject_frame(vec![InputMessage::TabletDevices {
        event: TabletDevicesEvent {
            request: None,
            inventory,
            outcome: None,
            error: None,
        },
    }]);
    session.roundtrip(&mut native);
    assert_eq!(
        native
            .state
            .tablet_probe
            .events
            .iter()
            .filter(|(_, event)| *event == TabletProbeChange::Removed)
            .count(),
        1
    );
    assert!(native
        .state
        .tablet_probe
        .events
        .iter()
        .any(|(tool, event)| *tool == zero[0] && *event == TabletProbeChange::Removed));
    assert!(!native
        .state
        .tablet_probe
        .events
        .iter()
        .any(|(tool, event)| *tool == zero[1] && *event == TabletProbeChange::Removed));
    assert_eq!(session.runtime.tablets.inventory.devices[0].device, device);
}

#[test]
fn rich_pen_axes_tip_and_buttons_are_ordered_without_a_pointer_stroke() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (device, _) = tools(&mut session);
    let mut native = session.connect();
    native.create_window(&mut session, "Rich pen", (600, 400), None);
    native.bind_tablets(&mut session);
    let position = normalized(&session, session.window_center_titled("Rich pen"));
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(position),
                    pressure: Some(0.1),
                    tilt_x: Some(4.0),
                    tilt_y: Some(-5.0),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut native);
    let (object, serial) = native
        .state
        .tablet_probe
        .events
        .iter()
        .find_map(|(id, event)| match event {
            TabletProbeChange::ProximityIn { serial, .. } => Some((*id, *serial)),
            _ => None,
        })
        .expect("no native pen proximity");
    native.tablet_cursor(&mut session, object, serial);
    assert_eq!(
        session.runtime.wayland.pointer_cursor,
        PointerCursor::Hidden
    );
    native.forget_events(&mut session);
    native.state.tablet_probe.events.clear();
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Axes {
                axes: TabletToolAxes {
                    pressure: Some(0.5),
                    tilt_y: Some(12.0),
                    distance: Some(0.2),
                    rotation: Some(42.0),
                    slider: Some(-0.25),
                    wheel: Some(TabletToolWheel {
                        degrees: 15.0,
                        clicks: 1,
                    }),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Tip { down: true },
            DesktopTabletChange::Button {
                button: 0x14b,
                state: DesktopPointerButtonState::Pressed,
            },
            DesktopTabletChange::Button {
                button: 0x14b,
                state: DesktopPointerButtonState::Released,
            },
            DesktopTabletChange::Tip { down: false },
            DesktopTabletChange::ProximityOut,
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut native);
    let events = native
        .state
        .tablet_probe
        .events
        .iter()
        .map(|(_, event)| event)
        .collect::<Vec<_>>();
    let pressure = events
        .iter()
        .position(|event| **event == TabletProbeChange::Pressure(32768))
        .unwrap();
    let tilt = events
        .iter()
        .position(|event| **event == TabletProbeChange::Tilt(4.0, 12.0))
        .unwrap();
    let down = events
        .iter()
        .position(|event| matches!(event, TabletProbeChange::Down(_)))
        .unwrap();
    let press = events
        .iter()
        .position(|event| {
            matches!(
                event,
                TabletProbeChange::Button {
                    button: 0x14b,
                    pressed: true,
                    ..
                }
            )
        })
        .unwrap();
    let release = events
        .iter()
        .position(|event| {
            matches!(
                event,
                TabletProbeChange::Button {
                    button: 0x14b,
                    pressed: false,
                    ..
                }
            )
        })
        .unwrap();
    let up = events
        .iter()
        .position(|event| **event == TabletProbeChange::Up)
        .unwrap();
    assert!(pressure < down && tilt < down && down < press && press < release && release < up);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TabletProbeChange::Position(..))),
        "pressure-only sample invented position change"
    );
    assert!(
        !native
            .state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::Button { .. })),
        "native tablet stroke duplicated through wl_pointer"
    );
}

#[test]
fn an_unaware_client_gets_one_navigation_click_and_removal_ends_its_holds() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (device, _) = tools(&mut session);
    let (mut client, _) = session.open_window("Navigation pen", (600, 400));
    let position = normalized(&session, session.window_center_titled("Navigation pen"));
    client.forget_events(&mut session);
    let intents = session.runtime.wayland.recent_user_intents.len();
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(position),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Tip { down: true },
            DesktopTabletChange::Tip { down: false },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut client);
    assert_eq!(
        session.runtime.wayland.recent_user_intents.len(),
        intents + 1,
        "one physical tip press minted more than one intent receipt"
    );
    assert_eq!(client.buttons_for(272), [true, false]);
    client.forget_events(&mut session);
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Tip { down: true },
            DesktopTabletChange::Frame,
        ],
    );
    session.unplug("pen-device");
    session.roundtrip(&mut client);
    assert!(client.has_button(272, false));
    client.forget_events(&mut session);
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Tip { down: false },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut client);
    assert!(!client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::Button { .. })));
}

#[test]
fn tablet_selected_output_uses_the_existing_rotation_mirror_and_active_area_maps() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1280, 800),
    ]);
    let (device, _) = tools(&mut session);
    let mut displays = session
        .runtime
        .wayland
        .desktop_displays
        .iter()
        .enumerate()
        .map(|(index, display)| DisplayConfiguration {
            adaptive_sync: Default::default(),
            name: display.name.clone(),
            enabled: true,
            x: if index == 0 { 0 } else { 1280 },
            y: 0,
            mode: display.mode,
            scale_percent: 100,
            primary: index == 0,
            orientation: if index == 0 {
                DisplayOrientation::Landscape
            } else {
                DisplayOrientation::Portrait
            },
            mirror_of: None,
        })
        .collect::<Vec<_>>();
    session
        .runtime
        .apply_display_configuration(&displays)
        .unwrap();
    session.settle();
    let serial = session.runtime.tablets.inventory.serial;
    session
        .runtime
        .configure_tablet_input(TabletInputAction::Configure {
            request: 1,
            serial,
            configurations: vec![TabletDeviceConfiguration {
                device,
                settings: TabletSettings {
                    output: Some(TabletOutput::Display {
                        name: "Virtual-2".into(),
                    }),
                    active_area: Some(TabletArea {
                        x: 0.2,
                        y: 0.1,
                        width: 0.6,
                        height: 0.8,
                    }),
                    preserve_aspect: Some(false),
                    ..Default::default()
                },
            }],
        })
        .unwrap();
    session.settle_input();
    assert!(session.runtime.tablets.inventory.serial > serial);
    assert_eq!(session.runtime.tablets.inventory.tools.len(), 3);
    let configured = &session.runtime.tablets.inventory.devices[0].configured;
    assert_eq!(
        configured.output,
        Some(TabletOutput::Display {
            name: "Virtual-2".into()
        })
    );
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(Point { x: 0.35, y: 0.7 }),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Frame,
        ],
    );
    let point = session.runtime.model.pointer();
    assert!(
        (point.x - 1880.0).abs() < 0.001 && (point.y - 960.0).abs() < 0.001,
        "wrong selected-output/rotation map: {point:?}"
    );
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::ProximityOut,
            DesktopTabletChange::Frame,
        ],
    );
    displays[1].x = 0;
    displays[1].mirror_of = Some("Virtual-1".into());
    session
        .runtime
        .apply_display_configuration(&displays)
        .unwrap();
    session.settle();
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(Point { x: 0.5, y: 0.5 }),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Frame,
        ],
    );
    let point = session.runtime.model.pointer();
    assert!(
        (point.x - 640.0).abs() < 0.001 && (point.y - 400.0).abs() < 0.001,
        "wrong mirror center: {point:?}"
    );
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Axes {
                axes: TabletToolAxes {
                    position: Some(Point { x: 0.26, y: 0.5 }),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Frame,
        ],
    );
    assert_eq!(
        session.runtime.model.pointer(),
        point,
        "rich hover in the mirror letterbox invented a border stroke"
    );
}

#[test]
fn pen_button_aliases_and_area_exit_balance_holds_without_reentry_strokes() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (device, _) = tools(&mut session);
    let mut native = session.connect();
    native.create_window(&mut session, "Pen lifetime", (600, 400), None);
    native.bind_tablets(&mut session);
    let serial = session.runtime.tablets.inventory.serial;
    session
        .runtime
        .configure_tablet_input(TabletInputAction::Configure {
            request: 1,
            serial,
            configurations: vec![TabletDeviceConfiguration {
                device,
                settings: TabletSettings {
                    buttons: Some(vec![
                        TabletButtonBinding {
                            from: 0x14b,
                            to: Some(0x110),
                        },
                        TabletButtonBinding {
                            from: 0x14c,
                            to: Some(0x110),
                        },
                    ]),
                    pressure_curve: Some(TabletPressureCurve { gamma: 2.0 }),
                    ..Default::default()
                },
            }],
        })
        .unwrap();
    session.settle_input();
    assert!(session.runtime.tablets.inventory.serial > serial);
    assert_eq!(session.runtime.tablets.inventory.tools.len(), 3);
    let configured = &session.runtime.tablets.inventory.devices[0].configured;
    assert_eq!(
        configured.pressure_curve,
        Some(TabletPressureCurve { gamma: 2.0 })
    );
    assert_eq!(configured.buttons.as_ref().unwrap().len(), 2);
    let position = normalized(&session, session.window_center_titled("Pen lifetime"));
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(position),
                    pressure: Some(0.5),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Tip { down: true },
        ],
    );
    session.roundtrip(&mut native);
    assert!(native
        .state
        .tablet_probe
        .events
        .iter()
        .any(|(_, event)| *event == TabletProbeChange::Pressure(16384)));
    native.state.tablet_probe.events.clear();
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Button {
                button: 0x14b,
                state: DesktopPointerButtonState::Pressed,
            },
            DesktopTabletChange::Button {
                button: 0x14c,
                state: DesktopPointerButtonState::Pressed,
            },
            DesktopTabletChange::Button {
                button: 0x14b,
                state: DesktopPointerButtonState::Released,
            },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut native);
    let buttons = native
        .state
        .tablet_probe
        .events
        .iter()
        .filter_map(|(_, event)| match event {
            TabletProbeChange::Button {
                button: 0x110,
                pressed,
                ..
            } => Some(*pressed),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(buttons, [true]);
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Axes {
                axes: TabletToolAxes {
                    position: Some(Point {
                        x: -0.1,
                        y: position.y,
                    }),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut native);
    assert!(native
        .state
        .tablet_probe
        .events
        .iter()
        .any(|(_, event)| *event == TabletProbeChange::Up));
    assert!(native
        .state
        .tablet_probe
        .events
        .iter()
        .any(|(_, event)| matches!(
            event,
            TabletProbeChange::Button {
                button: 0x110,
                pressed: false,
                ..
            }
        )));
    native.state.tablet_probe.events.clear();
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Axes {
                axes: TabletToolAxes {
                    position: Some(position),
                    pressure: Some(0.8),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut native);
    assert!(
        native.state.tablet_probe.events.is_empty(),
        "tip-down reentry started another stroke"
    );
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Tip { down: false },
            DesktopTabletChange::Axes {
                axes: TabletToolAxes {
                    position: Some(position),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Tip { down: true },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut native);
    assert!(native
        .state
        .tablet_probe
        .events
        .iter()
        .any(|(_, event)| matches!(event, TabletProbeChange::Down(_))));
    native.state.tablet_probe.events.clear();
    session
        .runtime
        .cancel_tablets(None, InputCancelReason::ProtectionChanged);
    session.roundtrip(&mut native);
    assert!(native
        .state
        .tablet_probe
        .events
        .iter()
        .any(|(_, event)| *event == TabletProbeChange::Up));
    native.state.tablet_probe.events.clear();
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Axes {
                axes: TabletToolAxes {
                    position: Some(position),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Tip { down: true },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut native);
    assert!(
        native.state.tablet_probe.events.is_empty(),
        "protected pen resumed its old client stream"
    );
}

#[test]
fn nonunique_tool_cursor_requests_keep_identity_and_reject_an_old_proximity_serial() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (device, _) = tools(&mut session);
    let mut native = session.connect();
    native.create_window(&mut session, "Pen cursors", (600, 400), None);
    native.bind_tablets(&mut session);
    let point = normalized(&session, session.window_center_titled("Pen cursors"));
    let enter = |session: &mut HeadlessSession, tool| {
        tablet(
            session,
            device,
            tool,
            vec![
                DesktopTabletChange::ProximityIn {
                    axes: TabletToolAxes {
                        position: Some(point),
                        ..Default::default()
                    },
                },
                DesktopTabletChange::Frame,
            ],
        )
    };
    enter(&mut session, 1);
    session.roundtrip(&mut native);
    let (first, serial1) = native
        .state
        .tablet_probe
        .events
        .iter()
        .find_map(|(id, event)| match event {
            TabletProbeChange::ProximityIn { serial, .. } => Some((*id, *serial)),
            _ => None,
        })
        .unwrap();
    native.state.tablet_probe.events.clear();
    enter(&mut session, 2);
    session.roundtrip(&mut native);
    let (second, serial2) = native
        .state
        .tablet_probe
        .events
        .iter()
        .find_map(|(id, event)| match event {
            TabletProbeChange::ProximityIn { serial, .. } => Some((*id, *serial)),
            _ => None,
        })
        .unwrap();
    assert_ne!(first, second);
    native.tablet_cursor_shape(&mut session, second, serial2, ProbeCursorShape::Crosshair);
    assert_eq!(
        session.runtime.wayland.pointer_cursor,
        PointerCursor::Crosshair
    );
    native.tablet_cursor(&mut session, first, serial1);
    assert_eq!(
        session.runtime.wayland.pointer_cursor,
        PointerCursor::Crosshair,
        "inactive zero-ID pen changed active cursor"
    );
    tablet(
        &mut session,
        device,
        2,
        vec![
            DesktopTabletChange::ProximityOut,
            DesktopTabletChange::Frame,
        ],
    );
    native.state.tablet_probe.events.clear();
    enter(&mut session, 2);
    session.roundtrip(&mut native);
    let serial3 = native
        .state
        .tablet_probe
        .events
        .iter()
        .find_map(|(_, event)| match event {
            TabletProbeChange::ProximityIn { serial, .. } => Some(*serial),
            _ => None,
        })
        .unwrap();
    assert_ne!(serial2, serial3);
    native.tablet_cursor_shape(&mut session, second, serial3, ProbeCursorShape::Crosshair);
    native.tablet_cursor(&mut session, second, serial2);
    assert_eq!(
        session.runtime.wayland.pointer_cursor,
        PointerCursor::Crosshair,
        "stale proximity serial changed cursor"
    );
}

/// Give two protocol surfaces disjoint content without making placement policy
/// part of a tablet-protocol regression.
fn separate_windows(session: &mut HeadlessSession, first: u64, second: u64) {
    let mut state = session.runtime.wayland.desktop_snapshot();
    for (id, x) in [(first, 40), (second, 740)] {
        let window = state
            .windows
            .iter_mut()
            .find(|window| window.id == id)
            .unwrap();
        window.rectangle.x = x;
        window.rectangle.y = 100;
    }
    session.runtime.apply_desktop_state(&state);
}

#[test]
fn pen_hover_changes_protocol_surface_but_tip_and_button_gestures_keep_their_capture() {
    use ::wayland_client::Proxy;
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (device, _) = tools(&mut session);
    let mut native = session.connect();
    let a = native.create_window(&mut session, "Hover A", (300, 300), None);
    let b = native.create_window(&mut session, "Hover B", (300, 300), None);
    native.bind_tablets(&mut session);
    let a_id = session.window_id("Hover A");
    let b_id = session.window_id("Hover B");
    separate_windows(&mut session, a_id, b_id);
    let a_point = normalized(&session, session.window_center(a_id));
    let b_point = normalized(&session, session.window_center(b_id));
    let a_surface = native.window_surface(a).id().protocol_id();
    let b_surface = native.window_surface(b).id().protocol_id();
    let axes = |position| TabletToolAxes {
        position: Some(position),
        ..Default::default()
    };
    tablet(
        &mut session,
        device,
        1,
        vec![DesktopTabletChange::ProximityIn {
            axes: TabletToolAxes {
                pressure: Some(0.25),
                tilt_x: Some(7.0),
                ..axes(a_point)
            },
        }],
    );
    session.roundtrip(&mut native);
    assert!(native.state.tablet_probe.events.iter().any(|(_, event)|
        matches!(event, TabletProbeChange::ProximityIn { surface, .. } if *surface == a_surface)));
    native.state.tablet_probe.events.clear();
    native.forget_events(&mut session);
    tablet(
        &mut session,
        device,
        1,
        vec![DesktopTabletChange::Axes {
            axes: axes(b_point),
        }],
    );
    session.roundtrip(&mut native);
    let events = &native.state.tablet_probe.events;
    let out = events
        .iter()
        .position(|(_, event)| *event == TabletProbeChange::ProximityOut)
        .unwrap();
    let enter = events.iter().position(|(_, event)|
        matches!(event, TabletProbeChange::ProximityIn { surface, .. } if *surface == b_surface)).unwrap();
    assert!(
        out < enter,
        "hover did not leave A before entering B: {events:?}"
    );
    assert!(events
        .iter()
        .any(|(_, event)| *event == TabletProbeChange::Pressure(16384)));
    assert!(events
        .iter()
        .any(|(_, event)| *event == TabletProbeChange::Tilt(7.0, 0.0)));
    native.state.tablet_probe.events.clear();
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Tip { down: true },
            DesktopTabletChange::Axes {
                axes: axes(a_point),
            },
            DesktopTabletChange::Tip { down: false },
        ],
    );
    session.roundtrip(&mut native);
    let events = &native.state.tablet_probe.events;
    assert!(events
        .iter()
        .any(|(_, event)| matches!(event, TabletProbeChange::Down(_))));
    assert!(events
        .iter()
        .any(|(_, event)| *event == TabletProbeChange::Up));
    assert!(!events.iter().any(|(_, event)| matches!(
        event,
        TabletProbeChange::ProximityOut | TabletProbeChange::ProximityIn { .. }
    )));
    native.state.tablet_probe.events.clear();
    tablet(
        &mut session,
        device,
        1,
        vec![DesktopTabletChange::Axes {
            axes: axes(a_point),
        }],
    );
    session.roundtrip(&mut native);
    assert!(native.state.tablet_probe.events.iter().any(|(_, event)|
        matches!(event, TabletProbeChange::ProximityIn { surface, .. } if *surface == a_surface)));
    native.state.tablet_probe.events.clear();
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Button {
                button: 0x14b,
                state: DesktopPointerButtonState::Pressed,
            },
            DesktopTabletChange::Axes {
                axes: axes(b_point),
            },
            DesktopTabletChange::Button {
                button: 0x14b,
                state: DesktopPointerButtonState::Released,
            },
        ],
    );
    session.roundtrip(&mut native);
    assert!(!native
        .state
        .tablet_probe
        .events
        .iter()
        .any(|(_, event)| matches!(
            event,
            TabletProbeChange::ProximityOut | TabletProbeChange::ProximityIn { .. }
        )));
    native.state.tablet_probe.events.clear();
    tablet(
        &mut session,
        device,
        1,
        vec![DesktopTabletChange::Axes {
            axes: axes(b_point),
        }],
    );
    session.roundtrip(&mut native);
    assert!(native.state.tablet_probe.events.iter().any(|(_, event)|
        matches!(event, TabletProbeChange::ProximityIn { surface, .. } if *surface == b_surface)));
    assert!(
        !native
            .state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::Button { .. })),
        "rich tool also generated a pointer stroke"
    );
}

#[test]
fn native_touch_down_focuses_its_window_and_its_own_focus_change_keeps_the_contact() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.plug("touch-focus", &VirtualDevice::touch("Touch focus"));
    let device = session.virtual_seat().connections["touch-focus"];
    let mut client = session.connect();
    let first = client.create_window(&mut session, "Touch focus A", (300, 300), None);
    client.create_window(&mut session, "Touch focus B", (300, 300), None);
    let a = session.window_id("Touch focus A");
    let b = session.window_id("Touch focus B");
    separate_windows(&mut session, a, b);
    session.click_window(b);
    client.forget_events(&mut session);
    let position = session.window_center(a);
    let (time, source_time) = session.input_time();
    session.inject_frame(vec![
        InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(InputMessage::TouchDown {
                slot: Some(0).into(),
                position,
                time,
                press_sequence: session.runtime.wayland.physical_activity.number_press(),
            }),
        },
        InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(InputMessage::TouchFrame),
        },
    ]);
    session.roundtrip(&mut client);
    let contact = client
        .state
        .events
        .iter()
        .find_map(|event| match event {
            ProbeEvent::TouchDown { window, id, .. } if *window == first => Some(*id),
            _ => None,
        })
        .expect("native Down did not reach A");
    assert!(
        client
            .state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::KeyboardEnter { window } if *window == first)),
        "native direct contact did not focus A"
    );
    assert!(!client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::TouchCancel)));
    client.forget_events(&mut session);
    session.inject_frame(vec![
        InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(InputMessage::TouchUp {
                slot: Some(0).into(),
                time,
            }),
        },
        InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(InputMessage::TouchFrame),
        },
    ]);
    session.roundtrip(&mut client);
    assert!(client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::TouchUp { id, .. } if *id == contact)));
    assert!(!client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::TouchCancel | ProbeEvent::Button { .. })));
}

#[test]
fn fallback_pen_grabs_end_before_a_real_mouse_gesture_and_do_not_join_an_existing_mouse_hold() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (device, _) = tools(&mut session);
    let mut client = session.connect();
    let a = client.create_window(&mut session, "Fallback A", (300, 300), None);
    let b = client.create_window(&mut session, "Mouse B", (300, 300), None);
    let a_id = session.window_id("Fallback A");
    let b_id = session.window_id("Mouse B");
    separate_windows(&mut session, a_id, b_id);
    let a_point = session.window_center(a_id);
    let b_point = session.window_center(b_id);
    let normalized_a = normalized(&session, a_point);
    let normalized_b = normalized(&session, b_point);
    client.forget_events(&mut session);
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(normalized_a),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Tip { down: true },
        ],
    );
    session.roundtrip(&mut client);
    assert!(client.pointer_at(a).is_some());
    session.move_pointer(b_point);
    session.click(b_point);
    session.roundtrip(&mut client);
    assert!(
        client.pointer_at(b).is_some(),
        "pen compatibility grab retained the real mouse"
    );
    assert_eq!(
        client
            .state
            .events
            .iter()
            .filter_map(|event| match event {
                ProbeEvent::Button {
                    button: 272,
                    pressed,
                    ..
                } => Some(*pressed),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [true, false, true, false]
    );
    client.forget_events(&mut session);
    tablet(
        &mut session,
        device,
        1,
        vec![DesktopTabletChange::Tip { down: false }],
    );
    session.roundtrip(&mut client);
    assert!(!client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::Button { .. })));
    session.pointer_button(272, true);
    client.forget_events(&mut session);
    tablet(
        &mut session,
        device,
        2,
        vec![
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(normalized_b),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Tip { down: true },
            DesktopTabletChange::Tip { down: false },
        ],
    );
    session.roundtrip(&mut client);
    assert!(
        !client
            .state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::Button { .. })),
        "pen joined an existing physical mouse hold"
    );
    session.pointer_button(272, false);
}

#[test]
fn native_barrel_focus_and_intent_follow_one_effective_mapped_press_for_a_rich_client() {
    seeddesk_test_seal::seal_test!();
    rich_barrel_focus_case(true);
}

#[test]
fn fallback_barrel_focus_and_intent_follow_one_effective_mapped_press() {
    seeddesk_test_seal::seal_test!();
    rich_barrel_focus_case(false);
}

fn rich_barrel_focus_case(rich: bool) {
    let mut session = start();
    let (device, _) = tools(&mut session);
    let mut client = session.connect();
    let a = client.create_window(&mut session, "Barrel A", (300, 300), None);
    client.create_window(&mut session, "Barrel B", (300, 300), None);
    if rich {
        client.bind_tablets(&mut session);
    }
    let a_id = session.window_id("Barrel A");
    let b_id = session.window_id("Barrel B");
    separate_windows(&mut session, a_id, b_id);
    let serial = session.runtime.tablets.inventory.serial;
    session
        .runtime
        .configure_tablet_input(TabletInputAction::Configure {
            request: 1,
            serial,
            configurations: vec![TabletDeviceConfiguration {
                device,
                settings: TabletSettings {
                    buttons: Some(vec![
                        TabletButtonBinding {
                            from: 0x14b,
                            to: Some(273),
                        },
                        TabletButtonBinding {
                            from: 0x14c,
                            to: Some(273),
                        },
                        TabletButtonBinding {
                            from: 0x14d,
                            to: None,
                        },
                    ]),
                    ..Default::default()
                },
            }],
        })
        .unwrap();
    session.settle_input();
    assert!(session.runtime.tablets.inventory.serial > serial);
    assert_eq!(session.runtime.tablets.inventory.tools.len(), 3);
    let configured = &session.runtime.tablets.inventory.devices[0].configured;
    assert_eq!(configured.buttons.as_ref().unwrap().len(), 3);
    session.click_window(b_id);
    client.forget_events(&mut session);
    client.state.tablet_probe.events.clear();
    let intents = session.runtime.wayland.recent_user_intents.len();
    session.runtime.headless_input_events = Some(Vec::new());
    let point = normalized(&session, session.window_center(a_id));
    let button = |button, pressed| DesktopTabletChange::Button {
        button,
        state: if pressed {
            DesktopPointerButtonState::Pressed
        } else {
            DesktopPointerButtonState::Released
        },
    };
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(point),
                    ..Default::default()
                },
            },
            button(0x14d, true),
            button(0x14d, false),
        ],
    );
    session.roundtrip(&mut client);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(b_id),
        "disabled barrel mapping focused a client"
    );
    assert_eq!(session.runtime.wayland.recent_user_intents.len(), intents);
    tablet(
        &mut session,
        device,
        1,
        vec![
            button(0x14b, true),
            button(0x14c, true),
            button(0x14b, false),
            button(0x14c, false),
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut client);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(a_id),
        "barrel press did not focus its captured client"
    );
    assert!(client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::KeyboardEnter { window } if *window == a)));
    assert_eq!(
        session.runtime.wayland.recent_user_intents.len(),
        intents + 1,
        "aliased buttons minted more than one effective press receipt"
    );
    let contacts = session
        .runtime
        .headless_input_events
        .as_ref()
        .unwrap()
        .iter()
        .filter(|event| {
            matches!(event, InputAdmission::ClientContact {
                window, source: DirectInputSource::Tablet { device: source, tool: 1 }, ..
            } if *window == a_id && *source == device)
        })
        .count();
    assert_eq!(
        contacts, 1,
        "one logical barrel press emitted multiple focus facts"
    );
    let pointer = client
        .state
        .events
        .iter()
        .filter_map(|event| match event {
            ProbeEvent::Button {
                button: 273,
                pressed,
                ..
            } => Some(*pressed),
            _ => None,
        })
        .collect::<Vec<_>>();
    let pen = client
        .state
        .tablet_probe
        .events
        .iter()
        .filter_map(|(_, event)| match event {
            TabletProbeChange::Button {
                button: 273,
                pressed,
                ..
            } => Some(*pressed),
            _ => None,
        })
        .collect::<Vec<_>>();
    if rich {
        assert_eq!(pen, [true, false]);
        assert!(
            pointer.is_empty(),
            "rich barrel also generated a pointer press"
        );
    } else {
        assert_eq!(pointer, [true, false]);
        assert!(pen.is_empty());
    }
}

fn input_callbacks(session: &mut HeadlessSession) -> Vec<InputAdmission> {
    std::mem::take(session.runtime.headless_input_events.as_mut().unwrap())
}

#[test]
fn generation_callbacks_complete_each_source_transition_while_physical_modifiers_stay_held() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.key(42, true);
    session.settle_input();
    let target = lease(&mut session);
    assert_eq!(target.target, KeyInputTarget::Generation);
    session.runtime.headless_input_events = Some(Vec::new());
    virtual_key(&mut session, 1, target, 42, true).unwrap();
    virtual_key(&mut session, 1, target, 42, true).unwrap(); // same-source duplicate
    virtual_key(&mut session, 2, target, 42, true).unwrap();
    virtual_key(&mut session, 1, target, 42, false).unwrap();
    virtual_key(&mut session, 2, target, 42, false).unwrap();
    for source in [1, 2, 2] {
        session
            .runtime
            .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source })
            .unwrap();
    }
    session.settle();
    let callbacks = input_callbacks(&mut session);
    let keys = callbacks
        .iter()
        .filter_map(|event| match event {
            InputAdmission::VirtualKey {
                source,
                state,
                modifiers,
                target: delivered,
                ..
            } => {
                assert_eq!(*delivered, target);
                assert!(modifiers.shift, "synthetic release cleared physical Shift");
                Some((*source, *state))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            (1, ShortcutKeyState::Pressed),
            (2, ShortcutKeyState::Pressed),
            (1, ShortcutKeyState::Released),
            (2, ShortcutKeyState::Released)
        ]
    );
    assert_eq!(
        callbacks
            .iter()
            .filter_map(|event| match event {
                InputAdmission::VirtualSourceEnded { source, .. } => Some(*source),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    session.key(42, false);
    session.settle_input();
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    input_callbacks(&mut session);
    // A closed tap completes even while a physical source owns the same code.
    session.key(30, true);
    session.settle_input();
    input_callbacks(&mut session);
    virtual_key(&mut session, 3, target, 30, true).unwrap();
    virtual_key(&mut session, 3, target, 30, false).unwrap();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 3 })
        .unwrap();
    session.settle();
    let callbacks = input_callbacks(&mut session);
    assert!(matches!(
        callbacks.as_slice(),
        [
            InputAdmission::VirtualKey {
                source: 3,
                code: 30,
                state: ShortcutKeyState::Pressed,
                ..
            },
            InputAdmission::VirtualKey {
                source: 3,
                code: 30,
                state: ShortcutKeyState::Released,
                ..
            },
            InputAdmission::VirtualSourceEnded { source: 3, .. },
        ]
    ));
    session.key(30, false);
    session.settle_input();
    input_callbacks(&mut session);
    // Cancellation is an Ended fact, never an ordinary Super release gesture.
    virtual_key(&mut session, 4, target, 125, true).unwrap();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 4 })
        .unwrap();
    session.settle();
    let callbacks = input_callbacks(&mut session);
    assert!(matches!(
        callbacks.as_slice(),
        [
            InputAdmission::VirtualKey {
                source: 4,
                code: 125,
                state: ShortcutKeyState::Pressed,
                ..
            },
            InputAdmission::VirtualSourceEnded { source: 4, .. }
        ]
    ));
    assert!(!session.runtime.wayland.keyboard.modifier_state().logo);
}

#[test]
fn physical_callbacks_complete_down_and_up_while_a_virtual_source_holds_the_code() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let target = lease(&mut session);
    session.runtime.headless_input_events = Some(Vec::new());
    virtual_key(&mut session, 1, target, 30, true).unwrap();
    session.settle();
    input_callbacks(&mut session);
    session.key(30, true);
    session.settle_input();
    session.key(30, false);
    session.settle_input();
    let callbacks = input_callbacks(&mut session);
    assert!(matches!(
        callbacks.as_slice(),
        [
            InputAdmission::PhysicalKey {
                code: 30,
                state: ShortcutKeyState::Pressed,
                ..
            },
            InputAdmission::PhysicalKey {
                code: 30,
                state: ShortcutKeyState::Released,
                ..
            },
        ]
    ));
    assert!(session
        .runtime
        .wayland
        .keyboard
        .pressed_keys()
        .contains(&Keycode::new(38)));
    virtual_key(&mut session, 1, target, 30, false).unwrap();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 1 })
        .unwrap();
    session.settle();
    assert!(!session
        .runtime
        .wayland
        .keyboard
        .pressed_keys()
        .contains(&Keycode::new(38)));
}

#[test]
fn canceling_a_virtual_source_keeps_the_complete_physical_cohold_and_callback() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let target = lease(&mut session);
    session.runtime.headless_input_events = Some(Vec::new());
    virtual_key(&mut session, 1, target, 42, true).unwrap();
    session.settle();
    input_callbacks(&mut session);
    session.key(42, true);
    session.settle_input();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 1 })
        .unwrap();
    session.settle();
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    assert!(session
        .runtime
        .input_routing
        .physical
        .contains(&Keycode::new(50)));
    session.key(42, false);
    session.settle_input();
    let callbacks = input_callbacks(&mut session);
    assert!(matches!(
        callbacks.as_slice(),
        [
            InputAdmission::PhysicalKey {
                code: 42,
                state: ShortcutKeyState::Pressed,
                modifiers: ShortcutModifiers { shift: true, .. }
            },
            InputAdmission::VirtualSourceEnded { source: 1, .. },
            InputAdmission::PhysicalKey {
                code: 42,
                state: ShortcutKeyState::Released,
                modifiers: ShortcutModifiers { shift: false, .. }
            },
        ]
    ));
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
}

#[test]
fn coheld_physical_notifications_never_duplicate_native_keys_or_mint_virtual_intent() {
    seeddesk_test_seal::seal_test!();
    coheld_native_case(true);
}

#[test]
fn physical_first_cohold_never_duplicates_native_keys_or_mints_virtual_intent() {
    seeddesk_test_seal::seal_test!();
    coheld_native_case(false);
}

fn coheld_native_case(virtual_first: bool) {
    let mut session = start();
    let (mut client, _) = session.open_window("Cohold target", (600, 400));
    session.click_window_titled("Cohold target");
    client.forget_events(&mut session);
    let target = lease(&mut session);
    assert!(matches!(target.target, KeyInputTarget::Window { .. }));
    let intents = session.runtime.wayland.recent_user_intents.len();
    session.runtime.headless_input_events = Some(Vec::new());
    if virtual_first {
        virtual_key(&mut session, 1, target, 30, true).unwrap();
        session.key(30, true);
    } else {
        session.key(30, true);
        virtual_key(&mut session, 1, target, 30, true).unwrap();
    }
    session.settle_input();
    session.key(30, false);
    session.settle_input();
    session.roundtrip(&mut client);
    let keys = |client: &Probe| {
        client
            .state
            .events
            .iter()
            .filter_map(|event| match event {
                ProbeEvent::Key {
                    key: 30, pressed, ..
                } => Some(*pressed),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        keys(&client),
        [true],
        "cohold sent a duplicate Down or early Up"
    );
    let callbacks = input_callbacks(&mut session);
    assert_eq!(
        callbacks
            .iter()
            .filter_map(|event| match event {
                InputAdmission::PhysicalKey {
                    code: 30, state, ..
                } => Some(*state),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [ShortcutKeyState::Pressed, ShortcutKeyState::Released]
    );
    assert_eq!(
        session.runtime.wayland.recent_user_intents.len(),
        intents + usize::from(!virtual_first),
        "suppressed native transition minted physical intent"
    );
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 1 })
        .unwrap();
    session.roundtrip(&mut client);
    assert_eq!(keys(&client), [true, false]);
    assert_eq!(
        session.runtime.wayland.recent_user_intents.len(),
        intents + usize::from(!virtual_first)
    );
}

#[test]
fn empty_virtual_source_bindings_stay_bounded_until_their_explicit_cleanup() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let target = lease(&mut session);
    for source in 1..=MAX_VIRTUAL_KEY_SOURCES as u64 {
        virtual_key(&mut session, source, target, 42, true).unwrap();
        virtual_key(&mut session, source, target, 42, false).unwrap();
        session.settle();
    }
    let extra = MAX_VIRTUAL_KEY_SOURCES as u64 + 1;
    assert!(virtual_key(&mut session, extra, target, 42, true).is_err());
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 1 })
        .unwrap();
    session.settle();
    virtual_key(&mut session, extra, target, 42, true).unwrap();
    session.runtime.retire_virtual_input();
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
}

#[test]
fn tablet_refusals_after_output_disappearance_and_service_loss_complete_the_original_request() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1024, 768),
    ]);
    let (device, _) = tools(&mut session);
    let request = TabletInputAction::Configure {
        request: 77,
        serial: session.runtime.tablets.inventory.serial,
        configurations: vec![TabletDeviceConfiguration {
            device,
            settings: TabletSettings {
                output: Some(TabletOutput::Display {
                    name: "Virtual-2".into(),
                }),
                ..Default::default()
            },
        }],
    };
    request.validate().unwrap();
    let index = *session
        .runtime
        .virtual_outputs
        .iter()
        .find(|(_, output)| output.output.name() == "Virtual-2")
        .unwrap()
        .0;
    let retired = session.runtime.virtual_outputs.remove(&index).unwrap();
    if let Some(global) = retired.global.clone() {
        session
            .runtime
            .wayland
            .display_handle
            .remove_global::<WaylandState>(global);
    }
    drop(retired);
    session.runtime.rebuild_output_layout().unwrap();
    session.settle();
    let before = session.runtime.tablets.inventory.clone();
    let commands = session.virtual_seat().commands;
    session.runtime.headless_input_events = Some(Vec::new());
    session.runtime.configure_tablet_input(request).unwrap();
    assert_eq!(
        session.virtual_seat().commands,
        commands,
        "refused configuration reached the input owner"
    );
    session.settle();
    let events = input_callbacks(&mut session);
    assert!(matches!(events.as_slice(), [InputAdmission::TabletDevices {
        request: Some(77), serial, outcome: Some(TabletConfigurationOutcome::InvalidConfiguration),
        valid: true, error_present: true,
    }] if *serial == before.serial));
    assert_eq!(session.runtime.tablets.inventory, before);
    assert!(session
        .runtime
        .configure_tablet_input(TabletInputAction::Query { request: 0 })
        .is_err());
    assert!(session
        .runtime
        .headless_input_events
        .as_ref()
        .unwrap()
        .is_empty());
    session.runtime.stop_input();
    session
        .runtime
        .configure_tablet_input(TabletInputAction::Query { request: 78 })
        .unwrap();
    session.settle();
    let events = input_callbacks(&mut session);
    assert!(matches!(events.as_slice(), [InputAdmission::TabletDevices {
        request: Some(78), serial, outcome: Some(TabletConfigurationOutcome::ApplyFailed),
        valid: true, error_present: true,
    }] if *serial == before.serial));
    assert_eq!(session.runtime.tablets.inventory, before);
}

#[test]
fn every_request_snapshot_reads_accepted_modifiers_without_waiting_for_a_loop_refresh() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    // Exercise the accepted seat state, rather than assigning protocol facts.
    // No loop or input-state cache refresh occurs between mutation and snapshot.
    for (ctrl, alt, shift, logo, level_three, level_five) in [
        (true, false, true, false, false, false),
        (false, true, false, true, true, false),
        (false, false, false, false, false, true),
        (false, false, false, false, false, false),
    ] {
        session
            .runtime
            .wayland
            .keyboard
            .set_modifier_state(ModifiersState {
                ctrl,
                alt,
                shift,
                logo,
                iso_level3_shift: level_three,
                iso_level5_shift: level_five,
                ..Default::default()
            });
        let expected = session.runtime.wayland.keyboard.modifier_state();
        assert_eq!(expected.iso_level5_shift, level_five);
        assert_eq!(expected.iso_level3_shift, level_three);
        let (key, _) = session
            .runtime
            .current_key_translation(Keycode::new(38), KeyState::Pressed)
            .unwrap();
        assert_eq!(key.other_modifiers, level_three || level_five);
        let check = |facts: DesktopInputRouting| {
            assert_eq!(
                facts.modifiers,
                ShortcutModifiers {
                    ctrl,
                    alt,
                    shift,
                    logo
                }
            );
            assert_eq!(facts.level_three, level_three);
            assert_eq!(facts.level_five, level_five);
        };
        check(session.runtime.wayland.desktop_snapshot().input_routing);
        check(
            session
                .runtime
                .wayland
                .desktop_snapshot_for_generation()
                .input_routing,
        );
        check(session.runtime.snapshot_for_desktop_request().input_routing);
    }
}

#[test]
fn queued_virtual_key_metadata_does_not_replace_current_outgoing_modifier_facts() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let target = lease(&mut session);
    session.runtime.headless_input_events = Some(Vec::new());
    let stopped = session.stop_generation();
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::StateChanged);
    // Actions wait before translation. Neither a later Up nor cleanup can
    // overtake the Press callback and clear its live source authorization.
    virtual_key(&mut session, 1, target, 42, true).unwrap();
    virtual_key(&mut session, 1, target, 42, false).unwrap();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 1 })
        .unwrap();
    assert!(
        !session
            .runtime
            .snapshot_for_desktop_request()
            .input_routing
            .modifiers
            .shift
    );
    assert!(input_callbacks(&mut session).is_empty());
    drop(stopped);
    session.settle();
    let callbacks = input_callbacks(&mut session);
    assert!(matches!(
        callbacks.as_slice(),
        [
            InputAdmission::VirtualKey {
                source: 1,
                state: ShortcutKeyState::Pressed,
                modifiers: ShortcutModifiers { shift: true, .. },
                ..
            },
            InputAdmission::VirtualKey {
                source: 1,
                state: ShortcutKeyState::Released,
                modifiers: ShortcutModifiers { shift: false, .. },
                ..
            },
            InputAdmission::VirtualSourceEnded { source: 1, .. },
        ]
    ));
    let facts = session.runtime.wayland.desktop_snapshot().input_routing;
    assert!(!facts.modifiers.shift);
    assert!(!facts.level_three);
    assert!(!facts.level_five);
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 1 })
        .unwrap();
    session.settle();
}

#[test]
fn slow_physical_acceptance_and_an_osk_cohold_deliver_one_balanced_native_key() {
    seeddesk_test_seal::seal_test!();
    slow_native_case(false);
}

#[test]
fn accepted_slow_physical_key_and_an_osk_cohold_deliver_one_balanced_native_key() {
    seeddesk_test_seal::seal_test!();
    slow_native_case(true);
}

fn slow_native_case(accept_physical: bool) {
    use super::launches::{HeadlessLaunch, StandIn};

    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display().application(StandIn::settings()),
    );
    session.tap(keys::LEFT_META);
    session.type_text("settings");
    let settings = match session.launch_start_menu_entry("Settings") {
        HeadlessLaunch::Started(launch) if launch.application_id == "settings" => launch,
        other => panic!("Settings did not start: {other:?}"),
    };
    let request = serde_json::json!({"service":"accessibility", "version":1,
            "change":{"kind":"slow_keys", "on":true, "delay_ms":300}});
    let call = session.call_desktop_service_as(&settings, &serde_json::to_vec(&request).unwrap());
    let answer: serde_json::Value = serde_json::from_slice(&session.answer(&call)).unwrap();
    assert_eq!(answer["aids"]["slow_keys"], true);
    let (mut client, _) = session.open_window("Delayed cohold", (600, 400));
    session.click_window_titled("Delayed cohold");
    client.forget_events(&mut session);
    let target = lease(&mut session);
    let intents = session.runtime.wayland.recent_user_intents.len();
    session.key(30, true);
    session.roundtrip(&mut client);
    assert!(
        client.keys().is_empty(),
        "slow physical Down was forwarded early"
    );
    virtual_key(&mut session, 1, target, 30, true).unwrap();
    session.roundtrip(&mut client);
    assert_eq!(client.keys(), [(30, true)]);
    if accept_physical {
        session.advance_through_wakes(Duration::from_millis(400));
        session.roundtrip(&mut client);
        assert_eq!(
            client.keys(),
            [(30, true)],
            "DeliverHeldKey duplicated OSK Down"
        );
    }
    session.key(30, false);
    session.roundtrip(&mut client);
    assert_eq!(
        client.keys(),
        [(30, true)],
        "physical Up ended another source's hold"
    );
    assert!(!session
        .runtime
        .wayland
        .intercepted_keys
        .contains_key(&Keycode::new(38)));
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 1 })
        .unwrap();
    session.roundtrip(&mut client);
    assert_eq!(client.keys(), [(30, true), (30, false)]);
    assert_eq!(
        session.runtime.wayland.recent_user_intents.len(),
        intents,
        "OSK or suppressed delayed physical acceptance minted physical evidence"
    );
}

#[test]
fn native_physical_holds_follow_seat_focus_while_osk_leases_end_at_the_old_target() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect();
    client.create_window(&mut session, "Physical A", (500, 400), None);
    let b = client.create_window(&mut session, "Physical B", (500, 400), None);
    let a_id = session.window_id("Physical A");
    let b_id = session.window_id("Physical B");
    separate_windows(&mut session, a_id, b_id);
    session.click_window(a_id);
    session.key(42, true);
    let target = lease(&mut session);
    virtual_key(&mut session, 1, target, 42, true).unwrap();
    client.forget_events(&mut session);
    session.click_window(b_id);
    session.roundtrip(&mut client);
    assert!(client
        .state
        .events
        .contains(&ProbeEvent::KeyboardEnter { window: b }));
    assert_ne!(
        client.modifiers().unwrap().0 & 1,
        0,
        "new native focus lost physical Shift"
    );
    assert!(virtual_key(&mut session, 1, target, 30, true).is_err());
    client.forget_events(&mut session);
    session.key(42, false);
    session.roundtrip(&mut client);
    assert_eq!(client.keys(), [(42, false)]);
    assert_eq!(client.modifiers().unwrap().0 & 1, 0);
}

#[test]
fn a_consumed_physical_up_retires_its_native_hold_before_the_next_osk_press() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, _) = session.open_window("Consumed Up", (600, 400));
    session.click_window_titled("Consumed Up");
    client.forget_events(&mut session);
    session.key(30, true);
    session.roundtrip(&mut client);
    assert_eq!(client.keys(), [(30, true)]);
    let intents = session.runtime.wayland.recent_user_intents.len();
    let code = Keycode::new(38);
    // Supply a consumed policy response at the real post-translation callback
    // seam. Ordinary queued release forwarding cannot fabricate this response.
    for keys in session.runtime.pressed_keys.values_mut() {
        keys.remove(&code);
    }
    assert!(session
        .runtime
        .input_routing
        .physical_transition(code, KeyState::Released));
    let keyboard = session.runtime.wayland.keyboard.clone();
    let modifiers_before = keyboard.modifier_state();
    let (_, mods_changed) = keyboard.input_intercept(
        &mut session.runtime.wayland,
        code,
        KeyState::Released,
        |_, _, _| (),
    );
    let decision = hardware_input::KeyDecision::headless_release(
        code,
        modifiers_before,
        keyboard.modifier_state(),
        mods_changed,
        session.runtime.desktop_work.key_epoch,
    );
    let before = session.runtime.wayland.desktop_snapshot();
    assert!(session.runtime.finish_key_decision(
        &before,
        decision,
        Ok(GenerationAnswer::Key {
            state: before.clone(),
            action: DesktopAction::None,
            consumed: true,
        }),
        &mut Default::default(),
    ));
    session.roundtrip(&mut client);
    assert_eq!(client.keys(), [(30, true), (30, false)]);
    assert!(!session.runtime.wayland.intercepted_keys.contains_key(&code));
    let target = lease(&mut session);
    virtual_key(&mut session, 1, target, 30, true).unwrap();
    virtual_key(&mut session, 1, target, 30, false).unwrap();
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 1 })
        .unwrap();
    session.roundtrip(&mut client);
    assert_eq!(
        client.keys(),
        [(30, true), (30, false), (30, true), (30, false)]
    );
    assert_eq!(
        session.runtime.wayland.recent_user_intents.len(),
        intents,
        "OSK delivery minted a physical press receipt"
    );
}

#[test]
fn unplugged_device_reports_its_lifetime_end_without_requiring_an_active_contact() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.plug("removed-idle-touch", &VirtualDevice::touch("Idle touch"));
    let device = session.virtual_seat().connections["removed-idle-touch"];
    assert_ne!(device, 0);
    session.runtime.headless_input_events = Some(Vec::new());
    session.unplug("removed-idle-touch");
    session.settle_input();
    assert!(input_callbacks(&mut session).contains(&InputAdmission::DeviceRemoved { device }));
}

#[test]
fn queued_closed_caps_and_letter_sources_complete_in_order_before_cleanup() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let target = lease(&mut session);
    assert_eq!(target.target, KeyInputTarget::Generation);
    session.runtime.headless_input_events = Some(Vec::new());
    let stopped = session.stop_generation();
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::StateChanged);
    for (source, code) in [(1, 58), (2, 30)] {
        virtual_key(&mut session, source, target, code, true).unwrap();
        virtual_key(&mut session, source, target, code, false).unwrap();
        session
            .runtime
            .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source })
            .unwrap();
    }
    assert!(!session.runtime.wayland.keyboard.modifier_state().caps_lock);
    assert!(input_callbacks(&mut session).is_empty());
    drop(stopped);
    session.settle();
    let callbacks = input_callbacks(&mut session);
    assert!(matches!(
        callbacks.as_slice(),
        [
            InputAdmission::VirtualKey {
                source: 1,
                code: 58,
                state: ShortcutKeyState::Pressed,
                ..
            },
            InputAdmission::VirtualKey {
                source: 1,
                code: 58,
                state: ShortcutKeyState::Released,
                ..
            },
            InputAdmission::VirtualSourceEnded { source: 1, .. },
            InputAdmission::VirtualKey {
                source: 2,
                code: 30,
                state: ShortcutKeyState::Pressed,
                ..
            },
            InputAdmission::VirtualKey {
                source: 2,
                code: 30,
                state: ShortcutKeyState::Released,
                ..
            },
            InputAdmission::VirtualSourceEnded { source: 2, .. },
        ]
    ));
    assert!(session.runtime.wayland.keyboard.modifier_state().caps_lock);
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn a_retired_lease_drops_queued_virtual_presses_before_any_xkb_transition() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let target = lease(&mut session);
    session.runtime.headless_input_events = Some(Vec::new());
    let stopped = session.stop_generation();
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::StateChanged);
    virtual_key(&mut session, 1, target, 58, true).unwrap();
    virtual_key(&mut session, 1, target, 58, false).unwrap();
    session.runtime.retire_virtual_input();
    session.runtime.refresh_input_routing();
    assert_ne!(lease(&mut session), target);
    drop(stopped);
    session.settle();
    assert!(!session.runtime.wayland.keyboard.modifier_state().caps_lock);
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
    assert!(input_callbacks(&mut session).is_empty());
}

#[test]
fn normal_window_key_requests_reject_sources_the_generation_model_did_not_mint() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, _) = session.open_window("Window source policy", (600, 400));
    session.click_window_titled("Window source policy");
    client.forget_events(&mut session);
    let target = lease(&mut session);
    assert!(matches!(target.target, KeyInputTarget::Window { .. }));
    session.runtime.headless_input_events = Some(Vec::new());
    let intents = session.runtime.wayland.recent_user_intents.len();
    // Exercise the shipped request queue and real generation decision. This
    // invented source is deliberately not a model-authorized keyboard action.
    for state in [ShortcutKeyState::Pressed, ShortcutKeyState::Released] {
        session
            .runtime
            .handle_input_routing(InputRoutingAction::VirtualKey {
                input: VirtualKeyInput {
                    source: 91,
                    origin: VirtualKeyOrigin::Local,
                    target,
                    code: 30,
                    state,
                },
            })
            .unwrap();
    }
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 91 })
        .unwrap();
    session.roundtrip(&mut client);
    assert!(client.keys().is_empty());
    assert_eq!(session.runtime.wayland.recent_user_intents.len(), intents);
    assert!(matches!(
        input_callbacks(&mut session).as_slice(),
        [
            InputAdmission::VirtualKey {
                source: 91,
                state: ShortcutKeyState::Pressed,
                ..
            },
            InputAdmission::VirtualKey {
                source: 91,
                state: ShortcutKeyState::Released,
                ..
            },
            InputAdmission::VirtualSourceEnded { source: 91, .. },
        ]
    ));
}

#[test]
fn a_failed_generation_releases_virtual_native_holds_and_keeps_physical_modifiers() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, _) = session.open_window("Failed source owner", (600, 400));
    session.click_window_titled("Failed source owner");
    session.key(42, true);
    let target = lease(&mut session);
    virtual_key(&mut session, 1, target, 30, true).unwrap();
    client.forget_events(&mut session);
    session.expect_generation_failures();
    let before = session.runtime.wayland.desktop_snapshot();
    session.runtime.desktop_generation_failed(
        &before,
        "headless_source_owner",
        anyhow!("policy owner ended"),
    );
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    assert!(!session
        .runtime
        .wayland
        .keyboard
        .pressed_keys()
        .contains(&Keycode::new(38)));
    session.roundtrip(&mut client);
    assert_eq!(client.keys(), [(30, false)]);
    session.key(42, false);
    session.settle_input();
}

#[test]
fn login_lock_cancels_native_touch_pen_and_virtual_holds_without_post_lock_delivery() {
    seeddesk_test_seal::seal_test!();
    let mut session =
        HeadlessSession::start_with(HeadlessStart::default_display().power_services());
    let (device, _) = tools(&mut session);
    session.plug("lock-touch", &VirtualDevice::touch("Lock contact"));
    let touch = session.virtual_seat().connections["lock-touch"];
    let mut client = session.connect();
    client.create_window(&mut session, "Protected input target", (600, 400), None);
    client.bind_tablets(&mut session);
    let window = session.window_id("Protected input target");
    let position = session.window_center(window);
    session.click(position);
    let target = lease(&mut session);
    virtual_key(&mut session, 1, target, 30, true).unwrap();
    let (time, stamp) = session.input_time();
    session.inject_frame(vec![
        InputMessage::TouchSource {
            device: touch,
            time: stamp,
            input: Box::new(InputMessage::TouchDown {
                slot: Some(7).into(),
                position,
                time,
                press_sequence: session.runtime.wayland.physical_activity.number_press(),
            }),
        },
        InputMessage::TouchSource {
            device: touch,
            time: stamp,
            input: Box::new(InputMessage::TouchFrame),
        },
    ]);
    let pen_position = normalized(&session, position);
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(pen_position),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Tip { down: true },
            DesktopTabletChange::Button {
                button: 0x14b,
                state: DesktopPointerButtonState::Pressed,
            },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut client);
    assert!(client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::TouchDown { .. })));
    assert!(client
        .state
        .tablet_probe
        .events
        .iter()
        .any(|(_, event)| matches!(event, TabletProbeChange::Down(_))));
    client.forget_events(&mut session);
    client.state.tablet_probe.events.clear();

    session.power_services.as_ref().unwrap().lock_login();
    session.wait_for(
        "native input to retire behind the real login lock",
        |session| session.runtime.wayland.desktop_appearance.lock_screen,
    );
    session.roundtrip(&mut client);
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert_eq!(client.keys(), [(30, false)]);
    assert_eq!(
        client
            .state
            .events
            .iter()
            .filter(|event| matches!(event, ProbeEvent::TouchCancel))
            .count(),
        1
    );
    assert!(client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::KeyboardLeave { .. })));
    let changes = &client.state.tablet_probe.events;
    assert_eq!(
        changes
            .iter()
            .filter(|(_, event)| *event == TabletProbeChange::Up)
            .count(),
        1
    );
    assert_eq!(
        changes
            .iter()
            .filter(|(_, event)| *event == TabletProbeChange::ProximityOut)
            .count(),
        1
    );
    assert_eq!(
        changes
            .iter()
            .filter(|(_, event)| matches!(
                event,
                TabletProbeChange::Button {
                    button: 0x14b,
                    pressed: false,
                    ..
                }
            ))
            .count(),
        1
    );
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
    assert!(virtual_key(&mut session, 2, target, 30, true).is_err());
    client.forget_events(&mut session);
    client.state.tablet_probe.events.clear();

    // Late events still belong to the old physical contacts. They cannot
    // acquire a new native destination through the lock's local controls.
    let (time, stamp) = session.input_time();
    session.inject_frame(vec![
        InputMessage::TouchSource {
            device: touch,
            time: stamp,
            input: Box::new(InputMessage::TouchMotion {
                slot: Some(7).into(),
                position,
                time,
            }),
        },
        InputMessage::TouchSource {
            device: touch,
            time: stamp,
            input: Box::new(InputMessage::TouchUp {
                slot: Some(7).into(),
                time,
            }),
        },
        InputMessage::TouchSource {
            device: touch,
            time: stamp,
            input: Box::new(InputMessage::TouchFrame),
        },
    ]);
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Axes {
                axes: TabletToolAxes {
                    position: Some(pen_position),
                    pressure: Some(0.7),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Tip { down: false },
            DesktopTabletChange::Button {
                button: 0x14b,
                state: DesktopPointerButtonState::Released,
            },
            DesktopTabletChange::ProximityOut,
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut client);
    assert!(client.keys().is_empty());
    assert!(!client.state.events.iter().any(|event| matches!(
        event,
        ProbeEvent::TouchDown { .. }
            | ProbeEvent::TouchMotion { .. }
            | ProbeEvent::TouchUp { .. }
            | ProbeEvent::Button { .. }
            | ProbeEvent::KeyboardEnter { .. }
    )));
    assert!(client.state.tablet_probe.events.is_empty());
}

#[test]
fn repeated_pen_proximity_ends_the_lost_stroke_before_a_new_hover() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (device, _) = tools(&mut session);
    let (mut client, _) = session.open_window("Lost pen contact", (600, 400));
    client.bind_tablets(&mut session);
    session.click_window_titled("Lost pen contact");
    session.key(42, true);
    let position = normalized(&session, session.window_center_titled("Lost pen contact"));
    let proximity = || DesktopTabletChange::ProximityIn {
        axes: TabletToolAxes {
            position: Some(position),
            pressure: Some(0.4),
            ..Default::default()
        },
    };
    tablet(
        &mut session,
        device,
        1,
        vec![
            proximity(),
            DesktopTabletChange::Tip { down: true },
            DesktopTabletChange::Button {
                button: 0x14b,
                state: DesktopPointerButtonState::Pressed,
            },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut client);
    client.forget_events(&mut session);
    client.state.tablet_probe.events.clear();
    // A new proximity entry without the old exit is a lost contact, not
    // continuation of its down/button state on the newly selected target.
    tablet(
        &mut session,
        device,
        1,
        vec![proximity(), DesktopTabletChange::Frame],
    );
    session.roundtrip(&mut client);
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    assert!(session
        .runtime
        .wayland
        .keyboard
        .pressed_keys()
        .contains(&Keycode::new(50)));
    let changes = client
        .state
        .tablet_probe
        .events
        .iter()
        .map(|(_, event)| event)
        .collect::<Vec<_>>();
    let out = changes
        .iter()
        .position(|event| **event == TabletProbeChange::ProximityOut)
        .unwrap();
    let enter = changes
        .iter()
        .position(|event| matches!(event, TabletProbeChange::ProximityIn { .. }))
        .unwrap();
    assert!(out < enter);
    assert_eq!(
        changes
            .iter()
            .filter(|event| ***event == TabletProbeChange::Up)
            .count(),
        1
    );
    assert!(changes[..out].iter().any(|event| matches!(
        event,
        TabletProbeChange::Button {
            button: 0x14b,
            pressed: false,
            ..
        }
    )));
    assert!(!changes
        .iter()
        .any(|event| matches!(event, TabletProbeChange::Down(_))));
    assert!(!client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::Button { .. })));
    client.state.tablet_probe.events.clear();
    tablet(
        &mut session,
        device,
        1,
        vec![
            DesktopTabletChange::Tip { down: true },
            DesktopTabletChange::Frame,
        ],
    );
    session.roundtrip(&mut client);
    assert_eq!(
        client
            .state
            .tablet_probe
            .events
            .iter()
            .filter(|(_, event)| matches!(event, TabletProbeChange::Down(_)))
            .count(),
        1
    );
    session.key(42, false);
}

#[test]
fn touch_source_touch_down_revokes_remote_control_before_routing() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_core::input_stream::{self, Frame, Input};

    let (mut session, _launch, endpoint, input) = super::remote_input::input_session();
    session.plug("touch-revoke", &VirtualDevice::touch("Touch revocation"));
    let device = session.virtual_seat().connections["touch-revoke"];
    let (mut client, window) = session.open_window("Touch target", (600, 400));
    let position = session.window_center_titled("Touch target");

    input_stream::send(
        &endpoint,
        &Frame {
            sequence: 1,
            events: vec![
                Input::Key {
                    code: keys::LEFT_CTRL,
                    pressed: true,
                },
                Input::Button {
                    button: 272,
                    pressed: true,
                },
            ],
        },
    )
    .unwrap();
    session.runtime.maintain_input_streams();
    session.settle();
    assert!(session.runtime.input_streams.contains_key(&input));
    assert!(!super::remote_input::endpoint_closed(&endpoint));
    assert!(session.runtime.wayland.keyboard.modifier_state().ctrl);
    assert!(session
        .runtime
        .wayland
        .pressed_pointer_buttons
        .contains(&272));

    // Non-press touch events (such as motion) must not revoke active control.
    let (time, source_time) = session.input_time();
    session.inject_frame(vec![
        InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(InputMessage::TouchMotion {
                slot: Some(0).into(),
                position,
                time,
            }),
        },
        InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(InputMessage::TouchFrame),
        },
    ]);
    assert!(session.runtime.input_streams.contains_key(&input));
    assert!(!super::remote_input::endpoint_closed(&endpoint));
    assert!(session.runtime.wayland.keyboard.modifier_state().ctrl);

    client.forget_events(&mut session);
    let (time, source_time) = session.input_time();
    session.inject_frame(vec![
        InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(InputMessage::TouchDown {
                slot: Some(0).into(),
                position,
                time,
                press_sequence: session.runtime.wayland.physical_activity.number_press(),
            }),
        },
        InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(InputMessage::TouchFrame),
        },
    ]);
    session.roundtrip(&mut client);
    assert!(!session.runtime.input_streams.contains_key(&input));
    assert!(session.runtime.input_streams.is_empty());
    assert!(super::remote_input::endpoint_closed(&endpoint));
    assert!(!session.runtime.wayland.keyboard.modifier_state().ctrl);
    assert!(session.runtime.wayland.pressed_pointer_buttons.is_empty());
    assert!(
        !client.touch_downs_for(window).is_empty(),
        "the physical touch down must still route after revoking remote control"
    );

    let (time, source_time) = session.input_time();
    session.inject_frame(vec![
        InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(InputMessage::TouchUp {
                slot: Some(0).into(),
                time,
            }),
        },
        InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(InputMessage::TouchFrame),
        },
    ]);
}

#[test]
fn tablet_tool_presses_revoke_remote_control_before_routing() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_core::input_stream::{self, Frame, Input};

    // Part 1: stylus barrel button press revokes control before routing,
    // while proximity and hover axes do not.
    {
        let (mut session, _launch, endpoint, input) = super::remote_input::input_session();
        let (device, _) = tools(&mut session);
        let (mut native, _) = session.open_window("Tablet button", (600, 400));
        native.bind_tablets(&mut session);
        let position = normalized(&session, session.window_center_titled("Tablet button"));

        input_stream::send(
            &endpoint,
            &Frame {
                sequence: 1,
                events: vec![Input::Key {
                    code: keys::LEFT_CTRL,
                    pressed: true,
                }],
            },
        )
        .unwrap();
        session.runtime.maintain_input_streams();
        session.settle();
        assert!(session.runtime.input_streams.contains_key(&input));
        assert!(session.runtime.wayland.keyboard.modifier_state().ctrl);

        tablet(
            &mut session,
            device,
            1,
            vec![
                DesktopTabletChange::ProximityIn {
                    axes: TabletToolAxes {
                        position: Some(position),
                        ..Default::default()
                    },
                },
                DesktopTabletChange::Axes {
                    axes: TabletToolAxes {
                        pressure: Some(0.2),
                        ..Default::default()
                    },
                },
                DesktopTabletChange::Frame,
            ],
        );
        assert!(
            session.runtime.input_streams.contains_key(&input),
            "tablet proximity and hover alone must not revoke remote control"
        );
        assert!(session.runtime.wayland.keyboard.modifier_state().ctrl);

        native.state.tablet_probe.events.clear();
        tablet(
            &mut session,
            device,
            1,
            vec![
                DesktopTabletChange::Button {
                    button: 0x14b,
                    state: DesktopPointerButtonState::Pressed,
                },
                DesktopTabletChange::Frame,
            ],
        );
        session.roundtrip(&mut native);
        assert!(!session.runtime.input_streams.contains_key(&input));
        assert!(super::remote_input::endpoint_closed(&endpoint));
        assert!(!session.runtime.wayland.keyboard.modifier_state().ctrl);
        assert!(
            native.state.tablet_probe.events.iter().any(|(_, event)| {
                matches!(
                    event,
                    TabletProbeChange::Button {
                        button: 0x14b,
                        pressed: true,
                        ..
                    }
                )
            }),
            "the stylus button press must still route after revoking remote control"
        );
    }

    // Part 2: stylus tip down revokes control before routing, releasing a
    // remote-held pointer button so pointer-fallback navigation can route.
    {
        let (mut session, _launch, endpoint, input) = super::remote_input::input_session();
        let (device, _) = tools(&mut session);
        let (mut client, _) = session.open_window("Tablet tip", (600, 400));
        let tip_point = session.window_center_titled("Tablet tip");
        let position = normalized(&session, tip_point);

        input_stream::send(
            &endpoint,
            &Frame {
                sequence: 1,
                events: vec![Input::Key {
                    code: keys::LEFT_CTRL,
                    pressed: true,
                }],
            },
        )
        .unwrap();
        session.runtime.maintain_input_streams();
        session.settle();
        assert!(session.runtime.input_streams.contains_key(&input));
        assert!(session.runtime.wayland.keyboard.modifier_state().ctrl);

        // Hovering into proximity alone must not revoke remote control, and
        // establishes the pointer-fallback route on the unaware client.
        tablet(
            &mut session,
            device,
            1,
            vec![
                DesktopTabletChange::ProximityIn {
                    axes: TabletToolAxes {
                        position: Some(position),
                        ..Default::default()
                    },
                },
                DesktopTabletChange::Frame,
            ],
        );
        assert!(session.runtime.input_streams.contains_key(&input));
        assert!(session.runtime.wayland.keyboard.modifier_state().ctrl);

        // Now remote control holds primary button 272; `pointer_tablet_button`
        // refuses to deliver button 272 while `pressed_pointer_buttons` holds it,
        // so routing the tip press proves revocation ran before routing.
        input_stream::send(
            &endpoint,
            &Frame {
                sequence: 2,
                events: vec![Input::Absolute {
                    x: tip_point.x,
                    y: tip_point.y,
                }],
            },
        )
        .unwrap();
        session.runtime.maintain_input_streams();
        session.settle();
        input_stream::send(
            &endpoint,
            &Frame {
                sequence: 3,
                events: vec![Input::Button {
                    button: 272,
                    pressed: true,
                }],
            },
        )
        .unwrap();
        session.runtime.maintain_input_streams();
        session.settle();
        assert!(session
            .runtime
            .wayland
            .pressed_pointer_buttons
            .contains(&272));

        client.forget_events(&mut session);
        tablet(
            &mut session,
            device,
            1,
            vec![
                DesktopTabletChange::Tip { down: true },
                DesktopTabletChange::Frame,
            ],
        );
        session.roundtrip(&mut client);
        assert!(!session.runtime.input_streams.contains_key(&input));
        assert!(super::remote_input::endpoint_closed(&endpoint));
        assert!(!session.runtime.wayland.keyboard.modifier_state().ctrl);
        assert!(session.runtime.wayland.pressed_pointer_buttons.is_empty());
        assert!(
            client.has_button(272, true),
            "revoking remote control before routing frees the pointer route for the tip press"
        );
    }
}

#[test]
fn camera_inset_owns_pointer_only_over_its_geometry_without_blocking_unrelated_windows() {
    seeddesk_test_seal::seal_test!();
    use super::launches::{HeadlessLaunch, StandIn};
    use seeddesk_core::input_stream::{self, Frame, Input};

    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .broker_effective_uid(unsafe { libc::geteuid() })
            .application(StandIn::seedterm())
            .application(StandIn::repository("camera", "Camera", (320, 360))),
    );
    let terminal_launch = super::private_bus::launch_terminal(&mut session);

    let mut editor = session.connect_as(ProbeIdentity::new("editor", 1));
    let editor_window = editor.create_window(&mut session, "Editor", (1100, 680), None);
    let editor_id = session.window_id("Editor");

    const KEY_C: u32 = 46;
    session.key(keys::LEFT_META, true);
    session.key(keys::ALT, true);
    session.key(KEY_C, true);
    session.key(KEY_C, false);
    session.key(keys::ALT, false);
    session.key(keys::LEFT_META, false);
    let camera_launch = session
        .launches()
        .iter()
        .find_map(|launch| match launch {
            HeadlessLaunch::Started(started) if started.application_id == "camera" => {
                Some(started.clone())
            }
            _ => None,
        })
        .expect("Super+Alt+C must launch the Camera inset");
    let mut camera = session.connect_launch(&camera_launch);
    camera.create_window(&mut session, "Camera", (320, 360), None);
    let inset_id = session.window_id("Camera");

    // Standing inset uses per-window desktop ownership, never a global PointerHold.
    assert_eq!(session.runtime.wayland.pointer_hold, None);
    let inset_presentation = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == inset_id)
        .unwrap()
        .presentation;
    let editor_presentation = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == editor_id)
        .unwrap()
        .presentation;
    assert_eq!(
        inset_presentation.pointer_input,
        WindowPointerInput::Desktop
    );
    assert_eq!(
        editor_presentation.pointer_input,
        WindowPointerInput::Application
    );

    let editor_rect = session.client_rectangle(editor_id);
    let inset_rect = session.client_rectangle(inset_id);
    let inset_mid = middle(inset_rect);
    assert!(
        editor_rect.contains(inset_mid),
        "test fixture expects Editor ({editor_rect:?}) behind the inset ({inset_rect:?})"
    );
    let outside_editor = Point {
        x: f64::from(editor_rect.x + 80),
        y: f64::from(editor_rect.y + 80),
    };
    assert!(editor_rect.contains(outside_editor) && !inset_rect.contains(outside_editor));

    editor.forget_events(&mut session);
    camera.forget_events(&mut session);
    session.click(outside_editor);
    session.roundtrip(&mut editor);
    session.roundtrip(&mut camera);
    assert_eq!(editor.buttons(), vec![(272, true), (272, false)]);
    assert!(camera.state.events.is_empty());
    assert_eq!(session.runtime.wayland.focused_window, Some(editor_id));

    // (b) Hover, middle-click, right-click, and dragging over the inset stay
    // with desktop policy and never leak to Camera or Editor behind it.
    editor.forget_events(&mut session);
    camera.forget_events(&mut session);
    session.move_pointer(inset_mid);
    session.roundtrip(&mut editor);
    session.roundtrip(&mut camera);
    assert!(
        !camera.state.events.iter().any(|event| matches!(
            event,
            ProbeEvent::PointerEnter { .. } | ProbeEvent::PointerAt { .. }
        )),
        "Camera must never receive pointer focus over the desktop-owned inset"
    );
    assert!(
        editor
            .state
            .events
            .iter()
            .any(|event| matches!(event, ProbeEvent::PointerLeave { .. })),
        "moving onto the inset must leave the underlying client"
    );

    editor.forget_events(&mut session);
    camera.forget_events(&mut session);
    session.middle_button(true);
    session.middle_button(false);
    session.roundtrip(&mut editor);
    session.roundtrip(&mut camera);
    assert_eq!(session.runtime.wayland.pointer_hold, None);
    assert!(editor.buttons().is_empty());
    assert!(camera.buttons().is_empty());

    session.secondary_click(inset_mid);
    session.roundtrip(&mut editor);
    session.roundtrip(&mut camera);
    assert!(editor.buttons().is_empty());
    assert!(camera.buttons().is_empty());
    assert!(
        !session.generation_state()["window_menu"].is_null(),
        "secondary click over the inset must open its desktop menu"
    );
    session.click(outside_editor);
    assert!(session.generation_state()["window_menu"].is_null());

    editor.forget_events(&mut session);
    camera.forget_events(&mut session);
    session.move_pointer(inset_mid);
    session.button(true);
    assert_eq!(
        session.runtime.wayland.pointer_hold,
        Some(PointerHold { window: inset_id }),
        "an active inset drag holds the pointer until release"
    );
    let drop_point = Point { x: 200.0, y: 150.0 };
    assert!(editor_rect.contains(drop_point));
    session.move_pointer(drop_point);
    session.button(false);
    session.roundtrip(&mut editor);
    session.roundtrip(&mut camera);
    assert_eq!(session.runtime.wayland.pointer_hold, None);
    assert!(
        editor.buttons().is_empty(),
        "dragging and dropping the inset over Editor must deliver no button events to Editor"
    );
    assert!(
        camera.buttons().is_empty(),
        "dragging the inset must deliver no button events to Camera"
    );
    let moved_inset_rect = session.client_rectangle(inset_id);
    assert!(
        moved_inset_rect.x < inset_rect.x && moved_inset_rect.y < inset_rect.y,
        "dragging the inset toward the top-left corner must snap it there: {inset_rect:?} -> {moved_inset_rect:?}"
    );
    assert_eq!(session.runtime.wayland.focused_window, Some(editor_id));

    // (c) Precedence: a press begun on Editor and released over the inset still
    // delivers its paired release to Editor.
    let moved_inset_mid = middle(moved_inset_rect);
    let exposed_editor = Point {
        x: f64::from(editor_rect.right() - 80),
        y: f64::from(editor_rect.bottom() - 80),
    };
    assert!(editor_rect.contains(exposed_editor) && !moved_inset_rect.contains(exposed_editor));
    editor.forget_events(&mut session);
    camera.forget_events(&mut session);
    session.move_pointer(exposed_editor);
    session.button(true);
    session.move_pointer(moved_inset_mid);
    session.button(false);
    session.roundtrip(&mut editor);
    session.roundtrip(&mut camera);
    assert_eq!(editor.buttons(), vec![(272, true), (272, false)]);
    assert!(camera.buttons().is_empty());

    // (d) Precedence: clicking on the inset dismisses an unrelated client's
    // active popup grab rather than leaving it stuck open.
    editor.forget_events(&mut session);
    session.click(exposed_editor);
    session.roundtrip(&mut editor);
    let click_serial = editor.last_press().expect("Editor received its click");
    let popup = editor.create_popup_on(
        &mut session,
        ProbeSurface::Window(editor_window),
        Rect {
            x: editor_rect.width - 200,
            y: editor_rect.height - 140,
            width: 1,
            height: 1,
        },
        (160, 100),
        Some(click_serial),
    );
    assert!(session.runtime.wayland.pointer.is_grabbed());
    camera.forget_events(&mut session);
    session.click(moved_inset_mid);
    session.roundtrip(&mut editor);
    session.roundtrip(&mut camera);
    assert!(!session.runtime.wayland.pointer.is_grabbed());
    assert!(editor.state.popups[popup].dismissed);
    assert!(camera.buttons().is_empty());

    // (e) Injected remote input obeys the exact same per-window ownership:
    // clicks over Editor reach Editor; clicks over the inset stay with desktop
    // policy and reach neither Camera nor Editor behind it.
    let mut inputs = super::remote_input::input_grants(&mut session, &terminal_launch, 1);
    let (endpoint, input_id) = inputs.pop().unwrap();
    assert_eq!(session.runtime.wayland.pointer_hold, None);

    let mut sequence = 0;
    let mut inject_remote = |session: &mut HeadlessSession, event: Input| {
        sequence += 1;
        input_stream::send(
            &endpoint,
            &Frame {
                sequence,
                events: vec![event],
            },
        )
        .unwrap();
        session.runtime.maintain_input_streams();
        session.settle();
    };

    editor.forget_events(&mut session);
    camera.forget_events(&mut session);
    inject_remote(
        &mut session,
        Input::Absolute {
            x: exposed_editor.x,
            y: exposed_editor.y,
        },
    );
    inject_remote(
        &mut session,
        Input::Button {
            button: 272,
            pressed: true,
        },
    );
    inject_remote(
        &mut session,
        Input::Button {
            button: 272,
            pressed: false,
        },
    );
    session.roundtrip(&mut editor);
    session.roundtrip(&mut camera);
    assert_eq!(
        editor.buttons(),
        vec![(272, true), (272, false)],
        "remote clicks over an unrelated window must reach it while the inset is shown"
    );
    assert!(camera.buttons().is_empty());

    editor.forget_events(&mut session);
    camera.forget_events(&mut session);
    inject_remote(
        &mut session,
        Input::Absolute {
            x: moved_inset_mid.x,
            y: moved_inset_mid.y,
        },
    );
    inject_remote(
        &mut session,
        Input::Button {
            button: 273,
            pressed: true,
        },
    );
    inject_remote(
        &mut session,
        Input::Button {
            button: 273,
            pressed: false,
        },
    );
    session.roundtrip(&mut editor);
    session.roundtrip(&mut camera);
    assert!(editor.buttons().is_empty());
    assert!(camera.buttons().is_empty());
    assert!(
        !session.generation_state()["window_menu"].is_null(),
        "remote secondary click over the inset must reach desktop policy"
    );
    session.runtime.stop_input_stream(input_id);
}

/// Only touch-down, pen-tip-down, and pen-button presses carry a shared arrival number from the
/// button/key counter; the generation is stopped so queued broker requests can be inspected in
/// place.
#[test]
fn touch_and_pen_presses_reach_the_desktop_with_their_arrival_number() {
    use crate::desktop_protocol::{InputRoutingEvent, ShellTouchChange};
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.plug("touch-one", &VirtualDevice::touch("Touch one"));
    let touch = session.virtual_seat().connections["touch-one"];
    let (pen, _) = tools(&mut session);
    let point = Point { x: 0.5, y: 0.5 };
    tablet(
        &mut session,
        pen,
        1,
        vec![
            DesktopTabletChange::ProximityIn {
                axes: TabletToolAxes {
                    position: Some(point),
                    ..Default::default()
                },
            },
            DesktopTabletChange::Frame,
        ],
    );
    let position = Point { x: 640.0, y: 400.0 };

    let stopped = session.stop_generation();
    // The stopped generation is handed this first; everything after it waits.
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::StateChanged);
    let (time, source_time) = session.input_time();
    let slot = || Some(0).into();
    let contact = |session: &mut HeadlessSession, input| {
        session.runtime.wayland.physical_activity.note_headless();
        for input in [input, InputMessage::TouchFrame] {
            session
                .input
                .send(InputMessage::TouchSource {
                    device: touch,
                    time: source_time,
                    input: Box::new(input),
                })
                .unwrap();
        }
    };
    let press_sequence = session.runtime.wayland.physical_activity.number_press();
    contact(
        &mut session,
        InputMessage::TouchDown {
            slot: slot(),
            position,
            time,
            press_sequence,
        },
    );
    contact(
        &mut session,
        InputMessage::TouchMotion {
            slot: slot(),
            position: Point { x: 650.0, y: 410.0 },
            time,
        },
    );
    contact(&mut session, InputMessage::TouchUp { slot: slot(), time });
    let pen_changes = [
        DesktopTabletChange::Tip { down: true },
        DesktopTabletChange::Button {
            button: 331,
            state: DesktopPointerButtonState::Pressed,
        },
        DesktopTabletChange::Button {
            button: 331,
            state: DesktopPointerButtonState::Released,
        },
    ];
    for change in pen_changes {
        let press_sequence = (change != pen_changes[2])
            .then(|| session.runtime.wayland.physical_activity.number_press());
        for (change, press_sequence) in
            [(change, press_sequence), (DesktopTabletChange::Frame, None)]
        {
            session
                .input
                .send(InputMessage::TabletTool {
                    input: DesktopTabletEvent {
                        device: pen,
                        tool: 1,
                        time: source_time,
                        change,
                        press_sequence,
                    },
                    output: None,
                })
                .unwrap();
        }
    }

    // Three touch changes and three pen changes, each followed by its frame.
    let mut queued = Vec::new();
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    while queued.len() < 12 {
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the broker never queued the touch and pen input: {queued:?}"
        );
        session.turn(Some(Duration::from_millis(10)));
        queued = session
            .runtime
            .desktop_work
            .queued_events()
            .into_iter()
            .filter_map(|event| match event {
                DesktopEvent::InputRouting {
                    input: InputRoutingEvent::Touch { input },
                } => Some((
                    matches!(input.change, ShellTouchChange::Down { .. }),
                    input.press_sequence,
                )),
                DesktopEvent::InputRouting {
                    input: InputRoutingEvent::Tablet { input, .. },
                } => Some((
                    matches!(
                        input.change,
                        DesktopTabletChange::Tip { down: true }
                            | DesktopTabletChange::Button {
                                state: DesktopPointerButtonState::Pressed,
                                ..
                            }
                    ),
                    input.press_sequence,
                )),
                _ => None,
            })
            .collect();
    }
    assert_eq!(
        queued.iter().filter(|(press, _)| *press).count(),
        3,
        "{queued:?}"
    );
    let numbered = session.runtime.wayland.physical_activity.numbered_presses();
    for (press, number) in &queued {
        assert_eq!(number.is_some(), *press, "{queued:?}");
        assert!(number.is_none_or(|number| number <= numbered));
    }
    let numbers = queued
        .iter()
        .filter_map(|(_, number)| *number)
        .collect::<Vec<_>>();
    assert!(
        numbers.windows(2).all(|pair| pair[0] < pair[1]),
        "{numbers:?}"
    );
    drop(stopped);
}
