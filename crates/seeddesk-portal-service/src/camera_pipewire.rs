//! Camera-only capabilities on the account's maintained host PipeWire graph.
//!
//! This adapter belongs in a standing service holder, not the replaceable
//! generation. It never transports media: independent native sockets go to the
//! consumer and their shutdown duplicates go to the broker. The host policy
//! must acknowledge exclusive management of marked clients before any grant.
//! See PipeWire's impl-client.c: self permission updates only intersect grants;
//! existing pipewire.* properties cannot be changed by the client.

use std::{
    collections::BTreeMap,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

mod native;

pub use seeddesk_core::host_software::camera_policy::{
    MANAGED_ACCESS, POLICY_ACK_KEY, POLICY_ACK_VALUE,
};
pub const MAX_REMOTES: usize = 32;
const MAX_CAMERAS: usize = 64;
const MAX_IDENTIFIERS: usize = 256;
const PERM_RX: u32 = 0o500;
const PERM_RWX: u32 = 0o700;
/// What a camera connection holds on each granted camera: it sees the camera and may be linked to it (R) and
/// may call its read methods, such as format and setting enumeration (X). Never write (W): PipeWire requires W
/// exactly for a node's `set_param` and `send_command`, and with it any holder could change the camera's
/// settings and device path, which every other holder reads back, and pause the camera for everyone.
const PERM_CAMERA: u32 = PERM_RX;
const _: () = assert!(
    PERM_CAMERA & 0o200 == 0,
    "camera connections never get the write right on cameras"
);
const ID_ANY: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct CameraKey {
    pub epoch: u64,
    pub id: u32,
    pub serial: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CameraScope {
    /// Includes subsequent Camera sources in the same graph epoch.
    All,
    /// Exact-scope model for serial/reload regression coverage. The supported
    /// portal release grants all Camera sources; it exposes no device chooser.
    #[cfg(test)]
    Selected(Vec<CameraKey>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CameraGrant {
    /// Effective identity decided by the portal's authenticated policy layer.
    pub owner: String,
    pub grant: String,
    pub scope: CameraScope,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CameraSnapshot {
    pub epoch: u64,
    pub cameras: Vec<CameraKey>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CameraError {
    Connecting,
    Unavailable,
    IncompatiblePolicy,
    /// The host policy refused only because the media services started
    /// before it was installed or before their search directories settled;
    /// the next login session clears it.
    NewLogin,
    NoCamera,
    #[cfg(test)]
    StaleScope,
    Capacity,
    InvalidGrant,
}

impl std::fmt::Display for CameraError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Connecting => "Camera discovery is starting",
            Self::Unavailable => "The host camera service is unavailable",
            Self::IncompatiblePolicy => "The host camera access policy is unavailable",
            Self::NewLogin => "The host camera access policy needs a new login session",
            Self::NoCamera => "No camera is available",
            #[cfg(test)]
            Self::StaleScope => "The selected camera connection has changed",
            Self::Capacity => "The camera connection limit has been reached",
            Self::InvalidGrant => "The camera authorization is invalid",
        })
    }
}
impl std::error::Error for CameraError {}

pub use seeddesk_portal_contract::camera_progress::{record_progress, Progress};

// Only this fixed vocabulary reaches the journal. The process-lifetime bitmap
// bounds repeated refusal logs even across failed native reconnections, with no
// timer, retained host content or work on healthy idle observers.
#[derive(Clone, Copy)]
enum FailureStage {
    Library,
    Runtime,
    SocketPeer,
    ServerGuard,
    ManagerCredentials,
    ManagerGuard,
    InitialSync,
    DefaultDenyAck,
    Graph,
    RemoteSetup,
}
impl FailureStage {
    fn code(self) -> &'static str {
        match self {
            Self::Library => "library",
            Self::Runtime => "runtime",
            Self::SocketPeer => "socket_peer",
            Self::ServerGuard => "server_guard",
            Self::ManagerCredentials => "manager_credentials",
            Self::ManagerGuard => "manager_guard",
            Self::InitialSync => "initial_sync",
            Self::DefaultDenyAck => "default_deny_ack",
            Self::Graph => "graph",
            Self::RemoteSetup => "remote_setup",
        }
    }
}
#[derive(Clone, Copy, Debug)]
enum FailureReason {
    Unavailable,
    Abi,
    Directory,
    Create,
    Connect,
    Credentials,
    Process,
    Executable,
    Root,
    Arguments,
    Environment,
    SearchHistory,
    Version,
    Configuration,
    Modules,
    Identity,
    Changed,
    Protocol,
    OwnershipLatched,
    CoreError,
    Capacity,
    MissingManager,
    Bind,
    Serial,
    Timeout,
    Ack,
    DefaultDeny,
    Permissions,
    Barrier,
    ProcessReference,
    ProcessGone,
    ProcessUnavailable,
    ProcessExecutableMissing,
    InstalledExecutable,
    PeerRoot,
    UserNamespace,
    PidNamespace,
    BootstrapFrame,
    BootstrapCredentials,
    BootstrapAncillary,
    BootstrapIo,
    SocketOption,
    RestartPaused,
    RemoteNode,
    Handoff,
}
impl FailureReason {
    fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Abi => "abi",
            Self::Directory => "directory",
            Self::Create => "create",
            Self::Connect => "connect",
            Self::Credentials => "credentials",
            Self::Process => "process",
            Self::Executable => "executable",
            Self::Root => "root",
            Self::Arguments => "arguments",
            Self::Environment => "environment",
            Self::SearchHistory => "search_history",
            Self::Version => "version",
            Self::Configuration => "configuration",
            Self::Modules => "modules",
            Self::Identity => "identity",
            Self::Changed => "changed",
            Self::Protocol => "protocol",
            Self::OwnershipLatched => "ownership_latched",
            Self::CoreError => "core_error",
            Self::Capacity => "capacity",
            Self::MissingManager => "missing_manager",
            Self::Bind => "bind",
            Self::Serial => "serial",
            Self::Timeout => "timeout",
            Self::Ack => "ack",
            Self::DefaultDeny => "default_deny",
            Self::Permissions => "permissions",
            Self::Barrier => "barrier",
            Self::ProcessReference => "process_reference",
            Self::ProcessGone => "process_gone",
            Self::ProcessUnavailable => "process_unavailable",
            Self::ProcessExecutableMissing => "process_executable_missing",
            Self::InstalledExecutable => "installed_executable",
            Self::PeerRoot => "peer_root",
            Self::UserNamespace => "user_namespace",
            Self::PidNamespace => "pid_namespace",
            Self::BootstrapFrame => "bootstrap_frame",
            Self::BootstrapCredentials => "bootstrap_credentials",
            Self::BootstrapAncillary => "bootstrap_ancillary",
            Self::BootstrapIo => "bootstrap_io",
            Self::SocketOption => "socket_option",
            Self::RestartPaused => "restart_paused",
            Self::RemoteNode => "remote_node",
            Self::Handoff => "handoff",
        }
    }
    fn guard(error: &anyhow::Error) -> Self {
        use seeddesk_core::host_software::camera_policy::GuardStage;
        match error.downcast_ref::<GuardStage>() {
            Some(GuardStage::Process) => Self::Process,
            Some(GuardStage::Executable) => Self::Executable,
            Some(GuardStage::Root) => Self::Root,
            Some(GuardStage::Arguments) => Self::Arguments,
            Some(GuardStage::Environment) => Self::Environment,
            Some(GuardStage::SearchHistory) => Self::SearchHistory,
            Some(GuardStage::Version) => Self::Version,
            Some(GuardStage::Configuration) => Self::Configuration,
            Some(GuardStage::Modules) => Self::Modules,
            Some(GuardStage::Identity) => Self::Identity,
            None => Self::Unavailable,
        }
    }
}
const FAILURE_REASONS: usize = FailureReason::Handoff as usize + 1;
const FAILURE_WORDS: usize =
    ((FailureStage::RemoteSetup as usize + 1) * FAILURE_REASONS).div_ceil(64);
