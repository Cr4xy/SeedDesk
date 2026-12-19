//! Generation-owned native launcher ingress, consent, owned mutation and
//! ordinary activation. The internal transport authenticates its exact owner;
//! it never accepts an app ID or a dead-PID cleanup packet as authority.
use super::dynamic_launcher_source::{ExpectedReceipt, RequestFacts, SourceSnapshot};
use super::dynamic_launcher_worker::{self as worker, Cancellation, Preparation, Prepared};
use super::*;
use crate::dynamic_launcher::{
    authority::{
        AuthenticatedCaller, Authority, AuthoritySnapshot, AuthorizedInstall, IconRef,
        LauncherType, Limits, OpaqueTicket, OpaqueToken, PendingPrompt, PrepareRequest,
        Presentation, ProcessBirth, PromptId,
    },
    store::IconReceipt,
    transfers::{BlobLease, SerialState, Transfers},
    watches::{WatchRegistry, GENERATION_WATCHES},
    wire::{self, Call, Envelope, Reply},
};
use seeddesk_core::desktop_protocol::ExecutableRequestId;
use std::collections::VecDeque;
use std::sync::Arc;

#[path = "dynamic_launcher_activation_queue.rs"]
mod activations;
pub(super) use activations::{frontend, intent_ready, menu};
#[path = "dynamic_launcher_icons.rs"]
mod icons;
pub(super) use icons::picture as owned_icon_picture;

const SOURCE_MICROS: u64 = 3_000_000;
const TRANSFER_MILLIS: u64 = 30_000;
const MAX_PENDING: usize = 4;
const CONSENT_MILLIS: u64 = 300_000;
const SNAPSHOT_BYTES: usize = 256 * 1024;

/// Descriptions survive reload; only actual broker restoration plus fresh
/// worker preparation makes a route live again. No file or PNG is serialized.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    epoch: String,
    watches: WatchRegistry,
    routes: Vec<Route>,
    transfers: SerialState,
    leases: Vec<ExecutableRequestId>,
    #[serde(default)]
    authority: Option<AuthoritySnapshot>,
    #[serde(default)]
    icons: Vec<IconReceipt>,
    #[serde(default)]
    questions: Vec<Question>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    route: Route,
    prompt: PromptId,
    #[serde(default)]
    answered: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    request: u64,
    facts: RequestFacts,
    envelope: Envelope,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DynamicLauncherSnapshot(<redacted>)")
    }
}

struct Pending {
    route: Route,
    snapshot: SourceSnapshot,
    lease: Option<ExecutableRequestId>,
    deadline: u64,
    cancellation: Cancellation,
    restoring: bool,
    purpose: Purpose,
}
struct DeferredWatch {
    route: Route,
    deadline: u64,
    restoring: bool,
}
enum Purpose {
    Watch,
    Prepare {
        caller: AuthenticatedCaller,
        upload: Option<BlobLease>,
        encoded_bytes: u64,
    },
    Approve {
        prompt: Box<PendingPrompt>,
        selected: Presentation,
    },
    Install {
        caller: AuthenticatedCaller,
        input: Option<Box<InstallInput>>,
    },
    Owned {
        caller: AuthenticatedCaller,
        input: Option<worker::OwnedOperation>,
        // Retained after the operation moves to the worker. A late result can
        // have changed durable files and must be reported as uncertain.
        mutating: bool,
    },
}
struct InstallInput {
    approval: AuthorizedInstall,
    desktop_file_id: String,
    entry: BlobLease,
    icon: IconReceipt,
    namespace: super::dynamic_launcher_namespace::NamespaceSnapshot,
}
impl Purpose {
    fn runtime(&self) -> Option<&crate::dynamic_launcher::authority::RuntimeOwner> {
        match self {
            Self::Watch => None,
            Self::Prepare { caller, .. } => Some(&caller.runtime),
            Self::Approve { prompt, .. } => Some(&prompt.caller.runtime),
            Self::Install { caller, .. } => Some(&caller.runtime),
            Self::Owned { caller, .. } => Some(&caller.runtime),
        }
    }
    fn mutating(&self) -> bool {
        matches!(
            self,
            Self::Install { .. } | Self::Owned { mutating: true, .. }
        )
    }
}
struct Live {
    route: Route,
    prepared: Prepared,
}
// Broker request IDs and generation-local activation IDs are independent
// domains. Equal numeric values must never retire or adopt each other's work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobKey {
    Source(u64),
    Activation(u64),
    Icon(u64),
}
enum ActivationJob {
    Inspect {
        selector: crate::dynamic_launcher::invocation::Selector,
        selection: Box<super::dynamic_launcher_activation::Selection>,
        cancellation: Cancellation,
    },
    Prepare(Box<worker::ActivationPreparation>),
}
enum ActivationAnswer {
    Candidate(Box<worker::ActivationCandidate>),
    Prepared(Box<worker::PreparedActivation>),
}
struct SourceJob {
    request: JobKey,
    preparation: Option<Preparation>,
    icons: Vec<IconReceipt>,
    data_root: Option<PathBuf>,
    stage: Option<BlobLease>,
    discard: Vec<IconReceipt>,
    pictures: Vec<String>,
    install: Option<InstallInput>,
    owned: Option<(AuthenticatedCaller, worker::OwnedOperation)>,
    activation: Option<ActivationJob>,
    icon: Option<icons::Request>,
}
struct SourceAnswer {
    request: JobKey,
    prepared: Option<Prepared>,
    icons: Vec<IconRef>,
    staged: Option<worker::StagedIcon>,
    pictures: Vec<(IconRef, Arc<seeddesk_core::icon::Bitmap>)>,
    discarded: Vec<IconReceipt>,
    failure: wire::Failure,
    mutation:
        Option<std::result::Result<crate::dynamic_launcher::store::MutationReceipt, wire::Failure>>,
    owned: Option<std::result::Result<worker::OwnedAnswer, wire::Failure>>,
    activation: Option<std::result::Result<ActivationAnswer, wire::Failure>>,
    icon: Option<Arc<seeddesk_core::icon::Bitmap>>,
}
struct Runtime {
    snapshot: Snapshot,
    pool: Transfers,
    authority: Authority,
    live: BTreeMap<u64, Live>,
    pending: VecDeque<Pending>,
    deferred: VecDeque<DeferredWatch>,
    activations: VecDeque<activations::PendingActivation>,
    frontend: Option<(PathBuf, PathBuf)>,
    local_permitted: bool,
    icon_cache: icons::Cache,
    icon_read: Option<icons::Active>,
    reader: Option<super::desktop_reader::DesktopReader<SourceJob, SourceAnswer>>,
    reading: Option<JobKey>,
    dirty: bool,
    pictures: BTreeMap<String, Arc<seeddesk_core::icon::Bitmap>>,
    cleanup_attempted: BTreeSet<String>,
    cleanup_deadline: Option<u64>,
    // Captured from the trusted session layout, never restored from app data.
    data_root: Option<PathBuf>,
}
thread_local! {
    static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) };
}

fn clock() -> Option<u64> {
    super::autostart::monotonic_micros().ok()
}
fn answer(request: u64, reply: Reply) -> DesktopAction {
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: reply.encode().expect("bounded launcher service reply"),
    }
}
fn refused(request: u64, reason: wire::Failure) -> DesktopAction {
    answer(request, Reply::Refused { reason })
}
fn helper(facts: &RequestFacts) -> ProcessBirth {
    ProcessBirth {
        pid: facts.origin.peer.pid,
        start_ticks: facts.origin.peer.start_ticks,
    }
}
fn ready(request: u64) -> DesktopAction {
    DesktopAction::EstablishDesktopServiceSubscription {
        request,
        body: Reply::OwnerWatching
            .encode()
            .expect("fixed launcher watch reply"),
    }
}

fn released_if_gone(
    failure: crate::dynamic_launcher::transfers::Failure,
) -> std::result::Result<(), crate::dynamic_launcher::transfers::Failure> {
    // A successful worker consumption or an earlier expiry can retire the
    // entry before best-effort cleanup arrives. Acknowledging absence grants
    // no access. A present foreign owner/kind remains an explicit refusal.
    if failure == crate::dynamic_launcher::transfers::Failure::UnknownTransfer {
        Ok(())
    } else {
        Err(failure)
    }
}

