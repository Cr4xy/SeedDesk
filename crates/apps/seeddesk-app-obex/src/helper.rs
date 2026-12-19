//! Settings' on-request outgoing OBEX process: dispatch ARGUMENT before window arg parsing and
//! private-bus setup, then exit; one actor retains admitted sources and one provider without
//! closing observation killing leases.
//! Send and receive attempts check actor-global native admission; actual transfer/consent authority
//! still requires the worker's exact Begin.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::process::{ChildStdin, ChildStdout, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver, TryRecvError},
    Arc, Mutex, TryLockError,
};
use std::time::{Duration, Instant};

use seeddesk_app_services::dbus::asynchronous::Channel;
use seeddesk_app_services::dbus::{
    Connection, Message, Value, MESSAGE_TYPE_ERROR, MESSAGE_TYPE_METHOD_CALL,
    MESSAGE_TYPE_METHOD_RETURN, MESSAGE_TYPE_SIGNAL,
};
use seeddesk_app_services::file_question::{SelectionKind, SelectionReceipt};
use seeddesk_app_services::obex_protocol::recovered;
use seeddesk_app_services::obex_protocol::{
    Destination, DeviceId, DirectoryId, Failure, IncomingOffer, ProfileFinalization, Progress,
    ProviderId, ProviderSettlement, ReceiveConsent, ReceivedData, RecoveryId, RequestId,
    RetainedDataReceipt, SourceId, StageId, TransferId,
};
use seeddesk_app_services::owned_work::RunWorkers;
use seeddesk_app_services::wait::{self, Interest};
use seeddesk_app_storage::owned_child::{CommandSpec, OwnedChild};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use super::destination::{DirectoryLease, Publication};
use super::owned_provider;
use super::receive::{NativeAgent, OfferMetadata, ReceiveEvent};
use super::source::{self, Admission, Lease};
use super::ServiceBinding;

pub(super) const ARGUMENT: &str = "--obex-helper";

const VERSION: u32 = 1;
// Only metadata crosses these pipes. File length is deliberately unlimited.
const MAX_FRAME: usize = 64 * 1024;
const MAX_EVENTS: usize = 32;
const IO_BUDGET: Duration = Duration::from_secs(15);
// Bound control settlement only. An ordinary active file has no throughput
// deadline; Stop or terminal cleanup cannot wait forever on a live daemon.
const CONTROL_BUDGET: Duration = Duration::from_secs(15);
const TURN: Duration = Duration::from_millis(100);
const BUS: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const SERVICE: &str = "org.bluez.obex";
const ROOT: &str = "/org/bluez/obex";
const CLIENT: &str = "org.bluez.obex.Client1";
const SESSION: &str = "org.bluez.obex.Session1";
const PUSH: &str = "org.bluez.obex.ObjectPush1";
const TRANSFER: &str = "org.bluez.obex.Transfer1";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

// Thread-pool job completions do not wake fd polling, so active work caps each wait to TURN.
fn reactor_wait_bound(active: bool) -> impl wait::Bound {
    let cadence = wait::Once::after(TURN);
    move || {
        if active {
            wait::Bound::remaining(&cadence)
        } else {
            wait::Bound::remaining(&wait::Forever)
        }
    }
}

