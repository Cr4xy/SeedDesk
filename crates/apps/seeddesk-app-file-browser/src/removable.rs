//! Sidebar adapter for the session device service: never probes disks or decides eligibility
//! locally, and shows no drives while the service or disk manager is unavailable.

use crate::devices::{State, Volume};
use crate::explorer_locale as ui;
use crate::removable_devices_protocol as wire;
use wire::{Attachment, Removal, Snapshot};

/// Row identities belong to accepted rows rather than labels/positions; duplicate subjects are
/// intentionally unbindable, and a checked process-wide allocator prevents ID reuse across browser
/// replacements.
#[derive(Debug, Default)]
pub(crate) struct RowIdentities {
    current: std::collections::BTreeMap<(bool, Attachment), u64>,
}

impl RowIdentities {
    pub(crate) fn accept(&mut self, rows: &[Volume]) {
        use std::collections::BTreeMap;
        use std::sync::atomic::AtomicU64;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut counts = BTreeMap::new();
        for key in rows.iter().filter_map(Self::key) {
            *counts.entry(key).or_insert(0_usize) += 1;
        }
        self.current.retain(|key, _| counts.get(key) == Some(&1));
        for (key, count) in counts {
            if count == 1 {
                self.current.entry(key).or_insert_with(|| {
                    crate::app::next_checked_id(
                        &NEXT,
                        "File Explorer exhausted its device row identities",
                    )
                });
            }
        }
    }

    pub(crate) fn get(&self, row: &Volume) -> Option<u64> {
        self.current.get(&Self::key(row)?).copied()
    }

    fn key(row: &Volume) -> Option<(bool, Attachment)> {
        let attachment = row.attachment.as_ref()?;
        attachment.validate().ok()?;
        Some((row.whole_drive, attachment.clone()))
    }
}

/// A button's semantic identity changes when its actual operation changes.
/// In particular, a saved Mount control must not silently become Open after
/// the same volume mounts. These names are inventory-only, never dispatch.
pub(crate) fn action_identity(ask: &Ask) -> &'static str {
    match ask {
        Ask::Open(_) => "open",
        Ask::Mount(_) => "mount",
        Ask::Unlock(_) => "unlock",
        Ask::Unmount(_) => "unmount",
        Ask::Lock(_) => "lock",
        Ask::Plan(_) => "plan",
        Ask::CloseImage(_) => "close-image",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Open(Attachment),
    Mount(Attachment),
    Unlock(Attachment),
    Unmount(Attachment),
    Lock(Attachment),
    /// Work out what removing this whole drive touches, so the scope can be
    /// shown before any of it starts.
    Plan(Attachment),
    CloseImage(Attachment),
}

impl Ask {
    pub fn request(&self, passphrase: Option<String>) -> wire::Request {
        match self {
            Self::Open(volume) => wire::Request::Open {
                volume: volume.clone(),
            },
            Self::Mount(volume) => wire::Request::Mount {
                volume: volume.clone(),
            },
            Self::Unlock(volume) => wire::Request::Unlock {
                volume: volume.clone(),
                passphrase: passphrase.unwrap_or_default(),
                auto_lock_minutes: 0,
            },
            Self::Unmount(volume) => wire::Request::Unmount {
                volume: volume.clone(),
            },
            Self::Lock(volume) => wire::Request::Lock {
                volume: volume.clone(),
            },
            Self::Plan(drive) => wire::Request::PlanRemoval {
                drive: drive.clone(),
            },
            Self::CloseImage(image) => wire::Request::UnmountImage {
                image: image.clone(),
            },
        }
    }
}

/// Button label for a disk image: closing releases only the session-owned loop device and its mount
/// while leaving the underlying image file untouched.
pub const CLOSE_IMAGE_LABEL: &str = "Unmount Image";