fn read_source(job: SourceJob, store: &mut Option<worker::Worker>) -> SourceAnswer {
    let request = job.request;
    let mut preparation = job.preparation;
    let cancellation = preparation
        .as_ref()
        .map(|preparation| preparation.cancellation.clone());
    let prepared = if job.install.is_none() {
        preparation
            .take()
            .and_then(|preparation| worker::prepare(preparation, &mut clock).ok())
    } else {
        None
    };
    let mut answer = SourceAnswer {
        request,
        prepared,
        icons: Vec::new(),
        staged: None,
        pictures: Vec::new(),
        discarded: Vec::new(),
        failure: wire::Failure::SourceChanged,
        mutation: None,
        owned: None,
        activation: None,
        icon: None,
    };
    let needs_store = !job.discard.is_empty()
        || job.install.is_some()
        || job.owned.is_some()
        || job.icon.is_some()
        || job.activation.is_some()
        || (answer.prepared.is_some() && (!job.icons.is_empty() || job.stage.is_some()));
    if !needs_store {
        return answer;
    }
    if store.is_none() {
        *store = job.data_root.and_then(|data| {
            let layout = seeddesk_core::locations::RuntimeLocations::from_session().ok()?;
            if layout.home().join(".local/share") != data {
                return None;
            }
            worker::Worker::open(worker::Paths {
                data,
                account_launcher: layout.resolve(seeddesk_core::locations::BROKER_PATH),
                publication: super::desktop_grid::session_runtime_root(layout.uid())
                    .join(super::runtime_exports::CATALOG),
            })
            .ok()
        });
    }
    let Some(store) = store else {
        answer.failure = wire::Failure::Transport;
        if job.install.is_some() {
            answer.mutation = Some(Err(wire::Failure::Transport));
        }
        if job.owned.is_some() {
            answer.owned = Some(Err(wire::Failure::Transport));
        }
        if job.activation.is_some() {
            answer.activation = Some(Err(wire::Failure::Transport));
        }
        return answer;
    };
    if let Some(icon) = job.icon {
        answer.icon = icons::read(icon, store);
        return answer;
    }
    if let Some(operation) = job.activation {
        answer.activation = Some(
            match operation {
                ActivationJob::Inspect {
                    selector,
                    selection,
                    cancellation,
                } => store
                    .inspect_activation(&selector, &selection, &cancellation)
                    .map(|candidate| ActivationAnswer::Candidate(Box::new(candidate))),
                ActivationJob::Prepare(input) => store
                    .prepare_activation(*input, &mut clock)
                    .map(|prepared| ActivationAnswer::Prepared(Box::new(prepared))),
            }
            .map_err(worker_failure),
        );
        return answer;
    }
    if let Some(input) = job.install {
        answer.mutation = Some(match preparation {
            Some(preparation) => store
                .install(
                    worker::Publication {
                        preparation,
                        approval: input.approval,
                        desktop_file_id: input.desktop_file_id,
                        entry: input.entry,
                        icon: input.icon,
                        namespace: input.namespace,
                        expected_revision: None,
                    },
                    &mut clock,
                )
                .map_err(worker_failure),
            None => Err(wire::Failure::Transport),
        });
        return answer;
    }
    if let Some((caller, operation)) = job.owned {
        answer.owned = Some(match (&answer.prepared, cancellation) {
            (Some(prepared), Some(cancellation)) => store
                .owned(prepared, &caller, operation, &cancellation, &mut clock)
                .map_err(worker_failure),
            _ => Err(wire::Failure::SourceChanged),
        });
        answer.mutation = match &answer.owned {
            Some(Ok(
                worker::OwnedAnswer::Removed(receipt) | worker::OwnedAnswer::Unconfirmed(receipt),
            )) => Some(Ok(receipt.clone())),
            Some(Ok(worker::OwnedAnswer::Download {
                recovered: Some(receipt),
                ..
            })) => Some(Ok(receipt.clone())),
            _ => None,
        };
        return answer;
    }
    // Only exact unreferenced receipts are offered for collection. A replaced
    // file is preserved; NotFound proves absence, never ownership of another.
    for receipt in job.discard {
        if matches!(
            store.store().discard_icon(&receipt),
            Ok(()) | Err(crate::dynamic_launcher::store::StoreError::NotFound)
        ) {
            answer.discarded.push(receipt);
        }
    }
    if let (Some(_), Some(cancellation)) = (&answer.prepared, cancellation) {
        for receipt in job.icons {
            if let Ok(restored) = store.restore_icon(&receipt, &cancellation) {
                if job.pictures.contains(&restored.reference.id) {
                    answer
                        .pictures
                        .push((restored.reference.clone(), restored.icon.bitmap_arc()));
                }
                answer.icons.push(restored.reference);
            }
        }
        if let Some(upload) = job.stage {
            match store.stage(&upload, &cancellation) {
                Ok(staged) => answer.staged = Some(staged),
                Err(error) => answer.failure = worker_failure(error),
            }
        }
    }
    answer
}

fn worker_failure(failure: worker::Failure) -> wire::Failure {
    use crate::dynamic_launcher::{publication, store::StoreError};
    match failure {
        worker::Failure::Cancelled => wire::Failure::Cancelled,
        worker::Failure::InvalidInput => wire::Failure::InvalidArgument,
        worker::Failure::SourceChanged => wire::Failure::SourceChanged,
        worker::Failure::Capacity => wire::Failure::Limit,
        worker::Failure::Publication(publication::Failure::Store(StoreError::NotFound)) => {
            wire::Failure::NotFound
        }
        worker::Failure::Publication(publication::Failure::Store(StoreError::Conflict)) => {
            wire::Failure::Conflict
        }
        worker::Failure::Publication(publication::Failure::Store(StoreError::Capacity)) => {
            wire::Failure::Limit
        }
        worker::Failure::Publication(
            publication::Failure::StaleSource | publication::Failure::CallerChanged,
        ) => wire::Failure::SourceChanged,
        worker::Failure::Publication(publication::Failure::Policy(_)) => wire::Failure::NotAllowed,
        worker::Failure::Publication(
            publication::Failure::InvalidIdentity
            | publication::Failure::InvalidDesktopId
            | publication::Failure::Entry(_)
            | publication::Failure::Icon(_)
            | publication::Failure::IconMismatch
            | publication::Failure::InvalidMetadata,
        ) => wire::Failure::InvalidArgument,
        _ => wire::Failure::Transport,
    }
}

fn authority_failure(failure: crate::dynamic_launcher::authority::Failure) -> wire::Failure {
    use crate::dynamic_launcher::authority::Failure;
    match failure {
        Failure::AtCapacity(_) | Failure::SequenceExhausted => wire::Failure::Limit,
        Failure::SourceChanged | Failure::RevalidationRequired => wire::Failure::SourceChanged,
        Failure::UnknownPrompt | Failure::UnknownToken => wire::Failure::NotFound,
        Failure::WrongOwner => wire::Failure::NotAllowed,
        _ => wire::Failure::InvalidArgument,
    }
}

impl Runtime {
    fn snapshot_fits(&self) -> bool {
        let mut snapshot = self.snapshot.clone();
        snapshot.authority = Some(self.authority.snapshot());
        serde_json::to_vec(&snapshot).is_ok_and(|bytes| bytes.len() <= SNAPSHOT_BYTES)
    }
    fn new(saved: Option<Snapshot>, now: u64) -> Option<Self> {
        let mut dirty = saved.is_none();
        let mut snapshot = saved.unwrap_or_else(|| {
            let epoch = uuid::Uuid::new_v4().simple().to_string();
            Snapshot {
                watches: WatchRegistry::new(epoch.clone()).expect("UUID clock epoch"),
                epoch,
                routes: Vec::new(),
                transfers: SerialState::default(),
                leases: Vec::new(),
                authority: None,
                icons: Vec::new(),
                questions: Vec::new(),
            }
        });
        // This checks bounded shape only. live starts empty; strings in saved
        // state cannot establish a broker subscription or source approval.
        snapshot.watches =
            WatchRegistry::restore(snapshot.watches, now / 1000, &snapshot.epoch, |_| true)
                .ok()?
                .0;
        let pool = Transfers::new(snapshot.transfers, TRANSFER_MILLIS).ok()?;
        let mut authority = match snapshot.authority.take() {
            Some(saved) => {
                Authority::restore_deferred(saved, now / 1000, &snapshot.epoch, Limits::default())
                    .ok()?
            }
            None => Authority::new(snapshot.epoch.clone(), Limits::default()).ok()?,
        };
        // Membership only prunes orphaned descriptions. Retained records stay
        // quarantined; serialized watch membership is not live kernel proof.
        let removed = authority
            .reconcile(
                now / 1000,
                |caller| {
                    snapshot
                        .watches
                        .watches()
                        .iter()
                        .any(|watch| watch.caller == *caller)
                },
                |_| true,
            )
            .ok()?;
        dirty |= removed.prompts != 0 || removed.tokens != 0;
        Some(Self {
            snapshot,
            pool,
            authority,
            live: BTreeMap::new(),
            pending: VecDeque::new(),
            deferred: VecDeque::new(),
            activations: VecDeque::new(),
            local_permitted: false,
            icon_cache: icons::Cache::default(),
            icon_read: None,
            frontend: session_home().and_then(|home| {
                let relative = Path::new(seeddesk_core::locations::BROKER_PATH)
                    .strip_prefix(seeddesk_core::locations::PRIVATE_ROOT)
                    .ok()?;
                Some((
                    home.join(seeddesk_core::locations::ACCOUNT_RUNTIME_ROOT_RELATIVE)
                        .join(relative),
                    super::desktop_grid::session_runtime_root(unsafe { libc::getuid() })
                        .join(super::runtime_exports::CATALOG),
                ))
            }),
            reader: None,
            reading: None,
            dirty,
            pictures: BTreeMap::new(),
            cleanup_attempted: BTreeSet::new(),
            cleanup_deadline: None,
            data_root: session_home().map(|home| home.join(".local/share")),
        })
    }

    fn persist(&mut self, state: &mut DesktopState) {
        if !self.dirty {
            return;
        }
        self.snapshot.transfers = self.pool.serial_state();
        self.snapshot.authority = Some(self.authority.snapshot());
        let snapshot = self.snapshot.clone();
        update_generation_state(state, |generation| {
            generation.dynamic_launcher_service = Some(snapshot)
        });
        self.dirty = false;
    }

    fn caller(
        &mut self,
        request: u64,
        facts: &RequestFacts,
        envelope: &Envelope,
        now: u64,
    ) -> Option<AuthenticatedCaller> {
        if !facts.eligible() {
            return None;
        }
        let live = self.live.values().find(|live| {
            live.route.envelope.bus_epoch == envelope.bus_epoch
                && live.route.envelope.sender == envelope.sender
                && helper(&live.route.facts) == helper(facts)
                && live.route.facts.instance == facts.instance
        })?;
        if !live.prepared.source.snapshot().current(facts) {
            return None;
        }
        // Every operation has its own broker-authenticated subject/image facts.
        // The retained source fixes the comparison, never the sender's label.
        let admitted = facts.admit(
            &live.prepared.source,
            request,
            &envelope.bus_epoch,
            &envelope.sender,
        )?;
        if admitted.caller != live.prepared.admitted.caller {
            return None;
        }
        if self
            .authority
            .requires_revalidation(&admitted.caller.runtime)
        {
            return None;
        }
        let first_operation = self
            .snapshot
            .watches
            .watches()
            .iter()
            .find(|watch| watch.caller.runtime == admitted.caller.runtime)
            .is_some_and(|watch| !watch.has_seen_operation());
        self.snapshot
            .watches
            .operation(now / 1000, &admitted.caller, admitted.helper)
            .ok()?;
        self.dirty |= first_operation;
        Some(admitted.caller)
    }