/// Provider evidence, not a UI/domain Outcome. The Settings worker feeds
/// this through obex_protocol::domain::Model before exposing a final state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum NativeResult {
    Complete {
        advertised_size: u64,
        observed_transferred: u64,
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
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    pub version: u32,
    pub request: RequestId,
    pub serial: u64,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum Action {
    /// Exact source custody only: no provider, alias, session or transfer.
    InspectSource {
        source: Admission,
    },
    Start {
        device: DeviceId,
        binding: ServiceBinding,
        source: Admission,
    },
    /// Only the worker's accepted domain StartSend effect sends this exact
    /// handshake. Admission metadata by itself never starts radio work.
    Begin {
        provider: ProviderId,
        source: SourceId,
    },
    /// None addresses the exact request before its object has reached the
    /// worker. Binding may already have happened inside the native actor.
    Stop {
        transfer: Option<TransferId>,
    },
    RetryCleanup,
    Receive(ReceiveAction),
    Recovery(RecoveryAction),
    /// Detach observation, preserving the operation through final accounting.
    Detach,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Event {
    pub version: u32,
    pub request: RequestId,
    pub serial: u64,
    pub detail: Detail,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum Detail {
    /// The inspection duplicate is closed. These are process observations,
    /// not transfer readiness or proof that obexd can open a source alias.
    SourceInspected {
        context: serde_json::Value,
    },
    Admitted {
        source: SourceId,
        send_unavailable: String,
        receive_unavailable: String,
    },
    Provider(ProviderId),
    Bound(TransferId),
    Progress {
        transfer: TransferId,
        progress: Progress,
    },
    StopRequested,
    /// Acknowledgement is observation only, never a terminal result.
    CancelAcknowledged(TransferId),
    Settling(NativeResult),
    CleanupPending(String),
    /// Session removal/provider disappearance, connection shutdown and private
    /// source cleanup have all happened before this event is produced.
    Finished(NativeResult),
    Refused(String),
    ActorCleanupPending(String),
    ProviderScope(ProviderScope),
    ProviderSettled(ProviderSettlement),
    ActorFinished,
    Receive(ReceiveDetail),
    Recovery(RecoveryDetail),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum ReceiveAction {
    Prepare {
        directory: SelectionReceipt,
        descriptor: i32,
        bluez: ProviderId,
        binding: ServiceBinding,
        incoming_owner: u64,
    },
    Begin {
        consent: ReceiveConsent,
    },
    End {
        consent: RequestId,
    },
    Approve {
        offer: IncomingOffer,
        destination: Destination,
    },
    Reject {
        offer: IncomingOffer,
    },
    /// Only a rejected offer which never started stage preparation can be
    /// released without a domain cleanup ticket.
    ReleaseRejected {
        offer: IncomingOffer,
    },
    Cancel {
        transfer: TransferId,
    },
    Publish {
        transfer: TransferId,
        data: ReceivedData,
        destination: Destination,
    },
    CancelPublication {
        transfer: TransferId,
    },
    Keep {
        transfer: TransferId,
        stage: StageId,
        attempt: u64,
    },
    /// The worker sends this only after Model.kept accepted the exact receipt.
    AdoptKept {
        attempt: u64,
        receipt: RetainedDataReceipt,
    },
    Cleanup {
        transfer: TransferId,
        stage: Option<StageId>,
        attempt: u64,
        retain: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum RecoveryAction {
    Scan,
    PrepareSave {
        entry: recovered::Id,
        directory: SelectionReceipt,
        descriptor: i32,
        name: String,
    },
    AbandonSave {
        entry: recovered::Id,
    },
    Publish {
        entry: Box<recovered::Entry>,
        destination: Destination,
    },
    CancelPublication {
        entry: recovered::Id,
    },
    Cleanup {
        entry: Box<recovered::Entry>,
        attempt: u64,
        retain: bool,
    },
    Release {
        attempt: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum RecoveryDetail {
    Entry(Box<recovered::Entry>),
    Notice(String),
    Scanned(Result<(), String>),
    DirectoryAcquired {
        entry: recovered::Id,
        directory: DirectoryId,
    },
    Prepared {
        entry: recovered::Id,
        destination: Destination,
    },
    SavePreparationFailed {
        entry: recovered::Id,
        reason: String,
    },
    SaveAbandoned {
        entry: recovered::Id,
        result: Result<(), String>,
    },
    Publication {
        entry: recovered::Id,
        result: NativePublication,
    },
    Cleanup {
        entry: recovered::Id,
        attempt: u64,
        retained: bool,
        result: Result<(), String>,
    },
    ReleaseRetained {
        attempt: u64,
        entry: recovered::Id,
    },
    Released {
        attempt: u64,
        result: Result<(), String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum NativePublication {
    Published { bytes: u64 },
    Cancelled,
    Exists,
    Failed(String),
}
impl From<seeddesk_app_services::obex_protocol::domain::PublicationResult> for NativePublication {
    fn from(result: seeddesk_app_services::obex_protocol::domain::PublicationResult) -> Self {
        use seeddesk_app_services::obex_protocol::domain::PublicationResult as R;
        match result {
            R::Published { bytes } => Self::Published { bytes },
            R::Cancelled => Self::Cancelled,
            R::Exists => Self::Exists,
            R::Failed(reason) => Self::Failed(reason),
        }
    }
}
impl From<NativePublication> for seeddesk_app_services::obex_protocol::domain::PublicationResult {
    fn from(result: NativePublication) -> Self {
        match result {
            NativePublication::Published { bytes } => Self::Published { bytes },
            NativePublication::Cancelled => Self::Cancelled,
            NativePublication::Exists => Self::Exists,
            NativePublication::Failed(reason) => Self::Failed(reason),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum ReceiveDetail {
    DirectoryAcquired {
        directory: DirectoryId,
    },
    Prepared {
        provider: ProviderId,
        bluez: ProviderId,
        directory: DirectoryId,
        incoming_owner: u64,
    },
    Ready(ReceiveConsent),
    Offer(IncomingOffer),
    OfferEnded {
        offer: IncomingOffer,
        reason: String,
    },
    RejectedReleased(IncomingOffer),
    /// The native owner proved that no stage writer was ever granted. A
    /// partial filename reply or missing close witness cannot produce this.
    AuthorizationFailed {
        offer: IncomingOffer,
        reason: String,
    },
    Kept {
        transfer: TransferId,
        attempt: u64,
        result: Box<Result<RetainedDataReceipt, String>>,
    },
    KeptAdopted {
        attempt: u64,
        receipt: RetainedDataReceipt,
        result: Result<(), String>,
    },
    Progress {
        transfer: TransferId,
        progress: Progress,
    },
    Data {
        transfer: TransferId,
        data: ReceivedData,
        provider_failed: bool,
    },
    Failed {
        transfer: TransferId,
        reason: String,
    },
    Publication {
        transfer: TransferId,
        result: NativePublication,
    },
    Cleanup {
        transfer: TransferId,
        attempt: u64,
        retained: bool,
        result: Result<(), String>,
    },
    Ended {
        consent: RequestId,
        result: Result<(), String>,
    },
}

/// Descriptive identity of the actual held native scope. It grants no path,
/// stage, consent or publication authority and is never accepted from callers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProviderScope {
    pub actor: RequestId,
    pub provider: ProviderId,
    pub device: u64,
    pub inode: u64,
}
impl ProviderScope {
    pub(super) fn valid(&self, actor: RequestId) -> bool {
        self.actor == actor
            && actor.valid()
            && self.provider.valid()
            && self.device != 0
            && self.inode != 0
    }
    pub(super) fn matches(&self, recovery: &RecoveryId) -> bool {
        self.valid(recovery.launch)
            && self.device == recovery.scope_device
            && self.inode == recovery.scope_inode
            && recovery.payload_device != 0
            && recovery.payload_inode != 0
            && seeddesk_app_services::obex_protocol::valid_file_name(&recovery.record)
    }
}

pub(super) fn valid_recovery_entry(
    scan: RequestId,
    expected_serial: u64,
    entry: &recovered::Entry,
    require_reason: bool,
) -> bool {
    entry.id.scan == scan
        && entry.id.serial == expected_serial
        && !matches!(
            &entry.data,
            recovered::Data::Closed(data)
                if data.stage.lease != entry.id.serial
                    || data.stage.device != entry.record.payload_device
                    || data.stage.inode != entry.record.payload_inode
                    || data.stage.bytes != entry.record.bytes
                    || !matches!(
                        &data.completeness,
                        seeddesk_app_services::obex_protocol::Completeness::Unconfirmed { reason }
                            if !require_reason || !reason.is_empty()
                    )
        )
}

struct ExpectedMode {
    selection: SelectionReceipt,
    bluez: ProviderId,
    incoming_owner: u64,
    acquired: bool,
}
struct IncomingScope {
    consent: RequestId,
    provider: ProviderId,
    bluez: ProviderId,
    high: u64,
    ready: bool,
}

impl IncomingScope {
    fn admit(&mut self, request: RequestId, offer: &IncomingOffer) -> Result<(), String> {
        if !self.ready
            || !request.valid()
            || offer.transfer.request != request
            || !offer.transfer.valid()
            || offer.transfer.provider != self.provider
            || offer.transfer.device.bluez != self.bluez
            || offer.consent != self.consent
            || offer.authorization_serial == 0
            || Some(request.serial) != self.high.checked_add(1)
        {
            return Err(
                "The incoming offer does not match the authorized owner/provider scope.".into(),
            );
        }
        self.high = request.serial;
        Ok(())
    }
}

struct IncomingLease {
    offer: IncomingOffer,
    approval_requested: bool,
    callback_ended: bool,
    observed_data: bool,
    data: Option<ReceivedData>,
    retained: bool,
    keep: Option<(u64, StageId)>,
    kept: Option<(u64, RetainedDataReceipt)>,
}
impl IncomingLease {
    fn new(offer: IncomingOffer) -> Self {
        Self {
            offer,
            approval_requested: false,
            callback_ended: false,
            observed_data: false,
            data: None,
            retained: false,
            keep: None,
            kept: None,
        }
    }
    fn approval(&mut self, offer: &IncomingOffer) -> Result<(), String> {
        if self.offer != *offer || self.approval_requested || self.callback_ended {
            return Err("The incoming authorization is no longer awaiting approval.".into());
        }
        self.approval_requested = true;
        Ok(())
    }
    fn end_callback(&mut self, offer: &IncomingOffer) -> Result<(), String> {
        if self.offer != *offer || self.callback_ended {
            return Err("An unrelated authorization was retired.".into());
        }
        // The callback may expire while a previously dispatched approval is
        // still in flight. Only native preparation/cleanup decides its caps.
        self.callback_ended = true;
        Ok(())
    }
    fn closed_data(&mut self, request: RequestId, data: &ReceivedData) -> Result<(), String> {
        if data.stage.lease != request.serial
            || self.data.is_some()
            || !matches!(
                data.completeness,
                seeddesk_app_services::obex_protocol::Completeness::Unconfirmed { .. }
            )
        {
            return Err("The stock provider supplied an invalid closed-data receipt; native custody remains retained.".into());
        }
        self.data = Some(data.clone());
        Ok(())
    }
    fn prepare_keep(&mut self, stage: &StageId, attempt: u64) -> Result<(), String> {
        if attempt == 0
            || !self.retained
            || self.keep.is_some()
            || self.kept.is_some()
            || !self.data.as_ref().is_some_and(|data| data.stage == *stage)
        {
            return Err("The Keep request does not match the exact retained data.".into());
        }
        self.keep = Some((attempt, stage.clone()));
        Ok(())
    }
    fn kept(
        &mut self,
        attempt: u64,
        result: &Result<RetainedDataReceipt, String>,
        scope: &ProviderScope,
    ) -> Result<(), String> {
        let (expected, stage) = self.keep.as_ref().ok_or("No Keep attempt is pending.")?;
        if *expected != attempt {
            return Err("The Keep result belongs to another attempt.".into());
        }
        if let Ok(receipt) = result {
            if receipt.transfer != self.offer.transfer
                || self.data.as_ref() != Some(&receipt.data)
                || receipt.data.stage != *stage
                || receipt.recovery.bytes != stage.bytes
                || !scope.matches(&receipt.recovery)
                || scope.provider != receipt.transfer.provider
            {
                return Err(
                    "The retained-data receipt changed its exact stage or native scope.".into(),
                );
            }
            self.kept = Some((attempt, receipt.clone()));
        }
        self.keep = None;
        Ok(())
    }
    fn adoption(&self, attempt: u64, receipt: &RetainedDataReceipt) -> Result<(), String> {
        if self.kept.as_ref() != Some(&(attempt, receipt.clone())) {
            return Err("The adoption does not match the accepted durable receipt.".into());
        }
        Ok(())
    }
    fn release_rejected(&self, offer: &IncomingOffer) -> Result<(), String> {
        if self.offer != *offer || !self.callback_ended || self.approval_requested {
            return Err("The incoming offer still requires exact storage cleanup.".into());
        }
        Ok(())
    }
}
fn receive_mode_retired(scope: Option<&mut IncomingScope>, result: &Result<(), String>) -> bool {
    if let Some(scope) = scope {
        scope.ready = false;
    }
    result.is_ok()
}

#[derive(Default)]
struct ActorSettlement {
    provider: Option<ProviderId>,
    accepted: bool,
}
impl ActorSettlement {
    fn bound(&mut self, provider: &ProviderId) -> Result<(), String> {
        if self.accepted
            || !provider.valid()
            || self.provider.as_ref().is_some_and(|old| old != provider)
        {
            return Err("The helper changed its owned provider identity.".into());
        }
        self.provider = Some(provider.clone());
        Ok(())
    }
    fn accept(
        &mut self,
        actor: RequestId,
        receipt: &ProviderSettlement,
        live: bool,
    ) -> Result<(), String> {
        if self.accepted
            || live
            || receipt.actor != actor
            || receipt.provider != self.provider
            || (receipt.provider.is_some()
                && matches!(receipt.profile, ProfileFinalization::NotAcquired))
        {
            return Err(
                "The helper settlement does not match its exact finished resources.".into(),
            );
        }
        self.accepted = true;
        Ok(())
    }
}

/// Keep this on a Settings worker, including after its page/window closes.
/// All pipe operations may wait; none belongs on a window's event thread.
pub(super) struct Client {
    child: Option<OwnedChild>,
    input: Option<ChildStdin>,
    output: FrameReader<ChildStdout>,
    request: RequestId,
    sent: u64,
    seen: u64,
    finished: bool,
    live: std::collections::BTreeSet<RequestId>,
    admitted_high: u64,
    awaiting_acquisition: BTreeMap<RequestId, Admission>,
    modes: BTreeMap<RequestId, ExpectedMode>,
    scopes: BTreeMap<u64, IncomingScope>,
    incoming: BTreeMap<RequestId, IncomingLease>,
    settlement: ActorSettlement,
    provider_scope: Option<ProviderScope>,
    recovery: Option<RecoveryClient>,
    inspection: bool,
}

struct RecoveryClient {
    scan: RequestId,
    high: u64,
    scanned: bool,
    scan_started: bool,
    last_release: u64,
    entries: BTreeMap<recovered::Id, recovered::Entry>,
    disposed: std::collections::BTreeSet<recovered::Id>,
    operations: BTreeMap<RequestId, RecoveryOperation>,
    release: Option<(u64, std::collections::BTreeSet<recovered::Id>)>,
    released: bool,
}
struct RecoveryOperation {
    entry: recovered::Id,
    selection: Option<SelectionReceipt>,
    name: Option<String>,
    directory: Option<DirectoryId>,
    destination: Option<Destination>,
    begun: bool,
    abandoning: bool,
    cleanup: Option<(u64, bool)>,
    last_cleanup: u64,
}
impl RecoveryClient {
    fn new(scan: RequestId) -> Self {
        Self {
            scan,
            high: scan.serial,
            scanned: false,
            scan_started: false,
            last_release: 0,
            entries: BTreeMap::new(),
            disposed: Default::default(),
            operations: BTreeMap::new(),
            release: None,
            released: false,
        }
    }
    fn fresh(&mut self, request: RequestId, entry: recovered::Id) -> Result<(), String> {
        if !self.scanned
            || self.release.is_some()
            || self.released
            || request.owner != self.scan.owner
            || request.serial <= self.high
            || entry.scan != self.scan
            || !self.entries.contains_key(&entry)
            || self.disposed.contains(&entry)
            || self
                .operations
                .values()
                .any(|operation| operation.entry == entry)
        {
            return Err("The recovery operation has no fresh exact available row.".into());
        }
        self.high = request.serial;
        Ok(())
    }
    fn op(&self, request: RequestId, entry: recovered::Id) -> Option<&RecoveryOperation> {
        self.operations.get(&request).filter(|op| op.entry == entry)
    }
    fn op_mut(
        &mut self,
        request: RequestId,
        entry: recovered::Id,
    ) -> Option<&mut RecoveryOperation> {
        self.operations
            .get_mut(&request)
            .filter(|op| op.entry == entry)
    }
    fn new_operation(
        entry: recovered::Id,
        selection: Option<SelectionReceipt>,
        name: Option<String>,
        begun: bool,
    ) -> RecoveryOperation {
        RecoveryOperation {
            entry,
            selection,
            name,
            directory: None,
            destination: None,
            begun,
            abandoning: false,
            cleanup: None,
            last_cleanup: 0,
        }
    }
    fn command(&mut self, request: RequestId, action: &RecoveryAction) -> Result<(), String> {
        match action {
            RecoveryAction::Scan if request == self.scan && !self.scan_started => {
                self.scan_started = true;
            }
            RecoveryAction::PrepareSave {
                entry,
                directory,
                descriptor,
                name,
            } => {
                if directory.kind() != SelectionKind::Directory
                    || *descriptor < 0
                    || !seeddesk_app_services::obex_protocol::valid_received_name(name)
                {
                    return Err(
                        "The recovered Save has no exact selected folder or filename.".into(),
                    );
                }
                self.fresh(request, *entry)?;
                if !matches!(self.entries[entry].data, recovered::Data::Closed(_)) {
                    return Err("This recovered row has no proved stream closure.".into());
                }
                self.operations.insert(
                    request,
                    Self::new_operation(*entry, Some(directory.clone()), Some(name.clone()), false),
                );
            }
            RecoveryAction::AbandonSave { entry } => {
                let operation = self
                    .op_mut(request, *entry)
                    .ok_or("No exact recovered Save preparation.")?;
                if operation.begun {
                    return Err(
                        "The recovered Save already started; stop its publication instead.".into(),
                    );
                }
                operation.abandoning = true;
            }
            RecoveryAction::Publish { entry, destination } => {
                if self.entries.get(&entry.id) != Some(entry.as_ref()) {
                    return Err("The recovered row changed before Save.".into());
                }
                let operation = self
                    .op_mut(request, entry.id)
                    .ok_or("The recovered Save was not prepared.")?;
                if operation.begun
                    || operation.abandoning
                    || operation.destination.as_ref() != Some(destination)
                {
                    return Err(
                        "The recovered Save does not match its exact prepared destination.".into(),
                    );
                }
                operation.begun = true;
            }
            RecoveryAction::CancelPublication { entry } => {
                if !self.op(request, *entry).is_some_and(|op| op.begun) {
                    return Err("No exact recovered publication to stop.".into());
                }
            }
            RecoveryAction::Cleanup {
                entry,
                attempt,
                retain,
            } => {
                if *attempt == 0
                    || self.entries.get(&entry.id) != Some(entry.as_ref())
                    || !matches!(entry.data, recovered::Data::Closed(_))
                {
                    return Err("The recovered cleanup changed its exact row or attempt.".into());
                }
                if !self.operations.contains_key(&request) {
                    self.fresh(request, entry.id)?;
                    self.operations
                        .insert(request, Self::new_operation(entry.id, None, None, true));
                }
                let operation = self
                    .op_mut(request, entry.id)
                    .filter(|op| op.begun)
                    .ok_or("The cleanup has no exact recovery operation.")?;
                if operation.cleanup.is_some() || *attempt <= operation.last_cleanup {
                    return Err("The recovery cleanup still has an unanswered attempt.".into());
                }
                operation.last_cleanup = *attempt;
                operation.cleanup = Some((*attempt, *retain));
            }
            RecoveryAction::Release { attempt } => {
                if request != self.scan
                    || *attempt <= self.last_release
                    || !self.scanned
                    || !self.operations.is_empty()
                    || self.released
                    || self.release.is_some()
                {
                    return Err(
                        "The recovery scan still owns unfinished work or an unanswered release."
                            .into(),
                    );
                }
                self.last_release = *attempt;
                self.release = Some((*attempt, Default::default()));
            }
            _ => return Err("The recovery command belongs to another actor phase.".into()),
        }
        Ok(())
    }
    fn event(&mut self, request: RequestId, detail: &RecoveryDetail) -> Result<(), String> {
        match detail {
            RecoveryDetail::Entry(entry) => {
                if request != self.scan
                    || self.scanned
                    || !valid_recovery_entry(self.scan, self.entries.len() as u64 + 1, entry, false)
                {
                    return Err(
                        "The recovery inventory reused an identity or claimed unsupported closure."
                            .into(),
                    );
                }
                self.entries.insert(entry.id, entry.as_ref().clone());
            }
            RecoveryDetail::Notice(_) if request == self.scan && !self.scanned => {}
            RecoveryDetail::Scanned(result) => {
                if request != self.scan
                    || self.scanned
                    || (result.is_err() && !self.entries.is_empty())
                {
                    return Err(
                        "The recovery scan ended out of order or lost partial inventory.".into(),
                    );
                }
                self.scanned = true;
            }
            RecoveryDetail::DirectoryAcquired { entry, directory } => {
                let operation = self
                    .op_mut(request, *entry)
                    .ok_or("The directory acquisition has no exact recovered Save.")?;
                if operation.directory.is_some()
                    || !operation.selection.as_ref().is_some_and(|selection| {
                        directory_ack_matches(request, selection, directory)
                    })
                {
                    return Err("The recovered Save acquired another selected directory.".into());
                }
                operation.directory = Some(directory.clone());
            }
            RecoveryDetail::Prepared { entry, destination } => {
                let operation = self
                    .op_mut(request, *entry)
                    .ok_or("The recovered Save preparation has no exact operation.")?;
                if operation.destination.is_some()
                    || operation.directory.as_ref() != Some(&destination.directory)
                    || operation.name.as_ref() != Some(&destination.name)
                {
                    return Err("The recovered Save prepared another destination.".into());
                }
                operation.destination = Some(destination.clone());
            }
            RecoveryDetail::SavePreparationFailed { entry, .. } => {
                if !self.op(request, *entry).is_some_and(|op| !op.begun) {
                    return Err(
                        "The preparation failure has no exact pending recovered Save.".into(),
                    );
                }
            }
            RecoveryDetail::SaveAbandoned { entry, result } => {
                if !self
                    .op(request, *entry)
                    .is_some_and(|op| op.abandoning && !op.begun)
                {
                    return Err(
                        "The recovered Save abandonment is stale or already published.".into(),
                    );
                }
                if result.is_ok() {
                    self.operations.remove(&request);
                }
            }
            RecoveryDetail::Publication { entry, result } => {
                if !self.op(request, *entry).is_some_and(|op| op.begun) {
                    return Err(
                        "The recovery publication has no exact dispatched operation.".into(),
                    );
                }
                if let NativePublication::Published { bytes } = result {
                    if !matches!(&self.entries[entry].data, recovered::Data::Closed(data) if data.stage.bytes == *bytes)
                    {
                        return Err(
                            "The recovery publication changed the actual held byte count.".into(),
                        );
                    }
                }
            }
            RecoveryDetail::Cleanup {
                entry,
                attempt,
                retained,
                result,
            } => {
                let operation = self
                    .op_mut(request, *entry)
                    .filter(|op| op.cleanup == Some((*attempt, *retained)))
                    .ok_or("The recovery cleanup receipt has no exact attempt.")?;
                operation.cleanup = None;
                if result.is_ok() {
                    if !retained {
                        self.disposed.insert(*entry);
                    }
                    self.operations.remove(&request);
                }
            }
            RecoveryDetail::ReleaseRetained { attempt, entry } => {
                let (expected, rows) = self
                    .release
                    .as_mut()
                    .ok_or("No recovery release is pending.")?;
                if request != self.scan
                    || expected != attempt
                    || !self.entries.contains_key(entry)
                    || self.disposed.contains(entry)
                    || !rows.insert(*entry)
                {
                    return Err("The recovery release changed or repeated a retained row.".into());
                }
            }
            RecoveryDetail::Released { attempt, result } => {
                let (expected, rows) = self
                    .release
                    .as_ref()
                    .ok_or("No recovery release is pending.")?;
                if request != self.scan || expected != attempt {
                    return Err("The recovery release receipt belongs to another attempt.".into());
                }
                if result.is_ok() {
                    let remaining: std::collections::BTreeSet<_> = self
                        .entries
                        .keys()
                        .filter(|id| !self.disposed.contains(id))
                        .copied()
                        .collect();
                    if rows != &remaining || !self.operations.is_empty() {
                        return Err(
                            "The recovery release omitted actual retained rows or unfinished work."
                                .into(),
                        );
                    }
                    self.released = true;
                }
                self.release = None;
            }
            _ => return Err("The recovery update belongs to another actor phase.".into()),
        }
        Ok(())
    }
}

/// A constructor error may already own a running helper. Retain this together
/// with all selected Files until explicit reap; formatting it loses no guard,
/// but replacing it with only its text would lose retry/control authority.
pub(super) struct SpawnFailure {
    reason: String,
    client: Option<Box<Client>>,
    child: Option<OwnedChild>,
}

impl SpawnFailure {
    fn before_spawn(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            client: None,
            child: None,
        }
    }

    fn after_spawn(reason: impl Into<String>, child: OwnedChild) -> Self {
        Self {
            reason: reason.into(),
            client: None,
            child: Some(child),
        }
    }

    fn with_client(reason: impl Into<String>, client: Client) -> Self {
        Self {
            reason: reason.into(),
            client: Some(Box::new(client)),
            child: None,
        }
    }

    pub(super) fn reason(&self) -> &str {
        &self.reason
    }

    pub(super) fn owns_child(&self) -> bool {
        self.child.is_some()
            || self
                .client
                .as_ref()
                .is_some_and(|client| client.child.is_some())
    }

    /// Proves exact helper reap only, not alias/provider cleanup or a native
    /// transfer outcome. An error preserves every remaining guard for retry.
    pub(super) fn terminate_and_reap(&mut self) -> Result<(), String> {
        if let Some(client) = self.client.as_mut() {
            client.terminate_after_ipc_failure()?;
            self.client.take();
        }
        if let Some(child) = self.child.as_mut() {
            child
                .terminate_and_wait()
                .map_err(|error| error.to_string())?;
            self.child.take();
        }
        Ok(())
    }
}

impl std::fmt::Debug for SpawnFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SpawnFailure")
            .field("reason", &self.reason)
            .field("owns_child", &self.owns_child())
            .finish()
    }
}

impl std::fmt::Display for SpawnFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for SpawnFailure {}

impl Client {
    /// Resolve the running installed executable before spawning; PATH, caller-supplied executables,
    /// and bus destinations are never accepted.
    /// Process creation admits an attempt only and grants no transfer authority; native startup and
    /// provider file opens can still refuse.
    pub(super) fn spawn(
        request: RequestId,
        device: DeviceId,
        binding: ServiceBinding,
        source: Admission,
    ) -> Result<Self, SpawnFailure> {
        if !request.valid() || !valid_send_binding(&device, &binding) {
            return Err(SpawnFailure::before_spawn(
                "The outgoing file request is no longer valid.",
            ));
        }
        Self::launch(
            request,
            Action::Start {
                device,
                binding,
                source,
            },
        )
    }

    pub(super) fn spawn_receive(
        request: RequestId,
        directory: SelectionReceipt,
        descriptor: i32,
        bluez: ProviderId,
        binding: ServiceBinding,
        incoming_owner: u64,
    ) -> Result<Self, SpawnFailure> {
        if !request.valid()
            || !valid_binding(&bluez, &binding)
            || incoming_owner == 0
            || incoming_owner == request.owner
            || directory.kind() != SelectionKind::Directory
            || descriptor < 0
        {
            return Err(SpawnFailure::before_spawn(
                "The incoming file request has no exact source authority.",
            ));
        }
        Self::launch(
            request,
            Action::Receive(ReceiveAction::Prepare {
                directory,
                descriptor,
                bluez,
                binding,
                incoming_owner,
            }),
        )
    }

    pub(super) fn spawn_recovery(scan: RequestId) -> Result<Self, SpawnFailure> {
        if !scan.valid() {
            return Err(SpawnFailure::before_spawn(
                "The recovery scan has no valid identity.",
            ));
        }
        Self::launch(scan, Action::Recovery(RecoveryAction::Scan))
    }
    fn launch(request: RequestId, action: Action) -> Result<Self, SpawnFailure> {
        let mut awaiting_acquisition = BTreeMap::new();
        let mut modes = BTreeMap::new();
        match &action {
            Action::Start { source, .. } | Action::InspectSource { source } => {
                awaiting_acquisition.insert(request, source.clone());
            }
            Action::Receive(ReceiveAction::Prepare {
                directory,
                bluez,
                incoming_owner,
                ..
            }) => {
                modes.insert(
                    request,
                    ExpectedMode {
                        selection: directory.clone(),
                        bluez: bluez.clone(),
                        incoming_owner: *incoming_owner,
                        acquired: false,
                    },
                );
            }
            Action::Recovery(RecoveryAction::Scan) => {}
            _ => {
                return Err(SpawnFailure::before_spawn(
                    "The helper cannot start without an admitted operation.",
                ))
            }
        }
        // Use /proc/self/exe so upgrades or unlinks cannot spawn a newer binary with a mismatched
        // wire protocol.
        let mut specification = CommandSpec::new("/proc/self/exe")
            .map_err(|e| SpawnFailure::before_spawn(e.to_string()))?;
        specification
            .arg(ARGUMENT)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = OwnedChild::spawn(specification).map_err(|e| {
            SpawnFailure::before_spawn(format!("The file helper could not be started: {e}"))
        })?;
        let input = child.take_stdin();
        let output = child.take_stdout();
        let (Some(input), Some(output)) = (input, output) else {
            return Err(SpawnFailure::after_spawn(
                "The file helper has no metadata pipes.",
                child,
            ));
        };
        // Construct the owner before any fallible work, so even failed startup
        // requests exact owned-child cleanup if startup cannot be completed.
        let recovery = matches!(action, Action::Recovery(RecoveryAction::Scan))
            .then(|| RecoveryClient::new(request));
        let mut client = Self {
            child: Some(child),
            input: Some(input),
            output: FrameReader::new(output),
            request,
            sent: 0,
            seen: 0,
            finished: false,
            live: std::collections::BTreeSet::from([request]),
            admitted_high: request.serial,
            awaiting_acquisition,
            modes,
            scopes: BTreeMap::new(),
            incoming: Default::default(),
            settlement: ActorSettlement::default(),
            provider_scope: None,
            recovery,
            inspection: matches!(action, Action::InspectSource { .. }),
        };
        let init = nonblocking(client.input.as_ref().expect("helper input"))
            .and_then(|()| nonblocking(&client.output.input))
            .and_then(|()| client.send(action));
        match init {
            Ok(()) => Ok(client),
            Err(error) => Err(SpawnFailure::with_client(error, client)),
        }
    }

    pub(super) fn send(&mut self, action: Action) -> Result<(), String> {
        self.send_for(self.request, action)
    }

    pub(super) fn inspect_source(
        request: RequestId,
        source: Admission,
    ) -> Result<Self, SpawnFailure> {
        if !request.valid() {
            return Err(SpawnFailure::before_spawn(
                "The file check has no valid identity.",
            ));
        }
        Self::launch(request, Action::InspectSource { source })
    }

    /// Enqueue is dispatch only. Admitted is the receipt that the helper has
    /// actually opened and pinned this source. Keep one Client on the actor.
    pub(super) fn enqueue(
        &mut self,
        request: RequestId,
        device: DeviceId,
        binding: ServiceBinding,
        source: Admission,
    ) -> Result<(), String> {
        if self.recovery.is_some() || self.inspection {
            return Err("An exchange source cannot enter a recovery-only helper.".into());
        }
        if !request.valid()
            || request.owner != self.request.owner
            || request.serial <= self.admitted_high
            || !valid_send_binding(&device, &binding)
        {
            return Err(
                "The outgoing file request is stale or belongs to another file helper.".into(),
            );
        }
        self.live.insert(request);
        self.awaiting_acquisition.insert(request, source.clone());
        self.admitted_high = request.serial;
        self.send_for(
            request,
            Action::Start {
                device,
                binding,
                source,
            },
        )?;
        Ok(())
    }

    pub(super) fn prepare_receive(
        &mut self,
        request: RequestId,
        directory: SelectionReceipt,
        descriptor: i32,
        bluez: ProviderId,
        binding: ServiceBinding,
        incoming_owner: u64,
    ) -> Result<(), String> {
        if self.recovery.is_some() || self.inspection {
            return Err("Receive consent cannot enter a recovery-only helper.".into());
        }
        if !request.valid()
            || request.owner != self.request.owner
            || request.serial <= self.admitted_high
            || !valid_binding(&bluez, &binding)
            || descriptor < 0
            || directory.kind() != SelectionKind::Directory
            || incoming_owner == 0
            || incoming_owner == self.request.owner
            || self.scopes.contains_key(&incoming_owner)
            || self
                .modes
                .values()
                .any(|mode| mode.incoming_owner == incoming_owner)
        {
            return Err("The receive preparation has no new exact authority scope.".into());
        }
        self.live.insert(request);
        self.admitted_high = request.serial;
        self.modes.insert(
            request,
            ExpectedMode {
                selection: directory.clone(),
                bluez: bluez.clone(),
                incoming_owner,
                acquired: false,
            },
        );
        self.send_for(
            request,
            Action::Receive(ReceiveAction::Prepare {
                directory,
                descriptor,
                bluez,
                binding,
                incoming_owner,
            }),
        )
    }

    pub(super) fn send_for(&mut self, request: RequestId, action: Action) -> Result<(), String> {
        if self.sent > 0
            && (matches!(action, Action::InspectSource { .. })
                || (self.inspection && !matches!(action, Action::Stop { .. } | Action::Detach)))
        {
            return Err("A source inspection cannot start Bluetooth work.".into());
        }
        if self.finished {
            return Err("The file helper has already finished.".into());
        }
        if !request.valid()
            || (request.owner != self.request.owner && !self.incoming.contains_key(&request))
        {
            return Err("The command belongs to a different file helper.".into());
        }
        if let Some(recovery) = self.recovery.as_mut() {
            match &action {
                Action::Recovery(action) => recovery.command(request, action)?,
                Action::Detach => {}
                _ => return Err("An exchange command cannot enter a recovery-only helper.".into()),
            }
        } else if matches!(action, Action::Recovery(_)) {
            return Err("A recovery command cannot enter a live exchange helper.".into());
        }
        match &action {
            Action::Receive(ReceiveAction::Approve { offer, .. }) => {
                self.incoming
                    .get_mut(&request)
                    .ok_or("Unknown incoming authorization.")?
                    .approval(offer)?;
            }
            Action::Receive(ReceiveAction::Keep {
                transfer,
                stage,
                attempt,
            }) => {
                let scope = self
                    .provider_scope
                    .as_ref()
                    .ok_or("The native recovery scope was never acknowledged.")?;
                if scope.provider != transfer.provider || transfer.request != request {
                    return Err("Unrelated Keep request.".into());
                }
                let lease = self
                    .incoming
                    .get_mut(&request)
                    .filter(|lease| lease.offer.transfer == *transfer)
                    .ok_or("Unknown retained incoming data.")?;
                lease.prepare_keep(stage, *attempt)?;
            }
            Action::Receive(ReceiveAction::AdoptKept { attempt, receipt }) => {
                if receipt.transfer.request != request {
                    return Err("Unrelated retained-data adoption.".into());
                }
                self.incoming
                    .get(&request)
                    .ok_or("Unknown retained incoming data.")?
                    .adoption(*attempt, receipt)?;
            }
            Action::Receive(ReceiveAction::ReleaseRejected { offer }) => {
                self.incoming
                    .get(&request)
                    .ok_or("Unknown rejected incoming offer.")?
                    .release_rejected(offer)?;
            }
            _ => {}
        }
        let serial = self
            .sent
            .checked_add(1)
            .ok_or("The helper command sequence ended.")?;
        let bytes = encode_frame(&Command {
            version: VERSION,
            request,
            serial,
            action,
        })?;
        let input = self
            .input
            .as_mut()
            .ok_or("The helper is no longer being observed.")?;
        if let Err(error) = write_bounded(input, &bytes) {
            // A partially written command can never be retried on this pipe.
            self.input.take();
            return Err(error);
        }
        self.sent = serial;
        Ok(())
    }

    pub(super) fn event(&mut self, timeout: Duration) -> Result<Option<Event>, String> {
        let event: Event = match self.output.read(timeout)? {
            Frame::Pending => return Ok(None),
            Frame::Ended => return Err("The file helper ended without final accounting.".into()),
            Frame::Item(event) => event,
        };
        if event.version != VERSION || Some(event.serial) != self.seen.checked_add(1) {
            return Err("The helper update is unrelated or out of order.".into());
        }
        if let Detail::Receive(ReceiveDetail::Offer(offer)) = &event.detail {
            let scope = self
                .scopes
                .get_mut(&event.request.owner)
                .ok_or("The incoming owner scope was never acknowledged.")?;
            if self.incoming.contains_key(&event.request) {
                return Err("The incoming request identity was reused.".into());
            }
            scope.admit(event.request, offer)?;
            self.incoming
                .insert(event.request, IncomingLease::new(offer.clone()));
            self.live.insert(event.request);
        }
        let recovery_event = if let Some(recovery) = self.recovery.as_ref() {
            if !matches!(
                &event.detail,
                Detail::Recovery(_) | Detail::ActorFinished | Detail::ActorCleanupPending(_)
            ) {
                return Err("The recovery-only helper claimed exchange/provider authority.".into());
            }
            matches!(&event.detail, Detail::Recovery(_))
                && (event.request == recovery.scan
                    || recovery.operations.contains_key(&event.request))
        } else {
            if matches!(&event.detail, Detail::Recovery(_)) {
                return Err("A recovery update entered an exchange helper.".into());
            }
            false
        };
        let actor_event = matches!(
            event.detail,
            Detail::ActorFinished
                | Detail::ActorCleanupPending(_)
                | Detail::ProviderSettled(_)
                | Detail::ProviderScope(_)
        );
        if (event.request.owner != self.request.owner
            && !self.incoming.contains_key(&event.request))
            || (actor_event && event.request != self.request)
            || (!actor_event && !recovery_event && !self.live.contains(&event.request))
        {
            return Err("The helper update has no exact admitted request.".into());
        }
        self.seen = event.serial;
        if let Detail::Recovery(detail) = &event.detail {
            let recovery = self.recovery.as_mut().ok_or("No exact recovery actor.")?;
            recovery.event(event.request, detail)?;
            if recovery.released {
                self.live.remove(&recovery.scan);
            }
        }
        if let Detail::Admitted { source, .. } = &event.detail {
            if !self
                .awaiting_acquisition
                .get(&event.request)
                .is_some_and(|admission| source_ack_matches(event.request, admission, source))
            {
                return Err(
                    "The selected-file acquisition receipt does not match its exact request."
                        .into(),
                );
            }
            self.awaiting_acquisition.remove(&event.request);
        }
        if matches!(&event.detail, Detail::SourceInspected { .. }) {
            if !self.inspection || !self.awaiting_acquisition.is_empty() {
                return Err("The source check has no exact acquisition acknowledgement.".into());
            }
            self.live.remove(&event.request);
        }
        if let Detail::ProviderScope(scope) = &event.detail {
            if !scope.valid(self.request) || self.provider_scope.is_some() {
                return Err("The helper changed its exact native scope.".into());
            }
            self.settlement.bound(&scope.provider)?;
            self.provider_scope = Some(scope.clone());
        }
        if let Detail::Provider(provider) = &event.detail {
            if self.provider_scope.as_ref().map(|scope| &scope.provider) != Some(provider) {
                return Err("The provider has no exact acknowledged scope.".into());
            }
            self.settlement.bound(provider)?;
        }
        if let Detail::Receive(detail) = &event.detail {
            self.receive_event(event.request, detail)?;
        }
        if let Detail::ProviderSettled(receipt) = &event.detail {
            self.settlement
                .accept(self.request, receipt, !self.live.is_empty())?;
        }
        if matches!(event.detail, Detail::Finished(_)) {
            self.live.remove(&event.request);
        }
        if matches!(event.detail, Detail::ActorFinished)
            && (!self.live.is_empty()
                || self
                    .recovery
                    .as_ref()
                    .map_or(!self.settlement.accepted, |recovery| {
                        !recovery.released || !recovery.operations.is_empty()
                    }))
        {
            return Err("The helper ended before accounting for every admitted request.".into());
        }
        self.finished = matches!(event.detail, Detail::ActorFinished);
        Ok(Some(event))
    }

    fn receive_event(&mut self, request: RequestId, detail: &ReceiveDetail) -> Result<(), String> {
        match detail {
            ReceiveDetail::DirectoryAcquired { directory } => {
                let mode = self
                    .modes
                    .get_mut(&request)
                    .ok_or("Unknown receive directory acquisition.")?;
                if mode.acquired || !directory_ack_matches(request, &mode.selection, directory) {
                    return Err("Stale receive directory acquisition receipt.".into());
                }
                mode.acquired = true;
            }
            ReceiveDetail::Prepared {
                provider,
                bluez,
                directory,
                incoming_owner,
            } => {
                let mode = self
                    .modes
                    .get(&request)
                    .ok_or("Unknown receive preparation.")?;
                if !mode.acquired
                    || !provider.valid()
                    || mode.bluez != *bluez
                    || mode.incoming_owner != *incoming_owner
                    || !directory_ack_matches(request, &mode.selection, directory)
                    || self.scopes.contains_key(incoming_owner)
                {
                    return Err(
                        "The receive preparation changed its exact identity or owner scope.".into(),
                    );
                }
                if self.provider_scope.as_ref().map(|scope| &scope.provider) != Some(provider) {
                    return Err("The receive provider has no acknowledged native scope.".into());
                }
                self.settlement.bound(provider)?;
                self.scopes.insert(
                    *incoming_owner,
                    IncomingScope {
                        consent: request,
                        provider: provider.clone(),
                        bluez: bluez.clone(),
                        high: 0,
                        ready: false,
                    },
                );
            }
            ReceiveDetail::Ready(consent) => {
                let mode = self.modes.get(&request).ok_or("Unknown receive consent.")?;
                let scope = self
                    .scopes
                    .get_mut(&mode.incoming_owner)
                    .ok_or("Receive consent was never prepared.")?;
                if consent.id != request
                    || consent.provider != scope.provider
                    || scope.ready
                    || !directory_ack_matches(request, &mode.selection, &consent.directory)
                {
                    return Err("The receive registration does not match its exact consent.".into());
                }
                scope.ready = true;
            }
            ReceiveDetail::Ended { consent, result } => {
                let mode = self
                    .modes
                    .get(&request)
                    .ok_or("Unknown receive retirement.")?;
                if *consent != request {
                    return Err("The retired receive consent is unrelated.".into());
                }
                if receive_mode_retired(self.scopes.get_mut(&mode.incoming_owner), result) {
                    self.live.remove(&request);
                }
            }
            ReceiveDetail::Offer(_) => {}
            ReceiveDetail::OfferEnded { offer, .. } => {
                self.incoming
                    .get_mut(&request)
                    .ok_or("Unknown incoming authorization.")?
                    .end_callback(offer)?;
            }
            ReceiveDetail::RejectedReleased(offer) => {
                self.incoming
                    .get(&request)
                    .ok_or("Unknown rejected incoming offer.")?
                    .release_rejected(offer)?;
                self.retire_incoming(request);
            }
            ReceiveDetail::AuthorizationFailed { offer, .. } => {
                let lease = self
                    .incoming
                    .get(&request)
                    .ok_or("Unknown incoming authorization.")?;
                if lease.offer != *offer || lease.data.is_some() || lease.observed_data {
                    return Err("The no-grant proof conflicts with observed received data.".into());
                }
            }
            ReceiveDetail::Kept {
                transfer,
                attempt,
                result,
            } => {
                let scope = self
                    .provider_scope
                    .as_ref()
                    .ok_or("No native recovery scope was acknowledged.")?;
                let lease = self
                    .incoming
                    .get_mut(&request)
                    .filter(|lease| lease.offer.transfer == *transfer)
                    .ok_or("Unknown kept incoming data.")?;
                lease.kept(*attempt, result, scope)?;
            }
            ReceiveDetail::KeptAdopted {
                attempt,
                receipt,
                result,
            } => {
                self.incoming
                    .get(&request)
                    .ok_or("Unknown retained incoming data.")?
                    .adoption(*attempt, receipt)?;
                if result.is_ok() {
                    self.retire_incoming(request);
                }
            }
            ReceiveDetail::Progress { transfer, .. }
            | ReceiveDetail::Data { transfer, .. }
            | ReceiveDetail::Failed { transfer, .. }
            | ReceiveDetail::Publication { transfer, .. }
            | ReceiveDetail::Cleanup { transfer, .. } => {
                if transfer.request != request
                    || !self
                        .incoming
                        .get(&request)
                        .is_some_and(|lease| lease.offer.transfer == *transfer)
                {
                    return Err("The received-data update belongs to another authorization.".into());
                }
                let lease = self
                    .incoming
                    .get_mut(&request)
                    .expect("exact incoming transfer");
                match detail {
                    ReceiveDetail::Data { data, .. } => lease.closed_data(request, data)?,
                    ReceiveDetail::Progress { progress, .. } => {
                        lease.observed_data |= progress.transferred != 0
                    }
                    ReceiveDetail::Cleanup {
                        retained: true,
                        result: Ok(()),
                        ..
                    } => lease.retained = true,
                    _ => {}
                }
                if matches!(
                    detail,
                    ReceiveDetail::Cleanup {
                        retained: false,
                        result: Ok(()),
                        ..
                    }
                ) {
                    self.retire_incoming(request);
                }
            }
        }
        Ok(())
    }

    fn retire_incoming(&mut self, request: RequestId) {
        self.incoming.remove(&request);
        self.live.remove(&request);
    }

    /// Reaping follows ActorFinished. The Settings worker retains this guard
    /// while UI observation is detached; dropping it requests native stop.
    pub(super) fn reap(&mut self) -> Result<(), String> {
        if !self.finished {
            return Err("The file helper still owns unfinished work.".into());
        }
        if let Some(child) = self.child.as_mut() {
            let status = child.wait().map_err(|e| e.to_string())?;
            // A failed wait preserves the exact guard for retry/control.
            // A returned status proves this child reaped, even on failure.
            self.child.take();
            if !status.success() {
                return Err("The file helper ended unexpectedly after cleanup.".into());
            }
        }
        Ok(())
    }

    /// IPC loss gives no terminal transfer outcome. This receipt establishes
    /// only exact helper termination/reaping; it is never a Finished event.
    pub(super) fn terminate_after_ipc_failure(&mut self) -> Result<(), String> {
        self.input.take();
        if let Some(child) = self.child.as_mut() {
            child.terminate_and_wait().map_err(|e| e.to_string())?;
            self.child.take();
        }
        Ok(())
    }
}

fn source_ack_matches(request: RequestId, admission: &Admission, source: &SourceId) -> bool {
    request.valid()
        && source.lease == request.serial
        && source.device == admission.selection.device()
        && source.inode == admission.selection.inode()
        && source.display_name == admission.display_name
        && source.size.is_some()
        && admission.selection.kind() == seeddesk_app_services::file_question::SelectionKind::File
}

fn valid_binding(peer: &ProviderId, binding: &ServiceBinding) -> bool {
    peer.valid() && binding.valid() && binding.owner == peer.unique_owner
}

fn valid_send_binding(device: &DeviceId, binding: &ServiceBinding) -> bool {
    device.valid() && valid_binding(&device.bluez, binding)
}

pub(super) fn directory_ack_matches(
    request: RequestId,
    selection: &SelectionReceipt,
    directory: &DirectoryId,
) -> bool {
    request.valid()
        && selection.kind() == SelectionKind::Directory
        && directory.lease == request.serial
        && directory.device == selection.device()
        && directory.inode == selection.inode()
}

fn nonblocking(fd: &impl AsFd) -> Result<(), String> {
    let flags = rustix::fs::fcntl_getfl(fd).map_err(|e| e.to_string())?;
    rustix::fs::fcntl_setfl(fd, flags | rustix::fs::OFlags::NONBLOCK).map_err(|e| e.to_string())
}

fn encode_frame(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let body = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    if body.is_empty() || body.len() > MAX_FRAME {
        return Err("The file helper's metadata exceeded its message limit.".into());
    }
    let mut bytes = Vec::with_capacity(body.len() + 4);
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

fn frame_length(header: [u8; 4]) -> Result<usize, String> {
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err("The file helper received an invalid metadata length.".into());
    }
    Ok(length)
}

enum Frame<T> {
    Pending,
    Ended,
    Item(T),
}

struct FrameReader<R> {
    input: R,
    bytes: Vec<u8>,
    length: Option<usize>,
}

impl<R: Read + AsFd> FrameReader<R> {
    fn new(input: R) -> Self {
        Self {
            input,
            bytes: Vec::new(),
            length: None,
        }
    }

    fn read<T: DeserializeOwned>(&mut self, timeout: Duration) -> Result<Frame<T>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.bytes.len() == 4 && self.length.is_none() {
                self.length = Some(frame_length(
                    self.bytes[..4].try_into().expect("frame header"),
                )?);
            }
            let target = self.length.map_or(4, |length| length + 4);
            if self.bytes.len() == target && self.length.is_some() {
                let value = serde_json::from_slice(&self.bytes[4..]).map_err(|e| e.to_string())?;
                self.bytes.clear();
                self.length = None;
                return Ok(Frame::Item(value));
            }
            let bound = || deadline.checked_duration_since(Instant::now());
            if !wait::ready(&self.input, Interest::Readable, &bound).map_err(|e| e.to_string())? {
                return Ok(Frame::Pending);
            }
            let mut chunk = [0_u8; 4096];
            let limit = chunk.len().min(target - self.bytes.len());
            match self.input.read(&mut chunk[..limit]) {
                Ok(0) if self.bytes.is_empty() => return Ok(Frame::Ended),
                Ok(0) => return Err("The file helper's metadata was cut short.".into()),
                Ok(n) => self.bytes.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Ok(Frame::Pending);
                    }
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    }
}

fn write_bounded(output: &mut (impl Write + AsFd), mut bytes: &[u8]) -> Result<(), String> {
    let deadline = Instant::now() + IO_BUDGET;
    while !bytes.is_empty() {
        let bound = || deadline.checked_duration_since(Instant::now());
        if !wait::ready(&*output, Interest::Writable, &bound).map_err(|e| e.to_string())? {
            return Err("The file helper stopped accepting messages.".into());
        }
        match output.write(bytes) {
            Ok(0) => return Err("The file helper's message pipe ended.".into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Pending {
    Create,
    Session,
    Send,
    Inspect(u64),
    Cancel,
    Remove,
}

enum Work {
    Call(Pending, Message),
    Event(Box<Detail>),
}
impl Work {
    fn event(detail: Detail) -> Self {
        Self::Event(Box::new(detail))
    }
}

struct AdmissionGate {
    provider: ProviderId,
    source: SourceId,
}

struct SendAuthorization {
    provider: ProviderId,
    source: SourceId,
}

impl AdmissionGate {
    fn authorize(&self, provider: &ProviderId, source: &SourceId) -> Option<SendAuthorization> {
        (&self.provider == provider && &self.source == source).then(|| SendAuthorization {
            provider: self.provider.clone(),
            source: self.source.clone(),
        })
    }
}

/// All state transitions are driven by exact fakeable messages. A serial is
/// installed only after the shared channel accepts its exact call, and consumed from the
/// pinned sender. A new well-known owner can never inherit this operation.
struct SendState {
    request: RequestId,
    provider: ProviderId,
    device: DeviceId,
    source: SourceId,
    alias: String,
    adapter_address: String,
    session: Option<String>,
    transfer: Option<TransferId>,
    pending: BTreeMap<u32, Pending>,
    work: VecDeque<Work>,
    progress: Progress,
    revision: u64,
    stopping: bool,
    cancel_sent: bool,
    cancel_acknowledged: bool,
    transfer_removed: bool,
    early: VecDeque<Message>,
    early_bytes: usize,
    outcome: Option<NativeResult>,
    settled: bool,
    uncertain: bool,
    cleanup_failed: bool,
    provider_disconnected: bool,
    control_since: Option<Instant>,
}

impl SendState {
    fn new(
        request: RequestId,
        authorization: SendAuthorization,
        device: DeviceId,
        alias: String,
        adapter_address: String,
    ) -> Self {
        let SendAuthorization { provider, source } = authorization;
        let mut state = Self {
            request,
            provider,
            device,
            source: source.clone(),
            alias,
            adapter_address,
            session: None,
            transfer: None,
            pending: BTreeMap::new(),
            work: VecDeque::new(),
            progress: Progress {
                transferred: 0,
                total: source.size,
            },
            revision: 0,
            stopping: false,
            cancel_sent: false,
            cancel_acknowledged: false,
            transfer_removed: false,
            early: VecDeque::new(),
            early_bytes: 0,
            outcome: None,
            settled: false,
            uncertain: false,
            cleanup_failed: false,
            provider_disconnected: false,
            control_since: None,
        };
        state.call(
            Pending::Create,
            ROOT,
            CLIENT,
            "CreateSession",
            vec![
                Value::Str(state.device.address.clone()),
                Value::options([
                    ("Target".into(), Value::Str("opp".into())),
                    ("Source".into(), Value::Str(state.adapter_address.clone())),
                ]),
            ],
        );
        state
    }

    fn call(&mut self, kind: Pending, path: &str, interface: &str, member: &str, body: Vec<Value>) {
        self.work.push_back(Work::Call(
            kind,
            Message::call(&self.provider.unique_owner, path, interface, member, body),
        ));
    }

    fn inspect(&mut self) {
        if self.outcome.is_some()
            || self
                .pending
                .values()
                .any(|p| matches!(p, Pending::Inspect(_)))
            || self
                .work
                .iter()
                .any(|w| matches!(w, Work::Call(Pending::Inspect(_), _)))
        {
            return;
        }
        if let Some(transfer) = &self.transfer {
            let path = transfer.transfer_path.clone();
            self.call(
                Pending::Inspect(self.revision),
                &path,
                PROPERTIES,
                "GetAll",
                vec![Value::Str(TRANSFER.into())],
            );
        }
    }

    fn stop(&mut self, transfer: Option<&TransferId>) {
        let exact = match transfer {
            Some(identity) => self.transfer.as_ref() == Some(identity),
            // Observer already scoped this to the exact request. Do not lose
            // StopStarting merely because Bound is still in the output pipe.
            None => true,
        };
        if !exact || self.outcome.is_some() || self.stopping {
            return;
        }
        self.stopping = true;
        self.control_since.get_or_insert_with(Instant::now);
        self.work.push_back(Work::event(Detail::StopRequested));
        if self.session.is_none() && !self.pending.values().any(|p| *p == Pending::Create) {
            self.result(NativeResult::Cancelled { transferred: 0 });
            return;
        }
        self.cancel();
    }

    /// Reconcile only the serials the shared transport proved wholly unsent.
    /// None is a partial frame: the runner must end that stream immediately.
    fn revoked_output(&mut self, discarded: Option<Vec<u32>>) -> bool {
        let Some(serials) = discarded else {
            self.uncertain = true;
            self.provider_disconnected = true;
            self.fail("Sending stopped while a provider call was partly written. Native cleanup must be confirmed.");
            return true;
        };
        for serial in serials {
            // Replies to these serials cannot authorize a late Bound; the
            // corresponding complete request was never delivered.
            self.pending.remove(&serial);
        }
        if self.stopping
            && self.outcome.is_none()
            && self.transfer.is_none()
            && !self
                .pending
                .values()
                .any(|kind| matches!(kind, Pending::Create | Pending::Session | Pending::Send))
        {
            self.result(NativeResult::Cancelled { transferred: 0 });
        }
        false
    }

    fn cancel(&mut self) {
        if !self.stopping || self.cancel_sent || self.outcome.is_some() {
            return;
        }
        if let Some(transfer) = &self.transfer {
            let path = transfer.transfer_path.clone();
            self.cancel_sent = true;
            self.call(Pending::Cancel, &path, TRANSFER, "Cancel", vec![]);
        }
    }

    fn result(&mut self, outcome: NativeResult) {
        if self.outcome.is_none() {
            self.control_since.get_or_insert_with(Instant::now);
            self.outcome = Some(outcome.clone());
            // Queued calls have not reached the provider yet. An outcome
            // prevents any new start/send/read/cancel from being dispatched;
            // calls already sent remain in pending until accounted for.
            self.work
                .retain(|work| matches!(work, Work::Event(_) | Work::Call(Pending::Remove, _)));
            self.work.push_back(Work::event(Detail::Settling(outcome)));
        }
        self.cleanup();
    }

    fn fail(&mut self, detail: impl Into<String>) {
        self.result(NativeResult::Failed {
            transferred: self.progress.transferred,
            reason: Failure::Provider(detail.into()),
        });
    }

    /// The runner supplies elapsed-time evidence; tests can drive this exact
    /// fallback without a clock, process, bus or transfer. Only owned-provider
    /// termination/reap may release the remaining native resource ledger.
    fn control_timeout(&mut self) {
        if self.settled || self.control_since.is_none() || self.uncertain {
            return;
        }
        self.uncertain = true;
        self.fail("The Bluetooth service did not settle Stop or session cleanup in time. The device may have partial data.");
        self.work.retain(|work| matches!(work, Work::Event(_)));
        self.work.push_back(Work::event(Detail::CleanupPending(
            "The owned Bluetooth provider must be stopped and reaped before file cleanup.".into(),
        )));
    }

    fn cleanup(&mut self) {
        if self.outcome.is_none() || self.settled || self.uncertain || self.cleanup_failed {
            return;
        }
        // CreateSession/SendFile may still create resources. Wait for their
        // exact reply even when Stop or owner replacement arrived first.
        if self.pending.values().any(|p| {
            matches!(
                p,
                Pending::Create | Pending::Session | Pending::Send | Pending::Remove
            )
        }) || self.work.iter().any(|w| {
            matches!(
                w,
                Work::Call(
                    Pending::Create | Pending::Session | Pending::Send | Pending::Remove,
                    _
                )
            )
        }) {
            return;
        }
        if let Some(session) = self.session.clone() {
            self.call(
                Pending::Remove,
                ROOT,
                CLIENT,
                "RemoveSession",
                vec![Value::ObjectPath(session)],
            );
        } else {
            self.settled = true;
        }
    }

    fn owner_replaced(&mut self) {
        self.result(NativeResult::Failed {
            transferred: self.progress.transferred,
            reason: Failure::ProviderLost,
        });
    }

    fn process_ended(&mut self) {
        // The original pinned process has exited. Its source handles and
        // unfinished starts cannot survive as work of a replacement daemon.
        self.pending.clear();
        self.work.retain(|w| matches!(w, Work::Event(_)));
        self.session = None;
        self.uncertain = false;
        self.settled = true;
        self.owner_replaced();
    }

    fn observe(&mut self, message: Message) {
        if unique_owner_gone(&message, &self.provider.unique_owner) {
            // Losing a bus name alone cannot prove that native transfer FDs
            // were released by a still-running process.
            self.provider_disconnected = true;
            self.uncertain = true;
            self.owner_replaced();
            return;
        }
        if name_replaced(&message, SERVICE, &self.provider.unique_owner) {
            self.owner_replaced();
            return;
        }
        if message.sender.as_deref() != Some(self.provider.unique_owner.as_str()) {
            return;
        }
        if matches!(
            message.kind,
            MESSAGE_TYPE_METHOD_RETURN | MESSAGE_TYPE_ERROR
        ) {
            let Some(serial) = message.reply_serial else {
                return;
            };
            let Some(pending) = self.pending.remove(&serial) else {
                return;
            };
            if message.kind == MESSAGE_TYPE_ERROR {
                let detail = remote_error(&message);
                if pending == Pending::Remove {
                    self.cleanup_pending(detail, true);
                    return;
                }
                if pending == Pending::Cancel {
                    // A refused Cancel is not cancellation. Remove the exact
                    // owned session; its control deadline supplies forced reap
                    // if even that request fails to settle.
                    self.fail(detail);
                    return;
                }
                if matches!(pending, Pending::Inspect(_))
                    && self.transfer_removed
                    && self.cancel_sent
                {
                    return;
                }
                self.fail(detail);
                return;
            }
            self.reply(pending, &message.body);
            self.cleanup();
            return;
        }
        if message.kind != MESSAGE_TYPE_SIGNAL {
            return;
        }
        if self.outcome.is_some() {
            return;
        }
        if self.transfer.is_none() {
            // Keep initial completion/removal, even if it beats SendFile's
            // reply. Never silently drop a signal on a buffer overflow.
            if self.pending.values().any(|p| *p == Pending::Send) {
                let bytes = message.encode(message.serial).len();
                if self.early.len() == 64 || bytes > MAX_FRAME.saturating_sub(self.early_bytes) {
                    self.fail("The Bluetooth service sent too many updates before identifying the transfer.");
                } else {
                    self.early_bytes += bytes;
                    self.early.push_back(message);
                }
            }
            return;
        }
        let transfer = self.transfer.as_ref().expect("bound transfer");
        if message.addressed() == ("org.freedesktop.DBus.ObjectManager", "InterfacesRemoved") {
            if matches!(message.body.as_slice(), [Value::ObjectPath(path), Value::Array { element, items }]
                if path == &transfer.transfer_path && element == "s" && items.iter().any(|i| matches!(i, Value::Str(s) if s == TRANSFER)))
            {
                self.transfer_removed = true;
                if self.stopping && self.cancel_acknowledged && self.outcome.is_none() {
                    self.result(NativeResult::Cancelled {
                        transferred: self.progress.transferred,
                    });
                } else if self.outcome.is_none() && !self.cancel_sent {
                    self.fail("The Bluetooth transfer disappeared without a terminal result.");
                }
            }
            return;
        }
        if message.addressed() != (PROPERTIES, "PropertiesChanged") {
            return;
        }
        if message.path.as_deref() != Some(transfer.transfer_path.as_str()) {
            return;
        }
        let [Value::Str(interface), changed, Value::Array { element, items }] =
            message.body.as_slice()
        else {
            return;
        };
        if interface != TRANSFER || element != "s" {
            return;
        }
        if !valid_properties(changed) || !items.iter().all(|v| matches!(v, Value::Str(_))) {
            self.fail("The Bluetooth service returned invalid transfer properties.");
            return;
        }
        self.revision = self.revision.saturating_add(1);
        if items.iter().any(|item| {
            item.as_str().is_some_and(|name| {
                matches!(name, "Session" | "Name" | "Filename" | "Size" | "Status")
            })
        }) {
            self.inspect();
            return;
        }
        let identity_changed = [
            ("Session", transfer.session_path.as_str()),
            ("Name", self.source.display_name.as_str()),
            ("Filename", self.alias.as_str()),
        ]
        .iter()
        .any(|&(key, expected)| {
            changed.entry(key).is_some() && property_string(changed, key) != Some(expected)
        });
        if identity_changed {
            self.fail("The outgoing transfer's identity changed.");
            return;
        }
        if changed.entry("Size").is_some() && property_number(changed, "Size") != self.source.size {
            self.fail("The outgoing file's size changed.");
            return;
        }
        if let Some(bytes) = property_number(changed, "Transferred") {
            if bytes < self.progress.transferred
                || self.source.size.is_some_and(|size| bytes > size)
            {
                self.fail("The Bluetooth service reported inconsistent progress.");
                return;
            }
            self.progress.transferred = bytes;
            self.work.push_back(Work::event(Detail::Progress {
                transfer: transfer.clone(),
                progress: self.progress,
            }));
        } else if changed.entry("Transferred").is_some() {
            self.fail("The Bluetooth service returned invalid progress.");
            return;
        }
        // BlueZ removes terminal transfer objects immediately; consume the signal instead of
        // calling GetAll.
        if let Some(status) = property_string(changed, "Status") {
            self.status(status);
        } else if changed.entry("Status").is_some() {
            self.fail("The Bluetooth service returned an invalid transfer state.");
        }
    }

    fn reply(&mut self, pending: Pending, body: &[Value]) {
        match pending {
            Pending::Create => {
                let [Value::ObjectPath(path)] = body else {
                    self.cleanup_pending(
                        "The Bluetooth service did not identify the session it created.",
                        false,
                    );
                    self.fail("The Bluetooth session could not be identified.");
                    return;
                };
                if !session_path(path) {
                    self.cleanup_pending(
                        "The Bluetooth service returned an unexpected session location.",
                        false,
                    );
                    self.fail("The Bluetooth session could not be identified.");
                    return;
                }
                self.session = Some(path.clone());
                if self.outcome.is_some() {
                    return;
                }
                if self.stopping {
                    self.result(NativeResult::Cancelled { transferred: 0 });
                    return;
                }
                self.call(
                    Pending::Session,
                    path,
                    PROPERTIES,
                    "GetAll",
                    vec![Value::Str(SESSION.into())],
                );
            }
            Pending::Session => {
                if self.outcome.is_some() {
                    return;
                }
                if self.stopping {
                    self.result(NativeResult::Cancelled { transferred: 0 });
                    return;
                }
                let [properties] = body else {
                    self.fail("The Bluetooth session could not be checked.");
                    return;
                };
                if !session_matches(properties, &self.device.address, &self.adapter_address) {
                    self.fail("The Bluetooth session belongs to a different device or adapter.");
                    return;
                }
                let session = self.session.clone().expect("created session");
                self.call(
                    Pending::Send,
                    &session,
                    PUSH,
                    "SendFile",
                    vec![Value::Str(self.alias.clone())],
                );
            }
            Pending::Send => {
                let [Value::ObjectPath(path), properties] = body else {
                    self.fail("The Bluetooth service did not identify the outgoing transfer.");
                    return;
                };
                let identity = TransferId {
                    request: self.request,
                    provider: self.provider.clone(),
                    device: self.device.clone(),
                    session_path: self.session.clone().expect("created session"),
                    transfer_path: path.clone(),
                    incarnation: self.request.serial,
                };
                if !identity.valid()
                    || !transfer_matches(properties, &identity, &self.source, &self.alias)
                {
                    self.fail("The Bluetooth service returned a transfer for a different file or session.");
                    return;
                }
                self.transfer = Some(identity.clone());
                if self.outcome.is_none() {
                    self.work.push_back(Work::event(Detail::Bound(identity)));
                    self.properties(properties);
                    while let Some(early) = self.early.pop_front() {
                        self.observe(early);
                    }
                } else {
                    self.early.clear();
                }
                self.early_bytes = 0;
                if self.outcome.is_none() {
                    self.cancel();
                    self.inspect();
                }
            }
            Pending::Inspect(revision) => {
                if self.outcome.is_some() {
                    return;
                }
                if revision != self.revision {
                    self.inspect();
                    return;
                }
                let [properties] = body else {
                    self.fail("The outgoing transfer could not be checked.");
                    return;
                };
                self.properties(properties);
            }
            Pending::Cancel => {
                if !body.is_empty() {
                    self.fail("The Bluetooth stop reply was invalid.");
                    return;
                }
                if let Some(identity) = &self.transfer {
                    self.work
                        .push_back(Work::event(Detail::CancelAcknowledged(identity.clone())));
                }
                self.cancel_acknowledged = true;
                // The ACK never settles a transfer or permits source cleanup.
                if self.transfer_removed && self.outcome.is_none() {
                    self.result(NativeResult::Cancelled {
                        transferred: self.progress.transferred,
                    });
                }
            }
            Pending::Remove => {
                if !body.is_empty() {
                    self.cleanup_pending("The Bluetooth session removal reply was invalid.", true);
                    return;
                }
                // RemoveSession aborts and unregisters this owned client
                // session. Outstanding read-only queries/Cancel replies no
                // longer own work; end this connection before source cleanup.
                self.session = None;
                self.pending.clear();
                self.work.retain(|w| matches!(w, Work::Event(_)));
                self.settled = true;
            }
        }
    }

    fn properties(&mut self, properties: &Value) {
        let identity = self.transfer.clone().expect("bound transfer");
        if !transfer_matches(properties, &identity, &self.source, &self.alias) {
            self.fail("The outgoing transfer's file or session identity changed.");
            return;
        }
        // BlueZ omits Transferred while a transfer is queued.
        let bytes = property_number(properties, "Transferred").unwrap_or(self.progress.transferred);
        if bytes < self.progress.transferred || self.source.size.is_some_and(|size| bytes > size) {
            self.result(NativeResult::Failed {
                transferred: self.progress.transferred,
                reason: Failure::InvalidProgress,
            });
            return;
        }
        self.progress.transferred = bytes;
        self.work.push_back(Work::event(Detail::Progress {
            transfer: identity,
            progress: self.progress,
        }));
        if let Some(status) = property_string(properties, "Status") {
            self.status(status);
        } else {
            self.fail("The outgoing transfer has no readable state.");
        }
    }

    fn status(&mut self, status: &str) {
        if self.outcome.is_some() {
            return;
        }
        match status {
            "complete" => self.result(NativeResult::Complete {
                advertised_size: self.source.size.expect("regular source size"),
                observed_transferred: self.progress.transferred,
            }),
            // BlueZ reports "error" (not "cancelled") on abort, even after a Cancel ACK.
            "error" => self.fail(if self.stopping {
                "The Bluetooth transfer ended with an error after Stop was requested."
            } else {
                "The Bluetooth transfer failed."
            }),
            "queued" | "active" | "suspended" => {}
            _ => self.fail("The Bluetooth service returned an unknown transfer state."),
        }
    }

    fn cleanup_pending(&mut self, detail: impl Into<String>, mark_failed: bool) {
        if mark_failed {
            self.cleanup_failed = true;
        }
        self.uncertain = true;
        self.work
            .push_back(Work::event(Detail::CleanupPending(detail.into())));
    }

    fn transport_failed(&mut self, reason: impl Into<String>) {
        self.uncertain = true;
        self.fail(reason);
    }
}

fn valid_properties(value: &Value) -> bool {
    let Value::Array { element, items } = value else {
        return false;
    };
    if element != "{sv}" {
        return false;
    }
    let mut names = std::collections::BTreeSet::new();
    items.iter().all(|entry| match entry {
        Value::DictEntry(key, value) => match (key.as_ref(), value.as_ref()) {
            (Value::Str(name), Value::Variant(_)) => names.insert(name.as_str()),
            _ => false,
        },
        _ => false,
    })
}

fn property_string<'a>(properties: &'a Value, name: &str) -> Option<&'a str> {
    let Value::Variant(value) = properties.entry(name)? else {
        return None;
    };
    match value.as_ref() {
        Value::Str(text) | Value::ObjectPath(text) => Some(text),
        _ => None,
    }
}

fn property_number(properties: &Value, name: &str) -> Option<u64> {
    let Value::Variant(value) = properties.entry(name)? else {
        return None;
    };
    match value.as_ref() {
        Value::U64(number) => Some(*number),
        _ => None,
    }
}

fn session_path(path: &str) -> bool {
    path.strip_prefix("/org/bluez/obex/client/session")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

fn session_matches(properties: &Value, destination: &str, source: &str) -> bool {
    valid_properties(properties)
        && property_string(properties, "Destination")
            .is_some_and(|p| p.eq_ignore_ascii_case(destination))
        && property_string(properties, "Source").is_some_and(|p| p.eq_ignore_ascii_case(source))
        && property_string(properties, "Target")
            .is_some_and(|p| p.eq_ignore_ascii_case("00001105-0000-1000-8000-00805f9b34fb"))
}

fn transfer_matches(
    properties: &Value,
    identity: &TransferId,
    source: &SourceId,
    alias: &str,
) -> bool {
    valid_properties(properties)
        && property_string(properties, "Session") == Some(identity.session_path.as_str())
        && property_string(properties, "Name") == Some(source.display_name.as_str())
        && property_string(properties, "Filename") == Some(alias)
        && property_number(properties, "Size") == source.size
}

fn name_replaced(message: &Message, name: &str, owner: &str) -> bool {
    matches!(
        owned_provider::owner_change(message, name),
        Ok(Some((old, new))) if old == owner && new != owner
    )
}

fn unique_owner_gone(message: &Message, owner: &str) -> bool {
    name_replaced(message, owner, owner)
        && matches!(message.body.last(), Some(Value::Str(new)) if new.is_empty())
}

fn remote_error(message: &Message) -> String {
    let name = message.error_name.as_deref().unwrap_or("unknown error");
    let detail = message
        .body
        .first()
        .and_then(Value::as_str)
        .unwrap_or_default();
    format!("The Bluetooth service refused the operation: {name}: {detail}")
}

// Admission and subscription queries are also multiplexed. Each turn sends
// or consumes one exact message, so waiting on one device never serializes
// the payload work of another device or suppresses Agent dispatch.
#[derive(Clone)]
enum Check {
    Empty,
    BusId,
    Owner,
    Device,
    Adapter,
    Objects { local: String, remote: String },
}

fn spawn_guarded<T: Send + 'static>(
    workers: &RunWorkers,
    name: &str,
    panic_msg: &'static str,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<Receiver<Result<T, String>>, io::Error> {
    workers.spawn(name, move || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
            .unwrap_or_else(|_| Err(panic_msg.into()))
    })
}

fn poll_receiver<T>(
    slot: &mut Option<Receiver<Result<T, String>>>,
    disconnected: &str,
) -> Option<Result<T, String>> {
    let result = match slot.as_ref()?.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => Err(disconnected.into()),
    };
    *slot = None;
    Some(result)
}

fn push_channel_interests<'a>(
    interests: &mut Vec<(std::os::fd::BorrowedFd<'a>, Interest)>,
    channels: impl IntoIterator<Item = &'a Channel>,
) {
    for channel in channels {
        interests.push((channel.as_fd(), Interest::Readable));
        if channel.wants_write() {
            interests.push((channel.as_fd(), Interest::Writable));
        }
    }
}

// Each sealed native job stays owned here before fallible worker spawn.
// A completed thread is still pending native work until its owner accepts the
// job's exact result; an error keeps the job for explicit retry.
struct NativeAttempt<J> {
    job: J,
    reply: Option<Receiver<Result<(), String>>>,
    result: Option<Result<(), String>>,
}
impl<J: Clone + Send + 'static> NativeAttempt<J> {
    fn new(job: J) -> Self {
        Self {
            job,
            reply: None,
            result: None,
        }
    }
    fn start(
        &mut self,
        workers: &RunWorkers,
        name: &str,
        run: fn(&J) -> Result<(), String>,
    ) -> Result<bool, String> {
        if self.reply.is_some() || self.result.is_some() {
            return Ok(false);
        }
        let job = self.job.clone();
        self.reply = Some(
            spawn_guarded(
                workers,
                name,
                "The retained native worker stopped unexpectedly; its exact resources remain owned.",
                move || run(&job),
            )
            .map_err(|error| error.to_string())?,
        );
        Ok(true)
    }
    fn poll(&mut self) -> Option<Result<(), String>> {
        if self.result.is_none() {
            let result = poll_receiver(
                &mut self.reply,
                "The retained native worker ended without a completion receipt.",
            )?;
            self.result = Some(result);
        }
        self.result.clone()
    }
    fn retry(&mut self) {
        if self.reply.is_none() {
            self.result = None;
        }
    }
    fn running(&self) -> bool {
        self.reply.is_some()
    }
}

enum BootstrapPoll {
    Waiting,
    Progressed,
    Ready(Box<(Channel, Preparation)>),
}

#[derive(Default)]
struct ChannelBootstrap {
    connect: Option<ConnectionTask>,
    prep: Option<Preparation>,
}

impl ChannelBootstrap {
    fn is_connecting(&self) -> bool {
        self.connect.as_ref().is_some_and(|task| !task.finished)
    }
    fn channel(&self) -> Option<&Channel> {
        self.prep.as_ref().and_then(|prep| prep.connection.as_ref())
    }
    fn drain_stopped(&mut self) -> bool {
        self.connect.as_mut().is_some_and(|task| {
            task.stop();
            task.poll().is_some()
        })
    }
    fn poll_step(
        &mut self,
        start_route: Option<(&RunWorkers, ConnectRoute)>,
        make_prep: impl FnOnce(Connection) -> Result<Preparation, String>,
    ) -> Result<BootstrapPoll, String> {
        if self.prep.is_none() {
            let Some(task) = self.connect.as_mut() else {
                let Some((workers, route)) = start_route else {
                    return Ok(BootstrapPoll::Waiting);
                };
                self.connect = Some(ConnectionTask::start(workers, route));
                return Ok(BootstrapPoll::Progressed);
            };
            let Some(result) = task.poll() else {
                return Ok(BootstrapPoll::Waiting);
            };
            self.prep = Some(result.and_then(make_prep)?);
            return Ok(BootstrapPoll::Progressed);
        }
        match self
            .prep
            .as_mut()
            .expect("bootstrap prep retained")
            .poll()?
        {
            (progress, None) => Ok(if progress {
                BootstrapPoll::Progressed
            } else {
                BootstrapPoll::Waiting
            }),
            (_, Some(channel)) => Ok(BootstrapPoll::Ready(Box::new((
                channel,
                self.prep.take().expect("bootstrap prep retained"),
            )))),
        }
    }
}

// Both holders carry the immutable scaffold/recovery scope. This boundary
// runs only after finalization, handoff and terminal observation were accepted.
fn release_finalized_owner(
    finalization: &mut Option<NativeAttempt<owned_provider::ProviderFinalization>>,
    provider: &mut Option<owned_provider::OwnedProvider>,
) {
    drop(finalization.take());
    drop(provider.take());
}

// Authentication may wait on an external bus. Only a finite retained worker
// performs it; its result is stored before notification, and Stop retains the
// job until it returns. No caller-supplied bus address enters this seam.
enum ConnectRoute {
    System,
    Owned(owned_provider::OwnedRoute),
}
struct ConnectionTask {
    held: Arc<Mutex<Option<Result<Connection, String>>>>,
    reply: Option<Receiver<()>>,
    stopped: Arc<AtomicBool>,
    finished: bool,
}
impl ConnectionTask {
    fn start(workers: &RunWorkers, route: ConnectRoute) -> Self {
        let held = Arc::new(Mutex::new(None));
        let stopped = Arc::new(AtomicBool::new(false));
        let output = Arc::clone(&held);
        let stop = Arc::clone(&stopped);
        let spawned = workers.spawn("obex-connect", move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if stop.load(Ordering::Acquire) {
                    return Err("Bluetooth admission was stopped.".into());
                }
                let connection = match route {
                    ConnectRoute::System => Connection::connect_with_timeout(
                        std::path::Path::new(seeddesk_app_services::dbus::SYSTEM_BUS_PATH),
                        IO_BUDGET,
                    )
                    .map_err(|error| error.to_string())?,
                    ConnectRoute::Owned(route) => route.connect_worker()?,
                };
                if stop.load(Ordering::Acquire) {
                    return Err("Bluetooth admission was stopped.".into());
                }
                Ok(connection)
            }))
            .unwrap_or_else(|_| {
                Err("The Bluetooth connection worker stopped unexpectedly.".into())
            });
            *output.lock().unwrap_or_else(|error| error.into_inner()) = Some(result);
        });
        let reply = match spawned {
            Ok(reply) => Some(reply),
            Err(error) => {
                *held.lock().unwrap_or_else(|error| error.into_inner()) = Some(Err(format!(
                    "The Bluetooth connection worker could not start: {error}"
                )));
                None
            }
        };
        Self {
            held,
            reply,
            stopped,
            finished: false,
        }
    }
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }
    fn poll(&mut self) -> Option<Result<Connection, String>> {
        if self.finished {
            return None;
        }
        if let Some(reply) = &self.reply {
            match reply.try_recv() {
                Err(TryRecvError::Empty) => return None,
                Ok(()) | Err(TryRecvError::Disconnected) => self.reply = None,
            }
        }
        let mut held = match self.held.try_lock() {
            Ok(held) => held,
            Err(TryLockError::WouldBlock) => return None,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
        };
        let result = held.take().unwrap_or_else(|| {
            Err("The Bluetooth connection worker ended without a receipt.".into())
        });
        self.finished = true;
        Some(result)
    }
}
impl Drop for ConnectionTask {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Preparation {
    connection: Option<Channel>,
    peer: ProviderId,
    binding: Option<ServiceBinding>,
    device: Option<DeviceId>,
    adapter_address: String,
    jobs: VecDeque<(Check, Message)>,
    pending: Option<(u32, Check, Instant)>,
}

fn match_call(rule: String) -> (Check, Message) {
    (
        Check::Empty,
        Message::call(BUS, BUS_PATH, BUS, "AddMatch", vec![Value::Str(rule)]),
    )
}
fn watch_call(service: &str) -> (Check, Message) {
    match_call(format!("type='signal',sender='{BUS}',path='{BUS_PATH}',interface='{BUS}',member='NameOwnerChanged',arg0='{service}'"))
}
fn owner_call(service: &str) -> (Check, Message) {
    (
        Check::Owner,
        Message::call(
            BUS,
            BUS_PATH,
            BUS,
            "GetNameOwner",
            vec![Value::Str(service.into())],
        ),
    )
}
fn get_all(peer: &str, path: &str, interface: &str) -> Message {
    Message::call(
        peer,
        path,
        PROPERTIES,
        "GetAll",
        vec![Value::Str(interface.into())],
    )
}

impl Preparation {
    fn system(
        connection: Connection,
        peer: ProviderId,
        binding: ServiceBinding,
        device: Option<DeviceId>,
        incoming: Option<(String, String)>,
    ) -> Result<Self, String> {
        if !valid_binding(&peer, &binding) {
            return Err("The selected Bluetooth service has no exact system-bus binding.".into());
        }
        let mut result = Self::new(connection, peer, Some(binding))?;
        result.device = device;
        result.jobs.push_back(watch_call("org.bluez"));
        result.jobs.push_back((
            Check::BusId,
            Message::call(BUS, BUS_PATH, BUS, "GetId", vec![]),
        ));
        result.jobs.push_back(owner_call("org.bluez"));
        if let Some((local, remote)) = incoming {
            result.jobs.push_back((
                Check::Objects { local, remote },
                Message::call(
                    &result.peer.unique_owner,
                    "/",
                    "org.freedesktop.DBus.ObjectManager",
                    "GetManagedObjects",
                    vec![],
                ),
            ));
        } else if result.device.is_some() {
            result.device_jobs()?;
        }
        Ok(result)
    }

    fn provider(connection: Connection, peer: ProviderId) -> Result<Self, String> {
        let mut result = Self::new(connection, peer, None)?;
        result.jobs.push_back(watch_call(SERVICE));
        result.jobs.push_back(watch_call(&result.peer.unique_owner));
        result.jobs.push_back(match_call(format!("type='signal',sender='{}',path_namespace='{ROOT}',interface='{PROPERTIES}',member='PropertiesChanged'", result.peer.unique_owner)));
        result.jobs.push_back(match_call(format!("type='signal',sender='{}',interface='org.freedesktop.DBus.ObjectManager',member='InterfacesRemoved'", result.peer.unique_owner)));
        result.jobs.push_back(owner_call(SERVICE));
        Ok(result)
    }

    fn new(
        connection: Connection,
        peer: ProviderId,
        binding: Option<ServiceBinding>,
    ) -> Result<Self, String> {
        if !peer.valid() {
            return Err("The native provider has no valid exact identity.".into());
        }
        let connection = Channel::new(connection).map_err(|error| error.to_string())?;
        Ok(Self {
            connection: Some(connection),
            peer,
            binding,
            device: None,
            adapter_address: String::new(),
            jobs: VecDeque::new(),
            pending: None,
        })
    }

    fn device_jobs(&mut self) -> Result<(), String> {
        let device = self
            .device
            .as_ref()
            .filter(|device| device.valid() && device.bluez == self.peer)
            .ok_or("The selected device does not match its Bluetooth service.")?;
        self.jobs.push_back(match_call(format!("type='signal',sender='{}',interface='org.freedesktop.DBus.ObjectManager',member='InterfacesRemoved'", self.peer.unique_owner)));
        for path in [&device.adapter_path, &device.device_path] {
            self.jobs.push_back(match_call(format!("type='signal',sender='{}',path='{path}',interface='{PROPERTIES}',member='PropertiesChanged'", self.peer.unique_owner)));
        }
        self.jobs.push_back((
            Check::Device,
            get_all(
                &self.peer.unique_owner,
                &device.device_path,
                "org.bluez.Device1",
            ),
        ));
        self.jobs.push_back((
            Check::Adapter,
            get_all(
                &self.peer.unique_owner,
                &device.adapter_path,
                "org.bluez.Adapter1",
            ),
        ));
        self.jobs.push_back(owner_call("org.bluez"));
        Ok(())
    }

    // Ready is returned only after all exact reply serials were consumed.
    fn poll(&mut self) -> Result<(bool, Option<Channel>), String> {
        let connection = self
            .connection
            .as_mut()
            .ok_or("Admission connection already moved.")?;
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, _, since)| since.elapsed() >= IO_BUDGET)
        {
            return Err("The Bluetooth service stopped answering during admission.".into());
        }
        connection.flush().map_err(|error| error.to_string())?;
        if connection.wants_write() {
            return Ok((false, None));
        }
        if self.pending.is_none() {
            let Some((check, call)) = self.jobs.pop_front() else {
                return Ok((true, self.connection.take()));
            };
            let serial = connection.send(call).map_err(|error| error.to_string())?;
            self.pending = Some((serial, check, Instant::now()));
            connection.flush().map_err(|error| error.to_string())?;
            return Ok((true, None));
        }
        let messages = connection.receive().map_err(|error| error.to_string())?;
        if messages.is_empty() {
            return Ok((false, None));
        }
        let service = if self.binding.is_some() {
            "org.bluez"
        } else {
            SERVICE
        };
        // A matching reply cannot hide owner/device loss later in this same
        // fair turn. Every relevant invalidation is checked before handoff.
        if admission_changed(&messages, service, &self.peer, self.device.as_ref()) {
            return Err("The Bluetooth service or device changed during admission.".into());
        }
        for message in &messages {
            self.check_reply(message.clone())?;
        }
        // Re-check the batch because check_reply may have just resolved self.device.
        if admission_changed(&messages, service, &self.peer, self.device.as_ref()) {
            return Err("The resolved Bluetooth device changed during admission.".into());
        }
        Ok((true, None))
    }
    fn check_reply(&mut self, message: Message) -> Result<(), String> {
        let Some((serial, check, _)) = self.pending.as_ref() else {
            return Ok(());
        };
        let sender = if matches!(
            check,
            Check::Device | Check::Adapter | Check::Objects { .. }
        ) {
            self.peer.unique_owner.as_str()
        } else {
            BUS
        };
        if message.reply_serial != Some(*serial)
            || message.sender.as_deref() != Some(sender)
            || !matches!(
                message.kind,
                MESSAGE_TYPE_METHOD_RETURN | MESSAGE_TYPE_ERROR
            )
        {
            return Ok(());
        }
        let (_, check, _) = self.pending.take().expect("pending exact reply");
        if message.kind == MESSAGE_TYPE_ERROR {
            return Err(remote_error(&message));
        }
        match check {
            Check::Empty if message.body.is_empty() => {}
            Check::BusId => {
                let [Value::Str(id)] = message.body.as_slice() else {
                    return Err("The system bus did not identify itself.".into());
                };
                let binding = self
                    .binding
                    .as_ref()
                    .ok_or("Missing selected system-bus binding.")?;
                if !system_binding_matches(binding, &self.peer, id, &self.peer.unique_owner) {
                    return Err("The selected system bus changed.".into());
                }
            }
            Check::Owner => {
                if message.body.as_slice() != [Value::Str(self.peer.unique_owner.clone())] {
                    return Err("The selected Bluetooth owner changed.".into());
                }
            }
            Check::Device => {
                let [properties] = message.body.as_slice() else {
                    return Err("Invalid selected device properties.".into());
                };
                let device = self
                    .device
                    .as_ref()
                    .ok_or("Missing selected device identity.")?;
                if !valid_properties(properties)
                    || property_string(properties, "Adapter") != Some(device.adapter_path.as_str())
                    || !property_string(properties, "Address")
                        .is_some_and(|value| value.eq_ignore_ascii_case(&device.address))
                {
                    return Err("The selected Bluetooth device changed identity.".into());
                }
            }
            Check::Adapter => {
                let [properties] = message.body.as_slice() else {
                    return Err("Invalid selected adapter properties.".into());
                };
                self.adapter_address = property_string(properties, "Address")
                    .filter(|_| valid_properties(properties))
                    .ok_or("The selected adapter has no address.")?
                    .to_owned();
            }
            Check::Objects { local, remote } => {
                self.device = Some(incoming_device(&message.body, &self.peer, &local, &remote)?);
                self.device_jobs()?;
            }
            _ => return Err("The Bluetooth service returned a malformed admission reply.".into()),
        }
        Ok(())
    }
}

fn admission_changed(
    messages: &[Message],
    service: &str,
    peer: &ProviderId,
    device: Option<&DeviceId>,
) -> bool {
    messages.iter().any(|message| {
        name_replaced(message, service, &peer.unique_owner)
            || unique_owner_gone(message, &peer.unique_owner)
            || device.is_some_and(|device| device_message_invalidates(message, device))
    })
}

struct DeviceWatch {
    connection: Channel,
    device: DeviceId,
    adapter_address: String,
}
impl DeviceWatch {
    fn invalidated(&mut self) -> Result<bool, String> {
        self.connection.flush().map_err(|error| error.to_string())?;
        let messages = self
            .connection
            .receive()
            .map_err(|error| error.to_string())?;
        Ok(admission_changed(
            &messages,
            "org.bluez",
            &self.device.bluez,
            Some(&self.device),
        ))
    }
}
fn device_message_invalidates(message: &Message, device: &DeviceId) -> bool {
    if name_replaced(message, "org.bluez", &device.bluez.unique_owner) {
        return true;
    }
    if message.kind != MESSAGE_TYPE_SIGNAL
        || message.sender.as_deref() != Some(device.bluez.unique_owner.as_str())
    {
        return false;
    }
    if message.addressed() == ("org.freedesktop.DBus.ObjectManager", "InterfacesRemoved") {
        return matches!(message.body.as_slice(), [Value::ObjectPath(path), _] if path == &device.device_path || path == &device.adapter_path);
    }
    if message.addressed() != (PROPERTIES, "PropertiesChanged") {
        return false;
    }
    let Some(path) = message.path.as_deref() else {
        return false;
    };
    if path != device.device_path && path != device.adapter_path {
        return false;
    }
    let [Value::Str(interface), properties, Value::Array { element, items }] =
        message.body.as_slice()
    else {
        return true;
    };
    let expected_interface = if path == device.device_path {
        "org.bluez.Device1"
    } else {
        "org.bluez.Adapter1"
    };
    if interface != expected_interface {
        return false;
    }
    if element != "s"
        || !items.iter().all(|item| matches!(item, Value::Str(_)))
        || !valid_properties(properties)
    {
        return true;
    }
    let keys: &[&str] = if path == device.device_path {
        &["Adapter", "Address"]
    } else {
        &["Address"]
    };
    keys.iter().any(|key| {
        properties.entry(key).is_some() || items.iter().any(|item| item.as_str() == Some(*key))
    })
}
fn system_binding_matches(
    binding: &ServiceBinding,
    bluez: &ProviderId,
    bus_id: &str,
    owner: &str,
) -> bool {
    binding.valid()
        && bluez.valid()
        && binding.bus_id == bus_id
        && binding.owner == owner
        && bluez.unique_owner == binding.owner
}

fn incoming_device(
    body: &[Value],
    bluez: &ProviderId,
    local: &str,
    remote: &str,
) -> Result<DeviceId, String> {
    let invalid =
        || "The incoming device could not be resolved to one current Bluetooth device.".to_owned();
    let [Value::Array { element, items }] = body else {
        return Err(invalid());
    };
    if element != "{oa{sa{sv}}}" || !bluez.valid() {
        return Err(invalid());
    }
    let mut adapters = BTreeMap::new();
    let mut devices = Vec::new();
    let mut paths = std::collections::BTreeSet::new();
    for object in items {
        let Value::DictEntry(path, interfaces) = object else {
            return Err(invalid());
        };
        let Value::ObjectPath(path) = path.as_ref() else {
            return Err(invalid());
        };
        let Value::Array {
            element,
            items: entries,
        } = interfaces.as_ref()
        else {
            return Err(invalid());
        };
        if element != "{sa{sv}}" || !paths.insert(path) {
            return Err(invalid());
        }
        let mut names = std::collections::BTreeSet::new();
        for entry in entries {
            let Value::DictEntry(interface, properties) = entry else {
                return Err(invalid());
            };
            let Value::Str(interface) = interface.as_ref() else {
                return Err(invalid());
            };
            if !names.insert(interface) || !valid_properties(properties) {
                return Err(invalid());
            }
            if interface == "org.bluez.Adapter1"
                && property_string(properties, "Address")
                    .is_some_and(|address| address.eq_ignore_ascii_case(local))
            {
                adapters.insert(path.clone(), ());
            }
            if interface == "org.bluez.Device1"
                && property_string(properties, "Address")
                    .is_some_and(|address| address.eq_ignore_ascii_case(remote))
            {
                let adapter = property_string(properties, "Adapter").ok_or_else(invalid)?;
                devices.push((path.clone(), adapter.to_owned()));
            }
        }
    }
    let mut matches = devices
        .into_iter()
        .filter(|(_, adapter)| adapters.contains_key(adapter));
    let (device_path, adapter_path) = matches.next().ok_or_else(invalid)?;
    if matches.next().is_some() {
        return Err(invalid());
    }
    let device = DeviceId {
        bluez: bluez.clone(),
        adapter_path,
        device_path,
        address: remote.to_owned(),
    };
    if !device.valid() {
        return Err(invalid());
    }
    Ok(device)
}

struct SourceAdmission {
    request: RequestId,
    device: DeviceId,
    binding: ServiceBinding,
    reply: Receiver<Result<Lease, String>>,
    stopped: bool,
}

struct HeldSource {
    held: Arc<Mutex<Lease>>,
    identity: SourceId,
    alias: std::path::PathBuf,
    error: Option<String>,
}
impl HeldSource {
    fn new(lease: Lease) -> Self {
        Self {
            identity: lease.identity().clone(),
            alias: lease.provider_path().to_owned(),
            error: lease.admission_error().map(str::to_owned),
            held: Arc::new(Mutex::new(lease)),
        }
    }
    fn identity(&self) -> &SourceId {
        &self.identity
    }
    fn provider_path(&self) -> &std::path::Path {
        &self.alias
    }
    fn admission_error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    fn cleanup_worker(&self) -> Result<(), String> {
        let mut held = self.held.lock().unwrap_or_else(|error| error.into_inner());
        held.cleanup()
    }
    fn verify(
        &self,
        workers: &RunWorkers,
        kind: VerificationKind,
    ) -> Result<SourceVerification, String> {
        let held = Arc::clone(&self.held);
        let reply = spawn_guarded(
            workers,
            "obex-source-check",
            "The source verification worker stopped unexpectedly.",
            move || {
                held.lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .verify_unchanged()
            },
        )
        .map_err(|error| format!("Source verification could not start: {error}"))?;
        Ok(SourceVerification { kind, reply })
    }
}
enum VerificationKind {
    Begin(SendAuthorization),
    Complete(NativeResult),
}
struct SourceVerification {
    kind: VerificationKind,
    reply: Receiver<Result<(), String>>,
}
impl SourceVerification {
    fn poll(&self) -> Option<Result<(), String>> {
        match self.reply.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("Source verification ended without confirmation.".into()))
            }
        }
    }
}