struct Refusals([u64; FAILURE_WORDS]);
impl Refusals {
    fn first(&mut self, stage: FailureStage, reason: FailureReason, error: CameraError) -> bool {
        if error == CameraError::Connecting {
            return false;
        }
        let bit = stage as usize * FAILURE_REASONS + reason as usize;
        let mask = 1 << (bit % 64);
        let word = &mut self.0[bit / 64];
        let first = *word & mask == 0;
        *word |= mask;
        first
    }
}
/// Observed socket credentials, not a verified service identity. A birth is
/// absent when /proc could not supply one; it is never synthesized as zero.
#[derive(Clone, Copy)]
struct SocketPeerReceipt {
    pid: u32,
    start_ticks: Option<u64>,
}
impl SocketPeerReceipt {
    fn unavailable(self, reason: FailureReason) -> CameraError {
        record_refusal(
            FailureStage::SocketPeer,
            reason,
            CameraError::Unavailable,
            Some(self),
            None,
        )
    }
}
struct RefusalReceipt {
    stage: FailureStage,
    reason: FailureReason,
    peer: Option<SocketPeerReceipt>,
    history: Option<seeddesk_core::host_software::camera_policy::SearchHistoryReceipt>,
}
impl std::fmt::Display for RefusalReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "camera_backend_refused stage={} reason={}",
            self.stage.code(),
            self.reason.code()
        )?;
        if let Some(peer) = self.peer {
            write!(f, " peer_pid={} peer_start_ticks=", peer.pid)?;
            match peer.start_ticks {
                Some(ticks) => write!(f, "{ticks}")?,
                None => f.write_str("unavailable")?,
            }
        }
        if let Some(history) = self.history {
            write!(f, " {history}")?;
        }
        Ok(())
    }
}
fn refused(stage: FailureStage, reason: FailureReason, error: CameraError) -> CameraError {
    record_refusal(stage, reason, error, None, None)
}
fn refused_guard(stage: FailureStage, error: &anyhow::Error) -> CameraError {
    use seeddesk_core::host_software::camera_policy::NewLoginNeeded;
    record_refusal(
        stage,
        FailureReason::guard(error),
        if error.downcast_ref::<NewLoginNeeded>().is_some() {
            CameraError::NewLogin
        } else {
            CameraError::IncompatiblePolicy
        },
        None,
        error
            .downcast_ref::<seeddesk_core::host_software::camera_policy::SearchHistoryReceipt>()
            .copied(),
    )
}
fn record_refusal(
    stage: FailureStage,
    reason: FailureReason,
    error: CameraError,
    peer: Option<SocketPeerReceipt>,
    history: Option<seeddesk_core::host_software::camera_policy::SearchHistoryReceipt>,
) -> CameraError {
    // Observed peer/history fields never enter the fixed coalescing storage.
    static SEEN: std::sync::Mutex<Refusals> = std::sync::Mutex::new(Refusals([0; FAILURE_WORDS]));
    let first = SEEN
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .first(stage, reason, error);
    if first {
        eprintln!(
            "{}",
            RefusalReceipt {
                stage,
                reason,
                peer,
                history,
            }
        );
    }
    error
}

#[derive(Debug)]
pub struct CameraRemote {
    pub fd: OwnedFd,
    /// Transfer to the broker's owned revocable socket lease. Ending that
    /// socket ends every descriptor copy, including a fork in progress.
    pub shutdown: OwnedFd,
    pub lease: u64,
    pub epoch: u64,
}

/// Poll and drain both nonblocking descriptors on one background observer: `changed` coalesces
/// graph changes and `runtime` watches `pipewire-0` directory events for event-driven reconnect.
/// The only timed wake is `CameraPipeWire::restart_due`, waking the observer when the backoff after
/// repeated monitor failures ends.
pub struct CameraObservation {
    pub changed: Arc<seeddesk_wait::Wake>,
    pub runtime: OwnedFd,
}

type Notifier = seeddesk_wait::Wake;

/// The pause before a failed camera monitor is started again, on behaviour
/// time, so a test moves past it instead of waiting it out. Only the observer
/// waits on it, and the observer is compiled outside tests alone.
#[cfg_attr(test, expect(dead_code))]
pub(crate) const MONITOR_RESTART: seeddesk_core::clock::Timer =
    seeddesk_core::clock::Timer::named("camera.monitor_restart_backoff");

/// A monitor that stayed healthy this long before it failed is started again
/// at once, as after a first failure.
const MONITOR_HEALTHY_RESET: Duration = Duration::from_secs(60);

