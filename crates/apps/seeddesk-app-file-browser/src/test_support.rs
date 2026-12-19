//! Browser-specific admission fixtures and shared resource fixtures.
pub use seeddesk_app_storage::test_support::*;

/// Observe the exact payload a fixture held after real foreground admission,
/// without executing it or exposing operation internals in production builds.
pub fn admitted_file_request(operation: crate::app::FileOperation) -> crate::app::Request {
    operation.into_parts().1
}

/// Builds a synthetic device-service Snapshot for App::removable_read, assigning a strictly
/// increasing revision on each call so subsequent test replies replace earlier ones.
pub fn device_service_reply(
    volumes: &[(
        &str,
        crate::removable_devices_protocol::VolumeState,
        Option<&std::path::Path>,
    )],
) -> crate::removable_devices_protocol::Reply {
    use crate::removable_devices_protocol as wire;
    const SERVICE: &str = "5eedde5c5eedde5c5eedde5c5eedde5c";
    static REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let revision = REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut drives = Vec::new();
    let mut listed = Vec::new();
    for (index, (title, state, mount_point)) in volumes.iter().enumerate() {
        let drive = wire::Drive {
            attachment: wire::Attachment::new(SERVICE, format!("drives/fixture-{index}"), 1),
            title: format!("Fixture drive {index}"),
            detail: "1000 B · USB".into(),
            size: 1000,
            detachable: true,
            media_removable: false,
            ejectable: false,
            can_power_off: false,
            media_available: true,
            sibling_id: String::new(),
            connection_bus: "usb".into(),
            seat: "seat0".into(),
            eligible: true,
            activity: None,
            failure: None,
            image: None,
        };
        let encrypted = matches!(
            state,
            wire::VolumeState::Locked
                | wire::VolumeState::UnlockedIdle
                | wire::VolumeState::UnlockedMounted
        );
        listed.push(wire::Volume {
            attachment: wire::Attachment::new(SERVICE, format!("drives/fixture-{index}/volume"), 1),
            drive: drive.attachment.clone(),
            title: (*title).to_owned(),
            detail: "1000 B".into(),
            state: *state,
            mount_point: mount_point.map(std::path::Path::to_path_buf),
            filesystem: Some(if encrypted { "crypto_LUKS" } else { "ext4" }.into()),
            size: 1000,
            read_only: false,
            eligible: true,
            carries_the_system: false,
            configured: false,
            activity: None,
            failure: None,
            image_source: None,
            unlock_declined: false,
        });
        drives.push(drive);
    }
    wire::Reply {
        snapshot: wire::Snapshot {
            service: SERVICE.to_owned(),
            revision,
            management: Some(wire::Management::Available),
            drives,
            volumes: listed,
            ..wire::Snapshot::default()
        },
        ..wire::Reply::default()
    }
}
