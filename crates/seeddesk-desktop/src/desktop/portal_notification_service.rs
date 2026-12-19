//! Authenticated ingress via the capacity-one DesktopReader with bounded pending calls/receipts.
//! Ingress never launches; click prep shares the reader and returns only to the controller holding
//! original local intent.
use super::*;
use crate::notification_portal::{
    admission::{CurrentSource, Ingress},
    lifetime::{LiveRoute, RetainedScope},
    wire::{self, Operation, Outcome, Reply, RouteIdentity, WatchFrame},
};
use seeddesk_core::{
    desktop_protocol::{ExecutableRequestId, PreparedExecutable},
    launch_image::AuthenticatedImage,
    process_facts::ProcessReference,
};
use std::collections::VecDeque;

const MAX_PENDING: usize = 8;
const MAX_WATCHES: usize = 32;
const INGRESS_MICROS: u64 = 3_000_000;

/// Only the broker's SubscriptionRestored event makes a migrated stream live.
/// Source/binding revalidation remains necessary before an action is emitted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NotificationWatch {
    request: u64,
    application: String,
    instance: DesktopApplicationInstance,
    helper: ProcessReference,
    service_instance: String,
}

#[derive(Clone)]
pub(super) struct Admission {
    pub(super) source: DesktopServiceRequestSource,
    pub(super) application: String,
    pub(super) instance: DesktopApplicationInstance,
    pub(super) origin: DesktopServiceOrigin,
    pub(super) relay: bool,
    pub(super) image: Option<AuthenticatedImage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SourceSnapshot {
    Installed(
        Box<crate::program::installed_source::SelectedApplication>,
        Vec<ApplicationSpec>,
    ),
    Registered(Box<ApplicationSpec>),
}

fn installed_launchers() -> Vec<ApplicationSpec> {
    // Helper specs ignore controller; empty string avoids reading host launch records during
    // dispatch.
    super::manifest::generation_manifest_with_controller(desktop_policy(), String::new())
        .applications
        .into_iter()
        .filter(|spec| {
            matches!(
                spec.id.as_str(),
                DESKTOP_ENTRY_APPLICATION_ID
                    | DESKTOP_ENTRY_DBUS_APPLICATION_ID
                    | DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID
            )
        })
        .collect()
}

impl SourceSnapshot {
    fn selected(admission: &Admission) -> Option<Self> {
        let source = authenticated_notification_source(
            &admission.application,
            admission.instance,
            &admission.origin,
        )?;
        let (kind, id) = source.split_once(':')?;
        let scope = match kind {
            "desktop" => RetainedScope::Installed(id.into()),
            "catalog" => RetainedScope::Registered(id.into()),
            _ => return None,
        };
        Self::for_scope(&scope)
    }

    pub(super) fn for_scope(scope: &RetainedScope) -> Option<Self> {
        scope.validate().ok()?;
        match scope {
            RetainedScope::Installed(id) => {
                let selected = program::cached_entry_source(id)?;
                let launchers = installed_launchers();
                if launchers.len() != 3 {
                    return None;
                }
                Some(Self::Installed(Box::new(selected), launchers))
            }
            RetainedScope::Registered(id) => catalog_applications()
                .iter()
                .find(|entry| {
                    &entry.id == id
                        && super::notification_policy::notification_source_kind(id)
                            == super::notification_policy::NotificationSourceKind::Registered
                })
                .map(|entry| Self::Registered(Box::new(repository_program_spec(entry)))),
        }
    }

    pub(super) fn spec(&self, id: &str) -> Option<&ApplicationSpec> {
        match self {
            Self::Installed(_, specs) => specs.iter().find(|spec| spec.id == id),
            Self::Registered(spec) => (spec.id == id).then_some(spec.as_ref()),
        }
    }

    pub(super) fn current_scope(&self, scope: &RetainedScope) -> bool {
        Self::for_scope(scope).as_ref() == Some(self)
    }

    fn current(&self, admission: &Admission) -> bool {
        Self::selected(admission).as_ref() == Some(self)
    }