/// Wait 0s after the first failure, then 1, 2, 4, 8s, and 10s from the sixth onward.
/// A single PipeWire/WirePlumber restart rebuilds at once; lasting faults rebuild at most once per
/// 10s instead of back to back.
fn monitor_restart_delay(consecutive_failures: u32) -> Duration {
    match consecutive_failures {
        0 | 1 => Duration::ZERO,
        failures => {
            Duration::from_secs(1_u64 << (failures - 2).min(4)).min(Duration::from_secs(10))
        }
    }
}

/// When the next monitor start is allowed. A failure sets `due`; only the
/// next start attempt clears it, never time passing, so a pending restart is
/// always ended by an attempt. Every instant is a behaviour-clock reading.
#[derive(Debug, Default)]
pub(crate) struct RestartPause {
    consecutive: u32,
    due: Option<Instant>,
    healthy_since: Option<Instant>,
}
impl RestartPause {
    /// The current monitor answered a snapshot.
    pub(crate) fn healthy(&mut self, now: Instant) {
        self.healthy_since.get_or_insert(now);
    }
    pub(crate) fn failed(&mut self, now: Instant) {
        if self
            .healthy_since
            .is_some_and(|since| now.saturating_duration_since(since) >= MONITOR_HEALTHY_RESET)
        {
            self.consecutive = 0;
        }
        self.healthy_since = None;
        self.consecutive = self.consecutive.saturating_add(1);
        self.due = Some(now + monitor_restart_delay(self.consecutive));
    }
    /// Admitting a start attempt ends any pending restart regardless of whether the start then
    /// succeeds or fails.
    pub(crate) fn admit(&mut self, now: Instant) -> bool {
        if self.due.is_some_and(|due| due > now) {
            return false;
        }
        self.due = None;
        true
    }
    pub(crate) fn due(&self) -> Option<Instant> {
        self.due
    }
}

/// One lazily started event-driven registry and at most MAX_REMOTES native
/// endpoints. There is one PipeWire loop thread, no per-camera frame worker.
/// Host runtime is explicit; this never reads/changes the private session bus.
pub struct CameraPipeWire {
    runtime: PathBuf,
    epoch: u64,
    native: Option<native::Native>,
    notifier: Option<Arc<Notifier>>,
    pause: RestartPause,
    /// This launch created something other than video capture streams on a
    /// camera connection. One portal helper serves one launch, so this
    /// refuses the camera to that launch only, until it is started again.
    forbidden: bool,
}

impl CameraPipeWire {
    pub fn new(runtime: PathBuf) -> Self {
        Self {
            runtime,
            epoch: 0,
            native: None,
            notifier: None,
            pause: RestartPause::default(),
            forbidden: false,
        }
    }

    /// The production helper uses its own authenticated account identity, never
    /// an application's options or its private XDG_RUNTIME_DIR/session bus.
    pub fn for_current_session() -> Self {
        Self::new(PathBuf::from(format!("/run/user/{}", unsafe {
            libc::geteuid()
        })))
    }

    /// The last verified host incarnation, retained during discovery failures.
    /// Zero means none has been verified. Epochs are opaque, never ordered.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// One lazy observation subscription per holder. This starts no producer,
    /// native connection or extra worker. The caller owns both observation FDs.
    pub fn observe(&mut self) -> Result<CameraObservation, CameraError> {
        self.observe_inner()
            .map_err(|error| refused(FailureStage::Runtime, FailureReason::Create, error))
    }
    fn observe_inner(&mut self) -> Result<CameraObservation, CameraError> {
        if self.notifier.is_some() {
            return Err(CameraError::Capacity);
        }
        let changed = Arc::new(seeddesk_wait::Wake::new().map_err(|_| CameraError::Unavailable)?);
        let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if raw < 0 {
            return Err(CameraError::Unavailable);
        }
        let runtime = unsafe { OwnedFd::from_raw_fd(raw) };
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(self.runtime.as_os_str().as_bytes())
            .map_err(|_| CameraError::Unavailable)?;
        let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO;
        if unsafe { libc::inotify_add_watch(runtime.as_raw_fd(), path.as_ptr(), mask) } < 0 {
            return Err(CameraError::Unavailable);
        }
        if let Some(native) = &mut self.native {
            native.set_notifier(changed.clone());
        }
        let _ = changed.wake(); // the observer takes its initial snapshot
        self.notifier = Some(changed.clone());
        Ok(CameraObservation { changed, runtime })
    }

    /// All monitor starts go through here to enforce restart pause; `Native::failed` covers all
    /// running-monitor failures including core-error callbacks.
    /// Pre-monitor start failures (no socket, host policy refusal) do not increment the failure
    /// count or schedule backoff, relying on `pipewire-0` directory events to retry.
    fn ensure_native(&mut self) -> Result<&mut native::Native, CameraError> {
        if self.native.as_ref().is_some_and(native::Native::failed) {
            // Dropping the old monitor ends every old socket before reconnecting.
            if let Some(failed) = self.native.take() {
                self.forbidden |= failed.forbidden();
            }
            self.pause.failed(seeddesk_core::clock::behaviour());
        }
        if self.native.is_none() {
            if !self.pause.admit(seeddesk_core::clock::behaviour()) {
                return Err(refused(
                    FailureStage::Graph,
                    FailureReason::RestartPaused,
                    CameraError::Unavailable,
                ));
            }
            self.native = Some(native::Native::start(&self.runtime, self.notifier.clone())?);
        }
        self.native.as_mut().ok_or(CameraError::Unavailable)
    }

    /// Do not filter past-due timestamps against now here; that races with the observer wait and
    /// could leave it unbounded.
    pub fn restart_due(&self) -> Option<Instant> {
        if self.native.is_none() {
            self.pause.due()
        } else {
            None
        }
    }

    /// Call on a background observer: lazy initialization and first policy
    /// verification perform host I/O. Later calls read the event-driven cache.
    /// Connecting differs from a healthy synchronized graph with zero cameras.
    pub fn snapshot(&mut self) -> Result<CameraSnapshot, CameraError> {
        let native = self.ensure_native()?;
        let result = native.snapshot();
        let epoch = native.epoch();
        if epoch != 0 {
            self.epoch = epoch;
        }
        if result.is_ok() {
            self.pause.healthy(seeddesk_core::clock::behaviour());
        }
        result
    }

