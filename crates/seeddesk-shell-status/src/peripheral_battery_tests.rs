use super::super::{
    bluetooth_status, Objects, Shared, BLUETOOTH_ADAPTER_INTERFACE, BLUETOOTH_BATTERY_INTERFACE,
    BLUETOOTH_DEVICE_INTERFACE,
};
use super::*;
use crate::dbus::Value;

const MOUSE: &str = "/org/bluez/hci0/dev_AA";
const KEYBOARD: &str = "/org/bluez/hci0/dev_BB";

fn status(devices: &[(&str, Option<u8>)]) -> BluetoothStatus {
    BluetoothStatus {
        checked: true,
        service: true,
        adapter: true,
        powered: true,
        connected: devices.len(),
        connected_devices: devices
            .iter()
            .map(|(id, percentage)| DeviceBattery {
                device_id: (*id).to_owned(),
                name: Some("Input device".into()),
                percentage: *percentage,
            })
            .collect(),
        ..BluetoothStatus::default()
    }
}

fn levels(policy: &mut Policy, percentage: Option<u8>) -> Vec<BatteryLevel> {
    policy.observe(&status(&[(MOUSE, percentage)]));
    policy.take_notices().into_iter().map(|n| n.level).collect()
}

#[test]
fn threshold_crossings_are_once_per_device_and_critical_escalates() {
    let mut policy = Policy::default();
    for (percentage, expected) in [
        (100, vec![]),
        (21, vec![]),
        (20, vec![BatteryLevel::Low]),
        (20, vec![]),
        (6, vec![]),
        (5, vec![BatteryLevel::Critical]),
        (5, vec![]),
        (0, vec![]),
    ] {
        assert_eq!(
            levels(&mut policy, Some(percentage)),
            expected,
            "{percentage}"
        );
    }
    assert!(policy.take_notices().is_empty());
    let mut initial = Policy::default();
    assert_eq!(levels(&mut initial, Some(0)), vec![BatteryLevel::Critical]);
    assert!(
        levels(&mut initial, Some(10)).is_empty(),
        "critical included low attention"
    );
}

#[test]
fn valid_recovery_rearms_each_threshold_with_hysteresis() {
    let mut policy = Policy::default();
    assert_eq!(levels(&mut policy, Some(5)), vec![BatteryLevel::Critical]);
    for percentage in [6, 7, 5] {
        assert!(levels(&mut policy, Some(percentage)).is_empty());
    }
    assert!(levels(&mut policy, Some(8)).is_empty());
    assert_eq!(levels(&mut policy, Some(5)), vec![BatteryLevel::Critical]);
    for percentage in [21, 24, 20] {
        assert!(levels(&mut policy, Some(percentage)).is_empty());
    }
    assert!(levels(&mut policy, Some(25)).is_empty());
    assert_eq!(levels(&mut policy, Some(20)), vec![BatteryLevel::Low]);
}

#[test]
fn unknown_disconnect_and_provider_loss_cancel_pending_without_rearming_delivered_notices() {
    let mut policy = Policy::default();
    assert_eq!(levels(&mut policy, Some(20)), vec![BatteryLevel::Low]);
    for lost in [
        status(&[(MOUSE, None)]),
        status(&[]),
        BluetoothStatus::default(),
        BluetoothStatus {
            checked: true,
            ..BluetoothStatus::default()
        },
        status(&[(MOUSE, Some(101))]),
    ] {
        policy.observe(&lost);
        assert!(policy.take_notices().is_empty());
        assert!(levels(&mut policy, Some(20)).is_empty());
    }
    policy.observe(&status(&[(MOUSE, Some(5))]));
    policy.observe(&status(&[]));
    assert!(
        policy.take_notices().is_empty(),
        "disconnected pending content is discarded"
    );
    assert_eq!(
        levels(&mut policy, Some(5)),
        vec![BatteryLevel::Critical],
        "an undelivered notice is not acknowledged"
    );
}

#[test]
fn pending_notices_coalesce_to_current_charge_name_and_level() {
    let mut policy = Policy::default();
    policy.observe(&status(&[(MOUSE, Some(20))]));
    let mut current = status(&[(MOUSE, Some(4))]);
    current.connected_devices[0].name = Some("Mouse".into());
    policy.observe(&current);
    assert_eq!(
        policy.take_notices(),
        vec![PeripheralBatteryNotice {
            device_id: MOUSE.into(),
            name: Some("Mouse".into()),
            percentage: 4,
            level: BatteryLevel::Critical,
        }]
    );
    policy.observe(&status(&[(KEYBOARD, Some(20))]));
    policy.observe(&status(&[(KEYBOARD, Some(90))]));
    assert!(
        policy.take_notices().is_empty(),
        "recovery withdraws an undelivered notice"
    );
}

#[test]
fn suppression_uses_exact_identity_even_when_names_match_and_order_changes() {
    let mut policy = Policy::default();
    policy.observe(&status(&[(MOUSE, Some(20)), (KEYBOARD, Some(4))]));
    let notices = policy.take_notices();
    assert_eq!(notices.len(), 2);
    assert_eq!(notices[0].device_id, MOUSE);
    assert_eq!(notices[1].device_id, KEYBOARD);
    policy.observe(&status(&[(KEYBOARD, Some(4)), (MOUSE, Some(20))]));
    assert!(policy.take_notices().is_empty());
    policy.observe(&status(&[(KEYBOARD, Some(8)), (MOUSE, Some(20))]));
    policy.observe(&status(&[(KEYBOARD, Some(5)), (MOUSE, Some(20))]));
    assert_eq!(policy.take_notices()[0].device_id, KEYBOARD);
}

