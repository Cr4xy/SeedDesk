//! Desktop notifications on the app's private session bus. Call `private_bus::enter`
//! before opening the window. One bounded worker owns the connection and replacement
//! IDs; its callback can send events down a calloop channel to wake the window.

use std::collections::BTreeMap;
use std::os::fd::AsFd;
use std::sync::mpsc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::dbus::{self, Connection, Message, NoCalls, Value};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
pub(crate) const BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Urgency {
    Low,
    #[default]
    Normal,
    Critical,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub summary: String,
    pub body: String,
    pub icon: String,
    /// Stable keys and visible labels, in the order the buttons appear.
    pub actions: Vec<(String, String)>,
    pub urgency: Urgency,
    /// -1 asks the desktop; 0 stays until closed; positive values are milliseconds.
    pub timeout_ms: i32,
}

impl Notification {
    pub fn new(summary: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            body: body.into(),
            icon: String::new(),
            actions: Vec::new(),
            urgency: Urgency::Normal,
            timeout_ms: 8_000,
        }
    }

    pub fn action(mut self, key: impl Into<String>, label: impl Into<String>) -> Self {
        self.actions.push((key.into(), label.into()));
        self
    }

    pub fn arguments(&self, app: &str, replaces: u32) -> Vec<Value> {
        vec![
            Value::Str(app.to_owned()),
            Value::U32(replaces),
            Value::Str(self.icon.clone()),
            Value::Str(self.summary.clone()),
            Value::Str(self.body.clone()),
            Value::Array {
                element: "s".into(),
                items: self
                    .actions
                    .iter()
                    .flat_map(|(key, label)| [Value::Str(key.clone()), Value::Str(label.clone())])
                    .collect(),
            },
            Value::options([(
                "urgency".into(),
                Value::Byte(match self.urgency {
                    Urgency::Low => 0,
                    Urgency::Normal => 1,
                    Urgency::Critical => 2,
                }),
            )]),
            Value::I32(self.timeout_ms.max(-1)),
        ]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Action {
        slot: String,
        key: String,
    },
    Closed {
        slot: String,
        reason: u32,
    },
    Unavailable(String),
    /// The notification in this slot could not be shown on its first try or
    /// on any of the [`RETRIES`] after it; nothing more is tried for it.
    /// The app says so wherever it suits.
    Undelivered {
        slot: String,
        reason: String,
    },
}

/// Retry budget with exponential backoff doubling from [`FIRST_RETRY`] (~30s total): long enough to
/// outlast a desktop restart, short enough to report failure promptly.
pub const RETRIES: u32 = 5;
const FIRST_RETRY: Duration = Duration::from_secs(1);

/// Notifications that could not be shown, waiting to be tried again. A newer
/// notification in the same slot, or closing it, takes the place of a wait.
#[derive(Default)]
struct Retries {
    waiting: BTreeMap<String, Retry>,
}
struct Retry {
    notification: Notification,
    tries: u32,
    due: Instant,
}
impl Retries {
    /// The notification in `slot` failed on its `tries`th try at `now`.
    /// Answers whether that was the last try.
    fn failed(
        &mut self,
        slot: String,
        notification: Notification,
        tries: u32,
        now: Instant,
        first: Duration,
    ) -> bool {
        if tries > RETRIES {
            return true;
        }
        let due = now + first * 2u32.saturating_pow(tries - 1);
        self.waiting.insert(
            slot,
            Retry {
                notification,
                tries,
                due,
            },
        );
        false
    }
    fn forget(&mut self, slot: &str) {
        self.waiting.remove(slot);
    }
    /// The earliest wait that is over by `now`, with the tries made so far.
    fn take_due(&mut self, now: Instant) -> Option<(String, Notification, u32)> {
        let slot = self
            .waiting
            .iter()
            .filter(|(_, retry)| retry.due <= now)
            .min_by_key(|(_, retry)| retry.due)?
            .0
            .clone();
        let retry = self.waiting.remove(&slot)?;
        Some((slot, retry.notification, retry.tries))
    }
    fn next_due(&self) -> Option<Instant> {
        self.waiting.values().map(|retry| retry.due).min()
    }
}