    /// Call on a service worker (bounded native round trips, never desktop loop); returned socket
    /// has no wildcard grant, including future ids.
    /// A launch that broke the camera connection's rule (`forbidden`) is refused before consulting
    /// monitor start or restart pause.
    pub fn open_remote(&mut self, grant: CameraGrant) -> Result<CameraRemote, CameraError> {
        if self.forbidden {
            return Err(refused(
                FailureStage::Graph,
                FailureReason::RemoteNode,
                CameraError::Unavailable,
            ));
        }
        let native = self.ensure_native()?;
        let result = native.open_remote(grant);
        let epoch = native.epoch();
        let forbidden = native.forbidden();
        if epoch != 0 {
            self.epoch = epoch;
        }
        self.forbidden |= forbidden;
        result
    }

    pub fn revoke_owner(&mut self, owner: &str) {
        if let Some(native) = &mut self.native {
            native.revoke(|grant, _| grant.owner == owner);
        }
    }
    pub fn revoke_lease(&mut self, lease: u64) {
        if let Some(native) = &mut self.native {
            native.revoke(|_, id| id == lease);
        }
    }
}

/// Opaque, non-authorizing fence stable across observers/versions, hashed from authenticated host
/// process births and daemon-assigned manager serial (not caller claims).
/// Fixed FNV-1a encoding avoids randomized or toolchain-dependent hash state.
fn host_epoch(incarnation: [u64; 5]) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in b"SeedDesk Camera graph v1"
        .iter()
        .copied()
        .chain(incarnation.into_iter().flat_map(u64::to_le_bytes))
    {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
    hash.max(1)
}

/// The readback must still be the host policy's deny state. A requested
/// marker alone or a stale/foreign ACK is never permission to return a socket.
fn check_policy(
    ack: bool,
    identity: bool,
    wildcard: Option<u32>,
    other_grants: bool,
) -> Result<(), CameraError> {
    if ack && identity && wildcard == Some(0) && !other_grants {
        Ok(())
    } else {
        Err(refused(
            FailureStage::DefaultDenyAck,
            if !ack {
                FailureReason::Ack
            } else if !identity {
                FailureReason::Identity
            } else {
                FailureReason::DefaultDeny
            },
            CameraError::IncompatiblePolicy,
        ))
    }
}

fn manager_ready(
    initialized: bool,
    pid: Option<u32>,
    uid: Option<u32>,
    serial: u64,
    expected_uid: u32,
) -> Result<(), CameraError> {
    if !initialized {
        record_progress(Progress::ManagerInfo);
        return Err(CameraError::Connecting);
    }
    if pid.is_none_or(|pid| pid == 0) || uid != Some(expected_uid) || serial == 0 {
        return Err(refused(
            FailureStage::ManagerCredentials,
            FailureReason::Credentials,
            CameraError::IncompatiblePolicy,
        ));
    }
    Ok(())
}

