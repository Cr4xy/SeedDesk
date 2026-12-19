//! Off-UI-thread accessibility bus worker owning the bus connection, protocol engine, and bounded
//! queues. Processes supply a D-Bus codec via [`Transport`] and a wake callback via [`Wake`].

use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, SyncSender, TrySendError},
    Arc, Mutex,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::engine::{reference, Action, Bridge, Reply, Target, WindowSnapshot, REGISTRY, ROOT};
use super::wire::{
    Message, Value, MESSAGE_TYPE_ERROR, MESSAGE_TYPE_METHOD_CALL, MESSAGE_TYPE_METHOD_RETURN,
};
use super::{TextAnswer, TextError, TextQuery};

const IO_BUDGET: Duration = Duration::from_secs(2);
const TURN: Duration = Duration::from_millis(20);
const QUEUE: usize = 32;
/// Interval (5s) for polling `org.a11y.Status`: a starting screen reader finds every process within
/// this, and stopping one costs nothing afterward.
const STATUS_POLL: Duration = Duration::from_secs(5);
/// Where the session says whether processes should offer screen-reader
/// access: the standard launcher object, whose `org.a11y.Status` properties
/// say whether access is wanted and whose `GetAddress` names the bus.
const LAUNCHER: (&str, &str) = ("org.a11y.Bus", "/org/a11y/bus");
const STATUS: &str = "org.a11y.Status";
/// The two properties every toolkit reads: the person turned access on, or
/// assistive technology such as a screen reader is running.
const STATUS_PROPERTIES: [&str; 2] = ["IsEnabled", "ScreenReaderEnabled"];

/// Called from the bus thread on waiting operations or access changes; must not block.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

pub trait Bus {
    /// The bus-assigned name exported objects use in object references.
    fn unique_name(&self) -> &str;
    /// Send `message`; the serial it went out under.
    fn send(&mut self, message: Message) -> io::Result<u32>;
    fn wait_for_message(&mut self, wait: Duration) -> io::Result<Option<Message>>;
    /// The next message to arrive, ending early when `wake` becomes readable
    /// or once `wait` has passed (`None` waits until a message or wake arrives).
    fn wait_for_message_or_wake(
        &mut self,
        wait: Option<Duration>,
        _wake: Option<BorrowedFd<'_>>,
    ) -> io::Result<Option<Message>> {
        self.wait_for_message(wait.unwrap_or(TURN))
    }
}

/// Internal wake socket pair used by [`Session`] to wake its bus worker when
/// snapshots, replies, or stop requests arrive without periodic polling.
struct WorkerWake {
    signal: UnixStream,
    receiver: UnixStream,
}

impl WorkerWake {
    fn new() -> io::Result<Self> {
        let (signal, receiver) = UnixStream::pair()?;
        signal.set_nonblocking(true)?;
        receiver.set_nonblocking(true)?;
        Ok(Self { signal, receiver })
    }

    fn wake(&self) {
        let _ = (&self.signal).write(&[1]);
    }

    fn clear(&self) {
        let mut drained = [0_u8; 64];
        loop {
            match (&self.receiver).read(&mut drained) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }

    fn as_fd(&self) -> BorrowedFd<'_> {
        self.receiver.as_fd()
    }
}

pub trait Transport: Send + 'static {
    type Bus: Bus;
    /// Connect to the bus listening at `socket` and introduce this process,
    /// every read and write bounded by `budget`.
    fn connect(&mut self, socket: &Path, budget: Duration) -> io::Result<Self::Bus>;
    /// Second handle on bus's socket whose shutdown ends pending waits on teardown.
    fn interrupter(&self, bus: &Self::Bus) -> io::Result<UnixStream>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Discovery {
    /// The process's own environment: `AT_SPI_BUS_ADDRESS`, naming the bus
    /// outright, or else the session bus `DBUS_SESSION_BUS_ADDRESS` names.
    Environment,
    SessionBus(PathBuf),
}

/// An operation a screen reader asked for, which the UI loop confirms
/// against its current controls before it carries it out.
pub struct Request {
    pub call: Message,
    pub target: Target,
    pub action: Action,
    pub text_revision: Option<u64>,
    connection: Arc<AtomicBool>,
}
impl Request {
    /// Whether the connection that asked still exists. Check just before acting.
    pub fn valid(&self) -> bool {
        self.connection.load(Ordering::Acquire)
    }
}
/// A current-owner read. Connection retirement cancels reads as well as actions.
pub struct QueryRequest {
    pub call: Message,
    pub target: Target,
    pub query: TextQuery,
    connection: Arc<AtomicBool>,
}
impl QueryRequest {
    pub fn valid(&self) -> bool {
        self.connection.load(Ordering::Acquire)
    }
}
struct Answer {
    message: Message,
    connection: Arc<AtomicBool>,
}
#[derive(Default)]
struct Connections {
    sockets: Vec<UnixStream>,
    token: Option<Arc<AtomicBool>>,
}
impl Connections {
    fn retire(&mut self) {
        if let Some(token) = self.token.take() {
            token.store(false, Ordering::Release);
        }
        for socket in self.sockets.drain(..) {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
}
#[derive(Debug)]
enum Failure {
    Protocol(&'static str),
    Bus { name: String, launcher: bool },
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Protocol(text) => f.write_str(text),
            Self::Bus { name, .. } => f.write_str(name),
        }
    }
}
impl std::error::Error for Failure {}
fn protocol(text: &'static str) -> io::Error {
    io::Error::other(Failure::Protocol(text))
}
fn refused(message: &Message, launcher: bool) -> io::Error {
    match message.error_name.as_ref().filter(|name| !name.is_empty()) {
        Some(name) => io::Error::other(Failure::Bus {
            name: name.clone(),
            launcher,
        }),
        None => protocol("a D-Bus refusal has no error name"),
    }
}
fn retryable(error: &io::Error) -> bool {
    if let Some(failure) = error
        .get_ref()
        .and_then(|value| value.downcast_ref::<Failure>())
    {
        return match failure {
            Failure::Protocol(_) => false,
            Failure::Bus { name, launcher } => {
                !matches!(
                    name.as_str(),
                    "org.freedesktop.DBus.Error.AccessDenied"
                        | "org.freedesktop.DBus.Error.UnknownMethod"
                        | "org.freedesktop.DBus.Error.UnknownInterface"
                ) && !(*launcher && name == "org.freedesktop.DBus.Error.ServiceUnknown")
            }
        };
    }
    !matches!(
        error.kind(),
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData | io::ErrorKind::PermissionDenied
    )
}
fn launcher_absent(error: &io::Error) -> bool {
    matches!(
        error
            .get_ref()
            .and_then(|value| value.downcast_ref::<Failure>()),
        Some(Failure::Bus { name, launcher: true })
            if name == "org.freedesktop.DBus.Error.ServiceUnknown"
    )
}
#[derive(Default)]
struct Recovery {
    delay: Option<Duration>,
    outage: bool,
}
impl Recovery {
    fn registered(&mut self) {
        self.delay = None;
        self.outage = false;
    }
    fn failed(&mut self, diagnostic: &mut impl FnMut()) -> Duration {
        if !self.outage {
            diagnostic();
            self.outage = true;
        }
        let delay = self.delay.map_or(Duration::from_secs(5), |last| {
            (last * 2).min(Duration::from_secs(30))
        });
        self.delay = Some(delay);
        delay
    }
}

type Snapshot = Arc<Mutex<(u64, Vec<WindowSnapshot>)>>;

#[derive(Clone)]
struct Pending {
    requests: Arc<Mutex<Receiver<Request>>>,
    queries: Arc<Mutex<Receiver<QueryRequest>>>,
}
impl Pending {
    fn clear(&self) {
        self.requests.lock().unwrap().try_iter().for_each(drop);
        self.queries.lock().unwrap().try_iter().for_each(drop);
    }
}
fn clear_snapshot(snapshot: &Mutex<(u64, Vec<WindowSnapshot>)>) {
    let mut snapshot = snapshot.lock().unwrap();
    snapshot.0 = snapshot.0.wrapping_add(1);
    snapshot.1.clear();
}

/// One worker for the process, never one worker per control or window.
/// Its queues, snapshot and the protocol engine all have fixed bounds.
pub struct Session {
    snapshot: Snapshot,
    pending: Pending,
    epoch: Arc<AtomicU64>,
    describing: AtomicU64,
    replies: SyncSender<Answer>,
    stopped: Arc<AtomicBool>,
    /// Whether `org.a11y.Status` asks for screen-reader access; describing every control costs far
    /// more than painting, so no window is described while false.
    wanted: Arc<AtomicBool>,
    /// A refresh was passed over while access was not wanted, so the first
    /// one once it is wanted describes every window, whether or not one is
    /// due.
    missed: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Every connection the bus thread may be waiting on, ended when the
    /// process goes so that it is never held waiting for one.
    interrupter: Arc<Mutex<Connections>>,
    worker_wake: Option<Arc<WorkerWake>>,
}

/// The default interruptible wait available to an injected retry policy.
pub struct RetryWait<'a>(&'a Worker);
impl RetryWait<'_> {
    /// Wait for the retry interval, ending early when the session is stopped.
    pub fn wait(&self, delay: Duration) -> io::Result<bool> {
        self.0.retry_wait(delay)
    }
}

