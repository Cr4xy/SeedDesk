//! A window's two sleeping lanes: the reader, which alone touches the state
//! directory and `/proc`, and the authenticated scheduling lane, which asks
//! SeedDesk about cores, changes priorities and suspensions, and ends whole
//! branches of processes. Each has its
//! own thread and its own admission, so a read stalled on slow storage never
//! holds back a scheduling action. Only the event loop owns UI state; every
//! external read and exchange happens here.

use crate::app::{
    BranchEnd, DiskChoice, History, NetworkHistory, PriorityChange, Scheduling, SuspensionChange,
};
use crate::{disks, install, machines, priority, record, remote, stalls, system};
use seeddesk_app_window::shell::calloop::channel;
use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

/// Everything the reader reaches beyond this process for other machines: the
/// person's own files, `ssh` and SeedDesk, or a test's stand-ins.
#[derive(Clone, Copy)]
pub struct Outside {
    pub connect: fn(&str) -> remote::Feed,
    pub load: fn() -> Vec<String>,
    pub save: fn(&[String]) -> Result<(), String>,
    pub suggest: fn(&[String]) -> Vec<String>,
    /// Put the installer in place and answer where its script is.
    pub prepare: fn() -> Result<std::path::PathBuf, String>,
    /// Open SeedTerm with one line typed in.
    pub open_terminal: fn(&str) -> Result<(), String>,
    /// Start the quiet update of one machine's history service.
    pub update: fn(&std::path::Path, &str) -> Option<Update>,
}

pub struct Update(Box<dyn FnMut() -> bool + Send>);

impl Update {
    pub fn new(ended: impl FnMut() -> bool + Send + 'static) -> Self {
        Self(Box::new(ended))
    }

    fn ended(&mut self) -> bool {
        (self.0)()
    }
}

impl Outside {
    fn real() -> Self {
        Self {
            connect: remote::Feed::connect,
            load: machines::load,
            save: machines::save,
            suggest: machines::suggestions,
            prepare: install::prepare,
            open_terminal: install::open_seedterm,
            update: |script, alias| {
                let mut child = install::update(script, alias)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .ok()?;
                Some(Update::new(move || !matches!(child.try_wait(), Ok(None))))
            },
        }
    }

    /// Stand-ins that reach nothing: a connection that stays connecting, an
    /// empty machine list, and an installer that is never run.
    #[cfg(test)]
    pub fn stand_ins() -> Self {
        Self {
            connect: remote::Feed::stand_in,
            load: Vec::new,
            save: |_| Ok(()),
            suggest: |_| Vec::new(),
            prepare: || Ok(std::path::PathBuf::from("/nowhere/install.sh")),
            open_terminal: |_| Ok(()),
            update: |_, _| None,
        }
    }
}

const RECONNECT: Duration = Duration::from_secs(10);

pub const STOPPED: &str =
    "Task Manager stopped reading this computer. Close and open the window again to restart it.";
pub const CONTROL_STOPPED: &str =
    "Task Manager can no longer change processes. Close and open the window again to restart it.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Sample,
    Control,
}

#[derive(Clone, Debug)]
pub struct SampleRequest {
    pub epoch: u64,
    pub history_base: u64,
    pub disk_revision: u64,
    pub disk: DiskChoice,
    /// The machine to read: this one, or another by its SSH alias.
    pub machine: Option<String>,
    pub machines: MachinesRequest,
    /// Open SeedTerm with the history service's installer typed in for this
    /// machine. Asked once: it opens a terminal.
    pub install: Option<String>,
}

/// What the window asks of the machine list along with a reading. Each is
/// asked again until an answer says it was done, so a request that never ran
/// is never lost.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MachinesRequest {
    pub load: bool,
    pub save: Option<Vec<String>>,
    pub suggest: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MachinesAnswer {
    /// The list as it is kept now, after any save.
    pub list: Option<Vec<String>>,
    pub saved: Option<(Vec<String>, Result<(), String>)>,
    pub suggestions: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteView {
    pub alias: String,
    pub status: remote::Status,
    pub service: Option<remote::Service>,
    /// Whether an older history service there is being replaced now, or was
    /// and the machine has not said since what it runs.
    pub updating: bool,
}

#[derive(Default)]
pub struct Graphs {
    pub cpu: History,
    pub memory: History,
    pub gpu: History,
    pub vram: History,
    pub network: NetworkHistory,
    pub pressure: History,
}

impl Graphs {
    pub(crate) fn push(&mut self, sample: &record::Sample) {
        for (history, value) in [
            (&mut self.cpu, sample.cpu),
            (&mut self.gpu, sample.gpu),
            (&mut self.vram, sample.vram),
            (&mut self.pressure, sample.pressure),
        ] {
            if let Some(value) = value {
                history.push(value);
            }
        }
        self.memory.push(sample.memory);
        self.network.push_reading(sample.received, sample.sent);
    }

    pub(crate) fn of<'a>(samples: impl IntoIterator<Item = &'a record::Sample>) -> Self {
        let mut graphs = Self::default();
        for sample in samples {
            graphs.push(sample);
        }
        graphs
    }
}

pub struct Snapshot {
    pub request: SampleRequest,
    pub machine: Option<system::Machine>,
    pub taken: Option<u64>,
    pub table_available: bool,
    pub history: record::HistoryChange,
    pub prepared: Option<Graphs>,
    pub busiest: Option<usize>,
    pub disk_history: History,
    pub table: system::ProcessTable,
    pub stalls: Option<Vec<stalls::Row>>,
    pub fault: Option<String>,
    pub remote: Option<RemoteView>,
    pub machines: MachinesAnswer,
    pub installer: Option<Result<(), String>>,
}