struct RemoteCustody {
    grant: CameraGrant,
    shutdown: seeddesk_core::socket_end::EndOnDrop<OwnedFd>,
}
impl RemoteCustody {
    fn revoke(&self) {
        seeddesk_core::socket_end::end_socket(&*self.shutdown);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
struct Permission {
    id: u32,
    permissions: u32,
}

/// Fence an upstream connect_fd ownership ambiguity. No more descriptors are
/// donated after the first ambiguous NULL, even across backend reconnections.
/// Missing protocol is detected before donation and can safely be retried.
struct ConnectionSetup {
    failed: bool,
}
impl ConnectionSetup {
    fn attempt<T>(
        &mut self,
        protocol_ready: bool,
        donate: impl FnOnce() -> Option<T>,
    ) -> Result<T, CameraError> {
        if self.failed || !protocol_ready {
            return Err(refused(
                FailureStage::RemoteSetup,
                if self.failed {
                    FailureReason::OwnershipLatched
                } else {
                    FailureReason::Protocol
                },
                CameraError::Unavailable,
            ));
        }
        match donate() {
            Some(core) => Ok(core),
            None => {
                self.failed = true;
                Err(refused(
                    FailureStage::RemoteSetup,
                    FailureReason::Connect,
                    CameraError::Unavailable,
                ))
            }
        }
    }
}

/// PipeWire permission updates are incremental: PW_ID_ANY does not erase
/// existing per-object entries. Every formerly granted object omitted by the
/// new scope therefore needs an explicit zero in the same ordered update.
fn replace_permissions(previous: &[Permission], current: &[Permission]) -> Vec<Permission> {
    let mut update = current.to_vec();
    update.extend(
        previous
            .iter()
            .filter(|old| {
                old.id != ID_ANY
                    && old.permissions != 0
                    && !current.iter().any(|new| new.id == old.id)
            })
            .map(|old| Permission {
                id: old.id,
                permissions: 0,
            }),
    );
    update
}

/// Whether a node made on a camera connection is a video capture stream: the
/// class PipeWire's stream API gives every video capture stream unless the
/// application overrides it. A camera connection may create nothing else.
pub(crate) fn camera_consumer(class: Option<&str>) -> bool {
    class == Some("Stream/Input/Video")
}

struct Graph {
    epoch: u64,
    cameras: BTreeMap<u32, CameraKey>,
    factory: Option<u32>,
}
impl Graph {
    fn new(epoch: u64) -> Self {
        Self {
            epoch,
            cameras: BTreeMap::new(),
            factory: None,
        }
    }
    fn snapshot(&self) -> CameraSnapshot {
        CameraSnapshot {
            epoch: self.epoch,
            cameras: self.cameras.values().copied().collect(),
        }
    }
    fn set_epoch(&mut self, epoch: u64) {
        self.epoch = epoch;
        for camera in self.cameras.values_mut() {
            camera.epoch = epoch;
        }
    }
    /// Classifies a node from its own full information. A node owned by a
    /// camera connection (`owner_managed`) is never a camera, whatever it
    /// claims, and an entry already listed under its id is removed.
    fn camera(
        &mut self,
        id: u32,
        serial: u64,
        class: &str,
        role: &str,
        owner_managed: bool,
    ) -> Result<(), CameraError> {
        self.cameras.remove(&id);
        if !owner_managed
            && class == "Video/Source"
            && role == "Camera"
            && serial != 0
            && id != ID_ANY
            && id != 0
        {
            if self.cameras.len() == MAX_CAMERAS {
                return Err(CameraError::Capacity);
            }
            self.cameras.insert(
                id,
                CameraKey {
                    epoch: self.epoch,
                    id,
                    serial,
                },
            );
        }
        Ok(())
    }
    fn validate(&self, grant: &CameraGrant) -> Result<(), CameraError> {
        if [&grant.owner, &grant.grant]
            .iter()
            .any(|s| s.is_empty() || s.len() > MAX_IDENTIFIERS)
        {
            return Err(CameraError::InvalidGrant);
        }
        #[cfg(test)]
        if let CameraScope::Selected(keys) = &grant.scope {
            if keys.is_empty() || keys.len() > MAX_CAMERAS {
                return Err(CameraError::InvalidGrant);
            }
            if keys
                .iter()
                .any(|key| self.cameras.get(&key.id) != Some(key))
            {
                return Err(CameraError::StaleScope);
            }
        }
        if self.cameras.is_empty() {
            return Err(CameraError::NoCamera);
        }
        if self.factory.is_none() {
            return Err(refused(
                FailureStage::Graph,
                FailureReason::Bind,
                CameraError::Unavailable,
            ));
        }
        Ok(())
    }
    fn allows(&self, scope: &CameraScope, camera: &CameraKey) -> bool {
        camera.epoch == self.epoch
            && match scope {
                CameraScope::All => true,
                #[cfg(test)]
                CameraScope::Selected(keys) => keys.contains(camera),
            }
    }
    fn matches_barrier(
        &self,
        snapshot: &CameraSnapshot,
        permissions: &[Permission],
        grant: &CameraGrant,
        client: u32,
    ) -> bool {
        // Numeric grants can look identical after object-id reuse. The serial
        // snapshot forces a new permission write to the new object incarnation.
        self.snapshot() == *snapshot && self.permissions(grant, client) == permissions
    }
    fn camera_permission(&self, scope: &CameraScope, id: u32) -> u32 {
        self.cameras
            .get(&id)
            .filter(|camera| self.allows(scope, camera))
            .map_or(0, |_| PERM_CAMERA)
    }
    fn permissions(&self, grant: &CameraGrant, client: u32) -> Vec<Permission> {
        let mut permissions = vec![
            Permission {
                id: ID_ANY,
                permissions: 0,
            },
            Permission {
                id: 0,
                permissions: PERM_RX,
            },
            Permission {
                id: client,
                permissions: PERM_RWX,
            },
        ];
        if let Some(factory) = self.factory {
            permissions.push(Permission {
                id: factory,
                permissions: PERM_RX,
            });
        }
        permissions.extend(
            self.cameras
                .values()
                .filter(|camera| self.allows(&grant.scope, camera))
                .map(|camera| Permission {
                    id: camera.id,
                    permissions: PERM_CAMERA,
                }),
        );
        permissions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_receipts_coalesce_each_fixed_pair_and_ignore_pending_discovery() {
        let stages = [
            FailureStage::Library,
            FailureStage::Runtime,
            FailureStage::SocketPeer,
            FailureStage::ServerGuard,
            FailureStage::ManagerCredentials,
            FailureStage::ManagerGuard,
            FailureStage::InitialSync,
            FailureStage::DefaultDenyAck,
            FailureStage::Graph,
            FailureStage::RemoteSetup,
        ];
        let reasons = [
            FailureReason::Unavailable,
            FailureReason::Abi,
            FailureReason::Directory,
            FailureReason::Create,
            FailureReason::Connect,
            FailureReason::Credentials,
            FailureReason::Process,
            FailureReason::Executable,
            FailureReason::Root,
            FailureReason::Arguments,
            FailureReason::Environment,
            FailureReason::SearchHistory,
            FailureReason::Version,
            FailureReason::Configuration,
            FailureReason::Modules,
            FailureReason::Identity,
            FailureReason::Changed,
            FailureReason::Protocol,
            FailureReason::OwnershipLatched,
            FailureReason::CoreError,
            FailureReason::Capacity,
            FailureReason::MissingManager,
            FailureReason::Bind,
            FailureReason::Serial,
            FailureReason::Timeout,
            FailureReason::Ack,
            FailureReason::DefaultDeny,
            FailureReason::Permissions,
            FailureReason::Barrier,
            FailureReason::ProcessReference,
            FailureReason::ProcessGone,
            FailureReason::ProcessUnavailable,
            FailureReason::ProcessExecutableMissing,
            FailureReason::InstalledExecutable,
            FailureReason::PeerRoot,
            FailureReason::UserNamespace,
            FailureReason::PidNamespace,
            FailureReason::BootstrapFrame,
            FailureReason::BootstrapCredentials,
            FailureReason::BootstrapAncillary,
            FailureReason::BootstrapIo,
            FailureReason::SocketOption,
            FailureReason::RestartPaused,
            FailureReason::RemoteNode,
            FailureReason::Handoff,
        ];
        let mut receipts = Refusals([0; FAILURE_WORDS]);
        for stage in stages {
            for reason in reasons {
                assert!(!receipts.first(stage, reason, CameraError::Connecting));
                assert!(receipts.first(stage, reason, CameraError::Unavailable));
                assert!(!receipts.first(stage, reason, CameraError::Unavailable));
                assert!(!receipts.first(stage, reason, CameraError::IncompatiblePolicy));
                // Both journal fields are fixed single tokens, never error text.
                for code in [stage.code(), reason.code()] {
                    assert!(code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
                }
            }
        }
        for stage in stages {
            for reason in reasons {
                assert!(!receipts.first(stage, reason, CameraError::Unavailable));
            }
        }
        for (start_ticks, expected) in [(Some(5678), "5678"), (None, "unavailable")] {
            let receipt = RefusalReceipt {
                stage: FailureStage::SocketPeer,
                reason: FailureReason::ProcessExecutableMissing,
                peer: Some(SocketPeerReceipt {
                    pid: 1234,
                    start_ticks,
                }),
                history: None,
            };
            assert_eq!(receipt.to_string(), format!(
                "camera_backend_refused stage=socket_peer reason=process_executable_missing peer_pid=1234 peer_start_ticks={expected}"));
        }
        assert_eq!(
            RefusalReceipt {
                stage: FailureStage::SocketPeer,
                reason: FailureReason::ProcessGone,
                peer: None,
                history: None,
            }
            .to_string(),
            "camera_backend_refused stage=socket_peer reason=process_gone"
        );
    }
    #[test]
    fn host_guard_receipts_use_typed_context_and_never_error_text() {
        use seeddesk_core::host_software::camera_policy::GuardStage;
        for (stage, code) in [
            (GuardStage::Process, "process"),
            (GuardStage::Executable, "executable"),
            (GuardStage::Root, "root"),
            (GuardStage::Arguments, "arguments"),
            (GuardStage::Environment, "environment"),
            (GuardStage::SearchHistory, "search_history"),
            (GuardStage::Version, "version"),
            (GuardStage::Configuration, "configuration"),
            (GuardStage::Modules, "modules"),
            (GuardStage::Identity, "identity"),
        ] {
            let error = anyhow::anyhow!("private path, argv, environment and config")
                .context(stage)
                .context("outer context");
            assert_eq!(FailureReason::guard(&error).code(), code);
        }
        // Words resembling a stage cannot fabricate typed provenance.
        assert_eq!(
            FailureReason::guard(&anyhow::anyhow!("configuration")).code(),
            "unavailable"
        );
        use seeddesk_core::host_software::camera_policy::{
            SearchHistoryCheck, SearchHistoryReceipt, SearchRootFamily,
        };
        let history = SearchHistoryReceipt {
            family: SearchRootFamily::UserData,
            check: SearchHistoryCheck::TargetStat,
            entry_before_start: Some(false),
            target_before_start: None,
            placeholder_prepared: None,
        };
        let error = anyhow::anyhow!("private path, argv, environment and config")
            .context(history)
            .context(GuardStage::SearchHistory);
        let receipt = RefusalReceipt {
            stage: FailureStage::ManagerGuard,
            reason: FailureReason::guard(&error),
            peer: None,
            history: error.downcast_ref::<SearchHistoryReceipt>().copied(),
        };
        assert_eq!(receipt.to_string(), "camera_backend_refused stage=manager_guard reason=search_history search_family=user_data search_check=target_stat entry_before_start=false target_before_start=unavailable");
        assert_eq!(
            refused_guard(FailureStage::ManagerGuard, &error),
            CameraError::IncompatiblePolicy
        );
        // Only the guard's typed marker says a new login clears a refusal;
        // the same stage and receipt without it stay plainly unavailable.
        let cleared_by_login = anyhow::anyhow!("private path, argv, environment and config")
            .context(seeddesk_core::host_software::camera_policy::NewLoginNeeded)
            .context(history)
            .context(GuardStage::SearchHistory);
        assert_eq!(
            refused_guard(FailureStage::ManagerGuard, &cleared_by_login),
            CameraError::NewLogin
        );
        assert_eq!(
            refused_guard(
                FailureStage::ServerGuard,
                &anyhow::anyhow!("a new login session is needed")
                    .context(GuardStage::Configuration)
            ),
            CameraError::IncompatiblePolicy
        );
    }
    fn graph() -> Graph {
        let mut graph = Graph::new(7);
        graph.factory = Some(2);
        graph
            .camera(40, 900, "Video/Source", "Camera", false)
            .unwrap();
        graph
    }
    fn grant(scope: CameraScope) -> CameraGrant {
        CameraGrant {
            owner: "opaque owner".into(),
            grant: "opaque grant".into(),
            scope,
        }
    }
    #[test]
    fn exact_camera_grants_deny_unrelated_and_future_ids() {
        let mut graph = graph();
        graph
            .camera(41, 901, "Audio/Source", "Camera", false)
            .unwrap();
        graph
            .camera(42, 902, "Video/Source", "Screen", false)
            .unwrap();
        let perms = graph.permissions(&grant(CameraScope::All), 10);
        assert_eq!(
            perms.iter().find(|p| p.id == ID_ANY).unwrap().permissions,
            0
        );
        assert_eq!(
            perms.iter().map(|p| p.id).collect::<Vec<_>>(),
            [ID_ANY, 0, 10, 2, 40]
        );
        assert!(perms.iter().all(|p| p.permissions & 0o30 == 0));
        assert_eq!(graph.snapshot().cameras.len(), 1);
    }
    #[test]
    fn hotplug_extends_all_but_never_a_reused_selected_id() {
        let mut graph = graph();
        let old = graph.cameras[&40];
        let selected = grant(CameraScope::Selected(vec![old]));
        graph
            .camera(40, 903, "Video/Source", "Camera", false)
            .unwrap();
        graph
            .camera(43, 904, "Video/Source", "Camera", false)
            .unwrap();
        assert_eq!(graph.validate(&selected), Err(CameraError::StaleScope));
        assert!(graph
            .permissions(&selected, 10)
            .iter()
            .all(|p| p.id != 40 && p.id != 43));
        assert!(graph
            .permissions(&grant(CameraScope::All), 10)
            .iter()
            .any(|p| p.id == 43));
        let mut next = Graph::new(8);
        next.factory = Some(2);
        next.camera(40, 900, "Video/Source", "Camera", false)
            .unwrap();
        assert_eq!(next.validate(&selected), Err(CameraError::StaleScope));
    }
    #[test]
    fn host_incarnation_survives_monitor_reload_and_changes_with_either_service() {
        let identity = [123, 4500, 456, 6700, 90];
        let epoch = host_epoch(identity);
        let mut standing = graph();
        standing.set_epoch(epoch);
        let selected = grant(CameraScope::Selected(standing.snapshot().cameras));
        let mut reloaded_observer = graph();
        reloaded_observer.set_epoch(host_epoch(identity));
        assert_eq!(standing.snapshot(), reloaded_observer.snapshot());
        reloaded_observer.validate(&selected).unwrap();
        // PID, birth or WirePlumber reconnection all invalidate old scopes.
        for field in 0..identity.len() {
            let mut restarted = identity;
            restarted[field] += 1;
            reloaded_observer.set_epoch(host_epoch(restarted));
            assert_ne!(reloaded_observer.epoch, epoch);
            assert_eq!(
                reloaded_observer.validate(&selected),
                Err(CameraError::StaleScope)
            );
        }
    }
    #[test]
    fn observation_stays_bounded_and_readable_when_the_backend_is_missing() {
        use std::os::fd::AsFd;
        let directory = tempfile::tempdir().unwrap();
        let mut camera = CameraPipeWire::new(directory.path().to_owned());
        let observation = camera.observe().unwrap();
        let drain = || {
            let mut count = 0_u64;
            let bytes = unsafe {
                libc::read(
                    observation.changed.as_fd().as_raw_fd(),
                    (&mut count as *mut u64).cast(),
                    8,
                )
            };
            assert_eq!(bytes, 8);
            count
        };
        assert_eq!(drain(), 1); // initial snapshot is requested without a connection
        assert!(matches!(camera.observe(), Err(CameraError::Capacity)));
        assert_eq!(camera.snapshot(), Err(CameraError::Unavailable));
        assert_eq!(camera.epoch(), 0);
        for _ in 0..MAX_REMOTES {
            let _ = camera.notifier.as_ref().unwrap().wake();
        }
        assert_eq!(drain(), MAX_REMOTES as u64); // a counter, not queued allocations
        let mut count = 0_u64;
        assert_eq!(
            unsafe {
                libc::read(
                    observation.changed.as_fd().as_raw_fd(),
                    (&mut count as *mut u64).cast(),
                    8,
                )
            },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(
            unsafe { libc::fcntl(observation.runtime.as_raw_fd(), libc::F_GETFL) }
                & libc::O_NONBLOCK
                != 0
        );
    }
    #[test]
    fn a_pending_handoff_explicitly_denies_a_reclassified_camera() {
        let mut graph = graph();
        graph
            .camera(43, 904, "Video/Source", "Camera", false)
            .unwrap();
        let grant = grant(CameraScope::All);
        let first_snapshot = graph.snapshot();
        let first = graph.permissions(&grant, 10);
        // Model the daemon's incremental permission table after the first sync.
        let mut daemon: BTreeMap<u32, u32> = first.iter().map(|p| (p.id, p.permissions)).collect();
        graph
            .camera(40, 900, "Video/Source", "Screen", false)
            .unwrap();
        graph.validate(&grant).unwrap();
        assert!(!graph.matches_barrier(&first_snapshot, &first, &grant, 10));
        let second = graph.permissions(&grant, 10);
        for permission in replace_permissions(&first, &second) {
            daemon.insert(permission.id, permission.permissions);
        }
        assert_eq!(daemon[&40], 0); // mere omission would retain the old grant
        assert_eq!(daemon[&43], PERM_CAMERA);
        assert_eq!(daemon[&ID_ANY], 0);
        assert!(graph.matches_barrier(&graph.snapshot(), &second, &grant, 10));
    }
    #[test]
    fn a_pending_handoff_rewrites_a_reused_camera_id_after_its_barrier() {
        let mut graph = graph();
        let grant = grant(CameraScope::All);
        let first_snapshot = graph.snapshot();
        let first = graph.permissions(&grant, 10);
        graph.cameras.remove(&40); // the daemon clears this incarnation's entry
        graph
            .camera(40, 905, "Video/Source", "Camera", false)
            .unwrap();
        let second = graph.permissions(&grant, 10);
        assert_eq!(first, second); // same numeric permissions, different object
        assert!(!graph.matches_barrier(&first_snapshot, &first, &grant, 10));
        assert!(replace_permissions(&first, &second)
            .iter()
            .any(|p| p.id == 40 && p.permissions == PERM_CAMERA));
        let second_snapshot = graph.snapshot();
        graph
            .camera(40, 906, "Audio/Source", "Capture", false)
            .unwrap();
        assert!(!graph.matches_barrier(&second_snapshot, &second, &grant, 10));
        assert!(replace_permissions(&second, &graph.permissions(&grant, 10))
            .iter()
            .any(|p| p.id == 40 && p.permissions == 0));
    }
    #[test]
    fn an_ambiguous_native_setup_failure_never_loans_another_fd() {
        let mut setup = ConnectionSetup { failed: false };
        let mut donations = 0;
        assert_eq!(
            setup.attempt(false, || {
                donations += 1;
                Some(1)
            }),
            Err(CameraError::Unavailable)
        );
        assert_eq!(donations, 0); // missing protocol never transfers ownership
        assert_eq!(
            setup.attempt(true, || {
                donations += 1;
                Some(1)
            }),
            Ok(1)
        );
        assert_eq!(
            setup.attempt(true, || {
                donations += 1;
                None::<u32>
            }),
            Err(CameraError::Unavailable)
        );
        for _ in 0..MAX_REMOTES {
            assert_eq!(
                setup.attempt(true, || {
                    donations += 1;
                    Some(2)
                }),
                Err(CameraError::Unavailable)
            );
        }
        assert_eq!(donations, 2); // one success and one ambiguous failure only
    }
    #[test]
    fn handoff_requires_authenticated_ack_and_default_deny_readback() {
        assert!(check_policy(true, true, Some(0), false).is_ok());
        for state in [
            (false, true, Some(0), false),
            (true, false, Some(0), false),
            (true, true, None, false),
            (true, true, Some(PERM_RWX), false),
            (true, true, Some(0), true),
        ] {
            assert_eq!(
                check_policy(state.0, state.1, state.2, state.3),
                Err(CameraError::IncompatiblePolicy)
            );
        }
    }
    #[test]
    fn completed_manager_info_cannot_leave_cold_discovery_pending_forever() {
        assert_eq!(
            manager_ready(false, None, None, 90, 1000),
            Err(CameraError::Connecting)
        );
        assert_eq!(manager_ready(true, Some(456), Some(1000), 90, 1000), Ok(()));
        for (pid, uid, serial) in [
            (None, Some(1000), 90),
            (Some(0), Some(1000), 90),
            (Some(456), None, 90),
            (Some(456), Some(2000), 90),
            (Some(456), Some(1000), 0),
        ] {
            assert_eq!(
                manager_ready(true, pid, uid, serial, 1000),
                Err(CameraError::IncompatiblePolicy)
            );
        }
    }
    #[test]
    fn revocation_ends_every_returned_and_forkable_socket_copy() {
        use std::{io::Read, os::unix::net::UnixStream};
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let returned = socket.try_clone().unwrap();
        let broker = socket.try_clone().unwrap();
        let custody = RemoteCustody {
            grant: grant(CameraScope::All),
            shutdown: seeddesk_core::socket_end::EndOnDrop::new(OwnedFd::from(socket)),
        };
        assert_eq!(custody.grant.owner, "opaque owner");
        custody.revoke();
        let mut byte = [0];
        assert_eq!(peer.read(&mut byte).unwrap(), 0);
        assert!(returned.take_error().unwrap().is_none());
        // Even with both capability copies retained, the peer is already ended.
        drop((returned, broker));
    }
    #[test]
    fn discovery_failure_no_camera_and_capacity_remain_distinct() {
        let mut graph = Graph::new(1);
        assert_eq!(
            graph.validate(&grant(CameraScope::All)),
            Err(CameraError::NoCamera)
        );
        assert_eq!(graph.snapshot().cameras, []);
        graph
            .camera(40, 900, "Video/Source", "Camera", false)
            .unwrap();
        assert_eq!(
            graph.validate(&grant(CameraScope::All)),
            Err(CameraError::Unavailable)
        );
        graph.factory = Some(2);
        for id in 41..(40 + MAX_CAMERAS as u32) {
            graph
                .camera(id, u64::from(id), "Video/Source", "Camera", false)
                .unwrap();
        }
        assert_eq!(
            graph.camera(999, 999, "Video/Source", "Camera", false),
            Err(CameraError::Capacity)
        );
        assert_eq!(
            graph.validate(&grant(CameraScope::Selected(vec![]))),
            Err(CameraError::InvalidGrant)
        );
    }
    #[test]
    fn a_camera_connection_may_read_a_camera_but_never_change_it() {
        let permissions = graph()
            .permissions(&grant(CameraScope::All), 10)
            .iter()
            .map(|p| (p.id, p.permissions))
            .collect::<Vec<_>>();
        assert_eq!(
            permissions,
            [
                (ID_ANY, 0),
                (0, 0o500),
                (10, 0o700),
                (2, 0o500),
                (40, 0o500)
            ]
        );
        assert_eq!(graph().camera_permission(&CameraScope::All, 40), 0o500);
        assert_eq!(graph().camera_permission(&CameraScope::All, 41), 0);
    }
    #[test]
    fn only_a_video_capture_stream_is_a_camera_consumer() {
        assert!(camera_consumer(Some("Stream/Input/Video")));
        for class in [
            Some("Video/Source"),
            Some("Audio/Source"),
            Some("Audio/Sink"),
            Some("Audio/Duplex"),
            Some("Stream/Output/Video"),
            Some("Stream/Input/Audio"),
            Some(""),
            None,
            Some("stream/input/video"),
            Some("Stream/Input/Video "),
        ] {
            assert!(!camera_consumer(class), "{class:?}");
        }
    }
    #[test]
    fn a_node_owned_by_a_camera_connection_is_never_a_camera() {
        let mut graph = graph();
        graph
            .camera(43, 904, "Video/Source", "Camera", true)
            .unwrap();
        assert!(!graph.cameras.contains_key(&43));
        graph
            .camera(40, 900, "Video/Source", "Camera", true)
            .unwrap();
        assert!(graph.cameras.is_empty());
        graph
            .camera(40, 900, "Video/Source", "Camera", false)
            .unwrap();
        assert_eq!(graph.snapshot().cameras.len(), 1);
    }
    #[test]
    fn a_failed_monitor_restarts_at_once_then_after_a_growing_pause() {
        for (failures, seconds) in [(1, 0), (2, 1), (3, 2), (4, 4), (5, 8), (6, 10), (7, 10)] {
            assert_eq!(
                monitor_restart_delay(failures),
                Duration::from_secs(seconds),
                "failure {failures}"
            );
        }
        let t = seeddesk_core::clock::behaviour();
        let second = Duration::from_secs(1);
        let mut pause = RestartPause::default();
        pause.failed(t);
        assert!(pause.admit(t));
        pause.failed(t);
        assert!(!pause.admit(t));
        assert!(!pause.admit(t + second - Duration::from_millis(1)));
        assert!(pause.admit(t + second));
        pause.failed(t + second);
        assert!(!pause.admit(t + 2 * second + Duration::from_millis(999)));
        assert!(pause.admit(t + 3 * second));

        let mut pause = RestartPause::default();
        pause.failed(t);
        assert!(pause.admit(t));
        pause.failed(t);
        assert!(pause.admit(t + second));
        pause.healthy(t + second);
        pause.healthy(t + 30 * second); // the first healthy reading counts
        pause.failed(t + 61 * second);
        assert!(pause.admit(t + 61 * second));

        let mut pause = RestartPause::default();
        pause.failed(t);
        assert!(pause.admit(t));
        pause.healthy(t);
        pause.failed(t + 59 * second);
        assert!(!pause.admit(t + 59 * second));
        assert_eq!(pause.due(), Some(t + 60 * second));
    }
    #[test]
    fn a_refused_start_keeps_the_restart_pending_until_an_attempt() {
        let t = seeddesk_core::clock::behaviour();
        let mut pause = RestartPause::default();
        pause.failed(t);
        assert!(pause.admit(t));
        pause.failed(t);
        let due = Some(t + Duration::from_secs(1));
        assert!(!pause.admit(t));
        assert_eq!(pause.due(), due);
        assert!(!pause.admit(t + Duration::from_millis(500)));
        assert_eq!(pause.due(), due);
        assert!(pause.admit(t + Duration::from_secs(3)));
        assert_eq!(pause.due(), None);
    }
    #[test]
    fn a_due_restart_is_offered_until_a_start_attempt_ends_it() {
        let directory = tempfile::tempdir().unwrap();
        let mut camera = CameraPipeWire::new(directory.path().to_owned());
        assert_eq!(camera.restart_due(), None);
        let t = seeddesk_core::clock::behaviour();
        camera.pause.failed(t);
        assert_eq!(camera.restart_due(), Some(t));
        assert_eq!(camera.snapshot(), Err(CameraError::Unavailable));
        assert!(camera.native.is_none());
        assert_eq!(camera.restart_due(), None);
    }
    #[test]
    fn a_launch_that_broke_the_camera_rule_is_refused_without_a_monitor_start() {
        let directory = tempfile::tempdir().unwrap();
        let mut camera = CameraPipeWire::new(directory.path().to_owned());
        let t = seeddesk_core::clock::behaviour();
        camera.pause.failed(t);
        camera.forbidden = true;
        assert!(matches!(
            camera.open_remote(grant(CameraScope::All)),
            Err(CameraError::Unavailable)
        ));
        assert!(camera.native.is_none());
        // No start was attempted: an attempt would have ended the pending restart.
        assert_eq!(camera.restart_due(), Some(t));
    }
}
