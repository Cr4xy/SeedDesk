//! Authenticated per-store clock transport. Only the background owner writes.
use crate::clock::{self, Clock, Receipt, Request, Snapshot};
use crate::store::{Reading, Store, HALF_LOCK, TRAY_LOCK};
use seeddesk_app_services::user_service_socket;
use seeddesk_app_window::{notifications, tray};
use seeddesk_wait as wait;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CHUNK: usize = 64 * 1024;
#[derive(Debug, Serialize, Deserialize)]
enum Incoming {
    Hello(u32),
    Command(Request),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reply {
    pub snapshot: Snapshot,
    pub receipt: Option<Receipt>,
}
#[derive(Debug)]
pub enum Event {
    State(Box<Reply>),
    Unavailable(String),
    Divider {
        memory: seeddesk_app_widgets::split_pane::Memory,
        chosen: Option<i32>,
    },
}

/// One frame, read incrementally with checked lengths and fallible allocation.
/// At most one request frame is retained per connection. Large names and
/// snapshots have no fixed content limit; each ready pass moves one chunk.
#[derive(Default)]
struct Reader {
    header: [u8; 8],
    used: usize,
    bytes: Vec<u8>,
    length: Option<usize>,
}
impl Reader {
    fn read<T: for<'a> Deserialize<'a>>(
        &mut self,
        stream: &mut impl Read,
    ) -> io::Result<Option<T>> {
        if self.used < 8 {
            match stream.read(&mut self.header[self.used..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "The clock connection closed.",
                    ))
                }
                Ok(count) => self.used += count,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    return Ok(None)
                }
                Err(error) => return Err(error),
            }
            if self.used < 8 {
                return Ok(None);
            }
            let length = usize::try_from(u64::from_le_bytes(self.header))
                .ok()
                .filter(|length| *length > 0 && *length <= isize::MAX as usize)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "The clock message length is not representable.",
                    )
                })?;
            self.length = Some(length);
        }
        let length = self.length.expect("a complete header");
        let wanted = (length - self.bytes.len()).min(CHUNK);
        self.bytes
            .try_reserve(wanted)
            .map_err(|_| io::Error::other("There is not enough memory for the clock message."))?;
        let mut chunk = [0; CHUNK];
        match stream.read(&mut chunk[..wanted]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "The clock connection closed.",
                ))
            }
            Ok(count) => self.bytes.extend_from_slice(&chunk[..count]),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(None)
            }
            Err(error) => return Err(error),
        }
        if self.bytes.len() != length {
            return Ok(None);
        }
        let answer = serde_json::from_slice(&self.bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        self.bytes.clear();
        self.bytes.shrink_to_fit();
        self.used = 0;
        self.length = None;
        Ok(Some(answer))
    }
}
struct Output {
    bytes: Vec<u8>,
    at: usize,
}
impl Output {
    fn new(value: &impl Serialize) -> io::Result<Self> {
        let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
        let length = u64::try_from(bytes.len()).map_err(io::Error::other)?;
        let mut framed = Vec::new();
        framed
            .try_reserve(
                bytes
                    .len()
                    .checked_add(8)
                    .ok_or_else(|| io::Error::other("The clock message is too large."))?,
            )
            .map_err(|_| io::Error::other("There is not enough memory for the clock reply."))?;
        framed.extend_from_slice(&length.to_le_bytes());
        framed.extend_from_slice(&bytes);
        Ok(Self {
            bytes: framed,
            at: 0,
        })
    }
    fn write(&mut self, stream: &mut impl Write) -> io::Result<bool> {
        let end = self.bytes.len().min(self.at.saturating_add(CHUNK));
        match stream.write(&self.bytes[self.at..end]) {
            Ok(0) => Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "The clock connection closed.",
            )),
            Ok(count) => {
                self.at += count;
                Ok(self.at == self.bytes.len())
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }
}
struct Peer {
    stream: UnixStream,
    reader: Reader,
    output: Option<Output>,
    refresh: bool,
    receipt: Option<Receipt>,
    view: u64,
    subscribed: bool,
}
impl Peer {
    fn pass(&mut self, clock: &mut Clock) -> io::Result<bool> {
        let mut subscribed_now = false;
        if self.receipt.is_none() {
            match self.reader.read::<Incoming>(&mut self.stream)? {
                Some(Incoming::Hello(protocol))
                    if !self.subscribed && protocol == clock::PROTOCOL =>
                {
                    self.subscribed = true;
                    self.refresh = true;
                    clock.views += 1;
                    subscribed_now = true;
                }
                Some(Incoming::Command(request)) if self.subscribed => {
                    let receipt = clock.apply(self.view, request);
                    self.receipt = Some(receipt);
                    self.refresh = true;
                }
                Some(_) => return Err(io::Error::other("The clock request is unavailable.")),
                None => {}
            }
        }
        if self.output.is_none() && self.refresh {
            self.output = Some(Output::new(&Reply {
                snapshot: clock.snapshot(),
                receipt: self.receipt.take(),
            })?);
            self.refresh = false;
        }
        if let Some(output) = &mut self.output {
            if output.write(&mut self.stream)? {
                self.output = None;
            }
        }
        Ok(subscribed_now)
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

/// The view owns its endpoint and cancellation, never the service's lifetime.
enum ClientMessage {
    Command(Request),
    Reconnect,
}
pub struct Client {
    requests: wait::Sender<ClientMessage>,
    stopped: Arc<wait::Flag>,
    socket: Arc<Mutex<Option<UnixStream>>>,
}
impl Client {
    pub fn start(
        store: Store,
        mut events: impl FnMut(Event) -> bool + Send + 'static,
    ) -> io::Result<Self> {
        let (requests, received) = wait::sync_channel(1)?;
        let stopped = Arc::new(wait::Flag::new()?);
        let socket = Arc::new(Mutex::new(None));
        let stop = stopped.clone();
        let endpoint = socket.clone();
        std::thread::Builder::new().name("stopwatch-view".into()).spawn(move || {
            if let Some(memory) = seeddesk_app_widgets::split_pane::Memory::of_session("seeddesk-stopwatch") {
                let chosen = memory.recall("laps");
                if !events(Event::Divider { memory, chosen }) { return; }
            }
            loop {
                let result = client_loop(store.clone(), &received, &stop, &endpoint, &mut events);
                if let Some(stream) = endpoint.lock().unwrap_or_else(|error| error.into_inner()).take() { let _ = stream.shutdown(std::net::Shutdown::Both); }
                if stop.is_raised() { break; }
                if matches!(result, Ok(ClientEnd::Reconnect)) { continue; }
                if let Err(reason) = result { if !events(Event::Unavailable(reason.to_string())) { break; } }
                loop {
                    if wait::first_ready(&[(stop.as_fd(), wait::Interest::Readable), (received.as_fd(), wait::Interest::Readable)], &wait::Forever).is_err() || stop.is_raised() { return; }
                    match received.try_recv() {
                        Ok(ClientMessage::Reconnect) => break,
                        Ok(ClientMessage::Command(_)) => { events(Event::Unavailable("The clock connection was lost. The action may have reached it. Refresh its state before choosing another action.".into())); },
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                        Err(std::sync::mpsc::TryRecvError::Empty) => {},
                    }
                }
            }
        })?;
        Ok(Self {
            requests,
            stopped,
            socket,
        })
    }
    pub fn reconnect(&self) -> Result<(), String> {
        self.requests
            .try_send(ClientMessage::Reconnect)
            .map_err(|_| "The clock refresh is already pending.".into())
    }
    pub fn send(&self, request: Request) -> Result<(), String> {
        self.requests
            .try_send(ClientMessage::Command(request))
            .map_err(|_| {
                "The clock is busy or unavailable. Check its state before choosing another action."
                    .into()
            })
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.stopped.raise();
        if let Some(stream) = self
            .socket
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}
fn connect(store: &Store) -> io::Result<UnixStream> {
    let reach = |address: &std::os::unix::net::SocketAddr| {
        user_service_socket::connect(
            address,
            rustix::process::getuid().as_raw(),
            Duration::from_secs(5),
            || Duration::ZERO,
        )
    };
    store.with_service_address(reach)
}
#[derive(Debug, PartialEq, Eq)]
enum ClientEnd {
    Stopped,
    Reconnect,
}
fn client_loop(
    store: Store,
    requests: &wait::Receiver<ClientMessage>,
    stop: &wait::Flag,
    endpoint: &Mutex<Option<UnixStream>>,
    events: &mut impl FnMut(Event) -> bool,
) -> io::Result<ClientEnd> {
    let stream = match connect(&store) {
        Ok(stream) => stream,
        Err(_) => {
            if store.is_held(HALF_LOCK).unwrap_or(true) {
                return Err(io::Error::other("The running Stopwatch background component is unavailable or cannot serve this version. Retry refreshes the connection. If it is an older component, use Restart SeedDesk in the title bar after the update lands."));
            }
            let mut command = std::process::Command::new(std::env::current_exe()?);
            command
                .arg(seeddesk_app_window::shell::launch::BACKGROUND)
                .env("SEEDDESK_STOPWATCH_READY", "1");
            let ready = seeddesk_app_storage::child::start_service(command, stop)?;
            if stop.is_raised() {
                return Ok(ClientEnd::Stopped);
            }
            connect(&store).map_err(|error| {
                io::Error::other(format!(
                    "The clock owner could not connect{}: {error}",
                    if ready {
                        " after starting"
                    } else {
                        " (another owner may already be starting)"
                    }
                ))
            })?
        }
    };
    client_connection(stream, requests, stop, endpoint, events)
}
fn client_connection(
    mut stream: UnixStream,
    requests: &wait::Receiver<ClientMessage>,
    stop: &wait::Flag,
    endpoint: &Mutex<Option<UnixStream>>,
    events: &mut impl FnMut(Event) -> bool,
) -> io::Result<ClientEnd> {
    stream.set_nonblocking(true)?;
    *endpoint.lock().unwrap_or_else(|error| error.into_inner()) = Some(stream.try_clone()?);
    let mut reader = Reader::default();
    let mut output = Some(Output::new(&Incoming::Hello(clock::PROTOCOL))?);
    loop {
        let ready = {
            let mut fds = vec![
                (stop.as_fd(), wait::Interest::Readable),
                (stream.as_fd(), wait::Interest::Readable),
            ];
            if output.is_none() {
                fds.push((requests.as_fd(), wait::Interest::Readable));
            } else {
                fds.push((stream.as_fd(), wait::Interest::Writable));
            }
            wait::first_ready(&fds, &wait::Forever)?
        };
        match ready {
            Some(0) => return Ok(ClientEnd::Stopped),
            Some(1) => {
                if let Some(reply) = reader.read::<Reply>(&mut stream)? {
                    if !events(Event::State(Box::new(reply))) {
                        return Ok(ClientEnd::Stopped);
                    }
                }
            }
            Some(2) if output.is_none() => match requests.try_recv() {
                Ok(ClientMessage::Command(request)) => {
                    output = Some(Output::new(&Incoming::Command(request))?)
                }
                Ok(ClientMessage::Reconnect) => return Ok(ClientEnd::Reconnect),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(ClientEnd::Stopped),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            },
            Some(2)
                if output
                    .as_mut()
                    .expect("pending output")
                    .write(&mut stream)? =>
            {
                output = None;
            }
            _ => {}
        }
    }
}

struct Saved {
    revision: u64,
    result: Result<(), String>,
}

/// The clocks as the derived displays show them: the lock-screen card and
/// the warning list, written from one snapshot.
struct Publication {
    session: Arc<crate::model::Session>,
    views: usize,
    trouble: crate::warn::Trouble,
}

struct Backoff {
    first: Duration,
    limit: Duration,
    delay: Duration,
    due: Option<Instant>,
}
impl Backoff {
    fn new(first: Duration, limit: Duration) -> Self {
        Self {
            first,
            limit,
            delay: first,
            due: None,
        }
    }
    fn failed(&mut self, now: Instant) {
        self.due = Some(now + self.delay);
        self.delay = (self.delay * 2).min(self.limit);
    }
    fn reset(&mut self) {
        self.delay = self.first;
        self.due = None;
    }
    fn waiting(&self) -> bool {
        self.due.is_some()
    }
    fn take_due(&mut self, now: Instant) -> bool {
        let due = self.due.is_some_and(|due| due <= now);
        if due {
            self.due = None;
        }
        due
    }
    fn wait(&self, now: Instant) -> Option<Duration> {
        self.due.map(|due| due.saturating_duration_since(now))
    }
}

fn follow_failed_save(clock: &mut Clock, backoff: &mut Backoff, now: Instant) {
    if clock.failure.is_none() {
        backoff.reset();
    } else if clock.awaiting_retry() {
        if !backoff.waiting() {
            backoff.failed(now);
        } else if backoff.take_due(now) {
            clock.retry_failed_save();
        }
    }
}

/// Drop signals stop without joining so stalled I/O cannot block the owner.
struct Lane<T> {
    pending: Arc<Mutex<Option<T>>>,
    wake: Arc<wait::Wake>,
    stop: Arc<wait::Flag>,
}
impl<T: Send + 'static> Lane<T> {
    fn start(name: &str, mut work: impl FnMut(T) + Send + 'static) -> io::Result<Self> {
        let pending = Arc::new(Mutex::new(None::<T>));
        let wake = Arc::new(wait::Wake::new()?);
        let stop = Arc::new(wait::Flag::new()?);
        let (waiting, woken, stopped) = (pending.clone(), wake.clone(), stop.clone());
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || loop {
                let inputs = [
                    (stopped.as_fd(), wait::Interest::Readable),
                    (woken.as_fd(), wait::Interest::Readable),
                ];
                if wait::first_ready(&inputs, &wait::Forever).is_err() || stopped.is_raised() {
                    return;
                }
                // Cleared before the slot is read, so an offer made after
                // this point wakes the next pass rather than being missed.
                let _ = woken.clear();
                let next = waiting
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(item) = next {
                    work(item);
                }
            })?;
        Ok(Self {
            pending,
            wake,
            stop,
        })
    }
    /// Hand over the newest item, replacing one still waiting.
    fn offer(&self, item: T) {
        *self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(item);
        let _ = self.wake.wake();
    }
}
impl<T> Drop for Lane<T> {
    fn drop(&mut self) {
        self.stop.raise();
    }
}

/// The lane that writes the clocks themselves. It answers each save as soon
/// as the session file is written or refused, and nothing it does waits for
/// the derived displays.
fn save_lane(store: Store, finished: wait::Sender<Saved>) -> io::Result<Lane<clock::Save>> {
    Lane::start("stopwatch-save", move |save: clock::Save| {
        let result = store.save_session(&save.session);
        let _ = finished.send(Saved {
            revision: save.revision,
            result,
        });
    })
}

fn read_lane(store: Store, read: wait::Sender<Reading>) -> io::Result<Lane<()>> {
    Lane::start("stopwatch-read", move |()| {
        let _ = read.send(store.read());
    })
}

/// The owner's lanes. Any may fail to start; the clocks go on regardless,
/// and a lane is started again only when it is next needed and no worker of
/// its kind is alive, so a stuck worker is never replaced.
struct Persistence {
    store: Store,
    home: std::path::PathBuf,
    saved: wait::Sender<Saved>,
    read: wait::Sender<Reading>,
    saves: Option<Lane<clock::Save>>,
    reads: Option<Lane<()>>,
    publications: Option<Lane<Publication>>,
    /// Set by the publication worker when a display could not be written.
    unpublished: Arc<std::sync::atomic::AtomicBool>,
    start_saves: fn(Store, wait::Sender<Saved>) -> io::Result<Lane<clock::Save>>,
}
impl Persistence {
    fn new(
        store: Store,
        home: std::path::PathBuf,
        saved: wait::Sender<Saved>,
        read: wait::Sender<Reading>,
    ) -> Self {
        Self {
            store,
            home,
            saved,
            read,
            saves: None,
            reads: None,
            publications: None,
            unpublished: Arc::default(),
            start_saves: save_lane,
        }
    }
    /// Read the clocks again on their worker, answering whether a read is
    /// under way. One that cannot start counts as a failed read.
    fn read(&mut self) -> bool {
        if self.reads.is_none() {
            match read_lane(self.store.clone(), self.read.clone()) {
                Ok(lane) => self.reads = Some(lane),
                Err(error) => {
                    eprintln!("stopwatch: the clocks could not be read again: {error}");
                    return false;
                }
            }
        }
        if let Some(lane) = &self.reads {
            lane.offer(());
        }
        true
    }
    /// Whether a display could not be written since this was last asked. The
    /// owner writes it again on its next pass, which it makes anyway.
    fn take_unpublished(&self) -> bool {
        self.unpublished
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }
    /// Hand a save to its worker, answering whether it is under way. When no
    /// worker can be started the save fails at once, visibly and with the
    /// clock's ordinary Retry, and the clocks keep running.
    fn save(&mut self, clock: &mut Clock, save: clock::Save) -> bool {
        if self.saves.is_none() {
            match (self.start_saves)(self.store.clone(), self.saved.clone()) {
                Ok(lane) => self.saves = Some(lane),
                Err(error) => {
                    clock.saved(
                        save.revision,
                        Err(format!("The clock save could not start: {error}")),
                    );
                    return false;
                }
            }
        }
        if let Some(lane) = &self.saves {
            lane.offer(save);
        }
        true
    }
    /// Hand the newest display to its worker; without one the displays wait
    /// for the next change, and the clocks are unaffected.
    fn publish(&mut self, publication: Publication) {
        if self.publications.is_none() {
            match publication_lane(
                self.store.clone(),
                self.home.clone(),
                self.unpublished.clone(),
            ) {
                Ok(lane) => self.publications = Some(lane),
                Err(error) => {
                    eprintln!("stopwatch: the lock-screen display could not start: {error}");
                    return;
                }
            }
        }
        if let Some(lane) = &self.publications {
            lane.offer(publication);
        }
    }
}

/// Separate from save_lane so home-directory storage stalls cannot block clock saves.
fn publication_lane(
    store: Store,
    home: std::path::PathBuf,
    unpublished: Arc<std::sync::atomic::AtomicBool>,
) -> io::Result<Lane<Publication>> {
    Lane::start("stopwatch-publish", move |publication: Publication| {
        if !write_displays(&store, &home, &publication) {
            unpublished.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    })
}

fn write_displays(store: &Store, home: &std::path::Path, publication: &Publication) -> bool {
    let card = store.publish_lock_card(&publication.session);
    let warnings = crate::warn::publish(
        home,
        &publication.session,
        publication.views != 0,
        &seeddesk_app_services::localtime::TimeZone::local(),
        &publication.trouble,
    );
    if let Err(reason) = &warnings {
        eprintln!("stopwatch: could not update the warning list: {reason}");
    }
    card && warnings.is_ok()
}
enum DesktopEvent {
    Notification(notifications::Event),
    Tray(tray::Event),
}

/// Keep desktop client callbacks alive unless the owner channel is `Disconnected`; a temporary
/// `Full` burst drops one event instead of severing future notification and menu input.
fn still_listening<T>(sent: &Result<(), std::sync::mpsc::TrySendError<T>>) -> bool {
    !matches!(sent, Err(std::sync::mpsc::TrySendError::Disconnected(_)))
}

fn next_owner_wait(
    session: &crate::model::Session,
    moment: u64,
    now: Instant,
    beat: Instant,
) -> Duration {
    let beat = beat.saturating_duration_since(now);
    session
        .countdowns
        .iter()
        .filter_map(|timer| timer.countdown.ends_at())
        .min()
        .map_or(beat, |ends| {
            beat.min(Duration::from_millis(ends.saturating_sub(moment)))
        })
}

fn settle_and_notify(clock: &mut Clock, watch: &mut crate::background::Watch, now: u64) {
    let mut finished = clock.take_finished();
    for timer in clock.settle(now) {
        let index = clock
            .timers
            .iter()
            .position(|id| *id == timer)
            .expect("a completed countdown");
        finished.push(clock::Finished {
            timer,
            completed: clock.session.countdowns[index].clone(),
        });
    }
    watch.owner_completions(&finished, clock.ringing && !clock.session.muted);
}

/// Take what reading the clocks came to. Clocks that could not be read just
/// now are read again when the backoff is due, and nothing is saved over
/// them meanwhile.
fn took_reading(clock: &mut Clock, backoff: &mut Backoff, reading: Reading, now: Instant) {
    match reading {
        Reading::Read(session) => {
            backoff.reset();
            clock.adopt_read(session);
        }
        Reading::Unusable(reason) => {
            backoff.reset();
            clock.unread = None;
            clock.warning = Some(reason);
        }
        Reading::NotYet(reason) => {
            backoff.failed(now);
            clock.unread = Some(reason);
        }
    }
}

pub fn run() -> Result<(), String> {
    let store = Store::open_default()?;
    let Some(_half) = store.claim(HALF_LOCK)? else {
        return Ok(());
    };
    let home = crate::background::session_home()
        .ok_or_else(|| "This session has no home directory for the clock.".to_owned())?;
    let listener = store.listen().map_err(|error| error.to_string())?;
    listener
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    let reading = store.read();
    let mut epoch = [0; 8];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut epoch))
        .map_err(|error| error.to_string())?;
    let epoch = u64::from_ne_bytes(epoch);
    let mut clock = Clock::new(crate::model::Session::default(), epoch);
    let mut read_backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(60));
    let mut save_backoff = Backoff::new(Duration::from_secs(2), Duration::from_secs(60));
    took_reading(&mut clock, &mut read_backoff, reading, Instant::now());
    let (saved, saves) = wait::sync_channel::<Saved>(1).map_err(|error| error.to_string())?;
    let (read, reads) = wait::sync_channel::<Reading>(1).map_err(|error| error.to_string())?;
    let mut persistence = Persistence::new(store.clone(), home.clone(), saved, read);
    let mut reading = false;
    let (events, received) =
        wait::sync_channel::<DesktopEvent>(64).map_err(|error| error.to_string())?;
    let mut watch = crate::background::Watch::new(
        store.clone(),
        home.clone(),
        seeddesk_app_services::localtime::TimeZone::local(),
    );
    // The sound settings are read on their own worker from now on, so the
    // first ring finds them ready, and no ring reads them on this thread.
    watch.start_sound();
    let notes = events.clone();
    watch.notifications = Some(notifications::Client::new("Stopwatch", move |event| {
        still_listening(&notes.try_send(DesktopEvent::Notification(event)))
    }));
    let mut peers: Vec<Peer> = Vec::new();
    let mut next_view: u64 = 1;
    let mut item: Option<tray::Item> = None;
    let mut tray_claim = None;
    let mut tray_menu = crate::desktop::TrayMenu::new();
    let mut saving = false;
    let mut display_dirty = true;
    let mut published_trouble = crate::warn::Trouble::default();
    let mut next_beat = Instant::now();
    // The locale watcher and its reader wake this poll set like the other
    // owner inputs; an idle clock has no recurring locale read.
    let mut locale_events = seeddesk_app_window::shell::calloop::EventLoop::<()>::try_new()
        .map_err(|error| error.to_string())?;
    let mut regional =
        seeddesk_app_services::regional::Session::on_loop(Instant::now(), &locale_events.handle());
    if std::env::var_os("SEEDDESK_STOPWATCH_READY").is_some() {
        std::io::stdout()
            .write_all(&[1])
            .and_then(|()| std::io::stdout().flush())
            .map_err(|error| error.to_string())?;
    }
    loop {
        locale_events
            .dispatch(Some(Duration::ZERO), &mut ())
            .map_err(|error| error.to_string())?;
        let locale_changed = regional.poll(Instant::now());
        display_dirty |= locale_changed;
        if locale_changed {
            watch.language_changed();
        }
        let previous = (
            clock.revision,
            clock.saved_revision,
            clock.ringing,
            (
                clock.failure.clone(),
                clock.unread.clone(),
                clock.warning.clone(),
            ),
            clock.saving(),
        );
        while let Ok(done) = saves.try_recv() {
            saving = false;
            clock.saved(done.revision, done.result);
        }
        while let Ok(answer) = reads.try_recv() {
            reading = false;
            took_reading(&mut clock, &mut read_backoff, answer, Instant::now());
        }
        while let Ok(event) = received.try_recv() {
            let operation = match event {
                DesktopEvent::Tray(tray::Event::Menu(id)) => match tray_menu.action(id) {
                    Some(crate::desktop::TrayAction::ToggleChime) => {
                        clock::Operation::SetChime(clock.session.muted)
                    }
                    Some(crate::desktop::TrayAction::Silence) => clock::Operation::Silence,
                    Some(crate::desktop::TrayAction::StopStopwatch) => clock::Operation::Stop,
                    Some(crate::desktop::TrayAction::HoldTimer(timer)) => {
                        clock::Operation::Hold(timer)
                    }
                    Some(crate::desktop::TrayAction::ResumeTimer(timer)) => {
                        clock::Operation::Resume(timer)
                    }
                    Some(crate::desktop::TrayAction::ExtendRunning(timer)) => {
                        let still_active = clock
                            .timers
                            .iter()
                            .position(|held| *held == timer)
                            .is_some_and(|index| {
                                matches!(
                                    clock.session.countdowns[index].countdown,
                                    crate::model::Countdown::Running(_)
                                        | crate::model::Countdown::Held(_)
                                )
                            });
                        if !still_active {
                            continue;
                        }
                        clock::Operation::Extend {
                            timer,
                            extra: crate::app::EXTENSION,
                        }
                    }
                    Some(crate::desktop::TrayAction::ExtendRinging { timer, at }) => {
                        clock::Operation::ExtendOccurrence {
                            timer,
                            at,
                            extra: crate::app::EXTENSION,
                        }
                    }
                    Some(crate::desktop::TrayAction::RestartRinging { timer, at }) => {
                        clock::Operation::RestartOccurrence { timer, at }
                    }
                    None => continue,
                },
                DesktopEvent::Tray(tray::Event::Activate) => clock::Operation::Silence,
                DesktopEvent::Notification(notifications::Event::Action { slot, key }) => {
                    if let Some(client) = &watch.notifications {
                        let _ = client.close(slot.clone());
                    }
                    match key.as_str() {
                        "silence" => {
                            watch.forget_notification(&slot);
                            clock::Operation::Silence
                        }
                        "extend" => {
                            let Some((timer, at)) = watch.take_notification_target(&slot) else {
                                continue;
                            };
                            clock::Operation::ExtendOccurrence {
                                timer,
                                at,
                                extra: crate::app::EXTENSION,
                            }
                        }
                        "restart" => {
                            let Some((timer, at)) = watch.take_notification_target(&slot) else {
                                continue;
                            };
                            clock::Operation::RestartOccurrence { timer, at }
                        }
                        _ => continue,
                    }
                }
                DesktopEvent::Notification(notifications::Event::Closed { slot, .. }) => {
                    watch.forget_notification(&slot);
                    continue;
                }
                DesktopEvent::Notification(notifications::Event::Undelivered { slot, reason }) => {
                    clock.warning = Some(crate::locale::message(
                        "A finished countdown could not be announced. Its notification could not be shown: {reason}",
                        &[("reason", &reason)],
                    ));
                    watch.undelivered_note(slot, reason);
                    continue;
                }
                _ => continue,
            };
            clock.apply(
                0,
                Request {
                    protocol: clock::PROTOCOL,
                    epoch,
                    identity: 0,
                    moment: crate::background::now(),
                    operation,
                },
            );
        }
        // One bounded pass per peer keeps a slow large subscriber from
        // monopolising the other clocks. Replies coalesce behind one marker.
        let mut index = 0;
        while index < peers.len() {
            let peer = &mut peers[index];
            let failed = match peer.pass(&mut clock) {
                Ok(subscribed_now) => {
                    display_dirty |= subscribed_now;
                    false
                }
                Err(_) => true,
            };
            if failed {
                if peer.subscribed {
                    clock.views = clock.views.saturating_sub(1);
                    display_dirty = true;
                }
                peers.remove(index);
            } else {
                index += 1;
            }
        }
        for _ in 0..32 {
            match listener.accept() {
                Ok((stream, _)) => {
                    let authenticated = rustix::net::sockopt::socket_peercred(&stream)
                        .is_ok_and(|credentials| credentials.uid == rustix::process::getuid());
                    if !authenticated {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        continue;
                    }
                    stream
                        .set_nonblocking(true)
                        .map_err(|error| error.to_string())?;
                    peers.push(Peer {
                        stream,
                        reader: Reader::default(),
                        output: None,
                        refresh: false,
                        receipt: None,
                        view: next_view,
                        subscribed: false,
                    });
                    next_view = next_view
                        .checked_add(1)
                        .ok_or_else(|| "Clock view identities are exhausted.".to_owned())?;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(error.to_string()),
            }
        }
        let instant = Instant::now();
        if clock.take_retry() {
            save_backoff.reset();
            read_backoff.reset();
            if clock.unread.is_some() {
                read_backoff.due = Some(instant);
            }
        }
        if clock.unread.is_some() && !reading && read_backoff.take_due(instant) {
            reading = persistence.read();
            if !reading {
                read_backoff.failed(instant);
            }
        }
        follow_failed_save(&mut clock, &mut save_backoff, instant);
        let now = crate::background::now();
        settle_and_notify(&mut clock, &mut watch, now);
        clock.ringing = watch.owner_follow(&clock.session, clock.ringing);
        let semantic_changed = clock.revision != previous.0;
        let trouble = crate::warn::Trouble {
            unread: clock.unread.clone(),
            unsaved: clock.failure.clone(),
            unnotified: watch.undelivered().map(str::to_owned),
        };
        display_dirty |=
            semantic_changed || trouble != published_trouble || persistence.take_unpublished();
        let save = if saving { None } else { clock.begin_save() };
        if display_dirty {
            published_trouble = trouble.clone();
            persistence.publish(Publication {
                session: save.as_ref().map_or_else(
                    || Arc::new(clock.session.clone()),
                    |save| save.session.clone(),
                ),
                views: clock.views,
                trouble,
            });
            display_dirty = false;
        }
        if let Some(save) = save {
            saving = persistence.save(&mut clock, save);
        }
        if (
            clock.revision,
            clock.saved_revision,
            clock.ringing,
            (
                clock.failure.clone(),
                clock.unread.clone(),
                clock.warning.clone(),
            ),
            clock.saving(),
        ) != previous
        {
            for peer in &mut peers {
                if peer.subscribed {
                    peer.refresh = true;
                }
            }
        }
        // A ring still waiting for its sound wakes this loop through the sound
        // worker's descriptor; only a ring actually playing needs the beat.
        let active = clock.session.is_counting() || watch.needs_playback_poll();
        if Instant::now() >= next_beat || semantic_changed || locale_changed {
            match crate::desktop::state_with_menu(
                &clock.session,
                &clock.timers,
                now,
                &mut tray_menu,
            ) {
                Some(state) => {
                    if let Some(item) = &item {
                        item.update(state);
                    } else if let Ok(Some(claim)) = store.claim(TRAY_LOCK) {
                        tray_claim = Some(claim);
                        let events = events.clone();
                        item = Some(tray::Item::new(state, move |event| {
                            still_listening(&events.try_send(DesktopEvent::Tray(event)))
                        }));
                    }
                }
                None => {
                    item = None;
                    tray_claim = None;
                    tray_menu = crate::desktop::TrayMenu::new();
                }
            }
            next_beat = Instant::now() + Duration::from_secs(1);
        }
        let _ = &tray_claim;
        let fds = {
            let mut fds = vec![
                (listener.as_fd(), wait::Interest::Readable),
                (saves.as_fd(), wait::Interest::Readable),
                (reads.as_fd(), wait::Interest::Readable),
                (received.as_fd(), wait::Interest::Readable),
                (locale_events.as_fd(), wait::Interest::Readable),
            ];
            if let Some(sound) = watch.sound_fd() {
                fds.push((sound, wait::Interest::Readable));
            }
            for peer in &peers {
                if peer.receipt.is_none() {
                    fds.push((peer.stream.as_fd(), wait::Interest::Readable));
                }
                if peer.output.is_some() || peer.refresh {
                    fds.push((peer.stream.as_fd(), wait::Interest::Writable));
                }
            }
            fds
        };
        let instant = Instant::now();
        let mut remaining = regional.wait(instant);
        if active {
            remaining = remaining.min(next_owner_wait(
                &clock.session,
                crate::background::now(),
                instant,
                next_beat,
            ));
        }
        for backoff in [&read_backoff, &save_backoff] {
            if let Some(wait) = backoff.wait(instant) {
                remaining = remaining.min(wait);
            }
        }
        // Once permits one kernel wait, then returns to the owner loop even
        // when the deadline elapsed without any descriptor becoming ready.
        wait::first_ready(&fds, &wait::Once::after(remaining))
            .map_err(|error| error.to_string())?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{clock_apply, quiet_watch, request};
    #[test]
    fn a_save_worker_that_cannot_start_fails_the_save_visibly_and_retry_starts_one() {
        fn refuse(_: Store, _: wait::Sender<Saved>) -> io::Result<Lane<clock::Save>> {
            Err(io::Error::other("no threads left"))
        }
        let root = crate::store::scratch("save-worker-refused");
        let store = Store::open(root.clone()).unwrap();
        let (saved, saves) = wait::sync_channel::<Saved>(1).unwrap();
        let (read, _reads) = wait::sync_channel::<Reading>(1).unwrap();
        let mut persistence = Persistence::new(store.clone(), root, saved, read);
        persistence.start_saves = refuse;
        let mut clock = Clock::new(crate::model::Session::default(), 1);
        clock_apply(&mut clock, 1, 1, 1, clock::Operation::Start);
        let save = clock.begin_save().unwrap();
        assert!(!persistence.save(&mut clock, save), "nothing is under way");
        assert!(clock
            .failure
            .as_deref()
            .is_some_and(|reason| reason.contains("could not start: no threads left")));
        assert!(clock.session.stopwatch.is_running(), "the clocks go on");
        assert!(
            clock.begin_save().is_none(),
            "the failed revision waits for Retry"
        );

        persistence.start_saves = save_lane;
        clock_apply(&mut clock, 1, 2, 2, clock::Operation::Retry);
        let save = clock.begin_save().expect("Retry saves again");
        let revision = save.revision;
        assert!(persistence.save(&mut clock, save));
        let done = saves.recv().unwrap();
        clock.saved(done.revision, done.result);
        assert_eq!(clock.saved_revision, revision);
        assert!(clock.failure.is_none());
        assert_eq!(store.load().unwrap(), clock.session);
    }
    #[test]
    fn a_stalled_display_publication_holds_back_no_save_and_keeps_only_the_newest_waiting() {
        let (entered, started) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let written = Arc::new(Mutex::new(Vec::new()));
        let seen = written.clone();
        let publications = Lane::start("test-publish", move |item: u32| {
            entered.send(item).unwrap();
            // The derived display's storage stalls here until the test lets go.
            released.recv().unwrap();
            seen.lock().unwrap().push(item);
        })
        .unwrap();
        publications.offer(1);
        assert_eq!(
            started.recv().unwrap(),
            1,
            "the first display is being written"
        );
        publications.offer(2);
        publications.offer(3);

        // Meanwhile every change is saved and answered on its own.
        let store = Store::open(crate::store::scratch("stalled-publication")).unwrap();
        let (saved, saves) = wait::sync_channel::<Saved>(1).unwrap();
        let lane = save_lane(store.clone(), saved).unwrap();
        let mut clock = Clock::new(crate::model::Session::default(), 1);
        for (moment, operation) in [(1, clock::Operation::Start), (2, clock::Operation::Stop)] {
            clock_apply(&mut clock, 1, moment, moment, operation);
            let save = clock.begin_save().expect("a revision to save");
            let revision = save.revision;
            lane.offer(save);
            let done = saves.recv().unwrap();
            assert_eq!(done.revision, revision);
            clock.saved(done.revision, done.result);
            assert_eq!(clock.saved_revision, revision);
        }
        assert_eq!(store.load().unwrap(), clock.session);
        assert!(written.lock().unwrap().is_empty(), "still stalled");

        // Letting go writes only the newest display that waited.
        release.send(()).unwrap();
        assert_eq!(started.recv().unwrap(), 3);
        release.send(()).unwrap();
        publications.offer(4);
        assert_eq!(started.recv().unwrap(), 4);
        assert_eq!(*written.lock().unwrap(), [1, 3]);
        // Stopping never waits for a write still in progress.
        drop(publications);
        drop(lane);
        release.send(()).unwrap();
    }
    #[test]
    fn a_frame_is_incremental_and_large_names_have_no_fixed_protocol_cap() {
        let request = Incoming::Command(request(
            1,
            4,
            5,
            clock::Operation::Rename {
                timer: 8,
                name: "é".repeat(100_000),
            },
        ));
        let output = Output::new(&request).unwrap();
        let mut reader = Reader::default();
        let mut input = std::io::Cursor::new(&output.bytes);
        loop {
            if let Some(Incoming::Command(received)) = reader.read(&mut input).unwrap() {
                assert_eq!(
                    received.operation,
                    match request {
                        Incoming::Command(request) => request.operation,
                        _ => unreachable!(),
                    }
                );
                break;
            }
        }
        let mut invalid = std::io::Cursor::new(u64::MAX.to_le_bytes());
        assert_eq!(
            Reader::default()
                .read::<Incoming>(&mut invalid)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    #[test]
    fn a_slow_peer_retains_one_frame_then_receives_the_latest_owner_snapshot() {
        let mut session = crate::model::Session::default();
        session.countdowns[0].name = "old".repeat(100_000);
        let old_name = session.countdowns[0].name.clone();
        let mut clock = Clock::new(session, 1);
        clock.views = 2;
        let output = Output::new(&Reply {
            snapshot: clock.snapshot(),
            receipt: None,
        })
        .unwrap();
        let retained = output.bytes.len();
        let (stream, mut client) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        client.set_nonblocking(true).unwrap();
        rustix::net::sockopt::set_socket_send_buffer_size(&stream, 4096).unwrap();
        let mut peer = Peer {
            stream,
            reader: Reader::default(),
            output: Some(output),
            refresh: false,
            receipt: None,
            view: 1,
            subscribed: true,
        };
        for identity in 1..=100 {
            clock_apply(
                &mut clock,
                2,
                identity,
                identity,
                clock::Operation::Rename {
                    timer: 0,
                    name: identity.to_string(),
                },
            );
            peer.refresh = true;
            peer.pass(&mut clock).unwrap();
            assert_eq!(peer.output.as_ref().unwrap().bytes.len(), retained);
        }
        let mut reader = Reader::default();
        let mut names = Vec::new();
        for _ in 0..retained / 1024 + 10 {
            peer.pass(&mut clock).unwrap();
            if let Some(reply) = reader.read::<Reply>(&mut client).unwrap() {
                names.push(reply.snapshot.session.countdowns[0].name.clone());
            }
            if names.len() == 2 {
                break;
            }
        }
        assert_eq!(names, [old_name, "100".into()]);
        assert!(peer.output.is_none());
        assert!(!peer.refresh);
    }
    #[test]
    fn the_owner_wakes_at_the_countdown_deadline_before_its_next_beat() {
        let now = Instant::now();
        let beat = now + Duration::from_secs(1);
        let mut session = crate::model::Session::default();
        session.countdowns[0].countdown = crate::model::Countdown::started(250, 0);
        assert_eq!(
            next_owner_wait(&session, 100, now, beat),
            Duration::from_millis(150)
        );
        assert_eq!(next_owner_wait(&session, 250, now, beat), Duration::ZERO);
        session.countdowns[0].countdown = crate::model::Countdown::Idle;
        assert_eq!(
            next_owner_wait(&session, 0, now, beat),
            Duration::from_secs(1)
        );
    }
    #[test]
    fn admitted_completions_are_notified_once_even_after_refusal_or_removal() {
        use crate::clock::Operation;
        use crate::model::{Countdown, Session};

        for (case, operation) in [
            Operation::Hold(0),
            Operation::Extend {
                timer: 0,
                extra: 600,
            },
            Operation::Remove(0),
            Operation::Silence,
            Operation::SetChime(false),
        ]
        .into_iter()
        .enumerate()
        {
            let mut session = Session::default();
            session.countdowns[0].name = "Tea".into();
            session.countdowns[0].countdown = Countdown::started(1_000, 100);
            let mut clock = Clock::new(session, 7);
            clock.views = 1;
            let (mut watch, _) = quiet_watch(&format!("admitted-completion-{case}"));
            let receipt = clock_apply(&mut clock, 1, 1, 1_500, operation);
            assert_eq!(receipt.refusal.is_some(), case == 0);
            settle_and_notify(&mut clock, &mut watch, 1_500);
            let notes = watch.take_notes_for_test();
            assert_eq!(notes.len(), 1);
            assert_eq!(notes[0].0, "Tea:1100");
            assert_eq!(watch.ringing_for_test(), case == 0);
            settle_and_notify(&mut clock, &mut watch, 2_000);
            assert!(watch.take_notes_for_test().is_empty());
            assert!(clock.take_finished().is_empty());
        }
    }

    #[test]
    fn a_pending_ring_belongs_to_its_completed_occurrence_among_other_overdue_timers() {
        use crate::clock::Operation;
        use crate::model::{Countdown, Session, Timer};
        use crate::sound::test_support::{settled, sounds, ControlledAlarm};

        for target in [0, 1] {
            for operation in [
                Operation::Clear(target),
                Operation::Remove(target),
                Operation::Extend {
                    timer: target,
                    extra: 500,
                },
                Operation::Restart(target),
                Operation::SetCountdown {
                    timer: target,
                    total: 500,
                },
            ] {
                let controlled = ControlledAlarm::blocked(); // The first policy read is blocked.
                let mut session = Session::default();
                session.countdowns[0].name = "A".into();
                session.countdowns[0].countdown = Countdown::started(100, 0);
                session.countdowns.push(Timer::new("B", 200));
                session.countdowns[1].countdown = Countdown::started(200, 0);
                let mut clock = Clock::new(session, 7);
                clock.views = 1;
                let (mut watch, _) = quiet_watch("pending-ring-occurrence");
                watch.sounding_for_test(controlled.alarm);

                // A is still overdue when B supersedes its pending sound.
                for moment in [100, 200] {
                    settle_and_notify(&mut clock, &mut watch, moment);
                    clock.ringing = watch.owner_follow(&clock.session, clock.ringing);
                    assert!(clock.ringing);
                    assert!(!watch.needs_playback_poll());
                }
                let notes = watch.take_notes_for_test();
                assert!(notes.iter().any(|(slot, _)| slot == "A:100"));
                assert!(notes.iter().any(|(slot, _)| slot == "B:200"));
                let untouched = 1 - target;
                let before = clock.session.countdowns[untouched as usize].clone();
                let receipt = clock_apply(&mut clock, 1, 1, 250, operation.clone());
                assert!(receipt.refusal.is_none(), "{operation:?}");
                settle_and_notify(&mut clock, &mut watch, 250);
                clock.ringing = watch.owner_follow(&clock.session, clock.ringing);
                let index = clock.timers.iter().position(|id| *id == untouched).unwrap();
                assert_eq!(
                    clock.session.countdowns[index], before,
                    "{operation:?}: independent overdue timer is kept"
                );
                assert!(!clock.session.muted);
                assert_eq!(
                    clock.ringing,
                    target == 0,
                    "{operation:?}: only B owns the current ring"
                );
                assert!(
                    watch.take_notes_for_test().is_empty(),
                    "completion history is already delivered"
                );

                controlled.answer.send(Ok(sounds(true))).unwrap();
                settled(watch.alarm_for_test(), |state| state.last_valid.is_some());
                clock.ringing = watch.owner_follow(&clock.session, clock.ringing);
                if target == 1 {
                    assert!(
                        !clock.ringing,
                        "{operation:?}: late readiness revives nothing"
                    );
                    assert!(watch.alarm_for_test().played_for_test().is_empty());
                } else {
                    assert!(clock.ringing, "{operation:?}: B retains its authority");
                    assert_eq!(watch.alarm_for_test().played_for_test(), &[2]);
                }
            }
        }
    }

    #[test]
    fn reconnect_ends_a_live_connection_with_an_immediate_restart_outcome() {
        let (stream, mut other) = UnixStream::pair().unwrap();
        let (send, requests) = wait::sync_channel(1).unwrap();
        send.try_send(ClientMessage::Reconnect).unwrap();
        let stop = wait::Flag::new().unwrap();
        let endpoint = Mutex::new(None);
        let mut events = |_| panic!("no reply was sent");
        assert_eq!(
            client_connection(stream, &requests, &stop, &endpoint, &mut events).unwrap(),
            ClientEnd::Reconnect
        );
        let mut reader = Reader::default();
        let mut hello = None;
        for _ in 0..4 {
            if let Some(incoming) = reader.read::<Incoming>(&mut other).unwrap() {
                hello = Some(incoming);
                break;
            }
        }
        assert!(matches!(hello, Some(Incoming::Hello(clock::PROTOCOL))));
    }
    #[test]
    fn a_failed_save_is_tried_again_with_waits_that_double_up_to_a_minute() {
        let start = Instant::now();
        let mut backoff = Backoff::new(Duration::from_secs(2), Duration::from_secs(60));
        let mut clock = Clock::new(crate::model::Session::default(), 1);
        clock_apply(&mut clock, 1, 1, 1, clock::Operation::Start);
        let mut now = start;
        let mut waits = Vec::new();
        for _ in 0..7 {
            let save = clock.begin_save().expect("a save");
            clock.saved(save.revision, Err("No space left on device".into()));
            follow_failed_save(&mut clock, &mut backoff, now);
            let wait = backoff.wait(now).expect("a try is due later");
            waits.push(wait);
            follow_failed_save(&mut clock, &mut backoff, now);
            assert!(clock.begin_save().is_none(), "not before it is due");
            now += wait;
            follow_failed_save(&mut clock, &mut backoff, now);
        }
        assert_eq!(waits, [2, 4, 8, 16, 32, 60, 60].map(Duration::from_secs));
        let save = clock.begin_save().expect("tried again");
        clock.saved(save.revision, Ok(()));
        follow_failed_save(&mut clock, &mut backoff, now);
        assert!(backoff.wait(now).is_none(), "nothing waits once it saved");
        clock_apply(&mut clock, 1, 2, 2, clock::Operation::Stop);
        let save = clock.begin_save().unwrap();
        clock.saved(save.revision, Err("No space left on device".into()));
        follow_failed_save(&mut clock, &mut backoff, now);
        assert_eq!(
            backoff.wait(now),
            Some(Duration::from_secs(2)),
            "it starts over"
        );
    }
    #[test]
    fn clocks_unreadable_for_now_are_read_again_and_damaged_ones_are_said_once() {
        let start = Instant::now();
        let mut backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(60));
        let mut clock = Clock::new(crate::model::Session::default(), 1);
        took_reading(
            &mut clock,
            &mut backoff,
            Reading::NotYet("Input/output error".into()),
            start,
        );
        assert!(clock.unread.is_some());
        assert_eq!(backoff.wait(start), Some(Duration::from_secs(1)));
        took_reading(
            &mut clock,
            &mut backoff,
            Reading::NotYet("Input/output error".into()),
            start,
        );
        assert_eq!(backoff.wait(start), Some(Duration::from_secs(2)));
        let mut session = crate::model::Session::default();
        session.stopwatch.start(3);
        took_reading(
            &mut clock,
            &mut backoff,
            Reading::Read(session.clone()),
            start,
        );
        assert!(clock.unread.is_none());
        assert_eq!(clock.session, session);
        assert!(backoff.wait(start).is_none());

        let mut clock = Clock::new(crate::model::Session::default(), 1);
        took_reading(
            &mut clock,
            &mut backoff,
            Reading::Unusable("written by a newer version".into()),
            start,
        );
        assert!(clock.unread.is_none(), "a damaged clock is not read again");
        assert!(clock.warning.is_some());
        assert!(backoff.wait(start).is_none());
    }
    #[test]
    fn a_display_that_could_not_be_written_is_said_so_and_written_again() {
        let root = crate::store::scratch("unpublished-display");
        let store = Store::open(root.clone()).unwrap();
        // A home where the warning list's directory cannot be made.
        let home = root.join("home");
        seeddesk_atomic_file::write(&home, b"not a directory").unwrap();
        let publication = Publication {
            session: Arc::new(crate::model::Session::default()),
            views: 0,
            trouble: crate::warn::Trouble {
                unsaved: Some("No space left on device".into()),
                ..crate::warn::Trouble::default()
            },
        };
        assert!(!write_displays(&store, &home, &publication));
        std::fs::remove_file(&home).unwrap();
        assert!(write_displays(&store, &home, &publication));
        let written = std::fs::read_to_string(crate::warn::path(&home)).unwrap();
        assert!(written.contains(crate::warn::UNSAVED_KEY));
    }
    #[test]
    fn a_full_event_queue_drops_one_event_and_keeps_its_desktop_client() {
        let (events, received) = wait::sync_channel::<u32>(1).unwrap();
        assert!(still_listening(&events.try_send(1)));
        assert!(
            still_listening(&events.try_send(2)),
            "a full queue keeps the client"
        );
        drop(received);
        assert!(!still_listening(&events.try_send(3)));
    }
    #[test]
    fn the_owner_listens_in_its_private_directory_and_replaces_a_socket_left_behind() {
        let store = Store::open(crate::store::scratch("owner-socket-file")).unwrap();
        let listener = store.listen().unwrap();
        let address = listener.local_addr().unwrap();
        let path = address
            .as_pathname()
            .expect("a socket file, not a shared name");
        assert!(path.starts_with(store.root()));
        drop(listener);
        assert!(path.exists(), "a stopped owner leaves its socket file");
        let listener = store.listen().unwrap();
        let _client = connect(&store).unwrap();
        assert!(listener.accept().is_ok());
    }
    #[test]
    fn a_directory_too_deep_for_a_socket_address_is_reached_through_its_descriptor() {
        let deep = crate::store::scratch_directory("owner-socket-deep")
            .join("d".repeat(120))
            .join(crate::store::DIRECTORY);
        let store = Store::open(deep).unwrap();
        let listener = store.listen().unwrap();
        let _client = connect(&store).unwrap();
        assert!(listener.accept().is_ok());
        assert!(store.root().join("owner.socket").exists());
    }
    #[test]
    fn a_held_half_lock_and_refused_connection_names_restart_without_starting_another_owner() {
        let store = Store::open(crate::store::scratch("owner-lock-refusal")).unwrap();
        let _claim = store.hold_for_test(HALF_LOCK).unwrap();
        let (_send, requests) = wait::sync_channel(1).unwrap();
        let stop = wait::Flag::new().unwrap();
        let endpoint = Mutex::new(None);
        let failure = client_loop(store, &requests, &stop, &endpoint, &mut |_| true)
            .unwrap_err()
            .to_string();
        assert!(failure.contains("Restart SeedDesk in the title bar"));
        assert!(endpoint.lock().unwrap().is_none());
    }
}