    fn close(&mut self, request: u64, now: u64) {
        self.cancel_frontend(request);
        self.deferred
            .retain(|pending| pending.route.request != request);
        if let Some(question) = self
            .snapshot
            .questions
            .iter_mut()
            .find(|q| q.route.request == request)
        {
            question.answered = true;
            self.dirty = true;
        }
        if let Some(question) = self
            .snapshot
            .questions
            .iter()
            .find(|q| q.route.request == request)
        {
            let runtime = self
                .authority
                .pending_prompts()
                .iter()
                .find(|p| p.id == question.prompt)
                .map(|p| p.caller.runtime.clone())
                .or_else(|| {
                    self.authority
                        .install_grants()
                        .iter()
                        .find(|g| g.prompt_id == question.prompt)
                        .map(|g| g.caller.runtime.clone())
                });
            if let Some(runtime) = runtime {
                let _ = self
                    .authority
                    .cancel(now / 1000, &runtime, &question.prompt);
                self.dirty = true;
            }
        }
        for pending in self
            .pending
            .iter()
            .filter(|pending| pending.route.request == request)
        {
            pending.cancellation.cancel();
        }
        self.pending
            .retain(|pending| pending.route.request != request);
        self.live.remove(&request);
        if let Some(watch) = self.snapshot.watches.closed(request) {
            for pending in &self.pending {
                if pending.purpose.runtime() == Some(&watch.caller.runtime) {
                    pending.cancellation.cancel();
                }
            }
            self.pending
                .retain(|pending| pending.purpose.runtime() != Some(&watch.caller.runtime));
            let _ = self.pool.owner_lost(now / 1000, &watch.caller.runtime);
            let _ = self.authority.owner_lost(now / 1000, &watch.caller.runtime);
            self.dirty = true;
        }
        self.snapshot
            .routes
            .retain(|route| route.request != request);
    }

    fn queue_operation(
        &mut self,
        state: &mut DesktopState,
        route: Route,
        purpose: Purpose,
        now: u64,
    ) -> DesktopAction {
        if self.pending.len() + self.deferred.len() + self.activation_count() >= MAX_PENDING
            || self
                .pending
                .iter()
                .any(|p| p.route.request == route.request)
        {
            return refused(route.request, wire::Failure::Limit);
        }
        let Some(snapshot) =
            SourceSnapshot::select(&route.facts).filter(super::dynamic_launcher_recipe::supported)
        else {
            return refused(route.request, wire::Failure::SourceChanged);
        };
        let Some(deadline) = now.checked_add(SOURCE_MICROS) else {
            return refused(route.request, wire::Failure::Limit);
        };
        let lease = snapshot.registered().then(ExecutableRequestId::allocate);
        if lease.is_some() && self.snapshot.leases.len() >= MAX_PENDING {
            return refused(route.request, wire::Failure::Limit);
        }
        if let Some(lease) = lease {
            self.snapshot.leases.push(lease);
            self.dirty = true;
        }
        self.pending.push_back(Pending {
            route,
            snapshot: snapshot.clone(),
            lease,
            deadline,
            cancellation: Cancellation::default(),
            restoring: false,
            purpose,
        });
        request_wake(state, MIN_DESKTOP_WAKE_MICROS);
        lease
            .map(|request| DesktopAction::PrepareExecutable {
                request,
                application_id: snapshot.spec().id.clone(),
                expires_monotonic_micros: deadline,
            })
            .unwrap_or(DesktopAction::None)
    }

    fn prepare_install(
        &mut self,
        state: &mut DesktopState,
        route: Route,
        caller: AuthenticatedCaller,
        now: u64,
    ) -> DesktopAction {
        let Call::PrepareInstall {
            launcher_type,
            target,
            name,
            icon_transfer,
            request_handle,
            ..
        } = &route.envelope.call
        else {
            unreachable!()
        };
        if *launcher_type != 1 || target.is_some() {
            return refused(route.request, wire::Failure::Unsupported);
        }
        if name.trim().is_empty()
            || name.len() > crate::dynamic_launcher::authority::MAX_NAME_BYTES
            || name.chars().any(char::is_control)
        {
            return refused(route.request, wire::Failure::InvalidArgument);
        }
        let same_path = |other: &Route| {
            other.envelope.bus_epoch == route.envelope.bus_epoch
                && other.envelope.sender == route.envelope.sender
                && matches!(&other.envelope.call, Call::PrepareInstall { request_handle: other, .. } if other == request_handle)
        };
        if self.snapshot.questions.iter().any(|q| same_path(&q.route))
            || self.pending.iter().any(|p| same_path(&p.route))
        {
            return refused(route.request, wire::Failure::Conflict);
        }
        if self.pending.len() + self.deferred.len() + self.activation_count() >= MAX_PENDING
            || self.snapshot.icons.len()
                + self
                    .pending
                    .iter()
                    .filter(|p| matches!(p.purpose, Purpose::Prepare { .. }))
                    .count()
                >= 32
        {
            return refused(route.request, wire::Failure::Limit);
        }
        let Ok(upload) = self.pool.take_upload(
            now / 1000,
            &caller.runtime,
            icon_transfer,
            wire::BlobKind::Icon,
        ) else {
            return refused(route.request, wire::Failure::InvalidArgument);
        };
        let Ok(bytes) = upload.bytes() else {
            return refused(route.request, wire::Failure::Cancelled);
        };
        if crate::dynamic_launcher::icon::inspect_png_header(bytes).is_err() {
            return refused(route.request, wire::Failure::InvalidArgument);
        }
        let limits = Limits::default();
        for owner in [Some(&caller.runtime.owner), None] {
            let usage = self.authority.usage(owner);
            let mut count = usage.prompts;
            let mut retained = usage.icon_bytes;
            for pending in &self.pending {
                if let Purpose::Prepare {
                    caller: pending_caller,
                    encoded_bytes,
                    ..
                } = &pending.purpose
                {
                    if owner.is_none_or(|owner| owner == &pending_caller.runtime.owner) {
                        count += 1;
                        retained = retained.saturating_add(*encoded_bytes);
                    }
                }
            }
            if count >= owner.map_or(limits.generation_prompts, |_| limits.owner_prompts)
                || retained.saturating_add(bytes.len() as u64)
                    > owner.map_or(limits.generation_icon_bytes, |_| limits.owner_icon_bytes)
            {
                return refused(route.request, wire::Failure::Limit);
            }
        }
        let encoded_bytes = bytes.len() as u64;
        self.queue_operation(
            state,
            route,
            Purpose::Prepare {
                caller,
                upload: Some(upload),
                encoded_bytes,
            },
            now,
        )
    }

    fn install(
        &mut self,
        state: &mut DesktopState,
        route: Route,
        caller: AuthenticatedCaller,
        now: u64,
    ) -> DesktopAction {
        let Call::Install {
            token,
            desktop_file_id,
            entry_transfer,
        } = &route.envelope.call
        else {
            unreachable!()
        };
        // Consume the one-use grant first so later errors or cancellations leave it spent.
        let approval = match self.authority.consume_install(now / 1000, &caller, token) {
            Ok(approval) => approval,
            Err(error) => return refused(route.request, authority_failure(error)),
        };
        self.dirty = true;
        let Ok(entry) = self.pool.take_upload(
            now / 1000,
            &caller.runtime,
            entry_transfer,
            wire::BlobKind::DesktopEntry,
        ) else {
            return refused(route.request, wire::Failure::InvalidArgument);
        };
        let Some(icon) = self
            .snapshot
            .icons
            .iter()
            .find(|receipt| {
                receipt.id() == approval.presentation.icon.id
                    && seeddesk_core::digest::hex(receipt.digest())
                        == approval.presentation.icon.content_digest
                    && receipt.encoded_length() == approval.presentation.icon.encoded_bytes
            })
            .cloned()
        else {
            return refused(route.request, wire::Failure::SourceChanged);
        };
        let Some(root) = &self.data_root else {
            return refused(route.request, wire::Failure::Transport);
        };
        let namespace = match super::dynamic_launcher_namespace::NamespaceSnapshot::capture(
            root,
            desktop_file_id,
            true,
        ) {
            Ok(namespace) => namespace,
            Err(super::dynamic_launcher_namespace::Failure::Conflict) => {
                return refused(route.request, wire::Failure::Conflict)
            }
            Err(_) => return refused(route.request, wire::Failure::SourceChanged),
        };
        let input = InstallInput {
            approval,
            desktop_file_id: desktop_file_id.clone(),
            entry,
            icon,
            namespace,
        };
        self.queue_operation(
            state,
            route,
            Purpose::Install {
                caller,
                input: Some(Box::new(input)),
            },
            now,
        )
    }

    fn cancel_question(
        &mut self,
        request: u64,
        caller: &AuthenticatedCaller,
        path: &str,
        now: u64,
    ) -> DesktopAction {
        let matches = |route: &Route| {
            route.envelope.bus_epoch == caller.runtime.bus_epoch
                && route.envelope.sender == caller.runtime.unique_sender
                && matches!(&route.envelope.call, Call::PrepareInstall { request_handle, .. } if request_handle == path)
        };
        let mut actions = Vec::new();
        let canceled = self
            .pending
            .iter()
            .filter(|pending| {
                matches(&pending.route) && pending.purpose.runtime() == Some(&caller.runtime)
            })
            .map(|pending| pending.route.request)
            .collect::<Vec<_>>();
        for original in canceled {
            self.close(original, now);
            actions.push(refused(original, wire::Failure::Cancelled));
        }
        for question in self
            .snapshot
            .questions
            .iter_mut()
            .filter(|q| matches(&q.route))
        {
            let was_pending = self
                .authority
                .pending_prompts()
                .iter()
                .any(|p| p.id == question.prompt);
            if self
                .authority
                .cancel(now / 1000, &caller.runtime, &question.prompt)
                .is_ok_and(|removed| removed)
            {
                self.dirty = true;
                if was_pending {
                    actions.push(refused(question.route.request, wire::Failure::Cancelled));
                }
                question.answered = true;
            }
        }
        actions.push(answer(request, Reply::Released));
        desktop_actions(actions)
    }