/// Another machine, while a window shows it: the connection, and every
/// reading taken through it, kept in memory and nowhere else.
struct Watch {
    feed: remote::Feed,
    samples: VecDeque<Arc<record::Sample>>,
    revision: u64,
    latest: Option<(system::Machine, u64)>,
    table: Option<system::ProcessTable>,
    retry: Option<Instant>,
    service: Option<remote::Service>,
    /// Active history-service update and whether an update was already attempted on this
    /// connection.
    updating: Option<Update>,
    update_tried: bool,
    /// Whether the quiet update ended and the machine has not reported its
    /// history service since. Until it does, what it said last still names
    /// the service the update replaced.
    awaiting_report: bool,
}

impl Watch {
    fn new(feed: remote::Feed) -> Self {
        Self {
            feed,
            samples: VecDeque::new(),
            revision: 0,
            latest: None,
            table: None,
            retry: None,
            service: None,
            updating: None,
            update_tried: false,
            awaiting_report: false,
        }
    }

    /// Call after Self::read so a service report read in the same poll as update completion isn't
    /// treated as post-update.
    fn keep_current(&mut self, outside: &Outside) {
        if let Some(updating) = &mut self.updating {
            if updating.ended() {
                self.updating = None;
                self.awaiting_report = true;
            }
            return;
        }
        let outdated = self.service.as_ref().is_some_and(|service| {
            service.installed.is_some()
                && service.installed.as_deref() != Some(remote::RECORDER_VERSION)
                && service.running != Some(false)
        });
        if !outdated || self.update_tried || self.feed.status() != remote::Status::Live {
            return;
        }
        self.update_tried = true;
        if let Ok(script) = (outside.prepare)() {
            self.updating = (outside.update)(&script, self.feed.alias());
        }
    }

    fn read(&mut self, connect: fn(&str) -> remote::Feed, now: Instant) -> record::HistoryChange {
        if let remote::Status::Ended(_) = self.feed.status() {
            match self.retry {
                None => self.retry = Some(now + RECONNECT),
                Some(retry) if now >= retry => {
                    self.feed = connect(self.feed.alias());
                    self.retry = None;
                }
                Some(_) => {}
            }
        }
        let base = self.revision;
        self.revision = self.revision.wrapping_add(1);
        let mut change = record::HistoryChange {
            base,
            revision: self.revision,
            reset: false,
            appended: Vec::new(),
            evicted: Vec::new(),
        };
        for arrival in self.feed.take_arrivals() {
            match arrival {
                remote::Arrival::Moment(update) => {
                    let update = *update;
                    self.samples.push_back(update.sample.clone());
                    change.appended.push(update.sample);
                    if self.samples.len() > record::RETAINED_SAMPLES {
                        change.evicted.extend(self.samples.pop_front());
                    }
                    self.latest = Some((update.machine, update.taken));
                    self.table = Some(update.table);
                }
                // The machine's own history comes first; anything this
                // window measured since, after a connection that ended and
                // began again, follows it.
                remote::Arrival::Past(past) => {
                    let mut samples = past.into_iter().collect::<VecDeque<_>>();
                    samples.extend(self.samples.drain(..));
                    while samples.len() > record::RETAINED_SAMPLES {
                        samples.pop_front();
                    }
                    self.samples = samples;
                    change.reset = true;
                }
                remote::Arrival::Service(service) => {
                    self.service = Some(service);
                    self.awaiting_report = false;
                }
            }
        }
        if change.reset {
            change.appended = self.samples.iter().cloned().collect();
            change.evicted.clear();
        }
        change
    }
}

pub struct Reader {
    monitor: system::Monitor,
    record: record::Record,
    stalls: stalls::Record,
    history: record::HistoryReader,
    watch: Option<Watch>,
    /// The machine the previous reading was of: a reading of another one
    /// starts every graph again.
    shown: Option<Option<String>>,
    outside: Outside,
}

impl Reader {
    pub fn with_sources(
        monitor: system::Monitor,
        record: record::Record,
        stalls: stalls::Record,
    ) -> Self {
        Self {
            monitor,
            record,
            stalls,
            history: record::HistoryReader::default(),
            watch: None,
            shown: None,
            outside: Outside::real(),
        }
    }

    #[cfg(test)]
    pub fn with_stand_ins(mut self, outside: Outside) -> Self {
        self.outside = outside;
        self
    }

    pub fn sample(&mut self, request: SampleRequest) -> Snapshot {
        let machines = self.machines(&request.machines);
        let request_install = request.install.clone();
        let switched = self.shown.as_ref() != Some(&request.machine);
        self.shown = Some(request.machine.clone());
        let mut snapshot = match request.machine.clone() {
            None => {
                self.watch = None;
                self.sample_here(request, switched)
            }
            Some(alias) => self.sample_remote(request, &alias, switched),
        };
        snapshot.machines = machines;
        snapshot.installer = request_install.map(|alias| self.open_installer(&alias));
        snapshot
    }

    fn open_installer(&self, alias: &str) -> Result<(), String> {
        let script = (self.outside.prepare)()?;
        (self.outside.open_terminal)(&install::draft(&script, alias)?)
    }

    fn machines(&self, request: &MachinesRequest) -> MachinesAnswer {
        let Outside {
            load,
            save,
            suggest,
            ..
        } = self.outside;
        let mut answer = MachinesAnswer::default();
        if let Some(list) = &request.save {
            answer.saved = Some((list.clone(), save(list)));
        }
        if request.load || request.save.is_some() {
            answer.list = Some(load());
        }
        if request.suggest {
            answer.suggestions = Some(suggest(answer.list.as_deref().unwrap_or(&load())));
        }
        answer
    }

