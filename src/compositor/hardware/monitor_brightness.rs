//! Monitor DDC work has its own worker, independent of rendering and sleep.
//! Queues keep only the latest request per target. Physical I2C cannot be
//! universally cancelled: the fixed helper is killed/quarantined on a watchdog,
//! and no replacement is started until its death has been observed.

#[path = "monitor_brightness/codec.rs"]
mod codec;
#[path = "monitor_brightness/linux.rs"]
mod linux;
#[path = "monitor_brightness/topology.rs"]
mod topology;

use super::power_results::PowerResults;
use crate::desktop_protocol::{
    BrightnessControl, BrightnessKind, DesktopDisplay, PhysicalOutputTarget, PowerOperation,
    PowerOutcome, PowerResult,
};
use codec::Reading;
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread,
};
use topology::{Binding, Topology};

// The public power observation holds 64 controls; the keyboard worker can
// publish 16, so this independent worker owns the remaining capacity.
const MAX_TARGETS: usize = 48;

pub(crate) fn run_helper() -> i32 {
    linux::run_helper()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Unavailable,
    Changed,
    Cancelled,
    Timeout,
    Io,
    Reply,
    Busy,
}

impl Failure {
    fn outcome(self) -> PowerOutcome {
        match self {
            Self::Unavailable | Self::Cancelled => PowerOutcome::Unavailable,
            Self::Changed => PowerOutcome::DeviceChanged,
            Self::Busy => PowerOutcome::Busy,
            Self::Timeout | Self::Io | Self::Reply => PowerOutcome::Failed,
        }
    }
}

trait Transport: Send {
    fn read(&mut self, binding: &Binding, guard: &Guard) -> Result<Reading, Failure>;
    fn write(
        &mut self,
        binding: &Binding,
        level: u16,
        maximum: u16,
        guard: &Guard,
    ) -> Result<Reading, Failure>;
    fn quarantined(&mut self) -> bool {
        false
    }
    fn wait(&mut self, wake: &seeddesk_wait::Wake) -> std::io::Result<()> {
        seeddesk_wait::ready(
            wake,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever,
        )
        .map(|_| ())
    }
}

struct Guard {
    shared: Arc<Shared>,
    epoch: u64,
    wake: Arc<seeddesk_wait::Wake>,
}