struct QueuedSource {
    request: RequestId,
    device: DeviceId,
    binding: ServiceBinding,
    lease: HeldSource,
}

// Closed native data remains in this retained slot through every finite
// storage attempt. Only actual discard/publication cleanup or a separately
// accepted global recovery handoff can end its custody.
struct ClosedDataTask {
    transfer: TransferId,
    data: ReceivedData,
    held: Arc<Mutex<ClosedDataWork>>,
    stopped: Arc<AtomicBool>,
    reply: Option<Receiver<()>>,
    reported: bool,
    failure: Option<StorageResult>,
}
struct ClosedDataWork {
    stage: owned_provider::ClosedStage,
    publication: Option<Publication>,
    publication_destination: Option<Destination>,
    bind_live_stage: bool,
    publication_result: Option<seeddesk_app_services::obex_protocol::domain::PublicationResult>,
    durable: Option<super::recovery::DurableStage>,
    kept: Option<(u64, RetainedDataReceipt)>,
    result: Option<StorageResult>,
}
enum StorageAction {
    Publish {
        directory: Arc<DirectoryLease>,
        destination: Destination,
    },
    Cleanup {
        attempt: u64,
        retain: bool,
    },
    Keep {
        attempt: u64,
    },
}
#[derive(Clone)]
enum StorageResult {
    Publication(seeddesk_app_services::obex_protocol::domain::PublicationResult),
    Cleanup {
        attempt: u64,
        retain: bool,
        result: Result<(), String>,
    },
    Kept {
        attempt: u64,
        result: Box<Result<RetainedDataReceipt, String>>,
    },
}
impl StorageAction {
    fn failure(&self) -> StorageResult {
        match self {
            StorageAction::Publish { .. } => StorageResult::Publication(
                seeddesk_app_services::obex_protocol::domain::PublicationResult::Failed(
                    "The received-data worker stopped; its exact files remain held.".into(),
                ),
            ),
            StorageAction::Cleanup { attempt, retain } => StorageResult::Cleanup {
                attempt: *attempt,
                retain: *retain,
                result: Err("Received-data cleanup stopped; its exact files remain held.".into()),
            },
            StorageAction::Keep { attempt } => StorageResult::Kept {
                attempt: *attempt,
                result: Box::new(Err(
                    "Durable retention stopped; its original data remains held.".into(),
                )),
            },
        }
    }
}
impl ClosedDataTask {
    fn new(stage: owned_provider::ClosedStage) -> Self {
        let identity = stage.identity();
        let transfer = stage.offer().transfer.clone();
        // Stock ClosedStage seals only this unconfirmed category. Byte counts
        // and the reason come directly from the native-held close receipt.
        let data = ReceivedData {
            stage: StageId {
                lease: transfer.request.serial,
                device: identity.device,
                inode: identity.inode,
                bytes: stage.bytes,
            },
            completeness: seeddesk_app_services::obex_protocol::Completeness::Unconfirmed {
                reason: stage.completeness.reason.clone(),
            },
        };
        Self {
            transfer,
            data,
            held: Arc::new(Mutex::new(ClosedDataWork {
                stage,
                publication: None,
                publication_destination: None,
                bind_live_stage: true,
                publication_result: None,
                durable: None,
                kept: None,
                result: None,
            })),
            stopped: Arc::new(AtomicBool::new(false)),
            reply: None,
            reported: true,
            failure: None,
        }
    }
    fn busy(&self) -> bool {
        self.reply.is_some()
    }
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }
    fn start(&mut self, workers: &RunWorkers, action: StorageAction) -> Result<(), String> {
        if self.busy() {
            return Err("The received data still has an active storage attempt.".into());
        }
        let held = Arc::clone(&self.held);
        let stopped = Arc::clone(&self.stopped);
        let transfer = self.transfer.clone();
        let data = self.data.clone();
        self.stopped.store(false, Ordering::Release);
        self.with_settled(|work| work.result = None)
            .ok_or("The data slot is still in use.")?;
        let failure = action.failure();
        self.failure = Some(failure.clone());
        self.reported = false;
        let spawned = workers.spawn("obex-data", move || {
            let mut work = held.lock().unwrap_or_else(|error| error.into_inner());
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                work.run(action, &transfer, &data, &stopped)
            }))
            .unwrap_or_else(|_| work.failed_attempt(failure));
            work.result = Some(result);
        });
        match spawned {
            Ok(reply) => self.reply = Some(reply),
            // The exact slot still owns the stage and its typed action result.
            // Poll reports one failure through the normal result path.
            Err(_) => self.reply = None,
        }
        Ok(())
    }
    fn poll(&mut self) -> Option<StorageResult> {
        if let Some(reply) = &self.reply {
            match reply.try_recv() {
                Err(TryRecvError::Empty) => return None,
                Ok(()) | Err(TryRecvError::Disconnected) => self.reply = None,
            }
        }
        if self.reported {
            return None;
        }
        let fallback = self.failure.clone();
        let result = self
            .with_settled(|work| {
                work.result
                    .clone()
                    .or(fallback)
                    .map(|result| work.failed_attempt(result))
            })
            .flatten()?;
        self.reported = true;
        Some(result)
    }
    fn adoption_matches(
        &mut self,
        attempt: u64,
        receipt: &RetainedDataReceipt,
    ) -> Result<bool, String> {
        if receipt.transfer != self.transfer || receipt.data != self.data {
            return Err("The retained-data adoption belongs to another exact stage.".into());
        }
        self.with_settled(|work| {
            work.kept.as_ref() == Some(&(attempt, receipt.clone())) && work.durable.is_some()
        })
        .ok_or_else(|| "The retained-data worker has not settled.".into())
    }
    fn with_settled<R>(&mut self, use_work: impl FnOnce(&mut ClosedDataWork) -> R) -> Option<R> {
        if self.busy() {
            return None;
        }
        let mut held = match self.held.try_lock() {
            Ok(held) => held,
            Err(TryLockError::WouldBlock) => return None,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
        };
        Some(use_work(&mut held))
    }
}
impl ClosedDataWork {
    fn failed_attempt(&self, fallback: StorageResult) -> StorageResult {
        if matches!(fallback, StorageResult::Publication(_)) {
            if let Some(bytes) = self
                .publication
                .as_ref()
                .and_then(Publication::committed_bytes)
            {
                return StorageResult::Publication(
                    seeddesk_app_services::obex_protocol::domain::PublicationResult::Published {
                        bytes,
                    },
                );
            }
        }
        // A cleanup/Keep panic retains its own exact ticket/result category;
        // the earlier publication stays committed without a duplicate event.
        fallback
    }
    fn run(
        &mut self,
        action: StorageAction,
        transfer: &TransferId,
        data: &ReceivedData,
        stopped: &AtomicBool,
    ) -> StorageResult {
        use seeddesk_app_services::obex_protocol::domain::PublicationResult;
        match action {
            StorageAction::Publish {
                directory,
                destination,
            } => {
                let outcome = (|| -> Result<PublicationResult, String> {
                    if let Some(bytes) = self
                        .publication
                        .as_ref()
                        .and_then(Publication::committed_bytes)
                    {
                        return Ok(PublicationResult::Published { bytes });
                    }
                    if let Some(PublicationResult::Published { bytes }) = self.publication_result {
                        return Ok(PublicationResult::Published { bytes });
                    }
                    if self.bind_live_stage {
                        self.stage
                            .bind_recovery_stage(&data.stage)
                            .map_err(|error| error.to_string())?;
                    }
                    if let Some(publication) = &mut self.publication {
                        // Retry the exact target through Publication::attempt: it
                        // returns an already committed receipt even after a panic
                        // interrupted the outer completion notification.
                        if self.publication_destination.as_ref() != Some(&destination) {
                            publication
                                .retarget(destination.clone())
                                .map_err(|error| error.to_string())?;
                        }
                    } else {
                        self.publication = Some(
                            Publication::new(
                                transfer.clone(),
                                data.stage.clone(),
                                destination.clone(),
                            )
                            .map_err(|error| error.to_string())?,
                        );
                    }
                    self.publication_destination = Some(destination);
                    Ok(self
                        .publication
                        .as_mut()
                        .expect("retained publication")
                        .attempt(&directory, &mut self.stage, stopped))
                })()
                .unwrap_or_else(PublicationResult::Failed);
                self.publication_result = Some(outcome.clone());
                StorageResult::Publication(outcome)
            }
            StorageAction::Cleanup { attempt, retain } => {
                let result = (|| -> Result<(), String> {
                    if attempt == 0 {
                        return Err("The storage cleanup has no exact attempt.".into());
                    }
                    if let Some(publication) = &mut self.publication {
                        if !retain
                            && matches!(
                                self.publication_result,
                                Some(PublicationResult::Published { .. })
                            )
                            || (!retain && publication.committed_bytes().is_some())
                        {
                            return publication
                                .cleanup_published(&mut self.stage)
                                .map_err(|error| error.to_string());
                        }
                        publication
                            .cleanup_copy()
                            .map_err(|error| error.to_string())?;
                    }
                    // RetainStage keeps the original closed FD. Whole-data
                    // durable copying belongs only to explicit Keep below.
                    if retain {
                        if self
                            .publication
                            .as_ref()
                            .is_some_and(|publication| publication.committed_bytes().is_some())
                        {
                            return Err(
                                "The committed publication still requires exact final accounting."
                                    .into(),
                            );
                        }
                        self.publication.take();
                        self.publication_destination.take();
                        self.publication_result.take();
                        return Ok(());
                    }
                    self.stage.discard().map_err(|error| error.to_string())
                })();
                StorageResult::Cleanup {
                    attempt,
                    retain,
                    result,
                }
            }
            StorageAction::Keep { attempt } => {
                let result = (|| -> Result<RetainedDataReceipt, String> {
                    if attempt == 0 {
                        return Err("The Keep has no exact attempt.".into());
                    }
                    if let Some(publication) = self.publication.as_mut() {
                        publication
                            .cleanup_copy()
                            .map_err(|error| error.to_string())?;
                    }
                    self.stage
                        .bind_recovery_stage(&data.stage)
                        .map_err(|error| error.to_string())?;
                    loop {
                        match self
                            .stage
                            .retention_step()
                            .map_err(|error| error.to_string())?
                        {
                            super::recovery::RetentionProgress::Pending { .. } => {}
                            super::recovery::RetentionProgress::Durable(durable) => {
                                let receipt = durable
                                    .receipt(transfer, data)
                                    .map_err(|error| error.to_string())?;
                                self.durable = Some(*durable);
                                self.kept = Some((attempt, receipt.clone()));
                                return Ok(receipt);
                            }
                        }
                    }
                })();
                StorageResult::Kept {
                    attempt,
                    result: Box::new(result),
                }
            }
        }
    }
}

