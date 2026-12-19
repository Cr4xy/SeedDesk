use super::*;

#[track_caller]
fn roundtrip_value<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
    value: &T,
) -> serde_json::Value {
    let wire = serde_json::to_value(value).unwrap();
    assert_eq!(&serde_json::from_value::<T>(wire.clone()).unwrap(), value);
    wire
}

#[track_caller]
fn roundtrip_bytes<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
    value: &T,
) {
    let wire = serde_json::to_vec(value).unwrap();
    assert_eq!(&serde_json::from_slice::<T>(&wire).unwrap(), value);
}

fn key_press(
    evdev_code: u32,
    keysym: u32,
    other_modifiers: bool,
    remote: bool,
    text: Option<char>,
) -> KeyPress {
    KeyPress {
        press_serial: 0,
        physical_modifiers: None,
        remote,
        keysym,
        other_modifiers,
        modifiers: ShortcutModifiers::default(),
        evdev_code,
        state: ShortcutKeyState::Pressed,
        broker_owned: false,
        text,
    }
}

fn lease() -> KeyInputLease {
    KeyInputLease {
        target: KeyInputTarget::Window {
            window: 7,
            client_connection: 3,
        },
        epoch: 9,
        keyboard_epoch: 2,
    }
}

fn region(id: u64, x: i32) -> ShellInputRegion {
    ShellInputRegion {
        id,
        epoch: 1,
        rectangle: Rect {
            x,
            y: 0,
            width: 100,
            height: 100,
        },
    }
}

#[test]
fn key_descriptions_routing_deltas_and_modifier_ownership() {
    let legend = |keysym, name: &str, text: &str| KeyLegend {
        keysym,
        symbol_name: name.into(),
        text: text.into(),
    };
    let descriptions = KeyDescriptionsEvent {
        request: Some(1),
        keyboard_epoch: 2,
        group: 1,
        control: false,
        alt: false,
        logo: false,
        shift: false,
        level_three: false,
        caps_lock: false,
        num_lock: true,
        keys: vec![
            KeyDescription {
                code: 21,
                base: legend(0x7a, "z", "z"),
                shift: legend(0x5a, "Z", "Z"),
                level_three: Some(legend(0x100017e, "zcaron", "ž")),
                shift_level_three: Some(legend(0x100017d, "Zcaron", "Ž")),
            },
            KeyDescription {
                code: 40,
                base: legend(0xfe51, "dead_acute", ""),
                shift: legend(0xfe57, "dead_diaeresis", ""),
                level_three: None,
                shift_level_three: None,
            },
        ],
    };
    let event = InputRoutingEvent::KeyDescriptions {
        descriptions: descriptions.clone(),
    };
    event.validate().unwrap();
    roundtrip_bytes(&event);
    for invalid in [
        KeyDescriptionsEvent {
            keyboard_epoch: 0,
            ..descriptions.clone()
        },
        KeyDescriptionsEvent {
            request: Some(0),
            ..descriptions.clone()
        },
        KeyDescriptionsEvent {
            keys: vec![descriptions.keys[0].clone(); 2],
            ..descriptions
        },
    ] {
        assert!(invalid.validate().is_err());
    }
    for codes in [
        vec![0],
        vec![1, 1],
        vec![MAX_EVDEV_KEY_CODE + 1],
        vec![1; MAX_KEY_DESCRIPTIONS + 1],
    ] {
        assert!(InputRoutingAction::DescribeKeys { request: 1, codes }
            .validate()
            .is_err());
    }
    InputRoutingAction::DescribeKeys {
        request: 1,
        codes: Vec::new(),
    }
    .validate()
    .unwrap();
    assert!(legend(0, "bad\nname", "").validate().is_err());
    assert!(legend(0, "Return", "\r").validate().is_err());

    let before = state::state();
    let mut canonical = before.clone();
    canonical.input_routing.keyboard_target = Some(lease());
    let change = DesktopChanges::request(&before, &canonical);
    assert_eq!(change.input_routing, Some(canonical.input_routing));
    let mut restored = before.clone();
    change.write_request_into(&mut restored).unwrap();
    assert_eq!(restored.input_routing, canonical.input_routing);
    assert!(DesktopChanges::request(&canonical, &canonical)
        .input_routing
        .is_none());
    assert!(validate_migration(&before, &canonical).is_err());
    let mut bad_lease = before.clone();
    bad_lease.input_routing.keyboard_target = Some(KeyInputLease {
        epoch: 0,
        ..lease()
    });
    assert!(validate_migration(&before, &bad_lease).is_err());

    let mut mods = before.clone();
    mods.input_routing.modifiers = ShortcutModifiers {
        ctrl: true,
        alt: true,
        shift: true,
        logo: true,
    };
    mods.input_routing.level_three = true;
    mods.input_routing.level_five = true;
    let delta: DesktopChanges = serde_json::from_slice(
        &serde_json::to_vec(&DesktopChanges::request(&before, &mods)).unwrap(),
    )
    .unwrap();
    let mut rebuilt = before.clone();
    delta.write_request_into(&mut rebuilt).unwrap();
    assert_eq!(rebuilt.input_routing, mods.input_routing);
    assert!(DesktopChanges::request(&rebuilt, &mods).is_empty());
    let mod_edits: [fn(&mut DesktopInputRouting); 6] = [
        |r| r.modifiers.ctrl = true,
        |r| r.modifiers.alt = true,
        |r| r.modifiers.shift = true,
        |r| r.modifiers.logo = true,
        |r| r.level_three = true,
        |r| r.level_five = true,
    ];
    for edit in mod_edits {
        let mut invented = before.clone();
        edit(&mut invented.input_routing);
        assert!(validate_migration(&before, &invented).is_err());
    }
}