impl Guard {
    fn check(&self) -> Result<(), Failure> {
        if self.shared.epoch.load(Ordering::Acquire) == self.epoch {
            Ok(())
        } else {
            Err(Failure::Cancelled)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct MonitorBrightnessSnapshot {
    pub controls: Vec<BrightnessControl>,
    pub last_result: Option<PowerResult>,
    /// A helper whose physical transfer has not ended. Readings are not
    /// writable until death is observed and a fresh refresh probes again.
    pub quarantined: bool,
}

#[derive(Clone)]
struct Pending {
    request: u64,
    level: u16,
    serial: u64,
}

#[derive(Default)]
struct State {
    active: bool,
    stopped: bool,
    targets: Vec<PhysicalOutputTarget>,
    dirty: bool,
    refresh: Option<(u64, u64)>,
    devices: BTreeMap<String, Binding>,
    pending: BTreeMap<String, Pending>,
    inflight: Option<(String, Pending)>,
    serial: u64,
    snapshot: MonitorBrightnessSnapshot,
}

struct Shared {
    state: Mutex<State>,
    epoch: AtomicU64,
    changed: seeddesk_wait::Signal,
    published: seeddesk_wait::Signal,
    results: PowerResults,
}

impl Shared {
    fn complete(&self, state: &mut State, result: PowerResult) {
        if self.results.complete(result) {
            state.snapshot.last_result = Some(result);
        }
    }
}

pub(super) struct MonitorBrightness {
    shared: Arc<Shared>,
}

impl MonitorBrightness {
    pub fn start() -> Self {
        let monitor = Self::inert();
        let shared = Arc::clone(&monitor.shared);
        if let Err(error) = thread::Builder::new()
            .name("monitor-brightness".into())
            .spawn(move || {
                let Ok(wake) = shared.changed.subscribe() else {
                    return;
                };
                let mut worker = Worker {
                    shared,
                    topology: topology::LinuxTopology,
                    transport: linux::LinuxTransport::default(),
                    wake,
                };
                loop {
                    let _ = worker.wake.clear();
                    if worker.shared.state.lock().unwrap().stopped {
                        break;
                    }
                    if worker.step() {
                        continue;
                    }
                    if worker.transport.wait(&worker.wake).is_err() {
                        break;
                    }
                    let quarantined = worker.transport.quarantined();
                    let mut state = worker.shared.state.lock().unwrap();
                    if state.snapshot.quarantined != quarantined {
                        state.snapshot.quarantined = quarantined;
                        worker.shared.published.notify();
                    }
                }
                // Dropping a quarantined transport may wait for physical I/O to
                // end, solely on this worker. No broker or sleep path joins it.
            })
        {
            tracing::warn!(event = "monitor_brightness_unavailable", error = %error);
            monitor.shared.state.lock().unwrap().stopped = true;
        }
        monitor
    }

    pub fn inert() -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                epoch: AtomicU64::new(1),
                changed: seeddesk_wait::Signal::new(),
                published: seeddesk_wait::Signal::new(),
                results: PowerResults::default(),
            }),
        }
    }

    /// The broker passes false before VT release, sleep preparation, and
    /// display power-off. Resume/reactivation schedules one fresh discovery.
    pub fn set_active(&self, active: bool) {
        let mut state = self.shared.state.lock().unwrap();
        if state.active == active {
            return;
        }
        state.active = active;
        self.invalidate(&mut state, PowerOutcome::Unavailable);
        state.dirty = active;
        for light in &mut state.snapshot.controls {
            light.writable = false;
        }
        drop(state);
        self.shared.changed.notify();
        self.shared.published.notify();
    }

    pub fn update_outputs(&self, displays: &[DesktopDisplay]) {
        self.update_targets(
            displays
                .iter()
                .filter_map(DesktopDisplay::physical_target)
                .collect(),
        );
    }

    fn update_targets(&self, mut targets: Vec<PhysicalOutputTarget>) {
        targets.sort_by(|a, b| a.name.cmp(&b.name));
        if targets.len() > MAX_TARGETS
            || targets.windows(2).any(|pair| pair[0].name == pair[1].name)
        {
            targets.clear();
        }
        let mut state = self.shared.state.lock().unwrap();
        if state.targets == targets {
            return;
        }
        self.invalidate(&mut state, PowerOutcome::DeviceChanged);
        state.targets = targets;
        state.devices.clear();
        state.snapshot.controls.clear();
        state.dirty = state.active;
        drop(state);
        self.shared.changed.notify();
        self.shared.published.notify();
    }

    fn invalidate(&self, state: &mut State, outcome: PowerOutcome) {
        self.shared.epoch.fetch_add(1, Ordering::AcqRel);
        let mut requests = state
            .pending
            .values()
            .cloned()
            .chain(state.inflight.as_ref().map(|(_, pending)| pending.clone()))
            .map(|pending| (pending.serial, pending.request))
            .chain(state.refresh.map(|(request, serial)| (serial, request)))
            .collect::<Vec<_>>();
        requests.sort_by_key(|(serial, _)| *serial);
        for (_, request) in requests {
            self.shared
                .complete(state, PowerResult { request, outcome });
        }
        state.pending.clear();
        state.inflight = None;
        state.refresh = None;
    }

    pub fn refresh(&self, request: u64) -> bool {
        self.submit(PowerOperation::RefreshBrightness {
            request,
            kind: BrightnessKind::Monitor,
        })
    }

    /// True means the request was taken, including a terminal refusal which
    /// is published at once. False means it belongs to another adapter.
    pub fn submit(&self, operation: PowerOperation) -> bool {
        if crate::desktop_protocol::validate_power_operation(&operation).is_err() {
            return false;
        }
        let mut state = self.shared.state.lock().unwrap();
        let (request, device, level) = match operation {
            PowerOperation::RefreshBrightness {
                request,
                kind: BrightnessKind::Monitor,
            } => (request, None, 0),
            PowerOperation::DeviceBrightness {
                request,
                device,
                level,
            } if device.starts_with("ddc:") => (request, Some(device), level),
            _ => return false,
        };
        if !self.shared.results.reserve(request) {
            return false;
        }
        state.serial = state.serial.saturating_add(1);
        let serial = state.serial;
        let outcome = if state.stopped || !state.active {
            Some(PowerOutcome::Unavailable)
        } else if let Some(device) = device {
            match state
                .snapshot
                .controls
                .iter()
                .find(|light| light.id == device)
            {
                None => Some(PowerOutcome::DeviceChanged),
                Some(_) if state.snapshot.quarantined => Some(PowerOutcome::Busy),
                Some(light) if !light.writable => Some(PowerOutcome::Unavailable),
                Some(light) if level > light.maximum || level > u32::from(u16::MAX) => {
                    Some(PowerOutcome::Failed)
                }
                Some(_) => {
                    if let Some(old) = state.pending.insert(
                        device,
                        Pending {
                            request,
                            level: level as u16,
                            serial,
                        },
                    ) {
                        self.shared.complete(
                            &mut state,
                            PowerResult {
                                request: old.request,
                                outcome: PowerOutcome::Busy,
                            },
                        );
                    }
                    None
                }
            }
        } else {
            if let Some((old, _)) = state.refresh.replace((request, serial)) {
                self.shared.complete(
                    &mut state,
                    PowerResult {
                        request: old,
                        outcome: PowerOutcome::Busy,
                    },
                );
            }
            state.dirty = true;
            None
        };
        if let Some(outcome) = outcome {
            self.shared
                .complete(&mut state, PowerResult { request, outcome });
        }
        drop(state);
        self.shared.changed.notify();
        self.shared.published.notify();
        true
    }

    pub fn snapshot(&self) -> MonitorBrightnessSnapshot {
        self.shared.state.lock().unwrap().snapshot.clone()
    }

    pub fn take_results(&self) -> Vec<PowerResult> {
        self.shared.results.drain()
    }

    pub fn publications(&self) -> Arc<seeddesk_wait::Wake> {
        self.shared
            .published
            .subscribe()
            .expect("watch monitor brightness publications")
    }
}

