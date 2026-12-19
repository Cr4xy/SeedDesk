use super::topology::*;
use super::*;
use std::{fs, os::unix::fs::symlink, path::Path};

fn edid() -> Vec<u8> {
    let mut bytes = vec![0; 128];
    bytes[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
    bytes[8..10].copy_from_slice(&0x1025_u16.to_be_bytes());
    bytes[12..16].copy_from_slice(&42_u32.to_le_bytes());
    bytes[18] = 1;
    bytes[19] = 4;
    bytes[127] = 0_u8.wrapping_sub(
        bytes[..127]
            .iter()
            .fold(0_u8, |sum, byte| sum.wrapping_add(*byte)),
    );
    bytes
}

fn connector(root: &Path, name: &str, bus: u32, edid: &[u8]) -> PhysicalOutputTarget {
    let sys = root.join("sys");
    let actual = sys.join("devices/gpu").join(name);
    let adapter = sys.join("devices/gpu").join(format!("i2c-{bus}"));
    fs::create_dir_all(&actual).unwrap();
    fs::create_dir_all(&adapter).unwrap();
    fs::create_dir_all(sys.join("class/drm")).unwrap();
    fs::create_dir_all(sys.join("class/i2c-dev").join(format!("i2c-{bus}"))).unwrap();
    seeddesk_atomic_file::write(actual.join("status"), b"connected\n").unwrap();
    seeddesk_atomic_file::write(actual.join("edid"), edid).unwrap();
    symlink(&actual, sys.join("class/drm").join(name)).unwrap();
    symlink(&adapter, actual.join("ddc")).unwrap();
    let link = sys.join("class/i2c-dev").join(format!("i2c-{bus}/device"));
    if !link.exists() {
        symlink(&adapter, link).unwrap();
    }
    PhysicalOutputTarget {
        name: name.into(),
        incarnation: 1,
        capability_revision: 2,
        monitor_fingerprint: crate::desktop_protocol::DisplayMonitorIdentity::from_edid(edid)
            .fingerprint()
            .map(str::to_owned),
    }
}

#[test]
fn discovery_follows_only_live_external_connector_ddc_links() {
    let directory = tempfile::tempdir().unwrap();
    let live = connector(directory.path(), "card0-DP-1", 2, &edid());
    let panel = connector(directory.path(), "card0-eDP-1", 3, &edid());
    let disconnected = connector(directory.path(), "card0-HDMI-A-1", 4, &edid());
    seeddesk_atomic_file::write(
        directory
            .path()
            .join("sys/devices/gpu/card0-HDMI-A-1/status"),
        b"disconnected\n",
    )
    .unwrap();
    let found = discover_at(&directory.path().join("sys"), &[live, panel, disconnected]).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].bus, 2);
    assert!(!external_connector("card0-LVDS-1"));
    assert!(!external_connector("../card0-DP-1"));
    assert!(external_connector("card1-DP-3-1"));
}

#[test]
fn sysfs_discovery_refuses_shared_bus_and_duplicate_edid_outside_our_inventory() {
    for shared_bus in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let first = connector(directory.path(), "card0-DP-1", 2, &edid());
        let mut other = edid();
        if shared_bus {
            other[12] += 1;
            other[127] -= 1;
        }
        connector(
            directory.path(),
            "card0-HDMI-A-1",
            if shared_bus { 2 } else { 3 },
            &other,
        );
        assert!(discover_at(&directory.path().join("sys"), &[first])
            .unwrap()
            .is_empty());
    }
}

#[test]
fn unknown_edid_adapter_alias_and_non_kernel_link_are_unavailable() {
    for mode in 0..3 {
        let directory = tempfile::tempdir().unwrap();
        let mut target = connector(directory.path(), "card0-DP-1", 2, &edid());
        if mode == 0 {
            target.monitor_fingerprint = None;
        }
        if mode == 1 {
            let link = directory.path().join("sys/class/i2c-dev/i2c-2/device");
            fs::remove_file(&link).unwrap();
            symlink(directory.path(), link).unwrap();
        }
        if mode == 2 {
            let link = directory.path().join("sys/devices/gpu/card0-DP-1/ddc");
            fs::remove_file(&link).unwrap();
            fs::create_dir(directory.path().join("i2c-2")).unwrap();
            symlink(directory.path().join("i2c-2"), link).unwrap();
        }
        assert!(discover_at(&directory.path().join("sys"), &[target])
            .unwrap()
            .is_empty());
    }
}
