use super::*;
use seeddesk_core::gvfs_protocol as gvfs;

fn native(protocol: gvfs::Transport) -> gvfs::Snapshot {
    let handle = gvfs::Handle {
        service: "11111111111111111111111111111111".into(),
        id: "22222222222222222222222222222222".into(),
        epoch: 1,
    };
    let capabilities = gvfs::Capabilities {
        native_list: true,
        native_pull: true,
        stream_read: Some(true),
        read_only_projection: true,
    };
    gvfs::Snapshot {
        service: handle.service.clone(),
        revision: 1,
        readiness: gvfs::Readiness::Ready,
        bridge: None,
        discovery: gvfs::Completeness::Complete,
        imports: Vec::new(),
        devices: vec![gvfs::Device {
            handle: handle.clone(),
            title: "Device".into(),
            transport: protocol,
            can_mount: true,
            usb: Some(gvfs::UsbAddress { bus: 1, device: 4 }),
            capabilities: capabilities.clone(),
            failure: None,
        }],
        mounts: vec![gvfs::Mount {
            handle: gvfs::Handle {
                id: "33333333333333333333333333333333".into(),
                ..handle.clone()
            },
            device: Some(handle),
            title: "Device".into(),
            transport: protocol,
            readiness: gvfs::Readiness::Ready,
            actual_root: Some(PathBuf::from("/run/user/1000/gvfs/device")),
            challenge: None,
            capabilities,
        }],
    }
}

fn service() -> Shared {
    Arc::new((
        Mutex::new(new_service(
            PathBuf::from("/unused-test-home"),
            Preferences::default(),
        )),
        Condvar::new(),
    ))
}

#[test]
fn native_owner_loss_keeps_known_devices_unavailable_independently_of_udisks() {
    let shared = service();
    let initial = native(gvfs::Transport::Mtp);
    assert!(accept_transfers(&shared, Ok(initial.clone())));
    let before = snapshot(&shared.0.lock().unwrap());
    assert!(!before.management_available());
    assert_eq!(before.gvfs.as_ref(), Some(&initial));
    assert!(before.transfer_devices[0].can_open());
    assert!(accept_transfers(
        &shared,
        Err("The phone service stopped.".into())
    ));
    let lost = snapshot(&shared.0.lock().unwrap());
    assert_eq!(lost.gvfs.as_ref(), Some(&initial));
    assert!(matches!(
        lost.transfer_devices[0].state,
        wire::TransferState::Unavailable { .. }
    ));
    assert!(!lost.transfer_devices[0].can_open());
    assert!(!lost.transfer_devices[0].can_import());
    assert!(!accept_transfers(
        &shared,
        Err("The phone service stopped.".into())
    ));
    assert!(accept_transfers(&shared, Ok(initial)));
    assert!(snapshot(&shared.0.lock().unwrap()).transfer_devices[0].can_open());
}

#[test]
fn camera_import_and_phone_open_require_different_proven_capabilities() {
    let camera = native(gvfs::Transport::Gphoto);
    let rows = wire::transfer_rows(&camera, &camera.service, None);
    assert!(!rows[0].can_open());
    assert!(rows[0].can_import());
    assert_eq!(rows[0].primary_label(), Some("Import"));
    let mut phone = native(gvfs::Transport::Mtp);
    for stream in [None, Some(false), Some(true)] {
        phone.mounts[0].capabilities.stream_read = stream;
        assert_eq!(
            wire::transfer_rows(&phone, &phone.service, None)[0].can_open(),
            stream == Some(true)
        );
    }
    phone.mounts[0].actual_root = None;
    assert!(!wire::transfer_rows(&phone, &phone.service, None)[0].can_open());
    phone.mounts[0].actual_root = Some(PathBuf::from("/mapped"));
    phone.mounts[0].capabilities.read_only_projection = false;
    assert!(!wire::transfer_rows(&phone, &phone.service, None)[0].can_open());
}

#[test]
fn native_replug_service_replacement_and_failures_keep_exact_subjects() {
    let shared = service();
    let mut first = native(gvfs::Transport::Mtp);
    assert!(accept_transfers(&shared, Ok(first.clone())));
    let original = snapshot(&shared.0.lock().unwrap()).transfer_devices[0].clone();
    first.devices[0].handle.epoch += 1;
    first.revision += 1;
    assert!(accept_transfers(&shared, Ok(first.clone())));
    let replug = snapshot(&shared.0.lock().unwrap()).transfer_devices[0].clone();
    assert_ne!(replug.native.handle, original.native.handle);
    assert_ne!(replug.attachment, original.attachment);
    assert!(
        replug.mount.is_none(),
        "an old logical mount cannot follow a later USB arrival"
    );
    let prior_revision = shared.0.lock().unwrap().revision;
    let mut old = first.clone();
    old.revision -= 1;
    assert!(!accept_transfers(&shared, Ok(old)));
    assert_eq!(shared.0.lock().unwrap().revision, prior_revision);
    let mut conflicting = first.clone();
    conflicting.devices[0].title = "Unconfirmed title".into();
    assert!(accept_transfers(&shared, Ok(conflicting)));
    let uncertain = snapshot(&shared.0.lock().unwrap());
    assert!(uncertain.gvfs_failure.is_some());
    assert!(!uncertain.transfer_devices[0].can_open());
    assert!(accept_transfers(&shared, Ok(first.clone())));
    let mut mixed = first.clone();
    mixed.mounts[0].handle.service = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
    assert!(accept_transfers(&shared, Ok(mixed)));
    assert!(snapshot(&shared.0.lock().unwrap()).gvfs_failure.is_some());
    for kind in [
        gvfs::FailureKind::Permission,
        gvfs::FailureKind::Busy,
        gvfs::FailureKind::LockedOrNotOffering,
    ] {
        let mut retained = native(gvfs::Transport::Mtp);
        retained.devices[0].failure =
            Some(gvfs::Failure::new(kind, "A useful device explanation."));
        let row = &wire::transfer_rows(&retained, &retained.service, None)[0];
        assert!(row
            .mount
            .as_ref()
            .is_some_and(|mount| matches!(mount.readiness, gvfs::Readiness::Ready)));
        assert!(!row.can_open());
        assert!(!row.can_import());
        assert!(row.can_connect());
        assert!(row.can_disconnect());
        assert_eq!(row.primary_label(), Some("Retry"));
        assert_eq!(row.status(), "A useful device explanation.");
    }
}
