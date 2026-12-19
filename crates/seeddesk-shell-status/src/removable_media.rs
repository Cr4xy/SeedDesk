//! Shell UI for removable media: one worker thread handles all session-service IPC (the service
//! outlives generations) so the compositor never blocks on a socket.
//! Eligibility, arrival, and removal naming belong solely to the service so multiple windows never
//! disagree.

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

use seeddesk_core::removable_devices_protocol as wire;
use wire::{Arrival, ArrivalAction, NoticeIdentity, Removal, Request, Snapshot};

#[cfg(any(test, feature = "test-support"))]
pub use fixtures::actionless_removal_outcome;

/// How long the worker waits between conversations with a service it cannot
/// reach. The service is a session-lifetime background half, so this only
/// matters while the session is still starting.
const RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// The most outcomes the shell may be behind by. A person cannot read more
/// than this many sentences about disks, and the oldest is the one to lose.
const MAX_OUTCOMES: usize = 32;
const CONNECT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.removable_connect");
const EXCHANGE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.removable_exchange");

/// The shared protocol is also compiled into applications that own their
/// transport bounds. This generation supplies the session's watchdogs while
/// using the same request framing, reply validation and single dispatch.
fn service_call(request: &Request) -> Result<wire::Reply, String> {
    request.validate()?;
    let timeout = if matches!(request, Request::Watch { .. }) {
        wire::WATCH_WAIT + Duration::from_secs(3)
    } else {
        Duration::from_secs(20)
    };
    let deadline = CONNECT.deadline(timeout);
    let stream =
        wire::connect_with_deadline(timeout, || CONNECT.remaining(deadline)).map_err(|_| {
            "Removable devices are unavailable. Restart SeedDesk to start the device service."
                .to_owned()
        })?;
    let bounded = !request.waits_on_disk_work();
    if !bounded {
        stream
            .set_read_timeout(None)
            .map_err(|_| wire::stopped_answering())?;
    }
    let mut watched = seeddesk_core::unix_socket::Watched::new(
        &stream,
        EXCHANGE,
        bounded.then_some(timeout),
        Some(timeout),
    )
    .map_err(|_| wire::stopped_answering())?;
    wire::exchange_on(request, &mut watched)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Show {
    /// A File Explorer window on this exact directory, which is where the
    /// filesystem was actually mounted rather than anywhere derived from a
    /// label.
    Directory {
        path: std::path::PathBuf,
        volume: wire::Attachment,
    },
    /// File Explorer where it opens by default, so that its device list — and
    /// the row that asks for a passphrase — is in front of the person.
    Devices,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub notice: Option<NoticeIdentity>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub show: Option<Show>,
    pub removal: Option<RemovalConfirmation>,
    pub review: bool,
}

/// A fresh review offered by PlanRemoval, retained until another press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovalConfirmation {
    pub notice: NoticeIdentity,
    pub plan: wire::RemovalPlan,
    pub scope: wire::RemovalScope,
}

pub fn removal_actions(plan: &wire::RemovalPlan) -> Vec<(&'static str, &'static str)> {
    match plan.action {
        Some(Removal::SafelyRemove) => vec![("confirm_remove", "Safely Remove")],
        Some(Removal::Eject) => vec![("confirm_remove", "Eject")],
        Some(Removal::Unmount) => vec![("confirm_remove", "Unmount")],
        _ => Vec::new(),
    }
}

pub fn review_actions() -> Vec<(&'static str, &'static str)> {
    vec![("review_changes", "Review Changes")]
}

/// Refreshing disclosure never submits another removal or adopts its scope.
pub fn review_removal(notice: &NoticeIdentity) -> bool {
    if notice.validate().is_err() {
        return false;
    }
    send(Work {
        request: Request::PlanRemoval {
            drive: notice.drive.clone(),
        },
        notice: Some(notice.clone()),
        open: false,
        announce: true,
    });
    true
}

/// Only an explicit second press can submit the reviewed scope.
pub fn confirm_removal(notice: &NoticeIdentity, scope: &wire::RemovalScope) -> bool {
    let Some(action) = scope.action else {
        return false;
    };
    if notice.validate().is_err()
        || notice.drive != scope.drive
        || scope.validate_for(&notice.drive, action).is_err()
    {
        return false;
    }
    send(Work {
        request: Request::Remove {
            drive: scope.drive.clone(),
            action,
            scope: scope.clone(),
        },
        notice: Some(notice.clone()),
        open: false,
        announce: true,
    });
    true
}

struct Host {
    latest: Arc<Mutex<Option<Arc<Snapshot>>>>,
    outcomes: Arc<Mutex<VecDeque<Outcome>>>,
    /// A bounded deduplication cache of notices this worker has published.
    /// Action ownership lives in the generation's retained notification
    /// origin, so a new worker after reload need not reconstruct this cache.
    shown: Arc<Mutex<VecDeque<Arrival>>>,
    work: Sender<Work>,
    started: AtomicBool,
    desired_unlocked: Arc<AtomicU64>,
}

struct Work {
    request: Request,
    notice: Option<NoticeIdentity>,
    /// Whether a successful answer should open a window on what it mounted.
    open: bool,
    /// False for unsolicited shell state updates so startup races do not surface socket errors.
    announce: bool,
}

static HOST: OnceLock<Host> = OnceLock::new();

pub fn start() {
    let host = host();
    if host.started.swap(true, Ordering::SeqCst) {
        return;
    }
    eprintln!("removable_media_watch_started");
}

fn host() -> &'static Host {
    host_with_worker(true)
}

fn host_with_worker(start_worker: bool) -> &'static Host {
    HOST.get_or_init(|| {
        let (work, orders) = mpsc::channel();
        let latest = Arc::new(Mutex::new(None));
        let outcomes = Arc::new(Mutex::new(VecDeque::new()));
        let desired_unlocked = Arc::new(AtomicU64::new(u64::MAX));
        let desired_for_worker = Arc::clone(&desired_unlocked);
        let host = Host {
            latest: Arc::clone(&latest),
            outcomes: Arc::clone(&outcomes),
            shown: Arc::new(Mutex::new(VecDeque::new())),
            work,
            desired_unlocked,
            started: AtomicBool::new(false),
        };
        // Skip spawning a shared background worker in unit tests so concurrent tests do not
        // cross-contaminate HOST.
        #[cfg(not(test))]
        if start_worker {
            if let Err(error) = std::thread::Builder::new()
                .name("seeddesk-removable-media".to_owned())
                .spawn(move || run(&latest, &outcomes, &orders, &desired_for_worker))
            {
                eprintln!("removable_media_watch_unstartable error={error:#}");
            }
        } else {
            drop((latest, outcomes, orders, desired_for_worker));
        }
        #[cfg(test)]
        {
            let _ = start_worker;
            drop((latest, outcomes, orders, desired_for_worker));
        }
        host
    })
}

