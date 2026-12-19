//! Native Bluetooth file exchange wire types; deserializing them never opens files, trusts sockets,
//! grants receive consent, or recreates provider connections.
//! The pure reducer runs in a Settings worker or retained helper without depending on desktop
//! generation lifetimes or UI code.

use serde::{Deserialize, Serialize};

pub mod domain;

pub mod recovered;

#[cfg(test)]
mod tests;

/// Allocated by the retained operation owner, never by a row position. The
/// owner must not reuse a request serial during its lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RequestId {
    pub owner: u64,
    pub serial: u64,
}

/// A bus reconnect is a new epoch, even if the new daemon reuses unique names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProviderId {
    pub bus_epoch: u64,
    pub unique_owner: String,
}

/// External BlueZ profile accounting is separate from our process and file
/// ownership. EOF, process reap and Peer.Ping never establish profile removal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileFinalization {
    /// No registration was attempted, or an explicit refusal established that
    /// this operation did not acquire the profile. Absence of an ACK is not it.
    NotAcquired,
    /// The installed provider has no positive public unregister receipt on
    /// this path. A later successful registration is a new admission, not proof
    /// that this earlier registration was cleaned up.
    Unconfirmed { reason: String },
}

/// Terminal observation from the retained native actor after all owned processes, sessions, source
/// leases, and temp storage settle.
/// Deserializing grants no authority or cleanup proof; an open stage requires an explicit
/// `KeptReceivedData` custody receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSettlement {
    pub actor: RequestId,
    /// None covers a startup that never obtained a verified provider identity.
    pub provider: Option<ProviderId>,
    pub profile: ProfileFinalization,
}

/// Both BlueZ incarnation and exact adapter/device are chosen at admission.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DeviceId {
    pub bluez: ProviderId,
    pub adapter_path: String,
    pub device_path: String,
    pub address: String,
}

/// Paths belong to an exact obexd owner. The local incarnation distinguishes
/// removal and re-creation of an object at the same path by that same owner.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TransferId {
    pub request: RequestId,
    pub provider: ProviderId,
    pub device: DeviceId,
    pub session_path: String,
    pub transfer_path: String,
    pub incarnation: u64,
}

/// Labels for retained capabilities, not paths the provider may reopen.
/// The owner holds the actual readable regular-file FD for this whole lease.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceId {
    pub lease: u64,
    pub device: u64,
    pub inode: u64,
    pub display_name: String,
    pub size: Option<u64>,
}

/// The owner holds the chosen directory FD, including when its pathname moves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryId {
    pub lease: u64,
    pub device: u64,
    pub inode: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Destination {
    pub directory: DirectoryId,
    pub name: String,
}

/// Exact closed private stage retained by the native operation owner. This
/// receipt describes its held file; a client cannot supply a replacement path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageId {
    pub lease: u64,
    pub device: u64,
    pub inode: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Completeness {
    Confirmed,
    Unconfirmed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivedData {
    pub stage: StageId,
    pub completeness: Completeness,
}

/// Identity of a synced recovery record and its actual named payload. The
/// payload may differ from the original stage after saving an unlinked file.
/// These labels grant no pathname access, destination lease or receive consent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryId {
    pub launch: RequestId,
    pub scope_device: u64,
    pub scope_inode: u64,
    pub record: String,
    pub payload_device: u64,
    pub payload_inode: u64,
    pub bytes: u64,
}

/// Minted by the native owner only after closed data and its recovery metadata
/// are durable, with the exact original stage bound to that custody receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetainedDataReceipt {
    pub transfer: TransferId,
    pub data: ReceivedData,
    pub recovery: RecoveryId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetainedReason {
    CompletenessUnconfirmed,
    Stopped,
    ProviderLost,
    PublicationFailed(Failure),
}