#[test]
fn virtual_key_leases_actions_events_and_sources() {
    let gen_target = KeyInputLease {
        target: KeyInputTarget::Generation,
        ..lease()
    };
    let key = key_press(21, 0x7a, true, false, Some('z'));
    let vkey = InputRoutingEvent::VirtualKey {
        source: 3,
        origin: VirtualKeyOrigin::Local,
        target: gen_target,
        key,
    };
    vkey.validate().unwrap();
    let wire = roundtrip_value(&vkey);
    assert_eq!(
        (&wire["key"]["keysym"], &wire["key"]["other_modifiers"]),
        (&serde_json::json!(0x7a), &serde_json::json!(true))
    );
    let mut old_key = serde_json::to_value(key).unwrap();
    old_key.as_object_mut().unwrap().remove("keysym");
    old_key.as_object_mut().unwrap().remove("other_modifiers");
    assert_eq!(
        serde_json::from_value::<KeyPress>(old_key).unwrap(),
        KeyPress {
            keysym: 0,
            other_modifiers: false,
            ..key
        }
    );
    assert!(!is_input_event(&DesktopEvent::InputRouting { input: vkey }));
    for invalid in [
        InputRoutingEvent::VirtualKey {
            source: 3,
            origin: VirtualKeyOrigin::Local,
            target: lease(),
            key,
        },
        InputRoutingEvent::VirtualKey {
            source: 3,
            origin: VirtualKeyOrigin::Local,
            target: gen_target,
            key: KeyPress {
                broker_owned: true,
                ..key
            },
        },
    ] {
        assert!(invalid.validate().is_err());
    }

    let target = lease();
    assert!(target.is_current(Some(target)) && !target.is_current(None));
    for current in [
        KeyInputLease {
            epoch: 10,
            ..target
        },
        KeyInputLease {
            keyboard_epoch: 3,
            ..target
        },
        KeyInputLease {
            target: KeyInputTarget::Generation,
            ..target
        },
        KeyInputLease {
            target: KeyInputTarget::Window {
                window: 8,
                client_connection: 3,
            },
            ..target
        },
        KeyInputLease {
            target: KeyInputTarget::Window {
                window: 7,
                client_connection: 4,
            },
            ..target
        },
    ] {
        assert!(!target.is_current(Some(current)));
    }
    let zero = KeyInputLease { epoch: 0, ..target };
    assert!(!zero.is_current(Some(zero)));
    assert!(KeyInputLease {
        target: KeyInputTarget::Window {
            window: 7,
            client_connection: 0
        },
        ..target
    }
    .validate()
    .is_err());

    let input = VirtualKeyInput {
        source: 42,
        origin: VirtualKeyOrigin::Local,
        target,
        code: 30,
        state: ShortcutKeyState::Pressed,
    };
    let action = InputRoutingAction::VirtualKey { input };
    action.validate().unwrap();
    let action_wire = roundtrip_value(&action);
    assert_eq!(action_wire["input"]["source"], 42);
    let mut missing_origin = action_wire.clone();
    missing_origin["input"]
        .as_object_mut()
        .unwrap()
        .remove("origin");
    assert!(serde_json::from_value::<InputRoutingAction>(missing_origin).is_err());
    assert!(VirtualKeyOrigin::Remote { input: 0 }.validate().is_err());
    for absent in ["device", "physical", "user_intent"] {
        assert!(action_wire["input"].get(absent).is_none());
    }
    for bad in [
        VirtualKeyInput { source: 0, ..input },
        VirtualKeyInput { code: 0, ..input },
        VirtualKeyInput {
            code: MAX_EVDEV_KEY_CODE + 1,
            ..input
        },
    ] {
        assert!(bad.validate().is_err());
    }
    assert!(InputRoutingAction::ReleaseVirtualKeys { source: 0 }
        .validate()
        .is_err());
    InputRoutingAction::ReleaseVirtualKeys { source: 42 }
        .validate()
        .unwrap();
    let mut forged = action_wire;
    forged["input"]["physical"] = true.into();
    assert!(serde_json::from_value::<InputRoutingAction>(forged).is_err());

    let ended = InputRoutingEvent::VirtualSourceEnded {
        source: 4,
        origin: VirtualKeyOrigin::Local,
        target,
    };
    ended.validate().unwrap();
    assert!(roundtrip_value(&ended).get("key").is_none());
    assert!(!is_input_event(&DesktopEvent::InputRouting {
        input: ended
    }));
    for (source, origin) in [
        (0, VirtualKeyOrigin::Local),
        (1, VirtualKeyOrigin::Remote { input: 0 }),
    ] {
        assert!(InputRoutingEvent::VirtualSourceEnded {
            source,
            origin,
            target
        }
        .validate()
        .is_err());
    }

    for source in [
        KeyInputSource::Physical,
        KeyInputSource::Remote { input: 7 },
        KeyInputSource::Virtual {
            source: 9,
            origin: VirtualKeyOrigin::Local,
            target,
        },
        KeyInputSource::Virtual {
            source: 9,
            origin: VirtualKeyOrigin::Remote { input: 7 },
            target,
        },
    ] {
        source.validate().unwrap();
        let remote = matches!(
            source,
            KeyInputSource::Remote { .. }
                | KeyInputSource::Virtual {
                    origin: VirtualKeyOrigin::Remote { .. },
                    ..
                }
        );
        let req = WireRequest::Key {
            key: key_press(30, 0, false, remote, None),
            source,
            press_sequence: None,
            previous: AdoptedAnswer::default(),
            changes: DesktopChanges::default(),
        };
        let mut missing = roundtrip_value(&req);
        missing.as_object_mut().unwrap().remove("source");
        assert!(serde_json::from_value::<WireRequest>(missing).is_err());
    }
    for invalid in [
        KeyInputSource::Remote { input: 0 },
        KeyInputSource::Virtual {
            source: 0,
            origin: VirtualKeyOrigin::Local,
            target,
        },
        KeyInputSource::Virtual {
            source: 1,
            origin: VirtualKeyOrigin::Remote { input: 0 },
            target,
        },
    ] {
        assert!(invalid.validate().is_err());
    }
}

