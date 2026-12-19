//! Optional SensorProxy transport. The desktop owns when and how readings
//! affect a display; this worker owns only its bus connection and claims.
use crate::{
    dbus::{
        Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
        PROPERTIES_INTERFACE,
    },
    desktop_protocol::*,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeMap,
    os::fd::{AsFd, BorrowedFd},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const SERVICE: &str = "net.hadess.SensorProxy";
const OBJECT: &str = "/net/hadess/SensorProxy";
const CALL: crate::clock::Watchdog = crate::clock::Watchdog::named("broker.sensor_service_call");
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const RECONNECT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct SharedState {
    desired: SensorSubscriptions,
    revision: u64,
    stopped: bool,
    observation: SensorState,
}

struct Shared {
    state: Mutex<SharedState>,
    changed: seeddesk_wait::Signal,
    published: seeddesk_wait::Signal,
}

pub(super) struct SensorMonitor {
    shared: Arc<Shared>,
}

impl SensorMonitor {
    pub fn inert() -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(SharedState::default()),
                changed: seeddesk_wait::Signal::new(),
                published: seeddesk_wait::Signal::new(),
            }),
        }
    }

    pub fn start() -> Self {
        let monitor = Self::inert();
        let shared = Arc::clone(&monitor.shared);
        if let Err(error) = thread::Builder::new()
            .name("display-sensors".into())
            .spawn(move || {
                let Ok(wake) = shared.changed.subscribe() else {
                    return;
                };
                let mut last_error = None;
                while !shared.state.lock().unwrap().stopped {
                    let desired = shared.state.lock().unwrap().desired.clone();
                    if !desired.requested() {
                        let _ = seeddesk_wait::ready(
                            &*wake,
                            seeddesk_wait::Interest::Readable,
                            &seeddesk_wait::Forever,
                        );
                        let _ = wake.clear();
                        continue;
                    }
                    {
                        let mut state = shared.state.lock().unwrap();
                        state.observation = SensorState {
                            epoch: state.observation.epoch.saturating_add(1),
                            service: SensorServiceStatus::Connecting,
                            ..SensorState::default()
                        };
                    }
                    shared.published.notify();
                    if let Err(error) =
                        run(&shared, &wake, Path::new("/run/dbus/system_bus_socket"))
                    {
                        let detail = format!("{error:#}");
                        if last_error.as_ref() != Some(&detail) {
                            tracing::warn!(event = "display_sensor_unavailable", error = %error);
                            last_error = Some(detail);
                        }
                        let mut state = shared.state.lock().unwrap();
                        let epoch = state.observation.epoch.saturating_add(1);
                        state.observation = SensorState {
                            epoch,
                            service: SensorServiceStatus::Unavailable,
                            ..SensorState::default()
                        };
                        drop(state);
                        shared.published.notify();
                        // Reconnect only a requested, lost transport. Sensor samples
                        // and a healthy connection never have a recurring poll.
                        let retry =
                            crate::clock::behaviour_until(crate::clock::behaviour() + RECONNECT);
                        let _ =
                            seeddesk_wait::ready(&*wake, seeddesk_wait::Interest::Readable, &retry);
                        let _ = wake.clear();
                    } else {
                        last_error = None;
                    }
                }
            })
        {
            tracing::warn!(event = "display_sensor_unavailable", error = %error);
        }
        monitor
    }

    /// The broker has already removed claims that lack an active/on/live
    /// target. Revocation is visible immediately, even behind a slow bus call.
    pub fn subscribe(&self, desired: SensorSubscriptions) {
        if validate_sensor_subscriptions(&desired).is_err() {
            return;
        }
        let mut state = self.shared.state.lock().unwrap();
        if state.desired == desired {
            return;
        }
        state.revision = state.revision.saturating_add(1);
        let epoch = state.observation.epoch.saturating_add(1);
        state.observation = SensorState {
            epoch,
            ..SensorState::default()
        };
        if !desired.accelerometer {
            state.observation.orientation = None;
            state.observation.accelerometer = SensorClaim::Idle;
        }
        if !desired.ambient_light {
            state.observation.light = None;
            state.observation.ambient_light = SensorClaim::Idle;
        }
        state.desired = desired;
        drop(state);
        self.shared.changed.notify();
        self.shared.published.notify();
    }

    pub fn snapshot(&self) -> SensorState {
        self.shared.state.lock().unwrap().observation.clone()
    }
    pub fn publications(&self) -> Arc<seeddesk_wait::Wake> {
        self.shared
            .published
            .subscribe()
            .expect("watch display sensor publications")
    }
}