/// Builds sidebar rows grouped under each drive so whole-drive removal stays on the drive row and
/// individual volume buttons only unmount or lock that volume.
pub fn rows(snapshot: &Snapshot) -> Vec<Volume> {
    if !snapshot.management_available() {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let mut placed = std::collections::BTreeSet::new();
    for drive in ordered_drives(snapshot) {
        let volumes = snapshot
            .volumes
            .iter()
            .filter(|volume| volume.drive == drive.attachment)
            .filter(|volume| shown(snapshot, volume))
            .collect::<Vec<_>>();
        if let Some(row) = drive_row(drive, &volumes) {
            rows.push(row);
        }
        for volume in volumes {
            placed.insert(volume.attachment.clone());
            rows.push(volume_row(volume));
        }
    }
    // A volume whose drive the service did not publish is still shown, on its
    // own, rather than disappearing because its grouping is unknown.
    for volume in snapshot
        .volumes
        .iter()
        .filter(|volume| shown(snapshot, volume))
    {
        if !placed.contains(&volume.attachment) {
            rows.push(volume_row(volume));
        }
    }
    rows
}

/// Shows removable volumes, session-owned images, and all encrypted volumes (even fixed/boot disks
/// so lock state is visible); fixed unencrypted filesystems are omitted as reachable via
/// breadcrumbs.
fn shown(snapshot: &Snapshot, volume: &wire::Volume) -> bool {
    volume.eligible
        || volume.state.encrypted()
        || snapshot
            .images
            .iter()
            .any(|image| image.attachment.as_ref() == Some(&volume.drive))
}

/// Drives in the order their rows stand: the ones that come and go first,
/// then everything else, each group by its own identity so that a list does
/// not move under a pointer between two refreshes.
fn ordered_drives(snapshot: &Snapshot) -> Vec<&wire::Drive> {
    let mut drives = snapshot.drives.iter().collect::<Vec<_>>();
    drives.sort_by(|left, right| {
        let rank = |drive: &wire::Drive| u8::from(!drive.eligible);
        rank(left)
            .cmp(&rank(right))
            .then_with(|| left.attachment.hardware.cmp(&right.attachment.hardware))
    });
    drives
}

/// Emits a drive row only if the drive supports an action itself or has no listed volumes (e.g. an
/// unformatted stick), avoiding buttonless container rows.
fn drive_row(drive: &wire::Drive, volumes: &[&wire::Volume]) -> Option<Volume> {
    if !drive.eligible {
        return None;
    }
    let removal = if drive.image.is_some() {
        // The label is this app's, because closing a disk image is not one of
        // the removals a physical drive supports.
        None
    } else {
        drive.supported_removal()
    };
    if removal.is_none() && drive.image.is_none() && !volumes.is_empty() {
        return None;
    }
    let mounted = volumes.iter().any(|volume| volume.state.mounted());
    Some(Volume {
        device: String::new(),
        title: drive.title.clone(),
        detail: drive.detail.clone(),
        // A drive row's state only decides the little mark beside it: whether
        // anything on this drive is currently reachable.
        state: if mounted { State::Mounted } else { State::Idle },
        mount_point: None,
        read_only: false,
        removable: drive.eligible,
        carries_the_system: false,
        attachment: Some(drive.attachment.clone()),
        drive: Some(drive.attachment.clone()),
        removal,
        whole_drive: true,
        activity: drive.activity,
        failure: drive.failure.clone(),
        image: drive.image.clone(),
    })
}

fn volume_row(volume: &wire::Volume) -> Volume {
    Volume {
        device: volume
            .mount_point
            .as_ref()
            .map(|at| at.display().to_string())
            .unwrap_or_default(),
        title: volume.title.clone(),
        detail: volume.detail.clone(),
        state: state_of(volume.state),
        mount_point: volume
            .mount_point
            .as_ref()
            .map(|at| at.display().to_string()),
        read_only: volume.read_only,
        removable: volume.eligible,
        carries_the_system: volume.carries_the_system,
        attachment: Some(volume.attachment.clone()),
        drive: Some(volume.drive.clone()),
        removal: volume.removal(),
        whole_drive: false,
        activity: volume.activity,
        failure: volume.failure.clone(),
        image: volume.image_source.clone(),
    }
}

const fn state_of(state: wire::VolumeState) -> State {
    match state {
        wire::VolumeState::Locked => State::Locked,
        wire::VolumeState::UnlockedIdle => State::UnlockedIdle,
        wire::VolumeState::UnlockedMounted => State::UnlockedMounted,
        wire::VolumeState::Idle => State::Idle,
        wire::VolumeState::Mounted => State::Mounted,
    }
}

pub fn primary(row: &Volume) -> Option<Ask> {
    let attachment = row.attachment.clone()?;
    if row.whole_drive {
        return None;
    }
    match row.state {
        State::Locked => Some(Ask::Unlock(attachment)),
        State::UnlockedIdle | State::Idle => Some(Ask::Mount(attachment)),
        State::UnlockedMounted | State::Mounted => Some(Ask::Open(attachment)),
    }
}

/// Maps a row's secondary action: physical drive removals go through Plan first to show scope
/// before starting, while images close and volumes unmount or lock directly.
pub fn secondary(row: &Volume) -> Option<Ask> {
    let attachment = row.attachment.clone()?;
    if row.whole_drive {
        if row.image.is_some() {
            return Some(Ask::CloseImage(attachment));
        }
        return row.removal.map(|_| Ask::Plan(attachment));
    }
    match row.removal? {
        Removal::Unmount => Some(Ask::Unmount(attachment)),
        Removal::Lock => Some(Ask::Lock(attachment)),
        // A volume's own row never carries one of these; a drive's does, and
        // it is planned rather than performed straight away.
        Removal::Eject | Removal::SafelyRemove | Removal::Disconnect => {
            Some(Ask::Plan(row.drive.clone()?))
        }
    }
}

pub fn secondary_label(row: &Volume) -> Option<&'static str> {
    row.activity
        .is_none()
        .then(|| secondary_room(row))
        .flatten()
}