#[test]
fn shell_input_regions_and_touch_transport() {
    let mut policy = ShellInputPolicy {
        regions: vec![region(1, 0), region(2, 100)],
    };
    policy.validate().unwrap();
    let captured = policy.target_at(Point { x: 50.0, y: 50.0 }).unwrap();
    assert!(policy.retains(captured));
    assert_eq!(
        policy.target_at(Point { x: 100.0, y: 50.0 }),
        Some(ShellInputTarget::Region { id: 2, epoch: 1 })
    );
    assert_eq!(policy.target_at(Point { x: 200.0, y: 50.0 }), None);
    policy.regions[0].rectangle.y = 200;
    assert!(policy.retains(captured));
    policy.regions[0].epoch += 1;
    assert!(!policy.retains(captured));
    policy.regions.remove(0);
    assert!(!policy.retains(captured));
    for invalid in [
        vec![region(1, 0), region(2, 99)],
        vec![region(1, 0), region(1, 100)],
        vec![region(0, 0)],
        vec![ShellInputRegion {
            epoch: 0,
            ..region(1, 0)
        }],
        vec![region(1, i32::MAX)],
        vec![region(1, 0); MAX_SHELL_INPUT_REGIONS + 1],
        vec![ShellInputRegion {
            rectangle: Rect {
                width: 0,
                ..region(1, 0).rectangle
            },
            ..region(1, 0)
        }],
    ] {
        assert!(ShellInputPolicy { regions: invalid }.validate().is_err());
    }

    let target = ShellInputTarget::Region { id: 9, epoch: 2 };
    let changes = [
        ShellTouchChange::Down {
            contact: 0,
            position: Point { x: 10.0, y: 20.0 },
        },
        ShellTouchChange::Frame,
        ShellTouchChange::Motion {
            contact: 0,
            position: Point {
                x: -200.0,
                y: 300.0,
            },
        },
        ShellTouchChange::Cancel {
            contact: 0,
            reason: InputCancelReason::ProtectionChanged,
        },
        ShellTouchChange::Frame,
    ];
    let stream: Vec<_> = changes
        .into_iter()
        .enumerate()
        .map(|(i, change)| ShellTouchEvent {
            device: 4,
            target,
            time: InputTime {
                epoch: 1,
                micros: i as u64,
            },
            change,
            press_sequence: None,
        })
        .collect();
    for item in &stream {
        item.validate().unwrap();
    }
    let restored: Vec<ShellTouchEvent> =
        serde_json::from_slice(&serde_json::to_vec(&stream).unwrap()).unwrap();
    assert_eq!(restored, stream);
    assert!(!restored
        .iter()
        .any(|e| matches!(e.change, ShellTouchChange::Up { .. })));
    assert!(restored.iter().all(|e| e.target == target));
    assert!(ShellTouchEvent {
        change: ShellTouchChange::Up { contact: -1 },
        ..stream[0]
    }
    .validate()
    .is_err());
    assert!(ShellTouchEvent {
        change: ShellTouchChange::Motion {
            contact: 0,
            position: Point {
                x: f64::NAN,
                y: 0.0
            }
        },
        ..stream[0]
    }
    .validate()
    .is_err());
}