struct ReceiveMode {
    request: RequestId,
    bluez: ProviderId,
    binding: ServiceBinding,
    incoming_owner: u64,
    high: u64,
    directory_job: Option<Receiver<Result<DirectoryLease, String>>>,
    directory: Option<Arc<DirectoryLease>>,
    system: ChannelBootstrap,
    watch: Option<Channel>,
    private_connect: Option<ConnectionTask>,
    provider: Option<ProviderId>,
    consent: Option<ReceiveConsent>,
    prepared: bool,
    ready: bool,
    ending: bool,
    end_requested: bool,
    unregistered: bool,
    ended: bool,
    failed: bool,
}
impl ReceiveMode {
    fn refuse(&mut self, observer: &mut Observer, reason: impl Into<String>) {
        self.failed = true;
        observer.emit_for(self.request, Detail::Refused(reason.into()));
    }
}
struct OfferAdmission {
    cancelled: bool,
    metadata: OfferMetadata,
    bootstrap: ChannelBootstrap,
}
struct IncomingNative {
    destination: Option<Destination>,
    preparation: Option<NativeAttempt<owned_provider::StagePreparation>>,
    preparation_cleanup: Option<NativeAttempt<owned_provider::StagePreparation>>,
    close: Option<NativeAttempt<owned_provider::ClosePreparation>>,
    closed: Option<ClosedDataTask>,
    terminal: Option<super::receive::StreamClosed>,
    cleanup: Option<(u64, bool)>,
    adopted: Option<(u64, RetainedDataReceipt)>,
    authorized: bool,
    no_grant_reported: bool,
    provider_failed: bool,
    offer: IncomingOffer,
    metadata: OfferMetadata,
    watch: Option<DeviceWatch>,
    callback_ended: bool,
    end_notified: bool,
    invalidated: bool,
    grant_attempted: bool,
    finished: bool,
}
fn reject_callback(
    agent: &mut Option<NativeAgent>,
    metadata: &OfferMetadata,
    already_ended: bool,
    reason: &str,
) -> bool {
    already_ended
        || agent
            .as_mut()
            .filter(|agent| agent.readiness_fd().is_some())
            .is_some_and(|agent| agent.reject(metadata, reason).is_ok())
}
fn callback_end_if(
    evidence: bool,
    held: &IncomingOffer,
    ended: &mut bool,
    notified: &mut bool,
    observed: &IncomingOffer,
    reason: String,
) -> Option<ReceiveDetail> {
    if !evidence {
        return None;
    }
    callback_end(held, ended, notified, observed, reason)
}
fn callback_end(
    held: &IncomingOffer,
    ended: &mut bool,
    notified: &mut bool,
    observed: &IncomingOffer,
    reason: String,
) -> Option<ReceiveDetail> {
    if held != observed {
        return None;
    }
    *ended = true;
    if *notified {
        return None;
    }
    *notified = true;
    Some(ReceiveDetail::OfferEnded {
        offer: observed.clone(),
        reason,
    })
}
impl IncomingNative {
    fn ended_event(&mut self, offer: &IncomingOffer, reason: String) -> Option<ReceiveDetail> {
        // Successful cleanup or kept-data adoption already retired the exact
        // parent lease. Later provider reap must not reopen its accounting.
        if self.finished {
            return None;
        }
        callback_end(
            &self.offer,
            &mut self.callback_ended,
            &mut self.end_notified,
            offer,
            reason,
        )
    }
    fn release_rejected(&mut self, offer: &IncomingOffer) -> bool {
        if &self.offer != offer || !self.callback_ended || !self.end_notified || self.authorized {
            return false;
        }
        self.finished = true;
        self.watch.take();
        true
    }
}
struct ReceivePreparation {
    request: RequestId,
    selection: SelectionReceipt,
    descriptor: i32,
    bluez: ProviderId,
    binding: ServiceBinding,
    incoming_owner: u64,
}
#[derive(Default)]
struct ReceiveActor {
    modes: BTreeMap<RequestId, ReceiveMode>,
    owners: std::collections::BTreeSet<u64>,
    incoming: BTreeMap<RequestId, IncomingNative>,
    agent: Option<NativeAgent>,
    current: Option<RequestId>,
    pending_offer: Option<OfferAdmission>,
    force: bool,
    reaped_reconciled: bool,
    mode_cursor: Option<RequestId>,
    incoming_cursor: Option<RequestId>,
}
fn receive_begin_matches(
    request: RequestId,
    provider: &ProviderId,
    directory: &DirectoryId,
    consent: &ReceiveConsent,
) -> bool {
    consent.id == request && &consent.provider == provider && &consent.directory == directory
}
fn fair_requests<K: Ord + Copy, T>(map: &BTreeMap<K, T>, cursor: &mut Option<K>) -> Vec<K> {
    use std::ops::Bound::{Excluded, Unbounded};
    let keys: Vec<_> = if let Some(last) = *cursor {
        map.range((Excluded(last), Unbounded))
            .chain(map.range(..=last))
            .take(MAX_EVENTS)
            .map(|(id, _)| *id)
            .collect()
    } else {
        map.keys().take(MAX_EVENTS).copied().collect()
    };
    if let Some(last) = keys.last() {
        *cursor = Some(*last);
    }
    keys
}
fn fail_incoming_authorization(
    agent: &mut Option<NativeAgent>,
    force: &mut bool,
    observer: &mut Observer,
    incoming: &mut IncomingNative,
    reject_reason: Option<&str>,
    failure_reason: String,
) {
    let request = incoming.offer.transfer.request;
    let ended = reject_callback(
        agent,
        &incoming.metadata,
        incoming.callback_ended,
        reject_reason.unwrap_or(&failure_reason),
    );
    *force |= !ended;
    let offer = incoming.offer.clone();
    if let Some(detail) = callback_end_if(
        ended,
        &incoming.offer,
        &mut incoming.callback_ended,
        &mut incoming.end_notified,
        &offer,
        "No filename was granted.".into(),
    ) {
        receive_emit(observer, request, detail);
    }
    incoming.no_grant_reported = true;
    receive_emit(
        observer,
        request,
        ReceiveDetail::AuthorizationFailed {
            offer: incoming.offer.clone(),
            reason: failure_reason,
        },
    );
}