impl Drop for SensorMonitor {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().unwrap();
        state.stopped = true;
        state.desired = SensorSubscriptions::default();
        drop(state);
        self.shared.changed.notify();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sensor {
    Accelerometer,
    Light,
}

impl Sensor {
    const ALL: [Self; 2] = [Self::Accelerometer, Self::Light];
    fn method(self, claim: bool) -> &'static str {
        match (self, claim) {
            (Self::Accelerometer, true) => "ClaimAccelerometer",
            (Self::Accelerometer, false) => "ReleaseAccelerometer",
            (Self::Light, true) => "ClaimLight",
            (Self::Light, false) => "ReleaseLight",
        }
    }
    fn wanted(self, desired: &SensorSubscriptions) -> bool {
        desired.requested()
            && match self {
                Self::Accelerometer => desired.accelerometer,
                Self::Light => desired.ambient_light,
            }
    }
}

#[derive(Clone, Copy, Debug)]
enum Query {
    Properties,
    Claim(Sensor),
    Release(Sensor),
}

struct Pending {
    query: Query,
    deadline: Instant,
}

/// Pure claim/read reducer. Its pending map and owner fence make late replies
/// incapable of bringing a released sensor back into the published state.
struct Session {
    owner: String,
    state: SensorState,
    desired: SensorSubscriptions,
    pending: BTreeMap<u32, Pending>,
    orientation: Option<DisplayOrientation>,
    level: Option<f64>,
    unit: Option<AmbientLightUnit>,
    refresh: bool,
}

impl Session {
    fn releasing(&self, sensor: Sensor) -> bool {
        self.pending
            .values()
            .any(|call| matches!(call.query, Query::Release(releasing) if releasing == sensor))
    }
    fn claim(&mut self, sensor: Sensor) -> &mut SensorClaim {
        match sensor {
            Sensor::Accelerometer => &mut self.state.accelerometer,
            Sensor::Light => &mut self.state.ambient_light,
        }
    }
    fn has(&self, sensor: Sensor) -> bool {
        match sensor {
            Sensor::Accelerometer => self.state.has_accelerometer,
            Sensor::Light => self.state.has_ambient_light,
        }
    }

    fn reconcile(&mut self, desired: SensorSubscriptions) -> Vec<(Sensor, bool)> {
        let mut calls = Vec::new();
        for sensor in Sensor::ALL {
            let wanted = sensor.wanted(&desired) && self.has(sensor);
            let claim = *self.claim(sensor);
            if !wanted {
                if matches!(claim, SensorClaim::Claimed | SensorClaim::Pending) {
                    // A pending Claim and this Release share the same ordered
                    // connection. Forget the Claim's reply before sending it.
                    self.pending
                        .retain(|_, call| !matches!(call.query, Query::Claim(s) if s == sensor));
                    calls.push((sensor, false));
                }
                *self.claim(sensor) = SensorClaim::Idle;
                match sensor {
                    Sensor::Accelerometer => self.orientation = None,
                    Sensor::Light => {
                        self.level = None;
                        self.unit = None;
                    }
                }
            } else if !self.releasing(sensor)
                && (claim == SensorClaim::Idle
                    || (!sensor.wanted(&self.desired) && claim == SensorClaim::Refused))
            {
                *self.claim(sensor) = SensorClaim::Pending;
                match sensor {
                    Sensor::Accelerometer => self.orientation = None,
                    Sensor::Light => {
                        self.level = None;
                        self.unit = None;
                    }
                }
                calls.push((sensor, true));
            }
        }
        self.desired = desired;
        self.filter_readings();
        calls
    }

