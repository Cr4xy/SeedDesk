//! NetworkMonitor v2, relaying the generation's existing NetworkManager facts.
//!
//! No helper joins the system bus or starts a connectivity test. A helper
//! lazily opens one opaque desktop-service subscription, receives the first
//! snapshot before answering queued reads, and emits the standard lowercase
//! `changed` signal for changes to the public facts. Unknown scalar facts
//! return an explicit error; in particular, a vanished provider is not offline.
//!
//! v3's GetStatus and CanReach are deliberately absent: supporting them would
//! require a separate reachability contract. See the public NetworkMonitor API:
//! https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.NetworkMonitor.html

use super::*;

pub use seeddesk_portal_contract::network::*;
const MAX_READS: usize = 32;

#[derive(Default)]
struct Reading {
    latest: Mutex<Option<Snapshot>>,
}

impl Reading {
    fn get(&self) -> Option<Snapshot> {
        *self
            .latest
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn update(&self, body: &[u8]) -> Result<()> {
        let update: Update = serde_json::from_slice(body)?;
        anyhow::ensure!(
            update.version == RELAY_VERSION && update.snapshot.valid(),
            "invalid network status reply"
        );
        self.set(update.snapshot);
        Ok(())
    }

    fn set(&self, snapshot: Snapshot) {
        *self
            .latest
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(snapshot);
    }
}

pub struct Monitor {
    policy: PolicyEndpoint,
    reading: Arc<Reading>,
    observed: Option<Snapshot>,
    stop: Option<Arc<seeddesk_wait::Flag>>,
    worker: Option<seeddesk_wait::Thread<()>>,
    disconnected: bool,
    started: bool,
    pending: Vec<Message>,
}

impl Monitor {
    pub fn new(policy: PolicyEndpoint) -> Self {
        Self {
            policy,
            reading: Arc::new(Reading::default()),
            observed: None,
            stop: None,
            worker: None,
            disconnected: false,
            started: false,
            pending: Vec::new(),
        }
    }

    fn start(&mut self) {
        if self.started || self.disconnected {
            return;
        }
        self.started = true;
        #[cfg(not(test))]
        {
            let policy = self.policy.clone();
            let reading = self.reading.clone();
            let Ok(stop) = seeddesk_wait::Flag::new().map(Arc::new) else {
                self.reading.set(Snapshot::default());
                return;
            };
            self.stop = Some(stop.clone());
            let spawned = seeddesk_wait::spawn(
                thread::Builder::new().name("portal-network".to_owned()),
                move || {
                    let body = serde_json::to_vec(&Subscribe {
                        service: SERVICE.to_owned(),
                        version: RELAY_VERSION,
                    })
                    .expect("fixed network subscription");
                    while !stop.is_raised() {
                        let _ = desktop_service::watch_cancellable(
                            policy.path(),
                            &body,
                            None,
                            &stop,
                            |body| reading.update(&body),
                        );
                        // Connection loss invalidates old facts, including while
                        // the desktop is restarting. Retry only the relay; no
                        // network or host provider is ever contacted here.
                        reading.set(Snapshot::default());
                        // sleep: exempt an unavailable abstract relay exposes
                        // no name-availability event. Retain its existing retry
                        // cadence; the stop descriptor wakes this wait at once.
                        if !retry_relay(&stop, &seeddesk_wait::Once::after(Duration::from_secs(5)))
                            .unwrap_or(false)
                        {
                            break;
                        }
                    }
                },
            );
            match spawned {
                Ok(worker) => self.worker = Some(worker),
                Err(_) => self.reading.set(Snapshot::default()),
            }
        }
        #[cfg(test)]
        let _ = &self.policy; // Tests inject serialized relay events, never the live desktop.
    }

    pub fn handle(&mut self, call: &Message) -> Option<Vec<Message>> {
        if call.path.as_deref() != Some(PORTAL_PATH) {
            return None;
        }
        let properties =
            call.is(PROPERTIES_INTERFACE, "Get") || call.is(PROPERTIES_INTERFACE, "GetAll");
        if properties && call.body.first().and_then(Value::as_str) == Some(INTERFACE) {
            return Some(vec![answer_static_properties(
                call,
                &[("version", Value::Uint32(VERSION))],
                &StaticProperties::simple(
                    "The network monitor has no such property.",
                    DBUS_INVALID_ARGS,
                    "The network property arguments are invalid.",
                ),
            )]);
        }
        if call.interface.as_deref() != Some(INTERFACE) {
            return None;
        }
        if !matches!(
            call.member.as_deref(),
            Some("GetAvailable" | "GetMetered" | "GetConnectivity")
        ) {
            return Some(vec![Message::error_to(
                call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "NetworkMonitor version 2 has no such method.",
            )]);
        }
        if !has_signature(call, "") {
            return Some(vec![Message::error_to(
                call,
                DBUS_INVALID_ARGS,
                "Network status reads take no arguments.",
            )]);
        }
        self.start();
        if let Some(snapshot) = self.reading.get() {
            return Some(vec![answer(call, snapshot)]);
        }
        if self.pending.len() >= MAX_READS {
            return Some(vec![Message::error_to(
                call,
                "org.freedesktop.portal.Error.Failed",
                "Too many network status reads are waiting.",
            )]);
        }
        self.pending.push(call.clone());
        Some(Vec::new())
    }

