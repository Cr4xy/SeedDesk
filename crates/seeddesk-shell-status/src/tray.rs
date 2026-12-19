//! Host-thread implementation of `org.kde`/`org.freedesktop` StatusNotifierWatcher and
//! `com.canonical.dbusmenu` so frame composition never blocks on clients.
//! File-named icons resolve via [`load_named_as_seen_by`] through each program's root because
//! launched programs have isolated `/tmp`.

use std::{
    collections::BTreeMap,
    io,
    os::fd::RawFd,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use seeddesk_core::desktop_protocol::ActivationTokenTarget;

use crate::dbus::{
    Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
    INTROSPECTABLE_INTERFACE, PEER_INTERFACE, PROPERTIES_INTERFACE,
};
use crate::icon::{self, Bitmap};

const WATCHER_PATH: &str = "/StatusNotifierWatcher";
/// The two names that watcher has, which are also the two interfaces it is
/// asked under. The desktop owns both, because a program looks for one of them
/// and shows nothing at all when it is the one nobody answers to.
const WATCHER_NAMES: [&str; 2] = [
    "org.kde.StatusNotifierWatcher",
    "org.freedesktop.StatusNotifierWatcher",
];
/// The two interfaces a program's own item carries — and, spelled the same
/// way, the two prefixes it names itself with, which is what lets the desktop
/// find the items that were already standing when it arrived.
const ITEM_INTERFACES: [&str; 2] = [
    "org.kde.StatusNotifierItem",
    "org.freedesktop.StatusNotifierItem",
];
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
/// Where an item stands when the program registered a name rather than a path.
const DEFAULT_ITEM_PATH: &str = "/StatusNotifierItem";
const PROCESSES: &str = "/proc";

/// How many items one bus may put on the desktop's tray, and how many the whole
/// desktop holds. The bar itself shows as many as it has room for; these bound
/// what a program in a loop can make the desktop hold in the first place.
const MAX_ITEMS_PER_BUS: usize = 16;
const MAX_ITEMS: usize = 32;

/// Grace period before giving up on a launched program's bus socket; bounds failed launches rather
/// than normal startup latency.
const BUS_ARRIVAL_GRACE: Duration = Duration::from_secs(20);
const BUS_JOIN: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.tray_bus_join");

/// Poll fallback timeouts for pending buses still starting up; active sockets and shell requests
/// wake the host thread immediately via the socket or nudge pipe.
const IDLE_POLL: Duration = Duration::from_secs(4);
const WAITING_POLL: Duration = Duration::from_millis(200);

/// Minimum per-item refresh interval to coalesce bursts from animating icons so clients cannot
/// drive D-Bus reads and bar redraws at their frame rate.
const REFRESH_INTERVAL: Duration = Duration::from_millis(100);

/// Holds moving state across gaps between animation frames until the 1s clock poll takes over.
const SETTLE_AFTER: Duration = Duration::from_secs(1);

/// How much of a program's menu the shell will hold: how many rows one list
/// may have, and how deep the lists may nest. Both are bounds on what a program
/// can make this desktop keep, not on any menu a person would use.
const MAX_MENU_ROWS: usize = 64;
const MAX_MENU_DEPTH: usize = 5;

/// Shell-facing tray item published by an external program on the bus, distinct from the shell
/// bar's own built-in tray items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedIcon {
    /// What names this exact item to the shell and back to this module. It is
    /// the bus it stands on and the object it stands at, so it is stable for as
    /// long as the item is, and means nothing outside this desktop.
    pub key: String,
    /// What the program calls itself, for the mark the shell draws when no
    /// picture arrived. Never drawn as text: a tray is a row of pictures, and
    /// this is only ever read for its first letter.
    pub title: String,
    pub tooltip: String,
    /// The program's icon, already fitted to the square the bar offers, or
    /// nothing when the program named a picture this desktop cannot read.
    pub icon: Option<Bitmap>,
    /// Whether the program says a press should open its menu rather than act.
    pub menu: bool,
    /// Program's menu rows; empty both when no menu is named and before the initial read completes.
    pub entries: Vec<MenuEntry>,
}

/// One row of a program's menu; `id` is an opaque program-chosen identifier passed back via
/// [`activate_with_token`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub checked: Option<bool>,
    /// Whether the row opens a list of its own. A program may say so before it
    /// has described that list: the rows arrive once the row is opened, which
    /// is the whole point of saying it separately.
    pub submenu: bool,
    pub children: Vec<MenuEntry>,
}