    fn filter_readings(&mut self) {
        let orientation = (self.state.accelerometer == SensorClaim::Claimed
            && self.state.has_accelerometer)
            .then_some(self.orientation)
            .flatten();
        let light =
            if self.state.ambient_light == SensorClaim::Claimed && self.state.has_ambient_light {
                self.level
                    .zip(self.unit)
                    .map(|(level, unit)| AmbientLightSample { level, unit })
                    .filter(|sample| sample.valid())
            } else {
                None
            };
        if self.state.orientation != orientation || self.state.light != light {
            self.state.sample_serial = self.state.sample_serial.saturating_add(1);
        }
        self.state.orientation = orientation;
        self.state.light = light;
    }

    fn properties(&mut self, properties: &Value, invalidated: &[Value]) {
        let invalid = |name: &str| invalidated.iter().any(|value| value.as_str() == Some(name));
        for (name, sensor) in [
            ("HasAccelerometer", Sensor::Accelerometer),
            ("HasAmbientLight", Sensor::Light),
        ] {
            let value = if invalid(name) {
                Some(false)
            } else {
                properties
                    .entry(name)
                    .map(|value| matches!(value, Value::Bool(true)))
            };
            if let Some(value) = value {
                match sensor {
                    Sensor::Accelerometer => self.state.has_accelerometer = value,
                    Sensor::Light => self.state.has_ambient_light = value,
                }
            }
        }
        if invalid("AccelerometerOrientation") {
            self.orientation = None;
        }
        if let Some(value) = properties.entry("AccelerometerOrientation") {
            self.orientation = match value.as_str() {
                Some("normal") => Some(DisplayOrientation::Landscape),
                Some("bottom-up") => Some(DisplayOrientation::Inverted),
                Some("left-up") => Some(DisplayOrientation::Portrait),
                Some("right-up") => Some(DisplayOrientation::PortraitLeft),
                _ => None,
            };
        }
        if invalid("LightLevelUnit") {
            self.unit = None;
        }
        if let Some(value) = properties.entry("LightLevelUnit") {
            self.unit = match value.as_str() {
                Some("lux") => Some(AmbientLightUnit::Lux),
                Some("vendor") => Some(AmbientLightUnit::Vendor),
                _ => None,
            };
        }
        if invalid("LightLevel") {
            self.level = None;
        }
        if let Some(value) = properties.entry("LightLevel") {
            self.level = match value {
                Value::Double(level) if level.is_finite() && *level >= 0.0 => Some(*level),
                _ => None,
            };
        }
        if !invalidated.is_empty() {
            self.refresh = true;
        }
        self.filter_readings();
    }

    fn message(&mut self, message: Message) -> Result<()> {
        if message.kind == MessageKind::Signal
            && message.sender.as_deref() == Some(BUS_SERVICE)
            && message.path.as_deref() == Some(BUS_PATH)
            && message.is(BUS_INTERFACE, "NameOwnerChanged")
            && message.body.first().and_then(Value::as_str) == Some(SERVICE)
        {
            if message.body.get(2).and_then(Value::as_str) != Some(self.owner.as_str()) {
                bail!("sensor service owner changed");
            }
            return Ok(());
        }
        if message.sender.as_deref() != Some(self.owner.as_str()) {
            return Ok(());
        }
        if message.kind == MessageKind::Signal
            && message.path.as_deref() == Some(OBJECT)
            && message.is(PROPERTIES_INTERFACE, "PropertiesChanged")
        {
            if let [Value::Str(interface), properties, invalidated] = message.body.as_slice() {
                if interface == SERVICE {
                    self.properties(properties, invalidated.as_array().unwrap_or(&[]));
                }
            }
            return Ok(());
        }
        if !matches!(message.kind, MessageKind::MethodReturn | MessageKind::Error) {
            return Ok(());
        }
        let Some(call) = message
            .reply_serial
            .and_then(|serial| self.pending.remove(&serial))
        else {
            return Ok(());
        };
        let success = message.kind == MessageKind::MethodReturn;
        match call.query {
            Query::Properties => {
                ensure!(success, "sensor properties unavailable");
                let [properties] = message.body.as_slice() else {
                    bail!("invalid sensor properties reply");
                };
                ensure!(
                    properties.as_array().is_some(),
                    "invalid sensor property dictionary"
                );
                self.state.has_accelerometer = false;
                self.state.has_ambient_light = false;
                self.orientation = None;
                self.level = None;
                self.unit = None;
                self.properties(properties, &[]);
            }
            Query::Claim(sensor) => {
                *self.claim(sensor) = if success && message.body.is_empty() {
                    SensorClaim::Claimed
                } else {
                    SensorClaim::Refused
                };
                // Claim starts hardware updates; fetch once so the initial
                // reading cannot come from a previous released claim.
                self.refresh |= success;
            }
            Query::Release(_) => {
                // Closing the connection also releases claims. Do that if a
                // provider refuses its release rather than leaving it polling.
                ensure!(success && message.body.is_empty(), "sensor release refused");
            }
        }
        self.filter_readings();
        Ok(())
    }
}