    fn label(&self) -> String {
        match self {
            Self::Installed(selected, _) => selected.application().name.clone(),
            Self::Registered(spec) => catalog_applications()
                .iter()
                .find(|entry| entry.id == spec.id)
                .map(|entry| entry.title.clone())
                .unwrap_or_default(),
        }
    }
}

pub(super) enum PreparedSource {
    Installed(Box<super::portal_notification_sources::PreparedInstalledSource>),
    Registered(Box<super::portal_notification_registered::PreparedRegisteredSource>),
}
impl PreparedSource {
    pub(super) fn current(&self) -> &CurrentSource {
        match self {
            Self::Installed(source) => source.current_source(),
            Self::Registered(source) => source.current_source(),
        }
    }

    pub(super) fn receipt_current(
        &self,
        state: &DesktopState,
        expected: Option<ExecutableRequestId>,
        now: u64,
    ) -> bool {
        match self {
            Self::Installed(_) => expected.is_none(),
            Self::Registered(source) => {
                let receipt = source.receipt();
                expected == Some(receipt.request)
                    && receipt.expires_monotonic_micros > now
                    && state
                        .prepared_executables
                        .iter()
                        .any(|current| current == receipt)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceRequest {
    Ingress(u64),
    Click(u64),
}

struct SourceJob {
    request: SourceRequest,
    snapshot: SourceSnapshot,
    receipt: Option<PreparedExecutable>,
}
struct SourceAnswer {
    request: SourceRequest,
    prepared: Option<PreparedSource>,
}

fn read_source(job: SourceJob) -> SourceAnswer {
    let prepare = || -> Result<PreparedSource> {
        match job.snapshot {
            SourceSnapshot::Installed(selected, specs) => {
                super::portal_notification_sources::prepare_installed_source(*selected, specs)
                    .map(|source| PreparedSource::Installed(Box::new(source)))
            }
            SourceSnapshot::Registered(spec) => {
                let receipt = job
                    .receipt
                    .ok_or_else(|| anyhow::anyhow!("missing source receipt"))?;
                let request = receipt.request;
                let reference = receipt.reference.clone();
                super::portal_notification_registered::prepare_registered_source(
                    *spec,
                    receipt,
                    request,
                    &reference,
                    super::autostart::monotonic_micros().map_err(anyhow::Error::msg)?,
                )
                .map(|source| PreparedSource::Registered(Box::new(source)))
            }
        }
    };
    SourceAnswer {
        request: job.request,
        prepared: prepare().ok(),
    }
}

struct Pending {
    request: u64,
    admission: Admission,
    operation: Operation,
    snapshot: SourceSnapshot,
    lease: Option<ExecutableRequestId>,
    deadline: u64,
}

struct ClickSource {
    request: u64,
    scope: RetainedScope,
    snapshot: SourceSnapshot,
    lease: Option<ExecutableRequestId>,
    deadline: u64,
}

#[derive(Default)]
struct Runtime {
    pending: VecDeque<Pending>,
    clicks: VecDeque<ClickSource>,
    reader: Option<super::desktop_reader::DesktopReader<SourceJob, SourceAnswer>>,
    reading: Option<SourceRequest>,
    archive_instance: Option<String>,
}

thread_local! {
    static RUNTIME: RefCell<Runtime> = RefCell::new(Runtime::default());
    // Exact live observations survive request serialization in this generation
    // only. A new generation starts empty until broker restoration callbacks.
    static LIVE_WATCHES: RefCell<BTreeMap<u64, NotificationWatch>> = const { RefCell::new(BTreeMap::new()) };
}

fn answer(request: u64, result: Outcome) -> DesktopAction {
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: Reply::new(result)
            .encode()
            .expect("fixed notification reply"),
    }
}

fn peer(admission: &Admission) -> ProcessReference {
    ProcessReference {
        pid: admission.origin.peer.pid,
        start_ticks: admission.origin.peer.start_ticks,
    }
}

fn route(operation: &Operation) -> Option<&RouteIdentity> {
    match operation {
        Operation::Add { route, .. } | Operation::Remove { route, .. } => Some(route),
        Operation::Watch { .. } => None,
    }
}

/// This endpoint is selected only for the strict native service discriminator.
/// Each ingress call is independently authenticated before source work.
pub(super) fn handle(
    state: &mut DesktopState,
    request: u64,
    admission: Admission,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = wire::Request::decode(body, usize::from(descriptor)) else {
        return answer(request, Outcome::Denied);
    };
    if let Operation::Watch { service_instance } = call.operation {
        return watch(state, request, &admission, service_instance);
    }
    // Reject missing native facts before asking the broker for a lease or doing
    // IO. The worker's eventual answer is independently re-admitted below.
    let Some(identity) = route(&call.operation) else {
        return answer(request, Outcome::Denied);
    };
    if request == 0
        || !admission.relay
        || admission.source != DesktopServiceRequestSource::Application
        || !admission.origin.is_bounded()
        || admission.image.as_ref().is_none_or(|image| {
            image.subject != identity.caller
                || image.launch_recipe.is_none()
                || image.validate().is_err()
        })
        || admission.origin.delegated.as_ref().is_none_or(|caller| {
            caller.pid != identity.caller.pid || caller.start_ticks != identity.caller.start_ticks
        })
    {
        return answer(request, Outcome::Denied);
    }
    let Some(snapshot) = SourceSnapshot::selected(&admission) else {
        return answer(request, Outcome::Denied);
    };
    let Ok(now) = super::autostart::monotonic_micros() else {
        return answer(request, Outcome::Failed);
    };
    let Some(deadline) = now.checked_add(INGRESS_MICROS) else {
        return answer(request, Outcome::Failed);
    };
    let lease =
        matches!(snapshot, SourceSnapshot::Registered(_)).then(ExecutableRequestId::allocate);
    let prepare = if let (SourceSnapshot::Registered(spec), Some(lease)) = (&snapshot, lease) {
        Some(DesktopAction::PrepareExecutable {
            request: lease,
            application_id: spec.id.clone(),
            expires_monotonic_micros: deadline,
        })
    } else {
        None
    };
    if lease.is_some() && generation_state(state).portal_notification_leases.len() >= MAX_PENDING {
        return answer(request, Outcome::Failed);
    }
    let admitted = RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        if runtime.pending.len() + runtime.clicks.len() >= MAX_PENDING
            || runtime
                .pending
                .iter()
                .any(|pending| pending.request == request)
        {
            return false;
        }
        runtime.pending.push_back(Pending {
            request,
            admission,
            operation: call.operation,
            snapshot,
            lease,
            deadline,
        });
        true
    });
    if !admitted {
        return answer(request, Outcome::Failed);
    }
    if let Some(lease) = lease {
        update_generation_state(state, |generation| {
            generation.portal_notification_leases.push(lease)
        });
    }
    request_wake(state, MIN_DESKTOP_WAKE_MICROS);
    prepare.unwrap_or(DesktopAction::None)
}

fn watch(
    state: &mut DesktopState,
    request: u64,
    admission: &Admission,
    service_instance: String,
) -> DesktopAction {
    let helper = peer(admission);
    let DesktopApplicationInstance::Launch { serial } = admission.instance else {
        return answer(request, Outcome::Denied);
    };
    let generation = generation_state(state);
    let permitted = request != 0
        && serial != 0
        && helper.pid != 0
        && helper.start_ticks != 0
        && admission.source == DesktopServiceRequestSource::Application
        && admission.origin.is_bounded()
        && admission.origin.delegated.is_none()
        && generation.portal_notification_watches.len() < MAX_WATCHES
        && generation
            .portal_notifications
            .records()
            .iter()
            .any(|record| {
                record.route().is_some_and(|route| {
                    route.helper == helper
                        && route.service_instance == service_instance
                        && route.bus_instance == format!("{serial:032x}")
                })
            })
        && !generation.portal_notification_watches.iter().any(|watch| {
            watch.request == request
                || (watch.helper == helper && watch.service_instance == service_instance)
        });
    if !permitted {
        return answer(request, Outcome::Denied);
    }
    let watch = NotificationWatch {
        request,
        application: admission.application.clone(),
        instance: admission.instance,
        helper,
        service_instance: service_instance.clone(),
    };
    update_generation_state(state, |generation| {
        generation.portal_notification_watches.push(watch.clone())
    });
    LIVE_WATCHES.with(|watches| watches.borrow_mut().insert(request, watch));
    ready(request, service_instance)
}

fn ready(request: u64, service_instance: String) -> DesktopAction {
    DesktopAction::EstablishDesktopServiceSubscription {
        request,
        body: WatchFrame::Ready { service_instance }
            .encode()
            .expect("validated notification watch"),
    }
}

pub(super) fn subscription_restored(state: &mut DesktopState, request: u64) -> DesktopAction {
    let found = generation_state(state)
        .portal_notification_watches
        .iter()
        .find(|watch| watch.request == request)
        .cloned();
    let Some(watch) = found else {
        return DesktopAction::None;
    };
    // This event is broker-authenticated for the exact retained subscription;
    // no source or action approval is derived from the serialized record.
    LIVE_WATCHES.with(|watches| watches.borrow_mut().insert(request, watch.clone()));
    ready(request, watch.service_instance)
}

pub(super) fn request_closed(state: &mut DesktopState, request: u64) {
    LIVE_WATCHES.with(|watches| watches.borrow_mut().remove(&request));
    RUNTIME.with(|runtime| {
        runtime
            .borrow_mut()
            .pending
            .retain(|pending| pending.request != request)
    });
    if !generation_state(state)
        .portal_notification_watches
        .iter()
        .any(|watch| watch.request == request)
    {
        return;
    }
    update_generation_state(state, |generation| {
        let removed = generation
            .portal_notification_watches
            .iter()
            .filter(|watch| watch.request == request)
            .cloned()
            .collect::<Vec<_>>();
        generation
            .portal_notification_watches
            .retain(|watch| watch.request != request);
        for watch in removed {
            generation
                .portal_notifications
                .helper_disconnected(&watch.service_instance, watch.helper);
        }
    });
}

pub(super) fn application_exited(state: &mut DesktopState, instance: DesktopApplicationInstance) {
    LIVE_WATCHES.with(|watches| {
        watches
            .borrow_mut()
            .retain(|_, watch| watch.instance != instance)
    });
    RUNTIME.with(|runtime| {
        runtime
            .borrow_mut()
            .pending
            .retain(|pending| pending.admission.instance != instance)
    });
    let DesktopApplicationInstance::Launch { serial } = instance else {
        return;
    };
    let bus = format!("{serial:032x}");
    let generation = generation_state(state);
    if !generation
        .portal_notification_watches
        .iter()
        .any(|watch| watch.instance == instance)
        && !generation
            .portal_notifications
            .records()
            .iter()
            .any(|record| {
                record
                    .route()
                    .is_some_and(|route| route.bus_instance == bus)
            })
    {
        return;
    }
    update_generation_state(state, |generation| {
        generation
            .portal_notification_watches
            .retain(|watch| watch.instance != instance);
        let routes = generation
            .portal_notifications
            .records()
            .iter()
            .filter_map(|record| record.route())
            .filter(|route| route.bus_instance == bus)
            .map(|route| route.service_instance.clone())
            .collect::<BTreeSet<_>>();
        for service in routes {
            generation
                .portal_notifications
                .service_disconnected(&bus, &service);
        }
    });
}

pub(super) fn validate(generation: &GenerationState) -> Result<()> {
    anyhow::ensure!(
        generation.portal_notification_watches.len() <= MAX_WATCHES
            && generation.portal_notification_leases.len() <= MAX_PENDING,
        "notification service exceeds capacity"
    );
    let mut requests = BTreeSet::new();
    let mut helpers = BTreeSet::new();
    for watch in &generation.portal_notification_watches {
        anyhow::ensure!(
            watch.application.len() <= 256,
            "notification watch application exceeds its bound"
        );
        crate::notification_portal::lifetime::RetainedScope::Registered(watch.application.clone())
            .validate()?;
        WatchFrame::Ready {
            service_instance: watch.service_instance.clone(),
        }
        .validate()?;
        anyhow::ensure!(
            watch.request != 0
                && watch.service_instance.bytes().any(|byte| byte != b'0')
                && watch.helper.pid != 0
                && watch.helper.start_ticks != 0
                && matches!(watch.instance, DesktopApplicationInstance::Launch { serial } if serial != 0)
                && notification_source_kind(&watch.application) != NotificationSourceKind::Unknown
                && requests.insert(watch.request)
                && helpers.insert((
                    watch.helper.pid,
                    watch.helper.start_ticks,
                    &watch.service_instance
                )),
            "invalid notification watch"
        );
    }
    let mut leases = BTreeSet::new();
    anyhow::ensure!(
        generation
            .portal_notification_leases
            .iter()
            .all(|lease| leases.insert(*lease)),
        "duplicate notification source receipt"
    );
    Ok(())
}

fn retire_unused_leases(
    state: &mut DesktopState,
    pending: &VecDeque<Pending>,
    clicks: &VecDeque<ClickSource>,
) -> Vec<DesktopAction> {
    let allocated = generation_state(state).portal_notification_leases.clone();
    let mut retired = Vec::new();
    let mut actions = Vec::new();
    for allocated in allocated {
        if pending.iter().any(|call| call.lease == Some(allocated))
            || clicks.iter().any(|call| call.lease == Some(allocated))
            || super::portal_notification_clicks::owns_lease(allocated)
        {
            continue;
        }
        if let Some(receipt) = state
            .prepared_executables
            .iter()
            .find(|receipt| receipt.request == allocated)
        {
            actions.push(DesktopAction::ReleaseExecutable {
                reference: receipt.reference.clone(),
            });
        }
        // The authoritative snapshot contains no remaining allocation when a
        // failed/replaced preparation was never adopted or already expired.
        retired.push(allocated);
    }
    if !retired.is_empty() {
        update_generation_state(state, |generation| {
            generation
                .portal_notification_leases
                .retain(|lease| !retired.contains(lease));
        });
    }
    actions
}

fn apply(
    state: &mut DesktopState,
    pending: Pending,
    prepared: PreparedSource,
    archive_instance: &str,
) -> Outcome {
    if !pending.snapshot.current(&pending.admission) {
        return Outcome::Denied;
    }
    let admission = &pending.admission;
    let Some(route) = route(&pending.operation) else {
        return Outcome::Denied;
    };
    let Some(admitted) = prepared.current().admit(&Ingress {
        source: admission.source,
        application_id: &admission.application,
        application_instance: admission.instance,
        origin: &admission.origin,
        authenticated_relay: admission.relay,
        authenticated_image: admission.image.as_ref(),
        descriptor: false,
        route,
    }) else {
        return Outcome::Denied;
    };
    let persistent = persistent_state(state);
    let output = notification_output(state);
    let generation = generation_state(state);
    let suppressed = generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some();
    let mut result = Outcome::Failed;
    let mut retired = Vec::new();
    update_generation_state(state, |generation| {
        match pending.operation {
            Operation::Add { notification, .. } => {
                if let Ok(delivery) = super::portal_notification_delivery::add(
                    generation,
                    &persistent,
                    admitted,
                    notification,
                    &pending.snapshot.label(),
                    archive_instance,
                    output,
                    suppressed,
                ) {
                    retired = delivery.retired;
                    result = Outcome::Applied;
                }
            }
            Operation::Remove { id, .. } => {
                if super::portal_notification_delivery::remove(generation, &admitted.scope, &id)
                    .is_ok()
                {
                    result = Outcome::Applied;
                }
            }
            Operation::Watch { .. } => {}
        }
        invalidate_notification_authority(generation);
    });
    for key in retired {
        notifications::retire(&key);
    }
    result
}

pub(super) fn prepare_click(
    state: &mut DesktopState,
    request: u64,
    scope: RetainedScope,
    snapshot: SourceSnapshot,
    deadline: u64,
) -> Option<DesktopAction> {
    let now = super::autostart::monotonic_micros().ok()?;
    if deadline <= now || !snapshot.current_scope(&scope) {
        return None;
    }
    let lease =
        matches!(snapshot, SourceSnapshot::Registered(_)).then(ExecutableRequestId::allocate);
    let prepare = if let (SourceSnapshot::Registered(spec), Some(lease)) = (&snapshot, lease) {
        if generation_state(state).portal_notification_leases.len() >= MAX_PENDING {
            return None;
        }
        // The source check remains short. A dispatched launch's separate file
        // custody must also survive worker/X startup until a completion event.
        Some(DesktopAction::PrepareExecutable {
            request: lease,
            application_id: spec.id.clone(),
            expires_monotonic_micros: now
                .checked_add(seeddesk_core::desktop_protocol::MAX_EXECUTABLE_LEASE_MICROS)?,
        })
    } else {
        None
    };
    let admitted = RUNTIME.with(|held| {
        let mut runtime = held.borrow_mut();
        if runtime.pending.len() + runtime.clicks.len() >= MAX_PENDING
            || runtime.clicks.iter().any(|click| click.request == request)
        {
            return false;
        }
        runtime.clicks.push_back(ClickSource {
            request,
            scope,
            snapshot,
            lease,
            deadline,
        });
        true
    });
    if !admitted {
        return None;
    }
    if let Some(lease) = lease {
        update_generation_state(state, |generation| {
            generation.portal_notification_leases.push(lease)
        });
    }
    request_wake(state, MIN_DESKTOP_WAKE_MICROS);
    Some(prepare.unwrap_or(DesktopAction::None))
}

pub(super) fn cancel_click(request: u64) {
    RUNTIME.with(|held| {
        held.borrow_mut()
            .clicks
            .retain(|click| click.request != request)
    });
}

fn watch_live(watch: &NotificationWatch) -> bool {
    LIVE_WATCHES.with(|watches| watches.borrow().get(&watch.request) == Some(watch))
}

pub(super) fn route_live(generation: &GenerationState, route: &LiveRoute) -> bool {
    route.validate().is_ok()
        && generation.portal_notification_watches.iter().any(|watch| {
            watch_live(watch)
                && watch.helper == route.helper
                && watch.service_instance == route.service_instance
                && route.helper_instance == route.service_instance
                && matches!(watch.instance, DesktopApplicationInstance::Launch { serial }
                if route.bus_instance == format!("{serial:032x}"))
        })
}

pub(super) struct ActionDelivery {
    pub(super) application: String,
    pub(super) instance: DesktopApplicationInstance,
    pub(super) helper: ProcessReference,
    pub(super) operation: DesktopAction,
}

pub(super) fn action_delivery(
    generation: &GenerationState,
    route: &LiveRoute,
    id: &str,
    action: &crate::notification_portal::Action,
    dispatch: String,
) -> Option<ActionDelivery> {
    if !route_live(generation, route) {
        return None;
    }
    let watch = generation
        .portal_notification_watches
        .iter()
        .find(|watch| {
            watch_live(watch)
                && watch.helper == route.helper
                && watch.service_instance == route.service_instance
                && matches!(watch.instance, DesktopApplicationInstance::Launch { serial }
                if route.bus_instance == format!("{serial:032x}"))
        })?;
    let body = WatchFrame::Action {
        dispatch,
        route: RouteIdentity {
            service_instance: route.service_instance.clone(),
            sender: route.sender.clone(),
            caller: route.caller,
        },
        id: id.to_owned(),
        action: action.clone(),
    }
    .encode()
    .ok()?;
    Some(ActionDelivery {
        application: watch.application.clone(),
        instance: watch.instance,
        helper: watch.helper,
        operation: DesktopAction::SendDesktopServiceEvent {
            request: watch.request,
            body,
        },
    })
}

fn submit(runtime: &mut Runtime, job: SourceJob) -> bool {
    if runtime.reader.is_none() {
        runtime.reader =
            super::desktop_reader::DesktopReader::start("notification-source", |job: SourceJob| {
                let request = job.request;
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read_source(job)))
                    .unwrap_or(SourceAnswer {
                        request,
                        prepared: None,
                    })
            });
    }
    runtime
        .reader
        .as_ref()
        .is_some_and(|reader| reader.request(job))
}