impl Session {
    pub fn start(
        application: &str,
        discovery: Discovery,
        transport: impl Transport,
        wake: Wake,
    ) -> Self {
        Self::start_with_recovery(
            application,
            discovery,
            transport,
            wake,
            |wait, delay| wait.wait(delay),
            || {
                eprintln!("Screen-reader access is unavailable: the accessibility bus or registry could not be reached.")
            },
        )
    }

    /// Start the ordinary background supervisor with explicit retry and diagnostic
    /// callbacks. Both callbacks run on its bus thread; a manual-clock test can
    /// advance a retry deterministically without replacing the serving loop.
    pub fn start_with_recovery(
        application: &str,
        discovery: Discovery,
        transport: impl Transport,
        wake: Wake,
        mut wait: impl FnMut(&RetryWait<'_>, Duration) -> io::Result<bool> + Send + 'static,
        mut diagnostic: impl FnMut() + Send + 'static,
    ) -> Self {
        let snapshot = Arc::new(Mutex::new((0, Vec::new())));
        let (request_send, requests) = mpsc::sync_channel(QUEUE);
        let (query_send, queries) = mpsc::sync_channel(QUEUE);
        let (replies, reply_receive) = mpsc::sync_channel(QUEUE);
        let stopped = Arc::new(AtomicBool::new(false));
        let wanted = Arc::new(AtomicBool::new(false));
        let interrupter = Arc::new(Mutex::new(Connections::default()));
        let missed = Arc::new(AtomicBool::new(false));
        let pending = Pending {
            requests: Arc::new(Mutex::new(requests)),
            queries: Arc::new(Mutex::new(queries)),
        };
        let epoch = Arc::new(AtomicU64::new(0));
        let worker_wake = WorkerWake::new().ok().map(Arc::new);
        let worker = Worker {
            application: application.to_owned(),
            snapshot: snapshot.clone(),
            requests: request_send,
            queries: query_send,
            pending: pending.clone(),
            epoch: epoch.clone(),
            replies: reply_receive,
            stop: stopped.clone(),
            wanted: wanted.clone(),
            missed: missed.clone(),
            wake,
            interrupter: interrupter.clone(),
            worker_wake: worker_wake.clone(),
        };
        let thread = std::thread::spawn(move || {
            let stop = worker.stop.clone();
            let _ = worker.serve(
                discovery,
                transport,
                |worker, delay| wait(&RetryWait(worker), delay),
                &mut diagnostic,
            );
            stop.store(true, Ordering::Relaxed);
        });
        Self {
            snapshot,
            pending,
            epoch,
            describing: AtomicU64::new(0),
            replies,
            stopped,
            wanted,
            missed,
            thread: Some(thread),
            interrupter,
            worker_wake,
        }
    }

    /// A session with no bus thread, whose wish for access the caller sets
    /// with [`Session::set_wanted`]: what a test of a UI loop serves.
    pub fn detached() -> Self {
        let (_, requests) = mpsc::sync_channel(QUEUE);
        let (_, queries) = mpsc::sync_channel(QUEUE);
        let (replies, _) = mpsc::sync_channel(QUEUE);
        Self {
            snapshot: Arc::new(Mutex::new((0, Vec::new()))),
            pending: Pending {
                requests: Arc::new(Mutex::new(requests)),
                queries: Arc::new(Mutex::new(queries)),
            },
            epoch: Arc::new(AtomicU64::new(0)),
            describing: AtomicU64::new(0),
            replies,
            stopped: Arc::new(AtomicBool::new(false)),
            wanted: Arc::new(AtomicBool::new(false)),
            missed: Arc::new(AtomicBool::new(false)),
            thread: None,
            interrupter: Arc::new(Mutex::new(Connections::default())),
            worker_wake: None,
        }
    }

    fn wake_worker(&self) {
        if let Some(wake) = &self.worker_wake {
            wake.wake();
        }
    }

    /// Say whether the session asks for screen-reader access. Only a
    /// [`Session::detached`] session is told; a serving one listens.
    pub fn set_wanted(&self, wanted: bool) {
        if self.thread.is_none() && self.wanted.swap(wanted, Ordering::AcqRel) != wanted {
            self.epoch.fetch_add(1, Ordering::AcqRel);
            self.missed.store(true, Ordering::Release);
            if !wanted {
                self.interrupter.lock().unwrap().retire();
                clear_snapshot(&self.snapshot);
                self.pending.clear();
            }
        }
    }

    pub fn wanted(&self) -> bool {
        !self.stopped.load(Ordering::Relaxed) && self.wanted.load(Ordering::Relaxed)
    }

    /// Bumps on every wanted transition; a change requires retiring owner journals even if off/on
    /// coalesced.
    pub fn activation_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub fn needs_update(&self, windows: &[(u32, &str, bool, (i32, i32))], dirty: bool) -> bool {
        self.needs_update_in_activation(self.activation_epoch(), windows, dirty)
    }

    /// Reserve a description only in the activation the owner has observed.
    /// Owners with journals retire them before passing a new epoch here.
    pub fn needs_update_in_activation(
        &self,
        epoch: u64,
        windows: &[(u32, &str, bool, (i32, i32))],
        dirty: bool,
    ) -> bool {
        if self.stopped.load(Ordering::Relaxed) {
            return false;
        }
        if !self.wanted.load(Ordering::Relaxed) {
            self.missed.store(true, Ordering::Relaxed);
            return false;
        }
        let snapshot = self.snapshot.lock().unwrap();
        if !self.wanted() || self.activation_epoch() != epoch {
            self.missed.store(true, Ordering::Release);
            return false;
        }
        let needed = dirty
            || self.missed.load(Ordering::Relaxed)
            || snapshot.1.len() != windows.len()
            || !snapshot
                .1
                .iter()
                .zip(windows)
                .all(|(old, (id, title, focused, size))| {
                    old.matches_window(*id, title, *focused, *size)
                });
        if needed {
            self.describing.store(epoch, Ordering::Release);
        }
        needed
    }

    pub fn update(&self, mut windows: Vec<WindowSnapshot>) {
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        let mut snapshot = self.snapshot.lock().unwrap();
        if !self.wanted() || self.describing.load(Ordering::Acquire) != self.activation_epoch() {
            self.missed.store(true, Ordering::Release);
            return;
        }
        self.missed.store(false, Ordering::Relaxed);
        if snapshot.1 == windows {
            return;
        }
        for window in &mut windows {
            if let Some(old) = snapshot.1.iter_mut().find(|old| old.id == window.id) {
                let mut pending = Vec::new();
                pending.append(&mut old.text_updates);
                pending.append(&mut window.text_updates);
                window.resync.extend(old.resync.iter().cloned());
                if pending.len() > QUEUE {
                    // On queue overflow, retire affected objects via resync to force a fresh owner
                    // read rather than truncating.
                    window
                        .resync
                        .extend(pending.iter().map(|update| update.control_id.clone()));
                } else {
                    window.text_updates = pending;
                }
            }
        }
        snapshot.0 = snapshot.0.wrapping_add(1);
        snapshot.1 = windows;
        drop(snapshot);
        self.wake_worker();
    }

    /// A cheap graph handle for a UI owner whose control revision is unchanged.
    pub fn window_snapshot(&self, id: u32) -> Option<WindowSnapshot> {
        if !self.wanted() {
            return None;
        }
        self.snapshot
            .lock()
            .unwrap()
            .1
            .iter()
            .find(|window| window.id == id)
            .map(WindowSnapshot::without_updates)
    }

    pub fn take_query(&self) -> Option<QueryRequest> {
        while let Ok(request) = self.pending.queries.lock().unwrap().try_recv() {
            if request.valid() && self.wanted() {
                return Some(request);
            }
        }
        None
    }

    pub fn answer_query(&self, request: QueryRequest, result: Result<TextAnswer, TextError>) {
        let scope = self.interrupter.lock().unwrap();
        if !request.valid() || !self.wanted() {
            return;
        }
        let failed = self
            .replies
            .try_send(Answer {
                message: request.query.reply(&request.call, result),
                connection: request.connection,
            })
            .is_err();
        drop(scope);
        if failed {
            self.stop();
        } else {
            self.wake_worker();
        }
    }

    /// Stop requests and interrupt socket waits, without joining the worker.
    /// The owner can release its windows before dropping this session.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        self.wanted.store(false, Ordering::Release);
        self.interrupter.lock().unwrap().retire();
        clear_snapshot(&self.snapshot);
        self.pending.clear();
        self.wake_worker();
    }

