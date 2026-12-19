//! Process-side adapter for the shell's accessibility-bus presence (`seeddesk_ui::accessibility`,
//! `seeddesk_accessibility_bus`), nudging the generation's request loop
//! (`desktop::shell_accessibility` owns control policy).
//! Joins via the login session bus's launcher; applications reach the same bus via
//! `crate::accessibility`.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    sync::{
        atomic::AtomicBool,
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Arc,
    },
    time::Duration,
};

use seeddesk_core::desktop_service;
use seeddesk_ui::accessibility as engine;
use serde::{Deserialize, Serialize};

use crate::dbus::{Connection, Message, MessageKind, Value};

/// What the session-bus holder is run with to supervise the screen reader.
pub const SUPERVISOR_ARGUMENT: &str = "--seeddesk-screen-reader";

pub const APPLICATION_NAME: &str = "SeedDesk";

/// What crosses the desktop-service relay from this process's own threads to
/// its request loop. Nothing but the word that something is waiting crosses:
/// the operations themselves stay in this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RelayCall {
    /// An operation is waiting, or screen-reader access was just asked for
    /// and the shell must be described afresh.
    ScreenReaderTurn { version: u32 },
}

pub const RELAY_VERSION: u32 = 1;

/// How long a nudge waits for the request loop before giving up. The loop
/// answers it within one request; a nudge that is not answered is replaced by
/// the next one.
const NUDGE_TIMEOUT: Duration = Duration::from_secs(5);

thread_local! {
    /// The generation's one session, started on its first live request.
    static SESSION: RefCell<Option<engine::Session>> = const { RefCell::new(None) };
    static CONSIDERED: Cell<bool> = const { Cell::new(false) };
}

/// Deferred until first key/event so a reload validation candidate never registers a second shell.
pub fn start() {
    SESSION.with(|session| {
        let mut session = session.borrow_mut();
        if CONSIDERED.with(|considered| considered.replace(true)) || cfg!(test) {
            return;
        }
        // SAFETY: getuid always succeeds.
        let uid = unsafe { libc::getuid() };
        // Without a login session bus there is no launcher to ask, and the
        // shell stays off the accessibility bus as every application does.
        if login_bus(uid).exists() {
            *session = Some(engine::Session::start(
                APPLICATION_NAME,
                engine::Discovery::SessionBus(login_bus(uid)),
                seeddesk_accessibility_bus::Transport::new(uid),
                nudger(desktop_service::socket_path(uid)),
            ));
        }
    });
}

pub fn with_session<T>(work: impl FnOnce(&engine::Session) -> T) -> Option<T> {
    SESSION.with(|session| session.borrow().as_ref().map(work))
}

fn login_bus(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}/bus"))
}

/// Offloads relay calls to a dedicated thread so the engine's bus thread never waits on the request
/// loop.
/// Wakes arriving while one is in flight are coalesced into it.
fn nudger(socket: PathBuf) -> engine::Wake {
    let (send, receive) = mpsc::sync_channel::<()>(1);
    std::thread::spawn(move || {
        let never = AtomicBool::new(false);
        let Ok(body) = serde_json::to_vec(&RelayCall::ScreenReaderTurn {
            version: RELAY_VERSION,
        }) else {
            return;
        };
        while receive.recv().is_ok() {
            // The answer says only that the loop took its turn.
            let _ = desktop_service::call_from_active_desktop(
                &socket,
                &body,
                None,
                NUDGE_TIMEOUT,
                &never,
            );
        }
    });
    let send: SyncSender<()> = send;
    Arc::new(move || match send.try_send(()) {
        Ok(()) | Err(TrySendError::Full(())) | Err(TrySendError::Disconnected(())) => {}
    })
}

/// One key, as the accessibility registry is told it: the X11-shaped event
/// every assistive technology's keyboard listener reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportedKey {
    pub pressed: bool,
    pub keysym: u32,
    /// The X11 keycode: the evdev code plus eight.
    pub keycode: u32,
    /// The X11 modifier mask the key was typed under.
    pub modifiers: u32,
    pub timestamp_millis: u32,
    /// What the key types, or the keysym's name for a key that types nothing.
    pub text: String,
    pub is_text: bool,
}

const REGISTRY: &str = "org.a11y.atspi.Registry";
const DEVICE_EVENTS: &str = "/org/a11y/atspi/registry/deviceeventcontroller";
const DEVICE_EVENT_INTERFACE: &str = "org.a11y.atspi.DeviceEventController";
/// How long a key waits for the screen reader to say whether it took it. A
/// reader that answers later lets the key through rather than hold typing.
const KEY_ANSWER: Duration = Duration::from_millis(250);
const BUS_WAIT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.screen_reader_bus");
const RECONNECT: Duration = Duration::from_secs(5);

/// Every program of the account can read the accessibility bus, so generation policy reports keys
/// only while the screen reader and its supervisor are running.
/// Keys are never reported behind a curtain or at a permission prompt.
struct KeyReporter {
    connection: Option<Connection>,
    shared: Arc<KeyWatch>,
    /// Tells the connector the connection is gone. Dropping it ends the
    /// connector's wait.
    lost: SyncSender<()>,
}