pub(super) fn poll(state: &mut DesktopState) -> DesktopAction {
    RUNTIME.with(|held| {
        let mut runtime = held.borrow_mut();
        if runtime.pending.is_empty()
            && runtime.clicks.is_empty()
            && runtime.reading.is_none()
            && generation_state(state)
                .portal_notification_leases
                .is_empty()
        {
            return DesktopAction::None;
        }
        let mut actions = Vec::new();
        let now = super::autostart::monotonic_micros().unwrap_or(u64::MAX);
        let mut expired = Vec::new();
        runtime.pending.retain(|pending| {
            if pending.deadline <= now {
                expired.push(pending.request);
                false
            } else {
                true
            }
        });
        actions.extend(
            expired
                .into_iter()
                .map(|request| answer(request, Outcome::Failed)),
        );
        let mut expired_clicks = Vec::new();
        runtime.clicks.retain(|pending| {
            if pending.deadline <= now {
                expired_clicks.push(pending.request);
                false
            } else {
                true
            }
        });
        actions.extend(
            expired_clicks.into_iter().map(|request| {
                super::portal_notification_clicks::source_ready(state, request, None)
            }),
        );
        if let Some(arrived) = runtime.reader.as_ref().and_then(|reader| reader.answer()) {
            if runtime.reading == Some(arrived.request) {
                runtime.reading = None;
                match arrived.request {
                    SourceRequest::Ingress(request) => {
                        if let Some(index) = runtime
                            .pending
                            .iter()
                            .position(|pending| pending.request == request)
                        {
                            let pending = runtime
                                .pending
                                .remove(index)
                                .expect("located pending notification");
                            let instance = runtime
                                .archive_instance
                                .get_or_insert_with(|| uuid::Uuid::new_v4().simple().to_string());
                            let result = match arrived.prepared {
                                Some(prepared)
                                    if prepared.receipt_current(state, pending.lease, now) =>
                                {
                                    apply(state, pending, prepared, instance)
                                }
                                _ => Outcome::Denied,
                            };
                            actions.push(answer(request, result));
                        }
                    }
                    SourceRequest::Click(request) => {
                        if let Some(index) = runtime
                            .clicks
                            .iter()
                            .position(|pending| pending.request == request)
                        {
                            let pending = runtime
                                .clicks
                                .remove(index)
                                .expect("located pending click source");
                            let prepared = arrived.prepared.filter(|prepared| {
                                pending.snapshot.current_scope(&pending.scope)
                                    && prepared.receipt_current(state, pending.lease, now)
                            });
                            actions.push(super::portal_notification_clicks::source_ready(
                                state, request, prepared,
                            ));
                        }
                    }
                }
            }
        }
        actions.extend(retire_unused_leases(
            state,
            &runtime.pending,
            &runtime.clicks,
        ));
        if runtime.reading.is_none() {
            // An explicit gesture gets the next available slot; all work still
            // shares one worker and eight total pending sources.
            let next = runtime
                .clicks
                .front()
                .map(|pending| {
                    (
                        SourceRequest::Click(pending.request),
                        pending.snapshot.clone(),
                        pending.lease,
                    )
                })
                .or_else(|| {
                    runtime.pending.front().map(|pending| {
                        (
                            SourceRequest::Ingress(pending.request),
                            pending.snapshot.clone(),
                            pending.lease,
                        )
                    })
                });
            if let Some((request, snapshot, lease)) = next {
                let receipt = lease
                    .and_then(|request| {
                        state
                            .prepared_executables
                            .iter()
                            .find(|receipt| receipt.request == request)
                    })
                    .cloned();
                if lease.is_none() || receipt.is_some() {
                    if submit(
                        &mut runtime,
                        SourceJob {
                            request,
                            snapshot,
                            receipt,
                        },
                    ) {
                        runtime.reading = Some(request);
                    } else {
                        match request {
                            SourceRequest::Ingress(request) => {
                                runtime.pending.pop_front();
                                actions.push(answer(request, Outcome::Failed));
                            }
                            SourceRequest::Click(request) => {
                                runtime.clicks.pop_front();
                                actions.push(super::portal_notification_clicks::source_ready(
                                    state, request, None,
                                ));
                            }
                        }
                    }
                }
            }
        }
        if !runtime.pending.is_empty() || !runtime.clicks.is_empty() {
            request_wake(state, 50_000);
        }
        desktop_actions(actions)
    })
}

pub(super) struct Lifetime;
impl Drop for Lifetime {
    fn drop(&mut self) {
        // Disconnect the existing reader. Its one bounded in-flight read can
        // finish, but a dead generation cannot receive or commit its answer.
        RUNTIME.with(|runtime| *runtime.borrow_mut() = Runtime::default());
        LIVE_WATCHES.with(|watches| watches.borrow_mut().clear());
        super::portal_notification_clicks::reset();
    }
}

#[cfg(test)]
#[path = "portal_notification_service_tests.rs"]
mod tests;