fn emit_receive_cleanup(
    observer: &mut Observer,
    incoming: &mut IncomingNative,
    request: RequestId,
    transfer: TransferId,
    attempt: u64,
    retained: bool,
    result: Result<(), String>,
) {
    if result.is_ok() && !retained {
        incoming.finished = true;
        observer.receive_requests.remove(&request);
    }
    receive_emit(
        observer,
        request,
        ReceiveDetail::Cleanup {
            transfer,
            attempt,
            retained,
            result,
        },
    );
}

fn receive_emit(observer: &mut Observer, request: RequestId, detail: ReceiveDetail) {
    observer.emit_for(request, Detail::Receive(detail));
}
impl ReceiveActor {
    fn has_work(&self) -> bool {
        self.modes.values().any(|mode| !mode.ended)
            || self.incoming.values().any(|incoming| !incoming.finished)
            || self.pending_offer.is_some()
    }
    fn prepare(&mut self, observer: &mut Observer, preparation: ReceivePreparation) {
        let ReceivePreparation {
            request,
            selection,
            descriptor,
            bluez,
            binding,
            incoming_owner,
        } = preparation;
        if !request.valid()
            || request.owner != observer.actor.owner
            || request.serial <= observer.admitted_high
            || !valid_binding(&bluez, &binding)
            || selection.kind() != SelectionKind::Directory
            || descriptor < 0
            || incoming_owner == 0
            || incoming_owner == observer.actor.owner
            || self.owners.contains(&incoming_owner)
        {
            observer.emit_for(
                request,
                Detail::Refused(
                    "The receive preparation has no fresh exact directory or owner scope.".into(),
                ),
            );
            return;
        }
        observer.admitted_high = request.serial;
        self.owners.insert(incoming_owner);
        let parent = Arc::clone(&observer.parent);
        let expected = seeddesk_atomic_file::FileIdentity {
            device: selection.device(),
            inode: selection.inode(),
        };
        let spawned = observer.workers.spawn("obex-directory", move || {
            let file = parent.duplicate(descriptor)?;
            DirectoryLease::from_held(file, expected, request.serial)
                .map_err(|error| error.to_string())
        });
        let (directory_job, error) = match spawned {
            Ok(reply) => (Some(reply), None),
            Err(error) => (
                None,
                Some(format!(
                    "The receive folder worker could not start: {error}"
                )),
            ),
        };
        self.modes.insert(
            request,
            ReceiveMode {
                request,
                bluez,
                binding,
                incoming_owner,
                high: 0,
                directory_job,
                directory: None,
                system: ChannelBootstrap::default(),
                watch: None,
                private_connect: None,
                provider: None,
                consent: None,
                prepared: false,
                ready: false,
                ending: false,
                end_requested: false,
                unregistered: false,
                ended: false,
                failed: error.is_some(),
            },
        );
        observer.active.insert(request);
        if let Some(error) = error {
            observer.emit_for(request, Detail::Refused(error));
        }
    }
    fn command(&mut self, observer: &mut Observer, request: RequestId, action: ReceiveAction) {
        match action {
            ReceiveAction::Prepare {
                directory,
                descriptor,
                bluez,
                binding,
                incoming_owner,
            } => {
                self.prepare(
                    observer,
                    ReceivePreparation {
                        request,
                        selection: directory,
                        descriptor,
                        bluez,
                        binding,
                        incoming_owner,
                    },
                );
            }
            ReceiveAction::Begin { consent } => {
                let Some(mode) = self.modes.get_mut(&request) else {
                    return;
                };
                let exact = mode.prepared
                    && !mode.ending
                    && mode.consent.is_none()
                    && mode
                        .provider
                        .as_ref()
                        .zip(mode.directory.as_ref())
                        .is_some_and(|(provider, directory)| {
                            receive_begin_matches(request, provider, directory.identity(), &consent)
                        });
                if !exact {
                    observer.emit_for(request,Detail::Refused("The receive consent does not match its exact prepared directory and provider.".into()));
                } else {
                    mode.consent = Some(consent);
                }
            }
            ReceiveAction::End { consent } => {
                if consent != request {
                    return;
                }
                let Some(mode) = self.modes.get_mut(&request) else {
                    return;
                };
                mode.ending = true;
                mode.end_requested = true;
                mode.ready = false;
                if self.current == Some(request) {
                    if let Some(agent) = self
                        .agent
                        .as_mut()
                        .filter(|agent| agent.readiness_fd().is_some())
                    {
                        match agent.end_mode() {
                            Ok(events) => self.events(observer, events),
                            Err(error) => {
                                observer
                                    .emit_for(observer.actor, Detail::ActorCleanupPending(error));
                                self.force = true;
                            }
                        }
                    }
                }
            }
            ReceiveAction::Reject { offer } => {
                let Some(incoming) = self
                    .incoming
                    .get_mut(&request)
                    .filter(|incoming| incoming.offer == offer && !incoming.grant_attempted)
                else {
                    return;
                };
                if !incoming.callback_ended {
                    if let Some(agent) = self.agent.as_mut() {
                        if let Err(error) =
                            agent.reject(&incoming.metadata, "The incoming file was refused.")
                        {
                            observer.emit_for(observer.actor, Detail::ActorCleanupPending(error));
                            self.force = true;
                            return;
                        }
                    }
                    if let Some(detail) =
                        incoming.ended_event(&offer, "The incoming file was refused.".into())
                    {
                        receive_emit(observer, request, detail);
                    }
                }
            }
            ReceiveAction::ReleaseRejected { offer } => {
                if self
                    .incoming
                    .get_mut(&request)
                    .is_some_and(|incoming| incoming.release_rejected(&offer))
                {
                    observer.receive_requests.remove(&request);
                    receive_emit(observer, request, ReceiveDetail::RejectedReleased(offer));
                }
            }
            ReceiveAction::Cancel { transfer } => {
                if let Some(incoming) = self
                    .incoming
                    .get_mut(&request)
                    .filter(|incoming| incoming.offer.transfer == transfer && !incoming.finished)
                {
                    incoming.invalidated = true;
                    self.force |= incoming.grant_attempted;
                }
            }
            action => self.storage_command(observer, request, action),
        }
    }
    fn storage_command(
        &mut self,
        observer: &mut Observer,
        request: RequestId,
        action: ReceiveAction,
    ) {
        let Some(incoming) = self
            .incoming
            .get_mut(&request)
            .filter(|incoming| !incoming.finished)
        else {
            return;
        };
        match action {
            ReceiveAction::Approve { offer, destination }
                if offer == incoming.offer && !incoming.authorized =>
            {
                let valid = self.modes.get(&offer.consent).is_some_and(|mode| {
                    mode.ready
                        && !mode.ending
                        && mode
                            .directory
                            .as_ref()
                            .is_some_and(|directory| directory.identity() == &destination.directory)
                });
                if valid
                    && seeddesk_app_services::obex_protocol::valid_received_name(&destination.name)
                {
                    incoming.destination = Some(destination);
                    incoming.authorized = true;
                } else {
                    // Model dispatched approval, but no native filename grant was
                    // attempted. The following poll rejects the exact callback.
                    incoming.authorized = true;
                    incoming.no_grant_reported = false;
                }
            }
            ReceiveAction::Publish {
                transfer,
                data,
                destination,
            } if transfer == incoming.offer.transfer => {
                let directory = self
                    .modes
                    .get(&incoming.offer.consent)
                    .and_then(|mode| mode.directory.as_ref())
                    .cloned();
                if let (Some(task), Some(directory)) = (incoming.closed.as_mut(), directory) {
                    if task.data == data && destination.directory == *directory.identity() {
                        if let Err(reason) = task.start(
                            &observer.workers,
                            StorageAction::Publish {
                                directory,
                                destination,
                            },
                        ) {
                            receive_emit(
                                observer,
                                request,
                                ReceiveDetail::Failed { transfer, reason },
                            );
                        }
                    }
                }
            }
            ReceiveAction::CancelPublication { transfer }
                if transfer == incoming.offer.transfer =>
            {
                if let Some(task) = &incoming.closed {
                    task.stop();
                }
            }
            ReceiveAction::Cleanup {
                transfer,
                stage,
                attempt,
                retain,
            } if transfer == incoming.offer.transfer && attempt != 0 => {
                if let Some(task) = incoming.closed.as_mut() {
                    if stage.as_ref() != Some(&task.data.stage) {
                        return;
                    }
                    if let Err(reason) = task.start(
                        &observer.workers,
                        StorageAction::Cleanup { attempt, retain },
                    ) {
                        receive_emit(
                            observer,
                            request,
                            ReceiveDetail::Cleanup {
                                transfer,
                                attempt,
                                retained: retain,
                                result: Err(reason),
                            },
                        );
                    }
                } else if !incoming.grant_attempted
                    && stage.is_none()
                    && (incoming.callback_ended || incoming.no_grant_reported)
                {
                    if let Some(job) = incoming.preparation_cleanup.as_mut() {
                        job.retry();
                    }
                    incoming.cleanup = Some((attempt, retain));
                }
            }
            ReceiveAction::Keep {
                transfer,
                stage,
                attempt,
            } if transfer == incoming.offer.transfer => {
                if let Some(task) = incoming
                    .closed
                    .as_mut()
                    .filter(|task| task.data.stage == stage)
                {
                    if let Err(reason) =
                        task.start(&observer.workers, StorageAction::Keep { attempt })
                    {
                        receive_emit(
                            observer,
                            request,
                            ReceiveDetail::Kept {
                                transfer,
                                attempt,
                                result: Box::new(Err(reason)),
                            },
                        );
                    }
                }
            }
            ReceiveAction::AdoptKept { attempt, receipt }
                if receipt.transfer == incoming.offer.transfer =>
            {
                let result = incoming
                    .closed
                    .as_mut()
                    .ok_or("The exact closed data is missing.".into())
                    .and_then(|task| task.adoption_matches(attempt, &receipt))
                    .and_then(|matches| {
                        if matches {
                            Ok(())
                        } else {
                            Err("The retention receipt belongs to another attempt.".into())
                        }
                    });
                if result.is_ok() {
                    incoming.adopted = Some((attempt, receipt.clone()));
                    incoming.finished = true;
                    incoming.watch.take();
                    observer.receive_requests.remove(&request);
                }
                receive_emit(
                    observer,
                    request,
                    ReceiveDetail::KeptAdopted {
                        attempt,
                        receipt,
                        result,
                    },
                );
            }
            _ => {}
        }
    }
    fn events(&mut self, observer: &mut Observer, events: Vec<ReceiveEvent>) {
        for event in events {
            match event {
                ReceiveEvent::Registered => {
                    if let Some(mode) = self
                        .current
                        .and_then(|request| self.modes.get_mut(&request))
                    {
                        if let Some(consent) = mode.consent.as_ref().filter(|_| !mode.ending) {
                            mode.ready = true;
                            receive_emit(
                                observer,
                                mode.request,
                                ReceiveDetail::Ready(consent.clone()),
                            );
                        }
                    }
                }
                ReceiveEvent::Offer(metadata) => {
                    if self.pending_offer.is_some() {
                        self.force = true;
                        continue;
                    }
                    self.pending_offer = Some(OfferAdmission {
                        cancelled: false,
                        metadata,
                        bootstrap: ChannelBootstrap {
                            connect: Some(ConnectionTask::start(
                                &observer.workers,
                                ConnectRoute::System,
                            )),
                            prep: None,
                        },
                    });
                }
                ReceiveEvent::AuthorizationEnded { serial, reason } => {
                    if self
                        .pending_offer
                        .as_ref()
                        .is_some_and(|pending| pending.metadata.authorization_serial == serial)
                    {
                        let pending = self.pending_offer.as_mut().expect("pending offer");
                        pending.cancelled = true;
                        if let Some(task) = &pending.bootstrap.connect {
                            task.stop();
                        }
                    }
                    for incoming in self.incoming.values_mut().filter(|incoming| {
                        incoming.offer.authorization_serial == serial
                            && !incoming.end_notified
                            && Some(incoming.offer.consent) == self.current
                    }) {
                        let offer = incoming.offer.clone();
                        if let Some(detail) = incoming.ended_event(&offer, reason.clone()) {
                            receive_emit(observer, offer.transfer.request, detail);
                        }
                    }
                }
                ReceiveEvent::Progress { transfer, progress } => {
                    if self
                        .incoming
                        .get(&transfer.request)
                        .is_some_and(|incoming| {
                            incoming.offer.transfer == transfer && !incoming.finished
                        })
                    {
                        receive_emit(
                            observer,
                            transfer.request,
                            ReceiveDetail::Progress { transfer, progress },
                        );
                    }
                }
                ReceiveEvent::Unregistered => {
                    if let Some(mode) = self
                        .current
                        .and_then(|request| self.modes.get_mut(&request))
                    {
                        mode.unregistered = true;
                        mode.ready = false;
                    }
                }
                ReceiveEvent::AgentReleased | ReceiveEvent::ProviderLost => self.force = true,
                ReceiveEvent::StreamClosed(evidence) => {
                    if let Some(incoming) = self
                        .incoming
                        .get_mut(&evidence.transfer().request)
                        .filter(|incoming| {
                            incoming.offer.transfer == *evidence.transfer() && !incoming.finished
                        })
                    {
                        incoming.provider_failed |= evidence.failed();
                        incoming.terminal = Some(evidence);
                    }
                }
            }
        }
    }
    fn poll(
        &mut self,
        observer: &mut Observer,
        provider: &mut Option<owned_provider::OwnedProvider>,
        retired: bool,
    ) -> bool {
        let mut advanced = false;
        let requests = fair_requests(&self.modes, &mut self.mode_cursor);
        for request in requests {
            // Prepared modes own directory/bootstrap capabilities even before
            // Begin selects a current Agent. Detach uses the same exact End
            // lifecycle for every such mode, retaining its finite jobs.
            if !observer.attached
                && self
                    .modes
                    .get(&request)
                    .is_some_and(|mode| !mode.ended && !mode.end_requested)
            {
                self.command(observer, request, ReceiveAction::End { consent: request });
                advanced = true;
            }
            let mode = self.modes.get_mut(&request).expect("retained mode");
            if mode.ended {
                continue;
            }
            if mode.directory_job.is_some() {
                if let Some(result) = poll_receiver(
                    &mut mode.directory_job,
                    "The receive folder worker ended without an acquisition receipt.",
                ) {
                    advanced = true;
                    match result {
                        Ok(directory) => {
                            receive_emit(
                                observer,
                                request,
                                ReceiveDetail::DirectoryAcquired {
                                    directory: directory.identity().clone(),
                                },
                            );
                            mode.directory = Some(Arc::new(directory));
                        }
                        Err(error) => mode.refuse(observer, error),
                    }
                }
                continue;
            }
            if mode.ending {
                advanced |= mode.system.drain_stopped();
                if let Some(task) = mode.private_connect.as_mut() {
                    task.stop();
                    advanced |= task.poll().is_some();
                }
                let bootstrap = mode.system.is_connecting()
                    || mode
                        .private_connect
                        .as_ref()
                        .is_some_and(|task| !task.finished);
                let incoming = self
                    .incoming
                    .values()
                    .any(|incoming| incoming.offer.consent == request && !incoming.finished);
                if mode.end_requested
                    && !bootstrap
                    && !incoming
                    && self.pending_offer.is_none()
                    && (self.current != Some(request) || mode.unregistered)
                {
                    if self.current == Some(request) {
                        self.current = None;
                    }
                    mode.system.prep.take();
                    mode.watch.take();
                    mode.directory.take();
                    mode.ended = true;
                    observer.active.remove(&request);
                    receive_emit(
                        observer,
                        request,
                        ReceiveDetail::Ended {
                            consent: request,
                            result: Ok(()),
                        },
                    );
                    advanced = true;
                }
                continue;
            }
            if mode.failed {
                continue;
            }
            if mode.watch.is_none() {
                match mode.system.poll_step(
                    Some((&observer.workers, ConnectRoute::System)),
                    |connection| {
                        Preparation::system(
                            connection,
                            mode.bluez.clone(),
                            mode.binding.clone(),
                            None,
                            None,
                        )
                    },
                ) {
                    Ok(BootstrapPoll::Waiting) => {}
                    Ok(BootstrapPoll::Progressed) => advanced = true,
                    Ok(BootstrapPoll::Ready(ready)) => {
                        mode.watch = Some(ready.0);
                        advanced = true;
                    }
                    Err(error) => {
                        mode.refuse(observer, error);
                        advanced = true;
                    }
                }
                continue;
            }
            if let Some(watch) = mode.watch.as_mut() {
                let invalid = watch
                    .receive()
                    .map(|messages| admission_changed(&messages, "org.bluez", &mode.bluez, None))
                    .unwrap_or(true);
                if invalid {
                    mode.refuse(observer, "The selected Bluetooth service changed.");
                    self.force |= self.agent.is_some();
                    continue;
                }
            }
            if !mode.prepared {
                if let Some(reason) = observer.launch_failure.clone() {
                    mode.refuse(observer, reason);
                    advanced = true;
                    continue;
                }
                if retired {
                    mode.refuse(observer, "The owned provider has already retired.");
                    continue;
                }
                match observer.request_provider(&mode.binding) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => {
                        mode.refuse(observer, error);
                        advanced = true;
                        continue;
                    }
                }
                let owned = provider.as_ref().expect("owned provider retained");
                let result = owned.provider_id().and_then(|identity| {
                    observer.announce_owner_scope(owned, identity.clone())?;
                    Ok(identity)
                });
                match result {
                    Ok(identity) => {
                        mode.provider = Some(identity.clone());
                        mode.prepared = true;
                        receive_emit(
                            observer,
                            request,
                            ReceiveDetail::Prepared {
                                provider: identity,
                                bluez: mode.bluez.clone(),
                                directory: mode
                                    .directory
                                    .as_ref()
                                    .expect("held directory")
                                    .identity()
                                    .clone(),
                                incoming_owner: mode.incoming_owner,
                            },
                        );
                    }
                    Err(error) => mode.refuse(observer, error),
                }
                advanced = true;
                continue;
            }
            if mode.consent.is_some() && self.current.is_none() {
                if mode.private_connect.is_none() {
                    let result = provider
                        .as_ref()
                        .ok_or("The owned provider ended.")
                        .and_then(|owned| {
                            owned
                                .trusted_route()
                                .map_err(|_| "The owned receive route is unavailable.")
                        });
                    match result {
                        Ok(route) => {
                            mode.private_connect = Some(ConnectionTask::start(
                                &observer.workers,
                                ConnectRoute::Owned(route),
                            ))
                        }
                        Err(error) => mode.refuse(observer, error),
                    }
                    advanced = true;
                    continue;
                }
                if let Some(result) = mode
                    .private_connect
                    .as_mut()
                    .expect("Agent bootstrap retained")
                    .poll()
                {
                    let result = result.and_then(|connection| {
                        NativeAgent::begin_prepared(
                            provider.as_ref().ok_or("The owned provider ended.")?,
                            mode.consent.clone().expect("Begin consent"),
                            connection,
                        )
                    });
                    match result {
                        Ok(agent) => {
                            self.agent = Some(agent);
                            self.current = Some(request);
                        }
                        Err(error) => mode.refuse(observer, error),
                    }
                    advanced = true;
                }
            }
        }
        if let Some(agent) = self
            .agent
            .as_mut()
            .filter(|agent| agent.readiness_fd().is_some())
        {
            match agent.poll(Duration::ZERO) {
                Ok(events) => {
                    advanced |= !events.is_empty();
                    self.events(observer, events);
                }
                Err(error) => {
                    observer.emit_for(observer.actor, Detail::ActorCleanupPending(error));
                    self.force = true;
                }
            }
        }
        advanced |= self.poll_offer(observer);
        advanced
    }
    fn retry(&mut self, request: RequestId) {
        if let Some(incoming) = self.incoming.get_mut(&request) {
            if let Some(job) = incoming.close.as_mut() {
                job.retry();
            }
            if let Some(job) = incoming.preparation_cleanup.as_mut() {
                job.retry();
            }
            if incoming.grant_attempted && incoming.closed.is_none() {
                self.force = true;
            }
        }
    }
    fn reconcile_reaped(
        &mut self,
        observer: &mut Observer,
        owned: &owned_provider::OwnedProvider,
        reaped: &owned_provider::ProviderReaped,
    ) {
        let Some(agent) = self.agent.as_mut() else {
            return;
        };
        if !self.reaped_reconciled {
            match agent.prepare_reaped(owned, reaped) {
                Ok(jobs) => {
                    for job in jobs {
                        if let Some(incoming) = self
                            .incoming
                            .get_mut(&job.offer().transfer.request)
                            .filter(|incoming| &incoming.offer == job.offer())
                        {
                            if incoming.close.is_none() {
                                incoming.close = Some(NativeAttempt::new(job));
                            }
                        }
                    }
                    self.reaped_reconciled = true;
                    for mode in self.modes.values_mut().filter(|mode| !mode.ended) {
                        mode.ending = true;
                        mode.unregistered = true;
                        mode.ready = false;
                        if !mode.end_requested {
                            observer.emit_for(mode.request, Detail::Refused("The owned Bluetooth provider ended; receiving must retire before another attempt.".into()));
                        }
                    }
                    for incoming in self
                        .incoming
                        .values_mut()
                        .filter(|incoming| !incoming.end_notified)
                    {
                        let offer = incoming.offer.clone();
                        if let Some(detail) = incoming
                            .ended_event(&offer, "The owned Bluetooth provider ended.".into())
                        {
                            receive_emit(observer, offer.transfer.request, detail);
                        }
                    }
                }
                Err(error) => observer.emit_for(observer.actor, Detail::ActorCleanupPending(error)),
            }
        }
        for incoming in self.incoming.values_mut().filter(|incoming| {
            incoming.grant_attempted && incoming.close.is_none() && incoming.closed.is_none()
        }) {
            let Some(preparation) = incoming.preparation.as_ref().filter(|job| !job.running())
            else {
                continue;
            };
            if preparation.job.status() != owned_provider::PreparationStatus::Ready {
                continue;
            }
            let Some(destination) = &incoming.destination else {
                continue;
            };
            match agent.prepare_unconsumed_after_reap(
                owned,
                &incoming.offer,
                destination,
                &preparation.job,
                reaped,
            ) {
                Ok(job) => incoming.close = Some(NativeAttempt::new(job)),
                Err(reason) => receive_emit(
                    observer,
                    incoming.offer.transfer.request,
                    ReceiveDetail::Failed {
                        transfer: incoming.offer.transfer.clone(),
                        reason,
                    },
                ),
            }
        }
    }
    fn poll_storage(
        &mut self,
        observer: &mut Observer,
        provider: &mut Option<owned_provider::OwnedProvider>,
        reaped: Option<&owned_provider::ProviderReaped>,
    ) -> bool {
        let mut advanced = false;
        if let (Some(owned), Some(receipt)) = (provider.as_ref(), reaped) {
            self.reconcile_reaped(observer, owned, receipt);
        }
        let requests = fair_requests(&self.incoming, &mut self.incoming_cursor);
        for request in requests {
            let incoming = self
                .incoming
                .get_mut(&request)
                .expect("retained incoming attempt");
            if incoming.finished {
                continue;
            }
            let request = incoming.offer.transfer.request;
            let transfer = incoming.offer.transfer.clone();
            if incoming.closed.is_none()
                && incoming
                    .watch
                    .as_mut()
                    .is_some_and(|watch| watch.invalidated().unwrap_or(true))
            {
                incoming.invalidated = true;
                self.force |= self.agent.is_some();
            }
            if incoming.authorized && !incoming.grant_attempted && !incoming.no_grant_reported {
                let ending = self
                    .modes
                    .get(&incoming.offer.consent)
                    .is_none_or(|mode| mode.ending || !mode.ready)
                    || incoming.invalidated;
                if incoming.preparation.is_none() && !ending && !incoming.callback_ended {
                    if let (Some(owned), Some(destination)) =
                        (provider.as_ref(), incoming.destination.as_ref())
                    {
                        match owned.prepare_stage(&incoming.offer, destination) {
                            Ok(job) => incoming.preparation = Some(NativeAttempt::new(job)),
                            Err(error) => {
                                fail_incoming_authorization(
                                    &mut self.agent,
                                    &mut self.force,
                                    observer,
                                    incoming,
                                    None,
                                    error.to_string(),
                                );
                            }
                        }
                    }
                }
                if incoming.preparation.is_some() {
                    let mut start_err = None;
                    let (running, ready, failed) = {
                        let attempt = incoming.preparation.as_mut().expect("preparation retained");
                        if attempt.result.is_none() && !ending && !incoming.callback_ended {
                            match attempt.start(
                                &observer.workers,
                                "obex-stage",
                                owned_provider::StagePreparation::run,
                            ) {
                                Ok(started) => advanced |= started,
                                Err(reason) => start_err = Some(reason),
                            }
                        }
                        if attempt.running() {
                            advanced |= attempt.poll().is_some();
                        }
                        (
                            attempt.running(),
                            attempt.result.as_ref().is_some_and(Result::is_ok),
                            attempt.result.as_ref().is_some_and(Result::is_err),
                        )
                    };
                    if let Some(reason) = start_err {
                        fail_incoming_authorization(
                            &mut self.agent,
                            &mut self.force,
                            observer,
                            incoming,
                            None,
                            reason,
                        );
                    }
                    if ready && !ending && !incoming.callback_ended {
                        if let (Some(agent), Some(owned), Some(destination)) = (
                            self.agent.as_mut(),
                            provider.as_mut(),
                            incoming.destination.as_ref(),
                        ) {
                            let job = &incoming.preparation.as_ref().expect("prep retained").job;
                            // From this call onward every error is possibly granted.
                            incoming.grant_attempted = true;
                            if let Err(reason) =
                                agent.approve_prepared(owned, &incoming.offer, destination, job)
                            {
                                receive_emit(
                                    observer,
                                    request,
                                    ReceiveDetail::Failed {
                                        transfer: transfer.clone(),
                                        reason,
                                    },
                                );
                                self.force = true;
                            }
                            advanced = true;
                        }
                    } else if (failed || ending || incoming.callback_ended)
                        && !running
                        && !incoming.no_grant_reported
                    {
                        fail_incoming_authorization(
                            &mut self.agent,
                            &mut self.force,
                            observer,
                            incoming,
                            Some("The incoming file was stopped before authorization."),
                            "The file was never authorized; its empty reservation still requires cleanup.".into(),
                        );
                        advanced = true;
                    }
                } else if !incoming.no_grant_reported
                    && (ending || incoming.callback_ended || incoming.destination.is_none())
                {
                    fail_incoming_authorization(
                        &mut self.agent,
                        &mut self.force,
                        observer,
                        incoming,
                        Some("The incoming file was not authorized."),
                        "No incoming filename was granted.".into(),
                    );
                    advanced = true;
                }
            }
            if incoming.grant_attempted && incoming.close.is_none() && incoming.closed.is_none() {
                if let (Some(evidence), Some(agent), Some(owned)) = (
                    incoming.terminal.take(),
                    self.agent.as_mut(),
                    provider.as_ref(),
                ) {
                    match agent.prepare_closed(owned, &evidence) {
                        Ok(job) => incoming.close = Some(NativeAttempt::new(job)),
                        Err(reason) => {
                            receive_emit(
                                observer,
                                request,
                                ReceiveDetail::Failed {
                                    transfer: transfer.clone(),
                                    reason,
                                },
                            );
                            self.force = true;
                        }
                    }
                    advanced = true;
                }
            }
            if let Some(mut attempt) = incoming.close.take() {
                if attempt.result.is_none() {
                    match attempt.start(
                        &observer.workers,
                        "obex-close",
                        owned_provider::ClosePreparation::run,
                    ) {
                        Ok(started) => advanced |= started,
                        Err(reason) => {
                            attempt.result = Some(Err(reason.clone()));
                            receive_emit(
                                observer,
                                request,
                                ReceiveDetail::Failed {
                                    transfer: transfer.clone(),
                                    reason,
                                },
                            );
                        }
                    }
                    if let Some(result) = attempt.poll() {
                        let result = result.and_then(|()| {
                            self.agent
                                .as_mut()
                                .ok_or("The exact Agent close ledger is missing.".into())
                                .and_then(|agent| {
                                    agent.take_closed_prepared(
                                        provider
                                            .as_ref()
                                            .ok_or("The exact provider is missing.")?,
                                        &attempt.job,
                                    )
                                })
                        });
                        match result {
                            Ok(stage) => {
                                let task = ClosedDataTask::new(stage);
                                receive_emit(
                                    observer,
                                    request,
                                    ReceiveDetail::Data {
                                        transfer: transfer.clone(),
                                        data: task.data.clone(),
                                        provider_failed: incoming.provider_failed
                                            || reaped.is_some(),
                                    },
                                );
                                incoming.watch.take();
                                incoming.closed = Some(task);
                                incoming.preparation.take();
                                advanced = true;
                            }
                            Err(reason) => {
                                attempt.result = Some(Err(reason.clone()));
                                receive_emit(
                                    observer,
                                    request,
                                    ReceiveDetail::Failed {
                                        transfer: transfer.clone(),
                                        reason,
                                    },
                                );
                            }
                        }
                    }
                }
                if incoming.closed.is_none() {
                    incoming.close = Some(attempt);
                }
            }
            if let Some((attempt, retain)) = incoming.cleanup {
                if !incoming.grant_attempted
                    && incoming.callback_ended
                    && incoming.end_notified
                    && incoming
                        .preparation
                        .as_ref()
                        .is_none_or(|job| !job.running())
                {
                    let done = if let Some(preparation) = incoming.preparation.as_ref() {
                        let job = incoming
                            .preparation_cleanup
                            .get_or_insert_with(|| NativeAttempt::new(preparation.job.clone()));
                        if job.result.is_none() {
                            let _ = job
                                .start(&observer.workers, "obex-unadmitted", |job| {
                                    job.cleanup_unadmitted().map_err(|error| error.to_string())
                                })
                                .map_err(|error| {
                                    job.result = Some(Err(error));
                                });
                        }
                        if job.result.is_none() {
                            let _ = job.poll();
                        }
                        job.result.clone()
                    } else {
                        Some(Ok(()))
                    };
                    if let Some(result) = done {
                        incoming.cleanup = None;
                        emit_receive_cleanup(
                            observer,
                            incoming,
                            request,
                            transfer.clone(),
                            attempt,
                            retain,
                            result,
                        );
                        advanced = true;
                    }
                }
            }
            if let Some(task) = incoming.closed.as_mut() {
                if let Some(result) = task.poll() {
                    match result {
                        StorageResult::Publication(result) => receive_emit(
                            observer,
                            request,
                            ReceiveDetail::Publication {
                                transfer: transfer.clone(),
                                result: NativePublication::from(result),
                            },
                        ),
                        StorageResult::Cleanup {
                            attempt,
                            retain,
                            result,
                        } => emit_receive_cleanup(
                            observer,
                            incoming,
                            request,
                            transfer.clone(),
                            attempt,
                            retain,
                            result,
                        ),
                        StorageResult::Kept { attempt, result } => receive_emit(
                            observer,
                            request,
                            ReceiveDetail::Kept {
                                transfer: transfer.clone(),
                                attempt,
                                result,
                            },
                        ),
                    }
                    advanced = true;
                }
            }
        }
        advanced
    }
    fn interests<'a>(&'a self, interests: &mut Vec<(std::os::fd::BorrowedFd<'a>, Interest)>) {
        let mut channels = Vec::new();
        for mode in self.modes.values().filter(|mode| !mode.ended) {
            channels.extend(mode.system.channel());
            channels.extend(mode.watch.as_ref());
        }
        for incoming in self.incoming.values().filter(|incoming| !incoming.finished) {
            if let Some(watch) = &incoming.watch {
                channels.push(&watch.connection);
            }
        }
        if let Some(pending) = &self.pending_offer {
            channels.extend(pending.bootstrap.channel());
        }
        push_channel_interests(interests, channels);
        if let Some(agent) = &self.agent {
            if let Some(fd) = agent.readiness_fd() {
                interests.push((fd, Interest::Readable));
                if agent.wants_write() {
                    interests.push((fd, Interest::Writable));
                }
            }
        }
    }
    fn finalization_mode(&self) -> owned_provider::FinalizationMode {
        if self
            .incoming
            .values()
            .any(|incoming| incoming.adopted.is_some())
        {
            owned_provider::FinalizationMode::Keep
        } else {
            owned_provider::FinalizationMode::Empty
        }
    }
    fn accept_handoff(
        &mut self,
        handoff: Option<&super::recovery::RecoveryHandoff>,
    ) -> Result<(), String> {
        for incoming in self.incoming.values_mut() {
            if let Some((attempt, receipt)) = &incoming.adopted {
                let task = incoming
                    .closed
                    .as_mut()
                    .ok_or("The adopted data lost its held native stage.")?;
                if !task.adoption_matches(*attempt, receipt)? {
                    return Err("The adopted data changed before global handoff.".into());
                }
                let exact = task
                    .with_settled(|work| {
                        work.durable.as_ref().is_some_and(|durable| {
                            handoff.is_some_and(|handoff| handoff.stages().contains(durable))
                        })
                    })
                    .unwrap_or(false);
                if !exact {
                    return Err("The global recovery handoff omitted an adopted stage.".into());
                }
            }
        }
        // Actual native/storage jobs have settled; each retained stage is now
        // either disposed or covered by the exact opaque durable handoff.
        self.incoming.clear();
        self.agent.take();
        Ok(())
    }
    fn reject_offer(&mut self, metadata: &OfferMetadata, error: &str) {
        if let Some(agent) = self.agent.as_mut() {
            if agent.reject(metadata, error).is_err() {
                self.force = true;
            }
        }
    }
    fn poll_offer(&mut self, observer: &mut Observer) -> bool {
        let Some(pending) = self.pending_offer.as_mut() else {
            return false;
        };
        let mode = self
            .current
            .and_then(|request| self.modes.get_mut(&request));
        let Some(mode) = mode.filter(|mode| !pending.cancelled && !mode.ending && mode.ready)
        else {
            if pending.bootstrap.drain_stopped() || !pending.bootstrap.is_connecting() {
                self.pending_offer.take();
                return true;
            }
            return false;
        };
        let source_address = pending.metadata.source_address.clone();
        let destination_address = pending.metadata.destination_address.clone();
        match pending.bootstrap.poll_step(None, |connection| {
            Preparation::system(
                connection,
                mode.bluez.clone(),
                mode.binding.clone(),
                None,
                Some((source_address, destination_address)),
            )
        }) {
            Ok(BootstrapPoll::Waiting) => false,
            Ok(BootstrapPoll::Progressed) => true,
            Ok(BootstrapPoll::Ready(ready)) => {
                let (connection, preparation) = *ready;
                let pending = self.pending_offer.take().expect("resolved offer retained");
                let (Some(device), Some(serial)) = (preparation.device, mode.high.checked_add(1))
                else {
                    self.force = true;
                    return true;
                };
                let request = RequestId {
                    owner: mode.incoming_owner,
                    serial,
                };
                let result = self
                    .agent
                    .as_mut()
                    .expect("Agent retains exact pending offer")
                    .build_offer(
                        &pending.metadata,
                        request,
                        device.clone(),
                        &preparation.adapter_address,
                    );
                match result {
                    Ok(offer) => {
                        mode.high = serial;
                        observer.receive_requests.insert(request);
                        self.incoming.insert(
                            request,
                            IncomingNative {
                                destination: None,
                                preparation: None,
                                preparation_cleanup: None,
                                close: None,
                                closed: None,
                                terminal: None,
                                cleanup: None,
                                adopted: None,
                                authorized: false,
                                no_grant_reported: false,
                                provider_failed: false,
                                offer: offer.clone(),
                                metadata: pending.metadata,
                                watch: Some(DeviceWatch {
                                    connection,
                                    device,
                                    adapter_address: preparation.adapter_address,
                                }),
                                callback_ended: false,
                                end_notified: false,
                                invalidated: false,
                                grant_attempted: false,
                                finished: false,
                            },
                        );
                        receive_emit(observer, request, ReceiveDetail::Offer(offer));
                    }
                    Err(error) => self.reject_offer(&pending.metadata, &error),
                }
                true
            }
            Err(error) => {
                let pending = self
                    .pending_offer
                    .take()
                    .expect("failed admission retained");
                self.reject_offer(&pending.metadata, &error);
                true
            }
        }
    }
}