    fn sample_remote(&mut self, request: SampleRequest, alias: &str, switched: bool) -> Snapshot {
        let outside = self.outside;
        let watch = match &mut self.watch {
            Some(watch) if watch.feed.alias() == alias => watch,
            slot => slot.insert(Watch::new((outside.connect)(alias))),
        };
        let history = watch.read(outside.connect, Instant::now());
        watch.keep_current(&outside);
        let status = watch.feed.status();
        let fresh = watch.latest.as_ref().filter(|(_, taken)| {
            record::now_seconds().saturating_sub(*taken) <= STALE_REMOTE_SECONDS
        });
        let taken = fresh.map(|(_, taken)| *taken);
        let machine = fresh.map(|(machine, _)| machine.clone());
        let table = watch.table.clone().unwrap_or_default();
        let remote = Some(RemoteView {
            alias: alias.to_owned(),
            status,
            service: watch.service.clone(),
            updating: watch.updating.is_some() || watch.awaiting_report,
        });
        let samples = &watch.samples;
        let mut snapshot = finish(request, switched, machine, taken, history, samples, table);
        snapshot.table_available = true;
        snapshot.remote = remote;
        snapshot
    }

    fn sample_here(&mut self, request: SampleRequest, switched: bool) -> Snapshot {
        let published = self
            .record
            .read_current()
            .filter(|value| !value.stale_at(record::now_seconds()));
        let mut fault = None;
        let taken = published.as_ref().map(|value| value.taken);
        let machine = published.map(|value| value.machine);
        let history = if machine.is_some() {
            self.record.read_appended(&mut self.history)
        } else {
            fault = self.record.ensure_running().err();
            self.history.read(None)
        };
        let table = self
            .monitor
            .refresh(machine.as_ref().map_or(0, system::Machine::processors));
        let mut snapshot = finish(
            request,
            switched,
            machine,
            taken,
            history,
            &self.history.samples,
            table,
        );
        snapshot.table_available = self.monitor.available();
        snapshot.stalls = self.stalls.read();
        snapshot.fault = fault;
        snapshot
    }
}

const STALE_REMOTE_SECONDS: u64 = 5;

pub(crate) fn finish(
    request: SampleRequest,
    switched: bool,
    machine: Option<system::Machine>,
    taken: Option<u64>,
    mut history: record::HistoryChange,
    samples: &VecDeque<Arc<record::Sample>>,
    table: system::ProcessTable,
) -> Snapshot {
    // A discarded update cannot be followed by a delta based on it.
    if switched || request.history_base != history.base {
        history.reset = true;
        history.appended = samples.iter().cloned().collect();
        history.evicted.clear();
    }
    let prepared = history
        .reset
        .then(|| Graphs::of(samples.iter().map(Arc::as_ref)));
    let busiest = machine
        .as_ref()
        .and_then(|machine| disks::busiest(&machine.disks, samples.iter().map(Arc::as_ref)));
    let shown = machine.as_ref().and_then(|machine| match &request.disk {
        DiskChoice::MostBusy => machine.disks.get(busiest?),
        DiskChoice::Disk(name) => machine.disks.iter().find(|disk| &disk.name == name),
    });
    let mut disk_history = History::new();
    if let Some(disk) = shown {
        for sample in samples {
            if let Some(busy) = crate::app::shown_disk_busy(sample, &disk.name) {
                disk_history.push(busy);
            }
        }
    }
    Snapshot {
        request,
        machine,
        taken,
        table_available: false,
        history,
        prepared,
        busiest,
        disk_history,
        table,
        stalls: None,
        fault: None,
        remote: None,
        machines: MachinesAnswer::default(),
        installer: None,
    }
}

pub enum Job {
    Sample(SampleRequest),
    Cores {
        menu: u64,
        pid: i32,
        ticks: u64,
    },
    Change {
        operation: u64,
        change: PriorityChange,
    },
    Suspend {
        operation: u64,
        change: SuspensionChange,
    },
    EndBranch {
        operation: u64,
        change: BranchEnd,
    },
}

impl Job {
    pub const fn lane(&self) -> Lane {
        match self {
            Self::Sample(_) => Lane::Sample,
            Self::Cores { .. }
            | Self::Change { .. }
            | Self::Suspend { .. }
            | Self::EndBranch { .. } => Lane::Control,
        }
    }
}

pub enum Control {
    Cores {
        menu: u64,
        pid: i32,
        ticks: u64,
    },
    Change {
        operation: u64,
        change: PriorityChange,
    },
    Suspend {
        operation: u64,
        change: SuspensionChange,
    },
    EndBranch {
        operation: u64,
        change: BranchEnd,
    },
}

pub enum Answer {
    Sample(Box<Snapshot>),
    Cores {
        menu: u64,
        pid: i32,
        ticks: u64,
        outcome: Result<priority::Cores, crate::locale::Error>,
    },
    Change {
        operation: u64,
        change: PriorityChange,
        outcome: Result<(), crate::locale::Error>,
    },
    Suspend {
        operation: u64,
        change: SuspensionChange,
        outcome: Result<(), crate::locale::Error>,
    },
    EndBranch {
        operation: u64,
        change: BranchEnd,
        outcome: Result<crate::ending::BranchEnded, crate::locale::Error>,
    },
    /// The lane's thread ended, whether it returned or panicked. The answer
    /// channel is shared by both lanes, so one lane's end cannot be read from
    /// the channel closing.
    Stopped(Lane),
}
impl Answer {
    pub const fn lane(&self) -> Lane {
        match self {
            Self::Sample(_) => Lane::Sample,
            Self::Cores { .. }
            | Self::Change { .. }
            | Self::Suspend { .. }
            | Self::EndBranch { .. } => Lane::Control,
            Self::Stopped(lane) => *lane,
        }
    }
}