enum Command {
    Show(String, Notification),
    Close(String),
}

/// Post one notification and wait for the desktop's reply before returning.
/// For short-lived callers that cannot keep the ordinary notification worker
/// alive. Connection and reply waits use the notification client's budgets.
pub fn show_once(app: &str, notification: Notification) -> Result<(), String> {
    let mut bus = session().map_err(|error| error.to_string())?;
    let reply = post(&mut bus, app, 0, &notification).map_err(|error| error.to_string())?;
    Slots::default()
        .remember("one-shot".into(), &reply)
        .map_err(|error| error.to_string())
}

fn post(
    bus: &mut Connection,
    app: &str,
    replaces: u32,
    notification: &Notification,
) -> dbus::Result<Message> {
    bus.call_with_timeout(
        Message::call(
            SERVICE,
            PATH,
            SERVICE,
            "Notify",
            notification.arguments(app, replaces),
        ),
        &mut NoCalls,
        BUDGET,
    )
}

/// Nonblocking client: slots replace prior entries (even before an ID reply arrives) while distinct
/// slots stay independent; queue saturation is explicit, and failed posts retry [`RETRIES`] times
/// before [`Event::Undelivered`]. Dropping never blocks on a connecting worker (it retires on the
/// shared cleanup worker) and emits no further events.
pub struct Client {
    commands: Option<seeddesk_wait::Sender<Command>>,
    worker: Option<JoinHandle<()>>,
    stopped: Arc<WorkerStop>,
}

impl Client {
    pub fn listen<A: crate::shell::Application>(
        desk: &crate::shell::Desk<A>,
        app: impl Into<String>,
        events: impl FnMut(&mut A, &mut crate::shell::Desk<A>, Event) + 'static,
    ) -> Result<Self, String> {
        let stopped = Arc::new(WorkerStop::default());
        let sender = event_channel(desk, fenced(Arc::clone(&stopped), events))?;
        Ok(Self::start(
            app,
            stopped,
            move |event| sender.send(event).is_ok(),
            session,
        ))
    }

    pub fn new(app: impl Into<String>, events: impl FnMut(Event) -> bool + Send + 'static) -> Self {
        Self::start(app, Arc::default(), events, session)
    }

    fn start(
        app: impl Into<String>,
        stopped: Arc<WorkerStop>,
        events: impl FnMut(Event) -> bool + Send + 'static,
        connect: impl FnMut() -> dbus::Result<Connection> + Send + 'static,
    ) -> Self {
        Self::start_retrying(app, stopped, events, connect, FIRST_RETRY)
    }