// Recovery owns only historical named custody and fresh directory grants.
// Nothing in this actor can connect to or launch a Bluetooth provider.
struct RecoveryNative {
    scan: Option<super::recovery::Scan>,
    rows: BTreeMap<recovered::Id, RecoveryRow>,
}
fn recovery_lock(
    native: &Mutex<RecoveryNative>,
) -> Result<std::sync::MutexGuard<'_, RecoveryNative>, String> {
    match native.try_lock() {
        Ok(held) => Ok(held),
        Err(TryLockError::WouldBlock) => Err("The recovery scanner is still working.".into()),
        Err(TryLockError::Poisoned(error)) => Ok(error.into_inner()),
    }
}
enum RecoveryRow {
    Quarantined {
        source: Box<super::recovery::Recovered>,
    },
    Closed {
        entry: Box<recovered::Entry>,
        task: Box<ClosedDataTask>,
        operation: Option<RequestId>,
        disposed: bool,
    },
}
struct RecoverySave {
    reply: Option<Receiver<Result<DirectoryLease, String>>>,
    directory: Option<Arc<DirectoryLease>>,
}
struct RecoveryActor {
    protocol: RecoveryClient,
    native: Arc<Mutex<RecoveryNative>>,
    scan_reply: Option<Receiver<Result<recovered::Inventory, String>>>,
    stream: VecDeque<RecoveryDetail>,
    saves: BTreeMap<RequestId, RecoverySave>,
    release: Option<NativeAttempt<super::recovery::ScanRelease>>,
    release_attempt: Option<u64>,
    cursor: Option<RequestId>,
    row_cursor: Option<recovered::Id>,
    scan_done: bool,
    released: bool,
}
impl ClosedDataTask {
    fn recovered(stage: owned_provider::ClosedStage, entry: &recovered::Entry) -> Self {
        let recovered::Data::Closed(data) = &entry.data else {
            unreachable!("native closed row")
        };
        let mut task = Self::new(stage);
        task.data = data.clone();
        task.with_settled(|work| work.bind_live_stage = false)
            .expect("new exclusive data slot");
        task
    }
    fn into_stage(self: Box<Self>) -> Result<owned_provider::ClosedStage, Box<Self>> {
        if self.busy() {
            return Err(self);
        }
        let Self {
            transfer,
            data,
            held,
            stopped,
            reply,
            reported,
            failure,
        } = *self;
        match Arc::try_unwrap(held) {
            Ok(work) => Ok(work
                .into_inner()
                .unwrap_or_else(|error| error.into_inner())
                .stage),
            Err(held) => Err(Box::new(Self {
                transfer,
                data,
                held,
                stopped,
                reply,
                reported,
                failure,
            })),
        }
    }
}
impl RecoveryActor {
    fn start(observer: &mut Observer) -> Self {
        let native = Arc::new(Mutex::new(RecoveryNative {
            scan: None,
            rows: BTreeMap::new(),
        }));
        let held = Arc::clone(&native);
        let request = observer.actor;
        let spawned = spawn_guarded(
            &observer.workers,
            "obex-recovery-scan",
            "Recovery inspection stopped; its held scan remains retained.",
            move || {
                let mut held = held.lock().unwrap_or_else(|error| error.into_inner());
                // Store the actual scanner before fallible inventory processing.
                held.scan = Some(super::recovery::scan_fixed().map_err(|error| error.to_string())?);
                let scan = held.scan.as_mut().expect("scan stored before inventory");
                let inventory = scan.inventory(request).map_err(|error| error.to_string())?;
                let entries: BTreeMap<_, _> = inventory
                    .entries
                    .iter()
                    .map(|entry| (entry.id, entry.clone()))
                    .collect();
                let sources: Vec<_> = scan
                    .scopes
                    .iter_mut()
                    .flat_map(|scope| scope.entries.drain(..))
                    .collect();
                for source in sources {
                    let id = source
                        .inventory_id()
                        .expect("native inventory assigned each held row");
                    let entry = entries[&id].clone();
                    let row = match source.into_closed() {
                        Ok(stage) => RecoveryRow::Closed {
                            task: Box::new(ClosedDataTask::recovered(stage, &entry)),
                            entry: Box::new(entry),
                            operation: None,
                            disposed: false,
                        },
                        Err(source) => RecoveryRow::Quarantined { source },
                    };
                    held.rows.insert(id, row);
                }
                Ok(inventory)
            },
        );
        let mut protocol = RecoveryClient::new(request);
        protocol
            .command(request, &RecoveryAction::Scan)
            .expect("fresh scan command");
        let mut actor = Self {
            protocol,
            native,
            scan_reply: None,
            stream: VecDeque::new(),
            saves: BTreeMap::new(),
            release: None,
            release_attempt: None,
            cursor: None,
            row_cursor: None,
            scan_done: false,
            released: false,
        };
        match spawned {
            Ok(reply) => actor.scan_reply = Some(reply),
            Err(error) => actor.stream.push_back(RecoveryDetail::Scanned(Err(format!(
                "Recovery inspection could not start: {error}"
            )))),
        }
        actor
    }
    fn emit(
        &mut self,
        observer: &mut Observer,
        request: RequestId,
        detail: RecoveryDetail,
    ) -> bool {
        if let Err(reason) = self.protocol.event(request, &detail) {
            observer.emit_for(observer.actor, Detail::ActorCleanupPending(reason));
            return false;
        }
        observer.emit_for(request, Detail::Recovery(detail));
        true
    }
    fn command(&mut self, observer: &mut Observer, request: RequestId, action: RecoveryAction) {
        if matches!(action, RecoveryAction::Scan) {
            observer.emit_for(
                observer.actor,
                Detail::ActorCleanupPending("The recovery scan is already admitted.".into()),
            );
            return;
        }
        if let Err(reason) = self.protocol.command(request, &action) {
            observer.emit_for(observer.actor, Detail::ActorCleanupPending(reason));
            return;
        }
        match action {
            RecoveryAction::PrepareSave {
                entry,
                directory,
                descriptor,
                ..
            } => {
                let parent = Arc::clone(&observer.parent);
                let expected = seeddesk_atomic_file::FileIdentity {
                    device: directory.device(),
                    inode: directory.inode(),
                };
                // Retain operation identity before spawning. The chooser File
                // stays at the Settings end until exact ACK or helper reap.
                self.saves.insert(
                    request,
                    RecoverySave {
                        reply: None,
                        directory: None,
                    },
                );
                let result = observer.workers.spawn("obex-recovery-directory", move || {
                    let file = parent.duplicate(descriptor)?;
                    DirectoryLease::from_held(file, expected, request.serial)
                        .map_err(|error| error.to_string())
                });
                match result {
                    Ok(reply) => {
                        self.saves.get_mut(&request).expect("retained Save").reply = Some(reply)
                    }
                    Err(error) => {
                        self.emit(
                            observer,
                            request,
                            RecoveryDetail::SavePreparationFailed {
                                entry,
                                reason: error.to_string(),
                            },
                        );
                    }
                }
            }
            RecoveryAction::AbandonSave { .. } => {} // poll drains the exact acquisition job first
            RecoveryAction::Publish { entry, destination } => {
                let directory = self
                    .saves
                    .get(&request)
                    .and_then(|save| save.directory.as_ref())
                    .cloned();
                let result = (|| -> Result<(), String> {
                    let directory =
                        directory.ok_or("The recovered Save lost its actual held directory.")?;
                    let mut native = recovery_lock(&self.native)?;
                    let RecoveryRow::Closed {
                        entry: actual,
                        task,
                        operation,
                        disposed,
                    } = native
                        .rows
                        .get_mut(&entry.id)
                        .ok_or("The held recovered row is missing.")?
                    else {
                        return Err("Unproved stream closure cannot be saved.".into());
                    };
                    if actual.as_ref() != entry.as_ref() || *disposed || operation.is_some() {
                        return Err("The recovered Save changed or reused its exact row.".into());
                    }
                    *operation = Some(request);
                    task.start(
                        &observer.workers,
                        StorageAction::Publish {
                            directory,
                            destination,
                        },
                    )
                })();
                if let Err(reason) = result {
                    self.emit(
                        observer,
                        request,
                        RecoveryDetail::Publication {
                            entry: entry.id,
                            result: NativePublication::Failed(reason),
                        },
                    );
                }
            }
            RecoveryAction::CancelPublication { entry } => {
                if let Ok(native) = recovery_lock(&self.native) {
                    if let Some(RecoveryRow::Closed {
                        task,
                        operation: Some(operation),
                        ..
                    }) = native.rows.get(&entry)
                    {
                        if *operation == request {
                            task.stop();
                        }
                    }
                }
            }
            RecoveryAction::Cleanup {
                entry,
                attempt,
                retain,
            } => {
                let result = (|| -> Result<(), String> {
                    let mut native = recovery_lock(&self.native)?;
                    let RecoveryRow::Closed {
                        entry: actual,
                        task,
                        operation,
                        disposed,
                    } = native
                        .rows
                        .get_mut(&entry.id)
                        .ok_or("The held recovered row is missing.")?
                    else {
                        return Err("An unproved closed stream cannot be discarded.".into());
                    };
                    if actual.as_ref() != entry.as_ref()
                        || *disposed
                        || operation.is_some_and(|id| id != request)
                    {
                        return Err(
                            "The recovery cleanup belongs to another exact row operation.".into(),
                        );
                    }
                    *operation = Some(request);
                    task.start(
                        &observer.workers,
                        StorageAction::Cleanup { attempt, retain },
                    )
                })();
                if let Err(reason) = result {
                    self.emit(
                        observer,
                        request,
                        RecoveryDetail::Cleanup {
                            entry: entry.id,
                            attempt,
                            retained: retain,
                            result: Err(reason),
                        },
                    );
                }
            }
            RecoveryAction::Release { attempt } => {
                self.release_attempt = Some(attempt);
                if let Some(release) = self.release.as_mut() {
                    release.retry();
                }
            }
            RecoveryAction::Scan => unreachable!("already scanned"),
        }
    }
    fn poll(&mut self, observer: &mut Observer) -> bool {
        let mut advanced = false;
        if let Some(result) = poll_receiver(
            &mut self.scan_reply,
            "Recovery inspection ended without confirmation; native custody remains held.",
        ) {
            match result {
                Ok(inventory) => {
                    self.stream.extend(
                        inventory
                            .entries
                            .into_iter()
                            .map(|entry| RecoveryDetail::Entry(Box::new(entry))),
                    );
                    self.stream
                        .extend(inventory.notices.into_iter().map(RecoveryDetail::Notice));
                    self.stream.push_back(RecoveryDetail::Scanned(Ok(())));
                }
                Err(reason) => self.stream.push_back(RecoveryDetail::Scanned(Err(reason))),
            }
            advanced = true;
        }
        for _ in 0..MAX_EVENTS {
            let Some(detail) = self.stream.pop_front() else {
                break;
            };
            self.scan_done |= matches!(detail, RecoveryDetail::Scanned(_));
            let released = matches!(&detail, RecoveryDetail::Released { result: Ok(()), .. });
            let accepted = self.emit(observer, observer.actor, detail);
            self.released |= released && accepted;
            advanced = true;
        }
        let requests = fair_requests(&self.saves, &mut self.cursor);
        for request in requests {
            let mut events = vec![];
            let operation = self
                .protocol
                .operations
                .get(&request)
                .expect("Save correlation retained");
            let entry = operation.entry;
            let save = self.saves.get_mut(&request).expect("actual Save retained");
            if let Some(result) = poll_receiver(
                &mut save.reply,
                "The selected-directory worker ended without an acquisition receipt.",
            ) {
                match result {
                    Ok(directory) => {
                        let identity = directory.identity().clone();
                        save.directory = Some(Arc::new(directory));
                        events.push(RecoveryDetail::DirectoryAcquired {
                            entry,
                            directory: identity.clone(),
                        });
                        if !operation.abandoning {
                            events.push(RecoveryDetail::Prepared {
                                entry,
                                destination: Destination {
                                    directory: identity,
                                    name: operation.name.clone().expect("approved filename"),
                                },
                            });
                        }
                    }
                    Err(reason) => {
                        events.push(RecoveryDetail::SavePreparationFailed { entry, reason });
                    }
                }
                advanced = true;
            }
            if operation.abandoning && save.reply.is_none() {
                // Drop this actual directory only after acquisition work ended.
                // Failure before acquisition leaves the original Settings pin
                // retained until exact helper reap; no false ACK is invented.
                self.saves.remove(&request);
                events.push(RecoveryDetail::SaveAbandoned {
                    entry,
                    result: Ok(()),
                });
                advanced = true;
            }
            for event in events {
                self.emit(observer, request, event);
            }
        }
        let mut results = Vec::new();
        if let Ok(mut native) = recovery_lock(&self.native) {
            let rows = fair_requests(&native.rows, &mut self.row_cursor);
            for id in rows {
                let row = native.rows.get_mut(&id).expect("retained recovery row");
                let RecoveryRow::Closed {
                    task,
                    operation,
                    disposed,
                    ..
                } = row
                else {
                    continue;
                };
                let Some(request) = *operation else {
                    continue;
                };
                if let Some(result) = task.poll() {
                    match result {
                        StorageResult::Publication(result) => results.push((
                            request,
                            RecoveryDetail::Publication {
                                entry: id,
                                result: result.into(),
                            },
                        )),
                        StorageResult::Cleanup {
                            attempt,
                            retain,
                            result,
                        } => {
                            if result.is_ok() {
                                *operation = None;
                                *disposed = !retain;
                            }
                            results.push((
                                request,
                                RecoveryDetail::Cleanup {
                                    entry: id,
                                    attempt,
                                    retained: retain,
                                    result,
                                },
                            ));
                        }
                        StorageResult::Kept { .. } => {
                            unreachable!("recovery never issues live Keep")
                        }
                    }
                    advanced = true;
                }
            }
        }
        for (request, result) in results {
            if matches!(&result, RecoveryDetail::Cleanup { result: Ok(()), .. }) {
                self.saves.remove(&request);
            }
            self.emit(observer, request, result);
        }
        advanced |= self.poll_release(observer);
        advanced
    }
    fn finish_release(
        &mut self,
        observer: &mut Observer,
        attempt: u64,
        result: Result<(), String>,
    ) {
        self.release_attempt = None;
        let ok = result.is_ok();
        let accepted = self.emit(
            observer,
            observer.actor,
            RecoveryDetail::Released { attempt, result },
        );
        self.released |= ok && accepted;
    }
    fn poll_release(&mut self, observer: &mut Observer) -> bool {
        let Some(attempt) = self.release_attempt else {
            return false;
        };
        if !self.scan_done
            || self.scan_reply.is_some()
            || !self.stream.is_empty()
            || !self.saves.is_empty()
        {
            return false;
        }
        if self.release.is_none() {
            let prepared = (|| -> Result<Option<super::recovery::ScanRelease>, String> {
                let mut native = recovery_lock(&self.native)?;
                if native.rows.values().any(|row| matches!(row, RecoveryRow::Closed { task, operation, .. } if task.busy() || operation.is_some())) { return Err("Recovery storage attempts are still held.".into()); }
                let retained: Vec<_> = native
                    .rows
                    .iter()
                    .filter_map(|(id, row)| {
                        (!matches!(row, RecoveryRow::Closed { disposed: true, .. })).then_some(*id)
                    })
                    .collect();
                if native.scan.is_none() {
                    if native.rows.is_empty() {
                        return Ok(None);
                    }
                    return Err("The native scan authority is missing; rows remain held.".into());
                }
                // Check all task Arc ownership before moving any row. No source
                // is dropped merely to see whether named custody still exists.
                for row in native.rows.values() {
                    if let RecoveryRow::Closed { task, .. } = row {
                        if Arc::strong_count(&task.held) != 1 {
                            return Err(
                                "A received-data worker still retains the exact recovered stage."
                                    .into(),
                            );
                        }
                    }
                }
                let mut rows = Vec::new();
                rows.try_reserve(native.rows.len()).map_err(|_| {
                    "There is not enough memory to retain the recovery-release batch."
                })?;
                for (id, row) in std::mem::take(&mut native.rows) {
                    rows.push(match row {
                        RecoveryRow::Quarantined { source } => {
                            super::recovery::ReleaseRow::Quarantined {
                                id,
                                source: *source,
                            }
                        }
                        RecoveryRow::Closed { task, .. } => super::recovery::ReleaseRow::Closed {
                            id,
                            source: task.into_stage().unwrap_or_else(|_| {
                                unreachable!("exclusive settled slot checked before move")
                            }),
                        },
                    });
                }
                let scan = native
                    .scan
                    .take()
                    .expect("scan retained until all rows moved");
                Ok(Some(scan.prepare_release(rows, retained)))
            })();
            match prepared {
                Ok(Some(job)) => self.release = Some(NativeAttempt::new(job)),
                Ok(None) => {
                    self.finish_release(observer, attempt, Ok(()));
                    return true;
                }
                Err(reason) => {
                    self.finish_release(observer, attempt, Err(reason));
                    return true;
                }
            }
        }
        let release = self
            .release
            .as_mut()
            .expect("native release retained before spawn");
        if let Err(reason) = release.start(
            &observer.workers,
            "obex-recovery-release",
            super::recovery::ScanRelease::run,
        ) {
            self.finish_release(observer, attempt, Err(reason));
            return true;
        }
        let Some(result) = release.poll() else {
            return false;
        };
        let result = result.and_then(|()| release.job.receipt());
        match result {
            Ok(receipt) => {
                self.release_attempt = None;
                self.release.take();
                // Stream the exact retained set in bounded turns as with the
                // inventory. No record-count limit enters a metadata frame.
                self.stream.extend(
                    receipt
                        .retained
                        .into_iter()
                        .map(|entry| RecoveryDetail::ReleaseRetained { attempt, entry }),
                );
                self.stream.push_back(RecoveryDetail::Released {
                    attempt,
                    result: Ok(()),
                });
            }
            Err(reason) => self.finish_release(observer, attempt, Err(reason)),
        }
        true
    }
    fn busy(&self) -> bool {
        self.scan_reply.is_some()
            || !self.stream.is_empty()
            || self.saves.values().any(|save| save.reply.is_some())
            || self.release.as_ref().is_some_and(NativeAttempt::running)
            || recovery_lock(&self.native).map_or(true, |native| {
                native
                    .rows
                    .values()
                    .any(|row| matches!(row, RecoveryRow::Closed { task, .. } if task.busy()))
            })
    }
}
fn run_recovery(observer: &mut Observer, workers: &RunWorkers) -> Result<(), String> {
    let mut actor = RecoveryActor::start(observer);
    loop {
        let mut advanced = actor.poll(observer);
        for _ in 0..MAX_EVENTS {
            let before = observer.received;
            if let Some((request, action)) = observer.command() {
                match action {
                    Action::Recovery(action) => actor.command(observer, request, action),
                    _ => observer.emit_for(
                        observer.actor,
                        Detail::ActorCleanupPending(
                            "Only recovery commands can enter this retained scan.".into(),
                        ),
                    ),
                }
            }
            if observer.received == before {
                break;
            }
            advanced = true;
        }
        observer.flush();
        if actor.released {
            // No provider observation exists for a scan-only process. Native
            // release already dropped every row/scan/job/directory capability.
            drop(actor);
            workers.clone().finish();
            observer.emit_for(observer.actor, Detail::ActorFinished);
            finish_output(observer);
            return Ok(());
        }
        if advanced {
            continue;
        }
        let mut interests = vec![];
        if observer.attached {
            interests.push((observer.input.input.as_fd(), Interest::Readable));
        }
        if observer.attached && observer.outbox.has_pending() {
            interests.push((observer.output.as_fd(), Interest::Writable));
        }
        // True IPC loss never fabricates release. The owning Settings guard
        // retains exact termination/reap authority while these caps stay held.
        let bound = reactor_wait_bound(actor.busy());
        if let Err(error) = wait::first_ready(&interests, &bound) {
            observer.emit_for(
                observer.actor,
                Detail::ActorCleanupPending(format!(
                    "Recovery wait failed; exact scan custody remains held: {error}"
                )),
            );
            let _ = wait::first_ready(&[], &wait::Forever);
        }
    }
}