/// The word that button carries, or would carry while something is happening
/// to this row. The layout keeps its room either way; see
/// [`crate::devices::Volume::primary_room`].
pub fn secondary_room(row: &Volume) -> Option<&'static str> {
    if row.whole_drive {
        if row.image.is_some() {
            return Some(ui::text(CLOSE_IMAGE_LABEL));
        }
        // A drive is not a filesystem, so its word comes only from what the
        // service said the drive supports. There is no state to fall back on.
        return row.removal.map(ui::removal_label);
    }
    row.secondary_room()
}

pub const SERVICE_UNAVAILABLE: &str = "Device service not available";

pub fn management_note(snapshot: &Snapshot) -> Option<String> {
    (!snapshot.management_available()).then(|| ui::text(SERVICE_UNAVAILABLE).to_owned())
}

#[cfg(test)]
mod tests {
    const TEST_SERVICE: &str = "11111111111111111111111111111111";

    use super::*;
    use crate::test_helpers::{device_snapshot, test_drive, test_volume};
    use std::path::PathBuf;

    fn drive(hardware: &str, can_power_off: bool, ejectable: bool) -> wire::Drive {
        wire::Drive {
            media_removable: ejectable,
            ejectable,
            can_power_off,
            ..test_drive(TEST_SERVICE, hardware, hardware)
        }
    }

    fn volume(hardware: &str, on: &wire::Drive, state: wire::VolumeState) -> wire::Volume {
        wire::Volume {
            mount_point: state.mounted().then(|| PathBuf::from("/media/seedtest/x")),
            ..test_volume(TEST_SERVICE, hardware, &on.attachment, hardware, state)
        }
    }

    fn snapshot(drives: Vec<wire::Drive>, volumes: Vec<wire::Volume>) -> Snapshot {
        device_snapshot(TEST_SERVICE, 1, drives, volumes)
    }

    #[test]
    fn accepted_device_row_identity_follows_attachment_across_order_and_recreation() {
        let stick = drive("drives/Stick", true, false);
        let first = volume("volume/one", &stick, wire::VolumeState::Idle);
        let mut second = first.clone();
        second.attachment.hardware = "volume/two".into();
        let mut model = snapshot(vec![stick], vec![first, second]);
        let before = rows(&model);
        let mut ids = RowIdentities::default();
        ids.accept(&before);
        let original = before
            .iter()
            .map(|row| (row.attachment.clone().unwrap(), ids.get(row).unwrap()))
            .collect::<std::collections::BTreeMap<_, _>>();
        model.volumes.reverse();
        model.volumes[0].title = "The same display name".into();
        model.volumes[1].title = "The same display name".into();
        let changed = rows(&model);
        ids.accept(&changed);
        for row in &changed {
            assert_eq!(
                ids.get(row),
                Some(original[row.attachment.as_ref().unwrap()])
            );
        }
        let removed = model.volumes.pop().unwrap();
        ids.accept(&rows(&model));
        model.volumes.push(removed.clone());
        let restored = rows(&model);
        ids.accept(&restored);
        let row = restored
            .iter()
            .find(|row| row.attachment.as_ref() == Some(&removed.attachment))
            .unwrap();
        assert_ne!(ids.get(row), Some(original[&removed.attachment]));
        let mut replacement_browser = RowIdentities::default();
        replacement_browser.accept(&restored);
        assert_ne!(replacement_browser.get(row), ids.get(row));
    }

