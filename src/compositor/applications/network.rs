use super::*;

/// The environment entry through which an unprivileged application finds the
/// broker's content-free machine-network counters.
pub(super) const APPLICATION_NETWORK_ACCOUNTING_ENV: &str =
    "SEEDDESK_APPLICATION_NETWORK_ACCOUNTING";

const APPLICATION_NETWORK_ACCOUNTING_NAME: &str =
    crate::locations::APPLICATION_NETWORK_ACCOUNTING_NAME;
pub(super) const APPLICATION_CONTROL_GROUP: &str = crate::spawner::APPLICATION_CONTROL_GROUP;
/// The login's account-delegated part, where the broker makes launch groups.
pub(super) const DELEGATED_GROUP: &str = crate::spawner::DELEGATED_GROUP;

/// Wraps cgroup.events in an epoll fd so EPOLLPRI changes surface as readable to calloop.
struct PriorityEvents {
    queue: OwnedFd,
    file: File,
}

impl PriorityEvents {
    fn new(file: File) -> std::io::Result<Self> {
        // SAFETY: epoll_create1 has no pointer arguments and returns a new fd.
        let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the successful call returned this owned descriptor.
        let queue = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut event = libc::epoll_event {
            events: libc::EPOLLPRI as u32,
            u64: 0,
        };
        // SAFETY: both descriptors are held and event is initialized. epoll also
        // reports errors/hangups, so a removed group reaches the cleanup path.
        if unsafe {
            libc::epoll_ctl(
                queue.as_raw_fd(),
                libc::EPOLL_CTL_ADD,
                file.as_raw_fd(),
                &mut event,
            )
        } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self { queue, file })
    }
}

impl AsFd for PriorityEvents {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.queue.as_fd()
    }
}

const APPLICATION_CONTROL_GROUP_PREFIX: &str = crate::spawner::LAUNCH_GROUP_PREFIX;
const APPLICATION_NETWORK_SCHEMA: u32 = 2;
const EMPTY_CONTROL_GROUP_RETENTION: Duration = Duration::from_secs(3);
const MACHINE_COUNTER_SAMPLE_INTERVAL: Duration = Duration::from_millis(500);
const MACHINE_COUNTER_IDLE_RETENTION: Duration = Duration::from_secs(60);
const MAX_MACHINE_NETWORK_GROUPS: u32 = 4096;
const UNASSIGNED_CONTROL_GROUP_ID: u64 = 0;
/// Xattr naming the focused launch group for the scheduler; absent when unfocused.
const FRONT_LAUNCH_XATTR: &str = "user.seeddesk.front";

// Linux bpf.h UAPI constants inlined because libc does not wrap the bpf syscall.
// The bytecode uses no BTF, kernel addresses, packet data, or user input—only ifindex, packet
// length, and cgroup id.
const BPF_MAP_CREATE: libc::c_uint = 0;
const BPF_MAP_LOOKUP_ELEM: libc::c_uint = 1;
const BPF_MAP_UPDATE_ELEM: libc::c_uint = 2;
const BPF_MAP_DELETE_ELEM: libc::c_uint = 3;
const BPF_MAP_GET_NEXT_KEY: libc::c_uint = 4;
const BPF_PROG_LOAD: libc::c_uint = 5;
const BPF_LINK_CREATE: libc::c_uint = 28;
const BPF_MAP_TYPE_HASH: u32 = 1;
const BPF_MAP_TYPE_ARRAY: u32 = 2;
const BPF_PROG_TYPE_CGROUP_SKB: u32 = 8;
const BPF_CGROUP_INET_INGRESS: u32 = 0;
const BPF_CGROUP_INET_EGRESS: u32 = 1;
const BPF_PSEUDO_MAP_FD: u8 = 1;
const BPF_FUNC_MAP_LOOKUP_ELEM: i32 = 1;
const BPF_FUNC_MAP_UPDATE_ELEM: i32 = 2;
const BPF_FUNC_SKB_CGROUP_ID: i32 = 79;
const BPF_NOEXIST: i32 = 1;
const BPF_OBJ_NAME_LEN: usize = 16;
const BPF_VERIFIER_LOG_BYTES: usize = 16 * 1024;

const BPF_LD_MAP_FD: u8 = 0x18;
const BPF_LDX_WORD: u8 = 0x61;
const BPF_STORE_WORD: u8 = 0x62;
const BPF_STORE_DWORD_IMMEDIATE: u8 = 0x7a;
const BPF_STORE_DWORD_REGISTER: u8 = 0x7b;
const BPF_MOV64_IMMEDIATE: u8 = 0xb7;
const BPF_MOV64_REGISTER: u8 = 0xbf;
const BPF_ADD64_IMMEDIATE: u8 = 0x07;
const BPF_JUMP_EQUAL_IMMEDIATE: u8 = 0x15;
const BPF_JUMP_NOT_EQUAL_IMMEDIATE: u8 = 0x55;
const BPF_CALL: u8 = 0x85;
const BPF_ATOMIC_ADD64: u8 = 0xdb;
const BPF_EXIT: u8 = 0x95;

// Stable offsets in the append-only `struct __sk_buff` BPF context.
const SKB_LENGTH_OFFSET: i16 = 0;
const SKB_INTERFACE_INDEX_OFFSET: i16 = 40;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BpfInstruction {
    code: u8,
    registers: u8,
    offset: i16,
    immediate: i32,
}

