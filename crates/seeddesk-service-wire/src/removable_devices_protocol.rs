//! Single live snapshot model owned by `crates/seeddesk-storage-services/src/removable_devices.rs`
//! (udisks2/polkit) so windows never disagree or prompt for passphrases twice.
//! This module never talks to a bus, mounts anything, or stores secrets; it only holds shared
//! types, eligibility rules, removal naming, and packet framing.

use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::MetadataExt,
        net::{SocketAddr, UnixStream},
    },
    path::PathBuf,
    time::Duration,
};

/// The registered application whose background half is the service.
pub const SERVICE_APPLICATION: &str = "removable-devices-service";
/// The argument that runs that background half rather than a window.
pub const SERVICE_ARGUMENT: &str = "--seeddesk-removable-devices-service";

/// Holds a complete snapshot of a busy machine: every drive, every volume,
/// every mounted image and the notices waiting to be shown.
pub const MAX_PACKET: usize = 4 * 1024 * 1024;
/// More drives than a machine with a full card reader and a hub of disks has.
pub const MAX_DRIVES: usize = 128;
/// More volumes than those drives can present.
pub const MAX_VOLUMES: usize = 1024;
/// How many disk images this session may have open at once.
pub const MAX_IMAGES: usize = 32;
/// A LUKS passphrase longer than this is not one somebody typed.
pub const MAX_PASSPHRASE_BYTES: usize = 4096;
/// How many arrival notices the service keeps waiting for a shell to show.
pub const MAX_ARRIVALS: usize = 16;

/// USB external SSDs report fixed media to the kernel; udisks2's ConnectionBus identifies
/// hot-pluggable enclosures.
pub const HOT_PLUGGABLE_BUSES: [&str; 4] = ["usb", "sdio", "ieee1394", "firewire"];

/// Hardware-reported identity plus a monotonic arrival counter, never `/dev/sdb1` (device nodes are
/// reused immediately).
/// Prevents a reply prepared for one disk from acting on a different disk that later inherited its
/// node.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    /// The actual service process that allocated this arrival. A replacement
    /// service cannot accept an old window's saved subject.
    #[serde(deserialize_with = "deserialize_service")]
    pub service: String,
    pub hardware: String,
    pub arrival: u64,
}

impl Attachment {
    pub fn new(service: impl Into<String>, hardware: impl Into<String>, arrival: u64) -> Self {
        Self {
            service: service.into(),
            hardware: hardware.into(),
            arrival,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_service(&self.service) || self.hardware.is_empty() || self.arrival == 0 {
            return Err("That device no longer has a current connection. Choose it again.".into());
        }
        Ok(())
    }

    /// Whether these name the same hardware in one service, across arrivals
    /// of it. Useful for finding a row again after a replug; never for
    /// deciding that an operation may go ahead.
    pub fn same_hardware(&self, other: &Self) -> bool {
        self.service == other.service && self.hardware == other.hardware
    }
}

/// A service creation identity is minted by the service, never by a reader.
pub fn valid_service(value: &str) -> bool {
    crate::user_service_socket::is_nonzero_lower_hex_32(value)
}

fn deserialize_service<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<String, D::Error> {
    let value = String::deserialize(reader)?;
    if !valid_service(&value) {
        return Err(serde::de::Error::custom(
            "invalid removable service incarnation",
        ));
    }
    Ok(value)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeState {
    /// Encrypted and closed.
    Locked,
    /// Encrypted, open, and its filesystem is not mounted.
    UnlockedIdle,
    UnlockedMounted,
    /// Not encrypted, and not mounted.
    Idle,
    Mounted,
}

impl VolumeState {
    pub const fn encrypted(self) -> bool {
        matches!(
            self,
            Self::Locked | Self::UnlockedIdle | Self::UnlockedMounted
        )
    }

    pub const fn mounted(self) -> bool {
        matches!(self, Self::UnlockedMounted | Self::Mounted)
    }

    pub const fn primary_action(self) -> &'static str {
        match self {
            Self::Locked => "Unlock",
            Self::UnlockedIdle | Self::Idle => "Mount",
            Self::UnlockedMounted | Self::Mounted => "Open",
        }
    }
}

/// In-flight operation on a row; UI withholds action buttons while set so a second press cannot
/// start a duplicate operation (e.g. double unmount).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Mounting,
    Unmounting,
    Unlocking,
    Locking,
    Ejecting,
    PoweringOff,
    Disconnecting,
}

impl Activity {
    /// What to put in the busy line, without a trailing ellipsis.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mounting => "Mounting",
            Self::Unmounting => "Unmounting",
            Self::Unlocking => "Unlocking",
            Self::Locking => "Locking",
            Self::Ejecting => "Ejecting",
            Self::PoweringOff => "Preparing for removal",
            Self::Disconnecting => "Disconnecting",
        }
    }
}

/// Honest removal action names: calling a mere unmount "Eject" misleads users into pulling a
/// still-powered cable with no recovery afterward.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Removal {
    /// One filesystem stops being reachable. The drive stays powered and
    /// everything else on it stays mounted.
    Unmount,
    /// The filesystem inside an encrypted container is unmounted and the
    /// container is closed. The key is gone from the kernel afterwards.
    Lock,
    /// The medium leaves a drive that stays where it is: an optical disc, or
    /// a card the reader can push out.
    Eject,
    /// Everything on the drive is unmounted, every container it carries is
    /// closed, and the drive is powered down. This is the one that means the
    /// cable may be pulled.
    SafelyRemove,
    /// A phone or camera transfer session ends.
    Disconnect,
}

impl Removal {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unmount => "Unmount",
            Self::Lock => "Lock",
            Self::Eject => "Eject",
            Self::SafelyRemove => "Safely Remove",
            Self::Disconnect => "Disconnect",
        }
    }

    pub const fn activity(self) -> Activity {
        match self {
            Self::Unmount => Activity::Unmounting,
            Self::Lock => Activity::Locking,
            Self::Eject => Activity::Ejecting,
            Self::SafelyRemove => Activity::PoweringOff,
            Self::Disconnect => Activity::Disconnecting,
        }
    }

    pub const fn completed(self) -> &'static str {
        match self {
            Self::Unmount => "Unmounted",
            Self::Lock => "Locked",
            Self::Eject => "Ejected",
            Self::SafelyRemove => "Ready to remove",
            Self::Disconnect => "Disconnected",
        }
    }
}

/// Plain udisks2 block-device facts decoupled from D-Bus replies so eligibility rules stay pure and
/// testable without a disk manager.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockFacts {
    /// udisks2 `HintSystem`: this device belongs to the running machine.
    pub hint_system: bool,
    /// udisks2 `HintIgnore`: do not present this device at all.
    pub hint_ignore: bool,
    /// udisks2 `HintAuto`: this device may be mounted without being asked for.
    pub hint_auto: bool,
    /// Whether `/etc/fstab` or `/etc/crypttab` names this device. The
    /// machine's own arrangement for it outranks anything this desktop would
    /// do on its own.
    pub configured: bool,
    pub read_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriveFacts {
    /// udisks2 `Removable`: the drive itself can be detached.
    pub removable: bool,
    /// udisks2 `MediaRemovable`: the medium inside it can be.
    pub media_removable: bool,
    pub ejectable: bool,
    pub can_power_off: bool,
    /// udisks2 `ConnectionBus`, lower case, empty when it says nothing.
    pub connection_bus: String,
    /// udisks2 `Seat`, empty when it says nothing.
    pub seat: String,
    pub optical: bool,
    /// udisks2 `MediaAvailable`: whether there is anything in the drive.
    pub media_available: bool,
}

/// Eligible if detachable or on a hot-pluggable bus (enclosures count even when internal media is
/// fixed) and unassigned or matching `session_seat` (multi-seat isolation).
pub fn drive_is_removable_media(drive: &DriveFacts, session_seat: &str) -> bool {
    let seat_matches =
        drive.seat.is_empty() || session_seat.is_empty() || drive.seat == session_seat;
    let hot_pluggable_bus = HOT_PLUGGABLE_BUSES.contains(&drive.connection_bus.as_str());
    seat_matches && (hot_pluggable_bus || drive.removable || drive.media_removable || drive.optical)
}

/// Excludes `HintIgnore` (hidden by device), `HintSystem`, and `fstab`/`crypttab` entries
/// (system-managed mounts the desktop must not control).
pub fn volume_is_eligible(block: &BlockFacts, drive_is_removable: bool) -> bool {
    drive_is_removable && !block.hint_ignore && !block.hint_system && !block.configured
}