    fn owned(
        &mut self,
        state: &mut DesktopState,
        route: Route,
        caller: AuthenticatedCaller,
        now: u64,
    ) -> DesktopAction {
        let (operation, mutating) = match &route.envelope.call {
            Call::GetDesktopEntry { desktop_file_id } | Call::GetIcon { desktop_file_id } => (
                worker::OwnedOperation::Inspect {
                    desktop_file_id: desktop_file_id.clone(),
                },
                false,
            ),
            Call::Uninstall { desktop_file_id } => (
                worker::OwnedOperation::Remove {
                    desktop_file_id: desktop_file_id.clone(),
                },
                true,
            ),
            Call::Launch {
                desktop_file_id, ..
            } => {
                let selection = self.data_root.as_deref().and_then(|root| {
                    super::dynamic_launcher_activation::Selection::capture(root, desktop_file_id)
                });
                let Some(selection) = selection else {
                    return refused(route.request, wire::Failure::SourceChanged);
                };
                (
                    worker::OwnedOperation::Launch {
                        desktop_file_id: desktop_file_id.clone(),
                        selection: Box::new(selection),
                    },
                    false,
                )
            }
            _ => unreachable!(),
        };
        self.queue_operation(
            state,
            route,
            Purpose::Owned {
                caller,
                input: Some(operation),
                mutating,
            },
            now,
        )
    }

    fn collect_retired(&mut self, actions: &mut Vec<DesktopAction>) {
        let before = self.snapshot.questions.len();
        self.snapshot.questions.retain(|question| {
            if self
                .authority
                .pending_prompts()
                .iter()
                .any(|p| p.id == question.prompt)
                || self
                    .authority
                    .install_grants()
                    .iter()
                    .any(|g| g.prompt_id == question.prompt)
            {
                return true;
            }
            if !question.answered {
                actions.push(refused(question.route.request, wire::Failure::Cancelled));
            }
            false
        });
        self.dirty |= before != self.snapshot.questions.len();
        let references = self
            .authority
            .pending_prompts()
            .iter()
            .map(|p| p.request.presentation.icon.id.as_str())
            .collect::<BTreeSet<_>>();
        self.pictures
            .retain(|id, _| references.contains(id.as_str()));
    }

    fn queue_watch(
        &mut self,
        state: &mut DesktopState,
        route: Route,
        restoring: bool,
        now: u64,
    ) -> DesktopAction {
        let Some(deadline) = now.checked_add(SOURCE_MICROS) else {
            return refused(route.request, wire::Failure::Limit);
        };
        self.queue_watch_until(state, route, restoring, now, deadline)
    }

    fn queue_watch_until(
        &mut self,
        state: &mut DesktopState,
        route: Route,
        restoring: bool,
        now: u64,
        deadline: u64,
    ) -> DesktopAction {
        if !route.facts.eligible()
            || self.pending.len() + self.deferred.len() + self.activation_count() >= MAX_PENDING
            || self
                .pending
                .iter()
                .any(|pending| pending.route.request == route.request)
            || self
                .deferred
                .iter()
                .any(|pending| pending.route.request == route.request)
            || self.live.contains_key(&route.request)
            || (!restoring
                && self.snapshot.watches.watches().len() + self.pending.len() + self.deferred.len()
                    >= GENERATION_WATCHES)
        {
            return refused(route.request, wire::Failure::NotAllowed);
        }
        let Some(snapshot) =
            SourceSnapshot::select(&route.facts).filter(super::dynamic_launcher_recipe::supported)
        else {
            if route.facts.application == DESKTOP_ENTRY_APPLICATION_ID
                && program::catalog_refresh_pending()
                && now < deadline
            {
                // A fresh accepted generation can receive broker custody
                // before its SAME catalog scan completes. This only retains
                // the authenticated request; no caller/token becomes live.
                self.deferred.push_back(DeferredWatch {
                    route,
                    deadline,
                    restoring,
                });
                request_wake(state, 50_000);
                return DesktopAction::None;
            }
            return refused(route.request, wire::Failure::Unsupported);
        };
        let lease = snapshot.registered().then(ExecutableRequestId::allocate);
        if lease.is_some() && self.snapshot.leases.len() >= MAX_PENDING {
            return refused(route.request, wire::Failure::Limit);
        }
        let action = lease
            .map(|lease| DesktopAction::PrepareExecutable {
                request: lease,
                application_id: snapshot.spec().id.clone(),
                expires_monotonic_micros: deadline,
            })
            .unwrap_or(DesktopAction::None);
        if let Some(lease) = lease {
            self.snapshot.leases.push(lease);
            self.dirty = true;
        }
        self.pending.push_back(Pending {
            route,
            snapshot,
            lease,
            deadline,
            cancellation: Cancellation::default(),
            restoring,
            purpose: Purpose::Watch,
        });
        request_wake(state, MIN_DESKTOP_WAKE_MICROS);
        action
    }

    fn transfer(
        &mut self,
        request: u64,
        caller: &AuthenticatedCaller,
        call: Call,
        now: u64,
    ) -> DesktopAction {
        let now = now / 1000;
        let runtime = &caller.runtime;
        // Only BeginUpload advances the serialized high-water counter; chunk buffers are dropped on
        // reload, so chunk traffic must not set dirty.
        self.dirty |= matches!(call, Call::BeginUpload { .. });
        let result = match call {
            Call::BeginUpload { kind, bytes } => self
                .pool
                .begin_upload(now, runtime, &uuid::Uuid::new_v4().to_string(), kind, bytes)
                .map(|transfer| Reply::UploadReady {
                    transfer: transfer.as_str().into(),
                }),
            Call::Upload {
                transfer,
                offset,
                bytes,
            } => self
                .pool
                .upload(now, runtime, &transfer, offset, &bytes)
                .map(|next_offset| Reply::Uploaded { next_offset }),
            Call::AbortUpload { transfer } => self
                .pool
                .abort_upload(now, runtime, &transfer)
                .or_else(released_if_gone)
                .map(|()| Reply::Released),
            Call::ReadBlob { transfer, offset } => self
                .pool
                .read_blob(now, runtime, &transfer, offset)
                .and_then(|chunk| {
                    Ok(Reply::Blob {
                        offset: chunk.offset(),
                        bytes: chunk.bytes()?.to_vec(),
                        done: chunk.done(),
                    })
                }),
            Call::ReleaseBlob { transfer } => self
                .pool
                .release_blob(now, runtime, &transfer)
                .or_else(released_if_gone)
                .map(|()| Reply::Released),
            // No create/delete/launch action exists until its consent and
            // normal launch integrations are complete. OwnerLost is never an
            // alternate credential for retiring a dead process's approval.
            _ => return refused(request, wire::Failure::Unsupported),
        };
        answer(
            request,
            result.unwrap_or_else(|failure| {
                use crate::dynamic_launcher::transfers::Failure;
                Reply::Refused {
                    reason: match failure {
                        Failure::AtCapacity(_)
                        | Failure::SequenceExhausted
                        | Failure::AllocationFailed => wire::Failure::Limit,
                        Failure::Cancelled => wire::Failure::Cancelled,
                        Failure::WrongOwner => wire::Failure::NotAllowed,
                        _ => wire::Failure::InvalidArgument,
                    },
                }
            }),
        )
    }