#[test]
fn suppression_memory_is_bounded_and_evicts_only_disconnected_entries() {
    let mut policy = Policy::default();
    let ids: Vec<String> = (0..MAX_TRACKED_DEVICES + 1)
        .map(|n| format!("/org/bluez/hci0/dev_{n:04}"))
        .collect();
    let live: Vec<(&str, Option<u8>)> = ids.iter().map(|id| (id.as_str(), Some(20))).collect();
    policy.observe(&status(&live));
    assert_eq!(policy.take_notices().len(), MAX_TRACKED_DEVICES);
    assert_eq!(policy.devices.len(), MAX_TRACKED_DEVICES);
    policy.observe(&status(&live));
    assert!(
        policy.take_notices().is_empty(),
        "active devices must not evict each other"
    );
    policy.observe(&status(&[(ids.last().unwrap(), Some(20))]));
    assert_eq!(policy.take_notices().len(), 1);
    assert_eq!(policy.devices.len(), MAX_TRACKED_DEVICES);
}

fn properties(entries: &[(&str, Value)]) -> Value {
    Value::Array {
        element: "{sv}".into(),
        items: entries
            .iter()
            .map(|(key, value)| {
                Value::DictEntry(
                    Box::new(Value::Str((*key).into())),
                    Box::new(Value::Variant(Box::new(value.clone()))),
                )
            })
            .collect(),
    }
}

fn objects(connected: bool, battery: Option<Value>) -> Objects {
    let mut interfaces = vec![(
        BLUETOOTH_DEVICE_INTERFACE,
        properties(&[
            ("Connected", Value::Bool(connected)),
            ("Alias", Value::Str("Mouse\u{7}".into())),
        ]),
    )];
    if let Some(value) = battery {
        interfaces.push((
            BLUETOOTH_BATTERY_INTERFACE,
            properties(&[("Percentage", value)]),
        ));
    }
    Objects::of(&[
        (
            "/org/bluez/hci0",
            &[(
                BLUETOOTH_ADAPTER_INTERFACE,
                properties(&[("Powered", Value::Bool(true))]),
            )],
        ),
        (MOUSE, &interfaces),
        (
            KEYBOARD,
            &[(
                BLUETOOTH_BATTERY_INTERFACE,
                properties(&[("Percentage", Value::Byte(1))]),
            )],
        ),
    ])
}

#[test]
fn producer_reads_only_valid_byte_percentages_on_the_exact_connected_device() {
    for value in [0, 5, 20, 100] {
        let reading = bluetooth_status(&objects(true, Some(Value::Byte(value))));
        assert_eq!(reading.connected, 1);
        assert_eq!(
            reading.connected_devices,
            vec![DeviceBattery {
                device_id: MOUSE.into(),
                name: Some("Mouse".into()),
                percentage: Some(value),
            }]
        );
    }
    for value in [
        Value::Byte(101),
        Value::Byte(255),
        Value::Int16(-1),
        Value::Uint32(20),
        Value::Str("5".into()),
        Value::Bool(false),
    ] {
        assert_eq!(
            bluetooth_status(&objects(true, Some(value))).connected_devices[0].percentage,
            None
        );
    }
    assert_eq!(
        bluetooth_status(&objects(true, None)).connected_devices[0].percentage,
        None
    );
    assert!(bluetooth_status(&objects(false, Some(Value::Byte(1))))
        .connected_devices
        .is_empty());
}

#[test]
fn producer_removal_and_stale_signals_cannot_dispatch_an_old_reading() {
    let mut shared = Shared::default();
    shared.observe_bluetooth(bluetooth_status(&objects(true, Some(Value::Byte(5)))));
    shared.invalidate_bluetooth_batteries();
    assert_eq!(
        shared.status.bluetooth.connected_devices[0].percentage,
        None
    );
    assert!(shared.peripheral_battery.take_notices().is_empty());
    shared.observe_bluetooth(bluetooth_status(&objects(true, None)));
    assert!(shared.peripheral_battery.take_notices().is_empty());
    shared.observe_bluetooth(bluetooth_status(&objects(true, Some(Value::Byte(5)))));
    assert_eq!(shared.peripheral_battery.take_notices().len(), 1);
    shared.observe_bluetooth(BluetoothStatus {
        checked: true,
        ..BluetoothStatus::default()
    });
    assert!(shared.status.bluetooth.connected_devices.is_empty());
    shared.observe_bluetooth(bluetooth_status(&objects(true, Some(Value::Byte(5)))));
    assert!(
        shared.peripheral_battery.take_notices().is_empty(),
        "provider recovery does not invent a charge recovery"
    );
}

#[test]
fn notice_content_names_only_reported_charge_and_has_no_device_action() {
    for (level, wording) in [
        (BatteryLevel::Low, "Battery low: “Mouse”"),
        (BatteryLevel::Critical, "Battery very low: “Mouse”"),
    ] {
        let notice = PeripheralBatteryNotice {
            device_id: MOUSE.into(),
            name: Some("Mouse".into()),
            level,
            percentage: 5,
        };
        let (summary, body) = notice.text();
        assert_eq!(summary, wording);
        assert!(body.starts_with("5% charge reported."));
        let unnamed = PeripheralBatteryNotice {
            name: None,
            ..notice
        };
        assert!(unnamed.text().0.starts_with("Bluetooth device"));
    }
}
