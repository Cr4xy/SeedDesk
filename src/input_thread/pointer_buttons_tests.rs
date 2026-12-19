//! Exact physical-holder sequences through the native seat's production path.
use super::*;

fn seat() -> Seat<VirtualDevice> {
    let mut seat = Seat::new(Led::empty(), PointerPolicy::DeviceDefaults);
    for (id, device) in [
        ("mouse", VirtualDevice::mouse("Mouse")),
        ("pad", VirtualDevice::touchpad("Touchpad")),
    ] {
        assert!(seat.added(id.into(), device, &mut Vec::new()));
    }
    seat
}

fn button(
    seat: &mut Seat<VirtualDevice>,
    id: &str,
    code: u32,
    state: ButtonState,
) -> Option<InputMessage> {
    seat.pointer_button(
        id,
        InputMessage::PointerButton {
            origin: crate::desktop_protocol::PointerButtonOrigin::Native,
            position: Point { x: 10.0, y: 20.0 },
            button: code,
            state,
            time: 12,
            source_time: InputTime {
                epoch: 3,
                micros: 12_000,
            },
            press_sequence: 7,
        },
    )
}

fn edges(messages: &[InputMessage]) -> Vec<(u32, ButtonState)> {
    messages
        .iter()
        .filter_map(|message| match message {
            InputMessage::PointerButton { button, state, .. } => Some((*button, *state)),
            _ => None,
        })
        .collect()
}

fn configure(seat: &mut Seat<VirtualDevice>, settings: PointerSettings) -> Vec<InputMessage> {
    let inventory = seat.configurations.inventory(&seat.devices);
    let id = inventory
        .devices
        .iter()
        .find(|device| device.name == "Touchpad")
        .unwrap()
        .device;
    let mut out = Vec::new();
    assert!(seat
        .command(
            SeatCommand::ConfigurePointerDevices {
                request: 9,
                serial: inventory.serial,
                configurations: vec![PointerDeviceConfiguration {
                    device: id,
                    settings
                }],
            },
            &mut out
        )
        .is_none());
    out
}

#[test]
fn mapped_button_first_press_final_release_ignores_duplicate_and_foreign_edges() {
    seeddesk_test_seal::seal_test!();
    let mut seat = seat();
    let mut out = Vec::new();
    for (id, code, state) in [
        ("mouse", 272, ButtonState::Released),
        ("missing", 272, ButtonState::Pressed),
        ("mouse", 272, ButtonState::Pressed),
        ("mouse", 272, ButtonState::Pressed),
        ("pad", 272, ButtonState::Pressed),
        ("mouse", 273, ButtonState::Pressed),
        ("mouse", 272, ButtonState::Released),
        ("mouse", 272, ButtonState::Released),
        ("pad", 272, ButtonState::Released),
        ("mouse", 273, ButtonState::Released),
    ] {
        out.extend(button(&mut seat, id, code, state));
    }
    assert_eq!(
        edges(&out),
        [
            (272, ButtonState::Pressed),
            (273, ButtonState::Pressed),
            (272, ButtonState::Released),
            (273, ButtonState::Released),
        ]
    );
}

#[test]
fn removal_releases_only_final_holders_before_topology_completion() {
    seeddesk_test_seal::seal_test!();
    for first in ["mouse", "pad"] {
        let mut seat = seat();
        button(&mut seat, "mouse", 272, ButtonState::Pressed).unwrap();
        assert!(button(&mut seat, "pad", 272, ButtonState::Pressed).is_none());
        let second = if first == "mouse" { "pad" } else { "mouse" };
        let mut out = Vec::new();
        let device = seat.devices[first].clone();
        let first_source = seat.configurations.connection(first).unwrap();
        seat.removed(first.into(), &device, &mut out);
        assert!(
            edges(&out).is_empty(),
            "the other physical holder still owns the drag"
        );
        assert_eq!(out.len(), 3);
        assert!(
            matches!(out[0], InputMessage::InputDeviceRemoved { device } if device == first_source)
        );
        assert!(matches!(out[1], InputMessage::PointerDevices { .. }));
        assert!(
            matches!(&out[2], InputMessage::DeviceRemoved { device, keyboard: false } if device == first)
        );
        let device = seat.devices[second].clone();
        let second_source = seat.configurations.connection(second).unwrap();
        out.clear();
        seat.synchronize_pointer(Point { x: 99.0, y: 101.0 }, 4, 8);
        seat.removed(second.into(), &device, &mut out);
        assert_eq!(edges(&out), [(272, ButtonState::Released)]);
        let InputMessage::PointerButton {
            origin,
            position,
            source_time,
            press_sequence,
            ..
        } = &out[0]
        else {
            panic!("release precedes topology completion");
        };
        assert_eq!(
            *origin,
            crate::desktop_protocol::PointerButtonOrigin::NativeRetirement,
            "device removal closes native ownership without a physical release"
        );
        assert_eq!(*position, Point { x: 99.0, y: 101.0 });
        assert_eq!(source_time.epoch, 4);
        assert_eq!(*press_sequence, 8);
        assert_eq!(out.len(), 4);
        assert!(
            matches!(out[1], InputMessage::InputDeviceRemoved { device } if device == second_source)
        );
        assert!(matches!(out[2], InputMessage::PointerDevices { .. }));
        assert!(
            matches!(&out[3], InputMessage::DeviceRemoved { device, keyboard: false } if device == second)
        );
        seat.added(second.into(), device, &mut Vec::new());
        assert!(button(&mut seat, second, 272, ButtonState::Released).is_none());
        assert!(button(&mut seat, second, 272, ButtonState::Pressed).is_some());
    }
}