    pub fn poll(&mut self) -> Vec<Message> {
        let Some(snapshot) = self.reading.get() else {
            return Vec::new();
        };
        let mut messages = self
            .pending
            .drain(..)
            .map(|call| answer(&call, snapshot))
            .collect::<Vec<_>>();
        if self.observed != Some(snapshot) {
            self.observed = Some(snapshot);
            messages.push(Message::signal(PORTAL_PATH, INTERFACE, "changed"));
        }
        messages
    }

    pub fn sender_disconnected(&mut self, sender: &str) {
        self.pending
            .retain(|call| call.sender.as_deref() != Some(sender));
    }

    pub fn disconnect(&mut self) {
        self.disconnected = true;
        if let Some(stop) = &self.stop {
            stop.raise();
        }
        self.pending.clear();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn suppress_worker_for_test(&mut self) {
        self.started = true;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn receive_for_test(&self, body: &[u8]) -> Result<()> {
        self.reading.update(body)
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.disconnect();
        // Production Monitors belong to the private-bus portal helper, never
        // the compositor or application UI. Its terminal teardown owns the
        // join; ordinary disconnect only requests cancellation above.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn retry_relay(
    stop: &seeddesk_wait::Flag,
    bound: &impl seeddesk_wait::Bound,
) -> std::io::Result<bool> {
    seeddesk_wait::ready(stop, seeddesk_wait::Interest::Readable, bound)
        .map(|stopped| !stopped && !stop.is_raised())
}

fn answer(call: &Message, snapshot: Snapshot) -> Message {
    let value = match call.member.as_deref() {
        Some("GetAvailable") => snapshot.available.map(Value::Bool),
        Some("GetMetered") => snapshot.metered.map(Value::Bool),
        Some("GetConnectivity") => snapshot.connectivity.map(Value::Uint32),
        _ => None,
    };
    match value {
        Some(value) => Message::reply_to(call, vec![value]),
        None => Message::error_to(
            call,
            "org.freedesktop.portal.Error.Failed",
            "The network service has not established this status.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_relay_does_not_wait_out_the_reconnect_cadence() {
        seeddesk_test_seal::seal_test!();
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            "a disconnected network relay's stop flag",
            Duration::from_secs(30),
        );
        let stop = seeddesk_wait::Flag::new().unwrap();
        stop.raise();
        assert!(!retry_relay(&stop, &seeddesk_wait::Forever).unwrap());
    }

    #[test]
    fn disconnect_keeps_the_worker_owned_until_terminal_drop_joins_it() {
        seeddesk_test_seal::seal_test!();
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            "a network monitor's terminal worker join",
            Duration::from_secs(30),
        );
        let mut monitor = Monitor::new(PolicyEndpoint::at(PathBuf::from("@unused-network-test")));
        let stop = Arc::new(seeddesk_wait::Flag::new().unwrap());
        let release = Arc::new(seeddesk_wait::Flag::new().unwrap());
        let finished = Arc::new(AtomicBool::new(false));
        let (noticed, notice) = mpsc::channel();
        let worker_stop = stop.clone();
        let worker_release = release.clone();
        let worker_finished = finished.clone();
        monitor.stop = Some(stop.clone());
        monitor.worker = Some(
            seeddesk_wait::spawn(thread::Builder::new(), move || {
                seeddesk_wait::ready(
                    &*worker_stop,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_wait::Forever,
                )
                .unwrap();
                noticed.send(()).unwrap();
                seeddesk_wait::ready(
                    &*worker_release,
                    seeddesk_wait::Interest::Readable,
                    &seeddesk_wait::Forever,
                )
                .unwrap();
                worker_finished.store(true, Ordering::Release);
            })
            .unwrap(),
        );
        monitor.disconnect();
        notice.recv().unwrap();
        let stopped = stop.is_raised();
        let retained = monitor
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished());
        let prematurely_finished = finished.load(Ordering::Acquire);
        monitor.start();
        let restarted = monitor.started;
        release.raise();
        drop(monitor);
        assert!(stopped);
        assert!(retained);
        assert!(!prematurely_finished);
        assert!(!restarted, "disconnect cannot admit a new worker");
        assert!(finished.load(Ordering::Acquire));
    }
}