/// One unfinished read, one latest menu query, the newest not-yet-started
/// choice for each process, and one branch to end. Each lane has at most one
/// sent job and one reply.
#[derive(Default)]
pub struct Mailbox {
    sample: Option<SampleRequest>,
    cores: Option<(u64, i32, u64)>,
    branch_end: Option<(u64, BranchEnd)>,
    changes: BTreeMap<(i32, u64), (u64, PriorityChange)>,
    suspensions: BTreeMap<(i32, u64), (u64, SuspensionChange)>,
}
impl Mailbox {
    pub fn offer(&mut self, job: Job) {
        match job {
            Job::Sample(request) => self.sample = Some(request),
            Job::Cores { menu, pid, ticks } => self.cores = Some((menu, pid, ticks)),
            Job::Change { operation, change } => {
                self.changes
                    .insert((change.pid, change.start_ticks), (operation, change));
            }
            Job::Suspend { operation, change } => {
                self.suspensions
                    .insert(change.target.identity(), (operation, change));
            }
            Job::EndBranch { operation, change } => self.branch_end = Some((operation, change)),
        }
    }
    pub fn take_sample(&mut self) -> Option<SampleRequest> {
        self.sample.take()
    }
    pub fn take_control(&mut self) -> Option<Control> {
        if let Some((_, (operation, change))) = self.suspensions.pop_first() {
            return Some(Control::Suspend { operation, change });
        }
        if let Some((operation, change)) = self.branch_end.take() {
            return Some(Control::EndBranch { operation, change });
        }
        if let Some((_, (operation, change))) = self.changes.pop_first() {
            return Some(Control::Change { operation, change });
        }
        self.cores
            .take()
            .map(|(menu, pid, ticks)| Control::Cores { menu, pid, ticks })
    }
    fn discard(&mut self, lane: Lane) {
        match lane {
            Lane::Sample => self.sample = None,
            Lane::Control => {
                self.cores = None;
                self.changes.clear();
                self.suspensions.clear();
                self.branch_end = None;
            }
        }
    }
}

/// One lane's admission: at most one job sent and not yet answered.
struct Gate<T> {
    sender: SyncSender<T>,
    active: bool,
    closed: Arc<AtomicBool>,
}
impl<T> Gate<T> {
    fn new(sender: SyncSender<T>, closed: Arc<AtomicBool>) -> Self {
        Self {
            sender,
            active: false,
            closed,
        }
    }
    /// Send the next job if none is outstanding. A closed channel means the
    /// lane's thread has gone.
    fn dispatch(&mut self, next: impl FnOnce() -> Option<T>) -> Result<(), ()> {
        if !self.active {
            if let Some(job) = next() {
                self.sender.try_send(job).map_err(drop)?;
                self.active = true;
            }
        }
        Ok(())
    }
}
impl<T> Drop for Gate<T> {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
    }
}

/// Tells the event loop that a lane's thread ended, however it ended.
struct Farewell {
    lane: Lane,
    answers: channel::Sender<Answer>,
}
impl Drop for Farewell {
    fn drop(&mut self) {
        // A closed window has nobody left to tell.
        let _ = self.answers.send(Answer::Stopped(self.lane));
    }
}

fn spawn_lane<T: Send + 'static, S: 'static>(
    lane: Lane,
    name: &str,
    answers: channel::Sender<Answer>,
    start: impl FnOnce() -> S + Send + 'static,
    run: fn(&mut S, T) -> Answer,
) -> Option<Gate<T>> {
    let (sender, requests) = mpsc::sync_channel::<T>(1);
    let closed = Arc::new(AtomicBool::new(false));
    let stopping = closed.clone();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let farewell = Farewell { lane, answers };
            let mut state = start();
            while let Ok(job) = requests.recv() {
                if stopping.load(Ordering::Acquire) {
                    break;
                }
                if farewell.answers.send(run(&mut state, job)).is_err() {
                    break;
                }
            }
        })
        .map_err(|error| eprintln!("task-manager: {name} thread could not start: {error}"))
        .ok()?;
    Some(Gate::new(sender, closed))
}

fn sample_job(reader: &mut Reader, request: SampleRequest) -> Answer {
    Answer::Sample(Box::new(reader.sample(request)))
}

fn control_job(_: &mut (), job: Control) -> Answer {
    match job {
        Control::Cores { menu, pid, ticks } => Answer::Cores {
            menu,
            pid,
            ticks,
            outcome: priority::ask(pid, ticks),
        },
        Control::Change { operation, change } => {
            let outcome = scheduling(&mut Broker, &change);
            Answer::Change {
                operation,
                change,
                outcome,
            }
        }
        Control::Suspend { operation, change } => {
            let outcome =
                crate::ending::suspend(change.target.pid, change.target.start_ticks, change.action);
            Answer::Suspend {
                operation,
                change,
                outcome,
            }
        }
        Control::EndBranch { operation, change } => {
            let outcome = crate::ending::end_branch(&change.members, change.ending);
            Answer::EndBranch {
                operation,
                change,
                outcome,
            }
        }
    }
}