#[derive(Default)]
struct KeyWatch {
    handover: std::sync::Mutex<Option<Connection>>,
    stop: AtomicBool,
}

impl Drop for KeyReporter {
    fn drop(&mut self) {
        self.shared
            .stop
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

thread_local! {
    static KEYS: RefCell<Option<KeyReporter>> = const { RefCell::new(None) };
}

pub fn stop_reporting() {
    KEYS.with(|keys| *keys.borrow_mut() = None);
}

/// Report one key to the registry, the person having turned the screen
/// reader on. Whether the screen reader took the key for itself, in which
/// case it reaches nothing else.
pub fn report_key(key: &ReportedKey) -> bool {
    KEYS.with(|keys| {
        let mut keys = keys.borrow_mut();
        if cfg!(test) {
            return false;
        }
        let reporter = keys.get_or_insert_with(|| {
            let shared = Arc::new(KeyWatch::default());
            let watched = shared.clone();
            // SAFETY: getuid always succeeds.
            let uid = unsafe { libc::getuid() };
            let (lost, losses) = mpsc::sync_channel(1);
            std::thread::spawn(move || keep_connected(uid, &watched, &losses));
            KeyReporter {
                connection: None,
                shared,
                lost,
            }
        });
        if reporter.connection.is_none() {
            reporter.connection = reporter
                .shared
                .handover
                .lock()
                .ok()
                .and_then(|mut handed| handed.take());
        }
        let Some(connection) = reporter.connection.as_mut() else {
            return false;
        };
        match notify(connection, key) {
            Ok(consumed) => consumed,
            Err(_) => {
                // The connector opens a lost bus again. A word already
                // waiting for it says the same.
                reporter.connection = None;
                let _ = reporter.lost.try_send(());
                false
            }
        }
    })
}

/// at-spi2-core requires signed i32 for keysym/keycode/modifiers despite (uiuuisb) introspection.
fn key_message(key: &ReportedKey) -> Message {
    let event = Value::Struct(vec![
        Value::Uint32(u32::from(!key.pressed)),
        Value::Int32(key.keysym as i32),
        Value::Int32(key.keycode as i32),
        Value::Int32(key.modifiers as i32),
        Value::Int32(key.timestamp_millis as i32),
        Value::Str(key.text.clone()),
        Value::Bool(key.is_text),
    ]);
    Message::call(
        REGISTRY,
        DEVICE_EVENTS,
        DEVICE_EVENT_INTERFACE,
        "NotifyListenersSync",
    )
    .with_body(vec![event])
}

fn notify(connection: &mut Connection, key: &ReportedKey) -> anyhow::Result<bool> {
    let serial = connection.send(key_message(key))?;
    let until = BUS_WAIT.deadline(KEY_ANSWER);
    loop {
        connection.flush()?;
        for message in connection.receive()? {
            if message.reply_serial == Some(serial) {
                return Ok(message.kind == MessageKind::MethodReturn
                    && matches!(message.body.as_slice(), [Value::Bool(true)]));
            }
        }
        let now = BUS_WAIT.now();
        if now >= until {
            // A late answer arrives under this serial and is passed over.
            return Ok(false);
        }
        connection.wait(Some(until - now));
    }
}

fn keep_connected(uid: u32, shared: &KeyWatch, lost: &Receiver<()>) {
    while !shared.stop.load(std::sync::atomic::Ordering::Relaxed) {
        if let Ok(connection) = open_accessibility_bus(uid) {
            if let Ok(mut handover) = shared.handover.lock() {
                *handover = Some(connection);
            }
            if lost.recv().is_err() {
                return;
            }
        }
        pause(&shared.stop, RECONNECT);
    }
}

fn pause(stop: &AtomicBool, duration: Duration) {
    let until = seeddesk_core::clock::behaviour() + duration;
    while !stop.load(std::sync::atomic::Ordering::Relaxed)
        && seeddesk_core::clock::behaviour() < until
    {
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the connector opens the bus again after a pause,
        // which only time ends; its stop is a flag looked at meanwhile
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(Duration::from_millis(100)));
    }
}

fn open_accessibility_bus(uid: u32) -> anyhow::Result<Connection> {
    let mut login = Connection::open(&login_bus(uid), uid)?;
    let serial = login.send(Message::call(
        "org.a11y.Bus",
        "/org/a11y/bus",
        "org.a11y.Bus",
        "GetAddress",
    ))?;
    let reply = login.await_reply(serial)?;
    let address = reply
        .body
        .first()
        .and_then(Value::as_str)
        .filter(|address| address.len() <= 4096)
        .ok_or_else(|| anyhow::anyhow!("the launcher named no accessibility bus"))?;
    let socket = engine::socket_of(address)
        .ok_or_else(|| anyhow::anyhow!("the accessibility bus is not a local socket"))?;
    Connection::open(&socket, uid)
}

/// Where both supported distributions install the screen reader, Orca.
pub const SCREEN_READER_PROGRAM: &str = "/usr/bin/orca";

pub fn screen_reader_program() -> Option<PathBuf> {
    Some(PathBuf::from(SCREEN_READER_PROGRAM)).filter(|path| path.is_file())
}

#[cfg(test)]
#[path = "screen_reader_tests.rs"]
mod tests;