impl BpfInstruction {
    const fn new(code: u8, destination: u8, source: u8, offset: i16, immediate: i32) -> Self {
        Self {
            code,
            registers: destination | (source << 4),
            offset,
            immediate,
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct BpfMapCreate {
    map_type: u32,
    key_size: u32,
    value_size: u32,
    max_entries: u32,
    map_flags: u32,
    inner_map_fd: u32,
    numa_node: u32,
    map_name: [u8; BPF_OBJ_NAME_LEN],
    map_ifindex: u32,
    btf_fd: u32,
    btf_key_type_id: u32,
    btf_value_type_id: u32,
    btf_vmlinux_value_type_id: u32,
    map_extra: u64,
}

#[repr(C)]
struct BpfMapElement {
    map_fd: u32,
    padding: u32,
    key: u64,
    value: u64,
    flags: u64,
}

#[repr(C)]
struct BpfProgramLoad {
    program_type: u32,
    instruction_count: u32,
    instructions: u64,
    license: u64,
    log_level: u32,
    log_size: u32,
    log: u64,
    kernel_version: u32,
    program_flags: u32,
    program_name: [u8; BPF_OBJ_NAME_LEN],
    program_ifindex: u32,
    expected_attach_type: u32,
}

#[repr(C)]
#[derive(Default)]
struct BpfLinkCreate {
    program_fd: u32,
    target_fd: u32,
    attach_type: u32,
    flags: u32,
    trailing: [u64; 2],
}

struct CounterAttachment {
    map: OwnedFd,
    _link: OwnedFd,
}

struct ApplicationCounterAttachments {
    received: CounterAttachment,
    sent: CounterAttachment,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MachineNetworkCounters {
    received: u64,
    sent: u64,
}

#[derive(Clone, Copy)]
struct MachineCounterState {
    counters: MachineNetworkCounters,
    last_changed: Instant,
}

struct MachineCounterAttachment {
    map: OwnedFd,
    _received_link: Option<OwnedFd>,
    _sent_link: Option<OwnedFd>,
    prune: bool,
    states: HashMap<u64, MachineCounterState>,
    last_unassigned: MachineNetworkCounters,
    unassigned_reported: bool,
}

impl CounterAttachment {
    fn read(&self) -> io::Result<u64> {
        let key = 0_u32;
        let mut value = 0_u64;
        let mut attributes = BpfMapElement {
            map_fd: u32::try_from(self.map.as_raw_fd())
                .map_err(|_| io::Error::from_raw_os_error(libc::EBADF))?,
            padding: 0,
            key: pointer_value(&key),
            value: mutable_pointer_value(&mut value),
            flags: 0,
        };
        bpf_call(
            BPF_MAP_LOOKUP_ELEM,
            std::ptr::from_mut(&mut attributes).cast(),
            std::mem::size_of::<BpfMapElement>(),
        )?;
        Ok(value)
    }
}

impl MachineCounterAttachment {
    fn read(
        &mut self,
        now: Instant,
    ) -> Result<(Vec<(u64, MachineNetworkCounters)>, MachineNetworkCounters)> {
        let entries = read_machine_counter_map(&self.map)?;
        let present = entries.keys().copied().collect::<HashSet<_>>();
        self.states
            .retain(|cgroup_id, _| present.contains(cgroup_id));

        let unassigned = entries
            .get(&UNASSIGNED_CONTROL_GROUP_ID)
            .copied()
            .unwrap_or_default();
        if !self.unassigned_reported
            && (unassigned.received > self.last_unassigned.received
                || unassigned.sent > self.last_unassigned.sent)
        {
            self.unassigned_reported = true;
            warn!(
                event = "machine_network_accounting_unassigned",
                received_bytes = unassigned
                    .received
                    .saturating_sub(self.last_unassigned.received),
                sent_bytes = unassigned.sent.saturating_sub(self.last_unassigned.sent),
                "some network traffic had no usable cgroup identity or arrived while the bounded accounting map was full"
            );
        }
        self.last_unassigned = unassigned;

        let mut stale = Vec::new();
        let mut groups = Vec::with_capacity(entries.len().saturating_sub(1));
        for (cgroup_id, counters) in entries {
            if cgroup_id == UNASSIGNED_CONTROL_GROUP_ID {
                continue;
            }
            let state = self.states.entry(cgroup_id).or_insert(MachineCounterState {
                counters,
                last_changed: now,
            });
            if state.counters != counters {
                state.counters = counters;
                state.last_changed = now;
            } else if self.prune
                && now.saturating_duration_since(state.last_changed)
                    >= MACHINE_COUNTER_IDLE_RETENTION
            {
                stale.push(cgroup_id);
                continue;
            }
            groups.push((cgroup_id, counters));
        }
        for cgroup_id in stale {
            if self.prune {
                delete_machine_counter(&self.map, cgroup_id)?;
            }
            self.states.remove(&cgroup_id);
        }
        groups.sort_unstable_by_key(|(cgroup_id, _)| *cgroup_id);
        Ok((groups, unassigned))
    }
}

/// Drop removes the cgroup; only drop on LaunchGroupWork, never the broker loop.
struct ApplicationNetworkAccount {
    cgroup_id: u64,
    control_group: PathBuf,
    kernel_path: String,
    leader_pid: u32,
    leader_start_ticks: u64,
    fallback_counters: Option<ApplicationCounterAttachments>,
    /// Held open since creation so reads avoid the global cgroup tree lock.
    events: Option<File>,
    empty_since: Option<Instant>,
    event_source: Option<smithay::reexports::calloop::RegistrationToken>,
    watch_failed: bool,
}

impl ApplicationNetworkAccount {
    fn populated(&self) -> Option<bool> {
        use std::os::unix::fs::FileExt;
        let mut events = [0_u8; 256];
        let length = match self.events.as_ref()?.read_at(&mut events, 0) {
            Ok(length) => length,
            // A removed group's open file reads as gone.
            Err(error) if matches!(error.raw_os_error(), Some(libc::ENODEV | libc::ENOENT)) => {
                return Some(false)
            }
            Err(_) => return None,
        };
        std::str::from_utf8(&events[..length])
            .ok()?
            .lines()
            .find_map(|line| {
                let mut fields = line.split_ascii_whitespace();
                (fields.next()? == "populated")
                    .then(|| fields.next().and_then(|value| value.parse::<u8>().ok()) == Some(1))
            })
    }
}

impl Drop for ApplicationNetworkAccount {
    fn drop(&mut self) {
        // Drop fallback BPF links, when present, and the events file before
        // removing the now-empty cgroup. A live process makes remove_dir fail
        // harmlessly and the login-session cleanup still owns that subtree.
        self.fallback_counters = None;
        self.events = None;
        remove_emptied_inner_groups(&self.control_group, INNER_GROUP_LEVELS);
        let _ = fs::remove_dir(&self.control_group);
    }
}

/// How deep the groups a launch's programs make inside its own group are
/// looked for when the launch is gone: a tab of a terminal opened for an
/// agent, and a Mutator chat's host.
const INNER_GROUP_LEVELS: usize = 4;

/// Removes inner cgroups (e.g. SeedTerm tabs, Mutator chats) deepest-first because the kernel
/// refuses to rmdir a cgroup containing child groups.
/// Groups still held busy by the kernel stay under login-session cleanup.
fn remove_emptied_inner_groups(group: &Path, levels: usize) {
    if levels == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(group) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let inner = entry.path();
            remove_emptied_inner_groups(&inner, levels - 1);
            let _ = fs::remove_dir(&inner);
        }
    }
}

/// Plan passed from the compositor loop to a launch worker so cgroup tree operations never run on
/// the event loop.
/// Creating/removing cgroups contends on the kernel's global cgroup lock (e.g. during tests) and
/// would stall pointer and key delivery.
pub(super) struct LaunchGroupPlan {
    serial: u64,
    fixed: bool,
    fallback_counters: bool,
    loopback_interface: u32,
    login_session_procs: PathBuf,
    inbox: LaunchGroupInbox,
}

impl LaunchGroupPlan {
    pub(super) fn serial(&self) -> u64 {
        self.serial
    }

    /// Creates the per-launch cgroup and hands it to accounting before returning (before launch
    /// completion reaches the loop).
    /// Failure costs only telemetry for ordinary launches, whereas retained helpers require this
    /// proof for tree custody.
    pub(super) fn prepare(&self) -> Option<crate::spawner::DedicatedLaunchGroup> {
        match prepare_launch_group(self) {
            Ok((group, dedicated)) => {
                self.inbox.send(LaunchGroupNews::Prepared(group));
                Some(dedicated)
            }
            Err(error) => {
                self.inbox.send(LaunchGroupNews::PreparationFailed {
                    serial: self.serial,
                    error,
                });
                None
            }
        }
    }
}

struct PreparedLaunchGroup {
    serial: u64,
    /// The session's application group the launch group was made in, when
    /// the broker owns it rather than the login's delegated part.
    root: Option<PathBuf>,
    account: ApplicationNetworkAccount,
}

enum LaunchGroupNews {
    Prepared(PreparedLaunchGroup),
    PreparationFailed {
        serial: u64,
        error: anyhow::Error,
    },
    Joined {
        serial: u64,
        pid: u32,
        start_ticks: u64,
    },
    Missed {
        serial: u64,
        pid: u32,
    },
    FrontUnnamed(io::Error),
    #[cfg(test)]
    Settled(std::sync::mpsc::Sender<()>),
}

#[derive(Clone)]
struct LaunchGroupInbox {
    sender: std::sync::mpsc::Sender<LaunchGroupNews>,
    wake: Option<smithay::reexports::calloop::ping::Ping>,
}

impl LaunchGroupInbox {
    fn send(&self, news: LaunchGroupNews) {
        if self.sender.send(news).is_ok() {
            if let Some(wake) = &self.wake {
                wake.ping();
            }
        }
    }
}

enum LaunchGroupTask {
    NameFront {
        parent: PathBuf,
        name: Option<OsString>,
    },
    Retire(ApplicationNetworkAccount),
    RemoveDirectory(PathBuf),
    Membership {
        serial: u64,
        pid: u32,
        start_ticks: u64,
        kernel_path: String,
    },
    #[cfg(test)]
    Settle(std::sync::mpsc::Sender<()>),
}

impl LaunchGroupTask {
    fn perform(self) -> Option<LaunchGroupNews> {
        match self {
            Self::NameFront { parent, name } => name_front_launch(&parent, name.as_deref())
                .err()
                .map(LaunchGroupNews::FrontUnnamed),
            Self::Retire(account) => {
                drop(account);
                None
            }
            Self::RemoveDirectory(directory) => {
                let _ = fs::remove_dir(directory);
                None
            }
            Self::Membership {
                serial,
                pid,
                start_ticks,
                kernel_path,
            } => {
                let membership =
                    fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
                Some(if process_is_in_control_group(&membership, &kernel_path) {
                    LaunchGroupNews::Joined {
                        serial,
                        pid,
                        start_ticks,
                    }
                } else {
                    LaunchGroupNews::Missed { serial, pid }
                })
            }
            #[cfg(test)]
            Self::Settle(settled) => Some(LaunchGroupNews::Settled(settled)),
        }
    }
}

/// The thread that changes the cgroup tree for the loop, idle until the loop
/// hands it something. Should it be unavailable, the loop does the work
/// itself, as before there was one: slower to the person, never wrong.
struct LaunchGroupWork {
    sender: Option<std::sync::mpsc::Sender<LaunchGroupTask>>,
    thread: Option<std::thread::JoinHandle<()>>,
    inbox: LaunchGroupInbox,
}

impl LaunchGroupWork {
    fn start(inbox: LaunchGroupInbox) -> Self {
        let (sender, tasks) = std::sync::mpsc::channel::<LaunchGroupTask>();
        let news = inbox.clone();
        let thread = std::thread::Builder::new()
            .name("seeddesk-launch-groups".to_owned())
            .spawn(move || {
                for task in tasks {
                    if let Some(answer) = task.perform() {
                        news.send(answer);
                    }
                }
            });
        match thread {
            Ok(thread) => Self {
                sender: Some(sender),
                thread: Some(thread),
                inbox,
            },
            Err(error) => {
                warn!(event = "launch_group_worker_unavailable", %error,
                    "launch groups are changed on the desktop's own thread, which may pause the pointer while other programs change theirs");
                Self {
                    sender: None,
                    thread: None,
                    inbox,
                }
            }
        }
    }

    fn submit(&self, task: LaunchGroupTask) {
        let task = match &self.sender {
            Some(sender) => match sender.send(task) {
                Ok(()) => return,
                Err(std::sync::mpsc::SendError(task)) => task,
            },
            None => task,
        };
        if let Some(answer) = task.perform() {
            self.inbox.send(answer);
        }
    }

    fn finish(&mut self) {
        self.sender = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum NetworkAccountingCoverage {
    Machine,
    SeeddeskApplications,
}

#[derive(Serialize)]
struct ApplicationNetworkDocument {
    schema: u32,
    sampled_monotonic_ns: u64,
    available: bool,
    coverage: NetworkAccountingCoverage,
    groups: Vec<ApplicationNetworkSample>,
    unassigned_received_bytes: u64,
    unassigned_sent_bytes: u64,
}

#[derive(Clone, Copy, Serialize)]
struct ApplicationNetworkSample {
    cgroup_id: u64,
    leader_pid: Option<u32>,
    leader_start_ticks: Option<u64>,
    received_bytes: u64,
    sent_bytes: u64,
}

/// Broker-owned machine network accounting using one shared root ingress/egress BPF pair by cgroup
/// id, with per-launch array counters as a mutually exclusive fallback.
/// Published data holds only cgroup ids, numeric PIDs, and byte counts—never addresses, ports,
/// contents, or cgroup paths.
pub(super) struct ApplicationNetworkAccounting {
    loop_handle: Option<smithay::reexports::calloop::LoopHandle<'static, Runtime>>,
    next_account_poll: Option<Instant>,
    next_observation: Instant,
    publication: PathBuf,
    control_group_root: Option<PathBuf>,
    accounts: BTreeMap<u64, ApplicationNetworkAccount>,
    machine: Option<MachineCounterAttachment>,
    machine_groups: Vec<ApplicationNetworkSample>,
    machine_unassigned: MachineNetworkCounters,
    machine_sampled_monotonic_ns: u64,
    next_machine_sample: Instant,
    machine_sample_failed: bool,
    supported: bool,
    unavailable: bool,
    publication_failed: bool,
    loopback_interface: u32,
    fixed: bool,
    remote: Option<crate::network_service::Counters>,
    reconnect: Option<crate::network_service::Reconnect>,
    next_reconnect: Instant,
    reset_baselines: HashMap<u64, Option<MachineNetworkCounters>>,
    /// The application group the front launch is named on, known once a
    /// launch in front has a group of its own.
    front_parent: Option<PathBuf>,
    /// The launch group last named there: nothing named yet, or the name,
    /// or `Some(None)` once the attribute was removed.
    // Last submitted desire; the publisher owns acknowledgement and retries.
    front_named: Option<Option<OsString>>,
    /// Whether naming it has failed, which is told once.
    front_failed: bool,
    groups: LaunchGroupWork,
    news: std::sync::mpsc::Receiver<LaunchGroupNews>,
    /// Wakes the loop for news, until [`Self::attach`] gives it the loop.
    news_wake: Option<smithay::reexports::calloop::ping::PingSource>,
}

fn launch_group_channels() -> (
    LaunchGroupWork,
    std::sync::mpsc::Receiver<LaunchGroupNews>,
    Option<smithay::reexports::calloop::ping::PingSource>,
) {
    let (sender, news) = std::sync::mpsc::channel();
    let (wake, news_wake) = match smithay::reexports::calloop::ping::make_ping() {
        Ok((wake, source)) => (Some(wake), Some(source)),
        Err(error) => {
            warn!(event = "launch_group_news_unavailable", %error,
                "launch groups are adopted on the next desktop turn rather than at once");
            (None, None)
        }
    };
    let groups = LaunchGroupWork::start(LaunchGroupInbox { sender, wake });
    (groups, news, news_wake)
}

impl ApplicationNetworkAccounting {
    /// Accounting that attaches nothing, for the headless session harness,
    /// which may not touch the machine's cgroup tree: exactly what a kernel
    /// without the counters gives a real session.
    #[cfg(test)]
    pub(super) fn unavailable(runtime_directory: &Path) -> Self {
        let (groups, news, news_wake) = launch_group_channels();
        Self {
            loop_handle: None,
            next_account_poll: None,
            next_observation: crate::clock::behaviour(),
            publication: runtime_directory.join(APPLICATION_NETWORK_ACCOUNTING_NAME),
            control_group_root: None,
            accounts: BTreeMap::new(),
            supported: false,
            machine: None,
            machine_groups: Vec::new(),
            machine_unassigned: MachineNetworkCounters::default(),
            machine_sampled_monotonic_ns: 0,
            next_machine_sample: crate::clock::behaviour(),
            machine_sample_failed: false,
            unavailable: true,
            publication_failed: false,
            loopback_interface: 0,
            fixed: false,
            remote: None,
            reconnect: None,
            next_reconnect: crate::clock::behaviour(),
            reset_baselines: HashMap::new(),
            front_parent: None,
            front_named: None,
            front_failed: false,
            groups,
            news,
            news_wake,
        }
    }

    #[cfg(test)]
    pub(super) fn fixed_unavailable(runtime_directory: &Path) -> Self {
        let mut accounting = Self::unavailable(runtime_directory);
        accounting.fixed = true;
        accounting
    }

    pub(super) fn new(runtime_directory: &Path) -> Result<Self> {
        let loopback_interface = loopback_interface_index();
        let fixed = crate::network_service::installed();
        let machine = if fixed {
            Ok(None)
        } else {
            File::open(CONTROL_GROUP_ROOT)
                .context("open the unified cgroup root")
                .and_then(|root| {
                    attach_machine_counter(root.as_raw_fd(), loopback_interface)
                        .context("attach the machine-wide cgroup byte counters")
                })
                .map(Some)
        };
        let machine = match machine {
            Ok(machine) => machine,
            Err(error) => {
                warn!(
                    event = "machine_network_accounting_unavailable",
                    error = %format_args!("{error:#}"),
                    "Task Manager will fall back to network accounting for SeedDesk applications"
                );
                None
            }
        };
        let now = crate::clock::behaviour();
        let (groups, news, news_wake) = launch_group_channels();
        let mut accounting = Self {
            loop_handle: None,
            next_account_poll: None,
            next_observation: crate::clock::behaviour(),
            publication: runtime_directory.join(APPLICATION_NETWORK_ACCOUNTING_NAME),
            control_group_root: None,
            accounts: BTreeMap::new(),
            supported: machine.is_some(),
            machine,
            machine_groups: Vec::new(),
            machine_unassigned: MachineNetworkCounters::default(),
            machine_sampled_monotonic_ns: 0,
            next_machine_sample: now,
            machine_sample_failed: false,
            unavailable: fixed,
            publication_failed: false,
            loopback_interface,
            fixed,
            remote: None,
            reconnect: None,
            next_reconnect: now,
            reset_baselines: HashMap::new(),
            front_parent: None,
            front_named: None,
            front_failed: false,
            groups,
            news,
            news_wake,
        };
        accounting.refresh_remote(now);
        let _ = accounting.refresh_machine_sample(now);
        accounting.publish();
        Ok(accounting)
    }

    pub(super) fn publication(&self) -> &Path {
        &self.publication
    }

    pub(super) fn attach(
        &mut self,
        handle: smithay::reexports::calloop::LoopHandle<'static, Runtime>,
    ) {
        if let Some(wake) = self.news_wake.take() {
            if let Err(error) = handle.insert_source(wake, |(), _, runtime| {
                runtime.application_network.receive_news();
            }) {
                warn!(event = "launch_group_news_unavailable", error = %error.error,
                    "launch groups are adopted on the next desktop turn rather than at once");
            }
        }
        self.loop_handle = Some(handle);
    }

    fn watch_account(&mut self, serial: u64) {
        use smithay::reexports::calloop::{generic::Generic, Interest, Mode, PostAction};
        use std::os::unix::fs::FileExt;
        let Some(handle) = &self.loop_handle else {
            return;
        };
        let Some(account) = self.accounts.get_mut(&serial) else {
            return;
        };
        if account.event_source.is_some() {
            return;
        }
        let watched = (|| -> Result<_> {
            // A second descriptor of the file held since the group was made:
            // the source owns this one, and the path is never looked up again.
            let events = account
                .events
                .as_ref()
                .context("the launch group's events file is not open")?
                .try_clone()?;
            events.read_at(&mut [0; 256], 0)?;
            handle
                .insert_source(
                    Generic::new(PriorityEvents::new(events)?, Interest::READ, Mode::Level),
                    move |_, events, runtime| {
                        let valid = events.file.read_at(&mut [0; 256], 0).is_ok();
                        if !valid {
                            if let Some(account) =
                                runtime.application_network.accounts.get_mut(&serial)
                            {
                                account.event_source = None;
                            }
                        }
                        runtime.application_network.next_account_poll =
                            Some(crate::clock::behaviour());
                        Ok(if valid {
                            PostAction::Continue
                        } else {
                            PostAction::Remove
                        })
                    },
                )
                .map_err(|error| anyhow!("watch application group: {}", error.error))
        })();
        match watched {
            Ok(source) => {
                account.event_source = Some(source);
                account.watch_failed = false;
            }
            Err(error) => {
                if !account.watch_failed {
                    warn!(event = "application_group_watch_failed", %error,
                        "Application group cleanup is checked once a second until its change notifications return");
                    account.watch_failed = true;
                }
            }
        }
        // Inspect once after launch even if the initial populated transition
        // preceded registration. Later transitions announce themselves.
        self.next_account_poll = Some(crate::clock::behaviour());
    }

    pub(super) fn maintenance_deadline(&self) -> Option<Instant> {
        self.next_account_poll
            .into_iter()
            .chain(self.accounts.values().filter_map(|account| {
                account
                    .empty_since
                    .map(|since| since + EMPTY_CONTROL_GROUP_RETENTION)
            }))
            .min()
    }

    pub(super) fn maintain_accounts_if_due(&mut self) {
        self.receive_news();
        let now = crate::clock::behaviour();
        if self
            .maintenance_deadline()
            .is_some_and(|deadline| now >= deadline)
        {
            if self.retire_empty_accounts(now) {
                self.publish();
            }
            let unfollowed = self
                .accounts
                .iter()
                .filter_map(|(serial, account)| account.event_source.is_none().then_some(*serial))
                .collect::<Vec<_>>();
            for serial in unfollowed {
                self.watch_account(serial);
            }
            if self.loop_handle.is_some()
                && self
                    .accounts
                    .values()
                    .any(|account| account.event_source.is_none())
            {
                self.next_account_poll = Some(now + Duration::from_secs(1));
            }
        }
    }

    /// Names the focused launch's cgroup on its parent (or clears it when unfocused or ungrouped).
    /// Writes only on change, and failures drop only the telemetry reading, never the desktop.
    pub(super) fn publish_front(&mut self, front: Option<u64>) {
        let group = front
            .and_then(|serial| self.accounts.get(&serial))
            .map(|account| account.control_group.as_path());
        if let Some(parent) = group.and_then(Path::parent) {
            if self.front_parent.as_deref() != Some(parent) {
                self.front_parent = Some(parent.to_owned());
                self.front_named = None;
            }
        }
        let Some(parent) = self.front_parent.as_deref() else {
            return;
        };
        let name = group.and_then(Path::file_name).map(OsStr::to_owned);
        if self.front_named.as_ref() == Some(&name) {
            return;
        }
        self.groups.submit(LaunchGroupTask::NameFront {
            parent: parent.to_owned(),
            name: name.clone(),
        });
        self.front_named = Some(name);
    }

    /// Plans whether a launch gets a dedicated cgroup (prepared off-loop by
    /// LaunchGroupPlan::prepare) or stays in the login-session cgroup.
    /// Never touches the cgroup tree itself.
    pub(super) fn plan_launch(
        &mut self,
        login_session_procs: &Path,
        serial: u64,
    ) -> Option<LaunchGroupPlan> {
        if self.unavailable && !self.fixed {
            return None;
        }
        self.receive_news();
        Some(LaunchGroupPlan {
            serial,
            fixed: self.fixed,
            fallback_counters: !self.fixed && self.machine.is_none(),
            loopback_interface: self.loopback_interface,
            login_session_procs: login_session_procs.to_owned(),
            inbox: self.groups.inbox.clone(),
        })
    }

    pub(super) fn receive_news(&mut self) {
        while let Ok(news) = self.news.try_recv() {
            self.handle_news(news);
        }
    }

    /// Waits until the launch group thread has done everything handed to it
    /// so far, and reads what it reported. Its queue is ordered, so no clock
    /// decides when that is.
    #[cfg(test)]
    fn settle(&mut self) {
        let (settled, done) = std::sync::mpsc::channel();
        self.groups.submit(LaunchGroupTask::Settle(settled));
        while done.try_recv().is_err() {
            let news = self.news.recv().expect("the launch group thread ended");
            self.handle_news(news);
        }
    }

    fn handle_news(&mut self, news: LaunchGroupNews) {
        match news {
            LaunchGroupNews::Prepared(group) => self.adopt_launch_group(group),
            LaunchGroupNews::PreparationFailed { serial, error } => {
                self.launch_group_failed(serial, &error);
            }
            LaunchGroupNews::Joined {
                serial,
                pid,
                start_ticks,
            } => {
                if let Some(account) = self.accounts.get_mut(&serial) {
                    account.leader_pid = pid;
                    account.leader_start_ticks = start_ticks;
                    self.publish();
                }
            }
            LaunchGroupNews::Missed { serial, pid } => {
                if self.accounts.contains_key(&serial) {
                    warn!(
                        event = "application_network_accounting_join_failed",
                        pid,
                        launch = serial,
                        "the application runs in its login session without network attribution"
                    );
                    self.retire(serial);
                    self.publish();
                }
            }
            LaunchGroupNews::FrontUnnamed(error) => {
                if !self.front_failed {
                    self.front_failed = true;
                    warn!(
                        event = "front_application_unpublished",
                        %error,
                        "background work cannot tell which application is in front of the person"
                    );
                }
            }
            #[cfg(test)]
            LaunchGroupNews::Settled(settled) => {
                let _ = settled.send(());
            }
        }
    }

    fn adopt_launch_group(&mut self, group: PreparedLaunchGroup) {
        let PreparedLaunchGroup {
            serial,
            root,
            account,
        } = group;
        let conflict = if serial == 0 || self.accounts.contains_key(&serial) {
            Some(anyhow!(
                "application launch serial {serial} already has a network account"
            ))
        } else {
            match (&root, &self.control_group_root) {
                (Some(root), Some(existing)) if root != existing => {
                    Some(anyhow!("login-session control group changed"))
                }
                _ => None,
            }
        };
        if let Some(error) = conflict {
            self.groups.submit(LaunchGroupTask::Retire(account));
            self.launch_group_failed(serial, &error);
            return;
        }
        if self.control_group_root.is_none() {
            self.control_group_root = root;
        }
        self.accounts.insert(serial, account);
        self.watch_account(serial);
        self.supported = true;
        self.publish();
    }

    fn launch_group_failed(&mut self, serial: u64, error: &anyhow::Error) {
        // A first failure says this machine cannot supply the facility. A
        // later resource-local failure leaves existing accounts truthful and
        // omits only this launch.
        if !self.supported {
            self.unavailable = true;
        }
        warn!(
            event = "application_network_accounting_unavailable",
            launch = serial,
            error = %format_args!("{error:#}"),
            "applications still run, but Task Manager cannot attribute their network activity"
        );
        self.publish();
    }

    /// Bind a prepared account to the process that actually crossed exec.
    /// This detects a failed pre-exec cgroup write before a zero counter could
    /// be mistaken for an idle application.
    pub(super) fn process_started(&mut self, serial: u64, pid: u32, start_ticks: u64) {
        // The launch worker handed over the group before it reported the
        // start that led here.
        self.receive_news();
        let Some(account) = self.accounts.get(&serial) else {
            return;
        };
        // Reading a process's group may wait on the cgroup lock, so the
        // thread reads it and the answer arrives as news.
        self.groups.submit(LaunchGroupTask::Membership {
            serial,
            pid,
            start_ticks,
            kernel_path: account.kernel_path.clone(),
        });
    }

    /// Observer requests coalesce at the former sampling ceiling. Several
    /// readers must not turn the census into work on every service answer.
    pub(super) fn observe(&mut self) {
        let now = crate::clock::behaviour();
        if now < self.next_observation {
            return;
        }
        self.next_observation = now + Duration::from_millis(250);
        self.maintain();
    }

    /// Refresh the world-readable numeric snapshot and retire cgroups only
    /// after their complete process lineage has remained empty long enough for
    /// the last counter sample to be observed.
    pub(super) fn maintain(&mut self) {
        let now = crate::clock::behaviour();
        let reconnected = self.refresh_remote(now);
        let publish_sample =
            self.machine.is_none() || self.refresh_machine_sample(now) || reconnected;
        let retired_any = self.retire_empty_accounts(now);
        if publish_sample || retired_any {
            self.publish();
        }
    }

    fn retire_empty_accounts(&mut self, now: Instant) -> bool {
        self.next_account_poll = (self.loop_handle.is_some()
            && self
                .accounts
                .values()
                .any(|account| account.event_source.is_none()))
        .then_some(now + Duration::from_secs(1));
        let mut retired = Vec::new();
        for (serial, account) in &mut self.accounts {
            match account.populated() {
                Some(true) => account.empty_since = None,
                Some(false) => {
                    let empty_since = account.empty_since.get_or_insert(now);
                    if now.saturating_duration_since(*empty_since) >= EMPTY_CONTROL_GROUP_RETENTION
                    {
                        retired.push(*serial);
                    }
                }
                None => {}
            }
        }
        let retired_any = !retired.is_empty();
        for serial in retired {
            self.retire(serial);
        }
        retired_any
    }

    /// Adopts a successful service reconnect, including invalidating duplicate focus suppression.
    fn adopt_reconnected_counters(
        &mut self,
        machine: Option<MachineCounterAttachment>,
        now: Instant,
    ) {
        // Reset baselines to None so reconnect starts fresh instead of spiking rates.
        self.reset_baselines = self
            .machine_groups
            .iter()
            .map(|group| (group.cgroup_id, None))
            .chain(
                self.accounts
                    .values()
                    .map(|account| (account.cgroup_id, None)),
            )
            .chain([(UNASSIGNED_CONTROL_GROUP_ID, None)])
            .collect();
        // A new fixed service may have lost its foreground marker.
        // Resubmit the current focus on the next broker turn.
        self.front_named = None;
        self.machine = machine;
        self.machine_groups.clear();
        self.machine_unassigned = MachineNetworkCounters::default();
        self.machine_sample_failed = false;
        self.next_machine_sample = now;
        self.unavailable = false;
        self.supported = self.machine.is_some() || !self.accounts.is_empty();
    }

    fn refresh_remote(&mut self, now: Instant) -> bool {
        if !self.fixed
            || self
                .remote
                .as_ref()
                .is_some_and(|remote| remote.alive().is_ok())
        {
            return false;
        }
        self.unavailable = true;
        if let Some(result) = self.reconnect.as_ref().and_then(|worker| worker.poll()) {
            self.reconnect = None;
            match result.and_then(|remote| {
                remote.alive()?;
                let machine = if remote.machine {
                    Some(MachineCounterAttachment {
                        map: remote.map.try_clone()?,
                        _received_link: None,
                        _sent_link: None,
                        prune: false,
                        states: HashMap::new(),
                        last_unassigned: MachineNetworkCounters::default(),
                        unassigned_reported: false,
                    })
                } else {
                    None
                };
                Ok((remote, machine))
            }) {
                Ok((remote, machine)) => {
                    if !remote.machine {
                        warn!(event = "machine_network_accounting_unavailable",
                            "Task Manager will fall back to network accounting for SeedDesk applications");
                    }
                    self.remote = Some(remote);
                    self.adopt_reconnected_counters(machine, now);
                    info!(
                        event = "fixed_network_accounting_ready",
                        machine = self.machine.is_some(),
                        "Task Manager reads the installed fixed network counters"
                    );
                    return true;
                }
                Err(error) => warn!(event = "fixed_network_accounting_unavailable", %error,
                    "Task Manager cannot read the installed fixed network counters"),
            }
        }
        if self.reconnect.is_none() && now >= self.next_reconnect {
            self.next_reconnect = now + Duration::from_secs(5);
            match crate::network_service::Reconnect::start() {
                Ok(worker) => self.reconnect = Some(worker),
                Err(error) => warn!(event = "fixed_network_accounting_unavailable", %error,
                    "Task Manager cannot reconnect to the installed counter service"),
            }
        }
        false
    }

    fn refresh_machine_sample(&mut self, now: Instant) -> bool {
        if self.machine.is_none() || now < self.next_machine_sample {
            return false;
        }
        self.next_machine_sample = now + MACHINE_COUNTER_SAMPLE_INTERVAL;
        let sampled_monotonic_ns = monotonic_nanos();
        let sampled = self
            .remote
            .as_ref()
            .map_or(Ok(()), |remote| remote.alive())
            .map_err(anyhow::Error::from)
            .and_then(|()| {
                self.machine
                    .as_mut()
                    .expect("the machine collector was checked")
                    .read(now)
            });
        match sampled {
            Ok((groups, unassigned)) => {
                forget_absent_machine_baselines(&mut self.reset_baselines, &groups);
                self.machine_groups = groups
                    .into_iter()
                    .map(|(cgroup_id, counters)| {
                        let counters =
                            fresh_counter_sample(&mut self.reset_baselines, cgroup_id, counters);
                        ApplicationNetworkSample {
                            cgroup_id,
                            leader_pid: None,
                            leader_start_ticks: None,
                            received_bytes: counters.received,
                            sent_bytes: counters.sent,
                        }
                    })
                    .collect();
                self.machine_unassigned = fresh_counter_sample(
                    &mut self.reset_baselines,
                    UNASSIGNED_CONTROL_GROUP_ID,
                    unassigned,
                );
                self.machine_sampled_monotonic_ns = sampled_monotonic_ns;
                if self.machine_sample_failed {
                    self.machine_sample_failed = false;
                    info!(
                        event = "machine_network_accounting_restored",
                        "Task Manager can attribute machine network activity again"
                    );
                }
            }
            Err(error) if !self.machine_sample_failed => {
                self.machine_sample_failed = true;
                warn!(
                    event = "machine_network_accounting_sample_failed",
                    error = %format_args!("{error:#}"),
                    "Task Manager cannot currently attribute machine network activity"
                );
            }
            Err(_) => {}
        }
        true
    }

    fn retire(&mut self, serial: u64) {
        let Some(mut account) = self.accounts.remove(&serial) else {
            return;
        };
        if let (Some(handle), Some(source)) = (&self.loop_handle, account.event_source.take()) {
            handle.remove(source);
        }
        self.groups.submit(LaunchGroupTask::Retire(account));
    }

    pub(super) fn publish(&mut self) {
        let machine_wide = self.machine.is_some();
        let groups = if machine_wide {
            self.machine_groups.clone()
        } else {
            self.accounts
                .values()
                .filter(|account| account.leader_pid > 0)
                .filter_map(|account| {
                    let (received_bytes, sent_bytes) = if let Some(remote) = &self.remote {
                        remote.alive().ok()?;
                        let (received, sent) =
                            read_storage_counter(&remote.map, account.cgroup_id).ok()?;
                        let counters = fresh_counter_sample(
                            &mut self.reset_baselines,
                            account.cgroup_id,
                            MachineNetworkCounters { received, sent },
                        );
                        (counters.received, counters.sent)
                    } else {
                        let counters = account.fallback_counters.as_ref()?;
                        (counters.received.read().ok()?, counters.sent.read().ok()?)
                    };
                    Some(ApplicationNetworkSample {
                        cgroup_id: account.cgroup_id,
                        leader_pid: Some(account.leader_pid),
                        leader_start_ticks: Some(account.leader_start_ticks),
                        received_bytes,
                        sent_bytes,
                    })
                })
                .collect()
        };
        let unassigned = if machine_wide {
            self.machine_unassigned
        } else {
            MachineNetworkCounters::default()
        };
        let document = ApplicationNetworkDocument {
            schema: APPLICATION_NETWORK_SCHEMA,
            sampled_monotonic_ns: if machine_wide {
                self.machine_sampled_monotonic_ns
            } else {
                monotonic_nanos()
            },
            available: self.supported
                && !self.unavailable
                && (!machine_wide || !self.machine_sample_failed)
                && self
                    .remote
                    .as_ref()
                    .is_none_or(|remote| remote.alive().is_ok()),
            coverage: if machine_wide {
                NetworkAccountingCoverage::Machine
            } else {
                NetworkAccountingCoverage::SeeddeskApplications
            },
            groups,
            unassigned_received_bytes: unassigned.received,
            unassigned_sent_bytes: unassigned.sent,
        };
        let written = serde_json::to_vec(&document)
            .context("encode network counters")
            .and_then(|contents| replace_publication(&self.publication, &contents));
        match written {
            Ok(()) if self.publication_failed => {
                self.publication_failed = false;
                info!(
                    event = "application_network_accounting_publication_restored",
                    "Task Manager can read network activity again"
                );
            }
            Ok(()) => {}
            Err(error) if !self.publication_failed => {
                self.publication_failed = true;
                warn!(
                    event = "application_network_accounting_publication_failed",
                    error = %format_args!("{error:#}"),
                    "Task Manager cannot read network activity"
                );
            }
            Err(_) => {}
        }
    }
}

impl Drop for ApplicationNetworkAccounting {
    fn drop(&mut self) {
        if let (Some(parent), Some(Some(_))) = (&self.front_parent, &self.front_named) {
            self.groups.submit(LaunchGroupTask::NameFront {
                parent: parent.clone(),
                name: None,
            });
        }
        let serials = self.accounts.keys().copied().collect::<Vec<_>>();
        for serial in serials {
            self.retire(serial);
        }
        if let Some(root) = self.control_group_root.take() {
            self.groups.submit(LaunchGroupTask::RemoveDirectory(root));
        }
        // The broker is ending; its groups go before it does.
        self.groups.finish();
    }
}

fn name_front_launch(parent: &Path, name: Option<&OsStr>) -> io::Result<()> {
    let path = CString::new(parent.as_os_str().as_bytes())?;
    let attribute = CString::new(FRONT_LAUNCH_XATTR)?;
    // SAFETY: NUL-terminated strings, and a value buffer of the length passed.
    let result = unsafe {
        match name {
            Some(name) => libc::lsetxattr(
                path.as_ptr(),
                attribute.as_ptr(),
                name.as_bytes().as_ptr().cast(),
                name.len(),
                0,
            ),
            None => libc::lremovexattr(path.as_ptr(), attribute.as_ptr()),
        }
    };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if name.is_none() && error.raw_os_error() == Some(libc::ENODATA) {
        return Ok(());
    }
    Err(error)
}

impl Runtime {
    /// The launch whose window holds the keyboard focus, wherever the
    /// generation last placed it, or the one whose content that window shows.
    pub(super) fn front_launch(&self) -> Option<u64> {
        let focused = self.wayland.focused_window?;
        let window = self
            .wayland
            .windows
            .iter()
            .find(|window| window.id == focused && window.shell.alive())?;
        let instance = match self.wayland.hosted_launch(focused) {
            Some(hosted) => hosted.instance,
            None => self.observed_window_connection(window)?.0,
        };
        match instance {
            DesktopApplicationInstance::Launch { serial } => Some(serial),
            DesktopApplicationInstance::Process { .. } => None,
        }
    }

    /// Says which launch group is in front of the person whenever that
    /// changes. The broker decides nothing here: the generation placed the
    /// focus, and the broker only names the group it owns for that launch.
    pub(super) fn publish_front_launch(&mut self) {
        let front = self.front_launch();
        self.application_network.publish_front(front);
    }
}

/// Makes one launch's group on a launch worker. Every call here may wait on
/// the cgroup tree's locks, the installed counter service, or both.
fn prepare_launch_group(
    plan: &LaunchGroupPlan,
) -> Result<(PreparedLaunchGroup, crate::spawner::DedicatedLaunchGroup)> {
    let serial = plan.serial;
    ensure!(serial > 0, "application launch serial is zero");
    ensure!(
        plan.login_session_procs.file_name() == Some(OsStr::new("cgroup.procs")),
        "login-session membership path does not name cgroup.procs"
    );
    let scope = plan
        .login_session_procs
        .parent()
        .context("login-session membership path has no control group")?;
    let (root, owned_root) = if plan.fixed {
        // The broker makes the group itself, in the login's delegated part,
        // and starts the launch's programs in it as the account. The
        // installed service only counts it.
        let root = scope.join(DELEGATED_GROUP).join(APPLICATION_CONTROL_GROUP);
        match fs::create_dir(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                ensure!(
                    fs::symlink_metadata(&root).is_ok_and(|metadata| metadata.is_dir()),
                    "delegated application control group is not a directory"
                );
            }
            Err(error) => return Err(error).context("create the delegated application group"),
        }
        (root, false)
    } else {
        let root = scope.join(APPLICATION_CONTROL_GROUP);
        match fs::create_dir(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                ensure!(
                    fs::symlink_metadata(&root).is_ok_and(|metadata| metadata.is_dir()),
                    "application accounting control group is not a directory"
                );
            }
            Err(error) => return Err(error).context("create application accounting cgroup"),
        }
        (root, true)
    };
    let control_group = root.join(format!("{APPLICATION_CONTROL_GROUP_PREFIX}{serial}"));
    let dedicated =
        crate::spawner::DedicatedLaunchGroup::from_procs(control_group.join("cgroup.procs"))
            .with_context(|| {
                format!("launch {serial} control group is not an exclusive launch group")
            })?;
    fs::create_dir(&control_group)
        .with_context(|| format!("create the control group of launch {serial}"))?;
    let prepared = (|| -> Result<ApplicationNetworkAccount> {
        let directory = File::open(&control_group)
            .with_context(|| format!("open launch {serial} control group"))?;
        let cgroup_id = directory
            .metadata()
            .context("read launch control-group identity")?
            .ino();
        ensure!(cgroup_id > 0, "launch control group has no kernel identity");
        if plan.fixed {
            if let Err(error) =
                crate::network_service::adopt_group(&OwnedFd::from(directory.try_clone()?))
            {
                // The launch keeps its own group; only its counters are
                // missing, as on a kernel without them.
                warn!(event = "application_network_accounting_unavailable", launch = serial,
                    error = %format_args!("{error:#}"),
                    "the application runs, but Task Manager cannot attribute its network activity");
            }
        }
        let fallback_counters = if plan.fallback_counters {
            let received = attach_counter(
                directory.as_raw_fd(),
                BPF_CGROUP_INET_INGRESS,
                plan.loopback_interface,
                "sd_net_rx",
            )
            .context("attach fallback ingress byte counter")?;
            let sent = attach_counter(
                directory.as_raw_fd(),
                BPF_CGROUP_INET_EGRESS,
                plan.loopback_interface,
                "sd_net_tx",
            )
            .context("attach fallback egress byte counter")?;
            Some(ApplicationCounterAttachments { received, sent })
        } else {
            None
        };
        let events = File::open(control_group.join("cgroup.events"))
            .with_context(|| format!("open launch {serial} control-group events"))?;
        Ok(ApplicationNetworkAccount {
            cgroup_id,
            kernel_path: control_group_kernel_path(&control_group)?,
            control_group: control_group.clone(),
            leader_pid: 0,
            leader_start_ticks: 0,
            fallback_counters,
            events: Some(events),
            empty_since: None,
            event_source: None,
            watch_failed: false,
        })
    })();
    match prepared {
        Ok(account) => Ok((
            PreparedLaunchGroup {
                serial,
                root: owned_root.then_some(root),
                account,
            },
            dedicated,
        )),
        Err(error) => {
            let _ = fs::remove_dir(&control_group);
            Err(error)
        }
    }
}

fn attach_counter(
    control_group: RawFd,
    attach_type: u32,
    loopback_interface: u32,
    name: &str,
) -> Result<CounterAttachment> {
    let map = create_counter_map(name).context("create byte-counter map")?;
    let instructions = counter_program(map.as_raw_fd(), loopback_interface);
    let program = load_counter_program(&instructions, attach_type, name)?;
    let link = attach_counter_program(control_group, attach_type, &program)?;
    Ok(CounterAttachment { map, _link: link })
}

fn attach_machine_counter(
    control_group: RawFd,
    loopback_interface: u32,
) -> Result<MachineCounterAttachment> {
    let map = create_machine_counter_map("sd_net_all").context("create cgroup counter map")?;
    update_machine_counter(
        &map,
        UNASSIGNED_CONTROL_GROUP_ID,
        MachineNetworkCounters::default(),
        0,
    )
    .context("reserve the unassigned counter")?;

    let received_program = load_counter_program(
        &machine_counter_program(map.as_raw_fd(), loopback_interface, 0),
        BPF_CGROUP_INET_INGRESS,
        "sd_net_all_rx",
    )?;
    let received_link =
        attach_counter_program(control_group, BPF_CGROUP_INET_INGRESS, &received_program)
            .context("attach machine ingress counter")?;
    let sent_program = load_counter_program(
        &machine_counter_program(
            map.as_raw_fd(),
            loopback_interface,
            i16::try_from(std::mem::offset_of!(MachineNetworkCounters, sent)).unwrap_or(8),
        ),
        BPF_CGROUP_INET_EGRESS,
        "sd_net_all_tx",
    )?;
    let sent_link = attach_counter_program(control_group, BPF_CGROUP_INET_EGRESS, &sent_program)
        .context("attach machine egress counter")?;
    Ok(MachineCounterAttachment {
        map,
        _received_link: Some(received_link),
        _sent_link: Some(sent_link),
        prune: true,
        states: HashMap::new(),
        last_unassigned: MachineNetworkCounters::default(),
        unassigned_reported: false,
    })
}

fn attach_counter_program(
    control_group: RawFd,
    attach_type: u32,
    program: &OwnedFd,
) -> Result<OwnedFd> {
    let mut attributes = BpfLinkCreate {
        program_fd: u32::try_from(program.as_raw_fd())
            .map_err(|_| io::Error::from_raw_os_error(libc::EBADF))?,
        target_fd: u32::try_from(control_group)
            .map_err(|_| io::Error::from_raw_os_error(libc::EBADF))?,
        attach_type,
        flags: 0,
        trailing: [0; 2],
    };
    let link = bpf_descriptor(
        BPF_LINK_CREATE,
        std::ptr::from_mut(&mut attributes).cast(),
        std::mem::size_of::<BpfLinkCreate>(),
    )
    .context("create cgroup BPF link")?;
    Ok(link)
}

fn create_counter_map(name: &str) -> io::Result<OwnedFd> {
    let mut attributes = BpfMapCreate {
        map_type: BPF_MAP_TYPE_ARRAY,
        key_size: u32::try_from(std::mem::size_of::<u32>()).unwrap_or(4),
        value_size: u32::try_from(std::mem::size_of::<u64>()).unwrap_or(8),
        max_entries: 1,
        map_name: bpf_name(name),
        ..BpfMapCreate::default()
    };
    bpf_descriptor(
        BPF_MAP_CREATE,
        std::ptr::from_mut(&mut attributes).cast(),
        std::mem::size_of::<BpfMapCreate>(),
    )
}

fn create_machine_counter_map(name: &str) -> io::Result<OwnedFd> {
    let mut attributes = BpfMapCreate {
        map_type: BPF_MAP_TYPE_HASH,
        key_size: u32::try_from(std::mem::size_of::<u64>()).unwrap_or(8),
        value_size: u32::try_from(std::mem::size_of::<MachineNetworkCounters>()).unwrap_or(16),
        max_entries: MAX_MACHINE_NETWORK_GROUPS.saturating_add(1),
        map_name: bpf_name(name),
        ..BpfMapCreate::default()
    };
    bpf_descriptor(
        BPF_MAP_CREATE,
        std::ptr::from_mut(&mut attributes).cast(),
        std::mem::size_of::<BpfMapCreate>(),
    )
}

fn update_machine_counter(
    map: &OwnedFd,
    key: u64,
    value: MachineNetworkCounters,
    flags: u64,
) -> io::Result<()> {
    let mut value = value;
    let mut attributes = BpfMapElement {
        map_fd: bpf_map_descriptor(map)?,
        padding: 0,
        key: pointer_value(&key),
        value: mutable_pointer_value(&mut value),
        flags,
    };
    bpf_call(
        BPF_MAP_UPDATE_ELEM,
        std::ptr::from_mut(&mut attributes).cast(),
        std::mem::size_of::<BpfMapElement>(),
    )?;
    Ok(())
}

fn read_machine_counter(map: &OwnedFd, key: u64) -> io::Result<MachineNetworkCounters> {
    let mut value = MachineNetworkCounters::default();
    let mut attributes = BpfMapElement {
        map_fd: bpf_map_descriptor(map)?,
        padding: 0,
        key: pointer_value(&key),
        value: mutable_pointer_value(&mut value),
        flags: 0,
    };
    bpf_call(
        BPF_MAP_LOOKUP_ELEM,
        std::ptr::from_mut(&mut attributes).cast(),
        std::mem::size_of::<BpfMapElement>(),
    )?;
    Ok(value)
}

fn read_storage_counter(map: &OwnedFd, cgroup_id: u64) -> io::Result<(u64, u64)> {
    // Linux cgroup-storage keys are inode ID + attach type + ABI padding.
    let mut counters = [MachineNetworkCounters::default(); 2];
    for (attach_type, counter) in counters.iter_mut().enumerate() {
        let mut key = [0_u8; 16];
        key[..8].copy_from_slice(&cgroup_id.to_ne_bytes());
        key[8..12].copy_from_slice(&(attach_type as u32).to_ne_bytes());
        let mut attributes = BpfMapElement {
            map_fd: bpf_map_descriptor(map)?,
            padding: 0,
            key: pointer_value(key.as_ptr()),
            value: mutable_pointer_value(counter),
            flags: 0,
        };
        bpf_call(
            BPF_MAP_LOOKUP_ELEM,
            std::ptr::from_mut(&mut attributes).cast(),
            std::mem::size_of::<BpfMapElement>(),
        )?;
    }
    Ok((counters[0].received, counters[1].sent))
}

fn read_machine_counter_map(map: &OwnedFd) -> Result<BTreeMap<u64, MachineNetworkCounters>> {
    let mut entries = BTreeMap::new();
    let mut previous = None;
    loop {
        let mut next = 0_u64;
        let mut attributes = BpfMapElement {
            map_fd: bpf_map_descriptor(map)?,
            padding: 0,
            key: previous.as_ref().map_or(0, |key| pointer_value(key)),
            value: mutable_pointer_value(&mut next),
            flags: 0,
        };
        match bpf_call(
            BPF_MAP_GET_NEXT_KEY,
            std::ptr::from_mut(&mut attributes).cast(),
            std::mem::size_of::<BpfMapElement>(),
        ) {
            Ok(_) => {}
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => break,
            Err(error) => return Err(error).context("iterate cgroup counter map"),
        }
        ensure!(
            entries.len() <= usize::try_from(MAX_MACHINE_NETWORK_GROUPS).unwrap_or(usize::MAX),
            "cgroup counter map exceeded its declared bound"
        );
        let value = read_machine_counter(map, next)
            .with_context(|| format!("read cgroup counter map key {next}"))?;
        ensure!(
            entries.insert(next, value).is_none(),
            "cgroup counter map iteration repeated key {next}"
        );
        previous = Some(next);
    }
    Ok(entries)
}

fn delete_machine_counter(map: &OwnedFd, key: u64) -> io::Result<()> {
    let mut attributes = BpfMapElement {
        map_fd: bpf_map_descriptor(map)?,
        padding: 0,
        key: pointer_value(&key),
        value: 0,
        flags: 0,
    };
    match bpf_call(
        BPF_MAP_DELETE_ELEM,
        std::ptr::from_mut(&mut attributes).cast(),
        std::mem::size_of::<BpfMapElement>(),
    ) {
        Ok(_) => Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => Ok(()),
        Err(error) => Err(error),
    }
}

fn bpf_map_descriptor(map: &OwnedFd) -> io::Result<u32> {
    u32::try_from(map.as_raw_fd()).map_err(|_| io::Error::from_raw_os_error(libc::EBADF))
}

fn load_counter_program(
    instructions: &[BpfInstruction],
    attach_type: u32,
    name: &str,
) -> Result<OwnedFd> {
    let license = b"GPL\0";
    let mut log = vec![0_u8; BPF_VERIFIER_LOG_BYTES];
    let mut attributes = BpfProgramLoad {
        program_type: BPF_PROG_TYPE_CGROUP_SKB,
        instruction_count: u32::try_from(instructions.len())
            .context("BPF counter program has too many instructions")?,
        instructions: pointer_value(instructions.as_ptr()),
        license: pointer_value(license.as_ptr()),
        log_level: 1,
        log_size: u32::try_from(log.len()).unwrap_or(u32::MAX),
        log: pointer_value(log.as_mut_ptr()),
        kernel_version: 0,
        program_flags: 0,
        program_name: bpf_name(name),
        program_ifindex: 0,
        expected_attach_type: attach_type,
    };
    match bpf_descriptor(
        BPF_PROG_LOAD,
        std::ptr::from_mut(&mut attributes).cast(),
        std::mem::size_of::<BpfProgramLoad>(),
    ) {
        Ok(program) => Ok(program),
        Err(error) => {
            let end = log.iter().position(|byte| *byte == 0).unwrap_or(log.len());
            let verifier = String::from_utf8_lossy(&log[..end]);
            Err(error).with_context(|| format!("load byte-counter BPF program: {verifier}"))
        }
    }
}

/// Excludes loopback so local IPC is not counted as network traffic.
fn counter_program(map: RawFd, loopback_interface: u32) -> Vec<BpfInstruction> {
    vec![
        // r6 = skb
        BpfInstruction::new(BPF_MOV64_REGISTER, 6, 1, 0, 0),
        // r7 = skb->ifindex
        BpfInstruction::new(BPF_LDX_WORD, 7, 6, SKB_INTERFACE_INDEX_OFFSET, 0),
        // Loopback jumps directly to `return 1`.
        BpfInstruction::new(
            BPF_JUMP_EQUAL_IMMEDIATE,
            7,
            0,
            9,
            i32::try_from(loopback_interface).unwrap_or(1),
        ),
        // r1 = map (the following zero instruction is the high half).
        BpfInstruction::new(BPF_LD_MAP_FD, 1, BPF_PSEUDO_MAP_FD, 0, map),
        BpfInstruction::new(0, 0, 0, 0, 0),
        // key zero at fp - 4; r2 = &key.
        BpfInstruction::new(BPF_MOV64_REGISTER, 2, 10, 0, 0),
        BpfInstruction::new(BPF_ADD64_IMMEDIATE, 2, 0, 0, -4),
        BpfInstruction::new(BPF_STORE_WORD, 10, 0, -4, 0),
        BpfInstruction::new(BPF_CALL, 0, 0, 0, BPF_FUNC_MAP_LOOKUP_ELEM),
        // A missing cell still admits the packet.
        BpfInstruction::new(BPF_JUMP_EQUAL_IMMEDIATE, 0, 0, 2, 0),
        // atomic *(u64 *)r0 += skb->len
        BpfInstruction::new(BPF_LDX_WORD, 1, 6, SKB_LENGTH_OFFSET, 0),
        BpfInstruction::new(BPF_ATOMIC_ADD64, 0, 1, 0, 0),
        BpfInstruction::new(BPF_MOV64_IMMEDIATE, 0, 0, 0, 1),
        BpfInstruction::new(BPF_EXIT, 0, 0, 0, 0),
    ]
}

/// Must return 1 on all paths; returning 0 in cgroup_skb drops packets.
fn machine_counter_program(
    map: RawFd,
    loopback_interface: u32,
    counter_offset: i16,
) -> Vec<BpfInstruction> {
    let mut program = vec![
        // r6 = skb; r7 = skb->ifindex.
        BpfInstruction::new(BPF_MOV64_REGISTER, 6, 1, 0, 0),
        BpfInstruction::new(BPF_LDX_WORD, 7, 6, SKB_INTERFACE_INDEX_OFFSET, 0),
        BpfInstruction::new(
            BPF_JUMP_EQUAL_IMMEDIATE,
            7,
            0,
            0,
            i32::try_from(loopback_interface).unwrap_or(1),
        ),
        // r0 = cgroup id of the socket associated with this skb.
        BpfInstruction::new(BPF_CALL, 0, 0, 0, BPF_FUNC_SKB_CGROUP_ID),
        // key at fp - 8.
        BpfInstruction::new(BPF_STORE_DWORD_REGISTER, 10, 0, -8, 0),
        // Look up the existing cell.
        BpfInstruction::new(BPF_LD_MAP_FD, 1, BPF_PSEUDO_MAP_FD, 0, map),
        BpfInstruction::new(0, 0, 0, 0, 0),
        BpfInstruction::new(BPF_MOV64_REGISTER, 2, 10, 0, 0),
        BpfInstruction::new(BPF_ADD64_IMMEDIATE, 2, 0, 0, -8),
        BpfInstruction::new(BPF_CALL, 0, 0, 0, BPF_FUNC_MAP_LOOKUP_ELEM),
        BpfInstruction::new(BPF_JUMP_NOT_EQUAL_IMMEDIATE, 0, 0, 0, 0),
        // A new two-counter value at fp - 24.
        BpfInstruction::new(BPF_STORE_DWORD_IMMEDIATE, 10, 0, -24, 0),
        BpfInstruction::new(BPF_STORE_DWORD_IMMEDIATE, 10, 0, -16, 0),
        BpfInstruction::new(BPF_LD_MAP_FD, 1, BPF_PSEUDO_MAP_FD, 0, map),
        BpfInstruction::new(0, 0, 0, 0, 0),
        BpfInstruction::new(BPF_MOV64_REGISTER, 2, 10, 0, 0),
        BpfInstruction::new(BPF_ADD64_IMMEDIATE, 2, 0, 0, -8),
        BpfInstruction::new(BPF_MOV64_REGISTER, 3, 10, 0, 0),
        BpfInstruction::new(BPF_ADD64_IMMEDIATE, 3, 0, 0, -24),
        BpfInstruction::new(BPF_MOV64_IMMEDIATE, 4, 0, 0, BPF_NOEXIST),
        BpfInstruction::new(BPF_CALL, 0, 0, 0, BPF_FUNC_MAP_UPDATE_ELEM),
        // Look up again whether this packet inserted the cell or raced one.
        BpfInstruction::new(BPF_LD_MAP_FD, 1, BPF_PSEUDO_MAP_FD, 0, map),
        BpfInstruction::new(0, 0, 0, 0, 0),
        BpfInstruction::new(BPF_MOV64_REGISTER, 2, 10, 0, 0),
        BpfInstruction::new(BPF_ADD64_IMMEDIATE, 2, 0, 0, -8),
        BpfInstruction::new(BPF_CALL, 0, 0, 0, BPF_FUNC_MAP_LOOKUP_ELEM),
        BpfInstruction::new(BPF_JUMP_NOT_EQUAL_IMMEDIATE, 0, 0, 0, 0),
        // Allocation failed: retry the permanently reserved key zero.
        BpfInstruction::new(BPF_STORE_DWORD_IMMEDIATE, 10, 0, -8, 0),
        BpfInstruction::new(BPF_LD_MAP_FD, 1, BPF_PSEUDO_MAP_FD, 0, map),
        BpfInstruction::new(0, 0, 0, 0, 0),
        BpfInstruction::new(BPF_MOV64_REGISTER, 2, 10, 0, 0),
        BpfInstruction::new(BPF_ADD64_IMMEDIATE, 2, 0, 0, -8),
        BpfInstruction::new(BPF_CALL, 0, 0, 0, BPF_FUNC_MAP_LOOKUP_ELEM),
        BpfInstruction::new(BPF_JUMP_EQUAL_IMMEDIATE, 0, 0, 0, 0),
        // atomic counter += skb->len
        BpfInstruction::new(BPF_LDX_WORD, 1, 6, SKB_LENGTH_OFFSET, 0),
        BpfInstruction::new(BPF_ATOMIC_ADD64, 0, 1, counter_offset, 0),
        BpfInstruction::new(BPF_MOV64_IMMEDIATE, 0, 0, 0, 1),
        BpfInstruction::new(BPF_EXIT, 0, 0, 0, 0),
    ];
    let add = 34;
    let admit = 36;
    set_jump(&mut program, 2, admit);
    set_jump(&mut program, 10, add);
    set_jump(&mut program, 26, add);
    set_jump(&mut program, 33, admit);
    program
}

fn set_jump(program: &mut [BpfInstruction], from: usize, to: usize) {
    let distance = to
        .checked_sub(from.saturating_add(1))
        .and_then(|distance| i16::try_from(distance).ok())
        .expect("the fixed BPF program has a forward jump that fits in i16");
    program[from].offset = distance;
}

fn bpf_descriptor(
    command: libc::c_uint,
    attributes: *mut libc::c_void,
    size: usize,
) -> io::Result<OwnedFd> {
    let result = bpf_call(command, attributes, size)?;
    let descriptor =
        i32::try_from(result).map_err(|_| io::Error::from_raw_os_error(libc::EMFILE))?;
    // SAFETY: a successful descriptor-producing BPF command returns a new fd
    // owned by the caller.
    Ok(unsafe { OwnedFd::from_raw_fd(descriptor) })
}

fn bpf_call(
    command: libc::c_uint,
    attributes: *mut libc::c_void,
    size: usize,
) -> io::Result<libc::c_long> {
    // SAFETY: every attributes structure above is repr(C), zeroes fields the
    // command does not use, and remains live for the duration of the syscall.
    let result = unsafe { libc::syscall(libc::SYS_bpf, command, attributes, size) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn bpf_name(name: &str) -> [u8; BPF_OBJ_NAME_LEN] {
    let mut result = [0_u8; BPF_OBJ_NAME_LEN];
    let bytes = name.as_bytes();
    let length = bytes.len().min(BPF_OBJ_NAME_LEN - 1);
    result[..length].copy_from_slice(&bytes[..length]);
    result
}

fn pointer_value<T: ?Sized>(pointer: *const T) -> u64 {
    pointer.cast::<()>() as usize as u64
}

fn mutable_pointer_value<T: ?Sized>(pointer: *mut T) -> u64 {
    pointer.cast::<()>() as usize as u64
}

/// When a published counter sample was taken, which a reader divides the
/// counters by to measure a rate.
pub(super) fn monotonic_nanos() -> u64 {
    let time = crate::clock::measurement_monotonic();
    time.as_secs()
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::from(time.subsec_nanos()))
}

fn loopback_interface_index() -> u32 {
    fs::read_to_string("/sys/class/net/lo/ifindex")
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|index| *index > 0 && *index <= i32::MAX as u32)
        .unwrap_or(1)
}

fn control_group_kernel_path(control_group: &Path) -> Result<String> {
    let below_mount = control_group
        .strip_prefix(CONTROL_GROUP_ROOT)
        .context("application control group is outside the unified cgroup mount")?;
    Ok(format!("/{}", below_mount.display()))
}

fn process_is_in_control_group(membership: &str, expected: &str) -> bool {
    membership
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .is_some_and(|path| {
            let path = path.trim();
            path == expected
                || path
                    .strip_suffix(crate::resource_control::LAUNCH_WORKERS)
                    .and_then(|parent| parent.strip_suffix('/'))
                    == Some(expected)
        })
}

pub(super) fn replace_publication(path: &Path, contents: &[u8]) -> Result<()> {
    replace_publication_with_owner(path, contents, None)
}

pub(super) fn replace_account_publication(path: &Path, contents: &[u8], uid: u32) -> Result<()> {
    replace_publication_with_owner(path, contents, Some(uid))
}

fn replace_publication_with_owner(path: &Path, contents: &[u8], uid: Option<u32>) -> Result<()> {
    let parent = path.parent().context("publication has no parent")?;
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .context("publication has no file name")?;
    let temporary = parent.join(format!(".{name}.{}", std::process::id()));
    let mode = if uid.is_some() { 0o600 } else { 0o644 };
    let written = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)
        .and_then(|mut file| {
            file.set_permissions(fs::Permissions::from_mode(mode))?;
            if let Some(uid) = uid {
                // Set ownership on the opened inode before writing or exposing
                // the new census. Task Manager runs as this desktop account.
                if file.metadata()?.uid() != uid
                    && unsafe { libc::fchown(file.as_raw_fd(), uid, libc::gid_t::MAX) } != 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            file.write_all(contents)
        });
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("write {}", path.display()));
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("publish {}", path.display()));
    }
    Ok(())
}

