//! Watches NetworkManager over D-Bus for Reach updates, falling back to Unknown (and re-attaching
//! via bus socket / NameOwnerChanged) if NM or the system bus is absent.
//! Reads only NM's overall State, ignoring NM's Connectivity check because distros/users may
//! disable it or block its probe server while app endpoints remain reachable.

use std::time::Duration;

use super::Reach;
use crate::dbus::{self, Connection, Message, Value};

pub const SERVICE: &str = "org.freedesktop.NetworkManager";
const OBJECT: &str = "/org/freedesktop/NetworkManager";
const INTERFACE: &str = SERVICE;

const BUS: &str = "org.freedesktop.DBus";
const BUS_OBJECT: &str = "/org/freedesktop/DBus";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// How long one call to the bus may take. NetworkManager answers a property
/// in a moment; this is for a bus or a manager that has stopped answering.
const CALL_PATIENCE: Duration = Duration::from_secs(10);

/// How long the thread waits for a signal before it looks again whether it
/// is still wanted, by saying the reach once more to whoever follows it.
const QUIET: Duration = Duration::from_secs(300);

/// How long the thread waits before connecting to a system bus that could
/// not be reached, unless its socket appearing says sooner.
const RECONNECT: Duration = Duration::from_secs(60);

/// Maps NetworkManager NMState: 60 (CONNECTED_SITE) and 70 (CONNECTED_GLOBAL) are Online.
#[must_use]
pub const fn reach_of(state: u64) -> Reach {
    match state {
        60 | 70 => Reach::Online,
        10 | 20 | 30 | 40 | 50 => Reach::Offline,
        _ => Reach::Unknown,
    }
}

/// What following NetworkManager needs of a bus connection, so that the
/// conversation can be proven without one.
pub(crate) trait Bus {
    fn call(&mut self, request: Message) -> dbus::Result<Message>;
    fn next(&mut self, patience: Duration) -> dbus::Result<Option<Message>>;
}

impl Bus for Connection {
    fn call(&mut self, request: Message) -> dbus::Result<Message> {
        self.call_with_timeout(request, &mut dbus::NoCalls, CALL_PATIENCE)
    }

    fn next(&mut self, patience: Duration) -> dbus::Result<Option<Message>> {
        self.wait_for_message(patience)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    Unwanted,
    Lost,
}

pub(crate) struct Teller<F> {
    told: F,
    last: Option<Reach>,
}

impl<F: FnMut(Reach) -> bool> Teller<F> {
    pub(crate) const fn new(told: F) -> Self {
        Self { told, last: None }
    }

    pub(crate) fn tell(&mut self, reach: Reach) -> bool {
        if self.last == Some(reach) {
            return true;
        }
        self.last = Some(reach);
        (self.told)(reach)
    }

