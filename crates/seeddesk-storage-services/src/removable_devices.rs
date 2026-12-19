//! Single session-lifetime udisks2 policy owner; outliving windows and desktop reloads prevents
//! duplicate prompts and false arrivals.
//! Bus thread only folds signals while operations run on dedicated worker threads so
//! polkit/passphrase waits never stall observation.

use anyhow::{bail, Context, Result};
use seeddesk_core::removable_devices_protocol as wire;
use seeddesk_ui_contract::hidden_characters::on_one_line;
#[cfg(test)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use wire::{
    Activity, Arrival, ArrivalAction, Attachment, Image, Management, Preferences, Removal, Reply,
    Request, Snapshot, TransferDevice, Volume, VolumeState,
};

use crate::dbus::{Connection, Message};
use crate::udisks::{self, Arrivals, Model, Objects, IMAGE_IDENTITY_PREFIX};

#[path = "removable_device_holders.rs"]
mod holders;
#[cfg(test)]
#[path = "removable_devices_transfer_tests.rs"]
mod transfer_tests;

const SYSTEM_BUS: &str = "/run/dbus/system_bus_socket";
/// How often the bus thread looks at what other threads asked of it, when
/// it has nothing to wake it for that ([`OBSERVER_WAKE`] could not be made).
const IDLE_POLL: Duration = Duration::from_millis(200);

/// Wakes the bus thread when another thread asks something of it: a mount
/// waiting for confirmation, or an automatic lock with a new deadline. The
/// bus itself, its closing included, wakes it for everything else.
static OBSERVER_WAKE: std::sync::LazyLock<Option<seeddesk_wait::Wake>> =
    std::sync::LazyLock::new(|| seeddesk_wait::Wake::new().ok());

fn wake_observer() {
    if let Some(wake) = OBSERVER_WAKE.as_ref() {
        let _ = wake.wake();
    }
}

/// How long the bus thread may wait for its bus at `now`: until a mount
/// lookup's deadline or the soonest automatic lock, and otherwise for as
/// long as the bus is quiet.
fn observer_wait(service: &Service, lookup: Option<Duration>, now: Instant) -> Option<Duration> {
    // An overdue lock is one waiting for its volume to settle or for room to
    // run: it is looked at again on the idle beat until it runs, never spun on.
    let locks = service
        .auto_locks
        .values()
        .map(|lock| {
            Some(lock.deadline.saturating_duration_since(now))
                .filter(|wait| !wait.is_zero())
                .unwrap_or(IDLE_POLL)
        })
        .min();
    let wait = [lookup, locks].into_iter().flatten().min();
    if OBSERVER_WAKE.is_none() {
        return Some(wait.map_or(IDLE_POLL, |wait| wait.min(IDLE_POLL)));
    }
    wait
}
/// The most operations that may be under way at once. Each waits for polkit
/// and for a person, so this is a bound on prompts rather than on throughput.
const MAX_OPERATIONS: usize = 16;
const MOUNT_LOOKUP_BUDGET: Duration = Duration::from_secs(5);
const MOUNT_LOOKUP: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.removable_mount_lookup");
/// Bound waiting for the observer to confirm that a detached image is gone.
/// Whole-drive disk methods wait for their own definitive completion.
const IMAGE_DETACH_BUDGET: Duration = Duration::from_secs(60);
const IMAGE_DETACH: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.image_detach");
const CLIENT_IO: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.removable_client_io");

struct Service {
    /// The live udisks2 object graph, or nothing while udisks2 is unreachable.
    objects: Option<Objects>,
    arrivals: Arrivals,
    model: Model,
    revision: u64,
    management: Management,
    preferences: Preferences,
    /// Arrival notices no shell has shown yet.
    pending: Vec<Arrival>,
    next_notice: u32,
    /// The identities the model has already been built with. An identity that
    /// is not in here when it appears is an arrival; one that is, is not.
    announced: BTreeSet<String>,
    /// Disk images this session set up, by the file behind them.
    images: BTreeMap<PathBuf, ImageRecord>,
    busy_volumes: BTreeMap<Attachment, BusyVolume>,
    /// Session-owned deadlines survive closing every Explorer window and generation reloads.
    auto_locks: BTreeMap<Attachment, AutoLock>,
    holder_scan: Option<HolderScan>,
    next_holder_query: u64,
    notes: Vec<String>,
    home: PathBuf,
    seat: String,
    /// Whether the model has been built at least once. Until it has, the
    /// devices already plugged in are not arrivals: they were there before
    /// this session was.
    established: bool,
    /// Assumed false (locked) until the shell's first confirmation so startup or missed
    /// announcements never auto-mount devices behind a lock screen.
    unlocked: bool,
    /// The volumes whose automatic mount has already been decided. It is
    /// decided once, when the volume arrives, and never again for the same
    /// attachment; see [`automatic_mounts`].
    decided: BTreeSet<Attachment>,
    mount_tickets: Vec<Arc<MountTicket>>,
    mounting: BTreeMap<Attachment, bool>,
    gvfs: Option<seeddesk_core::gvfs_protocol::Snapshot>,
    gvfs_failure: Option<seeddesk_core::gvfs_protocol::Failure>,
}

/// On u64 overflow, exits(78) under lock so no mutated snapshot reuses an old revision; supervisor
/// restarts with a fresh epoch and in-flight calls fail without replay.
fn advance_revision(service: &mut Service) {
    let Some(next) = service.revision.checked_add(1) else {
        eprintln!("removable_devices_service_revision_exhausted");
        std::process::exit(78);
    };
    service.revision = next;
}

/// Notice numbers are unique within this service creation. Exhaustion has
/// the same controlled replacement boundary as model revision exhaustion.
fn next_notice(service: &mut Service) -> u32 {
    let notice = service.next_notice;
    let Some(next) = notice.checked_add(1) else {
        eprintln!("removable_devices_service_notice_exhausted");
        std::process::exit(78);
    };
    service.next_notice = next;
    notice
}

struct ImageRecord {
    /// What the person selected, distinct from the descriptor-resolved map key.
    selected: Option<PathBuf>,
    /// The file actually handed to LoopSetup, used to refuse replaced sources.
    file_identity: Option<(u64, u64)>,
    identity: Arc<()>,
    /// Retained after disappearance so an already-gone exact loop can be
    /// retired without adopting a later loop at the same path.
    attachment: Option<Attachment>,
    /// The loop device's block object, while udisks2 still publishes it.
    block: Option<String>,
    failure: Option<String>,
    activity: Option<Activity>,
}

struct AutoLock {
    deadline: Instant,
    seen_unlocked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BusyVolume {
    filesystem: String,
    point: PathBuf,
    device: u64,
}

struct HolderScan {
    volume: Attachment,
    query: u64,
    cancellation: Arc<AtomicBool>,
}

type Shared = Arc<(Mutex<Service>, Condvar)>;

static OPERATIONS: AtomicUsize = AtomicUsize::new(0);

struct OperationPermit;

impl OperationPermit {
    fn acquire() -> Option<Self> {
        OPERATIONS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_OPERATIONS).then_some(count + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for OperationPermit {
    fn drop(&mut self) {
        OPERATIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn preferences_path(home: &Path) -> PathBuf {
    home.join(".config/seeddesk/removable-devices.json")
}

fn read_preferences(home: &Path) -> Preferences {
    fs::read(preferences_path(home))
        .ok()
        .and_then(|body| serde_json::from_slice(&body).ok())
        .unwrap_or_default()
}

fn persist_preferences(home: &Path, preferences: Preferences) -> Result<()> {
    let bytes = serde_json::to_vec(&preferences)?;
    crate::write_private_file(&preferences_path(home), &bytes)
}

/// Reads `XDG_SEAT` from logind; empty means unknown and is intentionally not treated as a mismatch
/// so single-seat machines without it do not lose all drives.
fn session_seat() -> String {
    std::env::var("XDG_SEAT").unwrap_or_default()
}

fn new_service(home: PathBuf, preferences: Preferences) -> Service {
    Service {
        objects: None,
        arrivals: Arrivals::new(uuid::Uuid::new_v4().simple().to_string()),
        model: Model::default(),
        revision: 0,
        management: Management::Unavailable {
            reason: "SeedDesk has not reached this machine's disk manager (udisks2) yet.".into(),
        },
        preferences,
        pending: Vec::new(),
        next_notice: 1,
        announced: BTreeSet::new(),
        images: BTreeMap::new(),
        busy_volumes: BTreeMap::new(),
        auto_locks: BTreeMap::new(),
        holder_scan: None,
        next_holder_query: 1,
        notes: Vec::new(),
        home,
        seat: session_seat(),
        established: false,
        unlocked: false,
        decided: BTreeSet::new(),
        mount_tickets: Vec::new(),
        mounting: BTreeMap::new(),
        gvfs: None,
        gvfs_failure: None,
    }
}

pub fn run() -> Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is missing")?);
    let uid = unsafe { libc::getuid() };
    let listener =
        wire::listen().context("another removable device service already owns this session")?;
    let preferences = read_preferences(&home);
    let shared: Shared = Arc::new((Mutex::new(new_service(home, preferences)), Condvar::new()));

    {
        let shared = Arc::clone(&shared);
        thread::Builder::new()
            .name("removable-devices-bus".into())
            .spawn(move || bus_thread(&shared))
            .context("start the removable device observer")?;
    }

    {
        let shared = Arc::clone(&shared);
        thread::Builder::new()
            .name("removable-transfer-observer".into())
            .spawn(move || observe_transfers(&shared))
            .context("start the phone and camera observer")?;
    }

    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let stream = stream?;
        if !peer_is(&stream, uid) {
            continue;
        }
        // Reserve 32 slots above MAX_OPERATIONS so List and decline calls can still finish blocked
        // prompts.
        if active.fetch_add(1, Ordering::AcqRel) >= MAX_OPERATIONS + 32 {
            active.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let shared = Arc::clone(&shared);
        let active = Arc::clone(&active);
        thread::spawn(move || {
            // An unlock waits for polkit and for a person, and the client's
            // own budget is what bounds it. The service never holds the model
            // lock across that wait.
            if let Ok(mut watched) = seeddesk_core::unix_socket::Watched::new(
                &stream,
                CLIENT_IO,
                Some(Duration::from_secs(2)),
                Some(Duration::from_secs(5)),
            ) {
                if let Ok(request) = wire::read_packet::<Request>(&mut watched) {
                    let reply = handle(&shared, request);
                    let _ = wire::write_packet(&mut watched, &reply);
                }
            }
            active.fetch_sub(1, Ordering::AcqRel);
        });
    }
    Ok(())
}

fn peer_is(stream: &std::os::unix::net::UnixStream, uid: u32) -> bool {
    seeddesk_filesystem::socket_peer::peer_uid(stream).is_ok_and(|peer| peer == uid)
}

/// On any bus failure, drops the model and re-reads a fresh snapshot on reconnect rather than
/// patching, because a truncated change stream cannot be distinguished from a complete one.
fn bus_thread(shared: &Shared) {
    let mut reported = None;
    loop {
        match serve_bus(shared) {
            Ok(()) => {}
            Err(error) => {
                report_retry(&error, &mut reported);
                let reason = udisks::explain(&error);
                let mut service = shared.0.lock().expect("the device model lock");
                service.objects = None;
                service.model = Model::default();
                service.management = Management::Unavailable { reason };
                service.busy_volumes.clear();
                service.auto_locks.clear();
                if let Some(scan) = &service.holder_scan {
                    scan.cancellation.store(true, Ordering::Release);
                }
                // Reset `established` on disconnect so already-plugged devices are re-baselined by
                // the first post-reconnect snapshot instead of announcing every device at once.
                service.established = false;
                advance_revision(&mut service);
                drop(service);
                shared.1.notify_all();
            }
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt udisks2 or the system bus coming back announces it to no one outside;
        // it is asked again after the reconnect interval
        let _ = seeddesk_wait::pause(
            &seeddesk_core::clock::Timer::named(wire::RECONNECT_TIMER)
                .until(seeddesk_core::clock::behaviour() + wire::RECONNECT_INTERVAL),
        );
    }
}

/// Rate-limits retry logs to prevent journal floods on hosts without udisks2; logs only the failure
/// class without device, path, or label details.
const RETRY_REPORT_INTERVAL: Duration = Duration::from_secs(30);

fn report_retry(error: &anyhow::Error, reported: &mut Option<std::time::Instant>) {
    let now = seeddesk_core::clock::behaviour();
    if reported.is_none_or(|last| now.duration_since(last) >= RETRY_REPORT_INTERVAL) {
        eprintln!("removable_devices_observer_retry error={error:#}");
        *reported = Some(now);
    }
}

fn serve_bus(shared: &Shared) -> Result<()> {
    let _tickets = ObserverTicketGuard(shared);
    let mut connection = Connection::open(Path::new(SYSTEM_BUS), unsafe { libc::getuid() })
        .context("reach this machine's system message bus")?;
    udisks::subscribe(&mut connection)?;
    // Start bus-activated udisks2 before querying its owner so we do not wait for another client.
    udisks::start(&mut connection)?;
    let owner = udisks::owner(&mut connection)?;
    let objects = udisks::managed_objects(&mut connection)?;
    let drives = objects
        .values()
        .filter(|interfaces| interfaces.contains_key(udisks::DRIVE_INTERFACE))
        .count();
    eprintln!(
        "removable_devices_observer_ready drives={drives} objects={}",
        objects.len()
    );
    refresh(shared, objects);
    let mut observer = MountObserver::default();
    loop {
        if let Err(error) = observer.turn(shared, &mut connection, &owner) {
            fail_mount_tickets(shared, &udisks::explain(&error));
            return Err(error);
        }
        start_auto_locks(shared);
        let wait = observer_wait(
            &shared.0.lock().expect("the device model lock"),
            observer
                .lookup
                .as_ref()
                .map(|lookup| MOUNT_LOOKUP.remaining(lookup.deadline)),
            seeddesk_core::clock::behaviour(),
        );
        match OBSERVER_WAKE.as_ref() {
            Some(wake) => {
                connection.wait_with_wake(wait, wake.as_fd());
                let _ = wake.clear();
            }
            None => connection.wait(wait),
        }
    }
}

enum MountTarget {
    Volume(Attachment),
    Image {
        source: PathBuf,
        block: String,
        identity: Arc<()>,
        filesystem: String,
    },
}
struct MountTicket {
    service: String,
    target: MountTarget,
    path: PathBuf,
    state: Mutex<MountTicketState>,
}
#[derive(Default)]
struct MountTicketState {
    result: Option<std::result::Result<(), String>>,
    unmounted: bool,
}
struct MountLookup {
    serial: u32,
    deadline: Instant,
    tickets: Vec<Arc<MountTicket>>,
}
#[derive(Default)]
struct MountObserver {
    lookup: Option<MountLookup>,
}

trait ObserverTransport {
    fn receive(&mut self) -> Result<Vec<Message>>;
    fn send(&mut self, message: Message) -> Result<u32>;
    fn flush(&mut self) -> Result<()>;
    fn closed(&self) -> bool;
}
impl ObserverTransport for Connection {
    fn receive(&mut self) -> Result<Vec<Message>> {
        Connection::receive(self)
    }
    fn send(&mut self, message: Message) -> Result<u32> {
        Connection::send(self, message)
    }
    fn flush(&mut self) -> Result<()> {
        Connection::flush(self)
    }
    fn closed(&self) -> bool {
        self.is_closed()
    }
}

struct ObserverTicketGuard<'a>(&'a Shared);
impl Drop for ObserverTicketGuard<'_> {
    fn drop(&mut self) {
        fail_mount_tickets(
            self.0,
            "The disk manager observation ended before the mount could be confirmed.",
        );
    }
}

fn fail_mount_tickets(shared: &Shared, reason: &str) {
    let mut service = shared.0.lock().expect("the device model lock");
    for ticket in service.mount_tickets.drain(..) {
        ticket.state.lock().unwrap().result = Some(Err(reason.to_owned()));
    }
    drop(service);
    shared.1.notify_all();
}

impl MountObserver {
    fn turn(
        &mut self,
        shared: &Shared,
        transport: &mut impl ObserverTransport,
        owner: &str,
    ) -> Result<()> {
        let mut covered = Vec::new();
        if self
            .lookup
            .as_ref()
            .is_some_and(|lookup| MOUNT_LOOKUP.expired(lookup.deadline))
        {
            let lookup = self.lookup.take().unwrap();
            covered.push((
                lookup.tickets,
                Some("The disk manager did not confirm the mount within five seconds.".to_owned()),
            ));
        }
        for message in transport.receive()? {
            // Only the owned UDisks peer fences preceding publications; ReadState is an unordered
            // fault-only probe.
            #[cfg(any(test, feature = "fault-injection"))]
            if message.kind == crate::dbus::MessageKind::MethodCall
                && (message.is("org.seeddesk.Test.RemovableObserver", "ReadState")
                    || (message.sender.as_deref() == Some(owner)
                        && message.is("org.seeddesk.Test.RemovableObserver", "Fence")))
            {
                let service = shared.0.lock().expect("the device model lock");
                transport.send(crate::dbus::Message::reply_to(
                    &message,
                    vec![
                        crate::dbus::Value::Str(service.arrivals.service().to_owned()),
                        crate::dbus::Value::Uint64(service.revision),
                        crate::dbus::Value::Uint64(OPERATIONS.load(Ordering::Acquire) as u64),
                        crate::dbus::Value::Bool(service.unlocked),
                    ],
                ))?;
                continue;
            }
            if let Some(new_owner) = udisks::owner_changed(&message) {
                if new_owner != owner {
                    bail!("This machine's disk manager (udisks2) restarted.");
                }
                continue;
            }
            if self
                .lookup
                .as_ref()
                .is_some_and(|lookup| message.reply_serial == Some(lookup.serial))
            {
                let lookup = self.lookup.take().unwrap();
                let failure = match udisks::decode_managed_objects(&message) {
                    Ok(objects) => {
                        refresh(shared, objects);
                        None
                    }
                    Err(error) => Some(udisks::explain(&error)),
                };
                covered.push((lookup.tickets, failure));
                continue;
            }
            let mut service = shared.0.lock().expect("the device model lock");
            let Some(objects) = service.objects.as_mut() else {
                continue;
            };
            if udisks::apply(objects, &message) {
                let objects = objects.clone();
                drop(service);
                refresh(shared, objects);
            }
        }
        // Settle mount tickets only after all ordered signals and lookup replies in this turn enter
        // the graph.
        for (tickets, failure) in covered {
            settle_mount_tickets(shared, Some((&tickets, failure.as_deref())));
        }
        settle_mount_tickets(shared, None);
        if transport.closed() {
            bail!("The connection to this machine's disk manager ended.");
        }
        if self.lookup.is_none() {
            let tickets = shared.0.lock().unwrap().mount_tickets.clone();
            if !tickets.is_empty() {
                match transport.send(udisks::managed_objects_request()) {
                    Ok(serial) => {
                        self.lookup = Some(MountLookup {
                            serial,
                            deadline: MOUNT_LOOKUP.deadline(MOUNT_LOOKUP_BUDGET),
                            tickets,
                        })
                    }
                    Err(error) => {
                        let reason = udisks::explain(&error);
                        settle_mount_tickets(shared, Some((&tickets, Some(&reason))));
                    }
                }
            }
        }
        transport.flush()
    }
}

fn settle_mount_tickets(shared: &Shared, covered: Option<(&[Arc<MountTicket>], Option<&str>)>) {
    let mut service = shared.0.lock().expect("the device model lock");
    for ticket in &service.mount_tickets {
        let mut state = ticket.state.lock().unwrap();
        let included = covered
            .is_some_and(|(tickets, _)| tickets.iter().any(|other| Arc::ptr_eq(ticket, other)));
        let resolved = ticket_volume(&service, ticket, &service.model);
        let volume = resolved.as_ref().ok().and_then(|volume| *volume);
        let failure = if included && covered.unwrap().1.is_some() {
            covered.unwrap().1.map(str::to_owned)
        } else if ticket.service != service.arrivals.service() || !service.management.available() {
            Some(stale_device())
        } else if let Err(reason) = resolved {
            Some(reason)
        } else if state.unmounted {
            Some("The device was unmounted before its successful mount could be confirmed. Open it again if you still need it.".into())
        } else {
            None
        };
        if let Some(reason) = failure {
            state.result = Some(Err(reason));
        } else if volume.is_some_and(|volume| {
            volume.state.mounted() && volume.mount_point.as_ref() == Some(&ticket.path)
        }) {
            state.result = Some(Ok(()));
        } else if included {
            state.result = Some(Err("The disk manager no longer reports this device mounted at the returned path. No directory was opened.".into()));
        }
    }
    service
        .mount_tickets
        .retain(|ticket| ticket.state.lock().unwrap().result.is_none());
    drop(service);
    shared.1.notify_all();
}

fn fence_mount(shared: &Shared, attachment: &Attachment, path: &Path) -> Result<()> {
    let ticket = Arc::new(MountTicket {
        service: attachment.service.clone(),
        target: MountTarget::Volume(attachment.clone()),
        path: path.to_owned(),
        state: Mutex::new(MountTicketState::default()),
    });
    fence_mount_ticket(shared, ticket)
}

fn ticket_volume<'a>(
    service: &Service,
    ticket: &MountTicket,
    model: &'a Model,
) -> std::result::Result<Option<&'a Volume>, String> {
    match &ticket.target {
        MountTarget::Volume(attachment) => {
            if !service.arrivals.current(attachment) {
                return Err(stale_device());
            }
            model
                .volumes
                .iter()
                .find(|volume| &volume.attachment == attachment)
                .map(Some)
                .ok_or_else(stale_device)
        }
        MountTarget::Image {
            source,
            block,
            identity,
            filesystem,
        } => {
            let record = service
                .images
                .get(source)
                .filter(|record| {
                    Arc::ptr_eq(&record.identity, identity) && record.block.as_ref() == Some(block)
                })
                .ok_or_else(stale_device)?;
            let Some(address) = model.loops.get(source) else {
                return Ok(None);
            };
            if address.block != *block
                || record
                    .attachment
                    .as_ref()
                    .is_some_and(|attachment| attachment != &address.drive)
            {
                return Err(stale_device());
            }
            Ok(model.volumes.iter().find(|volume| {
                volume.drive == address.drive
                    && volume.image_source.as_ref() == Some(source)
                    && model
                        .addresses
                        .get(&volume.attachment)
                        .is_some_and(|address| address.filesystem.as_ref() == Some(filesystem))
            }))
        }
    }
}

fn fence_image_mount(
    shared: &Shared,
    service: &str,
    source: &Path,
    block: &str,
    identity: &Arc<()>,
    filesystem: &str,
    path: &Path,
) -> Result<()> {
    fence_mount_ticket(
        shared,
        Arc::new(MountTicket {
            service: service.to_owned(),
            target: MountTarget::Image {
                source: source.to_owned(),
                block: block.to_owned(),
                identity: Arc::clone(identity),
                filesystem: filesystem.to_owned(),
            },
            path: path.to_owned(),
            state: Mutex::new(MountTicketState::default()),
        }),
    )
}

fn fence_mount_ticket(shared: &Shared, ticket: Arc<MountTicket>) -> Result<()> {
    let mut service = shared.0.lock().expect("the device model lock");
    if !service.management.available() || service.arrivals.service() != ticket.service {
        bail!("{}", stale_device());
    }
    let volume = ticket_volume(&service, &ticket, &service.model).map_err(anyhow::Error::msg)?;
    if let MountTarget::Volume(attachment) = &ticket.target {
        if service
            .mounting
            .get(attachment)
            .is_some_and(|witness| *witness)
        {
            bail!("The device was unmounted before its successful mount could be confirmed. Open it again if you still need it.");
        }
    }
    if volume.is_some_and(|volume| {
        volume.state.mounted() && volume.mount_point.as_ref() == Some(&ticket.path)
    }) {
        return Ok(());
    }
    if service.mount_tickets.len() >= MAX_OPERATIONS {
        bail!("Several mounted devices are already waiting for confirmation. Try again when those operations finish.");
    }
    service.mount_tickets.push(Arc::clone(&ticket));
    shared.1.notify_all();
    wake_observer();
    loop {
        if let Some(result) = ticket.state.lock().unwrap().result.clone() {
            return result.map_err(anyhow::Error::msg);
        }
        service = shared.1.wait(service).expect("the device model lock");
    }
}

fn refresh(shared: &Shared, objects: Objects) {
    let mut service = shared.0.lock().expect("the device model lock");
    let seat = service.seat.clone();
    let previous = std::mem::take(&mut service.model);
    let model = udisks::build(&objects, &seat, &mut service.arrivals, &previous);
    for (attachment, witness) in &mut service.mounting {
        let was_mounted = previous
            .volumes
            .iter()
            .any(|volume| &volume.attachment == attachment && volume.state.mounted());
        let remains_mounted = model
            .volumes
            .iter()
            .any(|volume| &volume.attachment == attachment && volume.state.mounted());
        if was_mounted && !remains_mounted {
            *witness = true;
        }
    }
    for ticket in &service.mount_tickets {
        let was_mounted = ticket_volume(&service, ticket, &previous)
            .ok()
            .flatten()
            .is_some_and(|volume| {
                volume.state.mounted() && volume.mount_point.as_ref() == Some(&ticket.path)
            });
        let remains_mounted = ticket_volume(&service, ticket, &model)
            .ok()
            .flatten()
            .is_some_and(|volume| {
                volume.state.mounted() && volume.mount_point.as_ref() == Some(&ticket.path)
            });
        if was_mounted && !remains_mounted {
            ticket.state.lock().unwrap().unmounted = true;
        }
    }
    let present: BTreeSet<String> = model
        .volumes
        .iter()
        .map(|volume| volume.attachment.hardware.clone())
        .chain(
            model
                .drives
                .iter()
                .map(|drive| drive.attachment.hardware.clone()),
        )
        .collect();
    let established = service.established;
    let mut fresh = Vec::new();
    for volume in &model.volumes {
        if !volume.eligible || service.announced.contains(&volume.attachment.hardware) {
            continue;
        }
        // Suppress notices for pre-existing devices (`!established`) and while locked
        // (`!unlocked`), since an arrival notice over a lock screen reveals device presence to
        // bystanders.
        if established && service.unlocked {
            if let Some(arrival) = arrival_notice(&mut service, volume, &model) {
                fresh.push(arrival);
            }
        }
    }
    service.announced = present;
    service.objects = Some(objects);
    service.model = model;
    let Service {
        auto_locks, model, ..
    } = &mut *service;
    auto_locks.retain(|attachment, timer| {
        let Some(volume) = model
            .volumes
            .iter()
            .find(|volume| &volume.attachment == attachment)
        else {
            return false;
        };
        if volume.state == VolumeState::Locked {
            !timer.seen_unlocked
        } else {
            timer.seen_unlocked = true;
            true
        }
    });
    bind_image_records(&mut service);
    let stale_busy = service
        .busy_volumes
        .iter()
        .filter(|(volume, held)| busy_volume(&service, volume).as_ref() != Some(held))
        .map(|(volume, _)| volume.clone())
        .collect::<Vec<_>>();
    for volume in stale_busy {
        service.busy_volumes.remove(&volume);
    }
    if let Some(scan) = &service.holder_scan {
        if !service.busy_volumes.contains_key(&scan.volume) {
            scan.cancellation.store(true, Ordering::Release);
        }
    }
    service.management = Management::Available;
    service.established = true;
    advance_revision(&mut service);
    for arrival in fresh {
        if service.pending.len() >= wire::MAX_ARRIVALS {
            service.pending.remove(0);
        }
        service.pending.push(arrival);
    }
    // Mounting an eligible filesystem is disk work and never happens under
    // the model lock.
    let automatic = automatic_mounts(&mut service);
    drop(service);
    shared.1.notify_all();
    start_mounts(shared, automatic);
}

/// Runs mounts on bounded worker threads outside the model lock and bus thread so udisks2/polkit
/// waits do not block observation.
/// Auto-mounts must never prompt for admin authentication since they are unsolicited and the device
/// may already be pulled.
fn start_mounts(shared: &Shared, volumes: Vec<Attachment>) {
    for volume in volumes {
        let shared = Arc::clone(shared);
        let Some(permit) = OperationPermit::acquire() else {
            continue;
        };
        let _ = thread::Builder::new()
            .name("removable-devices-mount".into())
            .spawn(move || {
                let _permit = permit;
                let _ = mount_volume(&shared, &volume, udisks::Asker::TheSession);
            });
    }
}

/// Decides once per attachment upon unlock (even when preference is off) so user unmounts/removals
/// are not raced and remounted on refresh; replugs get a new attachment.
/// Excludes disk images, which are mounted by their own open request.
fn automatic_mounts(service: &mut Service) -> Vec<Attachment> {
    if !service.unlocked {
        return Vec::new();
    }
    let arrived = service
        .model
        .volumes
        .iter()
        .filter(|volume| volume.eligible && !service.decided.contains(&volume.attachment))
        .map(|volume| {
            let filesystem = service
                .model
                .addresses
                .get(&volume.attachment)
                .is_some_and(|address| address.filesystem.is_some());
            let hint = hint_auto(service, &volume.attachment);
            let mount = service.preferences.automatic_mount
                && volume.image_source.is_none()
                && volume.state == VolumeState::Idle
                && volume.activity.is_none()
                && volume.failure.is_none()
                && filesystem
                && hint;
            eprintln!(
                "removable_automatic_mount_decided arrival={} mount={mount} preference={} image={} state={:?} activity={} failure={} filesystem={filesystem} hint_auto={hint}",
                volume.attachment.arrival,
                service.preferences.automatic_mount,
                volume.image_source.is_some(),
                volume.state,
                volume.activity.is_some(),
                volume.failure.is_some(),
            );
            (volume.attachment.clone(), mount)
        })
        .collect::<Vec<_>>();
    // Only what is still there is remembered: an attachment that has gone is
    // never seen again, because coming back makes a new one.
    let present = service
        .model
        .volumes
        .iter()
        .map(|volume| volume.attachment.clone())
        .collect::<BTreeSet<_>>();
    service
        .decided
        .retain(|attachment| present.contains(attachment));
    let mut chosen = Vec::new();
    for (attachment, mount) in arrived {
        if mount {
            chosen.push(attachment.clone());
        }
        service.decided.insert(attachment);
    }
    chosen
}

fn hint_auto(service: &Service, attachment: &Attachment) -> bool {
    let Some(objects) = service.objects.as_ref() else {
        return false;
    };
    let Some(address) = service.model.addresses.get(attachment) else {
        return false;
    };
    udisks::hint_auto(objects, &address.block)
}

fn arrival_notice(service: &mut Service, volume: &Volume, model: &Model) -> Option<Arrival> {
    let drive = model
        .drives
        .iter()
        .find(|drive| drive.attachment == volume.drive)?;
    // A disk image this session mounted on purpose is not an insertion.
    if drive.image.is_some() {
        return None;
    }
    let primary = match volume.state {
        VolumeState::Locked => Some(ArrivalAction::Unlock),
        _ => Some(ArrivalAction::Open),
    };
    let notice = next_notice(service);
    // Omit the notice's removal action when `also_affected` is non-empty (e.g. multi-slot card
    // readers), because notifications cannot show multi-device power-off scope like File Explorer's
    // confirmation does.
    let plan = wire::plan_removal(drive, &model.volumes, &model.drives);
    let removal = if plan.also_affected.is_empty() {
        plan.action
    } else {
        None
    };
    Some(Arrival {
        notice,
        title: volume.title.clone(),
        detail: volume.detail.clone(),
        primary,
        removal,
        drive: drive.attachment.clone(),
        volume: Some(volume.attachment.clone()),
    })
}

fn snapshot(service: &Service) -> Snapshot {
    Snapshot {
        service: service.arrivals.service().to_owned(),
        revision: service.revision,
        management: Some(service.management.clone()),
        preferences: service.preferences,
        drives: service.model.drives.clone(),
        volumes: service.model.volumes.clone(),
        images: images(service),
        transfer_devices: transfer_devices(service),
        gvfs: service.gvfs.clone(),
        gvfs_failure: service.gvfs_failure.clone(),
        arrivals: service.pending.clone(),
        notes: service.notes.clone(),
    }
}

fn images(service: &Service) -> Vec<Image> {
    service
        .images
        .iter()
        .map(|(path, record)| {
            let live = live_image_attachment(service, path, record);
            Image {
                attachment: live.cloned(),
                path: record.selected.as_deref().unwrap_or(path).to_owned(),
                mount_point: live.and_then(|attachment| {
                    image_volumes(service, path, attachment)
                        .into_iter()
                        .find_map(|volume| volume.mount_point.clone())
                }),
                failure: record.failure.clone(),
                activity: record.activity,
            }
        })
        .collect()
}

fn image_volumes<'a>(
    service: &'a Service,
    path: &Path,
    attachment: &Attachment,
) -> Vec<&'a Volume> {
    let mut volumes = service
        .model
        .volumes
        .iter()
        .filter(|volume| {
            &volume.drive == attachment && volume.image_source.as_deref() == Some(path)
        })
        .collect::<Vec<_>>();
    volumes.sort_by_key(|volume| {
        service
            .model
            .addresses
            .get(&volume.attachment)
            .map_or((0, String::new()), |address| {
                udisks::image_volume_order(service.objects.as_ref(), &address.block)
            })
    });
    volumes
}

