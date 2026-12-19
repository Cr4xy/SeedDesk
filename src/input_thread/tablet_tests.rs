use super::super::virtual_seat::VirtualDevice;
use super::*;
fn reply(message: InputMessage) -> TabletDevicesEvent {
    let InputMessage::TabletDevices { event } = message else {
        panic!("not a tablet reply")
    };
    event
}

#[test]
fn tablet_software_configuration_validates_the_whole_batch_and_reads_back_only_accepted_values() {
    let native = VirtualDevice::tablet("Tablet");
    let mut tablets = Tablets::default();
    tablets.added(7, &native);
    tablets.added(8, &native);
    let original = tablets.inventory.clone();
    let choice = TabletSettings {
        active_area: Some(TabletArea {
            x: 0.2,
            y: 0.1,
            width: 0.6,
            height: 0.7,
        }),
        preserve_aspect: Some(true),
        ..Default::default()
    };
    let invalid = TabletSettings {
        active_area: Some(TabletArea {
            width: 2.0,
            ..Default::default()
        }),
        ..Default::default()
    };
    let failed = reply(tablets.configure(
        1,
        original.serial,
        &[
            TabletDeviceConfiguration {
                device: 7,
                settings: choice.clone(),
            },
            TabletDeviceConfiguration {
                device: 8,
                settings: invalid,
            },
        ],
    ));
    assert_eq!(
        failed.outcome,
        Some(TabletConfigurationOutcome::InvalidConfiguration)
    );
    assert_eq!(failed.inventory, original);
    let unsupported = reply(tablets.configure(
        2,
        original.serial,
        &[TabletDeviceConfiguration {
            device: 7,
            settings: TabletSettings {
                pressure_curve: Some(TabletPressureCurve::default()),
                ..Default::default()
            },
        }],
    ));
    assert_eq!(
        unsupported.outcome,
        Some(TabletConfigurationOutcome::UnsupportedSetting)
    );
    assert_eq!(unsupported.inventory, original);
    let accepted = reply(tablets.configure(
        3,
        original.serial,
        &[TabletDeviceConfiguration {
            device: 7,
            settings: choice.clone(),
        }],
    ));
    assert_eq!(accepted.outcome, Some(TabletConfigurationOutcome::Applied));
    assert_eq!(accepted.inventory.devices[0].configured, choice);
    assert_eq!(
        accepted.inventory.devices[0].current.active_area,
        choice.active_area
    );
    assert_eq!(accepted.inventory.devices[1], original.devices[1]);
    let stale = reply(tablets.configure(4, original.serial, &[]));
    assert_eq!(
        stale.outcome,
        Some(TabletConfigurationOutcome::StaleInventory)
    );
    assert_eq!(stale.inventory, accepted.inventory);
    let wire = serde_json::to_vec(&accepted).unwrap();
    assert_eq!(
        serde_json::from_slice::<TabletDevicesEvent>(&wire).unwrap(),
        accepted
    );
}

#[test]
fn tablet_connections_reuse_inventory_identity_and_removal_invalidates_configuration() {
    let native = VirtualDevice::tablet("Pen display")
        .usb(0x1234, 0xabcd)
        .property("ID_PATH", "port-7");
    let mut devices = devices::Devices::default();
    devices.added("pen", &native);
    let device = devices.connection("pen").unwrap();
    let mut tablets = Tablets::default();
    tablets.added(device, &native);
    assert_eq!(
        tablets.inventory.devices[0].identity,
        devices::identity(&native)
    );
    assert_eq!(
        tablets.inventory.devices[0].size_mm,
        Some(Point { x: 200.0, y: 100.0 })
    );
    let serial = tablets.inventory.serial;
    tablets.removed(device);
    assert!(tablets.inventory.devices.is_empty());
    assert_ne!(tablets.inventory.serial, serial);
    let reply = reply(tablets.configure(1, serial, &[]));
    assert_eq!(
        reply.outcome,
        Some(TabletConfigurationOutcome::StaleInventory)
    );
}
