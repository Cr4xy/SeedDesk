//! Standard desktop notifications, from an application's private bus to the
//! generation-owned shell.
//!
//! Every application launch has a session bus of its own.  The bus activates
//! this binary in service mode when a client asks for
//! `org.freedesktop.Notifications`; that process owns notification identifiers,
//! sender identities, expiry, and the D-Bus signals for the lifetime of the
//! bus.  It speaks a small bounded protocol over a private Unix socket to the
//! replaceable desktop worker.  A service reconnects after a worker reload and
//! restates its active notifications, so neither the bus nor the application
//! has to be restarted.
//!
//! Notification text, labels, application names, and icon locations are user
//! content.  None of them is written to the journal here.  Diagnostic lines
//! name only typed events, numeric identifiers/counts, and failure classes.
//!
//! A picture named by path is read in the sender's own view of its files:
//! inside this launch's SeedDesk sandbox for the program in it, never for a
//! program in any other sandbox, and on the host only for a program that sees
//! the host as this service does. Icon names and image data are read as
//! before.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    io::{self, ErrorKind, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            fs::{symlink, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use seeddesk_core::{
    app_sandbox_launch::{self, SandboxLaunch, SandboxProcess},
    desktop_service,
    process_facts::ProcessReference,
};
use serde::{Deserialize, Serialize};

use crate::{
    appearance,
    dbus::{
        Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
        INTROSPECTABLE_INTERFACE, PEER_INTERFACE,
    },
    icon::{self, Bitmap},
};

/// The argument in the activatable service file.
pub const SERVICE_ARGUMENT: &str = "--seeddesk-notifications";

const SERVICE_NAME: &str = "org.freedesktop.Notifications";
const SERVICE_PATH: &str = "/org/freedesktop/Notifications";
const SERVICE_INTERFACE: &str = "org.freedesktop.Notifications";
const SERVICE_EXECUTABLE: &str = "notification-service";
const HOST_LINK: &str = "notification-host";
const HOST_SOCKET_PREFIX: &str = "notification-host-";

const RECONNECT_INTERVAL: Duration = Duration::from_millis(200);
const HOST_IDLE: Duration = Duration::from_secs(2);
const PEER_HELLO_TIMEOUT: Duration = Duration::from_secs(2);
const PEER_HELLO: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.notification_peer_hello");
const PRIMARY_OWNER: i64 = 1;

/// Bounds on one untrusted request and on everything one service or shell may
/// retain.  The shell has a second, smaller history bound; these keep a client
/// from reaching it with an unbounded intermediate representation first.
pub const MAX_APP_NAME_CHARS: usize = 128;
pub const MAX_SUMMARY_CHARS: usize = 256;
pub const MAX_BODY_CHARS: usize = 2048;
pub const MAX_ACTIONS: usize = 4;
pub const MAX_ACTION_KEY_CHARS: usize = 128;
pub const MAX_ACTION_LABEL_CHARS: usize = 128;
pub const MAX_ACTIVE_PER_BUS: usize = 32;
const MAX_HINTS: usize = 32;
const MAX_HINT_KEY_CHARS: usize = 128;
const MAX_ICON_NAME_CHARS: usize = 1024;
const MAX_ICON_EDGE: u32 = 128;
const SHELL_ICON_EDGE: u32 = 32;
const MAX_ICON_FILE_BYTES: u64 = 1024 * 1024;
const MAX_ICON_DATA_BYTES: usize = MAX_ICON_EDGE as usize * MAX_ICON_EDGE as usize * 4;
const MAX_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(8);
const DEFAULT_CRITICAL_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_HOST_PEERS: usize = 64;
const MAX_HOST_EVENTS: usize = 96;
// A reconnect first retires its previous view, then restates every active ID.
// Both must fit at once for a service at its full active-notification bound.
const MAX_EVENTS_PER_INSTANCE: usize = MAX_ACTIVE_PER_BUS + 1;
const MAX_HOST_REQUESTS: usize = 64;
const MAX_SERVICE_EVENTS: usize = 64;
const MAX_IPC_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_IPC_MESSAGES_PER_PUMP: usize = 32;
const MAX_IPC_READS_PER_PUMP: usize = 8;
const MAX_SOURCE_LOOKUPS: usize = 4;
const SOURCE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PENDING_SOURCE_EVENTS: usize = MAX_ACTIVE_PER_BUS + 1;
const MAX_PENDING_SOURCE_BYTES: usize = MAX_IPC_MESSAGE_BYTES;
const MAX_SOURCE_BYTES: usize = 256;

/// A notification's identity across the worker boundary.  The random service
/// instance distinguishes identical D-Bus identifiers on different private
/// buses and survives a generation reload with the activatable service.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationKey {
    pub instance: String,
    pub id: u32,
}

/// One declared action.  The key is sent back to the application unchanged;
/// the label is user-facing text only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationAction {
    pub key: String,
    pub label: String,
}

/// A fitted, straight-RGBA icon.  Keeping the dimensions and bytes explicit
/// lets the shell validate the aggregate before turning it into drawing runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationIcon {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 4]>,
}

impl NotificationIcon {
    fn from_bitmap(bitmap: Bitmap) -> Option<Self> {
        let bitmap = bitmap.fitted(SHELL_ICON_EDGE);
        (!bitmap.is_blank()).then_some(Self {
            width: bitmap.width,
            height: bitmap.height,
            pixels: bitmap.pixels,
        })
    }

    pub fn bitmap(&self) -> Option<Bitmap> {
        self.valid().then(|| Bitmap {
            width: self.width,
            height: self.height,
            pixels: self.pixels.clone(),
        })
    }

