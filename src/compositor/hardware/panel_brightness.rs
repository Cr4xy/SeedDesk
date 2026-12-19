//! Native built-in panel backlights. The kernel's device ancestry, EDID and
//! broker incarnation must all agree; a connector name alone authorizes no I/O.
use super::power_results::PowerResults;
use super::service_user_bus::BusIdentity;
use super::session_brightness::{BrightnessWriter, SessionBrightness, BACKLIGHT};
use crate::desktop_protocol::*;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
};

#[derive(Clone)]
struct Binding {
    light: PanelBacklight,
    path: PathBuf,
    connector: PathBuf,
    legacy_id: String,
    device: u64,
    inode: u64,
}

struct Topology {
    backlights: PathBuf,
    drm: PathBuf,
}

impl Topology {
    fn discover(&self, targets: &[PhysicalOutputTarget]) -> Vec<Binding> {
        let Ok(entries) = fs::read_dir(&self.backlights) else {
            return Vec::new();
        };
        let connectors: Vec<_> = targets
            .iter()
            .filter(|target| validate_sensor_target(target).is_ok())
            .filter_map(|target| {
                let connector = fs::canonicalize(self.drm.join(&target.name)).ok()?;
                Self::monitor_matches(&connector, target).then_some((target, connector))
            })
            .collect();
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.is_empty()
                || name.len() > 128
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-. ".contains(&b))
            {
                continue;
            }
            let Ok(device) = fs::canonicalize(path.join("device")) else {
                continue;
            };
            let matching: Vec<_> = connectors
                .iter()
                .filter(|(_, connector)| device == *connector || device.starts_with(connector))
                .collect();
            // Sharing just the GPU ancestor does not prove which panel this
            // backlight drives. Neither does a friendly backlight name.
            let [(target, connector)] = matching.as_slice() else {
                continue;
            };
            let Ok(metadata) = fs::metadata(&path) else {
                continue;
            };
            let Some((level, maximum)) = Self::levels(&path) else {
                continue;
            };
            let legacy_id = format!("{name}:{}:{}:{maximum}", metadata.dev(), metadata.ino());
            let id = format!(
                "panel:{}:{}:{maximum}:{}:{}:{}",
                metadata.dev(),
                metadata.ino(),
                target.incarnation,
                target.capability_revision,
                target.monitor_fingerprint.as_deref().unwrap_or_default()
            );
            let light = PanelBacklight {
                id,
                legacy_id: legacy_id.clone(),
                target: (*target).clone(),
                level,
                maximum,
                // logind sets the level for the login; its answer to each
                // write says whether this panel can be set.
                writable: true,
                manual_serial: 0,
            };
            if validate_panel_backlight(&light).is_ok() {
                found.push(Binding {
                    light,
                    path,
                    connector: connector.clone(),
                    legacy_id,
                    device: metadata.dev(),
                    inode: metadata.ino(),
                });
            }
        }
        // Multiple native controls for the same panel need an authority the
        // kernel has not given us here. Publish neither as an automatic target.
        let mut counts = BTreeMap::new();
        for binding in &found {
            *counts
                .entry(binding.light.target.name.clone())
                .or_insert(0usize) += 1;
        }
        found.retain(|binding| counts.get(&binding.light.target.name) == Some(&1));
        found.sort_by(|a, b| a.light.target.name.cmp(&b.light.target.name));
        found
    }

    fn monitor_matches(connector: &Path, target: &PhysicalOutputTarget) -> bool {
        fs::read(connector.join("edid")).ok().is_some_and(|bytes| {
            DisplayMonitorIdentity::from_edid(&bytes).fingerprint()
                == target.monitor_fingerprint.as_deref()
                && target.monitor_fingerprint.is_some()
        }) && fs::read_to_string(connector.join("status"))
            .is_ok_and(|status| status.trim() == "connected")
    }
    fn levels(path: &Path) -> Option<(u32, u32)> {
        let maximum = fs::read_to_string(path.join("max_brightness"))
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()?;
        let level = fs::read_to_string(path.join("brightness"))
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()?;
        (maximum > 0 && level <= maximum).then_some((level, maximum))
    }
    fn validate(&self, binding: &Binding, directory: &File) -> bool {
        let Ok(metadata) = directory.metadata() else {
            return false;
        };
        let Ok(current) = fs::metadata(&binding.path) else {
            return false;
        };
        let associated = fs::canonicalize(binding.path.join("device")).is_ok_and(|device| {
            device == binding.connector || device.starts_with(&binding.connector)
        });
        metadata.dev() == binding.device
            && metadata.ino() == binding.inode
            && current.dev() == binding.device
            && current.ino() == binding.inode
            && fs::canonicalize(self.drm.join(&binding.light.target.name))
                .is_ok_and(|connector| connector == binding.connector)
            && associated
            && Self::monitor_matches(&binding.connector, &binding.light.target)
            && Self::levels(&binding.path)
                .is_some_and(|(_, maximum)| maximum == binding.light.maximum)
    }
    fn write(
        &self,
        binding: &Binding,
        level: u32,
        writer: &mut dyn BrightnessWriter,
        current: impl Fn() -> bool,
    ) -> Result<u32, PowerOutcome> {
        if level == 0 || level > binding.light.maximum {
            return Err(PowerOutcome::Failed);
        }
        let directory = File::open(&binding.path).map_err(|_| PowerOutcome::DeviceChanged)?;
        if !self.validate(binding, &directory) || !current() {
            return Err(PowerOutcome::DeviceChanged);
        }
        // descriptor-path: in-process the broker reads and writes below its own pinned device
        // directory
        let pinned = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
        let (previous, _) = Self::levels(&pinned).ok_or(PowerOutcome::DeviceChanged)?;
        if previous == level {
            return Ok(level);
        }
        // logind finds the panel by its name: the name must still lead to
        // the pinned panel immediately before it is asked.
        if !current() || !self.validate(binding, &directory) {
            return Err(PowerOutcome::DeviceChanged);
        }
        let name = binding
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(PowerOutcome::DeviceChanged)?;
        match writer.set(BACKLIGHT, name, level) {
            PowerOutcome::Accepted => {}
            refused => return Err(refused),
        }
        if !self.validate(binding, &directory) || !current() {
            return Err(PowerOutcome::DeviceChanged);
        }
        let (actual, maximum) = Self::levels(&pinned).ok_or(PowerOutcome::Failed)?;
        if actual != level || maximum != binding.light.maximum {
            let _ = writer.set(BACKLIGHT, name, previous);
            return Err(PowerOutcome::Failed);
        }
        Ok(actual)
    }
}