impl Drop for MonitorBrightness {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().unwrap();
        state.stopped = true;
        self.invalidate(&mut state, PowerOutcome::Unavailable);
        drop(state);
        self.shared.changed.notify();
    }
}

struct Worker<T, U> {
    shared: Arc<Shared>,
    topology: T,
    transport: U,
    wake: Arc<seeddesk_wait::Wake>,
}

enum Job {
    Discover {
        targets: Vec<PhysicalOutputTarget>,
        refresh: Option<(u64, u64)>,
    },
    Write {
        binding: Binding,
        pending: Pending,
        maximum: u16,
    },
}

impl<T: Topology, U: Transport> Worker<T, U> {
    fn step(&mut self) -> bool {
        let (job, epoch) = {
            let mut state = self.shared.state.lock().unwrap();
            if state.stopped || !state.active {
                return false;
            }
            let job = if state.dirty {
                state.dirty = false;
                Job::Discover {
                    targets: state.targets.clone(),
                    refresh: state.refresh,
                }
            } else if let Some((id, pending)) = state.pending.pop_first() {
                let Some(binding) = state.devices.get(&id).cloned() else {
                    self.shared.complete(
                        &mut state,
                        PowerResult {
                            request: pending.request,
                            outcome: PowerOutcome::DeviceChanged,
                        },
                    );
                    self.shared.published.notify();
                    return true;
                };
                let Some(maximum) = state
                    .snapshot
                    .controls
                    .iter()
                    .find(|light| light.id == id)
                    .map(|light| light.maximum as u16)
                else {
                    self.shared.complete(
                        &mut state,
                        PowerResult {
                            request: pending.request,
                            outcome: PowerOutcome::DeviceChanged,
                        },
                    );
                    self.shared.published.notify();
                    return true;
                };
                state.inflight = Some((id, pending.clone()));
                Job::Write {
                    binding,
                    pending,
                    maximum,
                }
            } else {
                return false;
            };
            (job, self.shared.epoch.load(Ordering::Acquire))
        };
        let guard = Guard {
            shared: Arc::clone(&self.shared),
            epoch,
            wake: Arc::clone(&self.wake),
        };
        match job {
            Job::Discover { targets, refresh } => {
                let found = self.discover(&targets, &guard);
                let quarantined = self.transport.quarantined();
                let mut state = self.shared.state.lock().unwrap();
                state.snapshot.quarantined = quarantined;
                if guard.check().is_err() {
                    return true;
                }
                let current_refresh = state.refresh == refresh;
                if current_refresh {
                    state.refresh = None;
                }
                state.devices.clear();
                state.snapshot.controls.clear();
                match found {
                    Ok(devices) => {
                        for (binding, reading) in devices {
                            let id = binding.id();
                            state.snapshot.controls.push(BrightnessControl {
                                id: id.clone(),
                                name: binding.target.name.clone(),
                                kind: BrightnessKind::Monitor,
                                level: u32::from(reading.level),
                                maximum: u32::from(reading.maximum),
                                writable: !quarantined,
                                output: Some(binding.target.name.clone()),
                            });
                            state.devices.insert(id, binding);
                        }
                        if let Some((request, _)) = refresh.filter(|_| current_refresh) {
                            let outcome = if state.devices.is_empty() {
                                PowerOutcome::Unavailable
                            } else {
                                PowerOutcome::Accepted
                            };
                            self.shared
                                .complete(&mut state, PowerResult { request, outcome });
                        }
                    }
                    Err(error) => {
                        if let Some((request, _)) = refresh.filter(|_| current_refresh) {
                            self.shared.complete(
                                &mut state,
                                PowerResult {
                                    request,
                                    outcome: error.outcome(),
                                },
                            );
                        }
                    }
                }
                // Discovery can revoke a formerly valid control. Its queued
                // requests must receive a refusal rather than silently vanish.
                let stale: Vec<_> = state
                    .pending
                    .keys()
                    .filter(|id| !state.devices.contains_key(*id))
                    .cloned()
                    .collect();
                for id in stale {
                    if let Some(pending) = state.pending.remove(&id) {
                        self.shared.complete(
                            &mut state,
                            PowerResult {
                                request: pending.request,
                                outcome: PowerOutcome::DeviceChanged,
                            },
                        );
                    }
                }
            }
            Job::Write {
                binding,
                pending,
                maximum,
            } => {
                let result = (|| {
                    guard.check()?;
                    self.topology.validate(&binding)?;
                    guard.check()?;
                    let reading = self
                        .transport
                        .write(&binding, pending.level, maximum, &guard)?;
                    self.topology.validate(&binding)?;
                    guard.check()?;
                    if reading.level != pending.level || reading.maximum != maximum {
                        return Err(Failure::Reply);
                    }
                    Ok(reading)
                })();
                let quarantined = self.transport.quarantined();
                let mut state = self.shared.state.lock().unwrap();
                state.snapshot.quarantined = quarantined;
                if guard.check().is_err() {
                    return true;
                }
                state.inflight = None;
                if quarantined {
                    let waiting: Vec<_> = state
                        .pending
                        .values()
                        .map(|pending| pending.request)
                        .collect();
                    for request in waiting {
                        self.shared.complete(
                            &mut state,
                            PowerResult {
                                request,
                                outcome: PowerOutcome::Busy,
                            },
                        );
                    }
                    state.pending.clear();
                    for light in &mut state.snapshot.controls {
                        light.writable = false;
                    }
                }
                // A superseded transfer may finish physically but cannot
                // replace the newer request's observation/result.
                if !state.pending.contains_key(&binding.id()) {
                    if let Ok(reading) = result {
                        if let Some(light) = state
                            .snapshot
                            .controls
                            .iter_mut()
                            .find(|light| light.id == binding.id())
                        {
                            light.level = u32::from(reading.level);
                        }
                    } else if matches!(result, Err(Failure::Changed)) {
                        state.devices.remove(&binding.id());
                        state
                            .snapshot
                            .controls
                            .retain(|light| light.id != binding.id());
                    }
                }
                let outcome = if state.pending.contains_key(&binding.id()) {
                    PowerOutcome::Busy
                } else {
                    result
                        .map(|_| PowerOutcome::Accepted)
                        .unwrap_or_else(Failure::outcome)
                };
                self.shared.complete(
                    &mut state,
                    PowerResult {
                        request: pending.request,
                        outcome,
                    },
                );
            }
        }
        self.shared.published.notify();
        true
    }