/// Requires both user preference and udisks2 `HintAuto`; `HintAuto = false` suppresses auto-mount
/// even when the user preference is enabled.
pub fn mounts_automatically(
    block: &BlockFacts,
    drive_is_removable: bool,
    preference: bool,
) -> bool {
    preference && block.hint_auto && volume_is_eligible(block, drive_is_removable)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drive {
    pub attachment: Attachment,
    pub title: String,
    pub detail: String,
    pub size: u64,
    pub detachable: bool,
    pub media_removable: bool,
    pub ejectable: bool,
    pub can_power_off: bool,
    /// Whether there is a medium in it. A card reader slot with no card and an
    /// optical drive with no disc are both this, and neither has anything to
    /// eject or open.
    pub media_available: bool,
    /// udisks2 SiblingId; powering off one sibling can power off all slots on the physical device.
    pub sibling_id: String,
    pub connection_bus: String,
    pub seat: String,
    pub eligible: bool,
    pub activity: Option<Activity>,
    /// What went wrong the last time something was asked of it, kept until
    /// the next attempt so the row can offer that attempt.
    pub failure: Option<String>,
    /// The disk image behind this drive, when it is a loop device this
    /// session set up.
    pub image: Option<PathBuf>,
}

impl Drive {
    /// Drive-level removal (`SafelyRemove` for power-off, `Eject` for ejectable media); returns
    /// `None` rather than mislabeling an unmount when neither is supported.
    pub fn supported_removal(&self) -> Option<Removal> {
        if !self.eligible {
            return None;
        }
        if self.can_power_off {
            return Some(Removal::SafelyRemove);
        }
        // An empty tray or card-reader slot has no medium to eject; offering Eject there would
        // always fail.
        if self.ejectable && self.media_available {
            return Some(Removal::Eject);
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Volume {
    pub attachment: Attachment,
    pub drive: Attachment,
    pub title: String,
    pub detail: String,
    pub state: VolumeState,
    /// Where its contents actually are. This is what "Open" opens, and it is
    /// never guessed from a label.
    pub mount_point: Option<PathBuf>,
    pub filesystem: Option<String>,
    pub size: u64,
    pub read_only: bool,
    pub eligible: bool,
    /// Whether the running system stands on this volume, or on anything
    /// layered above it.
    pub carries_the_system: bool,
    /// Whether `fstab` or `crypttab` names it.
    pub configured: bool,
    pub activity: Option<Activity>,
    pub failure: Option<String>,
    pub image_source: Option<PathBuf>,
    /// Whether a passphrase prompt for this volume has been closed without an
    /// answer. Nothing asks again until the person does, or until the volume
    /// arrives again.
    pub unlock_declined: bool,
}

impl Volume {
    pub fn open_path(&self) -> Option<&std::path::Path> {
        self.mount_point.as_deref()
    }

    /// Returns `None` when `carries_the_system` is true: the kernel refuses to unmount or close a
    /// container backing the running root.
    pub fn removal(&self) -> Option<Removal> {
        if self.carries_the_system {
            return None;
        }
        match self.state {
            VolumeState::Locked | VolumeState::Idle => None,
            VolumeState::UnlockedIdle | VolumeState::UnlockedMounted => Some(Removal::Lock),
            VolumeState::Mounted => Some(Removal::Unmount),
        }
    }
}

/// Precomputed scope of a whole-drive removal so users see sibling card-reader slots that power-off
/// will also switch off before in-flight writes are lost.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovalPlan {
    pub drive: Attachment,
    pub action: Option<Removal>,
    pub drive_title: String,
    pub unmounting: Vec<String>,
    pub locking: Vec<String>,
    /// The other drives the same power-off affects.
    pub also_affected: Vec<String>,
    pub powers_off: bool,
    /// Why there is nothing to do, for a drive that supports no removal and
    /// has nothing mounted.
    pub refusal: Option<String>,
}

impl RemovalPlan {
    pub fn summary(&self) -> String {
        if let Some(refusal) = &self.refusal {
            return refusal.clone();
        }
        let mut parts = Vec::new();
        match self.unmounting.len() {
            0 => {}
            1 => parts.push(format!("{} will be unmounted.", self.unmounting[0])),
            _ => parts.push(format!(
                "{} filesystems will be unmounted: {}.",
                self.unmounting.len(),
                self.unmounting.join(", ")
            )),
        }
        match self.locking.len() {
            0 => {}
            1 => parts.push(format!("{} will be locked.", self.locking[0])),
            _ => parts.push(format!(
                "{} encrypted volumes will be locked: {}.",
                self.locking.len(),
                self.locking.join(", ")
            )),
        }
        if self.powers_off {
            parts.push(format!("{} will be powered down.", self.drive_title));
        }
        if !self.also_affected.is_empty() {
            parts.push(format!(
                "This is one part of the same device, so {} {} switched off with it: {}.",
                if self.also_affected.len() == 1 {
                    "is"
                } else {
                    "are"
                },
                if self.also_affected.len() == 1 {
                    "also"
                } else {
                    "also all"
                },
                self.also_affected.join(", ")
            ));
        }
        if parts.is_empty() {
            return format!("Nothing on {} is in use.", self.drive_title);
        }
        parts.join(" ")
    }
}

/// A plan that arrives without its removal scope cannot be confirmed: the
/// window has nothing to attest to.
pub const LEGACY_REMOVAL_REFUSAL: &str =
    "This window cannot verify what removing the drive will affect. Reopen the window, then try again.";
/// A refusal carries no replacement plan: reviewing it requires another gesture.
pub const REMOVAL_SCOPE_CHANGED: &str =
    "What removing this drive would affect has changed. Review Changes, then confirm again.";

/// The immutable identity-bearing counterpart of the displayed RemovalPlan.
/// Transient activity, failures and unrelated devices are deliberately absent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovalScope {
    pub drive: Attachment,
    pub action: Option<Removal>,
    pub drives: Vec<RemovalDriveScope>,
    pub volumes: Vec<RemovalVolumeScope>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovalDriveScope {
    pub attachment: Attachment,
    pub title: String,
    pub sibling_id: String,
    pub eligible: bool,
    pub can_power_off: bool,
    pub ejectable: bool,
    pub media_available: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemovalVolumeScope {
    pub attachment: Attachment,
    pub drive: Attachment,
    pub title: String,
    pub state: VolumeState,
    pub mount_point: Option<PathBuf>,
    pub eligible: bool,
    pub carries_the_system: bool,
    pub configured: bool,
}

impl RemovalScope {
    pub fn validate(&self) -> Result<(), String> {
        use std::collections::BTreeSet;
        self.drive.validate()?;
        if self.drives.is_empty()
            || self.drives.len() > MAX_DRIVES
            || self.volumes.len() > MAX_VOLUMES
            || !matches!(
                self.action,
                None | Some(Removal::Unmount | Removal::Eject | Removal::SafelyRemove)
            )
        {
            return Err("The removal scope is invalid. Choose the drive again.".into());
        }
        let mut drives = BTreeSet::new();
        for drive in &self.drives {
            drive.attachment.validate()?;
            if drive.attachment.service != self.drive.service || !drives.insert(&drive.attachment) {
                return Err("The removal scope contains a different device connection.".into());
            }
        }
        if !drives.contains(&self.drive) {
            return Err("The removal scope lost its drive. Choose it again.".into());
        }
        let mut volumes = BTreeSet::new();
        for volume in &self.volumes {
            volume.attachment.validate()?;
            if volume.attachment.service != self.drive.service
                || !drives.contains(&volume.drive)
                || !volumes.insert(&volume.attachment)
            {
                return Err("The removal scope contains a different volume connection.".into());
            }
        }
        Ok(())
    }

    pub fn validate_for(&self, drive: &Attachment, action: Removal) -> Result<(), String> {
        self.validate()?;
        if &self.drive != drive || self.action != Some(action) {
            return Err(
                "The removal scope belongs to a different action. Choose the drive again.".into(),
            );
        }
        Ok(())
    }
}

/// Includes idle volumes and sorts by attachment so observer ordering cannot invalidate
/// confirmation.
pub fn removal_scope(drive: &Drive, volumes: &[Volume], drives: &[Drive]) -> RemovalScope {
    let action = plan_removal(drive, volumes, drives).action;
    let mut affected = drives
        .iter()
        .filter(|other| removal_includes_drive(drive, other, action))
        .map(|other| RemovalDriveScope {
            attachment: other.attachment.clone(),
            title: other.title.clone(),
            sibling_id: other.sibling_id.clone(),
            eligible: other.eligible,
            can_power_off: other.can_power_off,
            ejectable: other.ejectable,
            media_available: other.media_available,
        })
        .collect::<Vec<_>>();
    affected.sort_by(|a, b| a.attachment.cmp(&b.attachment));
    let mut volumes = volumes
        .iter()
        .filter(|volume| {
            affected
                .iter()
                .any(|drive| drive.attachment == volume.drive)
        })
        .map(|volume| RemovalVolumeScope {
            attachment: volume.attachment.clone(),
            drive: volume.drive.clone(),
            title: volume.title.clone(),
            state: volume.state,
            mount_point: volume.mount_point.clone(),
            eligible: volume.eligible,
            carries_the_system: volume.carries_the_system,
            configured: volume.configured,
        })
        .collect::<Vec<_>>();
    volumes.sort_by(|a, b| a.attachment.cmp(&b.attachment));
    RemovalScope {
        drive: drive.attachment.clone(),
        action,
        drives: affected,
        volumes,
    }
}

/// Pure removal planner shared by UI confirmation and service execution so the previewed scope
/// matches what is actually performed.
pub fn plan_removal(drive: &Drive, volumes: &[Volume], drives: &[Drive]) -> RemovalPlan {
    let action = drive.supported_removal().or_else(|| {
        volumes
            .iter()
            .any(|volume| volume.drive == drive.attachment && volume.state.mounted())
            .then_some(Removal::Unmount)
    });
    let mine = |volume: &Volume| {
        volume.drive == drive.attachment
            || drives.iter().any(|other| {
                volume.drive == other.attachment && removal_includes_drive(drive, other, action)
            })
    };
    let unmounting = volumes
        .iter()
        .filter(|volume| mine(volume) && volume.state.mounted())
        .map(|volume| volume.title.clone())
        .collect::<Vec<_>>();
    let locking = volumes
        .iter()
        .filter(|volume| {
            mine(volume)
                && matches!(
                    volume.state,
                    VolumeState::UnlockedIdle | VolumeState::UnlockedMounted
                )
        })
        .map(|volume| volume.title.clone())
        .collect::<Vec<_>>();
    let powers_off = action == Some(Removal::SafelyRemove);
    // Siblings only matter for a power-off: ejecting one card does not switch
    // the reader's other slots off, and unmounting one filesystem touches
    // nothing else at all.
    let also_affected = if powers_off && !drive.sibling_id.is_empty() {
        drives
            .iter()
            .filter(|other| {
                other.sibling_id == drive.sibling_id
                    && !other.attachment.same_hardware(&drive.attachment)
            })
            .map(|other| other.title.clone())
            .collect()
    } else {
        Vec::new()
    };
    let refusal = if action.is_none() {
        Some(format!(
            "{} cannot be powered down or ejected from here, and nothing on it is mounted. Unplug it when its light stops.",
            drive.title
        ))
    } else {
        None
    };
    RemovalPlan {
        drive: drive.attachment.clone(),
        action,
        drive_title: drive.title.clone(),
        unmounting,
        locking,
        also_affected,
        powers_off,
        refusal,
    }
}

fn removal_includes_drive(selected: &Drive, other: &Drive, action: Option<Removal>) -> bool {
    other.attachment == selected.attachment
        || (action == Some(Removal::SafelyRemove)
            && !selected.sibling_id.is_empty()
            && other.sibling_id == selected.sibling_id)
}

/// A disk image this session has mounted read-only through a loop device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    /// The loop drive the image is behind.
    /// It is explicitly absent while the admitted image has no loop yet.
    #[serde(deserialize_with = "Option::deserialize")]
    pub attachment: Option<Attachment>,
    /// The image file. It is opened read-only and is never written to.
    pub path: PathBuf,
    pub mount_point: Option<PathBuf>,
    pub failure: Option<String>,
    pub activity: Option<Activity>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferProtocol {
    Mtp,
    Ptp,
}

impl TransferProtocol {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mtp => "Phone",
            Self::Ptp => "Camera",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TransferState {
    Connecting,
    Ready,
    Permission {
        hint: String,
    },
    Busy {
        hint: String,
    },
    Unavailable {
        reason: String,
    },
    /// The device is there but is not offering its files: a phone that is
    /// locked, or one whose USB mode is still set to charging.
    NotOffering {
        hint: String,
    },
    /// SeedDesk has no supported way to browse this device on this machine.
    /// The reason names what is missing rather than implying the device is at
    /// fault.
    Unsupported {
        reason: String,
    },
}

/// Phone or camera (MTP/PTP) on the bus; never a block device or partition table, carried in the
/// model so plugging in a phone surfaces status rather than silence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferDevice {
    pub attachment: Attachment,
    pub title: String,
    pub detail: String,
    pub protocol: TransferProtocol,
    pub state: TransferState,
    pub owner_available: bool,
    /// The exact common owner's attachment, with its USB evidence and
    /// capabilities. The removable attachment above is only notice identity.
    pub native: crate::gvfs_protocol::Device,
    /// One logical mount for this exact attachment; never the aggregate bridge.
    pub mount: Option<crate::gvfs_protocol::Mount>,
}

impl TransferDevice {
    pub fn available(&self) -> bool {
        self.owner_available && matches!(self.state, TransferState::Ready)
    }

    pub fn can_connect(&self) -> bool {
        self.owner_available
            && self.native.can_mount
            && !matches!(
                self.state,
                TransferState::Connecting | TransferState::Unsupported { .. }
            )
    }

    pub fn can_open(&self) -> bool {
        self.available()
            && self.protocol == TransferProtocol::Mtp
            && self.mount.as_ref().is_some_and(|mount| {
                matches!(mount.readiness, crate::gvfs_protocol::Readiness::Ready)
                    && mount.capabilities.stream_read == Some(true)
                    && mount.capabilities.read_only_projection
                    && mount.actual_root.is_some()
            })
    }

    pub fn can_import(&self) -> bool {
        let capabilities = self
            .mount
            .as_ref()
            .map_or(&self.native.capabilities, |m| &m.capabilities);
        self.available() && capabilities.native_list && capabilities.native_pull
    }

    pub fn primary_label(&self) -> Option<&'static str> {
        if !self.owner_available
            || matches!(
                self.state,
                TransferState::Connecting | TransferState::Unsupported { .. }
            )
        {
            return None;
        }
        if self.can_open() {
            Some("Open")
        } else if self.can_connect()
            && (!self.available()
                || self.mount.as_ref().is_some_and(|mount| {
                    matches!(
                        mount.readiness,
                        crate::gvfs_protocol::Readiness::Failed { .. }
                    )
                }))
        {
            Some("Retry")
        } else if self.protocol == TransferProtocol::Ptp && self.can_import() {
            Some("Import")
        } else if self.native.can_mount && self.mount.is_none() {
            Some("Connect")
        } else if self.can_import() {
            Some("Import")
        } else {
            None
        }
    }

    pub fn can_disconnect(&self) -> bool {
        self.owner_available && self.mount.is_some()
    }

    pub fn status(&self) -> &str {
        match &self.state {
            TransferState::Connecting => "Connecting…",
            TransferState::Ready if self.can_open() => {
                "Connected · open to browse and change files"
            }
            TransferState::Ready => "Import selected files to a local folder",
            TransferState::Permission { hint }
            | TransferState::Busy { hint }
            | TransferState::NotOffering { hint } => hint,
            TransferState::Unavailable { reason } | TransferState::Unsupported { reason } => reason,
        }
    }
}

/// What a phone or camera that offers no files is told to do, when the
/// device service gave no reason of its own. A window showing it may put it
/// in its own language, since this is SeedDesk's sentence, not the service's.
pub const UNLOCK_HINT: &str = "Unlock the device and choose its file transfer or camera mode.";

/// Phone and camera policy over the same native snapshot every application
/// sees. Network mounts remain in the common snapshot for shared file routing.
pub fn transfer_rows(
    snapshot: &crate::gvfs_protocol::Snapshot,
    removable_service: &str,
    unavailable: Option<&crate::gvfs_protocol::Failure>,
) -> Vec<TransferDevice> {
    use crate::gvfs_protocol as gvfs;
    snapshot
        .devices
        .iter()
        .filter_map(|device| {
            let protocol = match device.transport {
                gvfs::Transport::Mtp => TransferProtocol::Mtp,
                gvfs::Transport::Gphoto => TransferProtocol::Ptp,
                _ => return None,
            };
            let mount = snapshot
                .mounts
                .iter()
                .find(|mount| {
                    mount.device.as_ref() == Some(&device.handle)
                        && mount.handle.service == snapshot.service
                })
                .cloned();
            let failure = unavailable.or_else(|| match &snapshot.readiness {
                gvfs::Readiness::Failed { failure } => Some(failure),
                _ => device.failure.as_ref().or_else(|| {
                    mount.as_ref().and_then(|m| match &m.readiness {
                        gvfs::Readiness::Failed { failure } => Some(failure),
                        _ => None,
                    })
                }),
            });
            let state = match failure {
                Some(failure) if unavailable.is_some() => TransferState::Unavailable {
                    reason: failure.message.clone(),
                },
                Some(failure) => match failure.kind {
                    gvfs::FailureKind::Permission => TransferState::Permission {
                        hint: failure.message.clone(),
                    },
                    gvfs::FailureKind::Busy => TransferState::Busy {
                        hint: failure.message.clone(),
                    },
                    gvfs::FailureKind::LockedOrNotOffering => TransferState::NotOffering {
                        hint: failure.message.clone(),
                    },
                    gvfs::FailureKind::MissingPackage | gvfs::FailureKind::Unsupported => {
                        TransferState::Unsupported {
                            reason: failure.message.clone(),
                        }
                    }
                    _ => TransferState::Unavailable {
                        reason: failure.message.clone(),
                    },
                },
                None if matches!(snapshot.readiness, gvfs::Readiness::Starting)
                    || mount
                        .as_ref()
                        .is_some_and(|m| matches!(m.readiness, gvfs::Readiness::Starting)) =>
                {
                    TransferState::Connecting
                }
                None if !device.can_mount && mount.is_none() => TransferState::NotOffering {
                    hint: UNLOCK_HINT.into(),
                },
                None => TransferState::Ready,
            };
            Some(TransferDevice {
                attachment: Attachment::new(
                    removable_service,
                    format!("transfer/{}/{}", device.handle.service, device.handle.id),
                    device.handle.epoch,
                ),
                title: device.title.clone(),
                detail: protocol.label().into(),
                protocol,
                state,
                owner_available: unavailable.is_none()
                    && matches!(snapshot.readiness, gvfs::Readiness::Ready),
                native: device.clone(),
                mount,
            })
        })
        .collect()
}

pub fn validate_transfer_snapshot(snapshot: &crate::gvfs_protocol::Snapshot) -> Result<(), String> {
    use crate::gvfs_protocol as gvfs;
    if !gvfs::valid_epoch(&snapshot.service)
        || snapshot.devices.len() > gvfs::MAX_DEVICES
        || snapshot.mounts.len() > gvfs::MAX_MOUNTS
        || snapshot.imports.len() > gvfs::MAX_IMPORTS
    {
        return Err("The phone and camera service returned an invalid device list.".into());
    }
    let mut devices = std::collections::BTreeSet::new();
    for device in &snapshot.devices {
        device.handle.validate()?;
        if device.handle.service != snapshot.service || !devices.insert(&device.handle) {
            return Err("The device list mixed different connections.".into());
        }
    }
    let mut mounts = std::collections::BTreeSet::new();
    for mount in &snapshot.mounts {
        mount.handle.validate()?;
        if let Some(device) = &mount.device {
            device.validate()?;
        }
        if mount.handle.service != snapshot.service
            || !mounts.insert(&mount.handle)
            || mount
                .device
                .as_ref()
                .is_some_and(|device| device.service != snapshot.service)
            || mount
                .actual_root
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
        {
            return Err("The folder list mixed different connections.".into());
        }
    }
    let mut imports = std::collections::BTreeSet::new();
    for import in &snapshot.imports {
        import.handle.validate()?;
        import.source.validate()?;
        if import.handle.service != snapshot.service
            || import.source.mount.service != snapshot.service
            || !imports.insert(&import.handle)
        {
            return Err("The import list mixed different connections.".into());
        }
    }
    Ok(())
}

/// Whether privileged disk operations can be performed at all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "management", rename_all = "snake_case")]
pub enum Management {
    Available,
    /// Disks can still be listed and shown. Nothing can be mounted,
    /// unlocked, ejected or powered off, and every row says so rather than
    /// offering a button that cannot work.
    Unavailable {
        reason: String,
    },
}

impl Management {
    pub const fn available(&self) -> bool {
        matches!(self, Self::Available)
    }
}

/// What the person has asked for, kept across sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preferences {
    pub automatic_mount: bool,
    /// Also open a window on mount; kept separate and off by default because a popup window steals
    /// focus from what the user is typing.
    pub open_window: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            automatic_mount: true,
            open_window: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrivalAction {
    /// Mount the filesystem if it is not mounted, then open where it is.
    Open,
    Unlock,
}

impl ArrivalAction {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Unlock => "Unlock",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arrival {
    /// Deduplicates arrival notices across shell reloads (`Announced`); `u32` matches the desktop
    /// notification identifier width.
    pub notice: u32,
    pub title: String,
    pub detail: String,
    pub primary: Option<ArrivalAction>,
    pub removal: Option<Removal>,
    pub drive: Attachment,
    pub volume: Option<Attachment>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoticeIdentity {
    pub drive: Attachment,
    pub notice: u32,
}

impl NoticeIdentity {
    pub fn validate(&self) -> Result<(), String> {
        self.drive.validate()?;
        if self.notice == 0 {
            return Err("That arrival notice has no identity.".into());
        }
        Ok(())
    }
}

impl Arrival {
    pub fn identity(&self) -> NoticeIdentity {
        NoticeIdentity {
            drive: self.drive.clone(),
            notice: self.notice,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// One actual service creation; even an empty model identifies its owner.
    /// The in-memory Default is unbound and cannot be decoded as a live model.
    #[serde(deserialize_with = "deserialize_service")]
    pub service: String,
    /// Counts up on every change, so a window can tell a new answer from the
    /// same one arriving again.
    pub revision: u64,
    #[serde(default)]
    pub management: Option<Management>,
    #[serde(default)]
    pub preferences: Preferences,
    pub drives: Vec<Drive>,
    pub volumes: Vec<Volume>,
    pub images: Vec<Image>,
    pub transfer_devices: Vec<TransferDevice>,
    /// The session owner's exact native remote-place snapshot. All windows
    /// share its device and logical mount epochs, including network mounts.
    #[serde(default)]
    pub gvfs: Option<crate::gvfs_protocol::Snapshot>,
    /// Losing the native owner is an unavailable service, never an empty list.
    #[serde(default)]
    pub gvfs_failure: Option<crate::gvfs_protocol::Failure>,
    pub arrivals: Vec<Arrival>,
    /// Bounded plain sentences about the model itself, for states a row
    /// cannot carry on its own.
    pub notes: Vec<String>,
}

impl Snapshot {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_service(&self.service) {
            return Err("The device service did not identify its current connection.".into());
        }
        if let Some(native) = &self.gvfs {
            validate_transfer_snapshot(native)?;
        }
        let mut subjects = Vec::new();
        subjects.extend(self.drives.iter().map(|drive| &drive.attachment));
        for volume in &self.volumes {
            subjects.extend([&volume.attachment, &volume.drive]);
        }
        subjects.extend(
            self.images
                .iter()
                .filter_map(|image| image.attachment.as_ref()),
        );
        subjects.extend(
            self.transfer_devices
                .iter()
                .map(|device| &device.attachment),
        );
        for arrival in &self.arrivals {
            arrival.identity().validate()?;
            subjects.push(&arrival.drive);
            subjects.extend(arrival.volume.as_ref());
        }
        for subject in subjects {
            subject.validate()?;
            if subject.service != self.service {
                return Err("The device list mixed different service connections.".into());
            }
        }
        Ok(())
    }

    /// Whether privileged operations are available. A snapshot that says
    /// nothing about it is one from a service that could not say, which is
    /// treated as unavailable rather than as permission.
    pub fn management_available(&self) -> bool {
        self.management.as_ref().is_some_and(Management::available)
    }

    pub fn volume(&self, attachment: &Attachment) -> Option<&Volume> {
        self.volumes
            .iter()
            .find(|volume| &volume.attachment == attachment)
    }

    pub fn drive(&self, attachment: &Attachment) -> Option<&Drive> {
        self.drives
            .iter()
            .find(|drive| &drive.attachment == attachment)
    }
}

/// Extension-based UI gate for offering "Mount disk image"; the service still opens the file and
/// lets udisks2 probe its contents because a suffix is not a format.
pub fn is_disk_image(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|suffix| suffix.to_str())
        .is_some_and(|suffix| {
            suffix.eq_ignore_ascii_case("iso") || suffix.eq_ignore_ascii_case("img")
        })
}

fn no_auto_lock(minutes: &u32) -> bool {
    *minutes == 0
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    List,
    /// Long-poll: returns immediately when `revision != seen`, or after `WATCH_WAIT` with the
    /// unchanged snapshot (timeout is a normal reply, not an error).
    Watch {
        seen: u64,
    },
    /// Shell-authoritative lock state (service never guesses): while locked, auto-mount and arrival
    /// notices over the lock screen are suppressed.
    SessionUnlocked {
        unlocked: bool,
    },
    /// Mount an eligible unmounted filesystem if it needs it, and answer with
    /// the path its contents are actually at.
    Open {
        volume: Attachment,
    },
    Mount {
        volume: Attachment,
    },
    Unmount {
        volume: Attachment,
    },
    Unlock {
        volume: Attachment,
        passphrase: String,
        /// Minutes from successful unlock until unmount and lock; zero never schedules it.
        #[serde(default, skip_serializing_if = "no_auto_lock")]
        auto_lock_minutes: u32,
    },
    Lock {
        volume: Attachment,
    },
    /// The passphrase prompt was closed without an answer. Nothing asks again
    /// until the person does, or until the volume arrives again.
    DeclineUnlock {
        volume: Attachment,
    },
    PlanRemoval {
        drive: Attachment,
    },
    Remove {
        drive: Attachment,
        action: Removal,
        scope: RemovalScope,
    },
    SetPreferences {
        preferences: Preferences,
    },
    MountImage {
        #[serde(deserialize_with = "deserialize_service")]
        service: String,
        path: PathBuf,
    },
    UnmountImage {
        image: Attachment,
    },
    /// Inspect only a volume whose ordinary unmount was refused as busy.
    InspectHolders {
        volume: Attachment,
        query: u64,
    },
    /// Cancel only the exact admitted scan; never another volume's query.
    CancelHolderInspection {
        volume: Attachment,
        query: u64,
    },
    Announced {
        notices: Vec<NoticeIdentity>,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub snapshot: Snapshot,
    /// What went wrong, in words about the disk rather than the protocol.
    pub error: Option<String>,
    /// What happened, for an operation that succeeded and has something to
    /// say beyond the state the snapshot already shows.
    pub message: Option<String>,
    pub opened: Option<PathBuf>,
    /// Actual verified loop behind a successful image open; the selected path
    /// is only a label and may be an alias of this resource's backing file.
    pub opened_image: Option<Attachment>,
    pub plan: Option<RemovalPlan>,
    /// Kept beside the plan so older readers can still parse RemovalPlan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RemovalScope>,
    /// Exact volumes with a retained safe busy refusal, for deliberate recovery.
    pub busy_volumes: Vec<Attachment>,
    /// A nonzero service-issued identity, consumed once when a scan is admitted.
    pub next_holder_query: u64,
    pub holders: Option<HolderInspection>,
}

impl Reply {
    /// A scope is useful only with its own displayed plan and snapshot. A
    /// refusal never supplies replacement consent, even for the same drive.
    pub fn validate_removal_for(&self, request: &Request) -> Result<(), String> {
        let Some(scope) = &self.scope else {
            return Ok(());
        };
        scope.validate()?;
        let Request::PlanRemoval { drive } = request else {
            return Err("The device service returned an unrelated removal scope.".into());
        };
        let found = self
            .snapshot
            .drives
            .iter()
            .find(|found| &found.attachment == drive)
            .ok_or("The removal scope lost its device connection.")?;
        if self.error.is_some()
            || scope.drive != *drive
            || self.snapshot.service != drive.service
            || self.plan.as_ref()
                != Some(&plan_removal(
                    found,
                    &self.snapshot.volumes,
                    &self.snapshot.drives,
                ))
            || *scope != removal_scope(found, &self.snapshot.volumes, &self.snapshot.drives)
        {
            return Err(
                "The device service returned a different removal scope. Choose the drive again."
                    .into(),
            );
        }
        Ok(())
    }
}

impl Default for Reply {
    fn default() -> Self {
        Self {
            snapshot: Snapshot::default(),
            error: None,
            message: None,
            opened: None,
            opened_image: None,
            plan: None,
            scope: None,
            busy_volumes: Vec::new(),
            next_holder_query: 1,
            holders: None,
        }
    }
}

/// Internal work/result limits, never a claim to see every holder.
pub const MAX_HOLDERS: usize = 128;
pub const MAX_HOLDER_PROCESSES: u32 = 4096;
pub const MAX_HOLDER_DESCRIPTORS: u32 = 65536;
pub const MAX_HOLDER_NAME_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HolderReference {
    WorkingDirectory,
    RootDirectory,
    OpenFile,
    Executable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeHolder {
    pub pid: u32,
    pub start_ticks: u64,
    pub name: String,
    pub executable: Option<PathBuf>,
    pub references: Vec<HolderReference>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "visibility", rename_all = "snake_case", deny_unknown_fields)]
pub enum HolderVisibility {
    /// Protected processes, other accounts, memory mappings and unproven mount
    /// propagation are outside this inspection, even when every read succeeded.
    Partial {
        reason: String,
    },
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HolderInspection {
    pub volume: Attachment,
    pub query: u64,
    pub holders: Vec<VolumeHolder>,
    pub visibility: HolderVisibility,
    pub inspected_processes: u32,
    pub inspected_descriptors: u32,
}

impl HolderInspection {
    pub fn validate_for(&self, request: &Request, service: &str) -> Result<(), String> {
        self.volume.validate()?;
        if !matches!(request, Request::InspectHolders { volume, query } if volume == &self.volume && *query == self.query)
            || self.volume.service != service
            || self.query == 0
            || self.holders.len() > MAX_HOLDERS
            || self.inspected_processes > MAX_HOLDER_PROCESSES
            || self.inspected_descriptors > MAX_HOLDER_DESCRIPTORS
        {
            return Err("The holder inspection no longer belongs to this device request.".into());
        }
        let mut identities = std::collections::BTreeSet::new();
        for holder in &self.holders {
            if holder.pid == 0
                || holder.start_ticks == 0
                || !identities.insert((holder.pid, holder.start_ticks))
                || holder.name.len() > MAX_HOLDER_NAME_BYTES
                || holder.name.chars().any(char::is_control)
                || holder
                    .executable
                    .as_ref()
                    .is_some_and(|path| !path.is_absolute() || path.as_os_str().len() > 4096)
                || holder.references.is_empty()
                || holder.references.len() > 4
                || holder
                    .references
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    != holder.references.len()
            {
                return Err("The holder inspection returned invalid process information.".into());
            }
        }
        if matches!(&self.visibility, HolderVisibility::Partial { reason } if reason.is_empty() || reason.len() > 4096)
        {
            return Err("The holder inspection did not explain its visibility.".into());
        }
        Ok(())
    }
}

/// A passphrase is in one of these. Keep both out of debug output entirely
/// rather than trying to redact one field of a structure that grows.
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RemovableDeviceRequest (contents withheld)")
    }
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RemovableDeviceReply (contents withheld)")
    }
}

impl Request {
    pub fn attachment(&self) -> Option<&Attachment> {
        match self {
            Self::Open { volume }
            | Self::Mount { volume }
            | Self::Unmount { volume }
            | Self::Unlock { volume, .. }
            | Self::Lock { volume }
            | Self::DeclineUnlock { volume }
            | Self::InspectHolders { volume, .. }
            | Self::CancelHolderInspection { volume, .. } => Some(volume),
            Self::PlanRemoval { drive } | Self::Remove { drive, .. } => Some(drive),
            Self::UnmountImage { image } => Some(image),
            Self::List
            | Self::Watch { .. }
            | Self::SessionUnlocked { .. }
            | Self::SetPreferences { .. }
            | Self::MountImage { .. }
            | Self::Announced { .. } => None,
        }
    }

    /// The service incarnation that must admit this resource operation.
    /// Desired-state synchronization deliberately has no retained epoch.
    pub fn expected_service(&self) -> Option<&str> {
        match self {
            Self::MountImage { service, .. } => Some(service),
            _ => self
                .attachment()
                .map(|attachment| attachment.service.as_str()),
        }
    }

    /// True for operations that wait on disk I/O (e.g. flushing writes on unmount) or polkit
    /// prompts; clients wait without a deadline, while model-only requests answer at once.
    pub fn waits_on_disk_work(&self) -> bool {
        matches!(
            self,
            Self::Open { .. }
                | Self::Mount { .. }
                | Self::Unmount { .. }
                | Self::Unlock { .. }
                | Self::Lock { .. }
                | Self::Remove { .. }
                | Self::MountImage { .. }
                | Self::UnmountImage { .. }
                | Self::InspectHolders { .. }
        )
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(attachment) = self.attachment() {
            attachment.validate()?;
        }
        if self
            .expected_service()
            .is_some_and(|service| !valid_service(service))
        {
            return Err("The device request lost its service connection.".into());
        }
        match self {
            Self::Remove {
                drive,
                action,
                scope,
            } => scope.validate_for(drive, *action),
            Self::InspectHolders { query: 0, .. }
            | Self::CancelHolderInspection { query: 0, .. } => {
                Err("The holder inspection lost its request identity. Ask again.".into())
            }
            Self::Unlock { passphrase, .. } => {
                if passphrase.is_empty() {
                    return Err("Enter the passphrase for this volume.".into());
                }
                if passphrase.len() > MAX_PASSPHRASE_BYTES {
                    return Err("That passphrase is longer than a passphrase can be.".into());
                }
                Ok(())
            }
            Self::MountImage { path, .. } => {
                if !path.is_absolute() || path.as_os_str().len() > 4096 {
                    return Err("Choose a disk image by its full path.".into());
                }
                Ok(())
            }
            Self::Watch { .. } | Self::SessionUnlocked { .. } => Ok(()),
            Self::Announced { notices } => {
                if notices.len() > MAX_ARRIVALS {
                    return Err("That is more notices than there can be.".into());
                }
                for notice in notices {
                    notice.validate()?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// Runtime-dir socket (never abstract; see `crate::user_service_socket`). Versioned (`-v2`) so an
/// older session-lifetime service keeps its old endpoint and cannot accept new-contract requests.
pub const SOCKET_NAME: &str = "seeddesk-removable-devices-v2";

pub fn socket_address() -> std::io::Result<SocketAddr> {
    crate::user_service_socket::runtime_socket_address(SOCKET_NAME)
}

pub fn listen() -> std::io::Result<std::os::unix::net::UnixListener> {
    crate::user_service_socket::listen_runtime(SOCKET_NAME)
}

pub fn write_packet<T: Serialize>(stream: &mut impl Write, value: &T) -> Result<(), String> {
    crate::user_service_socket::write_packet(
        stream,
        value,
        MAX_PACKET,
        "The device message is too large.",
    )
}

pub fn read_packet<T: serde::de::DeserializeOwned>(stream: &mut impl Read) -> Result<T, String> {
    crate::user_service_socket::read_packet(stream, MAX_PACKET, "The device message is too large.")
}

/// Set the timeouts before connecting: a full listener backlog can otherwise
/// block before an ordinary `UnixStream`'s timeout setters are reachable.
pub fn connect() -> std::io::Result<UnixStream> {
    crate::user_service_socket::connect_runtime(SOCKET_NAME, Duration::from_secs(3))
}

/// Connect with a caller-owned deadline. Kernel waits still use `timeout`;
/// `remaining` decides whether a timed-out wait may continue. The generation
/// supplies its named watchdog, while ordinary clients retain their own bounds.
pub fn connect_with_deadline(
    timeout: Duration,
    remaining: impl FnMut() -> Duration,
) -> std::io::Result<UnixStream> {
    crate::user_service_socket::connect_runtime_with_deadline(SOCKET_NAME, timeout, remaining)
}

/// How long the service holds a [`Request::Watch`] before answering with the
/// snapshot the caller already had. A caller's own budget must exceed this.
pub const WATCH_WAIT: Duration = Duration::from_secs(2);

/// How long the desktop waits before asking udisks2 again after a failure,
/// on behaviour time: a headless test moves the session's clock past it once
/// the desktop waits on [`RECONNECT_TIMER`].
pub const RECONNECT_INTERVAL: Duration = Duration::from_millis(500);

/// The name of the timer the desktop's wait to ask udisks2 again reads
/// (`seeddesk::clock::Timer::named`). Repository apps share this module, so
/// it states the name rather than the timer.
pub const RECONNECT_TIMER: &str = "desktop.removable_reconnect";

/// Standard RPC entrypoint: 20s bound on connect/write and model-only reads; disk-work replies wait
/// without a deadline since the service replies once or closes the socket on exit.
pub fn call(request: &Request) -> Result<Reply, String> {
    exchange(
        request,
        Duration::from_secs(20),
        !request.waits_on_disk_work(),
    )
}

/// Wait for the model to differ from `seen`, within a budget that leaves room
/// for the service's own bounded wait.
pub fn watch(seen: u64) -> Result<Reply, String> {
    call_with_timeout(
        &Request::Watch { seen },
        WATCH_WAIT + Duration::from_secs(3),
    )
}

pub fn call_with_timeout(request: &Request, timeout: Duration) -> Result<Reply, String> {
    exchange(request, timeout, true)
}

fn exchange(request: &Request, timeout: Duration, answer_bounded: bool) -> Result<Reply, String> {
    let uid = fs::metadata("/proc/self").map_err(|e| e.to_string())?.uid();
    let address = crate::user_service_socket::runtime_socket_address_for(uid, SOCKET_NAME)
        .map_err(|e| e.to_string())?;
    exchange_at(&address, uid, request, timeout, answer_bounded)
}

fn exchange_at(
    address: &SocketAddr,
    uid: u32,
    request: &Request,
    timeout: Duration,
    answer_bounded: bool,
) -> Result<Reply, String> {
    request.validate()?;
    let mut stream = exchange_stream(address, uid, timeout, answer_bounded)?;
    exchange_on(request, &mut stream)
}

/// The connection one exchange is made on: `timeout` bounds connecting and
/// writing, and reading the answer too unless the answer is disk work, which
/// is waited for however long it takes.
fn exchange_stream(
    address: &SocketAddr,
    uid: u32,
    timeout: Duration,
    answer_bounded: bool,
) -> Result<UnixStream, String> {
    let stream = crate::user_service_socket::connect_to(address, uid, timeout).map_err(|_| {
        "Removable devices are unavailable. Restart SeedDesk to start the device service."
            .to_owned()
    })?;
    if !answer_bounded {
        stream
            .set_read_timeout(None)
            .map_err(|_| stopped_answering())?;
    }
    Ok(stream)
}

/// Exchange exactly one validated request on an already configured transport.
/// The caller owns timeout policy; framing, validation and no replay are shared
/// by application clients and the generation's watched socket.
pub fn exchange_on(request: &Request, stream: &mut (impl Read + Write)) -> Result<Reply, String> {
    request.validate()?;
    write_packet(stream, request).map_err(|_| stopped_answering())?;
    let reply: Reply = read_packet(stream).map_err(|error| {
        // A packet that arrived and could not be read is a fault worth its own
        // words; a connection that went quiet or away is the service's.
        if error.contains("too large") {
            error
        } else {
            stopped_answering()
        }
    })?;
    reply.snapshot.validate()?;
    if let Some(plan) = &reply.plan {
        plan.drive.validate()?;
        if plan.drive.service != reply.snapshot.service {
            return Err("The removal plan belongs to an earlier device connection.".into());
        }
    }
    reply.validate_removal_for(request)?;
    validate_image_open(&reply, request)?;
    if reply.next_holder_query == 0 {
        return Err("The holder inspection service lost its request identity.".into());
    }
    if reply.busy_volumes.len() > MAX_VOLUMES {
        return Err("The device service returned too many busy volumes.".into());
    }
    for volume in &reply.busy_volumes {
        volume.validate()?;
        if volume.service != reply.snapshot.service || reply.snapshot.volume(volume).is_none() {
            return Err("The busy-volume result belongs to an earlier device connection.".into());
        }
    }
    if let Some(holders) = &reply.holders {
        holders.validate_for(request, &reply.snapshot.service)?;
    }
    Ok(reply)
}

fn validate_image_open(reply: &Reply, request: &Request) -> Result<(), String> {
    if let Some(image) = &reply.opened_image {
        image.validate()?;
        if !matches!(request, Request::MountImage { .. })
            || image.service != reply.snapshot.service
            || !reply
                .snapshot
                .drives
                .iter()
                .any(|drive| &drive.attachment == image && drive.image.is_some())
            || !reply
                .snapshot
                .images
                .iter()
                .any(|record| record.attachment.as_ref() == Some(image))
            || !reply.snapshot.volumes.iter().any(|volume| {
                &volume.drive == image
                    && volume.state.mounted()
                    && volume.mount_point.is_some()
                    && volume.mount_point == reply.opened
            })
        {
            return Err("The opened image no longer belongs to this device request.".into());
        }
    } else if matches!(request, Request::MountImage { .. }) && reply.opened.is_some() {
        return Err("The disk manager did not identify the image it opened.".into());
    }
    Ok(())
}

pub fn stopped_answering() -> String {
    "The removable device service stopped answering. If this keeps happening, restart SeedDesk."
        .to_owned()
}

#[cfg(test)]
mod tests {
    const TEST_SERVICE: &str = "11111111111111111111111111111111";

    use super::*;
    use std::os::linux::net::SocketAddrExt;

    #[test]
    fn the_service_is_a_socket_file_in_the_accounts_runtime_directory() {
        let address =
            crate::user_service_socket::runtime_socket_address_for(1000, SOCKET_NAME).unwrap();
        assert!(address.as_abstract_name().is_none());
        assert_eq!(
            address.as_pathname(),
            Some(std::path::Path::new(
                "/run/user/1000/seeddesk-removable-devices-v2"
            ))
        );
    }

    #[test]
    fn holder_receipts_preserve_exact_query_service_process_identity_and_visibility_bounds() {
        let volume = Attachment::new(TEST_SERVICE, "fixture", 1);
        let request = Request::InspectHolders {
            volume: volume.clone(),
            query: 3,
        };
        let mut result = HolderInspection {
            volume,
            query: 3,
            holders: vec![VolumeHolder {
                pid: 17,
                start_ticks: 44,
                name: "terminal".into(),
                executable: Some("/usr/bin/terminal".into()),
                references: vec![HolderReference::WorkingDirectory],
            }],
            visibility: HolderVisibility::Partial {
                reason: "Other accounts and memory mappings were not inspected.".into(),
            },
            inspected_processes: 1,
            inspected_descriptors: 4,
        };
        assert!(result.validate_for(&request, TEST_SERVICE).is_ok());
        assert!(request.waits_on_disk_work());
        assert!(!Request::CancelHolderInspection {
            volume: result.volume.clone(),
            query: 3
        }
        .waits_on_disk_work());
        result.query = 4;
        assert!(result.validate_for(&request, TEST_SERVICE).is_err());
        result.query = 3;
        result.volume.arrival += 1;
        assert!(result.validate_for(&request, TEST_SERVICE).is_err());
        result.volume.arrival -= 1;
        assert!(result
            .validate_for(&request, "22222222222222222222222222222222")
            .is_err());
        result.holders[0]
            .references
            .push(HolderReference::WorkingDirectory);
        assert!(result.validate_for(&request, TEST_SERVICE).is_err());
        result.holders[0].references.pop();
        result.inspected_descriptors = MAX_HOLDER_DESCRIPTORS + 1;
        assert!(result.validate_for(&request, TEST_SERVICE).is_err());
        result.inspected_descriptors = 4;
        result.visibility = HolderVisibility::Cancelled;
        assert!(result.validate_for(&request, TEST_SERVICE).is_ok());
        assert!(Request::InspectHolders {
            volume: result.volume,
            query: 0
        }
        .validate()
        .is_err());
    }

    #[test]
    fn image_open_receipts_bind_the_actual_loop_while_selected_aliases_remain_labels() {
        let mut disk = drive("image//real/disk.img");
        disk.image = Some("/real/disk.img".into());
        let mut inside = volume("IMAGE", &disk, VolumeState::Mounted);
        inside.image_source = Some("/real/disk.img".into());
        let request = Request::MountImage {
            service: TEST_SERVICE.into(),
            path: "/alias/chosen.img".into(),
        };
        let mut reply = Reply {
            snapshot: Snapshot {
                service: TEST_SERVICE.into(),
                drives: vec![disk.clone()],
                volumes: vec![inside.clone()],
                images: vec![Image {
                    attachment: Some(disk.attachment.clone()),
                    path: "/alias/chosen.img".into(),
                    mount_point: inside.mount_point.clone(),
                    failure: None,
                    activity: None,
                }],
                ..Snapshot::default()
            },
            opened: inside.mount_point,
            opened_image: Some(disk.attachment.clone()),
            ..Reply::default()
        };
        assert!(validate_image_open(&reply, &request).is_ok());
        assert!(validate_image_open(&reply, &Request::List).is_err());
        reply.snapshot.volumes[0].drive.arrival += 1;
        assert!(validate_image_open(&reply, &request).is_err());
        reply.snapshot.volumes[0].drive.arrival -= 1;
        reply.opened_image = None;
        assert!(validate_image_open(&reply, &request).is_err());
    }

    #[test]
    fn attachments_and_empty_snapshots_require_the_actual_service_creation() {
        let first = Attachment::new(TEST_SERVICE, "drives/Stick", 1);
        let mut encoded = serde_json::to_value(&first).unwrap();
        assert_eq!(
            serde_json::from_value::<Attachment>(encoded.clone()).unwrap(),
            first
        );
        encoded.as_object_mut().unwrap().remove("service");
        assert!(serde_json::from_value::<Attachment>(encoded).is_err());
        let mut snapshot = Snapshot {
            service: TEST_SERVICE.to_owned(),
            ..Snapshot::default()
        };
        snapshot.validate().unwrap();
        let mut encoded = serde_json::to_value(&snapshot).unwrap();
        encoded.as_object_mut().unwrap().remove("service");
        assert!(serde_json::from_value::<Snapshot>(encoded).is_err());
        for service in ["", "0", "00000000000000000000000000000000", "NOT-A-SERVICE"] {
            let mut encoded = serde_json::to_value(&first).unwrap();
            encoded["service"] = serde_json::json!(service);
            assert!(serde_json::from_value::<Attachment>(encoded).is_err());
        }
        let mut drive = drive("drives/Stick");
        drive.attachment.service = "22222222222222222222222222222222".into();
        snapshot.drives.push(drive);
        assert!(snapshot.validate().is_err());
        assert!(!first.same_hardware(&snapshot.drives[0].attachment));
    }

    #[test]
    fn a_pending_image_has_explicitly_no_attachment_instead_of_a_fabricated_one() {
        let pending = Image {
            attachment: None,
            path: PathBuf::from("/tmp/fixture.iso"),
            mount_point: None,
            failure: None,
            activity: Some(Activity::Mounting),
        };
        let mut encoded = serde_json::to_value(&pending).unwrap();
        assert!(encoded["attachment"].is_null());
        assert_eq!(
            serde_json::from_value::<Image>(encoded.clone()).unwrap(),
            pending
        );
        encoded.as_object_mut().unwrap().remove("attachment");
        assert!(serde_json::from_value::<Image>(encoded).is_err());
    }

    fn drive(hardware: &str) -> Drive {
        Drive {
            attachment: Attachment::new(TEST_SERVICE, hardware, 1),
            title: hardware.to_owned(),
            detail: String::new(),
            size: 0,
            detachable: true,
            media_removable: false,
            ejectable: false,
            can_power_off: true,
            media_available: true,
            sibling_id: String::new(),
            connection_bus: "usb".into(),
            seat: "seat0".into(),
            eligible: true,
            activity: None,
            failure: None,
            image: None,
        }
    }

    fn volume(hardware: &str, on: &Drive, state: VolumeState) -> Volume {
        Volume {
            attachment: Attachment::new(TEST_SERVICE, hardware, 1),
            drive: on.attachment.clone(),
            title: hardware.to_owned(),
            detail: String::new(),
            state,
            mount_point: state.mounted().then(|| PathBuf::from("/media/x")),
            filesystem: Some("ext4".into()),
            size: 0,
            read_only: false,
            eligible: true,
            carries_the_system: false,
            configured: false,
            activity: None,
            failure: None,
            image_source: None,
            unlock_declined: false,
        }
    }

    #[test]
    fn a_usb_enclosure_with_fixed_media_is_still_removable_media() {
        let session = "seat0";
        let external_ssd = DriveFacts {
            removable: false,
            media_removable: false,
            connection_bus: "usb".into(),
            seat: "seat0".into(),
            ..DriveFacts::default()
        };
        assert!(
            drive_is_removable_media(&external_ssd, session),
            "the enclosure is what gets unplugged, whatever the medium says"
        );
        let internal = DriveFacts {
            connection_bus: "nvme".into(),
            seat: "seat0".into(),
            ..DriveFacts::default()
        };
        assert!(!drive_is_removable_media(&internal, session));
        let card_reader = DriveFacts {
            media_removable: true,
            media_available: true,
            connection_bus: String::new(),
            ..DriveFacts::default()
        };
        assert!(drive_is_removable_media(&card_reader, session));
    }

    #[test]
    fn a_drive_assigned_to_another_seat_is_not_this_sessions_to_mount() {
        let elsewhere = DriveFacts {
            removable: true,
            connection_bus: "usb".into(),
            seat: "seat1".into(),
            ..DriveFacts::default()
        };
        assert!(!drive_is_removable_media(&elsewhere, "seat0"));
        assert!(
            drive_is_removable_media(&elsewhere, ""),
            "a session that cannot name its own seat does not refuse every disk"
        );
    }

    #[test]
    fn system_ignored_and_configured_volumes_are_left_to_the_machine() {
        let plain = BlockFacts {
            hint_auto: true,
            ..BlockFacts::default()
        };
        assert!(volume_is_eligible(&plain, true));
        assert!(!volume_is_eligible(&plain, false));
        for refused in [
            BlockFacts {
                hint_ignore: true,
                ..plain.clone()
            },
            BlockFacts {
                hint_system: true,
                ..plain.clone()
            },
            BlockFacts {
                configured: true,
                ..plain.clone()
            },
        ] {
            assert!(!volume_is_eligible(&refused, true));
        }
    }

    #[test]
    fn automatic_mounting_needs_both_the_preference_and_the_devices_own_hint() {
        let automatic = BlockFacts {
            hint_auto: true,
            ..BlockFacts::default()
        };
        let manual = BlockFacts {
            hint_auto: false,
            ..BlockFacts::default()
        };
        assert!(mounts_automatically(&automatic, true, true));
        assert!(!mounts_automatically(&automatic, true, false));
        assert!(
            !mounts_automatically(&manual, true, true),
            "the disk manager's own hint is not overridden by the preference"
        );
        assert!(Preferences::default().automatic_mount);
        assert!(
            !Preferences::default().open_window,
            "a window that appears over what somebody is typing is off by default"
        );
    }

    #[test]
    fn reviewed_removal_scope_tracks_material_identity_state_and_siblings_only() {
        let mut disk = drive("reader-a");
        disk.sibling_id = "reader".into();
        let mut sibling = drive("reader-b");
        sibling.sibling_id = "reader".into();
        let unrelated = drive("elsewhere");
        let first = volume("same label", &disk, VolumeState::Idle);
        let mut second = volume("other", &sibling, VolumeState::Locked);
        second.title.clone_from(&first.title);
        let drives = vec![disk.clone(), sibling.clone(), unrelated.clone()];
        let volumes = vec![first.clone(), second.clone()];
        let held = removal_scope(&disk, &volumes, &drives);
        held.validate().unwrap();
        assert_eq!(
            held,
            removal_scope(
                &disk,
                &[second.clone(), first.clone()],
                &[unrelated.clone(), sibling.clone(), disk.clone()]
            )
        );
        let mut elsewhere = unrelated.clone();
        elsewhere.title = "renamed".into();
        assert_eq!(
            held,
            removal_scope(&disk, &volumes, &[disk.clone(), sibling.clone(), elsewhere])
        );
        for state in [VolumeState::Mounted, VolumeState::UnlockedIdle] {
            let mut changed = volumes.clone();
            changed[0].state = state;
            assert_ne!(held, removal_scope(&disk, &changed, &drives));
        }
        let mut changed = volumes.clone();
        changed[1].state = VolumeState::UnlockedMounted;
        assert_ne!(held, removal_scope(&disk, &changed, &drives));
        let mut changed = volumes.clone();
        changed[0].attachment.arrival += 1;
        assert_ne!(held, removal_scope(&disk, &changed, &drives));
        let mut changed = drives.clone();
        changed[1].attachment.arrival += 1;
        assert_ne!(held, removal_scope(&disk, &volumes, &changed));
        changed[1].sibling_id.clear();
        assert_ne!(held, removal_scope(&disk, &volumes, &changed));
        let mut invalid = held.clone();
        invalid.volumes.push(invalid.volumes[0].clone());
        assert!(invalid.validate().is_err());
        let mut invalid = held;
        invalid.drives[1].attachment.service = "22222222222222222222222222222222".into();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn reviewed_removal_wire_requires_its_scope_and_rejects_mixed_plan_proofs() {
        let disk = drive("disk");
        let volumes = vec![volume("work", &disk, VolumeState::Mounted)];
        let drives = vec![disk.clone()];
        let scope = removal_scope(&disk, &volumes, &drives);
        let request = Request::Remove {
            drive: disk.attachment.clone(),
            action: Removal::SafelyRemove,
            scope: scope.clone(),
        };
        let mut unscoped = serde_json::to_value(&request).unwrap();
        unscoped.as_object_mut().unwrap().remove("scope");
        assert!(serde_json::from_value::<Request>(unscoped).is_err());
        request.validate().unwrap();
        assert!(request.waits_on_disk_work());
        assert_eq!(request.attachment(), Some(&disk.attachment));
        assert_eq!(request.expected_service(), Some(TEST_SERVICE));
        let plan = plan_removal(&disk, &volumes, &drives);
        let mut reply = Reply {
            plan: Some(plan.clone()),
            scope: Some(scope),
            snapshot: Snapshot {
                service: TEST_SERVICE.into(),
                revision: 1,
                drives,
                volumes,
                ..Snapshot::default()
            },
            ..Reply::default()
        };
        let encoded = serde_json::to_value(&reply).unwrap();
        assert!(encoded["plan"].get("scope").is_none());
        assert_eq!(
            serde_json::from_value::<RemovalPlan>(encoded["plan"].clone()).unwrap(),
            plan
        );
        let planning = Request::PlanRemoval {
            drive: disk.attachment,
        };
        reply.validate_removal_for(&planning).unwrap();
        reply.plan.as_mut().unwrap().unmounting.clear();
        assert!(reply.validate_removal_for(&planning).is_err());
        reply.plan = Some(plan);
        reply.error = Some(REMOVAL_SCOPE_CHANGED.into());
        assert!(reply.validate_removal_for(&planning).is_err());
        reply.error = None;
        assert!(reply.validate_removal_for(&Request::List).is_err());
    }

    #[test]
    fn a_single_partition_unmount_is_never_renamed_as_a_safe_removal() {
        let mut stick = drive("SanDisk_Cruzer");
        stick.can_power_off = false;
        stick.ejectable = false;
        let mounted = volume("STICK", &stick, VolumeState::Mounted);
        let plan = plan_removal(&stick, std::slice::from_ref(&mounted), &[stick.clone()]);
        assert_eq!(plan.action, Some(Removal::Unmount));
        assert!(!plan.powers_off);
        assert_eq!(plan.unmounting, vec!["STICK".to_owned()]);
        assert_eq!(Removal::Unmount.completed(), "Unmounted");
        assert_eq!(Removal::SafelyRemove.completed(), "Ready to remove");
    }

    #[test]
    fn a_drive_that_can_power_off_names_every_step_before_it_starts() {
        let disk = drive("Samsung_T7");
        let first = volume("Work", &disk, VolumeState::Mounted);
        let second = volume("Archive", &disk, VolumeState::UnlockedMounted);
        let plan = plan_removal(&disk, &[first, second], std::slice::from_ref(&disk));
        assert_eq!(plan.action, Some(Removal::SafelyRemove));
        assert!(plan.powers_off);
        assert_eq!(plan.unmounting.len(), 2);
        assert_eq!(plan.locking, vec!["Archive".to_owned()]);
        let summary = plan.summary();
        assert!(
            summary.contains("2 filesystems will be unmounted"),
            "{summary}"
        );
        assert!(summary.contains("Archive will be locked"), "{summary}");
        assert!(
            summary.contains("Samsung_T7 will be powered down"),
            "{summary}"
        );
    }

    #[test]
    fn powering_off_one_card_reader_slot_names_the_other_slots_first() {
        let mut first = drive("Reader_Slot_A");
        first.sibling_id = "reader-1".into();
        let mut second = drive("Reader_Slot_B");
        second.sibling_id = "reader-1".into();
        let card = volume("PHOTOS", &first, VolumeState::Mounted);
        let other = volume("ARCHIVE", &second, VolumeState::UnlockedMounted);
        let plan = plan_removal(
            &first,
            &[card.clone(), other.clone()],
            &[first.clone(), second.clone()],
        );
        assert_eq!(plan.also_affected, vec!["Reader_Slot_B".to_owned()]);
        assert_eq!(plan.unmounting, ["PHOTOS", "ARCHIVE"]);
        assert_eq!(plan.locking, ["ARCHIVE"]);
        assert!(
            plan.summary().contains("Reader_Slot_B"),
            "the scope is visible before the operation: {}",
            plan.summary()
        );

        // Ejecting a medium out of a drive that stays put affects no sibling.
        let mut ejecting = first.clone();
        ejecting.can_power_off = false;
        ejecting.ejectable = true;
        ejecting.media_available = true;
        let plan = plan_removal(&ejecting, &[card, other], &[ejecting.clone(), second]);
        assert_eq!(plan.action, Some(Removal::Eject));
        assert!(plan.also_affected.is_empty());
        assert_eq!(plan.unmounting, ["PHOTOS"]);
        assert!(plan.locking.is_empty());
    }

    #[test]
    fn a_drive_with_an_empty_tray_offers_no_eject() {
        let mut reader = drive("Card_Reader");
        reader.can_power_off = false;
        reader.ejectable = true;
        reader.media_available = false;
        assert_eq!(
            reader.supported_removal(),
            None,
            "an empty slot has nothing to eject"
        );
        reader.media_available = true;
        assert_eq!(reader.supported_removal(), Some(Removal::Eject));
        // A drive that can be powered down can be, medium or no medium: what
        // leaves is the drive itself.
        reader.can_power_off = true;
        reader.media_available = false;
        assert_eq!(reader.supported_removal(), Some(Removal::SafelyRemove));
    }

    #[test]
    fn a_drive_with_nothing_mounted_and_no_supported_removal_says_so() {
        let mut disk = drive("Odd_Enclosure");
        disk.can_power_off = false;
        disk.ejectable = false;
        let plan = plan_removal(&disk, &[], &[disk.clone()]);
        assert_eq!(plan.action, None);
        assert!(plan.refusal.is_some());
        assert_eq!(plan.summary(), plan.refusal.clone().unwrap());
        assert!(plan.summary().contains("Unplug it when its light stops"));
    }

    #[test]
    fn the_volume_the_system_stands_on_is_offered_no_removal() {
        let disk = drive("Boot_Disk");
        let mut root = volume("root", &disk, VolumeState::UnlockedMounted);
        assert_eq!(root.removal(), Some(Removal::Lock));
        root.carries_the_system = true;
        assert_eq!(root.removal(), None);
        let mut busy = volume("Work", &disk, VolumeState::Mounted);
        assert_eq!(busy.removal(), Some(Removal::Unmount));
        busy.activity = Some(Activity::Unmounting);
        assert_eq!(
            busy.removal(),
            Some(Removal::Unmount),
            "what a device supports does not change while an operation runs; \
             whether a row offers it is the window's own answer"
        );
    }

    #[test]
    fn an_attachment_refuses_a_later_disk_that_inherited_the_same_device_node() {
        let first = Attachment::new(TEST_SERVICE, "drives/SanDisk_Cruzer_0001", 4);
        let replugged = Attachment::new(TEST_SERVICE, "drives/SanDisk_Cruzer_0001", 5);
        assert_ne!(first, replugged);
        assert!(first.same_hardware(&replugged));
        let other = Attachment::new(TEST_SERVICE, "drives/Kingston_9999", 5);
        assert!(!first.same_hardware(&other));
    }

    #[test]
    fn a_snapshot_that_says_nothing_about_management_offers_no_operations() {
        let mut snapshot = Snapshot::default();
        assert!(!snapshot.management_available());
        snapshot.management = Some(Management::Unavailable {
            reason: "udisks2 is not running".into(),
        });
        assert!(!snapshot.management_available());
        snapshot.management = Some(Management::Available);
        assert!(snapshot.management_available());
    }

    #[test]
    fn disk_images_are_recognised_by_suffix_and_nothing_else_is() {
        for name in ["/tmp/ubuntu.iso", "/tmp/UBUNTU.ISO", "/tmp/card.img"] {
            assert!(is_disk_image(std::path::Path::new(name)), "{name}");
        }
        for name in ["/tmp/notes.txt", "/tmp/iso", "/tmp/archive.isoz"] {
            assert!(!is_disk_image(std::path::Path::new(name)), "{name}");
        }
    }

    #[test]
    fn a_passphrase_never_reaches_debug_output_or_a_snapshot() {
        let secret = "removable-passphrase-8813";
        let request = Request::Unlock {
            volume: Attachment::new(TEST_SERVICE, "block/sda1", 1),
            passphrase: secret.into(),
            auto_lock_minutes: 17,
        };
        let mut legacy = serde_json::to_value(&request).unwrap();
        legacy.as_object_mut().unwrap().remove("auto_lock_minutes");
        assert!(matches!(
            serde_json::from_value::<Request>(legacy).unwrap(),
            Request::Unlock {
                auto_lock_minutes: 0,
                ..
            }
        ));
        assert!(!format!("{request:?}").contains(secret));
        let (mut writer, mut reader) = UnixStream::pair().expect("a socket pair");
        write_packet(&mut writer, &request).expect("the request writes");
        assert_eq!(
            read_packet::<Request>(&mut reader).expect("the request reads"),
            request
        );
        let reply = Reply {
            message: Some("Unlocked".into()),
            ..Reply::default()
        };
        assert!(!format!("{reply:?}").contains("Unlocked"));
        assert!(!serde_json::to_string(&Snapshot::default())
            .expect("a snapshot serializes")
            .contains(secret));
    }

    #[test]
    fn an_empty_or_impossible_request_is_refused_before_it_reaches_the_service() {
        let volume = Attachment::new(TEST_SERVICE, "block/sda1", 1);
        assert!(Request::Unlock {
            volume: volume.clone(),
            passphrase: String::new(),
            auto_lock_minutes: 0,
        }
        .validate()
        .is_err());
        assert!(Request::Unlock {
            volume: volume.clone(),
            passphrase: "x".repeat(MAX_PASSPHRASE_BYTES + 1),
            auto_lock_minutes: 0,
        }
        .validate()
        .is_err());
        assert!(Request::MountImage {
            service: TEST_SERVICE.to_owned(),
            path: PathBuf::from("relative.iso"),
        }
        .validate()
        .is_err());
        assert!(Request::MountImage {
            service: TEST_SERVICE.to_owned(),
            path: PathBuf::from("/tmp/image.iso"),
        }
        .validate()
        .is_ok());
        assert!(serde_json::from_value::<Request>(serde_json::json!({
            "operation": "mount_image",
            "path": "/tmp/image.iso"
        }))
        .is_err());
        assert!(Request::MountImage {
            service: String::new(),
            path: PathBuf::from("/tmp/image.iso"),
        }
        .validate()
        .is_err());
        assert!(Request::Announced {
            notices: (1..=MAX_ARRIVALS as u32 + 1)
                .map(|notice| NoticeIdentity {
                    drive: volume.clone(),
                    notice,
                })
                .collect(),
        }
        .validate()
        .is_err());
        assert!(Request::List.validate().is_ok());
    }

    /// Verifies disk-work reads wait past lookup timeouts without timing out, and unanswered
    /// lookups report a user-actionable message rather than a raw OS error.
    #[test]
    fn disk_work_is_waited_for_and_a_silent_service_is_named() {
        let uid = fs::metadata("/proc/self").unwrap().uid();
        use std::os::unix::net::UnixListener;
        assert!(Request::Unmount {
            volume: Attachment::new(TEST_SERVICE, "STICK", 1)
        }
        .waits_on_disk_work());
        assert!(!Request::List.waits_on_disk_work());
        assert!(!Request::Watch { seen: 0 }.waits_on_disk_work());

        use rustix::net::{self, AddressFamily, SocketFlags, SocketType};
        let socket = net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("a socket");
        let address = SocketAddr::from_abstract_name(crate::user_service_socket::autobind(&socket))
            .expect("an abstract name");
        net::listen(&socket, 16).expect("the listen");
        let listener = UnixListener::from(socket);
        let disk_listener = listener.try_clone().expect("the disk-work listener");
        // An answer to disk work is read however long it takes: the caller's
        // connection keeps no read timeout, where a lookup's keeps its own.
        let disk_work = exchange_stream(&address, uid, Duration::from_millis(200), false)
            .expect("a connection for disk work");
        assert_eq!(disk_work.read_timeout().unwrap(), None);
        let lookup = exchange_stream(&address, uid, Duration::from_millis(200), true)
            .expect("a connection for a lookup");
        assert_eq!(
            lookup.read_timeout().unwrap(),
            Some(Duration::from_millis(200))
        );
        for _ in [&disk_work, &lookup] {
            let _ = listener.accept().expect("the inspected connection");
        }
        drop((disk_work, lookup));
        let serving = std::thread::spawn(move || {
            let (mut stream, _) = disk_listener.accept().expect("a caller");
            let _: Request = read_packet(&mut stream).expect("the request");
            let _ = write_packet(
                &mut stream,
                &Reply {
                    message: Some("Unmounted STICK.".into()),
                    snapshot: Snapshot {
                        service: TEST_SERVICE.to_owned(),
                        ..Snapshot::default()
                    },
                    ..Reply::default()
                },
            );
        });
        let unmount = Request::Unmount {
            volume: Attachment::new(TEST_SERVICE, "STICK", 1),
        };
        let reply = exchange_at(&address, uid, &unmount, Duration::from_millis(200), false);
        serving.join().expect("the stand-in service");
        let reply = reply.expect("the answer to disk work is waited for");
        assert_eq!(reply.message.as_deref(), Some("Unmounted STICK."));

        // Leave the lookup queued until the caller times out. A delayed reply
        // can already be buffered when a descheduled caller begins reading,
        // so it cannot stand in for a service that never answers.
        let error = exchange_at(
            &address,
            uid,
            &Request::List,
            Duration::from_millis(200),
            true,
        )
        .expect_err("a lookup is bounded");
        assert_eq!(error, stopped_answering());
        let (mut stream, _) = listener.accept().expect("the unanswered lookup");
        assert_eq!(
            read_packet::<Request>(&mut stream).expect("the queued request"),
            Request::List
        );
        assert_eq!(stream.read(&mut [0]).expect("the caller disconnected"), 0);
    }

    #[test]
    fn a_full_disposable_listener_does_not_block_connect_forever() {
        let uid = fs::metadata("/proc/self").unwrap().uid();
        use rustix::net::{self, AddressFamily, SocketFlags, SocketType};
        let listener = net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("a socket");
        let address =
            SocketAddr::from_abstract_name(crate::user_service_socket::autobind(&listener))
                .expect("an abstract name");
        net::listen(&listener, 0).expect("the listen");
        let _queued =
            crate::user_service_socket::connect_to(&address, uid, Duration::from_millis(100))
                .expect("the first connect");
        // A hang bound. This protocol's crate is one the apps build on too, so
        // its tests reach neither the seal's hang guard nor seeddesk::clock,
        // and the bound reads the machine's clock itself.
        #[allow(clippy::disallowed_methods)]
        let started = std::time::Instant::now();
        let error =
            crate::user_service_socket::connect_to(&address, uid, Duration::from_millis(100))
                .expect_err("a full backlog");
        assert!(matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ));
        #[allow(clippy::disallowed_methods)]
        let waited = started.elapsed();
        assert!(waited < Duration::from_secs(2));
    }
}