#[derive(Default)]
struct Shared {
    items: Vec<PublishedIcon>,
    activation_items: Vec<ActivationItem>,
    /// When that list last became a different list, which is the whole of what
    /// says a program's icon is still moving. Nothing until a program has put
    /// anything on the tray at all.
    moved_at: Option<Instant>,
    /// The ordinary bus directory and the broker's private launch root.
    directory: Option<(PathBuf, PathBuf)>,
    /// Set when the desktop has just started a program, so the host looks for
    /// that program's bus at once and keeps looking while it is starting.
    expecting: bool,
    requests: Vec<Request>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressKind {
    Activate,
    /// The press that asks the program to put up its own menu. Only ever sent
    /// to a program that describes no menu this shell could draw instead.
    ContextMenu,
    /// The middle button, which the protocol leaves entirely to the program.
    SecondaryActivate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActivationItem {
    key: String,
    process: Option<ActivationTokenTarget>,
    menu_path: String,
    menu: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivationAction {
    Press { x: i32, y: i32, kind: PressKind },
    Menu { entry: i32 },
}

/// One deliberate action, retained while the broker supplies its token. This
/// receipt is process-local and is never restored from generation history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedActivation {
    item: ActivationItem,
    action: ActivationAction,
    entry: Option<MenuEntry>,
}

impl PreparedActivation {
    pub fn target(&self) -> Option<ActivationTokenTarget> {
        self.item.process
    }
}

fn menu_entry_by_id(entries: &[MenuEntry], id: i32) -> Option<&MenuEntry> {
    entries.iter().find_map(|entry| {
        if entry.id == id {
            Some(entry)
        } else {
            menu_entry_by_id(&entry.children, id)
        }
    })
}

fn observed_process(processes: &Path, pid: u32) -> Option<ActivationTokenTarget> {
    let stat = std::fs::read_to_string(processes.join(pid.to_string()).join("stat")).ok()?;
    let fields = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .collect::<Vec<_>>();
    if matches!(fields.first().copied(), Some("Z" | "X" | "x")) {
        return None;
    }
    Some(ActivationTokenTarget::Process {
        pid,
        start_ticks: fields.get(19)?.parse().ok()?,
    })
}

fn prepare_activation_from(
    shared: &Shared,
    key: &str,
    action: ActivationAction,
) -> Option<PreparedActivation> {
    let item = shared
        .activation_items
        .iter()
        .find(|item| item.key == key)?
        .clone();
    let entry = match action {
        ActivationAction::Menu { entry } => {
            let icon = shared.items.iter().find(|item| item.key == key)?;
            Some(
                menu_entry_by_id(&icon.entries, entry)
                    .filter(|entry| entry.enabled && !entry.submenu && !entry.separator)?
                    .clone(),
            )
        }
        ActivationAction::Press { .. } => None,
    };
    Some(PreparedActivation {
        item,
        action,
        entry,
    })
}

pub fn prepare_activation(key: &str, action: ActivationAction) -> Option<PreparedActivation> {
    let host = HOST.get()?;
    with(&host.shared, |shared| {
        prepare_activation_from(shared, key, action)
    })
}

pub fn activate_with_token(activation: PreparedActivation, token: Option<String>) {
    if token.as_ref().is_some_and(|token| {
        token.is_empty() || token.contains('\0') || token.chars().any(char::is_control)
    }) {
        return;
    }
    request(Request::WithToken { activation, token });
}

enum Request {
    WithToken {
        activation: PreparedActivation,
        token: Option<String>,
    },
    /// A press on one item, at the point on screen it happened — which is
    /// where the program is entitled to put whatever it opens.
    Press {
        key: String,
        x: i32,
        y: i32,
        kind: PressKind,
    },
    /// The shell is about to show one of that item's lists — the menu itself,
    /// which is row zero, or the list one row opens. This is the program's one
    /// chance to say what is in it.
    Opening {
        key: String,
        entry: i32,
    },
    Activated {
        key: String,
        entry: i32,
    },
}

struct Host {
    shared: Arc<Mutex<Shared>>,
    /// The two ends of the pipe the desktop nudges the thread over. A poll that
    /// would otherwise sleep out its timeout returns at once when a launch or a
    /// press has something for it.
    nudge: RawFd,
    wake: RawFd,
    started: AtomicBool,
}

static HOST: OnceLock<Host> = OnceLock::new();

/// Starts the singleton tray host for the privilege-dropped `uid`. `size` is the bar icon square in
/// logical pixels; icons are pre-fitted so the shell never rescales.
pub fn adopt(uid: u32, size: u32) {
    let host = HOST.get_or_init(|| {
        let (wake, nudge) = pipe().unwrap_or_else(|error| {
            eprintln!("tray_host_unavailable error={error:#}");
            (-1, -1)
        });
        Host {
            shared: Arc::new(Mutex::new(Shared::default())),
            nudge,
            wake,
            // Disable the host thread if pipe creation failed, avoiding multi-second poll stalls.
            started: AtomicBool::new(wake < 0),
        }
    });
    if host.started.swap(true, Ordering::SeqCst) {
        return;
    }
    let shared = Arc::clone(&host.shared);
    let wake = host.wake;
    match std::thread::Builder::new()
        .name("seeddesk-tray".to_owned())
        .spawn(move || run(uid, size, &shared, wake))
    {
        Ok(_) => eprintln!("tray_host_started icon_size={size}"),
        Err(error) => eprintln!("tray_host_unstartable error={error:#}"),
    }
}

/// Join ordinary application buses and separately authorized launch buses.
/// Never add the latter to the directory shared with other desktop services.
pub fn watch(directory: PathBuf, launches: PathBuf) {
    let Some(host) = HOST.get() else {
        return;
    };
    with(&host.shared, |shared| {
        shared.directory = Some((directory, launches));
        shared.expecting = true;
    });
    nudge(host.nudge);
}

/// Notifies the host that a program just launched so it checks for the new bus immediately instead
/// of waiting for the idle poll.
pub fn expect_launch() {
    let Some(host) = HOST.get() else {
        return;
    };
    with(&host.shared, |shared| shared.expecting = true);
    nudge(host.nudge);
}

/// Everything the tray is showing, or nothing at all when this session has no
/// tray host — which is the one case where the desktop has no answer rather
/// than an empty one.
pub fn snapshot() -> Option<Vec<PublishedIcon>> {
    let host = HOST.get()?;
    Some(with(&host.shared, |shared| shared.items.clone()))
}

/// Whether tray items changed within [`SETTLE_AFTER`], keeping the desktop scheduling redraws
/// across multi-frame icon animations.
pub fn moving() -> bool {
    let Some(host) = HOST.get() else {
        return false;
    };
    with(&host.shared, |shared| {
        moving_at(shared, seeddesk_core::clock::behaviour())
    })
}

fn moving_at(shared: &Shared, now: Instant) -> bool {
    shared
        .moved_at
        .is_some_and(|moved| now.duration_since(moved) < SETTLE_AFTER)
}

/// Asks the program for menu `entry` (`0` for root) without blocking; the shell draws cached rows
/// now and updates on a later frame if new rows arrive.
pub fn opening_menu(key: &str, entry: i32) {
    request(Request::Opening {
        key: key.to_owned(),
        entry,
    });
}

fn request(request: Request) {
    let Some(host) = HOST.get() else {
        return;
    };
    with(&host.shared, |shared| shared.requests.push(request));
    nudge(host.nudge);
}

fn with<T>(shared: &Mutex<Shared>, act: impl FnOnce(&mut Shared) -> T) -> T {
    // A thread that panicked while holding this lock left the desktop's tray
    // list behind, not the desktop's state. Reading it is better than taking
    // the whole shell down with it.
    let mut guard = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    act(&mut guard)
}

fn pipe() -> Result<(RawFd, RawFd)> {
    let mut ends = [0 as libc::c_int; 2];
    // SAFETY: `ends` is exactly the two-element array pipe2 fills, and the
    // flags are the two this file's own reads and writes rely on.
    let created = unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
    if created != 0 {
        return Err(io::Error::last_os_error()).context("open the tray host's wake-up pipe");
    }
    Ok((ends[0], ends[1]))
}

fn nudge(write: RawFd) {
    if write < 0 {
        return;
    }
    let byte = 0u8;
    // SAFETY: one byte from a local this frame owns to a descriptor this module
    // opened. A full pipe means a wake-up is already pending, which is the same
    // outcome as writing another one.
    unsafe { libc::write(write, std::ptr::addr_of!(byte).cast(), 1) };
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Item {
    /// The bus name that owns the object, which is also what says the item is
    /// gone when that name loses its owner.
    service: String,
    /// Unique connection name (':x.y'), since signals arrive with the connection as sender rather
    /// than 'service'.
    owner: String,
    /// PID of the connection behind the item, used to resolve file-named icons inside the program's
    /// own `/tmp` namespace.
    process: Option<u32>,
    activation_process: Option<ActivationTokenTarget>,
    path: String,
    title: String,
    tooltip: String,
    icon: Option<Bitmap>,
    /// Whether the last reading left the item with a picture, and nothing
    /// before its first reading: what the journal says about an item is when
    /// that changes, including the first time it is read.
    pictured: Option<bool>,
    menu: bool,
    /// When the item arrived, which is the order the tray shows them in: a
    /// program that has been there all along keeps its place when another one
    /// appears beside it.
    order: u64,
    /// Which of the two item interfaces this program answers under. Both name
    /// the same properties, and a program serves exactly one of them, so this
    /// is which one it turned out to be.
    interface: usize,
    menu_path: String,
    menu_request: Option<u32>,
    entries: Vec<MenuEntry>,
    reading: Reading,
    menu_reading: Reading,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Query {
    serial: u32,
    deadline: Instant,
}

const TRAY_QUERY_REPLY: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.tray_query_reply");
const TRAY_QUERY_LIFETIME: Duration = Duration::from_secs(25);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Reading {
    wanted: bool,
    outstanding: Option<Query>,
    /// The earliest this may be asked again, which is what spreads a storm of
    /// announcements out into a steady reading.
    ready_at: Option<Instant>,
}

impl Item {
    fn adopt_owner(&mut self, owner: String) {
        if !self.owner.is_empty() && self.owner != owner {
            // A name's replacement has published none of the old owner's
            // menu, picture or process facts. Old in-flight reads are retired
            // by the bus before it asks this new connection for its own data.
            *self = Self {
                service: std::mem::take(&mut self.service),
                path: std::mem::take(&mut self.path),
                order: self.order,
                reading: Reading {
                    wanted: true,
                    ..Reading::default()
                },
                ..Self::default()
            };
        }
        self.owner = owner;
    }

    fn set_menu_path(&mut self, path: String) {
        if path != self.menu_path {
            self.menu_path = path;
            self.menu_request = None;
            self.entries.clear();
            self.menu_reading = Reading {
                wanted: !self.menu_path.is_empty(),
                ..Reading::default()
            };
        }
    }

    fn adopt_menu(&mut self, id: &str, reply: &Message) {
        if self.menu_request.is_none() || reply.reply_serial != self.menu_request {
            return;
        }
        self.menu_request = None;
        self.menu_reading.outstanding = None;
        if reply.kind == MessageKind::Error {
            // A program that names a menu it will not describe keeps its icon
            // and loses the menu, which is what the shell then falls back to
            // asking the program to open itself.
            eprintln!(
                "tray_menu_silent item={id} error={}",
                reply.error_name.clone().unwrap_or_default()
            );
            self.entries.clear();
            return;
        }
        // The reply is the menu's revision and its root, and the root itself is
        // never drawn: what the shell shows is the list hanging off it.
        let entries = reply
            .body
            .get(1)
            .map(|root| menu_children(root, 0))
            .unwrap_or_default();
        if entries != self.entries {
            eprintln!("tray_menu_ready item={id} rows={}", entries.len());
            self.entries = entries;
        }
    }

    fn interface(&self) -> &'static str {
        ITEM_INTERFACES[usize::from(self.interface > 0)]
    }
}

impl Reading {
    fn due(&self, now: Instant) -> bool {
        self.wanted && self.outstanding.is_none() && self.ready_at.is_none_or(|ready| ready <= now)
    }

    fn next(&self, now: Instant) -> Option<Instant> {
        if !self.wanted || self.outstanding.is_some() {
            return None;
        }
        Some(self.ready_at.unwrap_or(now))
    }

    fn asked(&mut self, now: Instant, serial: u32) {
        self.wanted = false;
        self.outstanding = Some(Query {
            serial,
            deadline: TRAY_QUERY_REPLY.deadline(TRAY_QUERY_LIFETIME),
        });
        self.ready_at = Some(now + REFRESH_INTERVAL);
    }
}

/// Retire timed-out and replaced queries without manufacturing fresh demand.
fn expire_queries(
    items: &mut BTreeMap<String, Item>,
    pending: &mut BTreeMap<u32, Pending>,
) -> usize {
    let mut expired = 0;
    for item in items.values_mut() {
        for (reading, menu) in [(&mut item.reading, false), (&mut item.menu_reading, true)] {
            if let Some(query) = reading
                .outstanding
                .filter(|query| TRAY_QUERY_REPLY.remaining(query.deadline).is_zero())
            {
                pending.remove(&query.serial);
                reading.outstanding = None;
                if menu {
                    item.menu_request = None;
                }
                expired += 1;
            }
        }
    }
    pending.retain(|serial, query| match query {
        Pending::Properties(id, _) => items.get(id).is_some_and(|item| {
            item.reading
                .outstanding
                .is_some_and(|q| q.serial == *serial)
        }),
        Pending::Menu(id) => items
            .get(id)
            .is_some_and(|item| item.menu_request == Some(*serial)),
        _ => true,
    });
    expired
}

enum Pending {
    /// The properties of one item, under the identity it is held by and the
    /// interface they were asked for under.
    Properties(String, usize),
    Menu(String),
    Owner(String),
    Process(String),
    /// The bus's list of every name on it, which is how the desktop finds the
    /// items that were already standing when it joined.
    Names,
    /// A call whose answer only has to be taken off the queue.
    Ignored,
}

/// State for one D-Bus connection. Items are keyed by service name plus object path because every
/// toolkit uses the same default path and would otherwise collide.
struct Bus {
    socket: PathBuf,
    confined: bool,
    // A restarted bus may reuse both its socket path and unique names.
    instance: String,
    connection: Connection,
    items: BTreeMap<String, Item>,
    pending: BTreeMap<u32, Pending>,
    timeout_report: Option<Instant>,
    /// Where each item's process's own root is found: [`PROCESSES`] on a
    /// desktop, and a directory standing in for it in a test.
    processes: PathBuf,
}

/// What one item is held under: the name that owns it and the object it stands
/// at, which is also exactly what the watcher reports it as.
fn item_id(service: &str, path: &str) -> String {
    format!("{service}{path}")
}

fn run(uid: u32, size: u32, shared: &Mutex<Shared>, wakeup: RawFd) {
    let mut buses: Vec<Bus> = Vec::new();
    let mut refused: BTreeMap<PathBuf, Attempt> = BTreeMap::new();
    let mut directory = None;
    let mut hurry_until = seeddesk_core::clock::behaviour();
    let mut order = 0u64;
    let mut published: Vec<PublishedIcon> = Vec::new();
    loop {
        let (named, expecting, requests) = with(shared, |state| {
            (
                state.directory.clone(),
                std::mem::take(&mut state.expecting),
                std::mem::take(&mut state.requests),
            )
        });
        if named.is_some() {
            directory = named;
        }
        if expecting {
            hurry_until = seeddesk_core::clock::behaviour() + BUS_ARRIVAL_GRACE;
        }
        if let Some((directory, launches)) = &directory {
            join_sockets(
                directory,
                launches,
                uid,
                Path::new(PROCESSES),
                &mut buses,
                &mut refused,
            );
        }

        for request in requests {
            for bus in &mut buses {
                bus.carry_out(&request);
            }
        }

        for bus in &mut buses {
            bus.serve(size, &mut order);
        }
        buses.retain(|bus| !bus.connection.is_closed());

        publish(
            shared,
            &mut published,
            collected(&buses),
            seeddesk_core::clock::behaviour(),
        );
        with(shared, |state| {
            state.activation_items = buses
                .iter()
                .flat_map(|bus| {
                    bus.items
                        .iter()
                        .filter_map(|(id, item)| bus.activation_item(id, item))
                })
                .collect()
        });

        let now = seeddesk_core::clock::behaviour();
        let mut timeout = if now < hurry_until {
            WAITING_POLL
        } else {
            IDLE_POLL
        };
        // A reading held back by the interval is the one thing waiting on this
        // thread rather than on a program, so the sleep ends when it is due.
        if let Some(due) = buses.iter().filter_map(|bus| bus.due(now)).min() {
            timeout = timeout.min(due.saturating_duration_since(now));
        }
        if let Some(wait) = buses.iter().filter_map(Bus::query_wait).min() {
            timeout = timeout.min(wait);
        }
        wait(&buses, wakeup, timeout);
    }
}

/// Publishes the tray list and updates the movement timestamp only when the list changes,
/// preventing apps that emit redundant icon signals with identical pixels from keeping the desktop
/// redrawing.
fn publish(
    shared: &Mutex<Shared>,
    published: &mut Vec<PublishedIcon>,
    items: Vec<PublishedIcon>,
    now: Instant,
) {
    if items == *published {
        return;
    }
    published.clone_from(&items);
    with(shared, |state| {
        state.items = items;
        state.moved_at = Some(now);
    });
}

/// Joins unjoined sockets in the bus directory. Retries refused connections in case the program is
/// still binding, then sweeps stale leftover sockets after timeout.
fn join_sockets(
    directory: &std::path::Path,
    launches: &Path,
    uid: u32,
    processes: &Path,
    buses: &mut Vec<Bus>,
    refused: &mut BTreeMap<PathBuf, Attempt>,
) {
    let dirs = std::iter::once(directory.to_owned()).chain(
        seeddesk_core::app_sandbox_launch::tray_bus_directories(launches),
    );
    let mut present = Vec::new();
    for entry in dirs.flat_map(std::fs::read_dir).flatten().flatten() {
        use std::os::unix::fs::FileTypeExt;
        if !entry.file_type().is_ok_and(|kind| kind.is_socket()) {
            continue;
        }
        let socket = entry.path();
        let confined = socket.parent() != Some(directory);
        present.push(socket.clone());
        if buses.iter().any(|bus| bus.socket == socket) {
            continue;
        }
        let attempt = *refused.entry(socket.clone()).or_insert(Attempt {
            first_seen: BUS_JOIN.now(),
            given_up: false,
        });
        // A socket already given up on is left exactly as it is, so a leftover
        // this desktop could not remove costs one line in the journal rather
        // than one every time it looks.
        if attempt.given_up {
            continue;
        }
        match Bus::join(socket.clone(), uid, processes, confined) {
            Ok(bus) => {
                eprintln!("tray_bus_joined socket={}", socket.display());
                buses.push(bus);
                refused.remove(&socket);
            }
            Err(error) => {
                if BUS_JOIN.since(attempt.first_seen) < BUS_ARRIVAL_GRACE {
                    continue;
                }
                refused.insert(
                    socket.clone(),
                    Attempt {
                        given_up: true,
                        ..attempt
                    },
                );
                eprintln!(
                    "tray_bus_abandoned socket={} error={error:#}",
                    socket.display()
                );
                // Socket outlived its bus daemon; the desktop is the only process left to unlink
                // the stale file.
                if !confined {
                    let _ = std::fs::remove_file(&socket);
                }
            }
        }
    }
    refused.retain(|socket, _| present.contains(socket));
}

#[derive(Clone, Copy)]
struct Attempt {
    first_seen: Instant,
    given_up: bool,
}

/// Collects items across all buses sorted oldest-first by registration sequence so new programs do
/// not reshuffle existing tray icons.
fn collected(buses: &[Bus]) -> Vec<PublishedIcon> {
    let mut collected: Vec<(u64, PublishedIcon)> = buses
        .iter()
        .flat_map(|bus| {
            bus.items.iter().map(|(id, item)| {
                (
                    item.order,
                    PublishedIcon {
                        key: bus.item_key(id, &item.owner),
                        title: item.title.clone(),
                        tooltip: item.tooltip.clone(),
                        icon: item.icon.clone(),
                        menu: item.menu,
                        entries: item.entries.clone(),
                    },
                )
            })
        })
        .collect();
    collected.sort_by(|(left, one), (right, other)| {
        left.cmp(right).then_with(|| one.key.cmp(&other.key))
    });
    collected
        .into_iter()
        .map(|(_, item)| item)
        .take(MAX_ITEMS)
        .collect()
}

/// Includes bus instance and unique owner so replacement owners never inherit held activations.
fn item_key(
    socket: &std::path::Path,
    instance: &str,
    id: &str,
    owner: &str,
    registration: u64,
) -> String {
    format!(
        "{}\u{1}{instance}\u{1}{id}\u{1}{owner}\u{1}{registration}",
        socket.display()
    )
}

fn wait(buses: &[Bus], wakeup: RawFd, timeout: Duration) {
    let mut fds: Vec<libc::pollfd> = buses
        .iter()
        .map(|bus| libc::pollfd {
            fd: bus.connection.fd(),
            events: libc::POLLIN
                | if bus.connection.wants_write() {
                    libc::POLLOUT
                } else {
                    0
                },
            revents: 0,
        })
        .collect();
    if wakeup >= 0 {
        fds.push(libc::pollfd {
            fd: wakeup,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    if fds.is_empty() {
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt with no connection and no wake descriptor, the tray's next
        // timer is all there is to wait for
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(timeout));
        return;
    }
    let milliseconds = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: the array and its length come from the vector above, and every
    // descriptor in it is owned by a connection this thread holds.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, milliseconds) };
    if ready > 0 && wakeup >= 0 {
        // Everything the nudge carries is the fact that it happened, so the
        // pipe is emptied and the byte thrown away.
        let mut drain = [0u8; 64];
        // SAFETY: a read of at most the buffer's length into a buffer this
        // frame owns, on a descriptor opened non-blocking.
        while unsafe { libc::read(wakeup, drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
    }
}

impl Bus {
    fn item_key(&self, id: &str, owner: &str) -> String {
        item_key(
            &self.socket,
            &self.instance,
            id,
            owner,
            self.items.get(id).map_or(0, |item| item.order),
        )
    }

    fn activation_item(&self, id: &str, item: &Item) -> Option<ActivationItem> {
        item.owner.starts_with(':').then_some(())?;
        Some(ActivationItem {
            key: self.item_key(id, &item.owner),
            process: item.activation_process,
            menu_path: item.menu_path.clone(),
            menu: item.menu,
        })
    }
    fn join(socket: PathBuf, uid: u32, processes: &Path, confined: bool) -> Result<Self> {
        let connection = Connection::open(&socket, uid)?;
        let mut bus = Bus {
            instance: uuid::Uuid::new_v4().simple().to_string(),
            socket,
            confined,
            connection,
            items: BTreeMap::new(),
            pending: BTreeMap::new(),
            timeout_report: None,
            processes: processes.to_path_buf(),
        };
        for name in WATCHER_NAMES {
            bus.own(name)?;
        }
        bus.own(&format!(
            "org.kde.StatusNotifierHost-{}",
            std::process::id()
        ))?;
        for rule in [
            "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged'".to_owned(),
            format!("type='signal',interface='{}'", ITEM_INTERFACES[0]),
            format!("type='signal',interface='{}'", ITEM_INTERFACES[1]),
            format!("type='signal',interface='{MENU_INTERFACE}'"),
        ] {
            let serial = bus.connection.send(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                    .with_body(vec![Value::Str(rule)]),
            )?;
            bus.pending.insert(serial, Pending::Ignored);
        }
        // On shell restart, existing apps stay on the bus: announcing the host triggers
        // re-registration for apps watching it, while querying existing names catches those that do
        // not.
        for interface in WATCHER_NAMES {
            bus.connection.send(Message::signal(
                WATCHER_PATH,
                interface,
                "StatusNotifierHostRegistered",
            ))?;
        }
        let listed = bus.connection.send(Message::call(
            BUS_SERVICE,
            BUS_PATH,
            BUS_INTERFACE,
            "ListNames",
        ))?;
        bus.pending.insert(listed, Pending::Names);
        bus.connection.flush()?;
        Ok(bus)
    }

    /// Takes one name on this bus. A name the desktop cannot have is a desktop
    /// that has no business pretending to be the tray, so it is a failure of
    /// the join rather than something to carry on without.
    fn own(&mut self, name: &str) -> Result<()> {
        let serial = self.connection.send(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                .with_body(vec![Value::Str(name.to_owned()), Value::Uint32(0)]),
        )?;
        self.pending.insert(serial, Pending::Ignored);
        Ok(())
    }

    fn serve(&mut self, size: u32, order: &mut u64) {
        if let Err(error) = self.pump(size, order) {
            eprintln!(
                "tray_bus_lost socket={} error={error:#}",
                self.socket.display()
            );
            self.connection.close();
            self.items.clear();
        }
    }

    fn pump(&mut self, size: u32, order: &mut u64) -> Result<()> {
        self.expire_queries();
        self.connection.flush()?;
        for message in self.connection.receive()? {
            self.dispatch(&message, size)?;
        }
        // Every item the pass took on gets its place in the tray's order here,
        // once, however it arrived: registered by its program, listed by the
        // bus, or already standing.
        self.number(order);
        self.expire_queries();
        self.ask(seeddesk_core::clock::behaviour());
        self.connection.flush()
    }

    fn expire_queries(&mut self) {
        let expired = expire_queries(&mut self.items, &mut self.pending);
        if expired != 0
            && self
                .timeout_report
                .is_none_or(|at| TRAY_QUERY_REPLY.remaining(at).is_zero())
        {
            eprintln!("tray_query_timeout count={expired}");
            self.timeout_report = Some(TRAY_QUERY_REPLY.deadline(TRAY_QUERY_LIFETIME));
        }
    }

    fn query_wait(&self) -> Option<Duration> {
        self.items
            .values()
            .flat_map(|item| [item.reading.outstanding, item.menu_reading.outstanding])
            .flatten()
            .map(|query| TRAY_QUERY_REPLY.remaining(query.deadline))
            .min()
    }

    fn ask(&mut self, now: Instant) {
        let asking: Vec<(String, bool, bool)> = self
            .items
            .iter()
            .map(|(id, item)| {
                (
                    id.clone(),
                    item.reading.due(now),
                    item.menu_reading.due(now) && !item.menu_path.is_empty(),
                )
            })
            .filter(|(_, properties, menu)| *properties || *menu)
            .collect();
        for (id, properties, menu) in asking {
            if properties {
                self.read_properties(&id, now);
            }
            if menu {
                self.read_menu(&id, now);
            }
        }
    }

    fn due(&self, now: Instant) -> Option<Instant> {
        self.items
            .values()
            .flat_map(|item| {
                [
                    item.reading.next(now),
                    (!item.menu_path.is_empty())
                        .then(|| item.menu_reading.next(now))
                        .flatten(),
                ]
            })
            .flatten()
            .min()
    }

    fn dispatch(&mut self, message: &Message, size: u32) -> Result<()> {
        match message.kind {
            MessageKind::MethodCall => self.answer(message)?,
            MessageKind::MethodReturn | MessageKind::Error => {
                if let Some(reply_serial) = message.reply_serial {
                    match self.pending.remove(&reply_serial) {
                        Some(Pending::Properties(id, interface)) => {
                            self.adopt_properties(&id, interface, message, size);
                        }
                        Some(Pending::Menu(id)) => self.adopt_menu(&id, message),
                        Some(Pending::Owner(id)) => {
                            let owner = message
                                .body
                                .first()
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            if let Some(item) = self.items.get_mut(&id) {
                                item.adopt_owner(owner.clone());
                            }
                            self.ask_process(&id, &owner);
                        }
                        Some(Pending::Process(id)) => self.adopt_process(&id, message),
                        Some(Pending::Names) => self.adopt_names(message),
                        Some(Pending::Ignored) | None => {}
                    }
                }
            }
            MessageKind::Signal => self.adopt_signal(message),
        }
        Ok(())
    }

    fn answer(&mut self, call: &Message) -> Result<()> {
        let watcher = |member: &str| {
            WATCHER_NAMES
                .iter()
                .any(|interface| call.is(interface, member))
        };
        let reply = if watcher("RegisterStatusNotifierItem") {
            let named = call
                .body
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            self.register(call.sender.as_deref().unwrap_or_default(), named);
            Message::reply_to(call, Vec::new())
        } else if watcher("RegisterStatusNotifierHost") {
            // The desktop is the host on this bus. A second one is not refused
            // — nothing about another program watching the same items harms
            // this one — but nothing is done about it either.
            Message::reply_to(call, Vec::new())
        } else if call.is(PROPERTIES_INTERFACE, "Get") {
            let name = call.body.get(1).and_then(Value::as_str).unwrap_or_default();
            match self.property(name) {
                Some(value) => Message::reply_to(call, vec![Value::Variant(Box::new(value))]),
                None => Message::error_to(
                    call,
                    "org.freedesktop.DBus.Error.UnknownProperty",
                    "the desktop's tray watcher has no such property",
                ),
            }
        } else if call.is(PROPERTIES_INTERFACE, "GetAll") {
            Message::reply_to(
                call,
                vec![Value::Array {
                    element: "{sv}".to_owned(),
                    items: WATCHER_PROPERTIES
                        .iter()
                        .filter_map(|name| {
                            Some(Value::DictEntry(
                                Box::new(Value::Str((*name).to_owned())),
                                Box::new(Value::Variant(Box::new(self.property(name)?))),
                            ))
                        })
                        .collect(),
                }],
            )
        } else if call.is(INTROSPECTABLE_INTERFACE, "Introspect") {
            Message::reply_to(call, vec![Value::Str(INTROSPECTION.to_owned())])
        } else if call.is(PEER_INTERFACE, "Ping") {
            Message::reply_to(call, Vec::new())
        } else {
            Message::error_to(
                call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "the desktop's tray watcher does not answer that",
            )
        };
        self.connection.send(reply)?;
        Ok(())
    }

    fn property(&self, name: &str) -> Option<Value> {
        match name {
            "RegisteredStatusNotifierItems" => Some(Value::strings(
                self.items
                    .values()
                    .map(|item| format!("{}{}", item.service, item.path)),
            )),
            // The desktop joined this bus in order to be the host, so there is
            // one for as long as this connection stands.
            "IsStatusNotifierHostRegistered" => Some(Value::Bool(true)),
            "ProtocolVersion" => Some(Value::Int32(0)),
            _ => None,
        }
    }

    /// Registers an item. Under StatusNotifierWatcher, the argument is either a bus service name or
    /// an object path; the omitted half comes from the sender or default path.
    fn register(&mut self, sender: &str, named: &str) {
        let (service, path) = if named.starts_with('/') {
            (sender.to_owned(), named.to_owned())
        } else if named.is_empty() {
            (sender.to_owned(), DEFAULT_ITEM_PATH.to_owned())
        } else {
            (named.to_owned(), DEFAULT_ITEM_PATH.to_owned())
        };
        // Never let the application point the host at an unrelated service.
        if self.confined && service != sender && !service.starts_with("org.kde.StatusNotifierItem.")
        {
            return;
        }
        if service.is_empty() {
            return;
        }
        let id = item_id(&service, &path);
        if !self.items.contains_key(&id) && self.items.len() >= MAX_ITEMS_PER_BUS {
            eprintln!(
                "tray_item_refused socket={} items={}",
                self.socket.display(),
                self.items.len()
            );
            return;
        }
        let item = self.items.entry(id.clone()).or_default();
        item.service.clone_from(&service);
        item.path.clone_from(&path);
        let process_unknown = item.process.is_none();
        // Initial registration reads immediately, while subsequent re-registrations (such as
        // toolkits retrying every frame) still respect the refresh interval throttle.
        item.reading.wanted = true;
        // Well-known bus names require resolving the unique connection owner (':' prefix) so
        // subsequent signals and owner-loss events from that connection match this item.
        if service.starts_with(':') {
            item.owner.clone_from(&service);
        } else if item.owner.is_empty() {
            if let Ok(serial) = self.connection.send(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                    .with_body(vec![Value::Str(service.clone())]),
            ) {
                self.pending.insert(serial, Pending::Owner(id.clone()));
            }
        }
        // Queried before the first property read so the bus daemon's fast PID reply arrives before
        // the program's icon properties, enabling process-root resolution on the first read.
        if process_unknown && service.starts_with(':') {
            self.ask_process(&id, &service);
        }
        for interface in WATCHER_NAMES {
            let announcement =
                Message::signal(WATCHER_PATH, interface, "StatusNotifierItemRegistered")
                    .with_body(vec![Value::Str(item_id(&service, &path))]);
            let _ = self.connection.send(announcement);
        }
    }

    /// Asks the bus which process stands behind the name an item is held
    /// under, so that a file the item names is looked for where that process
    /// sees it.
    fn ask_process(&mut self, id: &str, service: &str) {
        if let Ok(serial) = self.connection.send(
            Message::call(
                BUS_SERVICE,
                BUS_PATH,
                BUS_INTERFACE,
                "GetConnectionUnixProcessID",
            )
            .with_body(vec![Value::Str(service.to_owned())]),
        ) {
            self.pending.insert(serial, Pending::Process(id.to_owned()));
        }
    }

    /// Adopts the item's PID; triggers a re-read if properties already arrived without it or the
    /// PID changed, and falls back to the desktop's filesystem view on refusal.
    fn adopt_process(&mut self, id: &str, reply: &Message) {
        let Some(item) = self.items.get_mut(id) else {
            return;
        };
        let process = (reply.kind != MessageKind::Error)
            .then(|| reply.body.first().and_then(Value::as_i64))
            .flatten()
            .and_then(|process| u32::try_from(process).ok())
            .filter(|process| *process != 0);
        if process.is_none() {
            return;
        }
        item.process = process;
        item.activation_process = process.and_then(|pid| observed_process(&self.processes, pid));
        if item.reading.outstanding.is_none() {
            item.reading.wanted = true;
        }
    }

    fn read_properties(&mut self, id: &str, now: Instant) {
        let Some(item) = self.items.get_mut(id) else {
            return;
        };
        item.reading.wanted = false;
        item.reading.ready_at = Some(now + REFRESH_INTERVAL);
        let (service, path, interface, spelling) = (
            item.service.clone(),
            item.path.clone(),
            item.interface,
            item.interface().to_owned(),
        );
        match self.connection.send(
            Message::call(&service, &path, PROPERTIES_INTERFACE, "GetAll")
                .with_body(vec![Value::Str(spelling)]),
        ) {
            Ok(serial) => {
                self.items.get_mut(id).unwrap().reading.asked(now, serial);
                self.pending
                    .insert(serial, Pending::Properties(id.to_owned(), interface));
            }
            Err(error) => {
                eprintln!("tray_item_unreadable item={id} error={error:#}");
                if let Some(item) = self.items.get_mut(id) {
                    item.reading.outstanding = None;
                }
            }
        }
    }

    /// Parses an item's property reply; an error or empty map indicates the wrong protocol
    /// interface (KDE vs Freedesktop), prompting a retry on the other.
    fn adopt_properties(&mut self, id: &str, interface: usize, reply: &Message, size: u32) {
        let Some(item) = self.items.get_mut(id) else {
            return;
        };
        if item
            .reading
            .outstanding
            .is_none_or(|query| reply.reply_serial != Some(query.serial))
        {
            return;
        }
        item.reading.outstanding = None;
        let properties = (reply.kind != MessageKind::Error)
            .then(|| reply.body.first())
            .flatten()
            .filter(|properties| {
                properties
                    .as_array()
                    .is_some_and(|entries| !entries.is_empty())
            });
        let Some(properties) = properties else {
            // Fall back from kde (0) to freedesktop (1) once; never swap back to avoid looping if
            // both refuse.
            if interface == 0 && item.interface == 0 {
                item.interface = 1;
                item.reading.wanted = true;
                item.reading.ready_at = None;
                return;
            }
            // An item that cannot say what it looks like still stands on the
            // bar: it registered, so the program has something to show, and the
            // shell shows it under the program's own mark.
            eprintln!(
                "tray_item_silent item={id} error={}",
                reply.error_name.clone().unwrap_or_default()
            );
            return;
        };
        let text = |name: &str| {
            properties
                .entry(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let status = text("Status");
        // Toolkits send "/" to mean no menu because DBus object paths cannot be empty.
        let menu_path = properties
            .entry("Menu")
            .and_then(Value::as_str)
            .filter(|path| path.starts_with('/') && *path != "/")
            .unwrap_or_default()
            .to_owned();
        item.set_menu_path(menu_path);
        item.title = match (text("Title"), text("Id")) {
            (title, _) if !title.is_empty() => title,
            (_, id) => id,
        };
        item.tooltip = tooltip_text(properties.entry("ToolTip"));
        item.menu = properties
            .entry("ItemIsMenu")
            .is_some_and(|value| value == &Value::Bool(true));
        let attention = status == "NeedsAttention";
        let name = if attention {
            let name = text("AttentionIconName");
            if name.is_empty() {
                text("IconName")
            } else {
                name
            }
        } else {
            text("IconName")
        };
        let theme = text("IconThemePath");
        let root = item
            .process
            .map(|process| self.processes.join(process.to_string()).join("root"));
        let named = if self.confined {
            // Accept theme names and inline pixels, never a host file path.
            (!name.contains('/') && name != "..")
                .then(|| icon::load_named(&name, None, size))
                .flatten()
        } else {
            load_named_as_seen_by(&name, &theme, root.as_deref(), size)
        };
        let sent = properties
            .entry(if attention {
                "AttentionIconPixmap"
            } else {
                "IconPixmap"
            })
            .and_then(|pixmaps| best_pixmap(pixmaps, size));
        let (named_found, sent_found) = (named.is_some(), sent.is_some());
        item.icon = named
            .or(sent)
            .map(|picture| picture.fitted(size))
            .filter(|picture| !picture.is_blank());
        // Log only icon-presence transitions to avoid journal spam on animated icons, recording
        // offered vs resolved icon forms to diagnose fallback initials.
        let pictured = item.icon.is_some();
        if item.pictured != Some(pictured) {
            item.pictured = Some(pictured);
            eprintln!(
                "tray_item_ready item={id} icon={} status={status} icon_name={} \
                 icon_theme_path={} process_root={} named_found={named_found} \
                 pixmap_found={sent_found}",
                if pictured { "drawn" } else { "named" },
                !name.is_empty(),
                !theme.is_empty(),
                root.is_some(),
            );
        }
    }

    /// Adopts pre-existing bus names via ListNames when joining, preserving tray icons from
    /// programs that do not re-register across a shell generation replacement.
    fn adopt_names(&mut self, reply: &Message) {
        let Some(names) = reply.body.first().and_then(Value::as_array) else {
            return;
        };
        let standing: Vec<String> = names
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| {
                ITEM_INTERFACES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            })
            .map(ToOwned::to_owned)
            .collect();
        for name in standing {
            self.register("", &name);
        }
    }

    /// Fetches the entire menu tree in one round trip to avoid showing half-drawn submenus; tree
    /// bounds are enforced when parsing the reply.
    fn read_menu(&mut self, id: &str, now: Instant) {
        let Some(item) = self.items.get_mut(id) else {
            return;
        };
        item.menu_reading.wanted = false;
        item.menu_reading.ready_at = Some(now + REFRESH_INTERVAL);
        let (service, path) = (item.service.clone(), item.menu_path.clone());
        let call = Message::call(&service, &path, MENU_INTERFACE, "GetLayout").with_body(vec![
            Value::Int32(0),
            Value::Int32(-1),
            Value::strings(MENU_PROPERTIES.iter().map(|name| (*name).to_owned())),
        ]);
        match self.connection.send(call) {
            Ok(serial) => {
                item.menu_reading.asked(now, serial);
                item.menu_request = Some(serial);
                self.pending.insert(serial, Pending::Menu(id.to_owned()));
            }
            Err(error) => {
                eprintln!("tray_menu_unreadable item={id} error={error:#}");
                if let Some(item) = self.items.get_mut(id) {
                    item.menu_request = None;
                    item.menu_reading.outstanding = None;
                }
            }
        }
    }

    fn adopt_menu(&mut self, id: &str, reply: &Message) {
        let Some(item) = self.items.get_mut(id) else {
            return;
        };
        item.adopt_menu(id, reply);
    }

    fn adopt_signal(&mut self, signal: &Message) {
        if signal.interface.as_deref() == Some(BUS_INTERFACE)
            && signal.member.as_deref() == Some("NameOwnerChanged")
        {
            let name = signal
                .body
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            let new_owner = signal
                .body
                .get(2)
                .and_then(Value::as_str)
                .unwrap_or_default();
            if new_owner.is_empty() {
                // Remove the item if either its advertised service name or underlying unique
                // connection loses its owner.
                self.items.retain(|id, item| {
                    let gone = item.service == name || item.owner == name;
                    if gone {
                        eprintln!("tray_item_withdrawn item={id}");
                    }
                    !gone
                });
                return;
            }
            // When a service name changes owner, switch tracking to the new connection and re-query
            // its PID for process-relative icon paths.
            let mut moved = Vec::new();
            for (id, item) in self
                .items
                .iter_mut()
                .filter(|(_, item)| item.service == name)
            {
                if item.owner != new_owner {
                    item.adopt_owner(new_owner.to_owned());
                    moved.push(id.clone());
                }
            }
            for id in moved {
                self.pending.retain(|_, pending| match pending {
                    Pending::Owner(about)
                    | Pending::Process(about)
                    | Pending::Properties(about, _)
                    | Pending::Menu(about) => about != &id,
                    _ => true,
                });
                self.ask_process(&id, new_owner);
            }
            return;
        }
        let interface = signal.interface.as_deref().unwrap_or_default();
        let about_the_item = ITEM_INTERFACES.contains(&interface);
        let about_the_menu = interface == MENU_INTERFACE;
        if !about_the_item && !about_the_menu {
            return;
        }
        // Any item signal simply marks a full property re-read as wanted without reading
        // immediately, keeping animated or noisy apps throttled.
        let sender = signal.sender.clone().unwrap_or_default();
        for item in self
            .items
            .values_mut()
            .filter(|item| item.service == sender || item.owner == sender)
        {
            if about_the_item {
                item.reading.wanted = true;
            } else {
                item.menu_reading.wanted = true;
            }
        }
    }

    fn number(&mut self, order: &mut u64) {
        for item in self.items.values_mut() {
            if item.order == 0 {
                *order += 1;
                item.order = *order;
            }
        }
    }

    fn carry_out(&mut self, request: &Request) {
        if let Request::WithToken { activation, token } = request {
            let Some((id, item)) = self
                .items
                .iter()
                .find(|(id, item)| self.item_key(id, &item.owner) == activation.item.key)
            else {
                return;
            };
            if self.activation_item(id, item).as_ref() != Some(&activation.item)
                || activation.item.process.is_some_and(|expected| {
                    item.process
                        .and_then(|pid| observed_process(&self.processes, pid))
                        != Some(expected)
                })
                || match &activation.action {
                    ActivationAction::Menu { entry } => {
                        menu_entry_by_id(&item.entries, *entry) != activation.entry.as_ref()
                    }
                    ActivationAction::Press { .. } => false,
                }
            {
                return;
            }
            // Both calls go to this same unique owner over this same retained
            // connection. Never send the action if token delivery failed.
            if let Some(token) = token {
                if self
                    .connection
                    .send(
                        Message::call(
                            &item.owner,
                            &item.path,
                            item.interface(),
                            "ProvideXdgActivationToken",
                        )
                        .with_body(vec![Value::Str(token.clone())])
                        .without_reply(),
                    )
                    .is_err()
                {
                    return;
                }
            }
            let request = match &activation.action {
                ActivationAction::Press { x, y, kind } => Request::Press {
                    key: activation.item.key.clone(),
                    x: *x,
                    y: *y,
                    kind: *kind,
                },
                ActivationAction::Menu { entry } => Request::Activated {
                    key: activation.item.key.clone(),
                    entry: *entry,
                },
            };
            self.carry_out(&request);
            return;
        }
        let key = match request {
            Request::WithToken { .. } => unreachable!("token receipt was checked above"),
            Request::Press { key, .. }
            | Request::Opening { key, .. }
            | Request::Activated { key, .. } => key,
        };
        let Some((id, item)) = self
            .items
            .iter()
            .find(|(id, item)| self.item_key(id, &item.owner) == *key)
            .map(|(id, item)| (id.clone(), item.clone()))
        else {
            return;
        };
        if !item.owner.starts_with(':') {
            return;
        }
        let sent = match request {
            Request::WithToken { .. } => unreachable!("token receipt was checked above"),
            Request::Press { x, y, kind, .. } => {
                let member = match kind {
                    PressKind::Activate => "Activate",
                    PressKind::ContextMenu => "ContextMenu",
                    PressKind::SecondaryActivate => "SecondaryActivate",
                };
                eprintln!("tray_item_pressed path={} member={member}", item.path);
                self.connection.send(
                    Message::call(&item.owner, &item.path, item.interface(), member)
                        .with_body(vec![Value::Int32(*x), Value::Int32(*y)])
                        .without_reply(),
                )
            }
            // Always refresh the menu on open regardless of AboutToShow's return flag, as programs
            // may populate menus lazily when asked.
            Request::Opening { .. } if item.menu_path.is_empty() => return,
            Request::Opening { entry, .. } => {
                if let Some(item) = self.items.get_mut(&id) {
                    item.menu_reading.wanted = true;
                    item.menu_reading.ready_at = None;
                }
                self.connection.send(
                    Message::call(&item.owner, &item.menu_path, MENU_INTERFACE, "AboutToShow")
                        .with_body(vec![Value::Int32(*entry)])
                        .without_reply(),
                )
            }
            Request::Activated { entry, .. } if item.menu_path.is_empty() => {
                let _ = entry;
                return;
            }
            Request::Activated { entry, .. } => {
                eprintln!("tray_menu_activated path={} entry={entry}", item.menu_path);
                self.connection.send(
                    Message::call(&item.owner, &item.menu_path, MENU_INTERFACE, "Event")
                        .with_body(vec![
                            Value::Int32(*entry),
                            Value::Str("clicked".to_owned()),
                            Value::Variant(Box::new(Value::Str(String::new()))),
                            Value::Uint32(0),
                        ])
                        .without_reply(),
                )
            }
        };
        if let Err(error) = sent {
            eprintln!("tray_item_unreachable item={id} error={error:#}");
        }
    }
}

/// What a menu row is asked to say about itself. The list is stated rather than
/// left empty — which would mean every property — because a shell draws these
/// and nothing else.
const MENU_PROPERTIES: [&str; 7] = [
    "type",
    "label",
    "enabled",
    "visible",
    "toggle-type",
    "toggle-state",
    "children-display",
];

/// Parses dbusmenu child nodes `(id, props, variant_children)`, dropping rows marked invisible so
/// hidden items are never rendered.
fn menu_children(node: &Value, depth: usize) -> Vec<MenuEntry> {
    if depth >= MAX_MENU_DEPTH {
        return Vec::new();
    }
    let Some(fields) = node.as_struct() else {
        return Vec::new();
    };
    let Some(children) = fields.get(2).and_then(Value::as_array) else {
        return Vec::new();
    };
    children
        .iter()
        .filter_map(|child| menu_entry(child, depth + 1))
        .take(MAX_MENU_ROWS)
        .collect()
}

fn menu_entry(node: &Value, depth: usize) -> Option<MenuEntry> {
    let fields = node.as_struct()?;
    let id = i32::try_from(fields.first().and_then(Value::as_i64)?).ok()?;
    let properties = fields.get(1)?;
    let text = |name: &str| {
        properties
            .entry(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let flag = |name: &str, default: bool| {
        properties
            .entry(name)
            .map_or(default, |value| value == &Value::Bool(true))
    };
    if !flag("visible", true) {
        return None;
    }
    let separator = text("type") == "separator";
    let toggle = text("toggle-type");
    let children = menu_children(node, depth);
    Some(MenuEntry {
        id,
        // Strip GTK/dbusmenu keyboard mnemonic underscores ('_X' -> 'X', '__' -> '_') since this
        // shell does not render mnemonics.
        label: without_mnemonics(text("label")),
        enabled: flag("enabled", true) && !separator,
        separator,
        checked: (!toggle.is_empty()).then(|| {
            properties
                .entry("toggle-state")
                .and_then(Value::as_i64)
                .unwrap_or_default()
                > 0
        }),
        submenu: text("children-display") == "submenu" || !children.is_empty(),
        children,
    })
}

fn without_mnemonics(label: &str) -> String {
    let mut plain = String::with_capacity(label.len());
    let mut characters = label.chars();
    while let Some(character) = characters.next() {
        if character != '_' {
            plain.push(character);
            continue;
        }
        match characters.next() {
            Some('_') => plain.push('_'),
            Some(marked) => plain.push(marked),
            None => {}
        }
    }
    plain
}

/// Sandboxed apps (e.g. Chromium when GNOME_DESKTOP_SESSION_ID is set) write icons to a private
/// /tmp, so look under /proc/<pid>/root first.
fn load_named_as_seen_by(
    name: &str,
    theme: &str,
    root: Option<&Path>,
    size: u32,
) -> Option<Bitmap> {
    let Some(root) = root else {
        return icon::load_named(name, Some(theme), size);
    };
    if Path::new(name).is_absolute() {
        return seen_from(root, name)
            .and_then(|inside| icon::load_named(&inside, None, size))
            .or_else(|| icon::load_named(name, None, size));
    }
    // One search over every directory in order, so that the first one holding
    // the picture ends it, exactly as a search of the program's own list does.
    let directories: Vec<String> = theme
        .split(':')
        .filter(|directory| !directory.is_empty())
        .flat_map(|directory| [seen_from(root, directory), Some(directory.to_owned())])
        .flatten()
        .collect();
    icon::load_named(name, Some(&directories.join(":")), size)
}

/// Maps an absolute path under the program's root; rejects relative paths, '..' traversal, and ':'
/// characters that would break colon-joined theme lists.
fn seen_from(root: &Path, path: &str) -> Option<String> {
    let mut components = Path::new(path).components();
    if components.next() != Some(Component::RootDir) {
        return None;
    }
    let mut inside = root.to_path_buf();
    for component in components {
        match component {
            Component::Normal(part) => inside.push(part),
            Component::CurDir => {}
            Component::RootDir | Component::ParentDir | Component::Prefix(_) => return None,
        }
    }
    inside
        .to_str()
        .filter(|inside| !inside.contains(':'))
        .map(ToOwned::to_owned)
}

/// The best of the pictures one item sent: the smallest that is still at least
/// the size the bar asks for, or the largest it has when every one of them is
/// smaller.
fn best_pixmap(pixmaps: &Value, size: u32) -> Option<Bitmap> {
    let mut best: Option<(u32, Bitmap)> = None;
    for pixmap in pixmaps.as_array()? {
        let fields = pixmap.as_struct()?;
        let (Some(width), Some(height), Some(bytes)) = (
            fields.first().and_then(Value::as_i64),
            fields.get(1).and_then(Value::as_i64),
            fields.get(2).and_then(Value::as_bytes),
        ) else {
            continue;
        };
        let (Ok(width), Ok(height)) = (i32::try_from(width), i32::try_from(height)) else {
            continue;
        };
        let Ok(bitmap) = icon::from_argb32(width, height, &bytes) else {
            continue;
        };
        let edge = bitmap.width.max(bitmap.height);
        let rank = if edge >= size {
            edge - size
        } else {
            u32::MAX / 2 + (size - edge)
        };
        if best.as_ref().is_none_or(|(current, _)| rank < *current) {
            best = Some((rank, bitmap));
        }
    }
    best.map(|(_, bitmap)| bitmap)
}

/// The structured StatusNotifier tooltip’s title and body, bounded before
/// they join the shell snapshot. Malformed tooltips fall back to the title.
fn tooltip_text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_struct)
        .map(|fields| {
            fields
                .iter()
                .skip(2)
                .take(2)
                .filter_map(Value::as_str)
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
                .chars()
                .map(|character| {
                    if character.is_control() {
                        ' '
                    } else {
                        character
                    }
                })
                .take(512)
                .collect()
        })
        .unwrap_or_default()
}

const WATCHER_PROPERTIES: [&str; 3] = [
    "RegisteredStatusNotifierItems",
    "IsStatusNotifierHostRegistered",
    "ProtocolVersion",
];

/// D-Bus introspection XML for toolkits that query interface signatures before calling watcher
/// methods; must match the served methods.
const INTROSPECTION: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.DBus.Introspectable">
    <method name="Introspect"><arg name="xml" type="s" direction="out"/></method>
  </interface>
  <interface name="org.freedesktop.DBus.Peer">
    <method name="Ping"/>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="Get">
      <arg name="interface" type="s" direction="in"/>
      <arg name="name" type="s" direction="in"/>
      <arg name="value" type="v" direction="out"/>
    </method>
    <method name="GetAll">
      <arg name="interface" type="s" direction="in"/>
      <arg name="properties" type="a{sv}" direction="out"/>
    </method>
  </interface>
  <interface name="org.kde.StatusNotifierWatcher">
    <method name="RegisterStatusNotifierItem">
      <arg name="service" type="s" direction="in"/>
    </method>
    <method name="RegisterStatusNotifierHost">
      <arg name="service" type="s" direction="in"/>
    </method>
    <property name="RegisteredStatusNotifierItems" type="as" access="read"/>
    <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
    <property name="ProtocolVersion" type="i" access="read"/>
    <signal name="StatusNotifierItemRegistered">
      <arg name="service" type="s"/>
    </signal>
    <signal name="StatusNotifierItemUnregistered">
      <arg name="service" type="s"/>
    </signal>
    <signal name="StatusNotifierHostRegistered"/>
  </interface>
  <interface name="org.freedesktop.StatusNotifierWatcher">
    <method name="RegisterStatusNotifierItem">
      <arg name="service" type="s" direction="in"/>
    </method>
    <method name="RegisterStatusNotifierHost">
      <arg name="service" type="s" direction="in"/>
    </method>
    <property name="RegisteredStatusNotifierItems" type="as" access="read"/>
    <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
    <property name="ProtocolVersion" type="i" access="read"/>
    <signal name="StatusNotifierItemRegistered">
      <arg name="service" type="s"/>
    </signal>
    <signal name="StatusNotifierItemUnregistered">
      <arg name="service" type="s"/>
    </signal>
    <signal name="StatusNotifierHostRegistered"/>
  </interface>
</node>"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};

    struct Bench {
        daemon: Child,
        directory: tempfile::TempDir,
    }

    impl Bench {
        fn start() -> (Self, PathBuf) {
            let directory = tempfile::tempdir().expect("a directory for the bus socket");
            let socket = directory
                .path()
                .join(crate::dbus::TEST_SESSION_BUS_SOCKET_NAME);
            let daemon = Command::new("/usr/bin/dbus-daemon")
                .args([
                    "--session",
                    "--nofork",
                    "--nopidfile",
                    &format!("--address=unix:path={}", socket.display()),
                ])
                .env("XDG_RUNTIME_DIR", directory.path())
                .stdout(Stdio::null())
                .spawn()
                .expect("SeedDesk requires dbus-daemon, and so does this test");
            assert!(
                Connection::wait_until_listening(&socket),
                "the session bus never answered on its socket"
            );
            (Bench { daemon, directory }, socket)
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
            let _ = &self.directory;
        }
    }

    /// Protocol variant (KDE or Freedesktop); real apps speak only one spelling while the desktop
    /// must support both.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Spelling {
        Kde,
        Freedesktop,
    }

    impl Spelling {
        fn index(self) -> usize {
            match self {
                Spelling::Kde => 0,
                Spelling::Freedesktop => 1,
            }
        }
    }

    const PROBE_MENU_PATH: &str = "/MenuBar";

    struct Program {
        connection: Connection,
        name: String,
        icon: [u8; 3],
        spelling: Spelling,
        menu: bool,
        /// The picture named as a file rather than sent: the name and the
        /// directory the item states, with no pixels at all — which is how
        /// Chromium publishes its icon on a desktop it takes for GNOME.
        written: Option<(String, String)>,
        presses: Vec<(i32, i32, String)>,
        activation_calls: Vec<String>,
        /// How many times the desktop has asked what this item looks like,
        /// which is what says a program cannot make the desktop read it as
        /// often as it likes.
        reads: usize,
        menu_reads: usize,
        hold_properties: bool,
        hold_menu: bool,
        held: Vec<Message>,
        menu_label: String,
        openings: usize,
        picked: Vec<i32>,
        /// The calls this program made that have been answered, which is what
        /// a toolkit blocking for an answer is waiting on.
        answered: Vec<u32>,
    }

    impl Program {
        fn start(socket: &std::path::Path, uid: u32, suffix: &str, icon: [u8; 3]) -> Self {
            Program::speaking(socket, uid, suffix, icon, Spelling::Kde, false)
        }

        fn speaking(
            socket: &std::path::Path,
            uid: u32,
            suffix: &str,
            icon: [u8; 3],
            spelling: Spelling,
            menu: bool,
        ) -> Self {
            let mut connection = Connection::open(socket, uid).expect("join the session bus");
            let name = format!(
                "{}.i{}_{suffix}",
                ITEM_INTERFACES[spelling.index()],
                std::process::id()
            );
            connection
                .send(
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                        .with_body(vec![Value::Str(name.clone()), Value::Uint32(0)]),
                )
                .expect("take a name of its own");
            connection.flush().expect("write to the bus");
            Program {
                connection,
                name,
                icon,
                spelling,
                menu,
                written: None,
                presses: Vec::new(),
                activation_calls: Vec::new(),
                reads: 0,
                menu_reads: 0,
                hold_properties: false,
                hold_menu: false,
                held: Vec::new(),
                menu_label: "_Show".into(),
                openings: 0,
                picked: Vec::new(),
                answered: Vec::new(),
            }
        }

        fn register(&mut self) -> u32 {
            let name = self.name.clone();
            let watcher = WATCHER_NAMES[self.spelling.index()];
            let serial = self
                .connection
                .send(
                    Message::call(watcher, WATCHER_PATH, watcher, "RegisterStatusNotifierItem")
                        .with_body(vec![Value::Str(name)]),
                )
                .expect("register with the watcher");
            self.connection.flush().expect("write to the bus");
            serial
        }

        fn announce(&mut self) {
            let interface = ITEM_INTERFACES[self.spelling.index()];
            self.connection
                .send(Message::signal(DEFAULT_ITEM_PATH, interface, "NewIcon"))
                .expect("say the icon changed");
            self.connection.flush().expect("write to the bus");
        }

        fn serve(&mut self) {
            self.connection.flush().expect("write to the bus");
            let received = self.connection.receive().unwrap_or_default();
            let item = ITEM_INTERFACES[self.spelling.index()];
            for call in received {
                if call.kind != MessageKind::MethodCall {
                    if let Some(serial) = call.reply_serial {
                        self.answered.push(serial);
                    }
                    continue;
                }
                let asked = call
                    .body
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let reply = if call.is(PROPERTIES_INTERFACE, "GetAll") && asked == item {
                    self.reads += 1;
                    if self.hold_properties {
                        self.held.push(call);
                        continue;
                    }
                    Message::reply_to(&call, vec![self.properties()])
                } else if call.is(PROPERTIES_INTERFACE, "GetAll") {
                    // The other spelling is not this program's, and a program
                    // asked under it refuses exactly like this.
                    Message::error_to(
                        &call,
                        "org.freedesktop.DBus.Error.UnknownInterface",
                        "the probe does not serve that interface",
                    )
                } else if call.is(item, "ProvideXdgActivationToken") {
                    assert_eq!(call.path.as_deref(), Some(DEFAULT_ITEM_PATH));
                    assert_eq!(
                        call.body.first().and_then(Value::as_str),
                        Some("test-activation-proof")
                    );
                    self.activation_calls.push("token".into());
                    Message::reply_to(&call, Vec::new())
                } else if call.is(item, "Activate")
                    || call.is(item, "ContextMenu")
                    || call.is(item, "SecondaryActivate")
                {
                    self.activation_calls.push(call.member.clone().unwrap());
                    self.presses.push((
                        call.body
                            .first()
                            .and_then(Value::as_i64)
                            .unwrap_or_default() as i32,
                        call.body.get(1).and_then(Value::as_i64).unwrap_or_default() as i32,
                        call.member.clone().unwrap_or_default(),
                    ));
                    Message::reply_to(&call, Vec::new())
                } else if call.is(MENU_INTERFACE, "GetLayout") && self.menu {
                    self.menu_reads += 1;
                    if self.hold_menu {
                        self.held.push(call);
                        continue;
                    }
                    Message::reply_to(&call, vec![Value::Uint32(1), self.layout()])
                } else if call.is(MENU_INTERFACE, "AboutToShow") && self.menu {
                    self.openings += 1;
                    Message::reply_to(&call, vec![Value::Bool(false)])
                } else if call.is(MENU_INTERFACE, "Event") && self.menu {
                    self.activation_calls.push("Event".into());
                    self.picked.push(
                        call.body
                            .first()
                            .and_then(Value::as_i64)
                            .unwrap_or_default() as i32,
                    );
                    Message::reply_to(&call, Vec::new())
                } else {
                    Message::error_to(
                        &call,
                        "org.freedesktop.DBus.Error.UnknownMethod",
                        "the probe answers nothing else",
                    )
                };
                self.connection.send(reply).expect("answer the desktop");
            }
            self.connection.flush().expect("write to the bus");
        }

        fn layout(&self) -> Value {
            let property = |name: &str, value: Value| {
                Value::DictEntry(
                    Box::new(Value::Str(name.to_owned())),
                    Box::new(Value::Variant(Box::new(value))),
                )
            };
            let node = |id: i32, properties: Vec<Value>, children: Vec<Value>| {
                Value::Struct(vec![
                    Value::Int32(id),
                    Value::Array {
                        element: "{sv}".to_owned(),
                        items: properties,
                    },
                    Value::Array {
                        element: "v".to_owned(),
                        items: children
                            .into_iter()
                            .map(|child| Value::Variant(Box::new(child)))
                            .collect(),
                    },
                ])
            };
            let label = |text: &str| property("label", Value::Str(text.to_owned()));
            node(
                0,
                Vec::new(),
                vec![
                    node(1, vec![label(&self.menu_label)], Vec::new()),
                    node(
                        2,
                        vec![property("type", Value::Str("separator".to_owned()))],
                        Vec::new(),
                    ),
                    node(
                        3,
                        vec![label("Busy"), property("enabled", Value::Bool(false))],
                        Vec::new(),
                    ),
                    node(
                        4,
                        vec![
                            label("Sound"),
                            property("toggle-type", Value::Str("checkmark".to_owned())),
                            property("toggle-state", Value::Int32(1)),
                        ],
                        Vec::new(),
                    ),
                    node(
                        5,
                        vec![label("Hidden"), property("visible", Value::Bool(false))],
                        Vec::new(),
                    ),
                    node(
                        6,
                        vec![
                            label("More"),
                            property("children-display", Value::Str("submenu".to_owned())),
                        ],
                        vec![node(7, vec![label("Exit")], Vec::new())],
                    ),
                ],
            )
        }

        fn properties(&self) -> Value {
            let entry = |name: &str, value: Value| {
                Value::DictEntry(
                    Box::new(Value::Str(name.to_owned())),
                    Box::new(Value::Variant(Box::new(value))),
                )
            };
            let (icon_name, icon_theme_path) = self.written.clone().unwrap_or_default();
            let pixels = if self.written.is_some() {
                Vec::new()
            } else {
                vec![Value::Struct(vec![
                    Value::Int32(24),
                    Value::Int32(24),
                    Value::Array {
                        element: "y".to_owned(),
                        items: (0..24 * 24)
                            .flat_map(|_| [255, self.icon[0], self.icon[1], self.icon[2]])
                            .map(Value::Byte)
                            .collect(),
                    },
                ])]
            };
            Value::Array {
                element: "{sv}".to_owned(),
                items: vec![
                    entry("Id", Value::Str("probe".to_owned())),
                    entry("Title", Value::Str("Probe".to_owned())),
                    entry("Status", Value::Str("Active".to_owned())),
                    entry("IconName", Value::Str(icon_name)),
                    entry("IconThemePath", Value::Str(icon_theme_path)),
                    entry("ItemIsMenu", Value::Bool(false)),
                    // A program with no menu of its own says so with the
                    // object path that means nothing, which is what a toolkit
                    // sends and what the desktop has to read as no menu.
                    entry(
                        "Menu",
                        Value::ObjectPath(if self.menu {
                            PROBE_MENU_PATH.to_owned()
                        } else {
                            "/".to_owned()
                        }),
                    ),
                    entry(
                        "IconPixmap",
                        Value::Array {
                            element: "(iiay)".to_owned(),
                            items: pixels,
                        },
                    ),
                ],
            }
        }
    }

    /// Synchronous test harness for the tray host loop, giving tests deterministic step control and
    /// isolating them from a shared background thread.
    struct Shell {
        directory: PathBuf,
        uid: u32,
        processes: PathBuf,
        buses: Vec<Bus>,
        refused: BTreeMap<PathBuf, Attempt>,
        order: u64,
    }

    impl Shell {
        fn step(&mut self) {
            join_sockets(
                &self.directory,
                &self.directory.join("launches"),
                self.uid,
                &self.processes,
                &mut self.buses,
                &mut self.refused,
            );
            for bus in &mut self.buses {
                bus.serve(20, &mut self.order);
            }
            self.buses.retain(|bus| !bus.connection.is_closed());
        }

        fn items(&self) -> Vec<PublishedIcon> {
            collected(&self.buses)
        }

        fn press(&mut self, key: &str, x: i32, y: i32, kind: PressKind) {
            self.carry_out(&Request::Press {
                key: key.to_owned(),
                x,
                y,
                kind,
            });
        }

        fn carry_out(&mut self, request: &Request) {
            for bus in &mut self.buses {
                bus.carry_out(request);
            }
        }
    }

    fn until(
        shell: &mut Shell,
        programs: &mut [&mut Program],
        ready: impl Fn(&Shell, &[&mut Program]) -> bool,
    ) -> bool {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        while !seeddesk_test_seal::hang_guard::passed(deadline) {
            for program in programs.iter_mut() {
                program.serve();
            }
            shell.step();
            if ready(shell, programs) {
                return true;
            }
            // Both sides are stepped by hand; nothing announces a turn.
            std::thread::yield_now();
        }
        false
    }

    #[test]
    fn a_program_that_offers_a_tray_icon_reaches_the_bar_and_answers_a_press() {
        // SAFETY: getuid always succeeds and reads nothing.
        let uid = unsafe { libc::getuid() };
        let (bench, socket) = Bench::start();
        let mut shell = Shell {
            directory: socket
                .parent()
                .expect("the socket stands in a directory")
                .to_path_buf(),
            uid,
            processes: PathBuf::from(PROCESSES),
            buses: Vec::new(),
            refused: BTreeMap::new(),
            order: 0,
        };

        let mut program = Program::start(&socket, uid, "1", [0x40, 0x80, 0xc0]);
        program.register();
        assert!(
            until(&mut shell, &mut [&mut program], |shell, _| shell
                .items()
                .len()
                == 1),
            "the desktop never took on the item the program registered"
        );
        assert!(
            until(&mut shell, &mut [&mut program], |shell, _| shell.items()[0]
                .icon
                .is_some()),
            "the desktop never read back the picture the program published"
        );

        let items = shell.items();
        assert_eq!(items[0].title, "Probe");
        let drawn = items[0]
            .icon
            .as_ref()
            .expect("the program sent pixels, so the shell holds a picture");
        assert_eq!((drawn.width, drawn.height), (20, 20));
        assert_eq!(
            drawn.pixels[10 * 20 + 10],
            [0x40, 0x80, 0xc0, 255],
            "the icon the program sent is the icon the shell holds"
        );

        shell.press(&items[0].key, 640, 700, PressKind::Activate);
        assert!(
            until(&mut shell, &mut [&mut program], |_, programs| !programs[0]
                .presses
                .is_empty()),
            "the press on the tray icon never reached the program"
        );
        assert_eq!(program.presses, vec![(640, 700, "Activate".to_owned())]);

        // A program that describes no menu is the one case where the shell
        // asks the program to put one up itself.
        shell.press(&items[0].key, 640, 700, PressKind::ContextMenu);
        assert!(
            until(&mut shell, &mut [&mut program], |_, programs| programs[0]
                .presses
                .len()
                == 2),
            "the secondary press on the tray icon never reached the program"
        );
        assert_eq!(program.presses[1], (640, 700, "ContextMenu".to_owned()));

        let mut second = Program::start(&socket, uid, "2", [0x10, 0x20, 0x30]);
        second.register();
        assert!(
            until(
                &mut shell,
                &mut [&mut program, &mut second],
                |shell, _| shell
                    .items()
                    .iter()
                    .filter(|item| item.icon.is_some())
                    .count()
                    == 2
            ),
            "the second program's icon never joined the first on the bar"
        );
        assert_eq!(
            shell.items()[0].key,
            items[0].key,
            "the first item keeps its place"
        );

        drop(second);
        assert!(
            until(&mut shell, &mut [&mut program], |shell, _| shell
                .items()
                .len()
                == 1),
            "the icon of a program that exited stayed on the bar"
        );
        assert_eq!(shell.items()[0].key, items[0].key);
        drop(bench);
    }

    #[test]
    fn private_tray_buses_require_a_grant_and_survive_a_new_watcher() {
        use seeddesk_core::app_sandbox_launch::{BUS_DIRECTORY, TRAY};
        // SAFETY: getuid always succeeds and reads nothing.
        let uid = unsafe { libc::getuid() };
        let (bench, socket) = Bench::start();
        let private = bench.directory.path().join("launches/1-sandbox");
        let dir = private.join(BUS_DIRECTORY);
        std::fs::create_dir_all(&dir).unwrap();
        let isolated = dir.join("bus");
        std::fs::rename(&socket, &isolated).unwrap();
        let mut shell = shell_of(&socket, uid);
        let mut program = Program::start(&isolated, uid, "1", [0x40, 0x80, 0xc0]);
        shell.step();
        assert!(shell.buses.is_empty());
        std::fs::File::create_new(private.join(TRAY)).unwrap();
        assert!(until(&mut shell, &mut [&mut program], |shell, _| shell
            .items()
            .first()
            .is_some_and(|i| i.icon.is_some())));
        program.register();
        let mut reloaded = shell_of(&socket, uid);
        drop(shell);
        assert!(until(&mut reloaded, &mut [&mut program], |shell, _| shell
            .items()
            .first()
            .is_some_and(|i| i.icon.is_some())));
        let icons = reloaded.items();
        assert_eq!(icons.len(), 1);
        reloaded.press(&icons[0].key, 10, 11, PressKind::Activate);
        assert!(until(&mut reloaded, &mut [&mut program], |_, p| !p[0]
            .presses
            .is_empty()));
        drop(program);
        assert!(until(&mut reloaded, &mut [], |shell, _| shell
            .items()
            .is_empty()));
    }

    fn shell_of(socket: &std::path::Path, uid: u32) -> Shell {
        Shell {
            directory: socket
                .parent()
                .expect("the socket stands in a directory")
                .to_path_buf(),
            uid,
            processes: PathBuf::from(PROCESSES),
            buses: Vec::new(),
            refused: BTreeMap::new(),
            order: 0,
        }
    }

    fn write_picture(path: &Path, colour: [u8; 3]) {
        let pixels: Vec<u8> = (0..24 * 24)
            .flat_map(|_| [colour[0], colour[1], colour[2], 255])
            .collect();
        std::fs::create_dir_all(path.parent().expect("a picture stands in a directory"))
            .expect("make the picture's directory");
        seeddesk_atomic_file::write(
            path,
            seeddesk_core::png::encode_rgba(24, 24, &pixels).expect("encode the picture"),
        )
        .expect("write the picture");
    }

    /// Models Chromium/Electron under a private '/tmp' namespace: icons written to disk are only
    /// reachable via the program's '/proc/<pid>/root', mocked here with a temp dir.
    #[test]
    fn a_picture_a_program_wrote_where_only_it_can_see_is_drawn() {
        // SAFETY: getuid always succeeds and reads nothing.
        let uid = unsafe { libc::getuid() };
        let (bench, socket) = Bench::start();
        let processes = tempfile::tempdir().expect("a directory standing in for /proc");
        let root = tempfile::tempdir().expect("a directory standing in for the program's root");
        let written = format!(
            "/tmp/.seeddesk-tray-probe-{}",
            root.path()
                .file_name()
                .and_then(|name| name.to_str())
                .expect("a temporary directory has a plain name")
        );
        assert!(
            !Path::new(&written).exists(),
            "the directory the program names must exist only below its own root"
        );
        write_picture(
            &Path::new(&seen_from(root.path(), &written).expect("an absolute path"))
                .join("status_icon_1.png"),
            [0x30, 0x90, 0x50],
        );
        // The program and this test are one process, and that process is the
        // one the bus names for the program's connection.
        let entry = processes.path().join(std::process::id().to_string());
        std::fs::create_dir(&entry).expect("make the process's entry");
        std::os::unix::fs::symlink(root.path(), entry.join("root"))
            .expect("point the process's entry at its root");

        let mut shell = shell_of(&socket, uid);
        shell.processes = processes.path().to_path_buf();
        let mut program = Program::start(&socket, uid, "1", [0, 0, 0]);
        program.written = Some(("status_icon_1".to_owned(), written));
        program.register();
        assert!(
            until(&mut shell, &mut [&mut program], |shell, _| {
                shell.items()[..]
                    .first()
                    .is_some_and(|item| item.icon.is_some())
            }),
            "the picture the program wrote below its own root was never drawn"
        );
        let drawn = shell.items()[0]
            .icon
            .clone()
            .expect("the item holds a picture");
        assert_eq!(
            drawn.pixels[10 * 20 + 10],
            [0x30, 0x90, 0x50, 255],
            "the picture drawn is the one the program wrote"
        );
        drop(bench);
    }

    #[test]
    fn a_named_picture_is_looked_for_as_the_program_sees_it_first() {
        let root = tempfile::tempdir().expect("a directory standing in for the program's root");
        let desktop = tempfile::tempdir().expect("a directory only the desktop sees");
        let only_desktop = desktop
            .path()
            .to_str()
            .expect("a temporary path is text")
            .to_owned();
        write_picture(&desktop.path().join("probe.png"), [0x11, 0x22, 0x33]);
        let found = load_named_as_seen_by("probe", &only_desktop, Some(root.path()), 20)
            .expect("a directory the program's root lacks is still looked for as itself");
        assert_eq!(found.pixels[0], [0x11, 0x22, 0x33, 255]);

        write_picture(
            &Path::new(&seen_from(root.path(), &only_desktop).expect("an absolute path"))
                .join("probe.png"),
            [0x44, 0x55, 0x66],
        );
        let found = load_named_as_seen_by("probe", &only_desktop, Some(root.path()), 20)
            .expect("the program's own picture is found");
        assert_eq!(
            found.pixels[0],
            [0x44, 0x55, 0x66, 255],
            "the program's own view of the directory it named comes first"
        );

        let file = format!("{only_desktop}/probe.png");
        let found = load_named_as_seen_by(&file, "", Some(root.path()), 20)
            .expect("the program's own file is found");
        assert_eq!(found.pixels[0], [0x44, 0x55, 0x66, 255]);
        let found = load_named_as_seen_by(&file, "", None, 20)
            .expect("with no process known, the desktop's own file is found");
        assert_eq!(found.pixels[0], [0x11, 0x22, 0x33, 255]);
    }

    #[test]
    fn only_a_path_that_stays_below_the_programs_root_is_carried_into_it() {
        let root = Path::new("/proc/7/root");
        assert_eq!(
            seen_from(root, "/tmp/./.org.chromium.Chromium.x").as_deref(),
            Some("/proc/7/root/tmp/.org.chromium.Chromium.x")
        );
        assert_eq!(seen_from(root, "tmp/icons"), None);
        assert_eq!(seen_from(root, "/tmp/../etc"), None);
        assert_eq!(seen_from(root, ""), None);
        assert_eq!(seen_from(Path::new("/a:b"), "/tmp"), None);
    }

    /// Guards against leaving RegisterStatusNotifierItem unanswered: blocking toolkits treat
    /// silence as a missing watcher and retry registration on every frame.
    #[test]
    fn a_program_that_waits_for_its_registration_to_be_answered_is_answered() {
        // SAFETY: getuid always succeeds and reads nothing.
        let uid = unsafe { libc::getuid() };
        let (bench, socket) = Bench::start();
        let mut shell = shell_of(&socket, uid);
        let mut program = Program::start(&socket, uid, "1", [0x40, 0x80, 0xc0]);
        shell.step();
        let waiting_for = program.register();
        assert!(
            until(&mut shell, &mut [&mut program], |_, programs| programs[0]
                .answered
                .contains(&waiting_for)),
            "the desktop took the registration without ever answering it"
        );
        drop(bench);
    }

    /// Guards generation replacement for pre-existing Freedesktop-spelling apps: they do not
    /// re-register when a new shell starts, so they must be discovered via existing bus names.
    #[test]
    fn a_program_standing_under_the_other_spelling_is_found_and_read() {
        // SAFETY: getuid always succeeds and reads nothing.
        let uid = unsafe { libc::getuid() };
        let (bench, socket) = Bench::start();
        let mut program = Program::speaking(
            &socket,
            uid,
            "1",
            [0x20, 0x60, 0xa0],
            Spelling::Freedesktop,
            false,
        );
        // The program registers with a watcher nobody owns yet, exactly as one
        // does whose shell has just been replaced, and never registers again.
        program.register();
        program.serve();

        let mut shell = shell_of(&socket, uid);
        assert!(
            until(&mut shell, &mut [&mut program], |shell, _| {
                shell.items()[..]
                    .first()
                    .is_some_and(|item| item.icon.is_some())
            }),
            "the desktop never found the item that was already standing on the bus"
        );
        assert_eq!(shell.items().len(), 1);
        assert_eq!(shell.items()[0].title, "Probe");
        assert!(
            program.reads > 0,
            "the item was drawn without the program ever answering for it"
        );
        drop(bench);
    }

    /// Guards against animated tray icons saturating the bus and single tray thread by emitting
    /// NewIcon on every frame.
    #[test]
    fn a_program_that_talks_quickly_is_still_read_slowly() {
        // SAFETY: getuid always succeeds and reads nothing.
        let uid = unsafe { libc::getuid() };
        let (bench, socket) = Bench::start();
        let mut shell = shell_of(&socket, uid);
        let mut program = Program::start(&socket, uid, "1", [0x40, 0x80, 0xc0]);
        program.register();
        assert!(
            until(&mut shell, &mut [&mut program], |shell, _| {
                shell.items()[..]
                    .first()
                    .is_some_and(|item| item.icon.is_some())
            }),
            "the desktop never read the item back at all"
        );
        let settled = program.reads;

        let storm = seeddesk_core::clock::behaviour() + REFRESH_INTERVAL;
        while seeddesk_core::clock::behaviour() < storm {
            for _ in 0..20 {
                program.announce();
            }
            program.serve();
            shell.step();
        }
        assert!(
            program.reads - settled <= 2,
            "an announcing program was read {} times inside one interval",
            program.reads - settled
        );

        // And the next thing it says is still heard, so what the bar draws is
        // the picture the program has now rather than the one it had when the
        // storm began. Only what it said during the storm was folded together.
        let held = program.reads;
        program.announce();
        assert!(
            until(&mut shell, &mut [&mut program], |_, programs| programs[0]
                .reads
                > held),
            "a program that announced a change was never read again"
        );
        drop(bench);
    }

    #[test]
    fn the_menu_a_program_publishes_is_read_back_row_by_row() {
        // SAFETY: getuid always succeeds and reads nothing.
        let uid = unsafe { libc::getuid() };
        let (bench, socket) = Bench::start();
        let mut shell = shell_of(&socket, uid);
        let mut program =
            Program::speaking(&socket, uid, "1", [0x40, 0x80, 0xc0], Spelling::Kde, true);
        program.register();
        assert!(
            until(&mut shell, &mut [&mut program], |shell, _| {
                shell.items()[..]
                    .first()
                    .is_some_and(|item| !item.entries.is_empty())
            }),
            "the desktop never read back the menu the program published"
        );

        let item = shell.items().remove(0);
        let rows = &item.entries;
        assert_eq!(
            rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 6],
            "every row the program offers is held, and the one it hides is not"
        );
        assert_eq!(rows[0].label, "Show", "the mnemonic mark is not a label");
        assert!(rows[0].enabled && !rows[0].separator);
        assert!(rows[1].separator, "a divider is a divider");
        assert!(!rows[2].enabled, "a row the program turned off stays off");
        assert_eq!(rows[3].checked, Some(true), "a mark that is set is set");
        assert!(
            rows[4].submenu,
            "the row the program says opens a list does"
        );
        assert_eq!(rows[4].children.len(), 1, "a row opens the list it names");
        assert_eq!(rows[4].children[0].label, "Exit");

        shell.carry_out(&Request::Opening {
            key: item.key.clone(),
            entry: 0,
        });
        assert!(
            until(&mut shell, &mut [&mut program], |_, programs| programs[0]
                .openings
                > 0),
            "the program was never told its menu was going up"
        );
        shell.carry_out(&Request::Activated {
            key: item.key.clone(),
            entry: 7,
        });
        assert!(
            until(&mut shell, &mut [&mut program], |_, programs| !programs[0]
                .picked
                .is_empty()),
            "the row the shell picked never reached the program"
        );
        assert_eq!(program.picked, vec![7]);
        drop(bench);
    }

    fn activation_snapshot(shell: &Shell) -> Shared {
        Shared {
            items: shell.items(),
            activation_items: shell
                .buses
                .iter()
                .flat_map(|bus| {
                    bus.items
                        .iter()
                        .filter_map(|(id, item)| bus.activation_item(id, item))
                })
                .collect(),
            ..Shared::default()
        }
    }

    #[test]
    fn tray_actions_deliver_the_activation_token_first_and_keep_tokenless_actions() {
        let uid = unsafe { libc::getuid() };
        let (_bench, socket) = Bench::start();
        let mut shell = shell_of(&socket, uid);
        let mut program = Program::speaking(&socket, uid, "token", [1, 2, 3], Spelling::Kde, true);
        program.register();
        assert!(until(&mut shell, &mut [&mut program], |shell, _| !shell
            .items()
            .is_empty()
            && !shell.items()[0].entries.is_empty()
            && activation_snapshot(shell).activation_items[0]
                .process
                .is_some()));
        let key = shell.items()[0].key.clone();
        for (action, member) in [
            (
                ActivationAction::Press {
                    x: 19,
                    y: 23,
                    kind: PressKind::Activate,
                },
                "Activate",
            ),
            (
                ActivationAction::Press {
                    x: 19,
                    y: 23,
                    kind: PressKind::SecondaryActivate,
                },
                "SecondaryActivate",
            ),
            (
                ActivationAction::Press {
                    x: 19,
                    y: 23,
                    kind: PressKind::ContextMenu,
                },
                "ContextMenu",
            ),
            (ActivationAction::Menu { entry: 7 }, "Event"),
        ] {
            let activation =
                prepare_activation_from(&activation_snapshot(&shell), &key, action).unwrap();
            assert!(activation.target().is_some());
            let before = program.activation_calls.len();
            shell.carry_out(&Request::WithToken {
                activation,
                token: Some("test-activation-proof".into()),
            });
            assert!(until(
                &mut shell,
                &mut [&mut program],
                |_, programs| programs[0].activation_calls.len() >= before + 2
            ));
            assert_eq!(&program.activation_calls[before..], &["token", member]);
        }
        let activation = prepare_activation_from(
            &activation_snapshot(&shell),
            &key,
            ActivationAction::Menu { entry: 7 },
        )
        .unwrap();
        let before = program.activation_calls.len();
        shell.carry_out(&Request::WithToken {
            activation,
            token: None,
        });
        assert!(until(
            &mut shell,
            &mut [&mut program],
            |_, programs| programs[0].activation_calls.len() > before
        ));
        assert_eq!(&program.activation_calls[before..], &["Event"]);
    }

    #[test]
    fn tray_activation_receipt_refuses_owner_bus_menu_and_process_replacements() {
        let uid = unsafe { libc::getuid() };
        let (_bench, socket) = Bench::start();
        let mut shell = shell_of(&socket, uid);
        let mut program =
            Program::speaking(&socket, uid, "receipt", [1, 2, 3], Spelling::Kde, true);
        program.register();
        assert!(until(&mut shell, &mut [&mut program], |shell, _| !shell
            .items()
            .is_empty()
            && !shell.items()[0].entries.is_empty()
            && activation_snapshot(shell).activation_items[0]
                .process
                .is_some()));
        let key = shell.items()[0].key.clone();
        let activation = prepare_activation_from(
            &activation_snapshot(&shell),
            &key,
            ActivationAction::Menu { entry: 7 },
        )
        .unwrap();
        let bus = &mut shell.buses[0];
        let id = bus.items.keys().next().unwrap().clone();
        let original = bus.items[&id].clone();
        // Each refusal is followed by an ordinary AboutToShow on the same
        // connection. Its reply proves the probe drained preceding calls.
        for change in 0..6 {
            let saved_instance = shell.buses[0].instance.clone();
            let item = shell.buses[0].items.get_mut(&id).unwrap();
            match change {
                0 => item.adopt_owner(":9.999".into()),
                1 => item.menu_path = "/ReplacementMenu".into(),
                2 => {
                    item.activation_process = Some(ActivationTokenTarget::Process {
                        pid: std::process::id(),
                        start_ticks: 0,
                    })
                }
                3 => {
                    shell.buses[0].instance = "replacement-bus".into();
                }
                4 => item.entries[4].children[0].label.push('!'),
                _ => item.order += 1,
            }
            shell.carry_out(&Request::WithToken {
                activation: activation.clone(),
                token: Some("test-activation-proof".into()),
            });
            shell.buses[0].instance = saved_instance;
            shell.buses[0].items.insert(id.clone(), original.clone());
        }
        let openings = program.openings;
        shell.carry_out(&Request::Opening {
            key: key.clone(),
            entry: 0,
        });
        assert!(until(
            &mut shell,
            &mut [&mut program],
            |_, programs| programs[0].openings > openings
        ));
        assert!(
            program.activation_calls.is_empty(),
            "a stale receipt sends neither token nor action"
        );
        shell.buses[0].items.remove(&id);
        shell.carry_out(&Request::WithToken {
            activation,
            token: Some("test-activation-proof".into()),
        });
        let openings = program.openings;
        shell.buses[0]
            .connection
            .send(
                Message::call(
                    &original.owner,
                    &original.menu_path,
                    MENU_INTERFACE,
                    "AboutToShow",
                )
                .with_body(vec![Value::Int32(0)]),
            )
            .unwrap();
        assert!(until(
            &mut shell,
            &mut [&mut program],
            |_, programs| programs[0].openings > openings
        ));
        assert!(
            program.activation_calls.is_empty(),
            "withdrawal discards even an already prepared action"
        );
        assert!(prepare_activation_from(
            &activation_snapshot(&shell),
            &key,
            ActivationAction::Menu { entry: 7 }
        )
        .is_none());
    }

    #[test]
    fn a_labels_mnemonic_marks_are_not_drawn() {
        assert_eq!(without_mnemonics("_Quit"), "Quit");
        assert_eq!(without_mnemonics("Save _as"), "Save as");
        assert_eq!(without_mnemonics("100__"), "100_");
        assert_eq!(without_mnemonics("done_"), "done");
        assert_eq!(without_mnemonics("plain"), "plain");
    }

    fn pixmap(width: i32, height: i32, colour: u8) -> Value {
        Value::Struct(vec![
            Value::Int32(width),
            Value::Int32(height),
            Value::Array {
                element: "y".to_owned(),
                items: (0..width * height)
                    .flat_map(|_| [255, colour, colour, colour])
                    .map(Value::Byte)
                    .collect(),
            },
        ])
    }

    #[test]
    fn the_pixmap_nearest_the_bars_box_is_the_one_taken() {
        let pixmaps = Value::Array {
            element: "(iiay)".to_owned(),
            items: vec![pixmap(16, 16, 1), pixmap(24, 24, 2), pixmap(64, 64, 3)],
        };
        let best = best_pixmap(&pixmaps, 20).unwrap();
        assert_eq!((best.width, best.height), (24, 24));

        let small = Value::Array {
            element: "(iiay)".to_owned(),
            items: vec![pixmap(8, 8, 1), pixmap(16, 16, 2)],
        };
        assert_eq!(best_pixmap(&small, 20).unwrap().width, 16);
        assert!(best_pixmap(
            &Value::Array {
                element: "(iiay)".to_owned(),
                items: Vec::new()
            },
            20
        )
        .is_none());
    }

    /// A pixmap whose declared size does not match its bytes is one entry the
    /// shell steps over, not a reason to lose the icon it does have.
    #[test]
    fn a_malformed_pixmap_is_stepped_over() {
        let pixmaps = Value::Array {
            element: "(iiay)".to_owned(),
            items: vec![
                Value::Struct(vec![
                    Value::Int32(32),
                    Value::Int32(32),
                    Value::Array {
                        element: "y".to_owned(),
                        items: vec![Value::Byte(0); 8],
                    },
                ]),
                pixmap(24, 24, 7),
            ],
        };
        assert_eq!(best_pixmap(&pixmaps, 20).unwrap().width, 24);
    }

    fn published_icon(title: &str) -> PublishedIcon {
        PublishedIcon {
            key: format!("bus\u{1}{title}"),
            title: title.to_owned(),
            tooltip: String::new(),
            icon: None,
            menu: false,
            entries: Vec::new(),
        }
    }

    /// Guards against stalling animated icons that update slower than REFRESH_INTERVAL: checking
    /// only whether the list changed since the last poll would drop movement between frames.
    #[test]
    fn a_tray_between_two_of_its_own_frames_is_still_moving() {
        let shared = Mutex::new(Shared::default());
        let mut published = Vec::new();
        let started = seeddesk_core::clock::behaviour();
        assert!(
            !with(&shared, |shared| moving_at(shared, started)),
            "a tray nothing has ever been published to is not moving"
        );

        publish(
            &shared,
            &mut published,
            vec![published_icon("one")],
            started,
        );
        assert!(with(&shared, |shared| moving_at(shared, started)));
        // The gap between two frames of a program drawing a few times a
        // second, which is longer than one reading and shorter than this.
        let between_frames = started + Duration::from_millis(400);
        assert!(
            with(&shared, |shared| moving_at(shared, between_frames)),
            "a tray waiting for the program's next frame stopped counting as moving"
        );
        assert!(
            !with(&shared, |shared| moving_at(shared, started + SETTLE_AFTER)),
            "a tray nothing has moved for a whole second is still counting as moving"
        );

        // A pass that composed the same list changed nothing, so it is not a
        // movement and does not buy the desktop another second of drawing.
        publish(
            &shared,
            &mut published,
            vec![published_icon("one")],
            started + SETTLE_AFTER,
        );
        assert!(!with(&shared, |shared| moving_at(
            shared,
            started + SETTLE_AFTER
        )));

        publish(
            &shared,
            &mut published,
            vec![published_icon("one"), published_icon("two")],
            started + SETTLE_AFTER,
        );
        assert!(with(&shared, |shared| moving_at(
            shared,
            started + SETTLE_AFTER
        )));
        assert_eq!(with(&shared, |shared| shared.items.len()), 2);
    }
    #[test]
    fn a_tooltip_keeps_its_title_and_body_and_bounds_client_text() {
        let tip = Value::Struct(vec![
            Value::Str(String::new()),
            Value::Array {
                element: "(iiay)".into(),
                items: Vec::new(),
            },
            Value::Str("A mail app".into()),
            Value::Str("2 unread\nClick to check mail".into()),
        ]);
        assert_eq!(
            tooltip_text(Some(&tip)),
            "A mail app · 2 unread Click to check mail"
        );
        assert_eq!(tooltip_text(Some(&Value::Str("not structured".into()))), "");
    }
    #[test]
    fn a_silent_tray_channel_recovers_on_demand_and_ignores_its_late_wire_reply() {
        seeddesk_test_seal::seal_test!();
        let clock_directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
        clock.opt_in_watchdog(TRAY_QUERY_REPLY);
        for menu in [false, true] {
            let (_bench, socket) = Bench::start();
            let uid = unsafe { libc::getuid() };
            let mut shell = Shell {
                directory: socket.parent().unwrap().to_owned(),
                uid,
                processes: PathBuf::from(PROCESSES),
                buses: vec![],
                refused: BTreeMap::new(),
                order: 0,
            };
            let mut program =
                Program::speaking(&socket, uid, "timeout", [1, 2, 3], Spelling::Kde, true);
            program.register();
            assert!(until(&mut shell, &mut [&mut program], |shell, _| shell
                .items()
                .first()
                .is_some_and(|item| item.icon.is_some())
                && shell.buses[0]
                    .items
                    .values()
                    .any(|item| !item.entries.is_empty())));
            // Use a bus barrier and drain any pending post-registration read so the held query
            // below comes solely from the announcement, with no trailing read queued.
            let barrier = program
                .connection
                .send(Message::call(
                    BUS_SERVICE,
                    BUS_PATH,
                    BUS_INTERFACE,
                    "ListNames",
                ))
                .unwrap();
            program.connection.flush().unwrap();
            assert!(until(&mut shell, &mut [&mut program], |_, programs| {
                programs[0].answered.contains(&barrier)
            }));
            clock.advance(REFRESH_INTERVAL);
            assert!(until(&mut shell, &mut [&mut program], |shell, _| {
                shell.buses[0].items.values().all(|item| {
                    [item.reading, item.menu_reading]
                        .iter()
                        .all(|reading| !reading.wanted && reading.outstanding.is_none())
                })
            }));
            let key = shell.items()[0].key.clone();
            program.hold_properties = !menu;
            program.hold_menu = menu;
            if menu {
                shell.carry_out(&Request::Opening {
                    key: key.clone(),
                    entry: 0,
                });
            } else {
                program.announce();
            }
            clock.advance(REFRESH_INTERVAL);
            assert!(until(&mut shell, &mut [&mut program], |_, programs| {
                !programs[0].held.is_empty()
            }));
            let old = program.held.remove(0);
            let old_reply = Message::reply_to(
                &old,
                if menu {
                    vec![Value::Uint32(1), program.layout()]
                } else {
                    vec![program.properties()]
                },
            );
            let reads = (program.reads, program.menu_reads);
            // Expiry by itself sends nothing and retains the accepted content.
            clock.advance(TRAY_QUERY_LIFETIME);
            shell.step();
            program.serve();
            shell.step();
            assert_eq!((program.reads, program.menu_reads), reads);
            if menu {
                shell.carry_out(&Request::Opening { key, entry: 0 });
            } else {
                program.announce();
            }
            assert!(until(&mut shell, &mut [&mut program], |_, programs| {
                !programs[0].held.is_empty()
            }));
            let current = program.held.remove(0);
            assert_ne!(current.serial, old.serial);
            program.connection.send(old_reply).unwrap();
            program.connection.flush().unwrap();
            // A bus barrier makes the late reply's delivery deterministic.
            let barrier = program
                .connection
                .send(Message::call(
                    BUS_SERVICE,
                    BUS_PATH,
                    BUS_INTERFACE,
                    "ListNames",
                ))
                .unwrap();
            program.connection.flush().unwrap();
            assert!(until(&mut shell, &mut [&mut program], |_, programs| {
                programs[0].answered.contains(&barrier)
            }));
            shell.step();
            let item = shell.buses[0].items.values().next().unwrap();
            assert_eq!(
                if menu {
                    item.menu_reading.outstanding
                } else {
                    item.reading.outstanding
                }
                .unwrap()
                .serial,
                current.serial
            );
            // Repeated demand during a still-outstanding read is coalesced;
            // expiry releases precisely that channel for another wire call.
            if menu {
                shell.carry_out(&Request::Opening {
                    key: shell.items()[0].key.clone(),
                    entry: 0,
                });
            } else {
                program.announce();
                program.announce();
            }
            // A sender-side barrier ensures the announcements precede expiry.
            let demand_barrier = program
                .connection
                .send(Message::call(
                    BUS_SERVICE,
                    BUS_PATH,
                    BUS_INTERFACE,
                    "ListNames",
                ))
                .unwrap();
            program.connection.flush().unwrap();
            assert!(until(&mut shell, &mut [&mut program], |_, programs| {
                programs[0].answered.contains(&demand_barrier)
            }));
            clock.advance(TRAY_QUERY_LIFETIME);
            assert!(until(&mut shell, &mut [&mut program], |_, programs| {
                !programs[0].held.is_empty()
            }));
            let current = program.held.remove(0);
            program.icon = [7, 8, 9];
            program.menu_label = "_Updated".into();
            program
                .connection
                .send(Message::reply_to(
                    &current,
                    if menu {
                        vec![Value::Uint32(2), program.layout()]
                    } else {
                        vec![program.properties()]
                    },
                ))
                .unwrap();
            program.connection.flush().unwrap();
            assert!(until(&mut shell, &mut [&mut program], |shell, _| {
                let item = shell.buses[0].items.values().next().unwrap();
                if menu {
                    item.entries
                        .first()
                        .is_some_and(|row| row.label == "Updated")
                } else {
                    shell.items()[0]
                        .icon
                        .as_ref()
                        .is_some_and(|icon| icon.pixels[0] == [7, 8, 9, 255])
                }
            }));
        }
    }

    #[test]
    fn unanswered_tray_queries_expire_by_channel_without_polling_idle_items() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        clock.opt_in_watchdog(TRAY_QUERY_REPLY);
        let now = seeddesk_core::clock::behaviour();
        let mut item = Item {
            menu_path: "/Menu".into(),
            ..Item::default()
        };
        item.reading.asked(now, 17);
        item.menu_reading.asked(now, 18);
        item.menu_request = Some(18);
        item.reading.wanted = true;
        let mut items = BTreeMap::from([("fixture".into(), item)]);
        let mut pending = BTreeMap::from([
            (17, Pending::Properties("fixture".into(), 0)),
            (18, Pending::Menu("fixture".into())),
        ]);
        clock.advance(TRAY_QUERY_LIFETIME - Duration::from_millis(1));
        assert_eq!(expire_queries(&mut items, &mut pending), 0);
        clock.advance(Duration::from_millis(1));
        assert_eq!(expire_queries(&mut items, &mut pending), 2);
        assert!(pending.is_empty());
        let item = items.get_mut("fixture").unwrap();
        assert!(item.reading.due(seeddesk_core::clock::behaviour()));
        assert!(!item.menu_reading.due(seeddesk_core::clock::behaviour()));
        assert!(item.menu_request.is_none());
        item.reading.asked(seeddesk_core::clock::behaviour(), 19);
        assert!(!item.reading.due(seeddesk_core::clock::behaviour()));
        assert_eq!(item.reading.outstanding.unwrap().serial, 19);
    }

    #[test]
    fn late_layout_replies_cannot_replace_a_changed_menu_object() {
        let layout_reply = |serial, entry| {
            let node = |id, children| {
                Value::Struct(vec![
                    Value::Int32(id),
                    Value::Array {
                        element: "{sv}".to_owned(),
                        items: Vec::new(),
                    },
                    Value::Array {
                        element: "v".to_owned(),
                        items: children,
                    },
                ])
            };
            let mut call = Message::call(":1.7", "/Menu", MENU_INTERFACE, "GetLayout");
            call.serial = serial;
            Message::reply_to(
                &call,
                vec![
                    Value::Uint32(1),
                    node(0, vec![Value::Variant(Box::new(node(entry, Vec::new())))]),
                ],
            )
        };
        let mut item = Item::default();
        item.set_menu_path("/OldMenu".to_owned());
        item.menu_request = Some(17);
        item.menu_reading.asked(
            seeddesk_core::clock::behaviour(),
            item.menu_request.unwrap(),
        );
        item.set_menu_path("/OldMenu".to_owned());
        assert_eq!(
            item.menu_request,
            Some(17),
            "an unchanged object keeps its request"
        );
        item.set_menu_path("/NewMenu".to_owned());
        assert_eq!(item.menu_request, None);
        item.adopt_menu("fixture", &layout_reply(17, 71));
        assert!(item.entries.is_empty());
        item.menu_request = Some(18);
        item.menu_reading.asked(
            seeddesk_core::clock::behaviour(),
            item.menu_request.unwrap(),
        );
        item.adopt_menu("fixture", &layout_reply(17, 71));
        assert_eq!(item.menu_request, Some(18));
        assert!(
            item.menu_reading.outstanding.is_some(),
            "a stale reply cannot settle the current read"
        );
        item.adopt_menu("fixture", &layout_reply(18, 81));
        assert_eq!(
            item.entries.iter().map(|row| row.id).collect::<Vec<_>>(),
            [81]
        );
        let current = item.entries.clone();
        item.adopt_menu("fixture", &layout_reply(17, 71));
        assert_eq!(item.entries, current);
        let mut old_call = Message::call(":1.7", "/OldMenu", MENU_INTERFACE, "GetLayout");
        old_call.serial = 17;
        item.adopt_menu(
            "fixture",
            &Message::error_to(&old_call, "fixture.Error", "old menu disappeared"),
        );
        assert_eq!(
            item.entries, current,
            "a stale error cannot clear the current menu"
        );
    }
}