    #[test]
    fn ambiguous_and_unbound_device_rows_cannot_receive_a_retained_identity() {
        let stick = drive("drives/Stick", true, false);
        let model = snapshot(
            vec![stick.clone()],
            vec![volume("volume/one", &stick, wire::VolumeState::Idle)],
        );
        let accepted = rows(&model);
        let row = accepted[1].clone();
        let mut ids = RowIdentities::default();
        ids.accept(&accepted);
        let before = ids.get(&row).unwrap();
        let mut duplicated = accepted.clone();
        duplicated.push(row.clone());
        ids.accept(&duplicated);
        assert!(ids.get(&row).is_none());
        assert!(ids.get(&accepted[0]).is_some());
        ids.accept(&accepted);
        assert_ne!(ids.get(&row), Some(before));
        let mut fallback = row.clone();
        fallback.attachment = None;
        let mut invalid = row;
        invalid.attachment.as_mut().unwrap().service.clear();
        ids.accept(&[fallback.clone(), invalid.clone()]);
        assert!(ids.get(&fallback).is_none());
        assert!(ids.get(&invalid).is_none());
        assert!(ids.current.is_empty());
    }

    #[test]
    fn a_stick_shows_its_drive_above_its_volume_and_each_offers_only_its_own_action() {
        let stick = drive("drives/Cruzer", true, false);
        let mounted = volume("STICK", &stick, wire::VolumeState::Mounted);
        let listed = super::rows(&snapshot(vec![stick], vec![mounted]));
        assert_eq!(listed.len(), 2);
        assert!(listed[0].whole_drive);
        assert_eq!(listed[0].title, "drives/Cruzer");
        assert_eq!(
            listed[0].primary_action(),
            None,
            "a drive has nothing to open"
        );
        assert_eq!(listed[0].secondary_action(), Some("Safely Remove"));
        assert!(matches!(secondary(&listed[0]), Some(Ask::Plan(_))));

        assert!(!listed[1].whole_drive);
        assert_eq!(listed[1].primary_action(), Some("Open"));
        assert_eq!(
            listed[1].secondary_action(),
            Some("Unmount"),
            "one volume's button unmounts one filesystem and says so"
        );
        assert!(matches!(secondary(&listed[1]), Some(Ask::Unmount(_))));
        assert_eq!(
            listed[1].mount_point.as_deref(),
            Some("/media/seedtest/x"),
            "opening goes where it is actually mounted"
        );
    }

    #[test]
    fn a_drive_that_can_only_be_ejected_says_eject_and_one_that_can_do_neither_gets_no_row() {
        let reader = drive("drives/Reader", false, true);
        let card = volume("PHOTOS", &reader, wire::VolumeState::Mounted);
        let listed = super::rows(&snapshot(vec![reader], vec![card.clone()]));
        assert_eq!(listed[0].secondary_action(), Some("Eject"));

        let plain = drive("drives/Odd", false, false);
        let mut on_plain = card;
        on_plain.drive = plain.attachment.clone();
        let listed = super::rows(&snapshot(vec![plain], vec![on_plain]));
        assert_eq!(listed.len(), 1, "no drive row with nothing to offer");
        assert!(!listed[0].whole_drive);
        assert_eq!(listed[0].secondary_action(), Some("Unmount"));
    }

    #[test]
    fn an_unformatted_stick_is_visible_through_its_drives_own_row() {
        let stick = drive("drives/Blank", true, false);
        let listed = super::rows(&snapshot(vec![stick], Vec::new()));
        assert_eq!(listed.len(), 1);
        assert!(listed[0].whole_drive);
        assert_eq!(listed[0].secondary_action(), Some("Safely Remove"));
    }

    #[test]
    fn an_encrypted_volume_offers_unlock_and_then_lock() {
        let disk = drive("drives/Vault", true, false);
        let locked = volume("SECRET", &disk, wire::VolumeState::Locked);
        let listed = super::rows(&snapshot(vec![disk.clone()], vec![locked.clone()]));
        let row = listed
            .iter()
            .find(|row| !row.whole_drive)
            .expect("a volume");
        assert_eq!(row.primary_action(), Some("Unlock"));
        assert_eq!(row.secondary_action(), None);
        assert!(matches!(primary(row), Some(Ask::Unlock(_))));

        let mut open = locked;
        open.state = wire::VolumeState::UnlockedMounted;
        open.mount_point = Some(PathBuf::from("/media/seedtest/SECRET"));
        let listed = super::rows(&snapshot(vec![disk], vec![open]));
        let row = listed
            .iter()
            .find(|row| !row.whole_drive)
            .expect("a volume");
        assert_eq!(row.primary_action(), Some("Open"));
        assert_eq!(row.secondary_action(), Some("Lock"));
        assert!(matches!(secondary(row), Some(Ask::Lock(_))));
    }