struct SourceCleanup {
    source: Arc<Mutex<QueuedSource>>,
    request: RequestId,
    result: NativeResult,
    retry: bool,
    reply: Option<Receiver<Result<(), String>>>,
}
impl SourceCleanup {
    fn new(source: QueuedSource, result: NativeResult) -> Self {
        Self {
            request: source.request,
            source: Arc::new(Mutex::new(source)),
            result,
            retry: true,
            reply: None,
        }
    }
}

// Encoded IPC memory is bounded independently of admitted file count. Typed
// critical results remain pending until encoded/written; capacity is backpressure,
// never consent to detach, cancel, or forget an acquisition/cleanup receipt.
#[derive(Default)]
struct EventOutbox {
    pending: VecDeque<(RequestId, Detail)>,
    encoded: VecDeque<Vec<u8>>,
    offset: usize,
    serial: u64,
    written_bytes: u64,
}
impl EventOutbox {
    fn push(&mut self, request: RequestId, detail: Detail) {
        // Only the trailing disposable segment is eligible. Another request's
        // critical receipt is a global event-order barrier as well.
        for (id, previous) in self.pending.iter_mut().rev() {
            if !disposable_update(previous) {
                break;
            }
            if *id == request && disposable_update_matches(previous, &detail) {
                *previous = detail;
                return;
            }
        }
        self.pending.push_back((request, detail));
    }
    fn has_pending(&self) -> bool {
        !self.pending.is_empty() || !self.encoded.is_empty()
    }
    fn clear(&mut self) {
        self.pending.clear();
        self.encoded.clear();
        self.offset = 0;
    }
    fn fill(&mut self) -> Result<(), String> {
        while self.encoded.len() < MAX_EVENTS {
            let Some((request, detail)) = self.pending.front() else {
                break;
            };
            let serial = self
                .serial
                .checked_add(1)
                .ok_or("The helper update sequence ended.")?;
            let frame = encode_frame(&Event {
                version: VERSION,
                request: *request,
                serial,
                detail: detail.clone(),
            })?;
            self.encoded.push_back(frame);
            self.pending.pop_front();
            self.serial = serial;
        }
        Ok(())
    }
    fn flush(&mut self, output: &mut impl Write) -> Result<(), String> {
        self.fill()?;
        // A fair nonblocking turn, independent of the pending logical count.
        for _ in 0..MAX_EVENTS {
            let Some(bytes) = self.encoded.front() else {
                break;
            };
            match output.write(&bytes[self.offset..]) {
                Ok(0) => return Err("The helper observer closed its metadata pipe.".into()),
                Ok(count) => {
                    self.offset += count;
                    self.written_bytes = self.written_bytes.saturating_add(count as u64);
                    if self.offset == bytes.len() {
                        self.encoded.pop_front();
                        self.offset = 0;
                        self.fill()?;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(())
    }
}
fn disposable_update(detail: &Detail) -> bool {
    matches!(
        detail,
        Detail::Progress { .. }
            | Detail::Receive(ReceiveDetail::Progress { .. })
            | Detail::CleanupPending(_)
            | Detail::ActorCleanupPending(_)
    )
}
fn disposable_update_matches(previous: &Detail, next: &Detail) -> bool {
    match (previous, next) {
        (Detail::Progress { transfer: old, .. }, Detail::Progress { transfer: new, .. }) => {
            old == new
        }
        (
            Detail::Receive(ReceiveDetail::Progress { transfer: old, .. }),
            Detail::Receive(ReceiveDetail::Progress { transfer: new, .. }),
        ) => old == new,
        (Detail::CleanupPending(_), Detail::CleanupPending(_))
        | (Detail::ActorCleanupPending(_), Detail::ActorCleanupPending(_)) => true,
        _ => false,
    }
}

struct Observer {
    parent: Arc<source::ParentDescriptors>,
    workers: RunWorkers,
    admissions: VecDeque<SourceAdmission>,
    input: FrameReader<File>,
    output: File,
    actor: RequestId,
    received: u64,
    outbox: EventOutbox,
    attached: bool,
    recovery_only: bool,
    admitted_high: u64,
    sources: VecDeque<QueuedSource>,
    cleanup: VecDeque<SourceCleanup>,
    active: std::collections::BTreeSet<RequestId>,
    receive_requests: std::collections::BTreeSet<RequestId>,
    provider: Option<ProviderId>,
    provider_scope: Option<ProviderScope>,
    // ONE native launch job. Its partial resources never become a second
    // provider or an owner-less success path after failure/cancellation.
    provider_launch: Option<NativeAttempt<owned_provider::ExchangeLaunch>>,
    launch_binding: Option<ServiceBinding>,
    launch_failure: Option<String>,
    launch_ready: bool,
    launch_waiting_cleanup: bool,
}

impl Observer {
    fn request_provider(&mut self, binding: &ServiceBinding) -> Result<bool, String> {
        self.request_provider_using(binding, owned_provider::prepare_exchange)
    }

    fn request_provider_using(
        &mut self,
        binding: &ServiceBinding,
        prepare: impl FnOnce(
            RequestId,
            ServiceBinding,
        ) -> Result<owned_provider::ExchangeLaunch, String>,
    ) -> Result<bool, String> {
        if self.recovery_only
            || !binding.valid()
            || self
                .launch_binding
                .as_ref()
                .is_some_and(|old| old != binding)
        {
            return Err("The selected Bluetooth binding belongs to another exchange.".into());
        }
        if let Some(reason) = &self.launch_failure {
            return Err(reason.clone());
        }
        if self.launch_ready {
            return Ok(true);
        }
        if self.provider_launch.is_none() {
            let job = prepare(self.actor, binding.clone())?;
            self.launch_binding = Some(binding.clone());
            self.provider_launch = Some(NativeAttempt::new(job));
        }
        Ok(false)
    }

    fn cancel_provider_launch(&mut self) {
        if let Some(attempt) = &self.provider_launch {
            attempt.job.cancel();
        }
    }

    fn retry_provider_launch_cleanup(&mut self) {
        if let Some(attempt) = self.provider_launch.as_mut() {
            attempt.retry();
            self.launch_waiting_cleanup = false;
        }
    }

    fn poll_provider_launch(
        &mut self,
        provider: &mut Option<owned_provider::OwnedProvider>,
    ) -> bool {
        if self.launch_waiting_cleanup {
            return false;
        }
        let Some(attempt) = self.provider_launch.as_mut() else {
            return false;
        };
        let mut advanced = false;
        match attempt.start(
            &self.workers,
            "obex-launch",
            owned_provider::ExchangeLaunch::run,
        ) {
            Ok(started) => advanced |= started,
            Err(reason) => {
                // No worker was created, but keep the same pure job. Its
                // cancelled run can be retried without a second acquisition.
                attempt.job.cancel();
                attempt.result = Some(Err(reason));
            }
        }
        let Some(result) = attempt.poll() else {
            return advanced;
        };
        // Err is not permission to discard the job. It may own pre-owner
        // scaffold/locks; take itself enforces their exact cleanup receipt.
        match attempt.job.take() {
            Err(reason) => {
                self.launch_failure
                    .get_or_insert_with(|| result.err().unwrap_or_else(|| reason.clone()));
                self.launch_waiting_cleanup = true;
                self.emit_for(self.actor, Detail::ActorCleanupPending(reason));
            }
            Ok(outcome) => self.adopt_provider_launch_outcome(provider, outcome),
        }
        true
    }

    fn adopt_provider_launch_outcome(
        &mut self,
        provider: &mut Option<owned_provider::OwnedProvider>,
        outcome: owned_provider::LaunchOutcome,
    ) {
        let (owner, failure) = match outcome {
            owned_provider::LaunchOutcome::Ready(owner) => (Some(owner), None),
            owned_provider::LaunchOutcome::Failed { owner, reason } => (owner, Some(reason)),
        };
        // Adopt every actual owner BEFORE fallible announcement. A
        // failed partial owner enters ordinary stop/finalization.
        *provider = owner;
        self.provider_launch.take();
        self.launch_failure = failure;
        self.launch_ready = self.launch_failure.is_none();
        if let Some(owner) = provider.as_ref() {
            if let Ok(identity) = owner.provider_id() {
                if let Err(reason) = self.announce_owner_scope(owner, identity) {
                    self.launch_failure = Some(reason);
                    self.launch_ready = false;
                }
            } else if self.launch_ready {
                self.launch_failure = Some("The ready provider has no verified identity.".into());
                self.launch_ready = false;
            }
        }
    }

    fn emit_for(&mut self, request: RequestId, detail: Detail) {
        if let Detail::Provider(provider) = &detail {
            self.provider = Some(provider.clone());
        }
        if let Detail::ProviderScope(scope) = &detail {
            self.provider = Some(scope.provider.clone());
        }

        if !self.attached {
            return;
        }
        self.outbox.push(request, detail);
        self.flush();
    }

    fn announce_owner_scope(
        &mut self,
        owned: &owned_provider::OwnedProvider,
        provider: ProviderId,
    ) -> Result<(), String> {
        let native = owned.diagnostic_identity();
        self.announce_scope(ProviderScope {
            actor: native.launch,
            provider,
            device: native.scope.device,
            inode: native.scope.inode,
        })
    }

    fn announce_scope(&mut self, scope: ProviderScope) -> Result<(), String> {
        if !scope.valid(self.actor)
            || self
                .provider_scope
                .as_ref()
                .is_some_and(|old| old != &scope)
        {
            return Err("The owned provider changed its actual launch or recovery scope.".into());
        }
        if self.provider_scope.is_none() {
            self.provider_scope = Some(scope.clone());
            self.emit_for(self.actor, Detail::ProviderScope(scope));
        }
        Ok(())
    }

    fn detach(&mut self) {
        self.attached = false;
        self.outbox.clear();
    }
    fn flush(&mut self) {
        if self.attached && self.outbox.flush(&mut self.output).is_err() {
            self.detach();
        }
    }

    fn admit(
        &mut self,
        request: RequestId,
        device: DeviceId,
        binding: ServiceBinding,
        admission: Admission,
    ) {
        if !request.valid()
            || request.owner != self.actor.owner
            || request.serial <= self.admitted_high
        {
            self.emit_for(
                request,
                Detail::Refused("The source request is stale or belongs to another helper.".into()),
            );
            return;
        }
        self.admitted_high = request.serial;
        if !valid_send_binding(&device, &binding) {
            self.emit_for(
                request,
                Detail::Finished(native_failed(
                    "The selected Bluetooth device is no longer valid.",
                )),
            );
            return;
        }
        let parent = Arc::clone(&self.parent);
        match self.workers.spawn("obex-source", move || {
            Lease::admit(&parent, admission, request.serial)
        }) {
            Ok(reply) => self.admissions.push_back(SourceAdmission {
                request,
                device,
                binding,
                reply,
                stopped: false,
            }),
            Err(error) => self.emit_for(
                request,
                Detail::Finished(native_failed(format!(
                    "The selected-file worker could not start: {error}"
                ))),
            ),
        }
    }

    fn poll_admissions(&mut self) -> bool {
        let mut advanced = false;
        // Round-robin metadata fairness, never a file count limit.
        for _ in 0..self.admissions.len().min(MAX_EVENTS) {
            let pending = self
                .admissions
                .pop_front()
                .expect("counted source admission");
            let result = match pending.reply.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => {
                    self.admissions.push_back(pending);
                    continue;
                }
                Err(TryRecvError::Disconnected) => {
                    Err("The selected-file worker ended without an acquisition receipt.".into())
                }
            };
            advanced = true;
            match result {
                Ok(lease) => {
                    self.emit_for(
                        pending.request,
                        Detail::Admitted {
                            source: lease.identity().clone(),
                            send_unavailable: source::SEND_UNAVAILABLE.into(),
                            receive_unavailable: source::RECEIVE_UNAVAILABLE.into(),
                        },
                    );
                    let source = QueuedSource {
                        request: pending.request,
                        device: pending.device,
                        binding: pending.binding,
                        lease: HeldSource::new(lease),
                    };
                    if pending.stopped || !self.attached {
                        let result = NativeResult::Cancelled { transferred: 0 };
                        self.emit_for(pending.request, Detail::Settling(result.clone()));
                        self.cleanup.push_back(SourceCleanup::new(source, result));
                    } else {
                        self.sources.push_back(source);
                    }
                }
                Err(error) => {
                    self.emit_for(pending.request, Detail::Finished(native_failed(error)))
                }
            }
        }
        advanced
    }

    fn poll_cleanup(&mut self) {
        for _ in 0..self.cleanup.len().min(MAX_EVENTS) {
            let mut item = self.cleanup.pop_front().expect("counted source cleanup");
            if item.reply.is_some() {
                let Some(result) = poll_receiver(
                    &mut item.reply,
                    "The source cleanup worker ended without confirmation; file custody remains held.",
                ) else {
                    self.cleanup.push_back(item);
                    continue;
                };
                match result {
                    Ok(()) => {
                        self.emit_for(item.request, Detail::Finished(item.result));
                        continue;
                    }
                    Err(error) => {
                        self.emit_for(item.request, Detail::CleanupPending(error));
                        item.retry = false;
                    }
                }
            }
            if item.retry {
                let source = Arc::clone(&item.source);
                match spawn_guarded(
                    &self.workers,
                    "obex-source-clean",
                    "Source cleanup stopped unexpectedly; all capabilities remain retained.",
                    move || {
                        source
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .lease
                            .cleanup_worker()
                    },
                ) {
                    Ok(reply) => item.reply = Some(reply),
                    Err(error) => {
                        self.emit_for(
                            item.request,
                            Detail::CleanupPending(format!(
                                "Source cleanup could not start: {error}"
                            )),
                        );
                        item.retry = false;
                    }
                }
            }
            self.cleanup.push_back(item);
        }
    }

    fn retry_sources(&mut self) {
        for item in &mut self.cleanup {
            item.retry = true;
        }
    }

    fn command(&mut self) -> Option<(RequestId, Action)> {
        self.poll_cleanup();
        if !self.attached {
            return None;
        }
        let command = match self.input.read::<Command>(Duration::ZERO) {
            Ok(Frame::Item(command))
                if command.version == VERSION
                    && command.request.valid()
                    && (command.request.owner == self.actor.owner
                        || self.receive_requests.contains(&command.request))
                    && self.received.checked_add(1) == Some(command.serial) =>
            {
                command
            }
            Ok(Frame::Pending) => return None,
            _ => {
                self.detach();
                return None;
            }
        };
        self.received = command.serial;
        let recovery_command = matches!(&command.action, Action::Recovery(_));
        if !matches!(&command.action, Action::Detach) && recovery_command != self.recovery_only {
            self.emit_for(
                self.actor,
                Detail::ActorCleanupPending(
                    "The command belongs to another helper actor kind.".into(),
                ),
            );
            return None;
        }
        match command.action {
            Action::Start {
                device,
                binding,
                source,
            } => {
                self.admit(command.request, device, binding, source);
                None
            }
            Action::Receive(action) => Some((command.request, Action::Receive(action))),
            Action::Recovery(action) => Some((command.request, Action::Recovery(action))),
            Action::Detach => {
                self.detach();
                None
            }
            Action::Stop { transfer } => {
                if transfer.is_none() {
                    if let Some(pending) = self
                        .admissions
                        .iter_mut()
                        .find(|pending| pending.request == command.request)
                    {
                        pending.stopped = true;
                        self.emit_for(command.request, Detail::StopRequested);
                        return None;
                    }
                    if let Some(index) = self
                        .sources
                        .iter()
                        .position(|source| source.request == command.request)
                    {
                        let source = self.sources.remove(index).expect("queued exact source");
                        let result = NativeResult::Cancelled { transferred: 0 };
                        self.emit_for(command.request, Detail::StopRequested);
                        self.emit_for(command.request, Detail::Settling(result.clone()));
                        self.cleanup.push_back(SourceCleanup::new(source, result));
                        self.poll_cleanup();
                        return None;
                    }
                }
                if self.active.contains(&command.request) {
                    Some((command.request, Action::Stop { transfer }))
                } else {
                    None
                }
            }
            Action::RetryCleanup => {
                for item in &mut self.cleanup {
                    if item.request == command.request {
                        item.retry = true;
                    }
                }
                self.poll_cleanup();
                if self.active.contains(&command.request)
                    || self.receive_requests.contains(&command.request)
                    || command.request == self.actor
                {
                    Some((command.request, Action::RetryCleanup))
                } else {
                    None
                }
            }
            action if self.active.contains(&command.request) => Some((command.request, action)),
            _ => {
                self.emit_for(
                    command.request,
                    Detail::Refused(
                        "This file has not reached its provider authorization step.".into(),
                    ),
                );
                None
            }
        }
    }
}

struct ActiveSend {
    source: QueuedSource,
    callbacks: VecDeque<Message>,
    system: ChannelBootstrap,
    private: ChannelBootstrap,
    verification: Option<SourceVerification>,
    watch: Option<DeviceWatch>,
    connection: Option<Channel>,
    gate: Option<AdmissionGate>,
    state: Option<SendState>,
    result: Option<NativeResult>,
}

fn native_failed(reason: impl Into<String>) -> NativeResult {
    NativeResult::Failed {
        transferred: 0,
        reason: Failure::Provider(reason.into()),
    }
}

fn provider_lost() -> NativeResult {
    NativeResult::Failed {
        transferred: 0,
        reason: Failure::ProviderLost,
    }
}

fn emit_native(
    observer: &mut Observer,
    lease: &HeldSource,
    state: &mut SendState,
    verification: &mut Option<SourceVerification>,
    detail: Detail,
) {
    if let Detail::Settling(result @ NativeResult::Complete { .. }) = detail {
        match lease.verify(&observer.workers, VerificationKind::Complete(result)) {
            Ok(task) => *verification = Some(task),
            Err(error) => {
                let result = NativeResult::Failed {
                    transferred: state.progress.transferred,
                    reason: Failure::Provider(error),
                };
                state.outcome = Some(result.clone());
                observer.emit_for(state.request, Detail::Settling(result));
            }
        }
    } else {
        observer.emit_for(state.request, detail);
    }
}

impl ActiveSend {
    fn new(source: QueuedSource) -> Self {
        Self {
            source,
            callbacks: VecDeque::new(),
            system: ChannelBootstrap::default(),
            private: ChannelBootstrap::default(),
            verification: None,
            watch: None,
            connection: None,
            gate: None,
            state: None,
            result: None,
        }
    }
    fn fail_before_start(&mut self, observer: &mut Observer, result: NativeResult) {
        if self.result.is_none() {
            observer.emit_for(self.source.request, Detail::Settling(result.clone()));
            self.result = Some(result);
        }
        for task in [&self.system.connect, &self.private.connect]
            .into_iter()
            .flatten()
        {
            task.stop();
        }
        self.connection.take();
        self.private.prep.take();
        self.system.prep.take();
        self.watch.take();
        self.gate.take();
    }
    fn command(&mut self, observer: &mut Observer, action: Action) {
        match action {
            Action::Begin { provider, source } if self.state.is_none() && self.result.is_none() => {
                let authorization = self
                    .gate
                    .as_ref()
                    .and_then(|gate| gate.authorize(&provider, &source));
                let Some(authorization) = authorization else {
                    observer.emit_for(
                        self.source.request,
                        Detail::Refused(
                            "This Begin does not match the prepared source and provider.".into(),
                        ),
                    );
                    return;
                };
                if self.verification.is_some() {
                    observer.emit_for(
                        self.source.request,
                        Detail::Refused("The selected source is already being checked.".into()),
                    );
                    return;
                }
                match self
                    .source
                    .lease
                    .verify(&observer.workers, VerificationKind::Begin(authorization))
                {
                    Ok(task) => self.verification = Some(task),
                    Err(error) => self.fail_before_start(observer, native_failed(error)),
                }
            }

            Action::Stop { transfer } => {
                if let Some(state) = self.state.as_mut() {
                    let was_stopping = state.stopping;
                    state.stop(transfer.as_ref());
                    if state.stopping && !was_stopping && state.outcome.is_none() {
                        if let Some(connection) = self.connection.as_mut() {
                            let end_stream = state.revoked_output(connection.discard_pending());
                            if end_stream {
                                self.connection.take();
                                self.callbacks.clear();
                            }
                        }
                    }
                } else if self.result.is_none() && transfer.is_none() {
                    observer.emit_for(self.source.request, Detail::StopRequested);
                    self.fail_before_start(observer, NativeResult::Cancelled { transferred: 0 });
                }
            }
            Action::RetryCleanup => {
                if let Some(state) = self.state.as_mut() {
                    state.cleanup_failed = false;
                    state.cleanup();
                }
            }
            _ => observer.emit_for(
                self.source.request,
                Detail::Refused(
                    "This command is not valid for the exact outgoing operation.".into(),
                ),
            ),
        }
    }

    fn has_bootstrap_work(&self) -> bool {
        self.system.is_connecting() || self.private.is_connecting() || self.verification.is_some()
    }

    fn poll_verification(&mut self, observer: &mut Observer) -> bool {
        let Some(result) = self
            .verification
            .as_ref()
            .and_then(SourceVerification::poll)
        else {
            return false;
        };
        let task = self
            .verification
            .take()
            .expect("retained source verification");
        if self.result.is_some() {
            return true;
        }
        match task.kind {
            VerificationKind::Begin(authorization) => match result {
                Ok(()) => {
                    let Some(watch) = self.watch.as_ref() else {
                        self.fail_before_start(
                            observer,
                            native_failed("The selected device watch ended before admission."),
                        );
                        return true;
                    };
                    let Some(alias) = self.source.lease.provider_path().to_str() else {
                        self.fail_before_start(
                            observer,
                            native_failed("The source alias is not a provider filename."),
                        );
                        return true;
                    };
                    self.state = Some(SendState::new(
                        self.source.request,
                        authorization,
                        self.source.device.clone(),
                        alias.into(),
                        watch.adapter_address.clone(),
                    ));
                    self.gate = None;
                }
                Err(error) => self.fail_before_start(observer, native_failed(error)),
            },
            VerificationKind::Complete(reported) => {
                let state = self
                    .state
                    .as_mut()
                    .expect("native state retained during source check");
                let result = match result {
                    Ok(()) => reported,
                    Err(error) => NativeResult::Failed {
                        transferred: state.progress.transferred,
                        reason: Failure::Provider(error),
                    },
                };
                state.outcome = Some(result.clone());
                observer.emit_for(state.request, Detail::Settling(result));
            }
        }
        true
    }

    /// One bounded dispatch step; true means work progressed, not success.
    /// The caller polls receive/IPC between operations and broadcasts any
    /// forced owned-provider reap to every operation sharing that provider.
    fn step(
        &mut self,
        observer: &mut Observer,
        provider: &mut Option<owned_provider::OwnedProvider>,
        workers: &RunWorkers,
    ) -> (bool, bool) {
        let checked = self.poll_verification(observer);
        if self.result.is_some() {
            let mut advanced = checked;
            advanced |= self.system.drain_stopped();
            advanced |= self.private.drain_stopped();
            return (advanced, false);
        }
        if self.state.is_none() {
            if !observer.attached {
                self.fail_before_start(
                    observer,
                    native_failed("Observation ended before domain authorization."),
                );
                return (true, false);
            }
            if let Some(error) = self.source.lease.admission_error() {
                self.fail_before_start(observer, native_failed(error.to_owned()));
                return (true, false);
            }
            if self.watch.is_none() {
                match self
                    .system
                    .poll_step(Some((workers, ConnectRoute::System)), |connection| {
                        Preparation::system(
                            connection,
                            self.source.device.bluez.clone(),
                            self.source.binding.clone(),
                            Some(self.source.device.clone()),
                            None,
                        )
                    }) {
                    Ok(BootstrapPoll::Waiting) => return (false, false),
                    Ok(BootstrapPoll::Progressed) => return (true, false),
                    Ok(BootstrapPoll::Ready(ready)) => {
                        let (connection, preparation) = *ready;
                        self.watch = Some(DeviceWatch {
                            connection,
                            device: self.source.device.clone(),
                            adapter_address: preparation.adapter_address,
                        });
                        return (true, false);
                    }
                    Err(error) => {
                        self.fail_before_start(observer, native_failed(error));
                        return (true, false);
                    }
                }
            }
        }
        if self
            .watch
            .as_mut()
            .is_some_and(|watch| watch.invalidated().unwrap_or(true))
        {
            if let Some(state) = self.state.as_mut() {
                state.owner_replaced();
            } else {
                self.fail_before_start(observer, provider_lost());
                return (true, false);
            }
        }
        if self.state.is_none() && self.connection.is_none() {
            let mut route = None;
            let mut identity = None;
            if self.private.prep.is_none() {
                match observer.request_provider(&self.source.binding) {
                    Ok(true) => {}
                    Ok(false) => return (checked, false),
                    Err(error) => {
                        self.fail_before_start(observer, native_failed(error));
                        return (true, false);
                    }
                }
                let prepared = provider
                    .as_ref()
                    .ok_or_else(|| "Missing retained owned provider.".to_owned())
                    .and_then(|owned| {
                        let id = owned.provider_id()?;
                        observer.announce_owner_scope(owned, id.clone())?;
                        let next_route = if self.private.connect.is_none() {
                            Some((
                                workers,
                                ConnectRoute::Owned(owned.trusted_route().map_err(|_| {
                                    "The owned Bluetooth route remains unavailable.".to_owned()
                                })?),
                            ))
                        } else {
                            None
                        };
                        Ok((id, next_route))
                    });
                match prepared {
                    Ok((id, next_route)) => {
                        identity = Some(id);
                        route = next_route;
                    }
                    Err(error) => {
                        self.fail_before_start(observer, native_failed(error));
                        return (true, false);
                    }
                }
            }
            match self.private.poll_step(route, |connection| {
                Preparation::provider(connection, identity.expect("provider identity retained"))
            }) {
                Ok(BootstrapPoll::Waiting) => return (false, false),
                Ok(BootstrapPoll::Progressed) => return (true, false),
                Ok(BootstrapPoll::Ready(ready)) => {
                    let (connection, preparation) = *ready;
                    let identity = preparation.peer;
                    let Some(owned) = provider.as_ref() else {
                        self.fail_before_start(
                            observer,
                            native_failed("The owned provider guard is missing."),
                        );
                        return (true, false);
                    };
                    if let Err(error) = observer.announce_owner_scope(owned, identity.clone()) {
                        self.fail_before_start(observer, native_failed(error));
                        return (true, false);
                    }
                    self.gate = Some(AdmissionGate {
                        provider: identity.clone(),
                        source: self.source.lease.identity().clone(),
                    });
                    self.connection = Some(connection);
                    observer.emit_for(self.source.request, Detail::Provider(identity));
                    return (true, false);
                }
                Err(error) => {
                    self.fail_before_start(observer, native_failed(error));
                    return (true, false);
                }
            }
        }
        let Some(state) = self.state.as_mut() else {
            let Some(connection) = self.connection.as_mut() else {
                return (false, false);
            };
            if let Err(error) = connection.flush() {
                self.fail_before_start(observer, native_failed(error.to_string()));
                return (true, false);
            }
            match connection.receive() {
                Ok(messages) => {
                    let progress = !messages.is_empty();
                    let identity = &self.gate.as_ref().expect("prepared gate").provider;
                    if admission_changed(&messages, SERVICE, identity, None) {
                        self.fail_before_start(observer, provider_lost());
                    }
                    return (progress, false);
                }
                Err(error) => {
                    self.fail_before_start(observer, native_failed(error.to_string()));
                    return (true, false);
                }
            }
        };
        if state.outcome.is_some()
            && state
                .pending
                .values()
                .any(|kind| matches!(kind, Pending::Create | Pending::Session | Pending::Send))
        {
            // Owner loss or another terminal refusal can revoke a queued
            // start too. Cleanup calls cannot coexist with these unresolved
            // resource-creating serials; never retract a RemoveSession.
            if let Some(connection) = self.connection.as_mut() {
                if state.revoked_output(connection.discard_pending()) {
                    self.connection.take();
                    self.callbacks.clear();
                }
            }
        }
        if state
            .control_since
            .is_some_and(|since| since.elapsed() >= CONTROL_BUDGET)
        {
            state.control_timeout();
        }
        let mut progress = checked;
        if let Some(work) = state.work.pop_front() {
            progress = true;
            match work {
                Work::Event(detail) => emit_native(
                    observer,
                    &self.source.lease,
                    state,
                    &mut self.verification,
                    *detail,
                ),
                Work::Call(kind, call) if !state.uncertain && !state.provider_disconnected => {
                    let connection = self
                        .connection
                        .as_mut()
                        .expect("native connection retained");
                    if let Err(error) = connection.flush() {
                        state.transport_failed(error.to_string());
                    } else if connection.wants_write() {
                        // Retain the exact call, without allocating a serial,
                        // until pending transport metadata has drained.
                        state.work.push_front(Work::Call(kind, call));
                        progress = false;
                    } else {
                        match connection.send(call) {
                            Ok(serial) => {
                                state.pending.insert(serial, kind);
                            }
                            Err(error) => state.transport_failed(error.to_string()),
                        }
                    }
                }
                Work::Call(_, _) => {}
            }
        }
        if !state.uncertain && !state.provider_disconnected && !state.settled {
            let connection = self
                .connection
                .as_mut()
                .expect("native connection retained");
            if let Err(error) = connection.flush() {
                state.transport_failed(error.to_string());
            } else if !connection.wants_write() {
                // At most one Channel fair turn (32 messages) is retained.
                // Dispatch pauses while a reply's bytes remain queued; no
                // output-capacity error can silently lose a decoded callback.
                if self.callbacks.is_empty() {
                    match connection.receive() {
                        Ok(messages) => self.callbacks.extend(messages),
                        Err(error) => state.transport_failed(error.to_string()),
                    }
                }
                if let Some(message) = self.callbacks.pop_front() {
                    progress = true;
                    if message.kind == MESSAGE_TYPE_METHOD_CALL {
                        if message.expects_reply()
                            && connection
                                .send(Message::error_to(
                                    &message,
                                    "org.freedesktop.DBus.Error.UnknownMethod",
                                    "This send connection exports no methods.",
                                ))
                                .is_err()
                        {
                            state.transport_failed("The native send connection stopped answering.");
                        }
                    } else {
                        state.observe(message);
                    }
                }
            }
        }

        let force = state.uncertain || state.provider_disconnected;
        if state.settled {
            self.drain_settled_work(observer);
            return (progress || checked, false);
        }
        (progress, force)
    }

    fn drain_settled_work(&mut self, observer: &mut Observer) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        while let Some(work) = state.work.pop_front() {
            if let Work::Event(detail) = work {
                emit_native(
                    observer,
                    &self.source.lease,
                    state,
                    &mut self.verification,
                    *detail,
                );
            }
        }
        if self.verification.is_none() {
            self.result = state.outcome.clone();
        }
        self.connection.take();
        self.watch.take();
    }

    /// Invoke only after the single actor-owned provider reports exact reap.
    /// Preserve a terminal result already observed; never manufacture Cancelled.
    fn provider_reaped(&mut self, observer: &mut Observer) {
        if self.state.is_some() {
            self.drain_settled_work(observer);
            self.private.prep.take();
            self.system.prep.take();
            self.gate.take();
        } else if self.result.is_none() {
            self.fail_before_start(observer, provider_lost());
        }
    }
}

fn broadcast_provider_reaped<'a>(states: impl IntoIterator<Item = &'a mut SendState>) {
    for state in states {
        state.process_ended();
    }
}

/// Inspection never reaches the exchange reactor or any provider constructor.
/// It duplicates and validates the same held parent source as Lease::admit,
/// observes process context, then closes the duplicate before final accounting.
fn inspect_source(
    parent: &source::ParentDescriptors,
    request: RequestId,
    admission: Admission,
    mut emit: impl FnMut(Detail) -> Result<(), String>,
) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    match parent.acquire(&admission) {
        Ok(file) => {
            let metadata = file.metadata().map_err(|e| e.to_string())?;
            emit(Detail::Admitted {
                source: SourceId {
                    lease: request.serial,
                    device: metadata.dev(),
                    inode: metadata.ino(),
                    display_name: admission.display_name,
                    size: Some(metadata.len()),
                },
                send_unavailable: source::SEND_UNAVAILABLE.into(),
                receive_unavailable: source::RECEIVE_UNAVAILABLE.into(),
            })?;
            let context = serde_json::json!({
                "build_identity": seeddesk_app_storage::build_identity::build_id(),
                "settings": source::actual_parent().map(super::diagnostic::process_sample),
                "helper": super::diagnostic::process_sample(std::process::id()),
            });
            drop(file);
            emit(Detail::SourceInspected { context })?;
        }
        Err(reason) => emit(Detail::Finished(native_failed(reason)))?,
    }
    emit(Detail::ProviderSettled(ProviderSettlement {
        actor: request,
        provider: None,
        profile: ProfileFinalization::NotAcquired,
    }))?;
    emit(Detail::ActorFinished)
}

