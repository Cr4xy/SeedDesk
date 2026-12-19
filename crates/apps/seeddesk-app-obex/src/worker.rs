//! One finite Settings worker owns the domain model and one native helper.
//! Snapshots describe that owner; they never recreate its file or bus leases.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File as ReadFile;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
#[cfg(test)]
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::Duration;

use seeddesk_app_services::file_question::{SelectionKind, SelectionReceipt};
use seeddesk_app_services::obex_protocol::{
    self as protocol, domain, recovered, Destination, DeviceId, DirectoryId, Failure, File,
    IncomingOffer, Outcome, Phase, Progress, ProviderId, ProviderSettlement, ReceiveConsent,
    Request, RequestId, Snapshot, SourceId, TransferId,
};
use seeddesk_app_services::owned_work::{
    retire, Completion, CompletionToken, OwnedWorkSlot, RunWorkers, WorkerReply,
};

use super::{helper, source, ServiceBinding};

const TURN: Duration = Duration::from_millis(100);
// Metadata fairness only; admitted source count and file size stay uncapped.
const DISPATCH_TURN: usize = 32;
const IPC_UNCONFIRMED: &str = "The file helper stopped. Bluetooth service, session and private file cleanup could not be confirmed.";
const RECOVERY_UNCONFIRMED: &str =
    "The kept-file helper stopped. Its storage cleanup could not be confirmed.";

