//! Account GVfs service contract. No device or network policy lives here.
//! Handles identify one service and one logical attachment, never the aggregate FUSE bridge.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const SERVICE_APPLICATION: &str = "session-gvfs-service";
pub const SERVICE_ARGUMENT: &str = "--seeddesk-session-gvfs";
pub const MAX_PACKET: usize = 1024 * 1024;
pub const MAX_DEVICES: usize = 128;
pub const MAX_MOUNTS: usize = 64;
pub const MAX_IMPORTS: usize = 32;
/// The most entries one listing page carries. A folder itself has no limit: its
/// listing goes on through as many pages as it needs.
pub const PAGE_SIZE: usize = 128;
pub const MAX_TEXT: usize = 4096;
pub const MAX_URI: usize = 24 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Mtp,
    Gphoto,
    Smb,
    Dav,
    Davs,
    Nfs,
    /// The share list of one SMB server, for choosing a share. Never a place
    /// with files of its own.
    SmbServer,
}
impl Transport {
    pub fn accepts(self, uri: &str) -> bool {
        let scheme = match self {
            Self::Mtp => "mtp",
            Self::Gphoto => "gphoto2",
            Self::Smb => "smb",
            Self::Dav => "dav",
            Self::Davs => "davs",
            Self::Nfs => "nfs",
            Self::SmbServer => "smb",
        };
        let Some(rest) = uri.strip_prefix(scheme).and_then(|s| s.strip_prefix("://")) else {
            return false;
        };
        // A server's share list has only an authority; a share has a path.
        let server_only = rest.trim_end_matches('/').find('/').is_none();
        match self {
            Self::SmbServer => server_only,
            Self::Smb => !server_only,
            _ => true,
        }
    }
    /// Network shares and phones take native changes and writes. Cameras and
    /// SMB share lists remain browse-and-import sources.
    pub fn changeable(self) -> bool {
        matches!(
            self,
            Self::Smb | Self::Dav | Self::Davs | Self::Nfs | Self::Mtp
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handle {
    pub service: String,
    pub id: String,
    pub epoch: u64,
}
pub type DeviceHandle = Handle;
pub type MountHandle = Handle;
impl Handle {
    pub fn validate(&self) -> Result<(), String> {
        if valid_epoch(&self.service) && valid_epoch(&self.id) && self.epoch != 0 {
            Ok(())
        } else {
            Err("That connection is no longer current. Choose it again.".into())
        }
    }
}
pub fn valid_epoch(s: &str) -> bool {
    crate::user_service_socket::is_nonzero_lower_hex_32(s)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    PublishedUnconfirmed,
    TlsCertificate,
    MissingPackage,
    Permission,
    Busy,
    LockedOrNotOffering,
    Unsupported,
    Disconnected,
    Stale,
    Cancelled,
    Limit,
    Io,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeFailure {
    pub domain: String,
    pub code: i32,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
    pub native: Option<NativeFailure>,
}
impl Failure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            native: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Readiness {
    Starting,
    Ready,
    Failed { failure: Failure },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FuseOwner {
    pub pid: u32,
    pub start_ticks: u64,
    pub descriptor: i32,
    pub device: u64,
    pub inode: u64,
    pub rdev: u64,
    pub argument: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bridge {
    pub identity: u64,
    pub actual_root: PathBuf,
    pub read_only: bool,
    pub owner: Option<FuseOwner>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsbAddress {
    pub bus: u16,
    pub device: u16,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub native_list: bool,
    pub native_pull: bool,
    pub stream_read: Option<bool>,
    pub read_only_projection: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub handle: DeviceHandle,
    pub title: String,
    pub transport: Transport,
    pub can_mount: bool,
    pub usb: Option<UsbAddress>,
    pub capabilities: Capabilities,
    pub failure: Option<Failure>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    pub handle: MountHandle,
    pub device: Option<DeviceHandle>,
    pub title: String,
    pub transport: Transport,
    pub readiness: Readiness,
    /// Present only after mapping the native GIO root to the actual broker mount and confirming it.
    pub actual_root: Option<PathBuf>,
    pub challenge: Option<AuthChallenge>,
    pub capabilities: Capabilities,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectRef {
    pub mount: MountHandle,
    pub relative_path: String,
}
impl ObjectRef {
    pub fn validate(&self) -> Result<(), String> {
        self.mount.validate()?;
        validate_relative(&self.relative_path)
    }
}
pub fn validate_relative(s: &str) -> Result<(), String> {
    if s.len() <= MAX_TEXT
        && !s.contains('\0')
        && (s.is_empty() || s.split('/').all(|c| !c.is_empty() && c != "." && c != ".."))
    {
        Ok(())
    } else {
        Err("Choose a file inside the connected source.".into())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    File,
    Directory,
    Other,
}
/// One change to an object on a changeable mount, applied by its backend on
/// the exact connected mount and answered with the backend's own result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    /// Creates the object as a folder; refused when anything has that name.
    MakeDirectory,
    /// Removes a file or an empty folder. Network shares keep no Trash.
    Delete,
    /// Gives the object another path on the same mount. Without `replace`
    /// the backend refuses when the destination exists; with it, a file may
    /// take an existing file's place.
    Move { to: String, replace: bool },
}
impl Change {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Move { to, .. } if to.is_empty() => {
                Err("Choose a destination inside the connected source.".into())
            }
            Self::Move { to, .. } => validate_relative(to),
            Self::MakeDirectory | Self::Delete => Ok(()),
        }
    }
}
/// Separate from Reply so legacy strict decoders do not reject it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeReply {
    pub service: String,
    pub failure: Option<Failure>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    pub display_name: String,
    pub kind: ObjectKind,
    pub size: Option<u64>,
    /// Seconds since the epoch, or nothing when the source states no date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<i64>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Completeness {
    Complete,
    Partial { failure: Option<Failure> },
    Failed { failure: Failure },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListingCursor {
    pub handle: Handle,
    pub offset: u32,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Enumeration {
    pub object: ObjectRef,
    pub entries: Vec<Entry>,
    pub cursor: Option<ListingCursor>,
    pub completeness: Completeness,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ImportState {
    Running,
    Cancelling,
    Finishing,
    Complete,
    Cancelled,
    Failed { failure: Failure },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Import {
    pub handle: Handle,
    pub source: ObjectRef,
    pub destination: PathBuf,
    /// Retained on cancellation/error, never mistaken for a certified import.
    pub partial: PathBuf,
    pub bytes: u64,
    pub total: Option<u64>,
    pub state: ImportState,
    pub published: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthChallenge {
    pub serial: u64,
    pub message: String,
    pub default_username: String,
    pub default_domain: String,
    pub need_username: bool,
    pub need_domain: bool,
    pub need_password: bool,
    pub anonymous_supported: bool,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuthAnswer {
    Credentials {
        username: String,
        domain: String,
        password: String,
        anonymous: bool,
    },
    Cancel,
}
impl std::fmt::Debug for AuthAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthAnswer (contents withheld)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub service: String,
    pub revision: u64,
    pub readiness: Readiness,
    pub bridge: Option<Bridge>,
    pub devices: Vec<Device>,
    pub discovery: Completeness,
    pub mounts: Vec<Mount>,
    pub imports: Vec<Import>,
}
/// Optional operations use dedicated replies so legacy strict decoders keep
/// accepting the snapshot and reply formats they already know.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilitiesReply {
    pub service: String,
    pub leased_enumeration_version: u32,
    pub reserved_mount_version: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReservationReply {
    pub snapshot: Snapshot,
    pub attempt: Handle,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Capabilities,
    Snapshot,
    /// One snapshot now, then another only when the service revision changes.
    Subscribe,
    Discover,
    Mount {
        device: DeviceHandle,
    },
    /// Generic transport intent for the separately owned network policy service.
    MountUri {
        service: String,
        attempt: Handle,
        interactive: bool,
        transport: Transport,
        uri: String,
        title: String,
    },
    /// The attached socket owns this unused reservation until admission.
    ReserveMountAttempt {
        service: String,
    },
    MountReserved {
        attempt: Handle,
        interactive: bool,
        transport: Transport,
        uri: String,
        title: String,
    },
    Unmount {
        mount: MountHandle,
    },
    Enumerate {
        object: ObjectRef,
        cursor: Option<ListingCursor>,
    },
    /// Only the first request carries the caller-held lifetime socket.
    EnumerateLeased {
        object: ObjectRef,
        cursor: Option<ListingCursor>,
    },
    Import {
        object: ObjectRef,
        destination: PathBuf,
    },
    ImportStatus {
        import: Handle,
    },
    CancelImport {
        import: Handle,
    },
    ForgetImport {
        import: Handle,
    },
    Answer {
        mount: MountHandle,
        serial: u64,
        answer: AuthAnswer,
    },
    /// Answered with `ChangeReply`.
    Change {
        object: ObjectRef,
        change: Change,
    },
    /// Creates `object` (must not exist) from exact `length` bytes to EOF on the attached fd, then
    /// closes it and answers with the close result in `ChangeReply`.
    /// Refuses and deletes the new object if the source ends early or exceeds `length`.
    Write {
        object: ObjectRef,
        length: u64,
    },
}
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GvfsRequest (contents withheld)")
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub snapshot: Snapshot,
    pub failure: Option<Failure>,
    pub mount: Option<MountHandle>,
    pub enumeration: Option<Enumeration>,
    pub import: Option<Import>,
}
impl Request {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Mount { device } => device.validate(),
            Self::Unmount { mount } => mount.validate(),
            Self::Enumerate { object, cursor } | Self::EnumerateLeased { object, cursor } => {
                object.validate()?;
                if let Some(cursor) = cursor {
                    cursor.handle.validate()?;
                }
                Ok(())
            }
            Self::Import {
                object,
                destination,
            } => {
                object.validate()?;
                if !destination.is_absolute() || destination.as_os_str().len() > MAX_TEXT {
                    return Err("Choose a local destination by its full path.".into());
                }
                Ok(())
            }
            Self::ImportStatus { import }
            | Self::CancelImport { import }
            | Self::ForgetImport { import } => import.validate(),
            Self::MountUri {
                service,
                attempt,
                transport,
                uri,
                title,
                ..
            } => {
                attempt.validate()?;
                if attempt.service != *service || !valid_epoch(service) {
                    return Err("That connection is no longer current. Choose it again.".into());
                }
                validate_mount_intent(*transport, uri, title)
            }
            Self::MountReserved {
                attempt,
                transport,
                uri,
                title,
                ..
            } => {
                attempt.validate()?;
                validate_mount_intent(*transport, uri, title)
            }
            Self::ReserveMountAttempt { service } => {
                if valid_epoch(service) {
                    Ok(())
                } else {
                    Err("That connection is no longer current. Choose it again.".into())
                }
            }
            Self::Answer {
                mount,
                serial,
                answer,
            } => {
                mount.validate()?;
                if *serial == 0 {
                    return Err("That prompt is no longer current.".into());
                }
                if let AuthAnswer::Credentials {
                    username,
                    domain,
                    password,
                    ..
                } = answer
                {
                    if [username, domain, password]
                        .iter()
                        .any(|s| s.len() > MAX_TEXT || s.contains('\0'))
                    {
                        return Err("That authentication answer is too long.".into());
                    }
                }
                Ok(())
            }
            Self::Change { object, change } => {
                object.validate()?;
                if object.relative_path.is_empty() {
                    return Err("The top folder of a connected source cannot be changed.".into());
                }
                change.validate()
            }
            Self::Write { object, .. } => {
                object.validate()?;
                if object.relative_path.is_empty() {
                    return Err("Choose a file name inside the connected source.".into());
                }
                Ok(())
            }
            Self::Capabilities | Self::Snapshot | Self::Subscribe | Self::Discover => Ok(()),
        }
    }
}
fn validate_mount_intent(transport: Transport, uri: &str, title: &str) -> Result<(), String> {
    if !transport.accepts(uri)
        || uri.len() > MAX_URI
        || title.len() > MAX_TEXT
        || uri.chars().any(char::is_control)
        || uri
            .split("://")
            .nth(1)
            .unwrap_or("")
            .split('/')
            .next()
            .unwrap_or("")
            .contains('@')
    {
        return Err("That address does not match the requested connection type. Enter credentials in its prompt.".into());
    }
    Ok(())
}
mod socket;
pub use socket::{
    call, call_with_directory, call_with_lease, capabilities, change, connect, listen, peer_is,
    read_frame, read_frame_bounded, read_packet, reserve_mount_attempt, socket_address, subscribe,
    write, write_frame, write_packet, Lease, SOCKET_NAME,
};

#[cfg(test)]
mod tests;

/// Clock for measuring a frame exchange's absolute budget: session processes and headless tests use
/// their named watchdog clock, while apps use [`MachineClock`].
pub trait FrameClock {
    fn deadline(&self, after: Duration) -> Instant;
    fn remaining(&self, deadline: Instant) -> Duration;
}

/// The machine's monotonic clock, for a client that runs on no other.
#[derive(Clone, Copy, Debug, Default)]
pub struct MachineClock;

impl FrameClock for MachineClock {
    #[allow(clippy::disallowed_methods)] // An app's reading; SeedDesk's processes hand their own clock.
    fn deadline(&self, after: Duration) -> Instant {
        Instant::now() + after
    }

    #[allow(clippy::disallowed_methods)] // An app's reading; SeedDesk's processes hand their own clock.
    fn remaining(&self, deadline: Instant) -> Duration {
        deadline.saturating_duration_since(Instant::now())
    }
}
