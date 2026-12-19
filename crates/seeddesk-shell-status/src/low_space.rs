//! Home/state capacity checks driven by desktop clock ticks, isolating blocked filesystems per
//! lane.
//! Retains at most one request/result per location, never writes to disk, and never joins a
//! potentially blocked thread.
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::OpenOptions,
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    time::Instant,
};

const SAMPLE_MILLIS: u64 = 60_000;
const MIB: u64 = 1024 * 1024;

static MESSAGES: seeddesk_locale::messages::Catalog = seeddesk_locale::messages::Catalog::new(
    "low-space",
    include_str!("low_space.en.json"),
    include_str!("low_space.de.json"),
)
.with_translations(&[
    ("fr", include_str!("low_space.fr.json")),
    ("es", include_str!("low_space.es.json")),
    ("pt_BR", include_str!("low_space.pt_BR.json")),
    ("it", include_str!("low_space.it.json")),
    ("nl", include_str!("low_space.nl.json")),
    ("pl", include_str!("low_space.pl.json")),
    ("ru", include_str!("low_space.ru.json")),
    ("uk", include_str!("low_space.uk.json")),
    ("tr", include_str!("low_space.tr.json")),
    ("zh_CN", include_str!("low_space.zh_CN.json")),
    ("ko", include_str!("low_space.ko.json")),
    ("ja", include_str!("low_space.ja.json")),
]);

pub fn unavailable_notice(scope: Scope, language: seeddesk_locale::Language) -> (String, String) {
    let text = |key| match MESSAGES.text(language, key) {
        Ok(text) => text.to_owned(),
        Err(error) => error,
    };
    (
        text("unavailable"),
        text(match scope {
            Scope::Home => "home",
            Scope::State => "state",
        }),
    )
}

struct Host {
    home: PathBuf,
    state: PathBuf,
    monitor: Option<Monitor>,
    epoch: Instant,
    retry: u64,
    failed: bool,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

/// Initialization performs no filesystem I/O. The generation receives a
/// fixed home from its broker, independently of any application's environment.
pub fn start(home: &Path) {
    #[cfg(not(test))]
    HOST.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(Host {
                home: home.to_owned(),
                state: home.join(".local/state"),
                monitor: None,
                epoch: seeddesk_core::clock::behaviour(),
                retry: 0,
                failed: false,
            });
        }
    });
    // Ordinary generation tests must never inspect their host's capacity.
    #[cfg(test)]
    let _ = home;
}