fn live_image_attachment<'a>(
    service: &Service,
    path: &Path,
    record: &'a ImageRecord,
) -> Option<&'a Attachment> {
    record.attachment.as_ref().filter(|attachment| {
        service.arrivals.current(attachment)
            && service.model.loops.get(path).is_some_and(|address| {
                &address.drive == *attachment && record.block.as_ref() == Some(&address.block)
            })
    })
}

fn bind_image_records(service: &mut Service) {
    for (path, record) in &mut service.images {
        if record.attachment.is_none() {
            if let Some(address) = service.model.loops.get(path) {
                if record.block.as_ref() == Some(&address.block) {
                    record.attachment = Some(address.drive.clone());
                }
            }
        }
    }
}

/// Phones and cameras.
///
/// Policy comes from the common owner, independent of disk-manager health.
fn transfer_devices(service: &Service) -> Vec<TransferDevice> {
    service.gvfs.as_ref().map_or_else(Vec::new, |snapshot| {
        wire::transfer_rows(
            snapshot,
            service.arrivals.service(),
            service.gvfs_failure.as_ref(),
        )
    })
}

/// Observe the one session owner; a window never starts its own USB backend.
/// Native calls happen without holding the disk model lock. The native owner
/// publishes bounded snapshots; this observer only joins their accepted state.
fn observe_transfers(shared: &Shared) {
    use seeddesk_core::gvfs_protocol as gvfs;
    loop {
        let result = (|| -> Result<(), String> {
            let mut stream = gvfs::subscribe(&gvfs::FRAME_CLOCK)?;
            loop {
                let (reply, descriptor) = gvfs::read_frame::<gvfs::Reply>(&mut stream)?;
                if descriptor.is_some() {
                    return Err("The connection observer received an unexpected descriptor.".into());
                }
                accept_transfers(
                    shared,
                    reply
                        .failure
                        .map_or(Ok(reply.snapshot), |failure| Err(failure.message)),
                );
            }
        })();
        accept_transfers(shared, result.map(|()| unreachable!()));
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt an absent abstract socket announces no service start;
        // only a failed connection retries, never a healthy idle observer.
        let _ = seeddesk_wait::pause(
            &seeddesk_core::clock::Timer::named("desktop.transfer_observer")
                .until(seeddesk_core::clock::behaviour() + Duration::from_secs(1)),
        );
    }
}

fn accept_transfers(
    shared: &Shared,
    result: std::result::Result<seeddesk_core::gvfs_protocol::Snapshot, String>,
) -> bool {
    use seeddesk_core::gvfs_protocol as gvfs;
    let result = result.and_then(|snapshot| {
        wire::validate_transfer_snapshot(&snapshot)?;
        Ok(snapshot)
    });
    let mut service = shared.0.lock().expect("the device model lock");
    let (snapshot, failure) = match result {
        Ok(snapshot) => {
            if service.gvfs.as_ref().is_some_and(|held| {
                held.service == snapshot.service && held.revision > snapshot.revision
            }) {
                return false;
            }
            if service.gvfs.as_ref().is_some_and(|held| {
                held.service == snapshot.service
                    && held.revision == snapshot.revision
                    && held != &snapshot
            }) {
                (service.gvfs.clone(), Some(gvfs::Failure::new(gvfs::FailureKind::Io, "The device service returned conflicting connection details. Its last known devices are unavailable until a current list arrives.")))
            } else {
                (Some(snapshot), None)
            }
        }
        Err(reason) => (
            service.gvfs.clone(),
            Some(gvfs::Failure::new(gvfs::FailureKind::Io, reason)),
        ),
    };
    if service.gvfs == snapshot && service.gvfs_failure == failure {
        return false;
    }
    service.gvfs = snapshot;
    service.gvfs_failure = failure;
    advance_revision(&mut service);
    drop(service);
    shared.1.notify_all();
    true
}

fn reply(service: &Service) -> Reply {
    Reply {
        snapshot: snapshot(service),
        busy_volumes: service
            .busy_volumes
            .iter()
            .filter(|(volume, held)| busy_volume(service, volume).as_ref() == Some(held))
            .map(|(volume, _)| volume.clone())
            .collect(),
        next_holder_query: service.next_holder_query,
        ..Reply::default()
    }
}

/// Notified when a watch is about to wait for the next change, while it
/// still holds the model's lock, so a test can change the model exactly
/// while the watch waits.
#[cfg(test)]
static WATCHING: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

fn error_reply(service: &Service, error: impl Into<String>) -> Reply {
    Reply {
        error: Some(error.into()),
        ..reply(service)
    }
}

fn handle(shared: &Shared, request: Request) -> Reply {
    if let Err(complaint) = request.validate() {
        let service = shared.0.lock().expect("the device model lock");
        return error_reply(&service, complaint);
    }
    if let Some(expected) = request.expected_service() {
        let service = shared.0.lock().expect("the device model lock");
        if expected != service.arrivals.service() {
            return error_reply(&service, stale_device());
        }
    }
    // Reading the model is the only thing that happens under its lock. Every
    // operation below hands the lock back before it waits for a disk.
    match request {
        Request::List => {
            let service = shared.0.lock().expect("the device model lock");
            reply(&service)
        }
        Request::Watch { seen } => {
            let service = shared.0.lock().expect("the device model lock");
            if service.revision != seen {
                return reply(&service);
            }
            #[cfg(test)]
            WATCHING.notify();
            let (service, _) = seeddesk_wait::wait_condvar_until(
                &shared.1,
                service,
                &seeddesk_wait::Once::after(wire::WATCH_WAIT),
                |service| service.revision != seen,
            );
            reply(&service)
        }
        Request::SessionUnlocked { unlocked } => {
            let mut service = shared.0.lock().expect("the device model lock");
            let changed = service.unlocked != unlocked;
            service.unlocked = unlocked;
            if !changed {
                return reply(&service);
            }
            advance_revision(&mut service);
            // Becoming the active session again is when whatever arrived
            // while it was locked is mounted, if the preference asks for it.
            let automatic = automatic_mounts(&mut service);
            drop(service);
            shared.1.notify_all();
            start_mounts(shared, automatic);
            let service = shared.0.lock().expect("the device model lock");
            reply(&service)
        }
        Request::Announced { notices } => {
            let mut service = shared.0.lock().expect("the device model lock");
            let before = service.pending.len();
            service
                .pending
                .retain(|arrival| !notices.contains(&arrival.identity()));
            if service.pending.len() != before {
                advance_revision(&mut service);
                shared.1.notify_all();
            }
            reply(&service)
        }
        Request::SetPreferences { preferences } => {
            let mut service = shared.0.lock().expect("the device model lock");
            let previous = service.preferences;
            service.preferences = preferences;
            let home = service.home.clone();
            let stored = persist_preferences(&home, preferences);
            if let Err(error) = stored {
                service.preferences = previous;
                return error_reply(
                    &service,
                    format!(
                        "This preference could not be saved, so it was left as it was: {error:#}"
                    ),
                );
            }
            if preferences != previous {
                advance_revision(&mut service);
                shared.1.notify_all();
            }
            let automatic = automatic_mounts(&mut service);
            drop(service);
            start_mounts(shared, automatic);
            let service = shared.0.lock().expect("the device model lock");
            reply(&service)
        }
        Request::DeclineUnlock { volume } => {
            let mut service = shared.0.lock().expect("the device model lock");
            if let Some(found) = service
                .model
                .volumes
                .iter_mut()
                .find(|found| found.attachment == volume)
            {
                found.unlock_declined = true;
            }
            advance_revision(&mut service);
            shared.1.notify_all();
            reply(&service)
        }
        Request::PlanRemoval { drive } => {
            let service = shared.0.lock().expect("the device model lock");
            let plan = service
                .model
                .drives
                .iter()
                .find(|found| found.attachment == drive)
                .map(|found| {
                    (
                        wire::plan_removal(found, &service.model.volumes, &service.model.drives),
                        wire::removal_scope(found, &service.model.volumes, &service.model.drives),
                    )
                });
            match plan {
                Some((plan, scope)) => Reply {
                    plan: Some(plan),
                    scope: Some(scope),
                    ..reply(&service)
                },
                None => error_reply(&service, stale_device()),
            }
        }
        Request::InspectHolders { volume, query } => inspect_holders(shared, &volume, query),
        Request::CancelHolderInspection { volume, query } => {
            let service = shared.0.lock().unwrap();
            if let Some(scan) = &service.holder_scan {
                if scan.volume == volume && scan.query == query {
                    scan.cancellation.store(true, Ordering::Release);
                }
            }
            reply(&service)
        }
        operation => run_operation(shared, operation),
    }
}

/// A busy refusal authorizes inspecting this exact observed filesystem only.
fn busy_volume(service: &Service, attachment: &Attachment) -> Option<BusyVolume> {
    if !service.management.available() {
        return None;
    }
    let volume = service
        .model
        .volumes
        .iter()
        .find(|volume| &volume.attachment == attachment)?;
    if !service.arrivals.current(attachment)
        || !volume.state.mounted()
        || volume.carries_the_system
        || (!volume.eligible
            && !volume.image_source.as_ref().is_some_and(|path| {
                service.images.get(path).is_some_and(|record| {
                    live_image_attachment(service, path, record) == Some(&volume.drive)
                })
            }))
    {
        return None;
    }
    let filesystem = service
        .model
        .addresses
        .get(attachment)?
        .filesystem
        .clone()?;
    let device = u64::try_from(
        service
            .objects
            .as_ref()?
            .get(&filesystem)?
            .get(udisks::BLOCK_INTERFACE)?
            .get("DeviceNumber")?
            .as_i64()?,
    )
    .ok()?;
    Some(BusyVolume {
        filesystem,
        point: volume.mount_point.clone()?,
        device,
    })
}

fn safe_unmount_with(
    shared: &Shared,
    filesystem: &str,
    unmount: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let selected = {
        let service = shared.0.lock().unwrap();
        service.model.volumes.iter().find_map(|volume| {
            busy_volume(&service, &volume.attachment)
                .filter(|held| held.filesystem == filesystem)
                .map(|held| (volume.attachment.clone(), held))
        })
    };
    let outcome = unmount();
    if let Some((volume, held)) = selected {
        let mut service = shared.0.lock().unwrap();
        if outcome.as_ref().is_err_and(udisks::is_busy)
            && service.management.available()
            && busy_volume(&service, &volume).as_ref() == Some(&held)
        {
            service.busy_volumes.insert(volume, held);
        } else {
            service.busy_volumes.remove(&volume);
        }
        advance_revision(&mut service);
        shared.1.notify_all();
    }
    outcome
}

fn inspect_holders(shared: &Shared, volume: &Attachment, query: u64) -> Reply {
    inspect_holders_with(shared, volume, query, |held, cancellation| {
        let target = holders::target(&held.point, held.device)
            .context("The busy volume could not be identified without reading its files.")?;
        let result = holders::inspect(&target, volume.clone(), query, cancellation);
        if holders::target(&held.point, held.device)? != target {
            bail!(
                "The mounted volume changed during inspection. Ask again for its current holders."
            );
        }
        Ok(result)
    })
}

fn inspect_holders_with(
    shared: &Shared,
    volume: &Attachment,
    query: u64,
    inspect: impl FnOnce(&BusyVolume, &AtomicBool) -> Result<wire::HolderInspection>,
) -> Reply {
    let (held, cancellation) = {
        let mut service = shared.0.lock().unwrap();
        let complaint = if !service.management.available() || !service.arrivals.current(volume) {
            Some(stale_device())
        } else if service.holder_scan.is_some() {
            Some(
                "Another holder inspection is still running. Stop it or wait for its result."
                    .into(),
            )
        } else if query == 0 || query != service.next_holder_query {
            Some(
                "That inspection request was already used. Ask again for the current volume."
                    .into(),
            )
        } else if service
            .busy_volumes
            .get(volume)
            .is_none_or(|held| busy_volume(&service, volume).as_ref() != Some(held))
        {
            Some("Ask to unmount this volume first. Holder inspection is available when safe unmounting reports that it is busy.".into())
        } else {
            None
        };
        if let Some(error) = complaint {
            return error_reply(&service, error);
        }
        let Some(next) = service.next_holder_query.checked_add(1) else {
            eprintln!("removable_devices_service_holder_query_exhausted");
            std::process::exit(78);
        };
        service.next_holder_query = next;
        let held = service.busy_volumes[volume].clone();
        let cancellation = Arc::new(AtomicBool::new(false));
        service.holder_scan = Some(HolderScan {
            volume: volume.clone(),
            query,
            cancellation: Arc::clone(&cancellation),
        });
        (held, cancellation)
    };
    let outcome = inspect(&held, &cancellation);
    let mut service = shared.0.lock().unwrap();
    let current = service.holder_scan.as_ref().is_some_and(|scan| {
        scan.volume == *volume
            && scan.query == query
            && Arc::ptr_eq(&scan.cancellation, &cancellation)
    });
    if current {
        service.holder_scan = None;
    }
    if !current
        || !service.management.available()
        || busy_volume(&service, volume).as_ref() != Some(&held)
        || service.busy_volumes.get(volume) != Some(&held)
    {
        return error_reply(
            &service,
            "The volume changed during inspection. No holder result was applied.",
        );
    }
    match outcome {
        Ok(mut result) => {
            if cancellation.load(Ordering::Acquire) {
                result.visibility = wire::HolderVisibility::Cancelled;
            }
            match result.validate_for(
                &Request::InspectHolders {
                    volume: volume.clone(),
                    query,
                },
                service.arrivals.service(),
            ) {
                Ok(()) => Reply {
                    holders: Some(result),
                    ..reply(&service)
                },
                Err(error) => error_reply(&service, error),
            }
        }
        Err(error) => error_reply(&service, error.to_string()),
    }
}

fn stale_device() -> String {
    "That device is no longer connected. Nothing was changed. Plug it back in to use it again."
        .to_owned()
}

fn run_operation(shared: &Shared, request: Request) -> Reply {
    let Some(permit) = OperationPermit::acquire() else {
        let service = shared.0.lock().expect("the device model lock");
        return error_reply(
            &service,
            "Several disk operations are already waiting for approval. Finish or dismiss one, then try again.",
        );
    };
    let outcome = perform(shared, &request);
    drop(permit);
    let service = shared.0.lock().expect("the device model lock");
    match outcome {
        Ok(done) => Reply {
            message: done.message,
            opened: done.opened,
            opened_image: done.opened_image,
            ..reply(&service)
        },
        Err(error) => error_reply(&service, udisks::explain(&error)),
    }
}

#[derive(Debug, Default)]
struct Done {
    message: Option<String>,
    opened: Option<PathBuf>,
    opened_image: Option<Attachment>,
}

fn perform(shared: &Shared, request: &Request) -> Result<Done> {
    match request {
        Request::Open { volume } => open_volume(shared, volume),
        Request::Mount { volume } => mount_volume(shared, volume, udisks::Asker::APerson),
        Request::Unmount { volume } => unmount_volume(shared, volume),
        Request::Unlock {
            volume,
            passphrase,
            auto_lock_minutes,
        } => unlock_volume(shared, volume, passphrase, *auto_lock_minutes),
        Request::Lock { volume } => lock_volume(shared, volume),
        Request::Remove {
            drive,
            action,
            scope,
        } => remove_drive(shared, drive, *action, scope),
        Request::MountImage { service, path } => mount_image(shared, service, path),
        Request::UnmountImage { image } => unmount_image(shared, image),
        Request::List
        | Request::Watch { .. }
        | Request::SessionUnlocked { .. }
        | Request::Announced { .. }
        | Request::SetPreferences { .. }
        | Request::DeclineUnlock { .. }
        | Request::PlanRemoval { .. }
        | Request::InspectHolders { .. }
        | Request::CancelHolderInspection { .. } => {
            bail!("this operation is answered without reaching the disk manager")
        }
    }
}

/// Where an operation is addressed, taken under the lock and checked against
/// the exact attachment the request named.
#[derive(Debug)]
struct Addressed {
    block: String,
    filesystem: Option<String>,
    title: String,
    state: VolumeState,
    mount_point: Option<PathBuf>,
    eligible: bool,
    owned_image: bool,
    carries_the_system: bool,
}

fn address(shared: &Shared, attachment: &Attachment, activity: Activity) -> Result<Addressed> {
    let mut service = shared.0.lock().expect("the device model lock");
    let addressed = address_in(&mut service, attachment, activity)?;
    shared.1.notify_all();
    Ok(addressed)
}

fn address_in(
    service: &mut Service,
    attachment: &Attachment,
    activity: Activity,
) -> Result<Addressed> {
    if !service.management.available() {
        if let Management::Unavailable { reason } = &service.management {
            bail!("{reason}");
        }
    }
    if !service.arrivals.current(attachment) {
        bail!("{}", stale_device());
    }
    let Some(volume) = service
        .model
        .volumes
        .iter()
        .find(|volume| &volume.attachment == attachment)
    else {
        bail!("{}", stale_device());
    };
    if volume.activity.is_some()
        || service
            .model
            .drives
            .iter()
            .any(|drive| drive.attachment == volume.drive && drive.activity.is_some())
    {
        bail!(
            "{} is already being worked on. Wait for that to finish.",
            volume.title
        );
    }
    let addressed = Addressed {
        block: service
            .model
            .addresses
            .get(attachment)
            .map(|address| address.block.clone())
            .context("this volume has no device to act on")?,
        filesystem: service
            .model
            .addresses
            .get(attachment)
            .and_then(|address| address.filesystem.clone()),
        title: volume.title.clone(),
        state: volume.state,
        mount_point: volume.mount_point.clone(),
        eligible: volume.eligible,
        owned_image: volume.image_source.as_deref().is_some_and(|source| {
            service.images.get(source).is_some_and(|record| {
                live_image_attachment(service, source, record) == Some(&volume.drive)
            })
        }),
        carries_the_system: volume.carries_the_system,
    };
    mark(service, attachment, Some(activity), None);
    Ok(addressed)
}

fn mark(
    service: &mut Service,
    attachment: &Attachment,
    activity: Option<Activity>,
    failure: Option<String>,
) {
    if let Some(volume) = service
        .model
        .volumes
        .iter_mut()
        .find(|volume| &volume.attachment == attachment)
    {
        volume.activity = activity;
        volume.failure = failure.clone();
    }
    if let Some(drive) = service
        .model
        .drives
        .iter_mut()
        .find(|drive| &drive.attachment == attachment)
    {
        drive.activity = activity;
        drive.failure = failure.clone();
    }
    if activity == Some(Activity::Mounting) {
        service.mounting.insert(attachment.clone(), false);
    } else if activity.is_none() {
        service.mounting.remove(attachment);
    }
    advance_revision(service);
}

fn finish(shared: &Shared, attachment: &Attachment, failure: Option<String>) {
    let mut service = shared.0.lock().expect("the device model lock");
    mark(&mut service, attachment, None, failure);
    drop(service);
    shared.1.notify_all();
}

fn finish_outcome<T>(shared: &Shared, attachment: &Attachment, outcome: Result<T>) -> Result<T> {
    match outcome {
        Ok(value) => {
            finish(shared, attachment, None);
            Ok(value)
        }
        Err(error) => {
            finish(shared, attachment, Some(udisks::explain(&error)));
            Err(error)
        }
    }
}

/// Opens a dedicated system-bus connection per operation so interactive polkit/passphrase waits
/// neither queue behind one another nor block the observer connection.
fn operating_connection() -> Result<Connection> {
    Connection::open(Path::new(SYSTEM_BUS), unsafe { libc::getuid() })
        .context("reach this machine's system message bus")
}

/// A disk reply may arrive after unplug/replug reused its UDisks object path.
/// Its old attachment never authorizes a later step on that new device.
const CONNECTION_CHANGED: &str = "The device connection changed while this operation was under way. No further steps were requested.";

fn still_connected(shared: &Shared, attachment: &Attachment) -> Result<()> {
    let service = shared.0.lock().expect("the device model lock");
    if !service.management.available() || !service.arrivals.current(attachment) {
        bail!("{CONNECTION_CHANGED}");
    }
    Ok(())
}

type RemovalVolume = (
    Attachment,
    String,
    VolumeState,
    Option<udisks::VolumeAddress>,
);

/// A reader may keep its drive object while the card's block object is
/// replaced. Every continuation still belongs to the original complete
/// volume set, not just to the enclosing drive's hardware identity.
fn removal_still_current(
    shared: &Shared,
    drive: &Attachment,
    volumes: &[RemovalVolume],
    progress: &mut RemovalProgress,
) -> Result<()> {
    let service = shared.0.lock().expect("the device model lock");
    if !service.management.available()
        || progress
            .seen
            .drives
            .iter()
            .any(|held| !service.arrivals.current(&held.attachment))
        || volumes
            .iter()
            .any(|(attachment, ..)| !service.arrivals.current(attachment))
        || service.model.volumes.iter().any(|volume| {
            volume.drive.same_hardware(drive)
                && !volumes
                    .iter()
                    .any(|(attachment, ..)| *attachment == volume.attachment)
        })
    {
        bail!("{CONNECTION_CHANGED}");
    }
    for (attachment, _, _, held) in volumes {
        let current = service
            .model
            .addresses
            .get(attachment)
            .context(CONNECTION_CHANGED)?;
        let held = held.as_ref().context(CONNECTION_CHANGED)?;
        if current.block != held.block
            || (!progress.locked.contains(attachment) && current.filesystem != held.filesystem)
        {
            bail!("{CONNECTION_CHANGED}");
        }
    }
    if service.model.volumes.iter().any(|volume| {
        volume.activity.is_some()
            && progress
                .seen
                .drives
                .iter()
                .any(|drive| drive.attachment == volume.drive)
    }) {
        bail!("{}", wire::REMOVAL_SCOPE_CHANGED);
    }
    let found = service
        .model
        .drives
        .iter()
        .find(|found| &found.attachment == drive)
        .context(CONNECTION_CHANGED)?;
    progress.observe(wire::removal_scope(
        found,
        &service.model.volumes,
        &service.model.drives,
    ))?;
    Ok(())
}