/// The entrypoint owns stdio and every native resource. There is one retained
/// provider, with independently polled session state for every admitted send.
/// No fixed file/device/thread count or payload size is used as a work cap.
pub(super) fn run() -> Result<(), String> {
    let parent = Arc::new(source::ParentDescriptors::open()?);
    let input = File::from(
        io::stdin()
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| e.to_string())?,
    );
    let output = File::from(
        io::stdout()
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| e.to_string())?,
    );
    nonblocking(&input)?;
    nonblocking(&output)?;
    let mut input = FrameReader::new(input);
    let first: Command = match input.read(IO_BUDGET)? {
        Frame::Item(command) => command,
        _ => return Err("The file helper received no operation.".into()),
    };
    if first.version != VERSION || !first.request.valid() || first.serial != 1 {
        return Err("The file helper received an invalid initial request.".into());
    }
    let initial = match first.action {
        Action::InspectSource { source } => {
            let mut serial = 0;
            let mut output = output;
            return inspect_source(&parent, first.request, source, |detail| {
                serial += 1;
                write_bounded(
                    &mut output,
                    &encode_frame(&Event {
                        version: VERSION,
                        request: first.request,
                        serial,
                        detail,
                    })?,
                )
            });
        }
        action => action,
    };
    if !matches!(
        &initial,
        Action::Start { .. }
            | Action::Receive(ReceiveAction::Prepare { .. })
            | Action::Recovery(RecoveryAction::Scan)
    ) {
        return Err(
            "The helper must start with an exact outgoing source or receive-directory preparation."
                .into(),
        );
    }
    let workers = RunWorkers::default();
    let mut observer = Observer {
        parent,
        workers: workers.clone(),
        admissions: VecDeque::new(),
        input,
        output,
        actor: first.request,
        received: 1,
        outbox: EventOutbox::default(),
        attached: true,
        recovery_only: matches!(&initial, Action::Recovery(RecoveryAction::Scan)),
        admitted_high: 0,
        sources: VecDeque::new(),
        cleanup: VecDeque::new(),
        active: Default::default(),
        receive_requests: Default::default(),
        provider: None,
        provider_scope: None,
        provider_launch: None,
        launch_binding: None,
        launch_failure: None,
        launch_ready: false,
        launch_waiting_cleanup: false,
    };
    let runtime = std::path::PathBuf::from(format!("/run/user/{}", source::account_uid()?));
    let changes = wait::Changes::of(&runtime).map_err(|e| e.to_string())?;
    if matches!(initial, Action::Recovery(RecoveryAction::Scan)) {
        return run_recovery(&mut observer, &workers);
    }
    let mut receive = ReceiveActor::default();
    match initial {
        Action::Start {
            device,
            binding,
            source,
        } => observer.admit(first.request, device, binding, source),
        Action::Receive(action) => receive.command(&mut observer, first.request, action),
        _ => unreachable!("checked initial preparation"),
    }
    let mut provider: Option<owned_provider::OwnedProvider> = None;
    let mut sends = BTreeMap::<RequestId, ActiveSend>::new();
    let mut force_pending = false;
    let mut force_retry = true;
    let mut retired = false;
    let mut provider_receipt: Option<ProviderSettlement> = None;
    let mut stop: Option<NativeAttempt<owned_provider::ProviderStop>> = None;
    let mut reaped: Option<owned_provider::ProviderReaped> = None;
    let mut finalization: Option<NativeAttempt<owned_provider::ProviderFinalization>> = None;
    let mut finalization_retry = true;
    loop {
        let mut progress = observer.poll_admissions();
        // A per-turn metadata dispatch budget provides fairness, never an
        // admission or source-count cap. Every admitted descriptor stays held.
        for _ in 0..MAX_EVENTS {
            let before = observer.received;
            if let Some((request, action)) = observer.command() {
                if matches!(action, Action::RetryCleanup) {
                    observer.retry_provider_launch_cleanup();
                    force_retry = true;
                    finalization_retry = true;
                    if let Some(attempt) = stop.as_mut() {
                        attempt.retry();
                    }
                    if let Some(attempt) = finalization.as_mut() {
                        attempt.retry();
                    }
                }
                match action {
                    Action::Receive(action) => receive.command(&mut observer, request, action),
                    Action::Recovery(_) => observer.emit_for(
                        observer.actor,
                        Detail::ActorCleanupPending(
                            "Recovery cannot enter a live Bluetooth exchange helper.".into(),
                        ),
                    ),
                    Action::RetryCleanup if receive.incoming.contains_key(&request) => {
                        receive.retry(request)
                    }
                    action => {
                        if let Some(send) = sends.get_mut(&request) {
                            send.command(&mut observer, action);
                        }
                    }
                }
            }
            if observer.received == before {
                break;
            }
            progress = true;
        }
        if let Some(source) = observer.sources.pop_front() {
            observer.active.insert(source.request);
            let mut send = ActiveSend::new(source);
            if retired || force_pending {
                send.fail_before_start(&mut observer, provider_lost());
            }
            sends.insert(send.source.request, send);
            progress = true;
        }
        if observer.launch_ready && !retired && !force_pending {
            if let Some(owned) = provider.as_mut() {
                if let Err(reason) = owned.poll_admission() {
                    observer.launch_ready = false;
                    observer.launch_failure = Some(reason.clone());
                    observer.emit_for(observer.actor, Detail::ActorCleanupPending(reason));
                    (force_pending, force_retry, retired) = (true, true, true);
                }
            }
        }
        progress |= receive.poll(&mut observer, &mut provider, retired);
        progress |= receive.poll_storage(&mut observer, &mut provider, reaped.as_ref());
        if receive.force && reaped.is_none() {
            (force_pending, force_retry, retired) = (true, true, true);
            receive.force = false;
        }
        if !force_pending {
            let requests: Vec<_> = sends.keys().copied().collect();
            for request in requests {
                let (advanced, force) = sends.get_mut(&request).expect("retained operation").step(
                    &mut observer,
                    &mut provider,
                    &workers,
                );
                progress |= advanced;
                if force {
                    (force_pending, force_retry, retired) = (true, true, true);
                    break;
                }
            }
        }
        if observer.provider_launch.is_some() {
            let demand = !observer.admissions.is_empty()
                || !observer.sources.is_empty()
                || sends.values().any(|send| send.result.is_none())
                || receive
                    .modes
                    .values()
                    .any(|mode| !mode.ending && !mode.ended && !mode.failed);
            if !observer.attached || !demand || retired {
                observer.cancel_provider_launch();
                retired = true;
            }
            progress |= observer.poll_provider_launch(&mut provider);
        }
        if let Some(reason) = observer.launch_failure.clone() {
            // Waiting sends never handed a path/session to the provider. Give
            // them the actual constructor/refusal reason while keeping native
            // launch/owner cleanup global. A stopped result is never replaced.
            for send in sends
                .values_mut()
                .filter(|send| send.state.is_none() && send.result.is_none())
            {
                send.fail_before_start(&mut observer, native_failed(reason.clone()));
                progress = true;
            }
        }
        if observer.launch_failure.is_some() && provider.is_some() && reaped.is_none() {
            force_pending = true;
            retired = true;
        }
        if force_pending && force_retry && observer.provider_launch.is_none() {
            if let Some(owned) = provider.as_mut() {
                if stop.is_none() {
                    // Retire exact Agent I/O before native reap work can start.
                    let prepared = if let Some(agent) = receive.agent.as_mut() {
                        agent.prepare_shutdown(owned)
                    } else {
                        Ok(owned.prepare_shutdown())
                    };
                    match prepared {
                        Ok(job) => stop = Some(NativeAttempt::new(job)),
                        Err(error) => {
                            observer.emit_for(observer.actor, Detail::ActorCleanupPending(error));
                            force_retry = false;
                            continue;
                        }
                    }
                }
                let attempt = stop.as_mut().expect("native stop retained before spawn");
                match attempt.start(&workers, "obex-stop", owned_provider::ProviderStop::run) {
                    Ok(started) => progress |= started,
                    Err(error) => {
                        observer.emit_for(observer.actor, Detail::ActorCleanupPending(error));
                        force_retry = false;
                    }
                }
                if let Some(result) = attempt.poll() {
                    match result.and_then(|()| owned.accept_shutdown(&attempt.job)) {
                        Ok(receipt) => {
                            reaped = Some(receipt);
                            broadcast_provider_reaped(
                                sends.values_mut().filter_map(|send| send.state.as_mut()),
                            );
                            for send in sends.values_mut() {
                                send.provider_reaped(&mut observer);
                            }
                            force_pending = false;
                            if let Some(receipt) = reaped.as_ref() {
                                receive.reconcile_reaped(&mut observer, owned, receipt);
                            }
                            progress = true;
                        }
                        Err(error) => {
                            observer.emit_for(observer.actor, Detail::ActorCleanupPending(error));
                            force_retry = false;
                        }
                    }
                }
            } else {
                observer.emit_for(
                    observer.actor,
                    Detail::ActorCleanupPending(
                        "The exact owned provider guard is missing; cleanup is unconfirmed.".into(),
                    ),
                );
                force_retry = false;
            }
        }
        let finished: Vec<_> = sends
            .iter()
            .filter_map(|(request, send)| {
                (!send.has_bootstrap_work() && send.result.is_some()).then_some(*request)
            })
            .collect();
        for request in finished {
            let send = sends.remove(&request).expect("finished source retained");
            observer.active.remove(&request);
            observer.cleanup.push_back(SourceCleanup::new(
                send.source,
                send.result.expect("native result"),
            ));
            progress = true;
        }
        observer.poll_cleanup();
        observer.flush();
        if sends.is_empty()
            && observer.sources.is_empty()
            && observer.admissions.is_empty()
            && observer.cleanup.is_empty()
            && !receive.has_work()
            && observer.provider_launch.is_none()
            && !force_pending
        {
            if let Some(owned) = provider.as_mut() {
                retired = true;
                if reaped.is_none() {
                    force_pending = true;
                    force_retry = true;
                    continue;
                }
                if finalization_retry {
                    if finalization.is_none() {
                        match owned.prepare_finalization(receive.finalization_mode()) {
                            Ok(job) => finalization = Some(NativeAttempt::new(job)),
                            Err(error) => {
                                observer
                                    .emit_for(observer.actor, Detail::ActorCleanupPending(error));
                                finalization_retry = false;
                            }
                        }
                    }
                    if let Some(attempt) = finalization.as_mut() {
                        match attempt.start(
                            &workers,
                            "obex-finalize",
                            owned_provider::ProviderFinalization::run,
                        ) {
                            Ok(started) => progress |= started,
                            Err(error) => {
                                observer
                                    .emit_for(observer.actor, Detail::ActorCleanupPending(error));
                                finalization_retry = false;
                            }
                        }
                        if let Some(result) = attempt.poll() {
                            match result
                                .and_then(|()| owned.accept_finalization(&attempt.job))
                                .and_then(|handoff| {
                                    receive.accept_handoff(handoff.as_ref())?;
                                    owned.terminal_observation(observer.actor)
                                }) {
                                Ok(receipt) => {
                                    if receipt.provider != observer.provider {
                                        return Err(
                                            "The owned provider changed before final accounting."
                                                .into(),
                                        );
                                    }
                                    // Release the accepted finalization job (which holds LaunchSpec
                                    // and the recovery scope lease) before terminal bookkeeping or
                                    // an arbitrarily backpressured output drain.
                                    release_finalized_owner(&mut finalization, &mut provider);
                                    provider_receipt = Some(receipt);
                                    progress = true;
                                }
                                Err(error) => {
                                    observer.emit_for(
                                        observer.actor,
                                        Detail::ActorCleanupPending(error),
                                    );
                                    finalization_retry = false;
                                }
                            }
                        }
                    }
                }
            }
            if provider.is_none() && observer.cleanup.is_empty() {
                // A write is not an admission. Commands not yet read cannot
                // be falsely acknowledged or release their parent's File.
                let before = observer.received;
                if let Some((request, Action::Receive(action))) = observer.command() {
                    receive.command(&mut observer, request, action);
                }
                if observer.received != before {
                    continue;
                }
                // No guard was constructed on the current prelaunch refusal
                // path. Every constructed native guard supplies its own exact
                // terminal observation after process/storage settlement.
                let receipt = provider_receipt.take().unwrap_or(ProviderSettlement {
                    actor: observer.actor,
                    provider: None,
                    profile: ProfileFinalization::NotAcquired,
                });
                workers.finish();
                observer.emit_for(observer.actor, Detail::ProviderSettled(receipt));
                observer.emit_for(observer.actor, Detail::ActorFinished);
                finish_output(&mut observer);
                return Ok(());
            }
        }
        if progress {
            continue;
        }
        let mut interests = vec![(changes.as_fd(), Interest::Readable)];
        if observer.attached {
            interests.push((observer.input.input.as_fd(), Interest::Readable));
        }
        if observer.outbox.has_pending() {
            interests.push((observer.output.as_fd(), Interest::Writable));
        }
        for send in sends.values() {
            push_channel_interests(
                &mut interests,
                [
                    send.system.channel(),
                    send.private.channel(),
                    send.watch.as_ref().map(|watch| &watch.connection),
                    send.connection.as_ref(),
                ]
                .into_iter()
                .flatten(),
            );
        }
        receive.interests(&mut interests);
        let active = receive.has_work()
            || (!sends.is_empty() && !force_pending)
            || !observer.admissions.is_empty()
            || observer.cleanup.iter().any(|item| item.reply.is_some())
            || observer
                .provider_launch
                .as_ref()
                .is_some_and(NativeAttempt::running)
            || stop.as_ref().is_some_and(NativeAttempt::running)
            || finalization.as_ref().is_some_and(NativeAttempt::running);
        let bound = reactor_wait_bound(active);
        match wait::first_ready(&interests, &bound) {
            Ok(Some(0)) => {
                let _ = changes.forget();
                observer.retry_sources();
                force_retry = true;
                finalization_retry = true;
                if let Some(attempt) = stop.as_mut() {
                    attempt.retry();
                }
                if let Some(attempt) = finalization.as_mut() {
                    attempt.retry();
                }
            }
            Ok(_) => {}
            Err(error) => {
                observer.emit_for(
                    observer.actor,
                    Detail::ActorCleanupPending(format!(
                        "The helper wait failed; native cleanup is retained: {error}"
                    )),
                );
                // Fail closed, retaining capabilities. No manufactured finish.
                let _ = wait::first_ready(&[], &wait::Forever);
            }
        }
    }
}

fn finish_output(observer: &mut Observer) {
    while observer.attached && observer.outbox.has_pending() {
        observer.flush();
        if !observer.outbox.has_pending() {
            break;
        }
        // Final native work is settled. A slow live reader is backpressure,
        // not loss of authority; only actual pipe error/owner termination ends it.
        if wait::ready(&observer.output, Interest::Writable, &wait::Forever).is_err() {
            observer.detach();
        }
    }
}

#[cfg(test)]
#[path = "helper_tests.rs"]
mod tests;