#[test]
fn client_contacts_tablet_wire_and_device_removal() {
    for source in [
        DirectInputSource::Touch {
            device: 4,
            contact: 0,
        },
        DirectInputSource::Tablet { device: 4, tool: 8 },
    ] {
        let input = InputRoutingEvent::ClientContact {
            window: 7,
            client_connection: 3,
            source,
            time: InputTime {
                epoch: 2,
                micros: 12345,
            },
        };
        input.validate().unwrap();
        let event = DesktopEvent::InputRouting {
            input: input.clone(),
        };
        assert!(is_input_event(&event) && event_pointer(&event).is_none());
        roundtrip_bytes(&input);
    }
    for source in [
        DirectInputSource::Touch {
            device: 0,
            contact: 1,
        },
        DirectInputSource::Touch {
            device: 1,
            contact: -1,
        },
        DirectInputSource::Tablet { device: 0, tool: 1 },
        DirectInputSource::Tablet { device: 1, tool: 0 },
    ] {
        assert!(source.validate().is_err());
    }
    for (window, client_connection, epoch) in [(0, 1, 1), (1, 0, 1), (1, 1, 0)] {
        assert!(InputRoutingEvent::ClientContact {
            window,
            client_connection,
            source: DirectInputSource::Touch {
                device: 1,
                contact: 0
            },
            time: InputTime { epoch, micros: 0 }
        }
        .validate()
        .is_err());
    }

    let tablet_in = DesktopTabletEvent {
        device: 1,
        tool: 2,
        time: InputTime {
            epoch: 3,
            micros: 4,
        },
        change: DesktopTabletChange::Frame,
        press_sequence: None,
    };
    let tablet_ev = InputRoutingEvent::Tablet {
        target: ShellInputTarget::Scene { epoch: 1 },
        input: Box::new(tablet_in),
    };
    tablet_ev.validate().unwrap();
    assert_eq!(
        roundtrip_value(&tablet_ev)["input"],
        serde_json::to_value(tablet_in).unwrap()
    );

    let removed = InputRoutingEvent::DeviceRemoved { device: 7 };
    removed.validate().unwrap();
    roundtrip_bytes(&removed);
    assert!(!is_input_event(&DesktopEvent::InputRouting {
        input: removed
    }));
    assert!(InputRoutingEvent::DeviceRemoved { device: 0 }
        .validate()
        .is_err());
}