/// A window's two lanes. A lane that could not start, or whose thread has
/// gone, is `None`; the other lane carries on.
pub struct Client {
    sample: Option<Gate<SampleRequest>>,
    control: Option<Gate<Control>>,
    mailbox: Mailbox,
}
impl Client {
    pub fn start(answers: &channel::Sender<Answer>) -> Self {
        if crate::footage::recording() {
            return Self::on_stage(answers);
        }
        Self {
            sample: spawn_lane(
                Lane::Sample,
                "task-manager-reader",
                answers.clone(),
                || {
                    let mut monitor = system::Monitor::new();
                    monitor.observe_accounting(|| {
                        let _ = seeddesk_app_services::desktop_service::call(
                            br#"{"service":"resource_accounting","version":1}"#,
                        );
                    });
                    Reader::with_sources(monitor, record::Record::new(), stalls::Record::new())
                },
                sample_job,
            ),
            control: spawn_lane(
                Lane::Control,
                "task-manager-scheduling",
                answers.clone(),
                || (),
                control_job,
            ),
            mailbox: Mailbox::default(),
        }
    }
    /// Lanes for footage-recording windows: reads from `crate::footage::Stage` and uses a no-op
    /// scheduling lane so fake processes cannot mutate the real host.
    fn on_stage(answers: &channel::Sender<Answer>) -> Self {
        Self {
            sample: spawn_lane(
                Lane::Sample,
                "task-manager-reader",
                answers.clone(),
                crate::footage::Stage::default,
                |stage, request| Answer::Sample(Box::new(stage.sample(request))),
            ),
            control: spawn_lane(
                Lane::Control,
                "task-manager-scheduling",
                answers.clone(),
                || (),
                |(), job| crate::footage::refuse(job),
            ),
            mailbox: Mailbox::default(),
        }
    }
    pub fn busy(&self) -> bool {
        self.sample.as_ref().is_some_and(|gate| gate.active)
            || self.control.as_ref().is_some_and(|gate| gate.active)
    }
    #[cfg(test)]
    pub fn stepped(
        sample: Option<SyncSender<SampleRequest>>,
        control: Option<SyncSender<Control>>,
    ) -> Self {
        Self {
            sample: sample.map(|sender| Gate::new(sender, Arc::default())),
            control: control.map(|sender| Gate::new(sender, Arc::default())),
            mailbox: Mailbox::default(),
        }
    }
    pub const fn running(&self, lane: Lane) -> bool {
        match lane {
            Lane::Sample => self.sample.is_some(),
            Lane::Control => self.control.is_some(),
        }
    }
    pub fn offer(&mut self, job: Job) {
        if self.running(job.lane()) {
            self.mailbox.offer(job);
        }
    }
    pub fn finished(&mut self, lane: Lane) {
        match lane {
            Lane::Sample => {
                if let Some(gate) = &mut self.sample {
                    gate.active = false;
                }
            }
            Lane::Control => {
                if let Some(gate) = &mut self.control {
                    gate.active = false;
                }
            }
        }
    }
    pub fn stop(&mut self, lane: Lane) {
        match lane {
            Lane::Sample => self.sample = None,
            Lane::Control => self.control = None,
        }
        self.mailbox.discard(lane);
    }
    /// Start each idle lane's next job. Answers the lanes found gone, which
    /// are stopped here; the caller reports each one.
    pub fn dispatch(&mut self) -> Vec<Lane> {
        let mut stopped = Vec::new();
        let mailbox = &mut self.mailbox;
        if let Some(gate) = &mut self.sample {
            if gate.dispatch(|| mailbox.take_sample()).is_err() {
                eprintln!("task-manager: reader request channel closed");
                stopped.push(Lane::Sample);
            }
        }
        if let Some(gate) = &mut self.control {
            if gate.dispatch(|| mailbox.take_control()).is_err() {
                eprintln!("task-manager: scheduling request channel closed");
                stopped.push(Lane::Control);
            }
        }
        for lane in &stopped {
            self.stop(*lane);
        }
        stopped
    }
}

pub fn stopped_message(lane: Lane) -> seeddesk_app_services::regional::OwnedMessage {
    crate::locale::owned(
        match lane {
            Lane::Sample => STOPPED,
            Lane::Control => CONTROL_STOPPED,
        },
        &[],
        None,
    )
}