/// Preparation/admission observations only. An entry is not a domain transfer
/// until the actual helper-held source and provider have been accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub request: RequestId,
    pub device: DeviceId,
    pub display_name: String,
    pub source_pinned: bool,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingReceive {
    pub request: RequestId,
    pub bluez: ProviderId,
    pub incoming_owner: u64,
    pub directory: Option<DirectoryId>,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRecovery {
    pub request: RequestId,
    pub entry: recovered::Id,
    pub directory: Option<DirectoryId>,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub snapshot: Snapshot,
    pub pending: Vec<Pending>,
    pub pending_receive: Vec<PendingReceive>,
    pub pending_recovery: Vec<PendingRecovery>,
    pub recovery_unavailable: Option<String>,
    pub notice: Option<crate::service_locale::MessageValue>,
    pub send_unavailable: Option<String>,
    pub receive_unavailable: Option<String>,
    pub actor_cleanup: Option<String>,
    /// Exact retained actor with retryable global cleanup. Incoming close or
    /// adoption errors alone do not identify an actor-global retry request.
    pub actor_cleanup_request: Option<RequestId>,
    /// Exact incoming ledgers which can retry close or custody adoption on the
    /// retained helper. Model outcomes alone never supply a retry target.
    pub receive_cleanup_requests: Vec<RequestId>,
}

struct ChosenSend {
    request: RequestId,
    device: DeviceId,
    binding: ServiceBinding,
    selection: SelectionReceipt,
    file: ReadFile,
    name: String,
}

struct ChosenReceive {
    request: RequestId,
    bluez: ProviderId,
    binding: ServiceBinding,
    selection: SelectionReceipt,
    file: ReadFile,
    incoming_owner: u64,
}

struct ChosenInspection {
    request: RequestId,
    selection: SelectionReceipt,
    file: ReadFile,
}

struct ChosenRecovery {
    request: RequestId,
    file: ReadFile,
}

enum Intent {
    Inspect(ChosenInspection),
    Selected(Box<ChosenSend>),
    Receive(Box<ChosenReceive>),
    RecoveryScan(RequestId),
    RecoverySave(ChosenRecovery),
    RecoveryDiscard {
        request: RequestId,
        entry: recovered::Id,
    },
    Request(Box<Request>),
    StopForClose,
}

fn take_metadata_turn(queue: &mut VecDeque<Intent>) -> VecDeque<Intent> {
    let count = queue.len().min(DISPATCH_TURN);
    queue.drain(..count).collect()
}

fn restore_metadata_turn(queue: &mut VecDeque<Intent>, mut deferred: VecDeque<Intent>) {
    // Controls arriving during a turn must still pass deferred metadata.
    let count = queue.iter().take_while(|intent| is_control(intent)).count();
    let mut controls: VecDeque<_> = queue.drain(..count).collect();
    deferred.append(queue);
    controls.append(&mut deferred);
    *queue = controls;
}

fn is_control(intent: &Intent) -> bool {
    matches!(intent, Intent::Request(_) | Intent::StopForClose)
}

fn enqueue_control(queue: &mut VecDeque<Intent>, request: Request) {
    let at = queue
        .iter()
        .position(|intent| !is_control(intent))
        .unwrap_or(queue.len());
    queue.insert(at, Intent::Request(Box::new(request)));
}

// Only unpublished, rejected chooser files use shared destructor retirement.
// Process ownership always stays with this run's finite actor worker.
struct UnpublishedFile(Option<ReadFile>);
impl Drop for UnpublishedFile {
    fn drop(&mut self) {
        if let Some(file) = self.0.take() {
            retire(file);
        }
    }
}

struct NativeFile {
    // None is an inspection-only source: it cannot produce a domain Send.
    device: Option<DeviceId>,
    inspection: Option<serde_json::Value>,
    admission: source::Admission,
    source: Option<SourceId>,
    provider: Option<ProviderId>,
    bound: Option<TransferId>,
    domain_admitted: bool,
    stopped: bool,
    result: Option<helper::NativeResult>,
    cleanup: Option<domain::CleanupId>,
    finished: bool,
    problem: Option<String>,
}

struct Actor {
    request: RequestId,
    serial: u64,
    provider: Option<ProviderId>,
    cleanup_error: Option<String>,
    settlement: Option<ProviderSettlement>,
    scope: Option<helper::ProviderScope>,
}

impl Actor {
    fn new(request: RequestId) -> Self {
        Self {
            request,
            serial: 0,
            provider: None,
            cleanup_error: None,
            settlement: None,
            scope: None,
        }
    }
}

struct NativeReceive {
    selection: SelectionReceipt,
    bluez: ProviderId,
    incoming_owner: u64,
    directory: Option<DirectoryId>,
    consent: Option<ReceiveConsent>,
    domain_admitted: bool,
    ready: bool,
    stopped: bool,
    end_pending: bool,
    end_result: Option<Result<(), String>>,
    unregister_waiting: bool,
    ended: bool,
    high: u64,
    problem: Option<String>,
}

struct NativeIncoming {
    offer: IncomingOffer,
    domain_admitted: bool,
    cleanup: Option<(domain::CleanupId, bool)>,
    release_pending: bool,
    authorized: bool,
    close_error: Option<String>,
    keep: Option<domain::CleanupId>,
    adoption: Option<(domain::CleanupId, protocol::RetainedDataReceipt)>,
    adoption_pending: bool,
    adoption_error: Option<String>,
    finished: bool,
}

struct NativeRecovery {
    scan: RequestId,
    entries: BTreeMap<recovered::Id, recovered::Entry>,
    notices: Vec<String>,
    scanned: bool,
    release_waiting: Option<domain::CleanupId>,
    release: Option<domain::CleanupId>,
    retained: BTreeSet<recovered::Id>,
    released: bool,
}

struct RecoveryOperation {
    entry: recovered::Id,
    selection: Option<SelectionReceipt>,
    name: Option<String>,
    directory: Option<DirectoryId>,
    destination: Option<Destination>,
    published_to_helper: bool,
    domain_admitted: bool,
    stopped: bool,
    abandoning: bool,
    finished: bool,
    cleanup: Option<(domain::CleanupId, bool)>,
    problem: Option<String>,
}

impl RecoveryOperation {
    fn new(
        entry: recovered::Id,
        selection: Option<SelectionReceipt>,
        name: Option<String>,
    ) -> Self {
        Self {
            entry,
            selection,
            name,
            directory: None,
            destination: None,
            published_to_helper: false,
            domain_admitted: false,
            stopped: false,
            abandoning: false,
            finished: false,
            cleanup: None,
            problem: None,
        }
    }
}

struct Engine {
    model: domain::Model,
    support: domain::Support,
    files: BTreeMap<RequestId, NativeFile>,
    preparing: BTreeMap<RequestId, Pending>,
    checking: Option<RequestId>,
    preparing_receive: BTreeMap<RequestId, PendingReceive>,
    receiving: BTreeMap<RequestId, NativeReceive>,
    incoming: BTreeMap<RequestId, NativeIncoming>,
    used_incoming_owners: BTreeSet<u64>,
    recovery_unavailable: Option<String>,
    pending_scan: Option<RequestId>,
    recovery: Option<NativeRecovery>,
    recovery_operations: BTreeMap<RequestId, RecoveryOperation>,
    actor: Option<Actor>,
    notice: Option<crate::service_locale::MessageValue>,
    failed: bool,
    closing: bool,
}

struct Shared {
    engine: Engine,
    queue: VecDeque<Intent>,
    cancelled: BTreeSet<RequestId>,
    wake: Arc<seeddesk_app_services::wait::Wake>,
    running: bool,
    closing: bool,
    notify: Arc<dyn Fn() + Send + Sync>,
}

struct Finished {
    view: View,
    completion: Completion,
}

/// Keep on the Settings run owner and pass it the run's retained workers.
/// Construction starts no thread, process, timer, service or receive agent.
pub struct Controller {
    owner: u64,
    next: u64,
    shared: Arc<Mutex<Shared>>,
    workers: RunWorkers,
    work: OwnedWorkSlot<Finished>,
    visible: View,
    close_withdrawn: bool,
}

impl Controller {
    pub fn new(owner: u64, workers: RunWorkers) -> Result<Self, String> {
        Self::with_wake(owner, workers, Arc::new(|| {}))
    }
    pub fn with_wake(
        owner: u64,
        workers: RunWorkers,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        if owner == 0 {
            return Err("The file transfer owner is invalid.".into());
        }
        let engine = Engine::on_request();
        let visible = engine.view();
        let wake =
            Arc::new(seeddesk_app_services::wait::Wake::new().map_err(|error| error.to_string())?);
        Ok(Self {
            owner,
            next: 0,
            shared: Arc::new(Mutex::new(Shared {
                engine,
                queue: VecDeque::new(),
                cancelled: BTreeSet::new(),
                wake,
                notify,
                running: false,
                closing: false,
            })),
            workers,
            work: OwnedWorkSlot::default(),
            visible,
            close_withdrawn: false,
        })
    }

    /// A path-only chooser cannot authorize the previously chosen object.
    /// Use send_selected with the shared chooser's actual held File.
    #[cfg(test)]
    pub fn send_chosen(
        &mut self,
        _device: DeviceId,
        _path: PathBuf,
        _approved_name: String,
    ) -> Result<RequestId, String> {
        Err("File sending needs the chosen file's exact identity from the shared file chooser. A path alone cannot identify that choice.".into())
    }

    /// Legacy metadata cannot substitute for a chooser-held file or the
    /// selected system-bus binding, even after provider visibility is proven.
    #[cfg(test)]
    pub fn send(
        &mut self,
        _device: DeviceId,
        _path: PathBuf,
        _expected_device: u64,
        _expected_inode: u64,
        _approved_name: String,
    ) -> Result<RequestId, String> {
        Err(
            "File sending needs the actual chosen file and selected Bluetooth service binding."
                .into(),
        )
    }

    fn admit_request(
        &mut self,
        reserve: bool,
        exhausted: &str,
        validate: impl FnOnce(&Engine) -> Result<(), String>,
        commit: impl FnOnce(&mut Engine, RequestId) -> Intent,
    ) -> Result<RequestId, String> {
        let mut shared = lock(&self.shared);
        if shared.closing {
            return Err("File transfer is closing.".into());
        }
        validate(&shared.engine)?;
        self.next = self.next.checked_add(1).ok_or(exhausted)?;
        let request = RequestId {
            owner: self.owner,
            serial: self.next,
        };
        if reserve {
            // Reserve in intent order, before helper readiness can arrive in a
            // different order. This token carries no source or provider authority.
            shared
                .engine
                .model
                .reserve_request(request)
                .map_err(refusal)?;
        }
        let intent = commit(&mut shared.engine, request);
        shared.queue.push_back(intent);
        let wake = unlock_wake(shared);
        self.start();
        let _ = wake.wake();
        Ok(request)
    }

    /// Consumes the file returned by SelectedFiles::into_opened. Its receipt
    /// describes identity; the File carries the actual selected authority.
    /// No original pathname is reopened, including after rename or unlink.
    pub fn send_selected(
        &mut self,
        device: DeviceId,
        binding: ServiceBinding,
        selection: SelectionReceipt,
        file: ReadFile,
        approved_name: String,
    ) -> Result<RequestId, String> {
        let mut file = UnpublishedFile(Some(file));
        self.poll();
        if !device.valid()
            || !binding.valid()
            || binding.owner != device.bluez.unique_owner
            || selection.kind() != SelectionKind::File
            || !protocol::valid_file_name(&approved_name)
        {
            return Err(
                "Choose an available Bluetooth device and a regular file with an approved name."
                    .into(),
            );
        }
        self.admit_request(
            true,
            "This file transfer owner has no request identities left.",
            |engine| engine.check_exchange_ready(&engine.support.send_unavailable),
            |engine, request| {
                engine.preparing.insert(
                    request,
                    Pending {
                        request,
                        device: device.clone(),
                        display_name: approved_name.clone(),
                        source_pinned: false,
                        problem: None,
                    },
                );
                Intent::Selected(Box::new(ChosenSend {
                    request,
                    device,
                    binding,
                    selection,
                    file: file.0.take().expect("unpublished chosen file"),
                    name: approved_name,
                }))
            },
        )
    }

    /// Explicit normal-window inspection. Never enters domain admission or
    /// asks the native helper to construct a Bluetooth provider or alias.
    pub fn inspect_selected(
        &mut self,
        selection: SelectionReceipt,
        file: ReadFile,
    ) -> Result<RequestId, String> {
        let mut file = UnpublishedFile(Some(file));
        self.poll();
        if self.busy() || selection.kind() != SelectionKind::File {
            return Err("Finish the current file work before checking a regular file.".into());
        }
        self.admit_request(
            false,
            "No file check identities remain.",
            |_| Ok(()),
            |engine, request| {
                engine.checking = Some(request);
                engine.notice = Some(crate::service_locale::deferred(
                    "Checking file access. No data will be sent.",
                    &[],
                ));
                Intent::Inspect(ChosenInspection {
                    request,
                    selection,
                    file: file.0.take().expect("unpublished chosen file"),
                })
            },
        )
    }

    /// Consumes an actual chooser-held directory. The incoming owner is a
    /// distinct identity allocated by the run owner, never derived by addition.
    pub fn receive_selected(
        &mut self,
        bluez: ProviderId,
        binding: ServiceBinding,
        selection: SelectionReceipt,
        file: ReadFile,
        incoming_owner: u64,
    ) -> Result<RequestId, String> {
        let mut file = UnpublishedFile(Some(file));
        self.poll();
        if !bluez.valid()
            || !binding.valid()
            || binding.owner != bluez.unique_owner
            || selection.kind() != SelectionKind::Directory
            || incoming_owner == 0
            || incoming_owner == self.owner
        {
            return Err("Choose a held directory and an exact Bluetooth service binding and incoming owner.".into());
        }
        self.admit_request(
            true,
            "The receive request identities are exhausted.",
            |engine| {
                engine.check_exchange_ready(&engine.support.receive_unavailable)?;
                if !engine.preparing_receive.is_empty()
                    || engine.receiving.values().any(|mode| !mode.ended)
                    || engine.used_incoming_owners.contains(&incoming_owner)
                {
                    return Err(
                        "Receive preparation is already active or its incoming owner was reused."
                            .into(),
                    );
                }
                Ok(())
            },
            |engine, request| {
                engine.used_incoming_owners.insert(incoming_owner);
                engine.preparing_receive.insert(
                    request,
                    PendingReceive {
                        request,
                        bluez: bluez.clone(),
                        incoming_owner,
                        directory: None,
                        problem: None,
                    },
                );
                Intent::Receive(Box::new(ChosenReceive {
                    request,
                    bluez,
                    binding,
                    selection,
                    file: file.0.take().expect("chosen directory"),
                    incoming_owner,
                }))
            },
        )
    }

    /// Discovers only native-held records below the fixed recovery base.
    /// No historical provider, pathname or receive consent is reinstated.
    pub fn discover_recovered(&mut self) -> Result<RequestId, String> {
        self.poll();
        self.admit_request(
            true,
            "The recovery request identities are exhausted.",
            |engine| {
                if let Some(reason) = &engine.recovery_unavailable {
                    return Err(reason.clone());
                }
                if engine.pending_scan.is_some()
                    || engine
                        .model
                        .snapshot()
                        .recovered
                        .scans
                        .iter()
                        .any(|scan| scan.phase != recovered::ScanPhase::Released)
                {
                    return Err(
                        "A kept-file scan still owns its files or unfinished cleanup.".into(),
                    );
                }
                Ok(())
            },
            |engine, request| {
                engine.pending_scan = Some(request);
                Intent::RecoveryScan(request)
            },
        )
    }

    pub fn save_recovered_selected(
        &mut self,
        entry: recovered::Id,
        selection: SelectionReceipt,
        file: ReadFile,
        approved_name: String,
    ) -> Result<RequestId, String> {
        let mut file = UnpublishedFile(Some(file));
        self.poll();
        if selection.kind() != SelectionKind::Directory
            || !protocol::valid_received_name(&approved_name)
        {
            return Err("Choose a held directory and an approved name for the kept file.".into());
        }
        self.admit_request(
            true,
            "The recovery request identities are exhausted.",
            |engine| engine.recovery_available(entry),
            |engine, request| {
                engine.recovery_operations.insert(
                    request,
                    RecoveryOperation::new(entry, Some(selection), Some(approved_name)),
                );
                Intent::RecoverySave(ChosenRecovery {
                    request,
                    file: file.0.take().expect("held recovery directory"),
                })
            },
        )
    }

    pub fn discard_recovered(&mut self, entry: recovered::Id) -> Result<RequestId, String> {
        self.poll();
        self.admit_request(
            true,
            "The recovery request identities are exhausted.",
            |engine| engine.recovery_available(entry),
            |engine, request| {
                engine
                    .recovery_operations
                    .insert(request, RecoveryOperation::new(entry, None, None));
                // New admissions retain intent order; only existing-work controls pass
                // metadata. The helper has its own monotonic admission ledger.
                Intent::RecoveryDiscard { request, entry }
            },
        )
    }

    /// Queues a domain request; a worker refusal is reported by the next
    /// snapshot. SourceId from a caller is never accepted as a file capability.
    pub fn request(&mut self, request: Request) -> Result<(), String> {
        self.poll();
        if matches!(&request, Request::Send { .. }) {
            return Err("Choose the actual source file before sending it.".into());
        }
        if let Request::Recovery(recovery) = &request {
            if matches!(
                recovery,
                recovered::Request::Scan { .. }
                    | recovered::Request::Save { .. }
                    | recovered::Request::Discard { .. }
            ) {
                return Err("Use the held kept-file and chosen-directory admission.".into());
            }
        }
        if !matches!(
            &request,
            Request::Stop { .. }
                | Request::StopStarting { .. }
                | Request::RetryCleanup { .. }
                | Request::Acknowledge { .. }
                | Request::AcknowledgeProvider { .. }
                | Request::DisableReceive { .. }
                | Request::Approve { .. }
                | Request::Refuse { .. }
                | Request::SaveReceivedData { .. }
                | Request::DiscardReceivedData { .. }
                | Request::KeepReceivedData { .. }
                | Request::RetryReceiveCleanup { .. }
                | Request::Recovery(_)
        ) {
            return Err(source::RECEIVE_UNAVAILABLE.into());
        }
        let mut shared = lock(&self.shared);
        if shared.closing && !close_control(&request) {
            return Err("File transfer is closing.".into());
        }
        let stopping = match &request {
            Request::StopStarting { request } => Some(*request),
            Request::Recovery(recovered::Request::Stop { operation }) => Some(*operation),
            _ => None,
        };
        if let Some(request) = stopping {
            // Record revocation before a concurrently returned Provider or
            // Prepared event can start admission. Native retirement stays on
            // the worker, in the exact command/receipt ledger.
            shared.engine.mark_stop_before_admission(request);
        }
        if let Request::StopStarting { request } = &request {
            if shared.engine.pending_scan == Some(*request)
                || shared
                    .engine
                    .recovery_operations
                    .get(request)
                    .is_some_and(|op| {
                        !op.published_to_helper && !op.domain_admitted && !op.finished
                    })
            {
                shared.cancelled.insert(*request);
                shared.engine.model.retire_request_reservation(*request);
                if let Some(op) = shared.engine.recovery_operations.get_mut(request) {
                    op.stopped = true;
                }
                let _ = unlock_wake(shared).wake();
                return Ok(());
            }
            if shared.engine.preparing.contains_key(request)
                || shared.engine.preparing_receive.contains_key(request)
            {
                shared.cancelled.insert(*request);
                shared.engine.model.retire_request_reservation(*request);
                if let Some(choice) = shared.engine.preparing.get_mut(request) {
                    choice.problem = Some("Stopping before source admission.".into());
                }
                if let Some(choice) = shared.engine.preparing_receive.get_mut(request) {
                    choice.problem = Some("Stopping before directory admission.".into());
                }
                let _ = unlock_wake(shared).wake();
                return Ok(());
            }
        }
        if let Request::Recovery(recovered::Request::Release { scan }) = &request {
            if shared.engine.pending_scan == Some(*scan) {
                shared.cancelled.insert(*scan);
                shared.engine.model.retire_request_reservation(*scan);
                let _ = unlock_wake(shared).wake();
                return Ok(());
            }
        }
        enqueue_control(&mut shared.queue, request);
        let wake = unlock_wake(shared);
        self.start();
        let _ = wake.wake();
        Ok(())
    }

    pub fn snapshot(&self) -> &View {
        &self.visible
    }

    pub fn busy(&self) -> bool {
        let shared = lock(&self.shared);
        self.work.is_busy()
            || shared.running
            || !shared.queue.is_empty()
            || shared.engine.model.has_native_work()
            || shared
                .engine
                .incoming
                .values()
                .any(|incoming| incoming.adoption.is_some())
    }

    pub fn poll(&mut self) -> bool {
        let before = self.visible.clone();
        self.visible = lock(&self.shared).engine.view();
        if let Some(received) = self.work.try_receive() {
            self.accept(received.token, received.reply);
        }
        self.finish_close_withdrawal();
        self.start();
        before != self.visible
    }

    /// Withdraw the close decision, never its already-issued Stop/revocation.
    /// New admission waits for this same owner's final accounting and token.
    pub fn cancel_close(&mut self) {
        if lock(&self.shared).closing {
            self.close_withdrawn = true;
        }
        self.poll();
    }

    fn finish_close_withdrawal(&mut self) {
        if !self.close_withdrawn || self.work.is_busy() {
            return;
        }
        let mut state = lock(&self.shared);
        let engine = &state.engine;
        if !state.closing
            || state.running
            || !state.queue.is_empty()
            || engine.actor.is_some()
            || engine.pending_scan.is_some()
            || engine.recovery.is_some()
            || !engine.preparing.is_empty()
            || !engine.preparing_receive.is_empty()
            || !engine.files.is_empty()
            || !engine.receiving.is_empty()
            || engine
                .incoming
                .values()
                .any(|incoming| !incoming.finished || incoming.adoption.is_some())
            || engine.recovery_operations.values().any(|op| !op.finished)
            || engine.model.has_native_work()
        {
            return;
        }
        state.closing = false;
        state.engine.closing = false;
        self.close_withdrawn = false;
    }

    fn accept(&mut self, token: CompletionToken, reply: WorkerReply<Finished>) {
        let completion = match reply {
            WorkerReply::Answer(result) => {
                self.visible = result.view;
                result.completion
            }
            WorkerReply::Disconnected => {
                let mut shared = lock(&self.shared);
                shared
                    .engine
                    .lost("The file transfer worker ended without final accounting.");
                shared.running = false;
                self.visible = shared.engine.view();
                Completion::Failed
            }
        };
        // Both the authoritative model (worker) and visible result (above)
        // have been applied before the exact token releases admission.
        self.work
            .accept(&token, completion)
            .expect("this worker's completion token");
    }

    fn start(&mut self) {
        let mut shared = lock(&self.shared);
        if !shared.running && self.work.is_busy() {
            return;
        }
        let start_actor = !shared.running && !shared.queue.is_empty();
        if start_actor {
            shared.running = true;
        }
        drop(shared);
        if start_actor {
            let state = Arc::clone(&self.shared);
            let workers = self.workers.clone();
            self.work
                .start_foreground(|| {
                    let (send, receive) = mpsc::channel();
                    let reply = ReplyWake(Some(send), Arc::clone(&lock(&state).notify));
                    let worker_state = Arc::clone(&state);
                    match workers.spawn("settings-obex", move || {
                        let result = run(worker_state);
                        let _ = reply.0.as_ref().expect("active reply channel").send(result);
                        drop(reply); // Close/send FIRST, then ring, including unwind.
                    }) {
                        Ok(_) => receive,
                        Err(error) => {
                            let mut shared = lock(&state);
                            shared.running = false;
                            let unpublished = std::mem::take(&mut shared.queue);
                            shared.engine.retire_preparations();
                            shared.engine.problem(format!(
                                "The file transfer worker could not start: {error}"
                            ));
                            let result = Finished {
                                view: shared.engine.view(),
                                completion: Completion::Failed,
                            };
                            drop(shared);
                            if !unpublished.is_empty() {
                                retire(unpublished);
                            }
                            let (send, receive) = mpsc::channel();
                            let _ = send.send(result);
                            notify(&state);
                            receive
                        }
                    }
                })
                .expect("an idle retained worker slot");
        }
    }

    /// SafeStop every admitted send, revoke receive consent, and retain the
    /// worker/client until their native ledger and actor reap are accounted for.
    /// Never-published chosen Files may be retired without helper acquisition.
    pub fn stop_for_close(&mut self) {
        self.close_withdrawn = false; // A new close or Drop wins withdrawal.
        let mut shared = lock(&self.shared);
        if shared.closing {
            return;
        }
        shared.closing = true;
        let unpublished = if shared.running {
            // Revoke admitted work before disposing a large unopened queue.
            shared.queue.push_front(Intent::StopForClose);
            VecDeque::new()
        } else {
            // Only never-published file owners leave on destructor retirement.
            shared.engine.retire_preparations();
            std::mem::take(&mut shared.queue)
        };
        let wake = Arc::clone(&shared.wake);
        drop(shared);
        if !unpublished.is_empty() {
            retire(unpublished);
        }
        let _ = wake.wake();
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.stop_for_close();
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn notify(shared: &Mutex<Shared>) {
    let notify = Arc::clone(&lock(shared).notify);
    notify();
}

fn close_control(request: &Request) -> bool {
    matches!(
        request,
        Request::Stop { .. }
            | Request::StopStarting { .. }
            | Request::RetryCleanup { .. }
            | Request::RetryReceiveCleanup { .. }
            | Request::DisableReceive { .. }
            | Request::Refuse { .. }
            | Request::KeepReceivedData { .. }
            | Request::Acknowledge { .. }
            | Request::AcknowledgeProvider { .. }
            | Request::Recovery(
                recovered::Request::Stop { .. }
                    | recovered::Request::RetryCleanup { .. }
                    | recovered::Request::Release { .. }
                    | recovered::Request::RetryRelease { .. }
                    | recovered::Request::Acknowledge { .. }
            )
    )
}

fn preparation_stopped(shared: &mut Shared, request: RequestId) -> bool {
    let cancelled = shared.cancelled.remove(&request);
    shared.closing
        || cancelled
        || shared
            .engine
            .preparing
            .get(&request)
            .is_some_and(|choice| choice.problem.is_some())
        || shared
            .engine
            .preparing_receive
            .get(&request)
            .is_some_and(|choice| choice.problem.is_some())
}

struct ReplyWake(Option<mpsc::Sender<Finished>>, Arc<dyn Fn() + Send + Sync>);
impl Drop for ReplyWake {
    fn drop(&mut self) {
        drop(self.0.take());
        (self.1)();
    }
}

impl Engine {
    fn on_request() -> Self {
        // Performs no I/O, starts no helper, and creates no consent; adapter attempts neither
        // observe the installed provider nor guarantee radio/open success.
        // Only the owned helper's exact acquisition + ProviderScope + Provider/Prepared receipts
        // reach Model admission and Begin, and receive registration still requires its separate
        // Ready receipt.
        Self::new(domain::Support {
            send_unavailable: None,
            receive_unavailable: None,
        })
    }

    fn new(support: domain::Support) -> Self {
        Self {
            model: domain::Model::for_transport(support.clone()),
            support,
            files: BTreeMap::new(),
            preparing: BTreeMap::new(),
            checking: None,
            preparing_receive: BTreeMap::new(),
            receiving: BTreeMap::new(),
            incoming: BTreeMap::new(),
            used_incoming_owners: BTreeSet::new(),
            // Recovery uses the native scanner's held custody, independently
            // of BlueZ/profile admission. No inventory recreates that custody.
            recovery_unavailable: None,
            pending_scan: None,
            recovery: None,
            recovery_operations: BTreeMap::new(),
            actor: None,
            notice: None,
            failed: false,
            closing: false,
        }
    }

    fn view(&self) -> View {
        View {
            snapshot: self.model.snapshot(),
            recovery_unavailable: self.recovery_unavailable.clone(),
            pending_recovery: self
                .recovery_operations
                .iter()
                .filter(|(_, op)| !op.domain_admitted && !op.finished)
                .map(|(request, op)| PendingRecovery {
                    request: *request,
                    entry: op.entry,
                    directory: op.directory.clone(),
                    problem: op.problem.clone(),
                })
                .collect(),
            pending: self
                .preparing
                .values()
                .cloned()
                .chain(
                    self.files
                        .iter()
                        .filter(|(_, file)| !file.domain_admitted && !file.finished)
                        .filter_map(|(request, file)| {
                            Some(Pending {
                                request: *request,
                                device: file.device.clone()?,
                                display_name: file.admission.display_name.clone(),
                                source_pinned: file.source.is_some(),
                                problem: file.problem.clone(),
                            })
                        }),
                )
                .collect(),
            pending_receive: self
                .preparing_receive
                .values()
                .cloned()
                .chain(
                    self.receiving
                        .iter()
                        .filter(|(_, mode)| !mode.domain_admitted && !mode.ended)
                        .map(|(request, mode)| PendingReceive {
                            request: *request,
                            bluez: mode.bluez.clone(),
                            incoming_owner: mode.incoming_owner,
                            directory: mode.directory.clone(),
                            problem: mode.problem.clone(),
                        }),
                )
                .collect(),
            notice: self.notice.clone(),
            send_unavailable: self.support.send_unavailable.clone(),
            receive_unavailable: self.support.receive_unavailable.clone(),
            actor_cleanup_request: self
                .actor
                .as_ref()
                .filter(|actor| actor.cleanup_error.is_some())
                .map(|actor| actor.request),
            receive_cleanup_requests: self
                .incoming
                .iter()
                .filter(|(_, incoming)| {
                    self.actor.is_some()
                        && ((incoming.close_error.is_some() && !incoming.finished)
                            || (incoming.adoption.is_some()
                                && !incoming.adoption_pending
                                && incoming.adoption_error.is_some()))
                })
                .map(|(request, _)| *request)
                .collect(),
            actor_cleanup: self
                .actor
                .as_ref()
                .and_then(|actor| actor.cleanup_error.clone())
                .or_else(|| {
                    self.incoming.values().find_map(|incoming| {
                        incoming
                            .close_error
                            .clone()
                            .or_else(|| incoming.adoption_error.clone())
                    })
                }),
        }
    }

    fn problem(&mut self, reason: impl Into<crate::service_locale::MessageValue>) {
        self.notice = Some(reason.into());
        self.failed = true;
    }

    fn retire_preparation(&mut self, request: RequestId) {
        if self.checking == Some(request) && !self.files.contains_key(&request) {
            self.checking = None;
        }
        self.model.retire_request_reservation(request);
        self.preparing.remove(&request);
        self.preparing_receive.remove(&request);
    }

    fn retire_preparations(&mut self) {
        if self
            .checking
            .is_some_and(|id| !self.files.contains_key(&id))
        {
            self.checking = None;
        }
        if let Some(scan) = self.pending_scan.take() {
            self.model.retire_request_reservation(scan);
        }
        for (request, op) in &mut self.recovery_operations {
            if !op.published_to_helper && !op.domain_admitted {
                self.model.retire_request_reservation(*request);
                op.stopped = true;
                op.finished = true;
            }
        }
        for request in self.preparing.keys().chain(self.preparing_receive.keys()) {
            self.model.retire_request_reservation(*request);
        }
        self.preparing.clear();
        self.preparing_receive.clear();
    }

    fn retire_unadmitted(&mut self) {
        for (request, op) in &self.recovery_operations {
            if !op.domain_admitted {
                self.model.retire_request_reservation(*request);
            }
        }
        for (request, file) in &self.files {
            if !file.domain_admitted {
                self.model.retire_request_reservation(*request);
            }
        }
        for (request, mode) in &self.receiving {
            if !mode.domain_admitted {
                self.model.retire_request_reservation(*request);
            }
        }
    }

    fn add(&mut self, request: RequestId, device: DeviceId, admission: source::Admission) {
        self.add_source(request, Some(device), admission);
    }

    fn add_source(
        &mut self,
        request: RequestId,
        device: Option<DeviceId>,
        admission: source::Admission,
    ) {
        self.files.insert(
            request,
            NativeFile {
                device,
                inspection: None,
                admission,
                source: None,
                provider: None,
                bound: None,
                domain_admitted: false,
                stopped: false,
                result: None,
                cleanup: None,
                finished: false,
                problem: None,
            },
        );
    }

    fn check_exchange_ready(&self, unavailable: &Option<String>) -> Result<(), String> {
        self.exchange_admission()?;
        if let Some(reason) = unavailable {
            return Err(reason.clone());
        }
        if self.actor.is_none() && self.incoming.values().any(|i| i.adoption.is_some()) {
            return Err("A previous kept-data custody acknowledgement remains unconfirmed.".into());
        }
        Ok(())
    }

    fn validate_actor_provider(&self, provider: &ProviderId, err: &str) -> Result<(), String> {
        if !provider.valid()
            || self
                .actor
                .as_ref()
                .and_then(|actor| actor.scope.as_ref())
                .is_none_or(|scope| scope.provider != *provider)
            || self
                .actor
                .as_ref()
                .and_then(|actor| actor.provider.as_ref())
                .is_some_and(|known| known != provider)
        {
            return Err(err.into());
        }
        Ok(())
    }

    fn record_authorized_close_error(&mut self, request: RequestId) -> bool {
        let missing = self
            .model
            .snapshot()
            .transfers
            .iter()
            .any(|transfer| transfer.request == request && transfer.received.is_none());
        if missing {
            self.incoming
                .get_mut(&request)
                .expect("authorized receive")
                .close_error = self.notice.clone().map(String::from);
        }
        missing
    }

    fn retire_recovery_op(&mut self, request: RequestId) {
        self.model.retire_request_reservation(request);
        if let Some(op) = self.recovery_operations.get_mut(&request) {
            op.stopped = true;
            op.finished = true;
        }
    }

    fn exchange_admission(&self) -> Result<(), String> {
        if self.checking.is_some() {
            return Err("Finish the file access check before starting file transfers.".into());
        }
        if self.pending_scan.is_some()
            || self
                .recovery
                .as_ref()
                .is_some_and(|native| !native.released)
        {
            return Err(
                "Finish reviewing kept files before starting new Bluetooth file work.".into(),
            );
        }
        Ok(())
    }

    fn mark_stop_before_admission(&mut self, request: RequestId) {
        let mut retired = false;
        if let Some(file) = self
            .files
            .get_mut(&request)
            .filter(|f| !f.domain_admitted && !f.finished)
        {
            file.stopped = true;
            retired = true;
        }
        if let Some(mode) = self
            .receiving
            .get_mut(&request)
            .filter(|m| !m.domain_admitted && !m.ended)
        {
            mode.stopped = true;
            retired = true;
        }
        if let Some(op) = self
            .recovery_operations
            .get_mut(&request)
            .filter(|op| !op.domain_admitted && !op.finished)
        {
            op.stopped = true;
            retired = true;
        }
        if retired {
            self.model.retire_request_reservation(request);
        }
    }

    fn recovery_available(&self, entry: recovered::Id) -> Result<(), String> {
        if let Some(reason) = &self.recovery_unavailable {
            return Err(reason.clone());
        }
        let native = self
            .recovery
            .as_ref()
            .filter(|native| {
                native.scan == entry.scan
                    && native.scanned
                    && !native.released
                    && native.release.is_none()
                    && native.release_waiting.is_none()
            })
            .ok_or("No live native kept-file scan owns this row.")?;
        if self
            .actor
            .as_ref()
            .is_none_or(|actor| actor.request != native.scan)
        {
            return Err(RECOVERY_UNCONFIRMED.into());
        }
        if !native.entries.contains_key(&entry)
            || self
                .recovery_operations
                .values()
                .any(|op| op.entry == entry && !op.finished)
        {
            return Err("The kept file already has work in progress.".into());
        }
        if !self.model.snapshot().recovered.scans.iter().any(|scan| {
            scan.id == entry.scan
                && !scan.closing
                && scan.phase == recovered::ScanPhase::Ready
                && scan.items.iter().any(|item| {
                    item.entry.id == entry && item.phase == recovered::EntryPhase::Available
                })
        }) {
            return Err("The kept file is not closed and available for a new decision.".into());
        }
        Ok(())
    }

    fn begin_recovery(&mut self, scan: RequestId) -> Result<(), String> {
        if let Some(reason) = &self.recovery_unavailable {
            return Err(reason.clone());
        }
        if self.actor.is_some() || self.recovery.is_some() || self.pending_scan != Some(scan) {
            return Err("The scan has no exact idle helper slot.".into());
        }
        let effects = self
            .model
            .request(Request::Recovery(recovered::Request::Scan { id: scan }))
            .map_err(refusal)?;
        if !matches!(&effects[..], [domain::Effect::Recovery(recovered::Effect::Scan { scan: actual })] if *actual == scan)
        {
            return Err("The model did not admit this exact scan.".into());
        }
        self.pending_scan = None;
        self.recovery = Some(NativeRecovery {
            scan,
            entries: BTreeMap::new(),
            notices: vec![],
            scanned: false,
            release_waiting: None,
            release: None,
            retained: BTreeSet::new(),
            released: false,
        });
        self.actor = Some(Actor::new(scan));
        // Client::spawn_recovery dispatches the admitted initial Scan once.
        Ok(())
    }

    fn recovery_not_started(&mut self, scan: RequestId, reason: String) -> Result<(), String> {
        if self
            .actor
            .as_ref()
            .is_none_or(|actor| actor.request != scan || actor.serial != 0)
            || self
                .recovery
                .as_ref()
                .is_none_or(|native| native.scan != scan || native.scanned)
        {
            return Err("The no-start proof belongs to another or already-observed scan.".into());
        }
        self.model
            .recovery_not_started(scan, reason.clone())
            .map_err(refusal)?;
        self.recovery = None;
        self.actor = None;
        self.problem(reason);
        Ok(())
    }

    fn abandon_recovery_save(
        &mut self,
        request: RequestId,
    ) -> Result<Vec<(RequestId, helper::Action)>, String> {
        let op = self
            .recovery_operations
            .get_mut(&request)
            .ok_or("No exact kept-file preparation.")?;
        if op.domain_admitted {
            return Err("The kept-file operation is already admitted.".into());
        }
        op.stopped = true;
        self.model.retire_request_reservation(request);
        if op.finished || op.abandoning {
            return Ok(vec![]);
        }
        if !op.published_to_helper {
            op.finished = true;
            return Ok(vec![]);
        }
        op.abandoning = true;
        Ok(vec![(
            request,
            helper::Action::Recovery(helper::RecoveryAction::AbandonSave { entry: op.entry }),
        )])
    }

    fn recovery_maybe_release(&mut self) -> Result<Vec<(RequestId, helper::Action)>, String> {
        if self.recovery_operations.values().any(|op| !op.finished) {
            return Ok(vec![]);
        }
        let native = self.recovery.as_mut().ok_or("No native recovery scan.")?;
        let Some(ticket) = native.release_waiting.take() else {
            return Ok(vec![]);
        };
        if native.release.is_some() || native.released {
            return Err("The scan release was repeated.".into());
        }
        native.release = Some(ticket);
        native.retained.clear();
        Ok(vec![(
            native.scan,
            helper::Action::Recovery(helper::RecoveryAction::Release {
                attempt: ticket.attempt,
            }),
        )])
    }

    fn recovery_effect(
        &mut self,
        effect: recovered::Effect,
    ) -> Result<Vec<(RequestId, helper::Action)>, String> {
        if let Some(reason) = &self.recovery_unavailable {
            return Err(reason.clone());
        }
        let native = self
            .recovery
            .as_ref()
            .ok_or("No native scan owns the recovery effect.")?;
        let scan = native.scan;
        match effect {
            recovered::Effect::Scan { .. } => Err("A scan needs its own idle helper slot.".into()),
            recovered::Effect::Publish {
                operation,
                entry,
                destination,
            } => {
                if native.entries.get(&entry.id) != Some(entry.as_ref()) {
                    return Err("The kept-file row changed.".into());
                }
                let op = self
                    .recovery_operations
                    .get_mut(&operation)
                    .ok_or("No held recovery destination.")?;
                if op.entry != entry.id
                    || !op.published_to_helper
                    || op.stopped
                    || op.destination.as_ref() != Some(&destination)
                    || op.domain_admitted
                {
                    return Err(
                        "The recovered publication has no exact prepared destination.".into(),
                    );
                }
                op.domain_admitted = true;
                Ok(vec![(
                    operation,
                    helper::Action::Recovery(helper::RecoveryAction::Publish {
                        entry,
                        destination,
                    }),
                )])
            }
            recovered::Effect::CancelPublication { operation, entry } => {
                if !self
                    .recovery_operations
                    .get(&operation)
                    .is_some_and(|op| op.entry == entry && op.domain_admitted && !op.finished)
                {
                    return Err("No exact recovered publication to stop.".into());
                }
                Ok(vec![(
                    operation,
                    helper::Action::Recovery(helper::RecoveryAction::CancelPublication { entry }),
                )])
            }
            recovered::Effect::Cleanup {
                ticket,
                entry,
                retain,
            } => {
                if native.entries.get(&entry.id) != Some(entry.as_ref()) {
                    return Err("The cleanup changed its native row.".into());
                }
                let op = self
                    .recovery_operations
                    .get_mut(&ticket.request)
                    .ok_or("No exact recovered cleanup owner.")?;
                if op.entry != entry.id || op.finished || op.cleanup.is_some() {
                    return Err("The recovered cleanup attempt is stale.".into());
                }
                op.domain_admitted = true;
                op.published_to_helper = true;
                op.cleanup = Some((ticket, retain));
                Ok(vec![(
                    ticket.request,
                    helper::Action::Recovery(helper::RecoveryAction::Cleanup {
                        entry,
                        attempt: ticket.attempt,
                        retain,
                    }),
                )])
            }
            recovered::Effect::Release {
                ticket,
                scan: actual,
            } => {
                if actual != scan
                    || ticket.request != scan
                    || native.released
                    || native.release.is_some()
                    || native.release_waiting.is_some()
                {
                    return Err("The scan release has no exact attempt.".into());
                }
                self.recovery.as_mut().expect("native scan").release_waiting = Some(ticket);
                let requests: Vec<_> = self
                    .recovery_operations
                    .iter()
                    .filter(|(_, op)| !op.domain_admitted && !op.finished)
                    .map(|(id, _)| *id)
                    .collect();
                let mut commands = vec![];
                for request in requests {
                    commands.extend(self.abandon_recovery_save(request)?);
                }
                commands.extend(self.recovery_maybe_release()?);
                Ok(commands)
            }
        }
    }

    fn recovery_request(
        &mut self,
        request: recovered::Request,
    ) -> Result<Vec<(RequestId, helper::Action)>, String> {
        if let Some(reason) = &self.recovery_unavailable {
            return Err(reason.clone());
        }
        if !matches!(&request, recovered::Request::Acknowledge { .. })
            && self.recovery.as_ref().is_none_or(|native| {
                self.actor
                    .as_ref()
                    .is_none_or(|actor| actor.request != native.scan)
            })
        {
            return Err(RECOVERY_UNCONFIRMED.into());
        }
        match &request {
            recovered::Request::Scan { .. } | recovered::Request::Save { .. } => {
                return Err("Use the exact native scan and held-directory preparation.".into());
            }
            recovered::Request::Stop { operation }
            | recovered::Request::RetryCleanup { operation }
                if self
                    .recovery_operations
                    .get(operation)
                    .is_some_and(|op| !op.domain_admitted) =>
            {
                return self.abandon_recovery_save(*operation);
            }
            recovered::Request::Release { scan } => {
                if self
                    .recovery
                    .as_ref()
                    .is_none_or(|native| native.scan != *scan)
                {
                    return Err("No exact recovery scan to release.".into());
                }
                if self.model.snapshot().recovered.scans.iter().any(|s| {
                    s.id == *scan
                        && matches!(
                            s.phase,
                            recovered::ScanPhase::Releasing { .. } | recovered::ScanPhase::Released
                        )
                }) {
                    return Ok(vec![]);
                }
            }
            recovered::Request::Discard { id, entry }
                if !self.recovery_operations.get(id).is_some_and(|op| {
                    op.entry == *entry
                        && !op.domain_admitted
                        && !op.published_to_helper
                        && op.selection.is_none()
                        && !op.stopped
                }) =>
            {
                return Err("The discard has no exact admitted kept-file intent.".into());
            }
            _ => {}
        }
        let admission = match &request {
            recovered::Request::Discard { id, .. } => Some(*id),
            _ => None,
        };
        let effects = match self.model.request(Request::Recovery(request)) {
            Ok(effects) => effects,
            Err(reason) => {
                if let Some(request) = admission {
                    self.model.retire_request_reservation(request);
                    if let Some(op) = self.recovery_operations.get_mut(&request) {
                        op.finished = true;
                    }
                }
                return Err(refusal(reason));
            }
        };
        self.effects(effects)
    }

    fn add_receive(
        &mut self,
        request: RequestId,
        selection: SelectionReceipt,
        bluez: ProviderId,
        incoming_owner: u64,
    ) {
        self.receiving.insert(
            request,
            NativeReceive {
                selection,
                bluez,
                incoming_owner,
                directory: None,
                consent: None,
                domain_admitted: false,
                ready: false,
                stopped: false,
                end_pending: false,
                end_result: None,
                unregister_waiting: false,
                ended: false,
                high: 0,
                problem: None,
            },
        );
    }

    fn receive_end(
        &mut self,
        request: RequestId,
    ) -> Result<Vec<(RequestId, helper::Action)>, String> {
        let mode = self
            .receiving
            .get_mut(&request)
            .ok_or("No exact receive preparation is retained.")?;
        mode.stopped = true;
        if !mode.domain_admitted {
            self.model.retire_request_reservation(request);
        }
        if mode.ended || mode.end_pending {
            return Ok(vec![]);
        }
        if mode.end_result.as_ref().is_some_and(Result::is_ok) {
            return Ok(vec![]);
        }
        mode.end_result = None;
        mode.end_pending = true;
        Ok(vec![(
            request,
            helper::Action::Receive(helper::ReceiveAction::End { consent: request }),
        )])
    }

    fn owned_work_finished(&self) -> bool {
        self.files.values().all(|file| file.finished)
            && self.receiving.values().all(|mode| mode.ended)
            && self.incoming.values().all(|incoming| incoming.finished)
    }

    fn effects(
        &mut self,
        effects: Vec<domain::Effect>,
    ) -> Result<Vec<(RequestId, helper::Action)>, String> {
        let mut commands = vec![];
        for effect in effects {
            match effect {
                domain::Effect::StartSend {
                    request,
                    provider,
                    device,
                    source,
                } => {
                    let file = self
                        .files
                        .get_mut(&request)
                        .ok_or("The send has no held source admission.")?;
                    if file.device.as_ref() != Some(&device)
                        || file.source.as_ref() != Some(&source)
                        || file.provider.as_ref() != Some(&provider)
                    {
                        return Err("The send effect belongs to another source or provider.".into());
                    }
                    file.domain_admitted = true;
                    commands.push((request, helper::Action::Begin { provider, source }));
                }
                domain::Effect::Cancel(transfer) => {
                    let action = if self.incoming.contains_key(&transfer.request) {
                        self.exact_incoming(&transfer)?;
                        helper::Action::Receive(helper::ReceiveAction::Cancel {
                            transfer: transfer.clone(),
                        })
                    } else {
                        helper::Action::Stop {
                            transfer: Some(transfer.clone()),
                        }
                    };
                    commands.push((transfer.request, action));
                }
                domain::Effect::Cleanup { ticket, transfer } => {
                    if matches!(&transfer.file, File::Receive { .. }) {
                        commands.push(self.receive_cleanup(ticket, &transfer, false)?);
                        continue;
                    }
                    let file = self
                        .files
                        .get_mut(&ticket.request)
                        .ok_or("The cleanup has no retained native file.")?;
                    if transfer.request != ticket.request
                        || file.device.as_ref() != Some(&transfer.device)
                        || file.provider.as_ref() != Some(&transfer.provider)
                        || transfer.identity != file.bound
                        || !matches!(&transfer.file, File::Send(source) if Some(source) == file.source.as_ref())
                    {
                        return Err("The cleanup ticket belongs to another native file.".into());
                    }
                    file.cleanup = Some(ticket);
                }
                domain::Effect::RetainStage { ticket, transfer } => {
                    commands.push(self.receive_cleanup(ticket, &transfer, true)?);
                }
                domain::Effect::KeepStage { ticket, transfer } => {
                    let identity = transfer
                        .identity
                        .as_ref()
                        .ok_or("No exact transfer can keep this stage.")?;
                    self.exact_incoming(identity)?;
                    let data = transfer
                        .received
                        .as_ref()
                        .ok_or("No exact closed stage can be kept.")?;
                    if ticket.request != transfer.request
                        || !matches!(transfer.phase, Phase::Keeping { .. })
                    {
                        return Err(
                            "The durable-custody request has a stale ticket or phase.".into()
                        );
                    }
                    self.incoming
                        .get_mut(&ticket.request)
                        .expect("exact kept stage")
                        .keep = Some(ticket);
                    commands.push((
                        ticket.request,
                        helper::Action::Receive(helper::ReceiveAction::Keep {
                            transfer: identity.clone(),
                            stage: data.stage.clone(),
                            attempt: ticket.attempt,
                        }),
                    ));
                }
                domain::Effect::RegisterAgent(consent) => {
                    let mode = self
                        .receiving
                        .get(&consent.id)
                        .ok_or("The receive consent has no retained directory.")?;
                    if mode.consent.as_ref() != Some(&consent)
                        || !mode.domain_admitted
                        || mode.stopped
                    {
                        return Err(
                            "The receive registration has no exact admitted consent.".into()
                        );
                    }
                    commands.push((
                        consent.id,
                        helper::Action::Receive(helper::ReceiveAction::Begin { consent }),
                    ));
                }
                domain::Effect::UnregisterAgent { consent } => {
                    if self
                        .receiving
                        .get(&consent.id)
                        .and_then(|mode| mode.consent.as_ref())
                        != Some(&consent)
                    {
                        return Err(
                            "The receive retirement belongs to another directory or provider."
                                .into(),
                        );
                    }
                    let mode = self.receiving.get_mut(&consent.id).expect("exact consent");
                    mode.unregister_waiting = true;
                    let retained = mode.end_result.take();
                    if let Some(result) = retained {
                        self.finish_receive_end(consent.id, result)?;
                    } else {
                        commands.extend(self.receive_end(consent.id)?);
                    }
                }
                domain::Effect::Reject(offer) => {
                    self.exact_incoming(&offer.transfer)?;
                    commands.push((
                        offer.transfer.request,
                        helper::Action::Receive(helper::ReceiveAction::Reject { offer }),
                    ));
                }
                domain::Effect::Authorize { offer, destination } => {
                    self.exact_incoming(&offer.transfer)?;
                    self.exact_destination(&offer, &destination)?;
                    self.incoming
                        .get_mut(&offer.transfer.request)
                        .expect("exact incoming")
                        .authorized = true;
                    commands.push((
                        offer.transfer.request,
                        helper::Action::Receive(helper::ReceiveAction::Approve {
                            offer,
                            destination,
                        }),
                    ));
                }
                domain::Effect::Publish {
                    transfer,
                    destination,
                    data,
                } => {
                    let incoming = self.exact_incoming(&transfer)?;
                    self.exact_destination(&incoming.offer, &destination)?;
                    commands.push((
                        transfer.request,
                        helper::Action::Receive(helper::ReceiveAction::Publish {
                            transfer,
                            destination,
                            data,
                        }),
                    ));
                }
                domain::Effect::CancelPublication(transfer) => {
                    self.exact_incoming(&transfer)?;
                    commands.push((
                        transfer.request,
                        helper::Action::Receive(helper::ReceiveAction::CancelPublication {
                            transfer,
                        }),
                    ));
                }
                domain::Effect::Recovery(effect) => commands.extend(self.recovery_effect(effect)?),
            }
        }
        Ok(commands)
    }

    fn exact_incoming(&self, transfer: &TransferId) -> Result<&NativeIncoming, String> {
        self.incoming
            .get(&transfer.request)
            .filter(|incoming| !incoming.finished && incoming.offer.transfer == *transfer)
            .ok_or_else(|| "The incoming operation has no exact retained authorization.".into())
    }

    fn exact_destination(
        &self,
        offer: &IncomingOffer,
        destination: &Destination,
    ) -> Result<(), String> {
        if !protocol::valid_received_name(&destination.name)
            || self
                .receiving
                .get(&offer.consent)
                .and_then(|mode| mode.directory.as_ref())
                != Some(&destination.directory)
        {
            return Err(
                "The destination is not the actual chosen directory and approved name.".into(),
            );
        }
        Ok(())
    }

    fn receive_cleanup(
        &mut self,
        ticket: domain::CleanupId,
        transfer: &protocol::Transfer,
        retain: bool,
    ) -> Result<(RequestId, helper::Action), String> {
        let File::Receive { offer, .. } = &transfer.file else {
            return Err("Stage retention is restricted to received data.".into());
        };
        if transfer.request != ticket.request || transfer.identity.as_ref() != Some(&offer.transfer)
        {
            return Err("The incoming cleanup ticket has a different transfer identity.".into());
        }
        self.exact_incoming(&offer.transfer)?;
        if self.incoming[&ticket.request].offer != **offer {
            return Err("The incoming cleanup belongs to another authorization call.".into());
        }
        self.incoming
            .get_mut(&ticket.request)
            .expect("checked incoming")
            .cleanup = Some((ticket, retain));
        Ok((
            ticket.request,
            helper::Action::Receive(helper::ReceiveAction::Cleanup {
                transfer: offer.transfer.clone(),
                stage: transfer.received.as_ref().map(|data| data.stage.clone()),
                attempt: ticket.attempt,
                retain,
            }),
        ))
    }

    fn request(&mut self, request: Request) -> Result<Vec<(RequestId, helper::Action)>, String> {
        if let Request::Recovery(recovery) = &request {
            return self.recovery_request(recovery.clone());
        }
        if self.recovery.is_some() {
            match &request {
                Request::StopStarting { request }
                    if self.recovery_operations.contains_key(request) =>
                {
                    return self.recovery_request(recovered::Request::Stop {
                        operation: *request,
                    });
                }
                Request::StopStarting { request }
                    if self.recovery.as_ref().is_some_and(|n| n.scan == *request) =>
                {
                    return self.recovery_request(recovered::Request::Release { scan: *request });
                }
                Request::RetryCleanup { request }
                    if self.recovery_operations.contains_key(request) =>
                {
                    return self.recovery_request(recovered::Request::RetryCleanup {
                        operation: *request,
                    });
                }
                Request::RetryCleanup { request }
                    if self.recovery.as_ref().is_some_and(|n| n.scan == *request) =>
                {
                    return self
                        .recovery_request(recovered::Request::RetryRelease { scan: *request });
                }
                Request::Acknowledge { .. } | Request::AcknowledgeProvider { .. } => {}
                _ => return Err("This request has no authority in the kept-file helper.".into()),
            }
        }
        if matches!(
            &request,
            Request::DisableReceive { .. }
                | Request::Approve { .. }
                | Request::Refuse { .. }
                | Request::SaveReceivedData { .. }
                | Request::DiscardReceivedData { .. }
                | Request::KeepReceivedData { .. }
                | Request::RetryReceiveCleanup { .. }
        ) && self.actor.is_none()
        {
            return Err(IPC_UNCONFIRMED.into());
        }
        if let Request::RetryReceiveCleanup { consent } = &request {
            if self.receiving.get(consent).is_some_and(|mode| {
                mode.stopped
                    && !mode.ended
                    && !mode.end_pending
                    && (!mode.domain_admitted
                        || (mode.end_result.as_ref().is_some_and(Result::is_err)
                            && !mode.unregister_waiting))
            }) {
                return self.receive_end(*consent);
            }
        }
        if let Request::RetryCleanup { request } = &request {
            if self.actor.is_some() {
                if let Some(incoming) = self.incoming.get_mut(request) {
                    if let Some((ticket, receipt)) = &incoming.adoption {
                        if !incoming.adoption_pending {
                            incoming.adoption_pending = true;
                            return Ok(vec![(
                                *request,
                                helper::Action::Receive(helper::ReceiveAction::AdoptKept {
                                    attempt: ticket.attempt,
                                    receipt: receipt.clone(),
                                }),
                            )]);
                        }
                        return Err("The exact durable-custody adoption is still pending.".into());
                    }
                }
            }
            if self.actor.is_some()
                && self
                    .incoming
                    .get(request)
                    .is_some_and(|incoming| incoming.close_error.is_some() && !incoming.finished)
            {
                return Ok(vec![(*request, helper::Action::RetryCleanup)]);
            }
            if self
                .actor
                .as_ref()
                .is_some_and(|actor| actor.request == *request && actor.cleanup_error.is_some())
            {
                return Ok(vec![(*request, helper::Action::RetryCleanup)]);
            }
            if self.actor.is_none() {
                return Err(IPC_UNCONFIRMED.into());
            }
            if self.files.get(request).is_some_and(|file| {
                !file.domain_admitted && file.result.is_some() && !file.finished
            }) {
                return Ok(vec![(*request, helper::Action::RetryCleanup)]);
            }
        }
        if let Request::StopStarting { request } = &request {
            if let Some(choice) = self.preparing_receive.get_mut(request) {
                choice.problem = Some("Stopping before directory admission.".into());
                self.model.retire_request_reservation(*request);
                return Ok(vec![]);
            }
            if let Some(mode) = self.receiving.get(request) {
                if mode.stopped {
                    return self.receive_end(*request);
                }
                if mode.domain_admitted {
                    return self.request(Request::DisableReceive { consent: *request });
                }
                return self.receive_end(*request);
            }
            if let Some(choice) = self.preparing.get_mut(request) {
                choice.problem = Some("Stopping before source admission.".into());
                self.model.retire_request_reservation(*request);
                return Ok(vec![]);
            }
            let file = self
                .files
                .get_mut(request)
                .ok_or("The source request is no longer current.")?;
            if file.finished {
                return Err("The source request has already finished.".into());
            }
            if !file.domain_admitted {
                file.stopped = true;
                self.model.retire_request_reservation(*request);
                return Ok(vec![(*request, helper::Action::Stop { transfer: None })]);
            }
        }
        if let Request::Acknowledge { request } = &request {
            if self
                .incoming
                .get(request)
                .is_some_and(|incoming| !incoming.finished)
            {
                return Err(
                    "The received data still owns native cleanup or custody adoption.".into(),
                );
            }
        }
        let bound_stop = match &request {
            Request::Stop { transfer } => Some(transfer.request),
            _ => None,
        };
        let starting_stop = match &request {
            Request::StopStarting { request } => Some(*request),
            _ => None,
        };
        let retry = match &request {
            Request::RetryCleanup { request } => Some(*request),
            _ => None,
        };
        let disable_receive = match &request {
            Request::DisableReceive { consent } => Some(*consent),
            _ => None,
        };
        let effects = self.model.request(request).map_err(refusal)?;
        let mut commands = self.effects(effects)?;
        if let Some(consent) = disable_receive {
            commands.extend(self.receive_end(consent)?);
        }
        if let Some(request) = bound_stop {
            if let Some(file) = self.files.get_mut(&request) {
                file.stopped = true;
            } else if !self.incoming.contains_key(&request) {
                return Err("The stop has no retained native file.".into());
            }
        }
        if let Some(request) = starting_stop {
            self.files
                .get_mut(&request)
                .expect("admitted source")
                .stopped = true;
            commands.push((request, helper::Action::Stop { transfer: None }));
        }
        if let Some(request) = retry {
            if !self.incoming.contains_key(&request) {
                commands.push((request, helper::Action::RetryCleanup));
            }
        }
        Ok(commands)
    }

    fn stop_all(&mut self) -> Result<Vec<(RequestId, helper::Action)>, String> {
        if self.closing {
            return Ok(vec![]);
        }
        self.closing = true;
        if let Some(recovery) = &self.recovery {
            let scan = recovery.scan;
            self.retire_preparations();
            return self.recovery_request(recovered::Request::Release { scan });
        }
        let effects = self.model.detach();
        let mut commands = self.effects(effects)?;
        self.retire_preparations();
        let preparations: Vec<_> = self
            .receiving
            .iter()
            .filter(|(_, mode)| !mode.ended)
            .map(|(request, _)| *request)
            .collect();
        for request in preparations {
            commands.extend(self.receive_end(request)?);
        }
        let requests: Vec<_> = self
            .files
            .iter()
            .filter(|(_, f)| !f.finished && f.result.is_none())
            .map(|(id, f)| stop_request_for_file(*id, f))
            .collect();
        for request in requests {
            commands.extend(self.request(request)?);
        }
        let receives: Vec<_> = self
            .model
            .snapshot()
            .transfers
            .into_iter()
            .filter(|transfer| {
                self.incoming.contains_key(&transfer.request)
                    && matches!(
                        transfer.phase,
                        Phase::AwaitingApproval
                            | Phase::Transferring
                            | Phase::Publishing
                            | Phase::Stopping
                    )
            })
            .filter_map(|transfer| transfer.identity)
            .collect();
        for transfer in receives {
            commands.extend(self.request(Request::Stop { transfer })?);
        }
        commands.extend(self.keep_retained()?);
        Ok(commands)
    }

    fn keep_retained(&mut self) -> Result<Vec<(RequestId, helper::Action)>, String> {
        if !self.closing {
            return Ok(vec![]);
        }
        let retained: Vec<_> = self
            .model
            .snapshot()
            .transfers
            .into_iter()
            .filter(|transfer| {
                self.incoming.contains_key(&transfer.request)
                    && matches!(transfer.phase, Phase::Retained { .. })
            })
            .filter_map(|transfer| Some((transfer.identity?, transfer.received?.stage)))
            .collect();
        let mut commands = vec![];
        for (transfer, stage) in retained {
            commands.extend(self.request(Request::KeepReceivedData { transfer, stage })?);
        }
        Ok(commands)
    }

    fn recovery_frame(
        &mut self,
        event: helper::Event,
    ) -> Result<Vec<(RequestId, helper::Action)>, String> {
        let scan = self
            .recovery
            .as_ref()
            .ok_or("No retained native scan.")?
            .scan;
        let actor = self.actor.as_mut().ok_or("The scan has no exact actor.")?;
        if actor.request != scan
            || actor.provider.is_some()
            || actor.scope.is_some()
            || actor.settlement.is_some()
            || event.version != 1
            || Some(event.serial) != actor.serial.checked_add(1)
        {
            return Err("The recovery update is stale or claims exchange authority.".into());
        }
        let actor_event = matches!(
            &event.detail,
            helper::Detail::ActorFinished | helper::Detail::ActorCleanupPending(_)
        );
        if actor_event && event.request != scan {
            return Err("The recovery actor header changed.".into());
        }
        if !actor_event && !matches!(&event.detail, helper::Detail::Recovery(_)) {
            return Err(
                "A recovery-only helper cannot claim provider or transfer authority.".into(),
            );
        }
        actor.serial = event.serial;
        match event.detail {
            helper::Detail::ActorCleanupPending(reason) => {
                self.actor.as_mut().expect("scan actor").cleanup_error = Some(reason.clone());
                self.problem(reason);
                Ok(vec![])
            }
            helper::Detail::ActorFinished => {
                if !self.recovery.as_ref().expect("scan").released
                    || self.recovery_operations.values().any(|op| !op.finished)
                {
                    return Err("The recovery helper ended before exact scan release.".into());
                }
                Ok(vec![])
            }
            helper::Detail::Recovery(detail) => self.recovery_event(event.request, detail),
            _ => unreachable!("validated recovery actor kind"),
        }
    }

    fn recovery_event(
        &mut self,
        request: RequestId,
        detail: helper::RecoveryDetail,
    ) -> Result<Vec<(RequestId, helper::Action)>, String> {
        use helper::RecoveryDetail as R;
        let native = self.recovery.as_ref().ok_or("No actual native scan.")?;
        let scan = native.scan;
        let scan_event = matches!(
            &detail,
            R::Entry(_)
                | R::Notice(_)
                | R::Scanned(_)
                | R::ReleaseRetained { .. }
                | R::Released { .. }
        );
        if (scan_event && request != scan)
            || (!scan_event && !self.recovery_operations.contains_key(&request))
            || native.released
        {
            return Err("The recovery update has no exact live owner.".into());
        }
        match detail {
            R::Entry(entry) => {
                let next_serial = (native.entries.len() as u64).checked_add(1);
                if native.scanned
                    || !next_serial
                        .is_some_and(|s| helper::valid_recovery_entry(scan, s, &entry, true))
                {
                    return Err(
                        "The inventory reused a row or claimed unsupported closed data.".into(),
                    );
                }
                self.recovery
                    .as_mut()
                    .expect("scan")
                    .entries
                    .insert(entry.id, *entry);
                Ok(vec![])
            }
            R::Notice(notice) => {
                if native.scanned {
                    return Err("The inventory notice arrived after completion.".into());
                }
                self.recovery.as_mut().expect("scan").notices.push(notice);
                Ok(vec![])
            }
            R::Scanned(result) => {
                if native.scanned || (result.is_err() && !native.entries.is_empty()) {
                    return Err("The scan completion repeated or lost partial inventory.".into());
                }
                let inventory = recovered::Inventory {
                    entries: native.entries.values().cloned().collect(),
                    notices: native.notices.clone(),
                };
                let empty = inventory.entries.is_empty();
                let effects = self
                    .model
                    .recovery_scanned(scan, result.map(|()| inventory))
                    .map_err(refusal)?;
                self.recovery.as_mut().expect("scan").scanned = true;
                let mut commands = self.effects(effects)?;
                if empty
                    && self.model.snapshot().recovered.scans.iter().any(|s| {
                        s.id == scan && s.phase == recovered::ScanPhase::Ready && !s.closing
                    })
                {
                    commands.extend(self.recovery_request(recovered::Request::Release { scan })?);
                }
                Ok(commands)
            }
            R::DirectoryAcquired { entry, directory } => {
                let op = self
                    .recovery_operations
                    .get_mut(&request)
                    .expect("known preparation");
                if op.entry != entry
                    || op.finished
                    || op.directory.is_some()
                    || !op.published_to_helper
                    || !op
                        .selection
                        .as_ref()
                        .is_some_and(|s| helper::directory_ack_matches(request, s, &directory))
                {
                    return Err("The recovery helper acquired a different chosen directory.".into());
                }
                op.directory = Some(directory);
                Ok(vec![])
            }
            R::Prepared { entry, destination } => {
                let op = self
                    .recovery_operations
                    .get_mut(&request)
                    .expect("known preparation");
                if op.entry != entry
                    || op.finished
                    || op.domain_admitted
                    || op.destination.is_some()
                    || op.directory.as_ref() != Some(&destination.directory)
                    || op.name.as_ref() != Some(&destination.name)
                {
                    return Err("The recovered Save changed its prepared destination.".into());
                }
                op.destination = Some(destination.clone());
                if op.stopped || self.closing {
                    return self.abandon_recovery_save(request);
                }
                match self
                    .model
                    .request(Request::Recovery(recovered::Request::Save {
                        id: request,
                        entry,
                        destination,
                    })) {
                    Ok(effects) => self.effects(effects),
                    Err(reason) => {
                        self.problem(refusal(reason));
                        self.abandon_recovery_save(request)
                    }
                }
            }
            R::SavePreparationFailed { entry, reason } => {
                let op = self
                    .recovery_operations
                    .get_mut(&request)
                    .expect("known preparation");
                if op.entry != entry || op.finished || op.domain_admitted {
                    return Err("Unrelated recovery preparation failure.".into());
                }
                op.problem = Some(reason.clone());
                self.problem(reason);
                self.abandon_recovery_save(request)
            }
            R::SaveAbandoned { entry, result } => {
                let op = self
                    .recovery_operations
                    .get_mut(&request)
                    .expect("known preparation");
                if op.entry != entry || !op.abandoning || op.domain_admitted || op.finished {
                    return Err(
                        "The recovered Save retirement is stale or already published.".into(),
                    );
                }
                op.abandoning = false;
                op.finished = result.is_ok();
                op.problem = result.as_ref().err().cloned();
                if let Err(reason) = result {
                    self.problem(reason);
                }
                self.recovery_maybe_release()
            }
            R::Publication { entry, result } => {
                let op = &self.recovery_operations[&request];
                if op.entry != entry || !op.domain_admitted || op.finished || op.cleanup.is_some() {
                    return Err("The recovery publication has no exact live operation.".into());
                }
                let effects = self
                    .model
                    .recovery_publication_result(request, result.into())
                    .map_err(refusal)?;
                self.effects(effects)
            }
            R::Cleanup {
                entry,
                attempt,
                retained,
                result,
            } => {
                let op = &self.recovery_operations[&request];
                let ticket = domain::CleanupId { request, attempt };
                if op.entry != entry || op.finished || op.cleanup != Some((ticket, retained)) {
                    return Err(
                        "The recovery cleanup changed its exact attempt or disposition.".into(),
                    );
                }
                let effects = self
                    .model
                    .recovery_cleaned(ticket, result.clone())
                    .map_err(refusal)?;
                let op = self
                    .recovery_operations
                    .get_mut(&request)
                    .expect("exact operation");
                op.cleanup = None;
                op.finished = result.is_ok();
                op.problem = result.as_ref().err().cloned();
                if let Err(reason) = result {
                    self.problem(reason);
                }
                self.effects(effects)
            }
            R::ReleaseRetained { attempt, entry } => {
                let native = self.recovery.as_mut().expect("scan");
                if native.release != Some(domain::CleanupId { request, attempt })
                    || !native.entries.contains_key(&entry)
                    || !native.retained.insert(entry)
                {
                    return Err("The scan release repeated or changed a retained row.".into());
                }
                Ok(vec![])
            }
            R::Released { attempt, result } => {
                let native = self.recovery.as_ref().expect("scan");
                let ticket = domain::CleanupId { request, attempt };
                if native.release != Some(ticket)
                    || self.recovery_operations.values().any(|op| !op.finished)
                {
                    return Err(
                        "The scan release belongs to another attempt or unfinished work.".into(),
                    );
                }
                let receipt = recovered::Released {
                    scan,
                    retained: native.retained.iter().copied().collect(),
                };
                let effects = self
                    .model
                    .recovery_released(ticket, result.clone().map(|()| receipt))
                    .map_err(refusal)?;
                let native = self.recovery.as_mut().expect("scan");
                native.release = None;
                native.retained.clear();
                native.released = result.is_ok();
                if let Err(reason) = result {
                    self.problem(reason);
                }
                self.effects(effects)
            }
        }
    }

    fn event(&mut self, event: helper::Event) -> Result<Vec<(RequestId, helper::Action)>, String> {
        if self.checking.is_some()
            && !matches!(
                &event.detail,
                helper::Detail::Admitted { .. }
                    | helper::Detail::SourceInspected { .. }
                    | helper::Detail::Finished(_)
                    | helper::Detail::ProviderSettled(_)
                    | helper::Detail::ActorFinished
            )
        {
            return Err("The file access check returned a transfer operation.".into());
        }
        if self.recovery.is_some() {
            return self.recovery_frame(event);
        }
        let receive_event = match &event.detail {
            helper::Detail::Receive(helper::ReceiveDetail::Offer(offer)) => {
                offer.transfer.request == event.request
                    && self.receiving.values().any(|mode| {
                        mode.consent.is_some()
                            && !mode.ended
                            && mode.incoming_owner == event.request.owner
                    })
            }
            helper::Detail::Receive(_) => {
                self.receiving
                    .get(&event.request)
                    .is_some_and(|mode| !mode.ended)
                    || self
                        .incoming
                        .get(&event.request)
                        .is_some_and(|incoming| !incoming.finished)
            }
            helper::Detail::Refused(_) => self
                .receiving
                .get(&event.request)
                .is_some_and(|mode| !mode.ended),
            _ => false,
        };
        let actor = self
            .actor
            .as_mut()
            .ok_or("The helper update has no current actor.")?;
        let actor_event = matches!(
            &event.detail,
            helper::Detail::ActorFinished
                | helper::Detail::ActorCleanupPending(_)
                | helper::Detail::ProviderSettled(_)
                | helper::Detail::ProviderScope(_)
        );
        if event.version != 1
            || Some(event.serial) != actor.serial.checked_add(1)
            || (actor_event && event.request != actor.request)
            || (!actor_event
                && !receive_event
                && !self.files.get(&event.request).is_some_and(|f| !f.finished))
            || (actor.settlement.is_some()
                && !matches!(&event.detail, helper::Detail::ActorFinished))
        {
            return Err("The file helper returned a stale or unrelated update.".into());
        }
        actor.serial = event.serial;
        let id = event.request;
        match event.detail {
            helper::Detail::ProviderScope(scope) => {
                let actor = self.actor.as_mut().expect("current actor");
                if actor.scope.is_some()
                    || !scope.valid(actor.request)
                    || actor
                        .provider
                        .as_ref()
                        .is_some_and(|provider| *provider != scope.provider)
                {
                    return Err(
                        "The provider scope is stale or unrelated to this exact actor.".into(),
                    );
                }
                actor.provider = Some(scope.provider.clone());
                actor.scope = Some(scope);
                Ok(vec![])
            }
            helper::Detail::Admitted { source, .. } => {
                if self.files.values().any(|file| {
                    file.source
                        .as_ref()
                        .is_some_and(|previous| previous.lease == source.lease)
                }) {
                    return Err("The helper reused another source lease.".into());
                }
                let file = self.files.get_mut(&id).expect("validated source request");
                if file.source.is_some()
                    || source.lease != id.serial
                    || source.size.is_none()
                    || source.device != file.admission.selection.device()
                    || source.inode != file.admission.selection.inode()
                    || source.display_name != file.admission.display_name
                {
                    return Err("The helper opened a different source file.".into());
                }
                file.source = Some(source);
                // This ACK proves only exact source acquisition (legacy support strings are not
                // runtime admission evidence), while startup errors arrive via Refused/cleanup
                // events.
                // Provider still requires the actor's exact native scope before Model Send and
                // Begin.
                Ok(vec![])
            }
            helper::Detail::Provider(provider) => {
                if self
                    .files
                    .get(&id)
                    .is_some_and(|file| file.device.is_none())
                {
                    return Err("A file access check cannot admit a Bluetooth provider.".into());
                }
                self.validate_actor_provider(
                    &provider,
                    "The helper returned a different provider identity.",
                )?;
                let file = self.files.get_mut(&id).expect("validated source request");
                if file.provider.is_some() {
                    return Err("The provider admission was repeated.".into());
                }
                let source = file
                    .source
                    .clone()
                    .ok_or("The provider has no admitted source.")?;
                file.provider = Some(provider.clone());
                self.actor.as_mut().expect("current actor").provider = Some(provider.clone());
                if file.stopped {
                    self.model.retire_request_reservation(id);
                    return Ok(vec![(id, helper::Action::Stop { transfer: None })]);
                }
                if let Some(reason) = file.problem.clone() {
                    file.stopped = true;
                    self.model.retire_request_reservation(id);
                    self.problem(reason);
                    return Ok(vec![(id, helper::Action::Stop { transfer: None })]);
                }
                let device = file
                    .device
                    .clone()
                    .ok_or("No transfer device was admitted.")?;
                let effects = self
                    .model
                    .provider_changed(Some(provider.clone()))
                    .map_err(refusal)?;
                let mut commands = self.effects(effects)?;
                match self.model.request(Request::Send {
                    id,
                    provider,
                    device,
                    source,
                }) {
                    Ok(effects) => commands.extend(self.effects(effects)?),
                    Err(reason) => {
                        self.model.retire_request_reservation(id);
                        let reason = refusal(reason);
                        self.files.get_mut(&id).expect("admitted source").problem =
                            Some(reason.clone());
                        self.problem(reason);
                        commands.push((id, helper::Action::Stop { transfer: None }));
                    }
                }
                Ok(commands)
            }
            helper::Detail::Bound(transfer) => {
                if transfer.request != id {
                    return Err("The transfer belongs to another source request.".into());
                }
                let effects = self.model.bound(transfer.clone()).map_err(refusal)?;
                self.files.get_mut(&id).expect("admitted source").bound = Some(transfer);
                self.effects(effects)
            }
            helper::Detail::Progress { transfer, progress } => {
                if transfer.request != id {
                    return Err("The progress belongs to another source request.".into());
                }
                let effects = self.model.progress(&transfer, progress).map_err(refusal)?;
                self.effects(effects)
            }
            helper::Detail::CancelAcknowledged(transfer) => {
                if transfer.request != id || self.files[&id].bound.as_ref() != Some(&transfer) {
                    return Err(
                        "The cancellation acknowledgement belongs to another transfer.".into(),
                    );
                }
                Ok(vec![]) // An ACK grants no terminal or cleanup authority.
            }
            helper::Detail::StopRequested => Ok(vec![]),
            helper::Detail::Settling(result) => self.settling(id, result),
            helper::Detail::Finished(result) => {
                if self.files[&id].device.is_none() {
                    if self.files[&id].source.is_some()
                        || !matches!(result, helper::NativeResult::Failed { transferred: 0, .. })
                    {
                        return Err("The file check returned an invalid refusal.".into());
                    }
                    let file = self.files.get_mut(&id).expect("checked source");
                    file.finished = true;
                    if let helper::NativeResult::Failed { reason, .. } = &result {
                        file.problem = Some(failure(reason));
                    }
                    self.problem(crate::service_locale::deferred("The file access check could not acquire the selected file. No data was sent.", &[]));
                    return Ok(vec![]);
                }
                if self.files[&id].result.is_none() {
                    if !matches!(&result, helper::NativeResult::Failed { transferred: 0, .. })
                        || self.files[&id].source.is_some()
                    {
                        return Err(
                            "The helper skipped the exact terminal result before cleanup.".into(),
                        );
                    }
                    self.settling(id, result.clone())?;
                }
                if self.files[&id].result.as_ref() != Some(&result) {
                    return Err("The cleanup receipt changed the transfer result.".into());
                }
                if let Some(ticket) = self.files[&id].cleanup {
                    let effects = self.model.cleaned(ticket, Ok(())).map_err(refusal)?;
                    self.effects(effects)?;
                }
                self.files.get_mut(&id).expect("current source").finished = true;
                if !self.files[&id].domain_admitted {
                    self.model.retire_request_reservation(id);
                }
                Ok(vec![])
            }
            helper::Detail::CleanupPending(reason) => {
                self.files.get_mut(&id).expect("current source").problem = Some(reason.clone());
                if let Some(ticket) = self.files[&id].cleanup {
                    self.model
                        .cleaned(ticket, Err(reason.clone()))
                        .map_err(refusal)?;
                }
                self.problem(reason);
                Ok(vec![])
            }
            helper::Detail::Refused(reason) => {
                self.problem(reason);
                if self.receiving.contains_key(&id) {
                    return self.request(Request::StopStarting { request: id });
                }
                let file = &self.files[&id];
                if file.result.is_some() {
                    return Ok(vec![]);
                }
                if file.stopped {
                    return Err("The helper refused to stop its exact file request.".into());
                }
                self.request(stop_request_for_file(id, file))
            }
            helper::Detail::ActorCleanupPending(reason) => {
                self.actor.as_mut().expect("current actor").cleanup_error = Some(reason.clone());
                self.problem(reason);
                Ok(vec![])
            }
            helper::Detail::Receive(detail) => self.receive_event(id, detail),
            helper::Detail::Recovery(_) => {
                Err("A recovery update entered an exchange helper.".into())
            }
            helper::Detail::ProviderSettled(settlement) => {
                let actor = self.actor.as_ref().expect("validated actor");
                if settlement.actor != id
                    || settlement.actor != actor.request
                    || settlement.provider != actor.provider
                    || actor.settlement.is_some()
                    || !self.owned_work_finished()
                {
                    return Err(
                        "The provider settlement is stale or its owned work is unfinished.".into(),
                    );
                }
                // This observation certifies owned-resource finalization only.
                // Unconfirmed profile cleanup neither changes the file outcome
                // nor creates new native work or a positive release claim.
                if self.checking.is_some() {
                    if settlement.provider.is_some()
                        || settlement.profile != protocol::ProfileFinalization::NotAcquired
                    {
                        return Err(
                            "The inspection unexpectedly acquired a Bluetooth provider.".into()
                        );
                    }
                } else {
                    self.model
                        .provider_settled(settlement.clone())
                        .map_err(refusal)?;
                }
                let actor = self.actor.as_mut().expect("validated actor");
                actor.settlement = Some(settlement);
                actor.cleanup_error = None;
                Ok(vec![])
            }
            helper::Detail::ActorFinished => {
                if !self.owned_work_finished()
                    || self
                        .actor
                        .as_ref()
                        .is_none_or(|actor| actor.settlement.is_none())
                {
                    return Err(
                        "The helper ended before exact file and provider finalization were accounted for."
                            .into(),
                    );
                }
                Ok(vec![]) // Still retain Client until reap succeeds.
            }
            helper::Detail::SourceInspected { context } => {
                let file = self
                    .files
                    .get_mut(&id)
                    .ok_or("No file check was admitted.")?;
                if self.checking != Some(id) || file.device.is_some() || file.source.is_none() {
                    return Err("The source check has no exact held acquisition.".into());
                }
                file.inspection = Some(context);
                file.finished = true;
                Ok(vec![])
            }
        }
    }

    fn receive_event(
        &mut self,
        request: RequestId,
        detail: helper::ReceiveDetail,
    ) -> Result<Vec<(RequestId, helper::Action)>, String> {
        use helper::ReceiveDetail as R;
        let identity = match &detail {
            R::Offer(offer)
            | R::OfferEnded { offer, .. }
            | R::RejectedReleased(offer)
            | R::AuthorizationFailed { offer, .. } => Some(&offer.transfer),
            R::Progress { transfer, .. }
            | R::Data { transfer, .. }
            | R::Failed { transfer, .. }
            | R::Publication { transfer, .. }
            | R::Cleanup { transfer, .. }
            | R::Kept { transfer, .. } => Some(transfer),
            R::KeptAdopted { receipt, .. } => Some(&receipt.transfer),
            _ => None,
        };
        if identity.is_some_and(|transfer| transfer.request != request) {
            return Err("The receive event header belongs to another exact transfer.".into());
        }
        match detail {
            R::DirectoryAcquired { directory } => {
                let mode = self
                    .receiving
                    .get_mut(&request)
                    .ok_or("The directory acquisition has no pending choice.")?;
                if mode.directory.is_some()
                    || !helper::directory_ack_matches(request, &mode.selection, &directory)
                {
                    return Err("The helper acquired a different chosen directory.".into());
                }
                mode.directory = Some(directory);
                Ok(vec![])
            }
            R::Prepared {
                provider,
                bluez,
                directory,
                incoming_owner,
            } => {
                self.validate_actor_provider(
                    &provider,
                    "The receive preparation changed provider identity.",
                )?;
                let mode = self
                    .receiving
                    .get_mut(&request)
                    .ok_or("The receive preparation has no actual chosen directory.")?;
                if mode.consent.is_some()
                    || mode.directory.as_ref() != Some(&directory)
                    || mode.bluez != bluez
                    || mode.incoming_owner != incoming_owner
                    || !helper::directory_ack_matches(request, &mode.selection, &directory)
                {
                    return Err("The prepared receive scope or directory is unrelated.".into());
                }
                let consent = ReceiveConsent {
                    id: request,
                    provider: provider.clone(),
                    directory,
                };
                mode.consent = Some(consent.clone());
                self.actor.as_mut().expect("current actor").provider = Some(provider.clone());
                if mode.stopped || self.support.receive_unavailable.is_some() {
                    return self.receive_end(request);
                }
                let effects = self
                    .model
                    .provider_changed(Some(provider))
                    .map_err(refusal)?;
                let mut commands = self.effects(effects)?;
                let effects = match self.model.request(Request::EnableReceive(consent)) {
                    Ok(effects) => effects,
                    Err(reason) => {
                        self.model.retire_request_reservation(request);
                        return Err(refusal(reason));
                    }
                };
                self.receiving
                    .get_mut(&request)
                    .expect("prepared mode")
                    .domain_admitted = true;
                commands.extend(self.effects(effects)?);
                Ok(commands)
            }
            R::Ready(consent) => {
                let mode = self
                    .receiving
                    .get(&request)
                    .ok_or("The ready agent has no retained consent.")?;
                if mode.consent.as_ref() != Some(&consent) || !mode.domain_admitted || mode.ready {
                    return Err("The receive-ready receipt is stale or unrelated.".into());
                }
                if mode.stopped {
                    // A registration reply can race an already sent End.
                    // Keep retirement pending; never revive revoked consent.
                    return self.receive_end(request);
                }
                self.model.agent_ready(&consent).map_err(refusal)?;
                self.receiving.get_mut(&request).expect("ready mode").ready = true;
                Ok(vec![])
            }
            R::Offer(offer) => {
                if offer.transfer.request != request
                    || !offer.transfer.valid()
                    || offer.authorization_serial == 0
                    || self.incoming.contains_key(&request)
                {
                    return Err("The incoming authorization identity is invalid or reused.".into());
                }
                let mode = self
                    .receiving
                    .get_mut(&offer.consent)
                    .ok_or("The incoming offer has no exact prepared consent.")?;
                if mode.ended
                    || !mode.domain_admitted
                    || mode.incoming_owner != request.owner
                    || Some(request.serial) != mode.high.checked_add(1)
                    || mode
                        .consent
                        .as_ref()
                        .is_none_or(|consent| consent.provider != offer.transfer.provider)
                    || mode.bluez != offer.transfer.device.bluez
                {
                    return Err(
                        "The incoming owner, provider or Bluetooth binding was never admitted."
                            .into(),
                    );
                }
                mode.high = request.serial;
                self.incoming.insert(
                    request,
                    NativeIncoming {
                        offer: offer.clone(),
                        domain_admitted: false,
                        cleanup: None,
                        release_pending: false,
                        authorized: false,
                        close_error: None,
                        keep: None,
                        adoption: None,
                        adoption_pending: false,
                        adoption_error: None,
                        finished: false,
                    },
                );
                let effects = self.model.incoming(offer).map_err(refusal)?;
                let admitted = self
                    .model
                    .snapshot()
                    .transfers
                    .iter()
                    .any(|transfer| transfer.request == request);
                self.incoming
                    .get_mut(&request)
                    .expect("new incoming")
                    .domain_admitted = admitted;
                self.effects(effects)
            }
            R::OfferEnded { offer, reason } => {
                let incoming = self.exact_incoming(&offer.transfer)?;
                if incoming.offer != offer {
                    return Err("Another authorization callback was retired.".into());
                }
                let authorized = incoming.authorized;
                self.problem(reason);
                if authorized {
                    // Expiry can race a dispatched approval or partial filename
                    // reply. Keep the exact stage and force a close witness.
                    if self.record_authorized_close_error(request) {
                        return self.request(Request::Stop {
                            transfer: offer.transfer,
                        });
                    }
                    return Ok(vec![]);
                }
                if !self.incoming[&request].domain_admitted {
                    let incoming = self.incoming.get_mut(&request).expect("pending callback");
                    if incoming.release_pending {
                        return Err("The rejected callback retirement was repeated.".into());
                    }
                    incoming.release_pending = true;
                    return Ok(vec![(
                        request,
                        helper::Action::Receive(helper::ReceiveAction::ReleaseRejected { offer }),
                    )]);
                }
                let transfer = self
                    .model
                    .snapshot()
                    .transfers
                    .into_iter()
                    .find(|transfer| transfer.request == request)
                    .ok_or("The expired offer is no longer retained.")?;
                if matches!(transfer.phase, Phase::Cleaning { .. }) {
                    return Ok(vec![]);
                }
                if !matches!(transfer.phase, Phase::AwaitingApproval) {
                    return Err(
                        "Authorization retirement cannot prove cleanup of an approved file.".into(),
                    );
                }
                let effects = self
                    .model
                    .request(Request::Refuse { offer })
                    .map_err(refusal)?;
                self.effects(
                    effects
                        .into_iter()
                        .filter(|effect| !matches!(effect, domain::Effect::Reject(_)))
                        .collect(),
                )
            }
            R::RejectedReleased(offer) => {
                let incoming = self.exact_incoming(&offer.transfer)?;
                if incoming.offer != offer || incoming.domain_admitted || !incoming.release_pending
                {
                    return Err("The rejected-offer release has no exact pending request.".into());
                }
                self.incoming
                    .get_mut(&request)
                    .expect("rejected callback")
                    .finished = true;
                Ok(vec![])
            }
            R::AuthorizationFailed { offer, reason } => {
                let incoming = self.exact_incoming(&offer.transfer)?;
                if incoming.offer != offer || !incoming.authorized {
                    return Err("The never-granted proof has no exact dispatched approval.".into());
                }
                // Only the retained native owner may emit this proof category.
                // Generic Failed, timeout and missing Active are insufficient.
                let effects = self
                    .model
                    .authorization_failed(&offer, Failure::Provider(reason.clone()))
                    .map_err(refusal)?;
                self.incoming
                    .get_mut(&request)
                    .expect("no-grant receive")
                    .close_error = None;
                self.problem(reason);
                self.effects(effects)
            }
            R::Progress { transfer, progress } => {
                self.exact_incoming(&transfer)?;
                // Going past the announced size stops the receive the way the
                // person's Stop does; the page says why it stopped.
                let effects = self.model.progress(&transfer, progress).map_err(refusal)?;
                self.effects(effects)
            }
            R::Data {
                transfer,
                data,
                provider_failed,
            } => {
                self.exact_incoming(&transfer)?;
                if data.stage.lease != request.serial || transfer.request != request {
                    return Err("The received stage has another request identity.".into());
                }
                if !matches!(
                    &data.completeness,
                    protocol::Completeness::Unconfirmed { .. }
                ) {
                    return Err(
                        "The installed provider cannot prove complete incoming data.".into(),
                    );
                }
                if provider_failed {
                    self.problem(
                        "The provider failed; the exact closed received data is retained.",
                    );
                }
                let effects = self.model.receive_data(&transfer, data).map_err(refusal)?;
                self.incoming
                    .get_mut(&request)
                    .expect("received stage")
                    .close_error = None;
                self.effects(effects)
            }
            R::Failed { transfer, reason } => {
                let incoming = self.exact_incoming(&transfer)?;
                let authorized = incoming.authorized;
                let offer = incoming.offer.clone();
                self.problem(reason);
                if authorized {
                    // A failure string cannot authorize losing actual bytes.
                    // Retain native ownership until an exact closed Data receipt.
                    self.record_authorized_close_error(request);
                    return Ok(vec![]);
                }
                if self.incoming[&request].domain_admitted {
                    if self.model.snapshot().transfers.iter().any(|transfer| {
                        transfer.request == request
                            && matches!(transfer.phase, Phase::Cleaning { .. })
                    }) {
                        return Ok(vec![]);
                    }
                    let effects = self
                        .model
                        .request(Request::Refuse { offer })
                        .map_err(refusal)?;
                    self.effects(effects)
                } else {
                    Ok(vec![(
                        request,
                        helper::Action::Receive(helper::ReceiveAction::Reject { offer }),
                    )])
                }
            }
            R::Publication { transfer, result } => {
                self.exact_incoming(&transfer)?;
                let effects = self
                    .model
                    .publication_result(&transfer, result.into())
                    .map_err(refusal)?;
                self.effects(effects)
            }
            R::Cleanup {
                transfer,
                attempt,
                retained,
                result,
            } => {
                let incoming = self.exact_incoming(&transfer)?;
                let ticket = incoming
                    .cleanup
                    .filter(|(ticket, retain)| {
                        ticket.request == request
                            && ticket.attempt == attempt
                            && *retain == retained
                    })
                    .map(|(ticket, _)| ticket)
                    .ok_or("The incoming cleanup ticket or retention disposition is stale.")?;
                let succeeded = result.is_ok();
                let problem = result.as_ref().err().cloned();
                let effects = self.model.cleaned(ticket, result).map_err(refusal)?;
                let incoming = self
                    .incoming
                    .get_mut(&request)
                    .expect("exact incoming cleanup");
                incoming.cleanup = None;
                incoming.finished = succeeded && !retained;
                if let Some(problem) = problem {
                    self.problem(problem);
                }
                let mut commands = self.effects(effects)?;
                commands.extend(self.keep_retained()?);
                Ok(commands)
            }
            R::Kept {
                transfer,
                attempt,
                result,
            } => {
                let incoming = self.exact_incoming(&transfer)?;
                let ticket = incoming
                    .keep
                    .filter(|ticket| ticket.request == request && ticket.attempt == attempt)
                    .ok_or("The durable-custody result has no exact pending attempt.")?;
                let result = *result;
                if let Ok(receipt) = &result {
                    let actor = self.actor.as_ref().expect("current actor");
                    let scope = actor
                        .scope
                        .as_ref()
                        .ok_or("The actor has no verified native storage scope.")?;
                    if receipt.transfer != transfer
                        || receipt.recovery.launch != actor.request
                        || receipt.transfer.provider != scope.provider
                        || !scope.matches(&receipt.recovery)
                        || receipt.recovery.bytes != receipt.data.stage.bytes
                    {
                        return Err("The kept-data receipt belongs to another launch, scope, transfer or payload.".into());
                    }
                }
                let adopted = result.as_ref().ok().cloned();
                let problem = result.as_ref().err().cloned();
                let effects = self.model.kept(ticket, result).map_err(refusal)?;
                let incoming = self.incoming.get_mut(&request).expect("kept stage");
                incoming.keep = None;
                let mut commands = vec![];
                if let Some(receipt) = adopted {
                    incoming.adoption = Some((ticket, receipt.clone()));
                    incoming.adoption_pending = true;
                    commands.push((
                        request,
                        helper::Action::Receive(helper::ReceiveAction::AdoptKept {
                            attempt,
                            receipt,
                        }),
                    ));
                }
                if let Some(problem) = problem {
                    self.problem(problem);
                }
                commands.extend(self.effects(effects)?);
                Ok(commands)
            }
            R::KeptAdopted {
                attempt,
                receipt,
                result,
            } => {
                let incoming = self.exact_incoming(&receipt.transfer)?;
                if !incoming.adoption_pending
                    || !incoming
                        .adoption
                        .as_ref()
                        .is_some_and(|(ticket, expected)| {
                            ticket.attempt == attempt && *expected == receipt
                        })
                {
                    return Err(
                        "The durable-custody adoption acknowledgement is stale or unrelated."
                            .into(),
                    );
                }
                let incoming = self.incoming.get_mut(&request).expect("exact adoption");
                incoming.adoption_pending = false;
                incoming.adoption_error = result.as_ref().err().cloned();
                if result.is_ok() {
                    incoming.adoption = None;
                    incoming.finished = true;
                }
                if let Err(problem) = result {
                    self.problem(problem);
                }
                Ok(vec![])
            }
            R::Ended { consent, result } => {
                let mode = self
                    .receiving
                    .get_mut(&request)
                    .ok_or("The receive retirement has no exact retained preparation.")?;
                if consent != request || !mode.end_pending {
                    return Err("The receive retirement was not requested or is stale.".into());
                }
                mode.end_pending = false;
                mode.ready = false;
                mode.problem = result.as_ref().err().cloned();
                if !mode.domain_admitted || mode.unregister_waiting {
                    self.finish_receive_end(request, result)?;
                } else {
                    // Revoke callbacks immediately; consume the saved result
                    // when per-file accounting permits final agent retirement.
                    mode.end_result = Some(result.clone());
                    if let Err(problem) = result {
                        self.problem(problem);
                    }
                }
                Ok(vec![])
            }
        }
    }

    fn finish_receive_end(
        &mut self,
        request: RequestId,
        result: Result<(), String>,
    ) -> Result<(), String> {
        let mode = self
            .receiving
            .get_mut(&request)
            .ok_or("No retained receive retirement.")?;
        if mode.domain_admitted {
            if !mode.unregister_waiting {
                return Err("The model has not requested final agent retirement.".into());
            }
            self.model
                .agent_unregistered(
                    mode.consent.as_ref().expect("admitted consent"),
                    result.clone(),
                )
                .map_err(refusal)?;
        }
        mode.unregister_waiting = false;
        mode.ended = result.is_ok();
        mode.problem = result.as_ref().err().cloned();
        if let Err(problem) = result {
            self.problem(problem);
        }
        Ok(())
    }

    fn settling(
        &mut self,
        id: RequestId,
        result: helper::NativeResult,
    ) -> Result<Vec<(RequestId, helper::Action)>, String> {
        let file = self
            .files
            .get_mut(&id)
            .ok_or("The result has no current source.")?;
        if file.result.is_some() {
            return Err("The helper repeated a terminal result.".into());
        }
        file.result = Some(result.clone());
        if !file.domain_admitted {
            file.stopped = true;
            self.model.retire_request_reservation(id);
            match result {
                helper::NativeResult::Complete { .. } => {
                    return Err("An unadmitted file cannot complete a send.".into())
                }
                helper::NativeResult::Failed { ref reason, .. } => self.problem(failure(reason)),
                helper::NativeResult::Cancelled { .. } => self.failed = true,
            }
            return Ok(vec![]);
        }
        let bound = file.bound.clone();
        let provider = file.provider.clone().expect("domain-admitted provider");
        let effects = if let Some(transfer) = bound {
            let previous = self
                .model
                .snapshot()
                .transfers
                .into_iter()
                .find(|t| t.request == id)
                .expect("admitted model transfer")
                .progress;
            let (bytes, native) = match result {
                helper::NativeResult::Complete {
                    advertised_size,
                    observed_transferred,
                } => (
                    observed_transferred,
                    domain::ProviderResult::CompleteReported {
                        advertised_size,
                        observed_transferred,
                    },
                ),
                helper::NativeResult::Cancelled { transferred } => {
                    (transferred, domain::ProviderResult::Cancelled)
                }
                helper::NativeResult::Failed {
                    transferred,
                    reason,
                } => (transferred, domain::ProviderResult::Failed(reason)),
            };
            let native = if self
                .model
                .progress(
                    &transfer,
                    Progress {
                        transferred: bytes,
                        total: previous.total,
                    },
                )
                .is_err()
            {
                domain::ProviderResult::Failed(Failure::InvalidProgress)
            } else {
                native
            };
            self.model
                .provider_result(&transfer, native)
                .map_err(refusal)?
        } else {
            let reason = match result {
                helper::NativeResult::Failed { reason, .. } => reason,
                helper::NativeResult::Cancelled { .. } => {
                    self.model
                        .request(Request::StopStarting { request: id })
                        .map_err(refusal)?;
                    Failure::Refused
                }
                helper::NativeResult::Complete { .. } => {
                    return Err("An unbound send cannot report completion.".into())
                }
            };
            self.model
                .start_failed(id, &provider, reason)
                .map_err(refusal)?
        };
        let commands = self.effects(effects)?;
        let failed = self
            .model
            .snapshot()
            .transfers
            .into_iter()
            .find(|t| t.request == id)
            .and_then(|t| match t.phase {
                Phase::Cleaning {
                    outcome: Outcome::Failed { reason, .. },
                    ..
                } => Some(failure(&reason)),
                _ => None,
            });
        if let Some(reason) = failed {
            self.problem(reason);
        }
        if matches!(
            &self.files[&id].result,
            Some(helper::NativeResult::Cancelled { .. })
        ) {
            self.failed = true;
        }
        Ok(commands)
    }

    fn reaped(&mut self) -> Result<(), String> {
        if let Some(native) = &self.recovery {
            if !native.released || self.recovery_operations.values().any(|op| !op.finished) {
                return Err("The exact native scan release is still missing.".into());
            }
            self.recovery_operations.clear();
            self.recovery = None;
            self.actor = None;
            return Ok(());
        }
        if !self.owned_work_finished() {
            return Err("The helper still owns unfinished file cleanup.".into());
        }
        if self
            .actor
            .as_ref()
            .is_none_or(|actor| actor.settlement.is_none())
        {
            return Err("The exact provider finalization observation is still missing.".into());
        }
        self.retire_unadmitted();
        if let Some(id) = self.checking.take() {
            if let Some(file) = self.files.get(&id) {
                let report = serde_json::json!({"schema":1,"mode":"normal_settings_source_acquisition","request":id,"context":file.inspection,"source_acquired":file.source.is_some(),"problem":file.problem,"helper_reaped":true,"provider_started":false,"transfer_readiness":"unverified"});
                seeddesk_app_storage::diagnostic::diagnostic_line(format_args!(
                    "settings: obex-file-access {report}"
                ));
                if file.inspection.is_some() {
                    self.notice = Some(crate::service_locale::deferred(
                        "Settings confirmed file access. No data was sent.",
                        &[],
                    ));
                }
            }
        }
        self.files.clear();
        self.receiving.clear();
        self.incoming.clear();
        self.actor = None;
        // provider_settled already retires only the exact matching provider.
        // An old actor's reap cannot clear a replacement provider.
        Ok(())
    }

    fn lost(&mut self, reason: &str) {
        self.checking = None;
        self.connection_failed(reason);
        if let Some(native) = &self.recovery {
            // Exact helper reap closes published parent-FD consumers; it does
            // not prove scan storage finalization. Preserve an accepted native
            // release, otherwise keep the model's uncertainty and exact rows.
            if native.released {
                self.recovery = None;
                self.recovery_operations.clear();
            }
            self.actor = None;
            return;
        }
        self.files.clear();
        self.receiving.clear();
        // A Kept row was applied before its adoption command. Losing that
        // command's ACK does not prove the custody handoff; retain its exact
        // accounting and never retarget it through a replacement helper.
        self.incoming
            .retain(|_, incoming| incoming.adoption.is_some());
        for incoming in self.incoming.values_mut() {
            incoming.adoption_pending = false;
            incoming.adoption_error = Some(IPC_UNCONFIRMED.into());
        }
        self.actor = None;
    }

    fn connection_failed(&mut self, reason: &str) {
        // The broken IPC path will never perform a later model admission.
        // Native process/storage ownership remains retained independently.
        self.retire_unadmitted();
        if self.recovery.is_some() {
            let tickets: Vec<_> = self
                .recovery_operations
                .values()
                .filter_map(|op| op.cleanup.map(|v| v.0))
                .collect();
            for ticket in tickets {
                let _ = self
                    .model
                    .recovery_cleaned(ticket, Err(RECOVERY_UNCONFIRMED.into()));
            }
            if let Some(ticket) = self.recovery.as_ref().and_then(|native| native.release) {
                let _ = self
                    .model
                    .recovery_released(ticket, Err(RECOVERY_UNCONFIRMED.into()));
            }
            if let Some(actor) = &mut self.actor {
                actor.cleanup_error = Some(reason.into());
            }
            self.problem(format!("{reason} {RECOVERY_UNCONFIRMED}"));
            return;
        }
        if let Some(actor) = self
            .actor
            .as_mut()
            .filter(|actor| actor.settlement.is_some())
        {
            // The authenticated owned-resource receipt remains true if this
            // final helper wait fails. Retain the helper guard separately;
            // neither erase the observation nor retire another provider.
            actor.cleanup_error = Some(reason.into());
            self.problem(reason);
            return;
        }
        // Exact helper reap alone cannot prove native provider/session/alias
        // cleanup. Keep provisional failures and exact cleanup errors visible.
        let effects = self.model.provider_changed(None).unwrap_or_default();
        let _ = self.effects(effects);
        let tickets: Vec<_> = self
            .files
            .values()
            .filter_map(|f| f.cleanup)
            .chain(
                self.incoming
                    .values()
                    .filter_map(|incoming| incoming.cleanup.map(|(ticket, _)| ticket)),
            )
            .collect();
        for ticket in tickets {
            let _ = self.model.cleaned(ticket, Err(IPC_UNCONFIRMED.into()));
        }
        let keeps: Vec<_> = self
            .incoming
            .values()
            .filter_map(|incoming| incoming.keep)
            .collect();
        for ticket in keeps {
            let _ = self.model.kept(ticket, Err(IPC_UNCONFIRMED.into()));
        }
        if let Some(actor) = &mut self.actor {
            actor.cleanup_error = Some(IPC_UNCONFIRMED.into());
        }
        self.problem(format!("{reason} {IPC_UNCONFIRMED}"));
    }
}

fn refusal(reason: domain::Refusal) -> String {
    match reason {
        domain::Refusal::Unavailable(reason) => reason,
        domain::Refusal::InvalidName => "The approved file name is invalid.".into(),
        domain::Refusal::InvalidProgress => {
            "The Bluetooth service returned inconsistent file progress.".into()
        }
        domain::Refusal::WrongPhase => {
            "This file request can no longer perform that action.".into()
        }
        domain::Refusal::InvalidIdentity
        | domain::Refusal::DuplicateRequest
        | domain::Refusal::Stale => {
            "This file request belongs to an older file, device or connection.".into()
        }
    }
}

fn failure(reason: &Failure) -> String {
    match reason {
        Failure::Provider(reason) | Failure::Publication(reason) => reason.clone(),
        Failure::ProviderLost => "The Bluetooth file service connection ended.".into(),
        Failure::Refused => "The Bluetooth file request was refused.".into(),
        Failure::InvalidProgress => {
            "The Bluetooth service returned inconsistent file progress.".into()
        }
        Failure::DestinationExists => "A file with this name already exists.".into(),
        Failure::PublishedUnexpectedSize { .. } => {
            "The saved file size could not be confirmed.".into()
        }
    }
}

fn admission_for_held(
    selection: SelectionReceipt,
    file: &ReadFile,
    display_name: String,
) -> Result<source::Admission, String> {
    let metadata = file
        .metadata()
        .map_err(|error| format!("The chosen file could not be checked: {error}"))?;
    if selection.kind() != SelectionKind::File
        || !metadata.is_file()
        || metadata.dev() != selection.device()
        || metadata.ino() != selection.inode()
    {
        return Err("The held file does not match the actual chosen file.".into());
    }
    Ok(source::Admission {
        selection,
        descriptor: file.as_raw_fd(),
        display_name,
    })
}

fn directory_for_held(selection: &SelectionReceipt, file: &ReadFile) -> Result<i32, String> {
    let metadata = file
        .metadata()
        .map_err(|error| format!("The chosen directory could not be checked: {error}"))?;
    if selection.kind() != SelectionKind::Directory
        || !metadata.is_dir()
        || metadata.dev() != selection.device()
        || metadata.ino() != selection.inode()
    {
        return Err("The held directory does not match the actual chosen directory.".into());
    }
    Ok(file.as_raw_fd())
}

fn unlock_wake(
    shared: std::sync::MutexGuard<'_, Shared>,
) -> Arc<seeddesk_app_services::wait::Wake> {
    let wake = Arc::clone(&shared.wake);
    drop(shared);
    wake
}

fn stop_request_for_file(request: RequestId, file: &NativeFile) -> Request {
    file.bound
        .clone()
        .map_or(Request::StopStarting { request }, |transfer| {
            Request::Stop { transfer }
        })
}

fn is_actor_retry_intent(intent: &Intent, actor: Option<&Actor>) -> bool {
    match intent {
        Intent::StopForClose => true,
        Intent::Request(request) => matches!(
            request.as_ref(),
            Request::RetryCleanup { request } if actor.is_some_and(|a| a.request == *request)
        ),
        _ => false,
    }
}

trait Native {
    fn command(&mut self, request: RequestId, action: helper::Action) -> Result<(), String>;
    fn reap(&mut self) -> Result<(), String>;
    fn terminate(&mut self) -> Result<(), String>;
}

enum HelperOwner {
    Live(Box<helper::Client>),
    FailedSpawn(Box<helper::SpawnFailure>),
}

impl HelperOwner {
    fn live_mut(&mut self) -> Result<&mut helper::Client, String> {
        match self {
            Self::Live(client) => Ok(client),
            Self::FailedSpawn(failure) => Err(failure.reason().into()),
        }
    }
}

impl Native for HelperOwner {
    fn command(&mut self, request: RequestId, action: helper::Action) -> Result<(), String> {
        self.live_mut()?.send_for(request, action)
    }
    fn reap(&mut self) -> Result<(), String> {
        match self {
            Self::Live(client) => client.reap(),
            Self::FailedSpawn(_) => {
                Err("A failed helper startup has no ActorFinished receipt.".into())
            }
        }
    }
    fn terminate(&mut self) -> Result<(), String> {
        match self {
            Self::Live(client) => client.terminate_after_ipc_failure(),
            Self::FailedSpawn(failure) => failure.terminate_and_reap(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Receipt {
    Observed,
    Acquired(RequestId),
    Reaped,
}

// Only a validated acquisition receipt or exact actor reap releases a pin.
// Finished before Admitted says nothing about a still-published FD slot.
fn release_pins<T>(held: &mut BTreeMap<RequestId, T>, receipt: Receipt) -> bool {
    match receipt {
        Receipt::Observed => false,
        Receipt::Acquired(request) => {
            held.remove(&request);
            false
        }
        Receipt::Reaped => {
            held.clear();
            true
        }
    }
}

fn dispatch(
    native: &mut impl Native,
    commands: Vec<(RequestId, helper::Action)>,
) -> Result<(), String> {
    for (request, action) in commands {
        native.command(request, action)?;
    }
    Ok(())
}

fn update(
    shared: &Mutex<Shared>,
    native: &mut impl Native,
    event: helper::Event,
) -> Result<Receipt, String> {
    let actor_done = matches!(&event.detail, helper::Detail::ActorFinished);
    let acquired = matches!(
        &event.detail,
        helper::Detail::Admitted { .. }
            | helper::Detail::Receive(helper::ReceiveDetail::DirectoryAcquired { .. })
            | helper::Detail::Recovery(helper::RecoveryDetail::DirectoryAcquired { .. })
    )
    .then_some(event.request);
    let commands = {
        let mut state = lock(shared);
        let mut commands = if state.closing && !state.engine.closing {
            state.engine.stop_all()?
        } else {
            vec![]
        };
        commands.extend(state.engine.event(event)?);
        commands
    };
    dispatch(native, commands)?;
    if actor_done {
        native.reap()?;
        lock(shared).engine.reaped()?;
    }
    notify(shared);
    Ok(if actor_done {
        Receipt::Reaped
    } else if let Some(request) = acquired {
        Receipt::Acquired(request)
    } else {
        Receipt::Observed
    })
}

fn ipc_failed(shared: &Mutex<Shared>, native: &mut impl Native, reason: String) -> bool {
    let result = native.terminate(); // Exact helper kill/reap FIRST, outside all model locks.
    let reaped = result.is_ok();
    let mut state = lock(shared);
    match result {
        Ok(()) => state.engine.lost(&reason),
        Err(error) => state
            .engine
            .connection_failed(&format!("{reason} Helper cleanup also failed: {error}")),
    }
    drop(state);
    notify(shared);
    reaped
}

fn reap_after_error<T>(
    shared: &Mutex<Shared>,
    native: &mut impl Native,
    held: &mut BTreeMap<RequestId, T>,
    reason: String,
) -> bool {
    if !ipc_failed(shared, native, reason) {
        return false;
    }
    held.clear();
    true
}

// Field drop order alone cannot preserve a published FD during unwinding; this guard stays on the
// retained worker and never delegates a Client or process ledger to the shared destructor service.
// Abrupt process death is handled by OwnedChild's kernel fence rather than this Drop impl.
struct RetainedHelper<N: Native, T> {
    shared: Arc<Mutex<Shared>>,
    native: Option<N>,
    held: BTreeMap<RequestId, T>,
}

impl<N: Native, T> RetainedHelper<N, T> {
    fn settle_on_drop(&mut self, mut wait_for_retry: impl FnMut(&BTreeMap<RequestId, T>)) {
        while let Some(native) = self.native.as_mut() {
            match native.terminate() {
                Ok(()) => {
                    self.native.take();
                    self.held.clear();
                }
                Err(error) => {
                    let mut state = lock(&self.shared);
                    state
                        .engine
                        .connection_failed(&format!("Interrupted worker cleanup failed: {error}"));
                    let retry = state
                        .queue
                        .iter()
                        .any(|intent| is_actor_retry_intent(intent, state.engine.actor.as_ref()));
                    let unpublished = std::mem::take(&mut state.queue);
                    state.engine.retire_preparations();
                    state.cancelled.clear();
                    // Drain old wakes BEFORE releasing the mailbox lock.
                    let _ = state.wake.clear();
                    drop(state);
                    drop(unpublished);
                    notify(&self.shared);
                    // No return while a live helper might reopen a published
                    // parent FD slot. Retry only after an owner wake.
                    if !retry {
                        wait_for_retry(&self.held);
                    }
                }
            }
        }
    }
}

impl<N: Native, T> Drop for RetainedHelper<N, T> {
    fn drop(&mut self) {
        let wake = Arc::clone(&lock(&self.shared).wake);
        self.settle_on_drop(|_| {
            if seeddesk_app_services::wait::ready(
                &*wake,
                seeddesk_app_services::wait::Interest::Readable,
                &seeddesk_app_services::wait::Forever,
            )
            .is_err()
            {
                // A failed wait cannot authorize releasing a published pin.
                // Retain this worker and its guard even without a usable wake.
                loop {
                    std::thread::park();
                }
            }
        });
    }
}

struct WorkerLife {
    shared: Arc<Mutex<Shared>>,
    armed: bool,
}
impl Drop for WorkerLife {
    fn drop(&mut self) {
        if self.armed {
            let mut shared = lock(&self.shared);
            shared.running = false;
            shared
                .engine
                .lost("The file transfer worker was interrupted.");
            shared.engine.retire_preparations();
            shared.cancelled.clear();
            let abandoned = std::mem::take(&mut shared.queue);
            drop(shared);
            drop(abandoned); // Queued chosen-file cleanup remains on this worker.
        }
        notify(&self.shared);
    }
}

struct Runner<'a> {
    shared: &'a Arc<Mutex<Shared>>,
    owner: &'a mut Option<HelperOwner>,
    held: &'a mut BTreeMap<RequestId, ReadFile>,
    broken: &'a mut Option<String>,
}

impl Runner<'_> {
    fn fail_owner(&mut self, reason: String) {
        if let Some(native) = self.owner.as_mut() {
            if reap_after_error(self.shared, native, self.held, reason.clone()) {
                self.owner.take();
            } else {
                *self.broken = Some(reason);
            }
        } else {
            // The typed constructor error proves no child was ever created;
            // no FD consumer can remain alive.
            lock(self.shared).engine.lost(&reason);
            self.held.clear();
        }
    }

    fn retry_reap(&mut self, reason: String) {
        if reap_after_error(
            self.shared,
            self.owner.as_mut().expect("retained helper"),
            self.held,
            reason,
        ) {
            self.owner.take();
            *self.broken = None;
        }
    }

    fn finish_spawn(
        &mut self,
        spawned: Result<helper::Client, helper::SpawnFailure>,
    ) -> Result<(), String> {
        match spawned {
            Ok(client) => {
                *self.owner = Some(HelperOwner::Live(Box::new(client)));
                Ok(())
            }
            Err(failure) => {
                let reason = failure.reason().to_owned();
                if failure.owns_child() {
                    *self.owner = Some(HelperOwner::FailedSpawn(Box::new(failure)));
                }
                Err(reason)
            }
        }
    }

    fn admit_exchange<V>(
        &mut self,
        (request, file, stopped_msg): (RequestId, ReadFile, &str),
        validate: impl FnOnce(&ReadFile) -> Result<V, String>,
        register: impl FnOnce(&mut Engine, &V),
        dispatch: impl FnOnce(&mut helper::Client, V) -> Result<(), String>,
        spawn: impl FnOnce(V) -> Result<helper::Client, helper::SpawnFailure>,
    ) {
        let cancelled = preparation_stopped(&mut lock(self.shared), request);
        if cancelled || self.broken.is_some() {
            drop(file); // Never published to a helper; safe to retire here.
            let mut state = lock(self.shared);
            state.engine.retire_preparation(request);
            state.engine.problem(if cancelled {
                stopped_msg
            } else {
                IPC_UNCONFIRMED
            });
            return;
        }
        let validated = match validate(&file) {
            Ok(validated) => validated,
            Err(reason) => {
                let mut state = lock(self.shared);
                state.engine.retire_preparation(request);
                state.engine.problem(reason);
                return;
            }
        };
        // Pin BEFORE publishing the FD number, including constructor
        // errors after a partial Start write or an unseen Admitted.
        {
            let mut state = lock(self.shared);
            if preparation_stopped(&mut state, request) {
                state.engine.retire_preparation(request);
                state.engine.problem(stopped_msg);
                return;
            }
            self.held.insert(request, file);
            register(&mut state.engine, &validated);
        }
        let sent = if let Some(native) = self.owner.as_mut() {
            native
                .live_mut()
                .and_then(|client| dispatch(client, validated))
        } else {
            lock(self.shared).engine.actor = Some(Actor::new(request));
            self.finish_spawn(spawn(validated))
        };
        if let Err(reason) = sent {
            self.fail_owner(reason);
        }
    }
}

fn run(shared: Arc<Mutex<Shared>>) -> Finished {
    let mut life = WorkerLife {
        shared: Arc::clone(&shared),
        armed: true,
    };
    let mut retained = RetainedHelper::<HelperOwner, ReadFile> {
        shared: Arc::clone(&shared),
        native: None,
        held: BTreeMap::new(),
    };
    let mut broken: Option<String> = None;
    let mut runner = Runner {
        shared: &shared,
        owner: &mut retained.native,
        held: &mut retained.held,
        broken: &mut broken,
    };
    {
        let mut state = lock(&shared);
        state.engine.failed = false;
        state.engine.notice = None;
    }
    loop {
        let mut commands = take_metadata_turn(&mut lock(&shared).queue);
        while let Some(command) = commands.pop_front() {
            let retry_broken = runner.broken.is_some()
                && is_actor_retry_intent(&command, lock(&shared).engine.actor.as_ref());
            if retry_broken {
                let reason = runner.broken.as_ref().expect("broken helper").clone();
                runner.retry_reap(reason);
                continue;
            }
            {
                let mut state = lock(&shared);
                let chosen_request = match &command {
                    Intent::Inspect(chosen) => Some(chosen.request),
                    Intent::Selected(chosen) => Some(chosen.request),
                    Intent::Receive(chosen) => Some(chosen.request),
                    Intent::RecoveryScan(scan) => Some(*scan),
                    Intent::RecoverySave(chosen) => Some(chosen.request),
                    Intent::RecoveryDiscard { request, .. } => Some(*request),
                    _ => None,
                };
                if runner.owner.is_some()
                    && runner.broken.is_none()
                    && (matches!(&command, Intent::RecoveryScan(_))
                        || (state.engine.recovery.is_some()
                            && matches!(&command, Intent::Selected(_) | Intent::Receive(_)))
                        || state
                            .engine
                            .actor
                            .as_ref()
                            .is_some_and(|actor| actor.settlement.is_some()))
                    && !state.closing
                    && chosen_request.is_some_and(|request| !state.cancelled.contains(&request))
                {
                    commands.push_front(command);
                    restore_metadata_turn(&mut state.queue, commands);
                    break; // Service this actor before any later choice.
                }
            }
            let actions = match command {
                Intent::Inspect(chosen) => {
                    let ChosenInspection {
                        request,
                        selection,
                        file,
                    } = chosen;
                    let admission =
                        admission_for_held(selection, &file, "file-access-check".into());
                    let admission = match admission {
                        Ok(admission)
                            if !lock(&shared).closing
                                && runner.broken.is_none()
                                && runner.owner.is_none() =>
                        {
                            admission
                        }
                        _ => {
                            let mut state = lock(&shared);
                            state.engine.retire_preparation(request);
                            state.engine.problem(crate::service_locale::deferred(
                                "The file access check could not start. No data was sent.",
                                &[],
                            ));
                            continue;
                        }
                    };
                    {
                        let mut state = lock(&shared);
                        if state.closing {
                            state.engine.retire_preparation(request);
                            continue; // The chooser file was never published.
                        }
                        runner.held.insert(request, file); // Pin before publishing the FD number.
                        state.engine.add_source(request, None, admission.clone());
                        state.engine.actor = Some(Actor::new(request));
                    }
                    if let Err(reason) =
                        runner.finish_spawn(helper::Client::inspect_source(request, admission))
                    {
                        runner.fail_owner(reason);
                    }
                    continue;
                }
                Intent::RecoveryScan(scan) => {
                    let admitted = {
                        let mut state = lock(&shared);
                        let cancelled = state.cancelled.remove(&scan);
                        if state.closing || cancelled || runner.broken.is_some() {
                            state.engine.model.retire_request_reservation(scan);
                            if state.engine.pending_scan == Some(scan) {
                                state.engine.pending_scan = None;
                            }
                            false
                        } else {
                            match state.engine.begin_recovery(scan) {
                                Ok(()) => true,
                                Err(reason) => {
                                    state.engine.model.retire_request_reservation(scan);
                                    if state.engine.pending_scan == Some(scan) {
                                        state.engine.pending_scan = None;
                                    }
                                    state.engine.problem(reason);
                                    false
                                }
                            }
                        }
                    };
                    if !admitted {
                        continue;
                    }
                    match helper::Client::spawn_recovery(scan) {
                        Ok(client) => *runner.owner = Some(HelperOwner::Live(Box::new(client))),
                        Err(failure) => {
                            let reason = failure.reason().to_owned();
                            if failure.owns_child() {
                                *runner.owner = Some(HelperOwner::FailedSpawn(Box::new(failure)));
                                runner.fail_owner(reason);
                            } else {
                                // This branch uses only the typed BEFORE-child
                                // failure, never a receipt inferred from reap.
                                let result =
                                    lock(&shared).engine.recovery_not_started(scan, reason);
                                if let Err(problem) = result {
                                    lock(&shared).engine.problem(problem);
                                }
                            }
                        }
                    }
                    continue;
                }
                Intent::RecoverySave(chosen) => {
                    let ChosenRecovery { request, file } = chosen;
                    let selection = {
                        let mut state = lock(&shared);
                        let cancelled = state.cancelled.remove(&request);
                        let closing = state.closing || runner.broken.is_some();
                        match state.engine.recovery_operations.get(&request) {
                            Some(op) if !op.stopped && !op.finished && !cancelled && !closing => {
                                op.selection.clone()
                            }
                            _ => {
                                state.engine.retire_recovery_op(request);
                                None
                            }
                        }
                    };
                    let Some(selection) = selection else {
                        continue;
                    };
                    let descriptor = match directory_for_held(&selection, &file) {
                        Ok(descriptor) => descriptor,
                        Err(reason) => {
                            let mut state = lock(&shared);
                            state.engine.model.retire_request_reservation(request);
                            let op = state
                                .engine
                                .recovery_operations
                                .get_mut(&request)
                                .expect("queued Save");
                            op.finished = true;
                            op.problem = Some(reason.clone());
                            state.engine.problem(reason);
                            continue;
                        }
                    };
                    let mut state = lock(&shared);
                    let cancelled = state.cancelled.remove(&request);
                    let stopped = state.closing
                        || cancelled
                        || runner.owner.is_none()
                        || state.engine.recovery.as_ref().is_none_or(|n| {
                            state
                                .engine
                                .recovery_operations
                                .get(&request)
                                .is_none_or(|op| op.entry.scan != n.scan)
                        })
                        || state
                            .engine
                            .recovery_operations
                            .get(&request)
                            .is_none_or(|op| op.stopped || op.finished);
                    if stopped {
                        state.engine.retire_recovery_op(request);
                        state.engine.recovery_maybe_release()
                    } else {
                        runner.held.insert(request, file); // Before FD-number publication.
                        let op = state
                            .engine
                            .recovery_operations
                            .get_mut(&request)
                            .expect("exact Save");
                        op.published_to_helper = true;
                        Ok(vec![(
                            request,
                            helper::Action::Recovery(helper::RecoveryAction::PrepareSave {
                                entry: op.entry,
                                directory: selection,
                                descriptor,
                                name: op.name.clone().expect("approved Save name"),
                            }),
                        )])
                    }
                }
                Intent::RecoveryDiscard { request, entry } => {
                    let mut state = lock(&shared);
                    if state.closing
                        || runner.broken.is_some()
                        || state.cancelled.remove(&request)
                        || state
                            .engine
                            .recovery_operations
                            .get(&request)
                            .is_none_or(|op| op.stopped || op.finished)
                    {
                        state.engine.retire_recovery_op(request);
                        state.engine.recovery_maybe_release()
                    } else {
                        state
                            .engine
                            .recovery_request(recovered::Request::Discard { id: request, entry })
                    }
                }
                Intent::Selected(chosen) => {
                    let ChosenSend {
                        request,
                        device,
                        binding,
                        selection,
                        file,
                        name,
                    } = *chosen;
                    runner.admit_exchange(
                        (
                            request,
                            file,
                            "Sending was stopped before source admission.",
                        ),
                        |file| admission_for_held(selection, file, name),
                        |engine, admission| {
                            // Keep the preparation tracked across filesystem I/O
                            // and unwind; move its reservation without retiring it.
                            engine.add(request, device.clone(), admission.clone());
                            engine.preparing.remove(&request);
                        },
                        |client, admission| {
                            client.enqueue(request, device.clone(), binding.clone(), admission)
                        },
                        |admission| {
                            helper::Client::spawn(
                                request,
                                device.clone(),
                                binding.clone(),
                                admission,
                            )
                        },
                    );
                    continue;
                }
                Intent::Receive(chosen) => {
                    let ChosenReceive {
                        request,
                        bluez,
                        binding,
                        selection,
                        file,
                        incoming_owner,
                    } = *chosen;
                    runner.admit_exchange(
                        (
                            request,
                            file,
                            "Receiving was stopped before directory admission.",
                        ),
                        |file| directory_for_held(&selection, file),
                        |engine, _| {
                            engine.add_receive(
                                request,
                                selection.clone(),
                                bluez.clone(),
                                incoming_owner,
                            );
                            engine.preparing_receive.remove(&request);
                        },
                        |client, descriptor| {
                            client.prepare_receive(
                                request,
                                selection.clone(),
                                descriptor,
                                bluez.clone(),
                                binding.clone(),
                                incoming_owner,
                            )
                        },
                        |descriptor| {
                            helper::Client::spawn_receive(
                                request,
                                selection.clone(),
                                descriptor,
                                bluez.clone(),
                                binding.clone(),
                                incoming_owner,
                            )
                        },
                    );
                    continue;
                }
                Intent::Request(request) => {
                    if runner.broken.is_some() {
                        lock(&shared).engine.problem(IPC_UNCONFIRMED);
                        continue;
                    }
                    lock(&shared).engine.request(*request)
                }
                Intent::StopForClose => lock(&shared).engine.stop_all(),
            };
            match actions {
                Ok(actions) if actions.is_empty() => {}
                Ok(actions) => {
                    if let Some(native) = runner.owner.as_mut() {
                        if let Err(reason) = dispatch(native, actions) {
                            runner.fail_owner(reason);
                        }
                    } else {
                        lock(&shared).engine.problem(IPC_UNCONFIRMED);
                    }
                }
                Err(reason) => lock(&shared).engine.problem(reason),
            }
        }
        notify(&shared);
        if runner.broken.is_none() {
            if let Some(native) = runner.owner.as_mut() {
                let observed = match native.live_mut().and_then(|client| client.event(TURN)) {
                    Ok(Some(event)) => update(&shared, native, event)
                        .map(|receipt| release_pins(runner.held, receipt)),
                    Ok(None) => Ok(false),
                    Err(reason) => Err(reason),
                };
                match observed {
                    Ok(true) => {
                        runner.owner.take();
                    }
                    Ok(false) => {}
                    Err(reason) => runner.fail_owner(reason),
                }
            }
        }
        if runner.owner.is_none() || runner.broken.is_some() {
            let mut state = lock(&shared);
            let wake = Arc::clone(&state.wake);
            let _ = wake.clear();
            if !state.queue.is_empty() {
                continue;
            }
            if runner.owner.is_none() {
                state.running = false;
                life.armed = false;
                return Finished {
                    view: state.engine.view(),
                    completion: if state.engine.failed {
                        Completion::Failed
                    } else {
                        Completion::Succeeded
                    },
                };
            }
            drop(state);
            // Failed termination retains the same partial/live helper and all
            // published pins, without polling or starting a replacement actor.
            if let Err(error) = seeddesk_app_services::wait::ready(
                &*wake,
                seeddesk_app_services::wait::Interest::Readable,
                &seeddesk_app_services::wait::Forever,
            ) {
                lock(&shared).engine.problem(format!(
                    "The file worker could not wait for its owner: {error}"
                ));
                runner.retry_reap(error.to_string());
            }
        }
    }
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
