use super::*;

fn settings() -> TabletSettings {
    TabletSettings {
        output: Some(TabletOutput::Automatic),
        active_area: Some(TabletArea::default()),
        preserve_aspect: Some(false),
        pressure_curve: Some(TabletPressureCurve::default()),
        buttons: Some(Vec::new()),
    }
}

fn device(id: u64) -> TabletDevice {
    TabletDevice {
        device: id,
        name: "Test pen tablet".into(),
        identity: PointerDeviceIdentity {
            vendor: 1,
            product: 2,
            bus: "usb".into(),
            serial: String::new(),
            port: "test".into(),
            interface: "pen".into(),
        },
        size_mm: Some(Point { x: 200.0, y: 100.0 }),
        defaults: settings(),
        current: settings(),
        configured: TabletSettings::default(),
        problem: None,
    }
}

fn tool(device: u64, id: u64) -> DesktopTabletTool {
    DesktopTabletTool {
        device,
        tool: id,
        kind: DesktopTabletToolKind::Eraser,
        hardware_serial: 0,
        hardware_id: 0,
        unique: false,
        capabilities: DesktopTabletToolCapabilities {
            pressure: true,
            distance: true,
            tilt: true,
            rotation: true,
            slider: true,
            wheel: true,
        },
    }
}

fn inventory() -> TabletDeviceInventory {
    TabletDeviceInventory {
        serial: 8,
        devices: vec![device(1), device(2)],
        tools: vec![tool(1, 3), tool(2, 4)],
        truncated: false,
    }
}

fn pt(x: f64, y: f64) -> Point {
    Point { x, y }
}

fn area(x: f64, y: f64, width: f64, height: f64) -> TabletArea {
    TabletArea {
        x,
        y,
        width,
        height,
    }
}

fn binding(from: u32, to: Option<u32>) -> TabletButtonBinding {
    TabletButtonBinding { from, to }
}

fn config(device: u64, settings: TabletSettings) -> TabletDeviceConfiguration {
    TabletDeviceConfiguration { device, settings }
}

#[track_caller]
fn roundtrip_bytes<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
    value: &T,
) {
    let encoded = serde_json::to_vec(value).unwrap();
    assert_eq!(&serde_json::from_slice::<T>(&encoded).unwrap(), value);
}

#[test]
fn tablet_configuration_batches_inventory_and_button_bindings() {
    let mut inv = inventory();
    inv.validate().unwrap();
    let changes = vec![config(
        1,
        TabletSettings {
            preserve_aspect: Some(true),
            ..TabletSettings::default()
        },
    )];
    let resolved = resolve_tablet_configurations(&inv, 8, &changes).unwrap();
    assert_eq!(
        (
            resolved[0].settings.preserve_aspect,
            resolved[0].settings.output.clone()
        ),
        (Some(true), Some(TabletOutput::Automatic))
    );
    assert_eq!(inv.devices[0].current.preserve_aspect, Some(false));
    assert!(resolve_tablet_configurations(&inv, 7, &changes).is_err());
    assert!(resolve_tablet_configurations(&inv, 0, &changes).is_err());
    assert!(
        resolve_tablet_configurations(&inv, 8, &[changes[0].clone(), changes[0].clone()]).is_err()
    );
    assert!(
        resolve_tablet_configurations(&inv, 8, &[config(99, TabletSettings::default())]).is_err()
    );

    let mut partial = inv.clone();
    partial.devices[1].defaults.pressure_curve = None;
    partial.devices[1].current.pressure_curve = None;
    let mixed = [
        config(
            1,
            TabletSettings {
                preserve_aspect: Some(true),
                ..TabletSettings::default()
            },
        ),
        config(
            2,
            TabletSettings {
                pressure_curve: Some(TabletPressureCurve { gamma: 2.0 }),
                ..TabletSettings::default()
            },
        ),
    ];
    assert!(resolve_tablet_configurations(&partial, 8, &mixed).is_err());
    assert_eq!(partial.devices[0].current.preserve_aspect, Some(false));
    assert_eq!(
        TabletSettings::default()
            .resolve(&partial.devices[1].defaults)
            .unwrap()
            .pressure_curve,
        None
    );

    TabletSettings {
        buttons: Some(vec![binding(0x14b, Some(0x111)), binding(0x14c, None)]),
        ..TabletSettings::default()
    }
    .validate()
    .unwrap();
    for buttons in [
        vec![binding(30, Some(0x111))],
        vec![binding(0x14b, Some(30))],
        vec![binding(0x14b, Some(0x160))],
        vec![binding(0x14b, None); 2],
        vec![binding(0x14b, None); MAX_TABLET_BUTTON_BINDINGS + 1],
    ] {
        assert!(TabletSettings {
            buttons: Some(buttons),
            ..TabletSettings::default()
        }
        .validate()
        .is_err());
    }

    assert_eq!(inv.tools[0].hardware_serial, inv.tools[1].hardware_serial);
    assert_ne!(
        (inv.tools[0].tool, inv.tools[0].device),
        (inv.tools[1].tool, inv.tools[1].device)
    );
    inv.devices.remove(0);
    assert!(inv.validate().is_err());
    inv.tools.remove(0);
    inv.validate().unwrap();
    inv.tools.push(inv.tools[0].clone());
    assert!(inv.validate().is_err());
}

