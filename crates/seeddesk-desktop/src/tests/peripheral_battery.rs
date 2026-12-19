fn peripheral_battery_wake(state: DesktopState) -> DesktopState {
    let (state, _) = send_event(state, DesktopEvent::Wake { elapsed_micros: 0 });
    state
}

#[test]
fn peripheral_battery_notices_reach_the_existing_store_once_and_obey_do_not_disturb() {
    for do_not_disturb in [false, true] {
        let mut state = status_state();
        update_persistent_state(&mut state, |persistent| {
            persistent.do_not_disturb = do_not_disturb
        });
        crate::system_status::stand_in(SystemStatus {
            bluetooth: BluetoothStatus {
                checked: true,
                service: true,
                adapter: true,
                powered: true,
                connected: 1,
                connected_devices: vec![crate::system_status::peripheral_battery::DeviceBattery {
                    device_id: "/org/bluez/hci0/dev_AA".into(),
                    name: Some("Mouse".into()),
                    percentage: Some(4),
                }],
                ..BluetoothStatus::default()
            },
            ..SystemStatus::default()
        });
        state = peripheral_battery_wake(state);
        let generation = owned_generation_state(&state);
        let record = generation
            .notifications
            .items
            .iter()
            .find(|record| record.notification.summary == "Battery very low: “Mouse”")
            .expect("the real event hook must retain the prepared notice");
        assert!(record.notification.body.starts_with("4% charge reported."));
        assert!(record.notification.actions.is_empty());
        assert_eq!(
            record.notification.desktop_entry.as_deref(),
            Some(SETTINGS_APPLICATION_ID)
        );
        assert!(matches!(
            record.origin,
            NotificationOrigin::ShellMessage { .. }
        ));
        assert!(record.origin.valid_for(&record.notification));
        assert!(record.unread);
        assert_eq!(
            generation
                .notifications
                .popups
                .contains(&record.notification.key),
            !do_not_disturb
        );
        state = peripheral_battery_wake(state);
        assert_eq!(
            owned_generation_state(&state)
                .notifications
                .items
                .iter()
                .filter(|record| record.notification.summary == "Battery very low: “Mouse”")
                .count(),
            1
        );
    }
    crate::system_status::stand_in(SystemStatus::default());
}

#[test]
fn missing_peripheral_charge_cannot_create_a_shell_warning() {
    let state = status_state();
    crate::system_status::stand_in(SystemStatus {
        bluetooth: BluetoothStatus {
            checked: true,
            service: true,
            adapter: true,
            powered: true,
            connected: 1,
            connected_devices: vec![crate::system_status::peripheral_battery::DeviceBattery {
                device_id: "/org/bluez/hci0/dev_AA".into(),
                name: Some("Mouse".into()),
                percentage: None,
            }],
            ..BluetoothStatus::default()
        },
        ..SystemStatus::default()
    });
    let state = peripheral_battery_wake(state);
    assert!(!owned_generation_state(&state)
        .notifications
        .items
        .iter()
        .any(|record| record.notification.summary.contains("Mouse")));
    crate::system_status::stand_in(SystemStatus::default());
}