    fn submit(&mut self, job: SourceJob) -> bool {
        if self.reader.is_none() {
            let mut store = None;
            self.reader = super::desktop_reader::DesktopReader::start(
                "launcher-source",
                move |job: SourceJob| {
                    let request = job.request;
                    let mutation = job.install.is_some()
                        || matches!(
                            &job.owned,
                            Some((
                                _,
                                worker::OwnedOperation::Remove { .. }
                                    | worker::OwnedOperation::Download {
                                        recovery_namespace: Some(_),
                                        ..
                                    }
                            ))
                        );
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        read_source(job, &mut store)
                    }))
                    .unwrap_or(SourceAnswer {
                        request,
                        prepared: None,
                        icons: Vec::new(),
                        staged: None,
                        pictures: Vec::new(),
                        discarded: Vec::new(),
                        failure: wire::Failure::Transport,
                        mutation: mutation.then_some(Err(wire::Failure::Unconfirmed)),
                        owned: None,
                        activation: None,
                        icon: None,
                    })
                },
            );
        }
        self.reader
            .as_ref()
            .is_some_and(|reader| reader.request(job))
    }

    fn icon_receipts_for(&self, request: u64) -> Vec<IconReceipt> {
        let Some(watch) = self
            .snapshot
            .watches
            .watches()
            .iter()
            .find(|watch| watch.request == request)
        else {
            return Vec::new();
        };
        let refs = self
            .authority
            .pending_prompts()
            .iter()
            .filter(|prompt| prompt.caller.runtime == watch.caller.runtime)
            .map(|prompt| &prompt.request.presentation.icon)
            .chain(
                self.authority
                    .install_grants()
                    .iter()
                    .filter(|grant| grant.caller.runtime == watch.caller.runtime)
                    .map(|grant| &grant.presentation.icon),
            )
            .collect::<Vec<_>>();
        self.snapshot
            .icons
            .iter()
            .filter(|receipt| refs.iter().any(|reference| reference.id == receipt.id()))
            .cloned()
            .collect()
    }

    fn adopt(
        &mut self,
        state: &mut DesktopState,
        mut pending: Pending,
        arrived: SourceAnswer,
        now: u64,
    ) -> Vec<DesktopAction> {
        let request = pending.route.request;
        if matches!(pending.purpose, Purpose::Install { .. }) {
            // Publication already crossed its final authenticated worker
            // check. Report its receipt, never roll it back on late owner loss.
            return vec![match arrived.mutation {
                Some(Ok(receipt))
                    if receipt.phase == crate::dynamic_launcher::store::Phase::Published
                        && receipt.durability
                            == crate::dynamic_launcher::store::Durability::Synced =>
                {
                    answer(
                        request,
                        Reply::Installed {
                            receipt: receipt.revision.as_str().into(),
                        },
                    )
                }
                Some(Ok(_)) => refused(request, wire::Failure::Unconfirmed),
                Some(Err(error)) => refused(request, error),
                None => refused(request, arrived.failure),
            }];
        }
        if matches!(pending.route.envelope.call, Call::Uninstall { .. }) {
            // Removal crossed the worker's current caller check. Its durable
            // receipt survives subsequent source changes and cancellation.
            return vec![match arrived.owned {
                Some(Ok(worker::OwnedAnswer::Removed(receipt)))
                    if receipt.phase == crate::dynamic_launcher::store::Phase::Removed
                        && receipt.durability
                            == crate::dynamic_launcher::store::Durability::Synced
                        && receipt.issue
                            != Some(
                                crate::dynamic_launcher::store::ReceiptIssue::ForeignObjectRetained,
                            ) =>
                {
                    answer(
                        request,
                        Reply::Uninstalled {
                            receipt: receipt.revision.as_str().into(),
                        },
                    )
                }
                Some(Ok(_)) => refused(request, wire::Failure::Unconfirmed),
                Some(Err(error)) => refused(request, error),
                None => refused(
                    request,
                    if arrived.mutation.is_some() {
                        wire::Failure::Unconfirmed
                    } else {
                        arrived.failure
                    },
                ),
            }];
        }
        let mutation_uncertain = matches!(
            &arrived.mutation,
            Some(Ok(_) | Err(wire::Failure::Unconfirmed))
        );
        let prepared = arrived.prepared.filter(|prepared| {
            prepared.source.usable(
                &pending.route.facts,
                &state.prepared_executables,
                pending.lease,
                now,
            )
        });
        let Some(prepared) = prepared else {
            self.close(request, now);
            return vec![refused(
                request,
                if mutation_uncertain {
                    wire::Failure::Unconfirmed
                } else {
                    arrived.failure
                },
            )];
        };
        if matches!(pending.purpose, Purpose::Watch) {
            let valid = if pending.restoring {
                self.snapshot.watches.watches().iter().any(|watch| {
                    watch.request == request
                        && watch.caller == prepared.admitted.caller
                        && watch.helper == prepared.admitted.helper
                })
            } else {
                self.snapshot
                    .watches
                    .admit(
                        now / 1000,
                        request,
                        prepared.admitted.caller.clone(),
                        prepared.admitted.helper,
                    )
                    .is_ok()
            };
            let removed = if valid {
                self.authority
                    .revalidate_owner(now / 1000, &prepared.admitted.caller, |reference| {
                        arrived.icons.contains(reference)
                    })
                    .ok()
            } else {
                None
            };
            if let Some(removed) = removed {
                self.dirty |= removed.prompts != 0 || removed.tokens != 0;
                for (reference, bitmap) in arrived.pictures {
                    if self
                        .authority
                        .pending_prompts()
                        .iter()
                        .any(|p| p.request.presentation.icon == reference)
                    {
                        self.pictures.insert(reference.id, bitmap);
                    }
                }
                if !pending.restoring {
                    self.snapshot.routes.push(pending.route.clone());
                    self.dirty = true;
                }
                self.live.insert(
                    request,
                    Live {
                        route: pending.route,
                        prepared,
                    },
                );
                return vec![if pending.restoring {
                    DesktopAction::SendDesktopServiceEvent {
                        request,
                        body: Reply::OwnerWatching
                            .encode()
                            .expect("fixed owner watch ready event"),
                    }
                } else {
                    ready(request)
                }];
            }
            self.close(request, now);
            return vec![refused(request, wire::Failure::SourceChanged)];
        }
        let caller = &prepared.admitted.caller;
        let live = self.live.values().any(|live| {
            live.prepared.admitted.caller == *caller
                && live.prepared.admitted.helper == prepared.admitted.helper
        });
        if !live || self.authority.requires_revalidation(&caller.runtime) {
            self.close(request, now);
            return vec![refused(
                request,
                if mutation_uncertain {
                    wire::Failure::Unconfirmed
                } else {
                    wire::Failure::NotAllowed
                },
            )];
        }
        match pending.purpose {
            Purpose::Prepare {
                caller: expected, ..
            } => {
                if expected != *caller {
                    return vec![refused(request, wire::Failure::SourceChanged)];
                }
                let Some(staged) = arrived.staged else {
                    return vec![refused(request, arrived.failure)];
                };
                let Call::PrepareInstall {
                    name,
                    editable_name,
                    ..
                } = &pending.route.envelope.call
                else {
                    unreachable!()
                };
                let result = self.authority.prepare(
                    now / 1000,
                    caller,
                    OpaqueTicket::new(uuid::Uuid::new_v4().to_string()).expect("UUID ticket"),
                    PrepareRequest {
                        presentation: Presentation {
                            name: name.clone(),
                            icon: staged.reference.clone(),
                        },
                        launcher_type: LauncherType::Application,
                        target: None,
                        editable_name: *editable_name,
                        editable_icon: false,
                    },
                    CONSENT_MILLIS,
                );
                match result {
                    Ok(prompt) => {
                        self.snapshot.questions.push(Question {
                            route: pending.route,
                            prompt: prompt.id.clone(),
                            answered: false,
                        });
                        if !self.snapshot_fits() {
                            self.snapshot.questions.pop();
                            let _ = self
                                .authority
                                .cancel(now / 1000, &caller.runtime, &prompt.id);
                            return vec![refused(request, wire::Failure::Limit)];
                        }
                        self.pictures
                            .insert(staged.reference.id, staged.icon.bitmap_arc());
                        self.dirty = true;
                        Vec::new()
                    }
                    Err(error) => vec![refused(request, authority_failure(error))],
                }
            }
            Purpose::Approve { prompt, selected } => {
                let result = if prompt.caller == *caller
                    && arrived.icons.contains(&prompt.request.presentation.icon)
                {
                    self.authority.approve(
                        now / 1000,
                        caller,
                        &prompt.id,
                        selected,
                        OpaqueToken::new(uuid::Uuid::new_v4().to_string()).expect("UUID entropy"),
                        CONSENT_MILLIS,
                    )
                } else {
                    Err(crate::dynamic_launcher::authority::Failure::SourceChanged)
                };
                self.dirty = true;
                if let Some(question) = self
                    .snapshot
                    .questions
                    .iter_mut()
                    .find(|q| q.prompt == prompt.id)
                {
                    question.answered = true;
                }
                match result {
                    Ok(grant) if self.snapshot_fits() => vec![answer(
                        request,
                        Reply::Prepared {
                            name: grant.presentation.name,
                            token: grant.token.as_str().into(),
                        },
                    )],
                    Ok(grant) => {
                        let _ = self.authority.cancel(
                            now / 1000,
                            &grant.caller.runtime,
                            &grant.prompt_id,
                        );
                        vec![refused(request, wire::Failure::Limit)]
                    }
                    Err(error) => {
                        let _ =
                            self.authority
                                .cancel(now / 1000, &prompt.caller.runtime, &prompt.id);
                        vec![refused(request, authority_failure(error))]
                    }
                }
            }
            Purpose::Owned {
                caller: expected, ..
            } => {
                if expected != *caller {
                    return vec![refused(request, wire::Failure::SourceChanged)];
                }
                match arrived.owned {
                    Some(Ok(worker::OwnedAnswer::Launch {
                        metadata,
                        selection,
                    })) => {
                        if !selection.current() {
                            return vec![refused(request, wire::Failure::SourceChanged)];
                        }
                        let Call::Launch {
                            activation_token, ..
                        } = &pending.route.envelope.call
                        else {
                            unreachable!()
                        };
                        let activation_source = match activation_token {
                            Some(token) => LaunchActivationSource::DesktopServiceRequestWithToken {
                                request,
                                token: token.clone(),
                            },
                            None => LaunchActivationSource::DesktopServiceRequest { request },
                        };
                        let Some(operation) = super::dynamic_launcher_activation::launch(
                            state,
                            &prepared.source,
                            &metadata,
                            activation_source,
                        ) else {
                            return vec![refused(request, wire::Failure::SourceChanged)];
                        };
                        // Ordinary broker launch consumes this lease; drop it from snapshot without
                        // releasing it here.
                        if let Some(lease) = pending.lease {
                            self.snapshot.leases.retain(|owned| *owned != lease);
                            self.dirty = true;
                        }
                        vec![operation, answer(request, Reply::Launched)]
                    }
                    Some(Ok(worker::OwnedAnswer::Preview(preview))) => {
                        let (desktop_file_id, kind) = match &pending.route.envelope.call {
                            Call::GetDesktopEntry { desktop_file_id } => {
                                (desktop_file_id.clone(), wire::BlobKind::DesktopEntry)
                            }
                            Call::GetIcon { desktop_file_id } => {
                                (desktop_file_id.clone(), wire::BlobKind::Icon)
                            }
                            _ => unreachable!(),
                        };
                        if preview.description.phase
                            == crate::dynamic_launcher::store::Phase::Removed
                        {
                            return vec![refused(request, wire::Failure::NotFound)];
                        }
                        let recovery_namespace = if preview.description.phase
                            == crate::dynamic_launcher::store::Phase::Prepared
                        {
                            let namespace = self.data_root.as_ref().and_then(|root| {
                                super::dynamic_launcher_namespace::NamespaceSnapshot::capture(
                                    root,
                                    &desktop_file_id,
                                    false,
                                )
                                .ok()
                            });
                            let Some(namespace) = namespace else {
                                return vec![refused(request, wire::Failure::Conflict)];
                            };
                            Some(Box::new(namespace))
                        } else {
                            None
                        };
                        let bytes = match kind {
                            wire::BlobKind::DesktopEntry => preview.description.entry_bytes,
                            wire::BlobKind::Icon => preview.description.icon_bytes,
                        };
                        // Reserve before reading either payload. The next pass
                        // retains this request's original deadline and lease.
                        let writer = match self.pool.begin_download(
                            now / 1000,
                            &caller.runtime,
                            &uuid::Uuid::new_v4().to_string(),
                            kind,
                            bytes,
                        ) {
                            Ok(writer) => writer,
                            Err(_) => return vec![refused(request, wire::Failure::Limit)],
                        };
                        self.dirty = true;
                        pending.purpose = Purpose::Owned {
                            caller: expected,
                            mutating: recovery_namespace.is_some(),
                            input: Some(worker::OwnedOperation::Download {
                                desktop_file_id,
                                preview,
                                writer,
                                kind,
                                recovery_namespace,
                            }),
                        };
                        self.pending.push_back(pending);
                        request_wake(state, MIN_DESKTOP_WAKE_MICROS);
                        Vec::new()
                    }
                    Some(Ok(worker::OwnedAnswer::Download {
                        mut writer,
                        kind,
                        bytes,
                        size,
                        ..
                    })) => {
                        match self
                            .pool
                            .finish_download(now / 1000, &caller.runtime, &mut writer)
                        {
                            Ok(transfer) => vec![answer(
                                request,
                                match kind {
                                    wire::BlobKind::DesktopEntry => Reply::DesktopEntry {
                                        transfer: transfer.as_str().into(),
                                        bytes,
                                    },
                                    wire::BlobKind::Icon => Reply::Icon {
                                        transfer: transfer.as_str().into(),
                                        bytes,
                                        format: "png".into(),
                                        size,
                                    },
                                },
                            )],
                            Err(_) => vec![refused(request, wire::Failure::Cancelled)],
                        }
                    }
                    Some(Ok(worker::OwnedAnswer::Unconfirmed(_))) => {
                        vec![refused(request, wire::Failure::Unconfirmed)]
                    }
                    Some(Ok(_)) => vec![refused(request, wire::Failure::Transport)],
                    Some(Err(error)) => vec![refused(request, error)],
                    None => vec![refused(
                        request,
                        if arrived.mutation.is_some() {
                            wire::Failure::Unconfirmed
                        } else {
                            arrived.failure
                        },
                    )],
                }
            }
            Purpose::Watch | Purpose::Install { .. } => unreachable!(),
        }
    }

    fn poll(
        &mut self,
        state: &mut DesktopState,
        visible_icons: &[program::Application],
        now: u64,
    ) -> Vec<DesktopAction> {
        let mut actions = Vec::new();
        self.expire_activations(state, now, &mut actions);
        for pending in std::mem::take(&mut self.deferred) {
            let request = pending.route.request;
            if now >= pending.deadline {
                self.close(request, now);
                actions.push(refused(request, wire::Failure::SourceChanged));
            } else if program::catalog_refresh_pending() {
                self.deferred.push_back(pending);
            } else {
                let action = self.queue_watch_until(
                    state,
                    pending.route,
                    pending.restoring,
                    now,
                    pending.deadline,
                );
                if action != DesktopAction::None {
                    if matches!(action, DesktopAction::AnswerDesktopServiceRequest { .. }) {
                        self.close(request, now);
                    }
                    actions.push(action);
                }
            }
        }
        let expired = self
            .pending
            .iter()
            .filter(|pending| {
                pending.deadline <= now
                    || (pending.purpose.mutating()
                        && self.reading == Some(JobKey::Source(pending.route.request))
                        && (!pending.snapshot.current(&pending.route.facts)
                            || pending.lease.is_some_and(|lease| {
                                !state.prepared_executables.iter().any(|receipt| {
                                    receipt.request == lease
                                        && receipt.expires_monotonic_micros > now
                                })
                            })))
            })
            .map(|pending| {
                (
                    pending.route.request,
                    if pending.purpose.mutating()
                        && self.reading == Some(JobKey::Source(pending.route.request))
                    {
                        wire::Failure::Unconfirmed
                    } else {
                        wire::Failure::SourceChanged
                    },
                )
            })
            .collect::<Vec<_>>();
        for (request, reason) in expired {
            self.close(request, now);
            actions.push(refused(request, reason));
        }
        if let Some(arrived) = self.reader.as_ref().and_then(|reader| reader.answer()) {
            if self.reading == Some(arrived.request) {
                self.reading = None;
                // Also fence a successful late completion whose public caller
                // went away. Committed bytes remain discoverable normally.
                let changed = matches!(
                    &arrived.mutation,
                    Some(Ok(_) | Err(wire::Failure::Unconfirmed))
                );
                self.cleanup_deadline = None;
                self.dirty |= !arrived.discarded.is_empty();
                self.snapshot
                    .icons
                    .retain(|receipt| !arrived.discarded.contains(receipt));
                if let Some(staged) = &arrived.staged {
                    self.snapshot.icons.push(staged.receipt.clone());
                    self.dirty = true;
                }
                if let JobKey::Icon(id) = arrived.request {
                    self.adopt_icon(id, arrived.icon, now);
                } else if let JobKey::Activation(id) = arrived.request {
                    actions.extend(self.adopt_activation(state, id, arrived.activation, now));
                } else if let Some(index) = self
                    .pending
                    .iter()
                    .position(|p| JobKey::Source(p.route.request) == arrived.request)
                {
                    let pending = self
                        .pending
                        .remove(index)
                        .expect("located launcher source request");
                    actions.extend(self.adopt(state, pending, arrived, now));
                }
                // Adopt recovered read before invalidate_catalog() so publication does not
                // invalidate its own source projection.
                if changed {
                    program::invalidate_catalog();
                }
            }
        }
        // Release only receipts allocated by this controller, including an
        // allocation restored after the predecessor stopped during source IO.
        let old_lease_count = self.snapshot.leases.len();
        self.snapshot.leases.retain(|lease| {
            if self
                .pending
                .iter()
                .any(|pending| pending.lease == Some(*lease))
                || self
                    .activations
                    .iter()
                    .any(|pending| pending.lease == Some(*lease))
            {
                return true;
            }
            if let Some(receipt) = state
                .prepared_executables
                .iter()
                .find(|receipt| receipt.request == *lease)
            {
                actions.push(DesktopAction::ReleaseExecutable {
                    reference: receipt.reference.clone(),
                });
            }
            false
        });
        self.dirty |= old_lease_count != self.snapshot.leases.len();
        self.dispatch_activation(state, now, &mut actions);
        if self.reading.is_none() {
            if let Some(pending) = self.pending.front() {
                let receipt = pending.lease.and_then(|lease| {
                    state
                        .prepared_executables
                        .iter()
                        .find(|receipt| receipt.request == lease)
                });
                if pending.lease.is_none() || receipt.is_some() {
                    let request = pending.route.request;
                    if !pending.snapshot.current(&pending.route.facts)
                        || matches!(&pending.purpose, Purpose::Install { input: Some(input), .. } if !input.namespace.current())
                        || matches!(&pending.purpose, Purpose::Owned { input: Some(worker::OwnedOperation::Download { recovery_namespace: Some(namespace), .. }), .. } if !namespace.current())
                        || matches!(&pending.purpose, Purpose::Owned { input: Some(worker::OwnedOperation::Launch { selection, .. }), .. } if !selection.current())
                    {
                        self.close(request, now);
                        actions.push(refused(request, wire::Failure::SourceChanged));
                        request_wake(state, MIN_DESKTOP_WAKE_MICROS);
                        return actions;
                    }
                    let mut icons = self.icon_receipts_for(request);
                    let mut pictures = Vec::new();
                    let stage = match &self.pending.front().expect("pending source").purpose {
                        Purpose::Watch => {
                            pictures.extend(
                                self.authority
                                    .pending_prompts()
                                    .iter()
                                    .map(|p| p.request.presentation.icon.id.clone()),
                            );
                            None
                        }
                        Purpose::Prepare { .. } => None,
                        Purpose::Approve { prompt, .. } => {
                            icons = self
                                .snapshot
                                .icons
                                .iter()
                                .filter(|receipt| {
                                    receipt.id() == prompt.request.presentation.icon.id
                                })
                                .cloned()
                                .collect();
                            None
                        }
                        Purpose::Install { .. } | Purpose::Owned { .. } => None,
                    };
                    let preparation = Preparation {
                        snapshot: pending.snapshot.clone(),
                        receipt: receipt.map(|receipt| ExpectedReceipt {
                            receipt: receipt.clone(),
                            request: receipt.request,
                            reference: receipt.reference.clone(),
                        }),
                        facts: pending.route.facts.clone(),
                        request,
                        epoch: pending.route.envelope.bus_epoch.clone(),
                        sender: pending.route.envelope.sender.clone(),
                        cancellation: pending.cancellation.clone(),
                    };
                    let stage = if let Purpose::Prepare { upload, .. } =
                        &mut self.pending.front_mut().expect("pending source").purpose
                    {
                        upload.take()
                    } else {
                        stage
                    };
                    let install = if let Purpose::Install { input, .. } =
                        &mut self.pending.front_mut().expect("pending source").purpose
                    {
                        input.take().map(|input| *input)
                    } else {
                        None
                    };
                    let job = SourceJob {
                        request: JobKey::Source(request),
                        preparation: Some(preparation),
                        icons,
                        pictures,
                        stage,
                        discard: Vec::new(),
                        data_root: self.data_root.clone(),
                        install,
                        owned: if let Purpose::Owned { caller, input, .. } =
                            &mut self.pending.front_mut().expect("pending source").purpose
                        {
                            input.take().map(|operation| (caller.clone(), operation))
                        } else {
                            None
                        },
                        activation: None,
                        icon: None,
                    };
                    if self.submit(job) {
                        self.reading = Some(JobKey::Source(request));
                    } else {
                        self.close(request, now);
                        actions.push(refused(request, wire::Failure::Transport));
                    }
                }
            }
        }
        let _ = self.pool.expire(now / 1000);
        if self
            .authority
            .expire(now / 1000)
            .is_ok_and(|usage| usage.prompts != 0 || usage.tokens != 0)
        {
            self.dirty = true;
        }
        let restoring = self
            .pending
            .iter()
            .filter(|pending| pending.restoring)
            .map(|pending| pending.route.request)
            .chain(
                self.deferred
                    .iter()
                    .filter(|pending| pending.restoring)
                    .map(|pending| pending.route.request),
            )
            .collect::<BTreeSet<_>>();
        let restoring_owners = self
            .snapshot
            .watches
            .watches()
            .iter()
            .filter(|watch| restoring.contains(&watch.request))
            .map(|watch| watch.caller.runtime.clone())
            .collect::<Vec<_>>();
        let retired = self
            .snapshot
            .watches
            .settle_idle(now / 1000, |runtime| {
                let usage = self.pool.owner_usage(&runtime.owner);
                let approvals = self.authority.usage(Some(&runtime.owner));
                usage.uploads != 0
                    || usage.downloads != 0
                    || approvals.prompts != 0
                    || approvals.tokens != 0
                    || restoring_owners.contains(runtime)
                    || self
                        .pending
                        .iter()
                        .any(|pending| pending.purpose.runtime() == Some(runtime))
            })
            .unwrap_or_default();
        for watch in retired {
            self.dirty = true;
            self.close(watch.request, now);
            actions.push(answer(watch.request, Reply::Released));
        }
        self.collect_retired(&mut actions);
        self.dispatch_icon(state, visible_icons, now);
        if self.reading.is_none() && self.pending.is_empty() && self.activations.is_empty() {
            let referenced = self
                .authority
                .pending_prompts()
                .iter()
                .map(|p| p.request.presentation.icon.id.as_str())
                .chain(
                    self.authority
                        .install_grants()
                        .iter()
                        .map(|g| g.presentation.icon.id.as_str()),
                )
                .collect::<BTreeSet<_>>();
            let discard = self
                .snapshot
                .icons
                .iter()
                .filter(|receipt| {
                    !referenced.contains(receipt.id())
                        && !self.cleanup_attempted.contains(receipt.id())
                })
                .cloned()
                .collect::<Vec<_>>();
            if !discard.is_empty() {
                self.cleanup_attempted
                    .extend(discard.iter().map(|receipt| receipt.id().to_owned()));
                let job = SourceJob {
                    request: JobKey::Source(0),
                    preparation: None,
                    icons: Vec::new(),
                    stage: None,
                    pictures: Vec::new(),
                    discard,
                    data_root: self.data_root.clone(),
                    install: None,
                    owned: None,
                    activation: None,
                    icon: None,
                };
                if self.submit(job) {
                    self.reading = Some(JobKey::Source(0));
                    self.cleanup_deadline = now.checked_add(SOURCE_MICROS);
                }
            }
        }
        // A canceled read can remain blocked on storage. With no waiting
        // operation it needs no timer; the next real event drains its result.
        if !self.pending.is_empty()
            || !self.activations.is_empty()
            || self.icon_waiting(now)
            || !self.deferred.is_empty()
            || self.cleanup_deadline.is_some_and(|deadline| now < deadline)
        {
            request_wake(state, 50_000);
        }
        if let Some(deadline) = self
            .snapshot
            .watches
            .admission_deadline()
            .into_iter()
            .chain(self.pool.next_deadline_ms())
            .chain(self.authority.next_deadline())
            .min()
        {
            request_wake(
                state,
                deadline
                    .saturating_mul(1000)
                    .saturating_sub(now)
                    .max(MIN_DESKTOP_WAKE_MICROS),
            );
        }
        actions
    }
}