#[derive(Clone)]
struct Pending {
    request: u64,
    id: String,
    level: u32,
    epoch: u64,
    manual_serial: u64,
    automatic: bool,
    automatic_revision: u64,
}

#[derive(Default)]
struct State {
    active: bool,
    automatic: Option<PhysicalOutputTarget>,
    automatic_revision: u64,
    stopped: bool,
    epoch: u64,
    targets: Vec<PhysicalOutputTarget>,
    dirty: bool,
    devices: Vec<Binding>,
    pending: BTreeMap<String, Pending>,
    inflight: Option<Pending>,
}

struct Shared {
    state: Mutex<State>,
    changed: seeddesk_wait::Signal,
    published: seeddesk_wait::Signal,
    results: PowerResults,
}

pub(super) struct PanelBrightness {
    shared: Arc<Shared>,
}

impl PanelBrightness {
    pub fn inert() -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                changed: seeddesk_wait::Signal::new(),
                published: seeddesk_wait::Signal::new(),
                results: PowerResults::default(),
            }),
        }
    }
    pub fn start() -> Self {
        let monitor = Self::inert();
        let shared = Arc::clone(&monitor.shared);
        if let Err(error) = thread::Builder::new()
            .name("panel-backlights".into())
            .spawn(move || {
                let Ok(wake) = shared.changed.subscribe() else {
                    return;
                };
                let topology = Topology {
                    backlights: "/sys/class/backlight".into(),
                    drm: "/sys/class/drm".into(),
                };
                let mut writer = SessionBrightness::new(
                    "/run/dbus/system_bus_socket".into(),
                    BusIdentity::DesktopLogin,
                    None,
                );
                let changes = seeddesk_wait::Changes::of(&topology.backlights).ok();
                loop {
                    let job = {
                        let mut state = shared.state.lock().unwrap();
                        if state.stopped {
                            return;
                        }
                        if state.active && state.dirty {
                            state.dirty = false;
                            Some(Job::Discover(state.targets.clone(), state.epoch))
                        } else if state.active {
                            match state.pending.pop_first() {
                                Some((_, pending)) => match state
                                    .devices
                                    .iter()
                                    .find(|binding| binding.light.id == pending.id)
                                    .cloned()
                                {
                                    Some(binding) => {
                                        state.inflight = Some(pending.clone());
                                        Some(Job::Write(Box::new((binding, pending))))
                                    }
                                    None => {
                                        shared.results.complete(PowerResult {
                                            request: pending.request,
                                            outcome: PowerOutcome::DeviceChanged,
                                        });
                                        shared.published.notify();
                                        Some(Job::Continue)
                                    }
                                },
                                None => None,
                            }
                        } else {
                            None
                        }
                    };
                    match job {
                        Some(Job::Continue) => {}
                        Some(Job::Discover(targets, epoch)) => {
                            let mut devices = topology.discover(&targets);
                            let mut state = shared.state.lock().unwrap();
                            if state.active && state.epoch == epoch {
                                for binding in &mut devices {
                                    if let Some(old) = state
                                        .devices
                                        .iter()
                                        .find(|old| old.light.id == binding.light.id)
                                    {
                                        binding.light.manual_serial = old.light.manual_serial;
                                    }
                                }
                                state.devices = devices;
                                shared.published.notify();
                            }
                        }
                        Some(Job::Write(job)) => {
                            let (binding, pending) = *job;
                            let current = || {
                                let state = shared.state.lock().unwrap();
                                state.active
                                    && !state.stopped
                                    && state.epoch == pending.epoch
                                    && state.devices.iter().any(|binding| {
                                        binding.light.id == pending.id
                                            && binding.light.manual_serial == pending.manual_serial
                                    })
                                    && !state.pending.contains_key(&pending.id)
                                    && (!pending.automatic
                                        || (state.automatic.as_ref()
                                            == Some(&binding.light.target)
                                            && state.automatic_revision
                                                == pending.automatic_revision))
                            };
                            let result =
                                topology.write(&binding, pending.level, &mut writer, current);
                            let mut state = shared.state.lock().unwrap();
                            state.inflight = None;
                            let still_current = state.epoch == pending.epoch
                                && !state.pending.contains_key(&pending.id)
                                && state.devices.iter().any(|binding| {
                                    binding.light.id == pending.id
                                        && binding.light.manual_serial == pending.manual_serial
                                })
                                && (!pending.automatic
                                    || (state.automatic.as_ref() == Some(&binding.light.target)
                                        && state.automatic_revision == pending.automatic_revision));
                            if still_current {
                                if let Ok(level) = result {
                                    if let Some(binding) = state
                                        .devices
                                        .iter_mut()
                                        .find(|binding| binding.light.id == pending.id)
                                    {
                                        binding.light.level = level;
                                    }
                                } else if result == Err(PowerOutcome::DeviceChanged) {
                                    state
                                        .devices
                                        .retain(|binding| binding.light.id != pending.id);
                                }
                            }
                            shared.results.complete(PowerResult {
                                request: pending.request,
                                outcome: if still_current {
                                    result
                                        .map(|_| PowerOutcome::Accepted)
                                        .unwrap_or_else(|outcome| outcome)
                                } else {
                                    PowerOutcome::DeviceChanged
                                },
                            });
                            shared.published.notify();
                        }
                        None => {
                            let mut descriptors =
                                vec![(wake.as_fd(), seeddesk_wait::Interest::Readable)];
                            if let Some(changes) = &changes {
                                descriptors
                                    .push((changes.as_fd(), seeddesk_wait::Interest::Readable));
                            }
                            match seeddesk_wait::first_ready(&descriptors, &seeddesk_wait::Forever)
                            {
                                Ok(Some(1)) => {
                                    if let Some(changes) = &changes {
                                        let _ = changes.forget();
                                    }
                                    let mut state = shared.state.lock().unwrap();
                                    state.dirty = state.active;
                                }
                                Ok(_) => {}
                                Err(_) => return,
                            }
                            let _ = wake.clear();
                        }
                    }
                }
            })
        {
            tracing::warn!(event = "panel_brightness_unavailable", error = %error);
        }
        monitor
    }

    /// No I/O on the caller. Only exact active output changes schedule a
    /// discovery; steady samples and the ordinary power poll schedule none.
    pub fn configure(&self, active: bool, displays: &[DesktopDisplay]) {
        let mut targets: Vec<_> = displays
            .iter()
            .filter_map(DesktopDisplay::physical_target)
            .filter(|target| validate_sensor_target(target).is_ok())
            .collect();
        targets.sort_by(|a, b| a.name.cmp(&b.name));
        let mut state = self.shared.state.lock().unwrap();
        if state.active == active && state.targets == targets {
            return;
        }
        state.epoch = state.epoch.saturating_add(1);
        for pending in state.pending.values().chain(state.inflight.iter()) {
            self.shared.results.complete(PowerResult {
                request: pending.request,
                outcome: PowerOutcome::DeviceChanged,
            });
        }
        state.pending.clear();
        state.inflight = None;
        state.active = active;
        if state.targets != targets {
            state.devices.clear();
        }
        state.targets = targets;
        state.dirty = active;
        for binding in &mut state.devices {
            if !active {
                binding.light.writable = false;
            }
        }
        drop(state);
        self.shared.changed.notify();
        self.shared.published.notify();
    }

    /// Keep known identities and manual intent while temporarily inactive.
    /// No queued automatic write survives the pause, and a manual request
    /// made meanwhile is still recognized as a deliberate override.
    pub fn pause(&self) {
        let mut state = self.shared.state.lock().unwrap();
        if !state.active && state.automatic.is_none() {
            return;
        }
        state.active = false;
        state.automatic = None;
        state.epoch = state.epoch.saturating_add(1);
        for pending in state.pending.values().chain(state.inflight.iter()) {
            self.shared.results.complete(PowerResult {
                request: pending.request,
                outcome: PowerOutcome::Unavailable,
            });
        }
        state.pending.clear();
        state.inflight = None;
        for binding in &mut state.devices {
            binding.light.writable = false;
        }
        drop(state);
        self.shared.changed.notify();
        self.shared.published.notify();
    }

    /// Returns false only for a request owned by another native adapter.
    pub fn submit(&self, operation: &PowerOperation) -> bool {
        let mut state = self.shared.state.lock().unwrap();
        let (request, device, native, exact) = match operation {
            PowerOperation::Brightness {
                request,
                device,
                percent,
            } => (*request, device, None, Some(*percent)),
            PowerOperation::DeviceBrightness {
                request,
                device,
                level,
            } if device.starts_with("panel:") => (*request, device, Some(*level), None),
            PowerOperation::PanelBrightness {
                request,
                device,
                level,
                ..
            } => (*request, device, Some(*level), None),
            _ => return false,
        };
        let index = state
            .devices
            .iter()
            .position(|binding| binding.light.id == *device || binding.legacy_id == *device);
        if exact.is_some() && index.is_none() {
            return false;
        }
        if !self.shared.results.reserve(request) {
            return false;
        }
        let automatic = matches!(operation, PowerOperation::PanelBrightness { .. });
        // A manual request revokes automatic work before even asking whether
        // the requested level can be written. Intent is an input event.
        if !automatic {
            if let Some(index) = index {
                state.devices[index].light.manual_serial =
                    state.devices[index].light.manual_serial.saturating_add(1);
            }
        }
        let outcome = if !state.active || state.stopped {
            Some(PowerOutcome::Unavailable)
        } else if let Some(index) = index {
            let binding = &state.devices[index];
            let level = native.unwrap_or_else(|| {
                (u64::from(binding.light.maximum) * u64::from(exact.unwrap_or(1)) / 100).max(1)
                    as u32
            });
            let guarded = match operation {
                PowerOperation::PanelBrightness {
                    target,
                    manual_serial,
                    ..
                } => {
                    target == &binding.light.target
                        && *manual_serial == binding.light.manual_serial
                        && state.automatic.as_ref() == Some(target)
                }
                _ => true,
            };
            if !binding.light.writable {
                Some(PowerOutcome::Unavailable)
            } else if !guarded {
                Some(PowerOutcome::DeviceChanged)
            } else if level == 0 || level > binding.light.maximum {
                Some(PowerOutcome::Failed)
            } else {
                let id = binding.light.id.clone();
                let pending = Pending {
                    request,
                    id: id.clone(),
                    level,
                    epoch: state.epoch,
                    manual_serial: binding.light.manual_serial,
                    automatic,
                    automatic_revision: state.automatic_revision,
                };
                if let Some(old) = state.pending.insert(id, pending) {
                    self.shared.results.complete(PowerResult {
                        request: old.request,
                        outcome: PowerOutcome::Busy,
                    });
                }
                None
            }
        } else {
            Some(PowerOutcome::DeviceChanged)
        };
        if let Some(outcome) = outcome {
            self.shared
                .results
                .complete(PowerResult { request, outcome });
        }
        drop(state);
        self.shared.changed.notify();
        self.shared.published.notify();
        true
    }
    pub fn snapshot(&self) -> Vec<PanelBacklight> {
        self.shared
            .state
            .lock()
            .unwrap()
            .devices
            .iter()
            .map(|binding| binding.light.clone())
            .collect()
    }
    pub fn refresh(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.dirty = state.active;
        drop(state);
        self.shared.changed.notify();
    }
    pub fn permit_automatic(&self, target: Option<PhysicalOutputTarget>) {
        let mut state = self.shared.state.lock().unwrap();
        if state.automatic == target {
            return;
        }
        state.automatic = target;
        state.automatic_revision = state.automatic_revision.saturating_add(1);
        drop(state);
        self.shared.changed.notify();
    }
    pub fn take_results(&self) -> Vec<PowerResult> {
        self.shared.results.drain()
    }
    pub fn publications(&self) -> Arc<seeddesk_wait::Wake> {
        self.shared
            .published
            .subscribe()
            .expect("watch panel brightness publications")
    }
}

impl Drop for PanelBrightness {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().stopped = true;
        self.shared.changed.notify();
    }
}
enum Job {
    Continue,
    Discover(Vec<PhysicalOutputTarget>, u64),
    Write(Box<(Binding, Pending)>),
}

#[cfg(test)]
#[path = "panel_brightness_tests.rs"]
mod tests;