    fn start_retrying(
        app: impl Into<String>,
        stopped: Arc<WorkerStop>,
        mut events: impl FnMut(Event) -> bool + Send + 'static,
        mut connect: impl FnMut() -> dbus::Result<Connection> + Send + 'static,
        first_retry: Duration,
    ) -> Self {
        let app = app.into();
        let (commands, requests) =
            seeddesk_wait::sync_channel(64).expect("create notification command channel");
        let stop = Arc::clone(&stopped);
        let worker = std::thread::spawn(move || {
            let mut events = |event| !stop.is_stopped() && events(event);
            let mut connection = None;
            let mut slots = Slots::default();
            let mut retries = Retries::default();
            while !stop.is_stopped() {
                let request = if !slots.ids.is_empty() {
                    match requests.try_recv() {
                        Ok(request) => Some(request),
                        Err(mpsc::TryRecvError::Disconnected) => break,
                        Err(mpsc::TryRecvError::Empty) => None,
                    }
                } else if let Some(due) = retries.next_due() {
                    let wait = due.saturating_duration_since(Instant::now());
                    let bound = seeddesk_wait::Once::after(wait);
                    match requests.recv_within(&bound) {
                        Ok(Ok(Some(request))) => Some(request),
                        Ok(Ok(None)) => None,
                        Ok(Err(_)) | Err(_) => break,
                    }
                } else {
                    match requests.recv() {
                        Ok(request) => Some(request),
                        Err(_) => break,
                    }
                };
                let request = match request {
                    Some(request) => {
                        match &request {
                            Command::Show(slot, _) | Command::Close(slot) => retries.forget(slot),
                        }
                        Some((request, 1))
                    }
                    None => retries
                        .take_due(Instant::now())
                        .map(|(slot, note, tries)| (Command::Show(slot, note), tries + 1)),
                };
                if let Some((request, tries)) = request {
                    let shown = match &request {
                        Command::Show(slot, notification) => {
                            Some((slot.clone(), notification.clone()))
                        }
                        Command::Close(_) => None,
                    };
                    let result = (|| -> dbus::Result<()> {
                        if connection.is_none() {
                            let mut bus = connect()?;
                            if !stop.attach(&bus)? {
                                return Ok(());
                            }
                            bus_call(&mut bus, "AddMatch", vec![Value::Str(format!(
                                "type='signal',sender='{SERVICE}',interface='{SERVICE}',path='{PATH}'"
                            ))])?;
                            connection = Some(bus);
                        }
                        let bus = connection.as_mut().expect("connected");
                        match request {
                            Command::Show(slot, notification) => {
                                let reply = post(bus, &app, slots.id(&slot), &notification)?;
                                slots.remember(slot, &reply)?;
                            }
                            Command::Close(slot) => {
                                if let Some(id) = slots.ids.get(&slot).copied() {
                                    bus.call_with_timeout(
                                        Message::call(
                                            SERVICE,
                                            PATH,
                                            SERVICE,
                                            "CloseNotification",
                                            vec![Value::U32(id)],
                                        ),
                                        &mut NoCalls,
                                        BUDGET,
                                    )?;
                                }
                            }
                        }
                        Ok(())
                    })();
                    if let Err(error) = result {
                        connection = None;
                        slots.ids.clear();
                        let reason = error.to_string();
                        if !events(Event::Unavailable(reason.clone())) {
                            break;
                        }
                        if let Some((slot, notification)) = shown {
                            if retries.failed(
                                slot.clone(),
                                notification,
                                tries,
                                Instant::now(),
                                first_retry,
                            ) && !events(Event::Undelivered { slot, reason })
                            {
                                break;
                            }
                        }
                    }
                }
                if !slots.ids.is_empty() {
                    let timeout = retries
                        .next_due()
                        .map(|due| due.saturating_duration_since(Instant::now()));
                    if timeout.is_some_and(|duration| duration.is_zero()) {
                        continue;
                    }
                    let bus = connection
                        .as_mut()
                        .expect("live notifications have a connection");
                    match bus.wait_for_message_or_wake(timeout, Some(requests.as_fd())) {
                        Ok(Some(message)) => {
                            if let Some(event) = slots.receive(&message) {
                                if !events(event) {
                                    break;
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            connection = None;
                            slots.ids.clear();
                            if !events(Event::Unavailable(error.to_string())) {
                                break;
                            }
                        }
                    }
                }
            }
        });
        Self {
            commands: Some(commands),
            worker: Some(worker),
            stopped,
        }
    }

    pub fn show(&self, slot: impl Into<String>, notification: Notification) -> Result<(), String> {
        self.enqueue(Command::Show(slot.into(), notification))
    }

    pub fn close(&self, slot: impl Into<String>) -> Result<(), String> {
        self.enqueue(Command::Close(slot.into()))
    }

    fn enqueue(&self, command: Command) -> Result<(), String> {
        self.commands
            .as_ref()
            .expect("client is alive")
            .try_send(command)
            .map_err(|_| "The desktop notification queue is unavailable or full.".to_owned())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stopped.stop();
        self.commands.take();
        if let Some(worker) = self.worker.take() {
            crate::owned_work::retire_join(worker);
        }
    }
}

#[derive(Default)]
struct Slots {
    owner: Option<String>,
    ids: BTreeMap<String, u32>,
}
impl Slots {
    fn remember(&mut self, slot: String, reply: &Message) -> dbus::Result<()> {
        let [Value::U32(id)] = reply.body.as_slice() else {
            return Err(dbus::Error::Protocol(
                "The desktop returned an invalid notification ID.".into(),
            ));
        };
        if *id == 0 {
            return Err(dbus::Error::Protocol(
                "The desktop returned an empty notification ID.".into(),
            ));
        }
        self.owner.clone_from(&reply.sender);
        self.ids.insert(slot, *id);
        Ok(())
    }
    fn id(&self, slot: &str) -> u32 {
        self.ids.get(slot).copied().unwrap_or(0)
    }
    fn receive(&mut self, message: &Message) -> Option<Event> {
        if self
            .owner
            .as_ref()
            .is_some_and(|owner| message.sender.as_ref() != Some(owner))
            || message.kind != 4
            || message.path.as_deref() != Some(PATH)
            || message.interface.as_deref() != Some(SERVICE)
        {
            return None;
        }
        let id = match message.body.first()? {
            Value::U32(id) => *id,
            _ => return None,
        };
        let slot = self.ids.iter().find(|(_, value)| **value == id)?.0.clone();
        match message.member.as_deref()? {
            "ActionInvoked" => Some(Event::Action {
                slot,
                key: message.body.get(1)?.as_str()?.into(),
            }),
            "NotificationClosed" => {
                let reason = match message.body.get(1)? {
                    Value::U32(reason) => *reason,
                    _ => return None,
                };
                self.ids.remove(&slot);
                Some(Event::Closed { slot, reason })
            }
            _ => None,
        }
    }
}

pub(crate) fn session() -> dbus::Result<Connection> {
    let socket = std::env::var(dbus::SESSION_BUS_ADDRESS)
        .ok()
        .and_then(|address| dbus::socket_of(&address))
        .ok_or_else(|| dbus::Error::Transport("This app has no private message bus.".into()))?;
    let mut bus = Connection::connect_with_timeout(&socket, BUDGET)?;
    bus.set_read_timeout(BUDGET)?;
    bus.set_write_timeout(BUDGET)?;
    Ok(bus)
}

/// Installing a connected socket and stopping share the `socket` lock so a concurrent connect
/// cannot miss shutdown.
#[derive(Default)]
pub(crate) struct WorkerStop {
    stopped: AtomicBool,
    socket: Mutex<Option<std::os::unix::net::UnixStream>>,
}
impl WorkerStop {
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(crate) fn attach(&self, bus: &Connection) -> dbus::Result<bool> {
        Ok(self.attach_socket(bus.interrupter()?))
    }

    fn attach_socket(&self, socket: std::os::unix::net::UnixStream) -> bool {
        let mut held = self
            .socket
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.is_stopped() {
            let _ = socket.shutdown(std::net::Shutdown::Both);
            return false;
        }
        *held = Some(socket);
        true
    }

    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(socket) = self
            .socket
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
}

pub(crate) fn bus_call(
    bus: &mut Connection,
    member: &str,
    body: Vec<Value>,
) -> dbus::Result<Message> {
    bus.call_with_timeout(
        Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            member,
            body,
        ),
        &mut NoCalls,
        BUDGET,
    )
}

pub(crate) fn signal(path: &str, interface: &str, member: &str, body: Vec<Value>) -> Message {
    let mut message = Message::call("", path, interface, member, body);
    message.kind = 4;
    message.destination = None;
    message
}

/// Both owner drop and event delivery run on the window thread, so checking `stopped` safely
/// discards already-queued events.
pub(crate) fn fenced<A, D, E>(
    stopped: Arc<WorkerStop>,
    mut events: impl FnMut(&mut A, &mut D, E) + 'static,
) -> impl FnMut(&mut A, &mut D, E) + 'static {
    move |app, desk, event| {
        if !stopped.is_stopped() {
            events(app, desk, event);
        }
    }
}