/// Called on the existing session clock tick; no additional timer is needed.
pub fn poll(now: Instant, warnings: &mut Warnings) -> Vec<Event> {
    HOST.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(host) = slot.as_mut() else {
            return Vec::new();
        };
        let elapsed = u64::try_from(now.saturating_duration_since(host.epoch).as_millis())
            .unwrap_or(u64::MAX);
        if host.monitor.is_none() && elapsed >= host.retry {
            match Monitor::new(host.home.clone(), host.state.clone()) {
                Ok(monitor) => {
                    host.monitor = Some(monitor);
                    host.failed = false;
                }
                Err(_) => {
                    host.retry = elapsed.saturating_add(SAMPLE_MILLIS);
                    if !host.failed {
                        host.failed = true;
                        return vec![
                            Event::Unavailable { scope: Scope::Home },
                            Event::Unavailable {
                                scope: Scope::State,
                            },
                        ];
                    }
                }
            }
        }
        host.monitor
            .as_mut()
            .map_or_else(Vec::new, |monitor| monitor.poll(elapsed, warnings))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Home,
    State,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Severity {
    Low,
    Critical,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capacity {
    pub device: u64,
    pub directory: PathBuf,
    pub available: u64,
    pub total: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Warning {
        scope: Scope,
        capacity: Capacity,
        severity: Severity,
    },
    /// An unavailable query is never a zero-space reading.
    Unavailable { scope: Scope },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Warnings {
    announced: BTreeMap<u64, Severity>,
    devices: [Option<u64>; 2],
}

impl Warnings {
    fn accept(&mut self, scope: Scope, capacity: Capacity) -> Option<Event> {
        self.devices[match scope {
            Scope::Home => 0,
            Scope::State => 1,
        }] = Some(capacity.device);
        self.announced
            .retain(|device, _| self.devices.contains(&Some(*device)));
        let available = u128::from(capacity.available);
        let total = u128::from(capacity.total);
        // Both relative and absolute scarcity matter. A large filesystem with
        // many gigabytes free does not need a warning just for passing 95%.
        let severity = if capacity.available < 100 * MIB && available * 100 < total {
            Some(Severity::Critical)
        } else if capacity.available < 1024 * MIB && available * 100 < total * 5 {
            Some(Severity::Low)
        } else {
            None
        };
        let Some(severity) = severity else {
            // Hysteresis prevents fluctuating capacity from repeating notices.
            if capacity.available >= 2048 * MIB || available * 1000 >= total * 75 {
                self.announced.remove(&capacity.device);
            }
            return None;
        };
        if self
            .announced
            .get(&capacity.device)
            .is_some_and(|previous| *previous >= severity)
        {
            return None;
        }
        self.announced.insert(capacity.device, severity);
        Some(Event::Warning {
            scope,
            capacity,
            severity,
        })
    }
}

struct Lane {
    scope: Scope,
    orders: SyncSender<()>,
    answers: Receiver<io::Result<Capacity>>,
    in_flight: bool,
    next_sample: u64,
    failed: bool,
}

impl Lane {
    fn start(scope: Scope, directory: PathBuf) -> io::Result<Self> {
        let (orders, requests) = mpsc::sync_channel(1);
        let (results, answers) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name(
                match scope {
                    Scope::Home => "seeddesk-home-space",
                    Scope::State => "seeddesk-state-space",
                }
                .into(),
            )
            .spawn(move || {
                while requests.recv().is_ok() {
                    if results.send(query(&directory)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            scope,
            orders,
            answers,
            in_flight: false,
            next_sample: 0,
            failed: false,
        })
    }

    fn poll(&mut self, now: u64, warnings: &mut Warnings, events: &mut Vec<Event>) {
        if self.in_flight {
            match self.answers.try_recv() {
                Ok(result) => {
                    self.in_flight = false;
                    self.next_sample = now.saturating_add(SAMPLE_MILLIS);
                    match result {
                        Ok(capacity) => {
                            self.failed = false;
                            if let Some(event) = warnings.accept(self.scope, capacity) {
                                events.push(event);
                            }
                        }
                        Err(_) => self.unavailable(events),
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.in_flight = false;
                    self.next_sample = now.saturating_add(SAMPLE_MILLIS);
                    self.unavailable(events);
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if !self.in_flight && now >= self.next_sample {
            match self.orders.try_send(()) {
                Ok(()) => self.in_flight = true,
                Err(_) => {
                    self.next_sample = now.saturating_add(SAMPLE_MILLIS);
                    self.unavailable(events);
                }
            }
        }
    }

    fn unavailable(&mut self, events: &mut Vec<Event>) {
        if !self.failed {
            events.push(Event::Unavailable { scope: self.scope });
        }
        self.failed = true;
    }
}

pub struct Monitor {
    lanes: Vec<Lane>,
}

impl Monitor {
    pub fn new(home: PathBuf, state: PathBuf) -> io::Result<Self> {
        let mut lanes = vec![Lane::start(Scope::Home, home.clone())?];
        if state != home {
            lanes.push(Lane::start(Scope::State, state)?);
        }
        Ok(Self { lanes })
    }

    pub fn poll(&mut self, now_millis: u64, warnings: &mut Warnings) -> Vec<Event> {
        let mut events = Vec::new();
        for lane in &mut self.lanes {
            lane.poll(now_millis, warnings, &mut events);
        }
        events
    }
}

fn query(requested: &Path) -> io::Result<Capacity> {
    // The state directory need not exist yet. Its nearest existing parent is
    // where creating it will consume space; never create it just to monitor it.
    let mut directory = requested;
    let file = loop {
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(directory)
        {
            Ok(file) => break file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                directory = directory.parent().ok_or(error)?;
            }
            Err(error) => return Err(error),
        }
    };
    let metadata = file.metadata()?;
    if !metadata.is_dir() {
        return Err(io::Error::from(io::ErrorKind::NotADirectory));
    }
    let mut facts = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the live descriptor and correctly sized writable output remain
    // valid throughout this call. No filesystem operation runs on the GUI.
    if unsafe { libc::fstatvfs(file.as_raw_fd(), facts.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful fstatvfs initialized the complete output record.
    let facts = unsafe { facts.assume_init() };
    if facts.f_blocks == 0 {
        return Err(io::Error::from(io::ErrorKind::Unsupported));
    }
    let size = if facts.f_frsize == 0 {
        facts.f_bsize
    } else {
        facts.f_frsize
    };
    Ok(Capacity {
        device: metadata.dev(),
        directory: directory.to_owned(),
        available: facts.f_bavail.saturating_mul(size),
        total: facts.f_blocks.saturating_mul(size),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capacity(device: u64, available: u64) -> Capacity {
        Capacity {
            device,
            directory: PathBuf::from("/fixture"),
            available: available * MIB,
            total: 100_000 * MIB,
        }
    }

    #[test]
    fn capacity_warnings_deduplicate_volumes_and_rearm_only_after_recovery() {
        let mut warnings = Warnings::default();
        assert!(warnings.accept(Scope::Home, capacity(1, 500)).is_some());
        assert!(warnings.accept(Scope::State, capacity(1, 400)).is_none());
        assert!(warnings.accept(Scope::Home, capacity(1, 1100)).is_none());
        assert!(warnings.accept(Scope::Home, capacity(1, 500)).is_none());
        assert!(matches!(
            warnings.accept(Scope::State, capacity(1, 50)),
            Some(Event::Warning {
                severity: Severity::Critical,
                ..
            })
        ));
        assert!(warnings.accept(Scope::Home, capacity(2, 500)).is_some());
        assert!(warnings.accept(Scope::Home, capacity(1, 3000)).is_none());
        assert!(warnings.accept(Scope::Home, capacity(1, 500)).is_some());
    }

    #[test]
    fn a_blocked_capacity_lane_does_not_queue_more_work_or_block_the_other() {
        let (orders, requests) = mpsc::sync_channel(1);
        let (send, answers) = mpsc::sync_channel(1);
        let lane = Lane {
            scope: Scope::Home,
            orders,
            answers,
            in_flight: false,
            next_sample: 0,
            failed: false,
        };
        let (state_orders, state_requests) = mpsc::sync_channel(1);
        let (state_send, state_answers) = mpsc::sync_channel(1);
        let mut monitor = Monitor {
            lanes: vec![
                lane,
                Lane {
                    scope: Scope::State,
                    orders: state_orders,
                    answers: state_answers,
                    in_flight: false,
                    next_sample: 0,
                    failed: false,
                },
            ],
        };
        let mut warnings = Warnings::default();
        assert!(monitor.poll(0, &mut warnings).is_empty());
        requests.try_recv().unwrap();
        state_requests.try_recv().unwrap();
        state_send.send(Ok(capacity(2, 50))).unwrap();
        let events = monitor.poll(SAMPLE_MILLIS * 10, &mut warnings);
        assert!(matches!(
            events.as_slice(),
            [Event::Warning {
                scope: Scope::State,
                severity: Severity::Critical,
                ..
            }]
        ));
        assert!(
            requests.try_recv().is_err(),
            "the original query still owns the lane"
        );
        send.send(Ok(capacity(1, 500))).unwrap();
        let events = monitor.poll(SAMPLE_MILLIS * 10, &mut warnings);
        assert_eq!(events.len(), 1);
        assert!(!monitor.lanes[0].in_flight);
        monitor.poll(SAMPLE_MILLIS * 11, &mut warnings);
        requests.try_recv().unwrap();
    }

    #[test]
    fn an_unavailable_capacity_query_is_not_zero_space_or_a_repeated_warning() {
        let (orders, requests) = mpsc::sync_channel(1);
        let (send, answers) = mpsc::sync_channel(1);
        let mut lane = Lane {
            scope: Scope::Home,
            orders,
            answers,
            in_flight: false,
            next_sample: 0,
            failed: false,
        };
        let mut warnings = Warnings::default();
        let mut events = Vec::new();
        for time in [0, SAMPLE_MILLIS, SAMPLE_MILLIS * 2] {
            lane.poll(time, &mut warnings, &mut events);
            requests.try_recv().unwrap();
            send.send(Err(io::Error::from(io::ErrorKind::PermissionDenied)))
                .unwrap();
            lane.poll(time, &mut warnings, &mut events);
        }
        assert_eq!(events, [Event::Unavailable { scope: Scope::Home }]);
        assert!(warnings.announced.is_empty());
    }

    #[test]
    fn warning_episodes_survive_reload_and_follow_only_the_two_current_volumes() {
        let mut warnings = Warnings::default();
        warnings.accept(Scope::Home, capacity(1, 500));
        warnings.accept(Scope::State, capacity(2, 500));
        let mut restored: Warnings =
            serde_json::from_str(&serde_json::to_string(&warnings).unwrap()).unwrap();
        assert!(restored.accept(Scope::Home, capacity(1, 500)).is_none());
        for device in 3..10 {
            restored.accept(Scope::State, capacity(device, 500));
        }
        assert_eq!(restored.announced.len(), 2);
        assert!(restored.announced.contains_key(&1));
        MESSAGES.validate().unwrap();
    }
}
