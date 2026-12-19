//! Account-owned power-profile observation and pinned keyboard LED controls.
//! The two workers never share a bus, device call or wait with sleep handling.
use super::power_results::PowerResults;
use super::service_user_bus::{BusIdentity, UserBus};
use super::session_brightness::{BrightnessWriter, SessionBrightness};
use crate::desktop_protocol::{
    validate_power_operation, BrightnessControl, BrightnessKind, PowerOperation, PowerOutcome,
    PowerProfiles, PowerResult,
};
use std::{
    os::fd::{AsFd, BorrowedFd},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

#[path = "power_controls/keyboard.rs"]
mod keyboard;
#[path = "power_controls/profiles.rs"]
mod profiles;
#[cfg(test)]
#[path = "power_controls/tests.rs"]
mod tests;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PowerControlSnapshot {
    pub profiles: Option<PowerProfiles>,
    pub keyboard_controls: Vec<BrightnessControl>,
    pub last_result: Option<PowerResult>,
}

#[derive(Default)]
struct Desired {
    active: AtomicBool,
    epoch: AtomicU64,
    stopped: AtomicBool,
    changed: seeddesk_wait::Signal,
}

struct Command {
    operation: PowerOperation,
    epoch: u64,
}

impl Desired {
    fn admits(&self, command: &Command) -> bool {
        self.active.load(Ordering::Acquire)
            && self.epoch.load(Ordering::Acquire) == command.epoch
            && !self.stopped.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<PowerControlSnapshot>,
    published: seeddesk_wait::Signal,
    results: PowerResults,
}

impl Shared {
    fn update(&self, update: impl FnOnce(&mut PowerControlSnapshot)) {
        let mut state = self.state.lock().unwrap();
        let before = state.clone();
        update(&mut state);
        let changed = *state != before;
        drop(state);
        if changed {
            self.published.notify();
        }
    }

    fn result(&self, operation: &PowerOperation, outcome: PowerOutcome) {
        if let Some(request) = operation.request() {
            self.complete(PowerResult { request, outcome });
        }
    }

    fn complete(&self, result: PowerResult) {
        if self.results.complete(result) {
            self.update(|state| state.last_result = Some(result));
        }
    }
}

pub(super) struct PowerControlMonitor {
    desired: Arc<Desired>,
    shared: Arc<Shared>,
    profiles: SyncSender<Command>,
    keyboard: SyncSender<Command>,
}

impl PowerControlMonitor {
    pub fn start() -> Self {
        Self::start_with(
            "/run/dbus/system_bus_socket".into(),
            "/sys/class/leds".into(),
            BusIdentity::DesktopLogin,
            None,
        )
    }

    /// No host services or devices are opened by a sealed test's default monitor.
    #[cfg(test)]
    pub fn inert() -> Self {
        let (profiles, _) = mpsc::sync_channel(1);
        let (keyboard, _) = mpsc::sync_channel(1);
        Self {
            desired: Arc::default(),
            shared: Arc::default(),
            profiles,
            keyboard,
        }
    }

    #[cfg(test)]
    pub fn harnessed(bus_path: PathBuf, led_root: PathBuf, login: &str) -> Self {
        Self::start_with(
            bus_path,
            led_root,
            BusIdentity::Test,
            Some(login.to_owned()),
        )
    }

    fn start_with(
        bus_path: PathBuf,
        led_root: PathBuf,
        identity: BusIdentity,
        login: Option<String>,
    ) -> Self {
        let desired = Arc::new(Desired::default());
        let shared = Arc::new(Shared::default());
        let (profiles, profile_commands) = mpsc::sync_channel(8);
        let (keyboard, keyboard_commands) = mpsc::sync_channel(8);
        let writer = SessionBrightness::new(bus_path.clone(), identity, login);
        for (name, work) in [
            (
                "power-profiles",
                Box::new(move |desired: Arc<Desired>, shared: Arc<Shared>| {
                    profile_worker(desired, shared, profile_commands, bus_path, identity);
                }) as Box<dyn FnOnce(Arc<Desired>, Arc<Shared>) + Send>,
            ),
            (
                "keyboard-light",
                Box::new(move |desired: Arc<Desired>, shared: Arc<Shared>| {
                    keyboard_worker(desired, shared, keyboard_commands, led_root, writer);
                }),
            ),
        ] {
            let desired = Arc::clone(&desired);
            let shared = Arc::clone(&shared);
            if let Err(error) = thread::Builder::new()
                .name(name.into())
                .spawn(move || work(desired, shared))
            {
                tracing::warn!(event = "power_control_worker_unavailable", worker = name, %error);
            }
        }
        Self {
            desired,
            shared,
            profiles,
            keyboard,
        }
    }

    /// The broker supplies its active-seat observation, never the generation.
    /// An operation queued in an earlier active period cannot run after a switch.
    pub fn set_active(&self, active: bool) {
        if self.desired.active.swap(active, Ordering::AcqRel) != active {
            self.desired.epoch.fetch_add(1, Ordering::AcqRel);
            self.desired.changed.notify();
        }
    }

    pub fn snapshot(&self) -> PowerControlSnapshot {
        self.shared.state.lock().unwrap().clone()
    }

    pub fn take_results(&self) -> Vec<PowerResult> {
        self.shared.results.drain()
    }

    pub fn publications(&self) -> Arc<seeddesk_wait::Wake> {
        self.shared
            .published
            .subscribe()
            .expect("watch power-control publications")
    }

    /// False means this monitor did not queue the operation. The caller owns
    /// routing unsupported operations and publishing a queue refusal.
    pub fn submit(&self, operation: PowerOperation) -> bool {
        if validate_power_operation(&operation).is_err() {
            return false;
        }
        let sender = match &operation {
            PowerOperation::Profile { .. } => &self.profiles,
            PowerOperation::DeviceBrightness { device, .. } if device.starts_with("kbd:") => {
                &self.keyboard
            }
            PowerOperation::RefreshBrightness {
                kind: BrightnessKind::Keyboard,
                ..
            } => &self.keyboard,
            _ => return false,
        };
        let command = Command {
            operation,
            epoch: self.desired.epoch.load(Ordering::Acquire),
        };
        let request = command.operation.request().unwrap();
        if !self.shared.results.reserve(request) {
            return false;
        }
        // An inactive request must remain refused even if the worker sees the
        // next active period before it consumes the queue.
        if !self.desired.admits(&command) {
            self.shared
                .result(&command.operation, PowerOutcome::Unavailable);
            return true;
        }
        let submitted = sender.try_send(command).is_ok();
        if submitted {
            self.desired.changed.notify();
        } else {
            self.shared.results.discard(request);
        }
        submitted
    }
}

impl Drop for PowerControlMonitor {
    fn drop(&mut self) {
        self.desired.stopped.store(true, Ordering::Release);
        self.desired.changed.notify();
    }
}

fn keyboard_worker(
    desired: Arc<Desired>,
    shared: Arc<Shared>,
    commands: Receiver<Command>,
    root: PathBuf,
    mut writer: impl BrightnessWriter,
) {
    let Ok(woken) = desired.changed.subscribe() else {
        return;
    };
    let mut devices = keyboard::KeyboardDevices::new(root);
    while !desired.stopped.load(Ordering::Acquire) {
        devices.refresh();
        while let Ok(command) = commands.try_recv() {
            let outcome = if !desired.admits(&command) {
                PowerOutcome::Unavailable
            } else {
                match &command.operation {
                    PowerOperation::DeviceBrightness { device, level, .. } => {
                        devices.write(device, *level, &mut writer, || desired.admits(&command))
                    }
                    PowerOperation::RefreshBrightness {
                        kind: BrightnessKind::Keyboard,
                        ..
                    } => {
                        devices.refresh();
                        PowerOutcome::Accepted
                    }
                    _ => PowerOutcome::Unavailable,
                }
            };
            shared.result(&command.operation, outcome);
        }
        shared.update(|state| state.keyboard_controls = devices.snapshot());
        // Drivers omit brightness-change notifications; poll every 1s for firmware keys and
        // hotplug.
        let due = crate::clock::behaviour_until(crate::clock::behaviour() + Duration::from_secs(1));
        let _ = seeddesk_wait::ready(&*woken, seeddesk_wait::Interest::Readable, &due);
        let _ = woken.clear();
    }
}

fn profile_worker(
    desired: Arc<Desired>,
    shared: Arc<Shared>,
    commands: Receiver<Command>,
    path: PathBuf,
    identity: BusIdentity,
) {
    let Ok(woken) = desired.changed.subscribe() else {
        return;
    };
    while !desired.stopped.load(Ordering::Acquire) {
        let connected = UserBus::open(&path, identity).and_then(|mut user| {
            let mut client = profiles::ProfileClient::start(&mut user.bus)?;
            let running = (|| -> anyhow::Result<()> {
                while !desired.stopped.load(Ordering::Acquire) {
                    while let Ok(command) = commands.try_recv() {
                        client.submit(&mut user.bus, command, &desired)?;
                    }
                    client.step(&mut user.bus, &desired)?;
                    for result in client.take_results() {
                        shared.complete(result);
                    }
                    let _ = client.result.take();
                    shared.update(|state| {
                        state.profiles = client.profiles.clone();
                    });
                    if user.bus.has_buffered_message() {
                        continue;
                    }
                    let due = client.wait_bound();
                    // SAFETY: the connection owns this fd for the complete wait.
                    let socket = unsafe { BorrowedFd::borrow_raw(user.bus.fd()) };
                    let mut interests = vec![
                        (socket, seeddesk_wait::Interest::Readable),
                        (woken.as_fd(), seeddesk_wait::Interest::Readable),
                    ];
                    if user.bus.wants_write() {
                        interests.push((socket, seeddesk_wait::Interest::Writable));
                    }
                    seeddesk_wait::first_ready(&interests, &due)?;
                    let _ = woken.clear();
                }
                Ok(())
            })();
            if running.is_err() {
                client.disconnected();
                for result in client.take_results() {
                    shared.complete(result);
                }
                shared.update(|state| {
                    state.profiles = None;
                });
            }
            running
        });
        if let Err(error) = connected {
            tracing::warn!(event = "power_profiles_unavailable", %error);
            shared.update(|state| state.profiles = None);
        }
        let retry = crate::clock::behaviour_until(crate::clock::behaviour() + profiles::RETRY);
        while !desired.stopped.load(Ordering::Acquire) {
            while let Ok(command) = commands.try_recv() {
                shared.result(&command.operation, PowerOutcome::Unavailable);
            }
            match seeddesk_wait::ready(&*woken, seeddesk_wait::Interest::Readable, &retry) {
                Ok(true) => {
                    let _ = woken.clear();
                }
                Ok(false) | Err(_) => break,
            }
        }
    }
}