/// Release only the exact drives claimed by this reviewed operation. A
/// replacement attachment or a different activity never belongs to it.
fn finish_removal(shared: &Shared, scope: &wire::RemovalScope, failure: Option<String>) {
    let mut service = shared.0.lock().expect("the device model lock");
    for held in &scope.drives {
        if service.model.drives.iter().any(|drive| {
            drive.attachment == held.attachment
                && drive.activity == scope.action.map(Removal::activity)
        }) {
            mark(&mut service, &held.attachment, None, failure.clone());
        }
    }
    drop(service);
    shared.1.notify_all();
}

/// Accept only our own completed reductions of the reviewed scope. Once an
/// observer publishes a reduction, a later remount/reopen cannot return to an
/// earlier accepted state. Bus calls and graph observation are not atomic.
struct RemovalProgress {
    seen: wire::RemovalScope,
    unmounted: BTreeSet<Attachment>,
    locked: BTreeSet<Attachment>,
}

impl RemovalProgress {
    fn new(scope: wire::RemovalScope) -> Self {
        Self {
            seen: scope,
            unmounted: BTreeSet::new(),
            locked: BTreeSet::new(),
        }
    }

    fn observe(&mut self, current: wire::RemovalScope) -> Result<()> {
        if current.drive != self.seen.drive
            || current.drives != self.seen.drives
            || (current.action != self.seen.action
                && !(self.seen.action == Some(Removal::Unmount) && current.action.is_none()))
            || current.volumes.len() != self.seen.volumes.len()
        {
            bail!("{}", wire::REMOVAL_SCOPE_CHANGED);
        }
        for (before, now) in self.seen.volumes.iter().zip(&current.volumes) {
            if before == now {
                continue;
            }
            let mut unmounted = before.clone();
            unmounted.state = match before.state {
                VolumeState::Mounted => VolumeState::Idle,
                VolumeState::UnlockedMounted => VolumeState::UnlockedIdle,
                other => other,
            };
            unmounted.mount_point = None;
            let mut locked = unmounted.clone();
            locked.state = VolumeState::Locked;
            if !(self.unmounted.contains(&before.attachment) && *now == unmounted)
                && !(self.locked.contains(&before.attachment) && *now == locked)
            {
                bail!("{}", wire::REMOVAL_SCOPE_CHANGED);
            }
        }
        self.seen = current;
        Ok(())
    }
}

fn open_volume(shared: &Shared, attachment: &Attachment) -> Result<Done> {
    {
        let service = shared.0.lock().expect("the device model lock");
        if let Some(volume) = service
            .model
            .volumes
            .iter()
            .find(|volume| &volume.attachment == attachment)
        {
            if let Some(at) = volume.mount_point.clone() {
                return Ok(Done {
                    opened: Some(at),
                    ..Done::default()
                });
            }
            if volume.state == VolumeState::Locked {
                bail!(
                    "{} is encrypted. Unlock it before opening it.",
                    volume.title
                );
            }
        }
    }
    mount_volume(shared, attachment, udisks::Asker::APerson)
}

fn on_bus<T>(operation: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
    let mut connection = operating_connection()?;
    operation(&mut connection)
}

fn mount_volume(shared: &Shared, attachment: &Attachment, asker: udisks::Asker) -> Result<Done> {
    mount_volume_with(shared, attachment, asker, |filesystem, asker| {
        on_bus(|connection| udisks::mount(connection, filesystem, asker))
    })
}

fn mount_volume_with(
    shared: &Shared,
    attachment: &Attachment,
    asker: udisks::Asker,
    mount: impl FnOnce(&str, udisks::Asker) -> Result<PathBuf>,
) -> Result<Done> {
    let addressed = address(shared, attachment, Activity::Mounting)?;
    // UDisks can mark owned read-only loop filesystems HintSystem, so allow explicit user mounts of
    // owned images past that filter.
    let chosen_image = addressed.owned_image
        && !addressed.carries_the_system
        && matches!(asker, udisks::Asker::APerson);
    if !addressed.eligible && !chosen_image {
        finish(shared, attachment, None);
        bail!(
            "{} belongs to this machine's own arrangement, so SeedDesk does not mount it.",
            addressed.title
        );
    }
    let Some(filesystem) = addressed.filesystem else {
        finish(shared, attachment, None);
        bail!("{} has no filesystem SeedDesk can mount.", addressed.title);
    };
    let at = finish_outcome(
        shared,
        attachment,
        mount(&filesystem, asker).and_then(|at| {
            fence_mount(shared, attachment, &at)?;
            Ok(at)
        }),
    )?;
    still_connected(shared, attachment)?;
    Ok(Done {
        opened_image: None,
        message: Some(format!(
            "Mounted {} at {}.",
            addressed.title,
            on_one_line(&at.to_string_lossy())
        )),
        opened: Some(at),
    })
}

fn unmount_volume(shared: &Shared, attachment: &Attachment) -> Result<Done> {
    let addressed = address(shared, attachment, Activity::Unmounting)?;
    let Some(filesystem) = addressed.filesystem else {
        finish(shared, attachment, None);
        bail!("{} has no mounted filesystem.", addressed.title);
    };
    finish_outcome(
        shared,
        attachment,
        on_bus(|connection| {
            safe_unmount_with(shared, &filesystem, || {
                udisks::unmount(connection, &filesystem)
            })
        }),
    )?;
    Ok(Done {
        message: Some(format!("Unmounted {}.", addressed.title)),
        ..Done::default()
    })
}

/// Reports unlock and mount as distinct steps: if unlocking succeeds but mounting fails, the key
/// remains in the kernel so the user must be able to retry mounting or re-lock it.
fn unlock_volume(
    shared: &Shared,
    attachment: &Attachment,
    passphrase: &str,
    auto_lock_minutes: u32,
) -> Result<Done> {
    unlock_volume_with(
        shared,
        attachment,
        passphrase,
        auto_lock_minutes,
        |block, passphrase| on_bus(|connection| udisks::unlock(connection, block, passphrase)),
        |filesystem| {
            on_bus(|connection| udisks::mount(connection, filesystem, udisks::Asker::APerson))
        },
    )
}
fn unlock_volume_with(
    shared: &Shared,
    attachment: &Attachment,
    passphrase: &str,
    auto_lock_minutes: u32,
    unlock: impl FnOnce(&str, &str) -> Result<String>,
    mount: impl FnOnce(&str) -> Result<PathBuf>,
) -> Result<Done> {
    let addressed = address(shared, attachment, Activity::Unlocking)?;
    if addressed.state != VolumeState::Locked {
        finish(shared, attachment, None);
        bail!("{} is already unlocked.", addressed.title);
    }
    let opened = unlock(&addressed.block, passphrase)
        .inspect_err(|error| finish(shared, attachment, Some(udisks::explain(error))))?;
    {
        // A passphrase that worked is a passphrase nobody has to be asked for
        // again, and the volume is no longer one whose prompt was declined.
        let mut service = shared.0.lock().expect("the device model lock");
        if let Some(volume) = service
            .model
            .volumes
            .iter_mut()
            .find(|volume| &volume.attachment == attachment)
        {
            let changed = volume.unlock_declined;
            volume.unlock_declined = false;
            if changed {
                advance_revision(&mut service);
                shared.1.notify_all();
            }
        }
    }
    {
        let mut service = shared.0.lock().expect("the device model lock");
        if !service.arrivals.current(attachment) {
            bail!("{} is unlocked. {CONNECTION_CHANGED}", addressed.title);
        }
        if auto_lock_minutes != 0 {
            let seen_unlocked = service.model.volumes.iter().any(|volume| {
                &volume.attachment == attachment && volume.state != VolumeState::Locked
            });
            service.auto_locks.insert(
                attachment.clone(),
                AutoLock {
                    deadline: seeddesk_core::clock::behaviour()
                        + Duration::from_secs(u64::from(auto_lock_minutes) * 60),
                    seen_unlocked,
                },
            );
        } else {
            service.auto_locks.remove(attachment);
        }
        mark(&mut service, attachment, Some(Activity::Mounting), None);
        shared.1.notify_all();
        wake_observer();
    }
    let mounted = mount(&opened);
    match mounted {
        Ok(at) => {
            if let Err(error) = fence_mount(shared, attachment, &at) {
                let reason = format!(
                    "{} is unlocked. {}",
                    addressed.title,
                    udisks::explain(&error)
                );
                finish(shared, attachment, Some(reason.clone()));
                bail!("{reason}");
            }

            finish(shared, attachment, None);
            Ok(Done {
                opened_image: None,
                message: Some(format!(
                    "Unlocked {} and mounted it at {}.",
                    addressed.title,
                    on_one_line(&at.to_string_lossy())
                )),
                opened: Some(at),
            })
        }
        Err(error) => {
            let reason = udisks::explain(&error);
            finish(
                shared,
                attachment,
                Some(format!("Unlocked, but not mounted: {reason}")),
            );
            Ok(Done {
                message: Some(format!(
                    "{} is unlocked but could not be mounted: {reason} It is still open, so you can try mounting it again or lock it.",
                    addressed.title
                )),
                ..Done::default()
            })
        }
    }
}

fn lock_addressed(shared: &Shared, attachment: &Attachment, addressed: Addressed) -> Result<Done> {
    lock_addressed_with(
        shared,
        attachment,
        addressed,
        |filesystem| on_bus(|connection| udisks::unmount(connection, filesystem)),
        |block| on_bus(|connection| udisks::lock(connection, block)),
    )
}

fn lock_volume(shared: &Shared, attachment: &Attachment) -> Result<Done> {
    let addressed = address(shared, attachment, Activity::Locking)?;
    lock_addressed(shared, attachment, addressed)
}

fn lock_addressed_with(
    shared: &Shared,
    attachment: &Attachment,
    addressed: Addressed,
    unmount: impl FnOnce(&str) -> Result<()>,
    lock: impl FnOnce(&str) -> Result<()>,
) -> Result<Done> {
    if addressed.carries_the_system {
        finish(shared, attachment, None);
        bail!(
            "{} carries the running system, so it cannot be locked while this machine is on.",
            addressed.title
        );
    }
    finish_outcome(
        shared,
        attachment,
        (|| -> Result<()> {
            still_connected(shared, attachment)?;
            // udisks2 Lock fails on mounted containers; unmount first and abort if unmount fails.
            if addressed.mount_point.is_some() {
                if let Some(filesystem) = &addressed.filesystem {
                    safe_unmount_with(shared, filesystem, || unmount(filesystem))
                        .context("unmount the filesystem inside this volume")?;
                }
            }
            still_connected(shared, attachment)?;
            lock(&addressed.block)?;
            shared
                .0
                .lock()
                .expect("the device model lock")
                .auto_locks
                .remove(attachment);
            Ok(())
        })(),
    )?;
    Ok(Done {
        message: Some(format!("Locked {}.", addressed.title)),
        ..Done::default()
    })
}

/// The existing observer turn checks deadlines; no per-window or per-drive timer thread.
fn claim_auto_locks(
    service: &mut Service,
    now: Instant,
) -> Vec<(Attachment, Addressed, OperationPermit)> {
    if !service.management.available() {
        return Vec::new();
    }
    let due = service
        .auto_locks
        .iter()
        .filter(|(attachment, timer)| {
            timer.deadline <= now
                && service.model.volumes.iter().any(|volume| {
                    &volume.attachment == *attachment
                        && matches!(
                            volume.state,
                            VolumeState::UnlockedIdle | VolumeState::UnlockedMounted
                        )
                        && volume.activity.is_none()
                })
        })
        .map(|(attachment, _)| attachment.clone())
        .collect::<Vec<_>>();
    let mut claimed = Vec::new();
    for attachment in due {
        let Some(permit) = OperationPermit::acquire() else {
            break;
        };
        if let Ok(addressed) = address_in(service, &attachment, Activity::Locking) {
            service.auto_locks.remove(&attachment);
            claimed.push((attachment, addressed, permit));
        }
    }
    claimed
}

fn start_auto_locks(shared: &Shared) {
    let claimed = claim_auto_locks(
        &mut shared.0.lock().expect("the device model lock"),
        seeddesk_core::clock::behaviour(),
    );
    if !claimed.is_empty() {
        shared.1.notify_all();
    }
    for (attachment, addressed, permit) in claimed {
        let worker_shared = Arc::clone(shared);
        let worker_attachment = attachment.clone();
        if let Err(error) = thread::Builder::new()
            .name("removable-devices-auto-lock".into())
            .spawn(move || {
                let _permit = permit;
                let _ = lock_addressed(&worker_shared, &worker_attachment, addressed);
            })
        {
            finish(shared, &attachment, Some(udisks::explain(&error.into())));
        }
    }
}

/// Enforces strict unmount -> lock -> power-off/eject order and stops at the first failure so a
/// drive with pending writes is never powered off or falsely reported safe.
trait RemovalMethods {
    fn unmount(&mut self, filesystem: &str) -> Result<()>;
    fn lock(&mut self, block: &str) -> Result<()>;
    fn finish(&mut self, drive: &str, action: Removal) -> Result<()>;
}

struct BusRemoval(Connection);
impl RemovalMethods for BusRemoval {
    fn unmount(&mut self, filesystem: &str) -> Result<()> {
        udisks::unmount(&mut self.0, filesystem)
    }
    fn lock(&mut self, block: &str) -> Result<()> {
        udisks::lock(&mut self.0, block)
    }
    fn finish(&mut self, drive: &str, action: Removal) -> Result<()> {
        match action {
            Removal::SafelyRemove => udisks::power_off(&mut self.0, drive),
            Removal::Eject => udisks::eject(&mut self.0, drive),
            _ => Ok(()),
        }
    }
}

fn remove_drive(
    shared: &Shared,
    drive: &Attachment,
    action: Removal,
    scope: &wire::RemovalScope,
) -> Result<Done> {
    remove_drive_with(shared, drive, action, scope, || {
        operating_connection().map(BusRemoval)
    })
}

fn remove_drive_with<M: RemovalMethods>(
    shared: &Shared,
    drive: &Attachment,
    action: Removal,
    scope: &wire::RemovalScope,
    connect: impl FnOnce() -> Result<M>,
) -> Result<Done> {
    scope
        .validate_for(drive, action)
        .map_err(anyhow::Error::msg)?;
    let mut progress = RemovalProgress::new(scope.clone());
    let (plan, drive_object, volumes) = {
        let mut service = shared.0.lock().expect("the device model lock");
        if let Management::Unavailable { reason } = &service.management {
            bail!("{reason}");
        }
        if !service.arrivals.current(drive) {
            bail!("{}", stale_device());
        }
        let Some(found) = service
            .model
            .drives
            .iter()
            .find(|found| &found.attachment == drive)
        else {
            bail!("{}", stale_device());
        };
        if &wire::removal_scope(found, &service.model.volumes, &service.model.drives) != scope {
            bail!("{}", wire::REMOVAL_SCOPE_CHANGED);
        }
        if service.model.drives.iter().any(|drive| {
            scope
                .drives
                .iter()
                .any(|held| held.attachment == drive.attachment)
                && drive.activity.is_some()
        }) || service.model.volumes.iter().any(|volume| {
            scope
                .drives
                .iter()
                .any(|drive| drive.attachment == volume.drive)
                && volume.activity.is_some()
        }) {
            bail!(
                "{} is already being put away or used by another disk operation.",
                found.title
            );
        }
        if let Some(protected) = scope.drives.iter().find(|drive| !drive.eligible) {
            bail!(
                "{} cannot be put away from here. Check its current use before trying again.",
                protected.title
            );
        }
        let plan = wire::plan_removal(found, &service.model.volumes, &service.model.drives);
        if plan.action != Some(action) {
            bail!(
                "{} cannot be removed that way any more. Ask again for what it now supports.",
                found.title
            );
        }
        for volume in service.model.volumes.iter().filter(|volume| {
            scope
                .volumes
                .iter()
                .any(|held| held.attachment == volume.attachment)
        }) {
            if volume.carries_the_system || volume.configured || !volume.eligible {
                bail!(
                    "{} cannot be put away from here. Check its current use before trying again.",
                    volume.title
                );
            }
            if volume.state.mounted()
                || volume.state.encrypted() && volume.state != VolumeState::Locked
            {
                let address = service.model.addresses.get(&volume.attachment)
                    .context("The drive's current volume address is unavailable. Review Changes before trying again.")?;
                if volume.state.mounted() && address.filesystem.is_none() {
                    bail!("The drive's mounted filesystem is unavailable. Review Changes before trying again.");
                }
            }
        }
        let object = service
            .model
            .drive_addresses
            .get(drive)
            .cloned()
            .context("this drive has no device to act on")?;
        let volumes = service
            .model
            .volumes
            .iter()
            .filter(|volume| {
                scope
                    .volumes
                    .iter()
                    .any(|held| held.attachment == volume.attachment)
            })
            .map(|volume| {
                (
                    volume.attachment.clone(),
                    volume.title.clone(),
                    volume.state,
                    service.model.addresses.get(&volume.attachment).cloned(),
                )
            })
            .collect::<Vec<_>>();
        for affected in &scope.drives {
            mark(
                &mut service,
                &affected.attachment,
                Some(action.activity()),
                None,
            );
        }
        shared.1.notify_all();
        (plan, object, volumes)
    };

    let mut methods = match connect() {
        Ok(methods) => methods,
        Err(error) => {
            finish_removal(shared, scope, Some(udisks::explain(&error)));
            return Err(error);
        }
    };
    let mut steps: Vec<String> = Vec::new();
    // Prepends already-completed steps to any refusal message so the user sees partial state (e.g.
    // unmounted but not powered off) rather than thinking nothing happened.
    let stop = |steps: &[String], error: anyhow::Error, step: &str, reason: String| {
        let refused = format!("{step} did not finish: {reason}");
        finish_removal(shared, scope, Some(refused.clone()));
        let mut told = steps.join(". ");
        if !told.is_empty() {
            told.push_str(". ");
        }
        told.push_str(&refused);
        error.context(udisks::Explained(told))
    };

    // Releases SeedDesk's own preview/enumeration handles before unmounting, but intentionally
    // refuses rather than force-unmounting files held open by other apps to protect unwritten data.
    for (attachment, title, state, address) in &volumes {
        if !state.mounted() {
            continue;
        }
        let Some(filesystem) = address.as_ref().and_then(|a| a.filesystem.clone()) else {
            continue;
        };
        if let Err(error) = removal_still_current(shared, drive, &volumes, &mut progress) {
            let reason = udisks::explain(&error);
            return Err(stop(&steps, error, &format!("Unmounting {title}"), reason));
        }
        if let Err(error) = safe_unmount_with(shared, &filesystem, || methods.unmount(&filesystem))
        {
            let reason = udisks::explain(&error);
            return Err(stop(&steps, error, &format!("Unmounting {title}"), reason));
        }
        finish(shared, attachment, None);
        progress.unmounted.insert(attachment.clone());
        steps.push(format!("Unmounted {title}"));
    }
    for (attachment, title, state, address) in &volumes {
        if !matches!(
            state,
            VolumeState::UnlockedIdle | VolumeState::UnlockedMounted
        ) {
            continue;
        }
        let Some(block) = address.as_ref().map(|a| a.block.clone()) else {
            continue;
        };
        if let Err(error) = removal_still_current(shared, drive, &volumes, &mut progress) {
            let reason = udisks::explain(&error);
            return Err(stop(&steps, error, &format!("Locking {title}"), reason));
        }
        if let Err(error) = methods.lock(&block) {
            let reason = udisks::explain(&error);
            return Err(stop(&steps, error, &format!("Locking {title}"), reason));
        }
        finish(shared, attachment, None);
        progress.locked.insert(attachment.clone());
        steps.push(format!("Locked {title}"));
    }
    let outcome = removal_still_current(shared, drive, &volumes, &mut progress).and_then(|()| methods.finish(&drive_object, action))
        .and_then(|()| {
        let service = shared.0.lock().expect("the device model lock");
        // A successful power-off may remove the old drive from the graph.
        // It cannot attest a replacement at the same hardware path, or a
        // graph whose disk-manager connection was lost during the call.
        if !service.management.available()
            || service.model.drives.iter().any(|found| {
                scope.drives.iter().any(|held| held.attachment.same_hardware(&found.attachment) && held.attachment != found.attachment)
            })
            || service.model.volumes.iter().any(|volume| {
                scope.drives.iter().any(|held| held.attachment.same_hardware(&volume.drive))
                    && !scope.volumes.iter().any(|held| held.attachment == volume.attachment)
            })
        {
            bail!("The device connection changed before removal was confirmed. Check the current device list before unplugging it.");
        }
        Ok(())
    });
    if let Err(error) = outcome {
        let reason = udisks::explain_refused_removal(&error, action);
        return Err(stop(
            &steps,
            error,
            &format!("{} {}", action.label(), plan.drive_title),
            reason,
        ));
    }
    finish_removal(shared, scope, None);
    let mut message = steps.join(". ");
    if !message.is_empty() {
        message.push_str(". ");
    }
    message.push_str(&match action {
        Removal::SafelyRemove => format!(
            "{} is ready to remove. It is powered down; the cable can be unplugged.",
            plan.drive_title
        ),
        Removal::Eject => format!("{} has been ejected.", plan.drive_title),
        _ => format!(
            "{} is unmounted. Its drive is still powered.",
            plan.drive_title
        ),
    });
    if !plan.also_affected.is_empty() {
        message.push_str(&format!(
            " {} {} switched off with it.",
            plan.also_affected.join(", "),
            if plan.also_affected.len() == 1 {
                "was"
            } else {
                "were"
            }
        ));
    }
    Ok(Done {
        message: Some(message),
        ..Done::default()
    })
}

struct ImageSource {
    backing: PathBuf,
    selected: PathBuf,
    file_identity: Option<(u64, u64)>,
}

fn opened_image_source(file: &fs::File, selected: &Path) -> Result<ImageSource> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("{} is not a file.", display_name(selected));
    }
    // Resolve the descriptor, never canonicalize and then reopen a pathname.
    // This is the same opened-file path the disk manager uses for BackingFile.
    // descriptor-path: in-process this process reads the name of the image file it opened
    let backing = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    Ok(ImageSource {
        backing,
        selected: selected.to_owned(),
        file_identity: Some((metadata.dev(), metadata.ino())),
    })
}

/// Opens the image read-only here and passes the fd (not a path) to udisks2 to create a read-only
/// loop device, preventing privileged re-opening and writes back to the backing file.
fn mount_image(shared: &Shared, expected_service: &str, path: &Path) -> Result<Done> {
    {
        let service = shared.0.lock().expect("the device model lock");
        if expected_service != service.arrivals.service() {
            bail!("{}", stale_device());
        }
        if let Management::Unavailable { reason } = &service.management {
            bail!("{reason}");
        }
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .open(path)
        .with_context(|| format!("open {}", display_name(path)))?;
    let source = opened_image_source(&file, path)?;
    mount_image_source_with(
        shared,
        expected_service,
        &source,
        || on_bus(|connection| udisks::loop_setup(connection, file)),
        |filesystem, _| on_bus(|connection| udisks::mount_read_only(connection, filesystem)),
    )
}

#[cfg(test)]
fn mount_image_with(
    shared: &Shared,
    expected_service: &str,
    path: &Path,
    setup: impl FnOnce() -> Result<String>,
    mount: impl FnMut(&str, udisks::Asker) -> Result<PathBuf>,
) -> Result<Done> {
    mount_image_source_with(
        shared,
        expected_service,
        &ImageSource {
            backing: path.to_owned(),
            selected: path.to_owned(),
            file_identity: None,
        },
        setup,
        mount,
    )
}

fn mount_image_source_with(
    shared: &Shared,
    expected_service: &str,
    source: &ImageSource,
    setup: impl FnOnce() -> Result<String>,
    mount: impl FnMut(&str, udisks::Asker) -> Result<PathBuf>,
) -> Result<Done> {
    let path = source.backing.as_path();
    let identity;
    {
        let mut service = shared.0.lock().expect("the device model lock");
        if expected_service != service.arrivals.service() {
            bail!("{}", stale_device());
        }
        if let Management::Unavailable { reason } = &service.management {
            bail!("{reason}");
        }
        if service
            .images
            .get(path)
            .is_some_and(|record| record.activity.is_some())
        {
            bail!(
                "{} is already being worked on. Wait for that to finish.",
                display_name(path)
            );
        }
        if service
            .images
            .get(path)
            .is_some_and(|record| record.file_identity != source.file_identity)
        {
            bail!("This image file has changed since it was opened. Close its existing device before opening it again.");
        }
        // The same image opened twice is the same mount. Reusing it is what
        // keeps a second **Mount disk image** from stacking loop devices up
        // behind one file.
        if let Some(existing) = service.model.loops.get(path) {
            let attachment = service
                .images
                .get(path)
                .and_then(|record| live_image_attachment(&service, path, record))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "This image is already attached by another operation. Check the current device list before opening it again."
                    )
                })?
                .clone();
            let at = image_volumes(&service, path, &attachment)
                .into_iter()
                .find_map(|volume| volume.mount_point.clone());
            if let Some(at) = at {
                return Ok(Done {
                    opened_image: Some(attachment),
                    message: Some(format!("{} is already open.", display_name(path))),
                    opened: Some(at),
                });
            }
            let block = Some(existing.block.clone());
            let record = service
                .images
                .get_mut(path)
                .expect("the owned image record");
            identity = Arc::clone(&record.identity);
            record.activity = Some(Activity::Mounting);
            record.failure = None;
            advance_revision(&mut service);
            shared.1.notify_all();
            drop(service);
            return mount_image_filesystem_with(
                shared,
                expected_service,
                path,
                &block,
                &identity,
                mount,
            );
        }
        // A successful setup may still be waiting for its first observation.
        // Retrying that retained resource must not create a second loop.
        if let Some(record) = service.images.get_mut(path) {
            if let Some(block) = record.block.clone() {
                identity = Arc::clone(&record.identity);
                record.activity = Some(Activity::Mounting);
                record.failure = None;
                advance_revision(&mut service);
                shared.1.notify_all();
                drop(service);
                return mount_image_filesystem_with(
                    shared,
                    expected_service,
                    path,
                    &Some(block),
                    &identity,
                    mount,
                );
            }
        }
        if service.images.len() >= wire::MAX_IMAGES {
            bail!("Too many disk images are open. Close one first.");
        }
        identity = Arc::new(());
        service.images.insert(
            path.to_owned(),
            ImageRecord {
                selected: Some(source.selected.clone()),
                file_identity: source.file_identity,
                identity: Arc::clone(&identity),
                attachment: None,
                block: None,
                failure: None,
                activity: Some(Activity::Mounting),
            },
        );
        advance_revision(&mut service);
        shared.1.notify_all();
    }
    let attempt = setup();
    match attempt {
        Ok(block) => {
            {
                let mut service = shared.0.lock().expect("the device model lock");
                if service.arrivals.service() != expected_service {
                    drop(service);
                    settle_image_open(shared, path, &identity, Some(CONNECTION_CHANGED.into()));
                    bail!("{CONNECTION_CHANGED}");
                }
                let record = service
                    .images
                    .get_mut(path)
                    .filter(|record| Arc::ptr_eq(&record.identity, &identity))
                    .ok_or_else(|| anyhow::anyhow!(stale_device()))?;
                record.block = Some(block.clone());
                bind_image_records(&mut service);
                advance_revision(&mut service);
                shared.1.notify_all();
            }
            mount_image_filesystem_with(
                shared,
                expected_service,
                path,
                &Some(block),
                &identity,
                mount,
            )
        }
        Err(error) => {
            let reason = udisks::explain(&error);
            let mut service = shared.0.lock().expect("the device model lock");
            // A setup that failed leaves nothing behind, so the record goes
            // too: there is no loop device to release and nothing to retry
            // against except the file itself.
            if service
                .images
                .get(path)
                .is_some_and(|record| Arc::ptr_eq(&record.identity, &identity))
            {
                service.images.remove(path);
            }
            advance_revision(&mut service);
            shared.1.notify_all();
            drop(service);
            bail!("{} could not be opened: {reason}", display_name(path));
        }
    }
}