fn run(shared: &Shared, wake: &seeddesk_wait::Wake, path: &Path) -> Result<()> {
    let mut bus =
        crate::socket_end::EndOnDrop::new(Connection::open(path, unsafe { libc::geteuid() })?);
    for rule in [
        "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='net.hadess.SensorProxy'",
        "type='signal',sender='net.hadess.SensorProxy',path='/net/hadess/SensorProxy',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
    ] {
        let serial = bus.send(Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch").with_body(vec![Value::Str(rule.into())]))?;
        let reply = bus.await_reply(serial)?;
        ensure!(reply.sender.as_deref() == Some(BUS_SERVICE), "sensor match came from another sender");
    }
    // Only a deliberate requested subscription gets this far. Bus activation
    // uses the already installed optional service, never an installer.
    let serial = bus.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "StartServiceByName")
            .with_body(vec![Value::Str(SERVICE.into()), Value::Uint32(0)]),
    )?;
    let _activation = bus.await_reply(serial);
    let serial = bus.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
            .with_body(vec![Value::Str(SERVICE.into())]),
    )?;
    let revision = shared.state.lock().unwrap().revision;
    let lookup = bus.await_reply(serial);
    let mut owner = lookup
        .ok()
        .filter(|reply| reply.sender.as_deref() == Some(BUS_SERVICE))
        .and_then(|reply| {
            reply
                .body
                .first()
                .and_then(Value::as_str)
                .filter(|name| name.starts_with(':'))
                .map(str::to_owned)
        });
    // A missing installed service has a healthy bus. Subscribe to its arrival
    // instead of repeatedly activating it or logging a recurring absence.
    while owner.is_none() {
        {
            let mut state = shared.state.lock().unwrap();
            if state.stopped || state.revision != revision || !state.desired.requested() {
                return Ok(());
            }
            if state.observation.service != SensorServiceStatus::Unavailable {
                state.observation.service = SensorServiceStatus::Unavailable;
                shared.published.notify();
            }
        }
        for message in bus.receive()? {
            if message.kind == MessageKind::Signal
                && message.sender.as_deref() == Some(BUS_SERVICE)
                && message.path.as_deref() == Some(BUS_PATH)
                && message.is(BUS_INTERFACE, "NameOwnerChanged")
                && message.body.first().and_then(Value::as_str) == Some(SERVICE)
            {
                owner = message
                    .body
                    .get(2)
                    .and_then(Value::as_str)
                    .filter(|name| name.starts_with(':'))
                    .map(str::to_owned);
            }
        }
        ensure!(
            !bus.is_closed(),
            "sensor bus disconnected while waiting for the service"
        );
        if owner.is_some() {
            break;
        }
        bus.flush()?;
        let socket = unsafe { BorrowedFd::borrow_raw(bus.fd()) };
        let mut descriptors = vec![
            (socket, seeddesk_wait::Interest::Readable),
            (wake.as_fd(), seeddesk_wait::Interest::Readable),
        ];
        if bus.wants_write() {
            descriptors.push((socket, seeddesk_wait::Interest::Writable));
        }
        seeddesk_wait::first_ready(&descriptors, &seeddesk_wait::Forever)?;
        wake.clear()?;
    }
    let owner = owner.context("sensor service has no owner")?;
    let (desired, revision) = {
        let state = shared.state.lock().unwrap();
        (state.desired.clone(), state.revision)
    };
    if !desired.requested() {
        return Ok(());
    }
    let epoch = shared
        .state
        .lock()
        .unwrap()
        .observation
        .epoch
        .saturating_add(1);
    let mut session = Session {
        owner,
        state: SensorState {
            service: SensorServiceStatus::Connected,
            target: desired.target.clone(),
            epoch,
            ..SensorState::default()
        },
        desired: SensorSubscriptions::default(),
        pending: BTreeMap::new(),
        orientation: None,
        level: None,
        unit: None,
        refresh: true,
    };
    loop {
        let (desired, stopped, current_revision) = {
            let state = shared.state.lock().unwrap();
            (state.desired.clone(), state.stopped, state.revision)
        };
        // Changing physical custody needs a new connection. Release every held
        // or pending claim before dropping it; disconnect is the final fence.
        let ending =
            stopped || desired.target != session.state.target || revision != current_revision;
        let effective = if ending {
            SensorSubscriptions::default()
        } else {
            desired.clone()
        };
        for (sensor, claim) in session.reconcile(effective) {
            let query = if claim {
                Query::Claim(sensor)
            } else {
                Query::Release(sensor)
            };
            let serial = bus.send(Message::call(
                &session.owner,
                OBJECT,
                SERVICE,
                sensor.method(claim),
            ))?;
            session.pending.insert(
                serial,
                Pending {
                    query,
                    deadline: CALL.deadline(CALL_TIMEOUT),
                },
            );
        }
        bus.flush()?;
        if ending {
            return Ok(());
        }
        if session.refresh
            && !session
                .pending
                .values()
                .any(|call| matches!(call.query, Query::Properties))
        {
            session.refresh = false;
            let serial = bus.send(
                Message::call(&session.owner, OBJECT, PROPERTIES_INTERFACE, "GetAll")
                    .with_body(vec![Value::Str(SERVICE.into())]),
            )?;
            session.pending.insert(
                serial,
                Pending {
                    query: Query::Properties,
                    deadline: CALL.deadline(CALL_TIMEOUT),
                },
            );
        }
        for message in bus.receive()? {
            session.message(message)?;
        }
        ensure!(!bus.is_closed(), "sensor bus disconnected");
        if session
            .pending
            .values()
            .any(|call| CALL.now() >= call.deadline)
        {
            bail!("sensor service did not answer");
        }
        let needs_reconcile = Sensor::ALL.into_iter().any(|sensor| {
            let claim = match sensor {
                Sensor::Accelerometer => session.state.accelerometer,
                Sensor::Light => session.state.ambient_light,
            };
            let wanted = sensor.wanted(&desired) && session.has(sensor);
            (wanted && claim == SensorClaim::Idle && !session.releasing(sensor))
                || (!wanted && matches!(claim, SensorClaim::Pending | SensorClaim::Claimed))
        });
        let mut state = shared.state.lock().unwrap();
        if state.desired == desired && !state.stopped && state.observation != session.state {
            validate_sensor_state(&session.state)?;
            state.observation = session.state.clone();
            shared.published.notify();
        }
        drop(state);
        let can_refresh = session.refresh
            && !session
                .pending
                .values()
                .any(|call| matches!(call.query, Query::Properties));
        if needs_reconcile || can_refresh || bus.has_buffered_message() {
            continue;
        }
        // Connection exposes its owned descriptor for a bounded multi-source
        // wait. It remains alive and unchanged until this wait returns.
        let socket = unsafe { BorrowedFd::borrow_raw(bus.fd()) };
        let mut descriptors = vec![
            (socket, seeddesk_wait::Interest::Readable),
            (wake.as_fd(), seeddesk_wait::Interest::Readable),
        ];
        if bus.wants_write() {
            descriptors.push((socket, seeddesk_wait::Interest::Writable));
        }
        if let Some(deadline) = session.pending.values().map(|call| call.deadline).min() {
            seeddesk_wait::first_ready(&descriptors, &CALL.until(deadline))?;
        } else {
            seeddesk_wait::first_ready(&descriptors, &seeddesk_wait::Forever)?;
        }
        wake.clear()?;
    }
}

#[cfg(test)]
#[path = "sensor_service_tests.rs"]
mod tests;