    #[test]
    fn a_disk_image_is_closed_rather_than_ejected_or_powered_down() {
        let mut image = drive("image//home/x/ubuntu.iso", false, false);
        image.image = Some(PathBuf::from("/home/x/ubuntu.iso"));
        image.title = "ubuntu.iso".into();
        let inside = volume("Ubuntu 24.04", &image, wire::VolumeState::Mounted);
        let listed = super::rows(&snapshot(vec![image], vec![inside]));
        assert_eq!(listed.len(), 2);
        assert!(listed[0].whole_drive);
        assert_eq!(
            secondary_label(&listed[0]),
            Some(ui::text(CLOSE_IMAGE_LABEL))
        );
        assert!(matches!(secondary(&listed[0]), Some(Ask::CloseImage(_))));
        assert_eq!(listed[1].primary_action(), Some("Open"));
    }

    #[test]
    fn owned_image_filesystems_stay_listed_despite_the_system_hint() {
        let mut image = drive("image//home/x/fixture.img", false, false);
        image.image = Some(PathBuf::from("/home/x/fixture.img"));
        let mut inside = volume("IMAGE", &image, wire::VolumeState::Mounted);
        inside.eligible = false;
        let mut model = snapshot(vec![image.clone()], vec![inside.clone()]);
        assert!(
            !rows(&model)
                .iter()
                .any(|row| row.attachment.as_ref() == Some(&inside.attachment)),
            "an unowned loop must not gain volume actions"
        );
        model.images.push(wire::Image {
            attachment: Some(image.attachment),
            path: image.image.unwrap(),
            mount_point: inside.mount_point.clone(),
            failure: None,
            activity: None,
        });
        let listed = rows(&model);
        let child = listed
            .iter()
            .find(|row| row.attachment.as_ref() == Some(&inside.attachment))
            .unwrap();
        assert_eq!(child.primary_action(), Some("Open"));
        assert!(!child.whole_drive);
    }

    #[test]
    fn no_drive_is_listed_while_the_disk_manager_is_unreachable() {
        let stick = drive("drives/Cruzer", true, false);
        let idle = volume("STICK", &stick, wire::VolumeState::Idle);
        let mounted = volume("OPEN", &stick, wire::VolumeState::Mounted);
        let mut taken = snapshot(vec![stick], vec![idle, mounted]);
        taken.management = Some(wire::Management::Unavailable {
            reason: "udisks2 is not running".into(),
        });
        assert_eq!(super::rows(&taken), Vec::new());
        assert_eq!(
            management_note(&taken).as_deref(),
            Some(SERVICE_UNAVAILABLE),
            "one plain sentence, not the service's reason"
        );
        taken.management = None;
        assert_eq!(super::rows(&taken), Vec::new());
        assert_eq!(
            management_note(&taken).as_deref(),
            Some(SERVICE_UNAVAILABLE)
        );
        assert!(management_note(&snapshot(Vec::new(), Vec::new())).is_none());
    }

    #[test]
    fn a_row_something_is_happening_to_offers_no_second_press() {
        let stick = drive("drives/Cruzer", true, false);
        let mut busy = volume("STICK", &stick, wire::VolumeState::Mounted);
        busy.activity = Some(wire::Activity::Unmounting);
        let listed = super::rows(&snapshot(vec![stick], vec![busy]));
        let row = listed
            .iter()
            .find(|row| !row.whole_drive)
            .expect("a volume");
        assert_eq!(row.primary_action(), None);
        assert_eq!(row.secondary_action(), None);
        assert_eq!(row.busy_line().as_deref(), Some("Unmounting STICK…"));
    }

    #[test]
    fn a_volume_whose_drive_the_service_did_not_publish_is_still_listed() {
        let orphan = drive("drives/Gone", true, false);
        let volume = volume("STRAY", &orphan, wire::VolumeState::Mounted);
        let listed = super::rows(&snapshot(Vec::new(), vec![volume]));
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].whole_drive);
        assert_eq!(listed[0].title, "STRAY");
    }

    #[test]
    fn every_ask_becomes_exactly_the_request_the_service_declared() {
        let device = Attachment::new(TEST_SERVICE, "drives/Cruzer/volume-1", 3);
        assert_eq!(
            Ask::Open(device.clone()).request(None),
            wire::Request::Open {
                volume: device.clone()
            }
        );
        assert_eq!(
            Ask::Unlock(device.clone()).request(Some("secret".into())),
            wire::Request::Unlock {
                volume: device.clone(),
                passphrase: "secret".into(),
                auto_lock_minutes: 0,
            }
        );
        assert_eq!(
            Ask::CloseImage(device.clone()).request(None),
            wire::Request::UnmountImage { image: device }
        );
    }
}