/// A receive window is explicitly opened by the person. Every incoming item
/// still needs its own approval of the complete offer and final destination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiveConsent {
    pub id: RequestId,
    pub provider: ProviderId,
    pub directory: DirectoryId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingOffer {
    pub transfer: TransferId,
    /// The exact pending Agent1.AuthorizePush call, including on a server
    /// transfer object reused for another push in the same session.
    pub authorization_serial: u32,
    pub consent: RequestId,
    pub remote_name: String,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum File {
    Send(SourceId),
    Receive {
        offer: Box<IncomingOffer>,
        destination: Option<Destination>,
    },
}

/// Progress is observed, not estimated. None never means a zero-byte object.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub transferred: u64,
    pub total: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Failure {
    ProviderLost,
    Refused,
    Provider(String),
    DestinationExists,
    Publication(String),
    PublishedUnexpectedSize {
        destination: Destination,
        expected: u64,
        actual: u64,
    },
    InvalidProgress,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Sent {
        bytes: u64,
    },
    /// The provider confirmed the send protocol, but did not expose a final
    /// measured byte count. Keep declared size and observed progress distinct.
    SentReported {
        advertised_size: u64,
        observed_transferred: u64,
    },
    Received {
        bytes: u64,
        destination: Destination,
    },
    /// The person deliberately saved data whose transfer completeness the
    /// provider could not establish. This never claims a complete transfer.
    SavedReceivedData {
        bytes: u64,
        destination: Destination,
        completeness: Completeness,
    },
    DiscardedReceivedData {
        bytes: u64,
        completeness: Completeness,
    },
    /// Durable custody for a later explicit Save or Discard, without claiming
    /// a complete transfer or restoring any old chosen-directory authority.
    KeptReceivedData {
        data: ReceivedData,
        recovery: RecoveryId,
    },
    Cancelled {
        transferred: u64,
    },
    Failed {
        transferred: u64,
        reason: Failure,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Starting,
    AwaitingApproval,
    Transferring,
    Stopping,
    Publishing,
    /// Settle provider/session/agent resources while keeping the exact stage.
    Retaining {
        reason: RetainedReason,
        error: Option<String>,
    },
    /// Closed data awaits explicit Save received data or Discard. Keeping it
    /// is intentional ownership, not an orphaned temporary file.
    Retained {
        reason: RetainedReason,
    },
    /// Keep the actual stage until synced recovery custody is acknowledged.
    Keeping {
        error: Option<String>,
    },
    /// An outcome is provisional until all resources are accounted for.
    Cleaning {
        outcome: Outcome,
        error: Option<String>,
    },
    Finished(Outcome),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transfer {
    pub request: RequestId,
    pub provider: ProviderId,
    pub device: DeviceId,
    pub identity: Option<TransferId>,
    pub file: File,
    pub progress: Progress,
    /// The native closed-data receipt remains exact even when its byte count
    /// conflicts with an earlier size or progress observation. Such data must
    /// be retained for an explicit decision and never reports full receipt.
    #[serde(default)]
    pub receive_size_conflict: bool,
    /// The sender went past the size it announced, so the receive was stopped
    /// exactly as the person's Stop stops it. Not set when the person stopped it.
    #[serde(default)]
    pub exceeded_announced_size: bool,
    pub received: Option<ReceivedData>,
    pub stop_requested: bool,
    pub phase: Phase,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub provider: Option<ProviderId>,
    pub receive: Option<ReceiveConsent>,
    pub receive_ready: bool,
    pub retiring_receive: Option<ReceiveConsent>,
    pub agent_error: Option<String>,
    pub transfers: Vec<Transfer>,
    /// Terminal observations need no native worker, agent or timer.
    #[serde(default)]
    pub provider_settlements: Vec<ProviderSettlement>,
    #[serde(default)]
    pub recovered: recovered::Snapshot,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Recovery(recovered::Request),
    Send {
        id: RequestId,
        provider: ProviderId,
        device: DeviceId,
        source: SourceId,
    },
    EnableReceive(ReceiveConsent),
    DisableReceive {
        consent: RequestId,
    },
    Approve {
        offer: IncomingOffer,
        destination: Destination,
    },
    Refuse {
        offer: IncomingOffer,
    },
    Stop {
        transfer: TransferId,
    },
    /// A start has no provider object yet; it still has exact request identity.
    StopStarting {
        request: RequestId,
    },
    SaveReceivedData {
        transfer: TransferId,
        stage: StageId,
        destination: Destination,
    },
    DiscardReceivedData {
        transfer: TransferId,
        stage: StageId,
    },
    KeepReceivedData {
        transfer: TransferId,
        stage: StageId,
    },
    RetryCleanup {
        request: RequestId,
    },
    RetryReceiveCleanup {
        consent: RequestId,
    },
    Acknowledge {
        request: RequestId,
    },
    AcknowledgeProvider {
        actor: RequestId,
        provider: Option<ProviderId>,
    },
}

/// Validates a remote suggested single filename component, rejecting path syntax and invisible
/// controls instead of silently mutating approved names.
/// Filesystem length limits are enforced by the held-directory publisher, not an arbitrary cap
/// here.
pub fn valid_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.chars().any(|c| {
            c.is_control()
                || matches!(c, '/' | '\\' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

/// Whether a received file may be given this name. It is never a hidden one:
/// programs read hidden files by name when they start, as a shell reads its
/// start-up files, without the person opening them.
pub fn valid_received_name(name: &str) -> bool {
    valid_file_name(name) && !name.starts_with('.')
}

/// What the name field of a received file suggests for the name its sender
/// gave it. Only the person's approval makes it, or another, the file's name.
pub fn suggested_received_name(remote: &str) -> String {
    remote.trim_start_matches('.').to_owned()
}

impl ProviderId {
    pub fn valid(&self) -> bool {
        self.bus_epoch != 0
            && self.unique_owner.starts_with(':')
            && self.unique_owner[1..].contains('.')
            && self.unique_owner[1..].split('.').all(|p| {
                !p.is_empty()
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
    }
}

impl RequestId {
    pub fn valid(self) -> bool {
        self.owner != 0 && self.serial != 0
    }
}

impl DeviceId {
    pub fn valid(&self) -> bool {
        self.bluez.valid()
            && object_path(&self.adapter_path)
            && self.adapter_path.starts_with("/org/bluez/")
            && self
                .device_path
                .starts_with(&format!("{}/", self.adapter_path))
            && object_path(&self.device_path)
            && self.address.len() == 17
            && self.address.split(':').count() == 6
            && self
                .address
                .split(':')
                .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
    }
}

impl TransferId {
    pub fn valid(&self) -> bool {
        self.request.valid()
            && self.provider.valid()
            && self.device.valid()
            && self.incarnation != 0
            && object_path(&self.session_path)
            && self.session_path != "/"
            && object_path(&self.transfer_path)
            && self
                .transfer_path
                .starts_with(&format!("{}/", self.session_path))
    }
}

fn object_path(path: &str) -> bool {
    path.starts_with('/')
        && (path == "/"
            || path[1..].split('/').all(|p| {
                !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            }))
}