#[test]
fn touchpad_disable_retires_its_holds_before_confirmation_and_reenable_starts_fresh() {
    seeddesk_test_seal::seal_test!();
    for other_holder in [false, true] {
        let mut seat = seat();
        button(&mut seat, "pad", 272, ButtonState::Pressed).unwrap();
        if other_holder {
            assert!(button(&mut seat, "mouse", 272, ButtonState::Pressed).is_none());
        }
        let pad = seat.devices["pad"].clone();
        let off = PointerSettings {
            enabled: Some(false),
            ..PointerSettings::default()
        };
        let out = configure(&mut seat, off.clone());
        for message in &out {
            if let InputMessage::PointerButton { origin, .. } = message {
                assert_eq!(
                    *origin,
                    crate::desktop_protocol::PointerButtonOrigin::NativeRetirement,
                    "disabling a device cannot manufacture a physical release"
                );
            }
        }
        assert_eq!(
            edges(&out),
            if other_holder {
                vec![]
            } else {
                vec![(272, ButtonState::Released)]
            }
        );
        assert!(matches!(
            out.last().unwrap(),
            InputMessage::PointerDevices {
                request: Some(9),
                error: None,
                ..
            }
        ));
        assert_eq!(pad.settings().enabled, Some(false));
        assert!(!seat.pointer_enabled("pad"));
        assert!(button(&mut seat, "pad", 272, ButtonState::Pressed).is_none());
        assert!(button(&mut seat, "pad", 272, ButtonState::Released).is_none());
        let writes = pad.setting_writes();
        assert!(edges(&configure(&mut seat, off)).is_empty());
        assert_eq!(
            pad.setting_writes(),
            writes,
            "persistence retry issues no redundant setter"
        );
        let out = configure(
            &mut seat,
            PointerSettings {
                enabled: Some(true),
                ..PointerSettings::default()
            },
        );
        assert!(
            edges(&out).is_empty(),
            "enable never resurrects a retired hold"
        );
        assert!(seat.pointer_enabled("pad"));
        assert!(button(&mut seat, "pad", 272, ButtonState::Released).is_none());
        if other_holder {
            assert!(button(&mut seat, "mouse", 272, ButtonState::Released).is_some());
        }
        assert!(button(&mut seat, "pad", 272, ButtonState::Pressed).is_some());
    }
}

#[test]
fn unsupported_or_unconfirmed_enable_change_cannot_retire_a_live_hold() {
    seeddesk_test_seal::seal_test!();
    let mut seat = seat();
    assert_eq!(seat.devices["mouse"].settings().enabled, None);
    let pad = seat.devices["pad"]
        .clone()
        .not_keeping(VirtualSetting::Enabled);
    seat.devices.insert("pad".into(), pad.clone());
    button(&mut seat, "pad", 272, ButtonState::Pressed).unwrap();
    let out = configure(
        &mut seat,
        PointerSettings {
            enabled: Some(false),
            ..PointerSettings::default()
        },
    );
    assert!(edges(&out).is_empty());
    assert!(matches!(
        out.last().unwrap(),
        InputMessage::PointerDevices { error: Some(_), .. }
    ));
    assert_eq!(pad.settings().enabled, Some(true));
    assert!(button(&mut seat, "pad", 272, ButtonState::Released).is_some());
    // The native capability restriction is also enforced before a setter.
    assert!(PointerSettings {
        enabled: Some(false),
        ..PointerSettings::default()
    }
    .resolve(&seat.devices["mouse"].settings())
    .is_err());
}