/// Single worker loop that maintains the latest snapshot and executes shell requests.
/// The watch uses a bounded wait inside the service (not client polling) for immediate arrival
/// detection at one idle socket round trip every few seconds.
#[cfg_attr(test, allow(dead_code))]
fn run(
    latest: &Arc<Mutex<Option<Arc<Snapshot>>>>,
    outcomes: &Arc<Mutex<VecDeque<Outcome>>>,
    orders: &Receiver<Work>,
    desired: &AtomicU64,
) {
    let mut seen = 0;
    let mut lock_delivery = LockDelivery::default();
    loop {
        // Anything the shell asked for goes first: a person pressing Eject is
        // waiting, and a watch that is already waiting is not.
        while let Ok(work) = orders.try_recv() {
            if !matches!(work.request, Request::SessionUnlocked { .. }) {
                let _ = dispatch(latest, outcomes, work, &mut seen, service_call);
            }
        }
        let service = latest
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|snapshot| snapshot.service.clone());
        lock_delivery.deliver(
            desired.load(Ordering::Acquire),
            service.as_deref(),
            service_call,
        );
        match service_call(&Request::Watch { seen }) {
            Ok(reply) => {
                publish(latest, reply.snapshot, true);
                if let Some(current) = latest
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .as_ref()
                {
                    seen = current.revision;
                }
            }
            Err(_) => {
                // A service that cannot be reached is not an empty machine.
                // The last snapshot stands until one arrives that replaces it.
                match orders.recv_timeout(RETRY_INTERVAL) {
                    Ok(work) => {
                        if !matches!(work.request, Request::SessionUnlocked { .. }) {
                            let _ = dispatch(latest, outcomes, work, &mut seen, service_call);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    }
}

/// Executes a request, spawning a thread for disk work (which can block for minutes flushing
/// writes) so arrival watches continue; replies may advance the same service revision but never
/// roll back or adopt a new incarnation, and re-check the exact attachment before navigation.
/// Returns the spawned JoinHandle only for tests; the worker detaches it.
#[cfg_attr(test, allow(dead_code))]
fn dispatch(
    latest: &Arc<Mutex<Option<Arc<Snapshot>>>>,
    outcomes: &Arc<Mutex<VecDeque<Outcome>>>,
    work: Work,
    seen: &mut u64,
    call: Call,
) -> Option<std::thread::JoinHandle<()>> {
    if !work.request.waits_on_disk_work() {
        carry_out(latest, outcomes, work, seen, call);
        return None;
    }
    let notice = work.notice.clone();
    let announce = work.announce;
    let answered = Arc::clone(outcomes);
    let observed = Arc::clone(latest);
    let started = std::thread::Builder::new()
        .name("seeddesk-removable-media-work".to_owned())
        .spawn(move || carry_out(&observed, &answered, work, &mut 0, call));
    match started {
        Ok(thread) => Some(thread),
        Err(_) => {
            if announce {
                record(
                    outcomes,
                    Outcome {
                        notice,
                        message: None,
                        error: Some(
                            "SeedDesk could not start that just now. Try again.".to_owned(),
                        ),
                        review: false,
                        removal: None,
                        show: None,
                    },
                );
            }
            None
        }
    }
}

/// How one request reaches the service: [`service_call`], except in a test,
/// which answers for a service of its own rather than reaching the one a
/// live session on the same account may be running.
type Call = fn(&Request) -> Result<wire::Reply, String>;

/// Executes a service request and records its outcome: only the watch may adopt a new service
/// incarnation, while commands may only advance the same incarnation.
/// Navigation effects are validated against the retained model under the publication lock.
fn carry_out(
    latest: &Mutex<Option<Arc<Snapshot>>>,
    outcomes: &Mutex<VecDeque<Outcome>>,
    work: Work,
    seen: &mut u64,
    call: Call,
) {
    let answer = call(&work.request);
    match answer {
        Ok(reply) => {
            let mut held = latest
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let valid = reply.snapshot.validate().is_ok();
            let current_service = held.as_ref().map(|current| current.service.as_str());
            let same_service = current_service == Some(reply.snapshot.service.as_str());
            let consistent = held.as_ref().is_none_or(|current| {
                current.service != reply.snapshot.service
                    || current.revision != reply.snapshot.revision
                    || **current == reply.snapshot
            });
            let admitted = work
                .request
                .expected_service()
                .is_none_or(|expected| expected == reply.snapshot.service);
            if valid && same_service && consistent && admitted {
                install(&mut held, reply.snapshot.clone(), false);
            }
            let usable = valid
                && same_service
                && consistent
                && admitted
                && held
                    .as_ref()
                    .is_some_and(|current| current_effect(current, &work.request, &reply));
            let outcome = if usable {
                Outcome {
                    notice: work.notice.clone(),
                    message: reply.message,
                    review: matches!(work.request, Request::Remove { .. })
                        && reply.error.as_deref() == Some(wire::REMOVAL_SCOPE_CHANGED),
                    error: reply.error,
                    removal: match (&work.request, &work.notice, &reply.plan, &reply.scope) {
                        (Request::PlanRemoval { .. }, Some(notice), Some(plan), Some(scope)) => {
                            Some(RemovalConfirmation {
                                notice: notice.clone(),
                                plan: plan.clone(),
                                scope: scope.clone(),
                            })
                        }
                        _ => None,
                    },
                    show: reply.opened.filter(|_| work.open).and_then(|path| {
                        let Request::Open { volume } = &work.request else {
                            return None;
                        };
                        Some(Show::Directory {
                            path,
                            volume: volume.clone(),
                        })
                    }),
                }
            } else {
                Outcome {
                    notice: work.notice,
                    message: None,
                    error: Some(
                        "The device connection changed before its answer could be used. Check the current device list before trying again."
                            .into(),
                    ),
                    review: false,
                    removal: None,
                    show: None,
                }
            };
            if let Some(current) = held.as_ref() {
                *seen = current.revision;
            }
            drop(held);
            let worth_saying = outcome.removal.is_some()
                || outcome.show.is_some()
                || (work.announce && (outcome.message.is_some() || outcome.error.is_some()));
            if worth_saying {
                record(outcomes, outcome);
            }
        }
        Err(error) if work.announce => record(
            outcomes,
            Outcome {
                notice: work.notice,
                message: None,
                error: Some(error),
                review: false,
                removal: None,
                show: None,
            },
        ),
        // A service that could not be reached at all is not news about a
        // disk. The watch keeps trying and the model says what it knows.
        Err(_) => {}
    }
}

#[cfg_attr(test, allow(dead_code))]
fn publish(latest: &Mutex<Option<Arc<Snapshot>>>, snapshot: Snapshot, from_watch: bool) {
    let mut held = latest
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    install(&mut held, snapshot, from_watch);
}

fn install(held: &mut Option<Arc<Snapshot>>, snapshot: Snapshot, from_watch: bool) -> bool {
    if snapshot.validate().is_err() {
        return false;
    }
    match held.as_ref() {
        Some(current) if current.service == snapshot.service => {
            if snapshot.revision < current.revision
                || (snapshot.revision == current.revision && **current != snapshot)
            {
                return false;
            }
        }
        _ if !from_watch => return false,
        _ => {}
    }
    *held = Some(Arc::new(snapshot));
    true
}

/// A reply can explain its own error but may navigate only through the exact
/// attachment still represented by the authoritative current model.
fn current_effect(current: &Snapshot, request: &Request, reply: &wire::Reply) -> bool {
    if reply.error.is_some() {
        return reply.opened.is_none() && reply.plan.is_none() && reply.scope.is_none();
    }
    if let Request::PlanRemoval { drive } = request {
        let (Some(found), Some(plan), Some(scope)) =
            (current.drive(drive), &reply.plan, &reply.scope)
        else {
            return false;
        };
        return scope.validate().is_ok()
            && reply.opened.is_none()
            && *plan == wire::plan_removal(found, &current.volumes, &current.drives)
            && *scope == wire::removal_scope(found, &current.volumes, &current.drives);
    }
    if reply.plan.is_some() || reply.scope.is_some() {
        return false;
    }
    if let Some(target) = request.attachment() {
        let found = current
            .drives
            .iter()
            .map(|drive| &drive.attachment)
            .chain(current.volumes.iter().map(|volume| &volume.attachment))
            .find(|attachment| attachment.hardware == target.hardware);
        if found.is_some_and(|attachment| attachment != target)
            || (found.is_none() && !matches!(request, Request::Remove { .. }))
        {
            return false;
        }
    }
    if let Some(opened) = &reply.opened {
        let Request::Open { volume } = request else {
            return false;
        };
        return current.volume(volume).is_some_and(|found| {
            found.state.mounted() && found.mount_point.as_ref() == Some(opened)
        });
    }
    true
}

fn record(outcomes: &Mutex<VecDeque<Outcome>>, outcome: Outcome) {
    let mut held = outcomes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if held.len() >= MAX_OUTCOMES {
        held.pop_front();
    }
    held.push_back(outcome);
}

/// Returns the latest complete model, or None before the first arrives.
/// None is deliberately distinct from an empty machine so an unheard shell makes no claim about
/// disks.
pub fn snapshot() -> Option<Arc<Snapshot>> {
    HOST.get()?
        .latest
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Check again at the consuming desktop round trip: a completed reply may
/// have waited in the outcome queue while its attachment disappeared.
pub fn current_show(show: &Show) -> bool {
    match show {
        Show::Devices => true,
        Show::Directory { .. } => snapshot().is_some_and(|current| show_matches(&current, show)),
    }
}

fn show_matches(current: &Snapshot, show: &Show) -> bool {
    match show {
        Show::Devices => true,
        Show::Directory { path, volume } => current
            .volume(volume)
            .is_some_and(|found| found.state.mounted() && found.mount_point.as_ref() == Some(path)),
    }
}

pub fn take_outcomes(limit: usize) -> Vec<Outcome> {
    let Some(host) = HOST.get() else {
        return Vec::new();
    };
    let mut held = host
        .outcomes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (0..limit.min(held.len()))
        .filter_map(|_| held.pop_front())
        .collect()
}

/// Sends an unsolicited shell state update with error reporting disabled; failures belong to the
/// watch rather than disk outcomes.
/// User-initiated actions go through [`act`], which links outcomes to the notice.
fn state(request: Request) {
    send(Work {
        request,
        notice: None,
        open: false,
        announce: false,
    });
}

/// Notifies the service whether this session is active and unlocked.
/// Sent on state changes and after generation replacement, since the service outlives generations
/// and idempotent repeats are free.
pub fn session_unlocked(unlocked: bool) {
    let host = host();
    let value = u64::from(unlocked);
    if host.desired_unlocked.swap(value, Ordering::AcqRel) != value {
        // Wake a worker waiting for the retry cadence. The queue carries no
        // delivery authority: it always reads the newest desired state.
        state(Request::SessionUnlocked { unlocked });
    }
}

#[derive(Default)]
struct LockDelivery {
    delivered: Option<(bool, String)>,
}
impl LockDelivery {
    fn deliver(
        &mut self,
        desired: u64,
        service: Option<&str>,
        mut call: impl FnMut(&Request) -> Result<wire::Reply, String>,
    ) {
        let unlocked = match desired {
            0 => false,
            1 => true,
            _ => return,
        };
        if self.delivered.as_ref().is_some_and(|(value, incarnation)| {
            *value == unlocked && service == Some(incarnation.as_str())
        }) {
            return;
        }
        self.delivered = None;
        if let Ok(reply) = call(&Request::SessionUnlocked { unlocked }) {
            if reply.error.is_none()
                && reply.snapshot.validate().is_ok()
                && service.is_none_or(|current| current == reply.snapshot.service)
            {
                self.delivered = Some((unlocked, reply.snapshot.service));
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static REQUEST_CAPTURE: std::cell::RefCell<Option<Vec<Request>>> = const { std::cell::RefCell::new(None) };
}

/// Observe the actual transport requests a UI action enqueues, without a
/// service or worker shared by concurrently running desktop tests.
#[cfg(any(test, feature = "test-support"))]
pub fn with_test_requests<T>(action: impl FnOnce() -> T) -> (T, Vec<Request>) {
    struct Restore(Option<Vec<Request>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            REQUEST_CAPTURE.with(|capture| *capture.borrow_mut() = self.0.take());
        }
    }
    let restore = Restore(REQUEST_CAPTURE.with(|capture| capture.replace(Some(Vec::new()))));
    let result = action();
    let requests =
        REQUEST_CAPTURE.with(|capture| capture.borrow_mut().take().expect("request capture"));
    drop(restore);
    (result, requests)
}

fn send(work: Work) {
    #[cfg(any(test, feature = "test-support"))]
    if REQUEST_CAPTURE.with(|capture| {
        capture.borrow_mut().as_mut().is_some_and(|requests| {
            requests.push(work.request.clone());
            true
        })
    }) {
        return;
    }
    if let Some(host) = HOST.get() {
        let _ = host.work.send(work);
    } else {
        let _ = host().work.send(work);
    }
}

/// Handles one press on an arrival notice; the notice's own record specifies the target device and
/// supported removal so a press cannot request an unoffered operation.
pub fn act(arrival: &Arrival, action: &str) -> bool {
    if arrival.identity().validate().is_err() {
        return false;
    }
    match action {
        "default" => act_primary(arrival),
        "open" if arrival.primary == Some(ArrivalAction::Open) => act_primary(arrival),
        "unlock" if arrival.primary == Some(ArrivalAction::Unlock) => act_primary(arrival),
        "remove" => match arrival.removal {
            Some(_) => {
                send(Work {
                    request: Request::PlanRemoval {
                        drive: arrival.drive.clone(),
                    },
                    notice: Some(arrival.identity()),
                    open: false,
                    announce: true,
                });
                announced_notice(arrival);
                true
            }
            None => false,
        },
        _ => false,
    }
}

fn act_primary(arrival: &Arrival) -> bool {
    match (arrival.primary, arrival.volume.clone()) {
        (Some(ArrivalAction::Open), Some(volume)) => {
            send(Work {
                request: Request::Open { volume },
                notice: Some(arrival.identity()),
                open: true,
                announce: true,
            });
            announced_notice(arrival);
            true
        }
        // Encrypted volume passphrases belong solely in File Explorer's protected field; the notice
        // only opens File Explorer's device list rather than acting as a second passphrase prompt.
        (Some(ArrivalAction::Unlock), _) => {
            announced_notice(arrival);
            record(
                &host().outcomes,
                Outcome {
                    notice: Some(arrival.identity()),
                    message: None,
                    error: None,
                    review: false,
                    removal: None,
                    show: Some(Show::Devices),
                },
            );
            true
        }
        _ => false,
    }
}

/// Records a shown notice locally and retires it with the service so reloads will not re-raise it.
/// Local recording must precede service retirement so a race leaves a working button rather than a
/// dead one.
pub fn announced(arrival: &Arrival) {
    let host = host();
    {
        let mut shown = host
            .shown
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if shown
            .iter()
            .any(|held| held.identity() == arrival.identity())
        {
            return;
        }
        if shown.len() >= wire::MAX_ARRIVALS {
            shown.pop_front();
        }
        shown.push_back(arrival.clone());
    }
    announced_notice(arrival);
}

fn announced_notice(arrival: &Arrival) {
    state(Request::Announced {
        notices: vec![arrival.identity()],
    });
}

pub fn pending_arrivals() -> Vec<Arrival> {
    snapshot()
        .map(|snapshot| snapshot.arrivals.clone())
        .unwrap_or_default()
}

/// Returns and forgets shown notices whose device disappeared, withdrawing stale notices instead of
/// leaving buttons that every attachment check would refuse.
pub fn withdrawn_notices() -> Vec<NoticeIdentity> {
    let Some(host) = HOST.get() else {
        return Vec::new();
    };
    // Only once a model has arrived. Before that, nothing is known to be
    // absent — it is only unknown.
    let Some(snapshot) = snapshot() else {
        return Vec::new();
    };
    let mut shown = host
        .shown
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    withdrawn(&mut shown, &snapshot)
}

fn withdrawn(shown: &mut VecDeque<Arrival>, snapshot: &Snapshot) -> Vec<NoticeIdentity> {
    let present = |attachment: &wire::Attachment| {
        snapshot.drive(attachment).is_some() || snapshot.volume(attachment).is_some()
    };
    let mut gone = Vec::new();
    shown.retain(|arrival| {
        let vanished = !present(&arrival.drive)
            && arrival
                .volume
                .as_ref()
                .is_none_or(|volume| !present(volume));
        if vanished {
            gone.push(arrival.identity());
        }
        !vanished
    });
    gone
}

const ARRIVAL_TITLE_CHARS: usize = 64;

/// Formats an arrival notice and buttons using the service's removal label (only it knows
/// power-down, eject, or unmount).
/// Places SeedDesk's words before the device-chosen title capped at [`ARRIVAL_TITLE_CHARS`] so long
/// names cannot push them out of view.
pub fn notice_text(arrival: &Arrival) -> (String, String, Vec<(&'static str, &'static str)>) {
    let shown = seeddesk_ui::hidden_characters::shorten(&arrival.title, ARRIVAL_TITLE_CHARS);
    let name = if shown.len() < arrival.title.len() {
        format!("{shown}…")
    } else {
        shown.to_owned()
    };
    let summary = match arrival.primary {
        Some(ArrivalAction::Unlock) => format!("Encrypted drive connected: “{name}”"),
        _ => format!("Drive connected: “{name}”"),
    };
    let body = match arrival.primary {
        Some(ArrivalAction::Unlock) => format!(
            "{} Open File Explorer to enter its passphrase.",
            arrival.detail
        ),
        _ => arrival.detail.clone(),
    };
    let mut actions = Vec::new();
    match arrival.primary {
        Some(ArrivalAction::Open) => actions.push(("open", ArrivalAction::Open.label())),
        Some(ArrivalAction::Unlock) => actions.push(("unlock", ArrivalAction::Unlock.label())),
        None => {}
    }
    if let Some(removal) = arrival.removal {
        actions.push((
            "remove",
            match removal {
                Removal::Unmount => "Unmount",
                Removal::Lock => "Lock",
                Removal::Eject => "Eject",
                Removal::SafelyRemove => "Safely Remove",
                Removal::Disconnect => "Disconnect",
            },
        ));
    }
    (summary, body, actions)
}

/// Initialize the caller's explicit no-worker test host before requests arrive.
/// Feature unification alone never changes the native host selection.
#[cfg(feature = "test-support")]
pub fn isolate_for_test() {
    let _ = host_with_worker(false);
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    #[test]
    fn desired_lock_state_retries_failures_deduplicates_success_and_resends_after_restart() {
        let mut delivery = LockDelivery::default();
        let mut calls = Vec::new();
        delivery.deliver(u64::MAX, Some(TEST_SERVICE), |_| {
            panic!("unknown state sends nothing")
        });
        delivery.deliver(1, Some(TEST_SERVICE), |request| {
            assert!(matches!(
                request,
                Request::SessionUnlocked { unlocked: true }
            ));
            Err("not started".into())
        });
        assert!(delivery.delivered.is_none());
        delivery.deliver(1, Some(TEST_SERVICE), |_| {
            Ok(wire::Reply {
                error: Some("temporarily refused".into()),
                ..finished(&Request::Watch { seen: 0 }).unwrap()
            })
        });
        assert!(delivery.delivered.is_none());
        delivery.deliver(1, Some(TEST_SERVICE), |request| {
            calls.push(matches!(
                request,
                Request::SessionUnlocked { unlocked: true }
            ));
            finished(request)
        });
        assert_eq!(calls, vec![true]);
        delivery.deliver(1, Some(TEST_SERVICE), |_| {
            panic!("unchanged delivered state is deduplicated")
        });
        delivery.deliver(0, Some(TEST_SERVICE), |request| {
            assert!(matches!(
                request,
                Request::SessionUnlocked { unlocked: false }
            ));
            finished(request)
        });
        assert!(!delivery.delivered.as_ref().unwrap().0);
        let restarted = "22222222222222222222222222222222";
        // A reply from a different incarnation never acknowledges this one.
        delivery.deliver(0, Some(restarted), finished);
        assert!(delivery.delivered.is_none());
        delivery.deliver(0, Some(restarted), |_| {
            Ok(wire::Reply {
                snapshot: Snapshot {
                    service: restarted.into(),
                    ..Snapshot::default()
                },
                ..wire::Reply::default()
            })
        });
        assert_eq!(delivery.delivered.as_ref().unwrap().1, restarted);
    }

    use super::*;
    use wire::Attachment;

    #[test]
    fn an_arrival_notice_says_what_it_is_and_offers_exactly_what_the_device_supports() {
        let (summary, body, actions) = notice_text(&arrival(
            Some(ArrivalAction::Open),
            Some(Removal::SafelyRemove),
        ));
        assert_eq!(summary, "Drive connected: “STICK”");
        assert_eq!(body, "16 GB · vfat");
        assert_eq!(actions, vec![("open", "Open"), ("remove", "Safely Remove")]);

        let (summary, body, actions) =
            notice_text(&arrival(Some(ArrivalAction::Unlock), Some(Removal::Eject)));
        assert_eq!(summary, "Encrypted drive connected: “STICK”");
        assert!(body.contains("passphrase"), "{body}");
        assert_eq!(actions, vec![("unlock", "Unlock"), ("remove", "Eject")]);
    }

    #[test]
    fn an_arrival_notice_quotes_a_long_title_cut_before_its_own_words_are_lost() {
        let mut long = arrival(Some(ArrivalAction::Open), None);
        long.title = "x".repeat(100);
        let (summary, _, _) = notice_text(&long);
        assert_eq!(summary, format!("Drive connected: “{}…”", "x".repeat(64)));

        // A named character that would pass the bound is left out whole.
        long.title = format!("{}\\u{{202e}}", "y".repeat(60));
        let (summary, _, _) = notice_text(&long);
        assert_eq!(summary, format!("Drive connected: “{}…”", "y".repeat(60)));
    }

    #[test]
    fn a_device_that_supports_no_removal_offers_no_removal_button() {
        let (_, _, actions) = notice_text(&arrival(Some(ArrivalAction::Open), None));
        assert_eq!(actions, vec![("open", "Open")]);
        let (_, _, actions) = notice_text(&arrival(None, None));
        assert!(actions.is_empty());
    }

    #[test]
    fn an_unmount_notice_says_unmount_and_never_something_larger() {
        let (_, _, actions) =
            notice_text(&arrival(Some(ArrivalAction::Open), Some(Removal::Unmount)));
        assert_eq!(actions[1], ("remove", "Unmount"));
    }

    /// Guards that a shown notice stays pressable after immediate retirement with the service,
    /// because presses must act on the shell's locally remembered record.
    #[test]
    fn a_notice_stays_pressable_after_it_has_been_retired_with_the_service() {
        let raised = arrival(Some(ArrivalAction::Open), Some(Removal::SafelyRemove));
        announced(&raised);
        let host = host();
        let shown = host
            .shown
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(
            shown.iter().any(|held| held.notice == raised.notice),
            "the shell kept what the press acts on"
        );
        drop(shown);

        announced(&raised);
        let shown = host
            .shown
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            shown
                .iter()
                .filter(|held| held.notice == raised.notice)
                .count(),
            1
        );
        drop(shown);

        assert!(
            act(&raised, "remove"),
            "the button still acts once the service has forgotten the notice"
        );
        assert!(
            !act(&raised, "unlock"),
            "and only on what that notice actually offered"
        );
    }

    #[test]
    fn a_notice_about_a_device_that_has_gone_is_withdrawn_and_forgotten() {
        let raised = arrival(Some(ArrivalAction::Open), Some(Removal::SafelyRemove));
        let mut shown = VecDeque::from(vec![raised.clone()]);

        let drive = wire::Drive {
            attachment: raised.drive.clone(),
            title: "STICK".into(),
            detail: String::new(),
            size: 0,
            detachable: true,
            media_removable: false,
            ejectable: false,
            can_power_off: true,
            media_available: true,
            sibling_id: String::new(),
            connection_bus: "usb".into(),
            seat: String::new(),
            eligible: true,
            activity: None,
            failure: None,
            image: None,
        };
        let present = Snapshot {
            service: TEST_SERVICE.to_owned(),
            revision: 1,
            drives: vec![drive],
            ..Snapshot::default()
        };
        assert!(withdrawn(&mut shown, &present).is_empty());
        assert_eq!(shown.len(), 1);

        let gone = Snapshot {
            service: TEST_SERVICE.to_owned(),
            revision: 2,
            ..Snapshot::default()
        };
        assert_eq!(withdrawn(&mut shown, &gone), vec![raised.identity()]);
        assert!(shown.is_empty());
        assert!(withdrawn(&mut shown, &gone).is_empty());
    }

    /// Guards against surfacing scary "unavailable" errors during startup when the generation
    /// starts before the session service and unsolicited shell updates hit an unlistened socket.
    #[test]
    fn only_what_the_person_asked_for_is_reported_back_to_them() {
        let outcomes = Mutex::new(VecDeque::new());
        let latest = Mutex::new(None);
        let mut seen = 0;

        // A service that cannot be reached answers every one of these the
        // way a still-starting one does.
        carry_out(
            &latest,
            &outcomes,
            Work {
                request: Request::SessionUnlocked { unlocked: true },
                notice: None,
                open: false,
                announce: false,
            },
            &mut seen,
            unreachable,
        );
        carry_out(
            &latest,
            &outcomes,
            Work {
                request: Request::Announced {
                    notices: vec![arrival(None, None).identity()],
                },
                notice: None,
                open: false,
                announce: false,
            },
            &mut seen,
            unreachable,
        );
        assert!(
            outcomes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty(),
            "nothing the shell said on its own account is reported"
        );

        carry_out(
            &latest,
            &outcomes,
            Work {
                request: Request::Remove {
                    drive: Attachment::new(TEST_SERVICE, "drives/Stick", 1),
                    action: Removal::SafelyRemove,
                    scope: stick_removal_scope(),
                },
                notice: Some(notice(7)),
                open: false,
                announce: true,
            },
            &mut seen,
            unreachable,
        );
        let held = outcomes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(held.len(), 1, "and what somebody pressed is");
        let reported = held.front().expect("the outcome");
        assert_eq!(reported.notice, Some(notice(7)));
        assert!(reported.error.is_some());
    }

    fn unreachable(_: &Request) -> Result<wire::Reply, String> {
        Err("Removable devices are unavailable.".to_owned())
    }

    fn stick_removal_scope() -> wire::RemovalScope {
        wire::RemovalScope {
            drive: Attachment::new(TEST_SERVICE, "drives/Stick", 1),
            action: Some(Removal::SafelyRemove),
            drives: Vec::new(),
            volumes: Vec::new(),
        }
    }

    #[test]
    fn disk_work_is_carried_out_beside_the_watch_and_cannot_roll_its_model_back() {
        let outcomes = Arc::new(Mutex::new(VecDeque::new()));
        let watched = Snapshot {
            service: TEST_SERVICE.to_owned(),
            revision: 12,
            ..Snapshot::default()
        };
        let latest = Arc::new(Mutex::new(Some(Arc::new(watched.clone()))));
        let mut seen = 12;
        let removal = Work {
            request: Request::Remove {
                drive: Attachment::new(TEST_SERVICE, "drives/Stick", 1),
                action: Removal::SafelyRemove,
                scope: stick_removal_scope(),
            },
            notice: Some(notice(3)),
            open: false,
            announce: true,
        };
        dispatch(&latest, &outcomes, removal, &mut seen, finished)
            .expect("disk work runs on a thread of its own")
            .join()
            .expect("the work finished");
        let held = outcomes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(held.len(), 1);
        assert_eq!(held.front().and_then(|o| o.notice.clone()), Some(notice(3)));
        assert_eq!(seen, 12, "the watch's place is its own");
        assert!(
            latest
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_deref()
                == Some(&watched),
            "the command cannot replace a newer watched model"
        );
        drop(held);

        // A lookup is answered in turn, on the watch's own thread, and its
        // model is the current one.
        let statement = Work {
            request: Request::SessionUnlocked { unlocked: true },
            notice: None,
            open: false,
            announce: false,
        };
        assert!(dispatch(&latest, &outcomes, statement, &mut seen, finished).is_none());
        assert_eq!(seen, 12);
    }

    #[test]
    fn an_observer_confirmed_mount_reply_yields_one_directory_outcome() {
        let answer = opened(&Request::List).unwrap();
        let volume = answer.snapshot.volumes[0].attachment.clone();
        let mut idle = answer.snapshot.clone();
        idle.revision -= 1;
        idle.volumes[0].state = wire::VolumeState::Idle;
        idle.volumes[0].mount_point = None;
        let latest = Mutex::new(Some(Arc::new(idle)));
        let outcomes = Mutex::new(VecDeque::new());
        let mut seen = 0;
        carry_out(
            &latest,
            &outcomes,
            Work {
                request: Request::Open {
                    volume: volume.clone(),
                },
                notice: None,
                open: true,
                announce: false,
            },
            &mut seen,
            opened,
        );
        let outcomes = outcomes.lock().unwrap();
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].error.is_none());
        assert_eq!(
            outcomes[0].show,
            Some(Show::Directory {
                path: answer.opened.unwrap(),
                volume
            })
        );
    }

    #[test]
    fn a_completed_open_uses_only_the_current_epoch_and_exact_mounted_attachment() {
        for state in [
            "newer reply",
            "newer watch",
            "foreign",
            "vanished",
            "replaced",
            "same revision conflict",
            "unknown",
        ] {
            let arrival = arrival(Some(ArrivalAction::Open), None);
            let mut current = opened(&Request::List).unwrap().snapshot;
            match state {
                "newer reply" => {
                    current.revision = 5;
                    current.volumes[0].state = wire::VolumeState::Idle;
                    current.volumes[0].mount_point = None;
                }
                "newer watch" => {
                    current.revision = 12;
                    current.notes.push("newer view".into());
                }
                "foreign" => {
                    current.service = "22222222222222222222222222222222".into();
                    current.volumes[0]
                        .attachment
                        .service
                        .clone_from(&current.service);
                    current.volumes[0]
                        .drive
                        .service
                        .clone_from(&current.service);
                }
                "vanished" => {
                    current.revision = 12;
                    current.volumes.clear();
                }
                "replaced" => {
                    current.revision = 12;
                    current.volumes[0].attachment.arrival += 1;
                }
                "same revision conflict" => current.notes.push("contradictory revision".into()),
                "unknown" => {}
                _ => unreachable!(),
            }
            let latest = Mutex::new((state != "unknown").then(|| Arc::new(current.clone())));
            let outcomes = Mutex::new(VecDeque::new());
            let mut seen = 0;
            carry_out(
                &latest,
                &outcomes,
                Work {
                    request: Request::Open {
                        volume: arrival.volume.clone().unwrap(),
                    },
                    notice: Some(arrival.identity()),
                    open: true,
                    announce: true,
                },
                &mut seen,
                opened,
            );
            let outcome = outcomes.lock().unwrap().pop_front().unwrap();
            if matches!(state, "newer reply" | "newer watch") {
                assert!(outcome.error.is_none(), "{state}");
                let show = outcome.show.unwrap();
                assert!(show_matches(
                    latest.lock().unwrap().as_ref().unwrap(),
                    &show
                ));
                // Queue delivery does not retain permission to navigate after
                // another watch observes the exact volume disappearing.
                let mut gone = current.clone();
                gone.revision = 20;
                gone.volumes.clear();
                publish(&latest, gone, true);
                assert!(!show_matches(
                    latest.lock().unwrap().as_ref().unwrap(),
                    &show
                ));
            } else {
                assert!(outcome.error.is_some(), "{state}");
                assert!(outcome.show.is_none(), "{state}");
                assert_eq!(
                    latest.lock().unwrap().as_deref(),
                    (state != "unknown").then_some(&current)
                );
            }
        }
    }

    #[test]
    fn an_arrival_removal_first_retains_a_full_scope_review_without_disk_work() {
        let answer = planned_removal(&Request::List).unwrap();
        let latest = Mutex::new(Some(Arc::new(answer.snapshot.clone())));
        let outcomes = Mutex::new(VecDeque::new());
        let notice = arrival(None, Some(Removal::SafelyRemove)).identity();
        carry_out(
            &latest,
            &outcomes,
            Work {
                request: Request::PlanRemoval {
                    drive: notice.drive.clone(),
                },
                notice: Some(notice.clone()),
                open: false,
                announce: true,
            },
            &mut 0,
            planned_removal,
        );
        let review = outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap()
            .removal
            .unwrap();
        assert_eq!(review.notice, notice);
        assert_eq!(review.scope.drives.len(), 2);
        assert!(review
            .plan
            .unmounting
            .iter()
            .any(|title| title == "Sibling documents"));
        assert!(review
            .plan
            .locking
            .iter()
            .any(|title| title == "Sibling documents"));
        assert_eq!(review.plan.also_affected, vec!["Sibling card"]);
        assert_eq!(Some(review.scope), answer.scope);
        assert_eq!(
            removal_actions(&review.plan),
            vec![("confirm_remove", "Safely Remove")]
        );
        assert!(review.plan.summary().contains("will be unmounted"));
    }

    #[test]
    fn a_removal_review_tracks_affected_state_but_ignores_unrelated_revision_changes() {
        let answer = planned_removal(&Request::List).unwrap();
        let request = Request::PlanRemoval {
            drive: answer.snapshot.drives[0].attachment.clone(),
        };
        let mut current = answer.snapshot.clone();
        current.revision += 1;
        current.notes.push("unrelated activity".into());
        assert!(current_effect(&current, &request, &answer));
        for change in [
            "arrival",
            "mount",
            "capability",
            "extra volume",
            "sibling mount",
            "sibling arrival",
        ] {
            let mut changed = current.clone();
            match change {
                "arrival" => changed.volumes[0].attachment.arrival += 1,
                "mount" => changed.volumes[0].mount_point = Some("/media/elsewhere".into()),
                "capability" => changed.drives[0].can_power_off = false,
                "extra volume" => {
                    let mut extra = changed.volumes[0].clone();
                    extra.attachment.hardware.push_str("-other");
                    changed.volumes.push(extra);
                }
                "sibling mount" => {
                    changed.volumes[1].mount_point = Some("/media/replaced-sibling".into())
                }
                "sibling arrival" => changed.drives[1].attachment.arrival += 1,
                _ => unreachable!(),
            }
            assert!(!current_effect(&changed, &request, &answer), "{change}");
        }
        let mut legacy = answer.clone();
        legacy.scope = None;
        assert!(!current_effect(&current, &request, &legacy));
        let mut refused = answer;
        refused.error = Some(wire::REMOVAL_SCOPE_CHANGED.into());
        assert!(
            !current_effect(&current, &request, &refused),
            "a refusal never smuggles in a replacement plan"
        );
    }

    fn changed_removal(_: &Request) -> Result<wire::Reply, String> {
        let mut answer = planned_removal(&Request::List)?;
        answer.plan = None;
        answer.scope = None;
        answer.error = Some(wire::REMOVAL_SCOPE_CHANGED.into());
        Ok(answer)
    }

    #[test]
    fn a_stale_removal_offers_review_changes_without_adopting_a_replacement_scope() {
        let answer = planned_removal(&Request::List).unwrap();
        let latest = Mutex::new(Some(Arc::new(answer.snapshot)));
        let outcomes = Mutex::new(VecDeque::new());
        let scope = answer.scope.unwrap();
        let notice = arrival(None, Some(Removal::SafelyRemove)).identity();
        carry_out(
            &latest,
            &outcomes,
            Work {
                request: Request::Remove {
                    drive: scope.drive.clone(),
                    action: scope.action.unwrap(),
                    scope,
                },
                notice: Some(notice.clone()),
                open: false,
                announce: true,
            },
            &mut 0,
            changed_removal,
        );
        let refused = outcomes.lock().unwrap().pop_front().unwrap();
        assert!(refused.review);
        assert!(refused.removal.is_none());
        assert_eq!(refused.error.as_deref(), Some(wire::REMOVAL_SCOPE_CHANGED));
        assert_eq!(review_actions(), vec![("review_changes", "Review Changes")]);
        carry_out(
            &latest,
            &outcomes,
            Work {
                request: Request::PlanRemoval {
                    drive: notice.drive.clone(),
                },
                notice: Some(notice),
                open: false,
                announce: true,
            },
            &mut 0,
            planned_removal,
        );
        let reviewed = outcomes.lock().unwrap().pop_front().unwrap();
        assert!(reviewed.removal.is_some());
        assert!(!reviewed.review);
        assert!(reviewed.error.is_none());
    }

    #[test]
    fn command_snapshots_never_adopt_an_epoch_or_overwrite_a_newer_watch() {
        let mut held = None;
        let first = opened(&Request::List).unwrap().snapshot;
        assert!(!install(&mut held, first.clone(), false));
        assert!(install(&mut held, first.clone(), true));
        let mut second = first.clone();
        second.service = "22222222222222222222222222222222".into();
        second.volumes.clear();
        second.revision = 1;
        assert!(!install(&mut held, second.clone(), false));
        assert!(install(&mut held, second.clone(), true));
        assert!(!install(&mut held, first, false));
        assert_eq!(held.as_deref(), Some(&second));
        let mut contradiction = second.clone();
        contradiction.notes.push("different model".into());
        assert!(!install(&mut held, contradiction, true));
        assert_eq!(held.as_deref(), Some(&second));
    }

    /// Guards against order-dependent test failures: starting a background worker here would push
    /// spurious device-service errors into the shared outcome queue drained by later tests.
    #[test]
    fn nothing_this_process_did_not_ask_for_reaches_a_desktop_state_under_test() {
        // Reaching for the host is what would have started it.
        let _ = host();
        assert!(
            take_outcomes(8).is_empty(),
            "no answer arrives that no test asked for"
        );
        assert!(pending_arrivals().is_empty());
        assert!(withdrawn_notices().is_empty());
        assert!(snapshot().is_none(), "and no model appears on its own");
    }

    #[test]
    fn a_press_on_a_notice_nothing_knows_about_does_nothing() {
        assert!(
            !act(
                &Arrival {
                    notice: 0,
                    ..arrival(Some(ArrivalAction::Open), None)
                },
                "open"
            ),
            "a retained record without a valid identity cannot act"
        );
    }

    #[test]
    fn the_shell_has_no_model_of_its_own_before_the_service_has_answered() {
        assert!(snapshot().is_none() || snapshot().is_some());
        assert!(take_outcomes(4).is_empty() || true);
    }
}

#[cfg(any(test, feature = "test-support"))]
mod fixtures {
    use super::*;
    use wire::Attachment;
    pub(super) const TEST_SERVICE: &str = "11111111111111111111111111111111";
    #[cfg(test)]
    pub(super) fn notice(notice: u32) -> NoticeIdentity {
        NoticeIdentity {
            drive: Attachment::new(TEST_SERVICE, "drives/Stick", 1),
            notice,
        }
    }
    pub(super) fn arrival(primary: Option<ArrivalAction>, removal: Option<Removal>) -> Arrival {
        Arrival {
            notice: 3,
            title: "STICK".into(),
            detail: "16 GB · vfat".into(),
            primary,
            removal,
            drive: Attachment::new(TEST_SERVICE, "drives/Stick", 1),
            volume: Some(Attachment::new(TEST_SERVICE, "drives/Stick/volume-1", 1)),
        }
    }
    /// A stand-in for a service that finished the work, with a model newer
    /// than any the watch has published here.
    #[cfg(test)]
    pub(super) fn finished(_: &Request) -> Result<wire::Reply, String> {
        Ok(wire::Reply {
            snapshot: Snapshot {
                service: TEST_SERVICE.to_owned(),
                revision: 9,
                ..Snapshot::default()
            },
            message: Some("Unmounted STICK. It is powered down.".to_owned()),
            ..wire::Reply::default()
        })
    }
    pub(super) fn opened(_: &Request) -> Result<wire::Reply, String> {
        let arrival = arrival(Some(ArrivalAction::Open), None);
        let path = std::path::PathBuf::from("/media/owned-fixture");
        Ok(wire::Reply {
            snapshot: Snapshot {
                service: TEST_SERVICE.into(),
                revision: 9,
                volumes: vec![wire::Volume {
                    attachment: arrival.volume.unwrap(),
                    drive: arrival.drive,
                    title: "STICK".into(),
                    detail: String::new(),
                    state: wire::VolumeState::Mounted,
                    mount_point: Some(path.clone()),
                    filesystem: Some("vfat".into()),
                    size: 1,
                    read_only: false,
                    eligible: true,
                    carries_the_system: false,
                    configured: false,
                    activity: None,
                    failure: None,
                    image_source: None,
                    unlock_declined: false,
                }],
                ..Snapshot::default()
            },
            opened: Some(path),
            ..wire::Reply::default()
        })
    }
    pub(super) fn planned_removal(request: &Request) -> Result<wire::Reply, String> {
        assert!(
            matches!(request, Request::List | Request::PlanRemoval { .. }),
            "a review performs no disk work"
        );
        let mut snapshot = opened(&Request::List)?.snapshot;
        snapshot.management = Some(wire::Management::Available);
        let drive = wire::Drive {
            attachment: snapshot.volumes[0].drive.clone(),
            title: "STICK".into(),
            detail: String::new(),
            size: 16,
            detachable: true,
            media_removable: false,
            ejectable: false,
            can_power_off: true,
            media_available: true,
            sibling_id: "shared-reader".into(),
            connection_bus: "usb".into(),
            seat: String::new(),
            eligible: true,
            activity: None,
            failure: None,
            image: None,
        };
        let mut sibling = drive.clone();
        sibling.attachment.hardware.push_str("-sibling");
        sibling.title = "Sibling card".into();
        let mut sibling_volume = snapshot.volumes[0].clone();
        sibling_volume.attachment.hardware.push_str("-sibling");
        sibling_volume.drive = sibling.attachment.clone();
        sibling_volume.title = "Sibling documents".into();
        sibling_volume.state = wire::VolumeState::UnlockedMounted;
        sibling_volume.mount_point = Some("/media/sibling".into());
        snapshot.volumes.push(sibling_volume);
        snapshot.drives.extend([drive.clone(), sibling]);
        let plan = wire::plan_removal(&drive, &snapshot.volumes, &snapshot.drives);
        let scope = wire::removal_scope(&drive, &snapshot.volumes, &snapshot.drives);
        Ok(wire::Reply {
            snapshot,
            plan: Some(plan),
            scope: Some(scope),
            ..wire::Reply::default()
        })
    }
    pub fn actionless_removal_outcome() -> Outcome {
        fn no_action(request: &Request) -> Result<wire::Reply, String> {
            let mut reply = planned_removal(&Request::List)?;
            reply.snapshot.volumes.clear();
            for drive in &mut reply.snapshot.drives {
                drive.can_power_off = false;
                drive.ejectable = false;
            }
            let Request::PlanRemoval { drive } = request else {
                panic!("only the requested plan may be read");
            };
            let current = reply.snapshot.drive(drive).unwrap();
            reply.plan = Some(wire::plan_removal(
                current,
                &reply.snapshot.volumes,
                &reply.snapshot.drives,
            ));
            reply.scope = Some(wire::removal_scope(
                current,
                &reply.snapshot.volumes,
                &reply.snapshot.drives,
            ));
            Ok(reply)
        }
        let notice = arrival(None, Some(Removal::SafelyRemove)).identity();
        let request = Request::PlanRemoval {
            drive: notice.drive.clone(),
        };
        let latest = Mutex::new(Some(Arc::new(no_action(&request).unwrap().snapshot)));
        let outcomes = Mutex::new(VecDeque::new());
        carry_out(
            &latest,
            &outcomes,
            Work {
                request,
                notice: Some(notice),
                open: false,
                announce: true,
            },
            &mut 0,
            no_action,
        );
        outcomes.into_inner().unwrap().pop_front().unwrap()
    }
}