    fn valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= SHELL_ICON_EDGE
            && self.height <= SHELL_ICON_EDGE
            && usize::try_from(u64::from(self.width) * u64::from(self.height)).ok()
                == Some(self.pixels.len())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedNotification {
    pub key: NotificationKey,
    pub app_name: String,
    pub desktop_entry: Option<String>,
    pub summary: String,
    pub body: String,
    pub urgency: u8,
    pub icon: Option<NotificationIcon>,
    pub actions: Vec<NotificationAction>,
}

impl PublishedNotification {
    pub fn is_valid(&self) -> bool {
        let action_keys = self
            .actions
            .iter()
            .map(|action| action.key.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        valid_instance(&self.key.instance)
            && self.key.id != 0
            && valid_text(&self.app_name, MAX_APP_NAME_CHARS)
            && self
                .desktop_entry
                .as_deref()
                .is_none_or(|value| valid_text(value, MAX_APP_NAME_CHARS))
            && valid_text(&self.summary, MAX_SUMMARY_CHARS)
            && valid_text(&self.body, MAX_BODY_CHARS)
            && self.urgency <= 2
            && self.icon.as_ref().is_none_or(NotificationIcon::valid)
            && self.actions.len() <= MAX_ACTIONS
            && action_keys.len() == self.actions.len()
            && self.actions.iter().all(|action| {
                !action.key.is_empty()
                    && !action.label.is_empty()
                    && valid_text(&action.key, MAX_ACTION_KEY_CHARS)
                    && valid_text(&action.label, MAX_ACTION_LABEL_CHARS)
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationEvent {
    Notify {
        notification: PublishedNotification,
        /// False for the active-state restatement made after a host reload.
        /// Such a notification remains actionable but is not replayed as a
        /// popup or made unread again.
        fresh: bool,
    },
    Closed {
        key: NotificationKey,
        reason: u32,
    },
    InstanceGone {
        instance: String,
    },
    /// Authoritative active IDs for this one authenticated service. This can
    /// only withdraw an existing shell record, never replay or reactivate it.
    ActiveKeys {
        instance: String,
        ids: BTreeSet<u32>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ServiceWire {
    Hello {
        instance: String,
        active: Vec<PublishedNotification>,
    },
    Notify {
        notification: PublishedNotification,
    },
    Closed {
        key: NotificationKey,
        reason: u32,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum HostWire {
    Close { id: u32, reason: u32 },
    Invoke { id: u32, action: String },
}

#[derive(Clone, Debug)]
enum HostRequest {
    Close {
        key: NotificationKey,
        reason: u32,
    },
    Invoke {
        key: NotificationKey,
        action: String,
    },
}

impl HostRequest {
    fn key(&self) -> &NotificationKey {
        match self {
            Self::Close { key, .. } | Self::Invoke { key, .. } => key,
        }
    }

    fn wire(&self) -> HostWire {
        match self {
            Self::Close { key, reason } => HostWire::Close {
                id: key.id,
                reason: *reason,
            },
            Self::Invoke { key, action } => HostWire::Invoke {
                id: key.id,
                action: action.clone(),
            },
        }
    }
}

struct BoundRequest {
    request: HostRequest,
    owner: Option<ProcessReference>,
    source: Option<String>,
    peer: Option<u64>,
    sent_peer: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
enum RequestRoute {
    Send(usize),
    Wait,
    Drop,
}

#[derive(Default)]
struct ActiveInstance {
    // Only an authenticated desktop relay answer sets source. Application
    // labels and hints never participate. Ownership also fences reconnects
    // from another kernel process, including a reused numeric PID.
    source: Option<String>,
    owner: Option<ProcessReference>,
    peer: Option<u64>,
    keep_binding: bool,
    ids: BTreeSet<u32>,
    retired: bool,
    reconcile: bool,
}

#[derive(Default)]
struct Shared {
    events: VecDeque<NotificationEvent>,
    instances: BTreeMap<String, ActiveInstance>,
    requests: VecDeque<BoundRequest>,
}

pub struct Lifetime;

impl Drop for Lifetime {
    fn drop(&mut self) {
        if let Some(host) = HOST.get() {
            if fs::symlink_metadata(&host.socket)
                .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == host.socket_identity)
            {
                let _ = fs::remove_file(&host.socket);
            }
        }
    }
}

struct Host {
    socket: PathBuf,
    socket_identity: (u64, u64),
    shared: Arc<Mutex<Shared>>,
    nudge: RawFd,
}

static HOST: OnceLock<Host> = OnceLock::new();
static ACCEPTANCE: OnceLock<Mutex<Option<seeddesk_core::activation_exports::AcceptanceObserver>>> =
    OnceLock::new();

/// Adopt the broker's dedicated control descriptor before any thread can fork.
/// This changes only candidate-local descriptor ownership, not live discovery.
pub fn prepare_acceptance() -> Result<()> {
    if ACCEPTANCE.get().is_some() {
        return Ok(());
    }
    let observer = std::env::var(seeddesk_core::activation_exports::ACCEPTANCE_FD_ENV)
        .ok()
        .map(|value| -> Result<_> {
            let fd: RawFd = value.parse().context("invalid acceptance descriptor")?;
            anyhow::ensure!(fd > 2, "invalid acceptance descriptor");
            // SAFETY: the broker inherited this dedicated descriptor exactly
            // once; adoption gives it its sole owner in the worker.
            let owned = unsafe { OwnedFd::from_raw_fd(fd) };
            Ok(seeddesk_core::activation_exports::AcceptanceObserver::from_descriptor(owned)?)
        })
        .transpose()?;
    ACCEPTANCE
        .set(Mutex::new(observer))
        .map_err(|_| anyhow::anyhow!("acceptance was initialized twice"))?;
    Ok(())
}

/// Publish the activatable service before an application bus starts.
pub fn publish(root: &Path, services: &Path) -> Result<()> {
    fs::create_dir_all(root)
        .with_context(|| format!("prepare the notification runtime at {}", root.display()))?;
    fs::set_permissions(root, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("close the notification runtime at {}", root.display()))?;
    fs::create_dir_all(services)
        .with_context(|| format!("prepare notification services at {}", services.display()))?;

    publish_executable(root)?;
    let executable = root.join(SERVICE_EXECUTABLE);
    let command = format!("{} {SERVICE_ARGUMENT}", executable.display());
    if command.split_whitespace().count() != 2 {
        bail!("the notification service executable cannot be stated as two words");
    }
    let service = services.join(format!("{SERVICE_NAME}.service"));
    let stated = format!("[D-BUS Service]\nName={SERVICE_NAME}\nExec={command}\n");
    if fs::read_to_string(&service).ok().as_deref() != Some(stated.as_str()) {
        seeddesk_atomic_file::write(&service, stated)
            .with_context(|| format!("write notification service at {}", service.display()))?;
    }
    Ok(())
}

fn publish_executable(root: &Path) -> Result<()> {
    let executable = root.join(SERVICE_EXECUTABLE);
    let staged = root.join(format!(
        "{SERVICE_EXECUTABLE}.staged-{}",
        std::process::id()
    ));
    let _ = fs::remove_file(&staged);
    symlink(format!("/proc/{}/exe", std::process::id()), &staged)
        .context("point the notification service at this generation")?;
    fs::rename(&staged, &executable).context("publish the notification service executable")
}

pub fn host_socket(root: &Path) -> PathBuf {
    root.join(format!("{HOST_SOCKET_PREFIX}{}.sock", std::process::id()))
}

pub fn adopt(uid: u32, root: &Path) -> Result<()> {
    if HOST.get().is_some() {
        return Ok(());
    }
    let socket = host_socket(root);
    let _ = fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)
        .with_context(|| format!("bind the notification host at {}", socket.display()))?;
    listener.set_nonblocking(true)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let acceptance = ACCEPTANCE
        .get()
        .and_then(|observer| observer.lock().expect("acceptance observer").take());
    let (wake, nudge) = pipe()?;
    let shared = Arc::new(Mutex::new(Shared::default()));
    let thread_shared = Arc::clone(&shared);
    std::thread::Builder::new()
        .name("seeddesk-notifications".to_owned())
        .spawn(move || host_loop(uid, listener, &thread_shared, wake, nudge, acceptance))
        .context("start the notification host thread")?;
    let metadata = fs::symlink_metadata(&socket)?;
    HOST.set(Host {
        socket,
        socket_identity: (metadata.dev(), metadata.ino()),
        shared,
        nudge,
    })
    .map_err(|_| anyhow::anyhow!("the notification host was initialized twice"))?;
    eprintln!("notification_host_started");
    Ok(())
}

/// Drain at most `limit` service events.  Rendering never waits on a bus or a
/// service process; it only folds this already bounded queue into its model.
#[allow(dead_code)] // Compatibility drain for consumers that do not need source policy.
pub fn take_events(limit: usize) -> Vec<NotificationEvent> {
    take_events_with_sources(limit)
        .into_iter()
        .map(|(event, _)| event)
        .collect()
}

/// Drain events with their host-authenticated service source, atomically
/// captured before this drain can retire the instance's bookkeeping. `None`
/// means the trusted desktop explicitly classified the service as unknown.
pub fn take_events_with_sources(limit: usize) -> Vec<(NotificationEvent, Option<String>)> {
    let Some(host) = HOST.get() else {
        return Vec::new();
    };
    with_shared(&host.shared, |shared| {
        drain_events_with_sources(shared, limit)
    })
}

#[cfg(any(test, feature = "test-support"))]
fn drain_events(shared: &mut Shared, limit: usize) -> Vec<NotificationEvent> {
    drain_events_with_sources(shared, limit)
        .into_iter()
        .map(|(event, _)| event)
        .collect()
}

fn drain_events_with_sources(
    shared: &mut Shared,
    limit: usize,
) -> Vec<(NotificationEvent, Option<String>)> {
    // Reserve bounded space for every currently dirty instance. Coalescing
    // leaves only the latest transition for a key, so a queued Notify cannot
    // later revive an ID absent from this mirror.
    let reconciliation_count = shared
        .instances
        .values()
        .filter(|active| active.reconcile)
        .count()
        .min(limit);
    let mut events = (0..(limit - reconciliation_count).min(shared.events.len()))
        .filter_map(|_| shared.events.pop_front())
        .collect::<Vec<_>>();
    // Append authoritative withdrawals after this batch's ordinary events;
    // a full queue must not postpone a lost close until history evicts it.
    let queued = shared
        .events
        .iter()
        .map(event_instance)
        .collect::<BTreeSet<_>>();
    for (instance, active) in &mut shared.instances {
        if events.len() == limit {
            break;
        }
        if active.reconcile {
            events.push(NotificationEvent::ActiveKeys {
                instance: instance.clone(),
                ids: active.ids.clone(),
            });
            active.reconcile = false;
        }
    }
    let events = events
        .into_iter()
        .map(|event| {
            let source = shared
                .instances
                .get(event_instance(&event))
                .and_then(|active| active.source.clone());
            (event, source)
        })
        .collect();
    shared.instances.retain(|instance, active| {
        !active.retired
            || active.keep_binding
            || active.reconcile
            || queued.contains(instance.as_str())
    });
    events
}

fn pending_events(shared: &Shared) -> bool {
    !shared.events.is_empty() || shared.instances.values().any(|active| active.reconcile)
}

pub fn events_pending() -> bool {
    HOST.get()
        .is_some_and(|host| with_shared(&host.shared, |shared| pending_events(shared)))
}

/// A user dismissed a notification.  Reason two is the standard's
/// "dismissed by the user" lifecycle result.
pub fn dismiss(key: &NotificationKey) {
    request(HostRequest::Close {
        key: key.clone(),
        reason: 2,
    });
}

/// The bounded shell had to retire an old active item.  This is neither an
/// application close nor a user dismissal, so the standard's undefined reason
/// is the honest one.
pub fn retire(key: &NotificationKey) {
    request(HostRequest::Close {
        key: key.clone(),
        reason: 4,
    });
}

pub fn invoke(key: &NotificationKey, action: &str) {
    if action.chars().count() > MAX_ACTION_KEY_CHARS || action.len() > 512 {
        return;
    }
    request(HostRequest::Invoke {
        key: key.clone(),
        action: action.to_owned(),
    });
}

fn request(request: HostRequest) {
    let Some(host) = HOST.get() else {
        return;
    };
    with_shared(&host.shared, |shared| {
        let Some(active) = shared.instances.get(&request.key().instance) else {
            return;
        };
        let close = matches!(&request, HostRequest::Close { .. });
        if !active.ids.contains(&request.key().id)
            && !(close && active.retired && active.owner.is_some())
        {
            return;
        }
        if !close && active.peer.is_none() {
            return;
        }
        let bound = BoundRequest {
            owner: active.owner,
            source: active.source.clone(),
            peer: active.peer,
            sent_peer: None,
            request,
        };
        if close {
            shared.requests.retain(|other| {
                !matches!(&other.request, HostRequest::Close { .. })
                    || other.request.key() != bound.request.key()
            });
        }
        if shared.requests.len() >= MAX_HOST_REQUESTS {
            shared.requests.pop_front();
        }
        // Close intent belongs to an immutable binding and survives a brief
        // disconnect. Invokes additionally belong to the exact connection.
        shared.requests.push_back(bound);
    });
    nudge(host.nudge);
}

fn with_shared<T>(shared: &Mutex<Shared>, act: impl FnOnce(&mut Shared) -> T) -> T {
    let mut guard = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    act(&mut guard)
}

fn pipe() -> Result<(RawFd, RawFd)> {
    let mut ends = [0 as libc::c_int; 2];
    // SAFETY: `ends` is the exact two-element output required by pipe2.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(io::Error::last_os_error()).context("open the notification wake-up pipe");
    }
    Ok((ends[0], ends[1]))
}

fn nudge(write: RawFd) {
    if write < 0 {
        return;
    }
    let byte = 0u8;
    // SAFETY: one byte is written to this module's nonblocking pipe.  A full
    // pipe already represents the same pending wake-up.
    unsafe { libc::write(write, std::ptr::addr_of!(byte).cast(), 1) };
}

#[derive(Debug, PartialEq, Eq)]
enum SourceLookup {
    Resolved(Option<String>),
    Unavailable,
}

fn parse_source_answer(bytes: &[u8]) -> SourceLookup {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Answer {
        version: u32,
        // Value, rather than Option, makes an omitted source a malformed
        // answer instead of an explicit unclassified result.
        source: serde_json::Value,
    }
    let Ok(answer) = serde_json::from_slice::<Answer>(bytes) else {
        return SourceLookup::Unavailable;
    };
    if answer.version != 1 {
        return SourceLookup::Unavailable;
    }
    match answer.source {
        serde_json::Value::Null => SourceLookup::Resolved(None),
        serde_json::Value::String(source)
            if source.len() <= MAX_SOURCE_BYTES
                && !source.chars().any(char::is_control)
                && source
                    .strip_prefix("catalog:")
                    .or_else(|| source.strip_prefix("desktop:"))
                    .is_some_and(|suffix| !suffix.is_empty()) =>
        {
            SourceLookup::Resolved(Some(source))
        }
        _ => SourceLookup::Unavailable,
    }
}

fn process_reference(pid: u32) -> Option<ProcessReference> {
    seeddesk_core::process_facts::reference(&PathBuf::from(format!("/proc/{pid}")), pid)
        .ok()
        .flatten()
}

fn process_ended(owner: ProcessReference) -> bool {
    match seeddesk_core::process_facts::reference(
        &PathBuf::from(format!("/proc/{}", owner.pid)),
        owner.pid,
    ) {
        Ok(current) => current != Some(owner),
        Err(error) => error.kind() == ErrorKind::NotFound,
    }
}

struct LookupWorker {
    nonce: u64,
    cancelled: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

struct LookupCompletion {
    nonce: u64,
    answer: SourceLookup,
    ended: Vec<(String, ProcessReference)>,
}

struct SourceLookups {
    workers: Vec<LookupWorker>,
    send: mpsc::SyncSender<LookupCompletion>,
    receive: mpsc::Receiver<LookupCompletion>,
    socket: PathBuf,
    nudge: RawFd,
}

impl SourceLookups {
    fn new(uid: u32, nudge: RawFd) -> Self {
        // A worker can finish just after the receiver was drained, be reaped,
        // and free a slot before its answer is consumed. Reserve both batches.
        let (send, receive) = mpsc::sync_channel(MAX_SOURCE_LOOKUPS * 2);
        Self {
            workers: Vec::new(),
            send,
            receive,
            socket: desktop_service::socket_path(uid),
            nudge,
        }
    }

    fn advance(&mut self, peers: &mut [HostPeer], shared: &Mutex<Shared>) {
        while let Ok(completion) = self.receive.try_recv() {
            complete_source_lookup(peers, completion.nonce, completion.answer);
            with_shared(shared, |state| {
                release_ended_bindings(state, &completion.ended)
            });
        }
        // Never block the host thread joining a live worker; only join after is_finished().
        let mut index = 0;
        while index < self.workers.len() {
            if self.workers[index].thread.is_finished() {
                let worker = self.workers.swap_remove(index);
                if worker.thread.join().is_err() {
                    complete_source_lookup(peers, worker.nonce, SourceLookup::Unavailable);
                }
            } else {
                index += 1;
            }
        }
        for peer in peers {
            if self.workers.len() == MAX_SOURCE_LOOKUPS {
                break;
            }
            if !peer.lookup_due(PEER_HELLO.now()) {
                continue;
            }
            let send = self.send.clone();
            let socket = self.socket.clone();
            let nudge_fd = self.nudge;
            let nonce = peer.nonce;
            let owner = peer.owner;
            // Keep immutable ownership after content is drained. A new
            // lookup may reclaim only disconnected bindings whose kernel
            // process has ended; proc reads happen on this worker too.
            let retired = with_shared(shared, |state| {
                state
                    .instances
                    .iter()
                    .filter_map(|(instance, active)| {
                        (active.retired && active.keep_binding && active.peer.is_none())
                            .then_some(active.owner)
                            .flatten()
                            .map(|owner| (instance.clone(), owner))
                    })
                    .collect::<Vec<_>>()
            });
            let cancelled = Arc::clone(&peer.cancelled);
            let worker_cancelled = Arc::clone(&cancelled);
            let worker = std::thread::Builder::new()
                .name("notification-source".to_owned())
                .spawn(move || {
                    let answer = lookup_source(&socket, owner, &worker_cancelled);
                    let ended = retired
                        .into_iter()
                        .filter(|(_, owner)| process_ended(*owner))
                        .collect();
                    // At most four workers can produce outstanding answers.
                    // A disconnected peer's nonce is simply ignored by the
                    // host, and no completion can stall this worker.
                    let _ = send.try_send(LookupCompletion {
                        nonce,
                        answer,
                        ended,
                    });
                    nudge(nudge_fd);
                });
            match worker {
                Ok(thread) => {
                    peer.lookup_inflight = true;
                    self.workers.push(LookupWorker {
                        nonce,
                        cancelled,
                        thread,
                    });
                }
                Err(_) => peer.finish_lookup(SourceLookup::Unavailable),
            }
        }
    }
}

impl Drop for SourceLookups {
    fn drop(&mut self) {
        for worker in &self.workers {
            worker.cancelled.store(true, Ordering::Release);
        }
        for worker in self.workers.drain(..) {
            let _ = worker.thread.join();
        }
    }
}

fn lookup_source(
    socket: &Path,
    owner: Option<ProcessReference>,
    cancelled: &AtomicBool,
) -> SourceLookup {
    let Some(owner) = owner else {
        return SourceLookup::Unavailable;
    };
    if cancelled.load(Ordering::Acquire) || process_reference(owner.pid) != Some(owner) {
        return SourceLookup::Unavailable;
    }
    let answer = desktop_service::call_from_active_desktop(
        socket,
        br#"{"service":"notification_source","version":1}"#,
        Some(owner.pid),
        SOURCE_LOOKUP_TIMEOUT,
        cancelled,
    );
    if cancelled.load(Ordering::Acquire) || process_reference(owner.pid) != Some(owner) {
        return SourceLookup::Unavailable;
    }
    answer
        .map(|bytes| parse_source_answer(&bytes))
        .unwrap_or(SourceLookup::Unavailable)
}

fn complete_source_lookup(peers: &mut [HostPeer], nonce: u64, answer: SourceLookup) {
    if let Some(peer) = peers
        .iter_mut()
        .find(|peer| peer.nonce == nonce && peer.lookup_inflight)
    {
        peer.finish_lookup(answer);
    }
}

fn release_ended_bindings(shared: &mut Shared, ended: &[(String, ProcessReference)]) {
    for (instance, owner) in ended {
        if shared.instances.get(instance).is_some_and(|active| {
            active.retired
                && active.peer.is_none()
                && active.owner == Some(*owner)
                && !active.reconcile
        }) && !shared
            .events
            .iter()
            .any(|event| event_instance(event) == instance)
        {
            shared.instances.remove(instance);
        }
    }
}

struct HostPeer {
    stream: UnixStream,
    nonce: u64,
    uid: u32,
    owner: Option<ProcessReference>,
    source: Option<Option<String>>,
    pending: VecDeque<ServiceWire>,
    pending_bytes: usize,
    held_through_failure: bool,
    lookup_inflight: bool,
    retry_at: Instant,
    cancelled: Arc<AtomicBool>,
    incoming: Vec<u8>,
    outgoing: Vec<u8>,
    read_caught_up: bool,
    instance: Option<String>,
    connected_at: Instant,
}

impl HostPeer {
    fn new(stream: UnixStream) -> io::Result<Self> {
        static NEXT_PEER: AtomicU64 = AtomicU64::new(1);
        let nonce = NEXT_PEER
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .map_err(|_| io::Error::other("notification peer identities exhausted"))?;
        let (pid, uid) = peer_credentials(&stream)
            .ok_or_else(|| io::Error::other("notification peer credentials unavailable"))?;
        stream.set_nonblocking(true)?;
        let connected_at = PEER_HELLO.now();
        Ok(Self {
            stream,
            nonce,
            uid,
            owner: process_reference(pid),
            source: None,
            pending: VecDeque::new(),
            pending_bytes: 0,
            held_through_failure: false,
            lookup_inflight: false,
            retry_at: connected_at,
            cancelled: Arc::new(AtomicBool::new(false)),
            incoming: Vec::new(),
            outgoing: Vec::new(),
            read_caught_up: false,
            instance: None,
            connected_at,
        })
    }

    fn lookup_due(&self, now: Instant) -> bool {
        self.source.is_none()
            && !self.pending.is_empty()
            && !self.lookup_inflight
            && now >= self.retry_at
    }

    fn finish_lookup(&mut self, answer: SourceLookup) {
        self.lookup_inflight = false;
        match answer {
            SourceLookup::Resolved(source) => self.source = Some(source),
            SourceLookup::Unavailable => {
                // Failure grants no unclassified admission: it could hide an
                // app's Off policy. Retry on the existing host poll deadline,
                // and never replay held content as a popup on recovery.
                self.held_through_failure = true;
                self.retry_at = PEER_HELLO.now() + RECONNECT_INTERVAL;
            }
        }
    }

    fn retain_until_resolved(&mut self, wire: ServiceWire) -> bool {
        match &wire {
            ServiceWire::Hello { instance, active }
                if self.pending.is_empty() && valid_hello(instance, active) => {}
            ServiceWire::Hello { .. } => return false,
            _ if self.pending.is_empty() => return false,
            _ => {}
        }
        let Ok(bytes) = serde_json::to_vec(&wire) else {
            return false;
        };
        if self.pending.len() >= MAX_PENDING_SOURCE_EVENTS
            || self.pending_bytes.saturating_add(bytes.len()) > MAX_PENDING_SOURCE_BYTES
        {
            return false;
        }
        self.pending_bytes += bytes.len();
        self.pending.push_back(wire);
        true
    }

    fn deliver_pending(&mut self, shared: &Mutex<Shared>) -> bool {
        if self.source.is_none() {
            return true;
        }
        let fresh = !self.held_through_failure;
        let delivered = with_shared(shared, |state| {
            while let Some(wire) = self.pending.pop_front() {
                if !adopt_wire_in_state(self, wire, state, fresh) {
                    return false;
                }
            }
            true
        });
        if !delivered {
            return false;
        }
        self.pending_bytes = 0;
        true
    }

    fn receive_wire(&mut self, wire: ServiceWire, shared: &Mutex<Shared>) -> bool {
        if self.source.is_none() {
            self.retain_until_resolved(wire)
        } else {
            let fresh = !self.held_through_failure;
            adopt_wire_with_freshness(self, wire, shared, fresh)
        }
    }

    fn finish_read_batch(&mut self) {
        if self.source.is_some() && self.read_caught_up && self.incoming.is_empty() {
            // Socket-buffered transitions can predate recovery too. Only
            // content after catching up may become a fresh popup again.
            self.held_through_failure = false;
        }
    }

    fn fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }

    fn has_buffered_message(&self) -> bool {
        self.incoming.contains(&b'\n')
    }

    fn pump_read(&mut self) -> Result<Vec<ServiceWire>> {
        self.read_caught_up = false;
        for _ in 0..MAX_IPC_READS_PER_PUMP {
            let mut bytes = [0u8; 8192];
            match self.stream.read(&mut bytes) {
                Ok(0) => bail!("notification IPC peer ended"),
                Ok(read) => {
                    if self.incoming.len().saturating_add(read) > MAX_IPC_MESSAGE_BYTES {
                        bail!("notification IPC input exceeded its bound");
                    }
                    self.incoming.extend_from_slice(&bytes[..read]);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    self.read_caught_up = true;
                    break;
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error).context("read notification IPC"),
            }
        }
        let mut messages = Vec::new();
        while messages.len() < MAX_IPC_MESSAGES_PER_PUMP {
            let Some(end) = self.incoming.iter().position(|byte| *byte == b'\n') else {
                break;
            };
            let line = self.incoming.drain(..=end).collect::<Vec<_>>();
            let wire = serde_json::from_slice::<ServiceWire>(&line[..line.len() - 1])
                .context("decode notification IPC")?;
            messages.push(wire);
        }
        Ok(messages)
    }

    fn queue(&mut self, wire: HostWire) -> Result<()> {
        let mut encoded = serde_json::to_vec(&wire)?;
        encoded.push(b'\n');
        if encoded.len() > MAX_IPC_MESSAGE_BYTES
            || self.outgoing.len().saturating_add(encoded.len()) > MAX_IPC_MESSAGE_BYTES
        {
            bail!("notification IPC output exceeded its bound");
        }
        self.outgoing.extend(encoded);
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        while !self.outgoing.is_empty() {
            match self.stream.write(&self.outgoing) {
                Ok(0) => bail!("notification IPC peer stopped reading"),
                Ok(written) => {
                    self.outgoing.drain(..written);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error).context("write notification IPC"),
            }
        }
        Ok(())
    }
}

impl Drop for HostPeer {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

fn host_loop(
    uid: u32,
    listener: UnixListener,
    shared: &Mutex<Shared>,
    wake: RawFd,
    nudge_fd: RawFd,
    mut acceptance: Option<seeddesk_core::activation_exports::AcceptanceObserver>,
) {
    let mut peers: Vec<HostPeer> = Vec::new();
    let mut lookups = SourceLookups::new(uid, nudge_fd);
    loop {
        if let Some(observer) = &mut acceptance {
            use seeddesk_core::activation_exports::AcceptanceState;
            match observer.state() {
                Ok(AcceptanceState::Active) => {}
                Ok(AcceptanceState::Prepared) => {
                    let mut descriptor = libc::pollfd {
                        fd: observer.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: this thread owns the live acceptance endpoint.
                    unsafe {
                        libc::poll(&mut descriptor, 1, -1);
                    }
                    continue;
                }
                _ => break,
            }
        }

        while peers.len() < MAX_HOST_PEERS {
            match listener.accept() {
                Ok((stream, _)) => match HostPeer::new(stream) {
                    Ok(peer) if peer.uid == uid => peers.push(peer),
                    Ok(_) => eprintln!("notification_peer_rejected class=credentials"),
                    Err(_) => eprintln!("notification_peer_rejected class=transport"),
                },
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    eprintln!("notification_host_accept_failed class=transport");
                    break;
                }
            }
        }
        lookups.advance(&mut peers, shared);
        let mut removed = Vec::new();
        for (index, peer) in peers.iter_mut().enumerate() {
            if peer.instance.is_none()
                && peer.pending.is_empty()
                && PEER_HELLO.since(peer.connected_at) >= PEER_HELLO_TIMEOUT
            {
                removed.push(index);
                continue;
            }
            match peer.pump_read() {
                Ok(messages) => {
                    // Observe disconnect before adopting a completed lookup's
                    // retained content. No late result revives a dead peer.
                    if !peer.deliver_pending(shared) {
                        removed.push(index);
                        continue;
                    }
                    for message in messages {
                        if !peer.receive_wire(message, shared) {
                            removed.push(index);
                            break;
                        }
                    }
                    peer.finish_read_batch();
                }
                Err(_) => removed.push(index),
            }
        }

        let requests = with_shared(shared, |state| std::mem::take(&mut state.requests));
        let mut retained = VecDeque::new();
        for mut request in requests {
            let route = with_shared(shared, |state| request_route(&peers, state, &request));
            let close = matches!(&request.request, HostRequest::Close { .. });
            match route {
                RequestRoute::Send(index) if !removed.contains(&index) => {
                    if peers[index].queue(request.request.wire()).is_err() {
                        removed.push(index);
                    } else {
                        request.sent_peer = Some(peers[index].nonce);
                    }
                    if close {
                        retained.push_back(request);
                    }
                }
                RequestRoute::Wait | RequestRoute::Send(_) if close => retained.push_back(request),
                _ => {}
            }
        }
        with_shared(shared, |state| {
            retained.append(&mut state.requests);
            while retained.len() > MAX_HOST_REQUESTS {
                retained.pop_front();
            }
            state.requests = retained;
        });

        for (index, peer) in peers.iter_mut().enumerate() {
            if peer.flush().is_err() {
                removed.push(index);
            }
        }
        removed.sort_unstable();
        removed.dedup();
        for index in removed.into_iter().rev() {
            let peer = peers.remove(index);
            disconnect_peer(&peer, shared);
        }
        lookups.advance(&mut peers, shared);
        host_wait(
            &listener,
            &peers,
            wake,
            lookups.workers.len() < MAX_SOURCE_LOOKUPS,
            acceptance.as_ref().map_or(-1, AsRawFd::as_raw_fd),
        );
    }
}

fn request_route(peers: &[HostPeer], shared: &Shared, bound: &BoundRequest) -> RequestRoute {
    let Some(active) = shared.instances.get(&bound.request.key().instance) else {
        return RequestRoute::Drop;
    };
    if active.owner != bound.owner || active.source != bound.source {
        return RequestRoute::Drop;
    }
    let close = matches!(&bound.request, HostRequest::Close { .. });
    let Some(nonce) = active.peer else {
        return if close && active.owner.is_some() {
            RequestRoute::Wait
        } else {
            RequestRoute::Drop
        };
    };
    if !active.ids.contains(&bound.request.key().id) || (!close && bound.peer != Some(nonce)) {
        return RequestRoute::Drop;
    }
    if bound.sent_peer == Some(nonce) {
        return RequestRoute::Wait;
    }
    peers
        .iter()
        .position(|peer| {
            peer.nonce == nonce
                && peer.instance.as_deref() == Some(bound.request.key().instance.as_str())
        })
        .map_or(RequestRoute::Drop, RequestRoute::Send)
}

fn disconnect_peer(peer: &HostPeer, shared: &Mutex<Shared>) {
    peer.cancelled.store(true, Ordering::Release);
    // End the socket itself; a fork-inherited descriptor must not keep this
    // host's disconnected incarnation alive.
    let _ = peer.stream.shutdown(std::net::Shutdown::Both);
    let Some(instance) = &peer.instance else {
        return;
    };
    with_shared(shared, |state| {
        let Some(active) = state.instances.get_mut(instance) else {
            return;
        };
        if active.peer != Some(peer.nonce) {
            return;
        }
        active.peer = None;
        active.keep_binding = active.owner.is_some();
        active.ids.clear();
        active.retired = true;
        state.requests.retain(|bound| {
            bound.peer != Some(peer.nonce) || matches!(&bound.request, HostRequest::Close { .. })
        });
        queue_event(
            state,
            NotificationEvent::InstanceGone {
                instance: instance.clone(),
            },
        );
    });
}

#[cfg(test)]
fn adopt_wire(peer: &mut HostPeer, wire: ServiceWire, shared: &Mutex<Shared>) -> bool {
    adopt_wire_with_freshness(peer, wire, shared, true)
}

fn valid_hello(instance: &str, active: &[PublishedNotification]) -> bool {
    valid_instance(instance)
        && active.len() <= MAX_ACTIVE_PER_BUS
        && active
            .iter()
            .all(|notification| notification.key.instance == instance && notification.is_valid())
        && active
            .iter()
            .map(|notification| notification.key.id)
            .collect::<BTreeSet<_>>()
            .len()
            == active.len()
}

fn adopt_wire_with_freshness(
    peer: &mut HostPeer,
    wire: ServiceWire,
    shared: &Mutex<Shared>,
    fresh: bool,
) -> bool {
    with_shared(shared, |state| {
        adopt_wire_in_state(peer, wire, state, fresh)
    })
}

fn adopt_wire_in_state(
    peer: &mut HostPeer,
    wire: ServiceWire,
    state: &mut Shared,
    fresh: bool,
) -> bool {
    let Some(source) = &peer.source else {
        return false;
    };
    match wire {
        ServiceWire::Hello { instance, active } => {
            if peer.instance.is_some() || !valid_hello(&instance, &active) {
                eprintln!("notification_peer_rejected class=protocol");
                return false;
            }
            let ids = active
                .iter()
                .map(|notification| notification.key.id)
                .collect::<BTreeSet<_>>();
            if let Some(existing) = state.instances.get(&instance) {
                if existing.peer.is_some()
                    || existing.owner.is_none()
                    || existing.owner != peer.owner
                    || existing.source != *source
                {
                    eprintln!("notification_peer_rejected class=binding");
                    return false;
                }
            }
            if !state.instances.contains_key(&instance) && state.instances.len() == MAX_HOST_PEERS {
                eprintln!("notification_hello_deferred class=reconciliation_capacity");
                return false;
            }
            let mirror = state.instances.entry(instance.clone()).or_default();
            mirror.source = source.clone();
            mirror.owner = peer.owner;
            mirror.peer = Some(peer.nonce);
            queue_event(
                state,
                NotificationEvent::InstanceGone {
                    instance: instance.clone(),
                },
            );
            for notification in active {
                queue_event(
                    state,
                    NotificationEvent::Notify {
                        notification,
                        fresh: false,
                    },
                );
            }
            let mirror = state.instances.get_mut(&instance).unwrap();
            mirror.ids = ids;
            mirror.retired = false;
            peer.instance = Some(instance);
            true
        }
        ServiceWire::Notify { notification }
            if peer.instance.as_deref() == Some(notification.key.instance.as_str())
                && notification.is_valid()
                && owns_instance_in_state(peer, state) =>
        {
            push_event_in_state(
                state,
                NotificationEvent::Notify {
                    notification,
                    fresh,
                },
            )
        }
        ServiceWire::Closed { key, reason }
            if peer.instance.as_deref() == Some(key.instance.as_str())
                && key.id != 0
                && (1..=4).contains(&reason)
                && owns_instance_in_state(peer, state) =>
        {
            push_event_in_state(state, NotificationEvent::Closed { key, reason });
            true
        }
        _ => {
            eprintln!("notification_peer_rejected class=protocol");
            false
        }
    }
}

#[cfg(test)]
fn owns_instance(peer: &HostPeer, shared: &Mutex<Shared>) -> bool {
    with_shared(shared, |state| owns_instance_in_state(peer, state))
}

fn owns_instance_in_state(peer: &HostPeer, shared: &Shared) -> bool {
    peer.instance.as_ref().is_some_and(|instance| {
        shared
            .instances
            .get(instance)
            .is_some_and(|active| active.peer == Some(peer.nonce))
    })
}

fn event_instance(event: &NotificationEvent) -> &str {
    match event {
        NotificationEvent::Notify { notification, .. } => &notification.key.instance,
        NotificationEvent::Closed { key, .. } => &key.instance,
        NotificationEvent::InstanceGone { instance }
        | NotificationEvent::ActiveKeys { instance, .. } => instance,
    }
}

#[cfg(any(test, feature = "test-support"))]
fn push_event(shared: &Mutex<Shared>, event: NotificationEvent) -> bool {
    with_shared(shared, |state| push_event_in_state(state, event))
}

fn push_event_in_state(state: &mut Shared, event: NotificationEvent) -> bool {
    let instance = event_instance(&event).to_owned();
    if !state.instances.contains_key(&instance) && state.instances.len() == MAX_HOST_PEERS {
        return false;
    }
    let mirror = state.instances.entry(instance).or_default();
    match &event {
        NotificationEvent::Notify { notification, .. } => {
            if !mirror.ids.contains(&notification.key.id) && mirror.ids.len() == MAX_ACTIVE_PER_BUS
            {
                return false;
            }
            mirror.ids.insert(notification.key.id);
            mirror.retired = false;
        }
        NotificationEvent::Closed { key, .. } => {
            mirror.ids.remove(&key.id);
        }
        NotificationEvent::InstanceGone { .. } => {
            mirror.ids.clear();
            mirror.retired = true;
        }
        NotificationEvent::ActiveKeys { .. } => {
            unreachable!("reconciliation is outside the queue")
        }
    }
    queue_event(state, event);
    true
}

fn queue_event(state: &mut Shared, event: NotificationEvent) {
    let instance = event_instance(&event).to_owned();
    // Same-key coalescing retains the latest transition; an authoritative
    // Hello/disconnect supersedes this instance's preceding transitions.
    state.events.retain(|queued| match (&event, queued) {
        (
            NotificationEvent::Notify { notification, .. },
            NotificationEvent::Notify {
                notification: other,
                ..
            },
        ) => notification.key != other.key,
        (NotificationEvent::Notify { notification, .. }, NotificationEvent::Closed { key, .. }) => {
            notification.key != *key
        }
        (NotificationEvent::Closed { key, .. }, NotificationEvent::Notify { notification, .. }) => {
            *key != notification.key
        }
        (NotificationEvent::Closed { key, .. }, NotificationEvent::Closed { key: other, .. }) => {
            key != other
        }
        (NotificationEvent::InstanceGone { .. }, _) => event_instance(queued) != instance,
        _ => true,
    });
    while state
        .events
        .iter()
        .filter(|queued| event_instance(queued) == instance)
        .count()
        >= MAX_EVENTS_PER_INSTANCE
    {
        let index = state
            .events
            .iter()
            .position(|queued| event_instance(queued) == instance)
            .unwrap();
        let evicted = state.events.remove(index).unwrap();
        state
            .instances
            .get_mut(event_instance(&evicted))
            .unwrap()
            .reconcile = true;
    }
    if state.events.len() >= MAX_HOST_EVENTS {
        let evicted = state.events.pop_front().unwrap();
        state
            .instances
            .get_mut(event_instance(&evicted))
            .unwrap()
            .reconcile = true;
    }
    state.events.push_back(event);
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct TestEventQueue(Mutex<Shared>);
#[cfg(any(test, feature = "test-support"))]
impl TestEventQueue {
    pub fn new() -> Self {
        Self(Mutex::new(Shared::default()))
    }
    pub fn push(&self, event: NotificationEvent) {
        assert!(push_event(&self.0, event));
    }
    pub fn take(&self, limit: usize) -> Vec<NotificationEvent> {
        with_shared(&self.0, |shared| drain_events(shared, limit))
    }
}

fn peer_credentials(stream: &UnixStream) -> Option<(u32, u32)> {
    // SAFETY: the kernel fills exactly one `ucred` for this connected Unix
    // socket, with the length initialized to that structure's size.
    unsafe {
        let mut credentials: libc::ucred = std::mem::zeroed();
        let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let result = libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::addr_of_mut!(credentials).cast(),
            std::ptr::addr_of_mut!(length),
        );
        (result == 0 && length as usize == std::mem::size_of::<libc::ucred>())
            .then(|| u32::try_from(credentials.pid).ok().filter(|pid| *pid != 0))
            .flatten()
            .map(|pid| (pid, credentials.uid))
    }
}

fn host_wait(
    listener: &UnixListener,
    peers: &[HostPeer],
    wake: RawFd,
    can_lookup: bool,
    acceptance: RawFd,
) {
    // Skip poll if a peer already has buffered/decoded messages, or we would wait for bytes that
    // never arrive.
    if peers.iter().any(|peer| {
        peer.has_buffered_message() || (peer.source.is_some() && !peer.pending.is_empty())
    }) {
        return;
    }
    let now = PEER_HELLO.now();
    let timeout = peers.iter().fold(HOST_IDLE, |timeout, peer| {
        if peer.instance.is_none() && peer.pending.is_empty() {
            timeout.min((peer.connected_at + PEER_HELLO_TIMEOUT).saturating_duration_since(now))
        } else if can_lookup && peer.source.is_none() && !peer.lookup_inflight {
            timeout.min(peer.retry_at.saturating_duration_since(now))
        } else {
            timeout
        }
    });
    let mut fds = Vec::new();
    if acceptance >= 0 {
        fds.push(libc::pollfd {
            fd: acceptance,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    // Do not poll listener at MAX_HOST_PEERS; polling a readable unaccepted socket busy-loops.
    if peers.len() < MAX_HOST_PEERS {
        fds.push(libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
    }
    if wake >= 0 {
        fds.push(libc::pollfd {
            fd: wake,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    fds.extend(peers.iter().map(|peer| libc::pollfd {
        fd: peer.fd(),
        events: libc::POLLIN
            | if peer.outgoing.is_empty() {
                0
            } else {
                libc::POLLOUT
            },
        revents: 0,
    }));
    // SAFETY: every descriptor is owned by an object retained for this call.
    unsafe {
        libc::poll(
            fds.as_mut_ptr(),
            fds.len() as libc::nfds_t,
            i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX),
        )
    };
    if wake >= 0 {
        let mut drain = [0u8; 64];
        // SAFETY: bounded reads from this module's nonblocking pipe.
        while unsafe { libc::read(wake, drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
    }
}

struct ActiveNotification {
    published: PublishedNotification,
    sender: String,
    expires: Option<Instant>,
    order: u64,
}

struct Server {
    instance: String,
    next_id: u32,
    next_order: u64,
    active: BTreeMap<u32, ActiveNotification>,
    /// Where a picture a sender names by path is read, by that sender.
    pictures: Box<dyn FnMut(&str) -> PictureFiles>,
}

struct Effects {
    messages: Vec<Message>,
    events: Vec<ServiceWire>,
    rejected: bool,
}

impl Effects {
    fn reply(message: Message) -> Self {
        Self {
            messages: vec![message],
            events: Vec::new(),
            rejected: false,
        }
    }

    fn rejected(message: Message) -> Self {
        Self {
            messages: vec![message],
            events: Vec::new(),
            rejected: true,
        }
    }
}

impl Server {
    fn new(instance: String) -> Self {
        Self {
            instance,
            next_id: 1,
            next_order: 1,
            active: BTreeMap::new(),
            pictures: Box::new(|_| PictureFiles::Refused),
        }
    }

    fn with_pictures(mut self, pictures: impl FnMut(&str) -> PictureFiles + 'static) -> Self {
        self.pictures = Box::new(pictures);
        self
    }

    fn snapshot(&self) -> Vec<PublishedNotification> {
        let mut active = self
            .active
            .values()
            .map(|notification| (notification.order, notification.published.clone()))
            .collect::<Vec<_>>();
        active.sort_by_key(|(order, _)| *order);
        active
            .into_iter()
            .map(|(_, notification)| notification)
            .collect()
    }

    fn receive_messages(
        &mut self,
        receive: impl FnOnce() -> Result<Vec<Message>>,
        clock: impl FnOnce() -> Instant,
    ) -> Result<Effects> {
        let messages = receive()?;
        // Read clock after receive() so due expiries queue ahead of new call replies.
        let now = clock();
        let mut effects = self.expire(now);
        for message in messages {
            if message.kind == MessageKind::MethodCall {
                effects.append(self.handle_call(&message, now));
            } else if let Some(sender) = sender_disconnected(&message) {
                effects.append(self.sender_gone(sender));
            }
        }
        Ok(effects)
    }

    fn handle_call(&mut self, call: &Message, now: Instant) -> Effects {
        if call.path.as_deref() != Some(SERVICE_PATH) {
            return Effects::rejected(Message::error_to(
                call,
                "org.freedesktop.DBus.Error.UnknownObject",
                "the notification service exports one object",
            ));
        }
        if call.is(SERVICE_INTERFACE, "GetCapabilities") {
            if !call.body.is_empty() {
                return invalid_args(call);
            }
            return Effects::reply(Message::reply_to(
                call,
                vec![Value::strings(
                    ["actions", "body", "icon-static"]
                        .into_iter()
                        .map(str::to_owned),
                )],
            ));
        }
        if call.is(SERVICE_INTERFACE, "GetServerInformation") {
            if !call.body.is_empty() {
                return invalid_args(call);
            }
            return Effects::reply(Message::reply_to(
                call,
                vec![
                    Value::Str("SeedDesk".to_owned()),
                    Value::Str("SeedDesk".to_owned()),
                    Value::Str(seeddesk_core::build_identity::build_id().to_owned()),
                    Value::Str("1.2".to_owned()),
                ],
            ));
        }
        if call.is(SERVICE_INTERFACE, "Notify") {
            return self.notify(call, now);
        }
        if call.is(SERVICE_INTERFACE, "CloseNotification") {
            return self.close_call(call);
        }
        if call.is(INTROSPECTABLE_INTERFACE, "Introspect") {
            if !call.body.is_empty() {
                return invalid_args(call);
            }
            return Effects::reply(Message::reply_to(
                call,
                vec![Value::Str(INTROSPECTION.to_owned())],
            ));
        }
        if call.is(PEER_INTERFACE, "Ping") {
            return Effects::reply(Message::reply_to(call, Vec::new()));
        }
        Effects::rejected(Message::error_to(
            call,
            "org.freedesktop.DBus.Error.UnknownMethod",
            "the notification service does not implement that method",
        ))
    }

    fn notify(&mut self, call: &Message, now: Instant) -> Effects {
        let sender = match call
            .sender
            .as_deref()
            .filter(|sender| sender.starts_with(':'))
        {
            Some(sender) => sender.to_owned(),
            None => return invalid_args(call),
        };
        let incoming = match IncomingNotification::parse(call, &mut || (self.pictures)(&sender)) {
            Ok(incoming) => incoming,
            Err(_) => return invalid_args(call),
        };
        let replacement = (incoming.replaces_id != 0)
            .then_some(incoming.replaces_id)
            .filter(|id| {
                self.active
                    .get(id)
                    .is_some_and(|notification| notification.sender == sender)
            });
        let id = replacement.unwrap_or_else(|| self.allocate_id());
        let mut effects = Effects::reply(Message::reply_to(call, vec![Value::Uint32(id)]));
        if replacement.is_none() && self.active.len() >= MAX_ACTIVE_PER_BUS {
            if let Some(oldest) = self
                .active
                .iter()
                .min_by_key(|(_, notification)| notification.order)
                .map(|(id, _)| *id)
            {
                effects.append(self.close(oldest, 4));
            }
        }
        let timeout = incoming.timeout();
        let published = PublishedNotification {
            key: NotificationKey {
                instance: self.instance.clone(),
                id,
            },
            app_name: incoming.app_name,
            desktop_entry: incoming.desktop_entry,
            summary: incoming.summary,
            body: incoming.body,
            urgency: incoming.urgency,
            icon: incoming.icon,
            actions: incoming.actions,
        };
        let order = replacement
            .and_then(|id| self.active.get(&id).map(|notification| notification.order))
            .unwrap_or_else(|| {
                let order = self.next_order;
                self.next_order = self.next_order.saturating_add(1);
                order
            });
        self.active.insert(
            id,
            ActiveNotification {
                published: published.clone(),
                sender,
                expires: timeout.map(|timeout| now + timeout),
                order,
            },
        );
        effects.events.push(ServiceWire::Notify {
            notification: published,
        });
        effects
    }

    fn close_call(&mut self, call: &Message) -> Effects {
        let [Value::Uint32(id)] = call.body.as_slice() else {
            return invalid_args(call);
        };
        let sender = call.sender.as_deref().unwrap_or_default();
        let owned = self
            .active
            .get(id)
            .is_some_and(|notification| notification.sender == sender);
        let mut effects = Effects::reply(Message::reply_to(call, Vec::new()));
        if owned {
            effects.append(self.close(*id, 3));
        }
        effects
    }

    fn expire(&mut self, now: Instant) -> Effects {
        let due = self
            .active
            .iter()
            .filter(|(_, notification)| notification.expires.is_some_and(|at| at <= now))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        let mut effects = Effects {
            messages: Vec::new(),
            events: Vec::new(),
            rejected: false,
        };
        for id in due {
            effects.append(self.close(id, 1));
        }
        effects
    }

    fn sender_gone(&mut self, _sender: &str) -> Effects {
        // Notifications outlive client disconnects (e.g. notify-send); keep original sender for
        // ownership.
        empty_effects()
    }

    fn command(&mut self, command: HostWire) -> Effects {
        match command {
            HostWire::Close { id, reason } if (1..=4).contains(&reason) => self.close(id, reason),
            HostWire::Invoke { id, action } => {
                let Some(notification) = self.active.get(&id) else {
                    return empty_effects();
                };
                if !notification
                    .published
                    .actions
                    .iter()
                    .any(|declared| declared.key == action)
                {
                    return empty_effects();
                }
                let mut signal = Message::signal(SERVICE_PATH, SERVICE_INTERFACE, "ActionInvoked")
                    .with_body(vec![Value::Uint32(id), Value::Str(action)]);
                signal.destination = Some(notification.sender.clone());
                Effects {
                    messages: vec![signal],
                    events: Vec::new(),
                    rejected: false,
                }
            }
            _ => empty_effects(),
        }
    }

    fn close(&mut self, id: u32, reason: u32) -> Effects {
        let Some(notification) = self.active.remove(&id) else {
            return empty_effects();
        };
        let key = notification.published.key;
        let mut signal = Message::signal(SERVICE_PATH, SERVICE_INTERFACE, "NotificationClosed")
            .with_body(vec![Value::Uint32(id), Value::Uint32(reason)]);
        signal.destination = Some(notification.sender);
        Effects {
            messages: vec![signal],
            events: vec![ServiceWire::Closed { key, reason }],
            rejected: false,
        }
    }

    fn allocate_id(&mut self) -> u32 {
        loop {
            let id = self.next_id.max(1);
            self.next_id = id.checked_add(1).unwrap_or(1);
            if !self.active.contains_key(&id) {
                return id;
            }
        }
    }

    fn next_expiry(&self, now: Instant) -> Option<Duration> {
        self.active
            .values()
            .filter_map(|notification| notification.expires)
            .min()
            .map(|at| at.saturating_duration_since(now))
    }
}

impl Effects {
    fn append(&mut self, mut other: Effects) {
        self.messages.append(&mut other.messages);
        self.events.append(&mut other.events);
        self.rejected |= other.rejected;
    }
}

fn empty_effects() -> Effects {
    Effects {
        messages: Vec::new(),
        events: Vec::new(),
        rejected: false,
    }
}

fn invalid_args(call: &Message) -> Effects {
    Effects::rejected(Message::error_to(
        call,
        "org.freedesktop.DBus.Error.InvalidArgs",
        "the notification request is malformed or exceeds this server's bounds",
    ))
}

struct IncomingNotification {
    replaces_id: u32,
    app_name: String,
    desktop_entry: Option<String>,
    summary: String,
    body: String,
    urgency: u8,
    icon: Option<NotificationIcon>,
    actions: Vec<NotificationAction>,
    expire_timeout: i32,
}

impl IncomingNotification {
    fn parse(call: &Message, pictures: &mut dyn FnMut() -> PictureFiles) -> Result<Self> {
        let [Value::Str(app_name), Value::Uint32(replaces_id), Value::Str(app_icon), Value::Str(summary), Value::Str(body), Value::Array {
            element: action_element,
            items: action_values,
        }, hints @ Value::Array {
            element: hint_element,
            ..
        }, Value::Int32(expire_timeout)] = call.body.as_slice()
        else {
            bail!("wrong notification signature");
        };
        if action_element != "s" || hint_element != "{sv}" {
            bail!("wrong notification container signature");
        }
        let hint_values = hints
            .as_array()
            .context("notification hints are not an array")?;
        if hint_values.len() > MAX_HINTS {
            bail!("too many notification hints");
        }
        let mut hint_keys = std::collections::BTreeSet::new();
        for hint in hint_values {
            let Value::DictEntry(key, _) = hint else {
                bail!("invalid notification hint entry");
            };
            let key = key.as_str().context("notification hint key is not text")?;
            if key.is_empty() || !valid_text(key, MAX_HINT_KEY_CHARS) || !hint_keys.insert(key) {
                bail!("invalid or duplicate notification hint key");
            }
        }
        if *expire_timeout < -1 {
            bail!("invalid notification expiry");
        }
        let app_name = bounded_text(app_name, MAX_APP_NAME_CHARS)?;
        let summary = bounded_text(summary, MAX_SUMMARY_CHARS)?;
        let body = bounded_text(body, MAX_BODY_CHARS)?;
        let actions = parse_actions(action_values)?;
        let urgency = match hints.entry("urgency") {
            Some(Value::Byte(value @ 0..=2)) => *value,
            Some(_) => bail!("invalid urgency"),
            None => 1,
        };
        let desktop_entry = hints
            .entry("desktop-entry")
            .map(|value| match value {
                Value::Str(value) => bounded_text(value, MAX_APP_NAME_CHARS),
                _ => bail!("invalid desktop entry"),
            })
            .transpose()?
            .filter(|value| !value.is_empty());
        let app_icon = bounded_text(app_icon, MAX_ICON_NAME_CHARS)?;
        let icon = notification_icon(hints, &app_icon, pictures)?;
        Ok(Self {
            replaces_id: *replaces_id,
            app_name: if app_name.is_empty() {
                desktop_entry
                    .clone()
                    .unwrap_or_else(|| "Application".to_owned())
            } else {
                app_name
            },
            desktop_entry,
            summary,
            body,
            urgency,
            icon,
            actions,
            expire_timeout: *expire_timeout,
        })
    }

    fn timeout(&self) -> Option<Duration> {
        match self.expire_timeout {
            0 => None,
            timeout if timeout > 0 => Some(
                Duration::from_millis(u64::try_from(timeout).unwrap_or_default()).min(MAX_TIMEOUT),
            ),
            _ if self.urgency == 2 => Some(DEFAULT_CRITICAL_TIMEOUT),
            _ => Some(DEFAULT_TIMEOUT),
        }
    }
}

fn parse_actions(values: &[Value]) -> Result<Vec<NotificationAction>> {
    if !values.len().is_multiple_of(2) || values.len() / 2 > MAX_ACTIONS {
        bail!("invalid action count");
    }
    let mut actions = Vec::new();
    for pair in values.as_chunks::<2>().0 {
        let (Value::Str(key), Value::Str(label)) = (&pair[0], &pair[1]) else {
            bail!("invalid action type");
        };
        let key = bounded_text(key, MAX_ACTION_KEY_CHARS)?;
        let label = bounded_text(label, MAX_ACTION_LABEL_CHARS)?;
        if key.is_empty()
            || label.is_empty()
            || actions
                .iter()
                .any(|declared: &NotificationAction| declared.key == key)
        {
            bail!("invalid action value");
        }
        actions.push(NotificationAction { key, label });
    }
    Ok(actions)
}

fn bounded_text(value: &str, max_chars: usize) -> Result<String> {
    if value.len() > max_chars.saturating_mul(4)
        || value.chars().count() > max_chars
        || value.contains('\0')
    {
        bail!("text exceeds its bound");
    }
    let mut normalized = String::with_capacity(value.len());
    for character in value.chars() {
        if character == '\n' || character == '\r' || character == '\t' {
            normalized.push(' ');
        } else if character.is_control() {
            bail!("text contains a control character");
        } else {
            normalized.push(character);
        }
    }
    Ok(normalized.trim().to_owned())
}

fn valid_text(value: &str, max_chars: usize) -> bool {
    value.len() <= max_chars.saturating_mul(4)
        && value.chars().count() <= max_chars
        && !value.chars().any(char::is_control)
}

fn notification_icon(
    hints: &Value,
    app_icon: &str,
    pictures: &mut dyn FnMut() -> PictureFiles,
) -> Result<Option<NotificationIcon>> {
    for name in ["image-data", "image_data", "icon_data"] {
        if let Some(value) = hints.entry(name) {
            let bitmap = image_data(value).context("invalid notification image data")?;
            return Ok(NotificationIcon::from_bitmap(bitmap));
        }
    }
    let named = match hints.entry("image-path") {
        Some(Value::Str(value)) => bounded_text(value, MAX_ICON_NAME_CHARS)?,
        Some(_) => bail!("invalid notification image path"),
        None => app_icon.to_owned(),
    };
    let name = named.strip_prefix("file://").unwrap_or(&named);
    let bitmap = if Path::new(name).is_absolute() {
        match pictures() {
            PictureFiles::Host => load_host_picture(name),
            PictureFiles::Sandbox(process) => {
                load_picture_in_view(&process.root(), || process.current(), name)
            }
            PictureFiles::Refused => None,
        }
    } else {
        load_host_picture(name)
    };
    Ok(bitmap.and_then(NotificationIcon::from_bitmap))
}

enum PictureFiles {
    /// The caller sees the host as this service does.
    Host,
    /// The caller is the program in this service's SeedDesk-sandboxed launch:
    /// read in its own view.
    Sandbox(SandboxProcess),
    /// Any other sandbox, or a caller that could not be classified: read
    /// nothing.
    Refused,
}

/// On a SeedDesk-sandboxed launch bus, calls arrive via the bus proxy so the recorded first sandbox
/// process defines the filesystem view; otherwise only an unsandboxed sender sharing this service's
/// root and mount namespace reads the host. Every error refuses and never falls back to the host
/// view.
fn picture_files(
    launch: Result<Option<SandboxLaunch>>,
    sender_pid: impl FnOnce() -> Result<u32>,
) -> PictureFiles {
    match launch {
        Ok(Some(launch)) => launch
            .running_process()
            .map_or(PictureFiles::Refused, PictureFiles::Sandbox),
        Ok(None) => match sender_pid() {
            Ok(pid) if sees_the_host(pid) => PictureFiles::Host,
            _ => PictureFiles::Refused,
        },
        Err(_) => PictureFiles::Refused,
    }
}

/// Must stay in sync with portal_documents::classify_caller's namespace check.
fn sees_the_host(pid: u32) -> bool {
    let Some(process) = SandboxProcess::observe(pid) else {
        return false;
    };
    if !matches!(app_sandbox_launch::process_application_id(pid), Ok(None)) {
        return false;
    }
    let same_file = |left: &str, right: &str| match (fs::metadata(left), fs::metadata(right)) {
        (Ok(left), Ok(right)) => (left.dev(), left.ino()) == (right.dev(), right.ino()),
        _ => false,
    };
    same_file(&format!("/proc/{pid}/root"), "/")
        && same_file(&format!("/proc/{pid}/ns/mnt"), "/proc/self/ns/mnt")
        && process.current()
}

/// Must stay in sync with dbus_endpoint::query_sender_pid.
fn query_sender_pid(connection: &mut Connection, sender: &str) -> Result<u32> {
    let serial = connection.send(
        Message::call(
            BUS_SERVICE,
            BUS_PATH,
            BUS_INTERFACE,
            "GetConnectionUnixProcessID",
        )
        .with_body(vec![Value::Str(sender.to_owned())]),
    )?;
    let reply = connection.await_reply(serial)?;
    if reply.kind != MessageKind::MethodReturn || reply.sender.as_deref() != Some(BUS_SERVICE) {
        bail!("the bus supplied no authenticated sender identity");
    }
    match reply.body.as_slice() {
        [Value::Uint32(pid)] if *pid != 0 => Ok(*pid),
        _ => bail!("the bus returned no valid process identity"),
    }
}

/// Uses a dedicated lookup connection so sender-PID queries never stall the serving connection.
fn bus_pictures(bus_socket: &Path, uid: u32) -> impl FnMut(&str) -> PictureFiles + 'static {
    let bus_socket = bus_socket.to_owned();
    let mut lookup: Option<Connection> = None;
    move |sender: &str| {
        picture_files(app_sandbox_launch::current(), || {
            if lookup.as_ref().is_none_or(Connection::is_closed) {
                lookup = Some(Connection::open(&bus_socket, uid)?);
            }
            let connection = lookup
                .as_mut()
                .context("the sender lookup connection is open")?;
            query_sender_pid(connection, sender)
        })
    }
}

fn load_host_picture(name: &str) -> Option<Bitmap> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = icon::find_icon(name, None, SHELL_ICON_EDGE)?;
    // A FIFO or device put in the file's place after it was found opens
    // without waiting and is refused below.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    read_picture(file, metadata.len())
}

/// Opens root before checking still_current to prevent PID-reuse TOCTOU switching the view.
fn load_picture_in_view(
    root: &Path,
    still_current: impl FnOnce() -> bool,
    path: &str,
) -> Option<Bitmap> {
    use std::os::unix::ffi::OsStrExt;
    let relative = path.trim_start_matches('/');
    if relative.is_empty() {
        return None;
    }
    let root = std::ffi::CString::new(root.as_os_str().as_bytes()).ok()?;
    // SAFETY: a valid NUL-terminated path; the result is checked before use.
    let fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    // SAFETY: `open` returned this descriptor, and nothing else owns it.
    let root = unsafe { OwnedFd::from_raw_fd(fd) };
    if !still_current() {
        return None;
    }
    let (file, size) = seeddesk_core::beneath::open_regular_file(
        // descriptor-path: in-process this service resolves beneath the root it opened
        Path::new(&format!("/proc/self/fd/{}", root.as_raw_fd())),
        Path::new(relative),
    )
    .ok()?;
    read_picture(file, size)
}

/// Decodes a picture up to [`MAX_ICON_FILE_BYTES`]; bounds the read itself in addition to `stated`
/// because a file can yield more bytes than stated. Exceeding the bound returns `None`.
fn read_picture(file: impl Read, stated: u64) -> Option<Bitmap> {
    if stated > MAX_ICON_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_ICON_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_ICON_FILE_BYTES {
        return None;
    }
    icon::decode_png(&bytes).ok()
}

fn image_data(value: &Value) -> Option<Bitmap> {
    let [Value::Int32(width), Value::Int32(height), Value::Int32(rowstride), Value::Bool(alpha), Value::Int32(bits), Value::Int32(channels), bytes_value] =
        value.as_struct()?
    else {
        return None;
    };
    let width = u32::try_from(*width).ok()?;
    let height = u32::try_from(*height).ok()?;
    let rowstride = usize::try_from(*rowstride).ok()?;
    let channels = usize::try_from(*channels).ok()?;
    let bytes = bytes_value.as_bytes()?;
    if width == 0
        || height == 0
        || width > MAX_ICON_EDGE
        || height > MAX_ICON_EDGE
        || *bits != 8
        || !matches!((*alpha, channels), (false, 3) | (true, 4))
        || bytes.len() > MAX_ICON_DATA_BYTES
    {
        return None;
    }
    let row_bytes = usize::try_from(width).ok()?.checked_mul(channels)?;
    let total = rowstride.checked_mul(usize::try_from(height).ok()?)?;
    if rowstride < row_bytes || bytes.len() != total {
        return None;
    }
    let mut pixels =
        Vec::with_capacity(usize::try_from(u64::from(width) * u64::from(height)).ok()?);
    for row in bytes.chunks_exact(rowstride) {
        for pixel in row[..row_bytes].chunks_exact(channels) {
            pixels.push([
                pixel[0],
                pixel[1],
                pixel[2],
                if *alpha { pixel[3] } else { 255 },
            ]);
        }
    }
    Some(Bitmap {
        width,
        height,
        pixels,
    })
}

fn valid_instance(instance: &str) -> bool {
    instance.len() == 32 && instance.bytes().all(|byte| byte.is_ascii_hexdigit())
}

struct ShellLink {
    path: PathBuf,
    stream: Option<UnixStream>,
    incoming: Vec<u8>,
    pending: VecDeque<ServiceWire>,
    writing: Option<(ServiceWire, Vec<u8>)>,
    retry_at: Instant,
}

impl ShellLink {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            stream: None,
            incoming: Vec::new(),
            pending: VecDeque::new(),
            writing: None,
            retry_at: seeddesk_core::clock::behaviour(),
        }
    }

    fn publish(&mut self, event: ServiceWire) {
        if self.pending.len() >= MAX_SERVICE_EVENTS {
            self.pending.pop_front();
        }
        self.pending.push_back(event);
    }

    fn ensure_connected(&mut self, server: &Server, now: Instant) {
        if self.stream.is_some() || now < self.retry_at {
            return;
        }
        match UnixStream::connect(&self.path) {
            Ok(stream) if stream.set_nonblocking(true).is_ok() => {
                self.stream = Some(stream);
                self.incoming.clear();
                self.writing = None;
                // Hello's snapshot supersedes queued events; replaying them would re-popup migrated
                // notifications.
                self.pending.clear();
                self.pending.push_front(ServiceWire::Hello {
                    instance: server.instance.clone(),
                    active: server.snapshot(),
                });
            }
            _ => self.retry_at = now + RECONNECT_INTERVAL,
        }
    }

    fn pump(&mut self) -> Result<Vec<HostWire>> {
        if self.stream.is_none() {
            return Ok(Vec::new());
        }
        for _ in 0..MAX_IPC_READS_PER_PUMP {
            let mut bytes = [0u8; 4096];
            let read = self
                .stream
                .as_mut()
                .expect("checked above")
                .read(&mut bytes);
            match read {
                Ok(0) => {
                    self.disconnect();
                    return Ok(Vec::new());
                }
                Ok(read) => {
                    if self.incoming.len().saturating_add(read) > MAX_IPC_MESSAGE_BYTES {
                        self.disconnect();
                        bail!("notification host command exceeded its bound");
                    }
                    self.incoming.extend_from_slice(&bytes[..read]);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    self.disconnect();
                    return Ok(Vec::new());
                }
            }
        }
        let mut commands = Vec::new();
        while commands.len() < MAX_IPC_MESSAGES_PER_PUMP {
            let Some(end) = self.incoming.iter().position(|byte| *byte == b'\n') else {
                break;
            };
            let line = self.incoming.drain(..=end).collect::<Vec<_>>();
            commands.push(serde_json::from_slice(&line[..line.len() - 1])?);
        }
        self.flush();
        Ok(commands)
    }

    fn flush(&mut self) {
        loop {
            if self.stream.is_none() {
                return;
            }
            if self.writing.is_none() {
                let Some(event) = self.pending.pop_front() else {
                    return;
                };
                let Ok(mut bytes) = serde_json::to_vec(&event) else {
                    continue;
                };
                bytes.push(b'\n');
                if bytes.len() > MAX_IPC_MESSAGE_BYTES {
                    continue;
                }
                self.writing = Some((event, bytes));
            }
            let (_, bytes) = self.writing.as_mut().expect("set above");
            let written = self.stream.as_mut().expect("checked above").write(bytes);
            match written {
                Ok(0) => {
                    self.disconnect();
                    return;
                }
                Ok(written) => {
                    bytes.drain(..written);
                    if bytes.is_empty() {
                        self.writing = None;
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    self.disconnect();
                    return;
                }
            }
        }
    }

    fn disconnect(&mut self) {
        self.stream = None;
        self.incoming.clear();
        if let Some((event, _)) = self.writing.take() {
            self.pending.push_front(event);
        }
        self.retry_at = seeddesk_core::clock::behaviour() + RECONNECT_INTERVAL;
    }

    fn fd(&self) -> Option<RawFd> {
        self.stream.as_ref().map(AsRawFd::as_raw_fd)
    }

    fn wants_write(&self) -> bool {
        self.stream.is_some() && (self.writing.is_some() || !self.pending.is_empty())
    }

    fn has_buffered_command(&self) -> bool {
        self.incoming.contains(&b'\n')
    }
}

pub fn serve() -> Result<()> {
    let address = std::env::var("DBUS_STARTER_ADDRESS")
        .context("the notification service was not activated by a message bus")?;
    let bus_socket = appearance::socket_of(&address)?;
    let root = bus_socket
        .parent()
        .and_then(Path::parent)
        .context("the application bus is outside the desktop runtime")?;
    // SAFETY: getuid always succeeds and reads no user content.
    serve_on(
        &bus_socket,
        unsafe { libc::getuid() },
        root.join("accepted-services").join(HOST_LINK),
    )
}

fn serve_on(bus_socket: &Path, uid: u32, host_path: PathBuf) -> Result<()> {
    let mut connection = Connection::open(bus_socket, uid)?;
    let requested = connection.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
            .with_body(vec![Value::Str(SERVICE_NAME.to_owned()), Value::Uint32(0)]),
    )?;
    let reply = connection.await_reply(requested)?;
    if reply.kind == MessageKind::Error
        || reply.body.first().and_then(Value::as_i64) != Some(PRIMARY_OWNER)
    {
        bail!("another service owns the notification name on this application bus");
    }
    let match_call = connection.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(vec![
            Value::Str(
                "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged'"
                    .to_owned(),
            ),
        ]),
    )?;
    let _ = match_call;
    connection.flush()?;

    let mut server = Server::new(instance_token()).with_pictures(bus_pictures(bus_socket, uid));
    let mut shell = ShellLink::new(host_path);
    let mut rejected = 0u64;
    eprintln!("notification_service_ready");
    loop {
        let now = seeddesk_core::clock::behaviour();
        shell.ensure_connected(&server, now);
        let mut effects = match server
            .receive_messages(|| connection.receive(), seeddesk_core::clock::behaviour)
        {
            Ok(effects) => effects,
            Err(_) => {
                eprintln!("notification_bus_ended class=transport");
                return Ok(());
            }
        };
        match shell.pump() {
            Ok(commands) => {
                for command in commands {
                    effects.append(server.command(command));
                }
            }
            Err(_) => eprintln!("notification_host_protocol_failed class=protocol"),
        }
        if effects.rejected {
            rejected = rejected.saturating_add(1);
            if rejected.is_power_of_two() {
                eprintln!("notification_request_rejected class=invalid_args count={rejected}");
            }
        }
        for message in effects.messages {
            connection.send(message)?;
        }
        for event in effects.events {
            shell.publish(event);
        }
        connection.flush()?;
        shell.flush();
        service_wait(
            &connection,
            &shell,
            server
                .next_expiry(seeddesk_core::clock::behaviour())
                .unwrap_or(HOST_IDLE)
                .min(if shell.stream.is_some() {
                    HOST_IDLE
                } else {
                    RECONNECT_INTERVAL
                }),
        );
    }
}

fn sender_disconnected(message: &Message) -> Option<&str> {
    if message.sender.as_deref() != Some(BUS_SERVICE)
        || !message.is(BUS_INTERFACE, "NameOwnerChanged")
    {
        return None;
    }
    let [Value::Str(name), Value::Str(old), Value::Str(new)] = message.body.as_slice() else {
        return None;
    };
    (name.starts_with(':') && old == name && new.is_empty()).then_some(name)
}

fn service_wait(connection: &Connection, shell: &ShellLink, timeout: Duration) {
    if connection.has_buffered_message() || shell.has_buffered_command() {
        return;
    }
    let mut fds = vec![libc::pollfd {
        fd: connection.fd(),
        events: libc::POLLIN
            | if connection.wants_write() {
                libc::POLLOUT
            } else {
                0
            },
        revents: 0,
    }];
    if let Some(fd) = shell.fd() {
        fds.push(libc::pollfd {
            fd,
            events: libc::POLLIN
                | if shell.wants_write() {
                    libc::POLLOUT
                } else {
                    0
                },
            revents: 0,
        });
    }
    // SAFETY: all descriptors are retained by their owning objects throughout.
    unsafe {
        libc::poll(
            fds.as_mut_ptr(),
            fds.len() as libc::nfds_t,
            i32::try_from(timeout.as_millis())
                .unwrap_or(i32::MAX)
                .max(1),
        )
    };
}

fn instance_token() -> String {
    let mut bytes = [0u8; 16];
    if fs::File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut bytes))
        .is_err()
    {
        let time = seeddesk_core::clock::wall()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        bytes.copy_from_slice(&time.to_le_bytes());
        for (index, byte) in std::process::id().to_le_bytes().iter().enumerate() {
            bytes[index] ^= *byte;
        }
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

const INTROSPECTION: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.Notifications">
    <method name="GetCapabilities"><arg direction="out" type="as" name="capabilities"/></method>
    <method name="Notify">
      <arg direction="in" type="s" name="app_name"/><arg direction="in" type="u" name="replaces_id"/>
      <arg direction="in" type="s" name="app_icon"/><arg direction="in" type="s" name="summary"/>
      <arg direction="in" type="s" name="body"/><arg direction="in" type="as" name="actions"/>
      <arg direction="in" type="a{sv}" name="hints"/><arg direction="in" type="i" name="expire_timeout"/>
      <arg direction="out" type="u" name="id"/>
    </method>
    <method name="CloseNotification"><arg direction="in" type="u" name="id"/></method>
    <method name="GetServerInformation">
      <arg direction="out" type="s" name="name"/><arg direction="out" type="s" name="vendor"/>
      <arg direction="out" type="s" name="version"/><arg direction="out" type="s" name="spec_version"/>
    </method>
    <signal name="NotificationClosed"><arg type="u" name="id"/><arg type="u" name="reason"/></signal>
    <signal name="ActionInvoked"><arg type="u" name="id"/><arg type="s" name="action_key"/></signal>
  </interface>
</node>
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process::{Child, Command, Stdio},
        thread,
    };

    fn call(sender: &str, body: Vec<Value>) -> Message {
        let mut call =
            Message::call(SERVICE_NAME, SERVICE_PATH, SERVICE_INTERFACE, "Notify").with_body(body);
        call.serial = 7;
        call.sender = Some(sender.to_owned());
        call
    }

    fn notify_body(replaces: u32, timeout: i32) -> Vec<Value> {
        vec![
            Value::Str("Example".to_owned()),
            Value::Uint32(replaces),
            Value::Str(String::new()),
            Value::Str("Summary".to_owned()),
            Value::Str("Body".to_owned()),
            Value::Array {
                element: "s".to_owned(),
                items: vec![
                    Value::Str("default".to_owned()),
                    Value::Str("Open".to_owned()),
                ],
            },
            Value::Array {
                element: "{sv}".to_owned(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("urgency".to_owned())),
                    Box::new(Value::Variant(Box::new(Value::Byte(1)))),
                )],
            },
            Value::Int32(timeout),
        ]
    }

    #[test]
    fn notify_replaces_only_the_callers_own_identifier() {
        let mut server = Server::new("0123456789abcdef0123456789abcdef".to_owned());
        let now = seeddesk_core::clock::behaviour();
        let first = server.handle_call(&call(":1.4", notify_body(0, 0)), now);
        assert_eq!(first.messages[0].body, [Value::Uint32(1)]);
        let replaced = server.handle_call(&call(":1.4", notify_body(1, 0)), now);
        assert_eq!(replaced.messages[0].body, [Value::Uint32(1)]);
        assert_eq!(server.active.len(), 1);
        let other = server.handle_call(&call(":1.5", notify_body(1, 0)), now);
        assert_eq!(other.messages[0].body, [Value::Uint32(2)]);
        assert_eq!(server.active.len(), 2);
    }

    #[test]
    fn received_calls_sample_time_after_receipt_for_expiry_and_new_notifications() {
        let mut server = Server::new("0123456789abcdef0123456789abcdef".to_owned());
        let at = seeddesk_core::clock::behaviour();
        let clock = std::cell::Cell::new(at);
        server.handle_call(&call(":1.4", notify_body(0, 5_000)), at);

        let before = at + Duration::from_millis(4_999);
        clock.set(before);
        let effects = server
            .receive_messages(|| Ok(Vec::new()), || clock.get())
            .unwrap();
        assert!(effects.messages.is_empty());
        assert_eq!(server.active.len(), 1);

        let mut information = Message::call(
            SERVICE_NAME,
            SERVICE_PATH,
            SERVICE_INTERFACE,
            "GetServerInformation",
        );
        information.serial = 17;
        information.sender = Some(":1.4".to_owned());
        let effects = server
            .receive_messages(
                || {
                    clock.set(at + Duration::from_millis(5_000));
                    Ok(vec![information])
                },
                || clock.get(),
            )
            .unwrap();
        assert_eq!(effects.messages.len(), 2, "expiry must precede the reply");
        assert!(effects.messages[0].is(SERVICE_INTERFACE, "NotificationClosed"));
        assert_eq!(
            effects.messages[0].body,
            [Value::Uint32(1), Value::Uint32(1)]
        );
        assert_eq!(effects.messages[1].reply_serial, Some(17));
        assert!(server.active.is_empty());

        let received = at + Duration::from_millis(10_000);
        server
            .receive_messages(
                || {
                    clock.set(received);
                    Ok(vec![call(":1.4", notify_body(0, 10))])
                },
                || clock.get(),
            )
            .unwrap();
        assert_eq!(
            server.next_expiry(received),
            Some(Duration::from_millis(10))
        );
        assert!(server
            .expire(received + Duration::from_millis(9))
            .messages
            .is_empty());
        assert_eq!(
            server
                .expire(received + Duration::from_millis(10))
                .messages
                .len(),
            1
        );
    }

    #[test]
    fn timeout_close_and_action_have_standard_lifecycle_reasons() {
        let mut server = Server::new("0123456789abcdef0123456789abcdef".to_owned());
        let now = seeddesk_core::clock::behaviour();
        server.handle_call(&call(":1.4", notify_body(0, 10)), now);
        let action = server.command(HostWire::Invoke {
            id: 1,
            action: "default".to_owned(),
        });
        assert!(action.messages[0].is(SERVICE_INTERFACE, "ActionInvoked"));
        assert_eq!(action.messages[0].destination.as_deref(), Some(":1.4"));
        let expired = server.expire(now + Duration::from_millis(11));
        assert!(expired.messages[0].is(SERVICE_INTERFACE, "NotificationClosed"));
        assert_eq!(
            expired.messages[0].body,
            [Value::Uint32(1), Value::Uint32(1)]
        );
        assert!(server.active.is_empty());

        server.handle_call(&call(":1.4", notify_body(0, 0)), now);
        let dismissed = server.command(HostWire::Close { id: 2, reason: 2 });
        assert_eq!(
            dismissed.messages[0].body,
            [Value::Uint32(2), Value::Uint32(2)]
        );

        server.handle_call(&call(":1.4", notify_body(0, 0)), now);
        let mut close = Message::call(
            SERVICE_NAME,
            SERVICE_PATH,
            SERVICE_INTERFACE,
            "CloseNotification",
        )
        .with_body(vec![Value::Uint32(3)]);
        close.serial = 9;
        close.sender = Some(":1.4".to_owned());
        let closed = server.handle_call(&close, now);
        assert_eq!(
            closed.messages[1].body,
            [Value::Uint32(3), Value::Uint32(3)]
        );
    }

    #[test]
    fn malformed_and_oversized_calls_are_refused_without_state() {
        let mut server = Server::new("0123456789abcdef0123456789abcdef".to_owned());
        let mut wrong = notify_body(0, -1);
        wrong[3] = Value::Str("x".repeat(MAX_SUMMARY_CHARS + 1));
        let rejected = server.handle_call(&call(":1.4", wrong), seeddesk_core::clock::behaviour());
        assert_eq!(rejected.messages[0].kind, MessageKind::Error);
        assert_eq!(
            rejected.messages[0].error_name.as_deref(),
            Some("org.freedesktop.DBus.Error.InvalidArgs")
        );
        assert!(server.active.is_empty());

        let rejected = server.handle_call(
            &call(":1.4", vec![Value::Str("short".into())]),
            seeddesk_core::clock::behaviour(),
        );
        assert_eq!(rejected.messages[0].kind, MessageKind::Error);
        assert!(server.active.is_empty());

        let mut malformed_image = notify_body(0, -1);
        malformed_image[6] = Value::Array {
            element: "{sv}".to_owned(),
            items: vec![Value::DictEntry(
                Box::new(Value::Str("image-data".to_owned())),
                Box::new(Value::Variant(Box::new(Value::Str(
                    "not image data".to_owned(),
                )))),
            )],
        };
        let rejected = server.handle_call(
            &call(":1.4", malformed_image),
            seeddesk_core::clock::behaviour(),
        );
        assert_eq!(rejected.messages[0].kind, MessageKind::Error);
        assert!(server.active.is_empty());
    }

    #[test]
    fn active_notifications_are_bounded_and_oldest_is_closed() {
        let mut server = Server::new("0123456789abcdef0123456789abcdef".to_owned());
        let now = seeddesk_core::clock::behaviour();
        for _ in 0..=MAX_ACTIVE_PER_BUS {
            server.handle_call(&call(":1.4", notify_body(0, 0)), now);
        }
        assert_eq!(server.active.len(), MAX_ACTIVE_PER_BUS);
        assert!(!server.active.contains_key(&1));
    }

    #[test]
    fn image_data_is_bounded_and_converted_to_rgba() {
        let data = Value::Struct(vec![
            Value::Int32(2),
            Value::Int32(1),
            Value::Int32(6),
            Value::Bool(false),
            Value::Int32(8),
            Value::Int32(3),
            Value::Array {
                element: "y".to_owned(),
                items: [1, 2, 3, 4, 5, 6].into_iter().map(Value::Byte).collect(),
            },
        ]);
        assert_eq!(
            image_data(&data).unwrap().pixels,
            [[1, 2, 3, 255], [4, 5, 6, 255]]
        );
    }

    fn picture_png() -> Vec<u8> {
        seeddesk_core::png::encode_rgba(2, 2, &[255, 0, 0, 255].repeat(4))
            .expect("encode a small picture")
    }

    fn hint(key: &str, value: Value) -> Value {
        Value::DictEntry(
            Box::new(Value::Str(key.to_owned())),
            Box::new(Value::Variant(Box::new(value))),
        )
    }

    fn picture_body(app_icon: &str, hints: Vec<Value>) -> Vec<Value> {
        let mut body = notify_body(0, 0);
        body[2] = Value::Str(app_icon.to_owned());
        body[6] = Value::Array {
            element: "{sv}".to_owned(),
            items: hints,
        };
        body
    }

    fn small_image_data() -> Value {
        Value::Struct(vec![
            Value::Int32(2),
            Value::Int32(1),
            Value::Int32(6),
            Value::Bool(false),
            Value::Int32(8),
            Value::Int32(3),
            Value::Array {
                element: "y".to_owned(),
                items: [1, 2, 3, 4, 5, 6].into_iter().map(Value::Byte).collect(),
            },
        ])
    }

    fn parsed_icon(
        app_icon: &str,
        hints: Vec<Value>,
        mut pictures: impl FnMut() -> PictureFiles,
    ) -> Option<NotificationIcon> {
        IncomingNotification::parse(&call(":1.4", picture_body(app_icon, hints)), &mut pictures)
            .expect("a well-formed notification")
            .icon
    }

    #[test]
    fn a_picture_path_is_read_only_inside_the_senders_own_view() {
        let directory = tempfile::tempdir().expect("a temporary folder");
        let root = directory.path().join("root");
        fs::create_dir_all(root.join("home/u")).unwrap();
        seeddesk_atomic_file::write(root.join("home/u/pic.png"), picture_png()).unwrap();
        seeddesk_atomic_file::write(root.join("home/pic.png"), picture_png()).unwrap();
        let outside = directory.path().join("outside.png");
        seeddesk_atomic_file::write(&outside, picture_png()).unwrap();
        symlink(&outside, root.join("home/u/link.png")).unwrap();
        let fifo = std::ffi::CString::new(
            root.join("home/u/fifo.png")
                .into_os_string()
                .into_encoded_bytes(),
        )
        .unwrap();
        // SAFETY: a valid NUL-terminated path in this test's own folder.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let oversized = usize::try_from(MAX_ICON_FILE_BYTES + 1).unwrap();
        seeddesk_atomic_file::write(root.join("home/u/big.png"), vec![0u8; oversized]).unwrap();

        assert!(load_picture_in_view(&root, || true, "/home/u/pic.png").is_some());
        assert!(
            load_picture_in_view(&root, || false, "/home/u/pic.png").is_none(),
            "a view whose process ended reads nothing"
        );
        for refused in [
            "/home/u/link.png",
            "/home/u/../pic.png",
            "/home/u/fifo.png",
            "/home/u/big.png",
            "/",
        ] {
            assert!(
                load_picture_in_view(&root, || true, refused).is_none(),
                "{refused} gives no picture"
            );
        }
    }

    #[test]
    fn a_refused_sender_gets_no_picture_by_path_but_keeps_image_data() {
        let directory = tempfile::tempdir().expect("a temporary folder");
        let picture = directory.path().join("picture.png");
        seeddesk_atomic_file::write(&picture, picture_png()).unwrap();
        let path = picture.display().to_string();

        assert!(parsed_icon(&path, Vec::new(), || PictureFiles::Refused).is_none());
        assert!(parsed_icon(
            "",
            vec![hint("image-path", Value::Str(format!("file://{path}")))],
            || PictureFiles::Refused
        )
        .is_none());
        assert!(
            parsed_icon(&path, vec![hint("image-data", small_image_data())], || {
                PictureFiles::Refused
            })
            .is_some()
        );
    }

    #[test]
    fn a_sender_that_sees_the_host_gets_its_picture_by_path() {
        let directory = tempfile::tempdir().expect("a temporary folder");
        let picture = directory.path().join("picture.png");
        seeddesk_atomic_file::write(&picture, picture_png()).unwrap();
        let path = picture.display().to_string();

        assert!(parsed_icon(&path, Vec::new(), || PictureFiles::Host).is_some());
        assert!(parsed_icon(
            "",
            vec![hint("image-path", Value::Str(format!("file://{path}")))],
            || PictureFiles::Host
        )
        .is_some());
    }

    #[test]
    fn a_picture_read_stops_at_its_bound() {
        assert!(read_picture(io::repeat(0), 0).is_none());
        assert!(read_picture(io::empty(), MAX_ICON_FILE_BYTES + 1).is_none());
        assert!(read_picture(&picture_png()[..], 0).is_some());
    }

    #[test]
    fn only_a_picture_named_by_path_asks_where_to_read() {
        let asked = std::cell::Cell::new(0);
        let count = || {
            asked.set(asked.get() + 1);
            PictureFiles::Refused
        };
        parsed_icon("dialog-information", Vec::new(), count);
        assert_eq!(asked.get(), 0);
        parsed_icon(
            "/usr/share/pixmaps/absent.png",
            vec![hint("image-data", small_image_data())],
            count,
        );
        assert_eq!(asked.get(), 0);
        parsed_icon("/usr/share/pixmaps/absent.png", Vec::new(), count);
        assert_eq!(asked.get(), 1);
    }

    #[test]
    fn picture_files_reads_in_the_launch_sandbox_and_refuses_on_any_doubt() {
        let launch = |process| SandboxLaunch {
            directory: PathBuf::from("/run/seeddesk/launches/test"),
            application_id: "org.example.App".to_owned(),
            process,
        };
        let never = || -> Result<u32> { panic!("a launch's bus needs no sender lookup") };
        let own = SandboxProcess::observe(std::process::id()).expect("this test process");

        assert!(matches!(
            picture_files(Ok(Some(launch(Some(own)))), never),
            PictureFiles::Sandbox(process) if process == own
        ));
        assert!(matches!(
            picture_files(Ok(Some(launch(None))), never),
            PictureFiles::Refused
        ));
        assert!(matches!(
            picture_files(Ok(None), || Ok(std::process::id())),
            PictureFiles::Host
        ));
        assert!(matches!(
            picture_files(Ok(None), || bail!("the sender has gone")),
            PictureFiles::Refused
        ));
        assert!(matches!(
            picture_files(Err(anyhow::anyhow!("unreadable launch")), never),
            PictureFiles::Refused
        ));
    }

    #[test]
    fn capabilities_and_server_information_state_only_what_is_supported() {
        let mut server = Server::new("0123456789abcdef0123456789abcdef".to_owned());
        let mut capabilities = Message::call(
            SERVICE_NAME,
            SERVICE_PATH,
            SERVICE_INTERFACE,
            "GetCapabilities",
        );
        capabilities.serial = 3;
        capabilities.sender = Some(":1.8".to_owned());
        let answer = server.handle_call(&capabilities, seeddesk_core::clock::behaviour());
        assert_eq!(
            answer.messages[0].body,
            [Value::strings(
                ["actions", "body", "icon-static"]
                    .into_iter()
                    .map(str::to_owned)
            )]
        );

        let mut information = Message::call(
            SERVICE_NAME,
            SERVICE_PATH,
            SERVICE_INTERFACE,
            "GetServerInformation",
        );
        information.serial = 4;
        information.sender = Some(":1.8".to_owned());
        let answer = server.handle_call(&information, seeddesk_core::clock::behaviour());
        assert_eq!(
            answer.messages[0].body[0],
            Value::Str("SeedDesk".to_owned())
        );
        assert_eq!(answer.messages[0].body[3], Value::Str("1.2".to_owned()));
    }

    #[test]
    fn a_sender_disconnect_does_not_retract_a_short_lived_clients_notification() {
        let mut server = Server::new("0123456789abcdef0123456789abcdef".to_owned());
        let now = seeddesk_core::clock::behaviour();
        server.handle_call(&call(":1.4", notify_body(0, 0)), now);
        server.handle_call(&call(":1.5", notify_body(0, 0)), now);
        let gone = server.sender_gone(":1.4");
        assert_eq!(server.active.keys().copied().collect::<Vec<_>>(), [1, 2]);
        assert!(gone.events.is_empty());
        assert!(gone.messages.is_empty());
    }

    #[test]
    fn the_host_queue_coalesces_a_noisy_replacement_without_losing_other_apps() {
        let shared = Mutex::new(Shared::default());
        let first = Server::new("0123456789abcdef0123456789abcdef".to_owned());
        let second = Server::new("fedcba9876543210fedcba9876543210".to_owned());
        let notification = |server: &Server, id, summary: &str| PublishedNotification {
            key: NotificationKey {
                instance: server.instance.clone(),
                id,
            },
            app_name: "Application".to_owned(),
            desktop_entry: None,
            summary: summary.to_owned(),
            body: String::new(),
            urgency: 1,
            icon: None,
            actions: Vec::new(),
        };
        for revision in 0..200 {
            push_event(
                &shared,
                NotificationEvent::Notify {
                    notification: notification(&first, 1, &revision.to_string()),
                    fresh: true,
                },
            );
        }
        push_event(
            &shared,
            NotificationEvent::Notify {
                notification: notification(&second, 1, "other"),
                fresh: true,
            },
        );
        let events = with_shared(&shared, |state| state.events.clone());
        assert_eq!(events.len(), 2);
        assert!(events.iter().any(|event| matches!(
            event,
            NotificationEvent::Notify { notification, .. }
                if notification.key.instance == second.instance
        )));
    }

    #[test]
    fn overflow_reconciliation_is_bounded_and_admits_a_deferred_incarnation_after_drain() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
        let shared = Mutex::new(Shared::default());
        for index in 0..MAX_HOST_PEERS {
            let instance = format!("{index:032x}");
            let (stream, _other) = UnixStream::pair().unwrap();
            let mut peer = HostPeer::new(stream).unwrap();
            peer.source = Some(None);
            let active = (1..=32)
                .map(|id| PublishedNotification {
                    key: NotificationKey {
                        instance: instance.clone(),
                        id,
                    },
                    app_name: "fixture".into(),
                    desktop_entry: None,
                    summary: "fixture".into(),
                    body: String::new(),
                    urgency: 1,
                    icon: None,
                    actions: vec![],
                })
                .collect();
            assert!(adopt_wire(
                &mut peer,
                ServiceWire::Hello {
                    instance: instance.clone(),
                    active
                },
                &shared
            ));
            // Force global pressure with distinct, closed IDs. There are no
            // live notifications to inflate the bounded active mirror.
            for id in 1..=4 {
                assert!(adopt_wire(
                    &mut peer,
                    ServiceWire::Closed {
                        key: NotificationKey {
                            instance: instance.clone(),
                            id
                        },
                        reason: 3
                    },
                    &shared
                ));
            }
            clock.advance(Duration::from_millis(1));
        }
        for index in 0..MAX_HOST_PEERS {
            assert!(push_event(
                &shared,
                NotificationEvent::InstanceGone {
                    instance: format!("{index:032x}")
                }
            ));
        }
        // The gone events themselves are evicted too. Tombstones remain
        // authoritative, and the host advertises work outside its queue.
        with_shared(&shared, |state| {
            assert!(pending_events(state));
            assert_eq!(state.instances.len(), MAX_HOST_PEERS);
            assert!(state.instances.values().any(|mirror| mirror.reconcile));
        });
        let (stream, _other) = UnixStream::pair().unwrap();
        let mut peer = HostPeer::new(stream).unwrap();
        peer.source = Some(None);
        let next = format!("{:032x}", MAX_HOST_PEERS);
        assert!(!adopt_wire(
            &mut peer,
            ServiceWire::Hello {
                instance: next.clone(),
                active: vec![]
            },
            &shared
        ));
        assert!(peer.instance.is_none());
        let mut deactivated = BTreeSet::new();
        while with_shared(&shared, |state| pending_events(state)) {
            let batch = with_shared(&shared, |state| drain_events(state, 17));
            assert!(batch.len() <= 17);
            for event in batch {
                match event {
                    NotificationEvent::InstanceGone { instance } => {
                        deactivated.insert(instance);
                    }
                    NotificationEvent::ActiveKeys { instance, ids } => {
                        assert!(ids.is_empty());
                        deactivated.insert(instance);
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(
            deactivated,
            (0..MAX_HOST_PEERS)
                .map(|index| format!("{index:032x}"))
                .collect()
        );
        assert!(adopt_wire(
            &mut peer,
            ServiceWire::Hello {
                instance: next,
                active: vec![]
            },
            &shared
        ));
        assert_eq!(with_shared(&shared, |state| state.instances.len()), 1);
    }

    #[test]
    fn a_reconnect_snapshot_retires_the_old_view_before_restating_every_active_id() {
        let shared = Mutex::new(Shared::default());
        let (stream, _other) = UnixStream::pair().unwrap();
        let mut peer = HostPeer::new(stream).unwrap();
        peer.source = Some(None);
        let instance = "0123456789abcdef0123456789abcdef".to_owned();
        let active = (1..=MAX_ACTIVE_PER_BUS as u32)
            .map(|id| PublishedNotification {
                key: NotificationKey {
                    instance: instance.clone(),
                    id,
                },
                app_name: "Application".to_owned(),
                desktop_entry: None,
                summary: id.to_string(),
                body: String::new(),
                urgency: 1,
                icon: None,
                actions: Vec::new(),
            })
            .collect();
        assert!(adopt_wire(
            &mut peer,
            ServiceWire::Hello {
                instance: instance.clone(),
                active,
            },
            &shared,
        ));
        let events = with_shared(&shared, |state| state.events.clone());
        assert_eq!(events.len(), MAX_ACTIVE_PER_BUS + 1);
        assert!(matches!(
            events.front(),
            Some(NotificationEvent::InstanceGone { instance: seen }) if seen == &instance
        ));
        assert!(events
            .iter()
            .skip(1)
            .all(|event| matches!(event, NotificationEvent::Notify { fresh: false, .. })));
    }

    #[test]
    fn a_reconnect_snapshot_supersedes_partially_delivered_transitions() {
        let directory = tempfile::tempdir().unwrap();
        // Keep this ordinary notification IPC connection outside the compact
        // Unix-address window delegated by an enclosing X11 socket guard.
        let socket = directory.path().join("seeddesk-notification-host-test");
        let _listener = UnixListener::bind(&socket).unwrap();
        let mut server = Server::new("0123456789abcdef0123456789abcdef".to_owned());
        let event = server
            .handle_call(
                &call(":1.4", notify_body(0, 0)),
                seeddesk_core::clock::behaviour(),
            )
            .events
            .pop()
            .unwrap();
        let mut shell = ShellLink::new(socket);
        shell.publish(event);

        shell.ensure_connected(&server, seeddesk_core::clock::behaviour());

        assert_eq!(shell.pending.len(), 1);
        assert!(matches!(
            shell.pending.front(),
            Some(ServiceWire::Hello { active, .. }) if active.len() == 1
        ));
    }

    fn source_peer(source: Option<Option<&str>>) -> (HostPeer, UnixStream) {
        let (stream, other) = UnixStream::pair().unwrap();
        let mut peer = HostPeer::new(stream).unwrap();
        peer.owner = Some(ProcessReference {
            pid: 500,
            start_ticks: 100,
        });
        peer.source = source.map(|source| source.map(str::to_owned));
        (peer, other)
    }

    fn source_notification(instance: &str, id: u32) -> PublishedNotification {
        PublishedNotification {
            key: NotificationKey {
                instance: instance.into(),
                id,
            },
            app_name: "catalog:forged-name".into(),
            desktop_entry: Some("desktop:forged-entry".into()),
            summary: "fixture".into(),
            body: String::new(),
            urgency: 1,
            icon: None,
            actions: vec![],
        }
    }

    fn source_hello(instance: &str) -> ServiceWire {
        ServiceWire::Hello {
            instance: instance.into(),
            active: vec![source_notification(instance, 1)],
        }
    }

    #[test]
    fn source_answers_require_explicit_null_or_a_bounded_classified_key() {
        assert_eq!(
            parse_source_answer(br#"{"version":1,"source":null}"#),
            SourceLookup::Resolved(None)
        );
        for source in ["catalog:calendar", "desktop:org.example.App.desktop"] {
            let bytes =
                serde_json::to_vec(&serde_json::json!({ "version": 1, "source": source })).unwrap();
            assert_eq!(
                parse_source_answer(&bytes),
                SourceLookup::Resolved(Some(source.into()))
            );
        }
        for source in [
            "catalog:",
            "desktop:",
            "app:calendar",
            "calendar",
            "catalog:a\n",
            "desktop:a\u{7f}",
        ] {
            let bytes =
                serde_json::to_vec(&serde_json::json!({ "version": 1, "source": source })).unwrap();
            assert_eq!(parse_source_answer(&bytes), SourceLookup::Unavailable);
        }
        for bytes in [
            br#"{"version":1}"#.as_slice(),
            br#"{"source":null}"#,
            br#"{"version":2,"source":null}"#,
            br#"{"version":1,"source":false}"#,
            br#"{"version":1,"source":null,"app_name":"calendar"}"#,
            br#"{"version":1,"source":null,"source":"catalog:calendar"}"#,
            b"unavailable",
        ] {
            assert_eq!(parse_source_answer(bytes), SourceLookup::Unavailable);
        }
        let exact = format!(
            "catalog:{}",
            "x".repeat(MAX_SOURCE_BYTES - "catalog:".len())
        );
        assert_eq!(
            parse_source_answer(
                &serde_json::to_vec(&serde_json::json!({"version":1,"source":exact})).unwrap()
            ),
            SourceLookup::Resolved(Some(exact))
        );
        let unicode = format!("catalog:{}", "é".repeat(125));
        assert_eq!(
            parse_source_answer(
                &serde_json::to_vec(&serde_json::json!({"version":1,"source":unicode})).unwrap()
            ),
            SourceLookup::Unavailable
        );
    }

    #[test]
    fn attributed_drain_snapshots_sources_before_retirement_and_reconciliation() {
        let mut state = Shared::default();
        let instance = "0123456789abcdef0123456789abcdef";
        state.instances.insert(
            instance.into(),
            ActiveInstance {
                source: Some("catalog:trusted".into()),
                retired: true,
                reconcile: true,
                ..ActiveInstance::default()
            },
        );
        queue_event(
            &mut state,
            NotificationEvent::InstanceGone {
                instance: instance.into(),
            },
        );
        assert!(drain_events_with_sources(&mut state, 0).is_empty());
        let events = drain_events_with_sources(&mut state, 2);
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0].0,
            NotificationEvent::InstanceGone { .. }
        ));
        assert!(
            matches!(&events[1].0, NotificationEvent::ActiveKeys { ids, .. } if ids.is_empty())
        );
        assert!(events
            .iter()
            .all(|(_, source)| source.as_deref() == Some("catalog:trusted")));
        assert!(state.instances.is_empty());
    }

    #[test]
    fn failed_attribution_retains_content_and_recovery_never_replays_held_popups() {
        let shared = Mutex::new(Shared::default());
        let instance = "0123456789abcdef0123456789abcdef";
        let (mut peer, _other) = source_peer(None);
        assert!(peer.receive_wire(source_hello(instance), &shared));
        assert!(peer.receive_wire(
            ServiceWire::Notify {
                notification: source_notification(instance, 2)
            },
            &shared
        ));
        peer.finish_lookup(SourceLookup::Unavailable);
        assert!(peer.source.is_none());
        assert!(!peer.lookup_due(peer.retry_at - Duration::from_nanos(1)));
        assert!(peer.lookup_due(peer.retry_at));
        assert!(peer.deliver_pending(&shared));
        assert!(!with_shared(&shared, |state| pending_events(state)));
        peer.finish_lookup(SourceLookup::Resolved(Some("catalog:trusted".into())));
        assert!(peer.deliver_pending(&shared));
        // Bytes already in the socket or a partial frame can also be old.
        peer.incoming.push(b'{');
        peer.read_caught_up = true;
        peer.finish_read_batch();
        assert!(peer.held_through_failure);
        assert!(peer.receive_wire(
            ServiceWire::Notify {
                notification: source_notification(instance, 3)
            },
            &shared
        ));
        let held = with_shared(&shared, |state| drain_events_with_sources(state, 16));
        assert!(held
            .iter()
            .all(|(_, source)| source.as_deref() == Some("catalog:trusted")));
        assert!(held
            .iter()
            .filter_map(|(event, _)| match event {
                NotificationEvent::Notify { fresh, .. } => Some(*fresh),
                _ => None,
            })
            .all(|fresh| !fresh));
        peer.incoming.clear();
        peer.finish_read_batch();
        assert!(!peer.held_through_failure);
        assert!(peer.receive_wire(
            ServiceWire::Notify {
                notification: source_notification(instance, 4)
            },
            &shared
        ));
        assert!(matches!(
            &with_shared(&shared, |state| drain_events(state, 16))[0],
            NotificationEvent::Notify { fresh: true, .. }
        ));
    }

    #[test]
    fn unresolved_input_is_bounded_and_expired_content_is_withdrawn_before_delivery() {
        let instance = "0123456789abcdef0123456789abcdef";
        let shared = Mutex::new(Shared::default());
        let (mut peer, _other) = source_peer(None);
        assert!(!peer.retain_until_resolved(ServiceWire::Closed {
            key: source_notification(instance, 1).key,
            reason: 1
        }));
        assert!(peer.receive_wire(source_hello(instance), &shared));
        assert!(!peer.retain_until_resolved(source_hello(instance)));
        assert!(peer.receive_wire(
            ServiceWire::Notify {
                notification: source_notification(instance, 2)
            },
            &shared
        ));
        assert!(peer.receive_wire(
            ServiceWire::Closed {
                key: source_notification(instance, 2).key,
                reason: 1
            },
            &shared
        ));
        peer.finish_lookup(SourceLookup::Resolved(None));
        assert!(peer.deliver_pending(&shared));
        let events = with_shared(&shared, |state| drain_events_with_sources(state, 16));
        assert!(events.iter().all(|(_, source)| source.is_none()));
        assert!(!events.iter().any(|(event, _)| matches!(event, NotificationEvent::Notify { notification, .. } if notification.key.id == 2)));

        let (mut bounded, _other) = source_peer(None);
        assert!(bounded.retain_until_resolved(source_hello(instance)));
        let mut huge = source_notification(instance, 2);
        huge.body = "x".repeat(MAX_PENDING_SOURCE_BYTES);
        assert!(!bounded.retain_until_resolved(ServiceWire::Notify { notification: huge }));
        for id in 2..=MAX_PENDING_SOURCE_EVENTS as u32 {
            assert!(bounded.retain_until_resolved(ServiceWire::Notify {
                notification: source_notification(instance, id)
            }));
        }
        assert!(!bounded.retain_until_resolved(ServiceWire::Notify {
            notification: source_notification(instance, 99)
        }));
        assert_eq!(bounded.pending.len(), MAX_PENDING_SOURCE_EVENTS);
        assert!(bounded.pending_bytes <= MAX_PENDING_SOURCE_BYTES);
    }

    #[test]
    fn instance_collision_and_reconnect_cannot_change_source_or_kernel_owner() {
        let shared = Mutex::new(Shared::default());
        let instance = "0123456789abcdef0123456789abcdef";
        let (mut original, _other) = source_peer(Some(Some("catalog:trusted")));
        assert!(adopt_wire(&mut original, source_hello(instance), &shared));
        let (mut duplicate, _other) = source_peer(Some(Some("catalog:trusted")));
        assert!(!adopt_wire(&mut duplicate, source_hello(instance), &shared));
        assert!(duplicate.instance.is_none());
        disconnect_peer(&original, &shared);
        with_shared(&shared, |state| {
            drain_events_with_sources(state, 16);
        });
        assert_eq!(with_shared(&shared, |state| state.instances.len()), 1);
        let (mut changed_source, _other) = source_peer(Some(None));
        assert!(!adopt_wire(
            &mut changed_source,
            source_hello(instance),
            &shared
        ));
        let (mut changed_owner, _other) = source_peer(Some(Some("catalog:trusted")));
        changed_owner.owner.as_mut().unwrap().start_ticks += 1;
        assert!(!adopt_wire(
            &mut changed_owner,
            source_hello(instance),
            &shared
        ));
        let (mut reconnect, _other) = source_peer(Some(Some("catalog:trusted")));
        assert!(adopt_wire(&mut reconnect, source_hello(instance), &shared));
        let events = with_shared(&shared, |state| drain_events_with_sources(state, 16));
        assert!(events
            .iter()
            .all(|(_, source)| source.as_deref() == Some("catalog:trusted")));
        assert!(events
            .iter()
            .any(|(event, _)| matches!(event, NotificationEvent::Notify { fresh: false, .. })));
        assert!(!adopt_wire(&mut reconnect, source_hello(instance), &shared));
    }

    #[test]
    fn stale_lookup_and_binding_cleanup_do_not_touch_replacements() {
        let shared = Mutex::new(Shared::default());
        let instance = "0123456789abcdef0123456789abcdef";
        let (mut departed, _other) = source_peer(None);
        departed.lookup_inflight = true;
        let old_nonce = departed.nonce;
        disconnect_peer(&departed, &shared);
        let (mut replacement, _other) = source_peer(None);
        replacement.lookup_inflight = true;
        let mut peers = vec![replacement];
        complete_source_lookup(
            &mut peers,
            old_nonce,
            SourceLookup::Resolved(Some("catalog:stale".into())),
        );
        assert!(peers[0].source.is_none());
        let current_nonce = peers[0].nonce;
        complete_source_lookup(
            &mut peers,
            current_nonce,
            SourceLookup::Resolved(Some("catalog:trusted".into())),
        );
        assert!(adopt_wire(&mut peers[0], source_hello(instance), &shared));
        let owner = peers[0].owner.unwrap();
        with_shared(&shared, |state| {
            release_ended_bindings(state, &[(instance.into(), owner)])
        });
        assert!(owns_instance(&peers[0], &shared));
        disconnect_peer(&peers[0], &shared);
        with_shared(&shared, |state| {
            release_ended_bindings(state, &[(instance.into(), owner)]);
            assert!(state.instances.contains_key(instance)); // pending withdrawal still needs source
            drain_events_with_sources(state, 16);
            release_ended_bindings(
                state,
                &[(
                    instance.into(),
                    ProcessReference {
                        start_ticks: owner.start_ticks + 1,
                        ..owner
                    },
                )],
            );
            assert!(state.instances.contains_key(instance));
            release_ended_bindings(state, &[(instance.into(), owner)]);
            assert!(state.instances.is_empty());
        });
    }

    #[test]
    fn explicit_unclassified_buses_keep_independent_instances_and_fresh_live_events() {
        let shared = Mutex::new(Shared::default());
        let instances = [
            "0123456789abcdef0123456789abcdef",
            "fedcba9876543210fedcba9876543210",
        ];
        let (mut first, _first_socket) = source_peer(Some(None));
        let (mut second, _second_socket) = source_peer(Some(None));
        assert!(adopt_wire(&mut first, source_hello(instances[0]), &shared));
        assert!(adopt_wire(&mut second, source_hello(instances[1]), &shared));
        assert!(adopt_wire(
            &mut first,
            ServiceWire::Notify {
                notification: source_notification(instances[0], 2)
            },
            &shared
        ));
        let events = with_shared(&shared, |state| drain_events_with_sources(state, 16));
        assert!(events.iter().all(|(_, source)| source.is_none()));
        assert!(events
            .iter()
            .any(|(event, _)| matches!(event, NotificationEvent::Notify { fresh: true, .. })));
        assert_eq!(with_shared(&shared, |state| state.instances.len()), 2);
        assert!(!adopt_wire(
            &mut second,
            ServiceWire::Closed {
                key: source_notification(instances[0], 1).key,
                reason: 2
            },
            &shared
        ));
    }

    #[test]
    fn close_intent_survives_only_a_matching_reconnect_and_invokes_never_replay() {
        let shared = Mutex::new(Shared::default());
        let instance = "0123456789abcdef0123456789abcdef";
        let (mut peer, _other) = source_peer(Some(Some("catalog:trusted")));
        assert!(adopt_wire(&mut peer, source_hello(instance), &shared));
        let bound = |request| BoundRequest {
            request,
            owner: peer.owner,
            source: peer.source.clone().unwrap(),
            peer: Some(peer.nonce),
            sent_peer: None,
        };
        let mut close = bound(HostRequest::Close {
            key: source_notification(instance, 1).key,
            reason: 2,
        });
        let invoke = bound(HostRequest::Invoke {
            key: source_notification(instance, 1).key,
            action: "open".into(),
        });
        let peers = vec![peer];
        assert_eq!(
            with_shared(&shared, |state| request_route(&peers, state, &close)),
            RequestRoute::Send(0)
        );
        close.sent_peer = Some(peers[0].nonce);
        assert_eq!(
            with_shared(&shared, |state| request_route(&peers, state, &close)),
            RequestRoute::Wait
        );
        disconnect_peer(&peers[0], &shared);
        with_shared(&shared, |state| {
            drain_events_with_sources(state, 16);
        });
        assert_eq!(
            with_shared(&shared, |state| request_route(&[], state, &close)),
            RequestRoute::Wait
        );
        assert_eq!(
            with_shared(&shared, |state| request_route(&[], state, &invoke)),
            RequestRoute::Drop
        );
        let (mut reconnect, _other) = source_peer(Some(Some("catalog:trusted")));
        assert!(adopt_wire(&mut reconnect, source_hello(instance), &shared));
        let peers = vec![reconnect];
        assert_eq!(
            with_shared(&shared, |state| request_route(&peers, state, &close)),
            RequestRoute::Send(0)
        );
        assert_eq!(
            with_shared(&shared, |state| request_route(&peers, state, &invoke)),
            RequestRoute::Drop
        );
        let (mut impostor, _impostor_socket) = source_peer(Some(None));
        impostor.instance = Some(instance.into());
        assert!(!adopt_wire(
            &mut impostor,
            ServiceWire::Closed {
                key: source_notification(instance, 1).key,
                reason: 2
            },
            &shared
        ));
        with_shared(&shared, |state| {
            state.instances.get_mut(instance).unwrap().source = Some("catalog:other".into());
            assert_eq!(request_route(&peers, state, &close), RequestRoute::Drop);
            state.instances.get_mut(instance).unwrap().source = Some("catalog:trusted".into());
            state.instances.get_mut(instance).unwrap().ids.clear();
            assert_eq!(request_route(&peers, state, &close), RequestRoute::Drop);
        });
    }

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
            assert!(Connection::wait_until_listening(&socket));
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

    fn reply(connection: &mut Connection, serial: u32) -> Message {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        while !seeddesk_test_seal::hang_guard::passed(deadline) {
            connection.flush().expect("write to the bus");
            for message in connection.receive().expect("read the bus") {
                if message.reply_serial == Some(serial) {
                    return message;
                }
            }
            connection.wait(seeddesk_test_seal::hang_guard::remaining(deadline));
        }
        panic!("the notification server never answered")
    }

    fn wait_for_name(connection: &mut Connection) {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(20));
        while !seeddesk_test_seal::hang_guard::passed(deadline) {
            let serial = connection
                .send(
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "NameHasOwner")
                        .with_body(vec![Value::Str(SERVICE_NAME.to_owned())]),
                )
                .unwrap();
            // Each question is a round trip to the bus, which paces the asking.
            if reply(connection, serial).body == [Value::Bool(true)] {
                return;
            }
        }
        panic!("the notification server never took its standard bus name")
    }

    #[test]
    fn an_ordinary_program_can_use_the_standard_api_over_a_real_bus() {
        // SAFETY: getuid always succeeds and reads no user content.
        let uid = unsafe { libc::getuid() };
        let (bench, socket) = Bench::start();
        let served = socket.clone();
        let missing_host = bench.directory.path().join("host-not-running");
        let service = thread::spawn(move || serve_on(&served, uid, missing_host));
        let mut program = Connection::open(&socket, uid).expect("join the application bus");
        wait_for_name(&mut program);

        let serial = program
            .send(Message::call(
                SERVICE_NAME,
                SERVICE_PATH,
                SERVICE_INTERFACE,
                "GetCapabilities",
            ))
            .unwrap();
        let capabilities = reply(&mut program, serial);
        assert_eq!(capabilities.kind, MessageKind::MethodReturn);
        assert_eq!(capabilities.body[0].as_array().map(<[_]>::len), Some(3));

        let serial = program
            .send(
                Message::call(SERVICE_NAME, SERVICE_PATH, SERVICE_INTERFACE, "Notify")
                    .with_body(notify_body(0, 0)),
            )
            .unwrap();
        assert_eq!(reply(&mut program, serial).body, [Value::Uint32(1)]);

        let serial = program
            .send(
                Message::call(
                    SERVICE_NAME,
                    SERVICE_PATH,
                    SERVICE_INTERFACE,
                    "CloseNotification",
                )
                .with_body(vec![Value::Uint32(1)]),
            )
            .unwrap();
        assert_eq!(reply(&mut program, serial).kind, MessageKind::MethodReturn);

        // A picture named by path makes the service ask the bus for the
        // sender's process on a connection of its own; the serving
        // connection still answers this call and the next.
        let pictures = tempfile::tempdir().expect("a folder for the picture");
        let picture = pictures.path().join("picture.png");
        seeddesk_atomic_file::write(&picture, picture_png()).unwrap();
        let serial = program
            .send(
                Message::call(SERVICE_NAME, SERVICE_PATH, SERVICE_INTERFACE, "Notify").with_body(
                    picture_body(
                        "",
                        vec![hint(
                            "image-path",
                            Value::Str(picture.display().to_string()),
                        )],
                    ),
                ),
            )
            .unwrap();
        assert_eq!(reply(&mut program, serial).body, [Value::Uint32(2)]);
        let serial = program
            .send(
                Message::call(
                    SERVICE_NAME,
                    SERVICE_PATH,
                    SERVICE_INTERFACE,
                    "CloseNotification",
                )
                .with_body(vec![Value::Uint32(2)]),
            )
            .unwrap();
        assert_eq!(reply(&mut program, serial).kind, MessageKind::MethodReturn);

        let serial = program
            .send(
                Message::call(SERVICE_NAME, SERVICE_PATH, SERVICE_INTERFACE, "Notify")
                    .with_body(vec![Value::Str("malformed".to_owned())]),
            )
            .unwrap();
        let malformed = reply(&mut program, serial);
        assert_eq!(malformed.kind, MessageKind::Error);
        assert_eq!(
            malformed.error_name.as_deref(),
            Some("org.freedesktop.DBus.Error.InvalidArgs")
        );

        drop(program);
        drop(bench);
        assert!(service.join().expect("the service thread ran").is_ok());
    }
}