fn mount_image_filesystem_with(
    shared: &Shared,
    expected_service: &str,
    path: &Path,
    block: &Option<String>,
    identity: &Arc<()>,
    mount: impl FnMut(&str, udisks::Asker) -> Result<PathBuf>,
) -> Result<Done> {
    let Some(block) = block.clone() else {
        let reason = format!(
            "{} is open but SeedDesk lost track of its loop device. Close it and open it again.",
            display_name(path)
        );
        settle_image_open(shared, path, identity, Some(reason.clone()));
        bail!("{reason}");
    };

    let mut done =
        mount_image_volumes_with(shared, expected_service, path, &block, identity, mount)?;
    let service = shared.0.lock().unwrap();
    let record = service
        .images
        .get(path)
        .filter(|record| Arc::ptr_eq(&record.identity, identity))
        .ok_or_else(|| anyhow::anyhow!(stale_device()))?;
    done.opened_image = Some(
        live_image_attachment(&service, path, record)
            .ok_or_else(|| anyhow::anyhow!(stale_device()))?
            .clone(),
    );
    Ok(done)
}

fn wait_image_volumes(
    shared: &Shared,
    expected_service: &str,
    path: &Path,
    block: &str,
    identity: &Arc<()>,
) -> Result<Vec<Volume>> {
    let deadline = MOUNT_LOOKUP.deadline(MOUNT_LOOKUP_BUDGET);
    let mut service = shared.0.lock().expect("the device model lock");
    loop {
        if !image_operation_current(&service, expected_service, path, block, identity) {
            bail!("{}", stale_device());
        }
        if let Some(blocks) = service
            .objects
            .as_ref()
            .and_then(|objects| udisks::image_blocks(objects, block))
        {
            let mut volumes = Vec::new();
            let mut complete = true;
            for block in blocks {
                let interfaces = &service.objects.as_ref().unwrap()[&block];
                if !interfaces.contains_key(udisks::FILESYSTEM_INTERFACE)
                    && !interfaces.contains_key(udisks::ENCRYPTED_INTERFACE)
                {
                    continue;
                }
                let volume = service.model.volumes.iter().find(|volume| {
                    volume.image_source.as_deref() == Some(path)
                        && service
                            .model
                            .addresses
                            .get(&volume.attachment)
                            .is_some_and(|address| address.block == block)
                });
                if let Some(volume) = volume {
                    volumes.push(volume.clone());
                } else {
                    complete = false;
                }
            }
            let mut identities = BTreeSet::new();
            if service
                .model
                .volumes
                .iter()
                .filter(|volume| volume.image_source.as_deref() == Some(path))
                .any(|volume| !identities.insert(volume.attachment.clone()))
            {
                bail!("{} holds filesystems SeedDesk cannot tell apart, so none was opened. Use Unmount image to release it.", display_name(path));
            }
            if complete {
                return Ok(volumes);
            }
            if MOUNT_LOOKUP.expired(deadline) {
                bail!("{} is attached read-only, but SeedDesk could not finish reading which filesystems it holds, so none was opened. Use Unmount image to release it.", display_name(path));
            }
        }
        if MOUNT_LOOKUP.expired(deadline) {
            bail!("{} is attached read-only, but SeedDesk found no filesystem in it that it can open. Use Unmount image to release it.", display_name(path));
        }
        #[cfg(test)]
        IMAGE_VOLUME_WAITING.update(|revision| *revision = Some(service.revision));
        let wait = MOUNT_LOOKUP.remaining(deadline).min(IDLE_POLL);
        service = seeddesk_wait::wait_condvar_until(
            &shared.1,
            service,
            &seeddesk_wait::Once::after(wait),
            |_| false,
        )
        .0;
    }
}
fn mount_image_volumes_with(
    shared: &Shared,
    expected_service: &str,
    path: &Path,
    block: &str,
    identity: &Arc<()>,
    mut mount: impl FnMut(&str, udisks::Asker) -> Result<PathBuf>,
) -> Result<Done> {
    let mut opened = Vec::new();
    let mut mounted_any = false;
    let mut mount_attempted = false;
    let attempt = (|| -> Result<()> {
        let volumes = wait_image_volumes(shared, expected_service, path, block, identity)?;
        if volumes.is_empty() {
            bail!("{} is attached read-only, but SeedDesk found no filesystem in it that it can open. Use Unmount image to release it.", display_name(path));
        }
        for volume in volumes {
            {
                let service = shared.0.lock().expect("the device model lock");
                if !image_operation_current(&service, expected_service, path, block, identity) {
                    bail!("{}", stale_device());
                }
            }
            if volume.state == VolumeState::Locked {
                continue;
            }
            let filesystem = shared
                .0
                .lock()
                .unwrap()
                .model
                .addresses
                .get(&volume.attachment)
                .and_then(|address| address.filesystem.clone())
                .ok_or_else(|| anyhow::anyhow!(stale_device()))?;
            let at = if let Some(at) = volume.mount_point {
                mounted_any = true;
                at
            } else {
                mount_attempted = true;
                let result = mount_volume_with(
                    shared,
                    &volume.attachment,
                    udisks::Asker::APerson,
                    |filesystem, asker| {
                        let result = mount(filesystem, asker);
                        mounted_any |= result.is_ok();
                        result
                    },
                );
                result?.opened.context("the disk manager mounted nothing")?
            };
            fence_image_mount(
                shared,
                expected_service,
                path,
                block,
                identity,
                &filesystem,
                &at,
            )?;
            opened.push(at);
        }
        if opened.is_empty() {
            bail!("{} is attached read-only. Its filesystem is encrypted: unlock it in File Explorer's Devices list to open it.", display_name(path));
        }
        Ok(())
    })();
    let current = {
        let service = shared.0.lock().expect("the device model lock");
        image_operation_current(&service, expected_service, path, block, identity)
    };
    let attempt = if current {
        attempt
    } else {
        Err(anyhow::anyhow!(if !mounted_any {
            CONNECTION_CHANGED.to_owned()
        } else {
            format!("{} is open. {CONNECTION_CHANGED}", display_name(path))
        }))
    };
    let attempt = attempt.map_err(|error| {
        let reason = udisks::explain(&error);
        // Decided by where the error came from, never by its words: only an
        // error of a current attempt still needs to say the image is open.
        if mounted_any && current {
            anyhow::anyhow!("{} is open. {reason}", display_name(path))
        } else if !mounted_any && mount_attempted {
            anyhow::anyhow!("{} was opened as a device, but the filesystem inside it could not be mounted: {reason} Use Unmount image to release it.", display_name(path))
        } else { error }
    });
    let failure = attempt.as_ref().err().map(udisks::explain);
    settle_image_open(shared, path, identity, failure.clone());
    if !current {
        return attempt.map(|()| Done::default());
    }
    if let Some(at) = opened.first() {
        let message = if let Some(reason) = failure {
            reason
        } else if opened.len() > 1 {
            format!(
                "{} is open read-only at {}. Its other {} {} mounted too and listed under Devices.",
                display_name(path),
                on_one_line(&at.to_string_lossy()),
                opened.len() - 1,
                if opened.len() == 2 {
                    "filesystem is"
                } else {
                    "filesystems are"
                }
            )
        } else {
            format!(
                "Opened {} read-only at {}.",
                display_name(path),
                on_one_line(&at.to_string_lossy())
            )
        };
        return Ok(Done {
            opened_image: None,
            opened: Some(at.clone()),
            message: Some(message),
        });
    }
    attempt?;
    unreachable!("a successful image operation has an opened filesystem")
}

/// Every opening exit settles only its exact record, even after observation changed.
fn settle_image_open(shared: &Shared, path: &Path, identity: &Arc<()>, failure: Option<String>) {
    let mut service = shared.0.lock().expect("the device model lock");
    if let Some(record) = service
        .images
        .get_mut(path)
        .filter(|record| Arc::ptr_eq(&record.identity, identity))
    {
        if record.activity.is_some() || record.failure != failure {
            record.activity = None;
            record.failure = failure;
            advance_revision(&mut service);
            shared.1.notify_all();
        }
    }
}

#[cfg(test)]
static IMAGE_VOLUME_WAITING: seeddesk_wait::Shared<Option<u64>> = seeddesk_wait::Shared::new(None);

fn image_operation_current(
    service: &Service,
    expected_service: &str,
    path: &Path,
    block: &str,
    identity: &Arc<()>,
) -> bool {
    service.management.available()
        && service.arrivals.service() == expected_service
        && service.images.get(path).is_some_and(|record| {
            Arc::ptr_eq(&record.identity, identity) && record.block.as_deref() == Some(block)
        })
        && service.model.loops.get(path).is_none_or(|address| {
            address.block == block
                && service.images[path]
                    .attachment
                    .as_ref()
                    .is_none_or(|attachment| attachment == &address.drive)
        })
}

/// Unmounts filesystems then detaches only loop devices tracked by this session, leaving externally
/// created loops untouched and silently retiring records whose loop already vanished.
fn unmount_image(shared: &Shared, image: &Attachment) -> Result<Done> {
    // The identity of an image drive is the file behind it, so the request
    // names exactly one image and nothing has to be searched for.
    let path = PathBuf::from(
        image
            .hardware
            .strip_prefix(IMAGE_IDENTITY_PREFIX)
            .context("That disk image is not one SeedDesk has open.")?,
    );
    let (block, filesystems, identity) = {
        let mut service = shared.0.lock().expect("the device model lock");
        if let Management::Unavailable { reason } = &service.management {
            bail!("{reason}");
        }
        let Some(record) = service.images.get(&path) else {
            bail!(
                "{} was not opened by SeedDesk, so it was left alone.",
                display_name(&path)
            );
        };
        if image.service != service.arrivals.service() {
            bail!("{}", stale_device());
        }
        let identity = Arc::clone(&record.identity);
        let recorded_attachment = record.attachment.clone();
        if record.activity.is_some() {
            bail!(
                "{} is already being worked on. Wait for that to finish.",
                display_name(&path)
            );
        }
        let Some(address) = service.model.loops.get(&path) else {
            if recorded_attachment.as_ref() != Some(image) {
                bail!("{}", stale_device());
            }
            service.images.remove(&path);
            advance_revision(&mut service);
            shared.1.notify_all();
            return Ok(Done {
                message: Some(format!("{} is already closed.", display_name(&path))),
                ..Done::default()
            });
        };
        if !service.arrivals.current(image)
            || address.drive != *image
            || record.block.as_ref() != Some(&address.block)
            || recorded_attachment
                .as_ref()
                .is_some_and(|held| held != image)
        {
            bail!("{}", stale_device());
        }
        let block = address.block.clone();
        let filesystems = image_retirement_plan(&service, &block)?;
        if let Some(record) = service.images.get_mut(&path) {
            record.attachment = Some(image.clone());
            record.activity = Some(Activity::Unmounting);
            record.failure = None;
        }
        advance_revision(&mut service);
        shared.1.notify_all();
        (block, filesystems, identity)
    };
    let attempt = retire_image_filesystems_with(
        shared,
        &ImageRetirement {
            path: &path,
            image,
            identity: &identity,
            block: &block,
        },
        filesystems,
        |filesystem| {
            on_bus(|connection| {
                safe_unmount_with(shared, filesystem, || {
                    udisks::unmount(connection, filesystem)
                })
            })
        },
        |container| on_bus(|connection| udisks::lock(connection, container)),
        |block| on_bus(|connection| udisks::loop_delete(connection, block)),
    );
    finish_image_retirement(shared, &path, image, &identity, attempt)
}

struct ImageRetirement<'a> {
    path: &'a Path,
    image: &'a Attachment,
    identity: &'a Arc<()>,
    block: &'a str,
}

fn image_retirement_plan(service: &Service, block: &str) -> Result<Vec<udisks::ImageReleaseStep>> {
    udisks::image_release_plan(service.objects.as_ref().context(CONNECTION_CHANGED)?, block)
}

fn retire_image_filesystems_with(
    shared: &Shared,
    retirement: &ImageRetirement<'_>,
    steps: Vec<udisks::ImageReleaseStep>,
    mut unmount: impl FnMut(&str) -> Result<()>,
    mut lock: impl FnMut(&str) -> Result<()>,
    delete: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    let ImageRetirement {
        path,
        image,
        identity,
        block,
    } = *retirement;
    let deadline = IMAGE_DETACH.deadline(IMAGE_DETACH_BUDGET);
    let mut completed = String::new();
    let run = (|| {
        for step in &steps {
            if IMAGE_DETACH.expired(deadline) {
                bail!(
                    "Closing the image has not finished. Check the current device list and retry."
                );
            }
            let device_title = {
                let service = shared.0.lock().unwrap();
                if !image_retirement_current(&service, retirement) {
                    bail!(
                        "{}",
                        if completed.is_empty() {
                            stale_device()
                        } else {
                            CONNECTION_CHANGED.into()
                        }
                    );
                }
                let current = image_retirement_plan(&service, block)?;
                if current.iter().any(|found| !steps.contains(found)) {
                    bail!("The image's devices changed while it was being closed. Check the current device list and retry.");
                }
                // An observer may already have confirmed a step another
                // application completed. Never operate its vanished object.
                if !current.contains(step) {
                    continue;
                }
                service
                    .model
                    .volumes
                    .iter()
                    .find(|volume| {
                        service
                            .model
                            .addresses
                            .get(&volume.attachment)
                            .is_some_and(|address| {
                                address.block == step.object
                                    || address.filesystem.as_deref() == Some(&step.object)
                            })
                    })
                    .map(|volume| volume.title.clone())
                    .unwrap_or_else(|| match step.action {
                        udisks::ImageReleaseAction::Unmount => "image filesystem".into(),
                        udisks::ImageReleaseAction::Lock => "encrypted container".into(),
                    })
            };
            let (attempt, past, title) = match step.action {
                udisks::ImageReleaseAction::Unmount => {
                    (unmount(&step.object), "Unmounted", "unmounted")
                }
                udisks::ImageReleaseAction::Lock => (lock(&step.object), "Locked", "locked"),
            };
            if let Err(error) = attempt {
                bail!(
                    "{device_title} could not be {title}: {}. The image remains attached.",
                    udisks::explain(&error).trim_end_matches('.')
                );
            }
            completed.push_str(&format!("{past} {device_title}. "));
        }
        {
            let service = shared.0.lock().unwrap();
            if !image_retirement_current(&service, retirement) {
                bail!(
                    "{}",
                    if completed.is_empty() {
                        stale_device()
                    } else {
                        CONNECTION_CHANGED.into()
                    }
                );
            }
            if image_retirement_plan(&service, block)?
                .iter()
                .any(|found| !steps.contains(found))
            {
                bail!("The image's devices changed while it was being closed. Check the current device list and retry.");
            }
        }
        delete(block).map_err(|error| {
            anyhow::anyhow!(
                "The image could not be released: {}",
                udisks::explain(&error)
            )
        })?;
        wait_image_retired(shared, path, image, identity, deadline)
    })();
    run.map_err(|error: anyhow::Error| anyhow::anyhow!("{completed}{error}"))
}

fn image_retirement_current(service: &Service, retirement: &ImageRetirement<'_>) -> bool {
    service.management.available()
        && service.arrivals.service() == retirement.image.service
        && same_image_retirement(
            service,
            retirement.path,
            retirement.image,
            retirement.identity,
        )
        && service
            .images
            .get(retirement.path)
            .is_some_and(|record| record.block.as_deref() == Some(retirement.block))
        && service
            .model
            .loops
            .get(retirement.path)
            .is_some_and(|address| address.block == retirement.block)
}

#[cfg(test)]
static IMAGE_RETIREMENT_WAITING: seeddesk_wait::Shared<Option<u64>> =
    seeddesk_wait::Shared::new(None);

/// Linux may defer loop detach after Delete until the last holder closes; only the observer settles
/// retirement.
fn wait_image_retired(
    shared: &Shared,
    path: &Path,
    image: &Attachment,
    identity: &Arc<()>,
    deadline: Instant,
) -> Result<()> {
    let mut service = shared.0.lock().unwrap();
    loop {
        if !service.management.available()
            || service.arrivals.service() != image.service
            || !same_image_retirement(&service, path, image, identity)
        {
            bail!("{CONNECTION_CHANGED}");
        }
        if !service.model.loops.contains_key(path) {
            return Ok(());
        }
        if IMAGE_DETACH.expired(deadline) {
            bail!("The disk manager accepted the close request, but the image is still attached. Close files or applications using it and retry.");
        }
        #[cfg(test)]
        IMAGE_RETIREMENT_WAITING.update(|revision| *revision = Some(service.revision));
        let wait = IMAGE_DETACH.remaining(deadline).min(IDLE_POLL);
        service = seeddesk_wait::wait_condvar_until(
            &shared.1,
            service,
            &seeddesk_wait::Once::after(wait),
            |_| false,
        )
        .0;
    }
}

fn finish_image_retirement(
    shared: &Shared,
    path: &Path,
    image: &Attachment,
    identity: &Arc<()>,
    attempt: Result<()>,
) -> Result<Done> {
    let mut service = shared.0.lock().expect("the device model lock");
    if !same_image_retirement(&service, path, image, identity) {
        let reason = attempt
            .as_ref()
            .err()
            .map(udisks::explain)
            .unwrap_or_else(|| CONNECTION_CHANGED.to_owned());
        if let Some(record) = service
            .images
            .get_mut(path)
            .filter(|record| Arc::ptr_eq(&record.identity, identity))
        {
            record.activity = None;
            record.failure = Some(reason.clone());
            advance_revision(&mut service);
            shared.1.notify_all();
        }
        bail!("{reason}");
    }
    let attempt = attempt.and_then(|()| {
        if !service.management.available() || service.arrivals.service() != image.service {
            bail!("{CONNECTION_CHANGED}");
        }
        if service.model.loops.contains_key(path) {
            bail!(
                "The image is still attached. Check the current device list and retry closing it."
            );
        }
        Ok(())
    });
    match attempt {
        Ok(()) => {
            service.images.remove(path);
            advance_revision(&mut service);
            shared.1.notify_all();
            Ok(Done {
                message: Some(format!(
                    "Closed {}. The image file is unchanged.",
                    display_name(path)
                )),
                ..Done::default()
            })
        }
        Err(error) => {
            let reason = udisks::explain(&error);
            if let Some(record) = service.images.get_mut(path) {
                record.activity = None;
                record.failure = Some(reason.clone());
            }
            advance_revision(&mut service);
            shared.1.notify_all();
            drop(service);
            Err(error)
        }
    }
}

fn same_image_retirement(
    service: &Service,
    path: &Path,
    image: &Attachment,
    identity: &Arc<()>,
) -> bool {
    service.images.get(path).is_some_and(|record| {
        Arc::ptr_eq(&record.identity, identity) && record.attachment.as_ref() == Some(image)
    }) && service
        .images
        .get(path)
        .and_then(|record| record.block.as_deref())
        .is_none_or(|block| {
            service
                .objects
                .as_ref()
                .and_then(|objects| udisks::loop_backing(objects, block))
                .is_none_or(|backing| backing == path)
        })
        && !service.model.loops.iter().any(|(backing, address)| {
            backing != path
                && service
                    .images
                    .get(path)
                    .and_then(|record| record.block.as_ref())
                    == Some(&address.block)
        })
        && service.model.loops.get(path).is_none_or(|address| {
            &address.drive == image
                && service
                    .images
                    .get(path)
                    .is_some_and(|record| record.block.as_ref() == Some(&address.block))
        })
}

/// A file's own name, which is what somebody recognises, shown on one line
/// with every hidden character named. It is display text only: never compare
/// it with anything outside or build a path from it.
fn display_name(path: &Path) -> String {
    path.file_name().and_then(|name| name.to_str()).map_or_else(
        || "this disk image".to_owned(),
        |name| on_one_line(name).into_owned(),
    )
}

#[cfg(test)]
mod tests {
    const OBSERVER_BLOCK: &str = "/org/freedesktop/UDisks2/block_devices/sdb";

    fn ay(bytes: &[u8]) -> crate::dbus::Value {
        crate::dbus::Value::Array {
            element: "y".into(),
            items: bytes
                .iter()
                .copied()
                .chain([0])
                .map(crate::dbus::Value::Byte)
                .collect(),
        }
    }

    fn mount_points(paths: &[&str]) -> crate::dbus::Value {
        crate::dbus::Value::Array {
            element: "ay".into(),
            items: paths.iter().map(|path| ay(path.as_bytes())).collect(),
        }
    }

    #[track_caller]
    fn set_prop(
        graph: &mut Objects,
        path: &str,
        interface: &str,
        key: &str,
        value: crate::dbus::Value,
    ) {
        graph
            .get_mut(path)
            .unwrap()
            .get_mut(interface)
            .unwrap()
            .insert(key.into(), value);
    }

    #[track_caller]
    fn set_encrypted(graph: &mut Objects, path: &str) {
        let node = graph.get_mut(path).unwrap();
        node.remove(udisks::FILESYSTEM_INTERFACE);
        node.insert(udisks::ENCRYPTED_INTERFACE.into(), BTreeMap::new());
    }

    fn udisks_owner_changed() -> Message {
        Message::signal(
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
        )
        .with_body(vec![
            crate::dbus::Value::Str("org.freedesktop.UDisks2".into()),
            crate::dbus::Value::Str(":1.2".into()),
            crate::dbus::Value::Str(":1.3".into()),
        ])
    }

    fn failed_reply(call: &Message, reason: &str) -> Message {
        Message::error_to(call, "org.freedesktop.DBus.Error.Failed", reason)
    }

    fn test_service() -> Service {
        service(PathBuf::from("/nonexistent"))
    }

    fn wrap_service(state: Service) -> Shared {
        Arc::new((Mutex::new(state), Condvar::new()))
    }

    fn shared_service(configure: impl FnOnce(&mut Service)) -> Shared {
        let mut state = test_service();
        configure(&mut state);
        wrap_service(state)
    }

    fn model_with(drives: Vec<wire::Drive>, volumes: Vec<Volume>) -> Model {
        Model {
            drives,
            volumes,
            ..Model::default()
        }
    }

    fn test_image_record(
        identity: Arc<()>,
        attachment: Option<Attachment>,
        block: Option<&str>,
        activity: Option<Activity>,
    ) -> ImageRecord {
        ImageRecord {
            selected: None,
            file_identity: None,
            identity,
            attachment,
            block: block.map(str::to_owned),
            failure: None,
            activity,
        }
    }