    /// Say the last reach again, which only asks whether anybody still
    /// listens.
    fn again(&mut self) -> bool {
        (self.told)(self.last.unwrap_or_default())
    }
}

fn listen(bus: &mut impl Bus) -> dbus::Result<()> {
    for rule in [
        format!("type='signal',sender='{SERVICE}',interface='{INTERFACE}',member='StateChanged'"),
        format!(
            "type='signal',sender='{BUS}',interface='{BUS}',member='NameOwnerChanged',arg0='{SERVICE}'"
        ),
    ] {
        bus.call(Message::call(
            BUS,
            BUS_OBJECT,
            BUS,
            "AddMatch",
            vec![Value::Str(rule)],
        ))?;
    }
    Ok(())
}

/// The manager's state as it stands. A manager that is not running — the
/// bus answering that nobody has its name — is unknown; only a connection
/// that ended is an error.
fn state(bus: &mut impl Bus) -> dbus::Result<Reach> {
    let asked = bus.call(Message::call(
        SERVICE,
        OBJECT,
        PROPERTIES,
        "Get",
        vec![
            Value::Str(INTERFACE.to_owned()),
            Value::Str("State".to_owned()),
        ],
    ));
    match asked {
        Ok(answer) => Ok(answer
            .body
            .first()
            .and_then(Value::as_u64)
            .map_or(Reach::Unknown, reach_of)),
        Err(dbus::Error::Remote { .. }) => Ok(Reach::Unknown),
        Err(error) => Err(error),
    }
}

pub(crate) fn follow_bus<F: FnMut(Reach) -> bool>(
    bus: &mut impl Bus,
    teller: &mut Teller<F>,
) -> Ended {
    if listen(bus).is_err() {
        return Ended::Lost;
    }
    match state(bus) {
        Ok(reach) => {
            if !teller.tell(reach) {
                return Ended::Unwanted;
            }
        }
        Err(_) => return Ended::Lost,
    }
    loop {
        let message = match bus.next(QUIET) {
            Ok(Some(message)) => message,
            Ok(None) => {
                if !teller.again() {
                    return Ended::Unwanted;
                }
                continue;
            }
            Err(_) => return Ended::Lost,
        };
        if message.kind != dbus::MESSAGE_TYPE_SIGNAL {
            continue;
        }
        let reach = match message.addressed() {
            (INTERFACE, "StateChanged") => message
                .body
                .first()
                .and_then(Value::as_u64)
                .map_or(Reach::Unknown, reach_of),
            (BUS, "NameOwnerChanged") => {
                let named = message.body.first().and_then(Value::as_str) == Some(SERVICE);
                if !named {
                    continue;
                }
                match message.body.get(2).and_then(Value::as_str) {
                    // Let go of: the manager stopped.
                    Some("") | None => Reach::Unknown,
                    // Taken: a manager started, and says its state when asked.
                    Some(_) => match state(bus) {
                        Ok(reach) => reach,
                        Err(_) => return Ended::Lost,
                    },
                }
            }
            _ => continue,
        };
        if !teller.tell(reach) {
            return Ended::Unwanted;
        }
    }
}

/// Spawns the "network-reach" thread, invoking told on initial state and changes while it returns
/// true.
/// told may be re-invoked with an unchanged Reach during quiet periods as a liveness check; treat
/// it as current state, not an edge event.
pub fn follow(told: impl FnMut(Reach) -> bool + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("network-reach".to_owned())
        .spawn(move || run(Teller::new(told)))
        .map(drop)
}

pub fn follow_on_loop<D: 'static>(
    handle: &calloop::LoopHandle<'static, D>,
    mut changed: impl FnMut(Reach, &mut D) + 'static,
) -> std::io::Result<()> {
    let (sender, receiver) = calloop::channel::channel::<Reach>();
    handle
        .insert_source(receiver, move |event, (), data: &mut D| {
            if let calloop::channel::Event::Msg(reach) = event {
                changed(reach, data);
            }
        })
        .map_err(|error| std::io::Error::other(error.error))?;
    follow(move |reach| sender.send(reach).is_ok())
}

fn run<F: FnMut(Reach) -> bool>(mut teller: Teller<F>) {
    loop {
        if let Ok(mut bus) = Connection::system() {
            if follow_bus(&mut bus, &mut teller) == Ended::Unwanted {
                return;
            }
        }
        if !teller.tell(Reach::Unknown) {
            return;
        }
        await_bus();
    }
}

/// Wait until the system bus's socket is made again, or [`RECONNECT`]
/// passed: a bus restarting makes its socket anew, and one that never went
/// away is tried again after a while.
fn await_bus() {
    let until = std::time::Instant::now() + RECONNECT;
    let bound = || until.checked_duration_since(std::time::Instant::now());
    let followed = crate::watch::Watcher::new().and_then(|watcher| {
        watcher.file(dbus::SYSTEM_BUS_PATH)?;
        Ok(watcher)
    });
    match followed {
        Ok(watcher) => {
            let _ = watcher.wait(&bound);
        }
        Err(_) => {
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt nothing can follow the system bus's socket, so
            // nothing announces the bus coming back
            let _ = crate::wait::pause(&bound);
        }
    }
}