    fn discover(
        &mut self,
        targets: &[PhysicalOutputTarget],
        guard: &Guard,
    ) -> Result<Vec<(Binding, Reading)>, Failure> {
        guard.check()?;
        if self.transport.quarantined() {
            return Err(Failure::Busy);
        }
        let bindings = self.topology.discover(targets)?;
        if bindings.len() > MAX_TARGETS {
            return Err(Failure::Unavailable);
        }
        let mut ids = std::collections::BTreeSet::new();
        let mut buses = std::collections::BTreeSet::new();
        let mut fingerprints = std::collections::BTreeSet::new();
        for binding in &bindings {
            if !targets.contains(&binding.target)
                || binding.target.monitor_fingerprint.is_none()
                || !ids.insert(binding.id())
                || !buses.insert(binding.bus)
                || !fingerprints.insert(binding.target.monitor_fingerprint.clone())
            {
                return Err(Failure::Changed);
            }
        }
        let mut found = Vec::new();
        for binding in bindings {
            guard.check()?;
            if self.topology.validate(&binding).is_err() {
                continue;
            }
            let reading = self.transport.read(&binding, guard);
            guard.check()?;
            if self.transport.quarantined() {
                return Err(Failure::Busy);
            }
            if let Ok(reading) = reading {
                if reading.maximum != 0
                    && reading.level <= reading.maximum
                    && self.topology.validate(&binding).is_ok()
                {
                    found.push((binding, reading));
                }
            }
        }
        Ok(found)
    }
}

#[cfg(test)]
#[path = "monitor_brightness/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "monitor_brightness/topology_tests.rs"]
mod topology_tests;