pub fn event_channel<A: crate::shell::Application, E: Send + 'static>(
    desk: &crate::shell::Desk<A>,
    mut events: impl FnMut(&mut A, &mut crate::shell::Desk<A>, E) + 'static,
) -> Result<crate::shell::calloop::channel::Sender<E>, String> {
    use crate::shell::{calloop::channel, Shell};
    let (sender, receiver) = channel::channel();
    desk.handle()
        .insert_source(receiver, move |event, (), shell: &mut Shell<A>| {
            if let channel::Event::Msg(event) = event {
                events(&mut shell.app, &mut shell.desk, event);
            }
        })
        .map_err(|error| error.error.to_string())?;
    Ok(sender)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A connector held inside its bus handshake until the test releases it.
    /// It then hands over one end of a socket pair whose peer the test reads.
    pub(crate) fn held_connector() -> (
        impl FnMut() -> dbus::Result<Connection> + Send + 'static,
        mpsc::Receiver<()>,
        mpsc::Sender<()>,
        std::os::unix::net::UnixStream,
    ) {
        let (stream, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let (entered, entering) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let mut stream = Some(stream);
        let connect = move || {
            let _ = entered.send(());
            let _ = held.recv();
            stream
                .take()
                .map(Connection::over_for_test)
                .ok_or_else(|| dbus::Error::Transport("connected once".into()))
        };
        (connect, entering, release, peer)
    }

    #[test]
    fn dropping_during_bus_setup_returns_at_once_and_the_late_connection_sends_nothing() {
        use std::io::Read;
        let (connect, entered, release, mut peer) = held_connector();
        let (seen, events) = mpsc::channel();
        let client = Client::start(
            "Test",
            Arc::default(),
            move |event| seen.send(event).is_ok(),
            connect,
        );
        client
            .show("mail", Notification::new("Mail", "One new message"))
            .unwrap();
        entered.recv().unwrap();
        // The worker is inside the handshake; dropping must not wait for it.
        drop(client);
        release.send(()).unwrap();
        crate::owned_work::finish_retirements_for_test();
        let mut written = Vec::new();
        peer.read_to_end(&mut written).unwrap();
        assert!(
            written.is_empty(),
            "a dropped client used its late connection"
        );
        assert!(
            events.try_recv().is_err(),
            "a dropped client reported an event"
        );
    }

    #[test]
    fn a_failed_notification_is_tried_again_with_doubling_waits_then_given_up() {
        let start = Instant::now();
        let first = Duration::from_secs(1);
        let note = Notification::new("Tea", "Finished");
        let mut retries = Retries::default();
        let mut now = start;
        let mut waits = Vec::new();
        let mut tries = 1;
        while !retries.failed("tea".into(), note.clone(), tries, now, first) {
            let due = retries.next_due().unwrap();
            waits.push(due - now);
            assert!(retries.take_due(now).is_none(), "not due yet");
            now = due;
            let (slot, again, made) = retries.take_due(now).unwrap();
            assert_eq!((slot.as_str(), &again, made), ("tea", &note, tries));
            tries += 1;
        }
        assert_eq!(tries, 1 + RETRIES);
        assert_eq!(
            waits,
            [1, 2, 4, 8, 16].map(Duration::from_secs),
            "about half a minute from the first try to the last"
        );
        assert!(retries.next_due().is_none());
        // A newer notification in the slot, or closing it, ends the wait.
        assert!(!retries.failed("tea".into(), note, 1, start, first));
        retries.forget("tea");
        assert!(retries.next_due().is_none());
    }

    #[test]
    fn a_notification_the_desktop_never_takes_is_reported_undelivered_after_every_retry() {
        let (seen, events) = mpsc::channel();
        let client = Client::start_retrying(
            "Test",
            Arc::default(),
            move |event| seen.send(event).is_ok(),
            || Err(dbus::Error::Transport("no desktop".into())),
            Duration::ZERO,
        );
        client
            .show("tea", Notification::new("Tea", "Finished"))
            .unwrap();
        let mut unavailable = 0;
        loop {
            match events.recv().unwrap() {
                Event::Unavailable(_) => unavailable += 1,
                Event::Undelivered { slot, reason } => {
                    assert_eq!(slot, "tea");
                    assert!(reason.contains("no desktop"));
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(unavailable, 1 + RETRIES);
        drop(client);
        crate::owned_work::finish_retirements_for_test();
        assert!(events.try_recv().is_err(), "nothing more is tried");
    }

    #[test]
    fn a_fenced_event_is_discarded_once_its_owner_stopped() {
        let stopped = Arc::new(WorkerStop::default());
        let mut delivered = fenced(
            Arc::clone(&stopped),
            |seen: &mut Vec<u32>, (): &mut (), event| {
                seen.push(event);
            },
        );
        let mut seen = Vec::new();
        delivered(&mut seen, &mut (), 1);
        stopped.stop();
        delivered(&mut seen, &mut (), 2);
        assert_eq!(seen, [1]);
    }

    #[test]
    fn stopping_ends_kept_sockets_and_refuses_a_late_connection() {
        use std::io::Read;
        use std::os::unix::net::UnixStream;
        let stop = WorkerStop::default();
        let (stream, mut peer) = UnixStream::pair().unwrap();
        assert!(stop.attach_socket(stream.try_clone().unwrap()));
        stop.stop();
        assert!(stop.is_stopped());
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        let (late, mut peer) = UnixStream::pair().unwrap();
        assert!(!stop.attach_socket(late.try_clone().unwrap()));
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }
    #[test]
    fn notify_wire_carries_replacement_actions_urgency_and_timeout() {
        let mut notification = Notification::new("Done", "File written").action("open", "Open");
        notification.urgency = Urgency::Critical;
        notification.timeout_ms = 0;
        let body = notification.arguments("An app", 19);
        assert_eq!(
            body.iter().map(Value::signature).collect::<String>(),
            "susssasa{sv}i"
        );
        assert_eq!(body[1], Value::U32(19));
        assert_eq!(
            body[5].as_items().unwrap(),
            [Value::Str("open".into()), Value::Str("Open".into())]
        );
        assert_eq!(
            body[6].entry("urgency"),
            Some(&Value::Variant(Box::new(Value::Byte(2))))
        );
        assert_eq!(body[7], Value::I32(0));
        let message = Message::call(SERVICE, PATH, SERVICE, "Notify", body);
        assert_eq!(
            Message::decode(&message.encode(1)).unwrap().body,
            message.body
        );
    }
    #[test]
    fn actions_route_to_the_slot_and_closing_forgets_its_replacement_id() {
        let mut slots = Slots::default();
        slots.ids.insert("export".into(), 19);
        let action = signal(
            PATH,
            SERVICE,
            "ActionInvoked",
            vec![Value::U32(19), Value::Str("open".into())],
        );
        assert_eq!(
            slots.receive(&action),
            Some(Event::Action {
                slot: "export".into(),
                key: "open".into()
            })
        );
        assert_eq!(slots.id("export"), 19);
        let close = signal(
            PATH,
            SERVICE,
            "NotificationClosed",
            vec![Value::U32(19), Value::U32(2)],
        );
        assert_eq!(
            slots.receive(&close),
            Some(Event::Closed {
                slot: "export".into(),
                reason: 2
            })
        );
        assert_eq!(slots.id("export"), 0);
        assert_eq!(slots.receive(&action), None);
    }
    #[test]
    fn replacement_keeps_slots_independent_and_rejects_invalid_replies() {
        let mut slots = Slots::default();
        let mut reply = Message::reply_to(&Message::call(SERVICE, PATH, SERVICE, "Notify", vec![]));
        reply.body = vec![Value::U32(3)];
        slots.remember("mail".into(), &reply).unwrap();
        reply.body = vec![Value::U32(4)];
        slots.remember("export".into(), &reply).unwrap();
        reply.body = vec![Value::U32(3)];
        slots.remember("mail".into(), &reply).unwrap();
        assert_eq!((slots.id("mail"), slots.id("export")), (3, 4));
        reply.body = vec![Value::U32(0)];
        assert!(slots.remember("mail".into(), &reply).is_err());
        reply.body = vec![Value::Str("wrong".into())];
        assert!(slots.remember("mail".into(), &reply).is_err());
        assert_eq!(slots.id("mail"), 3);
    }
    #[test]
    fn a_different_connection_cannot_invoke_a_notification_action() {
        let mut slots = Slots {
            owner: Some(":1.9".into()),
            ..Slots::default()
        };
        slots.ids.insert("alarm".into(), 3);
        let mut action = signal(
            PATH,
            SERVICE,
            "ActionInvoked",
            vec![Value::U32(3), Value::Str("silence".into())],
        );
        action.sender = Some(":1.10".into());
        assert!(slots.receive(&action).is_none());
        action.sender = Some(":1.9".into());
        assert!(matches!(slots.receive(&action), Some(Event::Action { .. })));
    }
}