    pub fn take(&self) -> Option<Request> {
        while let Ok(request) = self.pending.requests.lock().unwrap().try_recv() {
            if request.valid() && self.wanted() {
                return Some(request);
            }
        }
        None
    }

    pub fn answer(&self, request: Request, accepted: bool) {
        let scope = self.interrupter.lock().unwrap();
        if !request.valid() || !self.wanted() {
            return;
        }
        let mut reply = Message::reply_to(&request.call);
        if request.call.addressed() == ("org.freedesktop.DBus.Properties", "Set") {
            if !accepted {
                reply = Message::error_to(
                    &request.call,
                    "org.freedesktop.DBus.Error.Failed",
                    "the control no longer accepts this value",
                );
            }
        } else {
            reply.body = vec![Value::Bool(accepted)];
        }
        let failed = self
            .replies
            .try_send(Answer {
                message: reply,
                connection: request.connection,
            })
            .is_err();
        drop(scope);
        if failed {
            self.stop();
        } else {
            self.wake_worker();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Worker {
    application: String,
    snapshot: Snapshot,
    requests: SyncSender<Request>,
    queries: SyncSender<QueryRequest>,
    pending: Pending,
    epoch: Arc<AtomicU64>,
    replies: Receiver<Answer>,
    stop: Arc<AtomicBool>,
    wanted: Arc<AtomicBool>,
    missed: Arc<AtomicBool>,
    wake: Wake,
    interrupter: Arc<Mutex<Connections>>,
    worker_wake: Option<Arc<WorkerWake>>,
}

impl Worker {
    /// Stop admission first, then discard every retained payload while the
    /// reply publisher is fenced by the same scope lock.
    fn retire_scope(&self) {
        let mut scope = self.interrupter.lock().unwrap();
        scope.retire();
        self.epoch.fetch_add(1, Ordering::AcqRel);
        clear_snapshot(&self.snapshot);
        self.pending.clear();
        self.replies.try_iter().for_each(drop);
        self.missed.store(true, Ordering::Release);
    }

    fn serve<T: Transport>(
        &self,
        discovery: Discovery,
        transport: T,
        wait: impl FnMut(&Self, Duration) -> io::Result<bool>,
        diagnostic: &mut impl FnMut(),
    ) -> io::Result<()> {
        if self.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let discovery = match Resolved::of(discovery) {
            Ok(value) => value,
            Err(error) => {
                diagnostic();
                return Err(error);
            }
        };
        self.supervise(&discovery, transport, wait, diagnostic)
    }
    fn supervise<T: Transport>(
        &self,
        discovery: &Resolved,
        mut transport: T,
        mut wait: impl FnMut(&Self, Duration) -> io::Result<bool>,
        diagnostic: &mut impl FnMut(),
    ) -> io::Result<()> {
        let mut recovery = Recovery::default();
        while !self.stop.load(Ordering::Relaxed) {
            let token = Arc::new(AtomicBool::new(true));
            {
                let mut connections = self.interrupter.lock().unwrap();
                connections.retire();
                if self.stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                connections.token = Some(token.clone());
            }
            let result = self.attempt(discovery, &mut transport, &token, &mut recovery);
            let changed = self.wanted.swap(false, Ordering::AcqRel);
            self.retire_scope();
            if changed {
                (self.wake)();
            }
            if self.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            match result {
                Ok(true) => continue, // Healthy disable: rediscover only when wanted again.
                Ok(false) => return Ok(()),
                Err(error) => {
                    // Missing launcher means accessibility is absent (e.g. app sandbox); exit
                    // without reporting failure.
                    if launcher_absent(&error) {
                        return Err(error);
                    }
                    let delay = recovery.failed(diagnostic);
                    if !retryable(&error) {
                        return Err(error);
                    }
                    if !wait(self, delay)? {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }
    fn attempt<T: Transport>(
        &self,
        discovery: &Resolved,
        transport: &mut T,
        token: &Arc<AtomicBool>,
        recovery: &mut Recovery,
    ) -> io::Result<bool> {
        let mut status = Status::open(discovery, transport)?;
        if !self.interruptible(transport, status.connection())? {
            return Ok(false);
        }
        while !status.wanted()? {
            if !status.pause(&self.stop)? {
                return Ok(false);
            }
        }
        let mut bus = status.accessibility_bus(transport)?;
        // This guard drops before either bus, even on dispatch failure.
        struct Retire<'a>(&'a Mutex<Connections>);
        impl Drop for Retire<'_> {
            fn drop(&mut self) {
                self.0.lock().unwrap().retire();
            }
        }
        let _retire = Retire(&self.interrupter);
        if !self.interruptible(transport, Some(&bus))? {
            return Ok(false);
        }
        let follow_session = status.connection().is_some();
        let mut following = Following {
            wanted: &self.wanted,
            next: crate::clock::behaviour() + STATUS_POLL,
        };
        self.missed.store(true, Ordering::Relaxed);
        following.heard(true, Some(&self.wake));
        let mut ask = || status.wanted();
        let following = follow_session.then_some((
            &mut following,
            &mut ask as &mut dyn FnMut() -> io::Result<bool>,
        ));
        serve_connection(
            &self.application,
            &self.snapshot,
            &self.requests,
            Some(&self.queries),
            Replies::Scoped(&self.replies, token),
            &self.stop,
            &mut bus,
            Some(&self.wake),
            self.worker_wake.as_deref(),
            following,
            token,
            &mut || recovery.registered(),
            &mut || self.retire_scope(),
            &mut crate::clock::behaviour,
        )?;
        Ok(!self.stop.load(Ordering::Relaxed) && !self.wanted.load(Ordering::Acquire))
    }
    fn retry_wait(&self, delay: Duration) -> io::Result<bool> {
        let (signal, mut receiver) = UnixStream::pair()?;
        {
            let mut connections = self.interrupter.lock().unwrap();
            connections.retire();
            if self.stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            connections.sockets.push(signal);
        }
        let until = crate::clock::behaviour() + delay;
        let result = (|| {
            while !self.stop.load(Ordering::Relaxed) {
                let now = crate::clock::behaviour();
                if now >= until {
                    return Ok(true);
                }
                receiver.set_read_timeout(Some(until - now))?;
                match receiver.read(&mut [0]) {
                    Ok(0) => return Ok(false),
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock
                                | io::ErrorKind::TimedOut
                                | io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(false)
        })();
        self.interrupter.lock().unwrap().retire();
        result
    }

    /// Let the process's owner end `connection`'s waits when it goes. False
    /// when it has already gone.
    fn interruptible<T: Transport>(
        &self,
        transport: &T,
        connection: Option<&T::Bus>,
    ) -> io::Result<bool> {
        let mut sockets = self.interrupter.lock().unwrap();
        if self.stop.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if let Some(connection) = connection {
            sockets.sockets.push(transport.interrupter(connection)?);
        }
        Ok(true)
    }
}

enum Resolved {
    Named(String),
    Session(PathBuf),
}
impl Resolved {
    fn of(discovery: Discovery) -> io::Result<Self> {
        match discovery {
            Discovery::SessionBus(path) if path.is_absolute() => Ok(Self::Session(path)),
            Discovery::SessionBus(_) => Err(protocol("invalid session bus socket")),
            Discovery::Environment => {
                if let Some(address) =
                    std::env::var_os("AT_SPI_BUS_ADDRESS").filter(|value| !value.is_empty())
                {
                    let address = address
                        .into_string()
                        .map_err(|_| protocol("invalid accessibility bus address"))?;
                    local_socket(&address)?;
                    return Ok(Self::Named(address));
                }
                let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
                    .map_err(|_| protocol("no valid session bus address"))?;
                Ok(Self::Session(local_socket(&address)?))
            }
        }
    }
}
fn local_socket(address: &str) -> io::Result<PathBuf> {
    if address.len() > 4096 {
        return Err(protocol("bus address is too long"));
    }
    socket_of(address)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| protocol("bus address is not a local socket"))
}

enum Status<B> {
    /// `AT_SPI_BUS_ADDRESS` names the accessibility bus: whoever started the
    /// process asked for access by naming one.
    Named(String),
    Session(B),
}

impl<B: Bus> Status<B> {
    fn open<T: Transport<Bus = B>>(discovery: &Resolved, transport: &mut T) -> io::Result<Self> {
        match discovery {
            Resolved::Named(address) => Ok(Self::Named(address.clone())),
            Resolved::Session(socket) => Ok(Self::Session(transport.connect(socket, IO_BUDGET)?)),
        }
    }

    fn connection(&self) -> Option<&B> {
        match self {
            Self::Named(_) => None,
            Self::Session(session) => Some(session),
        }
    }

    fn wanted(&mut self) -> io::Result<bool> {
        let Self::Session(session) = self else {
            return Ok(true);
        };
        for property in STATUS_PROPERTIES {
            let reply = call(
                session,
                Message::call(
                    LAUNCHER.0,
                    LAUNCHER.1,
                    "org.freedesktop.DBus.Properties",
                    "Get",
                    vec![Value::Str(STATUS.into()), Value::Str(property.into())],
                ),
            )?;
            if !matches!(reply.body.as_slice(), [value] if value.as_bool().is_some()) {
                return Err(protocol("invalid accessibility status reply"));
            }
            if enabled_in(&reply.body) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Wait until it is time to ask again. False when the process went
    /// meanwhile; its owner ends the wait by ending the connection.
    fn pause(&mut self, stop: &AtomicBool) -> io::Result<bool> {
        if let Self::Session(session) = self {
            let until = crate::clock::behaviour() + STATUS_POLL;
            loop {
                let now = crate::clock::behaviour();
                if stop.load(Ordering::Relaxed) || now >= until {
                    break;
                }
                // Whatever arrives unasked is nothing this thread follows.
                session.wait_for_message(until - now)?;
            }
        }
        Ok(!stop.load(Ordering::Relaxed))
    }

    fn accessibility_bus<T: Transport<Bus = B>>(&mut self, transport: &mut T) -> io::Result<B> {
        let address = match self {
            Self::Named(address) => address.clone(),
            Self::Session(session) => {
                let reply = call(
                    session,
                    Message::call(LAUNCHER.0, LAUNCHER.1, LAUNCHER.0, "GetAddress", vec![]),
                )?;
                match reply.body.as_slice() {
                    [Value::Str(address)] if address.len() <= 4096 => address.clone(),
                    _ => return Err(protocol("invalid accessibility bus address")),
                }
            }
        };
        let socket = local_socket(&address)?;
        transport.connect(&socket, IO_BUDGET)
    }
}

/// Call a method and wait at most [`IO_BUDGET`] for its answer, passing over
/// whatever else arrives meanwhile: this thread exports nothing on the
/// session bus, so nothing there is addressed to it.
fn call(bus: &mut impl Bus, message: Message) -> io::Result<Message> {
    let serial = bus.send(message)?;
    let until = crate::clock::behaviour() + IO_BUDGET;
    loop {
        let now = crate::clock::behaviour();
        if now >= until {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the session bus did not answer",
            ));
        }
        if let Some(answer) = bus.wait_for_message(until - now)? {
            if answer.reply_serial != Some(serial) {
                continue;
            }
            return match answer.kind {
                MESSAGE_TYPE_METHOD_RETURN => Ok(answer),
                MESSAGE_TYPE_ERROR => Err(refused(&answer, true)),
                _ => Err(protocol("invalid session bus method reply")),
            };
        }
    }
}

/// Extracts the socket path from a semicolon-separated D-Bus address (`unix:path=...,guid=...`).
/// Only the `unix:` transport is understood, the only one SeedDesk ever hands a process.
pub fn socket_of(address: &str) -> Option<PathBuf> {
    address.split(';').find_map(|alternative| {
        alternative
            .strip_prefix("unix:")?
            .split(',')
            .find_map(|option| option.strip_prefix("path="))
            .map(PathBuf::from)
    })
}

pub(super) fn enabled_in(body: &[Value]) -> bool {
    matches!(body, [value] if value.as_bool() == Some(true))
}

pub struct Following<'a> {
    pub wanted: &'a AtomicBool,
    pub next: Instant,
}

impl Following<'_> {
    /// Wake both transitions: disable retires owner journals even on an idle
    /// window; re-enable asks for a fresh description.
    pub fn heard(&mut self, wanted: bool, wake: Option<&Wake>) -> bool {
        let woken = self.wanted.swap(wanted, Ordering::AcqRel) != wanted;
        if woken {
            if let Some(wake) = wake {
                wake();
            }
        }
        woken
    }
}

/// Serve the accessibility bus until the process goes. While it serves,
/// `following` asks the session again every [`STATUS_POLL`] whether access is
/// still wanted; a session that cannot say leaves it as it was.
///
/// Public so that a transport can be tested against the real loop.
#[allow(clippy::too_many_arguments)]
pub fn serve_on(
    application: &str,
    snapshot: &Mutex<(u64, Vec<WindowSnapshot>)>,
    requests: &SyncSender<Request>,
    replies: &Receiver<Message>,
    stop: &AtomicBool,
    bus: &mut impl Bus,
    wake: Option<&Wake>,
    mut following: Option<(&mut Following<'_>, &mut dyn FnMut() -> io::Result<bool>)>,
) -> io::Result<()> {
    let token = Arc::new(AtomicBool::new(true));
    let result = serve_connection(
        application,
        snapshot,
        requests,
        None,
        Replies::Plain(replies),
        stop,
        bus,
        wake,
        None,
        following.take(),
        &token,
        &mut || {},
        &mut || {},
        &mut crate::clock::behaviour,
    );
    token.store(false, Ordering::Release);
    result
}
enum Replies<'a> {
    Plain(&'a Receiver<Message>),
    Scoped(&'a Receiver<Answer>, &'a Arc<AtomicBool>),
}
impl Replies<'_> {
    fn clear(&self) {
        match self {
            Self::Plain(replies) => replies.try_iter().for_each(drop),
            Self::Scoped(replies, _) => replies.try_iter().for_each(drop),
        }
    }
    fn take(&self) -> Option<Message> {
        match self {
            Self::Plain(replies) => replies.try_recv().ok(),
            Self::Scoped(replies, token) => {
                while let Ok(reply) = replies.try_recv() {
                    if reply.connection.load(Ordering::Acquire)
                        && Arc::ptr_eq(&reply.connection, token)
                    {
                        return Some(reply.message);
                    }
                }
                None
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
fn serve_connection(
    application: &str,
    snapshot: &Mutex<(u64, Vec<WindowSnapshot>)>,
    requests: &SyncSender<Request>,
    queries: Option<&SyncSender<QueryRequest>>,
    replies: Replies<'_>,
    stop: &AtomicBool,
    bus: &mut impl Bus,
    wake: Option<&Wake>,
    worker_wake: Option<&WorkerWake>,
    mut following: Option<(&mut Following<'_>, &mut dyn FnMut() -> io::Result<bool>)>,
    token: &Arc<AtomicBool>,
    registered: &mut impl FnMut(),
    retired: &mut impl FnMut(),
    now: &mut impl FnMut() -> Instant,
) -> io::Result<()> {
    if following
        .as_ref()
        .is_some_and(|(following, _)| !following.wanted.load(Ordering::Acquire))
    {
        token.store(false, Ordering::Release);
        clear_snapshot(snapshot);
        replies.clear();
        retired();
        return Ok(());
    }
    let mut bridge = Bridge::new(bus.unique_name(), application);
    // Send asynchronously: the registry may call the process's exported
    // objects before returning Embed. The ordinary dispatch loop answers them.
    let embed = bus.send(Message::call(
        REGISTRY,
        ROOT,
        "org.a11y.atspi.Socket",
        "Embed",
        vec![reference(bus.unique_name(), ROOT)],
    ))?;
    let mut revision = u64::MAX;
    while !stop.load(Ordering::Relaxed) {
        if let Some(worker_wake) = worker_wake {
            worker_wake.clear();
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some((following, ask)) = following.as_mut() {
            let now = now();
            if now >= following.next {
                following.next = now + STATUS_POLL;
                match ask() {
                    Ok(false) => {
                        // An off connection exports and accepts nothing; retire before waking an
                        // idle owner or admitting a new scope.
                        token.store(false, Ordering::Release);
                        let changed = following.heard(false, None);
                        drop(bridge);
                        clear_snapshot(snapshot);
                        replies.clear();
                        retired();
                        if changed {
                            if let Some(wake) = wake { wake(); }
                        }
                        return Ok(());
                    },
                    Ok(true) => { following.heard(true, wake); },
                    Err(error) if error.kind() == io::ErrorKind::TimedOut => {},
                    Err(error) if error.get_ref().and_then(|value| value.downcast_ref::<Failure>()).is_some_and(|failure|
                        matches!(failure, Failure::Bus { name, .. } if name == "org.freedesktop.DBus.Error.NoReply")) => {},
                    Err(error) => return Err(error),
                }
            }
        }
        let updated = {
            let mut snapshot = snapshot.lock().unwrap();
            if snapshot.0 == revision {
                None
            } else {
                revision = snapshot.0;
                let windows: Vec<WindowSnapshot> = snapshot
                    .1
                    .iter_mut()
                    .map(|window| {
                        let mut current = window.without_updates();
                        current.text_updates = std::mem::take(&mut window.text_updates);
                        current.resync = std::mem::take(&mut window.resync);
                        current
                    })
                    .collect();
                Some(windows)
            }
        };
        if let Some(windows) = updated {
            for event in bridge.update(&windows) {
                bus.send(event)?;
            }
        }
        while let Some(reply) = replies.take() {
            bus.send(reply)?;
        }
        let wait = match (&following, worker_wake) {
            (Some((following, _)), Some(_)) => {
                let now = now();
                if now >= following.next {
                    continue;
                }
                Some(following.next - now)
            }
            (None, Some(_)) => None,
            (_, None) => Some(TURN),
        };
        if let Some(call) =
            bus.wait_for_message_or_wake(wait, worker_wake.map(WorkerWake::as_fd))?
        {
            match call.kind {
                MESSAGE_TYPE_METHOD_CALL => match bridge.handle(&call) {
                    Reply::Message(reply) => {
                        bus.send(reply)?;
                    }
                    Reply::Query(target, query) => {
                        let request = QueryRequest {
                            call,
                            target,
                            query,
                            connection: token.clone(),
                        };
                        if let Some(queries) = queries {
                            match queries.try_send(request) {
                                Ok(()) => {
                                    if let Some(wake) = wake {
                                        wake();
                                    }
                                }
                                Err(TrySendError::Full(request)) => {
                                    bus.send(Message::error_to(&request.call,"org.freedesktop.DBus.Error.LimitsExceeded","the application is answering earlier accessibility queries"))?;
                                }
                                Err(TrySendError::Disconnected(_)) => break,
                            }
                        } else {
                            bus.send(TextError::Unavailable.reply(&request.call))?;
                        }
                    }
                    reply @ (Reply::Action(_, _) | Reply::TextAction(_, _, _)) => {
                        let (target, action, text_revision) = match reply {
                            Reply::Action(target, action) => (target, action, None),
                            Reply::TextAction(target, revision, action) => {
                                (target, action, Some(revision))
                            }
                            _ => unreachable!("same call on unchanged bridge"),
                        };
                        let request = Request {
                            call,
                            target,
                            action,
                            text_revision,
                            connection: token.clone(),
                        };
                        match requests.try_send(request) {
                            Ok(()) => {
                                if let Some(wake) = wake {
                                    wake();
                                }
                            }
                            Err(TrySendError::Full(request)) => {
                                bus.send(Message::error_to(
                                    &request.call,
                                    "org.freedesktop.DBus.Error.LimitsExceeded",
                                    "the application is answering earlier accessibility actions",
                                ))?;
                            }
                            Err(TrySendError::Disconnected(_)) => break,
                        }
                    }
                },
                MESSAGE_TYPE_METHOD_RETURN
                    if call.reply_serial == Some(embed)
                        && call.body.len() == 1
                        && call.body[0].signature() == "(so)" =>
                {
                    bridge.embedded(call.body[0].clone());
                    registered();
                }
                MESSAGE_TYPE_ERROR if call.reply_serial == Some(embed) => {
                    return Err(refused(&call, false))
                }
                MESSAGE_TYPE_METHOD_RETURN if call.reply_serial == Some(embed) => {
                    return Err(protocol("invalid Embed reply"))
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    #[test]
    fn stop_is_idempotent_and_leaves_joining_until_after_resources_are_released() {
        let mut session = Session::detached();
        let (entered, started) = mpsc::sync_channel(0);
        let (release, released) = mpsc::sync_channel(0);
        let finished = Arc::new(AtomicBool::new(false));
        let completed = finished.clone();
        session.thread = Some(std::thread::spawn(move || {
            entered.send(()).unwrap();
            released.recv().unwrap();
            completed.store(true, Ordering::SeqCst);
        }));
        started.recv().unwrap();
        session.stop();
        session.stop();
        assert!(session.stopped.load(Ordering::Relaxed));
        assert!(!finished.load(Ordering::SeqCst));
        release.send(()).unwrap();
        drop(session);
        assert!(finished.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::super::engine::CACHE;
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    fn window(label: &str) -> WindowSnapshot {
        WindowSnapshot::new(
            0,
            "Example",
            true,
            (640, 480),
            Some(&serde_json::json!({
                "nodes_complete":true,"nodes":[{"parent":null,"label":label,"role":"button",
                "interaction":{"interactive":true,"enabled":true,"supports_press":true},
                "sources":[{"build_id":"fixture","file":"view.rs","line":1,"column":1,"purpose":"draw"}],
                "region":{"spans":[{"rectangle":{"x":10240,"y":20480,"width":102400,"height":30720},"coverage":255}]}}]
            })),
        )
    }
    fn fixture() -> (Session, Worker, Arc<AtomicUsize>) {
        let snapshot = Arc::new(Mutex::new((7, vec![window("Old button")])));
        let (request_send, requests) = mpsc::sync_channel(QUEUE);
        let (replies, reply_receive) = mpsc::sync_channel(QUEUE);
        let stopped = Arc::new(AtomicBool::new(false));
        let wanted = Arc::new(AtomicBool::new(false));
        let missed = Arc::new(AtomicBool::new(false));
        let interrupter = Arc::new(Mutex::new(Connections::default()));
        let wakes = Arc::new(AtomicUsize::new(0));
        let notified = wakes.clone();
        let (query_send, queries) = mpsc::sync_channel(QUEUE);
        let pending = Pending {
            requests: Arc::new(Mutex::new(requests)),
            queries: Arc::new(Mutex::new(queries)),
        };
        let epoch = Arc::new(AtomicU64::new(0));
        let session = Session {
            snapshot: snapshot.clone(),
            pending: pending.clone(),
            epoch: epoch.clone(),
            describing: AtomicU64::new(0),
            replies,
            stopped: stopped.clone(),
            wanted: wanted.clone(),
            missed: missed.clone(),
            thread: None,
            interrupter: interrupter.clone(),
            worker_wake: None,
        };
        let worker = Worker {
            application: "fixture".into(),
            snapshot,
            requests: request_send,
            queries: query_send,
            pending,
            epoch,
            replies: reply_receive,
            stop: stopped,
            wanted,
            missed,
            wake: Arc::new(move || {
                notified.fetch_add(1, Ordering::Relaxed);
            }),
            interrupter,
            worker_wake: None,
        };
        (session, worker, wakes)
    }
    #[derive(Clone)]
    enum Plan {
        Connect,
        CodecProtocol,
        Session(Option<&'static str>, Option<&'static str>),
        Access(&'static str, Option<&'static str>, bool),
    }
    struct Script {
        plans: VecDeque<Plan>,
        log: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        connections: Arc<Mutex<Connections>>,
    }
    impl Transport for Script {
        type Bus = ScriptBus;
        fn connect(&mut self, path: &Path, _: Duration) -> io::Result<ScriptBus> {
            self.log
                .lock()
                .unwrap()
                .push(format!("connect:{}", path.display()));
            let plan = self
                .plans
                .pop_front()
                .expect("one outstanding planned connection");
            if matches!(plan, Plan::CodecProtocol) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "malformed codec message",
                ));
            }
            if matches!(plan, Plan::Connect) {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "temporary",
                ));
            }
            Ok(ScriptBus {
                plan,
                incoming: VecDeque::new(),
                serial: 0,
                log: self.log.clone(),
                stop: self.stop.clone(),
                connections: self.connections.clone(),
            })
        }
        fn interrupter(&self, _: &ScriptBus) -> io::Result<UnixStream> {
            UnixStream::pair().map(|(socket, _)| socket)
        }
    }
    struct ScriptBus {
        plan: Plan,
        incoming: VecDeque<Message>,
        serial: u32,
        log: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        connections: Arc<Mutex<Connections>>,
    }
    impl Drop for ScriptBus {
        fn drop(&mut self) {
            if matches!(self.plan, Plan::Access(_, _, _)) {
                assert!(
                    self.connections.lock().unwrap().token.is_none(),
                    "retire before discarding the bus"
                );
            }
        }
    }
    impl Bus for ScriptBus {
        fn unique_name(&self) -> &str {
            match self.plan {
                Plan::Access(name, _, _) => name,
                _ => ":1.session",
            }
        }
        fn send(&mut self, mut message: Message) -> io::Result<u32> {
            self.serial += 1;
            message.serial = self.serial;
            self.log.lock().unwrap().push(format!(
                "{}:{:?}:{}",
                self.unique_name(),
                message.body,
                message.member.as_deref().unwrap_or("")
            ));
            let reply = match self.plan {
                Plan::Session(status, address) => {
                    let getting_address = message.addressed().1 == "GetAddress";
                    if let Some(name) = if getting_address { address } else { status } {
                        Message::error_to(&message, name, "scripted refusal")
                    } else {
                        let mut reply = Message::reply_to(&message);
                        reply.body = if getting_address {
                            vec![Value::Str("unix:path=/access".into())]
                        } else {
                            vec![Value::Variant(Box::new(Value::Bool(true)))]
                        };
                        reply
                    }
                }
                Plan::Access(_, error, _)
                    if message.addressed() == ("org.a11y.atspi.Socket", "Embed") =>
                {
                    if let Some(name) = error {
                        Message::error_to(&message, name, "scripted registration")
                    } else {
                        let mut callback = Message::call(
                            self.unique_name(),
                            CACHE,
                            "org.a11y.atspi.Cache",
                            "GetItems",
                            vec![],
                        );
                        callback.sender = Some(":1.registry".into());
                        callback.serial = 44;
                        self.incoming.push_back(callback);
                        let mut reply = Message::reply_to(&message);
                        reply.body = vec![reference(":1.registry", ROOT)];
                        reply
                    }
                }
                _ => return Ok(self.serial),
            };
            self.incoming.push_back(reply);
            Ok(self.serial)
        }
        fn wait_for_message(&mut self, _: Duration) -> io::Result<Option<Message>> {
            if let Some(message) = self.incoming.pop_front() {
                return Ok(Some(message));
            }
            match self.plan {
                Plan::Access(_, _, true) => {
                    self.stop.store(true, Ordering::Relaxed);
                    Ok(None)
                }
                _ => Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "lost connection",
                )),
            }
        }
    }
    fn script(worker: &Worker, plans: Vec<Plan>) -> (Script, Arc<Mutex<Vec<String>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        (
            Script {
                plans: plans.into(),
                log: log.clone(),
                stop: worker.stop.clone(),
                connections: worker.interrupter.clone(),
            },
            log,
        )
    }
    #[test]
    fn temporary_discovery_and_eof_reconnect_the_same_session_with_a_fresh_cache() {
        let (_session, worker, wakes) = fixture();
        let (transport, log) = script(
            &worker,
            vec![
                Plan::Connect,
                Plan::Session(None, None),
                Plan::Access(":1.old", None, false),
                Plan::Session(None, None),
                Plan::Access(":1.new", None, true),
            ],
        );
        let mut delays = Vec::new();
        let mut diagnostics = 0;
        worker
            .serve(
                Discovery::SessionBus("/session".into()),
                transport,
                |worker, delay| {
                    assert!(!worker.wanted.load(Ordering::Relaxed));
                    assert!(worker.missed.load(Ordering::Relaxed));
                    assert!(worker.interrupter.lock().unwrap().sockets.is_empty());
                    delays.push(delay);
                    if delays.len() == 1 {
                        worker.snapshot.lock().unwrap().1 = vec![window("Old button")];
                    } else if delays.len() == 2 {
                        worker.snapshot.lock().unwrap().1 = vec![window("New button")];
                    }
                    Ok(true)
                },
                &mut || diagnostics += 1,
            )
            .unwrap();
        assert_eq!(delays, vec![Duration::from_secs(5); 2]);
        assert_eq!(
            diagnostics, 2,
            "Embed ended the first outage before the EOF"
        );
        assert_eq!(wakes.load(Ordering::Relaxed), 4);
        let log = log.lock().unwrap();
        assert!(log
            .iter()
            .any(|line| line.contains(":1.old:") && line.contains("Old button")));
        assert!(log
            .iter()
            .any(|line| line.contains(":1.new:") && line.contains("New button")));
        assert_eq!(
            log.iter().filter(|line| line.ends_with(":Embed")).count(),
            2
        );
    }
    #[test]
    fn supervisor_backoff_resets_only_after_embed_and_logs_each_outage_once() {
        let (_session, worker, _) = fixture();
        let (transport, _) = script(
            &worker,
            vec![
                Plan::Connect,
                Plan::Connect,
                Plan::Session(Some("org.freedesktop.DBus.Error.NoReply"), None),
                Plan::Session(None, Some("org.freedesktop.DBus.Error.Spawn.ChildExited")),
                Plan::Session(None, None),
                Plan::Access(
                    ":1.reused",
                    Some("org.freedesktop.DBus.Error.LimitsExceeded"),
                    false,
                ),
                Plan::Session(None, None),
                Plan::Access(":1.reused", None, false),
                Plan::Connect,
            ],
        );
        let mut delays = Vec::new();
        let mut diagnostics = 0;
        worker
            .serve(
                Discovery::SessionBus("/session".into()),
                transport,
                |worker, delay| {
                    delays.push(delay.as_secs());
                    assert!(worker.interrupter.lock().unwrap().sockets.is_empty());
                    Ok(delays.len() < 7)
                },
                &mut || diagnostics += 1,
            )
            .unwrap();
        assert_eq!(delays, [5, 10, 20, 30, 30, 5, 10]);
        assert_eq!(diagnostics, 2);
    }
    #[test]
    fn named_discovery_retries_without_reading_process_environment() {
        let (_session, worker, _) = fixture();
        let (transport, log) = script(
            &worker,
            vec![Plan::Connect, Plan::Access(":1.named", None, true)],
        );
        let mut delays = Vec::new();
        worker
            .supervise(
                &Resolved::Named("unix:path=/named".into()),
                transport,
                |_, delay| {
                    delays.push(delay);
                    Ok(true)
                },
                &mut || {},
            )
            .unwrap();
        assert_eq!(delays, [Duration::from_secs(5)]);
        assert_eq!(
            log.lock()
                .unwrap()
                .iter()
                .filter(|line| line.starts_with("connect:"))
                .count(),
            2
        );
    }
    #[test]
    fn a_codec_protocol_error_reports_once_and_never_waits_for_retry() {
        let (_session, worker, _) = fixture();
        let (transport, log) = script(&worker, vec![Plan::CodecProtocol]);
        let mut diagnostics = 0;
        let error = worker
            .serve(
                Discovery::SessionBus("/session".into()),
                transport,
                |_, _| panic!("a protocol violation must not wait"),
                &mut || diagnostics += 1,
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(diagnostics, 1);
        assert_eq!(*log.lock().unwrap(), ["connect:/session"]);
    }

    #[test]
    fn permanent_refusals_and_malformed_discovery_stop_without_retry() {
        // A missing launcher ends quietly; every other refusal reports once.
        for (name, expected) in [
            ("org.freedesktop.DBus.Error.ServiceUnknown", 0),
            ("org.freedesktop.DBus.Error.AccessDenied", 1),
            ("org.freedesktop.DBus.Error.UnknownMethod", 1),
            ("org.freedesktop.DBus.Error.UnknownInterface", 1),
        ] {
            let (_session, worker, _) = fixture();
            let (transport, _) = script(&worker, vec![Plan::Session(Some(name), None)]);
            let mut diagnostics = 0;
            assert!(worker
                .serve(
                    Discovery::SessionBus("/session".into()),
                    transport,
                    |_, _| panic!("a permanent refusal never waits"),
                    &mut || diagnostics += 1
                )
                .is_err());
            assert_eq!(diagnostics, expected, "{name}");
        }
        let (_session, worker, _) = fixture();
        let (transport, _) = script(&worker, vec![]);
        assert!(worker
            .serve(
                Discovery::SessionBus("relative".into()),
                transport,
                |_, _| panic!("invalid"),
                &mut || {}
            )
            .is_err());
        assert!(!retryable(&protocol("bad protocol")));
        for name in [
            "org.freedesktop.DBus.Error.NoReply",
            "org.freedesktop.DBus.Error.Disconnected",
            "org.freedesktop.DBus.Error.LimitsExceeded",
            "org.freedesktop.DBus.Error.Spawn.ExecFailed",
        ] {
            let message = Message::error_to(
                &Message::call("bus", "/", "interface", "method", vec![]),
                name,
                "temporary",
            );
            assert!(retryable(&refused(&message, true)));
        }
    }
    fn request(token: &Arc<AtomicBool>) -> Request {
        let mut bridge = Bridge::new(":1.reused", "fixture");
        bridge.update(&[window("Press")]);
        let mut call = Message::call(
            ":1.reused",
            "/org/a11y/atspi/accessible/node_1",
            "org.a11y.atspi.Action",
            "DoAction",
            vec![Value::I32(0)],
        );
        call.serial = 17;
        call.sender = Some(":1.registry".into());
        let Reply::Action(target, action) = bridge.handle(&call) else {
            panic!("an action")
        };
        Request {
            call,
            target,
            action,
            text_revision: None,
            connection: token.clone(),
        }
    }
    #[test]
    fn queued_and_already_taken_requests_and_late_replies_expire_before_a_reused_bus() {
        let (session, worker, _) = fixture();
        session.set_wanted(true);
        let old = Arc::new(AtomicBool::new(true));
        worker.interrupter.lock().unwrap().token = Some(old.clone());
        assert!(worker.requests.try_send(request(&old)).is_ok());
        let batch = session.take().unwrap();
        assert!(worker.requests.try_send(request(&old)).is_ok());
        session.answer(request(&old), true);
        worker.interrupter.lock().unwrap().retire();
        assert!(!batch.valid());
        assert!(session.take().is_none());
        session.answer(batch, true);
        let new = Arc::new(AtomicBool::new(true));
        assert!(Replies::Scoped(&worker.replies, &new).take().is_none());
        assert!(worker.requests.try_send(request(&new)).is_ok());
        assert!(session.take().unwrap().valid());
    }
    fn query_request(token: &Arc<AtomicBool>) -> QueryRequest {
        let action = request(token);
        QueryRequest {
            call: action.call,
            target: action.target,
            query: TextQuery {
                revision: 1,
                kind: super::super::TextQueryKind::Range { start: 0, end: -1 },
            },
            connection: token.clone(),
        }
    }

    struct LifecycleBus {
        clock: std::rc::Rc<std::cell::Cell<Instant>>,
        sent: Vec<Message>,
        waits: usize,
        finish: Option<Arc<AtomicBool>>,
        late_reply: Option<(SyncSender<Answer>, Arc<AtomicBool>)>,
    }
    impl Bus for LifecycleBus {
        fn unique_name(&self) -> &str {
            ":1.reused"
        }
        fn send(&mut self, message: Message) -> io::Result<u32> {
            self.sent.push(message);
            Ok(self.sent.len() as u32)
        }
        fn wait_for_message(&mut self, _: Duration) -> io::Result<Option<Message>> {
            self.waits += 1;
            if self.waits == 1 {
                self.clock.set(self.clock.get() + STATUS_POLL);
                let mut call = Message::call(
                    self.unique_name(),
                    CACHE,
                    "org.a11y.atspi.Cache",
                    "GetItems",
                    vec![],
                );
                call.serial = 44;
                call.sender = Some(":1.reader".into());
                if let Some((replies, connection)) = self.late_reply.take() {
                    let mut message = Message::reply_to(&call);
                    message.body = vec![Value::Str("pending reply at disable".into())];
                    replies
                        .try_send(Answer {
                            message,
                            connection,
                        })
                        .ok()
                        .unwrap();
                }
                return Ok(Some(call));
            }
            if let Some(stop) = self.finish.as_ref() {
                stop.store(true, Ordering::Relaxed);
                return Ok(None);
            }
            panic!("a disabled connection must be retired before another dispatch wait")
        }
    }

    #[test]
    fn disable_retires_idle_payloads_and_collected_work_before_wake_and_reenable_is_fresh() {
        let (session, mut worker, wakes) = fixture();
        session.set_wanted(true);
        let shown = [(0, "Example", true, (640, 480))];
        assert!(session.needs_update(&shown, true));
        let old_epoch = session.activation_epoch();
        let old = Arc::new(AtomicBool::new(true));
        worker.interrupter.lock().unwrap().token = Some(old.clone());
        worker.requests.try_send(request(&old)).ok().unwrap();
        let collected_action = session.take().unwrap();
        worker.queries.try_send(query_request(&old)).ok().unwrap();
        let collected_query = session.take_query().unwrap();
        worker.requests.try_send(request(&old)).ok().unwrap();
        worker.queries.try_send(query_request(&old)).ok().unwrap();
        session.answer_query(
            query_request(&old),
            Ok(TextAnswer::Text("queued reply payload".into())),
        );
        {
            let mut snapshot = worker.snapshot.lock().unwrap();
            snapshot.1[0].text_updates.push(super::super::TextUpdate {
                control_id: "old-document".into(),
                before_revision: 1,
                revision: 2,
                changes: vec![super::super::TextChange::Insert {
                    offset: 0,
                    text: "pending delta payload".into(),
                }],
            });
            snapshot.1[0].resync.insert("old-document".into());
        }
        let held_snapshot = worker.snapshot.clone();
        let pending = worker.pending.clone();
        let previous = old.clone();
        let notified = wakes.clone();
        worker.wake = Arc::new(move || {
            assert!(!previous.load(Ordering::Acquire));
            assert!(held_snapshot.lock().unwrap().1.is_empty());
            assert!(pending.requests.lock().unwrap().try_recv().is_err());
            assert!(pending.queries.lock().unwrap().try_recv().is_err());
            notified.fetch_add(1, Ordering::Relaxed);
        });
        let start = crate::clock::behaviour();
        let clock = std::rc::Rc::new(std::cell::Cell::new(start));
        let mut bus = LifecycleBus {
            clock: clock.clone(),
            sent: vec![],
            waits: 0,
            finish: None,
            late_reply: Some((session.replies.clone(), old.clone())),
        };
        let mut following = Following {
            wanted: &worker.wanted,
            next: start + STATUS_POLL,
        };
        let mut now = || clock.get();
        serve_connection(
            &worker.application,
            &worker.snapshot,
            &worker.requests,
            Some(&worker.queries),
            Replies::Scoped(&worker.replies, &old),
            &worker.stop,
            &mut bus,
            Some(&worker.wake),
            None,
            Some((&mut following, &mut || Ok(false))),
            &old,
            &mut || {},
            &mut || worker.retire_scope(),
            &mut now,
        )
        .unwrap();
        assert_eq!(bus.waits, 1);
        assert_eq!(
            wakes.load(Ordering::Relaxed),
            1,
            "idle disable wakes the owner exactly once"
        );
        assert!(!collected_action.valid());
        assert!(!collected_query.valid());
        assert!(worker.replies.try_recv().is_err());
        assert!(session.take().is_none());
        assert!(session.take_query().is_none());
        assert!(session.window_snapshot(0).is_none());
        session.update(vec![window("disabled description must be discarded")]);
        assert!(session.snapshot.lock().unwrap().1.is_empty());
        // Re-enable can occur before the owner samples disabled. Neither a
        // late old answer nor a description collected in the old epoch returns.
        let fresh = Arc::new(AtomicBool::new(true));
        worker.interrupter.lock().unwrap().token = Some(fresh.clone());
        following.heard(true, None);
        session.answer(collected_action, true);
        session.answer_query(collected_query, Ok(TextAnswer::Text("late answer".into())));
        session.update(vec![window("old in-flight description")]);
        assert!(session.snapshot.lock().unwrap().1.is_empty());
        assert!(!session.needs_update_in_activation(old_epoch, &shown, true));
        assert!(
            session.needs_update(&shown, false),
            "fresh activation resyncs an idle owner"
        );
        session.update(vec![window("Fresh owner")]);
        let mut bus = LifecycleBus {
            clock: clock.clone(),
            sent: vec![],
            waits: 0,
            finish: Some(worker.stop.clone()),
            late_reply: None,
        };
        serve_connection(
            &worker.application,
            &worker.snapshot,
            &worker.requests,
            Some(&worker.queries),
            Replies::Scoped(&worker.replies, &fresh),
            &worker.stop,
            &mut bus,
            None,
            None,
            None,
            &fresh,
            &mut || {},
            &mut || worker.retire_scope(),
            &mut now,
        )
        .unwrap();
        let published = format!("{:?}", bus.sent);
        assert!(published.contains("Fresh owner"));
        for old in [
            "Old button",
            "pending delta payload",
            "queued reply payload",
            "pending reply at disable",
            "late answer",
            "old in-flight description",
        ] {
            assert!(
                !published.contains(old),
                "old scope payload cannot return: {old}"
            );
        }
        assert!(!Arc::ptr_eq(&old, &fresh));
    }

    #[test]
    fn shutdown_during_backoff_or_socket_publication_cannot_connect_again() {
        let (session, worker, _) = fixture();
        let (transport, log) = script(&worker, vec![Plan::Connect]);
        worker
            .serve(
                Discovery::SessionBus("/session".into()),
                transport,
                |worker, _| {
                    session.stop();
                    assert!(worker.stop.load(Ordering::Relaxed));
                    Ok(false)
                },
                &mut || {},
            )
            .unwrap();
        assert_eq!(log.lock().unwrap().len(), 1);
        let (session, worker, _) = fixture();
        let (transport, _) = script(&worker, vec![]);
        let bus = ScriptBus {
            plan: Plan::Session(None, None),
            incoming: VecDeque::new(),
            serial: 0,
            log: Arc::new(Mutex::new(Vec::new())),
            stop: worker.stop.clone(),
            connections: worker.interrupter.clone(),
        };
        assert!(worker.interruptible(&transport, Some(&bus)).unwrap());
        assert_eq!(worker.interrupter.lock().unwrap().sockets.len(), 1);
        session.stop();
        assert!(worker.interrupter.lock().unwrap().sockets.is_empty());
        assert!(!worker.interruptible(&transport, Some(&bus)).unwrap());
        assert!(!worker.retry_wait(Duration::from_secs(30)).unwrap());
        assert!(worker.interrupter.lock().unwrap().sockets.is_empty());
    }

    #[test]
    fn serve_connection_with_worker_wake_waits_without_polling_and_wakes_on_updates() {
        struct WakeObservingBus {
            observed_waits: Vec<Option<Duration>>,
            stop: Arc<AtomicBool>,
        }
        impl Bus for WakeObservingBus {
            fn unique_name(&self) -> &str {
                ":1.wake"
            }
            fn send(&mut self, _: Message) -> io::Result<u32> {
                Ok(1)
            }
            fn wait_for_message(&mut self, _: Duration) -> io::Result<Option<Message>> {
                panic!("wait_for_message_or_wake must be called directly")
            }
            fn wait_for_message_or_wake(
                &mut self,
                wait: Option<Duration>,
                wake: Option<BorrowedFd<'_>>,
            ) -> io::Result<Option<Message>> {
                assert!(wake.is_some(), "worker wake descriptor must be passed");
                self.observed_waits.push(wait);
                self.stop.store(true, Ordering::Relaxed);
                Ok(None)
            }
        }

        let (_session, worker, _) = fixture();
        let worker_wake = WorkerWake::new().unwrap();
        let token = Arc::new(AtomicBool::new(true));
        let mut bus = WakeObservingBus {
            observed_waits: Vec::new(),
            stop: worker.stop.clone(),
        };
        let mut now = crate::clock::behaviour;
        serve_connection(
            &worker.application,
            &worker.snapshot,
            &worker.requests,
            Some(&worker.queries),
            Replies::Scoped(&worker.replies, &token),
            &worker.stop,
            &mut bus,
            None,
            Some(&worker_wake),
            None,
            &token,
            &mut || {},
            &mut || {},
            &mut now,
        )
        .unwrap();
        assert_eq!(
            bus.observed_waits,
            vec![None],
            "serving without session polling waits indefinitely on the bus and worker wake"
        );
    }
}