fn forget_absent_machine_baselines(
    baselines: &mut HashMap<u64, Option<MachineNetworkCounters>>,
    groups: &[(u64, MachineNetworkCounters)],
) {
    let present = groups
        .iter()
        .map(|(identity, _)| *identity)
        .collect::<std::collections::HashSet<_>>();
    baselines.retain(|identity, _| {
        *identity == UNASSIGNED_CONTROL_GROUP_ID || present.contains(identity)
    });
}

fn fresh_counter_sample(
    baselines: &mut HashMap<u64, Option<MachineNetworkCounters>>,
    identity: u64,
    counters: MachineNetworkCounters,
) -> MachineNetworkCounters {
    let Some(baseline) = baselines.get_mut(&identity) else {
        return counters;
    };
    let baseline = *baseline.get_or_insert(counters);
    if counters.received < baseline.received || counters.sent < baseline.sent {
        // The idle cell was pruned and recreated between complete reads.
        baselines.remove(&identity);
        return counters;
    }
    MachineNetworkCounters {
        received: counters.received.saturating_sub(baseline.received),
        sent: counters.sent.saturating_sub(baseline.sent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_notifications_ignore_readability_and_wake_only_for_changes() {
        use seeddesk_wait::{ready, Interest, Now};
        use std::net::{TcpListener, TcpStream};

        // TCP urgent data has the same priority readiness as cgroup.events.
        // Synchronize on the actual kernel event, without a scheduling deadline.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (socket, _) = listener.accept().unwrap();
        let events = PriorityEvents::new(File::from(OwnedFd::from(socket))).unwrap();
        peer.write_all(b"ordinary readable bytes").unwrap();
        assert!(ready(&events.file, Interest::Readable, &seeddesk_wait::Forever).unwrap());
        assert!(!ready(&events, Interest::Readable, &Now).unwrap());

        let byte = [42_u8];
        // SAFETY: the socket is held and the byte buffer has the stated length.
        assert_eq!(
            unsafe {
                libc::send(
                    peer.as_raw_fd(),
                    byte.as_ptr().cast(),
                    byte.len(),
                    libc::MSG_OOB,
                )
            },
            1
        );
        assert!(ready(&events.file, Interest::Changed, &seeddesk_wait::Forever).unwrap());
        assert!(ready(&events, Interest::Readable, &Now).unwrap());
        let mut received = [0_u8];
        // SAFETY: the file owns the receiving socket and the buffer is writable.
        assert_eq!(
            unsafe {
                libc::recv(
                    events.file.as_raw_fd(),
                    received.as_mut_ptr().cast(),
                    received.len(),
                    libc::MSG_OOB,
                )
            },
            1
        );
        assert_eq!(received, byte);
        assert!(!ready(&events, Interest::Readable, &Now).unwrap());
        peer.shutdown(std::net::Shutdown::Both).unwrap();
        let mut bytes = Vec::new();
        (&events.file).read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"ordinary readable bytes");
        // SAFETY: the file still owns this connected socket.
        assert_eq!(
            unsafe { libc::shutdown(events.file.as_raw_fd(), libc::SHUT_RDWR) },
            0
        );
        // A removed/erroring source must also wake its owner for retirement.
        assert!(ready(&events, Interest::Readable, &seeddesk_wait::Forever).unwrap());
    }

    /// An account as the launch worker leaves it, over a stand-in group
    /// whose `cgroup.events` the test changes in place, as the kernel does.
    fn stand_in_account(
        control_group: PathBuf,
        kernel_path: &str,
    ) -> (ApplicationNetworkAccount, File) {
        fs::create_dir_all(&control_group).unwrap();
        let path = control_group.join("cgroup.events");
        seeddesk_atomic_file::write(&path, b"populated 1\n").unwrap();
        let kernel = OpenOptions::new().write(true).open(&path).unwrap();
        let account = ApplicationNetworkAccount {
            cgroup_id: 1,
            control_group,
            kernel_path: kernel_path.to_owned(),
            leader_pid: 0,
            leader_start_ticks: 0,
            fallback_counters: None,
            events: Some(File::open(&path).unwrap()),
            empty_since: None,
            event_source: None,
            watch_failed: false,
        };
        (account, kernel)
    }

    /// Verifies emptiness is read through the original open fd (avoiding the cgroup tree lock on
    /// path lookup) even after the path is removed.
    /// An emptied group waits for its retention before removal by the launch group thread.
    #[test]
    fn empty_accounts_wait_for_retirement_without_polling_live_groups() {
        use std::os::unix::fs::FileExt;
        let directory = tempfile::tempdir().unwrap();
        let group = directory.path().join("launch-1");
        let (account, kernel) = stand_in_account(group.clone(), "");
        fs::remove_file(group.join("cgroup.events")).unwrap();
        let mut accounting = ApplicationNetworkAccounting::unavailable(directory.path());
        accounting.accounts.insert(1, account);
        let now = crate::clock::behaviour();
        assert!(!accounting.retire_empty_accounts(now));
        assert_eq!(
            accounting.maintenance_deadline(),
            None,
            "no idle sampling or cleanup timer"
        );
        kernel.write_at(b"populated 0\n", 0).unwrap();
        assert!(!accounting.retire_empty_accounts(now));
        assert_eq!(
            accounting.maintenance_deadline(),
            Some(now + EMPTY_CONTROL_GROUP_RETENTION)
        );
        assert!(accounting.retire_empty_accounts(now + EMPTY_CONTROL_GROUP_RETENTION));
        assert!(accounting.accounts.is_empty());
        assert_eq!(accounting.maintenance_deadline(), None);
        accounting.settle();
        assert!(!group.exists(), "the retired group was not removed");
    }

    /// Which group a launch's first process stands in is read by the launch
    /// group thread, and the account follows its answer: the leader is
    /// counted where it joined, and a launch that missed its group is retired.
    #[test]
    fn a_launchs_first_process_is_matched_to_its_group_off_the_loop() {
        let own = fs::read_to_string("/proc/self/cgroup").unwrap();
        let own = own
            .lines()
            .find_map(|line| line.strip_prefix("0::"))
            .expect("this test runs in a unified cgroup")
            .trim()
            .to_owned();
        let directory = tempfile::tempdir().unwrap();
        let mut accounting = ApplicationNetworkAccounting::unavailable(directory.path());
        let (joined, _kernel) = stand_in_account(directory.path().join("launch-1"), &own);
        let (missed, _kernel) =
            stand_in_account(directory.path().join("launch-2"), "/somewhere/else");
        accounting.accounts.insert(1, joined);
        accounting.accounts.insert(2, missed);
        let pid = std::process::id();
        accounting.process_started(1, pid, 7);
        accounting.process_started(2, pid, 7);
        accounting.settle();
        let joined = &accounting.accounts[&1];
        assert_eq!((joined.leader_pid, joined.leader_start_ticks), (pid, 7));
        assert!(
            !accounting.accounts.contains_key(&2),
            "a launch outside its group kept its account"
        );
    }

    /// A launch worker hands its group to the accounting before it reports
    /// the launch, so the start that report leads to finds the group even
    /// though the loop has not been woken for it yet.
    #[test]
    fn a_group_made_by_a_launch_worker_is_known_when_its_start_arrives() {
        let directory = tempfile::tempdir().unwrap();
        let mut accounting = ApplicationNetworkAccounting::unavailable(directory.path());
        let inbox = accounting.groups.inbox.clone();
        let (account, _kernel) = stand_in_account(directory.path().join("launch-3"), "/elsewhere");
        let group = PreparedLaunchGroup {
            serial: 3,
            root: None,
            account,
        };
        std::thread::spawn(move || inbox.send(LaunchGroupNews::Prepared(group)))
            .join()
            .unwrap();
        accounting.process_started(3, std::process::id(), 7);
        assert!(accounting.accounts.contains_key(&3));
        assert!(accounting.supported);
        accounting.settle();
        assert!(!accounting.accounts.contains_key(&3));
    }

    #[test]
    fn a_launchs_emptied_inner_groups_are_removed_and_one_still_in_use_is_kept() {
        let directory = tempfile::tempdir().unwrap();
        let launch = directory.path().join("launch-9");
        for inner in ["tab-1-1", "tab-1-2", "tab-1-3/tab-7-1/deeper", "chat-ab"] {
            fs::create_dir_all(launch.join(inner)).unwrap();
        }
        // A file stands in for a process left in a group: the kernel refuses
        // to remove a group with one, as the filesystem a folder with a file.
        seeddesk_atomic_file::write(launch.join("tab-1-2/cgroup.procs"), b"4242\n").unwrap();
        remove_emptied_inner_groups(&launch, INNER_GROUP_LEVELS);
        let mut left = fs::read_dir(&launch)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        left.sort();
        assert_eq!(
            left,
            ["tab-1-2"],
            "an emptied inner group stayed, or one in use went"
        );
        let shallow = directory.path().join("launch-10");
        fs::create_dir_all(shallow.join("a/b/c/d/e")).unwrap();
        remove_emptied_inner_groups(&shallow, INNER_GROUP_LEVELS);
        assert!(
            shallow.join("a/b/c/d/e").exists(),
            "groups were looked for deeper than INNER_GROUP_LEVELS"
        );
    }

    /// A group the launch worker cannot finish is taken back, and the launch
    /// joins the login's delegated part instead: failure costs the count,
    /// never the launch.
    #[test]
    fn a_launch_group_that_cannot_be_made_is_taken_back() {
        let directory = tempfile::tempdir().unwrap();
        let session = directory.path().join("session");
        fs::create_dir(&session).unwrap();
        let mut accounting = ApplicationNetworkAccounting::unavailable(directory.path());
        let plan = LaunchGroupPlan {
            serial: 5,
            fixed: false,
            fallback_counters: false,
            loopback_interface: 1,
            login_session_procs: session.join("cgroup.procs"),
            inbox: accounting.groups.inbox.clone(),
        };
        // An ordinary directory has no `cgroup.events` for the group to watch.
        assert_eq!(plan.prepare(), None);
        assert!(!session
            .join(APPLICATION_CONTROL_GROUP)
            .join("launch-5")
            .exists());
        accounting.receive_news();
        assert!(accounting.accounts.is_empty());
    }

    #[test]
    fn unavailable_non_fixed_accounting_plans_no_dedicated_launch_group() {
        let directory = tempfile::tempdir().unwrap();
        let session = directory.path().join("session-1.scope");
        fs::create_dir(&session).unwrap();
        let mut accounting = ApplicationNetworkAccounting::unavailable(directory.path());
        assert!(accounting
            .plan_launch(&session.join("cgroup.procs"), 1)
            .is_none());
    }

    #[test]
    fn fixed_plan_rejects_symlinked_application_container_and_cleans_up_on_failure() {
        let directory = tempfile::tempdir().unwrap();
        let scope = directory.path().join("session-1.scope");
        let delegated = scope.join(DELEGATED_GROUP);
        fs::create_dir_all(&delegated).unwrap();
        std::os::unix::fs::symlink(&delegated, delegated.join(APPLICATION_CONTROL_GROUP)).unwrap();
        let mut accounting = ApplicationNetworkAccounting::fixed_unavailable(directory.path());
        let plan = accounting
            .plan_launch(&scope.join("cgroup.procs"), 7)
            .expect("fixed accounting still plans dedicated launch groups");
        assert_eq!(plan.prepare(), None);
        assert!(!delegated.join("launch-7").exists());
        accounting.receive_news();
        assert!(accounting.accounts.is_empty());
    }

    fn front_label(parent: &Path) -> Option<Vec<u8>> {
        let path = CString::new(parent.as_os_str().as_bytes()).unwrap();
        let attribute = CString::new(FRONT_LAUNCH_XATTR).unwrap();
        let mut value = [0_u8; 64];
        // SAFETY: NUL-terminated strings, and a buffer of the length passed.
        let length = unsafe {
            libc::lgetxattr(
                path.as_ptr(),
                attribute.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        usize::try_from(length)
            .ok()
            .map(|length| value[..length].to_vec())
    }

    /// Verifies front-group naming updates only on focus changes, clears when unfocused or on
    /// broker exit, and degrades to no-op on filesystems refusing user xattrs.
    #[test]
    fn the_launch_group_in_front_is_named_on_its_parent_when_the_focus_moves() {
        let runtime = tempfile::tempdir().unwrap();
        let applications = runtime.path().join(APPLICATION_CONTROL_GROUP);
        let mut accounting = ApplicationNetworkAccounting::unavailable(runtime.path());
        for (serial, name) in [(11, "launch-3"), (12, "launch-4")] {
            let control_group = applications.join(name);
            let (account, _kernel) = stand_in_account(control_group, "");
            accounting.accounts.insert(serial, account);
        }
        let named = |accounting: &ApplicationNetworkAccounting| {
            accounting
                .front_named
                .clone()
                .flatten()
                .map(OsString::into_vec)
        };

        accounting.publish_front(None);
        assert_eq!(
            accounting.front_parent, None,
            "nothing shows where to name it"
        );
        accounting.publish_front(Some(11));
        assert_eq!(
            accounting.front_parent.as_deref(),
            Some(applications.as_path())
        );
        assert_eq!(named(&accounting), Some(b"launch-3".to_vec()));
        accounting.settle();
        if accounting.front_failed {
            // This filesystem keeps no user attributes: the decision stands,
            // and only the reading is lost.
            assert_eq!(front_label(&applications), None);
            return;
        }
        assert_eq!(front_label(&applications), Some(b"launch-3".to_vec()));

        accounting.publish_front(Some(12));
        accounting.settle();
        assert_eq!(front_label(&applications), Some(b"launch-4".to_vec()));
        name_front_launch(&applications, Some(OsStr::new("launch-9"))).unwrap();
        accounting.publish_front(Some(12));
        accounting.settle();
        assert_eq!(
            front_label(&applications),
            Some(b"launch-9".to_vec()),
            "an unchanged front was written again"
        );

        accounting.publish_front(Some(99));
        accounting.settle();
        assert_eq!(front_label(&applications), None, "a launch without a group");
        accounting.publish_front(None);
        accounting.settle();
        assert_eq!(front_label(&applications), None);
        assert!(!accounting.front_failed, "removing an absent name failed");

        accounting.publish_front(Some(11));
        accounting.settle();
        assert_eq!(front_label(&applications), Some(b"launch-3".to_vec()));
        drop(accounting);
        assert_eq!(
            front_label(&applications),
            None,
            "the ended broker's name stayed"
        );
    }

    #[test]
    fn a_new_accounting_instance_overwrites_preserved_network_state() {
        let directory = tempfile::tempdir().unwrap();
        let publication = directory.path().join(APPLICATION_NETWORK_ACCOUNTING_NAME);
        seeddesk_atomic_file::write(&publication, "old login bytes, not valid current state")
            .unwrap();
        let mut accounting = ApplicationNetworkAccounting::unavailable(directory.path());
        accounting.publish();
        let document: serde_json::Value =
            serde_json::from_slice(&fs::read(&publication).unwrap()).unwrap();
        assert_eq!(document["available"], false);
        assert_eq!(document["schema"], APPLICATION_NETWORK_SCHEMA);
        assert!(document["groups"].as_array().unwrap().is_empty());
        assert!(accounting.accounts.is_empty() && accounting.reset_baselines.is_empty());
    }

    #[test]
    fn the_counter_program_reads_only_interface_and_length_and_always_allows() {
        let program = counter_program(17, 9);
        assert_eq!(program.len(), 14);
        assert_eq!(
            program[1],
            BpfInstruction::new(BPF_LDX_WORD, 7, 6, SKB_INTERFACE_INDEX_OFFSET, 0)
        );
        assert_eq!(program[2].immediate, 9);
        assert_eq!(program[3].source(), BPF_PSEUDO_MAP_FD);
        assert_eq!(program[3].immediate, 17);
        assert_eq!(
            program[10],
            BpfInstruction::new(BPF_LDX_WORD, 1, 6, SKB_LENGTH_OFFSET, 0)
        );
        assert_eq!(program[11].code, BPF_ATOMIC_ADD64);
        assert_eq!(program[12].immediate, 1);
        assert_eq!(program[13].code, BPF_EXIT);
    }

    #[test]
    fn the_machine_program_keys_one_bounded_map_and_always_allows() {
        let received = machine_counter_program(23, 9, 0);
        let sent = machine_counter_program(23, 9, 8);
        assert_eq!(received.len(), 38);
        assert_eq!(sent.len(), received.len());
        assert_eq!(received[2].immediate, 9);
        assert_eq!(received[2].offset, 33, "loopback skips all accounting");
        assert_eq!(received[3].immediate, BPF_FUNC_SKB_CGROUP_ID);
        assert_eq!(received[5].source(), BPF_PSEUDO_MAP_FD);
        assert_eq!(received[5].immediate, 23);
        assert_eq!(received[20].immediate, BPF_FUNC_MAP_UPDATE_ELEM);
        assert_eq!(received[27].code, BPF_STORE_DWORD_IMMEDIATE);
        assert_eq!(received[27].immediate, 0, "key zero is the fallback");
        assert_eq!(received[35].code, BPF_ATOMIC_ADD64);
        assert_eq!(received[35].offset, 0);
        assert_eq!(sent[35].offset, 8);
        assert_eq!(received[36].immediate, 1);
        assert_eq!(received[37].code, BPF_EXIT);
        assert!(received
            .iter()
            .filter(|instruction| {
                matches!(
                    instruction.code,
                    BPF_JUMP_EQUAL_IMMEDIATE | BPF_JUMP_NOT_EQUAL_IMMEDIATE
                )
            })
            .all(|instruction| instruction.offset >= 0));
    }

    #[test]
    fn installed_machine_recipe_preserves_the_existing_counter_instructions() {
        let program = machine_counter_program(23, 9, 8);
        let bytes = program
            .iter()
            .flat_map(|instruction| {
                let mut bytes = [0; 8];
                bytes[0] = instruction.code;
                bytes[1] = instruction.registers;
                bytes[2..4].copy_from_slice(&instruction.offset.to_le_bytes());
                bytes[4..8].copy_from_slice(&instruction.immediate.to_le_bytes());
                bytes
            })
            .collect::<Vec<_>>();
        let result = std::process::Command::new("/usr/bin/python3")
            .args(["-I", "-B", "-c", "import sys; sys.path.insert(0,sys.argv[1]); from root_package_client import call; sys.stdout.buffer.write(call('privileged_service.network.bpf','machine_program',23,9,8))"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts"))
            .output().expect("read fixed installed instructions");
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(bytes, result.stdout);
    }

    #[test]
    fn replacement_maps_start_fresh_without_a_negative_or_spiking_rate() {
        let mut baselines = HashMap::from([(17, None)]);
        let first = MachineNetworkCounters {
            received: 50_000,
            sent: 90_000,
        };
        assert_eq!(
            fresh_counter_sample(&mut baselines, 17, first),
            MachineNetworkCounters::default()
        );
        let next = MachineNetworkCounters {
            received: 50_400,
            sent: 90_100,
        };
        assert_eq!(
            fresh_counter_sample(&mut baselines, 17, next),
            MachineNetworkCounters {
                received: 400,
                sent: 100
            }
        );
        assert_eq!(fresh_counter_sample(&mut baselines, 18, next), next);
    }

    #[test]
    fn pruned_machine_cells_publish_all_resumed_traffic() {
        let first = MachineNetworkCounters {
            received: 50_000,
            sent: 90_000,
        };
        let resumed = MachineNetworkCounters {
            received: 400,
            sent: 100,
        };
        let mut baselines =
            HashMap::from([(17, None), (18, None), (UNASSIGNED_CONTROL_GROUP_ID, None)]);
        assert_eq!(
            fresh_counter_sample(&mut baselines, 17, first),
            MachineNetworkCounters::default()
        );
        forget_absent_machine_baselines(&mut baselines, &[]);
        assert!(!baselines.contains_key(&17));
        assert!(!baselines.contains_key(&18));
        assert!(baselines.contains_key(&UNASSIGNED_CONTROL_GROUP_ID));
        assert_eq!(fresh_counter_sample(&mut baselines, 17, resumed), resumed);

        for reset in [
            resumed,
            MachineNetworkCounters {
                received: 50_100,
                sent: 1,
            },
        ] {
            let mut baselines = HashMap::from([(17, Some(first))]);
            assert_eq!(fresh_counter_sample(&mut baselines, 17, reset), reset);
            assert!(!baselines.contains_key(&17));
        }
        // Storage reads never prune identities between samples.
        let mut storage = HashMap::from([(17, Some(first))]);
        let next = MachineNetworkCounters {
            received: 50_400,
            sent: 90_100,
        };
        assert_eq!(fresh_counter_sample(&mut storage, 17, next), resumed);
        assert_eq!(storage[&17], Some(first));
    }

    #[test]
    fn only_an_exact_unified_cgroup_membership_matches_a_launch() {
        let expected = "/user.slice/session-4.scope/seeddesk-applications/launch-7";
        assert!(process_is_in_control_group(
            &format!("0::{expected}/workers"),
            expected
        ));
        assert!(!process_is_in_control_group(
            &format!("0::{expected}/other/workers"),
            expected
        ));
        assert!(process_is_in_control_group(
            "0::/user.slice/session-4.scope/seeddesk-applications/launch-7\n",
            expected
        ));
        assert!(!process_is_in_control_group(
            "0::/user.slice/session-4.scope/seeddesk-applications/launch-70\n",
            expected
        ));
        assert!(!process_is_in_control_group(
            "1:name=systemd:/user.slice/session-4.scope/seeddesk-applications/launch-7\n",
            expected
        ));
    }

    impl BpfInstruction {
        const fn source(self) -> u8 {
            self.registers >> 4
        }
    }
}