    fn observer_graph(mounted: Option<&str>) -> Objects {
        use crate::dbus::Value;
        let drive = "/org/freedesktop/UDisks2/drives/Stick";
        let points = mounted.map_or_else(|| mount_points(&[]), |path| mount_points(&[path]));
        Objects::from([
            (
                drive.into(),
                BTreeMap::from([(
                    udisks::DRIVE_INTERFACE.into(),
                    udisks::Properties::from([
                        ("ConnectionBus".into(), Value::Str("usb".into())),
                        ("Removable".into(), Value::Bool(true)),
                        ("Seat".into(), Value::Str("seat0".into())),
                    ]),
                )]),
            ),
            (
                OBSERVER_BLOCK.into(),
                BTreeMap::from([
                    (
                        udisks::BLOCK_INTERFACE.into(),
                        udisks::Properties::from([
                            ("Drive".into(), Value::ObjectPath(drive.into())),
                            ("IdType".into(), Value::Str("vfat".into())),
                            ("IdUUID".into(), Value::Str("STICK".into())),
                            ("HintAuto".into(), Value::Bool(true)),
                        ]),
                    ),
                    (
                        udisks::FILESYSTEM_INTERFACE.into(),
                        udisks::Properties::from([("MountPoints".into(), points)]),
                    ),
                ]),
            ),
        ])
    }
    fn graph_reply(call: &Message, objects: Objects) -> Message {
        use crate::dbus::Value;
        let entries = objects
            .into_iter()
            .map(|(path, interfaces)| {
                Value::DictEntry(
                    Box::new(Value::ObjectPath(path)),
                    Box::new(Value::Array {
                        element: "{sa{sv}}".into(),
                        items: interfaces
                            .into_iter()
                            .map(|(name, properties)| {
                                Value::DictEntry(
                                    Box::new(Value::Str(name)),
                                    Box::new(Value::Array {
                                        element: "{sv}".into(),
                                        items: properties
                                            .into_iter()
                                            .map(|(name, value)| {
                                                Value::DictEntry(
                                                    Box::new(Value::Str(name)),
                                                    Box::new(Value::Variant(Box::new(value))),
                                                )
                                            })
                                            .collect(),
                                    }),
                                )
                            })
                            .collect(),
                    }),
                )
            })
            .collect();
        Message::reply_to(
            call,
            vec![Value::Array {
                element: "{oa{sa{sv}}}".into(),
                items: entries,
            }],
        )
    }
    fn mount_signal(path: Option<&str>) -> Message {
        use crate::dbus::Value;
        let graph = observer_graph(path);
        let points = graph[OBSERVER_BLOCK][udisks::FILESYSTEM_INTERFACE]["MountPoints"].clone();
        Message::signal(
            OBSERVER_BLOCK,
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
        )
        .with_body(vec![
            Value::Str(udisks::FILESYSTEM_INTERFACE.into()),
            Value::Array {
                element: "{sv}".into(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("MountPoints".into())),
                    Box::new(Value::Variant(Box::new(points))),
                )],
            },
            Value::Array {
                element: "s".into(),
                items: vec![],
            },
        ])
    }
    #[derive(Default)]
    struct HeldObserver {
        received: Vec<Message>,
        sent: Vec<Message>,
        serial: u32,
    }
    impl ObserverTransport for HeldObserver {
        fn receive(&mut self) -> Result<Vec<Message>> {
            Ok(std::mem::take(&mut self.received))
        }
        fn send(&mut self, mut message: Message) -> Result<u32> {
            self.serial += 1;
            message.serial = self.serial;
            self.sent.push(message);
            Ok(self.serial)
        }
        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
        fn closed(&self) -> bool {
            false
        }
    }
    fn observer_fixture() -> (Shared, Attachment) {
        let shared = shared_service(|state| state.unlocked = false);
        refresh(&shared, observer_graph(None));
        let attachment = shared.0.lock().unwrap().model.volumes[0].attachment.clone();
        (shared, attachment)
    }

    #[test]
    fn observer_state_is_readable_without_granting_a_foreign_peer_a_fence() {
        let (shared, _) = observer_fixture();
        let before = snapshot(&shared.0.lock().unwrap());
        let mut transport = HeldObserver::default();
        for (serial, sender, interface, member) in [
            (1, ":1.77", "org.seeddesk.Test.RemovableObserver", "Fence"),
            (
                2,
                ":1.77",
                "org.seeddesk.Test.RemovableObserver",
                "ReadState",
            ),
            (3, ":1.2", "org.seeddesk.Test.RemovableObserver", "Fence"),
        ] {
            let mut message = Message::call(":1.9", "/", interface, member);
            message.serial = serial;
            message.sender = Some(sender.into());
            transport.received.push(message);
        }
        MountObserver::default()
            .turn(&shared, &mut transport, ":1.2")
            .unwrap();
        assert_eq!(transport.sent.len(), 2);
        assert_eq!(transport.sent[0].reply_serial, Some(2));
        assert_eq!(transport.sent[1].reply_serial, Some(3));
        for reply in &transport.sent {
            assert!(
                matches!(&reply.body[0], crate::dbus::Value::Str(value) if value == &before.service)
            );
            assert!(
                matches!(reply.body[1], crate::dbus::Value::Uint64(value) if value == before.revision)
            );
            assert!(matches!(reply.body[3], crate::dbus::Value::Bool(false)));
        }
        assert!(!shared.0.lock().unwrap().unlocked);
        assert_eq!(snapshot(&shared.0.lock().unwrap()), before);
    }

    fn enqueue_test_ticket(shared: &Shared, attachment: &Attachment) -> Arc<MountTicket> {
        let ticket = Arc::new(MountTicket {
            service: attachment.service.clone(),
            target: MountTarget::Volume(attachment.clone()),
            path: "/media/confirmed".into(),
            state: Mutex::new(MountTicketState::default()),
        });
        shared
            .0
            .lock()
            .unwrap()
            .mount_tickets
            .push(Arc::clone(&ticket));
        ticket
    }

    #[test]
    fn unlock_waits_for_container_confirmation_and_reports_partial_success() {
        seeddesk_test_seal::seal_test!();
        let (shared, attachment) = observer_fixture();
        shared.0.lock().unwrap().model.volumes[0].state = VolumeState::Locked;
        let held = Arc::clone(&shared);
        let selected = attachment.clone();
        let (sender, reply) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            sender
                .send(unlock_volume_with(
                    &held,
                    &selected,
                    "secret",
                    0,
                    |_, _| Ok("/cleartext".into()),
                    |filesystem| {
                        assert_eq!(filesystem, "/cleartext");
                        Ok("/media/confirmed".into())
                    },
                ))
                .unwrap()
        });
        let state = wait_for_mount_ticket(&shared);
        assert!(
            matches!(&state.mount_tickets[0].target, MountTarget::Volume(found) if found == &attachment)
        );
        drop(state);
        assert!(reply.try_recv().is_err());
        fail_mount_tickets(&shared, "observer fixture refused confirmation");
        worker.join().unwrap();
        let error = reply.recv().unwrap().unwrap_err().to_string();
        assert!(error.contains("is unlocked."));
        assert!(error.contains("refused confirmation"));
        assert!(shared.0.lock().unwrap().model.volumes[0].activity.is_none());
    }

    #[test]
    fn auto_lock_deadlines_start_at_success_and_close_only_after_unmount() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        let (shared, _) = observer_fixture();
        refresh(&shared, encrypted_observer_graph(false, None));
        let attachment = shared.0.lock().unwrap().model.volumes[0].attachment.clone();
        let done = unlock_volume_with(
            &shared,
            &attachment,
            "secret",
            2,
            |_, _| {
                clock.advance(Duration::from_secs(30));
                refresh(&shared, encrypted_observer_graph(true, None));
                Ok("/cleartext".into())
            },
            |_| anyhow::bail!("fixture mount refused"),
        )
        .unwrap();
        assert!(done.opened.is_none());
        let deadline = shared.0.lock().unwrap().auto_locks[&attachment].deadline;
        assert_eq!(
            deadline,
            seeddesk_core::clock::behaviour() + Duration::from_secs(120)
        );
        refresh(
            &shared,
            encrypted_observer_graph(true, Some("/media/confirmed")),
        );
        clock.advance(Duration::from_millis(119_999));
        assert!(claim_auto_locks(
            &mut shared.0.lock().unwrap(),
            seeddesk_core::clock::behaviour()
        )
        .is_empty());
        clock.advance(Duration::from_millis(1));
        let mut claimed = claim_auto_locks(
            &mut shared.0.lock().unwrap(),
            seeddesk_core::clock::behaviour(),
        );
        assert_eq!(claimed.len(), 1);
        let (selected, addressed, _permit) = claimed.pop().unwrap();
        assert_eq!(selected, attachment);
        assert!(claim_auto_locks(
            &mut shared.0.lock().unwrap(),
            seeddesk_core::clock::behaviour()
        )
        .is_empty());
        let calls = std::cell::RefCell::new(Vec::new());
        lock_addressed_with(
            &shared,
            &attachment,
            addressed,
            |filesystem| {
                calls.borrow_mut().push(format!("unmount {filesystem}"));
                refresh(&shared, encrypted_observer_graph(true, None));
                Ok(())
            },
            |container| {
                calls.borrow_mut().push(format!("lock {container}"));
                refresh(&shared, encrypted_observer_graph(false, None));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            *calls.borrow(),
            [
                "unmount /cleartext".to_owned(),
                format!("lock {OBSERVER_BLOCK}")
            ]
        );
        assert!(shared.0.lock().unwrap().auto_locks.is_empty());
        assert_eq!(
            shared.0.lock().unwrap().model.volumes[0].state,
            VolumeState::Locked
        );
    }

    #[test]
    fn auto_lock_zero_failure_manual_lock_and_replug_leave_no_deadline() {
        seeddesk_test_seal::seal_test!();
        for scenario in ["zero", "failure", "manual", "replug"] {
            let (shared, _) = observer_fixture();
            refresh(&shared, encrypted_observer_graph(false, None));
            let attachment = shared.0.lock().unwrap().model.volumes[0].attachment.clone();
            let result = unlock_volume_with(
                &shared,
                &attachment,
                "secret",
                if scenario == "zero" { 0 } else { 1 },
                |_, _| {
                    if scenario == "failure" {
                        anyhow::bail!("wrong passphrase");
                    }
                    refresh(&shared, encrypted_observer_graph(true, None));
                    Ok("/cleartext".into())
                },
                |_| anyhow::bail!("fixture mount refused"),
            );
            assert_eq!(result.is_err(), scenario == "failure");
            if scenario == "manual" {
                refresh(&shared, encrypted_observer_graph(false, None));
            } else if scenario == "replug" {
                refresh(&shared, Objects::new());
                refresh(&shared, encrypted_observer_graph(true, None));
                assert_ne!(
                    shared.0.lock().unwrap().model.volumes[0].attachment,
                    attachment
                );
            }
            assert!(shared.0.lock().unwrap().auto_locks.is_empty(), "{scenario}");
        }
    }

    #[test]
    fn auto_lock_waits_for_operations_and_preserves_unmount_refusal() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        let (shared, _) = observer_fixture();
        refresh(&shared, encrypted_observer_graph(false, None));
        let attachment = shared.0.lock().unwrap().model.volumes[0].attachment.clone();
        unlock_volume_with(
            &shared,
            &attachment,
            "secret",
            1,
            |_, _| {
                refresh(&shared, encrypted_observer_graph(true, None));
                Ok("/cleartext".into())
            },
            |_| anyhow::bail!("fixture mount refused"),
        )
        .unwrap();
        refresh(
            &shared,
            encrypted_observer_graph(true, Some("/media/confirmed")),
        );
        clock.advance(Duration::from_secs(60));
        {
            let mut service = shared.0.lock().unwrap();
            service.model.volumes[0].activity = Some(Activity::Mounting);
            assert!(claim_auto_locks(&mut service, seeddesk_core::clock::behaviour()).is_empty());
            assert!(service.auto_locks.contains_key(&attachment));
            service.model.volumes[0].activity = None;
            OPERATIONS.store(MAX_OPERATIONS, Ordering::Release);
            assert!(claim_auto_locks(&mut service, seeddesk_core::clock::behaviour()).is_empty());
            assert!(service.auto_locks.contains_key(&attachment));
            OPERATIONS.store(0, Ordering::Release);
        }
        let (selected, addressed, _permit) = claim_auto_locks(
            &mut shared.0.lock().unwrap(),
            seeddesk_core::clock::behaviour(),
        )
        .pop()
        .unwrap();
        let error = lock_addressed_with(
            &shared,
            &selected,
            addressed,
            |_| anyhow::bail!("fixture volume is busy"),
            |_| panic!("a refused unmount must never reach lock"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("fixture volume is busy"));
        let state = shared.0.lock().unwrap();
        assert!(state.model.volumes[0]
            .failure
            .as_ref()
            .unwrap()
            .contains("fixture volume is busy"));
        assert!(state.model.volumes[0].activity.is_none());
        assert!(state.model.volumes[0].state.mounted());
    }

    fn encrypted_observer_graph(opened: bool, at: Option<&str>) -> Objects {
        let mut graph = observer_graph(at);
        let cleartext = graph[OBSERVER_BLOCK].clone();
        set_encrypted(&mut graph, OBSERVER_BLOCK);
        set_prop(
            &mut graph,
            OBSERVER_BLOCK,
            udisks::BLOCK_INTERFACE,
            "IdType",
            crate::dbus::Value::Str("crypto_LUKS".into()),
        );
        if opened {
            let mut cleartext = cleartext;
            cleartext.get_mut(udisks::BLOCK_INTERFACE).unwrap().insert(
                "CryptoBackingDevice".into(),
                crate::dbus::Value::ObjectPath(OBSERVER_BLOCK.into()),
            );
            graph.insert("/cleartext".into(), cleartext);
        }
        graph
    }

    #[track_caller]
    fn wait_for_mount_ticket(shared: &Shared) -> std::sync::MutexGuard<'_, Service> {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        let service = shared.0.lock().unwrap();
        let (service, met) = seeddesk_wait::wait_condvar_until(
            &shared.1,
            service,
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
            |service| !service.mount_tickets.is_empty(),
        );
        assert!(met, "the mount ticket never arrived");
        service
    }

    fn wait_for_image_read(shared: &Shared) {
        let revision = shared.0.lock().unwrap().revision;
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        assert!(IMAGE_VOLUME_WAITING
            .wait_until(
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                |seen| seen.is_some_and(|seen| seen >= revision)
            )
            .is_some());
    }

    #[test]
    fn unlock_confirmation_uses_the_observed_cleartext_container_and_rejection_matrix() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        clock.opt_in_watchdog(MOUNT_LOOKUP);
        for scenario in [
            "success", "unmount", "replug", "owner", "error", "timeout", "exit",
        ] {
            let (shared, _) = observer_fixture();
            refresh(&shared, encrypted_observer_graph(false, None));
            let attachment = shared.0.lock().unwrap().model.volumes[0].attachment.clone();
            let operation = Arc::clone(&shared);
            let selected = attachment.clone();
            let (sender, reply) = std::sync::mpsc::channel();
            let worker = thread::spawn(move || {
                sender
                    .send(unlock_volume_with(
                        &operation,
                        &selected,
                        "secret",
                        0,
                        |block, _| {
                            assert_eq!(block, OBSERVER_BLOCK);
                            Ok("/cleartext".into())
                        },
                        |filesystem| {
                            assert_eq!(filesystem, "/cleartext");
                            Ok("/media/confirmed".into())
                        },
                    ))
                    .unwrap();
            });
            drop(wait_for_mount_ticket(&shared));
            assert!(reply.try_recv().is_err());
            refresh(&shared, encrypted_observer_graph(true, None));
            assert!(
                reply.try_recv().is_err(),
                "cleartext publication is not mount evidence"
            );
            let mut observer = MountObserver::default();
            let mut transport = HeldObserver::default();
            observer.turn(&shared, &mut transport, ":1.2").unwrap();
            match scenario {
                "unmount" => {
                    refresh(
                        &shared,
                        encrypted_observer_graph(true, Some("/media/confirmed")),
                    );
                    refresh(&shared, encrypted_observer_graph(true, None));
                }
                "replug" => {
                    refresh(&shared, Objects::new());
                    refresh(
                        &shared,
                        encrypted_observer_graph(true, Some("/media/confirmed")),
                    );
                }
                "owner" => transport.received.push(udisks_owner_changed()),
                "error" => transport
                    .received
                    .push(failed_reply(&transport.sent[0], "lookup refused")),
                "timeout" => clock.advance(MOUNT_LOOKUP_BUDGET),
                "exit" => fail_mount_tickets(&shared, "observer exit"),
                _ => {}
            }
            if matches!(scenario, "success" | "unmount" | "replug") {
                transport.received.push(graph_reply(
                    &transport.sent[0],
                    encrypted_observer_graph(true, Some("/media/confirmed")),
                ));
            }
            if let Err(error) = observer.turn(&shared, &mut transport, ":1.2") {
                fail_mount_tickets(&shared, &udisks::explain(&error));
            }
            worker.join().unwrap();
            let result = reply.recv().unwrap();
            if scenario == "success" {
                assert_eq!(
                    result.unwrap().opened.as_deref(),
                    Some(Path::new("/media/confirmed"))
                );
                let service = shared.0.lock().unwrap();
                let volume = service
                    .model
                    .volumes
                    .iter()
                    .find(|volume| volume.attachment == attachment)
                    .unwrap();
                assert_eq!(volume.state, VolumeState::UnlockedMounted);
                assert_eq!(
                    service.model.addresses[&attachment].filesystem.as_deref(),
                    Some("/cleartext")
                );
                assert!(volume.activity.is_none());
            } else {
                assert!(
                    result.unwrap_err().to_string().contains("is unlocked."),
                    "{scenario} preserves the successful unlock"
                );
            }
            assert!(
                shared.0.lock().unwrap().mount_tickets.is_empty(),
                "{scenario} retires its fence"
            );
        }
    }

    #[test]
    fn stale_image_opening_settles_its_record_and_leaves_successors_busy() {
        seeddesk_test_seal::seal_test!();
        for scenario in ["loop", "owner", "successor", "missing-block"] {
            let (shared, source, block, identity) = image_fixture();
            refresh(&shared, image_graph(None));
            let epoch = shared.0.lock().unwrap().arrivals.service().to_owned();
            {
                let mut service = shared.0.lock().unwrap();
                if scenario == "owner" {
                    service.management = Management::Unavailable {
                        reason: "disk manager restarted".into(),
                    };
                }
                let record = service.images.get_mut(&source).unwrap();
                if scenario == "loop" {
                    record.block = Some("/replacement".into());
                }
                if scenario == "missing-block" {
                    record.block = None;
                }
                if scenario == "successor" {
                    record.identity = Arc::new(());
                    record.failure = Some("successor state".into());
                }
            }
            let result = mount_image_filesystem_with(
                &shared,
                &epoch,
                &source,
                &if scenario == "missing-block" {
                    None
                } else {
                    Some(block)
                },
                &identity,
                |_, _| panic!("a stale operation must request no mount"),
            );
            assert!(result.is_err());
            let service = shared.0.lock().unwrap();
            let record = &service.images[&source];
            if scenario == "successor" {
                assert_eq!(record.activity, Some(Activity::Mounting));
                assert_eq!(record.failure.as_deref(), Some("successor state"));
            } else {
                assert!(
                    record.activity.is_none(),
                    "{scenario} must not leave an operation busy forever"
                );
                assert!(record.failure.is_some());
                let attachment = record.attachment.clone().unwrap();
                drop(service);
                let mount = mount_image_with(
                    &shared,
                    &epoch,
                    &source,
                    || panic!("a foreign existing loop is not adopted"),
                    |_, _| panic!("no replacement mount"),
                );
                assert!(!mount
                    .unwrap_err()
                    .to_string()
                    .contains("already being worked on"));
                let close = unmount_image(&shared, &attachment);
                assert!(!close
                    .unwrap_err()
                    .to_string()
                    .contains("already being worked on"));
            }
        }
    }

    #[test]
    fn busy_holder_queries_require_exact_refusals_and_own_cancellation_and_late_results() {
        seeddesk_test_seal::seal_test!();
        let (shared, volume) = observer_fixture();
        let mut graph = observer_graph(Some("/media/fixture"));
        graph
            .get_mut(OBSERVER_BLOCK)
            .unwrap()
            .get_mut(udisks::BLOCK_INTERFACE)
            .unwrap()
            .insert(
                "DeviceNumber".into(),
                crate::dbus::Value::Uint64(libc::makedev(8, 1)),
            );
        refresh(&shared, graph);
        assert!(
            inspect_holders_with(&shared, &volume, 1, |_, _| panic!("no busy refusal"))
                .error
                .is_some()
        );
        assert!(safe_unmount_with(&shared, OBSERVER_BLOCK, || anyhow::bail!(
            "org.freedesktop.UDisks2.Error.NotAuthorized"
        ))
        .is_err());
        assert!(reply(&shared.0.lock().unwrap()).busy_volumes.is_empty());
        assert!(safe_unmount_with(&shared, OBSERVER_BLOCK, || anyhow::bail!(
            "org.freedesktop.UDisks2.Error.DeviceBusy"
        ))
        .is_err());
        let state = reply(&shared.0.lock().unwrap());
        assert_eq!(state.busy_volumes, vec![volume.clone()]);
        assert_eq!(state.next_holder_query, 1);
        let outcome = inspect_holders_with(&shared, &volume, 1, |held, cancellation| {
            assert_eq!(held.device, libc::makedev(8, 1));
            assert!(!cancellation.load(Ordering::Acquire));
            let mut foreign = volume.clone();
            foreign.arrival += 1;
            handle(
                &shared,
                Request::CancelHolderInspection {
                    volume: foreign,
                    query: 1,
                },
            );
            handle(
                &shared,
                Request::CancelHolderInspection {
                    volume: volume.clone(),
                    query: 2,
                },
            );
            assert!(!cancellation.load(Ordering::Acquire));
            assert!(inspect_holders_with(&shared, &volume, 2, |_, _| panic!(
                "one active scan only"
            ))
            .error
            .is_some());
            handle(
                &shared,
                Request::CancelHolderInspection {
                    volume: volume.clone(),
                    query: 1,
                },
            );
            assert!(cancellation.load(Ordering::Acquire));
            Ok(wire::HolderInspection {
                volume: volume.clone(),
                query: 1,
                holders: Vec::new(),
                visibility: wire::HolderVisibility::Partial {
                    reason: "fixture partial visibility".into(),
                },
                inspected_processes: 0,
                inspected_descriptors: 0,
            })
        });
        assert!(outcome.error.is_none());
        assert_eq!(
            outcome.holders.unwrap().visibility,
            wire::HolderVisibility::Cancelled
        );
        assert_eq!(outcome.next_holder_query, 2);
        assert!(shared.0.lock().unwrap().holder_scan.is_none());
        assert!(
            handle(&shared, Request::List).holders.is_none(),
            "results belong only to the requesting window"
        );
        assert!(
            inspect_holders_with(&shared, &volume, 1, |_, _| panic!("query cannot be reused"))
                .error
                .is_some()
        );
        let late = inspect_holders_with(&shared, &volume, 2, |_, _| {
            refresh(&shared, Objects::new());
            Ok(wire::HolderInspection {
                volume: volume.clone(),
                query: 2,
                holders: Vec::new(),
                visibility: wire::HolderVisibility::Cancelled,
                inspected_processes: 0,
                inspected_descriptors: 0,
            })
        });
        assert!(late.holders.is_none());
        assert!(late.error.unwrap().contains("volume changed"));
        assert!(late.busy_volumes.is_empty());
        assert!(shared.0.lock().unwrap().holder_scan.is_none());
    }

    #[test]
    fn image_aliases_keep_the_selected_label_but_reuse_only_the_opened_file_and_returned_loop() {
        seeddesk_test_seal::seal_test!();
        for parent_alias in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let real = directory.path().join("real");
            fs::create_dir(&real).unwrap();
            let backing = real.join("disk.img");
            seeddesk_atomic_file::write(&backing, b"fixture image").unwrap();
            let alias = directory.path().join("selected");
            std::os::unix::fs::symlink(if parent_alias { &real } else { &backing }, &alias)
                .unwrap();
            let selected = if parent_alias {
                alias.join("disk.img")
            } else {
                alias
            };
            let file = fs::File::open(&selected).unwrap();
            let source = opened_image_source(&file, &selected).unwrap();
            assert_eq!(source.backing, backing);
            let shared = wrap_service(service(directory.path().into()));
            let epoch = shared.0.lock().unwrap().arrivals.service().to_owned();
            let mut graph = image_graph(Some("/media/alias-image"));
            {
                use std::os::unix::ffi::OsStrExt;
                set_prop(
                    &mut graph,
                    OBSERVER_BLOCK,
                    udisks::LOOP_INTERFACE,
                    "BackingFile",
                    ay(backing.as_os_str().as_bytes()),
                );
            }
            let done = mount_image_source_with(
                &shared,
                &epoch,
                &source,
                || {
                    refresh(&shared, graph);
                    Ok(OBSERVER_BLOCK.into())
                },
                |_, _| panic!("the observed filesystem is already mounted"),
            )
            .unwrap();
            assert_eq!(
                done.opened.as_deref(),
                Some(Path::new("/media/alias-image"))
            );
            let image = {
                let state = shared.0.lock().unwrap();
                let published = images(&state).remove(0);
                assert_eq!(published.path, selected);
                assert!(!state.images.contains_key(&selected));
                assert_eq!(state.images[&backing].file_identity, source.file_identity);
                published.attachment.unwrap()
            };
            assert_eq!(done.opened_image.as_ref(), Some(&image));
            let real_source = opened_image_source(&file, &backing).unwrap();
            assert!(mount_image_source_with(
                &shared,
                &epoch,
                &real_source,
                || panic!("real-path reopen reuses the owned loop"),
                |_, _| panic!("no mount")
            )
            .unwrap()
            .opened
            .is_some());
            let changed = ImageSource {
                file_identity: Some((0, 0)),
                ..real_source
            };
            assert!(mount_image_source_with(
                &shared,
                &epoch,
                &changed,
                || panic!("a replaced source is refused"),
                |_, _| panic!("no mount")
            )
            .unwrap_err()
            .to_string()
            .contains("file has changed"));
            refresh(&shared, Objects::new());
            assert!(unmount_image(&shared, &image)
                .unwrap()
                .message
                .unwrap()
                .contains("already closed"));
            assert!(shared.0.lock().unwrap().images.is_empty());
        }
    }

    #[test]
    fn image_setup_and_owned_remount_wait_for_separate_observer_publications() {
        seeddesk_test_seal::seal_test!();
        let shared = wrap_service(test_service());
        let source = PathBuf::from("/tmp/fenced.iso");
        let epoch = shared.0.lock().unwrap().arrivals.service().to_owned();
        for remount in [false, true] {
            if remount {
                let mut loop_only = image_graph(None);
                loop_only
                    .get_mut(OBSERVER_BLOCK)
                    .unwrap()
                    .remove(udisks::FILESYSTEM_INTERFACE);
                refresh(&shared, loop_only);
            }
            IMAGE_VOLUME_WAITING.update(|revision| *revision = None);
            let operation = Arc::clone(&shared);
            let selected = source.clone();
            let admitted = epoch.clone();
            let (sender, reply) = std::sync::mpsc::channel();
            let (mounted, requested) = std::sync::mpsc::channel();
            let worker = thread::spawn(move || {
                sender
                    .send(mount_image_with(
                        &operation,
                        &admitted,
                        &selected,
                        || {
                            assert!(!remount, "an owned remount must reuse its loop");
                            Ok(OBSERVER_BLOCK.into())
                        },
                        |filesystem, asker| {
                            assert_eq!(asker, udisks::Asker::APerson);
                            mounted.send(filesystem.to_owned()).unwrap();
                            Ok("/media/confirmed".into())
                        },
                    ))
                    .unwrap();
            });
            wait_for_image_read(&shared);
            assert!(reply.try_recv().is_err());
            let mut loop_only = image_graph(None);
            loop_only
                .get_mut(OBSERVER_BLOCK)
                .unwrap()
                .remove(udisks::FILESYSTEM_INTERFACE);
            refresh(&shared, loop_only);
            wait_for_image_read(&shared);
            assert!(
                requested.try_recv().is_err(),
                "a loop by itself offers no filesystem to mount"
            );
            refresh(&shared, image_graph(None));
            assert_eq!(requested.recv().unwrap(), OBSERVER_BLOCK);
            drop(wait_for_mount_ticket(&shared));
            assert!(
                reply.try_recv().is_err(),
                "a mount method reply cannot yet open a folder"
            );
            let mut observer = MountObserver::default();
            let mut transport = HeldObserver::default();
            observer.turn(&shared, &mut transport, ":1.2").unwrap();
            transport.received.push(graph_reply(
                &transport.sent[0],
                image_graph(Some("/media/confirmed")),
            ));
            observer.turn(&shared, &mut transport, ":1.2").unwrap();
            worker.join().unwrap();
            assert_eq!(
                reply.recv().unwrap().unwrap().opened.as_deref(),
                Some(Path::new("/media/confirmed"))
            );
            let service = shared.0.lock().unwrap();
            assert!(service.images[&source].activity.is_none());
            assert!(service.mount_tickets.is_empty());
            assert_eq!(
                service.model.volumes[0].image_source.as_deref(),
                Some(source.as_path())
            );
        }
    }

    fn image_graph(at: Option<&str>) -> Objects {
        use crate::dbus::Value;
        let mut objects = observer_graph(at);
        set_prop(
            &mut objects,
            OBSERVER_BLOCK,
            udisks::BLOCK_INTERFACE,
            "Drive",
            Value::ObjectPath("/".into()),
        );
        set_prop(
            &mut objects,
            OBSERVER_BLOCK,
            udisks::BLOCK_INTERFACE,
            "HintSystem",
            Value::Bool(true),
        );
        objects.get_mut(OBSERVER_BLOCK).unwrap().insert(
            udisks::LOOP_INTERFACE.into(),
            BTreeMap::from([("BackingFile".into(), ay(b"/tmp/fenced.iso"))]),
        );
        objects
    }
    fn image_graph_of(source: &str, at: Option<&str>) -> Objects {
        let mut objects = image_graph(at);
        objects.get_mut(OBSERVER_BLOCK).unwrap().insert(
            udisks::LOOP_INTERFACE.into(),
            BTreeMap::from([("BackingFile".into(), ay(source.as_bytes()))]),
        );
        objects
    }
    #[track_caller]
    fn image_fixture() -> (Shared, PathBuf, String, Arc<()>) {
        image_fixture_of("/tmp/fenced.iso")
    }
    #[track_caller]
    fn image_fixture_of(source: &str) -> (Shared, PathBuf, String, Arc<()>) {
        let (shared, _) = observer_fixture();
        let identity = Arc::new(());
        let source = PathBuf::from(source);
        shared.0.lock().unwrap().images.insert(
            source.clone(),
            test_image_record(
                Arc::clone(&identity),
                None,
                Some(OBSERVER_BLOCK),
                Some(Activity::Mounting),
            ),
        );
        (shared, source, OBSERVER_BLOCK.into(), identity)
    }
    #[track_caller]
    fn image_ticket_fixture() -> (Shared, Arc<MountTicket>) {
        let (shared, source, block, identity) = image_fixture();
        let ticket = Arc::new(MountTicket {
            service: shared.0.lock().unwrap().arrivals.service().into(),
            target: MountTarget::Image {
                source,
                block: block.clone(),
                identity,
                filesystem: block,
            },
            path: "/media/confirmed".into(),
            state: Mutex::new(MountTicketState::default()),
        });
        shared
            .0
            .lock()
            .unwrap()
            .mount_tickets
            .push(Arc::clone(&ticket));
        (shared, ticket)
    }
    #[test]
    fn an_explicit_owned_image_mount_uses_the_fence_despite_its_system_hint() {
        seeddesk_test_seal::seal_test!();
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Case {
            Owned,
            Unowned,
            Replaced,
            Automatic,
            PhysicalSystem,
            SystemImage,
        }
        for case in [
            Case::Owned,
            Case::Unowned,
            Case::Replaced,
            Case::Automatic,
            Case::PhysicalSystem,
            Case::SystemImage,
        ] {
            let (shared, source, _, _) = image_fixture();
            let graph = if case == Case::PhysicalSystem {
                let mut graph = observer_graph(None);
                set_prop(
                    &mut graph,
                    OBSERVER_BLOCK,
                    udisks::BLOCK_INTERFACE,
                    "HintSystem",
                    crate::dbus::Value::Bool(true),
                );
                graph
            } else {
                image_graph((case == Case::SystemImage).then_some("/"))
            };
            refresh(&shared, graph);
            {
                let mut service = shared.0.lock().unwrap();
                if case == Case::Unowned {
                    service.images.remove(&source);
                } else if case == Case::Replaced {
                    service.images.get_mut(&source).unwrap().block = Some("/replacement".into());
                }
                assert!(
                    !service.model.volumes[0].eligible,
                    "ordinary volume eligibility is unchanged"
                );
            }
            let attachment = shared.0.lock().unwrap().model.volumes[0].attachment.clone();
            let mut called = false;
            let asker = if case == Case::Automatic {
                udisks::Asker::TheSession
            } else {
                udisks::Asker::APerson
            };
            let result = mount_volume_with(&shared, &attachment, asker, |filesystem, _| {
                called = true;
                assert_eq!(filesystem, OBSERVER_BLOCK);
                refresh(&shared, image_graph(Some("/media/confirmed")));
                Ok(PathBuf::from("/media/confirmed"))
            });
            if case == Case::Owned {
                assert!(called);
                assert_eq!(
                    result.unwrap().opened.as_deref(),
                    Some(Path::new("/media/confirmed"))
                );
                let service = shared.0.lock().unwrap();
                assert_eq!(
                    service.model.volumes[0].mount_point.as_deref(),
                    Some(Path::new("/media/confirmed")),
                    "opening requires observed mount evidence"
                );
            } else {
                assert!(
                    !called,
                    "unowned, replaced, automatic and system mounts remain refused: {case:?}"
                );
                assert!(result.unwrap_err().to_string().contains("own arrangement"));
            }
        }
    }
    #[test]
    fn image_mount_tickets_wait_for_owned_loop_and_mount_evidence_and_refuse_replacements() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        clock.opt_in_watchdog(MOUNT_LOOKUP);
        for scenario in [
            "success", "record", "loop", "error", "timeout", "exit", "unmount", "replug", "owner",
        ] {
            let (shared, ticket) = image_ticket_fixture();
            let mut observer = MountObserver::default();
            let mut transport = HeldObserver::default();
            observer.turn(&shared, &mut transport, ":1.2").unwrap();
            assert!(
                ticket.state.lock().unwrap().result.is_none(),
                "an unobserved loop stays pending"
            );
            refresh(&shared, image_graph(None));
            settle_mount_tickets(&shared, None);
            assert!(
                ticket.state.lock().unwrap().result.is_none(),
                "filesystem publication alone does not open a directory"
            );
            match scenario {
                "replug" => {
                    refresh(&shared, Objects::new());
                    refresh(&shared, image_graph(Some("/media/confirmed")));
                }
                "owner" => transport.received.push(udisks_owner_changed()),
                "record" => {
                    shared
                        .0
                        .lock()
                        .unwrap()
                        .images
                        .get_mut(Path::new("/tmp/fenced.iso"))
                        .unwrap()
                        .identity = Arc::new(())
                }
                "loop" => {
                    shared
                        .0
                        .lock()
                        .unwrap()
                        .images
                        .get_mut(Path::new("/tmp/fenced.iso"))
                        .unwrap()
                        .block = Some("/replacement".into())
                }
                "error" => transport
                    .received
                    .push(failed_reply(&transport.sent[0], "lookup refused")),
                "timeout" => clock.advance(MOUNT_LOOKUP_BUDGET),
                "exit" => fail_mount_tickets(&shared, "observer exit"),
                "unmount" => {
                    refresh(&shared, image_graph(Some("/media/confirmed")));
                    refresh(&shared, image_graph(None));
                }
                _ => {}
            }
            if !matches!(scenario, "error" | "timeout" | "exit") {
                transport.received.push(graph_reply(
                    &transport.sent[0],
                    image_graph(Some("/media/confirmed")),
                ));
            }
            if let Err(error) = observer.turn(&shared, &mut transport, ":1.2") {
                fail_mount_tickets(&shared, &udisks::explain(&error));
            }
            let result = ticket.state.lock().unwrap().result.clone().unwrap();
            assert_eq!(
                result.is_ok(),
                scenario == "success",
                "{scenario}: {result:?}"
            );
        }
    }

    fn partition_image_graph(at: Option<&str>) -> Objects {
        use crate::dbus::Value;
        let mut graph = image_graph(None);
        let mut child = graph[OBSERVER_BLOCK].clone();
        child.remove(udisks::LOOP_INTERFACE);
        graph
            .get_mut(OBSERVER_BLOCK)
            .unwrap()
            .remove(udisks::FILESYSTEM_INTERFACE);
        graph.get_mut(OBSERVER_BLOCK).unwrap().insert(
            udisks::PARTITION_TABLE_INTERFACE.into(),
            BTreeMap::from([(
                "Partitions".into(),
                Value::Array {
                    element: "o".into(),
                    items: vec![
                        Value::ObjectPath("/child-ten".into()),
                        Value::ObjectPath("/child-two".into()),
                    ],
                },
            )]),
        );
        for (path, number) in [("/child-ten", 2), ("/child-two", 1)] {
            let mut interfaces = child.clone();
            interfaces
                .get_mut(udisks::BLOCK_INTERFACE)
                .unwrap()
                .insert("IdUUID".into(), Value::Str(format!("IMAGE-{number}")));
            interfaces.insert(
                udisks::PARTITION_INTERFACE.into(),
                BTreeMap::from([
                    ("Table".into(), Value::ObjectPath(OBSERVER_BLOCK.into())),
                    ("Number".into(), Value::Uint64(number)),
                ]),
            );
            if let Some(at) = at {
                let target = format!("{at}{number}");
                interfaces
                    .get_mut(udisks::FILESYSTEM_INTERFACE)
                    .unwrap()
                    .insert("MountPoints".into(), mount_points(&[&target]));
            }
            graph.insert(path.into(), interfaces);
        }
        graph
    }

    #[test]
    fn image_selection_waits_for_every_model_address_and_expires_on_the_manual_clock() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        clock.opt_in_watchdog(MOUNT_LOOKUP);
        for encrypted in [false, true] {
            for expire in [false, true] {
                let (shared, source, block, identity) = image_fixture();
                let mut graph = partition_image_graph(None);
                if encrypted {
                    set_encrypted(&mut graph, "/child-ten");
                }
                refresh(&shared, graph.clone());
                {
                    let mut service = shared.0.lock().unwrap();
                    let attachment = service
                        .model
                        .addresses
                        .iter()
                        .find(|(_, address)| address.block == "/child-ten")
                        .unwrap()
                        .0
                        .clone();
                    service.model.addresses.remove(&attachment);
                    service
                        .model
                        .volumes
                        .retain(|volume| volume.attachment != attachment);
                    advance_revision(&mut service);
                }
                IMAGE_VOLUME_WAITING.update(|revision| *revision = None);
                let epoch = shared.0.lock().unwrap().arrivals.service().to_owned();
                let operation = Arc::clone(&shared);
                let selected = source.clone();
                let (sender, reply) = std::sync::mpsc::channel();
                let worker = thread::spawn(move || {
                    sender
                        .send(mount_image_volumes_with(
                            &operation,
                            &epoch,
                            &selected,
                            &block,
                            &identity,
                            |_, _| panic!("no mount method precedes complete model publication"),
                        ))
                        .unwrap()
                });
                wait_for_image_read(&shared);
                assert!(
                    reply.try_recv().is_err(),
                    "a complete graph without all model addresses stays pending"
                );
                if expire {
                    clock.advance(MOUNT_LOOKUP_BUDGET);
                    shared.1.notify_all();
                } else {
                    let mut published = partition_image_graph(Some("/media/image"));
                    if encrypted {
                        set_encrypted(&mut published, "/child-ten");
                    }
                    refresh(&shared, published);
                }
                worker.join().unwrap();
                let result = reply.recv().unwrap();
                if expire {
                    assert!(result.unwrap_err().to_string().contains(
                        "could not finish reading which filesystems it holds, so none was opened"
                    ));
                } else {
                    assert_eq!(
                        result.unwrap().opened.as_deref(),
                        Some(Path::new("/media/image1"))
                    );
                }
                let service = shared.0.lock().unwrap();
                assert!(service.images[&source].activity.is_none());
                assert_eq!(service.images[&source].failure.is_some(), expire);
                assert!(service.mount_tickets.is_empty());
            }
        }
    }

    #[test]
    fn image_empty_encrypted_and_mount_refusal_outcomes_keep_their_decided_sentences() {
        seeddesk_test_seal::seal_test!();
        for kind in ["empty", "encrypted", "refusal"] {
            let (shared, source, block, identity) = image_fixture();
            let mut graph = partition_image_graph(None);
            if kind == "empty" {
                graph.remove("/child-two");
                graph.remove("/child-ten");
                set_prop(
                    &mut graph,
                    OBSERVER_BLOCK,
                    udisks::PARTITION_TABLE_INTERFACE,
                    "Partitions",
                    crate::dbus::Value::Array {
                        element: "o".into(),
                        items: Vec::new(),
                    },
                );
            } else if kind == "encrypted" {
                for child in ["/child-two", "/child-ten"] {
                    set_encrypted(&mut graph, child);
                }
            }
            refresh(&shared, graph);
            let epoch = shared.0.lock().unwrap().arrivals.service().to_owned();
            let mut calls = Vec::new();
            let error = mount_image_volumes_with(
                &shared,
                &epoch,
                &source,
                &block,
                &identity,
                |filesystem, _| {
                    assert_eq!(kind, "refusal");
                    calls.push(filesystem.to_owned());
                    bail!("Fixture busy.")
                },
            )
            .unwrap_err()
            .to_string();
            assert_eq!(error, match kind {
                "empty" => "fenced.iso is attached read-only, but SeedDesk found no filesystem in it that it can open. Use Unmount image to release it.",
                "encrypted" => "fenced.iso is attached read-only. Its filesystem is encrypted: unlock it in File Explorer's Devices list to open it.",
                _ => "fenced.iso was opened as a device, but the filesystem inside it could not be mounted: Fixture busy. Use Unmount image to release it.",
            });
            assert_eq!(calls.len(), usize::from(kind == "refusal"));
            assert!(shared.0.lock().unwrap().images[&source].activity.is_none());
            if kind == "refusal" {
                let mut retried = Vec::new();
                let done = mount_image_with(
                    &shared,
                    &epoch,
                    &source,
                    || panic!("retry reuses its owned loop"),
                    |filesystem, _| {
                        retried.push(filesystem.to_owned());
                        refresh(&shared, partition_image_graph(Some("/media/image")));
                        Ok(if filesystem == "/child-two" {
                            "/media/image1"
                        } else {
                            "/media/image2"
                        }
                        .into())
                    },
                )
                .unwrap();
                assert_eq!(retried.first().map(String::as_str), Some("/child-two"));
                assert!(!retried.iter().any(|block| block == OBSERVER_BLOCK));
                assert_eq!(done.opened.as_deref(), Some(Path::new("/media/image1")));
            }
        }
    }

    #[test]
    fn an_opened_image_names_hidden_characters_in_its_file_name_and_folder() {
        seeddesk_test_seal::seal_test!();
        let name = "/tmp/fen\u{202E}ced.iso";
        let folder = "/media/fixture\u{2028}label";
        let (shared, source, block, identity) = image_fixture_of(name);
        refresh(&shared, image_graph_of(name, None));
        let epoch = shared.0.lock().unwrap().arrivals.service().to_owned();
        let done = mount_image_volumes_with(&shared, &epoch, &source, &block, &identity, |_, _| {
            refresh(&shared, image_graph_of(name, Some(folder)));
            Ok(folder.into())
        })
        .unwrap();
        assert_eq!(
            done.message.as_deref(),
            Some("Opened fen\\u{202e}ced.iso read-only at /media/fixture\\u{2028}label.")
        );
        assert_eq!(done.opened.as_deref(), Some(Path::new(folder)));
    }

    #[test]
    fn an_image_that_changed_while_it_opened_says_once_that_it_is_open() {
        seeddesk_test_seal::seal_test!();
        for (name, shown) in [
            ("/tmp/fen\u{202E}ced.iso", "fen\\u{202e}ced.iso is open."),
            ("/tmp/ fenced.iso", " fenced.iso is open."),
        ] {
            let (shared, source, block, identity) = image_fixture_of(name);
            refresh(&shared, image_graph_of(name, None));
            let epoch = shared.0.lock().unwrap().arrivals.service().to_owned();
            let failure =
                mount_image_volumes_with(&shared, &epoch, &source, &block, &identity, |_, _| {
                    refresh(&shared, image_graph_of(name, Some("/media/fixture")));
                    // A successor takes the record over once the mount is made.
                    shared
                        .0
                        .lock()
                        .unwrap()
                        .images
                        .get_mut(&source)
                        .unwrap()
                        .identity = Arc::new(());
                    Ok("/media/fixture".into())
                })
                .unwrap_err()
                .to_string();
            assert!(failure.starts_with(shown), "{failure}");
            assert_eq!(failure.matches("is open.").count(), 1, "{failure}");
        }
    }

    #[test]
    fn partitioned_images_mount_and_retire_every_filesystem_in_number_order() {
        seeddesk_test_seal::seal_test!();
        let (shared, source, block, identity) = image_fixture();
        refresh(&shared, partition_image_graph(None));
        let epoch = shared.0.lock().unwrap().arrivals.service().to_owned();
        let mut called = Vec::new();
        let done = mount_image_volumes_with(
            &shared,
            &epoch,
            &source,
            &block,
            &identity,
            |filesystem, _| {
                called.push(filesystem.to_owned());
                let number = if filesystem == "/child-two" { 1 } else { 2 };
                let mut graph = partition_image_graph(Some("/media/image"));
                if number == 1 {
                    set_prop(
                        &mut graph,
                        "/child-ten",
                        udisks::FILESYSTEM_INTERFACE,
                        "MountPoints",
                        mount_points(&[]),
                    );
                }
                refresh(&shared, graph);
                Ok(format!("/media/image{number}").into())
            },
        )
        .unwrap();
        assert_eq!(called, vec!["/child-two", "/child-ten"]);
        assert_eq!(done.opened.as_deref(), Some(Path::new("/media/image1")));
        assert!(done
            .message
            .unwrap()
            .contains("other 1 filesystem is mounted"));
        let service = shared.0.lock().unwrap();
        let attachment = service.images[&source].attachment.clone().unwrap();
        let filesystems = image_retirement_plan(&service, &block).unwrap();
        assert_eq!(
            images(&service)[0].mount_point.as_deref(),
            Some(Path::new("/media/image1"))
        );
        drop(service);
        let calls = std::cell::RefCell::new(Vec::new());
        retire_image_filesystems_with(
            &shared,
            &ImageRetirement {
                path: &source,
                image: &attachment,
                identity: &identity,
                block: &block,
            },
            filesystems.clone(),
            |filesystem| {
                calls.borrow_mut().push(filesystem.to_owned());
                Ok(())
            },
            |_| panic!("no encrypted container"),
            |block| {
                calls.borrow_mut().push(block.to_owned());
                refresh(&shared, Objects::new());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            *calls.borrow(),
            vec!["/child-two", "/child-ten", OBSERVER_BLOCK]
        );
        finish_image_retirement(&shared, &source, &attachment, &identity, Ok(())).unwrap();
        assert!(
            !shared.0.lock().unwrap().images.contains_key(&source),
            "successful retirement removes the exact owned image record"
        );
        refresh(&shared, partition_image_graph(Some("/media/image")));
        let attachment = shared.0.lock().unwrap().model.loops[&source].drive.clone();
        shared.0.lock().unwrap().images.insert(
            source.clone(),
            test_image_record(
                Arc::clone(&identity),
                Some(attachment.clone()),
                Some(&block),
                Some(Activity::Unmounting),
            ),
        );
        calls.borrow_mut().clear();
        let failure = retire_image_filesystems_with(
            &shared,
            &ImageRetirement {
                path: &source,
                image: &attachment,
                identity: &identity,
                block: &block,
            },
            filesystems,
            |filesystem| {
                calls.borrow_mut().push(filesystem.to_owned());
                if filesystem == "/child-ten" {
                    bail!("fixture busy")
                }
                Ok(())
            },
            |_| panic!("no encrypted container"),
            |_| panic!("a refused filesystem must prevent loop deletion"),
        )
        .unwrap_err();
        assert!(failure.to_string().contains("Unmounted"));
        assert!(failure.to_string().contains("fixture busy"));
        let reported =
            finish_image_retirement(&shared, &source, &attachment, &identity, Err(failure))
                .unwrap_err();
        assert!(!reported.to_string().contains(".. The image"));
        let service = shared.0.lock().unwrap();
        assert!(service.images[&source].activity.is_none());
        assert!(service.images[&source]
            .failure
            .as_ref()
            .unwrap()
            .contains("fixture busy"));
        assert!(service.model.loops.contains_key(&source));
        assert!(service.images.contains_key(&source));
    }
    fn nested_encrypted_image_graph() -> Objects {
        use crate::dbus::Value;
        let mut graph = image_graph(Some("/media/encrypted-image"));
        let child = graph[OBSERVER_BLOCK].clone();
        set_encrypted(&mut graph, OBSERVER_BLOCK);
        for (object, backing, encrypted) in [
            ("/clear-one", OBSERVER_BLOCK, true),
            ("/clear-two", "/clear-one", false),
        ] {
            let mut interfaces = child.clone();
            interfaces.remove(udisks::LOOP_INTERFACE);
            let block = interfaces.get_mut(udisks::BLOCK_INTERFACE).unwrap();
            block.insert(
                "CryptoBackingDevice".into(),
                Value::ObjectPath(backing.into()),
            );
            block.insert("IdUUID".into(), Value::Str(object.into()));
            graph.insert(object.into(), interfaces);
            if encrypted {
                set_encrypted(&mut graph, object);
            }
        }
        graph
    }

    #[test]
    fn encrypted_image_close_orders_layers_and_waits_for_actual_retirement_with_partial_failures() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        clock.opt_in_watchdog(IMAGE_DETACH);
        for scenario in [
            "retired",
            "timeout",
            "owner",
            "replacement",
            "unmount",
            "lock",
            "delete",
        ] {
            let (shared, source, block, identity) = image_fixture();
            refresh(&shared, nested_encrypted_image_graph());
            let image = {
                let mut service = shared.0.lock().unwrap();
                let record = service.images.get_mut(&source).unwrap();
                record.activity = Some(Activity::Unmounting);
                record.attachment.clone().unwrap()
            };
            let plan = image_retirement_plan(&shared.0.lock().unwrap(), &block).unwrap();
            assert_eq!(
                plan.iter()
                    .map(|step| (&*step.object, step.action))
                    .collect::<Vec<_>>(),
                vec![
                    ("/clear-two", udisks::ImageReleaseAction::Unmount),
                    ("/clear-one", udisks::ImageReleaseAction::Lock),
                    (OBSERVER_BLOCK, udisks::ImageReleaseAction::Lock),
                ]
            );
            IMAGE_RETIREMENT_WAITING.update(|revision| *revision = None);
            let held = Arc::clone(&shared);
            let selected = source.clone();
            let owned = image.clone();
            let retained = Arc::clone(&identity);
            let (sender, reply) = std::sync::mpsc::channel();
            let worker = thread::spawn(move || {
                let calls = std::cell::RefCell::new(Vec::new());
                let attempt = retire_image_filesystems_with(
                    &held,
                    &ImageRetirement {
                        path: &selected,
                        image: &owned,
                        identity: &retained,
                        block: &block,
                    },
                    plan,
                    |object| {
                        calls.borrow_mut().push(format!("unmount {object}"));
                        if scenario == "unmount" {
                            bail!("fixture filesystem busy");
                        }
                        Ok(())
                    },
                    |object| {
                        calls.borrow_mut().push(format!("lock {object}"));
                        if scenario == "lock" {
                            bail!("fixture container busy");
                        }
                        Ok(())
                    },
                    |object| {
                        calls.borrow_mut().push(format!("delete {object}"));
                        if scenario == "delete" {
                            bail!("fixture delete refused");
                        }
                        Ok(())
                    },
                );
                let outcome = finish_image_retirement(&held, &selected, &owned, &retained, attempt);
                sender.send((outcome, calls.into_inner())).unwrap();
            });
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
            if matches!(scenario, "retired" | "timeout" | "owner" | "replacement") {
                assert!(IMAGE_RETIREMENT_WAITING
                    .wait_until(
                        &|| seeddesk_test_seal::hang_guard::remaining(deadline),
                        Option::is_some
                    )
                    .is_some());
                assert!(
                    reply.try_recv().is_err(),
                    "Delete acknowledgement is not Closed"
                );
                assert!(shared.0.lock().unwrap().images.contains_key(&source));
                match scenario {
                    "retired" => refresh(&shared, Objects::new()),
                    "timeout" => {
                        clock.advance(IMAGE_DETACH_BUDGET);
                        shared.1.notify_all();
                    }
                    "owner" => {
                        shared.0.lock().unwrap().management = Management::Unavailable {
                            reason: "fixture owner changed".into(),
                        };
                        shared.1.notify_all();
                    }
                    "replacement" => {
                        shared
                            .0
                            .lock()
                            .unwrap()
                            .model
                            .loops
                            .get_mut(&source)
                            .unwrap()
                            .block = "/replacement".into();
                        shared.1.notify_all();
                    }
                    _ => unreachable!(),
                }
            }
            let (outcome, calls) = reply
                .recv_timeout(seeddesk_test_seal::hang_guard::remaining(deadline).unwrap())
                .unwrap();
            worker.join().unwrap();
            assert_eq!(calls[0], "unmount /clear-two");
            if scenario != "unmount" {
                assert_eq!(calls[1], "lock /clear-one");
            }
            if !matches!(scenario, "unmount" | "lock") {
                assert_eq!(calls[2], format!("lock {OBSERVER_BLOCK}"));
                assert_eq!(calls[3], format!("delete {OBSERVER_BLOCK}"));
            }
            let service = shared.0.lock().unwrap();
            if scenario == "retired" {
                assert!(outcome.unwrap().message.unwrap().starts_with("Closed "));
                assert!(!service.images.contains_key(&source));
            } else {
                let error = outcome.unwrap_err().to_string();
                if scenario != "unmount" {
                    assert!(error.contains("Unmounted"));
                }
                if scenario == "timeout" {
                    assert!(error.contains("still attached"));
                }
                let record = &service.images[&source];
                assert_eq!(record.attachment.as_ref(), Some(&image));
                assert!(record.activity.is_none());
                assert_eq!(record.failure.as_deref(), Some(error.as_str()));
            }
        }
    }

    #[test]
    fn image_retirement_keeps_completed_steps_when_the_loop_changes() {
        seeddesk_test_seal::seal_test!();
        let (shared, source, block, identity) = image_fixture();
        refresh(&shared, partition_image_graph(Some("/media/image")));
        let service = shared.0.lock().unwrap();
        let image = service.images[&source].attachment.clone().unwrap();
        let filesystems = image_retirement_plan(&service, &block).unwrap();
        drop(service);
        let mut completed = Vec::new();
        let attempt = retire_image_filesystems_with(
            &shared,
            &ImageRetirement {
                path: &source,
                image: &image,
                identity: &identity,
                block: &block,
            },
            filesystems,
            |filesystem| {
                completed.push(filesystem.to_owned());
                shared
                    .0
                    .lock()
                    .unwrap()
                    .images
                    .get_mut(&source)
                    .unwrap()
                    .block = Some("/replacement".into());
                Ok(())
            },
            |_| panic!("no encrypted container"),
            |_| panic!("a changed loop prevents deletion"),
        );
        assert_eq!(completed, vec!["/child-two"]);
        let reason = finish_image_retirement(&shared, &source, &image, &identity, attempt)
            .unwrap_err()
            .to_string();
        assert!(reason.starts_with("Unmounted "));
        assert!(reason.ends_with(CONNECTION_CHANGED));
        let service = shared.0.lock().unwrap();
        assert_eq!(
            service.images[&source].failure.as_deref(),
            Some(reason.as_str())
        );
        assert!(service.images[&source].activity.is_none());
    }

    #[test]
    fn same_uuid_image_filesystems_finish_with_an_observed_refusal() {
        seeddesk_test_seal::seal_test!();
        fn graph(mounted: bool) -> Objects {
            let mut graph = partition_image_graph(mounted.then_some("/media/image"));
            for path in ["/child-ten", "/child-two"] {
                set_prop(
                    &mut graph,
                    path,
                    udisks::BLOCK_INTERFACE,
                    "IdUUID",
                    crate::dbus::Value::Str("SAME-UUID".into()),
                );
            }
            // Only the requested first partition has actually been mounted.
            set_prop(
                &mut graph,
                "/child-ten",
                udisks::FILESYSTEM_INTERFACE,
                "MountPoints",
                mount_points(&[]),
            );
            graph
        }
        let (shared, source, block, identity) = image_fixture();
        refresh(&shared, graph(false));
        let epoch = shared.0.lock().unwrap().arrivals.service().to_owned();
        let error =
            mount_image_volumes_with(&shared, &epoch, &source, &block, &identity, |_, _| {
                panic!("ambiguous identities must settle before any filesystem is mounted")
            })
            .unwrap_err()
            .to_string();
        assert_eq!(error, "fenced.iso holds filesystems SeedDesk cannot tell apart, so none was opened. Use Unmount image to release it.");
        let service = shared.0.lock().unwrap();
        let image = &service.images[&source];
        assert!(image.activity.is_none());
        assert!(image.failure.is_some());
        assert!(service.mount_tickets.is_empty());
    }
    #[test]
    fn a_successful_mount_waits_for_its_observer_before_returning_an_opened_directory() {
        seeddesk_test_seal::seal_test!();
        let (shared, attachment) = observer_fixture();
        let worker_state = Arc::clone(&shared);
        let worker_attachment = attachment.clone();
        let (sender, result) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let done = mount_volume_with(
                &worker_state,
                &worker_attachment,
                udisks::Asker::APerson,
                |_, _| Ok("/media/confirmed".into()),
            )
            .unwrap();
            let service = worker_state.0.lock().unwrap();
            sender
                .send(Reply {
                    opened: done.opened,
                    message: done.message,
                    ..reply(&service)
                })
                .unwrap();
        });
        let service = wait_for_mount_ticket(&shared);
        assert_eq!(service.model.volumes[0].activity, Some(Activity::Mounting));
        drop(service);
        assert!(result.try_recv().is_err());
        let mut transport = HeldObserver::default();
        let mut observer = MountObserver::default();
        observer.turn(&shared, &mut transport, ":1.2").unwrap();
        assert_eq!(transport.sent.len(), 1);
        assert!(result.try_recv().is_err());
        transport.received.push(graph_reply(
            &transport.sent[0],
            observer_graph(Some("/media/confirmed")),
        ));
        observer.turn(&shared, &mut transport, ":1.2").unwrap();
        worker.join().unwrap();
        let answer = result.try_recv().unwrap();
        assert!(answer.error.is_none());
        assert_eq!(
            answer.opened.as_deref(),
            Some(Path::new("/media/confirmed"))
        );
        assert_eq!(answer.snapshot.volumes[0].attachment, attachment);
        assert!(answer.snapshot.volumes[0].state.mounted());
        assert_eq!(answer.snapshot.volumes[0].mount_point, answer.opened);
        assert!(answer.snapshot.volumes[0].activity.is_none());
        // Already published exact mounts do not need a second lookup.
        fence_mount(&shared, &attachment, Path::new("/media/confirmed")).unwrap();
        assert!(shared.0.lock().unwrap().mount_tickets.is_empty());
    }
    #[test]
    fn an_unmount_before_the_mount_reply_cannot_become_an_open_permission() {
        seeddesk_test_seal::seal_test!();
        let (shared, attachment) = observer_fixture();
        let result = mount_volume_with(&shared, &attachment, udisks::Asker::APerson, |_, _| {
            refresh(&shared, observer_graph(Some("/media/confirmed")));
            refresh(&shared, observer_graph(None));
            Ok("/media/confirmed".into())
        });
        assert!(format!("{:#}", result.unwrap_err()).contains("unmounted"));
        assert!(shared.0.lock().unwrap().mount_tickets.is_empty());
    }

    #[test]
    fn mount_fences_refuse_unmount_replug_owner_failure_and_expiry_and_separate_batches() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        clock.opt_in_watchdog(MOUNT_LOOKUP);
        for scenario in ["unmount", "replug", "owner", "error", "timeout", "exit"] {
            let (shared, attachment) = observer_fixture();
            let ticket = enqueue_test_ticket(&shared, &attachment);
            let mut observer = MountObserver::default();
            let mut transport = HeldObserver::default();
            observer.turn(&shared, &mut transport, ":1.2").unwrap();
            match scenario {
                "unmount" => {
                    transport
                        .received
                        .push(mount_signal(Some("/media/confirmed")));
                    transport.received.push(mount_signal(None));
                    // A stale mounted reply must not undo a genuine unmount.
                    transport.received.push(graph_reply(
                        &transport.sent[0],
                        observer_graph(Some("/media/confirmed")),
                    ));
                }
                "replug" => {
                    refresh(&shared, Objects::new());
                    refresh(&shared, observer_graph(Some("/media/confirmed")));
                }
                "owner" => transport.received.push(udisks_owner_changed()),
                "error" => transport
                    .received
                    .push(failed_reply(&transport.sent[0], "fixture lookup refusal")),
                "timeout" => clock.advance(MOUNT_LOOKUP_BUDGET),
                "exit" => fail_mount_tickets(&shared, "observer exited"),
                _ => unreachable!(),
            }
            let guard = ObserverTicketGuard(&shared);
            let outcome = observer.turn(&shared, &mut transport, ":1.2");
            if scenario == "owner" {
                assert!(outcome.is_err());
                drop(guard);
            } else {
                outcome.unwrap();
                drop(guard);
            }
            assert!(
                ticket
                    .state
                    .lock()
                    .unwrap()
                    .result
                    .as_ref()
                    .unwrap()
                    .is_err(),
                "{scenario}"
            );
        }
        // A ticket arriving after a lookup was sent belongs to the next batch.
        let (shared, attachment) = observer_fixture();
        let first = enqueue_test_ticket(&shared, &attachment);
        let mut observer = MountObserver::default();
        let mut transport = HeldObserver::default();
        observer.turn(&shared, &mut transport, ":1.2").unwrap();
        let second = enqueue_test_ticket(&shared, &attachment);
        transport
            .received
            .push(failed_reply(&transport.sent[0], "first batch"));
        observer.turn(&shared, &mut transport, ":1.2").unwrap();
        assert!(first
            .state
            .lock()
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .is_err());
        assert!(second.state.lock().unwrap().result.is_none());
        assert_eq!(transport.sent.len(), 2);
        transport.received.push(graph_reply(
            &transport.sent[1],
            observer_graph(Some("/media/confirmed")),
        ));
        observer.turn(&shared, &mut transport, ":1.2").unwrap();
        assert!(second
            .state
            .lock()
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .is_ok());
    }

    #[test]
    fn the_bus_thread_waits_for_its_bus_and_the_soonest_automatic_lock() {
        let mut service = new_service(PathBuf::from("/nonexistent"), Preferences::default());
        let now = seeddesk_core::clock::behaviour();
        assert_eq!(
            observer_wait(&service, None, now),
            None,
            "a quiet bus with nothing asked of it is all there is to wait for"
        );
        assert_eq!(
            observer_wait(&service, Some(Duration::from_secs(5)), now),
            Some(Duration::from_secs(5)),
            "a mount lookup's deadline"
        );
        service.auto_locks.insert(
            Attachment::new(TEST_SERVICE, "STICK", 1),
            AutoLock {
                deadline: now + Duration::from_secs(60),
                seen_unlocked: true,
            },
        );
        assert_eq!(
            observer_wait(&service, Some(Duration::from_secs(90)), now),
            Some(Duration::from_secs(60)),
            "the soonest automatic lock"
        );
        assert_eq!(
            observer_wait(&service, None, now + Duration::from_secs(61)),
            Some(IDLE_POLL),
            "an overdue lock waiting for its volume is looked at again, not spun on"
        );
    }

    #[test]
    fn a_new_device_service_waits_for_the_shells_first_unlock_statement() {
        let shared = wrap_service(new_service(
            PathBuf::from("/nonexistent"),
            Preferences::default(),
        ));
        assert!(!shared.0.lock().unwrap().unlocked);
        let reply = handle(&shared, Request::SessionUnlocked { unlocked: true });
        assert!(reply.error.is_none());
        assert!(shared.0.lock().unwrap().unlocked);
    }

    const TEST_SERVICE: &str = "11111111111111111111111111111111";

    use super::*;

    #[test]
    fn peer_credentials_require_a_complete_successful_read_and_the_session_uid() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let uid = unsafe { libc::geteuid() };
        assert!(peer_is(&a, uid));
        assert!(!peer_is(&a, uid.wrapping_add(1)));
    }

    #[test]
    fn a_replacement_service_refuses_the_prior_services_device_before_disk_work() {
        let mut state = test_service();
        state.arrivals = Arrivals::new("22222222222222222222222222222222".into());
        let current = state.arrivals.attachment("drives/Stick");
        let shared = wrap_service(state);
        let old = Attachment::new(TEST_SERVICE, &current.hardware, current.arrival);
        let refused = handle(&shared, Request::Unmount { volume: old });
        assert_eq!(refused.error.as_deref(), Some(stale_device().as_str()));
        assert_eq!(refused.snapshot.service, current.service);
        assert!(refused.message.is_none());
        assert!(refused.opened.is_none());
        assert!(shared.0.lock().unwrap().arrivals.current(&current));
    }

    #[test]
    fn image_publication_requires_the_records_exact_live_loop() {
        let path = PathBuf::from("/tmp/fixture.iso");
        let mut state = test_service();
        let original = state.arrivals.attachment("image//tmp/fixture.iso");
        let block = "/org/freedesktop/UDisks2/block_devices/loop9".to_owned();
        state.images.insert(
            path.clone(),
            test_image_record(Arc::new(()), Some(original.clone()), Some(&block), None),
        );
        state.model.loops.insert(
            path.clone(),
            crate::udisks::LoopAddress {
                block: block.clone(),
                drive: original.clone(),
            },
        );
        let mut inside = volume("LOOP", &original, VolumeState::Mounted);
        inside.image_source = Some(path.clone());
        state.model.volumes.push(inside);
        let live = snapshot(&state).images.remove(0);
        assert_eq!(live.attachment, Some(original.clone()));
        assert_eq!(live.mount_point, Some(PathBuf::from("/media/x")));

        // A later loop at the same backing path cannot donate either its
        // resource identity or its filesystem to this retained image record.
        state.arrivals.retain(&BTreeSet::new());
        let replacement = state.arrivals.attachment(&original.hardware);
        state.model.loops.get_mut(&path).unwrap().drive = replacement.clone();
        state.model.volumes[0].drive = replacement.clone();
        let stale = snapshot(&state).images.remove(0);
        assert!(stale.attachment.is_none());
        assert!(stale.mount_point.is_none());
        assert_eq!(state.images[&path].attachment, Some(original));
        assert_eq!(stale.path, path);

        // Even matching live path/block rows cannot bind a record whose
        // successful loop setup has not supplied its actual attachment yet.
        let record = state.images.get_mut(&path).unwrap();
        record.attachment = None;
        record.block = None;
        record.activity = Some(Activity::Mounting);
        let pending = snapshot(&state).images.remove(0);
        assert!(pending.attachment.is_none());
        assert!(pending.mount_point.is_none());
        assert_eq!(pending.activity, Some(Activity::Mounting));
        state.images.get_mut(&path).unwrap().block = Some(block);
        bind_image_records(&mut state);
        assert_eq!(snapshot(&state).images[0].attachment, Some(replacement));
        state.model.loops.get_mut(&path).unwrap().block = "different block".into();
        let replaced_block = snapshot(&state).images.remove(0);
        assert!(replaced_block.attachment.is_none());
        assert!(replaced_block.mount_point.is_none());
    }

    #[test]
    fn image_creation_checks_the_admitted_service_before_opening_its_source() {
        let shared = wrap_service(test_service());
        let foreign = "22222222222222222222222222222222";
        let refused = handle(
            &shared,
            Request::MountImage {
                service: foreign.into(),
                path: PathBuf::from("/a-source-that-must-never-be-opened.iso"),
            },
        );
        assert_eq!(refused.error.as_deref(), Some(stale_device().as_str()));
        assert_eq!(refused.snapshot.revision, 0);
        assert!(refused.snapshot.images.is_empty());
        assert!(shared.0.lock().unwrap().images.is_empty());
        let direct = mount_image(&shared, foreign, Path::new("/not-opened.iso"));
        assert_eq!(direct.unwrap_err().to_string(), stale_device());
        assert_eq!(shared.0.lock().unwrap().revision, 0);
    }

    #[test]
    fn opening_an_image_does_not_adopt_an_external_or_replaced_loop() {
        let path = PathBuf::from("/tmp/fixture.iso");
        let mut state = test_service();
        let current = state.arrivals.attachment("image//tmp/fixture.iso");
        let block = "/org/freedesktop/UDisks2/block_devices/loop9".to_owned();
        state.model.loops.insert(
            path.clone(),
            crate::udisks::LoopAddress {
                block: block.clone(),
                drive: current.clone(),
            },
        );
        let mut inside = volume("LOOP", &current, VolumeState::Mounted);
        inside.image_source = Some(path.clone());
        state.model.volumes.push(inside);
        let shared = wrap_service(state);
        assert!(mount_image_with(
            &shared,
            TEST_SERVICE,
            &path,
            || panic!("no setup"),
            |_, _| panic!("no mount")
        )
        .is_err());
        {
            let mut state = shared.0.lock().unwrap();
            assert!(state.images.is_empty());
            assert_eq!(state.revision, 0);
            state.images.insert(
                path.clone(),
                test_image_record(Arc::new(()), Some(current.clone()), Some(&block), None),
            );
        }
        let reused = mount_image_with(
            &shared,
            TEST_SERVICE,
            &path,
            || panic!("no setup"),
            |_, _| panic!("no mount"),
        )
        .unwrap();
        assert_eq!(reused.opened, Some(PathBuf::from("/media/x")));
        {
            let mut state = shared.0.lock().unwrap();
            state.arrivals.retain(&BTreeSet::new());
            let replacement = state.arrivals.attachment(&current.hardware);
            state.model.loops.get_mut(&path).unwrap().drive = replacement;
        }
        assert!(mount_image_with(
            &shared,
            TEST_SERVICE,
            &path,
            || panic!("no setup"),
            |_, _| panic!("no mount")
        )
        .is_err());
        let state = shared.0.lock().unwrap();
        assert_eq!(state.revision, 0);
        assert_eq!(state.images[&path].attachment, Some(current));
        assert!(state.images[&path].activity.is_none());
    }

    #[test]
    fn stale_image_arrival_and_replaced_record_cannot_retire_the_current_image() {
        let path = PathBuf::from("/tmp/fixture.iso");
        let mut state = test_service();
        let old = state.arrivals.attachment("image//tmp/fixture.iso");
        state.arrivals.retain(&BTreeSet::new());
        let current = state.arrivals.attachment(&old.hardware);
        let identity = Arc::new(());
        let block = "/org/freedesktop/UDisks2/block_devices/loop9".to_owned();
        state.images.insert(
            path.clone(),
            test_image_record(
                Arc::clone(&identity),
                Some(current.clone()),
                Some(&block),
                None,
            ),
        );
        state.model.loops.insert(
            path.clone(),
            crate::udisks::LoopAddress {
                block,
                drive: current.clone(),
            },
        );
        let shared = wrap_service(state);
        let error = unmount_image(&shared, &old).unwrap_err();
        assert!(format!("{error:#}").contains(&stale_device()));
        {
            let mut state = shared.0.lock().unwrap();
            assert!(state.images[&path].activity.is_none());
            assert!(same_image_retirement(&state, &path, &current, &identity));
            state.images.get_mut(&path).unwrap().identity = Arc::new(());
            assert!(!same_image_retirement(&state, &path, &current, &identity));
            state.images.get_mut(&path).unwrap().identity = Arc::clone(&identity);
            state.model.loops.remove(&path);
            state.arrivals.retain(&BTreeSet::new());
        }
        // A known vanished incarnation needs no system-bus call to retire.
        let closed = unmount_image(&shared, &current).unwrap();
        assert!(closed.message.unwrap().contains("already closed"));
        assert!(!shared.0.lock().unwrap().images.contains_key(&path));
    }

    #[test]
    fn image_retirement_settles_its_old_busy_record_without_clearing_a_successor() {
        let path = PathBuf::from("/tmp/fixture.iso");
        let mut state = test_service();
        let old = state.arrivals.attachment("image//tmp/fixture.iso");
        state.arrivals.retain(&BTreeSet::new());
        let current = state.arrivals.attachment(&old.hardware);
        let identity = Arc::new(());
        state.images.insert(
            path.clone(),
            test_image_record(
                Arc::clone(&identity),
                Some(old.clone()),
                Some("old-block"),
                Some(Activity::Unmounting),
            ),
        );
        state.model.loops.insert(
            path.clone(),
            crate::udisks::LoopAddress {
                block: "new-block".into(),
                drive: current.clone(),
            },
        );
        let shared = wrap_service(state);
        assert!(finish_image_retirement(&shared, &path, &old, &identity, Ok(())).is_err());
        let mut state = shared.0.lock().unwrap();
        assert!(state.images[&path].activity.is_none());
        assert!(state.images[&path].failure.is_some());
        assert!(state.revision > 0);
        assert!(snapshot(&state).images[0].attachment.is_none());
        state.images.insert(
            path.clone(),
            test_image_record(
                Arc::new(()),
                Some(current),
                Some("new-block"),
                Some(Activity::Mounting),
            ),
        );
        let before = snapshot(&state);
        drop(state);
        assert!(finish_image_retirement(&shared, &path, &old, &identity, Ok(())).is_err());
        assert_eq!(snapshot(&shared.0.lock().unwrap()), before);
    }

    #[test]
    fn device_revision_exhaustion_retires_only_its_isolated_service_process() {
        const CHILD: &str = "SEEDDESK_DEVICE_REVISION_EXHAUSTION_PARENT";
        const TEST: &str = "removable_devices::tests::device_revision_exhaustion_retires_only_its_isolated_service_process";
        if std::env::var(CHILD).ok().as_deref()
            == Some(unsafe { libc::getppid() }.to_string().as_str())
        {
            let shared = wrap_service(test_service());
            let mut service = shared.0.lock().unwrap();
            match std::env::var("SEEDDESK_DEVICE_EXHAUSTION_KIND").as_deref() {
                Ok("notice") => {
                    service.next_notice = u32::MAX;
                    next_notice(&mut service);
                }
                Ok("arrival") => {
                    udisks::advance_arrival(u64::MAX);
                }
                _ => {
                    service.revision = u64::MAX;
                    service.notes.push("changed but never published".into());
                    advance_revision(&mut service);
                }
            }
            panic!("exhaustion returned and could publish the changed model");
        }
        let mut state = test_service();
        advance_revision(&mut state);
        assert_eq!(state.revision, 1);
        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        for kind in ["revision", "notice", "arrival"] {
            let mut child = Child(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", TEST, "--nocapture"])
                    .env(CHILD, std::process::id().to_string())
                    .env("SEEDDESK_DEVICE_EXHAUSTION_KIND", kind)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
            let until = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
            let status = seeddesk_wait::child_exit(&mut child.0, &|| {
                seeddesk_test_seal::hang_guard::remaining(until)
            })
            .unwrap()
            .expect("isolated service did not exit");
            assert_eq!(status.code(), Some(78));
            let mut diagnostic = String::new();
            std::io::Read::read_to_string(&mut child.0.stderr.take().unwrap(), &mut diagnostic)
                .unwrap();
            assert_eq!(
                diagnostic.trim(),
                format!("removable_devices_service_{kind}_exhausted")
            );
        }
    }

    fn service(home: PathBuf) -> Service {
        Service {
            gvfs: None,
            gvfs_failure: None,
            objects: None,
            arrivals: Arrivals::new(TEST_SERVICE.to_owned()),
            model: Model::default(),
            revision: 0,
            management: Management::Available,
            preferences: Preferences::default(),
            pending: Vec::new(),
            next_notice: 1,
            announced: BTreeSet::new(),
            images: BTreeMap::new(),
            busy_volumes: BTreeMap::new(),
            auto_locks: BTreeMap::new(),
            holder_scan: None,
            next_holder_query: 1,
            notes: Vec::new(),
            home,
            seat: "seat0".into(),
            established: false,
            unlocked: true,
            decided: BTreeSet::new(),
            mount_tickets: Vec::new(),
            mounting: BTreeMap::new(),
        }
    }

    fn volume(hardware: &str, drive: &Attachment, state: VolumeState) -> Volume {
        Volume {
            attachment: Attachment::new(TEST_SERVICE, hardware, 1),
            drive: drive.clone(),
            title: hardware.to_owned(),
            detail: "16 GB · vfat".into(),
            state,
            mount_point: state.mounted().then(|| PathBuf::from("/media/x")),
            filesystem: Some("vfat".into()),
            size: 16_000_000_000,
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

    fn drive(hardware: &str) -> wire::Drive {
        wire::Drive {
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

    fn removal_fixture(encrypted: bool, mounted: bool) -> (Shared, Attachment, wire::RemovalScope) {
        let (shared, _) = observer_fixture();
        let mut objects = if encrypted {
            encrypted_observer_graph(true, mounted.then_some("/media/confirmed"))
        } else {
            observer_graph(mounted.then_some("/media/confirmed"))
        };
        for interfaces in objects.values_mut() {
            if let Some(properties) = interfaces.get_mut(udisks::DRIVE_INTERFACE) {
                properties.insert("CanPowerOff".into(), crate::dbus::Value::Bool(true));
            }
        }
        refresh(&shared, objects);
        let state = shared.0.lock().unwrap();
        let drive = state.model.drives[0].attachment.clone();
        let scope = wire::removal_scope(
            &state.model.drives[0],
            &state.model.volumes,
            &state.model.drives,
        );
        drop(state);
        (shared, drive, scope)
    }

    struct RecordingRemoval<'a> {
        clock: Option<&'a seeddesk_core::clock::harness::HarnessClock>,
        shared: Shared,
        calls: Arc<Mutex<Vec<&'static str>>>,
        fail_unmount: bool,
        expand_after_unmount: bool,
    }
    impl RemovalMethods for RecordingRemoval<'_> {
        fn unmount(&mut self, filesystem: &str) -> Result<()> {
            self.calls.lock().unwrap().push("unmount");
            if let Some(clock) = self.clock {
                clock.advance(Duration::from_secs(75));
            }
            if self.fail_unmount {
                bail!("fixture busy refusal");
            }
            let mut state = self.shared.0.lock().unwrap();
            let attachments = state
                .model
                .addresses
                .iter()
                .filter(|(_, address)| address.filesystem.as_deref() == Some(filesystem))
                .map(|(attachment, _)| attachment.clone())
                .collect::<BTreeSet<_>>();
            for volume in state
                .model
                .volumes
                .iter_mut()
                .filter(|volume| attachments.contains(&volume.attachment))
            {
                volume.state = match volume.state {
                    VolumeState::UnlockedMounted => VolumeState::UnlockedIdle,
                    VolumeState::Mounted => VolumeState::Idle,
                    other => other,
                };
                volume.mount_point = None;
            }
            if self.expand_after_unmount {
                let mut extra = state.model.volumes[0].clone();
                extra.attachment.hardware.push_str("-new");
                extra.state = VolumeState::Mounted;
                extra.mount_point = Some("/media/new".into());
                state.model.volumes.push(extra);
            }
            Ok(())
        }
        fn lock(&mut self, block: &str) -> Result<()> {
            self.calls.lock().unwrap().push("lock");
            let mut state = self.shared.0.lock().unwrap();
            let selected = state
                .model
                .addresses
                .iter()
                .filter(|(_, address)| address.block == block)
                .map(|(attachment, _)| attachment.clone())
                .collect::<BTreeSet<_>>();
            for volume in &mut state.model.volumes {
                if selected.contains(&volume.attachment) && volume.state.encrypted() {
                    volume.state = VolumeState::Locked;
                }
            }
            Ok(())
        }
        fn finish(&mut self, _: &str, action: Removal) -> Result<()> {
            assert_eq!(action, Removal::SafelyRemove);
            self.calls.lock().unwrap().push("poweroff");
            Ok(())
        }
    }

    fn sibling_removal_fixture() -> (Shared, Attachment, wire::RemovalScope) {
        use crate::dbus::Value;
        let (shared, selected, _) = removal_fixture(true, true);
        let mut graph = shared.0.lock().unwrap().objects.clone().unwrap();
        let sibling = encrypted_observer_graph(true, Some("/media/sibling"));
        let paths = sibling.keys().cloned().collect::<BTreeSet<_>>();
        for (path, mut interfaces) in sibling {
            for properties in interfaces.values_mut() {
                for value in properties.values_mut() {
                    if let Value::ObjectPath(path) = value {
                        if paths.contains(path) {
                            path.push_str("_sibling");
                        }
                    }
                }
            }
            if let Some(block) = interfaces.get_mut(udisks::BLOCK_INTERFACE) {
                block.insert("IdUUID".into(), Value::Str("SIBLING".into()));
            }
            graph.insert(format!("{path}_sibling"), interfaces);
        }
        for interfaces in graph.values_mut() {
            if let Some(drive) = interfaces.get_mut(udisks::DRIVE_INTERFACE) {
                drive.insert("SiblingId".into(), Value::Str("shared-reader".into()));
                drive.insert("CanPowerOff".into(), Value::Bool(true));
            }
        }
        refresh(&shared, graph);
        let state = shared.0.lock().unwrap();
        let drive = state
            .model
            .drives
            .iter()
            .find(|drive| drive.attachment == selected)
            .unwrap();
        let scope = wire::removal_scope(drive, &state.model.volumes, &state.model.drives);
        assert_eq!(scope.drives.len(), 2);
        assert_eq!(scope.volumes.len(), 2);
        drop(state);
        (shared, selected, scope)
    }

    type RemovalResourceCalls = Arc<Mutex<Vec<(&'static str, String)>>>;
    struct TracedRemoval {
        inner: RecordingRemoval<'static>,
        resources: RemovalResourceCalls,
        after_unmount: Option<(Attachment, u8)>,
    }
    impl RemovalMethods for TracedRemoval {
        fn unmount(&mut self, filesystem: &str) -> Result<()> {
            self.resources
                .lock()
                .unwrap()
                .push(("unmount", filesystem.into()));
            self.inner.unmount(filesystem)?;
            if let Some((sibling, change)) = self.after_unmount.take() {
                let mut state = self.inner.shared.0.lock().unwrap();
                match change {
                    0 => {
                        state
                            .model
                            .volumes
                            .iter_mut()
                            .find(|volume| volume.drive == sibling)
                            .unwrap()
                            .state = VolumeState::Locked
                    }
                    1 => state
                        .model
                        .drives
                        .iter_mut()
                        .find(|drive| drive.attachment == sibling)
                        .unwrap()
                        .sibling_id
                        .clear(),
                    _ => {
                        let mut extra = state
                            .model
                            .volumes
                            .iter()
                            .find(|volume| volume.drive == sibling)
                            .unwrap()
                            .clone();
                        extra.attachment.hardware.push_str("-new");
                        state.model.volumes.push(extra);
                    }
                }
            }
            Ok(())
        }
        fn lock(&mut self, block: &str) -> Result<()> {
            self.resources.lock().unwrap().push(("lock", block.into()));
            self.inner.lock(block)
        }
        fn finish(&mut self, drive: &str, action: Removal) -> Result<()> {
            self.resources
                .lock()
                .unwrap()
                .push(("poweroff", drive.into()));
            self.inner.finish(drive, action)
        }
    }

    #[test]
    fn reviewed_poweroff_discloses_and_closes_exact_sibling_volumes() {
        seeddesk_test_seal::seal_test!();
        let (shared, drive, scope) = sibling_removal_fixture();
        let resources = Arc::new(Mutex::new(Vec::new()));
        let expected = {
            let state = shared.0.lock().unwrap();
            let plan = wire::plan_removal(
                state
                    .model
                    .drives
                    .iter()
                    .find(|item| item.attachment == drive)
                    .unwrap(),
                &state.model.volumes,
                &state.model.drives,
            );
            assert_eq!(plan.unmounting.len(), 2);
            assert_eq!(plan.locking.len(), 2);
            for volume in &scope.volumes {
                assert!(
                    plan.unmounting.contains(&volume.title) && plan.locking.contains(&volume.title)
                );
            }
            let addresses = state
                .model
                .volumes
                .iter()
                .map(|volume| state.model.addresses.get(&volume.attachment).unwrap())
                .collect::<Vec<_>>();
            addresses
                .iter()
                .map(|address| ("unmount", address.filesystem.clone().unwrap()))
                .chain(
                    addresses
                        .iter()
                        .map(|address| ("lock", address.block.clone())),
                )
                .chain(std::iter::once((
                    "poweroff",
                    state.model.drive_addresses[&drive].clone(),
                )))
                .collect::<Vec<_>>()
        };
        remove_drive_with(&shared, &drive, Removal::SafelyRemove, &scope, || {
            assert!(shared
                .0
                .lock()
                .unwrap()
                .model
                .drives
                .iter()
                .all(|drive| drive.activity == Some(Activity::PoweringOff)));
            for volume in &scope.volumes {
                assert!(address(&shared, &volume.attachment, Activity::Mounting).is_err());
            }
            Ok(TracedRemoval {
                inner: RecordingRemoval {
                    shared: Arc::clone(&shared),
                    calls: Arc::new(Mutex::new(Vec::new())),
                    fail_unmount: false,
                    expand_after_unmount: false,
                    clock: None,
                },
                resources: Arc::clone(&resources),
                after_unmount: None,
            })
        })
        .unwrap();
        assert_eq!(*resources.lock().unwrap(), expected);
        let state = shared.0.lock().unwrap();
        assert!(state
            .model
            .drives
            .iter()
            .all(|drive| drive.activity.is_none()));
        assert!(state
            .model
            .volumes
            .iter()
            .all(|volume| volume.state == VolumeState::Locked));
    }

    #[test]
    fn reviewed_poweroff_refuses_changed_or_protected_siblings_before_claiming_work() {
        seeddesk_test_seal::seal_test!();
        for change in 0..9 {
            let (shared, drive, mut scope) = sibling_removal_fixture();
            let mut state = shared.0.lock().unwrap();
            let index = state
                .model
                .volumes
                .iter()
                .position(|volume| volume.drive != drive)
                .unwrap();
            let sibling = state.model.volumes[index].drive.clone();
            match change {
                0 => state.model.volumes[index].state = VolumeState::UnlockedIdle,
                1 => state
                    .model
                    .drives
                    .iter_mut()
                    .find(|item| item.attachment == sibling)
                    .unwrap()
                    .sibling_id
                    .clear(),
                2 => {
                    let mut extra = state.model.volumes[index].clone();
                    extra.attachment.hardware.push_str("-new");
                    state.model.volumes.push(extra);
                }
                3 => state.model.volumes[index].eligible = false,
                4 => state.model.volumes[index].carries_the_system = true,
                5 => state.model.volumes[index].configured = true,
                6 => {
                    state
                        .model
                        .drives
                        .iter_mut()
                        .find(|item| item.attachment == sibling)
                        .unwrap()
                        .eligible = false
                }
                7 => {
                    state
                        .model
                        .drives
                        .iter_mut()
                        .find(|item| item.attachment == sibling)
                        .unwrap()
                        .activity = Some(Activity::Mounting)
                }
                _ => state.model.volumes[index].activity = Some(Activity::Mounting),
            }
            if change >= 3 {
                scope = wire::removal_scope(
                    state
                        .model
                        .drives
                        .iter()
                        .find(|item| item.attachment == drive)
                        .unwrap(),
                    &state.model.volumes,
                    &state.model.drives,
                );
            }
            let before = snapshot(&state);
            drop(state);
            let refused = remove_drive_with::<RecordingRemoval<'_>>(
                &shared,
                &drive,
                Removal::SafelyRemove,
                &scope,
                || panic!("a refused scope must not connect to the disk manager"),
            );
            assert!(refused.is_err());
            assert_eq!(
                snapshot(&shared.0.lock().unwrap()),
                before,
                "refusal must precede any claim or disk work: {change}"
            );
        }
    }

    #[test]
    fn reviewed_poweroff_stops_when_sibling_state_or_topology_changes_between_steps() {
        seeddesk_test_seal::seal_test!();
        for change in 0..3 {
            let (shared, drive, scope) = sibling_removal_fixture();
            let sibling = scope
                .drives
                .iter()
                .find(|item| item.attachment != drive)
                .unwrap()
                .attachment
                .clone();
            let resources = Arc::new(Mutex::new(Vec::new()));
            let result = remove_drive_with(&shared, &drive, Removal::SafelyRemove, &scope, || {
                Ok(TracedRemoval {
                    inner: RecordingRemoval {
                        shared: Arc::clone(&shared),
                        calls: Arc::new(Mutex::new(Vec::new())),
                        fail_unmount: false,
                        expand_after_unmount: false,
                        clock: None,
                    },
                    resources: Arc::clone(&resources),
                    after_unmount: Some((sibling, change)),
                })
            });
            assert!(result.is_err());
            let resources = resources.lock().unwrap();
            assert_eq!(resources.len(), 1);
            assert_eq!(resources[0].0, "unmount");
            assert!(shared
                .0
                .lock()
                .unwrap()
                .model
                .drives
                .iter()
                .all(|drive| drive.activity.is_none()));
        }
    }

    #[test]
    fn reviewed_scope_refuses_legacy_and_changed_plans_before_marking_or_disk_work() {
        seeddesk_test_seal::seal_test!();
        for change in 0..4 {
            let (shared, drive, mut scope) = removal_fixture(true, false);
            if change == 1 {
                let mut state = shared.0.lock().unwrap();
                state.model.volumes[0].state = VolumeState::Locked;
                scope = wire::removal_scope(
                    &state.model.drives[0],
                    &state.model.volumes,
                    &state.model.drives,
                );
            }
            {
                let mut state = shared.0.lock().unwrap();
                match change {
                    0 => {
                        state.model.volumes[0].state = VolumeState::UnlockedMounted;
                        state.model.volumes[0].mount_point = Some("/media/new".into());
                    }
                    1 => {
                        state.model.volumes[0].state = VolumeState::UnlockedIdle;
                    }
                    2 => {
                        let mut sibling = state.model.drives[0].clone();
                        state.model.drives[0].sibling_id = "new-reader".into();
                        sibling.attachment.hardware.push_str("-slot");
                        sibling.sibling_id = "new-reader".into();
                        state.model.drives.push(sibling);
                    }
                    _ => {
                        state.model.volumes[0].attachment.arrival += 1;
                    }
                }
            }
            let before = snapshot(&shared.0.lock().unwrap());
            let refused = handle(
                &shared,
                Request::Remove {
                    drive: drive.clone(),
                    action: Removal::SafelyRemove,
                    scope,
                },
            );
            assert_eq!(refused.error.as_deref(), Some(wire::REMOVAL_SCOPE_CHANGED));
            assert!(refused.plan.is_none() && refused.scope.is_none());
            assert_eq!(
                refused.snapshot, before,
                "comparison precedes activity and every disk method"
            );
            let fresh = handle(&shared, Request::PlanRemoval { drive });
            assert!(fresh.error.is_none());
            assert!(fresh.scope.is_some() && fresh.plan.is_some());
        }
    }

    #[test]
    fn reviewed_removal_orders_exact_steps_and_stops_before_poweroff_after_scope_expansion() {
        seeddesk_test_seal::seal_test!();
        for (fail_unmount, expand_after_unmount, expected) in [
            (false, false, vec!["unmount", "lock", "poweroff"]),
            (true, false, vec!["unmount"]),
            (false, true, vec!["unmount"]),
        ] {
            let (shared, drive, scope) = removal_fixture(true, true);
            let calls = Arc::new(Mutex::new(Vec::new()));
            let result = remove_drive_with(&shared, &drive, Removal::SafelyRemove, &scope, || {
                // Admission has already marked the exact drive while holding the model lock.
                assert_eq!(
                    shared.0.lock().unwrap().model.drives[0].activity,
                    Some(Activity::PoweringOff)
                );
                assert!(
                    address(&shared, &scope.volumes[0].attachment, Activity::Mounting).is_err()
                );
                Ok(RecordingRemoval {
                    shared: Arc::clone(&shared),
                    calls: Arc::clone(&calls),
                    fail_unmount,
                    expand_after_unmount,
                    clock: None,
                })
            });
            assert_eq!(result.is_ok(), !fail_unmount && !expand_after_unmount);
            assert_eq!(*calls.lock().unwrap(), expected);
        }
    }

    #[test]
    fn a_slow_successful_unmount_does_not_expire_the_remaining_reviewed_removal() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        // Exercise the old cumulative cutoff if it is ever restored: watchdogs
        // otherwise stay frozen while the harness advances behaviour time.
        let legacy_budget = seeddesk_core::clock::Watchdog::named("desktop.drive_removal");
        clock.opt_in_watchdog(legacy_budget);
        let (shared, drive, _) = removal_fixture(true, true);
        let mut graph = shared.0.lock().unwrap().objects.clone().unwrap();
        let mut second = observer_graph(Some("/media/second"))[OBSERVER_BLOCK].clone();
        second
            .get_mut(udisks::BLOCK_INTERFACE)
            .unwrap()
            .insert("IdUUID".into(), crate::dbus::Value::Str("SECOND".into()));
        graph.insert("/second".into(), second);
        refresh(&shared, graph);
        let state = shared.0.lock().unwrap();
        let scope = wire::removal_scope(
            &state.model.drives[0],
            &state.model.volumes,
            &state.model.drives,
        );
        assert_eq!(
            scope
                .volumes
                .iter()
                .filter(|volume| volume.state.mounted())
                .count(),
            2
        );
        drop(state);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let start = legacy_budget.now();
        let done = remove_drive_with(&shared, &drive, Removal::SafelyRemove, &scope, || {
            Ok(RecordingRemoval {
                shared: Arc::clone(&shared),
                calls: Arc::clone(&calls),
                fail_unmount: false,
                expand_after_unmount: false,
                clock: Some(clock),
            })
        })
        .unwrap();
        assert!(legacy_budget.since(start) > Duration::from_secs(60));
        assert_eq!(
            *calls.lock().unwrap(),
            ["unmount", "unmount", "lock", "poweroff"]
        );
        assert!(done.message.unwrap().contains("ready to remove"));
    }

    #[test]
    fn removal_progress_allows_completed_reductions_but_never_a_remount_or_new_sibling() {
        let (_, _, scope) = removal_fixture(true, true);
        let mut progress = RemovalProgress::new(scope.clone());
        let volume = scope.volumes[0].attachment.clone();
        let mut unmounted = scope.clone();
        unmounted.volumes[0].state = VolumeState::UnlockedIdle;
        unmounted.volumes[0].mount_point = None;
        assert!(
            progress.observe(unmounted.clone()).is_err(),
            "no completed unmount authorizes this"
        );
        progress.unmounted.insert(volume.clone());
        progress.observe(unmounted.clone()).unwrap();
        assert!(
            progress.observe(scope).is_err(),
            "a remount cannot revive old authority"
        );
        let mut locked = unmounted.clone();
        locked.volumes[0].state = VolumeState::Locked;
        assert!(progress.observe(locked.clone()).is_err());
        progress.locked.insert(volume);
        progress.observe(locked.clone()).unwrap();
        locked.drives[0].sibling_id = "changed".into();
        assert!(progress.observe(locked).is_err());
    }

    #[test]
    fn a_preference_survives_the_session_it_was_set_in() {
        let directory = tempfile::tempdir().expect("a scratch directory");
        let home = directory.path().to_path_buf();
        assert_eq!(read_preferences(&home), Preferences::default());
        let chosen = Preferences {
            automatic_mount: false,
            open_window: true,
        };
        persist_preferences(&home, chosen).expect("the preference saves");
        assert_eq!(read_preferences(&home), chosen);
        let mode = fs::metadata(preferences_path(&home))
            .expect("the file exists")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn an_unreadable_preference_file_is_the_default_rather_than_a_failure() {
        let directory = tempfile::tempdir().expect("a scratch directory");
        let home = directory.path().to_path_buf();
        let path = preferences_path(&home);
        fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
        seeddesk_atomic_file::write(&path, b"not a document").expect("the file");
        assert_eq!(read_preferences(&home), Preferences::default());
    }

    #[test]
    fn the_devices_already_plugged_in_when_the_session_started_are_not_arrivals() {
        let mut state = test_service();
        let disk = drive("drives/Stick");
        let stick = volume("STICK", &disk.attachment, VolumeState::Idle);
        let model = model_with(vec![disk], vec![stick.clone()]);
        assert!(!state.established);
        assert!(
            arrival_notice(&mut state, &stick, &model).is_some(),
            "the notice itself is buildable"
        );
        // The gate is `established`, checked by the caller, so a first
        // snapshot announces nothing at all.
        state.established = true;
        let again = arrival_notice(&mut state, &stick, &model).expect("a notice");
        assert_eq!(again.primary, Some(ArrivalAction::Open));
        assert_eq!(again.removal, Some(Removal::SafelyRemove));
        assert_ne!(again.notice, 1, "notice numbers never repeat");
    }

    #[test]
    fn an_encrypted_arrival_offers_to_be_unlocked_and_a_mounted_one_to_be_opened() {
        let mut state = test_service();
        state.established = true;
        let mut disk = drive("drives/Locked");
        disk.can_power_off = false;
        disk.ejectable = false;
        let locked = volume("SECRET", &disk.attachment, VolumeState::Locked);
        let model = model_with(vec![disk.clone()], vec![locked.clone()]);
        let notice = arrival_notice(&mut state, &locked, &model).expect("a notice");
        assert_eq!(notice.primary, Some(ArrivalAction::Unlock));
        assert_eq!(
            notice.removal, None,
            "a drive that supports no removal and has nothing mounted offers none"
        );

        let mounted = volume("PHOTOS", &disk.attachment, VolumeState::Mounted);
        let model = model_with(vec![disk], vec![mounted.clone()]);
        let notice = arrival_notice(&mut state, &mounted, &model).expect("a notice");
        assert_eq!(notice.primary, Some(ArrivalAction::Open));
        assert_eq!(notice.removal, Some(Removal::Unmount));
    }

    #[test]
    fn a_disk_image_this_session_mounted_is_not_announced_as_an_insertion() {
        let mut state = test_service();
        state.established = true;
        let mut image_drive = drive("image//tmp/ubuntu.iso");
        image_drive.image = Some(PathBuf::from("/tmp/ubuntu.iso"));
        let inside = volume("Ubuntu", &image_drive.attachment, VolumeState::Mounted);
        let model = model_with(vec![image_drive], vec![inside.clone()]);
        assert!(arrival_notice(&mut state, &inside, &model).is_none());
    }

    fn stick_waiting_to_be_mounted(arrival: u64) -> (Service, Attachment) {
        let mut state = service(PathBuf::from("/nonexistent"));
        let disk = drive("drives/Stick");
        let mut stick = volume("STICK", &disk.attachment, VolumeState::Idle);
        stick.attachment = Attachment::new(TEST_SERVICE, "STICK", arrival);
        let block = "/org/freedesktop/UDisks2/block_devices/sdb".to_owned();
        state.objects = Some(Objects::from([(
            block.clone(),
            BTreeMap::from([(
                udisks::BLOCK_INTERFACE.to_owned(),
                udisks::Properties::from([("HintAuto".to_owned(), crate::dbus::Value::Bool(true))]),
            )]),
        )]));
        state.model = Model {
            drives: vec![disk],
            volumes: vec![stick.clone()],
            addresses: BTreeMap::from([(
                stick.attachment.clone(),
                udisks::VolumeAddress {
                    block: block.clone(),
                    filesystem: Some(block),
                    device: None,
                },
            )]),
            ..Model::default()
        };
        (state, stick.attachment)
    }

    #[test]
    fn automatic_mounting_needs_the_devices_own_hint_as_well_as_the_preference() {
        let (mut state, _) = stick_waiting_to_be_mounted(1);
        // With no object graph there is no HintAuto to read, so nothing is
        // mounted without being asked for: the device's own hint is half the
        // decision and an absent hint is not a yes.
        state.objects = None;
        assert!(automatic_mounts(&mut state).is_empty());

        let (mut state, _) = stick_waiting_to_be_mounted(1);
        state.preferences.automatic_mount = false;
        assert!(automatic_mounts(&mut state).is_empty());
    }

    /// Refresh must not remount an idle volume right after user Unmount or safe-removal unmount,
    /// which races power-off and causes removal refusal.
    #[test]
    fn a_volume_is_mounted_by_itself_once_when_it_arrives_and_never_again() {
        let (mut state, stick) = stick_waiting_to_be_mounted(1);
        assert_eq!(automatic_mounts(&mut state), vec![stick.clone()]);

        state.model.volumes[0].state = VolumeState::Mounted;
        assert!(automatic_mounts(&mut state).is_empty());
        state.model.volumes[0].state = VolumeState::Idle;
        for _ in 0..3 {
            assert!(
                automatic_mounts(&mut state).is_empty(),
                "an unmount that was asked for stays an unmount"
            );
        }

        let (replugged, again) = stick_waiting_to_be_mounted(2);
        state.model = replugged.model;
        assert_eq!(automatic_mounts(&mut state), vec![again.clone()]);
        assert_eq!(
            state.decided,
            BTreeSet::from([again]),
            "an attachment that has gone is not remembered"
        );
    }

    #[test]
    fn what_arrived_behind_a_lock_screen_is_mounted_when_the_session_comes_back() {
        let (mut state, stick) = stick_waiting_to_be_mounted(1);
        state.unlocked = false;
        assert!(automatic_mounts(&mut state).is_empty());
        assert!(state.decided.is_empty(), "nothing is decided while locked");
        state.unlocked = true;
        assert_eq!(automatic_mounts(&mut state), vec![stick]);
        assert!(automatic_mounts(&mut state).is_empty());
    }

    #[test]
    fn a_disk_image_is_mounted_by_the_request_that_opened_it_and_nothing_else() {
        let (mut state, _) = stick_waiting_to_be_mounted(1);
        state.model.volumes[0].image_source = Some(PathBuf::from("/tmp/ubuntu.iso"));
        assert!(automatic_mounts(&mut state).is_empty());
    }

    #[test]
    fn turning_the_preference_on_is_about_what_arrives_next() {
        let (mut state, _) = stick_waiting_to_be_mounted(1);
        state.preferences.automatic_mount = false;
        assert!(automatic_mounts(&mut state).is_empty());
        state.preferences.automatic_mount = true;
        assert!(
            automatic_mounts(&mut state).is_empty(),
            "a stick somebody has already seen left unmounted stays that way"
        );
    }

    #[test]
    fn preference_and_notice_mutations_publish_new_revisions_without_epoch_aliases() {
        let home = tempfile::tempdir().unwrap();
        let mut state = service(home.path().to_owned());
        let disk = drive("drives/Stick");
        let arrival = Arrival {
            notice: 7,
            title: "STICK".into(),
            detail: String::new(),
            primary: Some(ArrivalAction::Open),
            removal: None,
            drive: disk.attachment,
            volume: None,
        };
        state.pending.push(arrival.clone());
        let shared = wrap_service(state);
        let initial = handle(&shared, Request::List).snapshot;
        let preferences = Preferences {
            automatic_mount: !initial.preferences.automatic_mount,
            open_window: initial.preferences.open_window,
        };
        let changed = handle(&shared, Request::SetPreferences { preferences }).snapshot;
        assert!(changed.revision > initial.revision);
        assert_eq!(changed.preferences, preferences);
        assert_eq!(read_preferences(home.path()), preferences);
        assert_eq!(handle(&shared, Request::List).snapshot, changed);

        let mut old_notice = arrival.identity();
        old_notice.drive.service = "22222222222222222222222222222222".into();
        let ignored = handle(
            &shared,
            Request::Announced {
                notices: vec![old_notice],
            },
        );
        assert_eq!(ignored.snapshot, changed);
        let retired = handle(
            &shared,
            Request::Announced {
                notices: vec![arrival.identity()],
            },
        );
        assert!(retired.snapshot.revision > changed.revision);
        assert!(retired.snapshot.arrivals.is_empty());
        let repeated = handle(
            &shared,
            Request::Announced {
                notices: vec![arrival.identity()],
            },
        );
        assert_eq!(repeated.snapshot, retired.snapshot);
        assert_eq!(handle(&shared, Request::List).snapshot, retired.snapshot);
    }

    #[test]
    fn a_declined_passphrase_prompt_stays_declined_across_a_refresh() {
        let disk = drive("drives/Locked");
        let locked = volume("SECRET", &disk.attachment, VolumeState::Locked);
        let shared = shared_service(|state| {
            state.model = model_with(vec![disk], vec![locked.clone()]);
        });
        let reply = handle(
            &shared,
            Request::DeclineUnlock {
                volume: locked.attachment.clone(),
            },
        );
        assert!(reply.error.is_none());
        assert!(
            reply
                .snapshot
                .volume(&locked.attachment)
                .expect("the volume")
                .unlock_declined
        );
    }

    #[test]
    fn an_arrival_notice_is_retired_once_a_shell_has_shown_it() {
        let disk = drive("drives/Stick");
        let stick = volume("STICK", &disk.attachment, VolumeState::Idle);
        let shared = shared_service(|state| {
            state.model = model_with(vec![disk.clone()], vec![stick.clone()]);
            state.pending.push(Arrival {
                notice: 7,
                title: "STICK".into(),
                detail: String::new(),
                primary: Some(ArrivalAction::Open),
                removal: Some(Removal::SafelyRemove),
                drive: disk.attachment.clone(),
                volume: Some(stick.attachment.clone()),
            });
        });
        assert_eq!(handle(&shared, Request::List).snapshot.arrivals.len(), 1);
        let reply = handle(
            &shared,
            Request::Announced {
                notices: vec![wire::NoticeIdentity {
                    drive: disk.attachment.clone(),
                    notice: 7,
                }],
            },
        );
        assert!(reply.snapshot.arrivals.is_empty());
        assert!(
            handle(&shared, Request::List).snapshot.arrivals.is_empty(),
            "a reloaded shell does not announce the same insertion again"
        );
    }

    #[test]
    fn a_request_for_a_disconnected_attachment_never_reaches_the_disk_manager() {
        let disk = drive("drives/Stick");
        let stick = volume("STICK", &disk.attachment, VolumeState::Idle);
        let shared = shared_service(|state| {
            state.model = model_with(vec![disk], vec![stick.clone()]);
        });
        // The arrivals table is empty, so no attachment is current: this is
        // exactly the state a reply prepared for a disk that has since been
        // unplugged arrives in.
        let error = address(&shared, &stick.attachment, Activity::Mounting)
            .expect_err("a disconnected disk refuses");
        assert!(format!("{error:#}").contains("no longer connected"));
    }

    #[test]
    fn a_removal_asking_for_something_the_drive_no_longer_supports_is_refused() {
        let mut disk = drive("drives/Stick");
        disk.can_power_off = true;
        disk.ejectable = false;
        let mut mounted = volume("STICK", &disk.attachment, VolumeState::Mounted);
        let mut arrivals = Arrivals::new(TEST_SERVICE.to_owned());
        let attachment = arrivals.attachment(&disk.attachment.hardware);
        disk.attachment = attachment.clone();
        mounted.drive = attachment.clone();
        let scope = wire::removal_scope(
            &disk,
            std::slice::from_ref(&mounted),
            std::slice::from_ref(&disk),
        );
        assert_eq!(scope.action, Some(Removal::SafelyRemove));
        disk.can_power_off = false;
        let shared = shared_service(|state| {
            state.arrivals = arrivals;
            state.model = model_with(vec![disk], vec![mounted]);
            state.model.drive_addresses.insert(
                attachment.clone(),
                "/org/freedesktop/UDisks2/drives/Stick".to_owned(),
            );
        });
        let error = remove_drive(&shared, &attachment, Removal::SafelyRemove, &scope)
            .expect_err("a drive that cannot power off refuses to claim it can");
        assert_eq!(error.to_string(), wire::REMOVAL_SCOPE_CHANGED);
    }

    #[test]
    fn management_that_is_unavailable_refuses_every_operation_by_name() {
        let disk = drive("drives/Stick");
        let mut stick = volume("STICK", &disk.attachment, VolumeState::Idle);
        let mut arrivals = Arrivals::new(TEST_SERVICE.to_owned());
        let attachment = arrivals.attachment(&stick.attachment.hardware);
        stick.attachment = attachment.clone();
        let shared = shared_service(|state| {
            state.arrivals = arrivals;
            state.management = Management::Unavailable {
                reason: "This machine's disk manager (udisks2) is not running.".into(),
            };
            state.model = model_with(vec![disk], vec![stick]);
        });
        let error =
            address(&shared, &attachment, Activity::Mounting).expect_err("nothing can be mounted");
        assert!(format!("{error:#}").contains("udisks2"), "{error:#}");
        let reply = handle(&shared, Request::List);
        assert!(!reply.snapshot.management_available());
    }

    #[test]
    fn a_snapshot_names_the_preferences_and_the_management_state_it_was_taken_in() {
        let state = test_service();
        let taken = snapshot(&state);
        assert!(taken.management_available());
        assert!(taken.preferences.automatic_mount);
        assert!(taken.transfer_devices.is_empty());
        assert!(taken.images.is_empty());
    }

    #[test]
    fn a_disk_image_that_is_not_this_sessions_is_left_alone() {
        let mut arrivals = Arrivals::new(TEST_SERVICE.to_owned());
        let attachment = arrivals.attachment("image//tmp/other.iso");
        let shared = shared_service(|state| {
            state.arrivals = arrivals;
            state.model.loops.insert(
                PathBuf::from("/tmp/other.iso"),
                crate::udisks::LoopAddress {
                    block: "/org/freedesktop/UDisks2/block_devices/loop9".to_owned(),
                    drive: attachment.clone(),
                },
            );
        });
        let error = unmount_image(&shared, &attachment)
            .expect_err("somebody else's loop device is not released");
        assert!(
            format!("{error:#}").contains("was not opened by SeedDesk"),
            "{error:#}"
        );
    }

    #[test]
    fn a_locked_session_mounts_nothing_by_itself_and_announces_nothing() {
        let mut state = test_service();
        state.unlocked = false;
        let disk = drive("drives/Stick");
        let stick = volume("STICK", &disk.attachment, VolumeState::Idle);
        state.model = model_with(vec![disk], vec![stick]);
        assert!(automatic_mounts(&mut state).is_empty());
        state.unlocked = true;
        // Still empty, because the device's own HintAuto is unreadable with
        // no object graph; the lock is one of two independent gates.
        assert!(automatic_mounts(&mut state).is_empty());
    }

    #[test]
    fn becoming_the_active_session_again_is_not_a_second_arrival() {
        let disk = drive("drives/Stick");
        let stick = volume("STICK", &disk.attachment, VolumeState::Idle);
        let shared = shared_service(|state| {
            state.unlocked = false;
            state.announced.insert(stick.attachment.hardware.clone());
            state.model = model_with(vec![disk], vec![stick]);
        });
        let reply = handle(&shared, Request::SessionUnlocked { unlocked: true });
        assert!(reply.error.is_none());
        assert!(
            reply.snapshot.arrivals.is_empty(),
            "unlocking the screen is not an insertion"
        );
        let again = handle(&shared, Request::SessionUnlocked { unlocked: true });
        assert_eq!(
            again.snapshot.revision, reply.snapshot.revision,
            "saying the same thing twice changes nothing"
        );
    }

    #[test]
    fn a_notice_offers_no_removal_whose_scope_it_cannot_show_first() {
        let mut state = test_service();
        state.established = true;
        let mut slot = drive("drives/Reader_A");
        slot.sibling_id = "reader-1".into();
        let mut other = drive("drives/Reader_B");
        other.sibling_id = "reader-1".into();
        let card = volume("PHOTOS", &slot.attachment, VolumeState::Mounted);
        let model = model_with(vec![slot, other], vec![card.clone()]);
        let notice = arrival_notice(&mut state, &card, &model).expect("a notice");
        assert_eq!(notice.primary, Some(ArrivalAction::Open));
        assert_eq!(
            notice.removal, None,
            "powering one slot off switches the other off, and a notification cannot say so first"
        );
    }

    #[test]
    fn a_watch_answers_at_once_when_the_model_has_already_moved_on() {
        let shared = shared_service(|state| state.revision = 9);
        let started = seeddesk_test_seal::hang_guard::now();
        let reply = handle(&shared, Request::Watch { seen: 4 });
        assert_eq!(reply.snapshot.revision, 9);
        assert!(
            seeddesk_test_seal::hang_guard::since(started) < wire::WATCH_WAIT,
            "a caller behind the model is not made to wait"
        );

        // A watch that is already up to date is woken by the next change
        // rather than waiting its whole budget out.
        let waiting = Arc::clone(&shared);
        let watching = WATCHING.subscribe().unwrap();
        let waiter = thread::spawn(move || handle(&waiting, Request::Watch { seen: 9 }));
        // The watch says so while it still holds the model's lock; the lock
        // taken below is then only free once the watch waits.
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
        assert!(
            seeddesk_wait::ready(&*watching, seeddesk_wait::Interest::Readable, &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            },)
            .unwrap()
        );
        {
            let mut service = shared.0.lock().expect("the device model lock");
            service.revision = 10;
        }
        shared.1.notify_all();
        let reply = waiter.join().expect("the waiting watch answers");
        assert_eq!(reply.snapshot.revision, 10);
    }

    #[test]
    fn a_files_own_name_is_what_the_sentences_use() {
        assert_eq!(display_name(Path::new("/home/x/ubuntu.iso")), "ubuntu.iso");
        assert_eq!(display_name(Path::new("/")), "this disk image");
    }
}