#[test]
fn tablet_active_area_stroke_normalization_and_pressure_curve() {
    let cropped = TabletArea::default()
        .with_aspect(pt(200.0, 100.0), pt(100.0, 100.0))
        .unwrap();
    assert_eq!(cropped, area(0.25, 0.0, 0.5, 1.0));
    assert_eq!(
        (
            cropped.normalize(pt(0.5, 0.5)).unwrap(),
            cropped.normalize(pt(0.0, 2.0)).unwrap()
        ),
        (pt(0.5, 0.5), pt(0.0, 1.0))
    );
    assert_eq!(
        TabletArea::default()
            .with_aspect(pt(100.0, 100.0), pt(200.0, 100.0))
            .unwrap(),
        area(0.0, 0.25, 1.0, 0.5)
    );
    assert!(cropped.with_aspect(pt(0.0, 100.0), pt(1.0, 1.0)).is_err());
    assert!(cropped.normalize(pt(f64::NAN, 0.0)).is_err());
    for invalid in [
        TabletArea {
            width: 0.0,
            ..cropped
        },
        TabletArea { x: 0.9, ..cropped },
        TabletArea { y: -0.1, ..cropped },
        TabletArea {
            height: f64::INFINITY,
            ..cropped
        },
    ] {
        assert!(invalid.validate().is_err());
    }

    let square = area(0.25, 0.25, 0.5, 0.5);
    assert_eq!(
        square.normalize_stroke(pt(0.5, 0.5)).unwrap(),
        Some(pt(0.5, 0.5))
    );
    assert_eq!(
        square.normalize_stroke(pt(0.25, 0.75)).unwrap(),
        Some(pt(0.0, 1.0))
    );
    for position in [pt(0.1, 0.5), pt(0.8, 0.5), pt(0.5, -0.1), pt(1.1, 0.5)] {
        assert_eq!(square.normalize_stroke(position).unwrap(), None);
        assert!(square.normalize(position).is_ok());
    }
    assert!(square.normalize_stroke(pt(f64::NAN, 0.0)).is_err());

    for gamma in [0.1, 0.5, 1.0, 2.0, 10.0] {
        let curve = TabletPressureCurve { gamma };
        let values = [0.0, 0.25, 0.5, 0.75, 1.0].map(|p| curve.apply(p).unwrap());
        assert_eq!((values[0], values[4]), (0.0, 1.0));
        assert!(values.windows(2).all(|pair| pair[0] < pair[1]));
    }
    assert_eq!(TabletPressureCurve { gamma: 2.0 }.apply(0.5).unwrap(), 0.25);
    for gamma in [0.0, 0.09, 10.1, f64::NAN, f64::INFINITY] {
        assert!(TabletPressureCurve { gamma }.validate().is_err());
    }
    for pressure in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
        assert!(TabletPressureCurve::default().apply(pressure).is_err());
    }
}

#[test]
fn tablet_wire_events_actions_and_replies_are_typed_and_bounded() {
    let axes = TabletToolAxes {
        pressure: Some(0.0),
        distance: Some(0.4),
        tilt_x: Some(-12.0),
        tilt_y: None,
        rotation: Some(270.0),
        slider: Some(-0.5),
        wheel: Some(TabletToolWheel {
            degrees: -15.0,
            clicks: -1,
        }),
        ..TabletToolAxes::default()
    };
    let events = [
        DesktopTabletChange::ProximityIn {
            axes: TabletToolAxes {
                position: Some(pt(30.0, 40.0)),
                ..axes
            },
        },
        DesktopTabletChange::Axes { axes },
        DesktopTabletChange::Tip { down: true },
        DesktopTabletChange::Button {
            button: 0x14b,
            state: DesktopPointerButtonState::Pressed,
        },
        DesktopTabletChange::Frame,
        DesktopTabletChange::Tip { down: false },
        DesktopTabletChange::Button {
            button: 0x14b,
            state: DesktopPointerButtonState::Released,
        },
        DesktopTabletChange::ProximityOut,
        DesktopTabletChange::Frame,
    ]
    .map(|change| DesktopTabletEvent {
        device: 1,
        tool: 3,
        time: InputTime {
            epoch: 2,
            micros: 20,
        },
        change,
        press_sequence: None,
    });
    for event in events {
        event.validate_for(&tool(1, 3)).unwrap();
    }
    roundtrip_bytes(&events.to_vec());
    let wire = serde_json::to_value(axes).unwrap();
    assert_eq!(wire["pressure"], 0.0);
    assert!(!wire.as_object().unwrap().contains_key("tilt_y"));
    assert_eq!(
        serde_json::to_value(TabletToolAxes::default()).unwrap(),
        serde_json::json!({})
    );
    let mut no_pressure = tool(1, 3);
    no_pressure.capabilities.pressure = false;
    assert!(events[0].validate_for(&no_pressure).is_err());
    assert!(events[0].validate_for(&tool(2, 3)).is_err());
    for bad in [
        TabletToolAxes {
            pressure: Some(f64::NAN),
            ..axes
        },
        TabletToolAxes {
            tilt_x: Some(91.0),
            ..axes
        },
        TabletToolAxes {
            rotation: Some(360.0),
            ..axes
        },
    ] {
        assert!(bad.validate().is_err());
    }

    let action = TabletInputAction::Configure {
        request: 4,
        serial: 8,
        configurations: vec![config(1, TabletSettings::default())],
    };
    action.validate().unwrap();
    roundtrip_bytes(&action);
    let reply = TabletDevicesEvent {
        request: Some(4),
        inventory: inventory(),
        outcome: Some(TabletConfigurationOutcome::UnsupportedSetting),
        error: Some("This tablet has no pressure axis.".into()),
    };
    reply.validate().unwrap();
    roundtrip_bytes(&reply);
    assert!(TabletInputAction::Query { request: 0 }.validate().is_err());
    assert!(TabletDevicesEvent {
        request: None,
        ..reply
    }
    .validate()
    .is_err());
}