fn with_runtime(
    state: &mut DesktopState,
    now: u64,
    unavailable: DesktopAction,
    run: impl FnOnce(&mut Runtime, &mut DesktopState) -> DesktopAction,
) -> DesktopAction {
    RUNTIME.with(|held| {
        let mut held = held.borrow_mut();
        if held.is_none() {
            *held = Runtime::new(
                generation_state(state).dynamic_launcher_service.clone(),
                now,
            );
        }
        let Some(runtime) = held.as_mut() else {
            return unavailable;
        };
        let action = run(runtime, state);
        runtime.persist(state);
        action
    })
}

/// Exact local-consent projection. The verified requester is separate from the
/// proposed opaque name; pixels are shared immutable worker output. Neither is
/// serialized as permission or translated through an interface catalog.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ConsentView {
    pub prompt: PendingPrompt,
    pub requester: String,
    pub namespace: String,
    pub bitmap: Arc<seeddesk_core::icon::Bitmap>,
}
impl std::fmt::Debug for ConsentView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("LauncherConsentView(<redacted>)")
    }
}

#[cfg(test)]
thread_local! {
    static TEST_CONSENT_VIEWS: RefCell<Option<Vec<ConsentView>>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(super) struct TestLauncherConsent;

#[cfg(test)]
impl TestLauncherConsent {
    pub(super) fn install() -> Self {
        use crate::dynamic_launcher::authority::{OwnerKey, RuntimeOwner, SourceBinding};
        let owner = OwnerKey::new("fixture-principal".into(), "org.example.launcher".into())
            .expect("valid owner key");
        let runtime = RuntimeOwner::new(
            owner,
            "fixture_epoch".into(),
            ":1.55".into(),
            Some(DesktopApplicationInstance::Launch { serial: 55 }),
            None,
        )
        .expect("valid runtime owner");
        let source = SourceBinding::new("fixture-install".into(), "rev-1".into(), "a".repeat(64))
            .expect("valid source binding");
        let caller = AuthenticatedCaller::new(runtime, source).expect("valid caller");
        let icon = IconRef::new(
            "fixture-icon".into(),
            "b".repeat(64),
            64,
            1,
            "image/png".into(),
        )
        .expect("valid icon");
        let mut authority =
            Authority::new("fixture-clock".into(), Limits::default()).expect("valid authority");
        let prompt = authority
            .prepare(
                1,
                &caller,
                OpaqueTicket::new("fixture-launcher-ticket-0001".into()).expect("valid ticket"),
                PrepareRequest {
                    presentation: Presentation {
                        name: "Fixture Launcher".into(),
                        icon,
                    },
                    launcher_type: LauncherType::Application,
                    target: None,
                    editable_name: true,
                    editable_icon: false,
                },
                300_000,
            )
            .expect("valid prompt");
        let view = ConsentView {
            prompt,
            requester: "Fixture Launcher Requester".into(),
            namespace: "org.example.launcher".into(),
            bitmap: Arc::new(seeddesk_core::icon::Bitmap {
                width: 1,
                height: 1,
                pixels: vec![text_rgba()],
            }),
        };
        TEST_CONSENT_VIEWS.with(|held| {
            assert!(held.borrow_mut().replace(vec![view]).is_none());
        });
        Self
    }
}

#[cfg(test)]
impl Drop for TestLauncherConsent {
    fn drop(&mut self) {
        TEST_CONSENT_VIEWS.with(|held| held.borrow_mut().take());
    }
}

pub(super) fn consent_views() -> Vec<ConsentView> {
    #[cfg(test)]
    if let Some(views) = TEST_CONSENT_VIEWS.with(|held| held.borrow().clone()) {
        return views;
    }
    RUNTIME.with(|held| {
        let held = held.borrow();
        let Some(runtime) = held.as_ref() else { return Vec::new(); };
        if runtime.authority.pending_prompts().is_empty() { return Vec::new(); }
        let Some(now) = clock() else { return Vec::new(); };
        runtime.authority.pending_prompts().iter().filter_map(|prompt| {
            if prompt.deadline_ms <= now / 1000 || runtime.authority.requires_revalidation(&prompt.caller.runtime)
                || runtime.pending.iter().any(|p| matches!(&p.purpose, Purpose::Approve { prompt: pending, .. } if pending.id == prompt.id)) { return None; }
            let question = runtime.snapshot.questions.iter().find(|q| q.prompt == prompt.id && !q.answered)?;
            let live = runtime.live.values().find(|live| live.prepared.admitted.caller == prompt.caller)?;
            if !live.prepared.source.snapshot().current(&question.route.facts) { return None; }
            Some(ConsentView { prompt: prompt.clone(), requester: live.prepared.source.snapshot().label().into(),
                namespace: prompt.caller.runtime.owner.namespace.clone(), bitmap: Arc::clone(runtime.pictures.get(&prompt.request.presentation.icon.id)?) })
        }).collect()
    })
}

pub(super) fn decide_consent(
    state: &mut DesktopState,
    view: &ConsentView,
    name: String,
    allow: bool,
    local: bool,
) -> DesktopAction {
    let generation = generation_state(state);
    if !local
        || !state.power.session_active
        || state.power.preparing
        || state.power.lock_required
        || generation.locked()
        || generation.authentication.is_some()
        || matches!(generation.shutdown, Some(ShutdownState::Confirmation(_)))
        || display_confirmation_visible(state)
        || !consent_views().contains(view)
    {
        return DesktopAction::None;
    }
    let Some(now) = clock() else {
        return DesktopAction::None;
    };
    with_runtime(state, now, DesktopAction::None, |runtime, state| {
        let Some(question) = runtime
            .snapshot
            .questions
            .iter()
            .find(|q| q.prompt == view.prompt.id)
            .cloned()
        else {
            return DesktopAction::None;
        };
        if !allow {
            let _ =
                runtime
                    .authority
                    .cancel(now / 1000, &view.prompt.caller.runtime, &view.prompt.id);
            runtime.close(question.route.request, now);
            runtime.dirty = true;
            return refused(question.route.request, wire::Failure::Cancelled);
        }
        if name.trim().is_empty()
            || name.len() > crate::dynamic_launcher::authority::MAX_NAME_BYTES
            || name.chars().any(char::is_control)
            || (!view.prompt.request.editable_name && name != view.prompt.request.presentation.name)
        {
            return DesktopAction::None;
        }
        let request = question.route.request;
        let action = runtime.queue_operation(
            state,
            question.route,
            Purpose::Approve {
                prompt: Box::new(view.prompt.clone()),
                selected: Presentation {
                    name,
                    icon: view.prompt.request.presentation.icon.clone(),
                },
            },
            now,
        );
        if matches!(action, DesktopAction::AnswerDesktopServiceRequest { .. }) {
            runtime.close(request, now);
        }
        action
    })
}

pub(super) fn handle(
    state: &mut DesktopState,
    request: u64,
    facts: RequestFacts,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    if request == 0 || descriptor {
        return refused(request, wire::Failure::InvalidArgument);
    }
    let Ok(envelope) = Envelope::decode(body) else {
        return refused(request, wire::Failure::InvalidArgument);
    };
    // This static query grants no owner, transfer or permission authority.
    if matches!(envelope.call, Call::Capabilities) {
        return answer(
            request,
            Reply::Capabilities {
                supported_launcher_types: wire::SUPPORTED_LAUNCHER_TYPES,
            },
        );
    }
    if !facts.eligible() || matches!(envelope.call, Call::OwnerLost) {
        return refused(request, wire::Failure::NotAllowed);
    }
    let Some(now) = clock() else {
        return refused(request, wire::Failure::Transport);
    };
    with_runtime(
        state,
        now,
        refused(request, wire::Failure::Transport),
        |runtime, state| {
            if matches!(envelope.call, Call::WatchOwner) {
                return runtime.queue_watch(
                    state,
                    Route {
                        request,
                        facts,
                        envelope,
                    },
                    false,
                    now,
                );
            }
            let Some(caller) = runtime.caller(request, &facts, &envelope, now) else {
                return refused(request, wire::Failure::NotAllowed);
            };
            if matches!(envelope.call, Call::PrepareInstall { .. }) {
                return runtime.prepare_install(
                    state,
                    Route {
                        request,
                        facts,
                        envelope,
                    },
                    caller,
                    now,
                );
            }
            if matches!(envelope.call, Call::Install { .. }) {
                return runtime.install(
                    state,
                    Route {
                        request,
                        facts,
                        envelope,
                    },
                    caller,
                    now,
                );
            }
            if matches!(
                envelope.call,
                Call::GetDesktopEntry { .. }
                    | Call::GetIcon { .. }
                    | Call::Uninstall { .. }
                    | Call::Launch { .. }
            ) {
                return runtime.owned(
                    state,
                    Route {
                        request,
                        facts,
                        envelope,
                    },
                    caller,
                    now,
                );
            }
            if let Call::CancelRequest { request_handle } = &envelope.call {
                return runtime.cancel_question(request, &caller, request_handle, now);
            }
            let action = runtime.transfer(request, &caller, envelope.call, now);
            request_wake(state, MIN_DESKTOP_WAKE_MICROS);
            action
        },
    )
}

pub(super) fn subscription_restored(state: &mut DesktopState, request: u64) -> DesktopAction {
    if !generation_state(state)
        .dynamic_launcher_service
        .as_ref()
        .is_some_and(|snapshot| snapshot.routes.iter().any(|route| route.request == request))
    {
        return DesktopAction::None;
    }
    let Some(now) = clock() else {
        return DesktopAction::None;
    };
    // Only the broker emits this callback for the actual retained connection.
    with_runtime(
        state,
        now,
        refused(request, wire::Failure::SourceChanged),
        |runtime, state| {
            let Some(route) = runtime
                .snapshot
                .routes
                .iter()
                .find(|route| route.request == request)
                .cloned()
            else {
                return DesktopAction::None;
            };
            let queued = runtime.queue_watch(state, route, true, now);
            if queued == DesktopAction::None {
                // Broker requires Establish in this restore response; this creates no live caller
                // during source IO.
                DesktopAction::EstablishDesktopServiceSubscription {
                    request,
                    body: Reply::OwnerRevalidating
                        .encode()
                        .expect("fixed watch revalidation event"),
                }
            } else {
                queued
            }
        },
    )
}
pub(super) fn request_closed(state: &mut DesktopState, request: u64) {
    let now = clock().unwrap_or(u64::MAX);
    RUNTIME.with(|held| {
        if let Some(runtime) = held.borrow_mut().as_mut() {
            runtime.close(request, now);
            runtime.persist(state);
        } else {
            // A closure can precede restoration; remove serialized custody too.
            if !generation_state(state)
                .dynamic_launcher_service
                .as_ref()
                .is_some_and(|snapshot| {
                    snapshot.routes.iter().any(|route| route.request == request)
                        || snapshot
                            .questions
                            .iter()
                            .any(|q| q.route.request == request)
                })
            {
                return;
            }
            update_generation_state(state, |generation| {
                if let Some(snapshot) = &mut generation.dynamic_launcher_service {
                    if let Some(question) = snapshot
                        .questions
                        .iter()
                        .find(|q| q.route.request == request)
                    {
                        if let Some(authority) = &mut snapshot.authority {
                            authority.revoke_prompt(&question.prompt);
                        }
                    }
                    snapshot.questions.retain(|q| q.route.request != request);
                    if let Some(watch) = snapshot.watches.closed(request) {
                        if let Some(authority) = &mut snapshot.authority {
                            let _ = authority.revoke_runtime(&watch.caller.runtime);
                        }
                    }
                    snapshot.routes.retain(|route| route.request != request);
                }
            });
        }
    });
}
pub(super) fn poll(state: &mut DesktopState) -> DesktopAction {
    let local_permitted = activations::permitted(state);
    let visible_icons = icons::visible(state);
    RUNTIME.with(|held| {
        let mut held = held.borrow_mut();
        if held.is_none() && !visible_icons.is_empty() {
            *held = Runtime::new(
                generation_state(state).dynamic_launcher_service.clone(),
                clock().unwrap_or(u64::MAX),
            );
        }
        let Some(runtime) = held.as_mut() else {
            return DesktopAction::None;
        };
        runtime.local_permitted = local_permitted;
        let actions = runtime.poll(state, &visible_icons, clock().unwrap_or(u64::MAX));
        runtime.persist(state);
        desktop_actions(actions)
    })
}

pub(super) fn validate(generation: &GenerationState) -> Result<()> {
    let Some(snapshot) = &generation.dynamic_launcher_service else {
        return Ok(());
    };
    anyhow::ensure!(
        serde_json::to_vec(snapshot)?.len() <= SNAPSHOT_BYTES
            && snapshot.routes.len() <= GENERATION_WATCHES
            && snapshot.leases.len() <= MAX_PENDING
            && snapshot.icons.len() <= 32
            && snapshot.questions.len() <= 20,
        "launcher service snapshot exceeds its bound"
    );
    let mut requests = BTreeSet::new();
    for route in &snapshot.routes {
        route.envelope.validate()?;
        anyhow::ensure!(
            route.request != 0
                && requests.insert(route.request)
                && route.facts.eligible()
                && matches!(route.envelope.call, Call::WatchOwner)
                && snapshot
                    .watches
                    .watches()
                    .iter()
                    .any(|watch| watch.request == route.request),
            "invalid retained launcher watch description"
        );
    }
    anyhow::ensure!(
        requests.len() == snapshot.watches.watches().len(),
        "missing launcher watch route"
    );
    anyhow::ensure!(
        snapshot.leases.iter().collect::<BTreeSet<_>>().len() == snapshot.leases.len(),
        "duplicate launcher image lease"
    );
    WatchRegistry::restore(snapshot.watches.clone(), u64::MAX, &snapshot.epoch, |_| {
        true
    })
    .map_err(|_| anyhow::anyhow!("invalid launcher watch snapshot"))?;
    Transfers::new(snapshot.transfers, TRANSFER_MILLIS)
        .map_err(|_| anyhow::anyhow!("invalid launcher transfer serial"))?;
    let mut question_ids = Vec::new();
    for question in &snapshot.questions {
        question.route.envelope.validate()?;
        anyhow::ensure!(
            question.route.request != 0
                && requests.insert(question.route.request)
                && question.route.facts.eligible()
                && matches!(
                    question.route.envelope.call,
                    Call::PrepareInstall {
                        launcher_type: 1,
                        target: None,
                        ..
                    }
                )
                && !question_ids.contains(&question.prompt),
            "invalid launcher consent route"
        );
        question_ids.push(question.prompt.clone());
    }
    if let Some(authority) = &snapshot.authority {
        Authority::restore_deferred(
            authority.clone(),
            u64::MAX,
            &snapshot.epoch,
            Limits::default(),
        )
        .map_err(|_| anyhow::anyhow!("invalid launcher consent snapshot"))?;
    }
    let mut icons = BTreeSet::new();
    for receipt in &snapshot.icons {
        anyhow::ensure!(
            receipt.id().len() == 32
                && receipt
                    .id()
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                && (1..=crate::dynamic_launcher::wire::MAX_ICON_BYTES as u64)
                    .contains(&receipt.encoded_length())
                && icons.insert(receipt.id()),
            "invalid or duplicate launcher icon receipt"
        );
    }
    Ok(())
}

pub(super) struct Lifetime;
impl Drop for Lifetime {
    fn drop(&mut self) {
        RUNTIME.with(|held| {
            if let Some(runtime) = held.borrow_mut().take() {
                for pending in &runtime.activations {
                    pending.cancellation.cancel();
                }
                for pending in &runtime.pending {
                    pending.cancellation.cancel();
                }
                // Never close predecessor subscriptions on a rejected proposal; the accepted
                // successor reconstructs only broker-held routes.
            }
        });
    }
}

#[cfg(test)]
#[path = "dynamic_launcher_service_tests.rs"]
mod tests;