trait SchedulingBroker {
    fn ask(
        &mut self,
        pid: i32,
        ticks: u64,
    ) -> Result<Option<priority::Cores>, crate::locale::Error>;
    fn give_back(&mut self, pid: i32, ticks: u64) -> Result<(), crate::locale::Error>;
    fn dedicate(&mut self, pid: i32, ticks: u64, count: u8) -> Result<(), crate::locale::Error>;
    fn set(
        &mut self,
        pid: i32,
        ticks: u64,
        chosen: priority::Priority,
    ) -> Result<(), crate::locale::Error>;
}
struct Broker;
impl SchedulingBroker for Broker {
    fn ask(
        &mut self,
        pid: i32,
        ticks: u64,
    ) -> Result<Option<priority::Cores>, crate::locale::Error> {
        priority::ask_available(pid, ticks)
    }
    fn give_back(&mut self, pid: i32, ticks: u64) -> Result<(), crate::locale::Error> {
        priority::give_back(pid, ticks).map(drop)
    }
    fn dedicate(&mut self, pid: i32, ticks: u64, count: u8) -> Result<(), crate::locale::Error> {
        priority::dedicate(pid, ticks, count).map(drop)
    }
    fn set(
        &mut self,
        pid: i32,
        ticks: u64,
        chosen: priority::Priority,
    ) -> Result<(), crate::locale::Error> {
        priority::set(pid, ticks, chosen)
    }
}
fn scheduling(
    broker: &mut impl SchedulingBroker,
    change: &PriorityChange,
) -> Result<(), crate::locale::Error> {
    let (pid, ticks) = (change.pid, change.start_ticks);
    match change.scheduling {
        Scheduling::Priority(chosen) => {
            // Asking is not held=0. Resolve current ownership before mutation;
            // only an explicit unavailable answer permits skipping this phase.
            let cores = broker.ask(pid, ticks).map_err(|reason| {
                reason.context("Checking dedicated cores failed. {reason}", &[])
            })?;
            if cores.is_some_and(|cores| cores.held > 0) {
                broker.give_back(pid, ticks).map_err(|reason| {
                    reason.context("Giving back dedicated cores failed. {reason}", &[])
                })?;
            }
            broker
                .set(pid, ticks, chosen)
                .map_err(|reason| reason.context("Changing priority failed. {reason}", &[]))
        }
        Scheduling::DedicatedCores(count) => {
            broker
                .dedicate(pid, ticks, count)
                .map_err(|reason| reason.context("Dedicating cores failed. {reason}", &[]))?;
            broker
                .set(pid, ticks, priority::Priority::High)
                .map_err(|reason| {
                    reason.context(
                        "The cores were dedicated, but changing priority failed. {reason}",
                        &[],
                    )
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::priority::{Cores, Priority};
    use crate::test_support::unmeasured_reader;

    #[test]
    fn suspension_mailbox_prioritizes_exact_process_actions_without_losing_the_sample() {
        let mut mailbox = Mailbox::default();
        mailbox.offer(Job::Sample(request(5)));
        for (operation, ticks) in [(7, 100), (8, 100), (9, 200)] {
            mailbox.offer(Job::Suspend {
                operation,
                change: SuspensionChange {
                    target: crate::app::SuspensionTarget {
                        pid: 42,
                        start_ticks: ticks,
                        name: "chosen".into(),
                        state: system::State::Sleeping,
                    },
                    action: crate::ending::Suspension::Pause,
                },
            });
        }
        assert!(
            matches!(mailbox.take_control(), Some(Control::Suspend { operation: 8, change }) if change.target.start_ticks == 100)
        );
        assert!(
            matches!(mailbox.take_control(), Some(Control::Suspend { operation: 9, change }) if change.target.start_ticks == 200)
        );
        assert!(mailbox.take_control().is_none());
        assert!(matches!(
            mailbox.take_sample(),
            Some(SampleRequest { epoch: 5, .. })
        ));
        assert!(mailbox.take_sample().is_none());
    }
    struct Script {
        calls: Vec<&'static str>,
        held: Option<u8>,
        fail: Option<&'static str>,
    }
    impl Script {
        fn call(&mut self, phase: &'static str) -> Result<(), crate::locale::Error> {
            self.calls.push(phase);
            if self.fail == Some(phase) {
                Err("fixture refusal".into())
            } else {
                Ok(())
            }
        }
    }
    impl SchedulingBroker for Script {
        fn ask(&mut self, _: i32, _: u64) -> Result<Option<Cores>, crate::locale::Error> {
            self.call("ask")?;
            Ok(self.held.map(|held| Cores { held, most: 2 }))
        }
        fn give_back(&mut self, _: i32, _: u64) -> Result<(), crate::locale::Error> {
            self.call("give back")
        }
        fn dedicate(&mut self, _: i32, _: u64, _: u8) -> Result<(), crate::locale::Error> {
            self.call("dedicate")
        }
        fn set(&mut self, _: i32, _: u64, _: Priority) -> Result<(), crate::locale::Error> {
            self.call("set")
        }
    }
    fn change(scheduling: Scheduling) -> PriorityChange {
        PriorityChange {
            pid: 17,
            start_ticks: 30,
            name: "fixture".into(),
            scheduling,
            gives_back_cores: false,
        }
    }
    #[test]
    fn scheduling_resolves_asking_and_preserves_serial_phases_without_retries() {
        for (held, fail, expected) in [
            (Some(2), None, vec!["ask", "give back", "set"]),
            (Some(0), None, vec!["ask", "set"]),
            (None, None, vec!["ask", "set"]),
            (Some(2), Some("ask"), vec!["ask"]),
            (Some(2), Some("give back"), vec!["ask", "give back"]),
            (Some(2), Some("set"), vec!["ask", "give back", "set"]),
        ] {
            let mut broker = Script {
                calls: Vec::new(),
                held,
                fail,
            };
            assert_eq!(
                scheduling(&mut broker, &change(Scheduling::Priority(Priority::Normal))).is_ok(),
                fail.is_none()
            );
            assert_eq!(broker.calls, expected);
        }
        for fail in [None, Some("dedicate"), Some("set")] {
            let mut broker = Script {
                calls: Vec::new(),
                held: None,
                fail,
            };
            let outcome = scheduling(&mut broker, &change(Scheduling::DedicatedCores(2)));
            assert_eq!(outcome.is_ok(), fail.is_none());
            assert_eq!(
                broker.calls,
                if fail == Some("dedicate") {
                    vec!["dedicate"]
                } else {
                    vec!["dedicate", "set"]
                }
            );
            if fail == Some("set") {
                assert!(outcome.unwrap_err().contains("cores were dedicated"));
            }
        }
    }
    #[test]
    fn the_mailbox_keeps_only_the_newest_waiting_choice_and_one_sample() {
        let mut mailbox = Mailbox::default();
        for epoch in 0..100 {
            mailbox.offer(Job::Sample(request(epoch)));
            mailbox.offer(Job::Cores {
                menu: epoch,
                pid: 17,
                ticks: 30,
            });
            mailbox.offer(Job::Change {
                operation: epoch,
                change: change(Scheduling::Priority(Priority::Normal)),
            });
        }
        assert!(matches!(
            mailbox.take_control(),
            Some(Control::Change { operation: 99, .. })
        ));
        assert!(matches!(
            mailbox.take_control(),
            Some(Control::Cores { menu: 99, .. })
        ));
        assert!(mailbox.take_control().is_none());
        assert!(matches!(
            mailbox.take_sample(),
            Some(SampleRequest { epoch: 99, .. })
        ));
        assert!(mailbox.take_sample().is_none());
    }

    fn measured_builder(alias: &str) -> remote::Feed {
        remote::Feed::measured(alias, &remote::tests::two_moments())
    }

    #[test]
    fn another_machine_is_read_through_its_connection_and_starts_every_graph_again() {
        let mut reader = unmeasured_reader().with_stand_ins(Outside {
            connect: measured_builder,
            ..Outside::stand_ins()
        });
        let mut asked = request(1);
        asked.machine = Some("builder".to_owned());
        let first = reader.sample(asked.clone());
        assert_eq!(
            first.remote,
            Some(RemoteView {
                alias: "builder".to_owned(),
                status: remote::Status::Live,
                service: None,
                updating: false,
            })
        );
        assert_eq!(
            first.machine.as_ref().and_then(|machine| machine.cpu_load),
            Some(0.25)
        );
        assert!(first.history.reset);
        assert_eq!(first.history.appended.len(), 2);
        assert!(first.prepared.is_some());
        assert!(first.table_available);
        assert!(first.table.rows.iter().any(|row| row.process.pid == 42));
        assert_eq!(first.busiest, Some(0));

        asked.history_base = first.history.revision;
        let second = reader.sample(asked.clone());
        assert!(!second.history.reset);
        assert!(second.history.appended.is_empty());

        asked.machine = None;
        asked.history_base = second.history.revision;
        let here = reader.sample(asked);
        assert!(here.history.reset);
        assert_eq!(here.remote, None);
        assert!(reader.watch.is_none(), "the connection closed with it");
    }

    thread_local! {
        static ASKED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn asked() -> Vec<String> {
        ASKED.with(|asked| asked.borrow().clone())
    }

    fn outdated_builder(alias: &str) -> remote::Feed {
        outdated_service(alias, "active")
    }

    fn stopped_outdated_builder(alias: &str) -> remote::Feed {
        outdated_service(alias, "inactive")
    }

    fn outdated_service(alias: &str, state: &str) -> remote::Feed {
        let line = |taken: u64| {
            crate::history::write_sample(&record::Sample {
                taken,
                memory: 0.5,
                ..record::Sample::default()
            })
        };
        let mut text = format!(
            "P 4096\nH {}H {}V task-manager-recorder-0000000000000000\nA {state}\n",
            line(10),
            line(11)
        )
        .into_bytes();
        text.extend_from_slice(&remote::tests::two_moments());
        remote::Feed::measured(alias, &text)
    }

    #[test]
    fn a_machine_s_kept_history_comes_first_and_an_older_service_is_replaced_quietly() {
        let mut reader = unmeasured_reader().with_stand_ins(Outside {
            connect: outdated_builder,
            update: |script, alias| {
                ASKED.with(|asked| {
                    asked
                        .borrow_mut()
                        .push(format!("update {} {alias}", script.display()));
                });
                None
            },
            ..Outside::stand_ins()
        });
        let mut asked_for = request(1);
        asked_for.machine = Some("builder".to_owned());
        let first = reader.sample(asked_for.clone());
        assert!(first.history.reset);
        assert_eq!(
            first
                .history
                .appended
                .iter()
                .map(|sample| sample.taken)
                .take(2)
                .collect::<Vec<_>>(),
            [10, 11],
            "the machine's own history comes first"
        );
        assert_eq!(
            first.history.appended.len(),
            4,
            "then what this window measured"
        );
        let view = first.remote.expect("another machine");
        assert_eq!(
            view.service,
            Some(remote::Service {
                installed: Some("0000000000000000".to_owned()),
                running: Some(true),
            })
        );
        assert_eq!(asked(), ["update /nowhere/install.sh builder"]);
        // Once per connection, however many readings follow.
        asked_for.history_base = first.history.revision;
        reader.sample(asked_for);
        assert_eq!(asked().len(), 1);
    }

    #[test]
    fn an_older_service_that_is_stopped_is_left_stopped_for_the_person_to_restart() {
        let mut reader = unmeasured_reader().with_stand_ins(Outside {
            connect: stopped_outdated_builder,
            update: |script, alias| {
                ASKED.with(|asked| {
                    asked
                        .borrow_mut()
                        .push(format!("update {} {alias}", script.display()));
                });
                None
            },
            ..Outside::stand_ins()
        });
        let mut asked_for = request(1);
        asked_for.machine = Some("builder".to_owned());
        let first = reader.sample(asked_for.clone());
        let view = first.remote.expect("another machine");
        assert_eq!(
            view.service,
            Some(remote::Service {
                installed: Some("0000000000000000".to_owned()),
                running: Some(false),
            })
        );
        asked_for.history_base = first.history.revision;
        reader.sample(asked_for);
        assert!(asked().is_empty(), "nothing replaced it or started it");
    }

    #[test]
    fn a_press_on_keep_history_opens_seedterm_with_the_installer_typed_in_once() {
        let mut reader = unmeasured_reader().with_stand_ins(Outside {
            open_terminal: |draft| {
                ASKED.with(|asked| asked.borrow_mut().push(draft.to_owned()));
                Ok(())
            },
            ..Outside::stand_ins()
        });
        let mut asked_for = request(1);
        asked_for.machine = Some("builder".to_owned());
        asked_for.install = Some("builder".to_owned());
        assert_eq!(reader.sample(asked_for.clone()).installer, Some(Ok(())));
        assert_eq!(asked(), ["sh '/nowhere/install.sh' 'builder'"]);
        asked_for.install = None;
        assert_eq!(reader.sample(asked_for).installer, None);
        assert_eq!(asked().len(), 1);
    }

    #[test]
    fn the_machine_list_is_saved_and_read_along_with_a_reading() {
        thread_local! {
            static KEPT: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        fn load() -> Vec<String> {
            KEPT.with(|kept| kept.borrow().clone())
        }
        fn save(list: &[String]) -> Result<(), String> {
            KEPT.with(|kept| *kept.borrow_mut() = list.to_vec());
            Ok(())
        }
        fn suggest(known: &[String]) -> Vec<String> {
            ["builder", "nas"]
                .into_iter()
                .map(str::to_owned)
                .filter(|name| !known.contains(name))
                .collect()
        }
        let mut reader = unmeasured_reader().with_stand_ins(Outside {
            load,
            save,
            suggest,
            ..Outside::stand_ins()
        });
        let mut asked = request(1);
        asked.machines = MachinesRequest {
            load: false,
            save: Some(vec!["builder".to_owned()]),
            suggest: true,
        };
        let answer = reader.sample(asked).machines;
        assert_eq!(answer.list.as_deref(), Some(&["builder".to_owned()][..]));
        assert_eq!(answer.saved, Some((vec!["builder".to_owned()], Ok(()))));
        assert_eq!(answer.suggestions, Some(vec!["nas".to_owned()]));
        assert_eq!(
            reader.sample(request(2)).machines,
            MachinesAnswer::default()
        );
    }

    fn request(epoch: u64) -> SampleRequest {
        SampleRequest {
            epoch,
            history_base: 0,
            disk_revision: 0,
            disk: DiskChoice::MostBusy,
            machine: None,
            machines: MachinesRequest::default(),
            install: None,
        }
    }

    #[test]
    fn a_withheld_sample_never_holds_back_the_scheduling_lane() {
        let (sample_sender, samples) = mpsc::sync_channel(1);
        let (control_sender, controls) = mpsc::sync_channel(1);
        let mut client = Client::stepped(Some(sample_sender), Some(control_sender));
        client.offer(Job::Sample(request(1)));
        assert!(client.dispatch().is_empty());
        let stalled = samples.try_recv().unwrap();
        assert_eq!(stalled.epoch, 1);
        client.offer(Job::Sample(request(2)));
        for operation in [3, 4] {
            client.offer(Job::Cores {
                menu: operation,
                pid: 17,
                ticks: 30,
            });
            client.offer(Job::Change {
                operation,
                change: change(Scheduling::Priority(Priority::Normal)),
            });
            assert!(client.dispatch().is_empty());
            let Control::Change {
                operation: sent,
                change,
            } = controls.try_recv().unwrap()
            else {
                panic!("a choice goes before the menu's question");
            };
            assert_eq!(sent, operation);
            let mut broker = Script {
                calls: Vec::new(),
                held: Some(0),
                fail: None,
            };
            assert!(scheduling(&mut broker, &change).is_ok());
            assert_eq!(broker.calls, ["ask", "set"]);
            client.finished(Lane::Control);
            assert!(client.dispatch().is_empty());
            assert!(matches!(
                controls.try_recv(),
                Ok(Control::Cores { menu, .. }) if menu == operation
            ));
            client.finished(Lane::Control);
            assert!(samples.try_recv().is_err(), "the read is still out");
        }
        client.finished(Lane::Sample);
        assert!(client.dispatch().is_empty());
        assert_eq!(samples.try_recv().unwrap().epoch, 2);
        assert!(controls.try_recv().is_err());
    }

    #[test]
    fn each_lane_releases_only_on_its_own_answer_in_either_order() {
        for sample_first in [true, false] {
            let (sample_sender, samples) = mpsc::sync_channel(1);
            let (control_sender, controls) = mpsc::sync_channel(1);
            let mut client = Client::stepped(Some(sample_sender), Some(control_sender));
            client.offer(Job::Sample(request(1)));
            client.offer(Job::Cores {
                menu: 1,
                pid: 17,
                ticks: 30,
            });
            client.dispatch();
            samples.try_recv().unwrap();
            controls.try_recv().unwrap();
            client.offer(Job::Sample(request(2)));
            client.offer(Job::Cores {
                menu: 2,
                pid: 17,
                ticks: 30,
            });
            client.dispatch();
            assert!(samples.try_recv().is_err() && controls.try_recv().is_err());
            let order = if sample_first {
                [Lane::Sample, Lane::Control]
            } else {
                [Lane::Control, Lane::Sample]
            };
            for (step, lane) in order.into_iter().enumerate() {
                client.finished(lane);
                client.dispatch();
                assert_eq!(samples.try_recv().is_ok(), lane == Lane::Sample);
                assert_eq!(controls.try_recv().is_ok(), lane == Lane::Control);
                if step == 0 {
                    client.dispatch();
                    assert!(samples.try_recv().is_err() && controls.try_recv().is_err());
                }
            }
        }
    }

    #[test]
    fn a_gone_lane_stops_alone_and_forgets_only_its_own_work() {
        for gone in [Lane::Sample, Lane::Control] {
            let (sample_sender, samples) = mpsc::sync_channel(1);
            let (control_sender, controls) = mpsc::sync_channel(1);
            let mut client = Client::stepped(Some(sample_sender), Some(control_sender));
            let (samples, controls) = match gone {
                Lane::Sample => {
                    drop(samples);
                    (None, Some(controls))
                }
                Lane::Control => {
                    drop(controls);
                    (Some(samples), None)
                }
            };
            let offer_both = |client: &mut Client, epoch| {
                client.offer(Job::Sample(request(epoch)));
                client.offer(Job::Cores {
                    menu: epoch,
                    pid: 17,
                    ticks: 30,
                });
            };
            let sent = || {
                samples
                    .as_ref()
                    .and_then(|samples| samples.try_recv().ok())
                    .map(|request| request.epoch)
                    .or_else(|| {
                        controls
                            .as_ref()
                            .and_then(|controls| controls.try_recv().ok())
                            .map(|job| match job {
                                Control::Cores { menu, .. } => menu,
                                _ => panic!("only questions were offered"),
                            })
                    })
            };
            offer_both(&mut client, 1);
            assert_eq!(client.dispatch(), [gone]);
            assert!(!client.running(gone));
            let other = match gone {
                Lane::Sample => Lane::Control,
                Lane::Control => Lane::Sample,
            };
            assert!(client.running(other));
            assert_eq!(sent(), Some(1));
            offer_both(&mut client, 2);
            client.finished(other);
            assert!(client.dispatch().is_empty());
            assert_eq!(sent(), Some(2));
            assert!(client.mailbox.take_sample().is_none());
            assert!(client.mailbox.take_control().is_none());
        }
    }
    #[test]
    fn answers_name_the_lane_they_release() {
        assert_eq!(Answer::Stopped(Lane::Control).lane(), Lane::Control);
        assert_eq!(
            Answer::Cores {
                menu: 0,
                pid: 1,
                ticks: 2,
                outcome: Err("fixture".into()),
            }
            .lane(),
            Lane::Control
        );
    }
}
